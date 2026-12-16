//! A single replaceable snapshot keeps rendering independent of worker speed.
//! Counts from a previous export never contribute to live throughput.
use super::*;
use erp_flow_core::project::Phase;

#[derive(Clone, Copy, Default)]
pub(super) struct Totals {
    read: u64,
    filtered: u64,
    accepted: u64,
    verified: u64,
}

impl Totals {
    pub(super) fn add(&mut self, stats: &Stats, verified: bool) {
        if verified {
            self.verified += stats.written;
        } else {
            self.read += stats.read;
            self.filtered += stats.filtered;
            self.accepted += stats.written;
        }
    }

    pub(super) fn summary(&self, elapsed: Duration) -> String {
        let seconds = elapsed.as_secs_f64();
        let rate = if seconds > 0. {
            self.read as f64 / seconds
        } else {
            0.
        };
        format!(
            "{} read   ·   {} filtered   ·   {} accepted   ·   {} verified   ·   {} rows/s   ·   {seconds:.2}s",
            num(self.read),
            num(self.filtered),
            num(self.accepted),
            num(self.verified),
            num(rate as u64)
        )
    }
}

#[derive(Default, Clone)]
pub(super) struct Snapshot {
    pub(super) index: usize,
    phase: Phase,
    current: Stats,
    completed: Totals,
}

impl Snapshot {
    pub(super) fn record(&mut self, index: usize, phase: Phase, stats: &Stats) {
        if index != self.index {
            self.completed
                .add(&self.current, self.phase == Phase::Verifying);
        }
        self.index = index;
        self.phase = phase;
        self.current.clone_from(stats);
    }

    fn totals(&self) -> Totals {
        let mut totals = self.completed;
        if self.phase != Phase::Verifying {
            totals.add(&self.current, false);
        }
        totals
    }
}

#[derive(Default)]
pub(super) struct Monitor {
    view: Snapshot,
    activity: activity::Activity,
    elapsed: Duration,
}

impl Monitor {
    pub(super) fn observe(&mut self, next: &Snapshot, elapsed: Duration) {
        self.elapsed = elapsed;
        if next.index != self.view.index {
            self.activity = activity::Activity::default();
            self.view.current = Stats::default();
        } else if next.phase == self.view.phase && next.current.read == self.view.current.read {
            return;
        }
        if next.phase == Phase::Streaming {
            self.activity
                .observe(&self.view.current, &next.current, elapsed);
        }
        self.view.clone_from(next);
    }

    pub(super) fn footer(&self, ui: &mut Ui, task: &Batch) {
        ui.spinner();
        let summary = self.view.totals().summary(self.elapsed);
        ui.add_sized(
            [ui.available_width() - 112., 28.],
            Label::new(summary.as_str()).truncate(),
        )
        .on_hover_text(&summary);
        if task.cancel.load(Ordering::Acquire) {
            ui.colored_label(GOLD, "Stopping…");
        } else if tool(ui, "stop", "Cancel", false).clicked() {
            task.cancel.store(true, Ordering::Release);
        }
    }

