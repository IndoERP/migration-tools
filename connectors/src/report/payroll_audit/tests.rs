use super::*;

fn sample() -> Value {
    parse(include_bytes!(
        "../../../../examples/delivery/payroll-audit.json"
    ))
    .unwrap()
}

#[test]
fn totals_use_signed_intersection_and_never_render_personal_data() {
    let mut data = sample();
    data["slips"][0]["evidence"]["name"] = json!("omitted");
    let result = audit(&data).unwrap();
    assert_eq!(
        result["structures"]["7"]["candidates"]["source_tax_amount"],
        json!([{"rule":"3","code":"T","sign":-1}])
    );
    assert!(!result.to_string().contains("omitted"));
    assert_eq!(
        check(&data).unwrap(),
        "Review only · Final slips 1 · Structures 1 · Journal references 1"
    );
    data["slips"][0]["evidence"] = json!(data["slips"][0]["evidence"].to_string());
    assert_eq!(audit(&data).unwrap(), result);
    data["slips"][0]["evidence"] = json!("{\"struct_id\":7,\"struct_id\":8}");
    assert!(audit(&data).is_err());
}

#[test]
fn missing_lines_duplicate_rules_or_zero_headers_never_recommend_a_mapping() {
    let mut data = sample();
    data["details"][0]["rule_ref"] = json!("rule:2");
    data["details"][2]["amount"] = json!("0.0");
    data["slips"][0]["evidence"]["pph21_amount"] = json!(0);
    let out = audit(&data).unwrap();
    for (field, _) in TOTALS {
        assert_eq!(out["structures"]["7"]["candidates"][field], json!([]));
    }
    let mut data = sample();
    let mut other = data["slips"][0].clone();
    other["id"] = json!("11");
    other["state"] = json!("draft");
    other["evidence"]["line_ids"] = json!([]);
    data["slips"].as_array_mut().unwrap().push(other);
    assert_eq!(audit(&data).unwrap()["structures"]["7"]["finalized"], 1);
    data["slips"][1]["state"] = json!("paid");
    let out = audit(&data).unwrap();
    for (field, _) in TOTALS {
        assert_eq!(out["structures"]["7"]["candidates"][field], json!([]));
    }
}

#[test]
fn stale_evidence_duplicates_and_scope_changes_stop_the_audit() {
    for (path, value) in [
        ("/details/1/company_id", json!(42)),
        ("/details/1/slip", json!("100")),
        ("/slips/0/evidence/line_ids", json!([20, 21, 20])),
        ("/slips/0/date_to", json!("2026-02-01")),
        ("/references/0/company_id", json!(9)),
        ("/details/0/amount", json!("nan")),
        ("/details/2/id", json!("line:20")),
    ] {
        let mut data = sample();
        *data.pointer_mut(path).unwrap() = value;
        assert!(audit(&data).is_err(), "{path}");
    }
    let mut data = sample();
    let plan = digest(json!([
        "payroll-audit-v1",
        4,
        "2026-01-31",
        data["slips"],
        data["details"],
        data["references"]
    ]))
    .unwrap();
    data["checkpoint"] = json!({"state":"verified","plan_sha256":plan,"receipt_sha256":digest(audit(&data).unwrap()).unwrap()});
    assert!(audit(&data).is_ok());
    data["details"][1]["amount"] = json!("10.00000000000000001");
    assert!(audit(&data).is_err());
}

#[test]
fn rejects_mismatched_headers_even_when_all_amounts_agree() {
    for (field, value) in [
        ("company_id", json!([8, "other"])),
        ("id", json!(55)),
        ("state", json!("cancel")),
        ("date_to", json!("2025-12-31")),
    ] {
        let mut data = sample();
        data["slips"][0]["evidence"][field] = value;
        assert!(audit(&data).is_err());
    }
}
