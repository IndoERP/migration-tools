//! Inspect COPY metadata without restoring, executing SQL, or extracting files.
use super::identifier;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

const MAX_SQL: u64 = 512 << 30;
const MAX_METADATA: u64 = 1 << 30;
const MAX_LINE: u64 = 1 << 20;
const MAX_NAMES: usize = 50_000;
const INVALID: &str = "Incomplete or unsupported Odoo metadata. Provide a PostgreSQL COPY dump.";
const READ_ERROR: &str = "Cannot read the supplied backup.";
const ZIP_ERROR: &str = "Expected one dump.sql at the ZIP root.";
const SIZE_ERROR: &str = "Backup exceeds the inspection size limit.";
type Check<T> = Result<T, &'static str>;

pub(super) fn discover(request: &Value, model: &str) -> Check<Value> {
    let path = Path::new(request["address"].as_str().ok_or(READ_ERROR)?);
    let meta = path.symlink_metadata().map_err(|_| READ_ERROR)?;
    if !meta.is_file() || meta.len() > MAX_SQL {
        return Err("Choose a regular local backup within the size limit.");
    }
    let mut file = File::open(path).map_err(|_| READ_ERROR)?;
    let opened = file.metadata().map_err(|_| READ_ERROR)?;
    if !opened.is_file() || opened.len() != meta.len() {
        return Err(READ_ERROR);
    }
    let mut magic = [0; 5];
    file.read_exact(&mut magic).map_err(|_| READ_ERROR)?;
    file.rewind().map_err(|_| READ_ERROR)?;
    if magic.starts_with(b"PK\x03\x04") {
        archive(file, opened.len(), model)
    } else if &magic == b"PGDMP" {
        custom(file, model)
    } else if path
        .extension()
        .is_some_and(|s| s.eq_ignore_ascii_case("sql"))
    {
        inspect(file, model, opened.len(), true)
    } else {
        Err("Choose an Odoo ZIP, .sql or PostgreSQL custom backup.")
    }
}

// ZipArchive preallocates from the entry count and collapses duplicate names.
// Check the standard single-disk end records before opening the index, then
// verify that all declared entries survived. No filestore member is inflated.
fn index_count(file: &mut File, len: u64) -> Check<usize> {
    let mut tail = vec![0; len.min(65535 + 22 + 20 + 56) as usize];
    file.seek(SeekFrom::End(-(tail.len() as i64)))
        .map_err(|_| READ_ERROR)?;
    file.read_exact(&mut tail).map_err(|_| READ_ERROR)?;
    let pos = tail
        .windows(4)
        .rposition(|s| s == b"PK\x05\x06")
        .ok_or(ZIP_ERROR)?;
    let end = &tail[pos..];
    if end.len() < 22
        || end.len() != 22 + u16::from_le_bytes([end[20], end[21]]) as usize
        || end[4..8] != [0; 4]
        || end[8..10] != end[10..12]
    {
        return Err(ZIP_ERROR);
    }
    let offset = len - end.len() as u64;
    let (count, bytes, start, stop) = if pos >= 76 && &tail[pos - 20..pos - 16] == b"PK\x06\x07" {
        let z = &tail[pos - 76..pos];
        let num = |i| u64::from_le_bytes(z[i..i + 8].try_into().unwrap());
        if &z[..4] != b"PK\x06\x06"
            || num(4) != 44
            || z[16..24] != [0; 8]
            || num(24) != num(32)
            || num(64) != offset - 76
        {
            return Err(ZIP_ERROR);
        }
        (num(32), num(40), num(48), offset - 76)
    } else {
        let num = |i| u32::from_le_bytes(end[i..i + 4].try_into().unwrap()) as u64;
        (
            u16::from_le_bytes([end[10], end[11]]) as u64,
            num(12),
            num(16),
            offset,
        )
    };
    if count == 0
        || count > 250_000
        || bytes > 32 << 20
        || bytes < 46 * count
        || start.checked_add(bytes) != Some(stop)
    {
        return Err("Invalid or oversized archive index. Provide dump.sql separately.");
    }
    Ok(count as usize)
}

