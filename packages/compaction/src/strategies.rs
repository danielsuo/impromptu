//! Selectable compaction strategies (`StructuredCheckpoint`, `ObservationalMemory`,
//! `TokenBudgetEviction`, `CachePreserving`) and deterministic strategy/cache benchmarking.

use crate::commands::{skeleton_summary_with_focus, skeleton_summary_with_focus_and_prefix};
use crate::{
    clip, msgs_bytes, tok, ArchivedSegmentRef, CompactionConfig, MARKER,
    MAX_CHECKPOINT_SUMMARY_BYTES, MAX_COMPACTED_HEAD_BYTES,
};
use impromptu_core::agent::{Message, ToolResult};
use impromptu_core::redact::redact_secrets;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum CompactionStrategy {
    StructuredCheckpoint,
    ObservationalMemory,
    TokenBudgetEviction,
    #[default]
    CachePreserving,
}

impl CompactionStrategy {
    pub const ALL: [Self; 4] = [
        Self::StructuredCheckpoint,
        Self::ObservationalMemory,
        Self::TokenBudgetEviction,
        Self::CachePreserving,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::StructuredCheckpoint => "structured_checkpoint",
            Self::ObservationalMemory => "observational_memory",
            Self::TokenBudgetEviction => "token_budget_eviction",
            Self::CachePreserving => "cache_preserving",
        }
    }
}

/// Aligns a split index backward so it never splits a `ToolCall` (`calls`) message from its
/// immediately following `ToolResult` (`results`) message.
pub fn align_cut_backward(w: &[Message], mut cut: usize) -> usize {
    cut = cut.min(w.len());
    while cut > 0 && cut < w.len() && (!w[cut].results.is_empty() || !w[cut - 1].calls.is_empty()) {
        cut -= 1;
    }
    cut
}

/// Advances `cut` forward to the next tool-pair-safe boundary `<= max_cut` so Tier-2 folding does
/// not step backward off a `ToolResult` and miss its target budget (or fold only a prior marker).
fn align_cut_forward(w: &[Message], mut cut: usize, max_cut: usize) -> usize {
    let limit = max_cut.min(w.len());
    cut = cut.min(limit);
    while cut > 0 && cut < limit && (!w[cut].results.is_empty() || !w[cut - 1].calls.is_empty()) {
        cut += 1;
    }
    align_cut_backward(w, cut)
}

/// Ensures compacted non-system messages never begin with a `"model"` turn (`functionCall` or
/// text), inserting a lightweight `"user"` anchor if needed so Gemini-compatible APIs never see
/// `system -> model(...)`.
pub fn ensure_leading_user_turn(msgs: &mut Vec<Message>) {
    if let Some(idx) = msgs.iter().position(|m| m.role != "system") {
        if msgs[idx].role == "model" {
            msgs.insert(idx, Message::user(format!("{MARKER} (resumed before model turn)")));
        }
    }
}

/// Verifies that no `ToolResult` is orphaned at index 0 or after a non-calling message, and no
/// `ToolCall` message is left without its immediately following `ToolResult`.
pub fn tool_pairing_is_valid(msgs: &[Message]) -> bool {
    for (i, m) in msgs.iter().enumerate() {
        if !m.results.is_empty() && (i == 0 || msgs[i - 1].calls.is_empty()) {
            return false;
        }
        if !m.calls.is_empty() && msgs.get(i + 1).is_none_or(|n| n.results.is_empty()) {
            return false;
        }
    }
    true
}

const DEFAULT_ELIDE_MIN_BYTES: usize = 2048;
const ELIDED_STUB_EST_BYTES: usize = 320;
const ELIDE_PREVIEW_BYTES: usize = 200;
const ELIDE_PREVIEW_SEP: &str = "; preview:\n";
const ELIDE_STUB_SUFFIX: &str = "\n...]";
const SPILL_MARKER_PREFIX: &str = "; full output saved to: ";
const SPILL_INSPECT_SEP: &str = " — inspect with read_file(";
const HEAD_SPILL_BANNER: &str = "... [head truncated: ";
const TAIL_SPILL_BANNER: &str = "[tail truncated: ";
const SPILL_BANNER_PREFIXES: &[&str] = &[
    HEAD_SPILL_BANNER,
    TAIL_SPILL_BANNER,
    "... [head+tail truncated: ",
    "...[head+tail truncated: ",
    "...[truncated: ",
];
const MAX_SPILL_POINTERS: usize = 2;
const MAX_SPILL_PATH_BYTES: usize = 512;
const MAX_SPILL_CLAUSE_BYTES: usize = 768;
const MAX_ARCHIVE_PATH_BYTES: usize = 1024;
const ARCHIVE_CLAUSE_PREFIX: &str = "archived_segment: ";

/// Proactive compaction low-water mark (40% of `thresh`), leaving a 60% hysteresis gap so
/// long-lived sessions stay strictly append-only across many turns between rare compactions.
pub(crate) fn proactive_target_tokens(thresh: u32) -> u32 {
    ((u64::from(thresh) * 2) / 5).max(1) as u32
}

/// Proactive headroom ceiling (80% of `thresh`); results above this are treated as
/// headroom-starved (triggering tail elision, prefix shrink/fallback, or cooldown damping).
pub(crate) fn proactive_ceiling_tokens(thresh: u32) -> u32 {
    ((u64::from(thresh) * 4) / 5).max(1) as u32
}

/// Cap on post-summary uncompacted tail tokens (`10%` of `thresh`, capped at `48k` tokens)
/// so a bloated tail never forces `choose_cache_preserving_prefix` to collapse the frozen prefix.
pub(crate) fn proactive_tail_cap_tokens(thresh: u32) -> u32 {
    ((u64::from(thresh)) / 10).clamp(1, 48_000) as u32
}

fn parse_spill_banner_line(line: &str, json_escaped: bool) -> Option<String> {
    let line = line.strip_suffix('\r').unwrap_or(line);
    let line = if json_escaped { line.strip_suffix("\\r").unwrap_or(line) } else { line };
    if !SPILL_BANNER_PREFIXES.iter().any(|prefix| line.starts_with(prefix)) {
        return None;
    }
    let body = line.strip_suffix(']')?;
    let (_, after_marker) = body.split_once(SPILL_MARKER_PREFIX)?;
    let raw_path = match after_marker.split_once(SPILL_INSPECT_SEP) {
        Some((path, tail)) => {
            if !tail.ends_with(')') {
                return None;
            }
            path
        }
        None => after_marker,
    };
    let decoded = if json_escaped {
        // Bound allocation before decoding (worst-case valid JSON escape is `\uXXXX`, 6 bytes).
        if raw_path.len() > MAX_SPILL_PATH_BYTES * 6 {
            return None;
        }
        let unescaped = serde_json::from_str::<String>(&format!("\"{raw_path}\"")).ok()?;
        redact_secrets(&unescaped)
    } else {
        let trimmed = raw_path.trim();
        if trimmed.len() > MAX_SPILL_PATH_BYTES {
            return None;
        }
        trimmed.to_string()
    };
    let trimmed = decoded.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_SPILL_PATH_BYTES
        || trimmed.chars().any(char::is_control)
    {
        return None;
    }
    Some(trimmed.to_string())
}

fn split_json_escaped_newlines(line: &str) -> Vec<&str> {
    let bytes = line.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            if bytes.get(i + 1) == Some(&b'n') {
                parts.push(&line[start..i]);
                i += 2;
                start = i;
                continue;
            }
            // Skip any other escaped character so `\\n` is not split as a JSON newline.
            if i + 1 < bytes.len() {
                i += 1 + line[i + 1..].chars().next().map_or(0, char::len_utf8);
                continue;
            }
        }
        i += 1;
    }
    parts.push(&line[start..]);
    parts
}

