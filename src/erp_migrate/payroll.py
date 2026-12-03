"""Private, company-scoped projection of Odoo 16 payroll into frozen ERPForAll history.

The payroll addon may put computed code and customized amounts on otherwise identical rule
codes. Reference source record IDs and fingerprint that code without storing or running it.
This projection only reads the source. The common migration engine owns identity, checks,
authenticated bulk delivery, recovery and reconciliation.
"""

import json
import os
import re
import sqlite3
import tempfile
from collections import Counter, defaultdict
from datetime import date, timedelta
from decimal import Decimal, InvalidOperation
from itertools import groupby
from pathlib import Path

import yaml

from .mapping import MigrationError, canonical, digest, relation_id
from .payroll_id import FIELDS as INDONESIA_FIELDS
from .payroll_id import indonesia_contract

PREFIX = "payroll16."
SOURCE_FIELDS = {
    "hr.employee": ["id", "company_id", "active"],
    "hr.payroll.structure": [
        "id",
        "name",
        "code",
        "active",
        "type_id",
        "schedule_pay",
        "journal_id",
        "rule_ids",
    ],
    "hr.salary.rule": [
        "id",
        "name",
        "code",
        "active",
        "struct_id",
        "sequence",
        "category_id",
        "condition_select",
        "condition_python",
        "condition_range",
        "condition_range_min",
        "condition_range_max",
        "amount_select",
        "amount_fix",
        "amount_percentage",
        "amount_percentage_base",
        "amount_python_compute",
        "quantity",
        "account_debit",
        "account_credit",
    ],
    "hr.contract": [
        "id",
        "active",
        "company_id",
        "employee_id",
        "name",
        "state",
        "date_start",
        "date_end",
        "wage",
        "structure_type_id",
        "wage_type",
        "schedule_pay",
        "resource_calendar_id",
    ],
    "hr.payslip.run": ["id", "name", "company_id", "date_start", "date_end", "state"],
    "account.move": ["id", "company_id", "name", "date", "state", "journal_id", "ref"],
    "hr.payslip": [
        "id",
        "name",
        "number",
        "company_id",
        "employee_id",
        "contract_id",
        "struct_id",
        "payslip_run_id",
        "move_id",
        "state",
        "date_from",
        "date_to",
        "date",
        "net_wage",
        "basic_wage",
        "credit_note",
        "paid",
        "currency_id",
        "line_ids",
        "input_line_ids",
        "worked_days_line_ids",
    ],
    "hr.payslip.line": [
        "id",
        "name",
        "company_id",
        "slip_id",
        "salary_rule_id",
        "contract_id",
        "category_id",
        "code",
        "sequence",
        "amount",
        "quantity",
        "rate",
        "total",
    ],
    "hr.payslip.input": [
        "id",
        "name",
        "payslip_id",
        "contract_id",
        "input_type_id",
        "code",
        "sequence",
        "amount",
    ],
    "hr.payslip.worked_days": [
        "id",
        "name",
        "payslip_id",
        "contract_id",
        "work_entry_type_id",
        "code",
        "sequence",
        "amount",
        "number_of_days",
        "number_of_hours",
        "is_paid",
    ],
}
OPTIONAL_FIELDS = {
    "hr.payroll.structure": ["company_id"],
    "hr.salary.rule": ["company_id"],
    "hr.contract": [
        "bpjs",
        "jht",
        "jkk",
        "jkm",
        "x_wage_bpjs",
        "x_tax_computation",
        "x_competence_allowance",
        "x_position_allowance",
        "x_end_of_contract_allowance",
        "x_project_allowance_manhour_rate",
    ],
    "hr.payslip.run": ["thr", "bonus", "exclude_thr_to_tax", "exclude_bonus_to_tax"],
    "hr.payslip": ["bruto_amount", "pph21_amount"],
}
TAX_FIELDS = (
    "taxable_gross",
    "tax_withheld",
    "pension_deduction",
    "job_expense",
    "religious_deduction",
)
COLUMNS = {
    "live_categories": ["id", "company_id", "code", "name"],
    "live_contract_values": ["id", "company_id", "contract", "code", "amount"],
    "live_structures": ["id", "company_id", "name"],
    "live_rules": [
        "id",
        "company_id",
        "structure",
        "category",
        "name",
        "code",
        "sequence",
        "kind",
        "amount",
        "formula",
        "affects_net",
        "required_input",
    ],
    "live_contracts": [
        "id",
        "company_id",
        "name",
        "employee",
        "structure",
        "date_start",
        "date_end",
        "wage",
        "state",
        *sorted(INDONESIA_FIELDS),
    ],
    "references": [
        "id",
        "company_id",
        "name",
        "source_key",
        "kind",
        "evidence",
        "move_xid",
    ],
    "slips": [
        "id",
        "company_id",
        "name",
        "source_key",
        "employee",
        "employee_ref",
        "contract_ref",
        "run_ref",
        "structure_ref",
        "journal_ref",
        "state",
        "date_from",
        "date_to",
        "paid",
        "credit_note",
        "net_amount",
        "gross_amount",
        "source_tax_amount",
        "evidence",
        "tax_totals_verified",
    ]
    + list(TAX_FIELDS),
    "details": [
        "id",
        "company_id",
        "name",
        "source_key",
        "kind",
        "slip",
        "rule_ref",
        "code",
        "sequence",
        "amount",
        "unit_amount",
        "quantity",
        "rate",
        "days",
        "hours",
        "evidence",
    ],
}
KINDS = {
    "structure": "hr.payroll.structure",
    "rule": "hr.salary.rule",
    "contract": "hr.contract",
    "run": "hr.payslip.run",
    "journal": "account.move",
}
CHILDREN = {
    "line": "line_ids",
    "input": "input_line_ids",
    "work": "worked_days_line_ids",
}


