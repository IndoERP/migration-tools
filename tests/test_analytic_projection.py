import json
from decimal import Decimal

import pytest

from erp_migrate import cli
from erp_migrate.analytic_projection import project_distribution
from erp_migrate.mcp_server import make_server

ACCOUNTS = {1: (110, 7), 2: (103, 8), 3: (105, 7), 4: (106, 8)}


def test_independent_axes_keep_each_full_booked_amount():
    projected = project_distribution({"1": 100, "2": 100}, ACCOUNTS)
    assert projected == {"103,110": "100"}
    amount = Decimal("123.45")
    for target in ("110", "103"):
        assert (
            sum(
                amount * Decimal(pct) / 100
                for key, pct in projected.items()
                if target in key.split(",")
            )
            == amount
        )


def test_explicit_joint_shares_and_six_decimal_splits_are_preserved():
    assert project_distribution(
        {"2,1": Decimal("60.999999"), "3,4": "39.000001"}, ACCOUNTS
    ) == {"103,110": "60.999999", "105,106": "39.000001"}
    assert project_distribution({"1": "100.0000000"}, ACCOUNTS) == {"110": "100"}
    assert project_distribution({}, {}) == {}


@pytest.mark.parametrize(
    ("raw", "error"),
    [
        ({"1": 100, "3": 100}, "unique full joint"),
        ({"1": 40, "3": 60, "2": 50, "4": 50}, "unique full joint"),
        ({"1": 200}, "at most 100"),
        ({"1": 99}, "unique full joint"),
        ({"2,1": 50, "1,2": 50}, "repeated"),
        ({"3,1": 100}, "repeats"),
        ({"1,1": 100}, "repeats"),
        ({"001": 100}, "canonical"),
        ({"-1": 100}, "canonical"),
        ({"1": "NaN"}, "at most 100"),
        ({"1": True}, "Invalid analytic percentage"),
        ({"1": "1e-99999999"}, "six decimal"),
        ({"1": "50.0000001", "2": "49.9999999"}, "six decimal"),
        ({"9": 100}, "Missing scoped"),
    ],
)
def test_ambiguous_invalid_or_unmapped_source_is_rejected(raw, error):
    with pytest.raises(ValueError, match=error):
        project_distribution(raw, ACCOUNTS)


@pytest.fixture
def project(tmp_path):
    project = tmp_path / "migration.yaml"
    project.write_text(
        "analytic_projection:\n  source_company: 7\n  target_company: 91\n"
        "  crosswalk: crosswalk.json\n  input: source.jsonl\n  output: projected.jsonl\n"
    )
    (tmp_path / "crosswalk.json").write_text(
        json.dumps(
            {
                "source_company": 7,
                "target_company": 91,
                "accounts": [
                    {"source_account": s, "target_account": t, "source_root_plan": p}
                    for s, (t, p) in ACCOUNTS.items()
                ],
            }
        )
    )
    (tmp_path / "source.jsonl").write_text(
        '{"source_id":9,"source_company":7,"distribution":{"1":100,"2":100}}\n'
    )
    return project


def test_cli_projects_atomically_and_is_repeatable(project, capsys):
    output = project.parent / "projected.jsonl"
    assert cli.main(["-p", str(project), "--company", "91", "prepare-analytic"]) == 0
    assert json.loads(capsys.readouterr().out)["records"] == 1
    expected = output.read_bytes()
    assert json.loads(expected) == {
        "source_id": 9,
        "source_company": 7,
        "target_company": 91,
        "distribution": {"103,110": "100"},
    }
    assert cli.dispatch("prepare-analytic", project)["ok"]
    assert output.read_bytes() == expected
    source = project.parent / "source.jsonl"
    source.write_text(
        source.read_text()
        + '{"source_id":10,"source_company":7,"distribution":{"1":10}}\n'
    )
    assert cli.main(["-p", str(project), "prepare-analytic"]) == 1
    assert "input line 2" in capsys.readouterr().out
    assert output.read_bytes() == expected


@pytest.mark.parametrize(
    "mode",
    [
        "wrong company",
        "foreign line",
        "foreign map",
        "alias",
        "overwrites input",
        "duplicate JSON",
        "duplicate line",
        "escapes directory",
        "absent distribution",
    ],
)
def test_project_rejects_scoping_aliases_and_input_corruption(project, mode):
    source = project.parent / "source.jsonl"
    crosswalk = project.parent / "crosswalk.json"
    if mode == "foreign line":
        source.write_text(
            source.read_text().replace('"source_company":7', '"source_company":17')
        )
    if mode == "foreign map":
        crosswalk.write_text(
            crosswalk.read_text().replace('"target_company": 91', '"target_company": 7')
        )
    if mode == "alias":
        crosswalk.write_text(
            crosswalk.read_text().replace(
                '"target_account": 110', '"target_account": 103'
            )
        )
    if mode == "overwrites input":
        project.write_text(
            project.read_text().replace("projected.jsonl", "source.jsonl")
        )
    if mode == "duplicate JSON":
        source.write_text(
            source.read_text().replace('"1":100,"2":100', '"1":90,"1":100')
        )
    if mode == "duplicate line":
        source.write_text(source.read_text() * 2)
    if mode == "escapes directory":
        project.write_text(
            project.read_text().replace("projected.jsonl", "../projected.jsonl")
        )
    if mode == "absent distribution":
        source.write_text('{"source_id":9,"source_company":7}')
    with pytest.raises(ValueError):
        cli.dispatch(
            "prepare-analytic", project, company=1 if mode == "wrong company" else 91
        )
    assert not (project.parent / "projected.jsonl").exists()


@pytest.mark.anyio
async def test_mcp_uses_project_bound_to_selected_company(project):
    server = make_server(project, 91)
    tools = {t.name: t for t in await server.list_tools()}
    assert not tools["prepare_analytic"].annotations.readOnlyHint
    await server.call_tool("prepare_analytic", {})
    assert json.loads((project.parent / "projected.jsonl").read_text())[
        "distribution"
    ] == {"103,110": "100"}
