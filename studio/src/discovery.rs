//! Metadata-only source inspection. Credentials never become job properties.
use super::*;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::io::Read;
use std::process::{Command, Stdio};

const INVALID: &str = "Invalid discovery response. Check the helper version.";
const UNAVAILABLE: &str =
    "Discovery helper unavailable. Install erp-migrate-discover or use the application bundle.";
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

fn executable() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("ERP_MIGRATION_DISCOVERY") {
        let file = PathBuf::from(path);
        if !file.is_absolute() || !file.is_file() {
            return Err(UNAVAILABLE.into());
        }
        return Ok(file);
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        let bundled = parent.join("../Resources/erp-discover");
        if bundled.is_file() {
            return Ok(bundled);
        }
    }
    Ok("erp-migrate-discover".into())
}

fn query(mut request: Vec<u8>, cancel: Arc<AtomicBool>) -> Result<Metadata, String> {
    let mut command = Command::new(executable()?);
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
        if cancel.load(Ordering::Relaxed) || started.elapsed() > Duration::from_secs(120) {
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
    filter: String,
    field_filter: String,
    error: String,
    pending: Option<Request>,
}

fn card(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    frame().corner_radius(10).show(ui, |ui| {
        ui.vertical(add);
    });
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

    fn submit(&mut self) {
        if self.pending.is_some() {
            return;
        }
        if self.address.trim().is_empty()
            || (self.kind != "backup"
                && (self.database.trim().is_empty() || self.user.trim().is_empty()))
            || (self.kind == "postgres" && !self.port.parse::<u16>().is_ok_and(|p| p > 0))
        {
            self.error = "Enter the source details and a valid port for PostgreSQL.".into();
            return;
        }
        let request=json!({
            "kind":self.kind,"address":self.address.trim(),"port":self.port,
            "database":self.database.trim(),"user":self.user.trim(),"secret":self.secret,"model":self.selected
        }).to_string().into_bytes();
        self.error.clear();
        let stop = Arc::new(AtomicBool::new(false));
        let token = stop.clone();
        self.pending = Some(Request {
            stop,
            worker: std::thread::spawn(move || query(request, token)),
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
        ui.horizontal(|ui| {
            for (kind, label) in [
                ("postgres", "PostgreSQL"),
                ("rpc", "Odoo RPC"),
                ("backup", "Local backup"),
            ] {
                if button(ui, label, self.kind == kind).clicked() && self.kind != kind {
                    self.set_kind(kind);
                }
            }
        });
        ui.add_space(14.);
        let (label, hint, note) = match self.kind {
            "rpc" => (
                "SERVER URL",
                "https://erp.example.invalid",
                "Use HTTPS or a loopback URL and a read-only account.",
            ),
            "backup" => (
                "BACKUP FILE",
                "Choose a local backup",
                "Supports Odoo ZIP, plain SQL and PostgreSQL custom dumps. Custom dumps require pg_restore.",
            ),
            _ => (
                "DATABASE HOST",
                "127.0.0.1",
                "Use a read-only account with access to the source metadata.",
            ),
        };
        caption(ui, label);
        let mut changed = false;
        ui.horizontal(|ui| {
            let width = ui.available_width() - if self.kind == "rpc" { 0. } else { 124. };
            changed |= ui
                .add_sized(
                    [width, 32.],
                    TextEdit::singleline(&mut self.address)
                        .hint_text(hint)
                        .char_limit(4096),
                )
                .changed();
            if self.kind == "backup"
                && button(ui, "Choose file", false).clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .add_filter("Backups", &["zip", "sql", "backup", "dump"])
                    .pick_file()
                && let Some(path) = path.to_str()
            {
                self.address = path.into();
                changed = true;
            }
            if self.kind == "postgres" {
                changed |= ui
                    .add_sized(
                        [110., 32.],
                        TextEdit::singleline(&mut self.port)
                            .hint_text("Port")
                            .char_limit(5),
                    )
                    .changed();
            }
        });
        ui.colored_label(DIM, note);
        if self.kind != "backup" {
            ui.add_space(8.);
            ui.columns(2, |columns| {
                for (col, (label, value)) in columns
                    .iter_mut()
                    .zip([("DATABASE", &mut self.database), ("USER", &mut self.user)])
                {
                    caption(col, label);
                    changed |= col
                        .add_sized(
                            [col.available_width(), 32.],
                            TextEdit::singleline(value).char_limit(256),
                        )
                        .changed();
                }
            });
            if changed {
                self.secret.clear();
            }
            ui.add_space(8.);
            caption(ui, "PASSWORD OR API KEY");
            let response = ui.add_sized(
                [ui.available_width(), 32.],
                TextEdit::singleline(&mut self.secret)
                    .password(true)
                    .char_limit(2048),
            );
            if let Some(mut state) = TextEdit::load_state(ui.ctx(), response.id) {
                state.clear_undoer();
                TextEdit::store_state(ui.ctx(), response.id, state);
            }
            ui.colored_label(
                DIM,
                "Credentials stay in this session and are never stored in the job.",
            );
        }
        if changed {
            self.error.clear();
        }
        ui.add_space(14.);
        if button(ui, "Discover source", true).clicked() {
            self.submit()
        }
    }

    fn inventory(&mut self, ui: &mut Ui) -> Option<Node> {
        let inventory = self.inventory.as_ref().unwrap();
        let mut pick = None;
        let mut inspect = false;
        let mut draft = None;
        ui.horizontal(|ui| {
            ui.colored_label(MINT, format!("{} models", inventory.models.len()));
            ui.colored_label(
                BLUE,
                format!("{} installed modules", inventory.modules.len()),
            );
            if button(ui, "Change source", false).clicked() {
                pick = Some(String::new())
            }
        });
        if let Some(warning) = inventory.warnings.first() {
            ui.colored_label(GOLD, warning);
        }
        let height = (ui.available_height() - 62.).max(260.);
        ui.horizontal_top(|ui|{
            card(ui,|ui|{
                ui.set_width(245.);
                caption(ui,"SOURCE MODELS");
                ui.add_sized([245.,30.],TextEdit::singleline(&mut self.filter).hint_text("Search by model"));
                let query=self.filter.to_ascii_lowercase();
                let rows:Vec<_>=inventory.models.iter().filter(|m|m.to_ascii_lowercase().contains(&query)).collect();
                ScrollArea::vertical().id_salt("models").max_height(height-74.).auto_shrink([false,false]).show_rows(ui,26.,rows.len(),|ui,range|{
                    for i in range{
                        let model=rows[i];
                        if ui.add_sized([245.,26.],Button::selectable(model==&self.selected,model.as_str()).truncate()).on_hover_text(model).clicked() && model!=&self.selected {
                            pick=Some(model.clone());
                        }
                    }
                });
            });
            card(ui,|ui|{
                ui.set_min_width(ui.available_width());
                if self.selected.is_empty(){
                    ui.label(RichText::new("Select a model to inspect its fields").strong().size(20.));
                    ui.colored_label(DIM,"Read field metadata on demand. No records are loaded into the editor.");
                    ui.add_space(14.);
                    caption(ui,"INSTALLED MODULES");
                    ScrollArea::vertical().id_salt("addons").max_height(height-100.).show(ui,|ui|{
                        ui.horizontal_wrapped(|ui|{
                            for module in &inventory.modules{ui.colored_label(BLUE,module);}
                        });
                    });
                    return;
                }
                ui.label(RichText::new(&self.selected).size(20.).strong().color(MINT));
                let Some(metadata)=&self.details else {
                    ui.add_space(10.);
                    ui.colored_label(DIM,"Inspect types, required fields and relation dependencies before preparing a CSV job.");
                    ui.add_space(12.);
                    inspect=button(ui,"Inspect fields",true).clicked();
                    return;
                };
                let fields=suggested_fields(&self.selected,&metadata.fields);
                let dependencies:BTreeSet<_>=metadata.fields.iter().map(|f|f.relation.as_str()).filter(|s|!s.is_empty()).collect();
                let required=metadata.fields.iter().filter(|f|f.required).count();
                let company=metadata.fields.iter().any(|f|matches!(f.name.as_str(),"company"|"company_id"|"company_ids"));
                let identity=fields.iter().find(|f|f.target=="external_id").map_or("Missing",|f|f.source.as_str());
                ui.label(format!("{} fields   ·   {required} required   ·   {} dependencies   ·   ID: {identity}   ·   Company: {}",metadata.fields.len(),dependencies.len(),if company{"review"}else{"absent"}))
                    .on_hover_text(dependencies.into_iter().collect::<Vec<_>>().join(", "));
                ui.horizontal(|ui|{
                    caption(ui,"TARGET MODULE");
                    ui.add_sized([178.,30.],TextEdit::singleline(&mut self.module).hint_text("Technical name"));
                    ComboBox::from_id_salt("modules").width(161.).selected_text("Source modules").show_ui(ui,|ui|{
                        for module in &inventory.modules {
                            if ui.selectable_label(&self.module==module,module).clicked(){self.module.clone_from(module);}
                        }
                    });
                });
                ui.add_sized([ui.available_width(),30.], TextEdit::singleline(&mut self.field_filter).hint_text("Search fields or related models"));
                let query=self.field_filter.to_ascii_lowercase();
                let rows:Vec<_>=metadata.fields.iter().filter(|f| f.name.to_ascii_lowercase().contains(&query)||f.relation.to_ascii_lowercase().contains(&query)).collect();
                let included:BTreeSet<_>=fields.iter().map(|f|f.source.as_str()).collect();
                ScrollArea::vertical().id_salt("fields").max_height((height-245.).max(82.)).auto_shrink([false,false]).show_rows(ui,24.,rows.len(),|ui,range|{
                    for i in range{
                        let f=rows[i];
                        let (tip,tint)=match recommend(f) {
                            Advice::Skip(why)=>(why,GOLD),
                            Advice::Include(_) if !included.contains(f.name.as_str())=>("Review",DIM),
                            Advice::Include(rule)=>(rule,MINT),
                        };
                        ui.horizontal(|ui|{
                            let width=ui.available_width();
                            let label=format!("{}{}",f.name,if f.required{" *"}else{""});
                            for (fraction,value,color) in [(0.34,label.as_str(),TEXT),(0.18,&f.kind,BLUE),(0.24,&f.relation,DIM),(0.18,tip,tint)]{
                                ui.add_sized([width*fraction,24.],Label::new(RichText::new(value).color(color)).truncate()).on_hover_text(value);
                            }
                        });
                    }
                });
                if let Some(warning)=metadata.warnings.first(){ui.colored_label(GOLD,warning);}
                ui.colored_label(DIM,"Review technical names and keys. Relations, company scope and sensitive fields need separate handling.");
                if !fields.is_empty() && button(ui,&format!("Review mapping  ·  {} fields",fields.len()),true).clicked(){
                    draft=Some(Node{id:2,x:214.,y:0.,kind:"module".into(),key:self.selected.clone(),value:String::new(),mapping:Some(Mapping{module:self.module.clone(),fields})});
                }else if fields.is_empty(){ui.colored_label(GOLD,"No supported scalar fields to suggest.");}
            });
        });
        if let Some(model) = pick {
            if model.is_empty() {
                let kind = self.kind;
                self.set_kind(kind);
            } else {
                self.select(model)
            }
        } else if inspect {
            self.submit()
        }
        draft
    }

    pub(super) fn show(&mut self, ui: &mut Ui) -> Option<Option<Node>> {
        self.poll(ui.ctx());
        let mut result = None;
        egui::Frame::NONE.inner_margin(24).show(ui,|ui|{
            ui.horizontal(|ui|{
                ui.label(RichText::new("Connect source").size(26.).strong());
                ui.with_layout(Layout::right_to_left(Align::Center),|ui|{
                    if button(ui,"Back to canvas",false).clicked(){result=Some(None)}
                });
            });
            ui.colored_label(DIM,"Inspect metadata only. Prepare a local CSV mapping draft for review. No target connection or data import.");
            ui.add_space(10.);
            if let Some(task)=&self.pending {
                ui.horizontal(|ui|{
                    ui.spinner();
                    ui.colored_label(MINT,"Reading source metadata…");
                    if button(ui,"Cancel request",false).clicked(){task.stop.store(true,Ordering::Release);}
                });
            }else if self.inventory.is_some(){
                if let Some(node)=self.inventory(ui){result=Some(Some(node))}
            }else{
                ui.add_space(18.);
                ui.horizontal(|ui|{
                    ui.add_space(((ui.available_width()-746.)/2.).max(0.));
                    card(ui,|ui|{
                        ui.set_width(690.);
                        self.connection(ui);
                    });
                });
            }
            if !self.error.is_empty(){ui.colored_label(GOLD,&self.error);}
        });
        result
    }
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
