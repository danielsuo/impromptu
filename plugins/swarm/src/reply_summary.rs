//! Bounded, viewer-independent reply-summary enrichment for channel feed pages.
//!
//! `impromptu_store::IncomingSummary` tracks only edge-timestamped aggregates
//! (`count`, `last_created_at`, `last_id`, `owners`). This module enriches those
//! page-scoped summaries in `plugins/swarm` (keeping `plugins/store` policy-free)
//! using immutable node commit timestamps, effective `body.author`/`node.owner`,
//! and a compact per-reply ledger (`id`, `seq`, `author`, `mentions`) so clients
//! compute exact `N new` and `@M` chips even after replies fall outside the live
//! 100-message query window or after `replies_to` edges are rewritten.

use crate::conversation::{is_chat_message_node, MESSAGE_TAG};
use crate::edges::{resolve_node_plugin_channel, RegisteredPluginChannel, EDGE_KIND_MENTIONS};
use impromptu_store::{
    Edge, Handle, IncomingSummary, IncomingSummarySpec, IncomingTreeQuery, Node, Store, StoreRead,
    StoreReadResult, MAX_SNAPSHOT_READS,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// Maximum newest reply ledger entries emitted per thread summary.
pub const MAX_REPLY_SUMMARY_ENTRIES: usize = 200;
/// Maximum reply nodes inspected across a single channel feed page before falling back
/// to the unenriched `IncomingSummary` aggregate for remaining (older) threads.
pub const MAX_REPLY_SUMMARY_PAGE_NODES: usize = 2_000;
const MAX_REPLY_SUMMARY_MENTIONS: usize = 64;

const MAX_TREE_FETCH_LIMIT: usize = 500;
const DIRECT_EDGE_SLACK: usize = 64;
const MAX_MENTION_LEN: usize = 96;
const MAX_USER_HANDLE_LEN: usize = 64;
const MAX_ATTACHMENT_ID_LEN: usize = 128;
const POST_TAG: &str = "post";
const AUDIT_TAGS: &[&str] = &["audit", "system", "lifecycle"];
const NON_HUMAN_PREFIXES: &[&str] = &["agent:", "role:", "system:", "store:", "node:"];
const BODY_TS_KEYS: &[&str] = &["created_at", "createdAt", "created_ms", "createdMs"];

/// Compact per-reply metadata emitted inside `/api/feed` `reply_summaries[root].replies`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplySummaryEntry {
    pub id: String,
    pub seq: i64,
    pub author: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mentions: Vec<String>,
}

/// Enriched page-scoped thread reply summary matching `/api/feed` `reply_summaries[root]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrichedReplySummary {
    pub count: usize,
    pub last_reply_at: Option<i64>,
    pub last_reply_id: Option<String>,
    pub authors: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replies: Option<Vec<ReplySummaryEntry>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replies_truncated: bool,
}

impl EnrichedReplySummary {
    fn from_incoming(summary: &IncomingSummary) -> Self {
        Self {
            count: summary.count,
            last_reply_at: summary.last_created_at,
            last_reply_id: summary.last_id.clone(),
            authors: summary.owners.clone(),
            replies: None,
            replies_truncated: false,
        }
    }
}

/// Options controlling [`enrich_reply_summaries`].
pub struct ReplySummaryEnrichOpts<'a> {
    pub spec: &'a IncomingSummarySpec,
    pub exclude_channels: &'a [RegisteredPluginChannel],
    pub max_entries_per_thread: usize,
    pub max_page_nodes: usize,
}

fn starts_with_ci(s: &str, prefix: &str) -> bool {
    s.len() >= prefix.len() && s.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
}

fn has_non_human_prefix(s: &str) -> bool {
    NON_HUMAN_PREFIXES.iter().any(|p| starts_with_ci(s, p))
}

fn is_generic_human_handle(handle: &str) -> bool {
    matches!(
        handle.trim().to_ascii_lowercase().as_str(),
        "" | "human" | "owner" | "local" | "user" | "you"
    )
}

