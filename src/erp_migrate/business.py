"""Cutover invariants and deterministic preparation from normalized, dated exports."""

import csv
import hashlib
import json
import tempfile
from collections import defaultdict
from datetime import date
from decimal import Decimal, InvalidOperation
from pathlib import Path

from .business_accounting import accounting
from .business_documents import documents
from .business_stock import stock
from .native_connectors import csv_source

# Methods verified in ERPForAll's addons/account/src/moves/post.rs and
# addons/stock/src/done.rs. The postcondition also governs uncertain retries.
__all__ = ["accounting", "documents", "prepare_opening", "stock", "validate"]

ACTIONS = {
    ("sale.order", "action_confirm"): ("state", "draft", "sale"),
    ("purchase.order", "button_confirm"): ("state", "draft", "purchase"),
    ("account.move", "action_post"): ("state", "draft", "posted"),
    ("stock.picking", "button_validate"): ("state", "assigned", "done"),
}
MODES = {"opening", "native"}
ROLES = {
    "master": MODES,
    "draft-document": MODES,
    "evidence": MODES,
    "opening-ledger": {"opening"},
    "opening-stock": {"opening"},
    "open-item": {"opening"},
    "native-ledger": {"native"},
    "native-stock": {"native"},
}


def validate(config):
    """Reject workflows that bypass ERP projections or post the same ownership scope twice."""
    entities = config.get("entities", {})
    cutover = config.get("cutover", {})
    roles = cutover.get("roles", {})
    if cutover.get("frozen_history"):
        dates = config.get("snapshot_dates", {})
        for company in config.get("companies", []):
            if str(dates.get(str(company["source"]))) != str(company["cutoff"]):
                raise ValueError(
                    "Odoo history requires a verified frozen extract for each company cutoff in snapshot_dates"
                )
    for alias in roles:
        if alias not in entities:
            raise ValueError(f"cutover.roles.{alias}: unknown entity")
    document_roles = cutover.get("native_documents")
    if document_roles:
        if (
            set(document_roles) != {"headers", "lines", "payments"}
            or len(set(document_roles.values())) != 3
        ):
            raise ValueError(
                "Native invoice profiles require distinct header, commercial line and payment entities"
            )
        if any(
            entities.get(a, {}).get("disposition") != "archive"
            or entities[a].get("modes") != ["native"]
            for a in document_roles.values()
        ):
            raise ValueError(
                "Native invoice and payment evidence must be native-mode archives"
            )
        for e in entities.values():
            if (
                e.get("model")
                in {"account.move", "account.move.line", "account.payment"}
                and e.get("disposition") != "archive"
                and "native" in e.get("modes", MODES)
            ):
                raise ValueError(
                    "Do not replay source ledger entries alongside native invoices and payments"
                )
    opening_stock = config.get("opening_stock")
    if opening_stock is not None:
        spec = entities.get(opening_stock.get("entity"), {})
        if (
            spec.get("disposition") != "archive"
            or set(spec.get("modes", [])) != {"opening"}
            or opening_stock.get("valuation") != "ledger"
        ):
            raise ValueError(
                "opening_stock needs an opening-only archive entity and valuation: ledger"
            )
    native_effects = {}
    for alias, entity in entities.items():
        role = roles.get(alias)
        model = entity.get("model")
        action = entity.get("native_action")
        modes = set(entity.get("modes", ["opening", "native"]))
        if not modes or modes - MODES:
            raise ValueError(f"{alias}: expected opening and/or native mode")
        if role and (role not in ROLES or not modes <= ROLES[role]):
            raise ValueError(f"{alias}: role {role} conflicts with selected modes")
        archive = entity.get("disposition", "load") == "archive"
        if role == "evidence" and not archive:
            raise ValueError(f"{alias}: evidence requires disposition archive")
        if archive:
            if action:
                raise ValueError(f"{alias}: an archive cannot invoke a workflow")
            continue
        if model == "stock.quant":
            raise ValueError(
                f"{alias}: stock.quant is an engine-owned projection; import a counted transfer"
            )
        if action:
            method = action.get("method")
            expected = ACTIONS.get((model, method))
            actual = (action.get("state_field"), action.get("from"), action.get("to"))
            if not expected or expected != actual:
                raise ValueError(
                    f"{alias}: unsupported workflow or postcondition for {model}.{method}"
                )
        if model in {
            "sale.order",
            "purchase.order",
            "account.move",
            "account.move.line",
            "stock.picking",
            "stock.move",
            "stock.move.line",
            "account.payment",
        } and "state" in entity.get("fields", {}):
            raise ValueError(
                f"{alias}: workflow state must be reached by a verified action"
            )
        if model in {
            "account.payment",
            "stock.valuation.layer",
            "account.partial.reconcile",
        }:
            raise ValueError(
                f"{alias}: native workflow needs a tested reconciliation profile; archive or resolve this gap"
            )
        if action:
            if not role:
                raise ValueError(f"{alias}: declare a cutover role for the workflow")
            for mode in modes:
                effect = (mode, model)
                if effect in native_effects:
                    raise ValueError(
                        f"{alias}: workflow overlaps {native_effects[effect]} for {mode}"
                    )
                native_effects[effect] = alias
    for mode in MODES:
        if (
            (mode, "account.move") in native_effects
            and (mode, "stock.picking") in native_effects
            and cutover.get("valuation") != "ledger"
        ):
            # A validated transfer may itself generate a valuation journal. Replaying a full
            # historical GL alongside that transfer would book the stock value twice.
            raise ValueError(
                f"{mode}: mixed ledger and stock posting needs a reconciled valuation bridge"
            )


