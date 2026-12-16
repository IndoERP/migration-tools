//! Editable draft. Cancel drops all changes without mutating the canvas.
use super::catalog::TEMPLATES;
use super::*;
use crate::table::{Pager, group, select};
use erp_flow_core::{Field, Mapping};
use std::collections::{BTreeMap, HashSet};

const TRANSFORMS: [&str; 8] = [
    "copy", "trim", "upper", "lower", "integer", "decimal", "boolean", "date",
];
const ROW: f32 = 42.;
const CONTROL: f32 = 28.;
const FILTERS: &[&str] = &[
    "All fields",
    "Needs attention",
    "Ready",
    "Required",
    "Optional",
    "Constants",
];
const GROUPS: &[&str] = &["No grouping", "By status", "By requirement", "By transform"];

pub(super) struct Editor {
    node: Node,
    mapping: Mapping,
    headers: Result<Vec<String>, String>,
    template: usize,
    confirm_replace: bool,
    scroll_to: Option<usize>,
    list: FieldList,
    pager: Pager,
}

#[derive(Default)]
struct FieldList {
    query: String,
    filter: usize,
    grouping: usize,
    // Keep a text editor mounted while typing a value that changes its status.
    editing: Option<(usize, &'static str)>,
}

impl FieldList {
    fn controls(&mut self, ui: &mut Ui) -> bool {
        let mut changed = false;
        ui.horizontal(|ui| {
            let width = (ui.available_width() - 413.).max(190.);
            changed |= ui
                .add(
                    TextEdit::singleline(&mut self.query)
                        .desired_width(width)
                        .hint_text("Search source, target or transform"),
                )
                .changed();
            changed |= select(ui, "field-filter", &mut self.filter, FILTERS, 143.);
            changed |= select(ui, "field-group", &mut self.grouping, GROUPS, 143.);
            if tool(ui, "redo", "Reset", false).clicked() {
                *self = Self::default();
                changed = true;
            }
        });
        if changed {
            self.editing = None;
        }
        changed
    }

    fn rows(
        &self,
        fields: &[Field],
        issues: &[Option<&str>],
    ) -> BTreeMap<&'static str, Vec<usize>> {
        let mut groups = BTreeMap::<_, Vec<_>>::new();
        let query = self.query.trim().to_lowercase();
        for (i, field) in fields.iter().enumerate() {
            if let Some((id, name)) = self.editing
                && id == i
            {
                groups.entry(name).or_default().push(i);
                continue;
            }
            let status = if issues[i].is_some() {
                "Needs attention"
            } else {
                "Ready"
            };
            let required = if field.required {
                "Required"
            } else {
                "Optional"
            };
            let matches = match FILTERS[self.filter] {
                "All fields" => true,
                "Constants" => field.source.is_empty() && !field.fallback.is_empty(),
                value => value == status || value == required,
            };
            if !matches {
                continue;
            }
            if !query.is_empty()
                && ![&field.source, &field.target, &field.transform]
                    .iter()
                    .any(|s| s.to_lowercase().contains(&query))
            {
                continue;
            }
            let name = match GROUPS[self.grouping] {
                "By status" => status,
                "By requirement" => required,
                "By transform" => TRANSFORMS
                    .into_iter()
                    .find(|v| *v == field.transform)
                    .unwrap_or("Unknown transform"),
                _ => "",
            };
            groups.entry(name).or_default().push(i);
        }
        groups
    }
}

enum FieldAction {
    Editing,
    Move(usize),
    Remove,
}

fn match_header(target: &str, headers: &[String]) -> Option<String> {
    headers
        .iter()
        .find(|s| *s == target)
        .or_else(|| {
            headers
                .iter()
                .find(|s| target == "external_id" && *s == "id")
        })
        .cloned()
}

