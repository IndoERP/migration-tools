"""Restore a staged historical service order without generating new business documents."""

from datetime import datetime
from decimal import Decimal, InvalidOperation
from uuid import uuid4

from .mapping import MigrationError, digest, relation_id

STATES = {
    "sale.order": ("sale", "done"),
    "purchase.order": ("purchase", "done", "draft", "cancel"),
}


def service_order_evidence(
    model,
    header,
    lines,
    product_types,
    *,
    company,
    target_id,
    partner,
    currency,
    external_id,
):
    """Check source ownership, physical history and line coverage before replay."""
    if model not in STATES or header["state"] not in STATES[model]:
        raise MigrationError("Expected a supported historical commercial order")
    sequence = list(header["order_line"])
    by_id = {line["id"]: line for line in lines}
    if (
        len(by_id) != len(lines)
        or len(sequence) != len(set(sequence))
        or set(sequence) != by_id.keys()
    ):
        raise MigrationError(
            "Historical order line coverage is incomplete or ambiguous"
        )
    if header["picking_ids"]:
        raise MigrationError("Historical order has transfers and requires stock replay")
    for line in lines:
        if relation_id(line["order_id"]) != header["id"]:
            raise MigrationError("Historical line belongs to a different order")
        if line["move_ids"]:
            raise MigrationError("Historical line has physical movements")
        if (
            not line["display_type"]
            and product_types.get(relation_id(line["product_id"])) != "service"
        ):
            raise MigrationError(
                "Historical order has an unresolved or physical product"
            )
    try:
        amount = Decimal(str(header["amount_total"]))
    except InvalidOperation:
        raise MigrationError("Invalid source order amount") from None
    if not amount.is_finite():
        raise MigrationError("Invalid source order amount")
    if any(
        type(i) is not int or i <= 0 for i in (company, target_id, partner, currency)
    ):
        raise MigrationError(
            "Verified target company, partner, currency and order IDs are required"
        )
    evidence = {
        "model": model,
        "state": header["state"],
        "order_id": target_id,
        "company_id": company,
        "number": header["name"],
        "partner_id": partner,
        "currency_id": currency,
        "order_date": header["date_order"],
        "line_count": len(lines),
        "amount_total": str(amount),
        "external_id": external_id,
        "source_has_stock_moves": False,
        "digest": digest([model, header, [by_id[key] for key in sequence]]),
    }
    if model == "purchase.order":
        if not header["date_approve"]:
            raise MigrationError("Source purchase approval date is required")
        evidence["approval_date"] = header["date_approve"]
    return evidence


def restore_service_order(target, evidence):
    """Require a stable import identity and read the immutable native receipt back."""
    company, model = evidence["company_id"], evidence["model"]
    key = evidence["external_id"]
    if target.ids(company, model, [key]).get(key) != evidence["order_id"]:
        raise MigrationError(
            "Historical order external ID differs from the staged draft"
        )
    manual = evidence.get("manual_receipts", {})
    capability = target.fields(company, "trade.history.receipt") if manual else {}
    if manual and "manual_received_count" not in capability:
        raise MigrationError("This target cannot restore manual service receipts")
    rid = target.call(
        company,
        "trade.history.receipt",
        "restore_service_order",
        {"evidence": evidence},
        # Each invocation must run the native checks against the current order.
        # The immutable source receipt keeps retries business-idempotent.
        str(uuid4()),
    )
    if type(rid) is not int or rid <= 0:
        raise MigrationError("Invalid historical order receipt")
    fields = {
        "name": key,
        "company_id": company,
        "source_digest": evidence["digest"],
        "source_state": evidence["state"],
        "order_record_id": evidence["order_id"],
        "order_model": model,
    }
    if manual:
        fields["manual_received_count"] = len(manual)
        expected = {int(key): Decimal(value) for key, value in manual.items()}
        if "service_change_ids" in capability:
            changed = target.records(
                company, "trade.history.receipt", [rid], ["service_change_ids"]
            )[rid]
            ids = changed["service_change_ids"]
            if ids:
                advances = target.records(
                    company,
                    "trade.service.receipt.change",
                    ids,
                    ["receipt_id", "line_id", "previous_quantity", "received_quantity"],
                )
                for change_id in sorted(ids):
                    change = advances[change_id]
                    line_id = change["line_id"]
                    if change["receipt_id"] != rid or expected.get(
                        line_id, Decimal(0)
                    ) != Decimal(str(change["previous_quantity"])):
                        raise MigrationError(
                            "Subsequent service receipts disagree with the original quantity"
                        )
                    expected[line_id] = Decimal(str(change["received_quantity"]))
        line_ids = list(expected)
        lines = target.records(
            company,
            "purchase.order.line",
            line_ids,
            ["order_id", "qty_received_method", "qty_received"],
        )
        for line_id in line_ids:
            line = lines[line_id]
            if (
                line["order_id"] != evidence["order_id"]
                or line["qty_received_method"] != "manual"
                or Decimal(str(line["qty_received"])) != expected[line_id]
            ):
                raise MigrationError(
                    "Target service receipt differs from the source quantity"
                )
    row = target.records(company, "trade.history.receipt", [rid], fields)[rid]
    if any(row[field] != value for field, value in fields.items()):
        raise MigrationError("Historical order receipt differs from source evidence")
    return rid


