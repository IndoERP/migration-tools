"""Bind an imported payment to a previously verified posted journal through native accounting."""

from dataclasses import dataclass
from uuid import uuid4

from .mapping import MigrationError


@dataclass(frozen=True)
class HistoricalPayment:
    payment_ref: str
    payment_id: int
    move_ref: str
    move_id: int
    issued_number: str
    adjustment_ref: str = ""
    adjustment_id: int | None = None


def _resolve(target, company, model, identities):
    pairs = dict(identities)
    if not pairs:
        return
    for key, value in pairs.items():
        if not isinstance(key, str) or type(value) is not int or value <= 0:
            raise MigrationError(f"Invalid historical {model} identity")
        module, _, name = key.partition(".")
        if not module or not name:
            raise MigrationError(f"Invalid historical {model} external ID")
    if target.ids(company, model, list(pairs)) != pairs:
        raise MigrationError(f"Historical {model} external IDs differ from the proven records")


def adopt_posted_payments(target, company, payments):
    """Adopt one legal company's batch and verify its immutable source and journal ownership."""
    batch = list(payments)
    if type(company) is not int or company <= 0 or not 1 <= len(batch) <= 200:
        raise MigrationError("Expected one legal company and 1–200 historical payments")
    lookups = {
        "account.payment": [(v.payment_ref, v.payment_id) for v in batch],
        "account.move": [(v.move_ref, v.move_id) for v in batch],
        "account.move.line": [
            (v.adjustment_ref, v.adjustment_id)
            for v in batch
            if v.adjustment_ref or v.adjustment_id is not None
        ],
    }
    if any(not isinstance(v.issued_number, str) or not v.issued_number.strip() or v.issued_number == "/" for v in batch):
        raise MigrationError("Each historical payment needs an original issued number")
    for model, identities in lookups.items():
        if len({ref for ref, _ in identities}) != len(identities) or len({rid for _, rid in identities}) != len(identities):
            raise MigrationError(f"An original {model} is claimed twice in this batch")
        _resolve(target, company, model, identities)
    if "history_adoption" not in target.fields(company, "account.payment"):
        raise MigrationError("The target does not support historical payment adoption")
    ids = [v.payment_id for v in batch]
    fields = ["state", "company_id", "move_id", "name", "history_adoption"]
    prior = target.records(company, "account.payment", ids, fields)
    if set(prior) != set(ids):
        raise MigrationError("A staged historical payment is unavailable")
    target.call(company, "account.payment", "action_adopt_posted_moves", {
        "ids": ids,
        "payment_refs": [v.payment_ref for v in batch],
        "move_refs": [v.move_ref for v in batch],
        "original_numbers": [v.issued_number for v in batch],
        "adjustment_refs": [v.adjustment_ref for v in batch],
    }, str(uuid4()))
    posted = target.records(company, "account.payment", ids, fields)
    origins = target.records(company, "account.move", [v.move_id for v in batch], ["origin_payment_id", "state", "company_id"])
    for v in batch:
        payment = posted.get(v.payment_id, {})
        receipt = payment.get("history_adoption") or {}
        if (
            payment.get("state") not in {"paid", "reconciled"}
            or payment.get("company_id") != company
            or payment.get("move_id") != v.move_id
            or payment.get("name") != v.issued_number
            or receipt.get("payment_ref") != v.payment_ref
            or receipt.get("move_ref") != v.move_ref
            or receipt.get("original_number") != v.issued_number
            or (receipt.get("adjustment_ref") or "") != v.adjustment_ref
            or receipt.get("adjustment_id") != v.adjustment_id
            or not receipt.get("user_id")
            or not receipt.get("adopted_at")
            or origins.get(v.move_id) != {
                "id": v.move_id,
                "origin_payment_id": v.payment_id,
                "state": "posted",
                "company_id": company,
            }
        ):
            raise MigrationError("Historical payment proof differs from the native receipt or original posted entry")
        if prior[v.payment_id].get("history_adoption") and prior[v.payment_id]["history_adoption"] != receipt:
            raise MigrationError("The original payment adoption receipt changed during replay")
    return posted
