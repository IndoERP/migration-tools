use super::*;
use serde_json::json;

fn opening() -> Value {
    json!({
        "kind":"stock_plan","operation":"resume","source_id":"demo",
        "companies":[{"source":"7","target":1,"mode":"opening","cutoff":"2025-01-01"}],
        "opening_stock":{"entity":"counts","valuation":"ledger"},
        "entities":{"counts":{"modes":["opening"],"disposition":"archive"}},
        "cutover":{"staged":{"1":{"scale":2,"rows":{"counts":[
            {"id":"C","product":4,"location":2,"unit":5,"lot":6,"tracking":"lot","quantity":"2.50","value":"0"}
        ]}}}},
        "snapshot":{"company_id":1,"published_primary_books":0,
            "products":[{"id":4,"company_id":1,"uom_id":5,"tracking":"lot","is_storable":true}],
            "locations":[{"id":2,"company_id":1,"usage":"internal"}],
            "lots":[{"id":6,"company_id":1,"product_id":4}],
            "counts":[],"quants":[]}
    })
}
fn quant(n: &str) -> Value {
    json!({"company_id":1,"product_id":4,"location_id":2,"lot_id":6,"quantity":n,"reserved_quantity":0})
}
fn xid(alias: &str, name: &str) -> String {
    Plan::new(&opening()).unwrap().xid(alias, name).unwrap()
}
fn prior(d: &Value, alias: &str) -> Value {
    let mut row = d["cutover"]["staged"]["1"]["rows"][alias][0].clone();
    let name = row.as_object_mut().unwrap().remove("id").unwrap();
    row.sort_all_objects();
    json!({"company":1,"entity":alias,"xid":xid(alias,name.as_str().unwrap()),"checksum":digest(&row).unwrap(),"phase":"counting"})
}
#[test]
fn plans_unstarted_interrupted_and_already_counted_wizard_rows() {
    let mut d = opening();
    assert!(check(&d).unwrap().contains("New counts 1"));
    d["snapshot"]["counts"] = json!([prior(&d, "counts")]);
    assert!(check(&d).unwrap().contains("Resume counts 1"));
    d["operation"] = json!("reconcile");
    assert!(check(&d).is_err());
    d["snapshot"]["quants"] = json!([quant("2.5")]);
    assert!(check(&d).unwrap().contains("Matched counts 1"));
    d["snapshot"]["counts"][0]["phase"] = json!("counted");
    assert!(check(&d).is_ok());
    d["snapshot"]["counts"][0]["checksum"] = json!("modified");
    assert!(check(&d).is_err());
    d["snapshot"]["counts"] = json!([]);
    assert!(check(&d).is_err());
}
#[test]
fn rejects_foreign_lot_wrong_unit_reservations_unknown_quants_and_valuation() {
    for (path, value) in [
        ("/snapshot/products/0/uom_id", json!(8)),
        ("/snapshot/lots/0/company_id", json!(2)),
        ("/snapshot/locations/0/usage", json!("customer")),
        ("/snapshot/lots/0/product_id", json!(3)),
        ("/snapshot/published_primary_books", json!(1)),
        ("/cutover/staged/1/rows/counts/0/value", json!("1")),
        ("/snapshot/quants/0/reserved_quantity", json!("0.01")),
        ("/snapshot/quants/0/location_id", json!(8)),
        ("/snapshot/quants", json!([quant("0"), quant("0")])),
    ] {
        let mut d = opening();
        d["snapshot"]["quants"] = json!([quant("0")]);
        *d.pointer_mut(path).unwrap() = value;
        assert!(check(&d).is_err(), "{path}");
    }
}
#[test]
fn links_singleton_variants_and_stops_on_changed_binding_or_activation() {
    let mut d = opening();
    d["entities"]["coverage"] = json!({"disposition":"archive"});
    d["entities"]["variants"] = json!({"disposition":"archive"});
    d["cutover"]["simple_catalog"] = json!("coverage");
    d["cutover"]["simple_catalog_variants"] = json!("variants");
    d["cutover"]["staged"]["1"]["rows"]["coverage"] = json!([{"id":99,"variants":0}]);
    d["cutover"]["staged"]["1"]["rows"]["variants"] =
        json!([{"id":"V","template":99,"sku":"demo","barcode":false,"active":false}]);
    d["snapshot"]["templates"] = json!([{"source_id":99,"id":90,"company_id":1}]);
    d["snapshot"]["variant_links"] = json!([]);
    let p = &mut d["snapshot"]["products"][0];
    p["product_tmpl_id"] = json!(90);
    p["default_code"] = json!("demo");
    p["barcode"] = json!("");
    p["active"] = json!(true);
    assert!(check(&d).unwrap().contains("Variant state changes 1"));
    let mut missing = d.clone();
    missing["cutover"]
        .as_object_mut()
        .unwrap()
        .remove("simple_catalog");
    assert!(check(&missing).is_err());
    let mut r = prior(&d, "variants");
    r["phase"] = json!("variant_linked");
    r["target_id"] = json!(4);
    d["snapshot"]["variant_links"] = json!([r]);
    assert!(check(&d).is_err());
    d["snapshot"]["products"][0]["active"] = json!(false);
    assert!(check(&d).is_ok());
    d["snapshot"]["variant_links"][0]["target_id"] = json!(5);
    assert!(check(&d).is_err());
}

