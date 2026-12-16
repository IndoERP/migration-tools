use super::*;
use std::collections::BTreeMap;
use stock_dates::{Effective, effective};

const ROUTE: &str =
    "Check the transfer sequence, source date, route, operation and move ownership.";
const REVERSE: &str =
    "A return must reverse an earlier move within its remaining quantity for that lot.";
const PREFIX: &str = "Only a contiguous completed prefix can precede pending stock work.";

#[derive(Default)]
struct Movement<'a> {
    product: u64,
    unit: u64,
    origin: Option<&'a str>,
    total: i128,
    available: HashMap<u64, i128>,
    lines: Vec<&'a Value>,
    target: Option<u64>,
}
struct Event<'a> {
    row: &'a Value,
    moves: BTreeMap<&'a str, Movement<'a>>,
}
struct Balance {
    current: i128,
    closing: i128,
}
fn baseline(plan: &Plan<'_>, alias: &str) -> Checked<HashMap<Dimension, Balance>> {
    let mut amounts = HashMap::new();
    let mut serials = HashSet::new();
    for r in rows(plan.staged, alias)? {
        let dim = plan.dimension(r)?;
        let tracking = plan.tracking(dim.0, dim.2, None)?;
        let current = quantity(&r["opening"])?;
        let closing = quantity(&r["closing"])?;
        if current < 0
            || closing < 0
            || (tracking == "serial"
                && current != 0
                && (current != ONE || !serials.insert((dim.0, dim.2))))
            || amounts.insert(dim, Balance { current, closing }).is_some()
        {
            return Err(BALANCE);
        }
    }
    Ok(amounts)
}

fn stream<'a>(plan: &Plan<'a>, alias: &str) -> Checked<BTreeMap<u64, Event<'a>>> {
    let mut events = BTreeMap::new();
    let mut owners = HashMap::new();
    let mut moves = HashMap::new();
    let mut lines = HashSet::new();
    for row in rows(plan.staged, alias)? {
        let seq = id(&row["sequence"])?;
        let name = key(&row["transfer"])?;
        let move_key = key(&row["move"])?;
        let product = id(&row["product"])?;
        let unit = id(&row["unit"])?;
        let lot = optional(&row["lot"])?;
        let qty = quantity(&row["quantity"])?;
        let tracking = plan.tracking(product, lot, Some(unit))?;
        if qty <= 0 || (tracking == "serial" && qty != ONE) {
            return Err(QUANTITY);
        }
        if owners.insert(name, seq).is_some_and(|v| v != seq)
            || moves.insert(move_key, name).is_some_and(|v| v != name)
            || !lines.insert(key(&row["line"])?)
        {
            return Err(BINDING);
        }
        let event = events.entry(seq).or_insert_with(|| Event {
            row,
            moves: BTreeMap::new(),
        });
        if [
            "transfer",
            "date",
            "kind",
            "operation",
            "from",
            "to",
            "return_transfer",
        ]
        .iter()
        .any(|&k| event.row[k] != row[k])
        {
            return Err(ROUTE);
        }
        let origin = if row["kind"] == "return" {
            key(&row["return_transfer"])?;
            Some(key(&row["return_move"])?)
        } else {
            if ["return_move", "return_transfer"]
                .iter()
                .any(|&k| !matches!(&row[k], Value::Null | Value::Bool(false)) && row[k] != "")
            {
                return Err(REVERSE);
            }
            None
        };
        let m = event.moves.entry(move_key).or_insert_with(|| Movement {
            product,
            unit,
            origin,
            ..Default::default()
        });
        if (m.product, m.unit, m.origin) != (product, unit, origin) {
            return Err(ROUTE);
        }
        m.total = m.total.checked_add(qty).ok_or(QUANTITY)?;
        let available = m.available.entry(lot).or_default();
        *available = available.checked_add(qty).ok_or(QUANTITY)?;
        m.lines.push(row);
    }
    if events.is_empty() {
        return Err(SCOPE);
    }
    Ok(events)
}

#[derive(Default)]
struct Actions {
    done: usize,
    resume: usize,
    create: usize,
    returns: usize,
    moves: usize,
    demand: usize,
    lines: usize,
}

