import uuid
from dataclasses import replace

import pytest

from erp_migrate.closed_sale_origins import (
    RECEIPT_FIELDS,
    RECEIPT_MODEL,
    ROUTE,
    OriginalDelivery,
    OriginalInvoice,
    OriginalInvoiceItem,
    OriginalMove,
    OriginalSaleLine,
    closed_sale_origins,
    restore_closed_sale_origins,
)
from erp_migrate.mapping import MigrationError, digest

COMPANY = 3
ORDER_ID = 31
PARTNER = 7
CURRENCY = 4
FEB = "__import__.invoice_feb"
MAR = "__import__.invoice_mar"
ALIASES = {
    "sale.order": {"__import__.order": ORDER_ID},
    "sale.order.line": {"__import__.line_a": 41, "__import__.line_b": 42},
    "stock.picking": {"__import__.transfer": 51},
    "stock.move": {"__import__.move_a": 61, "__import__.move_b": 62},
    "account.move": {FEB: 71, MAR: 72},
    "account.move.line": {
        "__import__.item_a1": 81,
        "__import__.item_a2": 82,
        "__import__.item_b": 83,
    },
}


def _order():
    return {
        "state": "done",
        "name": "S00042",
        "date_order": "2026-01-10 09:30:00",
        "amount_total": "300",
    }


def _lines():
    return [
        OriginalSaleLine(
            "__import__.line_a",
            41,
            ordered="4",
            delivered="2",
            invoiced="4",
            moves=(OriginalMove("__import__.move_a", 61, "2"),),
            invoice_items=(
                OriginalInvoiceItem("__import__.item_a1", 81, "2", FEB),
                OriginalInvoiceItem("__import__.item_a2", 82, "2", MAR),
            ),
        ),
        OriginalSaleLine(
            "__import__.line_b",
            42,
            ordered="3",
            delivered="3",
            invoiced="3",
            moves=(OriginalMove("__import__.move_b", 62, "3"),),
            invoice_items=(OriginalInvoiceItem("__import__.item_b", 83, "3", MAR),),
        ),
    ]


def _deliveries():
    return [OriginalDelivery("__import__.transfer", 51, "done")]


def _invoices():
    return [
        OriginalInvoice("__import__.invoice_feb", 71, "posted", "out_invoice", "2026-02-14"),
        OriginalInvoice("__import__.invoice_mar", 72, "posted", "out_invoice", "2026-03-14"),
    ]


def _run(
    *,
    order=None,
    lines=None,
    deliveries=None,
    invoices=None,
    **overrides,
):
    values = dict(
        company=COMPANY,
        target_id=ORDER_ID,
        partner=PARTNER,
        currency=CURRENCY,
        external_id="__import__.order",
    )
    values.update(overrides)
    return closed_sale_origins(
        _order() if order is None else order,
        _lines() if lines is None else lines,
        _deliveries() if deliveries is None else deliveries,
        _invoices() if invoices is None else invoices,
        **values,
    )


def _evidence(**overrides):
    return _run(**overrides)


def test_partial_delivery_is_checked_per_line_without_rounding_across_units():
    short, full = _lines()
    large = "1" + "0" * 28
    full = replace(
        full,
        ordered=large,
        delivered=large,
        invoiced=large,
        moves=(replace(full.moves[0], quantity=large),),
        invoice_items=(replace(full.invoice_items[0], quantity=large),),
    )
    rows = _run(lines=[short, full])["lines"]
    assert [row["delivered"] for row in rows] == ["2", large]


def test_two_lines_partial_delivery_and_two_periods_produce_the_full_evidence():
    evidence = _evidence()
    assert evidence["model"] == "sale.order"
    assert evidence["state"] == "done"
    assert evidence["source_has_stock_moves"] is True
    assert evidence["order_id"] == ORDER_ID
    assert evidence["number"] == "S00042"
    assert evidence["order_date"] == "2026-01-10 09:30:00"
    assert evidence["amount_total"] == "300"
    assert evidence["line_count"] == 2
    assert [line["sale_line_id"] for line in evidence["lines"]] == [41, 42]
    assert [line["delivered"] for line in evidence["lines"]] == ["2", "3"]
    assert [line["invoiced"] for line in evidence["lines"]] == ["4", "3"]
    assert [[m["move_id"] for m in line["moves"]] for line in evidence["lines"]] == [
        [61],
        [62],
    ]
    assert [len(line["invoice_items"]) for line in evidence["lines"]] == [2, 1]
    assert [
        (item["item_id"], item["invoice_external_id"])
        for line in evidence["lines"]
        for item in line["invoice_items"]
    ] == [(81, FEB), (82, MAR), (83, MAR)]
    assert [i["move_id"] for i in evidence["invoices"]] == [71, 72]
    assert [i["invoice_date"] for i in evidence["invoices"]] == [
        "2026-02-14",
        "2026-03-14",
    ]
    assert evidence["transfers"] == [
        {"external_id": "__import__.transfer", "picking_id": 51}
    ]
    assert _evidence()["digest"] == evidence["digest"]


