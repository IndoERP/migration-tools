"""Create a local ERPForAll project from a completed Studio CSV export."""

from __future__ import annotations

import argparse
import csv
import json
import os
import tempfile
from datetime import date
from pathlib import Path

import yaml

from . import mapping
from .mapping import MigrationError
from .native_connectors import csv_source
from .sources import open_source
from .sources.common import NAME, SourceError

_TRANSFORMS = {
    "copy",
    "trim",
    "lower",
    "upper",
    "integer",
    "boolean",
    "date",
    "decimal",
}


def _unique(pairs):
    result = dict(pairs)
    if len(result) != len(pairs):
        raise MigrationError("Duplicate key in Studio job")
    return result


def _pipeline(job):
    """Find the output contract by following links, independent of canvas order."""
    if (
        type(job["version"]) is not int
        or job["version"] != 1
        or set(job) != {"version", "name", "nodes", "links"}
    ):
        raise MigrationError("Expected a version 1 Studio job")
    nodes = {}
    for node in job["nodes"]:
        key = node["id"]
        if type(key) is not int or not 0 <= key < 2**32 or key in nodes:
            raise MigrationError("Invalid or duplicate node ID")
        if set(node) - {"id", "kind", "x", "y", "key", "value", "mapping"} or not all(
            isinstance(node[name], str) for name in ("kind", "key", "value")
        ):
            raise MigrationError("Invalid Studio component")
        if node["kind"] != "module" and node.get("mapping") is not None:
            raise MigrationError("Only module nodes can define field mappings")
        nodes[key] = node
    edges, incoming = {}, set()
    for link in job["links"]:
        a, b = link["from"], link["to"]
        if (
            set(link) != {"from", "to"}
            or type(a) is not int
            or type(b) is not int
            or a not in nodes
            or b not in nodes
            or a in edges
            or b in incoming
        ):
            raise MigrationError("Expected one linear Studio job")
        edges[a] = b
        incoming.add(b)
    starts = nodes.keys() - incoming
    if len(starts) != 1:
        raise MigrationError("Connect all nodes before exporting")
    current = starts.pop()
    ordered = []
    while True:
        ordered.append(nodes.pop(current))
        if current not in edges:
            break
        current = edges[current]
    kinds = [n["kind"] for n in ordered]
    if (
        nodes
        or kinds[0] != "csv"
        or kinds[-2:] != ["module", "output"]
        or set(kinds[1:-2]) - {"filter", "required", "rename", "select", "lookup"}
    ):
        raise MigrationError("Connect one module mapping immediately before CSV output")
    if ordered[0]["key"] == ordered[-1]["key"]:
        raise MigrationError("Use distinct input and output files")
    if kinds.count("lookup") > 8:
        raise MigrationError("Use at most eight lookup tables per job")
    return ordered


def _entity(node, scope):
    model, spec = node["key"], node["mapping"]
    if (
        node["value"] != ""
        or set(spec) != {"module", "fields"}
        or not all(NAME.fullmatch(part) for part in model.split("."))
        or not NAME.fullmatch(spec["module"])
    ):
        raise MigrationError("Expected technical module and model names")
    fields = {}
    for field in spec["fields"]:
        name = field["target"]
        if not NAME.fullmatch(name) or name in fields:
            raise MigrationError("Expected distinct scalar field names")
        if (
            set(field) - {"target", "source", "required", "fallback", "transform"}
            or type(field.get("required", False)) is not bool
            or not (
                field.get("source", "").strip() or field.get("fallback", "").strip()
            )
            or field.get("transform", "copy") not in _TRANSFORMS
        ):
            raise MigrationError("Invalid Studio mapping field")
        fields[name] = field
    identities = fields.keys() & {"id", "external_id"}
    if len(identities) != 1:
        raise MigrationError("Map exactly one source key to id or external_id")
    key = identities.pop()
    identity = fields[key]
    if (
        identity.get("required") is not True
        or not identity["source"].strip()
        or identity.get("fallback", "") != ""
    ):
        raise MigrationError(
            "Use a required source column without a fallback as the key"
        )
    # A source company is a filter. The engine binds writable company_id
    # using the selected target company instead of copying source IDs.
    companies = fields.keys() & {"company", "company_id"}
    if len(companies) > 1 or (scope == "mixed" and not companies):
        raise MigrationError("Map one source company column to company or company_id")
    entity = {
        "source": model,
        "model": model,
        "key": key,
        "scope": scope,
        "fields": {n: n for n in fields if n != key and n not in companies},
        "conflict": "error",
    }
    if companies:
        company = companies.pop()
        if (
            not fields[company]["source"].strip()
            or fields[company].get("fallback", "") != ""
        ):
            raise MigrationError("Use a source column without a fallback for company")
        entity["company_field"] = company
    return entity, list(fields)


