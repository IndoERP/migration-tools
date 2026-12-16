//! The project has no execution authority. An operator may explicitly install
//! a pinned offline verifier for one absolute project in their private settings.
use super::*;
use serde::Deserialize;
use std::io::{BufRead, BufReader, Read};
use std::process::{Command, Stdio};

const FAIL: &str = "Offline verifier unavailable or returned incomplete evidence. Check its installation and the saved selection.";
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Reviewer {
    project: PathBuf,
    executable: PathBuf,
    sha256: String,
    #[serde(default)]
    local_qa_workflows: Vec<usize>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Event {
    stage: String,
    done: u64,
    total: u64,
    ready: u64,
    hold: u64,
    status: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pause {
    status: String,
    as_of: String,
    files_planned: u64,
    files_bound: u64,
    files_verified: u64,
    tickets_planned: u64,
    tickets_complete: u64,
    tickets_verified: u64,
    expenses_verified: u64,
    verified_at: String,
}

fn pause_summary(bytes: &[u8]) -> Result<String, String> {
    let pause: Pause = serde_json::from_slice(bytes).map_err(|_| FAIL)?;
    let timestamp = |s: &str| {
        (10..=40).contains(&s.len())
            && s.bytes()
                .all(|b| b.is_ascii_digit() || b"-.:+TZ ".contains(&b))
    };
    if pause.status != "paused"
        || !timestamp(&pause.as_of)
        || !timestamp(&pause.verified_at)
        || pause.files_bound > pause.files_planned
        || pause.tickets_complete > pause.tickets_planned
        || pause.files_verified != pause.files_planned
        || pause.tickets_verified != pause.tickets_planned
    {
        return Err(FAIL.into());
    }
    Ok(format!(
        "Paused    ·    {}    ·    {} / {} files bound    ·    {} / {} tickets complete\nVerified by {}    ·    {} files    ·    {} tickets    ·    {} expenses    ·    Saved evidence only",
        pause.as_of,
        num(pause.files_bound),
        num(pause.files_planned),
        num(pause.tickets_complete),
        num(pause.tickets_planned),
        pause.verified_at,
        num(pause.files_verified),
        num(pause.tickets_verified),
        num(pause.expenses_verified)
    ))
}
fn private(path: &Path, limit: u64) -> bool {
    let Ok(meta) = path.symlink_metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            return false;
        }
    }
    meta.is_file() && meta.len() <= limit
}
impl Reviewer {
    pub(super) fn permits(&self, index: usize) -> bool {
        self.local_qa_workflows.contains(&(index + 1))
    }

