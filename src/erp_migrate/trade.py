"""Prepare Odoo commercial obligations at a frozen cutover, for native SO/PO workflows."""

import csv
import hashlib
import os
import tempfile
from decimal import Decimal, InvalidOperation
from pathlib import Path

import yaml

from .mapping import MigrationError, load_project, relation_id
from .sources import open_source
from .target import Target


def number(value, name):
    try:
        value = Decimal(str(value))
    except (InvalidOperation, ValueError):
        raise MigrationError(f"Invalid decimal in {name}") from None
    if not value.is_finite():
        raise MigrationError(f"Invalid decimal in {name}")
    return value


def rid(value):
    value = relation_id(value)
    if (
        isinstance(value, bool)
        or not str(value).isascii()
        or not str(value).isdigit()
        or int(value) < 1
    ):
        raise MigrationError("Expected a positive record ID in trade dimensions")
    return int(value)


def _ref(company, kind, value):
    source_id = str(rid(value))
    lookup = company.get("refs", {}).get(kind, {})
    target_id = lookup.get(source_id, lookup.get(int(source_id)))
    if target_id is None:
        raise MigrationError(f"Missing {kind} crosswalk for source ID {source_id}")
    return rid(target_id)


def split_obligation(ordered, fulfilled, invoiced):
    """Quantities of ordinary goods, already-fulfilled billing and already-billed stock."""
    if min(ordered, fulfilled, invoiced) < 0 or max(fulfilled, invoiced) > ordered:
        raise MigrationError(
            "Returns, negative quantities and over-fulfilments require a separate reversal"
        )
    physical, financial = ordered - fulfilled, ordered - invoiced
    common = min(physical, financial)
    return common, financial - common, physical - common


def _columns(metadata, fields):
    actual = {}
    for logical, candidates in fields.items():
        name = next((k for k in candidates.split("|") if k in metadata), None)
        if name is None:
            raise MigrationError(f"Source trade field needs one of {candidates}")
        actual[logical] = name
    return actual


def _rows(source, model, fields):
    columns = _columns(source.discover(model), fields)
    for row in source.rows(model, list(dict.fromkeys(columns.values()))):
        yield {logical: row[technical] for logical, technical in columns.items()}


HEADER = {
    "id": "id",
    "name": "name",
    "company": "company_id",
    "partner": "partner_id",
    "currency": "currency_id",
    "state": "state",
    "date": "date_order",
}
COMMON_LINE = {
    "id": "id",
    "order": "order_id",
    "name": "name",
    "product": "product_id",
    "unit": "product_uom_id|product_uom|uom_id",
    "price": "price_unit",
    "discount": "discount",
    "tax": "tax_id|taxes_id|tax_ids",
    "billed": "qty_invoiced",
    "subtotal": "price_subtotal",
    "total": "price_total",
}
HEADER_COLS = [
    "id",
    "company",
    "reference",
    "partner",
    "currency",
    "warehouse",
    "pricelist",
]
LINE_COLS = [
    "id",
    "company",
    "order",
    "name",
    "product",
    "unit",
    "quantity",
    "price",
    "discount",
    "taxes",
]
PICK_COLS = ["id", "company", "reference", "partner", "type", "from", "to"]
MOVE_COLS = [
    "id",
    "company",
    "picking",
    "product",
    "unit",
    "quantity",
    "from",
    "to",
    "reference",
]
EVIDENCE_COLS = [
    "id",
    "company",
    "kind",
    "source_order",
    "source_line",
    "reference",
    "source_state",
    "date",
    "currency",
    "product",
    "unit",
    "price",
    "discount",
    "ordered",
    "fulfilled",
    "billed",
    "goods",
    "billing_only",
    "stock_only",
    "source_subtotal",
    "source_total",
]


def _tax_ids(raw):
    if raw in (None, False, ""):
        return []
    if isinstance(raw, str):
        return [rid(i) for i in raw.split(",") if i.strip()]
    if isinstance(raw, list):
        return [rid(i) for i in raw]
    return [rid(raw)]


