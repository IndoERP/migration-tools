use super::*;
use egui::epaint::CubicBezierShape;

const CARD: Vec2 = Vec2::new(166., 114.);

fn zoom_at(zoom: &mut f32, pan: &mut Vec2, factor: f32, anchor: Vec2) {
    let next = (*zoom * factor).clamp(0.001, 2.5);
    *pan = anchor + (*pan - anchor) * (next / *zoom);
    *zoom = next;
}

fn grid(p: &Painter, area: Rect, origin: Pos2, z: f32) {
    let mut pitch = 23. * z;
    while pitch < 15. {
        pitch *= 2.;
    }
    let start = |d: f32| (d / pitch).ceil() as i32;
    let minor = SUBTLE.lerp_to_gamma(LINE, 0.58);
    for i in start(area.left() - origin.x)..start(area.right() - origin.x) {
        for j in start(area.top() - origin.y)..start(area.bottom() - origin.y) {
            let major = i % 4 == 0 && j % 4 == 0;
            p.circle_filled(
                origin + vec2(i as f32, j as f32) * pitch,
                if major { 1.2 } else { 0.9 },
                if major { LINE } else { minor },
            );
        }
    }
}

// Use a single S curve for adjacent steps. For a return path or a skipped
// step, keep the horizontal run clear of the cards between the two ports.
fn route(a: Pos2, b: Pos2, cards: &[Rect], z: f32) -> Vec<[Pos2; 4]> {
    let gap = b.x - a.x;
    let span = Rect::from_two_pos(a, b).expand(8. * z);
    let obstacles = cards.iter().filter(|r| r.intersects(span));
    if gap >= 20. * z && !obstacles.clone().any(|r| r.left() > a.x && r.right() < b.x) {
        let d = vec2(gap * 0.54, 0.);
        return vec![[a, a + d, b - d, b]];
    }
    let mid = a.lerp(b, 0.5);
    let mut y = mid.y;
    if obstacles
        .clone()
        .any(|r| r.expand(16. * z).contains(pos2(r.center().x, y)))
    {
        let bounds = obstacles.fold(Rect::NOTHING, |bounds, r| bounds.union(*r));
        y = if mid.y <= bounds.center().y {
            bounds.top() - 26. * z
        } else {
            bounds.bottom() + 26. * z
        };
    }
    // A step dropped above a link sends both curves back through the
    // same 48-point gap. Keep each bend in its own half of the gap.
    let d = vec2(if gap < 0. { 10. } else { 24. } * z, 0.);
    let exit = pos2(a.x + d.x, y);
    let entry = pos2(b.x - d.x, y);
    let bend = vec2((entry.x - exit.x).clamp(-d.x, d.x), 0.);
    vec![
        [a, a + d * 1.4, exit - bend, exit],
        [exit, exit + bend, entry - bend, entry],
        [entry, entry + bend, b - d * 1.4, b],
    ]
}

fn track(p: &Painter, path: &[[Pos2; 4]], tint: Color32, phase: Option<f32>) {
    for (index, &points) in path.iter().enumerate() {
        let curve = CubicBezierShape::from_points_stroke(
            points,
            false,
            Color32::TRANSPARENT,
            Stroke::new(1.8, tint),
        );
        let mut tip = None;
        if let Some(t) = phase {
            let local = t * path.len() as f32 - index as f32;
            if (0.0..1.0).contains(&local) {
                tip = Some(curve.sample(local));
            }
        }
        p.add(curve);
        if let Some(tip) = tip {
            p.circle_filled(tip, 6., tint.gamma_multiply(0.24));
            p.circle_filled(tip, 3., TEXT);
        }
    }
}

fn single_line(p: &Painter, rect: Rect, label: String, font: FontId, tint: Color32) {
    let mut job = egui::text::LayoutJob::simple_singleline(label, font, tint);
    job.wrap = egui::text::TextWrapping::truncate_at_width(rect.width());
    let galley = p.layout_job(job);
    p.galley(
        rect.left_center() - vec2(0., galley.size().y * 0.5),
        galley,
        tint,
    );
}

