//! ERPForAll JSON-2 target. One request is scoped to one explicit company.
//! Only the operator can authorize writes. A lost response requires read-back.
mod history;
use crate::{Request, identifier, secret, service_url};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, SystemTime};
use url::{Host, Position};

const MAX_REPLY: u64 = 128 * 1024 * 1024;
const REFUSED: &str = "Target refused the request size (HTTP 413)";
const UNCONFIRMED: &str = "No confirmed target response. Use resume to inspect the target.";
const DRAFT: &str = "Draft assembly requires an identified journal and its debit/credit lines";
const STAGES: &str = "Preserving project stages requires installed Project 1.4 or later";
const RECORDS: &str = "Missing, duplicate or inaccessible target record";
const XML_IDS: &str = "External ID resolves to a different or missing target";
const BATCH: &str = "Batch rejected or incomplete. Check mapped fields, permissions and receipts.";

// Borrow large import matrices instead of cloning all cells to add the context.
type Params<'a> = BTreeMap<&'a str, &'a Value>;
type Reply = Result<Value, String>;

pub fn execute(
    req: &Request,
    emit: &mut dyn FnMut(Value) -> Result<(), String>,
) -> Result<(), String> {
    let target = Target::new(req, secret(&req.config["token_env"])?)?;
    emit(target.execute(req)?)
}

fn model_name(model: &str) -> bool {
    model.split('.').all(identifier)
}

fn positive(value: &Value) -> Option<u64> {
    value.as_u64().filter(|id| *id > 0)
}

fn header(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_graphic())
}

fn parameters(body: &Value) -> Result<Params<'_>, String> {
    body.as_object()
        .map(|body| body.iter().map(|(k, v)| (k.as_str(), v)).collect())
        .ok_or_else(|| "Expected an object for the JSON-2 request".into())
}

fn read_only(model: &str, method: &str) -> bool {
    matches!(
        method,
        "read"
            | "search"
            | "search_read"
            | "fields_get"
            | "erp_impex_rights"
            | "search_count"
            | "default_get"
    ) || (model == "ir.config.setting" && method == "erp_read_values")
}

fn retry_delay(after: Option<&str>, attempt: u32) -> Option<Duration> {
    let minimum = Duration::from_millis(500 << attempt);
    let Some(after) = after else {
        return Some(minimum);
    };
    let delay = if let Ok(seconds) = after.trim().parse::<f64>() {
        Duration::try_from_secs_f64(seconds).ok()?
    } else if let Ok(date) = httpdate::parse_http_date(after) {
        date.duration_since(SystemTime::now()).unwrap_or_default()
    } else {
        minimum
    };
    (delay <= Duration::from_secs(30)).then_some(minimum.max(delay))
}

fn project_supported(modules: &Value) -> bool {
    let Some([module]) = modules.as_array().map(Vec::as_slice) else {
        return false;
    };
    let Some(version) = module["latest_version"].as_str() else {
        return false;
    };
    let mut parts = version.split('.');
    let mut parse = || {
        parts
            .next()
            .filter(|part| part.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|part| part.parse::<u32>().ok())
    };
    matches!((parse(),parse()), (Some(major),Some(minor)) if (major,minor)>=(1,4))
}

pub(super) struct Target<'a> {
    agent: ureq::Agent,
    base: String,
    host: Option<String>,
    authorization: String,
    database: Option<&'a str>,
    company: u64,
    preserve_stages: bool,
    empty_defaults: BTreeMap<&'a str, BTreeSet<&'a str>>,
    allow_write: bool,
}

