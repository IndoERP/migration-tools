use super::*;

fn fixture() -> Value {
    json!({
        "kind":"issued_recognition","target_company":8,"target_generation":"demo-test-1",
        "schedule":{"schedule_ref":"example.schedule","schedule_id":3,"state":"open","basis":"-100.00",
            "remaining":"-60","nominal_periods":7,"debit_account":11,"credit_account":12},
        "periods":[
            {"move_ref":"example.first","move_id":14,"date":"2024-01-15","amount":"40","posted":true},
            {"move_ref":"example.next","move_id":15,"date":"2024-04-30","amount":"60","posted":false}
        ],
        "origin_items":{"example.line":16},
        "before":{
            "bindings":{"account.recurring.entry":{"example.schedule":3},
                        "account.move":{"example.first":14,"example.next":15},"account.move.line":{"example.line":16}},
            "entry":{"id":3,"company_id":8,"currency_id":4,"journal_id":13,"state":"running",
                "posted_periods":1,"last_move_id":14,"next_date":"2024-04-30",
                "issued_period_ids":[52,51],"issued_origin_ids":[16],
                "issued_schedule":{"schedule":"example.schedule","original_state":"open","original_posted":1,
                    "nominal_periods":7,"signed_basis":"-100","signed_remaining":"-60.00","issued_debit":11,"issued_credit":12,
                    "moves":["example.first","example.next"],"dates":["2024-01-15","2024-04-30"],
                    "amounts":["40.00","60"],"origins":["example.line"]}
            },
            "periods":[
                {"id":52,"entry_id":3,"sequence":2,"move_id":15,"date":"2024-04-30","amount":"60","original_posted":false},
                {"id":51,"entry_id":3,"sequence":1,"move_id":14,"date":"2024-01-15","amount":"40","original_posted":true}
            ],
            "moves":[
                {"id":14,"company_id":8,"currency_id":4,"journal_id":13,"date":"2024-01-15","move_type":"entry","state":"posted"},
                {"id":15,"company_id":8,"currency_id":4,"journal_id":13,"date":"2024-04-30","move_type":"entry","state":"draft"}
            ]
        }
    })
}

fn unbound(data: &mut Value) {
    let snapshot = &mut data["before"];
    snapshot["entry"]["issued_schedule"] = Value::Null;
    snapshot["entry"]["issued_period_ids"] = json!([]);
    snapshot["entry"]["issued_origin_ids"] = json!([]);
    snapshot["periods"] = json!([]);
}

fn advance(snapshot: &mut Value) {
    let entry = &mut snapshot["entry"];
    entry["state"] = json!("done");
    entry["next_date"] = Value::Null;
    entry["posted_periods"] = json!(2);
    entry["last_move_id"] = json!(15);
    snapshot["moves"][1]["state"] = json!("posted");
}

#[test]
fn mapped_proposal_and_matching_readback_share_a_stable_checkpoint() {
    let mut d = fixture();
    let saved = d["before"].clone();
    unbound(&mut d);
    let proposal = plan(&d).unwrap();
    assert_eq!(proposal.decision, Decision::Planned);
    assert_eq!(proposal.action, "action_adopt_issued_schedule");
    assert_eq!(proposal.body["posted_count"], 1);
    assert_eq!(proposal.body["amounts"], json!(["40", "60"]));
    assert_eq!(proposal.body["nominal_periods"], 7);
    d["checkpoint"] = json!({"plan_sha256":proposal.plan_sha256,"state":"attempted"});
    assert!(plan(&d).is_err());
    d["after"] = saved;
    let result = plan(&d).unwrap();
    assert_eq!(result.decision, Decision::Verified);
    d["checkpoint"] = json!({"plan_sha256":result.plan_sha256,"receipt_sha256":result.receipt_sha256,"state":"verified"});
    d["before"] = d["after"].clone();
    advance(&mut d["after"]);
    assert_eq!(plan(&d).unwrap().decision, Decision::Existing);
    d["target_generation"] = json!("changed");
    assert!(plan(&d).is_err());
    d["target_generation"] = json!("demo-test-1");
    d["checkpoint"]["receipt_sha256"] = json!("changed");
    assert!(plan(&d).is_err());
}

#[test]
fn valid_later_posting_preserves_original_evidence_and_rejects_regression() {
    let mut d = fixture();
    let initial = plan(&d).unwrap();
    d["after"] = d["before"].clone();
    advance(&mut d["after"]);
    let progressed = plan(&d).unwrap();
    assert_eq!(progressed.receipt_sha256, initial.receipt_sha256);
    assert_eq!(progressed.plan_sha256, initial.plan_sha256);
    assert_eq!(progressed.body["posted_count"], 1);
    d["after"]["entry"]["issued_period_ids"] = json!([51, 99]);
    d["after"]["periods"][0]["id"] = json!(99);
    assert!(check(&d).is_err());
    let mut d = fixture();
    d["after"] = d["before"].clone();
    advance(&mut d["before"]);
    assert!(check(&d).is_err());
}

