import pytest

from erp_migrate.mapping import MigrationError
from erp_migrate.private_counterparties import restore_private_counterparty


REF = "__import__.archived_party_" + "b" * 32


class Native:
    def __init__(self):
        self.present = {}
        self.calls = 0
        self.kind = "archived_private"
        self.row = {
            "name": "Private archived party",
            "type": self.kind,
            "active": False,
            "company_id": 7,
        }

    def call(self, company, model, method, body):
        assert (company, model, method) == (7, "res.partner", "fields_get")
        return {"type": {"selection": [[self.kind, "Historical party"]]}}

    def ids(self, company, model, external_ids):
        return self.present

    def load(self, company, model, cols, rows, key):
        assert rows == [
            [REF, "Private archived party", "archived_private", "False", "7"]
        ]
        self.calls += 1
        self.present = {REF: 12}
        return [12], 0

    def records(self, company, model, ids, fields):
        return {12: {k: self.row.get(k, False) for k in fields}}


def test_dry_run_then_create_then_read_only_replay():
    target = Native()
    assert restore_private_counterparty(target, 7, REF) is None
    assert restore_private_counterparty(target, 7, REF, create=True) == 12
    assert restore_private_counterparty(target, 7, REF) == 12
    assert target.calls == 1


@pytest.mark.parametrize(
    "drift",
    [
        {"active": True},
        {"type": "other"},
        {"company_id": 9},
        {"email": "synthetic@example.test"},
    ],
)
def test_preserves_existing_different_party(drift):
    target = Native()
    target.present = {REF: 12}
    target.row.update(drift)
    with pytest.raises(MigrationError, match="expected anonymised"):
        restore_private_counterparty(target, 7, REF, create=True)
    assert target.calls == 0


def test_refuses_unsupported_target_and_human_readable_reference():
    target = Native()
    target.kind = "other"
    with pytest.raises(MigrationError, match="lacks native"):
        restore_private_counterparty(target, 7, REF, create=True)
    with pytest.raises(MigrationError, match="opaque"):
        restore_private_counterparty(target, 7, "__import__.source_42", create=True)
    assert target.calls == 0
