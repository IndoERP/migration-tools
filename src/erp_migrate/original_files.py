"""Stream frozen originals into explicitly supported ERPForAll business records."""

import hashlib
import json
import os
import re
from contextlib import contextmanager, nullcontext
from pathlib import Path
from urllib.parse import urlsplit
from uuid import uuid4

import httpx

from .local_http import local_client_options, loopback_address
from .mapping import MigrationError, checkpoint_binding, digest, load_project
from .native_connectors import executable, original_file
from .state import State

RECEIPT = "hr.expense.history.receipt"
CHUNK = 256 * 1024


def checked(response, status=200):
    if response.status_code != status:
        raise MigrationError(
            f"Original-file request refused (HTTP {response.status_code})"
        )
    return response


def page_data(response, element):
    match = re.search(
        r'<script\b[^>]*\bid="' + element + r'"[^>]*>(.*?)</script>',
        checked(response).text,
        re.DOTALL,
    )
    if not match:
        raise MigrationError("Expected an authenticated ERPForAll page")
    return json.loads(match[1])


@contextmanager
def browser(target, options):
    origin = target["url"].rstrip("/")
    url = urlsplit(origin)
    if (
        not url.hostname
        or url.username is not None
        or url.password is not None
        or url.path
        or url.query
        or url.fragment
        or not (
            url.scheme == "https"
            or (url.scheme == "http" and loopback_address(url.hostname))
        )
    ):
        raise MigrationError("Expected an HTTPS target origin or local HTTP origin")
    login = os.getenv(options["login_env"])
    password = os.getenv(options["password_env"])
    if not login or not password or not target.get("database"):
        raise MigrationError(
            "Missing original-file importer credentials or target database"
        )
    with httpx.Client(
        base_url=origin,
        timeout=180,
        follow_redirects=False,
        headers={"Origin": origin, "Sec-Fetch-Site": "same-origin"},
        **local_client_options(origin),
    ) as client:
        page = page_data(client.get("/erp/login"), "erp-login")
        checked(
            client.post(
                "/erp/login",
                data={
                    "db": target["database"],
                    "login": login,
                    "password": password,
                    "csrf_token": page["csrf"],
                },
            ),
            303,
        )
        shell = page_data(client.get("/erp"), "erp-bootstrap")
        csrf = shell["csrf"]["logout"]
        try:
            if shell["identity"].get("internal") is not True:
                raise MigrationError(
                    "The file owner requires an internal importer session"
                )
            yield client, csrf
        finally:
            checked(client.post("/erp/session/logout", data={"csrf_token": csrf}), 303)


def file_digest(chunks, size, expected):
    total = 0
    hasher = hashlib.sha256()
    for chunk in chunks:
        total += len(chunk)
        if total > size:
            raise MigrationError("Original file exceeds the expected length")
        hasher.update(chunk)
    if total != size or hasher.hexdigest() != expected:
        raise MigrationError("Original file differs from its expected size or SHA-256")


def receipt_rpc(client, company, method, body, *, write=False):
    headers = {"Idempotency-Key": str(uuid4())} if write else {}
    response = client.post(
        f"/erp/json/2/{RECEIPT}/{method}",
        headers=headers,
        json={**body, "context": {"allowed_company_ids": [company]}},
    )
    return checked(response).json()


