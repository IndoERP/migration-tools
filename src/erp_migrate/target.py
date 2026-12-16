"""ERPForAll JSON-2 transport, using the published native import contract."""

from __future__ import annotations

import json
import os
import re
import time
import urllib.error
import urllib.request
from datetime import UTC, datetime
from decimal import Decimal, InvalidOperation
from email.utils import parsedate_to_datetime
from urllib.parse import urlsplit

from .local_http import direct_url, loopback_address
from .mapping import MigrationError
from .native_connectors import executable, target_call


class RequestTooLarge(MigrationError):
    """The server explicitly refused this request body before processing it."""


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def empty_relation_defaults(raw):
    if not isinstance(raw, dict):
        raise MigrationError("target.empty_relation_defaults must be a mapping")
    result = {}
    for model, fields in raw.items():
        if not isinstance(model, str) or not re.fullmatch(r"[a-zA-Z_][a-zA-Z0-9_.]*", model):
            raise MigrationError("Invalid empty relation default model")
        if not isinstance(fields, list) or not fields or any(
            not isinstance(field, str) or not re.fullmatch(r"[a-zA-Z_][a-zA-Z0-9_]*", field)
            for field in fields
        ):
            raise MigrationError("Expected field names in target.empty_relation_defaults")
        result[model] = frozenset(fields)
    return result


