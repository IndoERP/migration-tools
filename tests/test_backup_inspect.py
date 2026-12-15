"""Synthetic backup metadata inspection, with no restore or database connection."""

import io
import json
import shutil
import zipfile

import pytest

from erp_migrate import backup_inspect as backup
from erp_migrate.mapping import MigrationError

SQL = rb"""-- PostgreSQL database dump
\restrict key
COPY public.business (note) FROM stdin;
COPY ir_model (model) FROM stdin;
private-record
\.
COPY public.ir_model (id, model, transient, name) FROM stdin;
1	res.partner	f	private-description
2	x_example.site	f	private-description
3	example.wizard	t	private-description
\.
COPY "public"."ir_model_fields" ("name", model, ttype, "required", relation, help) FROM stdin;
partner_id	x_example.site	many2one	f	res.partner	private-description
name	res.partner	char	t	\N	private-description
name	x_example.site	char	t	\N	private-description
\.
COPY ir_module_module (state, name, summary) FROM stdin;
installed	base	private-description
uninstalled	unused	private-description
to install	pending	private-description
to upgrade	upgrading	private-description
installed	x_example	private-description
\.
\unrestrict key
"""


def _dump(tmp_path, content=SQL):
    path = tmp_path / "private-file.sql"
    path.write_bytes(content)
    return path


def test_inventory_and_one_custom_model(tmp_path):
    path = _dump(tmp_path, SQL.replace(b"\n", b"\r\n"))
    inventory = backup.inspect_backup(path)
    assert inventory["modules"] == ["base", "x_example"]
    assert inventory["models"] == ["res.partner", "x_example.site"]
    assert inventory["fields"] == []
    assert backup._PENDING in inventory["warnings"]
    details = backup.inspect_backup(path, "x_example.site")
    assert details["fields"] == [
        {"name": "name", "type": "char", "required": True, "relation": ""},
        {
            "name": "partner_id",
            "type": "many2one",
            "required": False,
            "relation": "res.partner",
        },
    ]
    assert "private" not in json.dumps(details)
    for unknown in ("example.wizard", "missing", "private-name", "private.data/"):
        with pytest.raises(MigrationError) as exc:
            backup.inspect_backup(path, unknown)
        assert "private" not in str(exc.value)


def test_zip_reads_only_dump_member(tmp_path, monkeypatch):
    path = tmp_path / "backup.zip"
    with zipfile.ZipFile(path, "w", compression=zipfile.ZIP_DEFLATED) as archive:
        archive.writestr("dump.sql", SQL)
        archive.writestr("filestore/private", "private-record")
        archive.writestr("../private", "private-record")
    original = zipfile.ZipFile.open
    opened = []

    def monitor(self, member, *args, **kwargs):
        opened.append(member.filename)
        return original(self, member, *args, **kwargs)

    monkeypatch.setattr(zipfile.ZipFile, "open", monitor)
    info = backup.inspect_backup(path, "res.partner")
    assert opened == ["dump.sql"]
    assert info["fields"] == [
        {"name": "name", "type": "char", "required": True, "relation": ""}
    ]
    assert list(tmp_path.iterdir()) == [path]


@pytest.mark.parametrize("mode", ["missing", "duplicate", "ratio", "damaged"])
def test_rejects_invalid_zip(tmp_path, mode):
    path = tmp_path / "private-archive.zip"
    with zipfile.ZipFile(path, "w", compression=zipfile.ZIP_DEFLATED) as archive:
        if mode == "missing":
            archive.writestr("other/dump.sql", SQL)
        elif mode == "ratio":
            archive.writestr("dump.sql", SQL + b" " * 2_000_000)
        else:
            archive.writestr("dump.sql", SQL)
            if mode == "duplicate":
                with pytest.warns(UserWarning):
                    archive.writestr("dump.sql", SQL)
    if mode == "damaged":
        path.write_bytes(path.read_bytes()[:-32])
    with pytest.raises(MigrationError) as exc:
        backup.inspect_backup(path)
    assert "private" not in str(exc.value)


