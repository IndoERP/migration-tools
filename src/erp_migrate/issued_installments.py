"""Post a staged commercial document on the exact settlement items of its original schedule."""

import re
from dataclasses import dataclass
from datetime import date
from decimal import Decimal, InvalidOperation
from uuid import uuid4

from .mapping import MigrationError


@dataclass(frozen=True)
class IssuedInstallment:
    external_id: str
    target_id: int
    maturity: str
    balance: str
    amount_currency: str


@dataclass(frozen=True)
class _IssuedParty:
    external_id: str
    target_id: int
    billing_contact_id: int
    beneficiary_id: int | None
    financial_items: dict[str, int]


@dataclass(frozen=True)
class IssuedCommercialParent(_IssuedParty):
    """A billing address's verified direct commercial parent."""


@dataclass(frozen=True)
class IssuedLedgerParty(_IssuedParty):
    """A separately identified counterparty on every financial line of an issued invoice."""

    billing_contact_ref: str
    source_sha256: str


def _check_party(target, company, document_id, evidence, *, posted):
    mapping = evidence.financial_items
    if (
        not isinstance(mapping, dict)
        or not 1 <= len(mapping) <= 5000
        or not all(_qualified(v) for v in [evidence.external_id, *mapping])
        or not all(
            type(v) is int and v > 0
            for v in [
                evidence.target_id,
                evidence.billing_contact_id,
                *(
                    [evidence.beneficiary_id]
                    if evidence.beneficiary_id is not None
                    else []
                ),
                *mapping.values(),
            ]
        )
        or len(set(mapping.values())) != len(mapping)
    ):
        raise MigrationError(
            "Invalid original commercial party or financial item identities"
        )
    parties_by_ref = {evidence.external_id: evidence.target_id}
    if isinstance(evidence, IssuedLedgerParty):
        if (
            not _qualified(evidence.billing_contact_ref)
            or evidence.billing_contact_ref == evidence.external_id
            or not isinstance(evidence.source_sha256, str)
            or not re.fullmatch("[0-9a-f]{64}", evidence.source_sha256)
        ):
            raise MigrationError(
                "Expected distinct billing identity and SHA-256 of the issued evidence"
            )
        parties_by_ref[evidence.billing_contact_ref] = evidence.billing_contact_id
    if (
        target.ids(company, "res.partner", list(parties_by_ref)) != parties_by_ref
        or target.ids(company, "account.move.line", list(mapping)) != mapping
    ):
        raise MigrationError(
            "An original commercial parent or financial item alias differs"
        )
    partners = target.records(
        company,
        "res.partner",
        [evidence.billing_contact_id, evidence.target_id],
        ["parent_id", "commercial_partner_id", "company_id"],
    )
    address = partners.get(evidence.billing_contact_id, {})
    parent = partners.get(evidence.target_id, {})
    if isinstance(evidence, IssuedCommercialParent) and (
        (
            address.get("parent_id"),
            address.get("commercial_partner_id"),
            parent.get("commercial_partner_id"),
        )
        != (evidence.target_id,) * 3
    ):
        raise MigrationError(
            "The archived party is not this billing address's direct commercial parent"
        )
    if (
        set(partners) != {evidence.target_id, evidence.billing_contact_id}
        or evidence.billing_contact_id == evidence.target_id
        or any(
            x.get("company_id") not in (None, False, company) for x in [parent, address]
        )
    ):
        raise MigrationError(
            "Expected different billing and ledger parties visible in this company"
        )
    doc = target.records(
        company,
        "account.move",
        [document_id],
        ["partner_id", "partner_bank_id", "line_ids"],
    )[document_id]
    if (doc.get("partner_id"), doc.get("partner_bank_id") or None) != (
        evidence.billing_contact_id,
        evidence.beneficiary_id,
    ):
        raise MigrationError("The original billing contact or beneficiary differs")
    all_lines = target.records(
        company,
        "account.move.line",
        doc["line_ids"],
        ["move_id", "display_type", "company_id", "partner_id"],
    )
    financial = {
        k: v
        for k, v in all_lines.items()
        if v["display_type"] not in ("line_note", "line_section")
    }
    parties = (
        {evidence.target_id}
        if posted
        else {evidence.target_id, evidence.billing_contact_id}
    )
    if (
        set(all_lines) != set(doc["line_ids"])
        or set(financial) != set(mapping.values())
        or any(
            v["move_id"] != document_id
            or v["display_type"] not in ("product", "tax", "payment_term")
            or v["company_id"] != company
            or v["partner_id"] not in parties
            for v in financial.values()
        )
    ):
        raise MigrationError(
            "Original financial membership or ledger-party evidence differs"
        )


