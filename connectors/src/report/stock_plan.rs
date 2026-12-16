//! Plan a single company's next inventory steps from a frozen profile, the
//! relevant checkpoint rows and an independent, read-only destination snapshot.
mod movements;
mod opening;
#[cfg(test)]
mod tests;

use super::{Checked, stock_dates, units};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

const SCOPE: &str =
    "Supply one company, archived rows, the scoped checkpoint and the destination stock snapshot.";
const BINDING: &str =
    "A stock identity is missing, duplicated, ambiguous or has changed since the checkpoint.";
const DIMENSION: &str =
    "Check product, inventory unit, tracking, lot, location and company ownership.";
const BALANCE: &str =
    "Stock conflicts with the reviewed counts, reservations or completed transfer prefix.";
const VALUATION: &str =
    "Stock replay requires zero published primary books and no linked valuation entries.";
const QUANTITY: &str = "The stock quantity is invalid or outside exact decimal range.";

type Index<'a> = HashMap<u64, &'a Value>;
type Dimension = (u64, u64, u64);

fn rows<'a>(v: &'a Value, name: &str) -> Checked<&'a [Value]> {
    v[name].as_array().map(Vec::as_slice).ok_or(SCOPE)
}
fn key(v: &Value) -> Checked<&str> {
    match v {
        Value::String(s) if !s.trim().is_empty() => Ok(s),
        Value::Number(n) if n.as_u64().is_some_and(|v| v > 0) => Ok(n.as_str()),
        _ => Err(BINDING),
    }
}
fn id(v: &Value) -> Checked<u64> {
    let s = key(v)?;
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(BINDING);
    }
    s.parse().ok().filter(|i| *i > 0).ok_or(BINDING)
}
fn optional(v: &Value) -> Checked<u64> {
    match v {
        Value::Null | Value::Bool(false) => Ok(0),
        Value::String(s) if matches!(s.as_str(), "" | "0" | "False" | "None") => Ok(0),
        _ if v == 0 => Ok(0),
        _ => id(v),
    }
}
fn index<'a>(v: &'a Value, name: &str, company: u64, shared: bool) -> Checked<Index<'a>> {
    let records = rows(v, name)?;
    let mut out = HashMap::with_capacity(records.len());
    for row in records {
        let owner = optional(row.get("company_id").ok_or(SCOPE)?)?;
        if (owner != company && !(shared && owner == 0))
            || out.insert(id(&row["id"])?, row).is_some()
        {
            return Err(BINDING);
        }
    }
    Ok(out)
}
fn quantity(v: &Value) -> Checked<i128> {
    units(v, 18).map_err(|_| QUANTITY)
}
const ONE: i128 = 1_000_000_000_000_000_000;
fn digest(v: &impl serde::Serialize) -> Checked<String> {
    let mut hash = Sha256::new();
    serde_json::to_writer(&mut hash, v).map_err(|_| BINDING)?;
    Ok(format!("{:x}", hash.finalize()))
}

struct Plan<'a> {
    config: &'a Value,
    source: &'a str,
    source_company: &'a str,
    company: u64,
    staged: &'a Value,
    snapshot: &'a Value,
    reconcile: bool,
    products: Index<'a>,
    locations: Index<'a>,
    lots: Index<'a>,
    quants: HashMap<Dimension, i128>,
}
impl<'a> Plan<'a> {
    fn new(data: &'a Value) -> Checked<Self> {
        let [c] = rows(data, "companies")? else {
            return Err(SCOPE);
        };
        let company = id(&c["target"])?;
        let target = &data["snapshot"];
        let reconcile = match data["operation"].as_str() {
            Some("dry-run" | "apply" | "resume") => false,
            Some("reconcile") => true,
            _ => return Err(SCOPE),
        };
        if id(&target["company_id"])? != company || target["published_primary_books"] != 0 {
            return Err(VALUATION);
        }
        let mut quants = HashMap::new();
        for row in rows(target, "quants")? {
            let dim = (
                id(&row["product_id"])?,
                id(&row["location_id"])?,
                optional(&row["lot_id"])?,
            );
            if id(&row["company_id"])? != company
                || optional(&row["owner_id"])? != 0
                || optional(&row["package_id"])? != 0
                || quantity(&row["reserved_quantity"])? != 0
                || quants.insert(dim, quantity(&row["quantity"])?).is_some()
            {
                return Err(BALANCE);
            }
        }
        Ok(Self {
            config: data,
            source: key(&data["source_id"])?,
            source_company: key(&c["source"])?,
            company,
            staged: &data["cutover"]["staged"][company.to_string()]["rows"],
            snapshot: target,
            reconcile,
            products: index(target, "products", company, true)?,
            locations: index(target, "locations", company, true)?,
            lots: index(target, "lots", company, true)?,
            quants,
        })
    }
    fn xid(&self, alias: &str, name: &str) -> Checked<String> {
        let sha = digest(&(self.source, self.source_company, alias, [name]))?;
        Ok(format!("__import__.mig_{sha}"))
    }
    fn usage(&self, location: u64) -> Checked<&'a str> {
        self.locations
            .get(&location)
            .and_then(|row| row["usage"].as_str())
            .ok_or(DIMENSION)
    }
    fn tracking(&self, product: u64, lot: u64, unit: Option<u64>) -> Checked<&'a str> {
        let p = self.products.get(&product).ok_or(DIMENSION)?;
        let tracking = p["tracking"].as_str().ok_or(DIMENSION)?;
        let inventory_unit = id(&p["uom_id"])?;
        if p["is_storable"] != true
            || unit.is_some_and(|u| u != inventory_unit)
            || !matches!(tracking, "none" | "lot" | "serial")
            || (tracking == "none") != (lot == 0)
            || (lot != 0 && id(&self.lots.get(&lot).ok_or(DIMENSION)?["product_id"])? != product)
        {
            return Err(DIMENSION);
        }
        Ok(tracking)
    }
    fn dimension(&self, row: &Value) -> Checked<Dimension> {
        let key = (
            id(&row["product"])?,
            id(&row["location"])?,
            optional(&row["lot"])?,
        );
        if self.usage(key.1)? != "internal" {
            return Err(DIMENSION);
        }
        Ok(key)
    }
    fn run(&mut self) -> Checked<String> {
        let variants = opening::variants(self)?;
        let plan = match self.config["companies"][0]["mode"].as_str() {
            Some("opening") if self.config.get("native_stock").is_none() => opening::counts(self)?,
            Some("native") if self.config.get("opening_stock").is_none() => movements::plan(self)?,
            _ => return Err(SCOPE),
        };
        if !self.quants.is_empty() {
            return Err(BALANCE);
        }
        Ok(format!("{plan} · Variant state changes {variants}"))
    }
}

pub(super) fn check(data: &Value) -> Result<String, String> {
    // Shared preflight also checks opening value against the dedicated ledger,
    // one variant per template and fulfilment against billing quantities.
    crate::cutover::validate(data)?;
    Plan::new(data)?.run().map_err(String::from)
}
