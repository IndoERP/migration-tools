//! Native Studio orchestration. A project supplies *only* a saved mapping.
//! An operator separately selects a delivery profile and every network stage.
pub mod legacy;
mod packet;
#[cfg(test)]
mod tests;

use crate::{
    Request,
    delivery::{self, Mode, Plan},
    extract_csv, identifier,
};
use erp_flow_core::{
    Job,
    project::{Project, load_job},
    validate,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use tempfile::TempDir;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recipe {
    version: u32,
    pub workflow: String,
    pub source_id: String,
    pub source_company: String,
    pub alias: String,
    keys: Vec<String>,
    #[serde(default)]
    selections: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(default)]
    references: BTreeMap<String, String>,
    pub source: Option<Request>,
    pub delivery: Plan,
    checkpoint_dir: PathBuf,
    legacy: Option<legacy::Binding>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stage {
    Extract,
    Map,
    Rules,
    Qa,
    Apply,
    Reconcile,
}
pub type Progress<'a> = dyn FnMut(Stage, u64, u64) + 'a;
const CONFIG: &str =
    "Choose a valid version 1 delivery profile with an absolute private checkpoint folder.";
const CHANGED: &str =
    "Source, rules or mapping changed. Inspect the differences and prepare a new packet.";
const FILE: &str = "Cannot stage this workflow in a private temporary folder.";
pub struct Prepared {
    dir: TempDir,
    pub rows: u64,
    pub read: u64,
    pub filtered: u64,
    pub fingerprint: String,
    mapping: [u8; 32],
}

pub fn review_only(file: &Path) -> bool {
    ["catalog.json", "provenance.json"]
        .iter()
        .any(|ext| file.with_extension(ext).try_exists().unwrap_or(true))
        || file
            .with_file_name("provenance.json")
            .try_exists()
            .unwrap_or(true)
}

fn job(file: &Path, index: usize, recipe: &Recipe) -> Result<(Job, PathBuf), String> {
    if review_only(file) {
        return Err("This project is an evidence archive. Use offline review.".into());
    }
    let project = Project::load(file)?;
    if project.workflows.get(index) != Some(&recipe.workflow) {
        return Err("Delivery profile belongs to another workflow.".into());
    }
    let path = project.resolve(file, index)?;
    let job = load_job(&path)?;
    let order = validate(&job)?;
    let mut modules = job.nodes.iter().filter(|n| n.kind == "module");
    let error =
        "End the workflow with one module mapping to the selected model, then a CSV output.";
    let node = modules.next().ok_or(error)?;
    if modules.next().is_some()
        || Some(&node.id) != order.iter().rev().nth(1)
        || node.key != recipe.delivery.model
    {
        return Err(error.into());
    }
    let scope = node
        .mapping
        .as_ref()
        .and_then(|m| m.fields.iter().find(|f| f.target == "company_id"))
        .ok_or("Map company_id from the source as a required pass-through field.")?;
    if scope.source != "company_id"
        || !scope.fallback.is_empty()
        || !scope.required
        || scope.transform != "copy"
        || job
            .nodes
            .iter()
            .any(|n| n.kind == "rename" && (n.key == "company_id" || n.value == "company_id"))
    {
        return Err("Use the unmodified, required source company_id. The destination company is bound separately.".into());
    }
    Ok((job, path.parent().ok_or(FILE)?.to_owned()))
}

impl Recipe {
    pub fn load(path: &Path, project: &Path, index: usize) -> Result<Self, String> {
        if !path
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() <= 1024 * 1024)
        {
            return Err(CONFIG.into());
        }
        let mut bytes = Vec::new();
        File::open(path)
            .and_then(|f| f.take(1024 * 1024 + 1).read_to_end(&mut bytes))
            .map_err(|_| CONFIG)?;
        if bytes.len() > 1024 * 1024 {
            return Err(CONFIG.into());
        }
        let this: Self = serde_json::from_slice(&bytes).map_err(|_| CONFIG)?;
        this.check()?;
        job(project, index, &this)?;
        Ok(this)
    }
    fn check(&self) -> Result<(), String> {
        if self.version != 1
            || !self.checkpoint_dir.is_absolute()
            || !identifier(&self.alias)
            || self.source_id.trim().is_empty()
            || self.source_company.trim().is_empty()
            || self.source_company == "shared"
            || self.keys.is_empty()
            || self
                .keys
                .iter()
                .any(|k| !identifier(k) || k == "company_id")
            || self
                .keys
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                != self.keys.len()
            || self.references.values().any(|a| !identifier(a))
        {
            return Err(CONFIG.into());
        }
        self.delivery.validate()?;
        if let Some(req) = &self.source {
            req.check_extract()?;
            if !req
                .odoo_scope()?
                .is_some_and(|ids| ids.len() == 1 && ids[0].to_string() == self.source_company)
                || !req.fields.iter().any(|s| s == "company_id")
            {
                return Err(
                    "Select exactly one matching Odoo company and include company_id.".into(),
                );
            }
        }
        Ok(())
    }

    fn check_previous(&self) -> Result<(), String> {
        if let Some(binding) = &self.legacy {
            binding.verify(
                self.delivery.target.as_ref().unwrap_or(&self.delivery.qa),
                &self.source_company,
                &self.source_id,
                &self.alias,
            )?;
        }
        Ok(())
    }

    /// Check source scope again before every write. Fail before contacting the
    /// destination if even one mapped value or external reference changed.
    pub fn prepare(
        &self,
        file: &Path,
        index: usize,
        cancel: &AtomicBool,
        progress: &mut Progress<'_>,
    ) -> Result<Prepared, String> {
        self.check()?;
        self.check_previous()?;
        let (mut job, root) = job(file, index, self)?;
        let mapping = Sha256::digest(serde_json::to_vec(&job).map_err(|_| CONFIG)?).into();
        // A private sibling allows the local CSV and crosswalks to stay in place.
        // All intermediate files go away on completion, cancellation or error.
        let dir = tempfile::Builder::new()
            .prefix(".packet-")
            .tempdir_in(&root)
            .map_err(|_| FILE)?;
        let key = dir
            .path()
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or(FILE)?;
        if let Some(req) = &self.source {
            let input = job
                .nodes
                .iter_mut()
                .find(|n| n.kind == "csv")
                .ok_or(CONFIG)?;
            progress(Stage::Extract, 0, 0);
            let count = extract_csv(req, &dir.path().join("source.csv"), |n| {
                if cancel.load(Ordering::Relaxed) {
                    return Err("Preparation cancelled".into());
                }
                if n.is_multiple_of(256) {
                    progress(Stage::Extract, n, 0);
                }
                Ok(())
            })?;
            progress(Stage::Extract, count, count);
            input.key = format!("{key}/source.csv");
            input.value.clear();
        }
        let out = job
            .nodes
            .iter_mut()
            .find(|n| n.kind == "output")
            .ok_or(CONFIG)?;
        out.key = format!("{key}/mapped.csv");
        out.value.clear();
        let stats = erp_flow_core::run(
            &job,
            &root,
            false,
            |s| {
                if self.source.is_none() {
                    progress(Stage::Extract, s.read, 0);
                }
                progress(Stage::Map, s.written, s.read);
            },
            cancel,
        )?;
        if stats.written == 0 {
            return Err("No rows selected. No packet was prepared.".into());
        }
        progress(Stage::Rules, 0, stats.written);
        let fingerprint = packet::compile(self, dir.path(), stats.written, cancel, progress)?;
        fs::remove_file(dir.path().join("mapped.csv")).map_err(|_| FILE)?;
        if self.source.is_some() {
            fs::remove_file(dir.path().join("source.csv")).map_err(|_| FILE)?;
        }
        Ok(Prepared {
            dir,
            rows: stats.written,
            read: stats.read,
            filtered: stats.filtered,
            fingerprint,
            mapping,
        })
    }
    fn packet<'a>(&'a self, preview: &'a Prepared) -> delivery::Packet<'a> {
        let history = self.legacy.as_ref().map(|binding| {
            [
                binding.namespace.as_str(),
                binding.snapshot.as_str(),
                binding.generation.as_str(),
            ]
        });
        (&preview.fingerprint, history)
    }

    pub fn qa_verified(&self, preview: &Prepared) -> bool {
        delivery::qa_verified(&self.delivery, &self.checkpoint_dir, self.packet(preview))
    }

    pub fn execute(
        &self,
        project: &Path,
        index: usize,
        preview: &Prepared,
        mode: Mode,
        cancel: &AtomicBool,
        progress: &mut Progress<'_>,
    ) -> Result<u64, String> {
        let _legacy_lock = self
            .legacy
            .as_ref()
            .map(legacy::Binding::guard)
            .transpose()?;
        let stage = match mode {
            Mode::Qa => Stage::Qa,
            Mode::Apply => Stage::Apply,
            Mode::Reconcile => Stage::Reconcile,
        };
        if mode == Mode::Reconcile {
            self.check()?;
            self.check_previous()?;
        } else {
            let current = self.prepare(project, index, cancel, progress)?;
            if preview.fingerprint != current.fingerprint
                || current.mapping != preview.mapping
                || current.read != preview.read
                || current.filtered != preview.filtered
            {
                return Err(CHANGED.into());
            }
        }
        let packet = preview.dir.path().join("packet.csv");

        progress(stage, 0, preview.rows);
        delivery::run_bound(
            &self.delivery,
            &packet,
            &self.checkpoint_dir,
            mode,
            self.packet(preview),
            |n, total| {
                if cancel.load(Ordering::Relaxed) {
                    return Err(
                        "Stopped at a batch boundary. Inspect receipts before resuming.".into(),
                    );
                }
                if total > 0 {
                    progress(stage, n, total);
                }
                Ok(())
            },
        )
    }
}
