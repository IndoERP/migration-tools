//! Generated return pickings have no directly imported external ID. Match
//! the separate SQLite receipts to reviewed target IDs and archived events.
use super::{AtomicBool, Connection, HashMap, SCHEMA, Triple, params, running, table};
use crate::report::units;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashSet;

const CONTROL: &str = "Stock returns require the original source ID and a reviewed physical_returns map in each company's checkpoint controls.";
const RECEIPT: &str =
    "Stock return receipts differ in scope, source identity, target or population.";
const EVENT: &str = "A stock return does not reverse an earlier archived move with the same product, unit, route, lot and sufficient quantity.";

pub(super) fn verify_scopes(db: &Connection) -> Result<(), String> {
    let bad: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM physical_return p
         WHERE NOT EXISTS (SELECT 1 FROM run_evidence r WHERE r.namespace=p.namespace AND r.company=p.company))",
        [], |r| r.get(0)
    ).map_err(|_| SCHEMA)?;
    if bad {
        return Err(RECEIPT.into());
    }
    Ok(())
}

fn transfer_id(source: &str, company: &str, transfer: &str) -> String {
    let mut hash = Sha256::new();
    serde_json::to_writer(
        &mut hash,
        &(source, company, "native_physical_transfer", [transfer]),
    )
    .expect("hash accepts strings");
    format!("__import__.mig_{:x}", hash.finalize())
}

fn key(v: &Value) -> Result<&str, &'static str> {
    match v {
        Value::String(s) if !s.trim().is_empty() => Ok(s),
        Value::Number(n) if n.as_u64().is_some_and(|i| i > 0) => Ok(n.as_str()),
        _ => Err(EVENT),
    }
}

fn id(v: &Value) -> Result<u64, &'static str> {
    let value = key(v)?;
    if !value.bytes().all(|b| b.is_ascii_digit()) {
        return Err(EVENT);
    }
    value.parse::<u64>().ok().filter(|i| *i > 0).ok_or(EVENT)
}

fn lot(v: &Value) -> Result<u64, &'static str> {
    match v {
        Value::Null | Value::Bool(false) => Ok(0),
        Value::String(s) if matches!(s.as_str(), "" | "0" | "False" | "None") => Ok(0),
        _ if v == 0 => Ok(0),
        _ => id(v),
    }
}

fn quantity(row: &Value) -> Result<i128, &'static str> {
    units(&row["quantity"], 18)
        .ok()
        .filter(|v| *v > 0)
        .ok_or(EVENT)
}

#[derive(Eq, PartialEq)]
struct Header {
    seq: u64,
    operation: u64,
    date: String,
    from: u64,
    to: u64,
    original: String,
}

struct Origin {
    transfer: String,
    first_return: u64,
    product: u64,
    unit: u64,
    from: u64,
    to: u64,
    remaining: HashMap<u64, i128>,
}

#[derive(Default)]
pub(super) struct Returns {
    expected: HashSet<String>,
    entity: Option<String>,
    headers: HashMap<String, Header>,
    moves: HashMap<String, (String, String)>,
    origins: HashMap<String, Origin>,
}

impl Returns {
    pub(super) fn load(
        db: &Connection,
        ns: &str,
        company: u64,
        source: Option<&str>,
        policy: &Triple,
        expected: &HashMap<String, u64>,
        stop: &AtomicBool,
    ) -> Result<Self, String> {
        let mut check = Self::default();
        let mut ids = HashMap::new();
        for (transfer, target) in expected {
            if policy[1] != "native" || transfer.trim().is_empty() || *target == 0 {
                return Err(RECEIPT.into());
            }
            ids.insert(
                transfer_id(source.ok_or(CONTROL)?, &policy[0], transfer),
                *target,
            );
            check.expected.insert(transfer.clone());
        }
        if table(db, "physical_return")? {
            let mut stmt = db
                .prepare("SELECT xid,target FROM physical_return WHERE namespace=?1 AND company=?2")
                .map_err(|_| SCHEMA)?;
            let mut rows = stmt.query(params![ns, company]).map_err(|_| SCHEMA)?;
            let mut targets = HashSet::new();
            while let Some(row) = rows.next().map_err(|_| SCHEMA)? {
                running(stop)?;
                if expected.is_empty() {
                    return Err(CONTROL.into());
                }
                let xid: String = row.get(0).map_err(|_| RECEIPT)?;
                let target: u64 = row.get(1).map_err(|_| RECEIPT)?;
                if ids.remove(&xid) != Some(target) || !targets.insert(target) {
                    return Err(RECEIPT.into());
                }
            }
        }
        if !ids.is_empty() {
            return Err(RECEIPT.into());
        }
        Ok(check)
    }

