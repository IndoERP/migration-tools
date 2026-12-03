import json
from copy import deepcopy

import pytest

from erp_migrate.mapping import MigrationError
from erp_migrate.payroll import SOURCE_FIELDS, TAX_FIELDS, PayrollProjection


class Source:
    def __init__(self):
        def row(model, **values):
            return dict.fromkeys(SOURCE_FIELDS[model], False) | values

        self.tables = {
            "hr.employee": [row("hr.employee", id=1, company_id=7, active=True)],
            "hr.payroll.structure": [
                row("hr.payroll.structure", id=1, name="Regular", active=True)
            ],
            "hr.salary.rule": [
                row(
                    "hr.salary.rule",
                    id=i,
                    struct_id=1,
                    category_id=2,
                    name="Rule",
                    code=code,
                    sequence=i * 10,
                    amount_select="code",
                    amount_python_compute="secret formula",
                    active=True,
                )
                for i, code in enumerate(["GROSS", "TAX", "NET"], 1)
            ],
            "hr.contract": [
                row(
                    "hr.contract",
                    id=3,
                    company_id=7,
                    employee_id=1,
                    active=True,
                    name="Version",
                    date_start="2024-01-01",
                    state="open",
                    wage=300,
                )
            ],
            "hr.payslip.run": [
                row(
                    "hr.payslip.run",
                    id=2,
                    company_id=7,
                    name="Run",
                    state="close",
                    date_start="2025-01-01",
                    date_end="2025-01-31",
                )
            ],
            "account.move": [
                row("account.move", id=13, company_id=7, name="Entry", state="posted"),
                row("account.move", id=15, company_id=7, name="Other", state="posted"),
            ],
            "hr.payslip": [],
            "hr.payslip.line": [],
            "hr.payslip.input": [],
            "hr.payslip.worked_days": [],
        }
        for sid, company in [(4, 7), (5, 7), (6, 8)]:
            line_ids = [sid * 10 + i for i in (1, 2, 3)]
            self.tables["hr.payslip"].append(
                row(
                    "hr.payslip",
                    id=sid,
                    company_id=company,
                    employee_id=1,
                    name=f"Slip {sid}",
                    contract_id=3,
                    payslip_run_id=2,
                    struct_id=1,
                    move_id=13,
                    state="done" if sid != 5 else "cancel",
                    date_from="2025-01-01",
                    date_to="2025-01-31",
                    line_ids=line_ids,
                    number=f"TEST/{sid}",
                    input_line_ids=[],
                    worked_days_line_ids=[],
                    bruto_amount=300,
                    net_wage=275,
                    pph21_amount=25,
                )
            )
            for i, amount in enumerate([300, -25, 275], 1):
                self.tables["hr.payslip.line"].append(
                    row(
                        "hr.payslip.line",
                        id=line_ids[i - 1],
                        slip_id=sid,
                        company_id=company,
                        salary_rule_id=i,
                        name="Line",
                        code=["GROSS", "TAX", "NET"][i - 1],
                        amount=amount,
                        total=amount,
                        quantity=1,
                        rate=100,
                    )
                )

    def rows(self, name, columns):
        for row in self.tables[name]:
            yield {f: row[f] for f in columns}

    def discover(self, name):
        return {
            key: {"type": "char"}
            for key in (
                set(SOURCE_FIELDS[name])
                | set(self.tables[name][0] if self.tables[name] else {})
            )
        }


COMPANY = {"source": 7, "target": 1, "cutoff": "2025-01-31", "mode": "opening"}
TAX_MAP = {"1": {"1": {"taxable_gross": 1}, "2": {"tax_withheld": -1}, "3": {}}}


def test_snapshot_preserves_exact_lines_source_state_and_shared_journal():
    src = Source()
    with PayrollProjection(src, COMPANY, {"tax_rule_map": TAX_MAP}) as p:
        refs = list(p.project("references"))
        slips = list(p.project("slips"))
        details = list(p.project("details"))
        assert [r["id"] for r in refs if r["kind"] == "journal"] == ["journal:13"]
        assert [r["state"] for r in slips] == ["done", "cancel"]
        assert {r["journal_ref"] for r in slips} == {"journal:13"}
        assert all(r["tax_totals_verified"] for r in slips)
        assert [(r["taxable_gross"], r["tax_withheld"]) for r in slips] == [
            ("300", "25")
        ] * 2
        assert len(details) == 6
        assert [r["amount"] for r in details[:3]] == ["300", "-25", "275"]
        assert all("secret formula" not in str(r) for r in refs)
        assert len({r["id"] for r in refs}) == len(refs)
    with PayrollProjection(src, COMPANY, {}) as p:
        assert all(not r["tax_totals_verified"] for r in p.project("slips"))


