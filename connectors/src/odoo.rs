//! Shared contract for the Odoo read-only connectors. Only the requested
//! columns leave a connector, including when an attachment adds verification fields.
use crate::{Request, identifier};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use std::collections::BTreeSet;

#[path = "odoo_mcp.rs"]
mod mcp;
#[path = "odoo_postgres.rs"]
mod pg;
#[path = "odoo_rpc.rs"]
mod rpc;
pub use rpc::rpc_session;
#[path = "odoo_transport.rs"]
mod transport;

type Result<T> = std::result::Result<T, String>;
type Emit<'a> = dyn FnMut(Value) -> Result<()> + 'a;
const SOURCE: &str = "Invalid Odoo source configuration";
const METADATA: &str = "Invalid Odoo model or field metadata";
const RECORD: &str = "Missing or malformed Odoo record field";
const BLOB: &str = "Invalid Odoo attachment content, size or SHA-1";
const MAX_FILE: usize = 64 * 1024 * 1024;

impl Request {
    /// Preview using the reader's own configuration checks, without a connection.
    /// An empty list means the request has no company filter.
    pub fn odoo_scope(&self) -> Result<Option<Vec<i64>>> {
        match self.config["type"].as_str() {
            Some("odoo-mcp" | "odoo-rpc") => mcp::scope(self).map(Some),
            Some("odoo-postgres") => pg::scope(self).map(Some),
            _ => Ok(None),
        }
    }
}

fn model(s: &str) -> bool {
    s.len() <= 256 && s.split('.').all(identifier)
}

fn id(v: &Value) -> Result<i64> {
    let n = match v.as_str() {
        Some(s) if s.bytes().all(|c| c.is_ascii_digit()) => s.parse().ok(),
        _ => v.as_i64(),
    };
    n.filter(|n| *n > 0)
        .ok_or_else(|| "Expected a positive numeric Odoo ID".into())
}

fn virtual_field(name: &str) -> bool {
    matches!(name, "__xmlid" | "__xmlids")
}

fn metadata(entity: &str, mut fields: Value, postgres: bool) -> Result<Value> {
    let columns = fields.as_object_mut().ok_or(METADATA)?;
    // Aliases are connector-defined. Remote metadata cannot override a
    // projection by naming a different physical field.
    for value in columns.values_mut() {
        value.as_object_mut().ok_or(METADATA)?.remove("alias_of");
    }
    if entity == "ir.attachment" && postgres {
        columns
            .entry("datas")
            .or_insert_with(|| json!({"type":"binary"}))["virtual"] = json!(true);
    }
    let alias = match entity {
        "ir.attachment" => Some(("datas", "raw")),
        "stock.move.line" => Some(("product_uom_id", "uom_id")),
        _ => None,
    };
    if let Some((logical, physical)) = alias
        && !columns.contains_key(logical)
        && let Some(mut info) = columns.get(physical).cloned()
    {
        info["alias_of"] = json!(physical);
        columns.insert(logical.into(), info);
    }
    fields["__xmlid"] = json!({"type":"char","virtual":true,"label":"First external ID"});
    fields["__xmlids"] = json!({"type":"list","virtual":true,"label":"All external IDs"});
    Ok(fields)
}

fn select(mut row: Value, fields: &[String]) -> Result<Value> {
    let values = row.as_object_mut().ok_or(RECORD)?;
    let mut result = serde_json::Map::new();
    for field in fields {
        let value = values.remove(field).ok_or(RECORD)?;
        result.insert(field.clone(), value);
    }
    Ok(Value::Object(result))
}

fn decoded(value: &Value) -> Result<Vec<u8>> {
    match value {
        Value::String(text) if text.len() <= MAX_FILE.div_ceil(3) * 4 => STANDARD
            .decode(text)
            .ok()
            .filter(|data| data.len() <= MAX_FILE)
            .ok_or(BLOB.into()),
        Value::Null | Value::Bool(false) => Ok(vec![]),
        _ => Err(BLOB.into()),
    }
}