    pub(super) fn rehearse(
        &self,
        index: usize,
        run: bool,
        meter: &Live,
        cancel: &AtomicBool,
    ) -> Result<String, String> {
        self.check()?;
        if !self.permits(index) || cancel.load(Ordering::Relaxed) {
            return Err("No local rehearsal registered for this workflow.".into());
        }
        let mut cmd = self.command(if run { "rehearse" } else { "refresh" })?;
        // Never terminate an operator while its private copy is being closed.
        let mut child = cmd.arg(index.to_string()).spawn().map_err(|_| FAIL)?;
        let reader = BufReader::new(child.stdout.take().ok_or(FAIL)?);
        let result = rehearsal_stream(reader, run, meter);
        let exit = child.wait().map_err(|_| FAIL)?;
        let summary = result?;
        if !exit.success() {
            return Err(FAIL.into());
        }
        Ok(summary)
    }
    pub(super) fn load(file: &Path) -> Option<Self> {
        let path = std::env::home_dir()?.join(".config/erp-migration-studio/reviewer.json");
        if !private(&path, 16384) {
            return None;
        }
        let this: Self = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
        (this.executable.is_absolute()
            && this.project.is_absolute()
            && this.project == file
            && this.sha256.len() == 64)
            .then_some(this)
    }
    fn check(&self) -> Result<(), String> {
        if !private(&self.executable, 128 * 1024 * 1024) {
            return Err(FAIL.into());
        }
        let mut handle = fs::File::open(&self.executable).map_err(|_| FAIL)?;
        let mut hash = Sha256::new();
        std::io::copy(&mut handle, &mut hash).map_err(|_| FAIL)?;
        if format!("{:x}", hash.finalize()) != self.sha256 {
            return Err(FAIL.into());
        }
        Ok(())
    }
    fn command(&self, action: &str) -> Result<Command, String> {
        let mut cmd = Command::new(&self.executable);
        cmd.env_clear();
        cmd.env("PATH", "/usr/bin:/bin:/opt/homebrew/bin");
        if let Some(home) = std::env::home_dir() {
            cmd.env("HOME", home);
        }
        cmd.arg(action)
            .arg(&self.project)
            .current_dir(self.executable.parent().ok_or(FAIL)?)
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .stdin(Stdio::null());
        Ok(cmd)
    }
    pub(super) fn status(&self) -> Result<String, String> {
        self.check()?;
        let mut child = self.command("status")?.spawn().map_err(|_| FAIL)?;
        let mut bytes = Vec::new();
        let read = child
            .stdout
            .take()
            .expect("piped")
            .take(4097)
            .read_to_end(&mut bytes);
        let result = child.wait().map_err(|_| FAIL)?;
        if !result.success() || read.is_err() || bytes.len() > 4096 {
            return Err(FAIL.into());
        }
        pause_summary(&bytes)
    }
    fn review(&self, index: usize, live: &Live) -> Result<Report, String> {
        let mut child = self
            .command("review")?
            .arg(index.to_string())
            .spawn()
            .map_err(|_| FAIL)?;
        let mut handle = BufReader::new(child.stdout.take().expect("piped"));
        let mut bytes = Vec::with_capacity(256);
        let result = (|| {
            let mut report = None;
            loop {
                // Let the current verifier clean its temporary replay before stopping.
                bytes.clear();
                if handle
                    .by_ref()
                    .take(4097)
                    .read_until(b'\n', &mut bytes)
                    .map_err(|_| FAIL)?
                    == 0
                {
                    break;
                }
                if bytes.len() > 4096 || report.is_some() || bytes.last() != Some(&b'\n') {
                    return Err(FAIL.into());
                }
                let event: Event = serde_json::from_slice(&bytes).map_err(|_| FAIL)?;
                let (stage, reason) = match event.stage.as_str() {
                    "provenance" => (0, "Check source evidence"),
                    "rules" => (1, "Check business rules"),
                    "mapping" => (2, "Check column mapping"),
                    "reconcile" => (3, "Check saved output"),
                    "attempted" => (3, "Prior QA attempt"),
                    "superseded" => (3, "Newer selection exists"),
                    "awaiting_qa" => (3, "Needs local QA"),
                    _ => return Err(FAIL.into()),
                };
                lock(live).tick(stage, event.done, event.total);
                match event.status.as_str() {
                    "running" => (),
                    "reviewed" | "stopped" => {
                        report = Some(Report {
                            index,
                            accepted: event.ready,
                            held: event.hold,
                            reason: (event.status == "stopped").then_some(reason),
                        })
                    }
                    _ => return Err(FAIL.into()),
                }
            }
            report.ok_or_else(|| FAIL.to_owned())
        })();
        if result.is_err() {
            let _ = child.kill();
        }
        let success = child.wait().map_err(|_| FAIL)?.success();
        let report = result?;
        if success != report.reason.is_none() {
            return Err(FAIL.into());
        }
        Ok(report)
    }
    pub(super) fn run(
        &self,
        selection: std::ops::Range<usize>,
        live: &Live,
        stop: &AtomicBool,
    ) -> Result<String, String> {
        self.check()?;
        let total = selection.len();
        let mut holds = 0;
        for index in selection {
            if stop.load(Ordering::Relaxed) {
                return Err("Review stopped.".into());
            }
            lock(live).new_review(index, total);
            let report = self.review(index, live)?;
            holds += usize::from(report.reason.is_some());
            let mut m = lock(live);
            m.finish(report.reason.is_none());
            m.reports.push(report);
        }
        Ok(format!(
            "{} matched   ·   {holds} stopped   ·   No ERP requests",
            total - holds
        ))
    }
}

