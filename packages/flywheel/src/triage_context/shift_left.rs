//! Plain-English, bounded decision context and evidence hydration for
//! `shift_left_ratchet` triage bindings (zero LLM, FS, subprocess, or network I/O).

use super::{
    clip_chars, format_scope_label, is_data_source_path, is_valid_task_id, make_link,
    non_empty_str, scan_task_ids, ContextInput, TriageContext, TriageFinding,
    MAX_CONTEXT_DETAIL_CHARS, MAX_CONTEXT_FINDINGS, MAX_CONTEXT_RELATED_TASKS,
    MAX_CONTEXT_SUMMARY_CHARS,
};
use crate::channel::FLYWHEEL_CHANNEL;
use crate::config::{
    ShiftLeftConfig, DEFAULT_SHIFT_LEFT_COOLDOWN_MS, DEFAULT_SHIFT_LEFT_WINDOW_MS,
};
use crate::landing_gate::has_tag;
use crate::shift_left::{classify_promote_failure, ShiftLeftLedger, ShiftLeftOccurrence};
use crate::triage::{title_case_token, FlywheelBinding};
use impromptu_core::redact::redact_secrets;
use impromptu_core::state::validate_id;
use impromptu_core::state::{node_has_visibility_marker, redact_uri_passwords_in_text, Node};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet};

pub(crate) const MAX_SHIFT_LEFT_REFS_PER_BINDING: usize = 8;
pub(crate) const MAX_OCCURRENCE_SUMMARY_CHARS: usize = 240;
const MAX_REVIEW_EXCERPT_CHARS: usize = 420;
const MAX_REVIEW_SINGLE_CHARS: usize = 360;
const MAX_REVIEW_ITEMS: usize = 4;
const MAX_TASK_TITLE_CHARS: usize = 96;
const MAX_TASK_AREAS_SHOWN: usize = 3;
const MAX_SHIFT_LEFT_BODY_PREVIEW: usize = 880;
const MAX_FAILED_TARGETS_SHOWN: usize = 4;
const RESTRICTED_VISIBILITY_MARKERS: &[&str] = &["owner_only", "private", "self"];

const SHIFT_LEFT_BODY_HEADERS: &[&str] = &[
    "Audit key:",
    "Fingerprint:",
    "Signal:",
    "Sample tasks:",
    "Sample reviews:",
    "Actors:",
    "Required fix:",
    "Problem:",
    "Observed occurrences:",
    "Proposed guard:",
    "Downsides & trade-offs:",
    "Note:",
    "Exit ramp:",
];

const EXIT_RAMP: &str = "If the sampled items share no open, mechanically checkable root cause, \
    close with resolution=\"no_code\" or resolution=\"already_shipped\" instead of forcing a guard.";

#[derive(Clone, Debug)]
pub(crate) struct HydratedReview {
    pub task_id: Option<String>,
    pub excerpt: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct HydratedTask {
    pub title: Option<String>,
    pub status: Option<String>,
    pub areas: BTreeSet<String>,
    pub last_promote_error: Option<String>,
}

/// Bounded, visibility-filtered Store evidence collected for trusted `shift_left_ratchet` items.
#[derive(Clone, Debug, Default)]
pub(crate) struct ShiftLeftHydration {
    pub reviews: HashMap<String, HydratedReview>,
    pub tasks: HashMap<String, HydratedTask>,
    pub blocked_task_ids: HashSet<String>,
    pub blocked_review_ids: HashSet<String>,
    pub ledger: Option<ShiftLeftLedger>,
}

impl ShiftLeftHydration {
    pub(crate) fn ingest_task_node(&mut self, id: &str, node: &Node) {
        if node.deleted {
            return;
        }
        if !has_tag(&node.tags, "task") {
            return;
        }
        if !is_shareable_flywheel_node(node, "task") {
            self.blocked_task_ids.insert(id.to_string());
            return;
        }
        let title = non_empty_str(&node.body, "title").map(|t| {
            let clean = scrub_text(t);
            collapse_balanced(&clean, MAX_TASK_TITLE_CHARS)
        });
        let status = non_empty_str(&node.body, "status")
            .map(str::to_ascii_lowercase)
            .or_else(|| {
                node.tags
                    .iter()
                    .find_map(|t| t.strip_prefix("status:"))
                    .map(|s| s.trim().to_ascii_lowercase())
            })
            .filter(|s| !s.is_empty());
        let areas = extract_task_areas(&node.body);
        let last_promote_error =
            non_empty_str(&node.body, "last_promote_error").and_then(distill_incident_summary);
        self.tasks.insert(
            id.to_string(),
            HydratedTask {
                title: title.filter(|s| !s.is_empty()),
                status,
                areas,
                last_promote_error,
            },
        );
    }

    pub(crate) fn ingest_review_node(&mut self, id: &str, node: &Node) {
        if node.deleted {
            return;
        }
        if !has_tag(&node.tags, "review") {
            return;
        }
        if !is_shareable_flywheel_node(node, "review") {
            self.blocked_review_ids.insert(id.to_string());
            return;
        }
        let task_id = non_empty_str(&node.body, "task_id")
            .filter(|tid| is_valid_task_id(tid))
            .map(str::to_string);
        let excerpt = non_empty_str(&node.body, "comment").and_then(clean_review_excerpt);
        self.reviews.insert(id.to_string(), HydratedReview { task_id, excerpt });
    }

