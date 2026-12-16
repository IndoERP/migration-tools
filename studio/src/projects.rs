//! The manifest owns workflow order. Each workflow remains a standalone job.
mod delivery;
mod monitor;
mod reference;
mod sources;
use super::*;
use erp_flow_core::project::{Project, WorkflowResult, observe_project};
use sha2::{Digest, Sha256};
use std::fs;

#[derive(Default)]
pub(super) struct Projects {
    pub visible: bool,
    current: Option<Board>,
    notice: Option<String>,
    run: Option<Batch>,
    demo: Option<TempDir>,
    sources: Option<sources::Sources>,
    delivery: Option<delivery::Delivery>,
    references: bool,
}

struct Batch {
    cancel: Arc<AtomicBool>,
    progress: Arc<Mutex<monitor::Snapshot>>,
    monitor: monitor::Monitor,
    thread: std::thread::JoinHandle<Result<(Vec<WorkflowResult>, Duration), String>>,
    write: bool,
    started: Instant,
}

struct Board {
    file: PathBuf,
    project: Project,
    catalog: Option<reference::Catalog>,
    rows: Vec<Workflow>,
    selected: usize,
    query: String,
    pager: table::Pager,
    filter: usize,
    group_by: usize,
    summary: String,
}

fn fingerprint(job: &Job) -> [u8; 32] {
    Sha256::digest(serde_json::to_vec(job).expect("serializable workflow")).into()
}

struct Workflow {
    digest: Option<[u8; 32]>,
    title: String,
    steps: Vec<(u32, String, String)>,
    problem: Option<String>,
    result: Option<(&'static str, Stats)>,
    receipt: Result<bool, String>,
}

const STATUSES: [&str; 5] = [
    "All statuses",
    "Not run",
    "Checked",
    "Receipt",
    "Needs review",
];

impl Workflow {
    fn status_id(&self) -> usize {
        if self.problem.is_some() || self.receipt.is_err() {
            4
        } else if self.result.is_some() {
            2
        } else if self.receipt == Ok(true) {
            3
        } else {
            1
        }
    }
    fn model(&self) -> &str {
        self.steps
            .iter()
            .find(|(_, kind, _)| kind == "module")
            .map(|(_, _, label)| label.split("   ·   ").next().unwrap_or(""))
            .filter(|name| !name.is_empty())
            .unwrap_or("No model")
    }
    fn read(path: Option<PathBuf>) -> Self {
        let Some((job, root)) = path
            .as_deref()
            .and_then(|path| Some((read_job(path).ok()?, path.parent()?)))
        else {
            return Self {
                digest: None,
                title: "Unavailable workflow".into(),
                steps: vec![],
                receipt: Ok(false),
                problem: Some("Check the workflow file, location and format.".into()),
                result: None,
            };
        };
        let order = validate(&job);
        // Draft jobs can have disconnected components. Keep every one visible.
        let mut nodes: Vec<_> = job.nodes.iter().collect();
        if let Ok(ids) = &order {
            nodes.sort_by_key(|n| ids.iter().position(|id| *id == n.id));
        }
        let steps = nodes
            .into_iter()
            .map(|n| {
                let description = match &n.mapping {
                    Some(m) => format!("{}   ·   {} fields", n.key, m.fields.len()),
                    None => n.key.clone(),
                };
                (
                    n.id,
                    n.kind.clone(),
                    description.chars().take(160).collect(),
                )
            })
            .collect();
        Self {
            digest: Some(fingerprint(&job)),
            title: job.name.chars().take(140).collect(),
            steps,
            problem: order.err(),
            receipt: erp_flow_core::project::has_receipt(&job, root),
            result: None,
        }
    }
}

impl Board {
    fn reveal_selected(&mut self) {
        self.query.clear();
        self.filter = 0;
        self.group_by = 0;
        self.pager.reveal(self.selected);
    }
    fn open(file: PathBuf) -> Result<Self, String> {
        let project = Project::load(&file)?;
        let mut board = Self {
            catalog: reference::Catalog::load(&file)?,
            file,
            project,
            rows: vec![],
            selected: 0,
            query: String::new(),
            pager: table::Pager::default(),
            filter: 0,
            group_by: 0,
            summary: String::new(),
        };
        board.refresh();
        Ok(board)
    }
    fn refresh(&mut self) {
        self.rows = (0..self.project.workflows.len())
            .map(|i| Workflow::read(self.project.resolve(&self.file, i).ok()))
            .collect();
        self.selected = self.selected.min(self.rows.len().saturating_sub(1));
        self.summary.clear();
    }
    fn update(&mut self, next: Project, selected: usize) -> Result<(), String> {
        if Project::load(&self.file)? != self.project {
            return Err("Project changed on disk. Reload before editing.".into());
        }
        next.save(&self.file)?;
        self.project = next;
        self.selected = selected;
        self.refresh();
        self.reveal_selected();
        Ok(())
    }
    fn attach(&mut self, paths: &[PathBuf]) -> Result<(), String> {
        let mut next = self.project.clone();
        let index = next.workflows.len();
        for path in paths {
            let name = path
                .strip_prefix(self.file.parent().ok_or("Invalid project folder.")?)
                .ok()
                .and_then(Path::to_str)
                .ok_or("Choose a workflow inside the project folder.")?
                .replace(std::path::MAIN_SEPARATOR, "/");
            if path == &self.file || next.workflows.contains(&name) {
                return Err("This file is already part of the project.".into());
            }
            next.workflows.push(name);
            let resolved = next.resolve(&self.file, next.workflows.len() - 1)?;
            read_job(&resolved).map_err(|_| "Choose a valid workflow JSON file.")?;
        }
        self.update(next, index)
    }
    fn reorder(&mut self, dest: Option<usize>) -> Result<(), String> {
        let mut next = self.project.clone();
        if let Some(i) = dest {
            next.workflows.swap(i, self.selected);
        } else {
            next.workflows.remove(self.selected);
        }
        self.update(next, dest.unwrap_or(self.selected))
    }
}

fn demo_project() -> Result<TempDir, String> {
    let dir = tempfile::Builder::new()
        .prefix("studio-project-")
        .tempdir_in(
            std::env::temp_dir()
                .canonicalize()
                .map_err(|_| "Cannot access temporary folder.")?,
        )
        .map_err(|_| "Cannot create demo.")?;
    macro_rules! example {
        ($($file:literal),*) => {
            $(
                fs::write(dir.path().join($file),include_bytes!(concat!("../../examples/studio/",$file)))
                    .map_err(|_|"Cannot prepare demo.")?;
            )*
        };
    }
    example!(
        "demo.studio.json",
        "contacts.json",
        "contacts.csv",
        "custom.json",
        "custom.csv",
        "lookup.json",
        "assets.csv",
        "sites.csv"
    );
    Ok(dir)
}

impl Projects {
    pub(super) fn new() -> Self {
        let mut hub = Self {
            visible: true,
            ..Default::default()
        };
        if let Ok(dir) = demo_project() {
            hub.current = Board::open(dir.path().join("demo.studio.json")).ok();
            hub.demo = Some(dir);
        }
        hub
    }
    pub(super) fn open_file(&mut self, file: PathBuf) {
        self.visible = true;
        self.current = None;
        match Board::open(file) {
            Ok(b) => self.current = Some(b),
            Err(e) => self.notice = Some(e),
        }
    }