fn preset(index: usize, headers: Option<&[String]>) -> Mapping {
    let template = &TEMPLATES[index];
    let fields = template
        .fields
        .iter()
        .filter_map(|&(target, required, transform)| {
            let source = match headers {
                None => target.to_owned(),
                Some(columns) => match match_header(target, columns) {
                    Some(name) => name,
                    None if required => String::new(),
                    None => return None,
                },
            };
            Some(Field {
                source,
                target: target.into(),
                required,
                transform: transform.into(),
                ..Field::default()
            })
        })
        .collect();
    Mapping {
        module: template.module.into(),
        fields,
    }
}

fn auto_map(fields: &mut [Field], headers: &[String]) {
    for field in fields {
        if field.source.is_empty()
            && field.fallback.is_empty()
            && let Some(source) = match_header(&field.target, headers)
        {
            field.source = source;
        }
    }
}

fn add_unmapped(fields: &mut Vec<Field>, headers: &[String]) {
    auto_map(fields, headers);
    let used: HashSet<_> = fields
        .iter()
        .flat_map(|f| [f.source.as_str(), f.target.as_str()])
        .collect();
    let additions: Vec<_> = headers
        .iter()
        .filter(|h| !used.contains(h.as_str()))
        .map(|h| Field {
            source: h.clone(),
            target: h.clone(),
            ..Field::default()
        })
        .collect();
    fields.extend(additions);
}

fn identifier(text: &str) -> bool {
    let mut chars = text.bytes();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

fn is_key(field: &Field) -> bool {
    matches!(field.target.as_str(), "id" | "external_id")
}

// The project bridge needs one stable key. Keep draft edits possible while
// showing the same requirements, even before a CSV has been attached.
fn field_issues(mapping: &Mapping, headers: Option<&[String]>) -> Vec<Option<&'static str>> {
    let mut targets = HashSet::new();
    let columns = headers.map(|names| names.iter().collect::<HashSet<_>>());
    let mut seen_key = false;
    let mut issues = Vec::with_capacity(mapping.fields.len());
    for field in &mapping.fields {
        let key = is_key(field);
        let duplicate_key = key && seen_key;
        seen_key |= key;
        let reason = if !identifier(&field.target) {
            Some(
                "Start the field name with a letter or underscore. Use only letters, digits and underscores.",
            )
        } else if !targets.insert(&field.target) {
            Some("This target already has a mapping.")
        } else if duplicate_key {
            Some("Use only one key target, either external_id or id.")
        } else if key && field.source.trim().is_empty() {
            Some("Choose a stable source column for the key.")
        } else if field.source.trim().is_empty()
            && (!field.source.is_empty() || field.fallback.trim().is_empty())
        {
            Some("Choose a source or enter a constant in Fallback.")
        } else if !field.source.is_empty()
            && columns
                .as_ref()
                .is_some_and(|names| !names.contains(&field.source))
        {
            Some("This source column is unavailable. Choose another column or remove this field.")
        } else if key && !field.required {
            Some("Mark the key as required.")
        } else if key && !field.fallback.is_empty() {
            Some("Clear the fallback for the key.")
        } else if !TRANSFORMS.contains(&field.transform.as_str()) {
            Some("Choose a supported transform.")
        } else {
            None
        };
        issues.push(reason);
    }
    issues
}

impl Editor {
    pub(super) fn new(node: &Node, headers: Result<Vec<String>, String>) -> Self {
        let mut node = node.clone();
        let mapping = node.mapping.take().unwrap_or_default();
        let template = TEMPLATES
            .iter()
            .position(|t| t.model == node.key)
            .unwrap_or(TEMPLATES.len() - 1);
        Self {
            node,
            mapping,
            headers,
            template,
            confirm_replace: false,
            scroll_to: None,
            list: FieldList::default(),
            pager: Pager::default(),
        }
    }

    fn load(&mut self) {
        self.mapping = preset(self.template, self.headers.as_deref().ok());
        self.node.key = TEMPLATES[self.template].model.into();
        self.node.value.clear();
        self.scroll_to = Some(0);
        self.confirm_replace = false;
    }