    pub(crate) fn ingest_ledger_node(&mut self, node: &Node) {
        if node.deleted || has_restricted_visibility(node) {
            return;
        }
        if let Ok(ledger) = serde_json::from_value::<ShiftLeftLedger>(node.body.clone()) {
            self.ledger = Some(ledger);
        }
    }
}

fn has_restricted_visibility(node: &Node) -> bool {
    if RESTRICTED_VISIBILITY_MARKERS
        .iter()
        .any(|marker| node_has_visibility_marker(node, marker))
    {
        return true;
    }
    if node.body.get("private").and_then(Value::as_bool) == Some(true) {
        return true;
    }
    if let Some(vis) = non_empty_str(&node.body, "visibility") {
        let bare = vis.strip_prefix("visibility:").unwrap_or(vis);
        if !bare.eq_ignore_ascii_case("public") {
            return true;
        }
    }
    for tag in &node.tags {
        let low = tag.trim().to_ascii_lowercase();
        if low == "private" {
            return true;
        }
        if let Some(vis) = low.strip_prefix("visibility:") {
            if !vis.is_empty() && vis != "public" {
                return true;
            }
        }
    }
    false
}

/// Returns `true` only when `node` is live, carries `required_tag`, has no restricted visibility
/// marker, and belongs exclusively and explicitly to [`FLYWHEEL_CHANNEL`].
pub(crate) fn is_shareable_flywheel_node(node: &Node, required_tag: &str) -> bool {
    if node.deleted || !has_tag(&node.tags, required_tag) || has_restricted_visibility(node) {
        return false;
    }
    let mut saw_channel = false;
    for tag in &node.tags {
        let low = tag.trim().to_ascii_lowercase();
        if let Some(ch) = low.strip_prefix("channel:") {
            let ch = ch.trim();
            if !ch.is_empty() {
                if !ch.eq_ignore_ascii_case(FLYWHEEL_CHANNEL) {
                    return false;
                }
                saw_channel = true;
            }
        }
    }
    if let Some(ch) = non_empty_str(&node.body, "channel") {
        if !ch.eq_ignore_ascii_case(FLYWHEEL_CHANNEL) {
            return false;
        }
        saw_channel = true;
    }
    saw_channel
}

pub(crate) fn collect_valid_meta_ids(metadata: &Value, key: &str, cap: usize) -> Vec<String> {
    let Some(arr) = metadata.get(key).and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for v in arr {
        if out.len() >= cap {
            break;
        }
        let Some(raw) = v.as_str() else {
            continue;
        };
        let Ok(id) = validate_id(key, raw) else {
            continue;
        };
        if seen.insert(id.to_string()) {
            out.push(id.to_string());
        }
    }
    out
}

fn scrub_text(raw: &str) -> String {
    let no_uri_pw = redact_uri_passwords_in_text(raw);
    redact_secrets(&no_uri_pw)
}

fn balance_backticks(mut s: String) -> String {
    if s.matches('`').count() % 2 == 1 {
        if let Some(idx) = s.rfind('`') {
            s.remove(idx);
        }
    }
    s
}

fn clip_balanced(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max_chars {
        return balance_backticks(trimmed.to_string());
    }
    let mut out: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    while out.ends_with(char::is_whitespace) {
        out.pop();
    }
    out = balance_backticks(out);
    out.push('…');
    out
}

fn collapse_balanced(raw: &str, max_chars: usize) -> String {
    let flat = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    clip_balanced(&flat, max_chars)
}

fn is_id_chars(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn is_internal_id_token(raw: &str) -> bool {
    let tok = raw.trim_matches(|c: char| {
        matches!(c, '(' | ')' | '[' | ']' | '`' | ',' | ';' | ':' | '.' | '\'' | '"' | '<' | '>')
    });
    if let Some(rest) = tok.strip_prefix("fw-thread-") {
        return is_id_chars(rest);
    }
    if let Some(rest) = tok
        .strip_prefix("review-node-")
        .or_else(|| tok.strip_prefix("node-"))
    {
        return rest.as_bytes().first().is_some_and(u8::is_ascii_digit) && is_id_chars(rest);
    }
    false
}

fn contains_internal_id(text: &str) -> bool {
    text.split_whitespace().any(is_internal_id_token)
}

fn strip_leading_watermarks(mut s: &str) -> &str {
    loop {
        s = s.trim_start();
        if s.len() >= 10 && s.is_char_boundary(10) && s[..10].eq_ignore_ascii_case("[agents.md") {
            if let Some(end) = s.find(']') {
                s = &s[end + 1..];
                continue;
            }
        }
        if let Some(rest) = s.strip_prefix("<!--") {
            if let Some(end) = rest.find("-->") {
                if rest[..end].to_ascii_lowercase().contains("agents_watermark") {
                    s = &rest[end + 3..];
                    continue;
                }
            }
        }
        return s;
    }
}

fn strip_pointer_parens(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut depth = 0usize;
    let mut start = 0usize;
    for (idx, ch) in text.char_indices() {
        match ch {
            '(' => {
                if depth == 0 {
                    start = idx;
                }
                depth += 1;
            }
            ')' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    let inner = &text[start + 1..idx];
                    let drop = if contains_internal_id(inner) {
                        let low = inner.to_ascii_lowercase();
                        inner.split_whitespace().count() <= 8
                            || ["detail", "review", "finding", "thread", "see "]
                                .iter()
                                .any(|kw| low.contains(kw))
                    } else {
                        false
                    };
                    if !drop {
                        out.push_str(&text[start..=idx]);
                    }
                }
            }
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    if depth > 0 {
        out.push_str(&text[start..]);
    }
    out
}

fn strip_leading_verdict_preamble(text: &str) -> &str {
    let s = text.trim_start();
    let head_end = s
        .char_indices()
        .nth(180)
        .map_or(s.len(), |(idx, _)| idx);
    let head = &s[..head_end];
    let low = head.to_ascii_lowercase();
    let starts_verdict = low.starts_with("changes requested")
        || low.starts_with("round ")
        || low.starts_with("review round ")
        || (low.starts_with('r')
            && low.as_bytes().get(1).is_some_and(u8::is_ascii_digit));
    if !starts_verdict {
        return s;
    }
    let Some(cr_pos) = low.find("changes requested") else {
        return s;
    };
    let after_cr = cr_pos + "changes requested".len();
    if cr_pos > 40 || !head.is_char_boundary(after_cr) {
        return s;
    }
    let tail = &head[after_cr..];
    let mut best: Option<(usize, usize)> = None;
    for delim in ["; ", ". ", " — ", " – ", ": "] {
        if let Some(pos) = tail.find(delim) {
            if best.is_none_or(|(bp, _)| pos < bp) {
                best = Some((pos, delim.len()));
            }
        }
    }
    if let Some((pos, dlen)) = best {
        let next = after_cr + pos + dlen;
        if next <= s.len() && s.is_char_boundary(next) {
            return s[next..].trim_start();
        }
    }
    s[after_cr..].trim_start_matches([' ', ':', ';', '.', '-', '—', '–'])
}

fn split_top_level_clauses(text: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b'.' | b';' if depth == 0 && bytes.get(i + 1) == Some(&b' ') => {
                out.push((&text[start..i], &text[i..i + 2]));
                start = i + 2;
                i += 2;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    if start < text.len() {
        out.push((&text[start..], ""));
    }
    out
}

fn is_pointer_clause(clause: &str) -> bool {
    let low = clause.trim().to_ascii_lowercase();
    let pointer_prefix = [
        "full review in ",
        "full findings in ",
        "full finding ",
        "full file:line findings in ",
        "details in ",
        "see ",
    ]
    .iter()
    .any(|p| low.starts_with(p));
    pointer_prefix
        && (contains_internal_id(clause) || low.trim_end_matches('.').ends_with(" in"))
}

fn is_trailing_nit_clause(clause: &str) -> bool {
    let low = clause.trim().to_ascii_lowercase();
    if low.starts_with("plus non-blocking ") || low.starts_with("plus minor ") {
        return true;
    }
    if let Some(rest) = low.strip_prefix("plus ") {
        let mut parts = rest.split_whitespace();
        if let (Some(n), Some(w)) = (parts.next(), parts.next()) {
            return n.bytes().all(|b| b.is_ascii_digit()) && w.starts_with("non-blocking");
        }
    }
    false
}

fn strip_internal_id_tokens(text: &str) -> String {
    let mut words = Vec::new();
    for raw in text.split_whitespace() {
        if is_internal_id_token(raw) {
            let trailing = raw.trim_start_matches(|c: char| !matches!(c, '.' | ';' | ':' | ','));
            if matches!(trailing, "." | ";" | ":" | ",") {
                if let Some(prev) = words.last_mut() {
                    let p: &mut String = prev;
                    if !p.ends_with(trailing) {
                        p.push_str(trailing);
                    }
                }
            }
            continue;
        }
        if raw == "()" {
            continue;
        }
        words.push(raw.to_string());
    }
    let mut joined = words.join(" ");
    for (from, to) in [(" :", ":"), (" ;", ";"), (" .", "."), (" ,", ","), (" ()", "")] {
        while joined.contains(from) {
            joined = joined.replace(from, to);
        }
    }
    joined.trim().to_string()
}

fn is_item_marker_at(bytes: &[u8], i: usize) -> bool {
    if bytes[i] != b'(' || (i > 0 && !bytes[i - 1].is_ascii_whitespace()) {
        return false;
    }
    let mut j = i + 1;
    if bytes.get(j) == Some(&b'P')
        && bytes.get(j + 1).is_some_and(|b| matches!(b, b'0'..=b'3'))
        && bytes.get(j + 2) == Some(&b'-')
    {
        j += 3;
    }
    let d_start = j;
    while j < bytes.len() && j - d_start < 2 && bytes[j].is_ascii_digit() {
        j += 1;
    }
    j > d_start && bytes.get(j) == Some(&b')') && bytes.get(j + 1) == Some(&b' ')
}

fn format_balanced_review_items(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut starts = Vec::new();
    for i in 0..bytes.len() {
        if is_item_marker_at(bytes, i) {
            starts.push(i);
        }
    }
    if starts.len() < 2 {
        return clip_balanced(text, MAX_REVIEW_SINGLE_CHARS);
    }
    let shown = starts.len().min(MAX_REVIEW_ITEMS);
    let per_item = (MAX_REVIEW_EXCERPT_CHARS / shown).clamp(95, 220);
    let mut lines = Vec::with_capacity(shown + 1);
    for idx in 0..shown {
        let end = starts.get(idx + 1).copied().unwrap_or(text.len());
        let seg = text[starts[idx]..end]
            .trim()
            .trim_end_matches([';', ','])
            .trim();
        if !seg.is_empty() {
            lines.push(clip_balanced(seg, per_item));
        }
    }
    if starts.len() > shown {
        let extra = starts.len() - shown;
        let noun = if extra == 1 { "item" } else { "items" };
        lines.push(format!("(+{extra} more {noun})"));
    }
    lines.join("\n")
}

/// Cleans a review comment into a bounded, secret-redacted, watermark-free excerpt.
pub(crate) fn clean_review_excerpt(raw: &str) -> Option<String> {
    let flat = scrub_text(raw)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let no_wm = strip_leading_watermarks(&flat);
    let no_parens = strip_pointer_parens(no_wm);
    let no_verdict = strip_leading_verdict_preamble(&no_parens);
    let clauses = split_top_level_clauses(no_verdict);
    let mut kept: Vec<(&str, &str)> = clauses
        .into_iter()
        .filter(|(c, _)| !c.trim().is_empty() && !is_pointer_clause(c))
        .collect();
    while kept.len() > 1 && kept.last().is_some_and(|(c, _)| is_trailing_nit_clause(c)) {
        kept.pop();
    }
    let mut rebuilt = String::new();
    let last_idx = kept.len().saturating_sub(1);
    for (idx, (c, sep)) in kept.into_iter().enumerate() {
        rebuilt.push_str(c.trim());
        if idx < last_idx {
            rebuilt.push_str(sep);
        } else if sep.starts_with('.') {
            rebuilt.push('.');
        }
    }
    let cleaned = strip_internal_id_tokens(&rebuilt);
    if cleaned.is_empty() {
        return None;
    }
    let out = format_balanced_review_items(&cleaned);
    (!out.is_empty()).then_some(out)
}

fn split_stage_header(raw: &str) -> (Option<&str>, &str) {
    let t = raw.trim_start();
    let Some((stage, rest)) = t.split_once(' ') else {
        return (None, t);
    };
    if stage.is_empty()
        || !stage
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        return (None, t);
    }
    if let Some(after) = rest.strip_prefix("exited ") {
        if let Some((code, body)) = after.split_once(':') {
            let digits = code.trim().strip_prefix('-').unwrap_or(code.trim());
            if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
                let hdr_len = t.len() - body.len() - 1;
                return (Some(t[..hdr_len].trim()), body.trim_start());
            }
        }
    }
    (None, t)
}

fn unwrap_quoted_error(line: &str) -> &str {
    let t = line.trim();
    if let Some(rest) = t.strip_prefix("Error:") {
        let r = rest.trim();
        return r
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or_else(|| r.trim_start_matches('"').trim_end_matches('"'))
            .trim();
    }
    t
}

fn is_noise_log_line(line: &str) -> bool {
    line.contains(" PASSED")
        || line.ends_with("PASSED")
        || line.ends_with("... ok")
        || line.starts_with("INFO:")
        || line.starts_with("DEBUG:")
        || line.starts_with("Loading:")
        || line.starts_with("Analyzing:")
        || line.starts_with("=== [")
}

fn is_signal_log_line(line: &str) -> bool {
    let low = line.to_ascii_lowercase();
    low.starts_with("error:")
        || low.starts_with("error[")
        || low.starts_with("fail:")
        || low.starts_with("failed:")
        || low.starts_with("timeout:")
        || [
            "panicked at",
            "timed out",
            "failed:",
            "did not reflect",
            "connection refused",
            "could not compile",
            "build failed",
            "test result: failed",
            "returned 4",
            "returned 5",
        ]
        .iter()
        .any(|needle| low.contains(needle))
}

/// Distills a potentially multi-kilobyte incident/rollback log into bounded, redacted failure lines.
pub(crate) fn distill_incident_detail(raw: &str, max_chars: usize) -> Option<String> {
    let scrubbed = scrub_text(raw);
    let trimmed = scrubbed.trim();
    if trimmed.is_empty() {
        return None;
    }
    let failed_targets = classify_promote_failure(trimmed).failed_targets;
    let (stage_hdr, after_stage) = split_stage_header(trimmed);
    let mut non_noise = Vec::new();
    let mut signals = Vec::new();
    for seg in after_stage.split('\n').flat_map(|l| l.split("\\n")) {
        let line = seg.trim_end_matches('\r').trim_end_matches("\\r").trim();
        if line.is_empty() || is_noise_log_line(line) {
            continue;
        }
        let cleaned = strip_internal_id_tokens(line);
        if cleaned.is_empty() {
            continue;
        }
        if is_signal_log_line(&cleaned) {
            let skip_dup_fail = !failed_targets.is_empty() && cleaned.starts_with("FAIL:");
            if !skip_dup_fail && signals.len() < 3 {
                let unwrapped = unwrap_quoted_error(&cleaned).to_string();
                if !unwrapped.is_empty() && !signals.contains(&unwrapped) {
                    signals.push(unwrapped);
                }
            }
        }
        if non_noise.len() < 3 {
            non_noise.push(unwrap_quoted_error(&cleaned).to_string());
        }
    }

    let mut lines = Vec::new();
    if !failed_targets.is_empty() {
        let shown: Vec<&str> = failed_targets
            .iter()
            .take(MAX_FAILED_TARGETS_SHOWN)
            .map(String::as_str)
            .collect();
        let suffix = if failed_targets.len() > shown.len() {
            format!(" (+{} more)", failed_targets.len() - shown.len())
        } else {
            String::new()
        };
        let target_line = format!("Failed targets: {}{suffix}", shown.join(", "));
        lines.push(match stage_hdr {
            Some(hdr) => format!("{hdr} — {target_line}"),
            None => target_line,
        });
        lines.extend(signals);
    } else {
        let chosen = if signals.is_empty() { non_noise } else { signals };
        for (idx, line) in chosen.into_iter().enumerate() {
            if idx == 0 {
                if let Some(hdr) = stage_hdr {
                    if !line.starts_with(hdr) {
                        lines.push(format!("{hdr}: {line}"));
                        continue;
                    }
                }
            }
            lines.push(line);
        }
    }
    if lines.is_empty() {
        lines.push(stage_hdr?.to_string());
    }
    let joined = lines
        .into_iter()
        .map(|l| clip_balanced(&l, max_chars.min(360)))
        .collect::<Vec<_>>()
        .join("\n");
    Some(clip_balanced(&joined, max_chars))
}

/// Single-line bounded incident summary stored on [`ShiftLeftOccurrence::summary`].
pub(crate) fn distill_incident_summary(raw: &str) -> Option<String> {
    let det = distill_incident_detail(raw, MAX_OCCURRENCE_SUMMARY_CHARS)?;
    let flat = det.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" · ");
    (!flat.is_empty()).then(|| clip_balanced(&flat, MAX_OCCURRENCE_SUMMARY_CHARS))
}

