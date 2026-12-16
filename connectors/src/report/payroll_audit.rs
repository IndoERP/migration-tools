//! Intersect candidate control rules across every final slip in a structure.
//! Never run a salary expression or expose source amounts in a summary.
use super::{
    Checked,
    issued_installments::{amount, checkpoint, day, digest},
    parse, positive,
};
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
};

const SCOPE: &str = "Review the payroll company, cutoff, slip and reference identities.";
const CHILD: &str = "Missing, duplicate or unrelated payroll detail.";
const RULE: &str = "Check payroll rule references, amounts and header evidence.";
const TOTALS: [(&str, &str); 3] = [
    ("gross_amount", "bruto_amount"),
    ("net_amount", "net_wage"),
    ("source_tax_amount", "pph21_amount"),
];
const KINDS: [(&str, &str); 3] = [
    ("line", "line_ids"),
    ("input", "input_line_ids"),
    ("work", "worked_days_line_ids"),
];

fn key(value: &Value) -> Checked<String> {
    if let Some(id) = value.as_str() {
        if id
            .parse::<u64>()
            .ok()
            .is_some_and(|n| n > 0 && n.to_string() == id)
        {
            return Ok(id.into());
        }
        return Err(SCOPE);
    }
    Ok(positive(value)?.to_string())
}

fn number(v: &Value) -> Checked<String> {
    let mut s = amount(v, false).map_err(|_| RULE)?;
    if s.contains('.') {
        s.truncate(s.trim_end_matches('0').trim_end_matches('.').len());
    }
    Ok(s)
}

type Matches<'a> = BTreeSet<(&'a str, &'a str, i8)>;
#[derive(Default)]
struct Cohort<'a> {
    count: usize,
    nonzero: BTreeMap<&'static str, usize>,
    controls: BTreeMap<&'static str, Matches<'a>>,
}

