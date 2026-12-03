"""Run an opt-in, synthetic GL and stock cutover on a disposable local ERPForAll."""

import argparse
import csv
import json
import os
import tempfile
import uuid
from datetime import date, timedelta
from pathlib import Path
from urllib.parse import urlsplit

import yaml

from erp_migrate.business import prepare_opening
from erp_migrate.engine import run
from erp_migrate.mapping import external_id
from erp_migrate.target import Target


def write_table(base, name, columns, rows):
    path = base / (name + ".csv")
    with path.open("w", newline="", encoding="utf-8") as file:
        writer = csv.writer(file)
        writer.writerow(columns.split(","))
        writer.writerows(rows)
    return {"path": str(path)}


def read(target, company, model, domain, fields):
    return target.call(
        company,
        model,
        "search_read",
        {"domain": domain, "fields": fields, "limit": 2, "load": None},
    )


def create(target, company, model, **values):
    return target.call(
        company, model, "create", {"vals_list": values}, str(uuid.uuid4())
    )


def run_live(args):
    if (
        urlsplit(args.url).hostname not in {"localhost", "127.0.0.1", "::1"}
        or args.opening == args.native
    ):
        raise ValueError("Use a disposable local target and two distinct companies")
    target_config = {
        "url": args.url,
        "token_env": "ERP_TOKEN",
        "database": args.database,
    }
    target = Target(target_config)
    a, b = args.opening, args.native
    mark = "MIG" + uuid.uuid4().hex[:7].upper()
    base = Path(tempfile.mkdtemp(prefix="migration-domain-"))
    day = date.today().isoformat()
    prior_day = (date.today() - timedelta(days=1)).isoformat()

    def journal(c):
        return create(
            target,
            c,
            "account.journal",
            name=mark + " journal",
            code=mark[:8],
            type="general",
        )

    def acct(c, label, kind, seq):
        return create(
            target,
            c,
            "account.account",
            name=mark + " " + label,
            code=mark + str(seq),
            account_type=kind,
        )

    aj, bj = journal(a), journal(b)
    ar = acct(a, "receivable", "asset_receivable", 1)
    ap = acct(a, "payable", "liability_payable", 6)
    cash = acct(a, "cash", "asset_cash", 2)
    income = acct(a, "income", "income", 3)
    stock = acct(a, "stock value", "asset_current", 4)
    opening_offset = acct(a, "opening offset", "equity", 5)
    expense, liability = (
        acct(b, "expense", "expense", 1),
        acct(b, "liability", "liability_current", 2),
    )
    partner = create(target, a, "res.partner", name=mark + " Buyer", company_id=a)
    currency = target.records(a, "res.company", [a], ["currency_id"])[a]["currency_id"]
    location = read(
        target,
        a,
        "stock.location",
        [["company_id", "=", a], ["usage", "=", "internal"]],
        ["id"],
    )[0]["id"]
    catalog_source = {}
    catalog_source["uom.uom"] = write_table(
        base,
        "units",
        "id,name,active,uom_type",
        [(1, mark + " unit", "true", "reference")],
    )
    catalog_source["product.template"] = write_table(
        base,
        "templates",
        "id,company_id,name,uom_id,type,tracking,default_code,barcode,list_price,active,product_variant_count",
        [
            (
                i,
                "A",
                mark + " " + track,
                1,
                "product",
                track,
                mark + track,
                mark + str(i),
                10,
                "true",
                1,
            )
            for i, track in enumerate(("lot", "serial"), 1)
        ],
    )
    catalog_source["product.product"] = write_table(
        base,
        "variants",
        "id,company_id,product_tmpl_id,default_code,barcode,active",
        [
            (i, "A", i, mark + track, mark + str(i), "true")
            for i, track in enumerate(("lot", "serial"), 1)
        ],
    )
    catalog = base / "catalog.yaml"
    catalog.write_text(
        yaml.safe_dump(
            {
                "extends": "builtin:odoo-catalog",
                "source_id": mark + "-catalog",
                "source": {"type": "file", "entities": catalog_source},
                "target": target_config,
                "companies": [
                    {"source": "A", "target": a, "mode": "opening", "cutoff": day}
                ],
            }
        )
    )
    for op in ("dry-run", "apply", "resume", "reconcile"):
        run(op, catalog)
    items = []
    for i, tracking in enumerate(("lot", "serial"), 1):
        xid = external_id(mark + "-catalog", "A", "catalog", [i])
        tmpl = target.ids(a, "product.template", [xid])[xid]
        variant = read(
            target,
            a,
            "product.product",
            [["product_tmpl_id", "=", tmpl]],
            ["id", "uom_id", "is_storable", "tracking", "default_code", "barcode"],
        )[0]
        assert variant["is_storable"] and variant["tracking"] == tracking
        assert variant["default_code"] == mark + tracking and variant[
            "barcode"
        ] == mark + str(i)
        product, unit = variant["id"], variant["uom_id"]
        lot = create(
            target,
            a,
            "stock.lot",
            name=mark + tracking,
            product_id=product,
            company_id=a,
        )
        items.append((product, lot))
    companies = [
        {"source": "A", "target": a, "mode": "opening", "cutoff": day},
        {"source": "B", "target": b, "mode": "native", "cutoff": prior_day},
    ]
    write_table(
        base,
        "ledger",
        "id,company,date,document,account,partner,open_item,due,currency,debit,credit,amount_currency",
        [
            (1, "A", day, "INV", ar, partner, "INV", day, currency, 100, 0, 100),
            (2, "A", day, "INV", income, "", "", "", currency, 0, 100, -100),
            (3, "A", day, "PAY", ar, partner, "INV", day, currency, 0, 40, -40),
            (4, "A", day, "PAY", cash, "", "", "", currency, 40, 0, 40),
            (5, "A", day, "STK", stock, "", "", "", currency, 30, 0, 30),
            (6, "A", day, "STK", opening_offset, "", "", "", currency, 0, 30, -30),
            (7, "A", day, "BILL", ap, partner, "BILL", day, currency, 0, 80, -80),
            (8, "A", day, "BILL", opening_offset, "", "", "", currency, 80, 0, 80),
            (9, "A", day, "SUPPAY", ap, partner, "BILL", day, currency, 20, 0, 20),
            (10, "A", day, "SUPPAY", cash, "", "", "", currency, 0, 20, -20),
        ],
    )
    write_table(
        base,
        "stock",
        "id,company,date,product,location,lot,tracking,unit,quantity,value",
        [
            (1, "A", day, items[0][0], location, items[0][1], "lot", unit, 3, 30),
            (2, "A", day, items[1][0], location, items[1][1], "serial", unit, 1, 0),
        ],
    )
    write_table(
        base,
        "orders",
        "id,company,date,kind,document,product,partner,currency,unit,ordered,fulfilled,invoiced,unit_price",
        [],
    )
    prepared = prepare_opening(
        {
            "companies": companies,
            "opening_inputs": {
                "ledger": "ledger.csv",
                "stock": "stock.csv",
                "orders": "orders.csv",
                "output": "prepared",
            },
        },
        base,
    )
    source = {
        k: {"path": str(Path(prepared["directory"]) / (k + ".csv"))}
        for k in ("opening_entries", "opening_lines", "opening_stock")
    }
    source["journal_entries"] = write_table(
        base,
        "journal_entries",
        "id,company,date,target_journal_id,reference",
        [
            ("JE-01", "B", prior_day, bj, mark + " native"),
            ("JE-FUTURE", "B", day, bj, mark + " future excluded"),
        ],
    )
    source["journal_lines"] = write_table(
        base,
        "journal_lines",
        "id,entry,company,date,target_account_id,label,balance",
        [
            ("1", "JE-01", "B", prior_day, expense, "Expense", 75),
            ("2", "JE-01", "B", prior_day, liability, "Payable", -75),
        ],
    )
    project = base / "project.yaml"
    config = {
        "version": 1,
        "source_id": mark,
        "extends": [
            "builtin:opening-journal",
            "builtin:opening-stock",
            "builtin:odoo-plain-journal",
        ],
        "companies": companies,
        "source": {"type": "file", "entities": source},
        "target": target_config,
        "opening_stock": {"value_accounts": {str(a): [stock]}},
        "entities": {"opening_entries": {"fields": {"journal_id/.id": {"const": aj}}}},
    }
    project.write_text(yaml.safe_dump(config))

    def counters():
        def count(c, model, domain):
            return target.call(c, model, "search_count", {"domain": domain})

        return (
            count(a, "account.move", [["journal_id", "=", aj]]),
            count(b, "account.move", [["journal_id", "=", bj]]),
            count(
                a,
                "stock.move",
                [
                    ["product_id", "in", [p for p, _ in items]],
                    ["is_inventory", "=", True],
                ],
            ),
        )

    assert counters() == (0, 0, 0)
    for op in ("plan", "dry-run", "apply", "resume", "reconcile"):
        try:
            result = run(op, project)
            counts = counters()
            assert counts == ((0, 0, 0) if op in ("plan", "dry-run") else (1, 1, 2)), (
                counts
            )
            print(
                json.dumps(
                    {
                        "operation": op,
                        "ok": True,
                        "stock": result.get("opening_stock"),
                        "effects": counts,
                    }
                ),
                flush=True,
            )
        except Exception:
            print(f"Private synthetic project: {project}", flush=True)
            raise
    for c, src, alias, key in (
        (a, "A", "opening_entries", "opening"),
        (b, "B", "entries", "JE-01"),
    ):
        xid = external_id(mark, src, alias, [key])
        rid = target.ids(c, "account.move", [xid])[xid]
        assert (
            target.records(c, "account.move", [rid], ["state"])[rid]["state"]
            == "posted"
        )
    rows = read(
        target,
        a,
        "account.move.line",
        [["account_id", "=", ar], ["partner_id", "=", partner]],
        ["amount_residual", "balance"],
    )
    assert len(rows) == 1 and float(rows[0]["amount_residual"]) == 60
    rows = read(
        target,
        a,
        "account.move.line",
        [["account_id", "=", ap], ["partner_id", "=", partner]],
        ["amount_residual", "balance"],
    )
    assert len(rows) == 1 and float(rows[0]["amount_residual"]) == -60
    for (prod, lot), qty in zip(items, (3, 1)):
        rows = read(
            target,
            a,
            "stock.quant",
            [
                ["product_id", "=", prod],
                ["lot_id", "=", lot],
                ["location_id", "=", location],
            ],
            ["quantity"],
        )
        assert len(rows) == 1 and float(rows[0]["quantity"]) == qty
    if args.aged:
        for suffix in ("receivable", "payable"):
            xid = "account_reporting.report_aged_" + suffix
            report = target.ids(a, "reporting.report", [xid])[xid]
            opts = target.call(
                a,
                "reporting.report",
                "erp_report_options",
                {"report": report, "previous": False},
            )["options"]
            total = next(
                i for i, c in enumerate(opts["columns"]) if c["label"] == "total"
            )
            opts["date"] = {"mode": "single", "preset": "today"}
            rows = target.call(
                a, "reporting.report", "erp_report_lines", {"options": opts}
            )["lines"]
            partner_rows = [
                r
                for r in rows
                if r["id"].endswith(f"|group:partner_id~res.partner~{partner}")
            ]
            assert (
                len(partner_rows) == 1
                and float(partner_rows[0]["cells"][total]["value"]) == 60
            )
    print(
        json.dumps(
            {
                "ok": True,
                "opening_receivable": 60,
                "opening_payable": 60,
                "native_posted": 1,
                "lot_quantity": 3,
                "serial_quantity": 1,
                "aged_providers": args.aged,
            }
        )
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--url", required=True)
    parser.add_argument("--database", required=True)
    parser.add_argument(
        "--aged",
        action="store_true",
        help="Check real Aged Receivable and Aged Payable report providers (requires account_reporting)",
    )
    parser.add_argument("--opening", required=True, type=int)
    parser.add_argument("--native", required=True, type=int)
    if not os.environ.get("ERP_TOKEN"):
        parser.error("Set ERP_TOKEN for the disposable local target")
    run_live(parser.parse_args())