fn is_shift_left_header(line: &str) -> bool {
    SHIFT_LEFT_BODY_HEADERS.iter().any(|h| line.starts_with(h))
}

fn extract_detail_from_body(body: &str) -> Option<String> {
    let mut in_detail = false;
    let mut detail_lines = Vec::new();
    let mut freeform = Vec::new();
    let mut saw_structured_section = false;
    for raw in body.lines() {
        let t = raw.trim();
        if let Some(rest) = t.strip_prefix("Detail:") {
            in_detail = true;
            let r = rest.trim();
            if !r.is_empty() {
                detail_lines.push(r);
            }
            continue;
        }
        if is_shift_left_header(t) {
            in_detail = false;
            if t.starts_with("Problem:") || t.starts_with("Observed occurrences:") {
                saw_structured_section = true;
            }
            continue;
        }
        if t.is_empty() {
            continue;
        }
        if in_detail {
            detail_lines.push(t);
        } else if !saw_structured_section {
            freeform.push(t);
        }
    }
    if !detail_lines.is_empty() {
        return Some(detail_lines.join("\n"));
    }
    if !saw_structured_section && !freeform.is_empty() {
        return Some(freeform.join("\n"));
    }
    None
}

fn extract_task_areas(body: &Value) -> BTreeSet<String> {
    let mut areas = BTreeSet::new();
    let Some(arr) = body.get("file_scopes").and_then(Value::as_array) else {
        return areas;
    };
    for v in arr {
        let Some(raw) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let mut segs = raw.split('/').filter(|s| !s.is_empty());
        let Some(first) = segs.next() else {
            continue;
        };
        if first.contains('*') || first.contains('?') {
            continue;
        }
        let area = if matches!(first, "plugins" | "skills") {
            match segs.next() {
                Some(sec) if !sec.contains('*') && !sec.contains('?') && !sec.contains('{') => {
                    format!("{first}/{sec}")
                }
                _ => first.to_string(),
            }
        } else {
            first.to_string()
        };
        areas.insert(area);
    }
    areas
}

fn format_area_set(areas: &BTreeSet<String>) -> String {
    let shown: Vec<&str> = areas.iter().take(MAX_TASK_AREAS_SHOWN).map(String::as_str).collect();
    if areas.len() > shown.len() {
        format!("{} +{}", shown.join(", "), areas.len() - shown.len())
    } else {
        shown.join(", ")
    }
}