    pub(super) fn is_demo(&self, path: &Path) -> bool {
        self.demo
            .as_ref()
            .is_some_and(|d| path.starts_with(d.path()))
    }
    pub(super) fn member(&self, path: &Path) -> Option<PathBuf> {
        let b = self.current.as_ref()?;
        let base = b.file.parent()?.canonicalize().ok()?;
        let file = path.parent()?.canonicalize().ok()?.join(path.file_name()?);
        let relative = file
            .strip_prefix(&base)
            .ok()?
            .to_str()?
            .replace(std::path::MAIN_SEPARATOR, "/");
        b.project
            .workflows
            .contains(&relative)
            .then(|| b.file.clone())
    }
    pub(super) fn copied(&mut self) {
        if let Some(b) = self.current.as_mut() {
            b.summary = "Project MCP configuration copied".into();
        }
    }
    pub(super) fn file(&self) -> Option<&Path> {
        self.current.as_ref().map(|b| b.file.as_path())
    }
    pub(super) fn busy(&self) -> bool {
        self.run.is_some()
            || self.sources.as_ref().is_some_and(sources::Sources::busy)
            || self
                .delivery
                .as_ref()
                .is_some_and(delivery::Delivery::running)
    }
    pub(super) fn saved(&mut self, path: &Path) {
        if let Some(b) = &mut self.current
            && let Some(i) =
                (0..b.rows.len()).find(|i| b.project.resolve(&b.file, *i).as_deref() == Ok(path))
        {
            b.selected = i;
            b.refresh();
            b.reveal_selected();
        }
    }
    fn start(&mut self, write: bool, resume: bool) -> Result<(), String> {
        let b = self.current.as_mut().ok_or("Open a project first.")?;
        if Project::load(&b.file)? != b.project {
            return Err("Project changed. Reload before running.".into());
        }
        let expected: Vec<_> = b.rows.iter().map(|r| r.digest).collect();
        b.refresh();
        if !b.rows.iter().map(|r| r.digest).eq(expected) {
            return Err(
                "Workflows changed on disk. Review the refreshed steps before running.".into(),
            );
        }
        if write
            && b.rows
                .iter()
                .any(|r| r.receipt.is_err() && r.problem.is_none())
        {
            return Err("Review incomplete output and receipt pairs before exporting.".into());
        }
        if write && !resume && b.rows.iter().any(|r| r.receipt == Ok(true)) {
            return Err(
                "A previous export exists. Use Resume to verify it before continuing.".into(),
            );
        }
        if b.rows.is_empty() || b.rows.iter().any(|row| row.problem.is_some()) {
            return Err("Review all workflows before running this project.".into());
        }
        let file = b.file.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let progress = Arc::new(Mutex::new(monitor::Snapshot::default()));
        let live = progress.clone();
        let started = Instant::now();
        let thread = std::thread::spawn(move || {
            let results = observe_project(
                &file,
                write,
                resume,
                |i, phase, stats| {
                    if let Ok(mut p) = live.lock() {
                        p.record(i, phase, stats);
                    }
                },
                &stop,
            )?;
            Ok((results, started.elapsed()))
        });
        self.run = Some(Batch {
            thread,
            cancel,
            progress,
            write,
            started,
            monitor: monitor::Monitor::default(),
        });
        Ok(())
    }
    fn poll(&mut self, ctx: &Context) {
        let Some(task) = &mut self.run else { return };
        if !task.thread.is_finished() {
            if let Ok(snapshot) = task.progress.try_lock() {
                task.monitor.observe(&snapshot, task.started.elapsed());
            }
            ctx.request_repaint_after(Duration::from_millis(32));
            return;
        }
        let task = self.run.take().unwrap();
        let Some(b) = &mut self.current else { return };
        match task
            .thread
            .join()
            .unwrap_or_else(|_| Err("Project worker stopped unexpectedly.".into()))
        {
            Ok((results, elapsed)) => {
                let mut totals = monitor::Totals::default();
                for (row, result) in b.rows.iter_mut().zip(results) {
                    let status = if result.skipped {
                        "Verified"
                    } else if task.write {
                        "Exported"
                    } else {
                        "Validated"
                    };
                    totals.add(&result.stats, result.skipped);
                    row.result = Some((status, result.stats));
                    if task.write {
                        row.receipt = Ok(true);
                    }
                }
                b.summary = format!(
                    "{} workflows   ·   {}",
                    b.rows.len(),
                    totals.summary(elapsed)
                );
            }
            Err(err) => {
                b.refresh();
                b.selected = task
                    .progress
                    .lock()
                    .map_or(0, |p| p.index)
                    .min(b.rows.len().saturating_sub(1));
                b.reveal_selected();
                self.notice = Some(
                    if task.write && b.rows.iter().any(|r| r.receipt == Ok(true)) {
                        format!("{err} · Completed files remain. Use Resume after review.")
                    } else {
                        err
                    },
                );
            }
        }
    }
}

enum Action {
    Open,
    Create,
    Reload,
    Attach,
    New,
    Move(Option<usize>),
    Edit(Option<u32>),
    Map(u32),
    Run(bool, bool),
    Delivery,
    Back,
}

fn confirm_export(resume: bool) -> bool {
    rfd::MessageDialog::new()
        .set_title(if resume { "Resume project export" } else { "Export project" })
        .set_description("Write CSV files and receipts for the saved workflows in order? Completed files remain if a later workflow fails. Existing files will never be overwritten.")
        .set_buttons(rfd::MessageButtons::YesNo)
        .show()
        == rfd::MessageDialogResult::Yes
}

impl Studio {
    pub(super) fn open_by_path(&mut self, file: PathBuf) {
        if self.task.is_some() || self.projects.busy() {
            self.fail("Wait for the current operation to finish.");
            return;
        }
        if !file.to_string_lossy().ends_with(".studio.json") {
            self.open(file);
            return;
        }
        self.projects.visible = true;
        self.projects.notice = None;
        match Board::open(file) {
            Ok(board) => self.projects.current = Some(board),
            Err(error) => self.projects.notice = Some(error),
        }
    }

