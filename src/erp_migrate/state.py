"""Local ledger and portable content-addressed archive."""

import base64
import hashlib
import json
import os
import re
import sqlite3
from contextlib import contextmanager
from pathlib import Path

from .mapping import MigrationError, canonical

DDL = """
CREATE TABLE IF NOT EXISTS bindings (
    namespace TEXT, company INTEGER, policy TEXT NOT NULL, PRIMARY KEY(namespace,company)
);
CREATE TABLE IF NOT EXISTS records (
    namespace TEXT, company INTEGER, xid TEXT, entity TEXT NOT NULL, source_key TEXT NOT NULL,
    checksum TEXT NOT NULL, target_id INTEGER, phase TEXT NOT NULL, snapshot TEXT,
    PRIMARY KEY(namespace,company,xid)
);
CREATE TABLE IF NOT EXISTS archive (
    namespace TEXT, company INTEGER, xid TEXT, entity TEXT NOT NULL, source_key TEXT NOT NULL,
    payload TEXT NOT NULL, checksum TEXT NOT NULL, PRIMARY KEY(namespace,company,xid)
);
CREATE TABLE IF NOT EXISTS blobs (sha256 TEXT PRIMARY KEY, content BLOB NOT NULL);
CREATE TABLE IF NOT EXISTS deliveries (
    namespace TEXT, company INTEGER, signature TEXT, token TEXT NOT NULL,
    PRIMARY KEY(namespace, company, signature)
);
"""


