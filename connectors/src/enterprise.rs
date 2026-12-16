//! Read-only paged OData (SAP and Dynamics) and Oracle Fusion collections.
use crate::{Request, identifier, secret, service_url};
use base64::{Engine, engine::general_purpose::STANDARD};
use percent_encoding::percent_decode_str;
use quick_xml::{
    Reader, XmlVersion,
    events::{BytesStart, Event},
};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    time::Duration,
};
use url::{Host, Position, Url};

type Result<T> = std::result::Result<T, String>;
type Fields = Map<String, Value>;
const BAD_XML: &str = "Malformed OData metadata";
const BAD_PAGE: &str = "Malformed source page";
const LINK: &str = "Source continuation is outside the configured service";
const REQUEST_ERROR: &str = "Source read failed to connect or timed out";
const MAX_BODY: u64 = 32 * 1024 * 1024;

fn authorization(config: &Value) -> Result<String> {
    if config.get("token_env").is_some() {
        let token = secret(&config["token_env"])?;
        if token.chars().any(char::is_control) {
            return Err("Invalid bearer credential".into());
        }
        Ok(format!("Bearer {token}"))
    } else {
        let user = secret(&config["username_env"])?;
        let password = secret(&config["password_env"])?;
        if user.contains(':') {
            return Err("Invalid basic authentication username".into());
        }
        Ok(format!(
            "Basic {}",
            STANDARD.encode(format!("{user}:{password}"))
        ))
    }
}

struct Service {
    agent: ureq::Agent,
    auth: String,
    root: Url,
    size: u64,
}

impl Service {
    fn new(config: &Value, auth: String) -> Result<Self> {
        let size = config
            .get("page_size")
            .map_or(Some(200), Value::as_u64)
            .filter(|s| (1..=5000).contains(s))
            .ok_or("page_size must be an integer between 1 and 5000")?;
        let mut root = service_url(config["url"].as_str().ok_or("Set a service URL")?)?;
        root.set_path(&format!("{}/", root.path().trim_end_matches('/')));
        Ok(Self {
            agent: ureq::Agent::config_builder()
                .proxy(None)
                .max_redirects(0)
                .http_status_as_error(false)
                .timeout_global(Some(Duration::from_secs(60)))
                .build()
                .new_agent(),
            auth,
            root,
            size,
        })
    }

    fn endpoint(&self, path: &str) -> Result<Url> {
        self.root
            .join(path)
            .map_err(|_| "Invalid source path".into())
    }

    fn next(&self, previous: &Url, link: &str) -> Result<Url> {
        // Check the original path before URL parsing can normalize dot segments.
        let path = link.split('?').next().unwrap_or("");
        let decoded = percent_decode_str(path).decode_utf8().map_err(|_| LINK)?;
        if link.len() > 65536
            || link
                .chars()
                .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
            || decoded.contains(['\\', '%'])
            || decoded.chars().any(char::is_control)
            || decoded.split('/').any(|s| s == "..")
        {
            return Err(LINK.into());
        }
        let next = previous.join(link).map_err(|_| LINK)?;
        if !next.username().is_empty()
            || next.password().is_some()
            || next.fragment().is_some()
            || self.root.origin() != next.origin()
            || !next.path().starts_with(self.root.path())
        {
            return Err(LINK.into());
        }
        Ok(next)
    }

    fn get(&self, url: &Url, accept: &str) -> Result<Vec<u8>> {
        let mut direct = url.clone();
        let local = url.scheme() == "http" && matches!(url.host(), Some(Host::Domain(_)));
        if local {
            direct
                .set_host(Some("127.0.0.1"))
                .map_err(|_| REQUEST_ERROR)?;
        }
        let mut request = self
            .agent
            .get(direct.as_str())
            .header("accept", accept)
            .header("authorization", &self.auth)
            .header("prefer", format!("odata.maxpagesize={}", self.size));
        if local {
            request = request.header("host", &url[Position::BeforeHost..Position::AfterPort]);
        }
        let mut response = request.call().map_err(|_| REQUEST_ERROR)?;
        if !response.status().is_success() {
            return Err(format!(
                "Source read returned HTTP {}",
                response.status().as_u16()
            ));
        }
        response
            .body_mut()
            .with_config()
            .limit(MAX_BODY)
            .read_to_vec()
            .map_err(|_| "Could not read source response within the 32 MiB page limit".into())
    }

