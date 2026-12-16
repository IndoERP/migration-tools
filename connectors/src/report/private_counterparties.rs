//! Resolve an opaque party alias without ever accepting source contact details
//! as import fields. The target transport uses the same checks as Studio.
use super::{
    Checked,
    issued_installments::{checkpoint, digest},
};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};

const NAME: &str = "Private archived party";
const TYPE: &str = "archived_private";
const INPUT: &str = "Expected one company and an opaque archived party reference.";
const UNSUPPORTED: &str = "The target lacks native private archived counterparties.";
const IDENTITY: &str = "The archived party does not match its destination binding.";
const PRIVACY: &str = "Expected an inactive, anonymous, company-bound archived party.";
const WITHHELD: [&str; 11] = [
    "parent_id",
    "ref",
    "email",
    "phone",
    "vat",
    "street",
    "street2",
    "city",
    "zip",
    "website",
    "user_ids",
];

pub(crate) fn validate(company: u64, alias: &str) -> Checked<()> {
    if company == 0
        || !alias
            .strip_prefix("__import__.archived_party_")
            .is_some_and(|token| {
                token.len() == 32 && token.bytes().all(|c| matches!(c,b'0'..=b'9'|b'a'..=b'f'))
            })
    {
        return Err(INPUT);
    }
    Ok(())
}

// UUID v5 in the URL namespace. Keep the existing key across operator upgrades.
// SHA-1 here is the UUID format requirement, never a source privacy transform.
fn idempotency_key(company: u64, alias: &str) -> String {
    const URL_NAMESPACE: u128 = 0x6ba7b811_9dad_11d1_80b4_00c04fd430c8;
    let mut hash = Sha1::new();
    hash.update(URL_NAMESPACE.to_be_bytes());
    hash.update(format!("archived-party:{company}:{alias}"));
    let mut bytes = hash.finalize();
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let s = format!("{bytes:x}");
    format!(
        "{}-{}-{}-{}-{}",
        &s[..8],
        &s[8..12],
        &s[12..16],
        &s[16..20],
        &s[20..32]
    )
}

pub(crate) struct Load {
    pub fields: Vec<String>,
    pub body: Value,
    pub key: String,
}

pub(crate) fn prepare(company: u64, alias: &str, meta: &Value) -> Checked<Load> {
    validate(company, alias)?;
    let choices = meta["type"]["selection"].as_array().ok_or(UNSUPPORTED)?;
    if !choices.iter().any(|pair| {
        matches!(pair.as_array().map(Vec::as_slice),Some([key, label]) if key == TYPE && label.is_string())
    }) {
        return Err(UNSUPPORTED);
    }
    Ok(Load {
        fields: ["name", "type", "active", "company_id/.id"]
            .map(String::from)
            .to_vec(),
        body: json!({"data":[[alias, NAME, TYPE, "False", company.to_string()]]}),
        key: idempotency_key(company, alias),
    })
}

pub(crate) fn fields() -> Vec<String> {
    ["name", "type", "active", "company_id"]
        .into_iter()
        .chain(WITHHELD)
        .map(String::from)
        .collect()
}

fn empty(field: &str, value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => true,
        Value::String(s) => s.is_empty(),
        Value::Array(values) => field == "user_ids" && values.is_empty(),
        _ => false,
    }
}

/// Return None only for a confirmed unbound alias before creation. Missing
/// fields, ambiguous responses and missing post-write identities all stop.
pub(crate) fn readback(
    company: u64,
    alias: &str,
    bindings: &Value,
    records: &Value,
    created: Option<u64>,
) -> Checked<Option<u64>> {
    validate(company, alias)?;
    let assigned = bindings.as_object().ok_or(IDENTITY)?;
    let rows = records.as_object().ok_or(IDENTITY)?;
    if assigned.is_empty() && rows.is_empty() && created.is_none() {
        return Ok(None);
    }
    let id = bindings[alias]
        .as_u64()
        .filter(|n| *n > 0)
        .ok_or(IDENTITY)?;
    if assigned.len() != 1 || rows.len() != 1 || created.is_some_and(|new| new != id) {
        return Err(IDENTITY);
    }
    let row = rows.get(&id.to_string()).ok_or(IDENTITY)?;
    if row["id"] != id {
        return Err(IDENTITY);
    }
    if row["name"] != NAME
        || row["type"] != TYPE
        || row["active"] != false
        || row["company_id"] != company
        || WITHHELD
            .iter()
            .any(|&key| row.get(key).is_none_or(|v| !empty(key, v)))
    {
        return Err(PRIVACY);
    }
    Ok(Some(id))
}

