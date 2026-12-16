use super::super::validate;
use serde_json::{Value, json};

fn ledger() -> Value {
    json!({
        "companies":[{"source":1,"target":2,"mode":"opening","cutoff":"2025-12-31"}],
        "cutover":{"roles":{"moves":"opening-ledger","lines":"opening-ledger"},"staged":{
            "2":{"scale":2,"rows":{
                "moves":[{"id":"x.move_1"}],
                "lines":[{"id":"A","move_id/id":"x.move_1","account_id/.id":"4","balance":"9007199254740993.01"},
                         {"id":"B","move_id/id":"x.move_1","account_id/.id":"8","balance":"-9007199254740993.01"}]
            }}
        }},
        "entities":{
            "moves":{"model":"account.move","modes":["opening"]},
            "lines":{"model":"account.move.line","modes":["opening"],"fields":{
                "move_id/id":{"ref":"moves"},"balance":"balance","account_id/.id":"account"}}
        },
        "acceptance":{"companies":{"2":{"lines":{"count":2,"groups":[{"by":["account_id/.id"],"sum":["balance"]}]}}}}
    })
}

#[test]
fn journals_and_acceptance_cover_distinct_headers_scope_and_exact_amounts() {
    let cfg = ledger();
    validate(&cfg).unwrap();
    for (path, val) in [
        ("/entities/lines/fields/move_id~1id/ref", json!("PRIVATE")),
        (
            "/cutover/staged/2/rows/lines/1/balance",
            json!("-9007199254740993.02"),
        ),
        ("/cutover/staged/2/rows/lines/1/id", json!("A")),
        (
            "/cutover/staged/2/rows/lines/1/move_id~1id",
            json!("PRIVATE"),
        ),
        (
            "/cutover/staged/2/rows/moves",
            json!([{"id":"x.move_1"},{"id":"empty"}]),
        ),
        (
            "/cutover/staged/2/rows/moves",
            json!([{"id":"x.move_1","company_id/.id":3}]),
        ),
        ("/acceptance/companies/2/lines/count", json!(1)),
        (
            "/acceptance/companies/2/lines/groups/0/sum",
            json!(["missing"]),
        ),
        (
            "/acceptance/companies/2/lines/groups/0/by",
            json!(["balance"]),
        ),
        (
            "/acceptance/companies/2/lines/groups/0/sum",
            json!(["account_id/.id"]),
        ),
    ] {
        let mut bad = cfg.clone();
        *bad.pointer_mut(path).unwrap() = val;
        assert!(!validate(&bad).unwrap_err().contains("PRIVATE"));
    }
    let mut profile = cfg;
    profile["cutover"].as_object_mut().unwrap().remove("staged");
    validate(&profile).unwrap();
    profile["cutover"]["roles"]
        .as_object_mut()
        .unwrap()
        .remove("lines");
    assert!(validate(&profile).is_err());
}

#[test]
fn serials_and_inventory_values_must_reconcile_to_inventory_accounts() {
    let mut cfg = ledger();
    cfg["opening_stock"] =
        json!({"entity":"stock","valuation":"ledger","value_accounts":{"2":[4]}});
    cfg["entities"]["stock"] = json!({"disposition":"archive","modes":["opening"]});
    let row = json!({"product":1,"location":3,"unit":1,"tracking":"serial","lot":33,"quantity":"1","value":"9007199254740993.01"});
    cfg["cutover"]["staged"]["2"]["rows"]["stock"] = json!([row]);
    validate(&cfg).unwrap();
    cfg["opening_stock"]["value_accounts"]["2"] = json!([8]);
    assert!(validate(&cfg).is_err());
    cfg["opening_stock"]["value_accounts"]["2"] = json!([4]);
    let mut other = row.clone();
    other["location"] = json!(42);
    other["value"] = json!(0);
    cfg["cutover"]["staged"]["2"]["rows"]["stock"] = json!([row, other]);
    assert!(validate(&cfg).is_err());
}