    fn project_action(&mut self, action: Action) -> Result<(), String> {
        let hub = &mut self.projects;
        hub.notice = None;
        match action {
            Action::Delivery => {
                if self.dirty || hub.busy() {
                    return Err("Finish the current task and save canvas edits first.".into());
                }
                hub.delivery = Some(delivery::Delivery::default());
            }
            Action::Back => hub.visible = false,
            Action::Run(write, resume) => {
                if self.dirty {
                    return Err("Return to the canvas and save edits before running.".into());
                }
                if !write || confirm_export(resume) {
                    hub.start(write, resume)?;
                }
            }
            Action::Create | Action::Open => {
                let dialog = rfd::FileDialog::new().add_filter("Studio project", &["json"]);
                let file = if matches!(action, Action::Create) {
                    let Some(mut file) = dialog.set_file_name("Migration.studio.json").save_file()
                    else {
                        return Ok(());
                    };
                    if !file.to_string_lossy().ends_with(".studio.json") {
                        file.set_extension("studio.json");
                    }
                    if file.exists() {
                        return Err("Choose a new project name.".into());
                    }
                    let name = file
                        .file_name()
                        .and_then(|x| x.to_str())
                        .and_then(|s| s.strip_suffix(".studio.json"))
                        .ok_or("Use a project name.")?;
                    Project {
                        version: 1,
                        name: name.to_owned(),
                        workflows: vec![],
                    }
                    .save(&file)?;
                    file
                } else {
                    let Some(file) = dialog.pick_file() else {
                        return Ok(());
                    };
                    file
                };
                hub.current = Some(Board::open(file)?);
            }
            _ => {
                let board = hub.current.as_mut().ok_or("Open a project first.")?;
                let base = board.file.parent().ok_or("Invalid project folder.")?;
                match action {
                    Action::Reload => *board = Board::open(board.file.clone())?,
                    Action::Attach => {
                        if let Some(files) = rfd::FileDialog::new().set_directory(base).add_filter("Workflow", &["json"]).pick_files() {
                            board.attach(&files)?;
                        }
                    }
                    Action::New => {
                        if self.dirty {
                            return Err("Save or discard canvas edits before adding a new workflow.".into());
                        }
                        if hub.demo.as_ref().is_some_and(|d| board.file.starts_with(d.path())) {
                            return Err("Create or open a permanent project before adding a workflow.".into());
                        }
                        if Project::load(&board.file)? != board.project || board.rows.len() >= 256 {
                            return Err("Reload the project and check its workflow limit.".into());
                        }
                        let Some(file) = rfd::FileDialog::new().set_directory(base).set_file_name("workflow.json").add_filter("Workflow", &["json"]).save_file() else {
                            return Ok(());
                        };
                        if file.parent() != Some(base)
                            || file.extension().is_none_or(|e| e != "json")
                            || file.to_string_lossy().ends_with(".studio.json")
                            || file.to_string_lossy().ends_with(".receipt.json")
                        {
                            return Err("Create a new workflow JSON beside the project file.".into());
                        }
                        let name = file.file_stem().and_then(|s| s.to_str()).ok_or("Use a workflow name.")?;
                        let job = Job {
                            version: 1,
                            name: name.into(),
                            nodes: vec![],
                            links: vec![],
                        };
                        let mut tmp = NamedTempFile::new_in(base).map_err(|_| "Cannot create workflow.")?;
                        serde_json::to_writer_pretty(&mut tmp, &job).map_err(|_| "Cannot save workflow.")?;
                        tmp.as_file().sync_all().map_err(|_| "Cannot save workflow.")?;
                        tmp.persist_noclobber(&file).map_err(|_| "Choose an unused workflow name.")?;
                        board.attach(&[file])?;
                        return self.project_action(Action::Edit(None));
                    }
                    Action::Move(dest) => {
                        if dest.is_some()
                            || rfd::MessageDialog::new()
                                .set_title("Remove workflow")
                                .set_description("Remove this workflow from the project? The file will stay on disk.")
                                .set_buttons(rfd::MessageButtons::YesNo)
                                .show()
                                == rfd::MessageDialogResult::Yes
                        {
                            board.reorder(dest)?;
                        }
                    }
                    Action::Map(id)=>{
                        self.project_action(Action::Edit(Some(id)))?;
                        if !self.projects.visible && let Some(index)=self.job.nodes.iter().position(|n|n.id==id && n.kind=="module"){
                            self.edit_mapping(index);
                        }
                    }
                    Action::Edit(step) => {
                        let path = board.project.resolve(&board.file, board.selected)?;
                        if !(self.dirty && self.path.as_ref() == Some(&path)) && !self.open(path) {
                            if self.error {
                                return Err(self.status.clone());
                            }
                            return Ok(());
                        }
                        self.projects.visible = false;
                        self.selected = step.filter(|id| self.job.nodes.iter().any(|n| n.id == *id));
                        self.hide_inspector = false;
                        self.fit = true;
                    }
                    _ => unreachable!(),
                }
            }
        }
        Ok(())
    }

