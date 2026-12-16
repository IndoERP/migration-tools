"""Synthetic tests of the legacy operator's Rust connector boundary."""

import json
import shutil
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from threading import Thread
from uuid import uuid4

import pytest
import yaml

from erp_migrate import business, studio
from erp_migrate.mapping import MigrationError
from erp_migrate.sources import SourceError, open_source
from erp_migrate.target import RequestTooLarge, Target


@pytest.fixture
def connector(tmp_path, monkeypatch):
    path = tmp_path / "native test; no shell"
    path.write_text(
        r"""#!/usr/bin/env python3
import json
import sys

request = json.load(sys.stdin)
assert "allow_write" not in request
assert sys.argv[1] == "--stdio"
assert "synthetic-token" not in json.dumps(request)
model = request.get("entity")
operation = request["operation"]
if request["config"]["type"] == "erpforall":
    assert operation == "call"
    assert request["company"] == 4
    if request["field"] == "load":
        assert sys.argv[2:] == ["--allow-write"] and request["key"]
        assert request["body"]["fields"] == ["id", "name"]
        result = [{"ids": [9], "messages": []}]
    else:
        assert len(sys.argv) == 2
        if model == "too.large":
            print(json.dumps({"error": "Target refused the request size (HTTP 413)"}))
            sys.exit(1)
        if model == "uncertain":
            print(json.dumps({"error": "private text (HTTP 413)"}))
            sys.exit(1)
        result = [{"method": request["field"], "key":request["key"]}]
else:
    assert len(sys.argv) == 2 and request["base"].startswith("/")
    if operation == "list_entities":
        result = [["counterparty"]]
    elif operation == "module_inventory":
        result = [[{"name":"project","version":"1.4"}]]
    elif operation == "discover":
        result = [{"name":{"type":"string"}}]
    elif operation == "read_binary":
        assert request["field"] == "datas" and request["key"] == 45
        result = ["SGVsbG8="]
    elif operation == "rows_matching":
        assert request["field"] == "id" and request["ids"] == [1]
        result = [{"id":1,"company":request["company"]}]
    else:
        assert operation == "rows" and request["fields"] == ["name"]
        result = [{"name":"first"},{"name":"second"}]

for value in result:
    print(json.dumps({"value": value}), flush=True)
if model == "partial":
    print("private diagnostic", file=sys.stderr)
    print(json.dumps({"error":"private data"}))
    sys.exit(1)
if model == "bad":
    print("private broken format")
    sys.exit(0)
if model == "missing":
    sys.exit(0)
print(json.dumps({"done": True, "count": 1 if model == "count" else len(result)}))
if model == "trailing":
    print(json.dumps({"value":"private record"}))
if model == "failed":
    sys.exit(1)
"""
    )
    path.chmod(0o700)
    monkeypatch.setenv("ERP_MIGRATION_CONNECTOR", str(path))
    monkeypatch.setenv("ERP_TOKEN_TEST", "synthetic-token")
    return path


@pytest.mark.parametrize(
    "kind", ["file", "sap", "oracle", "dynamics", "odoo-mcp", "odoo-postgres", "odoo-rpc"]
)
def test_streaming_source_capabilities(connector, tmp_path, kind):
    source = open_source({"type": kind}, tmp_path)
    assert source.list_entities() == ["counterparty"]
    assert source.discover("counterparty") == {"name": {"type": "string"}}
    assert list(source.rows("counterparty", ["name"])) == [
        {"name": "first"},
        {"name": "second"},
    ]
    if kind.startswith("odoo-"):
        scoped = source.for_company("4")
        assert source.company is None
        assert scoped.module_inventory() == [{"name": "project", "version": "1.4"}]
        assert list(scoped.rows_matching("demo", ["id", "company"], "id", {1})) == [
            {"id": 1, "company": 4}
        ]
        assert scoped.read_binary("ir.attachment", 45, "datas") == b"Hello"
    else:
        assert not hasattr(source, "module_inventory")
        assert not hasattr(source, "for_company")


@pytest.mark.parametrize(
    "config",
    [
        {"type": "odoo-mcp", "context": {"allowed_company_ids": [7]}},
        {"type": "odoo-postgres", "company_id": "7"},
    ],
)
def test_scoping_rejects_unmapped_company(connector, tmp_path, config):
    source = open_source(config, tmp_path)
    with pytest.raises(SourceError):
        source.for_company(4)


