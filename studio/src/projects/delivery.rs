//! Interactive operator console. No network action is triggered by opening
//! a project or by selecting a connection file.
use super::*;
use erp_migration_connectors::{
    delivery::Mode,
    pipeline::{self, Prepared, Recipe, legacy},
};
mod dependencies;
mod domains;
mod reviewer;
mod view;
use reviewer::Operation;

type Live = Arc<Mutex<Meter>>;
type Outcome = Result<(String, Option<(Prepared, bool)>), String>;

#[derive(Clone, Copy)]
enum Action {
    Review(bool),
    Prepare,
    Deliver(Mode),
}
#[derive(Default)]
pub(super) struct Delivery {
    list: view::ReportList,
    meter: Live,
    task: Option<Task>,
    notice: Option<Result<String, String>>,
    setup: Option<Setup>,
    recipe: Option<Arc<Recipe>>,
    packet: Option<Arc<Prepared>>,
    verified: bool,
    confirm: Option<Mode>,
    challenge: String,
    confirm_operator: Option<Operation>,
    apply_started: bool,
}
struct Setup {
    file: PathBuf,
    index: usize,
    titles: Vec<String>,
    archive: bool,
    verifier: Option<reviewer::Reviewer>,
}
impl Setup {
    fn read(file: &Path, index: usize) -> Result<Self, String> {
        let project = Project::load(file)?;
        let titles = (0..project.workflows.len())
            .map(|i| {
                project
                    .resolve(file, i)
                    .and_then(|p| erp_flow_core::project::load_job(&p))
                    .map(|job| job.name.chars().take(150).collect())
                    .unwrap_or_else(|_| "Unavailable workflow".into())
            })
            .collect::<Vec<_>>();
        if index >= titles.len() {
            return Err("Reopen the project to refresh the selection.".into());
        }
        Ok(Self {
            file: file.to_owned(),
            index,
            titles,
            archive: pipeline::review_only(file),
            verifier: reviewer::Reviewer::load(file),
        })
    }
}

struct Task {
    stop: Arc<AtomicBool>,
    worker: std::thread::JoinHandle<Outcome>,
    action: Option<Action>,
}
#[derive(Default, Clone, Copy)]
struct Metric {
    since: Option<Instant>,
    elapsed: Option<Duration>,
    count: u64,
    total: u64,
    failed: bool,
}
#[derive(Clone, Copy)]
struct Report {
    index: usize,
    accepted: u64,
    held: u64,
    reason: Option<&'static str>,
}
#[derive(Clone, Copy, Default)]
struct SourceProgress {
    pass: u8,
    models: u32,
    total: u32,
    records: u64,
}
#[derive(Clone, Copy)]
struct SourceSummary {
    models: u64,
    records: u64,
    changes: Option<[u64; 3]>,
}
#[derive(Clone, Default)]
struct Meter {
    domains: Vec<domains::Counts>,
    checking_domain: Option<&'static str>,
    online: Option<&'static str>,
    record_progress: Option<(u64, u64)>,
    checking: Option<(usize, usize)>,
    source_check: Option<SourceProgress>,
    source_summary: Option<SourceSummary>,
    dependencies: Option<dependencies::Summary>,
    operator: Option<Operation>,
    opening: bool,
    metrics: [Metric; 6],
    active: Option<usize>,
    reports: Vec<Report>,
    started: Option<Instant>,
    elapsed: Option<Duration>,
    scope: usize,
    current: usize,
}
#[derive(Debug, PartialEq, Eq)]
struct ReviewTotals {
    matched: u64,
    stopped: u64,
    accepted: u64,
    held: u64,
}
fn lock(live: &Live) -> std::sync::MutexGuard<'_, Meter> {
    live.lock().unwrap_or_else(|e| e.into_inner())
}
impl Meter {
    fn totals(&self) -> ReviewTotals {
        let stopped = self.reports.iter().filter(|r| r.reason.is_some()).count() as u64;
        ReviewTotals {
            matched: self.reports.len() as u64 - stopped,
            stopped,
            accepted: self.reports.iter().map(|r| r.accepted).sum(),
            held: self.reports.iter().map(|r| r.held).sum(),
        }
    }
    fn begin(&mut self, action: Option<Action>) {
        let old = self.metrics;
        *self = Self {
            started: Some(Instant::now()),
            ..Default::default()
        };
        if let Some(Action::Deliver(mode)) = action {
            self.metrics = old;
            if mode != Mode::Reconcile {
                self.metrics[0..3].fill(Metric::default());
            }
            self.metrics[match mode {
                Mode::Qa => 3,
                Mode::Apply => 4,
                Mode::Reconcile => 5,
            }..]
                .fill(Metric::default());
        }
    }
    fn new_review(&mut self, index: usize, total: usize) {
        self.metrics.fill(Metric::default());
        self.scope = total;
        self.current = index;
    }
    fn tick(&mut self, i: usize, count: u64, total: u64) {
        if self.active != Some(i) {
            self.finish(true);
            self.active = Some(i);
        }
        let metric = &mut self.metrics[i];
        metric.since.get_or_insert_with(Instant::now);
        metric.count = count;
        metric.total = total;
        metric.elapsed = None;
    }
    fn finish(&mut self, ok: bool) {
        if let Some(i) = self.active.take() {
            let m = &mut self.metrics[i];
            m.elapsed = m.since.map(|v| v.elapsed());
            m.failed = !ok;
        }
    }
}

