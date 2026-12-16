use erp_flow_core::project::{load_job, run_project, Project, WorkflowResult};
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const MANIFEST: &str = "demo.studio.json";
const RECEIPT: &str = "items/out.csv.receipt.json";

#[test]
fn live_phases_distinguish_streaming_from_receipt_counts() {
    use erp_flow_core::project::{observe_project, Phase::*};
    let f = Fixture::new();
    let observe = |write, resume| {
        let mut seen = Vec::new();
        observe_project(
            &f.file(),
            write,
            resume,
            |i, phase, stats| {
                if i == 0 {
                    seen.push((phase, stats.written));
                }
            },
            &AtomicBool::new(false),
        )
        .unwrap();
        seen
    };
    assert_eq!(
        observe(false, false),
        [(Checking, 0), (Streaming, 0), (Streaming, 1)]
    );
    assert_eq!(
        observe(true, false),
        [(Checking, 0), (Streaming, 0), (Streaming, 1), (Sealing, 1)]
    );
    assert_eq!(
        observe(true, true),
        [(Checking, 0), (Verifying, 0), (Verifying, 1)]
    );
}

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static ID: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "erp-project-{}-{}",
            std::process::id(),
            ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let fixture = Self(root);
        let workflow = json!({
            "version":1,"name":"PRIVATE_JOB",
            "nodes":[
                {"id":1,"x":0,"y":0,"kind":"csv","key":"in.csv","value":""},
                {"id":2,"x":1,"y":0,"kind":"required","key":"ref","value":""},
                {"id":3,"x":2,"y":0,"kind":"output","key":"out.csv","value":""}
            ],
            "links":[{"from":1,"to":2},{"from":2,"to":3}]
        });
        for dir in ["items", "assets"] {
            let folder = fixture.0.join(dir);
            fs::create_dir(&folder).unwrap();
            fs::write(folder.join("in.csv"), "ref\nPRIVATE_VALUE\n").unwrap();
            fs::write(folder.join("job.json"), workflow.to_string()).unwrap();
        }
        Project {
            version: 1,
            name: "Example".into(),
            workflows: vec!["items/job.json".into(), "assets/job.json".into()],
        }
        .save(&fixture.file())
        .unwrap();
        fixture
    }

    fn file(&self) -> PathBuf {
        self.0.join(MANIFEST)
    }

    fn run(&self, write: bool, resume: bool) -> Result<Vec<WorkflowResult>, String> {
        run_project(
            &self.file(),
            write,
            resume,
            |_, _| {},
            &AtomicBool::new(false),
        )
    }

    fn cli(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_erp-migration-run"))
            .current_dir(&self.0)
            .args(args)
            .output()
            .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn manifest_can_start_empty_and_report_missing_workflows_but_rejects_unsafe_paths() {
    let f = Fixture::new();
    let mut project = Project::load(&f.file()).unwrap();
    project.workflows.clear();
    project.save(&f.file()).unwrap();
    assert_eq!(Project::load(&f.file()).unwrap(), project);
    assert!(f.run(false, false).is_err());
    project.workflows.push("missing.json".into());
    project.save(&f.file()).unwrap();
    assert_eq!(Project::load(&f.file()).unwrap(), project);
    assert!(project.resolve(&f.file(), 0).is_err());
    let mut seen = Vec::new();
    assert!(run_project(
        &f.file(),
        false,
        false,
        |i, _| seen.push(i),
        &AtomicBool::new(false)
    )
    .is_err());
    assert_eq!(seen, [0]);
    let saved = fs::read(f.file()).unwrap();
    for path in [
        "../job.json",
        "./job.json",
        "/job.json",
        "a//b.json",
        "C:/x.json",
        r"a\x.json",
        MANIFEST,
        "out.csv",
    ] {
        project.workflows = vec![path.into()];
        assert!(project.save(&f.file()).is_err());
        assert!(project.resolve(&f.file(), 0).is_err());
    }
    project.workflows = vec!["abc.json".into(); 2];
    assert!(project.save(&f.file()).is_err());
    assert_eq!(fs::read(f.file()).unwrap(), saved);
    let other = f.0.join("other.studio.json");
    fs::write(&other, "unrelated").unwrap();
    project.workflows.clear();
    assert!(project.save(&other).is_err());
    assert_eq!(fs::read_to_string(other).unwrap(), "unrelated");
    let job = f.0.join("items/job.json");
    assert!(load_job(&job).is_ok());
    let mut content = fs::read(&job).unwrap();
    content.resize(1024 * 1024 + 1, b' ');
    fs::write(&job, content).unwrap();
    assert!(load_job(&job).unwrap_err().contains("1 MiB"));
}

#[cfg(unix)]
#[test]
fn manifests_are_private_and_symlinks_are_refused() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let f = Fixture::new();
    let project = Project::load(&f.file()).unwrap();
    assert_eq!(
        fs::metadata(f.file()).unwrap().permissions().mode() & 0o077,
        0
    );
    let alias = f.0.join("alias.studio.json");
    symlink(f.file(), &alias).unwrap();
    assert!(Project::load(&alias).is_err());
    assert!(project.save(&alias).is_err());
    fs::rename(f.0.join("items"), f.0.join("moved")).unwrap();
    symlink("moved", f.0.join("items")).unwrap();
    assert!(project.resolve(&f.file(), 0).is_err());
    assert!(f.run(true, false).is_err());
    assert!(!f.0.join("moved/out.csv").exists());
}

