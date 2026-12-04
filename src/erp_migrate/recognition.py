"""Adopt existing deferred revenue or expense journals and verify the complete issued schedule."""

from dataclasses import dataclass
from decimal import Decimal, localcontext
from pathlib import Path
from uuid import uuid4

from .analytic_projection import _json
from .issued_installments import _amount, _date, _same_amount
from .mapping import MigrationError, load_project
from .payment_history import _resolve
from .target import Target


@dataclass(frozen=True)
class RecognitionPeriod:
    move_ref: str
    move_id: int
    date: str
    amount: str
    posted: bool


@dataclass(frozen=True)
class IssuedRecognition:
    schedule_ref: str
    schedule_id: int
    state: str
    basis: str
    remaining: str
    nominal_periods: int
    debit_account: int
    credit_account: int


def adopt_issued_recognition(target, company, schedule, periods, origin_items):
    """Bind a previously staged header and return stable period IDs after native readback."""
    periods = list(periods)
    if (
        not isinstance(schedule, IssuedRecognition)
        or not isinstance(origin_items, dict)
        or not 1 <= len(periods) <= 1000
    ):
        raise MigrationError(
            "A recognition header and its complete issued periods are required"
        )
    if any(
        type(i) is not int or i <= 0
        for i in (
            company,
            schedule.schedule_id,
            schedule.nominal_periods,
            schedule.debit_account,
            schedule.credit_account,
        )
    ):
        raise MigrationError(
            "Invalid recognition header identity, nominal count or account"
        )
    if any(
        not isinstance(p, RecognitionPeriod) or type(p.posted) is not bool
        for p in periods
    ):
        raise MigrationError("A recognition period requires its original posting state")
    aliases = [p.move_ref for p in periods]
    ids = [p.move_id for p in periods]
    dates = [_date(p.date) for p in periods]
    amounts = [Decimal(_amount(p.amount)) for p in periods]
    basis = Decimal(_amount(schedule.basis))
    remaining = Decimal(_amount(schedule.remaining))
    posted = sum(p.posted for p in periods)
    with localcontext() as ctx:
        ctx.prec = 70
        period_total = sum(amounts)
        unposted_total = sum(amounts[posted:])
    if (
        schedule.nominal_periods > 1000
        or len(origin_items) > 1000
        or schedule.state not in ("open", "closed", "disabled")
        or schedule.state == "closed"
        and posted != len(periods)
        or schedule.debit_account == schedule.credit_account
        or any(a <= 0 for a in amounts)
        or dates != sorted(set(dates))
        or [p.posted for p in periods]
        != [True] * posted + [False] * (len(periods) - posted)
        or period_total != basis.copy_abs()
        or remaining.copy_abs() != unposted_total
        or remaining != 0
        and basis.is_signed() != remaining.is_signed()
        or len(set(aliases)) != len(aliases)
        or len(set(ids)) != len(ids)
        or len(set(origin_items.values())) != len(origin_items)
    ):
        raise MigrationError(
            "The dated issued periods do not reconcile to the original signed recognition schedule"
        )
    _resolve(
        target,
        company,
        "account.recurring.entry",
        [(schedule.schedule_ref, schedule.schedule_id)],
    )
    _resolve(target, company, "account.move", zip(aliases, ids, strict=True))
    _resolve(target, company, "account.move.line", origin_items.items())
    model = "account.recurring.entry"
    target.call(
        company,
        model,
        "action_adopt_issued_schedule",
        {
            "ids": [schedule.schedule_id],
            "schedule_ref": schedule.schedule_ref,
            "move_refs": aliases,
            "dates": dates,
            "amounts": [str(x) for x in amounts],
            "posted_count": posted,
            "original_state": schedule.state,
            "original_basis": str(basis),
            "original_remaining": str(remaining),
            "nominal_periods": schedule.nominal_periods,
            "issued_debit_account_id": schedule.debit_account,
            "issued_credit_account_id": schedule.credit_account,
            "origin_refs": sorted(origin_items),
        },
        str(uuid4()),
    )
    fields = [
        "company_id",
        "currency_id",
        "journal_id",
        "state",
        "posted_periods",
        "last_move_id",
        "next_date",
        "issued_schedule",
        "issued_period_ids",
        "issued_origin_ids",
    ]
    header = target.records(company, model, [schedule.schedule_id], fields)[
        schedule.schedule_id
    ]
    evidence = header["issued_schedule"] or {}
    if (
        header["company_id"] != company
        or sorted(header["issued_origin_ids"]) != sorted(origin_items.values())
        or evidence.get("schedule") != schedule.schedule_ref
        or evidence.get("original_state") != schedule.state
        or evidence.get("original_posted") != posted
        or evidence.get("nominal_periods") != schedule.nominal_periods
        or not _same_amount(evidence.get("signed_basis"), basis)
        or not _same_amount(evidence.get("signed_remaining"), remaining)
        or (evidence.get("issued_debit"), evidence.get("issued_credit"))
        != (schedule.debit_account, schedule.credit_account)
        or evidence.get("moves") != aliases
        or evidence.get("dates") != dates
        or evidence.get("origins") != sorted(origin_items)
        or not isinstance(evidence.get("amounts"), list)
        or len(evidence["amounts"]) != len(amounts)
        or any(
            not _same_amount(a, b)
            for a, b in zip(evidence["amounts"], amounts, strict=True)
        )
    ):
        raise MigrationError("The retained recognition evidence or source items differ")
    rows = {}
    journals = {}
    for start in range(0, len(periods), 100):
        chunk = header["issued_period_ids"][start : start + 100]
        rows.update(
            target.records(
                company,
                "account.recurring.period",
                chunk,
                [
                    "entry_id",
                    "sequence",
                    "date",
                    "amount",
                    "move_id",
                    "original_posted",
                ],
            )
        )
        journals.update(
            target.records(
                company,
                "account.move",
                ids[start : start + 100],
                [
                    "company_id",
                    "currency_id",
                    "journal_id",
                    "date",
                    "move_type",
                    "state",
                ],
            )
        )
    if (
        len(header["issued_period_ids"]) != len(periods)
        or len(rows) != len(periods)
        or set(journals) != set(ids)
    ):
        raise MigrationError(
            "Recognition period or original journal identities are missing"
        )
    current = header["posted_periods"]
    if (
        type(current) is not int
        or not posted <= current <= len(periods)
        or (schedule.state == "disabled" and current != posted)
        or (header["last_move_id"] or None) != (ids[current - 1] if current else None)
    ):
        raise MigrationError(
            "The recognition schedule's current posting progress differs"
        )
    operational = (
        "disabled"
        if schedule.state == "disabled"
        else ("done" if current == len(periods) else "running")
    )
    if header["state"] != operational or (header["next_date"] or None) != (
        dates[current] if operational == "running" else None
    ):
        raise MigrationError("The next recognition date or lifecycle differs")
    ordered = sorted(rows, key=lambda i: rows[i]["sequence"])
    for index, (pid, expected) in enumerate(zip(ordered, periods, strict=True)):
        row = rows[pid]
        move = journals[expected.move_id]
        if (
            row["entry_id"] != schedule.schedule_id
            or row["sequence"] != index + 1
            or row["date"] != expected.date
            or row["move_id"] != expected.move_id
            or row["original_posted"] is not expected.posted
            or not _same_amount(row["amount"], expected.amount)
            or (
                move["company_id"],
                move["currency_id"],
                move["journal_id"],
                move["date"],
                move["move_type"],
                move["state"],
            )
            != (
                company,
                header["currency_id"],
                header["journal_id"],
                expected.date,
                "entry",
                "posted" if index < current else "draft",
            )
        ):
            raise MigrationError(
                "The recognition period differs from its original journal"
            )
    return ordered


