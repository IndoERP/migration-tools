//! Read-only integrity audit of a single local archive scope. One JSON request
//! on stdin, newline-delimited aggregate events on stdout, no payloads in errors.
#![forbid(unsafe_code)]

use rusqlite::{params, Connection, OpenFlags};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    version: u8,
    path: PathBuf,
    namespace: String,
    company: i64,
    entity: String,
    blob_fields: Vec<String>,
    batch_size: u64,
}

#[derive(Debug, PartialEq)]
enum Error {
    Request,
    Ledger,
    Payload,
    Blob,
    Output,
}

impl From<rusqlite::Error> for Error {
    fn from(_: rusqlite::Error) -> Self {
        Self::Ledger
    }
}

fn read_request(input: impl Read) -> Result<Request, Error> {
    const LIMIT: u64 = 65536;
    let mut buffer = Vec::new();
    input
        .take(LIMIT + 1)
        .read_to_end(&mut buffer)
        .map_err(|_| Error::Request)?;
    if buffer.len() as u64 > LIMIT {
        return Err(Error::Request);
    }
    let req: Request = serde_json::from_slice(&buffer).map_err(|_| Error::Request)?;
    let mut names = HashSet::new();
    if req.version != 1
        || req.path.as_os_str().is_empty()
        || req.company < 1
        || req.namespace.is_empty()
        || req.entity.is_empty()
        || req.batch_size == 0
        || req
            .blob_fields
            .iter()
            .any(|s| s.is_empty() || !names.insert(s))
    {
        return Err(Error::Request);
    }
    Ok(req)
}

fn event(out: &mut impl Write, value: Value) -> Result<(), Error> {
    writeln!(out, "{value}")
        .and_then(|_| out.flush())
        .map_err(|_| Error::Output)
}

fn audit(db: &Connection, req: &Request, out: &mut impl Write) -> Result<(), Error> {
    // Read a single snapshot, including all attachments. No immutable flag: it
    // would ignore committed changes still in a WAL.
    db.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF; BEGIN")?;
    let mut statement = db.prepare(
        "SELECT payload,checksum FROM archive WHERE namespace=? AND company=? AND entity=?",
    )?;
    let mut rows = statement.query(params![req.namespace, req.company, req.entity])?;
    let mut verified = HashMap::new();
    let (mut count, mut blobs, mut bytes) = (0_u64, 0_u64, 0_u64);
    while let Some(row) = rows.next()? {
        // Hash the producer's canonical UTF-8 bytes without formatting numbers
        // or reordering fields a second time.
        let raw = row.get_ref(0)?.as_str().map_err(|_| Error::Payload)?;
        let checksum = row.get_ref(1)?.as_str().map_err(|_| Error::Payload)?;
        if format!("{:x}", Sha256::digest(raw)) != checksum {
            return Err(Error::Payload);
        }
        let data: Value = serde_json::from_str(raw).map_err(|_| Error::Payload)?;
        if !data.is_object() {
            return Err(Error::Payload);
        }
        for field in &req.blob_fields {
            let entry = data.get(field).ok_or(Error::Blob)?;
            let sha = entry["sha256"].as_str().ok_or(Error::Blob)?;
            let size = entry["size"].as_u64().ok_or(Error::Blob)?;
            if let Some(known) = verified.get(sha) {
                if size != *known {
                    return Err(Error::Blob);
                }
            } else {
                let row_id: i64 = db
                    .prepare_cached(
                        "SELECT rowid FROM blobs WHERE sha256=? AND typeof(content)='blob'",
                    )?
                    .query_row([sha], |r| r.get(0))
                    .map_err(|_| Error::Blob)?;
                let mut content = db.blob_open("main", "blobs", "content", row_id, true)?;
                let mut digest = Sha256::new();
                if content.len() as u64 != size
                    || io::copy(&mut content, &mut digest).map_err(|_| Error::Blob)? != size
                    || format!("{:x}", digest.finalize()) != sha
                {
                    return Err(Error::Blob);
                }
                // Bound deduplication memory independently of total archive size.
                if verified.len() == 4096 {
                    verified.clear();
                }
                verified.insert(sha.to_owned(), size);
            }
            blobs += 1;
            bytes = bytes.checked_add(size).ok_or(Error::Blob)?;
        }
        count += 1;
        if count % req.batch_size == 0 {
            event(out, json!({"progress":count}))?;
        }
    }
    if count % req.batch_size != 0 {
        event(out, json!({"progress":count}))?;
    }
    event(out, json!({"rows":count, "blobs":blobs, "bytes":bytes}))
}

