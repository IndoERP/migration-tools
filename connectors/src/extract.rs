//! Materialize a source as a new private Studio input. Never replace a snapshot.
use super::*;
use erp_flow_core::strict_csv::Checked;
use std::collections::HashSet;
use std::io::{ErrorKind, Read};
use std::path::Path;
use tempfile::NamedTempFile;

impl Request {
    pub fn parse(input: impl Read) -> Result<Self, String> {
        const LIMIT: u64 = 128 * 1024 * 1024;
        let mut bytes = vec![];
        input
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "Cannot read request")?;
        if bytes.len() as u64 > LIMIT {
            return Err("Request exceeds 128 MiB".into());
        }
        serde_json::from_slice(&bytes).map_err(|_| "Invalid connector request".into())
    }
    pub fn check_extract(&self) -> Result<(), String> {
        if !matches!(
            self.config["type"].as_str(),
            Some(
                "file" | "odoo-postgres" | "odoo-rpc" | "odoo-mcp" | "sap" | "dynamics" | "oracle"
            )
        ) || self.operation != "rows"
            || self.allow_write
            || self.entity.trim().is_empty()
        {
            return Err(
                "Select a read-only source request with operation rows and an entity".into(),
            );
        }
        let mut names = HashSet::new();
        if self.fields.is_empty()
            || self
                .fields
                .iter()
                .any(|s| s.trim().is_empty() || !names.insert(s))
        {
            return Err("Select distinct source fields in export order".into());
        }
        Ok(())
    }
}

pub fn read_request(path: &Path) -> Result<Request, String> {
    let err = "Choose a regular JSON request file";
    if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return Err(err.into());
    }
    let mut req = Request::parse(std::fs::File::open(path).map_err(|_| err)?)?;
    // The parent of a bare filename is an empty path, which cannot be canonicalized.
    let parent = path.parent().ok_or(err)?;
    req.base = parent.join(".").canonicalize().map_err(|_| err)?;
    Ok(req)
}

pub fn extract_csv(
    req: &Request,
    path: &Path,
    mut progress: impl FnMut(u64) -> Result<(), String>,
) -> Result<u64, String> {
    req.check_extract()?;
    let err = "Cannot create snapshot. Select a new CSV file in a writable folder";
    if path
        .extension()
        .is_none_or(|s| !s.eq_ignore_ascii_case("csv"))
        || path.try_exists().unwrap_or(true)
    {
        return Err(err.into());
    }
    let mut file = NamedTempFile::new_in(path.parent().ok_or(err)?).map_err(|_| err)?;
    // Count bytes after escaping. A valid source row can exceed Studio's limit
    // once the output delimiter, quotes or encoded binary fields are included.
    let mut writer = csv::Writer::from_writer(Checked::new(file.as_file_mut(), b','));
    let write_error = |error: csv::Error| match error.kind() {
        csv::ErrorKind::Io(e) if e.kind() == ErrorKind::InvalidData => {
            "Invalid snapshot CSV or record exceeds 16 MiB or 65536 fields"
        }
        _ => err,
    };
    // Validate the full header before contacting a remote source.
    writer.write_record(&req.fields).map_err(write_error)?;
    writer
        .flush()
        .map_err(csv::Error::from)
        .map_err(write_error)?;
    let mut count = 0_u64;
    progress(count)?;
    let mut append = |row: Value| {
        for field in &req.fields {
            let cell = row
                .get(field)
                .ok_or("A requested column is missing from the response")?;
            match cell {
                Value::String(text) => writer.write_field(text),
                Value::Null => writer.write_field(""),
                _ => writer.write_field(cell.to_string()),
            }
            .map_err(write_error)?;
        }
        writer.write_record(None::<&str>).map_err(write_error)?;
        count += 1;
        progress(count)
    };
    if matches!(req.config["type"].as_str(), Some("odoo-mcp" | "odoo-rpc")) {
        odoo::run(req, &mut append, true)?;
    } else {
        execute(req, &mut append)?;
    }
    writer
        .flush()
        .map_err(csv::Error::from)
        .map_err(write_error)?;
    drop(writer);
    file.as_file().sync_all().map_err(|_| err)?;
    progress(count)?;
    file.persist_noclobber(path).map_err(|_| err)?;
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Write;

    #[test]
    fn bare_request_name_resolves_to_current_directory() {
        let mut file = NamedTempFile::new_in(".").unwrap();
        file.write_all(br#"{"operation":"list_entities","config":{"type":"file"}}"#)
            .unwrap();
        let name = Path::new(file.path().file_name().unwrap());
        assert_eq!(
            read_request(name).unwrap().base,
            fs::canonicalize(".").unwrap()
        );
    }

    #[test]
    fn snapshot_rejects_oversized_encoded_records_before_publication() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("source.csv");
        let output = dir.path().join("snapshot.csv");
        let mut req = Request {
            operation: "rows".into(),
            config: serde_json::json!({"type":"file","entities":{"row":{"path":"source.csv","delimiter":";"}}}),
            entity: "row".into(),
            fields: vec!["label".into()],
            base: dir.path().to_owned(),
            ..Default::default()
        };
        // This field fits the semicolon source but needs two extra quotes in CSV.
        let mut source = fs::File::create(&input).unwrap();
        source.write_all(b"label\n,").unwrap();
        source.write_all(&vec![b'a'; (16 << 20) - 2]).unwrap();
        drop(source);
        let error = extract_csv(&req, &output, |_| Ok(())).unwrap_err();
        assert!(error.contains("16 MiB"), "{error}");
        assert!(!output.exists());

        req.fields = (0..=65_536).map(|i| format!("col{i}")).collect();
        let error = extract_csv(&req, &output, |_| Ok(())).unwrap_err();
        assert!(error.contains("65536 fields"), "{error}");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn snapshot_is_ordered_cancel_safe_and_never_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("in.csv"), "id,label\n001,\"a,b\"\n002,other\n").unwrap();
        let path = root.join("read.json");
        fs::write(&path,r#"{"config":{"type":"file","entities":{"order":{"path":"in.csv"}}},"operation":"rows","entity":"order","fields":["label","id"]}"#).unwrap();
        let mut req = read_request(&path).unwrap();
        let out = root.join("snap.csv");
        assert!(
            extract_csv(&req, &out, |n| if n == 1 {
                Err("Cancelled".into())
            } else {
                Ok(())
            })
            .is_err()
        );
        assert!(!out.exists());
        assert_eq!(extract_csv(&req, &out, |_| Ok(())).unwrap(), 2);
        assert!(extract_csv(&req, &out, |_| Ok(())).is_err());
        assert_eq!(
            fs::read_to_string(&out).unwrap(),
            "label,id\n\"a,b\",001\nother,002\n"
        );
        req.fields.push("label".into());
        assert!(req.check_extract().is_err());
        req.fields.pop();
        req.config["type"] = "erpforall".into();
        assert!(req.check_extract().is_err());
    }
    #[test]
    fn write_access_never_deserializes() {
        let text = br#"{"operation":"call","config":{"type":"erpforall"},"allow_write":true}"#;
        assert!(Request::parse(&text[..]).is_err());
    }
}
