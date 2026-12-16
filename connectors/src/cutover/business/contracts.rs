//! Compare staged Indonesian contract settings to reviewed source decisions.
use super::{Check, Evidence, HashSet, NaiveDate, Object, Value, add, id};

const PROFILE: &str = "Supply staged payroll contracts and reviewed settings by source company.";
const SCOPE: &str = "Check unique contract keys, company ownership and contract overrides.";
const POLICY: &str =
    "Review all Indonesian contract decisions, source fields and distinct allowance components.";
const MISMATCH: &str = "Indonesian contract values differ from the reviewed settings.";

const FIELDS: [&str; 16] = [
    "id_tax_recipient",
    "id_ptkp",
    "id_jkk_risk",
    "id_jkn",
    "id_jht",
    "id_jp",
    "id_jkm",
    "id_jkp",
    "id_minimum_wage",
    "id_fixed_allowance",
    "id_service_start",
    "id_pkwt_start",
    "id_employment_end",
    "id_payroll_tin",
    "id_payroll_kpj",
    "id_payroll_jkn_number",
];

pub(super) fn policies<'a>(
    config: &'a Value,
    entities: &Object,
    staged: bool,
) -> Check<Option<&'a Object>> {
    let Some(settings) = config["payroll16"].get("indonesia_contracts") else {
        return Ok(None);
    };
    let entity = entities.get("payroll_contracts").ok_or(PROFILE)?;
    if !staged
        || entity["model"] != "hr.employee.version"
        || entity["source"] != "payroll16.live_contracts"
        || entity.get("disposition").is_some_and(|v| v != "load")
    {
        return Err(PROFILE);
    }
    Ok(Some(settings.as_object().ok_or(PROFILE)?))
}

fn decisions<'a>(value: Option<&'a Value>, empty: &'a Object) -> Check<&'a Object> {
    let Some(v) = value else { return Ok(empty) };
    let fields = v.as_object().ok_or(POLICY)?;
    if fields.keys().any(|k| !FIELDS.contains(&k.as_str())) {
        return Err(POLICY);
    }
    Ok(fields)
}

fn money(data: &Evidence<'_>, source: &Value, value: &Value) -> Check<i128> {
    let nonnegative = |v| {
        let amount = data.amount(v)?;
        if amount < 0 {
            return Err(POLICY);
        }
        Ok(amount)
    };
    if !value.is_object() {
        return nonnegative(value);
    }
    let fields = value["sum"]
        .as_array()
        .filter(|v| !v.is_empty())
        .ok_or(POLICY)?;
    let mut used = HashSet::new();
    let mut total = 0;
    for name in fields {
        let key = name.as_str().ok_or(POLICY)?;
        if !used.insert(key) {
            return Err(POLICY);
        }
        add(&mut total, nonnegative(source.get(key).ok_or(POLICY)?)?)?;
    }
    Ok(total)
}

fn matches(
    data: &Evidence<'_>,
    field: &str,
    decision: &Value,
    source: &Value,
    actual: &Value,
) -> Check<bool> {
    let mut value = decision;
    if let Some(rule) = decision.as_object() {
        if rule.len() != 1 {
            return Err(POLICY);
        }
        if let Some(name) = rule.get("source") {
            value = source
                .get(name.as_str().ok_or(POLICY)?)
                .filter(|v| !v.is_object())
                .ok_or(POLICY)?;
        } else if !rule.contains_key("sum") {
            return Err(POLICY);
        }
    }
    let valid = match field {
        "id_minimum_wage" | "id_fixed_allowance" => {
            money(data, source, value)? == data.amount(actual)?
        }
        "id_jkn" | "id_jht" | "id_jp" | "id_jkm" | "id_jkp" => {
            let flag = value.as_bool().ok_or(POLICY)?;
            actual == flag || actual == if flag { "true" } else { "false" }
        }
        "id_tax_recipient" => {
            matches!(
                value.as_str(),
                Some("employee" | "monthly_temp" | "daily" | "professional")
            ) && actual == value
        }
        "id_jkk_risk" => {
            matches!(
                value.as_str(),
                Some("none" | "very_low" | "low" | "medium" | "high" | "very_high")
            ) && actual == value
        }
        "id_ptkp" => {
            matches!(
                value.as_str(),
                Some("TK/0" | "TK/1" | "TK/2" | "TK/3" | "K/0" | "K/1" | "K/2" | "K/3")
            ) && actual == value
        }
        _ => {
            let text = match value {
                Value::Null | Value::Bool(false) => "",
                Value::String(s) => s.as_str(),
                _ => return Err(POLICY),
            };
            if !text.is_empty()
                && matches!(
                    field,
                    "id_service_start" | "id_pkwt_start" | "id_employment_end"
                )
            {
                let date = NaiveDate::parse_from_str(text, "%Y-%m-%d").map_err(|_| POLICY)?;
                text.len() == 10
                    && !text.starts_with("0000")
                    && date.to_string() == text
                    && actual == text
            } else {
                actual == text
            }
        }
    };
    Ok(valid)
}

