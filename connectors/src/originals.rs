//! Restore or verify one frozen original against its permanent receipt owner.
//! Session cookies, anti-forgery tokens and temporary upload IDs stay in memory.
use crate::{Request, secret, service_url};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{Read, Seek},
    path::{Component, Path},
    time::Duration,
};
use ureq::{Body, RequestBuilder, SendBody, http::Response};
use url::{Host, Position};

const MODEL: &str = "hr.expense.history.receipt";
const INVALID: &str = "Invalid original receipt or company";
const FILE: &str = "Invalid original file under the configured directory";
const DIGEST: &str = "Original differs from the expected size or SHA-256";
const SESSION: &str = "Unable to confirm the internal importer session";
const TRANSPORT: &str = "Original transfer unconfirmed. Resume with the same manifest";
const OWNER: &str = "Original receipt owner or fingerprint differs on target";
const MISSING: &str = "Original attachment incomplete. Verification cannot restore it";
const LIMIT: u64 = 4 * 1024 * 1024;

type Result<T> = std::result::Result<T, String>;
type ResponseResult = std::result::Result<Response<Body>, ureq::Error>;

fn checked(response: ResponseResult, status: u16) -> Result<Body> {
    let response = response.map_err(|_| TRANSPORT)?;
    if response.status().as_u16() != status {
        return Err(TRANSPORT.into());
    }
    Ok(response.into_body())
}

fn response_json(response: ResponseResult) -> Result<Value> {
    checked(response, 200)?
        .with_config()
        .limit(LIMIT)
        .read_json()
        .map_err(|_| TRANSPORT.into())
}

fn bootstrap(page: &str, id: &str) -> Result<Value> {
    let attr = format!("id=\"{id}\"");
    let mut scripts = page.split("<script").skip(1).filter_map(|tag| {
        let (attrs, content) = tag.split_once('>')?;
        if !attrs.split_ascii_whitespace().any(|a| a == attr) {
            return None;
        }
        content.split_once("</script>").map(|(data, _)| data)
    });
    let data = scripts.next().ok_or(SESSION)?;
    if scripts.next().is_some() {
        return Err(SESSION.into());
    }
    serde_json::from_str(data).map_err(|_| SESSION.into())
}

fn text(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| INVALID.into())
}

fn id(value: &Value) -> Result<u64> {
    value
        .as_u64()
        .filter(|v| *v > 0)
        .ok_or_else(|| INVALID.into())
}

struct Receipt<'a> {
    row: &'a Value,
    company: u64,
    parent: u64,
    size: u64,
    sha: &'a str,
    previous: Option<u64>,
    // No key means strictly verify only.
    key: Option<&'a str>,
}

impl<'a> Receipt<'a> {
    fn new(req: &'a Request) -> Result<Self> {
        let row = &req.body["row"];
        let company = id(req.company.as_ref().ok_or(INVALID)?)?;
        let sha = text(&row["sha256"])?;
        if req.entity != MODEL
            || row["model"] != MODEL
            || row["company"] != company
            || sha.len() != 64
            || !sha
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || req.assembling_journal
        {
            return Err(INVALID.into());
        }
        for field in ["report_key", "receipt_key", "source_system", "file"] {
            text(&row[field])?;
        }
        let key = match req.operation.as_str() {
            "restore-original" if req.allow_write => {
                let key = text(&req.key)?;
                if !key.bytes().all(|b| b.is_ascii_graphic()) || key.len() > 128 {
                    return Err(INVALID.into());
                }
                Some(key)
            }
            "verify-original" if !req.allow_write && req.key.is_null() => None,
            _ => {
                return Err(
                    "Original restore requires explicit authorization and an idempotency key"
                        .into(),
                );
            }
        };
        let previous = match &req.body["previous_attachment"] {
            Value::Null => None,
            v => Some(id(v)?),
        };
        Ok(Self {
            row,
            company,
            parent: id(&row["owner_id"])?,
            size: row["size"].as_u64().ok_or(INVALID)?,
            sha,
            previous,
            key,
        })
    }

