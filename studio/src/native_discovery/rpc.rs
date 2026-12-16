//! Odoo JSON-RPC metadata only. Reuse one direct connection across registry pages.
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;
use url::{Host, Position, Url};

const ADDRESS: &str = "Use HTTPS or a local HTTP service URL without credentials.";
const FAILURE: &str = "RPC metadata unavailable. Check endpoint and registry access.";
const PAGE: usize = 1000;

fn endpoint(address: &str) -> Result<(Url, Option<String>), &'static str> {
    let authority = address
        .split_once("://")
        .ok_or(ADDRESS)?
        .1
        .split('/')
        .next()
        .unwrap_or("");
    if authority.is_empty()
        || authority.contains('@')
        || address
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || "\\?#".contains(c))
    {
        return Err(ADDRESS);
    }
    let mut url = Url::parse(address).map_err(|_| ADDRESS)?;
    let mut host_header = None;
    match (url.scheme(), url.host()) {
        ("https", Some(_)) => {}
        ("http", Some(Host::Ipv4(ip))) if ip.is_loopback() => {}
        ("http", Some(Host::Ipv6(ip))) if ip.is_loopback() => {}
        ("http", Some(Host::Domain(name))) => {
            let local = name.strip_suffix('.').unwrap_or(name);
            if local != "localhost" && !local.ends_with(".localhost") {
                return Err(ADDRESS);
            }
            // A local virtual host may select the tenant. Pin the connection to
            // loopback even if DNS resolves the name somewhere else.
            host_header = Some(url[Position::BeforeHost..Position::AfterPort].to_owned());
            url.set_host(Some("127.0.0.1")).map_err(|_| ADDRESS)?;
        }
        _ => return Err(ADDRESS),
    }
    let mut path = url.path().trim_end_matches('/').to_owned();
    if !path.ends_with("/jsonrpc") {
        path.push_str("/jsonrpc");
    }
    url.set_path(&path);
    Ok((url, host_header))
}

#[derive(Deserialize)]
struct Reply {
    jsonrpc: String,
    id: u64,
    result: Value,
    error: Option<serde::de::IgnoredAny>,
}

pub(super) fn discover(request: &Value, model: &str) -> Result<Value, &'static str> {
    if request["port"].as_str().is_some_and(|s| !s.is_empty()) {
        return Err("Set the RPC port in the service URL.");
    }
    let (url, host) = endpoint(request["address"].as_str().ok_or(ADDRESS)?)?;
    let agent = ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(15)))
        .build()
        .new_agent();
    catalog(request, model, |payload| {
        let mut post = agent.post(url.as_str());
        if let Some(value) = &host {
            post = post.header("Host", value.as_str());
        }
        let mut response = post.send_json(payload).map_err(|_| FAILURE)?;
        if !response.status().is_success() {
            return Err(FAILURE);
        }
        response
            .body_mut()
            .with_config()
            .limit(4 * 1024 * 1024)
            .read_json()
            .map_err(|_| FAILURE)
    })
}

fn catalog(
    request: &Value,
    model: &str,
    mut send: impl FnMut(Value) -> Result<Reply, &'static str>,
) -> Result<Value, &'static str> {
    let mut sequence = 0u64;
    let mut call = |service: &str, method: &str, args: Value| {
        sequence += 1;
        let reply = send(json!({"jsonrpc":"2.0","method":"call","id":sequence,
            "params":{"service":service,"method":method,"args":args}}))?;
        if reply.jsonrpc != "2.0" || reply.id != sequence || reply.error.is_some() {
            return Err(FAILURE);
        }
        Ok(reply.result)
    };
    let (db, password) = (&request["database"], &request["secret"]);
    let uid = call(
        "common",
        "authenticate",
        json!([db, request["user"], password, {}]),
    )?
    .as_u64()
    .filter(|id| *id > 0)
    .ok_or("RPC authentication failed. Check database, user and secret.")?;
    let mut execute = |entity: &str, method: &str, args: Value, options: Value| {
        call(
            "object",
            "execute_kw",
            json!([db, uid, password, entity, method, args, options]),
        )
    };
    let models = inventory(
        &mut execute,
        "ir.model",
        "model",
        json!([["transient", "=", false]]),
    )?;
    let mut fields = Vec::new();
    if !model.is_empty() {
        if !models.iter().any(|n| n == model) {
            return Err("Selected model unavailable in the source registry.");
        }
        let metadata = execute(
            model,
            "fields_get",
            json!([]),
            json!({"attributes":["type","required","relation"]}),
        )?;
        for (name, spec) in metadata.as_object().ok_or(FAILURE)? {
            fields.push(
                json!({"name":name,"type":spec["type"],"required":spec["required"] == true,
                "relation":spec["relation"]}),
            );
        }
    }
    let mut warnings = Vec::new();
    let modules = inventory(
        &mut execute,
        "ir.module.module",
        "name",
        json!([["state", "=", "installed"]]),
    )
    .unwrap_or_else(|_| {
        warnings.push("Installed modules unavailable. Check registry read permissions.");
        Vec::new()
    });
    Ok(json!({"models":models,"fields":fields,"modules":modules,"warnings":warnings}))
}