    pub(super) fn project_screen(&mut self, ui: &mut Ui) {
        let hub = &mut self.projects;
        hub.poll(ui.ctx());
        if let Some(page) = &mut hub.delivery
            && let Some(board) = &hub.current
        {
            let close = CentralPanel::default()
                .frame(egui::Frame::NONE.fill(BG))
                .show(ui, |ui| page.show(ui, &board.file, board.selected))
                .inner;
            if page.running() {
                ui.ctx().request_repaint_after(Duration::from_millis(32));
            } else if close {
                hub.delivery = None;
            }
            return;
        }
        let mut action = None;
        let busy = hub.busy();
        if !busy && self.panel.is_none() && hub.sources.is_none() && !hub.references {
            if ui.input_mut(|i| i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::O)) {
                self.open_path = Some(String::new());
                hub.visible = false;
                return;
            }
            if ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::O)) {
                action = Some(Action::Open);
            }
            if ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::N)) {
                action = Some(Action::Create);
            }
        }
        let demo = hub.current.as_ref().is_some_and(|b| {
            hub.demo
                .as_ref()
                .is_some_and(|d| b.file.starts_with(d.path()))
        });
        Panel::top("project-bar")
            .exact_size(58.)
            .resizable(false)
            .frame(frame().inner_margin(Margin::symmetric(20, 12)))
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    workspace::mark(ui);
                    ui.label(RichText::new("Migration Studio").font(heading(16.)));
                    ui.separator();
                    if ui.available_width() > 1050. {
                        caption(ui, "PROJECTS");
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.add_enabled_ui(!busy, |ui| {
                            if tool(ui, "folder", "Open Project", true).clicked() {
                                action = Some(Action::Open);
                            }
                            if tool(ui, "new", "New Project", false).clicked() {
                                action = Some(Action::Create);
                            }
                            if let Some(b) = hub.current.as_mut()
                                && tool(ui, "map", "Mappings", false)
                                    .on_hover_text("Search the local mapping catalog")
                                    .clicked()
                            {
                                b.catalog
                                    .get_or_insert_with(Default::default)
                                    .index(&b.file, &b.project);
                                hub.references = true;
                            }
                            if !demo
                                && hub.current.is_some()
                                && ui
                                    .add_enabled_ui(!self.dirty, |ui| {
                                        tool(ui, "database", "Sources", false)
                                    })
                                    .inner
                                    .on_hover_text("Read a source into a new CSV")
                                    .clicked()
                            {
                                hub.sources = Some(sources::Sources::default());
                            }
                            if tool(ui, "agents", "MCP", false)
                                .on_hover_text("Connect a read-only agent to this project")
                                .clicked()
                            {
                                self.panel = Some(review::PanelKind::Agent);
                            }
                            ui.separator();
                            let label = if self.dirty {
                                "Canvas  •"
                            } else if self.path.is_none() && self.example.is_some() {
                                "Sample canvas"
                            } else {
                                "Back to canvas"
                            };
                            if tool(ui, "grid", label, false).clicked() {
                                action = Some(Action::Back);
                            }
                        });
                    });
                });
            });
        Panel::bottom("project-state")
            .exact_size(53.)
            .resizable(false)
            .frame(frame().inner_margin(Margin::symmetric(20, 10)))
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    if let Some(task) = &hub.run {
                        task.monitor.footer(ui, task);
                    } else if let Some(message) = &hub.notice {
                        ui.add(Label::new(RichText::new(message).color(DANGER)).truncate()).on_hover_text(message);
                    } else if self.dirty {
                        ui.colored_label(GOLD, "Canvas has unsaved edits. Return to the canvas and save before running.");
                    } else if let Some(b) = &hub.current
                        && !b.summary.is_empty()
                    {
                        ui.colored_label(SUCCESS, &b.summary);
                    } else if demo {
                        ui.colored_label(GOLD, "Temporary sample   ·   Create a project in a private folder to keep your work.");
                    } else {
                        ui.colored_label(DIM, "Project order saves automatically. Runs use saved files and stop on the first error.");
                    }
                });
            });
        CentralPanel::default().frame(egui::Frame::NONE.fill(BG).inner_margin(24)).show(ui, |ui| {
            if let Some(task) = &hub.run && let Some(b) = &hub.current {
                task.monitor.show(ui, b, task.write);
                return;
            }
            if busy {
                ui.disable();
            }
            let Some(b) = hub.current.as_mut() else {
                ui.heading("Open or create a project to get started.");
                return;
            };
            let count = b.rows.len();
            let steps: usize = b.rows.iter().map(|row| row.steps.len()).sum();
            let problems = b.rows.iter().filter(|r| r.problem.is_some()).count();
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width() - 465.);
                    caption(ui, if demo { "EXAMPLE PROJECT" } else { "MIGRATION PROJECT" });
                    ui.add(Label::new(RichText::new(&b.project.name).font(heading(23.))).truncate())
                        .on_hover_text(b.file.display().to_string());
                    let unit = if count==1{"workflow"}else{"workflows"};
                    ui.colored_label(DIM, format!("{count} {unit}     /     {steps} steps     /     {problems} invalid workflows"));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_enabled_ui(!self.dirty && count > 0 && problems == 0, |ui| {
                        if tool(ui, "play", "Export all", false)
                            .on_hover_text("Write new CSV files and verification receipts in project order")
                            .clicked()
                        {
                            action = Some(Action::Run(true, false));
                        }
                        if tool(ui, "time", "Resume", false).on_hover_text("Verify existing receipts and continue the export").clicked() {
                            action = Some(Action::Run(true, true));
                        }
                        if tool(ui, "check-circle", "Validate all", true)
                            .on_hover_text("Check every saved workflow without publishing output")
                            .clicked()
                        {
                            action = Some(Action::Run(false, false));
                        }
                    });
                    if tool(ui, "redo", "", false).on_hover_text("Reload project files").clicked() {
                        action = Some(Action::Reload);
                    }
                });
            });
            ui.add_space(18.);
            let height = ui.available_height() - 30.;
            let width = (ui.available_width() * 0.48).min(600.) - 30.;
            ui.spacing_mut().item_spacing.x = 14.;
            let mut show_details=false;
            ui.horizontal_top(|ui| {
                frame().corner_radius(10).show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.set_width(width);
                        ui.set_min_height(height);
                        ui.horizontal(|ui| {
                            caption(ui, "WORKFLOWS");
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui
                                    .add_enabled_ui(!demo && !self.dirty, |ui| tool(ui, "new", "New", false))
                                    .inner
                                    .on_hover_text("Create a workflow in a saved project")
                                    .clicked()
                                {
                                    action = Some(Action::New);
                                }
                                if ui
                                    .add_enabled_ui(!demo, |ui| tool(ui, "folder", "Add existing", false))
                                    .inner
                                    .on_hover_text("Choose workflows inside a saved project")
                                    .clicked()
                                {
                                    action = Some(Action::Attach);
                                }
                            });
                        });
                        ui.add_space(5.);
                        if ui.add(
                            TextEdit::singleline(&mut b.query)
                                .hint_text("Search workflows, steps or models")
                                .desired_width(f32::INFINITY)
                                .margin(8.),
                        ).changed() { b.pager.reset(); }
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.;
                            let changed=table::select(ui,"state",&mut b.filter,&STATUSES,129.);
                            if table::select(ui,"group",&mut b.group_by,&["No grouping","By status","By model"],128.) || changed {
                                b.pager.reset();
                            }
                            if button(ui,"Reset",false).clicked() {
                                b.query.clear(); b.filter=0; b.group_by=0; b.pager.reset();
                            }
                        });
                        ui.add_space(2.);
                        let (has_rows, open)=workflow_list(ui, b, height - 162.);
                        show_details=has_rows;
                        if open {
                            action = Some(Action::Edit(None));
                        }
                    })
                });
                frame().corner_radius(10).show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.set_width(ui.available_width() - 2.);
                        ui.set_min_height(height);
                        if show_details {
                            details(ui, b, height, &mut action, self.dirty);
                        } else {
                            caption(ui,"WORKFLOW");
                            ui.colored_label(DIM,"Select a workflow to inspect its steps.");
                        }
                    })
                });
            });
        });
        if let Some(b) = hub.current.as_mut() {
            let mut edit = None;
            if hub.references
                && b.catalog
                    .as_mut()
                    .is_none_or(|c| c.show(ui.ctx(), &mut edit))
            {
                hub.references = false;
                if let Some((i, id)) = edit {
                    b.selected = i;
                    b.reveal_selected();
                    action = Some(Action::Map(id));
                }
            }
            if let Some(source) = &mut hub.sources
                && source.show(ui.ctx(), b)
            {
                hub.sources = None;
            }
        }
        if let Some(a) = action
            && let Err(msg) = self.project_action(a)
        {
            self.projects.notice = Some(msg);
        }
    }
}

