//! A connection is always chosen by the operator, never read from a project.
use super::*;
use erp_migration_connectors::{Request, extract_csv, read_request};
use std::sync::atomic::AtomicU64;

#[derive(Default)]
pub(super) struct Sources {
    request: Option<Request>,
    companies: Option<Vec<i64>>,
    error: Option<String>,
    task: Option<Extract>,
    ready: Option<(PathBuf, u64)>,
}

struct Extract {
    thread: std::thread::JoinHandle<Result<(PathBuf, u64), String>>,
    cancel: Arc<AtomicBool>,
    progress: Arc<AtomicU64>,
}
impl Drop for Sources {
    fn drop(&mut self) {
        if let Some(t) = &self.task {
            t.cancel.store(true, Ordering::Release);
        }
    }
}

fn snapshot_job(file: &Path) -> Result<Job, String> {
    let name = file
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or("Choose a UTF-8 file name")?;
    let node = |id, kind: &str, key: String| Node {
        id,
        kind: kind.into(),
        key,
        value: String::new(),
        mapping: None,
        x: ((id - 1) * 310) as f32,
        y: 40.,
    };
    let job = Job {
        version: 1,
        name: name.into(),
        nodes: vec![
            node(
                1,
                "csv",
                file.file_name().unwrap().to_string_lossy().into_owned(),
            ),
            node(2, "output", format!("{name}-review.csv")),
        ],
        links: vec![Link { from: 1, to: 2 }],
    };
    validate(&job)?;
    Ok(job)
}

fn attach(b: &mut Board, file: &Path) -> Result<(), String> {
    let job = snapshot_job(file)?;
    let path = file.with_extension("json");
    let dir = b.file.parent().ok_or("Invalid project folder")?;
    if path.parent() != Some(dir)
        || path.to_string_lossy().ends_with(".studio.json")
        || path.to_string_lossy().ends_with(".receipt.json")
    {
        return Err("Choose a plain snapshot name beside the project".into());
    }
    let err = "Cannot add workflow. Keep the snapshot and use a new workflow name.";
    let mut tmp = NamedTempFile::new_in(dir).map_err(|_| err)?;
    serde_json::to_writer_pretty(&mut tmp, &job).map_err(|_| err)?;
    tmp.as_file().sync_all().map_err(|_| err)?;
    tmp.persist_noclobber(&path).map_err(|_| err)?;
    b.attach(&[path])
}

impl Sources {
    pub(super) fn busy(&self) -> bool {
        self.task.is_some()
    }

