"""Exercise the public entry point against an isolated, stateful ERP contract double."""

import base64

import pytest
import yaml

from erp_migrate import business, engine
from erp_migrate.mapping import MigrationError
from erp_migrate.target import RequestTooLarge


class Source:
    def __init__(self):
        self.tables = {
            "partner": [
                {"id": 1, "company": False, "title": " Global "},
                {"id": 2, "company": "B", "title": "Beta"},
            ],
            "invoice": [
                {
                    "id": "V",
                    "company": "B",
                    "partner": 1,
                    "amount": "12.00",
                    "date": "2025-12-01",
                }
            ],
            "attachment": [
                {
                    "id": 1,
                    "company": "A",
                    "filename": "original.pdf",
                    "datas": base64.b64encode(b"%PDF").decode(),
                }
            ],
        }

    def discover(self, entity):
        return {key: {"type": "string"} for key in self.tables[entity][0]}

    def rows(self, entity, fields):
        for row in self.tables[entity]:
            yield {f: row[f] for f in fields}


class Server:
    fields_by_model = {  # noqa: RUF012 -- fixture registry is read-only
        "res.partner": {
            "name": {"type": "char"},
            "company_id": {"type": "many2one", "relation": "res.company"},
        },
        "test.invoice": {
            "amount": {"type": "float"},
            "partner_id": {"type": "many2one", "relation": "res.partner"},
            "company_id": {"type": "many2one", "relation": "res.company"},
        },
    }

    def __init__(self):
        self.rows = {}
        self.external = {}
        self.loads = []
        self.disconnect = None

    def fields(self, company, model):
        return self.fields_by_model[model]

    def rights(self, company, model):
        pass

    def ids(self, company, model, names):
        return {
            key: self.external[(model, key)]
            for key in names
            if (model, key) in self.external
        }

    def records(self, company, model, ids, fields):
        if model == "res.company":
            return {i: {"id": i} for i in ids}
        return {i: {f: self.rows[(model, i)][f] for f in ["id", *fields]} for i in ids}

    def load(self, company, model, columns, rows, key):
        self.loads.append((model, tuple(rows[0]), str(key)))
        if self.disconnect == "before":
            self.disconnect = None
            raise MigrationError("Disconnected before commit")
        ids = []
        for xid, *values in rows:
            rid = self.external.setdefault((model, xid), len(self.external) + 100)
            record = {"id": rid}
            for col, value in zip(columns, values, strict=True):
                name, _, suffix = col.partition("/")
                if suffix:
                    if suffix == "id":
                        value = (
                            self.external[
                                (self.fields_by_model[model][name]["relation"], value)
                            ]
                            if value
                            else False
                        )
                    else:
                        value = int(value) if value else False
                record[name] = value
            self.rows[(model, rid)] = record
            ids.append(rid)
        if self.disconnect == "after":
            self.disconnect = None
            raise MigrationError("Disconnected after commit")
        return ids, 0


@pytest.fixture
def project(tmp_path, monkeypatch):
    path = tmp_path / "migration.yaml"
    cfg = {
        "version": 1,
        "source": {"type": "file"},
        "source_id": "demo",
        "target": {"url": "https://fixture.invalid", "token_env": "TEST_ERP_KEY"},
        "companies": [
            {"source": "A", "target": 1, "cutoff": "2025-12-31", "mode": "opening"},
            {"source": "B", "target": 2, "cutoff": "2025-12-31", "mode": "native"},
        ],
        "entities": {
            "contacts": {
                "source": "partner",
                "key": "id",
                "model": "res.partner",
                "scope": "mixed",
                "company_field": "company",
                "conflict": "update",
                "fields": {"name": {"source": "title", "transform": "strip"}},
            },
            "invoices": {
                "source": "invoice",
                "model": "test.invoice",
                "key": "id",
                "company_field": "company",
                "date_field": "date",
                "fields": {
                    "amount": {"source": "amount", "transform": "decimal"},
                    "partner_id/id": {"source": "partner", "ref": "contacts"},
                },
                "checks": {"sum": ["amount"]},
            },
            "documents": {
                "source": "attachment",
                "key": "id",
                "company_field": "company",
                "disposition": "archive",
                "fields": {"filename": "filename"},
                "blobs": ["datas"],
            },
        },
    }
    path.write_text(yaml.safe_dump(cfg))
    source, server = Source(), Server()
    monkeypatch.setattr(engine, "open_source", lambda *a: source)
    monkeypatch.setattr(engine, "Target", lambda *a: server)
    monkeypatch.setattr(business, "stock", lambda *a: {}, raising=False)
    return path, cfg, source, server


