"""Validate and restore the original links of a closed, partially delivered sale.

The adapter is the source boundary for this cohort. It proves the single original delivery and the
posted customer invoices attributed to each order line, rejects every ambiguous or unsupported shape,
and computes the digest that binds the evidence. `restore_closed_sale_origins` checks the verified
target identities before and after the native call and reads the receipt back. It fails closed when
the target cannot verify receipts or refuses the evidence.
"""

import re
from dataclasses import dataclass
from datetime import date, datetime, timezone
from decimal import Decimal, InvalidOperation
from uuid import uuid4

from .mapping import MigrationError, digest

RECEIPT_MODEL = "trade.history.receipt"
ROUTE = "restore_invoiced_sale"
RECEIPT_FIELDS = (
    "name",
    "company_id",
    "source_digest",
    "source_state",
    "order_record_id",
    "order_model",
    "invoice_id",
)
ORDER_DATE_FORMAT = "%Y-%m-%d %H:%M:%S"
IMPORT_PREFIX = "__import__."
_IMPORT_NAME = re.compile(r"[A-Za-z0-9_]{1,240}")


@dataclass(frozen=True)
class OriginalMove:
    external_id: str
    target_id: int
    quantity: str


@dataclass(frozen=True)
class OriginalInvoiceItem:
    external_id: str
    target_id: int
    quantity: str
    invoice_external_id: str


@dataclass(frozen=True)
class OriginalSaleLine:
    external_id: str
    target_id: int
    ordered: str
    delivered: str
    invoiced: str
    moves: tuple[OriginalMove, ...]
    invoice_items: tuple[OriginalInvoiceItem, ...]


@dataclass(frozen=True)
class OriginalDelivery:
    external_id: str
    target_id: int
    state: str


@dataclass(frozen=True)
class OriginalInvoice:
    external_id: str
    target_id: int
    state: str
    move_type: str
    invoice_date: str


def _import_identity(value):
    """Accept only `__import__.NAME` with the ASCII NAME that the native alias rule admits."""
    return (
        isinstance(value, str)
        and value.startswith(IMPORT_PREFIX)
        and _IMPORT_NAME.fullmatch(value[len(IMPORT_PREFIX) :]) is not None
    )


def _target_id(value, name):
    if type(value) is not int or value <= 0:
        raise MigrationError(f"{name} needs a verified positive target ID")
    return value


def _decimal(value, name, *, positive):
    if isinstance(value, bool) or not isinstance(value, (str, int, Decimal)):
        raise MigrationError(f"{name} must be an exact decimal")
    try:
        number = Decimal(str(value))
    except InvalidOperation:
        raise MigrationError(f"{name} must be an exact decimal") from None
    if not number.is_finite() or number < 0 or (positive and number == 0):
        bound = "positive" if positive else "nonnegative"
        raise MigrationError(f"{name} must be a {bound} exact decimal")
    return number


def _wire(number):
    """Plain decimal text, the only form the native route parses."""
    return format(number, "f")


def _date(value, name):
    if not isinstance(value, str):
        raise MigrationError(f"{name} must be a YYYY-MM-DD date")
    try:
        parsed = date.fromisoformat(value)
    except ValueError:
        raise MigrationError(f"{name} must be a YYYY-MM-DD date") from None
    if parsed.isoformat() != value:
        raise MigrationError(f"{name} must be a YYYY-MM-DD date")
    if parsed > datetime.now(timezone.utc).date():
        raise MigrationError(f"{name} cannot be in the future")
    return parsed


def _order_date(value):
    if not isinstance(value, str):
        raise MigrationError("The source order date must be YYYY-MM-DD HH:MM:SS")
    try:
        parsed = datetime.strptime(value, ORDER_DATE_FORMAT)
    except ValueError:
        raise MigrationError("The source order date must be YYYY-MM-DD HH:MM:SS") from None
    if parsed.strftime(ORDER_DATE_FORMAT) != value:
        raise MigrationError("The source order date must be YYYY-MM-DD HH:MM:SS")
    if parsed > datetime.now(timezone.utc).replace(tzinfo=None):
        raise MigrationError("The source order date cannot be in the future")
    return value


def _bound(row, kind, name):
    if not isinstance(row, kind) or not _import_identity(row.external_id):
        raise MigrationError(f"Every {name} needs its __import__ external ID")
    _target_id(row.target_id, name)


def _unique_bindings(bindings, what):
    if len({x for x, _ in bindings}) != len(bindings) or len(
        {t for _, t in bindings}
    ) != len(bindings):
        raise MigrationError(f"{what} may be attributed only once")