class Target:
    def __init__(self, config):
        self.native_connector = executable(MigrationError)
        self.url = config.get("url", "").rstrip("/")
        url = urlsplit(self.url)
        if (
            url.query
            or url.fragment
            or url.username is not None
            or url.password is not None
            or not url.hostname
        ):
            raise MigrationError(
                "target.url requires a server URL without credentials or query"
            )
        if url.scheme != "https" and not (
            url.scheme == "http" and loopback_address(url.hostname) is not None
        ):
            raise MigrationError("Use HTTPS for a remote target")
        if not os.environ.get(config.get("token_env", "")):
            raise MigrationError("Missing target token environment variable")
        self.preserve_project_stages = config.get("preserve_project_stages", False)
        if not isinstance(self.preserve_project_stages, bool):
            raise MigrationError("target.preserve_project_stages must be a boolean")
        self._project_stages_checked = False
        self.metadata = {}
        self.empty_defaults = empty_relation_defaults(config.get("empty_relation_defaults", {}))
        self.token = os.environ[config["token_env"]]
        self.database = config.get("database")
        self.direct_url = direct_url(self.url)
        self.host = url.netloc if self.direct_url else None
        if self.native_connector:
            self.native_config = {
                "url": self.url,
                "preserve_project_stages": self.preserve_project_stages,
                "empty_relation_defaults": config.get("empty_relation_defaults", {}),
            }
            self.transport = None
            return
        handlers = [NoRedirect()]
        if self.direct_url:
            handlers.append(urllib.request.ProxyHandler({}))
        self.transport = urllib.request.build_opener(*handlers)

    def call(self, company, model, method, body, key=None, *, assembling_journal=False):
        if not re.fullmatch(r"[a-zA-Z0-9_.]+", model) or not re.fullmatch(
            r"[a-zA-Z][a-zA-Z0-9_]*", method
        ):
            raise MigrationError("Invalid target RPC name")
        read_only = (model, method) == (
            "ir.config.setting",
            "erp_read_values",
        ) or method in {
            "read",
            "search",
            "search_read",
            "fields_get",
            "erp_impex_rights",
            "search_count",
            "default_get",
        }
        # An explicitly injected operator session may point at a different
        # destination. Never send its requests through the default connection.
        if self.native_connector and self.transport is None:
            if not read_only and not key:
                raise MigrationError("Native target writes require an idempotency key")
            if self.url != self.native_config["url"]:
                raise MigrationError("Create a new target when changing the endpoint")
            return target_call(
                self.native_connector, {**self.native_config, "database": self.database},
                company, model, method, body, key, assembling_journal,
                write=not read_only, token=self.token,
            )
        headers = {
            "Authorization": "Bearer " + self.token,
            "Content-Type": "application/json",
        }
        if self.host:
            headers["Host"] = self.host
        if self.database:
            headers["X-ERP-Database"] = self.database
        if key:
            headers["Idempotency-Key"] = str(key)
        context = {"allowed_company_ids": [company], "active_test": False}
        if method == "load" and model in self.empty_defaults:
            columns = body.get("fields", [])
            rows = body.get("data", [])
            defaults = {
                column.partition("/")[0] for index, column in enumerate(columns)
                if column.partition("/")[0] in self.empty_defaults[model]
                and column.partition("/")[2] in ("", "id", ".id")
                and any(index < len(row) and row[index] == "" for row in rows)
            }
            if defaults:
                if any("/" in c and c.partition("/")[2] not in ("id", ".id") for c in columns):
                    raise MigrationError("Empty relation defaults require a flat record import")
                metadata = self.fields(company, model)
                if any(metadata.get(field, {}).get("type") != "many2one" for field in defaults):
                    raise MigrationError("Empty relation defaults require a many2one field")
                context.update({f"default_{field}": False for field in defaults})
        if self.preserve_project_stages and (model, method) == ("project.project", "load"):
            if not self._project_stages_checked:
                modules = self.call(company, "ir.module.module", "search_read", {
                    "domain": [["name", "=", "project"], ["state", "=", "installed"]],
                    "fields": ["latest_version"], "limit": 1,
                })
                version = (modules[0].get("latest_version") if isinstance(modules, list)
                           and len(modules) == 1 and isinstance(modules[0], dict) else None)
                match = re.match(r"^(\d+)\.(\d+)(?:\.|$)", version or "") if isinstance(version, str) else None
                if not match or tuple(map(int, match.groups())) < (1, 4):
                    raise MigrationError("Preserving project stages requires installed Project 1.4 or later")
                self._project_stages_checked = True
            context["project_skip_default_stages"] = True
        if assembling_journal:
            fields = body.get("fields", [])
            if (
                model != "account.move"
                or method != "load"
                or not key
                or not {"id", "line_ids/id", "line_ids/balance"} <= set(fields)
            ):
                raise MigrationError(
                    "Draft assembly is restricted to an identified journal and its debit/credit lines"
                )
            context["check_move_validity"] = False
        payload = json.dumps({**body, "context": context}, allow_nan=False).encode()
        request = urllib.request.Request(
            f"{self.direct_url or self.url}/erp/json/2/{model}/{method}", payload, headers
        )
        for attempt in range(6):
            try:
                with self.transport.open(request, timeout=60) as response:
                    return json.load(response)
            except urllib.error.HTTPError as exc:
                with exc:
                    if exc.code == 413:
                        raise RequestTooLarge(
                            f"Target {model}.{method} refused the request size (HTTP 413)"
                        ) from None
                    if exc.code == 429 and attempt < 5 and (read_only or key):
                        wait = retry_delay(exc.headers.get("Retry-After"), attempt)
                        if wait <= 30:
                            time.sleep(wait)
                            continue
                    raise MigrationError(
                        f"Target {model}.{method} returned HTTP {exc.code}; check access, limits and the target request log"
                    ) from None
            except (OSError, ValueError) as exc:
                # Only an explicit refusal is automatically retried. Lost responses need read-back.
                raise MigrationError(
                    f"No confirmed response from {model}.{method} ({type(exc).__name__}); use resume to inspect the target"
                ) from None

    def fields(self, company, model):
        cache_key = (company, model)
        if cache_key not in self.metadata:
            result = self.call(
                company,
                model,
                "fields_get",
                {"attributes": ["type", "readonly", "required", "relation", "string"]},
            )
            if not isinstance(result, dict):
                raise MigrationError(f"Invalid fields_get response for {model}")
            self.metadata[cache_key] = result
        return self.metadata[cache_key]

    def rights(self, company, model):
        result = self.call(company, model, "erp_impex_rights", {})
        if not isinstance(result, dict) or result.get("import") is not True:
            raise MigrationError(
                f"Target refuses import for {model} in company {company}"
            )

    def ids(self, company, model, names):
        grouped = {}
        for xid in set(names):
            module, sep, name = xid.partition(".")
            if not sep or not name:
                raise MigrationError("Qualified external ID required")
            grouped.setdefault(module, []).append(name)
        result = {}
        for module, values in grouped.items():
            for i in range(0, len(values), 200):
                chunk = values[i : i + 200]
                rows = self.call(
                    company,
                    "ir.model.data",
                    "search_read",
                    {
                        "domain": [["module", "=", module], ["name", "in", chunk]],
                        "fields": ["name", "model", "res_id"],
                        "limit": len(chunk),
                        "load": None,
                    },
                )
                for row in rows:
                    if row["model"] != model or type(row["res_id"]) is not int:
                        raise MigrationError(
                            f"External ID resolves to a different or missing target for {model}"
                        )
                    result[module + "." + row["name"]] = row["res_id"]
        return result

    def records(self, company, model, ids, fields):
        if not ids:
            return {}
        rows = self.call(
            company,
            model,
            "read",
            {
                "ids": list(ids),
                "fields": ["id", *sorted(set(fields) - {"id"})],
                "load": None,
            },
        )
        records = {r["id"]: r for r in rows}
        if set(records) != set(ids):
            raise MigrationError(f"Missing or inaccessible target record on {model}")
        return records

    def load(self, company, model, columns, rows, key):
        response = self.call(
            company, model, "load", {"fields": ["id", *columns], "data": rows}, key
        )
        if not isinstance(response, dict):
            raise MigrationError(f"Invalid {model}.load response")
        messages = response.get("messages", [])
        errors = [m for m in messages if m.get("type") == "error"]
        ids = response.get("ids")
        if (
            errors
            or not isinstance(ids, list)
            or len(ids) != len(rows)
            or any(type(i) is not int for i in ids)
        ):
            error = (errors or [{}])[0]
            raise MigrationError(
                f"Batch rejected on {model}, field={error.get('field')}, rows={error.get('rows')}; inspect the mapped field and access rights"
            )
        return ids, len(messages)