impl<'a> Target<'a> {
    pub(super) fn new(req: &'a Request, token: String) -> Result<Self, String> {
        let cfg = &req.config;
        let company = req
            .company
            .as_ref()
            .and_then(positive)
            .ok_or("Expected one positive target company ID")?;
        let mut url = service_url(cfg["url"].as_str().ok_or("Missing target URL")?)?;
        let mut host = None;
        // Keep the tenant Host header but never send a local token to a proxy
        // or to an external address returned by a custom DNS resolver.
        if url.scheme() == "http"
            && let Some(Host::Domain(name)) = url.host()
        {
            let name = name.strip_suffix('.').unwrap_or(name);
            if name.len() > 253
                || name.split('.').any(|label| {
                    label.is_empty()
                        || label.len() > 63
                        || label.starts_with('-')
                        || label.ends_with('-')
                        || !label
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                })
            {
                return Err("Invalid local target hostname".into());
            }
            host = Some(url[Position::BeforeHost..Position::AfterPort].to_owned());
            url.set_host(Some("127.0.0.1"))
                .map_err(|_| "Invalid local target hostname")?;
        }
        if !header(&token) {
            return Err("Invalid target credential".into());
        }
        let database = match cfg.get("database") {
            Some(Value::String(db)) if header(db) => Some(db.as_str()),
            None | Some(Value::Null) => None,
            _ => return Err("Invalid target database".into()),
        };
        let preserve_stages = match cfg.get("preserve_project_stages") {
            Some(value) => value
                .as_bool()
                .ok_or("target.preserve_project_stages must be a boolean")?,
            None => false,
        };
        let mut empty_defaults = BTreeMap::new();
        if let Some(raw) = cfg.get("empty_relation_defaults") {
            let invalid = "Expected model and field names in target.empty_relation_defaults";
            for (model, fields) in raw.as_object().ok_or(invalid)? {
                let fields = fields.as_array().ok_or(invalid)?;
                if !model_name(model) || fields.is_empty() {
                    return Err(invalid.into());
                }
                let names = fields
                    .iter()
                    .map(|v| v.as_str().filter(|f| identifier(f)).ok_or(invalid))
                    .collect::<Result<_, _>>()?;
                empty_defaults.insert(model.as_str(), names);
            }
        }
        let agent = ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(60)))
            .build()
            .new_agent();
        Ok(Self {
            agent,
            base: url.as_str().trim_end_matches('/').to_owned(),
            host,
            authorization: format!("Bearer {token}"),
            database,
            company,
            preserve_stages,
            empty_defaults,
            allow_write: req.allow_write,
        })
    }

    pub(super) fn execute(&self, req: &Request) -> Reply {
        let model = req.entity.as_str();
        if !model_name(model) {
            return Err("Invalid target model".into());
        }
        if req.assembling_journal && req.operation != "call" {
            return Err(DRAFT.into());
        }
        match req.operation.as_str() {
            "fields" => self.fields(model),
            "rights" => {
                let result = self.read(model, "erp_impex_rights", &json!({}))?;
                if result["import"] != true {
                    return Err("Target refuses import in the selected company".into());
                }
                Ok(Value::Null)
            }
            "ids" => self.ids(model, &req.ids),
            "records" => self.records(model, &req.ids, &req.fields),
            "restore-open-allocations" | "verify-open-allocations"
                if model == "account.partial.reconcile" =>
            {
                self.open_allocations(req)
            }
            "restore-private-counterparty" | "verify-private-counterparty"
                if model == "res.partner" =>
            {
                self.archived_party(req)
            }
            "call" | "load" => {
                let key = match &req.key {
                    Value::Null => None,
                    Value::String(text) if header(text) => Some(text.as_str()),
                    _ => return Err("Invalid target idempotency key".into()),
                };
                let mut args = parameters(&req.body)?;
                if req.operation == "call" {
                    return self.call(model, &req.field, args, key, req.assembling_journal);
                }
                if args.len() != 1 || !args.contains_key("data") {
                    return Err("Use fields and a data matrix for load".into());
                }
                let rows = req.body["data"]
                    .as_array()
                    .ok_or("Missing import rows")?
                    .len();
                let mut fields = vec![Value::from("id")];
                fields.extend(req.fields.iter().cloned().map(Value::String));
                let columns = Value::Array(fields);
                args.insert("fields", &columns);
                let result = self.call(model, "load", args, key, false)?;
                let ids = result["ids"].as_array().ok_or(BATCH)?;
                let messages = match result.get("messages") {
                    Some(values) => values.as_array().ok_or(BATCH)?.as_slice(),
                    None => &[],
                };
                if ids.len() != rows
                    || ids.iter().any(|v| positive(v).is_none())
                    || messages
                        .iter()
                        .any(|m| !m.is_object() || m["type"] == "error")
                {
                    return Err(BATCH.into());
                }
                Ok(json!([ids, messages.len()]))
            }
            _ => Err("Unknown target operation".into()),
        }
    }

    fn read(&self, model: &str, method: &str, body: &Value) -> Reply {
        self.call(model, method, parameters(body)?, None, false)
    }

    fn call(
        &self,
        model: &str,
        method: &str,
        args: Params<'_>,
        key: Option<&str>,
        assembling: bool,
    ) -> Reply {
        if !identifier(method) || method.starts_with('_') {
            return Err("Invalid target RPC name".into());
        }
        if !read_only(model, method) && (!self.allow_write || key.is_none()) {
            return Err(
                "Target writes require explicit authorization and an idempotency key".into(),
            );
        }
        let mut context = json!({"allowed_company_ids":[self.company],"active_test":false});
        if method == "load" {
            self.load_context(model, &args, assembling, &mut context)?;
        } else if assembling {
            return Err(DRAFT.into());
        }
        let mut body = args;
        body.insert("context", &context);
        let bytes = serde_json::to_vec(&body).map_err(|_| "Invalid JSON-2 payload")?;
        let url = format!("{}/erp/json/2/{model}/{method}", self.base);

        for attempt in 0..6 {
            let mut request = self
                .agent
                .post(&url)
                .header("Authorization", self.authorization.as_str())
                .header("Content-Type", "application/json");
            if let Some(host) = &self.host {
                request = request.header("Host", host.as_str());
            }
            if let Some(database) = self.database {
                request = request.header("X-ERP-Database", database);
            }
            if let Some(key) = key {
                request = request.header("Idempotency-Key", key);
            }
            let mut response = request.send(bytes.as_slice()).map_err(|_| UNCONFIRMED)?;
            let status = response.status();
            if status.is_success() {
                return response
                    .body_mut()
                    .with_config()
                    .limit(MAX_REPLY)
                    .read_json()
                    .map_err(|_| UNCONFIRMED.into());
            }
            if status.as_u16() == 413 {
                return Err(REFUSED.into());
            }
            // Only an explicit refusal can be replayed. Never retry a timeout,
            // malformed response, lost connection or uncertain server error.
            if status.as_u16() == 429
                && attempt < 5
                && let Some(wait) = retry_delay(
                    response
                        .headers()
                        .get("Retry-After")
                        .and_then(|v| v.to_str().ok()),
                    attempt,
                )
            {
                drop(response);
                std::thread::sleep(wait);
                continue;
            }
            return Err(format!(
                "Target returned HTTP {}. Check permissions, request limits and receipts.",
                status.as_u16()
            ));
        }
        Err(UNCONFIRMED.into())
    }

    fn load_context(
        &self,
        model: &str,
        args: &Params<'_>,
        assembling: bool,
        context: &mut Value,
    ) -> Result<(), String> {
        let invalid = "Expected a nonempty import matrix matching the requested fields";
        let fields = args
            .get("fields")
            .and_then(|v| v.as_array())
            .ok_or(invalid)?;
        let columns = fields
            .iter()
            .map(|v| v.as_str().filter(|s| !s.is_empty()).ok_or(invalid))
            .collect::<Result<Vec<_>, _>>()?;
        let rows = args.get("data").and_then(|v| v.as_array()).ok_or(invalid)?;
        if columns.is_empty()
            || rows.is_empty()
            || rows.iter().any(|r| {
                !r.as_array()
                    .is_some_and(|cells| cells.len() == columns.len())
            })
        {
            return Err(invalid.into());
        }
        if assembling {
            if model != "account.move"
                || !["id", "line_ids/id", "line_ids/balance"]
                    .iter()
                    .all(|f| columns.contains(f))
            {
                return Err(DRAFT.into());
            }
            context["check_move_validity"] = json!(false);
        }
        if let Some(defaults) = self.empty_defaults.get(model) {
            let (mut blank, mut nested) = (BTreeSet::new(), false);
            for (index, column) in columns.iter().enumerate() {
                let (field, suffix) = column.split_once('/').unwrap_or((column, ""));
                if !matches!(suffix, "" | "id" | ".id") {
                    nested = true;
                } else if defaults.contains(field) && rows.iter().any(|r| r[index] == "") {
                    blank.insert(field);
                }
            }
            if !blank.is_empty() {
                if nested {
                    return Err("Empty relation defaults require a flat record import".into());
                }
                let metadata = self.fields(model)?;
                for name in blank {
                    if metadata[name]["type"] != "many2one" {
                        return Err("Empty relation defaults require a many2one field".into());
                    }
                    context[format!("default_{name}")] = json!(false);
                }
            }
        }
        if self.preserve_stages && model == "project.project" {
            let modules = self.read(
                "ir.module.module",
                "search_read",
                &json!({
                    "domain":[["name","=","project"],["state","=","installed"]],
                    "fields":["latest_version"],"limit":1
                }),
            )?;
            if !project_supported(&modules) {
                return Err(STAGES.into());
            }
            context["project_skip_default_stages"] = json!(true);
        }
        Ok(())
    }

    fn fields(&self, model: &str) -> Reply {
        let metadata = self.read(
            model,
            "fields_get",
            &json!({
                "attributes":["type","readonly","required","relation","string"]
            }),
        )?;
        if !metadata.is_object() {
            return Err("Invalid fields_get response".into());
        }
        Ok(metadata)
    }

    fn ids(&self, model: &str, ids: &[Value]) -> Reply {
        let mut groups = BTreeMap::<_, BTreeSet<_>>::new();
        for xid in ids {
            let (module, name) = xid
                .as_str()
                .and_then(|v| v.split_once('.'))
                .filter(|(m, n)| !m.is_empty() && !n.is_empty())
                .ok_or("Qualified external ID required")?;
            groups.entry(module).or_default().insert(name);
        }
        let mut result = json!({});
        for (module, names) in groups {
            let names = names.into_iter().collect::<Vec<_>>();
            for chunk in names.chunks(200) {
                let records = self.read(
                    "ir.model.data",
                    "search_read",
                    &json!({
                        "domain":[["module","=",module],["name","in",chunk]],
                        "fields":["name","model","res_id"],"limit":chunk.len(),"load":null
                    }),
                )?;
                for row in records.as_array().ok_or(XML_IDS)? {
                    let name = row["name"].as_str().ok_or(XML_IDS)?;
                    let xid = format!("{module}.{name}");
                    if row["model"] != model
                        || chunk.binary_search(&name).is_err()
                        || result.get(&xid).is_some()
                    {
                        return Err(XML_IDS.into());
                    }
                    result[xid] = Value::from(positive(&row["res_id"]).ok_or(XML_IDS)?);
                }
            }
        }
        Ok(result)
    }

    fn records(&self, model: &str, ids: &[Value], fields: &[String]) -> Reply {
        if ids.is_empty() {
            return Ok(json!({}));
        }
        let mut expected = ids
            .iter()
            .map(|v| positive(v).ok_or(RECORDS))
            .collect::<Result<BTreeSet<_>, _>>()?;
        let selected = fields
            .iter()
            .map(String::as_str)
            .filter(|s| *s != "id")
            .collect::<BTreeSet<_>>();
        let names: Vec<_> = std::iter::once("id").chain(selected).collect();
        let response = self.read(
            model,
            "read",
            &json!({"ids":ids,"fields":names,"load":null}),
        )?;
        let Value::Array(records) = response else {
            return Err(RECORDS.into());
        };
        let mut result = json!({});
        for record in records {
            let id = positive(&record["id"]).ok_or(RECORDS)?;
            if !expected.remove(&id) {
                return Err(RECORDS.into());
            }
            result[id.to_string()] = record;
        }
        if !expected.is_empty() {
            return Err(RECORDS.into());
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests;