def _item_parents(evidence):
    invoices = {row["external_id"]: row["move_id"] for row in evidence["invoices"]}
    parents = {}
    for line in evidence["lines"]:
        for item in line["invoice_items"]:
            alias = item.get("invoice_external_id")
            if not _import_identity(alias) or alias not in invoices:
                raise MigrationError("Every invoice item must identify a listed invoice")
            parents[item["item_id"]] = invoices[alias]
    if set(parents.values()) != set(invoices.values()):
        raise MigrationError("Every listed invoice must have an attributed item")
    return parents


def closed_sale_origins(
    order,
    lines,
    deliveries,
    invoices,
    *,
    company,
    target_id,
    partner,
    currency,
    external_id,
):
    """Check the complete original delivery and invoice attribution of one closed sale.

    `order` is the source header with `state`, `name`, `date_order` and `amount_total`. `lines`
    holds the original sale lines with their verified target IDs, `deliveries` the original
    transfers and `invoices` the original posted customer invoices. Returns the digest-bound
    evidence for `restore_closed_sale_origins`.
    """
    if not _import_identity(external_id) or len(external_id) > 240:
        raise MigrationError(
            "The order external ID must be __import__.NAME, at most 240 characters"
        )
    _target_id(company, "Verified target company")
    _target_id(target_id, "Verified target order")
    _target_id(partner, "Verified target partner")
    _target_id(currency, "Verified target currency")
    if not isinstance(order, dict) or order.get("state") != "done":
        raise MigrationError("A closed sale must be a done source order")
    number = order.get("name")
    if not isinstance(number, str) or not number:
        raise MigrationError("The source order number is required")
    order_date = _order_date(order.get("date_order"))
    amount = _decimal(order.get("amount_total"), "order amount", positive=False)
    if not lines:
        raise MigrationError("A closed sale requires at least one line")
    if len(deliveries) != 1:
        raise MigrationError("A closed sale restores exactly one original delivery transfer")
    if len(invoices) < 2:
        raise MigrationError("A closed sale restores at least two original posted invoices")

    line_rows = []
    line_bindings = []
    item_bindings = []
    move_bindings = []
    shipped = False
    outstanding = False
    for line in lines:
        _bound(line, OriginalSaleLine, "sale line")
        ordered = _decimal(line.ordered, "ordered quantity", positive=True)
        delivered = _decimal(line.delivered, "delivered quantity", positive=False)
        invoiced = _decimal(line.invoiced, "invoiced quantity", positive=False)
        if delivered > ordered or invoiced > ordered:
            raise MigrationError(
                "A line's delivered or invoiced quantity exceeds its ordered quantity"
            )
        if not line.invoice_items:
            raise MigrationError("Every line requires its posted invoice items")
        items = []
        invoiced_total = Decimal(0)
        for item in line.invoice_items:
            _bound(item, OriginalInvoiceItem, "invoice item")
            quantity = _decimal(item.quantity, "invoice item quantity", positive=True)
            invoiced_total += quantity
            items.append(
                {
                    "external_id": item.external_id,
                    "item_id": item.target_id,
                    "quantity": _wire(quantity),
                    "invoice_external_id": item.invoice_external_id,
                }
            )
            item_bindings.append((item.external_id, item.target_id))
        if invoiced_total != invoiced:
            raise MigrationError("A line's invoice items do not total its invoiced quantity")
        if len(line.moves) > 1:
            raise MigrationError("A sale line can hold only one original delivery move")
        moves = []
        delivered_total = Decimal(0)
        for move in line.moves:
            _bound(move, OriginalMove, "delivery move")
            quantity = _decimal(move.quantity, "delivery move quantity", positive=True)
            delivered_total += quantity
            moves.append((move.target_id, move.external_id, quantity))
            move_bindings.append((move.external_id, move.target_id))
        if delivered_total != delivered:
            raise MigrationError("A line's delivery moves do not total its delivered quantity")
        line_bindings.append((line.external_id, line.target_id))
        # Lines can use different units. A partial delivery requires both facts.
        shipped |= delivered > 0
        outstanding |= delivered < ordered
        line_rows.append(
            {
                "external_id": line.external_id,
                "sale_line_id": line.target_id,
                "ordered": _wire(ordered),
                "delivered": _wire(delivered),
                "invoiced": _wire(invoiced),
                "moves": [
                    {"external_id": xid, "move_id": mid, "quantity": _wire(qty)}
                    for mid, xid, qty in sorted(moves)
                ],
                "invoice_items": sorted(items, key=lambda row: row["item_id"]),
            }
        )
    if not shipped or not outstanding:
        raise MigrationError("A closed sale restores only a partially delivered order")
    _unique_bindings(line_bindings, "A sale line")
    _unique_bindings(item_bindings, "An original invoice item")
    _unique_bindings(move_bindings, "An original delivery move")

    transfer = deliveries[0]
    _bound(transfer, OriginalDelivery, "transfer")
    if transfer.state != "done":
        raise MigrationError("The original delivery transfer must be done")

    periods = set()
    invoice_rows = []
    for invoice in invoices:
        _bound(invoice, OriginalInvoice, "invoice")
        if invoice.state != "posted" or invoice.move_type != "out_invoice":
            raise MigrationError("Every original invoice must be a posted customer invoice")
        invoice_date = _date(invoice.invoice_date, "The original invoice date")
        periods.add((invoice_date.year, invoice_date.month))
        invoice_rows.append(
            {
                "external_id": invoice.external_id,
                "move_id": invoice.target_id,
                "invoice_date": invoice.invoice_date,
            }
        )
    if len(periods) < 2:
        raise MigrationError("The original invoices must fall in at least two accounting periods")
    _unique_bindings(
        [(i["external_id"], i["move_id"]) for i in invoice_rows],
        "An original invoice",
    )

    evidence = {
        "model": "sale.order",
        "state": "done",
        "source_has_stock_moves": True,
        "order_id": target_id,
        "company_id": company,
        "partner_id": partner,
        "currency_id": currency,
        "external_id": external_id,
        "number": number,
        "order_date": order_date,
        "amount_total": _wire(amount),
        "line_count": len(line_rows),
        "lines": sorted(line_rows, key=lambda row: row["sale_line_id"]),
        "transfers": [
            {"external_id": transfer.external_id, "picking_id": transfer.target_id}
        ],
        "invoices": sorted(invoice_rows, key=lambda row: row["move_id"]),
    }
    _item_parents(evidence)
    evidence["digest"] = digest(evidence)
    return evidence


