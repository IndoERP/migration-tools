//! Offline checks on saved financial reports, ledger periods and analytic
//! projections. Return counts without record identities or amounts.
mod adoption;
mod analytic;
pub mod analytic_audit;
mod balances;
pub mod bank_history;
pub mod hr;
mod input;
pub mod issued_installments;
pub mod issued_tax;
pub mod legacy_units;
pub mod original_allocations;
pub mod payment_history;
pub mod payroll_audit;
mod periods;
pub mod private_counterparties;
pub mod purchase_bill_origins;
mod quote_identity;
pub mod recognition;
pub mod service_history;
mod stock_dates;
mod stock_plan;
pub use input::parse;
use serde::Deserialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

type Checked<T> = Result<T, &'static str>;
const SCOPE: &str = "Check report identity, company scope, dates and expansion settings.";
const STATE: &str = "Unexpected report error, hidden lines or changed layout.";
const ROW: &str = "Missing, malformed or duplicate report row.";
const SUMMARY: &str = "Incomplete summary or changed row structure, currency, scale or amount.";
const MONEY: &str = "Check partner monetary columns, currency, scale and exact decimal range.";
const PARENT: &str = "Partner detail is missing its group.";
const PAGE: &str = "Missing, repeated or inconsistent partner page.";
const ITEM: &str = "Invalid or repeated partner journal item.";
const TOTAL: &str = "Partner details do not reconcile to the group.";

fn text<'a>(v: &'a Value, key: &str) -> Checked<&'a str> {
    v[key].as_str().filter(|s| !s.is_empty()).ok_or(ROW)
}

fn lines(response: &Value) -> Checked<&[Value]> {
    response["lines"].as_array().map(Vec::as_slice).ok_or(ROW)
}

fn clean(response: &Value) -> Checked<()> {
    let empty = |v: &Value| match v {
        Value::Null | Value::Bool(false) => true,
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
        Value::Number(n) => n.as_u64() == Some(0),
        _ => false,
    };
    if !empty(&response["error"]) || !empty(&response["hidden_lines"]) {
        return Err(STATE);
    }
    Ok(())
}

fn options(data: &Value) -> Checked<()> {
    let request = data["request"].as_object().ok_or(SCOPE)?;
    if data["request"]["unfold_all"] != false
        || ["report", "companies", "date"]
            .iter()
            .any(|key| !request.contains_key(*key))
    {
        return Err(SCOPE);
    }
    for (key, unfold) in [("summary", false), ("expanded", true)] {
        let result = &data[key];
        clean(result)?;
        if result.get("hidden_lines").is_none() || result["options"]["unfold_all"] != unfold {
            return Err(STATE);
        }
        for (field, value) in request {
            if field != "unfold_all" && result["options"].get(field) != Some(value) {
                return Err(SCOPE);
            }
        }
    }
    for key in ["columns", "column_groups", "comparison", "search"] {
        let before = data["summary"]["options"].get(key).ok_or(STATE)?;
        if data["expanded"]["options"].get(key) != Some(before) {
            return Err(STATE);
        }
    }
    Ok(())
}

// Compare only monetary cells, but retain the positions of all other cells.
// Avoid cloning large descriptions or retaining a second report tree.
fn cells(row: &Value) -> Checked<&[Value]> {
    if row.get("parent").is_none() {
        return Err(ROW);
    }
    let cells = row["cells"].as_array().ok_or(ROW)?;
    for c in cells {
        if text(c, "kind")? == "monetary"
            && ["currency", "scale", "value"]
                .iter()
                .any(|k| c.get(*k).is_none())
        {
            return Err(ROW);
        }
    }
    Ok(cells)
}

