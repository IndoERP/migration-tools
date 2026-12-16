//! A single Odoo XML-RPC attachment read. Output is provisional until the
//! complete response, including the record identity and closing tags, validates.
use crate::{Request, secret, service_url};
use base64::{Engine, engine::general_purpose::STANDARD};
use quick_xml::{Reader, escape::escape, events::Event};
use serde_json::Value;
use std::io::{BufRead, BufReader, Take};
use std::time::Duration;
use url::{Host, Position};

type Result<T> = std::result::Result<T, String>;
type Emit<'a> = dyn FnMut(Value) -> Result<()> + 'a;
const CONFIG: &str = "Expected one Odoo attachment, numeric IDs and an XML-RPC origin";
const FAILED: &str = "Odoo attachment request failed or was interrupted";
const XML: &str = "Missing, malformed or incomplete Odoo attachment response";
const DATA: &str = "Invalid Odoo attachment base64";
const CHUNK: usize = 96 * 1024;
const ENVELOPE: u64 = 64 * 1024;

fn positive(s: &str) -> Result<i32> {
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(CONFIG.into());
    }
    s.parse::<i32>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| CONFIG.into())
}

fn number(v: &Value) -> Result<i32> {
    match v {
        Value::String(s) => positive(s),
        Value::Number(n) => positive(&n.to_string()),
        _ => Err(CONFIG.into()),
    }
}

fn payload(req: &Request, uid: i32, password: &str, key: i32) -> Result<String> {
    let database = req.config["database"].as_str().ok_or(CONFIG)?;
    if database.trim().is_empty()
        || password.is_empty()
        || uid < 1
        || key < 1
        || database
            .chars()
            .chain(password.chars())
            .any(char::is_control)
    {
        return Err(CONFIG.into());
    }
    let db = escape(database);
    let secret = escape(password);
    // Do not silently drop a configured company when switching transports.
    let companies = req.odoo_scope()?.ok_or(CONFIG)?;
    let scope = if let [company] = companies.as_slice() {
        let cid = i32::try_from(*company).map_err(|_| CONFIG)?;
        format!(
            "<member><name>allowed_company_ids</name><value><array><data><value><int>{cid}</int></value></data></array></value></member>\
             <member><name>force_company</name><value><int>{cid}</int></value></member>"
        )
    } else if !companies.is_empty() {
        return Err(CONFIG.into());
    } else {
        String::new()
    };
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<methodCall><methodName>execute_kw</methodName><params>
<param><value><string>{db}</string></value></param>
<param><value><int>{uid}</int></value></param>
<param><value><string>{secret}</string></value></param>
<param><value><string>ir.attachment</string></value></param>
<param><value><string>read</string></value></param>
<param><value><array><data><value><array><data><value><int>{key}</int></value></data></array></value></data></array></value></param>
<param><value><struct>
<member><name>fields</name><value><array><data><value><string>id</string></value><value><string>datas</string></value></data></array></value></member>
<member><name>context</name><value><struct><member><name>bin_size</name><value><boolean>0</boolean></value></member>{scope}</struct></value></member>
</struct></value></param>
</params></methodCall>"#
    ))
}

fn endpoint(raw: &str) -> Result<(String, String)> {
    let mut url = service_url(raw)?;
    let path = raw
        .split_once("://")
        .ok_or(CONFIG)?
        .1
        .split_once('/')
        .map_or("", |(_, path)| path);
    if !matches!(path, "" | "jsonrpc" | "jsonrpc/") {
        return Err(CONFIG.into());
    }
    let host = url[Position::BeforeHost..Position::AfterPort].to_owned();
    if url.scheme() == "http" && matches!(url.host(), Some(Host::Domain(_))) {
        url.set_host(Some("127.0.0.1")).map_err(|_| CONFIG)?;
    }
    url.set_path("/xmlrpc/2/object");
    Ok((url.to_string(), host))
}

pub(crate) fn execute(req: &Request, emit: &mut Emit<'_>) -> Result<()> {
    if req.operation != "stream_binary"
        || req.config["type"] != "odoo-rpc"
        || req.entity != "ir.attachment"
        || req.field != "datas"
        || req.allow_write
    {
        return Err(CONFIG.into());
    }
    let key = number(&req.key)?;
    let (url, host) = endpoint(req.config["url"].as_str().ok_or(CONFIG)?)?;
    let body = payload(
        req,
        positive(&secret(&req.config["uid_env"])?)?,
        &secret(&req.config["password_env"])?,
        key,
    )?;
    let agent = ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_global(Some(Duration::from_secs(900)))
        .build()
        .new_agent();
    let mut response = agent
        .post(url)
        .header("Host", host)
        .header("Content-Type", "text/xml; charset=utf-8")
        .header("Accept", "text/xml, application/xml")
        .send(body.as_bytes())
        .map_err(|_| FAILED)?;
    if response.status().as_u16() != 200 {
        return Err(FAILED.into());
    }
    parse(
        BufReader::with_capacity(CHUNK, response.body_mut().as_reader()),
        key,
        emit,
    )
}

