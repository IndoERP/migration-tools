import base64
import hashlib
from contextlib import contextmanager

import httpx
import pytest
from openpyxl import Workbook

from erp_migrate.sources import SourceError, open_source


def test_file_sources_preserve_ids_quotes_and_headers(tmp_path):
    (tmp_path / "records.csv").write_text(
        'ID;Description\n001;"Two\nlines"\n', encoding="utf-8-sig"
    )
    wb = Workbook()
    wb.active.append(["ID", "name"])
    wb.active.append([1, "One"])
    wb.save(tmp_path / "items.xlsx")
    source = open_source(
        {
            "type": "file",
            "entities": {
                "items": {"path": "items.xlsx"},
                "partners": {"path": "records.csv", "delimiter": ";"},
            },
        },
        tmp_path,
    )
    assert source.list_entities() == ["items", "partners"]
    assert list(source.discover("partners")) == ["ID", "Description"]
    assert list(source.rows("partners", ["Description", "ID"])) == [
        {"ID": "001", "Description": "Two\nlines"}
    ]
    assert list(source.rows("items", ["ID"])) == [{"ID": 1}]
    with pytest.raises(SourceError, match="Missing columns"):
        list(source.rows("items", ["no_field"]))
    (tmp_path / "records.csv").write_text("id;id\n1;2")
    with pytest.raises(SourceError, match="Duplicate"):
        source.discover("partners")
    (tmp_path / "records.csv").write_text("id;label\n1;two;three")
    with pytest.raises(SourceError, match="row 2"):
        list(source.rows("partners", ["id"]))
    wb.active.append([2, "=1+1"])
    wb.save(tmp_path / "items.xlsx")
    with pytest.raises(SourceError, match="formula"):
        list(source.rows("items", ["ID", "name"]))


EDM = b"""<Edmx><DataServices><Schema Namespace="Demo" Alias="D">
<EntityType Name="Party"><Key><PropertyRef Name="Code"/></Key><Property Name="Code" Type="Edm.String" Nullable="false"/></EntityType>
<EntityType Name="Customer" BaseType="D.Party"><Property Name="Name" Type="Edm.String"/></EntityType>
<EntityContainer Name="Service"><EntitySet Name="Partners" EntityType="Demo.Customer"/></EntityContainer>
</Schema></DataServices></Edmx>"""


def enterprise(monkeypatch, kind, service, handler, **custom):
    monkeypatch.setenv("SOURCE_TEST_TOKEN", "synthetic")
    config = {"type": kind, "url": service, "token_env": "SOURCE_TEST_TOKEN", **custom}
    src = open_source(config, ".")
    original = src._client

    def client():
        with original() as configured:
            return httpx.Client(
                headers=configured.headers,
                auth=configured.auth,
                transport=httpx.MockTransport(handler),
                follow_redirects=False,
            )

    monkeypatch.setattr(src, "_client", client)
    return src


@pytest.mark.parametrize("kind", ["sap", "dynamics"])
def test_odata_schema_key_and_server_continuation(monkeypatch, kind):
    root = "https://source.example.invalid/svc"

    def handler(req):
        assert req.headers["authorization"] == "Bearer synthetic"
        if req.url.path.endswith("$metadata"):
            return httpx.Response(200, content=EDM)
        assert req.url.path == "/svc/Partners"
        if "$skiptoken" in req.url.params:
            return httpx.Response(
                200,
                json={"d": {"results": [{"Code": "002"}]}}
                if kind == "sap"
                else {"value": [{"Code": "002"}]},
            )
        assert req.url.params["$select"] == "Code"
        assert req.url.params["$orderby"] == "Code"
        if kind == "sap":
            response = {
                "d": {"results": [{"Code": "001"}], "__next": "?$skiptoken=opaque"}
            }
        else:
            assert req.url.params["cross-company"] == "true"
            response = {
                "value": [{"Code": "001"}],
                "@odata.nextLink": root + "/Partners?$skiptoken=opaque",
            }
        return httpx.Response(200, json=response)

    src = enterprise(
        monkeypatch,
        kind,
        root,
        handler,
        cross_company=True,
        entities={"partner": {"resource": "Partners"}},
    )
    assert src.list_entities() == ["Partners", "partner"]
    assert src.discover("partner")["Code"] == {"type": "Edm.String", "required": True}
    assert list(src.rows("partner", ["Code"])) == [{"Code": "001"}, {"Code": "002"}]


@pytest.mark.parametrize(
    "link",
    [
        "https://elsewhere.invalid/lure",
        "/other/service",
        "/svc/%2e%2e/other",
        "https://source.example.invalid:9999/svc/x",
    ],
)
def test_odata_fails_closed_on_untrusted_link(monkeypatch, link):
    calls = []

    def handler(req):
        calls.append(req.url)
        return httpx.Response(200, json={"value": [], "@odata.nextLink": link})

    src = enterprise(
        monkeypatch,
        "dynamics",
        "https://source.example.invalid/svc",
        handler,
        entities={"Partners": {"key": "Code"}},
    )
    with pytest.raises(SourceError, match="outside"):
        list(src.rows("Partners", ["Code"]))
    assert len(calls) == 1


