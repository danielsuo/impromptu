//! Pure-Rust standard 5-field cron expression parser and UTC schedule evaluator.

use std::collections::BTreeSet;

const MAX_SEARCH_MINUTES: i64 = 4 * 366 * 24 * 60;

#[derive(Debug, Clone, PartialEq, Eq)]
struct CronField {
    values: BTreeSet<u8>,
    is_wildcard: bool,
}

impl CronField {
    fn contains(&self, val: u8) -> bool {
        self.values.contains(&val)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronExpr {
    minute: CronField,
    hour: CronField,
    dom: CronField,
    month: CronField,
    dow: CronField,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UtcParts {
    pub year: i32,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub dow: u8,
}

impl CronExpr {
    pub fn parse(spec: &str) -> Result<Self, String> {
        let expanded = expand_macro(spec.trim())?;
        let parts: Vec<&str> = expanded.split_whitespace().collect();
        if parts.len() != 5 {
            return Err(format!(
                "invalid cron expression '{spec}': expected 5 fields (min hour dom month dow), got {}",
                parts.len()
            ));
        }
        let minute = parse_field(parts[0], 0, 59, false, parse_num)?;
        let hour = parse_field(parts[1], 0, 23, false, parse_num)?;
        let dom = parse_field(parts[2], 1, 31, false, parse_num)?;
        let month = parse_field(parts[3], 1, 12, false, parse_month)?;
        let dow = parse_field(parts[4], 0, 7, true, parse_dow)?;
        Ok(Self {
            minute,
            hour,
            dom,
            month,
            dow,
        })
    }

    pub fn matches_epoch_secs(&self, epoch_secs: i64) -> bool {
        let p = utc_parts_from_epoch_secs(epoch_secs);
        if !self.minute.contains(p.minute)
            || !self.hour.contains(p.hour)
            || !self.month.contains(p.month)
        {
            return false;
        }
        let dom_ok = self.dom.contains(p.day);
        let dow_ok = self.dow.contains(p.dow);
        if !self.dom.is_wildcard && !self.dow.is_wildcard {
            dom_ok || dow_ok
        } else {
            dom_ok && dow_ok
        }
    }

    pub fn next_fire_after(&self, after_epoch_secs: i64) -> Option<i64> {
        let mut candidate = after_epoch_secs
            .div_euclid(60)
            .saturating_add(1)
            .saturating_mul(60);
        for _ in 0..MAX_SEARCH_MINUTES {
            if self.matches_epoch_secs(candidate) {
                return Some(candidate);
            }
            candidate = candidate.checked_add(60)?;
        }
        None
    }
}

fn expand_macro(s: &str) -> Result<&str, String> {
    if s.is_empty() {
        return Err("empty cron expression".into());
    }
    match s.to_ascii_lowercase().as_str() {
        "@yearly" | "@annually" => Ok("0 0 1 1 *"),
        "@monthly" => Ok("0 0 1 * *"),
        "@weekly" => Ok("0 0 * * 0"),
        "@daily" | "@midnight" => Ok("0 0 * * *"),
        "@hourly" => Ok("0 * * * *"),
        other if other.starts_with('@') => Err(format!("unsupported cron macro '{s}'")),
        _ => Ok(s),
    }
}

fn parse_num(tok: &str) -> Option<u8> {
    tok.trim().parse::<u8>().ok()
}

fn parse_month(tok: &str) -> Option<u8> {
    match tok.trim().to_ascii_lowercase().as_str() {
        "jan" => Some(1),
        "feb" => Some(2),
        "mar" => Some(3),
        "apr" => Some(4),
        "may" => Some(5),
        "jun" => Some(6),
        "jul" => Some(7),
        "aug" => Some(8),
        "sep" => Some(9),
        "oct" => Some(10),
        "nov" => Some(11),
        "dec" => Some(12),
        other => other.parse::<u8>().ok(),
    }
}

fn parse_dow(tok: &str) -> Option<u8> {
    match tok.trim().to_ascii_lowercase().as_str() {
        "sun" => Some(0),
        "mon" => Some(1),
        "tue" => Some(2),
        "wed" => Some(3),
        "thu" => Some(4),
        "fri" => Some(5),
        "sat" => Some(6),
        other => other.parse::<u8>().ok(),
    }
}

fn parse_field<F>(
    raw: &str,
    min: u8,
    max: u8,
    normalize_sunday: bool,
    parse_atom: F,
) -> Result<CronField, String>
where
    F: Fn(&str) -> Option<u8>,
{
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty cron field".into());
    }
    let is_wildcard = trimmed == "*";
    let mut values = BTreeSet::new();
    for part in trimmed.split(',') {
        let (range_part, step) = match part.split_once('/') {
            Some((lhs, rhs)) => {
                let s = rhs
                    .trim()
                    .parse::<u8>()
                    .ok()
                    .filter(|&v| v > 0)
                    .ok_or_else(|| format!("invalid cron step in '{part}'"))?;
                (lhs.trim(), s)
            }
            None => (part.trim(), 1),
        };
        let (start, end) = if range_part == "*" {
            (min, max)
        } else if let Some((a, b)) = range_part.split_once('-') {
            let s = parse_atom(a)
                .filter(|&v| v >= min && v <= max)
                .ok_or_else(|| format!("invalid cron range start '{a}'"))?;
            let e = parse_atom(b)
                .filter(|&v| v >= min && v <= max)
                .ok_or_else(|| format!("invalid cron range end '{b}'"))?;
            if s > e {
                return Err(format!("cron range start > end in '{range_part}'"));
            }
            (s, e)
        } else {
            let v = parse_atom(range_part)
                .filter(|&v| v >= min && v <= max)
                .ok_or_else(|| format!("invalid cron value '{range_part}'"))?;
            if step == 1 {
                values.insert(if normalize_sunday && v == 7 { 0 } else { v });
                continue;
            }
            (v, max)
        };
        let mut cur = start;
        while cur <= end {
            values.insert(if normalize_sunday && cur == 7 { 0 } else { cur });
            match cur.checked_add(step) {
                Some(n) => cur = n,
                None => break,
            }
        }
    }
    if values.is_empty() {
        return Err(format!("cron field '{raw}' matched zero values"));
    }
    Ok(CronField {
        values,
        is_wildcard,
    })
}

/// Converts Unix epoch seconds to UTC calendar components via Howard Hinnant's civil algorithm.
pub fn utc_parts_from_epoch_secs(epoch_secs: i64) -> UtcParts {
    let days = epoch_secs.div_euclid(86_400);
    let secs_of_day = epoch_secs.rem_euclid(86_400);
    let hour = (secs_of_day / 3_600) as u8;
    let minute = ((secs_of_day % 3_600) / 60) as u8;
    // 1970-01-01 was Thursday (dow = 4).
    let dow = (days + 4).rem_euclid(7) as u8;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u8;
    let year = (y + i64::from(m <= 2)) as i32;
    UtcParts {
        year,
        month: m,
        day: d,
        hour,
        minute,
        dow,
    }
}