def test_reject_dangling_detail_or_cross_company_parent():
    src = Source()
    src.tables["hr.payslip.line"].pop(1)
    with (
        PayrollProjection(src, COMPANY, {}) as p,
        pytest.raises(MigrationError, match="detail"),
    ):
        list(p.project("slips"))
    src = Source()
    src.tables["hr.payslip.line"][0]["company_id"] = 8
    with (
        PayrollProjection(src, COMPANY, {}) as p,
        pytest.raises(MigrationError, match="company"),
    ):
        list(p.project("slips"))


def test_ytd_requires_explicit_classification_for_every_rule_and_signed_refunds():
    src = Source()
    src.tables["hr.payslip"][0]["credit_note"] = True
    missing = deepcopy(TAX_MAP)
    del missing["1"]["3"]
    with PayrollProjection(src, COMPANY, {"tax_rule_map": missing}) as p:
        assert not next(p.project("slips"))["tax_totals_verified"]
    with PayrollProjection(src, COMPANY, {"tax_rule_map": TAX_MAP}) as p:
        slip = next(p.project("slips"))
        assert slip["tax_withheld"] == "-25"
        assert next(p.project("details"))["amount"] == "300"


def test_live_rules_need_complete_approved_source_hashes_and_contract_crosswalk():
    source = Source()
    with PayrollProjection(source, COMPANY, {}) as p:
        rules = {
            r["source_key"]: json.loads(r["evidence"])["definition_sha256"]
            for r in p.project("references")
            if r["kind"] == "rule"
        }
    policy = {
        "live": {
            "7": {
                "structures": {
                    "1": {
                        "name": "Approved regular",
                        "rules": {
                            k: {
                                "source_digest": v,
                                "kind": "wage" if k == "1" else "input",
                                "affects_net": k == "1",
                                "required_input": False,
                            }
                            for k, v in rules.items()
                        },
                    }
                },
                "contracts": {"3": "1"},
            }
        }
    }
    source.tables["hr.payroll.structure"].append(
        source.tables["hr.payroll.structure"][0]
        | {"id": "9", "name": "Unused old structure"}
    )
    policy["live"]["7"]["structures"]["9"] = {
        "name": "Unused",
        "rules": {"99": "REVIEW"},
        "retired_reason": "Superseded group, no active contracts",
    }
    policy["live"]["7"]["categories"] = {"2": {"code": "BASIC", "name": "Basic pay"}}
    source.tables["hr.contract"][0]["x_position_allowance"] = "123.50"
    policy["contract_values"] = {"7": {"BASE_POSITION": "x_position_allowance"}}
    with PayrollProjection(source, COMPANY, policy) as p:
        assert [r["id"] for r in p.project("live_structures")] == ["1"]
        assert [r["code"] for r in p.project("live_categories")] == ["BASIC"]
        assert {r["category"] for r in p.project("live_rules")} == {"2"}
        rows = list(p.project("live_contract_values"))
        assert [(r["contract"], r["code"], r["amount"]) for r in rows] == [
            ("3", "BASE_POSITION", "123.50")
        ]
        assert len(list(p.project("live_rules"))) == 3
        assert next(p.project("live_contracts"))["structure"] == "1"
    retired = deepcopy(policy)
    retired["live"]["7"]["structures"]["1"]["rules"]["2"]["retired_reason"] = (
        "Replaced by statutory withholding"
    )
    with PayrollProjection(source, COMPANY, retired) as p:
        assert len(list(p.project("live_rules"))) == 2
    source.tables["hr.salary.rule"][0]["amount_python_compute"] += "changed"
    with (
        PayrollProjection(source, COMPANY, policy) as p,
        pytest.raises(MigrationError, match="definition"),
    ):
        list(p.project("live_rules"))
    source.tables["hr.salary.rule"][0]["amount_python_compute"] = "secret formula"
    del policy["live"]["7"]["structures"]["1"]["rules"]["2"]
    with (
        PayrollProjection(source, COMPANY, policy) as p,
        pytest.raises(MigrationError, match="every active source rule"),
    ):
        list(p.project("live_rules"))