fn workflow_indices(b: &Board) -> Vec<usize> {
    let query = b.query.trim().to_lowercase();
    let mut rows: Vec<_> = b
        .rows
        .iter()
        .enumerate()
        .filter(|(i, w)| {
            (b.filter == 0 || b.filter == w.status_id())
                && (query.is_empty()
                    || w.title.to_lowercase().contains(&query)
                    || b.project.workflows[*i].to_lowercase().contains(&query)
                    || w.steps.iter().any(|(_, kind, name)| {
                        spec(kind).1.to_lowercase().contains(&query)
                            || name.to_lowercase().contains(&query)
                    }))
        })
        .map(|(i, _)| i)
        .collect();
    if b.group_by != 0 {
        rows.sort_by_key(|&i| workflow_group(&b.rows[i], b.group_by));
    }
    rows
}

fn workflow_group(w: &Workflow, group_by: usize) -> &str {
    match group_by {
        1 => STATUSES[w.status_id()],
        2 => w.model(),
        _ => "",
    }
}

fn step_workflow(b: &mut Board, rows: &[usize], forward: bool) {
    let Some(at) = rows.iter().position(|&i| i == b.selected) else {
        return;
    };
    let next = if forward {
        at + 1
    } else {
        at.saturating_sub(1)
    };
    if let Some(&i) = rows.get(next) {
        b.selected = i;
        b.pager.reveal(next);
    }
}

