"""Replay domestic invoices, bills and their single-document payment allocations."""

import json
from collections import Counter
from datetime import date
from decimal import ROUND_HALF_UP, Decimal, InvalidOperation

from .mapping import MigrationError, digest

PAYMENT_DIRECTION = {
    "out_invoice": "inbound", "out_receipt": "inbound",
    "in_invoice": "outbound", "in_receipt": "outbound",
}


def money(value):
    try:
        value = Decimal(str(value))
    except InvalidOperation:
        raise MigrationError("Invalid document or payment amount") from None
    if not value.is_finite():
        raise MigrationError("Non-finite document or payment amount")
    return value


def _positive_id(value):
    if isinstance(value, bool) or not str(value).isdigit() or int(value) <= 0:
        raise MigrationError(
            "Provide reviewed positive target IDs for financial crosswalks"
        )
    return int(value)


def lines_for(state, company, alias, doc):
    rows = list(
        state.conn.execute(
            """
        SELECT * FROM stage WHERE company=? AND entity=? AND json_extract(payload,'$.document')=?
        ORDER BY xid LIMIT 10001
    """,
            (company, alias, doc),
        )
    )
    if len(rows) > 10000:
        raise MigrationError("A single document exceeds the supported 10000-row bound")
    return [(r, json.loads(r["payload"])) for r in rows]


def controls(header, items, allocations, currency, cutoff, rounding):
    """Crossfoot the independent document totals before any target mutation."""
    if (
        header["kind"] not in PAYMENT_DIRECTION
        or header["state"] != "posted"
    ):
        raise MigrationError(
            "Only posted ordinary invoices, bills and sales or purchase receipts use this profile"
        )
    if _positive_id(header["currency"]) != currency or rounding <= 0:
        raise MigrationError(
            "Foreign-currency documents need their own tested posting profile"
        )
    if (
        not header["reference"]
        or not items
        or header["due"] != header["date"]
        or header["accounting_date"] != header["date"]
    ):
        raise MigrationError(
            "Document needs a reference, commercial lines and immediate same-day terms"
        )
    if date.fromisoformat(str(header["date"])) > date.fromisoformat(str(cutoff)):
        raise MigrationError("Included document is later than company cutoff")
    commercial = Decimal(0)
    tax = Decimal(0)

    def round_amount(v):
        return (v / rounding).quantize(Decimal(1), rounding=ROUND_HALF_UP) * rounding

    for _, line in items:
        qty, price = money(line["quantity"]), money(line["unit_price"])
        discount, rate = money(line["discount"]), money(line["vat_rate"])
        if (
            qty <= 0
            or price < 0
            or not line["label"]
            or not 0 <= discount <= 100
            or rate < 0
            or (not line["tax_id"] and rate)
        ):
            raise MigrationError(
                "Invalid commercial line, discount or percentage tax crosswalk"
            )
        untaxed = round_amount(qty * price * (1 - discount / 100))
        expected_tax = round_amount(untaxed * rate / 100)
        if expected_tax != money(line["tax"]) or untaxed != money(line["subtotal"]):
            raise MigrationError(
                "Commercial line subtotal or percentage VAT differs from source"
            )
        commercial += untaxed
        tax += expected_tax
    paid = Decimal(0)
    identities = set()
    for _, p in allocations:
        amount = money(p["amount"])
        if (
            amount <= 0
            or not p["payment"]
            or p["payment"] in identities
            or not str(header["date"]) <= str(p["date"]) <= str(cutoff)
        ):
            raise MigrationError(
                "Invalid or duplicate payment, date or allocation amount"
            )
        identities.add(p["payment"])
        paid += amount
    if (
        commercial <= 0
        or commercial != money(header["subtotal"])
        or tax != money(header["tax"])
        or commercial + tax != money(header["total"])
        or commercial + tax - paid != money(header["residual"])
        or paid > commercial + tax
    ):
        raise MigrationError(
            "Document total, payment allocations and open residual must agree"
        )