def _date(value):
    try:
        parsed = date.fromisoformat(value)
    except (ValueError, TypeError):
        raise MigrationError(
            "Invalid ISO date in the issued installment schedule"
        ) from None
    if parsed.isoformat() != value:
        raise MigrationError(
            "Expected a canonical ISO date in the issued installment schedule"
        )
    return value


def _qualified(value):
    if not isinstance(value, str) or len(value) > 512:
        return False
    module, separator, name = value.partition(".")
    return bool(module and separator and name)


def _same_amount(observed, expected):
    try:
        value = Decimal(str(observed))
        return value.is_finite() and value == Decimal(expected)
    except (InvalidOperation, TypeError, ValueError):
        return False


def _amount(value):
    if (
        not isinstance(value, (str, Decimal, int))
        or isinstance(value, bool)
        or isinstance(value, str)
        and len(value) > 100
    ):
        raise MigrationError(
            "Expected an exact decimal in the issued installment schedule"
        )
    try:
        amount = Decimal(value)
    except InvalidOperation:
        raise MigrationError(
            "Invalid decimal in the issued installment schedule"
        ) from None
    if amount.is_zero():
        return "0"
    if (
        not amount.is_finite()
        or not -28 <= amount.adjusted() <= 28
        or amount.as_tuple().exponent < -28
    ):
        raise MigrationError(
            "Installment amount is outside the supported decimal range"
        )
    return format(amount, "f")


