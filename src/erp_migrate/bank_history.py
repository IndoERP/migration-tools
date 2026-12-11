"""Adopt source-identified bank journal items through native accounting."""

from dataclasses import dataclass
from uuid import uuid4

from .issued_installments import _amount, _date, _same_amount
from .mapping import MigrationError
from .payment_history import _resolve


@dataclass(frozen=True)
class IssuedBankItem:
    line_ref: str
    line_id: int
    move_ref: str
    move_id: int
    liquidity_ref: str
    liquidity_id: int
    currency_id: int
    bank_partner_id: int | None
    date: str
    signed_amount: str
    reconciled: bool
    suspense_ref: str = ""
    suspense_id: int | None = None


def adopt_issued_bank_items(target, company, originals):
    """Verify identities and source bank values, then compare ownership, status, and the native receipt."""
    batch = tuple(originals)
    if type(company) is not int or company <= 0 or not 1 <= len(batch) <= 200:
        raise MigrationError(
            "Provide 1–200 issued bank transactions of one legal company"
        )
    model = "account.bank.statement.line"
    identities = {model: [], "account.move": [], "account.move.line": []}
    for r in batch:
        if not isinstance(r, IssuedBankItem) or type(r.reconciled) is not bool:
            raise MigrationError(
                "Each original needs an explicit bank reconciliation status"
            )
        if _amount(r.signed_amount) == "0":
            raise MigrationError("An identifiable signed bank movement must be nonzero")
        _date(r.date)
        if (
            type(r.currency_id) is not int
            or r.currency_id <= 0
            or (
                r.bank_partner_id is not None
                and (type(r.bank_partner_id) is not int or r.bank_partner_id <= 0)
            )
        ):
            raise MigrationError("Invalid original bank party or currency identity")
        identities[model].append((r.line_ref, r.line_id))
        identities["account.move"].append((r.move_ref, r.move_id))
        identities["account.move.line"].append((r.liquidity_ref, r.liquidity_id))
        if r.reconciled:
            if r.suspense_ref or r.suspense_id is not None:
                raise MigrationError(
                    "An issued cleared bank line cannot also declare an open suspense item"
                )
        else:
            identities["account.move.line"].append((r.suspense_ref, r.suspense_id))
    for kind, pairs in identities.items():
        if len({ref for ref, _ in pairs}) != len(pairs) or len(
            {i for _, i in pairs}
        ) != len(pairs):
            raise MigrationError(f"Duplicate original {kind} identity")
        _resolve(target, company, kind, pairs)
    ids = [r.line_id for r in batch]
    fields = [
        "company_id",
        "currency_id",
        "partner_id",
        "date",
        "amount",
        "move_id",
        "is_reconciled",
        "history_adoption",
    ]
    prior = target.records(company, model, ids, fields)

    def matches_bank(row, record):
        return (
            record.get("company_id") == company
            and record.get("currency_id") == row.currency_id
            and (record.get("partner_id") or None) == row.bank_partner_id
            and record.get("date") == row.date
            and _same_amount(record.get("amount"), row.signed_amount)
        )

    if any(not matches_bank(r, prior[r.line_id]) for r in batch):
        raise MigrationError(
            "Staged bank transaction differs from the original party, currency, date or amount"
        )

    def check_adoption(r, record):
        receipt = record.get("history_adoption") or {}
        expected = {
            "line_ref": r.line_ref,
            "move_ref": r.move_ref,
            "liquidity_ref": r.liquidity_ref,
            "liquidity_item": r.liquidity_id,
            "suspense_ref": r.suspense_ref or None,
            "suspense_item": r.suspense_id,
        }
        if (
            not matches_bank(r, record)
            or record.get("move_id") != r.move_id
            or record.get("is_reconciled") != r.reconciled
            or any(receipt.get(k) != v for k, v in expected.items())
            or not receipt.get("adopted_at")
            or not receipt.get("user_id")
            or (
                prior[r.line_id].get("history_adoption")
                and prior[r.line_id]["history_adoption"] != receipt
            )
        ):
            raise MigrationError(
                "The issued bank ownership, original suspense, or reconciliation status differs"
            )

    # Native replay accepts an originally open suspense item that was later cleared.
    # Check the requested state now, before the same call adopts other bank lines.
    for r in batch:
        if prior[r.line_id].get("history_adoption"):
            check_adoption(r, prior[r.line_id])

    target.call(
        company,
        model,
        "action_adopt_issued_bank_items",
        {
            "ids": ids,
            "line_refs": [r.line_ref for r in batch],
            "move_refs": [r.move_ref for r in batch],
            "liquidity_refs": [r.liquidity_ref for r in batch],
            "suspense_refs": [r.suspense_ref for r in batch],
        },
        str(uuid4()),
    )
    result = target.records(company, model, ids, fields)
    for r in batch:
        check_adoption(r, result[r.line_id])
    return result
