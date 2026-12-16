//! Run a desktop flow relative to its job file, without opening a GUI.
use erp_flow_core::project::{load_job, run_project};
use erp_flow_core::{audit, run};
use serde_json::json;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;

const USAGE: &str = "Usage: erp-migration-run <job.json> [--write] [--events]
       erp-migration-run <job.json> --audit
       erp-migration-run --project <file.studio.json> [--write [--resume]]";

fn emit(stage: &str, entity: &str, count: u64, done: bool) {
    let event = json!({"stage":stage, "entity":entity, "count":count, "done":done});
    // A closed monitor pipe must not interrupt a local export.
    let _ = writeln!(io::stdout().lock(), "{event}");
}

#[derive(Default)]
struct Options {
    write: bool,
    events: bool,
    audit: bool,
    project: bool,
    resume: bool,
}

fn execute(path: &Path, options: &Options) -> Result<ExitCode, String> {
    let cancel = AtomicBool::new(false);
    let write = options.write;
    if options.project {
        let workflows = run_project(path, write, options.resume, |_, _| {}, &cancel)?;
        let summary = json!({"dry_run":!write, "workflows":workflows});
        let _ = writeln!(io::stdout().lock(), "{summary}");
        return Ok(ExitCode::SUCCESS);
    }
    let job = load_job(path)?;
    let root = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if options.audit {
        let report = audit(&job, root, |_| {}, &cancel)?;
        let summary = serde_json::to_string(&report).map_err(|_| "Cannot encode audit")?;
        let _ = writeln!(io::stdout().lock(), "{summary}");
        return Ok(if report.rejected > 0 {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        });
    }
    let stage = if write { "apply" } else { "dry-run" };
    let mut last = None;
    let stats = run(
        &job,
        root,
        !write,
        |stats| {
            if options.events && last != Some(stats.read) {
                emit(stage, "documents", stats.read, false);
                last = Some(stats.read);
            }
        },
        &cancel,
    )?;
    if options.events {
        emit(stage, "documents", stats.read, true);
        emit("complete", "other", 0, true);
    } else {
        let summary = json!({"dry_run":!write, "read":stats.read, "written":stats.written, "filtered":stats.filtered});
        let _ = writeln!(io::stdout().lock(), "{summary}");
    }
    Ok(ExitCode::SUCCESS)
}

fn main() -> ExitCode {
    let mut options = Options::default();
    let mut path = None;
    for arg in std::env::args_os().skip(1) {
        match arg.to_str() {
            Some("--write") => options.write = true,
            Some("--events") => options.events = true,
            Some("--project") if path.is_none() => options.project = true,
            Some("--audit") => options.audit = true,
            Some("--resume") => options.resume = true,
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
    if (options.resume && !(options.write && options.project))
        || (options.audit && (options.project || options.write || options.events))
        || (options.project && options.events)
    {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    if options.events {
        emit("start", "other", 0, false);
    }
    match execute(&path, &options) {
        Ok(status) => status,
        Err(reason) => {
            if options.events {
                emit("failed", "other", 0, true);
            }
            eprintln!("{reason}");
            ExitCode::FAILURE
        }
    }
}
