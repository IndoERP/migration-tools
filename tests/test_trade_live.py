"""Opt-in synthetic Odoo trade cutover against an explicitly disposable ERPForAll target."""

import csv
import os
from pathlib import Path
from uuid import uuid4

import pytest
import yaml

from erp_migrate.cli import dispatch
from erp_migrate.mapping import external_id
from erp_migrate.target import Target


def write(path, columns, rows):
    with path.open("w", newline="") as out:
        w = csv.DictWriter(out, fieldnames=columns)
        w.writeheader()
        w.writerows(rows)


def fixture_product(target, company, tag, unit, *, service=False, tracked=False):
    """Provision a private fixture on an empty demo catalog, using the template's native variant."""
    template = target.call(
        company,
        "product.template",
        "create",
        {
            "vals_list": [
                {
                    "name": "Migration QA " + tag,
                    "company_id": company,
                    "uom_id": unit,
                    "type": "service" if service else "consu",
                    "is_storable": not service,
                    "tracking": "lot" if tracked else "none",
                    "invoice_policy": "order",
                    "purchase_method": "purchase" if service else "receive",
                }
            ]
        },
        str(uuid4()),
    )[0]
    rows = target.call(
        company,
        "product.product",
        "search_read",
        {
            "domain": [["product_tmpl_id", "=", template]],
            "fields": ["id", "uom_id"],
            "limit": 2,
            "load": None,
        },
    )
    assert len(rows) == 1
    return rows[0]


@pytest.mark.skipif(
    not os.getenv("MIGRATION_TRADE_TEST_URL"), reason="requires disposable ERPForAll"
)
def test_live_partial_sales_and_purchases(tmp_path):
    conf = {
        "url": os.environ["MIGRATION_TRADE_TEST_URL"],
        "database": os.environ["MIGRATION_TRADE_TEST_DB"],
        "token_env": "MIGRATION_TRADE_TEST_TOKEN",
    }
    c = int(os.getenv("MIGRATION_TRADE_TEST_COMPANY", "1"))
    target = Target(conf)

    def find(model, domain, fields):
        return target.call(
            c,
            model,
            "search_read",
            {"domain": domain, "fields": fields, "limit": 100, "load": None},
        )

    company = target.records(c, "res.company", [c], ["currency_id"])[c]
    currency = company["currency_id"]
    partner = find("res.partner", [["company_id", "=", False]], ["id"])[0]["id"]
    wh = find("stock.warehouse", [["company_id", "=", c]], ["id"])[0]["id"]
    both = find(
        "product.product",
        [
            ["type", "=", "service"],
            ["purchase_method", "=", "purchase"],
            ["invoice_policy", "=", "order"],
        ],
        ["id", "uom_id"],
    )
    goods = find(
        "product.product",
        [["type", "=", "consu"], ["tracking", "=", "none"]],
        ["id", "uom_id"],
    )
    pair = next(
        (
            (svc, prod)
            for svc in both
            for prod in goods
            if svc["uom_id"] == prod["uom_id"]
        ),
        None,
    )
    if pair:
        service, product = pair
        unit = product["uom_id"]
    else:
        unit = find("uom.uom", [], ["id"])[0]["id"]
        product = fixture_product(target, c, uuid4().hex[:10], unit)
        service = fixture_product(target, c, uuid4().hex[:10], unit, service=True)
    routes = {}
    for kind, code in (("sale", "outgoing"), ("purchase", "incoming")):
        r = find(
            "stock.picking.type",
            [["code", "=", code], ["warehouse_id", "=", wh]],
            ["id", "default_location_src_id", "default_location_dest_id"],
        )[0]
        routes[kind] = {
            "type": r["id"],
            "from": r["default_location_src_id"],
            "to": r["default_location_dest_id"],
        }
    tag = uuid4().hex[:12]
    ent = {}
    for kind in ("sale", "purchase"):
        heads = [
            {
                "id": i,
                "company_id": 1,
                "name": f"QA-{tag}-{kind}-{i}",
                "partner_id": 11,
                "currency_id": 12,
                "state": ("sale" if kind == "sale" else "purchase")
                if i == 1
                else "draft",
                "date_order": "2026-03-01 07:00:00",
            }
            for i in (1, 2)
        ]
        qty = "product_uom_qty" if kind == "sale" else "product_qty"
        done = "qty_delivered" if kind == "sale" else "qty_received"
        rows = [
            {
                "id": lid,
                "order_id": order,
                "name": f"QA source line {lid}",
                "product_id": 13,
                "product_uom": 14,
                "price_unit": 10,
                "discount": 10,
                "tax_id": "",
                "qty_invoiced": inv,
                qty: ordered,
                done: fulfilled,
                "price_subtotal": ordered * 9,
                "price_total": ordered * 9,
            }
            for lid, order, ordered, fulfilled, inv in [
                (10, 1, 10, 4, 4),
                (11, 1, 10, 6, 2),
                (12, 1, 10, 2, 6),
                (13, 2, 3, 0, 0),
                (14, 1, 5, 5, 5),
            ]
        ]
        for model, data in ((kind + ".order", heads), (kind + ".order.line", rows)):
            filename = model + ".csv"
            write(tmp_path / filename, data[0], data)
            ent[model] = {"path": filename}
    src = {
        "version": 1,
        "source_id": "synthetic-trade-" + tag,
        "source": {"type": "file", "entities": ent},
        "target": conf,
        "companies": [
            {"source": 1, "target": c, "mode": "opening", "cutoff": "2026-03-01"}
        ],
        "trade": {
            "snapshot_as_of": "2026-03-01",
            "output": "prepared",
            "companies": {
                "1": {
                    "refs": {
                        "partners": {"11": partner},
                        "currencies": {"12": currency},
                        "products": {"13": product["id"]},
                        "units": {"14": unit},
                    },
                    "warehouse": wh,
                    "routes": routes,
                    "billing_services": {
                        k: {str(unit): service["id"]} for k in ("sale", "purchase")
                    },
                }
            },
        },
    }
    project = tmp_path / "source.yaml"
    project.write_text(yaml.safe_dump(src))
    receipt = dispatch("prepare-trade", project)
    assert receipt == dispatch("prepare-trade", project)
    prepared = tmp_path / "prepared" / "migration.yaml"
    dispatch("dry-run", prepared)
    dispatch("apply", prepared)
    dispatch("resume", prepared)
    verified = dispatch("reconcile", prepared)
    for kind in ("sale", "purchase"):
        name = kind + "_confirmed"
        xid = external_id(src["source_id"], 1, name, ["1"])
        oid = target.ids(c, kind + ".order", [xid])[xid]
        counter = "delivery_count" if kind == "sale" else "receipt_count"
        h = target.records(
            c,
            kind + ".order",
            [oid],
            ["state", "amount_total", "invoice_count", counter, "order_line"],
        )[oid]
        assert h["state"] == ("sale" if kind == "sale" else "purchase")
        assert h["invoice_count"] == 0 and h[counter] == 1 and len(h["order_line"]) == 4
        assert h["amount_total"] == (6 + 8 + 4) * 9
        stock_xid = external_id(src["source_id"], 1, "trade_moves", [kind + "-12"])
        mid = target.ids(c, "stock.move", [stock_xid])[stock_xid]
        move = target.records(
            c,
            "stock.move",
            [mid],
            ["product_uom_qty", "state", "product_id", "picking_id"],
        )[mid]
        assert (
            move["product_uom_qty"] == 4
            and move["state"] != "done"
            and move["product_id"] == product["id"]
        )
    assert verified["counts"][f"{c}/trade_evidence"]["selected"] == 10


