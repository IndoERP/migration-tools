"""Operator-defined, per-company population and financial control totals."""

import json
from collections import defaultdict
from decimal import Decimal, InvalidOperation

from .mapping import MigrationError, canonical
from .target import comparable


def _controls(config):
    settings = config.get("acceptance")
    if settings is None:
        return {}
    if (
        not isinstance(settings, dict)
        or not settings
        or set(settings) != {"companies"}
        or not isinstance(settings["companies"], dict)
        or not settings["companies"]
    ):
        raise MigrationError("acceptance.companies must contain per-company controls")
    companies = {str(c["target"]): c for c in config["companies"]}
    result = {}
    for key, entities in settings["companies"].items():
        company = companies.get(str(key))
        if not company or not entities or not isinstance(entities, dict):
            raise MigrationError(f"Invalid acceptance controls for company {key}")
        if company["target"] in result:
            raise MigrationError("Duplicate company acceptance contract")
        for alias, spec in entities.items():
            entity = config["entities"].get(alias, {})
            count = spec.get("count") if isinstance(spec, dict) else None
            if not entity or company["mode"] not in entity.get(
                "modes", ["opening", "native"]
            ):
                raise MigrationError(
                    f"Acceptance entity {alias} is missing or inactive for company {key}"
                )
            if type(count) is not int or count < 0 or set(spec) - {"count", "groups"}:
                raise MigrationError(f"{alias}: declare a nonnegative expected count")
            groups = spec.get("groups", [])
            if not isinstance(groups, list):
                raise MigrationError(f"{alias}: groups must be a list of controls")
            for control in groups:
                if not isinstance(control, dict) or set(control) != {"by", "sum"}:
                    raise MigrationError(
                        f"{alias}: grouped controls require by and sum lists"
                    )
                by, measures = control["by"], control["sum"]
                if (
                    not isinstance(by, list)
                    or not isinstance(measures, list)
                    or not measures
                ):
                    raise MigrationError(
                        f"{alias}: supply group fields and at least one sum field"
                    )
                names = [*by, *measures]
                if not all(isinstance(f, str) for f in names) or len(set(names)) != len(
                    names
                ):
                    raise MigrationError(f"{alias}: duplicate or invalid group fields")
                if set(names) - entity.get("fields", {}).keys():
                    raise MigrationError(
                        f"{alias}: group and sum fields must be mapped target columns"
                    )
                if any("/" in f for f in measures):
                    raise MigrationError(f"{alias}: only scalar fields can be summed")
        result[company["target"]] = entities
    return result


def _amount(value, field):
    # Blank measures cannot silently cancel or lower a balance.
    try:
        number = Decimal(str(value))
    except (InvalidOperation, ValueError):
        raise MigrationError(f"Missing or invalid acceptance measure {field}") from None
    if not number.is_finite():
        raise MigrationError(f"Non-finite acceptance measure {field}")
    return number


def _group_value(value, kind):
    if isinstance(value, (list, dict, tuple)):
        raise MigrationError(
            "Group controls require scalar fields or one related record"
        )
    value = comparable(value, kind)
    if isinstance(value, Decimal):
        return str(value.normalize()) if value else "0"
    return str(value)


def _accumulate(bucket, values, control, types):
    group = tuple(_group_value(values[f], types.get(f)) for f in control["by"])
    entry = bucket[group]
    entry["count"] += 1
    for field in control["sum"]:
        entry["sums"][field] += _amount(values[field], field)


def _bucket():
    return defaultdict(lambda: {"count": 0, "sums": defaultdict(Decimal)})


def evaluate(config, companies, state, target, metas, readback=False):
    controls = _controls(config)
    evidence = {}
    for c in companies:
        company = c["target"]
        for alias, spec in controls.get(company, {}).items():
            count = state.conn.execute(
                "SELECT count(*) FROM stage WHERE company=? AND entity=?",
                (company, alias),
            ).fetchone()[0]
            if count != spec["count"]:
                raise MigrationError(
                    f"Acceptance {company}/{alias}: expected {spec['count']} records; selected {count}"
                )
            e = config["entities"][alias]
            archive = e.get("disposition") == "archive"
            checks = spec.get("groups", [])
            left, right = [_bucket() for _ in checks], [_bucket() for _ in checks]
            names = sorted(
                {name for check in checks for name in [*check["by"], *check["sum"]]}
            )
            metadata = metas.get((company, alias), {})
            fields = sorted({field.partition("/")[0] for field in names})
            types = {name: metadata.get(name, {}).get("type") for name in names}
            verified = 0
            for batch in state.batches(company, alias, 100):
                expected = {r["xid"]: json.loads(r["payload"]) for r in batch}
                found = {}
                inverse = {}
                if readback and not archive:
                    ids = target.ids(company, e["model"], expected)
                    if ids.keys() != expected.keys():
                        raise MigrationError(
                            f"Acceptance {company}/{alias}: missing destination records"
                        )
                    records = target.records(company, e["model"], ids.values(), fields)
                    found = {x: records[i] for x, i in ids.items()}
                    for name in names:
                        field, _, suffix = name.partition("/")
                        if suffix == "id":
                            required = {d[name] for d in expected.values() if d[name]}
                            ids = target.ids(
                                company, metadata[field]["relation"], required
                            )
                            inverse[name] = {i: x for x, i in ids.items()}
                for xid, data in expected.items():
                    actual = {}
                    if readback:
                        if archive:
                            actual = state.archive_read(company, xid)["data"]
                        else:
                            record = found[xid]
                            for name in names:
                                field, _, suffix = name.partition("/")
                                value = record[field]
                                if suffix == "id" and value:
                                    rid = value[0] if isinstance(value, list) else value
                                    if rid not in inverse[name]:
                                        raise MigrationError(
                                            f"Acceptance {alias}.{name}: unmatched target group identity"
                                        )
                                    value = inverse[name][rid]
                                elif suffix == ".id" and isinstance(value, list):
                                    value = value[0]
                                actual[name] = value
                        verified += 1
                    for i, control in enumerate(checks):
                        _accumulate(left[i], data, control, types)
                        if readback:
                            _accumulate(right[i], actual, control, types)
            if readback and verified != count:
                raise MigrationError(
                    f"Acceptance {company}/{alias}: source and target counts differ"
                )
            groups = []
            for i, control in enumerate(checks):
                if readback and left[i] != right[i]:
                    raise MigrationError(
                        f"Acceptance {company}/{alias}: per-group counts or sums differ for {control['by']}"
                    )
                groups.append(
                    {
                        "by": control["by"],
                        "sum": control["sum"],
                        "totals": [
                            {
                                "key": list(key),
                                "count": v["count"],
                                "source": {f: str(n) for f, n in v["sums"].items()},
                                **(
                                    {
                                        "destination": {
                                            f: str(n)
                                            for f, n in right[i][key]["sums"].items()
                                        }
                                    }
                                    if readback
                                    else {}
                                ),
                            }
                            for key, v in sorted(
                                left[i].items(), key=lambda pair: canonical(pair[0])
                            )
                        ],
                    }
                )
            evidence[f"{company}/{alias}"] = {
                "expected": spec["count"],
                "source": count,
                **({"destination": verified} if readback else {}),
                "groups": groups,
            }
    return evidence