    pub(super) fn show(&self, ui: &mut Ui, board: &Board, write: bool) {
        let index = self.view.index;
        let Some(row) = board.rows.get(index) else {
            return;
        };
        let stage = match self.view.phase {
            Phase::Checking => "Checking files",
            Phase::Verifying => "Verifying receipt",
            Phase::Streaming if write => "Exporting CSV",
            Phase::Streaming => "Validating",
            Phase::Sealing => "Saving receipt",
        };
        ui.horizontal(|ui| {
            caption(ui, "LIVE RUN");
            ui.separator();
            ui.colored_label(MINT, stage);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(format!("Workflow {} of {}", index + 1, board.rows.len()));
            });
        });
        ui.add_space(6.);
        ui.add(Label::new(RichText::new(&row.title).font(heading(22.))).truncate());
        ui.add_space(4.);
        ui.add(
            ProgressBar::new(index as f32 / board.rows.len() as f32)
                .desired_height(4.)
                .fill(MINT),
        )
        .on_hover_text(format!("{index} workflows completed"));
        ui.add_space(12.);
        frame().corner_radius(10).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let stats = &self.view.current;
            let show_rows = matches!(self.view.phase, Phase::Streaming | Phase::Sealing);
            if !show_rows {
                ui.colored_label(
                    DIM,
                    if self.view.phase == Phase::Verifying {
                        "Comparing saved fingerprints. Verified rows are counted separately."
                    } else {
                        "Inspecting workflow and source files before processing any rows."
                    },
                );
            } else {
                ui.horizontal(|ui| {
                    for (kind, label, count, tint) in [
                        ("csv", "Read", stats.read, BLUE),
                        ("filter", "Filtered", stats.filtered, LILAC),
                        ("output", "Accepted", stats.written, SUCCESS),
                    ] {
                        let (r, _) = ui.allocate_exact_size(vec2(28., 28.), Sense::hover());
                        glyph(ui, r.center(), 16., kind, tint);
                        ui.colored_label(DIM, label);
                        ui.label(RichText::new(num(count)).font(heading(16.)));
                        ui.add_space(18.);
                    }
                });
            }
            ui.add_space(6.);
            ui.separator();
            ui.horizontal(|ui| {
                caption(ui, "COMPONENTS");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    caption(ui, "ROWS PASSED");
                });
            });
            ScrollArea::vertical()
                .id_salt(("live-steps", index))
                .max_height(ui.available_height() - 14.)
                .show(ui, |ui| {
                    for (i, (id, kind, description)) in row.steps.iter().enumerate() {
                        let (rect, _) = ui.allocate_exact_size(
                            vec2(ui.available_width() - 10., 58.),
                            Sense::hover(),
                        );
                        if !ui.is_rect_visible(rect) {
                            continue;
                        }
                        let p = ui.painter_at(rect);
                        let (_, title, tint, _, _) = spec(kind);
                        let upstream = if i == 0 { *id } else { row.steps[i - 1].0 };
                        let phase = self
                            .activity
                            .phase(upstream, self.elapsed)
                            .filter(|_| self.view.phase == Phase::Streaming);
                        let center = rect.left_center() + vec2(24., 0.);
                        let passed = stats.per_node.get(id).copied().filter(|_| show_rows);
                        p.rect_filled(
                            rect,
                            7,
                            if phase.is_some() {
                                SUBTLE.lerp_to_gamma(tint, 0.06)
                            } else {
                                SUBTLE
                            },
                        );
                        glyph(ui, center, 21., kind, tint);
                        let split = rect.left() + rect.width() * 0.48;
                        let text = p.with_clip_rect(Rect::from_min_max(
                            rect.min,
                            pos2(split - 12., rect.bottom()),
                        ));
                        text.text(
                            rect.min + vec2(50., 11.),
                            Align2::LEFT_TOP,
                            format!("{:02}    {title}", i + 1),
                            heading(13.),
                            TEXT,
                        );
                        text.text(
                            rect.min + vec2(50., 32.),
                            Align2::LEFT_TOP,
                            description,
                            FontId::monospace(12.),
                            DIM,
                        );
                        let label = passed.map(num).unwrap_or_else(|| "—".into());
                        let count = p.text(
                            rect.right_center() - vec2(12., 0.),
                            Align2::RIGHT_CENTER,
                            label,
                            FontId::monospace(14.),
                            tint,
                        );
                        if let Some(n) = passed {
                            let from = pos2(split, center.y);
                            let to = pos2((count.left() - 24.).min(rect.right() - 144.), center.y);
                            p.line_segment([from, to], Stroke::new(3., LINE));
                            let share = (n as f64 / stats.read.max(1) as f64) as f32;
                            let end = from.lerp(to, share);
                            if n != 0 {
                                p.line_segment([from, end], Stroke::new(3., tint));
                            }
                            if let Some(t) = phase {
                                activity::shine(&p, from, to, tint, t);
                            }
                        }
                    }
                });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_view_renders_real_per_step_counts_in_the_smallest_window() {
        let hub = Projects::new();
        let board = hub.current.as_ref().unwrap();
        let mut monitor = Monitor::default();
        let mut snapshot = Snapshot::default();
        observe_project(
            &board.file,
            false,
            false,
            |i, phase, stats| {
                if i == 0 {
                    snapshot.record(i, phase, stats);
                }
            },
            &AtomicBool::new(false),
        )
        .unwrap();
        monitor.observe(&snapshot, Duration::from_millis(120));
        let ctx = Context::default();
        theme(&ctx);
        let output = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1040., 660.))),
                ..Default::default()
            },
            |ui| monitor.show(ui, board, false),
        );
        let labels: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|shape| {
                if let Shape::Text(t) = &shape.shape {
                    let r = Rect::from_min_size(t.pos, t.galley.size());
                    return shape
                        .clip_rect
                        .expand(1.)
                        .contains_rect(r)
                        .then_some(t.galley.text());
                }
                None
            })
            .collect();
        for name in [
            "North contacts",
            "Validating",
            "01    CSV input",
            "04    CSV output",
        ] {
            assert!(labels.contains(&name), "Clipped or missing {name}");
        }
        // Include the counters in the three summary cells and all four rows.
        assert_eq!(labels.iter().filter(|&&s| s == "2").count(), 4);
        assert_eq!(labels.iter().filter(|&&s| s == "3").count(), 2);
        output.drop_without_applying_deltas();
    }

    #[test]
    fn only_fresh_rows_count_toward_throughput_even_when_the_ui_misses_a_workflow() {
        let mut snapshot = Snapshot::default();
        let mut ui = Monitor::default();
        let stats = Stats {
            read: 8,
            written: 5,
            filtered: 3,
            per_node: [(1, 8), (2, 5)].into(),
        };
        snapshot.record(0, Phase::Verifying, &stats);
        snapshot.record(1, Phase::Checking, &Stats::default());
        snapshot.record(1, Phase::Streaming, &stats);
        ui.observe(&snapshot, Duration::from_secs(1));
        assert!(ui.activity.phase(2, ui.elapsed).is_some());
        snapshot.record(1, Phase::Sealing, &stats);
        snapshot.record(2, Phase::Checking, &Stats::default());
        ui.observe(&snapshot, Duration::from_secs(2));
        assert!(ui.activity.phase(2, ui.elapsed).is_none());
        let totals = ui.view.totals();
        assert_eq!(
            (
                totals.read,
                totals.filtered,
                totals.accepted,
                totals.verified
            ),
            (8, 3, 5, 5)
        );
        assert!(totals.summary(ui.elapsed).contains("4 rows/s"));
    }
}
