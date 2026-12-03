"""Historical preflight across a period boundary and exact accounting/physical readback."""

from datetime import UTC, datetime

import pytest

from erp_migrate import native_stock, stock_dates
from erp_migrate.mapping import MigrationError


class Periods:
    def __init__(self):
        jan = "2020-01-31T12:00:00Z"
        feb = "2020-02-01T03:30:00+00:00"
        self.rows = {
            "stock.picking": {
                1: {"date_done": jan, "move_ids": [3], "move_line_ids": [5]},
                2: {"date_done": feb, "move_ids": [4], "move_line_ids": [6]},
            },
            "stock.move": {
                3: {"date": jan, "done_at": jan},
                4: {"date": feb, "done_at": feb},
            },
            "stock.move.line": {5: {"done_at": jan}, 6: {"done_at": feb}},
            "stock.valuation.source.alloc": {
                21: {"source_id": 7, "move_line_id": 5, "correction_id": False},
                22: {"source_id": 8, "move_line_id": 6, "correction_id": False},
            },
            "stock.valuation.source": {
                7: {"effective_time": jan},
                8: {"effective_time": feb},
            },
            "stock.valuation.layer": {9: {"source_id": 7, "effective_time": jan}},
            "stock.valuation.journal": {10: {"source_id": 8, "effective_time": feb}},
            "stock.cost.distribution": {
                11: {"move_line_id": 5, "recognition_date": "2020-01-31"},
                12: {"move_line_id": 6, "recognition_date": "2020-01-31"},
            },
            "res.company": {1: {"tz": "America/New_York"}},
        }

    def records(self, company, model, ids, fields):
        return {i: {f: self.rows[model][i][f] for f in fields} for i in ids}

    def call(self, company, model, method, body):
        if model == "stock.cost.book" and method == "search_count":
            return 1
        assert method == "search_read"
        if model == "ir.module.module":
            return [{"name": "stock_account"}, {"name": "valuation"}]
        if body.get("limit") == 1:
            return []
        _, (field, _, ids), (_, _, last) = body["domain"]
        return [
            {"id": i, **v}
            for i, v in self.rows[model].items()
            if v[field] in ids and i > last
        ]


ORIGINAL = {1: "2020-01-31", 2: "2020-02-01 10:30:00+07:00"}


def test_completed_transfers_use_the_source_precision_and_company_valuation_day():
    stock_dates.stock_times(Periods(), 1, ORIGINAL)


@pytest.mark.parametrize(
    ("model", "ident", "field"),
    [
        ("stock.picking", 1, "date_done"),
        ("stock.move", 3, "date"),
        ("stock.move", 4, "done_at"),
        ("stock.move.line", 6, "done_at"),
        ("stock.valuation.source", 8, "effective_time"),
        ("stock.valuation.layer", 9, "effective_time"),
        ("stock.valuation.journal", 10, "effective_time"),
        ("stock.cost.distribution", 12, "recognition_date"),
    ],
)
def test_reconciliation_rejects_a_different_native_effective_period(
    model, ident, field
):
    target = Periods()
    target.rows[model][ident][field] = (
        "2020-03-01" if field == "recognition_date" else "2020-03-01T12:05:40Z"
    )
    with pytest.raises(MigrationError, match="differs from source"):
        stock_dates.stock_times(target, 1, ORIGINAL)


@pytest.mark.parametrize("operation", ["dry-run", "apply", "resume", "reconcile"])
def test_pending_historical_event_blocks_the_whole_stream_before_the_first_write(
    monkeypatch, operation
):
    today = datetime.now(UTC).date().isoformat()
    events = {
        "today": {"head": (1, "receipt", today)},
        "tomorrow": {"head": (2, "shipment", "2099-01-01")},
    }
    monkeypatch.setattr(native_stock, "_unvalued", lambda t, c: None)
    monkeypatch.setattr(native_stock, "_read_input", lambda *args: (events, {}))

    class ReadOnly:
        def ids(self, company, model, ids):
            assert model == "stock.picking"
            return {}

    cfg = {
        "native_stock": {"valuation": "physical-only", "events": "e", "controls": "c"},
        "entities": {"e": {"disposition": "archive"}, "c": {"disposition": "archive"}},
        "source_id": "fixture",
    }
    with pytest.raises(MigrationError, match="cannot preserve"):
        native_stock.execute(
            operation,
            cfg,
            [{"mode": "native", "source": "1", "target": 1}],
            ReadOnly(),
            None,
        )


def test_timestamp_evidence_cannot_use_the_uncontrolled_validation_clock():
    with pytest.raises(MigrationError, match="cannot preserve"):
        stock_dates.require_pending(datetime.now(UTC).isoformat())
    stock_dates.require_pending(datetime.now(UTC).date().isoformat())


@pytest.mark.parametrize(
    "bad", [None, "2021-02-30", "2020-01-01invalid", "2020-02-01 00:01"]
)
def test_invalid_source_effective_dates_fail(bad):
    with pytest.raises(MigrationError):
        stock_dates.effective(bad)


def test_configured_cost_book_denial_is_discovered_before_stock_writes():
    class Restricted(Periods):
        def call(self, company, model, method, body):
            if model == "stock.valuation.source.alloc":
                raise MigrationError("Restricted valuation read")
            return super().call(company, model, method, body)

    with pytest.raises(MigrationError, match="Restricted valuation read"):
        stock_dates.valuation_scopes(Restricted(), 1)


def test_blank_advisory_cost_book_has_no_native_layer_to_validate():
    class NoBook(Periods):
        def call(self, company, model, method, body):
            if model == "stock.cost.book":
                return 0
            assert not model.startswith("stock.valuation.")
            return super().call(company, model, method, body)

    assert stock_dates.valuation_scopes(NoBook(), 1) == {"valuation"}