@pytest.mark.parametrize(
    "model", ["partial", "bad", "missing", "count", "trailing", "failed"]
)
def test_partial_rows_do_not_imply_success(connector, tmp_path, model, capsys):
    source = open_source({"type": "file"}, tmp_path)
    stream = source.rows(model, ["name"])
    assert next(stream) == {"name": "first"}
    with pytest.raises(SourceError) as err:
        list(stream)
    assert "private" not in str(err.value)
    assert capsys.readouterr() == ("", "")


def test_target_write_flag_and_explicit_413_only(connector):
    target = Target({"url": "http://127.0.0.1:1", "token_env": "ERP_TOKEN_TEST"})
    key = uuid4()
    assert target.call(4, "res.partner", "read", {}, key) == {
        "method": "read",
        "key": str(key),
    }
    assert target.load(4, "res.partner", ["name"], [["demo.one", "Example"]], key) == (
        [9],
        0,
    )
    with pytest.raises(MigrationError, match="idempotency"):
        target.call(4, "res.partner", "custom_apply", {})
    with pytest.raises(RequestTooLarge):
        target.call(4, "too.large", "read", {})
    with pytest.raises(MigrationError) as err:
        target.call(4, "uncertain", "read", {})
    assert not isinstance(err.value, RequestTooLarge)
    assert "private" not in str(err.value)


@pytest.mark.parametrize("path", ["", "relative/path", "/no/such/connector"])
def test_never_falls_back_on_invalid_configuration(tmp_path, monkeypatch, path):
    monkeypatch.setenv("ERP_MIGRATION_CONNECTOR", path)
    with pytest.raises(SourceError, match="absolute"):
        open_source({"type": "file"}, tmp_path)
    with pytest.raises(MigrationError, match="absolute"):
        Target({"url": "http://127.0.0.1:1", "token_env": "ERP_TOKEN_TEST"})
    (tmp_path / "in.csv").write_text("id\n1\n")
    with pytest.raises(SourceError, match="absolute"):
        list(business._read(tmp_path / "in.csv", ["id"]))
    with pytest.raises(SourceError, match="absolute"):
        studio._check_company([{"kind": "csv", "key": "in.csv", "value": ""}], tmp_path, {})


@pytest.fixture
def native(monkeypatch):
    path = shutil.which("erp-migration-connect")
    if not path:
        pytest.skip("Add the compiled connector to PATH to test the native executable")
    monkeypatch.setenv("ERP_MIGRATION_CONNECTOR", str(Path(path).resolve()))


def test_real_native_file_connector(tmp_path, native):
    (tmp_path / "demo.csv").write_text("id,label\n01,Example\n02,Other\n")
    source = open_source(
        {"type": "file", "entities": {"demo": {"path": "demo.csv"}}}, tmp_path
    )
    assert source.list_entities() == ["demo"]
    assert source.discover("demo")["label"]["type"] == "string"
    assert list(source.rows("demo", ["id"])) == [{"id": "01"}, {"id": "02"}]
    with pytest.raises(SourceError):
        list(source.rows("demo", ["missing"]))


def test_native_opening_matches_reference_and_rejects_incomplete_input(
    tmp_path, monkeypatch, native
):
    base = Path(__file__).resolve().parents[1] / "examples" / "cutover"
    config = yaml.safe_load((base / "prepare.yaml").read_text())
    settings = config["opening_inputs"]
    ledger = tmp_path / "ledger-export"
    shutil.copyfile(base / settings["ledger"], ledger)
    settings.update(ledger=str(ledger), output=str(tmp_path / "reference"))
    with monkeypatch.context() as legacy:
        legacy.delenv("ERP_MIGRATION_CONNECTOR")
        reference = business.prepare_opening(config, base)
    monkeypatch.setattr(business.csv, "DictReader", lambda *_: pytest.fail("Python CSV"))
    settings["output"] = str(tmp_path / "native")
    prepared = business.prepare_opening(config, base)
    assert prepared["tables"] == reference["tables"]
    assert Path(prepared["directory"]).name == Path(reference["directory"]).name
    with ledger.open("a") as stream:
        stream.write("\nincomplete,private-value\n")
    settings["output"] = str(tmp_path / "blocked")
    with pytest.raises(SourceError) as failure:
        business.prepare_opening(config, base)
    assert "private-value" not in str(failure.value)
    assert not (tmp_path / "blocked").exists()


