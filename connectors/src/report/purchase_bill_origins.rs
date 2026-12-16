//! Prepare a complete original vendor-bill allocation, or check the result of
//! an earlier delivery. No transport and no separate posting of installments.
use super::issued_installments::{self, Decision, Plan, alias, amount, checkpoint, digest, same};
use super::{Checked, positive};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

#[cfg(test)]
mod tests;

const INPUT: &str = "Check bill, item and purchase identities, quantities and layout origins.";
const OWNER: &str = "Check vendor bill scope, membership, external IDs and original quantities.";
const STOP: &str = "Review existing purchase links, posted membership and financial totals.";

fn id(value: &Value) -> Checked<usize> {
    positive(value).map_err(|_| INPUT)
}

fn members(values: &Value) -> Checked<BTreeSet<usize>> {
    let rows = values.as_array().ok_or(OWNER)?;
    let unique = rows.iter().map(id).collect::<Checked<BTreeSet<_>>>()?;
    if unique.len() != rows.len() {
        return Err(OWNER);
    }
    Ok(unique)
}

struct Source<'a> {
    bindings: Value,
    items: HashMap<usize, &'a Value>,
    body: Value,
    terms: Value,
}

fn bind(aliases: &mut Value, key: &str, target: usize) -> Checked<()> {
    if aliases.get(key).is_some() {
        return Err(INPUT);
    }
    aliases[key] = json!(target);
    Ok(())
}

fn source(data: &Value) -> Checked<Source<'_>> {
    let bill = alias(data["document_ref"].as_str().ok_or(INPUT)?)?;
    let document = id(&data["document_id"])?;
    let rows = data["items"].as_array().ok_or(INPUT)?;
    let mut bindings = json!({
        "account.move":{(bill):document}, "account.move.line":{}, "purchase.order.line":{}
    });
    let mut items = HashMap::with_capacity(rows.len());
    let mut purchase_ids = HashSet::new();
    let mut refs = Vec::with_capacity(rows.len());
    let mut origins = Vec::with_capacity(rows.len());
    let mut quantities = Vec::with_capacity(rows.len());
    for row in rows {
        let target = id(&row["target_id"])?;
        let name = alias(row["external_id"].as_str().ok_or(INPUT)?)?;
        bind(&mut bindings["account.move.line"], name, target)?;
        if items.insert(target, row).is_some() {
            return Err(INPUT);
        }
        let quantity = amount(&row["quantity"], true)?;
        let origin = if row["purchase_ref"].is_null() && row["purchase_id"].is_null() {
            ""
        } else {
            let key = alias(row["purchase_ref"].as_str().ok_or(INPUT)?)?;
            let purchase = id(&row["purchase_id"])?;
            if !purchase_ids.insert(purchase) {
                return Err(INPUT);
            }
            bind(&mut bindings["purchase.order.line"], key, purchase)?;
            key
        };
        match row
            .get("display_type")
            .map_or(Some("product"), Value::as_str)
        {
            Some("product")
                if origin.is_empty() || (quantity != "0" && !quantity.starts_with('-')) => {}
            Some("line_section" | "line_note") if !origin.is_empty() && quantity == "0" => {}
            _ => return Err(INPUT),
        }
        refs.push(name);
        origins.push(origin);
        quantities.push(quantity);
    }
    if purchase_ids.is_empty() {
        return Err(INPUT);
    }
    let mut terms = json!({});
    if let Some(schedule) = data.get("installments") {
        let schedule = schedule
            .as_array()
            .filter(|v| v.len() <= 200)
            .ok_or(INPUT)?;
        for line in schedule {
            let key = alias(line["external_id"].as_str().ok_or(INPUT)?)?;
            let target = id(&line["target_id"])?;
            if items.contains_key(&target) {
                return Err(INPUT);
            }
            bind(&mut bindings["account.move.line"], key, target)?;
            terms[key] = json!(target);
        }
    }
    let body = json!({"ids":[document], "document_ref":bill, "item_refs":refs,
        "purchase_line_refs":origins, "quantities":quantities});
    Ok(Source {
        bindings,
        items,
        body,
        terms,
    })
}

struct Snapshot {
    members: BTreeSet<usize>,
    invoices: BTreeSet<usize>,
    origins: BTreeMap<usize, Option<usize>>,
    complete: bool,
}

