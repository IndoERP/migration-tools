//! Keyset reads freeze an upper ID before the first page. Each related-row
//! batch uses that same ceiling even if the source is still receiving records.
use super::*;
use std::collections::BTreeMap;

const BATCH: usize = 500;
const ORDER: &str = "Odoo records changed before the final ID was read";
const COMPANY: &str = "Odoo record or mapping is outside the allowed companies";
type Call<'a> = dyn FnMut(&str, Value) -> Result<Value> + 'a;

pub(super) fn scope(req: &Request) -> Result<Vec<i64>> {
    Ok(Reader::new(req)?.companies.into_iter().collect())
}

pub(super) fn rpc_context(req: &Request) -> Result<(Value, BTreeSet<i64>)> {
    let reader = Reader::new(req)?;
    Ok((reader.context, reader.companies))
}

struct Reader {
    context: Value,
    companies: BTreeSet<i64>,
    size: usize,
    snapshot: bool,
}

fn array(mut data: Value, name: &str) -> Result<Vec<Value>> {
    match data.get_mut(name).map(Value::take) {
        Some(Value::Array(items)) => Ok(items),
        _ => Err(RECORD.into()),
    }
}

impl Reader {
    fn new(req: &Request) -> Result<Self> {
        let mut ctx = req.config.get("context").cloned().unwrap_or(json!({}));
        if !ctx.is_object() {
            return Err(SOURCE.into());
        }
        let mut companies = BTreeSet::new();
        if let Some(permitted) = ctx.get_mut("allowed_company_ids") {
            for value in permitted.as_array_mut().ok_or(COMPANY)? {
                let cid = id(value)?;
                companies.insert(cid);
                *value = json!(cid);
            }
            if companies.is_empty() {
                return Err(COMPANY.into());
            }
        }
        let selected = req.company.as_ref().map(id).transpose()?;
        let fixed = req.config.get("company_id").map(id).transpose()?;
        if selected.is_some() && fixed.is_some() && selected != fixed {
            return Err(COMPANY.into());
        }
        let forced = ctx.get("force_company").map(id).transpose()?;
        let current = ctx.get("company_id").map(id).transpose()?;
        let chosen = selected.or(fixed);
        if let Some(cid) = chosen.or(forced).or(current) {
            if (!companies.is_empty() && !companies.contains(&cid))
                || forced.is_some_and(|v| v != cid)
                || current.is_some_and(|v| v != cid)
            {
                return Err(COMPANY.into());
            }
            if chosen.is_some() || companies.is_empty() {
                companies = BTreeSet::from([cid]);
                ctx["allowed_company_ids"] = json!([cid]);
            }
            if chosen.is_some() || forced.is_some() {
                ctx["force_company"] = json!(cid);
            }
            if current.is_some() {
                ctx["company_id"] = json!(cid);
            }
        }
        ctx["active_test"] = json!(false);
        ctx["bin_size"] = json!(false);
        Ok(Self {
            context: ctx,
            companies,
            size: page_size(&req.config)?,
            snapshot: false,
        })
    }
    fn check_company(&self, row: &Value) -> Result<()> {
        let value = row.get("company_id").ok_or(COMPANY)?;
        if value.is_null() || value == false {
            return Ok(());
        }
        let key = if value.is_array() { &value[0] } else { value };
        if !self.companies.contains(&id(key)?) {
            return Err(COMPANY.into());
        }
        Ok(())
    }

