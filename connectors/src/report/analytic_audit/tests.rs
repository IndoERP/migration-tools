use super::*;

fn sample() -> Value {
    crate::report::parse(include_bytes!(
        "../../../../examples/delivery/analytic-audit.json"
    ))
    .unwrap()
}

#[test]
fn one_economic_amount_accounts_for_two_independent_observations() {
    let mut v = sample();
    assert_eq!(
        crate::report::check(&v).unwrap(),
        "Journal items 1 · Analytic observations verified 2"
    );
    v["source"][0]["facts"].as_array_mut().unwrap().reverse();
    let result = audit(&v).unwrap();
    assert_eq!(result["matched"], true);
    assert_eq!(result["counts"]["verified"], 2);
    let row = &result["rows"][0];
    assert_eq!(row["source_signed_journal"], "-101.25");
    assert_eq!(row["native_economic_amount"], "-101.25");
    assert_eq!(row["native_fact_count"], 1);
    assert_eq!(row["pairs"][0]["target_dimension"], 15);
    assert_eq!(row["pairs"][1]["target_dimension"], 16);
    assert_eq!(row["dimensions"][0]["difference"], "0.00");
}

#[test]
fn repeated_claims_are_ambiguous_even_when_the_total_amount_matches() {
    let mut v = sample();
    v["source"][0]["facts"][1]["source_axis"] = json!(31);
    let result = audit(&v).unwrap();
    assert_eq!(result["matched"], false);
    assert_eq!(result["counts"]["ambiguous"], 2);
    let row = &result["rows"][0];
    assert_eq!(row["unpaired_native_dimensions"], json!([15, 16]));
    assert!(row["pairs"][0].get("target_fact").is_none());
    assert_eq!(row["dimensions"][0]["difference"], "-101.25");
    assert_eq!(row["dimensions"][1]["difference"], "101.25");
    assert!(check(&v).is_err());
}

#[test]
fn attribution_requires_all_signature_fields_and_never_prints_names() {
    let mut v = sample();
    v["crosswalk"]["general_accounts"] = json!([[36, 37], [40, 41]]);
    for (field, bad) in [
        ("date", json!("2026-02-01")),
        ("name", json!("sensitive")),
        ("unit_amount", json!("2.01")),
        ("source_account", json!(40)),
        ("source_partner", Value::Null),
    ] {
        let mut changed = v.clone();
        changed["source"][0]["facts"][0][field] = bad;
        let result = audit(&changed).unwrap();
        assert_eq!(result["counts"]["unmatched"], 1);
        assert_eq!(result["counts"]["unmatched_axis_totals"], 0);
        assert_eq!(result["rows"][0]["pairs"][0]["status"], "unmatched");
        assert_eq!(result["rows"][0]["pairs"][1]["status"], "verified");
        assert!(!check(&changed).unwrap_err().contains("sensitive"));
    }
    v["source"][0]["facts"][0]["source_partner"] = Value::Null;
    v["source"][0]["facts"][1]["source_partner"] = Value::Null;
    v["facts"][0]["partner_id"] = json!(false);
    assert!(check(&v).is_ok());
}

#[test]
fn equal_axis_totals_do_not_match_a_different_split() {
    let mut v = sample();
    v["source"][0]["facts"].as_array_mut().unwrap().pop();
    let mut second = v["facts"][0].clone();
    second["id"] = json!(7);
    second["dimension_ids"] = json!([16]);
    second["amount"] = json!("-21.25");
    v["dimensions"][1]["line_id"] = json!(7);
    v["dimensions"][1]["account_id"] = json!(51);
    v["facts"][0]["amount"] = json!("-80");
    v["facts"][0]["dimension_ids"] = json!([15]);
    v["facts"].as_array_mut().unwrap().push(second);
    let result = audit(&v).unwrap();
    assert_eq!(result["counts"]["unmatched_axis_totals"], 0);
    assert_eq!(result["counts"]["unmatched_economic_totals"], 0);
    assert_eq!(result["counts"]["unmatched"], 1);
    assert_eq!(
        result["rows"][0]["unpaired_native_dimensions"],
        json!([15, 16])
    );
    v["facts"].as_array_mut().unwrap().reverse();
    assert!(audit(&v).is_err());
}