fn run() -> Result<(), Error> {
    let req = read_request(io::stdin().lock())?;
    let db = Connection::open_with_flags(
        &req.path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    audit(&db, &req, &mut io::stdout().lock())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            let _ = event(
                &mut io::stdout().lock(),
                json!({"error":format!("{err:?}")}),
            );
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> Request {
        Request {
            version: 1,
            path: "synthetic.db".into(),
            namespace: "demo".into(),
            company: 3,
            entity: "doc".into(),
            blob_fields: vec!["file".into()],
            batch_size: 2,
        }
    }

    fn ledger() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE archive(namespace TEXT,company INTEGER,entity TEXT,payload TEXT,checksum TEXT);
             CREATE TABLE blobs(sha256 TEXT PRIMARY KEY,content BLOB);
             INSERT INTO archive VALUES ('other',3,'doc','invalid','invalid'),
                                        ('demo',2,'doc','invalid','invalid'),
                                        ('demo',3,'other','invalid','invalid');",
        )
        .unwrap();
        db
    }

    fn store(db: &Connection, data: &[u8], declared_size: usize) {
        let hash = format!("{:x}", Sha256::digest(data));
        let raw = json!({"file":{"sha256":hash, "size":declared_size}}).to_string();
        let checksum = format!("{:x}", Sha256::digest(&raw));
        db.execute(
            "INSERT OR IGNORE INTO blobs VALUES (?,?)",
            params![hash, data],
        )
        .unwrap();
        db.execute(
            "INSERT INTO archive VALUES ('demo',3,'doc',?,?)",
            params![raw, checksum],
        )
        .unwrap();
    }

    #[test]
    fn scopes_rows_and_counts_each_reference_without_rewriting_content() {
        let db = ledger();
        let large = vec![7; 200_000];
        store(&db, &large, large.len());
        store(&db, &large, large.len());
        store(&db, &[], 0);
        let mut output = Vec::new();
        audit(&db, &request(), &mut output).unwrap();
        let text = String::from_utf8(output).unwrap();
        let events: Vec<Value> = text
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        assert_eq!(
            events,
            [
                json!({"progress":2}),
                json!({"progress":3}),
                json!({"rows":3,"blobs":3,"bytes":400000}),
            ]
        );
        assert!(db.execute("DELETE FROM blobs", []).is_err());
    }

    #[test]
    fn repeated_digest_cannot_hide_a_size_mismatch() {
        let db = ledger();
        store(&db, b"test", 4);
        store(&db, b"test", 5);
        assert_eq!(audit(&db, &request(), &mut Vec::new()), Err(Error::Blob));
    }

    #[test]
    fn missing_or_changed_content_never_completes() {
        for sql in ["UPDATE blobs SET content=x'00'", "DELETE FROM blobs"] {
            let db = ledger();
            store(&db, b"x", 1);
            db.execute(sql, []).unwrap();
            let mut output = Vec::new();
            assert_eq!(audit(&db, &request(), &mut output), Err(Error::Blob));
            assert!(output.is_empty());
        }
    }

    #[test]
    fn corrupted_payload_is_not_reported_as_valid() {
        let db = ledger();
        store(&db, b"x", 1);
        db.execute("UPDATE archive SET payload='{}'", []).unwrap();
        assert_eq!(audit(&db, &request(), &mut Vec::new()), Err(Error::Payload));
    }

    #[test]
    fn rejects_duplicate_fields_and_empty_progress_intervals() {
        for (fields, interval) in [(vec!["a", "a"], 1), (vec!["a"], 0)] {
            let raw = json!({"version":1,"path":"d","namespace":"x","company":1,"entity":"e","blob_fields":fields,"batch_size":interval}).to_string();
            assert!(matches!(read_request(raw.as_bytes()), Err(Error::Request)));
        }
    }
}
