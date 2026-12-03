import csv
import os
import shutil
from pathlib import Path
from urllib.parse import urlsplit
from uuid import uuid4

import pytest
import yaml

from erp_migrate import engine, exports, trade
from erp_migrate.mapping import MigrationError, load_project
from erp_migrate.sources import open_source
from erp_migrate.target import Target

EXAMPLES = Path(__file__).resolve().parents[1] / "examples" / "enterprise"
FAMILIES = ("sap", "oracle", "dynamics")


def _fixture(tmp_path, family):
    directory = tmp_path / family
    shutil.copytree(
        EXAMPLES / family, directory, ignore=shutil.ignore_patterns(".migration-tools")
    )
    return directory / "project.yaml"


@pytest.mark.parametrize("family", FAMILIES)
def test_five_domain_export_rehearsal(tmp_path, family):
    path = _fixture(tmp_path, family)
    result = exports.prepare(path)
    assert result == exports.prepare(path)
    root = Path(result["directory"])
    cfg = load_project(root / "operations.yaml")
    source = open_source(cfg["source"], root)
    stock = list(source.rows("opening_stock", ["quantity", "value", "tracking", "lot"]))
    assert stock == [{"quantity": "3", "value": "30", "tracking": "lot", "lot": "701"}]
    lines = list(source.rows("opening_lines", ["account", "balance", "currency"]))
    assert {r["account"]: r["balance"] for r in lines} == {"101": "30", "102": "-30"}
    assert {r["currency"] for r in lines} == {"501"}
    assert cfg["opening_stock"]["value_accounts"] == {"1": [101]}
    tradecfg = load_project(root / "trade.yaml")
    raw = open_source(tradecfg["source"], root)
    for kind, ordered, done, remaining in (
        ("sale", "product_uom_qty", "qty_delivered", "3"),
        ("purchase", "product_qty", "qty_received", "2"),
    ):
        row = next(
            raw.rows(
                kind + ".order.line", [ordered, done, "qty_invoiced", "price_total"]
            )
        )
        assert str(int(row[ordered]) - int(row[done])) == remaining
        assert row[done] == row["qty_invoiced"]
    cfg = load_project(root / "directory.yaml")
    hr = open_source(cfg["source"], root)
    rows = list(hr.rows("hr.employee", ["id", "active", "parent_id", "company_id"]))
    assert {r["id"]: r["active"] for r in rows} == {"E-1": "true", "E-2": "false"}
    assert rows[0]["parent_id"] == "E-1"
    assert cfg["acceptance"]["companies"][1]["employees"] == {"count": 2}


@pytest.mark.parametrize(
    "case,message",
    [
        ("field", "missing export fields"),
        ("crosswalk", "Missing reviewed accounts"),
        ("quantity", "Returns, negative quantities"),
        ("value", "stock value differs"),
        ("count", "expected 3 rows"),
        ("duplicate", "duplicate or missing source identity"),
    ],
)
def test_gap_blocks_publication(tmp_path, case, message):
    path = _fixture(tmp_path, "sap")
    config = yaml.safe_load(path.read_text())
    settings = config["enterprise_exports"]
    if case == "field":
        settings["tables"] = {"sales": {"columns": {"invoiced": "NotExported"}}}
    if case == "crosswalk":
        del settings["crosswalks"]["1000"]["refs"]["accounts"]["INVENTORY"]
    if case == "count":
        settings["expected_counts"]["1000"]["employees"] = 3
    if case in ("quantity", "value", "duplicate"):
        kind = "sales" if case == "quantity" else "inventory"
        filename = path.parent / (kind + ".csv")
        with filename.open(newline="") as f:
            rows = list(csv.DictReader(f))
        if case == "quantity":
            rows[0]["ExtractFulfilled"] = "9999"
        elif case == "value":
            rows[0]["ExtractValue"] = "900"
        else:
            rows.append(rows[0])
        with filename.open("w", newline="") as f:
            w = csv.DictWriter(f, rows[0].keys())
            w.writeheader()
            w.writerows(rows)
    path.write_text(yaml.safe_dump(config))
    with pytest.raises((MigrationError, ValueError), match=message):
        exports.prepare(path)
    assert not list(
        (path.parent / ".migration-tools" / "enterprise").glob("*/operations.yaml")
    )