fn disjoint_areas_label(tasks: &[&HydratedTask]) -> Option<String> {
    let mut sets: Vec<BTreeSet<&str>> = Vec::new();
    for t in tasks {
        if t.areas.is_empty() {
            continue;
        }
        let non_spec: BTreeSet<&str> = t
            .areas
            .iter()
            .map(String::as_str)
            .filter(|a| *a != "specs")
            .collect();
        if !non_spec.is_empty() {
            sets.push(non_spec);
        } else {
            sets.push(t.areas.iter().map(String::as_str).collect());
        }
    }
    if sets.len() < 2 {
        return None;
    }
    let mut seen = HashSet::new();
    for set in &sets {
        for area in set {
            if !seen.insert(*area) {
                return None;
            }
        }
    }
    let labels: Vec<String> = sets
        .iter()
        .take(3)
        .map(|s| {
            let owned: BTreeSet<String> = s.iter().map(|a| (*a).to_string()).collect();
            format_area_set(&owned)
        })
        .collect();
    Some(labels.join(" vs. "))
}

fn format_duration_label(ms: i64) -> String {
    const DAY: i64 = 86_400_000;
    const HOUR: i64 = 3_600_000;
    const MIN: i64 = 60_000;
    if ms >= DAY && ms % DAY == 0 {
        format!("{}-day", ms / DAY)
    } else if ms >= HOUR && ms % HOUR == 0 {
        format!("{}-hour", ms / HOUR)
    } else if ms >= MIN {
        format!("{}-minute", (ms / MIN).max(1))
    } else {
        format!("{}-second", (ms / 1_000).max(1))
    }
}

pub(crate) struct ShiftLeftGuidance {
    pub rule_label: Option<&'static str>,
    pub broad_tag: bool,
    pub why: &'static str,
    pub rec_body: &'static str,
    pub downsides: &'static str,
}

impl ShiftLeftGuidance {
    pub(crate) fn recommendation(&self) -> String {
        format!("{} {EXIT_RAMP}", self.rec_body)
    }
}

fn review_defect_guidance(cls: &str) -> ShiftLeftGuidance {
    let g = |rule_label, broad_tag, why, rec_body, downsides| ShiftLeftGuidance {
        rule_label: Some(rule_label),
        broad_tag,
        why,
        rec_body,
        downsides,
    };
    match cls {
        "correctness" => g(
            "Correctness",
            true,
            "Logic or state-handling bugs force extra review rounds and can break user-visible behavior when they slip through.",
            "Inspect the sampled rejections for one shared invariant or buggy helper. Prefer a focused unit/property test or an tools/eval/ regression fixture over a static tools/verify/doctor.sh rule.",
            "Semantic logic bugs are a poor fit for static checks: heuristic rules trigger false positives on valid code while missing real defects, add verifier bloat, runtime, and merge friction, and spend a P1 task when each bug already has its own test.",
        ),
        "safety" => g(
            "Safety",
            true,
            "Auth, trust-boundary, or resource-safety defects can expose data, bypass gates, or crash the process if repeated.",
            "Check whether the rejections share one missing enforcement seam or unsafe API pattern. Prefer a single fail-closed helper and adversarial test; add a tools/verify/doctor.sh rule only for an exact forbidden call.",
            "Broad safety regexes cause false positives around legitimate wrappers while giving false confidence against subtle bypasses. Extra tools/verify/doctor.sh rules also add verifier bloat, runtime, and merge friction when a static check is a poor fit.",
        ),
        "boundary" => g(
            "Boundary",
            true,
            "Boundary defects let invalid inputs, mismatched schemas, or drifted lifecycle contracts cross module seams.",
            "Check whether the rejections share one contract, identifier, or validation seam. Prefer a shared typed parser/validator or targeted regression test over a broad tools/verify/doctor.sh rule.",
            "Static heuristics over broad boundary bugs often produce false positives that block valid changes while missing rephrased bugs. Each new tools/verify/doctor.sh rule adds verifier bloat, runtime, maintenance, and merge friction across parallel tasks, and is a poor fit for unrelated runtime bugs.",
        ),
        "missing_test" => g(
            "Missing test",
            false,
            "Repeated missing-test rejections delay landing and leave edge cases or failure paths unprotected against regressions.",
            "Check whether the same test gap (e.g. a shared parity suite or fixture harness) recurred. Add the missing reusable test helper or targeted tools/eval/ case rather than counting test files in tools/verify/doctor.sh.",
            "Static test-presence rules trigger false positives on refactors or doc-adjacent edits without proving test quality, and add verifier bloat, runtime, and merge friction; behavioral coverage is a poor fit for a static check.",
        ),
        "spec_gap" => g(
            "Spec gap",
            true,
            "Spec-to-code mismatches send changes back for rework when assumptions, schemas, or edge cases diverge from live contracts.",
            "Separate mechanically checkable manifest/schema/TOML parity from prose intent. Only enforce exact structural invariants in tools/verify/doctor.sh; keep semantic spec gaps in tools/eval/ or review checklists (never English-prose regexes).",
            "Prose-level spec checks are a poor fit for static gates: they hit heavy false positives on benign wording while missing rephrased violations, and add substantial verifier bloat, runtime, and merge friction in tools/verify/doctor.sh.",
        ),
        "hygiene" => g(
            "Hygiene",
            false,
            "Repeated code-hygiene rejections waste reviewer attention on mechanical mistakes that a fast check can catch upfront.",
            "Verify the rejections repeat the same concrete pattern, then add a narrow, mechanically decidable compiler lint, formatter rule, or tools/verify/doctor.sh check (with positive and negative fixtures).",
            "Over-broad hygiene patterns cause false positives in strings, comments, or tests and force noisy workarounds. Adding another rule to tools/verify/doctor.sh also grows verifier bloat, runtime, and merge friction across parallel changes.",
        ),
        "scope" => g(
            "Scope",
            false,
            "Out-of-scope edits raise review cost, widen blast radius, and trigger merge conflicts with parallel slices.",
            "Check whether the rejections crossed the same protected or generated path boundary, and consider a narrow, mechanically decidable path/diff-scope check in tools/verify/doctor.sh or task dispatch.",
            "Rigid scope gates cause false positives on legitimate lockfile, manifest, or generated-bundle updates, add verifier runtime, maintenance, and merge friction, and cannot judge whether an edit was conceptually minimal.",
        ),
        "concurrency" => g(
            "Concurrency",
            true,
            "Races, stale pre-await state, and unguarded shared globals produce flaky tests and intermittent production bugs.",
            "Check whether the rejections share one exact hazard (such as an unguarded global mutation) versus distinct async/ordering bugs. Add a narrow static check only for an exact forbidden API; otherwise rely on deterministic concurrency tests or shared locking.",
            "Async ordering and TOCTOU races are a poor fit for static checks: pattern rules create false positives on properly synchronized code while missing real interleavings, and expand tools/verify/doctor.sh bloat, runtime, and merge friction.",
        ),
        "doc_drift" => g(
            "Doc drift",
            false,
            "Stale docs, schemas, or generated references mislead operators and agents and cause avoidable follow-up edits.",
            "Check whether the drift is a mechanically decidable parity gap (such as generated manifests, config keys, or file-list indexes) and wire a focused check in tools/verify/doctor.sh; skip prose-meaning checks.",
            "Checking prose freshness statically is a poor fit and triggers false positives on harmless edits, while extra parity tables in tools/verify/doctor.sh add verifier bloat, runtime, and merge friction when files move.",
        ),
        "performance" => g(
            "Performance",
            false,
            "Repeated performance regressions inflate latency, memory, token cost, or bundle size across hot paths.",
            "Check whether the rejections share one measurable bottleneck or hot-path anti-pattern. Prefer a targeted benchmark, existing budget ratchet, or bounded-query test over a new ad-hoc regex in tools/verify/doctor.sh.",
            "Static performance rules are a poor fit for real workload costs, producing false positives on cold paths while missing algorithmic regressions; noisy benchmarks or extra gates also add verifier runtime, bloat, and merge friction.",
        ),
        "oss_purity" => g(
            "OSS purity",
            false,
            "Internal paths, hostnames, handles, or secrets in open-source trees block export and risk leaking private details.",
            "Confirm the leaked token class is not already caught by pre_push_audit.sh or the denylist, then add a focused, mechanically decidable pattern or boundary rule in the export/purity verifier with a regression test.",
            "Overly generic denylist tokens cause false positives on standard third-party identifiers or common words, and duplicating checks across tools/verify/doctor.sh adds verifier bloat, runtime, and merge friction.",
        ),
        "other" => g(
            "Other",
            true,
            "Uncategorized rejections hit the repeat count, which usually signals mixed one-off issues rather than a single defect pattern.",
            "Read each sampled review directly before proposing any change; only add a targeted test or narrow check if both truly share one repeatable failure mode.",
            "Because \"other\" is a catch-all bucket, forcing a static check is almost always a poor fit: it risks false positives, wasted P1 worker/review cycles, and extra verifier bloat, runtime, and merge friction.",
        ),
        _ => ShiftLeftGuidance {
            rule_label: None,
            broad_tag: true,
            why: "Repeated review rejections under this label add rework cycles when they stem from a shared underlying gap.",
            rec_body: "Inspect the sampled rejections to confirm they share one concrete, repeatable failure mode before adding a targeted test, tools/eval/ fixture, or narrow tools/verify/doctor.sh check.",
            downsides: "Forcing a static check without a shared structural cause is a poor fit: it causes false positives, wastes worker/review cycles, and adds verifier bloat, runtime, and merge friction.",
        },
    }
}

