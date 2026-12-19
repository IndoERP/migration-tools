//! Aggregate, read-only operator reports. A project file cannot enable live access.
use super::*;
use serde::Deserialize;
use std::collections::BTreeMap;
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
pub(super) const ONLINE: [(&str, &str); 5] = [
    ("files", "Files"),
    ("tickets", "Tickets"),
    ("approvals", "Approvals"),
    ("ledger", "Ledger"),
    ("qa", "Reconciliation QA"),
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
    #[serde(default)]
    pub reasons: BTreeMap<String, u64>,
    pub readiness: Option<BTreeMap<String, u64>>,
    pub candidates: Option<u64>,
    pub attribution: Option<Attribution>,
    #[serde(default)]
    pub evidence: BTreeMap<String, u64>,
}

// Counts may overlap. They describe the records behind a discrepancy and
// must never be deducted from exceptions or treated as delivery clearance.
pub(super) type EvidenceGroup = (&'static str, &'static [(&'static str, &'static str)]);
const STATEMENTS: EvidenceGroup = (
    "Migration statements · separate from posted books",
    &[
        ("statement_checks", "Comparisons"),
        ("statement_matches", "Matched after adjustments"),
        ("statement_components", "Document effects"),
        ("statement_exports", "Private reports verified against QA"),
    ],
);
pub(super) fn evidence_groups(domain: &str) -> &'static [EvidenceGroup] {
    match domain {
        "qa" => &[STATEMENTS],
        "approvals" => &[(
            "Employee records",
            &[
                ("employees", "Employees affected"),
                ("active_contracts", "Active source contracts"),
                ("prior_departures", "Contracts after departure"),
                ("unmapped_accounts", "Unmapped accounts"),
                ("unmapped_contacts", "Unmapped contacts"),
                ("independent_managers", "Independent managers found"),
            ],
        )],
        "ledger" => &[
            STATEMENTS,
            (
                "Payroll",
                &[
                    ("replacement_slips", "Slips on replacement"),
                    ("changed_line_sets", "Slips with line changes"),
                    ("previous_visible", "Prior entries visible"),
                    ("reversals_visible", "Reversals visible"),
                    ("attachments_visible", "Attachments visible"),
                    ("approval_entries_visible", "Approvals visible"),
                    ("signed_links_visible", "Signed links visible"),
                ],
            ),
            (
                "Bank and expenses",
                &[
                    ("bank_revisions", "Bank revisions"),
                    ("open_bank_lines", "Open bank lines"),
                    ("allocations", "Active destination allocations"),
                    ("groups", "Full reconciliation groups"),
                    ("removed_allocations", "Removed destination allocations"),
                    ("open_expense_bills", "Open source bills"),
                    ("efa_paid_bills", "Paid destination bills"),
                    ("reopened_pairs", "Reopened bill and expense pairs"),
                    ("source_matches", "Source settlements"),
                ],
            ),
            (
                "Purchases",
                &[
                    ("unseen_bills", "Bills outside source visibility"),
                    ("returned_orders", "Orders returned to RFQ"),
                    ("protected_bills", "Destination resets blocked"),
                ],
            ),
        ],
        _ => &[],
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Attribution {
    pub components: u64,
    pub gross_only: u64,
    pub net: u64,
    pub unexplained_accounts: u64,
    pub unexplained_partner_accounts: u64,
}

// Only render fixed, domain-specific labels. The operator must never supply
// free text, document references or employee identities in a reason key.
pub(super) fn reason_label(domain: &str, key: &str) -> Option<&'static str> {
    Some(match (domain, key) {
        ("approvals", "self_review") => "Self-approval",
        ("approvals", "employee_unmapped") => "Unmapped employee",
        ("approvals", "employee_inactive") => "Inactive employee",
        ("approvals", "employee_unavailable") => "Employee unavailable",
        ("approvals", "owner_without_user") => "No requester account",
        ("approvals", "owner_identity") => "Requester identity",
        ("approvals", "owner_access") => "Requester access",
        ("approvals", "reviewer_identity") => "Reviewer identity",
        ("approvals", "reviewer_access") => "Reviewer access",
        ("approvals", "reviewer_mismatch") => "Reviewer mismatch",
        ("approvals", "manager_mismatch") => "Manager mismatch",
        ("ledger", "profit_loss") => "Profit and loss",
        ("ledger", "balance_sheet") => "Balance sheet",
        ("ledger", "trial_balance") => "Trial balance",
        ("ledger", "partner_ledger") => "Partner ledger",
        ("qa", "ledger") => "Ledger comparisons",
        ("qa", "approvals") => "Approval assignments",
        _ => return None,
    })
}