@pytest.mark.parametrize("family", FAMILIES)
@pytest.mark.skipif(
    not os.getenv("ERP_ENTERPRISE_TEST_URL"),
    reason="disposable local ERPForAll not configured",
)
def test_five_domain_real_destination(tmp_path, family):
    url = os.environ["ERP_ENTERPRISE_TEST_URL"]
    assert urlsplit(url).hostname in {"127.0.0.1", "localhost", "::1"}
    path = _fixture(tmp_path, family)
    config = yaml.safe_load(path.read_text())
    code = str(config["companies"][0]["source"])
    cfg = {
        "url": url,
        "token_env": "ERP_ENTERPRISE_TEST_TOKEN",
        "database": os.environ["ERP_ENTERPRISE_TEST_DB"],
    }
    target = Target(cfg)
    company = int(os.getenv("ERP_ENTERPRISE_TEST_COMPANY", "1"))
    marker = uuid4().hex[:8].upper()

    def create(model, **values):
        return target.call(
            company, model, "create", {"vals_list": values}, str(uuid4())
        )

    def first(model, domain, fields):
        return target.call(
            company,
            model,
            "search_read",
            {"domain": domain, "fields": fields, "limit": 1, "load": None},
        )[0]

    cur = target.records(company, "res.company", [company], ["currency_id"])[company][
        "currency_id"
    ]
    assert (
        target.records(company, "res.currency", [cur], ["name"])[cur]["name"] == "USD"
    )
    product = first(
        "product.product",
        [["tracking", "=", "lot"], ["type", "=", "consu"], ["is_storable", "=", True]],
        ["id", "uom_id"],
    )
    wh = first("stock.warehouse", [["company_id", "=", company]], ["id"])["id"]
    loc = first(
        "stock.location",
        [["company_id", "=", company], ["usage", "=", "internal"]],
        ["id"],
    )["id"]
    lot = create(
        "stock.lot", name=marker + " LOT", product_id=product["id"], company_id=company
    )
    partner = create("res.partner", name=marker + " Partner", company_id=company)
    journal = create(
        "account.journal", name=marker + " general", code=marker, type="general"
    )
    stock = create(
        "account.account",
        name=marker + " stock",
        code=marker + "1",
        account_type="asset_current",
    )
    equity = create(
        "account.account",
        name=marker + " equity",
        code=marker + "2",
        account_type="equity",
    )
    refs = {
        "accounts": {"INVENTORY": stock, "CLEARING": equity},
        "partners": {"BUYER": partner, "SUPPLIER": partner},
        "products": {"P-100": product["id"]},
        "units": {"EA": product["uom_id"]},
        "currencies": {"USD": cur},
        "locations": {"MAIN": loc},
        "lots": {"L-77": lot},
        "taxes": {},
    }
    config["target"] = cfg
    config["companies"][0]["target"] = company
    config["source_id"] += "-" + marker
    config["enterprise_exports"]["crosswalks"][code].update(
        journal=journal, refs=refs, trade={"warehouse": wh}
    )
    path.write_text(yaml.safe_dump(config))
    hr_file = path.parent / "employees.csv"
    hr_file.write_text(
        hr_file.read_text().replace(
            "@migration.invalid", f".{marker}@migration.invalid"
        )
    )
    artifacts = exports.prepare(path)["projects"]
    for batch in ("operations", "directory"):
        engine.run("dry-run", artifacts[batch])
        engine.run("apply", artifacts[batch])
        engine.run("resume", artifacts[batch])
        actual = engine.run("reconcile", artifacts[batch])
        if batch == "operations":
            assert actual["entities"][f"{company}/opening_lines"]["matched"] == 2
            assert actual["entities"][f"{company}/stock_opening"]["archived"] == 1
        else:
            assert actual["acceptance"][f"{company}/employees"]["destination"] == 2
    sales_and_purchase = trade.prepare(artifacts["trade"])["project"]
    engine.run("dry-run", sales_and_purchase)
    engine.run("apply", sales_and_purchase)
    engine.run("resume", sales_and_purchase)
    actual = engine.run("reconcile", sales_and_purchase)
    for role in ("sale_confirmed_lines", "purchase_confirmed_lines"):
        assert actual["entities"][f"{company}/{role}"]["matched"] == 1
    assert actual["trade_control"]