    fn json(&self, url: &Url) -> Result<Value> {
        serde_json::from_slice(&self.get(url, "application/json")?)
            .map_err(|_| "Malformed JSON in source response".into())
    }

    fn odata(&self) -> Result<Catalog> {
        Catalog::read(&self.get(&self.endpoint("$metadata")?, "application/xml")?)
    }

    fn oracle_description(&self, resource: &str) -> Result<Value> {
        let data = self.json(&self.endpoint(&format!("{resource}/describe"))?)?;
        let err = "Oracle returned unsupported metadata";
        let resources = data["Resources"].as_object().ok_or(err)?;
        let desc = resources
            .get(resource)
            .or_else(|| {
                if resources.len() == 1 {
                    resources.values().next()
                } else {
                    None
                }
            })
            .ok_or(err)?;
        let mut fields = Fields::new();
        for attr in desc["attributes"].as_array().ok_or(err)? {
            let name = attr["name"].as_str().ok_or(err)?;
            if fields.insert(name.into(), attr.clone()).is_some() {
                return Err(err.into());
            }
        }
        if let Some(children) = desc["children"].as_object() {
            for key in children.keys() {
                fields
                    .entry(key)
                    .or_insert_with(|| json!({"type":"child_resource","selectable":false}));
            }
        }
        Ok(Value::Object(fields))
    }

