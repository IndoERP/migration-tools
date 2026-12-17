//! The project has no execution authority. An operator may explicitly install
//! a pinned operator for one absolute project in their private settings.
use super::*;
use serde::Deserialize;
use std::io::{BufRead, BufReader, Read};
use std::process::{Command, Stdio};

const FAIL: &str = "Offline verifier unavailable or returned incomplete evidence. Check its installation and the saved selection.";
#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Reviewer {
    project: PathBuf,
    executable: PathBuf,
    sha256: String,
    #[serde(default)]
    local_qa_workflows: Vec<usize>,
    #[serde(default)]
    delivery_workflows: Vec<usize>,
    delivery_target: Option<String>,
    #[serde(default)]
    verification_workflows: Vec<usize>,
    #[serde(default)]
    pub(super) service_checks: bool,
    #[serde(default)]
    pub(super) source_changes: bool,
    #[serde(default)]
    pub(super) operational_delta: bool,
    #[serde(default)]
    pub(super) domain_checks: Vec<String>,
    #[serde(default)]
    pub(super) mail_capture: bool,
    #[serde(default)]
    pub(super) destination_checks: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Operation {
    Refresh,
    Rehearse,
    Apply,
    Verify,
}
impl Operation {
    pub(super) fn live(self) -> bool {
        matches!(self, Self::Apply | Self::Verify)
    }
    fn finish(self, success: bool, result: Result<String, String>) -> Result<String, String> {
        if success && result.is_ok() {
            return result;
        }
        match self {
            Self::Apply => Err(
                "Destination result unconfirmed. Inspect the operator receipt before continuing.".into(),
            ),
            Self::Verify => Err(
                "Read-only verification incomplete. Check connectivity and the current delivery receipt. No delivery was requested.".into(),
            ),
            _ => result.and(Err(FAIL.into())),
        }
    }
    fn command(self) -> &'static str {
        match self {
            Self::Refresh => "refresh",
            Self::Rehearse => "rehearse",
            Self::Apply => "apply-efa",
            Self::Verify => "verify-efa",
        }
    }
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

fn service_summary(tickets: &[u8], hours: &[u8]) -> Result<String, String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Tickets {
        status: String,
        tickets: u64,
        messages: u64,
        files: u64,
        work: u64,
        grants: u64,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Hours {
        status: String,
        lanes: u64,
        cases: u64,
        rows: u64,
    }
    let t: Tickets = serde_json::from_slice(tickets).map_err(|_| FAIL)?;
    let h: Hours = serde_json::from_slice(hours).map_err(|_| FAIL)?;
    if t.status != "reviewed"
        || h.status != "verified"
        || t.tickets == 0
        || h.cases == 0
        || h.lanes == 0
    {
        return Err(FAIL.into());
    }
    Ok(format!(
        "Ticket evidence    ·    {} tickets    ·    {} messages    ·    {} files    ·    {} work records    ·    {} grants\nService hours    ·    {} cases    ·    {} entries across {} archives    ·    Read only",
        num(t.tickets),
        num(t.messages),
        num(t.files),
        num(t.work),
        num(t.grants),
        num(h.cases),
        num(h.rows),
        num(h.lanes)
    ))
}

const SOURCE_INCOMPLETE: &str =
    "Source check incomplete. Check connectivity and access, then retry when the source is stable.";