    fn setup(&mut self, ui: &mut Ui) {
        let width = ui.available_width() - 2. * ui.spacing().item_spacing.x;
        let template = (width * 0.37).clamp(350., 440.);
        let module = ((width - template) * 0.4).floor();
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(vec2(template, 48.), Layout::top_down(Align::Min), |ui| {
                ui.set_min_width(template);
                caption(ui, "STARTING TEMPLATE");
                ui.horizontal(|ui| {
                    picker(
                        ui,
                        "preset",
                        template - 138.,
                        RichText::new(TEMPLATES[self.template].label),
                        |ui| {
                            for (i, t) in TEMPLATES.iter().enumerate() {
                                let hint = if t.model.is_empty() {
                                    "Start with a key and enter your own target."
                                } else {
                                    t.model
                                };
                                if ui
                                    .selectable_value(&mut self.template, i, t.label)
                                    .on_hover_text(hint)
                                    .changed()
                                {
                                    self.confirm_replace = false;
                                }
                            }
                        },
                    );
                    if tool(ui, "layers", "Use template", false)
                        .on_hover_text("Load required fields and matching optional columns.")
                        .clicked()
                    {
                        if self.mapping.fields.is_empty()
                            && self.mapping.module.is_empty()
                            && self.node.key.is_empty()
                        {
                            self.load();
                        } else {
                            self.confirm_replace = true;
                        }
                    }
                });
            });
            for (width, label, value, hint) in [
                (
                    module,
                    "TARGET MODULE",
                    &mut self.mapping.module,
                    "e.g. base",
                ),
                (
                    width - template - module,
                    "TARGET MODEL",
                    &mut self.node.key,
                    "e.g. res.partner",
                ),
            ] {
                ui.allocate_ui_with_layout(vec2(width, 48.), Layout::top_down(Align::Min), |ui| {
                    caption(ui, label);
                    entry(ui, width, value, hint);
                });
            }
        });
        if self.confirm_replace {
            ui.add_space(4.);
            ui.horizontal(|ui| {
                icon(ui, "alert", GOLD);
                ui.colored_label(
                    GOLD,
                    format!(
                        "Replace this draft with the {} template?",
                        TEMPLATES[self.template].label
                    ),
                );
                if button(ui, "Replace", false).clicked() {
                    self.load()
                }
                if button(ui, "Keep draft", false).clicked() {
                    self.confirm_replace = false
                }
            });
        }
    }

    fn actions(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            icon(ui, "table", BLUE);
            ui.label(RichText::new("Field mapping").font(chrome::heading(14.)));
            let fields = &self.mapping.fields;
            let required = fields.iter().filter(|f| f.required).count();
            ui.colored_label(
                DIM,
                format!(
                    "{} field{}  ·  {required} required",
                    fields.len(),
                    if fields.len() == 1 { "" } else { "s" }
                ),
            );
            if let Ok(headers) = &self.headers {
                ui.colored_label(
                    BLUE,
                    format!(
                        "{} source column{}",
                        headers.len(),
                        if headers.len() == 1 { "" } else { "s" }
                    ),
                );
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if tool(ui, "plus", "Add field", false).clicked() {
                    self.scroll_to = Some(self.mapping.fields.len());
                    self.mapping.fields.push(Field::default());
                }
                if let Ok(headers) = &self.headers {
                    if tool(ui, "layers", "Add unmapped", false)
                        .on_hover_text(
                            "Include unused columns by name. Review private fields before running.",
                        )
                        .clicked()
                    {
                        let start = self.mapping.fields.len();
                        add_unmapped(&mut self.mapping.fields, headers);
                        if start < self.mapping.fields.len() {
                            self.scroll_to = Some(start);
                        }
                    }
                    if tool(ui, "wand", "Auto-map", false)
                        .on_hover_text(
                            "Fill empty sources by name. Use id for external_id if needed.",
                        )
                        .clicked()
                    {
                        auto_map(&mut self.mapping.fields, headers)
                    }
                }
            });
        });
    }

    fn table(&mut self, ui: &mut Ui) {
        let focus = self.scroll_to.take();
        if let Some(index) = focus {
            self.list = FieldList::default();
            self.pager.reveal(index);
        }
        let changed = self.list.controls(ui);
        if changed {
            self.pager.reset();
        }
        let headers = self.headers.as_deref().ok();
        let issues = field_issues(&self.mapping, headers);
        let count = self.mapping.fields.len();
        let groups = self.list.rows(&self.mapping.fields, &issues);
        let total = groups.values().map(Vec::len).sum();
        let page = self.pager.page();
        let range = self.pager.range(ui, total);
        self.list.editing = None;
        let width = ui.available_width();
        ui.spacing_mut().item_spacing.y = 0.;
        let (header, _) = ui.allocate_exact_size(vec2(width, 32.), Sense::hover());
        ui.painter().rect_filled(header, 3, RAISED);
        for (rect, title) in columns(header).into_iter().zip([
            "#",
            "SOURCE COLUMN",
            "",
            "TARGET FIELD",
            "TRANSFORM",
            "FALLBACK",
            "REQUIRED",
            "ACTIONS",
        ]) {
            if !title.is_empty() {
                caption(&mut cell(ui, rect), title);
            }
        }

        let footer = if headers.is_some() { 72. } else { 94. };
        let height = (ui.available_height() - footer).max(ROW * 2.);
        let mut scroll = ScrollArea::vertical()
            .max_height(height)
            .auto_shrink([false, false]);
        if changed || page != self.pager.page() || focus.is_some() {
            let offset = focus
                .filter(|i| range.contains(i))
                .map_or(0, |i| i - range.start);
            scroll = scroll.vertical_scroll_offset(offset as f32 * ROW);
        }
        let mut change = None;
        if total == 0 {
            let (area, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
            glyph(ui, area.center() - vec2(0., 19.), 24., "map", DIM);
            ui.painter().text(
                area.center() + vec2(0., 13.),
                Align2::CENTER_CENTER,
                if count == 0 {
                    "Use a template or add a field to start mapping."
                } else {
                    "No fields match these filters."
                },
                FontId::proportional(14.),
                DIM,
            );
        } else {
            scroll.show(ui, |ui| {
                let mut offset = 0;
                for (name, indices) in groups {
                    let start = range.start.saturating_sub(offset);
                    let end = range.end.saturating_sub(offset).min(indices.len());
                    offset += indices.len();
                    if start >= end {
                        continue;
                    }
                    if !name.is_empty() {
                        group(ui, name, indices.len());
                    }
                    for pos in start..end {
                        let i = indices[pos];
                        ui.push_id(i, |ui| {
                            let (rect, _) =
                                ui.allocate_exact_size(vec2(width, ROW), Sense::hover());
                            match field_row(
                                ui,
                                rect,
                                &mut self.mapping.fields[i],
                                headers,
                                issues[i],
                                i,
                                [
                                    pos.checked_sub(1).map(|j| indices[j]),
                                    indices.get(pos + 1).copied(),
                                ],
                            ) {
                                Some(FieldAction::Editing) => self.list.editing = Some((i, name)),
                                Some(action) => change = Some((i, action)),
                                None => {}
                            }
                        });
                    }
                }
            });
        }
        if let Some((i, action)) = change {
            self.list.editing = None;
            if let FieldAction::Move(j) = action {
                self.mapping.fields.swap(i, j)
            } else {
                self.mapping.fields.remove(i);
            }
        }
        ui.spacing_mut().item_spacing.y = 3.;
        ui.add_space(5.);
        ui.separator();
        ui.horizontal(|ui| {
            ui.set_min_height(CONTROL);
            if !identifier(&self.mapping.module) || !self.node.key.split('.').all(identifier) {
                icon(ui, "alert", GOLD);
                ui.colored_label(GOLD, "Enter the technical module and model names.");
            } else if count == 0 {
                icon(ui, "alert", GOLD);
                ui.colored_label(GOLD, "No fields mapped.");
            } else if let Some((index, reason)) = issues
                .iter()
                .enumerate()
                .find_map(|(i, reason)| reason.map(|r| (i, r)))
            {
                icon(ui, "alert", GOLD);
                ui.colored_label(GOLD, format!("Field {}  ·  {reason}", index + 1));
                if button(ui, "Show field", false).clicked() {
                    self.scroll_to = Some(index);
                }
            } else if !self.mapping.fields.iter().any(is_key) {
                icon(ui, "key", GOLD);
                ui.colored_label(
                    GOLD,
                    "CSV review only. To prepare an ERP import, map a required column to external_id or id without a fallback.",
                );
            } else {
                icon(ui, "check", MINT);
                ui.colored_label(MINT, "Mapping configured");
                ui.colored_label(DIM, "Run Validate on the canvas to check the rows.");
            }
        });
        if let Err(reason) = &self.headers {
            ui.add(
                Label::new(RichText::new(format!("Manual entry  ·  {reason}")).color(GOLD))
                    .truncate(),
            );
        }
        ui.label(RichText::new("Leave the source blank for a constant. Fallbacks are saved in plain text in the job file.").color(DIM).size(12.));
    }

    pub(super) fn show(&mut self, ui: &mut Ui) -> Option<Option<Node>> {
        let mut result = None;
        ui.spacing_mut().item_spacing = vec2(10., 5.);
        ui.spacing_mut().interact_size.y = CONTROL;
        egui::Frame::NONE.inner_margin(16).show(ui, |ui| {
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(vec2(32., 32.), Sense::hover());
                ui.painter().rect_filled(rect, 5, MINT.gamma_multiply(0.12));
                glyph(ui, rect.center(), 19., "map", MINT);
                ui.label(RichText::new("Module mapping").font(chrome::heading(18.)));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if tool(ui, "check", "Apply mapping", true).clicked() {
                        let mut node = self.node.clone();
                        node.mapping = Some(self.mapping.clone());
                        result = Some(Some(node));
                    }
                    if button(ui, "Cancel", false).clicked() {
                        result = Some(None);
                    }
                });
            });
            ui.add_space(6.);
            frame()
                .corner_radius(6)
                .inner_margin(12)
                .show(ui, |ui| self.setup(ui));
            ui.add_space(5.);
            frame().corner_radius(6).inner_margin(12).show(ui, |ui| {
                self.actions(ui);
                ui.add_space(5.);
                self.table(ui);
            });
        });
        result
    }
}

