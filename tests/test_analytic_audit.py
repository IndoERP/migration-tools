import json

import pytest
import yaml

from erp_migrate import analytic_audit, cli
from erp_migrate.mapping import MigrationError
from erp_migrate.mcp_server import make_server


@pytest.fixture
def setup(tmp_path, monkeypatch):
    date = "2025-01-01"
    point = {"date": date, "name": "Goods", "unit_amount": "2", "amount": "-101.25"}
    original = dict(
        id=1,
        source_item=11,
        source_company=7,
        source_axis=31,
        source_account=36,
        source_partner=None,
        **point,
    )
    item = {
        "source_company": 7,
        "source_item": 11,
        "date": date,
        "parent_state": "posted",
        "source_account": 36,
        "balance": "101.25",
        "facts": [original, dict(original, id=2, source_axis=32)],
    }
    target_row = dict(
        id=5,
        company_id=9,
        move_line_id=101,
        active=True,
        sealed=True,
        general_account_id=37,
        partner_id=None,
        dimension_ids=[15, 16],
        **point,
    )
    dimensions = {
        15: {"id": 15, "line_id": 5, "company_id": 9, "account_id": 51},
        16: {"id": 16, "line_id": 5, "company_id": 9, "account_id": 52},
    }

    class ReadOnly:
        def __init__(self, config):
            pass

        def records(self, company, model, ids, fields):
            assert company == 9
            if model == "account.move.line":
                assert ids == [101]
                return {
                    101: {
                        "id": 101,
                        "account_id": 37,
                        "company_id": 9,
                        "parent_state": "posted",
                        "date": date,
                        "balance": "101.25",
                    }
                }
            assert model == "account.analytic.line.dimension"
            return {i: dimensions[i] for i in ids}

        def call(self, company, model, method, body):
            assert (company, model, method) == (
                9,
                "account.analytic.line",
                "search_read",
            )
            assert ["company_id", "=", 9] in body["domain"]
            assert ["move_line_id", "in", [101]] in body["domain"]
            return [target_row]

    monkeypatch.setattr(analytic_audit, "Target", ReadOnly)
    project = tmp_path / "project.yaml"
    project.write_text(
        yaml.safe_dump(
            {
                "version": 1,
                "analytic_audit": {
                    "source_company": 7,
                    "target_company": 9,
                    "input": "source.jsonl",
                    "crosswalk": "ids.json",
                    "output": "report.jsonl",
                },
            }
        )
    )
    (tmp_path / "ids.json").write_text(
        json.dumps(
            {
                "source_company": 7,
                "target_company": 9,
                "accounts": [
                    {"source_account": 31, "target_account": 51, "source_root_plan": 4},
                    {"source_account": 32, "target_account": 52, "source_root_plan": 8},
                ],
                "partners": [],
                "general_accounts": [[36, 37]],
                "journal_items": [[11, 101]],
            }
        )
    )

    def run():
        (tmp_path / "source.jsonl").write_text(json.dumps(item) + "\n")
        result = cli.dispatch("audit-analytic", project, company=9)
        return result, json.loads((tmp_path / "report.jsonl").read_text())

    return project, item, target_row, dimensions, run


def test_one_economic_fact_matches_two_distinct_plan_observations(setup):
    _, _, _, _, run = setup
    result, row = run()
    assert result["matched"]
    assert result["counts"]["verified"] == 2
    assert row["native_economic_amount"] == row["source_signed_journal"] == "-101.25"
    assert [(p["target_fact"], p["target_dimension"]) for p in row["pairs"]] == [
        (5, 15),
        (5, 16),
    ]


def test_repeated_source_amount_and_shifted_axis_are_never_claimed(setup):
    _, item, _, _, run = setup
    item["facts"][1]["source_axis"] = 31
    result, row = run()
    assert not result["matched"]
    assert result["counts"]["ambiguous"] == 2
    assert row["unpaired_native_dimensions"] == [15, 16]
    assert all("target_dimension" not in p for p in row["pairs"])
    assert [v["difference"] for v in row["dimensions"]] == ["-101.25", "101.25"]