/// Extracts up to `MAX_SPILL_POINTERS` distinct spill-file paths from recognized truncation
/// banners in already-redacted tool output, prioritizing a leading `Tail` banner and trailing
/// `Head` banner before scanning remaining lines (including JSON-escaped `\\n` banners).
fn extract_spill_paths(text: &str) -> Vec<String> {
    if !text.contains(SPILL_MARKER_PREFIX) {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    let mut clause_bytes = 0usize;
    let mut push_path = |path: String| -> bool {
        if out.len() < MAX_SPILL_POINTERS && !out.contains(&path) {
            let entry_len = SPILL_MARKER_PREFIX.len() + path.len();
            if clause_bytes + entry_len <= MAX_SPILL_CLAUSE_BYTES {
                clause_bytes += entry_len;
                out.push(path);
            }
        }
        out.len() >= MAX_SPILL_POINTERS
    };

    let mut full = false;
    if let Some(first) = text.lines().next().filter(|l| l.starts_with(TAIL_SPILL_BANNER)) {
        if let Some(path) = parse_spill_banner_line(first, false) {
            full = push_path(path);
        }
    }
    if !full {
        if let Some(last) = text
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .filter(|l| l.starts_with(HEAD_SPILL_BANNER))
        {
            if let Some(path) = parse_spill_banner_line(last, false) {
                full = push_path(path);
            }
        }
    }
    for line in text.lines() {
        if full {
            break;
        }
        if !line.contains(SPILL_MARKER_PREFIX) {
            continue;
        }
        if let Some(path) = parse_spill_banner_line(line, false) {
            full = push_path(path);
        } else if line.contains("\\n") {
            for seg in split_json_escaped_newlines(line) {
                if full {
                    break;
                }
                if seg.contains(SPILL_MARKER_PREFIX) {
                    if let Some(path) = parse_spill_banner_line(seg, true) {
                        full = push_path(path);
                    }
                }
            }
        }
    }
    out
}

fn format_spill_clause(paths: &[String]) -> String {
    let mut out = String::new();
    for path in paths {
        out.push_str(SPILL_MARKER_PREFIX);
        out.push_str(path);
    }
    out
}

fn is_elided_stub(s: &str, name: &str, label: &str) -> bool {
    const MAX_META_BYTES: usize = MAX_SPILL_CLAUSE_BYTES + MAX_ARCHIVE_PATH_BYTES + 256;
    let Some(rest) = s.strip_prefix("[elided ") else { return false };
    let Some(rest) = strip_ascii_digits(rest) else { return false };
    let Some(rest) = rest
        .strip_prefix(" bytes of `")
        .and_then(|r| r.strip_prefix(name))
        .and_then(|r| r.strip_prefix("` "))
        .and_then(|r| r.strip_prefix(label))
        .and_then(|r| r.strip_prefix(" during context compaction"))
    else {
        return false;
    };
    let Some((meta, after_sep)) = rest.split_once(ELIDE_PREVIEW_SEP) else { return false };
    let Some(preview) = after_sep.strip_suffix(ELIDE_STUB_SUFFIX) else { return false };
    preview.len() <= ELIDE_PREVIEW_BYTES
        && meta.len() <= MAX_META_BYTES
        && !meta.chars().any(char::is_control)
        && (meta.is_empty()
            || meta.starts_with(SPILL_MARKER_PREFIX)
            || meta.strip_prefix("; ").is_some_and(|m| m.starts_with(ARCHIVE_CLAUSE_PREFIX)))
}

fn elide_range_above(
    w: &mut [Message],
    start: usize,
    end: usize,
    min_bytes: usize,
    include_err: bool,
) -> bool {
    let end = end.min(w.len());
    if start >= end {
        return false;
    }
    let mut elided = false;
    for r in w[start..end].iter_mut().flat_map(|m| &mut m.results) {
        let (s, label, is_err) = match &r.output {
            Ok(s) => (s.as_str(), "output", false),
            Err(s) if include_err => (s.as_str(), "error", true),
            Err(_) => continue,
        };
        let orig = serde_json::to_vec(r).map_or(s.len(), |v| v.len());
        if orig <= min_bytes {
            continue;
        }
        if is_elided_stub(s, &r.name, label) {
            if !r.parts.is_empty() {
                r.parts.clear();
                elided = true;
            }
            continue;
        }
        let red = redact_secrets(s);
        let p = clip(&red, ELIDE_PREVIEW_BYTES);
        let mut spill_paths = extract_spill_paths(&red);
        let build_stub = |name: &str, paths: &[String]| {
            let clause = format_spill_clause(paths);
            format!(
                "[elided {orig} bytes of `{name}` {label} during context compaction{clause}{ELIDE_PREVIEW_SEP}{p}{ELIDE_STUB_SUFFIX}"
            )
        };
        r.parts.clear();
        loop {
            let stub = build_stub(&r.name, &spill_paths);
            r.output = if is_err { Err(stub) } else { Ok(stub) };
            if spill_paths.is_empty() {
                break;
            }
            let fits = serde_json::to_vec(r)
                .is_ok_and(|v| v.len() <= DEFAULT_ELIDE_MIN_BYTES && v.len() < orig);
            if fits {
                break;
            }
            spill_paths.pop();
        }
        elided = true;
    }
    elided
}

pub(crate) fn elide_range(w: &mut [Message], start: usize, end: usize) -> bool {
    elide_range_above(w, start, end, DEFAULT_ELIDE_MIN_BYTES, false)
}

fn thresh_to_bytes(thresh: u32, ratio: f64) -> usize {
    (f64::from(thresh) / ratio.max(0.25)).min(usize::MAX as f64) as usize
}

fn estimated_elided_stub_bytes(r: &ToolResult) -> usize {
    let s = match &r.output {
        Ok(s) | Err(s) => s.as_str(),
    };
    let clause_len: usize =
        extract_spill_paths(s).iter().map(|p| SPILL_MARKER_PREFIX.len() + p.len()).sum();
    ELIDED_STUB_EST_BYTES.saturating_add(clause_len).min(DEFAULT_ELIDE_MIN_BYTES)
}

/// Estimates `tail` bytes while discounting seen tool outputs (`> DEFAULT_ELIDE_MIN_BYTES`) and
/// single giant unseen tool outputs (`> oversized_unseen`) that `elide_tail_for_budget` can shed,
/// preventing oversized tool responses from collapsing the cached prefix.
fn estimated_tail_bytes(tail: &[Message], oversized_unseen: usize) -> usize {
    let raw = msgs_bytes(tail);
    let mut unseen_start = tail.len();
    while unseen_start > 0 && !tail[unseen_start - 1].results.is_empty() {
        unseen_start -= 1;
    }
    let mut discount = 0usize;
    for r in tail[..unseen_start].iter().flat_map(|m| &m.results) {
        let orig = serde_json::to_vec(r).map_or(0, |v| v.len());
        if orig > DEFAULT_ELIDE_MIN_BYTES {
            discount =
                discount.saturating_add(orig.saturating_sub(estimated_elided_stub_bytes(r)));
        }
    }
    for r in tail[unseen_start..].iter().flat_map(|m| &m.results) {
        let orig = serde_json::to_vec(r).map_or(0, |v| v.len());
        if orig > oversized_unseen {
            discount =
                discount.saturating_add(orig.saturating_sub(estimated_elided_stub_bytes(r)));
        }
    }
    raw.saturating_sub(discount)
}

struct TailElideBudget<'a> {
    sys_len: usize,
    thresh: u32,
    ratio: f64,
    target: u32,
    ceiling: u32,
    allow_full_unseen: bool,
    scale: &'a dyn Fn(usize) -> u32,
}

/// Elides tool outputs inside the normally-protected tail `w[tail_start..]` only when compaction
/// could not otherwise meet `target` / `ceiling`, keeping tool-call/tool-response pairs intact.
///
/// Already-seen tail tool results (everything before trailing tool-result message(s)) are shed
/// first; the trailing unseen tool-result message is only elided when a single output exceeds
/// `thresh / 4` above `ceiling`, or when `allow_full_unseen` is set (no pinned prefix left to
/// shrink) and the prompt still exceeds `ceiling`.
fn elide_tail_for_budget(
    w: &mut [Message],
    tail_start: usize,
    after: &mut u32,
    b: &TailElideBudget<'_>,
) -> bool {
    if tail_start >= w.len() || *after <= b.target {
        return false;
    }
    let mut unseen_start = w.len();
    while unseen_start > tail_start && !w[unseen_start - 1].results.is_empty() {
        unseen_start -= 1;
    }
    let thresh_bytes = thresh_to_bytes(b.thresh, b.ratio);
    let seen_oversized = (thresh_bytes / 8).max(DEFAULT_ELIDE_MIN_BYTES);
    let unseen_oversized = (thresh_bytes / 4).max(DEFAULT_ELIDE_MIN_BYTES);
    let tail_cap_bytes = thresh_to_bytes(proactive_tail_cap_tokens(b.thresh), b.ratio);
    let mut changed = false;

    if *after > b.target
        && elide_range_above(w, tail_start, unseen_start, seen_oversized, true)
    {
        changed = true;
        *after = (b.scale)(b.sys_len + msgs_bytes(w));
    }
    if *after > b.target
        && seen_oversized > DEFAULT_ELIDE_MIN_BYTES
        && msgs_bytes(&w[tail_start..unseen_start]) > tail_cap_bytes
        && elide_range_above(w, tail_start, unseen_start, DEFAULT_ELIDE_MIN_BYTES, true)
    {
        changed = true;
        *after = (b.scale)(b.sys_len + msgs_bytes(w));
    }
    if *after > b.ceiling
        && seen_oversized > DEFAULT_ELIDE_MIN_BYTES
        && elide_range_above(w, tail_start, unseen_start, DEFAULT_ELIDE_MIN_BYTES, true)
    {
        changed = true;
        *after = (b.scale)(b.sys_len + msgs_bytes(w));
    }
    if *after > b.ceiling
        && elide_range_above(w, unseen_start, w.len(), unseen_oversized, true)
    {
        changed = true;
        *after = (b.scale)(b.sys_len + msgs_bytes(w));
    }
    let unseen_alone_overflows = unseen_start < w.len()
        && (b.scale)(b.sys_len + msgs_bytes(&w[unseen_start..])) > b.ceiling;
    if *after > b.ceiling
        && (b.allow_full_unseen || unseen_alone_overflows)
        && unseen_oversized > DEFAULT_ELIDE_MIN_BYTES
        && elide_range_above(w, unseen_start, w.len(), DEFAULT_ELIDE_MIN_BYTES, true)
    {
        changed = true;
        *after = (b.scale)(b.sys_len + msgs_bytes(w));
    }
    changed
}