    fn read(&self, req: &Request, emit: &mut dyn FnMut(Value) -> Result<()>) -> Result<()> {
        let kind = req.config["type"].as_str().ok_or("Missing service type")?;
        let entities = &req.config["entities"];
        let oracle = kind == "oracle";
        if req.operation == "list_entities" {
            let mut names = if oracle {
                let data = self.json(&self.endpoint("describe?metadataMode=list")?)?;
                data.get("Resources")
                    .or_else(|| data.get("resources"))
                    .and_then(Value::as_object)
                    .ok_or("Oracle catalog returned an unsupported resource list")?
                    .keys()
                    .cloned()
                    .collect::<BTreeSet<_>>()
            } else {
                self.odata()?.sets.into_keys().collect()
            };
            if let Some(configured) = entities.as_object() {
                names.extend(configured.keys().cloned())
            }
            return emit(json!(names));
        }
        let spec = &entities[&req.entity];
        let resource = spec
            .get("resource")
            .map_or(Some(req.entity.as_str()), Value::as_str)
            .filter(|s| identifier(s))
            .ok_or("Expected a technical collection name")?;
        if req.operation == "discover" {
            return emit(if oracle {
                self.oracle_description(resource)?
            } else {
                Value::Object(self.odata()?.resolve(resource)?.0)
            });
        }
        if req.operation != "rows" {
            return Err("Unsupported collection operation".into());
        }
        let mut names_seen = HashSet::new();
        if req.fields.is_empty()
            || req
                .fields
                .iter()
                .any(|f| !identifier(f) || !names_seen.insert(f))
        {
            return Err("Specify technical fields to extract".into());
        }
        let keys = match spec.get("key") {
            Some(Value::String(name)) => vec![name.clone()],
            Some(Value::Array(values)) => values
                .iter()
                .map(|v| v.as_str().unwrap_or("").to_owned())
                .collect(),
            None if !oracle => self.odata()?.resolve(resource)?.1,
            _ => vec![],
        };
        if keys.is_empty()
            || keys.iter().any(|key| !identifier(key))
            || keys.iter().collect::<HashSet<_>>().len() != keys.len()
        {
            return Err("Specify a stable resource key for pagination".into());
        }
        let mut base = self.endpoint(resource)?;
        let names = req.fields.join(",");
        let order = keys.join(",");
        if oracle {
            base.query_pairs_mut()
                .append_pair("fields", &names)
                .append_pair("limit", &self.size.to_string())
                .append_pair("orderBy", &order)
                .append_pair("onlyData", "true");
        } else {
            base.query_pairs_mut()
                .append_pair("$select", &names)
                .append_pair("$orderby", &order);
            if kind == "sap" {
                base.query_pairs_mut().append_pair("$format", "json");
            }
            if kind == "dynamics"
                && req
                    .config
                    .get("cross_company")
                    .map_or(Some(false), Value::as_bool)
                    .ok_or("cross_company must be a boolean")?
            {
                base.query_pairs_mut().append_pair("cross-company", "true");
            }
        }
        let offset_url = |offset: usize| {
            let mut url = base.clone();
            url.query_pairs_mut()
                .append_pair("offset", &offset.to_string());
            url
        };
        let mut url = if oracle { offset_url(0) } else { base.clone() };
        let mut offset = 0usize;
        // Retain only digests. A Fusion endpoint may omit its offset and keep
        // returning the first page, so also check the stable key if selected.
        let check_first_key = oracle && keys.iter().all(|key| names_seen.contains(key));
        let mut seen = HashSet::new();
        if !oracle {
            seen.insert(Sha256::digest(url.as_str()));
        }
        let mut pages = 0;
        loop {
            pages += 1;
            if pages > 1_000_000 {
                return Err("Source continuation limit reached".into());
            }
            let mut page = self.json(&url)?;
            let (rows, next) = if oracle {
                let rows = page
                    .get_mut("items")
                    .and_then(Value::as_array_mut)
                    .map(std::mem::take)
                    .ok_or(BAD_PAGE)?;
                let more = page["hasMore"]
                    .as_bool()
                    .ok_or("Oracle response omitted hasMore")?;
                if page
                    .get("offset")
                    .is_some_and(|v| v.as_u64() != Some(offset as u64))
                {
                    return Err("Oracle returned an unexpected page offset".into());
                }
                if more && rows.is_empty() {
                    return Err("Oracle reported an empty non-final page".into());
                }
                if check_first_key && let Some(first) = rows.first() {
                    let key = keys.iter().map(|k| &first[k]).collect::<Vec<_>>();
                    let encoded = serde_json::to_vec(&key).map_err(|_| BAD_PAGE)?;
                    if !seen.insert(Sha256::digest(encoded)) {
                        return Err("Oracle returned a repeated resource page".into());
                    }
                }
                offset = offset.checked_add(rows.len()).ok_or(BAD_PAGE)?;
                (rows, more.then(|| offset_url(offset)))
            } else {
                let payload = if page.get("d").is_some() {
                    &mut page["d"]
                } else {
                    &mut page
                };
                let next = match payload
                    .get("__next")
                    .or_else(|| payload.get("@odata.nextLink"))
                {
                    None | Some(Value::Null) => None,
                    Some(Value::String(s)) if s.is_empty() => None,
                    Some(Value::String(s)) => Some(self.next(&url, s)?),
                    _ => return Err(LINK.into()),
                };
                if let Some(next) = &next
                    && !seen.insert(Sha256::digest(next.as_str()))
                {
                    return Err("Repeated page while reading the collection".into());
                }
                let list = if payload.get("results").is_some() {
                    "results"
                } else {
                    "value"
                };
                let rows = payload
                    .get_mut(list)
                    .and_then(Value::as_array_mut)
                    .map(std::mem::take)
                    .ok_or(BAD_PAGE)?;
                (rows, next)
            };
            for mut row in rows {
                let input = row.as_object_mut().ok_or(BAD_PAGE)?;
                let mut output = Fields::with_capacity(req.fields.len());
                for column in &req.fields {
                    let value = input
                        .remove(column)
                        .ok_or("Source omitted a requested field")?;
                    output.insert(column.clone(), value);
                }
                emit(Value::Object(output))?;
            }
            let Some(more) = next else { break };
            url = more;
        }
        Ok(())
    }
}

pub fn execute(req: &Request, emit: &mut dyn FnMut(Value) -> Result<()>) -> Result<()> {
    Service::new(&req.config, authorization(&req.config)?)?.read(req, emit)
}

#[derive(Default)]
struct Entity {
    properties: Fields,
    keys: Vec<String>,
    parent: Option<String>,
}

#[derive(Default)]
struct Catalog {
    aliases: HashMap<String, String>,
    sets: HashMap<String, String>,
    types: HashMap<String, Entity>,
}

