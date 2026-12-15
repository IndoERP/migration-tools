"""Read one Studio metadata request from stdin. Never return credentials or source rows."""

from __future__ import annotations

import json
import os
import re
import sys
from contextlib import nullcontext
from ipaddress import IPv6Address
from pathlib import Path

import httpx

from .local_http import local_client_options
from .sources.common import NAME, SourceError, service_url

_LIMIT = 64 * 1024
_MODEL = re.compile(r"[a-zA-Z_][a-zA-Z_0-9]*(?:\.[a-zA-Z_][a-zA-Z_0-9]*)*")
_MODULE_WARNING = "Installed modules unavailable. Check registry read permissions."
_ALLOWED_WARNINGS = {
    _MODULE_WARNING,
    "Backup metadata only. Verify installed fields and permissions on the target.",
    "Some modules have pending installation changes.",
}


class _Invalid(ValueError):
    """Only fixed messages constructed here may cross the process boundary."""


def _unique(pairs):
    data = dict(pairs)
    if len(data) != len(pairs):
        raise _Invalid("Duplicate JSON keys.")
    return data


def _technical(name, pattern=NAME):
    if not isinstance(name, str) or len(name) > 256 or not pattern.fullmatch(name):
        raise _Invalid("Expected technical identifiers in source metadata.")
    return name


def _catalog(models, modules, fields, warnings):
    return {
        "models": models,
        "modules": modules,
        "fields": [{**spec, "name": name} for name, spec in fields.items()],
        "warnings": warnings,
    }


def _clean(data, model):
    models = sorted({_technical(n, _MODEL) for n in data["models"]})
    modules = sorted({_technical(n) for n in data["modules"]})
    if not models or (model and model not in models):
        raise _Invalid("Model unavailable. Check registry access and selected model.")
    fields = {}
    for item in data["fields"] if model else ():
        name = _technical(item["name"])
        if name in fields:
            raise _Invalid("Duplicate source field.")
        fields[name] = {
            "name": name,
            "type": _technical(item["type"]),
            "required": item.get("required") is True,
            "relation": _technical(item["relation"], _MODEL)
            if item.get("relation")
            else "",
        }
    return {
        "models": models,
        "modules": modules,
        "fields": [fields[k] for k in sorted(fields)],
        "warnings": [w for w in data["warnings"] if w in _ALLOWED_WARNINGS],
    }


def _endpoint(address, port):
    if "," in address or "%" in address:
        raise ValueError()
    if address.startswith("["):
        host, separator, tail = address[1:].partition("]")
        if not separator or (tail and not tail.startswith(":")):
            raise ValueError()
        host, inline = str(IPv6Address(host)), tail[1:]
    elif address.count(":") > 1:
        host, inline = str(IPv6Address(address)), ""
    else:
        host, _, inline = address.partition(":")
        if host.startswith("/"):
            if ".." in Path(host).parts:
                raise ValueError()
        elif not re.fullmatch(r"[a-zA-Z0-9_][a-zA-Z0-9_.-]*", host):
            raise ValueError()
    if inline and port or address.endswith(":") and host != address:
        raise ValueError()
    port = port or inline or "5432"
    if not re.fullmatch("[0-9]{1,5}", port) or not 1 <= int(port) <= 65535:
        raise ValueError()
    return host, int(port)


def _postgres(request, model):
    from psycopg import Error, IsolationLevel, connect
    from psycopg.rows import dict_row

    from .sources.postgres import PostgresSource

    class Registry(PostgresSource):
        # Share one transaction for all registry calls. Do not put a DSN in the environment.
        def _db(self):
            return nullcontext(db)

    try:
        host, port = _endpoint(request["address"], request.get("port", ""))
        if not re.fullmatch(r"[a-zA-Z0-9_][a-zA-Z0-9_.-]*", request["database"]):
            raise ValueError()
    except ValueError:
        raise _Invalid(
            "Use a PostgreSQL host or socket, port and database name."
        ) from None

    local = host.startswith("/") or host in {"localhost", "127.0.0.1", "::1"}
    try:
        with connect(
            host="127.0.0.1" if host == "localhost" else host,
            port=port,
            dbname=request["database"],
            user=request["user"],
            password=request["secret"],
            row_factory=dict_row,
            connect_timeout=10,
            options="-c default_transaction_read_only=on -c statement_timeout=20000 -c search_path=pg_catalog",
            passfile=os.devnull,
            sslmode="disable" if local else "verify-full",
            gssencmode="disable",
            sslcertmode="disable",
            **({} if local else {"sslrootcert": "system"}),
        ) as db:
            db.read_only = True
            db.isolation_level = IsolationLevel.REPEATABLE_READ
            db.execute("SET LOCAL search_path TO pg_catalog")
            source = Registry({}, Path("."))
            models = source.list_entities()
            if model and model not in models:
                raise _Invalid("Selected model unavailable in the source registry.")
            fields = source.discover(model) if model else {}
            warnings = []
            try:
                with db.transaction():
                    modules = [r["name"] for r in source.module_inventory()]
            except (Error, SourceError):
                modules = []
                warnings.append(_MODULE_WARNING)
    except (Error, SourceError):
        raise _Invalid(
            "PostgreSQL registry unavailable. Check address, credentials, TLS and metadata access."
        ) from None
    # Ignore adapter-only aliases and normalize PostgreSQL storage types when
    # no registry field exists for a physical column.
    types = {
        "character varying": "char",
        "double precision": "float",
        "timestamp without time zone": "datetime",
        "timestamp with time zone": "datetime",
    }
    metadata = {
        name: {**spec, "type": types.get(spec["type"], spec["type"])}
        for name, spec in fields.items()
        if not spec.get("virtual") and not spec.get("alias_of")
    }
    return _catalog(models, modules, metadata, warnings)


