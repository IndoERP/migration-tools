use super::*;
use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

fn plan(url: &str) -> Plan {
    serde_json::from_value(json!({
        "model":"project.task",
        "qa":{"url":url,"company":1,"database":"qa","token_env":"QA_TOKEN"},
        "target":{"url":url,"company":2,"database":"stage","token_env":"STAGE_TOKEN"},
        "batch_size":1
    }))
    .unwrap()
}

#[derive(Default)]
struct Data {
    rows: [Vec<Value>; 2],
    loads: Vec<String>,
    lose_response: bool,
    conflict: bool,
    other_company: bool,
    company_reference: bool,
    wrong_id: bool,
}

fn metadata() -> Value {
    json!({"company_id":{"type":"many2one","relation":"res.company"},
        "name":{"type":"char","required":true},
        "partner_id":{"type":"many2one","relation":"res.partner"}})
}

impl Data {
    fn reply(&mut self, db: &str, key: Option<&str>, method: &str, body: Value) -> Option<Value> {
        let n = match db {
            "qa" => 1,
            "stage" => 2,
            _ => panic!("Unexpected database"),
        };
        let company = n as u64;
        assert_eq!(body["context"]["allowed_company_ids"], json!([company]));
        assert_eq!(body["context"]["active_test"], false);
        let rows = &mut self.rows[n - 1];
        let partner = company * 500;
        Some(match method {
            "fields_get" => {
                let mut fields = metadata();
                if self.company_reference {
                    fields["partner_id"]["relation"] = json!("res.company");
                }
                fields
            }
            "erp_impex_rights" => json!({"import":true}),
            "search_read" => {
                let names = body["domain"][1][2].as_array().unwrap();
                if names == &[json!("buyer")] {
                    let model = if self.company_reference {
                        "res.company"
                    } else {
                        "res.partner"
                    };
                    json!([{"model":model,"name":"buyer","res_id":partner}])
                } else {
                    let hits: Vec<_> = rows
                        .iter()
                        .filter(|r| names.contains(&r["xid"]))
                        .map(|r| json!({"model":"project.task","name":r["xid"],"res_id":r["id"]}))
                        .collect();
                    Value::Array(hits)
                }
            }
            "read" => {
                let ids = body["ids"].as_array().unwrap();
                if ids == &[json!(partner)] {
                    let scope = if self.other_company {
                        company + 1
                    } else {
                        company
                    };
                    return Some(json!([{"id":partner,"company_id":scope}]));
                }
                Value::Array(
                    rows.iter()
                        .filter(|r| ids.contains(&r["id"]))
                        .cloned()
                        .collect(),
                )
            }
            "load" => {
                let key = key.unwrap();
                assert_eq!(key.len(), 36);
                assert_eq!(
                    key.split('-').map(str::len).collect::<Vec<_>>(),
                    [8, 4, 4, 4, 12]
                );
                assert_eq!(key.as_bytes()[14], b'8');
                assert!(matches!(key.as_bytes()[19], b'8' | b'9' | b'a' | b'b'));
                self.loads.push(key.to_owned());
                assert_eq!(
                    body["fields"],
                    json!(["id", "name", "partner_id/id", "company_id/.id"])
                );
                let data = body["data"].as_array().unwrap();
                let mut ids = vec![];
                for cells in data {
                    assert_eq!(cells[3], company.to_string());
                    let xid = cells[0].as_str().unwrap().strip_prefix("demo.").unwrap();
                    let id = company * 100 + rows.len() as u64 + 1;
                    ids.push(if self.wrong_id { id + 1 } else { id });
                    let related = if cells[2] == "demo.buyer" {
                        json!(partner)
                    } else {
                        Value::Null
                    };
                    let name = if self.conflict {
                        json!("different")
                    } else {
                        cells[1].clone()
                    };
                    rows.push(json!({"xid":xid,"id":id,"company_id":[company,"Demo"],"partner_id":related,"name":name}));
                }
                if self.lose_response {
                    return None;
                }
                json!({"ids":ids,"messages":[]})
            }
            _ => panic!("Unexpected RPC"),
        })
    }
}