def verify_receipt(client, csrf, company, row, path, old, *, verify_only=False, before_write=None):
    parent = row["owner_id"]
    sha, size = row["sha256"], row["size"]
    if (
        row.get("model") != RECEIPT
        or type(parent) is not int
        or parent < 1
        or type(size) is not int
        or size < 0
        or not re.fullmatch("[0-9a-f]{64}", sha)
        or any(
            not isinstance(row.get(k), str) or not row[k].strip()
            for k in ("source_system", "report_key", "receipt_key")
        )
    ):
        raise MigrationError("Invalid original receipt manifest entry")
    domain = [
        ["id", "=", parent],
        ["report_id.company_id", "=", company],
        ["report_id.source_system", "=", row["source_system"]],
        ["report_id.source_key", "=", row["report_key"]],
        ["source_key", "=", row["receipt_key"]],
    ]

    def read_owner():
        rows = receipt_rpc(
            client,
            company,
            "search_read",
            {
                "domain": domain,
                "fields": ["id", "size", "sha256", "content_verified", "attachment_id"],
                "limit": 1,
                "load": None,
            },
        )
        if (
            len(rows) != 1
            or rows[0]["id"] != parent
            or rows[0]["sha256"] != sha
            or rows[0]["size"] != size
        ):
            raise MigrationError(
                "Original receipt owner or fingerprint differs on target"
            )
        return rows[0]

    with path.open("rb") as data:
        file_digest(iter(lambda: data.read(CHUNK), b""), size, sha)
        owner = read_owner()
        attachment = owner["attachment_id"]
        if old and old["phase"] != "pending" and (not owner["content_verified"] or attachment != old["target_id"]):
            raise MigrationError("Previously verified receipt attachment has changed")
        already = owner["content_verified"] and bool(attachment)
        if not already:
            if verify_only:
                raise MigrationError("Original attachment is incomplete; verification cannot restore it")
            if attachment or (owner["content_verified"] and size):
                raise MigrationError("Receipt has incompatible existing content")
            if before_write is not None:
                before_write()
            if size:
                data.seek(0)
                stage = checked(
                    client.post(
                        "/erp/attachments/upload",
                        headers={"X-CSRF-Token": csrf},
                        files={"file": ("original", data, None)},
                    )
                ).json()
                if (
                    stage.get("size") != size
                    or not isinstance(stage.get("upload_id"), str)
                    or not stage["upload_id"]
                ):
                    raise MigrationError("Incomplete staged original")
                claimed = receipt_rpc(
                    client,
                    company,
                    "restore_upload",
                    {
                        "ids": [parent],
                        "upload_id": stage["upload_id"],
                    },
                    write=True,
                )
            else:
                receipt_rpc(
                    client,
                    company,
                    "restore_content",
                    {"ids": [parent], "content": ""},
                    write=True,
                )
                claimed = None
            owner = read_owner()
            attachment = owner["attachment_id"]
            if not owner["content_verified"] or (size and attachment != claimed):
                raise MigrationError("Owner failed to verify the saved original")
    if type(attachment) is not int or attachment < 1:
        raise MigrationError("Receipt has no permanent attachment")
    action = receipt_rpc(client, company, "action_download", {"ids": [parent]})
    route = f"/erp/content/{attachment}?download=true"
    if action.get("url") != route:
        raise MigrationError("Receipt returned a different download owner")
    with client.stream("GET", route) as response:
        checked(response)
        file_digest(response.iter_bytes(CHUNK), size, sha)
    return attachment, already


def receipt_scope(config, selected_company):
    target = config.get("target")
    if (
        not isinstance(target, dict)
        or not all(
            isinstance(target.get(k), str) and target[k] for k in ("url", "database")
        )
        or not config.get("source_id")
    ):
        raise MigrationError(
            "Original files require a source identity, target origin and database"
        )
    mappings = config.get("companies")
    if (
        not isinstance(mappings, list)
        or not mappings
        or any(
            not isinstance(c, dict)
            or type(c.get("target")) is not int
            or c["target"] < 1
            for c in mappings
        )
    ):
        raise MigrationError("Configure positive target company IDs for original files")
    companies = {c["target"] for c in mappings}
    if selected_company is not None and selected_company not in companies:
        raise MigrationError("The selected company is outside the project")
    namespace = digest(
        ["original-files-v1", config["source_id"], target["url"], target["database"]]
    )
    return (
        namespace,
        companies,
        companies if selected_company is None else {selected_company},
    )


def brief_status(config, project, selected_company):
    namespace, _, selected = receipt_scope(config, selected_company)
    state = State(
        project.parent / config.get("state_path", ".migration-tools/state.sqlite3"),
        namespace,
        read_only=True,
    )
    try:
        state.conn.execute("BEGIN")
        summary = state.brief(
            sorted(selected), checkpoint_binding(config), config["target"]["database"]
        )
        if summary["next_check"] in ("dry-run", "reconcile"):
            summary["next_check"] = "verify-originals"
        return summary
    finally:
        state.close()


