//! Step execution (`step_model`, `step_tools`), parking/resume primitives, and unmatched tool call repair.

use crate::config::{validate_timezone, TurnConfig, DEFAULT_TIMEZONE, MAX_STEP_DECISION_RETRIES};
use crate::contract;
use crate::durable_journal::{
    canonical_json_sha256, ActiveToolIntent, DurableTurnSlot, ParkReleaseOutcome,
    PendingToolIntent, ToolOutcomeRecord,
};
use crate::policy::StructuredModelError;
use crate::{
    ContextToolExt, ContextTurnExt, Message, ModelReply, Part, StepDecision, StreamChunk, ToolCall,
    ToolResult, TurnPark,
};
use impromptu_core::{
    has_pending_event, matches_event, matches_event_pattern, state_get, Context, Event, EventQueue,
    Preempted, TraceRecord,
};
use serde_json::{json, Value};
use std::collections::{hash_map::DefaultHasher, BTreeMap};
use std::hash::{Hash, Hasher};
use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

const COMPACTION_STATE_KEY: &str = "compaction";
const MAX_TZIF_BYTES: u64 = 64 * 1024;
const MAX_ZONE_LABEL_CHARS: usize = 8;
const MAX_ZONE_CACHE_ENTRIES: usize = 32;
const DEFAULT_TZDIR: &str = "/usr/share/zoneinfo";

#[derive(Debug, Clone)]
struct TzType {
    utoff: i64,
    isdst: bool,
    abbrev: String,
}

#[derive(Debug, Clone, Copy)]
struct PosixRule {
    month: u32,
    week: u32,
    weekday: u32,
    time_secs: i64,
}

#[derive(Debug, Clone)]
struct PosixTz {
    std_abbrev: String,
    std_utoff: i64,
    dst: Option<(String, i64, PosixRule, PosixRule)>,
}

#[derive(Debug, Clone)]
struct ParsedZone {
    transitions: Vec<i64>,
    type_indices: Vec<usize>,
    types: Vec<TzType>,
    footer: Option<PosixTz>,
}

impl ParsedZone {
    fn offset_at(&self, unix_secs: i64) -> Option<(i64, &str)> {
        if let Some(ref footer) = self.footer {
            if self.transitions.last().is_none_or(|&last| unix_secs > last) {
                return Some(footer.offset_at(unix_secs));
            }
        }
        let idx = self.transitions.partition_point(|&t| t <= unix_secs);
        let ty = if idx > 0 {
            self.types.get(*self.type_indices.get(idx - 1)?)?
        } else {
            self.types.iter().find(|t| !t.isdst).or_else(|| self.types.first())?
        };
        Some((ty.utoff, &ty.abbrev))
    }
}

impl PosixTz {
    fn offset_at(&self, unix_secs: i64) -> (i64, &str) {
        let Some((ref dst_abbrev, dst_utoff, start, end)) = self.dst else {
            return (self.std_utoff, &self.std_abbrev);
        };
        let year = split_unix_secs(unix_secs.saturating_add(self.std_utoff)).0;
        let start_utc = start.utc_secs(year, self.std_utoff);
        let end_utc = end.utc_secs(year, dst_utoff);
        let in_dst = if start_utc < end_utc {
            unix_secs >= start_utc && unix_secs < end_utc
        } else {
            unix_secs >= start_utc || unix_secs < end_utc
        };
        if in_dst {
            (dst_utoff, dst_abbrev)
        } else {
            (self.std_utoff, &self.std_abbrev)
        }
    }
}

impl PosixRule {
    fn utc_secs(self, year: i64, local_utoff: i64) -> i64 {
        let first_day = days_from_civil(year, self.month, 1);
        let first_wd = weekday_from_days(first_day);
        let offset = (self.weekday + 7 - first_wd) % 7;
        let mut day = 1 + offset + (self.week - 1) * 7;
        let dim = days_in_month(year, self.month);
        while day > dim {
            day -= 7;
        }
        days_from_civil(year, self.month, day)
            .saturating_mul(86_400)
            .saturating_add(self.time_secs)
            .saturating_sub(local_utoff)
    }
}

fn is_leap_year(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(y) => 29,
        2 => 28,
        _ => 30,
    }
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    (y + i64::from(m <= 2), m, d)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let m = u64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + u64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

fn weekday_from_days(z: i64) -> u32 {
    (z + 4).rem_euclid(7) as u32
}

fn split_unix_secs(secs: i64) -> (i64, u32, u32, u32, u32, u32, u32) {
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400) as u32;
    let (y, m, d) = civil_from_days(days);
    (y, m, d, weekday_from_days(days), sod / 3_600, (sod % 3_600) / 60, sod % 60)
}

fn clip_label(raw: &str) -> String {
    raw.chars().take(MAX_ZONE_LABEL_CHARS).collect()
}

fn parse_posix_abbrev(s: &str) -> Option<(String, &str)> {
    if let Some(rest) = s.strip_prefix('<') {
        let end = rest.find('>')?;
        let name = &rest[..end];
        if name.is_empty()
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-'))
        {
            return None;
        }
        return Some((clip_label(name), &rest[end + 1..]));
    }
    let end = s.bytes().position(|b| !b.is_ascii_alphabetic()).unwrap_or(s.len());
    (end >= 3).then(|| (clip_label(&s[..end]), &s[end..]))
}

fn parse_posix_hms(s: &str, max_hour: i64) -> Option<(i64, &str)> {
    let (sign, rest) = if let Some(r) = s.strip_prefix('-') {
        (-1i64, r)
    } else if let Some(r) = s.strip_prefix('+') {
        (1i64, r)
    } else {
        (1i64, s)
    };
    fn take_num(inp: &str) -> Option<(i64, &str)> {
        let n = inp.bytes().position(|b| !b.is_ascii_digit()).unwrap_or(inp.len());
        if n == 0 || n > 3 {
            return None;
        }
        Some((inp[..n].parse::<i64>().ok()?, &inp[n..]))
    }
    let (hh, mut rem) = take_num(rest)?;
    if hh > max_hour {
        return None;
    }
    let mut mm = 0i64;
    let mut ss = 0i64;
    if let Some(r) = rem.strip_prefix(':') {
        let (v, r2) = take_num(r)?;
        if v > 59 {
            return None;
        }
        mm = v;
        rem = r2;
        if let Some(r3) = rem.strip_prefix(':') {
            let (v2, r4) = take_num(r3)?;
            if v2 > 59 {
                return None;
            }
            ss = v2;
            rem = r4;
        }
    }
    Some((sign * (hh * 3_600 + mm * 60 + ss), rem))
}

fn parse_posix_rule(s: &str) -> Option<PosixRule> {
    let (date_part, time_secs) = match s.split_once('/') {
        Some((d, t)) => {
            let (secs, rem) = parse_posix_hms(t, 167)?;
            if !rem.is_empty() {
                return None;
            }
            (d, secs)
        }
        None => (s, 2 * 3_600),
    };
    let mut parts = date_part.strip_prefix('M')?.split('.');
    let month: u32 = parts.next()?.parse().ok()?;
    let week: u32 = parts.next()?.parse().ok()?;
    let weekday: u32 = parts.next()?.parse().ok()?;
    if parts.next().is_some()
        || !(1..=12).contains(&month)
        || !(1..=5).contains(&week)
        || weekday > 6
    {
        return None;
    }
    Some(PosixRule { month, week, weekday, time_secs })
}

fn parse_posix_tz(raw: &str) -> Option<PosixTz> {
    let (std_abbrev, rest) = parse_posix_abbrev(raw)?;
    let (std_west, rest) = parse_posix_hms(rest, 24)?;
    let std_utoff = -std_west;
    if rest.is_empty() {
        return Some(PosixTz { std_abbrev, std_utoff, dst: None });
    }
    let (dst_abbrev, rest) = parse_posix_abbrev(rest)?;
    let (dst_utoff, rest) = if rest.starts_with(',') {
        (std_utoff + 3_600, rest)
    } else {
        let (dst_west, r) = parse_posix_hms(rest, 24)?;
        (-dst_west, r)
    };
    let rules = rest.strip_prefix(',')?;
    let (start_s, end_s) = rules.split_once(',')?;
    let start = parse_posix_rule(start_s)?;
    let end = parse_posix_rule(end_s)?;
    Some(PosixTz { std_abbrev, std_utoff, dst: Some((dst_abbrev, dst_utoff, start, end)) })
}

fn read_be_u32(bytes: &[u8], off: usize) -> Option<usize> {
    let arr: [u8; 4] = bytes.get(off..off + 4)?.try_into().ok()?;
    Some(u32::from_be_bytes(arr) as usize)
}

