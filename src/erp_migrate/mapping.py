"""Versioned project profiles and deterministic mapping expressions."""

from __future__ import annotations

import base64
import hashlib
import json
import re
from collections.abc import Mapping
from datetime import date, datetime
from decimal import Decimal, InvalidOperation
from importlib.resources import as_file, files
from pathlib import Path

import yaml


class MigrationError(ValueError):
    """An operator can resolve this error from the project or run evidence."""


class UniqueLoader(yaml.SafeLoader):
    """Reject duplicate mapping keys, including target column typos."""


def _unique(loader, node):
    pairs = loader.construct_pairs(node)
    result = {}
    for key, value in pairs:
        if key in result:
            raise MigrationError(f"Duplicate YAML key {key!r}")
        result[key] = value
    return result


UniqueLoader.add_constructor(yaml.resolver.BaseResolver.DEFAULT_MAPPING_TAG, _unique)


def merge(left, right):
    output = dict(left)
    for key, value in right.items():
        if isinstance(value, dict) and isinstance(output.get(key), dict):
            value = merge(output[key], value)
        output[key] = value
    return output


def load_project(path: Path, stack=()):
    path = path.resolve()
    if path in stack:
        raise MigrationError("Profile inheritance cycle")
    raw = yaml.load(path.read_text(), Loader=UniqueLoader)
    if not isinstance(raw, dict):
        raise MigrationError("Project must be a YAML mapping")
    parents = raw.pop("extends", [])
    result = {}
    for parent in [parents] if isinstance(parents, str) else parents:
        if parent.startswith("builtin:"):
            name = parent.removeprefix("builtin:")
            if not re.fullmatch(r"[a-z0-9_-]+", name):
                raise MigrationError("Invalid builtin profile name")
            if parent in stack:
                raise MigrationError("Profile inheritance cycle")
            resource = files("erp_migrate").joinpath("profiles", name + ".yaml")
            with as_file(resource) as parent_path:
                inherited = load_project(parent_path, (*stack, path, parent))
        else:
            inherited = load_project(path.parent / parent, (*stack, path))
        result = merge(result, inherited)
    return merge(result, raw)


def _json(value):
    if isinstance(value, (date, datetime, Decimal)):
        return str(value)
    if isinstance(value, bytes):
        return base64.b64encode(value).decode("ascii")
    raise TypeError(f"Unsupported source value {type(value).__name__}")


def canonical(value):
    return json.dumps(
        value,
        default=_json,
        sort_keys=True,
        ensure_ascii=False,
        separators=(",", ":"),
        allow_nan=False,
    )


def digest(value):
    return hashlib.sha256(canonical(value).encode()).hexdigest()


def key_parts(entity):
    key = entity["key"]
    return [key] if isinstance(key, str) else key


def own_key(row, entity):
    values = [row[k] for k in key_parts(entity)]
    if any(v is None or v is False or v == "" for v in values):
        raise MigrationError("Empty source record key")
    return [str(v) for v in values]


def external_id(source_id, company, alias, keys):
    return "__import__.mig_" + digest(
        [source_id, str(company), alias, [str(k) for k in keys]]
    )


def expression(value):
    return {"source": value} if isinstance(value, str) else value


def _date(value):
    return date.fromisoformat(str(value)[:10]).isoformat()


def _decimal(value):
    parsed = Decimal(str(value))
    if not parsed.is_finite():
        raise ValueError()
    return format(parsed, "f")


def relation_id(value):
    if isinstance(value, (list, tuple)):
        if len(value) == 2 and isinstance(value[1], str):
            return value[0]
        raise MigrationError("Expected a single relation ID")
    return value


TRANSFORMS = {
    "strip": lambda v: str(v).strip(),
    "upper": lambda v: str(v).upper(),
    "lower": lambda v: str(v).lower(),
    "decimal": _decimal,
    "date": _date,
    "odoo_id": relation_id,
}


