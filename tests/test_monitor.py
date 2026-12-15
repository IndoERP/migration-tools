"""The local dashboard exposes aggregates from receipts, not source records."""

import json
from contextlib import closing
from datetime import UTC, datetime

import pytest

from erp_migrate import engine, mapping, original_files
from erp_migrate.monitor import snapshot
from erp_migrate.state import State


@pytest.fixture
def project(tmp_path, monkeypatch):
    def offline(*args, **kwargs):
        pytest.fail("Status must never contact a source or target")

    monkeypatch.setattr(engine, "open_source", offline)
    monkeypatch.setattr(engine, "Target", offline)
    monkeypatch.setattr(original_files, "browser", offline)
    config = {
        "version": 1,
        "source_id": "private_source",
        "source": {"type": "odoo-postgres", "dsn_env": "PRIVATE_DSN"},
        "target": {"url": "https://private.invalid", "database": "private_db"},
        "companies": [
            {
                "source": "private_a",
                "target": 92,
                "mode": "native",
                "cutoff": "2025-12-31",
            },
            {
                "source": "private_b",
                "target": 74,
                "mode": "opening",
                "cutoff": "2025-12-31",
            },
        ],
        "checkpoint": {
            "source_snapshot": "private_cut",
            "target_generation": "private_gen",
        },
        "entities": {
            "partner": {
                "source": "res.partner",
                "key": "id",
                "company_field": "company_id",
                "disposition": "archive",
            }
        },
        "state_path": "private/state.sqlite3",
    }
    project = tmp_path / "project.yaml"
    project.write_text(json.dumps(config))
    return project, config


def record(project, target, receipts, *, originals=False, planned=None):
    path, config = project
    if originals:
        namespace, _, _ = original_files.receipt_scope(config, target)
    else:
        endpoint = {k: config["target"].get(k) for k in ("url", "database", "id")}
        namespace = mapping.digest([config["source_id"], endpoint])
    with closing(State(path.parent / config["state_path"], namespace)) as state:
        if planned is not None:
            state.begin_run(target, mapping.checkpoint_binding(config), planned)
        for n, (entity, phase) in enumerate(receipts):
            row = {
                "company": target,
                "xid": f"private_record_{n}",
                "entity": entity,
                "source_key": "private_key",
                "payload": '{"name":"private_name"}',
                "checksum": "private_checksum",
            }
            if phase == "archived":
                state.save_archive(row, [])
            else:
                state.note(row, phase, 98765)


@pytest.mark.parametrize(
    ("kind", "label"),
    [
        ("odoo-postgres", "Odoo"),
        ("odoo-mcp", "Odoo"),
        ("file", "File"),
        ("sap", "SAP"),
        ("oracle", "Oracle"),
        ("dynamics", "Dynamics"),
        ("private_adapter", "ERP"),
    ],
)
def test_empty_offline_status_does_not_create_state(project, kind, label):
    path, config = project
    config["source"]["type"] = kind
    path.write_text(json.dumps(config))
    result = snapshot(path)
    assert datetime.fromisoformat(result.pop("generated_at")).tzinfo == UTC
    assert result == {
        "version": 1,
        "source": label,
        "scope": "unknown",
        "planned": None,
        "rows": [],
    }
    assert list(path.parent.iterdir()) == [path]


def test_ordinal_company_and_closed_vocabulary(project):
    path, config = project
    record(project, 92, [("partner", "archived")], planned=1)
    record(
        project,
        74,
        [
            ("partner", "loaded"),
            ("<script>private</script>", "pending"),
            ("private_alias", "pending"),
            ("partner", "private_phase"),
        ],
        planned=7,
    )
    ledger = path.parent / config["state_path"]
    before = ledger.read_bytes()
    result = snapshot(path)
    assert result["planned"] == 8 and result["scope"] == "verified"
    assert "private" not in json.dumps(result)
    assert result["rows"] == [
        {"company": "Company 1", "entity": "partner", "phase": "archived", "count": 1},
        {"company": "Company 2", "entity": "other", "phase": "pending", "count": 2},
        {"company": "Company 2", "entity": "partner", "phase": "loaded", "count": 1},
        {"company": "Company 2", "entity": "partner", "phase": "unknown", "count": 1},
    ]
    filtered = snapshot(path, company=74)
    assert filtered["rows"] == result["rows"][1:] and filtered["planned"] == 7
    assert ledger.read_bytes() == before
    with pytest.raises(mapping.MigrationError):
        snapshot(path, company=111)


def test_scope_skew_and_missing_run_evidence_do_not_publish_a_denominator(project):
    path, config = project
    record(project, 92, [("partner", "verified")], planned=1)
    record(project, 74, [("partner", "loaded")])
    mixed = snapshot(path)
    assert mixed["planned"] is None and mixed["scope"] == "unverified"
    config["checkpoint"]["target_generation"] = "private_replacement"
    path.write_text(json.dumps(config))
    stale = snapshot(path, company=92)
    assert stale["planned"] is None and stale["scope"] == "unverified"
    assert stale["rows"][0]["count"] == 1


def test_zero_plan_is_distinct_from_missing_evidence(project):
    path, _ = project
    record(project, 74, [], planned=0)
    assert snapshot(path, company=74)["planned"] == 0
    assert snapshot(path, company=92)["planned"] is None


@pytest.mark.parametrize("mixed", [False, True])
def test_original_files_brief_is_scoped_and_counted_once(project, mixed):
    path, config = project
    config["original_files"] = {"manifest": "private_missing_file"}
    if mixed:
        record(project, 92, [("partner", "loaded")], planned=2)
        record(project, 74, [], planned=0)
    else:
        del config["entities"], config["source"]
    path.write_text(json.dumps(config))
    record(project, 92, [], originals=True, planned=0)
    record(project, 74, [("private_owner", "verified")], originals=True, planned=1)
    result = snapshot(path)
    assert result["source"] == ("Odoo" if mixed else "ERP")
    assert result["planned"] == (3 if mixed else 1)
    assert result["scope"] == "verified" and "private" not in json.dumps(result)
    assert result["rows"][-1] == {
        "company": "Company 2",
        "entity": "original_files",
        "phase": "verified",
        "count": 1,
    }
    assert snapshot(path, company=92)["rows"] == result["rows"][:-1]


def test_bad_project_text_never_appears_in_public_diagnostics(project):
    path, _ = project
    path.write_text("invalid: [private_project_name")
    with pytest.raises(mapping.MigrationError) as exc:
        snapshot(path)
    assert "private" not in str(exc.value)
    assert str(path) not in str(exc.value)


def test_unbound_receipts_do_not_imply_verified_scope(project):
    path, config = project
    del config["checkpoint"]
    path.write_text(json.dumps(config))
    record(project, 92, [("contacts", "loaded")], planned=1)
    result = snapshot(path, company=92)
    assert result["scope"] == "unverified"
    assert result["planned"] is None
    assert result["rows"][0]["phase"] == "loaded"
