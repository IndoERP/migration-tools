//! Compare a scoped stock snapshot with original completion evidence. A day
//! and a timestamp have different precision, even when both begin at midnight.
use super::Checked;
use chrono::{DateTime, Datelike, NaiveDate, Utc};
use chrono_tz::Tz;
use serde_json::Value;
use std::collections::HashMap;

const DATE: &str =
    "Expected an ISO day or completion timestamp with at most six fractional digits.";
const DIFFERENT: &str = "A completion or valuation date differs from the original transfer.";
const SCOPE: &str = "Incomplete stock snapshot, repeated identity or unexpected company or owner.";
const PENDING: &str = "Pending stock validation can preserve only the current UTC day.";

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(super) enum Effective {
    Day(NaiveDate),
    Instant(DateTime<Utc>),
}

fn number(s: &str) -> Checked<u32> {
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(DATE);
    }
    s.parse().map_err(|_| DATE)
}

pub(super) fn effective(value: &Value) -> Checked<Effective> {
    let s = value.as_str().ok_or(DATE)?;
    let b = s.as_bytes();
    if !(10..=32).contains(&s.len()) || !s.is_ascii() || b[4] != b'-' || b[7] != b'-' {
        return Err(DATE);
    }
    let day = NaiveDate::from_ymd_opt(
        number(&s[..4])? as i32,
        number(&s[5..7])?,
        number(&s[8..10])?,
    )
    .filter(|d| d.year() != 0)
    .ok_or(DATE)?;
    if s.len() == 10 {
        return Ok(Effective::Day(day));
    }
    if s.len() < 19 || !matches!(b[10], b'T' | b' ') || b[13] != b':' || b[16] != b':' {
        return Err(DATE);
    }
    let (micros, zone) = if let Some(rest) = s[19..].strip_prefix('.') {
        let n = rest.bytes().take_while(u8::is_ascii_digit).count();
        if !(1..=6).contains(&n) {
            return Err(DATE);
        }
        (number(&rest[..n])? * 10u32.pow(6 - n as u32), &rest[n..])
    } else {
        (0, &s[19..])
    };
    let offset = match zone.as_bytes() {
        [] | [b'Z'] => 0,
        [sign @ (b'+' | b'-'), _, _, b':', _, _] => {
            let hours = number(&zone[1..3])?;
            let minutes = number(&zone[4..])?;
            if hours >= 24 || minutes >= 60 {
                return Err(DATE);
            }
            (hours * 60 + minutes) as i64 * if *sign == b'-' { -1 } else { 1 }
        }
        _ => return Err(DATE),
    };
    let stamp = day
        .and_hms_micro_opt(
            number(&s[11..13])?,
            number(&s[14..16])?,
            number(&s[17..19])?,
            micros,
        )
        .ok_or(DATE)?
        .and_utc()
        - chrono::Duration::minutes(offset);
    if !(1..=9999).contains(&stamp.year()) {
        return Err(DATE);
    }
    Ok(Effective::Instant(stamp))
}

impl Effective {
    fn verify(self, observed: &Value) -> Checked<()> {
        let Self::Instant(stamp) = effective(observed)? else {
            return Err(DATE);
        };
        if self == Self::Day(stamp.date_naive()) || self == Self::Instant(stamp) {
            Ok(())
        } else {
            Err(DIFFERENT)
        }
    }
}

fn id(value: &Value) -> Checked<u64> {
    value.as_u64().filter(|&i| i > 0).ok_or(SCOPE)
}

// Read-back sets must match their independent counts, including empty ones.
// Each ID must be unique across all pages of a given model.
fn rows<'a>(data: &'a Value, key: &str) -> Checked<HashMap<u64, &'a Value>> {
    let records = data[key].as_array().ok_or(SCOPE)?;
    if data["counts"][key].as_u64() != Some(records.len() as u64) {
        return Err(SCOPE);
    }
    let mut out = HashMap::with_capacity(records.len());
    for row in records {
        if row["company_id"] != data["company_id"] || out.insert(id(&row["id"])?, row).is_some() {
            return Err(SCOPE);
        }
    }
    Ok(out)
}

fn owner(owners: &HashMap<u64, Effective>, key: &Value) -> Checked<Effective> {
    owners.get(&id(key)?).copied().ok_or(SCOPE)
}

