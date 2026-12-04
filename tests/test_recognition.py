from copy import deepcopy
from dataclasses import replace

import pytest

from erp_migrate.mapping import MigrationError
from erp_migrate.recognition import (
    IssuedRecognition,
    RecognitionPeriod,
    adopt_issued_recognition,
)

PLAN = IssuedRecognition("s.schedule", 3, "open", "-100", "-60", 7, 11, 12)
PERIODS = [
    RecognitionPeriod("s.first", 14, "2024-01-15", "40", True),
    RecognitionPeriod("s.next", 15, "2024-04-30", "60", False),
]


class Target:
    def __init__(self):
        self.progress = 1
        self.calls = 0
        self.alias = {"s.schedule": 3, "s.first": 14, "s.next": 15, "s.income": 16}
        self.proof = {}
        self.missing = False

    def ids(self, company, model, keys):
        assert company == 8
        return {k: self.alias[k] for k in keys if k in self.alias}

    def call(self, company, model, method, body, key):
        assert (company, model, method) == (
            8,
            "account.recurring.entry",
            "action_adopt_issued_schedule",
        )
        assert body["ids"] == [3] and body["origin_refs"] == ["s.income"]
        self.calls += 1
        self.proof = {
            "schedule": body["schedule_ref"],
            "original_state": body["original_state"],
            "original_posted": body["posted_count"],
            "nominal_periods": body["nominal_periods"],
            "signed_basis": body["original_basis"],
            "signed_remaining": body["original_remaining"],
            "issued_debit": 11,
            "issued_credit": 12,
            "moves": body["move_refs"],
            "dates": body["dates"],
            "amounts": body["amounts"],
            "origins": ["s.income"],
        }

    def records(self, company, model, ids, fields):
        p = self.progress
        if model == "account.recurring.entry":
            return {
                3: {
                    "company_id": 8,
                    "currency_id": 4,
                    "journal_id": 13,
                    "state": "running" if p == 1 else "done",
                    "posted_periods": p,
                    "last_move_id": 14 if p == 1 else 15,
                    "next_date": "2024-04-30" if p == 1 else None,
                    "issued_schedule": deepcopy(self.proof),
                    "issued_origin_ids": [16],
                    "issued_period_ids": [51, 52],
                }
            }
        if model == "account.recurring.period":
            return {
                51 + i: {
                    "entry_id": 3,
                    "sequence": i + 1,
                    "date": v.date,
                    "amount": "500" if self.missing else v.amount,
                    "move_id": v.move_id,
                    "original_posted": v.posted,
                }
                for i, v in enumerate(PERIODS)
            }
        assert model == "account.move"
        return {
            v.move_id: {
                "company_id": 8,
                "currency_id": 4,
                "journal_id": 13,
                "date": v.date,
                "move_type": "entry",
                "state": "posted" if i < p else "draft",
            }
            for i, v in enumerate(PERIODS)
        }


def test_adoption_and_replay_after_actual_posting_keep_the_original_state():
    target = Target()
    for p in (1, 1, 2):
        target.progress = p
        assert adopt_issued_recognition(target, 8, PLAN, PERIODS, {"s.income": 16}) == [
            51,
            52,
        ]
        assert target.proof["original_posted"] == 1


@pytest.mark.parametrize(
    "problem",
    [
        "remaining",
        "sign",
        "duplicate",
        "date",
        "alias",
        "progress",
        "closed",
        "postorder",
        "readback",
    ],
)
def test_wrong_controls_fail_with_no_guessed_origin(problem):
    target = Target()
    plan = PLAN
    periods = PERIODS.copy()
    if problem == "remaining":
        plan = replace(PLAN, remaining="-50")
    if problem == "sign":
        plan = replace(PLAN, remaining="60")
    if problem == "duplicate":
        periods[1] = replace(periods[1], move_ref=periods[0].move_ref)
    if problem == "date":
        periods[1] = replace(periods[1], date=periods[0].date)
    if problem == "alias":
        target.alias["s.next"] = 500
    if problem == "progress":
        target.progress = 0
    if problem == "closed":
        plan = replace(PLAN, state="closed")
    if problem == "postorder":
        periods = [replace(periods[0], posted=False), replace(periods[1], posted=True)]
    if problem == "readback":
        target.missing = True
    with pytest.raises(MigrationError):
        adopt_issued_recognition(target, 8, plan, periods, {"s.income": 16})
    assert target.calls == int(problem in ("progress", "readback"))


@pytest.mark.anyio
async def test_native_cli_and_local_mcp_use_the_reviewed_input(tmp_path, monkeypatch):
    import json
    from dataclasses import asdict

    import yaml

    from erp_migrate import cli, recognition
    from erp_migrate.mcp_server import make_server

    t = Target()
    monkeypatch.setattr(recognition, "Target", lambda _: t)
    project = tmp_path / "project.yaml"
    data = tmp_path / "recognition.jsonl"
    project.write_text(
        yaml.safe_dump(
            {
                "version": 1,
                "recognition_adoption": {"target_company": 8, "input": data.name},
            }
        )
    )
    row = {
        "target_company": 8,
        "schedule": asdict(PLAN),
        "periods": [asdict(p) for p in PERIODS],
        "origin_items": {"s.income": 16},
    }
    data.write_text(json.dumps(row) + "\n")
    assert (
        cli.dispatch("adopt-recognition", project, company=8)["verified_periods"] == 2
    )
    server = make_server(project, 8)
    tools = {v.name: v for v in await server.list_tools()}
    assert not tools["adopt_recognition"].annotations.readOnlyHint
    await server.call_tool("adopt_recognition", {})
    assert t.calls == 2
    with pytest.raises(MigrationError):
        cli.dispatch("adopt-recognition", project, company=99)
    data.write_text(json.dumps({**row, "target_company": 9}) + "\n")
    with pytest.raises(MigrationError):
        cli.dispatch("adopt-recognition", project, company=8)
    assert t.calls == 2
