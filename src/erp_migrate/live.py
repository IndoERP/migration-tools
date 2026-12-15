"""Run one migration with a loopback-only, read-only Rust progress viewer."""

import argparse
import json
import re
import shutil
import subprocess
import sys
import time
import webbrowser
from contextlib import suppress
from importlib.resources import as_file, files
from pathlib import Path
from tempfile import TemporaryDirectory

from . import engine, mapping, progress
from .monitor import _ENTITIES


class Feed:
    """Only a technical alias and monotonic counts may cross the process boundary."""

    def __init__(self, stream):
        self.stream = stream
        self.counts = {}
        self.aliases = {}
        self.last = 0.0
        self.offline = False

    def __call__(self, stage, entity, count):
        if self.offline:
            return
        now = time.monotonic()
        key = stage, entity
        if count is not None:
            self.counts[key] = count
        if count and now - self.last < 0.1:
            return
        self.last = now
        alias = entity
        if entity not in _ENTITIES:
            alias = self.aliases.setdefault(entity, f"other_{len(self.aliases) + 1}")
        if stage in ("start", "complete", "failed"):
            alias = "other"
        item = {
            "stage": stage,
            "entity": alias,
            "count": self.counts.get(key, 0),
            "done": count is None,
        }
        try:
            self.stream.write(json.dumps(item) + "\n")
            self.stream.flush()
        except OSError:
            self.offline = True
            print("Viewer disconnected. Check the project receipts.", file=sys.stderr)

    def finish(self, status):
        self(status, "other", None)


def demo_project(folder, size):
    """Generate a local file project with no configured ERP or outbound transport."""
    project = folder / "demo.json"
    with (folder / "documents.csv").open("w", encoding="utf-8") as f:
        f.write("id,owner,reference\n")
        for i in range(1, size + 1):
            f.write(f"{i},A,DOC-{i:08d}\n")
    config = {
        "version": 1,
        "batch_size": 500,
        "source_id": "synthetic",
        "source": {"type": "file", "entities": {"notes": {"path": "documents.csv"}}},
        "companies": [
            {"source": "A", "target": 1, "mode": "native", "cutoff": "2026-01-01"}
        ],
        "entities": {
            "documents": {
                "source": "notes",
                "key": "id",
                "company_field": "owner",
                "disposition": "archive",
            }
        },
    }
    project.write_text(json.dumps(config), encoding="utf-8")
    return project


def audit(project, company, feed):
    from .native import audit_archive

    cfg = mapping.load_project(project)
    mapping.validate(cfg)
    path = project.parent / cfg.get("state_path", ".migration-tools/state.sqlite3")
    namespace = engine.checkpoint_namespace(cfg)
    checked = 0
    for selected in engine._companies(
        cfg, {"company": company} if company is not None else {}
    ):
        for alias, spec in engine._enabled(cfg, selected).items():
            if spec.get("disposition") != "archive":
                continue
            feed("audit", alias, 0)
            result = audit_archive(
                path,
                namespace,
                selected["target"],
                alias,
                spec.get("blobs", []),
                progress=lambda n, key=alias: feed("audit", key, n),
            )
            feed("audit", alias, result["rows"])
            feed("audit", alias, None)
            checked += result["rows"]
    if not checked:
        raise mapping.MigrationError("No archive evidence was checked")
    return checked


def execute(args, feed):
    if args.demo:
        with TemporaryDirectory(prefix="etl-demo-") as tmp:
            project = demo_project(Path(tmp), args.rows)
            with progress.track(feed):
                engine.run("apply", project)
            if audit(project, 1, feed) != args.rows:
                raise mapping.MigrationError("Unexpected demo archive count")
    elif args.operation == "audit":
        audit(args.project, args.company, feed)
    else:
        options = {} if args.company is None else {"company": args.company}
        with progress.track(feed):
            engine.run(args.operation, args.project, **options)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("-p", "--project", type=Path)
    source.add_argument(
        "--demo",
        action="store_true",
        help="Run an isolated synthetic archive and native audit",
    )
    parser.add_argument("--rows", type=int, help="Synthetic demo rows (default 100000)")
    parser.add_argument(
        "--operation", choices=("dry-run", "apply", "resume", "reconcile", "audit")
    )
    parser.add_argument("--company", type=int)
    parser.add_argument(
        "--open",
        action="store_true",
        help="Open the local viewer in the default browser",
    )
    parser.add_argument(
        "--linger", type=int, default=60, help="Seconds to retain the final view"
    )
    args = parser.parse_args(argv)
    if args.demo:
        if args.company is not None or args.operation is not None:
            parser.error("Demo is isolated from project commands.")
        if args.rows is None:
            args.rows = 100_000
        if not 1 <= args.rows <= 10_000_000:
            parser.error("Choose between 1 and 10000000 demo rows.")
    elif args.rows is not None:
        parser.error("--rows only applies to the synthetic demo.")
    if args.linger < 0:
        parser.error("Choose a non-negative retention period.")
    args.operation = args.operation or "dry-run"
    binary = shutil.which("erp-migration-live")
    if not binary or (
        (args.demo or args.operation == "audit")
        and not shutil.which("erp-migration-audit")
    ):
        parser.error("Install the required Rust executables on PATH first.")
    with (
        as_file(files("erp_migrate").joinpath("ui").joinpath("live.html")) as page,
        subprocess.Popen(
            [binary, "-page", str(page)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            text=True,
            env={},
        ) as viewer,
    ):
        try:
            url = viewer.stdout.readline().strip()
            if not re.fullmatch(r"http://127\.0\.0\.1:[1-9][0-9]{0,4}/?", url):
                parser.error("The local viewer could not start.")
            print(url, flush=True)
            if args.open:
                webbrowser.open(url)
            feed = Feed(viewer.stdin)
            feed("start", "other", 0)
            try:
                execute(args, feed)
            except Exception:  # noqa: BLE001 - keep adapter errors with private values off the console
                feed.finish("failed")
                print(
                    "Run failed. Check the protected project and reconcile before retrying.",
                    file=sys.stderr,
                )
                result = 1
            else:
                feed.finish("complete")
                print("Run complete.", flush=True)
                result = 0
            if not feed.offline:
                with suppress(KeyboardInterrupt):
                    time.sleep(args.linger)
            return result
        finally:
            with suppress(OSError):
                viewer.stdin.close()
            try:
                viewer.wait(timeout=3)
            except subprocess.TimeoutExpired:
                viewer.terminate()


if __name__ == "__main__":
    sys.exit(main())
