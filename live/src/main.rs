//! Read sanitized JSON lines from the migration runner and serve local progress until EOF.
#![forbid(unsafe_code)]

use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{self, BufRead, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const STAGES: [&str; 7] = [
    "source",
    "stage",
    "dry-run",
    "apply",
    "resume",
    "reconcile",
    "audit",
];
const MAX_COUNT: u64 = (1 << 53) - 1;
const TICK: Duration = Duration::from_millis(200);
const WINDOW: Duration = Duration::from_secs(5);
const MAX_LINE: u64 = 1024;
const MAX_PAGE: u64 = 16 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Progress {
    stage: String,
    entity: String,
    count: u64,
    done: bool,
}

fn parse(line: &[u8]) -> Option<Progress> {
    if line.len() > MAX_LINE as usize || line.trim_ascii_start().first() != Some(&b'{') {
        return None;
    }
    let event: Progress = serde_json::from_slice(line).ok()?;
    let valid = match event.stage.as_str() {
        "start" | "failed" | "complete" => {
            event.entity == "other" && event.count == 0 && event.done == (event.stage != "start")
        }
        stage => {
            STAGES.contains(&stage)
                && event.count <= MAX_COUNT
                && (1..=80).contains(&event.entity.len())
                && event
                    .entity
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        }
    };
    valid.then_some(event)
}

struct Run {
    status: &'static str,
    latest: Progress,
    started: Instant,
    updated: Instant,
    totals: BTreeMap<String, u64>,
    cursors: HashMap<(String, String), u64>,
    // Store at most one sample per tick in a short window, independent of input frequency.
    samples: VecDeque<(Instant, u64)>,
    advanced: Option<Instant>,
}

impl Run {
    fn new(now: Instant) -> Self {
        Self {
            status: "waiting",
            latest: Progress {
                stage: "start".into(),
                entity: "other".into(),
                count: 0,
                done: false,
            },
            started: now,
            updated: now,
            totals: STAGES.map(|stage| (stage.to_owned(), 0)).into(),
            cursors: HashMap::new(),
            samples: VecDeque::new(),
            advanced: None,
        }
    }

    fn accept(&mut self, line: &[u8], now: Instant) {
        if !matches!(self.status, "running" | "waiting") {
            return;
        }
        let Some(event) = parse(line) else {
            self.interrupt(now);
            return;
        };
        match event.stage.as_str() {
            "start" if self.status == "waiting" => {
                self.status = "running";
                self.started = now;
            }
            "failed" => self.status = "failed",
            "complete" if self.status == "running" => self.status = "complete",
            stage if STAGES.contains(&stage) && self.status == "running" => {
                // A zero start marker opens a new stream, even for a reused alias.
                let key = (event.stage.clone(), event.entity.clone());
                let previous = if event.count == 0 && !event.done {
                    0
                } else {
                    self.cursors.get(&key).copied().unwrap_or_default()
                };
                let Some(delta) = event.count.checked_sub(previous) else {
                    self.interrupt(now);
                    return;
                };
                let before = self.totals[stage];
                if delta > MAX_COUNT - before
                    || (self.cursors.len() >= 10_000 && !self.cursors.contains_key(&key))
                {
                    self.interrupt(now);
                    return;
                }
                if self.latest.stage != stage {
                    self.samples.clear();
                    self.samples.push_back((now, before));
                    self.advanced = None;
                }
                if delta > 0 {
                    self.advanced = Some(now);
                    self.totals.insert(event.stage.clone(), before + delta);
                    while self.samples.len() > 1 && now - self.samples[1].0 >= WINDOW {
                        self.samples.pop_front();
                    }
                    if self.samples.back().is_some_and(|(at, _)| now - *at >= TICK) {
                        self.samples.push_back((now, before + delta));
                    }
                }
                self.cursors.insert(key, event.count);
            }
            _ => {
                self.interrupt(now);
                return;
            }
        }
        self.updated = now;
        self.latest = event;
    }

    fn interrupt(&mut self, now: Instant) {
        self.status = "interrupted";
        self.updated = now;
        self.latest.done = true;
    }

    fn rate(&self, now: Instant) -> f64 {
        if self.status != "running"
            || self.latest.done
            || !self.advanced.is_some_and(|at| now - at < WINDOW)
        {
            return 0.0;
        }
        let Some(&(at, count)) = self.samples.front() else {
            return 0.0;
        };
        let dt = (now - at).as_secs_f64();
        if dt == 0.0 {
            return 0.0;
        }
        (self.totals[&self.latest.stage] - count) as f64 / dt
    }

    fn snapshot(&self, now: Instant) -> Value {
        let end = if self.status == "running" {
            now
        } else {
            self.updated
        };
        json!({
            "status": self.status, "stage": self.latest.stage, "entity": self.latest.entity,
            "count": self.latest.count, "totals": self.totals, "done": self.latest.done,
            "seconds": (end - self.started).as_secs_f64(), "age": (now - self.updated).as_secs_f64(),
            "rate": self.rate(now),
        })
    }
}

struct Local {
    host: String,
    page: Vec<u8>,
    run: Mutex<Run>,
}

fn route<'a>(raw: &'a [u8], host: &str) -> Option<&'a str> {
    let mut headers = [httparse::EMPTY_HEADER; 48];
    let mut req = httparse::Request::new(&mut headers);
    if req.parse(raw).ok()? != httparse::Status::Complete(raw.len()) || req.method != Some("GET") {
        return None;
    }
    let mut valid_host = false;
    for header in req.headers.iter() {
        match header.name.to_ascii_lowercase().as_str() {
            "host" if !valid_host && header.value == host.as_bytes() => valid_host = true,
            "origin" if header.value == format!("http://{host}").as_bytes() => {}
            "host" | "origin" | "transfer-encoding" | "authorization" => return None,
            "content-length" if header.value != b"0" => return None,
            "sec-fetch-site" if !matches!(header.value, b"none" | b"same-origin") => return None,
            _ => {}
        }
    }
    req.path
        .filter(|path| valid_host && matches!(*path, "/" | "/events"))
}

