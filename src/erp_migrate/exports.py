"""Prepare a portable enterprise cutover from reviewed vendor reporting extracts.

Layouts are explicit projections of frozen exported datasets. A technical name on
a vendor API does not establish that a line or quantity has these semantics.
"""

import csv
import hashlib
import os
import tempfile
from datetime import date
from pathlib import Path

import yaml

from .business import prepare_opening
from .mapping import MigrationError, digest, load_project
from .sources import open_source
from .trade import number, rid, split_obligation

ORDER = (
    "line",
    "company",
    "document",
    "date",
    "state",
    "partner",
    "currency",
    "product",
    "unit",
    "ordered",
    "fulfilled",
    "invoiced",
    "price",
    "discount",
    "taxes",
    "subtotal",
    "total",
    "description",
)
LEDGER = (
    "id",
    "company",
    "date",
    "document",
    "account",
    "partner",
    "open_item",
    "due",
    "currency",
    "debit",
    "credit",
    "amount_currency",
)
STOCK = (
    "id",
    "company",
    "date",
    "product",
    "location",
    "lot",
    "tracking",
    "unit",
    "quantity",
    "value",
)
TABLES = {
    "sales": ORDER,
    "purchases": ORDER,
    "ledger": LEDGER,
    "inventory": STOCK,
    "departments": ("id", "name", "company", "active", "parent_id", "manager_id"),
    "jobs": ("id", "name", "company", "active", "department_id"),
    "employees": (
        "id",
        "name",
        "company",
        "active",
        "work_email",
        "work_phone",
        "department_id",
        "job_id",
        "parent_id",
    ),
}
DIMENSIONS = {
    "partner": "partners",
    "product": "products",
    "currency": "currencies",
    "unit": "units",
    "account": "accounts",
    "location": "locations",
    "lot": "lots",
}
OPTIONAL_VALUES = {
    "partner",
    "open_item",
    "due",
    "lot",
    "taxes",
    "work_email",
    "work_phone",
    "parent_id",
    "manager_id",
    "department_id",
    "job_id",
}
ORDER_HEADER = [
    "id",
    "name",
    "company_id",
    "partner_id",
    "currency_id",
    "state",
    "date_order",
]


def _write(path, columns, rows):
    with path.open("x", encoding="utf-8", newline="") as stream:
        out = csv.DictWriter(stream, columns, lineterminator="\n")
        out.writeheader()
        out.writerows(rows)


def _yaml(path, value):
    path.write_text(yaml.safe_dump(value, sort_keys=False), encoding="utf-8")


def _lookup(company, dim, key):
    if key == "":
        return ""
    lookup = company.get("refs", {}).get(dim, {})
    mapped = {str(k): v for k, v in lookup.items()}
    if str(key) not in mapped:
        # Identifiers such as payroll and partner numbers need not enter a shared job log.
        raise MigrationError(
            f"Missing reviewed {dim} crosswalk for source key {digest(str(key))[:12]}"
        )
    return str(rid(mapped[str(key)]))


def _synthetic_id(company, kind, key):
    # These intermediate positive IDs are only staging keys for the shared trade preparer.
    return str(1 + int(digest([company, kind, key])[:13], 16))


def validate_layout(settings):
    layouts = settings.get("tables", {})
    if set(layouts) != set(TABLES):
        raise MigrationError(f"Export layout requires tables {sorted(TABLES)}")
    for name, columns in TABLES.items():
        names = layouts[name].get("columns", {})
        if set(names) != set(columns) or not all(
            isinstance(v, str) and v for v in names.values()
        ):
            raise MigrationError(f"{name}: map exactly {', '.join(columns)}")
        if not layouts[name].get("path"):
            raise MigrationError(f"{name}: supply an export path")