def test_prepare_policy_outputs_private_review_without_salary_or_code(tmp_path):
    from erp_migrate.payroll import prepare_review

    out = tmp_path / "payroll-review.yaml"
    src = Source()
    report = prepare_review(src, [COMPANY], out)
    assert report["companies"]["7"]["rules"] == 3
    assert out.stat().st_mode & 0o077 == 0
    review = out.read_text()
    assert "source_digest" in review and "REVIEW" in review
    assert "secret formula" not in review and "Slip 4" not in review
    with pytest.raises(MigrationError, match="exists"):
        prepare_review(src, [COMPANY], out)


def test_source_connector_keeps_archived_rules_needed_by_old_payslips(
    tmp_path, monkeypatch
):
    from contextlib import nullcontext

    from erp_migrate.sources.odoo_mcp import McpSource

    src = McpSource({"instance": "test", "url": "http://localhost"}, tmp_path)

    def call(tool, **kw):
        if tool == "odoo_get_model_metadata":
            return {
                "model": {
                    "name": "hr.salary.rule",
                    "fields": {"id": {}, "active": {"type": "boolean"}},
                }
            }
        assert tool == "odoo_search_read"
        both = ["active", "in", [True, False]] in kw["domain"]
        ids = [1, 2] if both else [1]
        if kw["order"] == "id desc":
            ids = [ids[-1]]
        return {"records": [{"id": i} for i in ids]}

    monkeypatch.setattr(src, "_connection", lambda: nullcontext(call))
    src.discover("hr.salary.rule")
    assert [r["id"] for r in src.rows("hr.salary.rule", ["id"])] == [1, 2]


def test_current_year_gate_requires_reviewed_tax_totals():
    with (
        PayrollProjection(Source(), COMPANY, {"require_current_year_tax": True}) as p,
        pytest.raises(MigrationError, match="YTD"),
    ):
        list(p.project("slips"))
    with PayrollProjection(
        Source(), COMPANY | {"cutoff": "2025-12-31"}, {"require_current_year_tax": True}
    ) as p:
        assert len(list(p.project("slips"))) == 2


def test_worked_days_and_manual_inputs_keep_actual_amounts():
    src = Source()
    for kind, child, field in [
        ("input", "hr.payslip.input", "input_line_ids"),
        ("work", "hr.payslip.worked_days", "worked_days_line_ids"),
    ]:
        row = dict.fromkeys(SOURCE_FIELDS[child], False) | {
            "id": 99,
            "name": kind,
            "amount": "123.456",
            "code": "CUSTOM",
            "payslip_id": 4,
            "sequence": 1,
        }
        if kind == "work":
            row.update(number_of_hours="7.5", number_of_days="1.25")
        src.tables[child] = [row]
        src.tables["hr.payslip"][0][field] = [99]
    with PayrollProjection(src, COMPANY, {}) as p:
        details = [r for r in p.project("details") if r["kind"] in ("input", "work")]
        assert len(details) == 2 and {r["amount"] for r in details} == {"123.456"}
        assert [r["hours"] for r in details if r["kind"] == "work"] == ["7.5"]


def test_employee_transfer_keeps_original_company_history_and_excludes_current_wage():
    src = Source()
    src.tables["hr.employee"] = [{"id": 1, "company_id": 8, "active": True}]
    src.tables["hr.contract"][0].update(company_id=8, wage=987654)
    with PayrollProjection(src, COMPANY, {}) as p:
        row = next(p.project("slips"))
        assert row["employee"] == "" and row["employee_ref"] == "employee:1"
        refs = {r["id"]: r for r in p.project("references")}
        assert "987654" not in refs["contract:3"]["evidence"]
        assert '"identity_only":true' in refs["employee:1"]["evidence"]


