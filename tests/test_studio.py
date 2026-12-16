"""Synthetic CSV handoffs into the shared migration engine."""

import json
import os
import shutil
import subprocess
from pathlib import Path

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
    job = _job(model, key, company)
    job["nodes"][2]["mapping"]["fields"][-1]["source"] = company
    (tmp_path / "input.csv").write_text(
        f"source_{key},source_name,{company}\nA,First,NORTH\nB,Second,SOUTH\nC,Third,\n"
    )
    (tmp_path / "ready.csv").write_text(
        f"{key},name,{company}\nA,First,NORTH\nB,Second,SOUTH\nC,Third,\n"
    )
    monkeypatch.setenv("ERP_TOKEN", "test-only-value")
    project = _export(tmp_path, job, "--scope", scope)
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
    (tmp_path / "input.csv").write_text("source_external_id,source_name\n101,First\n")
    (tmp_path / "ready.csv").write_text("external_id\tname\n101\tFirst\n")
    path = _export(tmp_path, job, "--alias", "partner")
    cfg = mapping.load_project(path)
    assert cfg["source"]["entities"]["res.partner"]["delimiter"] == "\t"
    assert "company_field" not in cfg["entities"]["partner"]
    raw = path.read_bytes()
    with pytest.raises(SystemExit):
        _export(tmp_path, job)
    assert path.read_bytes() == raw


def _before_mapping(job, kind, key, value=""):
    node_id = len(job["nodes"]) + 1
    job["nodes"].append(
        {"id": node_id, "kind": kind, "key": key, "value": value, "x": 100, "y": 0}
    )
    previous = next(link for link in job["links"] if link["to"] == 2)
    previous["to"] = node_id
    job["links"].append({"from": node_id, "to": 2})


@pytest.mark.parametrize("column", ["company", "company_id"])
@pytest.mark.parametrize(
    "case", ["omit", "rename", "select", "replace", "filter", "transform"]
)
def test_company_column_cannot_be_lost_or_substituted(tmp_path, column, case):
    job = _job(company=None)
    fields = job["nodes"][2]["mapping"]["fields"]
    (tmp_path / "input.csv").write_text(
        f"source_external_id,source_name,{column},other\nA,First,NORTH,SOUTH\nB,Second,SOUTH,NORTH\n"
    )
    if case == "rename":
        _before_mapping(job, "rename", column, "origin")
        fields.append({"target": "other", "source": "origin"})
    elif case == "select":
        _before_mapping(job, "select", "source_external_id,source_name,other")
        _before_mapping(job, "rename", "other", column)
        fields.append({"target": "company", "source": column})
    elif case == "replace":
        fields.append({"target": "company_id", "source": "other"})
    elif case == "filter":
        _before_mapping(job, "filter", column, "NORTH")
    elif case == "transform":
        fields.append({"target": "company", "source": column, "transform": "lower"})
    (tmp_path / "ready.csv").write_text(",".join(f["target"] for f in fields) + "\n")
    with pytest.raises(SystemExit) as error:
        _export(tmp_path, job)
    assert error.value.code == 2
    assert not (tmp_path / "migration.yaml").exists()


def test_company_scope_survives_renames_selection_and_filter(tmp_path):
    job = _job(company="company")
    job["nodes"][1]["value"] = r"\t"
    (tmp_path / "input.csv").write_text(
        "source_external_id\tsource_name\tcompany_id\tcompany\n"
        "A\tFirst\tNORTH\tFirst division\nB\tSecond\tSOUTH\tSecond division\n"
    )
    _before_mapping(job, "rename", "company_id", "source_company")
    _before_mapping(job, "select", "source_name, source_company, source_external_id")
    _before_mapping(job, "filter", "source_company", "NORTH")
    (tmp_path / "ready.csv").write_text("external_id,name,company\nA,First,NORTH\n")
    cfg = mapping.load_project(_export(tmp_path, job))
    entity = cfg["entities"]["res.partner"]
    assert entity["company_field"] == "company"
    assert entity["fields"] == {"name": "name"}


