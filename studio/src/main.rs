//! Visual editor for local, versioned migration jobs.
use eframe::egui::{self, *};
use erp_flow_core::{
    Audit, Field, Job, Link, Mapping, Node, Stats, audit, input_headers, run, validate,
};
use std::{
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tempfile::{NamedTempFile, TempDir};

mod activity;
mod canvas;
mod catalog;
mod discovery;
mod mapper;
mod mcp;
mod native_discovery;
mod projects;
mod review;
mod table;

const fn color(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}
mod chrome;
mod workspace;
use chrome::*;

const BG: Color32 = color(18, 21, 26);
const SUBTLE: Color32 = color(21, 25, 31);
const PANEL: Color32 = color(29, 34, 41);
const RAISED: Color32 = color(39, 46, 55);
const LINE: Color32 = color(54, 64, 76);
const TEXT: Color32 = color(232, 238, 244);
const DIM: Color32 = color(162, 176, 193);
const MINT: Color32 = color(86, 212, 239);
const BLUE: Color32 = color(130, 180, 255);
const LILAC: Color32 = color(190, 160, 255);
const GOLD: Color32 = color(247, 190, 104);
const DANGER: Color32 = color(255, 132, 134);
const SUCCESS: Color32 = color(113, 220, 173);
const TYPES: [&str; 8] = [
    "csv", "filter", "required", "rename", "select", "lookup", "module", "output",
];
fn spec(
    kind: &str,
) -> (
    &'static str,
    &'static str,
    Color32,
    &'static str,
    &'static str,
) {
    match kind {
        "csv" => ("IN", "CSV input", BLUE, "Source file", "Delimiter"),
        "filter" => ("==", "Filter rows", LILAC, "Column", "Equals"),
        "required" => ("!", "Require value", GOLD, "Required column", ""),
        "rename" => ("Aa", "Rename field", LILAC, "Original column", "New column"),
        "select" => ("||", "Select fields", BLUE, "Columns in output order", ""),
        "lookup" => (
            "ID",
            "Company lookup",
            BLUE,
            "Reference column",
            "Crosswalk CSV",
        ),
        "module" => ("MAP", "Module mapping", MINT, "Target model", ""),
        "output" => ("OUT", "CSV output", MINT, "Destination file", "Delimiter"),
        _ => ("?", "Unknown", GOLD, "Key", "Value"),
    }
}
fn sample() -> Job {
    let steps = [
        ("csv", "orders.csv", ""),
        ("filter", "status", "open"),
        ("module", "demo.order", ""),
        ("output", "ready.csv", ""),
    ];
    let nodes = steps
        .iter()
        .enumerate()
        .map(|(i, (kind, key, value))| Node {
            id: i as u32 + 1,
            kind: kind.to_string(),
            key: key.to_string(),
            value: value.to_string(),
            mapping: (*kind == "module").then(|| Mapping {
                module: "demo_orders".into(),
                fields: [
                    ("ref", "external_id", "trim", true),
                    ("status", "status", "copy", false),
                    ("quantity", "quantity", "integer", true),
                ]
                .into_iter()
                .map(|(source, target, transform, required)| Field {
                    source: source.into(),
                    target: target.into(),
                    transform: transform.into(),
                    required,
                    ..Field::default()
                })
                .collect(),
            }),
            x: i as f32 * 214.,
            y: [42., -42., -42., 42.][i],
        })
        .collect();
    Job {
        version: 1,
        name: "Order preparation".into(),
        nodes,
        links: (1..4).map(|from| Link { from, to: from + 1 }).collect(),
    }
}
fn sample_dir() -> Result<TempDir, std::io::Error> {
    let dir = tempfile::Builder::new()
        .prefix("migration-demo-")
        .tempdir()?;
    let mut file = std::io::BufWriter::new(std::fs::File::create(dir.path().join("orders.csv"))?);
    writeln!(file, "ref,status,quantity")?;
    for n in 1..=100_000 {
        let status = if n % 4 == 0 { "closed" } else { "open" };
        writeln!(file, "D{n:06},{status},{}", 1 + n % 32)?;
    }
    file.flush()?;
    Ok(dir)
}
fn num(n: u64) -> String {
    let raw = n.to_string();
    let mut out = String::new();
    for (i, c) in raw.chars().enumerate() {
        if i > 0 && (raw.len() - i).is_multiple_of(3) {
            out.push(',')
        }
        out.push(c);
    }
    out
}
#[derive(Clone, Copy, Eq, PartialEq)]
enum Mode {
    Validate,
    Audit,
    Export,
}

struct Task {
    cancel: Arc<AtomicBool>,
    progress: Arc<Mutex<Stats>>,
    thread: std::thread::JoinHandle<Result<(Audit, Duration), String>>,
    activity: activity::Activity,
    since: Instant,
    mode: Mode,
}
struct Studio {
    projects: projects::Projects,
    canvas_project: Option<PathBuf>,
    job: Job,
    editor: Option<mapper::Editor>,
    discovery: Option<discovery::Discovery>,
    new_from_source: bool,
    example: Option<TempDir>,
    path: Option<PathBuf>,
    open_path: Option<String>,
    selected: Option<u32>,
    linking: Option<u32>,
    zoom: f32,
    pan: Vec2,
    fit: bool,
    undo: Vec<Job>,
    redo: Vec<Job>,
    status: String,
    error: bool,
    dirty: bool,
    task: Option<Task>,
    stats: Stats,
    elapsed: Duration,
    mode: Mode,
    report: Option<Audit>,
    audit_list: review::AuditList,
    panel: Option<review::PanelKind>,
    library_query: String,
    hide_library: bool,
    hide_inspector: bool,
}
impl Studio {
    fn new() -> Self {
        Self {
            projects: projects::Projects::new(),
            canvas_project: None,
            job: sample(),
            editor: None,
            discovery: None,
            new_from_source: false,
            example: sample_dir().ok(),
            path: None,
            open_path: None,
            selected: Some(3),
            linking: None,
            pan: Vec2::ZERO,
            zoom: 1.,
            fit: true,
            undo: vec![],
            redo: vec![],
            status: "Sample · 100,000 synthetic orders in a temporary folder".into(),
            error: false,
            dirty: false,
            task: None,
            stats: Stats::default(),
            elapsed: Duration::ZERO,
            mode: Mode::Validate,
            report: None,
            audit_list: Default::default(),
            panel: None,
            library_query: String::new(),
            hide_library: false,
            hide_inspector: false,
        }
    }
    fn fail(&mut self, msg: &str) {
        self.error = true;
        self.status = msg.into()
    }
    fn remember(&mut self, old: Job) {
        if self.undo.len() >= 60 {
            self.undo.remove(0);
        }
        self.undo.push(old);
        self.redo.clear();
        self.changed();
    }
    fn changed(&mut self) {
        self.stats = Stats::default();
        self.elapsed = Duration::ZERO;
        self.error = false;
        self.mode = Mode::Validate;
        self.report = None;
        self.panel = None;
        self.dirty = true;
        self.status = "Edited · Validate the job before export".into()
    }
    fn change(&mut self) {
        self.remember(self.job.clone())
    }
    fn history(&mut self, undo: bool) {
        let (src, dst) = if undo {
            (&mut self.undo, &mut self.redo)
        } else {
            (&mut self.redo, &mut self.undo)
        };
        if let Some(job) = src.pop() {
            dst.push(std::mem::replace(&mut self.job, job));
            self.changed();
            self.linking = None;
            self.selected = None;
            self.fit = true
        }
    }
    fn confirm(&self) -> bool {
        (!self.dirty && self.editor.is_none())
            || rfd::MessageDialog::new()
                .set_title("Unsaved job")
                .set_description("Discard unsaved edits?")
                .set_buttons(rfd::MessageButtons::YesNo)
                .show()
                == rfd::MessageDialogResult::Yes
    }
    fn open(&mut self, path: PathBuf) -> bool {
        if self.task.is_some() {
            return false;
        }
        let Ok(job) = read_job(&path) else {
            self.fail("Cannot open this job. Check version, node types and layout.");
            return false;
        };
        if !self.confirm() {
            return false;
        }
        self.canvas_project = self.projects.member(&path);
        self.path = Some(path);
        self.example = None;
        self.job = job;
        self.linking = None;
        self.selected = None;
        self.undo.clear();
        self.redo.clear();
        self.changed();
        self.fit = true;
        self.dirty = false;
        self.status = "Opened · Paths are relative to the job file".into();
        true
    }
    fn temporary(&self) -> bool {
        self.example.is_some()
            || self
                .path
                .as_deref()
                .is_some_and(|p| self.projects.is_demo(p))
    }
    fn save(&mut self, as_copy: bool) {
        let path = if as_copy || self.path.is_none() || self.temporary() {
            rfd::FileDialog::new()
                .set_file_name("pipeline.json")
                .add_filter("Job", &["json"])
                .save_file()
        } else {
            self.path.clone()
        };
        let Some(path) = path else { return };
        if self.projects.is_demo(&path) {
            return self.fail("Save a permanent copy outside the temporary sample.");
        }
        if path.extension().is_none_or(|e| e != "json") {
            return self.fail("Choose a JSON file.");
        }
        if path.to_string_lossy().ends_with(".studio.json")
            || path.to_string_lossy().ends_with(".receipt.json")
        {
            return self.fail("Choose a workflow file, not a project or receipt.");
        }
        if write_job(&path, &self.job).is_err() {
            return self.fail("Cannot save the job. Check the folder permissions.");
        }
        if self.path.as_ref() != Some(&path) {
            self.canvas_project = self.projects.member(&path);
            self.changed();
        }
        self.projects.saved(&path);
        self.path = Some(path);
        self.example = None;
        self.dirty = false;
        self.error = false;
        self.status = "Saved · Put source files beside the job or in its subfolders".into();
    }
    fn root(&self) -> Option<&Path> {
        self.path
            .as_deref()
            .and_then(Path::parent)
            .or_else(|| self.example.as_ref().map(TempDir::path))
    }

    fn edit_mapping(&mut self, index: usize) {
        let node = &self.job.nodes[index];
        let headers = self
            .root()
            .ok_or_else(|| "Save the job beside the input file to load columns.".to_string())
            .and_then(|root| module_headers(&self.job, node.id, root));
        self.editor = Some(mapper::Editor::new(node, headers));
        self.linking = None;
    }

    fn review_source(&mut self, node: Node) {
        let headers = node
            .mapping
            .iter()
            .flat_map(|mapping| mapping.fields.iter().map(|field| field.source.clone()))
            .collect();
        self.discovery = None;
        self.editor = Some(mapper::Editor::new(&node, Ok(headers)));
        self.new_from_source = true;
    }

    fn finish_mapping(&mut self, result: Option<Node>) {
        self.editor = None;
        if std::mem::take(&mut self.new_from_source) {
            if let Some(node) = result {
                let file = |id, kind: &str, path: &str, x| Node {
                    id,
                    x,
                    y: 0.,
                    kind: kind.into(),
                    key: path.into(),
                    value: String::new(),
                    mapping: None,
                };
                self.job = Job {
                    version: 1,
                    name: format!("Prepare {}", node.key),
                    nodes: vec![
                        file(1, "csv", "source.csv", 0.),
                        node,
                        file(3, "output", "ready.csv", 428.),
                    ],
                    links: vec![Link { from: 1, to: 2 }, Link { from: 2, to: 3 }],
                };
                self.selected = Some(2);
                self.linking = None;
                self.example = None;
                self.path = None;
                self.undo.clear();
                self.redo.clear();
                self.fit = true;
                self.changed();
                self.status =
                    "Draft · Save the job, supply a matching source CSV, then validate.".into();
            }
            return;
        }
        if let Some(node) = result
            && let Some(index) = self.job.nodes.iter().position(|n| n.id == node.id)
        {
            let old = &self.job.nodes[index];
            if old.key != node.key || old.mapping != node.mapping || old.value != node.value {
                self.change();
                self.job.nodes[index] = node;
            }
        }
    }

    fn start(&mut self, mode: Mode) {
        if self.task.is_some() {
            return;
        }
        if let Err(err) = validate(&self.job) {
            return self.fail(&err);
        }
        let Some(root) = self.root().map(Path::to_owned) else {
            return self.fail("Save the job first to set its working folder.");
        };
        let binding = if mode == Mode::Export
            && let Some(path) = &self.path
            && let Some(project) = self
                .projects
                .member(path)
                .or_else(|| self.canvas_project.clone())
        {
            if self.dirty
                || !read_job(path).is_ok_and(|job| {
                    serde_json::to_vec(&job).ok() == serde_json::to_vec(&self.job).ok()
                })
            {
                return self.fail("Save edits or reopen the changed workflow before export.");
            }
            Some((project, path.clone()))
        } else {
            None
        };
        let job = self.job.clone();
        let progress = Arc::new(Mutex::new(Stats::default()));
        let shared = progress.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        self.stats = Stats::default();
        self.error = false;
        self.elapsed = Duration::ZERO;
        self.report = None;
        self.panel = None;
        self.status = match mode {
            Mode::Audit => "Auditing data quality · No output file",
            Mode::Validate => "Validating rows · No output file",
            Mode::Export => "Running · Streaming rows",
        }
        .into();
        let since = Instant::now();
        let thread = std::thread::spawn(move || {
            let update = |stats: &Stats| {
                if let Ok(mut snapshot) = shared.lock() {
                    snapshot.clone_from(stats);
                }
            };
            let result = if mode == Mode::Audit {
                audit(&job, &root, update, &stop)?
            } else {
                let stats = if let Some((project, path)) = binding {
                    erp_flow_core::project::export_workflow(&project, &path, update, &stop)?
                } else {
                    run(&job, &root, mode == Mode::Validate, update, &stop)?
                };
                Audit {
                    stats,
                    rejected: 0,
                    samples: Vec::new(),
                }
            };
            Ok((result, since.elapsed()))
        });
        self.mode = mode;
        self.task = Some(Task {
            thread,
            cancel,
            progress,
            since,
            activity: activity::Activity::default(),
            mode,
        });
    }
    fn refresh(&mut self, ctx: &Context) {
        let Some(task) = &mut self.task else { return };
        self.elapsed = task.since.elapsed();
        if let Ok(progress) = task.progress.try_lock()
            && (progress.read != self.stats.read
                || progress.per_node.len() != self.stats.per_node.len())
        {
            task.activity.observe(&self.stats, &progress, self.elapsed);
            self.stats.clone_from(&progress);
        }
        if !task.thread.is_finished() {
            ctx.request_repaint_after(Duration::from_millis(32));
            return;
        }
        let Some(task) = self.task.take() else { return };
        let result = task.thread.join();
        if task.mode == Mode::Export
            && let Some(path) = self.path.as_deref()
        {
            self.projects.saved(path);
        }
        match result {
            Ok(Ok((result, elapsed))) => {
                self.elapsed = elapsed;
                self.stats.clone_from(&result.stats);
                self.error = result.rejected > 0;
                self.status = match task.mode {
                    Mode::Audit => {
                        let summary = format!(
                            "Audit complete · {} rejected · View report",
                            num(result.rejected)
                        );
                        self.report = Some(result);
                        self.audit_list = Default::default();
                        self.panel = Some(review::PanelKind::Quality);
                        summary
                    }
                    Mode::Validate => "Validated · No output written".into(),
                    Mode::Export if self.temporary() => {
                        "Sample finished · Temporary output available until close".into()
                    }
                    Mode::Export => "Completed · Output published".into(),
                }
            }
            Ok(Err(msg)) => self.fail(&msg),
            Err(_) => self.fail("Worker stopped unexpectedly. Check the output folder."),
        }
    }
    fn insert(&mut self, kind: &str, drop_at: Option<Vec2>) {
        if matches!(kind, "csv" | "module" | "output")
            && let Some(index) = self.job.nodes.iter().position(|n| n.kind == kind)
        {
            self.selected = Some(self.job.nodes[index].id);
            if kind == "module" {
                self.edit_mapping(index);
            } else {
                self.linking = None;
            }
            return;
        }

        if self.job.nodes.len() >= 100 {
            return self.fail("A job supports up to 100 components.");
        }
        let id = (1..=101)
            .find(|v| self.job.nodes.iter().all(|n| n.id != *v))
            .unwrap();
        // Keep mapping last, even when inserting a transform with the module selected.
        let selected = self.job.nodes.iter().find(|n| Some(n.id) == self.selected);
        let before = if kind == "module" {
            self.job.nodes.iter().find(|n| n.kind == "output")
        } else if kind != "csv" && kind != "output" {
            selected.filter(|n| n.kind == "module")
        } else {
            None
        };
        let (x, y, from, to) = if let Some(next) = before {
            let from = self
                .job
                .links
                .iter()
                .find(|l| l.to == next.id)
                .map(|l| l.from);
            (next.x, next.y, from, Some(next.id))
        } else if let Some(prev) = selected.filter(|n| n.kind != "output" && kind != "csv") {
            let to = self
                .job
                .links
                .iter()
                .find(|l| l.from == prev.id)
                .map(|l| l.to);
            if to.is_some() && matches!(kind, "output" | "module") {
                return self.fail("Select the last component in the pipeline.");
            }
            (prev.x + 214., prev.y, Some(prev.id), to)
        } else {
            (
                0.,
                self.job.nodes.iter().map(|n| n.y + 126.).fold(0., f32::max),
                None,
                None,
            )
        };
        self.change();
        if let Some(next) = to {
            self.job.links.retain(|l| l.to != next);
            self.job.links.push(Link { from: id, to: next });
            for n in &mut self.job.nodes {
                if drop_at.is_none() && n.x >= x && Some(n.id) != from {
                    n.x += 214.;
                }
            }
        }
        if let Some(prev) = from {
            self.job.links.push(Link { from: prev, to: id });
        }
        let pos = drop_at.unwrap_or(vec2(x, y));
        self.job.nodes.push(Node {
            id,
            kind: kind.into(),
            x: pos.x,
            y: pos.y,
            key: String::new(),
            value: String::new(),
            mapping: (kind == "module").then(Mapping::default),
        });
        self.selected = Some(id);
        self.linking = None;
        self.fit = drop_at.is_none();
    }
    fn choose_csv(&mut self, index: usize) {
        let Some(root) = self.path.as_deref().and_then(Path::parent) else {
            return self.fail("Save the job beside the source file first.");
        };
        let Some(file) = rfd::FileDialog::new()
            .set_directory(root)
            .add_filter("Input", &["csv", "tsv", "txt"])
            .pick_file()
        else {
            return;
        };
        let Some(path) = file.strip_prefix(root).ok().and_then(Path::to_str) else {
            return self.fail("Choose a source inside the job folder.");
        };
        let relative = path.replace(std::path::MAIN_SEPARATOR, "/");
        let lookup = self.job.nodes[index].kind == "lookup";
        let current = &self.job.nodes[index];
        if relative != (if lookup { &current.value } else { &current.key }).as_str() {
            self.change();
            if lookup {
                self.job.nodes[index].value = relative;
            } else {
                self.job.nodes[index].key = relative;
            }
        }
    }
}
impl eframe::App for Studio {
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        self.refresh(ui.ctx());
        if ui.input(|i| i.key_pressed(Key::Escape)) {
            self.linking = None
        }
        if ui.input(|i| i.viewport().close_requested())
            && (self.task.is_some() || self.projects.busy() || !self.confirm())
        {
            ui.ctx().send_viewport_cmd(ViewportCommand::CancelClose);
            if self.task.is_some() {
                self.status = "Cancel or finish the running job before closing.".into()
            }
        }
        ui.style_mut().visuals.override_text_color = Some(TEXT);
        if let Some(source) = &mut self.discovery {
            let action = CentralPanel::default()
                .frame(egui::Frame::NONE.fill(BG))
                .show(ui, |ui| source.show(ui))
                .inner;
            match action {
                Some(None) => self.discovery = None,
                Some(Some(node)) if self.confirm() => self.review_source(node),
                _ => {}
            }
            return;
        }
        if let Some(editor) = &mut self.editor {
            let action = CentralPanel::default()
                .frame(egui::Frame::NONE.fill(BG))
                .show(ui, |ui| editor.show(ui))
                .inner;
            if let Some(result) = action {
                self.finish_mapping(result);
            }
            return;
        }
        if self.projects.visible {
            self.project_screen(ui);
            self.review_dialog(ui.ctx());
            return;
        }
        self.workspace(ui);
        self.open_path_dialog(ui.ctx());
        self.review_dialog(ui.ctx());
    }
}
impl Studio {
    fn workspace(&mut self, ui: &mut Ui) {
        self.shortcuts(ui);
        Panel::top("header")
            .exact_size(53.)
            .resizable(false)
            .frame(frame().inner_margin(Margin::symmetric(13, 10)))
            .show(ui, |ui| self.toolbar(ui));
        Panel::bottom("run")
            .exact_size(86.)
            .resizable(false)
            .frame(frame().inner_margin(0))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.;
                self.footer(ui)
            });
        if !self.hide_library {
            Panel::left("library")
                .default_size(214.)
                .size_range(204.0..=280.0)
                .resizable(true)
                .frame(frame())
                .show(ui, |ui| {
                    ui.add_enabled_ui(self.task.is_none(), |ui| {
                        ScrollArea::vertical().show(ui, |ui| self.palette(ui));
                    });
                });
        }
        if !self.hide_inspector {
            Panel::right("properties")
                .default_size(266.)
                .size_range(253.0..=360.0)
                .resizable(true)
                .frame(frame())
                .show(ui, |ui| {
                    ui.add_enabled_ui(self.task.is_none(), |ui| {
                        ScrollArea::vertical().show(ui, |ui| self.inspector(ui));
                    });
                });
        }
        CentralPanel::default()
            .frame(egui::Frame::NONE.fill(BG))
            .show(ui, |ui| self.canvas(ui));
    }
}
// Follow the incoming edges only. A draft module does not need an output yet.
fn module_headers(job: &Job, id: u32, root: &Path) -> Result<Vec<String>, String> {
    let mut current = id;
    let mut upstream = Vec::new();
    loop {
        let mut incoming = job.links.iter().filter(|l| l.to == current);
        let link = incoming
            .next()
            .ok_or("Connect a CSV input to this module.")?;
        if incoming.next().is_some() || upstream.len() >= job.nodes.len() {
            return Err("Check the incoming connections.".into());
        }
        let node = job
            .nodes
            .iter()
            .find(|n| n.id == link.from)
            .ok_or("Missing component.")?;
        if node.kind == "csv" {
            break;
        }
        upstream.push(node);
        current = node.id;
    }
    let mut headers = input_headers(job, root)?;
    let mut original_company = headers.iter().any(|h| h == "company_id");
    for node in upstream.into_iter().rev() {
        match node.kind.as_str() {
            "rename" => {
                if node.value.trim().is_empty()
                    || (node.key != node.value && headers.contains(&node.value))
                {
                    return Err("Check the upstream rename.".into());
                }
                let index = headers
                    .iter()
                    .position(|s| s == &node.key)
                    .ok_or("Rename source is unavailable.")?;
                if node.key == "company_id" && node.value != node.key {
                    original_company = false;
                }
                headers[index].clone_from(&node.value);
            }
            "select" => {
                let mut selected = Vec::new();
                for name in node.key.split(',').map(str::trim) {
                    if !headers.iter().any(|s| s == name) || selected.iter().any(|s| s == name) {
                        return Err("Check the upstream selection.".into());
                    }
                    selected.push(name.to_string());
                }
                headers = selected;
            }
            "lookup" => {
                if !original_company
                    || !headers.iter().any(|h| h == "company_id")
                    || !headers.contains(&node.key)
                    || node.key == "company_id"
                {
                    return Err("Lookups need company_id and a reference column.".into());
                }
            }
            "filter" | "required" => {}
            _ => return Err("Review the upstream components.".into()),
        }
    }
    Ok(headers)
}

