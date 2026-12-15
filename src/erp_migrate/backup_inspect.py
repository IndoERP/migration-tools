"""Inspect technical Odoo identifiers in a local pg_dump without running SQL."""

from __future__ import annotations

import io
import re
import shutil
import struct
import subprocess
import threading
import zipfile
import zlib
from contextlib import contextmanager
from pathlib import Path

from .mapping import MigrationError

_TABLES = {
    b"ir_model": {b"model"},
    b"ir_model_fields": {b"model", b"name", b"ttype"},
    b"ir_module_module": {b"name", b"state"},
}
_COPY = re.compile(
    rb'COPY\s+(?:(?:"public"|public)\.)?("?)(ir_model|ir_model_fields|ir_module_module)\1'
    rb"\s+\(([^()]+)\)\s+FROM stdin;"
)
_IDENT = re.compile(rb"[a-zA-Z_][a-zA-Z_0-9]*")
_MAX_LINE = 1 << 20
_MAX_SQL = 512 << 30
_MAX_METADATA = 1 << 30
_MAX_NAMES = 50_000
_INVALID = "Incomplete or unsupported Odoo metadata. Provide a PostgreSQL COPY dump."
_WARNING = (
    "Backup metadata only. Verify installed fields and permissions on the target."
)
_PENDING = "Some modules have pending installation changes."


def _name(raw: bytes, dotted=False) -> str:
    if len(raw) > 128 or not all(
        _IDENT.fullmatch(part) for part in (raw.split(b".") if dotted else [raw])
    ):
        raise MigrationError("Expected a technical identifier in backup metadata.")
    return raw.decode("ascii")


def _boolean(raw):
    if raw not in (b"f", b"t", b"\\N"):
        raise MigrationError(_INVALID)
    return raw == b"t"


class _ZipReader(io.BufferedReader):
    """Cap the central directory read before zipfile allocates its entry list."""

    def read(self, size=-1):
        if size > 32 << 20:
            raise MigrationError(
                "Archive index too large. Provide dump.sql separately."
            )
        return super().read(size)


@contextmanager
def _pg_data(source):
    exe = shutil.which("pg_restore")
    if not exe:
        raise MigrationError("Install pg_restore to inspect PostgreSQL custom backups.")
    # No database name, connection parameters, shell or SQL interpreter.
    args = [exe, "-Fc", "-a", "-O", "-x", "-n", "public", "-f", "-"]
    for table in _TABLES:
        args.extend(["-t", table.decode("ascii")])
    with subprocess.Popen(
        args,
        stdin=source,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        env={"LC_ALL": "C"},
    ) as proc:
        watchdog = threading.Timer(300, proc.kill)
        watchdog.start()
        try:
            yield proc.stdout
            if proc.wait() != 0:
                raise MigrationError("pg_restore could not read the backup metadata.")
        finally:
            watchdog.cancel()
            if proc.poll() is None:
                proc.kill()


@contextmanager
def _sql(path: Path):
    if path.is_symlink() or not path.is_file() or path.stat().st_size > _MAX_SQL:
        raise MigrationError("Choose a regular local backup within the size limit.")
    with _ZipReader(path.open("rb", buffering=0)) as source:
        signature = source.read(5)
        source.seek(0)
        if signature.startswith(b"PK\x03\x04"):
            with zipfile.ZipFile(source) as archive:
                dumps = [f for f in archive.infolist() if f.filename == "dump.sql"]
                if len(dumps) != 1:
                    raise MigrationError("Expected one dump.sql at the ZIP root.")
                member = dumps[0]
                if (
                    member.compress_type
                    not in (zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED)
                    or member.flag_bits & 1
                    or member.file_size > _MAX_SQL
                    or member.file_size > 500 * member.compress_size
                ):
                    raise MigrationError(
                        "Unsupported compression or oversized SQL member."
                    )
                with archive.open(member) as sql:
                    yield sql, _MAX_SQL
        elif signature == b"PGDMP":
            # Popen reads the underlying descriptor, not the buffered position.
            source.raw.seek(0)
            with _pg_data(source.raw) as sql:
                yield sql, _MAX_METADATA
        elif path.suffix.lower() == ".sql":
            yield source, _MAX_SQL
        else:
            raise MigrationError(
                "Choose an Odoo ZIP, .sql or PostgreSQL custom backup."
            )


