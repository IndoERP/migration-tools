use erp_flow_core::{audit, run, Job, MAX_REJECTION_SAMPLES};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

struct Fixture {
    root: PathBuf,
    job: Job,
}

impl Fixture {
    fn new(input: &str) -> Self {
        static ID: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "erp-flow-audit-{}-{}",
            std::process::id(),
            ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        fs::write(root.join("source.csv"), input).unwrap();
        let job = serde_json::from_str(
            r#"{
          "version":1, "name":"PRIVATE_JOB",
          "nodes":[
            {"id":8,"x":0,"y":0,"kind":"csv","key":"source.csv","value":""},
            {"id":4,"x":1,"y":0,"kind":"filter","key":"active","value":"yes"},
            {"id":3,"x":2,"y":0,"kind":"required","key":"ref","value":""},
            {"id":6,"x":3,"y":0,"kind":"module","key":"x_item.site","value":"",
             "mapping":{"module":"x_item","fields":[
               {"source":"ref","target":"external_id","required":true},
               {"source":"amount","target":"x_amount","transform":"decimal","required":true}
             ]}},
            {"id":1,"x":4,"y":0,"kind":"output","key":"export.csv","value":""}
          ],
          "links":[{"from":8,"to":4},{"from":4,"to":3},{"from":3,"to":6},{"from":6,"to":1}]
        }"#,
        )
        .unwrap();
        Self { root, job }
    }

    fn assert_input_only(&self) {
        assert_eq!(self.root.read_dir().unwrap().count(), 1);
        assert!(self.root.join("source.csv").is_file());
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

#[test]
fn audit_counts_rejected_records_once_and_never_exposes_values() {
    let source = Fixture::new(
        "active,ref,amount\nyes,\"PRIVATE\nVALUE\",1.02\nno,,bad\nyes,,bad\nyes,B,PRIVATE\nyes,C,\nyes,D,5.00\n",
    );
    let cancel = AtomicBool::new(false);
    let report = audit(&source.job, &source.root, |_| {}, &cancel).unwrap();
    let s = &report.stats;
    assert_eq!(
        (s.read, s.filtered, s.written, report.rejected),
        (6, 1, 2, 3)
    );
    assert_eq!([8, 4, 3, 6, 1].map(|id| s.per_node[&id]), [6, 5, 4, 2, 2]);
    assert_eq!(
        report
            .samples
            .iter()
            .map(|s| (s.row, s.node, s.reason.as_str()))
            .collect::<Vec<_>>(),
        [
            (3, 3, "required field is blank"),
            (4, 6, "mapping field 2: invalid decimal"),
            (5, 6, "mapping field 2: required value is blank")
        ]
    );
    assert!(!serde_json::to_string(&report).unwrap().contains("PRIVATE"));
    for dry in [true, false] {
        let error = run(&source.job, &source.root, dry, |_| {}, &cancel).unwrap_err();
        assert!(error.contains("Node 3: required field is blank"));
    }
    source.assert_input_only();
}

#[test]
fn many_rejections_use_bounded_samples_and_consistent_progress() {
    let source = Fixture::new(&format!(
        "active,ref,amount\n{}yes,A,5\n",
        "yes,B,wrong\n".repeat(100_000)
    ));
    let mut final_read = 0;
    let report = audit(
        &source.job,
        &source.root,
        |s| {
            assert!(s.read >= final_read);
            final_read = s.read;
            assert_eq!(s.per_node[&8], s.read);
            assert_eq!(s.per_node[&3], s.read);
            assert_eq!(s.per_node[&6], s.written);
            assert_eq!(s.per_node[&1], s.written);
        },
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(
        (final_read, report.rejected, report.stats.written),
        (100_001, 100_000, 1)
    );
    assert_eq!(report.samples.len(), MAX_REJECTION_SAMPLES);
    assert_eq!(
        report.samples.last().unwrap().row,
        MAX_REJECTION_SAMPLES as u64
    );
    source.assert_input_only();
}

#[test]
fn structural_errors_are_fatal_even_after_rejections() {
    for input in [
        "active,ref,amount\nyes,A,wrong\nyes,B\n",
        "active,ref,changed\nyes,A,1\n",
    ] {
        let source = Fixture::new(input);
        assert!(audit(&source.job, &source.root, |_| {}, &AtomicBool::new(false)).is_err());
        source.assert_input_only();
    }
}

#[test]
fn cancellation_does_not_return_a_partial_report() {
    let source = Fixture::new("active,ref,amount\nyes,A,wrong\n");
    let cancel = AtomicBool::new(false);
    let report = audit(
        &source.job,
        &source.root,
        |s| {
            if s.read > 0 {
                cancel.store(true, Ordering::Relaxed);
            }
        },
        &cancel,
    );
    assert_eq!(report.unwrap_err(), "Job cancelled");
    source.assert_input_only();
}

#[test]
fn mutation_at_final_progress_invalidates_audit_validation_and_publication() {
    for mode in ["audit", "validate", "write"] {
        let source = Fixture::new("active,ref,amount\nyes,A,1\n");
        let cancel = AtomicBool::new(false);
        let edit = |s: &erp_flow_core::Stats| {
            if s.read == 1 {
                fs::write(source.root.join("source.csv"), "active,ref,amount\n").unwrap();
            }
        };
        let reason = if mode == "audit" {
            audit(&source.job, &source.root, edit, &cancel).unwrap_err()
        } else {
            run(&source.job, &source.root, mode == "validate", edit, &cancel).unwrap_err()
        };
        assert!(reason.contains("input changed"));
        source.assert_input_only();
    }
}

#[cfg(unix)]
#[test]
fn replacing_input_with_equal_size_and_timestamp_prevents_publication() {
    let source = Fixture::new("active,ref,amount\nyes,A,1\n");
    let path = source.root.join("source.csv");
    let original_time = fs::metadata(&path).unwrap().modified().unwrap();
    let result = run(
        &source.job,
        &source.root,
        false,
        |s| {
            if s.read == 1 {
                let replacement = source.root.join("replacement.csv");
                fs::write(&replacement, "active,ref,amount\nyes,A,2\n").unwrap();
                fs::File::options()
                    .write(true)
                    .open(&replacement)
                    .unwrap()
                    .set_modified(original_time)
                    .unwrap();
                fs::rename(replacement, &path).unwrap();
            }
        },
        &AtomicBool::new(false),
    );
    assert!(result.unwrap_err().contains("input changed"));
    source.assert_input_only();
}

#[test]
fn invalid_quoting_and_encoding_are_fatal_and_redacted() {
    for suffix in [
        "yes,A,\"1",
        "yes,A,\"1\"2\n",
        "yes,A,B\"C\n",
        "yes,A,\"PRIVATE\r\nyes,B,1\r\n",
    ] {
        let source = Fixture::new(&format!("active,ref,amount\n{suffix}"));
        let cancel = AtomicBool::new(false);
        let reason = audit(&source.job, &source.root, |_| {}, &cancel).unwrap_err();
        assert!(reason.contains("CSV quoting"));
        assert!(!reason.contains("PRIVATE"));
        assert_eq!(
            run(&source.job, &source.root, false, |_| {}, &cancel).unwrap_err(),
            reason
        );
        source.assert_input_only();
    }
    let source = Fixture::new("");
    fs::write(
        source.root.join("source.csv"),
        b"active,ref,amount\nyes,\xff,1\n",
    )
    .unwrap();
    assert!(audit(&source.job, &source.root, |_| {}, &AtomicBool::new(false)).is_err());
}

#[test]
fn bom_and_multiline_escaped_quotes_round_trip_across_read_buffers() {
    let prefix = "\u{feff}\"active\";ref;amount\r\nyes;\"";
    let long = "a".repeat(32767 - prefix.len());
    let source = Fixture::new(&format!("{prefix}{long}\"\"X\r\nZ\";1.23\r\nyes;β;4"));
    let mut job = source.job.clone();
    job.nodes[0].value = ";".into();
    let cancel = AtomicBool::new(false);
    assert_eq!(
        audit(&job, &source.root, |_| {}, &cancel)
            .unwrap()
            .stats
            .written,
        2
    );
    run(&job, &source.root, false, |_| {}, &cancel).unwrap();
    let mut csv = csv::Reader::from_path(source.root.join("export.csv")).unwrap();
    let mut rows = csv.records();
    assert_eq!(&rows.next().unwrap().unwrap()[0], format!("{long}\"X\r\nZ"));
    assert_eq!(&rows.next().unwrap().unwrap()[0], "β");
}

#[test]
fn giant_records_are_bounded_even_inside_quotes() {
    for text in [
        ",".repeat(65_536),
        format!("yes,\"{}\",1", "x".repeat(16 * 1024 * 1024)),
    ] {
        let source = Fixture::new(&format!("active,ref,amount\n{text}\n"));
        let reason = audit(&source.job, &source.root, |_| {}, &AtomicBool::new(false)).unwrap_err();
        assert!(reason.contains("exceeds"));
        source.assert_input_only();
    }
}
