use crate::identifier;
use chrono::{NaiveDate, NaiveDateTime};
use csv::StringRecord;
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashSet};

const HEADER: &str = "Expected distinct mapped fields and an id column. Omit company IDs, workflow states and internal IDs";
const META: &str = "Target metadata is incompatible with the company-bound packet";
const REL: &str = "Select qualified external IDs for each relation in the destination";
const DRIFT: &str =
    "Target conflict. Review the record identity, company, draft status and mapped values";
type References = BTreeMap<String, Value>;

pub(crate) fn xid(cell: &str) -> bool {
    cell.split_once('.').is_some_and(|(module, name)| {
        identifier(module)
            && !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    })
}
pub(super) fn relation_id(cell: &Value) -> Option<u64> {
    if cell.is_array() {
        cell[0].as_u64()
    } else {
        cell.as_u64()
    }
}

pub(super) struct Columns {
    id: usize,
    rest: Vec<(usize, String, bool)>,
}

#[derive(Serialize)]
struct Field {
    index: usize,
    name: String,
    kind: String,
    relation: Option<String>,
    required: bool,
}

#[derive(Serialize)]
pub(super) struct Schema {
    pub id: usize,
    fields: Vec<Field>,
    draft: bool,
}

impl Columns {
    pub fn new(header: StringRecord) -> Result<Self, String> {
        let mut seen = HashSet::new();
        let mut id = None;
        let mut rest = vec![];
        for (index, value) in header.iter().enumerate() {
            let name = value.strip_suffix("/id").unwrap_or(value);
            if !identifier(name)
                || !seen.insert(name)
                || matches!(
                    name,
                    "company_id"
                        | "state"
                        | "status"
                        | "approved"
                        | "posted"
                        | "active_id"
                        | "create_uid"
                        | "write_uid"
                        | "write_date"
                        | "create_date"
                )
                || name.starts_with("approval_")
                || name.ends_with("_state")
                || name.starts_with("approved_")
            {
                return Err(HEADER.into());
            }
            if value == "id" {
                id = Some(index);
            } else if name == "id" {
                return Err(HEADER.into());
            } else {
                rest.push((index, name.to_owned(), value != name));
            }
        }
        if rest.is_empty() {
            return Err(HEADER.into());
        }
        Ok(Self {
            id: id.ok_or(HEADER)?,
            rest,
        })
    }

    pub fn schema(self, metadata: &Value, model: &str) -> Result<Schema, String> {
        let company = &metadata["company_id"];
        let draft = matches!(model, "sale.order" | "purchase.order");
        if company["type"] != "many2one"
            || company["relation"] != "res.company"
            || company["readonly"] == true
            || (draft && metadata["state"]["type"] != "selection")
        {
            return Err(META.into());
        }
        let mut fields = vec![];
        for (index, name, suffixed) in self.rest {
            let info = &metadata[&name];
            if info["readonly"] == true {
                return Err(META.into());
            }
            let kind = info["type"].as_str().ok_or(META)?;
            let relation = match kind {
                "many2one" | "many2many" => Some(
                    info["relation"]
                        .as_str()
                        .filter(|v| v.split('.').all(identifier))
                        .ok_or(META)?
                        .to_owned(),
                ),
                "char" | "text" | "selection" | "boolean" | "date" | "datetime" | "integer"
                | "float" | "monetary"
                    if !suffixed =>
                {
                    None
                }
                _ => return Err(META.into()),
            };
            fields.push(Field {
                index,
                name,
                kind: kind.to_owned(),
                relation,
                required: info["required"] == true,
            });
        }
        Ok(Schema {
            id: self.id,
            fields,
            draft,
        })
    }
}

