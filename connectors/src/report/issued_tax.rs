//! Verify the complete tax ledger of an issued invoice or bill. No transport
//! or posting is performed here. Only an unattempted draft may produce a plan.
pub use super::issued_installments::{Decision, Plan};
use super::{
    Checked,
    issued_installments::{alias, amount, checkpoint, digest, same},
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};

const INPUT: &str = "Check issued tax references, legal company and exact signed amounts.";
const LEDGER: &str =
    "The staged tax ledger differs in membership, tax, account, currency or amount.";
const RECEIPT: &str = "The original issued tax receipt is incomplete or has changed.";
const ACTION: &str = "action_adopt_issued_tax_items";

fn id(v: &Value) -> Checked<i64> {
    v.as_i64().filter(|n| *n > 0).ok_or(INPUT)
}

fn request(data: &Value) -> Checked<Value> {
    let doc_ref = alias(data["document_ref"].as_str().ok_or(INPUT)?)?;
    let document = id(&data["document_id"])?;
    let currency = id(&data["currency_id"])?;
    let local = id(&data["company_currency_id"])? == currency;
    let rows = data["items"]
        .as_array()
        .filter(|a| (1..=500).contains(&a.len()))
        .ok_or(INPUT)?;
    let mut refs = HashSet::new();
    let mut ids = HashSet::new();
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let name = alias(row["line_ref"].as_str().ok_or(INPUT)?)?;
        let balance = amount(&row["balance"], true)?;
        let foreign = amount(&row["amount_currency"], true)?;
        if !ids.insert(id(&row["line_id"])?)
            || !refs.insert(name)
            || id(&row["currency_id"])? != currency
            || balance.starts_with('-') != foreign.starts_with('-')
            || (balance == "0") != (foreign == "0")
        {
            return Err(INPUT);
        }
        if local {
            same(&row["amount_currency"], &balance)?;
        }
        // The action resolves each external identity itself. Never supply a
        // destination journal item id in place of that binding.
        items.push(json!({"line_ref":name,"tax_id":id(&row["tax_id"])?,
            "repartition_id":id(&row["repartition_id"])?,"account_id":id(&row["account_id"])?,
            "currency_id":currency,"balance":balance,"amount_currency":foreign}));
    }
    Ok(json!({"ids":[document],"document_ref":doc_ref,"items":items}))
}

fn compare_amounts(observed: &Value, expected: &Value) -> Checked<()> {
    for key in ["balance", "amount_currency"] {
        same(&observed[key], expected[key].as_str().ok_or(INPUT)?)?;
    }
    Ok(())
}

struct Snapshot {
    ledger: String,
    receipt: Option<String>,
}