fn expansion(data: &Value) -> Checked<(usize, usize, usize)> {
    options(data)?;
    let summary = lines(&data["summary"])?;
    let expanded = lines(&data["expanded"])?;
    let mut originals = HashMap::with_capacity(summary.len());
    for row in summary {
        let id = text(row, "id")?;
        if text(row, "kind")? == "more" {
            return Err(SUMMARY);
        }
        let fields = cells(row)?;
        if originals.insert(id, (row, fields)).is_some() {
            return Err(ROW);
        }
    }
    let mut seen = HashSet::with_capacity(expanded.len());
    let mut markers = 0;
    for row in expanded {
        let id = text(row, "id")?;
        if !seen.insert(id) {
            return Err(ROW);
        }
        let kind = text(row, "kind")?;
        if kind == "more" {
            markers += 1;
            continue;
        }
        let fields = cells(row)?;
        if let Some((original, before)) = originals.remove(id) {
            if row["kind"] != original["kind"]
                || row["parent"] != original["parent"]
                || before.len() != fields.len()
            {
                return Err(SUMMARY);
            }
            for (a, b) in before.iter().zip(fields) {
                if (a["kind"] == "monetary" || b["kind"] == "monetary")
                    && ["kind", "currency", "scale", "value"]
                        .iter()
                        .any(|key| a[*key] != b[*key])
                {
                    return Err(SUMMARY);
                }
            }
        } else if kind == "group" && row["parent"].is_null() {
            return Err("Unexpected top-level group in expanded report.");
        }
    }
    if !originals.is_empty() {
        return Err(SUMMARY);
    }
    Ok((summary.len(), expanded.len() - markers, markers))
}

// Compute integer minor units directly from the decimal spelling. Extra
// fractional digits are legal only when they are all zero. Never round.
pub(crate) fn units(raw: &Value, scale: i32) -> Checked<i128> {
    let raw = match raw {
        Value::String(s) => s.as_str(),
        Value::Number(n) => n.as_str(),
        _ => return Err(MONEY),
    };
    if raw.len() > 128 {
        return Err(MONEY);
    }
    let (s, exp) = match raw.split_once(['e', 'E']) {
        Some((s, e)) => (s, e.parse::<i32>().map_err(|_| MONEY)?),
        None => (raw, 0),
    };
    let unsigned = s.strip_prefix(['-', '+']).unwrap_or(s);
    let (whole, frac) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    if whole.is_empty() && frac.is_empty() {
        return Err(MONEY);
    }
    let digits = whole.len() + frac.len();
    let places = exp
        .checked_add(scale)
        .and_then(|n| n.checked_sub(frac.len() as i32))
        .ok_or(MONEY)?;
    let keep = digits.saturating_sub(places.min(0).unsigned_abs() as usize);
    let mut n = 0_i128;
    for (i, digit) in whole.bytes().chain(frac.bytes()).enumerate() {
        if !digit.is_ascii_digit() {
            return Err(MONEY);
        }
        if i >= keep {
            if digit != b'0' {
                return Err(MONEY);
            }
            continue;
        }
        n = n
            .checked_mul(10)
            .and_then(|n| n.checked_add((digit - b'0') as i128))
            .ok_or(MONEY)?;
    }
    if places > 0 && n != 0 {
        n = n
            .checked_mul(10_i128.checked_pow(places as u32).ok_or(MONEY)?)
            .ok_or(MONEY)?;
    }
    Ok(if s.starts_with('-') { -n } else { n })
}

struct Currency<'a> {
    id: &'a Value,
    scale: i32,
    columns: [usize; 3],
}

impl<'a> Currency<'a> {
    fn from_group(group: &'a Value, columns: [usize; 3]) -> Checked<Self> {
        let first = &group["cells"][columns[0]];
        let scale = first["scale"].as_u64().filter(|s| *s <= 38).ok_or(MONEY)? as i32;
        let id = &first["currency"];
        if id.as_u64().unwrap_or_default() == 0 && id.as_str().is_none_or(str::is_empty) {
            return Err(MONEY);
        }
        Ok(Self { id, scale, columns })
    }
    fn read(&self, row: &Value) -> Checked<[i128; 3]> {
        let mut result = [0; 3];
        for (v, index) in result.iter_mut().zip(self.columns) {
            let c = &row["cells"][index];
            if c["kind"] != "monetary" || &c["currency"] != self.id || c["scale"] != self.scale {
                return Err(MONEY);
            }
            *v = units(&c["value"], self.scale)?;
        }
        Ok(result)
    }
}