def _register_routes(company, kind, target, target_company):
    route = company.get("routes", {}).get(kind, {})
    if not all(route.get(k) for k in ("type", "from", "to")):
        raise MigrationError(
            f"Set trade.routes.{kind} for already-billed physical obligations"
        )
    picking_type = target.records(
        target_company,
        "stock.picking.type",
        [rid(route["type"])],
        ["code", "warehouse_id"],
    )
    info = picking_type[rid(route["type"])]
    expected = "outgoing" if kind == "sale" else "incoming"
    if info["code"] != expected or relation_id(info["warehouse_id"]) != rid(
        company["warehouse"]
    ):
        raise MigrationError(f"Incorrect stock operation type for {kind} cutover")
    for field, usage in (
        ("from", "internal" if kind == "sale" else "supplier"),
        ("to", "customer" if kind == "sale" else "internal"),
    ):
        loc = rid(route[field])
        if (
            target.records(target_company, "stock.location", [loc], ["usage"])[loc][
                "usage"
            ]
            != usage
        ):
            raise MigrationError(f"Incorrect {kind} location usage for {field}")
    return {k: rid(route[k]) for k in ("type", "from", "to")}


def _service(company, kind, unit, target, target_company):
    product = rid(company.get("billing_services", {}).get(kind, {}).get(str(unit)))
    field, expected = (
        ("invoice_policy", "order")
        if kind == "sale"
        else ("purchase_method", "purchase")
    )
    data = target.records(
        target_company, "product.product", [product], ["type", "uom_id", field]
    )[product]
    if (
        data["type"] != "service"
        or relation_id(data["uom_id"]) != unit
        or data[field] != expected
    ):
        raise MigrationError(
            f"{kind} billing service must have the source UoM and bill on ordered quantity"
        )
    return product


def _tables():
    tables = {
        "trade_evidence": (EVIDENCE_COLS, []),
        "trade_pickings": (PICK_COLS, []),
        "trade_moves": (MOVE_COLS, []),
    }
    for kind in ("sale", "purchase"):
        for state in ("draft", "confirmed"):
            tables[f"{kind}_{state}"] = (HEADER_COLS, [])
            tables[f"{kind}_{state}_lines"] = (LINE_COLS, [])
    return tables


