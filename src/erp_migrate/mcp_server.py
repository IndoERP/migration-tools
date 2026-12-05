"""Local stdio MCP tools bound to the operator's selected migration project."""

import argparse
from pathlib import Path

from mcp.server.fastmcp import FastMCP
from mcp.types import ToolAnnotations

from .cli import OPERATIONS, dispatch


def make_server(
    project: Path, company: int | None = None, kit_graph: Path | None = None
):
    project = project.resolve()
    server = FastMCP("ERPForAll migration tools")

    def operation_tool(operation: str):
        def invoke() -> dict:
            return dispatch(operation, project, company=company, kit_graph=kit_graph)

        return invoke

    for operation, description in OPERATIONS.items():
        writes = operation in {"apply", "resume", "restore-originals", "adopt-recognition"}
        server.add_tool(
            operation_tool(operation),
            name=operation.replace("-", "_"),
            description=description,
            annotations=ToolAnnotations(
                readOnlyHint=not writes
                and operation
                not in {
                    "prepare-analytic",
                    "audit-analytic",
                    "prepare-opening",
                    "prepare-trade",
                    "prepare-enterprise",
                    "prepare-payroll",
                },
                destructiveHint=writes,
            ),
        )

    @server.tool(annotations=ToolAnnotations(readOnlyHint=True))
    def status_brief() -> dict:
        """Read a compact local handoff: receipt phases, evidence time, scope and next check."""
        return dispatch("status", project, company=company, brief=True)

    @server.tool(annotations=ToolAnnotations(readOnlyHint=True))
    def inspect_source(entity: str) -> dict:
        """Read a source entity's schema, relations and custom fields before mapping."""
        return dispatch("inspect-source", project, company=company, entity=entity)

    @server.tool(annotations=ToolAnnotations(readOnlyHint=True))
    def archive_search(query: str, limit: int = 50) -> dict:
        """Search the locally retained history within the configured company scope."""
        return dispatch(
            "archive search", project, company=company, query=query, limit=limit
        )

    @server.tool(annotations=ToolAnnotations(readOnlyHint=True))
    def archive_read(xid: str) -> dict:
        """Read one archived record including attachment checksums."""
        return dispatch("archive read", project, company=company, xid=xid)

    @server.tool(annotations=ToolAnnotations(readOnlyHint=True))
    def archive_blob(xid: str, field: str) -> dict:
        """Return one archived binary field by its record ID and field name."""
        return dispatch("archive blob", project, company=company, xid=xid, field=field)

    return server


def main(argv=None):
    cli = argparse.ArgumentParser(description="Start local migration MCP over stdio")
    cli.add_argument("--project", required=True, type=Path)
    cli.add_argument(
        "--company", type=int, help="Restrict tools to a target company ID"
    )
    cli.add_argument("--kit-graph", type=Path)
    args = cli.parse_args(argv)
    if not args.project.is_file():
        cli.error("Project YAML file does not exist")
    make_server(args.project, args.company, args.kit_graph).run(transport="stdio")