@pytest.mark.skipif(
    not os.getenv("MIGRATION_TRADE_TEST_URL"), reason="requires disposable ERPForAll"
)
def test_normalized_prepare_opening_creates_draft_sales_and_purchases(tmp_path):
    conf = {
        "url": os.environ["MIGRATION_TRADE_TEST_URL"],
        "database": os.environ["MIGRATION_TRADE_TEST_DB"],
        "token_env": "MIGRATION_TRADE_TEST_TOKEN",
    }
    c = int(os.getenv("MIGRATION_TRADE_TEST_COMPANY", "1"))
    target = Target(conf)

    def one(model, fields, domain):
        return target.call(
            c,
            model,
            "search_read",
            {"domain": domain, "fields": fields, "limit": 1, "load": None},
        )[0]

    item = one(
        "product.product",
        ["id", "uom_id"],
        [["type", "=", "consu"], ["uom_id", "!=", False]],
    )
    partner = one("res.partner", ["id"], [["company_id", "=", False]])["id"]
    currency = target.records(c, "res.company", [c], ["currency_id"])[c]["currency_id"]
    tag = uuid4().hex[:12]
    for file, fields in (
        (
            "ledger",
            "id company date document account partner open_item due currency debit credit amount_currency",
        ),
        ("stock", "id company date product location lot tracking unit quantity value"),
    ):
        write(tmp_path / (file + ".csv"), fields.split(), [])
    orders = [
        {
            "id": i,
            "company": "OPS",
            "date": "2026-03-01",
            "kind": kind,
            "document": f"QA-{tag}-{kind}",
            "product": item["id"],
            "partner": partner,
            "currency": currency,
            "unit": item["uom_id"],
            "ordered": 10,
            "fulfilled": 3,
            "invoiced": 3,
            "unit_price": 10,
        }
        for i, kind in enumerate(("sale", "purchase"), 1)
    ]
    write(tmp_path / "orders.csv", orders[0], orders)
    cas = [{"target": c, "source": "OPS", "cutoff": "2026-03-02", "mode": "opening"}]
    prep = tmp_path / "prepare.yaml"
    prep.write_text(
        yaml.safe_dump(
            {
                "version": 1,
                "companies": cas,
                "opening_inputs": {
                    "ledger": "ledger.csv",
                    "stock": "stock.csv",
                    "orders": "orders.csv",
                    "output": "cutover",
                },
            }
        )
    )
    receipt = dispatch("prepare-opening", prep)
    assert receipt["ok"]
    project = tmp_path / "migration.yaml"
    project.write_text(
        yaml.safe_dump(
            {
                "version": 1,
                "extends": "builtin:opening-trade",
                "source_id": "legacy-" + tag,
                "companies": cas,
                "target": conf,
                "source": {
                    "type": "file",
                    "entities": {
                        alias: {
                            "path": str(Path(receipt["directory"]) / (alias + ".csv"))
                        }
                        for alias in (
                            "open_sale_headers",
                            "open_purchase_headers",
                            "open_orders",
                        )
                    },
                },
            }
        )
    )
    dispatch("dry-run", project)
    dispatch("apply", project)
    dispatch("resume", project)
    dispatch("reconcile", project)
    for kind, entity in (("sale", "open_sales"), ("purchase", "open_purchases")):
        doc = "QA-" + tag + "-" + kind
        xid = external_id("legacy-" + tag, "OPS", entity, [doc])
        oid = target.ids(c, kind + ".order", [xid])[xid]
        order = target.records(
            c, kind + ".order", [oid], ["state", "amount_total", "order_line"]
        )[oid]
        assert (
            order["state"] == "draft"
            and order["amount_total"] == 70
            and len(order["order_line"]) == 1
        )
