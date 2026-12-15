"""One-shot Studio discovery against synthetic read-only registries."""

import io
import json
import os
import sys
import uuid
from types import SimpleNamespace

import httpx
import pytest

from erp_migrate import discovery
from erp_migrate.sources.postgres import PostgresSource


def _request(**values):
    return json.dumps(
        {
            "kind": "rpc",
            "address": "https://erpforall.example.id",
            "user": "operator",
            "secret": "synthetic-password",
            "database": "synthetic_db",
            "model": "x.site",
            **values,
        }
    ).encode()


def _client(monkeypatch, handler):
    original = httpx.Client

    def mocked(**options):
        assert options["trust_env"] is False
        assert options["follow_redirects"] is False
        assert options.get("verify", True)
        options["transport"] = httpx.MockTransport(handler)
        return original(**options)

    monkeypatch.setattr(httpx, "Client", mocked)


def _invoke(monkeypatch, capsys, data):
    monkeypatch.setattr(sys, "stdin", SimpleNamespace(buffer=io.BytesIO(data)))
    monkeypatch.setattr(
        os,
        "environ",
        {"PGUSER": "ambient", "PGPASSWORD": "ambient", "PGHOSTADDR": "ambient"},
    )
    code = discovery.main()
    logs = capsys.readouterr()
    assert not logs.err
    assert "synthetic-password" not in logs.out
    assert "private label" not in logs.out
    assert "ambient" not in logs.out
    result = json.loads(logs.out)
    assert code == int("error" in result)
    assert not os.environ
    return result


@pytest.mark.parametrize("model", ["", "x.site"])
def test_rpc_only_registry_and_selected_model_metadata(monkeypatch, capsys, model):
    calls = []

    def reply(req):
        assert (
            req.method == "POST"
            and str(req.url) == "https://erpforall.example.id/jsonrpc"
        )
        body = json.loads(req.content)
        params = body["params"]
        args = params["args"]
        if params["service"] == "common":
            assert args == ["synthetic_db", "operator", "synthetic-password", {}]
            assert params["method"] == "authenticate"
            result = 7
        else:
            assert params["service"] == "object" and params["method"] == "execute_kw"
            assert args[:3] == ["synthetic_db", 7, "synthetic-password"]
            entity, method, domain, options = args[3:]
            calls.append((entity, method))
            if entity == "ir.model":
                assert domain == [[["transient", "=", False]]]
                assert options["fields"] == ["model"]
                result = (
                    [{"model": f"x.temp{i}"} for i in range(1000)]
                    if options["offset"] == 0
                    else [{"model": "x.site"}]
                )
            elif entity == "ir.module.module":
                assert domain == [[["state", "=", "installed"]]]
                assert options["fields"] == ["name"]
                result = [{"name": "x_custom", "description": "private label"}]
            else:
                assert (entity, method, domain) == ("x.site", "fields_get", [])
                assert set(options["attributes"]) == {"type", "relation", "required"}
                result = {
                    "name": {
                        "type": "char",
                        "string": "private label",
                        "required": True,
                    },
                    "area_id": {"type": "many2one", "relation": "x.area"},
                }
        return httpx.Response(
            200, json={"id": body["id"], "jsonrpc": "2.0", "result": result}
        )

    _client(monkeypatch, reply)
    result = _invoke(monkeypatch, capsys, _request(model=model))
    assert len(result["models"]) == 1001 and result["modules"] == ["x_custom"]
    assert result["fields"] == (
        [
            {
                "name": "area_id",
                "relation": "x.area",
                "required": False,
                "type": "many2one",
            },
            {"name": "name", "relation": "", "required": True, "type": "char"},
        ]
        if model
        else []
    )
    assert calls == [("ir.model", "search_read")] * 2 + (
        [("x.site", "fields_get")] if model else []
    ) + [("ir.module.module", "search_read")]


@pytest.mark.parametrize(
    "failure", ["redirect", "credentials", "endpoint", "missing", "bad_name", "modules"]
)
def test_rpc_sanitizes_errors_and_never_follows_redirects(monkeypatch, capsys, failure):
    def reply(req):
        assert req.url.host == "erpforall.example.id"
        if failure == "redirect":
            return httpx.Response(
                307, headers={"location": "https://redirect.example.invalid/"}
            )
        payload = json.loads(req.content)
        step = payload["id"]
        if failure == "endpoint" or (failure == "modules" and step == 3):
            return httpx.Response(
                200, json={"id": step, "error": {"message": "synthetic-password"}}
            )
        if step == 1:
            result = False if failure == "credentials" else 7
        else:
            assert step == 2
            result = [{"model": "private label" if failure == "bad_name" else "x.demo"}]
        return httpx.Response(200, json={"id": step, "result": result})

    _client(monkeypatch, reply)
    request = _request(model="" if failure in {"modules", "bad_name"} else "x.site")
    result = _invoke(monkeypatch, capsys, request)
    if failure == "modules":
        assert result["warnings"] and not result["modules"]
    else:
        assert set(result) == {"error"}