pub(super) fn compare(data: &Value, today: NaiveDate) -> Checked<String> {
    id(&data["company_id"])?;
    let books = data["stock_books"].as_u64().ok_or(SCOPE)?;
    let valuation = data["valuation"].as_bool().ok_or(SCOPE)?;
    let pending = data["pending"].as_array().ok_or(SCOPE)?;
    for date in pending {
        if effective(date)? != Effective::Day(today) {
            return Err(PENDING);
        }
    }
    let expected = rows(data, "expected")?;
    let pickings = rows(data, "pickings")?;
    if pickings.len() != expected.len() || (pickings.is_empty() && pending.is_empty()) {
        return Err(SCOPE);
    }
    let mut moves = HashMap::new();
    let mut lines = HashMap::new();
    for (key, picking) in pickings {
        let value = effective(&expected.get(&key).ok_or(SCOPE)?["effective"])?;
        value.verify(&picking["date_done"])?;
        for (field, owners) in [("move_ids", &mut moves), ("move_line_ids", &mut lines)] {
            for key in picking[field]
                .as_array()
                .filter(|v| !v.is_empty())
                .ok_or(SCOPE)?
            {
                if owners.insert(id(key)?, value).is_some() {
                    return Err(SCOPE);
                }
            }
        }
    }
    for (table, owners) in [("moves", &moves), ("move_lines", &lines)] {
        let actual = rows(data, table)?;
        if actual.len() != owners.len() {
            return Err(SCOPE);
        }
        for (key, value) in owners {
            let row = actual.get(key).ok_or(SCOPE)?;
            if table == "moves" {
                value.verify(&row["date"])?;
            }
            value.verify(&row["done_at"])?;
        }
    }
    let mut sources = HashMap::new();
    if books > 0 {
        for row in rows(data, "allocations")?.into_values() {
            let value = owner(&lines, &row["move_line_id"])?;
            // Later corrections own their independent effective dates.
            let correction = row.get("correction_id").ok_or(SCOPE)?;
            if !correction.is_null() && correction != false {
                id(correction)?;
                continue;
            }
            if sources
                .insert(id(&row["source_id"])?, value)
                .is_some_and(|prior| prior != value)
            {
                return Err(DIFFERENT);
            }
        }
        for table in ["sources", "layers", "journals"] {
            let actual = rows(data, table)?;
            if table == "sources" && actual.len() != sources.len() {
                return Err(SCOPE);
            }
            let link = if table == "sources" {
                "id"
            } else {
                "source_id"
            };
            for row in actual.into_values() {
                owner(&sources, &row[link])?.verify(&row["effective_time"])?;
            }
        }
    } else if ["allocations", "sources", "layers", "journals"]
        .iter()
        .any(|&k| data.get(k).is_some() || data["counts"].get(k).is_some())
    {
        return Err(SCOPE);
    }
    let mut distributions = 0;
    if valuation {
        let zone: Tz = data["timezone"]
            .as_str()
            .ok_or(SCOPE)?
            .parse()
            .map_err(|_| SCOPE)?;
        for row in rows(data, "distributions")?.into_values() {
            let day = match owner(&lines, &row["move_line_id"])? {
                Effective::Day(d) => d,
                Effective::Instant(t) => t.with_timezone(&zone).date_naive(),
            };
            if effective(&row["recognition_date"])? != Effective::Day(day) {
                return Err(DIFFERENT);
            }
            distributions += 1;
        }
    } else if data.get("distributions").is_some() || data["counts"].get("distributions").is_some() {
        return Err(SCOPE);
    }
    Ok(format!(
        "Transfers {} · Moves {} · Details {} · Valuation sources {} · Distributions {} · Pending {}",
        expected.len(),
        moves.len(),
        lines.len(),
        sources.len(),
        distributions,
        pending.len()
    ))
}

