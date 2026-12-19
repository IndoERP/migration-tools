use super::*;
use crate::activity::shine;

const DELIVERY: [(&str, &str); 6] = [
    ("database", "Extract"),
    ("map", "Map fields"),
    ("filter", "Rules"),
    ("shield", "Local QA"),
    ("cloud", "Apply"),
    ("check-circle", "Reconcile"),
];
const OPENING: [(&str, &str); 4] = [
    ("database", "Ledger"),
    ("layers", "Stock"),
    ("table", "Orders"),
    ("output", "Publish files"),
];
const REVIEW: [(&str, &str); 4] = [
    ("archive", "Source evidence"),
    ("filter", "Business rules"),
    ("map", "Replay mapping"),
    ("check-circle", "Compare output"),
];
const REHEARSAL: [(&str, &str); 6] = [
    ("archive", "Selection"),
    ("database", "Live source"),
    ("filter", "Target rules"),
    ("layers", "Local copy"),
    ("shield", "Run QA"),
    ("check-circle", "Reconcile"),
];
const LIVE: [(&str, &str); 6] = [
    REHEARSAL[0],
    REHEARSAL[1],
    REHEARSAL[2],
    ("archive", "Backup"),
    ("cloud", "Destination"),
    REHEARSAL[5],
];

const CHECK_KEYS: [(&str, Key, &str); 3] = [
    ("ledger", Key::J, "Ctrl/Cmd+Shift+J"),
    ("approvals", Key::U, "Ctrl/Cmd+Shift+U"),
    ("qa", Key::E, "Ctrl/Cmd+Shift+E"),
];

fn check_shortcut(ui: &mut Ui, enabled: &[String]) -> Option<&'static str> {
    if !ui.is_enabled() || ui.ctx().egui_wants_keyboard_input() {
        return None;
    }
    CHECK_KEYS.into_iter().find_map(|(key, letter, _)| {
        (enabled.iter().any(|k| k == key)
            && ui.input_mut(|i| i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, letter)))
        .then_some(key)
    })
}

// Run one packet at a time so peak memory is bounded by the largest input.
// Never include private filenames or a successful batch count on failure.
fn check_reports(paths: &[PathBuf], live: &Live, stop: &AtomicBool) -> Result<String, String> {
    if paths.is_empty() {
        return Err("Choose at least one saved check.".into());
    }
    let mut lines = Vec::new();
    for (index, path) in paths.iter().enumerate() {
        if stop.load(Ordering::Relaxed) {
            return Err("Check stopped.".into());
        }
        lock(live).checking = Some((index + 1, paths.len()));
        let result = erp_migration_connectors::report::check_file(path)
            .map_err(|error| format!("Check {} of {} stopped · {error}", index + 1, paths.len()))?;
        if stop.load(Ordering::Relaxed) {
            return Err("Check stopped.".into());
        }
        if paths.len() == 1 {
            return Ok(result);
        }
        lines.push(format!("{:02}    {result}", index + 1));
    }
    Ok(format!(
        "{} checks completed · No ERP requests\n{}",
        lines.len(),
        lines.join("\n")
    ))
}

fn business_results(ui: &mut Ui, m: &Meter) {
    if m.domains.is_empty() {
        return;
    }
    ui.add_space(6.);
    caption(
        ui,
        if m.online == Some("mail") {
            "SOURCE METADATA"
        } else if m.online == Some("qa") {
            "RECONCILIATION QA   /   READ ONLY"
        } else if m.online.is_some() {
            "LIVE READ-BACK"
        } else {
            "ARCHIVE CHECKS   /   HISTORICAL EVIDENCE"
        },
    );
    ui.add_space(4.);
    let capacity = (ui.available_width() / 238.).floor().clamp(1., 4.) as usize;
    let rows = m.domains.len().div_ceil(capacity);
    for group in m.domains.chunks(m.domains.len().div_ceil(rows)) {
        let with_mail = group.iter().any(|r| r.inbox.is_some());
        ui.columns(group.len(), |cells| {
            for (cell, r) in cells.iter_mut().zip(group) {
                let label = domains::ONLINE
                    .iter()
                    .filter(|_| m.online.is_some())
                    .chain(domains::CHECKS.iter())
                    .find(|(key, _)| *key == r.domain)
                    .unwrap()
                    .1;
                let tint = if r.exceptions > 0 { GOLD } else { SUCCESS };
                frame().corner_radius(8).show(cell, |ui| {
                    ui.set_width(ui.available_width());
                    if with_mail {
                        ui.set_min_height(55.);
                    }
                    ui.horizontal_wrapped(|ui| {
                        icon_tile(
                            ui,
                            if r.exceptions > 0 {
                                "alert"
                            } else {
                                "check-circle"
                            },
                            tint,
                        );
                        ui.vertical(|ui| {
                            ui.label(RichText::new(label).font(heading(14.)));
                            ui.colored_label(DIM, format!("{} checked", num(r.processed)));
                        });
                        if r.exceptions > 0 {
                            badge(ui, &format!("{} differ", num(r.exceptions)), tint);
                        }
                    });
                    if let (Some(a), Some(b)) = (r.inbox, r.outbox) {
                        ui.small(format!("Inbox {}   ·   Outbox {}", num(a), num(b)));
                    }
                });
            }
        });
    }
    for r in &m.domains {
        if let (Some(readiness), Some(candidates)) = (&r.readiness, r.candidates) {
            ui.add_space(8.);
            caption(ui, "REQUESTER ACCESS");
            ui.horizontal_wrapped(|ui| {
                if readiness.is_empty() {
                    ui.label("No requester access issues reported.");
                }
                for (key, count) in readiness {
                    if let Some(label) = domains::readiness_label(key) {
                        ui.colored_label(GOLD, num(*count));
                        ui.label(label);
                        ui.add_space(8.);
                    }
                }
            });
            ui.small("Access counts can overlap reviewer differences. Each count represents assignments.");
            ui.label(format!(
                "Reviewer changes to check in QA   ·   {}",
                num(candidates)
            ));
        }
        if let Some(a) = &r.attribution {
            ui.add_space(8.);
            caption(ui, "HISTORICAL ACTIVITY");
            ui.label(format!("{} components   ·   {} affect gross activity only   ·   {} affect closing balances",
                num(a.components), num(a.gross_only), num(a.net)));
            if a.unexplained_accounts == 0 && a.unexplained_partner_accounts == 0 {
                ui.small(
                    "Historical activity explains the differences. Book balances remain unchanged.",
                );
            } else {
                ui.colored_label(
                    GOLD,
                    format!(
                        "Outside the historical comparison   ·   {} account groups   ·   {} partner groups",
                        num(a.unexplained_accounts),
                        num(a.unexplained_partner_accounts)
                    ),
                );
            }
        }
        if !r.evidence.is_empty() {
            ui.add_space(8.);
            caption(ui, "SUPPORTING EVIDENCE");
            for &(title, fields) in domains::evidence_groups(&r.domain) {
                if !fields.iter().any(|(k, _)| r.evidence.contains_key(*k)) {
                    continue;
                }
                frame()
                    .corner_radius(6)
                    .inner_margin(Margin::symmetric(12, 7))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(title).strong());
                            for &(key, label) in fields {
                                if let Some(count) = r.evidence.get(key) {
                                    ui.separator();
                                    ui.horizontal(|ui| {
                                        ui.colored_label(MINT, num(*count));
                                        ui.label(label);
                                    });
                                }
                            }
                        });
                    });
            }
            ui.small("Counts reflect visible records only. They may overlap and do not authorize changes.");
        }
        if r.reasons.is_empty() {
            continue;
        }
        ui.add_space(9.);
        caption(
            ui,
            match r.domain.as_str() {
                "approvals" => "REVIEWER DIFFERENCES",
                "ledger" => "DIFFERENCES BY REPORT",
                _ => "UNRESOLVED DIFFERENCES",
            },
        );
        ui.add_space(4.);
        let mut reasons = r.reasons.iter().collect::<Vec<_>>();
        reasons.sort_by_key(|(_, count)| std::cmp::Reverse(**count));
        let cols =
            ((ui.available_width() / 240.).floor().clamp(1., 4.) as usize).min(reasons.len());
        for row in reasons.chunks(cols) {
            ui.columns(cols, |columns| {
                for (column, &(key, count)) in columns.iter_mut().zip(row) {
                    let Some(label) = domains::reason_label(&r.domain, key) else {
                        continue;
                    };
                    frame()
                        .corner_radius(6)
                        .inner_margin(Margin::symmetric(12, 8))
                        .show(column, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(num(*count)).font(heading(17.)).color(GOLD));
                                ui.label(label);
                            });
                        });
                }
            });
        }
    }
}

