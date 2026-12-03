from copy import deepcopy
from dataclasses import replace

import pytest

from erp_migrate.mapping import MigrationError
from erp_migrate.payment_history import HistoricalPayment, adopt_posted_payments


ORIGINAL = HistoricalPayment("s.payment", 7, "s.posted", 13, "PAY/100")
ADJUSTED = HistoricalPayment("s.second", 8, "s.foreign", 14, "FX/200", "s.processing_fee", 27)


class Target:
    def __init__(self, originals):
        self.keys = []
        self.alter = None
        self.available = True
        self.rows = {"account.payment": {}, "account.move": {}}
        self.aliases = {m: {} for m in (*self.rows, "account.move.line")}
        for v in originals:
            self.aliases["account.payment"][v.payment_ref] = v.payment_id
            self.aliases["account.move"][v.move_ref] = v.move_id
            if v.adjustment_ref:
                self.aliases["account.move.line"][v.adjustment_ref] = v.adjustment_id
            self.rows["account.payment"][v.payment_id] = {"state": "draft", "history_adoption": None}
            self.rows["account.move"][v.move_id] = {"state": "posted", "company_id": 5}

    def fields(self, company, model):
        return {"history_adoption": {}} if self.available else {}

    def ids(self, company, model, aliases):
        return {k: self.aliases[model][k] for k in aliases if k in self.aliases[model]}

    def records(self, company, model, ids, fields):
        # JSON-2 read always returns the selected record's id, even when omitted
        # from the requested fields.
        return {k: {"id": k, **deepcopy(self.rows[model][k])} for k in ids}

    def call(self, company, model, method, body, key):
        assert (model, method) == ("account.payment", "action_adopt_posted_moves")
        self.keys.append(key)
        for pid, ref, alias, num, adjust in zip(*[body[f] for f in ("ids","payment_refs","move_refs","original_numbers","adjustment_refs")],strict=True):
            mid = self.aliases["account.move"][alias]
            audit = dict(payment_ref=ref, move_ref=alias, original_number=num, adjustment_ref=adjust or None,
                         adjustment_id=self.aliases["account.move.line"].get(adjust), user_id=2, adopted_at="2026-01-01")
            self.rows[model][pid] = dict(state="paid", company_id=company, move_id=mid, name=num, history_adoption=audit)
            self.rows["account.move"][mid]["origin_payment_id"] = pid
        if self.alter:
            self.alter(self.rows)


def test_replays_check_both_directions_and_use_fresh_transport_keys():
    native = Target([ORIGINAL, ADJUSTED])
    first = adopt_posted_payments(native, 5, [ORIGINAL, ADJUSTED])
    assert adopt_posted_payments(native, 5, [ORIGINAL, ADJUSTED]) == first
    assert len(set(native.keys)) == 2


@pytest.mark.parametrize("bad", [
    replace(ORIGINAL, payment_id=9), replace(ORIGINAL, move_ref="missing"),
    replace(ORIGINAL, adjustment_id=27), replace(ORIGINAL, issued_number="/"),
])
def test_bad_source_evidence_is_refused_before_writing(bad):
    native = Target([ORIGINAL])
    with pytest.raises(MigrationError):
        adopt_posted_payments(native, 5, [bad])
    assert not native.keys


def test_unsupported_target_and_conflicting_batch_are_rejected():
    native = Target([ORIGINAL])
    with pytest.raises(MigrationError):
        adopt_posted_payments(native, 5, [ORIGINAL, ORIGINAL])
    native.available = False
    with pytest.raises(MigrationError):
        adopt_posted_payments(native, 5, [ORIGINAL])
    assert not native.keys


@pytest.mark.parametrize("tamper", [
    lambda rows: rows["account.move"][14].update(origin_payment_id=99),
    lambda rows: rows["account.payment"][8]["history_adoption"].update(adjustment_ref="s.other"),
    lambda rows: rows["account.payment"][8]["history_adoption"].update(original_number="changed"),
])
def test_cannot_accept_a_different_original_or_adjustment(tamper):
    native = Target([ADJUSTED])
    native.alter = tamper
    with pytest.raises(MigrationError):
        adopt_posted_payments(native, 5, [ADJUSTED])