fn read_job(path: &Path) -> Result<Job, ()> {
    let job = erp_flow_core::project::load_job(path).map_err(|_| ())?;
    let mut ids = std::collections::HashSet::new();
    if job.version != 1
        || job.nodes.len() > 100
        || job.links.len() > 100
        || job.nodes.iter().any(|n| {
            !ids.insert(n.id)
                || !TYPES.contains(&n.kind.as_str())
                || n.x.abs() > 100_000.
                || n.y.abs() > 100_000.
        })
    {
        return Err(());
    }
    Ok(job)
}
fn write_job(path: &Path, job: &Job) -> std::io::Result<()> {
    let mut temp = NamedTempFile::new_in(path.parent().unwrap_or_else(|| Path::new(".")))?;
    serde_json::to_writer_pretty(&mut temp, job)?;
    if temp.as_file().metadata()?.len() > 1024 * 1024 {
        return Err(std::io::Error::other("Job exceeds 1 MiB"));
    }
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    Ok(())
}
// This file is an operator preference. A project cannot choose a startup path.
fn startup_project(config: &Path) -> Option<PathBuf> {
    let meta = config.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() > 16384 {
        return None;
    }
    let path: PathBuf = serde_json::from_slice(&std::fs::read(config).ok()?).ok()?;
    (path.is_absolute() && path.to_string_lossy().ends_with(".studio.json")).then_some(path)
}

