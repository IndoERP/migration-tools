import pytest
import yaml
from test_engine import project as _project_fixture

from erp_migrate import engine
from erp_migrate.mapping import MigrationError

project = _project_fixture


def test_expected_counts_and_grouped_destination_totals(project):
    path, config, _, server = project
    config["acceptance"] = {
        "companies": {
            1: {"invoices": {"count": 0}},
            2: {
                "invoices": {
                    "count": 1,
                    "groups": [{"by": ["partner_id/id"], "sum": ["amount"]}],
                }
            },
        }
    }
    path.write_text(yaml.safe_dump(config))
    dry = engine.run("dry-run", path)
    assert dry["acceptance"]["1/invoices"]["source"] == 0
    assert not server.loads
    engine.run("apply", path)
    report = engine.run("reconcile", path)["acceptance"]["2/invoices"]
    assert report["source"] == report["destination"] == report["expected"] == 1
    totals = report["groups"][0]["totals"]
    assert totals[0]["key"][0].startswith("__import__.mig_")
    assert totals[0]["destination"] == totals[0]["source"] == {"amount": "12.00"}


@pytest.mark.parametrize(
    "contract,pattern",
    [
        (
            {"companies": {"1": {"invoices": {"count": 1}}}},
            "expected 1 records; selected 0",
        ),
        (
            {
                "companies": {
                    "2": {
                        "invoices": {
                            "count": 1,
                            "groups": [{"by": ["missing"], "sum": ["amount"]}],
                        }
                    }
                }
            },
            "must be mapped",
        ),
        ({"companies": {"999": {"invoices": {"count": 1}}}}, "Invalid acceptance"),
        ({"companies": {"2": {"unknown": {"count": 0}}}}, "missing or inactive"),
    ],
)
def test_required_evidence_blocks_cutover(project, contract, pattern):
    path, config, _, server = project
    config["acceptance"] = contract
    path.write_text(yaml.safe_dump(config))
    with pytest.raises(MigrationError, match=pattern):
        engine.run("apply", path)
    assert not server.loads
