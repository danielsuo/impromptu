//! Deterministic `Explore` workstream grouping, area extraction/ranking, actor liveness
//! filtering, legacy auto-wrapper read-time collapse, and origin/prereq/unblocks stubs.

use super::{
    classify_leaf_stage, file_scopes_of, node_requires_promoted_in_graph, non_empty_str, pos_i64,
    single_line_snippet, snippet_chars, AttentionReason, TaskAttention, TaskEdgeGraph, WorkStage,
};
use crate::dag::{is_prereq_satisfied, is_prereq_verified_submitted_raw};
use crate::migrate::LEGACY_KIND_TAG;
use crate::types::{
    has_tag, parse_node_handle, status_of_node, status_tags_in, TaskStatus, MAX_TASK_DEPTH,
    TAG_PREFIX_AREA, TAG_PREFIX_CHANNEL, TAG_SUPERSEDED, TAG_TASK,
};
use impromptu_core::state::{validate_id, Node};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

const MAX_CONTEXT_VIEW_LEN: usize = 32;
const MAX_CONTEXT_URL_BYTES: usize = 512;
const MAX_ATTACHMENT_FILENAME_CHARS: usize = 160;
const LEGACY_WRAPPER_PREFIX_A: &str = "goal-auto-";
const LEGACY_WRAPPER_PREFIX_B: &str = "goal-autoh-";

/// Sorted union of all 34 `packages/` slugs plus the 8 top-level workspace areas.
const KNOWN_AREA_SLUGS: &[&str] = &[
    "acp",
    "agents",
    "claude",
    "codemode",
    "codex",
    "compaction",
    "computer",
    "core",
    "cron",
    "diff",
    "docs",
    "eval",
    "feedback",
    "flywheel",
    "fs",
    "gemini",
    "git",
    "github",
    "imp",
    "knowledge",
    "mcp",
    "mobile",
    "models",
    "net",
    "postgres_store",
    "services",
    "shell",
    "skills",
    "specs",
    "speech2text",
    "store",
    "store_http",
    "swarm",
    "tape",
    "tasks",
    "telemetry",
    "turn",
    "ui",
    "verifiers",
    "views",
    "workbench",
    "workspace",
];

const TOP_LEVEL_SCOPE_AREAS: &[&str] = &[
    "agents", "core", "docs", "eval", "imp", "mobile", "skills", "specs", "ui", "verifiers",
];

/// Extracts normalized `Area / Plugin` facet slugs from tags and `file_scopes`.
///
/// Suppresses bare intake-provenance tags (`feedback` on `source:feedback` / `source:human_feedback`,
/// and `flywheel` on any `source:*` task) unless explicitly backed by `area:<slug>` or a matching
/// `packages/<slug>/...` file scope.
pub fn extract_task_areas(tags: &[String], file_scopes: &[String]) -> Vec<String> {
    let mut has_source_tag = false;
    let mut has_source_feedback = false;
    for raw in tags {
        let lc = raw.trim().to_ascii_lowercase();
        if lc.starts_with("source:") {
            has_source_tag = true;
            if matches!(lc.as_str(), "source:feedback" | "source:human_feedback") {
                has_source_feedback = true;
            }
        }
    }

    let mut out = BTreeSet::new();
    for raw in tags {
        let lc = raw.trim().to_ascii_lowercase();
        if let Some(rest) = lc.strip_prefix(TAG_PREFIX_AREA) {
            let slug = rest.trim();
            if !slug.is_empty() {
                out.insert(slug.to_string());
            }
        } else if KNOWN_AREA_SLUGS.binary_search(&lc.as_str()).is_ok() {
            if (lc == "feedback" && has_source_feedback) || (lc == "flywheel" && has_source_tag) {
                continue;
            }
            out.insert(lc);
        }
    }
    for raw in file_scopes {
        let clean = raw.trim().trim_start_matches("./").trim_start_matches('/').to_ascii_lowercase();
        let mut parts = clean.split('/').filter(|p| !p.is_empty());
        let Some(first) = parts.next() else {
            continue;
        };
        if first == "packages" {
            if let Some(slug) = parts.next() {
                if !slug.contains('*') && !slug.contains('.') {
                    out.insert(slug.to_string());
                }
            }
        } else if first == "clients" {
            match parts.next() {
                Some("web") => {
                    out.insert("ui".to_string());
                }
                Some("mobile") => {
                    out.insert("mobile".to_string());
                }
                _ => {}
            }
        } else if first == "tools" {
            match parts.next() {
                Some("verify") => {
                    out.insert("verifiers".to_string());
                }
                Some("eval") => {
                    out.insert("eval".to_string());
                }
                _ => {}
            }
        } else if TOP_LEVEL_SCOPE_AREAS.binary_search(&first).is_ok() {
            out.insert(first.to_string());
        }
    }
    out.into_iter().collect()
}

/// Validates a strict lowercase ASCII view slug (`[a-z0-9][a-z0-9_-]{0,31}`).
fn validate_context_view(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() || t.len() > MAX_CONTEXT_VIEW_LEN {
        return None;
    }
    let bytes = t.as_bytes();
    if !(bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit()) {
        return None;
    }
    if bytes
        .iter()
        .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
    {
        Some(t.to_string())
    } else {
        None
    }
}

/// Validates a single-leading-`/` relative URL (`not //`, no whitespace/control/backslash, `<= 512` B).
fn validate_relative_url(raw: &str) -> Option<String> {
    if raw.is_empty()
        || raw.len() > MAX_CONTEXT_URL_BYTES
        || !raw.starts_with('/')
        || raw.starts_with("//")
        || raw.contains('\\')
        || raw.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    Some(raw.to_string())
}

