use erp_flow_core::{input_headers, run, validate, Field, Job, Link, Mapping, Node, Stats};
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

struct Project(PathBuf);

impl Project {
    fn new(input: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "erp-flow-test-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        fs::write(path.join("source.csv"), input).unwrap();
        Self(path)
    }

    fn execute(&self, flow: &Job, dry: bool) -> Result<Stats, String> {
        run(flow, &self.0, dry, |_| {}, &AtomicBool::new(false))
    }

    fn files(&self) -> usize {
        self.0.read_dir().unwrap().count()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

const GOOD: &str = "id;active;label\n1;yes;\"A, B\"\n2;no;\n3;yes;\"long\nname\"\n";

fn pipeline() -> Job {
    let nodes = [
        ("csv", "source.csv", ";"),
        ("filter", "active", "yes"),
        ("rename", "label", "name"),
        ("select", "name, id", ""),
        ("required", "name", ""),
        ("output", "export.csv", ""),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, (kind, key, value))| Node {
        id: i as u32 + 1,
        x: 0.,
        y: 0.,
        kind: kind.into(),
        key: key.into(),
        value: value.into(),
        mapping: None,
    })
    .collect();
    Job {
        name: "synthetic".into(),
        version: 1,
        nodes,
        links: (1..6).map(|from| Link { from, to: from + 1 }).collect(),
    }
}

#[test]
fn unordered_nodes_plan_and_stream_by_link_order() {
    let project = Project::new(GOOD);
    let mut flow = pipeline();
    flow.nodes.reverse();
    flow.links.rotate_left(2);
    assert_eq!(validate(&flow).unwrap(), vec![1, 2, 3, 4, 5, 6]);
    let dry = project.execute(&flow, true).unwrap();
    assert_eq!(project.files(), 1);
    assert_eq!((dry.read, dry.written, dry.filtered), (3, 2, 1));
    assert_eq!(
        dry.per_node.values().copied().collect::<Vec<_>>(),
        [3, 2, 2, 2, 2, 2]
    );
    let actual = project.execute(&flow, false).unwrap();
    assert_eq!(actual.per_node, dry.per_node);
    let output = project.0.join("export.csv");
    assert_eq!(
        fs::read_to_string(&output).unwrap(),
        "name,id\n\"A, B\",1\n\"long\nname\",3\n"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            output.metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    assert!(project.execute(&flow, false).is_err());
    assert_eq!(project.files(), 2);
}

#[test]
fn exporting_a_full_record_and_a_prefix_use_the_same_csv_escaping() {
    for (selection, expected) in [
        (
            "id,active,name",
            "id,active,name\n1,yes,\"A, B\"\n3,yes,\"long\nname\"\n",
        ),
        ("id,active", "id,active\n1,yes\n3,yes\n"),
    ] {
        let project = Project::new(GOOD);
        let mut job = pipeline();
        job.nodes[3].key = selection.into();
        job.nodes[4].key = "id".into();
        project.execute(&job, false).unwrap();
        assert_eq!(
            fs::read_to_string(project.0.join("export.csv")).unwrap(),
            expected
        );
    }
}

#[test]
fn invalid_topologies_and_configuration_never_start() {
    let cases: &[fn(&mut Job)] = &[
        |j| j.version = 2,
        |j| j.nodes[2].id = 2,
        |j| j.links[0].to = 99,
        |j| {
            j.links.remove(2);
        },
        |j| j.links.push(j.links[1].clone()),
        |j| j.links.push(Link { from: 1, to: 3 }),
        |j| j.links[1].to = 1,
        |j| {
            j.links[0].to = 4;
            j.links[2].to = 2;
        },
        |j| j.nodes[1].kind = "csv".into(),
        |j| {
            j.nodes[3].kind = "output".into();
            j.nodes[3].key = "out.csv".into();
        },
        |j| j.nodes[1].kind = "unknown".into(),
        |j| j.nodes[0].value = ";;".into(),
        |j| j.nodes[3].key = "id, id".into(),
        |j| j.nodes[5].key = "export.xlsx".into(),
    ];
    for (n, change) in cases.iter().enumerate() {
        let mut job = pipeline();
        change(&mut job);
        assert!(validate(&job).is_err(), "case {n}");
    }
}

#[test]
fn invalid_input_never_publishes_partial_rows_or_private_values() {
    for text in [
        "",
        "id;active;id\n",
        "id;active;label\n1;yes\n",
        "id;active;label\n1;yes;PII_MARKER\nPII_MARKER;yes;  \n",
    ] {
        let project = Project::new(text);
        for dry in [true, false] {
            let err = project.execute(&pipeline(), dry).unwrap_err();
            assert!(err.starts_with("Node "));
            assert!(!err.contains("PII_MARKER"));
            assert_eq!(project.files(), 1);
        }
    }
    let project = Project::new(GOOD);
    let mut flow = pipeline();
    flow.nodes[4].key = "active".into();
    assert!(project
        .execute(&flow, false)
        .unwrap_err()
        .starts_with("Node 5:"));
    flow.nodes[2].value = "id".into();
    assert!(project
        .execute(&flow, false)
        .unwrap_err()
        .starts_with("Node 3:"));
    assert_eq!(project.files(), 1);
}

#[test]
fn progress_and_cancellation_leave_no_artifacts() {
    let project = Project::new(&format!("id;active;label\n{}", "1;yes;ok\n".repeat(10_001)));
    for stop in [None, Some(0), Some(10_000), Some(10_001)] {
        let mut counts = vec![];
        let cancel = AtomicBool::new(false);
        let result = run(
            &pipeline(),
            &project.0,
            stop.is_none(),
            |s| {
                counts.push(s.read);
                if Some(s.read) == stop {
                    cancel.store(true, Ordering::Relaxed);
                }
            },
            &cancel,
        );
        assert_eq!(counts.first(), Some(&0));
        if let Some(n) = stop {
            assert_eq!(result.unwrap_err(), "Job cancelled");
            assert_eq!(counts.last(), Some(&n));
        } else {
            assert!(counts.contains(&10_000));
            assert_eq!(counts.last(), Some(&10_001));
            assert_eq!(result.unwrap().read, 10_001);
        }
        assert_eq!(project.files(), 1);
    }
}

#[test]
fn concurrent_destination_wins_without_replacement() {
    let project = Project::new(GOOD);
    let dst = project.0.join("export.csv");
    let result = run(
        &pipeline(),
        &project.0,
        false,
        |s| {
            if s.read == 3 {
                fs::write(&dst, "existing").unwrap();
            }
        },
        &AtomicBool::new(false),
    );
    assert!(result.is_err());
    assert_eq!(fs::read_to_string(dst).unwrap(), "existing");
    assert_eq!(project.files(), 2);
}

#[test]
fn paths_are_relative_and_cannot_traverse_parents() {
    for key in [
        "../escape.csv",
        "sub/../escape.csv",
        "/tmp/out.csv",
        "C:\\test.csv",
        "..\\a.csv",
    ] {
        let mut flow = pipeline();
        flow.nodes[5].key = key.into();
        assert!(validate(&flow).is_err());
    }
}

#[cfg(unix)]
#[test]
fn symlinks_cannot_escape_the_project() {
    use std::os::unix::fs::symlink;
    let project = Project::new(GOOD);
    let other = Project::new(GOOD);
    symlink(&other.0, project.0.join("link")).unwrap();
    symlink(other.0.join("missing.csv"), project.0.join("dangling.csv")).unwrap();
    for (index, key) in [
        (0, "link/source.csv"),
        (5, "link/out.csv"),
        (5, "dangling.csv"),
    ] {
        let mut flow = pipeline();
        flow.nodes[index].key = key.into();
        assert!(project.execute(&flow, false).is_err());
        assert!(project.execute(&flow, true).is_err());
    }
    assert_eq!(other.files(), 1);
}

#[test]
fn cli_defaults_to_preview_and_streams_only_public_events() {
    let project = Project::new(GOOD);
    let mut job = pipeline();
    job.name = "PII_MARKER".into();
    fs::write(
        project.0.join("flow.json"),
        serde_json::to_vec(&job).unwrap(),
    )
    .unwrap();
    let invoke = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_erp-migration-run"))
            .current_dir(&project.0)
            .arg("flow.json")
            .args(args)
            .output()
            .unwrap()
    };
    let dry = invoke(&[]);
    assert!(dry.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&dry.stdout).unwrap(),
        json!({"dry_run":true,"read":3,"written":2,"filtered":1})
    );
    assert_eq!(project.files(), 2);
    for (stage, flags) in [
        ("dry-run", vec!["--events"]),
        ("apply", vec!["--events", "--write"]),
    ] {
        let stream = invoke(&flags);
        assert!(stream.status.success());
        let text = String::from_utf8(stream.stdout).unwrap();
        assert!(!text.contains("PII_MARKER"));
        let events: Vec<Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(
            events[0],
            json!({"stage":"start","entity":"other","count":0,"done":false})
        );
        assert_eq!(
            events[1],
            json!({"stage":stage,"entity":"documents","count":0,"done":false})
        );
        assert_eq!(
            events[events.len() - 2],
            json!({"stage":stage,"entity":"documents","count":3,"done":true})
        );
        assert_eq!(
            events.last().unwrap(),
            &json!({"stage":"complete","entity":"other","count":0,"done":true})
        );
    }
    let failed = invoke(&["--write", "--events"]);
    assert_eq!(failed.status.code(), Some(1));
    assert!(!String::from_utf8_lossy(&failed.stderr).contains("PII_MARKER"));
    let lines = String::from_utf8(failed.stdout).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(lines.lines().last().unwrap()).unwrap(),
        json!({"stage":"failed","entity":"other","count":0,"done":true})
    );
    assert_eq!(invoke(&["--bad-flag"]).status.code(), Some(2));
}