const CHECKPOINT_OPEN: &str = "<checkpoint_summary>\n";
const CHECKPOINT_CLOSE: &str = "</checkpoint_summary>";
const OBSERVATIONS_CLOSE: &str = "</observations>";
const PINNED_NOTES_HEADER: &str = "### Pinned Notes\n";
const PINNED_NOTE_CLOSE: &str = "</pinned_note>";
const PINNED_OMITTED_SUFFIX: &str =
    " older pinned note(s) omitted to fit 16 KiB checkpoint cap)\n";
const TOOL_SUMMARY_RESERVE_BYTES: usize = 112;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PinnedNote {
    pub id: Option<String>,
    pub summary: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PinnedNotes {
    pub entries: Vec<PinnedNote>,
    pub prior_omitted: usize,
}

impl PinnedNotes {
    fn push_dedup(&mut self, note: PinnedNote) {
        if let Some(existing) = self.entries.iter_mut().find(|e| {
            e.summary == note.summary
                && (e.id == note.id || e.id.is_none() || note.id.is_none())
        }) {
            if existing.id.is_none() {
                existing.id = note.id;
            }
            return;
        }
        self.entries.push(note);
    }
}

fn strip_ascii_digits(s: &str) -> Option<&str> {
    let n = s.bytes().take_while(u8::is_ascii_digit).count();
    (n > 0).then(|| &s[n..])
}

/// Extracts the payload of a compaction-synthesized marker message. Matches only the exact
/// headers generated by `impromptu_compaction` so ordinary user prompts cannot spoof prior notes.
pub(crate) fn extract_trusted_marker_body(text: &str) -> Option<&str> {
    if let Some(rest) = text.strip_prefix("[Compacted history] Dropped ") {
        let rest = strip_ascii_digits(rest)?.strip_prefix(" earlier messages (")?;
        return strip_ascii_digits(rest)?.strip_prefix(" kept below).\n\n");
    }
    if let Some(rest) = text.strip_prefix("[Compacted history] Folded ") {
        let rest = strip_ascii_digits(rest)?.strip_prefix(" middle messages after ")?;
        let rest = strip_ascii_digits(rest)?.strip_prefix("-msg prefix (")?;
        return strip_ascii_digits(rest)?.strip_prefix(" kept below).\n\n");
    }
    if let Some(rest) = text.strip_prefix("[Compacted history] Distilled ") {
        let rest = strip_ascii_digits(rest)?.strip_prefix(" earlier messages (")?;
        return strip_ascii_digits(rest)?.strip_prefix(" kept below).\n\n");
    }
    if let Some(rest) = text.strip_prefix("[Evicted ") {
        let rest = strip_ascii_digits(rest)?.strip_prefix(" earlier messages (")?;
        let rest = strip_ascii_digits(rest)?.strip_prefix(" kept below).]")?;
        return rest.is_empty().then_some("").or_else(|| rest.strip_prefix("\n\n"));
    }
    None
}

fn is_trusted_marker_with_body(m: &Message) -> bool {
    m.role == "user"
        && m.calls.is_empty()
        && m.results.is_empty()
        && extract_trusted_marker_body(&m.content).is_some()
}

pub(crate) fn is_trusted_compaction_marker(m: &Message) -> bool {
    is_trusted_marker_with_body(m)
        || (m.role == "user"
            && m.calls.is_empty()
            && m.results.is_empty()
            && m.content == "[Compacted history] (resumed before model turn)")
}

pub(crate) struct ArchiveAttach<'a> {
    pub before: &'a [Message],
    pub used_pinned: usize,
    pub had_dropped: bool,
    pub segment: &'a ArchivedSegmentRef,
    pub max_added_tokens: Option<u32>,
}

fn format_archive_clause(seg: &ArchivedSegmentRef) -> Option<String> {
    let clean_path = redact_secrets(seg.path.to_str()?);
    if clean_path.is_empty() || clean_path.len() > MAX_ARCHIVE_PATH_BYTES {
        return None;
    }
    let quoted = serde_json::to_string(&clean_path).ok()?;
    Some(format!(
        "{ARCHIVE_CLAUSE_PREFIX}line={} ts={} messages={} — inspect with read_file(file_path={quoted}, offset={}, limit=1)",
        seg.line, seg.ts, seg.messages, seg.line
    ))
}

/// Attaches a deterministic retrieval pointer for an archived `.segments.jsonl` row strictly
/// inside `after[req.used_pinned..]`, preserving `CachePreserving` frozen prefixes, the 16 KiB
/// `<checkpoint_summary>` cap, and the 32 KiB compacted head cap. Returns serialized bytes added
/// (`0` when skipped).
pub(crate) fn attach_archive_pointer(after: &mut [Message], req: &ArchiveAttach<'_>) -> usize {
    let start = req.used_pinned.min(after.len());
    if start >= after.len() {
        return 0;
    }
    let Some(clause) = format_archive_clause(req.segment) else {
        return 0;
    };
    let within_cap = |added: usize| req.max_added_tokens.is_none_or(|cap| tok(added) <= cap);

    if req.had_dropped {
        let target_idx = if is_trusted_marker_with_body(&after[start]) {
            Some(start)
        } else {
            // `finalize_pinned` can prepend a `resumed before model turn` anchor at index 0 and
            // reset `used_pinned = 0`; target the newly inserted marker rather than a prior one.
            after[start..]
                .iter()
                .position(|m| {
                    is_trusted_marker_with_body(m)
                        && !req.before.iter().any(|b| b.content == m.content)
                })
                .map(|rel| start + rel)
        };
        let Some(idx) = target_idx else {
            return 0;
        };
        let old_bytes = msgs_bytes(&after[idx..=idx]);
        let mut candidate = after[idx].clone();
        candidate.content.push_str("\n\n[");
        candidate.content.push_str(&clause);
        candidate.content.push(']');
        if candidate.content.len() > MAX_COMPACTED_HEAD_BYTES {
            return 0;
        }
        let new_bytes = msgs_bytes(std::slice::from_ref(&candidate));
        if new_bytes > MAX_COMPACTED_HEAD_BYTES {
            return 0;
        }
        let added = new_bytes.saturating_sub(old_bytes);
        if !within_cap(added) {
            return 0;
        }
        after[idx] = candidate;
        return added;
    }

    // Tier-1 elision-only: annotate the first newly elided stub in the unpinned suffix without
    // inserting a message, mutating prior markers, or exceeding `DEFAULT_ELIDE_MIN_BYTES`.
    let lead_offset = after.len().saturating_sub(req.before.len());
    for idx in start..after.len() {
        if after[idx].results.is_empty() {
            continue;
        }
        let before_msg = idx.checked_sub(lead_offset).and_then(|bi| req.before.get(bi));
        for ri in 0..after[idx].results.len() {
            let r = &after[idx].results[ri];
            if before_msg.and_then(|bm| bm.results.get(ri)).is_some_and(|br| br.output == r.output)
            {
                continue;
            }
            let (s, label, is_err) = match &r.output {
                Ok(s) => (s.as_str(), "output", false),
                Err(s) => (s.as_str(), "error", true),
            };
            if !is_elided_stub(s, &r.name, label) {
                continue;
            }
            let Some((head, tail)) = s.split_once(ELIDE_PREVIEW_SEP) else {
                continue;
            };
            let annotated = format!("{head}; {clause}{ELIDE_PREVIEW_SEP}{tail}");
            let mut cand_res = r.clone();
            cand_res.output = if is_err { Err(annotated) } else { Ok(annotated) };
            if !serde_json::to_vec(&cand_res).is_ok_and(|v| v.len() <= DEFAULT_ELIDE_MIN_BYTES) {
                continue;
            }
            let old_msg_bytes = msgs_bytes(&after[idx..=idx]);
            let prev = std::mem::replace(&mut after[idx].results[ri], cand_res);
            let added = msgs_bytes(&after[idx..=idx]).saturating_sub(old_msg_bytes);
            if !within_cap(added) {
                after[idx].results[ri] = prev;
                return 0;
            }
            return added;
        }
    }
    0
}

fn sanitize_note_id(raw: Option<&str>) -> Option<String> {
    let id = raw.map(str::trim).filter(|s| !s.is_empty() && s.len() <= 64)?;
    id.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
        .then(|| id.to_string())
}

fn escape_pinned_note_close(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    if !lower.contains(PINNED_NOTE_CLOSE) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len() + 4);
    let mut pos = 0;
    while let Some(rel) = lower[pos..].find(PINNED_NOTE_CLOSE) {
        let hit = pos + rel;
        out.push_str(&text[pos..hit]);
        out.push_str("<\\/pinned_note>");
        pos = hit + PINNED_NOTE_CLOSE.len();
    }
    out.push_str(&text[pos..]);
    out
}

