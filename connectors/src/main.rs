//! A single request per process. Consumers must see a final count and clean exit.
use erp_migration_connectors::{Request, execute, read_request};
use serde::Serialize;
use std::io::{self, Write};
use std::path::Path;

#[derive(Serialize)]
struct Item {
    value: serde_json::Value,
}

fn run(out: &mut impl Write) -> Result<(), String> {
    let mut args = std::env::args_os().skip(1);
    let mut req = match args.next().as_deref().and_then(|s| s.to_str()) {
        Some("--check-report") => {
            let file = args.next().ok_or("Choose one saved report.")?;
            if args.next().is_some() {
                return Err("Report checks only accept a local file.".into());
            }
            let summary = erp_migration_connectors::report::check_file(Path::new(&file))?;
            return writeln!(out, "{}", serde_json::json!({"summary":summary}))
                .map_err(|_| "Cannot deliver report summary".into());
        }
        Some("--stdio") => Request::parse(io::stdin().lock())?,
        Some("--request") => read_request(Path::new(&args.next().ok_or("Choose a request file")?))?,
        _ => {
            return Err(
                "Usage: erp-migration-connect (--stdio | --request FILE) [--allow-write] or --check-report FILE".into(),
            );
        }
    };
    if let Some(flag) = args.next() {
        if flag != "--allow-write" || args.next().is_some() || req.config["type"] != "erpforall" {
            return Err("Invalid connector flags".into());
        }
        req.allow_write = true;
    }
    let mut count = 0_u64;
    let failed = "Cannot deliver connector response";
    execute(&req, &mut |value| {
        serde_json::to_writer(&mut *out, &Item { value }).map_err(|_| failed)?;
        out.write_all(b"\n").map_err(|_| failed)?;
        count += 1;
        Ok(())
    })?;
    writeln!(out, "{{\"done\":true,\"count\":{count}}}")
        .and_then(|_| out.flush())
        .map_err(|_| failed.into())
}

fn main() -> std::process::ExitCode {
    let mut out = io::BufWriter::with_capacity(65536, io::stdout().lock());
    if let Err(reason) = run(&mut out) {
        let _ = writeln!(out, "{}", serde_json::json!({"error":reason}));
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}
