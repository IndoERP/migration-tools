//! Inspect a previous State ledger or identity map without upgrading it.
//! A matching historical scope is a prerequisite, never permission to replay.
mod acceptance;
mod directory;
mod maps;
mod physical;
use crate::delivery::Endpoint;
use rusqlite::{Connection, OpenFlags, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

const BAD: &str = "Legacy checkpoint is incomplete, unresolved or belongs to another source or destination. Reconcile it separately.";
const OVERLAP: &str = "This entity already has legacy receipts. Reconcile its original identities separately before continuing.";
const EVIDENCE: &str = "Legacy evidence has changed or contains ambiguous business identities. Review the original ledger.";
const BLOB: &str =
    "Referenced archive content is missing or differs from its recorded size or checksum.";
const CHUNK: usize = 128 * 1024;
const SCHEMA: &str = "Cannot read the checkpoint schema. Keep the original ledger for review.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub path: PathBuf,
    pub namespace: String,
    pub snapshot: String,
    pub generation: String,
    #[serde(default)]
    pub target_id: Option<String>,
    #[serde(default)]
    pub physical_returns: HashMap<String, u64>,
}

#[derive(Default, Debug, Serialize, PartialEq)]
pub struct Summary {
    pub verified: u64,
    pub archived: u64,
    pub counted: u64,
    pub linked: u64,
    pub physical_returns: u64,
    pub unresolved: u64,
    pub in_flight: u64,
    pub incomplete: u64,
    pub mappings: u64,
    pub synthetic: u64,
    pub held: u64,
    pub controls: u64,
    pub groups: u64,
}

impl Summary {
    pub fn blocked(&self) -> bool {
        self.unresolved != 0 || self.in_flight != 0 || self.incomplete != 0 || self.held != 0
    }

    pub fn message(&self) -> String {
        let mut text = format!(
            "SQLite   ·   {} verified   ·   {} archived   ·   {} unresolved   ·   {} in flight   ·   {} incomplete or unproven runs",
            self.verified, self.archived, self.unresolved, self.in_flight, self.incomplete
        );
        if self.held > 0 {
            text.push_str(&format!("   ·   {} held", self.held));
        }
        if self.counted > 0 || self.linked > 0 {
            text.push_str(&format!(
                "   ·   {} stock counts   ·   {} linked variants",
                self.counted, self.linked
            ));
        }
        if self.mappings > 0 {
            text.push_str(&format!(
                "   ·   {} local mappings ({} synthetic keys)",
                self.mappings, self.synthetic
            ));
        }
        if self.physical_returns > 0 {
            text.push_str(&format!(
                "   ·   {} stock return bindings",
                self.physical_returns
            ));
        }
        if self.controls > 0 {
            text.push_str(&format!(
                "   ·   {} population checks   ·   {} group totals",
                self.controls, self.groups
            ));
        }
        text
    }
}

pub fn inspect(path: &Path) -> Result<Summary, String> {
    inspect_with_cancel(path, &AtomicBool::new(false))
}

fn running(stop: &AtomicBool) -> Result<(), String> {
    if stop.load(Ordering::Relaxed) {
        return Err("Checkpoint inspection stopped.".into());
    }
    Ok(())
}

fn table(db: &Connection, name: &str) -> Result<bool, String> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name=? AND type='table')",
        [name],
        |r| r.get(0),
    )
    .map_err(|_| SCHEMA.into())
}

