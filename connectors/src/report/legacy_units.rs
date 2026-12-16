//! Project legacy unit categories into shared roots, children and product
//! references. Inspect a frozen read-back without modifying a checkpoint.
use super::Checked;
use super::issued_installments::{amount, digest, same};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

#[cfg(test)]
mod tests;

const INPUT: &str = "Supply complete unit and product rows for one catalog.";
const CATEGORY: &str = "Review category references, conversion factors and unit types.";
const LINK: &str = "Duplicate or missing catalog identity or product unit.";
const SCOPE: &str = "Check the company, target generation and source of the catalog evidence.";
const STATE: &str = "The unit checkpoint is incomplete or its identity or payload changed.";
const TARGET: &str = "A destination unit is missing, ambiguous or differs from its projection.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Planned,
    /// A prior delivery is unresolved. Inspect its original delivery key before retrying.
    Pending,
    Matched,
}

/// Private staging output. Keep the payload and identities out of progress logs.
pub struct Unit {
    pub source_id: u64,
    pub source_parent: Option<u64>,
    pub entity: &'static str,
    pub xid: String,
    pub payload: Value,
    pub checksum: String,
    pub target_id: Option<u64>,
    pub decision: Decision,
}

pub struct Plan {
    pub company: u64,
    pub units: Vec<Unit>,
    // Reuse the unit XID instead of allocating a copy for every template.
    links: HashMap<u64, usize>,
}

impl Plan {
    /// Value of the catalog's uom_id/id column for a source template.
    pub fn product_xid(&self, product: u64) -> Option<&str> {
        self.links
            .get(&product)
            .map(|&i| self.units[i].xid.as_str())
    }
}

fn id(v: &Value) -> Checked<u64> {
    let v = if v.is_array() { &v[0] } else { v };
    match v {
        Value::Number(n) => n.as_u64(),
        Value::String(s) if s.bytes().all(|b| b.is_ascii_digit()) => s.parse().ok(),
        _ => None,
    }
    .filter(|n| *n > 0)
    .ok_or(LINK)
}

fn rows<'a>(v: &'a Value, name: &str) -> Checked<&'a [Value]> {
    v[name].as_array().map(Vec::as_slice).ok_or(INPUT)
}

// The original checkpoint uses Decimal's string form, including trailing
// zeroes and scientific notation for positive powers or tiny values.
fn ratio(v: &Value) -> Checked<String> {
    let value = amount(v, false).map_err(|_| CATEGORY)?;
    if value == "0" || value.starts_with('-') {
        return Err(CATEGORY);
    }
    let raw = match v {
        Value::String(s) => s.as_str(),
        Value::Number(n) => n.as_str(),
        _ => return Err(CATEGORY),
    };
    let (base, power) = match raw.split_once(['e', 'E']) {
        Some((b, e)) => (b, e.parse::<i32>().map_err(|_| CATEGORY)?),
        None => (raw, 0),
    };
    let places = base.split_once('.').map_or(0, |(_, f)| f.len() as i32);
    let exponent = power.checked_sub(places).ok_or(CATEGORY)?;
    let digits = base.trim_start_matches('+').replace('.', "");
    let digits = digits.trim_start_matches('0');
    let adjusted = exponent + digits.len() as i32 - 1;
    if exponent <= 0 && adjusted >= -6 {
        return Ok(value);
    }
    let (first, rest) = digits.split_at(1);
    let point = if rest.is_empty() { "" } else { "." };
    Ok(format!("{first}{point}{rest}E{adjusted:+}"))
}

fn index<'a>(data: &'a Value, section: &str) -> Checked<HashMap<&'a str, &'a Value>> {
    let evidence = &data[section];
    if evidence["company"] != data["company"]
        || evidence["target_generation"] != data["target_generation"]
        || evidence["source_id"] != data["source_id"]
    {
        return Err(SCOPE);
    }
    let mut map = HashMap::new();
    for row in rows(evidence, "units")? {
        if row.get("company").is_some_and(|c| c != &data["company"])
            || map.insert(row["xid"].as_str().ok_or(STATE)?, row).is_some()
        {
            return Err(STATE);
        }
    }
    Ok(map)
}

fn inspect(
    unit: &mut Unit,
    parent: Option<&Unit>,
    target: Option<&Value>,
    previous: Option<&Value>,
    reconcile: bool,
) -> Checked<()> {
    if let Some(row) = target {
        if !matches!(
            row.get("company_id"),
            Some(Value::Null | Value::Bool(false))
        ) || row["name"] != unit.payload["name"]
            || row["active"].as_bool().map(|a| a.to_string()).as_deref()
                != unit.payload["active"].as_str()
        {
            return Err(TARGET);
        }
        let factor = if let Some(root) = parent {
            if root.target_id != Some(id(&row["relative_uom_id"])?) {
                return Err(TARGET);
            }
            unit.payload["relative_factor"].as_str().ok_or(CATEGORY)?
        } else {
            if !matches!(
                row.get("relative_uom_id"),
                Some(Value::Null | Value::Bool(false))
            ) {
                return Err(TARGET);
            }
            "1"
        };
        let normalized = amount(&Value::from(factor), false).map_err(|_| TARGET)?;
        same(&row["relative_factor"], &normalized).map_err(|_| TARGET)?;
        unit.target_id = Some(id(&row["id"])?);
        unit.decision = Decision::Matched;
    } else if reconcile {
        return Err(TARGET);
    }
    if let Some(old) = previous {
        if old["entity"] != unit.entity || old["checksum"] != unit.checksum {
            return Err(STATE);
        }
        let bound = old.get("target_id").ok_or(STATE)?;
        if !bound.is_null() && Some(id(bound)?) != unit.target_id {
            return Err(STATE);
        }
        match old["phase"].as_str() {
            Some("loaded" | "verified") if !bound.is_null() => {}
            Some("pending") if target.is_none() => unit.decision = Decision::Pending,
            Some("pending" | "rejected") => {}
            _ => return Err(STATE),
        }
    }
    Ok(())
}

