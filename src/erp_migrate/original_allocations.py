"""Restore issued domestic partial allocations with no original full settlement."""

import re
from decimal import Decimal
from uuid import uuid4

from .issued_installments import _amount, _date, _qualified, _same_amount
from .mapping import MigrationError


def restore_open_allocations(target, company, originals, endpoints, *, batch_size=200):
    """Validate the original aliases, restore each bounded batch, and read back every match.

    Provide a single company's single ledger account at a time. The target owns the
    permanent binding, so starting again with the same evidence resumes a partial run.
    """
    if (
        type(company) is not int
        or company <= 0
        or type(batch_size) is not int
        or not 1 <= batch_size <= 200
    ):
        raise MigrationError(
            "A company and a batch size between 1 and 200 are required"
        )
    keys = ("amount", "debit_amount_currency", "credit_amount_currency")
    prepared, refs, lines, pairs = [], set(), set(), set()
    for original in originals:
        if not isinstance(original, dict):
            raise MigrationError("Each original allocation needs a mapping")
        row = {
            key: original.get(key)
            for key in ("reference", "debit_ref", "credit_ref", "source_digest")
        }
        ref, debit, credit = (row[k] for k in ("reference", "debit_ref", "credit_ref"))
        if not all(_qualified(x) for x in (ref, debit, credit)) or debit == credit:
            raise MigrationError(
                "Expected qualified original and distinct journal item aliases"
            )
        if ref in refs or (debit, credit) in pairs:
            raise MigrationError("Repeated original allocation or journal item pair")
        if "full_reference" not in original or (
            original["full_reference"] is not None
            and original["full_reference"] is not False
        ):
            raise MigrationError(
                "Explicit evidence of no original full settlement is required"
            )
        if not isinstance(row["source_digest"], str) or not re.fullmatch(
            r"[0-9a-fA-F]{64}", row["source_digest"]
        ):
            raise MigrationError(
                "Expected a SHA-256 digest of the original allocation evidence"
            )
        row.update({key: _amount(original.get(key)) for key in keys})
        if Decimal(row["amount"]) <= 0 or any(
            not _same_amount(row[key], row["amount"]) for key in keys[1:]
        ):
            raise MigrationError(
                "A domestic allocation requires three equal positive amounts"
            )
        row.update(full_reference=False, max_date=_date(original.get("max_date")))
        prepared.append(row)
        refs.add(ref)
        lines.update((debit, credit))
        pairs.add((debit, credit))

    if not prepared or not isinstance(endpoints, dict) or set(endpoints) != lines:
        raise MigrationError(
            "Provide original allocations and all their verified journal item identities"
        )
    if any(type(i) is not int or i <= 0 for i in endpoints.values()) or len(
        set(endpoints.values())
    ) != len(lines):
        raise MigrationError(
            "Original journal item aliases must have distinct verified target IDs"
        )
    if target.ids(company, "account.move.line", list(lines)) != endpoints:
        raise MigrationError(
            "An original journal item alias differs from its verified target"
        )
    result = {}
    restored = set()
    model = "account.partial.reconcile"
    fields = ["company_id", "debit_move_id", "credit_move_id", "max_date", *keys]
    for offset in range(0, len(prepared), batch_size):
        block = prepared[offset : offset + batch_size]
        ids = target.call(
            company,
            model,
            "action_restore_open_allocations",
            {"allocations": block},
            str(uuid4()),
        )
        if (
            not isinstance(ids, list)
            or len(ids) != len(block)
            or any(type(i) is not int or i <= 0 for i in ids)
            or len(set(ids)) != len(ids)
            or restored.intersection(ids)
        ):
            raise MigrationError(
                "The target did not return distinct identities for every original allocation"
            )
        rows = target.records(company, model, ids, fields)
        for original, ident in zip(block, ids, strict=True):
            actual = rows[ident]
            if (
                actual["company_id"] != company
                or actual["debit_move_id"] != endpoints[original["debit_ref"]]
                or actual["credit_move_id"] != endpoints[original["credit_ref"]]
                or actual["max_date"] != original["max_date"]
                or any(not _same_amount(actual[key], original[key]) for key in keys)
            ):
                raise MigrationError(
                    "The native original allocation differs in company, journal items, date or amount"
                )
            result[original["reference"]] = ident
        restored.update(ids)
    return result
