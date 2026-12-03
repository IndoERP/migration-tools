"""Replay reviewed physical stock history through completed, traceable transfers."""

import json
from collections import defaultdict
from datetime import datetime
from decimal import Decimal

from . import stock_dates
from .business_stock import _unvalued
from .mapping import MigrationError, digest, external_id, relation_id
from .stock_dates import read_batches
from .target import matches
from .trade import number, rid


def _values(state, company, alias):
    return [
        json.loads(row["payload"])
        for batch in state.batches(company, alias, 250)
        for row in batch
    ]


def _read_input(conf, state, target, company, config):
    entries = _values(state, company, conf["events"])
    controls = {}
    for v in _values(state, company, conf["controls"]):
        key = (
            rid(v["product"]),
            rid(v["location"]),
            rid(v["lot"]) if str(v["lot"]) not in ("", "0", "False", "None") else 0,
        )
        if key in controls:
            raise MigrationError("Duplicate physical inventory control")
        controls[key] = number(v["opening"], "opening"), number(v["closing"], "closing")
    for v in entries:
        stock_dates.effective(v["date"])
        for dim in ("unit", "product", "from", "to", "operation"):
            v[dim] = rid(v[dim])
        v["lot"] = (
            rid(v["lot"]) if str(v["lot"]) not in ("", "0", "False", "None") else 0
        )
        v["seq"] = rid(v["sequence"])
        v["qty"] = number(v["quantity"], "stock quantity")
        if v["qty"] <= 0 or v["kind"] not in (
            "receipt",
            "shipment",
            "return",
            "internal",
        ):
            raise MigrationError(
                "Physical replay needs a positive quantity and a supported movement kind"
            )
    locations = read_batches(
        target,
        company,
        "stock.location",
        [v[k] for v in entries for k in ("from", "to")],
        ["usage", "company_id"],
    )
    products = read_batches(
        target,
        company,
        "product.product",
        [v["product"] for v in entries],
        ["uom_id", "tracking", "is_storable"],
    )
    lots = read_batches(
        target,
        company,
        "stock.lot",
        [v["lot"] for v in entries if v["lot"]],
        ["product_id", "company_id"],
    )
    ops = read_batches(
        target,
        company,
        "stock.picking.type",
        [v["operation"] for v in entries],
        ["code", "company_id"],
    )
    # Preflight the entire chronological event stream before its first write.
    events, move_owners, source_moves, order_by_seq = {}, {}, {}, {}
    balance = {k: pair[0] for k, pair in controls.items()}
    returned = defaultdict(Decimal)
    supplied = defaultdict(Decimal)
    for v in sorted(entries, key=lambda x: (x["seq"], str(x["line"]))):
        transfer, move, lot, product = v["transfer"], v["move"], v["lot"], v["product"]
        if (
            not transfer
            or not move
            or not v["line"]
            or move_owners.setdefault(move, transfer) != transfer
            or order_by_seq.setdefault(v["seq"], transfer) != transfer
        ):
            raise MigrationError("Duplicate or ambiguous physical event identities")
        item = products[product]
        if not item.get("is_storable") or relation_id(item["uom_id"]) != v["unit"]:
            raise MigrationError("Use a storable target product and its inventory unit")
        if (
            (item["tracking"] != "none") != bool(lot)
            or lot
            and (
                relation_id(lots[lot]["product_id"]) != product
                or relation_id(lots[lot]["company_id"]) not in (False, None, company)
            )
        ):
            raise MigrationError("Stock tracking or lot ownership differs from source")
        if item["tracking"] == "serial" and v["qty"] != 1:
            raise MigrationError("A serial move line must have quantity one")
        if v["from"] == v["to"] or any(
            relation_id(locations[v[k]]["company_id"]) not in (False, None, company)
            for k in ("from", "to")
        ):
            raise MigrationError("Invalid source or destination location for company")
        usages = locations[v["from"]]["usage"], locations[v["to"]]["usage"]
        expected = {
            "receipt": ("supplier", "internal"),
            "shipment": ("internal", "customer"),
            "internal": ("internal", "internal"),
        }
        if v["kind"] in expected and usages != expected[v["kind"]]:
            raise MigrationError("Physical movement kind disagrees with location usage")
        operation = ops[v["operation"]]
        if relation_id(operation["company_id"]) != company:
            raise MigrationError("Stock operation belongs to another company")
        code = {
            "receipt": "incoming",
            "shipment": "outgoing",
            "internal": "internal",
        }.get(v["kind"])
        if code and operation["code"] != code:
            raise MigrationError("Use the operation type for this movement direction")
        header = (
            v["seq"],
            v["kind"],
            v["date"],
            v["operation"],
            v["from"],
            v["to"],
            v["return_transfer"],
        )
        event = events.setdefault(
            transfer, {"head": header, "moves": {}, "impact": defaultdict(Decimal)}
        )
        if event["head"] != header:
            raise MigrationError(
                "Transfer lines disagree on date, company, route or sequence"
            )
        movekey = (product, v["unit"], v["from"], v["to"], v["return_move"])
        lines = event["moves"].setdefault(move, [])
        if move in source_moves and source_moves[move] != movekey:
            raise MigrationError(
                "Move lines disagree on product, unit, route or return origin"
            )
        if v["kind"] == "return":
            origin = v["return_move"]
            if (
                not origin
                or move_owners.get(origin) != v["return_transfer"]
                or origin not in source_moves
                or events[v["return_transfer"]]["head"][0] >= v["seq"]
                or source_moves[origin][:4] != (product, v["unit"], v["to"], v["from"])
            ):
                raise MigrationError("Return must reverse an earlier source move")
            returned[origin, lot] += v["qty"]
            if returned[origin, lot] > supplied[origin, lot]:
                raise MigrationError(
                    "Return exceeds the original quantity for this lot"
                )
        elif v["return_transfer"] or v["return_move"]:
            raise MigrationError("Declare a reversal as a return")
        supplied[move, lot] += v["qty"]
        source_moves[move] = movekey
        lines.append(v)
        for dim, sign in (("from", -1), ("to", 1)):
            if locations[v[dim]]["usage"] == "internal":
                k = (product, v[dim], lot)
                if k not in balance:
                    raise MigrationError(
                        "Provide opening and closing stock controls for each internal dimension"
                    )
                delta = sign * v["qty"]
                event["impact"][k] += delta
                balance[k] += delta
                if balance[k] < 0:
                    raise MigrationError(
                        "Source physical history would produce negative stock"
                    )
    last_day = last_instant = None
    for event in events.values():
        stamp = stock_dates.effective(event["head"][2])
        day = stamp.date() if isinstance(stamp, datetime) else stamp
        if (
            last_day is not None
            and day < last_day
            or (
                isinstance(stamp, datetime)
                and last_instant is not None
                and stamp < last_instant
            )
        ):
            raise MigrationError(
                "Physical event sequence contradicts source effective dates"
            )
        last_day = day
        if isinstance(stamp, datetime):
            last_instant = stamp
    if any(balance[k] != value[1] for k, value in controls.items()):
        raise MigrationError(
            "Source movement totals disagree with independent closing stock"
        )
    return events, controls


