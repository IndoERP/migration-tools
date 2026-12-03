"""SAP and Dynamics OData readers and the Oracle Fusion collection/describe API."""

import json
from urllib.parse import unquote, urlencode, urljoin, urlsplit

import httpx
from defusedxml import ElementTree

from ..local_http import local_client_options
from .common import (
    SourceError,
    identifier,
    key_fields,
    page_size,
    projected,
    secret,
    service_url,
)


class EnterpriseSource:
    def __init__(self, config, base):
        self.config = config
        self.kind = config["type"]
        self.url = service_url(config.get("url"))
        self.size = page_size(config)
        self.entities = config.get("entities", {})
        self._catalog_cache = None

    def _client(self):
        headers = {
            "Accept": "application/json",
            "Prefer": f"odata.maxpagesize={self.size}",
        }
        auth = None
        if "token_env" in self.config:
            headers["Authorization"] = "Bearer " + secret(self.config["token_env"])
        elif "username_env" in self.config and "password_env" in self.config:
            auth = (
                secret(self.config["username_env"]),
                secret(self.config["password_env"]),
            )
        else:
            raise SourceError("Set token_env or both username_env and password_env")
        return httpx.Client(
            headers=headers, auth=auth, follow_redirects=False, timeout=60, **local_client_options(self.url)
        )

    @staticmethod
    def _get(client, url, accept=None):
        try:
            response = client.get(url, headers={"Accept": accept} if accept else {})
            response.raise_for_status()
        except httpx.HTTPStatusError as exc:
            raise SourceError(
                f"Source read returned HTTP {exc.response.status_code}"
            ) from None
        except httpx.RequestError:
            raise SourceError("Source read failed to connect or timed out") from None
        return response

    def _odata(self):
        if self._catalog_cache is not None:
            return self._catalog_cache
        with self._client() as client:
            xml = self._get(client, self.url + "/$metadata", "application/xml").content
        root = ElementTree.fromstring(xml)
        types, aliases, sets = {}, {}, {}
        for schema in root.findall(".//{*}Schema"):
            ns = schema.attrib["Namespace"]
            if alias := schema.get("Alias"):
                aliases[alias] = ns
            for typ in schema.findall("{*}EntityType"):
                types[ns + "." + typ.attrib["Name"]] = typ
            for entity in schema.findall("{*}EntityContainer/{*}EntitySet"):
                sets[entity.attrib["Name"]] = entity.attrib["EntityType"]

        def resolve(name):
            ns, _, local = name.rpartition(".")
            return aliases.get(ns, ns) + "." + local

        def definitions(name):
            props, keys, visited = {}, [], set()
            while name:
                name = resolve(name)
                if name in visited or name not in types:
                    raise SourceError("Unresolvable entity type in OData metadata")
                visited.add(name)
                typ = types[name]
                for prop in typ.findall("{*}Property"):
                    key = prop.attrib["Name"]
                    props.setdefault(
                        key,
                        {
                            "type": prop.attrib["Type"],
                            "required": prop.get("Nullable", "true") == "false",
                        },
                    )
                if not keys:
                    keys = [
                        p.attrib["Name"] for p in typ.findall("{*}Key/{*}PropertyRef")
                    ]
                name = typ.get("BaseType")
            return props, keys

        self._catalog_cache = {name: definitions(typ) for name, typ in sets.items()}
        return self._catalog_cache

    def _resource(self, name):
        spec = self.entities.get(name, {})
        return identifier(spec.get("resource", name)), spec

    def list_entities(self):
        if self.kind == "oracle":
            with self._client() as client:
                data = self._get(
                    client, self.url + "/describe?metadataMode=list"
                ).json()
            resources = data.get("Resources", data.get("resources"))
            if not isinstance(resources, dict):
                raise SourceError(
                    "Oracle catalog returned an unsupported resource list"
                )
            names = set(resources)
        else:
            names = set(self._odata())
        return sorted(names.union(self.entities))

    def discover(self, entity):
        resource, _ = self._resource(entity)
        if self.kind != "oracle":
            if resource not in self._odata():
                raise SourceError(f"Collection {resource} absent from OData metadata")
            return self._odata()[resource][0]
        with self._client() as client:
            data = self._get(client, f"{self.url}/{resource}/describe").json()
        resources = data.get("Resources", {})
        description = resources.get(resource)
        if description is None and len(resources) == 1:
            description = next(iter(resources.values()))
        if not isinstance(description, dict) or not isinstance(
            description.get("attributes"), list
        ):
            raise SourceError(f"Oracle returned unsupported metadata for {resource}")
        fields = {a["name"]: dict(a) for a in description["attributes"]}
        children = description.get("children", {})
        if isinstance(children, dict):
            for name in children:
                fields.setdefault(name, {"type": "child_resource", "selectable": False})
        return fields

    def _next(self, link, previous):
        if not isinstance(link, str):
            raise SourceError("Invalid source continuation link")
        absolute = urljoin(previous, link)
        base, new = urlsplit(self.url), urlsplit(absolute)
        path = unquote(new.path)
        if (
            new.scheme != base.scheme
            or new.netloc != base.netloc
            or new.fragment
            or "\\" in path
            or ".." in path.split("/")
            or not path.startswith(base.path + "/")
        ):
            raise SourceError("Source continuation is outside the configured service")
        return absolute

    def rows(self, entity, fields):
        if not fields:
            raise SourceError("Specify the fields to extract")
        resource, spec = self._resource(entity)
        names = [identifier(f) for f in fields]
        if self.kind == "oracle":
            keys = key_fields(spec.get("key"))
            params = {
                "fields": ",".join(names),
                "limit": self.size,
                "orderBy": ",".join(keys),
                "onlyData": "true",
                "offset": 0,
            }
        else:
            configured = spec.get("key")
            keys = key_fields(configured or self._odata().get(resource, ({}, []))[1])
            params = {"$select": ",".join(names), "$orderby": ",".join(keys)}
            if self.kind == "dynamics" and self.config.get("cross_company", False):
                params["cross-company"] = "true"
            if self.kind == "sap":
                params["$format"] = "json"
        endpoint = self.url + "/" + resource
        url = endpoint + "?" + urlencode(params)
        seen = set()
        with self._client() as client:
            while url:
                if url in seen:
                    raise SourceError(f"Repeated page while reading {entity}")
                seen.add(url)
                try:
                    page = self._get(client, url).json()
                except (json.JSONDecodeError, UnicodeDecodeError):
                    raise SourceError("Malformed JSON in source response") from None
                if not isinstance(page, dict):
                    raise SourceError(f"Malformed collection response for {entity}")
                if self.kind == "oracle":
                    records = page.get("items")
                    more = page.get("hasMore")
                    if type(more) is not bool:
                        raise SourceError("Oracle response omitted hasMore")
                    next_url = None
                    if more:
                        if not isinstance(records, list) or not records:
                            raise SourceError("Oracle reported an empty non-final page")
                        if "offset" in page and page["offset"] != params["offset"]:
                            raise SourceError(
                                "Oracle returned an unexpected page offset"
                            )
                        params["offset"] += len(records)
                        next_url = endpoint + "?" + urlencode(params)
                else:
                    payload = page.get("d", page)
                    if not isinstance(payload, dict):
                        raise SourceError(f"Malformed OData response for {entity}")
                    records = payload.get("results", payload.get("value"))
                    link = payload.get("__next", payload.get("@odata.nextLink"))
                    next_url = self._next(link, url) if link else None
                if not isinstance(records, list):
                    raise SourceError(f"Missing record array in {entity}")
                for record in records:
                    yield projected(record, names, entity)
                url = next_url
