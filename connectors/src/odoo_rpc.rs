//! Direct Odoo JSON-RPC. The public read interface cannot choose the RPC service,
//! execute_kw envelope, connection credentials, or a mutating method.
use super::*;
use std::io::{BufRead, Read};
use std::time::Duration;
use url::{Host, Position, Url};

const FAILED: &str = "Odoo JSON-RPC read failed. Check endpoint, timeout and read permissions";
const AUTH: &str = "Odoo JSON-RPC authentication failed";
const METHOD: &str = "Unsupported Odoo JSON-RPC read method or arguments";
const COMPANY: &str = "Odoo JSON-RPC context exceeds the selected companies";
const LIMIT: u64 = 96 * 1024 * 1024;
const MAX_FRAME: u64 = 4 * 1024 * 1024;
const FRAME: &str = "Expected one complete RPC session request per line, up to 4 MiB";

fn endpoint(address: &str) -> Result<(Url, Option<String>)> {
    let mut url = crate::service_url(address)?;
    // Check before URL normalization can consume unexpected path segments.
    let path = address
        .split_once("://")
        .ok_or(SOURCE)?
        .1
        .split_once('/')
        .map_or("", |(_, path)| path);
    if !matches!(path, "" | "jsonrpc" | "jsonrpc/") {
        return Err("Provide the Odoo origin or its /jsonrpc endpoint".into());
    }
    url.set_path("/jsonrpc");
    let host = if url.scheme() == "http" && matches!(url.host(), Some(Host::Domain(_))) {
        // service_url permits HTTP only on loopback. Keep the virtual host
        // header while making sure DNS cannot route the request off-device.
        let authority = url[Position::BeforeHost..Position::AfterPort].to_owned();
        url.set_host(Some("127.0.0.1")).map_err(|_| SOURCE)?;
        Some(authority)
    } else {
        None
    };
    Ok((url, host))
}

fn readable(method: &str) -> bool {
    matches!(
        method,
        "read" | "search" | "search_read" | "search_count" | "fields_get" | "read_group"
    )
}

#[derive(serde::Deserialize)]
struct Reply {
    jsonrpc: String,
    id: u64,
    result: Value,
    error: Option<serde::de::IgnoredAny>,
}
impl Reply {
    fn checked(self, sequence: u64) -> Result<Value> {
        if self.jsonrpc != "2.0" || self.id != sequence || self.error.is_some() {
            return Err(FAILED.into());
        }
        Ok(self.result)
    }
}

pub(super) struct Session {
    agent: ureq::Agent,
    url: Url,
    host: Option<String>,
    db: String,
    password: String,
    uid: i64,
    sequence: u64,
}

impl Session {
    pub(super) fn connect(config: &Value, known_uid: Option<i64>) -> Result<Self> {
        let (url, host) = endpoint(config["url"].as_str().ok_or(SOURCE)?)?;
        let db = config["database"]
            .as_str()
            .filter(|s| !s.trim().is_empty() && !s.chars().any(char::is_control))
            .ok_or(SOURCE)?;
        let mut session = Self {
            agent: ureq::Agent::config_builder()
                .proxy(None)
                .max_redirects(0)
                .timeout_global(Some(Duration::from_secs(90)))
                .build()
                .new_agent(),
            url,
            host,
            db: db.to_owned(),
            password: crate::secret(&config["password_env"])?,
            uid: 0,
            sequence: 0,
        };
        session.uid = if let Some(uid) = known_uid {
            uid
        } else {
            let login = crate::secret(&config["login_env"])?;
            session
                .exchange(
                    "common",
                    "authenticate",
                    json!([db, login, session.password, {}]),
                )?
                .as_i64()
                .filter(|uid| *uid > 0)
                .ok_or(AUTH)?
        };
        Ok(session)
    }