fn parse_prior_pinned_notes(body: &str, out: &mut PinnedNotes) {
    let Some((_, mut cursor)) = body.split_once(PINNED_NOTES_HEADER) else { return };
    loop {
        if let Some(rest) = cursor.strip_prefix("- ... (") {
            let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
            if digits > 0 {
                if let Some(after) = rest[digits..].strip_prefix(PINNED_OMITTED_SUFFIX) {
                    if let Ok(n) = rest[..digits].parse::<usize>() {
                        out.prior_omitted = out.prior_omitted.saturating_add(n);
                    }
                    cursor = after;
                    continue;
                }
            }
            break;
        }
        let Some(rest) = cursor.strip_prefix("- <pinned_note") else { break };
        let (id, after_open) = if let Some(after) = rest.strip_prefix('>') {
            (None, after)
        } else if let Some(id_rest) = rest.strip_prefix(" id=\"") {
            let Some((raw_id, after)) = id_rest.split_once("\">") else { break };
            let Some(valid_id) = sanitize_note_id(Some(raw_id)) else { break };
            (Some(valid_id), after)
        } else {
            break;
        };
        let Some((summary, after_close)) = after_open.split_once(PINNED_NOTE_CLOSE) else {
            break;
        };
        if !summary.trim().is_empty() {
            out.push_dedup(PinnedNote { id, summary: summary.to_string() });
        }
        cursor = after_close.strip_prefix('\n').unwrap_or(after_close);
    }
}

fn is_note_kind(kind: Option<&str>) -> bool {
    kind.is_some_and(|k| k.trim().eq_ignore_ascii_case("note"))
}

fn parse_ok_json(raw: &str) -> Option<Value> {
    (!raw.starts_with("[elided ")).then(|| serde_json::from_str::<Value>(raw).ok()).flatten()
}

fn first_nonempty_str<'a>(candidates: impl IntoIterator<Item = Option<&'a str>>) -> Option<&'a str> {
    candidates.into_iter().flatten().find(|s| !s.trim().is_empty())
}

/// Extracts `knowledge_create(kind="note")` summaries verbatim (plus prior pinned notes carried
/// forward inside trusted compaction markers) in chronological order without duplication.
pub(crate) fn collect_pinned_notes(slices: &[&[Message]]) -> PinnedNotes {
    let mut out = PinnedNotes::default();
    for slice in slices {
        let mut paired_results: BTreeSet<(usize, usize)> = BTreeSet::new();
        for (idx, m) in slice.iter().enumerate() {
            if m.role == "user" && m.calls.is_empty() && m.results.is_empty() {
                if let Some(body) = extract_trusted_marker_body(&m.content) {
                    parse_prior_pinned_notes(body, &mut out);
                }
            }
            if !m.calls.is_empty() {
                let next_results = slice.get(idx + 1).map_or(&[][..], |n| n.results.as_slice());
                for (ci, call) in m.calls.iter().enumerate() {
                    if call.name != "knowledge_create" {
                        continue;
                    }
                    let matched = if !call.id.is_empty() {
                        next_results.iter().enumerate().find(|(_, r)| r.id == call.id)
                    } else {
                        next_results
                            .get(ci)
                            .filter(|r| r.name == "knowledge_create" && r.id.is_empty())
                            .map(|r| (ci, r))
                    };
                    let res_json = match matched {
                        Some((ri, res)) => {
                            paired_results.insert((idx + 1, ri));
                            let Ok(raw) = &res.output else { continue };
                            parse_ok_json(raw)
                        }
                        None => None,
                    };
                    let arg_str = |k| call.args.get(k).and_then(Value::as_str);
                    let res_str = |k| res_json.as_ref().and_then(|v| v.get(k)).and_then(Value::as_str);
                    if !is_note_kind(arg_str("kind").or_else(|| res_str("kind"))) {
                        continue;
                    }
                    let Some(raw_summary) = first_nonempty_str([
                        arg_str("summary"),
                        res_str("summary"),
                        arg_str("body"),
                        res_str("body"),
                        arg_str("title"),
                        res_str("title"),
                    ]) else {
                        continue;
                    };
                    let id = sanitize_note_id(res_str("id").or_else(|| arg_str("id")));
                    let summary = escape_pinned_note_close(&redact_secrets(raw_summary));
                    out.push_dedup(PinnedNote { id, summary });
                }
            }
            for (ri, res) in m.results.iter().enumerate() {
                if res.name != "knowledge_create" || paired_results.contains(&(idx, ri)) {
                    continue;
                }
                let Ok(raw) = &res.output else { continue };
                let Some(val) = parse_ok_json(raw) else { continue };
                let field = |k| val.get(k).and_then(Value::as_str);
                if !is_note_kind(field("kind")) {
                    continue;
                }
                let Some(raw_summary) =
                    first_nonempty_str([field("summary"), field("body"), field("title")])
                else {
                    continue;
                };
                let id = sanitize_note_id(field("id"));
                let summary = escape_pinned_note_close(&redact_secrets(raw_summary));
                out.push_dedup(PinnedNote { id, summary });
            }
        }
    }
    out
}

pub(crate) fn pinned_notes_budget(prefix_section_bytes: usize) -> usize {
    MAX_CHECKPOINT_SUMMARY_BYTES.saturating_sub(
        CHECKPOINT_OPEN.len() + prefix_section_bytes + TOOL_SUMMARY_RESERVE_BYTES,
    )
}

fn format_note_line(id: Option<&str>, summary: &str) -> String {
    match id {
        Some(id) => format!("- <pinned_note id=\"{id}\">{summary}</pinned_note>\n"),
        None => format!("- <pinned_note>{summary}</pinned_note>\n"),
    }
}

fn format_omitted_line(count: usize) -> String {
    if count == 0 {
        String::new()
    } else {
        format!("- ... ({count}{PINNED_OMITTED_SUFFIX}")
    }
}

/// Formats `### Pinned Notes` within `max_bytes`, preserving newest notes verbatim and evicting
/// oldest notes first only when pinned notes alone exceed the 16 KiB checkpoint budget.
pub(crate) fn format_pinned_notes_section(notes: &PinnedNotes, max_bytes: usize) -> String {
    if notes.entries.is_empty() && notes.prior_omitted == 0 {
        return String::new();
    }
    let lines: Vec<String> =
        notes.entries.iter().map(|n| format_note_line(n.id.as_deref(), &n.summary)).collect();
    let mut start = lines.len();
    let mut kept_bytes = 0usize;
    for i in (0..lines.len()).rev() {
        let omitted = notes.prior_omitted.saturating_add(i);
        let candidate = PINNED_NOTES_HEADER.len()
            + format_omitted_line(omitted).len()
            + kept_bytes
            + lines[i].len();
        if candidate <= max_bytes {
            kept_bytes += lines[i].len();
            start = i;
        } else {
            break;
        }
    }
    let mut out = String::from(PINNED_NOTES_HEADER);
    if start == lines.len() {
        if let Some(newest) = notes.entries.last() {
            const TRUNC_MARKER: &str = " ... [truncated]";
            let omitted = notes.prior_omitted.saturating_add(notes.entries.len() - 1);
            let omitted_line = format_omitted_line(omitted);
            let shell = format_note_line(newest.id.as_deref(), "").len();
            let overhead =
                PINNED_NOTES_HEADER.len() + omitted_line.len() + shell + TRUNC_MARKER.len();
            if overhead < max_bytes {
                out += &omitted_line;
                let mut clipped = clip(&newest.summary, max_bytes - overhead).to_string();
                clipped.push_str(TRUNC_MARKER);
                out += &format_note_line(newest.id.as_deref(), &clipped);
                return out;
            }
        }
        let omitted = notes.prior_omitted.saturating_add(notes.entries.len());
        let omitted_line = format_omitted_line(omitted);
        if out.len() + omitted_line.len() <= max_bytes {
            out += &omitted_line;
            return out;
        }
        return String::new();
    }
    out += &format_omitted_line(notes.prior_omitted.saturating_add(start));
    for line in &lines[start..] {
        out += line;
    }
    out
}

fn bound_tagged_payload(raw: String, closing_tag: &str, max_bytes: usize) -> String {
    let out = redact_secrets(&raw);
    if out.len() <= max_bytes {
        return out;
    }
    let suffix = format!("\n... (truncated)\n{closing_tag}");
    let keep = max_bytes.saturating_sub(suffix.len());
    format!("{}{suffix}", clip(&out, keep))
}

pub(crate) fn bound_checkpoint_summary(raw: String) -> String {
    bound_tagged_payload(raw, CHECKPOINT_CLOSE, MAX_CHECKPOINT_SUMMARY_BYTES)
}

/// Bounds a compacted head/middle marker message to `MAX_COMPACTED_HEAD_BYTES` (32 KiB) in both
/// UTF-8 content bytes and serialized message bytes, clipping cleanly on UTF-8 char boundaries.
pub(crate) fn cap_compacted_head_message(content: String, closing_tag: Option<&str>) -> Message {
    let suffix = match closing_tag {
        Some(tag) => format!("\n... (truncated)\n{tag}"),
        None => "\n... (truncated)".to_string(),
    };
    let mut candidate = if content.len() <= MAX_COMPACTED_HEAD_BYTES {
        content
    } else {
        let keep = MAX_COMPACTED_HEAD_BYTES.saturating_sub(suffix.len());
        format!("{}{suffix}", clip(&content, keep))
    };
    let mut msg = Message::user(candidate.clone());
    let mut budget = candidate.len().min(MAX_COMPACTED_HEAD_BYTES);
    while msgs_bytes(std::slice::from_ref(&msg)) > MAX_COMPACTED_HEAD_BYTES && budget > suffix.len()
    {
        let over = msgs_bytes(std::slice::from_ref(&msg)) - MAX_COMPACTED_HEAD_BYTES;
        let keep = budget.saturating_sub(suffix.len()).saturating_sub(over.max(32));
        let base = candidate.strip_suffix(&suffix).unwrap_or(&candidate);
        let prefix = clip(base, keep);
        if prefix.is_empty() {
            candidate = clip(&candidate, MAX_COMPACTED_HEAD_BYTES / 2).to_string();
            msg = Message::user(candidate);
            break;
        }
        candidate = format!("{prefix}{suffix}");
        budget = candidate.len();
        msg = Message::user(candidate.clone());
    }
    msg
}

