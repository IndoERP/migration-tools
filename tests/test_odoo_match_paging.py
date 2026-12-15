"""Synthetic read-only MCP scans across the related-ID batch boundary."""

from contextlib import nullcontext

import pytest

from erp_migrate.sources import SourceError
from erp_migrate.sources.odoo_mcp import McpSource

MODEL = "hr.payslip.line"


def source(monkeypatch, search):
    adapter = McpSource(
        {
            "instance": "synthetic",
            "url": "http://localhost",
            "page_size": 1,
            "context": {"allowed_company_ids": [7]},
            "entities": {MODEL: {"domain": [["company_id", "=", 7]]}},
        },
        ".",
    )
    monkeypatch.setattr(adapter, "_connection", lambda: nullcontext(search))
    return adapter


def test_new_related_rows_do_not_enter_a_later_batch(monkeypatch):
    data = [
        {"id": 1, "slip_id": 1, "active": True, "company_id": 7},
        {"id": 4, "slip_id": 3, "active": False, "company_id": 7},
        {"id": 5, "slip_id": 501, "active": True, "company_id": 7},
        {"id": 8, "slip_id": 501, "active": True, "company_id": 9},
    ]

    def search(tool, *, model, context, fields, order, domain, limit):
        assert tool == "odoo_search_read" and model == MODEL
        assert context["allowed_company_ids"] == [7] and not context["active_test"]
        assert ["company_id", "=", 7] in domain
        assert ["active", "in", [True, False]] in domain
        assert limit == 1
        rows = data
        for key, op, value in domain:
            if op == "in":
                if key == "slip_id":
                    assert len(value) <= 500
                rows = [r for r in rows if r[key] in value]
            elif op == "=":
                rows = [r for r in rows if r[key] == value]
            elif op == ">":
                rows = [r for r in rows if r[key] > value]
            else:
                assert op == "<="
                rows = [r for r in rows if r[key] <= value]
        rows = sorted(rows, key=lambda r: r["id"], reverse=order == "id desc")
        return {"records": [{f: r[f] for f in fields} for r in rows[:limit]]}

    adapter = source(monkeypatch, search)
    rows = adapter.rows_matching(MODEL, ["id", "active"], "slip_id", range(1, 502))
    assert next(rows) == {"id": 1, "active": True}
    data.append({"id": 6, "slip_id": 501, "active": True, "company_id": 7})
    assert list(rows) == [{"id": 4, "active": False}, {"id": 5, "active": True}]


def test_matching_rejects_a_batch_above_the_scan_bound(monkeypatch):
    def search(tool, *, order, domain, **kwargs):
        assert tool == "odoo_search_read"
        if any(clause[0] == "slip_id" for clause in domain):
            return {"records": [{"id": 8}]}
        return {"records": [{"id": 3}]}

    adapter = source(monkeypatch, search)
    with pytest.raises(SourceError, match="high-water"):
        list(adapter.rows_matching(MODEL, ["id"], "slip_id", range(1, 502)))


@pytest.mark.parametrize("records", [[{"id": 1}, {"id": 5}], [None]])
def test_ambiguous_high_water_cannot_truncate_a_scan(monkeypatch, records):
    def search(tool, *, order, **kwargs):
        assert tool == "odoo_search_read"
        return {"records": records if order == "id desc" else [{"id": 1}]}

    adapter = source(monkeypatch, search)
    with pytest.raises(SourceError, match="high-water"):
        list(adapter.rows(MODEL, ["id"]))


def test_invalid_page_row_is_a_source_error(monkeypatch):
    def search(tool, *, order, **kwargs):
        assert tool == "odoo_search_read"
        return {"records": [{"id": 1}] if order == "id desc" else [None]}

    with pytest.raises(SourceError, match="record order"):
        list(source(monkeypatch, search).rows(MODEL, ["id"]))


def test_one_batch_needs_only_the_filtered_probe(monkeypatch):
    calls = []

    def search(tool, *, order, domain, **kwargs):
        assert tool == "odoo_search_read"
        assert ["slip_id", "in", list(range(1, 501))] in domain
        calls.append(order)
        return {"records": [{"id": 9}]}

    adapter = source(monkeypatch, search)
    assert list(adapter.rows_matching(MODEL, ["id"], "slip_id", [])) == []
    keys = [*range(1, 501), "500"]
    assert list(adapter.rows_matching(MODEL, ["id"], "slip_id", keys)) == [{"id": 9}]
    assert calls == ["id desc", "id asc"]