def test_odoo_contact_declarations_survive_load_and_replay(project):
    path, cfg, source, server = project
    cfg["extends"] = "builtin:odoo-contacts"
    cfg["entities"] = {}
    cfg["companies"] = cfg["companies"][:1]
    path.write_text(yaml.safe_dump(cfg))
    source.tables["res.partner"] = [
        {"id": key, "company_id": "A", "name": f"Party {key}", "type": "contact",
         "ref": "", "email": "", "phone": "", "active": True, "company_type": kind,
         "parent_id": parent, "vat": tax}
        for key, kind, parent, tax in (
            (1, "company", False, False), (2, "company", False, "SYN-2"),
            (3, "person", False, "SYN-3"), (4, "person", 1, False),
            (5, "company", 1, False),
        )
    ]
    meta = dict(server.fields_by_model["res.partner"])
    meta.update({key: {"type": "char"} for key in ("type", "ref", "email", "phone")})
    meta.update(active={"type": "boolean"}, is_company={"type": "boolean", "readonly": True})
    server.fields_by_model = {"res.partner": meta}
    with pytest.raises(MigrationError, match=r"is_company:.*readonly"):
        engine.run("apply", path)
    assert not server.loads
    meta["is_company"]["readonly"] = False
    engine.run("apply", path)
    assert {r["name"]: r["is_company"] for r in server.rows.values()} == {
        "Party 1": "true", "Party 2": "true", "Party 3": "false",
        "Party 4": "false", "Party 5": "true",
    }
    calls = len(server.loads)
    engine.run("resume", path)
    engine.run("reconcile", path)
    assert len(server.loads) == calls


def test_two_companies_restart_actual_target_and_archive(project, tmp_path):
    path, _, _source, server = project
    assert engine.run("dry-run", path)["entities"]["2/invoices"]["to_load"] == 1
    assert not server.loads
    engine.run("apply", path)
    assert len(server.loads) == 3
    assert sorted(
        (r["name"], r["company_id"])
        for (m, i), r in server.rows.items()
        if m == "res.partner"
    ) == [("Beta", 2), ("Global", False)]
    engine.run("resume", path)
    assert len(server.loads) == 3
    result = engine.run("reconcile", path)
    assert result["entities"]["2/invoices"]["sums"]["amount"] == {
        "source": "12.00",
        "target": "12.00",
    }
    xid = engine.run("archive search", path, company=1, query="original.pdf")["result"][
        0
    ]["xid"]
    assert not engine.run("archive search", path, company=2, query="original.pdf")[
        "result"
    ]
    with pytest.raises(MigrationError, match="not found"):
        engine.run("archive read", path, company=2, xid=xid)
    output = tmp_path / "restored.pdf"
    engine.run("archive blob", path, company=1, xid=xid, field="datas", output=output)
    assert output.read_bytes() == b"%PDF"
    assert output.stat().st_mode & 0o077 == 0
    rid = next(rid for (model, rid) in server.rows if model == "test.invoice")
    server.rows[("test.invoice", rid)]["amount"] = "13"
    with pytest.raises(MigrationError, match="amount"):
        engine.run("reconcile", path)