class State:
    def __init__(self, path, namespace):
        self.namespace = namespace
        self.path = path
        path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
        self.conn = self._connect(path)
        self.conn.row_factory = sqlite3.Row
        self.conn.executescript(DDL)
        # The staging table lives only for this invocation. Raw rows are never logged.
        self.conn.execute("""CREATE TEMP TABLE stage (
            company INTEGER, entity TEXT, xid TEXT, source_key TEXT, payload TEXT, checksum TEXT,
            PRIMARY KEY(company, xid))""")
        self.conn.execute("CREATE INDEX temp.stage_xid ON stage(xid)")
        self.conn.execute(
            "CREATE INDEX temp.stage_entity ON stage(company,entity,source_key)"
        )
        self.conn.execute(
            """CREATE TEMP TABLE blob_stage (sha256 TEXT PRIMARY KEY,content BLOB NOT NULL)"""
        )

    def _connect(self, path):
        fd = os.open(path, os.O_CREAT | os.O_RDWR, 0o600)
        os.close(fd)
        return sqlite3.connect(path, isolation_level=None, timeout=5)

    def close(self):
        self.conn.close()

    @contextmanager
    def exclusive(self):
        lock = self._connect(self.path.with_name(self.path.name + ".lock"))
        try:
            lock.execute("PRAGMA busy_timeout=0")
            try:
                lock.execute("BEGIN EXCLUSIVE")
            except sqlite3.OperationalError:
                raise MigrationError(
                    "Another migration writer holds the local state lock"
                ) from None
            yield
        finally:
            lock.close()

    def check_binding(self, company, *, establish=False):
        policy = canonical(
            [str(company["source"]), company["mode"], str(company["cutoff"])]
        )
        args = (self.namespace, company["target"])
        found = self.conn.execute(
            "SELECT policy FROM bindings WHERE namespace=? AND company=?", args
        ).fetchone()
        if found and found["policy"] != policy:
            raise MigrationError(
                "Company source, cutover mode or cutoff changed after apply"
            )
        if establish and not found:
            self.conn.execute("INSERT INTO bindings VALUES(?,?,?)", (*args, policy))

    def stage(self, company, alias, xid, source_key, values, checksum):
        try:
            self.conn.execute(
                "INSERT INTO stage VALUES(?,?,?,?,?,?)",
                (
                    company,
                    alias,
                    xid,
                    canonical(source_key),
                    canonical(values),
                    checksum,
                ),
            )
        except sqlite3.IntegrityError:
            raise MigrationError(
                f"Duplicate source key in {alias} for company {company}"
            ) from None

    def batches(self, company, alias, size):
        cursor = self.conn.execute(
            "SELECT * FROM stage WHERE company=? AND entity=? ORDER BY xid",
            (company, alias),
        )
        while batch := cursor.fetchmany(size):
            yield batch

    def contains(self, company, xid):
        return bool(
            self.conn.execute(
                "SELECT 1 FROM stage WHERE company=? AND xid=?", (company, xid)
            ).fetchone()
        )

    def status(self, company):
        args = (self.namespace, company)
        counts = list(
            self.conn.execute(
                "SELECT entity,phase,count(*) count FROM records WHERE namespace=? AND company=? GROUP BY entity,phase ORDER BY entity,phase",
                args,
            )
        )
        counts += list(
            self.conn.execute(
                "SELECT entity,'archived' phase,count(*) count FROM archive WHERE namespace=? AND company=? GROUP BY entity ORDER BY entity",
                args,
            )
        )
        return [dict(c) for c in counts]

    def previous(self, company, xid):
        return self.conn.execute(
            "SELECT * FROM records WHERE namespace=? AND company=? AND xid=?",
            (self.namespace, company, xid),
        ).fetchone()

    def note(self, row, phase, target_id=None):
        self.conn.execute(
            """INSERT INTO records VALUES(?,?,?,?,?,?,?,?,?)
            ON CONFLICT(namespace,company,xid) DO UPDATE SET checksum=excluded.checksum,
            target_id=coalesce(excluded.target_id,records.target_id),phase=excluded.phase,
            snapshot=coalesce(excluded.snapshot,records.snapshot)""",
            (
                self.namespace,
                row["company"],
                row["xid"],
                row["entity"],
                row["source_key"],
                row["checksum"],
                target_id,
                phase,
                None if phase == "pending" else row["payload"],
            ),
        )

    def note_many(self, records, phase):
        """Commit one complete checkpoint phase before the next network operation."""
        if not records:
            return
        self.conn.execute("SAVEPOINT receipt_batch")
        try:
            for row, target_id in records:
                self.note(row, phase, target_id)
        except BaseException:
            self.conn.execute("ROLLBACK TO receipt_batch")
            raise
        finally:
            self.conn.execute("RELEASE receipt_batch")

    def delivery(self, company, signature):
        import uuid

        args = (self.namespace, company, signature)
        self.conn.execute(
            "INSERT OR IGNORE INTO deliveries VALUES(?,?,?,?)",
            (*args, str(uuid.uuid4())),
        )
        return self.conn.execute(
            "SELECT token FROM deliveries WHERE namespace=? AND company=? AND signature=?",
            args,
        ).fetchone()[0]

    def finish_delivery(self, company, signature):
        self.conn.execute(
            "DELETE FROM deliveries WHERE namespace=? AND company=? AND signature=?",
            (self.namespace, company, signature),
        )

    def reject_delivery_rows(self, company, xids):
        """An explicit rejection leaves the prior verified snapshot and target ID intact."""
        self.conn.execute(
            """UPDATE records SET phase='rejected'
               WHERE namespace=? AND company=? AND phase='pending'
                 AND xid IN (SELECT value FROM json_each(?))""",
            (self.namespace, company, json.dumps(xids)),
        )

    def prepare_blob(self, value):
        if value in (None, False, ""):
            data = b""
        elif isinstance(value, bytes):
            data = value
        else:
            try:
                data = base64.b64decode(value, validate=True)
            except (TypeError, ValueError):
                raise MigrationError("Attachment field is not valid base64") from None
        sha = hashlib.sha256(data).hexdigest()
        self.conn.execute("INSERT OR IGNORE INTO blob_stage VALUES(?,?)", (sha, data))
        return {"sha256": sha, "size": len(data)}

    def save_archive(self, row, blob_fields):
        args = (self.namespace, row["company"], row["xid"])
        prev = self.conn.execute(
            "SELECT checksum FROM archive WHERE namespace=? AND company=? AND xid=?",
            args,
        ).fetchone()
        if prev and prev[0] != row["checksum"]:
            raise MigrationError("Archived evidence differs from the existing snapshot")
        for field in blob_fields:
            sha = json.loads(row["payload"])[field]["sha256"]
            self.conn.execute(
                "INSERT OR IGNORE INTO blobs SELECT * FROM blob_stage WHERE sha256=?",
                (sha,),
            )
        self.conn.execute(
            "INSERT OR IGNORE INTO archive VALUES(?,?,?,?,?,?,?)",
            (*args, row["entity"], row["source_key"], row["payload"], row["checksum"]),
        )

    def archive_for_target(self, company, query, limit, entities):
        if not 1 <= limit <= 500:
            raise MigrationError("Archive limit must be between 1 and 500")
        match = re.fullmatch(
            r"target:([a-zA-Z_][a-zA-Z0-9_.]*)/([1-9][0-9]{0,17})", query
        )
        if not match:
            raise MigrationError(
                "Use target:<model>/<positive record ID> for a target lookup"
            )
        model, rid = match.group(1), int(match.group(2))
        self.conn.execute(
            "CREATE TEMP TABLE trace_refs(xid TEXT,source TEXT,source_key TEXT,single_key TEXT)"
        )
        self.conn.execute(
            "CREATE TEMP TABLE trace_archives(entity TEXT PRIMARY KEY, source TEXT)"
        )
        self.conn.executemany(
            "INSERT INTO trace_archives VALUES(?,?)",
            (
                (alias, spec["source"])
                for alias, spec in entities.items()
                if spec.get("disposition") == "archive"
            ),
        )
        for row in self.conn.execute(
            "SELECT entity,xid,source_key FROM records WHERE namespace=? AND company=? AND target_id=?",
            (self.namespace, company, rid),
        ):
            spec = entities.get(row["entity"], {})
            if spec.get("model") == model:
                values = json.loads(row["source_key"])
                self.conn.execute(
                    "INSERT INTO trace_refs VALUES(?,?,?,?)",
                    (
                        row["xid"],
                        spec["source"],
                        row["source_key"],
                        values[0] if len(values) == 1 else None,
                    ),
                )
        rows = self.conn.execute(
            """SELECT a.xid,a.entity,a.source_key,a.checksum FROM archive a
            JOIN trace_archives ac ON ac.entity=a.entity
            WHERE a.namespace=? AND a.company=? AND EXISTS (
              SELECT 1 FROM trace_refs r WHERE (ac.source=r.source AND a.source_key=r.source_key)
                OR (json_extract(a.payload,'$.document_model')=r.source
                    AND CAST(json_extract(a.payload,'$.document_id') AS TEXT)=r.single_key)
                OR EXISTS (SELECT 1 FROM json_each(a.payload) v WHERE v.type='text' AND v.value=r.xid)
            ) ORDER BY a.entity,a.xid LIMIT ?""",
            (self.namespace, company, limit),
        )
        return [
            dict(
                r,
                source_key=json.loads(r["source_key"]),
                target={"model": model, "id": rid},
            )
            for r in rows
        ]

    def archive_search(self, company, query, limit):
        if not 1 <= limit <= 500:
            raise MigrationError("Archive limit must be between 1 and 500")
        rows = self.conn.execute(
            """SELECT xid,entity,source_key,checksum FROM archive WHERE namespace=? AND company=?
            AND (instr(lower(payload),lower(?)) OR instr(lower(entity),lower(?)) OR instr(lower(source_key),lower(?))
            OR xid=?) ORDER BY entity,xid LIMIT ?""",
            (self.namespace, company, query, query, query, query, limit),
        )
        return [dict(r, source_key=json.loads(r["source_key"])) for r in rows]

    def archive_read(self, company, xid):
        row = self.conn.execute(
            "SELECT payload,checksum,entity,source_key FROM archive WHERE namespace=? AND company=? AND xid=?",
            (self.namespace, company, xid),
        ).fetchone()
        if not row:
            raise MigrationError("Archive record not found in this company")
        payload = json.loads(row["payload"])
        if hashlib.sha256(canonical(payload).encode()).hexdigest() != row["checksum"]:
            raise MigrationError("Archive payload checksum mismatch")
        return {
            "xid": xid,
            "entity": row["entity"],
            "source_key": json.loads(row["source_key"]),
            "data": payload,
            "checksum": row["checksum"],
        }

    def blob(self, company, xid, field, output):
        data = self.archive_read(company, xid)["data"].get(field)
        if not isinstance(data, dict) or not {"sha256", "size"} <= data.keys():
            raise MigrationError("Archive field has no blob")
        row = self.conn.execute(
            "SELECT content FROM blobs WHERE sha256=?", (data["sha256"],)
        ).fetchone()
        if (
            not row
            or hashlib.sha256(row[0]).hexdigest() != data["sha256"]
            or len(row[0]) != data["size"]
        ):
            raise MigrationError("Archive blob checksum mismatch")
        if output:
            destination = Path(output)
            fd = os.open(destination, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
            try:
                with os.fdopen(fd, "wb") as file:
                    file.write(row[0])
            except OSError:
                destination.unlink(missing_ok=True)
                raise
            return {**data, "output": str(output)}
        return {**data, "base64": base64.b64encode(row[0]).decode("ascii")}
