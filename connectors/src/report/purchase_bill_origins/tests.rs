use super::*;

fn sample() -> Value {
    crate::report::parse(include_bytes!(
        "../../../../examples/delivery/purchase-bill-origins.json"
    ))
    .unwrap()
}

#[test]
fn binds_the_exact_purchase_layout_and_keeps_freight_independent() {
    let packet = sample();
    let p = plan(&packet).unwrap();
    assert_eq!(p.decision, Decision::Verified);
    assert_eq!(p.action, "action_adopt_issued_purchase_items");
    assert_eq!(p.company, 5);
    assert_eq!(
        p.body,
        json!({
            "ids":[8], "document_ref":"sample.bill",
            "item_refs":["sample.goods","sample.freight","sample.header"],
            "purchase_line_refs":["sample.purchase","","sample.section"],
            "quantities":["2.00","1","0"]
        })
    );
    assert_eq!(
        crate::report::check(&packet).unwrap(),
        "Read-back verified · Bills 1 · Items 3 · Purchase links 2 · Installments 0"
    );
}

#[test]
fn rejects_missing_conflicting_or_noncommercial_members_and_changes_to_a_posting() {
    for (path, bad) in [
        ("/items/0/purchase_ref", json!("sample.section")),
        ("/items/0/purchase_id", json!(32)),
        ("/items/0/external_id", json!("sample.freight")),
        ("/items/0/target_id", json!(22)),
        ("/items/0/quantity", json!(1.25)),
        ("/items/2/quantity", json!("1")),
        ("/items/2/purchase_id", Value::Null),
        ("/items/2/display_type", json!("line_note")),
        ("/before/document/move_type", json!("out_invoice")),
        ("/before/document/company_id", json!(6)),
        ("/before/document/state", json!("draft")),
        ("/before/lines/4/display_type", json!("product")),
        ("/before/lines/0/move_id", json!(9)),
        ("/before/lines/0/purchase_source_line_id", json!(31)),
        ("/before/lines/1/quantity", json!("1.00000000000000001")),
        (
            "/before/bindings/purchase.order.line/sample.purchase",
            json!(34),
        ),
        ("/after/bindings/account.move.line/sample.header", json!(25)),
        ("/after/document/invoice_line_ids", json!([21, 22, 23])),
        ("/after/document/line_ids", json!([21, 22, 23, 24, 25, 24])),
        (
            "/after/document/amount_total",
            json!("240.10000000000000001"),
        ),
        ("/after/document/currency_id", json!(10)),
        ("/after/lines/1/purchase_source_line_id", json!(34)),
        ("/after/lines/2/purchase_source_line_id", json!(false)),
        ("/after/lines/2/company_id", json!(6)),
        ("/after/lines/2/quantity", json!(3)),
    ] {
        let mut v = sample();
        *v.pointer_mut(path).unwrap() = bad;
        assert!(plan(&v).is_err(), "{path}");
    }
    let mut v = sample();
    v["items"].as_array_mut().unwrap().remove(1);
    for key in ["before", "after"] {
        v[key]["bindings"]["account.move.line"]
            .as_object_mut()
            .unwrap()
            .remove("sample.freight");
    }
    assert!(plan(&v).is_err());
    let mut v = sample();
    v["items"] = json!([v["items"][1]]);
    assert!(source(&v).is_err());
}

fn scheduled() -> Value {
    let mut v = sample();
    v["due"] = json!("2026-05-31");
    v["installments"] = json!([{"external_id":"sample.term","target_id":24,
        "maturity":"2026-06-01","balance":"-240.10","amount_currency":"-240.10"}]);
    v["before"]["document"]["state"] = json!("draft");
    v["before"]["document"]["issued_installments"] = Value::Null;
    for key in ["before", "after"] {
        v[key]["bindings"]["account.move.line"]["sample.term"] = json!(24);
        let term = &mut v[key]["lines"][3];
        term["balance"] = json!("-240.1");
        term["amount_currency"] = json!("-240.1");
        term["currency_id"] = json!(9);
    }
    let doc = &mut v["after"]["document"];
    doc["invoice_date_due"] = json!("2026-05-31");
    doc["issued_installments"] = json!({"source":{
        "company_id":5,"currency_id":9,"document_ref":"sample.bill","issued_due":"2026-05-31",
        "installments":{"sample.term":{"id":24,"balance":"-240.10","amount_currency":"-240.10","maturity":"2026-06-01"}}
    }});
    v["after"]["lines"][3]["date_maturity"] = json!("2026-06-01");
    v
}

#[test]
fn one_atomic_action_checks_terms_and_links_on_the_same_bill() {
    let v = scheduled();
    let p = plan(&v).unwrap();
    assert_eq!(p.action, "action_post_issued_purchase_items");
    assert_eq!(p.decision, Decision::Verified);
    assert_eq!(p.body["item_refs"][0], "sample.goods");
    assert_eq!(p.body["line_refs"], json!(["sample.term"]));
    assert_eq!(p.body["balances"], json!(["-240.10"]));
    assert_eq!(p.body["issued_due"], "2026-05-31");
    for (key, bad) in [
        ("/due", json!("2026-02-30")),
        ("/installments", json!([])),
        ("/installments/0/external_id", json!("sample.header")),
        ("/installments/0/target_id", json!(21)),
        ("/after/lines/3/balance", json!("240.10")),
        ("/after/document/issued_installments", Value::Null),
        ("/after/lines/0/purchase_source_line_id", Value::Null),
    ] {
        let mut bad_packet = v.clone();
        *bad_packet.pointer_mut(key).unwrap() = bad;
        assert!(plan(&bad_packet).is_err(), "{key}");
    }
}

#[test]
fn interrupted_deliveries_require_a_complete_readback_and_cannot_change_generation() {
    for mut packet in [sample(), scheduled()] {
        let after = packet.as_object_mut().unwrap().remove("after").unwrap();
        let p = plan(&packet).unwrap();
        assert_eq!(p.decision, Decision::Planned);
        assert!(p.receipt_sha256.is_none());
        packet["checkpoint"] = json!({"state":"attempted","plan_sha256":p.plan_sha256});
        assert!(plan(&packet).is_err());
        packet["after"] = after.clone();
        let verified = plan(&packet).unwrap();
        assert_eq!(verified.decision, Decision::Verified);
        packet["checkpoint"] = json!({"state":"verified","plan_sha256":p.plan_sha256,"receipt_sha256":verified.receipt_sha256});
        packet["before"] = after;
        packet.as_object_mut().unwrap().remove("after");
        assert_eq!(plan(&packet).unwrap().decision, Decision::Existing);
        packet["checkpoint"]["receipt_sha256"] = json!("wrong");
        assert!(plan(&packet).is_err());
        packet["checkpoint"]["receipt_sha256"] = json!(verified.receipt_sha256);
        packet["target_generation"] = json!("demo-other");
        assert!(plan(&packet).is_err());
    }
}
