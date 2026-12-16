"""Shared entry point for the CLI and MCP. Source rows stay in local staging."""

from __future__ import annotations

import difflib
import json
from contextlib import nullcontext
from decimal import Decimal
from itertools import chain, islice
from pathlib import Path

from . import acceptance, hr, mapping, progress
from .mapping import MigrationError, digest, expression, external_id
from .sources.common import SourceError
from .state import State
from .target import RequestTooLarge, Target, matches


def open_source(*args):
    from .sources import open_source as factory

    return factory(*args)


def _companies(config, options):
    companies = config["companies"]
    selected = options.get("company")
    if selected is None:
        return companies
    matched = [c for c in companies if str(c["target"]) == str(selected)]
    if not matched:
        raise MigrationError("Company is outside the configured cutover")
    return matched


def _enabled(config, company):
    return {
        k: v
        for k, v in config["entities"].items()
        if company["mode"] in v.get("modes", ["opening", "native"])
    }


def _identity(config, c, alias, keys, shared=False):
    scope = "shared" if shared else c["source"]
    if not shared and str(scope) == "shared":
        raise MigrationError(
            "Reserve source company identifier shared for neutral records"
        )
    return external_id(config["source_id"], scope, alias, keys)


def _schema(sources, config, target, companies, operation, graph):
    reports, metas, schemas = {}, {}, {}
    for c in companies:
        company = c["target"]
        for alias, e in _enabled(config, c).items():
            key = (company, e["source"])
            try:
                if key not in schemas:
                    schemas[key] = sources[company].discover(e["source"])
            except SourceError as exc:
                if operation not in ("discover", "map"):
                    raise
                reports[f"{company}/{alias}"] = {
                    "source": e["source"],
                    "source_gap": str(exc),
                }
                continue
            fields = schemas[key]
            if (
                "company_id" in fields
                and "company_field" not in e
                and config["source"].get("type") in ("odoo-mcp", "odoo-postgres", "odoo-rpc")
            ):
                raise MigrationError(
                    f"{alias}: set company_field to distinguish shared and company-specific Odoo rows"
                )
            needed = mapping.source_fields(e) + hr.source_links(config, alias)
            missing = set(needed) - fields.keys()
            if missing and operation not in ("discover", "map"):
                raise MigrationError(
                    f"{alias}: missing source fields {sorted(missing)}"
                )
            report = {
                "source": e["source"],
                "source_fields": len(fields),
                "missing_source_fields": sorted(missing),
                "unmapped": sorted(set(fields) - set(needed)),
                "disposition": e.get("disposition", "load"),
            }
            if operation == "discover":
                report["fields"] = {
                    k: {
                        a: v
                        for a, v in info.items()
                        if a
                        in (
                            "type",
                            "relation",
                            "required",
                            "readonly",
                            "string",
                            "store",
                        )
                    }
                    for k, info in fields.items()
                }
            if report["disposition"] == "load" and target is not None:
                model = e["model"]
                try:
                    meta = target.fields(company, model)
                except MigrationError as exc:
                    if operation not in ("discover", "map"):
                        raise
                    reports[f"{company}/{alias}"] = {
                        **report,
                        "target_gap": str(exc),
                        "extension_skill": "erpforall-extend-addon",
                    }
                    continue
                metas[(company, alias)] = meta
                suggestions = {}
                for name in report["unmapped"]:
                    candidates = (
                        [name]
                        if name in meta
                        else difflib.get_close_matches(name, meta, n=3, cutoff=0.8)
                    )
                    if candidates:
                        suggestions[name] = {
                            "candidates": candidates,
                            "reason": "technical name"
                            if name in meta
                            else "similar spelling",
                            "review_required": True,
                        }
                if operation in ("discover", "map"):
                    report["suggestions"] = suggestions
                if graph is not None:
                    entry = graph["models"].get(model, {})
                    report["kit"] = {
                        "owners": entry.get("owners", []),
                        "fields": {
                            k: {**v, "visible_on_target": k in meta}
                            for k, v in entry.get("fields", {}).items()
                        },
                        "parser_diagnostics": graph["diagnostics"],
                        "extension_skill": "erpforall-extend-addon",
                    }
                if operation in ("discover", "map"):
                    report["studio_fields"] = [k for k in fields if k.startswith("x_")]
                    report["unresolved"] = [
                        k for k in report["unmapped"] if k not in suggestions
                    ]
                    report["target_fields"] = {
                        k: {
                            a: v
                            for a, v in attrs.items()
                            if a in ("type", "relation", "required", "readonly")
                        }
                        for k, attrs in meta.items()
                    }
                if operation not in ("discover", "map"):
                    target.rights(company, model)
                    # Resolve the migration principal's access to external identifiers before loading.
                    target.ids(
                        company, model, ["__import__.migration_tools_access_probe"]
                    )
                    _validate_columns(alias, e, meta)
            reports[f"{company}/{alias}"] = report
    return reports, metas, schemas


