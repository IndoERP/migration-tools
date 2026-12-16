//! Exact period controls for normalized source and destination aggregates.
//! Borrow identity fields from the packet. Return only aggregate counts.
use super::{Checked, units};
use serde_json::Value;
use std::collections::HashMap;

const INVALID: &str = "Expected monthly ledger aggregates with company, YYYY-MM, account, currency, line count and exact decimal strings.";
const DUPLICATE: &str = "Duplicate monthly account and currency key on one side of the comparison.";
const RANGE: &str = "Ledger amount or total exceeds the selected precision or exact numeric range.";

#[derive(Clone, Copy, Default, PartialEq)]
struct Turnover {
    lines: u64,
    debit: i128,
    credit: i128,
    foreign: i128,
}

struct Item<'a> {
    period: (&'a str, &'a str),
    dimension: (&'a str, &'a str),
    side: usize,
    values: Turnover,
}

fn parse(row: &Value, side: usize, scale: i32) -> Checked<Item<'_>> {
    let field = |key: &str| {
        row[key]
            .as_str()
            .filter(|s| !s.is_empty() && s.trim() == *s)
            .ok_or(INVALID)
    };
    let month = field("month")?;
    let bytes = month.as_bytes();
    if bytes.len() != 7
        || bytes[4] != b'-'
        || !bytes[..4].iter().all(u8::is_ascii_digit)
        || &bytes[..4] == b"0000"
        || !matches!(&bytes[5..], [b'0', b'1'..=b'9'] | [b'1', b'0'..=b'2'])
    {
        return Err(INVALID);
    }
    let amount = |key: &str| {
        field(key)?;
        units(&row[key], scale).map_err(|_| RANGE)
    };
    Ok(Item {
        period: (field("company")?, month),
        dimension: (field("account")?, field("currency")?),
        side,
        values: Turnover {
            lines: row["lines"].as_u64().ok_or(INVALID)?,
            debit: amount("debit")?,
            credit: amount("credit")?,
            foreign: amount("foreign")?,
        },
    })
}

#[derive(Default, Debug, PartialEq)]
struct Counts {
    periods: usize,
    keys: usize,
    turnover: usize,
    closing: u128,
}

fn compare(data: &Value) -> Checked<Counts> {
    let scale = data["scale"].as_u64().filter(|s| *s <= 38).ok_or(INVALID)? as i32;
    let source = data["source"].as_array().ok_or(INVALID)?;
    let destination = data["destination"].as_array().ok_or(INVALID)?;
    if source.is_empty() && destination.is_empty() {
        return Err(INVALID);
    }
    let mut items = Vec::with_capacity(source.len() + destination.len());
    for (side, rows) in [source, destination].into_iter().enumerate() {
        for row in rows {
            items.push(parse(row, side, scale)?);
        }
    }
    items.sort_unstable_by_key(|r| (r.period, r.dimension));
    let mut counts = Counts::default();
    let mut closing = HashMap::new();
    for company in items.chunk_by(|a, b| a.period.0 == b.period.0) {
        closing.clear();
        for month in company.chunk_by(|a, b| a.period.1 == b.period.1) {
            counts.periods += 1;
            // Only lines and local amounts can be added across currencies.
            let mut totals = [[0_i128; 3]; 2];
            for group in month.chunk_by(|a, b| a.dimension == b.dimension) {
                if group.len() > 2 || (group.len() == 2 && group[0].side == group[1].side) {
                    return Err(DUPLICATE);
                }
                counts.keys += 1;
                let mut both = [Turnover::default(); 2];
                for row in group {
                    let v = row.values;
                    both[row.side] = v;
                    for (sum, n) in
                        totals[row.side]
                            .iter_mut()
                            .zip([i128::from(v.lines), v.debit, v.credit])
                    {
                        *sum = sum.checked_add(n).ok_or(RANGE)?;
                    }
                }
                let [left, right] = both;
                if left == right {
                    continue;
                }
                counts.turnover += 1;
                let key = group[0].dimension;
                let (prior, foreign) = closing.get(&key).copied().unwrap_or((0_i128, 0_i128));
                let debit = right.debit.checked_sub(left.debit).ok_or(RANGE)?;
                let credit = right.credit.checked_sub(left.credit).ok_or(RANGE)?;
                let delta = debit.checked_sub(credit).ok_or(RANGE)?;
                let fx = right.foreign.checked_sub(left.foreign).ok_or(RANGE)?;
                let balance = (
                    prior.checked_add(delta).ok_or(RANGE)?,
                    foreign.checked_add(fx).ok_or(RANGE)?,
                );
                if balance == (0, 0) {
                    closing.remove(&key);
                } else {
                    closing.insert(key, balance);
                }
            }
            // Dormant accounts retain their prior gap through every active
            // month of this company, even if another account offsets it.
            counts.closing = counts
                .closing
                .checked_add(closing.len() as u128)
                .ok_or(RANGE)?;
        }
    }
    Ok(counts)
}