fn observational_summary(dropped: &[Message], cfg: &CompactionConfig) -> String {
    let pinned_notes = collect_pinned_notes(&[dropped]);
    let obs_budget = MAX_CHECKPOINT_SUMMARY_BYTES.saturating_sub(128);
    let pinned_section = format_pinned_notes_section(&pinned_notes, obs_budget);
    let mut obs: Vec<String> = Vec::new();
    let mut seen = BTreeSet::new();
    let mut push_ob = |line: String| {
        if seen.insert(line.clone()) {
            obs.push(line);
        }
    };
    for (turn_idx, m) in dropped.iter().enumerate() {
        if is_trusted_compaction_marker(m) {
            continue;
        }
        let t = m.content.trim();
        if m.role == "user"
            && m.results.is_empty()
            && !t.is_empty()
            && !t.contains(MARKER)
            && !t.starts_with("now: ")
        {
            push_ob(format!("T{turn_idx} [directive] {}", clip(t, 600)));
        }
        for c in &m.calls {
            let arg = |k| c.args.get(k).and_then(Value::as_str);
            if let Some(fp) = arg("file_path").or_else(|| arg("path")) {
                push_ob(format!("T{turn_idx} [file:{}] {fp}", c.name));
            } else if let Some(cmd) = arg("command").map(str::trim) {
                push_ob(format!("T{turn_idx} [cmd] `{}`", clip(cmd, 140)));
            } else {
                push_ob(format!("T{turn_idx} [call] {}", c.name));
            }
        }
        for r in &m.results {
            match &r.output {
                Ok(out) => {
                    if cfg.directive_tools.iter().any(|d| d == &r.name) || out.len() <= 240 {
                        let clean: String = out.split_whitespace().collect::<Vec<_>>().join(" ");
                        if !clean.is_empty() {
                            push_ob(format!("T{turn_idx} [ok:{}] {}", r.name, clip(&clean, 240)));
                        }
                    }
                }
                Err(err) => {
                    push_ob(format!("T{turn_idx} [err:{}] {}", r.name, clip(err.trim(), 200)));
                }
            }
        }
        if m.role == "model" && m.calls.is_empty() && !t.is_empty() {
            let clean: String = t.split_whitespace().collect::<Vec<_>>().join(" ");
            push_ob(format!("T{turn_idx} [note] {}", clip(&clean, 260)));
        }
    }
    let body = if obs.is_empty() {
        "- No structured observations recorded.".to_string()
    } else {
        obs.into_iter()
            .rev()
            .take(36)
            .rev()
            .enumerate()
            .map(|(i, line)| format!("{}. {line}", i + 1))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let raw = if pinned_section.is_empty() {
        format!("<observations>\n{body}\n{OBSERVATIONS_CLOSE}")
    } else {
        format!("<observations>\n{pinned_section}### Observations\n{body}\n{OBSERVATIONS_CLOSE}")
    };
    bound_tagged_payload(raw, OBSERVATIONS_CLOSE, MAX_CHECKPOINT_SUMMARY_BYTES)
}

fn format_dropped_message(
    strategy: CompactionStrategy,
    dropped: &[Message],
    kept_len: usize,
    cfg: &CompactionConfig,
    focus: Option<&str>,
) -> Message {
    let dn = dropped.len();
    match strategy {
        CompactionStrategy::StructuredCheckpoint | CompactionStrategy::CachePreserving => {
            let sum = skeleton_summary_with_focus(dropped, cfg, focus);
            cap_compacted_head_message(
                format!("{MARKER} Dropped {dn} earlier messages ({kept_len} kept below).\n\n{sum}"),
                Some(CHECKPOINT_CLOSE),
            )
        }
        CompactionStrategy::ObservationalMemory => {
            let obs = observational_summary(dropped, cfg);
            cap_compacted_head_message(
                format!(
                    "{MARKER} Distilled {dn} earlier messages ({kept_len} kept below).\n\n{obs}"
                ),
                Some(OBSERVATIONS_CLOSE),
            )
        }
        CompactionStrategy::TokenBudgetEviction => {
            let pinned_notes = collect_pinned_notes(&[dropped]);
            let pinned_section =
                format_pinned_notes_section(&pinned_notes, pinned_notes_budget(0));
            if pinned_section.is_empty() {
                cap_compacted_head_message(
                    format!("[Evicted {dn} earlier messages ({kept_len} kept below).]"),
                    None,
                )
            } else {
                let sum = bound_checkpoint_summary(format!(
                    "{CHECKPOINT_OPEN}{pinned_section}{CHECKPOINT_CLOSE}"
                ));
                cap_compacted_head_message(
                    format!("[Evicted {dn} earlier messages ({kept_len} kept below).]\n\n{sum}"),
                    Some(CHECKPOINT_CLOSE),
                )
            }
        }
    }
}

fn compact_prefix_window_with_focus(
    ctx: &PrefixTryCtx<'_>,
    strategy: CompactionStrategy,
) -> (Vec<Message>, Vec<Message>, u32, u32) {
    let PrefixTryCtx {
        sys_len,
        msgs,
        eff_tok,
        thresh,
        emerg,
        cfg,
        focus,
    } = *ctx;
    let pre_b = sys_len + msgs_bytes(msgs);
    let ratio = if pre_b > 0 { (eff_tok as f64 / pre_b as f64).max(0.25) } else { 0.25 };
    let scale = |b: usize| ((b as f64 * ratio).min(u32::MAX as f64) as u32).max(1);
    let mut w = msgs.to_vec();
    let elide_end = w.len().saturating_sub(if emerg { 2 } else { 4 });
    let tail_len = w.len() - elide_end;
    let max_cut = align_cut_backward(&w, elide_end);
    let mut elided = elide_range(&mut w, 0, elide_end);
    let target = if emerg { thresh } else { proactive_target_tokens(thresh) };
    let ceiling = if emerg { thresh } else { proactive_ceiling_tokens(thresh) };
    let tail_budget = TailElideBudget {
        sys_len,
        thresh,
        ratio,
        target,
        ceiling,
        allow_full_unseen: true,
        scale: &scale,
    };

    let mut suf = vec![0usize; w.len() + 1];
    for i in (0..w.len()).rev() {
        suf[i] = suf[i + 1] + msgs_bytes(&w[i..=i]);
    }
    let mut t1 = scale(sys_len + suf[0]);
    if !emerg && t1 <= target {
        ensure_leading_user_turn(&mut w);
        return (w, Vec::new(), eff_tok.saturating_sub(t1), t1);
    }

    let summary_headroom = match strategy {
        CompactionStrategy::TokenBudgetEviction => 96,
        _ => 512,
    };
    let raw_cut = (1..=max_cut)
        .find(|&c| scale(sys_len + suf[c]).saturating_add(summary_headroom) <= target)
        .unwrap_or(max_cut);
    let mut cut = align_cut_forward(&w, raw_cut, max_cut);
    if cut > 0 && w[..cut].iter().all(is_trusted_compaction_marker) {
        if let Some(rel) = w[cut..max_cut].iter().position(|m| !is_trusted_compaction_marker(m)) {
            cut = align_cut_forward(&w, cut + rel + 1, max_cut);
        } else {
            cut = 0;
        }
    }
    let df = tok(suf[0] - suf[cut]);
    if cut > 0 && (df > 0 || elided || emerg) {
        let mut candidate = w.clone();
        let dropped: Vec<Message> = candidate.drain(..cut).collect();
        let summary_msg =
            format_dropped_message(strategy, &msgs[..cut], candidate.len(), cfg, focus);
        candidate.insert(0, summary_msg);
        ensure_leading_user_turn(&mut candidate);
        let mut after = scale(sys_len + msgs_bytes(&candidate));
        let tail_start = candidate.len().saturating_sub(tail_len).max(1);
        elide_tail_for_budget(&mut candidate, tail_start, &mut after, &tail_budget);
        if after < eff_tok {
            return (candidate, dropped, eff_tok - after, after);
        }
        if focus.is_some() {
            return (candidate, dropped, 0, after);
        }
    }
    if elide_tail_for_budget(&mut w, elide_end, &mut t1, &tail_budget) {
        elided = true;
    }
    if elided && t1 < eff_tok {
        ensure_leading_user_turn(&mut w);
        return (w, Vec::new(), eff_tok - t1, t1);
    }
    let mut untouched = msgs.to_vec();
    ensure_leading_user_turn(&mut untouched);
    (untouched, Vec::new(), 0, eff_tok)
}

/// Chooses the largest aligned prefix `[0..p]` (`0 < p < max_cut`) whose bytes plus
/// folded-middle summary headroom and uncompacted tail `[max_cut..]` fit inside target headroom.
pub(crate) fn choose_cache_preserving_prefix(
    ctx: &PrefixTryCtx<'_>,
    scale: &dyn Fn(usize) -> u32,
    max_cut: usize,
    ratio: f64,
) -> usize {
    let PrefixTryCtx { sys_len, msgs: w, thresh, emerg, .. } = *ctx;
    if max_cut < 2 {
        return 0;
    }
    let mut pref = vec![0usize; w.len() + 1];
    for i in 0..w.len() {
        pref[i + 1] = pref[i] + msgs_bytes(&w[i..=i]);
    }
    let oversized_tail = (thresh_to_bytes(thresh, ratio) / 4).max(DEFAULT_ELIDE_MIN_BYTES);
    let tail_cap_bytes = thresh_to_bytes(proactive_tail_cap_tokens(thresh), ratio);
    let tail_bytes = estimated_tail_bytes(&w[max_cut..], oversized_tail).min(tail_cap_bytes);
    // Allow advancing past any earlier `[Compacted history]` marker in `w[..max_cut]` so
    // repeated compactions keep already-cached turns pinned instead of locking at index 0/1.
    let upper = max_cut.saturating_sub(2).max(1);
    // Scale proportionally across all thresholds (4k .. 512k+) so proactive compaction leaves
    // ~60% headroom for future append-only turns without pinning most of the context budget.
    let target_budget = if emerg {
        ((u64::from(thresh) * 3) / 4).max(1) as u32
    } else {
        proactive_target_tokens(thresh)
    };
    let shrink_budget = if emerg { thresh } else { proactive_ceiling_tokens(thresh) };
    const SUMMARY_EST_BYTES: usize = 2048;

    for budget in [target_budget, shrink_budget, thresh] {
        let mut last = usize::MAX;
        for raw_p in (1..=upper).rev() {
            let p = align_cut_backward(w, raw_p);
            if p == 0 || p == last {
                continue;
            }
            last = p;
            // Never place a new marker directly after an existing marker with 0 non-marker turns
            // between them (avoids back-to-back duplicate checkpoints with zero KV-cache gain).
            if let Some(last_m) = w[..p].iter().rposition(is_trusted_compaction_marker) {
                if w[last_m + 1..p].iter().all(is_trusted_compaction_marker) {
                    continue;
                }
            }
            let est = scale(sys_len + pref[p] + SUMMARY_EST_BYTES + tail_bytes);
            if est <= budget {
                return p;
            }
        }
    }
    align_cut_backward(w, 3.min(max_cut / 2))
}

pub(crate) struct PrefixTryCtx<'a> {
    pub sys_len: usize,
    pub msgs: &'a [Message],
    pub eff_tok: u32,
    pub thresh: u32,
    pub emerg: bool,
    pub cfg: &'a CompactionConfig,
    pub focus: Option<&'a str>,
}