impl Schema {
    pub fn load_fields(&self) -> Vec<String> {
        let mut fields: Vec<_> = self
            .fields
            .iter()
            .map(|f| {
                if f.relation.is_some() {
                    format!("{}/id", f.name)
                } else {
                    f.name.clone()
                }
            })
            .collect();
        fields.push("company_id/.id".into());
        fields
    }
    pub fn read_fields(&self) -> Vec<String> {
        let mut fields: Vec<_> = self.fields.iter().map(|f| f.name.clone()).collect();
        fields.push("company_id".into());
        if self.draft {
            fields.push("state".into());
        }
        fields
    }
    pub fn matrix_row(&self, row: &StringRecord, company: u64) -> Value {
        let mut data = Vec::with_capacity(row.len() + 1);
        data.push(Value::from(&row[self.id]));
        data.extend(self.fields.iter().map(|f| Value::from(&row[f.index])));
        data.push(Value::String(company.to_string()));
        Value::Array(data)
    }
    pub fn validate(&self, row: &StringRecord) -> Result<(), String> {
        if !xid(&row[self.id]) {
            return Err("Expected a qualified external ID in id".into());
        }
        for f in &self.fields {
            let value = &row[f.index];
            let valid = if value.is_empty() {
                !f.required
            } else {
                match f.kind.as_str() {
                    "many2one" => xid(value),
                    "many2many" => {
                        let mut seen = HashSet::new();
                        value.split(',').all(|v| xid(v) && seen.insert(v))
                    }
                    "integer" => value.parse::<i64>().is_ok(),
                    "float" | "monetary" => decimal(value).is_some(),
                    "date" => value.parse::<NaiveDate>().is_ok(),
                    "datetime" => date_time(value).is_some(),
                    "boolean" => boolean(value).is_some(),
                    _ => !value.contains('\0'),
                }
            };
            if !valid {
                return Err(format!(
                    "Invalid value or missing required field in column {}",
                    f.index + 1
                ));
            }
        }
        Ok(())
    }
    pub fn resolve(
        &self,
        rows: &[StringRecord],
        mut resolve: impl FnMut(&str, Vec<Value>) -> Result<Value, String>,
    ) -> Result<References, String> {
        let mut wanted: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for f in &self.fields {
            let Some(model) = f.relation.as_deref() else {
                continue;
            };
            let ids = wanted.entry(model).or_default();
            for row in rows {
                let cell = &row[f.index];
                if !cell.is_empty() {
                    ids.extend(cell.split(','));
                }
            }
        }
        let mut references = BTreeMap::new();
        for (model, ids) in wanted {
            let count = ids.len();
            let values = resolve(model, ids.into_iter().map(Value::from).collect())?;
            if values.as_object().is_none_or(|m| m.len() != count) {
                return Err(REL.into());
            }
            references.insert(model.to_owned(), values);
        }
        Ok(references)
    }
    pub fn verify(
        &self,
        row: &StringRecord,
        record: &Value,
        company: u64,
        refs: &References,
    ) -> Result<(), String> {
        if relation_id(&record["company_id"]) != Some(company)
            || (self.draft && record["state"] != "draft")
        {
            return Err(DRIFT.into());
        }
        for f in &self.fields {
            let expected = &row[f.index];
            let actual = record.get(&f.name).ok_or(DRIFT)?;
            let same = if let Some(model) = &f.relation {
                if f.kind == "many2one" {
                    if expected.is_empty() {
                        blank(actual)
                    } else {
                        relation_id(actual) == refs[model][expected].as_u64()
                    }
                } else {
                    let mut values = Vec::new();
                    if let Some(items) = actual.as_array() {
                        for value in items {
                            values.push(value.as_u64().ok_or(DRIFT)?);
                        }
                    } else if !blank(actual) {
                        return Err(DRIFT.into());
                    }
                    let mut ids = Vec::new();
                    if !expected.is_empty() {
                        for id in expected.split(',') {
                            ids.push(refs[model][id].as_u64().ok_or(REL)?);
                        }
                    }
                    ids.sort_unstable();
                    values.sort_unstable();
                    ids == values
                }
            } else {
                matches_value(&f.kind, expected, actual)
            };
            if !same {
                return Err(format!("{DRIFT} (column {})", f.index + 1));
            }
        }
        Ok(())
    }
}

pub(super) fn blank(value: &Value) -> bool {
    value.is_null() || value == false || value == ""
}
fn boolean(value: &str) -> Option<bool> {
    if value == "1" || value.eq_ignore_ascii_case("true") {
        Some(true)
    } else if value == "0" || value.is_empty() || value.eq_ignore_ascii_case("false") {
        Some(false)
    } else {
        None
    }
}
fn date_time(value: &str) -> Option<NaiveDateTime> {
    let cell = value
        .strip_suffix("+00:00")
        .or_else(|| value.strip_suffix('Z'))
        .unwrap_or(value);
    NaiveDateTime::parse_from_str(cell, "%Y-%m-%d %H:%M:%S%.f")
        .ok()
        .or_else(|| cell.parse().ok())
}

