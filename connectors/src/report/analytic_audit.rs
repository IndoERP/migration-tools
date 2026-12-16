//! Compare archived analytic facts with a frozen set of posted journal items,
//! sealed economic facts and their dimension memberships. No network or writes.
use super::{
    Checked,
    analytic::{Accounts, crosswalk},
    issued_installments::day,
};
use amount::{Number, Total};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};

mod amount;
#[cfg(test)]
mod tests;

const SCOPE: &str = "Check the analytic company scope and one-to-one reviewed bindings.";
const JOURNAL: &str = "The posted journal identity, date, account or balance differs.";
const FACT: &str = "Malformed, repeated, unsealed or incorrectly scoped analytic fact.";
const DIM: &str = "Missing, repeated or incorrectly owned analytic dimension.";

fn id(value: &Value) -> Checked<i64> {
    value.as_i64().filter(|n| *n > 0).ok_or(FACT)
}

type Map = HashMap<i64, i64>;
fn bindings(values: &Value) -> Checked<Map> {
    let pairs = values.as_array().ok_or(SCOPE)?;
    let mut map = Map::with_capacity(pairs.len());
    let mut seen = HashSet::with_capacity(pairs.len());
    for pair in pairs {
        let Some([source, target]) = pair.as_array().map(Vec::as_slice) else {
            return Err(SCOPE);
        };
        let target = id(target)?;
        if !seen.insert(target) || map.insert(id(source)?, target).is_some() {
            return Err(SCOPE);
        }
    }
    Ok(map)
}

fn mapped(map: &Map, source: &Value) -> Checked<i64> {
    map.get(&id(source)?).copied().ok_or(SCOPE)
}

fn index<'a>(
    rows: &'a Value,
    company: i64,
    error: &'static str,
) -> Checked<HashMap<i64, &'a Value>> {
    let rows = rows.as_array().ok_or(error)?;
    let mut map = HashMap::with_capacity(rows.len());
    for row in rows {
        if row["company_id"] != company || map.insert(id(&row["id"])?, row).is_some() {
            return Err(error);
        }
    }
    Ok(map)
}

#[derive(PartialEq, Eq, Hash, Clone, Copy)]
struct Signature<'a> {
    date: &'a str,
    name: &'a str,
    amount: Number,
    units: Number,
    account: i64,
    partner: Option<i64>,
}

fn signature(
    row: &Value,
    amount: Number,
    account: i64,
    partner: Option<i64>,
) -> Checked<Signature<'_>> {
    Ok(Signature {
        date: day(&row["date"]).map_err(|_| FACT)?,
        name: row["name"].as_str().ok_or(FACT)?,
        amount: amount.key(),
        units: Number::parse(&row["unit_amount"])?.key(),
        account,
        partner,
    })
}

#[derive(Default)]
struct Candidates {
    source: Vec<(i64, Number)>,
    native: Vec<(i64, i64)>,
}

#[derive(Default, Serialize)]
struct Counts {
    journal_items: usize,
    verified: usize,
    ambiguous: usize,
    unmatched: usize,
    unpaired_native_dimensions: usize,
    unmatched_economic_totals: usize,
    unmatched_axis_totals: usize,
}
impl Counts {
    fn matched(&self) -> bool {
        self.ambiguous == 0
            && self.unmatched == 0
            && self.unpaired_native_dimensions == 0
            && self.unmatched_economic_totals == 0
            && self.unmatched_axis_totals == 0
    }
}

struct Audit<'a> {
    source_company: i64,
    target_company: i64,
    items: Map,
    ledger: Map,
    partners: Map,
    axes: Accounts,
    journals: HashMap<i64, &'a Value>,
    facts: HashMap<i64, Vec<&'a Value>>,
    dimensions: HashMap<i64, &'a Value>,
    seen: HashSet<i64>,
    counts: Counts,
}

