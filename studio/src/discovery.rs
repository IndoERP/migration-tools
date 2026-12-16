//! Metadata-only source inspection. Credentials never become job properties.
use super::*;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::io::Read;
use std::process::{Command, Stdio};

const INVALID: &str = "Invalid discovery response. Check the helper version.";
const UNAVAILABLE: &str = "Cannot start Studio metadata inspection. Check the application bundle.";
const FAILED: &str = "Discovery failed. Check the connection and read permissions.";
const LIMIT: u64 = 16 * 1024 * 1024;

#[derive(Default)]
struct FieldInfo {
    name: String,
    kind: String,
    required: bool,
    relation: String,
}

#[derive(Default)]
struct Metadata {
    models: Vec<String>,
    modules: Vec<String>,
    fields: Vec<FieldInfo>,
    warnings: Vec<String>,
}

fn parse(bytes: &[u8]) -> Result<Metadata, String> {
    let value: Value = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
    if let Some(message) = value["error"].as_str() {
        return Err(message.chars().take(260).collect());
    }
    let strings = |key: &str| -> Result<Vec<String>, String> {
        value[key]
            .as_array()
            .ok_or(INVALID)?
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| INVALID.to_owned())
            })
            .collect()
    };
    let mut fields = Vec::new();
    let mut seen = BTreeSet::new();
    for field in value["fields"].as_array().ok_or(INVALID)? {
        let name = field["name"].as_str().ok_or(INVALID)?;
        if name.is_empty() || !seen.insert(name) {
            return Err(INVALID.into());
        }
        fields.push(FieldInfo {
            name: name.into(),
            kind: field["type"].as_str().ok_or(INVALID)?.into(),
            required: field["required"].as_bool().ok_or(INVALID)?,
            relation: field["relation"].as_str().ok_or(INVALID)?.into(),
        });
    }
    Ok(Metadata {
        models: strings("models")?,
        modules: strings("modules")?,
        fields,
        warnings: strings("warnings")?,
    })
}

fn query(
    mut request: Vec<u8>,
    cancel: Arc<AtomicBool>,
    timeout: Duration,
) -> Result<Metadata, String> {
    let mut command = Command::new(std::env::current_exe().map_err(|_| UNAVAILABLE)?);
    command.arg("--discover-stdio");
    for (key, _) in std::env::vars_os() {
        let uppercase = key.to_string_lossy().to_ascii_uppercase();
        if uppercase.starts_with("PG") || uppercase.ends_with("_PROXY") {
            command.env_remove(key);
        }
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| UNAVAILABLE)?;
    let sent = child
        .stdin
        .take()
        .is_some_and(|mut stdin| stdin.write_all(&request).is_ok());
    request.fill(0);
    if !sent {
        let _ = child.kill();
        let _ = child.wait();
        return Err(FAILED.into());
    }
    let stdout = child.stdout.take().expect("piped stdout");
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| FAILED)?;
        if bytes.len() as u64 > LIMIT {
            return Err(INVALID);
        }
        Ok(bytes)
    });
    let started = Instant::now();
    loop {
        if cancel.load(Ordering::Relaxed) || started.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Discovery cancelled or timed out.".into());
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                let bytes = reader.join().map_err(|_| FAILED)??;
                let result = parse(&bytes)?;
                return if status.success() {
                    Ok(result)
                } else {
                    Err(FAILED.into())
                };
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(60)),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(FAILED.into());
            }
        }
    }
}