def _doc_check(target, company, rid, header, items):
    fields = [
        "ref",
        "state",
        "move_type",
        "date",
        "invoice_date",
        "invoice_date_due",
        "journal_id",
        "partner_id",
        "currency_id",
        "amount_total",
        "amount_untaxed",
        "amount_tax",
        "amount_residual",
        "invoice_line_ids",
        "line_ids",
    ]
    doc = target.records(company, "account.move", [rid], fields)[rid]
    expected = {
        "ref": header["reference"],
        "move_type": header["kind"],
        "date": str(header["accounting_date"]),
        "invoice_date": str(header["date"]),
        "invoice_date_due": str(header["due"]),
        "journal_id": _positive_id(header["journal"]),
        "partner_id": _positive_id(header["partner"]),
        "currency_id": _positive_id(header["currency"]),
    }
    if (
        any(doc[k] != v for k, v in expected.items())
        or money(doc["amount_total"]) != money(header["total"])
        or money(doc["amount_tax"]) != money(header["tax"])
        or money(doc["amount_untaxed"]) != money(header["subtotal"])
    ):
        raise MigrationError(
            "Target document fields, due date or totals differ from source"
        )
    rows = target.records(
        company,
        "account.move.line",
        doc["invoice_line_ids"],
        [
            "name",
            "display_type",
            "quantity",
            "price_unit",
            "discount",
            "account_id",
            "tax_ids",
            "sequence",
        ],
    )

    def actual(line):
        return (
            line["sequence"],
            line["name"],
            line["display_type"],
            money(line["quantity"]),
            money(line["price_unit"]),
            money(line["discount"]),
            line["account_id"],
            tuple(line["tax_ids"]),
        )

    observed = Counter(actual(line) for line in rows.values())
    desired = Counter(
        (
            i,
            line["label"],
            "product",
            money(line["quantity"]),
            money(line["unit_price"]),
            money(line["discount"]),
            _positive_id(line["account"]),
            (_positive_id(line["tax_id"]),) if line["tax_id"] else (),
        )
        for i, (_, line) in enumerate(items, 1)
    )
    if observed != desired:
        raise MigrationError(
            "Target invoice commercial lines differ from reviewed evidence"
        )
    balance = target.records(company, "account.move.line", doc["line_ids"], ["balance"])
    if sum(money(line["balance"]) for line in balance.values()) != 0:
        raise MigrationError("Target invoice journal is unbalanced")
    return doc


def _load_doc(target, company, state, staged, header, items):
    columns = [
        "id",
        "ref",
        "move_type",
        "date",
        "invoice_date",
        "journal_id/.id",
        "partner_id/.id",
        "currency_id/.id",
        "invoice_line_ids/display_type",
        "invoice_line_ids/sequence",
        "invoice_line_ids/name",
        "invoice_line_ids/quantity",
        "invoice_line_ids/price_unit",
        "invoice_line_ids/discount",
        "invoice_line_ids/account_id/.id",
        "invoice_line_ids/tax_ids/.id",
    ]
    root = [
        staged["xid"],
        header["reference"],
        header["kind"],
        header["accounting_date"],
        header["date"],
        header["journal"],
        header["partner"],
        header["currency"],
    ]
    rows = []
    for i, (_, line) in enumerate(items, 1):
        header_cells = list(map(str, root)) if i == 1 else [""] * len(root)
        rows.append(
            [
                *header_cells,
                "product",
                str(i),
                line["label"],
                str(line["quantity"]),
                str(line["unit_price"]),
                str(line["discount"]),
                str(line["account"]),
                str(line["tax_id"] or ""),
            ]
        )
    sig = digest(
        [
            "native-commercial-document",
            staged["xid"],
            staged["checksum"],
            [r["checksum"] for r, _ in items],
        ]
    )
    state.note(staged, "pending")
    reply = target.call(
        company,
        "account.move",
        "load",
        {"fields": columns, "data": rows},
        state.delivery(company, sig),
    )
    if (
        not isinstance(reply, dict)
        or not isinstance(reply.get("ids"), list)
        or len(reply["ids"]) != 1
        or reply.get("messages")
    ):
        raise MigrationError(
            "ERPForAll could not assemble the invoice; verify journal, taxes and receivable/payable account configuration"
        )
    return reply["ids"][0]


