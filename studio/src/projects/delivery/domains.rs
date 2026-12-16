//! Aggregate, read-only operator reports. A project file cannot enable live access.
use super::*;
use serde::Deserialize;
use std::io::BufRead;

pub(super) const CHECKS: [(&str, &str); 7] = [
    ("payroll", "Payroll"),
    ("ledger", "Journals"),
    ("stock", "Stock"),
    ("mail", "Mail"),
    ("recovery", "Recovery"),
    ("approvals", "Approvals"),
    ("marketing", "Marketing"),
];
pub(super) const ONLINE: [(&str, &str); 3] = [
    ("files", "Files"),
    ("tickets", "Tickets"),
    ("approvals", "Approvals"),
];
pub(super) fn valid_online(keys: &[String]) -> bool {
    keys.len() <= ONLINE.len()
        && keys
            .iter()
            .enumerate()
            .all(|(i, k)| ONLINE.iter().any(|(key, _)| key == k) && !keys[..i].contains(k))
}
const FAIL: &str = "Incomplete business check. Inspect the operator checkpoint.";
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Counts {
    pub domain: String,
    status: String,
    pub processed: u64,
    pub exceptions: u64,
    pub inbox: Option<u64>,
    pub outbox: Option<u64>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Progress {
    done: u64,
    total: u64,
}

fn parse(name: &str, bytes: &[u8]) -> Result<Counts, String> {
    let r: Counts = serde_json::from_slice(bytes).map_err(|_| FAIL)?;
    let mail = match (r.inbox, r.outbox) {
        (Some(a), Some(b)) => {
            name == "mail" && a.checked_add(b).is_some_and(|sum| sum <= r.processed)
        }
        (None, None) => name != "mail",
        _ => false,
    };
    if r.domain != name
        || r.processed == 0
        || r.exceptions > r.processed
        || r.status
            != if r.exceptions == 0 {
                "verified"
            } else {
                "differences"
            }
        || !mail
    {
        return Err(FAIL.into());
    }
    Ok(r)
}

pub(super) fn stream(
    domain: &str,
    mut reader: impl BufRead,
    live: &Live,
) -> Result<Counts, String> {
    use std::io::Read;
    let mut line = Vec::new();
    let mut last = None;
    let mut result = None;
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
        if result.is_some() || line.len() > 4096 || !line.ends_with(b"\n") {
            return Err(FAIL.into());
        }
        if let Ok(Progress { done, total }) = serde_json::from_slice(&line) {
            if total == 0 || done > total || last.is_some_and(|(a, b)| a >= done || b != total) {
                return Err(FAIL.into());
            }
            last = Some((done, total));
            lock(live).record_progress = last;
        } else {
            let r = parse(domain, &line)?;
            if last != Some((r.processed, r.processed)) {
                return Err(FAIL.into());
            }
            result = Some(r);
        }
    }
    result.ok_or_else(|| FAIL.into())
}

pub(super) fn supported(keys: &[String]) -> bool {
    keys.len() <= CHECKS.len()
        && keys
            .iter()
            .enumerate()
            .all(|(i, k)| CHECKS.iter().any(|(key, _)| key == k) && !keys[..i].contains(k))
}

