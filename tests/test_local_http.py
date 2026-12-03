import asyncio
import socket
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import httpx
import pytest

from erp_migrate.mapping import MigrationError
from erp_migrate.sources.common import SourceError, service_url
from erp_migrate.sources.enterprise import EnterpriseSource
from erp_migrate.target import Target


@pytest.fixture
def site(monkeypatch):
    received = []

    class Server(BaseHTTPRequestHandler):
        def do_GET(self):
            received.append((self.client_address[0], self.headers["Host"], self.path))
            if self.path.endswith("/moved"):
                self.send_response(302)
                self.send_header("Location", "http://remote.invalid/private")
            else:
                self.send_response(200)
            self.end_headers()
            self.wfile.write(b"[]")

        def do_POST(self):
            self.rfile.read(int(self.headers["Content-Length"]))
            self.do_GET()

        def log_message(self, *args):
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Server)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    original = socket.getaddrinfo

    def only_loopback(host, *args, **kwargs):
        assert host in ("127.0.0.1", b"127.0.0.1", "::1", b"::1"), host
        return original(host, *args, **kwargs)

    monkeypatch.setattr(socket, "getaddrinfo", only_loopback)
    monkeypatch.setenv("HTTP_PROXY", "http://proxy.invalid:8080")
    monkeypatch.setenv("http_proxy", "http://proxy.invalid:8080")
    monkeypatch.setenv("ALL_PROXY", "http://proxy.invalid:8080")
    monkeypatch.setenv("NO_PROXY", "")
    monkeypatch.setenv("no_proxy", "")
    monkeypatch.setenv("ERP_TEST_LOCAL_TOKEN", "synthetic")
    try:
        yield f"http://source.qa.localhost:{server.server_port}", received
    finally:
        server.shutdown()
        thread.join()
        server.server_close()


def test_target_and_sources_preserve_virtual_host_without_external_resolution_or_proxy(
    site,
):
    from erp_migrate.local_http import local_client_options

    origin, received = site
    target = Target({"url": origin, "token_env": "ERP_TEST_LOCAL_TOKEN"})
    assert target.call(2, "res.partner", "search", {}) == []
    with pytest.raises(MigrationError, match="HTTP 302"):
        target.call(2, "res.partner", "moved", {})
    source = EnterpriseSource(
        {"type": "sap-odata", "url": origin, "token_env": "ERP_TEST_LOCAL_TOKEN"}, "."
    )
    with source._client() as client:
        assert client.get(origin + "/sync").json() == []
        assert client.get(origin + "/moved").status_code == 302
        with pytest.raises(httpx.RequestError):
            client.get("http://remote.invalid/other")

    async def read_mcp():
        async with httpx.AsyncClient(
            **local_client_options(origin, asynchronous=True)
        ) as client:
            assert (await client.get(origin + "/async")).json() == []
            with pytest.raises(httpx.RequestError):
                await client.get("http://remote.invalid/other")

    asyncio.run(read_mcp())
    assert [r[2] for r in received] == [
        "/erp/json/2/res.partner/search",
        "/erp/json/2/res.partner/moved",
        "/sync",
        "/moved",
        "/async",
    ]
    assert {r[:2] for r in received} == {("127.0.0.1", origin.split("//")[1])}


@pytest.mark.parametrize(
    "url",
    [
        "http://localhost.example",
        "http://unrelatedlocalhost",
        "http://.localhost",
        "http://sub..localhost",
        "http://local_host.localhost",
        "http://user@a.localhost",
        "http://a.localhost.example",
    ],
)
def test_reject_cleartext_lookalikes_and_credentials(url, monkeypatch):
    monkeypatch.setenv("ERP_TEST_LOCAL_TOKEN", "synthetic")
    with pytest.raises((ValueError, MigrationError)):
        Target({"url": url, "token_env": "ERP_TEST_LOCAL_TOKEN"})
    with pytest.raises(SourceError):
        service_url(url)