def restore(project, company=None):
    """Replay reviewed recognition schedules in the selected local project's company."""
    project = Path(project).resolve()
    cfg = load_project(project)
    opts = cfg.get("recognition_adoption")
    if (
        not isinstance(opts, dict)
        or type(opts.get("target_company")) is not int
        or opts["target_company"] <= 0
    ):
        raise MigrationError(
            "A recognition_adoption section with a target company is required"
        )
    scope = opts["target_company"]
    if company is not None and scope != company:
        raise MigrationError("Select the company's configured recognition project")
    path = opts.get("input")
    if not isinstance(path, str) or not path:
        raise MigrationError("A frozen recognition input path is required")
    path = (project.parent / path).resolve()
    if path == project or not path.is_relative_to(project.parent):
        raise MigrationError(
            "Recognition input must be a separate file inside the project"
        )
    target = Target(cfg.get("target", {}))
    seen = set()
    periods = 0
    with path.open(encoding="utf-8") as source:
        for index, line in enumerate(source, 1):
            try:
                row = _json(line)
                if (
                    not isinstance(row, dict)
                    or type(row.get("target_company")) is not int
                    or row["target_company"] != scope
                ):
                    raise MigrationError(
                        "Recognition schedule has a different target company"
                    )
                schedule = IssuedRecognition(**row["schedule"])
                if schedule.schedule_ref in seen:
                    raise MigrationError("A recognition schedule is repeated")
                seen.add(schedule.schedule_ref)
                records = [RecognitionPeriod(**v) for v in row["periods"]]
                periods += len(
                    adopt_issued_recognition(
                        target, scope, schedule, records, row["origin_items"]
                    )
                )
            except (KeyError, TypeError) as exc:
                raise MigrationError(
                    f"Incomplete recognition evidence on input line {index}"
                ) from exc
    if not seen:
        raise MigrationError("Expected at least one original recognition schedule")
    return {
        "operation": "adopt-recognition",
        "target_company": scope,
        "verified_schedules": len(seen),
        "verified_periods": periods,
    }