fn details(n: &Node) -> (String, String) {
    if n.key.trim().is_empty() {
        return ("Set properties".into(), "Unconfigured".into());
    }
    let info = match n.kind.as_str() {
        "filter" => format!("{} = {}", n.key, n.value),
        "rename" => format!("{} → {}", n.key, n.value),
        _ => n.key.clone(),
    };
    let detail = match n.kind.as_str() {
        "module" => format!(
            "{} mapped fields",
            n.mapping.as_ref().map_or(0, |m| m.fields.len())
        ),
        "filter" => "Exact match".into(),
        "rename" => "Rename".into(),
        "required" => "Non-empty".into(),
        "lookup" => "By company_id".into(),
        "select" => format!("{} fields", n.key.split(',').count()),
        _ => match n.value.as_str() {
            "" | "," => "Comma delimited".into(),
            "\\t" | "\t" => "Tab delimited".into(),
            sep => format!("Delimiter  {sep}"),
        },
    };
    (info, detail)
}

impl Studio {
    fn canvas_header(&self, ui: &mut Ui) {
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 44.), Sense::hover());
        let p = ui.painter_at(r);
        p.rect_filled(r, 0., PANEL);
        p.line_segment([r.left_bottom(), r.right_bottom()], Stroke::new(1., LINE));
        glyph(ui, r.left_center() + vec2(22., 0.), 16., "layers", MINT);
        let steps = self.job.nodes.len();
        let links = self.job.links.len();
        let counts = p.text(
            r.right_center() - vec2(16., 0.),
            Align2::RIGHT_CENTER,
            format!(
                "{steps} step{}   ·   {links} link{}",
                if steps == 1 { "" } else { "s" },
                if links == 1 { "" } else { "s" }
            ),
            FontId::proportional(12.),
            DIM,
        );
        let title = if self.job.name.trim().is_empty() {
            "Untitled"
        } else {
            &self.job.name
        };
        single_line(
            &p,
            Rect::from_min_max(r.min + vec2(40., 0.), pos2(counts.left() - 16., r.bottom())),
            title.into(),
            heading(15.),
            TEXT,
        );
    }

    fn draw_card(&self, ui: &Ui, n: &Node, r: Rect, hovered: bool) {
        let p = ui.painter();
        let z = self.zoom;
        let (_, name, tint, _, _) = spec(&n.kind);
        let selected = self.selected == Some(n.id);
        // A filter can be busy even while its output stays at zero.
        let phase = self.task.as_ref().and_then(|task| {
            let upstream = self
                .job
                .links
                .iter()
                .find(|l| l.to == n.id)
                .map_or(n.id, |l| l.from);
            task.activity.phase(upstream, self.elapsed)
        });
        let edge = if selected {
            MINT
        } else if hovered || phase.is_some() {
            tint
        } else {
            LINE.lerp_to_gamma(DIM, 0.21)
        };
        let fill = if selected {
            PANEL.lerp_to_gamma(MINT, 0.06)
        } else if hovered {
            RAISED
        } else {
            PANEL
        };
        let radius = (9. * z).round() as u8;
        p.rect_filled(
            r.translate(vec2(0., 3.)),
            radius,
            Color32::from_black_alpha(44),
        );
        p.rect(
            r,
            radius,
            fill,
            Stroke::new(if selected { 1.7 } else { 1. }, edge),
            StrokeKind::Inside,
        );
        if z < 0.50 {
            glyph(ui, r.center(), 40. * z, &n.kind, tint);
            return;
        }
        let at = |x, y| r.min + vec2(x, y) * z;
        let line = |x, y: f32, right| Rect::from_two_pos(at(x, y - 10.), at(right, y + 10.));
        let icon = at(25., 24.);
        p.rect_filled(
            Rect::from_center_size(icon, Vec2::splat(28. * z)),
            (6. * z) as u8,
            fill.lerp_to_gamma(tint, 0.15),
        );
        glyph(ui, icon, 17. * z, &n.kind, tint);
        let compact = z < 0.77;
        let name = if compact && n.kind == "module" {
            "Mapping"
        } else {
            name
        };
        single_line(
            p,
            line(47., 24., 159.),
            name.into(),
            heading((13.5 * z).max(10.)),
            TEXT,
        );
        let (info, detail) = details(n);
        single_line(
            p,
            line(14., 59., 152.),
            info,
            FontId::monospace((12.5 * z).max(9.5)),
            if n.key.is_empty() { GOLD } else { TEXT },
        );
        p.line_segment([at(13., 80.), at(153., 80.)], Stroke::new(1., LINE));
        if let Some(phase) = phase {
            activity::shine(p, at(13., 80.), at(153., 80.), tint, phase);
        }
        let count = self.stats.per_node.get(&n.id);
        let stats = count.map(|v| format!("{} rows", num(*v))).unwrap_or(detail);
        let color = if count.is_none() {
            DIM
        } else if phase.is_some() {
            tint
        } else if self.task.is_some() || self.error {
            TEXT
        } else {
            SUCCESS
        };
        if compact {
            single_line(
                p,
                line(13., 96., 153.),
                stats,
                FontId::proportional(9.),
                color,
            );
            return;
        }
        let id = p.text(
            at(13., 96.),
            Align2::LEFT_CENTER,
            format!("#{:02}", n.id),
            FontId::monospace(11. * z),
            DIM,
        );
        let footer = p.with_clip_rect(Rect::from_min_max(
            id.right_top() + vec2(6. * z, -4.),
            r.max,
        ));
        footer.text(
            at(153., 96.),
            Align2::RIGHT_CENTER,
            stats,
            FontId::proportional(11.5 * z),
            color,
        );
    }

    fn navigation(&mut self, ui: &mut Ui, area: Rect) {
        let p = ui.painter_at(area);
        let r = Rect::from_min_size(area.left_bottom() + vec2(15., -51.), vec2(160., 36.));
        p.rect(r, 8., PANEL, Stroke::new(1., LINE), StrokeKind::Inside);
        let mut bar = ui.new_child(
            UiBuilder::new()
                .max_rect(r.shrink(4.))
                .layout(Layout::left_to_right(Align::Center)),
        );
        bar.spacing_mut().item_spacing.x = 3.;
        let minus = tool(&mut bar, "minus", "", false).on_hover_text("Zoom out");
        let reset = bar
            .add_sized(
                [49., 28.],
                Button::new(
                    RichText::new(format!("{:.0}%", self.zoom * 100.))
                        .monospace()
                        .size(12.),
                )
                .frame(false),
            )
            .on_hover_text("Reset to 100%");
        let plus = tool(&mut bar, "plus", "", false).on_hover_text("Zoom in");
        bar.separator();
        if tool(&mut bar, "fit", "", false)
            .on_hover_text("Fit flow  ·  F")
            .clicked()
        {
            self.fit = true;
            ui.ctx().request_repaint();
        }
        if minus.clicked() || plus.clicked() || reset.clicked() {
            let factor = if reset.clicked() {
                1. / self.zoom
            } else if plus.clicked() {
                1.2
            } else {
                1. / 1.2
            };
            self.fit = false;
            zoom_at(&mut self.zoom, &mut self.pan, factor, Vec2::ZERO);
            ui.ctx().request_repaint();
        }
        if self.linking.is_some() {
            p.text(
                area.right_bottom() - vec2(18., 33.),
                Align2::RIGHT_CENTER,
                "Select an input port   ·   Esc to cancel",
                FontId::proportional(13.),
                MINT,
            );
        } else if !self.fit && !self.job.nodes.is_empty() {
            self.minimap(ui, area);
        } else if area.width() > 470. {
            p.text(
                area.right_bottom() - vec2(18., 33.),
                Align2::RIGHT_CENTER,
                "Drag to pan    ·    Scroll to zoom",
                FontId::proportional(12.),
                DIM,
            );
        }
    }

    fn minimap(&mut self, ui: &Ui, area: Rect) {
        let map = Rect::from_min_size(area.right_bottom() - vec2(157., 91.), vec2(142., 76.));
        let p = ui.painter_at(map);
        p.rect(map, 8., PANEL, Stroke::new(1., LINE), StrokeKind::Inside);
        let bounds = self.flow_bounds();
        let scale = (122. / bounds.width()).min(56. / bounds.height());
        let project = |point| map.center() + (point - bounds.center()) * scale;
        for node in &self.job.nodes {
            let rect = Rect::from_min_size(project(pos2(node.x, node.y)), CARD * scale);
            p.rect_filled(
                rect,
                2.,
                if self.selected == Some(node.id) {
                    MINT
                } else {
                    DIM
                },
            );
        }
        let center = project((-self.pan / self.zoom).to_pos2());
        let visible = Rect::from_center_size(center, area.size() * (scale / self.zoom));
        p.rect(
            visible,
            2.,
            MINT.gamma_multiply(0.09),
            Stroke::new(1., MINT),
            StrokeKind::Inside,
        );
        let response = ui
            .interact(map, ui.scope_id().with("overview"), Sense::click_and_drag())
            .on_hover_cursor(CursorIcon::Crosshair);
        if (response.clicked() || response.dragged())
            && let Some(pos) = response.interact_pointer_pos()
        {
            self.pan = -(bounds.center().to_vec2() + (pos - map.center()) / scale) * self.zoom;
            ui.ctx().request_repaint();
        }
    }

    fn flow_bounds(&self) -> Rect {
        self.job.nodes.iter().fold(Rect::NOTHING, |r, n| {
            r.union(Rect::from_min_size(pos2(n.x, n.y), CARD))
        })
    }

    pub(super) fn canvas(&mut self, ui: &mut Ui) {
        ui.spacing_mut().item_spacing.y = 0.;
        self.canvas_header(ui);
        let (area, bg) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        let mut viewport = ui.new_child(UiBuilder::new().max_rect(area));
        viewport.set_clip_rect(area);
        let ui = &mut viewport;
        let running = self.task.is_some();
        let pointer = ui
            .ctx()
            .pointer_hover_pos()
            .filter(|pos| area.contains(*pos));
        if bg.double_clicked()
            || (ui.ctx().memory(|m| m.focused().is_none())
                && ui.input(|i| i.modifiers.is_none() && i.key_pressed(Key::F)))
        {
            self.fit = true;
        } else if bg.dragged() {
            self.fit = false;
            self.pan += bg.drag_delta();
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        } else if bg.clicked() {
            self.linking = None;
            self.selected = None;
        }
        if self.fit {
            let bounds = self.flow_bounds();
            if bounds.is_positive() {
                self.zoom = ((area.width() - 46.) / bounds.width())
                    .min((area.height() - 118.) / bounds.height())
                    .clamp(0.001, 1.2);
                self.pan = -bounds.center().to_vec2() * self.zoom;
            } else {
                self.pan = -CARD * 0.5;
                self.zoom = 1.;
            }
        }
        if let Some(pos) = pointer {
            let factor = ui.input(|i| i.zoom_delta() * (i.smooth_scroll_delta.y * 0.003).exp());
            if factor != 1. {
                self.fit = false;
                zoom_at(&mut self.zoom, &mut self.pan, factor, pos - area.center());
            }
        }
        let z = self.zoom;
        let center = area.center() + self.pan;
        let painter = ui.painter_at(area);
        painter.rect_filled(area, 0., SUBTLE);
        grid(&painter, area, center, z);
        if self.job.nodes.is_empty() {
            glyph(ui, area.center() - vec2(0., 34.), 32., "csv", BLUE);
            painter.text(
                area.center(),
                Align2::CENTER_CENTER,
                "Add a CSV input to begin",
                FontId::proportional(17.),
                TEXT,
            );
            painter.text(
                area.center() + vec2(0., 25.),
                Align2::CENTER_CENTER,
                "Click or drag a component from the library",
                FontId::proportional(13.),
                DIM,
            );
        }
        let cards: Vec<_> = self
            .job
            .nodes
            .iter()
            .map(|n| Rect::from_min_size(center + vec2(n.x, n.y) * z, CARD * z))
            .collect();
        let endpoint = |id| {
            self.job
                .nodes
                .iter()
                .position(|n| n.id == id)
                .map(|i| cards[i])
        };
        for link in &self.job.links {
            if let (Some(a), Some(b)) = (endpoint(link.from), endpoint(link.to)) {
                let done = self.stats.per_node.get(&link.from).is_some_and(|n| *n > 0);
                let selected = self.selected == Some(link.from) || self.selected == Some(link.to);
                let tint = if done {
                    SUCCESS
                } else if selected {
                    MINT
                } else {
                    BLUE.lerp_to_gamma(DIM, 0.45)
                };
                let phase = self
                    .task
                    .as_ref()
                    .and_then(|task| task.activity.phase(link.from, self.elapsed));
                track(
                    &painter,
                    &route(a.right_center(), b.left_center(), &cards, z),
                    tint,
                    phase,
                );
            }
        }
        if let (Some(from), Some(to)) = (self.linking.and_then(endpoint), pointer) {
            let a = from.right_center();
            let d = vec2((to.x - a.x).abs() * 0.5, 0.);
            track(&painter, &[[a, a + d, to - d, to]], MINT, None);
        }

        let mut move_node = None;
        let mut connect = None;
        let mut open_mapping = None;
        for (index, (n, r)) in self.job.nodes.iter().zip(cards).enumerate() {
            let id = ui.scope_id().with(n.id);
            let resp = ui.interact(r, id, Sense::click_and_drag());
            if resp.clicked() || resp.drag_started() {
                self.selected = Some(n.id);
            }
            if !running {
                if resp.double_clicked() && n.kind == "module" {
                    open_mapping = Some(index);
                }
                if resp.dragged() {
                    move_node = Some((n.id, resp.drag_delta() / z, resp.drag_started()));
                    ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
                } else if resp.hovered() {
                    ui.ctx().set_cursor_icon(CursorIcon::Grab);
                }
            }
            if !r.expand(10.).intersects(area) {
                continue;
            }
            self.draw_card(ui, n, r, resp.hovered());
            if z < 0.3 {
                continue;
            }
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
                    Rect::from_center_size(at, Vec2::splat((21. * z).max(15.))),
                    id.with(out),
                    Sense::click(),
                );
                let armed = out && self.linking == Some(n.id);
                let target = !out && self.linking.is_some_and(|from| from != n.id);
                let hot = !running && port.hovered();
                let tint = if armed || target || hot {
                    MINT
                } else {
                    spec(&n.kind).2
                };
                let radius = if hot || armed { 6.5 } else { 4.7 };
                painter.circle(
                    at,
                    radius * z.clamp(0.7, 1.5),
                    if armed || hot { tint } else { SUBTLE },
                    Stroke::new(1.8, tint),
                );
                if !running && port.clicked() {
                    if out {
                        self.linking = if armed { None } else { Some(n.id) };
                    } else if let Some(from) = self.linking.take() {
                        connect = Some((from, n.id));
                    }
                }
                if hot {
                    port.on_hover_cursor(CursorIcon::PointingHand)
                        .on_hover_text(if armed {
                            "Cancel connection"
                        } else if out {
                            "Connect output"
                        } else if target {
                            "Connect here"
                        } else {
                            "Select an output first"
                        });
                }
            }
        }
        if let Some((id, d, first)) = move_node {
            self.fit = false;
            if first {
                let values = self.stats.clone();
                let elapsed = self.elapsed;
                self.change();
                self.stats = values;
                self.elapsed = elapsed;
            }
            if let Some(n) = self.job.nodes.iter_mut().find(|n| n.id == id) {
                n.x += d.x;
                n.y += d.y;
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
        if let Some(index) = open_mapping {
            self.edit_mapping(index);
        }
        if !running
            && let Some(pos) = pointer
            && let Some(kind) = bg.dnd_hover_payload::<&'static str>()
        {
            let (_, name, tint, _, _) = spec(*kind);
            let ghost = Rect::from_center_size(pos, CARD * z);
            painter.rect(
                ghost,
                8.,
                PANEL.gamma_multiply(0.88),
                Stroke::new(1.5, tint),
                StrokeKind::Inside,
            );
            painter.text(
                pos,
                Align2::CENTER_CENTER,
                name,
                FontId::proportional(14.),
                TEXT,
            );
            if let Some(kind) = bg.dnd_release_payload::<&'static str>() {
                self.insert_at(*kind, (pos - center) / z - CARD * 0.5);
            }
        }
        self.navigation(ui, area);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_shows_sample_details_and_respects_text_focus() {
        let mut studio = Studio::new();
        let ctx = Context::default();
        chrome::theme(&ctx);
        for (size, focused) in [
            (vec2(530., 365.), false),
            (vec2(796., 530.), false),
            (vec2(530., 365.), true),
        ] {
            studio.fit = false;
            let screen = Rect::from_min_size(Pos2::ZERO, size);
            let output = ctx.run_ui(
                RawInput {
                    screen_rect: Some(screen),
                    events: vec![Event::Key {
                        key: Key::F,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: Modifiers::NONE,
                    }],
                    ..Default::default()
                },
                |ui| {
                    if focused {
                        ui.text_edit_singleline(&mut studio.job.name)
                            .request_focus();
                    }
                    studio.canvas(ui);
                },
            );
            assert_eq!(studio.fit, !focused);
            if !focused {
                for detail in ["orders.csv", "status = open", "demo.order", "ready.csv"] {
                    assert!(
                        output
                            .shapes
                            .iter()
                            .any(|s| matches!(&s.shape, Shape::Text(t)
                        if t.galley.text() == detail && !t.galley.elided
                        && screen.contains_rect(Rect::from_min_size(t.pos, t.galley.size())))),
                        "{detail} missing at {size:?}"
                    );
                }
            }
            output.drop_without_applying_deltas();
        }
    }

    #[test]
    fn zoom_keeps_the_world_point_under_the_pointer_even_at_the_limit() {
        let (mut zoom, mut pan) = (0.8, vec2(-140., 60.));
        let cursor = vec2(84., -12.);
        let point = (cursor - pan) / zoom;
        zoom_at(&mut zoom, &mut pan, 5., cursor);
        assert_eq!(zoom, 2.5);
        assert!((point * zoom + pan - cursor).length() < 0.01);
    }

    #[test]
    fn inserting_above_or_below_a_link_separates_the_two_bends() {
        for y in [-166., 166.] {
            let cards =
                [pos2(0., 0.), pos2(214., 0.), pos2(107., y)].map(|p| Rect::from_min_size(p, CARD));
            let left = route(cards[0].right_center(), cards[2].left_center(), &cards, 1.);
            let right = route(cards[2].right_center(), cards[1].left_center(), &cards, 1.);
            let center = cards[2].center().x;
            assert!(left.iter().flatten().all(|p| p.x < center));
            assert!(right.iter().flatten().all(|p| p.x > center));
        }
    }

    #[test]
    fn connections_route_around_intermediate_cards_in_either_direction() {
        let cards = [0., 214., 428.].map(|x| Rect::from_min_size(pos2(x, 0.), CARD));
        for (from, to) in [(0, 2), (2, 0)] {
            let path = route(
                cards[from].right_center(),
                cards[to].left_center(),
                &cards,
                1.,
            );
            for points in path {
                let curve = CubicBezierShape::from_points_stroke(
                    points,
                    false,
                    Color32::TRANSPARENT,
                    Stroke::NONE,
                );
                for i in 0..=100 {
                    let point = curve.sample(i as f32 / 100.);
                    assert!(!cards.iter().any(|r| r.shrink(1.).contains(point)));
                }
            }
        }
    }
}
