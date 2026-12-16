//! The desktop runs its own binary once per metadata request. No plugin or
//! executable selected by a project file ever receives connection credentials.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;

mod backup;
mod postgres;
mod rpc;

const INVALID: &str = "Invalid source discovery settings.";
const METADATA: &str = "Invalid source metadata. Check registry access and the selected model.";
const LIMIT: u64 = 64 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Request {
    kind: String,
    address: String,
    #[serde(default)]
    port: String,
    #[serde(default)]
    database: String,
    #[serde(default)]
    user: String,
    #[serde(default)]
    secret: String,
    #[serde(default)]
    model: String,
}

fn postgres_tool(name: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .filter(|p| p.is_absolute())
        .chain(
            [
                "/opt/homebrew/opt/postgresql@18/bin",
                "/usr/local/opt/postgresql@18/bin",
                "/usr/lib/postgresql/18/bin",
                "/usr/bin",
            ]
            .map(std::path::PathBuf::from),
        )
        .map(|dir| dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX)))
        .find(|p| p.is_file())
}

fn identifier(s: &str, model: bool) -> bool {
    !s.is_empty()
        && s.len() <= 256
        && (model || !s.contains('.'))
        && s.split('.').all(|part| {
            part.as_bytes()
                .first()
                .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
                && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
}

fn clean(data: Value, model: &str) -> Result<Value, &'static str> {
    let names = |key: &str, dotted| {
        data[key]
            .as_array()
            .ok_or(METADATA)?
            .iter()
            .map(|v| v.as_str().filter(|s| identifier(s, dotted)).ok_or(METADATA))
            .collect::<Result<BTreeSet<_>, _>>()
    };
    let models = names("models", true)?;
    let modules = names("modules", false)?;
    if models.is_empty() || (!model.is_empty() && !models.contains(model)) {
        return Err(METADATA);
    }
    let mut fields = BTreeMap::new();
    if !model.is_empty() {
        for f in data["fields"].as_array().ok_or(METADATA)? {
            let name = f["name"]
                .as_str()
                .filter(|s| identifier(s, false))
                .ok_or(METADATA)?;
            let kind = f["type"]
                .as_str()
                .filter(|s| identifier(s, false))
                .ok_or(METADATA)?;
            let relation = match &f["relation"] {
                Value::Null | Value::Bool(false) => "",
                Value::String(s) if s.is_empty() || identifier(s, true) => s,
                _ => return Err(METADATA),
            };
            let field = json!({"name":name,"type":kind,"required":f["required"] == true,"relation":relation});
            if fields.insert(name, field).is_some() {
                return Err(METADATA);
            }
        }
    }
    let warnings: Vec<_> = data["warnings"]
        .as_array()
        .ok_or(METADATA)?
        .iter()
        .filter_map(Value::as_str)
        .filter(|s| {
            matches!(
                *s,
                "Installed modules unavailable. Check registry read permissions."
                    | "Backup metadata only. Verify installed fields and permissions on the target."
                    | "Some modules have pending installation changes."
            )
        })
        .collect();
    Ok(
        json!({"models":models, "modules":modules,"fields":fields.into_values().collect::<Vec<_>>(),"warnings":warnings}),
    )
}

fn inspect(bytes: &[u8]) -> Result<Value, &'static str> {
    if bytes.len() as u64 > LIMIT {
        return Err(INVALID);
    }
    let r: Request = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
    let req = serde_json::to_value(&r).map_err(|_| INVALID)?;
    if r.address.trim().is_empty()
        || (!r.model.is_empty() && !identifier(&r.model, true))
        || req
            .as_object()
            .ok_or(INVALID)?
            .values()
            .any(|v| v.as_str().is_none_or(|s| s.contains('\0')))
    {
        return Err(INVALID);
    }
    if r.kind != "backup" && (r.database.is_empty() || r.user.is_empty() || r.secret.is_empty()) {
        return Err(INVALID);
    }
    let result = match r.kind.as_str() {
        "postgres" => postgres::discover(&req, &r.model),
        "backup" => backup::discover(&req, &r.model),
        "rpc" => rpc::discover(&req, &r.model),
        _ => return Err(INVALID),
    }?;
    clean(result, &r.model)
}

pub(super) fn serve() {
    let mut bytes = Vec::new();
    let result = std::io::stdin()
        .lock()
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| INVALID)
        .and_then(|_| inspect(&bytes));
    bytes.fill(0);
    let reply = result.unwrap_or_else(|reason| json!({"error":reason}));
    let _ = serde_json::to_writer(std::io::stdout().lock(), &reply);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn credentials_and_non_metadata_are_never_returned() {
        let mut data = json!({"models":["demo.item"], "modules":["example"], "warnings":["private"],
          "fields":[{"name":"x_code","type":"char","label":"private"}]});
        let safe = clean(data.clone(), "demo.item").unwrap();
        assert!(!safe.to_string().contains("private"));
        assert_eq!(safe["fields"][0]["name"], "x_code");
        data["fields"][0]["relation"] = json!("untrusted label");
        assert!(clean(data, "demo.item").is_err());
        assert!(inspect(br#"{"kind":"rpc","address":"a","address":"b"}"#).is_err());
        assert!(inspect(&vec![b' '; LIMIT as usize + 1]).is_err());
    }
}