fn parse_tzif_block(bytes: &[u8], off: usize, time_size: usize) -> Option<(u8, ParsedZone, usize)> {
    let hdr = bytes.get(off..off + 44)?;
    if &hdr[..4] != b"TZif" {
        return None;
    }
    let version = hdr[4];
    let isutcnt = read_be_u32(hdr, 20)?;
    let isstdcnt = read_be_u32(hdr, 24)?;
    let leapcnt = read_be_u32(hdr, 28)?;
    let timecnt = read_be_u32(hdr, 32)?;
    let typecnt = read_be_u32(hdr, 36)?;
    let charcnt = read_be_u32(hdr, 40)?;
    if typecnt == 0 {
        return None;
    }
    let mut pos = off + 44;
    let take = |p: &mut usize, len: usize| -> Option<&[u8]> {
        let end = p.checked_add(len)?;
        let slice = bytes.get(*p..end)?;
        *p = end;
        Some(slice)
    };
    let tr_bytes = take(&mut pos, timecnt.checked_mul(time_size)?)?;
    let idx_bytes = take(&mut pos, timecnt)?;
    let ty_bytes = take(&mut pos, typecnt.checked_mul(6)?)?;
    let ch_bytes = take(&mut pos, charcnt)?;
    let _ = take(&mut pos, leapcnt.checked_mul(time_size + 4)?)?;
    let _ = take(&mut pos, isstdcnt)?;
    let _ = take(&mut pos, isutcnt)?;

    let mut transitions = Vec::with_capacity(timecnt);
    for chunk in tr_bytes.chunks_exact(time_size) {
        let ts = if time_size == 8 {
            i64::from_be_bytes(chunk.try_into().ok()?)
        } else {
            i64::from(i32::from_be_bytes(chunk.try_into().ok()?))
        };
        transitions.push(ts);
    }
    let mut type_indices = Vec::with_capacity(timecnt);
    for &b in idx_bytes {
        let i = b as usize;
        if i >= typecnt {
            return None;
        }
        type_indices.push(i);
    }
    let mut types = Vec::with_capacity(typecnt);
    for chunk in ty_bytes.as_chunks::<6>().0 {
        let utoff = i64::from(i32::from_be_bytes(chunk[..4].try_into().ok()?));
        let isdst = chunk[4] != 0;
        let desig = chunk[5] as usize;
        let tail = ch_bytes.get(desig..)?;
        let nul = tail.iter().position(|&b| b == 0).unwrap_or(tail.len());
        let abbrev = clip_label(std::str::from_utf8(&tail[..nul]).ok()?);
        types.push(TzType { utoff, isdst, abbrev });
    }
    Some((version, ParsedZone { transitions, type_indices, types, footer: None }, pos))
}

fn parse_tzif(bytes: &[u8]) -> Option<ParsedZone> {
    let (ver, v1, end1) = parse_tzif_block(bytes, 0, 4)?;
    if matches!(ver, b'2'..=b'4') {
        let (_, mut v2, end2) = parse_tzif_block(bytes, end1, 8)?;
        if let Some(tail) = bytes.get(end2..) {
            if let Ok(s) = std::str::from_utf8(tail) {
                if let Some(inner) = s.strip_prefix('\n').and_then(|r| r.split('\n').next()) {
                    if !inner.is_empty() {
                        v2.footer = parse_posix_tz(inner);
                    }
                }
            }
        }
        return Some(v2);
    }
    Some(v1)
}

fn is_utc_zone(zone: &str) -> bool {
    matches!(
        zone.trim().to_ascii_uppercase().as_str(),
        "UTC" | "ETC/UTC" | "UCT" | "ETC/UCT" | "GMT" | "ETC/GMT" | "Z"
    )
}

fn load_zone_from_dir(dir: &str, zone: &str) -> Option<ParsedZone> {
    let valid = validate_timezone(zone).ok()?;
    let path = PathBuf::from(dir).join(&valid);
    let file = std::fs::File::open(&path).ok()?;
    let mut buf = Vec::new();
    file.take(MAX_TZIF_BYTES + 1).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > MAX_TZIF_BYTES {
        return None;
    }
    parse_tzif(&buf)
}

type ZoneCache = BTreeMap<(String, String), Option<ParsedZone>>;

fn cached_zone(zone: &str) -> Option<ParsedZone> {
    static CACHE: OnceLock<Mutex<ZoneCache>> = OnceLock::new();
    let dir = std::env::var("TZDIR")
        .ok()
        .map(|d| d.trim().to_string())
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| DEFAULT_TZDIR.to_string());
    let key = (dir.clone(), zone.trim().to_string());
    let cache = CACHE.get_or_init(|| Mutex::new(BTreeMap::new()));
    if let Some(entry) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return entry.clone();
    }
    let loaded = load_zone_from_dir(&dir, zone);
    if loaded.is_none() {
        eprintln!("[turn] timezone {zone:?} unavailable under {dir}; falling back to UTC stamp");
    }
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    if guard.len() >= MAX_ZONE_CACHE_ENTRIES {
        guard.clear();
    }
    guard.insert(key, loaded.clone());
    loaded
}

fn format_stamp_with_zone(unix_secs: i64, zone: Option<&ParsedZone>) -> String {
    const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] =
        ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let (y, m, d, _, hh, mm, ss) = split_unix_secs(unix_secs);
    let utc = format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}Z");
    let Some((utoff, label)) = zone.and_then(|z| z.offset_at(unix_secs)) else {
        return format!("{utc} (UTC)");
    };
    let Some(local_secs) = unix_secs.checked_add(utoff) else {
        return format!("{utc} (UTC)");
    };
    let (_, lm, ld, lwd, lhh, lmm, _) = split_unix_secs(local_secs);
    let hour12 = match lhh % 12 {
        0 => 12,
        h => h,
    };
    let ampm = if lhh < 12 { "AM" } else { "PM" };
    let shown_label = if label.is_empty() { DEFAULT_TIMEZONE } else { label };
    format!(
        "{utc} ({} {} {ld}, {hour12}:{lmm:02} {ampm} {shown_label})",
        WEEKDAYS[lwd as usize],
        MONTHS[(lm.clamp(1, 12) - 1) as usize],
    )
}

fn format_now_stamp_at(unix_secs: i64, zone: &str) -> String {
    if is_utc_zone(zone) {
        return format_stamp_with_zone(unix_secs, None);
    }
    let parsed = cached_zone(zone);
    format_stamp_with_zone(unix_secs, parsed.as_ref())
}

const WIRE_NOW_GRANULARITY_SECS: i64 = 60;

fn current_now_stamp(zone: &str) -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0);
    format_now_stamp_at(secs, zone)
}

fn current_wire_now_stamp_at(unix_secs: i64, zone: &str) -> String {
    let floored = unix_secs - unix_secs.rem_euclid(WIRE_NOW_GRANULARITY_SECS);
    format_now_stamp_at(floored, zone)
}

fn current_wire_now_stamp(zone: &str) -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0);
    current_wire_now_stamp_at(secs, zone)
}

fn is_now_stamp_line(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("now: ") else {
        return false;
    };
    let b = rest.as_bytes();
    if b.len() < 23 || !rest.ends_with(')') {
        return false;
    }
    let digits = [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18];
    digits.iter().all(|&i| b[i].is_ascii_digit())
        && b[4] == b'-'
        && b[7] == b'-'
        && b[10] == b'T'
        && b[13] == b':'
        && b[16] == b':'
        && &b[19..22] == b"Z ("
}

fn append_now_stamp_line(text: &str, stamp: &str) -> String {
    let line = format!("now: {stamp}");
    if text.is_empty() {
        return line;
    }
    if let Some((head, tail)) = text.rsplit_once('\n') {
        if is_now_stamp_line(tail) {
            return format!("{head}\n{line}");
        }
    } else if is_now_stamp_line(text) {
        return line;
    }
    format!("{text}\n{line}")
}

/// Returns a transient copy of `msgs` with `now: <UTC> (<tz>)` appended to the trailing `user`
/// turn/tool-result envelope only. Never mutates `system` messages, `ToolResult::output`, or
/// persisted `TurnState::messages` (preserving KV-frozen `system_prompt` and replay determinism).
fn stamp_wire_messages(msgs: &[Message], stamp: &str) -> Vec<Message> {
    let mut out = msgs.to_vec();
    if let Some(last) = out.last_mut().filter(|m| m.role == "user") {
        if last.parts.is_empty() {
            last.content = append_now_stamp_line(&last.content, stamp);
        } else if let Some(Part::Text { text }) = last.parts.last_mut() {
            *text = append_now_stamp_line(text, stamp);
        } else {
            last.parts.push(Part::Text { text: format!("now: {stamp}") });
        }
    }
    out
}

fn compaction_progress_notice(since_progress: u32, limit: u32) -> Option<String> {
    if limit == 0 || since_progress == 0 || since_progress >= limit {
        return None;
    }
    let remaining = limit - since_progress;
    Some(format!(
        "[context compacted: {since_progress}/{limit} without write progress in this turn; \
         {remaining} remaining before abort — avoid bulk re-reading elided files; \
         record findings or edit incrementally]"
    ))
}

struct StepBudgetSnapshot {
    step: u64,
    max_steps: u32,
    compacted_this_step: bool,
    has_file_write_tool: bool,
    file_writes_in_turn: u32,
    steps_since_write: u32,
}

fn step_budget_notice(s: StepBudgetSnapshot) -> Option<String> {
    const MIN_PACED_MAX_STEPS: u64 = 8;
    let max = u64::from(s.max_steps);
    if max < MIN_PACED_MAX_STEPS || s.step <= 1 || s.step > max {
        return None;
    }
    let remaining = max.saturating_sub(s.step);
    let final_window_start = max.saturating_mul(9).div_ceil(10).max(max.saturating_sub(10));
    if s.step >= final_window_start {
        let guidance = match remaining {
            0 => {
                "final model step; do not call tools (any tool call aborts the turn at the step \
                 cap after running) — reply with a concise checkpoint summary of completed work, \
                 saved state, and next steps"
            }
            1 => {
                "last step for tool calls; checkpoint in-flight work and record status/handoff \
                 now, then finish with a text-only reply on the final step"
            }
            _ => {
                "stop opening new exploration; checkpoint in-flight work, verify minimally, and \
                 finish cleanly"
            }
        };
        return Some(format!(
            "[turn step budget: step {}/{max} ({remaining} remaining before hard abort) — {guidance}]",
            s.step
        ));
    }
    let half_step = max.div_ceil(2);
    let three_quarter_step = max.saturating_mul(3).div_ceil(4);
    // Cap the non-write drift threshold at 25 steps so raising max_steps_per_turn does not delay
    // early nudges on long read-only streaks.
    let drift_interval = (max / 4).clamp(4, 25);
    let drift_stride = (drift_interval / 2).max(2);
    let since_write = u64::from(s.steps_since_write);
    let read_drift = since_write >= drift_interval
        && (since_write == drift_interval || (since_write - drift_interval) % drift_stride == 0);
    let no_edit_half = s.has_file_write_tool && s.file_writes_in_turn == 0 && s.step >= half_step;
    if no_edit_half
        && (s.step == half_step
            || s.step == three_quarter_step
            || s.compacted_this_step
            || read_drift)
    {
        return Some(format!(
            "[turn step budget: step {}/{max} ({remaining} remaining; 0 file edits so far) — \
             avoid further bulk reading; apply incremental edits now or conclude with findings]",
            s.step
        ));
    }
    if read_drift {
        return Some(format!(
            "[turn step budget: step {}/{max} ({remaining} remaining; {} steps without write progress) — \
             shift from reading to incremental edits, record findings, or conclude]",
            s.step, s.steps_since_write
        ));
    }
    if s.step == three_quarter_step {
        return Some(format!(
            "[turn step budget: step {}/{max} ({remaining} remaining) — \
             converge on remaining edits, verification, and handoff]",
            s.step
        ));
    }
    if s.compacted_this_step {
        return Some(format!(
            "[turn step budget: step {}/{max} ({remaining} remaining after context compaction)]",
            s.step
        ));
    }
    None
}

