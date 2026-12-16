"""Compatibility boundary for operators using the native connector executable."""

import base64
import json
import os
import re
import subprocess
import sys
from pathlib import Path

from .mapping import MigrationError
from .sources.common import SourceError, odoo_company

_ENV = "ERP_MIGRATION_CONNECTOR"
_REFUSED = "Target refused the request size (HTTP 413)"
_INCOMPLETE = (
    "Native connector did not confirm completion. Inspect the run before resuming."
)


def native_path(variable, tool):
    """Use the operator override or a companion installed in this virtual environment."""
    if variable in os.environ:
        return os.environ[variable]
    if sys.prefix != sys.base_prefix:
        candidate = Path(sys.executable).parent / (tool + (".exe" if os.name == "nt" else ""))
        if candidate.is_symlink() or candidate.exists():
            return str(candidate)
    return None


def executable(error):
    path = native_path(_ENV, "erp-migration-connect")
    if path is None:
        return None
    if (
        not os.path.isabs(path)
        or not os.path.isfile(path)
        or not os.access(path, os.X_OK)
    ):
        raise error(f"Set {_ENV} to an absolute executable path")
    return path


def _stream(path, request, *, write=False, env=None):
    """A valid final count AND a clean exit are required, even after the last row."""
    target = request["config"]["type"] == "erpforall"
    error = MigrationError if target else SourceError
    args = [path, "--stdio"]
    if write and target:
        args.append("--allow-write")
    try:
        payload = json.dumps(request, allow_nan=False, separators=(",", ":")).encode()
        proc = subprocess.Popen(
            args,
            shell=False,
            env=env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
        )
    except (TypeError, ValueError, OSError):
        raise error("Unable to prepare the native connector request") from None
    try:
        with proc.stdin:
            proc.stdin.write(payload)
        del payload
        count = 0
        done = False
        failure = None
        for line in proc.stdout:
            try:
                item = json.loads(line)
            except (ValueError, RecursionError):
                raise error(_INCOMPLETE) from None
            if not isinstance(item, dict) or done or failure is not None:
                raise error(_INCOMPLETE)
            if item.keys() == {"value"}:
                count += 1
                yield item["value"]
            elif item.keys() == {"error"} and isinstance(item["error"], str):
                failure = item["error"]
            elif (
                item.keys() == {"done", "count"}
                and item["done"] is True
                and type(item["count"]) is int
                and item["count"] == count
            ):
                done = True
            else:
                raise error(_INCOMPLETE)
        code = proc.wait()
        if target and code > 0 and failure == _REFUSED and count == 0:
            from .target import RequestTooLarge

            raise RequestTooLarge(_REFUSED)
        if not target and code > 0 and failure and (
            failure in {
                "Backup cannot compute this field. Use Odoo MCP or export that field",
                "Duplicate column names",
                "Missing column names",
                "Missing columns in source or repeated selection",
                "Replace formula or error cells with values",
                "Enable MCP read tool odoo_list_models",
                "Missing credential in the operator environment",
            }
            or re.fullmatch(r"Column count differs at row [0-9]{1,20}", failure)
        ):
            raise SourceError(failure)
        if code or not done:
            # Don't relay child diagnostics, server responses or input data.
            raise error(_INCOMPLETE)
    except OSError:
        raise error(_INCOMPLETE) from None
    finally:
        proc.stdout.close()
        if proc.poll() is None:
            proc.kill()
        proc.wait()


def _one(path, request, *, write=False, env=None):
    stream = _stream(path, request, write=write, env=env)
    missing = object()
    try:
        result = next(stream, missing)
        if result is missing or next(stream, missing) is not missing:
            error = (
                MigrationError
                if request["config"]["type"] == "erpforall"
                else SourceError
            )
            raise error("Expected exactly one native connector result")
        return result
    finally:
        stream.close()


def target_call(
    path, config, company, model, method, body, key, assembling_journal, *, write, token
):
    # Operators can select credentials per target instance. Do not put them
    # on the command line, in the JSON request or in the parent environment.
    if not isinstance(token, str) or not token or "\0" in token:
        raise MigrationError("Missing or invalid target credential")
    name = "ERP_MIGRATION_TARGET_TOKEN"
    return _one(
        path,
        {
            "config": {**config, "type": "erpforall", "token_env": name},
            "operation": "call",
            "entity": model,
            "field": method,
            "body": body,
            "key": str(key) if key else None,
            "company": company,
            "assembling_journal": assembling_journal,
        },
        write=write,
        env={**os.environ, name: token},
    )