/// Extracts a validated `{ view?, url? }` object from a raw `context` / `origin_context` JSON value.
pub(crate) fn sanitize_origin_context(raw: &Value) -> Option<Value> {
    let obj = raw.as_object()?;
    let view = obj.get("view").and_then(Value::as_str).and_then(validate_context_view);
    let url = obj.get("url").and_then(Value::as_str).and_then(validate_relative_url);
    if view.is_none() && url.is_none() {
        return None;
    }
    let mut out = Map::new();
    if let Some(v) = view {
        out.insert("view".into(), Value::String(v));
    }
    if let Some(u) = url {
        out.insert("url".into(), Value::String(u));
    }
    Some(Value::Object(out))
}

fn first_safe_raster_attachment(body: &Value) -> Option<Value> {
    let arr = body.get("attachments").and_then(Value::as_array)?;
    for item in arr {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(mime) = obj
            .get("mime_type")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
        else {
            continue;
        };
        if !matches!(mime.as_str(), "image/png" | "image/jpeg" | "image/webp" | "image/gif") {
            continue;
        }
        let Some(url) = obj.get("url").and_then(Value::as_str).and_then(validate_relative_url)
        else {
            continue;
        };
        let mut preview = Map::new();
        preview.insert("url".into(), Value::String(url));
        preview.insert("mime_type".into(), Value::String(mime));
        if let Some(name) = obj
            .get("filename")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        {
            preview.insert(
                "filename".into(),
                Value::String(snippet_chars(name, MAX_ATTACHMENT_FILENAME_CHARS)),
            );
        }
        return Some(Value::Object(preview));
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkstreamKind {
    Container,
    Thread,
    Chain,
    Standalone,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkstreamOriginThread {
    pub id: String,
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CriticalBlockerView {
    pub task_id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<TaskStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention_reason: Option<AttentionReason>,
    pub unblocks_count: usize,
    pub chain_len: usize,
    pub external: bool,
    pub missing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkstreamView {
    pub id: String,
    pub kind: WorkstreamKind,
    pub title: String,
    pub done_count: usize,
    pub total_count: usize,
    pub leaf_counts: BTreeMap<String, usize>,
    pub active_agents: Vec<String>,
    pub critical_blocker: Option<CriticalBlockerView>,
    pub areas: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_thread: Option<WorkstreamOriginThread>,
    pub completed: bool,
    pub task_ids: Vec<String>,
    pub updated_at: i64,
    pub priority: u8,
}

pub(crate) fn channel_of_node(node: &Node) -> Option<String> {
    non_empty_str(&node.body, "channel").map(str::to_string).or_else(|| {
        node.tags.iter().find_map(|t| t.strip_prefix(TAG_PREFIX_CHANNEL)).map(str::to_string)
    })
}

fn is_actor_token(raw: &str) -> bool {
    let Some(bare) = ["@", "agent:", "human:", "role:", "system:"]
        .into_iter()
        .find_map(|prefix| raw.strip_prefix(prefix))
    else {
        return false;
    };
    !bare.is_empty()
        && bare
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
}

/// Cleans a candidate workstream/thread title so raw `[task] task-NNNN ...` audit lines never leak.
///
/// Extracts the subject after `:` only for `[task] <id> created [(...)]: <subject> [by <actor>]`
/// and `[task] <id> (<meta>): <subject>` headers; rejects other `[task]` audit lines (such as
/// `review: approve by ...`, `auto-staffed ...`, or `status: ...`) by returning `None`.
fn clean_workstream_title(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let has_audit_prefix = trimmed
        .get(..6)
        .is_some_and(|p| p.eq_ignore_ascii_case("[task]"))
        && trimmed.as_bytes().get(6).is_none_or(u8::is_ascii_whitespace);
    if !has_audit_prefix {
        let s = single_line_snippet(trimmed, 120);
        return (!s.is_empty()).then_some(s);
    }
    let first_line = trimmed.lines().next().unwrap_or(trimmed).trim();
    let after_tag = first_line.get(6..)?.trim_start();
    let id_end = after_tag.find(char::is_whitespace)?;
    let mut rest = after_tag[id_end..].trim_start();
    let is_created = if rest.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("created")) {
        let tail = &rest[7..];
        if tail.starts_with(|c: char| c.is_whitespace() || c == '(' || c == ':') {
            rest = tail.trim_start();
            true
        } else {
            false
        }
    } else {
        false
    };
    let had_paren = if let Some(inner) = rest.strip_prefix('(') {
        let close = inner.find(')')?;
        rest = inner[close + 1..].trim_start();
        true
    } else {
        false
    };
    if !is_created && !had_paren {
        return None;
    }
    let mut subject = rest.strip_prefix(':')?.trim();
    if is_created {
        if let Some((head, actor)) = subject.rsplit_once(" by ") {
            if is_actor_token(actor.trim()) && !head.trim().is_empty() {
                subject = head.trim();
            }
        }
    }
    if subject.is_empty()
        || subject
            .get(..6)
            .is_some_and(|p| p.eq_ignore_ascii_case("[task]"))
    {
        return None;
    }
    let s = single_line_snippet(subject, 120);
    (!s.is_empty()).then_some(s)
}

fn title_of_node(node: &Node) -> String {
    ["title", "summary", "body", "text"]
        .into_iter()
        .find_map(|k| non_empty_str(&node.body, k).and_then(clean_workstream_title))
        .unwrap_or_else(|| node.id.clone())
}

/// Returns only an explicit, cleaned `title` or `summary` from a thread root node — never raw chat
/// message `body`/`text`, which drifts away from later tasks filed in a shared thread.
fn explicit_thread_title(node: &Node) -> Option<String> {
    ["title", "summary"]
        .into_iter()
        .find_map(|k| non_empty_str(&node.body, k).and_then(clean_workstream_title))
}

fn lead_member_node<'a>(
    members: &[String],
    by_id: &BTreeMap<String, &'a Node>,
) -> Option<&'a Node> {
    members
        .iter()
        .filter_map(|id| by_id.get(id).copied())
        .min_by_key(|n| {
            let terminal = status_of_node(n).is_terminal();
            let prio = n.body.get("priority").and_then(Value::as_u64).unwrap_or(2).min(4) as u8;
            (terminal, prio, std::cmp::Reverse(n.updated_at), n.id.as_str())
        })
}

fn is_concrete_actor(raw: &str) -> bool {
    let t = raw.trim().to_ascii_lowercase();
    !t.is_empty()
        && !t.starts_with("role:")
        && !t.starts_with("node:")
        && !t.starts_with("external:")
        && !t.starts_with("system:")
        && !matches!(t.as_str(), "system" | "store" | "unknown")
}

/// Normalizes a concrete actor handle so bare worker IDs and `agent:<id>` handles deduplicate.
pub(crate) fn normalize_active_actor(raw: &str) -> Option<String> {
    let t = raw.trim().trim_start_matches('@');
    if !is_concrete_actor(t) {
        return None;
    }
    let norm = if let Some((prefix, rest)) = t.split_once(':') {
        let bare = rest.trim();
        if bare.is_empty() {
            return None;
        }
        if prefix.eq_ignore_ascii_case("agent") {
            format!("agent:{bare}")
        } else if prefix.eq_ignore_ascii_case("human") {
            format!("human:{bare}")
        } else {
            return None;
        }
    } else {
        format!("agent:{t}")
    };
    validate_id("actor_id", &norm).ok()?;
    Some(norm)
}

fn is_actor_node_live(
    actor_id: &str,
    extra_nodes: &BTreeMap<String, Node>,
    deleted_ids: Option<&BTreeSet<String>>,
) -> bool {
    if deleted_ids.is_some_and(|d| d.contains(actor_id)) {
        return false;
    }
    let Some(node) = extra_nodes.get(actor_id) else {
        // Preserve synthetic fixtures that do not seed actor nodes in Store.
        return true;
    };
    if node.deleted || has_tag(&node.tags, "offline") || has_tag(&node.tags, "retired") {
        return false;
    }
    if node.body.pointer("/meta/retired").and_then(Value::as_bool) == Some(true) {
        return false;
    }
    for ptr in ["/meta/lifecycle", "/meta/status"] {
        if node
            .body
            .pointer(ptr)
            .and_then(Value::as_str)
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("retired"))
        {
            return false;
        }
    }
    true
}

fn is_legacy_terminal_status(raw: &str) -> bool {
    matches!(raw, "shipped" | "resolved" | "cancelled" | "canceled")
}

/// Returns `true` when a container root (including legacy `goal` nodes) is deleted, superseded,
/// or carries a canonical or legacy terminal status (`shipped`, `resolved`, `cancelled`, `canceled`).
fn is_container_root_terminal(node: &Node) -> bool {
    if node.deleted || has_tag(&node.tags, TAG_SUPERSEDED) || status_of_node(node).is_terminal() {
        return true;
    }
    let tags = status_tags_in(&node.tags);
    if tags.iter().any(|t| is_legacy_terminal_status(t)) {
        return true;
    }
    tags.is_empty()
        && non_empty_str(&node.body, "status")
            .is_some_and(|s| is_legacy_terminal_status(&s.to_ascii_lowercase()))
}

fn push_agent_actor(raw: &str, out: &mut BTreeSet<String>) {
    if let Some(norm) = normalize_active_actor(raw) {
        if norm.starts_with("agent:") {
            out.insert(norm);
        }
    }
}

fn collect_container_root_actors(
    node: &Node,
    graph: &TaskEdgeGraph,
    out: &mut BTreeSet<String>,
) {
    for map in [&graph.working_on, &graph.assigned_to] {
        if let Some(set) = map.get(&node.id) {
            for a in set {
                push_agent_actor(a, out);
            }
        }
    }
    if let Some(owner) = non_empty_str(&node.body, "owner") {
        push_agent_actor(owner, out);
    }
}

/// Collects candidate normalized `agent:*` actor IDs referenced by `nodes` for batch liveness lookup.
pub(crate) fn collect_workstream_actor_ids(
    nodes: &[Node],
    live_ids: &BTreeSet<String>,
    graph: &TaskEdgeGraph,
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for node in nodes {
        if node.deleted || !has_tag(&node.tags, TAG_TASK) || has_tag(&node.tags, TAG_SUPERSEDED) {
            continue;
        }
        let st = status_of_node(node);
        if st.is_terminal() {
            continue;
        }
        let is_cont = graph.is_container(node, live_ids);
        if is_cont {
            if !is_container_root_terminal(node) {
                collect_container_root_actors(node, graph, &mut out);
            }
            continue;
        }
        if st.is_active() {
            for map in [&graph.working_on, &graph.assigned_to, &graph.review_by] {
                if let Some(set) = map.get(&node.id) {
                    for a in set {
                        push_agent_actor(a, &mut out);
                    }
                }
            }
            if st != TaskStatus::Approved {
                for key in ["dispatched_worker", "dispatched_reviewer", "owner"] {
                    if let Some(a) = non_empty_str(&node.body, key) {
                        push_agent_actor(a, &mut out);
                    }
                }
            }
        }
    }
    out
}

/// Collects candidate normalized `agent:*` actor IDs from non-terminal external container roots
/// (such as legacy `goal` nodes in `extra_nodes`) that have at least one open descendant task.
pub(crate) fn collect_extra_container_actor_ids(
    extra_nodes: &BTreeMap<String, Node>,
    open_parent_ids: &BTreeSet<String>,
    graph: &TaskEdgeGraph,
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for pid in open_parent_ids {
        let Some(node) = extra_nodes.get(pid) else {
            continue;
        };
        if !(has_tag(&node.tags, LEGACY_KIND_TAG) || has_tag(&node.tags, TAG_TASK)) {
            continue;
        }
        if is_container_root_terminal(node) {
            continue;
        }
        collect_container_root_actors(node, graph, &mut out);
    }
    out
}

pub(crate) fn is_legacy_auto_wrapper(id: &str, node: Option<&Node>) -> bool {
    (id.starts_with(LEGACY_WRAPPER_PREFIX_A) || id.starts_with(LEGACY_WRAPPER_PREFIX_B))
        && node.is_some_and(|n| !n.deleted && has_tag(&n.tags, LEGACY_KIND_TAG))
}

fn origin_thread_id_of(
    node: &Node,
    graph: &TaskEdgeGraph,
    extra_nodes: &BTreeMap<String, Node>,
) -> Option<String> {
    if let Some(tid) = non_empty_str(&node.body, "origin_thread_id") {
        return Some(tid.to_string());
    }
    let resolve_ref = |raw: &str| -> Option<String> {
        let oid = parse_node_handle(raw).unwrap_or(raw.trim());
        if let Some(on) = extra_nodes.get(oid).filter(|n| !n.deleted) {
            if let Some(tid) = non_empty_str(&on.body, "thread_id") {
                return Some(tid.to_string());
            }
            return Some(on.id.clone());
        }
        (!oid.is_empty()).then(|| oid.to_string())
    };
    if let Some(origins) = graph.derived_from.get(&node.id) {
        for h in origins {
            if let Some(tid) = resolve_ref(h) {
                return Some(tid);
            }
        }
    }
    non_empty_str(&node.body, "origin_message_id").and_then(resolve_ref)
}

fn longest_downstream_chain(
    id: &str,
    member_open: &BTreeSet<String>,
    graph: &TaskEdgeGraph,
    memo: &mut BTreeMap<String, usize>,
    visiting: &mut BTreeSet<String>,
) -> usize {
    if let Some(&v) = memo.get(id) {
        return v;
    }
    if !visiting.insert(id.to_string()) {
        return 0;
    }
    let mut best = 0usize;
    if let Some(nexts) = graph.unblocks.get(id) {
        for nxt in nexts {
            if member_open.contains(nxt) {
                best = best.max(1 + longest_downstream_chain(nxt, member_open, graph, memo, visiting));
            }
        }
    }
    visiting.remove(id);
    memo.insert(id.to_string(), best);
    best
}

struct WorkstreamBuildCtx<'a> {
    by_id: &'a BTreeMap<String, &'a Node>,
    all_tasks_by_id: &'a BTreeMap<String, &'a Node>,
    live_ids: &'a BTreeSet<String>,
    extra_nodes: &'a BTreeMap<String, Node>,
    deleted_actors: Option<&'a BTreeSet<String>>,
    graph: &'a TaskEdgeGraph,
    attentions: &'a BTreeMap<String, TaskAttention>,
    unblocks_map: &'a BTreeMap<String, usize>,
}

