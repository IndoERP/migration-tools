//! Shared streaming connectors. Only the operator can enable target writes.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use url::Url;

pub mod delivery;
mod enterprise;
mod files;
mod odoo;
pub use odoo::rpc_session;
mod odoo_xml;
mod originals;
pub mod report;
mod target;

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub config: Value,
    pub operation: String,
    #[serde(default)]
    pub base: PathBuf,
    #[serde(default)]
    pub entity: String,
    #[serde(default)]
    pub fields: Vec<String>,
    #[serde(default)]
    pub company: Option<Value>,
    #[serde(default)]
    pub key: Value,
    #[serde(default)]
    pub field: String,
    #[serde(default)]
    pub ids: Vec<Value>,
    #[serde(default)]
    pub body: Value,
    #[serde(skip)]
    pub allow_write: bool,
    #[serde(default)]
    pub assembling_journal: bool,
}

pub fn identifier(value: &str) -> bool {
    value
        .as_bytes()
        .first()
        .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

pub fn secret(name: &Value) -> Result<String, String> {
    name.as_str()
        .filter(|s| identifier(s))
        .and_then(|s| std::env::var(s).ok())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Missing credential in the operator environment".into())
}

pub fn service_url(value: &str) -> Result<Url, String> {
    let err = "Provide an HTTPS service URL without credentials or parameters";
    let authority = value
        .split_once("://")
        .ok_or(err)?
        .1
        .split('/')
        .next()
        .ok_or(err)?;
    let url = Url::parse(value).map_err(|_| err)?;
    if authority.is_empty()
        || authority.contains('@')
        || value
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.host().is_none()
    {
        return Err(err.into());
    }
    let local = match url.host() {
        Some(url::Host::Domain(host)) => {
            host.trim_end_matches('.') == "localhost"
                || host.trim_end_matches('.').ends_with(".localhost")
        }
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    };
    if url.scheme() != "https" && !(local && url.scheme() == "http") {
        return Err(err.into());
    }
    Ok(url)
}

pub fn execute(
    req: &Request,
    emit: &mut dyn FnMut(Value) -> Result<(), String>,
) -> Result<(), String> {
    match req.config["type"].as_str() {
        Some("file") => files::execute(req, emit),
        Some("sap" | "oracle" | "dynamics") => enterprise::execute(req, emit),
        Some("odoo-rpc") if req.operation == "stream_binary" => odoo_xml::execute(req, emit),
        Some("odoo-mcp" | "odoo-postgres" | "odoo-rpc") => odoo::execute(req, emit),
        Some("erpforall")
            if matches!(
                req.operation.as_str(),
                "verify-original" | "restore-original"
            ) =>
        {
            originals::execute(req, emit)
        }
        Some("erpforall") => target::execute(req, emit),
        _ => Err("Unknown connector type".into()),
    }
}

mod extract;
pub use extract::{extract_csv, read_request};
pub mod cutover;
pub mod opening;
pub mod pipeline;