fn review_summary(ui: &mut Ui, m: &Meter) {
    let totals = m.totals();
    ui.columns(4, |columns| {
        for (column, (name, value, tint)) in columns.iter_mut().zip([
            ("MATCHED", totals.matched, SUCCESS),
            (
                "STOPPED",
                totals.stopped,
                if totals.stopped > 0 { GOLD } else { DIM },
            ),
            ("SELECTED ROWS", totals.accepted, MINT),
            ("FILTERED ROWS", totals.held, TEXT),
        ]) {
            frame().corner_radius(8).show(column, |ui| {
                ui.set_width(ui.available_width());
                caption(ui, name);
                ui.add_space(4.);
                ui.label(RichText::new(num(value)).font(heading(23.)).color(tint));
            });
        }
    });
}

fn track(ui: &mut Ui, m: &Meter, archive: bool) {
    if m.scope > 1 && m.elapsed.is_some() {
        review_summary(ui, m);
        return;
    }
    let labels = if m.operator.is_some_and(Operation::live) {
        &LIVE[..]
    } else if m.operator.is_some() {
        &REHEARSAL[..]
    } else if m.opening {
        &OPENING[..]
    } else if archive {
        &REVIEW[..]
    } else {
        &DELIVERY[..]
    };
    let gap = 16.;
    let width = ((ui.available_width() + gap) / labels.len() as f32 - gap).max(130.);
    let (area, _) = ui.allocate_exact_size(
        vec2((width + gap) * labels.len() as f32 - gap, 114.),
        Sense::hover(),
    );
    let p = ui.painter();
    for (i, &(icon, name)) in labels.iter().enumerate() {
        let point = area.min + vec2(i as f32 * (width + gap), 0.);
        let rect = Rect::from_min_size(point, vec2(width, 114.));
        let x = &m.metrics[i];
        let running = m.active == Some(i);
        let elapsed = x.elapsed.or_else(|| x.since.map(|s| s.elapsed()));
        let tint = if x.failed {
            DANGER
        } else if running {
            MINT
        } else if x.elapsed.is_some() {
            SUCCESS
        } else {
            DIM
        };
        if i > 0 {
            let end = rect.left_center();
            p.line_segment([end - vec2(gap, 0.), end], Stroke::new(1.5, LINE));
            if running {
                shine(
                    p,
                    end - vec2(gap, 0.),
                    end,
                    tint,
                    (ui.input(|i| i.time) as f32 * 1.65).fract(),
                );
            }
        }
        p.rect_filled(
            rect,
            8,
            if running {
                PANEL.lerp_to_gamma(MINT, 0.08)
            } else {
                PANEL
            },
        );
        p.rect_stroke(
            rect,
            8,
            Stroke::new(1., if running || x.failed { tint } else { LINE }),
            StrokeKind::Inside,
        );
        glyph(ui, point + vec2(19., 21.), 15., icon, tint);
        p.text(
            point + vec2(34., 21.),
            Align2::LEFT_CENTER,
            name,
            heading(13.),
            tint,
        );
        let value = if m.operator == Some(Operation::Rehearse)
            && elapsed.is_some()
            && i == 3
            && x.count > 0
        {
            format!("{:.1} MiB", x.count as f64 / 1_048_576.)
        } else if m.operator.is_some() && x.count == 0 && elapsed.is_some() {
            if x.failed {
                "Stopped"
            } else if running {
                "Checking"
            } else {
                "Verified"
            }
            .to_owned()
        } else if archive && !m.opening && i == 0 && elapsed.is_some() {
            if x.failed {
                "Stopped"
            } else if running {
                "Checking"
            } else {
                "Verified"
            }
            .to_string()
        } else if elapsed.is_none() {
            "—".to_string()
        } else {
            num(x.count)
        };
        p.text(
            point + vec2(13., 52.),
            Align2::LEFT_CENTER,
            &value,
            heading(if value.len() > 9 { 16. } else { 23. }),
            TEXT,
        );
        let caption = match elapsed {
            None if archive && !m.opening && i == 1 && m.metrics[2].since.is_some() => {
                "Not applicable".into()
            }
            None => "Waiting".into(),
            Some(d) if d.is_zero() => "Saved receipt".to_string(),
            Some(d) => {
                let state = if x.failed {
                    "Stopped"
                } else if running {
                    "Running"
                } else {
                    "Done"
                };
                if d.as_secs_f32() < 1. {
                    format!("{state}   ·   {} ms", d.as_millis().max(1))
                } else {
                    format!("{state}   ·   {:.1} s", d.as_secs_f32())
                }
            }
        };
        p.text(
            point + vec2(13., 80.),
            Align2::LEFT_CENTER,
            caption,
            FontId::proportional(11.5),
            tint,
        );
        let start = point + vec2(13., 99.);
        let end = start + vec2(width - 26., 0.);
        p.line_segment([start, end], Stroke::new(2., LINE));
        if let Some(d) = elapsed {
            let f = if x.elapsed.is_some() && !x.failed {
                1.
            } else if x.total > 0 {
                (x.count as f32 / x.total as f32).min(1.)
            } else {
                0.
            };
            if f > 0. {
                p.line_segment([start, start.lerp(end, f)], Stroke::new(2., tint));
            }
            if running {
                shine(p, start, end, tint, (d.as_secs_f32() * 0.9).fract());
            }
        }
    }
}

#[derive(Default)]
pub(super) struct ReportList {
    query: String,
    filter: usize,
    group_by: usize,
    pager: table::Pager,
}
impl ReportList {
    fn group(&self, item: &Report) -> &'static str {
        match self.group_by {
            1 => {
                if item.reason.is_some() {
                    "Stopped"
                } else {
                    "Matched"
                }
            }
            2 => item.reason.unwrap_or("Matched"),
            _ => "",
        }
    }
    fn visible<'a>(&self, titles: &[String], items: &'a [Report]) -> Vec<&'a Report> {
        let query = self.query.trim().to_lowercase();
        let mut ordered: Vec<_> = items
            .iter()
            .filter(|item| {
                let include = match self.filter {
                    1 => item.reason.is_none(),
                    2 => item.reason.is_some(),
                    3 => item.held > 0,
                    _ => true,
                };
                include
                    && (query.is_empty()
                        || titles[item.index].to_lowercase().contains(&query)
                        || format!("{:02}", item.index + 1) == query
                        || item
                            .reason
                            .unwrap_or("Matched")
                            .to_lowercase()
                            .contains(&query))
            })
            .collect();
        ordered.sort_by_key(|s| (s.reason.is_none(), self.group(s)));
        ordered
    }
}