def _expected_targets(evidence):
    lines = evidence["lines"]
    return {
        "sale.order": {evidence["external_id"]: evidence["order_id"]},
        "sale.order.line": {row["external_id"]: row["sale_line_id"] for row in lines},
        "stock.picking": {
            row["external_id"]: row["picking_id"] for row in evidence["transfers"]
        },
        "stock.move": {
            move["external_id"]: move["move_id"]
            for row in lines
            for move in row["moves"]
        },
        "account.move": {
            row["external_id"]: row["move_id"] for row in evidence["invoices"]
        },
        "account.move.line": {
            item["external_id"]: item["item_id"]
            for row in lines
            for item in row["invoice_items"]
        },
    }


def _verify_targets(target, company, evidence, parents):
    for model, expected in _expected_targets(evidence).items():
        if target.ids(company, model, list(expected)) != expected:
            raise MigrationError(
                f"An original {model} external ID does not match its verified target"
            )
    rows = target.records(company, "account.move.line", list(parents), ["move_id"])
    if any(rows[item]["move_id"] != invoice for item, invoice in parents.items()):
        raise MigrationError("An invoice item belongs to a different original invoice")


def restore_closed_sale_origins(target, evidence):
    """Attach the original links through the native route and read the receipt back.

    Fails closed when the evidence was altered, the target cannot verify receipts, any bound
    identity drifts, the route refuses the evidence, or the stored receipt differs from it.
    """
    company = evidence["company_id"]
    body = {key: value for key, value in evidence.items() if key != "digest"}
    if digest(body) != evidence["digest"]:
        raise MigrationError("Closed sale evidence differs from its validated digest")
    parents = _item_parents(evidence)
    fields = target.fields(company, RECEIPT_MODEL)
    missing = [name for name in RECEIPT_FIELDS if name not in fields]
    if missing:
        raise MigrationError(
            "This target cannot verify closed sale receipts; missing fields: "
            + ", ".join(missing)
        )
    _verify_targets(target, company, evidence, parents)
    rid = target.call(
        company,
        RECEIPT_MODEL,
        ROUTE,
        {"evidence": evidence},
        # Each invocation runs the native checks against the current targets. The native
        # receipt keeps retries business-idempotent by the source digest.
        str(uuid4()),
    )
    if type(rid) is not int or rid <= 0:
        raise MigrationError("Invalid closed sale receipt")
    _verify_targets(target, company, evidence, parents)
    row = target.records(company, RECEIPT_MODEL, [rid], list(RECEIPT_FIELDS))[rid]
    expected = {
        "name": evidence["external_id"],
        "company_id": company,
        "source_digest": evidence["digest"],
        "source_state": evidence["state"],
        "order_record_id": evidence["order_id"],
        "order_model": evidence["model"],
    }
    if any(row[field] != value for field, value in expected.items()) or row[
        "invoice_id"
    ] not in (None, False):
        raise MigrationError("Closed sale receipt differs from source evidence")
    return rid
