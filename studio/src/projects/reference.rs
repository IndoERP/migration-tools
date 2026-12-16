//! Local operator context. No commands, connection settings or live IDs.
use super::*;
use serde::Deserialize;
use std::{collections::BTreeMap, io::Read};

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Catalog {
    version: u32,
    notes: BTreeMap<String, String>,
    entries: Vec<Entry>,
    #[serde(skip)]
    fields: Vec<Entry>,
    #[serde(skip)]
    query: String,
    #[serde(skip)]
    scope: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    scope: String,
    source: String,
    target: String,
    mapping: String,
    rows: Option<u64>,
    #[serde(skip)]
    edit: Option<(usize, u32)>,
}

impl Catalog {
    pub(super) fn load(project: &Path) -> Result<Option<Self>, String> {
        let path = project.with_extension("catalog.json");
        const ERR: &str = "Invalid local mapping catalog. Check its version, size and format.";
        const MAX: u64 = 4 * 1024 * 1024;
        match path.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Ok(meta) if meta.is_file() && meta.len() <= MAX => {}
            _ => return Err(ERR.into()),
        }
        let mut bytes = Vec::new();
        fs::File::open(path)
            .map_err(|_| ERR)?
            .take(MAX + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| ERR)?;
        let this: Self = serde_json::from_slice(&bytes).map_err(|_| ERR)?;
        if bytes.len() as u64 > MAX || this.version != 1 || this.entries.len() > 20_000 {
            return Err(ERR.into());
        }
        Ok(Some(this))
    }
    pub(super) fn note(&self, key: &str) -> Option<&String> {
        self.notes.get(key)
    }
    pub(super) fn index(&mut self, file: &Path, project: &Project) {
        self.fields.clear();
        for (i, name) in project.workflows.iter().enumerate() {
            let Some(job) = project
                .resolve(file, i)
                .ok()
                .and_then(|path| read_job(&path).ok())
            else {
                continue;
            };
            for node in job.nodes {
                let Some(mapping) = node.mapping.filter(|_| node.kind == "module") else {
                    continue;
                };
                for f in mapping.fields {
                    let rule = if f.required { "required" } else { "optional" };
                    self.fields.push(Entry {
                        source: if f.source.is_empty() {
                            "Default value".into()
                        } else {
                            f.source
                        },
                        target: format!("{}.{}", node.key, f.target),
                        scope: "Workflow fields".into(),
                        mapping: format!(
                            "{:02}  ·  {}  /  {name}  ·  {}  ·  {rule}",
                            i + 1,
                            job.name,
                            f.transform
                        ),
                        rows: None,
                        edit: Some((i, node.id)),
                    });
                }
            }
        }
    }
    pub(super) fn show(&mut self, ctx: &Context, edit: &mut Option<(usize, u32)>) -> bool {
        let mut close = false;
        let dialog=Modal::new(Id::unique("mapping-catalog")).show(ctx,|ui|{
            ui.set_width(881.);
            ui.spacing_mut().item_spacing.y=9.;
            ui.horizontal(|ui|{
                ui.label(RichText::new("Mapping catalog").font(heading(19.)));
                ui.with_layout(Layout::right_to_left(Align::Center),|ui|{
                    close=tool(ui,"close","",false).on_hover_text("Close").clicked();
                });
            });
            ui.colored_label(DIM,"Edit saved field rules or inspect historical references. Reference counts can overlap.");
            let all=||self.fields.iter().chain(&self.entries);
            let scopes:std::collections::BTreeSet<_>=all().map(|e|e.scope.as_str()).collect();
            ui.horizontal(|ui|{
                ComboBox::from_id_salt("scope").width(188.).selected_text(if self.scope.is_empty(){"All scopes"}else{&self.scope}).show_ui(ui,|ui|{
                    ui.selectable_value(&mut self.scope,String::new(),"All scopes");
                    for s in scopes{ui.selectable_value(&mut self.scope,s.to_owned(),s);}
                });
                ui.add(TextEdit::singleline(&mut self.query).desired_width(490.).hint_text("Search workflow, model, field or checkpoint"));
                if tool(ui,"redo","Reset",false).clicked(){self.query.clear();self.scope.clear();}
            });
            let q=self.query.trim().to_lowercase();
            let rows:Vec<_>=all().filter(|e|{
                (self.scope.is_empty()||self.scope==e.scope) && (q.is_empty()||[&e.source,&e.target,&e.mapping,&e.scope].iter().any(|s|s.to_lowercase().contains(&q)))
            }).collect();
            ui.separator();
            ui.horizontal(|ui|{
                for (w,s) in [(144.,"SCOPE"),(205.,"SOURCE"),(337.,"TARGET"),(115.,"ROWS / ACTION")]{
                    cell(ui,w,s,DIM,true);
                }
            });
            ScrollArea::vertical().id_salt((&self.scope,&self.query)).max_height((ctx.content_rect().height()-260.).min(430.)).show_rows(ui,54.,rows.len(),|ui,range|{
                for i in range{
                    let e=rows[i];
                    ui.vertical(|ui|{
                        ui.spacing_mut().item_spacing.y=2.;
                        ui.horizontal(|ui|{
                            ui.set_min_height(28.);
                            cell(ui,144.,&e.scope,LILAC,false);
                            cell(ui,205.,&e.source,TEXT,false);
                            cell(ui,337.,&e.target,MINT,false);
                            if let Some(key)=e.edit{
                                if tool(ui,"map","Edit",false).clicked(){*edit=Some(key);close=true;}
                            }else{
                                ui.monospace(e.rows.map(num).unwrap_or_else(||"—".into()));
                            }
                        });
                        ui.add(Label::new(RichText::new(&e.mapping).color(DIM).size(12.)).truncate()).on_hover_text(&e.mapping);
                        ui.separator();
                    });
                }
            });
            ui.colored_label(DIM,format!("{} results    /    {} field rules    /    {} references",num(rows.len()as u64),num(self.fields.len()as u64),num(self.entries.len()as u64)));
        });
        close || dialog.should_close()
    }
}