def number(value):
    try:
        out = Decimal(str(value))
        if not out.is_finite():
            raise ValueError()
        return out
    except (InvalidOperation, ValueError):
        raise MigrationError("Invalid payroll monetary or numeric value") from None


def retirement_reason(mapping):
    reason = mapping.get("retired_reason")
    return (
        isinstance(reason, str)
        and bool(reason.strip())
        and reason.strip().upper() != "REVIEW"
    )


def visible_master(row, company, *, shared=False):
    owner = relation_id(row.get("company_id"))
    return "company_id" not in row or str(owner) == company or (shared and not owner)


def ref(kind, value):
    key = relation_id(value)
    return f"{kind}:{key}" if key else ""


def company_settings(settings, company):
    settings = dict(settings)
    company_rules = settings.pop("by_company", {})
    if not isinstance(company_rules, dict):
        raise MigrationError("payroll16.by_company requires source company IDs")
    overrides = company_rules.get(str(company["source"]), {})
    if not isinstance(overrides, dict) or set(overrides) - {
        "tax_header_map",
        "tax_rule_map",
        "totals_by_structure",
        "refund_values",
        "source_fields",
    }:
        raise MigrationError("Invalid company-specific payroll settings")
    return settings | overrides


class PayrollProjection:
    def __init__(self, source, company, settings, source_system="odoo16"):
        settings = company_settings(settings, company)
        self.source_system = source_system
        self.source, self.company, self.settings = source, company, settings
        self.db = None
        self.fields = {}
        if set(settings) - {
            "require_current_year_tax",
            "indonesia_contracts",
            "contract_values",
            "tax_header_map",
            "tax_rule_map",
            "journal_xids",
            "refund_values",
            "source_fields",
            "totals_by_structure",
            "live",
        }:
            raise MigrationError("Unknown payroll16 settings")
        if settings.get("refund_values", "unsigned") not in {"unsigned", "signed"}:
            raise MigrationError("payroll16.refund_values must be unsigned or signed")
        for model, fields in settings.get("source_fields", {}).items():
            if (
                model not in SOURCE_FIELDS
                or not isinstance(fields, list)
                or not all(isinstance(f, str) for f in fields)
            ):
                raise MigrationError("Invalid additional payroll source fields")
        for rules in settings.get("tax_rule_map", {}).values():
            for contributions in rules.values():
                if (
                    not isinstance(contributions, dict)
                    or set(contributions) - set(TAX_FIELDS)
                    or any(
                        type(sign) is not int or sign not in (-1, 1)
                        for sign in contributions.values()
                    )
                ):
                    raise MigrationError(
                        "Tax mapping requires a signed contribution of 1 or -1"
                    )
        for structure, headers in settings.get("tax_header_map", {}).items():
            if not isinstance(headers, dict) or set(headers) - set(TAX_FIELDS):
                raise MigrationError("Unsupported header contribution for payroll YTD")
            for field, spec in headers.items():
                if (
                    not isinstance(spec, dict)
                    or spec.keys() != {"source", "sign"}
                    or not isinstance(spec["source"], str)
                    or not spec["source"]
                    or type(spec["sign"]) is not int
                    or spec["sign"] not in (-1, 1)
                ):
                    raise MigrationError(
                        "YTD headers require a source field and a contribution sign of 1 or -1"
                    )
                if any(
                    field in selected
                    for selected in settings.get("tax_rule_map", {})
                    .get(structure, {})
                    .values()
                ):
                    raise MigrationError(
                        "A YTD field would be counted twice by a header and salary rule"
                    )
        for rules in settings.get("totals_by_structure", {}).values():
            if (
                not isinstance(rules, dict)
                or set(rules) - {"gross_amount", "net_amount", "source_tax_amount"}
                or any(
                    isinstance(k, bool) or not str(k).isdigit() for k in rules.values()
                )
            ):
                raise MigrationError(
                    "Payroll control totals require source salary rule IDs"
                )

    def __enter__(self):
        return self

    def __exit__(self, *args):
        self.close()

    def close(self):
        if self.db is not None:
            self.db.close()
            self.db = None

    def _fields(self, model):
        if model not in self.fields:
            available = self.source.discover(model)
            needed = SOURCE_FIELDS[model] + self.settings.get("source_fields", {}).get(
                model, []
            )
            if missing := set(needed) - available.keys():
                raise MigrationError(
                    f"{model}: missing source payroll fields {sorted(missing)}"
                )
            self.fields[model] = list(
                dict.fromkeys(
                    needed
                    + [f for f in OPTIONAL_FIELDS.get(model, []) if f in available]
                )
            )
        return self.fields[model]

    def discover(self, entity):
        if not entity.startswith(PREFIX):
            return self.source.discover(entity)
        for model in SOURCE_FIELDS:
            self._fields(model)
        return {
            f: {"type": "char"}
            for f in [*COLUMNS[entity.removeprefix(PREFIX)], "source_system"]
        }

    def rows(self, entity, fields):
        if not entity.startswith(PREFIX):
            yield from self.source.rows(entity, fields)
            return
        for row in self.project(entity.removeprefix(PREFIX)):
            yield {k: row[k] for k in fields}

    def _rows(self, model, field=None, ids=None):
        fields = self._fields(model)
        if ids is not None and hasattr(self.source, "rows_matching"):
            yield from self.source.rows_matching(model, fields, field, ids)
            return
        for r in self.source.rows(model, fields):
            if ids is None or str(relation_id(r[field])) in ids:
                yield r

    def _add(self, family, key, fields):
        row = dict(
            fields,
            id=key,
            company_id=self.company["source"],
            source_system=self.source_system,
        )
        try:
            self.db.execute(
                "INSERT INTO projection VALUES(?,?,?)",
                (family, str(key), canonical(row)),
            )
        except sqlite3.IntegrityError:
            raise MigrationError(
                f"Duplicate source payroll {family} identity"
            ) from None

    def project(self, family):
        if family not in COLUMNS:
            raise MigrationError("Unknown payroll projection")
        if self.db is None:
            # SQLite allocates a private temporary file. Detail rows and their evidence can be
            # streamed on large histories; keep only a small header and amount ledger in memory.
            self.db = sqlite3.connect("")
            try:
                self.db.execute(
                    "CREATE TABLE projection(family TEXT, ident TEXT, data TEXT,PRIMARY KEY(family,ident))"
                )
                self._build()
            except BaseException:
                self.close()
                raise
        for (raw,) in self.db.execute(
            "SELECT data FROM projection WHERE family=? ORDER BY ident", (family,)
        ):
            yield json.loads(raw)

    def _build(self):
        company = str(self.company["source"])
        slips = {}
        cutoff = date.fromisoformat(str(self.company["cutoff"]))
        for row in self._rows("hr.payslip"):
            if (
                str(relation_id(row["company_id"])) != company
                or date.fromisoformat(str(row["date_to"])) > cutoff
            ):
                continue
            if date.fromisoformat(str(row["date_from"])) > date.fromisoformat(
                str(row["date_to"])
            ):
                raise MigrationError("Payroll slip has an inverted period")
            key = str(row["id"])
            if key in slips:
                raise MigrationError("Duplicate source payslip")
            slips[key] = row
        wanted = {
            str(relation_id(r["move_id"])) for r in slips.values() if r["move_id"]
        }
        known = set()
        master = defaultdict(dict)
        for kind, model in KINDS.items():
            for row in self._rows(model, "id", wanted if kind == "journal" else None):
                if not visible_master(
                    row, company, shared=kind in {"structure", "rule"}
                ):
                    continue
                key = str(row["id"])
                if kind == "rule":
                    if str(relation_id(row["struct_id"])) not in master["structure"]:
                        continue
                    row = rule_evidence(row)
                if kind in {"structure", "rule", "contract"}:
                    master[kind][key] = row
                ident = ref(kind, key)
                known.add(ident)
                xids = self.settings.get("journal_xids", {}).get(company, {})
                self._add(
                    "references",
                    ident,
                    {
                        "kind": kind,
                        "source_key": key,
                        "name": row["name"],
                        "evidence": canonical(row),
                        "move_xid": xids.get(key, "") if kind == "journal" else "",
                    },
                )
        employees = {
            str(row["id"])
            for row in self._rows("hr.employee")
            if str(relation_id(row["company_id"])) == company
        }
        # Odoo keeps the original company on a slip after the employee or contract moves.
        # The historical company may retain the relationship on that slip. Import only that
        # identity, never the later employer's contract details, wage or personal record.
        for header in slips.values():
            for kind in ("employee", "contract"):
                source = header[f"{kind}_id"]
                source_key = relation_id(source)
                ident = ref(kind, source)
                if not ident or ident in known:
                    continue
                label = (
                    source[1]
                    if isinstance(source, (tuple, list))
                    else f"{kind} {source_key}"
                )
                self._add(
                    "references",
                    ident,
                    {
                        "kind": kind,
                        "source_key": str(source_key),
                        "name": label,
                        "evidence": canonical(
                            {
                                "identity_only": True,
                                "source_id": source_key,
                                "kind": kind,
                            }
                        ),
                        "move_xid": "",
                    },
                )
                known.add(ident)
        self._live(company, master)
        sums = defaultdict(lambda: dict.fromkeys(TAX_FIELDS, Decimal(0)))
        unclassified = set()
        control_totals = defaultdict(dict)
        remaining = {}
        for sid, r in slips.items():
            remaining[sid] = {}
            for kind, field in CHILDREN.items():
                if not isinstance(r[field], list) or len(set(r[field])) != len(
                    r[field]
                ):
                    raise MigrationError("Invalid payroll source detail identity list")
                remaining[sid][kind] = {str(i) for i in r[field]}
        for kind, model, owner in [
            ("line", "hr.payslip.line", "slip_id"),
            ("input", "hr.payslip.input", "payslip_id"),
            ("work", "hr.payslip.worked_days", "payslip_id"),
        ]:
            for row in self._rows(model, owner, slips.keys()):
                sid = str(relation_id(row[owner]))
                slip = slips[sid]
                if (
                    "company_id" in row
                    and str(relation_id(row["company_id"])) != company
                ):
                    raise MigrationError("Payroll detail and slip company differ")
                key = str(row["id"])
                if key not in remaining[sid][kind]:
                    raise MigrationError(
                        "Unexpected or duplicated source payroll detail"
                    )
                remaining[sid][kind].remove(key)
                rid = ref("rule", row.get("salary_rule_id"))
                amount = number(row["total"] if kind == "line" else row["amount"])
                if kind == "line":
                    rule = str(relation_id(row["salary_rule_id"]))
                    if rid not in known:
                        raise MigrationError(
                            "Payroll detail references an absent salary rule"
                        )
                    # A line retains its actual rule even if a structure has been edited since.
                    struct = str(relation_id(slip["struct_id"]))
                    mapping = (
                        self.settings.get("tax_rule_map", {}).get(struct, {}).get(rule)
                    )
                    if mapping is None:
                        unclassified.add(sid)
                    else:
                        for field, multiplier in mapping.items():
                            sums[sid][field] += amount * multiplier
                    for field, control_rule in (
                        self.settings.get("totals_by_structure", {})
                        .get(struct, {})
                        .items()
                    ):
                        if str(control_rule) == rule:
                            if field in control_totals[sid]:
                                raise MigrationError(
                                    "Payroll control total has duplicate source lines"
                                )
                            control_totals[sid][field] = format(amount, "f")
                self._add(
                    "details",
                    ref(kind, key),
                    {
                        "kind": kind,
                        "source_key": key,
                        "name": row["name"],
                        "slip": sid,
                        "rule_ref": rid,
                        "code": row["code"] or "",
                        "sequence": row["sequence"] or 0,
                        "amount": format(amount, "f"),
                        "unit_amount": format(number(row["amount"]), "f"),
                        "quantity": str(row.get("quantity", 0)),
                        "rate": str(row.get("rate", 0)),
                        "days": str(row.get("number_of_days", 0)),
                        "hours": str(row.get("number_of_hours", 0)),
                        "evidence": canonical(row),
                    },
                )
        for sid, row in slips.items():
            if any(remaining[sid].values()):
                raise MigrationError("Payroll slip is missing source detail rows")
            links = {
                k: ref(kind, row[field])
                for k, kind, field in (
                    ("contract_ref", "contract", "contract_id"),
                    ("structure_ref", "structure", "struct_id"),
                    ("run_ref", "run", "payslip_run_id"),
                    ("journal_ref", "journal", "move_id"),
                )
            }
            if any(v and v not in known for v in links.values()):
                raise MigrationError(
                    "Payroll slip references a missing or different-company record"
                )
            struct = str(relation_id(row["struct_id"]))
            if set(control_totals[sid]) != set(
                self.settings.get("totals_by_structure", {}).get(struct, {})
            ):
                raise MigrationError("A configured payroll control total is absent")
            sign = (
                -1
                if row["credit_note"]
                and self.settings.get("refund_values", "unsigned") == "unsigned"
                else 1
            )

            totals = dict(control_totals[sid])
            for field, source in (
                ("net_amount", "net_wage"),
                ("gross_amount", "bruto_amount"),
                ("source_tax_amount", "pph21_amount"),
            ):
                if field not in totals:
                    value = row.get(source)
                    if value is None or value is False:
                        raise MigrationError(
                            f"Missing source header for {field}; map a verified salary-rule control total"
                        )
                    totals[field] = format(number(value), "f")
            for field, spec in (
                self.settings.get("tax_header_map", {}).get(struct, {}).items()
            ):
                value = row.get(spec["source"])
                if value is None or value is False:
                    raise MigrationError(
                        "A reviewed payroll YTD header value is missing"
                    )
                sums[sid][field] = number(value) * spec["sign"]
            verified = bool(row["line_ids"]) and sid not in unclassified
            if (
                self.settings.get("require_current_year_tax")
                and row["state"] in {"done", "paid"}
                and date.fromisoformat(str(row["date_to"])).year
                == (cutoff + timedelta(days=1)).year
                and not verified
            ):
                raise MigrationError(
                    "Current-year finalized payroll requires classified YTD contributions before cutover"
                )
            self._add(
                "slips",
                sid,
                dict(
                    name=row["number"] or row["name"],
                    source_key=sid,
                    employee=(
                        eid
                        if (eid := str(relation_id(row["employee_id"]))) in employees
                        else ""
                    ),
                    employee_ref=ref("employee", row["employee_id"]),
                    state=row["state"],
                    date_from=row["date_from"],
                    date_to=row["date_to"],
                    credit_note=row["credit_note"],
                    paid=row["paid"],
                    evidence=canonical(row),
                    tax_totals_verified=verified,
                    **links,
                    **totals,
                    **{f: format(a * sign, "f") for f, a in sums[sid].items()},
                ),
            )

    def _live(self, company, master):
        if "live" not in self.settings:
            return
        policy = self.settings["live"].get(company)
        if (
            not isinstance(policy, dict)
            or not {"structures", "contracts"} <= policy.keys()
            or policy.keys() - {"structures", "contracts", "categories"}
        ):
            raise MigrationError(
                "Live payroll requires source structure and contract crosswalks for this company"
            )
        categories = policy.get("categories", {})
        if not isinstance(categories, dict):
            raise MigrationError("Map live salary categories by source ID")
        category_codes = set()
        for cid, category in categories.items():
            if (
                not isinstance(cid, str)
                or not cid.isdigit()
                or not isinstance(category, dict)
                or set(category) != {"name", "code"}
                or not isinstance(category["name"], str)
                or not category["name"].strip()
                or not isinstance(category["code"], str)
                or not re.fullmatch("[A-Za-z][A-Za-z0-9_]{0,63}", category["code"])
                or category["code"] in category_codes
            ):
                raise MigrationError(
                    "Live payroll categories need a source ID, unique target code and name"
                )
            self._add("live_categories", cid, category)
            category_codes.add(category["code"])
        selected = policy["structures"]
        enabled = set()
        for sid, spec in selected.items():
            src = master["structure"].get(sid)
            if (
                not src
                or not isinstance(spec, dict)
                or set(spec) - {"name", "rules", "retired_reason"}
            ):
                raise MigrationError("Invalid live payroll structure mapping")
            if "retired_reason" in spec:
                if not retirement_reason(spec):
                    raise MigrationError(
                        "Explain why this structure is retired before activation"
                    )
                continue
            enabled.add(sid)
            self._add("live_structures", sid, {"name": spec.get("name") or src["name"]})
            active = {
                k: r
                for k, r in master["rule"].items()
                if r["active"] and str(relation_id(r["struct_id"])) == sid
            }
            if not active or set(spec.get("rules", {})) != active.keys():
                raise MigrationError(
                    "Classify every active source rule in the selected structure"
                )
            codes = set()
            for rid, r in active.items():
                entry = spec["rules"][rid]
                if (
                    not isinstance(entry, dict)
                    or entry.get("source_digest") != r["definition_sha256"]
                ):
                    raise MigrationError(
                        "Source salary rule definition changed or has not been reviewed"
                    )
                if "retired_reason" in entry:
                    if not retirement_reason(entry):
                        raise MigrationError(
                            "Explain why this rule is retired before activation"
                        )
                    continue
                if set(entry) - {
                    "source_digest",
                    "name",
                    "code",
                    "kind",
                    "sequence",
                    "amount",
                    "formula",
                    "affects_net",
                    "required_input",
                }:
                    raise MigrationError("Unknown live salary rule policy field")
                kind = entry.get("kind")
                if (
                    kind not in {"wage", "fixed", "input", "luau", "localization"}
                    or type(entry.get("affects_net")) is not bool
                ):
                    raise MigrationError(
                        "Choose an approved salary rule kind and whether it affects net pay"
                    )
                formula = entry.get("formula", "")
                if (
                    kind == "luau"
                    and not formula
                    or kind == "fixed"
                    and "amount" not in entry
                ):
                    raise MigrationError(
                        "Fixed and Luau rules need an explicit fixed amount or reviewed formula"
                    )
                code = entry.get("code", r["code"])
                if code in codes:
                    raise MigrationError(
                        "Duplicate live salary rule code: configure a unique target code"
                    )
                codes.add(code)
                self._add(
                    "live_rules",
                    rid,
                    {
                        "structure": sid,
                        "category": cid
                        if (cid := str(relation_id(r["category_id"]))) in categories
                        else "",
                        "name": entry.get("name", r["name"]),
                        "code": code,
                        "sequence": entry.get("sequence", r["sequence"]),
                        "kind": kind,
                        "amount": format(number(entry.get("amount", 0)), "f"),
                        "formula": formula,
                        "affects_net": entry["affects_net"],
                        "required_input": entry.get("required_input", False),
                    },
                )
            if not codes:
                raise MigrationError(
                    "A live structure needs at least one executable rule"
                )
        contracts = policy["contracts"]
        if (
            not isinstance(contracts, dict)
            or set(contracts) - master["contract"].keys()
        ):
            raise MigrationError("Unknown or cross-company source contract")
        id_policy = self.settings.get("indonesia_contracts")
        if id_policy is not None:
            if not isinstance(id_policy, dict) or not isinstance(
                id_policy.get(company), dict
            ):
                raise MigrationError(
                    "Indonesian contract mappings are required for this company"
                )
            id_policy = id_policy[company]
            if (
                not isinstance(id_policy.get("defaults", {}), dict)
                or set(id_policy) - {"defaults", "contracts"}
                or not isinstance(id_policy.get("contracts", {}), dict)
                or set(id_policy.get("contracts", {})) - contracts.keys()
                or not all(
                    isinstance(v, dict) for v in id_policy.get("contracts", {}).values()
                )
            ):
                raise MigrationError(
                    "Invalid Indonesian contract policy or source contract"
                )
        for key, row in master["contract"].items():
            if (
                row["active"]
                and row["state"] in {"open", "draft"}
                and key not in contracts
            ):
                raise MigrationError("Classify every active or draft source contract")
            if key not in contracts:
                continue
            choice = contracts[key]
            if (
                isinstance(choice, dict)
                and set(choice) == {"retired_reason"}
                and retirement_reason(choice)
            ):
                continue
            if not isinstance(choice, str) or choice not in enabled:
                raise MigrationError(
                    "Active contract references an unapproved structure"
                )
            state = {
                "open": "running",
                "draft": "draft",
                "close": "expired",
                "cancel": "cancelled",
            }.get(row["state"])
            if state is None:
                raise MigrationError("Unmapped payroll contract state")
            self._add(
                "live_contracts",
                key,
                {
                    "name": row["name"],
                    "employee": str(relation_id(row["employee_id"])),
                    "structure": choice,
                    "date_start": row["date_start"],
                    "date_end": row["date_end"] or "",
                    "wage": format(number(row["wage"]), "f"),
                    "state": state,
                    **(
                        indonesia_contract(
                            row,
                            id_policy.get("defaults", {})
                            | id_policy.get("contracts", {}).get(key, {}),
                        )
                        if id_policy is not None
                        else {}
                    ),
                },
            )
            values = self.settings.get("contract_values", {}).get(company, {})
            if not isinstance(values, dict):
                raise MigrationError(
                    "Map contract parameter codes to source monetary fields"
                )
            for code, field in values.items():
                if (
                    not isinstance(code, str)
                    or not re.fullmatch("[A-Z][A-Z0-9_]{0,63}", code)
                    or not isinstance(field, str)
                    or field not in row
                ):
                    raise MigrationError(
                        "Invalid contract value code or missing source field"
                    )
                self._add(
                    "live_contract_values",
                    f"{key}:{code}",
                    {
                        "contract": key,
                        "code": code,
                        "amount": format(number(row[field]), "f"),
                    },
                )