fn normalize_user_handle(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || has_non_human_prefix(trimmed) {
        return String::new();
    }
    let no_prefix = if starts_with_ci(trimmed, "human:") { &trimmed[6..] } else { trimmed };
    let no_at = no_prefix.trim().trim_start_matches('@');
    let local = no_at.split('@').next().unwrap_or("");
    local
        .bytes()
        .filter(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        .map(|b| b.to_ascii_lowercase() as char)
        .take(MAX_USER_HANDLE_LEN)
        .collect()
}

/// Mirrors `pickRawAuthor` in `plugins/swarm/ui/graph.ts`.
fn pick_raw_author(node: &Node) -> String {
    let ba = ["author", "from"]
        .iter()
        .find_map(|k| node.body.get(*k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()))
        .unwrap_or("");
    let no = node.owner.trim();
    if ba.is_empty() {
        return if no.is_empty() { "human".to_string() } else { no.to_string() };
    }
    let ba_human = starts_with_ci(ba, "human:") || is_generic_human_handle(ba);
    if ba_human && is_generic_human_handle(&normalize_user_handle(ba)) && starts_with_ci(no, "human:")
    {
        let no_handle = normalize_user_handle(no);
        if !no_handle.is_empty() && !is_generic_human_handle(&no_handle) {
            return no.to_string();
        }
    }
    ba.to_string()
}

fn entry_author(raw: &str) -> String {
    if !has_non_human_prefix(raw)
        && !starts_with_ci(raw, "human:")
        && raw.contains('@')
        && !raw.chars().any(char::is_whitespace)
    {
        let h = normalize_user_handle(raw);
        if !h.is_empty() {
            return format!("human:{h}");
        }
    }
    raw.to_string()
}

fn is_system_author(raw: &str) -> bool {
    let s = raw.trim();
    s.is_empty()
        || s == "system"
        || s == "store"
        || s.starts_with("system:")
        || s.starts_with("store:")
}

fn is_audit_node(node: &Node, raw_author: &str) -> bool {
    is_system_author(raw_author)
        || node.body.get("audit").and_then(Value::as_bool) == Some(true)
        || node.body.get("kind").and_then(Value::as_str).map(str::trim) == Some("audit")
        || node.tags.iter().any(|t| AUDIT_TAGS.contains(&t.as_str()))
}

fn message_raw_body(node: &Node) -> &str {
    let text = node.body.get("text").and_then(Value::as_str);
    let body = node.body.get("body").and_then(Value::as_str);
    if node.has_tag("feedback") {
        if let Some(t) = text.filter(|s| !s.trim().is_empty()) {
            return t;
        }
    }
    if let Some(b) = body.filter(|s| !s.trim().is_empty()) {
        return b;
    }
    text.unwrap_or("")
}

fn has_valid_attachment(body: &Value) -> bool {
    let Some(arr) = body.get("attachments").and_then(Value::as_array) else {
        return false;
    };
    arr.iter().any(|item| {
        let Some(obj) = item.as_object() else { return false };
        let id = ["blobId", "blob_id", "sha256"]
            .iter()
            .find_map(|k| obj.get(*k).filter(|v| !v.is_null()))
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let bytes = id.as_bytes();
        !bytes.is_empty()
            && bytes.len() <= MAX_ATTACHMENT_ID_LEN
            && bytes[0].is_ascii_alphanumeric()
            && bytes[1..].iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    })
}

fn non_neg_i64(v: &Value) -> Option<i64> {
    if let Some(n) = v.as_i64() {
        return (n >= 0).then_some(n);
    }
    if let Some(u) = v.as_u64() {
        return i64::try_from(u).ok();
    }
    let f = v.as_f64()?;
    (0.0..9_223_372_036_854_775_808.0).contains(&f).then_some(f.trunc() as i64)
}

fn reply_seq(node: &Node, commit_ts: i64) -> i64 {
    if let Some(seq) = node.body.get("seq").and_then(non_neg_i64) {
        return seq;
    }
    let created = BODY_TS_KEYS
        .iter()
        .find_map(|k| node.body.get(*k).filter(|v| !v.is_null()))
        .and_then(non_neg_i64);
    created.unwrap_or(commit_ts).max(0)
}

fn push_mention(out: &mut Vec<String>, target: String) {
    if out.len() < MAX_REPLY_SUMMARY_MENTIONS && !target.is_empty() && !out.contains(&target) {
        out.push(target);
    }
}

fn normalize_explicit_mention(raw: &str) -> Option<String> {
    let s = raw.trim().trim_start_matches('@').trim();
    if s.is_empty() || has_non_human_prefix(s) {
        return None;
    }
    if starts_with_ci(s, "human:") {
        let h = normalize_user_handle(s);
        return (!h.is_empty()).then(|| format!("human:{h}"));
    }
    if s.contains(['@', ':']) || s.len() > MAX_MENTION_LEN {
        return None;
    }
    Some(s.to_ascii_lowercase())
}

const MAX_EMBED_MASK_PASSES: usize = 32;

fn collect_code_ranges(text: &str) -> Vec<std::ops::Range<usize>> {
    use pulldown_cmark::{Event, Parser, Tag, TagEnd};
    let mut ranges = Vec::new();
    let mut code_depth = 0usize;
    for (ev, range) in Parser::new(text).into_offset_iter() {
        match ev {
            Event::Start(Tag::CodeBlock(_)) => {
                code_depth += 1;
                ranges.push(range);
            }
            Event::End(TagEnd::CodeBlock) => code_depth = code_depth.saturating_sub(1),
            Event::Code(_) => ranges.push(range),
            _ if code_depth > 0 => ranges.push(range),
            _ => {}
        }
    }
    ranges
}

fn in_ranges(pos: usize, ranges: &[std::ops::Range<usize>]) -> bool {
    ranges.iter().any(|r| r.contains(&pos))
}

fn find_closed_embeds(
    text: &str,
    code_ranges: &[std::ops::Range<usize>],
    first_only: bool,
) -> Vec<std::ops::Range<usize>> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'<' || in_ranges(i, code_ranges) {
            i += 1;
            continue;
        }
        let rest = &text[i + 1..];
        let matched = if starts_with_ci(rest, "html-inline") {
            Some(("html-inline".len(), "</html-inline>"))
        } else if starts_with_ci(rest, "html-widget") {
            Some(("html-widget".len(), "</html-widget>"))
        } else {
            None
        };
        let Some((name_len, close_tag)) = matched else {
            i += 1;
            continue;
        };
        let after = i + 1 + name_len;
        let Some(&next_b) = bytes.get(after) else { break };
        if next_b != b'>' && !next_b.is_ascii_whitespace() {
            i = after;
            continue;
        }
        let Some(rel_gt) = bytes[after..].iter().position(|&b| b == b'>') else {
            break;
        };
        let open_end = after + rel_gt + 1;
        let mut search = open_end;
        let mut found_end = None;
        while search + close_tag.len() <= bytes.len() {
            if bytes[search] == b'<'
                && !in_ranges(search, code_ranges)
                && starts_with_ci(&text[search..], close_tag)
            {
                found_end = Some(search + close_tag.len());
                break;
            }
            search += 1;
        }
        if let Some(close_end) = found_end {
            out.push(i..close_end);
            if first_only {
                break;
            }
            i = close_end;
        } else {
            i = open_end;
        }
    }
    out
}

