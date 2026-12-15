"""Synthetic CSV handoffs into the shared migration engine."""

import json
import os
import shutil
import subprocess

import pytest

from erp_migrate import engine, mapping, studio
from erp_migrate.sources import open_source


def _job(model="res.partner", key="external_id", company="company_id"):
    targets = [key, "name"] + ([company] if company else [])
    fields = [
        {"target": name, "source": f"source_{name}", "required": True}
        for name in targets
    ]
    return {
        "version": 1,
        "name": "Synthetic directory",
        "nodes": [
            {
                "id": 3,
                "kind": "output",
                "key": "ready.csv",
                "value": "",
                "x": 400,
                "y": 0,
            },
            {"id": 1, "kind": "csv", "key": "input.csv", "value": "", "x": 0, "y": 0},
            {
                "id": 2,
                "kind": "module",
                "key": model,
                "value": "",
                "x": 200,
                "y": 0,
                "mapping": {
                    "module": "base" if model == "res.partner" else "x_example",
                    "fields": fields,
                },
            },
        ],
        "links": [{"from": 2, "to": 3}, {"from": 1, "to": 2}],
    }


def _export(folder, job, *options):
    file = folder / "job.json"
    file.write_text(json.dumps(job))
    studio.main(
        [
            str(file),
            "--project",
            "migration.yaml",
            "--source-id",
            "synthetic",
            "--company",
            "NORTH",
            "--target-company",
            "7",
            "--cutoff",
            "2026-06-30",
            *options,
        ]
    )
    return folder / "migration.yaml"


@pytest.mark.parametrize(
    ("model", "key", "company", "scope", "selected"),
    [
        ("res.partner", "external_id", "company_id", "company", 1),
        ("x_example.site", "id", "company", "mixed", 2),
        ("x_example.tag", "id", "company", "shared", 1),
    ],
)
def test_export_and_dry_run(
    tmp_path, monkeypatch, model, key, company, scope, selected
):
    """The driver performs stage, ID checks and company filtering without a real ERP."""
    (tmp_path / "ready.csv").write_text(
        f"{key},name,{company}\nA,First,NORTH\nB,Second,SOUTH\nC,Third,\n"
    )
    monkeypatch.setenv("ERP_TOKEN", "test-only-value")
    project = _export(tmp_path, _job(model, key, company), "--scope", scope)
    config = mapping.load_project(project)
    mapping.validate(config)
    assert "test-only-value" not in project.read_text()
    if os.name != "nt":
        assert project.stat().st_mode & 0o077 == 0
    assert config["entities"][model] == {
        "key": key,
        "source": model,
        "model": model,
        "scope": scope,
        "company_field": company,
        "fields": {"name": "name"},
        "conflict": "error",
    }
    seen = set()

    class Target:
        def fields(self, target, name):
            assert (target, name) == (7, model)
            return {
                "name": {"type": "char"},
                "company_id": {"type": "many2one", "relation": "res.company"},
            }

        def rights(self, target, name):
            assert (target, name) == (7, model)

        def ids(self, target, name, xids):
            seen.update(xids)
            return {}

        def records(self, target, name, ids, fields):
            if name == "res.company":
                assert list(ids) == [7]
            return {}

    monkeypatch.setattr(engine, "Target", lambda _: Target())
    result = engine.run("dry-run", project)
    assert result["counts"][f"7/{model}"] == {
        "selected": selected,
        "filtered": 3 - selected,
    }
    assert (mapping.external_id("synthetic", "NORTH", model, ["A"]) in seen) == (
        scope != "shared"
    )
    assert (mapping.external_id("synthetic", "shared", model, ["C"]) in seen) == (
        scope != "company"
    )


def test_project_respects_delimiter_and_alias_without_company_column(tmp_path):
    job = _job(company=None)
    job["nodes"][0]["value"] = r"\t"
    (tmp_path / "ready.csv").write_text("external_id\tname\n101\tFirst\n")
    path = _export(tmp_path, job, "--alias", "partner")
    cfg = mapping.load_project(path)
    assert cfg["source"]["entities"]["res.partner"]["delimiter"] == "\t"
    assert "company_field" not in cfg["entities"]["partner"]
    raw = path.read_bytes()
    with pytest.raises(SystemExit):
        _export(tmp_path, job)
    assert path.read_bytes() == raw


@pytest.mark.parametrize(
    "invalid",
    [
        "absolute",
        "parent",
        "symlink",
        "missing",
        "headers",
        "branch",
        "duplicate_id",
        "unknown_model",
        "two_keys",
        "two_companies",
        "constant",
        "optional_key",
        "duplicate_target",
        "unknown_transform",
        "ignored",
        "missing_key",
    ],
)
def test_invalid_export_never_publishes(tmp_path, invalid):
    job = _job()
    output, source, module = job["nodes"]
    fields = module["mapping"]["fields"]
    csv = tmp_path / "ready.csv"
    if invalid == "absolute":
        output["key"] = str(csv)
    elif invalid == "parent":
        output["key"] = f"../{tmp_path.name}/ready.csv"
    elif invalid == "symlink":
        output["key"] = "link.csv"
        (tmp_path / output["key"]).symlink_to(csv)
    elif invalid == "branch":
        job["links"].append({"from": 1, "to": 3})
    elif invalid == "duplicate_id":
        source["id"] = 3
    elif invalid == "unknown_model":
        module["key"] = "model/path"
    elif invalid == "two_keys":
        fields.append({"target": "id", "source": "id", "required": True})
    elif invalid == "two_companies":
        fields.append({"target": "company", "source": "code"})
    elif invalid == "constant":
        fields[0]["fallback"] = "unstable"
    elif invalid == "optional_key":
        fields[0]["required"] = False
    elif invalid == "duplicate_target":
        fields[1]["target"] = fields[0]["target"]
    elif invalid == "unknown_transform":
        fields[1]["transform"] = "invalid"
    elif invalid == "ignored":
        job["secret"] = "do-not-print"
    elif invalid == "missing_key":
        fields[0]["target"] = "unrecognized"
    if invalid != "missing":
        csv.write_text(
            "name,external_id\n"
            if invalid == "headers"
            else ",".join(f["target"] for f in fields) + "\n"
        )
    with pytest.raises(SystemExit) as exc:
        _export(tmp_path, job)
    assert exc.value.code == 2
    assert not (tmp_path / "migration.yaml").exists()


def test_rust_export_to_python_project(tmp_path):
    executable = shutil.which("erp-migration-run")
    if not executable:
        pytest.skip("erp-migration-run is not installed")
    job = _job("x_example.site", company=None)
    job["nodes"][0]["value"] = ";"
    fields = job["nodes"][2]["mapping"]["fields"]
    fields[1]["transform"] = "trim"
    fields.append({"target": "archived", "transform": "boolean", "fallback": "false"})
    (tmp_path / "input.csv").write_text(
        'source_external_id,source_name\n001," First; Office "\n'
    )
    filename = tmp_path / "job.json"
    filename.write_text(json.dumps(job))
    subprocess.run(
        [executable, str(filename), "--write"],
        capture_output=True,
        timeout=10,
        check=True,
    )
    cfg = mapping.load_project(_export(tmp_path, job))
    source = open_source(cfg["source"], tmp_path)
    assert list(
        source.rows(
            "x_example.site", mapping.source_fields(cfg["entities"]["x_example.site"])
        )
    ) == [{"external_id": "001", "name": "First; Office", "archived": "false"}]