    fn list(&self, call: &mut Call<'_>) -> Result<Value> {
        let mut names = BTreeSet::new();
        loop {
            let page = array(
                call(
                    "odoo_list_models",
                    json!({"offset":names.len(),"limit":self.size}),
                )?,
                "models",
            )?;
            if page.is_empty() {
                return Ok(json!(names));
            }
            if page.len() > self.size || names.len() > 100000 {
                return Err(METADATA.into());
            }
            for row in page {
                let name = row["model"].as_str().filter(|n| model(n)).ok_or(METADATA)?;
                if !names.insert(name.to_owned()) {
                    return Err("Odoo model list changed while paging".into());
                }
            }
        }
    }
    fn discover(&self, call: &mut Call<'_>, entity: &str) -> Result<Value> {
        let mut reply = call(
            "odoo_get_model_metadata",
            json!({"model":entity,"context":self.context}),
        )?;
        if reply["model"]["name"] != entity {
            return Err(METADATA.into());
        }
        metadata(entity, reply["model"]["fields"].take(), false)
    }
    fn high_water(&self, call: &mut Call<'_>, entity: &str, domain: &[Value]) -> Result<i64> {
        let rows = array(
            call(
                "odoo_search_read",
                json!({"model":entity,"fields":["id"],"context":self.context,
          "domain":domain,"order":"id desc","limit":1}),
            )?,
            "records",
        )?;
        match rows.as_slice() {
            [] => Ok(0),
            [row] => row["id"].as_i64().filter(|v| *v > 0).ok_or(ORDER.into()),
            _ => Err(ORDER.into()),
        }
    }
    fn pages(
        &self,
        call: &mut Call<'_>,
        entity: &str,
        mut domain: Vec<Value>,
        fields: &[String],
        ceiling: Option<i64>,
        mut consume: impl FnMut(&mut Call<'_>, Vec<Value>) -> Result<()>,
    ) -> Result<()> {
        if let Some(id) = ceiling {
            domain.push(json!(["id", "<=", id]));
        }
        let upper = self.high_water(call, entity, &domain)?;
        if ceiling.is_some_and(|id| upper > id) {
            return Err(ORDER.into());
        }
        if ceiling.is_some() {
            domain.pop();
        }
        let mut last = 0;
        while last < upper {
            domain.push(json!(["id", ">", last]));
            domain.push(json!(["id", "<=", upper]));
            let page = array(
                call(
                    "odoo_search_read",
                    json!({"model":entity,"fields":fields,"context":self.context,
               "domain":domain,"order":"id asc","limit":self.size}),
                )?,
                "records",
            )?;
            domain.truncate(domain.len() - 2);
            if page.is_empty() || page.len() > self.size {
                return Err(ORDER.into());
            }
            for row in &page {
                last = row["id"]
                    .as_i64()
                    .filter(|v| last < *v && *v <= upper)
                    .ok_or(ORDER)?;
            }
            consume(call, page)?;
        }
        Ok(())
    }
    fn modules(&self, call: &mut Call<'_>) -> Result<Value> {
        let mut entries = Vec::new();
        self.pages(
            call,
            "ir.module.module",
            vec![json!(["state", "=", "installed"])],
            &["id", "name", "latest_version"].map(String::from),
            None,
            |_, rows| {
                for row in rows {
                    let name = row["name"].as_str().ok_or(RECORD)?;
                    let version = match row.get("latest_version").ok_or(RECORD)? {
                        Value::String(v) => Some(v).filter(|v| !v.is_empty()),
                        Value::Null | Value::Bool(false) => None,
                        _ => return Err(RECORD.into()),
                    };
                    entries.push(json!({"name":name,"version":version}));
                }
                Ok(())
            },
        )?;
        entries.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
        Ok(Value::Array(entries))
    }
    fn xmlids(&self, call: &mut Call<'_>, entity: &str, rows: &mut [Value]) -> Result<()> {
        let mut labels = BTreeMap::new();
        for row in rows.iter() {
            labels.insert(id(&row["id"])?, Vec::new());
        }
        let ids: Vec<_> = labels.keys().copied().collect();
        self.pages(
            call,
            "ir.model.data",
            vec![json!(["model", "=", entity]), json!(["res_id", "in", ids])],
            &["id", "module", "name", "res_id"].map(String::from),
            None,
            |_, aliases| {
                for alias in aliases {
                    let values = labels.get_mut(&id(&alias["res_id"])?).ok_or(RECORD)?;
                    let module = alias["module"].as_str().ok_or(RECORD)?;
                    let name = alias["name"].as_str().ok_or(RECORD)?;
                    values.push(format!("{module}.{name}"));
                }
                Ok(())
            },
        )?;
        for row in rows {
            let mut values = labels.remove(&id(&row["id"])?).ok_or(RECORD)?;
            values.sort();
            row["__xmlid"] = json!(values.first());
            row["__xmlids"] = json!(values);
        }
        Ok(())
    }
    fn scan(&self, req: &Request, call: &mut Call<'_>, emit: &mut Emit<'_>) -> Result<()> {
        let entity = req.entity.as_str();
        let meta = self.discover(call, entity)?;
        let read = req.operation == "read_binary";
        let fields = if read {
            std::slice::from_ref(&req.field)
        } else {
            &req.fields
        };
        let scoped = !self.companies.is_empty() && meta.get("company_id").is_some();
        let company_model = entity == "res.company" && !self.companies.is_empty();
        let binary = entity == "ir.attachment"
            && fields.iter().any(|f| matches!(f.as_str(), "datas" | "raw"));
        let mut requested = BTreeSet::from(["id"]);
        let mut aliases = Vec::new();
        for field in fields {
            if virtual_field(field) {
                continue;
            }
            if field != "id" && meta.get(field).is_none() {
                return Err("Check source field names and read permissions".into());
            }
            if meta[field]["company_dependent"] == true && self.companies.len() != 1 {
                return Err("Select one company for company-dependent fields".into());
            }
            if let Some(name) = meta[field]["alias_of"].as_str() {
                if !identifier(name) {
                    return Err(METADATA.into());
                }
                aliases.push((field.as_str(), name, fields.iter().any(|f| f == name)));
                requested.insert(name);
            } else {
                requested.insert(field);
            }
        }
        if scoped {
            requested.insert("company_id");
        }
        if binary {
            requested.extend(["type", "checksum", "file_size"]);
        }
        // Resolve field types once per extraction. Keep the JSON connector API
        // lossless and use stable relation IDs only in Studio CSV files.
        let mut projection = Vec::new();
        if self.snapshot {
            for field in fields {
                match meta[field]["type"].as_str() {
                    Some("many2one") => projection.push((field, true)),
                    Some("date" | "datetime" | "text" | "char" | "html" | "selection") => {
                        projection.push((field, false))
                    }
                    _ => {}
                }
            }
        }
        let requested: Vec<String> = requested.into_iter().map(String::from).collect();
        let mut consume = |call: &mut Call<'_>, mut rows: Vec<Value>| {
            if scoped || company_model {
                for row in &rows {
                    if company_model && !self.companies.contains(&id(&row["id"])?) {
                        return Err(COMPANY.into());
                    }
                    if scoped {
                        self.check_company(row)?;
                    }
                }
            }
            if fields.iter().any(|f| virtual_field(f)) {
                self.xmlids(call, entity, &mut rows)?;
            }
            for mut row in rows {
                for &(logical, physical, keep_both) in &aliases {
                    let value = row.get_mut(physical).ok_or(RECORD)?;
                    row[logical] = if keep_both {
                        value.clone()
                    } else {
                        value.take()
                    };
                }
                if binary && row["type"] != "binary" {
                    if read || row["type"] != "url" || !fields.iter().any(|f| f == "type") {
                        return Err(
                            "Filter URL attachments or include their type in the export".into()
                        );
                    }
                } else if binary || read {
                    for field in fields
                        .iter()
                        .filter(|f| read || matches!(f.as_str(), "datas" | "raw"))
                    {
                        let data = decoded(row.get(field).ok_or(RECORD)?)?;
                        if binary
                            && (row.get("file_size").is_none() || row.get("checksum").is_none())
                        {
                            return Err(RECORD.into());
                        }
                        if binary {
                            verify_blob(&data, &row)?;
                        }
                    }
                    if read {
                        return emit(take_binary(&mut row[&req.field]));
                    }
                }
                for &(name, relation) in &projection {
                    let value = row.get_mut(name).ok_or(RECORD)?;
                    if *value == false {
                        *value = Value::Null;
                    } else if relation && !value.is_null() {
                        let key = if value.is_array() { &value[0] } else { &*value };
                        *value = json!(id(key)?);
                    }
                }
                emit(select(row, fields)?)?;
            }
            Ok(())
        };
        if read {
            let key = id(&req.key)?;
            let rows = array(
                call(
                    "odoo_read",
                    json!({"model":entity,"ids":[key],"fields":requested,
                          "context":self.context}),
                )?,
                "records",
            )?;
            if rows.len() != 1 || rows[0]["id"] != key {
                return Err(RECORD.into());
            }
            return consume(call, rows);
        }
        let mut domain = match req.config["entities"][entity].get("domain") {
            Some(Value::Array(conditions)) => conditions.clone(),
            None => vec![],
            _ => return Err(SOURCE.into()),
        };
        if meta.get("active").is_some() || fields.iter().any(|f| f == "active") {
            domain.push(json!(["active", "in", [true, false]]));
        }
        if scoped {
            let mut permitted = vec![json!(false)];
            permitted.extend(self.companies.iter().map(|v| json!(v)));
            domain.push(json!(["company_id", "in", permitted]));
        }
        if company_model {
            domain.push(json!(["id", "in", self.companies]));
        }
        if req.operation == "rows_matching" {
            let keys: Vec<_> = req
                .ids
                .iter()
                .map(id)
                .collect::<Result<BTreeSet<_>>>()?
                .into_iter()
                .collect();
            let ceiling = if keys.len() > BATCH {
                Some(self.high_water(call, entity, &domain)?)
            } else {
                None
            };
            if ceiling == Some(0) {
                return Ok(());
            }
            for values in keys.chunks(BATCH) {
                let mut filter = domain.clone();
                filter.push(json!([req.field, "in", values]));
                self.pages(call, entity, filter, &requested, ceiling, &mut consume)?;
            }
            Ok(())
        } else {
            self.pages(call, entity, domain, &requested, None, consume)
        }
    }
}

