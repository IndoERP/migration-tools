//! Company-bound, insert-only delivery of mapped Studio packets. The caller
//! selects a mode at the point of use. Neither a plan nor a CSV grants writes.
mod checkpoint;
mod columns;
#[cfg(test)]
mod tests;

use crate::{Request, identifier, secret, service_url, target::Target};
use checkpoint::{Distinct, Journal, Snapshot, digest};
pub(crate) use columns::xid as external_id;
use columns::{Columns, Schema};
use csv::StringRecord;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Endpoint {
    pub url: String,
    pub database: String,
    pub company: u64,
    pub token_env: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub model: String,
    pub qa: Endpoint,
    #[serde(default)]
    pub target: Option<Endpoint>,
    #[serde(default = "default_batch")]
    pub batch_size: usize,
}

fn default_batch() -> usize {
    200
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Qa,
    Apply,
    Reconcile,
}

impl Endpoint {
    fn validate(&self, qa: bool) -> Result<(), String> {
        let url = service_url(&self.url)?;
        if qa && url.scheme() != "http" {
            return Err("QA requires a local HTTP loopback server".into());
        }
        if self.company == 0
            || !identifier(&self.token_env)
            || self.database.is_empty()
            || !self.database.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err(
                "Choose a database, positive company and token variable for each endpoint".into(),
            );
        }
        Ok(())
    }
}

impl Plan {
    pub fn validate(&self) -> Result<(), String> {
        self.qa.validate(true)?;
        if let Some(endpoint) = &self.target {
            endpoint.validate(false)?;
            if self.qa.database.eq_ignore_ascii_case(&endpoint.database)
                || self.qa.token_env == endpoint.token_env
            {
                return Err(
                    "Use separate QA and destination databases and credential variables".into(),
                );
            }
        }
        if !(1..=1000).contains(&self.batch_size) {
            return Err("Batch size must be between 1 and 1000".into());
        }
        if !self.model.split('.').all(identifier)
            || self.model.starts_with("ir.")
            || self.model.starts_with("approval.")
            || matches!(
                self.model.as_str(),
                "res.users"
                    | "res.groups"
                    | "res.company"
                    | "res.config.settings"
                    | "account.move"
                    | "account.move.line"
                    | "account.payment"
                    | "account.partial.reconcile"
                    | "account.full.reconcile"
                    | "stock.quant"
                    | "stock.valuation.layer"
                    | "stock.picking"
                    | "stock.move"
                    | "stock.move.line"
                    | "sale.order.line"
                    | "purchase.order.line"
                    | "hr.payslip"
                    | "hr.payslip.line"
            )
        {
            return Err("Use a dedicated, verified workflow for protected documents, projections and system models".into());
        }
        Ok(())
    }
}

/// Run one operator-selected stage. Supply a private, trusted directory for
/// each immutable packet and plan. Progress counts verified rows only.
pub fn run_checked(
    plan: &Plan,
    packet: &Path,
    checkpoint_dir: &Path,
    mode: Mode,
    expected_sha: &str,
    progress: impl FnMut(u64, u64) -> Result<(), String>,
) -> Result<u64, String> {
    run_bound(
        plan,
        packet,
        checkpoint_dir,
        mode,
        (expected_sha, None),
        progress,
    )
}

// Historical bindings are operator assertions verified by the pipeline.
// Bind them to the receipt without writing the identifiers into the journal.
pub(crate) type Packet<'a> = (&'a str, Option<[&'a str; 3]>);

fn signature(plan: &Plan, (sha, history): Packet<'_>) -> Result<String, String> {
    match history {
        Some(binding) => digest(&(plan, sha, binding)),
        None => digest(&(plan, sha)),
    }
}

pub(crate) fn run_bound(
    plan: &Plan,
    packet: &Path,
    checkpoint_dir: &Path,
    mode: Mode,
    expected: Packet<'_>,
    progress: impl FnMut(u64, u64) -> Result<(), String>,
) -> Result<u64, String> {
    deliver(
        plan,
        packet,
        checkpoint_dir,
        mode,
        expected,
        progress,
        |name| secret(&json!(name)),
    )
}

// ERPForAll accepts canonical UUID headers only. Use the first 122 payload
// bits of the request digest with RFC 9562 version 8 and variant 10.
fn batch_key<T: Serialize>(body: &T) -> Result<String, String> {
    let mut hash = Sha256::new();
    serde_json::to_writer(&mut hash, body).map_err(|_| "Cannot identify delivery batch")?;
    let mut data = hash.finalize();
    data[6] = (data[6] & 0x0f) | 0x80;
    data[8] = (data[8] & 0x3f) | 0x80;
    let mut key = String::with_capacity(36);
    use std::fmt::Write;
    for (i, b) in data[..16].iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            key.push('-');
        }
        write!(&mut key, "{b:02x}").expect("string write");
    }
    Ok(key)
}

