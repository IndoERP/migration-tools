//! Prepare the original signed settlement schedule for one staged commercial
//! document. This module owns no transport and never posts or retries a request.
use super::{Checked, positive};
use crate::delivery::external_id;
use chrono::NaiveDate;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap, HashSet};

mod party;
#[cfg(test)]
mod tests;

const INPUT: &str = "Review the original installment identities, dates and company scope.";
const MONEY: &str = "Check the original exact signed amounts and their decimal range.";
const OWNER: &str =
    "Check destination aliases, document membership, currencies and item ownership.";
const RECEIPT: &str = "The posted document or its original installment receipt differs.";
const STOP: &str =
    "Stop and review the previous attempt, target generation and receipt before continuing.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Unattempted plan only. The caller still needs separate write approval.
    Planned,
    /// A fresh read-back matches the plan and receipt.
    Verified,
    /// The destination already carries the required receipt. Skip it.
    Existing,
}

/// Private values for an operator. Never log the request or its fingerprints.
pub struct Plan {
    pub company: usize,
    pub action: &'static str,
    pub body: Value,
    pub plan_sha256: String,
    pub receipt_sha256: Option<String>,
    pub decision: Decision,
}

fn id(v: &Value) -> Checked<usize> {
    positive(v).map_err(|_| OWNER)
}

pub(super) fn alias(s: &str) -> Checked<&str> {
    if s.len() <= 512 && external_id(s) {
        Ok(s)
    } else {
        Err(INPUT)
    }
}

pub(super) fn day(v: &Value) -> Checked<&str> {
    let s = v.as_str().ok_or(INPUT)?;
    let date = s.parse::<NaiveDate>().map_err(|_| INPUT)?;
    if s.len() != 10 || s.starts_with("0000") || date.to_string() != s {
        return Err(INPUT);
    }
    Ok(s)
}

// The source permits up to 29 integral and 28 fractional digits at once.
// A scaled i128 cannot represent that domain. Expand bounded decimal strings
// directly, preserving source scale and never converting through a float.
pub(super) fn amount(v: &Value, source: bool) -> Checked<String> {
    let raw = match v {
        Value::String(s) => s.as_str(),
        Value::Number(n) if !source || !n.as_str().contains(['.', 'e', 'E']) => n.as_str(),
        _ => return Err(MONEY),
    };
    if raw.len() > 100 {
        return Err(MONEY);
    }
    let (s, exponent) = match raw.split_once(['e', 'E']) {
        Some((s, e)) => (s, e.parse::<i32>().map_err(|_| MONEY)?),
        None => (raw, 0),
    };
    let unsigned = s.strip_prefix(['+', '-']).unwrap_or(s);
    let (whole, frac) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    let digits = format!("{whole}{frac}");
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(MONEY);
    }
    let significant = digits.trim_start_matches('0');
    if significant.is_empty() {
        return Ok("0".to_owned());
    }
    let power = exponent.checked_sub(frac.len() as i32).ok_or(MONEY)?;
    let point = (significant.len() as i32).checked_add(power).ok_or(MONEY)?;
    if power < -28 || !(-27..=29).contains(&point) {
        return Err(MONEY);
    }
    let sign = if raw.starts_with('-') { "-" } else { "" };
    if point <= 0 {
        Ok(format!(
            "{sign}0.{}{significant}",
            "0".repeat((-point) as usize)
        ))
    } else if power >= 0 {
        Ok(format!("{sign}{significant}{}", "0".repeat(power as usize)))
    } else {
        let (left, right) = significant.split_at(point as usize);
        Ok(format!("{sign}{left}.{right}"))
    }
}

pub(super) fn same(v: &Value, expected: &str) -> Checked<()> {
    fn trim(s: &str) -> &str {
        if s.contains('.') {
            s.trim_end_matches('0').trim_end_matches('.')
        } else {
            s
        }
    }
    if trim(&amount(v, false)?) != trim(expected) {
        return Err(MONEY);
    }
    Ok(())
}

