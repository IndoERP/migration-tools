from copy import deepcopy
from dataclasses import replace

import pytest

from erp_migrate.issued_installments import IssuedInstallment, post_issued_installments
from erp_migrate.mapping import MigrationError


ROWS = [
    IssuedInstallment("sample.first", 21, "2026-03-10", "50", "25"),
    IssuedInstallment("sample.next", 22, "2026-03-10", "100", "50"),
]


class Target:
    def __init__(self):
        self.calls = 0
        self.damage = False
        self.aliases = {"sample.invoice": 8, "sample.first": 21, "sample.next": 22}
        self.doc = {
            "state": "draft",
            "line_ids": [21, 22, 23],
            "currency_id": 9,
            "company_id": 5,
        }
        self.lines = {
            r.target_id: dict(
                move_id=8,
                company_id=5,
                currency_id=9,
                display_type="payment_term",
                balance=r.balance,
                amount_currency=r.amount_currency,
                date_maturity="2026-04-10",
            )
            for r in ROWS
        }

    def fields(self, company, model):
        return {"issued_installments": {}}

    def ids(self, company, model, refs):
        return {k: self.aliases[k] for k in refs if k in self.aliases}

    def records(self, company, model, ids, fields):
        return deepcopy({8: self.doc} if model == "account.move" else self.lines)

    def call(self, company, model, method, body, key):
        self.calls += 1
        assert (
            company == 5
            and model == "account.move"
            and method == "action_post_with_issued_installments"
        )
        self.doc.update(state="posted", invoice_date_due=body["issued_due"])
        evidence = {}
        for alias, due, balance, foreign in zip(
            body["line_refs"],
            body["maturities"],
            body["balances"],
            body["amounts_currency"],
            strict=True,
        ):
            tid = self.aliases[alias]
            self.lines[tid]["date_maturity"] = due
            evidence[alias] = dict(
                id=tid, maturity=due, balance=balance, amount_currency=foreign
            )
        source = dict(
            document_ref=body["document_ref"],
            issued_due=body["issued_due"],
            company_id=5,
            currency_id=9,
            installments=evidence,
        )
        self.doc["issued_installments"] = {"source": source, "user_id": 17}
        if self.damage:
            self.doc["line_ids"].append(40)


def run(target, rows=ROWS):
    return post_issued_installments(
        target, 5, "sample.invoice", 8, 9, "2026-02-15", rows
    )


def test_issued_installments_keep_two_same_day_rows_and_reported_header_date():
    t = Target()
    first = run(t)
    assert run(t) == first
    assert t.calls == 2 and len(t.lines) == 2
    assert t.doc["invoice_date_due"] == "2026-02-15" and {
        l["date_maturity"] for l in t.lines.values()
    } == {"2026-03-10"}


@pytest.mark.parametrize(
    "replacement",
    [
        dict(maturity="2026-02-30"),
        dict(balance="NaN"),
        dict(amount_currency=1.6),
        dict(external_id="sample.next"),
        dict(target_id=22),
        dict(target_id=99),
        dict(balance="55"),
        dict(external_id="missing"),
    ],
)
def test_invalid_or_unproven_original_schedule_is_refused_before_posting(replacement):
    t = Target()
    with pytest.raises(MigrationError):
        run(t, [replace(ROWS[0], **replacement), ROWS[1]])
    assert not t.calls


def test_extra_generated_item_is_refused_after_posting():
    t = Target()
    t.damage = True
    with pytest.raises(MigrationError, match="membership"):
        run(t)


class ParentTarget(Target):
    def __init__(self):
        super().__init__()
        self.aliases.update({"sample.parent": 70, "sample.product": 23})
        self.doc.update(partner_id=71, partner_bank_id=90)
        self.partners = {
            70: {"commercial_partner_id": 70, "company_id": 5},
            71: {"parent_id": 70, "commercial_partner_id": 70, "company_id": 5},
        }
        self.lines[23] = dict(move_id=8, display_type="product", company_id=5)
        for line in self.lines.values():
            line["partner_id"] = 71

    def records(self, company, model, ids, fields):
        values = {
            "res.partner": self.partners,
            "account.move": {8: self.doc},
            "account.move.line": self.lines,
        }[model]
        return deepcopy({k: values[k] for k in ids if k in values})

    def call(self, company, model, method, body, key):
        assert method == "action_post_with_issued_commercial_parent"
        super().call(company, model, "action_post_with_issued_installments", body, key)
        evidence = self.doc["issued_installments"]["source"]
        evidence.update(
            partner_id=71,
            beneficiary_id=90,
            commercial_parent={
                "ref": "sample.parent",
                "id": 70,
                "items": {k: self.aliases[k] for k in body["financial_line_refs"]},
            },
        )
        for line in self.lines.values():
            line["partner_id"] = 70


def test_archive_commercial_parent_checks_all_items_without_changing_address_or_beneficiary():
    from erp_migrate.issued_installments import IssuedCommercialParent

    t = ParentTarget()
    original = IssuedCommercialParent(
        "sample.parent",
        70,
        71,
        90,
        {"sample.first": 21, "sample.next": 22, "sample.product": 23},
    )

    def post(evidence):
        return post_issued_installments(
            t, 5, "sample.invoice", 8, 9, "2026-02-15", ROWS, commercial_parent=evidence
        )

    for wrong in [
        replace(original, beneficiary_id=91),
        replace(original, financial_items={"sample.first": 21}),
        replace(original, target_id=71),
        replace(original, financial_items={"sample.first": []}),
        replace(original, financial_items={"sample.first": 21, "sample.next": 21}),
    ]:
        with pytest.raises(MigrationError):
            post(wrong)
    t.partners[70]["company_id"] = 8
    with pytest.raises(MigrationError):
        post(original)
    t.partners[70]["company_id"] = 5
    assert t.calls == 0
    first = post(original)
    assert post(original) == first
    assert (t.doc["partner_id"], t.doc["partner_bank_id"]) == (71, 90)
    assert all(r["partner_id"] == 70 for r in t.lines.values())
