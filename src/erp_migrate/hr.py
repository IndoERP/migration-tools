"""Repair employee organization links after their endpoint records have been imported.

A department can depend on the employee who manages it, and that employee can work
in the department. Validate the complete graph in staging, then persist those three
optional links against existing records. ERPForAll's directory fields and company
rules are defined in addons/hr/src/{department,employee,job}.rs.
"""

import json
from collections import defaultdict

from .mapping import MigrationError, canonical, digest, relation_id


def relations(config):
    names = config.get("employee_directory")
    if not names:
        return []
    expected = {
        "departments": "hr.department",
        "jobs": "hr.job",
        "employees": "hr.employee",
    }
    if not isinstance(names, dict) or set(names) - {"allow_shared_work_emails"} != set(
        expected
    ):
        raise MigrationError(
            "employee_directory requires departments, jobs and employees aliases"
        )
    if type(names.get("allow_shared_work_emails", False)) is not bool:
        raise MigrationError("allow_shared_work_emails must be a boolean")
    for role, model in expected.items():
        entity = config["entities"].get(names[role], {})
        if (
            entity.get("model") != model
            or entity.get("disposition", "load") != "load"
            or not entity.get("company_field")
        ):
            raise MigrationError(
                f"Employee {role} must bind {model} with an explicit company field"
            )
        if not isinstance(entity["key"], str):
            raise MigrationError(
                "Employee directory references require a single stable source key"
            )
    deps, people = names["departments"], names["employees"]
    return [
        (deps, "parent_id", deps),
        (people, "parent_id", people),
        (deps, "manager_id", people),
    ]


def source_links(config, alias):
    return [field for owner, field, _ in relations(config) if owner == alias]


def initialize(state):
    state.conn.execute("""CREATE TEMP TABLE employee_links(
        company INTEGER, owner TEXT, xid TEXT, field TEXT, ref TEXT, source_key TEXT,
        shared INTEGER, PRIMARY KEY(company,xid,field))""")
    state.conn.execute("""CREATE TABLE IF NOT EXISTS employee_link_receipts (
        namespace TEXT, company INTEGER, xid TEXT, field TEXT, target TEXT, PRIMARY KEY(namespace,company,xid,field))""")


def remember(state, config, company, alias, xid, row, shared):
    for owner, field, other in relations(config):
        if owner != alias:
            continue
        val = relation_id(row[field])
        key = (
            None if val is False or val is None or val == "" else canonical([str(val)])
        )
        state.conn.execute(
            "INSERT INTO employee_links VALUES(?,?,?,?,?,?,?)",
            (company, owner, xid, field, other, key, int(shared)),
        )


def _acyclic(edges, alias):
    checked = set()
    for node in edges:
        path = set()
        while node and node not in checked:
            if node in path:
                raise MigrationError(f"{alias}: cyclic parent hierarchy at {node}")
            path.add(node)
            node = edges.get(node)
        checked.update(path)


def _links(state, config, company, alias, field, other):
    spec = config["entities"][alias]
    sql = """SELECT l.xid,l.shared,l.source_key,r.xid target_xid
        FROM employee_links l LEFT JOIN stage r ON r.company=l.company AND r.entity=l.ref AND r.source_key=l.source_key
        WHERE l.company=? AND l.owner=? AND l.field=? ORDER BY l.xid"""
    links = {}
    for row in state.conn.execute(sql, (company, alias, field)):
        xid, shared, key, target = row
        if key is not None and target is None:
            raise MigrationError(
                f"{spec['model']}.{field} ({xid}): referenced {other} is absent from this company"
            )
        if key is not None and shared and alias != other:
            raise MigrationError(
                f"{spec['model']}.{field} ({xid}): shared organization cannot identify a company-private employee"
            )
        if xid in links:
            raise MigrationError(
                f"{spec['model']}.{field}: ambiguous referenced source key"
            )
        links[xid] = target
    if alias == other:
        _acyclic(links, alias)
    return links


