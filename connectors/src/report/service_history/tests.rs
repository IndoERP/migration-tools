use super::*;

fn order() -> Value {
    crate::report::parse(include_bytes!(
        "../../../../examples/delivery/service-history.json"
    ))
    .unwrap()
}

#[test]
fn canonical_order_receipt_maps_original_service_quantities() {
    let v = order();
    assert_eq!(
        crate::report::check(&v).unwrap(),
        "Read-back verified · Orders 1 · Lines 1 · Manual receipts 1"
    );
    let p = plan(&v).unwrap();
    assert_eq!(p.action, RESTORE);
    assert_eq!(p.body["evidence"]["manual_receipts"], json!({"21":"0.750"}));
    assert_eq!(
        p.body["evidence"]["approval_date"],
        v["header"]["date_approve"]
    );
    assert_eq!(
        p.body["evidence"]["digest"],
        v["after"]["receipt"]["source_digest"]
    );
}

#[test]
fn rejects_physical_mixed_or_unverified_service_history() {
    for (path, bad) in [
        ("/header/picking_ids", json!([7])),
        ("/header/order_line", json!([5, 5])),
        ("/header/date_approve", json!(false)),
        ("/lines/0/order_id", json!(3)),
        ("/lines/0/product_id", json!([8])),
        ("/lines/0/move_ids", json!([1])),
        ("/lines/0/display_type", json!("line_note")),
        ("/lines/0/qty_received_method", json!("stock_moves")),
        ("/lines/0/qty_received_manual", json!("-1")),
        ("/product_types/8", json!("product")),
        ("/target_line_ids/5", json!(true)),
        (
            "/before/bindings/purchase.order/__import__.service",
            json!(17),
        ),
        ("/before/fields", json!([])),
        ("/before/order/company_id", json!(12)),
        ("/before/order/amount_total", json!("35.20000000000000001")),
        ("/before/order/invoice_ids", json!([2])),
        ("/after/receipt/source_digest", json!("bad")),
        ("/after/receipt/manual_received_count", json!(2)),
        ("/after/lines/0/qty_received", json!(0)),
        ("/after/receipt/service_change_ids", json!([1])),
    ] {
        let mut v = order();
        *v.pointer_mut(path).unwrap() = bad;
        assert!(plan(&v).is_err(), "{path}");
    }
}

#[test]
fn restored_sale_uses_header_sequence_and_purchase_keeps_prior_approval() {
    let mut v = order();
    v.as_object_mut().unwrap().remove("after");
    v["header"]["state"] = json!("draft");
    let mut p = plan(&v).unwrap();
    assert_eq!(p.body["evidence"]["state"], "draft");
    v["header"]["state"] = json!("cancel");
    v["before"]["order"]["state"] = json!("cancel");
    p = plan(&v).unwrap();
    assert_eq!(p.body["evidence"]["state"], "cancel");
    v["header"]["state"] = json!("done");
    v["model"] = json!("sale.order");
    v["before"]["order"]["state"] = json!("draft");
    v["before"]["bindings"] = json!({"sale.order":{"__import__.service":15}});
    v["before"]["order"]["order_line"] = json!([21, 22]);
    v["header"]["order_line"] = json!([5, 6]);
    v["lines"] =
        json!([v["lines"][0],{"id":6,"display_type":"line_note","move_ids":[],"order_id":2}]);
    let first = plan(&v).unwrap();
    assert!(first.body["evidence"].get("approval_date").is_none());
    v["lines"].as_array_mut().unwrap().reverse();
    assert_eq!(first.plan_sha256, plan(&v).unwrap().plan_sha256);
    v["header"]["order_line"] = json!([6, 5]);
    assert_ne!(first.plan_sha256, plan(&v).unwrap().plan_sha256);
}

fn advance() -> Value {
    let mut base = order()["after"].clone();
    let mut line = base["lines"][0].clone();
    line["product_qty"] = json!(2);
    base["line"] = line;
    base["bindings"]["purchase.order.line"] = json!({"__export__.line":21});
    let old = json!({"id":5,"order_id":[2,"Service order"],"product_id":[8,"Service"],
        "product_uom":9,"company_id":1,"product_qty":2,"display_type":false,
        "move_ids":[],"qty_received_method":"manual","qty_received":"0.75","qty_received_manual":"0.750",
        "write_date":"2024-01-02 12:00:00"});
    let mut new = old.clone();
    new["write_date"] = json!("2024-02-02 18:00:00");
    new["qty_received"] = json!(1);
    new["qty_received_manual"] = json!("1");
    let mut v = json!({"kind":"service_history","target_generation":"demo-qa-1","operation":ADVANCE,"company":3,
        "order_ref":"__import__.service","line_ref":"__export__.line","receipt_id":60,
        "line_id":21,"order_id":15,"previous_digest":base["receipt"]["source_digest"],
        "product_type":"service","previous":old,"current":new,"before":base});
    base["changes"] = json!([{"id":70,"company_id":3,"receipt_id":60,"line_id":21,"previous_quantity":"0.75",
        "received_quantity":"1.00","previous_digest":v["previous_digest"],"source_updated_at":new["write_date"],
        "name":digest(json!(["purchase.order.line",old,new])).unwrap()}]);
    base["line"]["qty_received"] = json!(1);
    v["after"] = base;
    v
}