def post_issued_installments(
    target,
    company,
    document_ref,
    document_id,
    currency_id,
    due,
    installments,
    *,
    commercial_parent=None,
    ledger_party=None,
):
    if commercial_parent is not None and not isinstance(
        commercial_parent, IssuedCommercialParent
    ):
        raise MigrationError("Expected identified original commercial-parent evidence")
    if ledger_party is not None and (
        commercial_parent is not None or not isinstance(ledger_party, IssuedLedgerParty)
    ):
        raise MigrationError(
            "Supply one original ledger-party or commercial-parent proof"
        )
    party = commercial_parent if commercial_parent is not None else ledger_party
    schedule = list(installments)
    _date(due)
    if not 1 <= len(schedule) <= 200 or any(
        type(i) is not int or i <= 0 for i in (company, document_id, currency_id)
    ):
        raise MigrationError(
            "Expected a company, original document, currency and 1–200 installments"
        )
    if any(not isinstance(row, IssuedInstallment) for row in schedule):
        raise MigrationError(
            "Expected original installment values from the ledger crosswalk"
        )
    refs = [s.external_id for s in schedule]
    ids = [s.target_id for s in schedule]
    if any(type(i) is not int or i <= 0 for i in ids) or any(
        not _qualified(k) for k in [document_ref, *refs]
    ):
        raise MigrationError(
            "Expected qualified source aliases and positive native installment IDs"
        )
    if len(set(refs)) != len(refs) or len(set(ids)) != len(ids):
        raise MigrationError("An original installment is repeated")
    body = {
        "ids": [document_id],
        "document_ref": document_ref,
        "issued_due": due,
        "line_refs": refs,
        "maturities": [_date(s.maturity) for s in schedule],
        "balances": [_amount(s.balance) for s in schedule],
        "amounts_currency": [_amount(s.amount_currency) for s in schedule],
    }
    if "issued_installments" not in target.fields(company, "account.move"):
        raise MigrationError("The target lacks original commercial installment support")
    if target.ids(company, "account.move", [document_ref]) != {
        document_ref: document_id
    } or target.ids(company, "account.move.line", refs) != dict(
        zip(refs, ids, strict=True)
    ):
        raise MigrationError(
            "Original document or installment aliases differ from the staged records"
        )
    header_fields = [
        "state",
        "company_id",
        "currency_id",
        "invoice_date_due",
        "issued_installments",
        "line_ids",
    ]
    line_fields = [
        "move_id",
        "company_id",
        "currency_id",
        "display_type",
        "balance",
        "amount_currency",
        "date_maturity",
    ]

    def read():
        doc = target.records(company, "account.move", [document_id], header_fields).get(
            document_id, {}
        )
        lines = target.records(company, "account.move.line", ids, line_fields)
        if (
            doc.get("company_id") != company
            or doc.get("currency_id") != currency_id
            or set(lines) != set(ids)
        ):
            raise MigrationError(
                "The staged document or its installments have different company or currency"
            )
        for s in schedule:
            r = lines[s.target_id]
            if (
                (
                    r.get("move_id"),
                    r.get("company_id"),
                    r.get("currency_id"),
                    r.get("display_type"),
                )
                != (document_id, company, currency_id, "payment_term")
                or not _same_amount(r.get("balance"), s.balance)
                or not _same_amount(r.get("amount_currency"), s.amount_currency)
            ):
                raise MigrationError(
                    "The original installment owner or signed ledger amounts differ"
                )
        return doc, lines

    before, _ = read()
    action = "action_post_with_issued_installments"
    if party is not None:
        _check_party(
            target, company, document_id, party, posted=before.get("state") == "posted"
        )
        body["financial_line_refs"] = sorted(party.financial_items)
        if ledger_party is not None:
            action = "action_post_with_issued_ledger_party"
            body.update(
                ledger_party_ref=party.external_id,
                billing_contact_ref=party.billing_contact_ref,
                source_sha256=party.source_sha256,
            )
        else:
            action = "action_post_with_issued_commercial_parent"
            body["commercial_parent_ref"] = party.external_id
    target.call(
        company,
        "account.move",
        action,
        body,
        str(uuid4()),
    )
    after, lines = read()
    receipt = (after.get("issued_installments") or {}).get("source") or {}
    if (
        after.get("state") != "posted"
        or after.get("invoice_date_due") != due
        or set(after["line_ids"]) != set(before["line_ids"])
    ):
        raise MigrationError(
            "Original installment posting changed its commercial document or item membership"
        )
    if (
        receipt.get("document_ref"),
        receipt.get("issued_due"),
        receipt.get("company_id"),
        receipt.get("currency_id"),
    ) != (document_ref, due, company, currency_id) or set(
        receipt.get("installments", {})
    ) != set(refs):
        raise MigrationError(
            "Posted document lacks a matching original schedule receipt"
        )
    if party is not None:
        _check_party(target, company, document_id, party, posted=True)
        expected = {
            "ref": party.external_id,
            "id": party.target_id,
            "items": party.financial_items,
        }
        receipt_field = "commercial_parent"
        if ledger_party is not None:
            receipt_field = "ledger_party"
            expected.update(
                billing_ref=party.billing_contact_ref, source_sha256=party.source_sha256
            )
        if (
            receipt.get(receipt_field) != expected
            or receipt.get("beneficiary_id") != party.beneficiary_id
            or receipt.get("partner_id") != party.billing_contact_id
        ):
            raise MigrationError("The archived counterparty receipt differs")
    for s in schedule:
        detail = receipt["installments"][s.external_id]
        if (
            (
                detail.get("id"),
                detail.get("maturity"),
                lines[s.target_id]["date_maturity"],
            )
            != (s.target_id, s.maturity, s.maturity)
            or not _same_amount(detail.get("balance"), s.balance)
            or not _same_amount(detail.get("amount_currency"), s.amount_currency)
        ):
            raise MigrationError("Posted original installment or its receipt differs")
    if (
        before.get("issued_installments")
        and before["issued_installments"] != after["issued_installments"]
    ):
        raise MigrationError("An established issued schedule receipt changed on replay")
    return after["issued_installments"]