fn positive(v: &Value) -> Checked<usize> {
    v.as_u64()
        .filter(|n| *n > 0)
        .and_then(|n| usize::try_from(n).ok())
        .ok_or(PAGE)
}

fn partner_details(expanded: &Value, partner: &Value) -> Checked<(usize, usize, usize)> {
    let columns = <[usize; 3]>::deserialize(&partner["columns"]).map_err(|_| MONEY)?;
    let [a, b, c] = columns;
    if a == b || a == c || b == c {
        return Err(MONEY);
    }
    let mut pages = HashMap::new();
    for page in partner["pages"].as_array().ok_or(PAGE)? {
        clean(page)?;
        let key = (text(page, "parent")?, positive(&page["offset"])?);
        if page
            .get("options")
            .is_some_and(|v| v != &expanded["options"])
            || pages.insert(key, lines(page)?).is_some()
        {
            return Err(PAGE);
        }
    }
    let mut groups = HashMap::new();
    for row in lines(expanded)? {
        if row["kind"] == "group" && groups.insert(text(row, "id")?, (row, Vec::new())).is_some() {
            return Err("Duplicate partner group.");
        }
    }
    for row in lines(expanded)? {
        if !matches!(text(row, "kind")?, "group" | "total") {
            let group = groups.get_mut(text(row, "parent")?).ok_or(PARENT)?;
            group.1.push(row);
        }
    }
    let mut seen = HashSet::new();
    let mut requests = 0;
    let count = groups.len();
    for (parent, (group, mut page)) in groups {
        let money = Currency::from_group(group, columns)?;
        let [debit, credit, balance] = money.read(group)?;
        let mut running = balance
            .checked_sub(debit)
            .and_then(|n| n.checked_add(credit))
            .ok_or(MONEY)?;
        let mut start = 0;
        if running != 0 {
            let err = "Incorrect partner opening balance.";
            let first = page.first().ok_or(err)?;
            if first["kind"] == "more"
                || text(first, "id")?.strip_prefix(parent) != Some("|line:INITIAL~~")
                || money.read(first)? != [0, 0, running]
            {
                return Err(err);
            }
            start = 1;
        }
        let mut expected = None;
        let mut offset = 0usize;
        let (mut dr_total, mut cr_total) = (0_i128, 0_i128);
        loop {
            let more = page.last().filter(|r| r["kind"] == "more");
            let items = &page[start..page.len() - usize::from(more.is_some())];
            for row in items {
                let number = text(row, "id")?
                    .strip_prefix(parent)
                    .and_then(|s| s.strip_prefix("|group:id~account.move.line~"))
                    .ok_or(ITEM)?;
                if row["kind"] != "detail"
                    || row["parent"] != parent
                    || number.is_empty()
                    || number.starts_with('0')
                    || !number.bytes().all(|c| c.is_ascii_digit())
                    || !seen.insert(number)
                {
                    return Err(ITEM);
                }
                let [dr, cr, current] = money.read(row)?;
                dr_total = dr_total.checked_add(dr).ok_or(MONEY)?;
                cr_total = cr_total.checked_add(cr).ok_or(MONEY)?;
                running = running
                    .checked_add(dr)
                    .and_then(|n| n.checked_sub(cr))
                    .ok_or(MONEY)?;
                if running != current {
                    return Err("Incorrect partner running balance.");
                }
            }
            offset = offset.checked_add(items.len()).ok_or(PAGE)?;
            let Some(more) = more else {
                break;
            };
            let total = offset
                .checked_add(positive(&more["remaining"])?)
                .ok_or(PAGE)?;
            if items.is_empty()
                || more["parent"] != parent
                || positive(&more["next_offset"])? != offset
                || expected.is_some_and(|n| n != total)
            {
                return Err(PAGE);
            }
            expected = Some(total);
            let next = pages.remove(&(parent, offset)).ok_or(PAGE)?;
            page.clear();
            page.extend(next);
            start = 0;
            requests += 1;
        }
        if expected.is_some_and(|n| n != offset)
            || [dr_total, cr_total, running] != [debit, credit, balance]
        {
            return Err(TOTAL);
        }
    }
    if !pages.is_empty() {
        return Err(PAGE);
    }
    Ok((count, seen.len(), requests))
}

