use super::*;
use egui::epaint::CubicBezierShape;

fn track(p: &Painter, a: Pos2, b: Pos2, tint: Color32, phase: Option<f32>) {
    let delta = ((b.x - a.x) * 0.45).max(42.);
    let points = [a, a + vec2(delta, 0.), b - vec2(delta, 0.), b];
    p.add(CubicBezierShape::from_points_stroke(
        points,
        false,
        Color32::TRANSPARENT,
        Stroke::new(2., tint),
    ));
    if let Some(t) = phase {
        let at = |u: f32| {
            points[0]
                .lerp(points[1], u)
                .lerp(points[1].lerp(points[2], u), u)
                .lerp(
                    points[1]
                        .lerp(points[2], u)
                        .lerp(points[2].lerp(points[3], u), u),
                    u,
                )
        };
        p.circle_filled(at(t), 7., MINT.gamma_multiply(0.16));
        p.circle_filled(at(t), 3., MINT);
    }
}
impl Studio {
    pub(super) fn canvas(&mut self, ui: &mut Ui) {
        egui::Frame::NONE
            .fill(PANEL)
            .inner_margin(10)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("FLOW").size(11.).strong().color(DIM));
                    ui.label(RichText::new(&self.job.name).size(14.).strong());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Fit").clicked() {
                            self.fit = true
                        }
                        if ui.button("+").clicked() {
                            self.zoom = (self.zoom * 1.17).min(2.5)
                        }
                        ui.label(format!("{:.0}%", self.zoom * 100.));
                        if ui.button("−").clicked() {
                            self.zoom = (self.zoom / 1.17).max(0.25)
                        }
                    });
                });
            });
        let (area, response) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        let painter = ui.painter_at(area);
        let running = self.task.is_some();
        let size = vec2(163., 104.);
        if self.fit {
            let bounds = self.job.nodes.iter().fold(Rect::NOTHING, |r, n| {
                r.union(Rect::from_min_size(pos2(n.x, n.y), size))
            });
            if bounds.is_positive() {
                self.zoom = ((area.width() - 58.) / bounds.width())
                    .min((area.height() - 60.) / bounds.height())
                    .clamp(0.25, 1.1);
                self.pan = -bounds.center().to_vec2() * self.zoom;
            } else {
                self.pan = -size / 2.;
                self.zoom = 1.;
            }
            self.fit = false;
        }
        if response.dragged() {
            self.pan += response.drag_delta()
        }
        if response.clicked() {
            self.linking = None;
            self.selected = None;
        }
        if response.hovered() {
            let z = ui.input(|i| i.zoom_delta());
            if z != 1. {
                let new = (self.zoom * z).clamp(0.25, 2.5);
                self.pan *= new / self.zoom;
                self.zoom = new;
            }
        }
        let z = self.zoom;
        let center = area.center() + self.pan;
        let rect = |n: &Node| Rect::from_min_size(center + vec2(n.x, n.y) * z, size * z);
        let step = (22. * z).max(13.);
        let mut x = area.left() + (center.x - area.left()).rem_euclid(step);
        while x < area.right() {
            let mut y = area.top() + (center.y - area.top()).rem_euclid(step);
            while y < area.bottom() {
                painter.circle_filled(pos2(x, y), 1., LINE);
                y += step;
            }
            x += step;
        }
        if self.job.nodes.is_empty() {
            painter.text(
                area.center(),
                Align2::CENTER_CENTER,
                "Add a CSV input to begin",
                FontId::proportional(17.),
                DIM,
            );
        }
        let active = running && self.stats.read > 0;
        let phase = active.then(|| (self.elapsed.as_secs_f32() * 0.78).fract());
        for link in &self.job.links {
            let endpoint = |id| self.job.nodes.iter().find(|n| n.id == id).map(rect);
            if let (Some(a), Some(b)) = (endpoint(link.from), endpoint(link.to)) {
                let done = self.stats.per_node.get(&link.from).is_some_and(|n| *n > 0);
                let mid = a.right_center().lerp(b.left_center(), 0.5);
                track(
                    &painter,
                    a.right_center(),
                    b.left_center(),
                    if done { MINT } else { color(89, 139, 195) },
                    if done { phase } else { None },
                );
                if let Some(count) = self.stats.per_node.get(&link.from) {
                    painter.text(
                        mid - vec2(0., 14.),
                        Align2::CENTER_CENTER,
                        num(*count),
                        FontId::monospace(10.),
                        MINT,
                    );
                }
            }
        }
        let mut move_node = None;
        let mut connect = None;
        for n in &self.job.nodes {
            let r = rect(n);
            let id = ui.scope_id().with(n.id);
            let (_, name, tint, _, _) = spec(&n.kind);
            let selected = self.selected == Some(n.id);
            let resp = ui.interact(r.shrink2(vec2(10. * z, 0.)), id, Sense::click_and_drag());
            if resp.clicked() || resp.drag_started() {
                self.selected = Some(n.id)
            }
            if !running && resp.dragged() {
                move_node = Some((n.id, resp.drag_delta() / z, resp.drag_started()))
            }
            let edge = if selected {
                MINT
            } else if resp.hovered() {
                tint
            } else {
                color(55, 77, 107)
            };
            painter.rect(
                r,
                11.,
                if selected { color(23, 44, 62) } else { PANEL },
                Stroke::new(if selected { 1.8 } else { 1. }, edge),
                StrokeKind::Inside,
            );
            let side = |x, y| r.min + vec2(x, y) * z;
            painter.circle_filled(side(15., 20.), 4. * z, tint);
            painter.text(
                side(26., 20.),
                Align2::LEFT_CENTER,
                name,
                FontId::proportional(14. * z),
                TEXT,
            );
            painter.line_segment([side(11., 37.), side(152., 37.)], Stroke::new(1., LINE));
            let info = if n.key.is_empty() {
                "Set properties".into()
            } else if n.key.chars().count() > 20 {
                n.key.chars().take(18).collect::<String>() + "…"
            } else {
                n.key.clone()
            };
            painter.with_clip_rect(r.intersect(area)).text(
                side(12., 55.),
                Align2::LEFT_CENTER,
                info,
                FontId::monospace(11.5 * z),
                DIM,
            );
            let count = self.stats.per_node.get(&n.id);
            let label = count.map_or_else(
                || format!("STEP  {:02}", n.id),
                |v| format!("{} rows", num(*v)),
            );
            painter.text(
                side(12., 83.),
                Align2::LEFT_CENTER,
                label,
                FontId::proportional(12. * z),
                if count.is_some() { MINT } else { tint },
            );
            for out in [true, false] {
                if (out && n.kind == "output") || (!out && n.kind == "csv") {
                    continue;
                }
                let at = if out {
                    r.right_center()
                } else {
                    r.left_center()
                };
                let port = ui.interact(
                    Rect::from_center_size(at, Vec2::splat(19. * z)),
                    id.with(out),
                    Sense::click(),
                );
                let armed = out && self.linking == Some(n.id);
                painter.circle(
                    at,
                    if port.hovered() || armed { 7. } else { 5. },
                    if armed { MINT } else { BG },
                    Stroke::new(2., if self.linking.is_some() { MINT } else { tint }),
                );
                if !running && port.clicked() {
                    if out {
                        self.linking = if armed { None } else { Some(n.id) }
                    } else if let Some(from) = self.linking.take() {
                        connect = Some((from, n.id))
                    }
                }
                if armed && let Some(pointer) = ui.ctx().pointer_hover_pos() {
                    track(&painter, at, pointer, MINT, None)
                }
            }
        }
        if let Some((id, d, first)) = move_node {
            if first {
                let values = self.stats.clone();
                let elapsed = self.elapsed;
                self.change();
                self.stats = values;
                self.elapsed = elapsed;
            }
            if let Some(n) = self.job.nodes.iter_mut().find(|n| n.id == id) {
                n.x += d.x;
                n.y += d.y
            }
        }
        if let Some((from, to)) = connect {
            if from == to || self.job.links.iter().any(|l| l.from == from || l.to == to) {
                self.fail("Use a free output and input. Disconnect the current link first.");
            } else {
                self.change();
                self.job.links.push(Link { from, to });
            }
        }
        if self.linking.is_some() {
            painter.text(
                area.center_bottom() - vec2(0., 26.),
                Align2::CENTER_CENTER,
                "Select an input dot    ·    Esc to cancel",
                FontId::proportional(13.),
                MINT,
            );
        }
    }
}
