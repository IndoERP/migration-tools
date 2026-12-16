//! Inspect a previous Python State ledger without initializing or upgrading it.
//! A matching historical scope is a prerequisite, never permission to replay.
use crate::delivery::Endpoint;
use rusqlite::{Connection, OpenFlags, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const BAD: &str = "Legacy checkpoint is incomplete, unresolved or belongs to another source or destination. Reconcile it separately.";
const OVERLAP: &str = "This entity already has legacy receipts. Reconcile its original identities separately before continuing.";
const EVIDENCE: &str = "Legacy evidence has changed or contains ambiguous business identities. Review the original ledger.";
const BLOB: &str =
    "Referenced archive content is missing or differs from its recorded size or checksum.";
const CHUNK: usize = 128 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub path: PathBuf,
    pub namespace: String,
    pub snapshot: String,
    pub generation: String,
    #[serde(default)]
    pub target_id: Option<String>,
}

#[derive(Default, Debug, Serialize, PartialEq)]
pub struct Summary {
    pub verified: u64,
    pub archived: u64,
    pub unresolved: u64,
    pub in_flight: u64,
    pub incomplete: u64,
}

pub fn inspect(path: &Path) -> Result<Summary, String> {
    open(path).and_then(|db| count(&db, None)).map_err(|_| {
        "Cannot read the checkpoint schema. Keep the original ledger for review.".into()
    })
}

fn open(path: &Path) -> rusqlite::Result<Connection> {
    if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(std::time::Duration::ZERO)?;
    db.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF; BEGIN")?;
    Ok(db)
}

fn count(db: &Connection, scope: Option<(&str, u64)>) -> rusqlite::Result<Summary> {
    let mut result = Summary::default();
    let collect = |query: &str| -> rusqlite::Result<u64> {
        if let Some((ns, company)) = scope {
            db.query_row(
                &format!("{query} AND namespace=? AND company=?"),
                params![ns, company],
                |r| r.get(0),
            )
        } else {
            db.query_row(query, [], |r| r.get(0))
        }
    };
    result.verified = collect(
        "SELECT count(*) FROM records WHERE phase='verified' AND typeof(target_id)='integer' AND target_id>0 AND snapshot IS NOT NULL",
    )?;
    result.unresolved = collect("SELECT count(*) FROM records WHERE 1")? - result.verified;
    result.archived = collect("SELECT count(*) FROM archive WHERE 1")?;
    result.in_flight = collect("SELECT count(*) FROM deliveries WHERE 1")?;
    let scoped: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='run_evidence')",
        [],
        |r| r.get(0),
    )?;
    result.incomplete = if scoped {
        // Include receipt groups with *no* recorded run, including old groups
        // in a partially upgraded database. A complete flag alone is not proof.
        let unproven=collect(
            "WITH groups AS (
                SELECT namespace,company FROM records
                UNION SELECT namespace,company FROM archive
                UNION SELECT namespace,company FROM bindings
                UNION SELECT namespace,company FROM run_evidence
            )
            SELECT count(*) FROM groups g
            LEFT JOIN run_evidence r USING(namespace,company)
            LEFT JOIN bindings b USING(namespace,company)
            WHERE (r.complete IS NOT 1 OR r.scope IS NULL OR b.policy IS NULL OR typeof(r.planned)!='integer'
             OR r.planned!=(SELECT count(*) FROM records WHERE namespace=g.namespace AND company=g.company)
                       +(SELECT count(*) FROM archive WHERE namespace=g.namespace AND company=g.company))"
        )?;
        if unproven == 0 && collect("SELECT count(*) FROM run_evidence WHERE 1")? == 0 {
            1
        } else {
            unproven
        }
    } else {
        1
    };
    Ok(result)
}