def _csv_file(node, base):
    lookup = node["kind"] == "lookup"
    filename = node["value" if lookup else "key"]
    path = Path(filename)
    if (
        path.is_absolute()
        or filename.endswith("/")
        or ".." in path.parts
        or (node["kind"] != "csv" and path.suffix.lower() != ".csv")
        or any(c in filename for c in ("\\", ":", "\0"))
    ):
        raise MigrationError("Expected a CSV file inside the job folder")
    current = base
    for part in path.parts:
        current = current / part
        if current.is_symlink():
            raise MigrationError("CSV paths cannot contain symbolic links")
    if not current.is_file():
        if lookup:
            raise MigrationError("Keep the company lookup CSV beside the job")
        if node["kind"] == "csv":
            raise MigrationError("Keep the input CSV available to verify company scope")
        raise MigrationError("Run the Studio job first to create its CSV output")
    sep = "," if lookup else node["value"] or ","
    if sep == r"\t":
        sep = "\t"
    if sep != "\t" and (len(sep) != 1 or not "!" <= sep <= "~" or sep == '"'):
        raise MigrationError("Invalid CSV delimiter")
    return {"path": filename, "delimiter": sep}


def _check_company(steps, base, entity):
    """Trace the original company column through the job without reading data rows."""
    source = _csv_file(steps[0], base)
    path = base / source["path"]
    if reader := csv_source(path, source["delimiter"]):
        headers = list(reader.discover("csv"))
    else:
        with path.open(encoding="utf-8-sig", newline="") as stream:
            headers = next(
                csv.reader(stream, delimiter=source["delimiter"], strict=True), []
            )
    if (
        not headers
        or any(not h.strip() for h in headers)
        or len(set(headers)) != len(headers)
    ):
        raise MigrationError("Expected distinct, nonempty input CSV headers")
    columns = {name: name for name in headers}
    for step in steps[1:-2]:
        key = step["key"]
        if step["kind"] == "select":
            columns = {name: columns[name] for name in map(str.strip, key.split(","))}
        elif step["kind"] == "rename":
            source_name = columns.pop(key)
            if step["value"] in columns:
                raise MigrationError("Duplicate column after rename")
            columns[step["value"]] = source_name
        elif step["kind"] == "lookup":
            if (
                key not in columns
                or key == "company_id"
                or columns.get("company_id") != "company_id"
                or Path(step["value"]) == Path(steps[-1]["key"])
            ):
                raise MigrationError("Invalid company lookup in Studio job")
            _csv_file(step, base)
    fields = steps[-2]["mapping"]["fields"]
    if any(f.get("source") and f["source"] not in columns for f in fields):
        raise MigrationError("Input CSV headers differ from the saved job")
    # An isolated extract may have no company column. Prefer the technical ID
    # when the extract also contains a company display name.
    for label in ("company_id", "company"):
        matches = [h for h in headers if h.strip().casefold() == label]
        if len(matches) > 1:
            raise MigrationError("Ambiguous company columns in the input CSV")
        if matches:
            break
    else:
        return
    # A filter in the job does not prove that an earlier CSV was exported
    # with that filter. The migration engine must be able to check each row.
    for field in fields:
        if (
            field["target"] == entity.get("company_field")
            and columns[field["source"]] == matches[0]
            and field.get("transform", "copy") in {"copy", "trim"}
        ):
            return
    raise MigrationError(
        "Map the source company column to company or company_id using copy or trim"
    )