#[test]
fn strict_preview_cancellation_and_export_stop_on_first_bad_workflow() {
    let f = Fixture::new();
    let mut order = Vec::new();
    let results = run_project(
        &f.file(),
        false,
        false,
        |i, _| order.push(i),
        &AtomicBool::new(false),
    )
    .unwrap();
    order.dedup();
    assert_eq!(order, [0, 1]);
    assert_eq!(results[0].stats.written, 1);
    assert!(!f.0.join("items/out.csv").exists());
    assert!(!f.0.join(RECEIPT).exists());
    let cancel = AtomicBool::new(false);
    assert!(run_project(
        &f.file(),
        true,
        false,
        |_, s| if s.read > 0 {
            cancel.store(true, Ordering::Relaxed)
        },
        &cancel
    )
    .is_err());
    assert!(!f.0.join("items/out.csv").exists());
    assert!(!f.0.join(RECEIPT).exists());
    fs::write(f.0.join("assets/in.csv"), "ref\n\"\"\n").unwrap();
    for write in [false, true] {
        let reason = f.run(write, false).unwrap_err();
        assert!(reason.contains("Workflow 2"));
        assert!(!reason.contains("PRIVATE"));
        assert_eq!(f.0.join(RECEIPT).exists(), write);
        assert!(!f.0.join("assets/out.csv").exists());
    }
    assert!(!fs::read_to_string(f.0.join(RECEIPT))
        .unwrap()
        .contains("PRIVATE"));
    assert!(f.run(true, false).is_err());
    assert!(f.run(false, true).is_err());
    fs::write(f.0.join("assets/in.csv"), "ref\nOK\n").unwrap();
    let results = f.run(true, true).unwrap();
    assert!(results[0].skipped);
    assert_eq!(results[0].stats.per_node[&3], 1);
    assert!(!results[1].skipped);
    assert!(f.run(true, true).unwrap().iter().all(|w| w.skipped));
}

#[test]
fn resume_checks_the_receipt_job_sources_and_output_without_overwriting() {
    let f = Fixture::new();
    f.run(true, false).unwrap();
    for name in ["items/in.csv", "items/job.json", "items/out.csv", RECEIPT] {
        let path = f.0.join(name);
        let original = fs::read(&path).unwrap();
        let changed = if name == RECEIPT {
            let mut receipt: Value = serde_json::from_slice(&original).unwrap();
            receipt["receipt"]["per_node"]["3"] = json!(99);
            serde_json::to_vec(&receipt).unwrap()
        } else {
            let mut content = original.clone();
            content.push(b' ');
            content
        };
        fs::write(&path, &changed).unwrap();
        assert!(f.run(true, true).is_err());
        assert_eq!(fs::read(&path).unwrap(), changed);
        fs::remove_file(&path).unwrap();
        assert!(f.run(true, true).is_err());
        fs::write(&path, original).unwrap();
    }
    assert!(f.run(true, true).is_ok());
}