pub(super) fn check(data: &Value) -> Result<String, String> {
    let c = compare(data)?;
    let summary = format!(
        "Company periods {} · Account/currency keys {} · Turnover differences {} · Closing differences {}",
        c.periods, c.keys, c.turnover, c.closing
    );
    if c.turnover > 0 || c.closing > 0 {
        Err(summary)
    } else {
        Ok(summary)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn row(company: &str, month: &str, account: &str, currency: &str, amount: &str) -> Value {
        json!({"company":company,"month":month,"account":account,"currency":currency,"lines":1,
            "debit":amount,"credit":"0","foreign":amount})
    }
    #[test]
    fn account_gaps_survive_dormancy_but_do_not_cross_companies() {
        let jan = row("A", "2025-01", "a", "X", "5.55");
        let jan_other = row("A", "2025-01", "b", "X", "5.55");
        let feb = row("A", "2025-02", "b", "X", "3.12");
        let other = row("B", "2025-02", "a", "X", "1");
        let packet =
            json!({"scale":2,"source":[other,feb,jan],"destination":[jan_other,other,feb]});
        assert_eq!(
            compare(&packet),
            Ok(Counts {
                periods: 3,
                keys: 4,
                turnover: 2,
                closing: 4
            })
        );
        assert!(
            check(&packet)
                .unwrap_err()
                .contains("Closing differences 4")
        );
    }
    #[test]
    fn later_catch_up_requires_the_same_currency_and_does_not_erase_turnover() {
        let a = row("A", "2024-11", "a", "X", "0.25");
        let b = row("A", "2024-12", "a", "Y", "0.25");
        let c = row("A", "2025-01", "a", "Y", "0.25");
        let d = row("A", "2025-01", "a", "X", "0.25");
        let packet = json!({"scale":2,"source":[a,c],"destination":[b,d]});
        assert_eq!(
            compare(&packet),
            Ok(Counts {
                periods: 3,
                keys: 4,
                turnover: 4,
                closing: 3
            })
        );
    }
    #[test]
    fn exact_large_amounts_line_count_and_foreign_discrepancies_are_distinct() {
        let a = row("Private", "2025-01", "a", "X", "9007199254740993.01");
        let mut packet = json!({"scale":2,"source":[a],"destination":[a]});
        packet["destination"][0]["debit"] = json!("9007199254740993.010");
        assert!(check(&packet).is_ok());
        packet["destination"][0]["lines"] = json!(2);
        assert!(
            check(&packet)
                .unwrap_err()
                .contains("Closing differences 0")
        );
        packet["destination"][0]["foreign"] = json!("9007199254740993.02");
        let message = check(&packet).unwrap_err();
        assert!(message.contains("Closing differences 1") && !message.contains("Private"));
    }
    #[test]
    fn reject_duplicate_keys_invalid_months_counts_and_inexact_amounts() {
        let a = row("A", "2025-01", "a", "X", "1");
        assert_eq!(
            compare(&json!({"scale":2,"source":[a,a],"destination":[a]})),
            Err(DUPLICATE)
        );
        assert_eq!(
            compare(&json!({"scale":2,"source":[],"destination":[]})),
            Err(INVALID)
        );
        for (key, bad) in [
            ("month", json!("2025-13")),
            ("month", json!("0000-10")),
            ("month", json!("2025-1")),
            ("lines", json!(true)),
            ("lines", json!(-1)),
            ("debit", json!(1)),
            ("credit", json!("0.001")),
            ("foreign", json!("NaN")),
            ("company", json!(" ")),
        ] {
            let mut packet = json!({"scale":2,"source":[a],"destination":[]});
            packet["source"][0][key] = bad;
            assert!(compare(&packet).is_err());
        }
    }
    #[test]
    fn reject_overflow_in_monthly_totals_and_carried_balances() {
        let a = row("A", "2025-01", "a", "X", "1e38");
        for b in [
            row("A", "2025-01", "b", "X", "1e38"),
            row("A", "2025-02", "a", "X", "1e38"),
        ] {
            assert_eq!(
                compare(&json!({"scale":0,"source":[a,b],"destination":[]})),
                Err(RANGE)
            );
        }
    }
}
