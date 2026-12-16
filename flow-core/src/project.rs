//! Sequential execution of a saved Studio project. Each completed CSV has
//! its own local integrity receipt. A broken pair always needs operator review.
use crate::{check_cancel, file_path, run, validate, Job, Pending, SourceStamp, Stats};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

const MAX_JSON: u64 = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    pub version: u32,
    pub name: String,
    pub workflows: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct WorkflowResult {
    pub stats: Stats,
    pub skipped: bool,
}

fn root(path: &Path) -> Result<PathBuf, String> {
    if !path
        .file_name()
        .and_then(|v| v.to_str())
        .is_some_and(|s| s.ends_with(".studio.json"))
    {
        return Err("Use a .studio.json project file".into());
    }
    path.parent()
        .filter(|s| !s.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()
        .map_err(|_| "Project directory is unavailable".into())
}

// Refuse special files and symlinks, including dangling links.
fn exists(path: &Path) -> Result<bool, String> {
    match path.symlink_metadata() {
        Ok(m) if m.is_file() => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        _ => Err("Expected a regular file without symbolic links".into()),
    }
}

fn read_json(path: &Path) -> Result<(Vec<u8>, SourceStamp), String> {
    if !exists(path)? {
        return Err("Missing JSON file".into());
    }
    let mut bytes = Vec::new();
    let file = File::open(path).map_err(|_| "Cannot open JSON file")?;
    let stamp = SourceStamp::read(&file).map_err(|_| "Cannot inspect JSON file")?;
    file.take(MAX_JSON + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "Cannot read JSON file")?;
    if bytes.len() as u64 > MAX_JSON {
        return Err("JSON file exceeds 1 MiB".into());
    }
    if !stamp.matches(path) {
        return Err("JSON file changed while reading".into());
    }
    Ok((bytes, stamp))
}

pub fn load_job(path: &Path) -> Result<Job, String> {
    serde_json::from_slice(&read_json(path)?.0).map_err(|_| "Invalid job JSON".into())
}

fn output_path(job: &Job, root: &Path) -> Result<PathBuf, String> {
    validate(job)?;
    let output = job
        .nodes
        .iter()
        .find(|node| node.kind == "output")
        .ok_or("Missing CSV output")?;
    file_path(root, output, true)
}

fn receipt_pair(csv: &Path) -> Result<(PathBuf, bool), String> {
    let mut name = csv.as_os_str().to_owned();
    name.push(".receipt.json");
    let receipt = PathBuf::from(name);
    match (exists(csv)?, exists(&receipt)?) {
        (false, false) => Ok((receipt, false)),
        (true, true) => Ok((receipt, true)),
        _ => Err("Incomplete output and receipt pair. Review before continuing".into()),
    }
}

/// Only checks for a complete pair of regular files. Resume verifies the
/// contents before treating a workflow as completed.
pub fn has_receipt(job: &Job, root: &Path) -> Result<bool, String> {
    let csv = output_path(job, root)?;
    receipt_pair(&csv).map(|(_, present)| present)
}

fn validate_name(name: &str) -> Result<(), String> {
    if !name.ends_with(".json")
        || name.ends_with(".studio.json")
        || name.ends_with(".receipt.json")
        || name.contains(['\\', ':'])
        || name.chars().any(char::is_control)
        || name.split('/').any(|s| matches!(s, "" | "." | ".."))
    {
        return Err("Expected a relative workflow JSON path".into());
    }
    Ok(())
}

impl Project {
    fn check(&self) -> Result<(), String> {
        if self.version != 1 || self.name.trim().is_empty() {
            return Err("Expected a named version 1 project".into());
        }
        if self.workflows.len() > 256 {
            return Err("A project can contain at most 256 workflows".into());
        }
        let mut seen = BTreeSet::new();
        for name in &self.workflows {
            validate_name(name)?;
            if !seen.insert(name) {
                return Err("Duplicate workflow in project".into());
            }
        }
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        Self::snapshot(path).map(|(project, _)| project)
    }

    fn snapshot(path: &Path) -> Result<(Self, SourceStamp), String> {
        root(path)?;
        let (bytes, stamp) = read_json(path)?;
        let project: Self = serde_json::from_slice(&bytes).map_err(|_| "Invalid project JSON")?;
        project.check()?;
        Ok((project, stamp))
    }

    /// Only an existing, valid project may be replaced by an edit.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        self.check()?;
        root(path)?;
        let previous = if exists(path)? {
            Some(Self::snapshot(path)?.1)
        } else {
            None
        };
        let bytes = serde_json::to_vec_pretty(self).map_err(|_| "Cannot encode project")?;
        publish(path, &bytes, previous)
    }

    /// Resolve a workflow against the manifest, independently of the working directory.
    pub fn resolve(&self, path: &Path, index: usize) -> Result<PathBuf, String> {
        let name = self.workflows.get(index).ok_or("Unknown workflow index")?;
        validate_name(name)?;
        let mut resolved = root(path)?;
        for part in name.split('/') {
            resolved.push(part);
            if resolved
                .symlink_metadata()
                .map_err(|_| "Workflow path unavailable")?
                .is_symlink()
            {
                return Err("Workflow paths cannot contain symbolic links".into());
            }
        }
        if !exists(&resolved)? {
            return Err("Missing workflow file".into());
        }
        Ok(resolved)
    }
}