/// Strips closed `<html-inline>`/`<html-widget>` blocks (outside code spans/blocks) and then
/// delegates to [`crate::wake_router::strip_markdown_code`].
///
/// Removing one embed per pass prevents a standalone `</html-widget>` line from opening a
/// CommonMark type-7 HTML block that would swallow immediately following prose or code spans.
fn strip_code_and_embeds(text: &str) -> String {
    if !text.as_bytes().windows(6).any(|w| w.eq_ignore_ascii_case(b"<html-")) {
        return crate::wake_router::strip_markdown_code(text);
    }
    let mut buf = text.to_string();
    for pass in 0..MAX_EMBED_MASK_PASSES {
        let code_ranges = collect_code_ranges(&buf);
        let spans = find_closed_embeds(&buf, &code_ranges, pass + 1 < MAX_EMBED_MASK_PASSES);
        if spans.is_empty() {
            break;
        }
        for span in spans.into_iter().rev() {
            let repl = if buf[span.clone()].contains('\n') { "\n" } else { " " };
            buf.replace_range(span, repl);
        }
    }
    crate::wake_router::strip_markdown_code(&buf)
}

fn is_blocked_lead(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'.' | b'_' | b'%' | b'+' | b'/' | b'=' | b':' | b'&' | b'?' | b'#' | b'@' | b'\\' | b'-'
        )
}

fn is_mention_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')
}

fn is_inside_url(bytes: &[u8], at_start: usize) -> bool {
    let mut i = at_start;
    while i > 0 {
        let b = bytes[i - 1];
        if b.is_ascii_whitespace() || matches!(b, b'<' | b'>' | b'"' | b'\'' | b'`') {
            break;
        }
        i -= 1;
    }
    if i >= at_start {
        return false;
    }
    let lower = String::from_utf8_lossy(&bytes[i..at_start]).to_ascii_lowercase();
    if lower.contains("mailto:") || lower.contains("www.") {
        return true;
    }
    let lb = lower.as_bytes();
    let mut pos = 0;
    while let Some(rel) = lower[pos..].find("://") {
        let idx = pos + rel;
        let mut s = idx;
        while s > 0 && (lb[s - 1].is_ascii_alphanumeric() || matches!(lb[s - 1], b'+' | b'.' | b'-'))
        {
            s -= 1;
        }
        if lb[s..idx].iter().any(u8::is_ascii_alphabetic) {
            return true;
        }
        pos = idx + 3;
    }
    false
}