#[test]
fn resume_verifies_company_lookup_files() {
    let f = Fixture::new();
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../examples/studio");
    for name in ["assets.csv", "sites.csv", "lookup.json"] {
        fs::copy(source.join(name), f.0.join(name)).unwrap();
    }
    let mut project = Project::load(&f.file()).unwrap();
    project.workflows = vec!["lookup.json".into()];
    project.save(&f.file()).unwrap();
    f.run(true, false).unwrap();
    assert!(f.run(true, true).unwrap()[0].skipped);
    fs::write(f.0.join("sites.csv"), "company_id,source_id,external_id\n").unwrap();
    assert!(f.run(true, true).is_err());
}

#[test]
fn cli_project_is_dry_by_default_and_single_job_audit_is_redacted() {
    let f = Fixture::new();
    for args in [
        &["--project", MANIFEST, "--resume"][..],
        &["--project", MANIFEST, "--audit"],
        &["items/job.json", "--audit", "--write"],
        &["items/job.json", "--write", "--resume"],
    ] {
        assert_eq!(f.cli(args).status.code(), Some(2));
    }
    let preview = f.cli(&["--project", MANIFEST]);
    assert!(preview.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&preview.stdout).unwrap()["dry_run"],
        true
    );
    assert!(f.cli(&["items/job.json", "--audit"]).status.success());
    fs::write(f.0.join("items/in.csv"), "ref\nPRIVATE_VALUE\n\"\"\n").unwrap();
    let report = f.cli(&["items/job.json", "--audit"]);
    assert_eq!(report.status.code(), Some(1));
    assert!(!String::from_utf8_lossy(&report.stdout).contains("PRIVATE"));
    assert!(report.stderr.is_empty());
    let report: Value = serde_json::from_slice(&report.stdout).unwrap();
    assert_eq!(report["rejected"], 1);
    assert_eq!(report["stats"]["written"], 1);
    assert!(!f.0.join("items/out.csv").exists());
    fs::write(f.0.join("items/in.csv"), "ref\nOK\n").unwrap();
    assert!(f.cli(&["--project", MANIFEST, "--write"]).status.success());
    let resumed = f.cli(&["--project", MANIFEST, "--write", "--resume"]);
    assert!(resumed.status.success());
    let result: Value = serde_json::from_slice(&resumed.stdout).unwrap();
    assert_eq!(result["workflows"][0]["skipped"], true);
}

#[test]
fn workflow_count_is_bounded_before_ui_resolution() {
    let f = Fixture::new();
    let mut project = Project::load(&f.file()).unwrap();
    project.workflows = (0..257).map(|i| format!("flow-{i}.json")).collect();
    assert!(project.save(&f.file()).is_err());
    fs::write(f.file(), serde_json::to_vec(&project).unwrap()).unwrap();
    assert!(Project::load(&f.file()).unwrap_err().contains("256"));
}

#[test]
fn project_and_job_drift_cancel_publication() {
    for name in [MANIFEST, "items/job.json"] {
        let f = Fixture::new();
        let result = run_project(
            &f.file(),
            true,
            false,
            |_, stats| {
                if stats.read > 0 {
                    fs::write(f.0.join(name), "{}").unwrap();
                }
            },
            &AtomicBool::new(false),
        );
        assert!(result.unwrap_err().contains("changed"));
        assert!(!f.0.join("items/out.csv").exists());
        assert!(!f.0.join(RECEIPT).exists());
    }
}

#[test]
fn previously_verified_files_must_remain_stable_between_workflows() {
    for name in ["items/in.csv", "items/job.json", "items/out.csv", RECEIPT] {
        let f = Fixture::new();
        fs::write(f.0.join("assets/in.csv"), "ref\n\"\"\n").unwrap();
        assert!(f.run(true, false).is_err());
        fs::write(f.0.join("assets/in.csv"), "ref\nOK\n").unwrap();
        let result = run_project(
            &f.file(),
            true,
            true,
            |i, _| {
                if i == 1 {
                    fs::write(f.0.join(name), "changed").unwrap();
                }
            },
            &AtomicBool::new(false),
        );
        assert!(result.unwrap_err().contains("completed workflow changed"));
        assert!(!f.0.join("assets/out.csv").exists());
    }
}