def field_value(spec, row, make_ref):
    spec = expression(spec)
    value = row[spec["source"]] if "source" in spec else spec["const"]
    if "map" in spec:
        lookup = spec["map"]
        try:
            value = lookup[value] if value in lookup else lookup[str(value)]
        except (KeyError, TypeError) as exc:
            raise MigrationError("Unmapped selection value") from exc
    if value is None or value == "":
        return ""
    if value is False and ("ref" in spec or spec.get("transform") == "odoo_id"):
        return ""
    if "transform" in spec:
        try:
            value = TRANSFORMS[spec["transform"]](value)
        except (ValueError, TypeError, InvalidOperation) as exc:
            raise MigrationError(f"Invalid {spec['transform']} value") from exc
    if "ref" in spec:
        refs = value if spec.get("many") else [value]
        if not isinstance(refs, (list, tuple)):
            raise MigrationError("Expected an array of referenced IDs")
        return ",".join(make_ref(spec["ref"], relation_id(item)) for item in refs)
    if isinstance(value, (list, dict, tuple)):
        raise MigrationError("Map structured fields explicitly")
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, bytes):
        return base64.b64encode(value).decode("ascii")
    return str(value)


def dependencies(entity):
    return set(entity.get("depends_on", [])) | {
        spec["ref"]
        for raw in entity.get("fields", {}).values()
        if isinstance((spec := expression(raw)), dict) and "ref" in spec
    }


def ordered(entities):
    result = []
    remaining = dict(entities)
    for name, entity in remaining.items():
        missing = dependencies(entity) - entities.keys()
        if missing:
            raise MigrationError(f"{name} has unknown dependencies {sorted(missing)}")
    while remaining:
        ready = [a for a, e in remaining.items() if dependencies(e).issubset(result)]
        if not ready:
            raise MigrationError(f"Cyclic entity dependencies: {sorted(remaining)}")
        result.extend(ready)
        for a in ready:
            del remaining[a]
    return result


def source_fields(entity):
    columns = list(key_parts(entity))
    columns += [entity[k] for k in ("company_field", "date_field") if k in entity]
    columns += list(entity.get("where", {}))
    columns += [
        s["source"]
        for v in entity.get("fields", {}).values()
        if isinstance((s := expression(v)), Mapping) and "source" in s
    ]
    columns += entity.get("blobs", [])
    return list(dict.fromkeys(columns))


def accepts(row, entity, company):
    if "company_field" in entity:
        current = relation_id(row[entity["company_field"]])
        shared = entity.get("scope") == "shared"
        if shared and current not in (None, False, ""):
            return False
        mixed_shared = entity.get("scope") == "mixed" and current in (None, False, "")
        if not shared and not mixed_shared and str(current) != str(company["source"]):
            return False
    for field, value in entity.get("where", {}).items():
        if str(row[field]) != str(value):
            return False
    if "date_field" in entity:
        try:
            return _date(row[entity["date_field"]]) <= str(company["cutoff"])
        except (ValueError, TypeError):
            raise MigrationError("Invalid or missing cutoff date field") from None
    return True


def checkpoint_binding(config):
    if "checkpoint" not in config:
        return None
    spec = config["checkpoint"]
    keys = ("source_snapshot", "target_generation")
    if not isinstance(spec, dict) or not all(
        isinstance(spec.get(k), str) and 0 < len(spec[k].strip()) <= 128 for k in keys
    ):
        raise MigrationError(
            "checkpoint requires source_snapshot and target_generation labels"
        )
    return tuple(spec[k] for k in keys)


