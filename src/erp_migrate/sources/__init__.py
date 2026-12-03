"""Source registry used by both the CLI and MCP."""

from .common import SourceError


def open_source(config, base_dir):
    kind = config.get("type")
    if kind == "file":
        from .files import FileSource

        return FileSource(config, base_dir)
    if kind in {"sap", "oracle", "dynamics"}:
        from .enterprise import EnterpriseSource

        return EnterpriseSource(config, base_dir)
    if kind == "odoo-mcp":
        from .odoo_mcp import McpSource

        return McpSource(config, base_dir)
    if kind == "odoo-postgres":
        from .postgres import PostgresSource

        return PostgresSource(config, base_dir)
    raise SourceError(f"Unknown source type {kind!r}")
