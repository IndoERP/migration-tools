//! Plan adoption of an existing recognition schedule. Compare frozen evidence
//! separately from operational progress so later postings do not rewrite history.
use super::issued_installments::{Decision, Plan, alias, amount, day, digest, same};
use super::{Checked, positive};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};

const INPUT: &str = "Expected a complete issued recognition schedule for one company.";
const CONTROL: &str = "Recognition dates, posting order or signed totals do not agree.";
const BINDING: &str = "Review original schedule, journal and source item identities.";
const RECEIPT: &str = "Retained recognition evidence or issued period membership differs.";
const PROGRESS: &str = "Journal state, posting progress or the next recognition date differs.";
const STOP: &str = "Stop and review the recognition checkpoint and database generation.";

fn id(v: &Value) -> Checked<usize> {
    positive(v).map_err(|_| BINDING)
}
fn items<'a>(v: &'a Value, k: &str) -> Checked<&'a [Value]> {
    v[k].as_array().map(Vec::as_slice).ok_or(INPUT)
}

// The shared parser bounds each nonzero input to 29 integral and 28
// fractional places. Both limbs fit easily for the maximum 1000 periods.
#[derive(Default, PartialEq)]
struct Absolute {
    whole: u128,
    minor: u128,
}
impl Absolute {
    fn add(&mut self, amount: &str) -> Checked<()> {
        const BASE: u128 = 10u128.pow(28);
        let amount = amount.trim_start_matches('-');
        let (whole, fraction) = amount.split_once('.').unwrap_or((amount, ""));
        self.whole += whole.parse::<u128>().map_err(|_| CONTROL)?;
        if !fraction.is_empty() {
            self.minor += fraction.parse::<u128>().map_err(|_| CONTROL)?
                * 10u128.pow(28 - fraction.len() as u32);
            self.whole += self.minor / BASE;
            self.minor %= BASE;
        }
        Ok(())
    }
    fn matches(&self, amount: &str) -> Checked<bool> {
        let mut total = Self::default();
        total.add(amount)?;
        Ok(*self == total)
    }
}

fn prepare(data: &Value) -> Checked<Value> {
    let s = &data["schedule"];
    let rows = items(data, "periods")?;
    let origins = data["origin_items"].as_object().ok_or(INPUT)?;
    let reference = alias(s["schedule_ref"].as_str().ok_or(INPUT)?)?;
    let debit = id(&s["debit_account"])?;
    let credit = id(&s["credit_account"])?;
    let nominal = id(&s["nominal_periods"])?;
    if s.as_object().is_none_or(|header| header.len() != 8)
        || !(1..=1000).contains(&rows.len())
        || origins.len() > 1000
        || nominal > 1000
        || debit == credit
        || !matches!(s["state"].as_str(), Some("open" | "closed" | "disabled"))
    {
        return Err(INPUT);
    }
    let mut origin_ids = HashSet::new();
    let mut origin_refs = BTreeSet::new();
    for (name, value) in origins {
        if !origin_ids.insert(id(value)?) {
            return Err(BINDING);
        }
        origin_refs.insert(alias(name)?);
    }
    let basis = amount(&s["basis"], true)?;
    let remaining = amount(&s["remaining"], true)?;
    let mut total = Absolute::default();
    let mut pending = Absolute::default();
    let mut dates = Vec::with_capacity(rows.len());
    let mut refs = Vec::with_capacity(rows.len());
    let mut amounts = Vec::with_capacity(rows.len());
    let mut ids = HashSet::new();
    let mut names = HashSet::new();
    let mut posted = 0;
    for (index, row) in rows.iter().enumerate() {
        if row.as_object().is_none_or(|period| period.len() != 5) {
            return Err(INPUT);
        }
        let name = alias(row["move_ref"].as_str().ok_or(INPUT)?)?;
        let date = day(&row["date"])?;
        let value = amount(&row["amount"], true)?;
        if !ids.insert(id(&row["move_id"])?) || !names.insert(name) {
            return Err(BINDING);
        }
        if dates.last().is_some_and(|prev| *prev >= date) || value == "0" || value.starts_with('-')
        {
            return Err(CONTROL);
        }
        total.add(&value)?;
        match row["posted"].as_bool() {
            Some(true) if posted == index => posted += 1,
            Some(false) => pending.add(&value)?,
            _ => return Err(CONTROL),
        }
        dates.push(date);
        refs.push(name);
        amounts.push(value);
    }
    if (s["state"] == "closed" && posted != rows.len())
        || !total.matches(&basis)?
        || !pending.matches(&remaining)?
        || (remaining != "0" && basis.starts_with('-') != remaining.starts_with('-'))
    {
        return Err(CONTROL);
    }
    Ok(json!({
        "ids":[id(&s["schedule_id"])?],"schedule_ref":reference,
        "move_refs":refs,"dates":dates,"amounts":amounts,"posted_count":posted,
        "original_state":s["state"],"original_basis":basis,"original_remaining":remaining,
        "nominal_periods":nominal,"issued_debit_account_id":debit,"issued_credit_account_id":credit,
        "origin_refs":origin_refs
    }))
}

