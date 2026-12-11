"""Resolve an existing service quotation without creating a second sales document."""

from decimal import Decimal
from uuid import uuid4

from .mapping import MigrationError


def staged_quote_identity(target, company, order, imported, expected, *, export=False):
    """Verify the persisted quotation before requesting its own native export identifier."""
    required = {
        "name",
        "company_id",
        "partner_id",
        "partner_invoice_id",
        "currency_id",
        "date_order",
        "amount_total",
        "order_line",
        "state",
        "locked",
    }
    if (
        set(expected) != required
        or expected["company_id"] != company
        or not expected["order_line"]
    ):
        raise MigrationError(
            "Complete quotation identity and line membership are required"
        )
    if not (
        expected["state"] == "draft"
        and not expected["locked"]
        or expected["state"] == "sale"
        and expected["locked"]
    ):
        raise MigrationError(
            "Expected a draft quotation or its completed service order"
        )
    stored = target.records(company, "sale.order", [order], sorted(required))[order]
    for field in sorted(required):
        before, actual = expected[field], stored[field]
        if field == "order_line":
            matches = len(set(before)) == len(before) and sorted(before) == sorted(
                actual
            )
        elif field == "amount_total":
            matches = Decimal(str(before)) == Decimal(str(actual))
        elif field == "date_order":
            matches = str(before).replace("T", " ").rstrip("Z") == str(actual).replace(
                "T", " "
            ).rstrip("Z")
        else:
            matches = before == actual
        if not matches:
            raise MigrationError(f"Staged quotation differs on {field}")
    bound = target.ids(company, "sale.order", [imported])
    if imported in bound:
        if bound[imported] != order:
            raise MigrationError(
                "Original quotation identity belongs to another record"
            )
        return imported
    rows = target.call(
        company,
        "ir.model.data",
        "search_read",
        {
            "domain": [
                ["model", "=", "sale.order"],
                ["res_id", "=", order],
                ["module", "=", "__export__"],
            ],
            "fields": ["name"],
            "load": None,
            "limit": 2,
        },
    )
    if len(rows) > 1:
        raise MigrationError("The quotation has ambiguous export identities")
    if rows:
        name = "__export__." + rows[0]["name"]
    elif not export:
        return None
    else:
        result = target.call(
            company,
            "sale.order",
            "export_data",
            {
                "ids": [order],
                "fields_to_export": ["id", ".id"],
            },
            str(uuid4()),
        )
        data = result["datas"]
        if len(data) != 1 or len(data[0]) != 2 or int(data[0][1]) != order:
            raise MigrationError(
                "The exported quotation differs from the verified record"
            )
        name = data[0][0]
    if not name.startswith("__export__.") or target.ids(
        company, "sale.order", [name]
    ) != {name: order}:
        raise MigrationError("The exported quotation identity could not be resolved")
    return name