def configure_payroll_project(tmp_path, monkeypatch, target_config, target_id=1):
    import yaml

    from erp_migrate import engine

    src = Source()
    src.tables["hr.employee"][0].update(
        name="MIG QA Payroll fixture worker",
        work_email=False,
        work_phone=False,
        department_id=False,
        job_id=False,
        parent_id=False,
    )
    for name in ("hr.department", "hr.job"):
        src.tables[name] = []
    physical_schema = {
        "hr.employee": [
            "id",
            "name",
            "company_id",
            "active",
            "work_email",
            "work_phone",
            "department_id",
            "job_id",
            "parent_id",
        ],
        "hr.department": [
            "id",
            "name",
            "company_id",
            "active",
            "parent_id",
            "manager_id",
        ],
        "hr.job": ["id", "name", "company_id", "active", "department_id"],
    }
    original = src.discover
    src.discover = lambda model: (
        {field: {"type": "char"} for field in physical_schema[model]}
        if model in physical_schema
        else original(model)
    )
    monkeypatch.setattr(engine, "open_source", lambda *_: src)
    config = {
        "extends": "builtin:odoo16-payroll",
        "source_id": "test-payroll-frozen16",
        "source": {"type": "file"},
        "target": target_config,
        "companies": [COMPANY | {"target": target_id}],
        "snapshot_dates": {"7": COMPANY["cutoff"]},
        "payroll16": {"tax_rule_map": TAX_MAP},
    }
    path = tmp_path / "project.yaml"
    path.write_text(yaml.safe_dump(config))
    return path


def test_builtin_profile_two_passes_and_shared_journal(tmp_path, monkeypatch):
    from test_engine import Server

    from erp_migrate import engine, mapping

    cfg = {"url": "http://localhost", "token_env": "IGNORED"}
    path = configure_payroll_project(tmp_path, monkeypatch, cfg)
    server = Server()
    monkeypatch.setattr(engine, "Target", lambda _: server)
    project = mapping.load_project(path)
    models = {alias: e["model"] for alias, e in project["entities"].items()}
    server.fields_by_model = {}
    for alias, e in project["entities"].items():
        meta = {"company_id": {"type": "many2one", "relation": "res.company"}}
        for col, spec in e["fields"].items():
            spec = mapping.expression(spec)
            field = col.split("/")[0]
            if col.endswith("/id"):
                meta[field] = {
                    "type": "many2one",
                    "relation": models[spec["ref"]]
                    if "ref" in spec
                    else "account.move",
                }
            elif field in {"active", "paid", "credit_note", "tax_totals_verified"}:
                meta[field] = {"type": "boolean"}
            elif field in (
                "sequence",
                "days",
                "rate",
                "hours",
                "quantity",
                "amount",
                "unit_amount",
                *TAX_FIELDS,
            ) or field.endswith("_amount"):
                meta[field] = {"type": "float"}
            else:
                meta[field] = {"type": "char"}
        server.fields_by_model[models[alias]] = meta
    engine.run("dry-run", path)
    assert not server.loads
    engine.run("apply", path)
    writes = len(server.loads)
    assert engine.run("resume", path)["entities"]["1/payroll_details"]["matched"] == 6
    assert len(server.loads) == writes
    rep = engine.run("reconcile", path)["entities"]
    assert rep["1/payroll_slips"]["sums"]["net_amount"] == {
        "source": "550",
        "target": "550",
    }
    assert (
        len(
            {
                s["journal_id"]
                for (model, _), s in server.rows.items()
                if model == "hr.payroll.history.slip"
            }
        )
        == 1
    )


def test_absent_header_total_needs_explicit_rule_derived_control():
    src = Source()
    for r in src.tables["hr.payslip"]:
        r.pop("bruto_amount")
    with (
        PayrollProjection(src, COMPANY, {}) as p,
        pytest.raises(MigrationError, match="gross_amount"),
    ):
        list(p.project("slips"))
    with PayrollProjection(
        src, COMPANY, {"totals_by_structure": {"1": {"gross_amount": "1"}}}
    ) as p:
        assert next(p.project("slips"))["gross_amount"] == "300"


