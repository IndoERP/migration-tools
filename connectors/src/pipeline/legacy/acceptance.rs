//! Recheck saved per-company reconciliation controls against the original
//! ledger. No network calls, no target values or source keys in diagnostics.
use super::{
    AtomicBool, BAD, Connection, Deserialize, HashMap, Path, SCHEMA, Summary, count, open,
    run_scope, running, verify_rows,
};
use crate::report::{parse, units};
use serde_json::Value;
use sha2::Digest;
use std::{collections::HashSet, fs::File, io::Read};

const INPUT: &str = "Choose a version 1 checkpoint control file with a sibling ledger and saved reconciliation results.";
const POPULATION: &str = "The saved source, destination and ledger populations do not agree.";
const GROUP: &str =
    "Missing, duplicate or different group identities, counts or amounts in checkpoint evidence.";
const AMOUNT: &str =
    "Missing or invalid decimal, precision loss or overflow in checkpoint control totals.";
const LIMIT: u64 = 64 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Controls {
    version: u32,
    ledger: String,
    source_id: String,
    target: Target,
    checkpoint: Checkpoint,
    companies: Vec<Company>,
    acceptance: HashMap<String, Entity>,
    scale: i32,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    url: Option<String>,
    database: Option<String>,
    id: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Checkpoint {
    source_snapshot: String,
    target_generation: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Company {
    source: Value,
    target: u64,
    mode: String,
    cutoff: String,
    #[serde(default)]
    physical_returns: HashMap<String, u64>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entity {
    expected: u64,
    source: u64,
    destination: u64,
    groups: Vec<Group>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Group {
    by: Vec<String>,
    sum: Vec<String>,
    totals: Vec<Total>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Total {
    key: Vec<String>,
    count: u64,
    source: HashMap<String, Value>,
    destination: HashMap<String, Value>,
}
struct Bucket {
    count: u64,
    sums: Vec<i128>,
}
struct Check {
    by: Vec<String>,
    sum: Vec<String>,
    remaining: HashMap<Vec<String>, Bucket>,
}

fn amount(value: &Value, scale: i32) -> Result<i128, String> {
    units(value, scale).map_err(|_| AMOUNT.into())
}

fn key(value: &Value) -> Result<String, String> {
    match value {
        Value::String(s) => Ok(s.clone()),
        Value::Number(n) => Ok(n.to_string()),
        Value::Bool(true) => Ok("True".into()),
        Value::Bool(false) | Value::Null => Ok(String::new()),
        _ => Err(GROUP.into()),
    }
}

impl Check {
    fn prepare(group: Group, scale: i32) -> Result<Self, String> {
        let mut names = HashSet::new();
        if group.sum.is_empty()
            || group.sum.iter().any(|name| !crate::identifier(name))
            || group
                .by
                .iter()
                .chain(&group.sum)
                .any(|name| name.is_empty() || !names.insert(name))
        {
            return Err(GROUP.into());
        }
        let mut remaining = HashMap::new();
        for total in group.totals {
            if total.key.len() != group.by.len()
                || total.count == 0
                || total.source.len() != group.sum.len()
                || total.destination.len() != group.sum.len()
            {
                return Err(GROUP.into());
            }
            let mut sums = Vec::with_capacity(group.sum.len());
            for field in &group.sum {
                let source = amount(total.source.get(field).ok_or(GROUP)?, scale)?;
                if source != amount(total.destination.get(field).ok_or(GROUP)?, scale)? {
                    return Err(GROUP.into());
                }
                sums.push(source);
            }
            if remaining
                .insert(
                    total.key,
                    Bucket {
                        count: total.count,
                        sums,
                    },
                )
                .is_some()
            {
                return Err(GROUP.into());
            }
        }
        Ok(Self {
            by: group.by,
            sum: group.sum,
            remaining,
        })
    }

    fn consume(&mut self, data: &Value, scale: i32) -> Result<(), String> {
        // Subtract from the supplied totals. An unexpected group stops
        // immediately and the number of buckets never grows with row count.
        let keys = self
            .by
            .iter()
            .map(|name| key(data.get(name).ok_or(GROUP)?))
            .collect::<Result<Vec<_>, _>>()?;
        let bucket = self.remaining.get_mut(&keys).ok_or(GROUP)?;
        bucket.count = bucket.count.checked_sub(1).ok_or(GROUP)?;
        for (name, sum) in self.sum.iter().zip(&mut bucket.sums) {
            *sum = sum.checked_sub(amount(&data[name], scale)?).ok_or(AMOUNT)?;
        }
        if bucket.count == 0 {
            if bucket.sums.iter().any(|&sum| sum != 0) {
                return Err(GROUP.into());
            }
            self.remaining.remove(&keys);
        }
        Ok(())
    }
}

impl Entity {
    fn verify(
        self,
        db: &Connection,
        scope: (&str, u64, &str),
        scale: i32,
        stop: &AtomicBool,
    ) -> Result<u64, String> {
        if self.expected != self.source || self.expected != self.destination {
            return Err(POPULATION.into());
        }
        let mut checks = self
            .groups
            .into_iter()
            .map(|g| Check::prepare(g, scale))
            .collect::<Result<Vec<_>, _>>()?;
        let groups = checks
            .iter()
            .map(|check| check.remaining.len() as u64)
            .sum();
        let mut query = db
            .prepare_cached(
                "SELECT snapshot FROM records WHERE namespace=?1 AND company=?2 AND entity=?3
            UNION ALL SELECT a.payload FROM archive a WHERE a.namespace=?1 AND a.company=?2 AND a.entity=?3
            AND NOT EXISTS (SELECT 1 FROM records r WHERE r.namespace=?1 AND r.company=?2 AND r.xid=a.xid)",
            )
            .map_err(|_| SCHEMA)?;
        let mut rows = query.query(scope).map_err(|_| SCHEMA)?;
        let mut count = 0;
        while let Some(row) = rows.next().map_err(|_| SCHEMA)? {
            running(stop)?;
            count += 1;
            if !checks.is_empty() {
                let raw = row
                    .get_ref(0)
                    .map_err(|_| SCHEMA)?
                    .as_str()
                    .map_err(|_| SCHEMA)?;
                // The integrity sweep has already rejected duplicate keys.
                let data: Value = serde_json::from_str(raw).map_err(|_| SCHEMA)?;
                for check in &mut checks {
                    check.consume(&data, scale)?;
                }
            }
        }
        if count != self.expected {
            return Err(POPULATION.into());
        }
        if checks.iter().any(|check| !check.remaining.is_empty()) {
            return Err(GROUP.into());
        }
        Ok(groups)
    }
}

pub(super) fn inspect(path: &Path, stop: &AtomicBool) -> Result<Summary, String> {
    if !path
        .symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= LIMIT)
    {
        return Err(INPUT.into());
    }
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(|_| INPUT)?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| INPUT)?;
    if bytes.len() as u64 > LIMIT {
        return Err(INPUT.into());
    }
    let c: Controls =
        serde_json::from_value(parse(&bytes).map_err(|_| INPUT)?).map_err(|_| INPUT)?;
    drop(bytes);
    if c.version != 1
        || !(0..=38).contains(&c.scale)
        || c.source_id.trim().is_empty()
        || c.companies.is_empty()
        || c.acceptance.is_empty()
        || c.ledger.contains(['/', '\\'])
        || Path::new(&c.ledger).file_name() != Some(c.ledger.as_ref())
    {
        return Err(INPUT.into());
    }
    let db = open(&path.with_file_name(&c.ledger)).map_err(|_| SCHEMA)?;
    // This mirrors the sorted JSON identity used to create the ledger.
    let target =
        serde_json::json!({"database":c.target.database,"id":c.target.id,"url":c.target.url});
    let hash = serde_json::to_vec(&(&c.source_id, target)).map_err(|_| INPUT)?;
    let ns = format!("{:x}", super::Sha256::digest(hash));
    let mut targets = HashSet::new();
    let mut result = Summary::default();
    for company in c.companies {
        running(stop)?;
        let source = match company.source {
            Value::String(v) => v,
            Value::Number(v) if v.as_u64().is_some_and(|x| x > 0) => v.to_string(),
            _ => return Err(INPUT.into()),
        };
        let target = company.target;
        if !targets.insert(target) {
            return Err(INPUT.into());
        }
        let totals = count(&db, Some((&ns, target))).map_err(|_| SCHEMA)?;
        if totals.blocked() {
            return Err(BAD.into());
        }
        let (scope, policy) = run_scope(&db, &ns, target, None, stop)?;
        if scope[0] != c.checkpoint.source_snapshot
            || scope[1] != c.checkpoint.target_generation
            || policy != [source, company.mode, company.cutoff]
        {
            return Err(BAD.into());
        }
        verify_rows(
            &db,
            &ns,
            target,
            Some(&c.source_id),
            &policy,
            &company.physical_returns,
            stop,
        )?;
        result.physical_returns += company.physical_returns.len() as u64;
        result.verified += totals.verified;
        result.archived += totals.archived;
        result.counted += totals.counted;
        result.linked += totals.linked;
    }
    for (label, entity) in c.acceptance {
        let (company, alias) = label.split_once('/').ok_or(INPUT)?;
        let id = company.parse::<u64>().map_err(|_| INPUT)?;
        if company != id.to_string() || !targets.contains(&id) || alias.is_empty() {
            return Err(INPUT.into());
        }
        result.groups += entity.verify(&db, (&ns, id, alias), c.scale, stop)?;
        result.controls += 1;
    }
    Ok(result)
}
