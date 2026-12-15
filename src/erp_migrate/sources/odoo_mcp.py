"""Read the public odoo-rust-mcp tool envelopes through an MCP session."""

import base64
import binascii
import hashlib
import json
from contextlib import AsyncExitStack, ExitStack, asynccontextmanager, contextmanager
from copy import copy

import httpx

from ..local_http import local_client_options
from .common import SourceError, odoo_company, page_size, projected, secret, service_url

VIRTUAL = {"__xmlid", "__xmlids"}
MATCH_BATCH = 500


def add_xmlid_metadata(fields):
    return {
        **fields,
        "__xmlid": {"type": "char", "virtual": True, "label": "First external ID"},
        "__xmlids": {"type": "list", "virtual": True, "label": "All external IDs"},
    }


def checked_blob(value, checksum, size=None):
    if (size is not None and len(value) != size) or (
        checksum and hashlib.sha1(value).hexdigest() != checksum
    ):
        raise SourceError("Attachment size or SHA-1 differs from Odoo's metadata")
    return value


class McpSource:
    def __init__(self, config, base):
        self.config = config
        self.size = page_size(config)
        self._aliases = {}
        self._active_models = set()
        self.instance = config.get("instance")
        if not isinstance(self.instance, str) or not self.instance.strip():
            raise SourceError("Specify the configured Odoo MCP instance alias")
        if bool(config.get("url")) == bool(config.get("command")):
            raise SourceError("Select either an MCP URL or a stdio command")
        self.ctx = {
            **config.get("context", {}),
            "active_test": False,
            "bin_size": False,
        }

    def for_company(self, value):
        cid = odoo_company(value)
        permitted = self.config.get("context", {}).get("allowed_company_ids")
        if permitted is not None and cid not in permitted:
            raise SourceError(
                "Mapped source company is outside configured allowed_company_ids"
            )
        scoped = copy(self)
        scoped._aliases = {}
        scoped._active_models = set()
        scoped.ctx = {**self.ctx, "allowed_company_ids": [cid], "force_company": cid}
        return scoped

    def module_inventory(self):
        with self._connection() as call:
            fields = ["id", "name", "latest_version"]
            return sorted(
                (
                    {"name": row["name"], "version": row["latest_version"] or None}
                    for page in self._pages(
                        call, "ir.module.module", [["state", "=", "installed"]], fields
                    )
                    for row in page
                ),
                key=lambda info: info["name"],
            )

    @asynccontextmanager
    async def _connected(self):
        from mcp import ClientSession, StdioServerParameters
        from mcp.client.stdio import stdio_client
        from mcp.client.streamable_http import streamablehttp_client

        async with AsyncExitStack() as stack:
            if url := self.config.get("url"):
                headers = {}
                if key := self.config.get("token_env"):
                    headers["Authorization"] = "Bearer " + secret(key)

                def http_client(headers=None, timeout=None, auth=None):
                    return httpx.AsyncClient(
                        headers=headers,
                        timeout=timeout,
                        auth=auth,
                        follow_redirects=False,
                        **local_client_options(url, asynchronous=True),
                    )

                transport = streamablehttp_client(
                    service_url(url), headers=headers, httpx_client_factory=http_client
                )
            else:
                import subprocess

                args = self.config.get("args", [])
                if not isinstance(args, list) or not all(
                    isinstance(a, str) for a in args
                ):
                    raise SourceError("MCP stdio args must be a list of strings")
                params = StdioServerParameters(
                    command=self.config["command"],
                    args=args,
                    env={
                        k: secret(v) for k, v in self.config.get("env_refs", {}).items()
                    },
                )
                # Upstream stderr may contain connection details or row values.
                transport = stdio_client(params, errlog=subprocess.DEVNULL)
            streams = await stack.enter_async_context(transport)
            session = await stack.enter_async_context(ClientSession(*streams[:2]))
            await session.initialize()
            names, cursors = set(), set()
            cursor = None
            while True:
                tools = await session.list_tools(cursor=cursor)
                names.update(tool.name for tool in tools.tools)
                cursor = tools.nextCursor
                if not cursor:
                    break
                if cursor in cursors:
                    raise SourceError("MCP tools/list repeated its cursor")
                cursors.add(cursor)
            yield session, names

    @contextmanager
    def _connection(self):
        from anyio.from_thread import start_blocking_portal

        # Close the async transports normally even when the consumer rejects a row;
        # otherwise an SDK task group can bury the field/ACL error in an ExceptionGroup.
        stack = ExitStack()
        try:
            portal = stack.enter_context(start_blocking_portal())
            session, available = stack.enter_context(
                portal.wrap_async_context_manager(self._connected())
            )

            def call(name, **args):
                if name not in available:
                    raise SourceError(f"Enable read tool {name} on the MCP service")
                result = portal.call(
                    session.call_tool, name, {"instance": self.instance, **args}
                )
                if result.isError:
                    raise SourceError(
                        f"{name} failed; check source ACLs and instance configuration"
                    )
                data = result.structuredContent
                if isinstance(data, dict) and "result" not in data:
                    return data
                for block in result.content:
                    if block.type == "text":
                        try:
                            data = json.loads(block.text)
                        except ValueError:
                            break
                        if isinstance(data, dict):
                            return data
                raise SourceError(f"Invalid response from {name}")

            yield call
        except (OSError, httpx.HTTPError, ExceptionGroup, TimeoutError):
            raise SourceError(
                "Odoo MCP session failed; check its transport and configuration"
            ) from None
        finally:
            stack.close()

    def list_entities(self):
        with self._connection() as call:
            names = set()
            offset = 0
            while True:
                models = call("odoo_list_models", offset=offset, limit=self.size).get(
                    "models"
                )
                if not isinstance(models, list):
                    raise SourceError("Odoo MCP returned invalid model metadata")
                if not models:
                    break
                for model in models:
                    if model["model"] in names:
                        raise SourceError("Odoo model list changed while paging")
                    names.add(model["model"])
                offset += len(models)
            return sorted(names)

    def discover(self, entity):
        with self._connection() as call:
            info = call("odoo_get_model_metadata", model=entity, context=self.ctx).get(
                "model", {}
            )
            if info.get("name") != entity or not isinstance(info.get("fields"), dict):
                raise SourceError(f"Missing model metadata for {entity}")
            fields = dict(info["fields"])
            aliases = {}
            if entity == "ir.attachment" and "datas" not in fields and "raw" in fields:
                aliases["datas"] = "raw"
            if (
                entity == "stock.move.line"
                and "product_uom_id" not in fields
                and "uom_id" in fields
            ):
                aliases["product_uom_id"] = "uom_id"
            for logical, physical in aliases.items():
                fields[logical] = {**fields[physical], "alias_of": physical}
            if "active" in fields:
                self._active_models.add(entity)
            self._aliases[entity] = aliases
            return add_xmlid_metadata(fields)

    def _field_aliases(self, entity, fields):
        if (
            entity == "ir.attachment"
            and "datas" in fields
            or entity == "stock.move.line"
            and "product_uom_id" in fields
        ) and entity not in self._aliases:
            self.discover(entity)
        return self._aliases.get(entity, {})

    @staticmethod
    def _decode_attachment(record, field):
        try:
            data = base64.b64decode(record[field] or "", validate=True)
        except (binascii.Error, ValueError, TypeError):
            raise SourceError("Odoo did not return a base64 binary value") from None
        return checked_blob(data, record.get("checksum"), record.get("file_size"))

    def _search(self, call, entity, domain, fields, order="id asc", limit=None):
        page = call(
            "odoo_search_read",
            model=entity,
            fields=fields,
            context=self.ctx,
            order=order,
            domain=domain,
            limit=self.size if limit is None else limit,
        )
        rows = page.get("records")
        if not isinstance(rows, list):
            raise SourceError(f"Odoo MCP returned an invalid record page for {entity}")
        return rows

    def _high_water(self, call, entity, domain):
        head = self._search(call, entity, domain, ["id"], order="id desc", limit=1)
        if not head:
            return 0
        if len(head) != 1 or not isinstance(head[0], dict):
            raise SourceError(f"Invalid high-water response for {entity}")
        upper = head[0].get("id")
        if type(upper) is not int or upper <= 0:
            raise SourceError(f"Missing high-water ID for {entity}")
        return upper

    def _pages(self, call, entity, domain, fields, ceiling=None):
        last = 0
        probe = domain if ceiling is None else [*domain, ["id", "<=", ceiling]]
        upper = self._high_water(call, entity, probe)
        if ceiling is not None and upper > ceiling:
            raise SourceError(f"Related rows exceed the high-water ID for {entity}")
        while last < upper:
            page = self._search(
                call, entity, [*domain, ["id", ">", last], ["id", "<=", upper]], fields
            )
            if not page:
                raise SourceError(
                    f"Records in {entity} changed before the high-water ID was read"
                )
            for row in page:
                current = row.get("id") if isinstance(row, dict) else None
                if type(current) is not int or not last < current <= upper:
                    raise SourceError(f"Unstable record order for {entity}")
                last = current
            yield page

    def rows(self, entity, fields):
        yield from self._rows(entity, fields)

    def rows_matching(self, entity, fields, field, ids):
        """Keyset-read only related rows of the selected payroll company and period."""
        keys = sorted({odoo_company(k) for k in ids})
        if keys:
            yield from self._rows(entity, fields, (field, keys))

    def _matching_pages(self, call, entity, domain, fields, field, keys):
        # Freeze one ID ceiling before reading the first batch. Each batch still
        # needs its own final matching ID because related IDs can be sparse.
        ceiling = None
        if len(keys) > MATCH_BATCH:
            ceiling = self._high_water(call, entity, domain)
            if not ceiling:
                return
        for start in range(0, len(keys), MATCH_BATCH):
            batch = [*domain, [field, "in", keys[start : start + MATCH_BATCH]]]
            yield from self._pages(call, entity, batch, fields, ceiling)

    def _rows(self, entity, fields, match=None):
        column_aliases = self._field_aliases(entity, fields)
        binary = entity == "ir.attachment" and "datas" in fields
        requested = list(
            dict.fromkeys(
                [
                    "id",
                    *(column_aliases.get(x, x) for x in fields if x not in VIRTUAL),
                    *(("checksum", "file_size", "type") if binary else ()),
                ]
            )
        )
        domain = self.config.get("entities", {}).get(entity, {}).get("domain", [])
        # Several Odoo 16 MCP deployments still apply active_test to search_read unless
        # an explicit active domain is present. Historical salary lines refer to archived rules.
        if "active" in fields or entity in self._active_models:
            domain = [*domain, ["active", "in", [True, False]]]
        with self._connection() as call:
            pages = (
                self._pages(call, entity, domain, requested)
                if match is None
                else self._matching_pages(call, entity, domain, requested, *match)
            )
            for page in pages:
                if VIRTUAL.intersection(fields):
                    refs = {r["id"]: [] for r in page}
                    filt = [["model", "=", entity], ["res_id", "in", list(refs)]]
                    for aliases in self._pages(
                        call, "ir.model.data", filt, ["id", "module", "name", "res_id"]
                    ):
                        for alias in aliases:
                            refs[alias["res_id"]].append(
                                alias["module"] + "." + alias["name"]
                            )
                    for record in page:
                        aliases = sorted(refs[record["id"]])
                        record.update(
                            __xmlids=aliases, __xmlid=aliases[0] if aliases else None
                        )
                for record in page:
                    for logical, physical in column_aliases.items():
                        if logical in fields:
                            record[logical] = record[physical]
                    if binary and record["type"] == "binary":
                        self._decode_attachment(record, "datas")
                    elif binary and "type" not in fields:
                        raise SourceError(
                            "Filter URL attachments or include their type in the export"
                        )
                    yield projected(record, fields, entity)

    def read_binary(self, entity, key, field):
        physical = self._field_aliases(entity, [field]).get(field, field)
        fields = [physical]
        if entity == "ir.attachment" and field == "datas":
            fields += ["checksum", "file_size", "type"]
        with self._connection() as call:
            records = call(
                "odoo_read",
                model=entity,
                ids=[int(key)],
                fields=fields,
                context=self.ctx,
            ).get("records")
        if not isinstance(records, list) or len(records) != 1:
            raise SourceError("Attachment is missing or inaccessible")
        row = projected(records[0], fields, entity)
        if row.get("type", "binary") != "binary":
            raise SourceError(
                "URL attachment requires an explicit external file export"
            )
        return self._decode_attachment(row, physical)
