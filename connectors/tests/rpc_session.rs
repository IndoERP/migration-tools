//! Synthetic loopback server permits exactly one TCP connection for the run.
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    process::{Command, Stdio},
    sync::mpsc::channel,
    thread,
    time::{Duration, Instant},
};

const WAIT: Duration = Duration::from_secs(5);

fn rpc(socket: &mut BufReader<TcpStream>, sequence: u64, result: Value) -> Value {
    let mut headers = socket.by_ref().lines();
    assert_eq!(headers.next().unwrap().unwrap(), "POST /jsonrpc HTTP/1.1");
    let mut length = None;
    for line in headers {
        let line = line.unwrap();
        if line.is_empty() {
            break;
        }
        let (name, value) = line.split_once(':').unwrap();
        if name.eq_ignore_ascii_case("content-length") {
            length = Some(value.trim().parse::<usize>().unwrap());
        }
    }
    let mut body = vec![0; length.unwrap()];
    socket.read_exact(&mut body).unwrap();
    let mut message: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(message["id"], sequence);
    let response = json!({"jsonrpc":"2.0","id":sequence,"result":result}).to_string();
    write!(socket.get_mut(),
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{response}",
        response.len()).unwrap();
    message["params"].take()
}

fn exercise(reject: Option<Value>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    listener.set_nonblocking(true).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_erp-migration-connect"))
        .arg("--rpc-session")
        .env("SAMPLE_LOGIN", "private-reader")
        .env("SAMPLE_PASSWORD", "private-value")
        .env("SAMPLE_UID", "99")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (sender, replies) = channel();
    let reader = thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let text = line.unwrap();
            assert!(!text.contains("private"));
            sender
                .send(serde_json::from_str::<Value>(&text).unwrap())
                .unwrap();
        }
    });
    let check = json!({"operation":"rpc_check","config":{"type":"odoo-rpc","url":url,
        "database":"demo","login_env":"SAMPLE_LOGIN","password_env":"SAMPLE_PASSWORD",
        "uid_env":"SAMPLE_UID","context":{"allowed_company_ids":[2,3]}}});
    writeln!(input, "{check}").unwrap();
    let deadline = Instant::now() + WAIT;
    let socket = loop {
        match listener.accept() {
            Ok((socket, _)) => break socket,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(5));
            }
            _ => panic!("Expected an authentication request"),
        }
    };
    drop(listener);
    socket.set_nonblocking(false).unwrap();
    socket.set_read_timeout(Some(WAIT)).unwrap();
    let mut socket = BufReader::new(socket);
    let login = rpc(&mut socket, 1, json!(7));
    assert_eq!(login["method"], "authenticate");
    assert_eq!(replies.recv_timeout(WAIT).unwrap(), json!({"value":7}));
    let mut page = json!({"operation":"rpc_read","entity":"x.item","field":"search_read",
        "body":{"args":[[]],"kwargs":{"limit":1}}});
    for offset in 0..2 {
        let kwargs = &mut page["body"]["kwargs"];
        kwargs["offset"] = json!(offset);
        if offset == 0 {
            kwargs["context"] = json!({"allowed_company_ids":[3]});
        } else {
            kwargs.as_object_mut().unwrap().remove("context");
        }
        writeln!(input, "{page}").unwrap();
        let rows = json!([{"id":offset+1}]);
        let params = rpc(&mut socket, offset + 2, rows.clone());
        assert_eq!(params["method"], "execute_kw");
        assert_eq!(params["args"][1], 7);
        let allowed = &params["args"][6]["context"]["allowed_company_ids"];
        assert_eq!(
            allowed,
            &if offset == 0 {
                json!([3])
            } else {
                json!([2, 3])
            }
        );
        assert_eq!(replies.recv_timeout(WAIT).unwrap(), json!({"value":rows}));
    }
    let failed = reject.is_some();
    if let Some(changes) = reject {
        page.as_object_mut()
            .unwrap()
            .extend(changes.as_object().unwrap().clone());
        writeln!(input, "{page}").unwrap();
        let error = replies.recv_timeout(WAIT).unwrap();
        assert!(error["error"].is_string() && error.get("value").is_none());
    }
    drop(input);
    let result = child.wait_with_output().unwrap();
    assert_eq!(result.status.success(), !failed);
    assert!(result.stderr.is_empty());
    reader.join().unwrap();
    assert!(replies.try_recv().is_err());
}

#[test]
fn rpc_session_authenticates_once_reuses_http_and_flushes_each_page() {
    exercise(None);
}

#[test]
fn rpc_session_rejects_config_changes_writes_and_scope_expansion() {
    for changes in [
        json!({"config":{"url":"private-url"}}),
        json!({"field":"create"}),
        json!({"body":{"args":[[]],"kwargs":{"context":{"allowed_company_ids":[4]}}}}),
    ] {
        exercise(Some(changes));
    }
}
