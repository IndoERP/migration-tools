//! Recompute a legacy chart comparison from its two immutable receipts.
//! Never return account codes, company identifiers or amounts.
use super::{Checked, units};
use chrono::NaiveDate;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::HashMap, path::Path};

const PIN: &str = "Invalid balance receipt or source fingerprint.";
const SCOPE: &str = "Missing or inconsistent company, currency, date or precision.";
const CHART: &str = "Missing or invalid chart, account type or balance.";
const TOTAL: &str = "The trial balance does not close at the supplied precision.";
const DIFF: &str = "The stored discrepancies disagree with the source and destination charts.";

fn named(bytes: &[u8], prefix: &str) -> String {
    format!("{prefix}-{:x}.json", Sha256::digest(bytes))
}

fn field(v: &Value) -> Checked<&str> {
    v.as_str().filter(|s| !s.trim().is_empty()).ok_or(SCOPE)
}

type Chart<'a> = HashMap<&'a str, (&'a str, i128)>;

fn chart(v: &Value, scale: i32) -> Checked<Chart<'_>> {
    let raw = v["accounts"]
        .as_object()
        .filter(|o| !o.is_empty())
        .ok_or(CHART)?;
    let mut values = HashMap::with_capacity(raw.len());
    let mut total = 0i128;
    let mut nonzero = 0;
    for (code, row) in raw {
        if code.trim().is_empty() || row.as_array().is_none_or(|a| a.len() != 2) {
            return Err(CHART);
        }
        let net = units(&row[1], scale).map_err(|_| CHART)?;
        total = total.checked_add(net).ok_or(TOTAL)?;
        nonzero += u64::from(net != 0);
        values.insert(code.as_str(), (field(&row[0])?, net));
    }
    if total != 0 {
        return Err(TOTAL);
    }
    if !(nonzero..=raw.len() as u64).contains(&v["accounts_with_postings"].as_u64().ok_or(CHART)?) {
        return Err(CHART);
    }
    Ok(values)
}

fn compare(frozen: &Value, receipt: &Value) -> Checked<(usize, usize)> {
    let a = &frozen["snapshot"];
    let b = &receipt["target"];
    let date = field(&frozen["cutoff"])?;
    NaiveDate::parse_from_str(date, "%Y-%m-%d").map_err(|_| SCOPE)?;
    field(&receipt["database"])?;
    if date.len() != 10
        || [&frozen["source_company"], &receipt["target_company"]]
            .into_iter()
            .any(|v| v.as_u64().unwrap_or(0) == 0)
        || b.get("database_oid")
            .is_some_and(|v| v.as_u64().unwrap_or(0) == 0)
        || field(&a["company"])? != field(&b["company"])?
        || field(&a["currency"])? != field(&b["currency"])?
    {
        return Err(SCOPE);
    }
    let precision = units(&a["precision"], 18).map_err(|_| SCOPE)?;
    if precision <= 0 || units(&b["precision"], 18).map_err(|_| SCOPE)? != precision {
        return Err(SCOPE);
    }
    let scale = (0..=18)
        .find(|n| units(&a["precision"], *n).is_ok())
        .ok_or(SCOPE)?;
    let first = chart(a, scale)?;
    let second = chart(b, scale)?;
    let stored = receipt["differences"].as_object().ok_or(DIFF)?;
    let mut differences = 0;
    for &code in first
        .keys()
        .chain(second.keys().filter(|k| !first.contains_key(*k)))
    {
        if first.get(code) != second.get(code) {
            differences += 1;
            let line = stored.get(code).and_then(Value::as_object).ok_or(DIFF)?;
            if line.get("source") != Some(&a["accounts"][code])
                || line.get("target") != Some(&b["accounts"][code])
            {
                return Err(DIFF);
            }
        }
    }
    if differences != stored.len() {
        return Err(DIFF);
    }
    Ok((second.len(), differences))
}

