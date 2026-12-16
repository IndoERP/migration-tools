use super::*;

fn allocations(restore: bool) -> Request {
    let mut req = request(if restore {
        "restore-open-allocations"
    } else {
        "verify-open-allocations"
    });
    req.entity = "account.partial.reconcile".into();
    req.body = serde_json::from_str(include_str!(
        "../../../../examples/delivery/original-allocations.json"
    ))
    .unwrap();
    if restore {
        req.body.as_object_mut().unwrap().remove("after");
        req.allow_write = true;
    }
    req
}

fn aliases() -> Value {
    json!([{"name":"debit","model":"account.move.line","res_id":11},
           {"name":"credit","model":"account.move.line","res_id":12}])
}

#[test]
fn partial_recovery_verifies_live_bindings_and_never_writes_to_check_a_receipt() {
    let check = allocations(false);
    let row = check.body["after"]["records"]["23"].clone();
    let (result, posts) = run(check, vec![(200, aliases()), (200, json!([row]))]);
    assert_eq!(result.unwrap(), json!({"demo.partial":23}));
    assert!(posts.iter().all(|post| post.key.is_none()));
    let (result, posts) = run(
        allocations(true),
        vec![(200, aliases()), (200, json!([23])), (200, json!([row]))],
    );
    assert_eq!(result.unwrap(), json!({"demo.partial":23}));
    assert_eq!(
        posts[1].path,
        "account.partial.reconcile/action_restore_open_allocations"
    );
    assert!(posts[1].key.is_some());
    assert_eq!(posts[1].body()["allocations"][0]["amount"], "145.00");
    assert_eq!(posts[2].path, "account.partial.reconcile/read");
}

#[test]
fn partial_restore_stops_on_stale_bindings_or_unconfirmed_rpc() {
    let mut req = allocations(true);
    req.allow_write = false;
    assert!(invoke(&req).unwrap_err().contains("approved"));
    let mut stale = aliases();
    stale[0]["res_id"] = json!(99);
    let (result, posts) = run(allocations(true), vec![(200, stale)]);
    assert!(result.is_err());
    assert_eq!(posts.len(), 1);
    let (result, posts) = run(allocations(true), vec![(200, aliases()), (0, Value::Null)]);
    assert!(result.is_err());
    assert_eq!(posts.len(), 2);
}

const ALIAS: &str = "__import__.archived_party_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
fn party(restore: bool) -> Request {
    let mut req = request(if restore {
        "restore-private-counterparty"
    } else {
        "verify-private-counterparty"
    });
    req.body = json!({"external_id":ALIAS});
    req.allow_write = restore;
    req
}
fn meta() -> Value {
    json!({"type":{"selection":[["archived_private","Archived"]]}})
}
fn identity() -> Value {
    json!([{"name":ALIAS.split_once('.').unwrap().1,"model":"res.partner","res_id":105}])
}
fn archived() -> Value {
    json!([{"id":105,"name":"Private archived party","type":"archived_private","active":false,
    "company_id":4,"parent_id":false,"ref":false,"email":false,"phone":false,"vat":false,
    "street":false,"street2":false,"city":false,"zip":false,"website":false,"user_ids":[]}])
}
#[test]
fn archived_party_restore_resolves_id_and_rechecks_privacy_after_load() {
    let (result, posts) = run(
        party(true),
        vec![
            (200, meta()),
            (200, json!([])),
            (200, json!({"ids":[105]})),
            (200, identity()),
            (200, archived()),
        ],
    );
    assert_eq!(result.unwrap(), 105);
    assert_eq!(posts[2].path, "res.partner/load");
    assert_eq!(posts[2].body()["data"][0][0], ALIAS);
    assert_eq!(
        posts[2].body()["fields"],
        json!(["id", "name", "type", "active", "company_id/.id"])
    );
    assert!(posts[2].key.is_some());
    let (result, posts) = run(
        party(true),
        vec![(200, meta()), (200, identity()), (200, archived())],
    );
    assert_eq!(result.unwrap(), 105);
    assert!(posts.iter().all(|p| p.key.is_none()));
}
#[test]
fn checking_absent_party_does_not_create_it_or_accept_personal_fields() {
    let (result, posts) = run(party(false), vec![(200, meta()), (200, json!([]))]);
    assert_eq!(result.unwrap(), Value::Null);
    assert_eq!(posts.len(), 2);
    let mut row = archived();
    row[0]["phone"] = json!("not empty");
    let (result, posts) = run(
        party(true),
        vec![(200, meta()), (200, identity()), (200, row)],
    );
    assert!(result.is_err());
    assert!(posts.iter().all(|post| post.key.is_none()));
}