fn verify_prefix(plan: &mut Plan<'_>, amounts: &HashMap<Dimension, Balance>) -> Checked<()> {
    for (k, v) in amounts {
        if plan.quants.remove(k).unwrap_or_default() != v.current {
            return Err(BALANCE);
        }
    }
    Ok(())
}

pub(super) fn plan(plan: &mut Plan<'_>) -> Checked<String> {
    let cfg = &plan.config["native_stock"];
    let alias = key(&cfg["events"])?;
    let controls = key(&cfg["controls"])?;
    if cfg["valuation"] != "physical-only"
        || alias == controls
        || [alias, controls]
            .iter()
            .any(|&k| plan.config["entities"][k]["disposition"] != "archive")
    {
        return Err(SCOPE);
    }
    let mut amounts = baseline(plan, controls)?;
    let events = stream(plan, alias)?;
    let operations = index(plan.snapshot, "operations", plan.company, false)?;
    let mut stock = Readback::load(plan)?;
    let mut actions = Actions::default();
    let mut previous = HashMap::new();
    let mut last_day = None;
    let mut last_instant = None;
    let mut serials: HashSet<_> = amounts
        .iter()
        .filter(|(_, v)| v.current != 0)
        .map(|(&(p, _, l), _)| (p, l))
        .collect();
    for (_, event) in events {
        let row = event.row;
        let date = effective(&row["date"])?;
        let day = match date {
            Effective::Instant(t) => {
                if last_instant.replace(t).is_some_and(|v| v > t) {
                    return Err(ROUTE);
                }
                t.date_naive()
            }
            Effective::Day(d) => d,
        };
        if last_day.replace(day).is_some_and(|v| v > day) {
            return Err(ROUTE);
        }
        let from = id(&row["from"])?;
        let to = id(&row["to"])?;
        let usages = (plan.usage(from)?, plan.usage(to)?);
        let op = operations.get(&id(&row["operation"])?).ok_or(DIMENSION)?;
        let reverse = match (row["kind"].as_str(), usages, op["code"].as_str()) {
            (Some("receipt"), ("supplier", "internal"), Some("incoming"))
            | (Some("shipment"), ("internal", "customer"), Some("outgoing"))
            | (Some("internal"), ("internal", "internal"), Some("internal"))
                if from != to =>
            {
                None
            }
            (Some("return"), _, Some(_)) => {
                let name = key(&row["return_transfer"])?;
                let original: &mut Event<'_> = previous.get_mut(name).ok_or(REVERSE)?;
                if id(&original.row["from"])? != to || id(&original.row["to"])? != from {
                    return Err(REVERSE);
                }
                Some(original)
            }
            _ => return Err(ROUTE),
        };
        let mut event = event;
        let done = stock.inspect(plan, &mut event, reverse, &mut actions)?;
        if !done && actions.resume + actions.create == 1 {
            verify_prefix(plan, &amounts)?;
        }
        for m in event.moves.values() {
            for (&lot, &qty) in &m.available {
                let serial = plan.tracking(m.product, lot, Some(m.unit))? == "serial";
                for (location, usage, sign) in [(from, usages.0, -1), (to, usages.1, 1)] {
                    if usage != "internal" {
                        continue;
                    }
                    let b = amounts
                        .get_mut(&(m.product, location, lot))
                        .ok_or(BALANCE)?;
                    b.current = b.current.checked_add(sign * qty).ok_or(QUANTITY)?;
                    if b.current < 0
                        || (serial
                            && (qty != ONE
                                || if sign < 0 {
                                    !serials.remove(&(m.product, lot))
                                } else {
                                    !serials.insert((m.product, lot))
                                }))
                    {
                        return Err(BALANCE);
                    }
                }
            }
        }
        previous.insert(key(&row["transfer"])?, event);
    }
    if actions.resume + actions.create == 0 {
        verify_prefix(plan, &amounts)?;
    }
    if amounts.values().any(|b| b.current != b.closing) {
        return Err(BALANCE);
    }
    stock.finish()?;
    Ok(format!(
        "Completed {} · Resume {} · New transfers {} · New returns {} · New moves {} · Set return demand {} · New details {} · Dimensions {}",
        actions.done,
        actions.resume,
        actions.create - actions.returns,
        actions.returns,
        actions.moves,
        actions.demand,
        actions.lines,
        amounts.len()
    ))
}