fn deliver(
    plan: &Plan,
    packet: &Path,
    dir: &Path,
    mode: Mode,
    expected: Packet<'_>,
    mut progress: impl FnMut(u64, u64) -> Result<(), String>,
    credential: impl FnOnce(&str) -> Result<String, String>,
) -> Result<u64, String> {
    plan.validate()?;
    let qa = mode == Mode::Qa || (mode == Mode::Reconcile && plan.target.is_none());
    let write = mode != Mode::Reconcile;
    let endpoint = if qa {
        &plan.qa
    } else {
        plan.target.as_ref().ok_or("No destination configured")?
    };
    let mut journal = Journal::open(dir)?;
    let mut source = Snapshot::copy(packet, dir, &mut progress)?;
    if source.sha != expected.0 {
        return Err("Packet changed since preparation. No delivery was authorized".into());
    }
    let signature = signature(plan, expected)?;
    journal.check(&signature, mode, plan.batch_size)?;
    if write {
        journal.restarting(qa)?;
    }
    let columns = Columns::new(source.header()?)?;
    let req = Request {
        config: json!({"url":endpoint.url,"database":endpoint.database}),
        company: Some(endpoint.company.into()),
        allow_write: write,
        ..Request::default()
    };
    let client = Target::new(&req, credential(&endpoint.token_env)?)?;
    let mut rpc = Rpc {
        client,
        model: &plan.model,
        company: endpoint.company,
        scoped: BTreeMap::new(),
    };
    let fields = rpc.simple("fields")?;
    let schema = columns.schema(&fields, &plan.model)?;
    let schema_hash = digest(&schema)?;
    journal.check_schema(&schema_hash)?;
    let total = source.validate(&schema, dir, plan.batch_size, &mut progress)?;
    progress(0, total)?;
    if write {
        rpc.simple("rights")?;
        journal.start(signature, schema_hash, qa, total)?;
    }
    let previous = journal.entry(qa).clone();
    let mut chain = Sha256::new();
    let mut seen = Distinct::<8>::new(dir);
    let mut count = 0u64;
    let mut pending = previous.pending;
    let mut rows: Vec<_> = (0..plan.batch_size).map(|_| StringRecord::new()).collect();
    // A conflicting relation or edited record in the last batch must fail
    // before inserting anything in the first. Repeat the lookups immediately
    // before load to detect changes between preflight and each batch.
    if write && total > plan.batch_size as u64 {
        let mut reader = source.reader()?;
        let mut existing = Distinct::<8>::new(dir);
        let mut checked = 0;
        while checked < total {
            progress(0, total)?;
            let n = (total - checked).min(plan.batch_size as u64) as usize;
            let batch = &mut rows[..n];
            for row in batch.iter_mut() {
                if !reader.read_record(row).map_err(|_| checkpoint::CSV)? {
                    return Err(checkpoint::CSV.into());
                }
            }
            let ids = rpc.inspect(&schema, batch)?;
            for id in ids.iter().flatten() {
                if !existing.insert(id.to_be_bytes())? {
                    return Err("Multiple external IDs resolve to the same target row".into());
                }
            }
            release_wide_rows(batch, plan.batch_size);
            checked += n as u64;
        }
    }
    let mut input = source.reader()?;
    while count < total {
        let take = (total - count).min(plan.batch_size as u64) as usize;
        let batch = &mut rows[..take];
        for row in batch.iter_mut() {
            if !input.read_record(row).map_err(|_| checkpoint::CSV)? {
                return Err(checkpoint::CSV.into());
            }
        }
        let mut expected = rpc.inspect(&schema, batch)?;
        let duplicate = "Multiple external IDs resolve to the same target row";
        for id in expected.iter().flatten() {
            if !seen.insert(id.to_be_bytes())? {
                return Err(duplicate.into());
            }
        }
        if pending && count == previous.verified {
            previous.check_pending(&expected)?;
        }
        let missing: Vec<_> = expected
            .iter()
            .enumerate()
            .filter_map(|(i, id)| id.is_none().then_some(i))
            .collect();
        let ids = if missing.is_empty() {
            expected
        } else {
            if !write || count < previous.verified || pending {
                return Err("Missing record in a protected batch. Stop and inspect the destination before proceeding".into());
            }
            progress(count, total)?;
            let matrix = missing
                .iter()
                .map(|&i| schema.matrix_row(&batch[i], endpoint.company))
                .collect::<Vec<_>>();
            let key = batch_key(&(&journal.state.signature, qa, count, &matrix))?;
            journal.mark_pending(qa, &expected)?;
            let result = rpc
                .client
                .execute(&Request {
                    operation: "load".into(),
                    entity: plan.model.clone(),
                    fields: schema.load_fields(),
                    body: Value::Object(
                        [("data".into(), Value::Array(matrix))]
                            .into_iter()
                            .collect(),
                    ),
                    key: key.into(),
                    ..Request::default()
                })
                .map_err(|e| format!("Unconfirmed delivery. Stop and inspect the batch. {e}"))?;
            for (i, &row) in missing.iter().enumerate() {
                expected[row] = result[0][i].as_u64();
            }
            // Pin the IDs before reading again. A failed read-back must not
            // turn an inconsistent load reply into a match on the next run.
            journal.expect_ids(qa, digest(&expected)?)?;
            let readback = rpc.inspect(&schema, batch)?;
            if expected != readback {
                return Err("Read-back identity mismatch. Stop and inspect the destination".into());
            }
            for &row in &missing {
                let id = readback[row].ok_or("Incomplete target read-back")?;
                if !seen.insert(id.to_be_bytes())? {
                    return Err(duplicate.into());
                }
            }
            readback
        };
        for id in ids {
            let id = id.ok_or("Incomplete target read-back")?;
            chain.update(id.to_le_bytes());
        }
        release_wide_rows(batch, plan.batch_size);
        count += take as u64;
        let hash = format!("{:x}", chain.clone().finalize());
        if count == previous.verified && previous.identities != hash {
            return Err("Previously verified record identity changed".into());
        }
        if write && count > previous.verified {
            journal.verified(qa, count, hash)?;
            pending = false;
        }
        progress(count, total)?;
    }
    if write {
        journal.finish(qa)?;
    }
    Ok(count)
}