const HEADERS: &str = "Cache-Control: no-store\r\nConnection: close\r\n\
    X-Content-Type-Options: nosniff\r\nCross-Origin-Resource-Policy: same-origin\r\n\
    Referrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'none'; \
    style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'; \
    frame-ancestors 'none'; base-uri 'none'; form-action 'none'\r\n";

fn respond(mut socket: TcpStream, local: &Local) -> io::Result<()> {
    let timeout = Duration::from_secs(3);
    socket.set_write_timeout(Some(timeout))?;
    let start = Instant::now();
    let mut request = [0u8; 8192];
    let mut n = 0;
    while n < request.len() && !request[..n].windows(4).any(|v| v == b"\r\n\r\n") {
        let Some(left) = timeout.checked_sub(start.elapsed()) else {
            return Ok(());
        };
        socket.set_read_timeout(Some(left))?;
        let size = socket.read(&mut request[n..])?;
        if size == 0 {
            return Ok(());
        }
        n += size;
    }
    match route(&request[..n], &local.host) {
        Some("/") => {
            write!(socket, "HTTP/1.1 200 OK\r\n{HEADERS}Content-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\r\n", local.page.len())?;
            socket.write_all(&local.page)
        }
        Some("/events") => {
            write!(
                socket,
                "HTTP/1.1 200 OK\r\n{HEADERS}Content-Type: text/event-stream\r\n\r\n"
            )?;
            let mut last = None;
            let mut sent = Instant::now();
            loop {
                let frame = {
                    let run = local.run.lock().unwrap();
                    if last != Some(run.updated) || sent.elapsed() >= Duration::from_secs(1) {
                        last = Some(run.updated);
                        sent = Instant::now();
                        Some(run.snapshot(sent))
                    } else {
                        None
                    }
                };
                if let Some(frame) = frame {
                    socket.write_all(format!("data: {frame}\n\n").as_bytes())?;
                }
                thread::sleep(TICK);
            }
        }
        _ => write!(
            socket,
            "HTTP/1.1 403 Forbidden\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
        ),
    }
}

fn serve(listener: TcpListener, local: Arc<Local>) {
    for socket in listener.incoming().flatten() {
        // The listener and reader hold two handles. Allow at most sixteen clients.
        if Arc::strong_count(&local) >= 18 {
            continue;
        }
        let local = Arc::clone(&local);
        thread::spawn(move || {
            let _ = respond(socket, &local);
        });
    }
}