fn readback(data: &Value, body: &Value, snapshot: &Value) -> Checked<Option<(usize, String)>> {
    let bindings = &snapshot["bindings"];
    let entry = &snapshot["entry"];
    let source = &data["schedule"];
    let periods = items(data, "periods")?;
    let currency = id(&entry["currency_id"])?;
    let journal = id(&entry["journal_id"])?;
    let name = body["schedule_ref"].as_str().ok_or(BINDING)?;
    if entry["company_id"] != data["target_company"]
        || entry["id"] != source["schedule_id"]
        || bindings["account.recurring.entry"]
            .as_object()
            .is_none_or(|m| m.len() != 1)
        || bindings["account.recurring.entry"][name] != entry["id"]
        || bindings["account.move"]
            .as_object()
            .is_none_or(|m| m.len() != periods.len())
        || bindings["account.move.line"] != data["origin_items"]
    {
        return Err(BINDING);
    }
    let mut moves = HashMap::new();
    for m in items(snapshot, "moves")? {
        if moves.insert(id(&m["id"])?, m).is_some() {
            return Err(BINDING);
        }
    }
    let evidence = entry.get("issued_schedule").ok_or(RECEIPT)?;
    let bound = !(evidence.is_null()
        || evidence == false
        || evidence.as_object().is_some_and(|v| v.is_empty()));
    let original = body["posted_count"].as_u64().ok_or(INPUT)? as usize;
    let progress = if bound {
        let current = entry["posted_periods"].as_u64().ok_or(PROGRESS)?;
        if current > periods.len() as u64
            || current < original as u64
            || (source["state"] == "disabled" && current != original as u64)
        {
            return Err(PROGRESS);
        }
        current as usize
    } else {
        original
    };
    for (i, row) in periods.iter().enumerate() {
        let movement = moves.remove(&id(&row["move_id"])?).ok_or(BINDING)?;
        let alias = row["move_ref"].as_str().ok_or(BINDING)?;
        if bindings["account.move"][alias] != movement["id"]
            || movement["company_id"] != entry["company_id"]
            || id(&movement["currency_id"])? != currency
            || id(&movement["journal_id"])? != journal
            || movement["date"] != row["date"]
            || movement["move_type"] != "entry"
            || movement["state"] != if i < progress { "posted" } else { "draft" }
        {
            return Err(PROGRESS);
        }
    }
    if !moves.is_empty() {
        return Err(BINDING);
    }
    let rows = items(snapshot, "periods")?;
    let ids = items(entry, "issued_period_ids")?;
    let origin_ids = items(entry, "issued_origin_ids")?;
    if !bound {
        if !rows.is_empty() || !ids.is_empty() || !origin_ids.is_empty() {
            return Err(RECEIPT);
        }
        return Ok(None);
    }
    let state = if source["state"] == "disabled" {
        "disabled"
    } else if progress == periods.len() {
        "done"
    } else {
        "running"
    };
    let current_move = entry.get("last_move_id").ok_or(PROGRESS)?;
    let next = entry.get("next_date").ok_or(PROGRESS)?;
    if entry["state"] != state
        || (progress == 0 && !current_move.is_null() && current_move != false)
        || (progress != 0 && *current_move != periods[progress - 1]["move_id"])
        || (state == "running" && *next != periods[progress]["date"])
        || (state != "running" && !next.is_null() && next != false)
    {
        return Err(PROGRESS);
    }
    for (stored, expected) in [
        ("schedule", "schedule_ref"),
        ("original_state", "original_state"),
        ("original_posted", "posted_count"),
        ("nominal_periods", "nominal_periods"),
        ("issued_debit", "issued_debit_account_id"),
        ("issued_credit", "issued_credit_account_id"),
        ("moves", "move_refs"),
        ("dates", "dates"),
        ("origins", "origin_refs"),
    ] {
        if evidence[stored] != body[expected] {
            return Err(RECEIPT);
        }
    }
    same(
        &evidence["signed_basis"],
        body["original_basis"].as_str().ok_or(CONTROL)?,
    )?;
    same(
        &evidence["signed_remaining"],
        body["original_remaining"].as_str().ok_or(CONTROL)?,
    )?;
    let mut origins = origin_ids.iter().map(id).collect::<Checked<Vec<_>>>()?;
    let mut expected = data["origin_items"]
        .as_object()
        .ok_or(INPUT)?
        .values()
        .map(id)
        .collect::<Checked<Vec<_>>>()?;
    origins.sort_unstable();
    expected.sort_unstable();
    if origins != expected
        || [rows.len(), ids.len(), items(evidence, "amounts")?.len()]
            .iter()
            .any(|&n| n != periods.len())
    {
        return Err(RECEIPT);
    }
    let mut members = ids.iter().map(id).collect::<Checked<HashSet<_>>>()?;
    let mut ordered = vec![0; periods.len()];
    for row in rows {
        let i = id(&row["sequence"])? - 1;
        let p = periods.get(i).ok_or(RECEIPT)?;
        let pid = id(&row["id"])?;
        if !members.remove(&pid)
            || ordered[i] != 0
            || row["entry_id"] != entry["id"]
            || row["date"] != p["date"]
            || row["move_id"] != p["move_id"]
            || row["original_posted"] != p["posted"]
        {
            return Err(RECEIPT);
        }
        ordered[i] = pid;
        let expected = body["amounts"][i].as_str().ok_or(CONTROL)?;
        same(&evidence["amounts"][i], expected)?;
        same(&row["amount"], expected)?;
    }
    // Future posting advances the cursor but cannot change this receipt.
    Ok(Some((
        progress,
        digest(json!([evidence, origins, ordered]))?,
    )))
}