fn schedule(data: &Value) -> Checked<Value> {
    let rows = data["installments"]
        .as_array()
        .filter(|a| (1..=200).contains(&a.len()))
        .ok_or(INPUT)?;
    let mut ids = HashSet::new();
    let mut refs = HashSet::new();
    let mut body = json!({
        "ids":[id(&data["document_id"])?], "document_ref":alias(data["document_ref"].as_str().ok_or(INPUT)?)?,
        "issued_due": day(&data["due"])?, "line_refs":[], "maturities":[], "balances":[], "amounts_currency":[]
    });
    for row in rows {
        let name = alias(row["external_id"].as_str().ok_or(INPUT)?)?;
        if !ids.insert(id(&row["target_id"])?) || !refs.insert(name) {
            return Err(INPUT);
        }
        for (key, value) in [
            ("line_refs", json!(name)),
            ("maturities", json!(day(&row["maturity"])?)),
            ("balances", json!(amount(&row["balance"], true)?)),
            (
                "amounts_currency",
                json!(amount(&row["amount_currency"], true)?),
            ),
        ] {
            body[key].as_array_mut().ok_or(INPUT)?.push(value);
        }
    }
    Ok(body)
}

fn readback(
    data: &Value,
    body: &Value,
    snapshot: &Value,
    party: Option<&party::Party<'_>>,
) -> Checked<(BTreeSet<usize>, bool)> {
    let doc = &snapshot["document"];
    let bindings = &snapshot["bindings"];
    let rows = data["installments"].as_array().ok_or(INPUT)?;
    let receipt = doc.get("issued_installments").ok_or(OWNER)?;
    let source = &receipt["source"];
    let posted = match doc["state"].as_str() {
        Some("draft")
            if receipt.is_null()
                || receipt == false
                || receipt.as_object().is_some_and(|m| m.is_empty()) =>
        {
            false
        }
        Some("posted") => true,
        _ => return Err(RECEIPT),
    };
    let doc_ref = body["document_ref"].as_str().ok_or(INPUT)?;
    if doc["id"] != data["document_id"]
        || doc["company_id"] != data["company"]
        || doc["currency_id"] != data["currency_id"]
        || bindings["account.move"]
            .as_object()
            .is_none_or(|o| o.len() != 1)
        || bindings["account.move"][doc_ref] != doc["id"]
    {
        return Err(OWNER);
    }
    let line_ids = doc["line_ids"].as_array().ok_or(OWNER)?;
    let members = line_ids.iter().map(id).collect::<Checked<BTreeSet<_>>>()?;
    let mut lines = HashMap::new();
    for item in snapshot["lines"].as_array().ok_or(OWNER)? {
        let tid = id(&item["id"])?;
        if !members.contains(&tid)
            || item["move_id"] != doc["id"]
            || item["company_id"] != data["company"]
            || !matches!(
                item["display_type"].as_str(),
                Some("product" | "tax" | "payment_term" | "line_note" | "line_section")
            )
            || lines.insert(tid, item).is_some()
        {
            return Err(OWNER);
        }
    }
    if members.len() != line_ids.len()
        || members.len() != lines.len()
        || lines
            .values()
            .filter(|r| r["display_type"] == "payment_term")
            .count()
            != rows.len()
    {
        return Err(OWNER);
    }
    if posted
        && (doc["invoice_date_due"] != data["due"]
            || source["issued_due"] != data["due"]
            || source["document_ref"] != data["document_ref"]
            || source["company_id"] != data["company"]
            || source["currency_id"] != data["currency_id"]
            || source["installments"]
                .as_object()
                .is_none_or(|o| o.len() != rows.len()))
    {
        return Err(RECEIPT);
    }
    if let Some(p) = party {
        p.verify(snapshot, posted)?;
    } else if bindings["account.move.line"]
        .as_object()
        .is_none_or(|o| o.len() != rows.len())
        || source.get("ledger_party").is_some()
        || source.get("commercial_parent").is_some()
    {
        return Err(OWNER);
    }
    for (idx, row) in rows.iter().enumerate() {
        let name = row["external_id"].as_str().ok_or(INPUT)?;
        let line = lines.get(&id(&row["target_id"])?).ok_or(OWNER)?;
        if bindings["account.move.line"][name] != row["target_id"]
            || line["currency_id"] != data["currency_id"]
            || line["display_type"] != "payment_term"
        {
            return Err(OWNER);
        }
        let detail = &source["installments"][name];
        if posted
            && (detail["id"] != row["target_id"]
                || detail["maturity"] != row["maturity"]
                || line["date_maturity"] != row["maturity"])
        {
            return Err(RECEIPT);
        }
        for (key, column) in [
            ("balance", "balances"),
            ("amount_currency", "amounts_currency"),
        ] {
            let expected = body[column][idx].as_str().ok_or(MONEY)?;
            same(&line[key], expected)?;
            if posted {
                same(&detail[key], expected)?;
            }
        }
    }
    Ok((members, posted))
}