fn read_bytes(path: &std::path::Path) -> Result<Vec<u8>, String> {
    use std::{fs, io::Read};
    const LIMIT: u64 = 64 * 1024 * 1024;
    let err = "Choose a regular report JSON file up to 64 MiB.";
    if !path
        .symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= LIMIT)
    {
        return Err(err.into());
    }
    let file = fs::File::open(path).map_err(|_| err)?;
    let mut bytes = Vec::new();
    file.take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| err)?;
    if bytes.len() as u64 > LIMIT {
        return Err(err.into());
    }
    Ok(bytes)
}

/// Open a saved report or a hash-bound chart comparison and its sibling.
pub fn check_file(path: &std::path::Path) -> Result<String, String> {
    let bytes = read_bytes(path)?;
    let data = parse(&bytes)?;
    if path
        .file_name()
        .and_then(|v| v.to_str())
        .is_some_and(|name| name.starts_with("balance-gate-"))
    {
        return balances::check(path, &bytes, &data);
    }
    check(&data)
}

/// Input contains request, summary and expanded responses. Optional partner
/// settings include zero-based debit/credit/balance column positions and
/// captured pages keyed by parent and offset. Page offsets exclude openings.
pub fn check(data: &Value) -> Result<String, String> {
    if let Some(kind) = data.get("kind") {
        return match kind.as_str() {
            Some("ledger_periods") => periods::check(data),
            Some("analytic_projection") => analytic::check(data),
            Some("quote_identity") => quote_identity::check(data),
            Some("stock_dates") => stock_dates::check(data),
            Some("issued_installments") => issued_installments::check(data),
            Some("legacy_units") => legacy_units::check(data),
            Some("issued_recognition") => recognition::check(data),
            Some("stock_plan") => stock_plan::check(data),
            Some("bank_history") => bank_history::check(data),
            Some("payment_history") => payment_history::check(data),
            Some("issued_tax") => issued_tax::check(data),
            Some("original_allocations") => original_allocations::check(data),
            Some("purchase_bill_origins") => purchase_bill_origins::check(data),
            Some("private_counterparties") => private_counterparties::check(data),
            Some("payroll_audit") => payroll_audit::check(data),
            Some("analytic_audit") => analytic_audit::check(data),
            Some("hr") => hr::check(data),
            Some("service_history") => service_history::check(data),
            _ => Err("Unknown report check.".into()),
        };
    }
    let (compared, expanded, markers) = expansion(data)?;
    let mut result =
        format!("Rows compared {compared} · Expanded {expanded} · Page markers {markers}");
    if let Some(partner) = data.get("partner") {
        let (groups, items, requests) = partner_details(&data["expanded"], partner)?;
        result.push_str(&format!(
            " · Partner groups {groups} · Journal items {items} · Pages checked {requests}"
        ));
    } else if markers > 0 {
        result.push_str(" · Partial detail coverage");
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(parent: Value, id: &str, kind: &str, amounts: [&str; 3]) -> Value {
        let cells = amounts.map(|v| json!({"kind":"monetary","currency":1,"scale":2,"value":v}));
        json!({"kind":kind,"id":id,"parent":parent,"cells":cells})
    }

    fn sample() -> Value {
        let request =
            json!({"report":1,"companies":[1],"date":{"to":"2026-01-31"},"unfold_all":false});
        let mut options = request.clone();
        options["columns"] = json!(["debit", "credit", "balance"]);
        options["column_groups"] = json!([0]);
        options["search"] = json!("");
        options["comparison"] = json!({});
        let group = row(Value::Null, "p", "group", ["10", "4", "7"]);
        let summary = json!({"options":options,"lines":[group],"hidden_lines":[]});
        options["unfold_all"] = json!(true);
        let first = row(json!("p"), "p|line:INITIAL~~", "detail", ["0", "0", "1"]);
        let item = row(
            json!("p"),
            "p|group:id~account.move.line~1",
            "detail",
            ["10", "0", "11"],
        );
        let last = row(
            json!("p"),
            "p|group:id~account.move.line~2",
            "detail",
            ["0", "4", "7"],
        );
        json!({"request":request,"summary":summary,
            "expanded":{"options":options,"hidden_lines":[],"lines":[group,first,item,
                {"kind":"more","id":"next","parent":"p","remaining":1,"next_offset":1}]},
            "partner":{"columns":[0,1,2],"pages":[{"parent":"p","offset":1,"lines":[last]}]}})
    }

    #[test]
    fn opening_is_excluded_from_pagination_and_item_counts() {
        let mut data = sample();
        assert_eq!(expansion(&data), Ok((1, 3, 1)));
        assert_eq!(
            partner_details(&data["expanded"], &data["partner"]),
            Ok((1, 2, 1))
        );
        assert!(check(&data).unwrap().contains("Journal items 2"));
        data.as_object_mut().unwrap().remove("partner");
        assert!(check(&data).unwrap().contains("Partial detail coverage"));
    }

    #[test]
    fn drift_and_duplicate_rows_fail_without_leaking_server_content() {
        for (path, bad) in [
            ("/summary/options/companies", json!([2])),
            ("/expanded/options/date", json!({})),
            ("/expanded/options/unfold_all", json!(false)),
            ("/expanded/options/columns", json!([])),
            ("/expanded/hidden_lines", json!(["hidden"])),
            ("/expanded/lines/0/id", json!("new")),
            ("/expanded/lines/1/id", json!("p")),
            ("/expanded/lines/0/parent", json!("new")),
            ("/expanded/lines/0/cells/0/value", json!("11")),
            ("/expanded/lines/0/cells/1/currency", json!(2)),
            ("/expanded/lines/0/cells/2/scale", json!(3)),
            ("/expanded/lines", json!([])),
        ] {
            let mut data = sample();
            *data.pointer_mut(path).unwrap() = bad;
            assert!(expansion(&data).is_err(), "{path}");
        }
        let mut data = sample();
        data["summary"]["error"] = json!("sensitive message");
        assert_eq!(check(&data), Err(STATE.to_owned()));
    }

    #[test]
    fn detail_checks_reject_bad_pages_duplicate_items_and_changed_balances() {
        for (path, bad) in [
            ("/partner/columns", json!([1, 1, 2])),
            ("/partner/pages", json!([])),
            ("/partner/pages/0/offset", json!(2)),
            (
                "/partner/pages/0/lines/0/id",
                json!("p|group:id~account.move.line~1"),
            ),
            ("/partner/pages/0/lines/0/parent", json!("other")),
            ("/expanded/lines/1/cells/2/value", json!("2")),
            ("/expanded/lines/2/cells/2/value", json!("10")),
            ("/expanded/lines/2/cells/0/value", Value::Null),
            ("/expanded/lines/2/cells/0/currency", json!(2)),
            ("/expanded/lines/3/remaining", json!(2)),
            ("/expanded/lines/3/next_offset", json!(2)),
        ] {
            let mut data = sample();
            *data.pointer_mut(path).unwrap() = bad;
            assert!(check(&data).is_err(), "{path}");
        }
        let mut data = sample();
        let fields = &mut data["partner"]["pages"][0]["lines"][0]["cells"];
        fields[0]["value"] = json!("1");
        fields[1]["value"] = json!("5");
        assert_eq!(check(&data), Err(TOTAL.to_owned()));
    }

    #[test]
    fn minor_units_preserve_precision_without_rounding_or_float_conversion() {
        let raw: Value = serde_json::from_str("9007199254740993.01").unwrap();
        assert_eq!(units(&raw, 2), Ok(900719925474099301));
        assert_eq!(units(&json!("-2.300e-1"), 2), Ok(-23));
        assert_eq!(units(&json!("0.001"), 2), Err(MONEY));
        assert_eq!(units(&json!("1e40"), 2), Err(MONEY));
    }
}