fn reports(ui: &mut Ui, setup: &Setup, m: &Meter, list: &mut ReportList) {
    let totals = m.totals();
    frame().corner_radius(8).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            caption(ui, "WORKFLOW CHECKS");
            ui.label(format!("{} / {}", m.reports.len(), m.scope));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some(elapsed) = m.elapsed {
                    ui.colored_label(
                        DIM,
                        format!(
                            "{} rows read    ·    {:.2} s",
                            num(totals.accepted + totals.held),
                            elapsed.as_secs_f64()
                        ),
                    )
                } else {
                    ui.colored_label(
                        DIM,
                        format!(
                            "{} stopped    ·    {} selected    ·    {} filtered",
                            totals.stopped,
                            num(totals.accepted),
                            num(totals.held)
                        ),
                    )
                }
            });
        });
        ui.add_space(4.);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.;
            let search = ui
                .add(
                    TextEdit::singleline(&mut list.query)
                        .margin(6.)
                        .hint_text("Find workflow or result")
                        .desired_width((ui.available_width() - 410.).max(150.)),
                )
                .changed();
            let filter = table::select(
                ui,
                "outcome",
                &mut list.filter,
                &["All results", "Matched", "Stopped", "With filtered rows"],
                155.,
            );
            let group = table::select(
                ui,
                "group",
                &mut list.group_by,
                &["No grouping", "By result", "By reason"],
                130.,
            );
            if group || filter || search {
                list.pager.reset();
            }
            if button(ui, "Reset", false).clicked() {
                *list = ReportList::default();
            }
        });
        let ordered = list.visible(&setup.titles, &m.reports);
        if list.filter != 0 || !list.query.trim().is_empty() {
            ui.colored_label(
                MINT,
                format!(
                    "{} matching workflows    ·    {} selected    ·    {} filtered",
                    ordered.len(),
                    num(ordered.iter().map(|s| s.accepted).sum()),
                    num(ordered.iter().map(|s| s.held).sum())
                ),
            );
        }
        let range = list.pager.range(ui, ordered.len());
        let mut counts = std::collections::BTreeMap::new();
        if list.group_by != 0 {
            for item in &ordered {
                *counts.entry(list.group(item)).or_insert(0) += 1;
            }
        }
        let w = ui.available_width() - 12.;
        let result = (w * 0.22).max(176.);
        let number = (w * 0.12).max(86.);
        let name = w - result - number * 2.;
        let mut last = "";
        let mut draw = |ui: &mut Ui, row: usize, entry: Option<&Report>| {
            if let Some(item) = entry {
                let group = list.group(item);
                if group != last {
                    table::group(ui, group, counts[group]);
                    last = group;
                }
            }
            let (rect, response) = ui.allocate_exact_size(vec2(w, 27.), Sense::hover());
            if !ui.is_rect_visible(rect) {
                return;
            }
            let p = ui.painter();
            if response.hovered() || row % 2 == 1 {
                p.rect_filled(rect, 4, if response.hovered() { LINE } else { BG });
            }
            let text = |x: f32, align: Align2, label: &str, tint: Color32| {
                p.text(
                    rect.left_center() + vec2(x, 0.),
                    align,
                    label,
                    if row == 0 {
                        heading(10.5)
                    } else {
                        FontId::proportional(13.)
                    },
                    tint,
                );
            };
            let left = Align2::LEFT_CENTER;
            let right = Align2::RIGHT_CENTER;
            let col1 = name + number - 20.;
            let col2 = col1 + number;
            if let Some(item) = entry {
                let title = &setup.titles[item.index];
                let badge = if item.reason.is_some() { GOLD } else { SUCCESS };
                text(8., left, &format!("{:02}", item.index + 1), DIM);
                let cell =
                    Rect::from_min_size(rect.min + vec2(42., 0.), vec2(name - 44., rect.height()));
                p.with_clip_rect(cell.intersect(ui.clip_rect())).text(
                    cell.left_center(),
                    left,
                    title,
                    FontId::proportional(13.),
                    TEXT,
                );
                text(col1, right, &num(item.accepted), TEXT);
                text(col2, right, &num(item.held), DIM);
                text(
                    w - result + 8.,
                    left,
                    item.reason.unwrap_or("Matched"),
                    badge,
                );
                response.on_hover_text(title);
            } else {
                text(8., left, "SAVED WORKFLOW", DIM);
                text(col1, right, "SELECTED", DIM);
                text(col2, right, "FILTERED", DIM);
                text(w - result + 8., left, "RESULT", DIM);
            }
        };
        draw(ui, 0, None);
        if ordered.is_empty() {
            ui.colored_label(DIM, "No workflow checks match these filters.");
        }
        ScrollArea::vertical()
            .id_salt((
                "results",
                range.start,
                list.filter,
                list.group_by,
                &list.query,
            ))
            .max_height((ui.ctx().content_rect().height() - 528.).max(144.))
            .auto_shrink([false, true])
            .show(ui, |ui| {
                for (row, &item) in ordered[range].iter().enumerate() {
                    draw(ui, row + 1, Some(item));
                }
            });
    });
}

fn action_row(ui: &mut Ui, name: &str, icon: &str, color: Color32, buttons: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(
            vec2(124., 32.),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.set_min_width(124.);
                icon_tile(ui, icon, color);
                ui.add_space(3.);
                ui.label(RichText::new(name).font(heading(13.5)));
            },
        );
        ui.horizontal_wrapped(buttons);
    });
}

fn source_results(ui: &mut Ui, source: SourceSummary) {
    frame().corner_radius(9).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            icon_tile(ui, "check-circle", SUCCESS);
            ui.add_space(3.);
            ui.label(RichText::new("Source verified").font(heading(16.)));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                badge(ui, "Read only", BLUE);
                ui.colored_label(DIM, "Project scope");
            });
        });
        ui.add_space(10.);
        let mut fields = vec![("Models",source.models,TEXT), ("Records",source.records,TEXT)];
        if let Some([entered, changed, missing])=source.changes {
            fields.extend([
                ("Newly visible", entered, SUCCESS),
                ("Changed", changed, BLUE),
                ("No longer visible", missing, if missing>0 {GOLD} else {TEXT}),
            ]);
        }
        egui::Frame::NONE.fill(SUBTLE).inner_margin(Margin::symmetric(4,12)).corner_radius(6).show(ui,|ui|{
            ui.set_width(ui.available_width());
            counters(ui,&fields);
        });
        ui.add_space(5.);
        ui.colored_label(DIM, match source.changes {
            None => "Initial baseline saved. Run again to compare changes.",
            Some([_,_,n]) if n>0 => "Compared with the previous snapshot. A record may leave the visible scope without being deleted.",
            Some(_) => "Compared with the previous source snapshot.",
        });
    });
}