#[test]
fn duplicate_outputs_are_rejected_even_in_preview() {
    let f = Fixture::new();
    let mut project = Project::load(&f.file()).unwrap();
    fs::copy(f.0.join("items/job.json"), f.0.join("items/other.json")).unwrap();
    project.workflows[1] = "items/other.json".into();
    project.save(&f.file()).unwrap();
    assert!(f
        .run(false, false)
        .unwrap_err()
        .contains("Duplicate workflow output"));
    assert!(!f.0.join("items/out.csv").exists());
}

#[test]
fn dashboard_checks_only_pair_presence_and_rejects_orphans_and_conflicts() {
    use erp_flow_core::project::has_receipt;
    let f = Fixture::new();
    let base = f.0.join("items");
    let job = load_job(&base.join("job.json")).unwrap();
    let check = || has_receipt(&job, &base);
    assert!(!check().unwrap());
    let csv = base.join("out.csv");
    let receipt = f.0.join(RECEIPT);
    fs::write(&csv, "not verified").unwrap();
    assert!(check().is_err());
    fs::write(&receipt, "not verified").unwrap();
    assert!(check().unwrap());
    assert!(f.run(true, true).is_err());
    fs::remove_file(&csv).unwrap();
    assert!(check().is_err());
    fs::create_dir(&csv).unwrap();
    assert!(check().is_err());
}

#[test]
fn exporting_one_saved_workflow_by_path_survives_reordering_and_full_resume() {
    use erp_flow_core::project::{export_workflow, has_receipt};
    let f = Fixture::new();
    let mut project = Project::load(&f.file()).unwrap();
    let selected = project.resolve(&f.file(), 1).unwrap();
    let job = load_job(&selected).unwrap();
    let cancel = AtomicBool::new(false);
    let export = || export_workflow(&f.file(), &selected, |_| {}, &cancel);
    project.workflows.pop();
    project.save(&f.file()).unwrap();
    assert!(export().is_err());
    project.workflows.insert(0, "assets/job.json".into());
    project.save(&f.file()).unwrap();
    let mut seen = Vec::new();
    let stats = export_workflow(&f.file(), &selected, |s| seen.push(s.read), &cancel).unwrap();
    assert_eq!(seen.first(), Some(&0));
    assert_eq!(seen.last(), Some(&1));
    assert_eq!(stats.written, 1);
    assert!(has_receipt(&job, selected.parent().unwrap()).unwrap());
    assert!(!f.0.join("items/out.csv").exists());
    assert!(export().is_err());
    project.workflows.reverse();
    project.save(&f.file()).unwrap();
    let mut order = Vec::new();
    let results = run_project(&f.file(), true, true, |i, _| order.push(i), &cancel).unwrap();
    order.dedup();
    assert_eq!(order, [0, 1]);
    assert!(!results[0].skipped);
    assert!(results[1].skipped);
    assert_eq!(results[1].stats.per_node, stats.per_node);
}

#[test]
fn selected_workflow_aborts_on_manifest_drift_and_preserves_existing_files() {
    use erp_flow_core::project::export_workflow;
    let f = Fixture::new();
    let mut project = Project::load(&f.file()).unwrap();
    let selected = project.resolve(&f.file(), 1).unwrap();
    let csv = f.0.join("assets/out.csv");
    let receipt = f.0.join("assets/out.csv.receipt.json");
    let attempt = export_workflow(
        &f.file(),
        &selected,
        |s| {
            if s.read > 0 {
                project.workflows.reverse();
                project.save(&f.file()).unwrap();
            }
        },
        &AtomicBool::new(false),
    );
    assert!(attempt.unwrap_err().contains("changed"));
    assert!(!csv.exists());
    assert!(!receipt.exists());
    fs::write(&csv, "existing").unwrap();
    assert!(export_workflow(&f.file(), &selected, |_| {}, &AtomicBool::new(false)).is_err());
    assert_eq!(fs::read_to_string(csv).unwrap(), "existing");
    assert!(!receipt.exists());
    assert!(!f.0.join("items/out.csv").exists());
}
