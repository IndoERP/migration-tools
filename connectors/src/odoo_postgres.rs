//! Only query a restored source. Table and field names are validated and
//! quoted, data values are bound, and a scan uses one read-only snapshot.
use super::*;
use postgres::config::{Host, SslMode};
use postgres::fallible_iterator::FallibleIterator;
use postgres::{Client, Config, IsolationLevel, NoTls, Transaction};
use postgres_native_tls::MakeTlsConnector;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Component, Path};
use std::time::Duration;

const DB: &str = "Odoo PostgreSQL read failed. Check schema, TLS and read grants";
const STORE: &str = "Missing or invalid attachment path in the restored filestore";

fn pg<T>(_: T) -> String {
    DB.into()
}

fn connection(dsn: &str) -> Result<Client> {
    let mut cfg: Config = dsn.parse().map_err(pg)?;
    // Only a single named host can be matched to the certificate. Never
    // permit hostaddr to route an apparently local connection elsewhere.
    if !cfg.get_hostaddrs().is_empty() {
        return Err(DB.into());
    }
    let local = match cfg.get_hosts() {
        #[cfg(unix)]
        [Host::Unix(path)] if path.is_absolute() => true,
        [Host::Tcp(host)] if host.trim_end_matches('.').eq_ignore_ascii_case("localhost") => {
            cfg.hostaddr(std::net::Ipv4Addr::LOCALHOST.into());
            true
        }
        [Host::Tcp(host)] => host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback()),
        _ => return Err(DB.into()),
    };
    cfg.connect_timeout(Duration::from_secs(10)).application_name("erp-migration-connect")
        .options("-c default_transaction_read_only=on -c search_path=pg_catalog -c statement_timeout=120000");
    if local && cfg.get_ssl_mode() != SslMode::Require {
        return cfg.ssl_mode(SslMode::Disable).connect(NoTls).map_err(pg);
    }
    let tls = native_tls::TlsConnector::new().map_err(pg)?;
    cfg.ssl_mode(SslMode::Require)
        .connect(MakeTlsConnector::new(tls))
        .map_err(pg)
}

fn ident(s: &str) -> Result<String> {
    if s.len() > 63 || !identifier(s) {
        return Err(METADATA.into());
    }
    Ok(format!("\"{s}\""))
}

pub(super) fn scope(req: &Request) -> Result<Vec<i64>> {
    Ok(Source::new(req)?.company.into_iter().collect())
}

struct Source<'a> {
    req: &'a Request,
    schema: &'a str,
    company: Option<i64>,
    lang: &'a str,
}