fn field_row(
    ui: &mut Ui,
    rect: Rect,
    field: &mut Field,
    headers: Option<&[String]>,
    warning: Option<&str>,
    i: usize,
    neighbours: [Option<usize>; 2],
) -> Option<FieldAction> {
    let [
        number,
        source,
        arrow,
        target,
        transform,
        fallback,
        required,
        actions,
    ] = columns(rect);
    let key = is_key(field);
    let hovered = ui.rect_contains_pointer(rect);
    let fill = if hovered {
        RAISED
    } else if warning.is_some() {
        GOLD.gamma_multiply(0.055)
    } else if i.is_multiple_of(2) {
        PANEL
    } else {
        SUBTLE
    };
    ui.painter().rect_filled(rect, 0, fill);
    ui.painter()
        .hline(rect.x_range(), rect.bottom(), Stroke::new(1., LINE));
    ui.painter().text(
        number.left_center(),
        Align2::LEFT_CENTER,
        format!("{:02}", i + 1),
        FontId::monospace(11.),
        DIM,
    );
    let (mark, tint, hint) = if let Some(reason) = warning {
        ("alert", GOLD, reason)
    } else if key {
        ("key", MINT, "Required source key")
    } else if field.source.is_empty() {
        ("layers", LILAC, "Constant value")
    } else {
        ("check", DIM, "Source assigned")
    };
    let center = number.right_center() - vec2(8., 0.);
    glyph(ui, center, 14., mark, tint);
    ui.interact(number, ui.make_persistent_id("status"), Sense::hover())
        .on_hover_text(hint);
    let mut input = cell(ui, source);
    let edit_width = source.width() - if headers.is_some() { 36. } else { 0. };
    let mut focused = entry(&mut input, edit_width, &mut field.source, "Source column");
    if let Some(names) = headers {
        picker(&mut input, "source", 32., RichText::new(""), |ui| {
            ui.set_min_width(source.width().max(170.));
            if ui
                .selectable_label(field.source.is_empty(), "Use constant")
                .clicked()
            {
                field.source.clear();
            }
            ui.separator();
            for name in names {
                if ui.selectable_label(&field.source == name, name).clicked() {
                    field.source.clone_from(name)
                }
            }
        })
        .on_hover_text("Choose a source column or use a constant");
    }
    glyph(
        ui,
        arrow.center(),
        16.,
        "arrow-right",
        if warning.is_some() { GOLD } else { MINT },
    );
    focused |= entry(
        &mut cell(ui, target),
        target.width(),
        &mut field.target,
        "Technical name",
    );
    picker(
        &mut cell(ui, transform),
        "transform",
        transform.width(),
        RichText::new(&field.transform).monospace().color(LILAC),
        |ui| {
            for transform in TRANSFORMS {
                if ui
                    .selectable_label(field.transform == transform, transform)
                    .clicked()
                {
                    field.transform = transform.into();
                }
            }
        },
    );
    let hint = if field.source.is_empty() {
        "Constant"
    } else {
        "If blank"
    };
    focused |= entry(
        &mut cell(ui, fallback),
        fallback.width(),
        &mut field.fallback,
        hint,
    );
    let mut flag = cell(ui, required);
    flag.add_space(19.);
    flag.checkbox(&mut field.required, "")
        .on_hover_text("Reject blank values after applying the fallback");
    let mut buttons = cell(ui, actions);
    buttons.spacing_mut().item_spacing.x = 2.;
    for (name, hint, action) in [
        (
            "chevron-up",
            "Move up",
            neighbours[0].map(FieldAction::Move),
        ),
        (
            "chevron-down",
            "Move down",
            neighbours[1].map(FieldAction::Move),
        ),
        ("trash", "Remove field", Some(FieldAction::Remove)),
    ] {
        if buttons
            .add_enabled_ui(action.is_some(), |ui| tool(ui, name, "", false))
            .inner
            .on_hover_text(hint)
            .clicked()
        {
            return action;
        }
    }
    focused.then_some(FieldAction::Editing)
}