// An unrelated note can be on the document without being a purchase item.
// Every product and every explicitly selected layout must be accounted for.
fn observe(
    data: &Value,
    source: &Source<'_>,
    snapshot: &Value,
    scheduled: bool,
) -> Checked<Snapshot> {
    let doc = &snapshot["document"];
    let draft = doc["state"] == "draft";
    if snapshot["bindings"] != source.bindings
        || doc["id"] != data["document_id"]
        || doc["company_id"] != data["company"]
        || doc["move_type"] != "in_invoice"
        || doc["currency_id"] != data["currency_id"]
        || !(doc["state"] == "posted" || scheduled && draft)
    {
        return Err(OWNER);
    }
    let all = members(&doc["line_ids"])?;
    let invoices = members(&doc["invoice_line_ids"])?;
    let mut seen = HashSet::with_capacity(all.len());
    let mut origins = BTreeMap::new();
    let mut linked = 0;
    for line in snapshot["lines"].as_array().ok_or(OWNER)? {
        let target = id(&line["id"])?;
        let kind = line["display_type"].as_str().ok_or(OWNER)?;
        if !all.contains(&target)
            || !seen.insert(target)
            || line["company_id"] != data["company"]
            || line["move_id"] != doc["id"]
            || invoices.contains(&target)
                != matches!(kind, "product" | "line_section" | "line_note")
        {
            return Err(OWNER);
        }
        let Some(row) = source.items.get(&target) else {
            if !matches!(kind, "tax" | "payment_term" | "line_section" | "line_note") {
                return Err(OWNER);
            }
            continue;
        };
        if kind != row["display_type"].as_str().unwrap_or("product") {
            return Err(OWNER);
        }
        same(&line["quantity"], &amount(&row["quantity"], true)?)?;
        let current = line.get("purchase_source_line_id").ok_or(OWNER)?;
        if !current.is_null() && current != false {
            if current != &row["purchase_id"] {
                return Err(STOP);
            }
            linked += 1;
            origins.insert(target, Some(id(current)?));
        } else {
            origins.insert(target, None);
        }
    }
    if seen.len() != all.len() || !invoices.is_subset(&all) || origins.len() != source.items.len() {
        return Err(OWNER);
    }
    let complete = linked
        == source.bindings["purchase.order.line"]
            .as_object()
            .ok_or(INPUT)?
            .len();
    if (linked != 0 && (!complete || draft)) || (scheduled && !draft && !complete) {
        return Err(STOP);
    }
    Ok(Snapshot {
        members: all,
        invoices,
        origins,
        complete,
    })
}

// The installment planner checks exactly the settlement aliases. Both full
// snapshots must have passed the combined binding check before projection.
fn installments(data: &Value, terms: &Value) -> Checked<Plan> {
    let mut request = json!({
        "kind":"issued_installments", "target_generation":data["target_generation"],
        "company":data["company"], "currency_id":data["currency_id"],
        "document_id":data["document_id"], "document_ref":data["document_ref"],
        "due":data["due"], "installments":data["installments"]
    });
    for key in ["before", "after"] {
        if let Some(snapshot) = data.get(key) {
            request[key] = json!({
                "document": snapshot["document"], "lines": snapshot["lines"],
                "bindings":{"account.move":snapshot["bindings"]["account.move"],"account.move.line":terms}
            });
        }
    }
    issued_installments::plan(&request)
}

/// Prepare one action only. A matching allocation is already complete. Any
/// earlier attempt needs a complete read-back, never a second write plan.
pub fn plan(data: &Value) -> Result<Plan, &'static str> {
    if data["kind"] != "purchase_bill_origins"
        || data["target_generation"]
            .as_str()
            .is_none_or(|s| s.trim().is_empty())
        || data.get("issued_due").is_some()
        || data.get("ledger_party").is_some()
        || data.get("commercial_parent").is_some()
    {
        return Err(INPUT);
    }
    let company = id(&data["company"])?;
    id(&data["currency_id"])?;
    let mut source = source(data)?;
    let scheduled =
        !data["due"].is_null() || source.terms.as_object().is_some_and(|m| !m.is_empty());
    let before = observe(data, &source, &data["before"], scheduled)?;
    let total = amount(&data["before"]["document"]["amount_total"], false)?;
    let (decision, origins) = if let Some(after) = data.get("after") {
        let observed = observe(data, &source, after, scheduled)?;
        if !observed.complete
            || observed.members != before.members
            || observed.invoices != before.invoices
        {
            return Err(STOP);
        }
        same(&after["document"]["amount_total"], &total)?;
        (
            if before.complete {
                Decision::Existing
            } else {
                Decision::Verified
            },
            observed.origins,
        )
    } else if before.complete {
        (Decision::Existing, before.origins)
    } else {
        (Decision::Planned, before.origins)
    };
    let (action, schedule_receipt) = if scheduled {
        let schedule = installments(data, &source.terms)?;
        if schedule.decision != decision {
            return Err(STOP);
        }
        let Value::Object(fields) = schedule.body else {
            return Err(INPUT);
        };
        source.body.as_object_mut().ok_or(INPUT)?.extend(fields);
        ("action_post_issued_purchase_items", schedule.receipt_sha256)
    } else {
        ("action_adopt_issued_purchase_items", None)
    };
    let total = if total.contains('.') {
        total.trim_end_matches('0').trim_end_matches('.')
    } else {
        &total
    };
    let plan_sha256 = digest(json!([
        "purchase-bill-origins-v1",
        data["target_generation"],
        company,
        data["currency_id"],
        action,
        source.body,
        source.bindings,
        data["items"],
        before.members,
        before.invoices,
        total
    ]))?;
    let receipt_sha256 = if decision == Decision::Planned {
        None
    } else {
        Some(digest(json!([
            "posted-purchase-origins-v1",
            plan_sha256,
            origins,
            schedule_receipt
        ]))?)
    };
    checkpoint(data, &plan_sha256, receipt_sha256.as_deref())?;
    Ok(Plan {
        company,
        action,
        body: source.body,
        decision,
        plan_sha256,
        receipt_sha256,
    })
}

pub(super) fn check(data: &Value) -> Result<String, String> {
    let p = plan(data)?;
    let status = match p.decision {
        Decision::Planned => "Plan only",
        Decision::Verified => "Read-back verified",
        Decision::Existing => "Existing links verified",
    };
    let items = p.body["purchase_line_refs"].as_array().ok_or(INPUT)?;
    let links = items.iter().filter(|r| *r != "").count();
    let terms = p.body["line_refs"].as_array().map_or(0, Vec::len);
    Ok(format!(
        "{status} · Bills 1 · Items {} · Purchase links {links} · Installments {terms}",
        items.len()
    ))
}