fn rank_workstream_areas(weights: BTreeMap<String, (usize, usize)>) -> Vec<String> {
    let mut ranked: Vec<(String, usize, usize)> =
        weights.into_iter().map(|(slug, (open, total))| (slug, open, total)).collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.cmp(&a.2)).then_with(|| a.0.cmp(&b.0)));
    ranked.into_iter().map(|(slug, _, _)| slug).collect()
}

fn build_workstream(
    ctx: &WorkstreamBuildCtx<'_>,
    id: String,
    kind: WorkstreamKind,
    title: String,
    mut task_ids: Vec<String>,
    origin_thread: Option<WorkstreamOriginThread>,
    container_root: Option<&Node>,
) -> WorkstreamView {
    task_ids.sort();
    task_ids.dedup();
    let member_set: BTreeSet<String> = task_ids.iter().cloned().collect();
    let mut leaf_counts: BTreeMap<String, usize> = BTreeMap::new();
    for k in ["done", "submitted", "approved", "in_review", "in_progress", "todo", "blocked", "cancelled"] {
        leaf_counts.insert(k.to_string(), 0);
    }
    let mut done_count = 0usize;
    let mut total_count = 0usize;
    let mut agents = BTreeSet::new();
    let mut area_weights: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    let mut member_open = BTreeSet::new();
    let mut updated_at = 0i64;
    let mut priority = 4u8;

    let mut record_agent = |raw: &str| -> bool {
        let Some(norm) = normalize_active_actor(raw) else {
            return false;
        };
        if !is_actor_node_live(&norm, ctx.extra_nodes, ctx.deleted_actors) {
            return false;
        }
        agents.insert(norm);
        true
    };

    for tid in &task_ids {
        let Some(node) = ctx.by_id.get(tid).copied() else {
            continue;
        };
        updated_at = updated_at.max(node.updated_at);
        let st = status_of_node(node);
        let p = node.body.get("priority").and_then(Value::as_u64).unwrap_or(2).min(4) as u8;
        if !st.is_terminal() {
            priority = priority.min(p);
            member_open.insert(tid.clone());
        }
        let is_cont = ctx.graph.is_container(node, ctx.live_ids);
        let is_open_leaf = !is_cont && !st.is_terminal();
        for a in extract_task_areas(&node.tags, &file_scopes_of(node)) {
            let entry = area_weights.entry(a).or_insert((0, 0));
            if is_open_leaf {
                entry.0 += 1;
            }
            entry.1 += 1;
        }
        if is_cont {
            continue;
        }
        let Some(stage) = classify_leaf_stage(node) else {
            continue;
        };
        if stage == WorkStage::Cancelled {
            *leaf_counts.entry(WorkStage::Cancelled.as_str().to_string()).or_insert(0) += 1;
            continue;
        }
        if stage == WorkStage::Archived {
            continue;
        }
        total_count += 1;
        if stage == WorkStage::Done {
            done_count += 1;
        }
        *leaf_counts.entry(stage.as_str().to_string()).or_insert(0) += 1;
        if st.is_active() {
            let mut added = false;
            for map in [&ctx.graph.working_on, &ctx.graph.assigned_to, &ctx.graph.review_by] {
                if let Some(set) = map.get(tid) {
                    for a in set {
                        if record_agent(a) {
                            added = true;
                        }
                    }
                }
            }
            if !added && st != TaskStatus::Approved {
                for key in ["dispatched_worker", "dispatched_reviewer", "owner"] {
                    if let Some(a) = non_empty_str(&node.body, key) {
                        record_agent(a);
                    }
                }
            }
        }
    }

    if let Some(rn) = container_root {
        if !member_open.is_empty() && !is_container_root_terminal(rn) {
            for map in [&ctx.graph.working_on, &ctx.graph.assigned_to] {
                if let Some(set) = map.get(&rn.id) {
                    for a in set {
                        record_agent(a);
                    }
                }
            }
            if let Some(owner) = non_empty_str(&rn.body, "owner") {
                record_agent(owner);
            }
        }
    }

    let mut memo = BTreeMap::new();
    let mut visiting = BTreeSet::new();
    let lookup_node = |nid: &str| {
        ctx.all_tasks_by_id.get(nid).copied().or_else(|| ctx.extra_nodes.get(nid))
    };
    let mut candidates: BTreeSet<String> = member_open.clone();
    let mut external_requires_promoted: BTreeSet<String> = BTreeSet::new();
    for tid in &member_open {
        if let Some(deps) = ctx.graph.depends_on.get(tid) {
            let req_prom = ctx
                .by_id
                .get(tid)
                .is_some_and(|tn| node_requires_promoted_in_graph(tn, ctx.graph, lookup_node));
            for d in deps {
                if !member_set.contains(d) {
                    candidates.insert(d.clone());
                    if req_prom {
                        external_requires_promoted.insert(d.clone());
                    }
                }
            }
        }
    }
    type BlockerRank = (u8, u8, std::cmp::Reverse<usize>, std::cmp::Reverse<usize>, u8, String);
    let mut best: Option<(BlockerRank, CriticalBlockerView)> = None;
    for cid in candidates {
        let external = !member_set.contains(&cid);
        let node_opt = lookup_node(&cid).filter(|n| !n.deleted && has_tag(&n.tags, TAG_TASK));
        let (st_opt, title_c, prio_c, missing) = match node_opt {
            Some(n) => {
                let st = status_of_node(n);
                if st == TaskStatus::Done
                    || (external
                        && !external_requires_promoted.contains(&cid)
                        && is_prereq_verified_submitted_raw(&n.tags, &n.body))
                {
                    continue;
                }
                let p = n.body.get("priority").and_then(Value::as_u64).unwrap_or(2).min(4) as u8;
                (
                    Some(st),
                    title_of_node(n),
                    p,
                    matches!(st, TaskStatus::Archived | TaskStatus::Cancelled),
                )
            }
            None => (None, cid.clone(), 1, true),
        };
        let attn = ctx.attentions.get(&cid).map(|a| a.reason);
        let is_internal_container =
            !external && node_opt.is_some_and(|n| ctx.graph.is_container(n, ctx.live_ids));
        let halting = attn.is_some()
            || missing
            || external
            || matches!(st_opt, Some(TaskStatus::NeedsDecision))
            || (!is_internal_container && st_opt == Some(TaskStatus::Blocked));
        if !halting {
            continue;
        }
        let chain_len =
            longest_downstream_chain(&cid, &member_open, ctx.graph, &mut memo, &mut visiting);
        let unblocks_count = ctx.unblocks_map.get(&cid).copied().unwrap_or(chain_len);
        let attn_rank = match attn {
            Some(AttentionReason::Decision) => (0u8, 0u8),
            Some(AttentionReason::Review) => (0, 1),
            Some(AttentionReason::Triage) => (0, 2),
            Some(AttentionReason::Stalled) => (0, 3),
            None => (1, 4),
        };
        let key = (
            attn_rank.0,
            attn_rank.1,
            std::cmp::Reverse(chain_len),
            std::cmp::Reverse(unblocks_count),
            prio_c,
            cid.clone(),
        );
        if best.as_ref().is_none_or(|(bk, _)| key < *bk) {
            best = Some((
                key,
                CriticalBlockerView {
                    task_id: cid,
                    title: title_c,
                    status: st_opt,
                    attention_reason: attn,
                    unblocks_count,
                    chain_len,
                    external,
                    missing,
                },
            ));
        }
    }

    let completed = member_open.is_empty() && (total_count == 0 || done_count == total_count);
    WorkstreamView {
        id,
        kind,
        title,
        done_count,
        total_count,
        leaf_counts,
        active_agents: agents.into_iter().collect(),
        critical_blocker: best.map(|(_, v)| v),
        areas: rank_workstream_areas(area_weights),
        origin_thread,
        completed,
        task_ids,
        updated_at,
        priority,
    }
}

