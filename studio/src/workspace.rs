//! Workspace commands and the component library.
use super::*;

fn control(ui: &mut Ui, icon: &str, label: &str, help: &str, enabled: bool) -> bool {
    ui.add_enabled_ui(enabled, |ui| tool(ui, icon, label, false))
        .inner
        .on_hover_text(help)
        .clicked()
}

pub(super) fn mark(ui: &mut Ui) {
    let (r, _) = ui.allocate_exact_size(vec2(30., 30.), Sense::hover());
    let p = ui.painter();
    let point = |x: f32, y: f32| r.min + vec2(x, y);
    for (y, shift, tint) in [(2., 5., MINT), (12., -5., BLUE), (22., 5., LILAC)] {
        let x = if shift > 0. { 1. } else { 6. };
        p.add(Shape::convex_polygon(
            vec![
                point(x, y),
                point(x + 23., y),
                point(x + 23. + shift, y + 6.),
                point(x + shift, y + 6.),
            ],
            tint,
            Stroke::NONE,
        ));
    }
}

impl Studio {
    fn blank(&mut self) {
        if !self.confirm() {
            return;
        }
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
        self.library_query.clear();
        self.hide_library = false;
        self.fit = true;
        self.changed();
        self.status = "Add a source or open a job to start.".into();
    }
    fn browse(&mut self) {
        if let Some(p) = rfd::FileDialog::new()
            .add_filter("Job", &["json"])
            .pick_file()
        {
            self.open(p);
        }
    }
    pub(super) fn open_path_dialog(&mut self, ctx: &Context) {
        let Some(mut path) = self.open_path.take() else {
            return;
        };
        let mut accept = false;
        let mut cancel = false;
        let response = Modal::new(Id::unique("open-job-path")).show(ctx, |ui| {
            ui.set_width(480.);
            cancel = dialog_header(ui, "folder", "Open project or job by path", true);
            ui.add_space(8.);
            ui.label("Paste the full path to a .studio.json project or JSON job.");
            let field = ui.add(TextEdit::singleline(&mut path).desired_width(f32::INFINITY));
            if !field.lost_focus() {
                field.request_focus();
            }
            let valid = Path::new(path.trim()).is_absolute();
            accept = valid && field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            ui.add_space(8.);
            ui.horizontal(|ui| {
                accept |= ui
                    .add_enabled_ui(valid, |ui| tool(ui, "folder", "Open", true))
                    .inner
                    .clicked();
                cancel |= button(ui, "Cancel", false).clicked();
            });
        });
        if accept {
            self.open_by_path(PathBuf::from(path.trim()));
        } else if !cancel && !response.should_close() {
            self.open_path = Some(path);
        }
    }
    pub(super) fn shortcuts(&mut self, ui: &mut Ui) {
        if self.task.is_some() || self.open_path.is_some() || self.panel.is_some() {
            return;
        }
        let pressed = |key, shift| {
            ui.input_mut(|i| {
                i.consume_key(
                    if shift {
                        Modifiers::COMMAND | Modifiers::SHIFT
                    } else {
                        Modifiers::COMMAND
                    },
                    key,
                )
            })
        };
        if pressed(Key::S, true) {
            self.save(true)
        } else if pressed(Key::S, false) {
            self.save(false)
        } else if pressed(Key::O, true) {
            self.open_path = Some(String::new())
        } else if pressed(Key::O, false) {
            self.browse()
        } else if pressed(Key::N, false) {
            self.blank()
        } else if pressed(Key::F, false) {
            self.hide_library = false;
            ui.memory_mut(|mem| mem.request_focus(Id::unique("component-search")));
        } else if pressed(Key::Enter, true) {
            self.start(Mode::Audit)
        } else if pressed(Key::Enter, false) {
            self.start(Mode::Validate)
        } else if !ui.ctx().egui_wants_keyboard_input() {
            if pressed(Key::Z, true) || pressed(Key::Y, false) {
                self.history(false)
            } else if pressed(Key::Z, false) {
                self.history(true)
            } else if ui.input(|i| i.key_pressed(Key::Delete) || i.key_pressed(Key::Backspace))
                && let Some(idx) = self.selected_index()
            {
                self.detach(idx, true);
            }
        }
    }
    fn selected_index(&self) -> Option<usize> {
        self.job
            .nodes
            .iter()
            .position(|n| Some(n.id) == self.selected)
    }
    pub(super) fn toolbar(&mut self, ui: &mut Ui) {
        let roomy = ui.available_width() > 1150.;
        let cmd = if cfg!(target_os = "macos") {
            "Cmd"
        } else {
            "Ctrl"
        };
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 5.;
            mark(ui);
            ui.add_space(1.);
            if control(
                ui,
                "layers",
                "Projects",
                "All workflows and steps",
                self.task.is_none(),
            ) {
                self.projects.visible = true;
            }
            ui.add_space(8.);
            ui.separator();
            let ready = self.task.is_none();
            if control(
                ui,
                "new",
                if roomy { "New" } else { "" },
                &format!("New job  ·  {cmd} N"),
                ready,
            ) {
                self.blank()
            }
            if control(
                ui,
                "folder",
                "Open",
                &format!("Open job  ·  {cmd} O\nOpen by path  ·  {cmd} Shift O"),
                ready,
            ) {
                self.browse()
            }
            if control(ui, "save", "Save", &format!("Save job  ·  {cmd} S"), ready) {
                self.save(false)
            }
            if control(
                ui,
                "",
                "Save as",
                &format!("Save a copy  ·  {cmd} Shift S"),
                ready,
            ) {
                self.save(true)
            }
            ui.separator();
            if control(
                ui,
                "undo",
                "",
                &format!("Undo  ·  {cmd} Z"),
                ready && !self.undo.is_empty(),
            ) {
                self.history(true)
            }
            if control(
                ui,
                "redo",
                "",
                &format!("Redo  ·  {cmd} Shift Z"),
                ready && !self.redo.is_empty(),
            ) {
                self.history(false)
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some(t) = &self.task {
                    if tool(ui, "stop", "Cancel run", false).clicked() {
                        t.cancel.store(true, Ordering::Release)
                    }
                } else {
                    if tool(ui, "play", "Run job", true)
                        .on_hover_text("Process rows and write a new CSV file")
                        .clicked()
                    {
                        self.start(Mode::Export)
                    }
                    if tool(ui, "audit", "Audit", false)
                        .on_hover_text(format!(
                            "Find row issues across the whole file  ·  {cmd} Shift Enter"
                        ))
                        .clicked()
                    {
                        self.start(Mode::Audit)
                    }
                    if tool(ui, "check-circle", "Validate", false)
                        .on_hover_text(format!("Check all rows without writing  ·  {cmd} Enter"))
                        .clicked()
                    {
                        self.start(Mode::Validate)
                    }
                }
                ui.separator();
                if control(ui, "right-panel", "", "Toggle inspector", true) {
                    self.hide_inspector ^= true;
                    self.fit = true;
                }
                if control(ui, "left-panel", "", "Toggle library", true) {
                    self.hide_library ^= true;
                    self.fit = true;
                }
                if control(
                    ui,
                    "agents",
                    if roomy { "MCP" } else { "" },
                    "Connect an AI agent to this saved job",
                    ready,
                ) {
                    self.panel = Some(review::PanelKind::Agent);
                }
                if ui.available_width() > 130. {
                    ui.label(
                        RichText::new(if self.dirty {
                            "Unsaved changes"
                        } else if self.temporary() {
                            "Sample job"
                        } else {
                            "Saved"
                        })
                        .color(if self.dirty { GOLD } else { DIM })
                        .size(12.),
                    );
                }
            });
        });
    }
    fn arrange(&mut self) {
        let Ok(ids) = validate(&self.job) else {
            return self.fail("Finish configuring the pipeline before arranging it.");
        };
        let aligned = ids.iter().enumerate().all(|(i, id)| {
            self.job
                .nodes
                .iter()
                .any(|n| n.id == *id && n.x == i as f32 * 214. && n.y == 0.)
        });
        if !aligned {
            self.change();
            for (i, id) in ids.iter().enumerate() {
                if let Some(n) = self.job.nodes.iter_mut().find(|n| n.id == *id) {
                    n.x = i as f32 * 214.;
                    n.y = 0.;
                }
            }
        }
        self.fit = true;
    }
    pub(super) fn palette(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Components").font(heading(14.)));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if tool(ui, "arrange", "", false)
                    .on_hover_text("Arrange nodes in pipeline order")
                    .clicked()
                {
                    self.arrange()
                }
            });
        });
        ui.add_space(5.);
        if tool(ui, "database", "Connect source", false)
            .on_hover_text("Discover PostgreSQL, Odoo RPC or a local backup")
            .clicked()
        {
            self.discovery = Some(discovery::Discovery::new());
            self.linking = None;
        }
        ui.add_space(4.);
        let res = ui.add(
            TextEdit::singleline(&mut self.library_query)
                .id(Id::unique("component-search"))
                .desired_width(f32::INFINITY)
                .margin(Margin {
                    left: 29,
                    top: 6,
                    right: 6,
                    bottom: 6,
                })
                .hint_text("Find a component"),
        );
        glyph(
            ui,
            res.rect.left_center() + vec2(14., 0.),
            14.,
            "search",
            DIM,
        );
        if res.lost_focus() && ui.input(|i| i.key_pressed(Key::Escape)) {
            self.library_query.clear();
        }
        // Some trackpads batch the entire gesture into one frame. Capture the
        // press position before egui clears the drag origin on release.
        let pressed_at = ui.input(|i| {
            i.events.iter().find_map(|event| match event {
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: true,
                    ..
                } => Some(*pos),
                _ => None,
            })
        });
        let query = self.library_query.trim().to_lowercase();
        let mut count = 0;
        let mut current = "";
        for kind in TYPES {
            let (_, name, tint, ..) = spec(kind);
            let group = match kind {
                "csv" => "INPUT",
                "output" => "OUTPUT",
                "module" => "DESTINATION MODEL",
                _ => "TRANSFORM",
            };
            if ![kind, name, group]
                .iter()
                .any(|s| s.to_lowercase().contains(&query))
            {
                continue;
            }
            if current != group {
                ui.add_space(10.);
                caption(ui, group);
                ui.add_space(1.);
                current = group;
            }
            count += 1;
            let exists = matches!(kind, "csv" | "module" | "output")
                && self.job.nodes.iter().any(|n| n.kind == kind);
            let (r, res) = ui.allocate_exact_size(
                vec2(ui.available_width(), 32.),
                if exists {
                    Sense::click()
                } else {
                    Sense::click_and_drag()
                },
            );
            res.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), name));
            let hover = ui
                .ctx()
                .animate_bool_responsive(res.id, res.hovered() || res.has_focus());
            ui.painter()
                .rect_filled(r, 5, PANEL.lerp_to_gamma(LINE, hover * 0.75));
            let center = r.left_center() + vec2(15., 0.);
            ui.painter().rect_filled(
                Rect::from_center_size(center, vec2(24., 24.)),
                5,
                PANEL.lerp_to_gamma(tint, 0.115),
            );
            glyph(ui, center, 16., kind, tint);
            ui.painter().text(
                r.left_center() + vec2(36., 0.),
                Align2::LEFT_CENTER,
                name,
                FontId::proportional(13.),
                TEXT,
            );
            if res.hovered() || res.has_focus() {
                glyph(
                    ui,
                    r.right_center() - vec2(11., 0.),
                    14.,
                    if exists { "chevron-right" } else { "plus" },
                    DIM,
                );
            }
            if !exists
                && res.enabled()
                && pressed_at.is_some_and(|pos| res.interact_rect.contains(pos))
            {
                DragAndDrop::set_payload(ui.ctx(), kind);
            }
            if res
                .on_hover_cursor(if exists {
                    CursorIcon::PointingHand
                } else {
                    CursorIcon::Grab
                })
                .on_hover_text(if exists {
                    "Open the existing component"
                } else {
                    "Click to insert or drag onto the canvas"
                })
                .clicked()
            {
                self.insert(kind, None);
                self.hide_inspector = false;
            }
        }
        if count == 0 {
            ui.add_space(12.);
            ui.colored_label(DIM, "No matching components");
            if button(ui, "Clear search", false).clicked() {
                self.library_query.clear();
            }
        }
        ui.add_space(15.);
        ui.separator();
        ui.add_space(5.);
        ui.label(
            RichText::new(
                "Drag a component to place it, or click to insert it at the selected step.",
            )
            .size(12.)
            .color(DIM),
        );
    }
    pub(super) fn insert_at(&mut self, kind: &str, position: Vec2) {
        self.insert(kind, Some(position));
        self.hide_inspector = false;
    }

    fn detach(&mut self, index: usize, remove: bool) {
        let id = self.job.nodes[index].id;
        self.change();
        self.job.links.retain(|l| l.from != id && l.to != id);
        if remove {
            self.job.nodes.remove(index);
            self.selected = None;
        }
        self.linking = None;
    }
}

