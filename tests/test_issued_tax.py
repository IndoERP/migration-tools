from dataclasses import asdict, replace

import pytest

from erp_migrate.issued_tax import IssuedTaxItem, adopt_issued_tax_items
from erp_migrate.mapping import MigrationError

ITEMS = [
    IssuedTaxItem("archive.first", 3, 8, 11, 13, 1, "15", "15"),
    IssuedTaxItem("archive.second", 4, 9, 12, 14, 1, "-5", "-5"),
]


class Target:
    def __init__(self):
        self.proof = None
        self.calls = 0
        self.damaged = False

    def ids(self, company, model, names):
        assert company == 1
        return (
            {"archive.bill": 2}
            if model == "account.move"
            else {r.line_ref: r.line_id for r in ITEMS}
        )

    def records(self, company, model, ids, fields):
        if model == "account.move":
            return {
                2: {
                    "company_id": 1,
                    "currency_id": 1,
                    "state": "draft",
                    "line_ids": [3, 4, 5],
                    "issued_tax_items": self.proof,
                }
            }
        return {
            r.line_id: {
                "move_id": 2,
                "display_type": "tax",
                "tax_line_id": r.tax_id,
                "tax_repartition_line_id": r.repartition_id,
                **asdict(r),
            }
            for r in ITEMS
        }

    def call(self, company, model, method, body, key):
        assert (
            company == 1
            and model == "account.move"
            and method == "action_adopt_issued_tax_items"
            and key
        )
        self.calls += 1
        self.proof = {
            "document_ref": body["document_ref"],
            "company_id": 1,
            "items": [
                dict(r, line_id=orig.line_id) for r, orig in zip(body["items"], ITEMS)
            ],
        }
        if self.damaged:
            self.proof["items"][0]["balance"] = "0"


def test_signed_items_retain_both_original_accounts_after_replay():
    t = Target()
    result = adopt_issued_tax_items(t, 1, "archive.bill", 2, ITEMS)
    assert result == adopt_issued_tax_items(t, 1, "archive.bill", 2, ITEMS)
    assert t.calls == 2 and [r["account_id"] for r in result["items"]] == [13, 14]


@pytest.mark.parametrize(
    "rows",
    [
        [ITEMS[0], ITEMS[0]],
        [replace(ITEMS[0], account_id=14), ITEMS[1]],
        [replace(ITEMS[0], line_ref="archive.invalid"), ITEMS[1]],
        [replace(ITEMS[0], amount_currency="16"), ITEMS[1]],
    ],
)
def test_stale_or_different_evidence_is_refused_before_the_action(rows):
    target = Target()
    with pytest.raises(MigrationError):
        adopt_issued_tax_items(target, 1, "archive.bill", 2, rows)
    assert target.calls == 0


def test_created_receipt_is_read_back():
    target = Target()
    target.damaged = True
    with pytest.raises(MigrationError, match="native receipt"):
        adopt_issued_tax_items(target, 1, "archive.bill", 2, ITEMS)