def _validate_columns(alias, entity, meta):
    for col in entity["fields"]:
        field, _, suffix = col.partition("/")
        info = meta.get(field)
        if not info or info.get("readonly") is True:
            raise MigrationError(
                f"{alias}.{col}: field is missing, inaccessible or readonly on target"
            )
        kind = info.get("type")
        if kind in ("many2one", "many2many"):
            if suffix not in ("id", ".id"):
                raise MigrationError(
                    f"{alias}.{col}: relational fields require an explicit ID path"
                )
        elif suffix or kind == "one2many":
            raise MigrationError(f"{alias}.{col}: map child rows as their own entity")
    action = entity.get("native_action")
    if action and action["state_field"] not in meta:
        raise MigrationError(f"{alias}: missing native workflow state field")
    if entity.get("scope") != "shared" and any(
        col.split("/")[0] == "company_id" for col in entity["fields"]
    ):
        raise MigrationError(
            f"{alias}: company_id is bound by companies.target; omit from fields"
        )


def _graph(base, config, options):
    filename = options.get("kit_graph") or config.get("kit_graph")
    if not filename:
        return None
    contents = json.loads((base / filename).read_text())
    if contents.get("format") != "addon-graph/1":
        raise MigrationError("Expected erpforall-agent-kit addon-graph/1")
    models = {}
    for node in contents["nodes"]:
        if node.get("kind") == "field":
            model, _, field = node["name"].rpartition(".")
            models.setdefault(model, {}).setdefault("fields", {})[field] = {
                "file": node.get("file"),
                "line": node.get("line"),
            }
    for edge in contents.get("edges", []):
        kind = edge["kind"]
        if (
            kind in ("defines", "extends")
            and edge["to"].startswith("model:")
            and edge["from"].startswith("addon:")
        ):
            model = edge["to"].removeprefix("model:")
            models.setdefault(model, {}).setdefault("owners", []).append(
                {
                    "addon": edge["from"].removeprefix("addon:"),
                    "role": kind,
                    "file": edge.get("file"),
                    "line": edge.get("line"),
                }
            )
        if kind == "relates_to" and edge["from"].startswith("field:"):
            model, _, field = edge["from"].removeprefix("field:").rpartition(".")
            models.setdefault(model, {}).setdefault("fields", {}).setdefault(field, {})[
                "relation"
            ] = edge["to"].removeprefix("model:")
    return {"models": models, "diagnostics": contents.get("not_understood", [])}


def _archive_values(e, row, state, ref):
    values = {}
    if e.get("fields"):
        for col, raw in e["fields"].items():
            spec = expression(raw)
            # Preserve native types and relational structures in historical evidence.
            values[col] = (
                row[spec["source"]]
                if set(spec) == {"source"}
                else mapping.field_value(spec, row, ref)
            )
    else:
        values.update(row)
    for field in e.get("blobs", []):
        values[field] = state.prepare_blob(row[field])
    return values


