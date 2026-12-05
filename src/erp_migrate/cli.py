"""CLI for the migration engine. Standard output carries one JSON document."""

import argparse
import json
import sys
from pathlib import Path

OPERATIONS = {
    "restore-originals": "Stream and verify original files on their authorized target records.",
    "verify-originals": "Check existing original attachments and their downloads without restoring missing content.",
    "adopt-recognition": "Bind issued deferred recognition schedules to their original journals.",
    "audit-analytic": "Compare issued analytic facts with their live posted economic dimensions.",
    "prepare-analytic": "Project company-scoped analytic allocations from frozen records.",
    "audit-payroll": "Compare booked header controls with rule lines across each source structure.",
    "prepare-payroll": "Prepare a private Odoo 16 payroll rule and tax classification inventory.",
    "prepare-enterprise": "Prepare domain inputs from SAP, Oracle or Dynamics exports.",
    "prepare-trade": "Prepare native sales and purchase obligations from a frozen Odoo source.",
    "inventory": "List entities and installed Odoo modules from a source-only project.",
    "prepare-opening": "Prepare immutable cutover input tables from frozen exports.",
    "discover": "Read available source and target metadata.",
    "map": "Inspect source-to-target mapping candidates and gaps.",
    "plan": "Check the migration plan, keys and dependencies.",
    "dry-run": "Validate and transform data without writing to the target.",
    "apply": "Load the project into the configured target.",
    "resume": "Continue a previously interrupted project.",
    "status": "Read project checkpoints.",
    "reconcile": "Compare migrated records with the ERPForAll target.",
}


def parser():
    cli = argparse.ArgumentParser(prog="erp-migrate")
    cli.add_argument(
        "-p",
        "--project",
        type=Path,
        default=Path("migration.yaml"),
        help="Project YAML (default: migration.yaml)",
    )
    cli.add_argument("--company", type=int, help="Limit to this target company ID")
    cli.add_argument(
        "--kit-graph", type=Path, help="JSON export from erpforall-addon-graph"
    )
    commands = cli.add_subparsers(dest="operation", required=True)
    for name, description in OPERATIONS.items():
        command = commands.add_parser(name, help=description)
        if name == "status":
            command.add_argument("--brief", action="store_true", help="Summarize local receipts without contacting either ERP")
    inspect = commands.add_parser(
        "inspect-source", help="Inspect one source entity before mapping"
    )
    inspect.add_argument("entity", help="Technical source entity or configured alias")
    archive = commands.add_parser("archive", help="Search local historical records")
    archive_commands = archive.add_subparsers(dest="archive_command", required=True)
    search = archive_commands.add_parser("search")
    search.add_argument("query", help="Search text")
    search.add_argument("--limit", type=int, default=50)
    read = archive_commands.add_parser(
        "read", help="Read an archived record and attachment manifest"
    )
    read.add_argument("xid")
    blob = archive_commands.add_parser(
        "blob", help="Extract one attachment to a new local file"
    )
    blob.add_argument("xid")
    blob.add_argument("field")
    blob.add_argument("output", type=Path)
    return cli


def dispatch(
    operation,
    project,
    *,
    company=None,
    kit_graph=None,
    query=None,
    limit=None,
    xid=None,
    field=None,
    output=None,
    entity=None,
    brief=False,
):
    if operation in {"restore-originals", "verify-originals"}:
        from .original_files import restore

        return restore(project, company, verify_only=operation == "verify-originals")
    if operation in ("inventory", "inspect-source"):
        from .source_tools import inspect_project

        return inspect_project(operation, project, entity=entity, company=company)
    if operation in {"audit-payroll", "prepare-payroll"}:
        from .payroll import prepare

        return prepare(project, company, audit=operation == "audit-payroll")
    if operation == "adopt-recognition":
        from .recognition import restore

        return restore(project, company)
    if operation == "audit-analytic":
        from .analytic_audit import audit

        return audit(project, company)
    if operation == "prepare-analytic":
        from .analytic_projection import prepare

        return prepare(project, company)
    if operation == "prepare-enterprise":
        from .exports import prepare

        return prepare(project, company=company)
    if operation == "prepare-trade":
        from .trade import prepare

        return prepare(project, company)
    if operation == "prepare-opening":
        from .business import prepare_opening
        from .mapping import load_project

        return prepare_opening(load_project(project), project.resolve().parent, company)
    from .engine import run

    options = {
        k: v
        for k, v in {
            "company": company,
            "kit_graph": kit_graph,
            "query": query,
            "limit": limit,
            "xid": xid,
            "field": field,
            "output": output,
        }.items()
        if v is not None
    }
    return run(operation, Path(project), brief=brief, **options)


def main(argv=None):
    args = parser().parse_args(argv)
    operation = (
        f"archive {args.archive_command}"
        if args.operation == "archive"
        else args.operation
    )
    try:
        result = dispatch(
            operation,
            args.project,
            company=args.company,
            kit_graph=args.kit_graph,
            query=getattr(args, "query", None),
            limit=getattr(args, "limit", None),
            xid=getattr(args, "xid", None),
            field=getattr(args, "field", None),
            output=getattr(args, "output", None),
            entity=getattr(args, "entity", None),
            brief=getattr(args, "brief", False),
        )
    except (OSError, ValueError, RuntimeError) as exc:
        result = {"version": 1, "operation": operation, "ok": False, "error": str(exc)}
    print(json.dumps(result, ensure_ascii=False, default=str))
    return int(result.get("ok", True) is False)


if __name__ == "__main__":
    sys.exit(main())
