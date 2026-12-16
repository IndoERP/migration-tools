//! Exact analytic amounts, including 28 significant digits at adjusted exponents
//! from -28 to +28. A fixed i128 scale cannot cover both endpoints in one sum.
use super::Checked;
use crate::report::units;
use serde_json::Value;

const RANGE: &str = "Unsupported recorded analytic decimal precision.";

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct Number {
    coefficient: i128,
    power: i32,
}

impl Number {
    pub(super) fn parse(value: &Value) -> Checked<Self> {
        let raw = match value {
            Value::String(s) => s.as_str(),
            Value::Number(n) => n.as_str(),
            _ => return Err(RANGE),
        };
        if raw.len() > 128 {
            return Err(RANGE);
        }
        let (mantissa, exp) = match raw.split_once(['e', 'E']) {
            None => (raw, 0i32),
            Some((s, e)) => (s, e.parse::<i32>().map_err(|_| RANGE)?),
        };
        let frac = mantissa.split_once('.').map_or(0, |(_, f)| f.len() as i32);
        let power = exp
            .checked_sub(frac)
            .filter(|n| (-55..=28).contains(n))
            .ok_or(RANGE)?;
        let coefficient = units(value, -power).map_err(|_| RANGE)?;
        let places = coefficient.unsigned_abs().checked_ilog10().unwrap_or(0) as i32;
        if places > 27 || !(-28..=28).contains(&(places + power)) {
            return Err(RANGE);
        }
        Ok(Self { coefficient, power })
    }

    // Structural matches ignore cosmetic scale differences. Sums retain the
    // original precision for the private per-axis evidence.
    pub(super) fn key(mut self) -> Self {
        if self.coefficient == 0 {
            self.power = 0;
        } else {
            while self.coefficient % 10 == 0 {
                self.coefficient /= 10;
                self.power += 1;
            }
        }
        self
    }
}

// Twelve base-10^9 groups with 55
// decimal places leave 53 integral digits, enough for a sum of u64::MAX rows.
const BASE: i64 = 1_000_000_000;
const SCALE: i32 = 55;
#[derive(Clone, Copy, Default)]
pub(super) struct Total {
    groups: [i64; 12],
    places: usize,
}

impl Total {
    pub(super) fn add(&mut self, n: Number) {
        let shift = (SCALE + n.power) as usize;
        self.places = self.places.max((-n.power).max(0) as usize);
        let mut value = n.coefficient * 10_i128.pow((shift % 9) as u32);
        for part in &mut self.groups[shift / 9..] {
            if value == 0 {
                break;
            }
            let x = *part + (value % i128::from(BASE)) as i64;
            *part = x.rem_euclid(BASE);
            value = value / i128::from(BASE) + i128::from(x.div_euclid(BASE));
        }
    }
    pub(super) fn minus(mut self, other: Self) -> Self {
        self.places = self.places.max(other.places);
        let mut carry = 0;
        for (a, b) in self.groups.iter_mut().zip(other.groups) {
            let x = *a - b + carry;
            *a = x.rem_euclid(BASE);
            carry = x.div_euclid(BASE);
        }
        self
    }
    pub(super) fn zero(&self) -> bool {
        self.groups.iter().all(|p| *p == 0)
    }
    pub(super) fn text(self) -> String {
        use std::fmt::Write;
        let negative = self.groups[11] >= BASE / 2;
        let n = if negative {
            Self::default().minus(self)
        } else {
            self
        };
        let mut raw = String::with_capacity(108);
        for group in n.groups.iter().rev() {
            write!(raw, "{group:09}").unwrap();
        }
        let dot = raw.len() - SCALE as usize;
        let whole = raw[..dot].trim_start_matches('0');
        let mut result = if negative {
            String::from("-")
        } else {
            String::new()
        };
        result.push_str(if whole.is_empty() { "0" } else { whole });
        if self.places > 0 {
            result.push('.');
            result.push_str(&raw[dot..dot + self.places]);
        }
        result
    }
}

impl From<Number> for Total {
    fn from(n: Number) -> Self {
        let mut value = Self::default();
        value.add(n);
        value
    }
}