#[test]
fn refuses_ambiguous_pending_returns_and_serial_overcounts() {
    let mut d = native();
    let mut other = d["cutover"]["staged"]["1"]["rows"]["events"][1].clone();
    other["line"] = json!("L3");
    other["move"] = json!("M3");
    other["quantity"] = json!("1");
    let table = &mut d["cutover"]["staged"]["1"]["rows"];
    table["events"].as_array_mut().unwrap().push(other);
    table["controls"][0]["closing"] = json!("0");
    assert!(check(&d).is_err());
    let mut d = native();
    d["snapshot"]["products"][0]["tracking"] = json!("serial");
    assert_eq!(check(&d).unwrap_err(), QUANTITY);
}

fn native() -> Value {
    let mut d = opening();
    d.as_object_mut().unwrap().remove("opening_stock");
    d["companies"][0]["mode"] = json!("native");
    let today = chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now())
        .date_naive()
        .to_string();
    d["companies"][0]["cutoff"] = json!(today);
    d["entities"] =
        json!({"events":{"disposition":"archive"},"controls":{"disposition":"archive"}});
    d["native_stock"] =
        json!({"events":"events","controls":"controls","valuation":"physical-only"});
    d["cutover"]["staged"]["1"]["rows"] = json!({
        "controls":[{"product":4,"location":2,"lot":6,"opening":"0","closing":"1"}],
        "events":[
            {"kind":"receipt","sequence":1,"date":today,"transfer":"I","move":"M","line":"L","from":1,"to":2,"product":4,"unit":5,"lot":6,"operation":7,"quantity":"3"},
            {"kind":"return","sequence":2,"date":today,"transfer":"R","move":"M2","line":"L2","from":2,"to":1,"product":4,"unit":5,"lot":6,"operation":7,"quantity":"2","return_transfer":"I","return_move":"M"}
        ]
    });
    let s = &mut d["snapshot"];
    s.as_object_mut().unwrap().remove("counts");
    s["locations"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":1,"company_id":false,"usage":"supplier"}));
    s["operations"] = json!([{"id":7,"company_id":1,"code":"incoming"}]);
    s["dates"] = json!({"company_id":1,"stock_books":0,"valuation":false,"pending":[today,today],
        "counts":{"expected":0,"pickings":0,"moves":0,"move_lines":0},
        "expected":[],"pickings":[],"moves":[],"move_lines":[]});
    s["physical_returns"] = json!([]);
    s["partial"] = json!({"pickings":[],"moves":[],"move_lines":[]});
    d
}
fn done(d: &mut Value, reverse: bool) {
    let (name, movement, line, from, to, qty, pid, mid, lid) = if reverse {
        ("R", "M2", "L2", 2, 1, 2, 20, 21, 22)
    } else {
        ("I", "M", "L", 1, 2, 3, 10, 11, 12)
    };
    let s = &mut d["snapshot"];
    s["quants"] = json!([quant(if reverse { "1" } else { "3" })]);
    let transfer = xid("native_physical_transfer", name);
    if reverse {
        s["physical_returns"] = json!([{"xid":transfer,"company":1,"target":pid}]);
    }
    let a = &mut s["dates"];
    let day = a["pending"].as_array_mut().unwrap().remove(0);
    let time = format!("{}T01:00:00Z", day.as_str().unwrap());
    for (table, value) in [
        ("expected", json!({"id":pid,"company_id":1,"effective":day})),
        (
            "pickings",
            json!({"id":pid,"company_id":1,"origin":name,"xid":transfer,"move_ids":[mid],"move_line_ids":[lid],
            "state":"done","date_done":time,"location_id":from,"location_dest_id":to,"picking_type_id":7,"return_id":if reverse{10}else{0},"backorder_ids":[]}),
        ),
        (
            "moves",
            json!({"id":mid,"company_id":1,"picking_id":pid,"xid":xid("native_physical_move",movement),"product_id":4,"uom_id":5,
            "location_id":from,"location_dest_id":to,"date":time,"done_at":time,"origin_returned_move_id":if reverse{11}else{0},"product_uom_qty":qty}),
        ),
        (
            "move_lines",
            json!({"id":lid,"company_id":1,"picking_id":pid,"move_id":mid,"xid":xid("native_physical_line",line),
            "product_id":4,"uom_id":5,"location_id":from,"location_dest_id":to,"done_at":time,"quantity":qty,"picked":true,"lot_id":6}),
        ),
    ] {
        let records = a[table].as_array_mut().unwrap();
        records.push(value);
        let n = records.len();
        a["counts"][table] = json!(n);
    }
}

