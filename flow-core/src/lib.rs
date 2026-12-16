//! Validate and stream a single CSV pipeline without keeping source rows in memory.

mod lookup;
mod mapping;
pub mod project;
pub mod strict_csv;
use csv::{ReaderBuilder, StringRecord, WriterBuilder};
use mapping::Projection;
pub use mapping::{Field, Mapping};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Job {
    pub version: u32,
    pub name: String,
    pub nodes: Vec<Node>,
    pub links: Vec<Link>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Node {
    pub id: u32,
    pub x: f32,
    pub y: f32,
    pub kind: String,
    pub key: String,
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mapping: Option<Mapping>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Link {
    pub from: u32,
    pub to: u32,
}

#[derive(Default, Clone, Debug, Serialize)]
pub struct Stats {
    pub read: u64,
    /// Rows accepted for output, including simulated rows during a dry run.
    pub written: u64,
    pub filtered: u64,
    pub per_node: BTreeMap<u32, u64>,
}

/// Audit stores a bounded sample of problems, never the source records.
pub const MAX_REJECTION_SAMPLES: usize = 100;

#[derive(Default, Clone, Debug, Serialize)]
pub struct Audit {
    pub stats: Stats,
    pub rejected: u64,
    pub samples: Vec<Rejection>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Rejection {
    /// One-based CSV data record number, including rows skipped by filters.
    pub row: u64,
    pub node: u32,
    pub reason: String,
}

// Keep failures out of the allocator until a sample or a fatal error is emitted.
struct RowError {
    node: u32,
    field: Option<usize>,
    reason: &'static str,
}

impl RowError {
    fn describe(&self) -> String {
        match self.field {
            Some(index) => format!("mapping field {}: {}", index + 1, self.reason),
            None => self.reason.to_owned(),
        }
    }
}

fn error(id: u32, reason: &str) -> String {
    format!("Node {id}: {reason}")
}

fn delimiter(node: &Node) -> Result<u8, String> {
    match node.value.as_bytes() {
        b"" => Ok(b','),
        b"\\t" | b"\t" => Ok(b'\t'),
        [byte] if byte.is_ascii_graphic() && *byte != b'"' => Ok(*byte),
        _ => Err(error(node.id, "expected one ASCII delimiter or tab")),
    }
}

fn validate_node(node: &Node) -> Result<(), String> {
    if node.key.trim().is_empty() {
        return Err(error(node.id, "missing path or field"));
    }
    if node.kind != "module" && node.mapping.is_some() {
        return Err(error(node.id, "mapping requires a module node"));
    }
    match node.kind.as_str() {
        "module" => {
            if !node.value.is_empty() {
                return Err(error(node.id, "module value must be empty"));
            }
            node.mapping
                .as_ref()
                .ok_or_else(|| error(node.id, "missing module mapping"))?
                .validate(node.id, &node.key)?;
        }
        "csv" | "output" => {
            let path = Path::new(&node.key);
            if node.key.contains(['\\', ':', '\0'])
                || node.key.ends_with('/')
                || path
                    .components()
                    .any(|p| !matches!(p, Component::Normal(_)))
            {
                return Err(error(
                    node.id,
                    "expected a relative path inside the project",
                ));
            }
            if node.kind == "output"
                && !path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("csv"))
            {
                return Err(error(node.id, "output must be a CSV file"));
            }
            delimiter(node)?;
        }
        "select" => {
            let mut names = BTreeSet::new();
            for name in node.key.split(',').map(str::trim) {
                if name.is_empty() || !names.insert(name) {
                    return Err(error(node.id, "empty or duplicate selection"));
                }
            }
        }
        "rename" if node.value.trim().is_empty() => {
            return Err(error(node.id, "missing new field name"));
        }
        "lookup" => lookup::validate(node)?,
        "filter" | "required" | "rename" => {}
        _ => return Err(error(node.id, "unsupported operation")),
    }
    Ok(())
}

/// Validate the graph and return node IDs in execution order, independent of canvas order.
pub fn validate(job: &Job) -> Result<Vec<u32>, String> {
    if job.version != 1 {
        return Err("Unsupported job version".into());
    }
    let mut ids = BTreeSet::new();
    let mut lookups = 0;
    let (mut input, mut output) = (None, None);
    for node in &job.nodes {
        if !ids.insert(node.id) {
            return Err(error(node.id, "duplicate node ID"));
        }
        validate_node(node)?;
        match node.kind.as_str() {
            "csv" if input.replace(node.id).is_some() => {
                return Err(error(node.id, "multiple inputs"))
            }
            "output" if output.replace(node).is_some() => {
                return Err(error(node.id, "multiple outputs"))
            }
            "lookup" => {
                lookups += 1;
                if lookups > 8 {
                    return Err(error(node.id, "at most eight lookup tables per job"));
                }
            }
            _ => {}
        }
    }
    let mut cursor = input.ok_or("Add one CSV input")?;
    let destination = output.ok_or("Add one CSV output")?;
    let output = destination.id;
    let mut next = BTreeMap::new();
    let mut incoming = BTreeSet::new();
    for link in &job.links {
        for id in [link.from, link.to] {
            if !ids.contains(&id) {
                return Err(error(id, "link refers to a missing node"));
            }
        }
        if link.from == output
            || !incoming.insert(link.to)
            || next.insert(link.from, link.to).is_some()
        {
            return Err(error(link.from, "expected one linear pipeline"));
        }
    }
    for node in &job.nodes {
        if node.kind == "lookup" && Path::new(&node.value) == Path::new(&destination.key) {
            return Err(error(node.id, "lookup and output must differ"));
        }
        if node.kind == "module" && next.get(&node.id) != Some(&output) {
            return Err(error(
                node.id,
                "place the module directly before CSV output",
            ));
        }
    }
    let mut order = Vec::with_capacity(ids.len());
    loop {
        if !ids.remove(&cursor) {
            return Err(error(cursor, "cycle in pipeline"));
        }
        order.push(cursor);
        if cursor == output {
            break;
        }
        cursor = *next
            .get(&cursor)
            .ok_or_else(|| error(cursor, "missing outgoing link"))?;
    }
    if let Some(id) = ids.first() {
        return Err(error(*id, "disconnected node or cycle"));
    }
    Ok(order)
}

// Resolve fields once. The per-row loop uses original column indexes, including
// after a selection changes order or a rename changes the visible field name.
enum Step<'a> {
    Filter(usize, &'a str),
    Required(usize),
    Project,
    Lookup(lookup::Lookup),
    Module(Projection<'a>),
}

struct Plan<'a> {
    steps: Vec<(u32, Step<'a>, u64)>,
    columns: Vec<(&'a str, usize)>,
}

impl<'a> Plan<'a> {
    fn compile(
        nodes: &[&'a Node],
        headers: &'a StringRecord,
        root: &Path,
        cancel: &AtomicBool,
    ) -> Result<Self, String> {
        let mut columns: Vec<_> = headers.iter().zip(0..).collect();
        let mut steps = Vec::new();
        for node in &nodes[1..nodes.len() - 1] {
            let find = |name: &str| {
                columns
                    .iter()
                    .position(|(h, _)| *h == name)
                    .ok_or_else(|| error(node.id, "field not found in preceding columns"))
            };
            let step = match node.kind.as_str() {
                "module" => {
                    let mapping = node
                        .mapping
                        .as_ref()
                        .ok_or_else(|| error(node.id, "missing module mapping"))?;
                    let projection = Projection::compile(node.id, mapping, &columns)?;
                    columns = mapping
                        .fields
                        .iter()
                        .map(|field| field.target.as_str())
                        .zip(0..)
                        .collect();
                    Step::Module(projection)
                }
                "lookup" => {
                    let company = columns[find("company_id")?].1;
                    let field = columns[find(&node.key)?].1;
                    if headers.get(company) != Some("company_id") || company == field {
                        return Err(error(
                            node.id,
                            "lookup requires the original company_id column",
                        ));
                    }
                    Step::Lookup(lookup::Lookup::compile(root, node, company, field, cancel)?)
                }
                "filter" => Step::Filter(columns[find(&node.key)?].1, &node.value),
                "required" => Step::Required(columns[find(&node.key)?].1),
                "rename" => {
                    let field = find(&node.key)?;
                    if columns
                        .iter()
                        .any(|(name, _)| *name == node.value && *name != node.key)
                    {
                        return Err(error(node.id, "duplicate output field"));
                    }
                    columns[field].0 = &node.value;
                    Step::Project
                }
                "select" => {
                    columns = node
                        .key
                        .split(',')
                        .map(|s| find(s.trim()).map(|i| columns[i]))
                        .collect::<Result<_, _>>()?;
                    Step::Project
                }
                _ => return Err(error(node.id, "unexpected operation")),
            };
            steps.push((node.id, step, 0));
        }
        Ok(Self { steps, columns })
    }

    fn apply(
        &mut self,
        row: &mut StringRecord,
        scratch: &mut StringRecord,
        exporting: bool,
    ) -> Result<bool, RowError> {
        for (id, step, passed) in &mut self.steps {
            let reject = |reason| RowError {
                node: *id,
                field: None,
                reason,
            };
            match step {
                Step::Filter(i, value) if &row[*i] != *value => return Ok(false),
                Step::Lookup(table) => {
                    table.apply(row, scratch).map_err(reject)?;
                    std::mem::swap(row, scratch);
                }
                Step::Module(projection) => {
                    // The module is terminal, so a dry run can skip materialization.
                    projection.apply(*id, row, exporting.then_some(scratch))?;
                    if exporting {
                        std::mem::swap(row, scratch);
                    }
                }
                Step::Required(i) if row[*i].trim().is_empty() => {
                    return Err(reject("required field is blank"));
                }
                _ => {}
            }
            *passed += 1;
        }
        Ok(true)
    }

    fn snapshot(&self, stats: &mut Stats, input: u32, output: u32) {
        stats.per_node.insert(input, stats.read);
        for (id, _, count) in &self.steps {
            stats.per_node.insert(*id, *count);
        }
        stats.per_node.insert(output, stats.written);
    }

    fn check_lookups(&self) -> Result<(), String> {
        for (_, step, _) in &self.steps {
            if let Step::Lookup(table) = step {
                table.unchanged()?;
            }
        }
        Ok(())
    }
}

// Paths have already passed the lexical checks. Check every existing component
// too, including dangling links. Never create project folders on the user's behalf.
fn file_path(root: &Path, node: &Node, dry_run: bool) -> Result<PathBuf, String> {
    let mut path = root.to_owned();
    let mut parts = Path::new(&node.key).components().peekable();
    while let Some(part) = parts.next() {
        path.push(part);
        let last = parts.peek().is_none();
        let output = node.kind == "output";
        match fs::symlink_metadata(&path) {
            Ok(m) if m.is_symlink() => {
                return Err(error(node.id, "symbolic links are not allowed"))
            }
            Ok(m) if !last && m.is_dir() => {}
            Ok(m) if last && m.is_file() && (!output || dry_run) => {}
            Ok(_) if last && output => return Err(error(node.id, "output already exists")),
            Err(e) if last && output && e.kind() == ErrorKind::NotFound => {}
            _ => return Err(error(node.id, "file or parent folder is unavailable")),
        }
    }
    Ok(path)
}

// Detect common edits, replacement and truncation without re-reading a large file.
#[derive(PartialEq, Eq)]
struct SourceStamp {
    length: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}

impl SourceStamp {
    fn read(file: &File) -> std::io::Result<Self> {
        Self::from_metadata(file.metadata()?)
    }

    fn from_metadata(metadata: fs::Metadata) -> std::io::Result<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Ok(Self {
            length: metadata.len(),
            modified: metadata.modified()?,
            #[cfg(unix)]
            identity: (
                metadata.dev(),
                metadata.ino(),
                metadata.ctime(),
                metadata.ctime_nsec(),
            ),
        })
    }

    fn matches(&self, path: &Path) -> bool {
        path.symlink_metadata().is_ok_and(|metadata| {
            metadata.is_file() && Self::from_metadata(metadata).is_ok_and(|stamp| stamp == *self)
        })
    }
}

fn input_error(node: u32, err: &csv::Error, reason: &str) -> String {
    if matches!(err.kind(),csv::ErrorKind::Io(e) if e.kind()==ErrorKind::InvalidData) {
        error(
            node,
            "invalid CSV quoting or record exceeds 16 MiB or 65536 fields",
        )
    } else {
        error(node, reason)
    }
}

type InputReader = csv::Reader<strict_csv::Checked<File>>;

fn open_input(
    input: &Node,
    source: &Path,
) -> Result<(InputReader, StringRecord, SourceStamp), String> {
    let file = File::open(source).map_err(|_| error(input.id, "cannot open CSV input"))?;
    let stamp =
        SourceStamp::read(&file).map_err(|_| error(input.id, "cannot inspect CSV input"))?;
    let separator = delimiter(input)?;
    let mut reader = ReaderBuilder::new()
        .buffer_capacity(32 * 1024)
        .delimiter(separator)
        .from_reader(strict_csv::Checked::new(file, separator));
    let headers = reader
        .headers()
        .map_err(|e| input_error(input.id, &e, "invalid CSV headers"))?
        .clone();
    let mut seen = BTreeSet::new();
    if headers.is_empty()
        || headers
            .iter()
            .any(|h| h.trim().is_empty() || !seen.insert(h))
    {
        return Err(error(input.id, "missing or duplicate input headers"));
    }
    Ok((reader, headers, stamp))
}

/// Read the raw source headers while the rest of the job is still being edited.
pub fn input_headers(job: &Job, root: &Path) -> Result<Vec<String>, String> {
    let mut sources = job.nodes.iter().filter(|node| node.kind == "csv");
    let input = sources.next().ok_or("Add one CSV input")?;
    if sources.next().is_some() {
        return Err("Expected exactly one CSV input".into());
    }
    validate_node(input)?;
    let root = root
        .canonicalize()
        .map_err(|_| "Project folder is unavailable")?;
    let source = file_path(&root, input, true)?;
    let (_, headers, _) = open_input(input, &source)?;
    Ok(headers.iter().map(str::to_owned).collect())
}

struct Pending {
    path: PathBuf,
    file: File,
}

impl Pending {
    fn create(destination: &Path, id: u32) -> Result<Self, String> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        for _ in 0..32 {
            let nonce = NEXT.fetch_add(1, Ordering::Relaxed);
            let path =
                destination.with_file_name(format!(".erp-flow-{}-{nonce}.tmp", std::process::id()));
            match options.open(&path) {
                Ok(file) => return Ok(Self { path, file }),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(_) => break,
            }
        }
        Err(error(id, "cannot create a private output file"))
    }

    fn still_owned(&self) -> bool {
        let Ok(current) = self.path.symlink_metadata() else {
            return false;
        };
        if !current.is_file() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            self.file.metadata().is_ok_and(|original| {
                original.dev() == current.dev() && original.ino() == current.ino()
            })
        }
        #[cfg(not(unix))]
        {
            true
        }
    }

    fn publish(&self, root: &Path, output: &Node, cancel: &AtomicBool) -> Result<(), String> {
        let destination = file_path(root, output, false)?;
        if !self.still_owned() {
            return Err(error(output.id, "temporary output changed during the job"));
        }
        // Linking a complete file is atomic and unlike rename cannot replace an
        // existing destination, even if another writer wins after the check.
        check_cancel(cancel)?;
        fs::hard_link(&self.path, destination)
            .map_err(|_| error(output.id, "cannot publish output without replacement"))
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if self.still_owned() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("Job cancelled".into());
    }
    Ok(())
}

/// Stream the selected records. No file is created during a dry run. The
/// caller sees an initial zero snapshot, periodic counts and the final counts.
pub fn run(
    job: &Job,
    root: &Path,
    dry_run: bool,
    progress: impl FnMut(&Stats),
    cancel: &AtomicBool,
) -> Result<Stats, String> {
    let mode = if dry_run {
        Mode::Validate
    } else {
        Mode::Export
    };
    stream(job, root, mode, progress, cancel).map(|report| report.stats)
}

/// Read every record and count invalid rows without publishing a file.
/// Stops on invalid CSV structure, configuration and I/O errors.
pub fn audit(
    job: &Job,
    root: &Path,
    progress: impl FnMut(&Stats),
    cancel: &AtomicBool,
) -> Result<Audit, String> {
    stream(job, root, Mode::Audit, progress, cancel)
}

#[derive(PartialEq, Eq)]
enum Mode {
    Validate,
    Audit,
    Export,
}

fn stream(
    job: &Job,
    root: &Path,
    mode: Mode,
    mut progress: impl FnMut(&Stats),
    cancel: &AtomicBool,
) -> Result<Audit, String> {
    let dry_run = mode != Mode::Export;
    let order = validate(job)?;
    let by_id: BTreeMap<_, _> = job.nodes.iter().map(|n| (n.id, n)).collect();
    let nodes: Vec<_> = order.iter().map(|id| by_id[id]).collect();
    let input = nodes[0];
    let output = nodes[nodes.len() - 1];
    let mut report = Audit::default();
    let stats = &mut report.stats;
    stats.per_node = order.into_iter().map(|id| (id, 0)).collect();
    progress(stats);
    check_cancel(cancel)?;
    let root = root
        .canonicalize()
        .map_err(|_| "Project folder is unavailable")?;
    let source = file_path(&root, input, dry_run)?;
    let destination = file_path(&root, output, dry_run)?;
    if source == destination {
        return Err(error(output.id, "input and output must differ"));
    }
    let (mut reader, headers, stamp) = open_input(input, &source)?;
    let mut plan = Plan::compile(&nodes, &headers, &root, cancel)?;
    // Module projections already materialize fields in their final order.
    // Selections can omit or reorder source columns and must keep the indexed path.
    let whole_record = matches!(plan.steps.last(), Some((_, Step::Module(_), _)))
        || (plan.columns.len() == headers.len()
            && plan
                .columns
                .iter()
                .enumerate()
                .all(|(i, (_, col))| i == *col));
    let check_sources = |plan: &Plan| {
        if !stamp.matches(&file_path(&root, input, true)?) {
            return Err(error(input.id, "CSV input changed during the job"));
        }
        plan.check_lookups()
    };
    let pending = if dry_run {
        None
    } else {
        Some(Pending::create(&destination, output.id)?)
    };
    let separator = delimiter(output)?;
    let mut writer = pending.as_ref().map(|p| {
        WriterBuilder::new()
            .buffer_capacity(64 * 1024)
            .delimiter(separator)
            .from_writer(&p.file)
    });
    let write_error = || error(output.id, "cannot write CSV output");
    if let Some(w) = &mut writer {
        w.write_record(plan.columns.iter().map(|(name, _)| *name))
            .map_err(|_| write_error())?;
    }
    let mut last = Instant::now();
    let mut row = StringRecord::new();
    let mut mapped = StringRecord::new();
    loop {
        check_cancel(cancel)?;
        if !reader
            .read_record(&mut row)
            .map_err(|e| input_error(input.id, &e, "invalid CSV row"))?
        {
            break;
        }
        stats.read += 1;
        match plan.apply(&mut row, &mut mapped, !dry_run) {
            Ok(true) => {
                if let Some(w) = &mut writer {
                    if whole_record {
                        w.write_byte_record(row.as_byte_record())
                    } else {
                        w.write_record(plan.columns.iter().map(|(_, i)| &row[*i]))
                    }
                    .map_err(|_| write_error())?;
                }
                stats.written += 1;
            }
            Ok(false) => stats.filtered += 1,
            Err(problem) if mode == Mode::Audit => {
                report.rejected += 1;
                if report.samples.len() < MAX_REJECTION_SAMPLES {
                    report.samples.push(Rejection {
                        row: stats.read,
                        node: problem.node,
                        reason: problem.describe(),
                    });
                }
            }
            Err(problem) => {
                return Err(error(
                    problem.node,
                    &format!("{} at record {}", problem.describe(), stats.read),
                ));
            }
        }
        if stats.read.is_multiple_of(65_536) {
            check_sources(&plan)?;
        }
        if stats.read.is_multiple_of(10_000)
            || (stats.read.is_multiple_of(128) && last.elapsed() >= Duration::from_millis(50))
        {
            plan.snapshot(stats, input.id, output.id);
            progress(stats);
            last = Instant::now();
        }
    }
    if let Some(mut w) = writer {
        w.flush().map_err(|_| write_error())?;
    }
    plan.snapshot(stats, input.id, output.id);
    progress(stats);
    check_cancel(cancel)?;
    if let Some(file) = &pending {
        file.file
            .sync_all()
            .map_err(|_| error(output.id, "cannot sync output"))?;
    }
    check_sources(&plan)?;
    if let Some(file) = &pending {
        file.publish(&root, output, cancel)?;
    }
    Ok(report)
}