/// Build a private action proposal and check the saved evidence. No network
/// access, mutation, or authorization to apply the schedule is implied.
pub fn plan(data: &Value) -> Checked<Plan> {
    let company = id(&data["target_company"])?;
    if data["kind"] != "issued_recognition"
        || data.get("schedules").is_some()
        || data["target_generation"]
            .as_str()
            .is_none_or(|s| s.trim().is_empty())
    {
        return Err(INPUT);
    }
    let body = prepare(data)?;
    let action = "action_adopt_issued_schedule";
    let before = &data["before"];
    let prior = readback(data, &body, before)?;
    let plan_sha256 = digest(json!([
        "issued-recognition-v1",
        data["target_generation"],
        company,
        before["entry"]["currency_id"],
        before["entry"]["journal_id"],
        action,
        body,
        before["bindings"]
    ]))?;
    let (decision, receipt_sha256) = match data.get("after") {
        Some(after) => {
            if before["bindings"] != after["bindings"]
                || ["currency_id", "journal_id"]
                    .iter()
                    .any(|&k| before["entry"][k] != after["entry"][k])
            {
                return Err(BINDING);
            }
            let (current, receipt) = readback(data, &body, after)?.ok_or(RECEIPT)?;
            let decision = if let Some((prior, old)) = prior {
                if old != receipt || prior > current {
                    return Err(PROGRESS);
                }
                Decision::Existing
            } else {
                Decision::Verified
            };
            (decision, Some(receipt))
        }
        None => match prior {
            Some((_, receipt)) => (Decision::Existing, Some(receipt)),
            None => (Decision::Planned, None),
        },
    };
    if let Some(cp) = data.get("checkpoint") {
        if cp["plan_sha256"] != plan_sha256 || receipt_sha256.is_none() {
            return Err(STOP);
        }
        match cp["state"].as_str() {
            Some("attempted") if cp.get("receipt_sha256").is_none() => {}
            Some("verified") if cp["receipt_sha256"].as_str() == receipt_sha256.as_deref() => {}
            _ => return Err(STOP),
        }
    }
    Ok(Plan {
        company,
        action,
        body,
        plan_sha256,
        receipt_sha256,
        decision,
    })
}

pub(super) fn check(data: &Value) -> Result<String, String> {
    let source = match data.get("schedules") {
        Some(_) if data.as_object().is_none_or(|outer| outer.len() != 4) => {
            return Err(INPUT.into());
        }
        Some(value) => value
            .as_array()
            .filter(|rows| !rows.is_empty())
            .map(Vec::as_slice)
            .ok_or(INPUT)?,
        None => std::slice::from_ref(data),
    };
    let mut ids = HashSet::new();
    let mut refs = HashSet::new();
    let mut moves = HashSet::new();
    let (mut periods, mut existing, mut verified) = (0, 0, 0);
    for schedule in source {
        let p = plan(schedule)?;
        if schedule["target_company"] != data["target_company"]
            || schedule["target_generation"] != data["target_generation"]
            || !ids.insert(id(&schedule["schedule"]["schedule_id"])?)
            || !refs.insert(schedule["schedule"]["schedule_ref"].as_str().ok_or(INPUT)?)
        {
            return Err(BINDING.into());
        }
        for row in items(schedule, "periods")? {
            if !moves.insert(id(&row["move_id"])?) {
                return Err(BINDING.into());
            }
            periods += 1;
        }
        match p.decision {
            Decision::Existing => existing += 1,
            Decision::Verified => verified += 1,
            Decision::Planned => {}
        }
    }
    Ok(format!(
        "Schedules {} · Periods {periods} · Plans {} · Verified {verified} · Existing {existing}",
        ids.len(),
        ids.len() - verified - existing
    ))
}

#[cfg(test)]
mod tests;
