//! Shared offline ownership and replay checks for historical bank items and payments.
use super::issued_installments::{Decision, Plan, alias, checkpoint, digest};
use super::{Checked, positive};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

pub(super) const INPUT: &str =
    "Check the company, target generation and original transaction identities.";
pub(super) const OWNER: &str =
    "Check the mapped records, destination aliases and company ownership.";
pub(super) const RECEIPT: &str =
    "Incomplete or changed historical adoption receipt or journal ownership.";

pub(super) fn id(v: &Value) -> Checked<usize> {
    positive(v).map_err(|_| INPUT)
}

// An omitted relationship does not prove that the record is unclaimed.
pub(super) fn unlinked(row: &Value, field: &str) -> bool {
    matches!(row.get(field), Some(Value::Null | Value::Bool(false)))
}

pub(super) fn optional_ref<'a>(row: &'a Value, field: &str) -> Checked<&'a str> {
    match row.get(field) {
        None => Ok(""),
        Some(v) => v.as_str().ok_or(INPUT),
    }
}

pub(super) fn receipt(row: &Value) -> Checked<Option<&Value>> {
    let value = row.get("history_adoption").ok_or(RECEIPT)?;
    if value.is_null() || value == false || value.as_object().is_some_and(|v| v.is_empty()) {
        return Ok(None);
    }
    if id(&value["user_id"]).is_err()
        || value["adopted_at"]
            .as_str()
            .is_none_or(|s| s.trim().is_empty())
    {
        return Err(RECEIPT);
    }
    Ok(Some(value))
}

pub(super) struct Batch<'a> {
    data: &'a Value,
    pub originals: &'a [Value],
    company: usize,
    bindings: Value,
    claimed: HashSet<(&'static str, usize)>,
}
impl<'a> Batch<'a> {
    pub fn new(data: &'a Value, kind: &str) -> Checked<Self> {
        if data["kind"] != kind
            || data["target_generation"]
                .as_str()
                .is_none_or(|s| s.trim().is_empty())
        {
            return Err(INPUT);
        }
        Ok(Self {
            data,
            originals: data["originals"]
                .as_array()
                .filter(|v| (1..=200).contains(&v.len()))
                .ok_or(INPUT)?,
            company: id(&data["company"])?,
            bindings: json!({}),
            claimed: HashSet::new(),
        })
    }

    pub fn claim(&mut self, model: &'static str, name: &Value, target: &Value) -> Checked<()> {
        let name = alias(name.as_str().ok_or(INPUT)?)?;
        if !self.claimed.insert((model, id(target)?)) || self.bindings[model].get(name).is_some() {
            return Err(INPUT);
        }
        self.bindings[model][name] = target.clone();
        Ok(())
    }

    pub fn index(&self, rows: &'a Value) -> Checked<HashMap<usize, &'a Value>> {
        let rows = rows
            .as_array()
            .filter(|a| a.len() == self.originals.len())
            .ok_or(OWNER)?;
        let mut result = HashMap::with_capacity(rows.len());
        for row in rows {
            if row["company_id"] != self.company || result.insert(id(&row["id"])?, row).is_some() {
                return Err(OWNER);
            }
        }
        Ok(result)
    }

    pub fn finish(
        self,
        action: &'static str,
        body: Value,
        read: impl Fn(&Self, &'a Value) -> Checked<Vec<Option<&'a Value>>>,
    ) -> Checked<Plan> {
        let readback = |v: &'a Value| {
            if v["bindings"] != self.bindings {
                return Err(OWNER);
            }
            read(&self, v)
        };
        let prior = readback(&self.data["before"])?;
        let existing = prior.iter().all(Option::is_some);
        let (decision, receipts) = if let Some(after) = self.data.get("after") {
            let latest = readback(after)?;
            if prior
                .iter()
                .zip(&latest)
                .any(|(old, new)| new.is_none() || old.is_some() && old != new)
            {
                return Err(RECEIPT);
            }
            (
                if existing {
                    Decision::Existing
                } else {
                    Decision::Verified
                },
                Some(latest),
            )
        } else if existing {
            (Decision::Existing, Some(prior))
        } else {
            (Decision::Planned, None)
        };
        let plan_sha256 = digest(json!([
            "history-adoption-v1",
            self.data["target_generation"],
            self.company,
            action,
            self.originals,
            body,
            self.bindings
        ]))?;
        let receipt_sha256 = receipts.map(|rows| digest(json!(rows))).transpose()?;
        checkpoint(self.data, &plan_sha256, receipt_sha256.as_deref())?;
        Ok(Plan {
            company: self.company,
            action,
            body,
            decision,
            plan_sha256,
            receipt_sha256,
        })
    }
}

pub(super) fn summary(plan: Plan, label: &str) -> Result<String, String> {
    let status = match plan.decision {
        Decision::Planned => "Plan only",
        Decision::Verified => "Read-back verified",
        Decision::Existing => "Existing receipts verified",
    };
    Ok(format!(
        "{status} · {label} {}",
        plan.body["ids"].as_array().ok_or(INPUT)?.len()
    ))
}