def _stage(config, companies, sources, schemas, metas, state):
    count = {}
    for c in companies:
        company = c["target"]
        entities = _enabled(config, c)
        for alias in mapping.ordered(entities):
            count[f"{company}/{alias}"] = _stage_entity(
                config, c, entities, alias, sources[company], schemas, metas, state
            )
    state.index_stage()
    return count


def _stage_entity(config, c, entities, alias, source, schemas, metas, state):
    progress.report("stage", alias, 0)
    company = c["target"]
    e = entities[alias]
    archive = e.get("disposition") == "archive"
    columns = mapping.source_fields(e) + hr.source_links(config, alias)
    if archive and not e.get("fields"):
        columns = list(schemas[(company, e["source"])])
    accepted = excluded = 0

    def ref(other, value):
        if len(mapping.key_parts(entities[other])) != 1:
            raise MigrationError(
                f"Composite relationship to {other} needs a synthetic single key"
            )
        known = state.conn.execute(
            "SELECT xid FROM stage WHERE company=? AND entity=? AND source_key=?",
            (company, other, mapping.canonical([str(value)])),
        ).fetchall()
        if len(known) != 1:
            raise MigrationError(
                f"Missing or ambiguous source record in {other}"
            )
        return known[0][0]

    # Bound temporary transactions without retaining a page of attachments.
    required = frozenset(columns)
    rows = iter(source.rows(e["source"], columns))
    for first in rows:
        with state.atomic_batch():
            for row in chain((first,), islice(rows, 999)):
                if missing := required - row.keys():
                    raise MigrationError(
                        f"{alias}: extracted row lacks {sorted(missing)}"
                    )
                if not mapping.accepts(row, e, c):
                    excluded += 1
                    continue
                keys = mapping.own_key(row, e)
                shared = e.get("scope") == "shared" or (
                    e.get("scope") == "mixed"
                    and mapping.relation_id(row[e["company_field"]])
                    in (False, None, "")
                )
                xid = _identity(config, c, alias, keys, shared)
                if archive:
                    values = _archive_values(e, row, state, ref)
                else:
                    values = {}
                    for col, spec in e["fields"].items():
                        try:
                            values[col] = mapping.field_value(spec, row, ref)
                        except MigrationError as exc:
                            raise MigrationError(
                                f"{alias}.{col} ({xid}): {exc}"
                            ) from exc
                        mapped = expression(spec)
                        if (
                            "source" in mapped
                            and row[mapped["source"]] is False
                            and not mapped.get("map")
                            and metas[(company, alias)][col.partition("/")[0]].get(
                                "type"
                            )
                            != "boolean"
                        ):
                            values[col] = ""
                        if "ref" in mapped:
                            for value in filter(None, values[col].split(",")):
                                if not state.contains(company, value):
                                    raise MigrationError(
                                        f"{alias}.{col} ({xid}): referenced source record is missing"
                                    )
                    company_meta = metas[(company, alias)].get("company_id", {})
                    if company_meta and not company_meta.get("readonly"):
                        if shared and company_meta.get("required"):
                            raise MigrationError(
                                f"{alias}: target requires company-specific ownership"
                            )
                        values["company_id/.id"] = "" if shared else str(company)
                checksum = state.stage(
                    company, alias, xid, keys, values,
                    target_model=None if archive else e["model"],
                )
                if (
                    shared
                    and state.conn.execute(
                        "SELECT 1 FROM stage WHERE xid=? AND checksum<>? LIMIT 1",
                        (xid, checksum),
                    ).fetchone()
                ):
                    raise MigrationError(
                        f"{alias}: shared record has divergent company values"
                    )
                if config.get("employee_directory"):
                    hr.remember(state, config, company, alias, xid, row, shared)
                accepted += 1
        progress.report("stage", alias, accepted)
    progress.report("stage", alias, None)
    return {"selected": accepted, "filtered": excluded}


