//! Verify a frozen analytic projection without reading paths or exposing row data.
use super::units;
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet};

pub(super) type Accounts = HashMap<i64, (i64, i64)>;
type Shares = HashMap<String, i128>;
const FULL: i128 = 100_000_000;

fn id(value: &Value) -> Option<i64> {
    value.as_i64().filter(|n| *n > 0)
}

fn scoped(row: &Value, source: i64, target: i64) -> bool {
    id(&row["source_company"]) == Some(source) && id(&row["target_company"]) == Some(target)
}

pub(super) fn crosswalk(map: &Value, source: i64, target: i64) -> Option<Accounts> {
    if !scoped(map, source, target) {
        return None;
    }
    let rows = map["accounts"].as_array()?;
    let mut accounts = Accounts::with_capacity(rows.len());
    let mut targets = HashSet::with_capacity(rows.len());
    for row in rows {
        let from = id(&row["source_account"])?;
        let to = id(&row["target_account"])?;
        let root = id(&row["source_root_plan"])?;
        if !targets.insert(to) || accounts.insert(from, (to, root)).is_some() {
            return None;
        }
    }
    Some(accounts)
}

fn key(accounts: &BTreeSet<i64>) -> String {
    accounts
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

fn project(raw: &Value, accounts: &Accounts) -> Option<Shares> {
    if matches!(raw, Value::Null | Value::Bool(false)) {
        return Some(Shares::new());
    }
    let entries = raw.as_object()?;
    if entries.len() > 1000 {
        return None;
    }
    let mut result = Shares::with_capacity(entries.len());
    let mut full_roots = HashSet::new();
    let mut full_targets = BTreeSet::new();
    let mut total = 0;
    for (combination, value) in entries {
        let share = units(value, 6).ok().filter(|n| (1..=FULL).contains(n))?;
        let mut roots = HashSet::new();
        let mut targets = BTreeSet::new();
        for part in combination.split(',') {
            if roots.len() == 64
                || part.len() > 19
                || part.starts_with('0')
                || !part.bytes().all(|c| c.is_ascii_digit())
            {
                return None;
            }
            let &(target, root) = accounts.get(&part.parse::<i64>().ok()?)?;
            if !roots.insert(root) || !targets.insert(target) {
                return None;
            }
        }
        if result.insert(key(&targets), share).is_some() {
            return None;
        }
        total += share;
        if roots.len() == 1 && share == FULL {
            full_roots.extend(roots);
            full_targets.extend(targets);
        }
    }
    if entries.is_empty() || total == FULL {
        return Some(result);
    }
    // Only independent dimensions assigned in full have a unique joint allocation.
    if entries.len() <= 64
        && entries.len() == full_roots.len()
        && entries.len() == full_targets.len()
    {
        return Some(HashMap::from([(key(&full_targets), FULL)]));
    }
    None
}

fn matches_projection(expected: &Shares, actual: &Value) -> bool {
    actual.as_object().is_some_and(|entries| {
        entries.len() == expected.len()
            && expected
                .iter()
                .all(|(k, share)| entries.get(k).is_some_and(|v| units(v, 6) == Ok(*share)))
    })
}

/// Check the frozen source and projected arrays by identity, independent of order.
/// Keep only an index of borrowed rows and one projected distribution at a time.
pub(super) fn check(data: &Value) -> Result<String, String> {
    let source = id(&data["source_company"]).ok_or("Invalid analytic company scope.")?;
    let target = id(&data["target_company"]).ok_or("Invalid analytic company scope.")?;
    let accounts = crosswalk(&data["crosswalk"], source, target)
        .ok_or("Invalid analytic crosswalk or company scope.")?;
    let rows = data["source"]
        .as_array()
        .filter(|rows| !rows.is_empty())
        .ok_or("Expected nonempty analytic source rows.")?;
    let projected = data["projected"]
        .as_array()
        .ok_or("Expected analytic projections.")?;
    let mut index = HashMap::with_capacity(projected.len());
    let mut invalid = 0;
    for row in projected {
        if let Some(sid) = id(&row["source_id"])
            && scoped(row, source, target)
            && index.insert(sid, &row["distribution"]).is_none()
        {
            continue;
        }
        invalid += 1;
    }

    let mut seen = HashSet::with_capacity(rows.len());
    let mut missing = 0;
    let mut changed = 0;
    for row in rows {
        let Some(sid) = id(&row["source_id"])
            .filter(|n| id(&row["source_company"]) == Some(source) && seen.insert(*n))
        else {
            invalid += 1;
            continue;
        };
        let actual = index.remove(&sid);
        let Some(expected) = row
            .get("distribution")
            .and_then(|raw| project(raw, &accounts))
        else {
            invalid += 1;
            continue;
        };
        match actual {
            None => missing += 1,
            Some(raw) if !matches_projection(&expected, raw) => changed += 1,
            Some(_) => {}
        }
    }
    let extra = index.len();
    if invalid + missing + extra + changed != 0 {
        return Err(format!(
            "Analytic rows · Invalid {invalid} · Missing {missing} · Extra {extra} · Changed {changed}"
        ));
    }
    Ok(format!(
        "Analytic rows checked {} · Accounts mapped {}",
        rows.len(),
        accounts.len()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn packet() -> Value {
        json!({
            "source_company":7,
            "target_company":91,
            "crosswalk":{
                "source_company":7, "target_company":91,
                "accounts":[
                    {"source_account":1, "target_account":110, "source_root_plan":7},
                    {"source_account":2, "target_account":9, "source_root_plan":8},
                    {"source_account":3, "target_account":105, "source_root_plan":7}
                ]
            },
            "source":[
                {"source_company":7,"source_id":1,"distribution":{"1":100,"2":100}},
                {"source_company":7,"source_id":2,"distribution":{"2,1":"60.999999","3":"39.000001"}},
                {"source_company":7,"source_id":3,"distribution":false}
            ],
            "projected":[
                {"source_company":7,"source_id":3,"target_company":91,"distribution":{}},
                {"source_company":7,"source_id":1,"target_company":91,"distribution":{"9,110":"100.0000000"}},
                {"source_company":7,"source_id":2,"target_company":91,"distribution":{"105":"39000001e-6","9,110":"60.999999"}}
            ]
        })
    }

    #[test]
    fn checks_independent_dimensions_joint_shares_and_empty_rows_by_id() {
        let mut data = packet();
        for empty in [Value::Null, json!({}), json!(false)] {
            data["source"][2]["distribution"] = empty;
            assert!(check(&data).unwrap().contains("rows checked 3"));
        }
        data["source"][2]
            .as_object_mut()
            .unwrap()
            .remove("distribution");
        assert!(check(&data).is_err());
    }

    #[test]
    fn rejects_ambiguous_unknown_or_inexact_distributions() {
        let accounts = crosswalk(&packet()["crosswalk"], 7, 91).unwrap();
        for invalid in [
            json!({"1":100,"3":100}),
            json!({"1":40,"3":60,"2":100}),
            json!({"1":101}),
            json!({"1":99}),
            json!({"1,2":50,"2,1":50}),
            json!({"3,1":100}),
            json!({"1,1":100}),
            json!({"001":100}),
            json!({"+1":100}),
            json!({"1":"NaN"}),
            json!({"1":true}),
            json!({"1":"1e-99999999"}),
            json!({"1":"50.0000001","2":"49.9999999"}),
            json!({"4":100}),
            json!({"1":100,"2":0}),
            json!({"1":100,"3":-1,"2":1}),
        ] {
            assert!(project(&invalid, &accounts).is_none());
        }
    }

    #[test]
    fn rejects_wrong_company_reused_identity_and_invalid_ids() {
        for (path, value) in [
            ("/source_company", json!(0)),
            ("/crosswalk/source_company", json!(8)),
            ("/crosswalk/target_company", json!(8)),
            ("/crosswalk/accounts/0/source_account", json!(2)),
            ("/crosswalk/accounts/1/target_account", json!(110)),
            ("/crosswalk/accounts/2/source_root_plan", json!(u64::MAX)),
            ("/source/0/source_company", json!(9)),
            ("/source/0/source_id", json!(true)),
            ("/source/0/source_id", json!(2)),
            ("/projected/0/source_id", json!(2)),
            ("/projected/0/target_company", json!(1)),
            ("/projected/0/source_company", json!(1)),
            ("/projected/1/distribution", json!({"110,9":"100"})),
            ("/projected/1/distribution", json!({"9,110":"100.0000001"})),
        ] {
            let mut data = packet();
            *data.pointer_mut(path).unwrap() = value;
            assert!(check(&data).is_err(), "{path}");
        }
    }

    #[test]
    fn reports_only_counts_for_changed_and_unpaired_lines() {
        let mut data = packet();
        data["projected"][0]["source_id"] = json!(88);
        data["projected"][1]["distribution"] = json!({"sensitive":100});
        data["projected"][2]["distribution"]["105"] = json!("39.000002");
        assert_eq!(
            check(&data).unwrap_err(),
            "Analytic rows · Invalid 0 · Missing 1 · Extra 1 · Changed 2"
        );
    }

    #[test]
    fn limits_dimension_and_combination_counts() {
        let accounts = (1..=1001).map(|n| (n, (n, n))).collect::<Accounts>();
        let mut entries = serde_json::Map::new();
        let mut dimensions = BTreeSet::new();
        for n in 1..=1001 {
            if n <= 65 {
                dimensions.insert(n);
                let raw = json!({(key(&dimensions)):100});
                assert_eq!(project(&raw, &accounts).is_some(), n <= 64);
            }
            entries.insert(n.to_string(), json!("0.1"));
        }
        let mut raw = Value::Object(entries);
        raw["1001"] = json!("0.05");
        raw["1"] = json!("0.05");
        assert!(project(&raw, &accounts).is_none());
        raw.as_object_mut().unwrap().remove("1001");
        raw["1"] = json!("0.1");
        assert!(project(&raw, &accounts).is_some());
    }
}
