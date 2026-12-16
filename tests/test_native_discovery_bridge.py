"""Synthetic one-shot processes for the optional Studio discovery bridge."""

import io
import json
import os
import subprocess
import sys
from types import SimpleNamespace

import pytest

from erp_migrate import discovery

_REQUEST = {
    "kind": "rpc",
    "address": "https://erpforall.example.id",
    "user": "reader",
    "database": "demo",
    "secret": "synthetic-password",
    "model": "x.site",
}
_REPLY = {
    "models": ["x.site", "x.area"],
    "modules": ["x_custom"],
    "fields": [
        {
            "type": "char",
            "name": "code",
            "required": True,
            "relation": "",
            "label": "private label",
        }
    ],
    "warnings": ["private label", discovery._MODULE_WARNING],
}


def _invoke(monkeypatch, capsys, request):
    raw = request if isinstance(request, bytes) else json.dumps(request).encode()
    monkeypatch.setattr(sys, "stdin", SimpleNamespace(buffer=io.BytesIO(raw)))
    code = discovery.main()
    captured = capsys.readouterr()
    assert not captured.err
    assert "private label" not in captured.out
    assert _REQUEST["secret"] not in captured.out
    result = json.loads(captured.out)
    assert code == int("error" in result)
    return result


@pytest.fixture
def studio(monkeypatch):
    """Use a real child process and pipes without a GUI or a live server."""
    monkeypatch.setenv("ERP_MIGRATION_STUDIO", sys.executable)
    monkeypatch.setenv("PGHOSTADDR", "unused")
    monkeypatch.setenv("https_proxy", "unused")
    monkeypatch.setenv("OTHER_SECRET", "unused")
    launch = subprocess.Popen

    def configure(program):
        def start(args, **options):
            assert args == [sys.executable, "--discover-stdio"]
            assert options["shell"] is False
            assert options["stderr"] is subprocess.DEVNULL
            assert (
                not {"PGHOSTADDR", "https_proxy", "OTHER_SECRET"}
                & options["env"].keys()
            )
            return launch([sys.executable, "-I", "-c", program], **options)

        monkeypatch.setattr(subprocess, "Popen", start)

    return configure


@pytest.mark.parametrize("kind", ["rpc", "postgres", "backup"])
def test_studio_gets_only_validated_input_on_stdin(kind, studio, monkeypatch, capsys):
    address = {"postgres": "localhost:5432", "backup": "registry.sql"}.get(
        kind, _REQUEST["address"]
    )
    studio(f"""
import json, sys
request = json.load(sys.stdin)
assert request["kind"] == {kind!r}
assert request["address"] == {address!r}
if request["kind"] == "backup":
    assert set(request) == {{"address", "kind", "model"}}
else:
    assert request["secret"] == "synthetic-password"
print("private label", file=sys.stderr)
print({json.dumps(_REPLY)!r})
""")
    result = _invoke(monkeypatch, capsys, dict(_REQUEST, kind=kind, address=address))
    assert result["models"] == ["x.area", "x.site"]
    assert result["warnings"] == [discovery._MODULE_WARNING]
    assert result["modules"] == ["x_custom"]
    assert result["fields"] == [
        {"name": "code", "type": "char", "required": True, "relation": ""}
    ]


@pytest.mark.parametrize(
    "program",
    [
        'print(\'{"error":"private label"}\')',
        'print(\'{"models":[],"models":[]}\')',
        'print(\'{"models":["x.site"]}\')',
        f"print({json.dumps(_REPLY)!r}); raise SystemExit(1)",
        f"print({json.dumps(_REPLY)!r}); print('private label')",
        f"print({json.dumps(dict(_REPLY, models='x.site'))!r})",
        "print(' ' * 4096)",
        "import time; time.sleep(5)",
    ],
)
def test_child_failures_never_retry_or_relay_diagnostics(
    program, studio, monkeypatch, capsys
):
    studio(program)
    monkeypatch.setattr(discovery, "_RESPONSE_LIMIT", 1024)
    monkeypatch.setitem(discovery._TIMEOUT, "rpc", 0.5)
    monkeypatch.setattr(discovery, "_rpc", lambda *args: pytest.fail("retried RPC"))
    assert _invoke(monkeypatch, capsys, _REQUEST) == {"error": discovery._FAILED}


@pytest.mark.parametrize("pin", ["", "relative", "/missing/erp-migration-studio"])
def test_explicit_pin_must_be_an_absolute_executable(pin, monkeypatch, capsys):
    monkeypatch.setenv("ERP_MIGRATION_STUDIO", pin)
    monkeypatch.setattr(discovery, "_rpc", lambda *args: pytest.fail("retried RPC"))
    assert "ERP_MIGRATION_STUDIO" in _invoke(monkeypatch, capsys, _REQUEST)["error"]


def test_reject_unsafe_source_before_starting_studio(studio, monkeypatch, capsys):
    monkeypatch.setattr(subprocess, "Popen", lambda *a, **kw: pytest.fail("spawned"))
    for request in [
        dict(_REQUEST, address="http://remote.invalid"),
        dict(_REQUEST, kind="postgres", address="host=other"),
        dict(_REQUEST, executable=os.devnull),
        b'{"kind":"backup","address":"one","address":"two"}',
        b" " * 65537,
    ]:
        assert set(_invoke(monkeypatch, capsys, request)) == {"error"}