def _payment(
    target, company, state, operation, doc_id, header, staged, payment, before
):
    memo = staged["xid"]
    model = "account.payment"
    wanted = {
        "amount": money(payment["amount"]),
        "date": str(payment["date"]),
        "journal_id": _positive_id(payment["journal"]),
        "currency_id": _positive_id(header["currency"]),
        "partner_id": _positive_id(header["partner"]),
        "payment_type": PAYMENT_DIRECTION[header["kind"]],
    }

    def lookup():
        records = target.call(
            company,
            model,
            "search_read",
            {
                "domain": [["memo", "=", memo], ["company_id", "=", company]],
                "fields": [*wanted, "state", "move_id", "reconciled_invoice_count"],
                "limit": 2,
                "load": None,
            },
        )
        if len(records) > 1:
            raise MigrationError("Duplicate native payment provenance")
        return records[0] if records else None

    found = lookup()
    prev = state.previous(company, memo)
    if prev and prev["checksum"] != staged["checksum"]:
        raise MigrationError("Payment allocation changed after capture")
    if not found:
        if operation == "reconcile" or (prev and prev["phase"] == "verified"):
            raise MigrationError("Expected native payment is missing")
        if operation == "dry-run":
            return False
        actual_due = target.records(
            company, "account.move", [doc_id], ["amount_residual"]
        )[doc_id]["amount_residual"]
        if money(actual_due) != before:
            raise MigrationError(
                "Invoice open balance changed before payment registration"
            )
        sig = digest(["payment-registration", memo, staged["checksum"], doc_id])
        state.note(staged, "pending")
        wiz = target.call(
            company,
            "account.payment.register",
            "create",
            {
                "vals_list": {
                    "invoice_ids": [[6, 0, [doc_id]]],
                    "journal_id": wanted["journal_id"],
                    "amount": str(wanted["amount"]),
                    "payment_date": wanted["date"],
                    "communication": memo,
                }
            },
            state.delivery(company, sig + "/wizard"),
        )
        target.call(
            company,
            "account.payment.register",
            "action_create_payments",
            {"ids": [wiz]},
            state.delivery(company, sig + "/apply"),
        )
        found = lookup()
        if not found:
            raise MigrationError("Registered payment could not be identified")
        state.finish_delivery(company, sig + "/wizard")
        state.finish_delivery(company, sig + "/apply")
    comparable = {k: money(found[k]) if k == "amount" else found[k] for k in wanted}
    if (
        comparable != wanted
        or found["state"] not in {"paid", "in_process"}
        or found["reconciled_invoice_count"] != 1
    ):
        raise MigrationError(
            "Payment amount, partner, reconciliation, date, journal or currency differs"
        )
    if prev and prev["target_id"] and prev["target_id"] != found["id"]:
        raise MigrationError("Target payment identity changed")
    entry = target.records(
        company, "account.move", [found["move_id"]], ["state", "line_ids"]
    )[found["move_id"]]
    balances = target.records(
        company, "account.move.line", entry["line_ids"], ["balance"]
    )
    if (
        entry["state"] != "posted"
        or sum(money(r["balance"]) for r in balances.values()) != 0
    ):
        raise MigrationError("Payment journal is unposted or unbalanced")
    invoice_ids = target.records(company, "account.move", [doc_id], ["line_ids"])[
        doc_id
    ]["line_ids"]
    payment_ids = entry["line_ids"]
    debit, credit = (
        (invoice_ids, payment_ids)
        if PAYMENT_DIRECTION[header["kind"]] == "inbound"
        else (payment_ids, invoice_ids)
    )
    matches = target.call(
        company,
        "account.partial.reconcile",
        "search_read",
        {
            "domain": [
                ["debit_move_id", "in", debit],
                ["credit_move_id", "in", credit],
            ],
            "fields": ["amount"],
            "limit": 10001,
        },
    )
    if (
        len(matches) > 10000
        or sum(money(item["amount"]) for item in matches) != wanted["amount"]
    ):
        raise MigrationError(
            "Payment is not reconciled to the expected invoice for its source amount"
        )
    if operation in ("apply", "resume"):
        state.note(staged, "verified", found["id"])
    return True


