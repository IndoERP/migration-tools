use super::*;
use tempfile::{TempDir, tempdir};

fn project() -> (TempDir, Project) {
    let dir = tempdir().unwrap();
    let path = dir.path().join("job.json");
    let spec = json!({
        "version":1,"name":"private project",
        "nodes":[
            {"id":2,"x":1,"y":0,"kind":"module","key":"x_fleet.vehicle","value":"",
                "mapping":{"module":"x_fleet","fields":[
                    {"target":"weight","source":"private_header","transform":"decimal","required":true},
                    {"target":"category","fallback":"private default"}]}},
            {"id":1,"x":0,"y":0,"kind":"csv","key":"private.csv","value":""},
            {"id":3,"x":2,"y":0,"kind":"output","key":"private-out.csv","value":""}
        ],
        "links":[{"from":1,"to":2},{"from":2,"to":3}]
    });
    fs::write(&path, spec.to_string()).unwrap();
    fs::write(dir.path().join("private.csv"), "private_header\n1.200\n").unwrap();
    (dir, Project::open(&path).unwrap())
}

fn exchange(project: &Project, requests: &[Value]) -> Vec<Value> {
    let mut out = Vec::new();
    let input = requests
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    session(project, input.as_bytes(), &mut out).unwrap();
    let wire = String::from_utf8(out).unwrap();
    assert!(!wire.contains("private"));
    wire.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn call(tool: &str) -> Value {
    json!({"id":9,"jsonrpc":"2.0","method":"tools/call",
        "params":{"name":tool,"arguments":{},"_meta":{(VERSION):MODERN,(CAPABILITIES):{}}}})
}

#[test]
fn legacy_initialization_negotiates_and_does_not_answer_notifications() {
    let (_dir, p) = project();
    for (request, reply) in [("unknown", LEGACY[0]), (LEGACY[1], LEGACY[1])] {
        let results = exchange(
            &p,
            &[
                json!({"id":1,"jsonrpc":"2.0","method":"initialize","params":{"protocolVersion":request}}),
                json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
                json!({"id":"two","jsonrpc":"2.0","method":"tools/list"}),
                json!({"id":3,"jsonrpc":"2.0","method":"tools/call","params":{"name":"studio_validate"}}),
            ],
        );
        assert_eq!(results.len(), 3);
        assert_eq!(results[0]["result"]["protocolVersion"], reply);
        assert_eq!(results[1]["id"], "two");
        let listed = results[1]["result"]["tools"].as_array().unwrap();
        assert_eq!(listed.len(), 3);
        assert!(
            listed
                .iter()
                .all(|tool| tool["annotations"]["readOnlyHint"] == true
                    && tool["inputSchema"]["additionalProperties"] == false)
        );
        assert_eq!(results[2]["result"]["structuredContent"]["accepted"], 1);
        assert!(results[2]["result"].get("resultType").is_none());
    }
    assert!(!p.workflows[0].root.join("private-out.csv").exists());
}

#[test]
fn stateless_discovery_checks_per_request_metadata_and_rejects_overrides() {
    let (_dir, p) = project();
    let mut start = call("studio_validate");
    start["method"] = json!("server/discover");
    start["params"] = json!({"_meta":{(VERSION):MODERN,(CAPABILITIES):{}}});
    let mut bad = start.clone();
    bad["params"]["_meta"][VERSION] = json!("next");
    let mut missing = start.clone();
    missing["params"]["_meta"]
        .as_object_mut()
        .unwrap()
        .remove(CAPABILITIES);
    let mut custom = call("studio_audit");
    custom["params"]["arguments"] = json!({"path":"private","write":true});
    let results = exchange(
        &p,
        &[
            start,
            bad,
            missing,
            custom,
            call("private"),
            json!({"id":1,"jsonrpc":"2.0","method":"tools/list"}),
        ],
    );
    assert_eq!(results[0]["result"]["resultType"], "complete");
    assert_eq!(results[0]["result"]["supportedVersions"][0], MODERN);
    assert_eq!(results[1]["error"]["code"], -32022);
    assert!(results[2..].iter().all(|r| r["error"]["code"] == -32602));
}

#[test]
fn pinned_job_describes_custom_targets_in_flow_order_without_opening_source() {
    let (_dir, p) = project();
    fs::remove_file(p.workflows[0].root.join("private.csv")).unwrap();
    fs::write(p.workflows[0].root.join("job.json"), "{}").unwrap();
    let replies = exchange(&p, &[call("studio_describe")]);
    let result = &replies[0]["result"];
    let data = &result["structuredContent"];
    assert_eq!(result["content"][0]["text"], data.to_string());
    assert_eq!(data["steps"][0]["kind"], "csv");
    assert_eq!(data["steps"][1]["target"]["model"], "x_fleet.vehicle");
    assert_eq!(data["steps"][1]["target"]["fields"][1]["hasDefault"], true);
    assert_eq!(
        exchange(&p, &[call("studio_validate")])[0]["result"]["isError"],
        true
    );
}

#[test]
fn audit_limits_diagnostics_and_reads_current_data_while_validation_fails_closed() {
    let (_dir, p) = project();
    fs::write(
        p.workflows[0].root.join("private.csv"),
        format!("private_header\n0.725\n{}", "private-value\n".repeat(101)),
    )
    .unwrap();
    let replies = exchange(&p, &[call("studio_audit")]);
    let report = &replies[0]["result"]["structuredContent"];
    assert_eq!(report["accepted"], 1);
    assert_eq!(report["rejected"], 101);
    assert_eq!(report["valid"], false);
    assert_eq!(report["samples"].as_array().unwrap().len(), 20);
    assert_eq!(report["samples"][0]["row"], 2);
    assert_eq!(report["samples"][0]["node"], 2);
    assert_eq!(
        exchange(&p, &[call("studio_validate")])[0]["result"]["isError"],
        true
    );
    assert!(!p.workflows[0].root.join("private-out.csv").exists());
}

#[test]
fn cancellation_drops_matching_reply_and_releases_the_request_id() {
    let (_dir, p) = project();
    let (tx, rx) = sync_channel(1);
    let mut channel = Channel {
        writer: Vec::new(),
        pending: vec![],
    };
    let mut state = false;
    channel
        .receive(&p, call("studio_audit"), &mut state, &tx)
        .unwrap();
    let cancel =
        json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":9}});
    channel.receive(&p, cancel, &mut state, &tx).unwrap();
    let job = rx.recv().unwrap();
    assert!(job.cancel.load(Ordering::Relaxed));
    let channel = Mutex::new(channel);
    execute(&p, job, &channel).unwrap();
    let state = channel.into_inner().unwrap();
    assert!(state.pending.is_empty() && state.writer.is_empty());
}

#[test]
fn oversized_and_invalid_frames_do_not_desynchronize_the_stream() {
    let (_dir, p) = project();
    let mut out = Vec::new();
    let input = format!(
        "{}\n{{\n{{\"id\":0,\"method\":\"ping\",\"jsonrpc\":\"2.0\"}}\n",
        "z".repeat(MAX_FRAME as usize + 20)
    );
    session(&p, input.as_bytes(), &mut out).unwrap();
    let results = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(results.len(), 3);
    assert_eq!(results[0]["error"]["code"], -32600);
    assert_eq!(results[1]["error"]["code"], -32700);
    assert_eq!(results[2]["result"], json!({}));
}

#[test]
fn refuses_oversized_or_invalid_job_files() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("job.json");
    fs::File::create(&path)
        .unwrap()
        .set_len(MAX_JOB + 1)
        .unwrap();
    assert!(Project::open(&path).is_err());
    fs::write(&path, "{}").unwrap();
    assert!(Project::open(&path).is_err());
}