def _metadata(stream, limit):
    """Track every COPY boundary, but split and decode only registry data."""
    seen = set()
    table = None
    restriction = None
    columns = []
    total = metadata = rows = 0
    while line := stream.readline(_MAX_LINE):
        total += len(line)
        if total > limit:
            raise MigrationError("Backup exceeds the inspection size limit.")
        if not line.endswith(b"\n") and len(line) == _MAX_LINE:
            if table != b"":
                raise MigrationError("SQL statement or metadata row too large.")
            # A single unrelated binary value can span many megabytes.
            while not line.endswith(b"\n"):
                line = stream.readline(_MAX_LINE)
                total += len(line)
                if not line or total > limit:
                    raise MigrationError(_INVALID)
            continue
        if table is not None:
            if line in (b"\\.\n", b"\\.\r\n", b"\\."):
                if table and not rows:
                    raise MigrationError(_INVALID)
                table = None
            elif table:
                metadata += len(line)
                rows += 1
                if metadata > _MAX_METADATA:
                    raise MigrationError("Metadata exceeds the inspection size limit.")
                values = line.rstrip(b"\r\n").split(b"\t", len(columns))
                if len(values) != len(columns):
                    raise MigrationError(_INVALID)
                yield table, dict(zip(columns, values))
            continue
        line = line.strip()
        if line.startswith(b"\\"):
            command, _, key = line.partition(b" ")
            if command == b"\\restrict" and restriction is None and key.isalnum():
                restriction = key
            elif command == b"\\unrestrict" and key == restriction:
                restriction = None
            else:
                raise MigrationError("Unexpected psql command in backup.")
            continue
        if not line.startswith(b"COPY "):
            continue
        if not line.endswith(b" FROM stdin;"):
            raise MigrationError(_INVALID)
        match = _COPY.fullmatch(line)
        if not match:
            table = b""
            continue
        _, table, header = match.groups()
        columns = [name.strip() for name in header.split(b",", 1600)]
        columns = [
            n[1:-1] if n.startswith(b'"') and n.endswith(b'"') else n for n in columns
        ]
        if (
            table in seen
            or not _TABLES[table].issubset(columns)
            or len(columns) > 1600
            or len(columns) != len(set(columns))
            or not all(_IDENT.fullmatch(name) for name in columns)
        ):
            raise MigrationError(_INVALID)
        seen.add(table)
        rows = 0
    if table is not None or restriction is not None or seen != _TABLES.keys():
        raise MigrationError(_INVALID)


def inspect_backup(path: Path, model: str = "") -> dict:
    """Return inventory and optional field descriptors. No row values leave the reader."""
    models, modules, fields, field_models = set(), set(), {}, set()
    pending = False
    try:
        wanted = model.encode("ascii")
        if wanted:
            _name(wanted, dotted=True)
        with _sql(Path(path)) as (stream, limit):
            for table, row in _metadata(stream, limit):
                if table == b"ir_model":
                    if not _boolean(row.get(b"transient", b"f")):
                        models.add(_name(row[b"model"], dotted=True))
                elif table == b"ir_module_module":
                    state = row[b"state"]
                    if state == b"installed":
                        modules.add(_name(row[b"name"]))
                    if state in (b"to install", b"to upgrade", b"to remove"):
                        pending = True
                else:
                    field_models.add(_name(row[b"model"], dotted=True))
                    if len(field_models) > _MAX_NAMES:
                        raise MigrationError("Too many identifiers in backup metadata.")
                    if row[b"model"] != wanted:
                        continue
                    name = _name(row[b"name"])
                    if name in fields:
                        raise MigrationError(_INVALID)
                    rel = row.get(b"relation", b"\\N")
                    fields[name] = {
                        "name": name,
                        "type": _name(row[b"ttype"]),
                        "required": _boolean(row.get(b"required", b"f")),
                        "relation": ""
                        if rel in (b"", b"\\N")
                        else _name(rel, dotted=True),
                    }
                if max(len(models), len(modules), len(fields)) > _MAX_NAMES:
                    raise MigrationError("Too many identifiers in backup metadata.")
        if not models or not modules or models.isdisjoint(field_models):
            raise MigrationError(_INVALID)
        if wanted and (model not in models or not fields):
            raise MigrationError(
                "Requested persistent model or its fields are unavailable."
            )
    except MigrationError:
        raise
    except (
        OSError,
        ValueError,
        RuntimeError,
        EOFError,
        OverflowError,
        struct.error,
        zipfile.BadZipFile,
        zipfile.LargeZipFile,
        zlib.error,
        subprocess.SubprocessError,
    ):
        # File and decompressor errors may include filenames or input bytes.
        raise MigrationError("Cannot read the supplied backup.") from None
    return {
        "models": sorted(models),
        "modules": sorted(modules),
        "fields": [fields[name] for name in sorted(fields)],
        "warnings": [_WARNING] + ([_PENDING] if pending else []),
    }