fn main() -> eframe::Result {
    // A stdio client must never open a desktop window or receive GUI output.
    let mut args = std::env::args_os().skip(1);
    let flag = args.next();
    if flag.as_deref() == Some(std::ffi::OsStr::new("--discover-stdio")) {
        native_discovery::serve();
        return Ok(());
    }
    if flag.as_deref() == Some(std::ffi::OsStr::new("--mcp")) {
        let args = args.collect::<Vec<_>>();
        let (path, checkpoint) = match args.as_slice() {
            [path] => (path, None),
            [path, option, file] if option == "--checkpoint" => (path, Some(Path::new(file))),
            _ => {
                eprintln!(
                    "Usage: erp-migration-studio --mcp /path/to/job.json|project.studio.json [--checkpoint /absolute/path/to/checkpoint]"
                );
                std::process::exit(2);
            }
        };
        if let Err(reason) = mcp::serve(Path::new(path), checkpoint) {
            eprintln!("{reason}");
            std::process::exit(1);
        }
        return Ok(());
    }
    let project = if flag.as_deref() == Some(std::ffi::OsStr::new("--project")) {
        let Some(file) = args.next().filter(|_| args.next().is_none()) else {
            eprintln!("Usage: erp-migration-studio --project /path/to/project.studio.json");
            std::process::exit(2);
        };
        let path = PathBuf::from(file);
        Some(std::path::absolute(&path).unwrap_or(path))
    } else {
        std::env::home_dir().and_then(|home| {
            startup_project(&home.join(".config/erp-migration-studio/startup.json"))
        })
    };
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_inner_size([1360., 825.])
            .with_min_inner_size([1040., 660.]),
        ..Default::default()
    };
    eframe::run_native(
        "ERPForAll Migration Studio",
        options,
        Box::new(move |cc| {
            theme(&cc.egui_ctx);
            let mut studio = Studio::new();
            if let Some(file) = project {
                studio.projects.open_file(file);
            }
            Ok(Box::new(studio))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_only_accepts_an_absolute_project_path() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("startup.json");
        for path in [
            PathBuf::from("relative.studio.json"),
            dir.path().join("job.json"),
        ] {
            std::fs::write(&config, serde_json::to_vec(&path).unwrap()).unwrap();
            assert!(startup_project(&config).is_none());
        }
        let path = dir.path().join("local.studio.json");
        std::fs::write(&config, serde_json::to_vec(&path).unwrap()).unwrap();
        assert_eq!(startup_project(&config).unwrap(), path);
    }

    #[test]
    fn opening_a_job_by_path_does_not_run_it_or_drop_edits_on_invalid_input() {
        let dir = sample_dir().unwrap();
        let path = dir.path().join("review orders.json");
        write_job(&path, &sample()).unwrap();
        let mut studio = Studio::new();
        studio.open(path.clone());
        assert_eq!(studio.path.as_ref(), Some(&path));
        assert!(!studio.dirty && studio.task.is_none());
        assert!(!dir.path().join("ready.csv").exists());

        studio.job.name = "Unsaved changes".into();
        studio.changed();
        studio.open(dir.path().join("missing.json"));
        assert!(studio.error && studio.dirty);
        assert_eq!(studio.job.name, "Unsaved changes");
        assert_eq!(studio.path.as_ref(), Some(&path));
    }

    #[test]
    fn sample_roundtrips_and_streams_the_same_rows_in_preview_and_export() {
        let dir = sample_dir().unwrap();
        let path = dir.path().join("orders.json");
        write_job(&path, &sample()).unwrap();
        let job = read_job(&path).unwrap();
        let run_job = |dry| run(&job, dir.path(), dry, |_| {}, &AtomicBool::new(false)).unwrap();
        let dry = run_job(true);
        assert_eq!(
            (dry.read, dry.filtered, dry.written),
            (100_000, 25_000, 75_000)
        );
        let output = dir.path().join("ready.csv");
        assert!(!output.exists());
        assert_eq!(run_job(false).per_node, dry.per_node);
        assert_eq!(run_job(true).per_node, dry.per_node);
        let rows = std::fs::read_to_string(output).unwrap();
        assert_eq!(rows.lines().count(), 75_001);
        assert!(rows.starts_with("external_id,status,quantity\nD000001,open,2\n"));
    }

    #[test]
    fn cancelling_or_reapplying_an_existing_mapping_does_not_dirty_the_job() {
        let mut studio = Studio::new();
        let existing = studio.job.nodes[2].clone();
        studio.insert("module", None);
        assert!(studio.editor.is_some());
        studio.finish_mapping(None);
        assert!(studio.editor.is_none());
        studio.edit_mapping(2);
        studio.finish_mapping(Some(existing.clone()));
        assert!(!studio.dirty);
        assert!(studio.undo.is_empty());
        assert_eq!(studio.job.nodes[2].mapping, existing.mapping);
        let mut updated = existing.clone();
        updated.key = "demo.new_model".into();
        studio.edit_mapping(2);
        studio.finish_mapping(Some(updated.clone()));
        assert!(studio.dirty);
        studio.history(true);
        assert_eq!(studio.job.nodes[2].key, existing.key);
        studio.history(false);
        assert_eq!(studio.job.nodes[2].key, updated.key);
    }

    #[test]
    fn projected_headers_follow_links_then_selection_and_rename() {
        let mut studio = Studio::new();
        studio.insert("select", None);
        studio.job.nodes.last_mut().unwrap().key = "quantity,ref".into();
        studio.insert("rename", None);
        let rename = studio.job.nodes.last_mut().unwrap();
        rename.key = "ref".into();
        rename.value = "id".into();
        let headers = module_headers(&studio.job, 3, studio.root().unwrap()).unwrap();
        assert_eq!(headers, ["quantity", "id"]);
        studio.job.nodes.last_mut().unwrap().value = "quantity".into();
        assert!(module_headers(&studio.job, 3, studio.root().unwrap()).is_err());
        studio.job.links.push(Link { from: 1, to: 3 });
        assert!(module_headers(&studio.job, 3, studio.root().unwrap()).is_err());
    }

    #[test]
    fn draft_can_be_saved_and_reopened_before_mapping_is_configured() {
        let mut studio = Studio::new();
        studio.job.nodes.remove(2);
        studio.job.links.truncate(1);
        studio.job.links.push(Link { from: 2, to: 4 });
        studio.selected = Some(1);
        studio.insert("module", None);
        assert_eq!(studio.selected, Some(3));
        assert!(studio.job.links.contains(&Link { from: 2, to: 3 }));
        assert!(studio.job.links.contains(&Link { from: 3, to: 4 }));
        assert!(validate(&studio.job).is_err());
        let path = studio.root().unwrap().join("draft.json");
        write_job(&path, &studio.job).unwrap();
        let mut loaded = read_job(&path).unwrap();
        assert!(
            loaded
                .nodes
                .last()
                .unwrap()
                .mapping
                .as_ref()
                .unwrap()
                .fields
                .is_empty()
        );
        loaded.nodes[0].id = 2;
        write_job(&path, &loaded).unwrap();
        assert!(read_job(&path).is_err());
        studio.history(true);
        assert_eq!(validate(&studio.job).unwrap(), [1, 2, 4]);
        studio.insert("output", None);
        assert!(studio.undo.is_empty());
        assert_eq!(studio.redo.len(), 1);
    }

    #[test]
    fn discovered_draft_is_isolated_until_applied_and_never_carries_connection_settings() {
        let mut studio = Studio::new();
        let mut node = studio.job.nodes[2].clone();
        node.id = 2;
        node.x = 214.;
        let mut page = discovery::Discovery::new();
        page.set_test_secret();
        studio.discovery = Some(page);
        studio.review_source(node.clone());
        assert!(studio.discovery.is_none());
        studio.finish_mapping(None);
        assert!(studio.example.is_some() && !studio.dirty);
        assert_eq!(studio.job.nodes.len(), 4);
        studio.review_source(node.clone());
        studio.finish_mapping(Some(node));
        assert!(studio.example.is_none() && studio.dirty);
        assert_eq!(validate(&studio.job).unwrap(), [1, 2, 3]);
        let text = serde_json::to_string(&studio.job).unwrap();
        assert!(text.contains("source.csv"));
        assert!(!text.contains("synthetic-session-only"));
    }
}