fn icon(ui: &mut Ui, name: &str, tint: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(16., 16.), Sense::hover());
    glyph(ui, rect.center(), 16., name, tint);
}

fn picker(
    ui: &mut Ui,
    id: &str,
    width: f32,
    selected: RichText,
    items: impl FnOnce(&mut Ui),
) -> Response {
    ComboBox::from_id_salt(id)
        .width(width)
        .selected_text(selected)
        .truncate()
        .icon(|ui, rect, _, open| {
            glyph(
                ui,
                rect.center(),
                13.,
                if open { "chevron-up" } else { "chevron-down" },
                DIM,
            );
        })
        .show_ui(ui, items)
        .response
}

fn entry(ui: &mut Ui, width: f32, value: &mut String, hint: &str) -> bool {
    ui.add_sized(
        [width, CONTROL],
        TextEdit::singleline(value)
            .font(FontId::monospace(12.5))
            .margin(Margin::symmetric(7, 3))
            .align(Align2::LEFT_CENTER)
            .hint_text(hint),
    )
    .has_focus()
}

// Use the same column edges for the fixed header and the virtualized rows.
// Leave the right gutter free for the scrollbar, even when it fades out.
fn columns(row: Rect) -> [Rect; 8] {
    let transform = (row.width() * 0.12).round().clamp(114., 160.);
    let fixed = 48. + 16. + transform + 74. + 88.;
    let flex = row.width() - fixed - 10. - 18. - 7. * 8.;
    let source = (flex * 0.39).round();
    let target = (flex * 0.34).round();
    let mut x = row.left() + 10.;
    [
        48.,
        source,
        16.,
        target,
        transform,
        flex - source - target,
        74.,
        88.,
    ]
    .map(|width| {
        let rect = Rect::from_min_size(pos2(x, row.top()), vec2(width, row.height()));
        x += width + 8.;
        rect
    })
}