def _quant(target, company, key):
    product, location, lot = key
    rows = target.call(
        company,
        "stock.quant",
        "search_read",
        {
            "domain": [
                ["company_id", "=", company],
                ["product_id", "=", product],
                ["location_id", "=", location],
                ["lot_id", "=", lot or False],
                ["package_id", "=", False],
                ["owner_id", "=", False],
            ],
            "fields": ["quantity"],
            "limit": 2,
        },
    )
    if len(rows) > 1:
        raise MigrationError("Ambiguous stock quant dimensions")
    return Decimal(str(rows[0]["quantity"])) if rows else Decimal(0)


def _token(state, c, action, *parts):
    return state.delivery(c, digest(["native-physical-stock", action, *parts]))


def _load_one(target, c, state, model, xid, vals, allow_create):
    ids = target.ids(c, model, [xid])
    if xid in ids:
        fields = [k.partition("/")[0] for k in vals]
        native = target.records(c, model, [ids[xid]], fields)[ids[xid]]
        if matches(native, vals, target.fields(c, model), {}):
            raise MigrationError(f"Existing physical replay record differs on {model}")
        return ids[xid]
    if not allow_create:
        raise MigrationError(f"Missing physical replay record on {model}")
    return target.load(
        c,
        model,
        list(vals),
        [[xid, *vals.values()]],
        _token(state, c, "load", model, xid, vals),
    )[0][0]


def _saved_return(state, c, ref):
    table = state.conn.execute(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name='physical_return'"
    ).fetchone()
    row = (
        state.conn.execute(
            "SELECT target FROM physical_return WHERE namespace=? AND company=? AND xid=?",
            (state.namespace, c, ref),
        ).fetchone()
        if table
        else None
    )
    return int(row[0]) if row else None


