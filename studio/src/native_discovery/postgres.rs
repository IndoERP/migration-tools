//! Read one consistent registry snapshot with a native PostgreSQL client.
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::Ipv6Addr;
use std::path::{Component, Path};
use std::process::{Command, Stdio};

const ADDRESS: &str = "Use a PostgreSQL host or socket, port and database name.";
const FAILURE: &str =
    "PostgreSQL registry unavailable. Check address, credentials, TLS and metadata access.";
const LIMIT: u64 = 16 * 1024 * 1024;

// The model is a SQL literal supplied by psql, never an identifier or executable
// text. Only inspect the registry and information_schema, never business rows.
// Older registries may lack transient, required, relation or the module table.
const REGISTRY: &[u8] = br#"
\getenv entity STUDIO_MODEL
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
SET LOCAL search_path = pg_catalog;
SELECT COALESCE(json_agg(model), '[]')
FROM (SELECT model FROM public.ir_model m
      WHERE NOT COALESCE((to_jsonb(m)->>'transient')::boolean, false) LIMIT 100001) models;

SELECT :'entity' <> '' AS inspect_fields \gset
\if :inspect_fields
WITH registry AS (
    SELECT f.name, f.ttype, to_jsonb(f)->>'relation' AS relation,
           (to_jsonb(f)->>'required')::boolean AS required
    FROM public.ir_model_fields f WHERE f.model = :'entity' LIMIT 100001
), storage AS (
    SELECT column_name, CASE data_type
        WHEN 'character varying' THEN 'char'
        WHEN 'double precision' THEN 'float'
        WHEN 'timestamp without time zone' THEN 'datetime'
        WHEN 'timestamp with time zone' THEN 'datetime'
        ELSE data_type END AS kind
    FROM information_schema.columns
    WHERE table_schema = 'public' AND table_name = replace(:'entity', '.', '_')
)
SELECT CASE WHEN bool_or(s.column_name = 'id') THEN json_agg(json_build_object(
    'name', COALESCE(r.name, s.column_name), 'type', COALESCE(r.ttype, s.kind),
    'relation', COALESCE(r.relation, ''), 'required', COALESCE(r.required, false)))
    ELSE 'null'::json END
FROM registry r FULL JOIN storage s ON s.column_name = r.name
WHERE NOT (:'entity' = 'ir.attachment' AND COALESCE(r.name, s.column_name) = 'datas');
\else
SELECT '[]';
\endif

-- A restricted account may have no module grant. This last query alone
-- is optional. A failed connection still returns a nonzero psql status.
\set ON_ERROR_STOP off
SELECT COALESCE(json_agg(name), '[]')
FROM (SELECT name FROM public.ir_module_module WHERE state = 'installed' LIMIT 100001) modules;
\set ON_ERROR_STOP on
ROLLBACK;
"#;

fn simple_name(name: &str) -> bool {
    name.as_bytes()
        .first()
        .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

fn endpoint(address: &str, port: &str) -> Result<(String, u16), &'static str> {
    if address.contains([',', '%']) || address.chars().any(char::is_control) {
        return Err(ADDRESS);
    }
    let ipv6 = |s: &str| {
        s.parse::<Ipv6Addr>()
            .map(|ip| ip.to_string())
            .map_err(|_| ADDRESS)
    };
    let (host, inline) = if let Some(rest) = address.strip_prefix('[') {
        let (host, tail) = rest.split_once(']').ok_or(ADDRESS)?;
        (
            ipv6(host)?,
            if tail.is_empty() {
                None
            } else {
                Some(tail.strip_prefix(':').ok_or(ADDRESS)?)
            },
        )
    } else if address.matches(':').count() > 1 {
        (ipv6(address)?, None)
    } else {
        let (host, inline) = address
            .split_once(':')
            .map_or((address, None), |(h, p)| (h, Some(p)));
        if host.starts_with('/') {
            if Path::new(host)
                .components()
                .any(|c| c == Component::ParentDir)
            {
                return Err(ADDRESS);
            }
        } else if !simple_name(host) {
            return Err(ADDRESS);
        }
        (
            if host == "localhost" {
                "127.0.0.1"
            } else {
                host
            }
            .to_owned(),
            inline,
        )
    };
    let port = match (inline, port) {
        (Some(p), "") => p,
        (Some(_), _) => return Err(ADDRESS),
        (None, "") => "5432",
        (None, p) => p,
    };
    if port.len() > 5 || !port.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ADDRESS);
    }
    Ok((
        host,
        port.parse::<u16>().ok().filter(|p| *p > 0).ok_or(ADDRESS)?,
    ))
}