def test_native_studio_headers_preserve_company_lineage(tmp_path, monkeypatch, native):
    (tmp_path / "input.tsv").write_text("\ufeffID\tcompany_id\tother\n001\tA\tB\n")
    field = {"target": "company", "source": "origin"}
    steps = [
        {"kind": "csv", "key": "input.tsv", "value": r"\t"},
        {"kind": "rename", "key": "company_id", "value": "origin"},
        {"kind": "module", "mapping": {"fields": [field]}},
        {"kind": "output", "key": "ready.csv"},
    ]
    monkeypatch.setattr(studio.csv, "reader", lambda *a, **kw: pytest.fail("Python CSV"))
    studio._check_company(steps, tmp_path, {"company_field": "company"})
    field["source"] = "other"
    with pytest.raises(MigrationError, match="Map the source company column"):
        studio._check_company(steps, tmp_path, {"company_field": "company"})


def test_explicit_session_takes_precedence_over_default_endpoint(connector):
    from io import BytesIO
    from unittest.mock import Mock

    target = Target({
        "url": "http://127.0.0.1:1", "database": "demo", "token_env": "ERP_TOKEN_TEST",
    })
    assert target.database == "demo"
    target.transport = Mock()
    target.transport.open.return_value = BytesIO(b'[{"id": 77}]')
    assert target.call(4, "res.partner", "read", {"ids": [77]}) == [{"id": 77}]
    target.transport.open.assert_called_once()
    target.transport.open.side_effect = TimeoutError()
    with pytest.raises(MigrationError):
        target.call(4, "res.partner", "create", {"vals_list": []}, uuid4())


def test_real_native_target_on_loopback(native, monkeypatch):
    import os

    requests = []
    scope_ok = []

    class Handler(BaseHTTPRequestHandler):
        def do_POST(self):
            scope_ok.append(
                self.headers.get("Authorization") == "Bearer synthetic-instance"
                and self.headers.get("X-ERP-Database") == "demo"
            )
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            requests.append((self.path, self.headers.get("Idempotency-Key"), body))
            response = b'{"ids":[15]}' if len(requests) == 1 else b"redacted"
            self.send_response(200 if len(requests) == 1 else 413)
            self.send_header("Content-Length", str(len(response)))
            self.end_headers()
            self.wfile.write(response)

        def log_message(self, *args):
            pass

    monkeypatch.setenv("ERP_TOKEN_TEST", "synthetic-token")
    monkeypatch.setenv("ERP_MIGRATION_TARGET_TOKEN", "parent")
    with HTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            target = Target(
                {
                    "url": f"http://tenant.localhost:{server.server_port}",
                    "token_env": "ERP_TOKEN_TEST",
                }
            )
            target.database = "demo"
            target.token = "synthetic-instance"
            key = uuid4()
            assert target.load(
                4, "res.partner", ["name"], [["demo.one", "Example"]], key
            ) == ([15], 0)
            with pytest.raises(RequestTooLarge):
                target.load(
                    4, "res.partner", ["name"], [["demo.two", "Example"]], uuid4()
                )
        finally:
            server.shutdown()
            thread.join()
    assert len(requests) == 2
    assert scope_ok == [True, True]
    assert os.environ["ERP_MIGRATION_TARGET_TOKEN"] == "parent"
    assert requests[0][:2] == ("/erp/json/2/res.partner/load", str(key))
    assert requests[0][2]["context"] == {
        "allowed_company_ids": [4],
        "active_test": False,
    }


def test_virtual_environment_pins_companion_and_rejects_broken_link(tmp_path, monkeypatch):
    import sys
    from erp_migrate.native_connectors import executable

    monkeypatch.delenv("ERP_MIGRATION_CONNECTOR", raising=False)
    monkeypatch.setattr(sys, "prefix", str(tmp_path))
    monkeypatch.setattr(sys, "executable", str(tmp_path / "python"))
    assert executable(SourceError) is None
    path = tmp_path / "erp-migration-connect"
    path.symlink_to(tmp_path / "missing")
    with pytest.raises(SourceError):
        executable(SourceError)
    path.unlink()
    path.touch(mode=0o700)
    assert executable(SourceError) == str(path)
    monkeypatch.setenv("ERP_MIGRATION_CONNECTOR", "relative")
    with pytest.raises(SourceError):
        executable(SourceError)