def _return(target, c, state, key, original, write):
    saved = _saved_return(state, c, key)
    if saved:
        return saved
    if not write:
        raise MigrationError("Missing saved native return identity")
    result = target.call(
        c,
        "stock.picking",
        "action_return",
        {"ids": [original]},
        _token(state, c, "return", key, original),
    )
    if not isinstance(result, dict) or type(result.get("res_id")) is not int:
        raise MigrationError("Return action did not identify its generated transfer")
    state.conn.execute(
        "CREATE TABLE IF NOT EXISTS physical_return(namespace TEXT,company INTEGER,xid TEXT,target INTEGER,PRIMARY KEY(namespace,company,xid))"
    )
    state.conn.execute(
        "INSERT INTO physical_return VALUES(?,?,?,?)",
        (state.namespace, c, key, result["res_id"]),
    )
    return result["res_id"]


def execute(operation, config, companies, target, state):
    conf = config.get("native_stock")
    if not conf:
        return {}
    if conf.get("valuation") != "physical-only" or any(
        config["entities"].get(conf.get(k), {}).get("disposition") != "archive"
        for k in ("events", "controls")
    ):
        raise MigrationError(
            "Native physical replay requires archived source evidence, independent quantity controls and physical-only valuation"
        )
    result = {}
    for comp in companies:
        if comp["mode"] != "native":
            continue
        c = comp["target"]
        _unvalued(target, c)
        events, controls = _read_input(conf, state, target, c, config)

        def xid(kind, key, source_company=comp["source"]):
            return external_id(
                config["source_id"], source_company, "native_physical_" + kind, [key]
            )

        picks, completed = {}, set()
        expected = {k: v[0] for k, v in controls.items()}
        incomplete = False
        for name, event in events.items():
            key = xid("transfer", name)
            is_return = event["head"][1] == "return"
            pid = (
                _saved_return(state, c, key)
                if is_return
                else target.ids(c, "stock.picking", [key]).get(key)
            )
            if pid:
                picks[name] = pid
                status = target.records(c, "stock.picking", [pid], ["state"])[pid][
                    "state"
                ]
                if status == "cancel":
                    raise MigrationError("A target replay transfer was canceled")
                if status == "done":
                    if incomplete:
                        raise MigrationError(
                            "Completed physical events are out of sequence"
                        )
                    completed.add(name)
                    for k, delta in event["impact"].items():
                        expected[k] += delta
            if name not in completed:
                incomplete = True
        if len(set(picks.values())) != len(picks):
            raise MigrationError(
                "Different original transfers resolve to the same target"
            )
        # Refuse the whole pending suffix, before any transfer, reservation or return is staged.
        for name, event in events.items():
            if name not in completed:
                stock_dates.require_pending(event["head"][2])
        valuation = stock_dates.valuation_scopes(target, c) if events else set()
        stock_dates.stock_times(
            target,
            c,
            {picks[name]: events[name]["head"][2] for name in completed},
            valuation,
        )
        if any(_quant(target, c, k) != qty for k, qty in expected.items()):
            raise MigrationError(
                "Target stock differs from the reviewed baseline and completed movement prefix"
            )
        report = {
            "transfers": len(events),
            "already_done": len(completed),
            "validated": 0,
            "returns": 0,
            "dated_completion": "current UTC day only; completed timestamps verified",
            "valuation": "physical-only; no published primary stock posting book",
        }
        if operation == "dry-run":
            for model in ("stock.picking", "stock.move", "stock.move.line"):
                target.rights(c, model)
            result[str(c)] = report
            continue
        may_write = operation in ("apply", "resume")
        known_moves = {}
        for name, event in events.items():
            _, kind, date, op, src, dst, reverse = event["head"]
            key = xid("transfer", name)
            write = may_write and name not in completed
            if kind == "return":
                pid = _return(target, c, state, key, picks[reverse], write)
            else:
                vals = {
                    "company_id/.id": str(c),
                    "picking_type_id/.id": str(op),
                    "location_id/.id": str(src),
                    "location_dest_id/.id": str(dst),
                    "origin": name,
                    "scheduled_date": str(date)[:10] + " 00:00:00",
                }
                pid = _load_one(target, c, state, "stock.picking", key, vals, write)
            picks[name] = pid
            attrs = target.records(
                c,
                "stock.picking",
                [pid],
                [
                    "return_id",
                    "move_ids",
                    "location_id",
                    "location_dest_id",
                    "picking_type_id",
                ],
            )[pid]
            if (
                relation_id(attrs["location_id"]),
                relation_id(attrs["location_dest_id"]),
                relation_id(attrs["picking_type_id"]),
            ) != (src, dst, op):
                raise MigrationError(
                    "Generated picking route or operation differs from physical history"
                )
            if kind == "return" and relation_id(attrs["return_id"]) != picks[reverse]:
                raise MigrationError("Generated return lost its original picking link")
            generated = {}
            if kind == "return":
                report["returns"] += 1
                for mid, r in read_batches(
                    target,
                    c,
                    "stock.move",
                    attrs["move_ids"],
                    ["origin_returned_move_id", "product_uom_qty"],
                ).items():
                    generated[relation_id(r["origin_returned_move_id"])] = (
                        mid,
                        Decimal(str(r["product_uom_qty"])),
                    )
            for move, lines in event["moves"].items():
                v = lines[0]
                qty = sum(line["qty"] for line in lines)
                if kind == "return":
                    original = known_moves[v["return_move"]]
                    if original not in generated:
                        raise MigrationError(
                            "Return action omitted the original move link"
                        )
                    mid, demand = generated[original]
                    if demand != qty:
                        if demand != 0 or not write:
                            raise MigrationError("Return demand differs from source")
                        target.call(
                            c,
                            "stock.move",
                            "write",
                            {"ids": [mid], "vals": {"product_uom_qty": str(qty)}},
                            _token(state, c, "return-demand", key, mid, str(qty)),
                        )
                else:
                    vals = {
                        "company_id/.id": str(c),
                        "picking_id/.id": str(pid),
                        "location_id/.id": str(src),
                        "location_dest_id/.id": str(dst),
                        "product_id/.id": str(v["product"]),
                        "uom_id/.id": str(v["unit"]),
                        "product_uom_qty": str(qty),
                    }
                    mid = _load_one(
                        target, c, state, "stock.move", xid("move", move), vals, write
                    )
                known_moves[move] = mid
                for line in lines:
                    vals = {
                        "move_id/.id": str(mid),
                        "picking_id/.id": str(pid),
                        "location_id/.id": str(src),
                        "location_dest_id/.id": str(dst),
                        "product_id/.id": str(v["product"]),
                        "uom_id/.id": str(v["unit"]),
                        "lot_id/.id": str(line["lot"]) if line["lot"] else "",
                        "quantity": str(line["qty"]),
                        "picked": "true",
                    }
                    _load_one(
                        target,
                        c,
                        state,
                        "stock.move.line",
                        xid("line", line["line"]),
                        vals,
                        write,
                    )
            if name not in completed:
                if not write:
                    raise MigrationError("A stock transfer has not been completed")
                stock_dates.require_pending(date)
                target.call(
                    c,
                    "stock.picking",
                    "button_validate",
                    {"ids": [pid]},
                    _token(state, c, "validate", key, pid),
                )
                stock_dates.stock_times(target, c, {pid: date}, valuation)
                report["validated"] += 1
            actual = target.records(
                c,
                "stock.picking",
                [pid],
                ["state", "backorder_ids"]
                if "backorder_ids" in target.fields(c, "stock.picking")
                else ["state"],
            )[pid]
            if actual["state"] != "done" or actual.get("backorder_ids"):
                raise MigrationError(
                    "Native physical transfer did not finish completely"
                )
        for k, (opening, closing) in controls.items():
            if _quant(target, c, k) != closing:
                raise MigrationError(
                    "Target closing stock differs from the source control"
                )
        has_valuation = target.call(
            c,
            "ir.module.module",
            "search_count",
            {"domain": [["name", "=", "valuation"], ["state", "=", "installed"]]},
        )
        distributions = journals = 0
        if has_valuation:
            physical_ids = list(known_moves.values())
            for start in range(0, len(physical_ids), 200):
                domain = [
                    ["company_id", "=", c],
                    ["move_id", "in", physical_ids[start : start + 200]],
                ]
                distributions += target.call(
                    c, "stock.cost.distribution", "search_count", {"domain": domain}
                )
                journals += target.call(
                    c,
                    "stock.cost.distribution",
                    "search_count",
                    {"domain": domain + [["account_move_id", "!=", False]]},
                )
        if journals:
            raise MigrationError(
                "A physical-only source move generated a valuation journal"
            )
        report["cost_distributions"] = distributions
        report["journal_linked_distributions"] = journals
        report["verified_dimensions"] = len(controls)
        result[str(c)] = report
    return result