@pytest.mark.parametrize("parent", [None, "", "invoice_feb", "__import__.other"])
def test_each_item_must_name_a_listed_invoice(parent):
    lines = _lines()
    item = replace(lines[1].invoice_items[0], invoice_external_id=parent)
    lines[1] = replace(lines[1], invoice_items=(item,))
    with pytest.raises(MigrationError, match="identify a listed invoice"):
        _run(lines=lines)


def test_an_invoice_without_items_is_rejected():
    lines = _lines()
    feb, mar = lines[0].invoice_items
    lines[0] = replace(lines[0], invoice_items=(replace(feb, invoice_external_id=MAR), mar))
    with pytest.raises(MigrationError, match="must have an attributed item"):
        _run(lines=lines)


def test_swapping_equal_items_between_months_changes_the_digest():
    lines = _lines()
    feb, mar = lines[0].invoice_items
    lines[0] = replace(
        lines[0],
        invoice_items=(replace(feb, invoice_external_id=MAR), replace(mar, invoice_external_id=FEB)),
    )
    assert _run(lines=lines)["digest"] != _evidence()["digest"]


def test_the_digest_is_independent_of_the_order_of_lines_moves_and_invoices():
    lines = _lines()
    lines[0] = OriginalSaleLine(
        "__import__.line_a",
        41,
        "4",
        "2",
        "4",
        lines[0].moves,
        tuple(reversed(lines[0].invoice_items)),
    )
    invoices = list(reversed(_invoices()))
    assert _evidence(lines=list(reversed(lines)), invoices=invoices)["digest"] == (
        _evidence()["digest"]
    )


@pytest.mark.parametrize(
    "change",
    [
        "item_external_id",
        "move_external_id",
        "transfer_id",
        "invoice_date",
        "order_number",
        "order_date",
        "amount_total",
    ],
)
def test_the_digest_binds_every_original_link_and_header_fact(change):
    base = _evidence()["digest"]
    lines, deliveries, invoices = _lines(), _deliveries(), _invoices()
    order = _order()
    if change == "item_external_id":
        lines[0] = OriginalSaleLine(
            "__import__.line_a",
            41,
            "4",
            "2",
            "4",
            lines[0].moves,
            (
                OriginalInvoiceItem("__import__.item_a1", 81, "2", FEB),
                OriginalInvoiceItem("__import__.item_a3", 84, "2", MAR),
            ),
        )
    elif change == "move_external_id":
        lines[0] = OriginalSaleLine(
            "__import__.line_a",
            41,
            "4",
            "2",
            "4",
            (OriginalMove("__import__.move_x", 61, "2"),),
            lines[0].invoice_items,
        )
    elif change == "transfer_id":
        deliveries = [OriginalDelivery("__import__.transfer", 55, "done")]
    elif change == "invoice_date":
        invoices[0] = OriginalInvoice(
            "__import__.invoice_feb", 71, "posted", "out_invoice", "2026-02-15"
        )
    elif change == "order_number":
        order["name"] = "S00043"
    elif change == "order_date":
        order["date_order"] = "2026-01-11 09:30:00"
    elif change == "amount_total":
        order["amount_total"] = "301"
    assert _run(order=order, lines=lines, deliveries=deliveries, invoices=invoices)[
        "digest"
    ] != base