def _references(target, company, meta, rows, deferred=None):
    names = {}
    dbids = {}
    for data in rows:
        for col, value in data.items():
            field, _, suffix = col.partition("/")
            if not suffix or not value:
                continue
            comodel = meta[field].get("relation")
            if not comodel:
                raise MigrationError(f"{col}: target relation is unknown")
            if suffix == "id":
                names.setdefault(comodel, set()).update(value.split(","))
            else:
                try:
                    dbids.setdefault(comodel, set()).update(
                        int(v) for v in value.split(",")
                    )
                except ValueError:
                    raise MigrationError(f"{col}: invalid database ID") from None
    found = {}
    for model, wanted in names.items():
        ids = target.ids(company, model, wanted)
        missing = [
            name
            for name in wanted
            if name not in ids and not (deferred and deferred(model, name))
        ]
        if missing:
            raise MigrationError(
                f"{model}: missing {len(missing)} referenced external IDs"
            )
        found.update(ids)
        if ids:
            dbids.setdefault(model, set()).update(ids.values())
    for model, wanted in dbids.items():
        target.records(company, model, list(wanted), [])
    return found


def _inspect_batch(target, c, e, meta, batch, deferred=None):
    company = c["target"]
    model = e["model"]
    ids = target.ids(company, model, [row["xid"] for row in batch])
    data = {row["xid"]: json.loads(row["payload"]) for row in batch}
    refs = _references(target, company, meta, data.values(), deferred)
    columns = [x.partition("/")[0] for x in next(iter(data.values()))]
    return ids, target.records(company, model, ids.values(), columns), data, refs


def _batch(target, state, c, e, meta, batch, operation):
    company, model = c["target"], e["model"]
    verifying = operation == "reconcile"
    preview = operation == "dry-run"
    deferred = (lambda model, xid: state.will_load(company, model, xid)) if preview else None
    ids, records, data, refs = _inspect_batch(target, c, e, meta, batch, deferred)
    state.check_target_ids(company, batch, ids)
    pending = []
    checked = []
    prior_uncertain = set()
    for row in batch:
        xid = row["xid"]
        previous = state.previous(company, xid)
        if previous and previous["phase"] == "pending":
            prior_uncertain.add(xid)
        rid = ids.get(xid)
        if previous and previous["target_id"] and rid != previous["target_id"]:
            raise MigrationError(f"{model} ({xid}): target identity changed or missing")
        if (
            previous
            and previous["phase"] == "pending"
            and previous["checksum"] != row["checksum"]
        ):
            raise MigrationError(
                f"{model} ({xid}): source changed during an unconfirmed write"
            )
        if rid is None:
            if verifying:
                raise MigrationError(f"{model} ({xid}): missing target record")
            pending.append(row)
            continue
        # In a dry-run a target record can refer to a newly staged relation.
        incomplete = any(
            col.endswith("/id")
            and value
            and any(i not in refs for i in value.split(","))
            for col, value in data[xid].items()
        )
        different = (
            list(data[xid])
            if incomplete
            else matches(records[rid], data[xid], meta, refs)
        )
        if different:
            if (
                verifying
                or not previous
                or not previous["snapshot"]
                or e.get("conflict") != "update"
            ):
                raise MigrationError(
                    f"{model} ({xid}): values differ in {different}; review conflict before applying"
                )
            old = json.loads(previous["snapshot"])
            old_refs = _references(target, company, meta, [old])
            if old.keys() != data[xid].keys() or matches(
                records[rid], old, meta, old_refs
            ):
                raise MigrationError(
                    f"{model} ({xid}): target changed since the last verified load"
                )
            pending.append(row)
        else:
            checked.append((row, rid))
    if verifying or preview:
        return {
            "matched": len(checked),
            "to_load": len(pending),
            "loaded": 0,
            "warnings": 0,
        }, {xid: records[rid] for xid, rid in ids.items()} if verifying else records
    state.note_many(checked, "verified")
    warnings = 0
    if pending:
        cols = sorted(data[pending[0]["xid"]])
        rows = [[r["xid"], *[data[r["xid"]][col] for col in cols]] for r in pending]
        signature = digest([model, "load", cols, rows])
        key = state.delivery(company, signature)
        state.note_many([(row, ids.get(row["xid"])) for row in pending], "pending")
        try:
            target_ids, warnings = target.load(company, model, cols, rows, key)
        except RequestTooLarge:
            if not prior_uncertain:
                state.finish_delivery(company, signature)
            state.reject_delivery_rows(
                company, [r["xid"] for r in pending if r["xid"] not in prior_uncertain]
            )
            if len(pending) == 1:
                raise MigrationError(
                    f"{model} ({pending[0]['xid']}): one source record exceeds the target request size (HTTP 413)"
                ) from None
            # Each staged row has its own external identity. Keep aggregated business
            # documents, which have separate loaders, outside this retry path.
            middle = len(pending) // 2
            counts = {"matched": len(checked), "to_load": 0, "loaded": 0, "warnings": 0}
            for part in (pending[:middle], pending[middle:]):
                result, _ = _batch(target, state, c, e, meta, part, operation)
                for name, count in result.items():
                    counts[name] += count
            if prior_uncertain:
                state.finish_delivery(company, signature)
            return counts, records
        written, readback, data_after, refs_after = _inspect_batch(
            target, c, e, meta, pending
        )
        state.check_target_ids(company, pending, written)
        loaded = list(zip(pending, target_ids, strict=True))
        for row, rid in loaded:
            xid = row["xid"]
            if written.get(xid) != rid or matches(
                readback[rid], data_after[xid], meta, refs_after
            ):
                raise MigrationError(
                    f"{model} ({xid}): target read-back differs after load"
                )
        state.note_many(loaded, "loaded")
        state.finish_delivery(company, signature)
    return {
        "matched": len(checked),
        "to_load": 0,
        "loaded": len(pending),
        "warnings": warnings,
    }, records


