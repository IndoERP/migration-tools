//! A registered reviewer can compare the last capture with the project's
//! migration baseline. Only whitelisted aggregate counts reach the screen.
use super::*;
use serde::Deserialize;
use std::collections::BTreeMap;

const INVALID: &str = "Dependency check incomplete. Check the source snapshot and reviewer access.";
type Counts = BTreeMap<String, u64>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Report {
    status: String,
    window: serde_json::Value,
    projects: Counts,
    sales: Counts,
    support: Counts,
}

#[derive(Clone, Copy)]
pub(super) struct Summary {
    projects: [u64; 3],
    sales: [u64; 3],
    support: [u64; 3],
}

pub(super) fn parse(bytes: &[u8]) -> Result<Summary, String> {
    let report: Report = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
    let window = &report.window;
    if report.status != "read_only" || window["status"] != "verified" || window["baseline"] != false
    {
        return Err(INVALID.into());
    }
    let get = |group: &Counts, key: &str| group.get(key).copied().ok_or(INVALID);
    let p = &report.projects;
    let s = &report.sales;
    let t = &report.support;
    let result = Summary {
        projects: [
            get(p, "processed")?,
            get(p, "unmapped")?,
            get(p, "access_differences")?,
        ],
        sales: [
            get(s, "lines")?,
            get(s, "missing_order")?,
            get(s, "time_missing")?,
        ],
        support: [
            get(t, "tickets")?,
            get(t, "missing_history")?,
            get(t, "missing_portal_access")?,
        ],
    };
    let [projects, unmapped, access] = result.projects;
    let [lines, missing_order, missing_time] = result.sales;
    let [tickets, missing_history, portal] = result.support;
    if unmapped > projects
        || access > projects - unmapped
        || missing_order > lines
        || missing_time > get(s, "time_rows")?
        || missing_history > tickets
        || portal > tickets
    {
        return Err(INVALID.into());
    }
    Ok(result)
}

impl Summary {
    pub(super) fn show(&self, ui: &mut Ui) {
        frame().corner_radius(9).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                icon_tile(ui, "link", MINT);
                ui.label(RichText::new("Migration dependencies").font(heading(16.)));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    badge(ui, "Read only", BLUE)
                });
            });
            ui.colored_label(
                DIM,
                "New and changed records since the migration baseline. Counts can overlap.",
            );
            for (heading, labels, values) in [
                (
                    "Projects",
                    ["Records", "Unmapped", "Access differences"],
                    self.projects,
                ),
                (
                    "Sales",
                    ["Order lines", "Lines without order", "Missing time entries"],
                    self.sales,
                ),
                (
                    "Support",
                    ["Tickets", "Missing history", "Portal access gaps"],
                    self.support,
                ),
            ] {
                ui.separator();
                ui.horizontal(|ui| {
                    ui.add_sized(
                        [112., 44.],
                        Label::new(RichText::new(heading).strong()).halign(Align::Min),
                    );
                    ui.vertical(|ui| {
                        ui.set_width(ui.available_width());
                        counters(
                            ui,
                            &std::array::from_fn::<_, 3, _>(|i| {
                                (
                                    labels[i],
                                    values[i],
                                    if i == 0 {
                                        TEXT
                                    } else if values[i] == 0 {
                                        DIM
                                    } else {
                                        GOLD
                                    },
                                )
                            }),
                        );
                    });
                });
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dependency_results_require_review_only_scope_and_consistent_counts() {
        let base = json!({"status":"read_only","window":{"status":"verified","baseline":false},
            "projects":{"processed":6,"unmapped":2,"access_differences":4},
            "sales":{"lines":2,"missing_order":0,"time_rows":11,"time_missing":10},
            "support":{"tickets":7,"missing_history":5,"missing_portal_access":4}});
        let check = |v: &serde_json::Value| parse(&serde_json::to_vec(v).unwrap());
        let valid = check(&base).unwrap();
        assert_eq!(valid.sales, [2, 0, 10]);
        for (group, field, value) in [
            ("window", "baseline", json!(true)),
            ("projects", "unmapped", json!(3)),
            ("sales", "time_missing", json!(12)),
            ("support", "tickets", json!(null)),
            ("sales", "line", json!("unexpected")),
        ] {
            let mut invalid = base.clone();
            invalid[group][field] = value;
            assert!(check(&invalid).is_err());
        }
    }
}
