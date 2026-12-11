import pytest

from erp_migrate.mapping import MigrationError
from erp_migrate.staged_quote_identity import staged_quote_identity


class Target:
    def __init__(self):
        self.row = dict(
            name="Quote A",
            company_id=3,
            partner_id=4,
            partner_invoice_id=4,
            currency_id=5,
            date_order="2020-01-01 00:00:00",
            amount_total=8,
            order_line=[9, 10],
            state="draft",
            locked=False,
        )
        self.names = {}
        self.exports = 0

    def records(self, company, model, ids, fields):
        assert (company, model, ids) == (3, "sale.order", [7])
        return {7: self.row}

    def ids(self, company, model, names):
        return {k: self.names[k] for k in names if k in self.names}

    def call(self, company, model, method, vals, *key):
        if model == "ir.model.data":
            return [
                {"name": x.split(".", 1)[1]}
                for x in self.names
                if x.startswith("__export__.")
            ]
        assert model == "sale.order" and method == "export_data"
        assert vals == {"ids": [7], "fields_to_export": ["id", ".id"]}
        self.exports += 1
        self.names["__export__.quote7"] = 7
        return {"datas": [["__export__.quote7", "7"]]}


def test_existing_quotation_gets_one_export_identity_after_review():
    target = Target()
    args = target, 3, 7, "__import__.source7", dict(target.row)
    assert staged_quote_identity(*args) is None
    assert target.exports == 0
    assert staged_quote_identity(*args, export=True) == "__export__.quote7"
    assert staged_quote_identity(*args, export=True) == "__export__.quote7"
    assert target.exports == 1


def test_wrong_party_or_alias_cannot_claim_quotation():
    target = Target()
    with pytest.raises(MigrationError, match="partner_id"):
        staged_quote_identity(
            target,
            3,
            7,
            "__import__.source7",
            {**target.row, "partner_id": 13},
            export=True,
        )
    target.names["__import__.source7"] = 16
    with pytest.raises(MigrationError, match="another record"):
        staged_quote_identity(
            target, 3, 7, "__import__.source7", target.row, export=True
        )
    assert target.exports == 0
