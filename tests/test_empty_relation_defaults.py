import json

import pytest

from erp_migrate.mapping import MigrationError
from erp_migrate.target import Target

from test_target import Transport


def client(monkeypatch, config):
    monkeypatch.setenv("RELATION_TEST_KEY", "synthetic")
    return Target({"url": "http://localhost:12", "token_env": "RELATION_TEST_KEY",
                   "empty_relation_defaults": config})


def test_mixed_batch_keeps_explicit_relation_and_company(monkeypatch):
    target = client(monkeypatch, {"project.task": ["partner_id"]})
    target.transport = Transport([{"partner_id": {"type": "many2one"}}, {"ids": [1, 2], "messages": []}])
    rows = [["__import__.a", ""], ["__import__.b", "25"]]
    target.load(4, "project.task", ["partner_id/.id"], rows, "test")
    body = json.loads(target.transport.requests[-1].data)
    assert body["data"] == rows
    assert body["context"] == {"allowed_company_ids": [4], "active_test": False, "default_partner_id": False}


@pytest.mark.parametrize("model,fields,cell", [
    ("project.project", ["partner_id/.id"], ""),
    ("project.task", ["name"], "Work"),
    ("project.task", ["partner_id/id"], "import.known"),
])
def test_unrelated_or_populated_fields_use_normal_defaults(monkeypatch, model, fields, cell):
    target = client(monkeypatch, {"project.task": ["partner_id"]})
    target.transport = Transport([{"ids": [1], "messages": []}])
    target.load(4, model, fields, [["__import__.a", cell]], "test")
    assert "default_partner_id" not in json.loads(target.transport.requests[0].data)["context"]


def test_refuse_unknown_type_or_nested_creation_before_writing(monkeypatch):
    target = client(monkeypatch, {"project.task": ["name"]})
    target.transport = Transport([{"name": {"type": "char"}}])
    with pytest.raises(MigrationError, match="many2one"):
        target.load(4, "project.task", ["name"], [["__import__.a", ""]], "test")
    with pytest.raises(MigrationError, match="flat"):
        target.load(4, "project.task", ["name", "children/name"], [["__import__.a", "", "Work"]], "test")
    assert len(target.transport.requests) == 1


@pytest.mark.parametrize("config", [False, {"task": "name"}, {"task": ["bad/name"]}])
def test_invalid_config_is_rejected(monkeypatch, config):
    with pytest.raises(MigrationError):
        client(monkeypatch, config)
