//! Run a desktop flow relative to its job file, without opening a GUI.
use erp_flow_core::{run, Job, Stats};
use serde_json::json;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;

const USAGE: &str = "Usage: erp-migration-run <job.json> [--write] [--events]";

fn emit(stage: &str, entity: &str, count: u64, done: bool) {
    let event = json!({"stage":stage, "entity":entity, "count":count, "done":done});
    // A closed monitor pipe must not interrupt a local export.
    let _ = writeln!(io::stdout().lock(), "{event}");
}

fn execute(path: &Path, write: bool, events: bool) -> Result<Stats, String> {
    let file = std::fs::File::open(path).map_err(|_| "Cannot open the job file")?;
    let job: Job =
        serde_json::from_reader(io::BufReader::new(file)).map_err(|_| "Invalid job JSON")?;
    let root = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let stage = if write { "apply" } else { "dry-run" };
    let mut last = None;
    let stats = run(
        &job,
        root,
        !write,
        |stats| {
            if events && last != Some(stats.read) {
                emit(stage, "documents", stats.read, false);
                last = Some(stats.read);
            }
        },
        &AtomicBool::new(false),
    )?;
    if events {
        emit(stage, "documents", stats.read, true);
        emit("complete", "other", 0, true);
    }
    Ok(stats)
}

fn main() -> ExitCode {
    let (mut write, mut events, mut path) = (false, false, None);
    for arg in std::env::args_os().skip(1) {
        match arg.to_str() {
            Some("--write") => write = true,
            Some("--events") => events = true,
            Some("-h" | "--help") => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            _ if path.is_none() && !arg.to_string_lossy().starts_with('-') => {
                path = Some(PathBuf::from(arg))
            }
            _ => {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
        }
    }
    let Some(path) = path else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    if events {
        emit("start", "other", 0, false);
    }
    match execute(&path, write, events) {
        Ok(stats) => {
            if !events {
                let summary = json!({"dry_run":!write, "read":stats.read, "written":stats.written, "filtered":stats.filtered});
                let _ = writeln!(io::stdout().lock(), "{summary}");
            }
            ExitCode::SUCCESS
        }
        Err(reason) => {
            if events {
                emit("failed", "other", 0, true);
            }
            eprintln!("{reason}");
            ExitCode::FAILURE
        }
    }
}
