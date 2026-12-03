"""Run against a disposable ERPForAll database with hr_payroll_history installed."""

import os
from decimal import Decimal
from uuid import uuid4

import pytest
import yaml
from test_payroll import COMPANY, Source, configure_payroll_project

from erp_migrate.engine import run
from erp_migrate.mapping import MigrationError
from erp_migrate.payroll import prepare_review
from erp_migrate.target import Target


@pytest.mark.skipif(
    not os.environ.get("ERP_MIGRATE_PAYROLL_TEST_URL"),
    reason="payroll JSON-2 target not configured",
)
@pytest.mark.parametrize("mode", ["history", "contracts", "indonesia"])
def test_real_frozen_slip_replay_and_immutability(tmp_path, monkeypatch, mode):
    live = mode != "history"
    company = int(os.getenv("ERP_MIGRATE_PAYROLL_TEST_COMPANY", "1"))
    cfg = {
        "url": os.environ["ERP_MIGRATE_PAYROLL_TEST_URL"],
        "token_env": "ERP_MIGRATE_PAYROLL_TEST_TOKEN",
        "database": os.getenv("ERP_MIGRATE_PAYROLL_TEST_DB"),
    }
    path = configure_payroll_project(tmp_path, monkeypatch, cfg, company)
    project = yaml.safe_load(path.read_text())
    source_id = "test-payroll-" + uuid4().hex[:12]
    project["source_id"] = source_id
    if live:
        policy_path = tmp_path / "reviewed.yaml"
        prepare_review(Source(), [COMPANY], policy_path)
        approved = yaml.safe_load(policy_path.read_text())["payroll16"]["live"]
        spec = approved["7"]["structures"]["1"]
        spec["name"] = "MIG QA " + source_id
        for rid, rule in spec["rules"].items():
            spec["rules"][rid] = {
                "source_digest": rule["source_digest"],
                "kind": "wage" if rid == "1" else "luau",
                "formula": 'return "0"' if rid != "1" else "",
                "affects_net": rid == "1",
            }
        approved["7"]["contracts"]["3"] = "1"
        approved["7"]["categories"] = {
            "2": {
                "code": "CAT_" + source_id.rsplit("-", 1)[1],
                "name": "MIG QA Category " + source_id,
            }
        }
        project["payroll16"]["live"] = approved
        project["payroll16"]["contract_values"] = {"7": {"BASE_WAGE": "wage"}}
        project["extends"] = "builtin:odoo16-payroll-live"
    if mode == "indonesia":
        project["extends"] = "builtin:odoo16-payroll-id"
        project["payroll16"]["indonesia_contracts"] = {
            "7": {
                "contracts": {
                    "3": {
                        "id_tax_recipient": "employee",
                        "id_ptkp": "TK/0",
                        "id_service_start": {"source": "date_start"},
                        "id_pkwt_start": "",
                        "id_employment_end": "",
                        "id_jkn": True,
                        "id_jht": True,
                        "id_jp": True,
                        "id_jkm": True,
                        "id_jkp": False,
                        "id_jkk_risk": "low",
                        "id_minimum_wage": 200,
                        "id_fixed_allowance": 10,
                        "id_payroll_tin": "00000123",
                        "id_payroll_kpj": "",
                        "id_payroll_jkn_number": "",
                    }
                }
            }
        }
    path.write_text(yaml.safe_dump(project))
    run("dry-run", path)
    run("apply", path)
    replay = run("resume", path)
    assert all(r["loaded"] == 0 for r in replay["entities"].values())
    check = run("reconcile", path)["entities"]
    assert check[f"{company}/payroll_details"]["matched"] == 6
    assert {
        Decimal(value)
        for value in check[f"{company}/payroll_slips"]["sums"]["tax_withheld"].values()
    } == {Decimal(50)}
    if live:
        assert check[f"{company}/payroll_rules"]["matched"] == 3
        assert check[f"{company}/payroll_categories"]["matched"] == 1
        assert check[f"{company}/payroll_contracts"]["matched"] == 1
        assert check[f"{company}/payroll_contract_values"]["matched"] == 1
    target = Target(cfg)
    slips = target.call(
        company,
        "hr.payroll.history.slip",
        "search_read",
        {
            "domain": [["source_system", "=", source_id]],
            "fields": [
                "id",
                "state",
                "journal_id",
                "source_employee_id",
                "employee_id",
            ],
            "limit": 3,
            "load": None,
        },
    )
    assert {s["state"] for s in slips} == {"done", "cancel"}
    assert len({s["journal_id"] for s in slips}) == 1
    for method, args in [("write", {"vals": {"net_amount": 1}}), ("unlink", {})]:
        with pytest.raises(MigrationError):
            target.call(
                company,
                "hr.payroll.history.slip",
                method,
                {"ids": [slips[0]["id"]], **args},
            )
    assert (
        run("reconcile", path)["entities"][f"{company}/payroll_slips"]["matched"] == 2
    )