pub(super) fn readiness_label(key: &str) -> Option<&'static str> {
    Some(match key {
        "owner_without_user" => "No requester account",
        "owner_identity" => "Source account ineligible",
        "owner_access" => "Destination account ineligible",
        _ => return None,
    })
}

impl Counts {
    pub(super) fn summary(&self) -> Result<String, String> {
        match (self.domain.as_str(), self.exceptions) {
            ("qa", 0) => {
                Ok("Reconciliation matched. This diagnostic does not authorize delivery.".into())
            }
            ("qa", _) => Err(
                "Reconciliation QA did not pass. Review the differences before delivery.".into(),
            ),
            ("mail", _) => Ok("Mail checkpoint verified locally. No messages sent.".into()),
            ("approvals", 0) if self.readiness.as_ref().is_some_and(|r| !r.is_empty()) => {
                Ok("Reviewer assignments match. Check requester access separately.".into())
            }
            (_, 0) => Ok("Read-back complete. No destination changes.".into()),
            _ => Ok("Differences found. No destination changes.".into()),
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Progress {
    done: u64,
    total: u64,
}

fn parse(name: &str, bytes: &[u8]) -> Result<Counts, String> {
    let r: Counts = serde_json::from_slice(bytes).map_err(|_| FAIL)?;
    if STATEMENTS
        .1
        .iter()
        .any(|(k, _)| r.evidence.contains_key(*k))
    {
        let [
            Some(&checks),
            Some(&matches),
            Some(&components),
            Some(&exports),
        ] = [
            "statement_checks",
            "statement_matches",
            "statement_components",
            "statement_exports",
        ]
        .map(|key| r.evidence.get(key))
        else {
            return Err(FAIL.into());
        };
        if checks == 0
            || checks > r.processed
            || matches > checks
            || components == 0
            || exports > 1
            || (exports == 1 && (matches != checks || name != "ledger"))
            || (name == "ledger" && (checks != r.processed || r.exceptions == 0))
            || (name == "qa" && !r.reasons.contains_key("ledger"))
        {
            return Err(FAIL.into());
        }
    }
    if r.evidence.keys().any(|key| {
        !evidence_groups(name)
            .iter()
            .any(|(_, fields)| fields.iter().any(|(k, _)| key == k))
    }) {
        return Err(FAIL.into());
    }
    match (&r.readiness, r.candidates) {
        (None, None) => {}
        (Some(readiness), Some(candidates)) if name == "approvals" => {
            let held = readiness.iter().try_fold(0u64, |sum, (key, &n)| {
                readiness_label(key)?;
                (n > 0).then_some(())?;
                sum.checked_add(n)
            });
            if held.is_none_or(|n| n > r.processed)
                || candidates > readiness.get("owner_without_user").copied().unwrap_or(0)
                || candidates > r.reasons.get("manager_mismatch").copied().unwrap_or(0)
            {
                return Err(FAIL.into());
            }
        }
        _ => return Err(FAIL.into()),
    }
    if r.attribution.as_ref().is_some_and(|a| {
        name != "ledger"
            || r.exceptions == 0
            || a.components == 0
            || a.gross_only.checked_add(a.net) != Some(a.components)
    }) {
        return Err(FAIL.into());
    }
    if !r.reasons.is_empty() {
        let total = r.reasons.iter().try_fold(0u64, |sum, (key, &n)| {
            reason_label(name, key)?;
            (n > 0).then_some(())?;
            sum.checked_add(n)
        });
        if total != Some(r.exceptions) {
            return Err(FAIL.into());
        }
    }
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
            "approvals".into(),
            "ledger".into(),
            "qa".into()
        ]));
        assert!(!supported(&["qa".into()]));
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
    fn read_only_qa_requires_complete_progress_and_zero_exceptions_to_match() {
        let meter = Live::default();
        let matched = data("qa");
        let progress = json!({"done":4,"total":4});
        let read = |result| {
            let input = format!("{progress}\n{result}\n");
            stream("qa", input.as_bytes(), &meter)
        };
        assert!(read(matched.clone()).unwrap().summary().is_ok());
        let flags = json!({
            "domain":"qa","processed":4,"exceptions":3,"status":"differences",
            "reasons":{"ledger":1,"approvals":2}
        });
        let result = read(flags).unwrap();
        assert!(result.summary().is_err());
        assert_eq!(result.reasons["approvals"], 2);
        let input = format!("{matched}\n");
        assert!(stream("qa", input.as_bytes(), &meter).is_err());
    }
    #[test]
    fn statement_export_cannot_clear_destination_differences() {
        let mut report = json!({"domain":"qa","processed":12,"exceptions":2,"status":"differences",
            "reasons":{"ledger":2}, "evidence":{"statement_checks":8,"statement_matches":8,
            "statement_components":5,"statement_exports":0}});
        let check = |v: &serde_json::Value| parse("qa", v.to_string().as_bytes());
        assert!(check(&report).unwrap().summary().is_err());
        report["evidence"]["statement_exports"] = json!(1);
        assert!(check(&report).is_err());
        report["domain"] = json!("ledger");
        report["processed"] = json!(8);
        report["reasons"] = json!({"trial_balance":2});
        let live = |v: &serde_json::Value| parse("ledger", v.to_string().as_bytes());
        assert_eq!(live(&report).unwrap().exceptions, 2);
        for invalid in [json!(7), json!(9), json!(null)] {
            report["evidence"]["statement_matches"] = invalid;
            assert!(live(&report).is_err());
        }
    }
    #[test]
    fn attribution_explains_activity_without_resolving_comparisons() {
        let mut report = json!({"domain":"ledger","status":"differences","processed":8,"exceptions":2,
            "attribution":{"components":5,"gross_only":4,"net":1,"unexplained_accounts":0,
                "unexplained_partner_accounts":0}});
        let parse_ledger = |v: &serde_json::Value| parse("ledger", v.to_string().as_bytes());
        assert_eq!(parse_ledger(&report).unwrap().exceptions, 2);
        report["attribution"]["text"] = json!("not allowed");
        assert!(parse_ledger(&report).is_err());
        report["attribution"]
            .as_object_mut()
            .unwrap()
            .remove("text");
        report["attribution"]["net"] = json!(u64::MAX);
        assert!(parse_ledger(&report).is_err());
        report["attribution"]["net"] = json!(2);
        assert!(parse_ledger(&report).is_err());
        report["attribution"]["net"] = json!(1);
        report["domain"] = json!("approvals");
        assert!(parse("approvals", report.to_string().as_bytes()).is_err());
    }

