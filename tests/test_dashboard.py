"""Exercise the offline report from the public CLI through the embedded data."""

import json
import os
import re
import stat
from contextlib import closing
from datetime import UTC, datetime

import pytest

from erp_migrate import dashboard, engine, original_files
from erp_migrate.state import State


def embedded(html):
    (payload,) = re.findall(
        r'<script\b[^>]*\bid="data"[^>]*>(.*?)</script>', html, re.DOTALL
    )
    assert "__CHECKPOINT__" not in html
    assert "private_marker" not in html
    return json.loads(payload)


@pytest.fixture
def project(tmp_path, monkeypatch):
    def offline(*args, **kwargs):
        pytest.fail("The dashboard must only read a local checkpoint")

    monkeypatch.setattr(engine, "open_source", offline)
    monkeypatch.setattr(engine, "Target", offline)
    monkeypatch.setattr(original_files, "browser", offline)
    path = tmp_path / "private_marker.yaml"
    config = {
        "source_id": "private_marker",
        "target": {
            "url": "https://private-marker.invalid",
            "database": "private_marker",
        },
        "companies": [{"target": 103}, {"target": 371}],
        "original_files": {"manifest": "no-live-manifest"},
        "state_path": "ledger.sqlite3",
    }
    path.write_text(json.dumps(config))
    namespace, _, _ = original_files.receipt_scope(config, None)
    with closing(State(tmp_path / config["state_path"], namespace)) as ledger:
        for company, phase in [(103, "pending"), (371, "verified")]:
            ledger.note(
                {
                    "company": company,
                    "xid": "private_marker",
                    "entity": "private_marker",
                    "source_key": "private_marker",
                    "payload": "private_marker",
                    "checksum": "private_marker",
                },
                phase,
            )
    return path


def test_cli_filters_companies_and_never_overwrites(project, tmp_path, capsys):
    output = tmp_path / "summary.html"
    args = ["-p", str(project), "--company", "371", "-o", str(output)]
    dashboard.main(args)
    html = output.read_text()
    view = embedded(html)
    assert view["rows"] == [["Company 2", "original_files", {"verified": 1}]]
    assert view["planned"] is None and view["scope"] == "unverified"
    assert datetime.fromisoformat(view["at"]).tzinfo == UTC
    assert "private-marker.invalid" not in html
    if os.name == "posix":
        assert stat.S_IMODE(output.stat().st_mode) == 0o600
    with pytest.raises(SystemExit) as exc:
        dashboard.main(args)
    assert exc.value.code == 2 and output.read_text() == html
    out, err = capsys.readouterr()
    assert "exists" in err.lower()
    assert "private_marker" not in out + err


@pytest.mark.parametrize(
    "error", ["unknown_company", "bad_yaml", "bad_extension", "bad_ledger"]
)
def test_cli_failure_leaves_no_report_or_private_diagnostics(
    project, tmp_path, capsys, error
):
    output = tmp_path / ("summary.txt" if error == "bad_extension" else "summary.html")
    args = ["-p", str(project), "-o", str(output)]
    if error == "unknown_company":
        args.extend(["--company", "98765"])
    elif error == "bad_yaml":
        project.write_text("invalid: [private_marker")
    elif error == "bad_ledger":
        (tmp_path / "ledger.sqlite3").write_bytes(b"private_marker")
    with pytest.raises(SystemExit) as exc:
        dashboard.main(args)
    assert exc.value.code == 2 and not output.exists()
    out, err = capsys.readouterr()
    assert not out and err
    assert all(
        s not in err for s in ("private_marker", "98765", str(tmp_path), "Traceback")
    )


def report(*rows, **header):
    return {
        "version": 1,
        "generated_at": "2026-01-15T10:00:00+00:00",
        "source": "ERP",
        "scope": "unknown",
        "planned": None,
        "rows": rows,
        **header,
    }


def row(company="Company 1", entity="partner", phase="loaded", count=1, **extra):
    return dict(company=company, entity=entity, phase=phase, count=count, **extra)


def test_render_groups_only_matching_dimensions_and_projects_safe_fields():
    data = report(
        row(payload="</script>private_marker", target_id=98765),
        row(count=2),
        row(phase="unknown"),
        row(entity="documents", phase="archived"),
        row(company="Company 2"),
        database="private_marker",
        warnings=["private_marker"],
    )
    assert embedded(dashboard.render(data)) == {
        "at": data["generated_at"],
        "source": "ERP",
        "scope": "unknown",
        "planned": None,
        "rows": [
            ["Company 1", "partner", {"loaded": 3, "unknown": 1}],
            ["Company 1", "documents", {"archived": 1}],
            ["Company 2", "partner", {"loaded": 1}],
        ],
    }


@pytest.mark.parametrize(
    "data",
    [
        report(version=2),
        report(version=True),
        report(version=1.0),
        report(source="private_marker"),
        report(scope="complete"),
        report(generated_at="private_marker"),
        report(planned=True),
        report(planned=2**53),
        report(row(company="Company 0")),
        report(row(company="private_marker")),
        report(row(entity="</script>")),
        report(row(phase="private_marker")),
        report(row(count=-1)),
        report(row(count=1.5)),
        report(row(count=False)),
        report(row(count=2**53)),
        report(row(count=2**53 - 1), row(entity="documents")),
    ],
)
def test_render_rejects_invalid_or_imprecise_values(data):
    with pytest.raises(ValueError):
        dashboard.render(data)


def test_render_preserves_largest_safe_integer():
    limit = 2**53 - 1
    view = embedded(dashboard.render(report(row(count=limit), planned=limit)))
    assert view["rows"][0][2]["loaded"] == view["planned"] == limit