#[test]
fn disconnected_progress_pipe_does_not_abort_export() {
    let project = Project::new(GOOD);
    fs::write(
        project.0.join("job.json"),
        serde_json::to_vec(&pipeline()).unwrap(),
    )
    .unwrap();
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let status = Command::new(env!("CARGO_BIN_EXE_erp-migration-run"))
        .current_dir(&project.0)
        .args(["job.json", "--events", "--write"])
        .stdout(writer)
        .status()
        .unwrap();
    assert!(status.success());
    assert!(project.0.join("export.csv").is_file());
}

fn mapped() -> Job {
    let mut job = pipeline();
    let module = &mut job.nodes[4];
    module.kind = "module".into();
    module.key = "custom.directory".into();
    module.mapping = Some(Mapping {
        module: "custom_directory".into(),
        fields: vec![
            Field {
                source: "id".into(),
                target: "external_id".into(),
                required: true,
                ..Field::default()
            },
            Field {
                source: "name".into(),
                target: "title".into(),
                transform: "trim".into(),
                required: true,
                ..Field::default()
            },
            Field {
                target: "enabled".into(),
                transform: "boolean".into(),
                fallback: "YES".into(),
                ..Field::default()
            },
        ],
    });
    job
}

#[test]
fn headers_are_safe_to_load_before_the_graph_is_complete() {
    let project = Project::new(GOOD);
    let mut job = mapped();
    job.links.clear();
    assert_eq!(
        input_headers(&job, &project.0).unwrap(),
        ["id", "active", "label"]
    );
    job.nodes.push(job.nodes[0].clone());
    assert!(input_headers(&job, &project.0).is_err());
    job.nodes.pop();
    job.nodes[0].key = "../source.csv".into();
    assert!(input_headers(&job, &project.0).is_err());
    let duplicate = Project::new("id;id\n");
    assert!(input_headers(&mapped(), &duplicate.0).is_err());
    assert_eq!(project.files(), 1);
}

