//! Plan one domestic ledger's partial matches and verify each native receipt.
use super::issued_installments::{Decision, Plan, alias, amount, checkpoint, day, digest, same};
use super::{Checked, positive};
use serde_json::{Value, json};
use std::collections::HashSet;

const INPUT: &str = "Check open allocation references, dates, source proof and domestic amounts.";
const ENDPOINTS: &str =
    "Verify the complete, distinct journal item bindings in the target company.";
const RECEIPT: &str =
    "A partial reconciliation is missing, duplicated or differs from its evidence.";
pub(crate) const FIELDS: [&str; 7] = [
    "company_id",
    "debit_move_id",
    "credit_move_id",
    "max_date",
    "amount",
    "debit_amount_currency",
    "credit_amount_currency",
];

pub(crate) fn batch(data: &Value) -> Checked<usize> {
    let n = data
        .get("batch_size")
        .map(positive)
        .transpose()?
        .unwrap_or(200);
    (1..=200).contains(&n).then_some(n).ok_or(INPUT)
}

pub(crate) fn verify_rows(
    company: usize,
    rows: &[Value],
    endpoints: &Value,
    ids: &[Value],
    records: &Value,
    seen: &mut HashSet<usize>,
) -> Checked<()> {
    if rows.len() != ids.len() || records.as_object().is_none_or(|m| m.len() != ids.len()) {
        return Err(RECEIPT);
    }
    for (row, id) in rows.iter().zip(ids) {
        let ident = positive(id)?;
        let actual = &records[ident.to_string()];
        if !seen.insert(ident)
            || actual["id"] != *id
            || actual["company_id"] != company
            || actual["debit_move_id"] != endpoints[row["debit_ref"].as_str().ok_or(INPUT)?]
            || actual["credit_move_id"] != endpoints[row["credit_ref"].as_str().ok_or(INPUT)?]
            || actual["max_date"] != row["max_date"]
        {
            return Err(RECEIPT);
        }
        for field in &FIELDS[4..] {
            same(&actual[*field], row[*field].as_str().ok_or(INPUT)?)?;
        }
    }
    Ok(())
}

pub fn plan(data: &Value) -> Checked<Plan> {
    let company = positive(&data["company"])?;
    let size = batch(data)?;
    let originals = data["originals"]
        .as_array()
        .filter(|r| !r.is_empty())
        .ok_or(INPUT)?;
    if data["kind"] != "original_allocations"
        || data["target_generation"]
            .as_str()
            .is_none_or(|g| g.trim().is_empty())
    {
        return Err(INPUT);
    }
    let endpoints = data["endpoints"].as_object().ok_or(ENDPOINTS)?;
    let mut unique = HashSet::with_capacity(endpoints.len());
    if data["endpoints"] != data["bindings"]
        || endpoints
            .values()
            .any(|v| positive(v).is_err() || !unique.insert(v.as_u64()))
    {
        return Err(ENDPOINTS);
    }
    let mut refs = HashSet::with_capacity(originals.len());
    let mut pairs = HashSet::with_capacity(originals.len());
    let mut lines = HashSet::new();
    let mut prepared = Vec::with_capacity(originals.len());
    for row in originals {
        let reference = alias(row["reference"].as_str().ok_or(INPUT)?)?;
        let debit = alias(row["debit_ref"].as_str().ok_or(INPUT)?)?;
        let credit = alias(row["credit_ref"].as_str().ok_or(INPUT)?)?;
        let source = row["source_digest"].as_str().ok_or(INPUT)?;
        let value = amount(&row["amount"], true)?;
        if debit == credit
            || !refs.insert(reference)
            || !pairs.insert((debit, credit))
            || !matches!(
                row.get("full_reference"),
                Some(Value::Null | Value::Bool(false))
            )
            || source.len() != 64
            || !source.bytes().all(|b| b.is_ascii_hexdigit())
            || value == "0"
            || value.starts_with('-')
        {
            return Err(INPUT);
        }
        lines.extend([debit, credit]);
        let mut item = json!({"reference":reference,"debit_ref":debit,"credit_ref":credit,
            "source_digest":source,"full_reference":false,"max_date":day(&row["max_date"])?,
            "amount":value});
        for field in &FIELDS[5..] {
            item[*field] = Value::String(amount(&row[*field], true)?);
            same(&item[*field], &value)?;
        }
        prepared.push(item);
    }
    if lines.len() != endpoints.len() || !lines.into_iter().all(|s| endpoints.contains_key(s)) {
        return Err(ENDPOINTS);
    }
    let action = "action_restore_open_allocations";
    let plan_sha256 = digest(json!([
        "original-allocations-v1",
        data["target_generation"],
        company,
        action,
        size,
        prepared,
        endpoints
    ]))?;
    let receipt_sha256 = if let Some(after) = data.get("after") {
        let ids = after["ids"].as_array().ok_or(RECEIPT)?;
        verify_rows(
            company,
            &prepared,
            &data["endpoints"],
            ids,
            &after["records"],
            &mut HashSet::new(),
        )?;
        Some(digest(after.clone())?)
    } else {
        None
    };
    checkpoint(data, &plan_sha256, receipt_sha256.as_deref())?;
    let decision = if receipt_sha256.is_some() {
        Decision::Verified
    } else {
        Decision::Planned
    };
    Ok(Plan {
        company,
        action,
        body: json!({"allocations":prepared}),
        plan_sha256,
        receipt_sha256,
        decision,
    })
}

