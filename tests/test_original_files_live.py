"""Exercise native receipt ownership in a disposable, loopback ERPForAll database with hr_expense installed."""

import hashlib
import json
import os
import secrets
from urllib.parse import urlsplit

import httpx
import pytest
import yaml

from erp_migrate import original_files as originals
from erp_migrate.cli import dispatch
from erp_migrate.local_http import loopback_address
from erp_migrate.mapping import MigrationError


@pytest.mark.skipif(
    not os.getenv("ERP_ORIGINALS_TEST_URL"),
    reason="requires a disposable expense fixture",
)
def test_native_receipt_upload_and_interrupted_ack(tmp_path, monkeypatch):
    url = os.environ["ERP_ORIGINALS_TEST_URL"]
    db = os.environ["ERP_ORIGINALS_TEST_DB"]
    assert loopback_address(urlsplit(url).hostname) and db.endswith("_fixture")
    target = {"url": url, "database": db}
    options = {
        "login_env": "ERP_ORIGINALS_TEST_LOGIN",
        "password_env": "ERP_ORIGINALS_TEST_PASSWORD",
    }
    tag = secrets.token_hex(8)
    login = "originals-" + tag
    password = secrets.token_urlsafe(32)
    blobs = {"large": b"x" * (3 * 1024 * 1024 + 11), "empty": b""}
    receipts = [
        {
            "key": k,
            "name": k + ".txt",
            "mimetype": "text/plain",
            "size": len(v),
            "sha256": hashlib.sha256(v).hexdigest(),
        }
        for k, v in blobs.items()
    ]
    with originals.browser(target, options) as (admin, _):
        boot = originals.page_data(admin.get("/erp"), "erp-bootstrap")
        company = boot["current_company_id"]
        assert len(blobs["large"]) > boot["rpc_body_bytes"]

        def call(client, model, method, **kw):
            return originals.checked(
                client.post(
                    f"/erp/json/2/{model}/{method}",
                    json={**kw, "context": {"allowed_company_ids": [company]}},
                )
            ).json()

        currency = call(
            admin,
            "res.company",
            "read",
            ids=[company],
            fields=["currency_id"],
            load=None,
        )[0]["currency_id"]
        group = call(
            admin,
            "ir.model.data",
            "search_read",
            domain=[
                ["module", "=", "hr_expense"],
                ["name", "=", "group_history_importer"],
            ],
            fields=["res_id"],
            limit=1,
            load=None,
        )[0]["res_id"]
        (uid,) = call(
            admin,
            "res.users",
            "create",
            vals_list=[
                {
                    "login": login,
                    "name": login,
                    "password": password,
                    "company_id": company,
                    "company_ids": [[6, 0, [company]]],
                    "group_ids": [[6, 0, [group]]],
                }
            ],
        )
        try:
            (employee,) = call(
                admin,
                "hr.employee",
                "create",
                vals_list=[{"name": "Receipt fixture " + tag, "company_id": company}],
            )
            monkeypatch.setenv("ORIGINALS_FIXTURE_OPERATOR", login)
            monkeypatch.setenv("ORIGINALS_FIXTURE_PASSWORD", password)
            settings = {
                "login_env": "ORIGINALS_FIXTURE_OPERATOR",
                "password_env": "ORIGINALS_FIXTURE_PASSWORD",
                "manifest": "manifest.jsonl",
                "directory": "files",
            }
            doc = {
                "source_system": "fixture",
                "source_key": tag,
                "name": "Sample expense",
                "company_id": company,
                "employee_id": employee,
                "company_currency_id": currency,
                "date": "2025-03-01",
                "paid_by": "employee",
                "state": "draft",
                "amount_company": "0",
                "receipts": receipts,
            }
            with originals.browser(target, settings) as (operator, _):
                report = call(
                    operator,
                    "hr.expense.history",
                    "restore_original",
                    original=json.dumps(doc),
                )
                rows = call(
                    operator,
                    originals.RECEIPT,
                    "search_read",
                    domain=[["report_id", "=", report]],
                    fields=["id", "source_key"],
                    limit=3,
                    load=None,
                )
                ids = {r["source_key"]: r["id"] for r in rows}
            (tmp_path / "files").mkdir()
            manifest = []
            for receipt in receipts:
                key = receipt["key"]
                (tmp_path / "files" / key).write_bytes(blobs[key])
                manifest.append(
                    {
                        "model": originals.RECEIPT,
                        "company": company,
                        "source_system": "fixture",
                        "report_key": tag,
                        "receipt_key": key,
                        "owner_id": ids[key],
                        "sha256": receipt["sha256"],
                        "size": receipt["size"],
                        "file": key,
                    }
                )
            (tmp_path / "manifest.jsonl").write_text(
                "\n".join(map(json.dumps, manifest))
            )
            project = tmp_path / "fixture.yaml"
            project.write_text(
                yaml.safe_dump(
                    {
                        "source_id": "fixture",
                        "companies": [{"target": company}],
                        "target": target,
                        "original_files": settings,
                    }
                )
            )
            real_rpc = originals.receipt_rpc
            original_path = tmp_path / "files" / "large"
            with original_path.open("r+b") as stream:
                stream.write(b"y")
            with pytest.raises(MigrationError, match="SHA-256"):
                dispatch("restore-originals", project)
            with original_path.open("r+b") as stream:
                stream.write(b"x")

            def lose_first_ack(*args, **kw):
                result = real_rpc(*args, **kw)
                if args[2] == "restore_upload":
                    monkeypatch.setattr(originals, "receipt_rpc", real_rpc)
                    raise httpx.ReadError("simulated interruption after native commit")
                return result

            monkeypatch.setattr(originals, "receipt_rpc", lose_first_ack)
            with pytest.raises(MigrationError, match="Resume"):
                dispatch("restore-originals", project)
            resumed = dispatch("restore-originals", project)
            assert resumed["existing"] == 1 and resumed["verified"] == 2
            assert resumed["bytes"] == len(blobs["large"])
            assert dispatch("restore-originals", project)["existing"] == 2
        finally:
            call(admin, "res.users", "write", ids=[uid], vals={"active": False})