    #[test]
    fn bank_allocations_are_ledger_evidence_only() {
        let mut report = json!({"domain":"ledger","status":"differences","processed":8,"exceptions":1,
            "evidence":{"allocations":3,"groups":2,"removed_allocations":0}});
        let counts = parse("ledger", report.to_string().as_bytes()).unwrap();
        assert_eq!(counts.exceptions, 1);
        assert_eq!(counts.evidence["allocations"], 3);
        assert_eq!(counts.evidence["groups"], 2);
        assert_eq!(counts.evidence["removed_allocations"], 0);
        report["domain"] = json!("approvals");
        assert!(parse("approvals", report.to_string().as_bytes()).is_err());
        report["domain"] = json!("ledger");
        report["evidence"]["groups"] = json!("private");
        assert!(parse("ledger", report.to_string().as_bytes()).is_err());
    }

    #[test]
    fn restrict_evidence_to_numeric_domain_fields_without_changing_totals() {
        let mut report = json!({"domain":"ledger","status":"differences","processed":4,"exceptions":1,
            "evidence":{"reopened_pairs":12,"unseen_bills":1,"approval_entries_visible":0}});
        let check = |v: &serde_json::Value| parse("ledger", v.to_string().as_bytes());
        let counts = check(&report).unwrap();
        assert_eq!(counts.exceptions, 1);
        assert_eq!(counts.evidence["approval_entries_visible"], 0);
        for invalid in [
            json!({"unseen_bills":"private"}),
            json!({"unseen_bills":-1}),
            json!({"reference":1}),
            json!({"employees":1}),
        ] {
            report["evidence"] = invalid;
            assert!(check(&report).is_err());
        }
        report["domain"] = json!("approvals");
        assert!(parse("approvals", report.to_string().as_bytes()).is_ok());
    }

