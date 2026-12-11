from copy import deepcopy
from dataclasses import replace

import pytest

from erp_migrate.bank_history import IssuedBankItem, adopt_issued_bank_items
from erp_migrate.mapping import MigrationError

ORIGINAL = IssuedBankItem(
    "s.line",
    2,
    "s.move",
    3,
    "s.cash",
    4,
    5,
    None,
    "2020-03-03",
    "-32.05",
    False,
    "s.suspense",
    6,
)


class Target:
    def __init__(self):
        self.aliases = {"s.line": 2, "s.move": 3, "s.cash": 4, "s.suspense": 6}
        self.row = {
            "id": 2,
            "company_id": 1,
            "currency_id": 5,
            "partner_id": False,
            "date": "2020-03-03",
            "amount": "-32.05",
            "move_id": False,
            "is_reconciled": False,
            "history_adoption": None,
        }
        self.keys = []
        self.wrong_status = False

    def ids(self, company, model, names):
        return {x: self.aliases[x] for x in names if x in self.aliases}

    def records(self, company, model, ids, fields):
        return {2: deepcopy(self.row)}

    def call(self, company, model, method, body, key):
        assert method == "action_adopt_issued_bank_items" and body["ids"] == [2]
        self.keys.append(key)
        suspense = body["suspense_refs"][0]
        self.row.update(
            move_id=3,
            is_reconciled=self.wrong_status or not suspense,
            history_adoption={
                "line_ref": "s.line",
                "move_ref": "s.move",
                "liquidity_ref": "s.cash",
                "liquidity_item": 4,
                "suspense_ref": suspense or None,
                "suspense_item": 6 if suspense else None,
                "user_id": 1,
                "adopted_at": "2020-03-03",
            },
        )


@pytest.mark.parametrize(
    "original",
    [ORIGINAL, replace(ORIGINAL, reconciled=True, suspense_ref="", suspense_id=None)],
)
def test_bank_status_and_signed_amount_and_replay(original):
    t = Target()
    records = adopt_issued_bank_items(t, 1, [original])
    assert records[2]["is_reconciled"] is original.reconciled
    assert (
        adopt_issued_bank_items(t, 1, [original]) == records and len(set(t.keys)) == 2
    )


@pytest.mark.parametrize(
    "bad",
    [
        replace(ORIGINAL, suspense_id=None),
        replace(ORIGINAL, reconciled=True),
        replace(ORIGINAL, liquidity_ref="s.fake"),
        replace(ORIGINAL, signed_amount="32.05"),
        replace(ORIGINAL, bank_partner_id=99),
    ],
)
def test_changed_evidence_fails_before_rpc(bad):
    t = Target()
    with pytest.raises(MigrationError):
        adopt_issued_bank_items(t, 1, [bad])
    assert not t.keys


def test_receipt_must_preserve_open_suspense():
    t = Target()
    t.wrong_status = True
    with pytest.raises(MigrationError):
        adopt_issued_bank_items(t, 1, [ORIGINAL])


def test_changed_status_rejects_mixed_batch_before_adopting_another_line():
    t = Target()
    adopt_issued_bank_items(t, 1, [ORIGINAL])
    t.row["is_reconciled"] = True
    pending = replace(
        ORIGINAL,
        line_ref="s.next",
        line_id=12,
        move_ref="s.next_move",
        move_id=13,
        liquidity_ref="s.next_cash",
        liquidity_id=14,
        suspense_ref="s.next_suspense",
        suspense_id=16,
    )
    t.aliases.update(
        {"s.next": 12, "s.next_move": 13, "s.next_cash": 14, "s.next_suspense": 16}
    )
    t.records = lambda *args: {
        2: deepcopy(t.row),
        12: {
            **t.row,
            "id": 12,
            "move_id": False,
            "is_reconciled": False,
            "history_adoption": None,
        },
    }
    with pytest.raises(MigrationError, match="reconciliation status differs"):
        adopt_issued_bank_items(t, 1, [pending, ORIGINAL])
    assert len(t.keys) == 1