pub(super) fn check(data: &Evidence<'_>, policies: &Object, company: &Value) -> Check {
    let company = id(company)?;
    let settings = policies
        .get(&company.to_string())
        .and_then(Value::as_object)
        .ok_or(PROFILE)?;
    if settings.keys().any(|k| k != "defaults" && k != "contracts") {
        return Err(POLICY);
    }
    let empty = Object::new();
    let defaults = decisions(settings.get("defaults"), &empty)?;
    let overrides = match settings.get("contracts") {
        Some(value) => value.as_object().ok_or(POLICY)?,
        None => &empty,
    };
    let mut seen = HashSet::new();
    for row in data.rows("payroll_contracts")? {
        let source = &row["source_contract"];
        let owner = &source["company_id"];
        let owner = match owner.as_array() {
            Some(pair) if pair.len() == 2 => &pair[0],
            _ => owner,
        };
        let contract = id(&source["id"])?;
        let key = contract.to_string();
        if id(owner)? != company
            || id(&row["company_id/.id"])? != data.company
            || id(&row["id"])? != contract
        {
            return Err(SCOPE);
        }
        let custom = decisions(overrides.get(&key), &empty)?;
        if !seen.insert(key) {
            return Err(SCOPE);
        }
        for field in FIELDS {
            let decision = custom
                .get(field)
                .or_else(|| defaults.get(field))
                .ok_or(POLICY)?;
            if !matches(
                data,
                field,
                decision,
                source,
                row.get(field).ok_or(MISMATCH)?,
            )? {
                return Err(MISMATCH);
            }
        }
    }
    if overrides.keys().any(|k| !seen.contains(k)) {
        return Err(SCOPE);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::super::validate;
    use serde_json::{Value, json};

    fn profile() -> Value {
        let mut row = json!({
            "id_tax_recipient":"employee","id_ptkp":"TK/0","id_jkk_risk":"low",
            "id_jkn":true,"id_jht":false,"id_jp":false,"id_jkm":true,"id_jkp":false,
            "id_minimum_wage":"300","id_fixed_allowance":"50.00",
            "id_service_start":"2024-02-29","id_pkwt_start":"","id_employment_end":"",
            "id_payroll_tin":"000001","id_payroll_kpj":"","id_payroll_jkn_number":""
        });
        let mut defaults = row.clone();
        defaults["id_ptkp"] = json!("K/1");
        defaults["id_fixed_allowance"] = json!({"sum":["a","b"]});
        defaults["id_service_start"] = json!({"source":"date_start"});
        defaults["id_jkn"] = json!({"source":"insured"});
        defaults["id_employment_end"] = Value::Null;
        defaults["id_payroll_kpj"] = json!(false);
        row["id"] = json!("3");
        row["company_id/.id"] = json!(9);
        row["id_jht"] = json!("false");
        row["source_contract"] = json!({"id":3,"company_id":[7,"Example"],"a":"25.5","b":24.5,
            "date_start":"2024-02-29","insured":true});
        json!({
            "companies":[{"source":7,"target":9,"mode":"native","cutoff":"2026-01-31"}],
            "entities":{"payroll_contracts":{"model":"hr.employee.version","source":"payroll16.live_contracts"}},
            "payroll16":{"indonesia_contracts":{"7":{"defaults":defaults,"contracts":{"3":{"id_ptkp":"TK/0"}}}}},
            "cutover":{"staged":{"9":{"scale":2,"rows":{"payroll_contracts":[row]}}}}
        })
    }

    #[test]
    fn resolves_reviewed_contract_values_and_preserves_identifier_zeros() {
        let mut cfg = profile();
        validate(&cfg).unwrap();
        let rows = &mut cfg["cutover"]["staged"]["9"]["rows"]["payroll_contracts"];
        let mut other = rows[0].clone();
        other["source_contract"]["id"] = json!(4);
        other["id"] = json!(4);
        other["id_ptkp"] = json!("K/1");
        rows.as_array_mut().unwrap().push(other);
        validate(&cfg).unwrap();
        cfg["cutover"]["staged"]["9"]["rows"]["payroll_contracts"][1]["id_payroll_tin"] =
            json!("1");
        assert!(validate(&cfg).is_err());
    }

    #[test]
    fn rejects_incomplete_decisions_invalid_sources_and_inexact_or_repeated_sums() {
        let mut missing = profile();
        missing["payroll16"]["indonesia_contracts"]["7"]["defaults"]
            .as_object_mut()
            .unwrap()
            .remove("id_jp");
        assert!(validate(&missing).is_err());
        for (field, value) in [
            ("id_jp", json!("false")),
            ("id_jp", json!({"source":"missing"})),
            ("id_jp", json!({"source":"insured","unused":true})),
            ("id_jp", json!({"sum":["a"]})),
            ("id_minimum_wage", json!("-300")),
            ("id_fixed_allowance", json!({"sum":[]})),
            ("id_fixed_allowance", json!({"sum":["a","a"]})),
            ("id_fixed_allowance", json!({"sum":["a","missing"]})),
            ("id_payroll_kpj", json!(123)),
            ("unknown", json!(true)),
        ] {
            let mut cfg = profile();
            cfg["payroll16"]["indonesia_contracts"]["7"]["defaults"][field] = value;
            assert!(validate(&cfg).is_err());
        }
        for (field, value) in [
            ("a", json!("-0.5")),
            ("b", json!("0.005")),
            ("insured", json!(1)),
            ("company_id", json!(8)),
            ("date_start", json!("2023-02-29")),
            ("a", json!("NaN")),
            ("a", json!("1e999")),
        ] {
            let mut cfg = profile();
            cfg["cutover"]["staged"]["9"]["rows"]["payroll_contracts"][0]["source_contract"]
                [field] = value;
            assert!(validate(&cfg).is_err());
        }
    }

    #[test]
    fn refuses_unreviewed_companies_or_contracts_and_wrong_selections_without_disclosure() {
        for (path, value) in [
            ("/companies/0/source", json!(8)),
            (
                "/payroll16/indonesia_contracts/7/contracts",
                json!({"4":{}}),
            ),
            ("/entities/payroll_contracts/model", json!("wrong")),
            ("/cutover/staged/9/rows/payroll_contracts/0/id", json!(7)),
            (
                "/cutover/staged/9/rows/payroll_contracts/0/company_id~1.id",
                json!(""),
            ),
        ] {
            let mut cfg = profile();
            *cfg.pointer_mut(path).unwrap() = value;
            assert!(validate(&cfg).is_err());
        }
        for name in ["id_jkk_risk", "id_tax_recipient", "id_ptkp"] {
            let mut cfg = profile();
            cfg["payroll16"]["indonesia_contracts"]["7"]["contracts"]["3"][name] = json!("PRIVATE");
            cfg["cutover"]["staged"]["9"]["rows"]["payroll_contracts"][0][name] = json!("PRIVATE");
            assert!(!validate(&cfg).unwrap_err().contains("PRIVATE"));
        }
        let mut cfg = profile();
        let rows = cfg["cutover"]["staged"]["9"]["rows"]["payroll_contracts"]
            .as_array_mut()
            .unwrap();
        rows.push(rows[0].clone());
        assert!(validate(&cfg).is_err());
    }
}