fn request(mut stream: TcpStream, data: &Mutex<Data>) {
    stream
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    let mut input = BufReader::new(&stream);
    let mut lines = input.by_ref().lines();
    let line = lines.next().unwrap().unwrap();
    let method = line
        .split_whitespace()
        .nth(1)
        .unwrap()
        .rsplit('/')
        .next()
        .unwrap();
    let mut headers = std::collections::HashMap::new();
    for line in lines {
        let line = line.unwrap();
        if line.is_empty() {
            break;
        }
        let (k, v) = line.split_once(':').unwrap();
        headers.insert(k.to_ascii_lowercase(), v.trim().to_owned());
    }
    let mut bytes = vec![0; headers["content-length"].parse().unwrap()];
    input.read_exact(&mut bytes).unwrap();
    let reply = data.lock().unwrap().reply(
        &headers["x-erp-database"],
        headers.get("idempotency-key").map(String::as_str),
        method,
        serde_json::from_slice(&bytes).unwrap(),
    );
    if let Some(value) = reply {
        let body = value.to_string();
        write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
    }
}

struct Fixture {
    dir: tempfile::TempDir,
    plan: Plan,
    data: Arc<Mutex<Data>>,
    thread: Option<thread::JoinHandle<()>>,
}

const PACKET: &str = "name,id,partner_id/id\nFirst,demo.one,demo.buyer\nSecond,demo.two,\n";

impl Fixture {
    fn new() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let plan = plan(&format!("http://{}", listener.local_addr().unwrap()));
        let data = Arc::new(Mutex::new(Data::default()));
        let copy = Arc::clone(&data);
        let thread = thread::spawn(move || {
            for stream in listener.incoming() {
                let stream = stream.unwrap();
                if stream.peek(&mut [0]).unwrap() == 0 {
                    break;
                }
                request(stream, &copy);
            }
        });
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("packet.csv"), PACKET).unwrap();
        Self {
            plan,
            data,
            thread: Some(thread),
            dir,
        }
    }
    fn run(&self, mode: Mode) -> Result<u64, String> {
        self.progress(mode, |_, _| Ok(()))
    }
    fn progress(
        &self,
        mode: Mode,
        progress: impl FnMut(u64, u64) -> Result<(), String>,
    ) -> Result<u64, String> {
        deliver(
            &self.plan,
            &self.dir.path().join("packet.csv"),
            self.dir.path(),
            mode,
            (
                &format!(
                    "{:x}",
                    Sha256::digest(fs::read(self.dir.path().join("packet.csv")).unwrap())
                ),
                None,
            ),
            progress,
            |_| Ok("synthetic".into()),
        )
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = TcpStream::connect(self.plan.qa.url.trim_start_matches("http://"));
        if let Some(handle) = self.thread.take() {
            let result = handle.join();
            if !thread::panicking() {
                result.unwrap();
            }
        }
    }
}

#[test]
fn mismatched_load_response_never_becomes_a_success_on_retry() {
    let f = Fixture::new();
    f.data.lock().unwrap().wrong_id = true;
    assert!(f.run(Mode::Qa).unwrap_err().contains("identity mismatch"));
    f.data.lock().unwrap().wrong_id = false;
    assert!(f.run(Mode::Qa).unwrap_err().contains("identity differs"));
    assert!(f.run(Mode::Apply).is_err());
    assert_eq!(f.data.lock().unwrap().loads.len(), 1);
}

#[test]
fn cross_company_reference_prevents_the_load() {
    let f = Fixture::new();
    f.data.lock().unwrap().other_company = true;
    assert!(f.run(Mode::Qa).unwrap_err().contains("another company"));
    assert!(f.data.lock().unwrap().loads.is_empty());
}

#[test]
fn a_secondary_company_reference_must_match_the_selected_company() {
    let f = Fixture::new();
    f.data.lock().unwrap().company_reference = true;
    assert!(f.run(Mode::Qa).unwrap_err().contains("another company"));
    assert!(f.data.lock().unwrap().loads.is_empty());
}

#[test]
fn legacy_receipt_cannot_move_to_a_new_snapshot_generation_or_namespace() {
    let f = Fixture::new();
    let dir = f.dir.path();
    let sha = format!("{:x}", Sha256::digest(PACKET.as_bytes()));
    let run = |mode, history| {
        deliver(
            &f.plan,
            &dir.join("packet.csv"),
            dir,
            mode,
            (&sha, history),
            |_, _| Ok(()),
            |_| Ok("synthetic".into()),
        )
    };
    let base = Some(["namespace", "snapshot", "generation"]);
    assert_eq!(run(Mode::Qa, base), Ok(2));
    assert!(qa_verified(&f.plan, dir, (&sha, base)));
    for changed in [
        None,
        Some(["other", "snapshot", "generation"]),
        Some(["namespace", "other", "generation"]),
        Some(["namespace", "snapshot", "other"]),
    ] {
        assert!(!qa_verified(&f.plan, dir, (&sha, changed)));
        assert!(run(Mode::Apply, changed).is_err());
    }
    assert_eq!(f.data.lock().unwrap().loads.len(), 2);
    assert_eq!(run(Mode::Apply, base), Ok(2));
}