/// Partitions live, non-superseded tasks into mutually exclusive `Explore` workstreams
/// (`specs/tasks.md` §7.2). Returns `(all_sorted_workstreams, completed_workstream_count)`.
pub fn project_workstreams(
    tasks: &[Node],
    extra_nodes: &BTreeMap<String, Node>,
    graph: &TaskEdgeGraph,
    attentions: &BTreeMap<String, TaskAttention>,
    unblocks_map: &BTreeMap<String, usize>,
) -> (Vec<WorkstreamView>, usize) {
    project_workstreams_with_liveness(tasks, extra_nodes, None, graph, attentions, unblocks_map)
}

/// Internal projection entrypoint accepting an optional set of soft-deleted actor IDs.
pub(crate) fn project_workstreams_with_liveness(
    tasks: &[Node],
    extra_nodes: &BTreeMap<String, Node>,
    deleted_actors: Option<&BTreeSet<String>>,
    graph: &TaskEdgeGraph,
    attentions: &BTreeMap<String, TaskAttention>,
    unblocks_map: &BTreeMap<String, usize>,
) -> (Vec<WorkstreamView>, usize) {
    let mut by_id: BTreeMap<String, &Node> = BTreeMap::new();
    let mut all_tasks_by_id: BTreeMap<String, &Node> = BTreeMap::new();
    for n in tasks {
        if !n.deleted && has_tag(&n.tags, TAG_TASK) {
            all_tasks_by_id.insert(n.id.clone(), n);
            if !has_tag(&n.tags, TAG_SUPERSEDED) {
                by_id.insert(n.id.clone(), n);
            }
        }
    }
    let live_ids: BTreeSet<String> = by_id.keys().cloned().collect();
    let is_valid_parent = |pid: &str| -> bool {
        live_ids.contains(pid)
            || extra_nodes
                .get(pid)
                .is_some_and(|n| {
                    !n.deleted && (has_tag(&n.tags, TAG_TASK) || has_tag(&n.tags, LEGACY_KIND_TAG))
                })
    };

    let ctx = WorkstreamBuildCtx {
        by_id: &by_id,
        all_tasks_by_id: &all_tasks_by_id,
        live_ids: &live_ids,
        extra_nodes,
        deleted_actors,
        graph,
        attentions,
        unblocks_map,
    };

    let mut assigned = BTreeSet::new();
    let mut out = Vec::new();

    // Tier 1: Container task / legacy parent roots with >= 1 live descendant.
    let mut container_groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for tid in &live_ids {
        let mut cur = tid.as_str();
        let mut seen = BTreeSet::from([cur]);
        let mut hops = 0usize;
        while hops < MAX_TASK_DEPTH {
            let Some(pid) = graph.parent_by_child.get(cur).map(String::as_str) else {
                break;
            };
            if !is_valid_parent(pid) || !seen.insert(pid) {
                break;
            }
            cur = pid;
            hops += 1;
        }
        if cur != tid.as_str() {
            container_groups.entry(cur.to_string()).or_default().push(tid.clone());
        }
    }
    for (root_id, mut members) in container_groups {
        let root_node = by_id.get(&root_id).copied().or_else(|| extra_nodes.get(&root_id));
        let child_count = members.iter().filter(|m| m.as_str() != root_id.as_str()).count();
        if is_legacy_auto_wrapper(&root_id, root_node) && child_count <= 1 {
            // Read-time collapse of <=1-child legacy goal-auto-* wrappers without dropping the child.
            assigned.insert(root_id);
            continue;
        }
        if live_ids.contains(&root_id) {
            members.push(root_id.clone());
        }
        for m in &members {
            assigned.insert(m.clone());
        }
        let title = root_node.map(title_of_node).unwrap_or_else(|| root_id.clone());
        let origin_thread = root_node.and_then(|rn| {
            let tid = origin_thread_id_of(rn, graph, extra_nodes)?;
            let tn = extra_nodes.get(&tid).filter(|n| !n.deleted);
            let channel = match tn {
                Some(live_tn) => channel_of_node(live_tn),
                None => channel_of_node(rn),
            };
            Some(WorkstreamOriginThread {
                id: tid,
                channel,
                title: tn.and_then(explicit_thread_title),
            })
        });
        out.push(build_workstream(
            &ctx,
            root_id,
            WorkstreamKind::Container,
            title,
            members,
            origin_thread,
            root_node,
        ));
    }

    // Collapse any 0-child legacy goal-auto-* wrappers that also carry the `task` tag.
    for (tid, node) in &by_id {
        if !assigned.contains(tid) && is_legacy_auto_wrapper(tid, Some(node)) {
            assigned.insert(tid.clone());
        }
    }

    // Tier 2: Origin-thread clusters (>= 2 ungrouped root tasks sharing origin_thread_id).
    let mut by_thread: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (tid, node) in &by_id {
        if assigned.contains(tid) {
            continue;
        }
        if let Some(ot) = origin_thread_id_of(node, graph, extra_nodes) {
            by_thread.entry(ot).or_default().push(tid.clone());
        }
    }
    for (thread_id, members) in by_thread {
        if members.len() < 2 {
            continue;
        }
        for m in &members {
            assigned.insert(m.clone());
        }
        let tn = extra_nodes.get(&thread_id).filter(|n| !n.deleted);
        let first = members.first().and_then(|id| by_id.get(id).copied());
        let lead = lead_member_node(&members, &by_id).or(first);
        let explicit_title = tn.and_then(explicit_thread_title);
        let title = explicit_title
            .clone()
            .or_else(|| lead.map(title_of_node))
            .unwrap_or_else(|| thread_id.clone());
        let channel = match tn {
            Some(live_tn) => channel_of_node(live_tn),
            None => first.and_then(channel_of_node),
        };
        out.push(build_workstream(
            &ctx,
            format!("thread:{thread_id}"),
            WorkstreamKind::Thread,
            title,
            members,
            Some(WorkstreamOriginThread { id: thread_id, channel, title: explicit_title }),
            None,
        ));
    }

    // Tier 3: Weakly connected dependency chains (>= 2 remaining ungrouped root tasks).
    let remaining: BTreeSet<String> =
        live_ids.iter().filter(|id| !assigned.contains(*id)).cloned().collect();
    let mut visited = BTreeSet::new();
    let mut active_singletons = Vec::new();
    let mut done_singletons = Vec::new();
    for start in &remaining {
        if !visited.insert(start.clone()) {
            continue;
        }
        let mut comp = vec![start.clone()];
        let mut q = VecDeque::from([start.clone()]);
        while let Some(cur) = q.pop_front() {
            for map in [&graph.depends_on, &graph.unblocks] {
                if let Some(nbrs) = map.get(&cur) {
                    for nbr in nbrs {
                        if remaining.contains(nbr) && visited.insert(nbr.clone()) {
                            comp.push(nbr.clone());
                            q.push_back(nbr.clone());
                        }
                    }
                }
            }
        }
        comp.sort();
        if comp.len() >= 2 {
            let head = comp[0].clone();
            let title = by_id.get(&head).map(|n| title_of_node(n)).unwrap_or_else(|| head.clone());
            out.push(build_workstream(
                &ctx,
                format!("chain:{head}"),
                WorkstreamKind::Chain,
                title,
                comp,
                None,
                None,
            ));
        } else if by_id.get(start).is_some_and(|n| status_of_node(n).is_terminal()) {
            done_singletons.push(start.clone());
        } else {
            active_singletons.push(start.clone());
        }
    }

    if !active_singletons.is_empty() {
        out.push(build_workstream(
            &ctx,
            "standalone".to_string(),
            WorkstreamKind::Standalone,
            "Standalone".to_string(),
            active_singletons,
            None,
            None,
        ));
    }
    if !done_singletons.is_empty() {
        out.push(build_workstream(
            &ctx,
            "standalone-completed".to_string(),
            WorkstreamKind::Standalone,
            "Standalone (completed)".to_string(),
            done_singletons,
            None,
            None,
        ));
    }

    out.sort_by(|a, b| {
        let rank = |w: &WorkstreamView| {
            let has_ny = w.critical_blocker.as_ref().is_some_and(|c| c.attention_reason.is_some());
            let cb_unblocks = w.critical_blocker.as_ref().map_or(0, |c| c.unblocks_count);
            let active_leaves = w.leaf_counts.get("in_progress").copied().unwrap_or(0)
                + w.leaf_counts.get("in_review").copied().unwrap_or(0)
                + w.leaf_counts.get("approved").copied().unwrap_or(0)
                + w.leaf_counts.get("submitted").copied().unwrap_or(0);
            (
                w.completed,
                w.kind == WorkstreamKind::Standalone,
                !has_ny,
                std::cmp::Reverse(cb_unblocks),
                std::cmp::Reverse(active_leaves),
                w.priority,
                std::cmp::Reverse(w.updated_at),
            )
        };
        rank(a).cmp(&rank(b)).then_with(|| a.id.cmp(&b.id))
    });

    let completed_count = out.iter().filter(|w| w.completed).count();
    (out, completed_count)
}