fn verify_blob(data: &[u8], row: &Value) -> Result<()> {
    if data.len() > MAX_FILE
        || (!row["file_size"].is_null() && row["file_size"].as_u64() != Some(data.len() as u64))
    {
        return Err(BLOB.into());
    }
    match &row["checksum"] {
        Value::Null | Value::Bool(false) => Ok(()),
        Value::String(expected)
            if expected.is_empty() || *expected == format!("{:x}", Sha1::digest(data)) =>
        {
            Ok(())
        }
        _ => Err(BLOB.into()),
    }
}

// After strict decoding, reuse the original canonical buffer for emission.
// Odoo represents an empty binary as false or null.
fn take_binary(value: &mut Value) -> Value {
    match value.take() {
        text @ Value::String(_) => text,
        _ => Value::String(String::new()),
    }
}

fn page_size(config: &Value) -> Result<usize> {
    config
        .get("page_size")
        .map_or(Some(200), Value::as_u64)
        .filter(|n| (1..=5000).contains(n))
        .map(|n| n as usize)
        .ok_or_else(|| "page_size must be between 1 and 5000".into())
}

pub fn execute(
    req: &Request,
    emit: &mut dyn FnMut(Value) -> std::result::Result<(), String>,
) -> std::result::Result<(), String> {
    run(req, emit, false)
}

fn validate_source(req: &Request) -> Result<()> {
    page_size(&req.config)?;
    if let Some(entities) = req.config.get("entities")
        && entities
            .as_object()
            .ok_or(SOURCE)?
            .values()
            .any(|v| !v.is_object())
    {
        return Err(SOURCE.into());
    }
    Ok(())
}

pub(super) fn run(req: &Request, emit: &mut Emit<'_>, snapshot: bool) -> Result<()> {
    validate_source(req)?;
    match req.operation.as_str() {
        "rpc_check" if req.config["type"] == "odoo-rpc" => {}
        "rpc_read" if req.config["type"] == "odoo-rpc" && model(&req.entity) => {}
        "list_entities" | "module_inventory" => {}
        "discover" | "rows" | "rows_matching" | "read_binary" if model(&req.entity) => {
            if req.operation == "rows_matching" || req.operation == "read_binary" {
                if !identifier(&req.field) || virtual_field(&req.field) {
                    return Err(METADATA.into());
                }
                if req.operation == "read_binary" {
                    id(&req.key)?;
                } else {
                    for key in &req.ids {
                        id(key)?;
                    }
                }
            }
            if matches!(req.operation.as_str(), "rows" | "rows_matching")
                && (req.fields.is_empty()
                    || req.fields.len() > 1600
                    || req.fields.iter().any(|f| !identifier(f))
                    || req.fields.iter().collect::<BTreeSet<_>>().len() != req.fields.len())
            {
                return Err("Expected distinct Odoo fields".into());
            }
        }
        _ => return Err("Unsupported Odoo read operation or invalid model".into()),
    }
    match req.config["type"].as_str() {
        Some("odoo-postgres") => pg::execute(req, emit),
        Some("odoo-mcp" | "odoo-rpc") => mcp::execute(req, emit, snapshot),
        _ => Err(SOURCE.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn verifies_the_attachment_digest_size_and_strict_base64() {
        let data = decoded(&json!("YWJj")).unwrap();
        let mut row = json!({"file_size":3,"checksum":format!("{:x}",Sha1::digest(&data))});
        assert!(verify_blob(&data, &row).is_ok());
        assert!(verify_blob(b"abd", &row).is_err());
        row["file_size"] = json!(2);
        assert!(verify_blob(&data, &row).is_err());
        assert!(decoded(&json!("unsafe-base64")).is_err());
    }
    #[test]
    fn invalid_field_model_operation_and_company_fail_closed() {
        for invalid in [json!(-1), json!(false), json!(0), json!("1.1"), json!("")] {
            assert!(id(&invalid).is_err());
        }
        assert_eq!(id(&json!("2")).unwrap(), 2);
        assert!(!model("model.invalid-id"));
        assert!(model("x_example.asset"));
        let req = Request {
            entity: "x.test".into(),
            operation: "write".into(),
            ..Default::default()
        };
        assert!(execute(&req, &mut |_| panic!()).is_err());
        let req = Request {
            operation: "rows".into(),
            fields: vec!["bad column".into()],
            ..req
        };
        assert!(execute(&req, &mut |_| panic!()).is_err());
    }
}
