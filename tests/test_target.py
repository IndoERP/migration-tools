import json
from email.message import Message
from io import BytesIO
from urllib.error import HTTPError, URLError
from uuid import uuid4

import pytest

from erp_migrate import target
from erp_migrate.mapping import MigrationError


class Transport:
    def __init__(self, events):
        self.events = iter(events)
        self.requests = []

    def open(self, req, timeout):
        self.requests.append(req)
        event = next(self.events)
        if isinstance(event, BaseException):
            raise event
        return BytesIO(json.dumps(event).encode())


def retry(status=429, wait="1"):
    headers = Message()
    headers["Retry-After"] = wait
    return HTTPError(
        "https://example.invalid",
        status,
        "failure",
        headers,
        BytesIO(b"Sensitive text omitted"),
    )


def client(monkeypatch, events):
    monkeypatch.setenv("ERP_TOKEN_TEST", "synthetic")
    server = target.Target(
        {
            "url": "http://localhost:5555",
            "token_env": "ERP_TOKEN_TEST",
            "database": "synthetic_db",
        }
    )
    server.transport = Transport(events)
    return server


def test_retry_429_preserves_payload_uuid_and_company(monkeypatch):
    server = client(monkeypatch, [retry(), {"ids": [100], "messages": []}])
    waits = []
    monkeypatch.setattr(target.time, "sleep", waits.append)
    key = uuid4()
    assert server.load(
        4, "res.partner", ["name"], [["__import__.k", "Example"]], key
    ) == ([100], 0)
    assert waits == [1]
    first, second = server.transport.requests
    assert first.data == second.data
    assert first.full_url.endswith("/erp/json/2/res.partner/load")
    assert dict(first.header_items())["Idempotency-key"] == str(key)
    assert dict(first.header_items())["X-erp-database"] == "synthetic_db"
    assert json.loads(first.data)["context"]["allowed_company_ids"] == [4]


@pytest.mark.parametrize(
    "event,method,key",
    [
        (URLError("disconnected"), "load", uuid4()),
        (retry(502), "load", uuid4()),
        (retry(), "write", None),
        (retry(wait="90"), "read", None),
    ],
)
def test_no_blind_retry(monkeypatch, event, method, key):
    server = client(monkeypatch, [event])
    with pytest.raises(MigrationError):
        server.call(1, "res.partner", method, {}, key)
    assert len(server.transport.requests) == 1


def test_import_row_error_redacted(monkeypatch):
    server = client(
        monkeypatch,
        [
            {
                "ids": False,
                "messages": [
                    {
                        "type": "error",
                        "field": "name",
                        "rows": {"from": 2, "to": 2},
                        "message": "customer secret",
                    }
                ],
            }
        ],
    )
    with pytest.raises(MigrationError, match="name") as result:
        server.load(1, "res.partner", ["name"], [["__import__.r", "s"]], uuid4())
    assert "customer secret" not in str(result.value)


def test_request_size_refusal_is_typed_and_redacted(monkeypatch):
    server = client(monkeypatch, [retry(413)])
    with pytest.raises(target.RequestTooLarge, match="413") as error:
        server.load(
            1, "res.partner", ["name"], [["__import__.row", "sensitive"]], uuid4()
        )
    assert "sensitive" not in str(error.value).lower()
    assert len(server.transport.requests) == 1


def test_atomic_draft_assembly_restricted(monkeypatch):
    server = client(monkeypatch, [{}])
    with pytest.raises(MigrationError, match="Draft assembly"):
        server.call(
            1,
            "res.partner",
            "load",
            {"fields": ["id"]},
            uuid4(),
            assembling_journal=True,
        )
    with pytest.raises(MigrationError, match="Draft assembly"):
        server.call(
            1,
            "account.move",
            "load",
            {"fields": ["id"]},
            uuid4(),
            assembling_journal=True,
        )
    server.call(
        1,
        "account.move",
        "load",
        {"fields": ["id", "line_ids/id", "line_ids/balance"]},
        uuid4(),
        assembling_journal=True,
    )
    assert (
        json.loads(server.transport.requests[0].data)["context"]["check_move_validity"]
        is False
    )


def test_specific_settings_read_retries_rate_limit_without_write_key(monkeypatch):
    waits = []
    monkeypatch.setattr(target.time, "sleep", waits.append)
    server = client(monkeypatch, [retry(), {"values": []}])
    assert server.call(1, "ir.config.setting", "erp_read_values", {}) == {"values": []}
    assert waits == [1]
    other = client(monkeypatch, [retry()])
    with pytest.raises(MigrationError, match="429"):
        other.call(1, "unrelated.model", "erp_read_values", {})
    assert len(other.transport.requests) == 1