pub(super) fn offline(
    keys: &[String],
    live: &Live,
    stop: &AtomicBool,
    mut call: impl FnMut(&str) -> Result<Vec<u8>, String>,
) -> Result<String, String> {
    let mut flagged = 0;
    if keys.is_empty() || !supported(keys) {
        return Err(FAIL.into());
    }
    for (key, label) in CHECKS {
        if !keys.iter().any(|s| s == key) {
            continue;
        }
        if stop.load(Ordering::Relaxed) {
            return Err("Review stopped.".into());
        }
        lock(live).checking_domain = Some(label);
        let result = call(&format!("domain-{key}"));
        if stop.load(Ordering::Relaxed) {
            return Err("Review stopped.".into());
        }
        let result = result
            .and_then(|data| parse(key, &data))
            .map_err(|_| format!("{label} check stopped. Inspect the archived evidence."))?;
        flagged += usize::from(result.exceptions > 0);
        let mut m = lock(live);
        m.domains.push(result);
        m.checking_domain = None;
    }
    Ok(format!(
        "{} archive checks   ·   {flagged} with differences",
        keys.len()
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Recovery {
    status: String,
    files_planned: u64,
    files_completed: u64,
    files_remaining: u64,
    tickets_planned: u64,
    tickets_completed: u64,
    tickets_remaining: u64,
    tickets_started: u64,
}
pub(super) fn recovery(bytes: &[u8]) -> Result<String, String> {
    let p: Recovery = serde_json::from_slice(bytes).map_err(|_| FAIL)?;
    if p.status != "paused"
        || p.files_completed.checked_add(p.files_remaining) != Some(p.files_planned)
        || p.tickets_completed.checked_add(p.tickets_remaining) != Some(p.tickets_planned)
        || p.tickets_started > p.tickets_remaining
    {
        return Err(FAIL.into());
    }
    Ok(format!(
        "Paused   ·   Files {}/{}   ·   Tickets {}/{}   ·   {} files and {} tickets remaining ({} started)   ·   No transfers",
        num(p.files_completed),
        num(p.files_planned),
        num(p.tickets_completed),
        num(p.tickets_planned),
        num(p.files_remaining),
        num(p.tickets_remaining),
        num(p.tickets_started)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn data(key: &str) -> serde_json::Value {
        if key == "mail" {
            return json!({"domain":"mail","processed":8,"exceptions":0,"status":"verified","inbox":2,"outbox":5});
        }
        if key == "ledger" {
            return json!({"domain":"ledger","processed":4,"exceptions":1,"status":"differences"});
        }
        json!({"domain":key,"processed":4,"exceptions":0,"status":"verified"})
    }
    #[test]
    fn archive_review_never_requests_capture_and_preserves_differences() {
        let live = Live::default();
        let mut seen = Vec::new();
        let keys = CHECKS.map(|(k, _)| k.to_owned());
        let result = offline(&keys, &live, &AtomicBool::new(false), |cmd| {
            let key = cmd.strip_prefix("domain-").unwrap();
            seen.push(key.to_owned());
            Ok(data(key).to_string().into_bytes())
        })
        .unwrap();
        assert_eq!(seen, keys);
        assert!(result.contains("1 with differences"));
        assert_eq!(lock(&live).domains[1].exceptions, 1);
        assert!(offline(&keys, &live, &AtomicBool::new(true), |_| panic!("stopped")).is_err());
    }
    #[test]
    fn only_registered_archive_operations_are_allowed() {
        assert!(!supported(&["mail-capture".into()]));
        assert!(!supported(&["mail".into(), "mail".into()]));
        let live = Live::default();
        offline(&["stock".into()], &live, &AtomicBool::new(false), |cmd| {
            assert_eq!(cmd, "domain-stock");
            Ok(data("stock").to_string().into_bytes())
        })
        .unwrap();
        assert_eq!(lock(&live).domains.len(), 1);
    }
    #[test]
    fn recovery_never_offers_to_replay_a_partial_or_invalid_packet() {
        let mut p = json!({"status":"paused","files_planned":5,"files_completed":4,"files_remaining":1,"tickets_planned":3,"tickets_completed":1,"tickets_remaining":2,"tickets_started":1});
        assert!(
            recovery(p.to_string().as_bytes())
                .unwrap()
                .contains("No transfers")
        );
        p["tickets_started"] = json!(3);
        assert!(recovery(p.to_string().as_bytes()).is_err());
        p["tickets_started"] = json!(0);
        p["files_remaining"] = json!(0);
        assert!(recovery(p.to_string().as_bytes()).is_err());
    }
    #[test]
    fn destination_checks_never_accept_writes_or_mismatched_counts() {
        assert!(valid_online(&[
            "files".into(),
            "tickets".into(),
            "approvals".into()
        ]));
        assert!(!valid_online(&["apply".into()]));
        assert!(!valid_online(&["payroll".into()]));
        assert!(!valid_online(&["files".into(), "files".into()]));
        let seq = format!("{}\n{}\n", json!({"done":4,"total":4}), data("tickets"));
        let live = Live::default();
        assert_eq!(
            stream("tickets", seq.as_bytes(), &live).unwrap().processed,
            4
        );
        assert!(stream("files", seq.as_bytes(), &live).is_err());
        assert!(
            stream(
                "tickets",
                seq.replace(r#""processed":4"#, r#""processed":3"#)
                    .as_bytes(),
                &live
            )
            .is_err()
        );
    }
    #[test]
    fn incomplete_or_misdirected_summaries_are_not_shown() {
        let mut bad = data("mail");
        bad["inbox"] = json!(4);
        assert!(parse("mail", bad.to_string().as_bytes()).is_err());
        assert!(parse("mail", data("stock").to_string().as_bytes()).is_err());
        let mut wrong = data("ledger");
        wrong["status"] = json!("verified");
        assert!(parse("ledger", wrong.to_string().as_bytes()).is_err());
        let live = Live::default();
        let head = "{\"done\":8,\"total\":8}\n";
        let ok = format!("{head}{}\n", data("mail"));
        assert_eq!(stream("mail", ok.as_bytes(), &live).unwrap().inbox, Some(2));
        for s in [
            format!("{head}{ok}"),
            format!("{ok}{head}"),
            format!("{}\n", data("mail")),
            ok.replace("\"done\":8", "\"done\":7"),
        ] {
            assert!(stream("mail", s.as_bytes(), &live).is_err());
        }
    }
}