fn archive(mut file: File, len: u64, model: &str) -> Check<Value> {
    let entries = index_count(&mut file, len)?;
    let mut zip = zip::ZipArchive::new(BufReader::new(file)).map_err(|_| ZIP_ERROR)?;
    if zip.len() != entries || zip.offset() != 0 {
        return Err(ZIP_ERROR);
    }
    let dump = zip.by_name("dump.sql").map_err(|_| ZIP_ERROR)?;
    let size = dump.size();
    if dump.name_raw() != b"dump.sql"
        || !dump.is_file()
        || dump.encrypted()
        || !matches!(
            dump.compression(),
            zip::CompressionMethod::Stored | zip::CompressionMethod::Deflated
        )
        || size > MAX_SQL
        || size > dump.compressed_size().saturating_mul(500)
    {
        return Err("Unsupported compression or oversized SQL member.");
    }
    inspect(dump, model, size, true)
}

fn custom(file: File, model: &str) -> Check<Value> {
    const ERROR: &str = "pg_restore could not read the backup metadata.";
    // Fixed format and table filters. No database, shell, inherited PG settings
    // or user-supplied flags. The archive descriptor is passed at offset zero.
    let tool = super::postgres_tool("pg_restore")
        .ok_or("Install pg_restore to inspect PostgreSQL custom backups.")?;
    let mut child = Command::new(tool)
        .args([
            "-Fc",
            "-a",
            "-O",
            "-x",
            "-n",
            "public",
            "-f",
            "-",
            "-t",
            "ir_model",
            "-t",
            "ir_model_fields",
            "-t",
            "ir_module_module",
        ])
        .stdin(file)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env_clear()
        .env("LC_ALL", "C")
        .spawn()
        .map_err(|_| ERROR)?;
    let stdout = child.stdout.take().expect("piped output");
    std::thread::scope(|scope| {
        let (done, stop) = std::sync::mpsc::channel();
        let watchdog = scope.spawn(move || {
            // Keep the timeout active after stdout closes until the child exits.
            let deadline = std::time::Instant::now() + Duration::from_secs(300);
            loop {
                if let Ok(Some(status)) = child.try_wait() {
                    return status.success();
                }
                if std::time::Instant::now() >= deadline
                    || stop.recv_timeout(Duration::from_millis(50)) == Ok(true)
                {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
            }
        });
        let result = inspect(stdout, model, MAX_METADATA, false);
        let _ = done.send(result.is_err());
        let success = watchdog.join().map_err(|_| ERROR)?;
        if success { result } else { Err(ERROR) }
    })
}

fn name(raw: &[u8], dotted: bool) -> Check<&str> {
    std::str::from_utf8(raw)
        .ok()
        .filter(|s| s.len() <= 128 && identifier(s, dotted))
        .ok_or(INVALID)
}

fn boolean(raw: &[u8]) -> Check<bool> {
    match raw {
        b"t" => Ok(true),
        b"f" | b"\\N" => Ok(false),
        _ => Err(INVALID),
    }
}

const TABLES: [&str; 3] = ["ir_model", "ir_model_fields", "ir_module_module"];
// Retain column positions only. Registry rows reuse a fixed set of slots,
// regardless of how many custom columns or translated labels are present.
const KEYS: [&str; 7] = [
    "name",
    "model",
    "ttype",
    "relation",
    "state",
    "transient",
    "required",
];
enum Copy {
    Other,
    Registry {
        table: usize,
        columns: Vec<Option<usize>>,
        populated: bool,
    },
}

fn unquote(s: &str) -> &str {
    s.strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(s)
}

fn header(sql: &[u8], seen: &mut [bool; 3]) -> Check<Copy> {
    let body = sql.strip_suffix(b" FROM stdin;").ok_or(INVALID)?;
    let body = std::str::from_utf8(body).map_err(|_| INVALID)?.trim();
    let Some((target, columns)) = body.split_once('(') else {
        return Ok(Copy::Other);
    };
    let target = target
        .trim()
        .strip_prefix("public.")
        .or_else(|| target.trim().strip_prefix("\"public\"."))
        .unwrap_or(target.trim());
    let Some(table) = TABLES.iter().position(|t| *t == unquote(target)) else {
        return Ok(Copy::Other);
    };
    if std::mem::replace(&mut seen[table], true) {
        return Err(INVALID);
    }
    let mut names = BTreeSet::new();
    let mut parsed = Vec::new();
    for column in columns.strip_suffix(')').ok_or(INVALID)?.split(',') {
        let key = unquote(column.trim());
        if parsed.len() >= 1600 || !identifier(key, false) || !names.insert(key) {
            return Err(INVALID);
        }
        parsed.push(KEYS.iter().position(|candidate| *candidate == key));
    }
    Ok(Copy::Registry {
        table,
        columns: parsed,
        populated: false,
    })
}

#[derive(Default)]
struct Registry {
    models: BTreeSet<String>,
    modules: BTreeSet<String>,
    field_models: BTreeSet<String>,
    fields: BTreeMap<String, Value>,
    pending: bool,
}

impl Registry {
    fn row(
        &mut self,
        table: usize,
        columns: &[Option<usize>],
        line: &[u8],
        model: &str,
    ) -> Check<()> {
        let mut values = line.split(|b| *b == b'\t');
        let mut cells = [None; KEYS.len()];
        for &slot in columns {
            let raw = values.next().ok_or(INVALID)?;
            if let Some(i) = slot {
                cells[i] = Some(raw);
            }
        }
        if values.next().is_some() {
            return Err(INVALID);
        }
        let get = |key: &str| KEYS.iter().position(|k| *k == key).and_then(|i| cells[i]);
        let required = |key: &str| get(key).ok_or(INVALID);
        let flag = |key: &str| boolean(get(key).unwrap_or(b"f"));
        match TABLES[table] {
            "ir_model" => {
                let raw = required("model")?;
                if !flag("transient")? {
                    self.models.insert(name(raw, true)?.to_owned());
                }
            }
            "ir_module_module" => {
                let raw = required("name")?;
                match required("state")? {
                    b"installed" => {
                        self.modules.insert(name(raw, false)?.to_owned());
                    }
                    b"to install" | b"to upgrade" | b"to remove" => self.pending = true,
                    _ => {}
                }
            }
            _ => {
                let owner = name(required("model")?, true)?;
                let raw_name = required("name")?;
                let raw_kind = required("ttype")?;
                if !self.field_models.contains(owner) {
                    self.field_models.insert(owner.to_owned());
                }
                if owner == model {
                    let key = name(raw_name, false)?;
                    let relation = match get("relation") {
                        None | Some(b"" | b"\\N") => "",
                        Some(raw) => name(raw, true)?,
                    };
                    let item = json!({
                        "name": key,
                        "type": name(raw_kind, false)?,
                        "relation": relation,
                        "required": flag("required")?,
                    });
                    if self.fields.insert(key.to_owned(), item).is_some() {
                        return Err(INVALID);
                    }
                }
            }
        }
        if self.models.len() > MAX_NAMES
            || self.fields.len() > MAX_NAMES
            || self.modules.len() > MAX_NAMES
            || self.field_models.len() > MAX_NAMES
        {
            return Err("Too many identifiers in backup metadata.");
        }
        Ok(())
    }

    fn finish(self, model: &str) -> Check<Value> {
        if self.modules.is_empty() || self.models.is_disjoint(&self.field_models) {
            return Err(INVALID);
        }
        if !model.is_empty() && (!self.models.contains(model) || self.fields.is_empty()) {
            return Err("Requested persistent model or its fields are unavailable.");
        }
        let mut warnings =
            vec!["Backup metadata only. Verify installed fields and permissions on the target."];
        if self.pending {
            warnings.push("Some modules have pending installation changes.");
        }
        Ok(json!({
            "models": self.models,
            "modules": self.modules,
            "fields": self.fields.into_values().collect::<Vec<_>>(),
            "warnings": warnings,
        }))
    }
}

fn inspect(reader: impl Read, model: &str, limit: u64, exact: bool) -> Check<Value> {
    let mut reader = BufReader::with_capacity(65536, reader);
    let mut result = Registry::default();
    let mut seen = [false; 3];
    let mut table = None;
    let mut restriction = None;
    let mut line = Vec::new();
    let mut bytes = 0;
    let mut metadata = 0;
    let mut draining = false;
    loop {
        line.clear();
        let n = reader
            .by_ref()
            .take(MAX_LINE)
            .read_until(b'\n', &mut line)
            .map_err(|_| READ_ERROR)? as u64;
        if n == 0 {
            break;
        }
        bytes += n;
        if bytes > limit {
            return Err(SIZE_ERROR);
        }
        if n == MAX_LINE && !line.ends_with(b"\n") {
            if !matches!(table, Some(Copy::Other)) {
                return Err("SQL statement or metadata row too large.");
            }
            draining = true;
            continue;
        }
        if std::mem::take(&mut draining) {
            continue;
        }
        let row = line.strip_suffix(b"\n").unwrap_or(&line);
        let row = row.strip_suffix(b"\r").unwrap_or(row);
        if let Some(copy) = &mut table {
            if row == b"\\." {
                if matches!(
                    copy,
                    Copy::Registry {
                        populated: false,
                        ..
                    }
                ) {
                    return Err(INVALID);
                }
                table = None;
            } else if let Copy::Registry {
                table,
                columns,
                populated,
            } = copy
            {
                metadata += n;
                if metadata > MAX_METADATA {
                    return Err(SIZE_ERROR);
                }
                result.row(*table, columns, row, model)?;
                *populated = true;
            }
            continue;
        }
        let sql = row.trim_ascii();
        if let Some(body) = sql.strip_prefix(b"COPY ") {
            table = Some(header(body, &mut seen)?);
        } else if sql.starts_with(b"\\") {
            if let Some(key) = sql.strip_prefix(b"\\restrict ")
                && restriction.is_none()
                && !key.is_empty()
                && key.iter().all(u8::is_ascii_alphanumeric)
            {
                restriction = Some(key.to_vec());
            } else if restriction.is_some()
                && sql.strip_prefix(b"\\unrestrict ") == restriction.as_deref()
            {
                restriction = None;
            } else {
                return Err("Unexpected psql command in backup.");
            }
        }
    }
    if table.is_some() || restriction.is_some() || seen != [true; 3] || (exact && bytes != limit) {
        return Err(INVALID);
    }
    result.finish(model)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};
    use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

    const SQL: &str = r#"\restrict Tag1
COPY public.other (note) FROM stdin;
COPY ir_model (model) FROM stdin;
private-row
\.
COPY "public"."ir_model" ("model", transient, label) FROM stdin;
x_demo.site	f	private-label
res.partner	f	private-label
demo.wizard	t	private-label
\.
COPY public.ir_model_fields (name, model, ttype, relation, "required", help) FROM stdin;
partner_id	x_demo.site	many2one	res.partner	f	private-help
name	x_demo.site	char	\N	t	private-help
name	res.partner	char	\N	f	private-help
\.
COPY ir_module_module (name, state) FROM stdin;
x_example	installed
base	installed
pending	to upgrade
unavailable	uninstalled
\.
\unrestrict Tag1
"#;

    fn run(data: &[u8], model: &str) -> Check<Value> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("private.sql");
        std::fs::write(&path, data).unwrap();
        let result = discover(&json!({"address":path}), model);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        result
    }

    #[test]
    fn returns_only_sorted_persistent_metadata_and_requested_fields() {
        let bytes = SQL.replace('\n', "\r\n");
        let inventory = run(bytes.as_bytes(), "").unwrap();
        assert_eq!(inventory["models"], json!(["res.partner", "x_demo.site"]));
        assert_eq!(inventory["modules"], json!(["base", "x_example"]));
        assert_eq!(inventory["fields"], json!([]));
        assert_eq!(inventory["warnings"].as_array().unwrap().len(), 2);
        let details = run(bytes.as_bytes(), "x_demo.site").unwrap();
        assert_eq!(
            details["fields"],
            json!([
                {"name":"name","type":"char","relation":"","required":true},
                {"name":"partner_id","type":"many2one","relation":"res.partner","required":false}
            ])
        );
        assert!(!details.to_string().contains("private"));
        assert!(run(SQL.as_bytes(), "demo.wizard").is_err());
        assert!(run(SQL.as_bytes(), "missing").is_err());
    }

    #[test]
    fn rejects_unsafe_or_incomplete_metadata_without_echoing_inputs() {
        for bad in [
            String::new(),
            SQL.repeat(2),
            SQL.split("COPY ir_module").next().unwrap().to_owned(),
            SQL.replace("\\unrestrict Tag1", "\\unrestrict Tag2"),
            SQL.replace("model, ttype", "model, model"),
            SQL.replace("name\tx_demo", "name\tprivate\tx_demo"),
            SQL.replace("name\tx_demo", "partner_id\tx_demo"),
            SQL.replace("char\t\\N\tt", "char\t\\N\t?"),
            SQL.replace("base\t", "private-name\t"),
            format!("{SQL}\\i private.sql\n"),
            format!("{SQL}COPY private FROM PROGRAM 'private-command';\n"),
        ] {
            assert!(
                !run(bad.as_bytes(), "x_demo.site")
                    .unwrap_err()
                    .contains("private")
            );
        }
    }

    #[test]
    fn skips_large_unrelated_rows_but_enforces_metadata_limits() {
        let large = "z".repeat(MAX_LINE as usize * 2);
        let data = SQL
            .replace("private-row", &format!("{large}\\."))
            .into_bytes();
        assert!(inspect(data.as_slice(), "", MAX_SQL, false).is_ok());
        assert!(inspect(data.as_slice(), "", MAX_LINE, false).is_err());
        assert!(inspect(data.as_slice(), "", data.len() as u64 + 1, true).is_err());
        assert!(run(SQL.replace("private-label", &large).as_bytes(), "").is_err());
    }

    fn zipped(items: &[(&str, &str)], method: CompressionMethod) -> Vec<u8> {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        for (file, content) in items {
            zip.start_file(
                *file,
                SimpleFileOptions::default().compression_method(method),
            )
            .unwrap();
            zip.write_all(content.as_bytes()).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    #[test]
    fn streams_only_root_dump_and_checks_integrity_and_size() {
        use CompressionMethod::{Deflated, Stored};
        for method in [Stored, Deflated] {
            let data = zipped(&[("dump.sql", SQL), ("../private", "private-file")], method);
            assert_eq!(
                run(&data, "res.partner").unwrap(),
                run(SQL.as_bytes(), "res.partner").unwrap()
            );
            assert!(run(&data[..data.len() - 12], "").is_err());
        }
        let mut duplicate = zipped(&[("dump.sql", SQL), ("dupe.sql", SQL)], Stored);
        for i in 0..duplicate.len() - 7 {
            if &duplicate[i..i + 8] == b"dupe.sql" {
                duplicate[i..i + 8].copy_from_slice(b"dump.sql");
            }
        }
        assert!(run(&duplicate, "").is_err());
        let mut corrupt = zipped(&[("dump.sql", SQL)], Stored);
        let pos = corrupt.windows(7).position(|w| w == b"private").unwrap();
        corrupt[pos] = b'x';
        assert!(run(&corrupt, "").is_err());
        assert!(run(&zipped(&[("nested/dump.sql", SQL)], Stored), "").is_err());
        let oversized = format!("{SQL}{}", " ".repeat(2_000_000));
        assert!(run(&zipped(&[("dump.sql", &oversized)], Deflated), "").is_err());
    }

    #[test]
    fn validates_zip64_directory_before_allocating_entries() {
        // Promote a one-file archive to ZIP64 without a multi-gigabyte fixture.
        let mut data = zipped(&[("dump.sql", SQL)], CompressionMethod::Stored);
        let offset = data.len() - 22;
        let mut end = data.split_off(offset);
        let index_size = u32::from_le_bytes(end[12..16].try_into().unwrap()) as u64;
        let index_start = u32::from_le_bytes(end[16..20].try_into().unwrap()) as u64;
        data.extend_from_slice(b"PK\x06\x06");
        data.extend_from_slice(&44u64.to_le_bytes());
        data.extend_from_slice(&[45, 0, 45, 0]);
        for value in [0, 1, 1, index_size, index_start] {
            data.extend_from_slice(&value.to_le_bytes());
        }
        data.extend_from_slice(b"PK\x06\x07");
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&(offset as u64).to_le_bytes());
        data.extend_from_slice(&1u32.to_le_bytes());
        end[8..20].fill(0xff);
        data.extend_from_slice(&end);
        assert_eq!(run(&data, "").unwrap(), run(SQL.as_bytes(), "").unwrap());
        data[offset + 24..offset + 40].fill(0xff);
        assert!(run(&data, "").is_err());
    }

    #[test]
    fn rejects_malformed_custom_dump_without_external_diagnostics() {
        let reason = run(b"PGDMPprivate-invalid", "").unwrap_err();
        assert!(!reason.contains("private"));
    }

    #[cfg(unix)]
    #[test]
    fn no_symlinks_or_directories() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source.sql");
        let link = dir.path().join("link.sql");
        std::fs::write(&path, SQL).unwrap();
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(discover(&json!({"address":link}), "").is_err());
        assert!(discover(&json!({"address":dir.path()}), "").is_err());
    }
}
