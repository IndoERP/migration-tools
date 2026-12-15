"""Native archive audit contract. Put the built binary on PATH for integration cases."""

import io
import shutil
from contextlib import closing
from types import SimpleNamespace

import pytest

from erp_migrate.mapping import MigrationError
from erp_migrate.native import _read_result, audit_archive
from erp_migrate.state import State


def test_binary_is_explicitly_required(monkeypatch, tmp_path):
    monkeypatch.setenv("PATH", "")
    with pytest.raises(MigrationError, match="Install erp-migration-audit"):
        audit_archive(tmp_path / "none", "test", 1, "docs")
    with pytest.raises(MigrationError, match="Could not start"):
        audit_archive(tmp_path / "none", "test", 1, "docs", binary=tmp_path / "absent")
    assert not list(tmp_path.iterdir())


@pytest.mark.parametrize(
    ("output", "status"),
    [
        (b"untrusted-text\n", 0),
        (b'{"progress":1}\n', 0),
        (b'{"progress":1}\n{"progress":1}\n', 0),
        (b'{"rows":1,"bytes":1,"blobs":1}\n', 0),
        (b'{"rows":0,"bytes":0,"blobs":0}\n', 1),
        (b'{"rows":0,"bytes":0,"blobs":0}\nuntrusted-text\n', 0),
        (b'{"error":"untrusted-text"}\n', 1),
        (b'{"progress":true}\n', 0),
    ],
)
def test_never_trust_partial_or_malformed_reports(output, status):
    process = SimpleNamespace(stdout=io.BytesIO(output), wait=lambda: status)
    with pytest.raises(MigrationError) as exc:
        _read_result(process, 1, 2, None)
    assert "untrusted-text" not in str(exc.value)


@pytest.fixture
def binary():
    path = shutil.which("erp-migration-audit")
    if not path:
        pytest.skip("Optional native audit executable is not installed")
    return path


@pytest.fixture
def ledger(tmp_path):
    with closing(State(tmp_path / "local ledger.db", "demo")) as state:
        for n in range(5):
            values = {
                "title": "Résumé",
                "ratio": 1e-7,
                "file": state.prepare_blob(bytes([n % 2]) * 3),
            }
            state.stage(1, "docs", str(n), [n], values)
        state.save_archives(next(state.batches(1, "docs", 5)), ["file"])
        yield state


def test_read_only_audit_checks_python_payloads_and_progress(binary, ledger):
    before = ledger.path.read_bytes()
    progress = []
    counts = audit_archive(
        ledger.path,
        ledger.namespace,
        1,
        "docs",
        ["file"],
        batch_size=2,
        progress=progress.append,
    )
    assert progress == [2, 4, 5]
    assert counts == {"rows": 5, "blobs": 5, "bytes": 15}
    assert audit_archive(ledger.path, "demo", 2, "docs", binary=binary)["rows"] == 0
    assert ledger.path.read_bytes() == before


@pytest.mark.parametrize(
    ("sql", "reason"),
    [
        ("UPDATE archive SET payload='{}'", "payload"),
        ("DELETE FROM blobs", "blob"),
        ("UPDATE blobs SET content=x'c0ffee'", "blob"),
    ],
)
def test_damaged_evidence_is_rejected_without_disclosure(binary, ledger, sql, reason):
    ledger.conn.execute(sql)
    with pytest.raises(MigrationError, match=reason) as exc:
        audit_archive(ledger.path, "demo", 1, "docs", ["file"], binary=binary)
    assert "Résumé" not in str(exc.value)
    assert str(ledger.path) not in str(exc.value)


def test_missing_database_is_never_created(binary, tmp_path):
    file = tmp_path / "missing.db"
    with pytest.raises(MigrationError, match="ledger"):
        audit_archive(file, "demo", 1, "docs", binary=binary)
    assert not file.exists()


def test_caller_can_cancel_and_retry(binary, ledger):
    def cancel(count):
        raise InterruptedError

    with pytest.raises(InterruptedError):
        audit_archive(
            ledger.path, "demo", 1, "docs", ["file"], batch_size=1, progress=cancel
        )
    assert audit_archive(ledger.path, "demo", 1, "docs", ["file"])["rows"] == 5