    fn exchange(&mut self, service: &str, method: &str, args: Value) -> Result<Value> {
        self.sequence += 1;
        let mut payload = json!({"jsonrpc":"2.0","method":"call","id":self.sequence,
                                "params":{"service":service,"method":method}});
        payload["params"]["args"] = args;
        let mut post = self.agent.post(self.url.as_str());
        if let Some(host) = &self.host {
            post = post.header("Host", host);
        }
        let mut response = post.send_json(&payload).map_err(|_| FAILED)?;
        if !response.status().is_success() {
            return Err(FAILED.into());
        }
        let reply: Reply = response
            .body_mut()
            .with_config()
            .limit(LIMIT)
            .read_json()
            .map_err(|_| FAILED)?;
        reply.checked(self.sequence)
    }

    fn read(&mut self, entity: &str, method: &str, args: &Value, kwargs: &Value) -> Result<Value> {
        if !model(entity) || !readable(method) || !args.is_array() || !kwargs.is_object() {
            return Err(METHOD.into());
        }
        let result = self.exchange(
            "object",
            "execute_kw",
            json!([
                self.db,
                self.uid,
                self.password,
                entity,
                method,
                args,
                kwargs
            ]),
        )?;
        let valid = match method {
            "search_count" => result.is_u64(),
            "search" => result
                .as_array()
                .is_some_and(|rows| rows.iter().all(|v| v.as_i64().is_some_and(|n| n > 0))),
            "fields_get" => result
                .as_object()
                .is_some_and(|fields| fields.values().all(Value::is_object)),
            _ => result
                .as_array()
                .is_some_and(|rows| rows.iter().all(Value::is_object)),
        };
        if !valid {
            return Err(FAILED.into());
        }
        Ok(result)
    }

    // Adapt only the transport. The same Reader handles XML IDs, keyset
    // bounds, aliases, projection and attachment verification on both paths.
    pub(super) fn tool(
        &mut self,
        name: &str,
        mut arguments: Value,
        context: &Value,
    ) -> Result<Value> {
        if name == "odoo_list_models" {
            let mut reply = json!({});
            reply["models"] = self.read(
                "ir.model",
                "search_read",
                &json!([[["transient", "=", false]]]),
                &json!({"fields":["model"],"order":"id asc","context":context,
                    "offset":arguments["offset"],"limit":arguments["limit"]}),
            )?;
            return Ok(reply);
        }
        let entity = arguments
            .as_object_mut()
            .and_then(|a| a.remove("model"))
            .ok_or(METADATA)?;
        let entity = entity.as_str().ok_or(METADATA)?;
        let mut reply = json!({});
        match name {
            "odoo_get_model_metadata" => {
                arguments["attributes"] = json!([
                    "type",
                    "required",
                    "readonly",
                    "relation",
                    "store",
                    "company_dependent",
                    "translate"
                ]);
                reply["model"] = json!({"name":entity});
                reply["model"]["fields"] =
                    self.read(entity, "fields_get", &json!([]), &arguments)?;
            }
            "odoo_search_read" | "odoo_read" => {
                let (method, key) = if name == "odoo_read" {
                    ("read", "ids")
                } else {
                    ("search_read", "domain")
                };
                let first = arguments
                    .as_object_mut()
                    .and_then(|a| a.remove(key))
                    .ok_or(METHOD)?;
                reply["records"] =
                    self.read(entity, method, &Value::Array(vec![first]), &arguments)?;
            }
            _ => return Err(METHOD.into()),
        }
        Ok(reply)
    }
}

fn options(req: &Request, mut context: Value, companies: &BTreeSet<i64>) -> Result<Value> {
    if !readable(&req.field)
        || req.body.as_object().is_none_or(|b| b.len() != 2)
        || !req.body["args"].is_array()
        || !req.body["kwargs"].is_object()
    {
        return Err(METHOD.into());
    }
    let mut kwargs = req.body["kwargs"].clone();
    if let Some(extra) = kwargs.get("context") {
        for (name, value) in extra.as_object().ok_or(METHOD)? {
            context[name] = value.clone();
        }
    }
    // A single call may narrow an operator's company list, never widen it.
    let mut allowed = BTreeSet::new();
    if let Some(ids) = context.get_mut("allowed_company_ids") {
        for value in ids.as_array_mut().ok_or(COMPANY)? {
            let cid = id(value)?;
            if !companies.is_empty() && !companies.contains(&cid) {
                return Err(COMPANY.into());
            }
            allowed.insert(cid);
            *value = json!(cid);
        }
        if allowed.is_empty() {
            return Err(COMPANY.into());
        }
    }
    for name in ["force_company", "company_id"] {
        if let Some(value) = context.get_mut(name) {
            let cid = id(value)?;
            if !allowed.is_empty() && !allowed.contains(&cid) {
                return Err(COMPANY.into());
            }
            *value = json!(cid);
        }
    }
    kwargs["context"] = context;
    Ok(kwargs)
}