fn attribute(start: &BytesStart<'_>, key: &str) -> Result<Option<String>> {
    let value = start
        .try_get_attribute(key)
        .map_err(|_| BAD_XML)?
        .map(|a| {
            a.normalized_value(XmlVersion::Implicit1_0)
                .map(|s| s.into_owned())
                .map_err(|_| BAD_XML.to_owned())
        })
        .transpose()?;
    if value
        .as_ref()
        .is_some_and(|s| s.is_empty() || s.len() > 1024)
    {
        return Err(BAD_XML.into());
    }
    Ok(value)
}

impl Catalog {
    fn read(bytes: &[u8]) -> Result<Self> {
        let mut reader = Reader::from_reader(bytes);
        reader.config_mut().expand_empty_elements = true;
        let mut catalog = Self::default();
        let mut ns = String::new();
        let mut current = None;
        let mut path = Vec::new();
        loop {
            match reader.read_event().map_err(|_| BAD_XML)? {
                Event::DocType(_) => return Err(BAD_XML.into()),
                Event::Start(e) => {
                    if path.len() > 128 || (path.is_empty() && !ns.is_empty()) {
                        return Err(BAD_XML.into());
                    }
                    let attr = |name| attribute(&e, name)?.ok_or_else(|| BAD_XML.to_owned());
                    let tag = e.local_name().into_inner();
                    let parent = path.last().map(String::as_str);
                    match (parent, tag) {
                        (_, "Schema") => {
                            ns = attr("Namespace")?;
                            if let Some(alias) = attribute(&e, "Alias")? {
                                catalog.aliases.insert(alias, ns.clone());
                            }
                        }
                        (Some("Schema"), "EntityType") => {
                            if catalog.types.len() >= 65536 {
                                return Err(BAD_XML.into());
                            }
                            let id = format!("{ns}.{}", attr("Name")?);
                            let ty = Entity {
                                parent: attribute(&e, "BaseType")?,
                                ..Default::default()
                            };
                            if catalog.types.insert(id.clone(), ty).is_some() {
                                return Err(BAD_XML.into());
                            }
                            current = Some(id);
                        }
                        (Some("EntityContainer"), "EntitySet") => {
                            if catalog
                                .sets
                                .insert(attr("Name")?, attr("EntityType")?)
                                .is_some()
                            {
                                return Err(BAD_XML.into());
                            }
                        }
                        (Some("EntityType"), "Property") => {
                            if let Some(ty) =
                                current.as_ref().and_then(|k| catalog.types.get_mut(k))
                            {
                                let prop = json!({"type":attr("Type")?,"required":attribute(&e,"Nullable")?.as_deref()==Some("false")});
                                if ty.properties.insert(attr("Name")?, prop).is_some() {
                                    return Err(BAD_XML.into());
                                }
                            }
                        }
                        (Some("Key"), "PropertyRef") => {
                            if let Some(ty) =
                                current.as_ref().and_then(|k| catalog.types.get_mut(k))
                            {
                                ty.keys.push(attr("Name")?)
                            }
                        }
                        _ => {}
                    }
                    path.push(tag.to_owned());
                }
                Event::End(e) => {
                    if e.local_name().as_ref() == "EntityType" {
                        current = None
                    }
                    path.pop().ok_or(BAD_XML)?;
                }
                Event::Eof => break,
                _ => {}
            }
        }
        if !path.is_empty() || ns.is_empty() {
            return Err(BAD_XML.into());
        }
        Ok(catalog)
    }

