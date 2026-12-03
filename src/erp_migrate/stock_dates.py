"""Effective UTC dates on original stock completions and their valuation layers."""

import re
from datetime import UTC, date, datetime
from zoneinfo import ZoneInfo, ZoneInfoNotFoundError

from .mapping import MigrationError, relation_id


def effective(value):
    """Keep date-only evidence at day precision and normalize instants to UTC."""
    raw = str(value)
    try:
        if re.fullmatch(r"\d{4}-\d{2}-\d{2}", raw):
            return date.fromisoformat(raw)
        if not re.fullmatch(
            r"\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d{1,6})?(?:Z|[+-]\d{2}:\d{2})?",
            raw,
        ):
            raise ValueError
        stamp = datetime.fromisoformat(raw)
        return (
            stamp.replace(tzinfo=UTC) if stamp.tzinfo is None else stamp.astimezone(UTC)
        )
    except (ValueError, OverflowError):
        raise MigrationError(
            "Stock effective date requires an ISO day or UTC instant"
        ) from None


def require_pending(value):
    # button_validate owns the transaction timestamp. A scheduled date cannot
    # supply the completion instant, including when resuming a partially staged return.
    source = effective(value)
    if isinstance(source, datetime) or source != datetime.now(UTC).date():
        raise MigrationError(
            "The target stock validation uses its current UTC time and cannot preserve "
            "this source effective date. Historical inventory requires a native dated "
            "completion before replay. No pending transfer can be validated."
        )


def same_instant(model, expected, value):
    observed = effective(value)
    if not isinstance(observed, datetime):
        raise MigrationError(f"{model} is missing its effective completion time")
    if (observed if isinstance(expected, datetime) else observed.date()) != expected:
        raise MigrationError(
            f"{model} effective completion time differs from source evidence"
        )


def read_batches(target, company, model, ids, fields):
    keys = list(dict.fromkeys(ids))
    out = {}
    for start in range(0, len(keys), 200):
        out.update(target.records(company, model, keys[start : start + 200], fields))
    return out


def pages(target, company, model, key, ids, fields):
    values = sorted(set(ids))
    for start in range(0, len(values), 200):
        last = 0
        while True:
            rows = target.call(
                company,
                model,
                "search_read",
                {
                    "domain": [
                        ["company_id", "=", company],
                        [key, "in", values[start : start + 200]],
                        ["id", ">", last],
                    ],
                    "fields": ["id", *fields],
                    "limit": 200,
                    "order": "id",
                    "load": None,
                },
            )
            yield from rows
            if len(rows) < 200:
                break
            if rows[-1]["id"] <= last:
                raise MigrationError("Valuation evidence page did not advance")
            last = rows[-1]["id"]


def valuation_scopes(target, company):
    modules = target.call(
        company,
        "ir.module.module",
        "search_read",
        {
            "domain": [
                ["name", "in", ["stock_account", "valuation"]],
                ["state", "=", "installed"],
            ],
            "fields": ["name"],
            "limit": 2,
        },
    )
    installed = {m["name"] for m in modules}
    if "stock_account" in installed:
        # Stock Account configures optional management books. Its engine tables
        # have no public read grant by default. With a configured book the
        # importer must establish read access before allowing any stock mutation.
        books = target.call(
            company,
            "stock.cost.book",
            "search_count",
            {
                "domain": [["company_id", "=", company]],
            },
        )
        if type(books) is not int:
            raise MigrationError("Cannot establish the scope of stock valuation books")
        if books:
            for model in (
                "stock.valuation.source.alloc",
                "stock.valuation.source",
                "stock.valuation.layer",
                "stock.valuation.journal",
            ):
                target.call(
                    company,
                    model,
                    "search_read",
                    {
                        "domain": [["company_id", "=", company]],
                        "fields": ["id"],
                        "limit": 1,
                    },
                )
        else:
            installed.remove("stock_account")
    if "valuation" in installed:
        target.call(
            company,
            "stock.cost.distribution",
            "search_read",
            {
                "domain": [["company_id", "=", company]],
                "fields": ["id", "recognition_date"],
                "limit": 1,
            },
        )
    return installed


def stock_times(target, company, expected_by_picking, valuation=None):
    """Check all completed movements in batches before a continuation can write."""
    sources, units, detail = {}, {}, {}

    def assign(owners, ids, source):
        for ident in ids:
            if ident in owners:
                raise MigrationError(
                    "A completed stock record belongs to multiple source transfers"
                )
            owners[ident] = source

    picks = read_batches(
        target,
        company,
        "stock.picking",
        expected_by_picking,
        ["date_done", "move_ids", "move_line_ids"],
    )
    if picks.keys() != expected_by_picking.keys():
        raise MigrationError("Missing original completed transfer")
    for ident, header in picks.items():
        value = effective(expected_by_picking[ident])
        same_instant("Transfer", value, header["date_done"])
        if not header["move_ids"] or not header["move_line_ids"]:
            raise MigrationError("Completed transfer lacks moves or executed details")
        assign(units, header["move_ids"], value)
        assign(detail, header["move_line_ids"], value)
    if not picks:
        return
    for model, expected, fields in [
        ("stock.move", units, ["date", "done_at"]),
        ("stock.move.line", detail, ["done_at"]),
    ]:
        rows = read_batches(target, company, model, expected, fields)
        if rows.keys() != expected.keys():
            raise MigrationError(f"Missing original completed {model}")
        for ident, row in rows.items():
            for field in fields:
                same_instant(f"{model}.{field}", expected[ident], row[field])

    installed = valuation_scopes(target, company) if valuation is None else valuation
    if "stock_account" in installed:
        for row in pages(
            target,
            company,
            "stock.valuation.source.alloc",
            "move_line_id",
            detail,
            ["move_line_id", "source_id", "correction_id"],
        ):
            if row["correction_id"]:
                continue  # A later correction owns its independent effective date.
            sid = relation_id(row["source_id"])
            expected = detail[relation_id(row["move_line_id"])]
            if sources.setdefault(sid, expected) != expected:
                raise MigrationError(
                    "Valuation source spans conflicting completion dates"
                )
        original = read_batches(
            target, company, "stock.valuation.source", sources, ["effective_time"]
        )
        if original.keys() != sources.keys():
            raise MigrationError("Missing stock valuation source date")
        for sid, row in original.items():
            same_instant("Stock valuation source", sources[sid], row["effective_time"])
        for model in ("stock.valuation.layer", "stock.valuation.journal"):
            for row in pages(
                target,
                company,
                model,
                "source_id",
                sources,
                ["source_id", "effective_time"],
            ):
                same_instant(
                    model, sources[relation_id(row["source_id"])], row["effective_time"]
                )
    if "valuation" in installed:
        zone = None
        for row in pages(
            target,
            company,
            "stock.cost.distribution",
            "move_line_id",
            detail,
            ["move_line_id", "recognition_date"],
        ):
            source = detail[relation_id(row["move_line_id"])]
            if isinstance(source, datetime):
                if zone is None:
                    company_row = target.records(
                        company, "res.company", [company], ["tz"]
                    )[company]
                    try:
                        zone = ZoneInfo(company_row["tz"] or "UTC")
                    except (ZoneInfoNotFoundError, ValueError):
                        raise MigrationError(
                            "Invalid valuation company timezone"
                        ) from None
                source = source.astimezone(zone).date()
            if effective(row["recognition_date"]) != source:
                raise MigrationError(
                    "Stock cost distribution recognition date differs from source"
                )