@pytest.mark.parametrize(
    "field,value", [("date", "2024-12-31"), ("unit_amount", "1.5"), ("name", "Other")]
)
def test_equal_money_does_not_confer_identity(setup, field, value):
    _, item, _, _, run = setup
    item["facts"][0][field] = value
    result, row = run()
    assert not result["matched"] and result["counts"]["unmatched_axis_totals"] == 0
    assert [r["status"] for r in row["pairs"]] == ["unmatched", "verified"]


@pytest.mark.parametrize(
    "bad",
    [
        "sealed",
        "company",
        "crosswalk",
        "duplicate",
        "pending",
        "owner",
        "unbalanced",
        "scope",
    ],
)
def test_invalid_evidence_preserves_previous_complete_report(setup, bad):
    project, item, native, dimensions, run = setup
    _, first = run()
    if bad == "sealed":
        native["sealed"] = False
    if bad == "company":
        item["facts"][1]["source_company"] = 10
    if bad == "crosswalk":
        item["facts"][0]["source_axis"] = 1000
    if bad == "duplicate":
        item["facts"][1]["id"] = 1
    if bad == "pending":
        item["parent_state"] = "draft"
    if bad == "owner":
        dimensions[15]["line_id"] = 91
    if bad == "unbalanced":
        item["balance"] = "500"
    if bad == "scope":
        item["source_company"] = 99
    with pytest.raises(MigrationError):
        run()
    assert json.loads((project.parent / "report.jsonl").read_text()) == first


@pytest.mark.anyio
async def test_local_mcp_emits_same_scoped_report(setup):
    project, _, _, _, run = setup
    run()
    server = make_server(project, 9)
    tools = {v.name: v for v in await server.list_tools()}
    assert not tools["audit_analytic"].annotations.readOnlyHint
    report = project.parent / "report.jsonl"
    prior = report.read_bytes()
    report.unlink()
    await server.call_tool("audit_analytic", {})
    assert report.read_bytes() == prior


def test_incomplete_economic_amount_is_visible_even_if_axes_move_together(setup):
    _, _, fact, _, run = setup
    fact["amount"] = "-80.25"
    result, row = run()
    assert not result["matched"]
    assert (
        result["counts"]["unmatched_economic_totals"],
        result["counts"]["unmatched_axis_totals"],
    ) == (1, 2)
    assert row["native_economic_amount"] == "-80.25"


def test_equal_plan_sum_can_have_no_one_to_one_observation(setup):
    _, item, fact, dims, _ = setup
    target_facts = []
    for tid, amount in [(5, "-80"), (7, "-21.25")]:
        target_facts.append(
            {**fact, "id": tid, "dimension_ids": [tid + 10], "amount": amount}
        )
    dims[17] = {**dims[15], "id": 17, "line_id": 7}
    item["facts"] = item["facts"][:1]
    journal = {
        "id": 101,
        "date": item["date"],
        "account_id": 37,
        "balance": "101.25",
        "company_id": 9,
        "parent_state": "posted",
    }
    report = analytic_audit.compare(
        item, journal, target_facts, dims, (7, 9), {31: (51, 4)}, {36: 37}, {}
    )
    assert report["dimensions"][0]["difference"] == "0.00"
    assert report["pairs"][0]["status"] == "unmatched"
    assert report["unpaired_native_dimensions"] == [15, 17]


def test_empty_batch_does_not_replace_prior_report(setup):
    project, _, _, _, run = setup
    run()
    result = project.parent / "report.jsonl"
    previous = result.read_bytes()
    (project.parent / "source.jsonl").write_text("")
    with pytest.raises(MigrationError, match="at least one"):
        cli.dispatch("audit-analytic", project, company=9)
    assert result.read_bytes() == previous
