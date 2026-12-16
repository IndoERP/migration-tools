use super::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::thread;
use std::time::Instant;

fn request(operation: &str) -> Request {
    Request {
        config: json!({"type":"erpforall","url":"http://127.0.0.1:1","database":"sample_db"}),
        company: Some(json!(4)),
        operation: operation.into(),
        entity: "res.partner".into(),
        body: json!({}),
        ..Request::default()
    }
}

fn load() -> Request {
    Request {
        fields: vec!["name".into()],
        body: json!({"data":[["demo.partner","Example"]]}),
        key: json!("import-1"),
        allow_write: true,
        ..request("load")
    }
}

fn invoke(req: &Request) -> Reply {
    Target::new(req, "synthetic".into())?.execute(req)
}

#[derive(Debug, PartialEq)]
struct Post {
    path: String,
    key: Option<String>,
    bytes: Vec<u8>,
}

impl Post {
    fn body(&self) -> Value {
        serde_json::from_slice(&self.bytes).unwrap()
    }
}

// Use the real HTTP client against a local, synthetic virtual host. A missed
// request must fail quickly instead of leaving a test waiting on accept().
fn run(mut req: Request, replies: Vec<(u16, Value)>) -> (Reply, Vec<Post>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let host = format!("tenant.localhost:{}", listener.local_addr().unwrap().port());
    req.config["url"] = json!(format!("http://{host}/prefix/"));
    let server = thread::spawn(move || {
        let mut posts = vec![];
        for (status, body) in replies {
            let deadline = Instant::now() + Duration::from_secs(4);
            let mut stream = loop {
                match listener.accept() {
                    Ok((s, _)) => break s,
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(2))
                    }
                    _ => panic!("Expected a target request"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(4)))
                .unwrap();
            let mut reader = BufReader::new(&stream);
            let mut lines = reader.by_ref().lines();
            let line = lines.next().unwrap().unwrap();
            let path = line
                .strip_prefix("POST /prefix/erp/json/2/")
                .unwrap()
                .strip_suffix(" HTTP/1.1")
                .unwrap()
                .to_owned();
            let mut headers = BTreeMap::new();
            for line in lines {
                let line = line.unwrap();
                if line.is_empty() {
                    break;
                }
                let (k, v) = line.split_once(':').unwrap();
                headers.insert(k.to_ascii_lowercase(), v.trim().to_owned());
            }
            assert_eq!(headers["host"], host);
            assert!(headers["authorization"] == "Bearer synthetic");
            assert_eq!(headers["content-type"], "application/json");
            assert_eq!(headers["x-erp-database"], "sample_db");
            let mut bytes = vec![0; headers["content-length"].parse().unwrap()];
            reader.read_exact(&mut bytes).unwrap();
            let post = Post {
                path,
                bytes,
                key: headers.remove("idempotency-key"),
            };
            assert_eq!(post.body()["context"]["allowed_company_ids"], json!([4]));
            assert_eq!(post.body()["context"]["active_test"], false);
            posts.push(post);
            if status == 0 {
                continue;
            }
            let body = if body.is_string() {
                body.as_str().unwrap().to_owned()
            } else {
                body.to_string()
            };
            let retry = if status == 429 && body == "defer" {
                90
            } else {
                0
            };
            write!(stream,"HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nLocation: /different\r\nRetry-After: {retry}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        }
        posts
    });
    let result = invoke(&req);
    (result, server.join().unwrap())
}

#[test]
fn refuses_unsafe_endpoints_headers_and_settings_before_network() {
    for url in [
        "http://localhost.example",
        "http://localhost@a.localhost",
        "http://.localhost",
        "http://a..localhost",
        "http://under_score.localhost",
        "https://user@example.invalid",
        "https://example.invalid?x=y",
        "https://example.invalid#x",
    ] {
        let mut req = request("fields");
        req.config["url"] = json!(url);
        assert!(Target::new(&req, "synthetic".into()).is_err());
    }
    for company in [
        None,
        Some(json!(true)),
        Some(json!([1, 2])),
        Some(json!(0)),
        Some(json!(-1)),
    ] {
        let req = Request {
            company,
            ..request("fields")
        };
        assert!(Target::new(&req, "synthetic".into()).is_err());
    }
    let mut req = request("fields");
    assert!(Target::new(&req, "x\r\ny".into()).is_err());
    for (key, value) in [
        ("database", json!("bad\nheader")),
        ("preserve_project_stages", json!("yes")),
        ("empty_relation_defaults", json!({"x":[] })),
        (
            "empty_relation_defaults",
            json!({"res.partner":["child_ids/name"]}),
        ),
    ] {
        req.config[key] = value;
        assert!(Target::new(&req, "synthetic".into()).is_err());
        req.config.as_object_mut().unwrap().remove(key);
    }
    let mut emitted = false;
    assert!(
        execute(&req, &mut |_| {
            emitted = true;
            Ok(())
        })
        .is_err()
    );
    assert!(!emitted);
}

#[test]
fn requires_operator_and_key_even_for_low_level_calls() {
    for method in ["load", "write", "custom_apply", "erp_read_values"] {
        let mut req = Request {
            field: method.into(),
            ..request("call")
        };
        req.key = json!("import-2");
        assert!(invoke(&req).unwrap_err().contains("authorization"));
        req.allow_write = true;
        req.key = Value::Null;
        assert!(invoke(&req).unwrap_err().contains("idempotency"));
    }
    let mut req = load();
    req.allow_write = false;
    assert!(invoke(&req).unwrap_err().contains("authorization"));
    let req = Request {
        entity: "bad/../model".into(),
        ..request("fields")
    };
    assert!(invoke(&req).unwrap_err().contains("model"));
    let req = Request {
        field: "search/../write".into(),
        ..request("call")
    };
    assert!(invoke(&req).unwrap_err().contains("RPC"));
}

#[test]
fn context_is_owned_by_the_operator_for_reads_and_writes() {
    let req = Request {
        field: "erp_read_values".into(),
        entity: "ir.config.setting".into(),
        body: json!({"context":{"allowed_company_ids":[7],"check_move_validity":false}}),
        ..request("call")
    };
    let (reply, requests) = run(req, vec![(200, json!({}))]);
    assert_eq!(reply.unwrap(), json!({}));
    assert_eq!(
        requests[0].body()["context"],
        json!({"allowed_company_ids":[4],"active_test":false})
    );
    assert!(requests[0].key.is_none());
}

#[test]
fn only_rate_limit_is_replayed_with_identical_body_and_key() {
    let (reply, requests) = run(
        load(),
        vec![
            (429, json!({})),
            (200, json!({"ids":[11],"messages":[{"type":"warning"}]})),
        ],
    );
    assert_eq!(reply.unwrap(), json!([[11], 1]));
    assert_eq!(requests[0], requests[1]);
    assert_eq!(requests[0].key.as_deref(), Some("import-1"));
    assert_eq!(requests[0].path, "res.partner/load");
    assert_eq!(requests[0].body()["fields"], json!(["id", "name"]));
    assert_eq!(requests[0].body()["data"], load().body["data"]);
    assert_eq!(retry_delay(None, 4), Some(Duration::from_secs(8)));
    assert_eq!(
        retry_delay(Some("1.25"), 0),
        Some(Duration::from_millis(1250))
    );
    assert_eq!(
        retry_delay(Some("invalid"), 0),
        Some(Duration::from_millis(500))
    );
    let future = httpdate::fmt_http_date(SystemTime::now() + Duration::from_secs(120));
    assert_eq!(retry_delay(Some(&future), 0), None);
}

#[test]
fn errors_are_redacted_and_uncertain_outcomes_never_replayed() {
    for (status, body, expected) in [
        (0, json!(null), UNCONFIRMED),
        (200, json!("malformed"), UNCONFIRMED),
        (302, json!("private"), "HTTP 302"),
        (413, json!("private"), REFUSED),
        (429, json!("defer"), "HTTP 429"),
        (502, json!("private"), "HTTP 502"),
        (
            200,
            json!({"ids":false,"messages":[{"type":"error","message":"private"}]}),
            BATCH,
        ),
        (200, json!({"ids":[false]}), BATCH),
        (200, json!({"ids":[]}), BATCH),
        (
            200,
            json!({"ids":[1],"messages":[{"type":"error","message":"private"}]}),
            BATCH,
        ),
    ] {
        let err = run(load(), vec![(status, body)]).0.unwrap_err();
        assert!(err.contains(expected), "{err}");
        assert!(!err.contains("private") && !err.contains("Example") && !err.contains("synthetic"));
    }
}

#[test]
fn validates_import_rights_and_field_metadata() {
    let (ok, posts) = run(request("rights"), vec![(200, json!({"import":true}))]);
    assert_eq!(ok.unwrap(), Value::Null);
    assert_eq!(posts[0].path, "res.partner/erp_impex_rights");
    for value in [json!(1), json!("true"), json!(false), Value::Null] {
        assert!(
            run(request("rights"), vec![(200, json!({"import":value}))])
                .0
                .is_err()
        );
    }
    assert!(run(request("fields"), vec![(200, json!([]))]).0.is_err());
    let fields = json!({"name":{"type":"char"}});
    let (ok, posts) = run(request("fields"), vec![(200, fields.clone())]);
    assert_eq!(ok.unwrap(), fields);
    assert_eq!(posts[0].path, "res.partner/fields_get");
    assert_eq!(
        posts[0].body()["attributes"],
        json!(["type", "readonly", "required", "relation", "string"])
    );
}

#[test]
fn external_ids_are_deduplicated_chunked_and_checked() {
    let mut req = request("ids");
    req.ids = (0..201).map(|i| json!(format!("demo.row{i:03}"))).collect();
    req.ids.push(json!("demo.row000"));
    req.ids.push(json!("extra.row000"));
    let row = json!({"name":"row000","model":"res.partner","res_id":21});
    let (reply, posts) = run(
        req,
        vec![(200, json!([row])), (200, json!([])), (200, json!([row]))],
    );
    assert_eq!(reply.unwrap(), json!({"demo.row000":21,"extra.row000":21}));
    assert_eq!(posts[0].path, "ir.model.data/search_read");
    assert_eq!(posts[0].body()["limit"], 200);
    assert_eq!(
        posts[1].body()["domain"][1],
        json!(["name", "in", ["row200"]])
    );
    assert_eq!(
        posts[2].body()["domain"][0],
        json!(["module", "=", "extra"])
    );
    for invalid in [
        json!([row, row]),
        json!([{"name":"row000","model":"other","res_id":21}]),
        json!([{"name":"row000","model":"res.partner","res_id":true}]),
        json!([{"name":"row001","model":"res.partner","res_id":22}]),
    ] {
        let req = Request {
            ids: vec![json!("demo.row000")],
            ..request("ids")
        };
        assert_eq!(run(req, vec![(200, invalid)]).0.unwrap_err(), XML_IDS);
    }
    let req = Request {
        ids: vec![json!("unqualified")],
        ..request("ids")
    };
    assert!(invoke(&req).unwrap_err().contains("Qualified"));
}

#[test]
fn read_back_keeps_all_records_and_detects_partial_or_wrong_results() {
    let records = || Request {
        fields: ["name", "active", "id", "name"].map(String::from).into(),
        ids: vec![json!(19), json!(21)],
        ..request("records")
    };
    let rows = json!([{"id":21,"name":"Example"},{"id":19,"active":false}]);
    let (reply, posts) = run(records(), vec![(200, rows.clone())]);
    assert_eq!(reply.unwrap(), json!({"21":rows[0],"19":rows[1]}));
    assert_eq!(posts[0].body()["fields"], json!(["id", "active", "name"]));
    assert_eq!(posts[0].body()["ids"], json!([19, 21]));
    for invalid in [
        json!([{"id":19}]),
        json!([{"id":19},{"id":19}]),
        json!([{"id":19},{"id":22}]),
        json!([{"id":19},{"id":true}]),
    ] {
        assert_eq!(run(records(), vec![(200, invalid)]).0.unwrap_err(), RECORDS);
    }
    assert_eq!(invoke(&request("records")).unwrap(), json!({}));
}

#[test]
fn empty_defaults_require_a_flat_import_and_verified_many2one() {
    let configured = || {
        let mut req = load();
        req.config["empty_relation_defaults"] = json!({"res.partner":["parent_id"]});
        req.fields.push("parent_id/id".into());
        req.body = json!({"data":[["demo.partner","Example",""]]});
        req
    };
    let success = json!({"ids":[8]});
    let (reply, posts) = run(
        configured(),
        vec![
            (200, json!({"parent_id":{"type":"many2one"}})),
            (200, success.clone()),
        ],
    );
    assert_eq!(reply.unwrap(), json!([[8], 0]));
    assert_eq!(posts[0].path, "res.partner/fields_get");
    assert_eq!(posts[1].body()["context"]["default_parent_id"], false);
    let mut populated = configured();
    populated.body["data"][0][2] = json!("demo.parent");
    let (reply, posts) = run(populated, vec![(200, success)]);
    assert!(reply.is_ok());
    assert!(
        posts[0].body()["context"]
            .get("default_parent_id")
            .is_none()
    );
    let err = run(
        configured(),
        vec![(200, json!({"parent_id":{"type":"char"}}))],
    )
    .0
    .unwrap_err();
    assert!(err.contains("many2one"));
    let mut nested = configured();
    nested.fields[0] = "child_ids/name".into();
    assert!(invoke(&nested).unwrap_err().contains("flat"));
}

#[test]
fn project_stages_require_installed_supported_version() {
    let configured = || {
        let mut req = load();
        req.config["preserve_project_stages"] = json!(true);
        req.entity = "project.project".into();
        req
    };
    let (reply, posts) = run(
        configured(),
        vec![
            (200, json!([{"latest_version":"1.4.0"}])),
            (200, json!({"ids":[7]})),
        ],
    );
    assert!(reply.is_ok());
    assert_eq!(posts[0].path, "ir.module.module/search_read");
    assert_eq!(
        posts[0].body()["domain"],
        json!([["name", "=", "project"], ["state", "=", "installed"]])
    );
    assert_eq!(
        posts[1].body()["context"]["project_skip_default_stages"],
        true
    );
    for modules in [
        json!([]),
        json!([{"latest_version":"1.3"}]),
        json!([{"latest_version":"1.4beta"}]),
    ] {
        assert_eq!(
            run(configured(), vec![(200, modules)]).0.unwrap_err(),
            STAGES
        );
    }
}

#[test]
fn draft_context_requires_authorized_identified_journal_lines() {
    let mut req = Request {
        operation: "call".into(),
        field: "load".into(),
        assembling_journal: true,
        body: json!({"fields":["id","line_ids/id","line_ids/balance"],"data":[["demo.move","demo.line","2"]]}),
        ..load()
    };
    assert_eq!(invoke(&req).unwrap_err(), DRAFT);
    req.entity = "account.move".into();
    req.body["fields"][2] = json!("name");
    assert_eq!(invoke(&req).unwrap_err(), DRAFT);
    req.body["fields"][2] = json!("line_ids/balance");
    req.allow_write = false;
    assert!(invoke(&req).unwrap_err().contains("authorization"));
    req.allow_write = true;
    let (reply, posts) = run(req, vec![(200, json!({"ids":[8]}))]);
    assert_eq!(reply.unwrap(), json!({"ids":[8]}));
    assert_eq!(posts[0].path, "account.move/load");
    assert_eq!(posts[0].body()["context"]["check_move_validity"], false);
}

mod history;
