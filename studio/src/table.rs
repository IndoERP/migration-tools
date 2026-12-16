//! Display state only. All job and record identities stay in the source slice.
use super::*;
use std::ops::Range;

#[derive(Clone, Debug)]
pub(super) struct Pager {
    page: usize,
    size: usize,
}
impl Default for Pager {
    fn default() -> Self {
        Self { page: 0, size: 10 }
    }
}

impl Pager {
    pub(super) fn reset(&mut self) {
        self.page = 0;
    }
    pub(super) fn reveal(&mut self, index: usize) {
        self.page = index / self.size;
    }
    pub(super) fn page(&self) -> usize {
        self.page
    }
    fn slice(&mut self, total: usize) -> Range<usize> {
        self.page = self.page.min(total.saturating_sub(1) / self.size);
        let first = self.page * self.size;
        first..first.saturating_add(self.size).min(total)
    }
    pub(super) fn range(&mut self, ui: &mut Ui, total: usize) -> Range<usize> {
        let current = self.slice(total);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 5.;
            let old_size = self.size;
            ComboBox::from_id_salt("page-size")
                .width(66.)
                .selected_text(format!("{} rows", self.size))
                .show_ui(ui, |ui| {
                    for size in [5, 10, 25, 50, 100] {
                        ui.selectable_value(&mut self.size, size, format!("{size} rows"));
                    }
                });
            if self.size != old_size {
                self.reveal(current.start);
            }
            let range = self.slice(total);
            ui.label(
                RichText::new(if total == 0 {
                    "No results".into()
                } else {
                    format!(
                        "{}–{} of {}",
                        num(range.start as u64 + 1),
                        num(range.end as u64),
                        num(total as u64)
                    )
                })
                .color(DIM)
                .size(12.),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add_enabled_ui(range.end < total, |ui| tool(ui, "chevron-right", "", false))
                    .inner
                    .on_hover_text("Next page")
                    .clicked()
                {
                    self.page += 1;
                }
                let pages = total.div_ceil(self.size).max(1);
                ui.label(RichText::new(format!("/ {pages}")).color(DIM).size(12.));
                let mut page = self.page + 1;
                if ui
                    .add_enabled(
                        pages > 1,
                        DragValue::new(&mut page).range(1..=pages).speed(0.15),
                    )
                    .on_hover_text("Jump to page")
                    .changed()
                {
                    self.page = page - 1;
                }
                if ui
                    .add_enabled_ui(self.page > 0, |ui| tool(ui, "chevron-left", "", false))
                    .inner
                    .on_hover_text("Previous page")
                    .clicked()
                {
                    self.page = self.page.saturating_sub(1);
                }
            });
        });
        self.slice(total)
    }
}

pub(super) fn group(ui: &mut Ui, name: &str, count: usize) {
    let (r, response) = ui.allocate_exact_size(vec2(ui.available_width(), 25.), Sense::hover());
    if ui.is_rect_visible(r) {
        let p = ui.painter();
        p.rect_filled(r, 4, RAISED);
        p.rect_filled(Rect::from_min_size(r.min, vec2(3., r.height())), 2, MINT);
        p.text(
            r.right_center() - vec2(10., 0.),
            Align2::RIGHT_CENTER,
            num(count as u64),
            heading(12.),
            TEXT,
        );
        let mut clip = r.intersect(ui.clip_rect());
        clip.max.x = clip.max.x.min(r.right() - 68.);
        p.with_clip_rect(clip).text(
            r.left_center() + vec2(11., 0.),
            Align2::LEFT_CENTER,
            name,
            heading(12.),
            MINT,
        );
        response.on_hover_text(format!("{name} · {count} across all pages"));
    }
}

pub(super) fn select(
    ui: &mut Ui,
    id: &str,
    index: &mut usize,
    labels: &[&str],
    width: f32,
) -> bool {
    let old = *index;
    ComboBox::from_id_salt(id)
        .width(width)
        .selected_text(labels[old])
        .show_ui(ui, |ui| {
            for (i, label) in labels.iter().enumerate() {
                ui.selectable_value(index, i, *label);
            }
        });
    old != *index
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pointer_paging_fits_a_narrow_panel_and_updates_slice_on_click() {
        let ctx = Context::default();
        theme(&ctx);
        let mut pager = Pager::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(388., 90.));
        let mut frame = |events| {
            let mut range = 0..0;
            let output = ctx.run_ui(
                RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ui| {
                    range = pager.range(ui, 65);
                },
            );
            let mut labels = Vec::new();
            for s in &output.shapes {
                if let Shape::Text(t) = &s.shape {
                    let rect = Rect::from_min_size(t.pos, t.galley.size());
                    assert!(screen.contains_rect(rect), "{rect:?}");
                    labels.push(t.galley.text().to_owned());
                }
            }
            output.drop_without_applying_deltas();
            (range, labels)
        };
        assert_eq!(frame(vec![]).0, 0..10);
        let pos = pos2(screen.right() - 14., 14.);
        frame(vec![Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            frame(vec![Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            }]);
        }
        let (range, labels) = frame(vec![]);
        assert_eq!(range, 10..20);
        assert!(labels.iter().any(|label| label == "11–20 of 65"));
    }

    #[test]
    fn page_bounds_follow_filtered_rows_without_empty_tail() {
        let mut p = Pager::default();
        assert_eq!(p.slice(0), 0..0);
        p.reveal(10);
        assert_eq!(p.slice(11), 10..11);
        assert_eq!(p.slice(10), 0..10);
        p.reveal(64);
        assert_eq!(p.slice(65), 60..65);
        p.reset();
        assert_eq!(p.slice(65), 0..10);
        p.reveal(usize::MAX);
        assert_eq!(p.slice(0), 0..0);
    }
}
