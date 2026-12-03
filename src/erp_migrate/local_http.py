"""Direct HTTP transport for service names in the reserved localhost namespace."""

import re
from urllib.parse import urlsplit, urlunsplit

import httpx

_LOCAL_NAME = re.compile(
    r"(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)*localhost\.?", re.ASCII
)


def loopback_address(host):
    if host == "::1":
        return "::1"
    if host == "127.0.0.1" or (
        host and len(host) <= 254 and _LOCAL_NAME.fullmatch(host)
    ):
        return "127.0.0.1"
    return None


def direct_url(url):
    parts = urlsplit(url)
    address = loopback_address(parts.hostname)
    if parts.scheme != "http" or address is None:
        return None
    netloc = "[::1]" if address == "::1" else address
    if parts.port is not None:
        netloc += f":{parts.port}"
    return urlunsplit(parts._replace(netloc=netloc))


def _local_request(origin, address, request):
    url = request.url
    if (url.scheme, url.host, url.port) != (origin.scheme, origin.host, origin.port):
        raise httpx.RequestError(
            "Local source requested a different service origin", request=request
        )
    headers = request.headers.copy()
    headers["Host"] = origin.netloc.decode("ascii")
    return httpx.Request(
        request.method,
        url.copy_with(host=address),
        headers=headers,
        stream=request.stream,
        extensions=request.extensions,
    )


class _LocalTransport(httpx.HTTPTransport):
    def __init__(self, origin, address):
        super().__init__(trust_env=False)
        self.origin, self.address = origin, address

    def handle_request(self, request):
        return super().handle_request(
            _local_request(self.origin, self.address, request)
        )


class _AsyncLocalTransport(httpx.AsyncHTTPTransport):
    def __init__(self, origin, address):
        super().__init__(trust_env=False)
        self.origin, self.address = origin, address

    async def handle_async_request(self, request):
        return await super().handle_async_request(
            _local_request(self.origin, self.address, request)
        )


def local_client_options(url, *, asynchronous=False):
    parts = urlsplit(url)
    address = loopback_address(parts.hostname)
    if parts.scheme != "http" or address is None:
        return {}
    impl = _AsyncLocalTransport if asynchronous else _LocalTransport
    return {"trust_env": False, "transport": impl(httpx.URL(url), address)}
