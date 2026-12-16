use super::{Mode, Schema};
use csv::{Reader, ReaderBuilder, StringRecord};
use erp_flow_core::strict_csv::Checked;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{Read, Seek, Write};
use std::path::Path;
use tempfile::{NamedTempFile, tempfile_in};

pub(super) const CSV: &str = "Invalid packet. Check UTF-8, quoting, header, width and row size";
const IO: &str = "Cannot persist a private delivery checkpoint. Check permissions and disk space";
const BAD: &str = "Invalid delivery checkpoint. Stop and inspect the receipt";
const CHANGED: &str = "Packet, plan or target schema differs from the checkpoint. Review the change and repeat QA on a new packet";
const BATCH_LIMIT: usize = 16 * 1024 * 1024;

// Hot packets use a fixed-width in-memory set. Large packets spill to a
// disposable local index. Its transaction never commits and contains no
// mapped values. Checkpoint durability is independent of this scratch file.
pub(super) struct Distinct<'a, const N: usize> {
    dir: &'a Path,
    memory: HashSet<[u8; N]>,
    scratch: Option<(Connection, NamedTempFile)>,
}

impl<'a, const N: usize> Distinct<'a, N> {
    pub fn new(dir: &'a Path) -> Self {
        Self {
            dir,
            memory: HashSet::new(),
            scratch: None,
        }
    }
    pub fn insert(&mut self, key: [u8; N]) -> Result<bool, String> {
        if self.scratch.is_none() {
            if self.memory.len() < 524_288 {
                return Ok(self.memory.insert(key));
            }
            self.spill()?;
        }
        let (db, _) = self.scratch.as_ref().ok_or(IO)?;
        let mut statement = db
            .prepare_cached("INSERT OR IGNORE INTO seen VALUES (?)")
            .map_err(|_| IO)?;
        Ok(statement.execute([key.as_slice()]).map_err(|_| IO)? == 1)
    }
    fn spill(&mut self) -> Result<(), String> {
        let file = NamedTempFile::new_in(self.dir).map_err(|_| IO)?;
        let db = Connection::open(file.path()).map_err(|_| IO)?;
        db.execute_batch(
            "PRAGMA cache_size=-16384; BEGIN; CREATE TABLE seen(k BLOB PRIMARY KEY) WITHOUT ROWID;",
        )
        .map_err(|_| IO)?;
        {
            let mut statement = db.prepare("INSERT INTO seen VALUES (?)").map_err(|_| IO)?;
            for key in std::mem::take(&mut self.memory) {
                statement.execute([key.as_slice()]).map_err(|_| IO)?;
            }
        }
        self.scratch = Some((db, file));
        Ok(())
    }
}

pub(super) fn digest<T: Serialize>(value: &T) -> Result<String, String> {
    let mut hash = Sha256::new();
    serde_json::to_writer(&mut hash, value).map_err(|_| IO)?;
    Ok(format!("{:x}", hash.finalize()))
}

// Hold an anonymous snapshot so a file edit between hashing, validation and
// delivery cannot change what is sent. No packet contents enter the journal.
pub(super) struct Snapshot {
    file: File,
    pub sha: String,
}