pub(super) fn check(path: &Path, bytes: &[u8], receipt: &Value) -> Result<String, String> {
    if path.file_name().and_then(|v| v.to_str()) != Some(&named(bytes, "balance-gate")) {
        return Err(PIN.into());
    }
    let name = field(&receipt["source"])?;
    let digest = name
        .strip_prefix("odoo-chart-")
        .and_then(|s| s.strip_suffix(".json"))
        .ok_or(PIN)?;
    if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(PIN.into());
    }
    let raw = super::read_bytes(&path.with_file_name(name))?;
    if name != named(&raw, "odoo-chart") {
        return Err(PIN.into());
    }
    let (accounts, differences) = compare(&super::parse(&raw)?, receipt)?;
    if differences != 0 {
        return Err(format!(
            "Stored comparison confirmed · Accounts {accounts} · Differences {differences}"
        ));
    }
    let scope = if receipt["target"].get("database_oid").is_some() {
        "Database generation recorded"
    } else {
        "Database generation unavailable"
    };
    Ok(format!(
        "Archived chart · Accounts {accounts} · Differences 0 · {scope}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    fn pair() -> (Value, Value) {
        let chart = json!({"company":"Example","currency":"USD","precision":"0.01","accounts_with_postings":2,
          "accounts":{"100":["cash","11.00"],"200":["equity","-11"],"300":["income","0"]}});
        (
            json!({"source_company":7,"cutoff":"2025-12-31","snapshot":chart}),
            json!({"database":"example","target_company":3,"target":chart,"differences":{}}),
        )
    }

    #[test]
    fn archived_comparison_is_recomputed_in_minor_units() {
        let (a, mut b) = pair();
        b["target"]["accounts"]["200"][1] = json!("-11.00");
        assert_eq!(compare(&a, &b), Ok((3, 0)));
        b["target"]["accounts"]["300"][0] = json!("other_income");
        assert_eq!(compare(&a, &b), Err(DIFF));
        b["differences"]["300"] = json!({"source":["income","0"],"target":["other_income","0"]});
        assert_eq!(compare(&a, &b), Ok((3, 1)));
        b["target"]["accounts"]
            .as_object_mut()
            .unwrap()
            .remove("300");
        b["differences"]["300"]["target"] = Value::Null;
        assert_eq!(compare(&a, &b), Ok((2, 1)));
        b["target"]["accounts"]["100"][1] = json!("11.001");
        assert_eq!(compare(&a, &b), Err(CHART));
        b["target"]["accounts"]["100"][1] = json!("11.01");
        assert_eq!(compare(&a, &b), Err(TOTAL));
    }
    #[test]
    fn mismatched_scope_is_rejected() {
        let (a, b) = pair();
        for (k, v) in [
            ("currency", json!("EUR")),
            ("company", json!("Other")),
            ("precision", json!("1")),
            ("database_oid", json!(0)),
            ("accounts_with_postings", json!(1)),
        ] {
            let mut changed = b.clone();
            changed["target"][k] = v;
            assert!(compare(&a, &changed).is_err());
        }
    }
    #[test]
    fn only_hash_bound_adjacent_receipts_are_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let (a, mut b) = pair();
        let raw = serde_json::to_vec(&a).unwrap();
        let name = named(&raw, "odoo-chart");
        let source = dir.path().join(&name);
        fs::write(&source, &raw).unwrap();
        let save = |b: &Value| {
            let bytes = serde_json::to_vec(b).unwrap();
            let path = dir.path().join(named(&bytes, "balance-gate"));
            fs::write(&path, bytes).unwrap();
            path
        };
        b["source"] = json!(name);
        let path = save(&b);
        assert!(
            super::super::check_file(&path)
                .unwrap()
                .contains("Differences 0")
        );
        fs::write(&source, b"{}").unwrap();
        assert!(super::super::check_file(&path).is_err());
        b["source"] = json!(format!("../{name}"));
        assert!(super::super::check_file(&save(&b)).is_err());
        fs::write(&path, b"{}").unwrap();
        assert!(super::super::check_file(&path).is_err());
    }
}
