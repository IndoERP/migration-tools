//! Resolve explicit external references by (source company, source key).
//! The dimension file is bounded and read once. Source rows remain streaming.
use crate::{check_cancel, error, file_path, validate_node, Node, SourceStamp};
use csv::StringRecord;
use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

const MAX_BYTES: u64 = 16 * 1024 * 1024;
const MAX_ENTRIES: usize = 100_000;

pub(crate) struct Lookup {
    node: u32,
    path: PathBuf,
    stamp: SourceStamp,
    company: usize,
    field: usize,
    entries: HashMap<Box<str>, HashMap<Box<str>, Box<str>>>,
}

fn dictionary(node: &Node) -> Node {
    Node {
        kind: "csv".into(),
        key: node.value.clone(),
        value: String::new(),
        ..node.clone()
    }
}

pub(crate) fn validate(node: &Node) -> Result<(), String> {
    if node.key == "company_id" {
        return Err(error(node.id, "lookup cannot replace company_id"));
    }
    let csv = dictionary(node);
    validate_node(&csv)?;
    if !Path::new(&csv.key)
        .extension()
        .is_some_and(|s| s.eq_ignore_ascii_case("csv"))
    {
        return Err(error(node.id, "lookup requires a CSV file"));
    }
    Ok(())
}

fn key(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && value.trim() == value
        && !value.chars().any(char::is_control)
}

fn external_id(value: &str) -> bool {
    let token =
        |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    value.len() <= 256
        && !value.starts_with(|c: char| c.is_ascii_digit())
        && value
            .split_once('.')
            .is_some_and(|(module, name)| token(module) && token(name))
}

impl Lookup {
    pub(crate) fn compile(
        root: &Path,
        node: &Node,
        company: usize,
        field: usize,
        cancelled: &AtomicBool,
    ) -> Result<Self, String> {
        let fail = |reason| error(node.id, reason);
        let path = file_path(root, &dictionary(node), true)?;
        let file = File::open(&path).map_err(|_| fail("cannot open lookup CSV"))?;
        let stamp = SourceStamp::read(&file).map_err(|_| fail("cannot inspect lookup CSV"))?;
        if stamp.length > MAX_BYTES {
            return Err(fail("lookup exceeds 16 MiB"));
        }

        let mut reader = csv::Reader::from_reader(crate::strict_csv::Checked::new(
            file.take(MAX_BYTES + 1),
            b',',
        ));
        let headers = reader
            .headers()
            .map_err(|_| fail("invalid lookup headers"))?;
        if !headers
            .iter()
            .eq(["company_id", "source_id", "external_id"])
        {
            return Err(fail(
                "expected lookup headers company_id,source_id,external_id",
            ));
        }
        let mut table = Self {
            node: node.id,
            path,
            stamp,
            company,
            field,
            entries: HashMap::new(),
        };
        let mut row = StringRecord::new();
        let mut count = 0;
        while reader
            .read_record(&mut row)
            .map_err(|_| fail("invalid lookup CSV record"))?
        {
            check_cancel(cancelled)?;
            count += 1;
            if count > MAX_ENTRIES {
                return Err(fail("lookup exceeds 100000 entries"));
            }
            if !key(&row[0]) || !key(&row[1]) || !external_id(&row[2]) {
                return Err(error(
                    node.id,
                    &format!("invalid lookup key or external ID at record {count}"),
                ));
            }
            let refs = table.entries.entry(row[0].into()).or_default();
            if refs.insert(row[1].into(), row[2].into()).is_some() {
                return Err(error(
                    node.id,
                    &format!("duplicate company and source key at lookup record {count}"),
                ));
            }
        }
        if count == 0 {
            return Err(fail("lookup has no entries"));
        }
        if reader.into_inner().into_inner().limit() == 0 {
            return Err(fail("lookup exceeds 16 MiB"));
        }
        table.unchanged()?;
        Ok(table)
    }

    pub(crate) fn apply(
        &self,
        row: &StringRecord,
        out: &mut StringRecord,
    ) -> Result<(), &'static str> {
        let mapped = self
            .entries
            .get(&row[self.company])
            .and_then(|company| company.get(&row[self.field]))
            .ok_or("missing company-scoped reference")?;
        out.clear();
        for (index, value) in row.iter().enumerate() {
            out.push_field(if index == self.field { mapped } else { value });
        }
        Ok(())
    }

    pub(crate) fn unchanged(&self) -> Result<(), String> {
        if !self.stamp.matches(&self.path) {
            return Err(error(self.node, "lookup changed during the job"));
        }
        Ok(())
    }
}