def comparable(value, kind):
    if kind == "boolean":
        if value in (False, None, "", 0, "0", "false", "False"):
            return False
        if value in (True, 1, "1", "true", "True"):
            return True
        raise MigrationError("Unknown boolean representation")
    if kind in ("float", "integer", "monetary") and value not in (None, "", False):
        try:
            return Decimal(str(value))
        except InvalidOperation:
            raise MigrationError("Invalid target numeric value") from None
    if value is None or value is False or value == "":
        return ""
    if kind in ("float", "integer", "monetary"):
        return Decimal(str(value))
    if kind == "datetime":
        return str(value).replace("T", " ").removesuffix("+00:00").removesuffix("Z")
    return str(value)


def matches(row, values, metadata, reference_ids):
    differences = []
    for column, expected in values.items():
        field, _, suffix = column.partition("/")
        actual = row[field]
        kind = metadata[field].get("type")
        if suffix:
            if kind == "many2many":
                actual = sorted(actual or [])
                identifiers = expected.split(",") if expected else []
                expected = sorted(
                    reference_ids[x] if suffix == "id" else int(x) for x in identifiers
                )
            else:
                actual = actual[0] if isinstance(actual, list) else actual
                actual = actual or None
                expected = (
                    (reference_ids[expected] if suffix == "id" else int(expected))
                    if expected
                    else None
                )
        else:
            actual = comparable(actual, kind)
            expected = comparable(expected, kind)
        if actual != expected:
            differences.append(column)
    return differences


def retry_delay(header, attempt):
    minimum = 0.5 * (2**attempt)
    if not header:
        return minimum
    try:
        return max(minimum, float(header))
    except ValueError:
        try:
            then = parsedate_to_datetime(header)
            return max(minimum, (then - datetime.now(UTC)).total_seconds())
        except (ValueError, TypeError, OverflowError):
            return minimum
