use super::*;

const SCOPE: [&str; 4] = [
    "company_id",
    "project_id",
    "source_system",
    "source_sale_line",
];

fn references(value: &Value) -> Checked<Value> {
    if value.is_null() || value == false {
        return Ok(json!({}));
    }
    let mut used = HashSet::new();
    for (key, v) in value.as_object().ok_or(TIME)? {
        if key.is_empty() || !used.insert(id(&v["invoice_id"])?) {
            return Err(TIME);
        }
        alias(text(&v["external_id"])?)?;
    }
    Ok(value.clone())
}

pub(super) fn request(data: &Value) -> Checked<Value> {
    let e = &data["evidence"];
    let history = data["history_by_key"].as_object().ok_or(TIME)?;
    let keys = list(&e["source_time_keys"])?;
    if e["company_id"] != data["company"]
        || history.len() != keys.len()
        || ((keys.is_empty() || e.get("source_time_count").is_some())
            && e["source_time_count"] != keys.len())
    {
        return Err(TIME);
    }
    let mut rows = HashSet::new();
    for k in keys {
        if !rows.insert(id(history.get(text(k)?).ok_or(TIME)?)?) {
            return Err(TIME);
        }
    }
    alias(text(&e["source_sale_line"])?)?;
    text(&e["source_system"])?;
    sha(&e["source_digest"])?;
    id(&e["project_id"])?;
    id(&e["sale_line_id"])?;
    ids(&e["invoice_item_ids"])?;
    references(&e["time_invoice_refs"])?;
    for field in ["hours", "delivered", "invoiced"] {
        text(&e[field])?;
        quantity(&e[field])?;
    }
    Ok(e.clone())
}

pub(super) fn observe(data: &Value, e: &Value, s: &Value) -> Checked<Observation> {
    let bindings = json!({"sale.order.line":{(text(&e["source_sale_line"])?):e["sale_line_id"]}});
    if s["bindings"] != bindings {
        return Err(TIME);
    }
    let mut seen = BTreeMap::new();
    let mut hours = 0_i128;
    let refs = references(&e["time_invoice_refs"])?;
    let mut invoices = HashSet::new();
    for row in list(&s["history"])? {
        let key = text(&row["source_key"])?;
        let rid = id(&row["id"])?;
        let value = quantity(&row["hours"])?;
        if data["history_by_key"][key] != rid
            || SCOPE.iter().any(|k| row[*k] != e[*k])
            || seen.insert(rid, value.to_string()).is_some()
        {
            return Err(TIME);
        }
        hours = hours.checked_add(value).ok_or(TIME)?;
        if let Some(reference) = row["source_invoice"].as_str().filter(|s| !s.is_empty()) {
            if refs.get(reference).is_none() {
                return Err(TIME);
            }
            invoices.insert(reference);
        }
    }
    if hours != quantity(&e["hours"])?
        || seen.len() != list(&e["source_time_keys"])?.len()
        || invoices.len() != refs.as_object().ok_or(TIME)?.len()
    {
        return Err(TIME);
    }
    let receipt = s.get("receipt").ok_or(RECEIPT)?;
    let rid = if receipt.is_null() {
        None
    } else {
        if SCOPE.iter().any(|k| receipt[*k] != e[*k])
            || receipt["source_digest"] != e["source_digest"]
            || receipt["sale_line_id"] != e["sale_line_id"]
            || ids(&receipt["history_ids"])? != seen.keys().copied().collect()
            || ids(&receipt["invoice_item_ids"])? != ids(&e["invoice_item_ids"])?
            || references(receipt.get("time_invoice_refs").ok_or(TIME)?)? != refs
        {
            return Err(RECEIPT);
        }
        for (key, field) in [
            ("quantity", "delivered"),
            ("hours", "hours"),
            ("invoiced", "invoiced"),
        ] {
            if quantity(&receipt[key])? != quantity(&e[field])? {
                return Err(RECEIPT);
            }
        }
        Some(id(&receipt["id"])?)
    };
    Ok(Observation {
        scope: json!([bindings, data["history_by_key"], seen]),
        receipt: rid,
    })
}