def test_oversized_flat_batches_verify_each_part_and_resume(project, monkeypatch):
    path, _, source, server = project
    source.tables["partner"] = [
        {"id": i, "company": "B", "title": f"Example {i}"} for i in range(1, 9)
    ]
    load = server.load
    stop_once = True
    keys = {}

    def limited(company, model, columns, rows, key):
        nonlocal stop_once
        if model == "res.partner":
            if len(rows) > 2:
                raise RequestTooLarge("HTTP 413")
            label = tuple(row[0] for row in rows)
            if label in keys:
                assert keys[label] == key
            keys[label] = key
            if len(server.rows) >= 2 and stop_once:
                stop_once = False
                raise MigrationError("Disconnected")
        return load(company, model, columns, rows, key)

    monkeypatch.setattr(server, "load", limited)
    with pytest.raises(MigrationError, match="Disconnected"):
        engine.run("apply", path, company=2)
    assert len(server.rows) == 2
    engine.run("resume", path, company=2)
    assert (
        engine.run("reconcile", path, company=2)["entities"]["2/contacts"]["matched"]
        == 8
    )
    assert len([r for (m, _), r in server.rows.items() if m == "res.partner"]) == 8


def test_oversized_single_record_stops_with_its_identity(project, monkeypatch):
    path, _, source, server = project
    load = server.load

    def limited(*_args):
        raise RequestTooLarge("HTTP 413")

    monkeypatch.setattr(server, "load", limited)
    with pytest.raises(MigrationError, match="res.partner .*one source record.*413"):
        engine.run("apply", path, company=1)
    assert not server.rows
    source.tables["partner"][0]["title"] = "Shorter"
    monkeypatch.setattr(server, "load", load)
    engine.run("resume", path, company=1)
    assert next(iter(server.rows.values()))["name"] == "Shorter"


def test_size_refusal_does_not_clear_an_earlier_uncertain_write(project, monkeypatch):
    path, _, source, server = project
    load = server.load
    original = source.tables["partner"][0]["title"]
    server.disconnect = "before"
    with pytest.raises(MigrationError, match="Disconnected"):
        engine.run("apply", path, company=1)

    def limited(*_args):
        raise RequestTooLarge("HTTP 413")

    monkeypatch.setattr(server, "load", limited)
    with pytest.raises(MigrationError, match="413"):
        engine.run("resume", path, company=1)
    source.tables["partner"][0]["title"] = "Changed after uncertain response"
    with pytest.raises(
        MigrationError, match="source changed during an unconfirmed write"
    ):
        engine.run("resume", path, company=1)
    source.tables["partner"][0]["title"] = original
    monkeypatch.setattr(server, "load", load)
    engine.run("resume", path, company=1)
    assert server.loads[0] == server.loads[1]


@pytest.mark.parametrize("when", ["before", "after"])
def test_uncertain_initial_commit(project, when):
    path, _, _, server = project
    server.disconnect = when
    with pytest.raises(MigrationError, match="Disconnected"):
        engine.run("apply", path)
    engine.run("resume", path)
    engine.run("reconcile", path)
    if when == "before":
        assert server.loads[0] == server.loads[1]
    else:
        assert len(server.loads) == 3


def test_update_retries_without_overwriting_drift(project):
    path, _, source, server = project
    engine.run("apply", path)
    source.tables["partner"][1]["title"] = "Beta updated"
    server.disconnect = "before"
    with pytest.raises(MigrationError, match="before commit"):
        engine.run("apply", path)
    engine.run("resume", path)
    engine.run("reconcile", path)
    record = next(
        r
        for (m, i), r in server.rows.items()
        if m == "res.partner" and r["name"] == "Beta updated"
    )
    record["name"] = "Manual change"
    source.tables["partner"][1]["title"] = "Another change"
    with pytest.raises(MigrationError, match="target changed"):
        engine.run("apply", path)
    assert record["name"] == "Manual change"


def test_invalid_reference_fails_before_first_write(project):
    path, _, source, server = project
    source.tables["invoice"][0]["partner"] = 999
    with pytest.raises(MigrationError, match="Missing or ambiguous source record"):
        engine.run("apply", path)
    assert not server.loads


