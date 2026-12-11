import pytest

from erp_migrate.mapping import MigrationError
from erp_migrate.service_history import restore_service_order, service_order_evidence


def fixture():
    header = {
        "id": 2,
        "name": "Historical order",
        "date_order": "2020-04-06 18:12:00",
        "state": "done",
        "amount_total": 15,
        "order_line": [5],
        "picking_ids": [],
        "invoice_ids": [12],
    }
    lines = [
        {
            "id": 5,
            "order_id": [2, "Historical order"],
            "product_id": [8, "Service"],
            "display_type": False,
            "move_ids": [],
            "invoice_lines": [50],
        }
    ]
    return header, lines


def evidence(header, lines):
    return service_order_evidence(
        "sale.order",
        header,
        lines,
        {8: "service"},
        company=3,
        target_id=15,
        partner=7,
        currency=4,
        external_id="__import__.test",
    )


@pytest.mark.parametrize(
    "change", ["line", "linked", "physical", "foreign", "duplicate"]
)
def test_missing_and_physical_history_rejected(change):
    header, lines = fixture()
    if change == "line":
        header["order_line"] = []
    if change == "linked":
        header["picking_ids"] = [4]
    if change == "physical":
        lines[0]["move_ids"] = [16]
    if change == "foreign":
        lines[0]["order_id"] = [66, "Other"]
    if change == "duplicate":
        lines.extend(lines.copy())
    with pytest.raises(MigrationError):
        evidence(header, lines)


def test_receipt_must_match_verified_source_and_target():
    data = evidence(*fixture())

    class Target:
        def __init__(self):
            self.rid = 15
            self.http_calls = set()
            self.digest = data["digest"]

        def ids(self, company, model, keys):
            return {keys[0]: self.rid}

        def call(self, company, model, method, body, key):
            assert (
                model == "trade.history.receipt" and method == "restore_service_order"
            )
            assert body["evidence"] == data and key
            assert key not in self.http_calls, "replay must check current order and receipt"
            self.http_calls.add(key)
            return 33

        def records(self, company, model, ids, fields):
            return {
                33: {
                    "name": "__import__.test",
                    "company_id": 3,
                    "source_digest": self.digest,
                    "source_state": "done",
                    "order_record_id": 15,
                    "order_model": "sale.order",
                }
            }

    target = Target()
    assert restore_service_order(target, data) == 33
    assert restore_service_order(target, data) == 33
    target.digest = "wrong"
    with pytest.raises(MigrationError, match="receipt differs"):
        restore_service_order(target, data)
    target.rid = 22
    with pytest.raises(MigrationError, match="external ID differs"):
        restore_service_order(target, data)


def test_manual_service_receipts_require_matching_original_quantity_and_native_line():
    from erp_migrate.service_history import manual_purchase_receipts

    row = {
        "id": 3,
        "qty_received": "0.750",
        "qty_received_manual": "0.75",
        "qty_received_method": "manual",
    }
    zero = {"id": 4, "qty_received": 0}
    assert manual_purchase_receipts([row, zero], {3: 21}) == {"21": "0.750"}
    for override in (
        {"qty_received": -1},
        {"qty_received_manual": 1},
        {"qty_received_method": "stock_moves"},
        {"display_type": "line_note"},
        {"qty_received": "NaN"},
    ):
        with pytest.raises(MigrationError):
            manual_purchase_receipts([{**row, **override}], {3: 21})
    for ids in ({}, {3: True}, {3: 0}):
        with pytest.raises(MigrationError):
            manual_purchase_receipts([row], ids)
    with pytest.raises(MigrationError):
        manual_purchase_receipts([row, {**row, "id": 5}], {3: 21, 5: 21})


@pytest.mark.parametrize("state", ["draft", "cancel"])
def test_reopened_service_purchase_requires_earlier_approval_and_preserves_current_state(
    state,
):
    header, lines = fixture()
    header.update(state=state, date_approve="2020-04-07 10:00:00")

    def purchase():
        return service_order_evidence(
            "purchase.order",
            header,
            lines,
            {8: "service"},
            company=3,
            target_id=15,
            partner=7,
            currency=4,
            external_id="__export__.verified",
        )

    assert purchase()["state"] == state
    assert purchase()["approval_date"] == header["date_approve"]
    header["date_approve"] = False
    with pytest.raises(MigrationError):
        purchase()


def test_service_receipt_adapter_verifies_native_capability_and_each_received_quantity():
    header, lines = fixture()
    header.update(state="purchase", date_approve="2020-01-01 00:00:00")
    data = service_order_evidence(
        "purchase.order",
        header,
        lines,
        {8: "service"},
        company=3,
        target_id=15,
        partner=7,
        currency=4,
        external_id="__import__.verified",
    )
    data["manual_receipts"] = {"21": "0.75"}

    class Target:
        enabled = False
        qty = "0.75"

        def ids(self, company, model, keys):
            return {keys[0]: 15}

        def fields(self, company, model):
            return {"manual_received_count": {}} if self.enabled else {}

        def call(self, company, model, method, body, key):
            return 6

        def records(self, company, model, ids, fields):
            if model == "purchase.order.line":
                return {
                    21: {
                        "order_id": 15,
                        "qty_received_method": "manual",
                        "qty_received": self.qty,
                    }
                }
            return {
                6: {
                    "name": data["external_id"],
                    "company_id": 3,
                    "source_digest": data["digest"],
                    "source_state": "purchase",
                    "order_record_id": 15,
                    "order_model": "purchase.order",
                    "manual_received_count": 1,
                }
            }

    target = Target()
    with pytest.raises(MigrationError, match="cannot restore"):
        restore_service_order(target, data)
    target.enabled = True
    assert restore_service_order(target, data) == 6
    target.qty = "0.5"
    with pytest.raises(MigrationError, match="differs"):
        restore_service_order(target, data)

    class Advanced(Target):
        enabled = True
        qty = "1"

        def fields(self, company, model):
            return {**super().fields(company, model), "service_change_ids": {}}

        def records(self, company, model, ids, fields):
            if model == "trade.service.receipt.change":
                return {
                    9: {
                        "receipt_id": 6,
                        "line_id": 21,
                        "previous_quantity": "0.75",
                        "received_quantity": "1",
                    }
                }
            if fields == ["service_change_ids"]:
                return {6: {"service_change_ids": [9]}}
            return super().records(company, model, ids, fields)

    later = Advanced()
    assert restore_service_order(later, data) == 6
    later.qty = "0.8"
    with pytest.raises(MigrationError, match="differs"):
        restore_service_order(later, data)


