//! Resolve deferred directory links after loading department, job and employee records.
//! Snapshots are local. A plan cannot send a request or update a checkpoint.
use super::Checked;
use super::issued_installments::{alias, digest};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

#[cfg(test)]
mod tests;

const PROFILE: &str =
    "Check the staged directory, company scope, parent graph and writable relation metadata.";
const TARGET: &str =
    "Check the directory identities, company ownership and ordered employee snapshot.";
const EMAIL: &str = "An existing work address does not identify a mapped employee.";
const LINK: &str = "A destination link is missing or differs from the original organization.";
const PROOF: &str = "Check the directory checkpoint, delivery identities and post-write links.";

pub struct Batch<'a> {
    pub model: &'static str,
    pub field: &'static str,
    pub rows: Vec<[&'a str; 2]>,
    pub signature: String,
}

pub struct Receipt<'a> {
    pub xid: &'a str,
    pub field: &'static str,
    pub target: Option<&'a str>,
}

pub struct Plan<'a> {
    pub company: u64,
    pub references: usize,
    /// Original load order. If verified, never submit these rows again.
    pub batches: Vec<Batch<'a>>,
    /// Expected link receipts, including empty links. Persist only after verification.
    pub receipts: Vec<Receipt<'a>>,
    pub verified: bool,
}

fn rows(v: &Value) -> Checked<&[Value]> {
    v.as_array().map(Vec::as_slice).ok_or(PROFILE)
}

fn scalar(v: &Value) -> Checked<&Value> {
    match v {
        Value::Array(pair) if pair.len() == 2 && pair[1].is_string() => Ok(&pair[0]),
        Value::Array(_) => Err(PROFILE),
        _ => Ok(v),
    }
}

fn key(v: &Value) -> Checked<Option<&str>> {
    match scalar(v)? {
        Value::Null | Value::Bool(false) => Ok(None),
        Value::String(s) if s.is_empty() => Ok(None),
        Value::String(s) if !s.trim().is_empty() => Ok(Some(s)),
        Value::Number(n) if n.as_u64().is_some_and(|i| i > 0) => Ok(Some(n.as_str())),
        _ => Err(PROFILE),
    }
}

fn id(v: &Value) -> Checked<u64> {
    v.as_u64().filter(|n| *n > 0).ok_or(TARGET)
}

fn relation(v: &Value) -> Checked<Option<u64>> {
    match scalar(v)? {
        Value::Null | Value::Bool(false) => Ok(None),
        v => id(v).map(Some),
    }
}

fn email(v: &Value) -> Checked<String> {
    match v {
        Value::Null | Value::Bool(false) => Ok(String::new()),
        Value::String(s) => Ok(s.trim().to_lowercase()),
        _ => Err(EMAIL),
    }
}

fn scoped(data: &Value, block: &Value) -> Checked<()> {
    if ["namespace", "company", "target_generation"]
        .iter()
        .any(|&k| data[k] != block[k])
    {
        return Err(PROOF);
    }
    Ok(())
}

struct Source<'a> {
    model: &'static str,
    ordered: Vec<(&'a str, &'a Value)>,
    keys: HashMap<&'a str, &'a str>,
}

impl<'a> Source<'a> {
    fn load(data: &'a Value, staged: &'a Value, role: &str, model: &'static str) -> Checked<Self> {
        let name = data["employee_directory"][role].as_str().ok_or(PROFILE)?;
        let batch = rows(&staged[name])?;
        let mut ordered = Vec::with_capacity(batch.len());
        let mut keys = HashMap::with_capacity(batch.len());
        for row in batch {
            let xid = alias(row["xid"].as_str().ok_or(PROFILE)?)?;
            let source_id = key(&row["id"])?.ok_or(PROFILE)?;
            if keys.insert(source_id, xid).is_some() {
                return Err(PROFILE);
            }
            let shared = row.get("company_id/.id").ok_or(PROFILE)? == "";
            if shared && role == "employees" {
                return Err(PROFILE);
            }
            match data["entities"][name]
                .get("scope")
                .and_then(Value::as_str)
                .unwrap_or("company")
            {
                "mixed" => (),
                "shared" if shared => (),
                "company" if !shared => (),
                _ => return Err(PROFILE),
            }
            ordered.push((xid, row));
        }
        ordered.sort_unstable_by_key(|&(xid, _)| xid);
        Ok(Self {
            model,
            ordered,
            keys,
        })
    }
}

