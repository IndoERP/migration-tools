use super::*;

fn packet() -> Value {
    let before = json!({
        "bindings":{"account.move":{"sample.invoice":8},"account.move.line":{"sample.a":21,"sample.b":22}},
        "document":{"id":8,"company_id":5,"currency_id":9,"state":"draft","issued_installments":null,"line_ids":[21,22,23]},
        "lines":[
            {"id":21,"move_id":8,"company_id":5,"currency_id":9,"display_type":"payment_term","balance":"-50.0","amount_currency":-25},
            {"id":22,"move_id":8,"company_id":5,"currency_id":9,"display_type":"payment_term","balance":-100,"amount_currency":"-50.00"},
            {"id":23,"move_id":8,"company_id":5,"display_type":"product"}]
    });
    json!({"kind":"issued_installments","target_generation":"qa-demo-1","company":5,"document_ref":"sample.invoice",
        "document_id":8,"currency_id":9,"due":"2026-02-15","installments":[
            {"external_id":"sample.a","target_id":21,"maturity":"2026-03-10","balance":"-5e1","amount_currency":"-25"},
            {"external_id":"sample.b","target_id":22,"maturity":"2026-03-10","balance":"-100.00","amount_currency":"-50"}],
        "before":before})
}
fn posted(v: &mut Value) {
    let mut after = v["before"].clone();
    let doc = &mut after["document"];
    doc["invoice_date_due"] = json!("2026-02-15");
    doc["state"] = json!("posted");
    doc["issued_installments"] = json!({"source":{"document_ref":"sample.invoice","company_id":5,"currency_id":9,
        "issued_due":"2026-02-15","installments":{
        "sample.a":{"id":21,"maturity":"2026-03-10","balance":-50,"amount_currency":-25},
        "sample.b":{"id":22,"maturity":"2026-03-10","balance":"-100","amount_currency":"-50.0"}}}});
    for i in 0..2 {
        after["lines"][i]["date_maturity"] = json!("2026-03-10");
    }
    v["after"] = after;
}

#[test]
fn preserves_signed_schedule_order_and_independent_header_date() {
    let mut v = packet();
    let p = plan(&v).unwrap();
    assert_eq!(p.decision, Decision::Planned);
    assert_eq!(p.company, 5);
    assert_eq!(p.action, "action_post_with_issued_installments");
    assert_eq!(
        p.body,
        json!({"ids":[8],"document_ref":"sample.invoice","issued_due":"2026-02-15",
        "line_refs":["sample.a","sample.b"],"maturities":["2026-03-10","2026-03-10"],
        "balances":["-50","-100.00"],"amounts_currency":["-25","-50"]})
    );
    posted(&mut v);
    assert_eq!(plan(&v).unwrap().decision, Decision::Verified);
    assert_eq!(
        crate::report::check(&v).unwrap(),
        "Read-back verified · Documents 1 · Installments 2 · Receipts 1"
    );
}

#[test]
fn accepts_exact_full_range_without_rounding() {
    for value in [
        "1e-28",
        "-1e28",
        "-12345678901234567890123456789.1234567890123456789012345678",
    ] {
        let s = amount(&json!(value), true).unwrap();
        same(&json!(value), &s).unwrap();
    }
    assert!(same(&json!("9007199254740993.01"), "9007199254740993.02").is_err());
    assert_eq!(amount(&json!("-0.000"), true).unwrap(), "0");
    for v in [
        json!(1.6),
        json!("NaN"),
        json!("1e-29"),
        json!("1e29"),
        json!("1e2147483647"),
        json!(false),
    ] {
        assert!(amount(&v, true).is_err());
    }
}

#[test]
fn rejects_ambiguous_schedule_and_incomplete_or_changed_destination() {
    for (key, value) in [
        ("external_id", json!("sample.b")),
        ("external_id", json!("missing")),
        ("target_id", json!(22)),
        ("maturity", json!("2026-02-30")),
        ("balance", json!("50")),
    ] {
        let mut v = packet();
        v["installments"][0][key] = value;
        assert!(plan(&v).is_err());
    }
    let mut v = packet();
    posted(&mut v);
    for (key, value) in [
        ("/before/lines/0/company_id", json!(6)),
        ("/before/lines/0/currency_id", json!(10)),
        ("/before/lines/0/move_id", json!(9)),
        ("/before/lines/0/display_type", json!("tax")),
        ("/before/bindings/account.move.line/sample.a", json!(22)),
        ("/after/document/line_ids", json!([21, 22, 23, 40])),
        ("/after/lines/0/date_maturity", json!("2026-02-15")),
        (
            "/after/document/issued_installments/source/installments/sample.a/balance",
            json!(50),
        ),
        ("/after/document/invoice_date_due", json!("2026-03-10")),
    ] {
        let mut bad = v.clone();
        *bad.pointer_mut(key).unwrap() = value;
        assert!(plan(&bad).is_err());
    }
}