struct Readback<'a> {
    picks: HashMap<&'a str, &'a Value>,
    moves: Index<'a>,
    lines: Index<'a>,
    dates: Index<'a>,
    pending: std::slice::Iter<'a, Value>,
    transfer_ids: HashMap<&'a str, u64>,
}

fn members(v: &Value) -> Checked<HashSet<u64>> {
    let ids = v.as_array().ok_or(BINDING)?;
    let mut unique = HashSet::with_capacity(ids.len());
    for value in ids {
        if !unique.insert(id(value)?) {
            return Err(BINDING);
        }
    }
    Ok(unique)
}

impl<'a> Readback<'a> {
    fn load(plan: &Plan<'a>) -> Checked<Self> {
        let dates = &plan.snapshot["dates"];
        if id(&dates["company_id"])? != plan.company {
            return Err(SCOPE);
        }
        stock_dates::compare(
            dates,
            chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now()).date_naive(),
        )?;
        if dates["valuation"] == true {
            for r in rows(dates, "distributions")? {
                if optional(r.get("account_move_id").ok_or(VALUATION)?)? != 0 {
                    return Err(VALUATION);
                }
            }
        }
        let staged = &plan.snapshot["partial"];
        let all = |name: &str| -> Checked<Index<'a>> {
            let mut out = index(dates, name, plan.company, false)?;
            for (id, row) in index(staged, name, plan.company, false)? {
                if out.insert(id, row).is_some() {
                    return Err(BINDING);
                }
            }
            Ok(out)
        };
        let mut picks = HashMap::new();
        let mut returns = HashMap::new();
        for r in rows(plan.snapshot, "physical_returns")? {
            if id(&r["company"])? != plan.company
                || returns.insert(id(&r["target"])?, key(&r["xid"])?).is_some()
            {
                return Err(BINDING);
            }
        }
        let expected = index(dates, "expected", plan.company, false)?;
        for (i, p) in all("pickings")? {
            let xid = match returns.remove(&i) {
                Some(x) if optional(&p["return_id"])? != 0 => x,
                None if optional(&p["return_id"])? == 0 => key(&p["xid"])?,
                _ => return Err(REVERSE),
            };
            if !matches!(
                p["state"].as_str(),
                Some("done" | "assigned" | "draft" | "confirmed" | "waiting")
            ) || (p["state"] == "done") != expected.contains_key(&i)
                || !rows(p, "backorder_ids")?.is_empty()
                || picks.insert(xid, p).is_some()
            {
                return Err(PREFIX);
            }
        }
        if !returns.is_empty() {
            return Err(BINDING);
        }
        Ok(Self {
            picks,
            moves: all("moves")?,
            lines: all("move_lines")?,
            dates: expected,
            pending: rows(dates, "pending")?.iter(),
            transfer_ids: HashMap::new(),
        })
    }

    fn inspect(
        &mut self,
        plan: &Plan<'a>,
        event: &mut Event<'a>,
        mut original: Option<&mut Event<'a>>,
        actions: &mut Actions,
    ) -> Checked<bool> {
        let row = event.row;
        let name = key(&row["transfer"])?;
        let xid = plan.xid("native_physical_transfer", name)?;
        let pick = self.picks.remove(xid.as_str());
        let done = pick.is_some_and(|p| p["state"] == "done");
        if done {
            if actions.resume + actions.create > 0 {
                return Err(PREFIX);
            }
            actions.done += 1;
        } else {
            if plan.reconcile || self.pending.next() != Some(&row["date"]) {
                return Err(PREFIX);
            }
            if pick.is_some() {
                actions.resume += 1;
            } else {
                actions.create += 1;
                actions.returns += usize::from(original.is_some());
            }
        }
        let mut children = HashMap::new();
        let mut generated = HashMap::new();
        let mut details = HashMap::new();
        let route = |v: &Value| -> Checked<bool> {
            Ok(id(&v["location_id"])? == id(&row["from"])?
                && id(&v["location_dest_id"])? == id(&row["to"])?)
        };
        if let Some(p) = pick {
            let pid = id(&p["id"])?;
            if !route(p)? || id(&p["picking_type_id"])? != id(&row["operation"])? {
                return Err(ROUTE);
            }
            if original.is_some() {
                if self
                    .transfer_ids
                    .get(key(&row["return_transfer"])?)
                    .copied()
                    != Some(id(&p["return_id"])?)
                {
                    return Err(REVERSE);
                }
            } else if optional(&p["return_id"])? != 0 || p["origin"] != name {
                return Err(BINDING);
            }
            if done && self.dates.remove(&pid).ok_or(PREFIX)?["effective"] != row["date"] {
                return Err(PREFIX);
            }
            self.transfer_ids.insert(name, pid);
            for mid in members(&p["move_ids"])? {
                let m = self.moves.remove(&mid).ok_or(BINDING)?;
                if id(&m["picking_id"])? != pid || !route(m)? {
                    return Err(ROUTE);
                }
                if original.is_some() {
                    if generated
                        .insert(id(&m["origin_returned_move_id"])?, m)
                        .is_some()
                    {
                        return Err(REVERSE);
                    }
                } else if optional(&m["origin_returned_move_id"])? != 0
                    || children.insert(key(&m["xid"])?, m).is_some()
                {
                    return Err(BINDING);
                }
            }
            for line in members(&p["move_line_ids"])? {
                let r = self.lines.remove(&line).ok_or(BINDING)?;
                if id(&r["picking_id"])? != pid
                    || !route(r)?
                    || details.insert(key(&r["xid"])?, r).is_some()
                {
                    return Err(BINDING);
                }
            }
        }
        // The return action creates one child per original move. A split
        // by lot must use distinct detail lines of that same child.
        let mut reversed = HashSet::new();
        for (name, m) in &mut event.moves {
            let stored = if let Some(old) = original.as_mut() {
                let origin = m.origin.ok_or(REVERSE)?;
                if !reversed.insert(origin) {
                    return Err(REVERSE);
                }
                let prior = old.moves.get_mut(origin).ok_or(REVERSE)?;
                if prior.product != m.product || prior.unit != m.unit {
                    return Err(REVERSE);
                }
                for (lot, q) in &m.available {
                    let left = prior.available.get_mut(lot).ok_or(REVERSE)?;
                    if *left < *q {
                        return Err(REVERSE);
                    }
                    *left -= *q;
                }
                if pick.is_some() {
                    Some(
                        generated
                            .remove(&prior.target.ok_or(REVERSE)?)
                            .ok_or(REVERSE)?,
                    )
                } else {
                    None
                }
            } else {
                children.remove(plan.xid("native_physical_move", name)?.as_str())
            };
            let same_product = |r: &Value| -> Checked<bool> {
                Ok(id(&r["product_id"])? == m.product && id(&r["uom_id"])? == m.unit)
            };
            if let Some(r) = stored {
                let demand = quantity(&r["product_uom_qty"])?;
                if !same_product(r)? {
                    return Err(DIMENSION);
                }
                if original.is_some() && !done && demand == 0 {
                    actions.demand += 1;
                } else if demand != m.total {
                    return Err(QUANTITY);
                }
                m.target = Some(id(&r["id"])?);
            } else if done {
                return Err(BINDING);
            } else if original.is_none() {
                actions.moves += 1;
            }
            for line in &m.lines {
                if let Some(r) = details.remove(
                    plan.xid("native_physical_line", key(&line["line"])?)?
                        .as_str(),
                ) {
                    if !same_product(r)?
                        || m.target != Some(id(&r["move_id"])?)
                        || optional(&r["lot_id"])? != optional(&line["lot"])?
                        || quantity(&r["quantity"])? != quantity(&line["quantity"])?
                        || r["picked"] != true
                    {
                        return Err(BINDING);
                    }
                } else if done {
                    return Err(BINDING);
                } else {
                    actions.lines += 1;
                }
            }
        }
        if !children.is_empty() || !details.is_empty() || !generated.is_empty() {
            return Err(BINDING);
        }
        Ok(done)
    }
    fn finish(self) -> Checked<()> {
        if !self.picks.is_empty()
            || !self.moves.is_empty()
            || !self.lines.is_empty()
            || !self.dates.is_empty()
            || self.pending.len() != 0
        {
            return Err(BINDING);
        }
        Ok(())
    }
}
