from copy import deepcopy
import pytest

from erp_migrate.issued_installments import IssuedInstallment
from erp_migrate.mapping import MigrationError
from erp_migrate.purchase_bill_origins import (
    IssuedPurchaseItem,
    restore_purchase_bill_origins,
)

ITEMS = [
    IssuedPurchaseItem("sample.a", 21, "2", "sample.order_a", 31),
    IssuedPurchaseItem("sample.b", 22, "3", "sample.order_b", 32),
    IssuedPurchaseItem("sample.freight", 23, "1"),
]


class Target:
    def __init__(self):
        self.methods = []
        self.aliases = {"sample.bill": 8, "sample.term": 24}
        self.rows = {}
        for item in ITEMS:
            self.aliases[item.external_id] = item.target_id
            if item.purchase_id:
                self.aliases[item.purchase_ref] = item.purchase_id
            self.rows[item.target_id] = dict(
                company_id=5,
                move_id=8,
                display_type="product",
                quantity=item.quantity,
                purchase_source_line_id=False,
            )
        self.doc = dict(
            company_id=5,
            move_type="in_invoice",
            state="posted",
            line_ids=[21, 22, 23, 24],
            invoice_line_ids=[21, 22, 23],
            amount_total="240",
        )

    def ids(self, company, model, refs):
        return {ref: self.aliases[ref] for ref in refs if ref in self.aliases}

    def records(self, company, model, ids, fields):
        if model == "account.move":
            return {8: deepcopy(self.doc)}
        return {i: deepcopy(self.rows[i]) for i in ids}

    def call(self, company, model, method, body, key):
        self.methods.append((method, key))
        self.last_origins = body["purchase_line_refs"]
        self.doc["state"] = "posted"
        for ref, origin in zip(body["item_refs"], body["purchase_line_refs"]):
            self.rows[self.aliases[ref]]["purchase_source_line_id"] = self.aliases.get(
                origin
            )


def run(t, items=ITEMS, **kw):
    return restore_purchase_bill_origins(t, 5, "sample.bill", 8, items, **kw)


def test_mixed_order_items_and_independent_freight_replay_by_original_id():
    target = Target()
    assert run(target) == run(target) == {21: 31, 22: 32, 23: None}
    assert target.last_origins == ["sample.order_a", "sample.order_b", ""]
    assert len(set(k for m, k in target.methods)) == 2
    assert {m for m, k in target.methods} == {"action_adopt_issued_purchase_items"}


def test_a_draft_uses_only_the_atomic_original_installment_action():
    target = Target()
    target.doc["state"] = "draft"
    with pytest.raises(MigrationError):
        run(target)
    assert not target.methods
    assert run(
        target,
        issued_due="2026-05-03",
        installments=[
            IssuedInstallment("sample.term", 24, "2026-05-03", "-240", "-240")
        ],
    ) == {21: 31, 22: 32, 23: None}
    assert [m for m, k in target.methods] == ["action_post_issued_purchase_items"]


@pytest.mark.parametrize(
    "bad", ["missing", "alias", "quantity", "repeated", "unlinked"]
)
def test_rejects_incomplete_or_conflicting_inputs_before_call(bad):
    target = Target()
    items = list(ITEMS)
    if bad == "missing":
        items.pop()
    if bad == "alias":
        target.aliases["sample.order_a"] = 37
    if bad == "quantity":
        target.rows[22]["quantity"] = "1"
    if bad == "repeated":
        items[1] = IssuedPurchaseItem("sample.b", 22, "3", "sample.order_a", 31)
    if bad == "unlinked":
        items = [
            IssuedPurchaseItem(r.external_id, r.target_id, r.quantity) for r in items
        ]
    with pytest.raises(MigrationError):
        run(target, items)
    assert not target.methods


def test_fractional_json_total_survives_native_readback_and_replay():
    target = Target()
    # JSON-2 can return monetary fields as JSON numbers. The source boundary
    # compares their decimal representation, including after a prior committed call.
    target.doc["amount_total"] = 1234.10
    assert run(target) == run(target) == {21: 31, 22: 32, 23: None}


def test_exact_layout_source_replays_without_including_unrelated_notes():
    target = Target()
    layout = IssuedPurchaseItem("sample.layout", 25, "0", "sample.heading", 33, "line_section")
    target.rows[25] = dict(target.rows[21], display_type="line_section", quantity="0")
    target.rows[26] = dict(target.rows[25], display_type="line_note")
    target.aliases.update({"sample.layout": 25, "sample.heading": 33})
    target.doc["line_ids"] += [25, 26]
    target.doc["invoice_line_ids"] += [25, 26]
    assert run(target, ITEMS + [layout]) == run(target, ITEMS + [layout]) == {
        21: 31, 22: 32, 23: None, 25: 33,
    }
    target.rows[25]["display_type"] = "line_note"
    with pytest.raises(MigrationError):
        run(target, ITEMS + [layout])
    assert len(target.methods) == 2