fn append_wire_user_notice(msgs: &mut [Message], notice: &str) {
    let Some(last) = msgs.last_mut().filter(|m| m.role == "user") else {
        return;
    };
    let push_line = |dst: &mut String| {
        if !dst.is_empty() && !dst.ends_with('\n') {
            dst.push('\n');
        }
        dst.push_str(notice);
    };
    if last.parts.is_empty() {
        push_line(&mut last.content);
    } else if let Some(Part::Text { text }) = last.parts.last_mut() {
        push_line(text);
    } else {
        last.parts.push(Part::Text { text: notice.to_string() });
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ResumedTools {
    pub completed: Vec<(usize, ToolResult)>,
    pub pending: Vec<(usize, ToolCall)>,
    pub attempt: u32,
}

#[derive(Debug, Clone)]
pub(crate) enum ParkedResume {
    ModelCall { attempt: u32 },
    ToolExec(ResumedTools),
    TurnRetry,
}

#[derive(Debug, Clone)]
pub(crate) struct ParkedStep {
    pub park: TurnPark,
    pub parked_at: Instant,
    pub deadline: Option<Instant>,
    pub resume: ParkedResume,
}

pub(crate) fn match_wake_event<'a>(wake_on: &[String], ev: &'a Event) -> Option<&'a str> {
    if wake_on.iter().any(|pat| matches_event_pattern(pat, &ev.kind)) {
        return Some(ev.kind.as_str());
    }
    if ev.kind == "store.event" {
        if let Some(relayed) = ev.payload["kind"].as_str().filter(|s| !s.is_empty()) {
            if wake_on.iter().any(|pat| matches_event_pattern(pat, relayed)) {
                return Some(relayed);
            }
        }
    }
    None
}

impl ParkedStep {
    pub(crate) fn matched_wake<'a>(&self, ev: &'a Event) -> Option<&'a str> {
        match_wake_event(&self.park.wake_on, ev)
    }

    pub(crate) fn stagger_for(&self, wake_event: &str) -> Option<u64> {
        let jitter = self.park.jitter_ms.filter(|&ms| ms > 0)?;
        if self.park.jitter_on.is_empty()
            || self.park.jitter_on.iter().any(|pat| matches_event_pattern(pat, wake_event))
        {
            Some(jitter)
        } else {
            None
        }
    }
}

pub(crate) struct TurnCursor {
    pub q: EventQueue,
    pub stop: CancellationToken,
    pub num: Option<u64>,
    pub step: u64,
    pub text: String,
    pub source: String,
    pub trigger_kind: String,
    pub parked: Option<ParkedStep>,
    pub resume_model: Option<u32>,
    pub resume_tools: Option<ResumedTools>,
    pub turn_error_retries: u32,
    pub compactions_in_turn: u32,
    pub compactions_since_progress: u32,
    pub last_seen_compaction_count: Option<u64>,
    pub file_writes_in_turn: u32,
    pub steps_since_write: u32,
    pub last_tool_batch_sig: Option<u64>,
    pub identical_tool_streak: u32,
    pub conversation_automations: Option<String>,
}

impl TurnCursor {
    pub(crate) fn reset_turn_guards(&mut self, baseline_compaction_count: Option<u64>) {
        self.compactions_in_turn = 0;
        self.compactions_since_progress = 0;
        self.last_seen_compaction_count = baseline_compaction_count;
        self.file_writes_in_turn = 0;
        self.steps_since_write = 0;
        self.last_tool_batch_sig = None;
        self.identical_tool_streak = 0;
        self.conversation_automations = None;
    }

    pub(crate) fn flush_partial_tool_results(&mut self, ctx: &mut Context) {
        let mut completed = Vec::new();
        if let Some(ps) = self.parked.take() {
            if let ParkedResume::ToolExec(rt) = ps.resume {
                completed.extend(rt.completed);
            }
        }
        if let Some(rt) = self.resume_tools.take() {
            completed.extend(rt.completed);
        }
        self.resume_model = None;
        if !completed.is_empty() {
            completed.sort_by_key(|(idx, _)| *idx);
            let results: Vec<ToolResult> = completed.into_iter().map(|(_, r)| r).collect();
            ctx.update_turn_state(|s| {
                Arc::make_mut(&mut s.messages).push(Message {
                    role: "user".into(),
                    results,
                    ..Default::default()
                });
            });
        }
    }
}

pub(crate) fn reset_step_queue(q: &EventQueue, push_model_call: bool) {
    q.retain(|e| {
        !matches!(e.kind.as_str(), contract::MODEL_CALL_EVENT | contract::TOOL_EXEC_EVENT)
    });
    if push_model_call {
        q.push(Event::new(contract::MODEL_CALL_EVENT, Value::Null));
    }
}

pub(crate) async fn sleep_preemptible(
    ctx: &Context,
    q: &EventQueue,
    stop: &CancellationToken,
    after_ms: Option<u64>,
) -> Result<(), Preempted> {
    if let Some(ms) = after_ms.filter(|&m| m > 0) {
        ctx.race_preempt(q, stop, tokio::time::sleep(Duration::from_millis(ms))).await?;
    }
    Ok(())
}

pub(crate) async fn enter_park(
    ctx: &mut Context,
    t: &mut TurnCursor,
    park: TurnPark,
    resume: ParkedResume,
) {
    let Some(num) = t.num else { return };
    reset_step_queue(&t.q, false);
    let now = Instant::now();
    let deadline = park.wake_after_ms.map(|ms| now + Duration::from_millis(ms));
    let pl = serde_json::to_value(contract::TurnParkedPayload {
        turn: num,
        step: t.step,
        reason: park.reason.clone(),
        wake_on: park.wake_on.clone(),
        wake_after_ms: park.wake_after_ms,
        jitter_ms: park.jitter_ms,
        jitter_on: park.jitter_on.clone(),
    })
    .expect("TurnParkedPayload serializes cleanly");
    t.parked = Some(ParkedStep { park, parked_at: now, deadline, resume });
    let _ = ctx
        .dispatch_turn_event(Event::new(contract::TURN_PARKED_EVENT, pl), num, &t.q, &t.stop)
        .await;
    if let Some(slot) = ctx.extensions.get::<DurableTurnSlot>() {
        if let Some(ref ps) = t.parked {
            if let Ok(ParkReleaseOutcome::SignalArrived(signals)) = slot
                .0
                .park_turn(t.step, &ps.park.reason, &ps.park.wake_on, ps.park.wake_after_ms)
                .await
            {
                if let Some(sig) = signals.first() {
                    let ev_kind = ps
                        .park
                        .wake_on
                        .first()
                        .filter(|pat| matches_event_pattern(pat, sig.signal_kind.as_str()))
                        .map_or_else(|| sig.signal_kind.as_str().to_string(), |_| sig.signal_kind.as_str().to_string());
                    t.q.push(Event::new(ev_kind, sig.payload.clone()));
                }
            }
        }
    }
}

pub(crate) async fn resume_park(
    ctx: &mut Context,
    t: &mut TurnCursor,
    wake_source: &str,
    wake_event: Option<&str>,
) -> Result<(), Preempted> {
    let (Some(num), Some(ps)) = (t.num, t.parked.take()) else {
        return Ok(());
    };
    if let Some(slot) = ctx.extensions.get::<DurableTurnSlot>() {
        if let Err(err) = slot.0.resume_from_park(t.step, wake_event).await {
            t.parked = Some(ps);
            eprintln!("[turn] durable resume_from_park failed: {err}");
            return Ok(());
        }
    }
    if wake_source == "event" {
        if let Some(ms) = wake_event.and_then(|ek| ps.stagger_for(ek)) {
            if let Err(pre) = sleep_preemptible(ctx, &t.q, &t.stop, Some(ms)).await {
                t.parked = Some(ps);
                return Err(pre);
            }
        }
    }
    let parked_ms = ps.parked_at.elapsed().as_millis() as u64;
    let pl = serde_json::to_value(contract::TurnResumedPayload {
        turn: num,
        step: t.step,
        reason: ps.park.reason,
        wake_source: wake_source.to_string(),
        wake_event: wake_event.map(str::to_string),
        parked_ms,
    })
    .expect("TurnResumedPayload serializes cleanly");
    let _ = ctx
        .dispatch_turn_event(Event::new(contract::TURN_RESUMED_EVENT, pl), num, &t.q, &t.stop)
        .await;
    match ps.resume {
        ParkedResume::ModelCall { attempt } => {
            t.resume_model = Some(attempt);
            reset_step_queue(&t.q, true);
        }
        ParkedResume::ToolExec(rt) => {
            t.last_tool_batch_sig = None;
            t.identical_tool_streak = 0;
            t.resume_tools = Some(rt);
            reset_step_queue(&t.q, false);
            t.q.push(Event::new(contract::TOOL_EXEC_EVENT, Value::Null));
        }
        ParkedResume::TurnRetry => {
            reset_step_queue(&t.q, true);
        }
    }
    Ok(())
}