@pytest.mark.parametrize("keys", [[], ["time-1", "time-2"]])
def test_historical_time_delivery_compares_immutable_rows_and_receipt(keys):
    from erp_migrate.service_history import restore_timesheet_delivery

    fields = {"company_id": 12, "project_id": 7, "source_system": "legacy", "source_sale_line": "__import__.sale_line"}
    source = {
        **fields, "source_time_keys": keys, "source_time_count": len(keys), "sale_line_id": 5,
        "source_digest": "a" * 64, "hours": str(4 * len(keys)),
        "delivered": str(len(keys) / 2), "invoiced": "1", "invoice_item_ids": [21],
    }
    history = {key: 10 + i for i, key in enumerate(keys)}
    class Target:
        calls = 0
        drift = False

        def ids(self, company, model, aliases):
            return {aliases[0]: 5}

        def call(self, company, model, method, body, key):
            assert model == "sale.timesheet.history.delivery" and body["evidence"] == source
            self.calls += 1
            return 8

        def records(self, company, model, ids, selected):
            if model == "hr.timesheet.history":
                return {v: {**fields, "source_key": k, "hours": "4.0"} for k, v in history.items()}
            return {8: {**fields, "sale_line_id": 5, "source_digest": "a"*64, "quantity": source["delivered"],
                        "hours": source["hours"], "invoiced": "1", "history_ids": list(history.values()),
                        "time_invoice_refs": None, "invoice_item_ids": [] if self.drift else [21]}}

    api = Target()
    assert restore_timesheet_delivery(api, source, history) == 8
    assert restore_timesheet_delivery(api, source, history) == 8
    if keys:
        with pytest.raises(MigrationError, match="identity coverage"):
            restore_timesheet_delivery(api, source, {keys[0]: 10})
        assert api.calls == 2
    api.drift = True
    with pytest.raises(MigrationError, match="receipt differs"):
        restore_timesheet_delivery(api, source, history)


def test_source_service_receipt_requires_same_line_and_later_manual_quantity():
    from erp_migrate.service_history import advance_purchase_service_receipt

    old = {
        "id": 7,
        "order_id": [3, "PO"],
        "product_id": [2, "Service"],
        "product_uom": 1,
        "company_id": 1,
        "product_qty": 1,
        "display_type": False,
        "move_ids": [],
        "qty_received_method": "manual",
        "qty_received": 0.5,
        "qty_received_manual": 0.5,
        "write_date": "2023-02-01 12:00:00",
    }
    new = {
        **old,
        "qty_received": 1,
        "qty_received_manual": 1,
        "write_date": "2023-02-02 12:00:00",
    }
    company, order, line, baseline = 11, 12, 13, 14
    order_ref, line_ref = "__import__.order", "__export__.line"

    class Target:
        def __init__(self):
            self.changes = {}

        def ids(self, c, model, aliases):
            return {aliases[0]: order if model == "purchase.order" else line}

        def fields(self, c, m):
            return {"service_change_ids": {}}

        def call(self, c, m, method, body, key):
            assert method == "advance_service_receipt" and c == company
            e = body["evidence"]
            self.changes.setdefault(
                e["source_digest"],
                {
                    "name": e["source_digest"],
                    "line_id": line,
                    "receipt_id": baseline,
                    **{
                        k: e[k]
                        for k in (
                            "company_id",
                            "previous_digest",
                            "source_updated_at",
                            "previous_quantity",
                            "received_quantity",
                        )
                    },
                },
            )
            return 15

        def records(self, c, model, ids, fields):
            if model == "trade.history.receipt":
                return {
                    baseline: {
                        "name": order_ref,
                        "company_id": company,
                        "order_model": "purchase.order",
                        "order_record_id": order,
                    }
                }
            return {15: next(iter(self.changes.values()))}

    t = Target()

    def apply(row):
        return advance_purchase_service_receipt(
            t,
            old,
            row,
            product_type="service",
            company=company,
            order_ref=order_ref,
            line_ref=line_ref,
            receipt_id=baseline,
            previous_digest="a" * 64,
        )

    for invalid in (
        {"move_ids": [9]},
        {"qty_received_manual": 0.5},
        {"product_uom": 4},
        {"write_date": old["write_date"]},
        {"qty_received": 2, "qty_received_manual": 2},
    ):
        with pytest.raises(MigrationError):
            apply({**new, **invalid})
    assert not t.changes
    assert apply(new) == apply(new) == 15 and len(t.changes) == 1