fn canary_rollback_guidance(defect_class: &str) -> ShiftLeftGuidance {
    let sub = defect_class
        .strip_prefix("canary_rollback_")
        .unwrap_or(defect_class);
    let g = |rule_label, why, rec_body, downsides| ShiftLeftGuidance {
        rule_label: Some(rule_label),
        broad_tag: false,
        why,
        rec_body,
        downsides,
    };
    if sub == "ui_probe_failed" || sub.starts_with("ui_probe") {
        return g(
            "Canary rollback · UI probe",
            "Repeated live UI probe rollbacks block UI promotions and revert landed changes after an overlay swap or restart.",
            "Investigate live UI probe, startup, endpoint latency, overlay-swap, and restart behavior (plus whether the probe endpoint stalled under load). Do not add a static tools/verify/doctor.sh regex; add a runtime/integration test or probe fix only for a confirmed defect.",
            "Live probe timeouts are a poor fit for static checks. Tightening probes blindly causes false positives and extra rollbacks under load, loosening timeouts can mask real outages, and unneeded verifier rules add bloat, runtime, and merge friction.",
        );
    }
    if sub == "health_probe_failed" || sub.starts_with("health_probe") || sub.contains("probe") {
        return g(
            "Canary rollback · Health probe",
            "Repeated health or readiness probe rollbacks halt promotions when the live service fails to respond or reflect a new rollout.",
            "Investigate probe, startup, readiness latency, connection-drop, and restart/swap timing (such as a concurrent restart during /readyz polling). Do not add a static tools/verify/doctor.sh regex; fix the rollout/readiness path or add an integration test only if reproducible.",
            "Transient network or restart races are a poor fit for static checks. Over-eager checks cause false positives and stall healthy promotes, longer probe waits delay rollback on real failures, and extra verifier code adds bloat, runtime, and merge friction.",
        );
    }
    if sub == "restart_failed" || sub == "exec_file_busy" {
        return g(
            "Canary rollback · Restart",
            "Repeated restart or binary-swap failures abort promotions and leave the service pinned on the previous release.",
            "Inspect service restart sequencing, atomic binary replacement, and shutdown/startup logs. Do not add a static tools/verify/doctor.sh regex; fix the deploy/restart seam and add a targeted staging test if reproducible.",
            "Process-lifecycle failures are a poor fit for static checks; synthetic guards cause false positives, while heavier staging checks add rollout runtime, maintenance bloat, and merge friction.",
        );
    }
    if sub.starts_with("timeout") || sub.ends_with("_timeout") {
        return g(
            "Canary rollback · Timeout",
            "Repeated canary or test timeouts stall the promote lane and waste rebuild/retry cycles.",
            "Profile the timed-out target or stage to separate a real hang/regression from load, contention, or undersized sharding. Fix the slow path, shard the test, or bound the wait rather than adding a static tools/verify/doctor.sh regex.",
            "Timeouts are a poor fit for static checks. Raising limits blindly hides hangs and stretches CI runtime, while stricter static rules cause false positives and add verifier bloat and merge friction.",
        );
    }
    if sub.starts_with("build") || sub == "gate_frontend_build" {
        return g(
            "Canary rollback · Build",
            "Repeated post-merge build failures roll back promotions that should have failed before landing.",
            "Check why the failing target or frontend bundle was missed before submit (missing target in pre-merge build, stale generated output, or cross-change interaction) and close that exact build-gate gap.",
            "Expanding every pre-merge build adds CI runtime and queue latency; ad-hoc static build checks risk false positives, verifier bloat, and merge friction when the failure was a one-off conflict.",
        );
    }
    if sub.starts_with("test_") || sub == "tests_failed" || sub == "test" {
        return g(
            "Canary rollback · Test failure",
            "Repeated canary test failures revert promotions and may indicate a flaky test or a missing pre-merge target.",
            "Inspect the failing test target(s) to confirm whether they are flaky, environment-dependent, or omitted from pre-merge checks. Deflake the test or include the exact target in scoped verification rather than adding a static regex.",
            "Adding unrelated static rules is a poor fit for runtime test failures and causes false positives; running broad extra suites on every change adds verifier runtime, bloat, and merge friction.",
        );
    }
    if sub.starts_with("gate_") {
        return g(
            "Canary rollback · Verifier gate",
            "Repeated rollbacks on an existing verifier gate mean changes drifted between pre-merge checks and promotion.",
            "Compare the pre-merge and promotion invocations of the existing gate (flags, environment, or stacked-change interaction) and align them instead of duplicating the rule in tools/verify/doctor.sh.",
            "Duplicating an existing gate adds false positives, verifier bloat, runtime, and merge friction without fixing the invocation or rebase-skew gap.",
        );
    }
    if sub == "cli_arg_error" {
        return g(
            "Canary rollback · CLI mismatch",
            "Repeated CLI argument errors during promotion indicate flag drift between deploy scripts and the shipped binary.",
            "Add a focused CLI/script flag-parity or dry-run invocation test covering the mismatched command and confirm rolling-upgrade compatibility.",
            "Regex-scanning CLI flags statically is brittle and causes false positives on refactors; extra verifier hooks add bloat, runtime, and merge friction if a single smoke test suffices.",
        );
    }
    if sub.starts_with("stage_dev") || sub.contains("_exit_") || sub.contains("_spawn_failed") {
        return g(
            "Canary rollback · Staging failure",
            "Repeated staging-stage exits block promotion before the new revision can reach the live service.",
            "Inspect the failing staging command, exit code, and target output to see whether a missing pre-merge check, flaky stage step, or environment issue caused both exits. Fix the stage script or add a targeted regression test rather than a broad static regex.",
            "Generic exit-code buckets can group unrelated staging errors, making a static check a poor fit. Broad guards cause false positives and add verifier bloat, runtime, and merge friction.",
        );
    }
    if sub == "panic" {
        return g(
            "Canary rollback · Panic",
            "Repeated panics during canary verification crash the candidate revision and force rollback.",
            "Reproduce the panic stack trace, replace the panicking path with explicit error handling, and add a targeted regression test (or a narrow lint only if the same forbidden panic pattern recurred).",
            "Blanket static panic bans can cause false positives on test or invariant code and add verifier bloat, runtime, and merge friction without catching runtime-state bugs.",
        );
    }
    g(
        "Canary rollback",
        "Repeated canary rollbacks revert promotions and delay landed changes from reaching the live service.",
        "Inspect both rollback errors to confirm a shared root cause (deploy script, runtime regression, or missing pre-merge test) before adding a targeted test or check.",
        "Unclassified rollbacks often span distinct causes and are a poor fit for a static rule; premature guards risk false positives, verifier bloat, runtime, and merge friction.",
    )
}

