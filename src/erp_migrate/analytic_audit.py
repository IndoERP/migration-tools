"""Audit issued analytic fact identities against posted ERPForAll economic facts and dimensions."""

import json
import os
import tempfile
from collections import Counter, defaultdict
from datetime import date
from decimal import Context, Decimal, InvalidOperation, localcontext
from itertools import islice
from pathlib import Path

from .analytic_projection import _id, _json, scoped_input
from .mapping import MigrationError, load_project
from .target import Target

FACT_FIELDS = [
    "move_line_id",
    "company_id",
    "sealed",
    "active",
    "date",
    "name",
    "amount",
    "unit_amount",
    "partner_id",
    "general_account_id",
    "dimension_ids",
]


def number(value):
    try:
        n = Decimal(str(value))
    except InvalidOperation:
        raise MigrationError("Expected a decimal amount") from None
    if not n.is_finite() or abs(n.adjusted()) > 28 or len(n.as_tuple().digits) > 28:
        raise MigrationError("Unsupported recorded decimal precision")
    return n


def day(value):
    if not isinstance(value, str) or date.fromisoformat(value).isoformat() != value:
        raise MigrationError("Expected a recorded ISO date")
    return value


def bindings(raw, key):
    values = raw.get(key)
    if not isinstance(values, list):
        raise MigrationError(f"Missing reviewed {key} bindings")
    result = {}
    targets = set()
    for row in values:
        if not isinstance(row, list) or len(row) != 2:
            raise MigrationError(f"Expected a pair of numeric IDs in {key}")
        source, target = map(_id, row)
        if source in result or target in targets:
            raise MigrationError(f"Duplicate {key} binding")
        result[source] = target
        targets.add(target)
    return result


def original_id(mapped, sid):
    i = _id(sid)
    if i not in mapped:
        raise MigrationError("Missing reviewed source-to-target binding")
    return mapped[i]


def signature(row, account, partner):
    label = row["name"]
    if not isinstance(label, str):
        raise MigrationError("Expected the original analytic description")
    return (
        day(row["date"]),
        label,
        number(row["amount"]),
        number(row["unit_amount"]),
        account,
        partner,
    )


def read_batch(target, company, model, ids, fields):
    ids = sorted(set(ids))
    result = {}
    for start in range(0, len(ids), 100):
        result.update(target.records(company, model, ids[start : start + 100], fields))
    return result


def booked(target, company, items):
    grouped = defaultdict(list)
    after = 0
    while True:
        page = target.call(
            company,
            "account.analytic.line",
            "search_read",
            {
                "domain": [
                    ["company_id", "=", company],
                    ["move_line_id", "in", items],
                    ["active", "=", True],
                    ["id", ">", after],
                ],
                "fields": ["id", *FACT_FIELDS],
                "order": "id",
                "limit": 100,
                "load": None,
            },
        )
        if not page:
            break
        for row in page:
            if (
                _id(row["id"]) <= after
                or row["company_id"] != company
                or row["move_line_id"] not in items
                or row["sealed"] is not True
                or row["active"] is not True
            ):
                raise MigrationError(
                    "Expected ordered, active, sealed, company-owned journal facts"
                )
            after = row["id"]
            grouped[row["move_line_id"]].append(row)
        if len(page) < 100:
            break
    dimension_ids = [
        i for facts in grouped.values() for f in facts for i in f["dimension_ids"]
    ]
    if len(set(dimension_ids)) != len(dimension_ids):
        raise MigrationError("A dimension is referenced by multiple native facts")
    dims = read_batch(
        target,
        company,
        "account.analytic.line.dimension",
        dimension_ids,
        ["line_id", "account_id", "company_id"],
    )
    return grouped, dims