pub(super) fn execute(req: &Request, emit: &mut Emit<'_>, snapshot: bool) -> Result<()> {
    let mut reader = Reader::new(req)?;
    reader.snapshot = snapshot;
    if matches!(req.operation.as_str(), "rpc_check" | "rpc_read") {
        let result = super::rpc::direct(req, reader.context, &reader.companies)?;
        return emit(result);
    }
    let mut run = |call: &mut Call<'_>| match req.operation.as_str() {
        "list_entities" => emit(reader.list(call)?),
        "module_inventory" => emit(reader.modules(call)?),
        "discover" => emit(reader.discover(call, &req.entity)?),
        _ => reader.scan(req, call, emit),
    };
    if req.config["type"] == "odoo-rpc" {
        let mut session = super::rpc::Session::connect(&req.config, None)?;
        run(&mut |name, args| session.tool(name, args, &reader.context))
    } else {
        let mut session = super::transport::Session::connect(&req.config)?;
        run(&mut |name, args| session.call(name, args))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> Request {
        Request {
            entity: "x.document".into(),
            operation: "rows".into(),
            config: json!({"page_size":2,"context":{"allowed_company_ids":[2,3]},
                         "entities":{"x.document":{"domain":[["checked","=",true]]}}}),
            company: Some(json!("2")),
            fields: vec!["id".into()],
            ..Default::default()
        }
    }
    #[test]
    fn company_restrictions_include_shared_rows_and_reject_mismatched_responses() {
        let mut req = request();
        let reader = Reader::new(&req).unwrap();
        assert_eq!(reader.context["allowed_company_ids"], json!([2]));
        assert_eq!(reader.context["force_company"], 2);
        assert!(reader.check_company(&json!({"company_id":false})).is_ok());
        assert!(
            reader
                .check_company(&json!({"company_id":[2,"Demo"]}))
                .is_ok()
        );
        assert!(reader.check_company(&json!({})).is_err());
        req.company = Some(json!(1));
        assert!(Reader::new(&req).is_err());
        req.company = Some(json!(2));
        let mut call = |name: &str, args: Value| {
            if name == "odoo_get_model_metadata" {
                return Ok(
                    json!({"model":{"name":"x.document","fields":{"company_id":{"type":"many2one"}}}}),
                );
            }
            assert!(args["domain"].as_array().unwrap().contains(&json!([
                "company_id",
                "in",
                [false, 2]
            ])));
            Ok(json!({"records":[{"id":1,"company_id":[3,"Other"]}]}))
        };
        assert_eq!(
            reader.scan(&req, &mut call, &mut |_| panic!()).unwrap_err(),
            COMPANY
        );
    }

    #[test]
    fn snapshot_uses_relation_ids_and_keeps_boolean_false() {
        let mut req = request();
        req.fields = vec!["company_id".into(), "date".into(), "active".into()];
        let mut reader = Reader::new(&req).unwrap();
        reader.snapshot = true;
        let mut rows = Vec::new();
        reader.scan(&req, &mut |name, args| {
            if name == "odoo_get_model_metadata" {
                return Ok(json!({"model":{"name":"x.document","fields":{
                    "company_id":{"type":"many2one"}, "date":{"type":"date"}, "active":{"type":"boolean"}
                }}}));
            }
            if args["order"] == "id desc" {
                return Ok(json!({"records":[{"id":2}]}));
            }
            Ok(json!({"records":[
                {"id":1,"company_id":[2,"Example"],"date":false,"active":false},
                {"id":2,"company_id":false,"date":"2026-12-01","active":true}
            ]}))
        }, &mut |row| { rows.push(row); Ok(()) }).unwrap();
        assert_eq!(rows[0], json!({"company_id":2,"date":null,"active":false}));
        assert_eq!(
            rows[1],
            json!({"company_id":null,"date":"2026-12-01","active":true})
        );
    }

    #[test]
    fn validates_fields_before_fetching_even_an_empty_page() {
        let mut req = request();
        req.company = None;
        req.config = json!({"type":"odoo-rpc"});
        for field in ["missing", "price"] {
            req.fields = vec![field.to_owned()];
            let reader = Reader::new(&req).unwrap();
            assert!(reader.scan(&req, &mut |name, _| {
                assert_eq!(name, "odoo_get_model_metadata");
                Ok(json!({"model":{"name":"x.document","fields":{"price":{"company_dependent":true}}}}))
            }, &mut |_| panic!()).is_err());
        }
    }

    #[test]
    fn rejects_ambiguous_company_context() {
        let mut req = request();
        req.config["context"]["company_id"] = json!(3);
        assert!(Reader::new(&req).is_err());
        req.config["context"] = json!({"force_company":3});
        assert!(Reader::new(&req).is_err());
    }

    #[test]
    fn fixed_company_and_force_company_cannot_silently_widen_the_scope() {
        let mut req = request();
        req.config["company_id"] = json!(3);
        assert!(Reader::new(&req).is_err());
        req.company = None;
        assert_eq!(
            Reader::new(&req).unwrap().context["allowed_company_ids"],
            json!([3])
        );
        req.config = json!({"context":{"force_company":"3"}});
        assert_eq!(
            Reader::new(&req).unwrap().context["allowed_company_ids"],
            json!([3])
        );
    }
    #[test]
    fn related_batches_reuse_the_original_bound_and_keep_archived_records() {
        let mut req = request();
        req.operation = "rows_matching".into();
        req.ids = (1..=501).map(Value::from).collect();
        req.ids.push(json!("501"));
        req.field = "parent_id".into();
        let reader = Reader::new(&req).unwrap();
        let mut probes = 0;
        let mut call = |tool: &str, args: Value| {
            if tool == "odoo_get_model_metadata" {
                return Ok(
                    json!({"model":{"name":"x.document","fields":{"active":{"type":"boolean"}}}}),
                );
            }
            assert_eq!(tool, "odoo_search_read");
            assert_eq!(args["context"]["active_test"], false);
            let domain = args["domain"].as_array().unwrap();
            assert!(domain.contains(&json!(["checked", "=", true])));
            assert!(domain.contains(&json!(["active", "in", [true, false]])));
            let Some(relation) = domain.iter().find(|expr| expr[0] == "parent_id") else {
                probes += 1;
                return Ok(json!({"records":[{"id":8}]}));
            };
            let keys = relation[2].as_array().unwrap();
            if args["order"] == "id desc" {
                assert!(domain.contains(&json!(["id", "<=", 8])));
            }
            assert!(keys.len() <= 500);
            let end = if keys.len() == 1 { 8 } else { 4 };
            Ok(json!({"records":[{"id":end}]}))
        };
        let mut rows = vec![];
        reader
            .scan(&req, &mut call, &mut |v| {
                rows.push(v);
                Ok(())
            })
            .unwrap();
        assert_eq!(rows, vec![json!({"id":4}), json!({"id":8})]);
        assert_eq!(probes, 1);
    }
    #[test]
    fn malformed_truncated_or_unstable_mcp_pages_are_rejected_before_emitting() {
        let reader = Reader::new(&request()).unwrap();
        for page in [
            json!([]),
            json!([null]),
            json!([{"id":4}]),
            json!([{"id":1},{"id":1}]),
        ] {
            let mut call = |_: &str, args: Value| {
                if args["order"] == "id desc" {
                    Ok(json!({"records":[{"id":3}]}))
                } else {
                    Ok(json!({"records":page}))
                }
            };
            assert!(
                reader
                    .pages(&mut call, "x.document", vec![], &[], None, |_, _| panic!())
                    .is_err()
            );
        }
    }
    #[test]
    fn aliases_and_sorted_external_ids_do_not_add_extra_projection_fields() {
        let mut req = request();
        req.entity = "stock.move.line".into();
        req.fields = ["product_uom_id", "__xmlid", "__xmlids"]
            .map(String::from)
            .to_vec();
        let reader = Reader::new(&req).unwrap();
        let mut call = |name: &str, args: Value| {
            if name == "odoo_get_model_metadata" {
                Ok(
                    json!({"model":{"name":"stock.move.line","fields":{"uom_id":{"type":"many2one"}}}}),
                )
            } else if args["model"] == "ir.model.data" {
                if args["order"] == "id desc" {
                    return Ok(json!({"records":[{"id":9}]}));
                }
                Ok(
                    json!({"records":[{"id":7,"res_id":2,"module":"z","name":"test"},
                                          {"id":9,"res_id":2,"module":"a","name":"test"}]}),
                )
            } else {
                Ok(json!({"records":[{"id":2,"uom_id":[4,"Unit"]}]}))
            }
        };
        let mut rows = vec![];
        reader
            .scan(&req, &mut call, &mut |v| {
                rows.push(v);
                Ok(())
            })
            .unwrap();
        assert_eq!(
            rows,
            vec![
                json!({"product_uom_id":[4,"Unit"],"__xmlid":"a.test","__xmlids":["a.test","z.test"]})
            ]
        );
    }
    #[test]
    fn attachment_alias_checks_record_id_and_declared_length() {
        let req = Request {
            entity: "ir.attachment".into(),
            operation: "read_binary".into(),
            field: "datas".into(),
            key: json!(3),
            ..request()
        };
        let reader = Reader::new(&req).unwrap();
        for (key, size, valid) in [(3, 3, true), (3, 4, false), (5, 3, false)] {
            let mut call = |name: &str, args: Value| {
                if name == "odoo_get_model_metadata" {
                    return Ok(
                        json!({"model":{"name":"ir.attachment","fields":{"raw":{"type":"binary"}}}}),
                    );
                }
                assert_eq!(name, "odoo_read");
                assert!(args["fields"].as_array().unwrap().contains(&json!("raw")));
                assert_eq!(args["context"]["bin_size"], false);
                Ok(
                    json!({"records":[{"id":key,"type":"binary","raw":"YWJj","file_size":size,"checksum":false}]}),
                )
            };
            let mut rows = vec![];
            let result = reader.scan(&req, &mut call, &mut |v| {
                rows.push(v);
                Ok(())
            });
            assert_eq!(result.is_ok(), valid);
            assert_eq!(rows, if valid { vec![json!("YWJj")] } else { vec![] });
        }
    }
}