def _day(value):
    return date.fromisoformat(str(value))


def _amount(row, key):
    try:
        number = Decimal(row[key])
        if not number.is_finite():
            raise ValueError("non-finite amount")
        return number
    except (InvalidOperation, KeyError, TypeError, ValueError):
        raise ValueError(f"invalid decimal in {key}") from None


def _read(path, required):
    if source := csv_source(path):
        yield from source.rows("csv", required)
        return
    with path.open(encoding="utf-8-sig", newline="") as stream:
        reader = csv.DictReader(stream)
        if not set(required) <= set(reader.fieldnames or []):
            raise ValueError(
                f"{path.name}: missing columns {sorted(set(required) - set(reader.fieldnames or []))}"
            )
        for line, row in enumerate(reader, 2):
            if None in row or any(row.get(k) is None for k in required):
                raise ValueError(f"{path.name}:{line}: invalid CSV row length")
            yield row


def _key(parts):
    return hashlib.sha256(
        json.dumps(parts, ensure_ascii=False, separators=(",", ":")).encode()
    ).hexdigest()


def prepare_opening(config, base: Path, company=None):
    """Publish immutable local CSVs generated from a frozen cutover evidence set."""
    settings = config.get("opening_inputs")
    if not settings:
        raise ValueError(
            "opening_inputs: configure ledger, stock and orders CSVs and an output directory"
        )
    companies = {str(c["source"]): c for c in config["companies"]}
    selected = {
        k: c
        for k, c in companies.items()
        if c["mode"] == "opening" and (company is None or company == c["target"])
    }
    if not selected:
        raise ValueError("no opening-mode company selected")

    def rows(kind, names):
        required = ["id", "company", "date", *names]
        seen = set()
        for row in _read(base / settings[kind], required):
            code, identity = row["company"], row["id"]
            if code not in companies or not identity or (code, identity) in seen:
                raise ValueError(
                    f"{kind}: unknown company, empty key or duplicate record"
                )
            seen.add((code, identity))
            if code in selected and _day(row["date"]) <= _day(selected[code]["cutoff"]):
                yield row

    balances = defaultdict(lambda: [Decimal(0), Decimal(0)])
    documents = defaultdict(Decimal)
    for row in rows(
        "ledger",
        [
            "document",
            "account",
            "partner",
            "open_item",
            "due",
            "currency",
            "debit",
            "credit",
            "amount_currency",
        ],
    ):
        debit, credit = _amount(row, "debit"), _amount(row, "credit")
        if min(debit, credit) < 0 or (debit and credit):
            raise ValueError("ledger: invalid debit/credit pair")
        if not all(row[k] for k in ("document", "account", "currency")):
            raise ValueError("ledger: missing document, account or currency")
        if row["open_item"] and not row["partner"]:
            raise ValueError("ledger: open items require a partner")
        key = tuple(
            row[k]
            for k in ("company", "account", "partner", "open_item", "due", "currency")
        )
        net = debit - credit
        balances[key][0] += net
        balances[key][1] += _amount(row, "amount_currency")
        documents[row["company"], row["document"]] += net
    if any(documents.values()):
        raise ValueError("ledger: source document is unbalanced within its company")

    quantities = defaultdict(lambda: [Decimal(0), Decimal(0)])
    for row in rows(
        "stock", ["product", "location", "lot", "tracking", "unit", "quantity", "value"]
    ):
        if row["tracking"] not in {"none", "lot", "serial"} or not all(
            row[k] for k in ("unit", "product", "location")
        ):
            raise ValueError(
                "stock: provide product, location, unit and valid tracking"
            )
        if row["tracking"] != "none" and not row["lot"]:
            raise ValueError("stock: tracked product requires lot or serial")
        key = tuple(
            row[k]
            for k in ("company", "product", "location", "lot", "tracking", "unit")
        )
        quantities[key][0] += _amount(row, "quantity")
        quantities[key][1] += _amount(row, "value")

    open_orders = []
    headers = {}
    for row in rows(
        "orders",
        [
            "kind",
            "document",
            "product",
            "partner",
            "currency",
            "unit",
            "ordered",
            "fulfilled",
            "invoiced",
            "unit_price",
        ],
    ):
        ordered, fulfilled, invoiced = (
            _amount(row, k) for k in ("ordered", "fulfilled", "invoiced")
        )
        if (
            row["kind"] not in {"sale", "purchase"}
            or min(ordered, fulfilled, invoiced) < 0
            or max(fulfilled, invoiced) > ordered
        ):
            raise ValueError(
                "orders: unsupported return or over-fulfilment; configure a dedicated profile"
            )
        if not all(
            row[k] for k in ("document", "product", "partner", "currency", "unit")
        ):
            raise ValueError(
                "orders: missing document, product, partner, currency or unit"
            )
        if ordered != fulfilled or ordered != invoiced:
            header_key = (row["company"], row["kind"], row["document"])
            header = (
                row["company"],
                row["document"],
                row["partner"],
                row["currency"],
                row["date"] + " 00:00:00",
            )
            if headers.setdefault(header_key, header) != header:
                raise ValueError(
                    "orders: inconsistent partner, currency or date across a document"
                )
            open_orders.append(
                [
                    row[k]
                    for k in (
                        "company",
                        "id",
                        "kind",
                        "document",
                        "product",
                        "partner",
                        "currency",
                        "unit",
                    )
                ]
                + [ordered - fulfilled, ordered - invoiced, _amount(row, "unit_price")]
            )

    tables = {}
    tables["opening_entries"] = (
        ["id", "company", "date", "reference"],
        [
            ["opening", code, str(company_info["cutoff"]), "Migration opening balance"]
            for code, company_info in sorted(selected.items())
            if any(k[0] == code and any(v) for k, v in balances.items())
        ],
    )
    tables["opening_lines"] = (
        [
            "id",
            "entry",
            "company",
            "account",
            "partner",
            "open_item",
            "due",
            "currency",
            "debit",
            "credit",
            "balance",
            "amount_currency",
        ],
        [
            [_key(k), "opening", *k, max(net, 0), max(-net, 0), net, foreign]
            for k, (net, foreign) in sorted(balances.items())
            if net or foreign
        ],
    )
    stock_rows = []
    serial_totals = defaultdict(Decimal)
    for k, (qty, value) in sorted(quantities.items()):
        if qty < 0 or (k[4] == "serial" and qty not in (0, 1)):
            raise ValueError("stock: negative or fractional/multiple serial balance")
        if k[4] == "serial":
            serial_totals[k[0], k[1], k[3]] += qty
        if qty or value:
            stock_rows.append([_key(k), *k, qty, value])
    if any(total > 1 for total in serial_totals.values()):
        raise ValueError("stock: serial has stock in multiple locations")
    tables["opening_stock"] = (
        [
            "id",
            "company",
            "product",
            "location",
            "lot",
            "tracking",
            "unit",
            "quantity",
            "value",
        ],
        stock_rows,
    )
    tables["open_orders"] = (
        [
            "company",
            "id",
            "kind",
            "document",
            "product",
            "partner",
            "currency",
            "unit",
            "to_fulfil",
            "to_invoice",
            "unit_price",
        ],
        sorted(open_orders),
    )

    for kind in ("sale", "purchase"):
        tables[f"open_{kind}_headers"] = (
            ["company", "document", "partner", "currency", "date"],
            [h for k, h in sorted(headers.items()) if k[1] == kind],
        )

    root = base / settings["output"]
    root.mkdir(parents=True, exist_ok=True, mode=0o700)
    with tempfile.TemporaryDirectory(dir=root) as temp:
        stage = Path(temp)
        digest = hashlib.sha256()
        for name, (columns, values) in sorted(tables.items()):
            file = stage / f"{name}.csv"
            with file.open("x", encoding="utf-8", newline="") as stream:
                writer = csv.writer(stream)
                writer.writerow(columns)
                writer.writerows(values)
            digest.update(name.encode())
            digest.update(hashlib.sha256(file.read_bytes()).digest())
        final = root / digest.hexdigest()
        if not final.exists():
            try:
                stage.rename(final)
            except OSError:
                if not final.is_dir():
                    raise
        for name in tables:
            file = final / f"{name}.csv"
            if (stage / file.name).is_file() and (
                stage / file.name
            ).read_bytes() != file.read_bytes():
                raise ValueError(
                    "existing immutable cutover bundle differs from prepared results"
                )
    return {
        "version": 1,
        "ok": True,
        "operation": "prepare-opening",
        "directory": str(final),
        "tables": {name: len(values) for name, (_, values) in tables.items()},
    }