pub(super) fn check(data: &Value) -> Result<String, String> {
    let today = DateTime::<Utc>::from(std::time::SystemTime::now()).date_naive();
    compare(data, today).map_err(String::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture() -> Value {
        let instant = "2024-03-01T03:15:00.000001Z";
        json!({
            "kind":"stock_dates","company_id":2,"stock_books":1,
            "valuation":true,"timezone":"America/New_York","pending":[],
            "counts":{"expected":1,"pickings":1,"moves":1,"move_lines":1,
                "allocations":2,"sources":1,"layers":1,"journals":1,"distributions":1},
            "expected":[{"company_id":2,"id":1,"effective":"2024-03-01 10:15:00.000001+07:00"}],
            "pickings":[{"company_id":2,"id":1,"date_done":instant,"move_ids":[2],"move_line_ids":[3]}],
            "moves":[{"company_id":2,"id":2,"date":instant,"done_at":instant}],
            "move_lines":[{"company_id":2,"id":3,"done_at":instant}],
            "allocations":[{"company_id":2,"id":4,"move_line_id":3,"source_id":6,"correction_id":false},
                {"company_id":2,"id":5,"move_line_id":3,"source_id":7,"correction_id":8}],
            "sources":[{"company_id":2,"id":6,"effective_time":instant}],
            "layers":[{"company_id":2,"id":9,"source_id":6,"effective_time":instant}],
            "journals":[{"company_id":2,"id":10,"source_id":6,"effective_time":instant}],
            "distributions":[{"company_id":2,"id":11,"move_line_id":3,"recognition_date":"2024-02-29"}]
        })
    }

    #[test]
    fn uses_company_zone_for_instants_and_preserves_original_day_precision() {
        let mut d = fixture();
        assert!(check(&d).unwrap().contains("Valuation sources 1"));
        d["expected"][0]["effective"] = json!("2024-03-01");
        assert_eq!(check(&d).unwrap_err(), DIFFERENT);
        d["distributions"][0]["recognition_date"] = json!("2024-03-01");
        assert!(check(&d).is_ok());
        d["moves"][0]["date"] = json!("2024-03-01");
        assert_eq!(check(&d).unwrap_err(), DATE);
    }

    #[test]
    fn detects_one_microsecond_or_recognition_day_drift_on_each_original() {
        for (table, field) in [
            ("pickings", "date_done"),
            ("moves", "date"),
            ("moves", "done_at"),
            ("move_lines", "done_at"),
            ("sources", "effective_time"),
            ("layers", "effective_time"),
            ("journals", "effective_time"),
            ("distributions", "recognition_date"),
        ] {
            let mut d = fixture();
            d[table][0][field] = if table == "distributions" {
                json!("2024-03-01")
            } else {
                json!("2024-03-01 03:15:00")
            };
            assert_eq!(check(&d).unwrap_err(), DIFFERENT);
        }
    }

    #[test]
    fn refuses_partial_sets_foreign_rows_and_ambiguous_ownership() {
        for table in [
            "expected",
            "pickings",
            "moves",
            "move_lines",
            "allocations",
            "sources",
            "layers",
            "journals",
            "distributions",
        ] {
            let mut d = fixture();
            d[table][0]["company_id"] = json!(3);
            assert!(check(&d).is_err());
            d[table] = json!([]);
            assert!(check(&d).is_err());
        }
        for (path, value) in [
            ("/pickings/0/move_ids", json!([2, 2])),
            ("/pickings/0/move_line_ids", json!([])),
            ("/allocations/0/move_line_id", json!(100)),
            ("/allocations/1/id", json!(4)),
            ("/journals/0/source_id", json!(7)),
            ("/timezone", json!("unknown")),
            ("/stock_books", json!(0)),
            ("/valuation", json!(false)),
        ] {
            let mut d = fixture();
            *d.pointer_mut(path).unwrap() = value;
            assert!(check(&d).is_err());
        }
    }

    #[test]
    fn permits_explicit_unvalued_scope_and_only_todays_pending_day() {
        let mut d = fixture();
        d["stock_books"] = json!(0);
        d["valuation"] = json!(false);
        for key in [
            "allocations",
            "sources",
            "layers",
            "journals",
            "distributions",
        ] {
            d.as_object_mut().unwrap().remove(key);
            d["counts"].as_object_mut().unwrap().remove(key);
        }
        let today = NaiveDate::from_ymd_opt(2024, 3, 1).unwrap();
        d["pending"] = json!(["2024-03-01"]);
        assert!(compare(&d, today).is_ok());
        for invalid in ["2024-03-01T00:00:00Z", "2024-02-29", "2024-03-02"] {
            d["pending"] = json!(["2024-03-01", invalid]);
            assert_eq!(compare(&d, today), Err(PENDING));
        }
    }

    #[test]
    fn strict_dates_and_utc_normalization() {
        for bad in [
            "0000-03-01",
            "2023-02-29",
            "2024-03-01T12:00",
            "2024-03-01T12:00:00.1234567",
            "2024-03-01T12:00:00+01:60",
            "2024-03-01T12:00:00+24:00",
            "0001-01-01T00:00:00+00:01",
            "2024-03-01T23:59:60Z",
            "2024-03-01T23:59:59.",
        ] {
            assert_eq!(effective(&json!(bad)), Err(DATE));
        }
        assert_eq!(
            effective(&json!("2024-02-29 23:15:00.5-04:00")).unwrap(),
            effective(&json!("2024-03-01 03:15:00.500000")).unwrap()
        );
    }
}
