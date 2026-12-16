"""Read-only Odoo contracts exercised against real MCP and PostgreSQL transports."""

import json
import shutil
import os
import sys
import uuid

import pytest

from erp_migrate.sources import SourceError, open_source


@pytest.fixture(params=["legacy", "rust"])
def transport(request, monkeypatch):
    if request.param == "rust":
        binary = shutil.which("erp-migration-connect")
        if not binary:
            pytest.skip("requires the Rust connector executable")
        monkeypatch.setenv("ERP_MIGRATION_CONNECTOR", binary)
    return request.param


def test_stdio_mcp_reads_metadata_through_tools_list(tmp_path, transport, monkeypatch):
    program = tmp_path / "synthetic_mcp.py"
    program.write_text(
        """import json
from mcp.server.fastmcp import FastMCP
server = FastMCP("synthetic-odoo")
@server.tool()
def odoo_get_model_metadata(instance: str, model: str, context: dict) -> str:
    if instance != 'synthetic':
        raise ValueError('invalid alias')
    return json.dumps({'model':{'name':model,'fields':{'code':{'type':'char'}}}})
if __name__ == '__main__':
    server.run(transport='stdio')
"""
    )
    if transport == "rust":
        monkeypatch.setenv(
            "ERP_MIGRATION_MCP_STDIO_JSON",
            json.dumps({"command": sys.executable, "args": [str(program)]}),
        )
    src = open_source(
        {
            "type": "odoo-mcp",
            "instance": "synthetic",
            "command": sys.executable,
            "args": [str(program)],
        },
        tmp_path,
    )
    assert src.discover("x_example")["code"]["type"] == "char"
    with pytest.raises(SourceError, match="odoo_list_models|session failed"):
        src.list_entities()


