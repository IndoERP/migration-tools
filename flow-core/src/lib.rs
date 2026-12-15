//! Validate and stream a single CSV pipeline without keeping source rows in memory.

mod mapping;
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

#[derive(Default, Clone, Debug)]
pub struct Stats {
    pub read: u64,
    /// Rows accepted for output, including simulated rows during a dry run.
    pub written: u64,
    pub filtered: u64,
    pub per_node: BTreeMap<u32, u64>,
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
            "output" if output.replace(node.id).is_some() => {
                return Err(error(node.id, "multiple outputs"))
            }
            _ => {}
        }
    }
    let mut cursor = input.ok_or("Add one CSV input")?;
    let output = output.ok_or("Add one CSV output")?;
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
    Module(Projection<'a>),
}

struct Plan<'a> {
    steps: Vec<(u32, Step<'a>)>,
    columns: Vec<(&'a str, usize)>,
}

impl<'a> Plan<'a> {
    fn compile(nodes: &[&'a Node], headers: &'a StringRecord) -> Result<Self, String> {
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
            steps.push((node.id, step));
        }
        Ok(Self { steps, columns })
    }

    fn apply<'r>(
        &self,
        row: &'r StringRecord,
        mapped: &'r mut StringRecord,
        stats: &mut Stats,
    ) -> Result<Option<&'r StringRecord>, String> {
        for (id, step) in &self.steps {
            match step {
                Step::Filter(i, value) if &row[*i] != *value => return Ok(None),
                Step::Module(projection) => {
                    // Validation guarantees the module ends the pipeline.
                    projection.apply(*id, stats.read, row, mapped)?;
                    *stats.per_node.entry(*id).or_default() += 1;
                    return Ok(Some(mapped));
                }
                Step::Required(i) if row[*i].trim().is_empty() => {
                    return Err(error(*id, "required field is blank"));
                }
                _ => {}
            }
            *stats.per_node.entry(*id).or_default() += 1;
        }
        Ok(Some(row))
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

fn open_input(input: &Node, source: &Path) -> Result<(csv::Reader<File>, StringRecord), String> {
    let mut reader = ReaderBuilder::new()
        .delimiter(delimiter(input)?)
        .from_path(source)
        .map_err(|_| error(input.id, "cannot open CSV input"))?;
    let headers = reader
        .headers()
        .map_err(|_| error(input.id, "invalid CSV headers"))?
        .clone();
    let mut seen = BTreeSet::new();
    if headers.is_empty()
        || headers
            .iter()
            .any(|h| h.trim().is_empty() || !seen.insert(h))
    {
        return Err(error(input.id, "missing or duplicate input headers"));
    }
    Ok((reader, headers))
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
    let (_, headers) = open_input(input, &source)?;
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
        self.file
            .sync_all()
            .map_err(|_| error(output.id, "cannot sync output"))?;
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
    mut progress: impl FnMut(&Stats),
    cancel: &AtomicBool,
) -> Result<Stats, String> {
    let order = validate(job)?;
    let by_id: BTreeMap<_, _> = job.nodes.iter().map(|n| (n.id, n)).collect();
    let nodes: Vec<_> = order.iter().map(|id| by_id[id]).collect();
    let input = nodes[0];
    let output = nodes[nodes.len() - 1];
    let mut stats = Stats {
        per_node: order.into_iter().map(|id| (id, 0)).collect(),
        ..Stats::default()
    };
    progress(&stats);
    check_cancel(cancel)?;
    let root = root
        .canonicalize()
        .map_err(|_| "Project folder is unavailable")?;
    let source = file_path(&root, input, dry_run)?;
    let destination = file_path(&root, output, dry_run)?;
    if source == destination {
        return Err(error(output.id, "input and output must differ"));
    }
    let (mut reader, headers) = open_input(input, &source)?;
    let plan = Plan::compile(&nodes, &headers)?;
    let pending = if dry_run {
        None
    } else {
        Some(Pending::create(&destination, output.id)?)
    };
    let separator = delimiter(output)?;
    let mut writer = pending.as_ref().map(|p| {
        WriterBuilder::new()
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
            .map_err(|_| error(input.id, "invalid CSV row"))?
        {
            break;
        }
        stats.read += 1;
        *stats.per_node.entry(input.id).or_default() += 1;
        if let Some(row) = plan.apply(&row, &mut mapped, &mut stats)? {
            if let Some(w) = &mut writer {
                w.write_record(plan.columns.iter().map(|(_, i)| &row[*i]))
                    .map_err(|_| write_error())?;
            }
            stats.written += 1;
            *stats.per_node.entry(output.id).or_default() += 1;
        } else {
            stats.filtered += 1;
        }
        if stats.read.is_multiple_of(10_000) || last.elapsed() >= Duration::from_millis(50) {
            progress(&stats);
            last = Instant::now();
        }
    }
    if let Some(mut w) = writer {
        w.flush().map_err(|_| write_error())?;
    }
    progress(&stats);
    check_cancel(cancel)?;
    if let Some(file) = &pending {
        file.publish(&root, output, cancel)?;
    }
    Ok(stats)
}