fn inventory(
    execute: &mut impl FnMut(&str, &str, Value, Value) -> Result<Value, &'static str>,
    entity: &str,
    column: &str,
    domain: Value,
) -> Result<Vec<String>, &'static str> {
    let mut names = Vec::new();
    for offset in (0..100_000).step_by(PAGE) {
        let page = execute(
            entity,
            "search_read",
            json!([domain]),
            json!({"fields":[column],"offset":offset,"limit":PAGE,"order":"id"}),
        )?;
        let rows = page
            .as_array()
            .filter(|rows| rows.len() <= PAGE)
            .ok_or(FAILURE)?;
        for row in rows {
            let name = row[column]
                .as_str()
                .filter(|s| s.len() <= 256)
                .ok_or(FAILURE)?;
            names.push(name.to_owned());
        }
        if rows.len() < PAGE {
            return Ok(names);
        }
    }
    Err("Registry exceeds the metadata limit.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_https_or_direct_loopback_without_credentials() {
        for address in [
            "http://localhost.invalid",
            "http://[::2]",
            "https://u:p@host",
            "https://host?token=x",
            "https://host/#fragment",
            "https://host\\@evil",
            "http:///host",
            "file:///db",
        ] {
            assert!(endpoint(address).is_err());
        }
        let (url, host) = endpoint("http://demo.localhost:8069/path/").unwrap();
        assert_eq!(url.as_str(), "http://127.0.0.1:8069/path/jsonrpc");
        assert_eq!(host.as_deref(), Some("demo.localhost:8069"));
        assert_eq!(
            endpoint("https://example.invalid/jsonrpc/")
                .unwrap()
                .0
                .as_str(),
            "https://example.invalid/jsonrpc"
        );
    }

    #[test]
    fn reads_only_registry_pages_and_selected_field_metadata() {
        let req = json!({"database":"test","user":"operator","secret":"synthetic"});
        let data = catalog(&req, "x.site", |body| {
            let params = &body["params"];
            let args = &params["args"];
            let id = body["id"].as_u64().unwrap();
            let result = match id {
                1 => {
                    assert_eq!(params["method"], "authenticate");
                    json!(7)
                }
                2 | 3 => {
                    assert_eq!(params["method"], "execute_kw");
                    assert_eq!(args[3], "ir.model");
                    assert_eq!(args[4], "search_read");
                    assert_eq!(args[5], json!([[["transient", "=", false]]]));
                    assert_eq!(args[6]["fields"], json!(["model"]));
                    assert_eq!(args[6]["offset"], (id - 2) * 1000);
                    if id == 2 {
                        json!(vec![json!({"model":"x.other"}); PAGE])
                    } else {
                        json!([{"model":"x.site"}])
                    }
                }
                4 => {
                    assert_eq!(args[3], "x.site");
                    assert_eq!(args[4], "fields_get");
                    json!({"area_id":{"type":"many2one","relation":"x.area","string":"private"}})
                }
                5 => {
                    assert_eq!(args[3], "ir.module.module");
                    assert_eq!(args[5], json!([[["state", "=", "installed"]]]));
                    return Err(FAILURE);
                }
                _ => panic!("unexpected RPC"),
            };
            Ok(Reply {
                jsonrpc: "2.0".into(),
                id,
                result,
                error: None,
            })
        })
        .unwrap();
        assert_eq!(data["models"].as_array().unwrap().len(), 1001);
        assert_eq!(data["fields"][0]["relation"], "x.area");
        assert_eq!(data["modules"], json!([]));
        assert_eq!(data["warnings"].as_array().unwrap().len(), 1);
        assert!(!data.to_string().contains("private"));
        assert!(!data.to_string().contains("synthetic"));
    }

    #[test]
    fn mismatched_or_error_replies_stop_before_registry_access() {
        for response in [
            json!({"jsonrpc":"2.0","id":2,"result":7}),
            json!({"jsonrpc":"2.0","id":1,"result":7,"error":{"message":"private"}}),
            json!({"jsonrpc":"2.0","id":1,"result":false}),
        ] {
            let result = catalog(&json!({}), "", |body| {
                assert_eq!(body["id"], 1);
                Ok(serde_json::from_value(response.clone()).unwrap())
            });
            assert!(!result.unwrap_err().contains("private"));
        }
    }
}
