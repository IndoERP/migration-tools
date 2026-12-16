//! MCP client restricted to the four read tools. A project cannot select an
//! executable, flags or environment bindings without a matching local policy.
use super::*;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::time::Duration;

const ERROR: &str = "Odoo MCP session failed. Check transport, instance and read permissions";
const PROTOCOL: &str = "Invalid or oversized Odoo MCP message";
const POLICY: &str =
    "Approve this exact MCP stdio command, args and env_refs in ERP_MIGRATION_MCP_STDIO_JSON";
const LIMIT: u64 = 96 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(90);
const VERSION: &str = "2025-11-25";
const TOOLS: [&str; 4] = [
    "odoo_list_models",
    "odoo_get_model_metadata",
    "odoo_search_read",
    "odoo_read",
];

fn failed<T>(_: T) -> String {
    ERROR.into()
}

fn result(mut message: Value, id: u64) -> Result<Option<Value>> {
    if message["jsonrpc"] != "2.0" {
        return Err(PROTOCOL.into());
    }
    if message.get("id").is_none() && message["method"].is_string() {
        return Ok(None);
    }
    if message["id"] != id || message.get("error").is_some() || !message["result"].is_object() {
        return Err(ERROR.into());
    }
    Ok(Some(message["result"].take()))
}

fn frame(input: impl BufRead, id: u64, sse: bool) -> Result<Value> {
    let mut input = input.take(LIMIT + 1);
    let mut line = String::new();
    let mut event = String::new();
    loop {
        line.clear();
        if input.read_line(&mut line).map_err(failed)? == 0 || input.limit() == 0 {
            return Err(PROTOCOL.into());
        }
        let text = line.trim_end_matches(['\r', '\n']);
        let payload = if sse {
            if let Some(data) = text.strip_prefix("data:") {
                event.push_str(data.strip_prefix(' ').unwrap_or(data));
                event.push('\n');
            }
            if !text.is_empty() || event.is_empty() {
                continue;
            }
            &event
        } else {
            text
        };
        let msg = serde_json::from_str(payload).map_err(|_| PROTOCOL)?;
        if let Some(answer) = result(msg, id)? {
            return Ok(answer);
        }
        event.clear();
    }
}

