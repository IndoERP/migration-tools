//! A module projection resolves source columns once, after upstream selections
//! and renames. The execution path uses the same rules for dry runs and exports.
use crate::{error, RowError};
use csv::StringRecord;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt::Write;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Mapping {
    pub module: String,
    pub fields: Vec<Field>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Field {
    #[serde(default)]
    pub source: String,
    pub target: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default = "copy_transform")]
    pub transform: String,
    #[serde(default)]
    pub fallback: String,
}

fn copy_transform() -> String {
    "copy".into()
}

impl Default for Field {
    fn default() -> Self {
        Self {
            source: String::new(),
            target: String::new(),
            required: false,
            transform: copy_transform(),
            fallback: String::new(),
        }
    }
}

fn identifier(name: &str) -> bool {
    let mut chars = name.bytes();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

fn field_error(id: u32, index: usize, reason: &str) -> String {
    error(id, &format!("mapping field {}: {reason}", index + 1))
}

impl Mapping {
    pub(super) fn validate(&self, id: u32, model: &str) -> Result<(), String> {
        if !identifier(&self.module) || !model.split('.').all(identifier) {
            return Err(error(id, "invalid module or model identifier"));
        }
        if self.fields.is_empty() {
            return Err(error(id, "add at least one module field"));
        }
        let mut targets = BTreeSet::new();
        for (index, field) in self.fields.iter().enumerate() {
            let invalid = |reason: &str| field_error(id, index, reason);
            if !identifier(&field.target) || !targets.insert(field.target.as_str()) {
                return Err(invalid("invalid or duplicate target"));
            }
            if field.source.trim().is_empty()
                && (!field.source.is_empty() || field.fallback.trim().is_empty())
            {
                return Err(invalid("provide a source column or a constant"));
            }
            if !matches!(
                field.transform.as_str(),
                "copy" | "trim" | "upper" | "lower" | "integer" | "decimal" | "boolean" | "date"
            ) {
                return Err(invalid("unsupported transform"));
            }
            // Check configured defaults even if all source rows happen to be populated.
            if !field.fallback.is_empty() {
                field
                    .convert("", None, &mut String::new())
                    .map_err(invalid)?;
            }
        }
        Ok(())
    }
}

fn valid_date(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() != 10
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !bytes
            .iter()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
    {
        return false;
    }
    let year = text[..4].parse::<u16>().unwrap();
    let month = text[5..7].parse::<u8>().unwrap();
    let day = text[8..].parse::<u8>().unwrap();
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let last = match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return false,
    };
    year > 0 && (1..=last).contains(&day)
}

fn valid_decimal(text: &str) -> bool {
    let unsigned = text.strip_prefix(['-', '+']).unwrap_or(text);
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit());
    match unsigned.split_once('.') {
        Some((whole, fraction)) => digits(whole) && digits(fraction),
        None => digits(unsigned),
    }
}

impl Field {
    fn convert(
        &self,
        source: &str,
        output: Option<&mut StringRecord>,
        scratch: &mut String,
    ) -> Result<(), &'static str> {
        let trimmed = source.trim();
        let (raw, value) = if trimmed.is_empty() {
            (self.fallback.as_str(), self.fallback.trim())
        } else {
            (source, trimmed)
        };
        if self.required && value.is_empty() {
            return Err("required value is blank");
        }
        // Only materialize formatted values for exports. Validation and audit
        // still perform every fallible conversion, including integer range checks.
        let formatted;
        let text = match self.transform.as_str() {
            _ if value.is_empty() => "",
            "copy" => raw,
            "trim" => value,
            "upper" | "lower" if output.is_none() => return Ok(()),
            "upper" | "lower" if value.is_ascii() => {
                scratch.clear();
                scratch.push_str(value);
                if self.transform == "upper" {
                    scratch.make_ascii_uppercase();
                } else {
                    scratch.make_ascii_lowercase();
                }
                scratch.as_str()
            }
            "upper" => {
                formatted = value.to_uppercase();
                &formatted
            }
            "lower" => {
                formatted = value.to_lowercase();
                &formatted
            }
            "integer" => {
                let number = value.parse::<i64>().map_err(|_| "invalid integer")?;
                if output.is_none() {
                    return Ok(());
                }
                scratch.clear();
                write!(scratch, "{number}").expect("writing into String");
                scratch.as_str()
            }
            // Keep the original scale and precision. No floating-point conversion.
            "decimal" if valid_decimal(value) => value,
            "decimal" => return Err("invalid decimal"),
            "boolean" => {
                if value == "1"
                    || value.eq_ignore_ascii_case("true")
                    || value.eq_ignore_ascii_case("yes")
                {
                    "true"
                } else if value == "0"
                    || value.eq_ignore_ascii_case("false")
                    || value.eq_ignore_ascii_case("no")
                {
                    "false"
                } else {
                    return Err("invalid boolean");
                }
            }
            "date" if valid_date(value) => value,
            "date" => return Err("invalid date"),
            _ => return Err("unsupported transform"),
        };
        if let Some(record) = output {
            record.push_field(text);
        }
        Ok(())
    }
}

pub(super) struct Projection<'a> {
    fields: Vec<(&'a Field, Option<usize>)>,
    // Reuse the same allocation for every integer and ASCII case conversion.
    scratch: String,
}

impl<'a> Projection<'a> {
    pub(super) fn compile(
        id: u32,
        mapping: &'a Mapping,
        columns: &[(&str, usize)],
    ) -> Result<Self, String> {
        let mut resolved = Vec::with_capacity(mapping.fields.len());
        for (index, field) in mapping.fields.iter().enumerate() {
            let source = if field.source.is_empty() {
                None
            } else {
                Some(
                    columns
                        .iter()
                        .find(|(name, _)| *name == field.source)
                        .ok_or_else(|| field_error(id, index, "source column unavailable"))?
                        .1,
                )
            };
            resolved.push((field, source));
        }
        Ok(Self {
            fields: resolved,
            scratch: String::new(),
        })
    }

    pub(super) fn apply(
        &mut self,
        id: u32,
        row: &StringRecord,
        mut output: Option<&mut StringRecord>,
    ) -> Result<(), RowError> {
        if let Some(record) = &mut output {
            record.clear();
        }
        for (index, (field, column)) in self.fields.iter().enumerate() {
            let raw = column.map_or("", |i| &row[i]);
            field
                .convert(raw, output.as_deref_mut(), &mut self.scratch)
                .map_err(|reason| RowError {
                    node: id,
                    field: Some(index),
                    reason,
                })?;
        }
        Ok(())
    }
}