    #[test]
    fn reviewer_differences_do_not_double_count_requester_readiness() {
        let report = json!({"domain":"approvals","processed":4,"exceptions":2,"status":"differences",
            "reasons":{"manager_mismatch":1,"self_review":1},
            "readiness":{"owner_without_user":2,"owner_access":1},"candidates":1});
        let check = |v: &serde_json::Value| parse("approvals", v.to_string().as_bytes());
        let parsed = check(&report).unwrap();
        assert_eq!(parsed.exceptions, 2);
        assert_eq!(parsed.candidates, Some(1));
        let mut matched = data("approvals");
        matched["readiness"] = json!({"owner_identity":1});
        matched["candidates"] = json!(0);
        assert!(
            check(&matched)
                .unwrap()
                .summary()
                .unwrap()
                .contains("requester")
        );
        for bad in [
            json!({"unknown":1}),
            json!({"owner_identity":0}),
            json!({"owner_without_user":1,"owner_access":u64::MAX}),
            json!({"owner_without_user":5}),
            json!({"owner_without_user":"2"}),
            json!({"owner_identity":1}),
            json!({"self_review":2}),
            json!(null),
        ] {
            let mut invalid = report.clone();
            invalid["readiness"] = bad;
            assert!(check(&invalid).is_err());
        }
        for n in [json!(2), json!(-1), json!(null)] {
            let mut invalid = report.clone();
            invalid["candidates"] = n;
            assert!(check(&invalid).is_err());
        }
        matched["domain"] = json!("ledger");
        assert!(parse("ledger", matched.to_string().as_bytes()).is_err());
    }

    #[test]
    fn only_bounded_domain_reasons_can_be_displayed() {
        let mut report = data("ledger");
        report["reasons"] = json!({"profit_loss":1});
        let parsed = parse("ledger", report.to_string().as_bytes()).unwrap();
        assert_eq!(parsed.reasons["profit_loss"], 1);
        assert_eq!(
            reason_label("ledger", "profit_loss"),
            Some("Profit and loss")
        );
        for invalid in [
            json!({"balance_sheet":2}),
            json!({"profit_loss":1,"trial_balance":0}),
            json!({"trial_balance":u64::MAX,"partner_ledger":2}),
            json!({"owner_identity":1}),
            json!({"unexpected":1}),
            json!({"balance_sheet":"1"}),
        ] {
            report["reasons"] = invalid;
            assert!(parse("ledger", report.to_string().as_bytes()).is_err());
        }
        report["domain"] = json!("approvals");
        report["reasons"] = json!({"self_review":1});
        assert!(parse("approvals", report.to_string().as_bytes()).is_ok());
        report["domain"] = json!("qa");
        assert!(parse("qa", report.to_string().as_bytes()).is_err());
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