fn cell(ui: &mut Ui, width: f32, text: &str, color: Color32, header: bool) {
    ui.allocate_ui_with_layout(
        vec2(width, 20.),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_width(width);
            if header {
                caption(ui, text);
            } else {
                ui.add(Label::new(RichText::new(text).color(color)).truncate())
                    .on_hover_text(text);
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn edit_targets_follow_saved_order_and_reindex_without_duplicates() {
        let demo = demo_project().unwrap();
        let file = demo.path().join("demo.studio.json");
        let mut project = Project::load(&file).unwrap();
        let mut c = Catalog::default();
        c.index(&file, &project);
        assert_eq!(c.fields[0].edit, Some((0, 3)));
        let count = c.fields.len();
        let first = c.fields[0].mapping.clone();
        project.workflows.reverse();
        c.index(&file, &project);
        assert_eq!(count, c.fields.len());
        assert_ne!(c.fields[0].mapping, first);
    }
    #[test]
    fn companion_is_optional_bounded_and_path_keyed() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("demo.studio.json");
        assert!(Catalog::load(&p).unwrap().is_none());
        let file = p.with_extension("catalog.json");
        fs::write(&file,r#"{"version":1,"notes":{"a.json":"On hold"},"entries":[{"source":"a","target":"b","scope":"Local","mapping":"id"}]}"#).unwrap();
        let c = Catalog::load(&p).unwrap().unwrap();
        assert!(c.note("b.json").is_none());
        assert_eq!(c.note("a.json").unwrap(), "On hold");
        fs::write(
            &file,
            r#"{"version":1,"entries":[],"notes":{},"command":"ignored"}"#,
        )
        .unwrap();
        assert!(Catalog::load(&p).is_err());
    }
}
