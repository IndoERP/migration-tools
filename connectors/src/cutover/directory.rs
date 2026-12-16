//! Validate deferred directory links independently of the import order.
use super::{Object, business::Evidence};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::hash::Hash;

const PROFILE: &str = "Check the three directory models, single source keys, company fields and deferred parent and manager mappings.";
const GRAPH: &str = "Check unique directory keys, company membership, parent cycles and department manager assignments.";
const EMAIL: &str = "Check work email values and duplicate addresses in the selected company.";
type Check<T> = Result<T, &'static str>;

pub(super) struct Directory<'a> {
    departments: &'a str,
    employees: &'a str,
    shared_email: bool,
    department_scope: &'a str,
}

pub(super) fn profile<'a>(config: &'a Value, entities: &'a Object) -> Check<Option<Directory<'a>>> {
    let names = &config["employee_directory"];
    if names.is_null() {
        return Ok(None);
    }
    let settings = names.as_object().ok_or(PROFILE)?;
    let shared_email = match settings.get("allow_shared_work_emails") {
        Some(Value::Bool(v)) if settings.len() == 4 => *v,
        None if settings.len() == 3 => false,
        _ => return Err(PROFILE),
    };
    let alias = |role: &str, model: &str, deferred: &[&str]| {
        let name = names[role].as_str().ok_or(PROFILE)?;
        let spec = entities.get(name).ok_or(PROFILE)?;
        if spec["model"] != model
            || spec.get("disposition").is_some_and(|v| v != "load")
            || ["key", "company_field"]
                .iter()
                .any(|&k| spec[k].as_str().is_none_or(|s| s.trim().is_empty()))
            || spec["fields"]
                .as_object()
                .ok_or(PROFILE)?
                .keys()
                .any(|col| deferred.contains(&col.split('/').next().unwrap_or_default()))
        {
            return Err(PROFILE);
        }
        Ok(name)
    };
    let departments = alias("departments", "hr.department", &["parent_id", "manager_id"])?;
    alias("jobs", "hr.job", &[])?;
    let employees = alias("employees", "hr.employee", &["parent_id"])?;
    Ok(Some(Directory {
        departments,
        employees,
        shared_email,
        department_scope: entities[departments]["scope"].as_str().unwrap_or("company"),
    }))
}

// Each node is visited at most once. A repeated node in this walk indicates
// a cycle. A previous walk already proved its entire chain reaches a root.
pub(crate) fn hierarchy<T: Eq + Hash>(parents: &HashMap<T, Option<T>>) -> bool {
    let mut visited = HashMap::with_capacity(parents.len());
    for (walk, mut node) in parents.keys().enumerate() {
        loop {
            if let Some(previous) = visited.get(node) {
                if *previous == walk {
                    return false;
                }
                break;
            }
            visited.insert(node, walk);
            match parents.get(node) {
                Some(Some(parent)) => node = parent,
                Some(None) => break,
                None => return false,
            }
        }
    }
    true
}

fn link(v: &Value) -> Check<Option<&str>> {
    match v {
        Value::Null | Value::Bool(false) => Ok(None),
        Value::String(s) if s.is_empty() => Ok(None),
        Value::String(s) if !s.trim().is_empty() => Ok(Some(s)),
        Value::Number(n) if n.as_u64().is_some_and(|i| i > 0) => Ok(Some(n.as_str())),
        Value::Array(pair) if pair.len() == 2 && !pair[0].is_array() => link(&pair[0]),
        _ => Err(GRAPH),
    }
}

