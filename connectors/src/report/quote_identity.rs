//! Verify a single saved quotation and the resolution of its external identity.
//! The report checker never requests an export or creates an identifier.
use super::{Checked, units};
use crate::delivery::external_id;
use chrono::NaiveDateTime;
use serde_json::Value;
use std::collections::HashSet;

const HEADER: &str = "Review the quotation identity, company, parties, currency and lifecycle.";
const TOTAL: &str = "Review the exact quotation total and currency scale.";
const LINES: &str = "Quotation line membership is incomplete, repeated or different.";
const IDENTITY: &str =
    "The quotation requires one unambiguous, independently resolved external ID.";

fn id(value: &Value) -> Checked<u64> {
    value.as_u64().filter(|n| *n > 0).ok_or(HEADER)
}

fn timestamp(value: &Value) -> Checked<String> {
    let text = value.as_str().ok_or(HEADER)?;
    let normalized = text.strip_suffix('Z').unwrap_or(text).replace('T', " ");
    NaiveDateTime::parse_from_str(&normalized, "%Y-%m-%d %H:%M:%S%.f").map_err(|_| HEADER)?;
    Ok(normalized)
}

fn quotation(data: &Value, order: u64) -> Checked<usize> {
    let expected = &data["expected"];
    let stored = &data["stored"];
    if expected.as_object().ok_or(HEADER)?.len() != 10
        || id(&stored["id"])? != order
        || id(&expected["company_id"])? != id(&data["company"])?
        || expected["name"]
            .as_str()
            .is_none_or(|s| s.trim().is_empty())
        || !matches!(
            (expected["state"].as_str(), expected["locked"].as_bool()),
            (Some("draft"), Some(false)) | (Some("sale"), Some(true))
        )
        || ["name", "state", "locked"]
            .iter()
            .any(|&key| expected[key] != stored[key])
        || timestamp(&expected["date_order"])? != timestamp(&stored["date_order"])?
    {
        return Err(HEADER);
    }
    for field in [
        "company_id",
        "partner_id",
        "partner_invoice_id",
        "currency_id",
    ] {
        if id(&expected[field])? != id(&stored[field])? {
            return Err(HEADER);
        }
    }
    let scale = data["scale"].as_u64().filter(|n| *n <= 38).ok_or(TOTAL)? as i32;
    let amount = |v: &Value| units(&v["amount_total"], scale).map_err(|_| TOTAL);
    if amount(expected)? != amount(stored)? {
        return Err(TOTAL);
    }
    let before = expected["order_line"].as_array().ok_or(LINES)?;
    let after = stored["order_line"].as_array().ok_or(LINES)?;
    if before.is_empty() || before.len() != after.len() {
        return Err(LINES);
    }
    let mut members = HashSet::with_capacity(before.len());
    for line in before {
        if !members.insert(id(line).map_err(|_| LINES)?) {
            return Err(LINES);
        }
    }
    for line in after {
        if !members.remove(&id(line).map_err(|_| LINES)?) {
            return Err(LINES);
        }
    }
    Ok(before.len())
}

fn resolution(data: &Value, order: u64) -> Checked<()> {
    let imported = data["imported"]
        .as_str()
        .filter(|s| external_id(s))
        .ok_or(IDENTITY)?;
    let bindings = data["bindings"].as_object().ok_or(IDENTITY)?;
    let (name, target) = bindings.iter().next().ok_or(IDENTITY)?;
    if bindings.len() != 1 || target.as_u64() != Some(order) {
        return Err(IDENTITY);
    }
    let result = data.get("export_data");
    if name == imported {
        return if data.get("exports").is_none() && result.is_none() {
            Ok(())
        } else {
            Err(IDENTITY)
        };
    }
    let key = name
        .strip_prefix("__export__.")
        .filter(|_| external_id(name))
        .ok_or(IDENTITY)?;
    match (
        data["exports"].as_array().ok_or(IDENTITY)?.as_slice(),
        result,
    ) {
        ([row], None) if row["name"].as_str() == Some(key) => Ok(()),
        ([], Some(export)) => {
            let [row] = export["datas"].as_array().ok_or(IDENTITY)?.as_slice() else {
                return Err(IDENTITY);
            };
            let [xid, local] = row.as_array().ok_or(IDENTITY)?.as_slice() else {
                return Err(IDENTITY);
            };
            if xid.as_str() != Some(name.as_str())
                || !(local.as_u64() == Some(order)
                    || local.as_str() == Some(order.to_string().as_str()))
            {
                return Err(IDENTITY);
            }
            Ok(())
        }
        _ => Err(IDENTITY),
    }
}

