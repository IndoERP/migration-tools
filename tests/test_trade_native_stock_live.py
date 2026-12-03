"""Native receipt, shipment and partial return on an isolated lot and physical stock book."""

import os
from datetime import UTC, datetime
from uuid import uuid4

import pytest
import yaml
from test_trade_live import fixture_product, write

from erp_migrate.cli import dispatch
from erp_migrate.mapping import MigrationError, external_id
from erp_migrate.target import Target


@pytest.mark.skipif(
    not os.getenv("MIGRATION_TRADE_TEST_URL"), reason="requires disposable ERPForAll"
)
def test_real_native_stock_lot_receipt_ship_return_and_lost_reply(
    tmp_path, monkeypatch
):
    cfg = {
        "url": os.environ["MIGRATION_TRADE_TEST_URL"],
        "database": os.environ["MIGRATION_TRADE_TEST_DB"],
        "token_env": "MIGRATION_TRADE_TEST_TOKEN",
    }
    target = Target(cfg)
    c = int(os.getenv("MIGRATION_TRADE_TEST_COMPANY", "1"))

    def find(model, domain, fields):
        return target.call(
            c,
            model,
            "search_read",
            {"domain": domain, "fields": fields, "limit": 1, "load": None},
        )[0]

    tag = uuid4().hex[:12]
    unit = find("uom.uom", [], ["id"])["id"]
    item = fixture_product(target, c, tag, unit, tracked=True)
    lot = target.call(
        c,
        "stock.lot",
        "create",
        {
            "vals_list": [
                {
                    "name": "QA-PHYSICAL-" + tag,
                    "product_id": item["id"],
                    "company_id": c,
                }
            ]
        },
        str(uuid4()),
    )[0]
    incoming = find(
        "stock.picking.type",
        [["company_id", "=", c], ["code", "=", "incoming"]],
        ["id", "warehouse_id", "default_location_src_id", "default_location_dest_id"],
    )
    outgoing = find(
        "stock.picking.type",
        [["warehouse_id", "=", incoming["warehouse_id"]], ["code", "=", "outgoing"]],
        ["id", "default_location_dest_id", "return_picking_type_id"],
    )
    loc = incoming["default_location_dest_id"]
    client = outgoing["default_location_dest_id"]
    day = datetime.now(UTC).date().isoformat()
    events = []
    for n, kind, op, src, dst, qty in [
        (1, "receipt", incoming["id"], incoming["default_location_src_id"], loc, 8),
        (2, "shipment", outgoing["id"], loc, client, 5),
        (
            3,
            "return",
            outgoing["return_picking_type_id"] or outgoing["id"],
            client,
            loc,
            2,
        ),
    ]:
        events.append(
            dict(
                company=1,
                sequence=n,
                transfer=tag + "-T" + str(n),
                move="M" + str(n),
                line="L" + str(n),
                kind=kind,
                date=day,
                operation=op,
                product=item["id"],
                unit=item["uom_id"],
                lot=lot,
                **{"from": src},
                to=dst,
                quantity=qty,
                return_transfer=tag + "-T2" if n == 3 else "",
                return_move="M2" if n == 3 else "",
            )
        )
    controls = [
        {
            "company": 1,
            "product": item["id"],
            "location": loc,
            "lot": lot,
            "opening": 0,
            "closing": 5,
        }
    ]
    write(tmp_path / "events.csv", events[0], events)
    write(tmp_path / "controls.csv", controls[0], controls)
    src = "physical-lot-" + tag
    config = {
        "version": 1,
        "extends": "builtin:native-physical-stock",
        "source_id": src,
        "target": cfg,
        "companies": [{"target": c, "source": 1, "mode": "native", "cutoff": day}],
        "source": {
            "type": "file",
            "entities": {
                "physical_events": {"path": "events.csv"},
                "physical_controls": {"path": "controls.csv"},
            },
        },
    }
    project = tmp_path / "migration.yaml"
    project.write_text(yaml.safe_dump(config))
    # A receipt in January and a shipment/return in February would both land
    # in today's period. The preflight must reject the entire source before writing.
    dated = [
        {**row, "date": "2020-01-31" if row["sequence"] == 1 else "2020-02-01"}
        for row in events
    ]
    write(tmp_path / "events.csv", dated[0], dated)
    for operation in ("dry-run", "apply"):
        with pytest.raises(MigrationError, match="cannot preserve"):
            dispatch(operation, project)
    assert not target.ids(
        c,
        "stock.picking",
        [
            external_id(src, 1, "native_physical_transfer", [row["transfer"]])
            for row in dated
        ],
    )
    assert (
        target.call(
            c, "stock.move.line", "search_count", {"domain": [["lot_id", "=", lot]]}
        )
        == 0
    )
    # The same-day case uses a separate project, journal and source snapshot.
    config["source_id"] = src = tag + "-same-day"
    config["state_path"] = "same-day.sqlite3"
    project.write_text(yaml.safe_dump(config))
    write(tmp_path / "events.csv", events[0], events)
    dispatch("dry-run", project)
    real = Target.call

    def lost(self, company, model, method, body, key=None, **kwargs):
        response = real(self, company, model, method, body, key, **kwargs)
        if model == "stock.picking" and method == "button_validate":
            raise MigrationError("Synthetic connection loss after committed validation")
        return response

    with monkeypatch.context() as m:
        m.setattr(Target, "call", lost)
        with pytest.raises(MigrationError, match="Synthetic connection loss"):
            dispatch("apply", project)
    dispatch("resume", project)
    dispatch("resume", project)
    report = dispatch("reconcile", project)
    stock = (
        report["native_stock"] if "native_stock" in report else report["stock_replay"]
    )
    assert stock[str(c)]["already_done"] == 3
    assert stock[str(c)]["returns"] == 1
    assert stock[str(c)]["verified_dimensions"] == 1
    by_lot = target.call(
        c,
        "stock.move.line",
        "search_read",
        {
            "domain": [["lot_id", "=", lot]],
            "fields": ["move_id", "picking_id", "quantity"],
            "limit": 10,
            "load": None,
        },
    )
    assert sorted(v["quantity"] for v in by_lot) == [2, 5, 8]
    moves = target.records(
        c,
        "stock.move",
        [r["move_id"] for r in by_lot],
        ["origin_returned_move_id", "state"],
    )
    ids = target.ids(
        c, "stock.move", [external_id(src, 1, "native_physical_move", ["M2"])]
    )
    assert len(ids) == 1
    assert (
        sum(
            row["origin_returned_move_id"] == next(iter(ids.values()))
            for row in moves.values()
        )
        == 1
    )
    assert all(row["state"] == "done" for row in moves.values())