def original_file(path, target, options, root, row, previous, key):
    """One internal session, one receipt, no temporary ID or cookie on stdout."""
    request = {
        "config": {
            "type": "erpforall",
            "url": target["url"],
            "database": target["database"],
            "login_env": options["login_env"],
            "password_env": options["password_env"],
        },
        "operation": "restore-original" if key else "verify-original",
        "company": row["company"],
        "entity": row["model"],
        "base": str(root),
        "body": {"row": row, "previous_attachment": previous},
        "key": str(key) if key else None,
    }
    result = _one(path, request, write=bool(key))
    if (
        not isinstance(result, dict)
        or type(result.get("attachment_id")) is not int
        or result["attachment_id"] < 1
        or type(result.get("existing")) is not bool
        or (not key and not result["existing"])
        or (previous is not None and previous != result["attachment_id"])
    ):
        raise MigrationError("Invalid permanent attachment confirmation")
    return result["attachment_id"], result["existing"]


class NativeSource:
    def __init__(self, path, config, base, company=None):
        self.path = path
        self.config = dict(config)
        self.base = str(Path(base).resolve())
        self.company = company

    def _request(self, operation, **options):
        return {
            "config": self.config,
            "base": self.base,
            "operation": operation,
            "company": self.company,
            **options,
        }

    def list_entities(self):
        return _one(self.path, self._request("list_entities"))

    def discover(self, entity):
        return _one(self.path, self._request("discover", entity=entity))

    def rows(self, entity, fields):
        return _stream(
            self.path, self._request("rows", entity=entity, fields=list(fields))
        )


def csv_source(path, delimiter=","):
    """Use the configured reader for CSV inputs outside a source profile."""
    binary = executable(SourceError)
    if binary is None:
        return None
    entry = {"path": path.name, "format": "csv", "delimiter": delimiter}
    config = {"type": "file", "entities": {"csv": entry}}
    return NativeSource(binary, config, path.parent)


class NativeOdooSource(NativeSource):
    def for_company(self, value):
        cid = odoo_company(value)
        if self.config["type"] == "odoo-postgres":
            fixed = self.config.get("company_id")
            if fixed is not None and cid != odoo_company(fixed):
                raise SourceError(
                    "Mapped source company differs from the backup's configured company_id"
                )
        else:
            allowed = self.config.get("context", {}).get("allowed_company_ids")
            if allowed is not None and cid not in allowed:
                raise SourceError(
                    "Mapped source company is outside configured allowed_company_ids"
                )
        return NativeOdooSource(self.path, self.config, self.base, cid)

    def module_inventory(self):
        return _one(self.path, self._request("module_inventory"))

    def rows_matching(self, entity, fields, field, ids):
        return _stream(
            self.path,
            self._request(
                "rows_matching",
                entity=entity,
                fields=list(fields),
                field=field,
                ids=list(ids),
            ),
        )

    def read_binary(self, entity, key, field):
        data = _one(
            self.path, self._request("read_binary", entity=entity, key=key, field=field)
        )
        if data is None or data is False:
            return b""
        try:
            return base64.b64decode(data, validate=True)
        except (TypeError, ValueError):
            raise SourceError(
                "Invalid binary field returned by native connector"
            ) from None


class NativeOdooRpc:
    """Read-only bridge for existing operators with per-instance credentials."""

    def __init__(self, url, database, login, password):
        self.path = executable(SourceError)
        if not self.path:
            raise SourceError("Odoo RPC requires the native connector")
        self.url, self.db, self.secret = url, database, password
        self._config = {
            "type": "odoo-rpc",
            "url": url,
            "database": database,
            "password_env": "ERP_MIGRATION_RPC_PASSWORD",
        }
        login_env = "ERP_MIGRATION_RPC_LOGIN"
        self.uid = _one(
            self.path,
            {"config": {**self._config, "login_env": login_env}, "operation": "rpc_check"},
            env={**os.environ, self._config["password_env"]: password, login_env: login},
        )
        if type(self.uid) is not int or self.uid < 1:
            raise SourceError("Invalid Odoo authentication response")
        self._config["uid_env"] = "ERP_MIGRATION_RPC_UID"

    def _environment(self):
        return {
            **os.environ,
            self._config["uid_env"]: str(self.uid),
            self._config["password_env"]: self.secret,
        }

    def read(self, model, method, args=None, *, company=None, context=None, **kwargs):
        if company is not None and (type(company) is not int or company <= 0):
            raise SourceError("Invalid company")
        request = {
            "operation": "rpc_read",
            "config": self._config,
            "company": company,
            "entity": model,
            "field": method,
            "body": {
                "args": [] if args is None else args,
                "kwargs": {**kwargs, "context": {} if context is None else context},
            },
        }
        return _one(self.path, request, env=self._environment())

    def download(self, sid, output, *, company=None):
        """Write provisional bytes. Publish only after this method returns normally."""
        request = {
            "operation": "stream_binary",
            "config": self._config,
            "company": company,
            "entity": "ir.attachment",
            "key": sid,
            "field": "datas",
        }
        stream = _stream(self.path, request, env=self._environment())
        try:
            for block in stream:
                try:
                    chunk = base64.b64decode(block, validate=True)
                except (TypeError, ValueError):
                    raise SourceError(_INCOMPLETE) from None
                output(chunk)
        finally:
            stream.close()