enum Advice {
    Include(&'static str),
    Skip(&'static str),
}

fn recommend(field: &FieldInfo) -> Advice {
    let name = field.name.to_ascii_lowercase();
    if [
        "password",
        "passwd",
        "passphrase",
        "secret",
        "token",
        "credential",
        "salt",
        "authorization",
        "signature",
        "private",
        "oauth",
        "login",
        "bank",
        "iban",
        "card_number",
        "social_security",
        "certificate",
        "session",
        "encrypted",
        "apikey",
        "access_code",
        "security_code",
        "verification_code",
        "recovery_code",
        "totp",
        "smtp_pass",
    ]
    .iter()
    .any(|s| name.contains(s))
        || name.split('_').any(|s| {
            matches!(
                s,
                "pwd"
                    | "key"
                    | "pin"
                    | "otp"
                    | "ssn"
                    | "hash"
                    | "cvv"
                    | "auth"
                    | "otpkey"
                    | "mfa"
                    | "pass"
                    | "keys"
                    | "bearer"
                    | "jwt"
                    | "passwd"
            )
        })
    {
        return Advice::Skip("Sensitive");
    }
    if matches!(name.as_str(), "company_id" | "company_ids" | "company") {
        return Advice::Skip("Company scope");
    }
    if !field.relation.is_empty()
        || (name != "external_id" && (name.ends_with("_id") || name.ends_with("_ids")))
        || matches!(
            field.kind.as_str(),
            "many2one" | "one2many" | "many2many" | "reference" | "many2one_reference"
        )
    {
        return Advice::Skip("Relation");
    }
    if matches!(
        name.as_str(),
        "create_date"
            | "write_date"
            | "display_name"
            | "write_uid"
            | "create_uid"
            | "__last_update"
    ) {
        return Advice::Skip("Audit");
    }
    if name == "id" || name == "external_id" {
        return Advice::Include("trim");
    }
    match field.kind.as_str() {
        "char" | "text" | "selection" | "datetime" => Advice::Include("copy"),
        "boolean" => Advice::Include("boolean"),
        "integer" => Advice::Include("integer"),
        "float" | "monetary" | "numeric" | "decimal" => Advice::Include("decimal"),
        "date" => Advice::Include("date"),
        _ => Advice::Skip("Manual review"),
    }
}

fn suggest_module(model: &str, modules: &[String]) -> String {
    if let Some(template) = catalog::TEMPLATES.iter().find(|t| t.model == model) {
        return template.module.into();
    }
    let name = model.replace('.', "_");
    modules
        .iter()
        .filter(|m| {
            !m.is_empty()
                && (name == **m
                    || name
                        .strip_prefix(m.as_str())
                        .is_some_and(|tail| tail.starts_with('_')))
        })
        .max_by_key(|m| m.len())
        .cloned()
        .unwrap_or_default()
}

fn suggested_fields(model: &str, fields: &[FieldInfo]) -> Vec<Field> {
    let template = catalog::TEMPLATES.iter().find(|t| t.model == model);
    let external = fields
        .iter()
        .any(|f| f.name == "external_id" && matches!(recommend(f), Advice::Include(_)));
    let mut result = Vec::new();
    for info in fields {
        let Advice::Include(transform) = recommend(info) else {
            continue;
        };
        if external && info.name == "id" {
            continue;
        }
        let identity = matches!(info.name.as_str(), "external_id" | "id");
        let target = if identity {
            "external_id"
        } else {
            info.name.as_str()
        };
        let spec = template.and_then(|t| t.fields.iter().find(|f| f.0 == target));
        if template.is_some() && spec.is_none() {
            continue;
        }
        result.push(Field {
            source: info.name.clone(),
            target: target.to_owned(),
            required: identity || info.required || spec.is_some_and(|f| f.1),
            transform: spec.map_or(transform, |f| f.2).into(),
            ..Field::default()
        });
    }
    result
}

struct Request {
    stop: Arc<AtomicBool>,
    worker: std::thread::JoinHandle<Result<Metadata, String>>,
}
impl Drop for Discovery {
    fn drop(&mut self) {
        if let Some(task) = &self.pending {
            task.stop.store(true, Ordering::Release);
        }
        self.secret.clear();
    }
}

#[derive(Default)]
pub(super) struct Discovery {
    kind: &'static str,
    address: String,
    port: String,
    database: String,
    user: String,
    secret: String,
    inventory: Option<Metadata>,
    selected: String,
    details: Option<Metadata>,
    module: String,
    models: ModelTable,
    field_filter: String,
    error: String,
    pending: Option<Request>,
}

fn icon(ui: &mut Ui, name: &str, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(17., 17.), Sense::hover());
    glyph(ui, rect.center(), 16., name, color);
}

fn choice(ui: &mut Ui, name: &str, title: &str, detail: Option<&str>, active: bool) -> bool {
    let h = if detail.is_some() { 62. } else { 30. };
    let (r, response) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::click());
    response.widget_info(|| WidgetInfo::selected(Role::Button, ui.is_enabled(), active, title));
    let accent = if active { MINT } else { DIM };
    let hover = response.hovered() || response.has_focus();
    if active || hover {
        ui.painter().rect(
            r,
            5.,
            if active {
                MINT.gamma_multiply(0.11)
            } else {
                RAISED
            },
            Stroke::new(
                1.,
                if active {
                    MINT.gamma_multiply(0.48)
                } else {
                    LINE
                },
            ),
            StrokeKind::Inside,
        );
    }
    let left = r.left_center();
    let full = detail.is_some();
    glyph(
        ui,
        left + vec2(if full { 24. } else { 16. }, 0.),
        if full { 20. } else { 14. },
        name,
        accent,
    );
    let start = left + vec2(if full { 46. } else { 31. }, 0.);
    let mut clip = r;
    clip.max.x -= 28.;
    let painter = ui.painter().with_clip_rect(clip);
    let title_rect = painter.text(
        start - vec2(0., if full { 9. } else { 0. }),
        Align2::LEFT_CENTER,
        title,
        if full {
            chrome::heading(15.)
        } else {
            FontId::monospace(12.5)
        },
        if active { MINT } else { TEXT },
    );
    if let Some(detail) = detail {
        painter.text(
            start + vec2(0., 10.),
            Align2::LEFT_CENTER,
            detail,
            FontId::proportional(12.),
            DIM,
        );
    }
    if active || hover {
        glyph(
            ui,
            r.right_center() - vec2(16., 0.),
            14.,
            if active && full {
                "check"
            } else {
                "chevron-right"
            },
            accent,
        );
    }
    let response = response.on_hover_cursor(CursorIcon::PointingHand);
    let clicked = response.clicked();
    if title_rect.right() > clip.right() {
        response.on_hover_text(title);
    }
    clicked
}

fn search(ui: &mut Ui, value: &mut String, hint: &str) -> bool {
    let response = ui.add_sized(
        [ui.available_width(), 31.],
        TextEdit::singleline(value)
            .align(Align2::LEFT_CENTER)
            .margin(Margin {
                left: 30,
                right: 8,
                top: 5,
                bottom: 5,
            })
            .hint_text(hint),
    );
    glyph(
        ui,
        response.rect.left_center() + vec2(15., 0.),
        14.,
        "search",
        DIM,
    );
    response.changed()
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum ModelFilter {
    #[default]
    All,
    Template,
    Manual,
    Custom,
}

impl ModelFilter {
    fn label(self) -> &'static str {
        match self {
            Self::All => "All models",
            Self::Template => "With template",
            Self::Manual => "Without template",
            Self::Custom => "Custom (x_)",
        }
    }

    fn includes(self, name: &str) -> bool {
        match self {
            Self::All => true,
            Self::Template | Self::Manual => {
                catalog::TEMPLATES.iter().any(|t| t.model == name) == (self == Self::Template)
            }
            Self::Custom => name.starts_with("x_"),
        }
    }
}

// Only model names are available at discovery time. The namespace is factual,
// whereas the module that owns a custom model can only be suggested.
fn namespace(model: &str) -> &str {
    model
        .split_once('.')
        .map_or("No namespace", |(head, _)| head)
}