def validate(config):
    unknown = set(config) - {
        "version",
        "source",
        "source_id",
        "target",
        "companies",
        "entities",
        "state_path",
        "kit_graph",
        "batch_size",
        "cutover",
        "opening_inputs",
        "opening_stock",
        "native_stock",
        "opening_trade",
        "trade_control",
        "acceptance",
        "snapshot_dates",
        "employee_directory",
        "payroll16",
        "original_files",
        "checkpoint",
    }
    if unknown:
        raise MigrationError(f"Unknown project settings: {sorted(unknown)}")
    checkpoint_binding(config)
    if (
        config.get("version") != 1
        or not isinstance(config.get("source"), dict)
        or not config.get("source_id")
    ):
        raise MigrationError("version: 1, source and a stable source_id are required")
    companies = config.get("companies")
    if not isinstance(companies, list) or not companies:
        raise MigrationError("At least one company mapping is required")
    for c in companies:
        if (
            not isinstance(c, dict)
            or c.get("mode") not in ("opening", "native")
            or not c.get("source")
            or type(c.get("target")) is not int
            or c["target"] < 1
        ):
            raise MigrationError(
                "Each company needs source, positive target ID and opening/native mode"
            )
        try:
            date.fromisoformat(str(c["cutoff"]))
        except (KeyError, ValueError):
            raise MigrationError("Each company requires an ISO cutoff date") from None
    for side in ("source", "target"):
        if len({str(c[side]) for c in companies}) != len(companies):
            raise MigrationError(f"Duplicate {side} company")
    entities = config.get("entities")
    if not isinstance(entities, dict) or not entities:
        raise MigrationError("Define at least one entity")
    for name, e in entities.items():
        if not isinstance(e, dict) or not e.get("key") or not e.get("source"):
            raise MigrationError(f"{name} needs source and key")
        extra = set(e) - {
            "source",
            "model",
            "key",
            "scope",
            "company_field",
            "modes",
            "disposition",
            "depends_on",
            "fields",
            "where",
            "date_field",
            "checks",
            "native_action",
            "conflict",
            "blobs",
        }
        if extra:
            raise MigrationError(f"{name} has unknown settings {sorted(extra)}")
        if not isinstance(key_parts(e), list) or not all(
            isinstance(k, str) for k in key_parts(e)
        ):
            raise MigrationError(f"{name} key must contain source field names")
        if e.get("scope", "company") not in ("company", "shared", "mixed") or e.get(
            "disposition", "load"
        ) not in ("load", "archive"):
            raise MigrationError(f"{name} has an invalid scope or disposition")
        if (
            len(companies) > 1
            and e.get("scope") != "shared"
            or e.get("scope") == "mixed"
        ) and not e.get("company_field"):
            raise MigrationError(
                f"{name} needs company_field to isolate multiple companies"
            )
        if not set(e.get("modes", ["opening", "native"])) <= {"opening", "native"}:
            raise MigrationError(f"{name} has unknown modes")
        fields = e.get("fields", {})
        if e.get("disposition", "load") == "load" and (
            not e.get("model") or not fields
        ):
            raise MigrationError(f"{name} needs model and field mappings")
        if e.get("conflict", "error") not in ("error", "update"):
            raise MigrationError(f"{name} has an invalid conflict policy")
        for col, raw in fields.items():
            s = expression(raw)
            if col in ("id", ".id") and e.get("disposition", "load") != "archive":
                raise MigrationError(f"{name}: record identity is controlled by key")
            if (
                not isinstance(s, dict)
                or ("source" in s) == ("const" in s)
                or set(s) - {"const", "source", "transform", "map", "ref", "many"}
            ):
                raise MigrationError(f"{name}.{col}: invalid field mapping")
            if "transform" in s and s["transform"] not in TRANSFORMS:
                raise MigrationError(f"{name}.{col}: unknown transform")
            if "ref" in s and not col.endswith("/id"):
                raise MigrationError(f"{name}.{col}: references must use /id")
        if not set(e.get("checks", {}).get("sum", [])) <= fields.keys():
            raise MigrationError(f"{name}: sums require mapped scalar columns")
        action = e.get("native_action")
        if action and (
            set(action) != {"method", "state_field", "from", "to"}
            or action["from"] == action["to"]
        ):
            raise MigrationError(f"{name}: invalid native workflow")
    ordered(entities)