pub(super) fn check(data: &Value) -> Result<String, String> {
    if data["kind"] != "private_counterparties"
        || data["target_generation"]
            .as_str()
            .is_none_or(|g| g.trim().is_empty())
    {
        return Err(INPUT.into());
    }
    let alias = data["external_id"].as_str().ok_or(INPUT)?;
    let company = data["company"].as_u64().ok_or(INPUT)?;
    let load = prepare(company, alias, &data["meta"])?;
    let plan = digest(json!([
        "private-counterparty-v1",
        data["target_generation"],
        company,
        load.fields,
        load.body,
        load.key
    ]))?;
    let snapshot =
        |s: &Value, created| readback(company, alias, &s["bindings"], &s["records"], created);
    let before = snapshot(&data["before"], None)?;
    let (id, status) = match (before, data.get("created"), data.get("after")) {
        (None, None, None) => (None, "Missing · Read only"),
        (None, Some(created), Some(after)) => {
            let Some([only]) = created.as_array().map(Vec::as_slice) else {
                return Err(IDENTITY.into());
            };
            let created = only.as_u64().filter(|n| *n > 0).ok_or(IDENTITY)?;
            (snapshot(after, Some(created))?, "Read-back verified")
        }
        (Some(id), None, after) => {
            if let Some(after) = after
                && snapshot(after, None)? != Some(id)
            {
                return Err(IDENTITY.into());
            }
            (Some(id), "Existing identity verified")
        }
        _ => return Err(IDENTITY.into()),
    };
    let receipt = id.map(|id| digest(json!([plan, id]))).transpose()?;
    checkpoint(data, &plan, receipt.as_deref())?;
    Ok(format!(
        "Private counterparties {} · {status}",
        usize::from(id.is_some())
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> Value {
        crate::report::parse(include_bytes!(
            "../../../examples/delivery/private-counterparties.json"
        ))
        .unwrap()
    }

    #[test]
    fn legacy_uuid_and_fixed_anonymous_import_data_are_stable() {
        let v = sample();
        let alias = v["external_id"].as_str().unwrap();
        let load = prepare(7, alias, &v["meta"]).unwrap();
        assert_eq!(load.key, "c13205f3-9710-5ef0-b6c6-fcf264334ed2");
        assert_eq!(load.fields, ["name", "type", "active", "company_id/.id"]);
        assert_eq!(
            load.body,
            json!({"data":[[alias,"Private archived party","archived_private","False","7"]]})
        );
        assert_ne!(load.key, prepare(8, alias, &v["meta"]).unwrap().key);
        assert_eq!(fields().len(), 15);
    }

    #[test]
    fn absent_then_created_then_existing_never_reuses_a_new_id() {
        let mut v = sample();
        assert_eq!(
            crate::report::check(&v).unwrap(),
            "Private counterparties 1 · Read-back verified"
        );
        let after = v.as_object_mut().unwrap().remove("after").unwrap();
        assert!(check(&v).is_err());
        v.as_object_mut().unwrap().remove("created");
        assert!(check(&v).unwrap().contains("Missing"));
        v["before"] = after;
        assert!(check(&v).unwrap().contains("Existing"));
        v["created"] = json!([12]);
        assert!(check(&v).is_err());
    }

    #[test]
    fn checkpoint_pins_the_target_generation_and_resolved_identity() {
        let mut v = sample();
        let load = prepare(7, v["external_id"].as_str().unwrap(), &v["meta"]).unwrap();
        let plan = digest(json!([
            "private-counterparty-v1",
            "demo-1",
            7,
            load.fields,
            load.body,
            load.key
        ]))
        .unwrap();
        v["checkpoint"] = json!({"state":"verified","plan_sha256":plan,"receipt_sha256":digest(json!([plan,12])).unwrap()});
        assert!(check(&v).is_ok());
        v["target_generation"] = json!("demo-2");
        assert!(check(&v).is_err());
        v["target_generation"] = json!("demo-1");
        v["checkpoint"]["receipt_sha256"] = json!(digest(json!([plan, 99])).unwrap());
        assert!(check(&v).is_err());
        v["checkpoint"] = json!({"state":"attempted","plan_sha256":plan});
        assert!(check(&v).is_ok());
        v.as_object_mut().unwrap().remove("created");
        v.as_object_mut().unwrap().remove("after");
        assert!(check(&v).is_err());
    }

    #[test]
    fn refuses_identity_drift_incomplete_metadata_and_disclosed_fields() {
        let v = sample();
        for (key, value) in [
            ("/company", json!(0)),
            ("/external_id", json!("__import__.plain_1")),
            (
                "/external_id",
                json!(format!("__import__.archived_party_{}", "A".repeat(32))),
            ),
            ("/meta/type/selection", json!([["contact", "User"]])),
            ("/created", json!([12, 12])),
            ("/created", json!([42])),
            ("/after/records/12/id", json!(13)),
            ("/after/records/12/active", json!(true)),
            ("/after/records/12/company_id", json!(8)),
            ("/after/records/12/type", json!("contact")),
            ("/after/records/12/name", json!("unexpected")),
        ] {
            let mut bad = v.clone();
            *bad.pointer_mut(key).unwrap() = value;
            assert!(check(&bad).is_err(), "{key}");
        }
        for key in WITHHELD {
            let mut bad = v.clone();
            let row = &mut bad["after"]["records"]["12"];
            row.as_object_mut().unwrap().remove(key);
            assert_eq!(check(&bad), Err(PRIVACY.into()));
            bad["after"]["records"]["12"][key] = json!("unexpected");
            assert_eq!(check(&bad), Err(PRIVACY.into()));
        }
    }
}
