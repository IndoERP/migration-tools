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

from .mapping import MigrationError


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


class Target:
    def __init__(self, config):
        self.url = config.get("url", "").rstrip("/")
        url = urlsplit(self.url)
        if (
            url.query
            or url.fragment
            or url.username
            or url.password
            or not url.hostname
        ):
            raise MigrationError(
                "target.url requires a server URL without credentials or query"
            )
        if url.scheme != "https" and not (
            url.scheme == "http" and url.hostname in ("localhost", "127.0.0.1", "::1")
        ):
            raise MigrationError("Use HTTPS for a remote target")
        self.token = os.environ.get(config.get("token_env", ""), "")
        if not self.token:
            raise MigrationError("Missing target token environment variable")
        self.database = config.get("database")
        self.transport = urllib.request.build_opener(NoRedirect())
        self.metadata = {}

    def call(self, company, model, method, body, key=None, *, assembling_journal=False):
        if not re.fullmatch(r"[a-zA-Z0-9_.]+", model) or not re.fullmatch(
            r"[a-zA-Z][a-zA-Z0-9_]*", method
        ):
            raise MigrationError("Invalid target RPC name")
        headers = {
            "Authorization": "Bearer " + self.token,
            "Content-Type": "application/json",
        }
        if self.database:
            headers["X-ERP-Database"] = self.database
        if key:
            headers["Idempotency-Key"] = str(key)
        context = {"allowed_company_ids": [company], "active_test": False}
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
            f"{self.url}/erp/json/2/{model}/{method}", payload, headers
        )
        read_only = (model, method) == (
            "ir.config.setting",
            "erp_read_values",
        ) or method in {
            "read",
            "search_read",
            "fields_get",
            "erp_impex_rights",
            "search_count",
            "default_get",
        }
        for attempt in range(6):
            try:
                with self.transport.open(request, timeout=60) as response:
                    return json.load(response)
            except urllib.error.HTTPError as exc:
                with exc:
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
