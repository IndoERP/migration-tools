//! Plan adoption of original bank lines and verify native receipts without a transport.
use super::Checked;
use super::adoption::{Batch, INPUT, OWNER, RECEIPT, id, optional_ref, receipt, summary, unlinked};
use super::issued_installments::{Plan, amount, day, same};
use serde_json::{Value, json};

const BANK: &str =
    "Check the original bank date, signed amount, currency, partner and suspense state.";

fn read<'a>(batch: &Batch<'a>, snapshot: &'a Value) -> Checked<Vec<Option<&'a Value>>> {
    let lines = batch.index(&snapshot["lines"])?;
    let mut receipts = Vec::with_capacity(lines.len());
    for row in batch.originals {
        let line = lines.get(&id(&row["line_id"])?).ok_or(OWNER)?;
        let partner = line.get("partner_id").ok_or(BANK)?;
        let partner = if partner == false {
            &Value::Null
        } else {
            partner
        };
        if line["currency_id"] != row["currency_id"]
            || partner != &row["bank_partner_id"]
            || line["date"] != row["date"]
        {
            return Err(BANK);
        }
        same(&line["amount"], &amount(&row["signed_amount"], true)?)?;
        let saved = receipt(line)?;
        if let Some(r) = saved {
            let suspense = if row["reconciled"] == true {
                &Value::Null
            } else {
                &row["suspense_ref"]
            };
            if line["move_id"] != row["move_id"]
                || line["is_reconciled"] != row["reconciled"]
                || r["line_ref"] != row["line_ref"]
                || r["move_ref"] != row["move_ref"]
                || r["liquidity_ref"] != row["liquidity_ref"]
                || r["liquidity_item"] != row["liquidity_id"]
                || &r["suspense_ref"] != suspense
                || r["suspense_item"] != row["suspense_id"]
            {
                return Err(RECEIPT);
            }
        } else if !unlinked(line, "move_id") {
            return Err(OWNER);
        }
        receipts.push(saved);
    }
    Ok(receipts)
}

/// Private plan for one legal company. A plan alone never grants write permission.
pub fn plan(data: &Value) -> Result<Plan, &'static str> {
    let mut batch = Batch::new(data, "bank_history")?;
    let mut body =
        json!({"ids":[],"line_refs":[],"move_refs":[],"liquidity_refs":[],"suspense_refs":[]});
    for row in batch.originals {
        let cleared = row["reconciled"].as_bool().ok_or(BANK)?;
        if amount(&row["signed_amount"], true)? == "0" {
            return Err(BANK);
        }
        day(&row["date"])?;
        id(&row["currency_id"])?;
        if !row.get("bank_partner_id").ok_or(BANK)?.is_null() {
            id(&row["bank_partner_id"])?;
        }
        batch.claim(
            "account.bank.statement.line",
            &row["line_ref"],
            &row["line_id"],
        )?;
        batch.claim("account.move", &row["move_ref"], &row["move_id"])?;
        batch.claim(
            "account.move.line",
            &row["liquidity_ref"],
            &row["liquidity_id"],
        )?;
        let suspense = optional_ref(row, "suspense_ref")?;
        if cleared {
            if !suspense.is_empty() || !row["suspense_id"].is_null() {
                return Err(BANK);
            }
        } else {
            batch.claim(
                "account.move.line",
                &row["suspense_ref"],
                &row["suspense_id"],
            )?;
        }
        for (key, field) in [
            ("ids", "line_id"),
            ("line_refs", "line_ref"),
            ("move_refs", "move_ref"),
            ("liquidity_refs", "liquidity_ref"),
        ] {
            body[key]
                .as_array_mut()
                .ok_or(INPUT)?
                .push(row[field].clone());
        }
        body["suspense_refs"]
            .as_array_mut()
            .ok_or(INPUT)?
            .push(json!(suspense));
    }
    batch.finish("action_adopt_issued_bank_items", body, read)
}

