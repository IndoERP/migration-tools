//! Shared desktop typography, controls and scalable line artwork.
use super::*;

pub(super) fn theme(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    let mut title = fonts.families[&FontFamily::Proportional].clone();
    // Prefer the platform's text faces, retaining the bundled fallback for missing characters.
    let faces = if cfg!(target_os = "macos") {
        [
            "/System/Library/Fonts/SFNS.ttf",
            "/System/Library/Fonts/SFNS.ttf",
            "/System/Library/Fonts/SFNSMono.ttf",
        ]
    } else if cfg!(target_os = "windows") {
        [
            r"C:\Windows\Fonts\segoeui.ttf",
            r"C:\Windows\Fonts\seguisb.ttf",
            r"C:\Windows\Fonts\consola.ttf",
        ]
    } else {
        [
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
        ]
    };
    for (idx, name) in ["studio-body", "studio-heading", "studio-code"]
        .into_iter()
        .enumerate()
    {
        let mut data = if idx == 1 && faces[0] == faces[1] {
            let Some(body) = fonts.font_data.get("studio-body") else {
                continue;
            };
            body.as_ref().clone()
        } else {
            let Ok(bytes) = std::fs::read(faces[idx]) else {
                continue;
            };
            FontData::from_owned(bytes)
        };
        if idx == 1 {
            data.tweak.coords.push(b"wght", 610.);
        }
        fonts.font_data.insert(name.into(), Arc::new(data));
        let family = match idx {
            0 => fonts.families.get_mut(&FontFamily::Proportional).unwrap(),
            1 => &mut title,
            _ => fonts.families.get_mut(&FontFamily::Monospace).unwrap(),
        };
        family.insert(0, name.into());
    }
    fonts
        .families
        .insert(FontFamily::Name("heading".into()), title);
    ctx.set_fonts(fonts);
    ctx.set_theme(Theme::Dark);
    ctx.global_style_mut(|s| {
        s.text_styles
            .insert(TextStyle::Body, FontId::proportional(13.));
        s.text_styles
            .insert(TextStyle::Button, FontId::proportional(13.));
        s.text_styles.insert(TextStyle::Heading, heading(18.));
        s.text_styles
            .insert(TextStyle::Monospace, FontId::monospace(12.));
        s.text_styles
            .insert(TextStyle::Small, FontId::proportional(11.));
        s.animation_time = 0.12;
        s.spacing.item_spacing = vec2(6., 5.);
        s.spacing.button_padding = vec2(8., 5.);
        s.spacing.interact_size = vec2(24., 23.);
        s.spacing.text_edit_width = 160.;
        s.spacing.window_margin = Margin::same(18);
        s.spacing.icon_spacing = 5.;
        let v = &mut s.visuals;
        v.dark_mode = true;
        v.window_fill = PANEL;
        v.panel_fill = PANEL;
        v.window_stroke = Stroke::new(1., LINE);
        v.extreme_bg_color = SUBTLE;
        v.text_edit_bg_color = Some(SUBTLE);
        v.faint_bg_color = RAISED;
        v.hyperlink_color = BLUE;
        v.selection.bg_fill = color(30, 88, 113);
        v.selection.stroke = Stroke::new(1.6, MINT);
        v.warn_fg_color = GOLD;
        v.error_fg_color = DANGER;
        v.weak_text_color = Some(DIM);
        v.override_text_color = Some(TEXT);
        v.interact_cursor = Some(CursorIcon::PointingHand);
        v.menu_corner_radius = CornerRadius::same(7);
        for (item, fill, stroke, fg) in [
            (&mut v.widgets.noninteractive, PANEL, LINE, DIM),
            (&mut v.widgets.inactive, RAISED, LINE, TEXT),
            (
                &mut v.widgets.hovered,
                color(48, 59, 71),
                color(104, 133, 153),
                TEXT,
            ),
            (&mut v.widgets.active, color(39, 62, 75), MINT, TEXT),
            (&mut v.widgets.open, color(37, 57, 70), BLUE, TEXT),
        ] {
            item.corner_radius = CornerRadius::same(5);
            item.expansion = 0.;
            item.bg_fill = fill;
            item.weak_bg_fill = fill;
            item.bg_stroke = Stroke::new(1., stroke);
            item.fg_stroke = Stroke::new(1.4, fg);
        }
    });
}

pub(super) fn heading(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("heading".into()))
}