def _project(args, base):
    with args.job.open("rb") as stream:
        raw = stream.read(1024 * 1024 + 1)
    if len(raw) > 1024 * 1024:
        raise MigrationError("Job exceeds the Studio size limit")
    steps = _pipeline(json.loads(raw, object_pairs_hook=_unique))
    entity, expected = _entity(steps[-2], args.scope)
    _check_company(steps, base, entity)
    model = entity["model"]
    alias = model if args.alias is None else args.alias
    if not all(NAME.fullmatch(part) for part in alias.split(".")):
        raise MigrationError("Use a technical entity alias")
    if args.company == "shared" or any(
        not s.strip() or s != s.strip() or not s.isprintable()
        for s in (args.source_id, args.company)
    ):
        raise MigrationError("Use stable source and company identifiers")
    if date.fromisoformat(args.cutoff).isoformat() != args.cutoff:
        raise MigrationError("Use YYYY-MM-DD for the cutoff")
    entry = _csv_file(steps[-1], base)
    config = {
        "version": 1,
        "source_id": args.source_id,
        "source": {"type": "file", "entities": {model: entry}},
        "target": {"url": "http://127.0.0.1:8069", "token_env": "ERP_TOKEN"},
        "companies": [
            {
                "source": args.company,
                "target": args.target_company,
                "mode": args.mode,
                "cutoff": args.cutoff,
            }
        ],
        "entities": {alias: entity},
    }
    mapping.validate(config)
    if list(open_source(config["source"], base).discover(model)) != expected:
        raise MigrationError("CSV headers differ from the saved module mapping")
    return config


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("job", type=Path)
    parser.add_argument(
        "--project", required=True, type=Path, help="New YAML file beside the job"
    )
    parser.add_argument(
        "--source-id", required=True, help="Stable source system identifier"
    )
    parser.add_argument("--company", required=True, help="Source company identifier")
    parser.add_argument("--target-company", type=int, required=True)
    parser.add_argument(
        "--cutoff", required=True, help="Company cutoff policy (YYYY-MM-DD)"
    )
    parser.add_argument("--mode", choices=("opening", "native"), default="opening")
    parser.add_argument(
        "--scope", choices=("company", "shared", "mixed"), default="company"
    )
    parser.add_argument(
        "--alias", help="Stable entity alias, defaults to the model name"
    )
    args = parser.parse_args(argv)
    try:
        if args.job.is_symlink() or not args.job.is_file():
            raise MigrationError("Select a regular Studio job file")
        base = args.job.resolve().parent
        path = args.project
        if path.parent == Path("."):
            path = base / path
        if path.parent.resolve() != base or path.suffix.lower() not in {
            ".yaml",
            ".yml",
        }:
            raise MigrationError("Save the YAML project beside the job")
        config = _project(args, base)
        # Publish a complete, private file without replacing an existing project.
        with tempfile.NamedTemporaryFile(dir=base, mode="w", encoding="utf-8") as tmp:
            yaml.safe_dump(config, tmp, sort_keys=False)
            tmp.flush()
            os.link(tmp.name, base / path.name)
    except FileExistsError:
        parser.error("Project already exists. Choose a new name.")
    except MigrationError as exc:
        parser.error(str(exc))
    except (
        SourceError,
        csv.Error,
        KeyError,
        AttributeError,
        TypeError,
        ValueError,
        RecursionError,
        OSError,
    ):
        parser.error(
            "Cannot export project. Check the job, prepared CSV and project folder."
        )
    print(
        "Project created locally. Review company scope and target before running dry-run."
    )


if __name__ == "__main__":
    main()
