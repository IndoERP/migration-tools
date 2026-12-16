//! Read-only job diagnostics and local agent setup.
use super::*;

#[derive(Clone, Copy)]
pub(super) enum PanelKind {
    Quality,
    Agent,
}

fn agent_config(executable: &Path, job: &Path) -> Option<String> {
    if !executable.is_absolute() || !job.is_absolute() {
        return None;
    }
    serde_json::to_string_pretty(&serde_json::json!({
        "mcpServers": {
            "migration-studio": {
                "command": executable.to_str()?,
                "args": ["--mcp", job.to_str()?]
            }
        }
    }))
    .ok()
}

impl Studio {
    pub(super) fn review_dialog(&mut self, ctx: &Context) {
        let Some(panel) = self.panel else { return };
        let mut close = false;
        let dialog = Modal::new(Id::unique("studio-review")).show(ctx, |ui| {
            ui.set_width(620.);
            ui.spacing_mut().item_spacing.y = 8.;
            let (icon, title) = match panel {
                PanelKind::Quality => ("audit", "Data quality"),
                PanelKind::Agent => ("agents", "Connect an AI agent"),
            };
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(28., 28.), Sense::hover());
                glyph(ui, r.center(), 22., icon, MINT);
                ui.label(RichText::new(title).font(heading(18.)));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    close = tool(ui, "close", "", false).on_hover_text("Close").clicked();
                });
            });
            ui.separator();
            match panel {
                PanelKind::Quality => {
                    if let Some(report) = &self.report {
                        if let Some(id) = quality(ui, report, &mut self.audit_list) {
                            self.selected = Some(id);
                            self.hide_inspector = false;
                            self.fit = true;
                            close = true;
                        }
                    } else {
                        close = true;
                    }
                }
                PanelKind::Agent => {
                    let project=self.projects.visible;
                    let target=if project {self.projects.file()}else{self.path.as_deref()};
                    ui.label(if project {
                        "This configuration grants read-only access to all saved workflows in this project. Select a workflow by number to validate or audit it."
                    }else{
                        "The client starts Studio in the background over stdio. It can inspect one saved job, validate rows and audit errors. It cannot export files or write to an ERP."
                    });
                    frame().corner_radius(6).show(ui, |ui| {
                        ui.set_width(590.);
                        for (name, help) in [
                            ("studio_describe", "Flow order, target model and transformations"),
                            ("studio_validate", "Stop on the first invalid record"),
                            ("studio_audit", "Counts and up to 20 sampled issues"),
                        ] {
                            ui.horizontal(|ui| {
                                ui.add_sized([156., 20.], Label::new(RichText::new(name).monospace().color(MINT)));
                                ui.label(help);
                            });
                        }
                    });
                    caption(ui, "CLIENT CONFIGURATION");
                    if self.dirty || target.is_none() {
                        ui.colored_label(GOLD, "Save a job beside its source files to generate the configuration.");
                    } else if let Some(path) = target
                        && let Ok(exe) = std::env::current_exe()
                        && let Some(config) = agent_config(&exe, path) {
                        ui.label("Add this entry to a trusted MCP client. The configuration contains local paths. Restart the client after changing saved files.");
                        frame().fill(SUBTLE).corner_radius(6).show(ui, |ui| {
                            ui.set_width(590.);
                            ScrollArea::both().max_height(160.).show(ui, |ui| {
                                ui.add(Label::new(RichText::new(&config).monospace().size(12.)).extend().selectable(true));
                            });
                        });
                        ui.horizontal(|ui| {
                            if button(ui, "Copy configuration", true).clicked() {
                                ctx.copy_text(config);
                                self.status = "MCP configuration copied".into();
                                if project {self.projects.copied();}
                                close = true;
                            }
                            ui.colored_label(DIM, "Local only · Read-only tools");
                        });
                    } else {
                        ui.colored_label(GOLD, "Save the job at an absolute UTF-8 path.");
                    }
                }
            }
        });
        if close || dialog.should_close() {
            self.panel = None;
        }
    }
}

#[derive(Default)]
pub(super) struct AuditList {
    query: String,
    group_step: bool,
    pager: table::Pager,
}

