//! Verify both directions of journal ownership before accepting a payment adoption.
use super::Checked;
use super::adoption::{Batch, INPUT, OWNER, RECEIPT, id, optional_ref, receipt, summary, unlinked};
use super::issued_installments::Plan;
use serde_json::{Value, json};

fn read<'a>(batch: &Batch<'a>, snapshot: &'a Value) -> Checked<Vec<Option<&'a Value>>> {
    let payments = batch.index(&snapshot["payments"])?;
    let moves = batch.index(&snapshot["moves"])?;
    let mut receipts = Vec::with_capacity(payments.len());
    for row in batch.originals {
        let payment = payments.get(&id(&row["payment_id"])?).ok_or(OWNER)?;
        let journal = moves.get(&id(&row["move_id"])?).ok_or(OWNER)?;
        if journal["state"] != "posted" {
            return Err(OWNER);
        }
        let saved = receipt(payment)?;
        if let Some(r) = saved {
            let adjustment = if r["adjustment_ref"].is_null() {
                ""
            } else {
                optional_ref(r, "adjustment_ref")?
            };
            if !matches!(payment["state"].as_str(), Some("paid" | "reconciled"))
                || payment["move_id"] != row["move_id"]
                || payment["name"] != row["issued_number"]
                || journal["origin_payment_id"] != row["payment_id"]
                || r["payment_ref"] != row["payment_ref"]
                || r["move_ref"] != row["move_ref"]
                || r["original_number"] != row["issued_number"]
                || adjustment != optional_ref(row, "adjustment_ref")?
                || r["adjustment_id"] != row["adjustment_id"]
            {
                return Err(RECEIPT);
            }
        } else if payment["state"] != "draft"
            || !unlinked(payment, "move_id")
            || !unlinked(journal, "origin_payment_id")
        {
            return Err(OWNER);
        }
        receipts.push(saved);
    }
    Ok(receipts)
}

/// Resolve posted journals, issued numbers and optional adjustments in source order.
pub fn plan(data: &Value) -> Result<Plan, &'static str> {
    let mut batch = Batch::new(data, "payment_history")?;
    let mut body = json!({"ids":[],"payment_refs":[],"move_refs":[],"original_numbers":[],"adjustment_refs":[]});
    for row in batch.originals {
        if row["issued_number"]
            .as_str()
            .is_none_or(|s| matches!(s.trim(), "" | "/"))
        {
            return Err(INPUT);
        }
        batch.claim("account.payment", &row["payment_ref"], &row["payment_id"])?;
        batch.claim("account.move", &row["move_ref"], &row["move_id"])?;
        let adjustment = optional_ref(row, "adjustment_ref")?;
        if !adjustment.is_empty() || !row["adjustment_id"].is_null() {
            batch.claim(
                "account.move.line",
                &row["adjustment_ref"],
                &row["adjustment_id"],
            )?;
        }
        for (key, field) in [
            ("ids", "payment_id"),
            ("payment_refs", "payment_ref"),
            ("move_refs", "move_ref"),
            ("original_numbers", "issued_number"),
        ] {
            body[key]
                .as_array_mut()
                .ok_or(INPUT)?
                .push(row[field].clone());
        }
        body["adjustment_refs"]
            .as_array_mut()
            .ok_or(INPUT)?
            .push(json!(adjustment));
    }
    batch.finish("action_adopt_posted_moves", body, read)
}

pub(super) fn check(data: &Value) -> Result<String, String> {
    summary(plan(data)?, "Payments")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::{self, issued_installments::Decision};

    fn packet() -> Value {
        report::parse(include_bytes!(
            "../../../examples/delivery/payment-history.json"
        ))
        .unwrap()
    }

    #[test]
    fn matches_adjustments_in_source_order_and_recognizes_existing_receipts() {
        let mut data = packet();
        data["before"]["moves"].as_array_mut().unwrap().reverse();
        assert_eq!(
            report::check(&data).unwrap(),
            "Read-back verified · Payments 2"
        );
        let p = plan(&data).unwrap();
        assert_eq!(p.action, "action_adopt_posted_moves");
        assert_eq!(
            p.body,
            json!({"ids":[7,8],"payment_refs":["sample.payment","sample.second"],
          "move_refs":["sample.posted","sample.foreign"],"original_numbers":["PAY/100","FX/200"],
          "adjustment_refs":["","sample.fee"]})
        );
        let after = data.as_object_mut().unwrap().remove("after").unwrap();
        assert_eq!(plan(&data).unwrap().decision, Decision::Planned);
        data["before"] = after;
        data["checkpoint"] = json!({"state":"verified","plan_sha256":p.plan_sha256,"receipt_sha256":p.receipt_sha256});
        assert_eq!(plan(&data).unwrap().decision, Decision::Existing);
        data["checkpoint"]["receipt_sha256"] = json!("changed");
        assert!(plan(&data).is_err());
    }

    #[test]
    fn both_staged_links_must_be_explicitly_empty() {
        for (table, field) in [("payments", "move_id"), ("moves", "origin_payment_id")] {
            let mut data = packet();
            data["before"][table][0][field] = Value::Null;
            assert!(plan(&data).is_ok());
            data["before"][table][0]
                .as_object_mut()
                .unwrap()
                .remove(field);
            assert!(plan(&data).is_err());
            data["before"][table][0][field] = json!(12);
            assert!(plan(&data).is_err());
        }
    }

    #[test]
    fn rejects_unsupported_target_inconsistent_owners_and_receipt_drift() {
        let mut data = packet();
        data["before"]["payments"][0]
            .as_object_mut()
            .unwrap()
            .remove("history_adoption");
        assert!(plan(&data).is_err());
        for (path, bad) in [
            ("/originals/1/payment_ref", json!("sample.payment")),
            ("/originals/0/issued_number", json!(" / ")),
            ("/originals/1/adjustment_ref", json!("")),
            ("/originals/1/move_id", json!(13)),
            ("/before/payments/0/company_id", json!(3)),
            ("/before/moves/0/state", json!("draft")),
            ("/before/moves/0/origin_payment_id", json!(8)),
            ("/after/moves/1/origin_payment_id", json!(7)),
            ("/after/payments/1/state", json!("draft")),
            ("/after/payments/1/move_id", json!(13)),
            ("/after/payments/1/name", json!("FX/201")),
            ("/after/bindings/account.move.line/sample.fee", json!(28)),
            (
                "/after/payments/1/history_adoption/adjustment_id",
                json!(26),
            ),
            (
                "/after/payments/1/history_adoption/adjustment_ref",
                json!("sample.other"),
            ),
            (
                "/after/payments/0/history_adoption/original_number",
                json!("PAY/101"),
            ),
        ] {
            let mut data = packet();
            *data.pointer_mut(path).unwrap() = bad;
            assert!(plan(&data).is_err(), "{path}");
        }
    }

    #[test]
    fn payments_without_adjustments_need_no_item_aliases() {
        let mut data = packet();
        data["originals"].as_array_mut().unwrap().pop();
        for key in ["before", "after"] {
            let snapshot = &mut data[key];
            snapshot["payments"].as_array_mut().unwrap().pop();
            snapshot["moves"].as_array_mut().unwrap().pop();
            snapshot["bindings"] =
                json!({"account.payment":{"sample.payment":7},"account.move":{"sample.posted":13}});
        }
        assert_eq!(plan(&data).unwrap().decision, Decision::Verified);
    }
}