fn emit_block(block: Vec<u8>, scratch: &mut [u8], emit: &mut Emit<'_>) -> Result<()> {
    STANDARD.decode_slice(&block, scratch).map_err(|_| DATA)?;
    emit(Value::String(String::from_utf8(block).map_err(|_| DATA)?))
}

// Never ask the XML parser for a Text event containing the whole file. Read
// through the existing buffer up to (but not including) the first closing '<'.
// The XML parser still owns the tag stack and verifies that closing element.
fn chunks(input: &mut impl BufRead, emit: &mut Emit<'_>) -> Result<()> {
    let mut block = Vec::with_capacity(CHUNK);
    let mut scratch = vec![0; CHUNK / 4 * 3];
    let mut padded = false;
    loop {
        let available = input.fill_buf().map_err(|_| FAILED)?;
        if available.is_empty() {
            return Err(XML.into());
        }
        let n = available.len().min(CHUNK - block.len());
        let bytes = &available[..n];
        let amount = bytes.iter().position(|b| *b == b'<').unwrap_or(n);
        block.extend(
            bytes[..amount]
                .iter()
                .copied()
                .filter(|b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n')),
        );
        input.consume(amount);
        if padded && !block.is_empty() {
            return Err(DATA.into());
        }
        if block.len() == CHUNK {
            padded = block.last() == Some(&b'=');
            emit_block(block, &mut scratch, emit)?;
            block = Vec::with_capacity(CHUNK);
        }
        if amount < n {
            if !block.is_empty() {
                emit_block(block, &mut scratch, emit)?;
            }
            return Ok(());
        }
    }
}

struct Envelope<R: BufRead>(Reader<Take<R>>);

impl<R: BufRead> Envelope<R> {
    fn event(&mut self) -> Result<Event<'static>> {
        let mut buf = Vec::new();
        let event = self
            .0
            .read_event_into(&mut buf)
            .map_err(|_| XML)?
            .into_owned();
        if self.0.get_ref().limit() == 0 {
            return Err(XML.into());
        }
        Ok(event)
    }

    fn tag(&mut self) -> Result<String> {
        match self.event()? {
            Event::Start(s) if s.attributes_raw().is_empty() => Ok(s.name().as_ref().to_owned()),
            _ => Err(XML.into()),
        }
    }

    fn open(&mut self, names: &[&str]) -> Result<()> {
        for name in names {
            if self.tag()? != *name {
                return Err(XML.into());
            }
        }
        Ok(())
    }

    fn close(&mut self, names: &[&str]) -> Result<()> {
        for name in names {
            if !matches!(self.event()?, Event::End(e) if e.name().as_ref()==*name) {
                return Err(XML.into());
            }
        }
        Ok(())
    }

    fn text(&mut self) -> Result<String> {
        match self.event()? {
            Event::Text(s) => Ok(s.into_inner().into_owned()),
            _ => Err(XML.into()),
        }
    }
}