/// Projects a `derived_from` origin handle with graceful deleted/unavailable stubs.
pub fn build_origin_entry(handle: &str, nodes: &BTreeMap<String, Node>, max_chars: usize) -> Value {
    let nid = parse_node_handle(handle).unwrap_or(handle.trim());
    match nodes.get(nid) {
        Some(node) if !node.deleted => {
            let title = non_empty_str(&node.body, "title").map(str::to_string);
            let text = ["text", "body", "content", "summary"]
                .into_iter()
                .find_map(|k| non_empty_str(&node.body, k))
                .map(|s| snippet_chars(s, max_chars))
                .filter(|s| !s.is_empty());
            let author = non_empty_str(&node.body, "author")
                .or_else(|| non_empty_str(&node.body, "sender"))
                .unwrap_or(&node.owner);
            let thread_id = non_empty_str(&node.body, "thread_id").unwrap_or(nid);
            let created_at_ms = ["created_at_ms", "created_ms", "created_at"]
                .into_iter()
                .find_map(|k| pos_i64(&node.body, k))
                .unwrap_or(node.updated_at);
            let is_feedback = has_tag(&node.tags, "feedback") && !has_tag(&node.tags, TAG_TASK);
            let ctx_obj = node.body.get("context").and_then(Value::as_object);
            let context_view = ctx_obj
                .and_then(|c| c.get("view"))
                .and_then(Value::as_str)
                .and_then(validate_context_view);
            let context_url = ctx_obj
                .and_then(|c| c.get("url"))
                .and_then(Value::as_str)
                .and_then(validate_relative_url);
            let image_preview = first_safe_raster_attachment(&node.body);
            let mut out = json!({
                "handle": handle,
                "id": nid,
                "exists": true,
                "deleted": false,
                "title": title,
                "text": text,
                "author": author,
                "channel": channel_of_node(node),
                "thread_id": thread_id,
                "created_at_ms": created_at_ms,
                "is_feedback": is_feedback,
                "tags": node.tags,
            });
            if let Some(obj) = out.as_object_mut() {
                if let Some(v) = context_view {
                    obj.insert("context_view".into(), Value::String(v));
                }
                if let Some(u) = context_url {
                    obj.insert("context_url".into(), Value::String(u));
                }
                if let Some(preview) = image_preview {
                    obj.insert("image_preview".into(), preview);
                }
            }
            out
        }
        Some(_) => json!({
            "handle": handle,
            "id": nid,
            "exists": false,
            "deleted": true,
            "stub": "Origin message deleted",
        }),
        None => json!({
            "handle": handle,
            "id": nid,
            "exists": false,
            "deleted": false,
            "stub": "Origin message unavailable",
        }),
    }
}