pub(super) fn caption(ui: &mut Ui, text: &str) {
    ui.label(
        RichText::new(text)
            .font(heading(10.5))
            .extra_letter_spacing(0.65)
            .color(DIM),
    );
}
// Keep the title and dismiss action on the same baseline in every inspector.
pub(super) fn dialog_header(ui: &mut Ui, icon: &str, title: &str, dismissible: bool) -> bool {
    ui.horizontal(|ui| {
        icon_tile(ui, icon, MINT);
        ui.add_space(3.);
        ui.label(RichText::new(title).font(heading(18.)));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            dismissible
                && tool(ui, "close", "", false)
                    .on_hover_text("Close")
                    .clicked()
        })
        .inner
    })
    .inner
}

pub(super) fn icon_tile(ui: &mut Ui, icon: &str, tint: Color32) {
    let (r, _) = ui.allocate_exact_size(vec2(32., 32.), Sense::hover());
    ui.painter().rect_filled(r, 8, tint.gamma_multiply(0.11));
    glyph(ui, r.center(), 18., icon, tint);
}

pub(super) fn badge(ui: &mut Ui, label: &str, tint: Color32) {
    egui::Frame::NONE
        .fill(tint.gamma_multiply(0.10))
        .corner_radius(5)
        .inner_margin(Margin::symmetric(8, 4))
        .show(ui, |ui| {
            ui.label(RichText::new(label).font(heading(11.5)).color(tint));
        });
}

// Equal columns for related counts. Long values retain their exact number on hover.
pub(super) fn counters(ui: &mut Ui, fields: &[(&str, u64, Color32)]) {
    let columns = ((ui.available_width() / 132.) as usize)
        .max(1)
        .min(fields.len());
    for row in fields.chunks(columns) {
        ui.columns(columns, |cells| {
            for (i, (cell, &(label, count, tint))) in cells.iter_mut().zip(row).enumerate() {
                let origin = cell.cursor().min;
                cell.spacing_mut().item_spacing.y = 3.;
                egui::Frame::NONE
                    .inner_margin(Margin::symmetric(12, 0))
                    .show(cell, |ui| {
                        ui.add(Label::new(RichText::new(label).color(DIM).size(12.5)).truncate())
                            .on_hover_text(label);
                        let value = num(count);
                        ui.add(
                            Label::new(RichText::new(&value).font(heading(21.)).color(tint))
                                .truncate(),
                        )
                        .on_hover_text(value);
                    });
                if i > 0 {
                    cell.painter().vline(
                        origin.x,
                        origin.y + 2. ..=cell.min_rect().bottom() - 2.,
                        Stroke::new(1., LINE),
                    );
                }
            }
        });
    }
}