def _extract(project, config, settings, companies):
    validate_layout(settings)
    layouts = settings["tables"]
    adapter = open_source({"type": "file", "entities": layouts}, project.parent)
    all_company_codes = {str(c["source"]) for c in config["companies"]}
    cross = {str(k): v for k, v in settings.get("crosswalks", {}).items()}
    required_counts = {
        str(k): v for k, v in settings.get("expected_counts", {}).items()
    }
    missing = [
        co
        for co in companies
        if co not in cross or set(required_counts.get(co, {})) != set(TABLES)
    ]
    if missing:
        raise MigrationError(
            "Supply crosswalks and independent expected row counts for all seven extracts per selected company"
        )
    tables = {t: [] for t in TABLES}
    counts = {co: dict.fromkeys(TABLES, 0) for co in companies}
    for name, columns in TABLES.items():
        names = layouts[name].get("columns", {})
        if set(names) != set(columns) or not all(
            isinstance(v, str) and v for v in names.values()
        ):
            raise MigrationError(f"{name}: map exactly {', '.join(columns)}")
        fields = adapter.discover(name)
        missing = {k: v for k, v in names.items() if v not in fields}
        if missing:
            raise MigrationError(
                f"{name}: missing export fields {missing}; join or rename the reviewed source export"
            )
        seen = set()
        for raw in adapter.rows(name, list(dict.fromkeys(names.values()))):
            row = {
                k: ("" if raw[v] is None else str(raw[v]).strip())
                for k, v in names.items()
            }
            co = row["company"]
            if co not in all_company_codes:
                raise MigrationError(f"{name}: unmapped legal entity")
            if co not in companies:
                continue
            key = (
                (co, row["document"], row["line"])
                if name in ("sales", "purchases")
                else (co, row["id"])
            )
            if key in seen or any(not v for v in key):
                raise MigrationError(f"{name}: duplicate or missing source identity")
            seen.add(key)
            empty = [f for f in columns if not row[f] and f not in OPTIONAL_VALUES]
            if empty:
                raise MigrationError(f"{name}: missing required values in {empty}")
            if "date" in row:
                try:
                    when = date.fromisoformat(row["date"]).isoformat()
                except ValueError:
                    raise MigrationError(
                        f"{name}: supply an ISO business date"
                    ) from None
                if when > str(companies[co]["cutoff"]):
                    raise MigrationError(f"{name}: export includes data after cutoff")
            for f, dim in DIMENSIONS.items():
                if f in row:
                    row[f] = _lookup(cross[co], dim, row[f])
            if name in ("sales", "purchases"):
                if not row["partner"]:
                    raise MigrationError(f"{name}: customer or supplier is required")
                states = layouts[name].get("states", {})
                if row["state"] not in states or states[row["state"]] not in (
                    "draft",
                    "confirmed",
                    "cancel",
                ):
                    raise MigrationError(
                        f"{name}: map the document status to draft, confirmed or cancel"
                    )
                row["state"] = states[row["state"]]
                row["taxes"] = ",".join(
                    _lookup(cross[co], "taxes", t.strip())
                    for t in row["taxes"].split(",")
                    if t.strip()
                )
                amounts = {
                    f: number(row[f], f)
                    for f in (
                        "ordered",
                        "fulfilled",
                        "invoiced",
                        "price",
                        "discount",
                        "subtotal",
                        "total",
                    )
                }
                split_obligation(
                    amounts["ordered"], amounts["fulfilled"], amounts["invoiced"]
                )
                if not 0 <= amounts["discount"] <= 100:
                    raise MigrationError(
                        f"{name}: discount must be a percentage from 0 to 100"
                    )
            if name in ("employees", "jobs", "departments"):
                booleans = {
                    str(k).lower(): v
                    for k, v in layouts[name]
                    .get("active_values", {"true": True, "false": False})
                    .items()
                }
                if type(booleans.get(row["active"].lower())) is not bool:
                    raise MigrationError(
                        f"{name}: unmapped employment or archive status"
                    )
                row["active"] = str(booleans[row["active"].lower()]).lower()
            counts[co][name] += 1
            row["company"] = str(companies[co]["target"])
            tables[name].append(row)
    for co, table in counts.items():
        for name, actual in table.items():
            expected = required_counts[co][name]
            if type(expected) is not int or expected < 0 or expected != actual:
                raise MigrationError(
                    f"{name}: expected {expected!r} rows for mapped company, extracted {actual}"
                )
    return tables, counts, cross