impl Delivery {
    pub(super) fn running(&self) -> bool {
        self.task.is_some()
    }

    fn poll(&mut self) {
        if !self
            .task
            .as_ref()
            .is_some_and(|task| task.worker.is_finished())
        {
            return;
        }
        let task = self.task.take().unwrap();
        let result = task.worker.join().unwrap_or_else(|_| {
            Err("Worker stopped. Inspect checkpoints before continuing.".into())
        });
        let mut meter = lock(&self.meter);
        meter.finish(result.is_ok());
        meter.elapsed = meter.started.map(|s| s.elapsed());
        if let Some(Action::Deliver(Mode::Qa)) = task.action {
            self.verified = result.is_ok();
        }
        self.notice = Some(result.map(|(text, preview)| {
            if let Some((p, verified)) = preview {
                self.packet = Some(Arc::new(p));
                self.verified = verified;
                if verified {
                    meter.metrics[3] = Metric {
                        count: self.packet.as_ref().unwrap().rows,
                        total: self.packet.as_ref().unwrap().rows,
                        elapsed: Some(Duration::ZERO),
                        ..Default::default()
                    };
                }
            }
            text
        }));
    }
    fn spawn(
        &mut self,
        action: Option<Action>,
        job: impl FnOnce(&Live, &AtomicBool) -> Outcome + Send + 'static,
    ) {
        if self.running() {
            return;
        }
        if matches!(action, Some(Action::Review(_))) {
            self.list = Default::default();
        }
        self.notice = None;
        self.confirm = None;
        self.confirm_operator = None;
        self.challenge.clear();
        let meter = self.meter.clone();
        lock(&meter).begin(action);
        let stop = Arc::new(AtomicBool::new(false));
        let token = stop.clone();
        let worker = std::thread::spawn(move || job(&meter, &token));
        self.task = Some(Task {
            stop,
            worker,
            action,
        });
    }
    fn reset(&mut self) {
        self.confirm_operator = None;
        self.packet = None;
        self.recipe = None;
        self.verified = false;
        self.challenge.clear();
        self.confirm = None;
        self.notice = None;
        self.meter = Live::default();
    }
    fn inspect(&mut self, path: PathBuf) {
        self.spawn(None, move |_, stop| {
            let s = legacy::inspect_with_cancel(&path, stop)?;
            if s.blocked() {
                Err(s.message())
            } else {
                Ok((s.message(), None))
            }
        });
    }
    fn operate(&mut self, op: Operation) {
        let Some(setup) = &self.setup else { return };
        let Some(verifier) = setup.verifier.clone() else {
            return;
        };
        let index = setup.index;
        if self.running() || !setup.archive {
            return;
        }
        if op == Operation::Apply {
            if self.confirm_operator != Some(op) || self.apply_started || !verifier.can_apply(index)
            {
                return;
            }
            self.apply_started = true;
        }
        self.spawn(None, move |meter, stop| {
            lock(meter).operator = Some(op);
            Ok((verifier.operate(index, op, meter, stop)?, None))
        });
    }
    fn start(&mut self, action: Action) {
        let setup = self.setup.as_ref().unwrap();
        let file = setup.file.clone();
        let index = setup.index;
        let total = setup.titles.len();
        if matches!(action, Action::Prepare) {
            self.packet = None;
            self.verified = false;
        }
        let config = self.recipe.clone();
        let saved = self.packet.clone();
        self.spawn(Some(action), move |meter, cancel| {
            if let Action::Review(all) = action {
                let reviewer = reviewer::Reviewer::load(&file)
                    .ok_or("Install the offline verifier for this project.")?;
                let mut text =
                    reviewer.run(if all { 0..total } else { index..index + 1 }, meter, cancel)?;
                if all && !reviewer.domain_checks.is_empty() {
                    text.push_str("   ·   ");
                    text.push_str(&reviewer.archives(meter, cancel)?);
                }
                return Ok((text, None));
            }
            let mut progress =
                |stage: pipeline::Stage, n: u64, t: u64| lock(meter).tick(stage as usize, n, t);
            let recipe = config.as_ref().ok_or("Choose a delivery profile.")?;
            match action {
                Action::Prepare => {
                    let p = recipe.prepare(&file, index, cancel, &mut progress)?;
                    let verified = recipe.qa_verified(&p);
                    Ok((
                        format!(
                            "{} read   ·   {} filtered   ·   {} mapped   ·   SHA-256  {}…",
                            num(p.read),
                            num(p.filtered),
                            num(p.rows),
                            &p.fingerprint[..16]
                        ),
                        Some((p, verified)),
                    ))
                }
                Action::Deliver(mode) => {
                    let p = saved.as_ref().ok_or("Prepare and review a packet first.")?;
                    let n = recipe.execute(&file, index, p, mode, cancel, &mut progress)?;
                    let result = match mode {
                        Mode::Qa => "QA verified",
                        Mode::Apply => "ERP delivery verified",
                        Mode::Reconcile => "Reconciled",
                    };
                    Ok((
                        format!(
                            "{result}   ·   {} of {} rows matched on read-back",
                            num(n),
                            num(p.rows)
                        ),
                        None,
                    ))
                }
                Action::Review(_) => unreachable!(),
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_finished_review_counts_every_workflow_including_held_selections() {
        let mut m = Meter::default();
        for (index, reason) in [Some("Stopped"), None].into_iter().enumerate() {
            m.new_review(index, 2);
            m.reports.push(Report {
                index,
                reason,
                accepted: 3,
                held: index as u64,
            });
        }
        assert_eq!(
            m.totals(),
            ReviewTotals {
                matched: 1,
                stopped: 1,
                accepted: 6,
                held: 1
            }
        );
        m.begin(Some(Action::Review(false)));
        assert_eq!(m.totals().accepted, 0);
    }
    #[test]
    fn verified_counts_are_distinct_from_applied_and_stops_do_not_advance() {
        let mut m = Meter::default();
        m.tick(3, 23, 23);
        m.finish(true);
        m.begin(Some(Action::Deliver(Mode::Apply)));
        m.tick(4, 7, 23);
        m.finish(false);
        assert_eq!(m.metrics[3].count, 23);
        assert_eq!(m.metrics[4].count, 7);
        assert!(m.metrics[4].failed);
        assert!(m.metrics[5].since.is_none());
    }
}