    // Retain only returned moves. The second pass reads their original event
    // rows from the same transaction, regardless of archive row order.
    pub(super) fn observe(
        &mut self,
        entity: &str,
        keys: &[String],
        row: &Value,
    ) -> Result<(), String> {
        if row["kind"] != "return"
            || (entity != "physical_events"
                && (row.get("return_move").is_none() || row.get("return_transfer").is_none()))
        {
            return Ok(());
        }
        if self.expected.is_empty() {
            return Err(CONTROL.into());
        }
        let name = key(&row["transfer"])?;
        let original = key(&row["return_transfer"])?;
        let movement = key(&row["move"])?;
        let prior = key(&row["return_move"])?;
        let seq = id(&row["sequence"])?;
        let from = id(&row["from"])?;
        let to = id(&row["to"])?;
        let product = id(&row["product"])?;
        let unit = id(&row["unit"])?;
        if !self.expected.contains(name)
            || keys.len() != 1
            || keys[0] != key(&row["line"])?
            || name == original
            || movement == prior
            || from == to
            || self.entity.get_or_insert_with(|| entity.into()).as_str() != entity
        {
            return Err(EVENT.into());
        }
        let header = Header {
            seq,
            from,
            to,
            operation: id(&row["operation"])?,
            date: key(&row["date"])?.into(),
            original: original.into(),
        };
        let owner = (name.to_owned(), prior.to_owned());
        if self.headers.get(name).is_some_and(|v| v != &header)
            || self.moves.get(movement).is_some_and(|v| v != &owner)
        {
            return Err(EVENT.into());
        }
        self.headers.insert(name.into(), header);
        self.moves.insert(movement.into(), owner);
        let origin = self.origins.entry(prior.into()).or_insert_with(|| Origin {
            transfer: original.into(),
            first_return: seq,
            product,
            unit,
            from: to,
            to: from,
            remaining: HashMap::new(),
        });
        if (
            origin.transfer.as_str(),
            origin.product,
            origin.unit,
            origin.from,
            origin.to,
        ) != (original, product, unit, to, from)
        {
            return Err(EVENT.into());
        }
        origin.first_return = origin.first_return.min(seq);
        let left = origin.remaining.entry(lot(&row["lot"])?).or_default();
        *left = left.checked_add(quantity(row)?).ok_or(EVENT)?;
        Ok(())
    }