    fn open(&self, base: &Path) -> Result<File> {
        let mut path = base.canonicalize().map_err(|_| FILE)?;
        for part in Path::new(text(&self.row["file"])?).components() {
            let Component::Normal(name) = part else {
                return Err(FILE.into());
            };
            path.push(name);
            if path.symlink_metadata().map_err(|_| FILE)?.is_symlink() {
                return Err(FILE.into());
            }
        }
        let meta = path.metadata().map_err(|_| FILE)?;
        if !meta.is_file() || meta.len() != self.size {
            return Err(FILE.into());
        }
        let mut file = File::open(path).map_err(|_| FILE)?;
        self.verify(&mut file)?;
        file.rewind().map_err(|_| FILE)?;
        Ok(file)
    }

    fn verify(&self, reader: impl Read) -> Result<()> {
        let mut hash = Sha256::new();
        let bytes = std::io::copy(&mut reader.take(self.size.saturating_add(1)), &mut hash)
            .map_err(|_| DIGEST)?;
        if bytes != self.size || format!("{:x}", hash.finalize()) != self.sha {
            return Err(DIGEST.into());
        }
        Ok(())
    }
}

struct Session {
    agent: ureq::Agent,
    direct: String,
    origin: String,
    host: String,
}

// The local file could change after login or the owner lookup. Before binding
// the upload, check the bytes actually sent, excluding the multipart framing.
struct Upload<'a> {
    file: std::io::Take<File>,
    digest: &'a mut Sha256,
}

impl Read for Upload<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let n = self.file.read(buffer)?;
        self.digest.update(&buffer[..n]);
        Ok(n)
    }
}