pub(super) fn digest(mut data: Value) -> Checked<String> {
    data.sort_all_objects();
    let mut h = Sha256::new();
    serde_json::to_writer(&mut h, &data).map_err(|_| STOP)?;
    Ok(format!("{:x}", h.finalize()))
}

// An attempt can be resolved only by a matching independent receipt.
// Never allow an interrupted or stale packet to become a fresh plan.
pub(super) fn checkpoint(
    data: &Value,
    plan_sha256: &str,
    receipt_sha256: Option<&str>,
) -> Checked<()> {
    if let Some(cp) = data.get("checkpoint") {
        if cp["plan_sha256"] != plan_sha256 || receipt_sha256.is_none() {
            return Err(STOP);
        }
        match cp["state"].as_str() {
            Some("attempted") if cp.get("receipt_sha256").is_none() => {}
            Some("verified") if cp["receipt_sha256"].as_str() == receipt_sha256 => {}
            _ => return Err(STOP),
        }
    }
    Ok(())
}

/// Recompute the mapped action and compare independent read-backs. A previous
/// attempt without a complete posted receipt never becomes a new draft plan.
pub fn plan(data: &Value) -> Result<Plan, &'static str> {
    if data["kind"] != "issued_installments"
        || data["target_generation"]
            .as_str()
            .is_none_or(|g| g.trim().is_empty())
    {
        return Err(INPUT);
    }
    let company = id(&data["company"])?;
    id(&data["currency_id"])?;
    let mut body = schedule(data)?;
    let party = party::prepare(data, &mut body)?;
    let action = party
        .as_ref()
        .map_or("action_post_with_issued_installments", |p| p.action);
    let before = &data["before"];
    let (members, posted) = readback(data, &body, before, party.as_ref())?;
    let plan_sha256 = digest(json!([
        "issued-installments-v1",
        data["target_generation"],
        company,
        data["currency_id"],
        action,
        body,
        before["bindings"],
        members,
        data["commercial_parent"],
        data["ledger_party"]
    ]))?;
    let (decision, receipt) = if let Some(after) = data.get("after") {
        let (observed, complete) = readback(data, &body, after, party.as_ref())?;
        let saved = &after["document"]["issued_installments"];
        if !complete
            || observed != members
            || posted && before["document"]["issued_installments"] != *saved
        {
            return Err(RECEIPT);
        }
        (
            if posted {
                Decision::Existing
            } else {
                Decision::Verified
            },
            Some(saved),
        )
    } else if posted {
        (
            Decision::Existing,
            Some(&before["document"]["issued_installments"]),
        )
    } else {
        (Decision::Planned, None)
    };
    let receipt_sha256 = receipt.cloned().map(digest).transpose()?;
    checkpoint(data, &plan_sha256, receipt_sha256.as_deref())?;
    Ok(Plan {
        company,
        action,
        body,
        plan_sha256,
        receipt_sha256,
        decision,
    })
}

pub(super) fn check(data: &Value) -> Result<String, String> {
    let p = plan(data)?;
    let status = match p.decision {
        Decision::Planned => "Draft plan only",
        Decision::Verified => "Read-back verified",
        Decision::Existing => "Existing receipt verified",
    };
    Ok(format!(
        "{status} · Documents 1 · Installments {} · Receipts {}",
        p.body["line_refs"].as_array().ok_or(INPUT)?.len(),
        usize::from(p.receipt_sha256.is_some())
    ))
}