impl<'a> Audit<'a> {
    fn open(data: &'a Value) -> Checked<Self> {
        let source_company = id(&data["source_company"])?;
        let target_company = id(&data["target_company"])?;
        let walk = &data["crosswalk"];
        let axes = crosswalk(walk, source_company, target_company).ok_or(SCOPE)?;
        let journals = index(&data["journals"], target_company, JOURNAL)?;
        let mut facts = HashMap::<_, Vec<_>>::new();
        let mut last = 0;
        for row in data["facts"].as_array().ok_or(FACT)? {
            let tid = id(&row["move_line_id"])?;
            let fid = id(&row["id"])?;
            if fid <= last
                || !journals.contains_key(&tid)
                || row["company_id"] != target_company
                || row["sealed"] != true
                || row["active"] != true
            {
                return Err(FACT);
            }
            facts.entry(tid).or_default().push(row);
            last = fid;
        }
        Ok(Self {
            source_company,
            target_company,
            axes,
            journals,
            facts,
            dimensions: index(&data["dimensions"], target_company, DIM)?,
            items: bindings(&walk["journal_items"])?,
            ledger: bindings(&walk["general_accounts"])?,
            partners: bindings(&walk["partners"])?,
            seen: HashSet::new(),
            counts: Counts::default(),
        })
    }

    fn compare(&mut self, row: &'a Value, detail: bool) -> Checked<Option<Value>> {
        let sid = id(&row["source_item"])?;
        let tid = mapped(&self.items, &row["source_item"])?;
        let journal = self.journals.remove(&tid).ok_or(JOURNAL)?;
        let balance = Number::parse(&row["balance"])?;
        if row["source_company"] != self.source_company
            || row["parent_state"] != "posted"
            || journal["parent_state"] != "posted"
            || journal["account_id"] != mapped(&self.ledger, &row["source_account"])?
            || day(&row["date"]).map_err(|_| JOURNAL)? != journal["date"]
            || balance.key() != Number::parse(&journal["balance"])?.key()
        {
            return Err(JOURNAL);
        }
        let signed = Total::default().minus(Total::from(balance));
        let mut economic = Total::default();
        let mut totals = BTreeMap::<i64, (Total, Total)>::new();
        let mut groups = HashMap::<_, Candidates>::new();
        let native = self.facts.remove(&tid).unwrap_or_default();
        for fact in &native {
            let amount = Number::parse(&fact["amount"])?;
            economic.add(amount);
            let partner = match fact.get("partner_id").ok_or(FACT)? {
                Value::Null | Value::Bool(false) => None,
                other => Some(id(other)?),
            };
            let sig = signature(fact, amount, id(&fact["general_account_id"])?, partner)?;
            let fid = id(&fact["id"])?;
            let mut seen = HashSet::new();
            for raw in fact["dimension_ids"]
                .as_array()
                .filter(|v| !v.is_empty())
                .ok_or(DIM)?
            {
                let did = id(raw)?;
                let dim = self.dimensions.remove(&did).ok_or(DIM)?;
                let axis = id(&dim["account_id"])?;
                if dim["line_id"] != fid || !seen.insert(axis) {
                    return Err(DIM);
                }
                totals.entry(axis).or_default().1.add(amount);
                groups
                    .entry((axis, sig))
                    .or_default()
                    .native
                    .push((fid, did));
            }
        }
        for fact in row["facts"].as_array().ok_or(FACT)? {
            let fid = id(&fact["id"])?;
            if !self.seen.insert(fid)
                || fact["source_company"] != self.source_company
                || fact["source_item"] != sid
            {
                return Err(FACT);
            }
            let axis = self.axes.get(&id(&fact["source_axis"])?).ok_or(SCOPE)?.0;
            let partner = match fact.get("source_partner").ok_or(FACT)? {
                Value::Null => None,
                other => Some(mapped(&self.partners, other)?),
            };
            let amount = Number::parse(&fact["amount"])?;
            let sig = signature(
                fact,
                amount,
                mapped(&self.ledger, &fact["source_account"])?,
                partner,
            )?;
            totals.entry(axis).or_default().0.add(amount);
            groups
                .entry((axis, sig))
                .or_default()
                .source
                .push((fid, amount));
        }

        let mut pairs = BTreeMap::new();
        let mut unpaired = Vec::new();
        let counts = &mut self.counts;
        for ((axis, _), group) in groups {
            let n = group.source.len();
            let (status, matched) = match group.native.as_slice() {
                [] => {
                    counts.unmatched += n;
                    ("unmatched", None)
                }
                [one] if n == 1 => {
                    counts.verified += 1;
                    ("verified", Some(*one))
                }
                candidates => {
                    counts.ambiguous += n;
                    counts.unpaired_native_dimensions += candidates.len();
                    if detail {
                        unpaired.extend(candidates.iter().map(|&(_, dim)| dim));
                    }
                    ("ambiguous", None)
                }
            };
            if detail {
                for (source, amount) in group.source {
                    let mut pair = json!({"source_fact":source,"target_axis":axis,"source_amount":Total::from(amount).text(),"status":status});
                    if let Some((fact, dim)) = matched {
                        pair["target_fact"] = json!(fact);
                        pair["target_dimension"] = json!(dim);
                    }
                    pairs.insert(source, pair);
                }
            }
        }
        counts.journal_items += 1;
        counts.unmatched_economic_totals += usize::from(!signed.minus(economic).zero());
        let mut dimensions = Vec::new();
        for (axis, (source, target)) in totals {
            let delta = source.minus(target);
            counts.unmatched_axis_totals += usize::from(!delta.zero());
            if detail {
                dimensions.push(json!({"target_axis":axis,"source":source.text(),"native":target.text(),"difference":delta.text()}));
            }
        }
        if !detail {
            return Ok(None);
        }
        unpaired.sort_unstable();
        Ok(Some(json!({
            "source_item":sid,"target_item":tid,"source_company":self.source_company,"target_company":self.target_company,
            "source_signed_journal":signed.text(),"native_economic_amount":economic.text(),"native_fact_count":native.len(),
            "unpaired_native_dimensions":unpaired,"dimensions":dimensions,"pairs":pairs.into_values().collect::<Vec<_>>()
        })))
    }
}

