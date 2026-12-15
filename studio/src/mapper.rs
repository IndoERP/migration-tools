//! Editable draft. Cancel drops all changes without mutating the canvas.
use super::catalog::TEMPLATES;
use super::*;
use erp_flow_core::{Field, Mapping};
use std::collections::HashSet;

const TRANSFORMS: [&str; 8] = [
    "copy", "trim", "upper", "lower", "integer", "decimal", "boolean", "date",
];
const ROW: f32 = 38.;

pub(super) struct Editor {
    node: Node,
    mapping: Mapping,
    headers: Result<Vec<String>, String>,
    template: usize,
    confirm_replace: bool,
    scroll_to_end: bool,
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

fn issue(mapping: &Mapping, headers: Option<&[String]>) -> Option<(usize, &'static str)> {
    let mut targets = HashSet::new();
    for (index, field) in mapping.fields.iter().enumerate() {
        let reason = if !identifier(&field.target) {
            "Choose a valid technical target name."
        } else if !targets.insert(&field.target) {
            "This target already has a mapping."
        } else if field.source.is_empty() && field.fallback.trim().is_empty() {
            "Choose a source or supply a constant."
        } else if !field.source.is_empty()
            && headers.is_some_and(|list| !list.contains(&field.source))
        {
            "Source column is unavailable. Change it or remove the field."
        } else if !TRANSFORMS.contains(&field.transform.as_str()) {
            "Choose a supported transform."
        } else {
            continue;
        };
        return Some((index, reason));
    }
    None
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
            scroll_to_end: false,
        }
    }

    fn load(&mut self) {
        self.mapping = preset(self.template, self.headers.as_deref().ok());
        self.node.key = TEMPLATES[self.template].model.into();
        self.node.value.clear();
        self.confirm_replace = false;
    }

    fn setup(&mut self, ui: &mut Ui) {
        let width = (ui.available_width() - 340.) / 2.;
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(vec2(310., 48.), Layout::top_down(Align::Min), |ui| {
                caption(ui, "STARTING TEMPLATE");
                ui.horizontal(|ui| {
                    ComboBox::from_id_salt("preset")
                        .width(188.)
                        .selected_text(TEMPLATES[self.template].label)
                        .show_ui(ui, |ui| {
                            for (i, t) in TEMPLATES.iter().enumerate() {
                                if ui
                                    .selectable_value(&mut self.template, i, t.label)
                                    .changed()
                                {
                                    self.confirm_replace = false;
                                }
                            }
                        });
                    if button(ui, "Use template", false).clicked() {
                        if self.mapping.fields.is_empty()
                            && self.mapping.module.is_empty()
                            && self.node.key.is_empty()
                        {
                            self.load()
                        } else {
                            self.confirm_replace = true;
                        }
                    }
                });
            });
            for (label, value, hint) in [
                ("TARGET MODULE", &mut self.mapping.module, "e.g. base"),
                ("TARGET MODEL", &mut self.node.key, "e.g. res.partner"),
            ] {
                ui.allocate_ui_with_layout(vec2(width, 48.), Layout::top_down(Align::Min), |ui| {
                    caption(ui, label);
                    ui.add_sized([width, 30.], TextEdit::singleline(value).hint_text(hint));
                });
            }
        });
        if self.confirm_replace {
            ui.horizontal(|ui| {
                ui.colored_label(GOLD, "Replace this draft with the selected template?");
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
        ui.horizontal(|ui|{
            ui.label(RichText::new(format!("{} fields",self.mapping.fields.len())).size(17.).strong());
            if let Ok(headers)=&self.headers {
                ui.label(RichText::new(format!("{} source columns",headers.len())).color(BLUE));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if button(ui,"+ Add field",false).clicked(){
                    self.mapping.fields.push(Field::default());
                    self.scroll_to_end=true;
                }
                if let Ok(headers)=&self.headers {
                    if button(ui,"Add unmapped",false).on_hover_text("Map unused input columns to same-name targets. Review before running.").clicked(){
                        add_unmapped(&mut self.mapping.fields,headers);
                        self.scroll_to_end=true;
                    }
                    if button(ui,"Auto-map",false).on_hover_text("Fill empty sources with exact matches. Use id for external_id when needed.").clicked(){
                        auto_map(&mut self.mapping.fields,headers)
                    }
                }
            });
        });
    }

    fn table(&mut self, ui: &mut Ui) {
        let headers = self.headers.as_deref().ok();
        let first = issue(&self.mapping, headers);
        let flex = (ui.available_width() - 405.) / 3.;
        let widths = [36., flex + 20., flex, 116., flex - 20., 70., 100.];
        ui.horizontal(|ui| {
            for (width, title) in widths.into_iter().zip([
                "#",
                "SOURCE COLUMN",
                "TARGET FIELD",
                "TRANSFORM",
                "FALLBACK",
                "REQUIRED",
                "ACTIONS",
            ]) {
                cell(ui, width, |ui| caption(ui, title));
            }
        });
        ui.separator();
        let mut scroll = ScrollArea::vertical()
            .max_height((ui.available_height() - 90.).max(90.))
            .auto_shrink([false, false]);
        let count = self.mapping.fields.len();
        if self.scroll_to_end {
            scroll =
                scroll.vertical_scroll_offset(count as f32 * (ROW + ui.spacing().item_spacing.y));
            self.scroll_to_end = false;
        }
        let mut change = None;
        scroll.show_rows(ui, ROW, count, |ui, range| {
            for i in range {
                let field = &mut self.mapping.fields[i];
                ui.push_id(i, |ui| {
                    ui.horizontal(|ui| {
                        let c = if first.is_some_and(|(index, _)| index == i) {
                            GOLD
                        } else {
                            DIM
                        };
                        cell(ui, widths[0], |ui| {
                            ui.colored_label(c, format!("{:02}", i + 1));
                        });
                        cell(ui, widths[1], |ui| {
                            let width = if headers.is_some() {
                                widths[1] - 40.
                            } else {
                                widths[1]
                            };
                            ui.add_sized(
                                [width, 29.],
                                TextEdit::singleline(&mut field.source).hint_text("Source column"),
                            );
                            if let Some(headers) = headers {
                                ComboBox::from_id_salt("source")
                                    .width(30.)
                                    .selected_text("")
                                    .show_ui(ui, |ui| {
                                        if ui
                                            .selectable_label(
                                                field.source.is_empty(),
                                                "Use constant",
                                            )
                                            .clicked()
                                        {
                                            field.source.clear();
                                        }
                                        for name in headers {
                                            if ui
                                                .selectable_label(&field.source == name, name)
                                                .clicked()
                                            {
                                                field.source.clone_from(name)
                                            }
                                        }
                                    });
                            }
                        });
                        cell(ui, widths[2], |ui| {
                            ui.add_sized(
                                [widths[2], 29.],
                                TextEdit::singleline(&mut field.target).hint_text("Technical name"),
                            );
                        });
                        cell(ui, widths[3], |ui| {
                            ComboBox::from_id_salt("transform")
                                .width(widths[3])
                                .selected_text(&field.transform)
                                .truncate()
                                .show_ui(ui, |ui| {
                                    for transform in TRANSFORMS {
                                        if ui
                                            .selectable_label(
                                                field.transform == transform,
                                                transform,
                                            )
                                            .clicked()
                                        {
                                            field.transform = transform.into()
                                        }
                                    }
                                });
                        });
                        cell(ui, widths[4], |ui| {
                            let hint = if field.source.is_empty() {
                                "Constant"
                            } else {
                                "If blank"
                            };
                            ui.add_sized(
                                [widths[4], 29.],
                                TextEdit::singleline(&mut field.fallback).hint_text(hint),
                            );
                        });
                        cell(ui, widths[5], |ui| {
                            ui.add_space(17.);
                            ui.checkbox(&mut field.required, "");
                        });
                        cell(ui, widths[6], |ui| {
                            for (label, hint, enabled, to) in [
                                ("↑", "Move up", i > 0, Some(i.saturating_sub(1))),
                                ("↓", "Move down", i + 1 < count, Some(i + 1)),
                                ("×", "Remove field", true, None),
                            ] {
                                if ui
                                    .add_enabled(
                                        enabled,
                                        Button::new(label).min_size(vec2(24., 24.)),
                                    )
                                    .on_hover_text(hint)
                                    .clicked()
                                {
                                    change = Some((i, to));
                                }
                            }
                        });
                    });
                });
            }
        });
        if let Some((i, to)) = change {
            if let Some(j) = to {
                self.mapping.fields.swap(i, j)
            } else {
                self.mapping.fields.remove(i);
            }
        }
        ui.separator();
        if !identifier(&self.mapping.module) || !self.node.key.split('.').all(identifier) {
            ui.colored_label(
                GOLD,
                "Draft   ·   Enter the technical module and model names.",
            );
        } else if count == 0 {
            ui.colored_label(GOLD, "Add a field to begin mapping.");
        } else if let Some((index, reason)) = first {
            ui.colored_label(GOLD, format!("Field {}   ·   {reason}", index + 1));
        } else {
            ui.colored_label(
                MINT,
                "Mapping configured   ·   Run Validate on the canvas to check the rows.",
            );
        }
        if let Err(reason) = &self.headers {
            ui.colored_label(GOLD, format!("Manual entry   ·   {reason}"));
        }
        ui.label(RichText::new("Use one required source key (external_id or id) without a fallback. Leave other sources blank for constants. Fallbacks are saved in the job file.").color(DIM).size(12.));
    }

    pub(super) fn show(&mut self, ui: &mut Ui) -> Option<Option<Node>> {
        let mut result = None;
        ui.spacing_mut().item_spacing = vec2(8., 6.);
        egui::Frame::NONE.inner_margin(22).show(ui,|ui|{
            ui.horizontal(|ui|{
                ui.label(RichText::new("Module mapping").size(25.).strong());
                ui.with_layout(Layout::right_to_left(Align::Center),|ui|{
                    if button(ui,"Apply mapping",true).clicked(){
                        let mut node=self.node.clone();
                        node.mapping=Some(self.mapping.clone());
                        result=Some(Some(node));
                    }
                    if button(ui,"Cancel",false).clicked(){result=Some(None);}
                });
            });
            ui.label(RichText::new("Choose a template or define your own model. Templates include required fields and matching optional columns.").color(DIM));
            ui.add_space(8.);
            frame().corner_radius(10).show(ui,|ui|self.setup(ui));
            ui.add_space(8.);
            frame().corner_radius(10).show(ui,|ui|{
                self.actions(ui);
                ui.add_space(4.);
                self.table(ui);
            });
        });
        result
    }
}

fn cell(ui: &mut Ui, width: f32, add: impl FnOnce(&mut Ui)) {
    ui.allocate_ui_with_layout(
        vec2(width, ROW),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_min_size(vec2(width, ROW));
            add(ui);
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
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
        assert_eq!(issue(&mapping, Some(&columns)).unwrap().0, 1);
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
        assert!(issue(&draft, Some(&columns)).is_none());
        draft.fields[2].target = "x_ref".into();
        assert_eq!(issue(&draft, Some(&columns)).unwrap().0, 2);
    }
}