/// Build the shared unit payloads in deterministic category and parent order.
/// This operation has no side effects, including when simulating apply.
pub fn plan(data: &Value) -> Checked<Plan> {
    let company = data["company"].as_u64().filter(|c| *c > 0).ok_or(SCOPE)?;
    let source = data["source_id"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or(SCOPE)?;
    if data["kind"] != "legacy_units"
        || data["target_generation"]
            .as_str()
            .is_none_or(|g| g.trim().is_empty())
    {
        return Err(SCOPE);
    }
    let reconcile = match data["operation"].as_str() {
        Some("dry-run" | "apply" | "resume") => false,
        Some("reconcile") => true,
        _ => return Err(INPUT),
    };
    let mut checkpoint = index(data, "checkpoint")?;
    let mut target = index(data, "snapshot")?;
    let source_rows = rows(data, "units")?;
    if source_rows.is_empty() {
        return Err(INPUT);
    }
    let mut members = Vec::with_capacity(source_rows.len());
    let mut roots = HashMap::<u64, u64>::new();
    for row in source_rows {
        let uid = id(&row["id"])?;
        let category = id(&row["category_id"])?;
        match row["uom_type"].as_str() {
            Some("reference") => {
                same(&row["factor_inv"], "1").map_err(|_| CATEGORY)?;
                roots
                    .entry(category)
                    .and_modify(|n| *n = (*n).min(uid))
                    .or_insert(uid);
            }
            Some("smaller" | "bigger") => {}
            _ => return Err(CATEGORY),
        }
        members.push((category, uid, row));
    }
    members.sort_unstable_by_key(|&(category, uid, _)| {
        (category, roots.get(&category) != Some(&uid), uid)
    });
    let mut units = Vec::<Unit>::with_capacity(members.len());
    let mut positions = HashMap::<u64, usize>::with_capacity(members.len());
    let mut seen = HashSet::new();
    for (category, uid, row) in members {
        let root = *roots.get(&category).ok_or(CATEGORY)?;
        let parent = if uid == root {
            None
        } else {
            Some(&units[*positions.get(&root).ok_or(CATEGORY)?])
        };
        let entity = if parent.is_some() {
            "relative_units"
        } else {
            "units"
        };
        let hash = digest(json!([source, "shared", entity, [uid.to_string()]]))?;
        let xid = format!("__import__.mig_{hash}");
        let name = row["name"]
            .as_str()
            .filter(|n| !n.trim().is_empty())
            .ok_or(INPUT)?;
        let active = row["active"].as_bool().ok_or(INPUT)?;
        let mut payload = json!({"name":name, "active":active.to_string()});
        if let Some(root) = parent {
            payload["relative_uom_id/id"] = Value::from(root.xid.as_str());
            payload["relative_factor"] = Value::from(ratio(&row["factor_inv"])?);
        }
        let mut unit = Unit {
            source_id: uid,
            source_parent: parent.map(|u| u.source_id),
            entity,
            checksum: digest(payload.clone())?,
            payload,
            xid,
            target_id: None,
            decision: Decision::Planned,
        };
        let current = target.remove(unit.xid.as_str());
        let previous = checkpoint.remove(unit.xid.as_str());
        inspect(&mut unit, parent, current, previous, reconcile)?;
        if positions.insert(uid, units.len()).is_some()
            || unit.target_id.is_some_and(|rid| !seen.insert(rid))
        {
            return Err(LINK);
        }
        units.push(unit);
    }
    if !target.is_empty() || !checkpoint.is_empty() {
        return Err(STATE);
    }
    let products = rows(data, "products")?;
    let mut links = HashMap::with_capacity(products.len());
    for product in products {
        let uid = id(&product["uom_id"])?;
        let position = *positions.get(&uid).ok_or(LINK)?;
        if links.insert(id(&product["id"])?, position).is_some() {
            return Err(LINK);
        }
    }
    Ok(Plan {
        company,
        units,
        links,
    })
}

pub(super) fn check(data: &Value) -> Result<String, String> {
    let plan = plan(data)?;
    let (mut roots, mut matched, mut pending) = (0, 0, 0);
    for unit in &plan.units {
        roots += usize::from(unit.source_parent.is_none());
        matched += usize::from(unit.decision == Decision::Matched);
        pending += usize::from(unit.decision == Decision::Pending);
    }
    Ok(format!(
        "Roots {roots} · Children {} · Products {} · Matched {matched} · Pending {pending} · Planned {}",
        plan.units.len() - roots,
        plan.links.len(),
        plan.units.len() - matched - pending
    ))
}