def documents(operation, config, companies, target, state):
    spec = config.get("cutover", {}).get("native_documents")
    if not spec:
        return {}
    state.conn.execute(
        """CREATE INDEX IF NOT EXISTS temp.stage_document
           ON stage(company, entity, json_extract(payload,'$.document'), xid)"""
    )
    report = {}
    for c in companies:
        if c["mode"] != "native":
            continue
        company = c["target"]
        currency = target.records(company, "res.company", [company], ["currency_id"])[
            company
        ]["currency_id"]
        rounding = money(
            target.records(company, "res.currency", [currency], ["rounding"])[currency][
                "rounding"
            ]
        )
        counts = {"documents": 0, "payments": 0, "total": "0", "open": "0"}
        gross = due = Decimal(0)
        for child in ("lines", "payments"):
            orphan = state.conn.execute(
                """
                SELECT 1 FROM stage l LEFT JOIN stage h ON h.company=l.company AND h.entity=?
                AND json_extract(h.payload,'$.document')=json_extract(l.payload,'$.document')
                WHERE l.company=? AND l.entity=? AND h.xid IS NULL LIMIT 1
            """,
                (spec["headers"], company, spec[child]),
            ).fetchone()
            if orphan:
                raise MigrationError(
                    "Commercial line or allocation has no included source document"
                )
        for col, alias in (
            ("document", spec["headers"]),
            ("payment", spec["payments"]),
        ):
            duplicates = state.conn.execute(
                """
                SELECT 1 FROM stage WHERE company=? AND entity=? GROUP BY json_extract(payload,?)
                HAVING count(*)>1 LIMIT 1
            """,
                (company, alias, "$." + col),
            ).fetchone()
            if duplicates:
                raise MigrationError(
                    "Duplicate document or shared payment identity needs a separate allocation workflow"
                )
        for batch in state.batches(company, spec["headers"], 100):
            for staged in batch:
                h = json.loads(staged["payload"])
                items = lines_for(state, company, spec["lines"], h["document"])
                pays = sorted(
                    lines_for(state, company, spec["payments"], h["document"]),
                    key=lambda pair: (pair[1]["date"], pair[0]["xid"]),
                )
                controls(h, items, pays, currency, c["cutoff"], rounding)
                for _, line in items:
                    if line["tax_id"]:
                        tid = _positive_id(line["tax_id"])
                        tax = target.records(
                            company,
                            "account.tax",
                            [tid],
                            [
                                "company_id",
                                "amount_type",
                                "amount",
                                "price_include",
                                "include_base_amount",
                                "type_tax_use",
                            ],
                        )[tid]
                        use = "sale" if PAYMENT_DIRECTION[h["kind"]] == "inbound" else "purchase"
                        if (
                            tax["company_id"] != company
                            or tax["amount_type"] != "percent"
                            or tax["price_include"]
                            or tax["include_base_amount"]
                            or tax["type_tax_use"] != use
                            or money(tax["amount"]) != money(line["vat_rate"])
                        ):
                            raise MigrationError(
                                "Target VAT must be the reviewed domestic tax-exclusive percentage for this document"
                            )
                for model, ids in (
                    (
                        "account.journal",
                        {
                            _positive_id(h["journal"]),
                            *[_positive_id(v["journal"]) for _, v in pays],
                        },
                    ),
                    ("res.partner", {_positive_id(h["partner"])}),
                    ("account.account", {_positive_id(v["account"]) for _, v in items}),
                ):
                    target.records(company, model, list(ids), [])
                counts["documents"] += 1
                counts["payments"] += len(pays)
                gross += money(h["total"])
                due += money(h["residual"])
                rid = target.ids(company, "account.move", [staged["xid"]]).get(
                    staged["xid"]
                )
                prev = state.previous(company, staged["xid"])
                if prev and (
                    prev["checksum"] != staged["checksum"]
                    or (prev["target_id"] and prev["target_id"] != rid)
                ):
                    raise MigrationError(
                        "Historical invoice evidence or target identity changed"
                    )
                if not rid:
                    if operation == "dry-run":
                        continue
                    if operation == "reconcile":
                        raise MigrationError("Native historical invoice is missing")
                    rid = _load_doc(target, company, state, staged, h, items)
                doc = _doc_check(target, company, rid, h, items)
                if operation in ("apply", "resume"):
                    for record, source in zip(
                        sorted(
                            target.records(
                                company,
                                "account.move.line",
                                doc["invoice_line_ids"],
                                ["sequence"],
                            ).values(),
                            key=lambda i: i["sequence"],
                        ),
                        items,
                        strict=True,
                    ):
                        state.note(source[0], "verified", record["id"])
                    state.finish_delivery(
                        company,
                        digest(
                            [
                                "native-commercial-document",
                                staged["xid"],
                                staged["checksum"],
                                [r["checksum"] for r, _ in items],
                            ]
                        ),
                    )
                if doc["state"] == "draft" and operation in ("apply", "resume"):
                    token = digest(["post-document", staged["xid"], rid])
                    target.call(
                        company,
                        "account.move",
                        "action_post",
                        {"ids": [rid]},
                        state.delivery(company, token),
                    )
                    doc = _doc_check(target, company, rid, h, items)
                    state.finish_delivery(company, token)
                if doc["state"] != "posted" and (
                    operation != "dry-run" or doc["state"] != "draft"
                ):
                    raise MigrationError("Historical invoice must be posted")
                before = money(h["total"])
                for pr, pay in pays:
                    _payment(target, company, state, operation, rid, h, pr, pay, before)
                    before -= money(pay["amount"])
                if operation != "dry-run":
                    final = target.records(
                        company, "account.move", [rid], ["amount_residual"]
                    )[rid]
                    if money(final["amount_residual"]) != before:
                        raise MigrationError(
                            "Native invoice open balance differs from the frozen source"
                        )
                    if operation in ("apply", "resume"):
                        state.note(staged, "verified", rid)
        counts.update(total=str(gross), open=str(due))
        report[str(company)] = counts
    return report