fn try_compact_preserving_prefix(
    ctx: &PrefixTryCtx<'_>,
    pinned: usize,
    max_cut: usize,
    elide_end: usize,
    ratio: f64,
    scale: &dyn Fn(usize) -> u32,
) -> Option<(Vec<Message>, Vec<Message>, u32, u32)> {
    let PrefixTryCtx {
        sys_len,
        msgs,
        eff_tok,
        thresh,
        emerg,
        cfg,
        focus,
    } = *ctx;
    if pinned == 0 || pinned >= max_cut {
        return None;
    }
    let mut w = msgs.to_vec();
    let tail_len = w.len() - elide_end;
    // Tier 1: elide large tool outputs ONLY in `[pinned..elide_end]` so `w[..pinned]` stays
    // byte-for-byte identical for KV/prompt-cache prefix hit rate.
    // Leave ~60% headroom below `thresh` in proactive mode, and when `pinned` is small cap the
    // uncached post-prefix span to `thresh / 8` so inserting a middle marker cannot leave a huge
    // uncached suffix right behind a tiny prefix.
    let proactive_target = proactive_target_tokens(thresh);
    let prefix_bytes = msgs_bytes(&w[..pinned]);
    let post_prefix_cap = scale(sys_len + prefix_bytes).saturating_add((thresh / 8).max(1));
    let tier2_target = if emerg { thresh } else { proactive_target.min(post_prefix_cap) };
    let ceiling = if emerg { thresh } else { proactive_ceiling_tokens(thresh) };
    let tail_budget = TailElideBudget {
        sys_len,
        thresh,
        ratio,
        target: tier2_target,
        ceiling,
        allow_full_unseen: false,
        scale,
    };
    let mut elided = elide_range(&mut w, pinned, elide_end.max(pinned));
    let mut t1 = scale(sys_len + msgs_bytes(&w));
    if !emerg && t1 <= tier2_target {
        return Some((w, Vec::new(), eff_tok.saturating_sub(t1), t1));
    }

    // Tier 2: fold `[pinned..cut]` inside the middle window while keeping `[0..pinned]` and
    // `[cut..]` intact.
    let mut suf = vec![0usize; w.len() + 1];
    for i in (0..w.len()).rev() {
        suf[i] = suf[i + 1] + msgs_bytes(&w[i..=i]);
    }
    // When `tier2_target` is unreachable inside `[pinned + 1..=max_cut]`, fold all the way to
    // `max_cut` instead of stopping at the first cut barely `<= thresh` (which leaves near-zero
    // headroom and immediately re-triggers compaction on the next step).
    let raw_cut = ((pinned + 1)..=max_cut)
        .find(|&c| scale(sys_len + prefix_bytes + 2048 + suf[c]) <= tier2_target)
        .unwrap_or(max_cut);
    let mut cut = align_cut_forward(&w, raw_cut, max_cut);
    // Never replace a lone prior compaction marker with a new marker: advance past at least one
    // non-marker message, or skip Tier-2 folding when only markers sit in `[pinned..max_cut]`.
    if cut > pinned && w[pinned..cut].iter().all(is_trusted_compaction_marker) {
        if let Some(rel) = w[cut..max_cut].iter().position(|m| !is_trusted_compaction_marker(m)) {
            cut = align_cut_forward(&w, cut + rel + 1, max_cut);
        } else {
            cut = pinned;
        }
    }
    if cut > pinned && !w[pinned..cut].iter().all(is_trusted_compaction_marker) {
        let mut candidate = w.clone();
        let dropped: Vec<Message> = candidate.drain(pinned..cut).collect();
        let dn = dropped.len();
        let wn = candidate.len().saturating_sub(pinned);
        let sum =
            skeleton_summary_with_focus_and_prefix(&msgs[..pinned], &msgs[pinned..cut], cfg, focus);
        let middle_msg = cap_compacted_head_message(
            format!(
                "{MARKER} Folded {dn} middle messages after {pinned}-msg prefix ({wn} kept below).\n\n{sum}"
            ),
            Some(CHECKPOINT_CLOSE),
        );
        candidate.insert(pinned, middle_msg);
        let mut after = scale(sys_len + msgs_bytes(&candidate));
        let tail_start = candidate.len().saturating_sub(tail_len).max(pinned + 1);
        elide_tail_for_budget(&mut candidate, tail_start, &mut after, &tail_budget);
        if after < eff_tok && (!emerg || after <= thresh) {
            return Some((candidate, dropped, eff_tok.saturating_sub(after).max(1), after));
        }
    }
    if elide_tail_for_budget(&mut w, elide_end.max(pinned), &mut t1, &tail_budget) {
        elided = true;
    }
    if elided && t1 < eff_tok && (!emerg || t1 <= thresh) {
        return Some((w, Vec::new(), eff_tok.saturating_sub(t1).max(1), t1));
    }
    None
}

fn finalize_pinned(
    (mut out, dropped, freed, after): (Vec<Message>, Vec<Message>, u32, u32),
    pinned: usize,
) -> (Vec<Message>, Vec<Message>, u32, u32, usize) {
    let pre_len = out.len();
    ensure_leading_user_turn(&mut out);
    let used_pinned = if out.len() != pre_len { 0 } else { pinned };
    (out, dropped, freed, after, used_pinned)
}