fn target(ui: &mut Ui, label: &str, endpoint: &erp_migration_connectors::delivery::Endpoint) {
    caption(ui, label);
    ui.label(format!(
        "{}    ·    {}    ·    Company {}",
        endpoint.url, endpoint.database, endpoint.company
    ));
}
impl Delivery {
    fn destination_controls(
        &mut self,
        ui: &mut Ui,
        name: &str,
        enabled: bool,
    ) -> Option<Operation> {
        let setup = self.setup.as_ref()?;
        let enabled =
            enabled && !self.running() && self.confirm_operator != Some(Operation::Rehearse);
        let writable = setup
            .verifier
            .as_ref()
            .is_none_or(|v| v.can_apply(setup.index));
        let confirming = writable && self.confirm_operator == Some(Operation::Apply);
        let shortcut = |ui: &mut Ui, key| {
            ui.is_enabled()
                && ui.input_mut(|i| i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, key))
        };
        let mut run = None;
        let panel = frame().corner_radius(8).stroke(Stroke::new(1., if confirming { GOLD } else { LINE })).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let live = writable && !self.apply_started;
            let tint = if live { GOLD } else { BLUE };
            let width = ui.available_width();
            let stacked = confirming || width < 740.;
            let mut buttons = |ui: &mut Ui| {
                ui.add_enabled_ui(enabled, |ui| ui.horizontal_wrapped(|ui| {
                if confirming {
                    if tool(ui, "cloud", "Confirm live write", true)
                        .on_hover_text("Confirm live write (Ctrl/Cmd+Shift+Enter)").clicked() || shortcut(ui, Key::Enter) {
                        run = Some(Operation::Apply);
                    }
                    if button(ui, "Cancel", false).clicked() {
                        self.confirm_operator = None;
                        run = None;
                    }
                } else {
                    if tool(ui, "check-circle", "Verify destination", false)
                        .on_hover_text("Read only (Ctrl/Cmd+Shift+Y)").clicked() || shortcut(ui, Key::Y) {
                        run = Some(Operation::Verify);
                    }
                    if writable && !self.apply_started && (tool(ui, "cloud", "Review live write", false)
                        .on_hover_text("Review destination and workflow (Ctrl/Cmd+Shift+A)").clicked() || shortcut(ui, Key::A)) {
                        self.confirm_operator = Some(Operation::Apply);
                    }
                }
            }));
            };
            let workflow = format!("Workflow {:02}   ·   {}",setup.index+1,setup.titles[setup.index]);
            ui.horizontal(|ui|{
                icon_tile(ui,"database",tint);
                ui.add_space(3.);
                ui.vertical(|ui|{
                    let reserved = if stacked {0.} else if live {355.} else {175.};
                    ui.set_width((ui.available_width()-reserved).max(220.));
                    caption(ui,"DESTINATION");
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(name).font(heading(16.)));
                        badge(ui, if live {"Live destination"} else {"Read only"}, tint);
                    });
                    let detail = RichText::new(&workflow).color(DIM);
                    if confirming {
                        ui.add(Label::new(detail).wrap());
                    } else {
                        ui.add(Label::new(detail).truncate()).on_hover_text(&workflow);
                    }
                });
                if !stacked {
                    ui.with_layout(Layout::right_to_left(Align::Center),|ui|{
                        ui.horizontal(|ui| buttons(ui));
                    });
                }
            });
            if stacked {
                if confirming {
                    ui.add_space(5.);
                    ui.colored_label(GOLD,"Confirm a live write for this workflow. The operator must validate the matching QA receipt before applying changes.");
                }
                ui.add_space(6.);
                buttons(ui);
            }
        });
        if !confirming && self.confirm_operator == Some(Operation::Apply) {
            panel.response.scroll_to_me(Some(Align::Center));
        }
        run
    }

    fn primary_checks(&mut self, ui: &mut Ui, index: usize) {
        if tool(
            ui,
            "play",
            &format!("Check workflow {:02}", index + 1),
            true,
        )
        .clicked()
        {
            self.start(Action::Review(false));
        }
        if tool(ui, "layers", "Check all", false)
            .on_hover_text(
                "Review every workflow and registered archive check offline (Ctrl/Cmd+B)",
            )
            .clicked()
            || ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::B))
        {
            self.start(Action::Review(true));
        }
    }

    fn offline_checks(&mut self, ui: &mut Ui, verifier: &reviewer::Reviewer, file: &Path) {
        if !verifier.domain_checks.is_empty()
            && tool(ui, "archive", "Archive checks", false)
                .on_hover_text("Check historical evidence and rehearse recovery offline.")
                .clicked()
        {
            let verifier = verifier.clone();
            self.spawn(None, move |meter, stop| {
                Ok((verifier.archives(meter, stop)?, None))
            });
        }
        if verifier.domain_checks.iter().any(|key| key == "recovery")
            && tool(ui, "undo", "Recovery plan", false)
                .on_hover_text("Count unfinished files and tickets without transferring data.")
                .clicked()
        {
            let verifier = verifier.clone();
            self.spawn(None, move |_, _| Ok((verifier.recovery()?, None)));
        }
        if verifier.service_checks
            && (tool(ui, "clock", "Service history", false)
                .on_hover_text("Verify ticket and service hour evidence offline (Ctrl/Cmd+Shift+H)")
                .clicked()
                || ui.input_mut(|i| i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::H)))
        {
            let file = file.to_owned();
            self.spawn(None, move |_, _| {
                let verifier = reviewer::Reviewer::load(&file).ok_or("No registered verifier.")?;
                Ok((verifier.service()?, None))
            });
        }
        if tool(ui, "audit", "Migration status", false)
            .on_hover_text("Read the saved migration checkpoint without opening an ERP connection.")
            .clicked()
        {
            let file = file.to_owned();
            self.spawn(None, move |_, _| {
                let verifier = reviewer::Reviewer::load(&file).ok_or("No registered verifier.")?;
                Ok((verifier.status()?, None))
            });
        }
    }
    fn live_checks(&mut self, ui: &mut Ui, verifier: &reviewer::Reviewer, file: &Path) {
        if verifier.source_changes
                    && tool(ui, "database", "Check source changes", false)
                        .on_hover_text(
                            "Read the live source for the whole project and compare with the last local baseline. No ERP writes.",
                        )
                        .clicked()
                {
                    let verifier = verifier.clone();
                    let file = file.to_owned();
                    self.spawn(None, move |meter, stop| {
                        lock(meter).source_check = Some(SourceProgress::default());
                        Ok((verifier.source_window(&file, meter, stop)?, None))
                    });
                }
        if verifier.source_changes && verifier.operational_delta && tool(ui,"link","Review dependencies",false)
                .on_hover_text("Read project, sales and support dependencies for the last source capture. No writes.")
                .clicked() {
            let verifier=verifier.clone();
            self.spawn(None,move |meter,_|Ok((verifier.dependencies(meter)?,None)));
        }
        if !verifier.destination_checks.is_empty() {
            let mut selected = None;
            menu_tool(ui, "pulse", "Live checks", |ui| {
                for (key, label) in domains::ONLINE {
                    if !verifier.destination_checks.iter().any(|id| id == key) {
                        continue;
                    }
                    let (action, hint) = if key == "qa" {
                        (
                            "Run reconciliation QA".to_owned(),
                            "Compare ledger and approval records in a local QA copy. No delivery or changes to the source or destination.",
                        )
                    } else {
                        (
                            format!("Verify {label}"),
                            "Read records from the registered systems. No changes.",
                        )
                    };
                    let mut button = Button::new(action);
                    if let Some((_, _, label)) = CHECK_KEYS.iter().find(|(id, _, _)| *id == key) {
                        button = button.shortcut_text(*label);
                    }
                    if ui.add(button).on_hover_text(hint).clicked() {
                        ui.close();
                        selected = Some(key);
                    }
                }
            });
            if selected.is_none() && self.confirm_operator.is_none() && self.confirm.is_none() {
                selected = check_shortcut(ui, &verifier.destination_checks);
            }
            if let Some(key) = selected {
                let verifier = verifier.clone();
                self.spawn(None, move |meter, stop| {
                    Ok((verifier.online_check(key, meter, stop)?, None))
                });
            }
        }
        if verifier.mail_capture
            && tool(ui, "mail", "Capture mail metadata", false)
                .on_hover_text(
                    "Read or resume a bounded source snapshot. No addresses, content or sending.",
                )
                .clicked()
        {
            let verifier = verifier.clone();
            self.spawn(None, move |meter, stop| {
                Ok((verifier.online_check("mail", meter, stop)?, None))
            });
        }
    }
    fn controls(&mut self, ui: &mut Ui, archive: bool, file: &Path, index: usize) {
        if self.running() {
            let running = lock(&self.meter);
            if running.online.is_some() || running.operator.is_some() {
                badge(ui, "Running", MINT);
                ui.colored_label(DIM, "Keep Studio open until the operator finishes.");
                return;
            }
            drop(running);
            let stop = &self.task.as_ref().unwrap().stop;
            if stop.load(Ordering::Relaxed) {
                ui.colored_label(GOLD, "Stopping at a safe boundary…");
            } else if tool(ui, "stop", "Stop", false).clicked() {
                stop.store(true, Ordering::Relaxed);
            }
            return;
        }
        if archive {
            if let Some(verifier) = self.setup.as_ref().and_then(|s| s.verifier.clone()) {
                frame().corner_radius(9).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing = vec2(8., 7.);
                    action_row(ui, "Offline", "layers", LILAC, |ui| {
                        self.offline_checks(ui, &verifier, file);
                    });
                    if verifier.source_changes
                        || !verifier.destination_checks.is_empty()
                        || verifier.mail_capture
                    {
                        ui.separator();
                        action_row(ui, "Live data", "pulse", MINT, |ui| {
                            self.live_checks(ui, &verifier, file);
                        });
                    }
                });
            } else {
                ui.colored_label(GOLD, "No offline verifier registered for this project.");
            }
        } else {
            if tool(ui, "folder", "Choose profile", self.recipe.is_none()).clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .add_filter("Operator profile", &["json"])
                    .pick_file()
            {
                self.reset();
                match Recipe::load(&path, file, index) {
                    Ok(recipe) => self.recipe = Some(Arc::new(recipe)),
                    Err(e) => self.notice = Some(Err(e)),
                }
            }
            if self.recipe.is_some()
                && tool(ui, "play", "Prepare packet", self.packet.is_none()).clicked()
            {
                self.start(Action::Prepare);
            }
            if self.packet.is_some() {
                let has_target = self
                    .recipe
                    .as_ref()
                    .is_some_and(|r| r.delivery.target.is_some());
                if tool(ui, "shield", "Run QA", !self.verified).clicked() {
                    self.confirm = Some(Mode::Qa);
                    self.challenge.clear();
                }
                if ui
                    .add_enabled_ui(self.verified && has_target, |ui| {
                        tool(ui, "cloud", "Apply to ERP", false)
                    })
                    .inner
                    .on_disabled_hover_text(
                        "A destination and a verified QA receipt for this packet are required.",
                    )
                    .clicked()
                {
                    self.confirm = Some(Mode::Apply);
                    self.challenge.clear();
                }
                if tool(ui, "check-circle", "Reconcile", false)
                    .on_hover_text("Read back the destination, or local QA for a QA-only profile.")
                    .clicked()
                {
                    self.start(Action::Deliver(Mode::Reconcile));
                }
            }
        }
    }

    fn gate(&mut self, ui: &mut Ui) {
        let (Some(recipe), Some(packet), Some(mode)) = (&self.recipe, &self.packet, self.confirm)
        else {
            return;
        };
        let qa = mode == Mode::Qa;
        let target = if qa {
            &recipe.delivery.qa
        } else {
            let Some(t) = &recipe.delivery.target else {
                return;
            };
            t
        };
        let db = target.database.clone();
        let mut run = false;
        frame().stroke(Stroke::new(1.,GOLD)).corner_radius(8).show(ui,|ui|{
            ui.set_width(ui.available_width());
            ui.colored_label(GOLD,if qa{"Confirm local QA writes"}else{"Confirm destination writes"});
            ui.label(format!("{} rows   ·   {}   ·   {}   ·   Company {}   ·   {}",num(packet.rows),recipe.delivery.model,target.url,target.company,db));
            ui.label("Only missing records can be created. Existing values must match. Each confirmed batch is durable.");
            ui.horizontal_wrapped(|ui|{
                ui.label("Type the database name to confirm");
                ui.add(TextEdit::singleline(&mut self.challenge).hint_text("Database"));
                run=ui.add_enabled_ui(self.challenge==db,|ui|tool(ui,"check","Confirm write",true)).inner.clicked();
                if button(ui,"Cancel",false).clicked(){self.confirm=None;self.challenge.clear();}
            });
        });
        if run {
            self.start(Action::Deliver(mode));
        }
    }

    pub(in crate::projects) fn show(&mut self, ui: &mut Ui, file: &Path, index: usize) -> bool {
        self.poll();
        let mut close = false;
        let busy = self.running();
        egui::Frame::NONE
            .fill(PANEL)
            .inner_margin(Margin::symmetric(21, 13))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    close = ui
                        .add_enabled_ui(!busy, |ui| tool(ui, "arrow-left", "Project", false))
                        .inner
                        .clicked();
                    ui.separator();
                    ui.label(RichText::new("ERP delivery").font(heading(17.)));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add_enabled_ui(!busy, |ui| {
                                tool(ui, "database", "Inspect checkpoint", false)
                            })
                            .inner
                            .clicked()
                            && let Some(path) = rfd::FileDialog::new()
                                .add_filter("SQLite ledger or acceptance controls", &["sqlite", "sqlite3", "db","json"])
                                .pick_file()
                        {
                            self.inspect(path);
                        }
                        if ui
                            .add_enabled_ui(!busy, |ui| tool(ui, "shield", "Check cutover", false))
                            .inner
                            .clicked()
                            && let Some(path) = rfd::FileDialog::new()
                                .add_filter("Resolved profile", &["json"])
                                .pick_file()
                        {
                            self.reset();
                            self.notice = Some(check_cutover(&path));
                        }
                        if ui.add_enabled_ui(!busy,|ui|tool(ui,"check-circle","Check report",false)).inner
                            .on_hover_text("Select one or more saved checks. Validate each file locally and stop on a mismatch.")
                            .clicked() && let Some(paths)=rfd::FileDialog::new().set_title("Check saved evidence").add_filter("Saved report check",&["json"]).pick_files()
                        {
                            self.reset();
                            self.spawn(None,move |live,stop| Ok((check_reports(&paths,live,stop)?,None)));
                        }
                        if ui.add_enabled_ui(!busy,|ui|tool(ui,"layers","Opening files",false)).inner
                            .on_hover_text("Prepare local opening CSVs from a reviewed JSON profile. No ERP requests.")
                            .clicked() && let Some(path)=rfd::FileDialog::new().set_title("Prepare local CSVs from an opening profile").add_filter("Opening profile",&["json"]).pick_file(){
                            self.reset();
                            self.spawn(None,move |meter,stop|{
                                lock(meter).opening=true;
                                let data=read_config(&path)?;
                                erp_migration_connectors::cutover::validate(&data)?;
                                let result=erp_migration_connectors::opening::prepare_opening(&data,path.parent().ok_or("Invalid profile location")?,None,stop,|kind,n|{
                                    let slot=match kind{"ledger"=>0,"stock"=>1,"orders"=>2,_=>3};
                                    lock(meter).tick(slot,n,0);
                                })?;
                                let count=result["tables"].as_object().ok_or("Missing opening files")?.len();
                                let output=result["directory"].as_str().ok_or("Missing output directory")?;
                                Ok((format!("{count} local opening files verified   ·   {output}"),None))
                            });
                        }
                    });
                });
            });
        if self.setup.is_none() {
            match Setup::read(file, index) {
                Ok(s) => self.setup = Some(s),
                Err(e) => {
                    ui.colored_label(DANGER, e);
                    return close;
                }
            }
        }
        if !busy && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            if self.confirm_operator.is_some() {
                self.confirm_operator = None;
            } else if self.confirm.is_none() && ui.ctx().memory(|m| m.focused().is_none()) {
                return true;
            }
        }
        let setup = self.setup.as_ref().unwrap();
        let archive = setup.archive;
        let rehearsal = archive && setup.verifier.as_ref().is_some_and(|r| r.permits(index));
        let target_name = setup
            .verifier
            .as_ref()
            .filter(|_| archive)
            .and_then(|r| r.target(index))
            .map(str::to_owned);
        let section = if target_name.is_some() {
            "WORKFLOW    /    REGISTERED DELIVERY"
        } else if rehearsal {
            "WORKFLOW    /    ISOLATED REHEARSAL"
        } else if archive && setup.verifier.as_ref().is_some_and(|v| v.source_changes) {
            "WORKFLOW    /    READ ONLY"
        } else if archive {
            "OFFLINE REVIEW    /    SAVED EVIDENCE"
        } else {
            "DELIVERY    /    SAVED WORKFLOW"
        };
        // Do not hold the progress lock while painting or opening file dialogs.
        let snapshot = lock(&self.meter).clone();
        let title = if snapshot.opening {
            "Opening balances".to_owned()
        } else if snapshot.scope > 1 && snapshot.elapsed.is_some() {
            format!("Project review    ·    {} workflows", snapshot.scope)
        } else {
            let display = if snapshot.scope > 0 {
                snapshot.current
            } else {
                index
            };
            format!("{:02}   /   {}", display + 1, setup.titles[display])
        };
        ScrollArea::both().id_salt("delivery-body").auto_shrink([false,false]).show(ui,|ui|{
            egui::Frame::NONE.inner_margin(Margin::symmetric(24,20)).show(ui,|ui|{
                ui.set_min_width(if archive{650.}else{870.});
                ui.set_width(ui.available_width().max(ui.min_size().x));
                let primary=archive && !busy && self.setup.as_ref().is_some_and(|s|s.verifier.is_some());
                ui.horizontal(|ui|{
                    ui.vertical(|ui|{
                        ui.set_width(ui.available_width()-if primary {284.}else{0.});
                        caption(ui,section);
                        ui.add(Label::new(RichText::new(&title).font(heading(22.))).truncate()).on_hover_text(&title);
                    });
                    if primary {
                        self.primary_checks(ui,index);
                    }
                });
                ui.add_space(12.);
                if archive && !self.running() {
                    self.controls(ui,archive,file,index);
                } else {
                    ui.horizontal_wrapped(|ui|self.controls(ui,archive,file,index));
                }
                ui.add_space(15.);
                {
                    let m=&snapshot;
                    let reviewing=archive && m.scope>0;
                    if m.source_check.is_none() && m.dependencies.is_none() && (m.scope>0 || (m.checking_domain.is_none() && m.domains.is_empty())) {track(ui,m,archive);}
                    business_results(ui,m);
                    ui.add_space(6.);
                    if busy && let Some(start)=m.started{
                        if let Some(name)=m.checking_domain{
                            ui.horizontal(|ui|{
                                ui.spinner();
                                ui.colored_label(MINT,format!("Checking {name}    ·    {:.1} s",start.elapsed().as_secs_f32()));
                            });
                            if let Some((done,total))=m.record_progress{
                                ui.add(egui::ProgressBar::new(done as f32/total as f32).text(format!("{} / {} records",num(done),num(total))));
                            }
                        }else if let Some(check) = m.source_check {
                            ui.horizontal(|ui|{
                                ui.spinner();
                                let progress = if check.pass == 0 {
                                    "Checking the live source for the entire project".to_owned()
                                } else {
                                    format!("Source pass {} of 2    ·    {} of {} models    ·    {} records",check.pass,check.models,check.total,num(check.records))
                                };
                                ui.colored_label(MINT,format!("{progress}    ·    {:.1} s",start.elapsed().as_secs_f32()));
                            });
                            if check.total>0 {
                                let steps=(check.pass.saturating_sub(1) as f32 + check.models as f32 / check.total as f32)/2.;
                                ui.add(egui::ProgressBar::new(steps).desired_height(4.).fill(MINT));
                            }
                        } else if let Some((number,count))=m.checking{
                            ui.colored_label(MINT,format!("Checking file {number} of {count}    ·    {:.1} s",start.elapsed().as_secs_f32()));
                        }else if reviewing{
                            ui.colored_label(MINT,format!("Checking workflow {:02}    ·    {} of {} complete    ·    {:.1} s",m.current+1,m.reports.len(),m.scope,start.elapsed().as_secs_f32()));
                        }else if let Some(i)=m.active{
                            let x=m.metrics[i];
                            let rate=x.count as f64 / x.since.map(|v|v.elapsed().as_secs_f64()).unwrap_or_default().max(0.001);
                            if m.operator==Some(Operation::Rehearse) && i==3 && x.count>0{
                                ui.colored_label(MINT,format!("Local copy    ·    {:.1} MiB    ·    {:.1} s",x.count as f64 / 1_048_576.,start.elapsed().as_secs_f32()));
                            }else if let Some(op)=m.operator && x.count==0 {
                                let step=if op.live(){LIVE[i]}else{REHEARSAL[i]};
                                ui.colored_label(MINT,format!("{}    ·    {:.1} s",step.1,start.elapsed().as_secs_f32()));
                            }else{
                                ui.colored_label(MINT,format!("{} rows    ·    {} rows/s    ·    {:.1} s",num(x.count),num(rate as u64),start.elapsed().as_secs_f32()));
                            }
                        }else{ui.horizontal(|ui|{ui.spinner();ui.colored_label(MINT,"Checking inputs…");});}
                    }
                    if let Some(text)=&self.notice{
                        let warning=m.reports.iter().any(|r|r.reason.is_some())||m.domains.iter().any(|r|r.exceptions>0);
                        if let (Some(report),Ok(_))=(m.dependencies,text) {
                            report.show(ui);
                        } else if let (Some(source),Ok(_))=(m.source_summary,text) {
                            source_results(ui,source);
                        } else {
                            match text {
                                Ok(text) => notice_strip(ui, text, if warning { GOLD } else { SUCCESS }),
                                Err(text) => notice_strip(ui, text, DANGER),
                            }
                        }
                    }
                    ui.add_space(10.);
                    if reviewing && !m.reports.is_empty(){reports(ui,self.setup.as_ref().unwrap(),m,&mut self.list);}
                }
                self.gate(ui);
                if !snapshot.opening && let Some(name) = &target_name {
                    ui.add_space(10.);
                    if let Some(op) = self.destination_controls(ui, name, !busy && !close) {
                        self.operate(op);
                    }
                }
                if rehearsal && !snapshot.opening && self.confirm_operator!=Some(Operation::Apply) {
                    ui.add_space(10.);
                    frame().corner_radius(8).show(ui,|ui|{
                        ui.set_width(ui.available_width());
                        caption(ui,"LIVE CHECKS    /    LOCAL QA");
                        ui.label("Read the source and destination again. QA runs in a disposable copy with background jobs off.");
                        ui.add_space(6.);
                        ui.add_enabled_ui(!busy, |ui|ui.horizontal_wrapped(|ui|{
                            if self.confirm_operator == Some(Operation::Rehearse) {
                                ui.colored_label(GOLD, "Create a local copy and test the selected changes?");
                                if tool(ui,"shield","Confirm local QA",true).on_hover_text("Confirm local QA (Ctrl/Cmd+Enter)").clicked() || (!self.running() && ui.input_mut(|i|i.consume_key(Modifiers::COMMAND,Key::Enter))){self.operate(Operation::Rehearse);}
                                if button(ui,"Cancel",false).clicked(){self.confirm_operator=None;}
                            } else {
                                if tool(ui,"database","Check live data",false).on_hover_text("Check live data (Ctrl/Cmd+L)").clicked() || (!self.running() && ui.input_mut(|i|i.consume_key(Modifiers::COMMAND,Key::L))){self.operate(Operation::Refresh);}
                                if tool(ui,"play","Run local QA",true).on_hover_text("Review local QA request (Ctrl/Cmd+R)").clicked() || (!self.running() && ui.input_mut(|i|i.consume_key(Modifiers::COMMAND,Key::R))){self.confirm_operator=Some(Operation::Rehearse);}
                            }
                        }));
                    });
                    return;
                }
                if target_name.is_some() && !snapshot.opening { return; }
                ui.add_space(10.);
                frame().corner_radius(8).show(ui,|ui|{
                    ui.set_width(ui.available_width());
                    if snapshot.opening{
                        caption(ui,"LOCAL FILES");
                        ui.label("Review the prepared tables before import. No balances have been posted.");
                    }else if archive{
                        caption(ui,"REVIEW ONLY");
                        ui.label("Replay the saved inputs and compare them with the original evidence. Stopped workflows stay on hold.");
                        ui.colored_label(DIM,"These selections cannot be sent to QA or ERP. Use a new delivery project for current source data.");
                    }else if let Some(recipe)=&self.recipe{
                        caption(ui,"SOURCE    /    MAPPED ENTITY");
                        ui.label(format!("{}    ·    Company {}    →    {}    ·    Batch size {}",recipe.source.as_ref().map_or("Local CSV",|s|s.entity.as_str()),recipe.source_company,recipe.delivery.model,recipe.delivery.batch_size));
                        ui.add_space(6.);
                        target(ui,"LOCAL QA",&recipe.delivery.qa);
                        ui.add_space(6.);
                        if let Some(t)=&recipe.delivery.target{target(ui,"ERP DESTINATION",t);}
                        else{ui.colored_label(DIM,"QA only. Reconciliation reads the local candidate.");}
                    }else{
                        caption(ui,"CONNECT A SOURCE AND A QA DATABASE");
                        ui.label("Choose a trusted operator profile for the saved workflow. Prepare a packet to check company scope, fields and external references.");
                        ui.colored_label(DIM,"Preparation only reads the source. Writes require a separate confirmation for each database.");
                    }
                });
            });
        });
        close
    }
}