#[test]
fn exact_qa_gate_company_scoped_delivery_and_read_only_reconciliation() {
    let mut f = Fixture::new();
    let fingerprint = format!("{:x}", Sha256::digest(PACKET.as_bytes()));
    assert!(!qa_verified(&f.plan, f.dir.path(), (&fingerprint, None)));
    assert_eq!(f.dir.path().read_dir().unwrap().count(), 1);
    assert!(
        run_checked(
            &f.plan,
            &f.dir.path().join("packet.csv"),
            f.dir.path(),
            Mode::Qa,
            "changed",
            |_, _| Ok(())
        )
        .unwrap_err()
        .contains("changed")
    );
    assert!(f.run(Mode::Apply).unwrap_err().contains("QA"));
    assert!(f.run(Mode::Reconcile).is_err());
    assert_eq!(f.run(Mode::Qa), Ok(2));
    assert!(qa_verified(&f.plan, f.dir.path(), (&fingerprint, None)));
    assert!(!qa_verified(&f.plan, f.dir.path(), ("changed", None)));
    f.plan.target.as_mut().unwrap().company = 3;
    assert!(f.run(Mode::Apply).is_err());
    f.plan.target.as_mut().unwrap().company = 2;
    let packet = f.dir.path().join("packet.csv");
    fs::write(&packet, PACKET.replace("First", "Changed")).unwrap();
    assert!(f.run(Mode::Apply).is_err());
    fs::write(&packet, PACKET).unwrap();
    assert_eq!(f.run(Mode::Apply), Ok(2));
    assert_eq!(f.run(Mode::Apply), Ok(2));
    assert_eq!(f.run(Mode::Reconcile), Ok(2));
    let receipt = fs::read_to_string(f.dir.path().join("delivery-v1.json")).unwrap();
    for private in [
        "First",
        "buyer",
        "stage",
        "synthetic",
        "demo.one",
        "127.0.0.1",
    ] {
        assert!(!receipt.contains(private));
    }
    let mut data = f.data.lock().unwrap();
    assert_eq!(data.loads.len(), 4);
    assert_eq!(data.loads.iter().collect::<HashSet<_>>().len(), 4);
    assert_eq!(data.rows[0][0]["partner_id"], 500);
    assert_eq!(data.rows[1][0]["partner_id"], 1000);
    data.rows[1][0]["company_id"] = json!(1);
    drop(data);
    assert!(f.run(Mode::Reconcile).is_err());
    f.data.lock().unwrap().rows[1][0]["company_id"] = json!(2);
    f.data.lock().unwrap().rows[1][0]["id"] = json!(999);
    assert!(f.run(Mode::Apply).is_err());
    assert_eq!(f.data.lock().unwrap().loads.len(), 4);
}

#[test]
fn lost_response_requires_verified_readback_and_never_replays_the_batch() {
    let f = Fixture::new();
    f.data.lock().unwrap().lose_response = true;
    assert!(f.run(Mode::Qa).is_err());
    assert!(f.run(Mode::Apply).is_err());
    let mut data = f.data.lock().unwrap();
    let inserted = data.rows[0].pop().unwrap();
    data.lose_response = false;
    drop(data);
    assert!(f.run(Mode::Qa).is_err());
    let mut data = f.data.lock().unwrap();
    assert_eq!(data.loads.len(), 1);
    data.rows[0].push(inserted);
    drop(data);
    assert_eq!(f.run(Mode::Qa), Ok(2));
    assert_eq!(f.data.lock().unwrap().loads.len(), 2);
}

#[test]
fn lost_response_cannot_rebind_a_pre_existing_row_in_a_mixed_batch() {
    let mut f = Fixture::new();
    f.plan.batch_size = 2;
    let mut data = f.data.lock().unwrap();
    data.rows[0].push(json!({"xid":"one","id":777,"name":"First","company_id":1,"partner_id":500}));
    data.lose_response = true;
    drop(data);
    assert!(f.run(Mode::Qa).is_err());
    let mut data = f.data.lock().unwrap();
    data.lose_response = false;
    data.rows[0][0]["id"] = json!(778);
    drop(data);
    assert!(f.run(Mode::Qa).unwrap_err().contains("identity changed"));
    f.data.lock().unwrap().rows[0][0]["id"] = json!(777);
    assert_eq!(f.run(Mode::Qa), Ok(2));
    assert_eq!(f.data.lock().unwrap().loads.len(), 1);
}