#[derive(Default)]
struct ModelTable {
    query: String,
    filter: ModelFilter,
    grouped: bool,
    pager: crate::table::Pager,
    page: std::ops::Range<usize>,
    rows: Vec<usize>,
    counts: std::collections::BTreeMap<String, usize>,
}

impl ModelTable {
    // Keep original indices and rebuild only when the source or controls change.
    fn rebuild(&mut self, models: &[String]) {
        self.pager.reset();
        self.rows.clear();
        self.counts.clear();
        let query = self.query.trim().to_ascii_lowercase();
        for (index, model) in models.iter().enumerate() {
            if self.filter.includes(model)
                && (query.is_empty() || model.to_ascii_lowercase().contains(&query))
            {
                self.rows.push(index);
            }
        }
        if self.grouped {
            self.rows.sort_by_key(|&i| namespace(&models[i]));
            for group in self
                .rows
                .chunk_by(|&a, &b| namespace(&models[a]) == namespace(&models[b]))
            {
                self.counts
                    .insert(namespace(&models[group[0]]).to_owned(), group.len());
            }
        }
    }

    fn show(&mut self, ui: &mut Ui, models: &[String], selected: &str) -> Option<String> {
        caption(ui, "SOURCE MODELS");
        let mut changed = search(ui, &mut self.query, "Search models");
        ui.horizontal(|ui| {
            let previous = self.filter;
            ComboBox::from_id_salt("model-filter")
                .width(166.)
                .selected_text(previous.label())
                .show_ui(ui, |ui| {
                    for kind in [
                        ModelFilter::All,
                        ModelFilter::Template,
                        ModelFilter::Manual,
                        ModelFilter::Custom,
                    ] {
                        ui.selectable_value(&mut self.filter, kind, kind.label());
                    }
                });
            changed |= self.filter != previous;
            changed |= ui
                .checkbox(&mut self.grouped, "Group by namespace")
                .changed();
        });
        if changed {
            self.rebuild(models);
        }
        let range = self.pager.range(ui, self.rows.len());
        let mut scroll = ScrollArea::vertical()
            .id_salt("models")
            .auto_shrink([false, false]);
        if changed || range != self.page {
            scroll = scroll.vertical_scroll_offset(0.);
            self.page = range;
        }
        ui.spacing_mut().item_spacing.y = 2.;
        let mut pick = None;
        scroll.show(ui, |ui| {
            if self.rows.is_empty() {
                ui.colored_label(DIM, "No matching models.");
            }
            let mut previous = None;
            for &index in &self.rows[self.page.clone()] {
                let name = &models[index];
                let key = namespace(name);
                if self.grouped && previous != Some(key) {
                    crate::table::group(ui, key, self.counts[key]);
                    previous = Some(key);
                }
                let current = name == selected;
                if ui
                    .push_id(index, |ui| choice(ui, "table", name, None, current))
                    .inner
                    && !current
                {
                    pick = Some(name.clone());
                }
            }
        });
        pick
    }
}

fn notice(ui: &mut Ui, message: &str, tint: Color32) {
    ui.horizontal_top(|ui| {
        icon(ui, "alert", tint);
        ui.add(Label::new(RichText::new(message).color(tint)).wrap());
    });
}

fn warnings<'a>(
    inventory: &'a Metadata,
    details: Option<&'a Metadata>,
) -> impl Iterator<Item = &'a str> {
    let mut seen = BTreeSet::new();
    inventory
        .warnings
        .iter()
        .chain(details.into_iter().flat_map(|d| &d.warnings))
        .map(String::as_str)
        .filter(move |text| seen.insert(*text))
}

fn field_row(ui: &mut Ui, width: f32, field: Option<(&FieldInfo, &str, Color32)>) {
    let (row, resp) = ui.allocate_exact_size(vec2(width, 29.), Sense::hover());
    let cells = if let Some((f, advice, tint)) = field {
        if resp.hovered() {
            ui.painter().rect_filled(row, 2., RAISED);
        }
        [
            (f.name.as_str(), TEXT),
            (f.kind.as_str(), BLUE),
            if f.required {
                ("Yes", GOLD)
            } else {
                ("No", DIM)
            },
            (
                if f.relation.is_empty() {
                    "—"
                } else {
                    f.relation.as_str()
                },
                DIM,
            ),
            (advice, tint),
        ]
    } else {
        ui.painter().rect_filled(row, 3., SUBTLE);
        [
            ("FIELD", DIM),
            ("TYPE", DIM),
            ("REQUIRED", DIM),
            ("RELATION", DIM),
            ("MAPPING", DIM),
        ]
    };
    let mut x = row.left() + 8.;
    let flexible = width - 220.;
    for (index, ((text, tint), size)) in cells
        .into_iter()
        .zip([flexible * 0.43, flexible * 0.25, 88., flexible * 0.32, 124.])
        .enumerate()
    {
        let rect = Rect::from_min_size(pos2(x, row.top()), vec2(size - 7., row.height()));
        let mut cell = ui.new_child(
            UiBuilder::new()
                .max_rect(rect)
                .layout(Layout::left_to_right(Align::Center)),
        );
        let text = RichText::new(text).color(tint);
        let label = if field.is_none() {
            text.font(chrome::heading(10.5)).extra_letter_spacing(0.5)
        } else if index == 0 {
            text.monospace().size(12.5)
        } else {
            text.size(12.5)
        };
        cell.add(Label::new(label).truncate());
        x += size;
    }
    ui.painter().line_segment(
        [row.left_bottom(), row.right_bottom()],
        Stroke::new(1., LINE.gamma_multiply(0.58)),
    );
}

impl Discovery {
    #[cfg(test)]
    pub(super) fn set_test_secret(&mut self) {
        self.secret = "synthetic-session-only".into();
    }