def rule_evidence(row):
    row = dict(row)
    for col in (
        "amount_python_compute",
        "condition_python",
        "condition_range",
        "amount_percentage_base",
        "quantity",
    ):
        row[col + "_sha256"] = digest(row.pop(col))
    definition = {
        k: relation_id(v)
        if k.endswith("_id") or k in {"account_credit", "account_debit"}
        else v
        for k, v in row.items()
        if k not in ("id", "name", "note")
    }
    row["definition_sha256"] = digest(definition)
    return row


def review_rows(scoped, key, model, columns):
    columns = list(columns)
    if "company_id" in scoped.discover(model):
        columns.append("company_id")
    return (
        r for r in scoped.rows(model, columns) if visible_master(r, key, shared=True)
    )


def prepare_review(source, companies, output):
    """Emit only config IDs, source digests and unresolved mappings in a private new file."""
    output = Path(output)
    result = {"version": 1, "operation": "prepare-payroll", "companies": {}}
    policy = {"live": {}, "tax_rule_map": {}, "totals_by_structure": {}}
    for company in companies:
        key = str(company["source"])
        scoped = (
            source.for_company(company["source"])
            if hasattr(source, "for_company")
            else source
        )
        contracts = {
            str(c["id"]): "REVIEW"
            for c in scoped.rows("hr.contract", ["id", "active", "state", "company_id"])
            if str(relation_id(c["company_id"])) == key
            and c["active"]
            and c["state"] in {"open", "draft"}
        }

        all_structures = {
            str(r["id"]): r
            for r in review_rows(
                scoped, key, "hr.payroll.structure", ["id", "active", "name"]
            )
        }
        structures = {
            sid: {"name": r["name"], "rules": {}}
            for sid, r in all_structures.items()
            if r["active"]
        }
        rule_count = 0
        for r in review_rows(
            scoped, key, "hr.salary.rule", SOURCE_FIELDS["hr.salary.rule"]
        ):
            sid = str(relation_id(r["struct_id"]))
            if sid not in all_structures:
                continue
            rid = str(r["id"])
            policy["tax_rule_map"].setdefault(sid, {})[rid] = "REVIEW"
            if not r["active"] or sid not in structures:
                continue
            reviewed = rule_evidence(r)
            structures[sid]["rules"][rid] = {
                "code": r["code"],
                "source_digest": reviewed["definition_sha256"],
                "kind": "REVIEW",
                "affects_net": "REVIEW",
            }
            rule_count += 1
        policy["live"][key] = {"contracts": contracts, "structures": structures}
        result["companies"][key] = {
            "contracts": len(contracts),
            "structures": len(structures),
            "rules": rule_count,
        }
    output.parent.mkdir(parents=True, mode=0o700, exist_ok=True)
    # Link a fully written private file atomically; preserve any previously reviewed policy.
    with tempfile.NamedTemporaryFile(
        mode="w", encoding="utf-8", dir=output.parent
    ) as tmp:
        yaml.safe_dump({"payroll16": policy}, tmp, allow_unicode=True, sort_keys=False)
        tmp.flush()
        try:
            os.link(tmp.name, output)
        except FileExistsError:
            raise MigrationError("Payroll review output already exists") from None
    result["output"] = str(output)
    return result