pub(super) fn notice_strip(ui: &mut Ui, text: &str, color: Color32) {
    egui::Frame::NONE
        .fill(color.gamma_multiply(0.07))
        .inner_margin(12)
        .corner_radius(7)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                let (rect, _) = ui.allocate_exact_size(vec2(18., 18.), Sense::hover());
                glyph(
                    ui,
                    rect.center(),
                    16.,
                    if color == SUCCESS {
                        "check-circle"
                    } else {
                        "alert"
                    },
                    color,
                );
                ui.add_space(2.);
                ui.add(Label::new(RichText::new(text).color(TEXT)).wrap());
            });
        });
}
pub(super) fn button(ui: &mut Ui, label: &str, primary: bool) -> Response {
    tool(ui, "", label, primary)
}
pub(super) fn frame() -> egui::Frame {
    egui::Frame::NONE
        .fill(PANEL)
        .inner_margin(14)
        .stroke(Stroke::new(1., LINE))
}
pub(super) fn tool(ui: &mut Ui, icon: &str, label: &str, primary: bool) -> Response {
    tool_button(ui, icon, label, primary, false)
}
pub(super) fn menu_tool(ui: &mut Ui, icon: &str, label: &str, items: impl FnOnce(&mut Ui)) {
    let toggle = tool_button(ui, icon, label, false, true);
    egui::Popup::menu(&toggle).show(|ui| {
        ui.set_min_width(238.);
        ui.spacing_mut().interact_size.y = 27.;
        items(ui);
    });
}
fn tool_button(ui: &mut Ui, icon: &str, label: &str, primary: bool, menu: bool) -> Response {
    let small = label.is_empty();
    let tint = if primary {
        BG
    } else if icon == "trash" {
        DANGER
    } else {
        TEXT
    };
    let text = ui
        .painter()
        .layout_no_wrap(label.into(), heading(12.5), tint);
    let left = if icon.is_empty() { 0. } else { 21. };
    let w = if small {
        28.
    } else {
        (text.size().x + left + if menu { 39. } else { 20. }).ceil()
    };
    let (r, res) = ui.allocate_exact_size(vec2(w, 28.), Sense::click());
    res.widget_info(|| {
        WidgetInfo::labeled(
            Role::Button,
            ui.is_enabled(),
            if small { icon } else { label },
        )
    });
    if ui.is_rect_visible(r) {
        let p = ui.painter();
        let mix = ui
            .ctx()
            .animate_bool_responsive(res.id, res.hovered() || res.has_focus());
        let (base, hover) = if primary {
            (MINT, color(136, 227, 253))
        } else if small {
            (Color32::TRANSPARENT, LINE)
        } else {
            (RAISED, color(52, 65, 79))
        };
        let fill = base.lerp_to_gamma(hover, mix);
        p.rect_filled(
            r,
            5,
            if res.is_pointer_button_down_on() {
                fill.gamma_multiply(0.79)
            } else {
                fill
            },
        );
        if res.has_focus() || (!small && !primary) {
            p.rect_stroke(
                r,
                5,
                Stroke::new(
                    1.,
                    if res.has_focus() {
                        BLUE
                    } else {
                        LINE.lerp_to_gamma(DIM, mix * 0.55)
                    },
                ),
                StrokeKind::Inside,
            );
        }
        if !icon.is_empty() {
            glyph(
                ui,
                if small {
                    r.center()
                } else {
                    r.left_center() + vec2(17., 0.)
                },
                15.,
                icon,
                if small && icon != "trash" {
                    DIM.lerp_to_gamma(TEXT, mix)
                } else {
                    tint
                },
            );
        }
        if menu {
            glyph(
                ui,
                r.right_center() - vec2(15., 0.),
                12.,
                "chevron-down",
                DIM,
            );
        }
        if !small {
            p.galley(
                r.left_center() + vec2(left + 10., -text.size().y / 2.),
                text,
                tint,
            );
        }
    }
    res.on_hover_cursor(CursorIcon::PointingHand)
}

