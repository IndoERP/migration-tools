"""Exercise the native receipt transport through the legacy checkpoint operator."""

import shutil
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from threading import Thread

import httpx
import pytest
import yaml
from test_original_files import setup

from erp_migrate import original_files
from erp_migrate.mapping import MigrationError


@pytest.fixture
def site(tmp_path, monkeypatch, request):
    binary = shutil.which("erp-migration-connect")
    if not binary:
        pytest.skip("Add the compiled connector to PATH to test the native executable")
    project, row, owner = setup(tmp_path, monkeypatch, request.param)
    monkeypatch.setenv("ERP_MIGRATION_CONNECTOR", str(Path(binary).resolve()))
    monkeypatch.setattr(
        original_files, "browser", lambda *_: pytest.fail("Python transport")
    )
    owner.redirect = False
    owner.change_local = False
    owner.requests = []

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            self.respond()

        def do_POST(self):
            self.respond()

        def log_message(self, *args):
            pass

        def respond(self):
            assert self.headers["Origin"] == origin
            assert self.headers["Host"] == origin.split("//")[1]
            assert self.headers["Sec-Fetch-Site"] == "same-origin"
            owner.requests.append(self.path)
            body = self.rfile.read(int(self.headers.get("Content-Length", "0")))
            if owner.redirect and self.path == "/erp/attachments/upload":
                self.send_response(307)
                self.send_header("Location", "/different")
                self.end_headers()
                return
            req = httpx.Request(
                self.command,
                origin + self.path,
                headers=dict(self.headers),
                content=body,
            )
            try:
                response = owner(req)
            except httpx.ReadError:
                # The server bound the staged upload and lost its acknowledgement.
                self.close_connection = True
                return
            if owner.change_local and self.path.endswith("/search_read"):
                owner.data = b"xyz"
                (project.parent / "files/original").write_bytes(owner.data)
            self.send_response(response.status_code)
            for name, value in response.headers.items():
                self.send_header(name, value)
            self.end_headers()
            self.wfile.write(response.content)

    with HTTPServer(("127.0.0.1", 0), Handler) as server:
        origin = f"http://sample.localhost:{server.server_port}"
        config = yaml.safe_load(project.read_text())
        config["target"]["url"] = origin
        project.write_text(yaml.safe_dump(config))
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield project, row, owner
        finally:
            server.shutdown()
            thread.join()


@pytest.mark.parametrize("site", [b"", b"synthetic" * 120000], indirect=True)
def test_native_verified_download_recovery_and_empty_receipt(site):
    project, row, owner = site
    with pytest.raises(MigrationError):
        original_files.restore(project, verify_only=True)
    assert not (project.parent / ".migration-tools").exists()
    assert not owner.attached and owner.stages == 0
    owner.drop_ack = True
    with pytest.raises(MigrationError):
        original_files.restore(project)
    assert owner.attached and owner.stages == int(bool(owner.data))
    assert owner.logouts == 2
    assert original_files.brief_status(yaml.safe_load(project.read_text()), project, 4)[
        "phases"
    ] == {"pending": 1}
    assert original_files.restore(project)["existing"] == 1
    assert original_files.restore(project, verify_only=True)["verified"] == 1
    assert original_files.restore(project)["bytes"] == row["size"]
    assert owner.stages == int(bool(owner.data))
    assert owner.logouts == 5
    assert original_files.brief_status(yaml.safe_load(project.read_text()), project, 4)[
        "phases"
    ] == {"verified": 1}
    owner.attached = False
    with pytest.raises(MigrationError):
        original_files.restore(project)
    assert not owner.attached
    db = (project.parent / ".migration-tools/state.sqlite3").read_bytes()
    assert not any(
        v in db for v in [b"shortlived-marker", b"test-csrf", b"only-in-memory-marker"]
    )


@pytest.mark.parametrize("site", [b"abc"], indirect=True)
def test_native_original_rejects_redirect_and_changed_download(site):
    project, _, owner = site
    owner.redirect = True
    with pytest.raises(MigrationError):
        original_files.restore(project)
    assert "/different" not in owner.requests
    assert owner.requests.count("/erp/attachments/upload") == 1 and owner.logouts == 1
    owner.redirect = False
    owner.attached = True
    owner.wrong_action = True
    with pytest.raises(MigrationError):
        original_files.restore(project)
    assert not any("/erp/content/" in path for path in owner.requests)
    owner.wrong_action = False
    owner.data = b"xyz"
    with pytest.raises(MigrationError):
        original_files.restore(project, verify_only=True)
    assert owner.logouts == 3 and owner.stages == 0
    (project.parent / "files/original").write_bytes(b"xyz")
    with pytest.raises(MigrationError):
        original_files.restore(project)
    assert owner.logouts == 3 and owner.stages == 0


@pytest.mark.parametrize("site", [b"abc"], indirect=True)
def test_native_never_binds_data_changed_during_transfer(site):
    project, _, owner = site
    owner.change_local = True
    with pytest.raises(MigrationError):
        original_files.restore(project)
    assert not owner.attached and owner.logouts == 1
    assert all(not path.endswith("/restore_upload") for path in owner.requests)