def _action(target, state, c, e, batch, operation):
    action = e["native_action"]
    company, model = c["target"], e["model"]
    xids = [r["xid"] for r in batch]
    ids = target.ids(company, model, xids)
    field = action["state_field"]
    data = target.records(company, model, ids.values(), [field])
    for xid in xids:
        if xid not in ids and operation == "dry-run":
            continue
        if xid not in ids:
            raise MigrationError(f"{model}: missing workflow record {xid}")
        rid = ids[xid]
        actual = data[rid][field]
        if actual == action["to"]:
            continue
        if actual != action["from"] or operation == "reconcile":
            raise MigrationError(f"{model} ({xid}): unexpected native workflow state")
        if operation == "dry-run":
            continue
        signature = digest([model, xid, rid, action])
        token = state.delivery(company, signature)
        target.call(company, model, action["method"], {"ids": [rid]}, token)
        if target.records(company, model, [rid], [field])[rid][field] != action["to"]:
            raise MigrationError(
                f"{model} ({xid}): native workflow postcondition failed"
            )
        state.finish_delivery(company, signature)


def _execute(operation, config, companies, target, state, metas):
    reports = {}
    batch_size = config.get("batch_size", 100)
    if type(batch_size) is not int or not 1 <= batch_size <= 1000:
        raise MigrationError("batch_size must be between 1 and 1000")
    for c in companies:
        company = c["target"]
        entities = _enabled(config, c)
        order = mapping.ordered(entities)
        from . import business

        grouped = {}
        roles = config.get("cutover", {}).get("roles", {})
        grouping_called = False
        for alias in order:
            progress.report(operation, alias, 0)
            e = entities[alias]
            if not grouping_called and roles.get(alias) in {
                "opening-ledger",
                "native-ledger",
            }:
                grouped = business.accounting(
                    operation, config, c, target, state, metas
                )
                grouping_called = True
            if alias in grouped:
                stats = grouped[alias]
                reports[f"{company}/{alias}"] = stats
                progress.report(operation, alias, stats["loaded"] + stats["matched"])
                if not e.get("native_action"):
                    progress.report(operation, alias, None)
                continue
            processed = 0
            stats = {
                "matched": 0,
                "to_load": 0,
                "loaded": 0,
                "warnings": 0,
                "archived": 0,
            }
            sums = {
                field: [Decimal(0), Decimal(0)]
                for field in e.get("checks", {}).get("sum", [])
            }
            for batch in state.batches(company, alias, batch_size):
                if e.get("disposition") == "archive":
                    fields = e.get("blobs", [])
                    if operation == "reconcile":
                        for row in batch:
                            evidence = state.archive_read(company, row["xid"])
                            if row["checksum"] != evidence["checksum"]:
                                raise MigrationError(
                                    f"{alias}: archive differs from source"
                                )
                            for field in fields:
                                state.verified_blob(evidence["data"].get(field))
                    elif operation == "dry-run":
                        for row in batch:
                            existing = state.conn.execute(
                                "SELECT checksum FROM archive WHERE namespace=? AND company=? AND xid=?",
                                (state.namespace, company, row["xid"]),
                            ).fetchone()
                            if existing and row["checksum"] != existing["checksum"]:
                                raise MigrationError(
                                    f"{alias}: archive differs from existing evidence"
                                )
                    else:
                        state.save_archives(batch, fields)
                    stats["archived"] += len(batch)
                    progress.report(operation, alias, stats["archived"])
                    continue
                delta, actual = _batch(
                    target, state, c, e, metas[(company, alias)], batch, operation
                )
                for k, v in delta.items():
                    stats[k] += v
                if operation == "reconcile" and sums:
                    for row in batch:
                        payload = json.loads(row["payload"])
                        for field, (left, right) in sums.items():
                            source_value = payload[field]
                            target_value = actual[row["xid"]][field]
                            sums[field] = [
                                left + Decimal(str(source_value or 0)),
                                right + Decimal(str(target_value or 0)),
                            ]
                processed += len(batch)
                progress.report(operation, alias, processed)
            if operation in ("reconcile", "dry-run"):
                # Deduplicate only missing keys. A UNION of all historical and staged
                # identities would materialize the entire snapshot before comparison.
                extras = state.conn.execute(
                    """SELECT count(*) FROM (
                    SELECT r.xid FROM records r
                    WHERE r.namespace=?1 AND r.company=?2 AND r.entity=?3
                      AND NOT EXISTS (SELECT 1 FROM stage s
                          WHERE s.company=?2 AND s.entity=?3 AND s.xid=r.xid)
                    UNION
                    SELECT a.xid FROM archive a
                    WHERE a.namespace=?1 AND a.company=?2 AND a.entity=?3
                      AND NOT EXISTS (SELECT 1 FROM stage s
                          WHERE s.company=?2 AND s.entity=?3 AND s.xid=a.xid))""",
                    (state.namespace, company, alias),
                ).fetchone()[0]
                if extras:
                    raise MigrationError(
                        f"{alias}: {extras} previously migrated source keys are absent from this snapshot"
                    )
            if operation == "reconcile":
                stats["sums"] = {
                    f: {"source": str(v[0]), "target": str(v[1])}
                    for f, v in sums.items()
                }
            reports[f"{company}/{alias}"] = stats
            if not e.get("native_action"):
                progress.report(operation, alias, None)
        # Run workflows only after all parents and detail lines have been loaded.
        for alias in order:
            e = entities[alias]
            if e.get("native_action"):
                for batch in state.batches(company, alias, batch_size):
                    _action(target, state, c, e, batch, operation)
                progress.report(operation, alias, None)
    return reports