fn run(data: &Value, detail: bool) -> Checked<(Counts, Vec<Value>)> {
    if data["kind"] != "analytic_audit" {
        return Err(SCOPE);
    }
    let source = data["source"]
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or(JOURNAL)?;
    let mut audit = Audit::open(data)?;
    let mut rows = Vec::new();
    for item in source {
        if let Some(row) = audit.compare(item, detail)? {
            rows.push(row);
        }
    }
    if !audit.journals.is_empty() || !audit.facts.is_empty() {
        return Err(JOURNAL);
    }
    if !audit.dimensions.is_empty() {
        return Err(DIM);
    }
    Ok((audit.counts, rows))
}

/// Private operator evidence for each journal item. Contains identifiers and
/// amounts and must never be forwarded to Studio messages or ordinary logs.
pub fn audit(data: &Value) -> Result<Value, String> {
    let (counts, rows) = run(data, true)?;
    Ok(
        json!({"operation":"audit-analytic","target_company":data["target_company"],"matched":counts.matched(),"counts":counts,"rows":rows}),
    )
}

pub(super) fn check(data: &Value) -> Result<String, String> {
    let (c, _) = run(data, false)?;
    if !c.matched() {
        return Err(format!(
            "Analytic facts · Unmatched {} · Ambiguous {} · Unpaired dimensions {} · Axis differences {} · Economic differences {}",
            c.unmatched,
            c.ambiguous,
            c.unpaired_native_dimensions,
            c.unmatched_axis_totals,
            c.unmatched_economic_totals
        ));
    }
    Ok(format!(
        "Journal items {} · Analytic observations verified {}",
        c.journal_items, c.verified
    ))
}