def _fill(tables, source, target, c, settings):
    source_company, target_company = str(c["source"]), c["target"]
    cutoff = str(c["cutoff"])
    if str(settings.get("snapshot_as_of")) != cutoff:
        raise MigrationError(
            "Freeze all source trade quantities as of the company's cutoff date"
        )
    cs = settings["companies"].get(
        source_company, settings["companies"].get(int(source_company))
    )
    if not cs:
        raise MigrationError(
            f"Missing trade crosswalks for source company {source_company}"
        )
    company_currency = relation_id(
        target.records(
            target_company, "res.company", [target_company], ["currency_id"]
        )[target_company]["currency_id"]
    )
    wh = rid(cs["warehouse"])
    if (
        relation_id(
            target.records(target_company, "stock.warehouse", [wh], ["company_id"])[wh][
                "company_id"
            ]
        )
        != target_company
    ):
        raise MigrationError("Trade warehouse belongs to another target company")
    for kind in ("sale", "purchase"):
        docs = {}
        for h in _rows(source, kind + ".order", HEADER):
            if str(rid(h["company"])) != source_company or str(h["date"])[:10] > cutoff:
                continue
            if h["state"] == "cancel":
                continue
            state = (
                "draft"
                if h["state"] in ("draft", "sent")
                else "confirmed"
                if h["state"]
                in (("sale", "done") if kind == "sale" else ("purchase", "done"))
                else None
            )
            if not state:
                raise MigrationError(
                    f"Resolve unsupported {kind} approval state {h['state']!r}"
                )
            currency = _ref(cs, "currencies", h["currency"])
            pricelist = ""
            if kind == "sale" and currency != company_currency:
                pricelist = rid(cs.get("pricelists", {}).get(str(currency)))
                if (
                    relation_id(
                        target.records(
                            target_company,
                            "product.pricelist",
                            [pricelist],
                            ["currency_id"],
                        )[pricelist]["currency_id"]
                    )
                    != currency
                ):
                    raise MigrationError("Sales pricelist currency mismatch")
            doc = rid(h["id"])
            if doc in docs:
                raise MigrationError("Duplicate Odoo order ID")
            docs[doc] = (
                h,
                state,
                {
                    "id": doc,
                    "company": source_company,
                    "reference": h["name"],
                    "partner": _ref(cs, "partners", h["partner"]),
                    "currency": currency,
                    "warehouse": wh,
                    "pricelist": pricelist,
                },
            )
        fields = {
            **COMMON_LINE,
            "ordered": "product_uom_qty" if kind == "sale" else "product_qty",
            "fulfilled": "qty_delivered" if kind == "sale" else "qty_received",
        }
        model = kind + ".order.line"
        if "display_type" in source.discover(model):
            fields["display_type"] = "display_type"
        used, picks, line_ids = set(), set(), set()
        for line in _rows(source, model, fields):
            doc = rid(line["order"])
            if doc not in docs or line.get("display_type") in (
                "line_note",
                "line_section",
                "line_subsection",
            ):
                continue
            h, state, header = docs[doc]
            lid = rid(line["id"])
            if lid in line_ids:
                raise MigrationError("Duplicate Odoo commercial line ID")
            line_ids.add(lid)
            ordered, fulfilled, billed, price, discount = [
                number(line[k], k)
                for k in ("ordered", "fulfilled", "billed", "price", "discount")
            ]
            if not 0 <= discount <= 100:
                raise MigrationError("Unsupported trade discount")
            common, extra_bill, extra_stock = split_obligation(
                ordered, fulfilled, billed
            )
            product, unit = (
                _ref(cs, "products", line["product"]),
                _ref(cs, "units", line["unit"]),
            )
            taxes = ",".join(str(_ref(cs, "taxes", i)) for i in _tax_ids(line["tax"]))
            evidence = dict(
                zip(
                    EVIDENCE_COLS,
                    [
                        f"{kind}-{lid}",
                        source_company,
                        kind,
                        doc,
                        lid,
                        h["name"],
                        h["state"],
                        h["date"],
                        header["currency"],
                        product,
                        unit,
                        price,
                        discount,
                        ordered,
                        fulfilled,
                        billed,
                        common,
                        extra_bill,
                        extra_stock,
                        number(line["subtotal"], "price_subtotal"),
                        number(line["total"], "price_total"),
                    ],
                    strict=True,
                )
            )
            tables["trade_evidence"][1].append(evidence)
            if not (common or extra_bill or extra_stock):
                continue
            used.add(doc)
            base = {
                "company": source_company,
                "order": doc,
                "name": line["name"] or h["name"],
                "unit": unit,
                "price": price,
                "discount": discount,
                "taxes": taxes,
            }
            for tag, qty in (("goods", common), ("billing", extra_bill)):
                if qty:
                    mapped_product = (
                        product
                        if tag == "goods"
                        else _service(cs, kind, unit, target, target_company)
                    )
                    tables[f"{kind}_{state}_lines"][1].append(
                        {
                            **base,
                            "id": f"{lid}-{tag}",
                            "product": mapped_product,
                            "quantity": qty,
                        }
                    )
            if extra_stock:
                route = _register_routes(cs, kind, target, target_company)
                pk = f"{kind}-{doc}"
                if pk not in picks:
                    tables["trade_pickings"][1].append(
                        {
                            "id": pk,
                            "company": source_company,
                            "reference": h["name"],
                            "partner": header["partner"],
                            **route,
                        }
                    )
                    picks.add(pk)
                tables["trade_moves"][1].append(
                    {
                        "id": f"{kind}-{lid}",
                        "company": source_company,
                        "picking": pk,
                        "product": product,
                        "unit": unit,
                        "quantity": extra_stock,
                        "from": route["from"],
                        "to": route["to"],
                        "reference": h["name"],
                    }
                )
        for doc in sorted(used):
            _, state, header = docs[doc]
            tables[f"{kind}_{state}"][1].append(header)


