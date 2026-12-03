import csv
import shutil
from pathlib import Path

import pytest

from erp_migrate import engine
from erp_migrate.mapping import MigrationError


class Directory:
    """Synthetic JSON-2 directory, including archived and company visibility."""

    relations = {  # noqa: RUF012 -- read-only model fixture
        "hr.employee": {
            "company_id": "res.company",
            "parent_id": "hr.employee",
            "department_id": "hr.department",
            "job_id": "hr.job",
        },
        "hr.department": {
            "company_id": "res.company",
            "parent_id": "hr.department",
            "manager_id": "hr.employee",
        },
        "hr.job": {"company_id": "res.company", "department_id": "hr.department"},
    }

    def __init__(self):
        self.external = {}
        self.data = {}
        self.writes = 0
        self.fail_repair = False

    def fields(self, co, model):
        meta = {"name": {"type": "char"}, "active": {"type": "boolean"}}
        if model == "hr.employee":
            meta.update({k: {"type": "char"} for k in ("work_phone", "work_email")})
        meta.update(
            {
                f: {"type": "many2one", "relation": dest}
                for f, dest in self.relations[model].items()
            }
        )
        return meta

    def rights(self, co, model):
        return True

    def ids(self, co, model, xids):
        return {
            x: self.external[(model, x)] for x in xids if (model, x) in self.external
        }

    def records(self, co, model, ids, fields):
        if model == "res.company":
            return {i: {"id": i} for i in ids}
        return {
            i: {k: self.data[(model, i)].get(k, False) for k in ["id", *fields]}
            for i in ids
        }

    def call(self, co, model, method, payload, key=None):
        assert method == "search_read" and model == "hr.employee"
        return sorted(
            (
                r
                for (m, i), r in self.data.items()
                if m == model
                and r.get("company_id") == co
                and i > payload["domain"][1][2]
            ),
            key=lambda r: r["id"],
        )[: payload["limit"]]

    def load(self, co, model, cols, rows, key):
        self.writes += 1
        ids = []
        for xid, *values in rows:
            rid = self.external.setdefault((model, xid), len(self.external) + 1)
            record = self.data.setdefault((model, rid), {"id": rid})
            for col, v in zip(cols, values, strict=True):
                field, _, path = col.partition("/")
                if path:
                    v = (
                        (
                            self.external[(self.relations[model][field], v)]
                            if path == "id"
                            else int(v)
                        )
                        if v
                        else False
                    )
                if field == "active":
                    v = v.lower() == "true"
                record[field] = v
            ids.append(rid)
        if self.fail_repair and cols == ["parent_id/id"]:
            self.fail_repair = False
            raise MigrationError("Lost reply after link commit")
        return ids, 0


@pytest.fixture
def directory(tmp_path, monkeypatch):
    fixture = Path(__file__).resolve().parents[1] / "examples" / "employees"
    shutil.copytree(fixture, tmp_path, dirs_exist_ok=True)
    path = tmp_path / "project.yaml"
    server = Directory()
    monkeypatch.setattr(engine, "Target", lambda _: server)
    return path, server


def edit(path, name, changes):
    table = path.parent / (name + ".csv")
    with table.open(newline="") as f:
        reader = csv.DictReader(f)
        header = reader.fieldnames
        rows = list(reader)
    for row in rows:
        row.update(changes.get(row["id"], {}))
    with table.open("w", newline="") as f:
        writer = csv.DictWriter(f, fieldnames=header)
        writer.writeheader()
        writer.writerows(rows)


def test_repair_recovery_and_directory_privacy(directory):
    path, server = directory
    server.fail_repair = True
    with pytest.raises(MigrationError, match="after link commit"):
        engine.run("apply", path)
    engine.run("resume", path)
    writes = server.writes
    report = engine.run("reconcile", path)
    assert report["employee_directory"]["1/employees/parent_id"] == {
        "references": 2,
        "records": 3,
    }
    employees = [r for (m, i), r in server.data.items() if m == "hr.employee"]
    inactive = next(r for r in employees if not r["active"])
    lead = server.data[("hr.employee", inactive["parent_id"])]
    assert server.data[("hr.employee", lead["parent_id"])]["company_id"] == 1
    assert len(employees) == 4
    assert all(
        set(r)
        <= {
            "id",
            "name",
            "active",
            "work_email",
            "work_phone",
            "department_id",
            "job_id",
            "parent_id",
            "company_id",
        }
        for r in employees
    )
    engine.run("apply", path)
    assert server.writes == writes


@pytest.mark.parametrize(
    ("table", "change", "message"),
    [
        ("employees", {"102": {"parent_id": "99999"}}, "absent from this company"),
        ("employees", {"101": {"parent_id": "103"}}, "cyclic parent hierarchy"),
        ("departments", {"10": {"parent_id": "20"}}, "cyclic parent hierarchy"),
        ("departments", {"10": {"manager_id": "201"}}, "absent from this company"),
        (
            "employees",
            {"103": {"work_email": "Example.Two@migration.invalid"}},
            "duplicate work email",
        ),
        ("employees", {"103": {"id": "102"}}, "Duplicate source key"),
    ],
)
def test_missing_ambiguous_or_cross_company_stops_before_load(
    directory, table, change, message
):
    path, server = directory
    edit(path, table, change)
    with pytest.raises(MigrationError, match=message):
        engine.run("apply", path)
    assert not server.writes


def test_preexisting_employee_cannot_be_silently_adopted(directory):
    path, server = directory
    server.data["hr.employee", 777] = {
        "id": 777,
        "company_id": 1,
        "work_email": " EXAMPLE.ONE@migration.invalid ",
    }
    with pytest.raises(MigrationError, match="ambiguous destination identity"):
        engine.run("apply", path)
    assert not server.writes


def test_single_company_scope_and_manual_manager_drift(directory):
    path, server = directory
    engine.run("apply", path, company=1)
    assert all(v.get("company_id") == 1 for v in server.data.values())
    unchanged = server.writes
    row = next(
        r
        for (m, i), r in server.data.items()
        if m == "hr.employee" and r["active"] is False
    )
    row["parent_id"] = False
    with pytest.raises(MigrationError, match="organization differs"):
        engine.run("resume", path, company=1)
    assert server.writes == unchanged


def test_shared_email_opt_in_preserves_stable_identities_and_detects_foreign_employee(
    directory,
):
    path, server = directory
    with path.open("a") as f:
        f.write("\nemployee_directory: {allow_shared_work_emails: true}\n")
    edit(path, "employees", {"103": {"work_email": "EXAMPLE.TWO@migration.invalid"}})
    engine.run("apply", path)
    writes = server.writes
    matching = [
        row
        for (model, _), row in server.data.items()
        if model == "hr.employee"
        and (row.get("work_email") or "").lower() == "example.two@migration.invalid"
    ]
    assert len(matching) == 2
    engine.run("resume", path)
    engine.run("reconcile", path)
    assert server.writes == writes
    server.data["hr.employee", 777] = {
        "id": 777,
        "company_id": 1,
        "work_email": "example.two@migration.invalid",
    }
    with pytest.raises(MigrationError, match="ambiguous destination identity"):
        engine.run("resume", path)
    assert server.writes == writes