// Geometry in a 20-point square. Avoid text glyphs for controls and connector symbols.
pub(super) fn glyph(ui: &Ui, center: Pos2, size: f32, name: &str, tint: Color32) {
    let p = ui.painter();
    let s = size / 20.;
    let at = |x: i8, y: i8| center + vec2(x as f32 - 10., y as f32 - 10.) * s;
    let stroke = Stroke::new((s * 1.65).clamp(1., 2.25), tint);
    let line = |pts: &[(i8, i8)]| {
        p.line(pts.iter().map(|&(x, y)| at(x, y)).collect(), stroke);
    };
    let circle = |x, y, rad: f32| {
        p.circle_stroke(at(x, y), rad * s, stroke);
    };
    let rect = |x, y, x1, y1| {
        p.rect_stroke(
            Rect::from_two_pos(at(x, y), at(x1, y1)),
            2,
            stroke,
            StrokeKind::Middle,
        );
    };
    match name {
        "plus" | "new" => {
            line(&[(3, 10), (17, 10)]);
            line(&[(10, 3), (10, 17)]);
        }
        "minus" => line(&[(3, 10), (17, 10)]),
        "x" | "close" => {
            line(&[(5, 5), (15, 15)]);
            line(&[(5, 15), (15, 5)]);
        }
        "folder" | "open" => {
            line(&[(2, 15), (2, 4), (8, 4), (10, 6), (17, 6), (17, 9)]);
            line(&[(2, 16), (5, 9), (19, 9), (16, 16), (2, 16)]);
        }
        "save" | "save-as" => {
            line(&[(3, 3), (14, 3), (17, 6), (17, 17), (3, 17), (3, 3)]);
            line(&[(7, 3), (7, 7), (13, 7), (13, 3)]);
            line(&[(6, 17), (6, 11), (14, 11), (14, 17)]);
        }
        "undo" => {
            line(&[(7, 4), (2, 9), (7, 14)]);
            line(&[(2, 9), (12, 9), (15, 10), (17, 13), (17, 16)]);
        }
        "redo" => {
            line(&[(13, 4), (18, 9), (13, 14)]);
            line(&[(18, 9), (8, 9), (5, 10), (3, 13), (3, 16)]);
        }
        "play" => {
            p.add(Shape::convex_polygon(
                vec![at(5, 2), at(18, 10), at(5, 18)],
                tint,
                Stroke::NONE,
            ));
        }
        "stop" => {
            p.rect_filled(Rect::from_two_pos(at(4, 4), at(16, 16)), 2, tint);
        }
        "check" => line(&[(3, 10), (8, 15), (17, 5)]),
        "check-circle" => {
            circle(10, 10, 8.);
            line(&[(6, 10), (9, 13), (14, 7)]);
        }
        "shield" => {
            line(&[
                (10, 1),
                (17, 4),
                (17, 10),
                (15, 14),
                (10, 18),
                (5, 14),
                (3, 10),
                (3, 4),
                (10, 1),
            ]);
            line(&[(6, 9), (9, 12), (14, 7)]);
        }
        "csv" | "file" => {
            line(&[(4, 2), (11, 2), (16, 7), (16, 18), (4, 18), (4, 2)]);
            line(&[(11, 2), (11, 7), (16, 7)]);
            line(&[(7, 10), (13, 10)]);
            line(&[(7, 14), (12, 14)]);
        }
        "output" => {
            line(&[(2, 12), (2, 17), (18, 17), (18, 12)]);
            line(&[(10, 13), (10, 2)]);
            line(&[(5, 7), (10, 2), (15, 7)]);
        }
        "required" => {
            circle(10, 10, 8.);
            line(&[(10, 5), (10, 11)]);
            circle(10, 14, 0.5);
        }
        "alert" => {
            line(&[(10, 2), (19, 17), (1, 17), (10, 2)]);
            line(&[(10, 7), (10, 11)]);
            circle(10, 14, 0.5);
        }
        "database" => {
            line(&[
                (3, 5),
                (4, 3),
                (10, 2),
                (16, 3),
                (17, 5),
                (16, 7),
                (10, 8),
                (4, 7),
                (3, 5),
                (3, 15),
                (5, 17),
                (10, 18),
                (15, 17),
                (17, 15),
                (17, 5),
            ]);
            line(&[(3, 10), (5, 12), (10, 13), (15, 12), (17, 10)]);
        }
        "cloud" => line(&[
            (5, 16),
            (2, 15),
            (1, 12),
            (2, 9),
            (4, 8),
            (5, 5),
            (8, 3),
            (12, 3),
            (15, 6),
            (15, 8),
            (18, 9),
            (19, 12),
            (18, 15),
            (16, 16),
            (5, 16),
        ]),
        "mail" => {
            rect(2, 4, 18, 16);
            line(&[(2, 5), (10, 11), (18, 5)]);
        }
        "pulse" => line(&[(1, 10), (5, 10), (8, 3), (12, 17), (15, 10), (19, 10)]),
        "archive" => {
            rect(2, 3, 18, 7);
            line(&[(4, 7), (4, 17), (16, 17), (16, 7)]);
            line(&[(8, 11), (12, 11)]);
        }
        "rename" => {
            line(&[(3, 13), (14, 2), (18, 6), (7, 17), (2, 18), (3, 13)]);
            line(&[(11, 5), (15, 9)]);
            line(&[(11, 17), (18, 17)]);
        }
        "filter" => line(&[
            (2, 3),
            (18, 3),
            (12, 10),
            (12, 16),
            (8, 18),
            (8, 10),
            (2, 3),
        ]),
        "agents" => {
            circle(10, 4, 2.5);
            circle(4, 15, 2.5);
            circle(16, 15, 2.5);
            line(&[(10, 7), (10, 10), (4, 10), (4, 12)]);
            line(&[(10, 10), (16, 10), (16, 12)]);
        }
        "audit" => {
            rect(3, 2, 16, 18);
            line(&[(6, 6), (13, 6)]);
            line(&[(6, 10), (8, 10)]);
            line(&[(8, 13), (11, 16), (18, 9)]);
        }
        "map" | "module" => {
            rect(1, 3, 6, 8);
            rect(14, 12, 19, 17);
            line(&[(6, 5), (10, 5), (10, 15), (14, 15)]);
            line(&[(1, 15), (6, 15)]);
            line(&[(14, 5), (19, 5)]);
        }
        "select" | "table" => {
            rect(2, 3, 18, 17);
            line(&[(2, 8), (18, 8)]);
            line(&[(8, 8), (8, 17)]);
            if name == "select" {
                line(&[(13, 8), (13, 17)]);
            } else {
                line(&[(2, 12), (18, 12)]);
            }
        }
        "key" | "lookup" => {
            circle(6, 7, 4.);
            line(&[(9, 10), (17, 18), (19, 16)]);
            line(&[(14, 15), (16, 13)]);
        }
        "link" | "unlink" => {
            line(&[(9, 6), (12, 3), (15, 2), (18, 5), (17, 8), (14, 11)]);
            line(&[(6, 9), (3, 12), (2, 15), (5, 18), (8, 17), (11, 14)]);
            if name == "link" {
                line(&[(7, 13), (13, 7)]);
            } else {
                line(&[(2, 3), (17, 18)]);
            }
        }
        "arrow-left" => {
            line(&[(3, 10), (17, 10)]);
            line(&[(10, 3), (3, 10), (10, 17)]);
        }
        "arrow-right" => {
            line(&[(3, 10), (17, 10)]);
            line(&[(10, 3), (17, 10), (10, 17)]);
        }
        "chevron-right" => line(&[(7, 4), (13, 10), (7, 16)]),
        "chevron-left" => line(&[(13, 4), (7, 10), (13, 16)]),
        "chevron-up" => line(&[(4, 13), (10, 7), (16, 13)]),
        "chevron-down" => line(&[(4, 7), (10, 13), (16, 7)]),
        "trash" => {
            line(&[(2, 5), (18, 5)]);
            line(&[(5, 6), (6, 18), (14, 18), (15, 6)]);
            line(&[(8, 5), (8, 2), (12, 2), (12, 5)]);
            line(&[(10, 9), (10, 15)]);
        }
        "search" | "zoom" => {
            circle(8, 8, 6.);
            line(&[(12, 12), (18, 18)]);
        }
        "settings" => {
            for (y, x) in [(5, 7), (15, 13)] {
                line(&[(2, y), (x - 3, y)]);
                circle(x, y, 3.);
                line(&[(x + 3, y), (18, y)]);
            }
        }
        "layers" => {
            line(&[(1, 6), (10, 2), (19, 6), (10, 10), (1, 6)]);
            line(&[(1, 10), (10, 14), (19, 10)]);
            line(&[(1, 14), (10, 18), (19, 14)]);
        }
        "grid" => {
            for x in [2, 12] {
                for y in [2, 12] {
                    rect(x, y, x + 6, y + 6);
                }
            }
        }
        "fit" => {
            for (x, y, a, b) in [
                (2, 2, 7, 7),
                (18, 2, 13, 7),
                (2, 18, 7, 13),
                (18, 18, 13, 13),
            ] {
                line(&[(a, y), (x, y), (x, b)]);
            }
        }
        "hand" => line(&[
            (3, 10),
            (3, 6),
            (6, 6),
            (6, 3),
            (9, 3),
            (9, 2),
            (12, 2),
            (12, 4),
            (15, 4),
            (15, 6),
            (18, 6),
            (17, 14),
            (14, 18),
            (7, 18),
            (1, 11),
            (3, 10),
            (6, 13),
        ]),
        "wand" => {
            line(&[(2, 16), (13, 5), (16, 8), (5, 19), (2, 16)]);
            line(&[(10, 8), (13, 11)]);
            line(&[(6, 1), (6, 7)]);
            line(&[(3, 4), (9, 4)]);
            line(&[(16, 12), (16, 18)]);
            line(&[(13, 15), (19, 15)]);
        }
        "time" | "clock" => {
            circle(10, 10, 8.);
            line(&[(10, 5), (10, 10), (14, 12)]);
        }
        "speed" => {
            line(&[
                (2, 15),
                (2, 10),
                (4, 6),
                (8, 4),
                (12, 4),
                (16, 6),
                (18, 10),
                (18, 15),
            ]);
            circle(10, 13, 1.5);
            line(&[(11, 12), (15, 8)]);
        }
        "left-panel" | "right-panel" => {
            rect(2, 3, 18, 17);
            let x = if name == "left-panel" { 8 } else { 12 };
            line(&[(x, 3), (x, 17)]);
        }
        "arrange" => {
            rect(1, 7, 7, 13);
            rect(13, 7, 19, 13);
            line(&[(7, 10), (13, 10)]);
            line(&[(3, 2), (17, 2)]);
            line(&[(3, 18), (17, 18)]);
        }
        _ => {
            p.circle_filled(center, 3. * s, tint);
        }
    }
}