def _email_collisions(config, target, state, company):
    alias = config["employee_directory"]["employees"]
    # An identical name is never used to identify an employee. Existing email
    # matches must already carry our external ID, else a human must crosswalk them.
    expected = defaultdict(set)
    shared = config["employee_directory"].get("allow_shared_work_emails", False)
    for rows in state.batches(company, alias, 200):
        for row in rows:
            email = json.loads(row["payload"]).get("work_email", "").strip().lower()
            if not email:
                continue
            if email in expected and not shared:
                raise MigrationError(
                    f"hr.employee ({row['xid']}): duplicate work email in source company"
                )
            expected[email].add(row["xid"])
    # Exact, case-insensitive text comparisons across target records detect an
    # already-populated directory even when source and target use different casing.
    if not expected:
        return
    last = 0
    while True:
        rows = target.call(
            company,
            "hr.employee",
            "search_read",
            {
                "domain": [["company_id", "=", company], ["id", ">", last]],
                "fields": ["id", "work_email"],
                "order": "id",
                "limit": 200,
                "load": None,
            },
        )
        if not rows:
            return
        seen = defaultdict(list)
        for row in rows:
            if type(row["id"]) is not int or row["id"] <= last:
                raise MigrationError("Employee directory returned unordered IDs")
            last = row["id"]
            email = (row.get("work_email") or "").strip().lower()
            if email in expected:
                seen[email].append(row["id"])
        if not seen:
            continue
        ids = target.ids(
            company, "hr.employee", set().union(*(expected[email] for email in seen))
        )
        for email, matches in seen.items():
            verified = {ids[xid] for xid in expected[email] if xid in ids}
            if not set(matches) <= verified:
                raise MigrationError(
                    "hr.employee: existing work email has an ambiguous destination identity"
                )


def process(operation, config, companies, target, state, metas):
    relation_specs = relations(config)
    if not relation_specs:
        return {}
    out = {}
    preview = operation == "dry-run"
    for c in companies:
        co = c["target"]
        if preview or operation == "reconcile":
            _email_collisions(config, target, state, co)
        for alias, field, other in relation_specs:
            if (co, alias) not in metas:
                continue
            model = config["entities"][alias]["model"]
            refmodel = config["entities"][other]["model"]
            info = metas[(co, alias)].get(field, {})
            if (
                info.get("type") != "many2one"
                or info.get("relation") != refmodel
                or info.get("readonly")
            ):
                raise MigrationError(
                    f"{model}.{field}: expected a writable relation to {refmodel}"
                )
            if any(
                col.partition("/")[0] == field
                for col in config["entities"][alias]["fields"]
            ):
                raise MigrationError(
                    f"{model}.{field}: remove duplicate directory link from field mappings"
                )
            links = _links(state, config, co, alias, field, other)
            count = 0
            keys = list(links)
            for offset in range(0, len(keys), 200):
                chunk = keys[offset : offset + 200]
                ids = target.ids(co, model, chunk)
                refs = target.ids(co, refmodel, [links[x] for x in chunk if links[x]])
                actual = target.records(co, model, ids.values(), [field])
                pending = []
                for xid in chunk:
                    dest = links[xid]
                    if not preview and (xid not in ids or dest and dest not in refs):
                        raise MigrationError(
                            f"{model}.{field} ({xid}): missing destination identity"
                        )
                    before = (
                        relation_id(actual[ids[xid]][field]) if xid in ids else None
                    )
                    desired = refs.get(dest) if dest else None
                    receipt = state.conn.execute(
                        """SELECT target FROM employee_link_receipts
                        WHERE namespace=? AND company=? AND xid=? AND field=?""",
                        (state.namespace, co, xid, field),
                    ).fetchone()
                    if receipt and receipt[0] != dest:
                        raise MigrationError(
                            f"{model}.{field} ({xid}): source relationship changed after cutover"
                        )
                    if (before or None) == desired and (not dest or desired):
                        continue
                    if before or receipt or operation == "reconcile":
                        raise MigrationError(
                            f"{model}.{field} ({xid}): destination organization differs from source"
                        )
                    pending.append(xid)
                if pending and not preview:
                    rows = [[x, links[x] or ""] for x in pending]
                    signature = digest(["employee-directory", model, field, rows])
                    key = state.delivery(co, signature)
                    wrote, _ = target.load(co, model, [field + "/id"], rows, key)
                    if wrote != [ids[x] for x in pending]:
                        raise MigrationError(
                            f"{model}.{field}: target returned unexpected record identities"
                        )
                    readback = target.records(co, model, wrote, [field])
                    for xid in pending:
                        if relation_id(readback[ids[xid]][field]) != refs[links[xid]]:
                            raise MigrationError(
                                f"{model}.{field} ({xid}): post-write verification failed"
                            )
                    state.finish_delivery(co, signature)
                if operation in {"apply", "resume"}:
                    state.conn.executemany(
                        "INSERT OR IGNORE INTO employee_link_receipts VALUES(?,?,?,?,?)",
                        ((state.namespace, co, x, field, links[x]) for x in chunk),
                    )
                count += sum(bool(links[x]) for x in chunk)
            out[f"{co}/{alias}/{field}"] = {"references": count, "records": len(links)}
    return out