/// Extracts unique lowercase non-role direct-mention candidates from `body.to` and prose,
/// mirroring `plugins/swarm/ui/tokens.ts` (`extractMentions` + `isSelfMentionTarget`).
fn extract_node_mentions(node: &Node, raw_body: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(arr) = node.body.get("to").and_then(Value::as_array) {
        for raw in arr.iter().filter_map(Value::as_str) {
            if let Some(m) = normalize_explicit_mention(raw) {
                push_mention(&mut out, m);
            }
        }
    }
    if !raw_body.contains('@') || out.len() >= MAX_REPLY_SUMMARY_MENTIONS {
        return out;
    }
    let prose = strip_code_and_embeds(raw_body);
    let bytes = prose.as_bytes();
    let mut i = 0;
    while i < bytes.len() && out.len() < MAX_REPLY_SUMMARY_MENTIONS {
        if bytes[i] != b'@' || (i > 0 && is_blocked_lead(bytes[i - 1])) {
            i += 1;
            continue;
        }
        let start = i + 1;
        if start >= bytes.len() || !bytes[start].is_ascii_alphanumeric() {
            i = start;
            continue;
        }
        // Skip `@role:<name>` without emitting bare `role`.
        if starts_with_ci(&prose[start..], "role:")
            && bytes.get(start + 5).is_some_and(u8::is_ascii_alphanumeric)
        {
            let mut end = start + 6;
            while end < bytes.len() && is_mention_char(bytes[end]) {
                end += 1;
            }
            i = end;
            continue;
        }
        let mut end = start + 1;
        while end < bytes.len() && end - start < MAX_MENTION_LEN && is_mention_char(bytes[end]) {
            end += 1;
        }
        let blocked_tail = bytes.get(end).is_some_and(|&b| is_mention_char(b) || b == b'@');
        if !blocked_tail && !is_inside_url(bytes, i) {
            let clean = prose[start..end].trim_end_matches('.');
            if !clean.is_empty() {
                push_mention(&mut out, clean.to_ascii_lowercase());
            }
        }
        i = end;
    }
    out
}

struct FetchedReply {
    edge_created_at: i64,
    edge_dst: String,
    node: Node,
}

struct FetchedRoot {
    items: Vec<FetchedReply>,
    partial: bool,
    pruned_count: usize,
}

