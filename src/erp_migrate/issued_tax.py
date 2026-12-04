"""Preserve identified tax journal items of an already issued invoice or bill."""

from dataclasses import asdict, dataclass
from uuid import uuid4

from .issued_installments import _amount, _qualified, _same_amount
from .mapping import MigrationError
from .payment_history import _resolve


@dataclass(frozen=True)
class IssuedTaxItem:
    line_ref: str
    line_id: int
    tax_id: int
    repartition_id: int
    account_id: int
    currency_id: int
    balance: str
    amount_currency: str


def adopt_issued_tax_items(target, company, document_ref, document_id, originals):
    """Adopt the complete original tax set, retaining the staged item IDs and issued amounts."""
    rows = tuple(originals)
    if type(company) is not int or company < 1 or not 1 <= len(rows) <= 500:
        raise MigrationError("Supply one legal company and 1–500 original tax items")
    if not _qualified(document_ref) or type(document_id) is not int or document_id < 1:
        raise MigrationError(
            "Supply the issued document identity and its resolved record"
        )
    payload = []
    for row in rows:
        if not isinstance(row, IssuedTaxItem):
            raise MigrationError("Supply an IssuedTaxItem for each issued tax")
        if not _qualified(row.line_ref):
            raise MigrationError("Supply each issued tax item’s external identity")
        data = asdict(row)
        for key in ("line_id", "tax_id", "repartition_id", "account_id", "currency_id"):
            if type(data[key]) is not int or data[key] < 1:
                raise MigrationError(f"Supply a resolved positive {key}")
        data.pop("line_id")
        for key in ("balance", "amount_currency"):
            data[key] = _amount(data[key])
        payload.append(data)
    ids = [row.line_id for row in rows]
    if len(set(ids)) != len(rows) or len({row.line_ref for row in rows}) != len(rows):
        raise MigrationError(
            "Original tax items must have distinct external and target IDs"
        )
    move = "account.move"
    item = "account.move.line"
    _resolve(target, company, move, [(document_ref, document_id)])
    refs = [(row.line_ref, row.line_id) for row in rows]
    _resolve(target, company, item, refs)
    fields = ["state", "company_id", "currency_id", "line_ids", "issued_tax_items"]
    ledger_fields = [
        "move_id",
        "display_type",
        "tax_line_id",
        "tax_repartition_line_id",
        "account_id",
        "currency_id",
        "balance",
        "amount_currency",
    ]

    def verify():
        header = target.records(company, move, [document_id], fields).get(
            document_id, {}
        )
        if (
            header.get("state") not in ("draft", "posted")
            or header.get("company_id") != company
            or not set(ids).issubset(header.get("line_ids", []))
        ):
            raise MigrationError(
                "The issued tax items do not belong to this staged document"
            )
        observed = target.records(company, item, ids, ledger_fields)
        for row in rows:
            line = observed.get(row.line_id, {})
            if (
                line.get("display_type") != "tax"
                or line.get("move_id") != document_id
                or line.get("currency_id") != header["currency_id"]
                or line.get("tax_line_id") != row.tax_id
                or line.get("tax_repartition_line_id") != row.repartition_id
                or line.get("account_id") != row.account_id
                or line.get("currency_id") != row.currency_id
                or not _same_amount(line.get("balance"), row.balance)
                or not _same_amount(line.get("amount_currency"), row.amount_currency)
            ):
                raise MigrationError(
                    "A staged original tax item differs in identity, tax, account or signed amount"
                )
        return header

    verify()
    target.call(
        company,
        move,
        "action_adopt_issued_tax_items",
        {"ids": [document_id], "document_ref": document_ref, "items": payload},
        str(uuid4()),
    )
    _resolve(target, company, item, refs)
    proof = verify().get("issued_tax_items") or {}
    if (
        not isinstance(proof, dict)
        or not isinstance(proof.get("items"), list)
        or not all(
            isinstance(r, dict) and type(r.get("line_id")) is int
            for r in proof["items"]
        )
    ):
        raise MigrationError("The native tax receipt lacks original item identities")
    observed = {r["line_id"]: r for r in proof["items"]}
    if (
        proof.get("document_ref") != document_ref
        or proof.get("company_id") != company
        or set(observed) != set(ids)
        or len(proof["items"]) != len(rows)
    ):
        raise MigrationError(
            "The native tax receipt does not cover the requested original items"
        )
    for r, data in zip(rows, payload):
        saved = observed[r.line_id]
        if any(
            not _same_amount(saved.get(k), v)
            if k in ("balance", "amount_currency")
            else saved.get(k) != v
            for k, v in data.items()
        ):
            raise MigrationError(
                "The native receipt differs from the original tax evidence"
            )
    return proof