pub(crate) fn compact_prefix_preserving_with_focus(
    pctx: &PrefixTryCtx<'_>,
    pinned_prefix: usize,
) -> (Vec<Message>, Vec<Message>, u32, u32, usize) {
    let PrefixTryCtx {
        sys_len,
        msgs,
        eff_tok,
        thresh,
        emerg,
        cfg,
        focus: _,
    } = *pctx;
    if cfg.strategy != CompactionStrategy::CachePreserving {
        let (out, dropped, freed, after) = compact_prefix_window_with_focus(pctx, cfg.strategy);
        return (out, dropped, freed, after, 0);
    }

    let pre_b = sys_len + msgs_bytes(msgs);
    let ratio = if pre_b > 0 { (eff_tok as f64 / pre_b as f64).max(0.25) } else { 0.25 };
    let scale = |b: usize| ((b as f64 * ratio).min(u32::MAX as f64) as u32).max(1);
    let mut elide_end = msgs.len().saturating_sub(if emerg { 2 } else { 4 });
    let mut max_cut = align_cut_backward(msgs, elide_end);
    if !emerg && msgs.len() > 4 {
        let oversized_tail = (thresh_to_bytes(thresh, ratio) / 4).max(DEFAULT_ELIDE_MIN_BYTES);
        let tail_cap = proactive_tail_cap_tokens(thresh);
        let max_unelidable_tail = thresh_to_bytes(
            tail_cap.saturating_mul(2).min(proactive_target_tokens(thresh)),
            ratio,
        );
        if estimated_tail_bytes(&msgs[max_cut..], oversized_tail) > max_unelidable_tail {
            elide_end = msgs.len().saturating_sub(2);
            max_cut = align_cut_backward(msgs, elide_end);
        }
    }

    let chosen_pinned = if pinned_prefix > 0 {
        align_cut_backward(msgs, pinned_prefix.min(max_cut))
    } else {
        choose_cache_preserving_prefix(pctx, &scale, max_cut, ratio)
    };
    let proactive_ceiling = proactive_ceiling_tokens(thresh);
    let mut best =
        try_compact_preserving_prefix(pctx, chosen_pinned, max_cut, elide_end, ratio, &scale)
            .map(|res| (res, chosen_pinned));
    if let Some((ref res, _)) = best {
        if emerg || res.3 <= proactive_ceiling {
            let (res, used) = best.unwrap();
            return finalize_pinned(res, used);
        }
    }

    // If a pinned prefix was too large to fit an emergency threshold (or left <20% proactive
    // headroom even after folding the middle window and shedding oversized tail tool outputs),
    // try shrinking the pinned prefix to a smaller valid boundary before dropping index 0.
    if chosen_pinned > 1 {
        let shrunk = choose_cache_preserving_prefix(pctx, &scale, max_cut, ratio);
        if shrunk > 0 && shrunk < chosen_pinned {
            if let Some(res) =
                try_compact_preserving_prefix(pctx, shrunk, max_cut, elide_end, ratio, &scale)
            {
                if best.as_ref().is_none_or(|(prev, _)| res.3 < prev.3) {
                    let fits = emerg || res.3 <= proactive_ceiling;
                    best = Some((res, shrunk));
                    if fits {
                        let (res, used) = best.unwrap();
                        return finalize_pinned(res, used);
                    }
                }
            }
        }
    }

    // Fallback when even the smallest pinned prefix cannot satisfy an emergency budget or remains
    // headroom-starved (e.g. a single huge message at index 0 or tiny conversation).
    let (fb_out, fb_dropped, fb_freed, fb_after) =
        compact_prefix_window_with_focus(pctx, CompactionStrategy::StructuredCheckpoint);
    if let Some((res, used)) = best {
        if fb_freed == 0 || fb_after >= res.3 {
            return finalize_pinned(res, used);
        }
    }
    (fb_out, fb_dropped, fb_freed, fb_after, 0)
}

/// Compacts `msgs` according to `cfg.strategy`, returning
/// `(compacted_messages, est_tokens_freed, est_tokens_after, effective_pinned_prefix)`.
pub fn compact_slice_with_strategy_and_pinned(
    sys_len: usize,
    msgs: &[Message],
    eff_tok: u32,
    thresh: u32,
    emerg: bool,
    cfg: &CompactionConfig,
    pinned_prefix: usize,
) -> (Vec<Message>, u32, u32, usize) {
    let pctx = PrefixTryCtx {
        sys_len,
        msgs,
        eff_tok,
        thresh,
        emerg,
        cfg,
        focus: None,
    };
    let (out, _, freed, after, used_pinned) =
        compact_prefix_preserving_with_focus(&pctx, pinned_prefix);
    (out, freed, after, used_pinned)
}

