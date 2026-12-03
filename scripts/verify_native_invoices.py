"""Verify VAT, partial customer/vendor payments and exact AR/AP on a disposable local ERP."""

import argparse
import json
import tempfile
import uuid
from datetime import date
from decimal import Decimal
from pathlib import Path
from unittest.mock import patch
from urllib.parse import urlsplit

import yaml
from verify_finance_inventory import create, read, write_table

from erp_migrate.engine import run
from erp_migrate.mapping import MigrationError, external_id
from erp_migrate.target import Target


def verify(args):
    if urlsplit(args.url).hostname not in {"localhost", "127.0.0.1", "::1"}:
        raise ValueError("Verification requires a disposable local ERPForAll database")
    tc = {"url": args.url, "database": args.database, "token_env": "ERP_TOKEN"}
    t = Target(tc)
    c = args.company
    run_id = "MIG" + uuid.uuid4().hex[:9].upper()
    party = create(
        t, c, "res.partner", name=run_id + " Domestic buyer and supplier", company_id=c
    )
    currency = t.records(c, "res.company", [c], ["currency_id"])[c]["currency_id"]
    today = date.today().isoformat()
    scope = {"kind": "company", "company_id": c}
    # A disposable chart with several AR/AP accounts needs an explicit invoice default.
    # Retain any choice already made. Use the standard demo chart defaults on an empty fixture.
    keys = [
        "account.invoice_receivable_account_code",
        "account.invoice_payable_account_code",
    ]
    existing = t.call(
        c, "ir.config.setting", "erp_read_values", {"scope": scope, "keys": keys}
    )
    changes = []
    for key, code, kind in zip(
        keys,
        ["121000", "211000"],
        ["asset_receivable", "liability_payable"],
        strict=True,
    ):
        matches = read(
            t,
            c,
            "account.account",
            [["code", "=", code], ["account_type", "=", kind]],
            ["id"],
        )
        if len(matches) != 1:
            raise ValueError(
                "Enable ERPForAll demo accounting with the standard receivable and payable accounts"
            )
        val = next(r["value"] for r in existing["values"] if r["key"] == key)
        if not val:
            changes.append({"key": key, "value": code})
    if changes:
        t.call(
            c,
            "ir.config.setting",
            "erp_write_values",
            {
                "scope": scope,
                "expected_revision": existing["revision"],
                "changes": changes,
            },
            str(uuid.uuid4()),
        )
    bank = read(t, c, "account.journal", [["type", "=", "bank"]], ["id"])[0]["id"]
    headers, lines, payments = [], [], []
    expected_total = Decimal(0)
    for kind, label, usage, acct, base, partial in (
        ("out_invoice", "INV", "sale", "income", 100, 40),
        ("in_invoice", "BILL", "purchase", "expense", 80, 20),
    ):
        journal = read(t, c, "account.journal", [["type", "=", usage]], ["id"])[0]["id"]
        account = read(t, c, "account.account", [["account_type", "=", acct]], ["id"])[
            0
        ]["id"]
        target_tax = read(
            t,
            c,
            "account.tax",
            [
                ["company_id", "=", c],
                ["type_tax_use", "=", usage],
                ["amount_type", "=", "percent"],
                ["amount", "=", 11],
            ],
            ["id"],
        )[0]["id"]
        net = Decimal(base)
        vat = net * Decimal("0.11")
        total = net + vat
        expected_total += total
        headers.append(
            (
                label,
                "A",
                today,
                today,
                today,
                kind,
                "posted",
                run_id + " " + label,
                journal,
                party,
                currency,
                net,
                vat,
                total,
                total - partial,
            )
        )
        lines.append(
            (
                label + "-1",
                "A",
                today,
                label,
                "Taxable service",
                1,
                net,
                account,
                0,
                net,
                target_tax,
                11,
                vat,
            )
        )
        payments.append(("PAY-" + label, "A", today, label, bank, partial))
    base = Path(tempfile.mkdtemp(prefix="migration-native-invoices-"))
    source = {
        "invoices": write_table(
            base,
            "docs",
            "document,company,date,accounting_date,due,kind,state,reference,journal,partner,currency,subtotal,tax,total,residual",
            headers,
        ),
        "invoice_lines": write_table(
            base,
            "lines",
            "id,company,date,document,label,quantity,unit_price,account,discount,subtotal,tax_id,vat_rate,tax",
            lines,
        ),
        "payments": write_table(
            base, "payments", "payment,company,date,document,journal,amount", payments
        ),
    }
    project = base / "project.yaml"
    config = {
        "extends": "builtin:native-invoices",
        "source_id": run_id,
        "source": {"type": "file", "entities": source},
        "target": tc,
        "companies": [{"source": "A", "target": c, "mode": "native", "cutoff": today}],
    }
    project.write_text(yaml.safe_dump(config))

    def counts():
        d = [["partner_id", "=", party], ["company_id", "=", c]]
        count = lambda m, ds: t.call(c, m, "search_count", {"domain": ds})
        pay = t.call(
            c,
            "account.payment",
            "search_read",
            {"domain": d, "fields": ["move_id"], "limit": 3, "load": None},
        )
        return (
            count(
                "account.move", d + [["move_type", "in", ["out_invoice", "in_invoice"]]]
            ),
            len(pay),
            len({r["move_id"] for r in pay}),
        )

    real = Target.call
    for op in ("dry-run", "apply", "resume", "reconcile"):
        try:
            if op == "apply" and args.interrupt:

                def lost(self, company, model, method, body, *args, **kwargs):
                    reply = real(self, company, model, method, body, *args, **kwargs)
                    if (
                        model == "account.payment.register"
                        and method == "action_create_payments"
                    ):
                        raise MigrationError("Synthetic lost payment response")
                    return reply

                try:
                    with patch.object(Target, "call", lost):
                        run(op, project)
                except MigrationError as exc:
                    assert "Synthetic lost payment response" in str(exc), str(exc)
                else:
                    raise AssertionError(
                        "Expected a lost response after successful first payment"
                    )
                assert counts() == (1, 1, 1)
                result = run("resume", project)
            else:
                result = run(op, project)
        except Exception:
            print("Synthetic project", project, flush=True)
            raise
        observed = counts()
        assert observed == ((0, 0, 0) if op == "dry-run" else (2, 2, 2)), observed
        print(
            json.dumps(
                {
                    "operation": op,
                    "effects": observed,
                    "documents": result["native_documents"],
                }
            ),
            flush=True,
        )
    for h in headers:
        xid = external_id(run_id, "A", "native_documents", [h[0]])
        rid = t.ids(c, "account.move", [xid])[xid]
        out = t.records(
            c,
            "account.move",
            [rid],
            [
                "amount_untaxed",
                "amount_tax",
                "amount_total",
                "amount_residual",
                "payment_state",
                "state",
            ],
        )[rid]
        assert out["state"] == "posted" and out["payment_state"] == "partial"
        assert [
            Decimal(str(out[k]))
            for k in ("amount_untaxed", "amount_tax", "amount_total", "amount_residual")
        ] == list(h[-4:])
    print(
        json.dumps(
            {
                "ok": True,
                "invoice": {
                    "net": 100,
                    "vat": 11,
                    "gross": 111,
                    "received": 40,
                    "open": 71,
                },
                "bill": {
                    "net": 80,
                    "vat": 8.8,
                    "gross": 88.8,
                    "paid": 20,
                    "open": 68.8,
                },
                "native_documents": 2,
                "payment_entries": 2,
            }
        )
    )


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--url", required=True)
    cli.add_argument("--database", required=True)
    cli.add_argument("--company", type=int, default=1)
    cli.add_argument(
        "--interrupt",
        action="store_true",
        help="Drop the first payment confirmation and verify recovery",
    )
    verify(cli.parse_args())
