"""Opening inventory through ERPForAll's counted-quantity wizard."""

import json
from decimal import Decimal

from .mapping import MigrationError, digest

WIZARD = "stock.inventory.adjustment.new"


def _unvalued(target, company):
    installed = target.call(
        company,
        "ir.module.module",
        "search_count",
        {"domain": [["name", "=", "valuation"], ["state", "=", "installed"]]},
    )
    if type(installed) is not int:
        raise MigrationError("Could not establish target valuation status")
    if installed:
        books = target.call(
            company,
            "stock.posting.book",
            "search_count",
            {
                "domain": [
                    ["company_id", "=", company],
                    ["purpose", "=", "primary"],
                    ["published", "=", True],
                ]
            },
        )
        if type(books) is not int or books:
            raise MigrationError(
                "Company has a published primary stock book; reconcile its generated journals before replaying the ledger"
            )


def _id(value):
    value = value[0] if isinstance(value, list) and len(value) == 2 else value
    if not value:
        return None
    if isinstance(value, bool) or not str(value).isdigit() or int(value) <= 0:
        raise MigrationError(
            "Opening stock requires reviewed positive target dimension IDs"
        )
    return int(value)


def _dimensions(target, company, row):
    product, location, unit = (_id(row[k]) for k in ("product", "location", "unit"))
    lot = _id(row.get("lot"))
    if not all((product, location, unit)):
        raise MigrationError("Opening stock requires product, unit and location")
    checked = target.records(
        company, "product.product", [product], ["uom_id", "tracking"]
    )[product]
    if _id(checked["uom_id"]) != unit or checked["tracking"] != row["tracking"]:
        raise MigrationError("Opening UoM/tracking differs from the target product")
    loc = target.records(
        company, "stock.location", [location], ["company_id", "usage"]
    )[location]
    if _id(loc["company_id"]) not in (None, company) or loc["usage"] != "internal":
        raise MigrationError(
            "Opening stock requires an internal location of the selected company"
        )
    if bool(lot) != (row["tracking"] != "none"):
        raise MigrationError(
            "Opening stock lot/serial dimension does not match tracking"
        )
    if lot:
        values = target.records(
            company, "stock.lot", [lot], ["product_id", "company_id"]
        )[lot]
        if _id(values["product_id"]) != product or _id(values["company_id"]) not in (
            None,
            company,
        ):
            raise MigrationError(
                "Opening lot/serial belongs to another product or company"
            )
    return {
        "company_id": company,
        "product_id": product,
        "location_id": location,
        "lot_id": lot or False,
        "package_id": False,
        "owner_id": False,
    }


def _balance(target, company, dimensions):
    rows = target.call(
        company,
        "stock.quant",
        "search_read",
        {
            "domain": [[k, "=", v] for k, v in dimensions.items()],
            "fields": ["quantity", "reserved_quantity"],
            "limit": 2,
        },
    )
    if len(rows) > 1:
        raise MigrationError("Ambiguous opening stock dimensions")
    if not rows:
        return Decimal(0)
    if Decimal(str(rows[0]["reserved_quantity"])) != 0:
        raise MigrationError("Opening location already has a reservation")
    return Decimal(str(rows[0]["quantity"]))


def _verify_value(state, config, company, stock_value, accounts):
    if not stock_value and not accounts:
        return
    roles = config.get("cutover", {}).get("roles", {})
    if not accounts:
        raise MigrationError(
            "Opening inventory value needs value_accounts for its target company"
        )
    ledger = Decimal(0)
    for alias, role in roles.items():
        if (
            role != "opening-ledger"
            or config["entities"][alias].get("model") != "account.move.line"
        ):
            continue
        for batch in state.batches(company, alias, 200):
            for row in batch:
                values = json.loads(row["payload"])
                if _id(values.get("account_id/.id")) in accounts:
                    ledger += Decimal(str(values["balance"]))
    if ledger != stock_value:
        raise MigrationError(
            "Opening stock value differs from its dedicated opening ledger accounts"
        )