def checkpoint_namespace(config):
    return digest(
        [
            config["source_id"],
            {k: config.get("target", {}).get(k) for k in ("url", "database", "id")},
        ]
    )


def run(operation, project, **options):
    """Run an operation. Caller selects a server-local project and optional target company."""
    project = Path(project).resolve()
    try:
        return _run(operation, project, options)
    except (MigrationError, SourceError):
        raise
    except (ValueError, KeyError, TypeError, OSError) as exc:
        # Source adapters can include credential-bearing upstream diagnostics. Never echo arbitrary errors.
        raise MigrationError(
            f"{operation} failed ({type(exc).__name__}); check project and source configuration"
        ) from None


def _run(operation, project, options):
    operation = (
        operation.replace("-", " ") if operation.startswith("archive-") else operation
    )
    operations = {
        "discover",
        "map",
        "plan",
        "dry-run",
        "apply",
        "resume",
        "reconcile",
        "status",
        "archive search",
        "archive read",
        "archive blob",
    }
    if operation not in operations:
        raise MigrationError(f"Unknown operation {operation}")
    config = mapping.load_project(project)
    if (
        operation == "status"
        and options.get("brief")
        and "original_files" in config
        and not config.get("entities")
    ):
        from .original_files import brief_status

        return {"version": 1, "operation": "status", **brief_status(config, project, options.get("company"))}
    mapping.validate(config)
    from . import business

    try:
        business.validate(config)
    except ValueError as exc:
        raise MigrationError(str(exc)) from None
    companies = _companies(config, options)
    response = {"version": 1, "operation": operation}
    namespace = checkpoint_namespace(config)
    state = State(
        project.parent / config.get("state_path", ".migration-tools/state.sqlite3"),
        namespace,
        read_only=operation == "status",
    )
    writer = operation in ("apply", "resume")
    try:
        if operation == "status" or operation.startswith("archive "):
            # Read the binding and its private records from one SQLite snapshot.
            state.conn.execute("BEGIN")
        for c in companies:
            state.check_binding(c)
        if operation == "status":
            if options.get("brief"):
                summary = state.brief(
                    [c["target"] for c in companies],
                    mapping.checkpoint_binding(config),
                    config.get("target", {}).get("database"),
                    status_rows=options.get("status_rows", False),
                )
                if "original_files" in config:
                    from .original_files import brief_status

                    summary["original_files"] = brief_status(
                        config, project, options.get("company")
                    )
                return {**response, **summary}
            return {
                **response,
                "companies": {
                    str(c["target"]): state.status(c["target"]) for c in companies
                },
            }
        if operation.startswith("archive "):
            if len(companies) != 1:
                raise MigrationError("Select one company for archive operations")
            company = companies[0]["target"]
            if operation == "archive search":
                query, limit = options.get("query", ""), int(options.get("limit", 50))
                result = (
                    state.archive_for_target(company, query, limit, config["entities"])
                    if query.startswith("target:")
                    else state.archive_search(company, query, limit)
                )
            elif operation == "archive read":
                result = state.archive_read(company, options["xid"])
            else:
                result = state.blob(
                    company, options["xid"], options["field"], options.get("output")
                )
            return {**response, "company": company, "result": result}
        with state.exclusive() if writer else nullcontext():
            source = open_source(config["source"], project.parent)
            payroll_sources = []
            try:
                loads = any(
                    e.get("disposition") != "archive"
                    for c in companies
                    for e in _enabled(config, c).values()
                )
                need_target = (
                    loads
                    or config.get("opening_stock")
                    or config.get("native_stock")
                    or config.get("trade_control")
                    or config.get("cutover", {}).get("native_documents")
                ) and (operation != "discover" or config.get("target"))
                target = Target(config.get("target", {})) if need_target else None
                if config.get("trade_control") and (writer or operation == "dry-run"):
                    from .trade import preflight

                    for c in companies:
                        preflight(c["target"], target)
                sources = {
                    c["target"]: source.for_company(c["source"])
                    if hasattr(source, "for_company")
                    else source
                    for c in companies
                }
                if config.get("cutover", {}).get("legacy_catalog_units"):
                    from .legacy_units import CatalogUnits

                    sources = {
                        company: CatalogUnits(adapter, config["source_id"])
                        for company, adapter in sources.items()
                    }
                if "payroll16" in config:
                    from .payroll import PayrollProjection

                    for c in companies:
                        co = c["target"]
                        wrapper = PayrollProjection(
                            sources[co], c, config["payroll16"], config["source_id"]
                        )
                        payroll_sources.append(wrapper)
                        sources[co] = wrapper
                reports, meta, schemas = _schema(
                    sources,
                    config,
                    target,
                    companies,
                    operation,
                    _graph(project.parent, config, options),
                )
                if operation in ("discover", "map"):
                    return {**response, "entities": reports}
                order = {
                    str(c["target"]): mapping.ordered(_enabled(config, c))
                    for c in companies
                }
                if operation == "plan":
                    return {**response, "order": order, "entities": reports}
                if config.get("employee_directory"):
                    hr.initialize(state)
                counts = _stage(config, companies, sources, schemas, meta, state)
                controls = acceptance.evaluate(config, companies, state, target, meta)
                if writer:
                    # Block known invalid references and conflicts before the first target mutation.
                    _execute("dry-run", config, companies, target, state, meta)
                    hr.process("dry-run", config, companies, target, state, meta)
                    business.stock("dry-run", config, companies, target, state)
                    if config.get("native_stock"):
                        from .native_stock import execute as replay

                        replay("dry-run", config, companies, target, state)
                    if config.get("cutover", {}).get("native_documents"):
                        business.documents("dry-run", config, companies, target, state)
                    state.conn.execute("SAVEPOINT run_bindings")
                    try:
                        for c in companies:
                            state.check_binding(c, establish=True)
                            total = sum(
                                counts[f"{c['target']}/{alias}"]["selected"]
                                for alias in order[str(c["target"])]
                            )
                            state.begin_run(
                                c["target"], mapping.checkpoint_binding(config), total
                            )
                    except BaseException:
                        state.conn.execute("ROLLBACK TO run_bindings")
                        raise
                    finally:
                        state.conn.execute("RELEASE run_bindings")
                results = _execute(operation, config, companies, target, state, meta)
                directory = hr.process(
                    operation, config, companies, target, state, meta
                )
                opening_stock = business.stock(
                    operation, config, companies, target, state
                )
                documents = (
                    business.documents(operation, config, companies, target, state)
                    if config.get("cutover", {}).get("native_documents")
                    else {}
                )
                stock_replay = {}
                if config.get("native_stock"):
                    from .native_stock import execute as replay

                    stock_replay = replay(operation, config, companies, target, state)
                trade_evidence = {}
                if operation == "reconcile" and config.get("trade_control"):
                    from .trade import audit

                    trade_evidence = audit(config, companies, target, state)
                if operation == "reconcile":
                    controls = acceptance.evaluate(
                        config, companies, state, target, meta, readback=True
                    )
                if not writer:
                    # A first apply might have bound a company during the remote reads.
                    for c in companies:
                        state.check_binding(c)
                else:
                    for c in companies:
                        state.finish_run(c["target"])
                return {
                    **response,
                    "acceptance": controls,
                    "trade_control": trade_evidence,
                    "counts": counts,
                    "entities": results,
                    "opening_stock": opening_stock,
                    "employee_directory": directory,
                    "native_documents": documents,
                    "stock_replay": stock_replay,
                }
            finally:
                for wrapper in payroll_sources:
                    wrapper.close()
                if callable(close := getattr(source, "close", None)):
                    close()
    finally:
        state.close()