    pub(super) fn finish(
        mut self,
        db: &Connection,
        ns: &str,
        company: u64,
        stop: &AtomicBool,
    ) -> Result<(), String> {
        if self.headers.len() != self.expected.len() {
            return Err(RECEIPT.into());
        }
        let Some(entity) = self.entity else {
            return Ok(());
        };
        let mut stmt = db
            .prepare("SELECT payload FROM archive WHERE namespace=?1 AND company=?2 AND entity=?3")
            .map_err(|_| SCHEMA)?;
        let mut rows = stmt
            .query(params![ns, company, entity])
            .map_err(|_| SCHEMA)?;
        while let Some(item) = rows.next().map_err(|_| SCHEMA)? {
            running(stop)?;
            let raw = item
                .get_ref(0)
                .map_err(|_| SCHEMA)?
                .as_str()
                .map_err(|_| SCHEMA)?;
            // The regular integrity pass has already checked all payloads.
            let row: Value = serde_json::from_str(raw).map_err(|_| EVENT)?;
            let movement = key(&row["move"])?;
            if row["kind"] != "return"
                && (self.headers.contains_key(key(&row["transfer"])?)
                    || self.moves.contains_key(movement))
            {
                return Err(EVENT.into());
            }
            let Some(origin) = self.origins.get_mut(movement) else {
                continue;
            };
            if !matches!(
                row["kind"].as_str(),
                Some("receipt" | "shipment" | "internal" | "return")
            ) || key(&row["transfer"])? != origin.transfer
                || id(&row["sequence"])? >= origin.first_return
                || id(&row["from"])? != origin.from
                || id(&row["to"])? != origin.to
                || id(&row["unit"])? != origin.unit
                || id(&row["product"])? != origin.product
            {
                return Err(EVENT.into());
            }
            if let Some(left) = origin.remaining.get_mut(&lot(&row["lot"])?) {
                *left = left.saturating_sub(quantity(&row)?).max(0);
            }
        }
        if self
            .origins
            .values()
            .any(|v| v.remaining.values().any(|n| *n != 0))
        {
            return Err(EVENT.into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reject_wrong_origin_route_lot_or_total_across_returns() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE archive(namespace,company,entity,payload)")
            .unwrap();
        let original = json!({
            "kind":"shipment","move":"M","transfer":"SO","product":1,"unit":2,
            "from":3,"to":4,"sequence":7,"lot":8,"quantity":"1.000000000000000001"
        });
        db.execute(
            "INSERT INTO archive VALUES('demo',1,'events',?)",
            [original.to_string()],
        )
        .unwrap();
        let event = json!({
            "kind":"return","line":"a","transfer":"R1","move":"M1","product":1,
            "unit":2,"operation":6,"from":4,"to":3,"lot":8,
            "sequence":8,"date":"2024-01-01","return_move":"M","return_transfer":"SO",
            "quantity":"0.5"
        });
        let check = |first: &Value| -> Result<(), String> {
            let mut stock = Returns {
                expected: HashSet::from(["R1".into(), "R2".into()]),
                ..Returns::default()
            };
            stock.observe("events", &["a".to_owned()], first)?;
            let mut other = event.clone();
            other["line"] = json!("b");
            other["move"] = json!("M2");
            other["transfer"] = json!("R2");
            other["sequence"] = json!(9);
            other["quantity"] = json!("0.500000000000000001");
            stock.observe("events", &["b".to_owned()], &other)?;
            stock.finish(&db, "demo", 1, &AtomicBool::new(false))
        };
        check(&event).unwrap();
        for (field, value) in [
            ("return_transfer", json!("other")),
            ("return_move", json!("other")),
            ("move", json!("M")),
            ("line", json!("b")),
            ("product", json!(2)),
            ("unit", json!(3)),
            ("lot", json!(7)),
            ("from", json!(2)),
            ("sequence", json!(7)),
            ("quantity", json!("0.500000000000000001")),
            ("quantity", json!("0")),
            ("quantity", json!("0.0000000000000000001")),
        ] {
            let mut damaged = event.clone();
            damaged[field] = value;
            assert!(check(&damaged).is_err(), "{field}");
        }
    }

    #[test]
    fn distinct_physical_returns_cannot_share_a_destination() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE physical_return(namespace,company,xid,target);
                          CREATE TABLE run_evidence(namespace,company)",
        )
        .unwrap();
        let expected = HashMap::from([("r1".into(), 9), ("r2".into(), 9)]);
        for transfer in ["r1", "r2"] {
            db.execute(
                "INSERT INTO physical_return VALUES('ns',1,?,9)",
                [transfer_id("source", "2", transfer)],
            )
            .unwrap();
        }
        let policy = ["2".into(), "native".into(), "2025-01-01".into()];
        assert!(verify_scopes(&db).is_err());
        assert!(
            Returns::load(
                &db,
                "ns",
                1,
                Some("source"),
                &policy,
                &expected,
                &AtomicBool::new(false)
            )
            .is_err()
        );
    }
}
