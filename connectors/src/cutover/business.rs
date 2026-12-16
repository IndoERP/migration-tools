//! Company-level checks over the resolved profile and optional mapped rows.
//! The profile contains only local controls. No network or posting operations.
mod contracts;
mod documents;
#[cfg(test)]
mod tests;
use super::{NATIVE, OPENING, Object, modes};
use chrono::NaiveDate;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

type Check<T = ()> = Result<T, &'static str>;
const COMPANY: &str = "Choose distinct target companies, cutoffs and modes for staged evidence.";
const EVIDENCE: &str =
    "Provide mapped rows for each selected financial entity in the correct company.";
const LEDGER: &str = "A ledger requires one journal entity and its lines with balance and move_id/id referencing the header.";
const UNBALANCED: &str =
    "Check journal ownership, unique IDs, balance and the 1–10000 line limit for each header.";
const ACCEPTANCE: &str = "Check the expected population, active entity and distinct mapped group and sum fields in acceptance controls.";
const INVALID: &str =
    "A financial amount is invalid, has extra decimal places or exceeds the exact numeric range.";
const ID: &str = "Provide reviewed positive crosswalk identifiers and unique source keys.";
const STOCK: &str =
    "Opening stock dimensions, serial counts or dedicated opening accounts do not reconcile.";
const CATALOG: &str = "Expected one matching variant per template with an explicit active flag.";
const TRADE: &str =
    "Open trade requires matching fulfilment and billing quantities and domestic sales currency.";

fn id(value: &Value) -> Check<u64> {
    match value {
        Value::String(s) if s.bytes().all(|b| b.is_ascii_digit()) => s.parse().ok(),
        _ => value.as_u64(),
    }
    .filter(|x| *x != 0)
    .ok_or(ID)
}

fn key(value: &Value) -> Check<&str> {
    match value {
        Value::String(s) if !s.trim().is_empty() => Ok(s),
        Value::Number(n) if n.as_u64().is_some_and(|v| v > 0) => Ok(n.as_str()),
        _ => Err(ID),
    }
}

fn date(value: &Value) -> Check<NaiveDate> {
    value.as_str().and_then(|s| s.parse().ok()).ok_or(COMPANY)
}

fn add(sum: &mut i128, value: i128) -> Check {
    *sum = sum.checked_add(value).ok_or(INVALID)?;
    Ok(())
}

pub(super) struct Evidence<'a> {
    company: u64,
    cutoff: NaiveDate,
    scale: i32,
    rows: &'a Object,
    data: &'a Value,
}

impl<'a> Evidence<'a> {
    pub(super) fn rows(&self, alias: &str) -> Check<&'a [Value]> {
        self.rows
            .get(alias)
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .ok_or(EVIDENCE)
    }
    fn amount(&self, v: &Value) -> Check<i128> {
        crate::report::units(v, self.scale).map_err(|_| INVALID)
    }
    fn one(&self) -> i128 {
        10_i128.pow(self.scale as u32)
    }
}

fn ledger<'a>(
    entities: &'a Object,
    roles: &'a Object,
    mode: u8,
) -> Check<Option<(&'a str, &'a str)>> {
    let wanted = if mode == NATIVE {
        "native-ledger"
    } else {
        "opening-ledger"
    };
    let (mut header, mut lines) = (None, None);
    for (alias, role) in roles {
        if role != wanted {
            continue;
        }
        let spec = &entities[alias];
        let slot = match spec["model"].as_str() {
            Some("account.move") => &mut header,
            Some("account.move.line") => &mut lines,
            _ => continue,
        };
        if spec["disposition"] == "archive" || slot.replace(alias.as_str()).is_some() {
            return Err(LEDGER);
        }
    }
    match (header, lines) {
        (None, None) => Ok(None),
        (Some(h), Some(l))
            if entities[l]["fields"]["move_id/id"]["ref"] == h
                && entities[l]["fields"].get("balance").is_some() =>
        {
            Ok(Some((h, l)))
        }
        _ => Err(LEDGER),
    }
}

fn journals(data: &Evidence<'_>, pair: (&str, &str)) -> Check {
    let mut totals = HashMap::new();
    for row in data.rows(pair.0)? {
        if totals.insert(key(&row["id"])?, (0_u32, 0_i128)).is_some() {
            return Err(UNBALANCED);
        }
        if let Some(d) = row.get("date")
            && date(d)? > data.cutoff
        {
            return Err(UNBALANCED);
        }
    }
    let mut seen = HashSet::new();
    for line in data.rows(pair.1)? {
        let (count, balance) = totals
            .get_mut(key(&line["move_id/id"])?)
            .ok_or(UNBALANCED)?;
        if !seen.insert(key(&line["id"])?) || *count == 10000 {
            return Err(UNBALANCED);
        }
        *count += 1;
        add(balance, data.amount(&line["balance"])?)?;
    }
    if totals.values().any(|&(n, sum)| n == 0 || sum != 0) {
        return Err(UNBALANCED);
    }
    Ok(())
}