fn parse(input: impl BufRead, key: i32, emit: &mut Emit<'_>) -> Result<()> {
    let mut xml = Envelope(Reader::from_reader(input.take(ENVELOPE)));
    xml.0.config_mut().trim_text(true);
    let first = xml.event()?;
    let root = if matches!(first, Event::Decl(_)) {
        xml.event()?
    } else {
        first
    };
    if !matches!(root, Event::Start(s) if s.name().as_ref()=="methodResponse" && s.attributes_raw().is_empty())
    {
        return Err(XML.into());
    }
    xml.open(&[
        "params", "param", "value", "array", "data", "value", "struct",
    ])?;
    let mut seen_id = false;
    let mut seen_binary = false;
    for _ in 0..2 {
        xml.open(&["member", "name"])?;
        let name = xml.text()?;
        xml.close(&["name"])?;
        xml.open(&["value"])?;
        let element = xml.event()?;
        let empty = matches!(element, Event::Empty(_));
        let kind = match element {
            Event::Empty(s) | Event::Start(s) if s.attributes_raw().is_empty() => {
                s.name().as_ref().to_owned()
            }
            _ => return Err(XML.into()),
        };
        match (name.as_str(), kind.as_str()) {
            ("id", "int" | "i4" | "i8") if !seen_id && !empty => {
                if positive(&xml.text()?).map_err(|_| XML)? != key {
                    return Err(XML.into());
                }
                seen_id = true;
            }
            ("datas", "string" | "base64") if !seen_binary => {
                if !empty {
                    chunks(xml.0.get_mut().get_mut(), emit)?;
                }
                seen_binary = true;
            }
            _ => return Err(XML.into()),
        }
        if !empty {
            xml.close(&[&kind])?;
        }
        xml.close(&["value", "member"])?;
    }
    xml.close(&[
        "struct",
        "value",
        "data",
        "array",
        "value",
        "param",
        "params",
        "methodResponse",
    ])?;
    if !matches!(xml.event()?, Event::Eof) {
        return Err(XML.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Read;

    const START: &str =
        "<?xml version='1.0'?>\n<methodResponse><params><param><value><array><data><value><struct>";
    const END: &str =
        "</struct></value></data></array></value></param></params></methodResponse>\n";
    const ID: &str = "<member><name>id</name><value><int>42</int></value></member>";
    const OPEN: &str = "<member><name>datas</name><value><string>";
    const CLOSE: &str = "</string></value></member>";

    #[test]
    fn fixed_endpoint_and_escaped_read_only_request() {
        for origin in [
            "http://demo.localhost:8888",
            "http://demo.localhost:8888/jsonrpc/",
        ] {
            let (url, host) = endpoint(origin).unwrap();
            assert_eq!(url, "http://127.0.0.1:8888/xmlrpc/2/object");
            assert_eq!(host, "demo.localhost:8888");
        }
        for origin in [
            "http://remote.invalid",
            "https://remote.invalid/other",
            "https://user@remote.invalid",
            "https://remote.invalid/jsonrpc?x=1",
        ] {
            assert!(endpoint(origin).is_err());
        }
        let req = Request {
            config: json!({"type":"odoo-rpc","database":"a&b"}),
            company: Some(json!(7)),
            ..Default::default()
        };
        let xml = payload(&req, 9, "<sample>", 42).unwrap();
        assert!(xml.contains("a&amp;b") && xml.contains("&lt;sample&gt;"));
        assert!(xml.contains("<methodName>execute_kw</methodName>"));
        assert!(xml.contains("<string>read</string>") && xml.contains("<int>42</int>"));
        assert!(xml.contains("<name>force_company</name><value><int>7</int>"));
        for key in [
            json!(true),
            json!(0),
            json!("-1"),
            json!("1.5"),
            json!("+2"),
            json!(2147483648_i64),
        ] {
            assert!(number(&key).is_err());
        }
    }

    #[test]
    fn xml_requires_an_unambiguous_company_when_scoped() {
        let mut req = Request {
            config: json!({"type":"odoo-rpc","database":"demo","context":{"allowed_company_ids":[4,7]}}),
            ..Default::default()
        };
        assert!(payload(&req, 9, "sample", 42).is_err());
        req.config["company_id"] = json!(7);
        assert!(
            payload(&req, 9, "sample", 42)
                .unwrap()
                .contains("<int>7</int>")
        );
        req.company = Some(json!(4));
        assert!(payload(&req, 9, "sample", 42).is_err());
    }

    #[test]
    fn binary_exceeds_envelope_limit_and_is_emitted_in_decodable_blocks() {
        let prefix = format!("{START}{ID}{OPEN}");
        let suffix = format!("\r\n Zg==\n{CLOSE}{END}");
        let data = prefix
            .as_bytes()
            .chain(std::io::repeat(b'A').take((CHUNK * 3) as u64))
            .chain(suffix.as_bytes());
        let mut sizes = vec![];
        parse(BufReader::with_capacity(137, data), 42, &mut |s| {
            let bytes = STANDARD.decode(s.as_str().unwrap()).unwrap();
            sizes.push(bytes.len());
            Ok(())
        })
        .unwrap();
        assert_eq!(sizes, vec![CHUNK / 4 * 3, CHUNK / 4 * 3, CHUNK / 4 * 3, 1]);
    }

    #[test]
    fn reverse_members_wrapped_base64_and_empty_binary() {
        let clear = format!("{START}{OPEN}Y W\nJj{CLOSE}{ID}{END}").replace("string", "base64");
        let mut blocks = vec![];
        parse(
            BufReader::with_capacity(5, clear.as_bytes()),
            42,
            &mut |s| {
                blocks.push(s);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(blocks, vec![json!("YWJj")]);
        let empty =
            format!("{START}{ID}<member><name>datas</name><value><string/></value></member>{END}");
        parse(empty.as_bytes(), 42, &mut |_| panic!("No data expected")).unwrap();
    }

    #[test]
    fn rejects_faults_duplicates_truncation_wrong_ids_and_bad_padding() {
        let data = format!("{OPEN}YQ=={CLOSE}");
        let valid = format!("{START}{ID}{data}{END}");
        for xml in [
            "<methodResponse><fault><value>private</value></fault></methodResponse>".into(),
            format!("{START}{ID}{data}"),
            format!("{START}{ID}{OPEN}YQ=="),
            format!("{valid}<trailing/>"),
            format!("{START}{ID}{ID}{END}"),
            format!("{START}{data}{data}{END}"),
            format!("{START}{ID}{data}{data}{END}"),
            valid.replace("42", "43"),
            valid.replace("YQ==", "YQ="),
            valid.replace("YQ==", "YQ==YQ=="),
            valid.replace("YQ==", "!bad"),
            valid.replace("YQ==", "<unexpected/>"),
            valid.replace("YQ==", &format!("{}YQ==YQ==", "A".repeat(CHUNK - 4))),
            valid.replace(
                "<params>",
                &format!("<params>{}", " ".repeat(ENVELOPE as usize)),
            ),
        ] {
            let err = parse(xml.as_bytes(), 42, &mut |_| Ok(())).unwrap_err();
            assert!(!err.contains("private"));
        }
        assert_eq!(
            parse(valid.as_bytes(), 42, &mut |_| Err("cancelled".into())).unwrap_err(),
            "cancelled"
        );
    }
}
