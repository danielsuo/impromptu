//! Pure-Rust standard 5-field cron expression parser, IANA timezone evaluator,
//! and half-open local-time `quiet_hours` window.

use crate::contract::QuietHours;
use chrono::{Datelike, LocalResult, TimeZone, Timelike};
use chrono_tz::Tz;
use std::collections::BTreeSet;

const MAX_SEARCH_MINUTES: i64 = 4 * 366 * 24 * 60;
const MAX_SEARCH_DAYS: usize = 4 * 366 + 2;
/// Two full days plus slack for DST folds and date-line transitions.
const MAX_QUIET_SEARCH_MINUTES: usize = 48 * 60 + 120;

/// Validated half-open local-time quiet window `[start_min, end_min)` in minutes
/// since midnight (`0..1440`, `start_min != end_min`).
///
/// When `start_min > end_min`, the window spans midnight (e.g. `22:00` to `07:00`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedQuietHours {
    start_min: u16,
    end_min: u16,
}

impl ParsedQuietHours {
    /// Parses and validates strict 24-hour `HH:MM` bounds (`00:00`..=`23:59`).
    pub fn parse(start: &str, end: &str) -> Result<Self, String> {
        let start_min = parse_hh_mm(start, "quiet_hours.start")?;
        let end_min = parse_hh_mm(end, "quiet_hours.end")?;
        if start_min == end_min {
            return Err(format!(
                "invalid quiet_hours: start and end must differ (got '{}')",
                start.trim()
            ));
        }
        Ok(Self { start_min, end_min })
    }

    pub const fn start_minute_of_day(self) -> u16 {
        self.start_min
    }

    pub const fn end_minute_of_day(self) -> u16 {
        self.end_min
    }

    /// Returns `true` when local `(hour, minute)` falls inside `[start, end)`.
    pub const fn contains_hm(self, hour: u8, minute: u8) -> bool {
        let m = (hour as u16) * 60 + (minute as u16);
        if self.start_min < self.end_min {
            m >= self.start_min && m < self.end_min
        } else {
            m >= self.start_min || m < self.end_min
        }
    }

    /// Returns `true` when `epoch_secs` falls inside `[start, end)` in `tz`.
    /// Fails closed (`true`) for timestamps outside `chrono`'s representable range.
    pub fn contains_epoch_secs(self, epoch_secs: i64, tz: Tz) -> bool {
        let Some(dt) = tz.timestamp_opt(epoch_secs, 0).single() else {
            return true;
        };
        self.contains_hm(dt.hour() as u8, dt.minute() as u8)
    }

    /// Returns `epoch_secs` if outside quiet hours, or the earliest subsequent
    /// UTC minute boundary outside `[start, end)` in `tz` (DST-safe across gaps
    /// and folds).
    pub fn next_allowed_epoch_secs(self, epoch_secs: i64, tz: Tz) -> Option<i64> {
        if !self.contains_epoch_secs(epoch_secs, tz) {
            return Some(epoch_secs);
        }
        let mut candidate = epoch_secs.div_euclid(60).checked_add(1)?.checked_mul(60)?;
        for _ in 0..MAX_QUIET_SEARCH_MINUTES {
            if !self.contains_epoch_secs(candidate, tz) {
                return Some(candidate);
            }
            candidate = candidate.checked_add(60)?;
        }
        None
    }

    /// Formats back to canonical `HH:MM` [`QuietHours`].
    pub fn to_config(self) -> QuietHours {
        QuietHours {
            start: format!("{:02}:{:02}", self.start_min / 60, self.start_min % 60),
            end: format!("{:02}:{:02}", self.end_min / 60, self.end_min % 60),
        }
    }
}

impl QuietHours {
    /// Validates and parses this window into a [`ParsedQuietHours`].
    pub fn parse(&self) -> Result<ParsedQuietHours, String> {
        ParsedQuietHours::parse(&self.start, &self.end)
    }
}

fn parse_hh_mm(raw: &str, field: &str) -> Result<u16, String> {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() != 5
        || bytes[2] != b':'
        || !bytes[0].is_ascii_digit()
        || !bytes[1].is_ascii_digit()
        || !bytes[3].is_ascii_digit()
        || !bytes[4].is_ascii_digit()
    {
        return Err(format!(
            "invalid {field} '{raw}': expected 24-hour HH:MM (00:00..=23:59)"
        ));
    }
    let hour = u16::from((bytes[0] - b'0') * 10 + (bytes[1] - b'0'));
    let minute = u16::from((bytes[3] - b'0') * 10 + (bytes[4] - b'0'));
    if hour > 23 || minute > 59 {
        return Err(format!(
            "invalid {field} '{raw}': expected 24-hour HH:MM (00:00..=23:59)"
        ));
    }
    Ok(hour * 60 + minute)
}