impl Directory<'_> {
    pub(super) fn check(&self, data: &Evidence<'_>) -> Check<()> {
        let mut people = HashMap::new();
        let mut departments = HashMap::new();
        let mut emails = HashSet::new();
        for row in data.rows(self.employees)? {
            let key = link(&row["id"])?.ok_or(GRAPH)?;
            let parent = link(row.get("parent_id").ok_or(GRAPH)?)?;
            if people.insert(key, parent).is_some() {
                return Err(GRAPH);
            }
            if let Some(v) = row.get("work_email") {
                if v.is_null() || v == false {
                    continue;
                }
                let email = v.as_str().ok_or(EMAIL)?.trim();
                if !self.shared_email && !email.is_empty() && !emails.insert(email.to_lowercase()) {
                    return Err(EMAIL);
                }
            }
        }
        for row in data.rows(self.departments)? {
            let key = link(&row["id"])?.ok_or(GRAPH)?;
            let parent = link(row.get("parent_id").ok_or(GRAPH)?)?;
            if departments.insert(key, parent).is_some() {
                return Err(GRAPH);
            }
            if let Some(manager) = link(row.get("manager_id").ok_or(GRAPH)?)?
                && (self.department_scope == "shared"
                    || (self.department_scope == "mixed" && row.get("company_id/.id").is_none())
                    || row["company_id/.id"] == ""
                    || !people.contains_key(manager))
            {
                return Err(GRAPH);
            }
        }
        if !hierarchy(&people) || !hierarchy(&departments) {
            return Err(GRAPH);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cutover::validate;
    use serde_json::json;

    fn directory() -> Value {
        json!({
            "employee_directory":{"employees":"people","departments":"teams","jobs":"roles"},
            "companies":[{"target":1,"mode":"opening","cutoff":"2026-06-30"}],
            "entities":{
                "people":{"model":"hr.employee","key":"id","company_field":"company_id","fields":{"work_email":"work_email"}},
                "teams":{"model":"hr.department","key":"id","company_field":"company_id","scope":"mixed","fields":{"name":"name"}},
                "roles":{"model":"hr.job","key":"id","company_field":"company_id","fields":{"name":"name"}}
            },
            "cutover":{"staged":{"1":{"scale":2,"rows":{
                "people":[
                    {"id":1,"parent_id":[2,"Contoh"],"work_email":"one@erpforall.example.id"},
                    {"id":2,"parent_id":false,"work_email":"two@erpforall.example.id"}
                ],
                "teams":[
                    {"id":3,"parent_id":4,"manager_id":"1","company_id/.id":"1"},
                    {"id":4,"parent_id":null,"manager_id":false,"company_id/.id":""}
                ],
                "roles":[]
            }}}}
        })
    }

    #[test]
    fn directory_rejects_invalid_roles_keys_and_direct_link_mappings() {
        let mut cfg = directory();
        cfg.as_object_mut().unwrap().remove("cutover");
        validate(&cfg).unwrap();
        for (path, value) in [
            ("/employee_directory/employees", json!("teams")),
            ("/entities/people/key", json!(["id", "name"])),
            ("/entities/roles/company_field", Value::Null),
            ("/entities/teams/fields", json!({"manager_id/id":"manager"})),
            ("/entities/people/fields", json!({"parent_id":"manager"})),
        ] {
            let mut bad = cfg.clone();
            *bad.pointer_mut(path).unwrap() = value;
            assert!(validate(&bad).is_err(), "{path}");
        }
    }

    #[test]
    fn staged_parent_graphs_managers_and_work_emails_are_company_scoped() {
        let mut cfg = directory();
        validate(&cfg).unwrap();
        for (path, value) in [
            ("/teams/1/manager_id", json!(2)),
            ("/teams/0/manager_id", json!(33)),
            ("/teams/1/parent_id", json!(3)),
            ("/people/0/id", json!("2")),
            ("/people/1/parent_id", json!(1)),
            ("/people/0/parent_id", json!(99)),
        ] {
            let mut bad = cfg.clone();
            *bad["cutover"]["staged"]["1"]["rows"]
                .pointer_mut(path)
                .unwrap() = value;
            assert!(validate(&bad).is_err(), "{path}");
        }
        cfg["cutover"]["staged"]["1"]["rows"]["people"][1]["work_email"] =
            json!(" One@ERPForAll.example.id ");
        assert_eq!(validate(&cfg).unwrap_err(), EMAIL);
        cfg["employee_directory"]["allow_shared_work_emails"] = json!(true);
        validate(&cfg).unwrap();
    }

    #[test]
    fn long_directory_chains_use_an_iterative_walk() {
        let mut parents: HashMap<_, _> = (1..=20000).map(|v| (v, Some(v + 1))).collect();
        parents.insert(20001, None);
        assert!(hierarchy(&parents));
        parents.insert(20001, Some(1));
        assert!(!hierarchy(&parents));
    }
}