/// Projects a resolved task edge endpoint (`depends_on`, `unblocks`, `relates_to`) using the
/// default code-level unlock rule (`status:done` or verified-submitted `status:approved`).
pub fn build_prereq_entry(dep_id: &str, nodes: &BTreeMap<String, Node>) -> Value {
    build_prereq_entry_for(dep_id, nodes, false)
}

/// Projects a task prerequisite endpoint, gating `resolved` on full `status:done` when
/// `requires_promoted` is `true`.
pub fn build_prereq_entry_for(
    dep_id: &str,
    nodes: &BTreeMap<String, Node>,
    requires_promoted: bool,
) -> Value {
    build_prereq_entry_full(dep_id, nodes, requires_promoted, None, None)
}

/// Projects a task prerequisite endpoint with optional graph `superseded_by` hydration and
/// soft-deleted ID disambiguation.
pub(crate) fn build_prereq_entry_full(
    dep_id: &str,
    nodes: &BTreeMap<String, Node>,
    requires_promoted: bool,
    graph: Option<&TaskEdgeGraph>,
    deleted_ids: Option<&BTreeSet<String>>,
) -> Value {
    match nodes.get(dep_id) {
        Some(node) if !node.deleted && has_tag(&node.tags, TAG_TASK) => {
            let st = status_of_node(node);
            let resolved = is_prereq_satisfied(node, requires_promoted);
            let state = if st == TaskStatus::Done {
                "done"
            } else if resolved {
                "submitted"
            } else {
                "unresolved"
            };
            let title = node.body.get("title").and_then(Value::as_str).unwrap_or(dep_id);
            let resolution = non_empty_str(&node.body, "resolution");
            let superseded_by = non_empty_str(&node.body, "superseded_by")
                .or_else(|| graph.and_then(|g| g.superseded_by.get(dep_id).map(String::as_str)));
            let mut out = json!({
                "id": dep_id,
                "exists": true,
                "deleted": false,
                "title": title,
                "status": st.as_str(),
                "state": state,
                "resolved": resolved,
            });
            if let Some(obj) = out.as_object_mut() {
                if let Some(r) = resolution {
                    obj.insert("resolution".into(), json!(r));
                }
                if let Some(sb) = superseded_by {
                    obj.insert("superseded_by".into(), json!(sb));
                }
            }
            out
        }
        other => {
            let is_del = other.is_some_and(|n| n.deleted)
                || deleted_ids.is_some_and(|d| d.contains(dep_id));
            json!({
                "id": dep_id,
                "exists": false,
                "deleted": is_del,
                "title": Value::Null,
                "status": Value::Null,
                "state": "missing",
                "resolved": false,
            })
        }
    }
}