impl<'a> Source<'a> {
    fn new(req: &'a Request) -> Result<Self> {
        let c = &req.config;
        if let Some(entities) = c.get("entities")
            && entities
                .as_object()
                .ok_or(SOURCE)?
                .values()
                .any(|spec| spec.get("domain").is_some())
        {
            return Err("Use an ETL entity filter or the Odoo MCP reader for Odoo domains".into());
        }
        let schema = c
            .get("schema")
            .map_or(Some("public"), Value::as_str)
            .ok_or(SOURCE)?;
        ident(schema)?;
        let lang = c
            .get("lang")
            .map_or(Some("en_US"), Value::as_str)
            .ok_or(SOURCE)?;
        if !identifier(lang) {
            return Err(SOURCE.into());
        }
        let fixed = c.get("company_id").map(id).transpose()?;
        let selected = req.company.as_ref().map(id).transpose()?;
        if selected.is_some() && fixed.is_some() && selected != fixed {
            return Err(
                "Mapped source company differs from the backup's configured company_id".into(),
            );
        }
        Ok(Self {
            req,
            schema,
            lang,
            company: selected.or(fixed),
        })
    }
    fn table(&self, name: &str) -> Result<String> {
        Ok(format!("{}.{}", ident(self.schema)?, ident(name)?))
    }
    fn physical(&self, entity: &str) -> Result<String> {
        if !model(entity) {
            return Err(METADATA.into());
        }
        let table = match self.req.config["entities"][entity].get("table") {
            None => entity.replace('.', "_"),
            Some(t) => t.as_str().ok_or(METADATA)?.to_owned(),
        };
        ident(&table)?;
        Ok(table)
    }
    fn columns(&self, db: &mut Transaction<'_>, table: &str) -> Result<BTreeMap<String, String>> {
        db.query(
            "SELECT column_name::text,data_type::text FROM information_schema.columns
            WHERE table_schema=$1 AND table_name=$2",
            &[&self.schema, &table],
        )
        .map_err(pg)?
        .into_iter()
        .map(|r| Ok((r.try_get(0).map_err(pg)?, r.try_get(1).map_err(pg)?)))
        .collect()
    }
    fn list(&self, db: &mut Transaction<'_>) -> Result<Value> {
        let columns = self.columns(db, "ir_model")?;
        let expr = if columns.contains_key("transient") {
            "WHERE NOT COALESCE(transient,false)"
        } else {
            ""
        };
        let sql = format!(
            "SELECT model::text FROM {} {expr} ORDER BY model",
            self.table("ir_model")?
        );
        let mut names = Vec::new();
        for row in db.query(&sql, &[]).map_err(pg)? {
            let name: String = row.try_get(0).map_err(pg)?;
            if !model(&name) {
                return Err(METADATA.into());
            }
            names.push(name);
        }
        Ok(json!(names))
    }
    fn modules(&self, db: &mut Transaction<'_>) -> Result<Value> {
        let sql = format!(
            "SELECT name::text,latest_version::text FROM {}
            WHERE state='installed' ORDER BY name",
            self.table("ir_module_module")?
        );
        let mut records = vec![];
        for row in db.query(&sql, &[]).map_err(pg)? {
            let name: String = row.try_get(0).map_err(pg)?;
            let version: Option<String> = row.try_get(1).map_err(pg)?;
            records.push(json!({"name":name,"version":version}));
        }
        Ok(Value::Array(records))
    }
    fn discover(&self, db: &mut Transaction<'_>) -> Result<Value> {
        let entity = &self.req.entity;
        let columns = self.columns(db, &self.physical(entity)?)?;
        if !columns.contains_key("id") {
            return Err("Missing table or record id. Configure its physical table".into());
        }
        let available = self.columns(db, "ir_model_fields")?;
        if !["model", "name", "ttype"]
            .iter()
            .all(|name| available.contains_key(*name))
        {
            return Err(METADATA.into());
        }
        let attrs = [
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
        .into_iter()
        .filter(|name| available.contains_key(*name))
        .map(ident)
        .collect::<Result<Vec<_>>>()?
        .join(",");
        let sql = format!(
            "SELECT row_to_json(f) FROM (SELECT {attrs} FROM {} WHERE model=$1) f",
            self.table("ir_model_fields")?
        );
        let mut fields = json!({});
        for row in db.query(&sql, &[entity]).map_err(pg)? {
            let mut f: Value = row.try_get(0).map_err(pg)?;
            let name = f["name"]
                .as_str()
                .filter(|name| identifier(name))
                .ok_or(METADATA)?
                .to_owned();
            if fields.get(&name).is_some() {
                return Err(METADATA.into());
            }
            f["type"] = f["ttype"].clone();
            f["physical_column"] = json!(columns.contains_key(&name));
            fields[&name] = f;
        }
        for (name, storage) in columns {
            if fields.get(&name).is_none() {
                fields[&name] = json!({"type":storage,"physical_column":true});
            }
            fields[&name]["storage"] = Value::String(storage);
        }
        metadata(entity, fields, true)
    }
    fn expression(
        &self,
        field: &str,
        meta: &Value,
        scope: impl FnOnce(&str) -> Result<String>,
    ) -> Result<String> {
        let name = ident(meta["alias_of"].as_str().unwrap_or(field))?;
        let storage = meta["storage"].as_str();
        if meta["company_dependent"] == true {
            if storage != Some("jsonb") {
                return Err("Use Odoo MCP for legacy company properties".into());
            }
            let cid = self
                .company
                .ok_or("Set company_id for company-dependent fields")?;
            return Ok(format!("r.{name} -> '{cid}'"));
        }
        if meta["physical_column"] == true {
            if meta["translate"] == true {
                if storage == Some("jsonb") {
                    // lang is a validated technical identifier.
                    return Ok(format!(
                        "COALESCE(r.{name} ->> '{}',r.{name} ->> 'en_US')",
                        self.lang
                    ));
                }
                if self.lang != "en_US" {
                    return Err("Use Odoo MCP for legacy translations".into());
                }
            }
            return Ok(match storage {
                Some("bytea") => format!("replace(encode(r.{name},'base64'),chr(10),'')"),
                Some("numeric" | "timestamp without time zone" | "timestamp with time zone") => {
                    format!("r.{name}::text")
                }
                _ => format!("r.{name}"),
            });
        }
        let attr = |key: &str| meta[key].as_str().ok_or(METADATA);
        match meta["type"].as_str() {
            Some("one2many") => {
                let relation = attr("relation")?;
                let table = self.table(&self.physical(relation)?)?;
                let inverse = ident(attr("relation_field")?)?;
                let condition = scope(relation)?;
                Ok(format!(
                    "ARRAY(SELECT c.id FROM {table} c WHERE c.{inverse}=r.id{condition} ORDER BY c.id)"
                ))
            }
            Some("many2many") => {
                let table = self.table(attr("relation_table")?)?;
                let left = ident(attr("column1")?)?;
                let right = ident(attr("column2")?)?;
                let join = if self.company.is_some() {
                    let relation = attr("relation")?;
                    let condition = scope(relation)?;
                    if condition.is_empty() {
                        String::new()
                    } else {
                        let target = self.table(&self.physical(relation)?)?;
                        format!(" JOIN {target} c ON c.id=l.{right}{condition}")
                    }
                } else {
                    String::new()
                };
                Ok(format!(
                    "ARRAY(SELECT l.{right} FROM {table} l{join} WHERE l.{left}=r.id ORDER BY l.{right})"
                ))
            }
            _ => Err("Backup cannot compute this field. Use Odoo MCP or export that field".into()),
        }
    }
    fn attachment(&self, row: &Value) -> Result<String> {
        let data = if let Some(name) = row["store_fname"].as_str().filter(|s| !s.is_empty()) {
            let store = self.req.config["filestore"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or(STORE)?;
            let path = Path::new(name);
            if path.is_absolute()
                || path
                    .components()
                    .any(|part| !matches!(part, Component::Normal(_)))
            {
                return Err(STORE.into());
            }
            let mut current = self
                .req
                .base
                .join(store)
                .canonicalize()
                .map_err(|_| STORE)?;
            for part in path.components() {
                current.push(part);
                if current.symlink_metadata().map_err(|_| STORE)?.is_symlink() {
                    return Err(STORE.into());
                }
            }
            let meta = current.metadata().map_err(|_| STORE)?;
            if !meta.is_file() || meta.len() > MAX_FILE as u64 {
                return Err(STORE.into());
            }
            let mut bytes = Vec::new();
            std::fs::File::open(&current)
                .map_err(|_| STORE)?
                .take(MAX_FILE as u64 + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| STORE)?;
            bytes
        } else {
            decoded(&row["db_datas"])?
        };
        verify_blob(&data, row)?;
        Ok(STANDARD.encode(data))
    }
    fn scan(&self, db: &mut Transaction<'_>, emit: &mut Emit<'_>) -> Result<()> {
        let r = self.req;
        let read = r.operation == "read_binary";
        let fields = if read {
            std::slice::from_ref(&r.field)
        } else {
            &r.fields
        };
        let metadata = self.discover(db)?;
        let is_binary = |name: &str| r.entity == "ir.attachment" && matches!(name, "datas" | "raw");
        let binary = fields.iter().any(|f| is_binary(f));
        let mut selected = BTreeSet::from(["id"]);
        for field in fields {
            if !metadata[field].is_object() {
                return Err("Missing backup field".into());
            }
            if !virtual_field(field) && !is_binary(field) {
                selected.insert(field);
            }
        }
        if binary {
            if !["store_fname", "db_datas"]
                .iter()
                .any(|f| metadata[*f]["physical_column"] == true)
            {
                return Err("Missing restored attachment storage columns".into());
            }
            selected.extend(
                ["store_fname", "db_datas", "checksum", "file_size", "type"]
                    .into_iter()
                    .filter(|f| metadata[*f]["physical_column"] == true),
            );
        }
        let mut expressions = vec![];
        for f in selected {
            // A shared record can also have company-specific children. Scope
            // those relations inside SQL before any IDs reach the projector.
            let expression = self.expression(f, &metadata[f], |relation| {
                let Some(cid) = self.company else {
                    return Ok(String::new());
                };
                if relation == "res.company" {
                    return Ok(format!(" AND c.id={cid}"));
                }
                let columns = self.columns(db, &self.physical(relation)?)?;
                if !columns.contains_key("id") {
                    return Err(METADATA.into());
                }
                if columns.contains_key("company_id") {
                    Ok(format!(" AND (c.company_id IS NULL OR c.company_id={cid})"))
                } else {
                    Ok(String::new())
                }
            })?;
            expressions.push(format!("{} AS {}", expression, ident(f)?));
        }
        if fields.iter().any(|f| virtual_field(f)) {
            // The model is already restricted to dotted technical names.
            let table = self.table("ir_model_data")?;
            expressions.push(format!(
                "ARRAY(SELECT d.module||'.'||d.name FROM {table} d WHERE d.model='{}'
              AND d.res_id=r.id ORDER BY d.module,d.name) AS __xmlids",
                r.entity
            ));
        }
        let mut filters = Vec::new();
        if let Some(cid) = self.company {
            if r.entity == "res.company" {
                filters.push(format!("r.id={cid}"));
            } else if metadata["company_id"]["physical_column"] == true {
                filters.push(format!("(r.company_id IS NULL OR r.company_id={cid})"));
            } else if metadata.get("company_id").is_some() {
                return Err("Use Odoo MCP to scope a computed company field".into());
            }
        }
        if read {
            filters.push(format!("r.id={}", id(&r.key)?));
        }
        let keys: Vec<i64> = r.ids.iter().map(id).collect::<Result<_>>()?;
        if r.operation == "rows_matching" {
            if metadata[&r.field]["physical_column"] != true {
                return Err("A stored relation key is required".into());
            }
            if keys.is_empty() {
                return Ok(());
            }
            filters.push(format!("r.{}=ANY($1::bigint[])", ident(&r.field)?));
        }
        let condition = if filters.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", filters.join(" AND "))
        };
        let sql = format!(
            "SELECT row_to_json(s) FROM (SELECT {} FROM {} r {condition} ORDER BY r.id) s",
            expressions.join(","),
            self.table(&self.physical(&r.entity)?)?
        );
        let portal = if r.operation == "rows_matching" {
            db.bind(&sql, &[&keys])
        } else {
            db.bind(&sql, &[])
        }
        .map_err(pg)?;
        let batch = page_size(&r.config)?;
        let mut last = 0;
        loop {
            let mut cursor = db.query_portal_raw(&portal, batch as i32).map_err(pg)?;
            let mut n = 0;
            while let Some(record) = cursor.next().map_err(pg)? {
                let mut row: Value = record.try_get(0).map_err(pg)?;
                let current = id(&row["id"])?;
                if current <= last {
                    return Err("Unstable Odoo record order".into());
                }
                last = current;
                n += 1;
                if fields.iter().any(|f| f == "__xmlid") {
                    row["__xmlid"] = row["__xmlids"][0].clone();
                }
                if binary {
                    let value = if row.get("type").is_some_and(|v| v != "binary") {
                        if !fields.iter().any(|f| f == "type") {
                            return Err("Export URL attachments separately".into());
                        }
                        Value::Null
                    } else {
                        Value::String(self.attachment(&row)?)
                    };
                    let mut requested = fields.iter().filter(|f| is_binary(f));
                    let first = requested.next().ok_or(RECORD)?;
                    if let Some(second) = requested.next() {
                        row[second] = value.clone();
                    }
                    row[first] = value;
                }
                for f in fields {
                    if metadata[f]["company_dependent"] == true && row[f].is_null() {
                        return Err("Use Odoo MCP to resolve the company default".into());
                    }
                }
                if read {
                    if !binary {
                        decoded(&row[&r.field])?;
                    }
                    emit(take_binary(&mut row[&r.field]))?;
                } else {
                    emit(select(row, fields)?)?;
                }
            }
            if n < batch {
                break;
            }
        }
        if read && last == 0 {
            return Err("Attachment record is missing in the restored backup".into());
        }
        Ok(())
    }
}