fn workflow_list(ui: &mut Ui, b: &mut Board, height: f32) -> (bool, bool) {
    let rows = workflow_indices(b);
    if ui.is_enabled() && ui.ctx().memory(|m| m.focused().is_none()) {
        for (key, forward) in [(Key::J, true), (Key::K, false)] {
            if ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, key)) {
                step_workflow(b, &rows, forward);
            }
        }
    }
    let range = b.pager.range(ui, rows.len());
    let visible = &rows[range.clone()];
    if let Some(&first) = visible.first()
        && !visible.contains(&b.selected)
    {
        b.selected = first;
    }
    let mut counts = std::collections::BTreeMap::new();
    if b.group_by != 0 {
        for &i in &rows {
            *counts
                .entry(workflow_group(&b.rows[i], b.group_by))
                .or_insert(0) += 1;
        }
    }
    let mut open = false;
    ScrollArea::vertical()
        .id_salt((
            "workflow-list",
            range.start,
            range.end,
            &b.query,
            b.filter,
            b.group_by,
        ))
        .max_height(height)
        .show(ui, |ui| {
            let width = ui.available_width() - 10.;
            let mut last = "";
            for &i in visible {
                let w = &b.rows[i];
                let key = workflow_group(w, b.group_by);
                if key != last {
                    table::group(ui, key, counts[key]);
                    last = key;
                }
                let path = &b.project.workflows[i];
                let selected = b.selected == i;
                let (r, res) = ui.allocate_exact_size(vec2(width, 68.), Sense::click());
                if !ui.is_rect_visible(r) {
                    continue;
                }
                let p = ui.painter();
                let bg = if selected {
                    color(29, 58, 70)
                } else if res.hovered() {
                    RAISED
                } else {
                    SUBTLE
                };
                p.rect_filled(r, 7, bg);
                if selected {
                    p.rect_stroke(r, 7, Stroke::new(1., MINT), StrokeKind::Inside);
                }
                let (status, tint) = if w.problem.is_none() && w.receipt.is_err() {
                    ("Check output".into(), GOLD)
                } else if let Some((label, stats)) = &w.result {
                    (format!("{} · {}", label, num(stats.written)), SUCCESS)
                } else if w.problem.is_some() {
                    ("Review".into(), GOLD)
                } else {
                    match w.receipt {
                        Ok(true) => ("Receipt · unverified".into(), BLUE),
                        Err(_) => ("Check output".into(), GOLD),
                        Ok(false) => ("Not run".into(), DIM),
                    }
                };
                p.text(
                    r.left_center() + vec2(22., 0.),
                    Align2::CENTER_CENTER,
                    format!("{:02}", i + 1),
                    FontId::monospace(12.),
                    if selected { MINT } else { DIM },
                );
                let text = p.with_clip_rect(Rect::from_min_max(r.min, r.max - vec2(15., 0.)));
                text.text(
                    r.min + vec2(48., 12.),
                    Align2::LEFT_TOP,
                    &w.title,
                    heading(14.),
                    TEXT,
                );
                text.text(
                    r.min + vec2(48., 38.),
                    Align2::LEFT_TOP,
                    format!("{} steps", w.steps.len()),
                    FontId::proportional(12.),
                    DIM,
                );
                text.text(
                    r.right_bottom() - vec2(15., 15.),
                    Align2::RIGHT_BOTTOM,
                    status,
                    FontId::proportional(12.),
                    tint,
                );
                if res.clicked() {
                    b.selected = i;
                }
                if res.double_clicked() {
                    open = true;
                }
                res.on_hover_cursor(CursorIcon::PointingHand)
                    .on_hover_text(path);
            }
            if rows.is_empty() {
                ui.add_space(16.);
                ui.colored_label(
                    DIM,
                    if b.rows.is_empty() {
                        "Create a workflow or add an existing job from this folder."
                    } else {
                        "No matching workflows."
                    },
                );
            }
        });
    (!visible.is_empty(), open)
}