@pytest.mark.parametrize("operation", ["dry-run", "apply"])
@pytest.mark.parametrize("case", ["archived", "wrong_model", "dangling"])
def test_preflight_requires_a_live_relation_of_the_right_model(project, operation, case):
    path, cfg, _, target = project
    if case == "archived":
        cfg["entities"]["contacts"]["disposition"] = "archive"
    elif case == "wrong_model":
        cfg["entities"]["contacts"]["model"] = "test.contact"
        target.fields_by_model = {
            **target.fields_by_model,
            "test.contact": target.fields_by_model["res.partner"],
        }
    else:
        cfg["entities"]["invoices"]["fields"]["partner_id/id"] = {"const": "example.old_contact"}
        target.external["res.partner", "example.old_contact"] = 99
        read = target.records

        def records(company, model, ids, fields):
            if model == "res.partner" and 99 in ids:
                raise MigrationError("Missing or inaccessible target record on res.partner")
            return read(company, model, ids, fields)

        target.records = records
    path.write_text(yaml.safe_dump(cfg))
    with pytest.raises(MigrationError, match="referenced external IDs|inaccessible target record"):
        engine.run(operation, path)
    assert not target.loads


@pytest.mark.parametrize("operation", ["dry-run", "apply", "reconcile"])
def test_two_source_contacts_cannot_claim_one_native_record_across_batches(project, operation):
    path, cfg, source, target = project
    cfg["batch_size"] = 1
    cfg["entities"] = {"contacts": cfg["entities"]["contacts"]}
    path.write_text(yaml.safe_dump(cfg))
    source.tables["partner"] = [
        {"id": n, "company": "B", "title": "Identical name"} for n in (2, 3)
    ]
    target.rows["res.partner", 9] = {"id": 9, "name": "Identical name", "company_id": 2}
    for n in (2, 3):
        xid = engine.external_id(cfg["source_id"], "B", "contacts", [n])
        target.external["res.partner", xid] = 9
    with pytest.raises(MigrationError, match="multiple source keys"):
        engine.run(operation, path, company=2)
    assert not target.loads


def test_duplicate_and_drifted_schema(project):
    path, _, source, server = project
    source.tables["partner"].append(source.tables["partner"][0])
    with pytest.raises(MigrationError, match="Duplicate source key"):
        engine.run("apply", path)
    source.tables["partner"].pop()
    del source.tables["partner"][0]["title"]
    with pytest.raises(MigrationError, match="missing source fields"):
        engine.run("apply", path)
    assert not server.loads


def test_history_evidence_immutable(project):
    path, _, source, _server = project
    engine.run("apply", path)
    source.tables["attachment"][0]["datas"] = base64.b64encode(b"changed").decode()
    with pytest.raises(MigrationError, match="differs"):
        engine.run("apply", path)


def test_kit_metadata_ownership_and_custom_gap(project, tmp_path):
    import json

    path, _, source, _ = project
    source.tables["partner"][0]["x_studio_number"] = "sample"
    graph = tmp_path / "graph.json"
    graph.write_text(
        json.dumps(
            {
                "format": "addon-graph/1",
                "nodes": [
                    {
                        "kind": "field",
                        "name": "res.partner.name",
                        "file": "addons/base/partner.rs",
                        "line": 77,
                    }
                ],
                "edges": [
                    {
                        "from": "addon:base",
                        "to": "model:res.partner",
                        "kind": "defines",
                        "file": "base.rs",
                        "line": 8,
                    }
                ],
                "not_understood": [],
            }
        )
    )
    mapped = engine.run("map", path, kit_graph=graph)["entities"]["1/contacts"]
    assert mapped["studio_fields"] == ["x_studio_number"]
    assert mapped["kit"]["owners"][0]["addon"] == "base"
    assert mapped["kit"]["fields"]["name"] == {
        "file": "addons/base/partner.rs",
        "line": 77,
        "visible_on_target": True,
    }