fn source_stream(mut reader: impl BufRead, meter: &Live) -> Result<String, String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Window {
        status: String,
        models: u64,
        records: u64,
        entered: u64,
        changed: u64,
        no_longer_visible: u64,
        baseline: bool,
    }
    #[derive(Deserialize)]
    #[serde(untagged, deny_unknown_fields)]
    enum SourceLine {
        Progress {
            stage: String,
            pass: u8,
            models: u32,
            total: u32,
            records: u64,
        },
        Summary(Window),
    }
    let mut line = Vec::new();
    let mut prev = SourceProgress::default();
    let mut first_count = None;
    let w = loop {
        line.clear();
        reader
            .by_ref()
            .take(4097)
            .read_until(b'\n', &mut line)
            .map_err(|_| SOURCE_INCOMPLETE)?;
        if line.is_empty() || line.len() > 4096 {
            return Err(SOURCE_INCOMPLETE.into());
        }
        let event: SourceLine = serde_json::from_slice(&line).map_err(|_| SOURCE_INCOMPLETE)?;
        match event {
            SourceLine::Summary(w) => break w,
            SourceLine::Progress {
                stage,
                pass,
                models,
                total,
                records,
            } => {
                let next = if prev.models == prev.total {
                    (prev.pass + 1, 1)
                } else {
                    (prev.pass, prev.models + 1)
                };
                if stage != "source"
                    || pass > 2
                    || (pass, models) != next
                    || models > total
                    || (prev.total > 0 && prev.total != total)
                    || (prev.pass == pass && records < prev.records)
                {
                    return Err(SOURCE_INCOMPLETE.into());
                }
                if pass == 1 && models == total {
                    first_count = Some(records);
                }
                prev = SourceProgress {
                    pass,
                    models,
                    total,
                    records,
                };
                lock(meter).source_check = Some(prev);
            }
        }
    };
    if !reader.fill_buf().map_err(|_| SOURCE_INCOMPLETE)?.is_empty()
        || (prev.pass != 0
            && (prev.pass != 2
                || prev.models != prev.total
                || u64::from(prev.total) != w.models
                || first_count != Some(w.records)
                || prev.records != w.records))
        || w.status != "verified"
        || w.models == 0
        || w.entered
            .checked_add(w.changed)
            .is_none_or(|n| n > w.records)
        || (w.baseline && (w.entered != 0 || w.changed != 0 || w.no_longer_visible != 0))
    {
        return Err(SOURCE_INCOMPLETE.into());
    }
    lock(meter).source_summary = Some(SourceSummary {
        models: w.models,
        records: w.records,
        changes: (!w.baseline).then_some([w.entered, w.changed, w.no_longer_visible]),
    });
    let comparison = if w.baseline {
        "Initial baseline saved. Run again to compare changes.".to_owned()
    } else {
        format!(
            "{} newly visible    ·    {} changed    ·    {} no longer visible",
            num(w.entered),
            num(w.changed),
            num(w.no_longer_visible)
        )
    };
    Ok(format!(
        "Source verified    ·    {} models    ·    {} records    ·    Read only\n{comparison}",
        num(w.models),
        num(w.records)
    ))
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

    pub(super) fn target(&self, index: usize) -> Option<&str> {
        self.delivery_target.as_deref().filter(|name| {
            (self.delivery_workflows.contains(&(index + 1))
                || self.verification_workflows.contains(&(index + 1)))
                && !name.is_empty()
                && *name == name.trim()
                && name.len() <= 96
                && !name.chars().any(char::is_control)
        })
    }

    pub(super) fn can_apply(&self, index: usize) -> bool {
        self.target(index).is_some()
            && self.delivery_workflows.contains(&(index + 1))
            && !self.verification_workflows.contains(&(index + 1))
    }
    pub(super) fn operate(
        &self,
        index: usize,
        operation: Operation,
        meter: &Live,
        cancel: &AtomicBool,
    ) -> Result<String, String> {
        // Bind the confirmation to the exact registration shown to the operator.
        let permitted = if operation == Operation::Apply {
            self.can_apply(index)
        } else if operation.live() {
            self.target(index).is_some()
        } else {
            self.permits(index)
        };
        if Self::load(&self.project).as_ref() != Some(self)
            || cancel.load(Ordering::Relaxed)
            || !permitted
        {
            return Err("Registration unavailable or changed. Reopen delivery.".into());
        }
        self.check()?;
        let mut cmd = self.command(operation.command())?;
        // Never interrupt an ongoing write or abandon local cleanup. Drain
        // malformed output without displaying it or sending a second command.
        let mut child = cmd.arg(index.to_string()).spawn().map_err(|_| FAIL)?;
        let mut reader = BufReader::new(child.stdout.take().ok_or(FAIL)?);
        let result = operator_stream(&mut reader, operation, meter);
        if result.is_err() {
            let _ = std::io::copy(&mut reader, &mut std::io::sink());
        }
        let success = child.wait().is_ok_and(|status| status.success());
        operation.finish(success, result)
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
            && domains::supported(&this.domain_checks)
            && domains::valid_online(&this.destination_checks)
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
        if action.starts_with("verify-") && action != "verify-efa" {
            cmd.env("STUDIO_READ_PROGRESS", "1");
        }
        if action == "mail-capture" {
            cmd.env("STUDIO_MAIL_PROGRESS", "1");
        }
        if action == "source-window" {
            cmd.env("STUDIO_SOURCE_PROGRESS", "1");
        }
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
    fn snapshot(&self, action: &str) -> Result<Vec<u8>, String> {
        self.check()?;
        let mut child = self.command(action)?.spawn().map_err(|_| FAIL)?;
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
        Ok(bytes)
    }
    pub(super) fn archives(&self, meter: &Live, stop: &AtomicBool) -> Result<String, String> {
        if self.domain_checks.is_empty() || Self::load(&self.project).as_ref() != Some(self) {
            return Err(FAIL.into());
        }
        domains::offline(&self.domain_checks, meter, stop, |action| {
            // Recovery owns a scratch directory and must finish cleanup.
            if action == "domain-recovery" {
                return self.snapshot(action);
            }
            self.check()?;
            cancellable_read(self.command(action)?, stop)
        })
    }
    pub(super) fn online_check(
        &self,
        key: &'static str,
        meter: &Live,
        stop: &AtomicBool,
    ) -> Result<String, String> {
        const ERROR: &str =
            "Online check stopped. Review the operator checkpoint. No data was submitted.";
        if Self::load(&self.project).as_ref() != Some(self) || stop.load(Ordering::Relaxed) {
            return Err(ERROR.into());
        }
        let (name, command) = if key == "mail" && self.mail_capture {
            ("Mail metadata", "mail-capture".to_owned())
        } else {
            let (_, name) = domains::ONLINE
                .into_iter()
                .find(|(k, _)| *k == key && self.destination_checks.iter().any(|id| id == key))
                .ok_or(ERROR)?;
            (name, format!("verify-{key}"))
        };
        self.check()?;
        {
            let mut m = lock(meter);
            m.checking_domain = Some(name);
            m.online = Some(key);
        }
        let mut child = self.command(&command)?.spawn().map_err(|_| ERROR)?;
        let mut reader = BufReader::new(child.stdout.take().expect("piped"));
        let result = domains::stream(key, &mut reader, meter);
        if result.is_err() {
            let _ = std::io::copy(&mut reader, &mut std::io::sink());
        }
        if !child.wait().map_err(|_| ERROR)?.success() {
            return Err(ERROR.into());
        }
        let r = result.map_err(|_| ERROR)?;
        let summary = r.summary();
        let mut m = lock(meter);
        m.domains.push(r);
        m.checking_domain = None;
        summary
    }
    pub(super) fn recovery(&self) -> Result<String, String> {
        if !self.domain_checks.iter().any(|key| key == "recovery")
            || Self::load(&self.project).as_ref() != Some(self)
        {
            return Err(FAIL.into());
        }
        domains::recovery(&self.snapshot("recovery-plan")?)
    }
    pub(super) fn status(&self) -> Result<String, String> {
        pause_summary(&self.snapshot("status")?)
    }
    pub(super) fn dependencies(&self, meter: &Live) -> Result<String, String> {
        if !self.operational_delta || !self.source_changes {
            return Err("Dependency review is not registered.".into());
        }
        {
            let mut progress = lock(meter);
            progress.online = Some("dependencies");
            progress.checking_domain = Some("migration dependencies");
        }
        let bytes=self.snapshot("operational-delta").map_err(|_|"Dependency review stopped. Check connectivity, access and the latest source snapshot.")?;
        let result = dependencies::parse(&bytes)?;
        let mut progress = lock(meter);
        progress.dependencies = Some(result);
        progress.checking_domain = None;
        Ok("Review only. No destination changes.".into())
    }
    pub(super) fn source_window(
        &self,
        file: &Path,
        meter: &Live,
        stop: &AtomicBool,
    ) -> Result<String, String> {
        if stop.load(Ordering::Relaxed) {
            return Err("Source check stopped.".into());
        }
        if !self.source_changes || Self::load(file).as_ref() != Some(self) {
            return Err("Source check unavailable. Reopen the registered project.".into());
        }
        // Let the operator finish its local checkpoint before honoring a stop.
        self.check().map_err(|_| SOURCE_INCOMPLETE)?;
        let mut child = self
            .command("source-window")?
            .spawn()
            .map_err(|_| SOURCE_INCOMPLETE)?;
        let mut reader = BufReader::new(child.stdout.take().expect("piped"));
        let result = source_stream(&mut reader, meter);
        if result.is_err() {
            let _ = std::io::copy(&mut reader, &mut std::io::sink());
        }
        drop(reader);
        if !child.wait().map_err(|_| SOURCE_INCOMPLETE)?.success() {
            return Err(SOURCE_INCOMPLETE.into());
        }
        if stop.load(Ordering::Relaxed) {
            return Err("Source check stopped. The local baseline may have advanced.".into());
        }
        result
    }
    pub(super) fn service(&self) -> Result<String, String> {
        if !self.service_checks || Self::load(&self.project).as_ref() != Some(self) {
            return Err(FAIL.into());
        }
        service_summary(
            &self.snapshot("ticket-cases")?,
            &self.snapshot("ticket-hours")?,
        )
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

// Only for offline readers. Never terminate a writer or a checkpoint update.
fn cancellable_read(mut cmd: Command, stop: &AtomicBool) -> Result<Vec<u8>, String> {
    if stop.load(Ordering::Relaxed) {
        return Err("Review stopped.".into());
    }
    let mut child = cmd.stdout(Stdio::piped()).spawn().map_err(|_| FAIL)?;
    let out = child.stdout.take().expect("piped");
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        out.take(4097).read_to_end(&mut bytes).map(|_| bytes)
    });
    let status = loop {
        if stop.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            return Err("Review stopped.".into());
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(FAIL.into());
            }
        }
    };
    let bytes = reader.join().map_err(|_| FAIL)?.map_err(|_| FAIL)?;
    if !status.success() || bytes.len() > 4096 {
        return Err(FAIL.into());
    }
    Ok(bytes)
}