#[test]
fn custom_mapping_uses_selected_renamed_columns_and_reuses_config() {
    let project = Project::new("id;active;label\n1;yes;  A  \n2;no;\n3;yes;\n");
    let mut job = mapped();
    let fields = &mut job.nodes[4].mapping.as_mut().unwrap().fields;
    fields[1].fallback = "  new  ".into();
    let saved = serde_json::to_vec(&job).unwrap();
    let restored: Job = serde_json::from_slice(&saved).unwrap();
    let dry = project.execute(&restored, true).unwrap();
    assert_eq!((dry.read, dry.written, dry.filtered), (3, 2, 1));
    assert_eq!(project.files(), 1);
    let stats = project.execute(&restored, false).unwrap();
    assert_eq!(dry.per_node, stats.per_node);
    assert_eq!(stats.per_node[&5], 2);
    assert_eq!(
        fs::read_to_string(project.0.join("export.csv")).unwrap(),
        "external_id,title,enabled\n1,A,true\n3,new,true\n"
    );
}

#[test]
fn typed_fields_preserve_precision_and_check_calendar_dates() {
    for (transform, source, expected) in [
        ("copy", "  004  ", "  004  "),
        ("trim", "  004  ", "004"),
        ("upper", "  book  ", "BOOK"),
        ("upper", "Straße", "STRASSE"),
        ("lower", "ΟΣ", "ος"),
        ("lower", "NAME", "name"),
        ("integer", "-002", "-2"),
        ("integer", "-9223372036854775808", "-9223372036854775808"),
        (
            "decimal",
            "-98765432101234567890.000100",
            "-98765432101234567890.000100",
        ),
        ("boolean", "No", "false"),
        ("date", "2000-02-29", "2000-02-29"),
    ] {
        let project = Project::new(&format!("id;active;label\n1;yes;{source}\n"));
        let mut job = mapped();
        let field = &mut job.nodes[4].mapping.as_mut().unwrap().fields[1];
        field.transform = transform.into();
        project.execute(&job, false).unwrap();
        assert_eq!(
            fs::read_to_string(project.0.join("export.csv")).unwrap(),
            format!("external_id,title,enabled\n1,{expected},true\n")
        );
    }
}