def test_discovery_respects_each_company_source_context(project):
    path, _, source, _ = project

    class Company:
        def __init__(self, label):
            self.label = label

        def discover(self, name):
            return {**source.discover(name), "visible_" + self.label: {"type": "char"}}

    source.for_company = Company
    result = engine.run("discover", path)["entities"]
    assert "visible_A" in result["1/contacts"]["fields"]
    assert "visible_B" not in result["1/contacts"]["fields"]
    assert "visible_B" in result["2/contacts"]["fields"]


def test_missing_source_attachment_reports_actionable_error(project):
    from erp_migrate.sources import SourceError

    path, _, source, server = project

    def missing(entity, fields):
        raise SourceError("Expected file absent from restored filestore")

    source.rows = missing
    with pytest.raises(ValueError, match="restored filestore"):
        engine.run("apply", path)
    assert not server.loads


def test_company_specific_shared_data_is_rejected(project):
    path, _, source, server = project

    class Scoped(Source):
        def __init__(self, label):
            self.tables = {
                k: [dict(row) for row in v] for k, v in source.tables.items()
            }
            self.tables["partner"][0]["title"] = "Shared " + label

    source.for_company = Scoped
    with pytest.raises(MigrationError, match="divergent company values"):
        engine.run("apply", path)
    assert not server.loads


def test_archive_find_by_actual_destination_id_and_company(project):
    path, cfg, source, server = project
    source.tables["attachment"][0].update(model="partner", owner=1)
    cfg["entities"]["documents"]["fields"].update(
        document_model="model", document_id="owner"
    )
    cfg["entities"]["contact_evidence"] = {
        "source": "partner",
        "key": "id",
        "company_field": "company",
        "scope": "mixed",
        "disposition": "archive",
        "fields": {"label": "title"},
    }
    path.write_text(yaml.safe_dump(cfg))
    engine.run("apply", path)
    employee_id = next(
        r["id"]
        for (m, i), r in server.rows.items()
        if m == "res.partner" and r["name"] == "Global"
    )
    query = f"target:res.partner/{employee_id}"
    found = engine.run("archive search", path, company=1, query=query)["result"]
    assert {r["entity"] for r in found} == {"documents", "contact_evidence"}
    assert all(
        r["target"] == {"model": "res.partner", "id": employee_id} for r in found
    )
    assert {
        r["entity"]
        for r in engine.run("archive search", path, company=2, query=query)["result"]
    } == {"contact_evidence"}
    with pytest.raises(MigrationError, match="positive record ID"):
        engine.run("archive search", path, company=1, query="target:bad key")


@pytest.mark.parametrize(
    "operation",
    [
        "status",
        "archive search",
        "archive read",
        "archive blob",
        "dry-run",
        "reconcile",
    ],
)
def test_existing_company_binding_is_checked_before_read(project, operation):
    path, cfg, _, _ = project
    engine.run("apply", path)
    xid = engine.run("archive search", path, company=1, query="original.pdf")["result"][
        0
    ]["xid"]
    cfg["companies"][0]["source"] = "reassigned"
    path.write_text(yaml.safe_dump(cfg))
    with pytest.raises(
        MigrationError, match="Company source, cutover mode or cutoff changed"
    ):
        engine.run(operation, path, company=1, xid=xid, field="datas")


def test_readonly_operation_does_not_bind_an_unused_company(project):
    path, cfg, _, _ = project
    assert not engine.run("archive search", path, company=1)["result"]
    cfg["companies"][0]["cutoff"] = "2026-01-01"
    path.write_text(yaml.safe_dump(cfg))
    engine.run("apply", path, company=1)
    assert engine.run("archive search", path, company=1)["result"]


