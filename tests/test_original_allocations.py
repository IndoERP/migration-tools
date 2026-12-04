import pytest

from erp_migrate.mapping import MigrationError
from erp_migrate.original_allocations import restore_open_allocations


def original(ref="source.p1", debit="source.plus", credit="source.minus", amount="60"):
    return {
        "reference": ref,
        "debit_ref": debit,
        "credit_ref": credit,
        "max_date": "2020-02-02",
        "amount": amount,
        "debit_amount_currency": amount,
        "credit_amount_currency": amount,
        "full_reference": None,
        "source_digest": "a" * 64,
    }


class Target:
    def __init__(self):
        self.names = {"source.plus": 90, "source.minus": 100, "source.plus2": 11}
        self.effects = {}
        self.data = {}
        self.calls = []
        self.change = False

    def ids(self, company, model, names):
        assert (company, model) == (1, "account.move.line")
        return {k: self.names[k] for k in names}

    def call(self, company, model, method, body, key):
        assert method == "action_restore_open_allocations" and key
        self.calls.append(key)
        ids = []
        for row in body["allocations"]:
            name = row["reference"]
            i = self.effects.setdefault(name, len(self.effects) + 1)
            self.data[i] = {
                **row,
                "company_id": company,
                "debit_move_id": self.names[row["debit_ref"]],
                "credit_move_id": self.names[row["credit_ref"]],
            }
            ids.append(i)
        return ids

    def records(self, company, model, ids, fields):
        return {
            i: {**self.data[i], **({"amount": "90"} if self.change else {})}
            for i in ids
        }


def test_exact_amount_readback_and_idempotent_native_replay():
    t = Target()
    entries = [original(), original("source.p2", "source.plus2", amount="10")]
    assert restore_open_allocations(t, 1, entries, t.names, batch_size=1) == {
        "source.p1": 1,
        "source.p2": 2,
    }
    assert t.data[1]["amount"] == "60" and t.data[1]["full_reference"] is False
    assert restore_open_allocations(t, 1, entries, t.names) == t.effects
    assert len(set(t.calls)) == 3 and len(t.effects) == 2


@pytest.mark.parametrize(
    "changes",
    [
        {"debit_amount_currency": "61"},
        {"amount": -3},
        {"full_reference": "source.full"},
        {"source_digest": "unverified"},
        {"max_date": "20200202"},
        {"credit_ref": "source.plus"},
    ],
)
def test_incomplete_or_conflicting_evidence_fails_before_write(changes):
    t = Target()
    with pytest.raises(MigrationError):
        restore_open_allocations(t, 1, [{**original(), **changes}], t.names)
    assert not t.calls


def test_duplicates_in_later_chunk_and_alias_changes_fail_before_write():
    t = Target()
    with pytest.raises(MigrationError, match="Repeated"):
        restore_open_allocations(
            t, 1, [original(), original(ref="source.p2")], t.names, batch_size=1
        )
    with pytest.raises(MigrationError, match="differs"):
        restore_open_allocations(
            t, 1, [original()], {"source.plus": 99, "source.minus": 100}
        )
    assert not t.calls


def test_readback_rejects_greedy_amount():
    t = Target()
    t.change = True
    with pytest.raises(MigrationError, match="amount"):
        restore_open_allocations(
            t, 1, [original()], {"source.plus": 90, "source.minus": 100}
        )