impl<'a> Cohort<'a> {
    fn include(&mut self, source: &Value, rows: &[&'a Value]) -> Checked<()> {
        self.count += 1;
        let mut rules = HashMap::new();
        for r in rows {
            if r["kind"] != "line" {
                continue;
            }
            let rule = r["rule_ref"]
                .as_str()
                .and_then(|s| s.strip_prefix("rule:"))
                .filter(|s| {
                    s.parse::<u64>()
                        .is_ok_and(|id| id > 0 && id.to_string() == *s)
                })
                .ok_or(RULE)?;
            let code = r["code"].as_str().ok_or(RULE)?;
            let n = number(&r["amount"])?;
            // A repeated rule can never establish a unique header control.
            rules
                .entry(rule)
                .and_modify(|entry| *entry = None)
                .or_insert(Some((code, n)));
        }
        for (field, original) in TOTALS {
            let mut found = Matches::new();
            let raw = &source[original];
            if !raw.is_null() && *raw != false {
                let n = number(raw)?;
                if n != "0" {
                    *self.nonzero.entry(field).or_default() += 1;
                }
                for (&rule, entry) in &rules {
                    if let Some((code, actual)) = entry {
                        if *actual == n {
                            found.insert((rule, *code, 1));
                        }
                        if actual.strip_prefix('-') == Some(n.as_str())
                            || n.strip_prefix('-') == Some(actual.as_str())
                            || (*actual == "0" && n == "0")
                        {
                            found.insert((rule, *code, -1));
                        }
                    }
                }
            }
            self.controls
                .entry(field)
                .and_modify(|prior| prior.retain(|k| found.contains(k)))
                .or_insert(found);
        }
        Ok(())
    }
    fn result(self) -> Value {
        let mut candidates = json!({});
        for (field, options) in self.controls {
            candidates[field] = Value::Array(
                options
                    .into_iter()
                    .filter(|_| self.nonzero.contains_key(field))
                    .map(|(rule, code, sign)| json!({"rule":rule,"code":code,"sign":sign}))
                    .collect(),
            );
        }
        json!({"finalized":self.count,"nonzero":self.nonzero,"candidates":candidates})
    }
}

/// Return private rule candidates. Approval of any mapping is a separate decision.
pub fn audit(data: &Value) -> Checked<Value> {
    let company = positive(&data["company"])?;
    let cutoff = day(&data["cutoff"]).map_err(|_| SCOPE)?;
    if data["kind"] != "payroll_audit" {
        return Err(SCOPE);
    }
    let mut details = HashMap::<String, Vec<&Value>>::new();
    let mut kinds = BTreeMap::<&str, usize>::new();
    let mut seen = HashSet::new();
    for r in data["details"].as_array().ok_or(CHILD)? {
        let name = r["id"].as_str().ok_or(CHILD)?;
        let kind = r["kind"].as_str().ok_or(CHILD)?;
        if r["company_id"] != company
            || !seen.insert(name)
            || !KINDS.iter().any(|(k, _)| *k == kind)
        {
            return Err(CHILD);
        }
        details.entry(key(&r["slip"])?).or_default().push(r);
        *kinds.entry(kind).or_default() += 1;
    }
    let mut states = BTreeMap::<&str, usize>::new();
    let mut structures = BTreeMap::<String, Cohort>::new();
    let mut slips = HashSet::new();
    for row in data["slips"].as_array().ok_or(SCOPE)? {
        let sid = key(&row["id"])?;
        let state = row["state"]
            .as_str()
            .filter(|x| !x.is_empty())
            .ok_or(SCOPE)?;
        if row["company_id"] != company
            || day(&row["date_to"]).map_err(|_| SCOPE)? > cutoff
            || !slips.insert(sid.clone())
        {
            return Err(SCOPE);
        }
        *states.entry(state).or_default() += 1;
        let source = match &row["evidence"] {
            Value::String(s) => Cow::Owned(parse(s.as_bytes()).map_err(|_| RULE)?),
            v @ Value::Object(_) => Cow::Borrowed(v),
            _ => return Err(RULE),
        };
        if let Some(owner) = source.get("company_id") {
            let owner = if owner.is_array() { &owner[0] } else { owner };
            if positive(owner)? != company {
                return Err(SCOPE);
            }
        }
        if let Some(id) = source.get("id")
            && key(id)? != sid
        {
            return Err(SCOPE);
        }
        if ["state", "date_to"]
            .iter()
            .any(|k| source.get(*k).is_some_and(|value| *value != row[*k]))
        {
            return Err(SCOPE);
        }
        let mut expected = HashSet::new();
        for (kind, field) in KINDS {
            for id in source[field].as_array().ok_or(CHILD)? {
                if !expected.insert(format!("{kind}:{}", key(id)?)) {
                    return Err(CHILD);
                }
            }
        }
        let rows = details.remove(&sid).unwrap_or_default();
        for child in &rows {
            let id = child["id"].as_str().ok_or(CHILD)?;
            if !expected.remove(id) || id.split_once(':').map(|v| v.0) != child["kind"].as_str() {
                return Err(CHILD);
            }
        }
        if !expected.is_empty() {
            return Err(CHILD);
        }
        if matches!(state, "done" | "paid") {
            let structure = match source.get("struct_id").ok_or(SCOPE)? {
                Value::Bool(false) | Value::Null => "unassigned".into(),
                Value::Array(a) => key(a.first().ok_or(SCOPE)?)?,
                id => key(id)?,
            };
            structures
                .entry(structure)
                .or_default()
                .include(&source, &rows)?;
        }
    }
    if !details.is_empty() {
        return Err(CHILD);
    }
    let mut references = HashSet::new();
    let mut journals = 0;
    for r in data["references"].as_array().ok_or(SCOPE)? {
        let id = r["id"].as_str().filter(|s| !s.is_empty()).ok_or(SCOPE)?;
        if r["company_id"] != company
            || !references.insert(id)
            || id.split_once(':').map(|v| v.0) != r["kind"].as_str()
        {
            return Err(SCOPE);
        }
        journals += usize::from(r["kind"] == "journal");
    }
    let structures = structures
        .into_iter()
        .map(|(id, c)| (id, c.result()))
        .collect::<BTreeMap<_, _>>();
    let out = json!({"cutoff":cutoff,"states":states,"details":kinds,"journal_entries":journals,"structures":structures});
    if data.get("checkpoint").is_some() {
        let plan = digest(json!([
            "payroll-audit-v1",
            company,
            cutoff,
            data["slips"],
            data["details"],
            data["references"]
        ]))?;
        checkpoint(data, &plan, Some(&digest(out.clone())?))?;
    }
    Ok(out)
}

pub(super) fn check(data: &Value) -> Result<String, String> {
    let result = audit(data)?;
    let structures = result["structures"].as_object().ok_or(SCOPE)?;
    let finalized: u64 = structures
        .values()
        .filter_map(|s| s["finalized"].as_u64())
        .sum();
    Ok(format!(
        "Review only · Final slips {finalized} · Structures {} · Journal references {}",
        structures.len(),
        result["journal_entries"]
    ))
}

#[cfg(test)]
mod tests;