def test_redirects_and_malformed_or_partial_pages(monkeypatch):
    def handler(req):
        return httpx.Response(
            302, headers={"Location": "https://elsewhere.invalid/page"}
        )

    src = enterprise(
        monkeypatch,
        "sap",
        "https://source.example.invalid/api",
        handler,
        entities={"Partners": {"key": "Code"}},
    )
    with pytest.raises(SourceError, match="302"):
        list(src.rows("Partners", ["Code"]))


def test_oracle_metadata_children_and_offset(monkeypatch):
    def handler(req):
        url = req.url
        if url.path == "/api/describe":
            return httpx.Response(200, json={"Resources": {"suppliers": {}}})
        if url.path == "/api/suppliers/describe":
            return httpx.Response(
                200,
                json={
                    "Resources": {
                        "suppliers": {
                            "attributes": [{"name": "SupplierId", "type": "integer"}],
                            "children": {"addresses": {}},
                        }
                    }
                },
            )
        assert url.params["fields"] == "SupplierId"
        assert url.params["orderBy"] == "SupplierId"
        offset = int(url.params["offset"])
        assert offset in (0, 1)
        return httpx.Response(
            200,
            json={
                "items": [{"SupplierId": offset + 1}],
                "offset": offset,
                "hasMore": not offset,
            },
        )

    src = enterprise(
        monkeypatch,
        "oracle",
        "https://source.example.invalid/api",
        handler,
        entities={"partner": {"resource": "suppliers", "key": "SupplierId"}},
    )
    assert src.list_entities() == ["partner", "suppliers"]
    assert src.discover("partner")["addresses"]["selectable"] is False
    assert list(src.rows("partner", ["SupplierId"])) == [
        {"SupplierId": 1},
        {"SupplierId": 2},
    ]


def test_odoo_discovery_external_ids_paging_and_binary(monkeypatch):
    src = open_source(
        {
            "type": "odoo-mcp",
            "instance": "test",
            "url": "http://localhost:8787/mcp",
            "page_size": 1,
        },
        ".",
    )
    binary = b"test attachment"
    data = {
        "res.partner": [{"id": 1, "name": "A"}, {"id": 3, "name": "B"}],
        "ir.model.data": [{"id": 4, "module": "base", "name": "test", "res_id": 1}],
    }

    @contextmanager
    def connection():
        def call(tool, **k):
            if tool == "odoo_get_model_metadata":
                return {
                    "model": {"name": k["model"], "fields": {"name": {"type": "char"}}}
                }
            if tool == "odoo_list_models":
                return {
                    "models": ([{"model": "res.partner"}] if k["offset"] == 0 else [])
                }
            if tool == "odoo_read":
                assert k["context"]["bin_size"] is False
                return {
                    "records": [
                        {
                            "datas": base64.b64encode(binary).decode(),
                            "type": "binary",
                            "file_size": len(binary),
                            "checksum": hashlib.sha1(binary).hexdigest(),
                        }
                    ]
                }
            assert tool == "odoo_search_read"
            assert k["context"]["active_test"] is False
            rows = data[k["model"]]
            for field, op, value in k["domain"]:
                if field == "model":
                    continue
                if op == "in":
                    rows = [r for r in rows if r[field] in value]
                elif op == ">":
                    rows = [r for r in rows if r[field] > value]
                elif op == "<=":
                    rows = [r for r in rows if r[field] <= value]
            ordered = sorted(
                rows, key=lambda r: r["id"], reverse=k["order"] == "id desc"
            )
            return {
                "records": [
                    {f: r[f] for f in k["fields"]} for r in ordered[: k["limit"]]
                ]
            }

        yield call

    monkeypatch.setattr(src, "_connection", connection)
    assert src.list_entities() == ["res.partner"]
    assert src.discover("res.partner")["__xmlid"]["virtual"]
    assert list(src.rows("res.partner", ["id", "__xmlid"])) == [
        {"id": 1, "__xmlid": "base.test"},
        {"id": 3, "__xmlid": None},
    ]
    assert src.read_binary("ir.attachment", 1, "datas") == binary


def test_backup_filestore_missing_checksum_and_confinement(tmp_path):
    store = tmp_path / "filestore"
    store.mkdir()
    blob = store / "blob"
    blob.write_bytes(b"demo")
    src = open_source(
        {"type": "odoo-postgres", "dsn_env": "TEST_UNUSED", "filestore": str(store)},
        tmp_path,
    )
    info = {
        "store_fname": "blob",
        "file_size": 4,
        "checksum": hashlib.sha1(b"demo").hexdigest(),
    }
    assert src._attachment(info) == b"demo"
    with pytest.raises(SourceError, match="SHA-1"):
        src._attachment({**info, "checksum": "0" * 40})
    with pytest.raises(SourceError, match="Missing"):
        src._attachment({**info, "store_fname": "absent"})
    outside = tmp_path / "outside"
    outside.write_bytes(b"demo")
    (store / "link").symlink_to(outside)
    for name in ("link", str(outside), "../outside"):
        with pytest.raises(SourceError, match="path"):
            src._attachment({**info, "store_fname": name})