pub(crate) async fn emit_tr(
    ctx: &mut Context,
    t: &TurnCursor,
    k: &str,
    i: Value,
    o: Value,
    ms: u64,
) {
    let seq = t.num.unwrap_or_else(|| ctx.turn_state().turns);
    ctx.emit_trace_event(&t.q, &t.stop, TraceRecord { kind: k, seq, input: i, output: o, ms })
        .await;
}

/// Emits a trace record using a fresh uncancelled token so shutdown/preemption tape framing
/// still reaches non-lossy out-of-process recorders (such as `oop.tape`) after `t.stop` fires.
pub(crate) async fn emit_tr_uncancelled(
    ctx: &mut Context,
    q: &EventQueue,
    seq: u64,
    k: &str,
    i: Value,
    o: Value,
) {
    let uncancelled = CancellationToken::new();
    ctx.emit_trace_event(q, &uncancelled, TraceRecord { kind: k, seq, input: i, output: o, ms: 0 })
        .await;
}

pub(crate) async fn emit_repaired_tool_traces(
    ctx: &mut Context,
    q: &EventQueue,
    seq: u64,
    repaired: &[(ToolCall, ToolResult)],
) {
    for (call, res) in repaired {
        emit_tr_uncancelled(ctx, q, seq, "tool", json!(call), json!(res)).await;
    }
}

/// Typed terminal outcome for a single turn inside `finish_turn`.
///
/// Structurally separates plugin-initiated turn denials / step aborts (which record a
/// deterministic `role="model"` message in `ctx.state.messages`) from provider/config failures
/// (which must not poison persisted conversation history with `[model error: ...]` turns).
pub(crate) enum TurnOutcome {
    Completed(String),
    Denied { plugin: String, reason: String, payload: Value, message: String },
    StepAborted(String),
    Failure(String),
}

struct ModelAttempt {
    reply: Result<ModelReply, String>,
    ms: u64,
    ttft_ms: Option<u64>,
}

async fn invoke_model_attempt(
    ctx: &mut Context,
    t: &TurnCursor,
    num: u64,
    msgs: &[Message],
    specs: &[Value],
    effort: Option<crate::ReasoningEffort>,
    deadline: crate::StreamDeadline,
) -> Result<ModelAttempt, Preempted> {
    let Some(model) = ctx.model() else {
        return Ok(ModelAttempt {
            reply: Err("no model configured on Context".into()),
            ms: 0,
            ttft_ms: None,
        });
    };
    let (t0, mut ttft) = (Instant::now(), None);
    let cbs: Vec<_> = ctx
        .funcs
        .iter()
        .filter(|f| matches_event(&f.on, "model.chunk") || matches_event(&f.on, "model.thought"))
        .cloned()
        .collect();
    let (state, snap, (tx, rx)) =
        (ctx.state_fn(), ctx.snap_with_stop(&t.stop), tokio::sync::mpsc::unbounded_channel());
    let run = async {
        let activity = crate::StreamActivity::default();
        let call_cancel = t.stop.child_token();
        let mut on_c = |c: StreamChunk| {
            if !c.is_empty() {
                ttft.get_or_insert_with(|| t0.elapsed().as_millis() as u64);
                activity.touch();
            }
            if !cbs.is_empty() {
                let _ = tx.send(c);
            }
        };
        let res = match crate::run_with_stream_deadline(
            deadline,
            &activity,
            model.complete_with_effort(msgs, specs, effort, call_cancel.clone(), &mut on_c),
        )
        .await
        {
            Ok(reply) => reply,
            Err(timeout_err) => {
                call_cancel.cancel();
                Err(timeout_err.format_structured())
            }
        };
        drop(tx);
        res
    };
    let drain = crate::plugin::drain_model_stream(&cbs, rx, num, t.step, &snap, &state, &t.q);
    let (reply, outs) = ctx.race_preempt(&t.q, &t.stop, async { tokio::join!(run, drain) }).await?;
    let ms = t0.elapsed().as_millis() as u64;
    for (_name, o) in outs {
        let _ = ctx.apply_turn_output(o, &t.q).await;
    }
    Ok(ModelAttempt { reply, ms, ttft_ms: ttft })
}