    pub(super) fn new() -> Self {
        let mut page = Self::default();
        page.set_kind("postgres");
        page
    }

    fn set_kind(&mut self, kind: &'static str) {
        *self = Self::default();
        self.kind = kind;
        if kind == "postgres" {
            self.port = "5432".into();
        }
    }

    fn select(&mut self, model: String) {
        self.selected = model;
        self.details = None;
        self.module.clear();
        self.field_filter.clear();
        self.error.clear();
    }

    fn validation_error(&self) -> Option<&'static str> {
        let address = self.address.trim();
        match self.kind {
            "backup" => {
                return address
                    .is_empty()
                    .then_some("Choose a local backup file or enter its path.");
            }
            "postgres" if address.is_empty() => {
                return Some("Enter a PostgreSQL host or Unix socket directory.");
            }
            "postgres"
                if !self.port.parse::<u16>().is_ok_and(|port| port > 0)
                    || !self.port.bytes().all(|b| b.is_ascii_digit()) =>
            {
                return Some("Enter a PostgreSQL port from 1 to 65535.");
            }
            "rpc" if address.is_empty() => return Some("Enter the Odoo service URL."),
            _ => {}
        }
        if self.database.trim().is_empty() {
            Some("Enter the source database name.")
        } else if self.user.trim().is_empty() {
            Some(if self.kind == "rpc" {
                "Enter your Odoo login."
            } else {
                "Enter the PostgreSQL user."
            })
        } else if self.secret.is_empty() {
            Some(if self.kind == "rpc" {
                "Enter an API key or password."
            } else {
                "Enter the PostgreSQL password."
            })
        } else {
            None
        }
    }

    fn submit(&mut self) {
        if self.pending.is_some() {
            return;
        }
        if let Some(error) = self.validation_error() {
            self.error = error.into();
            return;
        }
        let request = json!({
            "kind": self.kind,
            "address": self.address.trim(),
            "port": self.port,
            "database": self.database.trim(),
            "user": self.user.trim(),
            "secret": self.secret,
            "model": self.selected
        })
        .to_string()
        .into_bytes();
        self.error.clear();
        let stop = Arc::new(AtomicBool::new(false));
        let token = stop.clone();
        let timeout = Duration::from_secs(if self.kind == "backup" { 310 } else { 120 });
        self.pending = Some(Request {
            stop,
            worker: std::thread::spawn(move || query(request, token, timeout)),
        });
    }

    fn poll(&mut self, ctx: &Context) {
        let Some(task) = &self.pending else { return };
        if !task.worker.is_finished() {
            ctx.request_repaint_after(Duration::from_millis(80));
            return;
        }
        let task = self.pending.take().unwrap();
        if task.stop.load(Ordering::Acquire) {
            self.error = "Discovery cancelled.".into();
            return;
        }
        match task.worker.join().unwrap_or_else(|_| Err(FAILED.into())) {
            Err(e) => self.error = e,
            Ok(result) if self.selected.is_empty() => {
                self.models.rebuild(&result.models);
                self.inventory = Some(result);
            }
            Ok(result) => {
                self.module =
                    suggest_module(&self.selected, &self.inventory.as_ref().unwrap().modules);
                self.details = Some(result);
            }
        }
    }

    fn connection(&mut self, ui: &mut Ui) {
        ui.horizontal_top(|ui| {
            let sidebar = (ui.available_width() * 0.30).clamp(265., 320.);
            ui.spacing_mut().item_spacing.x = 22.;
            ui.vertical(|ui| {
                ui.set_width(sidebar);
                ui.spacing_mut().item_spacing.x = 8.;
                caption(ui, "SOURCE TYPE");
                ui.add_space(4.);
                for (kind, symbol, name, detail) in [
                    ("postgres", "database", "PostgreSQL", "Direct database access"),
                    ("rpc", "cloud", "Odoo RPC", "Connect via JSON-RPC"),
                    ("backup", "archive", "Local backup", "Inspect a dump offline"),
                ] {
                    if choice(ui, symbol, name, Some(detail), self.kind == kind) && self.kind != kind {
                        self.set_kind(kind);
                    }
                }
                ui.add_space(14.);
                ui.separator();
                ui.add_space(10.);
                ui.horizontal(|ui| {
                    icon(ui, "shield", MINT);
                    ui.label(RichText::new("Read-only access").strong());
                });
                ui.colored_label(DIM, "Studio reads the model registry and field definitions. No records are imported.");
                ui.add_space(12.);
                ui.horizontal(|ui| {
                    icon(ui, "map", BLUE);
                    ui.label(RichText::new("CSV mapping draft").strong());
                });
                ui.colored_label(DIM, "Inspect a model, then review suggested columns for a separate CSV extract.");
            });
            frame().inner_margin(22).show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing = vec2(12., 6.);
                    ui.push_id(self.kind, |ui| self.form(ui));
                });
            });
        });
    }

    fn form(&mut self, ui: &mut Ui) {
        let (title, note, address_label, hint) = match self.kind {
            "rpc" => (
                "Odoo RPC connection",
                "Use a read-only account and HTTPS. HTTP is available on loopback addresses only.",
                "SERVICE URL",
                "https://erp.example.invalid",
            ),
            "backup" => (
                "Local backup",
                "Studio reads the registry from the dump without executing SQL or opening the filestore.",
                "BACKUP FILE",
                "Enter a path or choose a file",
            ),
            _ => (
                "PostgreSQL connection",
                "Use a read-only account with access to the source registry and database schema.",
                "HOST OR SOCKET DIRECTORY",
                "127.0.0.1",
            ),
        };
        ui.label(RichText::new(title).font(chrome::heading(19.)));
        ui.colored_label(DIM, note);
        ui.add_space(6.);
        ui.separator();
        ui.add_space(6.);
        let mut changed = false;
        ui.horizontal_top(|ui| {
            let width = ui.available_width()
                - match self.kind {
                    "postgres" => 116.,
                    "backup" => 150.,
                    _ => 0.,
                };
            ui.vertical(|ui| {
                ui.set_width(width);
                caption(ui, address_label);
                changed = ui
                    .add_sized(
                        [width, 33.],
                        TextEdit::singleline(&mut self.address)
                            .align(Align2::LEFT_CENTER)
                            .hint_text(hint)
                            .char_limit(4096),
                    )
                    .changed();
            });
            if self.kind == "postgres" {
                ui.vertical(|ui| {
                    ui.set_width(104.);
                    caption(ui, "PORT");
                    changed |= ui
                        .add_sized(
                            [104., 33.],
                            TextEdit::singleline(&mut self.port)
                                .align(Align2::LEFT_CENTER)
                                .hint_text("5432")
                                .char_limit(5),
                        )
                        .changed();
                });
            } else if self.kind == "backup" {
                ui.vertical(|ui| {
                    caption(ui, " ");
                    if tool(ui, "folder", "Choose file", false).clicked()
                        && let Some(path) = rfd::FileDialog::new()
                            .add_filter("Backups", &["zip", "sql", "backup", "dump"])
                            .pick_file()
                        && let Some(path) = path.to_str()
                    {
                        self.address = path.into();
                        changed = true;
                    }
                });
            }
        });
        ui.add_space(8.);
        if self.kind == "backup" {
            caption(ui, "SUPPORTED FORMATS");
            for (format, note) in [
                ("Odoo ZIP", "Include a single dump.sql at the archive root."),
                (
                    "Plain SQL",
                    "Use standard COPY blocks in the public schema.",
                ),
                (
                    "Custom dump",
                    "Install a compatible pg_restore on your PATH.",
                ),
            ] {
                ui.horizontal(|ui| {
                    icon(ui, "file", BLUE);
                    ui.label(RichText::new(format).strong());
                    ui.add(Label::new(RichText::new(note).color(DIM)).wrap());
                });
            }
        } else {
            let rpc = self.kind == "rpc";
            ui.columns(2, |columns| {
                for (col, (label, value, hint)) in columns.iter_mut().zip([
                    ("DATABASE", &mut self.database, "Database name"),
                    (
                        if rpc { "LOGIN" } else { "USER" },
                        &mut self.user,
                        if rpc { "Odoo login" } else { "Read-only user" },
                    ),
                ]) {
                    caption(col, label);
                    changed |= col
                        .add_sized(
                            [col.available_width(), 33.],
                            TextEdit::singleline(value)
                                .align(Align2::LEFT_CENTER)
                                .hint_text(hint)
                                .char_limit(256),
                        )
                        .changed();
                }
            });
            if changed {
                self.secret.clear();
            }
            ui.add_space(8.);
            caption(
                ui,
                if rpc {
                    "API KEY OR PASSWORD"
                } else {
                    "PASSWORD"
                },
            );
            let response = ui.add_sized(
                [ui.available_width(), 33.],
                TextEdit::singleline(&mut self.secret)
                    .align(Align2::LEFT_CENTER)
                    .password(true)
                    .char_limit(2048),
            );
            if let Some(mut state) = TextEdit::load_state(ui.ctx(), response.id) {
                state.clear_undoer();
                TextEdit::store_state(ui.ctx(), response.id, state);
            }
            changed |= response.changed();
            ui.horizontal(|ui| {
                icon(ui, "key", DIM);
                ui.colored_label(
                    DIM,
                    "Credentials stay in this session and are excluded from saved jobs.",
                );
            });
        }
        if changed {
            self.error.clear();
        }
        ui.add_space(10.);
        ui.separator();
        ui.add_space(6.);
        if !self.error.is_empty() {
            notice(ui, &self.error, DANGER);
        }
        if tool(ui, "search", "Discover source", true).clicked() {
            self.submit()
        }
    }

    fn inventory(&mut self, ui: &mut Ui) -> Option<Node> {
        let inventory = self.inventory.as_ref().unwrap();
        let mut pick = None;
        let mut inspect = false;
        let mut draft = None;
        ui.horizontal(|ui| {
            let (icon_name, title) = match self.kind {
                "backup" => ("archive", "Local backup"),
                "rpc" => ("cloud", "Odoo RPC"),
                _ => ("database", "PostgreSQL"),
            };
            icon(ui, icon_name, MINT);
            ui.label(RichText::new(title).strong());
            ui.separator();
            ui.colored_label(
                DIM,
                format!(
                    "{} models   ·   {} installed modules",
                    num(inventory.models.len() as u64),
                    num(inventory.modules.len() as u64)
                ),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if tool(ui, "settings", "Change source", false).clicked() {
                    pick = Some(String::new());
                }
            });
        });
        for warning in warnings(inventory, self.details.as_ref()) {
            notice(ui, warning, GOLD);
        }
        if !self.error.is_empty() {
            notice(ui, &self.error, DANGER);
        }
        ui.add_space(5.);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 12.;
            let sidebar = (ui.available_width()*0.32).clamp(396., 460.);
            frame().inner_margin(12).show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.set_width(sidebar);
                    if let Some(model) = self.models.show(ui, &inventory.models, &self.selected) {
                        pick = Some(model);
                    }
                });
            });
            frame().inner_margin(16).show(ui,|ui| {
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing = vec2(9.,6.);
                    if self.selected.is_empty() {
                        ui.label(RichText::new("Select a source model").font(chrome::heading(18.)));
                        ui.colored_label(DIM, "Choose a model on the left to inspect its fields and prepare a CSV mapping.");
                    } else {
                        ui.add(Label::new(RichText::new(&self.selected).monospace().size(18.).color(MINT)).truncate());
                    }
                    if let Some(metadata) = &self.details {
                        draft = fields_panel(ui, &self.selected, metadata, &inventory.modules, &mut self.module, &mut self.field_filter);
                        return;
                    }
                    if !self.selected.is_empty() {
                        ui.colored_label(DIM, "Read field types, required columns and links to other models.");
                        ui.add_space(4.);
                        inspect = tool(ui, "search", "Inspect fields", true).clicked();
                    }
                    ui.add_space(8.);
                    ui.separator();
                    ui.add_space(4.);
                    caption(ui,"INSTALLED MODULES");
                    if inventory.modules.is_empty() {
                        ui.colored_label(DIM, "No modules listed.");
                    } else {
                        let columns = (ui.available_width()/215.).floor().max(1.) as usize;
                        ScrollArea::vertical().id_salt("addons").show_rows(ui,24.,inventory.modules.len().div_ceil(columns),|ui,range|{
                            for i in range {
                                ui.columns(columns, |cols| {
                                    for (col, module) in cols.iter_mut().zip(&inventory.modules[i * columns..]) {
                                        col.horizontal(|ui| {
                                            icon(ui, "layers", BLUE);
                                            ui.add(Label::new(RichText::new(module).monospace().size(12.5)).truncate());
                                        });
                                    }
                                });
                            }
                        });
                    }
                });
            });
        });
        if let Some(model) = pick {
            if model.is_empty() {
                self.set_kind(self.kind);
            } else {
                self.select(model);
            }
        } else if inspect {
            self.submit();
        }
        draft
    }

    pub(super) fn show(&mut self, ui: &mut Ui) -> Option<Option<Node>> {
        self.poll(ui.ctx());
        let mut result = None;
        let inventory = self.inventory.is_some();
        frame()
            .inner_margin(Margin::symmetric(18, 11))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if tool(ui, "arrow-left", "Back to canvas", false).clicked() {
                        result = Some(None);
                    }
                    ui.separator();
                    ui.label(
                        RichText::new(if inventory {
                            "Source explorer"
                        } else {
                            "Connect source"
                        })
                        .font(chrome::heading(18.)),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let stage = if self.details.is_some() {
                            2
                        } else if inventory {
                            1
                        } else {
                            0
                        };
                        for (i, label) in ["Connection", "Models", "Fields", "Mapping"]
                            .iter()
                            .enumerate()
                            .rev()
                        {
                            let color = if i <= stage { MINT } else { DIM };
                            ui.label(RichText::new(*label).size(12.).color(if stage == i {
                                TEXT
                            } else {
                                DIM
                            }));
                            let (r, _) = ui.allocate_exact_size(vec2(20., 20.), Sense::hover());
                            ui.painter().circle_stroke(
                                r.center(),
                                9.,
                                Stroke::new(1., if i <= stage { MINT } else { LINE }),
                            );
                            if i < stage {
                                glyph(ui, r.center(), 12., "check", MINT);
                            } else {
                                ui.painter().text(
                                    r.center(),
                                    Align2::CENTER_CENTER,
                                    i + 1,
                                    FontId::proportional(11.),
                                    color,
                                );
                            }
                            if i > 0 {
                                icon(ui, "chevron-right", DIM);
                            }
                        }
                    });
                });
            });
        ScrollArea::vertical()
            .id_salt(("source", inventory))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let x = if inventory {
                    18.
                } else {
                    ((ui.available_width() - 1080.) * 0.5).clamp(24., 126.)
                };
                let y = if inventory {
                    12.
                } else {
                    ((ui.available_height() - 465.) * 0.35).clamp(18., 84.)
                };
                egui::Frame::NONE
                    .inner_margin(Margin::symmetric(x as i8, y as i8))
                    .show(ui, |ui| {
                        if let Some(task) = &self.pending {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.colored_label(
                                    MINT,
                                    if self.selected.is_empty() {
                                        "Reading models and modules…"
                                    } else {
                                        "Reading field metadata…"
                                    },
                                );
                                if button(ui, "Cancel request", false).clicked() {
                                    task.stop.store(true, Ordering::Release);
                                }
                            });
                        }
                        ui.add_enabled_ui(self.pending.is_none(), |ui| {
                            if inventory {
                                if let Some(node) = self.inventory(ui) {
                                    result = Some(Some(node));
                                }
                            } else {
                                self.connection(ui);
                            }
                        });
                    });
            });
        result
    }
}

