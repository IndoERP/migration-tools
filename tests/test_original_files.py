import hashlib
import json
import sqlite3

import httpx
import pytest
import yaml

from erp_migrate import original_files as originals
from erp_migrate.cli import dispatch
from erp_migrate.mapping import MigrationError


class Server:
    """Synthetic owner with a small JSON budget and a separate binary route."""

    def __init__(self, row, data):
        self.row = row
        self.data = data
        self.attached = False
        self.drop_ack = False
        self.wrong_action = False
        self.stages = 0
        self.logouts = 0

    def __call__(self, req):
        path = req.url.path
        if path == "/erp/login" and req.method == "GET":
            return httpx.Response(
                200, text='<script id="erp-login">{"csrf":"login-token"}</script>'
            )
        if path == "/erp/login":
            assert b"db=sample" in req.content
            return httpx.Response(
                303, headers={"Set-Cookie": "session_id=test; Path=/"}
            )
        assert "session_id=test" in req.headers["cookie"]
        if path == "/erp":
            return httpx.Response(
                200,
                text='<script id="erp-bootstrap">{"identity":{"internal":true},"csrf":{"logout":"test-csrf"}}</script>',
            )
        if path == "/erp/session/logout":
            self.logouts += 1
            return httpx.Response(303)
        if path.startswith("/erp/content/"):
            assert path == "/erp/content/29" and self.attached
            return httpx.Response(200, content=self.data)
        if path.endswith("/upload"):
            self.stages += 1
            assert req.headers["x-csrf-token"] == "test-csrf"
            assert (
                self.data in req.content
                and "multipart/form-data" in req.headers["content-type"]
            )
            return httpx.Response(
                200, json={"upload_id": "shortlived-marker", "size": len(self.data)}
            )
        assert (
            path.startswith("/erp/json/2/hr.expense.history.receipt/")
            and len(req.content) < 1024
        )
        body = json.loads(req.content)
        assert body.pop("context") == {"allowed_company_ids": [4]}
        if path.endswith("/search_read"):
            assert body["domain"] == [
                ["id", "=", 10],
                ["report_id.company_id", "=", 4],
                ["report_id.source_system", "=", "legacy"],
                ["report_id.source_key", "=", "claim"],
                ["source_key", "=", "receipt"],
            ]
            result = [
                {
                    "id": 10,
                    "size": self.row["size"],
                    "sha256": self.row["sha256"],
                    "content_verified": self.attached,
                    "attachment_id": 29 if self.attached else False,
                }
            ]
        elif path.endswith(("/restore_upload", "/restore_content")):
            assert body["ids"] == [10] and "idempotency-key" in req.headers
            if self.data:
                assert body["upload_id"] == "shortlived-marker"
            else:
                assert body["content"] == ""
            self.attached = True
            if self.drop_ack:
                self.drop_ack = False
                raise httpx.ReadError("synthetic lost reply")
            result = 29
        elif path.endswith("/action_download"):
            result = {
                "url": "/erp/content/30?download=true"
                if self.wrong_action
                else "/erp/content/29?download=true"
            }
        else:
            raise AssertionError(path)
        return httpx.Response(200, json=result)


def setup(tmp_path, monkeypatch, data):
    row = {
        "model": originals.RECEIPT,
        "source_system": "legacy",
        "receipt_key": "receipt",
        "report_key": "claim",
        "owner_id": 10,
        "company": 4,
        "file": "original",
        "size": len(data),
        "sha256": hashlib.sha256(data).hexdigest(),
    }
    (tmp_path / "files").mkdir()
    (tmp_path / "files/original").write_bytes(data)
    (tmp_path / "manifest").write_text(json.dumps(row))
    project = tmp_path / "project.yml"
    project.write_text(
        yaml.safe_dump(
            {
                "source_id": "test",
                "companies": [{"target": 4}],
                "target": {"url": "http://sample.localhost:8123", "database": "sample"},
                "original_files": {
                    "manifest": "manifest",
                    "directory": "files",
                    "login_env": "TEST_LOGIN",
                    "password_env": "TEST_PASSWORD",
                },
            }
        )
    )
    server = Server(row, data)
    monkeypatch.setattr(
        originals,
        "local_client_options",
        lambda origin: {"transport": httpx.MockTransport(server)},
    )
    monkeypatch.setenv("TEST_PASSWORD", "only-in-memory-marker")
    monkeypatch.setenv("TEST_LOGIN", "operator")
    return project, row, server


