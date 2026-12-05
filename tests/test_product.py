import csv
from pathlib import Path

import pytest
import yaml

from erp_migrate import business, cli, mapping
from erp_migrate.mcp_server import make_server

ROOT = Path(__file__).resolve().parents[1]
EXAMPLE = ROOT / "examples/cutover"


def prepare(tmp_path):
    config = yaml.safe_load((EXAMPLE / "prepare.yaml").read_text())
    config["opening_inputs"]["output"] = str(tmp_path)
    return business.prepare_opening(config, EXAMPLE)


def csv_rows(directory, name):
    with (Path(directory) / (name + ".csv")).open() as stream:
        return list(csv.DictReader(stream))


def test_cutover_balances_and_partial_trade(tmp_path):
    result = prepare(tmp_path)
    assert prepare(tmp_path) == result
    directory = result["directory"]
    assert [
        (v["open_item"], v["debit"])
        for v in csv_rows(directory, "opening_lines")
        if v["open_item"]
    ] == [("INV-A", "60")]
    assert sorted(
        (v["tracking"], v["quantity"]) for v in csv_rows(directory, "opening_stock")
    ) == [("lot", "3"), ("serial", "1")]
    assert sorted(
        (v["kind"], v["to_fulfil"], v["to_invoice"])
        for v in csv_rows(directory, "open_orders")
    ) == [("purchase", "3", "3"), ("sale", "6", "6")]
    assert [v["company"] for v in csv_rows(directory, "open_sale_headers")] == ["NORTH"]


def test_unbalanced_source_leaves_no_bundle(tmp_path):
    config = yaml.safe_load((EXAMPLE / "prepare.yaml").read_text())
    ledger = tmp_path / "bad.csv"
    lines = (EXAMPLE / "ledger.csv").read_text().splitlines()
    ledger.write_text("\n".join(lines[:2] + lines[3:]) + "\n")
    config["opening_inputs"].update(ledger=str(ledger), output=str(tmp_path / "output"))
    with pytest.raises(ValueError, match="unbalanced"):
        business.prepare_opening(config, EXAMPLE)
    assert not (tmp_path / "output").exists()


@pytest.mark.parametrize(
    "project",
    [
        "examples/cutover/contacts.yaml",
        "examples/sap/file.yaml",
        "examples/sap/api.yaml",
        "examples/oracle/file.yaml",
        "examples/oracle/api.yaml",
        "examples/dynamics/file.yaml",
        "examples/dynamics/api.yaml",
    ],
)
def test_project_contract(project):
    config = mapping.load_project(ROOT / project)
    mapping.validate(config)
    business.validate(config)


def test_all_profiles_and_action_allowlist():
    for profile in (ROOT / "src/erp_migrate/profiles").glob("*.yaml"):
        config = mapping.load_project(profile)
        if "enterprise_exports" in config:
            from erp_migrate.exports import validate_layout

            validate_layout(config["enterprise_exports"])
            continue
        config.update(
            source={"type": "file"},
            source_id="test",
            companies=[
                {"target": 1, "source": "a", "cutoff": "2026-01-01", "mode": "opening"}
            ],
        )
        config["snapshot_dates"] = {"a": "2026-01-01"}
        mapping.validate(config)
        business.validate(config)
    config = mapping.load_project(
        ROOT / "src/erp_migrate/profiles/odoo-plain-journal.yaml"
    )
    config["entities"]["entries"]["native_action"]["method"] = "unlink"
    with pytest.raises(ValueError, match="unsupported workflow"):
        business.validate(config)


@pytest.mark.anyio
async def test_mcp_exposes_cli_commands(tmp_path):
    server = make_server(tmp_path / "project.yaml", 1)
    tools = {t.name: t for t in await server.list_tools()}
    assert {name.replace("-", "_") for name in cli.OPERATIONS} <= tools.keys()
    assert {"archive_read", "archive_search", "archive_blob"} <= tools.keys()
    assert tools["apply"].annotations.destructiveHint
    assert tools["reconcile"].annotations.readOnlyHint
    assert tools["status_brief"].annotations.readOnlyHint
    assert tools["verify_originals"].annotations.readOnlyHint


def test_cli_public_error(tmp_path, capsys):
    assert cli.main(["-p", str(tmp_path / "missing.yaml"), "plan"]) == 1
    assert '"ok": false' in capsys.readouterr().out
