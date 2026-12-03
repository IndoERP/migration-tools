"""Read-only adapter contracts. Source values are data, including spreadsheet cells."""

import os
import re
from pathlib import Path
from urllib.parse import urlsplit

from ..local_http import loopback_address

NAME = re.compile(r"^[A-Za-z_][A-Za-z_0-9]*$")


class SourceError(ValueError):
    """An actionable source capability, configuration or data error."""


def identifier(value):
    if not isinstance(value, str) or not NAME.fullmatch(value):
        raise SourceError("Expected a technical field or collection name")
    return value


def secret(env_name):
    if not isinstance(env_name, str) or not NAME.fullmatch(env_name):
        raise SourceError("Expected the name of an environment variable")
    if not (value := os.environ.get(env_name)):
        raise SourceError(f"Set the environment variable {env_name}")
    return value


def service_url(url):
    if not isinstance(url, str):
        raise SourceError("Set a service root URL")
    parts = urlsplit(url)
    if (
        not parts.hostname
        or parts.username is not None
        or parts.password is not None
        or parts.query
        or parts.fragment
    ):
        raise SourceError("Service URL must contain only scheme, host, port and path")
    if parts.scheme != "https" and not (
        parts.scheme == "http" and loopback_address(parts.hostname) is not None
    ):
        raise SourceError("Use HTTPS for remote services")
    return url.rstrip("/")


def local_path(base, path):
    if not isinstance(path, str) or not path:
        raise SourceError("Set a source file or directory path")
    return (Path(base) / path).resolve()


def key_fields(value):
    values = value if isinstance(value, list) else [value]
    if not values:
        raise SourceError("Specify a stable resource key for pagination")
    return [identifier(x) for x in values]


def projected(record, fields, entity):
    if not isinstance(record, dict):
        raise SourceError(f"{entity} returned a non-object record")
    for name in fields:
        if name not in record:
            raise SourceError(f"{entity} did not return field {name}")
    return {name: record[name] for name in fields}


def page_size(config):
    size = config.get("page_size", 200)
    if type(size) is not int or size < 1 or size > 5000:
        raise SourceError("page_size must be an integer between 1 and 5000")
    return size


def odoo_company(value):
    """The mapping may encode a numeric Odoo company as a YAML string."""
    if (
        isinstance(value, bool)
        or not str(value).isascii()
        or not str(value).isdigit()
        or int(value) < 1
    ):
        raise SourceError(
            "An Odoo company mapping needs a positive numeric source company ID"
        )
    return int(value)