fn prune_plugin_channel_subtrees(
    items: Vec<FetchedReply>,
    exclude_channels: &[RegisteredPluginChannel],
) -> (Vec<FetchedReply>, usize) {
    if exclude_channels.is_empty() || items.is_empty() {
        return (items, 0);
    }
    let mut pruned: HashSet<String> = items
        .iter()
        .filter(|it| resolve_node_plugin_channel(&it.node, exclude_channels).is_some())
        .map(|it| it.node.id.clone())
        .collect();
    if pruned.is_empty() {
        return (items, 0);
    }
    // Fixpoint handles rewritten-edge ordering where a child appears before its parent.
    loop {
        let mut grew = false;
        for it in &items {
            if pruned.contains(&it.node.id) {
                continue;
            }
            if it.edge_dst.strip_prefix("node:").is_some_and(|pid| pruned.contains(pid)) {
                pruned.insert(it.node.id.clone());
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }
    let removed = pruned.len();
    let kept = items.into_iter().filter(|it| !pruned.contains(&it.node.id)).collect();
    (kept, removed)
}

fn load_tag_created_at(
    store: &Store,
    nodes: &BTreeMap<String, (bool, bool)>,
) -> Result<HashMap<String, i64>, String> {
    let mut reqs: Vec<(String, StoreRead)> = Vec::new();
    for (id, &(has_msg, has_post)) in nodes {
        if has_msg {
            reqs.push((
                id.clone(),
                StoreRead::NodeTagEntries {
                    id: Some(id.clone()),
                    tag: Some(MESSAGE_TAG.to_string()),
                    before_ts: None,
                    before_id: None,
                    limit: Some(1),
                },
            ));
        }
        if has_post {
            reqs.push((
                id.clone(),
                StoreRead::NodeTagEntries {
                    id: Some(id.clone()),
                    tag: Some(POST_TAG.to_string()),
                    before_ts: None,
                    before_id: None,
                    limit: Some(1),
                },
            ));
        }
        if !has_msg && !has_post {
            reqs.push((
                id.clone(),
                StoreRead::NodeTagEntries {
                    id: Some(id.clone()),
                    tag: None,
                    before_ts: None,
                    before_id: None,
                    limit: Some(256),
                },
            ));
        }
    }
    let mut out: HashMap<String, i64> = HashMap::new();
    for chunk in reqs.chunks(MAX_SNAPSHOT_READS) {
        let reads = chunk.iter().map(|(_, r)| r.clone()).collect();
        let snap = store.read_snapshot(reads)?;
        for ((id, _), res) in chunk.iter().zip(snap.results) {
            let entries = match res {
                StoreReadResult::NodeTagEntries(rows) => rows,
                other => return Err(format!("unexpected reply NodeTagEntries result: {other:?}")),
            };
            if let Some(min_ts) = entries.into_iter().map(|e| e.created_at).min() {
                out.entry(id.clone()).and_modify(|cur| *cur = (*cur).min(min_ts)).or_insert(min_ts);
            }
        }
    }
    Ok(out)
}

fn load_human_mention_edges(
    store: &Store,
    ids: &[String],
) -> Result<HashMap<String, Vec<String>>, String> {
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    for chunk in ids.chunks(MAX_SNAPSHOT_READS) {
        let reads = chunk
            .iter()
            .map(|id| StoreRead::Edges {
                src: Some(id.clone()),
                dst: None,
                kind: Some(EDGE_KIND_MENTIONS.to_string()),
            })
            .collect();
        let snap = store.read_snapshot(reads)?;
        for (id, res) in chunk.iter().zip(snap.results) {
            let edges = match res {
                StoreReadResult::Edges(rows) => rows,
                other => return Err(format!("unexpected reply mentions Edges result: {other:?}")),
            };
            let mut list = Vec::new();
            for e in edges {
                if starts_with_ci(&e.dst, "human:") {
                    if let Some(m) = normalize_explicit_mention(&e.dst) {
                        push_mention(&mut list, m);
                    }
                }
            }
            if !list.is_empty() {
                out.insert(id.clone(), list);
            }
        }
    }
    Ok(out)
}

/// Enriches page-scoped `IncomingSummary` entries with immutable node commit timestamps,
/// effective authors, and bounded per-reply unread/mention ledgers.
///
/// Roots whose replies are all pruned (or concurrently deleted) are omitted from the
/// returned map. When `max_page_nodes` is exhausted, the most recently active roots are
/// enriched first and remaining roots retain their raw `IncomingSummary` aggregate.
pub fn enrich_reply_summaries(
    store: &Store,
    roots: &[(&str, &IncomingSummary)],
    opts: &ReplySummaryEnrichOpts<'_>,
) -> Result<BTreeMap<String, EnrichedReplySummary>, String> {
    let mut out = BTreeMap::new();
    if roots.is_empty() {
        return Ok(out);
    }
    let max_entries = opts.max_entries_per_thread.clamp(1, MAX_TREE_FETCH_LIMIT);
    let max_owners = opts.spec.max_owners.min(16);
    let max_desc = opts.spec.max_descendants.unwrap_or(2_000).clamp(1, 10_000);
    let excl = opts.spec.exclusion.normalized()?;
    let kinds: Vec<String> = opts.spec.edge_kinds.iter().map(|k| k.trim().to_string()).collect();

    let mut order: Vec<(usize, &str, &IncomingSummary)> = roots
        .iter()
        .enumerate()
        .filter(|(_, (id, sum))| !id.is_empty() && sum.count > 0)
        .map(|(i, &(id, sum))| (i, id, sum))
        .collect();
    if order.is_empty() {
        return Ok(out);
    }
    order.sort_by(|a, b| {
        b.2.last_created_at
            .unwrap_or(i64::MIN)
            .cmp(&a.2.last_created_at.unwrap_or(i64::MIN))
            .then_with(|| b.0.cmp(&a.0))
    });

    let mut remaining = opts.max_page_nodes;
    let mut batch_roots: Vec<(&str, &IncomingSummary)> = Vec::new();
    let mut tree_roots: Vec<(&str, &IncomingSummary)> = Vec::new();
    let mut summary_by_root: HashMap<&str, &IncomingSummary> = HashMap::with_capacity(order.len());
    for (_, root_id, sum) in order {
        if summary_by_root.insert(root_id, sum).is_some() {
            continue;
        }
        let need = if sum.count <= MAX_TREE_FETCH_LIMIT { sum.count } else { max_entries };
        if need > remaining {
            out.insert(root_id.to_string(), EnrichedReplySummary::from_incoming(sum));
            continue;
        }
        remaining -= need;
        if sum.count <= max_entries {
            batch_roots.push((root_id, sum));
        } else {
            tree_roots.push((root_id, sum));
        }
    }

    // Batch-load direct incoming edges for flat-candidate roots.
    let mut direct_by_root: Vec<(&str, &IncomingSummary, Vec<Edge>)> = Vec::new();
    let mut direct_ids: BTreeSet<String> = BTreeSet::new();
    for chunk in batch_roots.chunks(MAX_SNAPSHOT_READS) {
        let reads = chunk
            .iter()
            .map(|(rid, _)| StoreRead::Edges {
                src: None,
                dst: Some(Handle::Node((*rid).to_string()).as_str()),
                kind: None,
            })
            .collect();
        let snap = store.read_snapshot(reads)?;
        for (&(rid, sum), res) in chunk.iter().zip(snap.results) {
            let edges = match res {
                StoreReadResult::Edges(rows) => rows,
                other => return Err(format!("unexpected reply Edges result: {other:?}")),
            };
            let mut seen = HashSet::new();
            let mut srcs = Vec::new();
            for e in edges {
                if e.src == rid || !kinds.iter().any(|k| k == e.kind.trim()) {
                    continue;
                }
                if seen.insert(e.src.clone()) {
                    srcs.push(e);
                }
            }
            if srcs.len() < sum.count || srcs.len() > sum.count.saturating_add(DIRECT_EDGE_SLACK) {
                tree_roots.push((rid, sum));
            } else {
                for e in &srcs {
                    direct_ids.insert(e.src.clone());
                }
                direct_by_root.push((rid, sum, srcs));
            }
        }
    }

    // Batch-load direct reply nodes.
    let direct_id_vec: Vec<String> = direct_ids.into_iter().collect();
    let mut node_cache: HashMap<String, Node> = HashMap::with_capacity(direct_id_vec.len());
    for chunk in direct_id_vec.chunks(MAX_SNAPSHOT_READS) {
        let reads = chunk.iter().map(|id| StoreRead::Node { id: id.clone() }).collect();
        let snap = store.read_snapshot(reads)?;
        for res in snap.results {
            match res {
                StoreReadResult::Node(Some(n)) if !n.deleted => {
                    node_cache.insert(n.id.clone(), n);
                }
                StoreReadResult::Node(_) => {}
                other => return Err(format!("unexpected reply Node result: {other:?}")),
            }
        }
    }

    let mut fetched: BTreeMap<String, FetchedRoot> = BTreeMap::new();
    for (rid, sum, srcs) in direct_by_root {
        let mut items = Vec::with_capacity(srcs.len());
        for e in srcs {
            if let Some(node) = node_cache.get(&e.src) {
                if !excl.excludes_node(node) {
                    items.push(FetchedReply {
                        edge_created_at: e.created_at,
                        edge_dst: e.dst,
                        node: node.clone(),
                    });
                }
            }
        }
        // Fewer non-excluded direct replies than `sum.count` (or missing `last_id` after a
        // concurrent insert/delete) means depth >= 2 replies may exist.
        let missing_last = sum
            .last_id
            .as_deref()
            .is_some_and(|lid| !items.iter().any(|it| it.node.id == lid));
        if items.len() < sum.count || missing_last {
            tree_roots.push((rid, sum));
            continue;
        }
        let (items, pruned_count) = prune_plugin_channel_subtrees(items, opts.exclude_channels);
        fetched.insert(rid.to_string(), FetchedRoot { items, partial: false, pruned_count });
    }

    // Fall back to `query_incoming_tree` only for nested or large threads.
    for (rid, sum) in tree_roots {
        let limit = if sum.count <= MAX_TREE_FETCH_LIMIT { MAX_TREE_FETCH_LIMIT } else { max_entries };
        let tree = store.query_incoming_tree(&IncomingTreeQuery {
            root_id: rid.to_string(),
            edge_kinds: kinds.clone(),
            exclusion: excl.clone(),
            before_ts: None,
            before_id: None,
            limit: Some(limit),
            max_nodes: Some(max_desc),
            include_tag_entries: false,
        })?;
        let raw_items = tree
            .items
            .into_iter()
            .map(|it| FetchedReply {
                edge_created_at: it.edge.created_at,
                edge_dst: it.edge.dst,
                node: it.node,
            })
            .collect();
        let (items, pruned_count) = prune_plugin_channel_subtrees(raw_items, opts.exclude_channels);
        fetched.insert(
            rid.to_string(),
            FetchedRoot { items, partial: tree.has_more, pruned_count },
        );
    }

    // Fetch immutable `node_tag_index` timestamps only for edited (`version != 1`) replies.
    let mut need_tags: BTreeMap<String, (bool, bool)> = BTreeMap::new();
    for root in fetched.values() {
        for it in &root.items {
            if it.node.version != 1 || it.node.updated_at < 0 {
                need_tags
                    .entry(it.node.id.clone())
                    .or_insert_with(|| (it.node.has_tag(MESSAGE_TAG), it.node.has_tag(POST_TAG)));
            }
        }
    }
    let tag_ts = if need_tags.is_empty() {
        HashMap::new()
    } else {
        load_tag_created_at(store, &need_tags)?
    };

    // Build summaries ordered by immutable `(commit_ts, id)` and collect non-audit IDs for `mentions` edges.
    let mut need_mention_edges: BTreeSet<String> = BTreeSet::new();
    for (rid, root) in fetched {
        let Some(&orig) = summary_by_root.get(rid.as_str()) else { continue };
        let count = if root.partial {
            orig.count.saturating_sub(root.pruned_count).max(root.items.len())
        } else {
            root.items.len()
        };
        if count == 0 {
            continue;
        }
        let mut ordered: Vec<(i64, Node)> = root
            .items
            .into_iter()
            .map(|it| {
                let commit_ts = if it.node.version == 1 && it.node.updated_at >= 0 {
                    it.node.updated_at
                } else {
                    tag_ts.get(&it.node.id).copied().unwrap_or(it.edge_created_at)
                };
                (commit_ts, it.node)
            })
            .collect();
        ordered.sort_by(|(ta, na), (tb, nb)| ta.cmp(tb).then_with(|| na.id.cmp(&nb.id)));

        let last = ordered.last();
        let (last_reply_at, last_reply_id) = match last {
            Some((ts, n)) => (Some(*ts), Some(n.id.clone())),
            None => (orig.last_created_at, orig.last_id.clone()),
        };

        let mut authors = if root.partial { orig.owners.clone() } else { Vec::new() };
        let mut renderable: Vec<(i64, Node, String)> = Vec::with_capacity(ordered.len());
        for (commit_ts, node) in ordered {
            let raw_author = pick_raw_author(&node);
            if !root.partial
                && authors.len() < max_owners
                && !raw_author.is_empty()
                && !authors.contains(&raw_author)
            {
                authors.push(raw_author.clone());
            }
            if is_chat_message_node(&node) {
                let raw_body = message_raw_body(&node);
                if !raw_body.trim().is_empty() || has_valid_attachment(&node.body) {
                    renderable.push((commit_ts, node, raw_author));
                }
            }
        }

        let mut replies_truncated = root.partial;
        if renderable.len() > max_entries {
            let drop_n = renderable.len() - max_entries;
            renderable.drain(..drop_n);
            replies_truncated = true;
        }

        let mut replies = Vec::with_capacity(renderable.len());
        for (commit_ts, node, raw_author) in renderable {
            let audit = is_audit_node(&node, &raw_author);
            let mentions = if audit {
                Vec::new()
            } else {
                need_mention_edges.insert(node.id.clone());
                extract_node_mentions(&node, message_raw_body(&node))
            };
            replies.push(ReplySummaryEntry {
                id: node.id.clone(),
                seq: reply_seq(&node, commit_ts),
                author: entry_author(&raw_author),
                mentions,
            });
        }

        out.insert(
            rid,
            EnrichedReplySummary {
                count,
                last_reply_at,
                last_reply_id,
                authors,
                replies: Some(replies),
                replies_truncated,
            },
        );
    }

    if !need_mention_edges.is_empty() {
        let ids: Vec<String> = need_mention_edges.into_iter().collect();
        let edge_mentions = load_human_mention_edges(store, &ids)?;
        if !edge_mentions.is_empty() {
            for sum in out.values_mut() {
                let Some(replies) = sum.replies.as_mut() else { continue };
                for entry in replies {
                    if let Some(extra) = edge_mentions.get(&entry.id) {
                        for m in extra {
                            push_mention(&mut entry.mentions, m.clone());
                        }
                    }
                }
            }
        }
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_store::{Caller, CommitOp, MemoryBackend, TagExclusion};
    use serde_json::json;
    use std::sync::{
        atomic::{AtomicI64, Ordering},
        Arc,
    };

    fn mk_node(owner: &str, tags: &[&str], body: Value) -> Node {
        Node {
            id: "n1".into(),
            tags: tags.iter().map(|s| (*s).to_string()).collect(),
            owner: owner.into(),
            body,
            version: 1,
            updated_at: 100,
            deleted: false,
        }
    }

    #[test]
    fn mention_extraction_matches_ui_code_embed_url_email_and_role_rules() {
        let n = mk_node(
            "agent:lead",
            &["message"],
            json!({
                "body": concat!(
                    "Hey @Alex, ping @alex! —@sam. **@pat** @alex-2\n",
                    "Inline `@code` <code>@hcode</code>\n",
                    "```ts\n@fence\n```\n~~~\n@tilde\n~~~\n",
                    "<html-inline><style>@emb1{}</style></html-inline>\n",
                    "<html-widget title=\"w\">\n\n@emb2\n\n</html-widget>\n",
                    "<html-inline-other>@keep</html-inline-other>\n",
                    "`<html-inline>` @aftercode `</html-inline>`\n",
                    "a@mail @user@example.com https://ex.test/@url https://ex.test/(@url2 www.ex.test/@url3\n",
                    "@role:alex @role:lead\n",
                    "<html-inline> unclosed @unclosed"
                ),
                "to": ["human:owner", "human:Alex", "agent:lead", "role:reviewer", "node:x", "bad@ex.test"]
            }),
        );
        let got = extract_node_mentions(&n, message_raw_body(&n));
        assert_eq!(
            got,
            vec![
                "human:owner",
                "human:alex",
                "alex",
                "sam",
                "pat",
                "alex-2",
                "keep",
                "aftercode",
                "unclosed",
            ]
        );
    }

    #[test]
    fn author_and_audit_and_seq_rules_match_ui_graph() {
        let fw = mk_node("human:owner", &["message"], json!({ "author": "flywheel", "text": "ok", "created_ms": 42 }));
        assert_eq!(pick_raw_author(&fw), "flywheel");
        assert_eq!(reply_seq(&fw, 99), 42);
        assert!(!is_audit_node(&fw, "flywheel"));

        let specific = mk_node("human:alex", &["message"], json!({ "author": "human", "body": "hi", "seq": 7, "created_at": 500 }));
        assert_eq!(pick_raw_author(&specific), "human:alex");
        assert_eq!(reply_seq(&specific, 999), 7);

        assert_eq!(entry_author("Alex@Example.com"), "human:alex");
        assert_eq!(entry_author("agent:lead"), "agent:lead");

        let audit_tag = mk_node("agent:lead", &["message", "lifecycle"], json!({ "body": "@alex" }));
        assert!(is_audit_node(&audit_tag, "agent:lead"));
        let audit_flag = mk_node("agent:lead", &["message"], json!({ "body": "@alex", "audit": true }));
        assert!(is_audit_node(&audit_flag, "agent:lead"));
        let audit_kind = mk_node("agent:lead", &["message"], json!({ "body": "@alex", "kind": "audit" }));
        assert!(is_audit_node(&audit_kind, "agent:lead"));
        let sys = mk_node("store", &["message"], json!({ "body": "@alex" }));
        assert!(is_audit_node(&sys, "store"));
    }

    #[test]
    fn page_node_budget_prioritizes_newest_active_roots_and_preserves_fallback() {
        let clock = Arc::new(AtomicI64::new(100));
        let c2 = Arc::clone(&clock);
        let store = Store::from_backend(Arc::new(
            MemoryBackend::new().with_clock(Arc::new(move || c2.load(Ordering::Relaxed))),
        ));
        let lead = Caller::new("agent:lead");
        store
            .commit_as(
                &lead,
                &[],
                &[
                    CommitOp::PutNode { id: Some("r-old".into()), tags: vec!["message".into()], owner: "agent:lead".into(), body: json!({ "body": "old" }) },
                    CommitOp::PutNode { id: Some("r-new".into()), tags: vec!["message".into()], owner: "agent:lead".into(), body: json!({ "body": "new" }) },
                ],
            )
            .unwrap();
        clock.store(200, Ordering::Relaxed);
        store
            .commit_as(
                &lead,
                &[],
                &[
                    CommitOp::PutNode { id: Some("o1".into()), tags: vec!["message".into()], owner: "agent:lead".into(), body: json!({ "body": "a" }) },
                    CommitOp::PutNode { id: Some("o2".into()), tags: vec!["message".into()], owner: "agent:lead".into(), body: json!({ "body": "b" }) },
                    CommitOp::PutEdge { actor: "agent:lead".into(), src: "o1".into(), dst: Handle::Node("r-old".into()), kind: Some("replies_to".into()) },
                    CommitOp::PutEdge { actor: "agent:lead".into(), src: "o2".into(), dst: Handle::Node("r-old".into()), kind: Some("replies_to".into()) },
                ],
            )
            .unwrap();
        clock.store(300, Ordering::Relaxed);
        store
            .commit_as(
                &lead,
                &[],
                &[
                    CommitOp::PutNode { id: Some("n1".into()), tags: vec!["message".into()], owner: "agent:lead".into(), body: json!({ "body": "@alex" }) },
                    CommitOp::PutEdge { actor: "agent:lead".into(), src: "n1".into(), dst: Handle::Node("r-new".into()), kind: Some("replies_to".into()) },
                ],
            )
            .unwrap();

        let s_old = IncomingSummary { count: 2, last_created_at: Some(200), last_id: Some("o2".into()), owners: vec!["agent:lead".into()] };
        let s_new = IncomingSummary { count: 1, last_created_at: Some(300), last_id: Some("n1".into()), owners: vec!["agent:lead".into()] };
        let spec = IncomingSummarySpec {
            edge_kinds: vec!["replies_to".into()],
            exclusion: TagExclusion::default(),
            max_owners: 3,
            max_descendants: Some(100),
        };
        let res = enrich_reply_summaries(
            &store,
            &[("r-old", &s_old), ("r-new", &s_new)],
            &ReplySummaryEnrichOpts {
                spec: &spec,
                exclude_channels: &[],
                max_entries_per_thread: 200,
                max_page_nodes: 2,
            },
        )
        .unwrap();
        assert_eq!(res["r-new"].replies.as_ref().unwrap().len(), 1);
        assert_eq!(res["r-new"].replies.as_ref().unwrap()[0].mentions, vec!["alex"]);
        assert!(res["r-old"].replies.is_none(), "older root over budget keeps aggregate fallback");
        assert_eq!(res["r-old"].count, 2);
    }
}