def test_indonesian_contract_crosswalk_preserves_explicit_flags_amounts_and_ids():
    from erp_migrate.payroll_id import indonesia_contract

    policy = {
        "id_tax_recipient": "employee",
        "id_ptkp": "TK/0",
        "id_service_start": {"source": "date_start"},
        "id_pkwt_start": "",
        "id_employment_end": "",
        "id_jkn": {"source": "bpjs"},
        "id_jht": {"source": "jht"},
        "id_jp": False,
        "id_jkm": True,
        "id_jkp": False,
        "id_jkk_risk": "low",
        "id_minimum_wage": 300,
        "id_fixed_allowance": {"sum": ["fixed_a", "fixed_b"]},
        "id_payroll_tin": {"source": "test_id"},
        "id_payroll_kpj": "",
        "id_payroll_jkn_number": "",
    }
    source = {
        "date_start": "2024-01-01",
        "bpjs": True,
        "jht": False,
        "fixed_a": "25.5",
        "fixed_b": 24.5,
        "test_id": "000001",
    }
    out = indonesia_contract(source, policy)
    assert out["id_jkn"] is True and out["id_jht"] is False
    assert out["id_fixed_allowance"] == "50.0" and out["id_payroll_tin"] == "000001"
    with pytest.raises(MigrationError, match="required"):
        indonesia_contract(source, {k: v for k, v in policy.items() if k != "id_ptkp"})
    with pytest.raises(MigrationError, match="boolean"):
        indonesia_contract(source, policy | {"id_jp": "False"})
    with pytest.raises(MigrationError, match="absent"):
        indonesia_contract(source, policy | {"id_minimum_wage": {"source": "absent"}})


def test_source_control_audit_requires_unique_nonzero_evidence_and_excludes_cancelled():
    from erp_migrate.payroll import audit_projection

    src = Source()
    with PayrollProjection(src, COMPANY, {}) as projection:
        report = audit_projection(projection)
    assert report["states"] == {"done": 1, "cancel": 1}
    assert report["details"] == {"line": 6}
    assert report["journal_entries"] == 1
    assert report["structures"]["1"]["candidates"]["source_tax_amount"] == [
        {"rule": "2", "code": "TAX", "sign": -1}
    ]
    assert report["structures"]["1"]["candidates"]["net_amount"] == [
        {"rule": "3", "code": "NET", "sign": 1}
    ]
    assert "Slip 4" not in str(report)


def test_private_structure_and_rule_do_not_enter_different_employers_history_or_policy(
    tmp_path,
):
    import yaml

    from erp_migrate.payroll import prepare_review

    src = Source()
    for row in src.tables["hr.salary.rule"]:
        row["company_id"] = False
    shared = src.tables["hr.payroll.structure"][0]
    shared["company_id"] = False
    src.tables["hr.payroll.structure"].append(shared | {"id": 8, "company_id": 8})
    sample = src.tables["hr.salary.rule"][0]
    src.tables["hr.salary.rule"].append(
        sample | {"id": 88, "struct_id": 8, "company_id": 8}
    )
    with PayrollProjection(src, COMPANY, {}) as projection:
        refs = {r["id"] for r in projection.project("references")}
    assert {"rule:1", "structure:1"} <= refs
    assert not {"rule:88", "structure:8"} & refs
    out = tmp_path / "review.yaml"
    prepare_review(src, [COMPANY], out)
    assert "8" not in yaml.safe_load(out.read_text())["payroll16"]["tax_rule_map"]


def test_company_policy_can_replace_shared_ytd_classification():
    settings = {
        "tax_rule_map": TAX_MAP,
        "by_company": {
            "7": {"tax_rule_map": {"1": {"1": {}, "2": {"tax_withheld": -1}, "3": {}}}}
        },
    }
    with PayrollProjection(Source(), COMPANY, settings) as p:
        slip = next(p.project("slips"))
        assert slip["tax_totals_verified"] and slip["taxable_gross"] == "0"
        assert slip["tax_withheld"] == "25"


def test_reviewed_ytd_header_cannot_double_count_line_contributions():
    tax_lines = {"1": {"1": {}, "2": {}, "3": {}}}
    tax_headers = {
        "1": {
            "taxable_gross": {"source": "bruto_amount", "sign": 1},
            "tax_withheld": {"source": "pph21_amount", "sign": 1},
        }
    }
    source = Source()
    source.tables["hr.payslip"][0].update(bruto_amount="303.125", credit_note=True)
    with PayrollProjection(
        source, COMPANY, {"tax_rule_map": tax_lines, "tax_header_map": tax_headers}
    ) as p:
        s = next(p.project("slips"))
        assert (
            s["tax_totals_verified"]
            and s["taxable_gross"] == "-303.125"
            and s["tax_withheld"] == "-25"
        )
    with pytest.raises(MigrationError, match="twice"):
        PayrollProjection(
            source, COMPANY, {"tax_rule_map": TAX_MAP, "tax_header_map": tax_headers}
        )