impl Snapshot {
    pub fn copy(
        path: &Path,
        dir: &Path,
        progress: &mut impl FnMut(u64, u64) -> Result<(), String>,
    ) -> Result<Self, String> {
        let err = "Choose a regular mapped CSV file";
        if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
            return Err(err.into());
        }
        let mut input = File::open(path).map_err(|_| err)?;
        let mut file = tempfile_in(dir).map_err(|_| IO)?;
        let mut hash = Sha256::new();
        let mut buffer = vec![0u8; 128 * 1024];
        let mut bytes = 0;
        loop {
            let n = input.read(&mut buffer).map_err(|_| err)?;
            if n == 0 {
                break;
            }
            file.write_all(&buffer[..n]).map_err(|_| IO)?;
            hash.update(&buffer[..n]);
            bytes += n;
            if bytes >= BATCH_LIMIT {
                progress(0, 0)?;
                bytes = 0;
            }
        }
        Ok(Self {
            file,
            sha: format!("{:x}", hash.finalize()),
        })
    }
    pub fn reader(&mut self) -> Result<Reader<Checked<&mut File>>, String> {
        self.file.rewind().map_err(|_| IO)?;
        Ok(ReaderBuilder::new()
            .buffer_capacity(128 * 1024)
            .from_reader(Checked::new(&mut self.file, b',')))
    }
    pub fn header(&mut self) -> Result<StringRecord, String> {
        self.reader()?.headers().cloned().map_err(|_| CSV.into())
    }
    pub fn validate(
        &mut self,
        schema: &Schema,
        dir: &Path,
        batch_size: usize,
        progress: &mut impl FnMut(u64, u64) -> Result<(), String>,
    ) -> Result<u64, String> {
        let mut reader = self.reader()?;
        let mut row = StringRecord::new();
        // Compact fixed-width keys instead of retaining every variable-length
        // source ID. Even a hash collision fails closed before the first load.
        let mut keys = Distinct::<16>::new(dir);
        let mut count = 0usize;
        let mut bytes = 0;
        while reader.read_record(&mut row).map_err(|_| CSV)? {
            schema.validate(&row)?;
            bytes += row.as_slice().len() + row.len() * 3;
            if bytes > BATCH_LIMIT {
                return Err("Batch exceeds 16 MiB. Lower batch_size and repeat QA".into());
            }
            let hash = Sha256::digest(row[schema.id].as_bytes());
            if !keys.insert(hash[..16].try_into().expect("fixed digest length"))? {
                return Err("Duplicate external ID in the delivery packet".into());
            }
            count += 1;
            if count.is_multiple_of(batch_size) {
                bytes = 0;
            }
            if count.is_multiple_of(16_384) {
                progress(0, 0)?;
            }
        }
        if count == 0 {
            return Err("Refusing an empty delivery packet".into());
        }
        Ok(count as u64)
    }
}

#[test]
fn spills_retain_duplicates_and_leave_no_index() {
    let dir = tempfile::tempdir().unwrap();
    let mut keys = Distinct::new(dir.path());
    assert!(keys.insert([1; 16]).unwrap());
    keys.spill().unwrap();
    assert!(!keys.insert([1; 16]).unwrap());
    assert!(keys.insert([2; 16]).unwrap());
    assert!(!keys.insert([2; 16]).unwrap());
    drop(keys);
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
}

#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(deny_unknown_fields)]
pub(super) struct Entry {
    pub verified: u64,
    pub identities: String,
    pub pending: bool,
    #[serde(default)]
    pending_identity: Option<String>,
    // Before a response exists we can only pin the IDs that were already
    // present. One bit per position, never a target ID in the receipt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_prior: Option<(String, String)>,
    complete: bool,
}