// Match the original canonical JSON with sorted object keys. Profile namespace
// is an assertion to check, never the authority for choosing a destination.
fn namespace(endpoint: &Endpoint, source_id: &str, target_id: Option<&str>) -> String {
    let value = serde_json::json!([source_id,{"database":endpoint.database,"id":target_id,"url":endpoint.url}]);
    let bytes = serde_json::to_vec(&value).expect("serializable namespace");
    format!("{:x}", Sha256::digest(bytes))
}

#[derive(Default)]
struct Blobs {
    buffer: Vec<u8>,
    verified: HashMap<String, u64>,
}

impl Blobs {
    fn check(&mut self, db: &Connection, raw: &str) -> Result<(), String> {
        // The original ledger stores no list of binary fields. State.prepare_blob
        // emits exactly this top-level field shape. Ignore nested evidence and
        // ordinary file metadata, and never scan the shared blobs table.
        if !raw.contains("\"sha256\"") || !raw.contains("\"size\"") {
            return Ok(());
        }
        let fields: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(raw).map_err(|_| EVIDENCE)?;
        for field in fields.values().filter_map(serde_json::Value::as_object) {
            if field.len() != 2 || !field.contains_key("sha256") || !field.contains_key("size") {
                continue;
            }
            let sha = field["sha256"]
                .as_str()
                .filter(|s| s.len() == 64)
                .ok_or(BLOB)?;
            let size = field["size"].as_u64().ok_or(BLOB)?;
            if let Some(previous) = self.verified.get(sha) {
                if *previous != size {
                    return Err(BLOB.into());
                }
                continue;
            }
            let id = db
                .prepare_cached("SELECT rowid FROM blobs WHERE sha256=? AND typeof(content)='blob'")
                .and_then(|mut q| q.query_row([sha], |r| r.get::<_, i64>(0)))
                .map_err(|_| BLOB)?;
            let content = db
                .blob_open("main", "blobs", "content", id, true)
                .map_err(|_| BLOB)?;
            if content.len() as u64 != size {
                return Err(BLOB.into());
            }
            let mut hash = Sha256::new();
            self.buffer.resize(CHUNK, 0);
            for offset in (0..content.len()).step_by(CHUNK) {
                let part = &mut self.buffer[..(content.len() - offset).min(CHUNK)];
                content.read_at_exact(part, offset).map_err(|_| BLOB)?;
                hash.update(part);
            }
            if format!("{:x}", hash.finalize()) != sha {
                return Err(BLOB.into());
            }
            if self.verified.len() == 4096 {
                self.verified.clear();
            }
            self.verified.insert(sha.to_string(), size);
        }
        Ok(())
    }
}

// The run digest covers (entity, xid, checksum), not the saved values,
// source key or physical destination ID. Check those bindings independently.
// Never sort full snapshots or attachments into SQLite temporary storage.
fn verify_evidence(
    db: &Connection,
    namespace: &str,
    company: u64,
    source_id: &str,
    source_company: &str,
) -> Result<(), String> {
    let ambiguous: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM records WHERE namespace=? AND company=?
          GROUP BY entity,target_id HAVING count(*)>1)",
            params![namespace, company],
            |r| r.get(0),
        )
        .map_err(|_| BAD)?;
    if ambiguous {
        return Err(EVIDENCE.into());
    }
    let mut stmt=db.prepare(
        "SELECT entity,xid,source_key,snapshot,checksum,0 FROM records WHERE namespace=?1 AND company=?2
         UNION ALL SELECT entity,xid,source_key,payload,checksum,1 FROM archive WHERE namespace=?1 AND company=?2"
    ).map_err(|_|BAD)?;
    let mut rows = stmt.query(params![namespace, company]).map_err(|_| BAD)?;
    let mut blobs = Blobs::default();
    while let Some(row) = rows.next().map_err(|_| BAD)? {
        let field = |i: usize| row.get_ref(i).map_err(|_| BAD)?.as_str().map_err(|_| BAD);
        let entity = field(0)?;
        let xid = field(1)?;
        let keys: Vec<String> = serde_json::from_str(field(2)?).map_err(|_| EVIDENCE)?;
        if keys.is_empty()
            || keys.iter().any(String::is_empty)
            || format!("{:x}", Sha256::digest(field(3)?.as_bytes())) != field(4)?
        {
            return Err(EVIDENCE.into());
        }
        // Python uses a neutral source scope for shared master records,
        // including shared rows from an otherwise company-specific entity.
        let identity = |scope: &str| {
            let mut hash = Sha256::new();
            serde_json::to_writer(&mut hash, &(source_id, scope, entity, &keys))
                .expect("hash accepts strings");
            format!("__import__.mig_{:x}", hash.finalize())
        };
        if xid != identity(source_company) && xid != identity("shared") {
            return Err(EVIDENCE.into());
        }
        if row.get::<_, bool>(5).map_err(|_| BAD)? {
            blobs.check(db, field(3)?)?;
        }
    }
    Ok(())
}