def _trade_tables(stage, tables):
    entities = {}
    orders = []
    evidence = []
    for name, kind in (("sales", "sale"), ("purchases", "purchase")):
        heads = {}
        lines = []
        fulfil = "qty_delivered" if kind == "sale" else "qty_received"
        ordered = "product_uom_qty" if kind == "sale" else "product_qty"
        line_cols = [
            "id",
            "order_id",
            "name",
            "product_id",
            "product_uom_id",
            "price_unit",
            "discount",
            "tax_ids",
            "qty_invoiced",
            "price_subtotal",
            "price_total",
            ordered,
            fulfil,
        ]
        ids = set()
        for r in tables[name]:
            co, doc, line = r["company"], r["document"], r["line"]
            hid = _synthetic_id(co, kind, doc)
            lid = _synthetic_id(co, kind, [doc, line])
            if lid in ids:
                raise MigrationError(f"{name}: intermediate line key collision")
            ids.add(lid)
            state = kind if r["state"] == "confirmed" else r["state"]
            header = dict(
                zip(
                    ORDER_HEADER,
                    (hid, doc, co, r["partner"], r["currency"], state, r["date"]),
                    strict=True,
                )
            )
            if heads.setdefault(hid, header) != header:
                raise MigrationError(
                    f"{name}: inconsistent order header or key collision"
                )
            lines.append(
                dict(
                    zip(
                        line_cols,
                        (
                            lid,
                            hid,
                            r["description"],
                            r["product"],
                            r["unit"],
                            r["price"],
                            r["discount"],
                            r["taxes"],
                            r["invoiced"],
                            r["subtotal"],
                            r["total"],
                            r["ordered"],
                            r["fulfilled"],
                        ),
                        strict=True,
                    )
                )
            )
            evidence.append(
                {
                    "company": co,
                    "kind": kind,
                    "document": doc,
                    "line": line,
                    "header_id": hid,
                    "line_id": lid,
                }
            )
            if r["state"] != "cancel":
                orders.append(
                    {
                        "id": kind + "-" + lid,
                        "company": co,
                        "date": r["date"],
                        "kind": kind,
                        "document": doc,
                        "product": r["product"],
                        "partner": r["partner"],
                        "currency": r["currency"],
                        "unit": r["unit"],
                        "ordered": r["ordered"],
                        "fulfilled": r["fulfilled"],
                        "invoiced": r["invoiced"],
                        "unit_price": r["price"],
                    }
                )
        for entity, cols, values in (
            (kind + ".order", ORDER_HEADER, heads.values()),
            (kind + ".order.line", line_cols, lines),
        ):
            path = stage / (entity + ".csv")
            _write(path, cols, values)
            entities[entity] = {"path": path.name}
    _write(
        stage / "order_identities.csv",
        ["company", "kind", "document", "line", "header_id", "line_id"],
        evidence,
    )
    _write(
        stage / "orders.csv",
        [
            "id",
            "company",
            "date",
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
        orders,
    )
    return entities


def _prepare(stage, conf, settings, companies, tables, cross, counts):
    canonical_companies = [
        {**c, "source": str(c["target"])} for c in companies.values()
    ]
    common = {
        "version": 1,
        "source_id": conf["source_id"],
        "target": conf["target"],
        "companies": canonical_companies,
    }
    trade_entities = _trade_tables(stage, tables)
    trade_companies = {}
    for key, c in companies.items():
        crosswalk = cross[key]
        trade_companies[str(c["target"])] = {
            **crosswalk.get("trade", {}),
            "refs": {
                dim: {str(rid(v)): rid(v) for v in entries.values()}
                for dim, entries in crosswalk.get("refs", {}).items()
            },
        }
        rid(trade_companies[str(c["target"])].get("warehouse"))
    _yaml(
        stage / "trade.yaml",
        {
            **common,
            "source": {"type": "file", "entities": trade_entities},
            "trade": {
                "snapshot_as_of": settings["snapshot_as_of"],
                "output": "trade-ready",
                "companies": trade_companies,
            },
        },
    )
    for name, cols in (("ledger", LEDGER), ("inventory", STOCK)):
        _write(stage / (name + ".csv"), cols, tables[name])
    opening = prepare_opening(
        {
            **common,
            "opening_inputs": {
                "stock": "inventory.csv",
                "ledger": "ledger.csv",
                "orders": "orders.csv",
                "output": "opening-data",
            },
        },
        stage,
    )
    root = Path(opening["directory"])
    entities = {
        t: {"path": str((root / (t + ".csv")).relative_to(stage))}
        for t in ("opening_stock", "opening_entries", "opening_lines")
    }
    hr_tables = {}
    for table, entity in (
        ("departments", "hr.department"),
        ("jobs", "hr.job"),
        ("employees", "hr.employee"),
    ):
        cols = ["company_id" if f == "company" else f for f in TABLES[table]]
        path = stage / (table + ".csv")
        _write(
            path,
            cols,
            [
                {("company_id" if k == "company" else k): v for k, v in row.items()}
                for row in tables[table]
            ],
        )
        hr_tables[entity] = {"path": path.name}
    # Opening journal selection is an explicit per-company crosswalk. Mapping the
    # normalized company column avoids relying on the target's current default journal.
    journals = {
        str(c["target"]): rid(cross[key]["journal"]) for key, c in companies.items()
    }
    value_accounts = {}
    for key, c in companies.items():
        values = cross[key].get("inventory_accounts", [])
        if not isinstance(values, list):
            raise MigrationError(
                "inventory_accounts requires a list of source inventory GL accounts"
            )
        accounts = [int(_lookup(cross[key], "accounts", v)) for v in values]
        value_accounts[str(c["target"])] = accounts
        stock_value = sum(
            number(r["value"], "value")
            for r in tables["inventory"]
            if r["company"] == str(c["target"])
        )
        balance = sum(
            number(r["debit"], "debit") - number(r["credit"], "credit")
            for r in tables["ledger"]
            if r["company"] == str(c["target"]) and int(r["account"]) in accounts
        )
        if stock_value != balance:
            raise MigrationError(
                "Source stock value differs from opening inventory GL control accounts"
            )
    acceptance = {
        c["target"]: {
            t: {"count": counts[key][t]} for t in ("departments", "jobs", "employees")
        }
        for key, c in companies.items()
    }
    # Each project can be rehearsed, applied and audited independently on the same cutover.
    _yaml(
        stage / "operations.yaml",
        {
            **common,
            "extends": ["builtin:opening-journal", "builtin:opening-stock"],
            "source": {"type": "file", "entities": entities},
            "opening_stock": {"value_accounts": value_accounts},
            "entities": {
                "opening_entries": {
                    "fields": {"journal_id/.id": {"source": "company", "map": journals}}
                }
            },
        },
    )
    _yaml(
        stage / "directory.yaml",
        {
            **common,
            "extends": "builtin:odoo-employees",
            "source": {"type": "file", "entities": hr_tables},
            "acceptance": {"companies": acceptance},
        },
    )


def prepare(project, company=None):
    project = Path(project).resolve()
    config = load_project(project)
    settings = config.get("enterprise_exports", {})
    if settings.get("family") not in ("sap-s4hana", "oracle-fusion", "dynamics-fo"):
        raise MigrationError("Select a supported enterprise export layout")
    if not config.get("source_id") or not config.get("target"):
        raise MigrationError("A stable source_id and target are required")
    companies = {
        str(c["source"]): c
        for c in config.get("companies", [])
        if company is None or c["target"] == company
    }
    if (
        not companies
        or len({c["target"] for c in companies.values()}) != len(companies)
        or any(
            c["mode"] != "opening"
            or str(c["cutoff"]) != str(settings.get("snapshot_as_of"))
            for c in companies.values()
        )
    ):
        raise MigrationError(
            "Use distinct mapped companies in opening mode with one verified snapshot date"
        )
    tables, counts, cross = _extract(project, config, settings, companies)
    parent = (
        project.parent / settings.get("output", ".migration-tools/enterprise")
    ).resolve()
    parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    with tempfile.TemporaryDirectory(dir=parent) as temporary:
        stage = Path(temporary) / "bundle"
        stage.mkdir(mode=0o700)
        _prepare(stage, config, settings, companies, tables, cross, counts)
        checksums = {
            str(p.relative_to(stage)): hashlib.sha256(p.read_bytes()).hexdigest()
            for p in sorted(stage.rglob("*"))
            if p.is_file()
        }
        final = parent / digest(checksums)
        try:
            os.rename(stage, final)
        except OSError:
            if not final.is_dir() or any(
                not (final / name).is_file()
                or hashlib.sha256((final / name).read_bytes()).hexdigest() != checksum
                for name, checksum in checksums.items()
            ):
                raise MigrationError(
                    "Existing enterprise bundle differs from the staged file checksums"
                ) from None
    return {
        "version": 1,
        "ok": True,
        "operation": "prepare-enterprise",
        "family": settings["family"],
        "input_counts": counts,
        "directory": str(final),
        "projects": {
            n: str(final / f"{n}.yaml") for n in ("operations", "trade", "directory")
        },
        "sha256": checksums,
    }
