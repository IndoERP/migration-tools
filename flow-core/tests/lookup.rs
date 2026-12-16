use erp_flow_core::{audit, run, validate, Job, Link, Node, Stats};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

struct Project(PathBuf);

impl Project {
    fn new() -> (Self, Job) {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "erp-lookup-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        let demo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../examples/studio");
        for name in ["assets.csv", "sites.csv"] {
            fs::copy(demo.join(name), path.join(name)).unwrap();
        }
        let job = serde_json::from_slice(&fs::read(demo.join("lookup.json")).unwrap()).unwrap();
        (Self(path), job)
    }

    fn export(&self, job: &Job) -> Result<Stats, String> {
        run(job, &self.0, false, |_| {}, &AtomicBool::new(false))
    }

    fn output(&self) -> String {
        fs::read_to_string(self.0.join("assets-ready.csv")).unwrap()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn same_source_id_resolves_to_each_company_in_the_example() {
    let (project, job) = Project::new();
    let stats = project.export(&job).unwrap();
    assert_eq!((stats.read, stats.written), (2, 2));
    assert_eq!(
        project.output(),
        "external_id,site_ref,company_id\nUNIT-01,x_example.north_site,NORTH\nUNIT-02,x_example.south_site,SOUTH\n"
    );
}

#[test]
fn chained_lookups_transform_only_their_columns() {
    let (project, mut job) = Project::new();
    fs::write(
        project.0.join("codes.csv"),
        "company_id,source_id,external_id\nNORTH,UNIT-01,app.first\nSOUTH,UNIT-02,app.second\n",
    )
    .unwrap();
    job.nodes.push(Node {
        id: 5,
        key: "asset_code".into(),
        value: "codes.csv".into(),
        ..job.nodes[1].clone()
    });
    job.links[1].to = 5;
    job.links.push(Link { from: 5, to: 3 });
    project.export(&job).unwrap();
    assert_eq!(
        project.output(),
        "external_id,site_ref,company_id\napp.first,x_example.north_site,NORTH\napp.second,x_example.south_site,SOUTH\n"
    );
}

#[test]
fn missing_or_inexact_matches_are_redacted_and_never_fall_back() {
    let (project, job) = Project::new();
    fs::write(
        project.0.join("assets.csv"),
        "company_id,asset_code,site_key\nNORTH,1,007\nPRIVATE,2,007\nNORTH,3,7\n,4,007\nSOUTH,5,\nSOUTH,6,007\n",
    ).unwrap();
    let report = audit(&job, &project.0, |_| {}, &AtomicBool::new(false)).unwrap();
    assert_eq!(
        (report.stats.read, report.stats.written, report.rejected),
        (6, 2, 4)
    );
    assert_eq!(report.samples[0].row, 2);
    assert_eq!(report.samples[0].node, 2);
    assert!(!format!("{report:?}").contains("PRIVATE"));
    let error = project.export(&job).unwrap_err();
    assert!(error.contains("missing company-scoped reference"));
    assert!(!error.contains("PRIVATE"));
    assert_eq!(fs::read_dir(&project.0).unwrap().count(), 2);
}

#[test]
fn invalid_reference_tables_fail_before_rows_are_published() {
    let (project, job) = Project::new();
    let path = project.0.join("sites.csv");
    for csv in [
        "wrong,source_id,external_id\nNORTH,1,x.site\n",
        "company_id,source_id,external_id\n",
        "company_id,source_id,external_id\nNORTH,007,x.a\nNORTH,007,x.b\n",
        "company_id,source_id,external_id\nNORTH,007,123\n",
        "company_id,source_id,external_id\nNORTH,007,123.456\n",
        "company_id,source_id,external_id\nSOUTH,007,x.b\nNORTH,007,\"x.a",
        "company_id,source_id,external_id\nNORTH,007,\n",
        "company_id,source_id,external_id\nNORTH,007,x.a,extra\n",
        "company_id,source_id,external_id\nNORTH, 007,x.a\n",
    ] {
        fs::write(&path, csv).unwrap();
        assert!(audit(&job, &project.0, |_| {}, &AtomicBool::new(false)).is_err());
        assert!(project.export(&job).is_err());
    }
    fs::File::create(&path)
        .unwrap()
        .set_len(16 * 1024 * 1024 + 1)
        .unwrap();
    assert!(project.export(&job).unwrap_err().contains("16 MiB"));
    assert!(!project.0.join("assets-ready.csv").exists());
}

#[test]
fn lookup_entry_and_table_limits_are_enforced() {
    use std::fmt::Write;
    let (project, mut job) = Project::new();
    let mut csv = String::from("company_id,source_id,external_id\n");
    for index in 0..=100_000 {
        writeln!(csv, "NORTH,{index},x.code_{index}").unwrap();
    }
    fs::write(project.0.join("sites.csv"), csv).unwrap();
    assert!(project.export(&job).unwrap_err().contains("100000 entries"));
    for id in 5..=12 {
        job.nodes.push(Node {
            id,
            ..job.nodes[1].clone()
        });
        let next = job.links.iter_mut().find(|l| l.to == 3).unwrap();
        next.to = id;
        job.links.push(Link { from: id, to: 3 });
    }
    assert!(validate(&job).unwrap_err().contains("eight lookup"));
}

#[test]
fn lookup_cannot_replace_or_substitute_the_company_column() {
    let (project, mut job) = Project::new();
    job.nodes[1].key = "company_id".into();
    assert!(validate(&job).is_err());
    job.nodes[1].key = "site_key".into();
    fs::write(
        project.0.join("assets.csv"),
        "alias,asset_code,site_key\nNORTH,1,007\n",
    )
    .unwrap();
    job.nodes.push(Node {
        id: 5,
        kind: "rename".into(),
        key: "alias".into(),
        value: "company_id".into(),
        ..job.nodes[1].clone()
    });
    job.links[0].to = 5;
    job.links.push(Link { from: 5, to: 2 });
    assert!(project
        .export(&job)
        .unwrap_err()
        .contains("original company_id"));
}

#[test]
fn lookup_cannot_be_the_output_or_escape_the_project() {
    let (_project, mut job) = Project::new();
    for name in [
        "../sites.csv",
        "/sites.csv",
        "dir\\sites.csv",
        "sites.sql",
        "",
        "assets-ready.csv",
    ] {
        job.nodes[1].value = name.into();
        assert!(validate(&job).is_err());
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(_project.0.join("sites.csv"), _project.0.join("link.csv"))
            .unwrap();
        job.nodes[1].value = "link.csv".into();
        assert!(_project
            .export(&job)
            .unwrap_err()
            .contains("symbolic links"));
    }
}

#[test]
fn changed_lookup_blocks_publication_and_removes_temporary_output() {
    let (project, job) = Project::new();
    let result = run(
        &job,
        &project.0,
        false,
        |stats| {
            if stats.read > 0 {
                fs::write(project.0.join("sites.csv"), "").unwrap();
            }
        },
        &AtomicBool::new(false),
    );
    assert!(result.unwrap_err().contains("lookup changed"));
    assert_eq!(fs::read_dir(&project.0).unwrap().count(), 2);
}