def manual_purchase_receipts(lines, target_line_ids):
    """Return verified source manual service quantities, keyed by their native line IDs."""
    result = {}
    seen = set()
    for row in lines:
        try:
            qty = Decimal(str(row["qty_received"]))
        except (KeyError, InvalidOperation):
            raise MigrationError(
                "Missing or invalid received service quantity"
            ) from None
        if not qty.is_finite() or qty < 0:
            raise MigrationError("Invalid received service quantity")
        if not qty:
            continue
        if row.get("display_type") or row.get("qty_received_method") != "manual":
            raise MigrationError(
                "Physical or unresolved receipts require their own replay"
            )
        try:
            manual = Decimal(str(row["qty_received_manual"]))
        except (KeyError, InvalidOperation):
            raise MigrationError("Source manual receipt quantity is missing") from None
        if not manual.is_finite() or manual != qty:
            raise MigrationError(
                "Source manual receipt quantity differs from received quantity"
            )
        target = target_line_ids.get(row["id"])
        if type(target) is not int or target <= 0 or target in seen:
            raise MigrationError("Manual receipt has no unique verified target line")
        seen.add(target)
        result[str(target)] = str(qty)
    return result


def advance_purchase_service_receipt(
    target,
    previous,
    current,
    *,
    product_type,
    company,
    order_ref,
    line_ref,
    receipt_id,
    previous_digest,
):
    """Advance an already restored manual service line from two immutable source snapshots."""
    for key in (
        "id",
        "order_id",
        "product_id",
        "product_uom",
        "company_id",
        "product_qty",
    ):
        if key not in previous or key not in current:
            raise MigrationError(f"Missing source purchase line dimension: {key}")
        if key in ("order_id", "product_id", "product_uom", "company_id"):
            left, right = relation_id(previous[key]), relation_id(current[key])
        else:
            left, right = previous[key], current[key]
        if not left or left != right:
            raise MigrationError(f"Source purchase line dimension changed: {key}")
    if product_type != "service" or any(
        row.get("display_type")
        or row.get("move_ids") != []
        or row.get("qty_received_method") != "manual"
        for row in (previous, current)
    ):
        raise MigrationError(
            "Expected a service purchase line with no physical receipt"
        )
    try:
        before, after = (
            Decimal(str(row["qty_received_manual"])) for row in (previous, current)
        )
        ordered = Decimal(str(current["product_qty"]))
        if (
            not all(q.is_finite() for q in (before, after, ordered))
            or not Decimal(0) <= before < after <= ordered
        ):
            raise MigrationError(
                "Expected a received quantity increase within the ordered quantity"
            )
        if any(
            Decimal(str(row["qty_received"])) != qty
            for row, qty in ((previous, before), (current, after))
        ):
            raise MigrationError(
                "Confirmed source quantity differs from the manual service receipt"
            )
        if datetime.fromisoformat(previous["write_date"]) >= datetime.fromisoformat(
            current["write_date"]
        ):
            raise MigrationError("Expected a later source service receipt")
    except MigrationError:
        raise
    except (KeyError, InvalidOperation, TypeError, ValueError) as exc:
        raise MigrationError("Missing or invalid source quantity or timestamp") from exc
    prefix = "trade.history.receipt"
    if "service_change_ids" not in target.fields(company, prefix):
        raise MigrationError(
            "Target does not support subsequent manual purchase receipts"
        )
    order_id = target.ids(company, "purchase.order", [order_ref]).get(order_ref)
    line_id = target.ids(company, "purchase.order.line", [line_ref]).get(line_ref)
    if not order_id or not line_id:
        raise MigrationError("Original purchase order or line identity is missing")
    receipt = target.records(
        company,
        prefix,
        [receipt_id],
        ["name", "order_model", "order_record_id", "company_id"],
    )[receipt_id]
    if [
        receipt[k] for k in ("name", "order_model", "order_record_id", "company_id")
    ] != [order_ref, "purchase.order", order_id, company]:
        raise MigrationError(
            "The source order differs from its original import receipt"
        )
    packet = {
        "company_id": company,
        "receipt_id": receipt_id,
        "order_ref": order_ref,
        "line_ref": line_ref,
        "previous_digest": previous_digest,
        "source_digest": digest(["purchase.order.line", previous, current]),
        "source_updated_at": current["write_date"],
        "previous_quantity": str(before),
        "received_quantity": str(after),
    }
    rid = target.call(
        company, prefix, "advance_service_receipt", {"evidence": packet}, str(uuid4())
    )
    wanted = {
        "company_id": company,
        "receipt_id": receipt_id,
        "line_id": line_id,
        "name": packet["source_digest"],
        "previous_digest": previous_digest,
        "source_updated_at": current["write_date"],
    }
    if type(rid) is not int or rid <= 0:
        raise MigrationError("Missing immutable service receipt change")
    record = target.records(
        company,
        "trade.service.receipt.change",
        [rid],
        [*wanted, "previous_quantity", "received_quantity"],
    )[rid]
    if (
        any(record[k] != v for k, v in wanted.items())
        or Decimal(str(record["previous_quantity"])) != before
        or Decimal(str(record["received_quantity"])) != after
    ):
        raise MigrationError(
            "The service receipt change differs from the original evidence"
        )
    return rid