fn resolve_turn_model_id(ctx: &Context) -> Option<String> {
    let st = ctx.turn_state();
    let from_hint = st
        .plugin_state
        .get("model_hint")
        .and_then(|v| v.get("model"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    if from_hint.is_some() {
        return from_hint;
    }
    if let Some(mid) = ctx
        .extensions
        .get::<crate::plugin::ActiveModelSlot>()
        .and_then(|s| s.get())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        return Some(mid);
    }
    ctx.model().and_then(|m| m.model_id()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

enum ModelPreCallAction {
    Proceed,
    Retry,
    Exit(Option<TurnOutcome>),
}

fn resolve_turn_token_job(ctx: &Context, cfg: &TurnConfig) -> Option<crate::TokenJob> {
    if let Some(tj) = cfg.token_job {
        return Some(tj);
    }
    ctx.trusted()
        .get("token_job")
        .and_then(Value::as_str)
        .and_then(|raw| crate::TokenJob::parse(raw).ok())
}

fn stamp_job_and_effort(
    obj: &mut Value,
    token_job: Option<crate::TokenJob>,
    effort: Option<crate::ReasoningEffort>,
) {
    if let Some(tj) = token_job {
        obj["token_job"] = json!(tj.as_str());
    }
    if let Some(ef) = effort {
        obj["effort"] = json!(ef.as_str());
    }
}

async fn handle_model_call_decision(
    ctx: &mut Context,
    t: &mut TurnCursor,
    num: u64,
    attempt: u32,
    pre_call_retries: &mut u32,
    cfg: &TurnConfig,
    token_job: Option<crate::TokenJob>,
) -> Result<ModelPreCallAction, Preempted> {
    let mut mc_pl = json!({
        "turn": num,
        "step": t.step,
        "attempt": attempt,
        "now": current_now_stamp(&cfg.timezone),
    });
    if let Some(mid) = resolve_turn_model_id(ctx) {
        mc_pl["model"] = json!(mid);
    }
    stamp_job_and_effort(&mut mc_pl, token_job, cfg.effort);
    let mc_dir = match ctx
        .dispatch_turn_event(
            Event::new(contract::MODEL_CALL_EVENT, mc_pl.clone()),
            num,
            &t.q,
            &t.stop,
        )
        .await
    {
        Ok(dir) => dir,
        Err((plugin, reason)) => {
            return Ok(ModelPreCallAction::Exit(Some(TurnOutcome::Denied {
                message: format!("[model call blocked by {plugin}: {reason}]"),
                plugin,
                reason,
                payload: mc_pl,
            })));
        }
    };
    if has_pending_event(&t.q, |e| e.kind == "shutdown" && e.priority > 0) {
        return Ok(ModelPreCallAction::Exit(None));
    }
    match mc_dir.decision {
        Some(StepDecision::Fail { reason }) => {
            let err = reason.unwrap_or_else(|| "model call failed".into());
            let mut sd = json!({"turn": num, "step": t.step, "error": &err, "ms": 0});
            stamp_job_and_effort(&mut sd, token_job, cfg.effort);
            let _ = ctx.dispatch_turn_event(Event::new("step.done", sd), num, &t.q, &t.stop).await;
            Ok(ModelPreCallAction::Exit(Some(TurnOutcome::Failure(format!(
                "[model error: {err}]"
            )))))
        }
        Some(StepDecision::Park(park)) => {
            enter_park(ctx, t, park, ParkedResume::ModelCall { attempt }).await;
            Ok(ModelPreCallAction::Exit(None))
        }
        Some(StepDecision::Retry { after_ms }) if *pre_call_retries < MAX_STEP_DECISION_RETRIES => {
            *pre_call_retries += 1;
            sleep_preemptible(ctx, &t.q, &t.stop, after_ms).await?;
            Ok(ModelPreCallAction::Retry)
        }
        Some(StepDecision::Retry { .. }) => {
            let err = format!("model.call retry limit ({MAX_STEP_DECISION_RETRIES}) exceeded");
            let mut sd = json!({"turn": num, "step": t.step, "error": &err, "ms": 0});
            stamp_job_and_effort(&mut sd, token_job, cfg.effort);
            let _ = ctx.dispatch_turn_event(Event::new("step.done", sd), num, &t.q, &t.stop).await;
            Ok(ModelPreCallAction::Exit(Some(TurnOutcome::Failure(format!(
                "[model error: {err}]"
            )))))
        }
        None => Ok(ModelPreCallAction::Proceed),
    }
}

enum ModelErrorAction {
    Retry,
    Exit(Option<TurnOutcome>),
}

struct ModelErrorCtx {
    num: u64,
    err: String,
    ms: u64,
    active_model: Option<String>,
    max_retries: u32,
    explicit_retries: bool,
    token_job: Option<crate::TokenJob>,
    effort: Option<crate::ReasoningEffort>,
}

struct ModelAttemptCounters {
    attempt: u32,
    step_retries: u32,
    pre_call_retries: u32,
}

async fn handle_model_error_decision(
    ctx: &mut Context,
    t: &mut TurnCursor,
    info: ModelErrorCtx,
    counters: &mut ModelAttemptCounters,
) -> Result<ModelErrorAction, Preempted> {
    let ModelErrorCtx {
        num,
        err,
        ms,
        active_model,
        max_retries,
        explicit_retries,
        token_job,
        effort,
    } = info;
    let structured = StructuredModelError::parse_from_error(&err);
    let mut me_pl = json!({
        "turn": num,
        "step": t.step,
        "error": &err,
        "ms": ms,
        "attempt": counters.attempt,
        "attempt_idx": counters.attempt,
        "is_retry": counters.attempt > 0,
        "max_retries": max_retries,
        "retryable": structured.retryable,
    });
    if let Some(ref mid) = active_model {
        me_pl["model"] = json!(mid);
    }
    if let Some(status) = structured.status {
        me_pl["status"] = json!(status);
    }
    if let Some(ra) = structured.retry_after_ms {
        me_pl["retry_after_ms"] = json!(ra);
    }
    if let Some(kind) = structured.error_kind {
        me_pl["error_kind"] = json!(kind);
    }
    stamp_job_and_effort(&mut me_pl, token_job, effort);
    let me_res = ctx
        .dispatch_turn_event(Event::new(contract::MODEL_ERROR_EVENT, me_pl), num, &t.q, &t.stop)
        .await;
    let model_switched = resolve_turn_model_id(ctx) != active_model;
    if has_pending_event(&t.q, |e| e.kind == "shutdown" && e.priority > 0) {
        return Ok(ModelErrorAction::Exit(None));
    }
    let mut final_err = err;
    if let Ok(dir) = me_res {
        match dir.decision {
            Some(StepDecision::Fail { reason: Some(r) }) => final_err = r,
            Some(StepDecision::Fail { reason: None }) => {}
            Some(StepDecision::Park(park)) => {
                enter_park(
                    ctx,
                    t,
                    park,
                    ParkedResume::ModelCall { attempt: counters.attempt.saturating_add(1) },
                )
                .await;
                return Ok(ModelErrorAction::Exit(None));
            }
            Some(StepDecision::Retry { after_ms }) => {
                let within_budget = if explicit_retries && !model_switched {
                    counters.attempt < max_retries
                } else {
                    counters.step_retries < MAX_STEP_DECISION_RETRIES
                };
                if within_budget {
                    sleep_preemptible(ctx, &t.q, &t.stop, after_ms).await?;
                    counters.attempt = counters.attempt.saturating_add(1);
                    counters.step_retries = counters.step_retries.saturating_add(1);
                    counters.pre_call_retries = 0;
                    return Ok(ModelErrorAction::Retry);
                }
            }
            None if dir.retry_hint() && counters.attempt < max_retries => {
                counters.attempt = counters.attempt.saturating_add(1);
                counters.step_retries = counters.step_retries.saturating_add(1);
                counters.pre_call_retries = 0;
                return Ok(ModelErrorAction::Retry);
            }
            None => {}
        }
    }
    let mut sd = json!({"turn": num, "step": t.step, "error": &final_err, "ms": ms});
    stamp_job_and_effort(&mut sd, token_job, effort);
    let _ = ctx.dispatch_turn_event(Event::new("step.done", sd), num, &t.q, &t.stop).await;
    Ok(ModelErrorAction::Exit(Some(TurnOutcome::Failure(format!("[model error: {final_err}]")))))
}

struct FinalizedAttempt<'a> {
    reply: ModelReply,
    ms: u64,
    ttft: Option<u64>,
    m_in: Value,
    attempt: u32,
    model: Option<String>,
    timezone: &'a str,
    token_job: Option<crate::TokenJob>,
    effort: Option<crate::ReasoningEffort>,
}

async fn finalize_model_reply(
    ctx: &mut Context,
    t: &mut TurnCursor,
    num: u64,
    done: FinalizedAttempt<'_>,
) -> Option<TurnOutcome> {
    let FinalizedAttempt {
        reply: mut r,
        ms,
        ttft,
        m_in,
        attempt: final_attempt,
        model: final_model,
        timezone,
        token_job,
        effort,
    } = done;
    (r.ms, r.ttft_ms) = (if r.ms == 0 { ms } else { r.ms }, r.ttft_ms.or(ttft));
    for (i, c) in r.calls.iter_mut().enumerate().filter(|(_, c)| c.id.is_empty()) {
        c.id = format!("call_{num}_{}_{i}", t.step);
    }
    emit_tr(ctx, t, "model", m_in, json!({"Ok": &r}), r.ms).await;
    let stamped_model = r
        .meta
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| {
            ctx.model()
                .and_then(|m| m.model_id())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .or(final_model);
    // Prefer a provider/env-qualified signature domain for `Message.model` when supplied,
    // leaving `model.done` / `step.done` / `reply.meta["model"]` on the catalog model ID.
    let message_model = r
        .meta
        .get("canonical_model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| stamped_model.clone());
    let now_stamp = current_now_stamp(timezone);
    let mut md = json!({
        "turn": num,
        "step": t.step,
        "attempt": final_attempt,
        "ms": r.ms,
        "ttft_ms": r.ttft_ms,
        "now": &now_stamp,
        "reply": &r,
    });
    if let Some(usage) = r.meta.get("usage") {
        md["usage"] = usage.clone();
    }
    if let Some(ref mid) = stamped_model {
        md["model"] = json!(mid);
    }
    stamp_job_and_effort(&mut md, token_job, effort);
    let _ = ctx.dispatch_turn_event(Event::new("model.done", md), num, &t.q, &t.stop).await;
    if !r.text.is_empty() {
        t.text = r.text.clone();
    }
    let mut m = Message::user(&r.text);
    m.role = "model".into();
    (m.thought, m.signature, m.calls, m.model) =
        (r.thought.clone(), r.signature.clone(), r.calls.clone(), message_model);
    ctx.update_turn_state(|s| Arc::make_mut(&mut s.messages).push(m));
    let mut sd = json!(&r);
    (sd["turn"], sd["step"], sd["attempt"], sd["now"], sd["reply"]) =
        (json!(num), json!(t.step), json!(final_attempt), json!(now_stamp), json!(&r));
    stamp_job_and_effort(&mut sd, token_job, effort);
    if let Err((_, e)) =
        ctx.dispatch_turn_event(Event::new("step.done", sd), num, &t.q, &t.stop).await
    {
        return Some(TurnOutcome::StepAborted(format!("[step aborted: {e}]")));
    }
    if r.calls.is_empty() {
        if let Some(slot) = ctx.extensions.get::<DurableTurnSlot>() {
            let _ = slot.0.commit_model_completed(t.step, Vec::new()).await;
        }
        return Some(TurnOutcome::Completed(r.text));
    }
    if let Some(slot) = ctx.extensions.get::<DurableTurnSlot>() {
        let doors = ctx.tool_doors();
        let replays = ctx.tool_replay_safeties();
        let pending_calls = r
            .calls
            .iter()
            .map(|c| PendingToolIntent {
                tool_call_id: c.id.clone(),
                tool_name: c.name.clone(),
                args_sha256: canonical_json_sha256(&c.args),
                recorded_door: doors.get(&c.name).copied().unwrap_or_default(),
                recorded_replay: replays.get(&c.name).copied().unwrap_or_default(),
                client_op_id: c
                    .args
                    .get("client_op_id")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            })
            .collect();
        if let Err(err) = slot.0.commit_model_completed(t.step, pending_calls).await {
            return Some(TurnOutcome::Failure(format!("[durable journal error: {err}]")));
        }
    }
    t.q.push(Event::new(contract::TOOL_EXEC_EVENT, json!(r.calls)));
    None
}

pub(crate) async fn read_compaction_count(ctx: &Context) -> Option<u64> {
    let live_state = ctx.state_fn();
    if let Ok(Some(v)) = state_get(&live_state, COMPACTION_STATE_KEY).await {
        if let Some(n) = v.get("compaction_count").and_then(Value::as_u64) {
            return Some(n);
        }
    }
    ctx.turn_state()
        .plugin_state
        .get(COMPACTION_STATE_KEY)
        .and_then(|v| v.get("compaction_count"))
        .and_then(Value::as_u64)
}

async fn record_compaction_delta_and_check(
    ctx: &Context,
    t: &mut TurnCursor,
    eff_cfg: &TurnConfig,
    num: u64,
    compacted_this_step: &mut bool,
) -> Option<TurnOutcome> {
    if let Some(cc) = read_compaction_count(ctx).await {
        let prev = t.last_seen_compaction_count.unwrap_or(0);
        if cc > prev {
            let delta = (cc - prev).min(u32::MAX as u64) as u32;
            t.compactions_in_turn = t.compactions_in_turn.saturating_add(delta);
            t.compactions_since_progress = t.compactions_since_progress.saturating_add(delta);
            *compacted_this_step = true;
        }
        t.last_seen_compaction_count = Some(cc);
    }
    if eff_cfg.max_compactions_per_turn > 0 {
        if t.compactions_since_progress >= eff_cfg.max_compactions_per_turn {
            return Some(TurnOutcome::StepAborted(format!(
                "[compaction thrash guard tripped: {} compaction(s) without write progress in turn {} (limit {})]",
                t.compactions_since_progress, num, eff_cfg.max_compactions_per_turn
            )));
        }
        let hard_cap = eff_cfg.max_compactions_per_turn.saturating_mul(4);
        if t.compactions_in_turn >= hard_cap {
            return Some(TurnOutcome::StepAborted(format!(
                "[compaction thrash guard tripped: {} total compaction(s) in turn {} reached hard ceiling {}]",
                t.compactions_in_turn, num, hard_cap
            )));
        }
    }
    None
}

fn is_file_write_tool(name: &str) -> bool {
    matches!(
        name,
        "edit_file"
            | "write_file"
            | "create_file"
            | "delete_file"
            | "patch_file"
            | "apply_patch"
            | "multi_edit"
            | "replace_file_content"
    )
}

fn is_write_progress_tool(name: &str) -> bool {
    is_file_write_tool(name)
        || matches!(
            name,
            "node_put"
                | "commit"
                | "store_reply"
                | "knowledge_create"
                | "knowledge_update"
                | "task_create"
                | "task_update"
                | "task_review"
                | "channel_post"
                | "channel_edit_post"
                | "post_message"
                | "log_note"
                | "note_decision"
                | "aux_publish"
                | "aux_update"
        )
}

fn hash_value_canonical<H: Hasher>(val: &Value, state: &mut H) {
    match val {
        Value::Null => 0u8.hash(state),
        Value::Bool(b) => {
            1u8.hash(state);
            b.hash(state);
        }
        Value::Number(n) => {
            2u8.hash(state);
            n.to_string().hash(state);
        }
        Value::String(s) => {
            3u8.hash(state);
            s.hash(state);
        }
        Value::Array(arr) => {
            4u8.hash(state);
            arr.len().hash(state);
            for item in arr {
                hash_value_canonical(item, state);
            }
        }
        Value::Object(map) => {
            5u8.hash(state);
            let mut entries: Vec<(&str, &Value)> =
                map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            entries.sort_unstable_by_key(|(k, _)| *k);
            entries.len().hash(state);
            for (k, v) in entries {
                k.hash(state);
                hash_value_canonical(v, state);
            }
        }
    }
}

fn hash_tool_batch(calls: &[ToolCall]) -> u64 {
    let mut h = DefaultHasher::new();
    calls.len().hash(&mut h);
    for c in calls {
        c.name.hash(&mut h);
        hash_value_canonical(&c.args, &mut h);
    }
    h.finish()
}

pub(crate) async fn step_model(
    ctx: &mut Context,
    t: &mut TurnCursor,
    seed_cfg: &TurnConfig,
    explicit_retries: bool,
) -> Result<Option<TurnOutcome>, Preempted> {
    let resumed_attempt = t.resume_model.take();
    let num = t.num.unwrap();
    if resumed_attempt.is_none() {
        let st_pre = ctx.turn_state();
        let live_pre = ctx.state_fn();
        let pre_cfg = match seed_cfg.effective_for_state_fn_or(&live_pre, Some(&st_pre)).await {
            Ok(c) => c,
            Err(e) => return Ok(Some(TurnOutcome::Failure(format!("[turn config error: {e}]")))),
        };
        if pre_cfg.max_steps_per_turn > 0 && t.step >= pre_cfg.max_steps_per_turn as u64 {
            return Ok(Some(TurnOutcome::StepAborted(format!(
                "[turn step cap reached: step {} exceeds max_steps_per_turn {}]",
                t.step + 1,
                pre_cfg.max_steps_per_turn
            ))));
        }
        t.step += 1;
        if let Err((_, r)) = ctx
            .dispatch_turn_event(
                Event::new(
                    "step.start",
                    json!({"turn": num, "step": t.step, "now": current_now_stamp(&pre_cfg.timezone)}),
                ),
                num,
                &t.q,
                &t.stop,
            )
            .await
        {
            return Ok(Some(TurnOutcome::StepAborted(format!("[step aborted: {r}]"))));
        }
    }
    ctx.apply_tool_policy_now();
    if has_pending_event(&t.q, |e| e.kind == "shutdown" && e.priority > 0) {
        return Ok(None);
    }
    let st_now = ctx.turn_state();
    let live_state = ctx.state_fn();
    let eff_cfg = match seed_cfg
        .effective_for_state_fn_or(&live_state, Some(&st_now))
        .await
        .and_then(|c| c.with_trusted_bounds(&ctx.trusted()))
    {
        Ok(c) => c,
        Err(e) => return Ok(Some(TurnOutcome::Failure(format!("[turn config error: {e}]")))),
    };
    let eff_token_job = resolve_turn_token_job(ctx, &eff_cfg);
    let eff_effort = eff_cfg.effort;
    let mut compacted_this_step = false;
    if let Some(abort) =
        record_compaction_delta_and_check(ctx, t, &eff_cfg, num, &mut compacted_this_step).await
    {
        return Ok(Some(abort));
    }
    let max_retries = eff_cfg.max_model_retries;
    let mut counters = ModelAttemptCounters {
        attempt: resumed_attempt.unwrap_or(0),
        step_retries: 0,
        pre_call_retries: 0,
    };
    let (r, ms, ttft, m_in, final_attempt, final_model) = loop {
        match handle_model_call_decision(
            ctx,
            t,
            num,
            counters.attempt,
            &mut counters.pre_call_retries,
            &eff_cfg,
            eff_token_job,
        )
        .await?
        {
            ModelPreCallAction::Proceed => {}
            ModelPreCallAction::Retry => continue,
            ModelPreCallAction::Exit(out) => return Ok(out),
        }
        // Re-check immediately after `model.call` hooks run so proactive in-step compaction
        // updates `compactions_since_progress` and trips/warns before this model invocation.
        if let Some(abort) =
            record_compaction_delta_and_check(ctx, t, &eff_cfg, num, &mut compacted_this_step).await
        {
            return Ok(Some(abort));
        }
        let active_model = resolve_turn_model_id(ctx);
        if ctx.model().is_none() {
            return Ok(Some(TurnOutcome::Failure("no model configured on Context".into())));
        }
        let cur = ctx.turn_state();
        let (msgs, specs) = (cur.messages.clone(), cur.tool_specs.clone());
        let has_file_write_tool =
            specs.iter().filter_map(|s| s["name"].as_str()).any(is_file_write_tool);
        let mut wire_msgs = stamp_wire_messages(&msgs, &current_wire_now_stamp(&eff_cfg.timezone));
        if let Some(ref sec) = t.conversation_automations {
            crate::turn::ensure_wire_conversation_automations(&mut wire_msgs, sec);
        }
        if let Some(notice) = compaction_progress_notice(
            t.compactions_since_progress,
            eff_cfg.max_compactions_per_turn,
        ) {
            append_wire_user_notice(&mut wire_msgs, &notice);
        }
        if let Some(notice) = step_budget_notice(StepBudgetSnapshot {
            step: t.step,
            max_steps: eff_cfg.max_steps_per_turn,
            compacted_this_step,
            has_file_write_tool,
            file_writes_in_turn: t.file_writes_in_turn,
            steps_since_write: t.steps_since_write,
        }) {
            append_wire_user_notice(&mut wire_msgs, &notice);
        }
        if let Some(slot) = ctx.extensions.get::<DurableTurnSlot>() {
            let req_sha = canonical_json_sha256(&json!({
                "turn": num,
                "step": t.step,
                "messages": *msgs,
            }));
            if let Err(err) = slot.0.commit_model_calling(t.step, Some(req_sha)).await {
                return Ok(Some(TurnOutcome::Failure(format!("[durable journal error: {err}]"))));
            }
        }
        let att = invoke_model_attempt(
            ctx,
            t,
            num,
            &wire_msgs,
            &specs,
            eff_effort,
            eff_cfg.stream_deadline(),
        )
        .await?;
        let names: Vec<_> = specs.iter().filter_map(|s| s["name"].as_str()).collect();
        let m_in = json!({"turn": num, "step": t.step, "messages": *msgs, "tools": names});
        match att.reply {
            Ok(r) => break (r, att.ms, att.ttft_ms, m_in, counters.attempt, active_model),
            Err(err) => {
                emit_tr(ctx, t, "model", m_in, json!({"Err": &err}), att.ms).await;
                let info = ModelErrorCtx {
                    num,
                    err,
                    ms: att.ms,
                    active_model,
                    max_retries,
                    explicit_retries,
                    token_job: eff_token_job,
                    effort: eff_effort,
                };
                match handle_model_error_decision(ctx, t, info, &mut counters).await? {
                    ModelErrorAction::Retry => {
                        if let Some(abort) = record_compaction_delta_and_check(
                            ctx,
                            t,
                            &eff_cfg,
                            num,
                            &mut compacted_this_step,
                        )
                        .await
                        {
                            return Ok(Some(abort));
                        }
                        continue;
                    }
                    ModelErrorAction::Exit(out) => return Ok(out),
                }
            }
        }
    };
    Ok(finalize_model_reply(
        ctx,
        t,
        num,
        FinalizedAttempt {
            reply: r,
            ms,
            ttft,
            m_in,
            attempt: final_attempt,
            model: final_model,
            timezone: &eff_cfg.timezone,
            token_job: eff_token_job,
            effort: eff_effort,
        },
    )
    .await)
}

fn push_completed_tool_results(ctx: &mut Context, mut completed: Vec<(usize, ToolResult)>) {
    if completed.is_empty() {
        return;
    }
    completed.sort_by_key(|(idx, _)| *idx);
    let results: Vec<ToolResult> = completed.into_iter().map(|(_, r)| r).collect();
    ctx.update_turn_state(|s| {
        Arc::make_mut(&mut s.messages).push(Message {
            role: "user".into(),
            results,
            ..Default::default()
        });
    });
}

struct ToolBatchOutcome {
    to_retry: Vec<(usize, ToolCall, ToolResult)>,
    to_park: Vec<(usize, ToolCall, ToolResult)>,
    retry_after_ms: Option<u64>,
    merged_park: Option<TurnPark>,
    fail_reason: Option<String>,
}

struct ToolBatchCtx<'a> {
    num: u64,
    attempt: u32,
    step_retries: u32,
    timezone: &'a str,
}

async fn classify_tool_batch(
    ctx: &mut Context,
    t: &TurnCursor,
    bctx: ToolBatchCtx<'_>,
    pending: Vec<(usize, ToolCall)>,
    batch_results: Vec<ToolResult>,
    completed: &mut Vec<(usize, ToolResult)>,
) -> ToolBatchOutcome {
    let ToolBatchCtx { num, attempt, step_retries, timezone } = bctx;
    let mut to_retry = Vec::new();
    let mut to_park = Vec::new();
    let mut retry_after_ms: Option<u64> = None;
    let mut merged_park: Option<TurnPark> = None;
    let mut fail_reason: Option<String> = None;
    for ((orig_idx, call), res) in pending.into_iter().zip(batch_results) {
        let Err(err_msg) = res.output.clone() else {
            completed.push((orig_idx, res));
            continue;
        };
        let te_pl = json!({
            "turn": num,
            "step": t.step,
            "attempt": attempt,
            "tool": &call.name,
            "call": &call,
            "error": &err_msg,
            "result": &res,
            "now": current_now_stamp(timezone),
        });
        let dec = ctx
            .dispatch_turn_event(Event::new(contract::TOOL_ERROR_EVENT, te_pl), num, &t.q, &t.stop)
            .await
            .ok()
            .and_then(|d| d.effective_decision());
        match dec {
            Some(StepDecision::Fail { reason }) => {
                if fail_reason.is_none() {
                    fail_reason = Some(reason.unwrap_or(err_msg));
                }
                completed.push((orig_idx, res));
            }
            Some(StepDecision::Park(park)) => {
                merged_park = Some(match merged_park {
                    Some(ref prev) => TurnPark::merge(prev, &park),
                    None => park,
                });
                to_park.push((orig_idx, call, res));
            }
            Some(StepDecision::Retry { after_ms }) if step_retries < MAX_STEP_DECISION_RETRIES => {
                retry_after_ms = match (retry_after_ms, after_ms) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (a, b) => a.or(b),
                };
                to_retry.push((orig_idx, call, res));
            }
            Some(StepDecision::Retry { .. }) | None => {
                completed.push((orig_idx, res));
            }
        }
    }
    ToolBatchOutcome { to_retry, to_park, retry_after_ms, merged_park, fail_reason }
}

pub(crate) async fn step_tools(
    ctx: &mut Context,
    t: &mut TurnCursor,
    seed_cfg: &TurnConfig,
    calls: Vec<ToolCall>,
) -> Result<Option<TurnOutcome>, Preempted> {
    let num = t.num.unwrap();
    let st_now = ctx.turn_state();
    let live_state = ctx.state_fn();
    let eff_cfg = match seed_cfg.effective_for_state_fn_or(&live_state, Some(&st_now)).await {
        Ok(c) => c,
        Err(e) => return Ok(Some(TurnOutcome::Failure(format!("[turn config error: {e}]")))),
    };
    let resumed = t.resume_tools.take();
    let is_pure_wait = !calls.is_empty() && calls.iter().all(|c| c.name == "wait");
    let batch_sig = (!calls.is_empty()).then(|| hash_tool_batch(&calls));
    let mut spin_limit = 0u32;
    if resumed.is_none() && !calls.is_empty() {
        spin_limit = eff_cfg.max_identical_tool_steps;
        if !is_pure_wait {
            let sig = batch_sig.unwrap();
            if t.last_tool_batch_sig == Some(sig) {
                t.identical_tool_streak = t.identical_tool_streak.saturating_add(1);
            } else {
                t.last_tool_batch_sig = Some(sig);
                t.identical_tool_streak = 1;
            }
            if spin_limit > 0 && t.identical_tool_streak >= spin_limit {
                let names: Vec<&str> = calls.iter().map(|c| c.name.as_str()).collect();
                return Ok(Some(TurnOutcome::StepAborted(format!(
                    "[tool spin guard tripped: repeated identical tool batch [{}] {} consecutive times (limit {})]",
                    names.join(", "),
                    t.identical_tool_streak,
                    spin_limit
                ))));
            }
        }
    }
    let (mut completed, mut pending, mut attempt) = match resumed {
        Some(rt) => (rt.completed, rt.pending, rt.attempt),
        None => (Vec::new(), calls.into_iter().enumerate().collect::<Vec<_>>(), 0u32),
    };
    let mut step_retries: u32 = 0;
    let mut batch_had_write = completed
        .iter()
        .any(|(_, res)| res.output.is_ok() && is_write_progress_tool(&res.name));
    loop {
        let batch_calls: Vec<ToolCall> = pending.iter().map(|(_, c)| c.clone()).collect();
        let durable_slot = ctx.extensions.get::<DurableTurnSlot>();
        let mut lease_guard = None;
        let exec_stop = if let Some(ref slot) = durable_slot {
            let doors = ctx.tool_doors();
            let replays = ctx.tool_replay_safeties();
            let fence = slot.0.current_fencing_token().await;
            let intents: Vec<ActiveToolIntent> = batch_calls
                .iter()
                .map(|c| {
                    let door = doors.get(&c.name).copied().unwrap_or_default();
                    let replay = replays
                        .get(&c.name)
                        .copied()
                        .unwrap_or_default()
                        .effective_for_door(door);
                    ActiveToolIntent {
                        tool_call_id: c.id.clone(),
                        tool_name: c.name.clone(),
                        args: c.args.clone(),
                        args_sha256: canonical_json_sha256(&c.args),
                        recorded_door: door,
                        recorded_replay: replay,
                        client_op_id: c
                            .args
                            .get("client_op_id")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        fencing_token: fence,
                    }
                })
                .collect();
            let child_stop = t.stop.child_token();
            match slot.0.begin_tool_intents(t.step, intents, child_stop.clone()).await {
                Ok(guard) => {
                    lease_guard = Some(guard);
                    child_stop
                }
                Err(err) => {
                    push_completed_tool_results(ctx, completed);
                    return Ok(Some(TurnOutcome::Failure(format!("[durable journal error: {err}]"))));
                }
            }
        } else {
            t.stop.clone()
        };
        let batch_results =
            match ctx.invoke_tools_checked(batch_calls, num, t.step, &t.q, &exec_stop).await {
                Ok(r) => r,
                Err(pre) => {
                    let lease_lost = lease_guard.as_ref().is_some_and(|g| g.was_lease_lost());
                    if let Some(g) = lease_guard.take() {
                        g.stop();
                    }
                    push_completed_tool_results(ctx, completed);
                    if lease_lost {
                        return Ok(Some(TurnOutcome::Failure(format!(
                            "[durable journal error: {}: lease renewal failed during tool execution]",
                            contract::E_LEASE_LOST
                        ))));
                    }
                    return Err(pre);
                }
            };
        let lease_lost = lease_guard.as_ref().is_some_and(|g| g.was_lease_lost());
        if let Some(g) = lease_guard.take() {
            g.stop();
        }
        if lease_lost {
            push_completed_tool_results(ctx, completed);
            return Ok(Some(TurnOutcome::Failure(format!(
                "[durable journal error: {}: lease lost before outcome commit]",
                contract::E_LEASE_LOST
            ))));
        }
        if let Some(ref slot) = durable_slot {
            let tainted = ctx.turn_state().tainted;
            let outcomes: Vec<ToolOutcomeRecord> = batch_results
                .iter()
                .map(|res| ToolOutcomeRecord {
                    tool_call_id: res.id.clone(),
                    tool_name: res.name.clone(),
                    outcome_ref: None,
                    ok: res.output.is_ok(),
                    output: res.output.clone(),
                    tainted,
                    error_code: None,
                })
                .collect();
            if let Err(err) = slot.0.commit_tool_outcomes(t.step, outcomes, tainted).await {
                push_completed_tool_results(ctx, completed);
                return Ok(Some(TurnOutcome::Failure(format!("[durable journal error: {err}]"))));
            }
        }
        for ((_, call), res) in pending.iter().zip(batch_results.iter()) {
            if res.output.is_ok() {
                if is_file_write_tool(&call.name) {
                    t.file_writes_in_turn = t.file_writes_in_turn.saturating_add(1);
                }
                if is_write_progress_tool(&call.name) {
                    t.compactions_since_progress = 0;
                    batch_had_write = true;
                }
            }
        }
        let wait_errored = is_pure_wait && batch_results.iter().any(|r| r.output.is_err());
        let batch = classify_tool_batch(
            ctx,
            t,
            ToolBatchCtx { num, attempt, step_retries, timezone: &eff_cfg.timezone },
            pending,
            batch_results,
            &mut completed,
        )
        .await;
        if let Some(reason) = batch.fail_reason {
            for (idx, _, r) in batch.to_park.into_iter().chain(batch.to_retry) {
                completed.push((idx, r));
            }
            push_completed_tool_results(ctx, completed);
            return Ok(Some(TurnOutcome::Failure(format!("[tool error: {reason}]"))));
        }
        if let Some(park) = batch.merged_park {
            let mut next_pending: Vec<(usize, ToolCall)> = batch
                .to_park
                .into_iter()
                .chain(batch.to_retry)
                .map(|(idx, c, _)| (idx, c))
                .collect();
            next_pending.sort_by_key(|(idx, _)| *idx);
            enter_park(
                ctx,
                t,
                park,
                ParkedResume::ToolExec(ResumedTools {
                    completed,
                    pending: next_pending,
                    attempt: attempt.saturating_add(1),
                }),
            )
            .await;
            return Ok(None);
        }
        if !batch.to_retry.is_empty() {
            if let Err(pre) = sleep_preemptible(ctx, &t.q, &t.stop, batch.retry_after_ms).await {
                push_completed_tool_results(ctx, completed);
                return Err(pre);
            }
            pending = batch.to_retry.into_iter().map(|(idx, c, _)| (idx, c)).collect();
            pending.sort_by_key(|(idx, _)| *idx);
            attempt = attempt.saturating_add(1);
            step_retries = step_retries.saturating_add(1);
            continue;
        }
        push_completed_tool_results(ctx, completed);
        if batch_had_write {
            t.steps_since_write = 0;
        } else if !is_pure_wait {
            t.steps_since_write = t.steps_since_write.saturating_add(1);
        }
        if is_pure_wait {
            if wait_errored {
                if let Some(sig) = batch_sig {
                    if t.last_tool_batch_sig == Some(sig) {
                        t.identical_tool_streak = t.identical_tool_streak.saturating_add(1);
                    } else {
                        t.last_tool_batch_sig = Some(sig);
                        t.identical_tool_streak = 1;
                    }
                    if spin_limit > 0 && t.identical_tool_streak >= spin_limit {
                        return Ok(Some(TurnOutcome::StepAborted(format!(
                            "[tool spin guard tripped: repeated identical tool batch [wait] {} consecutive error times (limit {})]",
                            t.identical_tool_streak, spin_limit
                        ))));
                    }
                }
            } else {
                t.last_tool_batch_sig = None;
                t.identical_tool_streak = 0;
            }
        }
        reset_step_queue(&t.q, true);
        return Ok(None);
    }
}

pub use impromptu_core::agent::model::repair_unmatched_tool_calls;
pub(crate) use impromptu_core::agent::model::repair_unmatched_tool_calls_collect;

#[cfg(test)]
mod tests {
    use super::*;

    fn build_slim_tzif_v2(std_utoff: i32, abbrev: &[u8], footer: &str) -> Vec<u8> {
        let mut out = Vec::new();
        let push_block = |buf: &mut Vec<u8>| {
            buf.extend_from_slice(b"TZif2");
            buf.extend_from_slice(&[0u8; 15]);
            for cnt in [0u32, 0, 0, 0, 1, (abbrev.len() + 1) as u32] {
                buf.extend_from_slice(&cnt.to_be_bytes());
            }
            buf.extend_from_slice(&std_utoff.to_be_bytes());
            buf.push(0); // isdst
            buf.push(0); // desigidx
            buf.extend_from_slice(abbrev);
            buf.push(0);
        };
        push_block(&mut out);
        push_block(&mut out);
        out.push(b'\n');
        out.extend_from_slice(footer.as_bytes());
        out.push(b'\n');
        out
    }

    #[test]
    fn now_stamp_formats_utc_leap_day_and_posix_dst_transitions() {
        // 2024-02-29T23:59:59Z (leap day)
        assert_eq!(format_now_stamp_at(1_709_251_199, "UTC"), "2024-02-29T23:59:59Z (UTC)");
        assert_eq!(format_now_stamp_at(0, "Etc/UTC"), "1970-01-01T00:00:00Z (UTC)");

        let la = parse_tzif(&build_slim_tzif_v2(-8 * 3_600, b"PST", "PST8PDT,M3.2.0,M11.1.0"))
            .expect("valid slim TZif v2");
        // 2026-12-15T05:24:51Z -> Mon Dec 14, 9:24 PM PST
        assert_eq!(
            format_stamp_with_zone(1_797_312_291, Some(&la)),
            "2026-12-15T05:24:51Z (Mon Dec 14, 9:24 PM PST)"
        );
        // 2026-03-08T09:59:59Z (1:59 AM PST) -> 2026-03-08T10:00:00Z (3:00 AM PDT)
        assert_eq!(
            format_stamp_with_zone(1_772_963_999, Some(&la)),
            "2026-03-08T09:59:59Z (Sun Mar 8, 1:59 AM PST)"
        );
        assert_eq!(
            format_stamp_with_zone(1_772_964_000, Some(&la)),
            "2026-03-08T10:00:00Z (Sun Mar 8, 3:00 AM PDT)"
        );
        // 2026-11-01T08:59:59Z (1:59 AM PDT) -> 2026-11-01T09:00:00Z (1:00 AM PST)
        assert_eq!(
            format_stamp_with_zone(1_793_523_599, Some(&la)),
            "2026-11-01T08:59:59Z (Sun Nov 1, 1:59 AM PDT)"
        );
        assert_eq!(
            format_stamp_with_zone(1_793_523_600, Some(&la)),
            "2026-11-01T09:00:00Z (Sun Nov 1, 1:00 AM PST)"
        );

        // Southern hemisphere (AEST/AEDT) + quoted half-hour offset (<+0530>-5:30).
        let syd =
            parse_tzif(&build_slim_tzif_v2(10 * 3_600, b"AEST", "AEST-10AEDT,M10.1.0,M4.1.0/3"))
                .expect("valid southern hemisphere TZif");
        assert!(format_stamp_with_zone(1_797_312_291, Some(&syd)).ends_with("AEDT)"));
        assert!(format_stamp_with_zone(1_784_073_600, Some(&syd)).ends_with("AEST)"));

        let ist = parse_tzif(&build_slim_tzif_v2(19_800, b"+0530", "<+0530>-5:30"))
            .expect("valid quoted offset TZif");
        assert_eq!(
            format_stamp_with_zone(0, Some(&ist)),
            "1970-01-01T00:00:00Z (Thu Jan 1, 5:30 AM +0530)"
        );

        // Wire `now:` coarsens to 60-second buckets so sub-minute consecutive steps match byte-for-byte.
        assert_eq!(current_wire_now_stamp_at(1_797_312_240, "UTC"), "2026-12-15T05:24:00Z (UTC)");
        assert_eq!(current_wire_now_stamp_at(1_797_312_299, "UTC"), "2026-12-15T05:24:00Z (UTC)");
        assert_eq!(current_wire_now_stamp_at(1_797_312_300, "UTC"), "2026-12-15T05:25:00Z (UTC)");

        // Exact `unix_secs == last` uses the authoritative final transition entry; strictly after
        // `last` switches to the POSIX footer.
        let boundary_zone = ParsedZone {
            transitions: vec![1_000],
            type_indices: vec![1],
            types: vec![
                TzType { utoff: 0, isdst: false, abbrev: "PRE".into() },
                TzType { utoff: 3_600, isdst: true, abbrev: "LAST".into() },
            ],
            footer: Some(PosixTz { std_abbrev: "FOOT".into(), std_utoff: 7_200, dst: None }),
        };
        assert_eq!(boundary_zone.offset_at(999), Some((0, "PRE")));
        assert_eq!(boundary_zone.offset_at(1_000), Some((3_600, "LAST")));
        assert_eq!(boundary_zone.offset_at(1_001), Some((7_200, "FOOT")));

        // Corrupt bytes return None.
        assert!(parse_tzif(b"not-a-tzif").is_none());
    }

    #[test]
    fn stamp_wire_messages_is_idempotent_and_preserves_system_and_tool_output() {
        let s1 = "2026-12-15T05:00:00Z (UTC)";
        let s2 = "2026-12-15T05:01:00Z (UTC)";
        let msgs = vec![
            Message { role: "system".into(), ..Message::user("frozen-sys") },
            Message::user("now: fix the bug"),
        ];
        let once = stamp_wire_messages(&msgs, s1);
        assert_eq!(once[0].content, "frozen-sys");
        assert_eq!(once[1].content, format!("now: fix the bug\nnow: {s1}"));
        let twice = stamp_wire_messages(&once, s2);
        assert_eq!(twice[1].content, format!("now: fix the bug\nnow: {s2}"));

        // Tool-result envelope keeps ToolResult::output untouched and stamps content.
        let tool_msgs = vec![Message {
            role: "user".into(),
            results: vec![ToolResult {
                id: "c1".into(),
                name: "echo".into(),
                output: Ok("exact-payload".into()),
                parts: Vec::new(),
            }],
            ..Default::default()
        }];
        let stamped_tool = stamp_wire_messages(&tool_msgs, s1);
        assert_eq!(stamped_tool[0].results[0].output.as_deref(), Ok("exact-payload"));
        assert_eq!(stamped_tool[0].content, format!("now: {s1}"));

        // Multipart message appends to trailing text part or pushes a new text part.
        let mp = vec![Message {
            role: "user".into(),
            parts: vec![Part::InlineData {
                mime_type: "image/png".into(),
                data_base64: "AA==".into(),
            }],
            ..Default::default()
        }];
        let stamped_mp = stamp_wire_messages(&mp, s1);
        assert_eq!(stamped_mp[0].parts.len(), 2);
        assert_eq!(stamped_mp[0].parts[1], Part::Text { text: format!("now: {s1}") });
        let restamped_mp = stamp_wire_messages(&stamped_mp, s2);
        assert_eq!(restamped_mp[0].parts.len(), 2);
        assert_eq!(restamped_mp[0].parts[1], Part::Text { text: format!("now: {s2}") });
    }

    #[test]
    fn timezone_validation_rejects_traversal_and_oversized_tzif() {
        for bad in [
            "",
            "   ",
            "/etc/passwd",
            "../UTC",
            "America/../UTC",
            "America//LA",
            "UTC/",
            "a\\b",
            "a.b",
        ] {
            assert!(validate_timezone(bad).is_err(), "expected {bad:?} to be rejected");
        }
        assert_eq!(validate_timezone(" America/Los_Angeles ").unwrap(), "America/Los_Angeles");
        let dir = tempfile::tempdir().unwrap();
        let big_path = dir.path().join("Huge");
        std::fs::write(&big_path, vec![0u8; (MAX_TZIF_BYTES + 10) as usize]).unwrap();
        assert!(load_zone_from_dir(dir.path().to_str().unwrap(), "Huge").is_none());
    }
}
