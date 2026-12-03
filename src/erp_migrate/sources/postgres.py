"""Inspect an operator-restored Odoo backup using repeatable-read, read-only transactions."""

import base64
from contextlib import contextmanager
from copy import copy
from pathlib import Path

from psycopg import Error, IsolationLevel, connect, sql
from psycopg.rows import dict_row

from .common import SourceError, identifier, local_path, odoo_company, page_size, secret
from .odoo_mcp import VIRTUAL, add_xmlid_metadata, checked_blob

I = sql.Identifier
S = sql.SQL


class PostgresSource:
    def __init__(self, config, base):
        self.config = config
        if any("domain" in spec for spec in config.get("entities", {}).values()):
            raise SourceError(
                "Use an ETL entity filter or the Odoo MCP reader for Odoo domains"
            )
        self.schema = identifier(config.get("schema", "public"))
        self.size = page_size(config)
        self.filestore = (
            local_path(base, config["filestore"]) if config.get("filestore") else None
        )

    def for_company(self, value):
        cid = odoo_company(value)
        fixed = self.config.get("company_id")
        if fixed is not None and cid != odoo_company(fixed):
            raise SourceError(
                "Mapped source company differs from the backup's configured company_id"
            )
        scoped = copy(self)
        scoped.config = {**self.config, "company_id": cid}
        return scoped

    def module_inventory(self):
        with self._db() as db:
            cols = self._cols(db, "ir_module_module")
            if not {"state", "name", "latest_version"} <= cols.keys():
                raise SourceError("Missing ir_module_module version metadata in backup")
            query = S(
                "SELECT name,latest_version AS version FROM {} WHERE state=%s ORDER BY name"
            )
            return list(
                db.execute(
                    query.format(self._table("ir_module_module")), ("installed",)
                )
            )

    @contextmanager
    def _db(self):
        try:
            with connect(
                secret(self.config.get("dsn_env")),
                row_factory=dict_row,
                connect_timeout=10,
            ) as db:
                db.read_only = True
                db.isolation_level = IsolationLevel.REPEATABLE_READ
                # Qualify tables ourselves; no user-defined operators/functions in search_path.
                db.execute("SET LOCAL search_path TO pg_catalog")
                yield db
        except Error as exc:
            code = exc.sqlstate or "connection"
            raise SourceError(
                f"Odoo backup read failed ({code}); check schema and read grants"
            ) from None

    def _table(self, name):
        return I(self.schema, identifier(name))

    def _model_table(self, entity):
        spec = self.config.get("entities", {}).get(entity, {})
        return identifier(spec.get("table", entity.replace(".", "_")))

    def _cols(self, db, table):
        records = db.execute(
            "SELECT column_name, data_type FROM information_schema.columns "
            "WHERE table_schema=%s AND table_name=%s",
            (self.schema, table),
        )
        return {r["column_name"]: r["data_type"] for r in records}

    def list_entities(self):
        with self._db() as db:
            cols = self._cols(db, "ir_model")
            if "model" not in cols:
                raise SourceError(
                    "Expected restored Odoo ir_model metadata in the configured schema"
                )
            query = S("SELECT model FROM {}").format(self._table("ir_model"))
            if "transient" in cols:
                query += S(" WHERE NOT COALESCE(transient, false)")
            return [r["model"] for r in db.execute(query + S(" ORDER BY model"))]

    def _metadata(self, db, entity):
        table = self._model_table(entity)
        cols = self._cols(db, table)
        if "id" not in cols:
            raise SourceError(
                f"Missing table or record id for {entity}; configure its physical table"
            )
        registry = self._cols(db, "ir_model_fields")
        if not {"model", "name", "ttype"} <= registry.keys():
            raise SourceError("Expected Odoo field metadata in the restored schema")
        attributes = [
            "name",
            "ttype",
            "relation",
            "relation_field",
            "relation_table",
            "column1",
            "column2",
            "company_dependent",
            "translate",
            "required",
            "readonly",
            "state",
        ]
        available = [x for x in attributes if x in registry]
        query = S("SELECT {} FROM {} WHERE model=%s").format(
            S(", ").join(map(I, available)), self._table("ir_model_fields")
        )
        info = {
            r["name"]: {**r, "type": r["ttype"]} for r in db.execute(query, (entity,))
        }
        for field, pg_type in cols.items():
            info.setdefault(field, {"type": pg_type})["storage"] = pg_type
        for meta in info.values():
            meta["physical_column"] = "storage" in meta
        if entity == "ir.attachment":
            info.setdefault("datas", {"type": "binary"})["virtual"] = True
        if (
            entity == "stock.move.line"
            and "product_uom_id" not in info
            and "uom_id" in info
        ):
            info["product_uom_id"] = {**info["uom_id"], "alias_of": "uom_id"}
        return add_xmlid_metadata(info)

    def discover(self, entity):
        with self._db() as db:
            return self._metadata(db, entity)

    def _expression(self, field, meta):
        field = meta.get("alias_of", field)
        if meta.get("company_dependent"):
            if meta.get("storage") != "jsonb":
                raise SourceError(
                    f"{field} needs Odoo MCP to resolve legacy company properties"
                )
            cid = self.config.get("company_id")
            if type(cid) is not int or cid <= 0:
                raise SourceError(
                    f"Set company_id for company-dependent backup field {field}"
                )
            return S("r.{} -> {}").format(I(field), sql.Literal(str(cid)))
        if meta.get("physical_column"):
            if meta.get("translate") and meta.get("storage") == "jsonb":
                lang = str(self.config.get("lang", "en_US"))
                return S("COALESCE(r.{} ->> {}, r.{} ->> 'en_US')").format(
                    I(field), sql.Literal(lang), I(field)
                )
            if meta.get("translate") and self.config.get("lang", "en_US") != "en_US":
                raise SourceError(
                    f"{field} needs Odoo MCP to resolve legacy translations"
                )
            return S("r.{}").format(I(field))
        if (
            meta["type"] == "one2many"
            and meta.get("relation_field")
            and meta.get("relation")
        ):
            table = self._table(self._model_table(meta["relation"]))
            inverse = I(identifier(meta["relation_field"]))
            return S(
                "ARRAY(SELECT c.id FROM {} c WHERE c.{}=r.id ORDER BY c.id)"
            ).format(table, inverse)
        if meta["type"] == "many2many" and all(
            meta.get(k) for k in ("relation_table", "column1", "column2")
        ):
            table = self._table(meta["relation_table"])
            left, right = (I(identifier(meta[x])) for x in ("column1", "column2"))
            return S(
                "ARRAY(SELECT l.{} FROM {} l WHERE l.{}=r.id ORDER BY l.{})"
            ).format(right, table, left, right)
        raise SourceError(
            f"Backup cannot compute {field}; use Odoo MCP or export that field"
        )

    def _attachment(self, record):
        if record.get("type", "binary") != "binary":
            raise SourceError(
                "URL attachment requires an explicit external file export"
            )
        if name := record.get("store_fname"):
            if self.filestore is None:
                raise SourceError(
                    "Set filestore to the restored database's attachment directory"
                )
            if Path(name).is_absolute() or ".." in Path(name).parts:
                raise SourceError("Invalid attachment path in the restored database")
            path = (self.filestore / name).resolve()
            if not path.is_relative_to(self.filestore):
                raise SourceError("Attachment path leaves the configured filestore")
            try:
                data = path.read_bytes()
            except OSError:
                raise SourceError(
                    "Missing or unreadable blob in the restored filestore"
                ) from None
        else:
            data = bytes(record.get("db_datas") or b"")
        return checked_blob(data, record.get("checksum"), record.get("file_size"))

    def _scan(self, db, entity, fields, key=None):
        metadata = self._metadata(db, entity)
        if missing := set(fields).difference(metadata):
            raise SourceError(
                f"Missing backup fields in {entity}: {', '.join(sorted(missing))}"
            )
        binary_fields = (
            {"datas", "raw"}.intersection(fields)
            if entity == "ir.attachment"
            else set()
        )
        binary = bool(binary_fields)
        selected = [f for f in fields if f not in VIRTUAL and f not in binary_fields]
        if binary:
            if not {"store_fname", "db_datas"}.intersection(metadata):
                raise SourceError("Missing restored attachment storage columns")
            selected.extend(
                f
                for f in ("store_fname", "db_datas", "checksum", "file_size", "type")
                if f in metadata
            )
        selected = list(dict.fromkeys(["id", *selected]))
        expressions = [
            S("{} AS {}").format(self._expression(f, metadata[f]), I(f))
            for f in selected
        ]
        if VIRTUAL.intersection(fields):
            expressions.append(
                S(
                    "ARRAY(SELECT d.module || '.' || d.name FROM {} d "
                    "WHERE d.model={} AND d.res_id=r.id ORDER BY d.module,d.name) AS __xmlids"
                ).format(self._table("ir_model_data"), sql.Literal(entity))
            )
        query = S("SELECT {} FROM {} r").format(
            S(", ").join(expressions), self._table(self._model_table(entity))
        )
        if key is not None:
            query += S(" WHERE r.id={}").format(sql.Literal(int(key)))
        with db.cursor(name="erp_migration_source") as cursor:
            cursor.itersize = self.size
            cursor.execute(query + S(" ORDER BY r.id"))
            for row in cursor:
                if "__xmlid" in fields:
                    row["__xmlid"] = next(iter(row["__xmlids"]), None)
                if (
                    binary
                    and row.get("type", "binary") != "binary"
                    and "type" in fields
                ):
                    row.update(dict.fromkeys(binary_fields, None))
                elif binary:
                    row.update(
                        dict.fromkeys(
                            binary_fields,
                            base64.b64encode(self._attachment(row)).decode("ascii"),
                        )
                    )
                for f in fields:
                    if metadata[f].get("company_dependent") and row[f] is None:
                        raise SourceError(
                            f"{f} requires Odoo MCP to resolve its company default"
                        )
                    if isinstance(row[f], (bytes, memoryview)):
                        row[f] = base64.b64encode(row[f]).decode("ascii")
                yield {name: row[name] for name in fields}

    def rows(self, entity, fields):
        with self._db() as db:
            yield from self._scan(db, entity, fields)

    def read_binary(self, entity, key, field):
        with self._db() as db:
            record = next(self._scan(db, entity, [field], key), None)
            if record is None:
                raise SourceError("Attachment record is missing in the restored backup")
            try:
                return base64.b64decode(record[field] or "", validate=True)
            except (ValueError, TypeError):
                raise SourceError(
                    "Backup field does not contain a binary value"
                ) from None