fn field(ui: &mut Ui, label: &str, text: &mut String) -> bool {
    caption(ui, label);
    ui.add(
        TextEdit::singleline(text)
            .desired_width(f32::INFINITY)
            .margin(Margin::symmetric(9, 7))
            .align(Align2::LEFT_CENTER),
    )
    .changed()
}

fn section(ui: &mut Ui, title: &str, icon: &str, tint: Color32) {
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(vec2(19., 27.), Sense::hover());
        glyph(ui, r.center(), 17., icon, tint);
        ui.label(RichText::new(title).font(heading(14.)));
    });
}

fn mapping_overview(ui: &mut Ui, n: &Node) {
    let Some(m) = n.mapping.as_ref() else { return };
    ui.add_space(4.);
    caption(ui, "TARGET MODEL");
    ui.add(
        Label::new(
            RichText::new(if n.key.is_empty() {
                "Not configured"
            } else {
                &n.key
            })
            .monospace()
            .color(MINT),
        )
        .truncate(),
    )
    .on_hover_text(&n.key);
    ui.add_space(10.);
    ui.horizontal(|ui| {
        caption(ui, "FIELD MAPPING");
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.colored_label(DIM, format!("{} fields", m.fields.len()));
        });
    });
    ui.add_space(2.);
    if m.fields.is_empty() {
        ui.colored_label(DIM, "Use a standard template or define a custom model.");
    } else {
        for f in m.fields.iter().take(5) {
            let (r, res) = ui.allocate_exact_size(vec2(ui.available_width(), 23.), Sense::hover());
            let a = if f.source.is_empty() {
                "Constant"
            } else {
                &f.source
            };
            let b = if f.target.is_empty() {
                "Unset"
            } else {
                &f.target
            };
            for (x, text, tint) in [(r.left(), a, DIM), (r.center().x + 13., b, TEXT)] {
                let mut job = egui::text::LayoutJob::simple_singleline(
                    text.into(),
                    FontId::monospace(11.5),
                    tint,
                );
                job.wrap = egui::text::TextWrapping::truncate_at_width(r.width() / 2. - 14.);
                let t = ui.painter().layout_job(job);
                ui.painter()
                    .galley(pos2(x, r.center().y - t.size().y * 0.5), t, tint);
            }
            glyph(ui, r.center(), 12., "arrow-right", DIM);
            res.on_hover_text(format!("{} to {}  ·  {}", a, b, f.transform));
        }
        if m.fields.len() > 5 {
            ui.label(
                RichText::new(format!("+ {} more", m.fields.len() - 5))
                    .size(12.)
                    .color(DIM),
            );
        }
    }
}