impl Session {
    fn new(config: &Value) -> Result<Self> {
        let raw = text(&config["url"])?;
        let mut url = service_url(raw)?;
        if url.path() != "/"
            || raw
                .trim_end_matches('/')
                .split_once("://")
                .is_none_or(|(_, root)| root.contains('/'))
        {
            return Err("Expected a target origin without a path".into());
        }
        let origin = url.origin().ascii_serialization();
        let host = url[Position::BeforeHost..Position::AfterPort].to_string();
        if url.scheme() == "http" && matches!(url.host(), Some(Host::Domain(_))) {
            url.set_host(Some("127.0.0.1")).map_err(|_| SESSION)?;
        }
        let agent = ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(180)))
            .build()
            .new_agent();
        Ok(Self {
            agent,
            direct: url.origin().ascii_serialization(),
            origin,
            host,
        })
    }

    fn headers<T>(&self, request: RequestBuilder<T>) -> RequestBuilder<T> {
        request
            .header("Host", &self.host)
            .header("Origin", &self.origin)
            .header("Sec-Fetch-Site", "same-origin")
    }

    fn get(&self, path: &str) -> Result<Body> {
        checked(
            self.headers(self.agent.get(format!("{}{path}", self.direct)))
                .call(),
            200,
        )
    }

    fn post(&self, path: &str) -> RequestBuilder<ureq::typestate::WithBody> {
        self.headers(self.agent.post(format!("{}{path}", self.direct)))
    }

    fn page(&self, path: &str, id: &str) -> Result<Value> {
        let page = self
            .get(path)?
            .with_config()
            .limit(LIMIT)
            .read_to_string()
            .map_err(|_| SESSION)?;
        bootstrap(&page, id)
    }

    fn run(&self, config: &Value, receipt: &Receipt<'_>, file: File) -> Result<Value> {
        let database = text(&config["database"])?;
        let login = secret(&config["login_env"])?;
        let password = secret(&config["password_env"])?;
        let page = self.page("/erp/login", "erp-login")?;
        checked(
            self.post("/erp/login").send_form([
                ("db", database),
                ("login", login.as_str()),
                ("password", password.as_str()),
                ("csrf_token", text(&page["csrf"])?),
            ]),
            303,
        )?;
        let shell = self.page("/erp", "erp-bootstrap")?;
        let csrf = text(&shell["csrf"]["logout"])?;
        let result = if shell["identity"]["internal"] == true {
            self.transfer(receipt, file, csrf)
        } else {
            Err(SESSION.into())
        };
        // Even a rejected owner, corrupt download or lost bind response ends this session.
        let logout = checked(
            self.post("/erp/session/logout")
                .send_form([("csrf_token", csrf)]),
            303,
        );
        let outcome = result?;
        logout?;
        Ok(outcome)
    }

    fn rpc(
        &self,
        receipt: &Receipt<'_>,
        method: &str,
        mut body: Value,
        key: Option<&str>,
    ) -> Result<Value> {
        body["context"] = json!({"allowed_company_ids":[receipt.company]});
        let mut request = self.post(&format!("/erp/json/2/{MODEL}/{method}"));
        if let Some(key) = key {
            request = request.header("Idempotency-Key", key);
        }
        response_json(request.send_json(body))
    }

    fn owner(&self, r: &Receipt<'_>) -> Result<(bool, Option<u64>)> {
        let result = self.rpc(
            r,
            "search_read",
            json!({
                "domain":[
                    ["id","=",r.parent],
                    ["report_id.company_id","=",r.company],
                    ["report_id.source_system","=",r.row["source_system"]],
                    ["report_id.source_key","=",r.row["report_key"]],
                    ["source_key","=",r.row["receipt_key"]]
                ],
                "fields":["id","size","sha256","content_verified","attachment_id"],
                "limit":1,"load":null
            }),
            None,
        )?;
        let Some([row]) = result.as_array().map(Vec::as_slice) else {
            return Err(OWNER.into());
        };
        if row["id"] != r.parent || row["sha256"] != r.sha || row["size"] != r.size {
            return Err(OWNER.into());
        }
        let verified = row["content_verified"].as_bool().ok_or(OWNER)?;
        let attachment = match row.get("attachment_id").ok_or(OWNER)? {
            Value::Null | Value::Bool(false) => None,
            value => Some(id(value)?),
        };
        Ok((verified, attachment))
    }

    fn upload(&self, r: &Receipt<'_>, file: File, csrf: &str) -> Result<String> {
        let boundary = format!("efa-{:x}", Sha256::digest(r.key.ok_or(MISSING)?));
        let head = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"original\"\r\n\r\n"
        );
        let tail = format!("\r\n--{boundary}--\r\n");
        let length = r
            .size
            .checked_add((head.len() + tail.len()) as u64)
            .ok_or(FILE)?;
        let mut digest = Sha256::new();
        let data = Upload {
            file: file.take(r.size),
            digest: &mut digest,
        };
        let mut stream = head.as_bytes().chain(data).chain(tail.as_bytes());
        let stage = response_json(
            self.post("/erp/attachments/upload")
                .header("X-CSRF-Token", csrf)
                .header(
                    "Content-Type",
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .header("Content-Length", length.to_string())
                .send(SendBody::from_reader(&mut stream)),
        )?;
        if format!("{:x}", digest.finalize()) != r.sha {
            return Err(DIGEST.into());
        }
        if stage["size"] != r.size {
            return Err("Incomplete staged original".into());
        }
        Ok(text(&stage["upload_id"])?.to_owned())
    }

    fn transfer(&self, r: &Receipt<'_>, file: File, csrf: &str) -> Result<Value> {
        let (verified, attachment) = self.owner(r)?;
        let existing = verified && attachment.is_some();
        if r.previous.is_some() && (!existing || attachment != r.previous) {
            return Err("Previously verified attachment changed".into());
        }
        let attachment = if existing {
            attachment.ok_or(OWNER)?
        } else {
            let key = r.key.ok_or(MISSING)?;
            if attachment.is_some() || (verified && r.size > 0) {
                return Err(OWNER.into());
            }
            let claimed = if r.size > 0 {
                let upload_id = self.upload(r, file, csrf)?;
                Some(id(&self.rpc(
                    r,
                    "restore_upload",
                    json!({"ids":[r.parent],"upload_id":upload_id}),
                    Some(key),
                )?)?)
            } else {
                self.rpc(
                    r,
                    "restore_content",
                    json!({"ids":[r.parent],"content":""}),
                    Some(key),
                )?;
                None
            };
            let (verified, attached) = self.owner(r)?;
            if !verified || (claimed.is_some() && attached != claimed) {
                return Err(OWNER.into());
            }
            attached.ok_or(OWNER)?
        };
        let action = self.rpc(r, "action_download", json!({"ids":[r.parent]}), None)?;
        let route = format!("/erp/content/{attachment}?download=true");
        if action["url"] != route {
            return Err("Receipt returned a different download owner".into());
        }
        r.verify(self.get(&route)?.as_reader())?;
        Ok(json!({"attachment_id":attachment,"existing":existing}))
    }
}

