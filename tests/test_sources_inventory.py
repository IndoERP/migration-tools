import json

import pytest

from erp_migrate.cli import main
from erp_migrate.sources import SourceError, open_source


def test_source_only_cli(tmp_path, capsys):
    project = tmp_path / "source.yaml"
    project.write_text(
        "source: {type: file, entities: {contact: {path: people.csv}}}\n"
    )
    (tmp_path / "people.csv").write_text("id,name\n1,Synthetic Person\n")
    assert main(["-p", str(project), "inventory"]) == 0
    assert json.loads(capsys.readouterr().out)["entities"] == ["contact"]
    assert main(["-p", str(project), "inspect-source", "contact"]) == 0
    assert set(json.loads(capsys.readouterr().out)["fields"]) == {"id", "name"}
    assert not (tmp_path / ".migration-tools").exists()
    assert main(["-p", str(project), "inspect-source", "unknown"]) == 1
    assert (
        json.loads(capsys.readouterr().out)["diagnostics"][0]["capability"]
        == "inspect-source"
    )


def test_scoped_odoo_context_independent_and_restricted(tmp_path):
    mcp = open_source(
        {
            "type": "odoo-mcp",
            "url": "http://localhost:8787/mcp",
            "instance": "demo",
            "context": {"lang": "id_ID", "allowed_company_ids": [1, 2]},
        },
        tmp_path,
    )
    a, b = mcp.for_company(1), mcp.for_company("2")
    assert a.ctx["allowed_company_ids"] == [1] and b.ctx["force_company"] == 2
    assert b.ctx["lang"] == "id_ID" and mcp.ctx["allowed_company_ids"] == [1, 2]
    with pytest.raises(SourceError, match="outside"):
        mcp.for_company(3)
    pg = open_source({"type": "odoo-postgres", "company_id": 1}, tmp_path)
    with pytest.raises(SourceError, match="differs"):
        pg.for_company(2)