    fn resolve(&self, name: &str) -> Result<(Fields, Vec<String>)> {
        let err = "Unresolvable entity type in OData metadata";
        let mut cursor = self
            .sets
            .get(name)
            .ok_or("Collection absent from OData metadata")?;
        let mut props = Fields::new();
        let mut keys = Vec::new();
        let mut seen = HashSet::new();
        loop {
            let (ns, local) = cursor.rsplit_once('.').ok_or(err)?;
            let id = format!(
                "{}.{local}",
                self.aliases.get(ns).map_or(ns, String::as_str)
            );
            let ty = self.types.get(&id).ok_or(err)?;
            if !seen.insert(id) {
                return Err(err.into());
            }
            if keys.is_empty() {
                keys.clone_from(&ty.keys);
            }
            for (k, v) in &ty.properties {
                props.entry(k).or_insert_with(|| v.clone());
            }
            let Some(parent) = &ty.parent else { break };
            cursor = parent;
        }
        Ok((props, keys))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::thread;

    const EDM: &str = r#"<edmx:Edmx xmlns:edmx="example"><edmx:DataServices><Schema Namespace="Demo" Alias="D">
<EntityType Name="Party"><Key><PropertyRef Name="Code"/></Key><Property Name="Code" Type="Edm.String" Nullable="false"/></EntityType>
<EntityType Name="Customer" BaseType="D.Party"><Property Name="Name" Type="Edm.String"/></EntityType>
<EntityContainer Name="Service"><EntitySet Name="Partners" EntityType="Demo.Customer"/></EntityContainer>
</Schema></edmx:DataServices></edmx:Edmx>"#;

    fn mock(
        kind: &str,
        responses: Vec<&'static str>,
    ) -> (Request, thread::JoinHandle<Vec<String>>) {
        let socket = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = socket.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            let mut requests = Vec::new();
            for response in responses {
                let (mut stream, _) = socket.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut lines = BufReader::new(&stream).lines().map(|v| v.unwrap());
                let line = lines.next().unwrap();
                assert!(line.starts_with("GET "));
                let headers = lines
                    .take_while(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n")
                    .to_lowercase();
                assert!(headers.contains("authorization: bearer synthetic"));
                assert!(headers.contains(&format!("host: demo.localhost:{port}")));
                requests.push(line.split_ascii_whitespace().nth(1).unwrap().to_owned());
                let status = if response == "redirect" {
                    "302 Found\r\nLocation: https://other.invalid/"
                } else {
                    "200 OK"
                };
                write!(stream,"HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",response.len()).unwrap();
            }
            requests
        });
        let config = json!({"type":kind,"url":format!("http://demo.localhost:{port}/svc"),"page_size":10,
            "cross_company":true,"entities":{"customer":{"resource":"Partners"}}});
        (
            Request {
                operation: "rows".into(),
                entity: "customer".into(),
                fields: vec!["Code".into()],
                config,
                ..Default::default()
            },
            handle,
        )
    }

    fn collect(req: &Request) -> Result<Vec<Value>> {
        let mut out = Vec::new();
        Service::new(&req.config, "Bearer synthetic".into())?.read(req, &mut |v| {
            out.push(v);
            Ok(())
        })?;
        Ok(out)
    }