fn readback(data: &Value, body: &Value, snapshot: &Value) -> Checked<Snapshot> {
    let doc = &snapshot["document"];
    let bindings = &snapshot["bindings"];
    let name = body["document_ref"].as_str().ok_or(INPUT)?;
    let rows = data["items"].as_array().ok_or(INPUT)?;
    if !matches!(
        doc["move_type"].as_str(),
        Some(
            "in_invoice"
                | "out_invoice"
                | "in_refund"
                | "out_refund"
                | "in_receipt"
                | "out_receipt"
        )
    ) || !matches!(doc["state"].as_str(), Some("draft" | "posted"))
        || doc["id"] != data["document_id"]
        || doc["company_id"] != data["company"]
        || doc["currency_id"] != data["currency_id"]
        || bindings["account.move"]
            .as_object()
            .is_none_or(|map| map.len() != 1)
        || bindings["account.move"][name] != doc["id"]
        || bindings["account.move.line"]
            .as_object()
            .is_none_or(|map| map.len() != rows.len())
    {
        return Err(LEDGER);
    }
    let line_ids = doc["line_ids"].as_array().ok_or(LEDGER)?;
    let mut members = line_ids.iter().map(id).collect::<Checked<HashSet<_>>>()?;
    if members.len() != line_ids.len() {
        return Err(LEDGER);
    }
    let mut taxes = HashMap::new();
    let mut ledger = BTreeMap::new();
    for line in snapshot["lines"].as_array().ok_or(LEDGER)? {
        let key = id(&line["id"])?;
        if !members.remove(&key)
            || line["company_id"] != data["company"]
            || line["move_id"] != doc["id"]
        {
            return Err(LEDGER);
        }
        let role = line["display_type"].as_str().ok_or(LEDGER)?;
        let facts = match role {
            "tax" => {
                taxes.insert(key, line);
                json!([
                    role,
                    line.get("analytic_account_id").ok_or(LEDGER)?,
                    line.get("analytic_distribution").ok_or(LEDGER)?
                ])
            }
            "product" | "payment_term" | "line_note" | "line_section" => json!([role]),
            _ => return Err(LEDGER),
        };
        ledger.insert(key, facts);
    }
    if !members.is_empty() || taxes.len() != rows.len() {
        return Err(LEDGER);
    }

    let receipt = doc.get("issued_tax_items").ok_or(RECEIPT)?;
    let existing = !(receipt.is_null()
        || receipt == false
        || receipt.as_object().is_some_and(|r| r.is_empty()));
    let mut originals = HashMap::new();
    if existing {
        if receipt["document_ref"] != data["document_ref"]
            || receipt["company_id"] != data["company"]
            || receipt["currency_id"] != data["currency_id"]
            || receipt["move_type"] != doc["move_type"]
        {
            return Err(RECEIPT);
        }
        for record in receipt["items"]
            .as_array()
            .filter(|items| items.len() == rows.len())
            .ok_or(RECEIPT)?
        {
            if originals.insert(id(&record["line_id"])?, record).is_some() {
                return Err(RECEIPT);
            }
        }
    } else if doc["state"] != "draft" {
        return Err(RECEIPT);
    }

    for (idx, row) in rows.iter().enumerate() {
        let key = id(&row["line_id"])?;
        let item = &body["items"][idx];
        let line = taxes.get(&key).ok_or(LEDGER)?;
        if bindings["account.move.line"][item["line_ref"].as_str().ok_or(INPUT)?] != row["line_id"]
            || line["tax_line_id"] != item["tax_id"]
            || line["tax_repartition_line_id"] != item["repartition_id"]
            || line["account_id"] != item["account_id"]
            || line["currency_id"] != item["currency_id"]
        {
            return Err(LEDGER);
        }
        compare_amounts(line, item)?;
        if existing {
            let record = originals.get(&key).ok_or(RECEIPT)?;
            if [
                "line_ref",
                "tax_id",
                "repartition_id",
                "account_id",
                "currency_id",
            ]
            .iter()
            .any(|&k| record[k] != item[k])
                || record.get("analytic") != line.get("analytic_account_id")
                || record.get("distribution") != line.get("analytic_distribution")
            {
                return Err(RECEIPT);
            }
            compare_amounts(record, item)?;
        }
    }
    Ok(Snapshot {
        ledger: digest(json!([doc["move_type"], ledger]))?,
        receipt: existing.then(|| digest(receipt.clone())).transpose()?,
    })
}