def _rpc(request, model):
    address = request["address"]
    if request.get("port") or any(c.isspace() or c in "\\?#" for c in address):
        raise _Invalid("Set the RPC port in the service URL.")
    try:
        url = service_url(address)
    except (SourceError, ValueError):
        raise _Invalid(
            "Use HTTPS or a local HTTP service URL without credentials."
        ) from None
    if not url.endswith("/jsonrpc"):
        url += "/jsonrpc"
    db, password = request["database"], request["secret"]
    sequence = 0

    def call(service, method, args):
        nonlocal sequence
        sequence += 1
        payload = {
            "jsonrpc": "2.0",
            "method": "call",
            "id": sequence,
            "params": {"service": service, "method": method, "args": args},
        }
        with client.stream("POST", url, json=payload) as response:
            response.raise_for_status()
            body = bytearray()
            for part in response.iter_bytes():
                if len(body) + len(part) > 4 * 1024 * 1024:
                    raise _Invalid("RPC metadata response exceeds the size limit.")
                body.extend(part)
        reply = json.loads(body, object_pairs_hook=_unique)
        if reply.get("id") != sequence or reply.get("error") or "result" not in reply:
            raise _Invalid(
                "RPC metadata unavailable. Check endpoint and registry access."
            )
        return reply["result"]

    def execute(entity, method, args, kwargs):
        return call(
            "object", "execute_kw", [db, uid, password, entity, method, args, kwargs]
        )

    def inventory(entity, column, domain):
        names = []
        for offset in range(0, 100_000, 1000):
            page = execute(
                entity,
                "search_read",
                [domain],
                {
                    "fields": [column],
                    "limit": 1000,
                    "offset": offset,
                    "order": "id",
                },
            )
            names.extend(r[column] for r in page)
            if len(page) < 1000:
                return names
        raise _Invalid("Registry exceeds the metadata limit.")

    options = {"trust_env": False, **local_client_options(url)}
    with httpx.Client(timeout=15, follow_redirects=False, **options) as client:
        uid = call("common", "authenticate", [db, request["user"], password, {}])
        if type(uid) is not int or uid <= 0:
            raise _Invalid(
                "RPC authentication failed. Check database, user and secret."
            )
        models = inventory("ir.model", "model", [["transient", "=", False]])
        if model and model not in models:
            raise _Invalid("Selected model unavailable in the source registry.")
        fields = (
            execute(
                model,
                "fields_get",
                [],
                {"attributes": ["type", "required", "relation"]},
            )
            if model
            else {}
        )
        warnings = []
        try:
            modules = inventory(
                "ir.module.module", "name", [["state", "=", "installed"]]
            )
        except _Invalid:
            modules = []
            warnings.append(_MODULE_WARNING)
    return _catalog(models, modules, fields, warnings)


def discover(raw):
    if len(raw) > _LIMIT:
        raise _Invalid("Discovery request exceeds 64 KiB.")
    request = json.loads(raw, object_pairs_hook=_unique)
    keys = {"kind", "address", "port", "database", "user", "secret", "model"}
    if (
        not isinstance(request, dict)
        or set(request) - keys
        or any(not isinstance(v, str) or "\0" in v for v in request.values())
        or not request.get("address", "").strip()
    ):
        raise _Invalid("Invalid source discovery settings.")
    model = request.get("model", "")
    if model:
        _technical(model, _MODEL)
    kind = request.get("kind")
    if kind == "backup":
        from .backup_inspect import inspect_backup
        from .mapping import MigrationError

        try:
            data = inspect_backup(Path(request["address"]), model)
        except MigrationError:
            raise _Invalid(
                "Cannot read backup metadata. Check the dump format, pg_restore and selected model."
            ) from None
    elif kind in {"postgres", "rpc"}:
        if not all(request.get(name) for name in ("database", "user", "secret")):
            raise _Invalid("Provide an explicit database, user and secret.")
        data = (_postgres if kind == "postgres" else _rpc)(request, model)
    else:
        raise _Invalid("Choose a supported source.")
    return _clean(data, model)


def main():
    # This one-shot helper never inherits libpq services or credential options.
    for key in tuple(os.environ):
        if key.startswith("PG"):
            del os.environ[key]
    try:
        result = discover(sys.stdin.buffer.read(_LIMIT + 1))
    except _Invalid as exc:
        result = {"error": str(exc)}
    except httpx.HTTPError:
        result = {"error": "RPC connection failed. Check endpoint, TLS and network."}
    except Exception:  # noqa: BLE001 -- never expose untrusted exception text on stdout
        # Database, transport, archive and parser errors may contain sensitive text.
        result = {"error": "Cannot read source metadata. Check format and access."}
    print(json.dumps(result, separators=(",", ":")))
    return int("error" in result)


if __name__ == "__main__":
    sys.exit(main())
