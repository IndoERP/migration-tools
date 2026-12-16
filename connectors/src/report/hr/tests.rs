use super::*;
use crate::report;
fn packet() -> Value {
    report::parse(include_bytes!("../../../../examples/delivery/hr.json")).unwrap()
}

fn staged() -> Value {
    let mut data = packet();
    data.as_object_mut().unwrap().remove("after");
    data["checkpoint"]["pending"] = json!([]);
    data
}

#[test]
fn checks_signature_and_recovers_receipts_without_repeating_a_link() {
    let mut data = packet();
    assert_eq!(
        report::check(&data).unwrap(),
        "Directory links 3 · Matched 2 · Verified 1 · Batches 1"
    );
    let p = plan(&data).unwrap();
    assert!(p.verified);
    assert_eq!(
        p.batches[0].rows,
        [["sample.employee2", "sample.employee1"]]
    );
    assert_eq!(p.receipts.len(), 6);
    let receipts = p
        .receipts
        .iter()
        .map(|r| json!({"xid":r.xid,"field":r.field,"target":r.target}))
        .collect::<Vec<_>>();
    data["checkpoint"]["employee_link_receipts"] = json!(receipts);
    data["checkpoint"]["pending"] = json!([]);
    data["before"] = data.as_object_mut().unwrap().remove("after").unwrap();
    for op in ["resume", "reconcile", "apply"] {
        data["operation"] = json!(op);
        let p = plan(&data).unwrap();
        assert!(p.verified && p.batches.is_empty());
    }
    data["before"]["employees"][1]["parent_id"] = json!(false);
    assert!(plan(&data).is_err());
}

#[test]
fn validates_scope_graph_metadata_and_shared_managers() {
    for (path, bad) in [
        ("/companies/0/target", json!(2)),
        ("/employee_directory/employees", json!("teams")),
        ("/entities/jobs/key", json!(["id", "name"])),
        ("/entities/teams/fields", json!({"manager_id/id":"manager"})),
        ("/fields/hr.department/manager_id/relation", json!("hr.job")),
        ("/fields/hr.employee/parent_id/readonly", json!(true)),
        ("/cutover/staged/1/rows/teams/0/manager_id", json!(11)),
        ("/cutover/staged/1/rows/teams/0/parent_id", json!(2)),
        ("/cutover/staged/1/rows/people/0/parent_id", json!(12)),
        ("/cutover/staged/1/rows/people/1/parent_id", json!(99)),
        (
            "/cutover/staged/1/rows/people/1/parent_id",
            json!([11, false]),
        ),
        (
            "/cutover/staged/1/rows/people/1/xid",
            json!("sample.employee1"),
        ),
        ("/before/employees/1/id", json!(40)),
        ("/before/employees/1/company_id", json!(2)),
        ("/before/employees_complete", json!(false)),
        ("/before/departments/0/company_id", json!(1)),
    ] {
        let mut data = packet();
        *data.pointer_mut(path).unwrap() = bad;
        assert!(plan(&data).is_err(), "{path}");
    }
}

#[test]
fn rejects_wrong_receipts_and_incomplete_readback() {
    for (path, bad) in [
        ("/checkpoint/namespace", json!("other")),
        ("/checkpoint/employee_link_receipts/0/target", Value::Null),
        ("/checkpoint/pending/0", json!("changed")),
        ("/before/departments/1/parent_id", json!(false)),
        ("/before/employees/1/parent_id", json!(42)),
        ("/after/target_generation", json!("new")),
        ("/after/employees/1/parent_id", json!(false)),
        ("/after/departments/1/manager_id", json!(42)),
        ("/after/deliveries/0/ids", json!([41])),
        ("/after/deliveries/0/signature", json!("changed")),
    ] {
        let mut data = packet();
        *data.pointer_mut(path).unwrap() = bad;
        assert!(plan(&data).is_err(), "{path}");
    }
    let mut data = packet();
    data.as_object_mut().unwrap().remove("after");
    assert!(plan(&data).is_err());
}

#[test]
fn email_opt_in_never_maps_an_unidentified_employee() {
    let mut data = staged();
    data["cutover"]["staged"]["1"]["rows"]["people"][1]["work_email"] =
        json!(" LEAD@erpforall.example.id ");
    assert!(plan(&data).is_err());
    data["employee_directory"]["allow_shared_work_emails"] = json!(true);
    data["before"]["employees"][1]["work_email"] = json!("lead@erpforall.example.id");
    assert!(plan(&data).is_ok());
    data["before"]["employees"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":43,"company_id":1,"work_email":"Lead@erpforall.example.id"}));
    assert_eq!(check(&data).unwrap_err(), EMAIL);
}

#[test]
fn preview_handles_missing_owners_and_reconcile_rejects_incomplete_data() {
    let mut data = staged();
    data["operation"] = json!("reconcile");
    assert!(plan(&data).is_err());
    data["operation"] = json!("apply");
    assert!(!plan(&data).unwrap().verified);
    data["before"]["employees"].as_array_mut().unwrap().pop();
    assert!(plan(&data).is_err());
    data["operation"] = json!("dry-run");
    let p = plan(&data).unwrap();
    assert!(!p.verified);
    assert_eq!(p.batches.len(), 1);
}

#[test]
fn groups_by_two_hundred_owners_before_filtering_pending_rows() {
    let mut data = staged();
    data["operation"] = json!("dry-run");
    for i in 0..200 {
        data["cutover"]["staged"]["1"]["rows"]["people"].as_array_mut().unwrap()
            .push(json!({"id":100+i,"xid":format!("sample.extra{i:03}"),"company_id/.id":1,"parent_id":11}));
    }
    let p = plan(&data).unwrap();
    assert_eq!(p.batches.len(), 2);
    assert_eq!(p.batches[0].rows.len(), 199);
    assert_eq!(p.batches[1].rows.len(), 2);
}
