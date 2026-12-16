use super::*;
use std::collections::BTreeMap;

const VARIANT: &str =
    "A generated variant differs from its frozen template, barcode, SKU or activation.";

// The profile retains the source key as 'id'. The old stage checksum covers
// the mapped scalar payload only, serialized in lexical field order.
fn checkpoint<'a>(
    plan: &Plan<'_>,
    previous: &mut HashMap<&str, &'a Value>,
    alias: &str,
    row: &Value,
) -> Checked<Option<&'a Value>> {
    let xid = plan.xid(alias, key(&row["id"])?)?;
    let Some(record) = previous.remove(xid.as_str()) else {
        return Ok(None);
    };
    let fields: BTreeMap<_, _> = row
        .as_object()
        .ok_or(BINDING)?
        .iter()
        .filter(|(k, _)| k.as_str() != "id")
        .collect();
    if record["checksum"] != digest(&fields)? || record["entity"] != alias {
        return Err(BINDING);
    }
    Ok(Some(record))
}
fn previous<'a>(plan: &Plan<'a>, name: &str) -> Checked<HashMap<&'a str, &'a Value>> {
    let mut map = HashMap::new();
    for row in rows(plan.snapshot, name)? {
        if id(&row["company"])? != plan.company || map.insert(key(&row["xid"])?, row).is_some() {
            return Err(BINDING);
        }
    }
    Ok(map)
}

pub(super) fn counts(plan: &mut Plan<'_>) -> Checked<String> {
    let alias = key(&plan.config["opening_stock"]["entity"])?;
    let mut records = previous(plan, "counts")?;
    let mut seen = HashSet::new();
    let (mut matched, mut new, mut resume) = (0, 0, 0);
    for row in rows(plan.staged, alias)? {
        let dim = plan.dimension(row)?;
        if row["tracking"] != plan.tracking(dim.0, dim.2, Some(id(&row["unit"])?))?
            || !seen.insert(key(&row["id"])?)
        {
            return Err(DIMENSION);
        }
        let previous = checkpoint(plan, &mut records, alias, row)?;
        let phase = match previous {
            Some(r) => Some(
                r["phase"]
                    .as_str()
                    .filter(|p| matches!(*p, "counting" | "counted"))
                    .ok_or(BINDING)?,
            ),
            None => None,
        };
        let expected = quantity(&row["quantity"])?;
        let current = plan.quants.remove(&dim).unwrap_or_default();
        if current == expected && (previous.is_some() || expected == 0) {
            matched += 1;
        } else if current != 0 || phase == Some("counted") || plan.reconcile {
            return Err(BALANCE);
        } else if previous.is_some() {
            resume += 1;
        } else {
            new += 1;
        }
    }
    if seen.is_empty() || !records.is_empty() {
        return Err(BINDING);
    }
    Ok(format!(
        "Matched counts {matched} · New counts {new} · Resume counts {resume}"
    ))
}

fn text(v: &Value) -> Checked<&str> {
    match v {
        Value::Null | Value::Bool(false) => Ok(""),
        Value::String(s) => Ok(s),
        _ => Err(VARIANT),
    }
}
pub(super) fn variants(plan: &Plan<'_>) -> Checked<usize> {
    let config = &plan.config["cutover"];
    let Some(alias) = config.get("simple_catalog_variants") else {
        if plan.snapshot.get("variant_links").is_some() || plan.snapshot.get("templates").is_some()
        {
            return Err(VARIANT);
        }
        return Ok(0);
    };
    let alias = key(alias)?;
    if config["simple_catalog"].as_str().is_none() {
        return Err(VARIANT);
    }
    let mut records = previous(plan, "variant_links")?;
    let mut templates = HashMap::new();
    let mut children = HashMap::new();
    let mut targets = HashSet::new();
    for row in rows(plan.snapshot, "templates")? {
        let target = id(&row["id"])?;
        if !targets.insert(target)
            || id(&row["company_id"])? != plan.company
            || templates.insert(id(&row["source_id"])?, target).is_some()
        {
            return Err(VARIANT);
        }
    }
    for child in plan.products.values() {
        if let Some(parent) = child.get("product_tmpl_id") {
            let template = id(parent)?;
            if targets.contains(&template) && children.insert(template, *child).is_some() {
                return Err(VARIANT);
            }
        }
    }
    let mut changed = 0;
    let mut seen = HashSet::new();
    for row in rows(plan.staged, alias)? {
        let parent = templates.remove(&id(&row["template"])?).ok_or(VARIANT)?;
        let child = children.remove(&parent).ok_or(VARIANT)?;
        let prior = checkpoint(plan, &mut records, alias, row)?;
        if !seen.insert(key(&row["id"])?)
            || text(child.get("default_code").ok_or(VARIANT)?)?
                != text(row.get("sku").ok_or(VARIANT)?)?
            || text(child.get("barcode").ok_or(VARIANT)?)?
                != text(row.get("barcode").ok_or(VARIANT)?)?
            || prior
                .is_some_and(|p| p["phase"] != "variant_linked" || p["target_id"] != child["id"])
        {
            return Err(VARIANT);
        }
        let active =
            row["active"] == true || matches!(row["active"].as_str(), Some("true" | "True" | "1"));
        if child["active"].as_bool().ok_or(VARIANT)? != active {
            if prior.is_some() || plan.reconcile {
                return Err(VARIANT);
            }
            changed += 1;
        }
    }
    if !records.is_empty() || !templates.is_empty() || !children.is_empty() {
        return Err(VARIANT);
    }
    Ok(changed)
}