#[cfg(unix)]
#[test]
fn refuses_links_to_jobs_or_to_their_input() {
    let (_dir, p) = project();
    std::os::unix::fs::symlink("job.json", p.workflows[0].root.join("linked.json")).unwrap();
    assert!(Project::open(&p.workflows[0].root.join("linked.json")).is_err());
    fs::remove_file(p.workflows[0].root.join("private.csv")).unwrap();
    std::os::unix::fs::symlink("job.json", p.workflows[0].root.join("private.csv")).unwrap();
    assert_eq!(
        exchange(&p, &[call("studio_audit")])[0]["result"]["isError"],
        true
    );
}

fn manifest(root: &Path, files: &[&str]) -> PathBuf {
    let path = root.join("private.studio.json");
    fs::write(
        &path,
        json!({"name":"private project","version":1,"workflows":files}).to_string(),
    )
    .unwrap();
    path
}

fn scan(tool: &str, index: usize) -> Value {
    let mut request = call(tool);
    request["params"]["arguments"] = json!({"workflow":index});
    request
}

#[test]
fn project_preserves_order_and_roots_and_pins_every_job() {
    let (dir, _) = project();
    let root = dir.path();
    let nested = root.join("private");
    fs::create_dir(&nested).unwrap();
    let job = fs::read_to_string(root.join("job.json")).unwrap();
    fs::write(
        nested.join("inner.json"),
        job.replace("x_fleet.vehicle", "x_fleet.asset"),
    )
    .unwrap();
    fs::write(
        nested.join("private.csv"),
        "private_header\n42\nprivate-value\n",
    )
    .unwrap();
    let path = manifest(root, &["private/inner.json", "job.json"]);
    let p = Project::open(&path).unwrap();
    fs::write(path, "{}").unwrap();
    fs::write(nested.join("inner.json"), "{}").unwrap();
    let description = exchange(&p, &[call("studio_describe")]);
    let flows = &description[0]["result"]["structuredContent"]["workflows"];
    assert_eq!(flows[0]["workflow"], 1);
    assert_eq!(flows[0]["steps"][1]["target"]["model"], "x_fleet.asset");
    assert_eq!(flows[1]["workflow"], 2);
    assert_eq!(flows[1]["steps"][1]["target"]["model"], "x_fleet.vehicle");
    let report = exchange(&p, &[scan("studio_audit", 1)]);
    let report = &report[0]["result"]["structuredContent"];
    assert_eq!(report["workflow"], 1);
    assert_eq!(report["rejected"], 1);
    let report = exchange(&p, &[scan("studio_validate", 2)]);
    let report = &report[0]["result"]["structuredContent"];
    assert_eq!(report["workflow"], 2);
    assert_eq!(report["accepted"], 1);
    assert!(!root.join("private-out.csv").exists());
    assert!(!nested.join("private-out.csv").exists());
}