fn fields_panel(
    ui: &mut Ui,
    selected: &str,
    metadata: &Metadata,
    modules: &[String],
    module: &mut String,
    field_filter: &mut String,
) -> Option<Node> {
    let fields = suggested_fields(selected, &metadata.fields);
    let dependencies: BTreeSet<_> = metadata
        .fields
        .iter()
        .map(|f| f.relation.as_str())
        .filter(|s| !s.is_empty())
        .collect();
    let required = metadata.fields.iter().filter(|f| f.required).count();
    let company = metadata
        .fields
        .iter()
        .any(|f| matches!(f.name.as_str(), "company" | "company_id" | "company_ids"));
    let identity = fields
        .iter()
        .find(|f| f.target == "external_id")
        .map(|f| f.source.as_str());
    ui.horizontal_wrapped(|ui| {
        ui.colored_label(
            DIM,
            format!(
                "{} fields   ·   {required} required   ·   {} dependencies",
                metadata.fields.len(),
                dependencies.len()
            ),
        )
        .on_hover_text(dependencies.into_iter().collect::<Vec<_>>().join(", "));
        ui.separator();
        ui.colored_label(
            if identity.is_some() { MINT } else { GOLD },
            format!("ID: {}", identity.unwrap_or("Missing")),
        );
        ui.separator();
        ui.colored_label(
            if company { GOLD } else { DIM },
            if company {
                "Company: review"
            } else {
                "Company: absent"
            },
        );
    });
    ui.separator();
    ui.horizontal(|ui| {
        caption(ui, "TARGET MODULE");
        let reserve = if modules.is_empty() {
            0.
        } else {
            166. + ui.spacing().item_spacing.x
        };
        ui.add_sized(
            [(ui.available_width() - reserve).clamp(100., 210.), 30.],
            TextEdit::singleline(module)
                .align(Align2::LEFT_CENTER)
                .hint_text("Technical name"),
        );
        if !modules.is_empty() {
            ComboBox::from_id_salt("modules")
                .width(166.)
                .selected_text("Source modules")
                .show_ui(ui, |ui| {
                    for name in modules {
                        if ui.selectable_label(module.as_str() == name, name).clicked() {
                            module.clone_from(name);
                        }
                    }
                });
        }
    });
    search(ui, field_filter, "Search fields or related models");
    let query = field_filter.trim().to_ascii_lowercase();
    let rows: Vec<_> = metadata
        .fields
        .iter()
        .filter(|f| {
            query.is_empty()
                || f.name.to_ascii_lowercase().contains(&query)
                || f.relation.to_ascii_lowercase().contains(&query)
        })
        .collect();
    let included: std::collections::BTreeMap<_, _> = fields
        .iter()
        .map(|f| (f.source.as_str(), f.transform.as_str()))
        .collect();
    let width = ui.available_width() - 13.;
    let max_height = (ui.available_height() - 112.).max(90.);
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 0.;
        field_row(ui, width, None);
        if rows.is_empty() {
            ui.add_space(10.);
            ui.colored_label(DIM, "No matching fields.");
        }
        ScrollArea::vertical()
            .id_salt(("fields", selected))
            .max_height(max_height)
            .auto_shrink([false, true])
            .show_rows(ui, 29., rows.len(), |ui, range| {
                for i in range {
                    let f = rows[i];
                    let (tip, tint) = match included.get(f.name.as_str()) {
                        Some(rule) => (*rule, MINT),
                        None => match recommend(f) {
                            Advice::Skip("Sensitive") => ("Sensitive", DANGER),
                            Advice::Skip(why) => (why, GOLD),
                            Advice::Include(_) => ("Review", DIM),
                        },
                    };
                    field_row(ui, width, Some((f, tip, tint)));
                }
            });
    });
    ui.add_space(4.);
    ui.colored_label(
        DIM,
        "Check private fields, company scope and relations before using the draft.",
    );
    if fields.is_empty() {
        ui.colored_label(GOLD, "No supported scalar fields to suggest.");
    } else if tool(
        ui,
        "map",
        &format!(
            "Review mapping  ·  {} {}",
            fields.len(),
            if fields.len() == 1 { "field" } else { "fields" }
        ),
        true,
    )
    .clicked()
    {
        return Some(Node {
            id: 2,
            x: 214.,
            y: 0.,
            kind: "module".into(),
            key: selected.into(),
            value: String::new(),
            mapping: Some(Mapping {
                module: module.clone(),
                fields,
            }),
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(name: &str, kind: &str) -> FieldInfo {
        FieldInfo {
            name: name.into(),
            kind: kind.into(),
            ..FieldInfo::default()
        }
    }

    #[test]
    fn model_groups_keep_source_indices_and_filtered_totals() {
        let mut models = vec![
            "x_custom".to_string(),
            "res.partner".into(),
            "demo.route".into(),
        ];
        models.extend((0..13).map(|i| format!("demo.item_{i}")));
        let mut table = ModelTable::default();
        table.rebuild(&models);
        assert_eq!(table.rows, (0..models.len()).collect::<Vec<_>>());
        table.grouped = true;
        table.query = " ITEM ".into();
        table.rebuild(&models);
        assert_eq!(table.rows, (3..16).collect::<Vec<_>>());
        assert_eq!(table.counts["demo"], 13);
        table.query.clear();
        table.filter = ModelFilter::Template;
        table.rebuild(&models);
        assert_eq!(table.rows, [1]);
        table.filter = ModelFilter::Manual;
        table.rebuild(&models);
        assert!(!table.rows.contains(&1));
        assert_eq!(table.counts["demo"], 14);
        table.filter = ModelFilter::Custom;
        table.rebuild(&models);
        assert_eq!(table.rows, [0]);
        assert_eq!(table.counts["No namespace"], 1);
        table.query = "missing".into();
        table.rebuild(&models);
        assert!(table.rows.is_empty() && table.counts.is_empty());
    }

    #[test]
    fn primary_actions_and_field_columns_fit_desktop_sizes() {
        let ctx = Context::default();
        chrome::theme(&ctx);
        for size in [vec2(1040., 680.), vec2(1360., 825.)] {
            let screen = Rect::from_min_size(Pos2::ZERO, size);
            let render = |page: &mut Discovery| {
                let output = ctx.run_ui(
                    RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |ui| {
                        assert!(page.show(ui).is_none());
                    },
                );
                let mut labels = std::collections::HashMap::new();
                for shape in &output.shapes {
                    if let Shape::Text(t) = &shape.shape {
                        labels.insert(
                            t.galley.text().to_owned(),
                            Rect::from_min_size(t.pos, t.galley.size()),
                        );
                    }
                }
                output.drop_without_applying_deltas();
                labels
            };
            let mut page = Discovery::new();
            for kind in ["postgres", "rpc", "backup"] {
                page.set_kind(kind);
                let labels = render(&mut page);
                assert!(screen.contains_rect(labels["Discover source"]));
            }
            let models = (0..23)
                .map(|i| format!("demo.item_{i}"))
                .collect::<Vec<_>>();
            page.models.grouped = true;
            page.models.rebuild(&models);
            page.inventory = Some(Metadata {
                models,
                modules: vec!["demo".into()],
                ..Metadata::default()
            });
            page.select("demo.item_0".into());
            let labels = render(&mut page);
            assert_eq!(page.models.page, 0..10);
            assert!(screen.contains_rect(labels["Inspect fields"]));
            assert!(screen.contains_rect(labels["demo.item_1"]));
            assert!(labels["demo.item_1"].right() < labels["Inspect fields"].left());
            assert!(!labels.contains_key("demo.item_10"));
            let mut id = info("id", "integer");
            id.required = true;
            page.details = Some(Metadata {
                fields: vec![id, info("x_password", "char")],
                ..Metadata::default()
            });
            let labels = render(&mut page);
            for (column, value) in [
                ("FIELD", "id"),
                ("TYPE", "integer"),
                ("REQUIRED", "Yes"),
                ("MAPPING", "Sensitive"),
            ] {
                assert!((labels[column].left() - labels[value].left()).abs() <= 1.);
            }
            assert!(screen.contains_rect(labels["Review mapping  ·  1 field"]));
        }
    }

    #[test]
    fn validation_follows_the_selected_source_without_echoing_values() {
        let mut page = Discovery::new();
        page.set_kind("backup");
        page.submit();
        assert!(page.error.contains("backup file") && !page.error.contains("PostgreSQL"));
        assert!(page.pending.is_none());
        page.address = "registry.sql".into();
        assert_eq!(page.validation_error(), None);
        page.set_kind("rpc");
        assert_eq!(page.validation_error(), Some("Enter the Odoo service URL."));
        page.address = "https://erp.example.invalid".into();
        page.database = "demo".into();
        page.user = "reader".into();
        assert_eq!(
            page.validation_error(),
            Some("Enter an API key or password.")
        );
        page.set_test_secret();
        assert_eq!(page.validation_error(), None);
        page.set_kind("postgres");
        page.address = "127.0.0.1".into();
        for port in ["0", "65536", "+5432", "abc"] {
            page.port = port.into();
            assert_eq!(
                page.validation_error(),
                Some("Enter a PostgreSQL port from 1 to 65535.")
            );
        }
    }

    #[test]
    fn shared_warnings_appear_once_and_keep_source_order() {
        let inventory = Metadata {
            warnings: vec!["Backup".into(), "Registry".into()],
            ..Default::default()
        };
        let details = Metadata {
            warnings: vec!["Backup".into(), "Access".into()],
            ..Default::default()
        };
        assert_eq!(
            warnings(&inventory, Some(&details)).collect::<Vec<_>>(),
            ["Backup", "Registry", "Access"]
        );
    }

    #[test]
    fn curated_templates_keep_supported_fields_and_pick_a_single_stable_key() {
        let fields = [
            info("id", "integer"),
            info("name", "char"),
            info("external_id", "char"),
            info("other", "char"),
            info("active", "boolean"),
        ];
        let draft = suggested_fields("res.partner", &fields);
        assert_eq!(
            draft.iter().map(|f| f.target.as_str()).collect::<Vec<_>>(),
            ["name", "external_id", "active"]
        );
        assert_eq!(draft[1].source, "external_id");
        assert!(draft[0].required && draft[1].required);
        assert_eq!(draft[0].transform, "trim");
        assert_eq!(suggest_module("res.partner", &[]), "base");
    }

    #[test]
    fn custom_fields_use_scalar_types_and_exclude_sensitive_relational_and_company_columns() {
        let mut fields = vec![
            info("id", "integer"),
            info("x_cost", "monetary"),
            info("x_enabled", "boolean"),
            info("x_group", "many2many"),
            info("company_id", "integer"),
            info("owner_id", "integer"),
            info("security_code", "integer"),
            info("image", "binary"),
            info("x_password", "char"),
            info("token", "char"),
            info("api_key", "char"),
            info("auth_secret", "char"),
            info("x_pin", "integer"),
            info("write_date", "datetime"),
            info("x_contact", "char"),
        ];
        fields[1].required = true;
        fields.last_mut().unwrap().relation = "res.partner".into();
        let draft = suggested_fields("demo.custom", &fields);
        assert_eq!(draft.len(), 3);
        assert_eq!(
            (draft[0].target.as_str(), draft[0].source.as_str()),
            ("external_id", "id")
        );
        assert!(draft[1].required);
        assert_eq!(draft[1].transform, "decimal");
        assert_eq!(draft[2].transform, "boolean");
        let modules = ["demo".into(), "demo_custom".into()];
        assert_eq!(suggest_module("demo.custom.item", &modules), "demo_custom");
        assert_eq!(suggest_module("demo2.item", &modules), "");
    }

    #[test]
    fn switching_context_clears_stale_results_credentials_and_errors() {
        let mut page = Discovery::new();
        page.secret = "synthetic".into();
        page.details = Some(Metadata::default());
        page.error = "failed".into();
        page.select("res.partner".into());
        assert!(page.details.is_none() && page.error.is_empty());
        page.inventory = Some(Metadata::default());
        page.set_kind("backup");
        assert!(page.selected.is_empty() && page.secret.is_empty() && page.port.is_empty());
        assert!(page.inventory.is_none() && page.pending.is_none());
    }

    #[test]
    fn metadata_parser_handles_helper_errors_and_rejects_partial_payloads() {
        let metadata=parse(br#"{"models":["demo.item"],"modules":["demo"],"fields":[{"name":"x","type":"char","relation":"","required":false}],"warnings":[]}"#).unwrap();
        assert_eq!(metadata.fields[0].name, "x");
        assert_eq!(
            parse(br#"{"error":"Safe description"}"#).err().unwrap(),
            "Safe description"
        );
        assert_eq!(parse(b"{}").err().unwrap(), INVALID);
        assert_eq!(parse(b"untrusted raw text").err().unwrap(), INVALID);
    }
}
