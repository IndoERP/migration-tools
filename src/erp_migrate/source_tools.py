"""Agent-facing discovery before a target or mapping has been configured."""

from pathlib import Path

from .mapping import MigrationError, load_project
from .sources import SourceError, open_source


def inspect_project(operation, project, *, entity=None, company=None):
    project = Path(project).resolve()
    config = load_project(project)
    source_config = config.get("source")
    if config.get("version", 1) != 1 or not isinstance(source_config, dict):
        raise MigrationError("Supply a v1 project with a source configuration")
    source = open_source(source_config, project.parent)
    if company is not None:
        matched = [c for c in config.get("companies", []) if c.get("target") == company]
        if len(matched) != 1:
            raise MigrationError("Map this target company to one source company first")
        if hasattr(source, "for_company"):
            source = source.for_company(matched[0]["source"])
    report = {
        "version": 1,
        "ok": True,
        "operation": operation,
        "source_type": source_config["type"],
        "diagnostics": [],
    }
    try:
        if operation == "inventory":
            report["entities"] = source.list_entities()
            if hasattr(source, "module_inventory"):
                try:
                    report["installed_modules"] = source.module_inventory()
                except SourceError as exc:
                    report["diagnostics"].append(
                        {"capability": "installed_modules", "error": str(exc)}
                    )
            return report
        if operation != "inspect-source" or not entity:
            raise MigrationError("Specify one technical entity name for inspect-source")
        schema = source.discover(entity)
        attributes = {
            "type",
            "label",
            "string",
            "relation",
            "relation_field",
            "required",
            "readonly",
            "store",
            "state",
            "company_dependent",
            "translate",
            "selection",
            "storage",
            "physical_column",
            "virtual",
            "alias_of",
            "selectable",
            "mandatory",
            "updatable",
            "queryable",
            "title",
        }
        report.update(
            entity=entity,
            fields={
                field: {k: v for k, v in info.items() if k in attributes}
                for field, info in schema.items()
            },
        )
        if source_config["type"].startswith("odoo-"):
            report["custom_fields"] = sorted(
                name for name in schema if name.startswith("x_")
            )
            report["studio_fields"] = sorted(
                name for name in schema if name.startswith("x_studio_")
            )
            report["relations"] = {
                name: {"type": meta["type"], "model": meta["relation"]}
                for name, meta in schema.items()
                if meta.get("relation")
            }
        return report
    except SourceError as exc:
        report["ok"] = False
        report["diagnostics"].append({"capability": operation, "error": str(exc)})
        if entity:
            report["entity"] = entity
        return report