#[test]
fn even_one_workflow_requires_an_explicit_project_ordinal_and_no_other_arguments() {
    let (dir, single) = project();
    let p = Project::open(&manifest(dir.path(), &["job.json"])).unwrap();
    let mut list = call("studio_validate");
    list["method"] = json!("tools/list");
    let result = exchange(&p, &[list]);
    let entries = &result[0]["result"]["tools"];
    assert_eq!(entries[0]["inputSchema"]["properties"], json!({}));
    for i in [1, 2] {
        assert_eq!(entries[i]["inputSchema"]["required"], json!(["workflow"]));
        assert_eq!(
            entries[i]["inputSchema"]["properties"]["workflow"]["maximum"],
            1
        );
    }
    for args in [
        json!({}),
        json!({"workflow":0}),
        json!({"workflow":2}),
        json!({"workflow":-1}),
        json!({"workflow":"1"}),
        json!({"workflow":1.5}),
        json!({"workflow":1,"file":"private"}),
    ] {
        let mut req = call("studio_validate");
        req["params"]["arguments"] = args;
        assert_eq!(exchange(&p, &[req])[0]["error"]["code"], -32602);
    }
    assert_eq!(
        exchange(&p, &[scan("studio_describe", 1)])[0]["error"]["code"],
        -32602
    );
    assert_eq!(
        exchange(&single, &[scan("studio_validate", 1)])[0]["error"]["code"],
        -32602
    );
}

