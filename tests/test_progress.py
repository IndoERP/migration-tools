"""Live counts are local to one run and follow successful batch boundaries."""

import json
from contextlib import closing
from contextvars import Context

import pytest

from erp_migrate import business, engine, progress
from erp_migrate.mapping import MigrationError
from erp_migrate.state import State


def archive_project(tmp_path, rows, batch_size=300):
    (tmp_path / "source.csv").write_text("id,owner\n" + "".join(rows))
    path = tmp_path / "project.yaml"
    path.write_text(
        json.dumps(
            {
                "version": 1,
                "source_id": "sample",
                "source": {
                    "type": "file",
                    "entities": {"source": {"path": "source.csv"}},
                },
                "batch_size": batch_size,
                "companies": [
                    {
                        "source": name,
                        "target": n,
                        "mode": "native",
                        "cutoff": "2025-12-31",
                    }
                    for n, name in enumerate(("A", "B"), 1)
                ],
                "entities": {
                    "history": {
                        "source": "source",
                        "company_field": "owner",
                        "key": "id",
                        "disposition": "archive",
                    },
                },
            }
        )
    )
    return path


def test_stage_and_execution_counts_reset_for_each_company_and_pass(tmp_path):
    path = archive_project(tmp_path, (f"{n},{'AB'[n % 2]}\n" for n in range(1005)))
    events = []
    with progress.track(lambda *event: events.append(event)):
        engine.run("apply", path)
        engine.run("resume", path, company=1)
        engine.run("reconcile", path, company=2)
    expected = []
    for stages, totals in [
        (["stage", "dry-run", "apply"], [503, 502]),
        (["stage", "dry-run", "resume"], [503]),
        (["stage", "reconcile"], [502]),
    ]:
        for stage in stages:
            for total in totals:
                first = 500 if stage == "stage" else 300
                expected.extend((stage, "history", n) for n in [0, first, total, None])
    assert events == expected


def test_rolled_back_staging_block_has_no_count_or_completion(tmp_path):
    path = archive_project(tmp_path, (f"{n % 1001},A\n" for n in range(1002)))
    events = []
    with (
        progress.track(lambda *event: events.append(event)),
        pytest.raises(MigrationError, match="Duplicate source key"),
    ):
        engine.run("apply", path, company=1)
    assert events == [("stage", "history", 0), ("stage", "history", 1000)]


def test_failed_archive_batch_and_broken_display_preserve_engine_failure(
    tmp_path, monkeypatch
):
    path = archive_project(tmp_path, ["1,A\n", "2,A\n"], batch_size=1)
    save = State.save_archives
    events = []

    def display(stage, alias, n):
        if stage == "apply":
            events.append((alias, n))
        raise RuntimeError("display unavailable")

    def fail_second(state, batch, fields):
        if state.status(1):
            raise MigrationError("archive rejected")
        save(state, batch, fields)

    monkeypatch.setattr(State, "save_archives", fail_second)
    with (
        progress.track(display),
        pytest.raises(MigrationError, match="archive rejected"),
    ):
        engine.run("apply", path, company=1)
    assert events == [("history", 0), ("history", 1)]


@pytest.mark.parametrize("failure", ["batch", "workflow", None])
def test_load_counts_do_not_double_count_actions_or_complete_failed_workflows(
    tmp_path, monkeypatch, failure
):
    config = {
        "batch_size": 2,
        "entities": {"orders": {"native_action": {"method": "confirm"}}},
    }
    companies = [{"target": 1, "mode": "native"}]
    events = []

    def batch(target, state, company, entity, meta, rows, operation):
        if failure == "batch" and len(rows) == 1:
            raise MigrationError("batch failed")
        return {"loaded": len(rows)}, {}

    def action(*args):
        if failure == "workflow":
            raise MigrationError("workflow failed")

    monkeypatch.setattr(engine, "_batch", batch)
    monkeypatch.setattr(engine, "_action", action)
    with closing(State(tmp_path / "state.sqlite", "test")) as state:
        for n in range(3):
            state.stage(1, "orders", str(n), [n], {})
        with progress.track(lambda *event: events.append(event)):
            args = ("apply", config, companies, None, state, {(1, "orders"): {}})
            if failure:
                with pytest.raises(MigrationError, match=f"{failure} failed"):
                    engine._execute(*args)
            else:
                engine._execute(*args)
    counts = {"batch": [0, 2], "workflow": [0, 2, 3], None: [0, 2, 3, None]}
    assert events == [("apply", "orders", n) for n in counts[failure]]


def test_grouped_journal_counts_loaded_and_matched_once(monkeypatch):
    config = {
        "entities": {"entries": {}, "lines": {}},
        "cutover": {"roles": {"entries": "native-ledger", "lines": "native-ledger"}},
    }
    grouped = {
        "entries": {"loaded": 1, "matched": 0},
        "lines": {"loaded": 2, "matched": 1},
    }
    monkeypatch.setattr(business, "accounting", lambda *args: grouped)
    events = []
    with progress.track(lambda *event: events.append(event)):
        engine._execute(
            "resume", config, [{"target": 1, "mode": "native"}], None, None, {}
        )
    assert events == [
        ("resume", alias, n)
        for alias, total in [("entries", 1), ("lines", 3)]
        for n in [0, total, None]
    ]


def test_nested_and_independent_contexts_do_not_leak_observers():
    outer, inner = [], []
    with progress.track(lambda *event: outer.append(event)):
        with (
            pytest.raises(RuntimeError),
            progress.track(lambda *event: inner.append(event)),
        ):
            progress.report("stage", "orders", 1)
            raise RuntimeError("run failed")
        Context().run(progress.report, "stage", "orders", 2)
        progress.report("stage", "orders", 3)
    progress.report("stage", "orders", 4)
    assert outer == [("stage", "orders", 3)]
    assert inner == [("stage", "orders", 1)]
