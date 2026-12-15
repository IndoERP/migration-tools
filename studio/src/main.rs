//! Visual editor for local, versioned migration jobs.
use eframe::egui::{self, *};
use erp_flow_core::{Field, Job, Link, Mapping, Node, Stats, input_headers, run, validate};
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

mod canvas;
mod catalog;
mod discovery;
mod mapper;

const fn color(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}
const BG: Color32 = color(12, 19, 33);
const PANEL: Color32 = color(19, 29, 47);
const LINE: Color32 = color(44, 60, 82);
const TEXT: Color32 = color(233, 241, 255);
const DIM: Color32 = color(156, 176, 204);
const MINT: Color32 = color(91, 226, 197);
const BLUE: Color32 = color(111, 184, 255);
const LILAC: Color32 = color(183, 161, 255);
const GOLD: Color32 = color(255, 192, 114);
const TYPES: [&str; 7] = [
    "csv", "filter", "required", "rename", "select", "module", "output",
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
            y: 0.,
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
fn caption(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).color(DIM).size(11.0).strong());
}
fn button(ui: &mut Ui, text: &str, primary: bool) -> Response {
    let label = RichText::new(text)
        .color(if primary { BG } else { TEXT })
        .strong();
    ui.add(
        Button::new(label)
            .min_size(vec2(46., 31.))
            .corner_radius(7)
            .fill(if primary { MINT } else { LINE }),
    )
}
fn frame() -> egui::Frame {
    egui::Frame::NONE
        .fill(PANEL)
        .inner_margin(15)
        .stroke(Stroke::new(1., LINE))
}
struct Task {
    cancel: Arc<AtomicBool>,
    progress: Arc<Mutex<Stats>>,
    thread: std::thread::JoinHandle<Result<Stats, String>>,
    since: Instant,
    dry: bool,
}
struct Studio {
    job: Job,
    editor: Option<mapper::Editor>,
    discovery: Option<discovery::Discovery>,
    new_from_source: bool,
    example: Option<TempDir>,
    path: Option<PathBuf>,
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
    last_dry: bool,
}
impl Studio {
    fn new() -> Self {
        Self {
            job: sample(),
            editor: None,
            discovery: None,
            new_from_source: false,
            example: sample_dir().ok(),
            path: None,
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
            last_dry: true,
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
    fn open(&mut self, path: PathBuf) {
        let Ok(job) = read_job(&path) else {
            return self.fail("Cannot open this job. Check version, node types and layout.");
        };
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
    }
    fn save(&mut self, as_copy: bool) {
        let path = if as_copy || self.path.is_none() {
            rfd::FileDialog::new()
                .set_file_name("pipeline.json")
                .add_filter("Job", &["json"])
                .save_file()
        } else {
            self.path.clone()
        };
        let Some(path) = path else { return };
        if path.extension().is_none_or(|e| e != "json") {
            return self.fail("Choose a JSON file.");
        }
        if write_job(&path, &self.job).is_err() {
            return self.fail("Cannot save the job. Check the folder permissions.");
        }
        if self.path.as_ref() != Some(&path) {
            self.stats = Stats::default();
            self.elapsed = Duration::ZERO
        }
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

    fn start(&mut self, dry: bool) {
        if self.task.is_some() {
            return;
        }
        if let Err(err) = validate(&self.job) {
            return self.fail(&err);
        }
        let Some(root) = self.root().map(Path::to_owned) else {
            return self.fail("Save the job first to set its working folder.");
        };
        let job = self.job.clone();
        let progress = Arc::new(Mutex::new(Stats::default()));
        let shared = progress.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        self.stats = Stats::default();
        self.error = false;
        self.status = if dry {
            "Validating rows · No output file"
        } else {
            "Running · Streaming rows"
        }
        .into();
        let thread = std::thread::spawn(move || {
            run(
                &job,
                &root,
                dry,
                |s| {
                    if let Ok(mut snapshot) = shared.lock() {
                        *snapshot = s.clone()
                    }
                },
                &stop,
            )
        });
        self.last_dry = dry;
        self.task = Some(Task {
            thread,
            cancel,
            progress,
            since: Instant::now(),
            dry,
        });
    }
    fn refresh(&mut self, ctx: &Context) {
        let Some(task) = &self.task else { return };
        self.elapsed = task.since.elapsed();
        if let Ok(progress) = task.progress.try_lock() {
            self.stats = progress.clone()
        }
        if !task.thread.is_finished() {
            ctx.request_repaint_after(Duration::from_millis(32));
            return;
        }
        let Some(task) = self.task.take() else { return };
        match task.thread.join() {
            Ok(Ok(stats)) => {
                self.stats = stats;
                self.error = false;
                self.status = if task.dry {
                    "Validated · No output written"
                } else if self.example.is_some() {
                    "Sample finished · Temporary output available until close"
                } else {
                    "Completed · Output published"
                }
                .into()
            }
            Ok(Err(msg)) => self.fail(&msg),
            Err(_) => self.fail("Worker stopped unexpectedly. Check the output folder."),
        }
    }
    fn toolbar(&mut self, ui: &mut Ui) {
        ui.horizontal_centered(|ui| {
            ui.label(RichText::new("ERPForAll").size(20.).strong().color(MINT));
            ui.label(RichText::new("Migration Studio").size(17.).strong());
            ui.separator();
            ui.add_enabled_ui(self.task.is_none(), |ui| {
                if button(ui, "New", false).clicked() && self.confirm() {
                    self.job = Job {
                        version: 1,
                        name: "Untitled".into(),
                        nodes: vec![],
                        links: vec![],
                    };
                    self.selected = None;
                    self.linking = None;
                    self.path = None;
                    self.example = None;
                    self.undo.clear();
                    self.redo.clear();
                    self.fit = true;
                    self.changed();
                }
                if button(ui, "Open", false).clicked()
                    && self.confirm()
                    && let Some(p) = rfd::FileDialog::new()
                        .add_filter("Job", &["json"])
                        .pick_file()
                {
                    self.open(p)
                }
                if button(ui, if self.dirty { "Save *" } else { "Save" }, false).clicked() {
                    self.save(false)
                }
                if button(ui, "Save as", false).clicked() {
                    self.save(true)
                }
                ui.separator();
                if ui
                    .add_enabled(!self.undo.is_empty(), Button::new("Undo"))
                    .clicked()
                {
                    self.history(true)
                }
                if ui
                    .add_enabled(!self.redo.is_empty(), Button::new("Redo"))
                    .clicked()
                {
                    self.history(false)
                }
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some(t) = &self.task {
                    if button(ui, "Cancel run", false).clicked() {
                        t.cancel.store(true, Ordering::Release)
                    }
                } else {
                    if button(ui, "Run job", true).clicked() {
                        self.start(false)
                    }
                    if button(ui, "Validate", false).clicked() {
                        self.start(true)
                    }
                }
            });
        });
    }
    fn palette(&mut self, ui: &mut Ui) {
        if button(ui, "Connect source", true)
            .on_hover_text("Inspect metadata and draft a new CSV job")
            .clicked()
        {
            self.discovery = Some(discovery::Discovery::new());
            self.linking = None;
        }
        ui.add_space(12.);
        caption(ui, "COMPONENTS");
        ui.add_space(8.);
        for kind in TYPES {
            let (code, name, tint, ..) = spec(kind);
            let label = RichText::new(format!("{code:>3}  {name}"))
                .color(tint)
                .monospace()
                .size(13.);
            let resp = ui.add_sized(
                [ui.available_width(), 40.],
                Button::new(label).fill(BG).corner_radius(7),
            );
            if resp
                .on_hover_text("Insert after selection or add to the canvas")
                .clicked()
            {
                self.insert(kind);
            }
            ui.add_space(3.);
        }
        ui.add_space(15.);
        ui.separator();
        ui.add_space(10.);
        caption(ui, "CONNECT");
        ui.add_space(6.);
        ui.label(
            RichText::new(
                "Select the output dot, then the next input. Drag the background to pan.",
            )
            .size(13.)
            .color(DIM),
        );
        ui.add_space(16.);
        if button(ui, "Arrange nodes", false).clicked() {
            if let Ok(ids) = validate(&self.job) {
                self.change();
                for (i, id) in ids.iter().enumerate() {
                    if let Some(n) = self.job.nodes.iter_mut().find(|n| n.id == *id) {
                        n.x = i as f32 * 214.;
                        n.y = 0.
                    }
                }
                self.fit = true
            } else {
                self.fail("Connect a complete job before arranging it.")
            }
        }
    }
    fn insert(&mut self, kind: &str) {
        if self.job.nodes.len() >= 100 {
            return self.fail("A job supports up to 100 components.");
        }
        let id = (1..=101)
            .find(|v| self.job.nodes.iter().all(|n| n.id != *v))
            .unwrap();
        if matches!(kind, "csv" | "module" | "output")
            && let Some(index) = self.job.nodes.iter().position(|n| n.kind == kind)
        {
            self.selected = Some(self.job.nodes[index].id);
            if kind == "module" {
                self.edit_mapping(index);
            } else {
                self.fail("This job already has that component. Edit the selected node.");
            }
            return;
        }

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
                if n.x >= x && Some(n.id) != from {
                    n.x += 214.;
                }
            }
        }
        if let Some(prev) = from {
            self.job.links.push(Link { from: prev, to: id });
        }
        self.job.nodes.push(Node {
            id,
            kind: kind.into(),
            x,
            y,
            key: String::new(),
            value: String::new(),
            mapping: (kind == "module").then(Mapping::default),
        });
        self.selected = Some(id);
        self.linking = None;
        self.fit = true;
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
        if self.job.nodes[index].key != relative {
            self.change();
            self.job.nodes[index].key = relative;
        }
    }
    fn inspector(&mut self, ui: &mut Ui) {
        caption(ui, "JOB");
        ui.add_space(4.);
        let before = self.job.clone();
        if ui.text_edit_singleline(&mut self.job.name).changed() {
            self.remember(before)
        }
        ui.add_space(6.);
        ui.label(
            RichText::new(if self.example.is_some() {
                "Temporary sample"
            } else if self.path.is_none() {
                "Save to set working folder"
            } else {
                "Relative to job folder"
            })
            .color(DIM)
            .size(12.),
        );
        ui.add_space(12.);
        ui.separator();
        ui.add_space(12.);
        let Some(idx) = self
            .job
            .nodes
            .iter()
            .position(|n| Some(n.id) == self.selected)
        else {
            caption(ui, "PROPERTIES");
            ui.label("Select a component to edit its settings.");
            return;
        };
        let old = self.job.clone();
        let node = &mut self.job.nodes[idx];
        let id = node.id;
        let (_, name, tint, key, value) = spec(&node.kind);
        ui.label(RichText::new(name).size(18.).strong().color(tint));
        ui.add_space(14.);
        if node.kind == "module" {
            caption(ui, "TARGET MODEL");
            ui.label(if node.key.is_empty() {
                "Not configured"
            } else {
                &node.key
            });
            ui.add_space(6.);
            let count = node.mapping.as_ref().map_or(0, |m| m.fields.len());
            ui.colored_label(BLUE, format!("{count} mapped fields"));
            ui.add_space(10.);
            if button(ui, "Edit mapping", true).clicked() {
                self.edit_mapping(idx);
            }
            ui.add_space(6.);
            ui.label(RichText::new("Start with a standard module or map your own model. Output is a CSV file for review.").color(DIM).size(12.));
        } else {
            let csv = node.kind == "csv";
            caption(ui, key);
            ui.add_space(3.);
            let mut edit = ui.text_edit_singleline(&mut node.key).changed();
            if !value.is_empty() {
                ui.add_space(10.);
                caption(ui, value);
                ui.add_space(3.);
                edit |= ui.text_edit_singleline(&mut node.value).changed();
            }
            ui.add_space(7.);
            let tip = match node.kind.as_str() {
                "csv" => "Use a relative path within the job folder. Empty delimiter means comma.",
                "output" => "Choose a new file. Existing files are never overwritten.",
                "required" => "A blank value stops the job before output is published.",
                "select" => "Comma-separated names. Column order is preserved.",
                "filter" => "Only exact matches pass. All other rows count as filtered.",
                _ => "Use an existing field and a distinct new name.",
            };
            ui.label(RichText::new(tip).color(DIM).size(12.));
            if edit {
                self.remember(old)
            }

            if csv {
                ui.add_space(6.);
                if button(ui, "Choose CSV", false).clicked() {
                    self.choose_csv(idx);
                }
            }
        }
        ui.add_space(16.);
        ui.horizontal_wrapped(|ui| {
            if button(ui, "Disconnect", false).clicked() {
                self.change();
                self.job.links.retain(|l| l.from != id && l.to != id);
                self.linking = None;
            }
            if button(ui, "Remove", false).clicked() {
                self.change();
                self.job.nodes.remove(idx);
                self.job.links.retain(|l| l.from != id && l.to != id);
                self.selected = None;
                self.linking = None;
            }
        });
        ui.add_space(16.);
        ui.separator();
        ui.add_space(10.);
        match validate(&self.job) {
            Ok(_) => {
                ui.colored_label(MINT, "Connected");
            }
            Err(e) => {
                ui.colored_label(GOLD, e);
            }
        }
    }
    fn footer(&self, ui: &mut Ui) {
        let seconds = self.elapsed.as_secs_f64();
        let speed = if seconds > 0. {
            self.stats.read as f64 / seconds
        } else {
            0.
        };
        ui.horizontal(|ui| {
            for (label, v) in [
                ("INPUT", num(self.stats.read)),
                ("FILTERED", num(self.stats.filtered)),
                (
                    if self.last_dry {
                        "CANDIDATES"
                    } else {
                        "OUTPUT"
                    },
                    num(self.stats.written),
                ),
                ("ROWS / SEC", num(speed as u64)),
                ("DURATION", format!("{seconds:.2} s")),
            ] {
                ui.vertical(|ui| {
                    ui.set_width(148.);
                    caption(ui, label);
                    ui.label(RichText::new(v).size(20.).strong());
                });
            }
        });
        ui.add_space(5.);
        ui.colored_label(if self.error { GOLD } else { MINT }, &self.status);
    }
}
impl eframe::App for Studio {
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        self.refresh(ui.ctx());
        if ui.input(|i| i.key_pressed(Key::Escape)) {
            self.linking = None
        }
        if ui.input(|i| i.viewport().close_requested()) && (self.task.is_some() || !self.confirm())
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
        Panel::top("header")
            .exact_size(62.)
            .resizable(false)
            .frame(frame())
            .show(ui, |ui| self.toolbar(ui));
        Panel::bottom("run")
            .exact_size(112.)
            .resizable(false)
            .frame(frame())
            .show(ui, |ui| self.footer(ui));
        Panel::left("library")
            .exact_size(192.)
            .resizable(false)
            .frame(frame())
            .show(ui, |ui| {
                ui.add_enabled_ui(self.task.is_none(), |ui| {
                    ScrollArea::vertical().show(ui, |ui| self.palette(ui));
                });
            });
        Panel::right("properties")
            .exact_size(255.)
            .resizable(false)
            .frame(frame())
            .show(ui, |ui| {
                ui.add_enabled_ui(self.task.is_none(), |ui| {
                    ScrollArea::vertical().show(ui, |ui| self.inspector(ui));
                });
            });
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
            "filter" | "required" => {}
            _ => return Err("Review the upstream components.".into()),
        }
    }
    Ok(headers)
}

fn read_job(path: &Path) -> Result<Job, ()> {
    if path.metadata().map_err(|_| ())?.len() > 1024 * 1024 {
        return Err(());
    }
    let job: Job = serde_json::from_slice(&std::fs::read(path).map_err(|_| ())?).map_err(|_| ())?;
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
fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_inner_size([1360., 825.])
            .with_min_inner_size([1040., 660.]),
        ..Default::default()
    };
    eframe::run_native(
        "ERPForAll Migration Studio",
        options,
        Box::new(|_| Ok(Box::new(Studio::new()))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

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
        studio.insert("module");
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
        studio.insert("select");
        studio.job.nodes.last_mut().unwrap().key = "quantity,ref".into();
        studio.insert("rename");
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
        studio.insert("module");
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
        studio.insert("output");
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