#[test]
fn attempts_need_positive_readback_and_replay_cannot_change_the_receipt() {
    let mut v = packet();
    let pin = plan(&v).unwrap().plan_sha256;
    v["checkpoint"] = json!({"state":"attempted","plan_sha256":pin});
    assert!(plan(&v).is_err());
    posted(&mut v);
    let receipt = plan(&v).unwrap().receipt_sha256.unwrap();
    v["checkpoint"] = json!({"state":"verified","plan_sha256":pin,"receipt_sha256":receipt});
    v["before"] = v["after"].clone();
    v["before"]["document"]["line_ids"] = json!([23, 22, 21]);
    assert_eq!(plan(&v).unwrap().decision, Decision::Existing);
    v["after"]["document"]["issued_installments"]["user_id"] = json!(9);
    assert!(plan(&v).is_err());
    v.as_object_mut().unwrap().remove("after");
    assert_eq!(plan(&v).unwrap().decision, Decision::Existing);
    v["checkpoint"]["state"] = json!("unconfirmed");
    assert!(plan(&v).is_err());
    v["checkpoint"]["state"] = json!("verified");
    v["target_generation"] = json!("qa-demo-2");
    assert!(plan(&v).is_err());
}

fn party_packet(kind: &str) -> Value {
    let mut v = packet();
    let items = json!({"sample.product":23,"sample.a":21,"sample.b":22});
    let mut party = json!({"external_id":"sample.parent","target_id":70,"billing_contact_id":71,
        "beneficiary_id":90,"financial_items":items});
    let mut proof = json!({"ref":"sample.parent","id":70,"items":items});
    let before = &mut v["before"];
    before["document"]["partner_id"] = json!(71);
    before["document"]["partner_bank_id"] = json!(90);
    before["bindings"]["account.move.line"] = items;
    before["bindings"]["res.partner"] = json!({"sample.parent":70});
    before["partners"] = json!([{"id":70,"commercial_partner_id":70,"company_id":5},
        {"id":71,"parent_id":70,"commercial_partner_id":70,"company_id":5}]);
    if kind == "ledger_party" {
        before["bindings"]["res.partner"]["sample.address"] = json!(71);
        before["partners"][1] = json!({"id":71,"company_id":5});
        party["billing_contact_ref"] = json!("sample.address");
        party["source_sha256"] = json!("a".repeat(64));
        proof["billing_ref"] = json!("sample.address");
        proof["source_sha256"] = party["source_sha256"].clone();
    }
    for line in before["lines"].as_array_mut().unwrap() {
        line["partner_id"] = json!(71);
    }
    v[kind] = party;
    posted(&mut v);
    let src = &mut v["after"]["document"]["issued_installments"]["source"];
    src[kind] = proof;
    src["partner_id"] = json!(71);
    src["beneficiary_id"] = json!(90);
    for line in v["after"]["lines"].as_array_mut().unwrap() {
        line["partner_id"] = json!(70);
    }
    v
}

#[test]
fn parent_plan_verifies_direct_relation_beneficiary_and_every_financial_item() {
    let v = party_packet("commercial_parent");
    let p = plan(&v).unwrap();
    assert_eq!(p.action, "action_post_with_issued_commercial_parent");
    assert_eq!(p.body["commercial_parent_ref"], "sample.parent");
    assert_eq!(
        p.body["financial_line_refs"],
        json!(["sample.a", "sample.b", "sample.product"])
    );
    for key in [
        "/before/partners/1/parent_id",
        "/after/partners/0/company_id",
        "/before/document/partner_bank_id",
        "/after/lines/2/partner_id",
        "/commercial_parent/financial_items/sample.product",
    ] {
        let mut bad = v.clone();
        *bad.pointer_mut(key).unwrap() = json!(99);
        assert!(plan(&bad).is_err());
    }
}

#[test]
fn separate_ledger_party_needs_two_identities_and_archive_digest() {
    let mut v = party_packet("ledger_party");
    let p = plan(&v).unwrap();
    assert_eq!(p.action, "action_post_with_issued_ledger_party");
    assert_eq!(p.body["billing_contact_ref"], "sample.address");
    assert_eq!(p.body["ledger_party_ref"], "sample.parent");
    assert_eq!(p.body["source_sha256"], "a".repeat(64));
    for (key, value) in [
        ("billing_contact_ref", "sample.parent"),
        ("source_sha256", "invalid"),
        ("billing_contact_ref", "sample.other"),
    ] {
        let mut bad = v.clone();
        bad["ledger_party"][key] = json!(value);
        assert!(plan(&bad).is_err());
    }
    v["commercial_parent"] = v["ledger_party"].clone();
    assert!(plan(&v).is_err());
}