def restore(project, selected_company=None, *, verify_only=False):
    project = Path(project).resolve()
    config = load_project(project)
    options = config.get("original_files")
    if not isinstance(options, dict) or not all(
        isinstance(options.get(k), str) and options[k]
        for k in ("manifest", "directory", "login_env", "password_env")
    ):
        raise MigrationError(
            "Configure the original file paths and credential environment names"
        )
    namespace, companies, selected = receipt_scope(config, selected_company)
    target = config["target"]
    manifest = project.parent / options["manifest"]
    root = (project.parent / options["directory"]).resolve(strict=True)
    connector = executable(MigrationError)
    binding = checkpoint_binding(config)
    state = State(
        project.parent / config.get("state_path", ".migration-tools/state.sqlite3"),
        namespace,
        read_only=verify_only,
    )
    counts = {"verified": 0, "existing": 0, "bytes": 0}
    try:
        with (
            (nullcontext() if verify_only else state.exclusive()),
            manifest.open(encoding="utf-8") as stream,
            (nullcontext((None, None)) if connector else browser(target, options)) as (client, csrf),
        ):
            if (
                not verify_only
                or binding
                or any(state.run_evidence(c) for c in selected)
            ):
                # Fingerprint the same open file used below. Verify never upgrades a ledger.
                stamp = hashlib.sha256()
                totals = dict.fromkeys(companies, 0)
                for line in stream:
                    stamp.update(line.encode())
                    company = json.loads(line)["company"]
                    if type(company) is not int or company not in companies:
                        raise MigrationError(
                            "Original receipt company is outside the project"
                        )
                    totals[company] += 1
                stream.seek(0)
                with state.conn:
                    state.conn.execute("BEGIN")
                    for c in selected:
                        if verify_only:
                            old_run = state.run_evidence(c)
                            if old_run and json.loads(old_run["scope"] or "null") != (
                                [*binding, stamp.hexdigest()] if binding else None
                            ):
                                raise MigrationError(
                                    "Checkpoint snapshot or target generation changed"
                                )
                        else:
                            state.begin_run(c, binding, totals[c], source_digest=stamp.hexdigest())
            for line in stream:
                row = json.loads(line)
                company = row["company"]
                if type(company) is not int or company not in companies:
                    raise MigrationError(
                        "Original receipt company is outside the project"
                    )
                if selected_company is not None and company != selected_company:
                    continue
                path = (root / row["file"]).resolve(strict=True)
                if not path.is_relative_to(root) or not path.is_file():
                    raise MigrationError(
                        "Original path is outside the configured file directory"
                    )
                xid = digest(
                    [
                        row["model"],
                        row["source_system"],
                        row["report_key"],
                        row["receipt_key"],
                    ]
                )
                signature = digest([row["owner_id"], row["sha256"], row["size"]])
                state.stage(company, RECEIPT, xid, xid, None, signature)
                old = state.previous(company, xid)
                if old and old["checksum"] != signature:
                    raise MigrationError(
                        "Original receipt identity or evidence changed since verification"
                    )
                record = {
                    "company": company,
                    "xid": xid,
                    "entity": RECEIPT,
                    "source_key": xid,
                    "checksum": signature,
                    "payload": None,
                }
                if connector:
                    previous = None
                    if old and old["phase"] != "pending":
                        previous = old["target_id"]
                        if type(previous) is not int or previous < 1:
                            raise MigrationError("Missing permanent attachment in checkpoint")
                    # Confirmed originals can only be read back. Record any new
                    # dispatch before handing a write capability to the child.
                    key = None
                    if not verify_only and previous is None:
                        state.note(record, "pending")
                        key = uuid4()
                    attachment, already = original_file(
                        connector, target, options, root, row, previous, key
                    )
                else:
                    attachment, already = verify_receipt(
                        client,
                        csrf,
                        company,
                        row,
                        path,
                        old,
                        verify_only=verify_only,
                        before_write=lambda r=record: state.note(r, "pending"),
                    )
                if not verify_only:
                    state.note(record, "verified", attachment)
                counts["verified"] += 1
                counts["existing"] += int(already)
                counts["bytes"] += row["size"]
            if not verify_only:
                for c in selected:
                    state.finish_run(c)
    except httpx.HTTPError as exc:
        raise MigrationError(
            "Original-file transport interrupted. Resume with the same manifest."
        ) from exc
    except (KeyError, TypeError) as exc:
        raise MigrationError(
            "Incomplete original-file project, manifest or target response"
        ) from exc
    finally:
        state.close()
    return {"version": 1, "operation": "verify-originals" if verify_only else "restore-originals", **counts}