#[test]
fn bad_module_rows_fail_identically_in_preview_and_export() {
    for (transform, good, bad) in [
        ("copy", "OK", "  "),
        ("integer", "2", "9.5"),
        ("integer", "0", "9223372036854775808"),
        ("decimal", "2.1", "1e6"),
        ("decimal", "2.1", "1,50"),
        ("boolean", "true", "PII_MARKER"),
        ("date", "2024-02-29", "1900-02-29"),
        ("date", "2024-02-29", "2023-02-29"),
        ("date", "2024-04-30", "2024-04-31"),
        ("date", "2024-01-31", "2024-1-31"),
    ] {
        let project = Project::new(&format!("id;active;label\n1;yes;{good}\n2;yes;{bad}\n"));
        let mut job = mapped();
        job.nodes[4].mapping.as_mut().unwrap().fields[1].transform = transform.into();
        let dry_error = project.execute(&job, true).unwrap_err();
        assert!(dry_error.starts_with("Node 5: mapping field 2"));
        assert!(dry_error.ends_with("record 2"));
        assert!(!dry_error.contains("PII_MARKER"));
        assert_eq!(project.execute(&job, false).unwrap_err(), dry_error);
        assert_eq!(project.files(), 1);
    }
}

#[test]
fn malformed_module_configurations_are_not_executed() {
    let project = Project::new(GOOD);
    let cases: &[fn(&mut Node)] = &[
        |n| n.key = "x..field".into(),
        |n| n.value = "ignored".into(),
        |n| n.mapping = None,
        |n| n.mapping.as_mut().unwrap().module = "9".into(),
        |n| n.mapping.as_mut().unwrap().fields.clear(),
        |n| n.mapping.as_mut().unwrap().fields[0].target = "title".into(),
        |n| n.mapping.as_mut().unwrap().fields[0].target = "x/name".into(),
        |n| n.mapping.as_mut().unwrap().fields[0].transform.clear(),
        |n| n.mapping.as_mut().unwrap().fields[1].source.clear(),
        |n| n.mapping.as_mut().unwrap().fields[2].fallback = "wrong".into(),
    ];
    for change in cases {
        let mut job = mapped();
        change(&mut job.nodes[4]);
        assert!(validate(&job).is_err());
    }
    let mut job = mapped();
    job.nodes[4].mapping.as_mut().unwrap().fields[0].source = "active".into();
    assert!(project
        .execute(&job, false)
        .unwrap_err()
        .contains("source column"));
    let mut job = mapped();
    job.links[2].to = 5;
    job.links[3] = Link { from: 5, to: 4 };
    job.links[4].from = 4;
    assert!(validate(&job).unwrap_err().contains("directly before"));
    let mut value = serde_json::to_value(mapped()).unwrap();
    value["nodes"][4]["mapping"]["fields"][0]["typo"] = json!(true);
    assert!(serde_json::from_value::<Job>(value).is_err());
    assert_eq!(project.files(), 1);
}