fn operator_stream(
    mut reader: impl BufRead,
    op: Operation,
    meter: &Live,
) -> Result<String, String> {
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
            "backup" if op.live() => (3, "Destination backup"),
            "precheck" | "units" | "write" if op.live() => (4, "Destination"),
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
                if (e.stage == "receipt" || (e.stage == "target" && op == Operation::Refresh))
                    && e.done > 0
                    && e.ready == e.done
                    && e.total == e.done
                    && e.hold == 0 =>
            {
                let message = match op {
                    Operation::Refresh if e.stage == "receipt" => {
                        "verified at destination   ·   Read only"
                    }
                    Operation::Refresh => {
                        "candidates checked against live data   ·   Read only   ·   Check the QA receipt before delivery"
                    }
                    Operation::Rehearse => {
                        "verified in local QA   ·   Local copy removed   ·   Destination unchanged"
                    }
                    Operation::Apply => "verified at destination   ·   Delivery receipt confirmed",
                    Operation::Verify => "verified at destination   ·   Read only",
                };
                summary = Some(format!("{} {message}", num(e.done)));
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
    fn reconciliation_only_registration_cannot_run_a_writer() {
        let reviewer: Reviewer = serde_json::from_value(serde_json::json!({
            "project":"/demo", "executable":"/bin/example", "sha256":"a".repeat(64),
            "destination_checks":["ledger","qa"]
        }))
        .unwrap();
        assert!(domains::valid_online(&reviewer.destination_checks));
        assert!(!reviewer.permits(0) && !reviewer.can_apply(0) && reviewer.target(0).is_none());
        for name in ["verify-ledger", "verify-qa"] {
            let cmd = reviewer.command(name).unwrap();
            assert!(cmd.get_args().eq([name, "/demo"]));
            assert!(cmd.get_envs().any(
                |(key, value)| key == "STUDIO_READ_PROGRESS" && value.is_some_and(|v| v == "1")
            ));
        }
    }
    #[test]
    fn source_check_requires_opt_in_without_granting_delivery() {
        let mut config = serde_json::json!({
            "project":"/demo", "executable":"/bin/example", "sha256":"a".repeat(64)
        });
        let default: Reviewer = serde_json::from_value(config.clone()).unwrap();
        assert!(!default.source_changes);
        config["source_changes"] = true.into();
        let r: Reviewer = serde_json::from_value(config).unwrap();
        assert!(r.source_changes);
        assert!(!r.permits(0) && !r.can_apply(0) && r.target(0).is_none());
        let command = r.command("source-window").unwrap();
        assert!(command.get_args().eq(["source-window", "/demo"]));
        let progress = |cmd: &Command| {
            cmd.get_envs()
                .any(|(k, v)| k == "STUDIO_SOURCE_PROGRESS" && v.is_some_and(|s| s == "1"))
        };
        assert!(progress(&command));
        assert!(!progress(&r.command("status").unwrap()));
        assert_eq!(
            r.source_window(&r.project, &Live::default(), &AtomicBool::new(true))
                .unwrap_err(),
            "Source check stopped."
        );
    }

    #[test]
    fn source_check_distinguishes_initial_baseline_and_newly_visible_rows() {
        let baseline = br#"{"status":"verified","models":3,"records":5,"entered":0,"changed":0,"no_longer_visible":0,"baseline":true}"#;
        assert!(
            source_stream(&baseline[..], &Live::default())
                .unwrap()
                .contains("Initial baseline")
        );
        let delta = br#"{"status":"verified","models":3,"records":5,"entered":2,"changed":3,"no_longer_visible":7,"baseline":false}
"#;
        let summary = source_stream(&delta[..], &Live::default()).unwrap();
        assert!(summary.contains("2 newly visible"));
        assert!(summary.contains("3 changed"));
        assert!(summary.contains("7 no longer visible"));
    }

    #[test]
    fn source_check_tracks_two_sequential_passes_and_requires_matching_totals() {
        let events = [
            r#"{"stage":"source","pass":1,"models":1,"total":2,"records":3}"#,
            r#"{"stage":"source","pass":1,"models":2,"total":2,"records":5}"#,
            r#"{"stage":"source","pass":2,"models":1,"total":2,"records":3}"#,
            r#"{"stage":"source","pass":2,"models":2,"total":2,"records":5}"#,
            r#"{"status":"verified","models":2,"records":5,"entered":0,"changed":1,"no_longer_visible":0,"baseline":false}"#,
        ];
        let meter = Live::default();
        let valid = events.join("\n");
        assert!(
            source_stream(valid.as_bytes(), &meter)
                .unwrap()
                .contains("1 changed")
        );
        let p = lock(&meter).source_check.unwrap();
        assert_eq!((p.pass, p.models, p.total, p.records), (2, 2, 2, 5));
        for invalid in [
            events[1..].join("\n"),
            events[..4].join("\n"),
            [events[0], events[4]].join("\n"),
            format!("{}\n{valid}", events[0]),
            valid.replacen("source", "other", 1),
            valid.replacen("\"total\":2", "\"total\":1", 1),
            valid.replacen("\"records\":3", "\"records\":6", 1),
            valid.replacen("\"records\":5", "\"records\":4", 1),
            valid.replace(
                "\"status\":\"verified\",\"models\":2",
                "\"status\":\"verified\",\"models\":3",
            ),
            valid.replace("\"entered\":0", "\"entered\":0,\"extra\":0"),
            format!("{}{valid}", " ".repeat(4096)),
        ] {
            assert_eq!(
                source_stream(invalid.as_bytes(), &Live::default()).unwrap_err(),
                SOURCE_INCOMPLETE
            );
        }
    }

    #[test]
    fn source_check_rejects_partial_inconsistent_or_extra_output() {
        let line = r#"{"status":"verified","models":3,"records":5,"entered":2,"changed":3,"no_longer_visible":0,"baseline":false}"#;
        for invalid in [
            line.replace("verified", "incomplete"),
            line.replace("false", "true"),
            line.replace(":3,", ":-1,"),
            line.replace(":2,", ":18446744073709551615,"),
            line.replace(":5,", ":4,"),
            line.replace(",\"changed\":3", ""),
            line.replace("}", ",\"detail\":\"unexpected\"}"),
            format!("{line}\n{line}"),
        ] {
            assert_eq!(
                source_stream(invalid.as_bytes(), &Live::default()).unwrap_err(),
                SOURCE_INCOMPLETE
            );
        }
    }

    #[test]
    fn live_checks_do_not_authorize_or_report_qa() {
        let m = Live::default();
        let preview=b"{\"stage\":\"target\",\"done\":7,\"ready\":7,\"total\":7,\"hold\":0,\"status\":\"reviewed\"}\n";
        assert!(operator_stream(&preview[..], Operation::Refresh, &m).is_ok());
        assert!(operator_stream(&preview[..], Operation::Rehearse, &m).is_err());
        let full = String::from_utf8_lossy(preview).replace("target", "receipt");
        assert!(operator_stream(full.as_bytes(), Operation::Rehearse, &m).is_ok());
        assert!(
            operator_stream(
                full.replace("\"done\":7", "\"done\":6").as_bytes(),
                Operation::Rehearse,
                &m
            )
            .is_err()
        );
        assert!(operator_stream(full.repeat(2).as_bytes(), Operation::Rehearse, &m).is_err());
    }
    #[test]
    fn delivery_is_opt_in_per_workflow_and_named_destination() {
        let mut r: Reviewer = serde_json::from_value(serde_json::json!({
            "project":"/demo", "executable":"/bin/example", "sha256":"a".repeat(64),
            "local_qa_workflows":[1]
        }))
        .unwrap();
        assert!(r.permits(0));
        assert!(r.target(0).is_none());
        r.delivery_workflows = vec![2];
        for invalid in [None, Some(""), Some("  "), Some("demo\nother")] {
            r.delivery_target = invalid.map(String::from);
            assert!(r.target(1).is_none());
        }
        r.delivery_target = Some("Demo ERP".into());
        assert!(r.target(0).is_none());
        assert!(!r.permits(1));
        assert_eq!(r.target(1), Some("Demo ERP"));
        assert!(r.can_apply(1));
        r.verification_workflows = vec![2, 3];
        assert!(!r.can_apply(1));
        assert!(!r.can_apply(2));
        assert_eq!(r.target(2), Some("Demo ERP"));
        assert_eq!(Operation::Verify.command(), "verify-efa");
        assert_eq!(Operation::Apply.command(), "apply-efa");
    }
    #[test]
    fn read_only_failures_never_suggest_an_unconfirmed_write() {
        for (ok, result) in [(true, Err(FAIL.into())), (false, Ok("stale".into()))] {
            let verify = Operation::Verify.finish(ok, result.clone()).unwrap_err();
            assert!(verify.contains("Read-only") && !verify.contains("unconfirmed"));
            assert!(
                Operation::Apply
                    .finish(ok, result)
                    .unwrap_err()
                    .contains("unconfirmed")
            );
        }
    }
    #[test]
    fn destination_needs_one_complete_final_receipt() {
        let m = Live::default();
        let backup =
            r#"{"stage":"backup","done":0,"ready":0,"total":0,"hold":0,"status":"running"}"#;
        let pass =
            r#"{"stage":"receipt","done":7,"ready":7,"total":7,"hold":0,"status":"reviewed"}"#;
        let data = format!("{backup}\n{pass}\n");
        let apply = operator_stream(data.as_bytes(), Operation::Apply, &m).unwrap();
        assert!(apply.contains("Delivery receipt") && !apply.contains("local QA"));
        assert!(lock(&m).metrics[3].elapsed.is_some());
        let verify =
            operator_stream(format!("{pass}\n").as_bytes(), Operation::Verify, &m).unwrap();
        assert!(verify.contains("Read only"));
        for bad in [
            data.replace("receipt", "target"),
            data.replace("reviewed", "stopped"),
            data.replace("\"ready\":7", "\"ready\":5"),
            data.repeat(2),
        ] {
            assert!(operator_stream(bad.as_bytes(), Operation::Apply, &m).is_err());
        }
    }
    #[test]
    fn stopping_an_offline_read_does_not_wait_for_its_output() {
        let stop = Arc::new(AtomicBool::new(false));
        let token = stop.clone();
        let signal = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            token.store(true, Ordering::Relaxed);
        });
        let cmd = Command::new(std::env::current_exe().unwrap());
        assert!(cancellable_read(cmd, &AtomicBool::new(true)).is_err());
        #[cfg(unix)]
        {
            let mut sleeper = Command::new("/bin/sleep");
            sleeper.arg("4");
            assert_eq!(
                cancellable_read(sleeper, &stop).unwrap_err(),
                "Review stopped."
            );
        }
        signal.join().unwrap();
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
    #[test]
    fn refresh_can_recheck_an_existing_delivery_without_applying_it() {
        let raw = br#"{"stage":"receipt","done":2,"total":2,"ready":2,"hold":0,"status":"reviewed"}
"#;
        let meter = Live::default();
        let result = operator_stream(&raw[..], Operation::Refresh, &meter).unwrap();
        assert!(result.contains("verified at destination") && result.contains("Read only"));
    }
    #[test]
    fn archived_service_checks_must_both_pass() {
        let cases =
            br#"{"status":"reviewed","tickets":3,"messages":4,"files":1,"work":0,"grants":1}"#;
        let hours = br#"{"status":"verified","lanes":1,"cases":2,"rows":5}"#;
        assert!(service_summary(cases, hours).unwrap().contains("2 cases"));
        assert!(
            service_summary(
                cases,
                br#"{"status":"stopped","lanes":1,"cases":2,"rows":5}"#
            )
            .is_err()
        );
        assert!(service_summary(cases, b"{}").is_err());
    }
}
