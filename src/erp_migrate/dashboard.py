"""Generate a portable, offline view of an aggregate migration checkpoint."""

import argparse
import json
import os
import re
import sqlite3
from datetime import datetime
from importlib.resources import files
from pathlib import Path

PHASES = {
    "loaded",
    "verified",
    "archived",
    "pending",
    "rejected",
    "counted",
    "counting",
    "variant_linked",
    "unknown",
    "held",
    "unverified",
}


def number(value):
    return type(value) is int and 0 <= value <= 2**53 - 1


def render(data):
    # Project only the UI contract. Never serialize the input object or the underlying ledger.
    generated = datetime.fromisoformat(data["generated_at"])
    source, scope, planned = data["source"], data["scope"], data["planned"]
    if (
        type(data["version"]) is not int
        or data["version"] != 1
        or source not in ("Odoo", "SAP", "Oracle", "Dynamics", "ERP", "File")
        or scope not in ("verified", "unverified", "unknown")
        or (planned is not None and not number(planned))
    ):
        raise ValueError("Invalid snapshot header")
    groups = {}
    total = 0
    for item in data["rows"]:
        company, entity, phase, count = (
            item[k] for k in ("company", "entity", "phase", "count")
        )
        if (
            not re.fullmatch(r"Company [1-9][0-9]*|Combined", company)
            or not re.fullmatch(r"[a-zA-Z][a-zA-Z0-9_.-]{0,79}", entity)
            or phase not in PHASES
            or not number(count)
        ):
            raise ValueError("Invalid aggregate row")
        total += count
        if not number(total):
            raise ValueError("Aggregate count exceeds safe integer precision")
        parts = groups.setdefault((company, entity), {})
        parts[phase] = parts.get(phase, 0) + count
    view = {
        "source": source,
        "scope": scope,
        "planned": planned,
        "at": generated.isoformat(),
        "rows": [[*key, val] for key, val in groups.items()],
    }
    ui = files("erp_migrate").joinpath("ui")
    template = ui.joinpath("monitor.html").read_text(encoding="utf-8")
    template = template.replace(
        "__FLOW_CSS__", ui.joinpath("flow.css").read_text(encoding="utf-8")
    )
    template = template.replace(
        "__FLOW_JS__", ui.joinpath("flow.js").read_text(encoding="utf-8")
    )
    return template.replace(
        "__CHECKPOINT__",
        json.dumps(view, separators=(",", ":")).replace("<", "\\u003c"),
    )


def write_report(data, path):
    html = render(data)
    with open(
        path,
        "x",
        encoding="utf-8",
        opener=lambda name, flags: os.open(name, flags, 0o600),
    ) as out:
        out.write(html)


def main(argv=None):
    from .mapping import MigrationError
    from .monitor import snapshot

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("-p", "--project", type=Path, required=True)
    parser.add_argument(
        "--company", type=int, help="Limit status to one configured target company"
    )
    parser.add_argument(
        "-o", "--output", type=Path, required=True, help="New private .html file"
    )
    args = parser.parse_args(argv)
    if args.output.suffix.lower() != ".html":
        parser.error("Choose an .html output file.")
    try:
        write_report(snapshot(args.project, args.company), args.output)
    except FileExistsError:
        parser.error("Output exists. Choose a new snapshot file.")
    except (MigrationError, ValueError, KeyError, TypeError, sqlite3.Error, OSError):
        parser.error(
            "Cannot read checkpoint or save report. Check the project, ledger and output folder."
        )
    print("Snapshot ready. Open the HTML file locally.")


if __name__ == "__main__":
    main()