pub(super) fn direct(req: &Request, context: Value, companies: &BTreeSet<i64>) -> Result<Value> {
    if req.operation == "rpc_check" {
        // Never accept an operator-provided UID in place of authentication.
        return Ok(json!(Session::connect(&req.config, None)?.uid));
    }
    let kwargs = options(req, context, companies)?;
    // A UID is an identity hint only. execute_kw verifies the credential
    // on every invocation, including when a verified ID is reused.
    let uid = req
        .config
        .get("uid_env")
        .map(|key| id(&Value::String(crate::secret(key)?)))
        .transpose()?;
    Session::connect(&req.config, uid)?.read(&req.entity, &req.field, &req.body["args"], &kwargs)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadFrame {
    operation: String,
    entity: String,
    field: String,
    body: Value,
}

fn frame(input: &mut impl BufRead, bytes: &mut Vec<u8>) -> Result<bool> {
    bytes.clear();
    let size = input
        .take(MAX_FRAME + 1)
        .read_until(b'\n', bytes)
        .map_err(|_| FRAME)?;
    if size != 0 && bytes.last() != Some(&b'\n') {
        return Err(FRAME.into());
    }
    Ok(size != 0)
}

/// One operator-selected endpoint and company scope per process. The first
/// request authenticates. Later frames cannot substitute a config or UID.
pub fn rpc_session(mut input: impl BufRead, emit: &mut Emit<'_>) -> Result<()> {
    let mut bytes = Vec::new();
    if !frame(&mut input, &mut bytes)? {
        return Err(FRAME.into());
    }
    let check: Request = serde_json::from_slice(&bytes).map_err(|_| FRAME)?;
    if check.operation != "rpc_check" || check.config["type"] != "odoo-rpc" {
        return Err("Start an Odoo RPC session with rpc_check".into());
    }
    validate_source(&check)?;
    let (context, companies) = mcp::rpc_context(&check)?;
    let mut session = Session::connect(&check.config, None)?;
    emit(json!(session.uid))?;
    while frame(&mut input, &mut bytes)? {
        let page: ReadFrame = serde_json::from_slice(&bytes).map_err(|_| FRAME)?;
        if page.operation != "rpc_read" {
            return Err(METHOD.into());
        }
        let req = Request {
            entity: page.entity,
            field: page.field,
            body: page.body,
            ..Request::default()
        };
        // Start from the original context so overrides never leak across pages.
        let kwargs = options(&req, context.clone(), &companies)?;
        emit(session.read(&req.entity, &req.field, &req.body["args"], &kwargs)?)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rpc_session_rejects_bad_framing_and_invalid_sources_before_authentication() {
        let mut bytes = Vec::new();
        let oversized = vec![b' '; MAX_FRAME as usize + 8];
        assert!(frame(&mut oversized.as_slice(), &mut bytes).is_err());
        assert_eq!(bytes.len() as u64, MAX_FRAME + 1);
        for invalid in [
            "",
            "\n",
            "{\"operation\":\"rpc_check\",\"config\":{}}",
            "{\"private\":true}\n",
            "{\"operation\":\"rpc_read\",\"config\":{\"type\":\"odoo-rpc\"}}\n",
            "{\"operation\":\"rpc_check\",\"config\":{\"type\":\"erpforall\"}}\n",
            "{\"operation\":\"rpc_check\",\"config\":{\"type\":\"odoo-rpc\",\"page_size\":0}}\n",
        ] {
            let err = rpc_session(invalid.as_bytes(), &mut |_| panic!()).unwrap_err();
            assert!(!err.contains("private"));
        }
    }

    fn request() -> Request {
        Request {
            config: json!({"type":"odoo-rpc","company_id":2}),
            operation: "rpc_read".into(),
            entity: "x.example".into(),
            field: "search_read".into(),
            body: json!({"args":[[]],"kwargs":{"fields":["id"],"context":{"lang":"id_ID"}}}),
            ..Default::default()
        }
    }

    #[test]
    fn accepts_only_origins_and_jsonrpc_endpoints_and_pins_loopback() {
        let (url, host) = endpoint("http://demo.localhost:8069/jsonrpc/").unwrap();
        assert_eq!(url.as_str(), "http://127.0.0.1:8069/jsonrpc");
        assert_eq!(host.as_deref(), Some("demo.localhost:8069"));
        assert_eq!(
            endpoint("https://erpforall.example.id").unwrap().0.path(),
            "/jsonrpc"
        );
        for unsafe_url in [
            "http://example.invalid",
            "https://example.invalid/other",
            "https://example.invalid/other/../jsonrpc",
            "https://reader@example.invalid/jsonrpc",
            "https://example.invalid/?debug=true",
        ] {
            assert!(endpoint(unsafe_url).is_err());
        }
    }
    #[test]
    fn only_explicit_read_methods_are_allowed_before_authentication() {
        let mut req = request();
        for method in [
            "read",
            "search",
            "search_read",
            "search_count",
            "fields_get",
            "read_group",
        ] {
            assert!(readable(method));
        }
        for method in [
            "write",
            "create",
            "unlink",
            "execute_kw",
            "_search",
            "sudo",
            "READ",
            "read ",
        ] {
            req.field = method.into();
            assert_eq!(
                super::super::execute(&req, &mut |_| panic!()).unwrap_err(),
                METHOD
            );
        }
        req.field = "read".into();
        for body in [
            json!({"args":{},"kwargs":{}}),
            json!({"args":[],"kwargs":{"context":[]}}),
            json!({"args":[],"kwargs":{},"method":"write"}),
        ] {
            req.body = body;
            assert_eq!(
                super::super::execute(&req, &mut |_| panic!()).unwrap_err(),
                METHOD
            );
        }
    }
    #[test]
    fn caller_can_override_archival_filter_but_not_company_scope() {
        let mut req = request();
        assert_eq!(req.odoo_scope().unwrap(), Some(vec![2]));
        let companies = BTreeSet::from([2]);
        let context = json!({"active_test":false,"allowed_company_ids":[2],"force_company":2});
        let kwargs = options(&req, context.clone(), &companies).unwrap();
        assert_eq!(kwargs["context"]["active_test"], false);
        assert_eq!(kwargs["context"]["lang"], "id_ID");
        assert_eq!(kwargs["fields"], json!(["id"]));
        req.body["kwargs"]["context"]["active_test"] = json!(true);
        assert_eq!(
            options(&req, context.clone(), &companies).unwrap()["context"]["active_test"],
            true
        );
        for extra in [
            json!({"allowed_company_ids":[]}),
            json!({"allowed_company_ids":[2,3]}),
            json!({"company_id":3}),
            json!({"force_company":"3"}),
        ] {
            req.body["kwargs"]["context"] = extra;
            assert_eq!(
                options(&req, context.clone(), &companies).unwrap_err(),
                COMPANY
            );
        }
    }
    #[test]
    fn wrong_id_and_server_error_never_relay_diagnostics() {
        for message in [
            json!({"jsonrpc":"2.0","id":4,"result":[]}),
            json!({"jsonrpc":"1.0","id":3,"result":[]}),
            json!({"jsonrpc":"2.0","id":3,"result":[],"error":{"message":"private label"}}),
        ] {
            let reply: Reply = serde_json::from_value(message).unwrap();
            assert_eq!(reply.checked(3).unwrap_err(), FAILED);
        }
        let reply: Reply =
            serde_json::from_value(json!({"jsonrpc":"2.0","id":3,"result":0})).unwrap();
        assert_eq!(reply.checked(3).unwrap(), 0);
    }
}