@pytest.mark.parametrize(
    "invalid",
    [
        "missing_input",
        "symlink_input",
        "wrong_input_delimiter",
        "ambiguous_company",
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
    if invalid != "missing_input":
        (tmp_path / "input.csv").write_text(
            "source_external_id,source_name,source_company_id\nA,First,NORTH\n"
        )
    if invalid == "symlink_input":
        source["key"] = "alias.csv"
        (tmp_path / "alias.csv").symlink_to(tmp_path / "input.csv")
    elif invalid == "wrong_input_delimiter":
        source["value"] = ";"
    elif invalid == "ambiguous_company":
        (tmp_path / "input.csv").write_text(
            "source_external_id,source_name,source_company_id,company_id,Company_ID\n"
        )
    elif invalid == "absolute":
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


def _lookup_job(folder):
    demo = Path(__file__).resolve().parents[1] / "examples" / "studio"
    for file in ("assets.csv", "sites.csv"):
        shutil.copyfile(demo / file, folder / file)
    return json.loads((demo / "lookup.json").read_bytes())


def test_company_lookup_handoff_keeps_company_scope(tmp_path):
    job = _lookup_job(tmp_path)
    expected = (
        "external_id,site_ref,company_id\n"
        "UNIT-01,x_example.north_site,NORTH\n"
        "UNIT-02,x_example.south_site,SOUTH\n"
    )
    prepared = tmp_path / "assets-ready.csv"
    runner = shutil.which("erp-migration-run")
    if runner:
        job_path = tmp_path / "lookup.json"
        job_path.write_text(json.dumps(job))
        subprocess.run(
            [runner, str(job_path), "--write"], capture_output=True, timeout=10, check=True
        )
        assert prepared.read_text() == expected
    else:
        prepared.write_text(expected)
    config = mapping.load_project(_export(tmp_path, job))
    asset = config["entities"]["x_example.asset"]
    assert asset["fields"] == {"site_ref": "site_ref"}
    assert asset["company_field"] == "company_id"
    assert asset["key"] == "external_id"


@pytest.mark.parametrize(
    "case",
    [
        "rewrite_company",
        "substitute",
        "unknown",
        "traversal",
        "symlink",
        "missing",
        "output",
        "too_many",
    ],
)
def test_invalid_company_lookup_is_not_handed_off(tmp_path, case):
    job = _lookup_job(tmp_path)
    lookup = job["nodes"][1]
    (tmp_path / "assets-ready.csv").write_text("external_id,site_ref,company_id\n")
    if case == "rewrite_company":
        lookup["key"] = "company_id"
    elif case == "substitute":
        (tmp_path / "assets.csv").write_text("other_code,asset_code,site_key\n")
        job["nodes"].append(
            {"id": 5, "kind": "rename", "key": "other_code", "value": "company_id"}
        )
        job["links"][0]["to"] = 5
        job["links"].append({"from": 5, "to": 2})
    elif case == "unknown":
        lookup["key"] = "other_field"
    elif case == "traversal":
        lookup["value"] = f"../{tmp_path.name}/sites.csv"
    elif case == "symlink":
        lookup["value"] = "alias.csv"
        (tmp_path / "alias.csv").symlink_to(tmp_path / "sites.csv")
    elif case == "missing":
        lookup["value"] = "missing.csv"
    elif case == "output":
        lookup["value"] = "assets-ready.csv"
    elif case == "too_many":
        for index in range(5, 13):
            job["nodes"].append(dict(lookup, id=index))
            job["links"][0]["to"] = index
            job["links"].append({"from": index, "to": index - 1 if index > 5 else 2})
    with pytest.raises(SystemExit) as exc:
        _export(tmp_path, job)
    assert exc.value.code == 2
    assert not (tmp_path / "migration.yaml").exists()