/// Prepare the adoption action or verify its independently captured outcome.
/// Only the matching original evidence can resolve an attempted checkpoint.
pub fn plan(data: &Value) -> Result<Plan, &'static str> {
    if data["kind"] != "issued_tax"
        || data["target_generation"]
            .as_str()
            .is_none_or(|g| g.trim().is_empty())
    {
        return Err(INPUT);
    }
    let company = super::positive(&data["company"]).map_err(|_| INPUT)?;
    let body = request(data)?;
    let before = readback(data, &body, &data["before"])?;
    let plan_sha256 = digest(json!([
        "issued-tax-v1",
        data["target_generation"],
        company,
        data["company_currency_id"],
        ACTION,
        body,
        data["before"]["bindings"],
        before.ledger
    ]))?;
    let mut receipt_sha256 = before.receipt;
    let decision = if receipt_sha256.is_some() {
        Decision::Existing
    } else if data.get("after").is_some() {
        Decision::Verified
    } else {
        Decision::Planned
    };
    if let Some(snapshot) = data.get("after") {
        let after = readback(data, &body, snapshot)?;
        if after.ledger != before.ledger
            || data["before"]["document"]["state"] != snapshot["document"]["state"]
            || after.receipt.is_none()
            || receipt_sha256.is_some() && after.receipt != receipt_sha256
        {
            return Err(RECEIPT);
        }
        receipt_sha256 = after.receipt;
    }
    checkpoint(data, &plan_sha256, receipt_sha256.as_deref())?;
    Ok(Plan {
        company,
        action: ACTION,
        body,
        decision,
        plan_sha256,
        receipt_sha256,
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
        "{status} · Documents 1 · Tax items {} · Receipts {}",
        p.body["items"].as_array().ok_or(INPUT)?.len(),
        usize::from(p.receipt_sha256.is_some())
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> Value {
        crate::report::parse(include_bytes!("../../../examples/delivery/issued-tax.json")).unwrap()
    }

    #[test]
    fn signed_taxes_keep_original_accounts_and_references_without_sending_line_ids() {
        let mut data = sample();
        data["after"]["document"]["issued_tax_items"]["items"]
            .as_array_mut()
            .unwrap()
            .reverse();
        assert_eq!(
            crate::report::check(&data).unwrap(),
            "Read-back verified · Documents 1 · Tax items 2 · Receipts 1"
        );
        data.as_object_mut().unwrap().remove("after");
        let p = plan(&data).unwrap();
        assert_eq!(p.decision, Decision::Planned);
        assert_eq!(p.action, "action_adopt_issued_tax_items");
        assert_eq!(p.body["items"][0]["account_id"], 13);
        assert_eq!(
            p.body["items"][1],
            json!({"line_ref":"demo.retention","tax_id":9,"repartition_id":12,"account_id":14,"currency_id":2,"balance":"-6","amount_currency":"-4"})
        );
    }

    #[test]
    fn refuses_incomplete_or_stale_ledger_and_changed_receipt() {
        let sample = sample();
        for (key, value) in [
            ("/items", json!([])),
            ("/items", json!(vec![sample["items"][0].clone(); 501])),
            ("/items/0/line_ref", json!("demo.retention")),
            ("/items/0/line_id", json!(32)),
            ("/items/0/amount_currency", json!("-10")),
            ("/items/0/balance", json!("15.0000000000000001")),
            ("/company_currency_id", json!(2)),
            ("/before/document/state", json!("posted")),
            ("/before/document/line_ids", json!([30, 31, 32, 32])),
            ("/before/lines/0/display_type", json!("tax")),
            ("/before/lines/1/move_id", json!(21)),
            ("/before/lines/2/tax_line_id", json!(8)),
            ("/before/lines/1/tax_repartition_line_id", json!(0)),
            ("/before/lines/1/account_id", json!(14)),
            ("/after/bindings/account.move.line/demo.charge", json!(32)),
            ("/after/document/company_id", json!(2)),
            ("/after/document/state", json!("posted")),
            ("/after/lines/1/currency_id", json!(1)),
            ("/after/document/issued_tax_items", Value::Null),
            (
                "/after/document/issued_tax_items/items/1/line_id",
                json!(31),
            ),
            ("/after/document/issued_tax_items/items/1/balance", json!(6)),
            (
                "/after/document/issued_tax_items/items/1/distribution",
                Value::Null,
            ),
        ] {
            let mut v = sample.clone();
            *v.pointer_mut(key).unwrap() = value;
            assert!(plan(&v).is_err(), "{key}");
        }
    }

    #[test]
    fn recovery_requires_matching_destination_generation_and_exact_receipt() {
        let mut v = sample();
        let p = plan(&v).unwrap();
        v["checkpoint"] = json!({"state":"attempted","plan_sha256":p.plan_sha256});
        let mut after = v.as_object_mut().unwrap().remove("after").unwrap();
        assert!(plan(&v).is_err());
        after["document"]["state"] = json!("posted");
        v["before"] = after;
        assert_eq!(plan(&v).unwrap().decision, Decision::Existing);
        v["checkpoint"] = json!({"state":"verified","plan_sha256":p.plan_sha256,"receipt_sha256":p.receipt_sha256});
        assert_eq!(plan(&v).unwrap().decision, Decision::Existing);
        let mut wrong = v.clone();
        wrong["target_generation"] = json!("other");
        assert!(plan(&wrong).is_err());
        v["checkpoint"]["receipt_sha256"] = json!("mismatch");
        assert!(plan(&v).is_err());
    }
}
