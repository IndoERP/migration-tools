"""Measure local SQLite archive operations with synthetic data on Linux or macOS.

From the repository root, with the project dependencies installed:
    PYTHONPATH=src python benchmarks/archive.py --rows 100000 --batch-size 100

Use --rows 10000000 for a large run after checking space on the temporary volume.
Each document has a 400-character title and one of seven 500-byte attachments.
The source streams into temporary staging once. Dry-run, apply, replay (resume)
and reconciliation reuse that snapshot. Timings exclude the extra count checks.
Peak RSS covers the whole Python process. No project, ERP or network is used.
"""

import argparse
import resource
import sqlite3
import sys
from contextlib import closing
from pathlib import Path
from tempfile import TemporaryDirectory
from time import perf_counter

from erp_migrate import engine
from erp_migrate.state import State


class Source:
    def __init__(self, count):
        self.count = count

    def rows(self, entity, columns):
        for i in range(self.count):
            yield {
                "id": i + 1,
                "company": "A",
                "title": "data" * 100,
                "file": bytes([i % 7]) * 500,
            }


def report(phase, rows, start):
    elapsed = perf_counter() - start
    print(f"{phase:10} {elapsed:10.4f} s  {rows / elapsed:12,.0f} rows/s", flush=True)


def main():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--rows", type=int, default=100_000)
    parser.add_argument("--batch-size", type=int, default=100)
    args = parser.parse_args()
    if args.rows < 1 or not 1 <= args.batch_size <= 1000:
        parser.error("Use a positive row count and a batch size between 1 and 1000.")
    if not __debug__:
        parser.error("Run without -O so that integrity checks are enabled.")

    config = {
        "source_id": "demo",
        "batch_size": args.batch_size,
        "entities": {
            "docs": {
                "source": "doc",
                "disposition": "archive",
                "key": "id",
                "company_field": "company",
                "blobs": ["file"],
            }
        },
    }
    companies = [
        {"target": 1, "source": "A", "mode": "opening", "cutoff": "2025-12-31"}
    ]
    schema = {(1, "doc"): ["id", "company", "title", "file"]}
    print(f"SQLite {sqlite3.sqlite_version}, rows={args.rows}, batch={args.batch_size}")
    with (
        TemporaryDirectory(prefix="archive-bench-") as tmp,
        closing(State(Path(tmp) / "ledger.sqlite3", "demo")) as state,
    ):
        start = perf_counter()
        counts = engine._stage(
            config, companies, {1: Source(args.rows)}, schema, {}, state
        )
        report("stage", args.rows, start)
        assert counts["1/docs"] == {"selected": args.rows, "filtered": 0}
        for op in ("dry-run", "apply", "resume", "reconcile"):
            start = perf_counter()
            result = engine._execute(op, config, companies, None, state, {})
            report("replay" if op == "resume" else op, args.rows, start)
            assert result["1/docs"]["archived"] == args.rows
            expected = 0 if op == "dry-run" else args.rows
            assert (
                state.conn.execute("SELECT count(*) FROM archive").fetchone()[0]
                == expected
            )
            assert state.conn.execute("SELECT count(*) FROM blobs").fetchone()[
                0
            ] == min(7, expected)
    rss = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
    print(
        f"Checks passed. Peak RSS: {rss / (2**20 if sys.platform == 'darwin' else 1024):.2f} MiB"
    )


if __name__ == "__main__":
    main()
