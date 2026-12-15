import io
import json
import shutil
from types import SimpleNamespace

import pytest

from erp_migrate import live


def test_delayed_completions_never_share_counts_or_raw_aliases(monkeypatch):
    sink = io.StringIO()
    feed = live.Feed(sink)
    monkeypatch.setattr(live.time, "monotonic", lambda: 1.0)
    feed("start", "other", 0)
    for alias, count in [("private_a", 10), ("private_b", 4)]:
        feed("apply", alias, 0)
        feed("apply", alias, count)
    feed("apply", "private_a", None)
    feed("apply", "private_b", None)
    feed.finish("complete")
    events = [json.loads(line) for line in sink.getvalue().splitlines()]
    assert "private_" not in sink.getvalue()
    assert [e["count"] for e in events] == [0, 0, 0, 10, 4, 0]
    assert events[1]["entity"] != events[2]["entity"]
    assert events[-1]["entity"] == "other" and events[-1]["done"]


def test_demo_writes_only_disposable_archive(monkeypatch):
    def audit(project, company, feed):
        assert company == 1
        status = live.engine.run("status", project, brief=True)
        return status["phases"]["archived"]

    monkeypatch.setattr(live, "audit", audit)
    live.execute(SimpleNamespace(demo=True, rows=1501), live.Feed(io.StringIO()))


def test_live_defaults_to_validation(monkeypatch, tmp_path):
    called = []
    monkeypatch.setattr(live.engine, "run", lambda *a, **kw: called.append((a, kw)))
    path = tmp_path / "project.yaml"
    args = SimpleNamespace(demo=False, operation="dry-run", project=path, company=5)
    live.execute(args, live.Feed(io.StringIO()))
    assert called == [(("dry-run", path), {"company": 5})]


@pytest.mark.parametrize(
    "args",
    [
        ["--demo", "--company", "1"],
        ["--demo", "--operation", "apply"],
        ["--demo", "--rows", "0"],
        ["--demo", "--linger", "-1"],
    ],
)
def test_no_writers_in_demo_options(args):
    with pytest.raises(SystemExit) as exc:
        live.main(args)
    assert exc.value.code == 2


@pytest.mark.skipif(
    not all(shutil.which(t) for t in ("erp-migration-live", "erp-migration-audit")),
    reason="requires native workers",
)
def test_native_demo_and_shutdown():
    assert live.main(["--demo", "--rows", "2001", "--linger", "0"]) == 0