pub fn inspect_with_cancel(path: &Path, stop: &AtomicBool) -> Result<Summary, String> {
    running(stop)?;
    if path
        .extension()
        .is_some_and(|s| s.eq_ignore_ascii_case("json"))
    {
        return acceptance::inspect(path, stop);
    }
    let db = open(path).map_err(|_| SCHEMA)?;
    let state = table(&db, "records")?;
    if table(&db, "physical_return")? {
        physical::verify_scopes(&db)?;
    }
    let mut totals = Summary::default();
    if state {
        totals = count(&db, None).map_err(|_| SCHEMA)?;
        if table(&db, "employee_link_receipts")? && !totals.blocked() {
            directory::verify_scopes(&db)?;
        }
        // Counts alone do not prove the content of a completed run.
        if !totals.blocked() {
            let mut stmt = db
                .prepare("SELECT namespace,company FROM run_evidence")
                .map_err(|_| SCHEMA)?;
            let mut rows = stmt.query([]).map_err(|_| SCHEMA)?;
            while let Some(row) = rows.next().map_err(|_| SCHEMA)? {
                running(stop)?;
                let ns: String = row.get(0).map_err(|_| BAD)?;
                let company: u64 = row.get(1).map_err(|_| BAD)?;
                let (_, policy) = run_scope(&db, &ns, company, None, stop)?;
                verify_rows(&db, &ns, company, None, &policy, &HashMap::new(), stop)?;
            }
        }
    }
    let found = maps::inspect(&db, &mut totals, stop)?;
    if !state {
        if !found {
            return Err(SCHEMA.into());
        }
        if totals.mappings == 0 && totals.verified == 0 && !totals.blocked() {
            totals.incomplete = 1;
        }
    }
    running(stop)?;
    Ok(totals)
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
    // Counted stock has no target ID. Generated child variants do. Both
    // terminal phases require their archived source row in the same scope.
    result.counted=collect("SELECT count(*) FROM records r WHERE phase='counted'
        AND target_id IS NULL AND snapshot IS NOT NULL AND EXISTS(
            SELECT 1 FROM archive a WHERE a.namespace=r.namespace AND a.company=r.company AND a.xid=r.xid)")?;
    result.linked=collect("SELECT count(*) FROM records r WHERE phase='variant_linked'
        AND typeof(target_id)='integer' AND target_id>0 AND snapshot IS NOT NULL AND EXISTS(
            SELECT 1 FROM archive a WHERE a.namespace=r.namespace AND a.company=r.company AND a.xid=r.xid)")?;
    result.unresolved = collect("SELECT count(*) FROM records WHERE 1")?
        - result.verified
        - result.counted
        - result.linked;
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
        let unproven = collect(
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
             OR 1!=(SELECT count(*) FROM run_evidence WHERE namespace=g.namespace AND company=g.company)
             OR 1!=(SELECT count(*) FROM bindings WHERE namespace=g.namespace AND company=g.company)
             OR r.planned!=(SELECT count(*) FROM records WHERE namespace=g.namespace AND company=g.company)
                       +(SELECT count(*) FROM archive a WHERE namespace=g.namespace AND company=g.company
                          AND NOT EXISTS (SELECT 1 FROM records d WHERE d.namespace=g.namespace AND d.company=g.company AND d.xid=a.xid)))"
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
    fn check(
        &mut self,
        db: &Connection,
        fields: &serde_json::Value,
        stop: &AtomicBool,
    ) -> Result<(), String> {
        // The original ledger stores no list of binary fields. State.prepare_blob
        // emits exactly this top-level field shape. Ignore nested evidence and
        // ordinary file metadata, and never scan the shared blobs table.
        let fields = fields.as_object().ok_or(EVIDENCE)?;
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
                running(stop)?;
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
fn verify_rows(
    db: &Connection,
    namespace: &str,
    company: u64,
    source_id: Option<&str>,
    policy: &Triple,
    returns: &HashMap<String, u64>,
    stop: &AtomicBool,
) -> Result<(), String> {
    let source_company = policy[0].as_str();
    let mut stock =
        physical::Returns::load(db, namespace, company, source_id, policy, returns, stop)?;
    let ambiguous: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM records WHERE namespace=?1 AND company=?2 AND target_id IS NOT NULL
          GROUP BY entity,target_id HAVING count(*)>1)
          OR EXISTS(SELECT 1 FROM archive WHERE namespace=?1 AND company=?2 GROUP BY xid HAVING count(*)>1)
          OR EXISTS(SELECT 1 FROM records WHERE namespace=?1 AND company=?2 GROUP BY xid HAVING count(*)>1)
          OR EXISTS(SELECT 1 FROM records r JOIN archive a USING(namespace,company,xid)
              WHERE namespace=?1 AND company=?2 AND (r.entity IS NOT a.entity OR
                  r.source_key IS NOT a.source_key OR r.checksum IS NOT a.checksum))",
            params![namespace, company],
            |r| r.get(0),
        )
        .map_err(|_| BAD)?;
    if ambiguous {
        return Err(EVIDENCE.into());
    }
    if table(db, "employee_link_receipts")? {
        directory::verify(db, namespace, company, stop)?;
    }
    let mut stmt = db.prepare(
        "SELECT entity,xid,source_key,snapshot,checksum,0 FROM records WHERE namespace=?1 AND company=?2
         UNION ALL SELECT entity,xid,source_key,payload,checksum,1 FROM archive WHERE namespace=?1 AND company=?2"
    ).map_err(|_| BAD)?;
    let mut rows = stmt.query(params![namespace, company]).map_err(|_| BAD)?;
    let mut blobs = Blobs::default();
    let target = company.to_string();
    while let Some(row) = rows.next().map_err(|_| BAD)? {
        running(stop)?;
        let field = |i: usize| row.get_ref(i).map_err(|_| BAD)?.as_str().map_err(|_| BAD);
        let entity = field(0)?;
        let xid = field(1)?;
        let keys: Vec<String> = serde_json::from_str(field(2)?).map_err(|_| EVIDENCE)?;
        if entity.is_empty()
            || !xid.strip_prefix("__import__.mig_").is_some_and(sha256)
            || keys.is_empty()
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
        if source_id.is_some() && xid != identity(source_company) && xid != identity("shared") {
            return Err(EVIDENCE.into());
        }
        let data = crate::report::parse(field(3)?.as_bytes()).map_err(|_| EVIDENCE)?;
        if !data.is_object() {
            return Err(EVIDENCE.into());
        }
        if row.get::<_, bool>(5).map_err(|_| BAD)? {
            blobs.check(db, &data, stop)?;
            stock.observe(entity, &keys, &data)?;
        } else if let Some(owner) = data.get("company_id/.id") {
            // A shared record is stored with a blank ownership field.
            let owner = owner.as_str().ok_or(EVIDENCE)?;
            if (!owner.is_empty() && owner != target)
                || (source_id.is_some() && owner.is_empty() != (xid == identity("shared")))
            {
                return Err(EVIDENCE.into());
            }
        }
    }
    stock.finish(db, namespace, company, stop)
}

fn sha256(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

type Triple = [String; 3];

fn run_scope(
    db: &Connection,
    ns: &str,
    company: u64,
    alias: Option<&str>,
    stop: &AtomicBool,
) -> Result<(Triple, Triple), String> {
    let (scope, policy): (String, String) = db
        .query_row(
            "SELECT scope,policy FROM run_evidence JOIN bindings USING(namespace,company)
        WHERE namespace=? AND company=? AND complete=1",
            params![ns, company],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(|_| BAD)?;
    let scope: Triple = serde_json::from_str(&scope).map_err(|_| BAD)?;
    let policy: Triple = serde_json::from_str(&policy).map_err(|_| BAD)?;
    if company == 0
        || !sha256(ns)
        || scope[..2].iter().any(|s| s.trim().is_empty())
        || policy[0].trim().is_empty()
        || policy[0] == "shared"
        || !matches!(policy[1].as_str(), "native" | "opening")
        || policy[2].parse::<chrono::NaiveDate>().is_err()
    {
        return Err(BAD.into());
    }
    // Staged invoices can have both an archive and a verified write receipt.
    // The original run fingerprint covers each staged identity exactly once.
    let mut stmt = db
        .prepare(
            "SELECT entity,xid,checksum FROM records WHERE namespace=?1 AND company=?2
         UNION SELECT entity,xid,checksum FROM archive WHERE namespace=?1 AND company=?2
         ORDER BY entity,xid",
        )
        .map_err(|_| BAD)?;
    let mut rows = stmt.query(params![ns, company]).map_err(|_| BAD)?;
    let mut hash = Sha256::new();
    while let Some(row) = rows.next().map_err(|_| BAD)? {
        running(stop)?;
        let field = |i: usize| row.get_ref(i).map_err(|_| BAD)?.as_str().map_err(|_| BAD);
        let entity = field(0)?;
        if Some(entity) == alias {
            return Err(OVERLAP.into());
        }
        serde_json::to_writer(&mut hash, &[entity, field(1)?, field(2)?]).map_err(|_| BAD)?;
        hash.update(b"\n");
    }
    if scope[2] != format!("{:x}", hash.finalize()) {
        return Err(BAD.into());
    }
    Ok((scope, policy))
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
        let mut totals = count(&db, Some((&self.namespace, company))).map_err(|_| BAD)?;
        if totals.blocked() {
            return Err(BAD.into());
        }
        let stop = AtomicBool::new(false);
        let (scope, policy) = run_scope(&db, &self.namespace, company, Some(alias), &stop)?;
        if scope[0] != self.snapshot || scope[1] != self.generation || policy[0] != source {
            return Err(BAD.into());
        }
        verify_rows(
            &db,
            &self.namespace,
            company,
            Some(source_id),
            &policy,
            &self.physical_returns,
            &stop,
        )?;
        totals.physical_returns = self.physical_returns.len() as u64;
        Ok(totals)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    static RUNNING: AtomicBool = AtomicBool::new(false);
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
            physical_returns: HashMap::new(),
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
    fn stock_return_bindings_require_reviewed_ids_and_matching_archived_events() {
        use serde_json::json;
        let (dir, mut binding, endpoint, db) = fixture();
        db.execute_batch(
            "DELETE FROM records; DELETE FROM archive;
            CREATE TABLE physical_return(namespace,company,xid,target);",
        )
        .unwrap();
        let transfer =
            "__import__.mig_f50fa4d5b6248f7ac77b383904918c9f8ce34ac789f6ef6e161114621463998f";
        db.execute(
            "INSERT INTO physical_return VALUES(?,2,?,77)",
            params![NS, transfer],
        )
        .unwrap();
        let mut signatures = Vec::new();
        let entity = "physical_events";
        for (line, kind, movement, picking, seq, from, to, qty) in [
            ("1", "return", "M2", "RET-1", 2, 5, 4, "1.2"),
            ("2", "shipment", "M1", "SHIP", 1, 4, 5, "2"),
            ("3", "return", "M2", "RET-1", 2, 5, 4, "0.8"),
        ] {
            let keys = json!([line]);
            let input = json!(["pilot", "1", entity, keys]);
            let xid = format!("__import__.mig_{:x}", Sha256::digest(input.to_string()));
            let payload = json!({
                "kind":kind,"line":line,"transfer":picking,"move":movement,
                "sequence":seq,"from":from,"to":to,"product":5,"operation":9,
                "unit":2,"date":"2024-01-01","lot":3,"quantity":qty,
                "return_move":if seq==2 {"M1"} else {""},
                "return_transfer":if seq==2 {"SHIP"} else {""}
            })
            .to_string();
            let sha = format!("{:x}", Sha256::digest(payload.as_bytes()));
            db.execute(
                "INSERT INTO archive VALUES (?,2,?,?,?,?,?)",
                params![NS, entity, xid, sha, keys.to_string(), payload],
            )
            .unwrap();
            signatures.push(json!([entity, xid, sha]).to_string());
        }
        signatures.sort();
        let digest = format!(
            "{:x}",
            Sha256::digest(format!("{}\n", signatures.join("\n")))
        );
        db.execute(
            "UPDATE run_evidence SET planned=3,scope=?",
            [json!(["snap", "gen", digest]).to_string()],
        )
        .unwrap();
        assert!(inspect(&binding.path).is_err());
        assert!(binding.verify(&endpoint, "1", "pilot", "new").is_err());
        binding.physical_returns.insert("RET-1".into(), 77);
        assert_eq!(
            binding
                .verify(&endpoint, "1", "pilot", "new")
                .unwrap()
                .physical_returns,
            1
        );
        let control = dir.path().join("control.json");
        let data = json!({
            "version":1,"ledger":"ledger","source_id":"pilot","target":{"database":endpoint.database,"url":endpoint.url},
            "checkpoint":{"source_snapshot":"snap","target_generation":"gen"},
            "companies":[{"source":1,"target":2,"mode":"native","cutoff":"2024-01-01","physical_returns":{"RET-1":77}}],
            "scale":2,"acceptance":{"2/physical_events":{"expected":3,"source":3,"destination":3,"groups":[]}}
        });
        std::fs::write(&control, data.to_string()).unwrap();
        assert_eq!(inspect(&control).unwrap().physical_returns, 1);
        for change in [
            "DELETE FROM physical_return",
            "UPDATE physical_return SET xid='other'",
            "UPDATE physical_return SET target=78",
            "UPDATE physical_return SET target='77'",
            "UPDATE physical_return SET company=3",
            "UPDATE physical_return SET namespace='other'",
            "INSERT INTO physical_return SELECT * FROM physical_return",
        ] {
            // Inspect opens a second read-only connection. Publish each
            // mutation before inspecting it, then restore the synthetic row.
            db.execute_batch(change).unwrap();
            assert!(inspect(&control).is_err(), "{change}");
            db.execute_batch("DELETE FROM physical_return").unwrap();
            db.execute(
                "INSERT INTO physical_return VALUES(?,2,?,77)",
                params![NS, transfer],
            )
            .unwrap();
        }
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
    fn stock_and_linked_variant_phases_require_archived_evidence() {
        let (_dir, b, _, db) = fixture();
        db.execute_batch("UPDATE records SET phase='variant_linked'")
            .unwrap();
        assert!(inspect(&b.path).unwrap().blocked());
        db.execute_batch("INSERT INTO archive SELECT namespace,company,entity,xid,checksum,source_key,snapshot FROM records").unwrap();
        assert_eq!(inspect(&b.path).unwrap().linked, 1);
        db.execute_batch("UPDATE records SET phase='counting',target_id=NULL")
            .unwrap();
        assert!(inspect(&b.path).unwrap().blocked());
        db.execute_batch("UPDATE records SET phase='counted'")
            .unwrap();
        let info = inspect(&b.path).unwrap();
        assert_eq!(info.counted, 1);
        assert!(!info.blocked());
    }

    #[test]
    fn matching_archive_and_verified_receipt_share_one_staged_identity() {
        let (_dir, b, e, db) = fixture();
        db.execute_batch("INSERT INTO archive SELECT namespace,company,entity,xid,checksum,source_key,snapshot FROM records").unwrap();
        let s = inspect(&b.path).unwrap();
        assert!(!s.blocked());
        assert_eq!((s.verified, s.archived), (1, 2));
        b.verify(&e, "1", "pilot", "new").unwrap();
        db.execute_batch("UPDATE archive SET source_key='[]' WHERE entity='contacts'")
            .unwrap();
        assert_eq!(inspect(&b.path).unwrap_err(), EVIDENCE);
    }

    #[test]
    fn bare_inspection_checks_complete_run_digests_and_archive_content() {
        for change in [
            "UPDATE archive SET payload='{}'",
            "UPDATE records SET snapshot='{}'",
            "UPDATE run_evidence SET scope='[]'",
            "INSERT INTO run_evidence SELECT * FROM run_evidence",
            "INSERT INTO bindings SELECT * FROM bindings",
            "UPDATE records SET target_id=0",
        ] {
            let (_dir, b, _, db) = fixture();
            db.execute_batch(change).unwrap();
            assert!(!inspect(&b.path).is_ok_and(|summary| !summary.blocked()));
        }
    }

    #[test]
    fn saved_population_and_group_checks_are_pinned_to_source_and_generation() {
        use serde_json::json;
        let (dir, b, e, db) = fixture();
        let profile = dir.path().join("controls.json");
        let data = r#"{"amount":"9007199254740993.01","name":"North"}"#;
        let sha = format!("{:x}", Sha256::digest(data.as_bytes()));
        db.execute(
            "UPDATE archive SET payload=?,checksum=?",
            params![data, sha],
        )
        .unwrap();
        let digest = format!(
            "{:x}",
            Sha256::digest(format!(
                "[\"contacts\",\"{CONTACT}\",\"{CONTACT_SHA}\"]\n[\"regions\",\"{REGION}\",\"{sha}\"]\n"
            ))
        );
        db.execute(
            "UPDATE run_evidence SET scope=?",
            [json!(["snap", "gen", digest]).to_string()],
        )
        .unwrap();
        let fresh = json!({
            "version":1,"ledger":"ledger","source_id":"pilot","target":{"database":e.database,"url":e.url},
            "checkpoint":{"source_snapshot":"snap","target_generation":"gen"},
            "companies":[{"source":1,"target":2,"mode":"native","cutoff":"2024-01-01"}],"scale":2,
            "acceptance":{
                "2/contacts":{"expected":1,"source":1,"destination":1,"groups":[]},
                "2/regions":{"expected":1,"source":1,"destination":1,"groups":[{
                    "by":["name"],"sum":["amount"],"totals":[{
                        "key":["North"],"count":1,
                        "source":{"amount":"9007199254740993.010"},"destination":{"amount":"900719925474099301e-2"}
                    }]
                }]}
            }
        });
        let check = |controls: &serde_json::Value| {
            std::fs::write(&profile, controls.to_string()).unwrap();
            inspect(&profile)
        };
        let verified = check(&fresh).unwrap();
        assert_eq!((verified.controls, verified.groups), (2, 1));
        assert!(!verified.blocked());
        for (pointer, value) in [
            ("/ledger", json!("../ledger")),
            ("/target/database", json!("other")),
            ("/companies/0/cutoff", json!("2024-01-02")),
            ("/companies/0/source", json!(2)),
            ("/checkpoint/target_generation", json!("other")),
            ("/acceptance/2~1contacts/expected", json!(0)),
            ("/acceptance/2~1regions/groups/0/totals/0/count", json!(2)),
            (
                "/acceptance/2~1regions/groups/0/totals/0/key/0",
                json!("South"),
            ),
            (
                "/acceptance/2~1regions/groups/0/totals/0/destination/amount",
                json!("9007199254740993.02"),
            ),
            ("/scale", json!(1)),
        ] {
            let mut bad = fresh.clone();
            *bad.pointer_mut(pointer).unwrap() = value;
            assert!(check(&bad).is_err());
        }
        db.execute_batch(r#"UPDATE archive SET source_key='["9"]'"#)
            .unwrap();
        // The ledger alone has no source ID to regenerate an external ID.
        assert!(!inspect(&b.path).unwrap().blocked());
        assert_eq!(check(&fresh).unwrap_err(), EVIDENCE);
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
        let policy = ["1".into(), "native".into(), "2024-01-01".into()];
        let returns = HashMap::new();
        assert_eq!(
            verify_rows(&db, NS, 2, Some("pilot"), &policy, &returns, &RUNNING).unwrap_err(),
            EVIDENCE
        );
        db.execute_batch(r#"UPDATE records SET target_id=11 WHERE source_key='["9"]'"#)
            .unwrap();
        verify_rows(&db, NS, 2, Some("pilot"), &policy, &returns, &RUNNING).unwrap();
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
        audit.check(&db,&serde_json::json!({"document":{"name":"external","sha256":"reference","size":1},"other":[{"sha256":"reference","size":1}]}),&RUNNING).unwrap();
        db.execute_batch("CREATE TABLE blobs(sha256 TEXT PRIMARY KEY,content BLOB NOT NULL)")
            .unwrap();
        let sha = format!("{:x}", Sha256::digest([0_u8]));
        db.execute("INSERT INTO blobs VALUES (?,x'00')", [&sha])
            .unwrap();
        let reference = |size: u64| serde_json::json!({"file":{"sha256":sha,"size":size}});
        assert_eq!(audit.check(&db, &reference(2), &RUNNING).unwrap_err(), BLOB);
        audit.check(&db, &reference(1), &RUNNING).unwrap();
        assert_eq!(audit.check(&db, &reference(2), &RUNNING).unwrap_err(), BLOB);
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