#[test]
fn discrepancies_in_axis_and_economic_totals_are_independent() {
    let mut v = sample();
    v["facts"][0]["amount"] = json!("-80.25");
    let result = audit(&v).unwrap();
    assert_eq!(result["counts"]["unmatched_axis_totals"], 2);
    assert_eq!(result["counts"]["unmatched_economic_totals"], 1);
    v["source"][0]["facts"][0]["amount"] = json!("-80.25");
    v["source"][0]["facts"][1]["amount"] = json!("-80.25");
    let result = audit(&v).unwrap();
    assert_eq!(result["counts"]["verified"], 2);
    assert_eq!(result["counts"]["unmatched_axis_totals"], 0);
    assert_eq!(result["matched"], false);
}

#[test]
fn invalid_scope_ownership_and_missing_evidence_are_rejected() {
    let v = sample();
    for (path, value) in [
        ("/source", json!([])),
        ("/crosswalk/target_company", json!(8)),
        ("/crosswalk/general_accounts", json!([[36, 37], [41, 37]])),
        ("/crosswalk/partners", json!([])),
        ("/crosswalk/journal_items", json!([[11, 101], [11, 102]])),
        ("/source/0/parent_state", json!("draft")),
        ("/journals/0/company_id", json!(8)),
        ("/journals/0/balance", json!("101.251")),
        ("/journals/0/date", json!("2026-02-29")),
        ("/source/0/facts/0/source_axis", json!(999)),
        ("/source/0/facts/0/source_company", json!(9)),
        ("/source/0/facts/0/source_item", json!(13)),
        ("/source/0/facts/1/id", json!(1)),
        ("/facts/0/active", json!(false)),
        ("/facts/0/amount", json!("NaN")),
        ("/facts/0/partner_id", json!(true)),
        ("/facts/0/sealed", json!(false)),
        ("/facts/0/move_line_id", json!(102)),
        ("/facts/0/dimension_ids", json!([])),
        ("/facts/0/dimension_ids", json!([15])),
        ("/facts/0/dimension_ids", json!([15, 15])),
        ("/dimensions/0/account_id", json!(52)),
        ("/dimensions/0/line_id", json!(6)),
        ("/dimensions/0/company_id", json!(7)),
        ("/dimensions/0/id", json!(16)),
        ("/dimensions", json!([])),
    ] {
        let mut bad = v.clone();
        *bad.pointer_mut(path).unwrap() = value;
        assert!(audit(&bad).is_err(), "{path}");
    }
}

#[test]
fn decimal_totals_preserve_fractional_evidence_across_large_cancellation() {
    let read = |s: &str| Number::parse(&json!(s)).unwrap();
    let mut n = Total::from(read("9.999999999999999999999999999e28"));
    n.add(read("1.000000000000000000000000001e-28"));
    n.add(read("-9.999999999999999999999999999e28"));
    assert_eq!(
        n.text(),
        format!("0.{}1{}1", "0".repeat(27), "0".repeat(26))
    );
    let small = Total::from(read("1e-28"));
    assert_eq!(n.minus(small).text(), format!("0.{}1", "0".repeat(54)));
    assert_eq!(small.minus(n).text(), format!("-0.{}1", "0".repeat(54)));
    assert!(n.minus(n).zero());
    assert!(read("000.00").key() == read("-0e-28").key());
    for invalid in [
        "1e29",
        "1e-29",
        "1e-2147483648",
        "1e2147483647",
        "1.0000000000000000000000000000",
        "Infinity",
        "-.",
    ] {
        assert!(Number::parse(&json!(invalid)).is_err());
    }
}