pub fn execute(req: &Request, emit: &mut dyn FnMut(Value) -> Result<()>) -> Result<()> {
    let receipt = Receipt::new(req)?;
    let file = receipt.open(&req.base)?;
    let session = Session::new(&req.config)?;
    emit(session.run(&req.config, &receipt, file)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> Request {
        Request {
            operation: "verify-original".into(),
            entity: MODEL.into(),
            company: Some(json!(2)),
            body: json!({"row":{
                "company":2, "model":MODEL,"file":"original","owner_id":7,
                "source_system":"demo","report_key":"report","receipt_key":"receipt",
                "size":3, "sha256":format!("{:x}",Sha256::digest(b"abc"))
            }}),
            ..Request::default()
        }
    }

    #[test]
    fn write_requires_matching_operation_authorization_and_key() {
        let mut req = request();
        assert!(Receipt::new(&req).unwrap().key.is_none());
        req.allow_write = true;
        assert!(Receipt::new(&req).is_err());
        req.operation = "restore-original".into();
        assert!(Receipt::new(&req).is_err());
        req.key = json!("bind-7");
        assert!(Receipt::new(&req).unwrap().key.is_some());
        req.allow_write = false;
        assert!(Receipt::new(&req).is_err());
    }

    #[test]
    fn scope_and_owner_cannot_be_unbound() {
        let mut req = request();
        req.company = Some(json!(3));
        assert!(Receipt::new(&req).is_err());
        req.company = Some(json!(2));
        req.body["previous_attachment"] = json!(false);
        assert!(Receipt::new(&req).is_err());
        req.body["previous_attachment"] = json!(14);
        assert_eq!(Receipt::new(&req).unwrap().previous, Some(14));
        req.body["row"]["owner_id"] = json!(0);
        assert!(Receipt::new(&req).is_err());
    }

    #[test]
    fn local_paths_and_bytes_are_checked_before_opening_a_session() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("original");
        std::fs::write(&path, b"abc").unwrap();
        let mut req = request();
        let receipt = Receipt::new(&req).unwrap();
        assert!(receipt.open(dir.path()).is_ok());
        assert!(receipt.verify(&b"abcd"[..]).is_err());
        assert!(receipt.verify(&b"ab"[..]).is_err());
        std::fs::write(&path, b"xyz").unwrap();
        assert!(receipt.open(dir.path()).is_err());
        req.body["row"]["file"] = json!("../outside");
        assert!(Receipt::new(&req).unwrap().open(dir.path()).is_err());
    }

    #[test]
    fn require_unambiguous_bootstrap_and_exact_origin() {
        let script = r#"<script type="application/json" id="erp-login">{"ok":true}</script>"#;
        assert_eq!(bootstrap(script, "erp-login").unwrap()["ok"], true);
        assert!(bootstrap(&script.repeat(2), "erp-login").is_err());
        assert!(bootstrap(script, "erp-bootstrap").is_err());
        for url in [
            "http://remote.invalid",
            "https://example.invalid/other",
            "https://user@example.invalid",
        ] {
            assert!(Session::new(&json!({"url":url})).is_err());
        }
    }
}
