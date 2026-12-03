import json
from io import BytesIO

import pytest

from erp_migrate.mapping import MigrationError
from erp_migrate.target import Target


class Transport:
    def __init__(self, version):
        self.version = version
        self.calls = []

    def open(self, request, timeout):
        method = request.full_url.rsplit("/erp/json/2/", 1)[1]
        body = json.loads(request.data)
        self.calls.append((method, body))
        result = ([{"latest_version": self.version}] if method.endswith("/search_read")
                  else {"ids": [12], "messages": []})
        return BytesIO(json.dumps(result).encode())


def client(monkeypatch, version, **settings):
    monkeypatch.setenv("TEST_PROJECT_KEY", "example")
    target = Target({"url": "http://localhost:15", "token_env": "TEST_PROJECT_KEY", **settings})
    target.transport = Transport(version)
    return target


def test_opt_in_affects_only_project_loads_and_checks_installed_version_once(monkeypatch):
    target = client(monkeypatch, "1.4.0", preserve_project_stages=True)
    for model in ("project.project", "project.project", "project.task"):
        target.load(3, model, ["name"], [["external.test", "Example"]], "test")
    assert [method for method, _ in target.transport.calls] == [
        "ir.module.module/search_read", "project.project/load", "project.project/load", "project.task/load"]
    for method, body in target.transport.calls:
        assert body["context"]["allowed_company_ids"] == [3]
        assert ("project_skip_default_stages" in body["context"]) == (method == "project.project/load")


def test_ordinary_project_load_keeps_server_defaults(monkeypatch):
    target = client(monkeypatch, "1.2.0")
    target.load(3, "project.project", ["name"], [["external.test", "Example"]], "test")
    assert len(target.transport.calls) == 1
    assert "project_skip_default_stages" not in target.transport.calls[0][1]["context"]


def test_old_or_unreadable_version_refused_before_the_first_write(monkeypatch):
    for bad in ("1.3.9", None):
        target = client(monkeypatch, bad, preserve_project_stages=True)
        with pytest.raises(MigrationError, match="installed Project 1.4"):
            target.load(3, "project.project", ["name"], [["external.test", "Example"]], "test")
        assert [method for method, body in target.transport.calls] == ["ir.module.module/search_read"]
    with pytest.raises(MigrationError, match="boolean"):
        client(monkeypatch, "1.4.0", preserve_project_stages="false")