fn quality(ui: &mut Ui, report: &Audit, list: &mut AuditList) -> Option<u32> {
    let stats = &report.stats;
    let counts = [
        ("Accepted", stats.written, SUCCESS),
        ("Filtered", stats.filtered, LILAC),
        ("Rejected", report.rejected, DANGER),
    ];
    ui.label(format!(
        "{} records checked   ·   No output written",
        num(stats.read)
    ));
    let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 7.), Sense::hover());
    ui.painter().rect_filled(bar, 2., LINE);
    let mut x = bar.left();
    ui.columns(3, |cols| {
        for (ui, (label, count, color)) in cols.iter_mut().zip(counts) {
            let end = x + bar.width() * (count as f64 / stats.read.max(1) as f64) as f32;
            if count > 0 {
                ui.ctx().layer_painter(ui.layer_id()).rect_filled(
                    Rect::from_min_max(pos2(x, bar.top()), pos2(end, bar.bottom())),
                    1.,
                    color,
                );
            }
            x = end;
            ui.label(RichText::new(label).color(color).font(heading(12.)));
            ui.label(RichText::new(num(count)).font(heading(20.)));
        }
    });
    let mut inspect = None;
    if report.rejected == 0 {
        ui.colored_label(SUCCESS, "All records passed the configured checks.");
    } else {
        ui.separator();
        ui.label(format!(
            "Showing {} of {} rejected records. Record 1 is the first row after the header.",
            num(report.samples.len() as u64),
            num(report.rejected)
        ));
        ui.horizontal(|ui| {
            let search = ui
                .add(
                    TextEdit::singleline(&mut list.query)
                        .hint_text("Filter by record, step or reason")
                        .desired_width(360.)
                        .margin(6.),
                )
                .changed();
            if ui.checkbox(&mut list.group_step, "Group by step").changed() || search {
                list.pager.reset();
            }
            if button(ui, "Reset", false).clicked() {
                *list = Default::default();
            }
        });
        let query = list.query.trim().to_lowercase();
        let mut rows: Vec<_> = report
            .samples
            .iter()
            .filter(|issue| {
                query.is_empty()
                    || issue.reason.to_lowercase().contains(&query)
                    || issue.row.to_string() == query
                    || format!("#{:02}", issue.node) == query
            })
            .collect();
        if list.group_step {
            rows.sort_by_key(|issue| issue.node);
        }
        let range = list.pager.range(ui, rows.len());
        ui.horizontal(|ui| {
            ui.add_sized(
                [76., 18.],
                Label::new(RichText::new("RECORD").color(DIM).size(11.)),
            );
            ui.add_sized(
                [70., 18.],
                Label::new(RichText::new("STEP").color(DIM).size(11.)),
            );
            caption(ui, "REASON");
        });
        ScrollArea::vertical()
            .id_salt(("issues", range.start, list.group_step, &query))
            .max_height(195.)
            .show(ui, |ui| {
                let mut last = None;
                for &issue in &rows[range] {
                    if list.group_step && last != Some(issue.node) {
                        table::group(
                            ui,
                            &format!("Step #{:02}", issue.node),
                            rows.iter().filter(|r| r.node == issue.node).count(),
                        );
                        last = Some(issue.node);
                    }
                    ui.horizontal(|ui| {
                        ui.add_sized(
                            [76., 22.],
                            Label::new(RichText::new(num(issue.row)).monospace()),
                        );
                        if ui
                            .add_sized([70., 22.], Button::new(format!("#{:02}", issue.node)))
                            .on_hover_text("Inspect this step")
                            .clicked()
                        {
                            inspect = Some(issue.node);
                        }
                        ui.label(&issue.reason);
                    });
                }
            });
    }
    ui.separator();
    ui.horizontal(|ui| {
        if button(ui, "Copy report", false).clicked()
            && let Ok(report) = serde_json::to_string_pretty(report)
        {
            ui.ctx().copy_text(report);
        }
        ui.colored_label(
            DIM,
            "Counts and issue locations only. Source values are omitted.",
        );
    });
    inspect
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn config_preserves_paths_with_spaces_as_two_arguments() {
        let root = std::env::temp_dir();
        let exe = root.join("App Folder/bin");
        let path = root.join("a job.json");
        let config: serde_json::Value =
            serde_json::from_str(&agent_config(&exe, &path).unwrap()).unwrap();
        let entry = &config["mcpServers"]["migration-studio"];
        assert_eq!(entry["command"], exe.to_str().unwrap());
        assert_eq!(entry["args"], serde_json::json!(["--mcp", path]));
        assert!(agent_config(&exe, Path::new("relative.json")).is_none());
    }

    #[test]
    fn audit_checks_rows_after_failure_and_clears_stale_results_on_edit() {
        let mut studio = Studio::new();
        let root = studio.root().unwrap().to_owned();
        std::fs::write(
            root.join("orders.csv"),
            "ref,status,quantity\n1,open,invalid\n2,closed,3\n3,open,2\n",
        )
        .unwrap();
        studio.start(Mode::Audit);
        let ctx = Context::default();
        let deadline = Instant::now() + Duration::from_secs(5);
        while studio.task.is_some() {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
            studio.refresh(&ctx);
        }
        let report = studio.report.as_ref().unwrap();
        assert_eq!(
            (
                report.stats.read,
                report.stats.written,
                report.stats.filtered,
                report.rejected
            ),
            (3, 1, 1, 1)
        );
        assert!(studio.error && studio.panel.is_some());
        assert!(!root.join("ready.csv").exists());
        studio.change();
        assert!(studio.panel.is_none() && studio.report.is_none());
    }
}