#[test]
fn checkpoint_requires_an_operator_pin_and_accepts_no_client_selectors() {
    let (dir, single) = project();
    let file = dir.path().join("private.sqlite");
    let mut p = Project::open(&manifest(dir.path(), &["job.json"])).unwrap();
    for source in [&single, &p] {
        assert_eq!(
            exchange(source, &[call(CHECKPOINT)])[0]["error"]["code"],
            -32602
        );
    }
    for invalid in [Path::new("private.sqlite"), dir.path(), &file] {
        assert!(p.pin_checkpoint(invalid).is_err());
    }
    assert!(!file.exists());
    fs::write(&file, "private malformed checkpoint").unwrap();
    p.pin_checkpoint(&file).unwrap();
    let mut list = call(CHECKPOINT);
    list["method"] = json!("tools/list");
    let result = exchange(&p, &[list]);
    let entry = &result[0]["result"]["tools"][3];
    assert_eq!(entry["name"], CHECKPOINT);
    assert_eq!(entry["inputSchema"]["properties"], json!({}));
    assert_eq!(entry["annotations"]["readOnlyHint"], true);
    for args in [
        json!({"workflow":1}),
        json!({"path":"private.sqlite"}),
        json!(null),
    ] {
        let mut req = call(CHECKPOINT);
        req["params"]["arguments"] = args;
        assert_eq!(exchange(&p, &[req])[0]["error"]["code"], -32602);
    }
    let reply = exchange(&p, &[call(CHECKPOINT)]);
    assert_eq!(reply[0]["result"]["isError"], true);
    assert!(reply[0]["result"].get("structuredContent").is_none());
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "private malformed checkpoint"
    );
    fs::remove_file(&file).unwrap();
    assert_eq!(
        exchange(&p, &[call(CHECKPOINT)])[0]["result"]["isError"],
        true
    );
    assert!(!file.exists());
}

#[cfg(unix)]
#[test]
fn checkpoint_refuses_symlinks_at_startup_and_redirected_directories_during_scans() {
    use std::os::unix::fs::symlink;
    let (dir, mut p) = project();
    let folder = dir.path().join("checkpoints");
    let moved = dir.path().join("other");
    fs::create_dir(&folder).unwrap();
    let file = folder.join("private.sqlite");
    fs::write(&file, "private").unwrap();
    let link = dir.path().join("linked.sqlite");
    symlink(&file, &link).unwrap();
    assert!(p.pin_checkpoint(&link).is_err());
    p.pin_checkpoint(&file).unwrap();
    fs::rename(&folder, &moved).unwrap();
    symlink(&moved, &folder).unwrap();
    assert_eq!(
        p.inspect_checkpoint(&AtomicBool::new(false)).unwrap_err(),
        "Checkpoint path changed"
    );
}

#[test]
fn project_refuses_empty_escaping_oversized_and_excessive_workflows() {
    let (dir, _) = project();
    let root = dir.path();
    for files in [
        vec![],
        vec!["../private.json"],
        vec!["job.json", "job.json"],
    ] {
        assert!(Project::open(&manifest(root, &files)).is_err());
    }
    let names: Vec<_> = (0..=MAX_WORKFLOWS)
        .map(|n| format!("private{n}.json"))
        .collect();
    let files: Vec<&str> = names.iter().map(String::as_str).collect();
    assert!(
        Project::open(&manifest(root, &files))
            .err()
            .unwrap()
            .contains("128 workflows")
    );
    for filename in &files[..5] {
        let path = root.join(filename);
        let mut job = fs::read(root.join("job.json")).unwrap();
        job.resize(1024 * 1024, b' ');
        fs::write(path, job).unwrap();
    }
    assert!(Project::open(&manifest(root, &files[..5])).is_err());
}

#[cfg(unix)]
#[test]
fn project_refuses_redirected_subdirectories_before_and_after_launch() {
    let (dir, _) = project();
    let root = dir.path();
    let sub = root.join("private");
    fs::create_dir(&sub).unwrap();
    fs::copy(root.join("job.json"), sub.join("job.json")).unwrap();
    let path = manifest(root, &["private/job.json"]);
    let p = Project::open(&path).unwrap();
    fs::rename(&sub, root.join("old")).unwrap();
    std::os::unix::fs::symlink(root, &sub).unwrap();
    assert!(Project::open(&path).is_err());
    assert_eq!(
        exchange(&p, &[scan("studio_audit", 1)])[0]["result"]["isError"],
        true
    );
}