pub(super) fn check(data: &Value) -> Result<String, String> {
    summary(plan(data)?, "Bank lines")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::{self, issued_installments::Decision};

    fn packet() -> Value {
        report::parse(include_bytes!(
            "../../../examples/delivery/bank-history.json"
        ))
        .unwrap()
    }

    #[test]
    fn staged_open_and_cleared_lines_keep_source_order_and_exact_amounts() {
        let mut data = packet();
        data["before"]["lines"].as_array_mut().unwrap().reverse();
        assert_eq!(
            report::check(&data).unwrap(),
            "Read-back verified · Bank lines 2"
        );
        let p = plan(&data).unwrap();
        assert_eq!(p.decision, Decision::Verified);
        assert_eq!(p.action, "action_adopt_issued_bank_items");
        assert_eq!(
            p.body,
            json!({
                "ids":[2,12],"line_refs":["sample.bank","sample.cleared"],
                "move_refs":["sample.move","sample.posted"],"liquidity_refs":["sample.cash","sample.deposit"],
                "suspense_refs":["sample.suspense",""]
            })
        );
        data.as_object_mut().unwrap().remove("after");
        let draft = plan(&data).unwrap();
        assert_eq!(draft.decision, Decision::Planned);
        assert_eq!(draft.plan_sha256, p.plan_sha256);
        assert!(draft.receipt_sha256.is_none());
    }

    #[test]
    fn staged_bank_link_must_be_explicitly_empty() {
        let mut data = packet();
        data["before"]["lines"][0]["move_id"] = Value::Null;
        assert!(plan(&data).is_ok());
        data["before"]["lines"][0]
            .as_object_mut()
            .unwrap()
            .remove("move_id");
        assert!(plan(&data).is_err());
        data["before"]["lines"][0]["move_id"] = json!(3);
        assert!(plan(&data).is_err());
    }

    #[test]
    fn rejects_bad_originals_bindings_scope_and_partial_or_changed_adoption() {
        for (path, bad) in [
            ("/originals", json!([])),
            ("/company", json!(true)),
            ("/originals/0/date", json!("2026-02-29")),
            ("/originals/0/signed_amount", json!("-0.00")),
            ("/originals/0/reconciled", json!(1)),
            ("/originals/0/suspense_id", Value::Null),
            ("/originals/0/suspense_ref", json!("sample.cash")),
            ("/originals/0/suspense_id", json!(14)),
            ("/originals/0/reconciled", json!(true)),
            ("/originals/1/line_id", json!(2)),
            ("/before/bindings/account.move/sample.move", json!(99)),
            ("/before/lines/0/company_id", json!(9)),
            ("/before/lines/0/partner_id", json!(12)),
            ("/before/lines/0/amount", json!("32.05")),
            ("/before/lines/1/currency_id", json!(6)),
            ("/after/lines/1/amount", json!("9007199254740993.02")),
            ("/after/lines/0/history_adoption/suspense_item", Value::Null),
            ("/after/lines/1/history_adoption/liquidity_item", json!(4)),
            ("/after/lines/1/history_adoption", Value::Null),
            ("/after/lines/1/history_adoption/adopted_at", json!(" ")),
            ("/after/lines/0/is_reconciled", json!(true)),
        ] {
            let mut data = packet();
            *data.pointer_mut(path).unwrap() = bad;
            assert!(plan(&data).is_err(), "{path}");
        }
    }

    #[test]
    fn stale_open_line_rejects_mixed_batch_even_if_final_snapshot_matches() {
        let mut data = packet();
        data["before"]["lines"][0] = data["after"]["lines"][0].clone();
        assert_eq!(plan(&data).unwrap().decision, Decision::Verified);
        data["before"]["lines"][0]["is_reconciled"] = json!(true);
        assert!(plan(&data).is_err());
        data["before"]["lines"][0]["is_reconciled"] = json!(false);
        data["before"]["lines"][0]["history_adoption"]["user_id"] = json!(2);
        assert!(plan(&data).is_err());
    }

    #[test]
    fn checkpoint_needs_complete_receipts_and_the_same_destination() {
        let mut data = packet();
        let p = plan(&data).unwrap();
        data["checkpoint"] = json!({"state":"attempted","plan_sha256":p.plan_sha256});
        assert_eq!(plan(&data).unwrap().decision, Decision::Verified);
        let after = data.as_object_mut().unwrap().remove("after").unwrap();
        assert!(plan(&data).is_err());
        data["before"] = after;
        data["checkpoint"] = json!({"state":"verified","plan_sha256":p.plan_sha256,"receipt_sha256":p.receipt_sha256});
        assert_eq!(plan(&data).unwrap().decision, Decision::Existing);
        data["target_generation"] = json!("changed");
        assert!(plan(&data).is_err());
        data["target_generation"] = json!("example-1");
        data["before"]["lines"][0]["history_adoption"]["user_id"] = json!(9);
        assert!(plan(&data).is_err());
    }
}
