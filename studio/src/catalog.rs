//! Editable starting points for scalar CSV fields. The migration profile owns
//! company scope, relational lookups (including product units) and target checks.

pub struct Template {
    pub label: &'static str,
    pub module: &'static str,
    pub model: &'static str,
    pub fields: &'static [(&'static str, bool, &'static str)],
}

const ID: (&str, bool, &str) = ("external_id", true, "trim");
const NAME: (&str, bool, &str) = ("name", true, "trim");
const ACTIVE: (&str, bool, &str) = ("active", false, "boolean");
const COLOR: (&str, bool, &str) = ("color", false, "integer");
const SEQUENCE: (&str, bool, &str) = ("sequence", false, "integer");

pub const TEMPLATES: &[Template] = &[
    Template {
        label: "Contacts",
        module: "base",
        model: "res.partner",
        fields: &[
            ID,
            NAME,
            ("ref", false, "trim"),
            ("email", false, "trim"),
            ("phone", false, "trim"),
            ("street", false, "trim"),
            ("city", false, "trim"),
            ("zip", false, "trim"),
            ACTIVE,
        ],
    },
    Template {
        label: "Contact tags",
        module: "base",
        model: "res.partner.category",
        fields: &[ID, NAME, COLOR, ACTIVE],
    },
    Template {
        label: "Industries",
        module: "base",
        model: "res.partner.industry",
        fields: &[ID, NAME, ("full_name", false, "trim"), ACTIVE],
    },
    Template {
        label: "Product catalog",
        module: "product",
        model: "product.template",
        fields: &[
            ID,
            NAME,
            ("default_code", false, "trim"),
            ("barcode", false, "trim"),
            ("list_price", false, "decimal"),
            ACTIVE,
        ],
    },
    Template {
        label: "Product categories",
        module: "product",
        model: "product.category",
        fields: &[ID, NAME],
    },
    Template {
        label: "Units of measure",
        module: "uom",
        model: "uom.uom",
        fields: &[ID, NAME, SEQUENCE, ACTIVE],
    },
    Template {
        label: "Employee directory",
        module: "hr",
        model: "hr.employee",
        fields: &[
            ID,
            NAME,
            ("work_email", false, "trim"),
            ("work_phone", false, "trim"),
            ACTIVE,
        ],
    },
    Template {
        label: "Departments",
        module: "hr",
        model: "hr.department",
        fields: &[ID, NAME, COLOR, ACTIVE],
    },
    Template {
        label: "Job positions",
        module: "hr",
        model: "hr.job",
        fields: &[ID, NAME, SEQUENCE, ACTIVE],
    },
    Template {
        label: "Employee tags",
        module: "hr",
        model: "hr.employee.category",
        fields: &[ID, NAME, COLOR],
    },
    Template {
        label: "Work locations",
        module: "hr",
        model: "hr.work.location",
        fields: &[ID, NAME, ACTIVE],
    },
    Template {
        label: "Projects",
        module: "project",
        model: "project.project",
        fields: &[
            ID,
            NAME,
            ("date_start", false, "date"),
            ("date", false, "date"),
            ACTIVE,
        ],
    },
    Template {
        label: "CRM tags",
        module: "sales_team",
        model: "crm.tag",
        fields: &[ID, NAME, COLOR],
    },
    Template {
        label: "Campaigns",
        module: "utm",
        model: "utm.campaign",
        fields: &[ID, NAME, ACTIVE],
    },
    Template {
        label: "Marketing sources",
        module: "utm",
        model: "utm.source",
        fields: &[ID, NAME, ACTIVE],
    },
    Template {
        label: "Marketing media",
        module: "utm",
        model: "utm.medium",
        fields: &[ID, NAME, ACTIVE],
    },
    Template {
        label: "Custom module",
        module: "",
        model: "",
        fields: &[ID],
    },
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn templates_have_unique_labels_models_and_target_fields() {
        let mut labels = HashSet::new();
        let mut models = HashSet::new();
        for t in TEMPLATES {
            assert!(!t.label.is_empty() && labels.insert(t.label));
            assert!(models.insert(t.model));
            assert_eq!(t.fields[0], ID);
            let mut targets = HashSet::new();
            for (target, _, transform) in t.fields {
                assert!(!target.is_empty() && targets.insert(target));
                assert!(matches!(
                    *transform,
                    "trim" | "boolean" | "date" | "decimal" | "integer"
                ));
            }
        }
    }

    #[test]
    fn standard_templates_identify_the_addon_and_custom_starts_unbound() {
        let (custom, standard) = TEMPLATES.split_last().unwrap();
        assert_eq!(standard[0].model, "res.partner");
        for t in standard {
            assert!(!t.module.is_empty() && t.model.contains('.'));
            assert!(t.fields.contains(&NAME));
        }
        assert_eq!(custom.label, "Custom module");
        assert!(custom.module.is_empty() && custom.model.is_empty());
        assert_eq!(custom.fields, &[ID]);
    }
}