def prepare(project, company=None):
    path = Path(project).resolve()
    conf = load_project(path)
    settings = conf.get("trade", {})
    companies = [
        c
        for c in conf.get("companies", [])
        if company is None or c["target"] == company
    ]
    if not companies or not all(c["mode"] == "opening" for c in companies):
        raise MigrationError(
            "Prepare residual trade obligations for opening-mode companies"
        )
    source = open_source(conf["source"], path.parent)
    target = Target(conf["target"])
    tables = _tables()
    for c in companies:
        preflight(c["target"], target)
        scoped = (
            source.for_company(c["source"])
            if hasattr(source, "for_company")
            else source
        )
        _fill(tables, scoped, target, c, settings)
    output = (path.parent / settings.get("output", ".migration-tools/trade")).resolve()
    output.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    with tempfile.TemporaryDirectory(dir=output.parent) as temp:
        stage = Path(temp) / "bundle"
        stage.mkdir(mode=0o700)
        for name, (cols, rows) in tables.items():
            with (stage / f"{name}.csv").open(
                "w", encoding="utf-8", newline=""
            ) as stream:
                writer = csv.DictWriter(stream, fieldnames=cols, lineterminator="\n")
                writer.writeheader()
                writer.writerows(
                    sorted(rows, key=lambda r: (str(r["company"]), str(r["id"])))
                )
        spec = {
            "version": 1,
            "extends": "builtin:trade-operations",
            "source_id": conf["source_id"],
            "source": {
                "type": "file",
                "entities": {n: {"path": f"{n}.csv"} for n in tables},
            },
            "target": conf["target"],
            "companies": companies,
        }
        (stage / "migration.yaml").write_text(yaml.safe_dump(spec, sort_keys=False))
        digests = {
            p.name: hashlib.sha256(p.read_bytes()).hexdigest() for p in stage.iterdir()
        }
        if output.exists():
            if any(
                not (output / k).is_file()
                or hashlib.sha256((output / k).read_bytes()).hexdigest() != v
                for k, v in digests.items()
            ):
                raise MigrationError(
                    "Prepared trade input differs from the existing frozen bundle"
                )
        else:
            os.rename(stage, output)
    return {
        "version": 1,
        "operation": "prepare-trade",
        "ok": True,
        "project": str(output / "migration.yaml"),
        "sha256": digests,
        "rows": {name: len(rows) for name, (_, rows) in tables.items()},
    }


def preflight(company, target):
    settings = target.call(
        company,
        "ir.config.setting",
        "erp_read_values",
        {"scope": {"kind": "global"}, "keys": ["sale.automatic_invoice"]},
    )
    values = {entry["key"]: entry["value"] for entry in settings["values"]}
    if values.get("sale.automatic_invoice") is not False:
        raise MigrationError(
            "Disable automatic sales invoices during residual order confirmation"
        )