/// Compacts `msgs` according to `cfg.strategy`.
///
/// Returns `(compacted_messages, est_tokens_freed, est_tokens_after, prefix_preserved)`.
pub fn compact_slice_with_strategy(
    sys_len: usize,
    msgs: &[Message],
    eff_tok: u32,
    thresh: u32,
    emerg: bool,
    cfg: &CompactionConfig,
    pinned_prefix: usize,
) -> (Vec<Message>, u32, u32, bool) {
    let (out, freed, after, used_pinned) = compact_slice_with_strategy_and_pinned(
        sys_len,
        msgs,
        eff_tok,
        thresh,
        emerg,
        cfg,
        pinned_prefix,
    );
    (out, freed, after, used_pinned > 0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompactionBenchmarkCase {
    pub name: String,
    pub system_prompt: String,
    pub tools: Vec<Value>,
    pub messages: Vec<Message>,
    pub threshold_tokens: u32,
    pub pinned_prefix: usize,
    pub expected_signals: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StrategyBenchmarkMetrics {
    pub strategy: CompactionStrategy,
    pub case_name: String,
    pub input_messages: usize,
    pub output_messages: usize,
    pub input_tokens: u32,
    pub output_tokens: u32,
    pub compression_ratio: f64,
    pub prefix_stable_bytes: usize,
    pub total_prefix_bytes: usize,
    pub prefix_cache_hit_rate: f64,
    pub system_and_tools_preserved: bool,
    pub retained_signal_recall: f64,
    pub tool_pairing_valid: bool,
    pub elapsed_us: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StrategyAverageMetrics {
    pub strategy: CompactionStrategy,
    pub avg_compression_ratio: f64,
    pub avg_prefix_cache_hit_rate: f64,
    pub avg_retained_signal_recall: f64,
    pub avg_output_tokens: f64,
    pub all_tool_pairings_valid: bool,
    pub all_system_and_tools_preserved: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompactionBenchmarkReport {
    pub results: Vec<StrategyBenchmarkMetrics>,
    pub averages_by_strategy: Vec<StrategyAverageMetrics>,
}

fn canonical_prefix_bytes(sys: &str, tools: &[Value], msgs: &[Message]) -> Vec<u8> {
    let mut out = serde_json::to_vec(&(sys, tools)).unwrap_or_default();
    for m in msgs {
        out.push(b'\n');
        out.extend(serde_json::to_vec(m).unwrap_or_default());
    }
    out
}

fn common_prefix_bytes(a: &[u8], b: &[u8]) -> usize {
    a.iter().zip(b.iter()).take_while(|(x, y)| x == y).count()
}

fn signal_recall(expected: &[String], msgs: &[Message]) -> f64 {
    if expected.is_empty() {
        return 1.0;
    }
    let hay = serde_json::to_string(msgs).unwrap_or_default().to_ascii_lowercase();
    let hits = expected
        .iter()
        .filter(|sig| hay.contains(&sig.to_ascii_lowercase()))
        .count();
    hits as f64 / expected.len() as f64
}

pub fn default_benchmark_cases() -> Vec<CompactionBenchmarkCase> {
    use impromptu_core::agent::{ToolCall, ToolResult};

    let tools = vec![
        json!({"name": "read_file", "parameters": {"type": "object"}}),
        json!({"name": "run_shell_command", "parameters": {"type": "object"}}),
    ];
    let mut coding_msgs = vec![
        Message::user("Investigate memory spike in packages/compaction/src/lib.rs and preserve KV cache."),
        Message {
            role: "model".into(),
            content: "Reading packages/compaction/src/lib.rs first.".into(),
            calls: vec![ToolCall {
                id: "t1".into(),
                name: "read_file".into(),
                args: json!({"file_path": "packages/compaction/src/lib.rs"}),
                signature: None,
            }],
            ..Default::default()
        },
        Message {
            role: "user".into(),
            content: String::new(),
            results: vec![ToolResult {
                id: "t1".into(),
                name: "read_file".into(),
                output: Ok("pub fn compact_slice() { /* ok */ }".into()),
                parts: vec![],
            }],
            ..Default::default()
        },
    ];
    for i in 0..8 {
        let mut call = Message {
            role: "model".into(),
            content: format!("Running diagnostic step {i}"),
            calls: vec![ToolCall {
                id: format!("c{i}"),
                name: "run_shell_command".into(),
                args: json!({"command": format!("cargo test step_{i}")}),
                signature: None,
            }],
            ..Default::default()
        };
        if i == 2 {
            call.calls[0].args = json!({"command": "cargo test --release cache_probe"});
        }
        let res = Message {
            role: "user".into(),
            content: String::new(),
            results: vec![ToolResult {
                id: format!("c{i}"),
                name: "run_shell_command".into(),
                output: if i == 3 {
                    Err("test cache_probe failed: prefix mismatch".into())
                } else {
                    Ok(format!("step {i} log: {}", "x".repeat(2600)))
                },
                parts: vec![],
            }],
            ..Default::default()
        };
        coding_msgs.push(call);
        coding_msgs.push(res);
    }
    coding_msgs.push(Message::user("Apply minimal fix and re-run verification."));

    vec![CompactionBenchmarkCase {
        name: "coding_debug_prefix_and_tools".into(),
        system_prompt: "You are a concise, thorough autonomous coding agent.".into(),
        tools,
        messages: coding_msgs,
        threshold_tokens: 1200,
        pinned_prefix: 3,
        expected_signals: vec![
            "packages/compaction/src/lib.rs".into(),
            "cargo test --release cache_probe".into(),
            "Apply minimal fix".into(),
        ],
    }]
}

/// Benchmarks all [`CompactionStrategy`] variants deterministically across `cases`.
pub fn benchmark_compaction_strategies(
    cases: &[CompactionBenchmarkCase],
    base_cfg: &CompactionConfig,
) -> CompactionBenchmarkReport {
    let mut results = Vec::with_capacity(cases.len() * CompactionStrategy::ALL.len());
    for case in cases {
        let pre_bytes = canonical_prefix_bytes(&case.system_prompt, &case.tools, &case.messages);
        let sys_tools_bytes = serde_json::to_vec(&(&case.system_prompt, &case.tools))
            .map_or(0, |v| v.len());
        let pre_tok = tok(case.system_prompt.len() + msgs_bytes(&case.messages)).max(1);

        for strategy in CompactionStrategy::ALL {
            let mut cfg = base_cfg.clone();
            cfg.strategy = strategy;
            let start = Instant::now();
            let (out_msgs, _freed, out_tok, _prefix_preserved) = compact_slice_with_strategy(
                case.system_prompt.len(),
                &case.messages,
                pre_tok,
                case.threshold_tokens,
                false,
                &cfg,
                case.pinned_prefix,
            );
            let elapsed_us = start.elapsed().as_micros().min(u64::MAX as u128) as u64;
            let post_bytes = canonical_prefix_bytes(&case.system_prompt, &case.tools, &out_msgs);
            let stable = common_prefix_bytes(&pre_bytes, &post_bytes);
            let total_b = pre_bytes.len().max(1);

            results.push(StrategyBenchmarkMetrics {
                strategy,
                case_name: case.name.clone(),
                input_messages: case.messages.len(),
                output_messages: out_msgs.len(),
                input_tokens: pre_tok,
                output_tokens: out_tok,
                compression_ratio: out_tok as f64 / pre_tok as f64,
                prefix_stable_bytes: stable,
                total_prefix_bytes: pre_bytes.len(),
                prefix_cache_hit_rate: stable as f64 / total_b as f64,
                system_and_tools_preserved: stable >= sys_tools_bytes,
                retained_signal_recall: signal_recall(&case.expected_signals, &out_msgs),
                tool_pairing_valid: tool_pairing_is_valid(&out_msgs),
                elapsed_us,
            });
        }
    }

    let mut averages_by_strategy = Vec::new();
    for strategy in CompactionStrategy::ALL {
        let rows: Vec<&StrategyBenchmarkMetrics> =
            results.iter().filter(|r| r.strategy == strategy).collect();
        let n = rows.len().max(1) as f64;
        averages_by_strategy.push(StrategyAverageMetrics {
            strategy,
            avg_compression_ratio: rows.iter().map(|r| r.compression_ratio).sum::<f64>() / n,
            avg_prefix_cache_hit_rate: rows.iter().map(|r| r.prefix_cache_hit_rate).sum::<f64>() / n,
            avg_retained_signal_recall: rows.iter().map(|r| r.retained_signal_recall).sum::<f64>() / n,
            avg_output_tokens: rows.iter().map(|r| r.output_tokens as f64).sum::<f64>() / n,
            all_tool_pairings_valid: rows.iter().all(|r| r.tool_pairing_valid),
            all_system_and_tools_preserved: rows.iter().all(|r| r.system_and_tools_preserved),
        });
    }

    CompactionBenchmarkReport { results, averages_by_strategy }
}

/// Immutable prefix snapshot captured at `step.done`/`turn.done` for non-blocking background
/// summarization while new tail turns append concurrently.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PrefixSnapshot {
    pub session_id: String,
    pub branch_id: String,
    pub cut_record_id: String,
    pub head_record_id: Option<String>,
    pub cut_seq: u64,
    pub cut_message_index: usize,
    pub sys_len: usize,
    pub prefix_messages: Vec<Message>,
    pub system_sections: BTreeMap<String, String>,
    pub tool_digests: Vec<Value>,
    pub pre_tokens: u32,
    pub strategy: CompactionStrategy,
    pub focus: Option<String>,
    pub cfg: CompactionConfig,
}

/// Typed `compaction.done` checkpoint payload emitted by [`crate::CompactionRuntime`] so
/// `packages/tape` can persist `CompactionCheckpointRecord` without introducing a crate
/// dependency edge from `packages/compaction` to `impromptu_tape`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompactionCheckpointPayload {
    pub session_id: String,
    pub branch_id: String,
    pub boundary_record_id: String,
    pub head_record_id: Option<String>,
    pub boundary_seq: u64,
    pub summary_message: Message,
    pub strategy: CompactionStrategy,
    pub pre_tokens: u32,
    pub post_tokens: u32,
    pub freed_tokens: u32,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub system_sections: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_digests: Vec<Value>,
}

/// Request to capture a tool-pair-safe immutable [`PrefixSnapshot`] up to `desired_cut`.
pub struct PrefixSnapshotRequest<'a> {
    pub session_id: &'a str,
    pub branch_id: &'a str,
    pub messages: &'a [Message],
    pub record_ids: &'a [String],
    pub record_seqs: &'a [u64],
    pub sys_len: usize,
    pub system_sections: BTreeMap<String, String>,
    pub tool_digests: Vec<Value>,
    pub pre_tokens: u32,
    pub desired_cut: usize,
    pub focus: Option<&'a str>,
    pub cfg: &'a CompactionConfig,
}

/// Captures an immutable [`PrefixSnapshot`] aligned backward via [`align_cut_backward`] so
/// neither the summarized prefix nor the remaining uncompacted tail ever splits a
/// `ToolCall`/`ToolResult` pair (`tool_pairing_is_valid()`).
pub fn capture_prefix_snapshot(
    req: PrefixSnapshotRequest<'_>,
) -> Result<Option<PrefixSnapshot>, String> {
    if req.messages.is_empty() {
        return Ok(None);
    }
    if req.record_ids.len() != req.messages.len() || req.record_seqs.len() != req.messages.len() {
        return Err(format!(
            "record_ids ({}) and record_seqs ({}) lengths must match messages ({})",
            req.record_ids.len(),
            req.record_seqs.len(),
            req.messages.len()
        ));
    }
    let mut cut = align_cut_backward(req.messages, req.desired_cut.min(req.messages.len()));
    while cut > 0
        && (!tool_pairing_is_valid(&req.messages[..cut])
            || !tool_pairing_is_valid(&req.messages[cut..]))
    {
        cut = align_cut_backward(req.messages, cut - 1);
    }
    if cut == 0 {
        return Ok(None);
    }
    let cut_record_id = req.record_ids[cut - 1].clone();
    if cut_record_id.trim().is_empty() {
        return Err("cut_record_id must not be empty".into());
    }
    let head_record_id = req.record_ids.get(cut).cloned();
    let cut_seq = req.record_seqs[cut - 1];
    Ok(Some(PrefixSnapshot {
        session_id: req.session_id.to_string(),
        branch_id: req.branch_id.to_string(),
        cut_record_id,
        head_record_id,
        cut_seq,
        cut_message_index: cut,
        sys_len: req.sys_len,
        prefix_messages: req.messages[..cut].to_vec(),
        system_sections: req.system_sections,
        tool_digests: req.tool_digests,
        pre_tokens: req.pre_tokens,
        strategy: req.cfg.strategy,
        focus: req.focus.map(str::to_string),
        cfg: req.cfg.clone(),
    }))
}

/// Summarizes an immutable [`PrefixSnapshot`] into a [`CompactionCheckpointPayload`] while
/// preserving `tool_pairing_is_valid()` on the emitted summary message.
pub fn summarize_prefix_snapshot(
    snap: &PrefixSnapshot,
) -> Result<CompactionCheckpointPayload, String> {
    if snap.prefix_messages.is_empty() {
        return Err("cannot summarize empty PrefixSnapshot".into());
    }
    if !tool_pairing_is_valid(&snap.prefix_messages) {
        return Err("PrefixSnapshot prefix violated tool_pairing_is_valid()".into());
    }
    let body = match snap.strategy {
        CompactionStrategy::ObservationalMemory => {
            observational_summary(&snap.prefix_messages, &snap.cfg)
        }
        _ => skeleton_summary_with_focus_and_prefix(
            &[],
            &snap.prefix_messages,
            &snap.cfg,
            snap.focus.as_deref(),
        ),
    };
    let summary_message = cap_compacted_head_message(
        format!(
            "{MARKER} Background compacted {} prefix messages through {} (strategy={}).\n\n{body}",
            snap.prefix_messages.len(),
            snap.cut_record_id,
            snap.strategy.as_str()
        ),
        Some(CHECKPOINT_CLOSE),
    );
    if !tool_pairing_is_valid(std::slice::from_ref(&summary_message)) {
        return Err("summary message violated tool_pairing_is_valid()".into());
    }
    let post_tokens = tok(snap.sys_len + msgs_bytes(std::slice::from_ref(&summary_message))).max(1);
    let freed_tokens = snap.pre_tokens.saturating_sub(post_tokens);
    Ok(CompactionCheckpointPayload {
        session_id: snap.session_id.clone(),
        branch_id: snap.branch_id.clone(),
        boundary_record_id: snap.cut_record_id.clone(),
        head_record_id: snap.head_record_id.clone(),
        boundary_seq: snap.cut_seq,
        summary_message,
        strategy: snap.strategy,
        pre_tokens: snap.pre_tokens,
        post_tokens,
        freed_tokens,
        system_sections: snap.system_sections.clone(),
        tool_digests: snap.tool_digests.clone(),
    })
}