fn command(psql: &Path, request: &Value, model: &str) -> Result<Command, &'static str> {
    let (host, port) = endpoint(
        request["address"].as_str().ok_or(ADDRESS)?,
        request["port"].as_str().unwrap_or(""),
    )?;
    let db = request["database"]
        .as_str()
        .filter(|s| simple_name(s))
        .ok_or(ADDRESS)?;
    let mut cmd = Command::new(psql);
    cmd.env_clear()
        .args(["-X", "-w", "-qAt", "-v", "ON_ERROR_STOP=on", "-f", "-"])
        .env("LC_ALL", "C")
        .env("PGHOST",&host)
        .env("PGPORT",port.to_string())
        .env("PGDATABASE",db)
        .env("PGUSER", request["user"].as_str().ok_or(ADDRESS)?)
        .env("PGPASSWORD",request["secret"].as_str().ok_or(ADDRESS)?)
        .env("PGPASSFILE", if cfg!(windows) {"NUL"} else {"/dev/null"})
        .env("PGCLIENTENCODING","UTF8")
        .env("PGCONNECT_TIMEOUT","10")
        .env("PGOPTIONS","-c default_transaction_read_only=on -c statement_timeout=20000 -c search_path=pg_catalog")
        .env("PGGSSENCMODE","disable")
        .env("PGSSLCERTMODE","disable")
        .env("STUDIO_MODEL",model)
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    if host.starts_with('/') || matches!(host.as_str(), "127.0.0.1" | "::1") {
        cmd.env("PGSSLMODE", "disable");
    } else {
        cmd.env("PGSSLMODE", "verify-full")
            .env("PGSSLROOTCERT", "system");
    }
    Ok(cmd)
}

pub(super) fn discover(request: &Value, model: &str) -> Result<Value, &'static str> {
    let psql =
        super::postgres_tool("psql").ok_or("Install psql to inspect PostgreSQL metadata.")?;
    let mut child = command(&psql, request, model)?
        .spawn()
        .map_err(|_| FAILURE)?;
    let mut bytes = Vec::new();
    let read = child
        .stdin
        .take()
        .is_some_and(|mut input| input.write_all(REGISTRY).is_ok())
        && child
            .stdout
            .take()
            .is_some_and(|out| out.take(LIMIT + 1).read_to_end(&mut bytes).is_ok());
    if !read || bytes.len() as u64 > LIMIT {
        let _ = child.kill();
        let _ = child.wait();
        return Err(FAILURE);
    }
    if !child.wait().is_ok_and(|status| status.success()) {
        return Err(FAILURE);
    }
    catalog(&bytes)
}

fn catalog(bytes: &[u8]) -> Result<Value, &'static str> {
    let mut lines = std::str::from_utf8(bytes).map_err(|_| FAILURE)?.lines();
    let parse = |line: &str| {
        let items: Value = serde_json::from_str(line).map_err(|_| FAILURE)?;
        if !items.as_array().is_some_and(|a| a.len() <= 100_000) {
            return Err(FAILURE);
        }
        Ok(items)
    };
    let models = parse(lines.next().ok_or(FAILURE)?)?;
    let fields = parse(lines.next().ok_or(FAILURE)?)?;
    let mut warnings = Vec::new();
    let modules = if let Some(line) = lines.next() {
        parse(line)?
    } else {
        warnings.push("Installed modules unavailable. Check registry read permissions.");
        json!([])
    };
    if lines.next().is_some() {
        return Err(FAILURE);
    }
    Ok(json!({"models":models,"fields":fields,"modules":modules,"warnings":warnings}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_one_host_or_socket_and_rejects_dsn_and_ambiguous_ports() {
        for address in [
            "host=db",
            "host,other",
            "example:0",
            "host:65536",
            "host:",
            "[::1]:",
            "/tmp/../path",
            "db%20",
        ] {
            assert!(endpoint(address, "").is_err());
        }
        assert!(endpoint("db:5432", "5432").is_err());
        assert_eq!(endpoint("[::1]:5433", "").unwrap(), ("::1".into(), 5433));
        assert_eq!(
            endpoint("localhost", "").unwrap(),
            ("127.0.0.1".into(), 5432)
        );
        assert_eq!(
            endpoint("/tmp/socket", "5544").unwrap(),
            ("/tmp/socket".into(), 5544)
        );
    }

    #[test]
    fn uses_read_only_options_and_never_places_secrets_in_arguments() {
        let mut request = json!({"address":"db.invalid:5544","database":"synthetic","user":"operator","secret":"synthetic-password"});
        let cmd = command(Path::new("psql"), &request, "x.site").unwrap();
        let env: std::collections::BTreeMap<_, _> = cmd
            .get_envs()
            .map(|(k, v)| (k.to_str().unwrap(), v.unwrap().to_str().unwrap()))
            .collect();
        assert_eq!(env["PGSSLMODE"], "verify-full");
        assert_eq!(env["PGSSLROOTCERT"], "system");
        assert_eq!(env["PGSSLCERTMODE"], "disable");
        assert_eq!(env["PGPORT"], "5544");
        assert!(env["PGOPTIONS"].contains("default_transaction_read_only=on"));
        assert!(
            cmd.get_args()
                .all(|arg| !arg.to_string_lossy().contains("synthetic"))
        );
        request["database"] = json!("dbname=other");
        assert!(command(Path::new("psql"), &request, "").is_err());
    }

    #[test]
    fn only_the_module_list_may_be_missing() {
        let result = catalog(b"[\"x.site\"]\n[]\n").unwrap();
        assert_eq!(result["modules"], json!([]));
        assert_eq!(result["warnings"].as_array().unwrap().len(), 1);
        assert!(catalog(b"[\"x.site\"]\n").is_err());
        assert!(catalog(b"[\"x.site\"]\nnull\n[]\n").is_err());
        assert!(catalog(b"[]\n[]\n[]\nprivate").is_err());
    }
}