#[test]
fn change_requires_monotonic_quantity_timestamp_and_receipt_chain() {
    let v = advance();
    assert_eq!(plan(&v).unwrap().action, ADVANCE);
    for (path, bad) in [
        ("/current/product_uom", json!(7)),
        ("/current/write_date", v["previous"]["write_date"].clone()),
        ("/current/move_ids", json!([1])),
        ("/current/qty_received", json!(4)),
        ("/current/qty_received_manual", json!("-1")),
        ("/before/line/qty_received", json!(0)),
        ("/after/changes/0/line_id", json!(22)),
        ("/after/changes/0/previous_digest", json!("b".repeat(64))),
        ("/after/changes/0/received_quantity", json!("0.8")),
        ("/after/line/qty_received", json!("0.75")),
    ] {
        let mut bad_v = v.clone();
        *bad_v.pointer_mut(path).unwrap() = bad;
        assert!(plan(&bad_v).is_err(), "{path}");
    }
    let mut initial = order();
    let receipt = plan(&initial).unwrap().receipt_sha256;
    initial["after"]["receipt"]["service_change_ids"] = json!([70]);
    initial["after"]["changes"] = v["after"]["changes"].clone();
    initial["after"]["lines"][0]["qty_received"] = json!(1);
    assert_eq!(plan(&initial).unwrap().receipt_sha256, receipt);
    initial["after"]["changes"][0]["previous_quantity"] = json!(0);
    assert!(plan(&initial).is_err());
}

fn delivery() -> Value {
    let scope = json!({"company_id":3,"project_id":7,"source_sale_line":"__import__.time","source_system":"legacy"});
    let mut e = scope.clone();
    e.as_object_mut().unwrap().extend(json!({
        "source_time_count":2,"source_time_keys":["time-2","time-1"],"source_digest":"a".repeat(64),
        "sale_line_id":5,"hours":"0.3","delivered":"0.05","invoiced":"1","invoice_item_ids":[9]
    }).as_object().unwrap().clone());
    let mut r = scope.clone();
    r["id"] = json!(8);
    r["sale_line_id"] = json!(5);
    r["history_ids"] = json!([91, 90]);
    r["invoice_item_ids"] = json!([9]);
    r["time_invoice_refs"] = Value::Null;
    r["source_digest"] = e["source_digest"].clone();
    r["hours"] = json!("0.3");
    r["quantity"] = json!("0.050");
    r["invoiced"] = json!(1);
    let rows = [("time-1", 90, "0.1"), ("time-2", 91, "0.2")].map(|(name, rid, h)| {
        let mut row = scope.clone();
        row["id"] = json!(rid);
        row["source_key"] = json!(name);
        row["hours"] = json!(h);
        row
    });
    let mut before =
        json!({"bindings":{"sale.order.line":{"__import__.time":5}},"receipt":null,"history":rows});
    let mut v = json!({"kind":"service_history","target_generation":"demo-qa-1","company":3,
        "operation":DELIVERY,"evidence":e,"history_by_key":{"time-1":90,"time-2":91},"before":before});
    before["receipt"] = r;
    v["after"] = before;
    v
}

#[test]
fn hours_sum_exactly_and_delivery_preserves_invoice_and_project_identities() {
    let mut v = delivery();
    assert_eq!(plan(&v).unwrap().action, DELIVERY);
    for (path, bad) in [
        ("/history_by_key/time-1", json!(91)),
        ("/before/history/0/hours", json!("0.100000000000000001")),
        ("/before/history/0/project_id", json!(3)),
        ("/after/receipt/invoice_item_ids", json!([])),
        ("/after/receipt/history_ids", json!([90, 90])),
        ("/after/receipt/quantity", json!("0.5")),
        (
            "/after/receipt/time_invoice_refs",
            json!({"bill":{"invoice_id":2,"external_id":"__import__.bill"}}),
        ),
    ] {
        let mut bad_v = v.clone();
        *bad_v.pointer_mut(path).unwrap() = bad;
        assert!(plan(&bad_v).is_err(), "{path}");
    }
    v.as_object_mut().unwrap().remove("after");
    v["evidence"]["source_time_keys"] = json!([]);
    v["evidence"]["hours"] = json!("0");
    v["before"]["history"] = json!([]);
    v["history_by_key"] = json!({});
    assert!(plan(&v).is_err());
    v["evidence"]["source_time_count"] = json!(0);
    assert_eq!(plan(&v).unwrap().decision, Decision::Planned);
}

#[test]
fn unconfirmed_receipts_cannot_be_retried_and_existing_work_keeps_its_proof() {
    for mut v in [order(), advance(), delivery()] {
        let after = v.as_object_mut().unwrap().remove("after").unwrap();
        let p = plan(&v).unwrap();
        assert_eq!(p.decision, Decision::Planned);
        v["checkpoint"] = json!({"state":"attempted","plan_sha256":p.plan_sha256});
        assert!(plan(&v).is_err());
        v["after"] = after.clone();
        let complete = plan(&v).unwrap();
        assert_eq!(complete.decision, Decision::Verified);
        v["checkpoint"] = json!({"state":"verified","plan_sha256":p.plan_sha256,"receipt_sha256":complete.receipt_sha256});
        v["before"] = after;
        v.as_object_mut().unwrap().remove("after");
        assert_eq!(plan(&v).unwrap().decision, Decision::Existing);
        v["target_generation"] = json!("demo-qa-2");
        assert!(plan(&v).is_err());
    }
}