fn release_wide_rows(batch: &mut [StringRecord], size: usize) {
    // Release outliers so a large field in a different slot in each
    // batch cannot eventually pin a batch of maximum-sized buffers.
    for row in batch.iter_mut() {
        if row.as_slice().len() > 16 * 1024 * 1024 / size {
            *row = StringRecord::new();
        }
    }
}

struct Rpc<'a> {
    client: Target<'a>,
    model: &'a str,
    company: u64,
    scoped: BTreeMap<String, bool>,
}

impl Rpc<'_> {
    fn simple(&self, operation: &str) -> Result<Value, String> {
        self.client.execute(&Request {
            operation: operation.into(),
            entity: self.model.into(),
            ..Request::default()
        })
    }

    fn resolve(&self, model: &str, ids: Vec<Value>) -> Result<Value, String> {
        self.client.execute(&Request {
            operation: "ids".into(),
            entity: model.into(),
            ids,
            ..Request::default()
        })
    }

    // ir.model.data may be visible even when the related record is not.
    // Resolve and check accessibility independently in each destination.
    fn references(&mut self, model: &str, ids: Vec<Value>) -> Result<Value, String> {
        let names = self.resolve(model, ids)?;
        let err = "Referenced record is inaccessible or belongs to another company";
        let values = names.as_object().ok_or(err)?;
        if values.is_empty() {
            return Ok(names);
        }
        // A company row is its own scope even on schemas without company_id.
        if model == "res.company" && values.values().any(|id| id.as_u64() != Some(self.company)) {
            return Err(err.into());
        }
        let scoped = if let Some(scoped) = self.scoped.get(model) {
            *scoped
        } else {
            let fields = self.client.execute(&Request {
                entity: model.into(),
                operation: "fields".into(),
                ..Request::default()
            })?;
            let scoped = fields.get("company_id").is_some();
            self.scoped.insert(model.to_owned(), scoped);
            scoped
        };
        let ids: Vec<_> = values.values().cloned().collect();
        for part in ids.chunks(200) {
            let records = self.client.execute(&Request {
                entity: model.into(),
                operation: "records".into(),
                ids: part.to_vec(),
                fields: if scoped {
                    vec!["company_id".into()]
                } else {
                    vec![]
                },
                ..Request::default()
            })?;
            if scoped {
                for record in records.as_object().ok_or(err)?.values() {
                    let company = record.get("company_id").ok_or(err)?;
                    if !columns::blank(company)
                        && columns::relation_id(company) != Some(self.company)
                    {
                        return Err(err.into());
                    }
                }
            }
        }
        Ok(names)
    }

    fn inspect(
        &mut self,
        schema: &Schema,
        rows: &[StringRecord],
    ) -> Result<Vec<Option<u64>>, String> {
        let references = schema.resolve(rows, |model, ids| self.references(model, ids))?;
        let external = self.resolve(
            self.model,
            rows.iter()
                .map(|row| Value::from(&row[schema.id]))
                .collect(),
        )?;
        let records = self.client.execute(&Request {
            operation: "records".into(),
            entity: self.model.into(),
            fields: schema.read_fields(),
            ids: external
                .as_object()
                .ok_or("Invalid target identity response")?
                .values()
                .cloned()
                .collect(),
            ..Request::default()
        })?;
        rows.iter()
            .map(|row| {
                let Some(id) = external[&row[schema.id]].as_u64() else {
                    return Ok(None);
                };
                schema.verify(row, &records[id.to_string()], self.company, &references)?;
                Ok(Some(id))
            })
            .collect()
    }
}

pub(crate) fn validate_columns(header: StringRecord) -> Result<(), String> {
    Columns::new(header).map(|_| ())
}

/// Advisory only. Delivery repeats all binding and schema checks under lock.
pub(crate) fn qa_verified(plan: &Plan, dir: &Path, expected: Packet<'_>) -> bool {
    plan.validate().is_ok()
        && signature(plan, expected)
            .and_then(|signature| {
                Journal::acquire(dir, false)?.check(&signature, Mode::Apply, plan.batch_size)
            })
            .is_ok()
}