fn page(path: &Path) -> io::Result<Vec<u8>> {
    let info = path.symlink_metadata()?;
    if !info.is_file() || info.len() > MAX_PAGE {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut html = String::new();
    std::fs::File::open(path)?
        .take(MAX_PAGE + 1)
        .read_to_string(&mut html)?;
    if html.len() as u64 > MAX_PAGE || !html.trim_start().starts_with('<') {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(html.into_bytes())
}

fn run() -> io::Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len() != 2 || args[0] != "-page" {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let html = page(Path::new(&args[1]))?;
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let local = Arc::new(Local {
        host: listener.local_addr()?.to_string(),
        page: html,
        run: Mutex::new(Run::new(Instant::now())),
    });
    let server = Arc::clone(&local);
    thread::spawn(move || serve(listener, server));
    writeln!(io::stdout(), "http://{}/", local.host)?;
    io::stdout().flush()?;

    let mut input = io::stdin().lock();
    let mut line = Vec::new();
    loop {
        line.clear();
        let size = input
            .by_ref()
            .take(MAX_LINE + 1)
            .read_until(b'\n', &mut line)?;
        if size == 0 {
            break;
        }
        local.run.lock().unwrap().accept(&line, Instant::now());
    }
    Ok(())
}

fn main() {
    if run().is_err() {
        eprintln!("Cannot start or read the local migration monitor. Use -page <local HTML file>.");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(stage: &str, entity: &str, count: u64, done: bool) -> Vec<u8> {
        json!({"stage":stage, "entity":entity, "count":count, "done":done})
            .to_string()
            .into_bytes()
    }

    #[test]
    fn totals_use_deltas_and_restart_on_an_explicit_alias_marker() {
        let t = Instant::now();
        let mut run = Run::new(t);
        assert_eq!(run.snapshot(t)["status"], "waiting");
        run.accept(&event("start", "other", 0, false), t);
        for (stage, entity, count, done) in [
            ("stage", "x.order", 0, false),
            ("stage", "x.order", 7, false),
            ("stage", "x.order", 7, false),
            ("stage", "x.order", 8, true),
            ("stage", "x.order", 8, true),
            ("stage", "x.line", 0, false),
            ("stage", "x.line", 2, true),
            ("stage", "x.order", 0, false),
            ("stage", "x.order", 3, true),
            ("apply", "x.order", 0, false),
            ("apply", "x.order", 2, false),
        ] {
            run.accept(&event(stage, entity, count, done), t);
        }
        let view = run.snapshot(t);
        assert_eq!(view["status"], "running");
        assert_eq!(view["count"], 2);
        assert_eq!(view["totals"]["stage"], 13);
        assert_eq!(view["totals"]["apply"], 2);
        assert_eq!(view["rate"], 0.0);
    }

    #[test]
    fn rates_use_real_deltas_and_terminal_state_is_stable() {
        let t = Instant::now();
        let second = Duration::from_secs(1);
        for status in ["failed", "complete"] {
            let mut run = Run::new(t);
            run.accept(&event("start", "other", 0, false), t);
            run.accept(&event("audit", "other", 0, false), t);
            run.accept(&event("audit", "other", 8, false), t + second * 2);
            assert_eq!(run.snapshot(t + second * 2)["rate"], 4.0);
            run.accept(&event("audit", "other", 8, false), t + second * 6);
            assert_eq!(run.snapshot(t + second * 7)["rate"], 0.0);
            run.accept(&event("audit", "other", 9, true), t + second * 8);
            assert_eq!(run.snapshot(t + second * 8)["rate"], 0.0);
            run.accept(&event(status, "other", 0, true), t + second * 9);
            run.accept(&event("stage", "other", 20, false), t + second * 10);
            let view = run.snapshot(t + second * 11);
            assert_eq!(view["status"], status);
            assert_eq!(view["seconds"], 9.0);
            assert_eq!(view["age"], 2.0);
            assert_eq!(view["rate"], 0.0);
            assert_eq!(view["totals"]["audit"], 9);
            assert_eq!(view["done"], true);
        }
    }

    #[test]
    fn invalid_lines_never_reach_the_browser() {
        for line in [
            event("private", "other", 0, false),
            event("stage", "private data", 0, false),
            event("resume", &"x".repeat(81), 1, true),
            event("dry-run", "other", MAX_COUNT + 1, false),
            event("complete", "other", 3, true),
            br#"{"stage":"apply","entity":"other","done":false,"count":1,"extra":"private"}"#
                .to_vec(),
            br#"{"stage":"apply","entity":"other","done":false,"count":-1}"#.to_vec(),
            br#"{"stage":"apply","entity":"other","done":false,"count":1,"count":2}"#.to_vec(),
            br#"["apply","other",1,false]"#.to_vec(),
            vec![b' '; MAX_LINE as usize + 1],
        ] {
            let t = Instant::now();
            let mut run = Run::new(t);
            run.accept(&event("start", "other", 0, false), t);
            run.accept(&line, t);
            let view = run.snapshot(t);
            assert_eq!(view["status"], "interrupted");
            assert!(!view.to_string().contains("private"));
        }
    }

    #[test]
    fn stage_totals_cannot_exceed_browser_precision() {
        let t = Instant::now();
        let mut run = Run::new(t);
        run.accept(&event("start", "other", 0, false), t);
        run.accept(&event("source", "x", MAX_COUNT, true), t);
        run.accept(&event("source", "y", 1, true), t);
        assert_eq!(run.status, "interrupted");
        assert_eq!(run.totals["source"], MAX_COUNT);
    }

    #[test]
    fn only_exact_local_reads_are_permitted() {
        let host = "127.0.0.1:1234";
        for path in ["/", "/events"] {
            let request =
                format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nOrigin: http://{host}\r\n\r\n");
            assert_eq!(route(request.as_bytes(), host), Some(path));
        }
        for (line, headers) in [
            ("GET /", ""),
            ("GET /", "Host: 127.0.0.1\r\n"),
            ("GET /", "Host: 127.0.0.1:1234\r\nHost: other\r\n"),
            (
                "GET /events",
                "Host: 127.0.0.1:1234\r\nOrigin: https://example.org\r\n",
            ),
            (
                "GET /events",
                "Host: 127.0.0.1:1234\r\nSec-Fetch-Site: cross-site\r\n",
            ),
            ("POST /", "Host: 127.0.0.1:1234\r\n"),
            ("GET /other", "Host: 127.0.0.1:1234\r\n"),
            ("GET /?file=other", "Host: 127.0.0.1:1234\r\n"),
        ] {
            let request = format!("{line} HTTP/1.1\r\n{headers}\r\n");
            assert_eq!(route(request.as_bytes(), host), None);
        }
        assert!(!HEADERS
            .to_ascii_lowercase()
            .contains("access-control-allow"));
    }

    #[test]
    fn stream_replays_latest_progress_then_ticks_without_new_input() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let mut client = TcpStream::connect(address).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(4)))
            .unwrap();
        let (socket, _) = listener.accept().unwrap();
        let closer = socket.try_clone().unwrap();
        let now = Instant::now();
        let mut run = Run::new(now);
        run.accept(&event("start", "other", 0, false), now);
        run.accept(&event("apply", "notes", 13, false), now);
        let local = Local {
            host: address.to_string(),
            page: vec![],
            run: Mutex::new(run),
        };
        let server = thread::spawn(move || respond(socket, &local));
        write!(client, "GET /events HTTP/1.1\r\nHost: {address}\r\n\r\n").unwrap();
        let mut lines = io::BufReader::new(client).lines().map(Result::unwrap);
        let headers = lines
            .by_ref()
            .take_while(|s| !s.is_empty())
            .collect::<Vec<_>>();
        assert!(headers
            .iter()
            .any(|s| s == "Content-Type: text/event-stream"));
        let mut frames = lines.filter_map(|line| {
            line.strip_prefix("data: ")
                .map(|data| serde_json::from_str::<Value>(data).unwrap())
        });
        let first = frames.next().unwrap();
        let second = frames.next().unwrap();
        assert_eq!(first["totals"]["apply"], 13);
        assert_eq!(second["count"], 13);
        assert!(second["age"].as_f64().unwrap() - first["age"].as_f64().unwrap() >= 0.95);
        closer.shutdown(std::net::Shutdown::Both).unwrap();
        assert!(server.join().unwrap().is_err());
    }
}