pub(crate) fn lookup_shift_left_guidance(
    source_kind: Option<&str>,
    defect_class: Option<&str>,
) -> ShiftLeftGuidance {
    let kind = source_kind.unwrap_or("").trim().to_ascii_lowercase();
    let cls = defect_class.unwrap_or("").trim().to_ascii_lowercase();
    if kind == "canary_rollback" || cls.starts_with("canary_rollback_") {
        return canary_rollback_guidance(&cls);
    }
    match kind.as_str() {
        "fast_track_escape" => ShiftLeftGuidance {
            rule_label: Some("Fast-track escape"),
            broad_tag: false,
            why: "Repeated fast-track invalidations show changes bypassed a check or exceeded fast-track eligibility and had to be re-verified.",
            rec_body: "Inspect why the fast-track lane was invalidated and tighten the exact eligibility predicate or add a targeted unit test for the missed case.",
            downsides: "Over-tightening fast-track rules creates false positives that push safe small changes onto the slower full path, adding runtime, verifier bloat, and merge friction.",
        },
        "landing_blocked" => ShiftLeftGuidance {
            rule_label: Some("Landing blocked"),
            broad_tag: false,
            why: "Repeated landing-gate blocks stall ready tasks right before close and point to a missing earlier check or workflow mismatch.",
            rec_body: "Check whether the same gate condition blocked both tasks and shift that exact check earlier into worker handoff or pre-review verification (or fix a misleading gate error).",
            downsides: "Mirroring a landing gate as a loose static check risks false positives on in-progress drafts and adds verifier bloat, runtime, and merge friction when the gate already catches the issue.",
        },
        "human_feedback_incident" => ShiftLeftGuidance {
            rule_label: Some("Repeated P0 feedback"),
            broad_tag: true,
            why: "Multiple resolved P0 feedback tasks landed in the same area, signaling a user-visible regression hotspot if they share a cause.",
            rec_body: "Compare the resolved feedback tasks for a shared broken interaction or invariant. Prefer an end-to-end/CDP regression test or shared primitive fix over a static tools/verify/doctor.sh rule.",
            downsides: "User-facing P0 bugs grouped by area are often distinct and a poor fit for static checks; brittle guards cause false positives, and extra checks add verifier bloat, runtime, and merge friction.",
        },
        "health_axiom_drift" => ShiftLeftGuidance {
            rule_label: Some("Recurring health drift"),
            broad_tag: false,
            why: "The same health-suite rule was cleared and then reintroduced, so advisory checks alone did not keep it fixed.",
            rec_body: "Inspect the recurring health rule and decide whether to tighten the existing structural invariant, make the rule deterministic/blocking, or fix the workflow reintroducing it.",
            downsides: "Promoting a noisy or telemetry-sensitive rule to a hard gate causes false positives that block unrelated changes, and extra verifier logic adds bloat, runtime, and merge friction.",
        },
        _ => review_defect_guidance(&cls),
    }
}

pub(crate) fn format_shift_left_headline(
    source_kind: Option<&str>,
    defect_class: Option<&str>,
    count: Option<usize>,
    guidance: &ShiftLeftGuidance,
) -> String {
    let kind = source_kind.unwrap_or("").trim().to_ascii_lowercase();
    let cls = defect_class.unwrap_or("unknown").trim();
    let n_prefix = count.map_or_else(|| "Repeated".to_string(), |c| c.to_string());
    let plural = count != Some(1);
    if kind == "canary_rollback" || cls.starts_with("canary_rollback_") {
        let noun = if plural { "canary rollbacks" } else { "canary rollback" };
        let sub = guidance
            .rule_label
            .and_then(|l| l.strip_prefix("Canary rollback · "))
            .map(str::to_string)
            .unwrap_or_else(|| {
                let raw = cls.strip_prefix("canary_rollback_").unwrap_or(cls);
                title_case_token(raw).to_ascii_lowercase()
            });
        return format!("{n_prefix} {noun}: {sub}");
    }
    match kind.as_str() {
        "fast_track_escape" => {
            let noun = if plural { "fast-track escapes" } else { "fast-track escape" };
            format!("{n_prefix} {noun} ({cls})")
        }
        "landing_blocked" => {
            let noun = if plural { "landing-gate blocks" } else { "landing-gate block" };
            let sub = cls.strip_prefix("landing_blocked_").unwrap_or(cls);
            format!("{n_prefix} {noun}: {sub}")
        }
        "human_feedback_incident" => {
            let noun = if plural { "P0 feedback incidents" } else { "P0 feedback incident" };
            let sub = cls.strip_prefix("feedback_").unwrap_or(cls);
            format!("{n_prefix} {noun} in {sub}")
        }
        "health_axiom_drift" => {
            let noun = if plural { "regressions" } else { "regression" };
            let sub = cls.strip_prefix("axiom_drift_").unwrap_or(cls);
            format!("{n_prefix} health-rule {noun}: {sub}")
        }
        _ => {
            let noun = if plural { "review rejections" } else { "review rejection" };
            format!("{n_prefix} {noun} tagged \"{cls}\"")
        }
    }
}

fn format_task_location(task: Option<&HydratedTask>) -> Option<String> {
    let t = task?;
    let mut parts = Vec::new();
    if !t.areas.is_empty() {
        parts.push(format_area_set(&t.areas));
    }
    if let Some(ref st) = t.status {
        parts.push(st.clone());
    }
    (!parts.is_empty()).then(|| clip_balanced(&parts.join(" · "), 120))
}

fn format_task_finding_summary(tid: Option<&str>, task: Option<&HydratedTask>, fallback: &str) -> String {
    match (tid, task.and_then(|t| t.title.as_deref())) {
        (Some(id), Some(title)) => clip_balanced(&format!("{id} · {title}"), 140),
        (Some(id), None) => format!("{id} · {fallback}"),
        (None, Some(title)) => clip_balanced(title, 140),
        (None, None) => fallback.to_string(),
    }
}