pub(super) fn check(data: &Value) -> Result<String, String> {
    let plan = plan(data)?;
    let state = if plan.decision == Decision::Verified {
        "Read-back verified"
    } else {
        "Plan only"
    };
    let rows = plan.body["allocations"].as_array().ok_or(INPUT)?.len();
    Ok(format!(
        "{state} · Allocations {rows} · Batches {}",
        rows.div_ceil(batch(data)?)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn example() -> Value {
        serde_json::from_str(include_str!(
            "../../../examples/delivery/original-allocations.json"
        ))
        .unwrap()
    }
    #[test]
    fn binds_sealed_attempt_to_generation_batch_and_readback() {
        let mut data = example();
        let p = plan(&data).unwrap();
        assert_eq!(p.decision, Decision::Verified);
        data["checkpoint"] = json!({"state":"verified","plan_sha256":p.plan_sha256,"receipt_sha256":p.receipt_sha256});
        assert!(check(&data).is_ok());
        data["batch_size"] = json!(2);
        assert!(plan(&data).is_err());
        data["batch_size"] = json!(100);
        data.as_object_mut().unwrap().remove("after");
        assert!(plan(&data).is_err());
        data.as_object_mut().unwrap().remove("checkpoint");
        assert_eq!(plan(&data).unwrap().decision, Decision::Planned);
    }
    #[test]
    fn rejects_bad_pairs_inexact_currencies_and_changed_targets() {
        for (path, value) in [
            ("/bindings/demo.credit", json!(11)),
            ("/batch_size", json!(201)),
            ("/originals/0/amount", json!(-1)),
            ("/originals/0/full_reference", json!("demo.full")),
            (
                "/originals/0/debit_amount_currency",
                json!("145.00000000000000001"),
            ),
            ("/after/records/23/credit_move_id", json!(11)),
            ("/after/records/23/company_id", json!(9)),
            ("/after/records/23/amount", json!("145.01")),
            ("/after/ids", json!([23, 24])),
        ] {
            let mut data = example();
            *data.pointer_mut(path).unwrap() = value;
            assert!(plan(&data).is_err(), "{path}");
        }
        let mut data = example();
        let mut copy = data["originals"][0].clone();
        copy["reference"] = json!("demo.second");
        data["originals"].as_array_mut().unwrap().push(copy);
        assert!(plan(&data).is_err());
    }
}
