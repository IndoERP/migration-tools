"""Optional read-only native audit of a committed, company-scoped SQLite archive."""

import json
import os
import shutil
import subprocess
from pathlib import Path

from .mapping import MigrationError

_ERRORS = {
    "Request": "Invalid native archive audit request",
    "Ledger": "Could not read the archive ledger",
    "Payload": "Archive payload checksum or format mismatch",
    "Blob": "Archive blob checksum or size mismatch",
}
_PROTOCOL = "Invalid native archive audit response"


def audit_archive(
    path,
    namespace,
    company,
    entity,
    blob_fields=(),
    *,
    batch_size=1000,
    progress=None,
    binary=None,
):
    """Verify stored evidence, not source completeness. Counts include repeated blob references.

    The optional callback receives cumulative verified rows. Only the final result
    after a successful process exit is a completed audit, even if progress reached
    the expected count. The binary path must come from a trusted local operator.
    """
    if isinstance(blob_fields, (str, bytes)):
        raise MigrationError(_ERRORS["Request"])
    fields = list(blob_fields)
    request = json.dumps(
        {
            "version": 1,
            "path": os.fspath(Path(path).absolute()),
            "namespace": namespace,
            "company": company,
            "entity": entity,
            "blob_fields": fields,
            "batch_size": batch_size,
        }
    ).encode()
    if len(request) > 65536:
        raise MigrationError(_ERRORS["Request"])
    executable = (
        shutil.which("erp-migration-audit")
        if binary is None
        else Path(binary).absolute()
    )
    if not executable:
        raise MigrationError(
            "Install erp-migration-audit or supply its executable path"
        )
    try:
        process = subprocess.Popen(
            [executable],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            env={},
        )
    except OSError:
        raise MigrationError("Could not start erp-migration-audit") from None
    with process:
        try:
            with process.stdin:
                process.stdin.write(request)
            return _read_result(process, len(fields), batch_size, progress)
        except BrokenPipeError:
            raise MigrationError("Native archive audit interrupted") from None
        finally:
            if process.poll() is None:
                process.kill()


def _read_result(process, nfields, batch_size, progress):
    done = 0
    result = None
    while line := process.stdout.readline(512):
        if not line.endswith(b"\n") or result is not None:
            raise MigrationError(_PROTOCOL)
        try:
            event = json.loads(line)
        except ValueError:
            raise MigrationError(_PROTOCOL) from None
        if not isinstance(event, dict):
            raise MigrationError(_PROTOCOL)
        if isinstance(event.get("error"), str):
            raise MigrationError(_ERRORS.get(event["error"], _PROTOCOL))
        if any(type(n) is not int or n < 0 for n in event.values()):
            raise MigrationError(_PROTOCOL)
        if event.keys() == {"progress"}:
            n = event["progress"]
            if not done < n <= done + batch_size or done % batch_size:
                raise MigrationError(_PROTOCOL)
            done = n
            if progress is not None:
                progress(done)
        elif event.keys() == {"rows", "blobs", "bytes"}:
            if event["rows"] != done or event["blobs"] != done * nfields:
                raise MigrationError(_PROTOCOL)
            result = event
        else:
            raise MigrationError(_PROTOCOL)
    if process.wait() or result is None:
        raise MigrationError("Native archive audit did not complete")
    return result