@pytest.mark.skipif(
    not os.getenv("MIGRATION_TEST_PG_DSN"), reason="requires disposable PostgreSQL"
)
def test_backup_registry_relations_xmlids_and_repeatable_read(tmp_path, transport):
    from psycopg import connect, sql

    schema = "migration_tests_" + uuid.uuid4().hex
    with connect(os.environ["MIGRATION_TEST_PG_DSN"], autocommit=True) as setup:
        setup.execute(sql.SQL("CREATE SCHEMA {}").format(sql.Identifier(schema)))
        try:
            setup.execute(
                sql.SQL("SET search_path TO {}").format(sql.Identifier(schema))
            )
            setup.execute("CREATE TABLE ir_model (model text, transient boolean)")
            setup.execute(
                "INSERT INTO ir_model VALUES ('x.parent',false),('x.wizard',true)"
            )
            setup.execute(
                "CREATE TABLE ir_model_fields (model text,name text,ttype text,relation text,"
                "relation_field text,company_dependent boolean,translate boolean)"
            )
            setup.execute(
                "INSERT INTO ir_model_fields VALUES "
                "('x.parent','name','char',null,null,false,true),"
                "('x.parent','value','integer',null,null,true,false),"
                "('x.parent','line_ids','one2many','x.line','parent_id',false,false),"
                "('x.parent','computed','char',null,null,false,false)"
            )
            setup.execute(
                "CREATE TABLE ir_model_data (model text,res_id int,module text,name text)"
            )
            setup.execute(
                "INSERT INTO ir_model_data VALUES ('x.parent',1,'demo','parent')"
            )
            setup.execute("CREATE TABLE x_parent (id int,name jsonb,value jsonb)")
            setup.execute(
                "INSERT INTO x_parent VALUES (1,%s,%s)",
                ('{"en_US":"Parent","id_ID":"Induk"}', '{"2":100}'),
            )
            setup.execute("CREATE TABLE x_line (id int,parent_id int)")
            setup.execute("INSERT INTO x_line VALUES (10,1),(11,1)")
            src = open_source(
                {
                    "type": "odoo-postgres",
                    "schema": schema,
                    "dsn_env": "MIGRATION_TEST_PG_DSN",
                    "lang": "id_ID",
                    "company_id": 2,
                },
                tmp_path,
            )
            assert src.list_entities() == ["x.parent"]
            assert src.discover("x.parent")["name"]["storage"] == "jsonb"
            rows = list(
                src.rows(
                    "x.parent", ["name", "value", "line_ids", "__xmlid", "__xmlids"]
                )
            )
            assert rows == [
                {
                    "name": "Induk",
                    "value": 100,
                    "line_ids": [10, 11],
                    "__xmlid": "demo.parent",
                    "__xmlids": ["demo.parent"],
                }
            ]
            with pytest.raises(SourceError, match="cannot compute"):
                list(src.rows("x.parent", ["computed"]))
            setup.execute("CREATE TABLE stock_move_line (id int, uom_id int)")
            setup.execute("INSERT INTO stock_move_line VALUES (1,22)")
            assert list(src.rows("stock.move.line", ["product_uom_id"])) == [
                {"product_uom_id": 22}
            ]
            setup.execute(
                "CREATE TABLE ir_attachment (id int, store_fname text, db_datas bytea, file_size int, checksum text, type text)"
            )
            setup.execute(
                "INSERT INTO ir_model_fields (model,name,ttype) VALUES ('ir.attachment','raw','binary')"
            )
            from hashlib import sha1

            value = b"modern restored filestore"
            (tmp_path / "blob").write_bytes(value)
            setup.execute(
                "INSERT INTO ir_attachment VALUES (1,'blob',NULL,%s,%s,'binary')",
                (len(value), sha1(value).hexdigest()),
            )
            combo = open_source({**src.config, "filestore": str(tmp_path)}, tmp_path)
            assert combo.read_binary("ir.attachment", 1, "datas") == value
            assert combo.read_binary("ir.attachment", 1, "raw") == value
            if transport == "rust":
                with pytest.raises(SourceError, match="differs"):
                    src.for_company(3)
                return
            with src._db() as db:
                assert (
                    db.execute("SHOW transaction_read_only").fetchone()[
                        "transaction_read_only"
                    ]
                    == "on"
                )
                assert (
                    db.execute("SHOW transaction_isolation").fetchone()[
                        "transaction_isolation"
                    ]
                    == "repeatable read"
                )
        finally:
            setup.execute(
                sql.SQL("DROP SCHEMA {} CASCADE").format(sql.Identifier(schema))
            )


def test_modern_odoo_move_unit_and_raw_attachment_aliases(monkeypatch):
    import base64
    import hashlib
    from contextlib import contextmanager

    src = open_source(
        {"type": "odoo-mcp", "instance": "test", "url": "http://localhost:8787/mcp"},
        ".",
    )
    data = b"filestore contents"
    meta = {
        "ir.attachment": {"raw": {"type": "binary"}, "db_datas": {"type": "binary"}},
        "stock.move.line": {"uom_id": {"type": "many2one", "relation": "uom.uom"}},
    }

    @contextmanager
    def conn():
        def call(name, model, **opts):
            if name == "odoo_get_model_metadata":
                return {"model": {"name": model, "fields": meta[model]}}
            row = (
                {
                    "id": 1,
                    "raw": base64.b64encode(data).decode(),
                    "db_datas": False,
                    "type": "binary",
                    "file_size": len(data),
                    "checksum": hashlib.sha1(data).hexdigest(),
                }
                if model == "ir.attachment"
                else {"id": 1, "uom_id": [11, "Unit"]}
            )
            return {"records": [{f: row[f] for f in opts["fields"]}]}

        yield call

    monkeypatch.setattr(src, "_connection", conn)
    assert src.discover("ir.attachment")["datas"]["alias_of"] == "raw"
    assert src.read_binary("ir.attachment", 1, "datas") == data
    assert list(src.rows("ir.attachment", ["datas"])) == [
        {"datas": base64.b64encode(data).decode()}
    ]
    assert list(src.rows("stock.move.line", ["product_uom_id"])) == [
        {"product_uom_id": [11, "Unit"]}
    ]