#[test]
fn old_pending_receipt_without_any_identity_proof_requires_review() {
    let f = Fixture::new();
    f.data.lock().unwrap().lose_response = true;
    assert!(f.run(Mode::Qa).is_err());
    let path = f.dir.path().join("delivery-v1.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    state["qa"].as_object_mut().unwrap().remove("pending_prior");
    fs::write(path, state.to_string()).unwrap();
    assert!(
        f.run(Mode::Qa)
            .unwrap_err()
            .contains("lacks identity evidence")
    );
    assert_eq!(f.data.lock().unwrap().loads.len(), 1);
}

#[test]
fn reject_invalid_packets_and_mismatched_readback_before_any_further_writes() {
    let f = Fixture::new();
    for invalid in [
        PACKET.replace("demo.two", "demo.one"),
        PACKET.replace("demo.buyer", "23"),
        PACKET.replace("Second", ""),
    ] {
        fs::write(f.dir.path().join("packet.csv"), invalid).unwrap();
        assert!(f.run(Mode::Qa).is_err());
    }
    assert!(f.data.lock().unwrap().loads.is_empty());
    fs::write(f.dir.path().join("packet.csv"), PACKET).unwrap();
    f.data.lock().unwrap().conflict = true;
    assert!(f.run(Mode::Qa).is_err());
    assert!(f.run(Mode::Qa).is_err());
    assert_eq!(f.data.lock().unwrap().loads.len(), 1);
}

#[test]
fn stop_at_batch_boundary_then_resume_with_an_independent_qa_check() {
    let mut f = Fixture::new();
    f.plan.target = None;
    assert!(
        f.progress(Mode::Qa, |n, _| if n == 1 {
            Err("stop".into())
        } else {
            Ok(())
        })
        .is_err()
    );
    assert_eq!(f.data.lock().unwrap().loads.len(), 1);
    assert!(f.run(Mode::Reconcile).is_err());
    assert_eq!(f.run(Mode::Qa), Ok(2));
    assert_eq!(f.run(Mode::Reconcile), Ok(2));
    assert_eq!(f.data.lock().unwrap().loads.len(), 2);
    assert!(f.run(Mode::Apply).is_err());
}

#[test]
fn closed_policy_and_private_single_writer() {
    for model in [
        "stock.quant",
        "account.move",
        "account.payment",
        "approval.request",
        "ir.model.data",
    ] {
        let mut p = plan("http://127.0.0.1");
        p.model = model.into();
        assert!(p.validate().is_err());
    }
    assert!(plan("https://example.invalid").validate().is_err());
    let mut p = plan("http://127.0.0.1");
    p.target.as_mut().unwrap().database = "qa".into();
    assert!(p.validate().is_err());
    for forbidden in [
        "company_id",
        "state",
        "state/id",
        "status",
        "sale_state",
        "approval_rule",
        "partner_id/.id",
        "id",
    ] {
        assert!(Columns::new(StringRecord::from(vec!["id", forbidden])).is_err());
    }
    let dir = tempfile::tempdir().unwrap();
    let _held = Journal::open(dir.path()).unwrap();
    assert!(Journal::open(dir.path()).is_err());
    drop(_held);
    fs::write(dir.path().join("delivery-v1.json"), "{}").unwrap();
    assert!(Journal::open(dir.path()).is_err());
}

#[test]
fn a_failed_qa_recheck_invalidates_a_previous_success() {
    let f = Fixture::new();
    assert_eq!(f.run(Mode::Qa), Ok(2));
    let sha = format!("{:x}", Sha256::digest(PACKET.as_bytes()));
    assert!(qa_verified(&f.plan, f.dir.path(), (&sha, None)));
    assert!(
        deliver(
            &f.plan,
            &f.dir.path().join("packet.csv"),
            f.dir.path(),
            Mode::Qa,
            (&sha, None),
            |_, _| Ok(()),
            |_| Err("missing".into())
        )
        .is_err()
    );
    assert!(!qa_verified(&f.plan, f.dir.path(), (&sha, None)));
    assert!(f.run(Mode::Apply).is_err());
    assert_eq!(f.run(Mode::Qa), Ok(2));
    assert!(qa_verified(&f.plan, f.dir.path(), (&sha, None)));
    assert_eq!(f.data.lock().unwrap().loads.len(), 2);
}

#[test]
fn conflict_in_last_batch_stops_before_first_write() {
    let f = Fixture::new();
    f.data.lock().unwrap().rows[0]
        .push(json!({"xid":"two","id":777,"name":"Changed","company_id":1,"partner_id":500}));
    assert!(f.run(Mode::Qa).is_err());
    assert!(f.data.lock().unwrap().loads.is_empty());
}
