"""Public, read-only projection of the local checkpoint ledger."""

import sqlite3
from collections import Counter
from datetime import UTC, datetime
from pathlib import Path

import yaml

from . import engine, mapping

_SOURCES = {
    "odoo-postgres": "Odoo",
    "odoo-mcp": "Odoo",
    "odoo-rpc": "Odoo",
    "sap": "SAP",
    "oracle": "Oracle",
    "dynamics": "Dynamics",
    "file": "File",
}
_PHASES = {
    "pending",
    "rejected",
    "loaded",
    "verified",
    "archived",
    "variant_linked",
    "counting",
    "counted",
}
# A syntactically valid identifier can still be a private project or customer
# name. Only publish known technical aliases; combine custom ones as "other".
_ENTITIES = frozenset(
    [
        "attachments",
        "catalog",
        "catalog_coverage",
        "contacts",
        "customer",
        "departments",
        "documents",
        "employees",
        "entries",
        "evidence",
        "invoice",
        "invoices",
        "jobs",
        "journal_history",
        "journal_line_history",
        "lines",
        "native_allocations",
        "native_commercial_lines",
        "native_documents",
        "open_purchase_lines",
        "open_purchases",
        "open_sale_lines",
        "open_sales",
        "open_trade_evidence",
        "opening_entries",
        "opening_lines",
        "partner",
        "payments",
        "payroll_categories",
        "payroll_contract_values",
        "payroll_contracts",
        "payroll_details",
        "payroll_refs",
        "payroll_rules",
        "payroll_slips",
        "payroll_structures",
        "physical_controls",
        "physical_events",
        "purchase_confirmed",
        "purchase_confirmed_lines",
        "purchase_draft",
        "purchase_draft_lines",
        "purchase_history",
        "purchase_line_history",
        "relative_units",
        "sale_confirmed",
        "sale_confirmed_lines",
        "sale_draft",
        "sale_draft_lines",
        "sales_history",
        "sales_line_history",
        "stock_detail_history",
        "stock_move_history",
        "stock_opening",
        "supplier",
        "trade_evidence",
        "trade_moves",
        "trade_pickings",
        "transfers",
        "units",
        "variants",
    ]
)


def snapshot(project, company=None):
    """Return only counts, ordinal company labels and the checkpoint binding status."""
    try:
        path = Path(project).resolve()
        config = mapping.load_project(path)
        return _snapshot(path, config, company)
    except (
        OSError,
        sqlite3.Error,
        yaml.YAMLError,
        ValueError,
        KeyError,
        TypeError,
        AttributeError,
    ):
        # Parser and validation diagnostics may contain project text or paths.
        raise mapping.MigrationError(
            "Cannot read the selected migration status"
        ) from None


def _snapshot(path, config, company):
    ordinals = {c["target"]: n for n, c in enumerate(config["companies"], 1)}
    if company is not None and (type(company) is not int or company not in ordinals):
        raise mapping.MigrationError("Unknown company")
    if not ordinals or len(ordinals) != len(config["companies"]):
        raise mapping.MigrationError("Invalid company mapping")

    # The original-files ledger only exposes aggregate phases. Ask for one
    # company at a time there so its receipts retain their correct owner.
    selections = (
        ordinals if "original_files" in config and company is None else [company]
    )
    summaries = []
    counts = Counter()
    for selected in selections:
        brief = engine.run(
            "status", path, company=selected, brief=True, status_rows=True
        )
        if config.get("entities"):
            summaries.append(brief)
            for target, rows in brief["receipts"].items():
                for row in rows:
                    entity, phase = row["entity"], row["phase"]
                    counts[
                        ordinals[int(target)],
                        entity if entity in _ENTITIES else "other",
                        phase if phase in _PHASES else "unknown",
                    ] += row["count"]
        if "original_files" in config:
            files = brief["original_files"] if config.get("entities") else brief
            summaries.append(files)
            for phase, count in files["phases"].items():
                counts[
                    ordinals[selected],
                    "original_files",
                    phase if phase in _PHASES else "unknown",
                ] += count

    # Scope describes the binding only. A bound run can still be interrupted,
    # pending or rejected. Never infer success from totals or a missing plan.
    binding = mapping.checkpoint_binding(config)
    planned = None
    scope = "unknown"
    if binding and all(
        (s["source_snapshot"], s["target_generation"]) == binding for s in summaries
    ):
        scope = "verified"
        if all(type(s["planned"]) is int and s["planned"] >= 0 for s in summaries):
            planned = sum(s["planned"] for s in summaries)
    elif counts or any(s["last_run_at"] for s in summaries):
        scope = "unverified"

    return {
        "version": 1,
        "generated_at": datetime.now(UTC).isoformat(),
        "source": _SOURCES.get(config.get("source", {}).get("type"), "ERP"),
        "scope": scope,
        "planned": planned,
        "rows": [
            {"company": f"Company {n}", "entity": alias, "phase": phase, "count": count}
            for (n, alias, phase), count in sorted(counts.items())
        ],
    }