REJECTED = [
    "order_not_done",
    "order_date_bad_format",
    "order_date_not_canonical",
    "order_number_empty",
    "order_amount_nan",
    "order_amount_negative",
    "order_external_unqualified",
    "no_lines",
    "no_delivery",
    "two_deliveries",
    "undone_delivery",
    "one_invoice",
    "same_period_invoices",
    "draft_invoice",
    "refund_invoice",
    "invoice_date_impossible",
    "invoice_date_slashes",
    "invoice_external_unqualified",
    "duplicate_invoice_target",
    "fully_delivered",
    "zero_delivered",
    "over_ordered",
    "item_total",
    "move_total",
    "missing_items",
    "duplicate_item",
    "duplicate_move",
    "duplicate_line_target",
    "line_external_unqualified",
    "move_external_unqualified",
    "bool_item_quantity",
    "float_item_quantity",
    "nan_item_quantity",
    "infinite_item_quantity",
    "negative_item_quantity",
    "zero_item_quantity",
    "bool_company",
    "string_company",
    "zero_company",
    "zero_order",
    "zero_partner",
    "zero_currency",
    "unqualified_order_external_id",
    "order_external_without_import_prefix",
    "order_external_with_dot_in_name",
    "order_external_non_ascii",
    "order_external_too_long",
    "line_external_without_import_prefix",
    "invoice_external_without_import_prefix",
    "two_moves_on_one_line",
    "future_invoice_date",
    "future_order_date",
]