def test_direct_odoo_reads_and_streams_on_loopback(native, tmp_path, monkeypatch):
    import base64
    import xmlrpc.client

    from erp_migrate.native_connectors import NativeOdooRpc

    secret = uuid4().hex
    data = bytes(range(256)) * 1025
    methods = []
    contexts = []
    valid = []

    class Handler(BaseHTTPRequestHandler):
        def do_POST(self):
            body = self.rfile.read(int(self.headers["Content-Length"]))
            if self.path == "/jsonrpc":
                message = json.loads(body)
                params = message["params"]
                args = params["args"]
                if params["service"] == "common":
                    methods.append(params["method"])
                    valid.append(args == ["demo", "reader", secret, {}])
                    value = 12
                else:
                    valid.append(
                        params["method"] == "execute_kw"
                        and args[:4] == ["demo", 12, secret, "x.item"]
                    )
                    methods.append(args[4])
                    kwargs = args[6]
                    contexts.append(kwargs.get("context", {}))
                    if args[4] == "search_count":
                        value = 2
                    elif args[4] == "fields_get":
                        value = {"id": {"type": "integer"}, "company_id": {"type": "many2one"}}
                    elif kwargs["order"] == "id desc":
                        value = [{"id": 42}]
                    else:
                        value = [{"id": 42, "company_id": [3, "Example"]}]
                result = {"jsonrpc": "2.0", "id": message["id"], "result": value}
                response = json.dumps(result).encode()
            else:
                args, method = xmlrpc.client.loads(body)
                methods.append(method)
                valid.append(
                    self.path == "/xmlrpc/2/object"
                    and args[:5] == ("demo", 12, secret, "ir.attachment", "read")
                    and args[6]["context"]["allowed_company_ids"] == [3]
                )
                rows = [{"id": 45, "datas": base64.b64encode(data).decode()}]
                response = xmlrpc.client.dumps((rows,), methodresponse=True).encode()
                if args[5][0] != [45]:
                    response = response[:-30]
            self.send_response(200)
            self.send_header("Content-Length", str(len(response)))
            self.end_headers()
            self.wfile.write(response)

        def log_message(self, *args):
            pass

    with HTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        url = f"http://127.0.0.1:{server.server_port}"
        try:
            source = NativeOdooRpc(url + "/jsonrpc", "demo", "reader", secret)
            assert source.uid == 12
            assert source.read(
                "x.item", "search_count", [[]], company=3, context={"lang": "en_US"}
            ) == 2
            assert contexts[0]["allowed_company_ids"] == [3]
            assert contexts[0]["active_test"] is False and contexts[0]["lang"] == "en_US"
            with pytest.raises(SourceError):
                source.read("x.item", "create", [{}])
            with pytest.raises(SourceError):
                source.read("x.item", "read", [[1]], company=3, context={"allowed_company_ids": [4]})
            chunks = []
            source.download(45, chunks.append, company=3)
            assert len(chunks) > 1 and b"".join(chunks) == data
            with pytest.raises(SourceError):
                source.download(46, lambda _: None, company=3)
            assert methods == ["authenticate", "search_count", "execute_kw", "execute_kw"]

            monkeypatch.setenv("DEMO_RPC_LOGIN", "reader")
            monkeypatch.setenv("DEMO_RPC_PASSWORD", secret)
            config = {
                "type": "odoo-rpc", "url": url, "database": "demo",
                "login_env": "DEMO_RPC_LOGIN", "password_env": "DEMO_RPC_PASSWORD",
                "context": {"allowed_company_ids": [3]},
            }
            reader = open_source(config, tmp_path).for_company(3)
            assert list(reader.rows("x.item", ["id"])) == [{"id": 42}]
            assert methods[4:] == ["authenticate", "fields_get", "search_read", "search_read"]
            assert all(valid)
        finally:
            server.shutdown()
            thread.join()