fn invoices() -> Value {
    let spec = json!({"disposition":"archive","modes":["native"]});
    json!({
        "companies":[{"source":1,"target":2,"mode":"native","cutoff":"2026-06-30"}],
        "entities":{"h":spec,"l":spec,"p":spec},
        "cutover":{"native_documents":{"headers":"h","lines":"l","payments":"p"},
            "staged":{"2":{
                "currency":1,"scale":4,"rounding":"0.01",
                "taxes":{"4":{"company_id":2,"amount_type":"percent","amount":11,"price_include":false,"include_base_amount":false,"type_tax_use":"sale"}},
                "rows":{
                    "h":[{"document":"A","kind":"out_invoice","state":"posted","currency":1,"reference":"Contoh","journal":1,"partner":3,
                        "date":"2026-06-01","due":"2026-06-01","accounting_date":"2026-06-01",
                        "subtotal":"90","tax":"9.90","total":"99.90","residual":"59.90"}],
                    "l":[{"id":1,"document":"A","label":"Service","quantity":2,"unit_price":50,"discount":10,"account":3,"tax_id":4,"vat_rate":11,"subtotal":"90","tax":"9.90"}],
                    "p":[{"payment":"Pay1","document":"A","journal":2,"date":"2026-06-20","amount":"40"}]
                }
            }}
        }
    })
}

#[test]
fn singleton_catalog_includes_archived_variants_and_rejects_orphans() {
    let mut cfg = json!({
        "companies":[{"target":1,"mode":"opening","cutoff":"2025-12-31"}],
        "entities":{"templates":{},"children":{},"orders":{}},
        "opening_trade":{"evidence":"orders"},
        "cutover":{
            "simple_catalog":"templates","simple_catalog_variants":"children",
            "staged":{"1":{"scale":2,"currency":1,"rows":{
                "orders":[{"kind":"sale","currency":"1","to_invoice":"2","to_fulfil":"2.00"}],
                "templates":[{"id":1,"variants":"0"}],"children":[{"template":"1","active":false}]
            }}}
        }
    });
    validate(&cfg).unwrap();
    for (path, value) in [
        ("/orders/0/currency", json!(2)),
        ("/orders/0/to_fulfil", json!("1")),
        ("/children/0/active", json!(true)),
        ("/children/0/active", Value::Null),
        ("/children/0/template", json!(2)),
        ("/templates", json!([])),
    ] {
        let mut bad = cfg.clone();
        *bad["cutover"]["staged"]["1"]["rows"]
            .pointer_mut(path)
            .unwrap() = value;
        assert!(validate(&bad).is_err());
    }
    cfg["cutover"]["staged"]["1"]["rows"]["children"]
        .as_array_mut()
        .unwrap()
        .push(json!({"template":1,"active":false}));
    assert!(validate(&cfg).is_err());
}

#[test]
fn check_domestic_documents_tax_direction_and_allocations() {
    let mut cfg = invoices();
    for kind in ["out_invoice", "in_invoice", "out_receipt", "in_receipt"] {
        let data = &mut cfg["cutover"]["staged"]["2"];
        data["taxes"]["4"]["type_tax_use"] = json!(if kind.starts_with("out") {
            "sale"
        } else {
            "purchase"
        });
        data["rows"]["h"][0]["kind"] = json!(kind);
        validate(&cfg).unwrap();
    }
    for (path, val) in [
        ("/rows/h/0/currency", json!(2)),
        ("/rows/h/0/kind", json!("out_refund")),
        ("/rows/h/0/due", json!("2026-06-02")),
        ("/rows/h/0/residual", json!("59.89")),
        ("/rows/l/0/account", json!(false)),
        ("/rows/l/0/document", json!("other")),
        ("/rows/l/0/discount", json!(101)),
        ("/rows/l/0/tax_id", Value::Null),
        ("/rows/l/0/quantity", json!("1.999")),
        ("/rows/l/0/label", json!("")),
        ("/taxes/4/price_include", json!(true)),
        ("/taxes/4/company_id", json!(3)),
        ("/taxes/4/type_tax_use", json!("sale")),
        ("/taxes/4/amount", json!("10.99")),
        ("/rows/p/0/date", json!("2026-07-01")),
        ("/rows/p/0/amount", json!("100")),
        ("/rows/p/0/journal", json!(0)),
        ("/rounding", json!("0")),
    ] {
        let mut bad = cfg.clone();
        *bad["cutover"]["staged"]["2"].pointer_mut(path).unwrap() = val;
        assert!(validate(&bad).is_err(), "Expected failure for {path}");
    }
}

#[test]
fn currency_step_rounds_half_up_and_shared_payments_stop() {
    let mut cfg = invoices();
    let data = &mut cfg["cutover"]["staged"]["2"];
    data["rounding"] = json!("0.05");
    let line = &mut data["rows"]["l"][0];
    line["quantity"] = json!(1);
    line["unit_price"] = json!("89.975");
    line["discount"] = json!(0);
    validate(&cfg).unwrap();
    let payments = &mut cfg["cutover"]["staged"]["2"]["rows"]["p"];
    let mut p = payments[0].clone();
    p["amount"] = json!(20);
    *payments = json!([p, p]);
    assert!(validate(&cfg).is_err());
}