def stock(operation, config, companies, target, state):
    settings = config.get("opening_stock")
    mixed = config.get("cutover", {}).get("valuation") == "ledger"
    trade = config.get("opening_trade")
    catalog = config.get("cutover", {}).get("simple_catalog")
    if not settings and not mixed and not trade and not catalog:
        return {}
    report = {}
    for c in companies:
        company = c["target"]
        if catalog:
            for batch in state.batches(company, catalog, 200):
                for row in batch:
                    if str(json.loads(row["payload"])["variants"]) != "1":
                        raise MigrationError(
                            "Template needs a configurable variant bridge; provide product attributes and variant crosswalk before loading"
                        )
        if trade and c["mode"] == "opening":
            currency = _id(
                target.records(company, "res.company", [company], ["currency_id"])[
                    company
                ]["currency_id"]
            )
            for batch in state.batches(company, trade["evidence"], 100):
                for line in batch:
                    evidence = json.loads(line["payload"])
                    if Decimal(str(evidence["to_invoice"])) != Decimal(
                        str(evidence["to_fulfil"])
                    ):
                        raise MigrationError(
                            "Open trade quantities differ for fulfilment and billing; a separate invoice or credit workflow is required"
                        )
                    if (
                        evidence["kind"] == "sale"
                        and _id(evidence["currency"]) != currency
                    ):
                        raise MigrationError(
                            "Open sale uses another currency; provide a verified pricelist profile"
                        )
        if mixed or (settings and c["mode"] == "opening"):
            _unvalued(target, company)
        if not settings or c["mode"] != "opening":
            continue
        alias = settings["entity"]
        summary = {"matched": 0, "to_count": 0, "counted": 0, "value": "0"}
        stock_value = Decimal(0)
        seen = set()
        serials = set()
        for batch in state.batches(company, alias, 100):
            for staged in batch:
                data = json.loads(staged["payload"])
                dimensions = _dimensions(target, company, data)
                identity = tuple(dimensions.values())
                if identity in seen:
                    raise MigrationError(
                        "Duplicate opening count for the same stock dimensions"
                    )
                seen.add(identity)
                amount = Decimal(str(data["quantity"]))
                value = Decimal(str(data["value"]))
                if not amount.is_finite() or not value.is_finite() or amount < 0:
                    raise MigrationError("Invalid opening count/value")
                if data["tracking"] == "serial" and amount:
                    serial = (dimensions["product_id"], dimensions["lot_id"])
                    if amount != 1 or serial in serials:
                        raise MigrationError(
                            "A serial must identify one unit in one location"
                        )
                    serials.add(serial)
                stock_value += value
                current = _balance(target, company, dimensions)
                checkpoint = state.previous(company, staged["xid"])
                if checkpoint and checkpoint["checksum"] != staged["checksum"]:
                    raise MigrationError(
                        "Opening evidence changed after the count started"
                    )
                if current == amount and (checkpoint or amount == 0):
                    summary["matched"] += 1
                    if operation in ("apply", "resume"):
                        state.note(staged, "counted")
                    continue
                if current or (checkpoint and checkpoint["phase"] == "counted"):
                    raise MigrationError(
                        "Opening stock conflicts with existing target balance"
                    )
                if operation == "reconcile":
                    raise MigrationError(
                        "Target stock differs from the frozen opening count"
                    )
                summary["to_count"] += 1
                if operation == "dry-run":
                    continue
                state.note(staged, "counting")
                marker = digest(["stock", staged["xid"], staged["checksum"]])
                create_key = state.delivery(company, marker + "/wizard")
                # JSON decimals are accepted as strings by the typed decimal binder.
                vals = {
                    **dimensions,
                    "counted_quantity": str(amount),
                    "note": "Migration " + staged["xid"],
                }
                wizard = target.call(
                    company, WIZARD, "create", {"vals_list": vals}, create_key
                )
                if type(wizard) is not int:
                    raise MigrationError(
                        "Opening inventory wizard did not return an ID"
                    )
                action_key = state.delivery(company, marker + "/apply")
                target.call(
                    company, WIZARD, "action_apply", {"ids": [wizard]}, action_key
                )
                if _balance(target, company, dimensions) != amount:
                    raise MigrationError(
                        "Opening stock did not reach the expected balance"
                    )
                state.note(staged, "counted")
                state.finish_delivery(company, marker + "/wizard")
                state.finish_delivery(company, marker + "/apply")
                summary["counted"] += 1
        accounts = {
            int(i) for i in settings.get("value_accounts", {}).get(str(company), [])
        }
        _verify_value(state, config, company, stock_value, accounts)
        summary["value"] = str(stock_value)
        report[str(company)] = summary
    return report