type Index<'a> = HashMap<&'a str, &'a Value>;

fn snapshot<'a>(
    data: &Value,
    block: &'a Value,
    employees: &Source<'_>,
    departments: &Source<'_>,
) -> Checked<Index<'a>> {
    scoped(data, block)?;
    if block["employees_complete"] != true {
        return Err(TARGET);
    }
    let mut expected = HashMap::new();
    let mut addresses = HashSet::new();
    for source in [employees, departments] {
        for &(xid, row) in &source.ordered {
            if expected
                .insert(xid, (source.model, row["company_id/.id"] == "", row))
                .is_some()
            {
                return Err(PROFILE);
            }
            if source.model == "hr.employee" {
                let address = email(&row["work_email"])?;
                if !address.is_empty() {
                    addresses.insert(address);
                }
            }
        }
    }
    let mut result = HashMap::with_capacity(expected.len());
    for (name, source) in [("employees", employees), ("departments", departments)] {
        let mut last = 0;
        for row in rows(&block[name])? {
            let current = id(&row["id"])?;
            let shared = matches!(
                row.get("company_id"),
                Some(Value::Null | Value::Bool(false))
            );
            if current <= last
                || (!shared && row["company_id"] != data["company"])
                || (name == "employees" && shared)
            {
                return Err(TARGET);
            }
            last = current;
            let xid = match row.get("xid") {
                None | Some(Value::Null) => None,
                Some(v) => Some(v.as_str().ok_or(TARGET)?),
            };
            let mapped = xid.and_then(|x| expected.get(x).map(|v| (x, *v)));
            if let Some((x, (model, was_shared, _))) = mapped
                && (model != source.model
                    || shared != was_shared
                    || result.insert(x, row).is_some())
            {
                return Err(TARGET);
            }
            if name == "employees" {
                let address = email(row.get("work_email").ok_or(EMAIL)?)?;
                if addresses.contains(&address) {
                    let (_, (_, _, original)) = mapped.ok_or(EMAIL)?;
                    if address != email(&original["work_email"])? {
                        return Err(EMAIL);
                    }
                }
            }
        }
    }
    Ok(result)
}

fn lookup(index: &Index<'_>, xid: &str, field: &str) -> Checked<Option<u64>> {
    relation(index.get(xid).and_then(|r| r.get(field)).ok_or(LINK)?)
}

type Links<'a> = HashMap<(&'a str, &'a str), Option<&'a str>>;

fn checkpoint(data: &Value) -> Checked<Links<'_>> {
    let mut previous = HashMap::new();
    if let Some(cp) = data.get("checkpoint") {
        scoped(data, cp)?;
        for row in rows(&cp["employee_link_receipts"])? {
            let key = (
                row["xid"].as_str().ok_or(PROOF)?,
                row["field"].as_str().ok_or(PROOF)?,
            );
            let target = match row.get("target") {
                Some(Value::Null) => None,
                Some(Value::String(s)) => Some(s.as_str()),
                _ => return Err(PROOF),
            };
            if previous.insert(key, target).is_some() {
                return Err(PROOF);
            }
        }
    }
    Ok(previous)
}

