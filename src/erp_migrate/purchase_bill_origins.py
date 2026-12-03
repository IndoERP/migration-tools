"""Restore the documented purchase origins of original, already issued vendor bills."""

from dataclasses import dataclass
from uuid import uuid4

from .issued_installments import (
    IssuedInstallment,
    _amount,
    _date,
    _qualified,
    _same_amount,
)
from .mapping import MigrationError


@dataclass(frozen=True)
class IssuedPurchaseItem:
    external_id: str
    target_id: int
    quantity: str
    purchase_ref: str | None = None
    purchase_id: int | None = None
    display_type: str = "product"


def restore_purchase_bill_origins(
    target,
    company,
    document_ref,
    document_id,
    items,
    *,
    issued_due=None,
    installments=(),
):
    """Bind the complete original commercial allocation, optionally posting its identified installments."""
    items = tuple(items)
    schedule = tuple(installments)
    if (
        type(document_id) is not int
        or document_id <= 0
        or not _qualified(document_ref)
        or not items
    ):
        raise MigrationError(
            "Expected one original vendor bill and all its commercial items"
        )
    if any(not isinstance(row, IssuedPurchaseItem) for row in items):
        raise MigrationError("Expected issued purchase items")
    if any(
        not _qualified(row.external_id)
        or type(row.target_id) is not int
        or row.target_id <= 0
        for row in items
    ):
        raise MigrationError(
            "Every item needs its original external ID and verified target ID"
        )
    commercial = {row.external_id: row.target_id for row in items}
    if len(commercial) != len(items) or len(set(commercial.values())) != len(items):
        raise MigrationError("Repeated original commercial item")
    purchase = {}
    for row in items:
        _amount(row.quantity)
        if row.display_type not in ("product", "line_section", "line_note"):
            raise MigrationError("Unsupported issued purchase item type")
        if row.display_type != "product" and (
            row.purchase_ref is None or not _same_amount(row.quantity, "0")
        ):
            raise MigrationError("A purchase layout needs an original source and zero quantity")
        if row.purchase_ref is None and row.purchase_id is None:
            continue
        if (
            not _qualified(row.purchase_ref)
            or type(row.purchase_id) is not int
            or row.purchase_id <= 0
        ):
            raise MigrationError(
                "Both identifiers are required for an original purchase item"
            )
        if row.purchase_ref in purchase or row.purchase_id in purchase.values():
            raise MigrationError(
                "A purchase item may occur only once on an original bill"
            )
        purchase[row.purchase_ref] = row.purchase_id
    if not purchase:
        raise MigrationError("At least one original purchase link is required")
    for model, mapping in (
        ("account.move", {document_ref: document_id}),
        ("account.move.line", commercial),
        ("purchase.order.line", purchase),
    ):
        if target.ids(company, model, list(mapping)) != mapping:
            raise MigrationError(
                f"An original {model} external ID does not match its verified target"
            )
    body = dict(
        ids=[document_id],
        document_ref=document_ref,
        item_refs=list(commercial),
        purchase_line_refs=[r.purchase_ref or "" for r in items],
        quantities=[_amount(r.quantity) for r in items],
    )
    action = "action_adopt_issued_purchase_items"
    if schedule or issued_due is not None:
        if not 1 <= len(schedule) <= 200 or any(
            not isinstance(r, IssuedInstallment) for r in schedule
        ):
            raise MigrationError(
                "A draft requires its complete issued installment schedule"
            )
        refs = {r.external_id: r.target_id for r in schedule}
        if (
            len(refs) != len(schedule)
            or len(set(refs.values())) != len(schedule)
            or not all(
                _qualified(k) and type(v) is int and v > 0 for k, v in refs.items()
            )
            or target.ids(company, "account.move.line", list(refs)) != refs
        ):
            raise MigrationError(
                "An issued installment has a conflicting external identity"
            )
        action = "action_post_issued_purchase_items"
        body.update(
            issued_due=_date(issued_due),
            line_refs=list(refs),
            maturities=[_date(r.maturity) for r in schedule],
            balances=[_amount(r.balance) for r in schedule],
            amounts_currency=[_amount(r.amount_currency) for r in schedule],
        )
    fields = [
        "company_id",
        "move_type",
        "state",
        "line_ids",
        "invoice_line_ids",
        "amount_total",
    ]
    before = target.records(company, "account.move", [document_id], fields)[document_id]
    line_fields = [
        "move_id",
        "company_id",
        "display_type",
        "quantity",
        "purchase_source_line_id",
    ]

    layout_ids = {r.target_id for r in items if r.display_type != "product"}

    def observed():
        rows = target.records(
            company, "account.move.line", before["invoice_line_ids"], line_fields
        )
        return {
            i: r for i, r in rows.items()
            if r["display_type"] == "product" or i in layout_ids
        }

    rows = observed()
    if (
        before["company_id"] != company
        or before["move_type"] != "in_invoice"
        or before["state"] not in (("draft", "posted") if schedule else ("posted",))
    ):
        raise MigrationError("Wrong vendor bill company, type or lifecycle")
    if set(rows) != set(commercial.values()) or any(
        rows[r.target_id]["move_id"] != document_id
        or rows[r.target_id]["company_id"] != company
        or rows[r.target_id]["display_type"] != r.display_type
        or not _same_amount(rows[r.target_id]["quantity"], r.quantity)
        for r in items
    ):
        raise MigrationError(
            "The original commercial membership or quantity differs from the bill"
        )
    target.call(company, "account.move", action, body, str(uuid4()))
    after = target.records(company, "account.move", [document_id], fields)[document_id]
    if (
        after["state"] != "posted"
        or any(before[k] != after[k] for k in ("company_id", "move_type"))
        or set(after["line_ids"]) != set(before["line_ids"])
        or set(after["invoice_line_ids"]) != set(before["invoice_line_ids"])
        or not _same_amount(after["amount_total"], str(before["amount_total"]))
    ):
        raise MigrationError(
            "Purchase provenance changed the issued financial document"
        )
    rows = observed()
    if any(
        (rows[r.target_id]["purchase_source_line_id"] or None) != r.purchase_id
        or not _same_amount(rows[r.target_id]["quantity"], r.quantity)
        for r in items
    ):
        raise MigrationError(
            "The posted purchase origins or quantities failed readback"
        )
    return {r.target_id: r.purchase_id for r in items}