def compare(
    source, journal, native_facts, dimensions, scope, accounts, ledger, partners
):
    if (
        source["parent_state"] != "posted"
        or journal["parent_state"] != "posted"
        or journal["company_id"] != scope[1]
        or _id(source["source_company"]) != scope[0]
        or original_id(ledger, source["source_account"]) != journal["account_id"]
        or day(source["date"]) != journal["date"]
        or number(source["balance"]) != number(journal["balance"])
    ):
        raise MigrationError(
            "The native journal item does not match the posted source controls"
        )
    source_rows = source["facts"]
    if not isinstance(source_rows, list):
        raise MigrationError("Expected an array of issued analytic facts")
    claims = defaultdict(list)
    original_totals = defaultdict(Decimal)
    booked_totals = defaultdict(Decimal)
    native_by_key = defaultdict(list)
    economic = Decimal(0)
    for f in native_facts:
        economic += number(f["amount"])
        seen_axes = set()
        for i in f["dimension_ids"]:
            dim = dimensions[i]
            axis = _id(dim["account_id"])
            if (
                dim["company_id"] != scope[1]
                or dim["line_id"] != f["id"]
                or axis in seen_axes
            ):
                raise MigrationError(
                    "Unexpected native dimension parent, company or repeated account"
                )
            seen_axes.add(axis)
            key = (
                axis,
                signature(f, _id(f["general_account_id"]), f["partner_id"] or None),
            )
            native_by_key[key].append((f["id"], i))
            booked_totals[axis] += number(f["amount"])
        if not seen_axes:
            raise MigrationError("Posted economic fact lacks a verified dimension")
    for f in source_rows:
        if (
            _id(f["source_item"]) != source["source_item"]
            or _id(f["source_company"]) != scope[0]
        ):
            raise MigrationError(
                "An original fact belongs to another journal item or company"
            )
        axis, _ = original_id(accounts, f["source_axis"])
        partner_id = f["source_partner"]
        partner = None if partner_id is None else original_id(partners, partner_id)
        key = (axis, signature(f, original_id(ledger, f["source_account"]), partner))
        claims[key].append(_id(f["id"]))
        original_totals[axis] += key[1][2]
    pairs = []
    verified_dimensions = set()
    for key, source_ids in claims.items():
        matches = native_by_key.get(key, [])
        for sid in source_ids:
            if not matches:
                status = "unmatched"
            elif len(source_ids) != 1 or len(matches) != 1:
                status = "ambiguous"
            else:
                status = "verified"
            pair = {
                "source_fact": sid,
                "target_axis": key[0],
                "source_amount": str(key[1][2]),
                "status": status,
            }
            if status == "verified":
                pair.update(target_fact=matches[0][0], target_dimension=matches[0][1])
                verified_dimensions.add(matches[0][1])
            pairs.append(pair)
    totals = [
        {
            "target_axis": axis,
            "source": str(original_totals[axis]),
            "native": str(booked_totals[axis]),
            "difference": str(original_totals[axis] - booked_totals[axis]),
        }
        for axis in sorted(original_totals.keys() | booked_totals.keys())
    ]
    return {
        "source_item": source["source_item"],
        "target_item": journal["id"],
        "source_company": scope[0],
        "target_company": scope[1],
        "source_signed_journal": str(-number(source["balance"])),
        "native_economic_amount": str(economic),
        "native_fact_count": len(native_facts),
        "unpaired_native_dimensions": sorted(
            i
            for f in native_facts
            for i in f["dimension_ids"]
            if i not in verified_dimensions
        ),
        "dimensions": totals,
        "pairs": sorted(pairs, key=lambda r: r["source_fact"]),
    }


def audit(project, company=None):
    project = Path(project).resolve()
    scope, paths, walk, accounts = scoped_input(project, company, "analytic_audit")
    items, ledger, partners = (
        bindings(walk, k) for k in ("journal_items", "general_accounts", "partners")
    )
    target = Target(load_project(project).get("target", {}))
    counts = Counter()
    seen_items = set()
    seen_facts = set()
    with (
        localcontext(Context(prec=96)),
        paths["input"].open(encoding="utf-8") as source,
        tempfile.NamedTemporaryFile(
            mode="w", encoding="utf-8", dir=paths["output"].parent, delete=False
        ) as out,
    ):
        tmp = Path(out.name)
        try:
            while raw := list(islice(source, 100)):
                batch = [_json(line) for line in raw]
                tids = [original_id(items, r["source_item"]) for r in batch]
                if len(set(tids)) != len(tids) or seen_items.intersection(tids):
                    raise MigrationError("Repeated original journal item")
                seen_items.update(tids)
                journals = read_batch(
                    target,
                    scope[1],
                    "account.move.line",
                    tids,
                    ["date", "account_id", "balance", "company_id", "parent_state"],
                )
                facts, dims = booked(target, scope[1], tids)
                for r, tid in zip(batch, tids, strict=True):
                    result = compare(
                        r,
                        journals[tid],
                        facts[tid],
                        dims,
                        scope,
                        accounts,
                        ledger,
                        partners,
                    )
                    ids = [p["source_fact"] for p in result["pairs"]]
                    if len(set(ids)) != len(ids) or seen_facts.intersection(ids):
                        raise MigrationError("Repeated original analytic fact identity")
                    seen_facts.update(ids)
                    counts.update(p["status"] for p in result["pairs"])
                    counts["journal_items"] += 1
                    counts["unpaired_native_dimensions"] += len(
                        result["unpaired_native_dimensions"]
                    )
                    counts["unmatched_economic_totals"] += Decimal(
                        result["source_signed_journal"]
                    ) != Decimal(result["native_economic_amount"])
                    counts["unmatched_axis_totals"] += sum(
                        Decimal(d["difference"]) != 0 for d in result["dimensions"]
                    )
                    out.write(
                        json.dumps(result, sort_keys=True, separators=(",", ":")) + "\n"
                    )
            if not seen_items:
                raise MigrationError(
                    "An analytic audit needs at least one posted journal item"
                )
            out.flush()
            os.fsync(out.fileno())
            out.close()
            os.replace(tmp, paths["output"])
        except (KeyError, TypeError, ValueError) as exc:
            if isinstance(exc, MigrationError):
                raise
            raise MigrationError(
                "Malformed original or native analytic evidence"
            ) from None
        finally:
            tmp.unlink(missing_ok=True)
    return {
        "operation": "audit-analytic",
        "matched": all(
            counts[k] == 0
            for k in (
                "unmatched",
                "ambiguous",
                "unmatched_axis_totals",
                "unmatched_economic_totals",
                "unpaired_native_dimensions",
            )
        ),
        "target_company": scope[1],
        "counts": dict(counts),
    }