pub(super) fn execute(req: &Request, emit: &mut Emit<'_>) -> Result<()> {
    let source = Source::new(req)?;
    let mut client = connection(&crate::secret(&req.config["dsn_env"])?)?;
    let mut db = client
        .build_transaction()
        .isolation_level(IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()
        .map_err(pg)?;
    db.batch_execute("SET LOCAL search_path=pg_catalog")
        .map_err(pg)?;
    match req.operation.as_str() {
        "list_entities" => emit(source.list(&mut db)?)?,
        "module_inventory" => emit(source.modules(&mut db)?)?,
        "discover" => emit(source.discover(&mut db)?)?,
        _ => source.scan(&mut db, emit)?,
    }
    db.rollback().map_err(pg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_sql_fragments_from_request_or_restored_registry() {
        let req = Request {
            config: json!({"company_id":2}),
            ..Default::default()
        };
        let src = Source::new(&req).unwrap();
        let expression =
            |name: &str, meta: &Value| src.expression(name, meta, |_| Ok(String::new()));
        assert!(src.table("bad.name").is_err());
        assert!(
            expression(
                "lines",
                &json!({"type":"one2many","relation":"x.item","relation_field":"bad,name"})
            )
            .is_err()
        );
        assert!(expression("tags",&json!({"type":"many2many","relation_table":"bad table","column1":"l","column2":"r"})).is_err());
        assert!(
            expression(
                "property",
                &json!({"company_dependent":true,"storage":"text"})
            )
            .is_err()
        );
        assert!(expression("virtual_column", &json!({"type":"char"})).is_err());
        let req = Request {
            company: Some(json!(1)),
            ..req
        };
        assert!(Source::new(&req).is_err());
        for config in [
            json!({"lang":"bad'"}),
            json!({"schema":"bad.schema"}),
            json!({"entities":{"x.item":{"domain":[]}}}),
        ] {
            assert!(
                Source::new(&Request {
                    config,
                    ..Default::default()
                })
                .is_err()
            );
        }
    }

    #[test]
    fn rejects_absolute_and_parent_attachment_paths() {
        let req = Request {
            config: json!({"filestore":"test"}),
            ..Default::default()
        };
        let source = Source::new(&req).unwrap();
        for path in ["../document", "/document", "a/../../document"] {
            assert!(source.attachment(&json!({"store_fname":path})).is_err());
        }
        assert_eq!(
            source
                .attachment(&json!({"db_datas":"YWJj","file_size":3}))
                .unwrap(),
            "YWJj"
        );
    }
}