def test_large_original_recovered_after_lost_ack(tmp_path, monkeypatch):
    project, _, server = setup(tmp_path, monkeypatch, b"large original" * 100_000)
    server.drop_ack = True
    with pytest.raises(MigrationError, match="Resume"):
        dispatch("restore-originals", project, company=4)
    assert server.attached
    handoff = dispatch("status", project, company=4, brief=True)
    assert handoff["phases"] == {"pending": 1} and handoff["blocker"]
    assert handoff["planned"] == 1
    for _ in range(2):
        result = dispatch("restore-originals", project, company=4)
        assert result["verified"] == result["existing"] == 1 and result["bytes"] == len(
            server.data
        )
    assert server.stages == 1 and server.logouts == 3
    assert dispatch("status", project, company=4, brief=True)["phases"] == {"verified": 1}
    state = tmp_path / ".migration-tools/state.sqlite3"
    with sqlite3.connect(state) as conn:
        assert conn.execute("SELECT phase,target_id FROM records").fetchall() == [
            ("verified", 29)
        ]
    for secret in (b"shortlived-marker", b"only-in-memory-marker", b"test-csrf"):
        assert secret not in state.read_bytes()


def test_empty_original(tmp_path, monkeypatch):
    project, _, server = setup(tmp_path, monkeypatch, b"")
    assert dispatch("restore-originals", project)["existing"] == 0
    assert dispatch("restore-originals", project)["existing"] == 1
    assert server.attached and not server.stages


def test_changed_input_and_unauthorized_owner(tmp_path, monkeypatch):
    project, _, server = setup(tmp_path, monkeypatch, b"abc")
    with pytest.raises(MigrationError, match="outside the project"):
        dispatch("restore-originals", project, company=2)
    path = tmp_path / "files/original"
    path.write_bytes(b"xyz")
    with pytest.raises(MigrationError, match="SHA-256"):
        dispatch("restore-originals", project)
    path.write_bytes(b"abc")
    server.row["sha256"] = "0" * 64
    with pytest.raises(MigrationError, match="owner or fingerprint"):
        dispatch("restore-originals", project)
    assert server.stages == 0


def test_refuse_wrong_parent_download_and_wrong_bytes(tmp_path, monkeypatch):
    project, _, server = setup(tmp_path, monkeypatch, b"abc")
    server.attached = True
    server.wrong_action = True
    with pytest.raises(MigrationError, match="download owner"):
        dispatch("restore-originals", project)
    server.wrong_action = False
    server.data = b"xyz"
    with pytest.raises(MigrationError, match="SHA-256"):
        dispatch("restore-originals", project)
    assert server.stages == 0


def test_changed_owner_after_checkpoint_and_symlink_escape(tmp_path, monkeypatch):
    project, row, server = setup(tmp_path, monkeypatch, b"abc")
    dispatch("restore-originals", project)
    row["owner_id"] += 1
    (tmp_path / "manifest").write_text(json.dumps(row))
    with pytest.raises(MigrationError, match="identity or evidence changed"):
        dispatch("restore-originals", project)
    outside = tmp_path / "private"
    outside.write_bytes(b"abc")
    path = tmp_path / "files/original"
    path.unlink()
    path.symlink_to(outside)
    with pytest.raises(MigrationError, match="outside the configured file directory"):
        dispatch("restore-originals", project)
    assert server.stages == 1


def test_duplicate_source_identity_is_reported(tmp_path, monkeypatch):
    project, row, server = setup(tmp_path, monkeypatch, b"abc")
    (tmp_path / "manifest").write_text("\n".join([json.dumps(row)] * 2))
    with pytest.raises(MigrationError, match="Duplicate source key"):
        dispatch("restore-originals", project)
    assert server.stages == 1


@pytest.mark.parametrize("data", [b"", b"original"])
def test_verify_only_never_binds_or_checkpoints(tmp_path, monkeypatch, data):
    project, _, server = setup(tmp_path, monkeypatch, data)
    with pytest.raises(MigrationError, match="verification cannot restore"):
        dispatch("verify-originals", project)
    assert not server.attached and server.stages == 0
    server.attached = True
    assert dispatch("verify-originals", project)["verified"] == 1
    assert not (tmp_path / ".migration-tools").exists()


def test_original_generation_binding_survives_restart(tmp_path, monkeypatch):
    project, _, server = setup(tmp_path, monkeypatch, b"receipt")
    cfg = yaml.safe_load(project.read_text())
    cfg["checkpoint"] = {
        "source_snapshot": "freeze-a",
        "target_generation": "candidate-a",
    }
    project.write_text(yaml.safe_dump(cfg))
    dispatch("restore-originals", project)
    cfg["checkpoint"]["target_generation"] = "live-b"
    project.write_text(yaml.safe_dump(cfg))
    for operation in ("restore-originals", "verify-originals"):
        with pytest.raises(MigrationError, match="target generation changed"):
            dispatch(operation, project)
    assert server.stages == 1