@pytest.mark.parametrize("change", REJECTED)
def test_ambiguous_unsupported_or_tampered_origins_are_rejected(change):
    lines, deliveries, invoices = _lines(), _deliveries(), _invoices()
    order = _order()
    overrides = {}
    if change == "order_not_done":
        order["state"] = "sale"
    elif change == "order_date_bad_format":
        order["date_order"] = "2026-01-10"
    elif change == "order_date_not_canonical":
        order["date_order"] = "2026-1-10 09:30:00"
    elif change == "order_number_empty":
        order["name"] = ""
    elif change == "order_amount_nan":
        order["amount_total"] = "NaN"
    elif change == "order_amount_negative":
        order["amount_total"] = "-1"
    elif change == "order_external_unqualified":
        overrides["external_id"] = "order"
    elif change == "no_lines":
        lines = []
    elif change == "no_delivery":
        deliveries = []
    elif change == "two_deliveries":
        deliveries = [
            OriginalDelivery("__import__.transfer", 51, "done"),
            OriginalDelivery("__import__.transfer_2", 52, "done"),
        ]
    elif change == "undone_delivery":
        deliveries = [OriginalDelivery("__import__.transfer", 51, "assigned")]
    elif change == "one_invoice":
        invoices = invoices[:1]
    elif change == "same_period_invoices":
        invoices[1] = OriginalInvoice(
            "__import__.invoice_mar", 72, "posted", "out_invoice", "2026-02-20"
        )
    elif change == "draft_invoice":
        invoices[0] = OriginalInvoice(
            "__import__.invoice_feb", 71, "draft", "out_invoice", "2026-02-14"
        )
    elif change == "refund_invoice":
        invoices[0] = OriginalInvoice(
            "__import__.invoice_feb", 71, "posted", "out_refund", "2026-02-14"
        )
    elif change == "invoice_date_impossible":
        invoices[0] = OriginalInvoice(
            "__import__.invoice_feb", 71, "posted", "out_invoice", "2026-02-30"
        )
    elif change == "invoice_date_slashes":
        invoices[0] = OriginalInvoice(
            "__import__.invoice_feb", 71, "posted", "out_invoice", "2026/02/14"
        )
    elif change == "invoice_external_unqualified":
        invoices[0] = OriginalInvoice(
            "invoice_feb", 71, "posted", "out_invoice", "2026-02-14"
        )
    elif change == "duplicate_invoice_target":
        invoices[1] = OriginalInvoice(
            "__import__.invoice_mar", 71, "posted", "out_invoice", "2026-03-14"
        )
    elif change == "fully_delivered":
        lines[0] = OriginalSaleLine(
            "__import__.line_a",
            41,
            "4",
            "4",
            "4",
            (OriginalMove("__import__.move_a", 61, "4"),),
            lines[0].invoice_items,
        )
        lines[1] = OriginalSaleLine(
            "__import__.line_b",
            42,
            "3",
            "3",
            "3",
            lines[1].moves,
            lines[1].invoice_items,
        )
    elif change == "zero_delivered":
        lines[0] = OriginalSaleLine(
            "__import__.line_a", 41, "4", "0", "4", (), lines[0].invoice_items
        )
        lines[1] = OriginalSaleLine(
            "__import__.line_b", 42, "3", "0", "3", (), lines[1].invoice_items
        )
    elif change == "over_ordered":
        lines[0] = OriginalSaleLine(
            "__import__.line_a",
            41,
            "4",
            "5",
            "4",
            (OriginalMove("__import__.move_a", 61, "5"),),
            lines[0].invoice_items,
        )
    elif change == "item_total":
        lines[0] = OriginalSaleLine(
            "__import__.line_a", 41, "4", "2", "3", lines[0].moves, lines[0].invoice_items
        )
    elif change == "move_total":
        lines[0] = OriginalSaleLine(
            "__import__.line_a",
            41,
            "4",
            "2",
            "4",
            (OriginalMove("__import__.move_a", 61, "1"),),
            lines[0].invoice_items,
        )
    elif change == "missing_items":
        lines[1] = OriginalSaleLine("__import__.line_b", 42, "3", "3", "3", lines[1].moves, ())
    elif change == "duplicate_item":
        lines[1] = OriginalSaleLine(
            "__import__.line_b",
            42,
            "3",
            "3",
            "3",
            lines[1].moves,
            (OriginalInvoiceItem("__import__.item_a1", 81, "3", FEB),),
        )
    elif change == "duplicate_move":
        lines[1] = OriginalSaleLine(
            "__import__.line_b",
            42,
            "3",
            "3",
            "3",
            (OriginalMove("__import__.move_a", 61, "3"),),
            lines[1].invoice_items,
        )
    elif change == "duplicate_line_target":
        lines[1] = OriginalSaleLine(
            "__import__.line_b",
            41,
            "3",
            "3",
            "3",
            lines[1].moves,
            lines[1].invoice_items,
        )
    elif change == "line_external_unqualified":
        lines[0] = OriginalSaleLine(
            "line_a", 41, "4", "2", "4", lines[0].moves, lines[0].invoice_items
        )
    elif change == "move_external_unqualified":
        lines[0] = OriginalSaleLine(
            "__import__.line_a",
            41,
            "4",
            "2",
            "4",
            (OriginalMove("move_a", 61, "2"),),
            lines[0].invoice_items,
        )
    elif change == "bool_item_quantity":
        lines[1] = OriginalSaleLine(
            "__import__.line_b",
            42,
            "3",
            "3",
            "3",
            lines[1].moves,
            (OriginalInvoiceItem("__import__.item_b", 83, True, MAR),),
        )
    elif change == "float_item_quantity":
        lines[1] = OriginalSaleLine(
            "__import__.line_b",
            42,
            "3",
            "3",
            "3",
            lines[1].moves,
            (OriginalInvoiceItem("__import__.item_b", 83, 3.0, MAR),),
        )
    elif change == "nan_item_quantity":
        lines[1] = OriginalSaleLine(
            "__import__.line_b",
            42,
            "3",
            "3",
            "3",
            lines[1].moves,
            (OriginalInvoiceItem("__import__.item_b", 83, "NaN", MAR),),
        )
    elif change == "infinite_item_quantity":
        lines[1] = OriginalSaleLine(
            "__import__.line_b",
            42,
            "3",
            "3",
            "3",
            lines[1].moves,
            (OriginalInvoiceItem("__import__.item_b", 83, "Infinity", MAR),),
        )
    elif change == "negative_item_quantity":
        lines[1] = OriginalSaleLine(
            "__import__.line_b",
            42,
            "3",
            "3",
            "3",
            lines[1].moves,
            (OriginalInvoiceItem("__import__.item_b", 83, "-3", MAR),),
        )
    elif change == "zero_item_quantity":
        lines[1] = OriginalSaleLine(
            "__import__.line_b",
            42,
            "3",
            "3",
            "3",
            lines[1].moves,
            (OriginalInvoiceItem("__import__.item_b", 83, "0", MAR),),
        )
    elif change == "bool_company":
        overrides["company"] = True
    elif change == "string_company":
        overrides["company"] = "3"
    elif change == "zero_company":
        overrides["company"] = 0
    elif change == "zero_order":
        overrides["target_id"] = 0
    elif change == "zero_partner":
        overrides["partner"] = 0
    elif change == "zero_currency":
        overrides["currency"] = 0
    elif change == "unqualified_order_external_id":
        overrides["external_id"] = "order"
    elif change == "order_external_without_import_prefix":
        overrides["external_id"] = "sample.order"
    elif change == "order_external_with_dot_in_name":
        overrides["external_id"] = "__import__.order.v2"
    elif change == "order_external_non_ascii":
        overrides["external_id"] = "__import__.pesanan_\u00e9"
    elif change == "order_external_too_long":
        overrides["external_id"] = "__import__." + "a" * 240
    elif change == "line_external_without_import_prefix":
        lines[0] = OriginalSaleLine(
            "line_a", 41, "4", "2", "4", lines[0].moves, lines[0].invoice_items
        )
    elif change == "invoice_external_without_import_prefix":
        invoices[0] = OriginalInvoice(
            "invoice_feb", 71, "posted", "out_invoice", "2026-02-14"
        )
    elif change == "two_moves_on_one_line":
        lines[0] = OriginalSaleLine(
            "__import__.line_a",
            41,
            "4",
            "2",
            "4",
            (
                OriginalMove("__import__.move_a", 61, "1"),
                OriginalMove("__import__.move_a2", 63, "1"),
            ),
            lines[0].invoice_items,
        )
    elif change == "future_invoice_date":
        invoices[1] = OriginalInvoice(
            "__import__.invoice_mar", 72, "posted", "out_invoice", "2999-03-14"
        )
    elif change == "future_order_date":
        order["date_order"] = "2999-01-10 09:30:00"
    with pytest.raises(MigrationError):
        _run(
            order=order,
            lines=lines,
            deliveries=deliveries,
            invoices=invoices,
            **overrides,
        )