/// Parses a strict, non-empty IANA timezone identifier (e.g. `America/Los_Angeles`, `UTC`).
pub fn parse_iana_tz(raw: &str) -> Result<Tz, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("invalid tz: must be a non-empty IANA timezone name".into());
    }
    trimmed
        .parse::<Tz>()
        .map_err(|_| format!("invalid tz '{raw}': unknown IANA timezone"))
}

/// Resolves an optional IANA timezone name, defaulting `None` to `UTC`.
pub fn resolve_tz(raw: Option<&str>) -> Result<Tz, String> {
    match raw {
        Some(name) => parse_iana_tz(name),
        None => Ok(chrono_tz::UTC),
    }
}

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

    fn matches_date(&self, month: u8, day: u8, dow: u8) -> bool {
        if !self.month.contains(month) {
            return false;
        }
        let dom_ok = self.dom.contains(day);
        let dow_ok = self.dow.contains(dow);
        if !self.dom.is_wildcard && !self.dow.is_wildcard {
            dom_ok || dow_ok
        } else {
            dom_ok && dow_ok
        }
    }

    pub fn matches_epoch_secs(&self, epoch_secs: i64) -> bool {
        let p = utc_parts_from_epoch_secs(epoch_secs);
        self.minute.contains(p.minute)
            && self.hour.contains(p.hour)
            && self.matches_date(p.month, p.day, p.dow)
    }

    /// Returns `true` when `epoch_secs`'s local wall-clock time in `tz` matches
    /// this cron expression.
    pub fn matches_epoch_secs_in_tz(&self, epoch_secs: i64, tz: Tz) -> bool {
        let Some(dt) = tz.timestamp_opt(epoch_secs, 0).single() else {
            return false;
        };
        let dow = dt.weekday().num_days_from_sunday() as u8;
        self.minute.contains(dt.minute() as u8)
            && self.hour.contains(dt.hour() as u8)
            && self.matches_date(dt.month() as u8, dt.day() as u8, dow)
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

    /// Computes the next fire timestamp (UTC epoch seconds, strictly after
    /// `after_epoch_secs` on a minute boundary) evaluated in IANA timezone `tz`,
    /// skipping local wall-clock minutes inside `quiet_hours`.
    ///
    /// DST rules are deterministic:
    /// - Spring-forward gaps (`LocalResult::None`, e.g. `02:30` when clocks jump
    ///   `01:59 -> 03:00`) do not exist and are skipped.
    /// - Fall-back folds (`LocalResult::Ambiguous(earliest, _)`) resolve to the
    ///   `earliest` (first, pre-transition) instant so a matching wall-clock
    ///   minute fires once rather than double-firing on the repeated hour.
    pub fn next_fire_after_in_tz(
        &self,
        after_epoch_secs: i64,
        tz: Tz,
        quiet_hours: Option<&ParsedQuietHours>,
    ) -> Option<i64> {
        let min_candidate = after_epoch_secs
            .div_euclid(60)
            .checked_add(1)?
            .checked_mul(60)?;
        let start_dt = tz.timestamp_opt(min_candidate, 0).single()?;
        let start_date = start_dt.date_naive();
        let start_hour = start_dt.hour() as u8;
        let start_minute = start_dt.minute() as u8;
        let mut date = start_date;

        for _ in 0..MAX_SEARCH_DAYS {
            let dow = date.weekday().num_days_from_sunday() as u8;
            if self.matches_date(date.month() as u8, date.day() as u8, dow) {
                let is_start_day = date == start_date;
                for &hour in &self.hour.values {
                    if is_start_day && hour < start_hour {
                        continue;
                    }
                    for &minute in &self.minute.values {
                        if is_start_day && hour == start_hour && minute < start_minute {
                            continue;
                        }
                        if quiet_hours.is_some_and(|q| q.contains_hm(hour, minute)) {
                            continue;
                        }
                        let Some(naive) = date.and_hms_opt(u32::from(hour), u32::from(minute), 0)
                        else {
                            continue;
                        };
                        let resolved = match tz.from_local_datetime(&naive) {
                            LocalResult::Single(dt) | LocalResult::Ambiguous(dt, _) => Some(dt),
                            LocalResult::None => None,
                        };
                        if let Some(dt) = resolved {
                            let ts = dt.timestamp();
                            if ts >= min_candidate {
                                return Some(ts);
                            }
                        }
                    }
                }
            }
            date = date.succ_opt()?;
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