fn publish(path: &Path, bytes: &[u8], previous: Option<SourceStamp>) -> Result<(), String> {
    if bytes.len() as u64 > MAX_JSON {
        return Err("JSON file exceeds 1 MiB".into());
    }
    let mut pending = Pending::create(path, 0)?;
    pending
        .file
        .write_all(bytes)
        .and_then(|_| pending.file.sync_all())
        .map_err(|_| "Cannot save project or receipt")?;
    if !pending.still_owned() || previous.as_ref().is_some_and(|stamp| !stamp.matches(path)) {
        return Err("Destination changed while saving".into());
    }
    if previous.is_some() {
        fs::rename(&pending.path, path)
    } else {
        fs::hard_link(&pending.path, path)
    }
    .map_err(|_| "Cannot publish project or receipt")?;
    Ok(())
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

struct Fingerprint {
    path: PathBuf,
    stamp: SourceStamp,
    hash: String,
}

impl Fingerprint {
    fn inputs(job: &Job, base: &Path, cancel: &AtomicBool) -> Result<Vec<Self>, String> {
        let mut sources = Vec::new();
        for node in &job.nodes {
            let input = match node.kind.as_str() {
                "csv" => file_path(base, node, true)?,
                "lookup" => file_path(
                    base,
                    &crate::Node {
                        key: node.value.clone(),
                        kind: "csv".into(),
                        ..node.clone()
                    },
                    true,
                )?,
                _ => continue,
            };
            sources.push(Self::read(input, cancel)?);
        }
        Ok(sources)
    }

    fn read(path: PathBuf, cancel: &AtomicBool) -> Result<Self, String> {
        check_cancel(cancel)?;
        if !exists(&path)? {
            return Err("Missing workflow artifact".into());
        }
        let mut file = File::open(&path).map_err(|_| "Cannot open workflow artifact")?;
        let stamp = SourceStamp::read(&file).map_err(|_| "Cannot inspect workflow artifact")?;
        let mut sha = Sha256::new();
        let mut buffer = vec![0; 256 * 1024];
        loop {
            check_cancel(cancel)?;
            let size = file
                .read(&mut buffer)
                .map_err(|_| "Cannot fingerprint workflow artifact")?;
            if size == 0 {
                break;
            }
            sha.update(&buffer[..size]);
        }
        let result = Self {
            path,
            stamp,
            hash: format!("{:x}", sha.finalize()),
        };
        result.check()?;
        Ok(result)
    }

    fn check(&self) -> Result<(), String> {
        if self.stamp.matches(&self.path) {
            Ok(())
        } else {
            Err("Workflow artifact changed during execution".into())
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    version: u32,
    workflow: String,
    inputs: Vec<String>,
    output: String,
    read: u64,
    written: u64,
    filtered: u64,
    per_node: BTreeMap<u32, u64>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    receipt: Receipt,
    sha256: String,
}

impl Receipt {
    fn checksum(&self) -> Result<String, String> {
        serde_json::to_vec(self)
            .map(|b| digest(&b))
            .map_err(|_| "Cannot encode receipt".into())
    }

    fn save(self, path: &Path) -> Result<(), String> {
        let envelope = Envelope {
            sha256: self.checksum()?,
            receipt: self,
        };
        let bytes = serde_json::to_vec(&envelope).map_err(|_| "Cannot encode receipt")?;
        publish(path, &bytes, None)
    }

    fn verify(
        path: &Path,
        workflow: &str,
        inputs: &[String],
        output: &str,
    ) -> Result<(Stats, SourceStamp), String> {
        let (bytes, stamp) = read_json(path)?;
        let Envelope { receipt, sha256 } =
            serde_json::from_slice(&bytes).map_err(|_| "Invalid receipt JSON")?;
        if receipt.version != 1
            || receipt.checksum()? != sha256
            || receipt.workflow != workflow
            || receipt.inputs != inputs
            || receipt.output != output
            || receipt.written.checked_add(receipt.filtered) != Some(receipt.read)
        {
            return Err("Receipt does not match the current workflow, inputs or output".into());
        }
        Ok((
            Stats {
                read: receipt.read,
                written: receipt.written,
                filtered: receipt.filtered,
                per_node: receipt.per_node,
            },
            stamp,
        ))
    }
}

// Recheck cheap metadata at workflow boundaries. A large input is only
// fingerprinted once per workflow, never once per following workflow.
fn check_completed(files: &BTreeMap<PathBuf, SourceStamp>) -> Result<(), String> {
    if files.iter().any(|(path, stamp)| !stamp.matches(path)) {
        return Err("A completed workflow changed during execution".into());
    }
    Ok(())
}

/// Receipt verification replays saved counters. Only streaming measures rows
/// processed in the current run. Sealing starts after atomic CSV publication.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Checking,
    Streaming,
    Verifying,
    Sealing,
}

/// Execute a saved project in order. Progress indices are zero-based. Resume
/// only skips a completed workflow after checking all its file fingerprints.
pub fn run_project(
    path: &Path,
    write: bool,
    resume: bool,
    mut progress: impl FnMut(usize, &Stats),
    cancel: &AtomicBool,
) -> Result<Vec<WorkflowResult>, String> {
    observe_project(
        path,
        write,
        resume,
        |index, phase, stats| {
            // Preserve the snapshot contract for the CLI and existing consumers.
            if phase != Phase::Sealing && (phase != Phase::Verifying || !stats.per_node.is_empty())
            {
                progress(index, stats);
            }
        },
        cancel,
    )
}

/// Like run_project, with the active phase for live monitors. Only a successful
/// return confirms the complete run, including the final stability check.
pub fn observe_project(
    path: &Path,
    write: bool,
    resume: bool,
    progress: impl FnMut(usize, Phase, &Stats),
    cancel: &AtomicBool,
) -> Result<Vec<WorkflowResult>, String> {
    execute_project(path, None, write, resume, progress, cancel)
}

/// Export one saved workflow by its file path. Its receipt can be
/// verified by a later project resume, even after reordering the manifest.
pub fn export_workflow(
    path: &Path,
    workflow: &Path,
    mut progress: impl FnMut(&Stats),
    cancel: &AtomicBool,
) -> Result<Stats, String> {
    execute_project(
        path,
        Some(workflow),
        true,
        false,
        |_, phase, stats| {
            if phase != Phase::Sealing {
                progress(stats);
            }
        },
        cancel,
    )?
    .pop()
    .map(|result| result.stats)
    .ok_or_else(|| "Unknown workflow".into())
}

fn execute_project(
    path: &Path,
    selected: Option<&Path>,
    write: bool,
    resume: bool,
    mut progress: impl FnMut(usize, Phase, &Stats),
    cancel: &AtomicBool,
) -> Result<Vec<WorkflowResult>, String> {
    if resume && !write {
        return Err("Resume requires an export".into());
    }
    let (project, manifest) = Project::snapshot(path)?;
    if project.workflows.is_empty() {
        return Err("Add a workflow before running the project".into());
    }
    let range = if let Some(workflow) = selected {
        if !exists(workflow)? {
            return Err("Missing workflow file".into());
        }
        let workflow = workflow
            .canonicalize()
            .map_err(|_| "Workflow path unavailable")?;
        let folder = root(path)?;
        let index = project
            .workflows
            .iter()
            .position(|name| folder.join(name) == workflow)
            .ok_or("Workflow is not in the saved project")?;
        index..index + 1
    } else {
        0..project.workflows.len()
    };
    let mut results = Vec::with_capacity(range.len());
    let mut outputs = BTreeSet::new();
    let mut completed = BTreeMap::new();
    for index in range {
        progress(index, Phase::Checking, &Stats::default());
        let mut execute = || -> Result<WorkflowResult, String> {
            check_cancel(cancel)?;
            check_completed(&completed)?;
            if !manifest.matches(path) {
                return Err("Project changed during execution".into());
            }
            let job_path = project.resolve(path, index)?;
            let base = job_path.parent().ok_or("Invalid workflow location")?;
            let (bytes, job_stamp) = read_json(&job_path)?;
            let unchanged = || {
                if !manifest.matches(path) || !job_stamp.matches(&job_path) {
                    return Err("Workflow or project changed during execution".to_owned());
                }
                Ok(())
            };
            let job: Job = serde_json::from_slice(&bytes).map_err(|_| "Invalid job JSON")?;
            let csv = output_path(&job, base)?;
            if !outputs.insert(csv.clone()) {
                return Err("Duplicate workflow output".into());
            }
            let pair = write.then(|| receipt_pair(&csv)).transpose()?;
            if let Some((_, true)) = &pair {
                if !resume {
                    return Err("Export already exists. Verify it with --resume".into());
                }
                progress(index, Phase::Verifying, &Stats::default());
            }
            let mut stream = || {
                let result = run(
                    &job,
                    base,
                    !write,
                    |stats| {
                        progress(index, Phase::Streaming, stats);
                        // The last snapshot precedes atomic CSV publication. Stop
                        // the worker here if the saved configuration was edited.
                        if unchanged().is_err() {
                            cancel.store(true, Ordering::Relaxed);
                        }
                    },
                    cancel,
                );
                unchanged()?;
                result
            };
            let Some((receipt, skipped)) = pair else {
                let stats = stream()?;
                return Ok(WorkflowResult {
                    stats,
                    skipped: false,
                });
            };
            let workflow = digest(&bytes);
            let sources = Fingerprint::inputs(&job, base, cancel)?;
            let inputs = sources.iter().map(|s| s.hash.clone()).collect::<Vec<_>>();
            let stable = || -> Result<(), String> {
                unchanged()?;
                check_completed(&completed)?;
                sources.iter().try_for_each(Fingerprint::check)
            };
            stable()?;
            let (stats, output, receipt_stamp) = if skipped {
                let output = Fingerprint::read(csv, cancel)?;
                let (stats, stamp) = Receipt::verify(&receipt, &workflow, &inputs, &output.hash)?;
                progress(index, Phase::Verifying, &stats);
                check_cancel(cancel)?;
                stable()?;
                output.check()?;
                (stats, output, stamp)
            } else {
                let stats = stream()?;
                // Publication is the commit point. Finish the receipt before
                // acknowledging cancellation between workflows.
                progress(index, Phase::Sealing, &stats);
                let output = Fingerprint::read(csv, &AtomicBool::new(false))?;
                stable()?;
                output.check()?;
                Receipt {
                    version: 1,
                    workflow,
                    inputs,
                    output: output.hash.clone(),
                    read: stats.read,
                    written: stats.written,
                    filtered: stats.filtered,
                    per_node: stats.per_node.clone(),
                }
                .save(&receipt)?;
                let stamp = receipt
                    .symlink_metadata()
                    .and_then(SourceStamp::from_metadata)
                    .map_err(|_| "Cannot inspect saved receipt")?;
                (stats, output, stamp)
            };
            completed.insert(job_path, job_stamp);
            completed.insert(receipt, receipt_stamp);
            completed.insert(output.path, output.stamp);
            completed.extend(sources.into_iter().map(|f| (f.path, f.stamp)));
            Ok(WorkflowResult { stats, skipped })
        };
        let result = execute().map_err(|reason| format!("Workflow {}: {reason}", index + 1))?;
        results.push(result);
    }
    check_completed(&completed)?;
    Ok(results)
}