    fn load(&mut self, path: &Path) -> Result<(), String> {
        self.request = None;
        self.companies = None;
        self.ready = None;
        if !path
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() <= 1024 * 1024)
        {
            return Err("Choose a regular request file up to 1 MiB".into());
        }
        let req = read_request(path)?;
        req.check_extract()?;
        self.companies = req.odoo_scope()?;
        self.request = Some(req);
        Ok(())
    }
    fn start(&mut self, file: PathBuf) {
        let Some(req) = self.request.take() else {
            return;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(AtomicU64::new(0));
        let flag = cancel.clone();
        let seen = progress.clone();
        let thread = std::thread::spawn(move || {
            let n = extract_csv(&req, &file, |n| {
                if flag.load(Ordering::Acquire) {
                    return Err("Extraction cancelled".into());
                }
                seen.store(n, Ordering::Relaxed);
                Ok(())
            })?;
            Ok((file, n))
        });
        self.error = None;
        self.task = Some(Extract {
            thread,
            cancel,
            progress,
        });
    }

    pub(super) fn show(&mut self, ctx: &Context, b: &mut Board) -> bool {
        if self.task.as_ref().is_some_and(|t| t.thread.is_finished()) {
            let t = self.task.take().unwrap();
            match t
                .thread
                .join()
                .unwrap_or_else(|_| Err("Connector stopped unexpectedly".into()))
            {
                Ok(v) => self.ready = Some(v),
                Err(e) => self.error = Some(e),
            }
        }
        let mut close = false;
        let dialog=Modal::new(Id::unique("source-snapshot")).show(ctx,|ui|{
            ui.set_width(620.);
            ui.spacing_mut().item_spacing.y=11.;
            ui.horizontal(|ui|{
                ui.label(RichText::new("Source connectors").font(heading(19.)));
                ui.with_layout(Layout::right_to_left(Align::Center),|ui|{
                    if self.task.is_none(){close=tool(ui,"close","",false).on_hover_text("Close").clicked();}
                });
            });
            ui.colored_label(DIM,"Odoo PostgreSQL  /  RPC  /  MCP  /  CSV & XLSX  /  SAP  /  Oracle  /  Dynamics");
            ui.separator();
            if let Some(t)=&self.task{
                ctx.request_repaint_after(Duration::from_millis(120));
                ui.horizontal(|ui|{
                    ui.spinner();
                    ui.label(format!("Reading source   ·   {} rows",num(t.progress.load(Ordering::Relaxed))));
                    if tool(ui,"stop","Cancel",false).clicked(){t.cancel.store(true,Ordering::Release);}
                });
                return;
            }
            ui.label("Choose a trusted JSON request. Check the endpoint and environment references before connecting. A new CSV is saved beside this project.");
            if tool(ui,"folder","Choose request",false).clicked() && let Some(path)=rfd::FileDialog::new().add_filter("Read request",&["json"]).pick_file(){
                self.error=self.load(&path).err();
            }
            if let Some(r)=&self.request{
                ui.label(RichText::new(format!("{}   /   {}",r.config["type"].as_str().unwrap_or_default(),r.entity)).font(heading(15.)).color(MINT));
                if let Some(ids)=&self.companies {
                    if ids.is_empty() {
                        ui.colored_label(GOLD,"No company filter. This may include data from every accessible company.");
                    } else {
                        let list=ids.iter().map(i64::to_string).collect::<Vec<_>>().join(", ");
                        ui.add(Label::new(format!("Company IDs  ·  {list}  ·  Shared records may be included")).truncate()).on_hover_text(list);
                    }
                }
                if let Some(url)=r.config["url"].as_str(){
                    let host=erp_migration_connectors::service_url(url).map(|u|u.origin().ascii_serialization()).unwrap_or_else(|_|"Invalid URL".into());
                    ui.monospace(host);
                }
                if r.config["type"]=="odoo-rpc" && let Some(db)=r.config["database"].as_str(){
                    ui.add(Label::new(format!("Database  ·  {db}")).truncate()).on_hover_text(db);
                }
                if r.config["entities"][&r.entity]["domain"].as_array().is_some_and(|v|!v.is_empty()){
                    ui.label("A source domain filters this snapshot.");
                }
                for name in ["dsn_env","token_env","username_env","login_env","password_env"]{
                    if let Some(s)=r.config[name].as_str().filter(|s|erp_migration_connectors::identifier(s)){
                        ui.monospace(format!("{name} = {s}"));
                    }
                }
                ui.add(Label::new(RichText::new(r.fields.join("   /   ")).color(DIM)).truncate()).on_hover_text(r.fields.join(", "));
                if tool(ui,"database","Extract new snapshot",true).clicked() && let Some(path)=rfd::FileDialog::new().set_directory(b.file.parent().unwrap()).set_file_name("snapshot.csv").add_filter("Snapshot",&["csv"]).save_file(){
                    if path.parent()!=b.file.parent(){self.error=Some("Save beside this project.".into())}
                    else{self.start(path)}
                }
            }
            if let Some((file,count))=&self.ready{
                ui.colored_label(SUCCESS,format!("{} rows saved   ·   {}",num(*count),file.file_name().unwrap().to_string_lossy()));
                if tool(ui,"new","Add as workflow",true).clicked(){
                    match attach(b,file){Ok(())=>close=true,Err(e)=>self.error=Some(e)}
                }
            }
            if let Some(err)=&self.error{ui.colored_label(DANGER,err);}
        });
        self.task.is_none() && (close || dialog.should_close())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preview_uses_reader_scope_and_forgets_invalid_requests() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("read.json");
        let mut source = Sources::default();
        let mut req = serde_json::json!({"operation":"rows","entity":"order","fields":["id"],"config":{"type":"odoo-postgres"}});
        fs::write(&file, req.to_string()).unwrap();
        source.load(&file).unwrap();
        assert_eq!(source.companies, Some(vec![]));
        req["config"]["company_id"] = 7.into();
        fs::write(&file, req.to_string()).unwrap();
        source.load(&file).unwrap();
        assert_eq!(source.companies, Some(vec![7]));
        req["config"] =
            serde_json::json!({"type":"odoo-mcp","context":{"allowed_company_ids":[2,3]}});
        fs::write(&file, req.to_string()).unwrap();
        source.load(&file).unwrap();
        assert_eq!(source.companies, Some(vec![2, 3]));
        req["company"] = 7.into();
        fs::write(&file, req.to_string()).unwrap();
        assert!(source.load(&file).is_err());
        assert!(source.request.is_none() && source.companies.is_none());
    }

    #[test]
    fn project_remains_busy_until_extraction_is_joined() {
        let mut hub = Projects {
            sources: Some(Sources::default()),
            ..Default::default()
        };
        let source = hub.sources.as_mut().unwrap();
        source.task = Some(Extract {
            thread: std::thread::spawn(|| Err("Cancelled".into())),
            cancel: Arc::default(),
            progress: Arc::default(),
        });
        assert!(hub.busy());
        let task = hub.sources.as_mut().unwrap().task.take().unwrap();
        assert!(task.thread.join().unwrap().is_err());
        assert!(!hub.busy());
    }

    #[test]
    fn snapshot_adds_an_editable_workflow_without_connection_settings() {
        let d = demo_project().unwrap();
        let mut b = Board::open(d.path().join("demo.studio.json")).unwrap();
        let file = d.path().join("fresh.csv");
        fs::write(&file, "code\n001\n").unwrap();
        attach(&mut b, &file).unwrap();
        let job = read_job(&d.path().join("fresh.json")).unwrap();
        assert_eq!(job.nodes[0].key, "fresh.csv");
        assert_eq!(b.project.workflows.last().unwrap(), "fresh.json");
        assert!(attach(&mut b, &file).is_err());
        assert!(!d.path().join("fresh-review.csv").exists());
    }
}