// Compare base-10 coefficients and exponents exactly, including JSON numbers
// above 2^53. Never round through f64 to decide a successful reconciliation.
fn decimal(raw: &str) -> Option<(String, i32)> {
    let (text, exp) = match raw.split_once(['e', 'E']) {
        Some((s, e)) => (s, e.parse::<i32>().ok()?),
        None => (raw, 0),
    };
    let unsigned = text.strip_prefix(['-', '+']).unwrap_or(text);
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    if unsigned.len() > 1024
        || whole.is_empty() && fraction.is_empty()
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let digits = format!("{whole}{fraction}");
    let trimmed = digits.trim_start_matches('0');
    if trimmed.is_empty() {
        return Some(("0".into(), 0));
    }
    let compact = trimmed.trim_end_matches('0');
    let power = exp
        .checked_sub(fraction.len() as i32)?
        .checked_add((trimmed.len() - compact.len()) as i32)?;
    let sign = if text.starts_with('-') { "-" } else { "" };
    Some((format!("{sign}{compact}"), power))
}

fn matches_value(kind: &str, expected: &str, actual: &Value) -> bool {
    if kind == "boolean" {
        let observed = if actual.is_null() {
            Some(false)
        } else {
            actual
                .as_bool()
                .or_else(|| boolean(&actual.to_string()))
                .or_else(|| actual.as_str().and_then(boolean))
        };
        return boolean(expected).is_some_and(|v| Some(v) == observed);
    }
    if expected.is_empty() {
        return blank(actual);
    }
    match kind {
        "float" | "integer" | "monetary" => {
            let observed = match actual {
                Value::String(v) => decimal(v),
                Value::Number(n) => decimal(&n.to_string()),
                _ => None,
            };
            decimal(expected).is_some_and(|v| Some(v) == observed)
        }
        "datetime" => {
            date_time(expected).is_some_and(|v| Some(v) == actual.as_str().and_then(date_time))
        }
        _ => actual == expected,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn compare_unrounded_numbers_booleans_and_timestamps() {
        assert!(matches_value(
            "monetary",
            "9007199254740993.0000",
            &json!(9007199254740993_u64)
        ));
        assert!(!matches_value(
            "monetary",
            "9007199254740993.0001",
            &json!(9007199254740993_u64)
        ));
        assert!(matches_value("float", "-0.1200", &json!("-12e-2")));
        assert!(!matches_value("float", "0", &json!(false)));
        assert!(matches_value("boolean", "false", &json!(false)));
        assert!(!matches_value("boolean", "false", &json!("off")));
        assert!(matches_value(
            "datetime",
            "2026-06-01 00:00:00",
            &json!("2026-06-01T00:00:00Z")
        ));
    }

    #[test]
    fn draft_and_many_to_many_must_match_after_resolving_destination_ids() {
        let columns = Columns::new(StringRecord::from(vec!["id", "tag_ids"])).unwrap();
        let schema=columns.schema(&json!({"tag_ids":{"type":"many2many","relation":"demo.tag"},"company_id":{"type":"many2one","relation":"res.company"},"state":{"type":"selection"}}),"sale.order").unwrap();
        let row = StringRecord::from(vec!["demo.order", "demo.a,demo.b"]);
        let refs = schema
            .resolve(std::slice::from_ref(&row), |_, _| {
                Ok(json!({"demo.a":6,"demo.b":9}))
            })
            .unwrap();
        let mut record = json!({"state":"draft","company_id":8,"tag_ids":[9,6]});
        schema.verify(&row, &record, 8, &refs).unwrap();
        record["state"] = json!("sale");
        assert!(schema.verify(&row, &record, 8, &refs).is_err());
        assert!(
            schema
                .resolve(&[row], |_, _| Ok(json!({"demo.a":6})))
                .is_err()
        );
    }
}