impl Binding {
    /// Python uses BEGIN EXCLUSIVE on this companion database. Keep a shared
    /// transaction open for the entire native operation, including extraction.
    pub(super) fn guard(&self) -> Result<Connection, String> {
        let err =
            "Freeze legacy writes and keep the original SQLite companion lock beside the ledger.";
        let mut lock = self.path.as_os_str().to_owned();
        lock.push(".lock");
        let db = open(Path::new(&lock)).map_err(|_| err)?;
        let journal: String = db
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .map_err(|_| err)?;
        if journal.eq_ignore_ascii_case("wal") {
            return Err(err.into());
        }
        db.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(()))
            .map_err(|_| err)?;
        Ok(db)
    }

    pub(super) fn verify(
        &self,
        endpoint: &Endpoint,
        source: &str,
        source_id: &str,
        alias: &str,
    ) -> Result<Summary, String> {
        if !self.path.is_absolute()
            || [&self.namespace, &self.generation, &self.snapshot]
                .iter()
                .any(|s| s.trim().is_empty())
            || self.namespace != namespace(endpoint, source_id, self.target_id.as_deref())
        {
            return Err(BAD.into());
        }
        let company = endpoint.company;
        let db = open(&self.path).map_err(|_| BAD)?;
        let totals = count(&db, Some((&self.namespace, company))).map_err(|_| BAD)?;
        let (scope, policy): (String, String) = db
            .query_row(
                "SELECT scope,policy FROM run_evidence JOIN bindings USING(namespace,company)
            WHERE namespace=? AND company=? AND complete=1",
                params![self.namespace, company],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|_| BAD)?;
        let scope: [String; 3] = serde_json::from_str(&scope).map_err(|_| BAD)?;
        let policy: [String; 3] = serde_json::from_str(&policy).map_err(|_| BAD)?;
        if scope[0] != self.snapshot
            || scope[1] != self.generation
            || policy[0] != source
            || !matches!(policy[1].as_str(), "native" | "opening")
            || policy[2].parse::<chrono::NaiveDate>().is_err()
            || totals.unresolved != 0
            || totals.in_flight != 0
            || totals.incomplete != 0
        {
            return Err(BAD.into());
        }
        // Match the source fingerprint in State.begin_run without materializing
        // payloads or exporting previous target IDs to the current database.
        let mut stmt = db
            .prepare(
                "SELECT entity,xid,checksum FROM records WHERE namespace=?1 AND company=?2
             UNION ALL SELECT entity,xid,checksum FROM archive WHERE namespace=?1 AND company=?2
             ORDER BY entity,xid",
            )
            .map_err(|_| BAD)?;
        let mut rows = stmt
            .query(params![self.namespace, company])
            .map_err(|_| BAD)?;
        let mut hash = Sha256::new();
        while let Some(row) = rows.next().map_err(|_| BAD)? {
            let field = |i: usize| row.get_ref(i).map_err(|_| BAD)?.as_str().map_err(|_| BAD);
            let entity = field(0)?;
            if entity == alias {
                return Err(OVERLAP.into());
            }
            serde_json::to_writer(&mut hash, &[entity, field(1)?, field(2)?]).map_err(|_| BAD)?;
            hash.update(b"\n");
        }
        if scope[2] != format!("{:x}", hash.finalize()) {
            return Err(BAD.into());
        }
        verify_evidence(&db, &self.namespace, company, source_id, source)?;
        Ok(totals)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const NS: &str = "69727115a400fb2052d3a560ab6ec49785b0135db94c72a67baa87f413b28ba7";
    const CONTACT: &str =
        "__import__.mig_8d60689fb2219ad116cbee0f8c489f44477eaecd5ccd58dd088664dafd73f528";
    const REGION: &str =
        "__import__.mig_f82b069fbaf87b6f910b889f65929258fb1dd9fc53386b3fe2d3a82e0871da83";
    const CONTACT_SHA: &str = "901c49714d1006e2fcc8448f0f145f9a81f371e9563edaac8b66c42d41d8f1fa";
    const REGION_SHA: &str = "36f452b359a6af3046ffeee8ab9f3e63eabd571d8505939fa9b63ce299768b95";
    fn fixture() -> (tempfile::TempDir, Binding, Endpoint, Connection) {
        let dir = tempfile::tempdir().unwrap();
        let binding = Binding {
            path: dir.path().join("ledger"),
            namespace: NS.into(),
            snapshot: "snap".into(),
            generation: "gen".into(),
            target_id: None,
        };
        let endpoint = Endpoint {
            url: "http://127.0.0.1:8070".into(),
            company: 2,
            database: "demo".into(),
            token_env: "DEMO".into(),
        };
        assert!(inspect(&binding.path).is_err() && !binding.path.exists());
        let db = Connection::open(&binding.path).unwrap();
        db.execute_batch(&format!(
            r#"CREATE TABLE records(namespace,company,phase,target_id,snapshot,entity,xid,checksum,source_key);
        CREATE TABLE archive(namespace,company,entity,xid,checksum,source_key,payload);
        CREATE TABLE bindings(namespace,company,policy);
        CREATE TABLE deliveries(namespace,company);
        INSERT INTO records VALUES('{NS}',2,'verified',10,'{{"company_id/.id":"2","name":"Contoh"}}','contacts','{CONTACT}','{CONTACT_SHA}','["7","A"]');
        INSERT INTO archive VALUES('{NS}',2,'regions','{REGION}','{REGION_SHA}','["8"]','{{"name":"North"}}');
        INSERT INTO bindings VALUES('{NS}',2,'["1","native","2024-01-01"]');"#
        ))
        .unwrap();
        assert_eq!(inspect(&binding.path).unwrap().incomplete, 1);
        db.execute_batch(&format!(r#"CREATE TABLE run_evidence(namespace,company,scope,complete,planned);
            INSERT INTO run_evidence VALUES('{NS}',2,'["snap","gen","fd7c7e2617912c8cf6cb5a80dce9a73b78401914d59073063dd287feeb3a16d7"]',1,2);"#)).unwrap();
        (dir, binding, endpoint, db)
    }

    #[test]
    fn require_matching_endpoint_source_and_fingerprint_and_a_new_alias() {
        let (_dir, b, mut endpoint, db) = fixture();
        assert_eq!(
            b.verify(&endpoint, "1", "pilot", "new").unwrap().verified,
            1
        );
        for alias in ["contacts", "regions"] {
            assert_eq!(
                b.verify(&endpoint, "1", "pilot", alias).unwrap_err(),
                OVERLAP
            );
        }
        assert!(b.verify(&endpoint, "1", "different", "new").is_err());
        assert!(b.verify(&endpoint, "2", "pilot", "new").is_err());
        db.execute_batch("UPDATE records SET checksum='different'")
            .unwrap();
        assert!(b.verify(&endpoint, "1", "pilot", "new").is_err());
        db.execute("UPDATE records SET checksum=?", [CONTACT_SHA])
            .unwrap();
        endpoint.database = "other".into();
        assert!(b.verify(&endpoint, "1", "pilot", "new").is_err());
    }

    #[test]
    fn inspect_and_verify_reject_missing_evidence_wrong_counts_and_pending_work() {
        let (_dir, b, e, db) = fixture();
        assert_eq!(
            inspect(&b.path).unwrap(),
            Summary {
                verified: 1,
                archived: 1,
                ..Default::default()
            }
        );
        db.execute_batch(&format!("INSERT INTO deliveries VALUES ('{NS}',2)"))
            .unwrap();
        assert!(b.verify(&e, "1", "pilot", "new").is_err());
        db.execute_batch("DELETE FROM deliveries; UPDATE records SET phase='pending'")
            .unwrap();
        assert_eq!(inspect(&b.path).unwrap().unresolved, 1);
        assert!(b.verify(&e, "1", "pilot", "new").is_err());
        db.execute_batch("UPDATE records SET phase='verified'; UPDATE run_evidence SET planned=3")
            .unwrap();
        assert_eq!(inspect(&b.path).unwrap().incomplete, 1);
        assert!(b.verify(&e, "1", "pilot", "new").is_err());
        db.execute_batch("UPDATE run_evidence SET planned=2;INSERT INTO archive VALUES ('other',3,'regions','demo.other','cc','[]','{}')").unwrap();
        assert_eq!(inspect(&b.path).unwrap().incomplete, 1);
        assert!(b.verify(&e, "1", "pilot", "new").is_ok());
        db.execute_batch("DELETE FROM run_evidence").unwrap();
        assert_eq!(inspect(&b.path).unwrap().incomplete, 2);
        assert!(b.verify(&e, "1", "pilot", "new").is_err());
    }

    #[test]
    fn unchanged_run_digest_cannot_hide_modified_values_or_source_keys() {
        // Preserve the old checksums, scope, number of rows and complete flag.
        // None of these changes is detectable from the run digest alone.
        for change in [
            "UPDATE records SET snapshot='{}'",
            "UPDATE archive SET payload='{}'",
            r#"UPDATE records SET source_key='["7","B"]'"#,
            r#"UPDATE archive SET source_key='["9"]'"#,
        ] {
            let (_dir, b, endpoint, db) = fixture();
            assert!(b.verify(&endpoint, "1", "pilot", "new").is_ok());
            db.execute_batch(change).unwrap();
            assert_eq!(
                b.verify(&endpoint, "1", "pilot", "new").unwrap_err(),
                EVIDENCE
            );
        }
    }

    #[test]
    fn reject_multiple_source_keys_bound_to_one_target_in_the_same_entity() {
        let (_dir, _, _, db) = fixture();
        db.execute_batch(
            r#"INSERT INTO records
               SELECT namespace,company,phase,target_id,snapshot,entity,
                      '__import__.mig_8a9d2e3e836256f7744725244fb49725159d4fd8fbefbc5b1eb2b69b99a5444e',
                      checksum,'["9"]' FROM records;"#
        ).unwrap();
        assert_eq!(
            verify_evidence(&db, NS, 2, "pilot", "1").unwrap_err(),
            EVIDENCE
        );
        db.execute_batch(r#"UPDATE records SET target_id=11 WHERE source_key='["9"]'"#)
            .unwrap();
        verify_evidence(&db, NS, 2, "pilot", "1").unwrap();
    }

    #[test]
    fn verify_only_selected_archive_bytes_including_empty_and_multichunk_content() {
        let (_dir, b, endpoint, db) = fixture();
        db.execute_batch(
            "CREATE TABLE blobs(sha256 TEXT PRIMARY KEY, content BLOB NOT NULL);
            INSERT INTO blobs VALUES('unrelated', x'00');
            INSERT INTO archive VALUES ('other',3,'regions','demo.other','cc','[]','{}')",
        )
        .unwrap();
        let data = vec![13_u8; CHUNK * 2 + 17];
        let sha = format!("{:x}", Sha256::digest(&data));
        let empty = format!("{:x}", Sha256::digest([]));
        let payload = serde_json::json!({
            "copy":{"sha256":sha,"size":data.len()},
            "empty":{"sha256":empty,"size":0},
            "file":{"sha256":sha,"size":data.len()}
        })
        .to_string();
        let checksum = format!("{:x}", Sha256::digest(payload.as_bytes()));
        db.execute(
            "UPDATE archive SET payload=?,checksum=? WHERE namespace=?",
            params![payload, checksum, NS],
        )
        .unwrap();
        let digest = format!(
            "{:x}",
            Sha256::digest(format!(
                "[\"contacts\",\"{CONTACT}\",\"{CONTACT_SHA}\"]\n[\"regions\",\"{REGION}\",\"{checksum}\"]\n"
            ))
        );
        db.execute(
            "UPDATE run_evidence SET scope=?",
            [serde_json::json!(["snap", "gen", digest]).to_string()],
        )
        .unwrap();
        db.execute("INSERT INTO blobs VALUES (?,x'')", [empty])
            .unwrap();
        assert_eq!(b.verify(&endpoint, "1", "pilot", "new").unwrap_err(), BLOB);
        db.execute("INSERT INTO blobs VALUES (?,?)", params![sha, data])
            .unwrap();
        assert!(b.verify(&endpoint, "1", "pilot", "new").is_ok());
        // A same-length change beyond two full chunks must still fail.
        let mut damaged = data;
        *damaged.last_mut().unwrap() ^= 1;
        db.execute(
            "UPDATE blobs SET content=? WHERE sha256=?",
            params![damaged, sha],
        )
        .unwrap();
        assert_eq!(b.verify(&endpoint, "1", "pilot", "new").unwrap_err(), BLOB);
    }

    #[test]
    fn reject_different_sizes_for_a_cached_hash_and_ignore_unrelated_metadata() {
        let db = Connection::open_in_memory().unwrap();
        let mut audit = Blobs::default();
        audit.check(&db,r#"{"document":{"name":"external","sha256":"reference","size":1},"other":[{"sha256":"reference","size":1}]}"#).unwrap();
        db.execute_batch("CREATE TABLE blobs(sha256 TEXT PRIMARY KEY,content BLOB NOT NULL)")
            .unwrap();
        let sha = format!("{:x}", Sha256::digest([0_u8]));
        db.execute("INSERT INTO blobs VALUES (?,x'00')", [&sha])
            .unwrap();
        let reference =
            |size: u64| serde_json::json!({"file":{"sha256":sha,"size":size}}).to_string();
        assert_eq!(audit.check(&db, &reference(2)).unwrap_err(), BLOB);
        audit.check(&db, &reference(1)).unwrap();
        assert_eq!(audit.check(&db, &reference(2)).unwrap_err(), BLOB);
    }

    #[test]
    fn guard_does_not_create_a_missing_companion_and_excludes_legacy_writers() {
        let (d, b, _, _db) = fixture();
        let path = d.path().join("ledger.lock");
        assert!(b.guard().is_err() && !path.exists());
        let writer = Connection::open(path).unwrap();
        writer.busy_timeout(std::time::Duration::ZERO).unwrap();
        let guard = b.guard().unwrap();
        assert!(writer.execute_batch("BEGIN EXCLUSIVE").is_err());
        drop(guard);
        writer.execute_batch("BEGIN EXCLUSIVE").unwrap();
        assert!(b.guard().is_err());
        writer.execute_batch("ROLLBACK").unwrap();
        assert!(b.guard().is_ok());
    }
}