fn read_config(path: &Path) -> Result<serde_json::Value, String> {
    let err = "Select a resolved cutover JSON file up to 64 MiB.";
    if !path
        .symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= 64 * 1024 * 1024)
    {
        return Err(err.into());
    }
    erp_migration_connectors::report::parse(&fs::read(path).map_err(|_| err)?)
}
fn check_cutover(path: &Path) -> Result<String, String> {
    let data = read_config(path)?;
    let count = data["entities"]
        .as_object()
        .filter(|s| !s.is_empty())
        .ok_or("Select a cutover profile with at least one entity.")?
        .len();
    erp_migration_connectors::cutover::validate(&data)?;
    Ok(format!(
        "{count} cutover entities checked. No target actions executed."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn registered_delivery_keeps_all_actions_and_scoped_counts_visible() {
        let ctx = Context::default();
        theme(&ctx);
        let verifier = serde_json::from_value(serde_json::json!({
            "project":"fixture", "executable":"fixture", "sha256":"test",
            "service_checks":true, "source_changes":true, "operational_delta":true, "mail_capture":true,
            "domain_checks":["recovery"], "destination_checks":["ledger","qa"],
            "verification_workflows":[1], "delivery_target":"Demo ERP"
        }))
        .unwrap();
        let mut page = Delivery {
            setup: Some(Setup {
                file: PathBuf::new(),
                index: 0,
                archive: true,
                titles: vec!["A long workflow title ".repeat(9)],
                verifier: Some(verifier),
            }),
            notice: Some(Ok(String::new())),
            ..Default::default()
        };
        {
            let mut meter = lock(&page.meter);
            meter.source_check = Some(SourceProgress::default());
            meter.source_summary = Some(SourceSummary {
                models: 7,
                records: 12345,
                changes: Some([12, 25, 6]),
            });
        }
        for width in [1040., 1354., 1800.] {
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(width, 660.));
            let output = ctx.run_ui(
                RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    assert!(!page.show(ui, Path::new("fixture"), 0));
                },
            );
            let texts = output
                .shapes
                .iter()
                .filter_map(|shape| {
                    let Shape::Text(t) = &shape.shape else {
                        return None;
                    };
                    let r = Rect::from_min_size(t.pos, t.galley.size());
                    (screen.contains_rect(r) && shape.clip_rect.expand(1.).contains_rect(r))
                        .then(|| (t.galley.text().to_owned(), r))
                })
                .collect::<Vec<_>>();
            let mut bounds = Vec::new();
            for expected in [
                "Check workflow 01",
                "Check all",
                "Archive checks",
                "Recovery plan",
                "Service history",
                "Migration status",
                "Check source changes",
                "Live checks",
                "Review dependencies",
                "Capture mail metadata",
                "Verify destination",
                "Models",
                "12,345",
                "Newly visible",
                "Changed",
                "No longer visible",
                "Source verified",
                "Demo ERP",
            ] {
                let (_, r) = texts
                    .iter()
                    .find(|(t, _)| t == expected)
                    .unwrap_or_else(|| panic!("{expected} clipped at {width}: {texts:?}"));
                assert!(
                    bounds.iter().all(|b| !r.intersects(*b)),
                    "{expected} overlaps at {width}"
                );
                bounds.push(*r);
            }
            let left = |label: &str| texts.iter().find(|(t, _)| t == label).unwrap().1.left();
            assert_eq!(left("Archive checks"), left("Check source changes"));
            assert!(!texts.iter().any(|(t, _)| t == "Review live write"));
            output.drop_without_applying_deltas();
        }
    }

    #[test]
    fn online_shortcuts_require_registration_and_both_modifiers() {
        let ctx = Context::default();
        let press = |key, modifiers, registered: &[String]| {
            let mut selected = None;
            let output = ctx.run_ui(
                RawInput {
                    events: vec![Event::Key {
                        key,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers,
                    }],
                    ..Default::default()
                },
                |ui| {
                    selected = check_shortcut(ui, registered).or(selected);
                },
            );
            output.drop_without_applying_deltas();
            selected
        };
        let mods = Modifiers::COMMAND | Modifiers::SHIFT;
        for (name, key, _) in CHECK_KEYS {
            let registered = [name.to_owned()];
            assert_eq!(press(key, mods, &registered), Some(name));
            assert!(press(key, mods, &["tickets".to_owned()]).is_none());
            assert!(press(key, Modifiers::COMMAND, &registered).is_none());
            assert!(press(key, Modifiers::SHIFT, &registered).is_none());
        }
    }

    #[test]
    fn destination_shortcuts_require_distinct_review_and_confirmation() {
        let ctx = Context::default();
        theme(&ctx);
        let mut page = Delivery {
            setup: Some(Setup {
                file: PathBuf::new(),
                index: 0,
                archive: true,
                verifier: None,
                titles: vec!["Synthetic".into()],
            }),
            ..Default::default()
        };
        let press = |p: &mut Delivery, key, modifiers| {
            let mut op = None;
            let output = ctx.run_ui(
                RawInput {
                    events: vec![Event::Key {
                        key,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers,
                    }],
                    ..Default::default()
                },
                |ui| {
                    op = p.destination_controls(ui, "Demo ERP", true).or(op);
                },
            );
            output.drop_without_applying_deltas();
            op
        };
        let live = Modifiers::COMMAND | Modifiers::SHIFT;
        assert!(press(&mut page, Key::Enter, live).is_none());
        assert!(press(&mut page, Key::Y, live) == Some(Operation::Verify));
        assert!(press(&mut page, Key::A, live).is_none());
        assert!(page.confirm_operator == Some(Operation::Apply));
        assert!(press(&mut page, Key::Enter, Modifiers::COMMAND).is_none());
        assert!(press(&mut page, Key::Enter, live) == Some(Operation::Apply));
        page.confirm_operator = None;
        page.apply_started = true;
        assert!(press(&mut page, Key::A, live).is_none());
        assert!(page.confirm_operator.is_none());
        assert!(press(&mut page, Key::Y, live) == Some(Operation::Verify));
    }
    #[test]
    fn report_dialog_checks_multiple_packets_and_stops_at_first_invalid_file() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/delivery");
        let mut paths = [
            "periods",
            "analytic",
            "bank-history",
            "payment-history",
            "issued-tax",
            "purchase-bill-origins",
            "private-counterparties",
            "original-allocations",
            "service-history",
            "hr",
            "payroll-audit",
            "analytic-audit",
        ]
        .map(|name| root.join(format!("{name}.json")));
        let live = Live::default();
        let stop = AtomicBool::new(false);
        let summary = check_reports(&paths, &live, &stop).unwrap();
        assert!(summary.starts_with("12 checks completed"));
        assert_eq!(summary.lines().count(), 13);
        assert_eq!(lock(&live).checking, Some((12, 12)));
        assert_eq!(
            check_reports(&paths[..1], &live, &stop).unwrap(),
            erp_migration_connectors::report::check_file(&paths[0]).unwrap()
        );
        paths[2] = root.join("unavailable.json");
        let error = check_reports(&paths, &live, &stop).unwrap_err();
        assert!(error.starts_with("Check 3 of 12 stopped"));
        assert!(!error.contains("unavailable.json"));
        assert_eq!(lock(&live).checking, Some((3, 12)));
        stop.store(true, Ordering::Relaxed);
        assert_eq!(
            check_reports(&paths, &live, &stop).unwrap_err(),
            "Check stopped."
        );
    }

    #[test]
    fn grouped_review_pages_repeat_total_and_keep_table_columns_visible() {
        let ctx = Context::default();
        theme(&ctx);
        let setup = Setup {
            file: PathBuf::new(),
            index: 0,
            archive: true,
            verifier: None,
            titles: (1..=65).map(|i| format!("Example {i}")).collect(),
        };
        let m = Meter {
            scope: 65,
            reports: (0..65)
                .map(|index| Report {
                    index,
                    accepted: 10,
                    held: 2,
                    reason: (index < 2).then_some("Paused"),
                })
                .collect(),
            ..Default::default()
        };
        let mut list = ReportList {
            group_by: 1,
            ..Default::default()
        };
        let render = |list: &mut ReportList| {
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(710., 780.));
            let output = ctx.run_ui(
                RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| reports(ui, &setup, &m, list),
            );
            let texts = output
                .shapes
                .iter()
                .filter_map(|s| {
                    let Shape::Text(t) = &s.shape else {
                        return None;
                    };
                    let r = Rect::from_min_size(t.pos, t.galley.size());
                    (screen.contains_rect(r) && s.clip_rect.expand(1.).contains_rect(r))
                        .then(|| t.galley.text().to_owned())
                })
                .collect::<Vec<_>>();
            output.drop_without_applying_deltas();
            texts
        };
        render(&mut list);
        list.pager.reveal(10);
        let texts = render(&mut list);
        for label in [
            "11–20 of 65",
            "63",
            "Example 11",
            "RESULT",
            "SELECTED",
            "FILTERED",
            "Matched",
        ] {
            assert!(
                texts.iter().any(|s| s == label),
                "{label} missing in {texts:?}"
            );
        }
        list.filter = 2;
        let texts = render(&mut list);
        assert!(texts.iter().any(|s| s == "1–2 of 2"));
        assert!(texts.iter().any(|s| s == "Example 2"));
        assert!(!texts.iter().any(|s| s == "Example 3"));
        assert_eq!(m.reports.len(), 65);
    }

    #[test]
    fn review_groups_keep_original_numbers_and_scope_filtered_totals() {
        let titles = vec!["North".into(), "South".into(), "East".into()];
        let rows = [
            Report {
                index: 1,
                accepted: 7,
                held: 1,
                reason: None,
            },
            Report {
                index: 2,
                accepted: 3,
                held: 0,
                reason: Some("Stale"),
            },
            Report {
                index: 0,
                accepted: 0,
                held: 4,
                reason: Some("Paused"),
            },
        ];
        let mut list = ReportList {
            group_by: 2,
            ..Default::default()
        };
        let visible = list.visible(&titles, &rows);
        assert_eq!(
            visible.iter().map(|r| r.index).collect::<Vec<_>>(),
            [0, 2, 1]
        );
        list.filter = 3;
        assert_eq!(
            list.visible(&titles, &rows)
                .iter()
                .map(|r| r.held)
                .sum::<u64>(),
            5
        );
        list.filter = 2;
        list.query = "STalE".into();
        assert_eq!(list.visible(&titles, &rows)[0].index, 2);
        list.query = "02".into();
        assert!(list.visible(&titles, &rows).is_empty());
        list.filter = 0;
        assert_eq!(list.visible(&titles, &rows)[0].index, 1);
        assert_eq!(rows[0].index, 1);
    }
}