@pytest.mark.parametrize(
    "bad",
    [
        b"",
        SQL.split(b"COPY ir_module_module")[0],
        SQL.split(b"to upgrade")[0],
        SQL + SQL,
        SQL.replace(b"key\nCOPY public.business", b"other\nCOPY public.business"),
        SQL.split(b"\\unrestrict")[0],
        SQL.replace(b'"public"."ir_model_fields"', b'"public.ir_model_fields"'),
        SQL.replace(b'"required"', b'"required'),
        SQL.replace(b"\tchar\tt", b"\tchar\t?"),
        SQL.replace(b"name\tres.partner", b"private-text\tres.partner"),
        SQL.replace(b"name\tres.partner", b"name\tname\tres.partner"),
        SQL.replace(b"model, ttype", b"model, model"),
        SQL.replace(b"base\t", b"private-module\t"),
        SQL + b"\\i private-file\n",
        SQL + b"\\! private-command\n",
        SQL + b"COPY private FROM PROGRAM 'private-command';\n",
    ],
)
def test_rejects_incomplete_or_unsafe_metadata_without_echoing_input(tmp_path, bad):
    with pytest.raises(MigrationError) as exc:
        backup.inspect_backup(_dump(tmp_path, bad), "res.partner")
    assert "private" not in str(exc.value)


def test_bounds_memory_and_skips_large_business_fields(tmp_path, monkeypatch):
    monkeypatch.setattr(backup, "_MAX_LINE", 256)
    large = SQL.replace(b"private-record", b"x" * 10000)
    assert backup.inspect_backup(_dump(tmp_path, large))["models"]
    monkeypatch.setattr(backup, "_MAX_NAMES", 1)
    with pytest.raises(MigrationError):
        backup.inspect_backup(_dump(tmp_path, large))


def test_custom_archive_passes_only_table_data_flags_and_stdout(tmp_path, monkeypatch):
    path = _dump(tmp_path, b"PGDMPsynthetic")

    class Reader:
        def __init__(self, command, **options):
            assert command[:9] == [
                "pg_restore",
                "-Fc",
                "-a",
                "-O",
                "-x",
                "-n",
                "public",
                "-f",
                "-",
            ]
            assert command[9:] == [
                "-t",
                "ir_model",
                "-t",
                "ir_model_fields",
                "-t",
                "ir_module_module",
            ]
            assert options["stdin"].read() == b"PGDMPsynthetic"
            assert options["stdout"] == backup.subprocess.PIPE
            assert options["stderr"] == backup.subprocess.DEVNULL
            assert options["env"] == {"LC_ALL": "C"}
            self.stdout = io.BytesIO(SQL)

        def __enter__(self):
            return self

        def __exit__(self, *_):
            self.stdout.close()

        def poll(self):
            return 0

        kill = wait = poll

    monkeypatch.setattr(shutil, "which", lambda name: name)
    monkeypatch.setattr(backup.subprocess, "Popen", Reader)
    assert backup.inspect_backup(path)["modules"] == ["base", "x_example"]
    monkeypatch.setattr(Reader, "wait", lambda self: 1)
    with pytest.raises(MigrationError, match="pg_restore"):
        backup.inspect_backup(path)


@pytest.mark.skipif(not shutil.which("pg_restore"), reason="requires pg_restore")
def test_broken_custom_archive_has_no_external_diagnostics(tmp_path, capfd):
    with pytest.raises(MigrationError) as exc:
        backup.inspect_backup(_dump(tmp_path, b"PGDMPprivate-broken-header"))
    assert "private" not in str(exc.value)
    assert capfd.readouterr() == ("", "")


def test_missing_tool_and_invalid_path(tmp_path, monkeypatch):
    monkeypatch.setattr(shutil, "which", lambda _: None)
    with pytest.raises(MigrationError, match="Install pg_restore"):
        backup.inspect_backup(_dump(tmp_path, b"PGDMP"))
    with pytest.raises(MigrationError):
        backup.inspect_backup(tmp_path)
