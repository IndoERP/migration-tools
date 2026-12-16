use super::*;

fn ordered(s: &Value) -> Checked<BTreeMap<usize, &Value>> {
    let mut changes = BTreeMap::new();
    for row in list(&s["changes"])? {
        if changes.insert(id(&row["id"])?, row).is_some() {
            return Err(CHANGE);
        }
    }
    Ok(changes)
}

struct Chain<'a> {
    last: &'a str,
    qty: i128,
    at: Option<NaiveDateTime>,
}
impl<'a> Chain<'a> {
    fn follow(&mut self, row: &'a Value, receipt: &Value) -> Checked<()> {
        let at = date(&row["source_updated_at"])?;
        let next = quantity(&row["received_quantity"])?;
        let name = sha(&row["name"])?;
        if row["receipt_id"] != receipt["id"]
            || row["company_id"] != receipt["company_id"]
            || self.last != sha(&row["previous_digest"])?
            || name == self.last
            || self.at.is_some_and(|prev| prev >= at)
            || quantity(&row["previous_quantity"])? != self.qty
            || next <= self.qty
        {
            return Err(CHANGE);
        }
        self.last = name;
        self.at = Some(at);
        self.qty = next;
        Ok(())
    }
}

pub(super) fn manual(e: &Value, s: &Value, members: &BTreeSet<usize>) -> Checked<()> {
    let receipt = &s["receipt"];
    let digest = sha(&e["digest"])?;
    let mut expected = HashMap::new();
    if let Some(manual) = e["manual_receipts"].as_object() {
        if !capability(s, "manual_received_count") {
            return Err(CHANGE);
        }
        for (key, qty) in manual {
            let line = key.parse::<usize>().map_err(|_| CHANGE)?;
            if !members.contains(&line) {
                return Err(CHANGE);
            }
            expected.insert(
                line,
                Chain {
                    last: digest,
                    qty: quantity(qty)?,
                    at: None,
                },
            );
        }
    }
    if !receipt.is_null()
        && (capability(s, "manual_received_count")
            || receipt.get("manual_received_count").is_some())
        && receipt["manual_received_count"] != expected.len()
    {
        return Err(RECEIPT);
    }
    if !receipt.is_null() && capability(s, "service_change_ids") {
        let changes = ordered(s)?;
        if ids(&receipt["service_change_ids"])? != changes.keys().copied().collect() {
            return Err(CHANGE);
        }
        for row in changes.into_values() {
            let line = id(&row["line_id"])?;
            if !members.contains(&line) {
                return Err(CHANGE);
            }
            expected
                .entry(line)
                .or_insert(Chain {
                    last: digest,
                    qty: 0,
                    at: None,
                })
                .follow(row, receipt)?;
        }
    } else if s.get("changes").is_some_and(|v| v != &json!([]))
        || receipt
            .get("service_change_ids")
            .is_some_and(|v| v != &json!([]))
    {
        return Err(CHANGE);
    }
    let mut seen = HashSet::new();
    for row in list(&s["lines"])? {
        let target = id(&row["id"])?;
        let wanted = expected.get(&target);
        if !seen.insert(target)
            || !members.contains(&target)
            || row["order_id"] != e["order_id"]
            || (wanted.is_some() && row["qty_received_method"] != "manual")
            || quantity(&row["qty_received"])?
                != if receipt.is_null() {
                    0
                } else {
                    wanted.map_or(0, |c| c.qty)
                }
        {
            return Err(CHANGE);
        }
    }
    if seen.len() != members.len() {
        return Err(CHANGE);
    }
    Ok(())
}

