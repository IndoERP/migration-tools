"""Preflight controls must reject ambiguous commercial and ledger effects before a write."""

from copy import deepcopy
from decimal import Decimal

import pytest

from erp_migrate import business
from erp_migrate.business_documents import controls
from erp_migrate.mapping import MigrationError

H = {
    "kind": "out_invoice",
    "state": "posted",
    "currency": "1",
    "reference": "INV-1",
    "date": "2026-06-01",
    "accounting_date": "2026-06-01",
    "due": "2026-06-01",
    "subtotal": "90",
    "tax": "9.90",
    "total": "99.90",
    "residual": "59.90",
}
L = {
    "label": "Service",
    "quantity": "2",
    "unit_price": "50",
    "discount": "10",
    "subtotal": "90",
    "tax_id": "4",
    "vat_rate": "11",
    "tax": "9.90",
}
P = {"payment": "PAY-1", "date": "2026-06-01", "amount": "40"}


def control(h, l, p):
    controls(h, [(None, l)], [(None, i) for i in p], 1, "2026-06-30", Decimal(".01"))


def test_discount_and_ordinary_percentage_vat_crossfoot():
    control(H, L, [P])


@pytest.mark.parametrize(
    "changed,reason",
    [
        ({"currency": "2"}, "currency"),
        ({"kind": "out_refund"}, "ordinary"),
        ({"due": "2026-07-01"}, "same-day"),
        ({"subtotal": "100"}, "agree"),
        ({"tax": "10"}, "agree"),
        ({"residual": "60"}, "agree"),
    ],
)
def test_incomplete_native_coverage_is_explicit(changed, reason):
    with pytest.raises(MigrationError, match=reason):
        control(H | changed, L, [P])


def test_bad_tax_crosswalk_fails_preflight():
    with pytest.raises(MigrationError, match="crosswalk"):
        control(H, L | {"tax_id": ""}, [P])


def test_payment_allocation_is_single_document():
    with pytest.raises(MigrationError, match="duplicate"):
        control(H, L, [P, P])


def test_native_documents_and_source_ledger_overlap_is_rejected():
    specs = {
        k: {"modes": ["native"], "disposition": "archive"}
        for k in ["headers", "lines", "payments"]
    }
    project = {
        "cutover": {"native_documents": {k: k for k in specs}},
        "entities": specs,
    }
    business.validate(deepcopy(project))
    project["entities"]["ledger"] = {"model": "account.move.line", "modes": ["native"]}
    with pytest.raises(ValueError, match="alongside"):
        business.validate(project)


def test_snapshot_evidence_is_per_company():
    config = {
        "cutover": {"frozen_history": True},
        "companies": [{"source": 1, "cutoff": "2026-06-30"}],
        "snapshot_dates": {"1": "2026-06-29"},
    }
    with pytest.raises(ValueError, match="snapshot_dates"):
        business.validate(config)
    config["snapshot_dates"]["1"] = "2026-06-30"
    business.validate(config)
