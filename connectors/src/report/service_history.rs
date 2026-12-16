//! Reconstruct the three historical service actions from private exports.
//! Read-backs and checkpoints are verified without network or write access.
pub use super::issued_installments::{Decision, Plan};
use super::issued_installments::{alias, amount, checkpoint, digest, same};
use super::{Checked, positive, units};
use chrono::NaiveDateTime;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

mod orders;
mod receipts;
#[cfg(test)]
mod tests;
mod time;

const INPUT: &str = "Review the service source, company, dates and mapped identities.";
const STOCK: &str = "Physical or unresolved products and transfers need a separate workflow.";
const ORDER: &str = "Service order scope, identity or original line membership differs.";
const CHANGE: &str = "Check service receipt quantities, dates and predecessor digests.";
const TIME: &str = "Historical time identity, company, project, invoice links or hours differ.";
const RECEIPT: &str = "Service receipt missing or inconsistent with the original evidence.";
const RESTORE: &str = "restore_service_order";
const ADVANCE: &str = "advance_service_receipt";
const DELIVERY: &str = "adopt_source_delivery";

fn id(v: &Value) -> Checked<usize> {
    positive(v).map_err(|_| INPUT)
}
fn relation(v: &Value) -> Checked<usize> {
    match v.as_array().map(Vec::as_slice) {
        Some([key, label]) if label.is_string() => id(key),
        None => id(v),
        _ => Err(INPUT),
    }
}
fn list(v: &Value) -> Checked<&[Value]> {
    v.as_array().map(Vec::as_slice).ok_or(INPUT)
}
fn ids(v: &Value) -> Checked<BTreeSet<usize>> {
    let rows = list(v)?;
    let unique = rows.iter().map(id).collect::<Checked<BTreeSet<_>>>()?;
    if unique.len() != rows.len() {
        return Err(INPUT);
    }
    Ok(unique)
}
fn text(v: &Value) -> Checked<&str> {
    v.as_str().filter(|s| !s.trim().is_empty()).ok_or(INPUT)
}
fn sha(v: &Value) -> Checked<&str> {
    text(v)
        .ok()
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or(INPUT)
}
fn date(v: &Value) -> Checked<NaiveDateTime> {
    NaiveDateTime::parse_from_str(text(v)?, "%Y-%m-%d %H:%M:%S%.f").map_err(|_| INPUT)
}
fn quantity(v: &Value) -> Checked<i128> {
    units(v, 18).map_err(|_| INPUT)
}
fn service_ref(v: &Value, export: bool) -> Checked<&str> {
    let s = alias(text(v)?)?;
    if s.len() > 240
        || !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._".contains(&b))
        || !(s.starts_with("__import__.") || export && s.starts_with("__export__."))
    {
        return Err(INPUT);
    }
    Ok(s)
}
fn layout(row: &Value) -> Checked<bool> {
    match row.get("display_type") {
        Some(Value::Null | Value::Bool(false)) => Ok(false),
        Some(Value::String(s)) if matches!(s.as_str(), "line_note" | "line_section") => Ok(true),
        _ => Err(INPUT),
    }
}
fn capability(snapshot: &Value, key: &str) -> bool {
    snapshot["fields"]
        .as_array()
        .is_some_and(|v| v.iter().any(|k| k == key))
}

struct Observation {
    // Hash only immutable data. Later receipts must not invalidate the first delivery.
    scope: Value,
    receipt: Option<usize>,
}

/// Return an action and its private arguments. An interrupted checkpoint must
/// have a complete matching read-back before any action can be considered.
pub fn plan(data: &Value) -> Result<Plan, &'static str> {
    if data["kind"] != "service_history" {
        return Err(INPUT);
    }
    let generation = text(&data["target_generation"])?;
    let company = id(&data["company"])?;
    let (action, evidence) = match text(&data["operation"])? {
        RESTORE => (RESTORE, orders::request(data)?),
        ADVANCE => (ADVANCE, receipts::request(data)?),
        DELIVERY => (DELIVERY, time::request(data)?),
        _ => return Err(INPUT),
    };
    let observe = |snapshot: &Value| match action {
        RESTORE => orders::observe(&evidence, snapshot),
        ADVANCE => receipts::observe(data, &evidence, snapshot),
        _ => time::observe(data, &evidence, snapshot),
    };
    let before = observe(&data["before"])?;
    let receipt = if let Some(after) = data.get("after") {
        let observed = observe(after)?;
        if observed.scope != before.scope
            || observed.receipt.is_none()
            || (before.receipt.is_some() && observed.receipt != before.receipt)
        {
            return Err(RECEIPT);
        }
        observed.receipt
    } else {
        before.receipt
    };
    let decision = match (before.receipt, receipt) {
        (Some(_), _) => Decision::Existing,
        (None, Some(_)) => Decision::Verified,
        (None, None) => Decision::Planned,
    };
    let body = json!({"evidence":evidence});
    let plan_sha256 = digest(json!([
        "service-history-v1",
        generation,
        company,
        action,
        body,
        before.scope
    ]))?;
    let receipt_sha256 = receipt
        .map(|rid| digest(json!(["service-receipt-v1", plan_sha256, rid])))
        .transpose()?;
    checkpoint(data, &plan_sha256, receipt_sha256.as_deref())?;
    Ok(Plan {
        company,
        action,
        body,
        decision,
        plan_sha256,
        receipt_sha256,
    })
}

pub(super) fn check(data: &Value) -> Result<String, String> {
    let p = plan(data)?;
    let status = match p.decision {
        Decision::Planned => "Plan only",
        Decision::Verified => "Read-back verified",
        Decision::Existing => "Existing receipt verified",
    };
    let e = &p.body["evidence"];
    let counts = match p.action {
        RESTORE => format!(
            "Orders 1 · Lines {} · Manual receipts {}",
            id(&e["line_count"])?,
            e["manual_receipts"].as_object().map_or(0, |m| m.len())
        ),
        ADVANCE => "Service changes 1".to_owned(),
        _ => format!(
            "Time entries {} · Invoice items {}",
            list(&e["source_time_keys"])?.len(),
            list(&e["invoice_item_ids"])?.len()
        ),
    };
    Ok(format!("{status} · {counts}"))
}
