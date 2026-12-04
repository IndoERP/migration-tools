"""Convert frozen analytic shares using a reviewed company-specific crosswalk."""

import json
import os
import tempfile
from decimal import Decimal, InvalidOperation
from pathlib import Path

from .mapping import MigrationError, load_project


def _id(value):
    if type(value) is not int or not 0 < value <= 2**63 - 1:
        raise MigrationError("Analytic IDs must be positive 64-bit integers")
    return value


def _share(value):
    try:
        number = Decimal(str(value))
    except InvalidOperation:
        raise MigrationError("Invalid analytic percentage") from None
    if not number.is_finite() or not 0 < number <= 100:
        raise MigrationError("An analytic percentage must be positive and at most 100")
    # Use integer millionths to reject excess precision and add percentages exactly.
    if number != number.quantize(Decimal("0.000001")):
        raise MigrationError("Analytic percentages support at most six decimal places")
    return int(number * 1_000_000)


def project_distribution(raw, accounts):
    """Map source account IDs to (target account ID, source root plan ID) for one company."""
    if raw is None or raw is False or raw == {}:
        return {}
    if not isinstance(raw, dict) or not 0 < len(raw) <= 1000:
        raise MigrationError(
            "Expected an analytic distribution of up to 1,000 combinations"
        )
    entries = {}
    full_dimensions = set()
    full_accounts = set()
    for key, value in raw.items():
        if not isinstance(key, str):
            raise MigrationError("Expected canonical analytic account keys")
        parts = key.split(",")
        if len(parts) > 64:
            raise MigrationError("A combination supports up to 64 dimensions")
        targets = set()
        roots = set()
        for part in parts:
            if (
                not part.isascii()
                or not part.isdecimal()
                or len(part) > 19
                or part.startswith("0")
            ):
                raise MigrationError("Expected canonical analytic account keys")
            sid = _id(int(part))
            if sid not in accounts:
                raise MigrationError("Missing scoped analytic account crosswalk")
            target, root = accounts[sid]
            _id(target)
            _id(root)
            if root in roots or target in targets:
                raise MigrationError(
                    "A combination repeats an analytic dimension or account"
                )
            roots.add(root)
            targets.add(target)
        mapped = ",".join(str(tid) for tid in sorted(targets))
        if mapped in entries:
            raise MigrationError("An analytic combination is repeated")
        units = _share(value)
        entries[mapped] = units
        if len(parts) == 1 and units == 100_000_000:
            full_dimensions.update(roots)
            full_accounts.update(targets)
    if sum(entries.values()) == 100_000_000:
        return {
            key: format(Decimal(units).scaleb(-6).normalize(), "f")
            for key, units in entries.items()
        }
    if (
        len(entries) == len(full_dimensions) == len(full_accounts)
        and len(entries) <= 64
    ):
        # Every source dimension assigned its entire amount to a single distinct account.
        return {",".join(str(tid) for tid in sorted(full_accounts)): "100"}
    raise MigrationError("Analytic shares do not define a unique full joint allocation")


def _unique(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise MigrationError("Duplicate key in analytic input JSON")
        result[key] = value
    return result


def _json(line):
    return json.loads(line, object_pairs_hook=_unique, parse_float=Decimal)


def scoped_input(project, company, section):
    """Read the scoped project paths and its reviewed one-to-one account crosswalk."""
    project = Path(project).resolve()
    config = load_project(project).get(section)
    if not isinstance(config, dict):
        raise MigrationError(f"A {section} project section is required")
    scope = (_id(config.get("source_company")), _id(config.get("target_company")))
    if company is not None and company != scope[1]:
        raise MigrationError(
            "The selected target company differs from the analytic project"
        )
    paths = {}
    for name in ("crosswalk", "input", "output"):
        if not isinstance(config.get(name), str) or not config[name]:
            raise MigrationError(f"Missing analytic project path {name}")
        path = (project.parent / config[name]).resolve()
        if not path.is_relative_to(project.parent):
            raise MigrationError(
                "Analytic project paths must be inside the project directory"
            )
        paths[name] = path
    if len({project, *paths.values()}) != 4:
        raise MigrationError(
            "The analytic project and its inputs and output need separate paths"
        )
    crosswalk = _json(paths["crosswalk"].read_text())
    if not isinstance(crosswalk, dict) or not isinstance(
        crosswalk.get("accounts"), list
    ):
        raise MigrationError("Expected an analytic crosswalk with an accounts array")
    if (
        _id(crosswalk.get("source_company")),
        _id(crosswalk.get("target_company")),
    ) != scope:
        raise MigrationError("The analytic crosswalk belongs to a different company")
    accounts = {}
    targets = set()
    for row in crosswalk["accounts"]:
        if not isinstance(row, dict):
            raise MigrationError("Malformed analytic crosswalk row")
        source, target, root = (
            _id(row.get(k))
            for k in ("source_account", "target_account", "source_root_plan")
        )
        if source in accounts or target in targets:
            raise MigrationError(
                "The analytic account crosswalk must be one-to-one in its scope"
            )
        accounts[source] = target, root
        targets.add(target)
    return scope, paths, crosswalk, accounts


def prepare(project, company=None):
    """Publish an atomic JSONL projection for exactly one reviewed source and target company."""
    scope, paths, _, accounts = scoped_input(project, company, "analytic_projection")
    count = 0
    seen = set()
    output = paths["output"]
    with tempfile.NamedTemporaryFile(
        mode="w", dir=output.parent, encoding="utf-8", delete=False
    ) as out:
        temporary = Path(out.name)
        try:
            with paths["input"].open(encoding="utf-8") as source:
                for line in source:
                    count += 1
                    try:
                        record = _json(line)
                        if (
                            not isinstance(record, dict)
                            or _id(record.get("source_company")) != scope[0]
                        ):
                            raise MigrationError(
                                "Record requires the declared source company"
                            )
                        sid = _id(record.get("source_id"))
                        if sid in seen:
                            raise MigrationError("Duplicate source line identity")
                        seen.add(sid)
                        if "distribution" not in record:
                            raise MigrationError("Source row is missing distribution")
                        distribution = project_distribution(
                            record["distribution"], accounts
                        )
                    except (MigrationError, ValueError) as exc:
                        raise MigrationError(
                            f"Analytic input line {count}: {exc}"
                        ) from None
                    result = {
                        "source_company": scope[0],
                        "source_id": sid,
                        "target_company": scope[1],
                        "distribution": distribution,
                    }
                    out.write(
                        json.dumps(result, sort_keys=True, separators=(",", ":")) + "\n"
                    )
            out.flush()
            os.fsync(out.fileno())
            out.close()
            os.replace(temporary, output)
        finally:
            temporary.unlink(missing_ok=True)
    return {
        "operation": "prepare-analytic",
        "ok": True,
        "records": count,
        "target_company": scope[1],
    }