fn stock(data: &Evidence<'_>, settings: &Value, pair: Option<(&str, &str)>) -> Check {
    let mut dimensions = HashSet::new();
    let mut products = HashMap::new();
    let mut serials = HashSet::new();
    let mut stock_value = 0;
    for r in data.rows(settings["entity"].as_str().ok_or(STOCK)?)? {
        let product = id(&r["product"])?;
        let location = id(&r["location"])?;
        let unit = id(&r["unit"])?;
        let quantity = data.amount(&r["quantity"])?;
        let lot = match r["tracking"].as_str() {
            Some("none")
                if matches!(&r["lot"], Value::Null | Value::Bool(false)) || r["lot"] == "" =>
            {
                0
            }
            Some("lot" | "serial") => id(&r["lot"])?,
            _ => return Err(STOCK),
        };
        let attributes = (unit, &r["tracking"]);
        if quantity < 0
            || !dimensions.insert((product, location, lot))
            || products
                .insert(product, attributes)
                .is_some_and(|old| old != attributes)
            || (r["tracking"] == "serial"
                && quantity != 0
                && (quantity != data.one() || !serials.insert((product, lot))))
        {
            return Err(STOCK);
        }
        add(&mut stock_value, data.amount(&r["value"])?)?;
    }
    let mut accounts = HashSet::new();
    if let Some(ids) = settings["value_accounts"].get(data.company.to_string()) {
        for v in ids.as_array().ok_or(STOCK)? {
            if !accounts.insert(id(v)?) {
                return Err(STOCK);
            }
        }
    }
    if accounts.is_empty() {
        return if stock_value == 0 { Ok(()) } else { Err(STOCK) };
    }
    let mut total = 0;
    for row in data.rows(pair.ok_or(STOCK)?.1)? {
        if accounts.contains(&id(&row["account_id/.id"])?) {
            add(&mut total, data.amount(&row["balance"])?)?;
        }
    }
    if total != stock_value {
        return Err(STOCK);
    }
    Ok(())
}

fn catalog(data: &Evidence<'_>, cfg: &Value) -> Check {
    let Some(template) = cfg.get("simple_catalog") else {
        return Ok(());
    };
    let variant = cfg.get("simple_catalog_variants");
    let mut members = HashMap::new();
    if let Some(variant) = variant {
        for row in data.rows(variant.as_str().ok_or(CATALOG)?)? {
            let active = match &row["active"] {
                Value::Bool(v) => *v,
                Value::String(v) if matches!(v.as_str(), "true" | "True" | "1") => true,
                Value::String(v) if matches!(v.as_str(), "false" | "False" | "0") => false,
                _ => return Err(CATALOG),
            };
            if members.insert(id(&row["template"])?, active).is_some() {
                return Err(CATALOG);
            }
        }
    }
    for row in data.rows(template.as_str().ok_or(CATALOG)?)? {
        let active = if variant.is_some() {
            members.remove(&id(&row["id"])?).ok_or(CATALOG)?
        } else {
            true
        };
        let visible = &row["variants"];
        if !(visible == 1 || visible == "1" || (!active && (visible == 0 || visible == "0"))) {
            return Err(CATALOG);
        }
    }
    if !members.is_empty() {
        return Err(CATALOG);
    }
    Ok(())
}

fn trade(data: &Evidence<'_>, settings: &Value) -> Check {
    for row in data.rows(settings["evidence"].as_str().ok_or(TRADE)?)? {
        let kind = row["kind"].as_str().ok_or(TRADE)?;
        if !matches!(kind, "sale" | "purchase")
            || data.amount(&row["to_invoice"])? != data.amount(&row["to_fulfil"])?
            || (kind == "sale" && id(&row["currency"])? != id(&data.data["currency"])?)
        {
            return Err(TRADE);
        }
    }
    Ok(())
}

