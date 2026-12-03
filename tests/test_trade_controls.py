import json
import shutil
from decimal import Decimal
from pathlib import Path

import pytest

from erp_migrate import engine, exports, trade
from erp_migrate.mapping import MigrationError
from erp_migrate.native_stock import _read_input
from erp_migrate.trade import split_obligation


@pytest.mark.parametrize("operation", ["dry-run", "apply", "resume"])
def test_auto_invoice_change_after_preparing_blocks_writes(
    tmp_path, monkeypatch, operation
):
    class TradeTarget:
        automatic_invoice = False

        def call(self, company, model, method, arguments):
            assert (model, method) == ("ir.config.setting", "erp_read_values")
            return {
                "values": [
                    {"key": "sale.automatic_invoice", "value": self.automatic_invoice}
                ]
            }

        def records(self, company, model, ids, fields):
            return {
                "res.company": {company: {"currency_id": 501}},
                "stock.warehouse": {901: {"company_id": company}},
            }[model]

        def load(self, *args):
            pytest.fail(
                "Prepared trade records were written with automatic invoicing active"
            )

    server = TradeTarget()
    monkeypatch.setattr(trade, "Target", lambda cfg: server)
    monkeypatch.setattr(engine, "Target", lambda cfg: server)
    example = Path(__file__).resolve().parents[1] / "examples" / "enterprise" / "sap"
    directory = tmp_path / "sap"
    shutil.copytree(
        example, directory, ignore=shutil.ignore_patterns(".migration-tools")
    )
    trade_source = exports.prepare(directory / "project.yaml")["projects"]["trade"]
    prepared = trade.prepare(trade_source)
    assert prepared["rows"]["sale_confirmed"] == 1
    server.automatic_invoice = True
    with pytest.raises(MigrationError, match="Disable automatic sales invoices"):
        engine.run(operation, prepared["project"])


@pytest.mark.parametrize(
    "ordered,fulfilled,billed,expected",
    [
        (10, 4, 4, (6, 0, 0)),
        (10, 6, 2, (4, 4, 0)),
        (10, 2, 6, (4, 0, 4)),
        (10, 10, 0, (0, 10, 0)),
        (10, 0, 10, (0, 0, 10)),
        (10, 10, 10, (0, 0, 0)),
    ],
)
def test_split_independently_reconciles_billing_and_fulfilment(
    ordered, fulfilled, billed, expected
):
    a, b, c = split_obligation(Decimal(ordered), Decimal(fulfilled), Decimal(billed))
    assert (a, b, c) == expected
    assert a + b == ordered - billed
    assert a + c == ordered - fulfilled


@pytest.mark.parametrize("quantities", [(10, -1, 0), (10, 0, 11), (-2, 1, 1)])
def test_returns_require_dedicated_trade_mapping(quantities):
    with pytest.raises(MigrationError, match="reversal"):
        split_obligation(*quantities)


class Snapshot:
    def __init__(self, rows):
        self.rows = rows

    def batches(self, company, alias, size):
        yield [{"payload": json.dumps(r)} for r in self.rows[alias]]


class Dimensions:
    def records(self, company, model, ids, fields):
        models = {
            "stock.location": {
                1: {"usage": "supplier", "company_id": False},
                2: {"usage": "internal", "company_id": company},
                3: {"usage": "customer", "company_id": False},
            },
            "product.product": {
                4: {"uom_id": 5, "tracking": "lot", "is_storable": True}
            },
            "stock.lot": {6: {"product_id": 4, "company_id": company}},
            "stock.picking.type": {
                7: {"code": "incoming", "company_id": company},
                8: {"code": "outgoing", "company_id": company},
            },
        }
        return {k: models[model][k] for k in ids}


def test_physical_control_rejects_wrong_lot_balance_before_writes():
    event = {
        "sequence": 1,
        "line": "L",
        "transfer": "IN",
        "move": "M",
        "kind": "receipt",
        "date": "2026-03-01",
        "product": 4,
        "lot": 6,
        "unit": 5,
        "operation": 7,
        "from": 1,
        "to": 2,
        "return_transfer": "",
        "return_move": "",
        "quantity": "8",
    }
    controls = [{"product": 4, "lot": 6, "location": 2, "opening": 0, "closing": 7}]
    cfg = {"events": "e", "controls": "q"}
    resources = {"e": [event], "q": controls}
    with pytest.raises(MigrationError, match="closing stock"):
        _read_input(cfg, Snapshot(resources), Dimensions(), 1, {})
    controls[0]["closing"] = 8
    events, _ = _read_input(cfg, Snapshot(resources), Dimensions(), 1, {})
    assert events["IN"]["impact"][(4, 2, 6)] == 8
    bad = {
        **event,
        "transfer": "RETURN",
        "move": "BACK",
        "sequence": 2,
        "line": "L2",
        "kind": "return",
        "from": 2,
        "to": 1,
        "return_transfer": "IN",
        "return_move": "M",
        "quantity": 9,
    }
    resources["e"].append(bad)
    with pytest.raises(MigrationError, match="exceeds"):
        _read_input(cfg, Snapshot(resources), Dimensions(), 1, {})
