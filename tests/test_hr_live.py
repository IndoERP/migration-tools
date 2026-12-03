"""Opt-in real test. Use a disposable ERPForAll HR directory.

Set ERP_MIGRATE_HR_TEST_URL, ERP_MIGRATE_HR_TEST_TOKEN, and optionally
ERP_MIGRATE_HR_TEST_DB and ERP_MIGRATE_HR_TEST_COMPANIES (default 1,2).
Use the same source namespace across repeat runs on the same disposable DB.
"""

import csv
import os
import shutil
from pathlib import Path

import pytest
import yaml

from erp_migrate.engine import run
from erp_migrate.target import Target


@pytest.mark.skipif(
    not os.getenv("ERP_MIGRATE_HR_TEST_URL"),
    reason="disposable ERPForAll HR target not configured",
)
def test_real_employee_cutover(tmp_path):
    fixture = Path(__file__).resolve().parents[1] / "examples" / "employees"
    shutil.copytree(
        fixture,
        tmp_path,
        dirs_exist_ok=True,
        ignore=shutil.ignore_patterns(".migration-tools"),
    )
    config = yaml.safe_load((tmp_path / "project.yaml").read_text())
    company_ids = [
        int(x) for x in os.getenv("ERP_MIGRATE_HR_TEST_COMPANIES", "1,2").split(",")
    ]
    assert len(set(company_ids)) == 2
    for c, idx in zip(config["companies"], company_ids, strict=True):
        c["target"] = idx
    config["acceptance"]["companies"] = {
        idx: spec
        for idx, spec in zip(
            company_ids, config["acceptance"]["companies"].values(), strict=True
        )
    }
    config["target"] = {
        "url": os.environ["ERP_MIGRATE_HR_TEST_URL"],
        "database": os.getenv("ERP_MIGRATE_HR_TEST_DB"),
        "token_env": "ERP_MIGRATE_HR_TEST_TOKEN",
    }
    project = tmp_path / "project.yaml"
    project.write_text(yaml.safe_dump(config))
    assert (
        run("dry-run", project)["employee_directory"][
            f"{company_ids[0]}/employees/parent_id"
        ]["references"]
        == 2
    )
    run("apply", project)
    replay = run("resume", project)
    assert all(v["loaded"] == 0 for v in replay["entities"].values())
    result = run("reconcile", project)
    assert result["acceptance"][f"{company_ids[0]}/employees"]["destination"] == 3
    assert result["acceptance"][f"{company_ids[1]}/employees"]["destination"] == 1
    target = Target(config["target"])
    # Query the complete fixture cohort in each company context. Including the
    # other company's employees in the domain exercises the actual record rules.
    with (tmp_path / "employees.csv").open(newline="") as source:
        fixture_emails = sorted({row["work_email"] for row in csv.DictReader(source)})
    for cid, expected, archived in zip(company_ids, (3, 1), (1, 0), strict=True):
        records = target.call(
            cid,
            "hr.employee",
            "search_read",
            {
                "domain": [["work_email", "in", fixture_emails]],
                "fields": ["active", "company_id", "parent_id"],
                "load": None,
            },
        )
        assert len(records) == expected
        assert all(r["company_id"] == cid for r in records)
        assert sum(not r["active"] for r in records) == archived