def audit(config, companies, target, state):
    """Compare frozen source obligations with actual order totals and generated stock demand."""
    import json
    from collections import defaultdict

    from .mapping import external_id

    results = {}
    for c in companies:
        company = c["target"]
        evidence = []
        for batch in state.batches(company, "trade_evidence", 200):
            evidence.extend(json.loads(row["payload"]) for row in batch)
        report = {
            "orders": 0,
            "source_lines": len(evidence),
            "commercial_lines": 0,
            "separate_stock_moves": 0,
            "amounts_by_currency": {},
        }
        currencies = {int(r["currency"]) for r in evidence}
        rounding = {
            k: Decimal(str(v["rounding"]))
            for k, v in target.records(
                company, "res.currency", currencies, ["rounding"]
            ).items()
        }
        prods = {int(r["product"]) for r in evidence}
        types = {
            k: v["type"]
            for k, v in target.records(
                company, "product.product", prods, ["type"]
            ).items()
        }
        orders = defaultdict(list)
        for row in evidence:
            if any(Decimal(row[k]) for k in ("goods", "billing_only", "stock_only")):
                orders[row["kind"], row["source_order"]].append(row)
        for (kind, doc), lines in orders.items():
            first = lines[0]
            is_draft = first["source_state"] in ("draft", "sent")
            alias = kind + ("_draft" if is_draft else "_confirmed")
            xid = external_id(config["source_id"], c["source"], alias, [doc])
            ids = target.ids(company, kind + ".order", [xid])
            if xid not in ids:
                raise MigrationError(f"Missing native {kind} order for {xid}")
            attrs = [
                "currency_id",
                "amount_untaxed",
                "amount_total",
                "state",
                "invoice_count",
                "order_line",
                "direct_delivery_id" if kind == "sale" else "direct_receipt_id",
                "delivery_count" if kind == "sale" else "receipt_count",
            ]
            order = target.records(company, kind + ".order", [ids[xid]], attrs)[
                ids[xid]
            ]
            currency = int(first["currency"])
            if relation_id(order["currency_id"]) != currency:
                raise MigrationError(f"Trade order {xid} has a different currency")
            expected_state = (
                "draft" if is_draft else ("sale" if kind == "sale" else "purchase")
            )
            if order["state"] != expected_state or order["invoice_count"]:
                raise MigrationError(
                    f"Trade order {xid} changed state or generated an unexpected invoice"
                )
            expected_untaxed, expected_total = Decimal(0), Decimal(0)
            expected_goods = defaultdict(Decimal)
            line_count = 0
            for row in lines:
                ordered = Decimal(row["ordered"])
                goods, bill, stock = (
                    Decimal(row[k]) for k in ("goods", "billing_only", "stock_only")
                )
                if goods + stock != ordered - Decimal(
                    row["fulfilled"]
                ) or goods + bill != ordered - Decimal(row["billed"]):
                    raise MigrationError(
                        "Frozen trade obligations disagree with source counters"
                    )
                line_count += int(bool(goods)) + int(bool(bill))
                if goods and types[int(row["product"])] != "service":
                    expected_goods[int(row["product"]), int(row["unit"])] += goods
                expected_untaxed += (
                    Decimal(row["source_subtotal"]) * (goods + bill) / ordered
                )
                expected_total += (
                    Decimal(row["source_total"]) * (goods + bill) / ordered
                )
                if stock:
                    sid = external_id(
                        config["source_id"],
                        c["source"],
                        "trade_moves",
                        [f"{kind}-{row['source_line']}"],
                    )
                    mids = target.ids(company, "stock.move", [sid])
                    if sid not in mids:
                        raise MigrationError(
                            "The prepaid physical obligation has no stock move"
                        )
                    move = target.records(
                        company,
                        "stock.move",
                        [mids[sid]],
                        ["state", "product_uom_qty", "product_id", "picking_id"],
                    )[mids[sid]]
                    if (
                        move["state"] in ("done", "cancel")
                        or Decimal(str(move["product_uom_qty"])) != stock
                        or relation_id(move["product_id"]) != int(row["product"])
                    ):
                        raise MigrationError(
                            "The prepaid physical obligation differs from its stock move"
                        )
                    report["separate_stock_moves"] += 1
            # Source per-line amounts are already rounded; prorating and then rounding a
            # residual line can differ by a single minimum currency unit per component.
            tolerance = rounding[currency] * max(1, line_count)
            if any(
                abs(Decimal(str(order[k])) - n) > tolerance
                for k, n in (
                    ("amount_untaxed", expected_untaxed),
                    ("amount_total", expected_total),
                )
            ):
                raise MigrationError(
                    f"{kind} order {xid} differs from prorated source amounts"
                )
            if len(order["order_line"]) != line_count:
                raise MigrationError(
                    "Extra or missing commercial lines on a residual order"
                )
            fulfil = "qty_delivered" if kind == "sale" else "qty_received"
            commercial = target.records(
                company,
                kind + ".order.line",
                order["order_line"],
                [fulfil, "qty_invoiced"],
            )
            if any(
                Decimal(str(v[fulfil] or 0)) or Decimal(str(v["qty_invoiced"] or 0))
                for v in commercial.values()
            ):
                raise MigrationError(
                    "A migrated residual order already contains historical fulfilment or billing"
                )
            if expected_goods and not is_draft:
                picking_id = relation_id(
                    order[
                        "direct_delivery_id" if kind == "sale" else "direct_receipt_id"
                    ]
                )
                if not picking_id:
                    raise MigrationError(
                        "No generated delivery/receipt for the confirmed physical order"
                    )
                picking = target.records(
                    company, "stock.picking", [picking_id], ["move_ids"]
                )[picking_id]
                move_ids = picking["move_ids"]
                moves = target.records(
                    company,
                    "stock.move",
                    move_ids,
                    ["product_id", "uom_id", "product_uom_qty", "state"],
                )
                actual = defaultdict(Decimal)
                for move in moves.values():
                    if move["state"] in ("cancel", "done"):
                        raise MigrationError(
                            "Confirmed open order already has completed or cancelled stock demand"
                        )
                    actual[
                        relation_id(move["product_id"]), relation_id(move["uom_id"])
                    ] += Decimal(str(move["product_uom_qty"]))
                if actual != expected_goods:
                    raise MigrationError(
                        "Generated delivery/receipt demand differs from unfulfilled order quantities"
                    )
            elif is_draft and order[attrs[-1]]:
                raise MigrationError(
                    "A draft quotation or RFQ unexpectedly generated stock operations"
                )
            report["orders"] += 1
            report["commercial_lines"] += line_count
            key = f"{kind}/{currency}"
            report["amounts_by_currency"][key] = str(
                Decimal(report["amounts_by_currency"].get(key, "0"))
                + Decimal(str(order["amount_total"]))
            )
        results[str(company)] = report
    return results