/// Recompute the original 200-owner chunks and their exact legacy delivery signatures.
pub fn plan(data: &Value) -> Checked<Plan<'_>> {
    let company = id(&data["company"])?;
    if data["kind"] != "hr"
        || ["namespace", "target_generation"]
            .iter()
            .any(|&k| data[k].as_str().is_none_or(|s| s.trim().is_empty()))
        || rows(&data["companies"])?.len() != 1
        || data["companies"][0]["target"] != company
    {
        return Err(PROFILE);
    }
    let (preview, reconcile) = match data["operation"].as_str() {
        Some("dry-run") => (true, false),
        Some("apply" | "resume") => (false, false),
        Some("reconcile") => (false, true),
        _ => return Err(PROFILE),
    };
    crate::cutover::validate(data).map_err(|_| PROFILE)?;
    let staged = &data["cutover"]["staged"][company.to_string()]["rows"];
    let employees = Source::load(data, staged, "employees", "hr.employee")?;
    let departments = Source::load(data, staged, "departments", "hr.department")?;
    let before = snapshot(data, &data["before"], &employees, &departments)?;
    let after = data
        .get("after")
        .map(|a| snapshot(data, a, &employees, &departments))
        .transpose()?;
    if (preview || reconcile) && after.is_some() {
        return Err(PROOF);
    }
    let mut previous = checkpoint(data)?;
    let mut plan = Plan {
        company,
        references: 0,
        batches: vec![],
        receipts: vec![],
        verified: false,
    };
    for (owner, field, other) in [
        (&departments, "parent_id", &departments),
        (&employees, "parent_id", &employees),
        (&departments, "manager_id", &employees),
    ] {
        let model = owner.model;
        let info = &data["fields"][model][field];
        if info["type"] != "many2one"
            || info["relation"] != other.model
            || info["readonly"] != false
        {
            return Err(PROFILE);
        }
        for chunk in owner.ordered.chunks(200) {
            let mut pending = Vec::new();
            for &(xid, row) in chunk {
                let target = key(row.get(field).ok_or(PROFILE)?)?
                    .map(|k| other.keys.get(k).copied().ok_or(LINK))
                    .transpose()?;
                let prior = previous.remove(&(xid, field));
                if prior.is_some_and(|v| v != target) {
                    return Err(PROOF);
                }
                let desired = target
                    .and_then(|x| before.get(x))
                    .map(|r| id(&r["id"]))
                    .transpose()?;
                let actual = if before.contains_key(xid) {
                    lookup(&before, xid, field)?
                } else {
                    None
                };
                if (!preview || prior.is_some())
                    && (!before.contains_key(xid) || (target.is_some() && desired.is_none()))
                {
                    return Err(TARGET);
                }
                if actual != desired || (target.is_some() && desired.is_none()) {
                    if actual.is_some() || prior.is_some() || reconcile {
                        return Err(LINK);
                    }
                    pending.push([xid, target.ok_or(LINK)?]);
                }
                if let Some(latest) = &after
                    && (latest.get(xid).ok_or(PROOF)?["id"] != before[xid]["id"]
                        || lookup(latest, xid, field)? != desired)
                {
                    return Err(PROOF);
                }
                plan.references += usize::from(target.is_some());
                plan.receipts.push(Receipt { xid, field, target });
            }
            if !pending.is_empty() {
                let signature = digest(json!(["employee-directory", model, field, pending]))?;
                plan.batches.push(Batch {
                    model,
                    field,
                    rows: pending,
                    signature,
                });
            }
        }
    }
    if !previous.is_empty() {
        return Err(PROOF);
    }
    let signatures = plan
        .batches
        .iter()
        .map(|b| b.signature.as_str())
        .collect::<HashSet<_>>();
    if let Some(open) = data["checkpoint"].get("pending") {
        let mut seen = HashSet::new();
        for s in rows(open)? {
            let s = s.as_str().ok_or(PROOF)?;
            if !seen.insert(s) || !signatures.contains(s) || after.is_none() {
                return Err(PROOF);
            }
        }
    }
    if after.is_some() {
        let deliveries = rows(&data["after"]["deliveries"])?;
        if deliveries.len() != plan.batches.len() {
            return Err(PROOF);
        }
        for (v, batch) in deliveries.iter().zip(&plan.batches) {
            let ids = rows(&v["ids"])?;
            if v["signature"] != batch.signature
                || ids.len() != batch.rows.len()
                || ids
                    .iter()
                    .zip(&batch.rows)
                    .any(|(rid, pair)| *rid != before[pair[0]]["id"])
            {
                return Err(PROOF);
            }
        }
    }
    plan.verified = !preview && (after.is_some() || plan.batches.is_empty());
    Ok(plan)
}

pub(super) fn check(data: &Value) -> Result<String, String> {
    let p = plan(data)?;
    let changed: usize = p.batches.iter().map(|b| b.rows.len()).sum();
    let role = if p.verified { "Verified" } else { "Planned" };
    Ok(format!(
        "Directory links {} · Matched {} · {role} {changed} · Batches {}",
        p.references,
        p.references - changed,
        p.batches.len()
    ))
}
