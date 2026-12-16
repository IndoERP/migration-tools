use super::*;

const ROOT: &str =
    "__import__.mig_7704adf305e2025615efd39905447a1635501175c98636f30ec448cd06f97c1c";
const CHILD: &str =
    "__import__.mig_76f1d9b19c3e51520ed0d80b4561549ba04d14984d844bdfd3d6fa8e6089b601";
const CHECKSUM: &str = "299eb22afdfc83b143915752d06ac2f1cecf1a9a5f1128cab52b29cebe67bafe";

fn packet() -> Value {
    let example = include_str!("../../../../docs/native-legacy-units.md")
        .split("```json")
        .nth(1)
        .unwrap()
        .split("```")
        .next()
        .unwrap();
    crate::report::parse(example.as_bytes()).unwrap()
}

#[test]
fn categories_synonyms_and_archived_members_have_deterministic_links() {
    let mut data = packet();
    let rows = data["units"].as_array_mut().unwrap();
    rows.push(json!({"id":2,"category_id":7,"name":"Length","uom_type":"reference","factor_inv":1,"active":true}));
    rows.push(json!({"id":8,"category_id":9,"name":"Alias","uom_type":"reference","factor_inv":"1.00","active":true}));
    rows.push(json!({"id":"1","category_id":9,"name":"Pack","uom_type":"bigger","factor_inv":12,"active":true}));
    rows.reverse();
    let result = plan(&data).unwrap();
    let order: Vec<_> = result
        .units
        .iter()
        .map(|u| (u.source_id, u.source_parent))
        .collect();
    assert_eq!(
        order,
        [
            (2, None),
            (3, None),
            (1, Some(3)),
            (4, Some(3)),
            (8, Some(3))
        ]
    );
    assert_eq!(result.product_xid(8), Some(CHILD));
    assert_eq!(result.product_xid(9), Some(ROOT));
    assert_eq!(result.units[1].checksum, CHECKSUM);
    assert_eq!(
        result.units[3].payload,
        json!({"name":"Fraction","active":"false","relative_factor":"0.125","relative_uom_id/id":ROOT})
    );
    assert_eq!(result.units[4].payload["relative_factor"], "1.00");
    assert_eq!(result.units[2].payload["relative_factor"], "12");
}

#[test]
fn exact_ratios_use_original_decimal_spelling() {
    for (input, expected) in [
        ("0.000001", "0.000001"),
        ("0.000000120", "1.20E-7"),
        ("12e2", "1.2E+3"),
        (".1250", "0.1250"),
        ("1.00e1", "10.0"),
    ] {
        assert_eq!(ratio(&json!(input)).unwrap(), expected);
    }
    for input in ["0", "-1", "NaN", "inf", "1e99999999", "1e-29", ""] {
        assert!(ratio(&json!(input)).is_err());
    }
}

#[test]
fn incomplete_or_ambiguous_sources_stop() {
    for (path, bad) in [
        ("/units/0/id", json!(4)),
        ("/units/0/category_id", json!(false)),
        ("/units/0/uom_type", json!("bigger")),
        ("/units/0/factor_inv", json!("1.000000000000000001")),
        ("/units/1/uom_type", json!("unmapped")),
        ("/units/1/factor_inv", json!(0)),
        ("/units/1/active", Value::Null),
        ("/units/1/name", json!(" ")),
        ("/products/0/uom_id", json!([999, "Other"])),
        ("/products/1/id", json!(8)),
        ("/units", json!([])),
        ("/products", Value::Null),
    ] {
        let mut data = packet();
        *data.pointer_mut(path).unwrap() = bad;
        assert!(check(&data).is_err(), "{path}");
    }
}

#[test]
fn incomplete_and_replayed_deliveries_require_readback() {
    let mut data = packet();
    assert_eq!(
        check(&data).unwrap(),
        "Roots 1 · Children 1 · Products 2 · Matched 1 · Pending 0 · Planned 1"
    );
    data["operation"] = json!("reconcile");
    assert!(check(&data).is_err());
    data["operation"] = json!("resume");
    let child = &plan(&data).unwrap().units[1];
    data["checkpoint"]["units"].as_array_mut().unwrap().push(json!({"entity":"relative_units","xid":CHILD,"checksum":child.checksum,"phase":"pending","target_id":null}));
    assert_eq!(plan(&data).unwrap().units[1].decision, Decision::Pending);
    data["snapshot"]["units"].as_array_mut().unwrap().push(json!({"xid":CHILD,"id":21,"name":"Fraction","active":false,"company_id":null,"relative_uom_id":[20,"Unit"],"relative_factor":"0.1250"}));
    data["operation"] = json!("reconcile");
    assert_eq!(plan(&data).unwrap().units[1].decision, Decision::Matched);
    for (key, bad) in [
        ("relative_uom_id", json!(9)),
        ("id", json!(20)),
        ("relative_factor", json!("0.1250000000000001")),
        ("active", json!(true)),
    ] {
        let mut copy = data.clone();
        copy["snapshot"]["units"][1][key] = bad;
        assert!(check(&copy).is_err(), "{key}");
    }
}

#[test]
fn checkpoint_or_scope_drift_blocks_resume() {
    for (path, bad) in [
        ("/checkpoint/target_generation", json!("changed")),
        ("/snapshot/company", json!(2)),
        ("/checkpoint/source_id", json!("other")),
        ("/checkpoint/units/0/phase", json!("unknown")),
        ("/checkpoint/units/0/target_id", json!(22)),
        ("/checkpoint/units/0/checksum", json!("changed")),
        ("/checkpoint/units/0/entity", json!("relative_units")),
        ("/checkpoint/units/0/xid", json!("foreign")),
        ("/snapshot/units/0/name", json!("Changed")),
        ("/snapshot/units/0/company_id", json!(1)),
        ("/snapshot/units/0/relative_uom_id", json!(42)),
        ("/snapshot/units", json!([])),
    ] {
        let mut data = packet();
        *data.pointer_mut(path).unwrap() = bad;
        assert!(check(&data).is_err(), "{path}");
    }
    for section in ["snapshot", "checkpoint"] {
        let mut data = packet();
        let rows = data[section]["units"].as_array_mut().unwrap();
        rows.push(rows[0].clone());
        assert!(check(&data).is_err());
    }
}