#[test]
fn exact_fractional_carry_survives_the_entire_supported_decimal_range() {
    let mut d = fixture();
    unbound(&mut d);
    d["schedule"]["basis"] = json!("10000000000000000000000000001.00");
    d["schedule"]["remaining"] = json!("1e-28");
    d["periods"][0]["amount"] = json!("10000000000000000000000000000.9999999999999999999999999999");
    d["periods"][1]["amount"] = json!("1e-28");
    assert!(plan(&d).is_ok());
    d["periods"][1]["amount"] = json!("2e-28");
    assert!(plan(&d).is_err());
    d["periods"][1]["amount"] = json!("1e-29");
    assert!(plan(&d).is_err());
}

#[test]
fn posting_order_and_signed_basis_are_checked_before_any_readback() {
    for (path, value) in [
        ("/schedule/basis", json!("-99")),
        ("/schedule/remaining", json!("60")),
        ("/schedule/nominal_periods", json!(1001)),
        ("/schedule/state", json!("closed")),
        ("/schedule/debit_account", json!(12)),
        ("/periods/1/move_ref", json!("example.first")),
        ("/periods/1/move_id", json!(14)),
        ("/periods/1/date", json!("2024-01-15")),
        ("/periods/1/date", json!("2024-02-31")),
        ("/periods/1/amount", json!("0")),
        ("/periods/0/posted", json!(1)),
        ("/origin_items", json!({"example.a":1,"example.b":1})),
    ] {
        let mut d = fixture();
        *d.pointer_mut(path).unwrap() = value;
        assert!(prepare(&d).is_err(), "{path}");
    }
    let mut d = fixture();
    d["periods"][0]["posted"] = json!(false);
    d["periods"][1]["posted"] = json!(true);
    d["schedule"]["remaining"] = json!("-40");
    assert!(prepare(&d).is_err());
}

#[test]
fn verifies_aliases_period_membership_journal_owner_and_current_cursor() {
    for (path, value) in [
        ("/bindings/account.move/example.first", json!(17)),
        ("/entry/company_id", json!(9)),
        ("/entry/posted_periods", json!(0)),
        ("/entry/last_move_id", json!(15)),
        ("/entry/next_date", json!("2024-05-01")),
        ("/entry/issued_period_ids", json!([51, 51])),
        ("/entry/issued_origin_ids", json!([])),
        ("/entry/issued_schedule/signed_basis", json!("100")),
        ("/entry/issued_schedule/original_posted", json!(2)),
        ("/entry/issued_schedule/amounts", json!(["40"])),
        ("/periods/0/sequence", json!(1)),
        ("/periods/1/amount", json!("40.01")),
        ("/periods/0/entry_id", json!(2)),
        ("/periods/1/original_posted", json!(false)),
        ("/moves/0/journal_id", json!(7)),
        ("/moves/1/state", json!("posted")),
        ("/moves/0/currency_id", json!(6)),
        ("/moves/0/move_type", json!("out_invoice")),
    ] {
        let mut d = fixture();
        *d["before"].pointer_mut(path).unwrap() = value;
        assert!(check(&d).is_err(), "{path}");
    }
}

#[test]
fn disabled_schedules_cannot_advance_and_closed_schedules_need_all_periods_posted() {
    let mut d = fixture();
    d["schedule"]["state"] = json!("disabled");
    d["before"]["entry"]["issued_schedule"]["original_state"] = json!("disabled");
    d["before"]["entry"]["state"] = json!("disabled");
    d["before"]["entry"]["next_date"] = Value::Null;
    assert!(check(&d).is_ok());
    advance(&mut d["before"]);
    d["before"]["entry"]["state"] = json!("disabled");
    assert!(check(&d).is_err());
    let mut d = fixture();
    d["schedule"]["state"] = json!("closed");
    d["schedule"]["remaining"] = json!("0");
    d["periods"][1]["posted"] = json!(true);
    advance(&mut d["before"]);
    let evidence = &mut d["before"]["entry"]["issued_schedule"];
    evidence["original_state"] = json!("closed");
    evidence["original_posted"] = json!(2);
    evidence["signed_remaining"] = json!("0");
    d["before"]["periods"][0]["original_posted"] = json!(true);
    assert!(check(&d).is_ok());
}

#[test]
fn batch_rejects_duplicate_or_foreign_schedules_without_echoing_identifiers() {
    let d = fixture();
    let mut batch = json!({"kind":"issued_recognition","target_company":8,"target_generation":"demo-test-1","schedules":[d]});
    assert_eq!(
        check(&batch).unwrap(),
        "Schedules 1 · Periods 2 · Plans 0 · Verified 0 · Existing 1"
    );
    batch["schedules"].as_array_mut().unwrap().push(d);
    assert!(!check(&batch).unwrap_err().contains("example"));
    batch["schedules"].as_array_mut().unwrap().pop();
    batch["target_company"] = json!(9);
    assert!(check(&batch).is_err());
    batch["target_company"] = json!(8);
    batch["checkpoint"] = json!({"state":"attempted"});
    assert!(check(&batch).is_err());
    assert!(plan(&batch).is_err());
}