impl Studio {
    pub(super) fn inspector(&mut self, ui: &mut Ui) {
        section(ui, "Inspector", "settings", DIM);
        ui.add_space(6.);
        let mut name = self.job.name.clone();
        if field(ui, "JOB NAME", &mut name) {
            self.change();
            self.job.name = name;
        }
        ui.label(
            RichText::new(if self.temporary() {
                "Temporary sample"
            } else if self.path.is_none() {
                "Save to set the working folder"
            } else {
                "Paths relative to job folder"
            })
            .size(12.)
            .color(DIM),
        );
        ui.add_space(10.);
        ui.separator();
        ui.add_space(7.);
        let Some(idx) = self.selected_index() else {
            caption(ui, "PIPELINE STEPS");
            ui.add_space(5.);
            for node in &self.job.nodes {
                let (_, name, tint, ..) = spec(&node.kind);
                let (r, res) =
                    ui.allocate_exact_size(vec2(ui.available_width(), 29.), Sense::click());
                if res.hovered() || res.has_focus() {
                    ui.painter().rect_filled(r, 4, RAISED);
                }
                glyph(ui, r.left_center() + vec2(13., 0.), 16., &node.kind, tint);
                ui.painter().text(
                    r.left_center() + vec2(30., 0.),
                    Align2::LEFT_CENTER,
                    name,
                    FontId::proportional(13.),
                    TEXT,
                );
                ui.painter().text(
                    r.right_center() - vec2(6., 0.),
                    Align2::RIGHT_CENTER,
                    format!("#{:02}", node.id),
                    FontId::monospace(11.),
                    DIM,
                );
                if res.on_hover_text("Inspect component").clicked() {
                    self.selected = Some(node.id);
                }
            }
            if self.job.nodes.is_empty() {
                ui.colored_label(DIM, "Select a component to inspect its settings.");
            }
            return;
        };
        let node = &self.job.nodes[idx];
        let id = node.id;
        let (_, name, tint, key, value) = spec(&node.kind);
        section(ui, name, &node.kind, tint);
        ui.add_space(6.);
        if node.kind == "module" {
            mapping_overview(ui, node);
            ui.add_space(9.);
            if tool(ui, "map", "Edit mapping", false)
                .on_hover_text("Or double-click the mapping node")
                .clicked()
            {
                self.edit_mapping(idx)
            }
        } else {
            let mut k = node.key.clone();
            let mut v = node.value.clone();
            let csv = matches!(node.kind.as_str(), "csv" | "lookup");
            let mut edited = field(ui, &key.to_ascii_uppercase(), &mut k);
            if !value.is_empty() {
                ui.add_space(6.);
                edited |= field(ui, &value.to_ascii_uppercase(), &mut v);
            }
            ui.add_space(5.);
            let tip = match node.kind.as_str() {
                "csv" => {
                    "Choose a file inside the job folder. Leave the delimiter blank for comma."
                }
                "output" => "Use a new CSV filename. Existing files are protected.",
                "lookup" => {
                    "Match by the original company_id and reference. Use a CSV with company_id, source_id, external_id. The matched ID replaces this column."
                }
                "filter" => "Only exact matches pass. Other rows count as filtered.",
                "select" => "Separate column names with commas. Order is preserved.",
                "required" => "A blank value stops the job before publishing.",
                _ => "Choose an existing field and a distinct new name.",
            };
            ui.label(RichText::new(tip).color(DIM).size(12.));
            if edited {
                self.change();
                self.job.nodes[idx].key = k;
                self.job.nodes[idx].value = v;
            }
            if csv {
                ui.add_space(6.);
                if tool(ui, "folder", "Choose CSV", false).clicked() {
                    self.choose_csv(idx)
                }
            }
        }
        ui.add_space(14.);
        ui.separator();
        ui.add_space(8.);
        match validate(&self.job) {
            Ok(_) => ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(16., 20.), Sense::hover());
                glyph(ui, r.center(), 15., "check-circle", SUCCESS);
                ui.label(
                    RichText::new("Pipeline connected")
                        .size(12.5)
                        .color(SUCCESS),
                );
            }),
            Err(e) => ui.horizontal(|ui| {
                ui.colored_label(GOLD, e);
            }),
        };
        ui.add_space(6.);
        ui.horizontal_wrapped(|ui| {
            let linked = self.job.links.iter().any(|l| l.from == id || l.to == id);
            if control(
                ui,
                "unlink",
                "Disconnect",
                "Remove links touching this component",
                linked,
            ) {
                self.detach(idx, false);
            }
            if tool(ui, "trash", "Remove", false)
                .on_hover_text("Remove component and its links")
                .clicked()
            {
                self.detach(idx, true)
            }
        });
    }

    pub(super) fn footer(&mut self, ui: &mut Ui) {
        let secs = self.elapsed.as_secs_f64();
        let running = self.task.is_some();
        let measured = secs > 0.;
        let speed = if measured {
            self.stats.read as f64 / secs
        } else {
            0.
        };
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 57.), Sense::hover());
        let p = ui.painter();
        let col = r.width() / 5.;
        for (i, (name, label, value, tint)) in [
            ("csv", "Rows read", num(self.stats.read), BLUE),
            ("filter", "Filtered", num(self.stats.filtered), LILAC),
            (
                "output",
                if self.mode != Mode::Export {
                    "Candidates"
                } else {
                    "Rows written"
                },
                num(self.stats.written),
                SUCCESS,
            ),
            ("speed", "Rows / sec", num(speed as u64), MINT),
            ("time", "Elapsed", format!("{secs:.2} s"), GOLD),
        ]
        .into_iter()
        .enumerate()
        {
            let a = r.min + vec2(col * i as f32, 0.);
            if i > 0 {
                p.line_segment([a + vec2(0., 7.), a + vec2(0., 50.)], Stroke::new(1., LINE));
            }
            glyph(ui, a + vec2(23., 17.), 14., name, tint);
            p.text(
                a + vec2(37., 17.),
                Align2::LEFT_CENTER,
                label,
                heading(12.),
                DIM,
            );
            p.text(
                a + vec2(16., 39.),
                Align2::LEFT_CENTER,
                if measured { &value } else { "—" },
                heading(17.),
                if measured { TEXT } else { DIM },
            );
        }
        let sense = if self.report.is_some() {
            Sense::click()
        } else {
            Sense::hover()
        };
        let (r, res) = ui.allocate_exact_size(vec2(ui.available_width(), 28.), sense);
        let (icon, tint) = if self.error {
            ("alert", DANGER)
        } else if running {
            ("play", MINT)
        } else if measured {
            ("check-circle", SUCCESS)
        } else {
            ("dot", BLUE)
        };
        let p = ui.painter_at(r);
        p.rect_filled(r, 0., SUBTLE);
        p.line_segment([r.left_top(), r.right_top()], Stroke::new(1., LINE));
        glyph(ui, r.left_center() + vec2(23., 0.), 14., icon, tint);
        p.with_clip_rect(Rect::from_min_max(r.min, r.max - vec2(150., 0.)))
            .text(
                r.left_center() + vec2(37., 0.),
                Align2::LEFT_CENTER,
                &self.status,
                FontId::proportional(12.),
                if self.error { DANGER } else { TEXT },
            );
        if self.report.is_some() && res.clicked() {
            self.panel = Some(review::PanelKind::Quality);
        }
        res.on_hover_text(&self.status);
        p.text(
            r.right_center() - vec2(14., 0.),
            Align2::RIGHT_CENTER,
            if self.mode == Mode::Audit {
                "Local  /  Quality audit"
            } else if self.mode == Mode::Validate {
                "Local  /  Validation"
            } else {
                "Local  /  CSV export"
            },
            FontId::proportional(11.5),
            DIM,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn render(
        studio: &mut Studio,
        ctx: &Context,
        size: Vec2,
        events: Vec<Event>,
    ) -> HashMap<String, Rect> {
        let screen = Rect::from_min_size(Pos2::ZERO, size);
        let output = ctx.run_ui(
            RawInput {
                screen_rect: Some(screen),
                events,
                ..Default::default()
            },
            |ui| studio.workspace(ui),
        );
        let labels = output
            .shapes
            .iter()
            .filter_map(|shape| {
                if let Shape::Text(t) = &shape.shape {
                    Some((
                        t.galley.text().to_owned(),
                        Rect::from_min_size(t.pos, t.galley.size()),
                    ))
                } else {
                    None
                }
            })
            .collect();
        output.drop_without_applying_deltas();
        labels
    }

    #[test]
    fn open_path_uses_the_modifiers_on_the_key_event() {
        let mut studio = Studio::new();
        let ctx = Context::default();
        render(
            &mut studio,
            &ctx,
            vec2(1360., 825.),
            vec![Event::Key {
                key: Key::O,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::COMMAND | Modifiers::SHIFT,
            }],
        );
        assert_eq!(studio.open_path.as_deref(), Some(""));
        assert!(studio.task.is_none());
    }

    #[test]
    fn workspace_controls_fit_standard_and_compact_windows() {
        let mut studio = Studio::new();
        let ctx = Context::default();
        theme(&ctx);
        for size in [vec2(1040., 660.), vec2(1360., 825.), vec2(1920., 1080.)] {
            let screen = Rect::from_min_size(Pos2::ZERO, size);
            render(&mut studio, &ctx, size, vec![]);
            let labels = render(&mut studio, &ctx, size, vec![]);
            for label in [
                "Validate",
                "Run job",
                "Edit mapping",
                "Connect source",
                "Rows read",
                "Elapsed",
                "Temporary sample",
                "Inspector",
                "Components",
            ] {
                assert!(
                    screen.contains_rect(labels[label]),
                    "{label} clipped at {size:?}"
                );
            }
            assert!(labels["Validate"].right() < labels["Run job"].left());
            assert!(
                labels["Remove"].left() > labels["Disconnect"].right()
                    || labels["Remove"].top() > labels["Disconnect"].bottom()
            );
        }
    }

    #[test]
    fn drag_from_library_inserts_at_pointer_and_undo_restores_graph() {
        for frames in [1, 2, 4] {
            let mut studio = Studio::new();
            let ctx = Context::default();
            theme(&ctx);
            let size = vec2(1360., 825.);
            render(&mut studio, &ctx, size, vec![]);
            let labels = render(&mut studio, &ctx, size, vec![]);
            let from = labels["Require value"].center();
            let to = pos2(566., 188.);
            let press = |pos, pressed| Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            let mut frame = |events| render(&mut studio, &ctx, size, events);
            frame(vec![Event::PointerMoved(from)]);
            if frames == 1 {
                frame(vec![
                    press(from, true),
                    Event::PointerMoved(to),
                    press(to, false),
                ]);
            } else {
                frame(vec![press(from, true)]);
                if frames == 4 {
                    frame(vec![Event::PointerMoved(from + vec2(16., 0.))]);
                    frame(vec![Event::PointerMoved(to)]);
                }
                frame(vec![Event::PointerMoved(to), press(to, false)]);
            }
            let labels = frame(vec![]);
            assert_eq!(studio.job.nodes.len(), 5, "frames = {frames}");
            for (n, original) in studio.job.nodes.iter().zip(sample().nodes) {
                assert_eq!((n.x, n.y), (original.x, original.y));
            }
            assert_eq!(studio.job.links.len(), 4);
            assert_eq!(studio.job.nodes.last().unwrap().kind, "required");
            assert!(labels["Set properties"].center().distance(to) < 75.);
            studio.history(true);
            assert_eq!(studio.job.links, sample().links);
            assert_eq!(studio.job.nodes.len(), 4);
        }
    }

    #[test]
    fn escape_cancels_a_drag_and_an_ordinary_click_inserts_once() {
        let mut studio = Studio::new();
        let ctx = Context::default();
        theme(&ctx);
        let size = vec2(1360., 825.);
        let mut frame = |events| render(&mut studio, &ctx, size, events);
        frame(vec![]);
        let from = frame(vec![])["Require value"].center();
        let to = pos2(566., 188.);
        let press = |pos, pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        frame(vec![Event::PointerMoved(from), press(from, true)]);
        frame(vec![
            Event::PointerMoved(to),
            Event::Key {
                key: Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            },
        ]);
        frame(vec![press(to, false)]);
        assert_eq!(studio.job.nodes.len(), 4);
        render(
            &mut studio,
            &ctx,
            size,
            vec![Event::PointerMoved(from), press(from, true)],
        );
        render(&mut studio, &ctx, size, vec![press(from, false)]);
        assert_eq!(studio.job.nodes.len(), 5);
        assert_eq!(studio.job.links.len(), 4);
    }
}