@pytest.mark.parametrize(
    "data",
    [
        b"{",
        b"a" * 65537,
        b'{"kind":"rpc","kind":"backup"}',
        _request(extra=True),
        _request(secret=""),
        _request(user=""),
        _request(database=""),
        _request(address="http://example.invalid"),
        _request(address="https://name:pass@example.invalid"),
        _request(address="https://example.invalid?token=synthetic-password"),
        _request(model="x.site/records"),
        _request(kind="postgres", address="host=db.example.invalid"),
        _request(kind="postgres", address="a,b"),
        _request(kind="postgres", address="db:70000"),
        _request(kind="postgres", address="db", database="dbname=other"),
    ],
)
def test_invalid_requests_do_not_connect(monkeypatch, capsys, data):
    import psycopg

    monkeypatch.setattr(
        httpx, "Client", lambda *a, **k: pytest.fail("unexpected HTTP request")
    )
    monkeypatch.setattr(
        psycopg, "connect", lambda *a, **k: pytest.fail("unexpected database request")
    )
    assert set(_invoke(monkeypatch, capsys, data)) == {"error"}


def test_postgres_connection_is_explicit_and_read_only(monkeypatch, capsys):
    import psycopg

    opts = {}

    def connect(**kwargs):
        opts.update(kwargs)
        raise psycopg.OperationalError("synthetic-password")

    monkeypatch.setattr(psycopg, "connect", connect)
    result = _invoke(
        monkeypatch,
        capsys,
        _request(kind="postgres", address="db.example.invalid:5544"),
    )
    assert "error" in result
    assert (opts["host"], opts["port"], opts["sslmode"]) == (
        "db.example.invalid",
        5544,
        "verify-full",
    )
    assert (opts["dbname"], opts["user"], opts["password"]) == (
        "synthetic_db",
        "operator",
        "synthetic-password",
    )
    assert "default_transaction_read_only=on" in opts["options"]
    assert opts["passfile"] == os.devnull and opts["sslcertmode"] == "disable"


@pytest.mark.skipif(
    not os.getenv("MIGRATION_TEST_PG_DSN"), reason="requires disposable PostgreSQL"
)
def test_read_only_registry_on_disposable_postgres(monkeypatch):
    import psycopg
    from psycopg import sql


    schema = "discovery_" + uuid.uuid4().hex
    dsn = os.environ["MIGRATION_TEST_PG_DSN"]
    with psycopg.connect(dsn, autocommit=True) as setup:
        setup.execute(sql.SQL("CREATE SCHEMA {}").format(sql.Identifier(schema)))
        try:
            setup.execute(
                sql.SQL("SET search_path TO {}").format(sql.Identifier(schema))
            )
            setup.execute(
                "CREATE TABLE ir_module_module (name text, state text, latest_version text)"
            )
            setup.execute(
                "INSERT INTO ir_module_module VALUES ('x_custom','installed','1.0'), ('hidden','uninstalled',null)"
            )
            setup.execute("CREATE TABLE ir_model (model text, transient boolean)")
            setup.execute(
                "INSERT INTO ir_model VALUES ('x.site',false),('x.wizard',true)"
            )
            setup.execute(
                "CREATE TABLE ir_model_fields (model text,name text,ttype text,required bool,relation text)"
            )
            setup.execute(
                "INSERT INTO ir_model_fields VALUES ('x.site','name','char',true,null)"
            )
            setup.execute("CREATE TABLE x_site(id integer,name text)")
            init = PostgresSource.__init__

            def isolated(self, config, base):
                init(self, {**config, "schema": schema}, base)
                with self._db() as db:
                    assert (
                        db.execute("SHOW transaction_read_only").fetchone()[
                            "transaction_read_only"
                        ]
                        == "on"
                    )
                    assert (
                        db.execute("SHOW search_path").fetchone()["search_path"]
                        == "pg_catalog"
                    )

            monkeypatch.setattr(PostgresSource, "__init__", isolated)
            result = discovery.discover(
                _request(
                    kind="postgres",
                    address=setup.info.host,
                    port=str(setup.info.port),
                    user=setup.info.user,
                    database=setup.info.dbname,
                    secret=setup.info.password or "synthetic",
                )
            )
            assert result["models"] == ["x.site"] and result["modules"] == ["x_custom"]
            assert result["fields"] == [
                {"name": "id", "type": "integer", "relation": "", "required": False},
                {"name": "name", "type": "char", "relation": "", "required": True},
            ]
        finally:
            setup.execute(
                sql.SQL("DROP SCHEMA {} CASCADE").format(sql.Identifier(schema))
            )


def test_backup_metadata_handoff(tmp_path, monkeypatch, capsys):
    from erp_migrate import backup_inspect

    def inspect(path, model):
        assert path == tmp_path / "snapshot.zip" and model == "x.site"
        return {
            "models": ["x.site"],
            "modules": ["x_custom"],
            "fields": [{"name": "name", "type": "char", "string": "private label"}],
            "warnings": ["private label"],
        }

    monkeypatch.setattr(backup_inspect, "inspect_backup", inspect)
    result = _invoke(
        monkeypatch,
        capsys,
        _request(kind="backup", address=str(tmp_path / "snapshot.zip")),
    )
    assert (
        result["fields"]
        == [{"name": "name", "type": "char", "required": False, "relation": ""}]
        and not result["warnings"]
    )