fn rehearsal_stream(mut reader: impl BufRead, run: bool, meter: &Live) -> Result<String, String> {
    let mut line = Vec::new();
    let mut summary = None;
    loop {
        line.clear();
        if reader
            .by_ref()
            .take(4097)
            .read_until(b'\n', &mut line)
            .map_err(|_| FAIL)?
            == 0
        {
            break;
        }
        if line.len() > 4096 || !line.ends_with(b"\n") || summary.is_some() {
            return Err(FAIL.into());
        }
        let e: Event = serde_json::from_slice(&line).map_err(|_| FAIL)?;
        let (stage, detail) = match e.stage.as_str() {
            "provenance" | "rules" | "mapping" | "reconcile" | "awaiting_qa" => (0, "Selection"),
            "source" | "snapshot" => (1, "Live source"),
            "target" => (2, "Destination checks"),
            "runtime" | "cluster" | "server" => (3, "Local environment"),
            "precheck" | "units" | "write" => (4, "Local QA"),
            "verify" | "cleanup" | "receipt" => (5, "Reconciliation"),
            _ => return Err(FAIL.into()),
        };
        lock(meter).tick(stage, e.done, e.total);
        match e.status.as_str() {
            "running" => (),
            "stopped" => {
                return Err(format!(
                    "{detail} stopped. Check the operator record before continuing."
                ));
            }
            "reviewed"
                if e.stage == if run { "receipt" } else { "target" }
                    && e.done > 0
                    && e.ready == e.done
                    && e.total == e.done
                    && e.hold == 0 =>
            {
                summary = Some(if run {
                    format!(
                        "{} verified in local QA   ·   Local copy removed   ·   Destination unchanged",
                        num(e.done)
                    )
                } else {
                    format!(
                        "{} candidates checked against live data   ·   Read only   ·   Local QA still required",
                        num(e.done)
                    )
                });
            }
            _ => return Err(FAIL.into()),
        }
    }
    summary.ok_or_else(|| FAIL.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn live_checks_do_not_authorize_or_report_qa() {
        let m = Live::default();
        let preview=b"{\"stage\":\"target\",\"done\":7,\"ready\":7,\"total\":7,\"hold\":0,\"status\":\"reviewed\"}\n";
        assert!(rehearsal_stream(&preview[..], false, &m).is_ok());
        assert!(rehearsal_stream(&preview[..], true, &m).is_err());
        let full = String::from_utf8_lossy(preview).replace("target", "receipt");
        assert!(rehearsal_stream(full.as_bytes(), true, &m).is_ok());
        assert!(
            rehearsal_stream(
                full.replace("\"done\":7", "\"done\":6").as_bytes(),
                true,
                &m
            )
            .is_err()
        );
        assert!(rehearsal_stream(full.repeat(2).as_bytes(), true, &m).is_err());
    }
    #[test]
    fn pause_status_requires_a_consistent_complete_snapshot() {
        let valid = serde_json::json!({
            "status":"paused", "as_of":"2026-01-01", "verified_at":"2026-03-10T00:00:00Z",
            "files_planned":4, "files_bound":2, "files_verified":4, "tickets_planned":1,
            "tickets_complete":1, "tickets_verified":1, "expenses_verified":3
        });
        let read = |data: &serde_json::Value| pause_summary(&serde_json::to_vec(data).unwrap());
        assert!(read(&valid).unwrap().contains("2 / 4 files"));
        for (field, value) in [
            ("status", serde_json::json!("running")),
            ("tickets_verified", serde_json::json!(0)),
            ("files_bound", serde_json::json!(8)),
            ("as_of", serde_json::json!("bad input")),
        ] {
            let mut invalid = valid.clone();
            invalid[field] = value;
            assert!(read(&invalid).is_err());
        }
    }
}