def test_offline_brief_and_frozen_resume(project, monkeypatch):
    path, cfg, source, server = project
    cfg["checkpoint"] = {"source_snapshot": "freeze-1", "target_generation": "test-1"}
    path.write_text(yaml.safe_dump(cfg))
    with monkeypatch.context() as offline:
        offline.setattr(engine, "open_source", lambda *_: pytest.fail("opened source"))
        offline.setattr(engine, "Target", lambda *_: pytest.fail("opened target"))
        assert engine.run("status", path, brief=True)["planned"] is None
    assert not (
        path.parent / cfg.get("state_path", ".migration-tools/state.sqlite3")
    ).exists()
    engine.run("apply", path, company=2)
    brief = engine.run("status", path, brief=True, company=2)
    assert (
        brief["target_generation"] == "test-1"
        and brief["planned"] > 0
        and brief["last_run_at"]
    )
    source.tables["partner"].append(
        {"id": 123, "company": "B", "title": "Another source"}
    )
    loads = len(server.loads)
    with pytest.raises(MigrationError, match="snapshot or target generation changed"):
        engine.run("resume", path, company=2)
    assert len(server.loads) == loads


def test_legacy_checkpoint_has_unknown_generation(project):
    path, cfg, _, _ = project
    engine.run("apply", path, company=1)
    import sqlite3

    with sqlite3.connect(
        path.parent / cfg.get("state_path", ".migration-tools/state.sqlite3")
    ) as db:
        db.execute("drop table run_evidence")
    brief = engine.run("status", path, brief=True, company=1)
    assert (
        brief["phases"]
        and brief["last_run_at"] is None
        and brief["target_generation"] is None
    )
    cfg["checkpoint"] = {"source_snapshot": "new", "target_generation": "test"}
    path.write_text(yaml.safe_dump(cfg))
    with pytest.raises(MigrationError, match="Legacy receipts"):
        engine.run("resume", path, company=1)


def test_reconcile_reuses_batch_ids_without_a_prior_receipt(project, monkeypatch):
    path, cfg, source, server = project
    source.tables["invoice"] = [
        dict(source.tables["invoice"][0], id=str(i)) for i in range(12)
    ]
    engine.run("apply", path, company=2)
    cfg["state_path"] = "fresh.sqlite"
    path.write_text(yaml.safe_dump(cfg))
    lookup = server.ids
    invoice_batches = []

    def count(company, model, ids):
        if model == "test.invoice" and ids != [
            "__import__.migration_tools_access_probe"
        ]:
            invoice_batches.append(len(ids))
        return lookup(company, model, ids)

    monkeypatch.setattr(server, "ids", count)
    result = engine.run("reconcile", path, company=2)
    assert result["entities"]["2/invoices"]["sums"]["amount"]["target"] == "144.00"
    assert invoice_batches == [12]


@pytest.mark.anyio
async def test_status_brief_cli_mcp_parity(project, capsys):
    import json

    from erp_migrate import cli
    from erp_migrate.mcp_server import make_server

    path, _, _, _ = project
    assert cli.main(["-p", str(path), "--company", "2", "status", "--brief"]) == 0
    expected = json.loads(capsys.readouterr().out)
    (message,) = await make_server(path, 2).call_tool("status_brief", {})
    structured = json.loads(message.text)
    assert structured == expected and structured["companies"] == 1


def test_receipt_group_is_atomic_persistent_and_preserves_known_target_ids(tmp_path):
    import sqlite3

    from erp_migrate.state import State

    file = tmp_path / "receipts.sqlite3"
    ledger = State(file, "fixture")
    row = {
        "company": 1,
        "xid": "first",
        "entity": "fixture",
        "source_key": "1",
        "checksum": "a",
        "payload": "{}",
    }
    second = {**row, "xid": "second"}
    ledger.note_many([(row, 21), (second, 22)], "loaded")
    with pytest.raises(sqlite3.IntegrityError):
        ledger.note_many([(row, None), ({**second, "checksum": None}, None)], "pending")
    ledger.close()
    ledger = State(file, "fixture")
    assert ledger.previous(1, "first")["phase"] == "loaded"
    ledger.note_many([(row, None), (second, None)], "pending")
    for item, target in [(row, 21), (second, 22)]:
        saved = ledger.previous(1, item["xid"])
        assert (saved["phase"], saved["target_id"], saved["snapshot"]) == (
            "pending",
            target,
            "{}",
        )
    ledger.close()