fn cell(ui: &mut Ui, rect: Rect) -> Ui {
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(rect)
            .layout(Layout::left_to_right(Align::Center)),
    );
    child.spacing_mut().item_spacing = vec2(4., 2.);
    child.spacing_mut().button_padding.x = 5.;
    child.spacing_mut().interact_size.x = 20.;
    child
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn grouped_search_keeps_original_indices_and_checks_the_full_mapping() {
        let mut mapping = preset(0, Some(&headers(&["id", "email"])));
        let mut list = FieldList {
            grouping: 2,
            query: " E ".into(),
            ..FieldList::default()
        };
        let issues = field_issues(&mapping, None);
        let groups = list.rows(&mapping.fields, &issues);
        assert_eq!(groups["Required"], [0, 1]);
        assert_eq!(groups["Optional"], [2]);
        list.filter = 1;
        assert_eq!(list.rows(&mapping.fields, &issues)["Required"], [1]);
        mapping.fields[1].source = "full_name".into();
        let issues = field_issues(&mapping, None);
        list.editing = Some((1, "Required"));
        assert_eq!(list.rows(&mapping.fields, &issues)["Required"], [1]);
        list.editing = None;
        assert!(list.rows(&mapping.fields, &issues).is_empty());
    }

    #[test]
    fn constant_filter_and_transform_groups_keep_source_order() {
        let mut fields = vec![Field::default(); 25];
        for (i, f) in fields.iter_mut().enumerate() {
            f.transform = if i % 2 == 0 { "trim" } else { "lower" }.into();
            f.fallback = "value".into();
        }
        fields[0].source = "name".into();
        let list = FieldList {
            filter: 5,
            grouping: 3,
            ..FieldList::default()
        };
        let groups = list.rows(&fields, &[None; 25]);
        assert_eq!(groups["trim"].len(), 12);
        assert_eq!(groups["trim"][10..], [22, 24]);
        assert_eq!(groups["lower"].len(), 12);
    }

    #[test]
    fn contact_template_keeps_required_fields_and_only_available_optionals() {
        let columns = headers(&["id", "email", "unknown"]);
        let mapping = preset(0, Some(&columns));
        assert_eq!(mapping.fields.len(), 3);
        assert_eq!(mapping.fields[0].source, "id");
        assert_eq!(mapping.fields[0].target, "external_id");
        assert_eq!(mapping.fields[1].target, "name");
        assert!(mapping.fields[1].source.is_empty());
        assert!(mapping.fields[1].required);
        assert_eq!(mapping.fields[2].target, "email");
        assert!(field_issues(&mapping, Some(&columns))[1].is_some());
        assert_eq!(preset(0, None).fields.len(), TEMPLATES[0].fields.len());
    }

    #[test]
    fn automatic_matches_keep_existing_sources_and_constants() {
        let mut fields = vec![
            Field {
                target: "external_id".into(),
                ..Field::default()
            },
            Field {
                target: "name".into(),
                source: "full_name".into(),
                ..Field::default()
            },
            Field {
                target: "active".into(),
                fallback: "true".into(),
                ..Field::default()
            },
        ];
        auto_map(
            &mut fields,
            &headers(&["id", "name", "active", "external_id"]),
        );
        assert_eq!(fields[0].source, "external_id");
        assert_eq!(fields[1].source, "full_name");
        assert!(fields[2].source.is_empty());
        assert_eq!(fields[2].fallback, "true");
    }

    #[test]
    fn custom_sources_can_be_added_once_and_duplicate_targets_are_flagged() {
        let columns = headers(&["id", "x_ref", "x_cost"]);
        let mut draft = preset(TEMPLATES.len() - 1, Some(&columns));
        add_unmapped(&mut draft.fields, &columns);
        add_unmapped(&mut draft.fields, &columns);
        assert_eq!(draft.fields.len(), 3);
        assert!(
            field_issues(&draft, Some(&columns))
                .iter()
                .all(Option::is_none)
        );
        draft.fields[2].target = "x_ref".into();
        assert_eq!(
            field_issues(&draft, Some(&columns))[2],
            Some("This target already has a mapping.")
        );
    }

    #[test]
    fn key_requires_one_source_without_a_fallback() {
        let mut draft = preset(TEMPLATES.len() - 1, None);
        draft.fields[0].source = "ref".into();
        assert_eq!(field_issues(&draft, None), [None]);
        draft.fields[0].required = false;
        assert_eq!(
            field_issues(&draft, None)[0],
            Some("Mark the key as required.")
        );
        draft.fields[0].required = true;
        draft.fields[0].fallback = "constant".into();
        assert_eq!(
            field_issues(&draft, None)[0],
            Some("Clear the fallback for the key.")
        );
        draft.fields[0].source.clear();
        assert_eq!(
            field_issues(&draft, None)[0],
            Some("Choose a stable source column for the key.")
        );
        draft.fields[0].source = "ref".into();
        draft.fields[0].fallback.clear();
        let mut other = draft.fields[0].clone();
        other.target = "id".into();
        draft.fields.push(other);
        assert_eq!(
            field_issues(&draft, None),
            [
                None,
                Some("Use only one key target, either external_id or id.")
            ]
        );
    }

    #[test]
    fn highlights_each_problem_and_accepts_non_key_constants() {
        let columns = headers(&["ref"]);
        let mut draft = preset(0, Some(&columns));
        draft.fields[0].source = "missing".into();
        let issues = field_issues(&draft, Some(&columns));
        assert!(issues[0].is_some() && issues[1].is_some());
        draft.fields[0].source = "ref".into();
        draft.fields[1].fallback = "Example".into();
        assert_eq!(
            field_issues(&draft, Some(&columns)),
            vec![None; draft.fields.len()]
        );
        draft.fields[1].source = "  ".into();
        assert!(field_issues(&draft, None)[1].is_some());
    }

    #[test]
    fn fixed_header_tracks_rows_and_leaves_room_for_controls() {
        for width in [1040., 1360., 1920.] {
            let row = Rect::from_min_size(pos2(29., 220.), vec2(width - 58., ROW));
            let cells = columns(row);
            let header = columns(Rect::from_min_size(pos2(29., 188.), vec2(width - 58., 32.)));
            for (title, value) in header.iter().zip(cells) {
                assert_eq!(title.x_range(), value.x_range());
            }
            assert!(
                cells
                    .windows(2)
                    .all(|pair| pair[0].right() < pair[1].left())
            );
            assert!(cells[1].width() >= 170.);
            assert!(cells[3].width() >= 150.);
            assert!(cells[5].width() >= 120.);
            assert!(cells[7].width() >= 3. * CONTROL + 4.);
            assert!(cells[7].right() <= row.right() - 16.);
        }
    }
}
