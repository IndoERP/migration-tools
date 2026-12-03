"""Assemble each complete balanced journal and all external line IDs in one ORM transaction."""

import json
from decimal import Decimal

from .mapping import MigrationError, digest


def accounting(operation, config, company_cfg, target, state, metas):
    from .engine import _batch

    company = company_cfg["target"]
    role = "opening-ledger" if company_cfg["mode"] == "opening" else "native-ledger"
    eligible = {
        a: config["entities"][a]
        for a, r in config.get("cutover", {}).get("roles", {}).items()
        if r == role and company_cfg["mode"] in config["entities"][a].get("modes", ())
    }
    headers = [a for a, e in eligible.items() if e["model"] == "account.move"]
    lines = [a for a, e in eligible.items() if e["model"] == "account.move.line"]
    if not headers and not lines:
        return {}
    if len(headers) != 1 or len(lines) != 1:
        raise MigrationError(
            "A ledger replay requires an explicit journal header and line entity"
        )
    parent, child = headers[0], lines[0]
    if eligible[child]["fields"].get("move_id/id", {}).get("ref") != parent:
        raise MigrationError("Ledger lines must resolve a header through move_id/id")

    state.conn.execute(
        """CREATE INDEX IF NOT EXISTS temp.stage_move
           ON stage(company, entity, json_extract(payload,'$."move_id/id"'), xid)"""
    )

    # A grouped document has a bounded memory footprint and cannot be split across HTTP requests.
    def children(xid):
        rows = list(
            state.conn.execute(
                """
            SELECT * FROM stage WHERE company=? AND entity=?
            AND json_extract(payload,'$."move_id/id"')=? ORDER BY xid LIMIT 10001
        """,
                (company, child, xid),
            )
        )
        if not rows or len(rows) > 10000:
            raise MigrationError(
                "A journal needs between 1 and 10000 lines for one atomic import"
            )
        return rows

    if operation == "dry-run":
        dangling = state.conn.execute(
            """
            SELECT 1 FROM stage l LEFT JOIN stage h
            ON h.company=l.company AND h.entity=? AND h.xid=json_extract(l.payload,'$."move_id/id"')
            WHERE l.company=? AND l.entity=? AND h.xid IS NULL LIMIT 1
        """,
            (parent, company, child),
        ).fetchone()
        if dangling:
            raise MigrationError("Ledger line does not belong to an included header")
    stats = {
        a: {"matched": 0, "to_load": 0, "loaded": 0, "warnings": 0, "archived": 0}
        for a in eligible
    }
    for batch in state.batches(company, parent, 100):
        for header in batch:
            items = children(header["xid"])
            data = [json.loads(r["payload"]) for r in items]
            if any("balance" not in line for line in data):
                raise MigrationError(
                    "Native general journal lines require source balances"
                )
            if sum(Decimal(str(v["balance"])) for v in data) != 0:
                raise MigrationError("Unbalanced journal in the selected company")
            if operation in ("dry-run", "reconcile"):
                continue
            parts = {parent: [header], child: items}
            pending = {}
            for alias, rows in parts.items():
                preview, _ = _batch(
                    target,
                    state,
                    company_cfg,
                    eligible[alias],
                    metas[company, alias],
                    rows,
                    "dry-run",
                )
                pending[alias] = preview["to_load"]
            if any(pending.values()):
                root = json.loads(header["payload"])
                names = sorted(root)
                subfields = sorted(set(data[0]) - {"move_id/id"})
                fields = [
                    "id",
                    *names,
                    "line_ids/id",
                    *["line_ids/" + x for x in subfields],
                ]
                matrix = []
                for idx, (row, line) in enumerate(zip(items, data, strict=True)):
                    prefix = (
                        [header["xid"], *[root[k] for k in names]]
                        if idx == 0
                        else [""] * (len(names) + 1)
                    )
                    matrix.append([*prefix, row["xid"], *[line[k] for k in subfields]])
                signature = digest(["balanced-document", fields, matrix])
                for rows in parts.values():
                    for row in rows:
                        state.note(row, "pending")
                response = target.call(
                    company,
                    "account.move",
                    "load",
                    {"fields": fields, "data": matrix},
                    state.delivery(company, signature),
                    assembling_journal=True,
                )
                if (
                    not isinstance(response, dict)
                    or not isinstance(response.get("ids"), list)
                    or len(response["ids"]) != 1
                    or any(m["type"] == "error" for m in response.get("messages", []))
                ):
                    raise MigrationError(
                        "ERPForAll rejected the complete balanced journal"
                    )
                stats[parent]["warnings"] += len(response.get("messages", []))
            for alias, rows in parts.items():
                _batch(
                    target,
                    state,
                    company_cfg,
                    eligible[alias],
                    metas[company, alias],
                    rows,
                    "reconcile",
                )
                ids = target.ids(
                    company, eligible[alias]["model"], [r["xid"] for r in rows]
                )
                for row in rows:
                    state.note(row, "verified", ids[row["xid"]])
                stats[alias]["loaded"] += pending[alias]
                stats[alias]["matched"] += len(rows) - pending[alias]
            if any(pending.values()):
                state.finish_delivery(company, signature)
    return {} if operation in ("dry-run", "reconcile") else stats
