"""Streaming, consistency and failure boundaries for the local migration ledger."""

import hashlib
import json
from contextlib import closing

import pytest

from erp_migrate import engine, mapping
from erp_migrate.mapping import MigrationError
from erp_migrate.state import State


@pytest.fixture
def ledger(tmp_path):
    with closing(State(tmp_path / "test.sqlite3", "test")) as state:
        yield state


COMPANY = {"target": 1, "source": "A", "mode": "native"}
CONFIG = {
    "source_id": "synthetic",
    "batch_size": 2,
    "entities": {
        "history": {
            "source": "notes",
            "key": "id",
            "company_field": "owner",
            "disposition": "archive",
            "blobs": ["file"],
        }
    },
}


def execute(state, operation):
    return engine._execute(operation, CONFIG, [COMPANY], None, state, {})["1/history"]


def stage(state, count, *, broken=False):
    class Source:
        def rows(self, entity, fields):
            for i in range(count):
                yield {"owner": "A", "id": i + 1, "file": bytes([i % 3]), "label": "é"}
            if broken:
                raise MigrationError("Interrupted source")

    schemas = {(1, "notes"): ["id", "owner", "file", "label"]}
    return engine._stage(CONFIG, [COMPANY], {1: Source()}, schemas, {}, state)


def test_staging_is_bounded_and_preserves_existing_fingerprints(ledger):
    with pytest.raises(MigrationError, match="Interrupted source"):
        stage(ledger, 1002, broken=True)
    assert not ledger.conn.in_transaction
    rows = [r for batch in ledger.batches(1, "history", 29) for r in batch]
    assert len(rows) == 1000
    assert [r["xid"] for r in rows] == sorted(r["xid"] for r in rows)
    for row in rows:
        assert row["checksum"] == mapping.digest(json.loads(row["payload"]))
    fingerprint = hashlib.sha256()
    for row in rows:
        identity = [row["entity"], row["xid"], row["checksum"]]
        fingerprint.update((mapping.canonical(identity) + "\n").encode())
    ledger.begin_run(1, ("cut", "generation"), 1000)
    assert json.loads(ledger.run_evidence(1)["scope"])[2] == fingerprint.hexdigest()


def test_archive_conflict_rolls_back_all_new_rows_and_blobs_in_batch(ledger):
    stage(ledger, 3)
    first, second, third = next(ledger.batches(1, "history", 3))
    ledger.save_archive(first, ["file"])
    conflict = {**first, "checksum": "changed"}
    with pytest.raises(MigrationError, match="differs"):
        ledger.save_archives([second, third, conflict], ["file"])
    assert not ledger.conn.in_transaction
    with closing(State(ledger.path, ledger.namespace, read_only=True)) as observer:
        assert observer.archive_read(1, first["xid"])["checksum"] == first["checksum"]
        assert observer.conn.execute("SELECT count(*) FROM blobs").fetchone()[0] == 1
        assert observer.status(1)[0]["count"] == 1
    assert execute(ledger, "resume")["archived"] == 3
    assert execute(ledger, "resume")["archived"] == 3
    assert ledger.status(1)[0]["count"] == 3


def test_missing_staged_content_never_publishes_partial_archive(ledger):
    stage(ledger, 2)
    batch = next(ledger.batches(1, "history", 2))
    sha = json.loads(batch[1]["payload"])["file"]["sha256"]
    ledger.conn.execute("DELETE FROM blob_stage WHERE sha256=?", (sha,))
    with pytest.raises(MigrationError, match="missing from staging"):
        execute(ledger, "apply")
    assert not ledger.status(1)
    assert ledger.conn.execute("SELECT count(*) FROM blobs").fetchone()[0] == 0


def test_reconciliation_checks_blob_bytes_without_exporting_them(ledger, monkeypatch):
    stage(ledger, 5)
    assert execute(ledger, "apply")["archived"] == 5
    assert ledger.conn.execute("SELECT count(*) FROM blobs").fetchone()[0] == 3
    monkeypatch.setattr(ledger, "blob", lambda *args: pytest.fail("Unexpected export"))
    assert execute(ledger, "reconcile")["archived"] == 5
    ledger.conn.execute("UPDATE blobs SET content=x'ff'")
    with pytest.raises(MigrationError, match="blob checksum mismatch"):
        execute(ledger, "reconcile")


def test_missing_keys_count_once_across_receipts_and_archive(ledger):
    stage(ledger, 2)
    row = next(ledger.batches(1, "history", 1))[0]
    ledger.note(row, "verified", 45)
    ledger.save_archive(row, ["file"])
    ledger.conn.execute("UPDATE stage SET entity='other' WHERE xid=?", (row["xid"],))
    with pytest.raises(MigrationError, match="1 previously migrated"):
        execute(ledger, "dry-run")


def test_failed_bind_does_not_leave_partial_or_duplicate_ids(ledger):
    stage(ledger, 2)
    batch = next(ledger.batches(1, "history", 2))
    a, b = (r["xid"] for r in batch)
    with pytest.raises(MigrationError, match="multiple source"):
        ledger.check_target_ids(1, batch, {a: 1, b: 1})
    assert [r["bound_id"] for r in next(ledger.batches(1, "history", 2))] == [
        None,
        None,
    ]
    ledger.check_target_ids(1, batch, {a: 2, b: 1})
    with pytest.raises(MigrationError, match="changed"):
        ledger.check_target_ids(1, batch, {a: 2, b: 3})


def test_optional_receipts_share_the_summary_scan(ledger, monkeypatch):
    stage(ledger, 2)
    execute(ledger, "apply")
    normal = ledger.brief([1], None, None)
    assert "receipts" not in normal
    rows = ledger.status(1)
    once = iter([rows])
    monkeypatch.setattr(ledger, "status", lambda company: next(once))
    assert ledger.brief([1], None, None, status_rows=True) == {
        **normal,
        "receipts": {"1": rows},
    }


def test_stage_lookup_and_traversal_do_not_require_extra_sorts(ledger):
    stage(ledger, 12)
    ledger.index_stage()
    query = "SELECT * FROM stage WHERE company=? AND entity=? ORDER BY xid"
    plan = ledger.conn.execute("EXPLAIN QUERY PLAN " + query, (1, "history"))
    assert not any("TEMP B-TREE" in row[3] for row in plan)
    shared = ledger.conn.execute(
        "EXPLAIN QUERY PLAN SELECT 1 FROM stage WHERE xid=? AND checksum<>? LIMIT 1",
        ("example", "value"),
    )
    assert all("SCAN stage" not in row[3] for row in shared)
    assert ledger.conn.execute("PRAGMA temp_store").fetchone()[0] == 1
