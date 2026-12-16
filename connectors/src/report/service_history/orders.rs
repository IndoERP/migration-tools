use super::*;

pub(super) fn request(data: &Value) -> Checked<Value> {
    let header = &data["header"];
    let model = text(&data["model"])?;
    let state = text(&header["state"])?;
    let export = match (model, state) {
        ("sale.order", "sale" | "done") => state == "done",
        ("purchase.order", "purchase" | "done" | "draft" | "cancel") => state != "done",
        _ => return Err(ORDER),
    };
    let key = service_ref(&data["external_id"], export)?;
    let original = id(&header["id"])?;
    let sequence = list(&header["order_line"])?;
    let lines = list(&data["lines"])?;
    if sequence.is_empty() || lines.len() != sequence.len() {
        return Err(ORDER);
    }
    if !list(&header["picking_ids"])?.is_empty() {
        return Err(STOCK);
    }
    let mut by_id = HashMap::with_capacity(lines.len());
    let mut manual = BTreeMap::new();
    for line in lines {
        let source = id(&line["id"])?;
        if relation(&line["order_id"])? != original || by_id.insert(source, line).is_some() {
            return Err(ORDER);
        }
        let layout = layout(line)?;
        if !list(&line["move_ids"])?.is_empty()
            || (!layout
                && data["product_types"][relation(&line["product_id"])?.to_string()] != "service")
        {
            return Err(STOCK);
        }
        if model == "purchase.order" {
            let qty = quantity(&line["qty_received"])?;
            if qty == 0 {
                continue;
            }
            if qty < 0
                || layout
                || line["qty_received_method"] != "manual"
                || quantity(&line["qty_received_manual"])? != qty
            {
                return Err(CHANGE);
            }
            let target = id(&data["target_line_ids"][source.to_string()])?;
            if manual
                .insert(target, amount(&line["qty_received"], false)?)
                .is_some()
            {
                return Err(CHANGE);
            }
        }
    }
    // The source header determines the order of lines in the legacy digest.
    let rows = sequence
        .iter()
        .map(|v| by_id.remove(&id(v)?).ok_or(ORDER))
        .collect::<Checked<Vec<_>>>()?;
    date(&header["date_order"])?;
    let mut e = json!({
        "model":model,"state":state,"order_id":id(&data["order_id"])?, "company_id":data["company"],
        "partner_id":id(&data["partner_id"])?, "currency_id":id(&data["currency_id"])?,
        "number":text(&header["name"])?, "order_date":header["date_order"],"line_count":lines.len(),
        "amount_total":amount(&header["amount_total"],false)?, "external_id":key,"source_has_stock_moves":false,
        "digest":digest(json!([model,header,rows]))?
    });
    if model == "purchase.order" {
        date(&header["date_approve"])?;
        e["approval_date"] = header["date_approve"].clone();
        if !manual.is_empty() {
            e["manual_receipts"] = json!(manual);
        }
    }
    Ok(e)
}

pub(super) fn observe(e: &Value, s: &Value) -> Checked<Observation> {
    let model = text(&e["model"])?;
    let key = text(&e["external_id"])?;
    let order = &s["order"];
    let receipt = s.get("receipt").ok_or(RECEIPT)?;
    let done = !receipt.is_null();
    let state = match (done, model, text(&e["state"])?) {
        (_, "purchase.order", "cancel") => "cancel",
        (false, _, _) => "draft",
        (true, "sale.order", _) => "sale",
        (true, _, "draft") => "draft",
        _ => "purchase",
    };
    let bindings = json!({(model):{(key):e["order_id"]}});
    if s["bindings"] != bindings
        || order["id"] != e["order_id"]
        || ["company_id", "partner_id", "currency_id"]
            .iter()
            .any(|k| order[*k] != e[*k])
        || order["state"] != state
        || order["locked"] != (done && e["state"] == "done")
        || order["name"] != e["number"]
        || date(&order["date_order"])? != date(&e["order_date"])?
        || !list(&order["picking_ids"])?.is_empty()
        || (!done && !list(&order["invoice_ids"])?.is_empty())
        || (done
            && model == "purchase.order"
            && date(&order["date_approve"])? != date(&e["approval_date"])?)
    {
        return Err(ORDER);
    }
    same(&order["amount_total"], text(&e["amount_total"])?)?;
    let members = ids(&order["order_line"])?;
    if members.len() != id(&e["line_count"])? {
        return Err(ORDER);
    }
    let rid = if done {
        if receipt["name"] != e["external_id"]
            || receipt["source_digest"] != e["digest"]
            || receipt["source_state"] != e["state"]
            || receipt["company_id"] != e["company_id"]
            || receipt["order_record_id"] != e["order_id"]
            || receipt["order_model"] != model
        {
            return Err(RECEIPT);
        }
        Some(id(&receipt["id"])?)
    } else {
        None
    };
    if model == "purchase.order" {
        receipts::manual(e, s, &members)?;
    }
    Ok(Observation {
        scope: json!([bindings, members]),
        receipt: rid,
    })
}