    #[test]
    fn odata_inherits_key_and_streams_both_continuation_shapes() {
        for kind in ["sap", "dynamics"] {
            let first = if kind == "sap" {
                r#"{"d":{"results":[{"Code":"001","omit":false}],"__next":"?$skiptoken=opaque"}}"#
            } else {
                r#"{"value":[{"Code":"001"}],"@odata.nextLink":"/svc/Partners?$skiptoken=opaque"}"#
            };
            let (mut req, handle) = mock(
                kind,
                vec![EDM, EDM, EDM, first, r#"{"value":[{"Code":"002"}]}"#],
            );
            req.operation = "list_entities".into();
            assert_eq!(collect(&req).unwrap()[0], json!(["Partners", "customer"]));
            req.operation = "discover".into();
            assert_eq!(
                collect(&req).unwrap()[0]["Code"],
                json!({"type":"Edm.String","required":true})
            );
            req.operation = "rows".into();
            assert_eq!(
                collect(&req).unwrap(),
                vec![json!({"Code":"001"}), json!({"Code":"002"})]
            );
            let calls = handle.join().unwrap();
            assert!(calls[3].contains("%24orderby=Code") && calls[3].contains("%24select=Code"));
            assert!(calls[3].contains(if kind == "sap" {
                "%24format=json"
            } else {
                "cross-company=true"
            }));
            assert_eq!(calls[4], "/svc/Partners?$skiptoken=opaque");
        }
    }

    #[test]
    fn oracle_discovers_children_and_uses_actual_offset() {
        let (mut req, handle) = mock(
            "oracle",
            vec![
                r#"{"Resources":{"Partners":{}}}"#,
                r#"{"Resources":{"Partners":{"attributes":[{"name":"Code","type":"integer"}],"children":{"addresses":{}}}}}"#,
                r#"{"items":[{"Code":1}],"offset":0,"hasMore":true}"#,
                r#"{"items":[{"Code":2}],"offset":1,"hasMore":false}"#,
            ],
        );
        req.operation = "list_entities".into();
        assert_eq!(collect(&req).unwrap()[0], json!(["Partners", "customer"]));
        req.operation = "discover".into();
        assert_eq!(collect(&req).unwrap()[0]["addresses"]["selectable"], false);
        req.operation = "rows".into();
        req.config["entities"]["customer"]["key"] = json!("Code");
        assert_eq!(
            collect(&req).unwrap(),
            vec![json!({"Code":1}), json!({"Code":2})]
        );
        let calls = handle.join().unwrap();
        assert!(calls[3].contains("offset=1") && calls[3].contains("orderBy=Code"));
    }

    #[test]
    fn rejects_outside_paths_and_metadata_cycles() {
        let service =
            Service::new(&json!({"url":"https://source.invalid/svc"}), String::new()).unwrap();
        for link in [
            "/svc/%2e%2e/p",
            "/other",
            "https://source.invalid:444/svc/data",
            "//elsewhere.invalid/svc/data",
            "/svc/%252E%252e/page",
            "/svc/%5cdata",
            "https://user@source.invalid/svc/page",
            "/svc/page#more",
        ] {
            assert_eq!(service.next(&service.root, link).unwrap_err(), LINK);
        }
        let cyclic = EDM.replace("D.Party", "D.Customer");
        assert!(
            Catalog::read(cyclic.as_bytes())
                .unwrap()
                .resolve("Partners")
                .is_err()
        );
        assert!(Catalog::read(b"<!DOCTYPE root><root/>").is_err());
    }

    #[test]
    fn repeated_server_pages_fail_before_a_second_copy_is_emitted() {
        for (kind, page) in [
            ("oracle", r#"{"items":[{"Code":"001"}],"hasMore":true}"#),
            (
                "dynamics",
                r#"{"value":[{"Code":"001"}],"@odata.nextLink":"?$skiptoken=opaque"}"#,
            ),
        ] {
            let (mut req, handle) = mock(kind, vec![page, page]);
            req.config["entities"]["customer"]["key"] = json!("Code");
            let service = Service::new(&req.config, "Bearer synthetic".into()).unwrap();
            let mut count = 0;
            let error = service
                .read(&req, &mut |_| {
                    count += 1;
                    Ok(())
                })
                .unwrap_err();
            assert_eq!(count, 1);
            assert!(error.to_lowercase().contains("repeated"));
            assert_eq!(handle.join().unwrap().len(), 2);
        }
    }

    #[test]
    fn source_stops_at_cancellation_before_reading_the_next_page() {
        let (mut req, handle) = mock(
            "sap",
            vec![r#"{"value":[{"Code":"001"}],"@odata.nextLink":"?$skiptoken=opaque"}"#],
        );
        req.config["entities"]["customer"]["key"] = json!("Code");
        let service = Service::new(&req.config, "Bearer synthetic".into()).unwrap();
        let error = service
            .read(&req, &mut |_| Err("Cancelled".into()))
            .unwrap_err();
        assert_eq!(error, "Cancelled");
        assert_eq!(handle.join().unwrap().len(), 1);
    }

    #[test]
    fn malformed_or_partial_responses_never_become_success() {
        for (kind, response) in [
            ("oracle", r#"{"items":[],"hasMore":true}"#),
            ("oracle", r#"{"items":[]}"#),
            ("sap", r#"{"value":[{"other":"hidden"}]}"#),
            ("sap", "redirect"),
            (
                "dynamics",
                r#"{"value":[],"@odata.nextLink":"//other.invalid/svc/data"}"#,
            ),
        ] {
            let (mut req, handle) = mock(kind, vec![response]);
            req.config["entities"]["customer"]["key"] = json!("Code");
            let error = collect(&req).unwrap_err();
            assert!(!error.contains("hidden") && !error.contains("synthetic"));
            if response == "redirect" {
                assert!(error.contains("302"));
            }
            assert_eq!(handle.join().unwrap().len(), 1);
        }
    }
}