_UNSET = object()


class SimulatedTarget:
    """A stateful stand-in for the native route, keyed by the verified aliases."""

    def __init__(self):
        self.aliases = {model: dict(names) for model, names in ALIASES.items()}
        self.item_parents = {81: 71, 82: 72, 83: 72}
        self.receipts = {}
        self.stored = {}
        self.calls = []
        self.fields_missing = set()
        self.response = _UNSET
        self.route_error = None
        self.receipt_overrides = {}

    def fields(self, company, model):
        assert company == COMPANY and model == RECEIPT_MODEL
        return {name: {"type": "char"} for name in RECEIPT_FIELDS if name not in self.fields_missing}

    def ids(self, company, model, names):
        assert company == COMPANY
        known = self.aliases.get(model, {})
        return {name: known[name] for name in names if name in known}

    def call(self, company, model, method, body, key=None):
        assert company == COMPANY and model == RECEIPT_MODEL
        self.calls.append((method, body, key))
        if self.route_error is not None:
            raise self.route_error
        assert method == ROUTE
        assert uuid.UUID(key), "each restore attempt must carry a fresh idempotency key"
        evidence = body["evidence"]
        if self.response is not _UNSET:
            return self.response
        existing = self.receipts.get(evidence["digest"])
        if existing is not None:
            return existing
        rid = 900 + len(self.receipts) + 1
        self.receipts[evidence["digest"]] = rid
        self.stored[rid] = {
            "name": evidence["external_id"],
            "company_id": evidence["company_id"],
            "source_digest": evidence["digest"],
            "source_state": evidence["state"],
            "order_record_id": evidence["order_id"],
            "order_model": evidence["model"],
            "invoice_id": False,
        }
        return rid

    def records(self, company, model, ids, fields):
        assert company == COMPANY
        if model == "account.move.line":
            assert fields == ["move_id"]
            return {item: {"move_id": self.item_parents[item]} for item in ids}
        assert model == RECEIPT_MODEL
        rows = {}
        for rid in ids:
            row = dict(self.stored[rid])
            row.update(self.receipt_overrides)
            rows[rid] = {field: row[field] for field in fields}
        return rows


def test_round_trip_restores_once_and_replays_to_the_same_receipt():
    evidence = _evidence()
    target = SimulatedTarget()
    first = restore_closed_sale_origins(target, evidence)
    replay = restore_closed_sale_origins(target, evidence)
    assert first == replay == 901
    assert len(target.receipts) == 1
    assert len(target.calls) == 2
    keys = [key for _, _, key in target.calls]
    assert keys[0] != keys[1]
    assert all(body["evidence"] == evidence for _, body, _ in target.calls)


def test_legacy_evidence_without_item_parents_cannot_be_replayed():
    target = SimulatedTarget()
    evidence = _evidence()
    del evidence["lines"][0]["invoice_items"][0]["invoice_external_id"]
    del evidence["digest"]
    evidence["digest"] = digest(evidence)
    with pytest.raises(MigrationError, match="identify a listed invoice"):
        restore_closed_sale_origins(target, evidence)
    assert target.calls == []


@pytest.mark.parametrize("replay", [False, True])
def test_swapping_the_parents_of_equal_items_stops_before_the_write(replay):
    target = SimulatedTarget()
    evidence = _evidence()
    if replay:
        assert restore_closed_sale_origins(target, evidence) == 901
    target.item_parents.update({81: 72, 82: 71})
    with pytest.raises(MigrationError, match="different original invoice"):
        restore_closed_sale_origins(target, evidence)
    assert len(target.calls) == len(target.receipts) == int(replay)