impl Entry {
    pub fn check_pending(&self, ids: &[Option<u64>]) -> Result<(), String> {
        if let Some(received) = &self.pending_identity {
            if *received != digest(&ids)? {
                return Err("Pending target identity differs from the load response. Stop and inspect the destination".into());
            }
        } else if let Some((mask, known)) = &self.pending_prior {
            if mask.len() != ids.len() || !mask.bytes().all(|c| matches!(c, b'0' | b'1')) {
                return Err(BAD.into());
            }
            let before: Vec<_> = mask
                .bytes()
                .zip(ids)
                .map(|(flag, id)| if flag == b'1' { *id } else { None })
                .collect();
            if *known != digest(&before)? {
                return Err("Previously resolved identity changed in a pending batch. Stop and inspect the destination".into());
            }
        } else {
            // Old unconfirmed receipts did not record pre-existing identities.
            return Err(
                "Pending receipt lacks identity evidence. Stop and inspect the destination".into(),
            );
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct State {
    pub signature: String,
    schema: String,
    total: u64,
    qa: Entry,
    target: Entry,
}

pub(super) struct Journal<'a> {
    _lock: File,
    dir: &'a Path,
    pub state: State,
}

impl<'a> Journal<'a> {
    pub fn open(dir: &'a Path) -> Result<Self, String> {
        let mut builder = DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.recursive(true).create(dir).map_err(|_| IO)?;
        Self::acquire(dir, true)
    }
    pub fn acquire(dir: &'a Path, create: bool) -> Result<Self, String> {
        if !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            return Err(IO.into());
        }
        let lock = dir.join("delivery.lock");
        let file = dir.join("delivery-v1.json");
        for path in [&lock, &file] {
            match path.symlink_metadata() {
                Ok(md) if md.is_file() => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                _ => return Err(BAD.into()),
            }
        }
        let lock = OpenOptions::new()
            .create(create)
            .truncate(false)
            .read(true)
            .write(true)
            .open(lock)
            .map_err(|_| IO)?;
        lock.try_lock()
            .map_err(|_| "Delivery is already running or exclusive locking is unavailable")?;
        let state: State = match File::open(file) {
            Ok(file) => {
                if file.metadata().map_err(|_| BAD)?.len() > 16_384 {
                    return Err(BAD.into());
                }
                let state: State = serde_json::from_reader(file).map_err(|_| BAD)?;
                if state.total == 0
                    || state.signature.len() != 64
                    || state.schema.len() != 64
                    || [&state.qa, &state.target].iter().any(|e| {
                        e.verified > state.total
                            || (e.pending && e.verified == state.total)
                            || e.pending_identity
                                .as_ref()
                                .is_some_and(|hash| !e.pending || hash.len() != 64)
                            || e.pending_prior.as_ref().is_some_and(|(mask, hash)| {
                                !e.pending
                                    || hash.len() != 64
                                    || mask.is_empty()
                                    || mask.len() > 1000
                            })
                            || (e.complete && e.verified != state.total)
                            || (e.verified > 0 && e.identities.len() != 64)
                    })
                {
                    return Err(BAD.into());
                }
                state
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => State::default(),
            Err(_) => return Err(IO.into()),
        };
        Ok(Self {
            _lock: lock,
            dir,
            state,
        })
    }
    pub fn check(&self, signature: &str, mode: Mode, batch_size: usize) -> Result<(), String> {
        if self.state.total != 0 && self.state.signature != signature {
            return Err(CHANGED.into());
        }
        if [&self.state.qa, &self.state.target].iter().any(|e| {
            e.verified != self.state.total && !e.verified.is_multiple_of(batch_size as u64)
        }) {
            return Err(BAD.into());
        }
        if mode == Mode::Apply && !self.state.qa.complete {
            return Err(
                "Apply requires a completed QA receipt for this exact plan and packet".into(),
            );
        }
        Ok(())
    }
    pub fn restarting(&mut self, qa: bool) -> Result<(), String> {
        // A failed recheck must never leave a stale success available to Apply.
        let entry = self.entry(qa);
        if entry.complete {
            entry.complete = false;
            self.save()?;
        }
        Ok(())
    }
    pub fn check_schema(&self, hash: &str) -> Result<(), String> {
        if self.state.total != 0 && self.state.schema != hash {
            return Err(CHANGED.into());
        }
        Ok(())
    }
    pub fn entry(&mut self, qa: bool) -> &mut Entry {
        if qa {
            &mut self.state.qa
        } else {
            &mut self.state.target
        }
    }
    pub fn start(
        &mut self,
        signature: String,
        schema: String,
        qa: bool,
        total: u64,
    ) -> Result<(), String> {
        if self.state.total != 0 && self.state.total != total {
            return Err(CHANGED.into());
        }
        self.state.signature = signature;
        self.state.schema = schema;
        self.state.total = total;
        self.entry(qa).complete = false;
        self.save()
    }
    pub fn mark_pending(&mut self, qa: bool, ids: &[Option<u64>]) -> Result<(), String> {
        let mask = ids
            .iter()
            .map(|id| if id.is_some() { '1' } else { '0' })
            .collect();
        let entry = self.entry(qa);
        entry.pending_prior = Some((mask, digest(&ids)?));
        entry.pending = true;
        self.save()
    }
    pub fn expect_ids(&mut self, qa: bool, hash: String) -> Result<(), String> {
        let entry = self.entry(qa);
        entry.pending_identity = Some(hash);
        entry.pending_prior = None;
        self.save()
    }
    pub fn verified(&mut self, qa: bool, count: u64, identities: String) -> Result<(), String> {
        *self.entry(qa) = Entry {
            verified: count,
            identities,
            ..Entry::default()
        };
        self.save()
    }
    pub fn finish(&mut self, qa: bool) -> Result<(), String> {
        if self.entry(qa).verified != self.state.total || self.entry(qa).pending {
            return Err(BAD.into());
        }
        self.entry(qa).complete = true;
        self.save()
    }
    fn save(&self) -> Result<(), String> {
        let mut file = NamedTempFile::new_in(self.dir).map_err(|_| IO)?;
        serde_json::to_writer(file.as_file_mut(), &self.state).map_err(|_| IO)?;
        file.as_file().sync_all().map_err(|_| IO)?;
        file.persist(self.dir.join("delivery-v1.json"))
            .map_err(|_| IO)?;
        #[cfg(unix)]
        File::open(self.dir)
            .and_then(|f| f.sync_all())
            .map_err(|_| IO)?;
        Ok(())
    }
}