fn parse_persisted_sample_findings(metadata: &Value) -> Vec<TriageFinding> {
    let Some(arr) = metadata.get("sample_findings").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for v in arr {
        if out.len() >= MAX_CONTEXT_FINDINGS {
            break;
        }
        let Some(sum) = non_empty_str(v, "summary") else {
            continue;
        };
        let summary = collapse_balanced(&strip_internal_id_tokens(&scrub_text(sum)), 160);
        if summary.is_empty() {
            continue;
        }
        let location = non_empty_str(v, "location")
            .map(|l| collapse_balanced(&scrub_text(l), 120))
            .filter(|s| !s.is_empty());
        let detail = non_empty_str(v, "detail")
            .map(|d| {
                d.lines()
                    .map(|ln| clip_balanced(&strip_internal_id_tokens(&scrub_text(ln)), 360))
                    .filter(|ln| !ln.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .filter(|s| !s.is_empty());
        out.push(TriageFinding { summary, location, detail });
    }
    out
}

fn findings_from_occurrences(
    occs: &[ShiftLeftOccurrence],
    hydration: &ShiftLeftHydration,
    updated_at_ms: i64,
    sample_tasks: &[String],
) -> Vec<TriageFinding> {
    let mut out = Vec::new();
    for (idx, occ) in occs.iter().rev().enumerate() {
        if out.len() >= MAX_CONTEXT_FINDINGS {
            break;
        }
        if updated_at_ms > 0
            && occ.ts_ms > updated_at_ms
            && !occ.task_id.as_ref().is_some_and(|t| sample_tasks.contains(t))
        {
            continue;
        }
        let Some(ref raw_sum) = occ.summary else {
            continue;
        };
        let tid = occ.task_id.as_deref().filter(|id| is_valid_task_id(id));
        if tid.is_some_and(|id| hydration.blocked_task_ids.contains(id)) {
            continue;
        }
        if occ
            .review_id
            .as_deref()
            .is_some_and(|rid| hydration.blocked_review_ids.contains(rid))
        {
            continue;
        }
        let detail = collapse_balanced(&strip_internal_id_tokens(&scrub_text(raw_sum)), 320);
        if detail.is_empty() {
            continue;
        }
        let task = tid.and_then(|id| hydration.tasks.get(id));
        let fallback = format!("Occurrence #{}", idx + 1);
        out.push(TriageFinding {
            summary: format_task_finding_summary(tid, task, &fallback),
            location: format_task_location(task),
            detail: Some(detail),
        });
    }
    out
}

fn build_compact_summary(
    findings: &[TriageFinding],
    body_detail: Option<&str>,
    prefer_detail: bool,
) -> Option<String> {
    if prefer_detail {
        if let Some(det) = body_detail {
            return Some(collapse_balanced(det, MAX_CONTEXT_SUMMARY_CHARS));
        }
    }
    if !findings.is_empty() {
        let mut parts = Vec::new();
        for f in findings.iter().take(3) {
            let label = if let Some((id, title)) = f.summary.split_once(" · ") {
                format!("{id} ({})", clip_balanced(title, 56))
            } else {
                clip_balanced(&f.summary, 64)
            };
            parts.push(label);
        }
        let mut joined = parts.join(" · ");
        if findings.len() > 3 {
            joined.push_str(&format!(" (+{} more)", findings.len() - 3));
        }
        return Some(clip_balanced(&joined, MAX_CONTEXT_SUMMARY_CHARS));
    }
    body_detail.map(|d| collapse_balanced(d, MAX_CONTEXT_SUMMARY_CHARS))
}

fn format_shift_left_scope_label(file_scopes: &[String]) -> Option<String> {
    if file_scopes.is_empty() {
        return None;
    }
    if file_scopes.len() <= 3 && !file_scopes.iter().any(|p| is_data_source_path(p)) {
        return Some(format!("Candidate targets: {}", file_scopes.join(", ")));
    }
    format_scope_label(file_scopes, None, None).map(|s| format!("Candidate targets: {s}"))
}

pub(crate) fn build_shift_left_context(
    inp: ContextInput<'_>,
    prio: i64,
    file_scopes: Vec<String>,
) -> TriageContext {
    let defect = non_empty_str(inp.metadata, "defect_class");
    let source_kind = non_empty_str(inp.metadata, "source_kind");
    let fingerprint = non_empty_str(inp.metadata, "fingerprint");
    let count = inp.metadata.get("count").and_then(Value::as_u64).map(|n| n as usize);
    let threshold = inp.metadata.get("threshold").and_then(Value::as_u64);
    let (window_ms, cooldown_ms) = inp.shift_left_cfg.map_or(
        (DEFAULT_SHIFT_LEFT_WINDOW_MS, DEFAULT_SHIFT_LEFT_COOLDOWN_MS),
        |c: &ShiftLeftConfig| (c.window_ms, c.cooldown_ms),
    );
    let window_label = format_duration_label(window_ms);
    let guidance = lookup_shift_left_guidance(source_kind, defect);
    let headline = format_shift_left_headline(source_kind, defect, count, &guidance);
    let is_review = matches!(
        source_kind.map(str::to_ascii_lowercase).as_deref(),
        Some("review_shift_left" | "review_defect")
    );
    let is_rollback = source_kind.is_some_and(|k| k.eq_ignore_ascii_case("canary_rollback"))
        || defect.is_some_and(|d| d.starts_with("canary_rollback_"));

    let body_detail = extract_detail_from_body(inp.body)
        .and_then(|d| distill_incident_detail(&d, MAX_CONTEXT_DETAIL_CHARS));

    let mut findings = Vec::new();
    let mut related_task_ids = Vec::new();
    let mut sampled_tasks: Vec<&HydratedTask> = Vec::new();
    let mut newer_occurrences = 0usize;
    let mut only_latest_error = false;
    let mut findings_cover_detail = false;
    let mut prefer_detail_summary = false;
    let mut had_refs = false;

    if inp.trusted {
        let hyd = inp.shift_left_hydration;
        let sample_reviews =
            collect_valid_meta_ids(inp.metadata, "sample_review_ids", MAX_SHIFT_LEFT_REFS_PER_BINDING);
        let raw_sample_tasks =
            collect_valid_meta_ids(inp.metadata, "sample_task_ids", MAX_SHIFT_LEFT_REFS_PER_BINDING);
        had_refs = !sample_reviews.is_empty() || !raw_sample_tasks.is_empty();

        let is_blocked_task = |id: &str| hyd.is_some_and(|h| h.blocked_task_ids.contains(id));
        let mut seen = HashSet::new();
        for id in &raw_sample_tasks {
            if is_valid_task_id(id)
                && !is_blocked_task(id)
                && related_task_ids.len() < MAX_CONTEXT_RELATED_TASKS
                && seen.insert(id.clone())
            {
                related_task_ids.push(id.clone());
            }
        }
        scan_task_ids(inp.body, false, &mut seen, &mut related_task_ids);
        related_task_ids.retain(|id| !is_blocked_task(id));

        if let Some(h) = hyd {
            for tid in &raw_sample_tasks {
                if let Some(t) = h.tasks.get(tid) {
                    sampled_tasks.push(t);
                }
            }
            for rid in &sample_reviews {
                if findings.len() >= MAX_CONTEXT_FINDINGS {
                    break;
                }
                let Some(rev) = h.reviews.get(rid) else {
                    continue;
                };
                if rev.task_id.as_deref().is_some_and(is_blocked_task) {
                    continue;
                }
                let task = rev.task_id.as_deref().and_then(|id| h.tasks.get(id));
                if rev.excerpt.is_none() && task.is_none() {
                    continue;
                }
                findings.push(TriageFinding {
                    summary: format_task_finding_summary(
                        rev.task_id.as_deref(),
                        task,
                        "Review rejection",
                    ),
                    location: format_task_location(task),
                    detail: rev.excerpt.clone(),
                });
            }
            if !findings.is_empty() {
                findings_cover_detail = true;
            }
            if let (Some(ledger), Some(fp)) = (h.ledger.as_ref(), fingerprint) {
                if let Some(entry) = ledger.entries.get(fp) {
                    if findings.is_empty() {
                        findings = findings_from_occurrences(
                            &entry.occurrences,
                            h,
                            inp.updated_at_ms,
                            &raw_sample_tasks,
                        );
                        if findings.len() >= 2 {
                            findings_cover_detail = true;
                        }
                    }
                    if inp.binding_id.is_some()
                        && entry.last_binding_id.as_deref() == inp.binding_id
                        && inp.updated_at_ms > 0
                    {
                        newer_occurrences = entry
                            .occurrences
                            .iter()
                            .filter(|o| o.ts_ms > inp.updated_at_ms)
                            .count();
                    }
                }
            }
        }

        if findings.is_empty() {
            let blocked_any = hyd.is_some_and(|h| {
                sample_reviews.iter().any(|r| h.blocked_review_ids.contains(r))
                    || raw_sample_tasks.iter().any(|t| h.blocked_task_ids.contains(t))
            });
            if !blocked_any {
                let persisted = parse_persisted_sample_findings(inp.metadata);
                if !persisted.is_empty() {
                    findings_cover_detail =
                        is_review || persisted.iter().filter(|f| f.detail.is_some()).count() >= 2;
                    findings = persisted;
                }
            }
        }

        if findings.is_empty() && !is_review {
            if let Some(h) = hyd {
                for tid in &raw_sample_tasks {
                    if findings.len() >= MAX_CONTEXT_FINDINGS {
                        break;
                    }
                    let Some(task) = h.tasks.get(tid) else {
                        continue;
                    };
                    let err = if is_rollback {
                        task.last_promote_error.clone()
                    } else {
                        None
                    };
                    findings.push(TriageFinding {
                        summary: format_task_finding_summary(Some(tid), Some(task), "Sampled task"),
                        location: format_task_location(Some(task)),
                        detail: err,
                    });
                }
            }
        }

        if !is_review {
            let findings_with_detail = findings.iter().filter(|f| f.detail.is_some()).count();
            if body_detail.is_some() && findings_with_detail == 0 {
                prefer_detail_summary = true;
            }
            if count.unwrap_or(0) > 1 && body_detail.is_some() && findings_with_detail < 2 {
                only_latest_error = true;
            }
        }
    }

    let detail = if findings_cover_detail {
        None
    } else if let Some(ref d) = body_detail {
        Some(d.clone())
    } else if findings.is_empty() && inp.trusted {
        Some(if had_refs {
            format!(
                "Referenced review or task excerpts are unavailable (missing, deleted, or outside {FLYWHEEL_CHANNEL} visibility). Inspect the source records directly before accepting."
            )
        } else {
            "No per-occurrence review or incident excerpt was recorded for this proposal."
                .to_string()
        })
    } else {
        None
    };

    let summary = build_compact_summary(&findings, body_detail.as_deref(), prefer_detail_summary);

    let why = match (count, threshold) {
        (Some(c), Some(t)) => format!(
            "{c} occurrences hit the threshold of {t} in a {window_label} window. {}",
            guidance.why
        ),
        (Some(c), None) => format!(
            "{c} occurrences were recorded in a {window_label} window. {}",
            guidance.why
        ),
        _ => guidance.why.to_string(),
    };

    let mut caveat_parts = vec!["No concrete guard is drafted yet.".to_string()];
    if !inp.trusted {
        caveat_parts.push(
            "Untrusted source: referenced Store records were not loaded.".to_string(),
        );
    } else {
        let disjoint = disjoint_areas_label(&sampled_tasks);
        let cls_name = defect.unwrap_or("this label");
        if guidance.broad_tag {
            if let Some(areas) = disjoint {
                caveat_parts.push(format!(
                    "\"{cls_name}\" is a broad tag; sampled tasks span disjoint areas ({areas}) and may be unrelated bugs."
                ));
            } else {
                caveat_parts.push(format!(
                    "\"{cls_name}\" is a broad tag grouped only by label count, so the sampled items may be unrelated bugs."
                ));
            }
        } else if let Some(areas) = disjoint {
            caveat_parts.push(format!(
                "Sampled tasks span disjoint areas ({areas}); verify they share one root cause before adding a rule."
            ));
        }
        if !sampled_tasks.is_empty()
            && sampled_tasks
                .iter()
                .all(|t| matches!(t.status.as_deref(), Some("done" | "resolved")))
        {
            if sampled_tasks.len() == 1 {
                caveat_parts.push("The sampled task is already done.".to_string());
            } else {
                caveat_parts.push(format!(
                    "All {} sampled tasks are already done.",
                    sampled_tasks.len()
                ));
            }
        }
        if only_latest_error {
            caveat_parts.push(
                "Only the latest error was captured on this binding; earlier occurrences lack saved error text."
                    .to_string(),
            );
        }
        if newer_occurrences > 0 {
            let noun = if newer_occurrences == 1 {
                "occurrence"
            } else {
                "occurrences"
            };
            caveat_parts.push(format!(
                "{newer_occurrences} newer {noun} recorded since this card opened."
            ));
        }
    }

    let reject_hint = if cooldown_ms > 0 {
        format!(
            "Closes this proposal without creating a task ({} cooldown before the same fingerprint can re-propose).",
            format_duration_label(cooldown_ms)
        )
    } else {
        "Closes this proposal without creating a task.".to_string()
    };

    TriageContext {
        kind_label: Some("Recurring defect".to_string()),
        source_label: Some("Shift-left".to_string()),
        source_description: Some(format!(
            "Automated counter that flags repeated review defect labels or landing failures in a {window_label} window (no LLM calls; does not verify a shared root cause)."
        )),
        automated: inp.trusted,
        blocks_landing: Some(false),
        rule_id: defect.map(str::to_string),
        rule_label: guidance
            .rule_label
            .map(str::to_string)
            .or_else(|| defect.map(title_case_token)),
        headline: Some(clip_chars(&headline, MAX_CONTEXT_SUMMARY_CHARS)),
        summary,
        why_it_matters: Some(why),
        recommendation: Some(guidance.recommendation()),
        downsides: Some(guidance.downsides.to_string()),
        caveat: Some(caveat_parts.join(" ")),
        scope_label: format_shift_left_scope_label(&file_scopes),
        finding_count: count,
        findings,
        detail,
        file_scopes,
        related_task_ids,
        related_links: vec![make_link("Flywheel health", "flywheel", Some("flywheel"))],
        re_triage_reason: inp.re_triage_reason,
        last_seen_at: (inp.updated_at_ms > 0).then_some(inp.updated_at_ms),
        accept_hint: Some(format!(
            "Creates a P{prio} task in {FLYWHEEL_CHANNEL} to check for a shared mechanical root cause first; the worker may close as no_code or already_shipped instead of forcing a guard."
        )),
        reject_hint: Some(reject_hint),
        ..Default::default()
    }
}

/// Formats a compact, header-free `body_preview` (`<= 880` chars) for `shift_left_ratchet` items.
pub(crate) fn format_shift_left_body_preview(ctx: &TriageContext) -> String {
    let mut parts = Vec::new();
    if let Some(ref s) = ctx.summary {
        parts.push(format!("Problem: {}", clip_balanced(s, 200)));
    }
    for f in ctx.findings.iter().take(2) {
        if let Some(ref d) = f.detail {
            parts.push(format!("- {}: {}", clip_balanced(&f.summary, 60), collapse_balanced(d, 120)));
        }
    }
    if parts.is_empty() {
        if let Some(ref d) = ctx.detail {
            parts.push(format!("Problem: {}", collapse_balanced(d, 220)));
        }
    }
    if let Some(ref r) = ctx.recommendation {
        parts.push(format!("Proposed guard: {}", clip_balanced(r, 220)));
    }
    if let Some(ref d) = ctx.downsides {
        parts.push(format!("Downsides: {}", clip_balanced(d, 200)));
    }
    if let Some(ref c) = ctx.caveat {
        parts.push(format!("Note: {}", clip_balanced(c, 180)));
    }
    clip_balanced(&parts.join("\n"), MAX_SHIFT_LEFT_BODY_PREVIEW)
}

/// Canonical acceptance criteria for emitted and dispatched `shift_left_ratchet` tasks.
pub(crate) fn shift_left_task_acceptance() -> Vec<String> {
    vec![
        "Inspect the sampled occurrences and verify whether they share a single, still-open, mechanically checkable root cause (do not assume a shared label implies a shared bug).".to_string(),
        "If the occurrences are unrelated, already fixed/covered by targeted tests, or a poor fit for a static check, close with resolution=\"no_code\" or resolution=\"already_shipped\" and concrete evidence instead of forcing a tools/verify/doctor.sh guard.".to_string(),
        "Otherwise add the smallest targeted fix, regression test, tools/eval/ fixture, or narrow decidable verifier guard, and verify tools/verify/doctor.sh --strict and affected tests pass without regressions.".to_string(),
    ]
}

/// Formats a structured, worker-facing description (no `Required fix:` mandate) from `ctx`.
pub(crate) fn format_shift_left_task_description(
    ctx: &TriageContext,
    audit_key: Option<&str>,
    fingerprint: Option<&str>,
    sample_tasks: &[String],
) -> String {
    let mut lines = Vec::new();
    if let Some(ref why) = ctx.why_it_matters {
        lines.push(format!("Problem: {why}"));
    }
    if !ctx.findings.is_empty() {
        lines.push("Observed occurrences:".to_string());
        for f in &ctx.findings {
            let loc = f
                .location
                .as_deref()
                .map_or_else(String::new, |l| format!(" [{l}]"));
            lines.push(format!("- {}{loc}", f.summary));
            if let Some(ref d) = f.detail {
                for ln in d.lines().map(str::trim).filter(|l| !l.is_empty()) {
                    lines.push(format!("  {ln}"));
                }
            }
        }
    }
    if let Some(ref det) = ctx.detail {
        lines.push(format!("Detail: {det}"));
    }
    if let Some(ref rec) = ctx.recommendation {
        lines.push(format!("Proposed guard: {rec}"));
    }
    if let Some(ref down) = ctx.downsides {
        lines.push(format!("Downsides & trade-offs: {down}"));
    }
    if let Some(ref cav) = ctx.caveat {
        lines.push(format!("Note: {cav}"));
    }
    if !sample_tasks.is_empty() {
        lines.push(format!("Sample tasks: {}", sample_tasks.join(", ")));
    }
    if let Some(ak) = audit_key {
        lines.push(format!("Audit key: `[{ak}]`"));
    }
    if let Some(fp) = fingerprint {
        lines.push(format!("Fingerprint: `{fp}`"));
    }
    lines.join("\n")
}

/// Builds `(title, description, acceptance)` when dispatching a `shift_left_ratchet` binding.
pub(crate) fn build_shift_left_dispatch_copy(
    binding: &FlywheelBinding,
    ctx: &TriageContext,
) -> (String, String, Vec<String>) {
    let title = ctx
        .headline
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| binding.title.clone());
    let sample_tasks = if binding.trusted_author {
        ctx.related_task_ids.clone()
    } else {
        Vec::new()
    };
    let description = format_shift_left_task_description(
        ctx,
        non_empty_str(&binding.metadata, "audit_key"),
        non_empty_str(&binding.metadata, "fingerprint"),
        &sample_tasks,
    );
    (title, description, shift_left_task_acceptance())
}