def audit_projection(projection):
    """Find candidate source rule controls without exporting salary or employee data."""
    states, detail_counts = Counter(), Counter()
    headers = {}
    structures = {}
    for row in projection.project("slips"):
        states[row["state"]] += 1
        if row["state"] not in {"done", "paid"}:
            continue
        source = json.loads(row["evidence"])
        sid = str(relation_id(source["struct_id"]) or "unassigned")
        values = {}
        for field, original in (
            ("gross_amount", "bruto_amount"),
            ("net_amount", "net_wage"),
            ("source_tax_amount", "pph21_amount"),
        ):
            raw = source.get(original)
            values[field] = None if raw is False or raw is None else number(raw)
        headers[str(row["id"])] = (sid, values)
        cohort = structures.setdefault(
            sid, {"finalized": 0, "nonzero": Counter(), "candidates": {}}
        )
        cohort["finalized"] += 1
        cohort["nonzero"].update(
            k for k, v in values.items() if v is not None and v != 0
        )
    # Group each slip's rows once, using SQLite to sort the staged evidence on disk.
    query = """SELECT json_extract(data, '$.slip'), data FROM projection
               WHERE family = 'details' ORDER BY json_extract(data, '$.slip')"""
    groups_seen = set()
    for slip, members in groupby(projection.db.execute(query), key=lambda x: str(x[0])):
        lines = defaultdict(list)
        for _, raw in members:
            row = json.loads(raw)
            detail_counts[row["kind"]] += 1
            if row["kind"] == "line" and slip in headers:
                lines[row["rule_ref"].removeprefix("rule:")].append(
                    (row["code"], number(row["amount"]))
                )
        if slip not in headers:
            continue
        groups_seen.add(slip)
        sid, values = headers[slip]
        controls = structures[sid]["candidates"]
        for field, amount in values.items():
            matches = {
                (rule, entries[0][0], sign)
                for rule, entries in lines.items()
                if len(entries) == 1 and amount is not None
                for sign in (1, -1)
                if entries[0][1] * sign == amount
            }
            if field in controls:
                controls[field] &= matches
            else:
                controls[field] = matches
    # A slip with no lines rules out a claim that any rule matches every finalized slip.
    for slip in headers.keys() - groups_seen:
        structures[headers[slip][0]]["candidates"] = {}
    for cohort in structures.values():
        cohort["candidates"] = {
            field: [
                {"rule": rule, "code": code, "sign": sign}
                for rule, code, sign in sorted(options)
            ]
            if cohort["nonzero"][field]
            else []
            for field, options in cohort["candidates"].items()
        }
        cohort["nonzero"] = dict(cohort["nonzero"])
    return {
        "cutoff": str(projection.company["cutoff"]),
        "states": dict(states),
        "details": dict(detail_counts),
        "journal_entries": sum(
            r["kind"] == "journal" for r in projection.project("references")
        ),
        "structures": structures,
    }


def prepare(project, company=None, *, audit=False):
    from .mapping import load_project
    from .sources import open_source

    project = Path(project).resolve()
    config = load_project(project)
    selected = [
        c for c in config["companies"] if company is None or company == c["target"]
    ]
    if not selected:
        raise MigrationError("Company is outside the configured payroll cutover")
    src = open_source(config["source"], project.parent)
    try:
        if audit:
            report = {"operation": "audit-payroll", "version": 1, "companies": {}}
            for c in selected:
                settings = {
                    k: v
                    for k, v in company_settings(config.get("payroll16", {}), c).items()
                    if k in {"source_fields", "totals_by_structure", "refund_values"}
                }
                reader = (
                    src.for_company(c["source"]) if hasattr(src, "for_company") else src
                )
                with PayrollProjection(
                    reader, c, settings, config["source_id"]
                ) as projection:
                    report["companies"][str(c["source"])] = audit_projection(projection)
            return report
        return prepare_review(
            src, selected, project.parent / "payroll-rule-review.yaml"
        )
    finally:
        if callable(close := getattr(src, "close", None)):
            close()