/// Projects a compact downstream `unblocks` stub (`id`, `title`, `status`, `resolution`,
/// `superseded_by`, `exists`, `deleted`).
pub(crate) fn build_unblocks_stub(
    dep_id: &str,
    nodes: &BTreeMap<String, Node>,
    graph: &TaskEdgeGraph,
    deleted_ids: Option<&BTreeSet<String>>,
) -> Value {
    match nodes.get(dep_id) {
        Some(node) if !node.deleted && has_tag(&node.tags, TAG_TASK) => {
            let st = status_of_node(node);
            let title = node.body.get("title").and_then(Value::as_str).unwrap_or(dep_id);
            let resolution = non_empty_str(&node.body, "resolution");
            let superseded_by = non_empty_str(&node.body, "superseded_by")
                .or_else(|| graph.superseded_by.get(dep_id).map(String::as_str));
            json!({
                "id": dep_id,
                "title": title,
                "status": st.as_str(),
                "resolution": resolution,
                "superseded_by": superseded_by,
                "exists": true,
                "deleted": false,
            })
        }
        other => {
            let is_del = other.is_some_and(|n| n.deleted)
                || deleted_ids.is_some_and(|d| d.contains(dep_id));
            json!({
                "id": dep_id,
                "title": Value::Null,
                "status": Value::Null,
                "resolution": Value::Null,
                "superseded_by": Value::Null,
                "exists": false,
                "deleted": is_del,
            })
        }
    }
}