struct Pipe {
    child: Child,
    send: SyncSender<Value>,
    recv: Receiver<Result<Value>>,
}
impl Drop for Pipe {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn authorized(config: &Value, policy: &Value) -> Result<Command> {
    let program = config["command"]
        .as_str()
        .filter(|p| Path::new(p).is_absolute())
        .ok_or(POLICY)?;
    let mut command = Command::new(program);
    command
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let normalize = |v: &Value| {
        json!({"command":v["command"],"args":v.get("args").cloned().unwrap_or(json!([])),
                                   "env_refs":v.get("env_refs").cloned().unwrap_or(json!({}))})
    };
    let actual = normalize(config);
    if actual != normalize(policy) {
        return Err(POLICY.into());
    }
    for arg in actual["args"].as_array().ok_or(POLICY)? {
        command.arg(arg.as_str().ok_or(POLICY)?);
    }
    for (key, binding) in actual["env_refs"].as_object().ok_or(POLICY)? {
        if !identifier(key) {
            return Err(POLICY.into());
        }
        command.env(key, crate::secret(binding)?);
    }
    Ok(command)
}

impl Pipe {
    fn start(config: &Value) -> Result<Self> {
        let policy = std::env::var("ERP_MIGRATION_MCP_STDIO_JSON").map_err(|_| POLICY)?;
        let mut command = authorized(config, &serde_json::from_str(&policy).map_err(|_| POLICY)?)?;
        let mut child = command.spawn().map_err(failed)?;
        let mut writer = child.stdin.take().ok_or(ERROR)?;
        let mut reader = BufReader::new(child.stdout.take().ok_or(ERROR)?);
        let (send, requests) = sync_channel::<Value>(1);
        let (responses, recv) = sync_channel(1);
        let pipe = Self { child, send, recv };
        // Bound both writes and reads. A blocked pipe cannot prevent the
        // controller timing out and reaping its subprocess.
        std::thread::Builder::new()
            .spawn(move || {
                for request in requests {
                    let answer = (|| {
                        serde_json::to_writer(&mut writer, &request).map_err(failed)?;
                        writer
                            .write_all(b"\n")
                            .and_then(|_| writer.flush())
                            .map_err(failed)?;
                        match request["id"].as_u64() {
                            Some(id) => frame(&mut reader, id, false),
                            None => Ok(Value::Null),
                        }
                    })();
                    if responses.send(answer).is_err() {
                        break;
                    }
                }
            })
            .map_err(failed)?;
        Ok(pipe)
    }
}

struct Http {
    url: url::Url,
    host: String,
    token: Option<String>,
    agent: ureq::Agent,
    session: Option<String>,
    version: Option<String>,
}

impl Http {
    fn new(config: &Value) -> Result<Self> {
        let mut url = crate::service_url(config["url"].as_str().ok_or(SOURCE)?)?;
        let host = url[url::Position::BeforeHost..url::Position::AfterPort].to_owned();
        if url
            .host_str()
            .map(|h| h.trim_end_matches('.'))
            .is_some_and(|h| h == "localhost" || h.ends_with(".localhost"))
        {
            url.set_host(Some("127.0.0.1")).map_err(failed)?;
        }
        let token = config.get("token_env").map(crate::secret).transpose()?;
        let agent = ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .timeout_global(Some(TIMEOUT))
            .build()
            .new_agent();
        Ok(Self {
            url,
            host,
            token,
            agent,
            session: None,
            version: None,
        })
    }
    fn post(&mut self, msg: Value) -> Result<Value> {
        let mut req = self
            .agent
            .post(self.url.as_str())
            .header("Host", &self.host)
            .header("Accept", "application/json, text/event-stream");
        if let Some(token) = &self.token {
            req = req.header("Authorization", format!("Bearer {token}"));
        }
        if let Some(session) = &self.session {
            req = req.header("Mcp-Session-Id", session);
        }
        if let Some(version) = &self.version {
            req = req.header("MCP-Protocol-Version", version);
        }
        let mut response = req.send_json(&msg).map_err(failed)?;
        if !response.status().is_success() {
            return Err(ERROR.into());
        }
        let Some(id) = msg["id"].as_u64() else {
            return Ok(Value::Null);
        };
        if msg["method"] == "initialize"
            && let Some(header) = response.headers().get("Mcp-Session-Id")
        {
            self.session = Some(header.to_str().map_err(failed)?.to_owned());
        }
        let mime = response
            .headers()
            .get("Content-Type")
            .and_then(|h| h.to_str().ok())
            .and_then(|h| h.split(';').next())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let reader = response.body_mut().with_config().limit(LIMIT).reader();
        match mime.as_str() {
            "text/event-stream" => frame(BufReader::new(reader), id, true),
            "application/json" => result(
                serde_json::from_reader(BufReader::new(reader)).map_err(|_| PROTOCOL)?,
                id,
            )?
            .ok_or(PROTOCOL.into()),
            _ => Err(PROTOCOL.into()),
        }
    }
}

enum Connection {
    Stdio(Pipe),
    Http(Box<Http>),
}
pub(super) struct Session {
    connection: Connection,
    available: BTreeSet<String>,
    instance: String,
    sequence: u64,
}

impl Session {
    fn rpc(&mut self, name: &str, params: Value) -> Result<Value> {
        let mut msg = json!({"jsonrpc":"2.0","method":name,"params":params});
        if name != "notifications/initialized" {
            self.sequence += 1;
            msg["id"] = json!(self.sequence);
        }
        match &mut self.connection {
            Connection::Http(client) => client.post(msg),
            Connection::Stdio(pipe) => {
                pipe.send.try_send(msg).map_err(failed)?;
                pipe.recv.recv_timeout(TIMEOUT).map_err(failed)?
            }
        }
    }
    pub(super) fn connect(config: &Value) -> Result<Self> {
        let instance = config["instance"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or(SOURCE)?
            .to_owned();
        let connection = match (config.get("url"), config.get("command")) {
            (Some(_), None) => Connection::Http(Box::new(Http::new(config)?)),
            (None, Some(_)) => Connection::Stdio(Pipe::start(config)?),
            _ => return Err(SOURCE.into()),
        };
        let mut client = Self {
            connection,
            available: BTreeSet::new(),
            instance,
            sequence: 0,
        };
        let init = client.rpc(
            "initialize",
            json!({"protocolVersion":VERSION,"capabilities":{},
          "clientInfo":{"name":"erp-migration-connect","version":env!("CARGO_PKG_VERSION")}}),
        )?;
        let version = init["protocolVersion"].as_str().ok_or(PROTOCOL)?;
        if !matches!(
            version,
            VERSION | "2025-06-18" | "2025-03-26" | "2024-11-05"
        ) {
            return Err(PROTOCOL.into());
        }
        if let Connection::Http(http) = &mut client.connection {
            http.version = Some(version.into());
        }
        client.rpc("notifications/initialized", json!({}))?;
        let mut cursors = BTreeSet::new();
        let mut params = json!({});
        loop {
            let reply = client.rpc("tools/list", params)?;
            for tool in reply["tools"].as_array().ok_or(PROTOCOL)? {
                let name = tool["name"].as_str().ok_or(PROTOCOL)?;
                if TOOLS.contains(&name) {
                    client.available.insert(name.to_owned());
                }
            }
            match &reply["nextCursor"] {
                Value::Null => break,
                Value::String(s) if s.is_empty() => break,
                Value::String(s)
                    if s.len() <= 4096 && cursors.len() < 1024 && cursors.insert(s.clone()) =>
                {
                    params = json!({"cursor":s});
                }
                _ => return Err("Invalid or repeated MCP tools/list cursor".into()),
            }
        }
        Ok(client)
    }
    pub(super) fn call(&mut self, tool: &str, mut arguments: Value) -> Result<Value> {
        if !self.available.contains(tool) {
            return Err(format!("Enable MCP read tool {tool}"));
        }
        arguments["instance"] = json!(self.instance);
        let mut reply = self.rpc("tools/call", json!({"name":tool,"arguments":arguments}))?;
        if reply["isError"] == true {
            return Err(ERROR.into());
        }
        if reply["structuredContent"].is_object()
            && reply["structuredContent"].get("result").is_none()
        {
            return Ok(reply["structuredContent"].take());
        }
        let text = reply["content"]
            .as_array()
            .and_then(|v| v.iter().find(|b| b["type"] == "text"))
            .and_then(|b| b["text"].as_str())
            .ok_or(PROTOCOL)?;
        serde_json::from_str::<Value>(text)
            .ok()
            .filter(|v| v.is_object())
            .ok_or(PROTOCOL.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cannot_change_the_locally_approved_command() {
        let policy = json!({"command":"/example/reader","args":["--read-only"]});
        assert!(authorized(&policy, &policy).is_ok());
        for key in ["command", "args", "env_refs"] {
            let mut changed = policy.clone();
            changed[key] = json!("invalid");
            assert!(authorized(&changed, &policy).is_err());
        }
    }
    #[test]
    fn recognizes_sse_and_stdio_notifications_but_rejects_wrong_ids() {
        let note = json!({"jsonrpc":"2.0","method":"notifications/message"});
        let msg = json!({"jsonrpc":"2.0","id":4,"result":{"a":1}});
        let sse = format!(": hello\r\ndata: {note}\r\n\r\ndata: {msg}\r\n\r\n");
        assert_eq!(frame(sse.as_bytes(), 4, true).unwrap(), msg["result"]);
        let stdio = format!("{note}\n{msg}\n");
        assert_eq!(frame(stdio.as_bytes(), 4, false).unwrap(), msg["result"]);
        assert!(frame(stdio.as_bytes(), 5, false).is_err());
    }
}