fn details(ui: &mut Ui, b: &Board, height: f32, action: &mut Option<Action>, dirty: bool) {
    let Some(row) = b.rows.get(b.selected) else {
        return;
    };
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.;
        caption(ui, "WORKFLOW");
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if tool(ui, "grid", "Open canvas", true).clicked() {
                *action = Some(Action::Edit(None));
            }
            if ui
                .add_enabled_ui(!dirty && row.problem.is_none(), |ui| {
                    tool(ui, "output", "ERP delivery", false)
                })
                .inner
                .on_hover_text("Review delivery checkpoints (Ctrl/Cmd+D). Select next or previous with Ctrl/Cmd+J or K.")
                .clicked()
                || (!dirty && row.problem.is_none() && ui.is_enabled() && ui.ctx().memory(|m|m.focused().is_none()) && ui.input_mut(|i|i.consume_key(Modifiers::COMMAND,Key::D)))
            {
                *action = Some(Action::Delivery);
            }
            if tool(ui, "trash", "", false)
                .on_hover_text("Remove from project")
                .clicked()
            {
                *action = Some(Action::Move(None));
            }
            for (target, icon, tip) in [
                (
                    (b.selected + 1 < b.rows.len()).then_some(b.selected + 1),
                    "arrow-right",
                    "Move later",
                ),
                (b.selected.checked_sub(1), "arrow-left", "Move earlier"),
            ] {
                if ui
                    .add_enabled_ui(target.is_some(), |ui| tool(ui, icon, "", false))
                    .inner
                    .on_hover_text(tip)
                    .clicked()
                {
                    *action = Some(Action::Move(target));
                }
            }
        });
    });
    ui.add_space(8.);
    ui.add(Label::new(RichText::new(&row.title).font(heading(18.))).truncate());
    let path = &b.project.workflows[b.selected];
    ui.add(Label::new(RichText::new(path).color(DIM).monospace()).truncate())
        .on_hover_text(path);
    ui.add_space(6.);
    ui.separator();
    if let Some(reason) = row.problem.as_ref().or(row.receipt.as_ref().err()) {
        ui.add(Label::new(RichText::new(reason).color(GOLD)).truncate())
            .on_hover_text(reason);
        caption(ui, "DRAFT COMPONENTS");
    } else {
        caption(ui, "EXECUTION ORDER");
    }
    ScrollArea::vertical()
        .id_salt(("steps", b.selected))
        .max_height(height - 145.)
        .show(ui, |ui| {
            if let Some(note) = b.catalog.as_ref().and_then(|c| c.note(path)) {
                ui.colored_label(GOLD, note);
                ui.add_space(8.);
            }
            let width = ui.available_width() - 10.;
            for (n, (id, kind, name)) in row.steps.iter().enumerate() {
                let (_, title, tint, _, _) = spec(kind);
                let (rect, res) = ui.allocate_exact_size(vec2(width, 54.), Sense::click());
                let p = ui.painter();
                if res.hovered() {
                    p.rect_filled(rect, 6, RAISED);
                }
                let center = rect.left_center() + vec2(22., 0.);
                if n > 0 {
                    p.line_segment(
                        [center - vec2(0., 43.), center - vec2(0., 17.)],
                        Stroke::new(1., LINE),
                    );
                }
                p.rect_filled(
                    Rect::from_center_size(center, Vec2::splat(32.)),
                    8,
                    tint.gamma_multiply(0.14),
                );
                glyph(ui, center, 18., kind, tint);
                p.text(
                    rect.min + vec2(52., 8.),
                    Align2::LEFT_TOP,
                    format!("{:02}    {title}", n + 1),
                    heading(13.),
                    TEXT,
                );
                let mut clip = rect.shrink2(vec2(35., 0.));
                if let Some(count) = row
                    .result
                    .as_ref()
                    .and_then(|(_, stats)| stats.per_node.get(id))
                {
                    let label = p.text(
                        pos2(clip.right(), rect.top() + 28.),
                        Align2::RIGHT_TOP,
                        format!("{} rows", num(*count)),
                        FontId::monospace(12.),
                        SUCCESS,
                    );
                    clip.set_right(label.left() - 8.);
                }
                p.with_clip_rect(clip).text(
                    rect.min + vec2(52., 28.),
                    Align2::LEFT_TOP,
                    name,
                    FontId::monospace(12.),
                    DIM,
                );
                glyph(
                    ui,
                    rect.right_center() - vec2(15., 0.),
                    15.,
                    "arrow-right",
                    DIM,
                );
                if res.clicked() {
                    *action = Some(Action::Edit(Some(*id)));
                }
                res.on_hover_cursor(CursorIcon::PointingHand)
                    .on_hover_text("Edit this step on the canvas");
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn project_reopens_in_saved_order_and_removing_a_reference_keeps_the_job() {
        let demo = demo_project().unwrap();
        let file = demo.path().join("demo.studio.json");
        let mut board = Board::open(file.clone()).unwrap();
        assert_eq!(board.rows.len(), 3);
        assert!(board.rows.iter().all(|w| w.problem.is_none()));
        board.reorder(Some(2)).unwrap();
        let mut reopened = Board::open(file.clone()).unwrap();
        assert_eq!(reopened.project.workflows[0], "lookup.json");
        assert_eq!(reopened.rows[0].steps[1].1, "lookup");
        reopened.reorder(None).unwrap();
        let path = demo.path().join("lookup.json");
        assert!(path.is_file());
        reopened.attach(std::slice::from_ref(&path)).unwrap();
        assert!(reopened.attach(&[path]).is_err());
        fs::remove_file(demo.path().join("contacts.json")).unwrap();
        let mut hub = Projects {
            current: Some(Board::open(file).unwrap()),
            ..Default::default()
        };
        assert!(hub.start(false, false).is_err());
        assert!(hub.run.is_none());
    }

    #[test]
    fn keyboard_navigation_follows_display_order_and_stops_at_edges() {
        let mut studio = Studio::new();
        let b = studio.projects.current.as_mut().unwrap();
        b.selected = 1;
        step_workflow(b, &[1, 0], true);
        assert_eq!(b.selected, 0);
        step_workflow(b, &[1, 0], true);
        assert_eq!(b.selected, 0);
        step_workflow(b, &[1, 0], false);
        assert_eq!(b.selected, 1);
        step_workflow(b, &[], true);
        assert_eq!(b.selected, 1);
    }

    #[test]
    fn workflow_filters_keep_manifest_indices_and_reveal_across_groups() {
        let mut studio = Studio::new();
        let b = studio.projects.current.as_mut().unwrap();
        let original = b.project.clone();
        b.rows[1].problem = Some("Test".to_owned());
        b.group_by = 1;
        b.filter = 4;
        assert_eq!(workflow_indices(b), vec![1]);
        b.query = "NO_MATCH".into();
        assert!(workflow_indices(b).is_empty());
        b.selected = 1;
        b.reveal_selected();
        b.group_by = 2;
        let mut rows = workflow_indices(b);
        rows.sort_unstable();
        assert_eq!(rows, (0..b.rows.len()).collect::<Vec<_>>());
        assert_eq!(b.project, original);
    }

    #[test]
    fn failed_reload_preserves_project_and_a_draft_blocks_batch_validation() {
        let mut s = Studio::new();
        let file = s.projects.current.as_ref().unwrap().file.clone();
        s.project_action(Action::Edit(Some(3))).unwrap();
        assert_eq!(s.selected, Some(3));
        assert!(!s.projects.visible);
        s.changed();
        assert!(s.project_action(Action::Run(false, false)).is_err());
        assert!(s.projects.run.is_none());
        fs::write(&file, b"{}").unwrap();
        assert!(s.project_action(Action::Reload).is_err());
        assert_eq!(s.projects.current.unwrap().rows.len(), 3);
        assert!(s.dirty);
    }

    #[test]
    fn project_validation_does_not_publish_and_resume_checks_every_output() {
        let mut hub = Projects::new();
        let ctx = Context::default();
        for (write, resume, status) in [
            (false, false, "Validated"),
            (true, false, "Exported"),
            (true, true, "Verified"),
        ] {
            hub.start(write, resume).unwrap();
            let start = Instant::now();
            while hub.busy() {
                assert!(start.elapsed() < Duration::from_secs(10));
                std::thread::sleep(Duration::from_millis(2));
                hub.poll(&ctx);
            }
            assert!(hub.notice.is_none(), "{:?}", hub.notice);
            let b = hub.current.as_ref().unwrap();
            let reopened = Board::open(b.file.clone()).unwrap();
            assert!(reopened.rows.iter().all(|r| r.receipt == Ok(write)));
            assert!(
                b.rows
                    .iter()
                    .all(|w| w.result.as_ref().unwrap().0 == status)
            );
            assert_eq!(b.file.with_file_name("contacts-ready.csv").exists(), write);
        }
    }

    #[test]
    fn canvas_export_writes_a_receipt_and_a_failed_batch_refreshes_the_board() {
        let mut s = Studio::new();
        s.project_action(Action::Edit(None)).unwrap();
        assert!(s.temporary() && s.canvas_project.is_some());
        let ctx = Context::default();
        s.start(Mode::Export);
        let start = Instant::now();
        while s.task.is_some() {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(2));
            s.refresh(&ctx);
        }
        assert!(!s.error, "{}", s.status);
        let b = s.projects.current.as_ref().unwrap();
        assert_eq!(b.rows[0].receipt, Ok(true));
        fs::remove_file(b.file.with_file_name("assets.csv")).unwrap();
        s.projects.start(true, true).unwrap();
        while s.projects.busy() {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(2));
            s.projects.poll(&ctx);
        }
        let b = s.projects.current.as_ref().unwrap();
        assert!(s.projects.notice.as_deref().unwrap().contains("Resume"));
        assert_eq!(b.rows[1].receipt, Ok(true));
        assert_eq!(b.selected, 2);
        assert_eq!(b.rows[2].receipt, Ok(false));
    }

    #[test]
    fn external_change_and_incomplete_pairs_stop_project_exports() {
        let mut hub = Projects::new();
        let project = hub.file().unwrap().to_owned();
        let file = project.with_file_name("lookup.json");
        let mut job = read_job(&file).unwrap();
        job.name = "Revision".into();
        write_job(&file, &job).unwrap();
        assert!(
            hub.start(true, false)
                .unwrap_err()
                .contains("changed on disk")
        );
        fs::write(project.with_file_name("assets-ready.csv"), b"old").unwrap();
        assert!(hub.start(true, true).unwrap_err().contains("incomplete"));
        assert!(!project.with_file_name("contacts-ready.csv").exists());
    }

    #[test]
    fn opening_a_project_path_preserves_the_canvas_and_rejects_invalid_replacements() {
        let mut studio = Studio::new();
        let dir = demo_project().unwrap();
        let manifest = dir.path().join("demo.studio.json");
        studio.projects.visible = false;
        studio.dirty = true;
        studio.open_by_path(manifest.clone());
        assert!(studio.projects.visible && studio.dirty);
        assert_eq!(studio.projects.file(), Some(manifest.as_path()));
        studio.open_by_path(dir.path().join("absent.studio.json"));
        assert!(studio.projects.notice.is_some());
        assert_eq!(studio.projects.file(), Some(manifest.as_path()));
        assert!(studio.dirty);
    }

    #[test]
    fn project_actions_fit_and_clicking_a_step_opens_its_editor() {
        for size in [vec2(1040., 660.), vec2(1360., 825.), vec2(1920., 1080.)] {
            let ctx = Context::default();
            theme(&ctx);
            let mut s = Studio::new();
            let dir = demo_project().unwrap();
            let manifest = dir.path().join("demo.studio.json");
            fs::write(
                manifest.with_extension("catalog.json"),
                r#"{"version":1,"entries":[],"notes":{}}"#,
            )
            .unwrap();
            s.projects.open_file(manifest);
            let screen = Rect::from_min_size(Pos2::ZERO, size);
            let mut render = |events| {
                let output = ctx.run_ui(
                    RawInput {
                        screen_rect: Some(screen),
                        events,
                        ..Default::default()
                    },
                    |ui| s.project_screen(ui),
                );
                let labels = output
                    .shapes
                    .iter()
                    .filter_map(|shape| {
                        if let Shape::Text(t) = &shape.shape {
                            let rect = Rect::from_min_size(t.pos, t.galley.size());
                            Some((t.galley.text().to_owned(), (rect, shape.clip_rect)))
                        } else {
                            None
                        }
                    })
                    .collect::<HashMap<_, _>>();
                output.drop_without_applying_deltas();
                labels
            };
            render(vec![]);
            let labels = render(vec![]);
            for label in [
                "Open Project",
                "New Project",
                "Sources",
                "Mappings",
                "Validate all",
                "Export all",
                "Resume",
                "Add existing",
                "Open canvas",
                "ERP delivery",
                "North contacts",
                "03    Module mapping",
                "04    CSV output",
            ] {
                let (rect, clip) = labels[label];
                assert!(
                    screen.contains_rect(rect) && clip.expand(1.).contains_rect(rect),
                    "{label} at {size:?} {rect:?} {clip:?}"
                );
            }
            for (from, to) in [("ERP delivery", "Project"), ("Project", "Open canvas")] {
                let pos = render(vec![])[from].0.center();
                render(vec![Event::PointerMoved(pos)]);
                for pressed in [true, false] {
                    render(vec![Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    }]);
                }
                let frame = render(vec![]);
                assert!(
                    frame.contains_key(to),
                    "Click on {from} must reach {to} at {size:?}"
                );
            }
            let pos = labels["03    Module mapping"].0.center();
            render(vec![Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                render(vec![Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                }]);
            }
            assert!(!s.projects.visible);
            assert_eq!(s.selected, Some(3));
            assert_eq!(s.job.name, "North contacts");
        }
    }
}