pub(super) fn request(data: &Value) -> Checked<Value> {
    let old = &data["previous"];
    let new = &data["current"];
    if data["product_type"] != "service" || id(&old["id"])? != id(&new["id"])? {
        return Err(CHANGE);
    }
    for k in ["order_id", "product_id", "product_uom", "company_id"] {
        if relation(&old[k])? != relation(&new[k])? {
            return Err(CHANGE);
        }
    }
    for row in [old, new] {
        if layout(row)?
            || !list(&row["move_ids"])?.is_empty()
            || row["qty_received_method"] != "manual"
            || quantity(&row["qty_received"])? != quantity(&row["qty_received_manual"])?
        {
            return Err(CHANGE);
        }
    }
    let ordered = quantity(&new["product_qty"])?;
    let previous = quantity(&old["qty_received_manual"])?;
    let current = quantity(&new["qty_received_manual"])?;
    let source = digest(json!(["purchase.order.line", old, new]))?;
    let prior = sha(&data["previous_digest"])?;
    if quantity(&old["product_qty"])? != ordered
        || previous < 0
        || previous >= current
        || current > ordered
        || date(&old["write_date"])? >= date(&new["write_date"])?
        || prior == source
    {
        return Err(CHANGE);
    }
    Ok(json!({
        "company_id":data["company"],"receipt_id":id(&data["receipt_id"])?,
        "order_ref":service_ref(&data["order_ref"],true)?,"line_ref":service_ref(&data["line_ref"],true)?,
        "previous_digest":prior,"source_digest":source,"source_updated_at":new["write_date"],
        "previous_quantity":amount(&old["qty_received_manual"],false)?,
        "received_quantity":amount(&new["qty_received_manual"],false)?
    }))
}

pub(super) fn observe(data: &Value, e: &Value, s: &Value) -> Checked<Observation> {
    let order = id(&data["order_id"])?;
    let line = id(&data["line_id"])?;
    let bindings = json!({"purchase.order":{(text(&e["order_ref"])?):order},
        "purchase.order.line":{(text(&e["line_ref"])?):line}});
    let receipt = &s["receipt"];
    let stored = &s["line"];
    let qty = quantity(&data["current"]["product_qty"])?;
    if !capability(s, "service_change_ids")
        || s["bindings"] != bindings
        || receipt["id"] != e["receipt_id"]
        || receipt["company_id"] != e["company_id"]
        || receipt["order_model"] != "purchase.order"
        || receipt["name"] != e["order_ref"]
        || receipt["order_record_id"] != order
        || stored["id"] != line
        || stored["order_id"] != order
        || stored["qty_received_method"] != "manual"
        || quantity(&stored["product_qty"])? != qty
    {
        return Err(CHANGE);
    }
    let changes = ordered(s)?;
    let original = sha(&receipt["source_digest"])?;
    let initial = match changes.first_key_value() {
        Some((_, row)) => quantity(&row["previous_quantity"])?,
        None => quantity(&stored["qty_received"])?,
    };
    if initial < 0 {
        return Err(CHANGE);
    }
    let mut chain = Chain {
        last: original,
        qty: initial,
        at: None,
    };
    let mut found = None;
    for (key, row) in changes {
        if row["line_id"] != line {
            return Err(CHANGE);
        }
        chain.follow(row, receipt)?;
        if row["name"] != e["source_digest"] {
            continue;
        }
        if row["previous_digest"] != e["previous_digest"]
            || row["source_updated_at"] != e["source_updated_at"]
            || quantity(&row["previous_quantity"])? != quantity(&e["previous_quantity"])?
            || chain.qty != quantity(&e["received_quantity"])?
            || found.replace(key).is_some()
        {
            return Err(CHANGE);
        }
    }
    let updated = date(&e["source_updated_at"])?;
    if chain.qty > qty
        || chain.qty != quantity(&stored["qty_received"])?
        || (found.is_none()
            && (chain.last != text(&e["previous_digest"])?
                || chain.qty != quantity(&e["previous_quantity"])?
                || chain.at.is_some_and(|d| d >= updated)))
    {
        return Err(CHANGE);
    }
    Ok(Observation {
        scope: json!([bindings, original, initial.to_string()]),
        receipt: found,
    })
}