fn acceptance(
    entities: &Object,
    controls: &Value,
    mode: u8,
    evidence: Option<&Evidence<'_>>,
) -> Check {
    let specs = controls
        .as_object()
        .filter(|v| !v.is_empty())
        .ok_or(ACCEPTANCE)?;
    for (alias, spec) in specs {
        let entity = entities.get(alias).ok_or(ACCEPTANCE)?;
        let count = spec["count"].as_u64().ok_or(ACCEPTANCE)?;
        if modes(entity)? & mode == 0
            || spec
                .as_object()
                .ok_or(ACCEPTANCE)?
                .keys()
                .any(|k| k != "groups" && k != "count")
        {
            return Err(ACCEPTANCE);
        }
        let rows = evidence.map(|data| data.rows(alias)).transpose()?;
        if rows.is_some_and(|r| r.len() as u64 != count) {
            return Err(ACCEPTANCE);
        }
        let Some(groups) = spec.get("groups") else {
            continue;
        };
        for group in groups.as_array().ok_or(ACCEPTANCE)? {
            let by = group["by"].as_array().ok_or(ACCEPTANCE)?;
            let sums = group["sum"].as_array().ok_or(ACCEPTANCE)?;
            if group.as_object().ok_or(ACCEPTANCE)?.len() != 2 || sums.is_empty() {
                return Err(ACCEPTANCE);
            }
            let mut names = HashSet::new();
            for (index, f) in by.iter().chain(sums).enumerate() {
                let name = f.as_str().ok_or(ACCEPTANCE)?;
                let measure = index >= by.len();
                if !names.insert(name)
                    || name.is_empty()
                    || entity["fields"].get(name).is_none()
                    || (measure && name.contains('/'))
                {
                    return Err(ACCEPTANCE);
                }
                if let (Some(data), Some(rows)) = (evidence, rows) {
                    for row in rows {
                        let v = row.get(name).ok_or(ACCEPTANCE)?;
                        if measure {
                            data.amount(v)?;
                        } else if v.is_object() || v.is_array() {
                            return Err(ACCEPTANCE);
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

pub(super) fn validate(
    config: &Value,
    entities: &Object,
    roles: &Object,
    documents: &Object,
) -> Check {
    let directory = super::directory::profile(config, entities)?;
    let controls = match config.get("acceptance") {
        None | Some(Value::Null) => None,
        Some(v) if v.as_object().is_some_and(|o| o.len() == 1) => Some(
            v["companies"]
                .as_object()
                .filter(|o| !o.is_empty())
                .ok_or(ACCEPTANCE)?,
        ),
        _ => return Err(ACCEPTANCE),
    };
    let staged = config["cutover"]
        .get("staged")
        .map(|v| v.as_object().filter(|o| !o.is_empty()).ok_or(EVIDENCE))
        .transpose()?;
    let contracts = contracts::policies(config, entities, staged.is_some())?;
    let mut targets = HashSet::new();
    let companies = config["companies"].as_array();
    if staged.is_none()
        && controls.is_none()
        && !roles
            .values()
            .any(|v| v == "opening-ledger" || v == "native-ledger")
    {
        return Ok(());
    }
    // A partial profile without a company selection can only be checked
    // for workflow conflicts. Row checks always require explicit companies.
    if staged.is_none() && controls.is_none() && companies.is_none() {
        return Ok(());
    }
    for c in companies.ok_or(COMPANY)? {
        let target = c["target"].as_u64().filter(|id| *id > 0).ok_or(COMPANY)?;
        let k = target.to_string();
        if !targets.insert(k.clone()) {
            return Err(COMPANY);
        }
        let mode = match c["mode"].as_str() {
            Some("opening") => OPENING,
            Some("native") => NATIVE,
            _ => return Err(COMPANY),
        };
        let pair = ledger(entities, roles, mode)?;
        let evidence = if let Some(all) = staged {
            let data = all.get(&k).ok_or(EVIDENCE)?;
            let scale = data["scale"]
                .as_i64()
                .filter(|s| (0..=18).contains(s))
                .ok_or(INVALID)? as i32;
            let rows = data["rows"]
                .as_object()
                .filter(|o| !o.is_empty())
                .ok_or(EVIDENCE)?;
            for (alias, batch) in rows {
                if modes(entities.get(alias).ok_or(EVIDENCE)?)? & mode == 0 {
                    return Err(EVIDENCE);
                }
                for row in batch.as_array().ok_or(EVIDENCE)? {
                    if !row.is_object()
                        || row
                            .get("company_id/.id")
                            .is_some_and(|v| v != "" && id(v) != Ok(target))
                    {
                        return Err(EVIDENCE);
                    }
                }
            }
            let data = Evidence {
                company: target,
                cutoff: date(&c["cutoff"])?,
                scale,
                rows,
                data,
            };
            if let Some(pair) = pair {
                journals(&data, pair)?
            }
            if mode == NATIVE && !documents.is_empty() {
                documents::check(&data, documents)?
            }
            if mode == OPENING && !config["opening_stock"].is_null() {
                stock(&data, &config["opening_stock"], pair)?
            }
            if mode == OPENING && !config["opening_trade"].is_null() {
                trade(&data, &config["opening_trade"])?
            }
            catalog(&data, &config["cutover"])?;
            if let Some(directory) = &directory {
                directory.check(&data)?;
            }
            if let Some(policies) = contracts {
                contracts::check(&data, policies, &c["source"])?;
            }
            Some(data)
        } else {
            None
        };
        if let Some(spec) = controls.and_then(|m| m.get(&k)) {
            acceptance(entities, spec, mode, evidence.as_ref())?
        }
    }
    if staged.is_some_and(|m| m.len() != targets.len())
        || controls.is_some_and(|m| m.keys().any(|key| !targets.contains(key)))
    {
        return Err(COMPANY);
    }
    Ok(())
}