pub(super) fn check(data: &Value) -> Result<String, String> {
    let order = id(&data["order"])?;
    let lines = quotation(data, order)?;
    resolution(data, order)?;
    Ok(format!(
        "Quotations verified 1 · Lines matched {lines} · Identities resolved 1"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn packet() -> Value {
        let expected = json!({"name":"Quote A","company_id":3,"partner_id":4,"partner_invoice_id":4,
            "currency_id":5,"date_order":"2020-01-01 00:00:00","amount_total":"9007199254740993.01",
            "order_line":[9,10],"state":"draft","locked":false});
        let mut stored = expected.clone();
        stored["id"] = json!(7);
        stored["order_line"] = json!([10, 9]);
        stored["date_order"] = json!("2020-01-01T00:00:00Z");
        stored["amount_total"] = json!("9007199254740993.010");
        json!({"kind":"quote_identity","company":3,"order":7,"scale":2,"expected":expected,"stored":stored,
            "imported":"__import__.source7","bindings":{"__import__.source7":7}})
    }

    #[test]
    fn draft_and_locked_order_match_without_disclosing_data() {
        let mut v = packet();
        assert_eq!(
            super::super::check(&v).unwrap(),
            "Quotations verified 1 · Lines matched 2 · Identities resolved 1"
        );
        for key in ["expected", "stored"] {
            v[key]["state"] = json!("sale");
        }
        assert!(check(&v).is_err());
        for key in ["expected", "stored"] {
            v[key]["locked"] = json!(true);
        }
        assert!(check(&v).is_ok());
    }

    #[test]
    fn rejects_incomplete_or_changed_identity_and_duplicate_lines() {
        for key in packet()["expected"].as_object().unwrap().keys() {
            for side in ["expected", "stored"] {
                let mut v = packet();
                v[side].as_object_mut().unwrap().remove(key);
                assert!(check(&v).is_err());
            }
        }
        for (field, value) in [
            ("id", json!(8)),
            ("company_id", json!(1)),
            ("name", json!("Other")),
            ("partner_id", json!(13)),
            ("partner_invoice_id", json!(7)),
            ("currency_id", json!(6)),
            ("date_order", json!("2020-01-02T00:00:00Z")),
            ("amount_total", json!("9007199254740993.02")),
            ("locked", json!(true)),
            ("order_line", json!([9, 9])),
            ("order_line", json!([9, 12])),
        ] {
            let mut v = packet();
            v["stored"][field] = value;
            assert!(check(&v).is_err());
        }
        for lines in [json!([]), json!([9, 9]), json!([null]), json!([0])] {
            let mut v = packet();
            v["expected"]["order_line"] = lines.clone();
            v["stored"]["order_line"] = lines;
            assert!(check(&v).is_err());
        }
    }

    #[test]
    fn requires_unique_binding_and_unambiguous_export_search() {
        let mut v = packet();
        v["bindings"] = json!({"__import__.source7":16});
        assert!(check(&v).is_err());
        v["bindings"] = json!({});
        assert!(check(&v).is_err());
        v["bindings"] = json!({"__export__.quote7":7});
        assert!(check(&v).is_err());
        v["exports"] = json!([{"name":"quote7"},{"name":"other"}]);
        assert!(check(&v).is_err());
        v["exports"] = json!([{"name":"quote7"}]);
        assert!(check(&v).is_ok());
        v["bindings"]["__import__.source7"] = json!(16);
        assert!(check(&v).is_err());
    }

    #[test]
    fn saved_export_requires_same_record_and_resolved_name() {
        let mut v = packet();
        v["bindings"] = json!({"__export__.quote7":7});
        v["exports"] = json!([]);
        assert!(check(&v).is_err());
        for rows in [
            json!([]),
            json!([["__export__.quote7", 8]]),
            json!([["__export__.other", 7]]),
            json!([["__export__.quote7", 7], ["__export__.quote7", 7]]),
        ] {
            v["export_data"] = json!({"datas": rows});
            assert!(check(&v).is_err());
        }
        v["export_data"] = json!({"datas":[["__export__.quote7","7"]]});
        assert!(check(&v).is_ok());
    }
}