def restore_timesheet_delivery(target, evidence, history_by_key):
    """Verify immutable source-time identities and the native historical delivery receipt."""
    company = evidence["company_id"]
    line = evidence["sale_line_id"]
    alias = evidence["source_sale_line"]
    keys = evidence["source_time_keys"]
    if (
        len(keys) != len(set(keys))
        or set(history_by_key) != set(keys)
        or len(set(history_by_key.values())) != len(keys)
        or any(type(rid) is not int or rid <= 0 for rid in history_by_key.values())
    ):
        raise MigrationError("Original timesheet identity coverage differs")
    if not keys and evidence.get("source_time_count") != 0:
        raise MigrationError("Empty historical delivery requires a verified zero source count")
    if target.ids(company, "sale.order.line", [alias]) != {alias: line}:
        raise MigrationError("Historical sale line import identity differs")
    dimensions = {
        "company_id": company,
        "project_id": evidence["project_id"],
        "source_system": evidence["source_system"],
        "source_sale_line": alias,
    }
    expected_hours = Decimal(evidence["hours"])
    observed_hours = Decimal(0)
    if history_by_key:
        originals = target.records(
            company, "hr.timesheet.history", list(history_by_key.values()),
            [*dimensions, "source_key", "hours"],
        )
        for key, rid in history_by_key.items():
            row = originals[rid]
            if row["source_key"] != key or any(row[k] != v for k, v in dimensions.items()):
                raise MigrationError("Original timesheet dimensions differ")
            observed_hours += Decimal(str(row["hours"]))
    if observed_hours != expected_hours:
        raise MigrationError("Original timesheet hours differ")
    model = "sale.timesheet.history.delivery"
    rid = target.call(company, model, "adopt_source_delivery", {"evidence": evidence}, str(uuid4()))
    if type(rid) is not int or rid <= 0:
        raise MigrationError("Expected a historical delivery receipt")
    expected = {
        **dimensions, "sale_line_id": line, "source_digest": evidence["source_digest"],
    }
    amounts = {"quantity": evidence["delivered"], "invoiced": evidence["invoiced"], "hours": evidence["hours"]}
    result = target.records(
        company, model, [rid], [*expected, *amounts, "history_ids", "invoice_item_ids", "time_invoice_refs"]
    )[rid]
    if (
        any(result[k] != v for k, v in expected.items())
        or any(Decimal(str(result[k])) != Decimal(v) for k, v in amounts.items())
        or sorted(result["history_ids"]) != sorted(history_by_key.values())
        or sorted(result["invoice_item_ids"]) != sorted(evidence["invoice_item_ids"])
        or (result["time_invoice_refs"] or {}) != (evidence.get("time_invoice_refs") or {})
    ):
        raise MigrationError("Historical delivery receipt differs from verified source evidence")
    return rid