def test_item_parent_drift_is_detected_on_read_back():
    target = SimulatedTarget()
    original = target.call

    def drifting_call(*args):
        rid = original(*args)
        target.item_parents.update({81: 72, 82: 71})
        return rid

    target.call = drifting_call
    with pytest.raises(MigrationError, match="different original invoice"):
        restore_closed_sale_origins(target, _evidence())
    assert len(target.calls) == 1


def test_a_sealed_receipt_must_match_the_source_evidence():
    evidence = _evidence()
    target = SimulatedTarget()
    restore_closed_sale_origins(target, evidence)
    target.receipt_overrides = {"source_digest": "other"}
    with pytest.raises(MigrationError, match="receipt differs"):
        restore_closed_sale_origins(target, evidence)


@pytest.mark.parametrize(
    "field,value",
    [
        ("name", "__import__.other"),
        ("company_id", 9),
        ("source_state", "sale"),
        ("order_record_id", 99),
        ("order_model", "purchase.order"),
        ("invoice_id", 5),
    ],
)
def test_each_receipt_field_is_compared_to_the_evidence(field, value):
    evidence = _evidence()
    target = SimulatedTarget()
    restore_closed_sale_origins(target, evidence)
    target.receipt_overrides = {field: value}
    with pytest.raises(MigrationError, match="receipt differs"):
        restore_closed_sale_origins(target, evidence)


@pytest.mark.parametrize("response", [0, -1, "7", True, None])
def test_the_native_route_must_return_a_positive_integer_receipt(response):
    target = SimulatedTarget()
    target.response = response
    with pytest.raises(MigrationError, match="Invalid closed sale receipt"):
        restore_closed_sale_origins(target, _evidence())


def test_a_target_without_the_receipt_capability_fails_closed_before_any_write():
    target = SimulatedTarget()
    target.fields_missing = {"source_digest"}
    with pytest.raises(MigrationError, match="cannot verify closed sale receipts"):
        restore_closed_sale_origins(target, _evidence())
    assert target.calls == []


def test_an_unsupported_route_fails_closed_with_the_target_reason():
    target = SimulatedTarget()
    target.route_error = MigrationError("unknown method restore_invoiced_sale")
    with pytest.raises(MigrationError, match="unknown method"):
        restore_closed_sale_origins(target, _evidence())
    assert target.receipts == {}


def test_an_original_identity_that_drifts_before_the_call_is_refused():
    target = SimulatedTarget()
    target.aliases["account.move"]["__import__.invoice_mar"] = 999
    with pytest.raises(MigrationError, match="account.move external ID"):
        restore_closed_sale_origins(target, _evidence())
    assert target.calls == []


def test_an_identity_that_drifts_during_the_call_is_refused_after_it():
    target = SimulatedTarget()
    evidence = _evidence()
    original = target.call

    def drifting_call(company, model, method, body, key=None):
        rid = original(company, model, method, body, key)
        target.aliases["stock.move"]["__import__.move_b"] = 998
        return rid

    target.call = drifting_call
    with pytest.raises(MigrationError, match="stock.move external ID"):
        restore_closed_sale_origins(target, evidence)
    assert len(target.calls) == 1


def test_each_quantity_is_serialized_as_plain_decimal_text():
    # The native route parses plain decimals; exponent notation would be refused.
    evidence = _run(
        lines=[
            OriginalSaleLine(
                "__import__.line_a",
                41,
                "4",
                "0.00000001",
                "4",
                (OriginalMove("__import__.move_a", 61, "0.00000001"),),
                (OriginalInvoiceItem("__import__.item_a1", 81, "4", FEB),),
            ),
            OriginalSaleLine(
                "__import__.line_b",
                42,
                "3",
                "2",
                "3",
                (OriginalMove("__import__.move_b", 62, "2"),),
                (OriginalInvoiceItem("__import__.item_b", 83, "3", MAR),),
            ),
        ]
    )
    first = evidence["lines"][0]
    assert first["ordered"] == "4"
    assert first["delivered"] == "0.00000001"
    assert first["invoiced"] == "4"
    assert first["moves"][0]["quantity"] == "0.00000001"
    assert first["invoice_items"][0]["quantity"] == "4"


def test_tampered_evidence_is_refused_before_any_call():
    target = SimulatedTarget()
    evidence = _evidence()
    evidence["lines"][0]["delivered"] = "3"
    with pytest.raises(MigrationError, match="validated digest"):
        restore_closed_sale_origins(target, evidence)
    assert target.calls == []