#[test]
fn schedules_in_order_and_never_recreates_completed_work() {
    let mut d = native();
    assert!(
        check(&d)
            .unwrap()
            .contains("New transfers 1 · New returns 1")
    );
    done(&mut d, false);
    assert!(
        check(&d)
            .unwrap()
            .contains("Completed 1 · Resume 0 · New transfers 0 · New returns 1")
    );
    d["operation"] = json!("reconcile");
    assert!(check(&d).is_err());
    done(&mut d, true);
    assert!(check(&d).unwrap().contains("Completed 2"));
    d["snapshot"]["physical_returns"] = json!([]);
    assert!(check(&d).is_err());
}

#[test]
fn resumes_only_missing_lines_and_zero_return_demand() {
    let mut d = native();
    done(&mut d, false);
    done(&mut d, true);
    let s = &mut d["snapshot"];
    s["quants"] = json!([quant("3")]);
    let a = &mut s["dates"];
    let expected = a["expected"].as_array_mut().unwrap().pop().unwrap();
    a["pending"] = json!([expected["effective"]]);
    let mut p = a["pickings"].as_array_mut().unwrap().pop().unwrap();
    p["state"] = json!("draft");
    p["move_line_ids"] = json!([]);
    let mut m = a["moves"].as_array_mut().unwrap().pop().unwrap();
    m["product_uom_qty"] = json!("0");
    a["move_lines"].as_array_mut().unwrap().pop();
    a["counts"] = json!({"expected":1,"pickings":1,"moves":1,"move_lines":1});
    s["partial"] = json!({"pickings":[p],"moves":[m],"move_lines":[]});
    let result = check(&d).unwrap();
    assert!(result.contains("Resume 1") && result.contains("Set return demand 1 · New details 1"));
    d["snapshot"]["partial"]["moves"][0]["product_uom_qty"] = json!(1);
    assert!(check(&d).is_err());
}

#[test]
fn rejects_invalid_prefix_identity_date_owner_route_lot_and_closing_balance() {
    let mut d = native();
    done(&mut d, false);
    done(&mut d, true);
    for (path, value) in [
        ("/snapshot/dates/move_lines/0/xid", json!("invalid")),
        ("/snapshot/dates/moves/1/origin_returned_move_id", json!(12)),
        ("/snapshot/dates/pickings/0/backorder_ids", json!([8])),
        ("/snapshot/dates/pickings/0/state", json!("cancel")),
        ("/snapshot/dates/moves/1/uom_id", json!(7)),
        (
            "/snapshot/dates/pickings/0/date_done",
            json!("2020-01-01T01:00:00Z"),
        ),
        ("/snapshot/operations/0/code", json!("outgoing")),
        ("/snapshot/operations/0/company_id", json!(2)),
        ("/snapshot/quants/0/quantity", json!("2")),
        ("/cutover/staged/1/rows/controls/0/closing", json!("2")),
        (
            "/cutover/staged/1/rows/events/1/return_move",
            json!("unknown"),
        ),
        ("/cutover/staged/1/rows/events/1/line", json!("L")),
        ("/cutover/staged/1/rows/events/1/quantity", json!("4")),
        ("/cutover/staged/1/rows/events/1/to", json!(2)),
        ("/cutover/staged/1/rows/events/1/sequence", json!(1)),
        ("/cutover/staged/1/rows/events/1/lot", json!(7)),
    ] {
        let mut invalid = d.clone();
        *invalid.pointer_mut(path).unwrap() = value;
        assert!(check(&invalid).is_err(), "{path}");
    }
}
