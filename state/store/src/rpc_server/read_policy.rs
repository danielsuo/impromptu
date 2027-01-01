//! [`SessionReadPolicy`] visibility, table, event, and [`crate::ReadAuthorizer`] scoping
//! for authenticated `store/*` RPC and HTTP sessions.

use super::auth::DEFAULT_ALLOWED_SIBLING_DB;
use crate::backend::{
    is_actor_principal, is_agent_principal, is_human_principal, is_multi_user_backend,
    node_is_active_owner, node_is_revoked, resolve_store_members_caller_auth, validate_id,
    validate_store_relative_path, validate_table_revs_request, CommitAuthResolver, CommitError,
    CommitOp, CommitPrivilege, CommitProvenance, Edge, EventQuery, EventsPageQuery,
    EventsPageResult, Handle, IncomingSummary, IncomingSummarySpec, IncomingTreeQuery,
    IncomingTreeResult, Node, NodeTagEntry, Precondition, SqlVal, StoreBackend, StoreEvent,
    StoreEventKind, StoreRead, StoreReadResult, TagExclusion, TaggedPageItem, TaggedPageQuery,
    TaggedPageResult, DEFAULT_HUMAN_PRINCIPAL, MAX_SNAPSHOT_READS, STORE_MEMBERS_TABLE,
    STORE_PRINCIPAL,
};
use crate::pipeline::{ReadAuthContext, ReadAuthorizerHandle, StoreReadFn};
use crate::policy::{
    node_has_visibility_marker as has_visibility_marker, owned_agent_namespace_owner,
    value_has_visibility_marker, EDGE_KIND_OWNED_BY, STORE_META_NODE_ID,
};
use crate::rpc::{commit_error_to_rpc, METHOD_STORE_EVENTS_PAGE};
use crate::rpc_backend::is_missing_table_err;
use crate::scratch::ScratchCommitRequest;
use impromptu_core::pkg::validate_emit_allow_scope;
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_core::types::AgentId;
use serde_json::Value;
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

pub(super) const RESTRICTED_AGENT_TABLES: &[&str] =
    &["devices", "pairings", "device_auth", "sessions", "access_tokens", "op_dedupe"];

/// Cache-key prefix separating `StoreReadResult::Node(None)` from present nodes
/// so an absent node evaluated with inline event metadata never poisons a later
/// event lacking inline metadata (and vice versa).
const ABSENT_CACHE_PREFIX: &str = "\0absent:";
const MAX_EVENT_PAGE_LIMIT: usize = 5_000;
/// Maximum raw events scanned by a single scoped [`SessionReadPolicy::execute_events_page`] call
/// (`2 * MAX_EVENT_PAGE_LIMIT`), bounding per-RPC work while advancing `next_seq` past invisible
/// runs.
pub const MAX_EVENT_PAGE_SCAN_EVENTS: usize = 2 * MAX_EVENT_PAGE_LIMIT;
const MIN_EVENT_REFILL_BATCH: usize = 64;
const EVENT_EVICT_KEYS: &[&str] = &["id", "node_id"];
const EVENT_NODE_KEYS: &[&str] = &["id", "node_id", "src", "dst", "root_id"];
const EVENT_PARENT_KEYS: &[&str] = &["thread_id", "parent_id"];
/// Memoized `(active_rbac, allowed)` baseline `owner_only` probe (excludes `ReadAuthorizer`).
type OwnerMemo = Cell<Option<(bool, bool)>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionReadPolicy {
    AllowAll,
    DenyAll,
    Principal {
        bound: String,
        is_human: bool,
        restricted_tables: BTreeSet<String>,
        multi_user: bool,
        authorizer: Option<ReadAuthorizerHandle>,
    },
}

fn internal_err(msg: String) -> RpcError {
    RpcError::new(RpcErrorCode::InternalError, msg)
}

fn forbidden_err(msg: impl Into<String>) -> RpcError {
    RpcError::new(RpcErrorCode::Forbidden, msg)
}

fn is_owner_only_tag(tag: &str) -> bool {
    tag.eq_ignore_ascii_case("visibility:owner_only")
        || tag.eq_ignore_ascii_case("visibility:owner-only")
}

fn is_owner_only_node(node: &Node) -> bool {
    has_visibility_marker(node, "owner_only") || has_visibility_marker(node, "owner-only")
}

fn next_event_batch_limit(prev_batch: usize, remaining: usize, kept: usize) -> usize {
    let target = if kept == 0 {
        remaining.max(prev_batch.saturating_mul(2))
    } else {
        remaining
    };
    target.clamp(MIN_EVENT_REFILL_BATCH, MAX_EVENT_PAGE_LIMIT)
}

fn advance_seq_cursor(
    seq: u64,
    cur_since: u64,
    cur_max: Option<u64>,
    descending: bool,
) -> Option<(Option<u64>, bool)> {
    if seq <= cur_since || cur_max.is_some_and(|hi| seq > hi) {
        return None;
    }
    if descending {
        let next_max = seq.checked_sub(1);
        let can_advance =
            next_max.is_some_and(|m| m > cur_since && cur_max.is_none_or(|prev| m < prev));
        Some((next_max, can_advance))
    } else {
        let can_advance = cur_max.is_none_or(|hi| seq < hi);
        Some((Some(seq), can_advance))
    }
}

fn value_has_explicit_visibility_field(val: &Value) -> bool {
    match val.get("visibility") {
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Array(arr)) => arr.iter().all(|v| v.as_str().is_some()),
        _ => false,
    }
}

fn value_has_inline_vis_or_channel(val: &Value) -> bool {
    if value_has_explicit_visibility_field(val) {
        return true;
    }
    if val
        .get("channel")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
    {
        return true;
    }
    val.get("tags").and_then(Value::as_array).is_some_and(|arr| {
        arr.iter().filter_map(Value::as_str).any(|t| {
            let low = t.trim().to_ascii_lowercase();
            low.strip_prefix("visibility:")
                .or_else(|| low.strip_prefix("channel:"))
                .is_some_and(|rest| !rest.trim().is_empty())
        })
    })
}

fn event_has_inline_visibility_or_channel(kind: &str, payload: &Value) -> bool {
    use StoreEventKind as K;
    let needs_explicit_vis = payload.get("body_omitted").and_then(Value::as_bool) == Some(true)
        || matches!(K::parse(kind), Some(K::NodeDeleted | K::NodeTagsAdded | K::NodeTagsRemoved))
        || (kind.starts_with("node.") && !payload.get("body").is_some_and(Value::is_object));
    if needs_explicit_vis {
        // Without a full inline body object (or on delete/tag-delta events), a channel marker
        // alone cannot rule out body.visibility once the node is gone.
        return value_has_explicit_visibility_field(payload);
    }
    value_has_inline_vis_or_channel(payload)
        || payload
            .get("body")
            .filter(|b| b.is_object())
            .is_some_and(value_has_inline_vis_or_channel)
}

fn visit_event_parent_ids<'a>(ev: &'a StoreEvent, mut f: impl FnMut(&'a str)) {
    let body = ev.payload.get("body").filter(|b| b.is_object());
    for obj in std::iter::once(&ev.payload).chain(body) {
        for &key in EVENT_PARENT_KEYS {
            if let Some(id) = obj
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && validate_id("node id", clean_node_id(s)).is_ok())
            {
                f(id);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PrincipalAccess {
    SingleUser,
    Owner,
    Admin,
    Member,
    UserAgent,
    TeamAgent,
    Restricted,
}

fn read_active_node(backend: &dyn StoreBackend, id: &str) -> Result<Option<Node>, RpcError> {
    match backend.read(StoreRead::Node { id: id.to_string() }).map_err(internal_err)? {
        StoreReadResult::Node(n) => Ok(n.filter(|n| !n.deleted)),
        other => Err(internal_err(format!("unexpected node '{id}' read result: {other:?}"))),
    }
}

fn has_owned_by_human_edge(backend: &dyn StoreBackend, principal: &str) -> Result<bool, RpcError> {
    let req = StoreRead::Edges {
        src: Some(principal.to_string()),
        dst: None,
        kind: Some(EDGE_KIND_OWNED_BY.to_string()),
    };
    match backend.read(req).map_err(internal_err)? {
        StoreReadResult::Edges(edges) => Ok(edges.iter().any(|e| {
            e.kind.trim() == EDGE_KIND_OWNED_BY && is_human_principal(e.dst.trim())
        })),
        other => Err(internal_err(format!("unexpected edges read result: {other:?}"))),
    }
}

fn is_principal_file_path(rel: &str) -> bool {
    validate_store_relative_path(rel)
        .is_ok_and(|c| c.starts_with("blobs/") || c.starts_with("artifacts/"))
}

fn human_access_from_node(node: Option<&Node>, has_authz: bool) -> PrincipalAccess {
    if node.is_some_and(node_is_active_owner) || node.is_some_and(|n| n.has_tag("role:admin")) {
        PrincipalAccess::Admin
    } else if node.is_some_and(|n| crate::backend::node_has_tag_ci(n, "role:guest")) {
        PrincipalAccess::Restricted
    } else if node.is_some_and(|n| n.has_tag("role:member")) || has_authz {
        PrincipalAccess::Member
    } else {
        PrincipalAccess::Restricted
    }
}

fn is_non_node_handle(raw: &str) -> bool {
    let t = raw.trim();
    t == "*"
        || t == STORE_PRINCIPAL
        || t.starts_with("table:")
        || t.starts_with("role:")
        || t.starts_with("supervisor:")
        || is_actor_principal(t)
}

fn is_pubsub_topic_handle(raw: &str) -> bool {
    let t = raw.trim();
    if t.is_empty() || t.contains('*') || t.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    if let Some(cid) = t.strip_prefix("channel:") {
        let b = cid.as_bytes();
        return !b.is_empty()
            && b.len() <= 128
            && b[0].is_ascii_alphanumeric()
            && !cid.ends_with(':')
            && !cid.ends_with('.')
            && !cid.contains("::")
            && !cid.contains("..")
            && b.iter()
                .all(|&c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b':'));
    }
    if let Some((ns, rest)) = t.split_once('.') {
        return !t.contains(':')
            && is_valid_inbox_namespace(ns)
            && !rest.is_empty()
            && !rest.starts_with('.')
            && !rest.ends_with('.')
            && !rest.contains("..")
            && rest
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'));
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InboxTargetKind<'a> {
    NotInbox,
    Valid { ns: &'a str, agent_id: &'a str },
    Malformed,
}

fn is_valid_inbox_namespace(ns: &str) -> bool {
    let b = ns.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && b[0].is_ascii_alphanumeric()
        && !ns.ends_with('.')
        && !ns.contains("..")
        && ns != "inbox"
        && ns != "channel"
        && b.iter()
            .all(|&c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
}

fn classify_inbox_target(raw: &str) -> InboxTargetKind<'_> {
    let clean = clean_node_id(raw.trim());
    let Some(rest) = clean.strip_prefix("inbox:") else {
        return InboxTargetKind::NotInbox;
    };
    if rest.is_empty() {
        return InboxTargetKind::Malformed;
    }
    let Some((ns, agent_id)) = rest.split_once(':') else {
        return InboxTargetKind::NotInbox;
    };
    if is_valid_inbox_namespace(ns) && AgentId::is_valid_str(agent_id) {
        InboxTargetKind::Valid { ns, agent_id }
    } else {
        InboxTargetKind::Malformed
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CallerTrustTier {
    Ring2,
    Ring3a,
    Ring3b,
}

impl CallerTrustTier {
    fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ring2" | "ring_2" | "tier:ring2" | "ring:ring2" => Some(Self::Ring2),
            "ring3a" | "ring_3a" | "tier:ring3a" | "ring:ring3a" => Some(Self::Ring3a),
            "ring3b" | "ring_3b" | "tier:ring3b" | "ring:ring3b" => Some(Self::Ring3b),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default)]
struct CallerEmitPolicy {
    tier: Option<CallerTrustTier>,
    namespace: Option<String>,
    emit_allow: Option<Vec<String>>,
    emit_allow_err: Option<&'static str>,
}

fn extract_str_list_from_json(val: &Value) -> Result<Option<Vec<String>>, &'static str> {
    match val {
        Value::Null => Ok(None),
        Value::Array(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let Some(s) = item.as_str() else {
                    return Err("emit_allow entries must be non-empty strings");
                };
                let trimmed = s.trim();
                if trimmed.is_empty() {
                    return Err("emit_allow entries must be non-empty strings");
                }
                out.push(trimmed.to_string());
            }
            Ok(Some(out))
        }
        _ => Err("emit_allow must be a JSON array of non-empty strings"),
    }
}

fn extract_str_list_from_sql(val: &SqlVal) -> Result<Option<Vec<String>>, &'static str> {
    match val {
        SqlVal::Null => Ok(None),
        SqlVal::Json(v) => extract_str_list_from_json(v),
        SqlVal::Text(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return Err("emit_allow entries must be non-empty strings");
            }
            if trimmed.starts_with('[') {
                let parsed = serde_json::from_str::<Value>(trimmed)
                    .map_err(|_| "emit_allow contains malformed JSON")?;
                extract_str_list_from_json(&parsed)
            } else if trimmed.starts_with('{') || trimmed.starts_with('"') {
                Err("emit_allow must be a JSON array of non-empty strings")
            } else {
                let mut out = Vec::new();
                for part in trimmed.split(',') {
                    let p = part.trim();
                    if p.is_empty() {
                        return Err("emit_allow entries must be non-empty strings");
                    }
                    out.push(p.to_string());
                }
                Ok(Some(out))
            }
        }
        _ => Err("emit_allow must be null, a JSON array, or text"),
    }
}

fn is_target_within_namespace(target: &str, ns: &str) -> bool {
    if target.starts_with("node:") || target.contains('*') || target.chars().any(char::is_control) {
        return false;
    }
    if target == ns {
        return true;
    }
    if target.starts_with(ns)
        && target.as_bytes().get(ns.len()) == Some(&b'.')
        && target.len() > ns.len() + 1
    {
        return true;
    }
    matches!(classify_inbox_target(target), InboxTargetKind::Valid { ns: t_ns, .. } if t_ns == ns)
}

fn is_valid_ring_emit_pattern(pat: &str) -> bool {
    let p = pat.trim();
    if p.is_empty() || p == "*" || p.starts_with("node:") || p.chars().any(char::is_control) {
        return false;
    }
    if let Some(prefix) = p.strip_suffix(".*") {
        return is_valid_inbox_namespace(prefix);
    }
    if let Some(rest) = p.strip_prefix("inbox:") {
        if let Some(ns) = rest.strip_suffix(":*") {
            return is_valid_inbox_namespace(ns);
        }
        return matches!(classify_inbox_target(p), InboxTargetKind::Valid { .. });
    }
    !p.contains('*')
}

fn emit_target_matches_pattern(target: &str, pat: &str) -> bool {
    let p = pat.trim();
    if !is_valid_ring_emit_pattern(p)
        || target.starts_with("node:")
        || target.contains('*')
        || target.chars().any(char::is_control)
    {
        return false;
    }
    if let Some(prefix) = p.strip_suffix(".*") {
        return target.starts_with(prefix)
            && target.as_bytes().get(prefix.len()) == Some(&b'.')
            && target.len() > prefix.len() + 1;
    }
    if let Some(rest) = p.strip_prefix("inbox:") {
        if let Some(ns) = rest.strip_suffix(":*") {
            return matches!(
                classify_inbox_target(target),
                InboxTargetKind::Valid { ns: t_ns, .. } if t_ns == ns
            );
        }
    }
    target == p
}

fn retain_event_payload_body(req: StoreRead) -> StoreRead {
    match req {
        StoreRead::EventsQuery { mut query } => {
            query.omit_payload_body = false;
            StoreRead::EventsQuery { query }
        }
        StoreRead::Snapshot { reads } => StoreRead::Snapshot {
            reads: reads
                .into_iter()
                .map(|sub| match sub {
                    StoreRead::EventsQuery { mut query } => {
                        query.omit_payload_body = false;
                        StoreRead::EventsQuery { query }
                    }
                    other => other,
                })
                .collect(),
        },
        other => other,
    }
}

fn payload_has_visibility_marker(payload: &Value, marker: &str) -> bool {
    value_has_visibility_marker(payload, marker)
        || payload
            .get("body")
            .filter(|b| b.is_object())
            .is_some_and(|b| value_has_visibility_marker(b, marker))
}

fn clean_node_id(raw: &str) -> &str {
    raw.strip_prefix("node:").unwrap_or(raw)
}

fn absent_cache_key(clean: &str) -> String {
    format!("{ABSENT_CACHE_PREFIX}{clean}")
}

fn cache_has_node(cache: &HashMap<String, bool>, clean: &str) -> bool {
    !cache.is_empty()
        && (cache.contains_key(clean) || cache.contains_key(&absent_cache_key(clean)))
}

fn is_seedable_node_id(id: &str) -> bool {
    validate_id("node id", id).is_ok_and(|trimmed| trimmed == id)
}

fn seed_active_node_cache(cache: &mut HashMap<String, bool>, node: &Node, visible: bool) {
    if !node.deleted && is_seedable_node_id(&node.id) && !cache_has_node(cache, &node.id) {
        cache.insert(node.id.clone(), visible);
    }
}

fn evict_cached_node(cache: &mut HashMap<String, bool>, raw: &str) {
    let clean = clean_node_id(raw);
    cache.remove(clean);
    cache.remove(&absent_cache_key(clean));
}

fn visit_event_evict_ids<'a>(ev: &'a StoreEvent, mut f: impl FnMut(&'a str)) {
    if !ev.kind.starts_with("node.") {
        return;
    }
    if !ev.target.trim().is_empty() {
        f(&ev.target);
    }
    for &key in EVENT_EVICT_KEYS {
        if let Some(id) = ev.payload.get(key).and_then(Value::as_str) {
            f(id);
        }
    }
}

fn event_is_owner_only(ev: &StoreEvent) -> bool {
    payload_has_visibility_marker(&ev.payload, "owner_only")
        || payload_has_visibility_marker(&ev.payload, "owner-only")
}

fn event_is_foreign_private(ev: &StoreEvent, bound: &str) -> bool {
    (payload_has_visibility_marker(&ev.payload, "private")
        || payload_has_visibility_marker(&ev.payload, "self"))
        && ev
            .payload
            .get("owner")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&ev.actor)
            != bound
}

fn result_needs_node_lookup(res: &StoreReadResult) -> bool {
    matches!(
        res,
        StoreReadResult::NodeTagEntries(_)
            | StoreReadResult::Edges(_)
            | StoreReadResult::Events(_)
            | StoreReadResult::Snapshot(_)
    )
}

fn matched_events<'a>(
    events: &'a [StoreEvent],
    matched: Option<&'a [bool]>,
) -> impl Iterator<Item = &'a StoreEvent> + 'a {
    events
        .iter()
        .enumerate()
        .filter_map(move |(i, ev)| matched.is_none_or(|m| m[i]).then_some(ev))
}

/// Per-batch node lookup entry kept separate from the caller's visibility
/// `cache` so `node.*` evictions drop stale pre-batch entries without discarding
/// freshly batched reads, and `ReadAuthorizer` checks stay deferred until exact
/// loop and `observe_event` order.
enum PrefetchedNode {
    Visible(bool),
    Deferred(Box<Node>),
    Absent,
    Unexpected,
}

fn event_tables(ev: &StoreEvent) -> impl Iterator<Item = &str> {
    let tgt = ev.target.trim().strip_prefix("table:").and_then(|r| r.split(':').next());
    let pl = ev.payload.get("table").and_then(Value::as_str);
    [tgt, pl].into_iter().flatten().map(str::trim).filter(|t| !t.is_empty())
}

fn event_touches_owner_auth(ev: &StoreEvent, bound: &str) -> bool {
    let is_sm = |raw: &str| {
        let s = raw.trim();
        let s = s.strip_prefix("table:").unwrap_or(s);
        s.split(':').next().is_some_and(|t| t.trim().eq_ignore_ascii_case(STORE_MEMBERS_TABLE))
    };
    if is_sm(&ev.target) || ev.payload.get("table").and_then(Value::as_str).is_some_and(is_sm) {
        return true;
    }
    let mut hit = clean_node_id(ev.target.trim()) == STORE_META_NODE_ID;
    visit_event_evict_ids(ev, |raw| {
        let id = clean_node_id(raw.trim());
        hit |= id == STORE_META_NODE_ID || id.eq_ignore_ascii_case(bound.trim());
    });
    hit
}

#[derive(Default)]
struct NodePrefetch {
    entries: HashMap<String, PrefetchedNode>,
    snapshot_failed: bool,
    owner_only: OwnerMemo,
    /// Per-batch baseline `store_members` read access when `store_members` is populated
    /// (excludes `ReadAuthorizer::can_read_table`; cleared on `observe_event`).
    sm_read: Cell<Option<bool>>,
}

struct EventBatchOpts<'a> {
    matched: Option<&'a [bool]>,
    project: Option<&'a EventQuery>,
    limit: Option<usize>,
}

struct CandidateCollector<'a, 'b> {
    cache: &'b HashMap<String, bool>,
    prefetched: &'b NodePrefetch,
    seen: HashSet<&'a str>,
    missing: Vec<&'a str>,
    skipped_cached: bool,
}

impl<'a, 'b> CandidateCollector<'a, 'b> {
    fn new(cache: &'b HashMap<String, bool>, prefetched: &'b NodePrefetch) -> Self {
        Self {
            cache,
            prefetched,
            seen: HashSet::new(),
            missing: Vec::new(),
            skipped_cached: false,
        }
    }

    fn push(&mut self, raw: &'a str, evicted: &HashSet<&str>) {
        let clean = clean_node_id(raw);
        if self.seen.contains(clean)
            || self.prefetched.entries.contains_key(clean)
            || validate_id("node id", clean).is_err()
        {
            return;
        }
        // Leave cached IDs out of `seen` so a later `node.*` eviction in the
        // same batch can still enqueue them for a fresh post-eviction read.
        if !evicted.contains(clean) && cache_has_node(self.cache, clean) {
            self.skipped_cached = true;
            return;
        }
        self.seen.insert(clean);
        self.missing.push(clean);
    }
}

fn classify_prefetched_result(
    policy: &SessionReadPolicy,
    res: StoreReadResult,
) -> Option<PrefetchedNode> {
    match res {
        StoreReadResult::Node(Some(node)) if policy.defers_node(&node) => {
            Some(PrefetchedNode::Deferred(Box::new(node)))
        }
        StoreReadResult::Node(Some(node)) => {
            policy.is_node_visible_cached(&node, None).ok().map(PrefetchedNode::Visible)
        }
        StoreReadResult::Node(None) => Some(PrefetchedNode::Absent),
        _ => Some(PrefetchedNode::Unexpected),
    }
}

impl NodePrefetch {
    /// Seeds an already-fetched active node under its literal `node.id` (never
    /// stripping `node:` and skipping soft-deleted rows so `StoreRead::Node`
    /// semantics stay exact).
    fn seed_node(&mut self, policy: &SessionReadPolicy, node: &Node) {
        if node.deleted || !is_seedable_node_id(&node.id) || self.entries.contains_key(&node.id) {
            return;
        }
        let entry = if policy.defers_node(node) {
            Some(PrefetchedNode::Deferred(Box::new(node.clone())))
        } else {
            policy.is_node_visible_cached(node, None).ok().map(PrefetchedNode::Visible)
        };
        if let Some(entry) = entry {
            self.entries.insert(node.id.clone(), entry);
        }
    }

    fn seed_absent(&mut self, id: &str) {
        if is_seedable_node_id(id) && !self.entries.contains_key(id) {
            self.entries.insert(id.to_string(), PrefetchedNode::Absent);
        }
    }

    fn prefetch_ids<'a>(
        &mut self,
        policy: &SessionReadPolicy,
        backend: &dyn StoreBackend,
        ids: impl IntoIterator<Item = &'a str>,
        cache: &HashMap<String, bool>,
    ) {
        if self.snapshot_failed || !matches!(policy, SessionReadPolicy::Principal { .. }) {
            return;
        }
        let evicted = HashSet::new();
        let mut collector = CandidateCollector::new(cache, self);
        for raw in ids {
            collector.push(raw, &evicted);
        }
        let missing = collector.missing;
        self.fetch_missing(policy, backend, &missing);
    }

    fn fetch_missing(
        &mut self,
        policy: &SessionReadPolicy,
        backend: &dyn StoreBackend,
        missing: &[&str],
    ) {
        // Leave 0 or 1 missing IDs to the loop's single `StoreRead::Node` path
        // so singleton checks skip snapshot transaction overhead, preserve
        // short-circuiting, and never double-read on backend error.
        if self.snapshot_failed
            || missing.len() <= 1
            || !matches!(policy, SessionReadPolicy::Principal { .. })
        {
            return;
        }
        for chunk in missing.chunks(MAX_SNAPSHOT_READS) {
            let reads = chunk.iter().map(|&id| StoreRead::Node { id: id.to_string() }).collect();
            match backend.read(StoreRead::Snapshot { reads }) {
                Ok(StoreReadResult::Snapshot(snap)) if snap.results.len() == chunk.len() => {
                    for (&id, res) in chunk.iter().zip(snap.results) {
                        if let Some(entry) = classify_prefetched_result(policy, res) {
                            self.entries.insert(id.to_string(), entry);
                        }
                    }
                }
                Ok(_) | Err(_) => {
                    // Leave remaining chunks uncached so loop-order per-ID reads
                    // preserve short-circuiting and fail closed without sending
                    // further snapshots to a failing backend.
                    self.snapshot_failed = true;
                    break;
                }
            }
        }
    }
}

fn resolve_prefetched(
    policy: &SessionReadPolicy,
    ctx: (&dyn StoreBackend, &OwnerMemo),
    clean: &str,
    entry: &PrefetchedNode,
    cache: &mut HashMap<String, bool>,
    allow_missing: bool,
) -> Result<bool, RpcError> {
    match entry {
        PrefetchedNode::Visible(visible) => {
            cache.insert(clean.to_string(), *visible);
            Ok(*visible)
        }
        PrefetchedNode::Deferred(node) => {
            let visible = policy.is_node_visible_cached(node, Some(ctx))?;
            cache.insert(clean.to_string(), visible);
            Ok(visible)
        }
        PrefetchedNode::Absent => {
            cache.insert(absent_cache_key(clean), false);
            Ok(allow_missing)
        }
        PrefetchedNode::Unexpected => {
            cache.insert(clean.to_string(), false);
            Ok(false)
        }
    }
}

fn backend_node_visible(
    policy: &SessionReadPolicy,
    backend: &dyn StoreBackend,
    node_id: &str,
    cache: &mut HashMap<String, bool>,
    prefetched: &mut NodePrefetch,
    allow_missing: bool,
) -> Result<bool, RpcError> {
    if !matches!(policy, SessionReadPolicy::Principal { .. }) {
        return Ok(matches!(policy, SessionReadPolicy::AllowAll));
    }
    let clean = clean_node_id(node_id);
    if !cache.is_empty() {
        if let Some(&cached) = cache.get(clean) {
            return Ok(cached);
        }
        if cache.contains_key(&absent_cache_key(clean)) {
            return Ok(allow_missing);
        }
    }
    let ctx = (backend, &prefetched.owner_only);
    if let Some(entry) = prefetched.entries.get(clean) {
        return resolve_prefetched(policy, ctx, clean, entry, cache, allow_missing);
    }
    match backend.read(StoreRead::Node { id: clean.to_string() }) {
        Ok(StoreReadResult::Node(Some(node))) => {
            let visible = policy.is_node_visible_cached(&node, Some(ctx))?;
            cache.insert(clean.to_string(), visible);
            let entry = if policy.defers_node(&node) {
                PrefetchedNode::Deferred(Box::new(node))
            } else {
                PrefetchedNode::Visible(visible)
            };
            prefetched.entries.insert(clean.to_string(), entry);
            Ok(visible)
        }
        Ok(StoreReadResult::Node(None)) => {
            cache.insert(absent_cache_key(clean), false);
            prefetched.entries.insert(clean.to_string(), PrefetchedNode::Absent);
            Ok(allow_missing)
        }
        Ok(_) => {
            cache.insert(clean.to_string(), false);
            prefetched.entries.insert(clean.to_string(), PrefetchedNode::Unexpected);
            Ok(false)
        }
        Err(e) => Err(internal_err(e)),
    }
}

impl SessionReadPolicy {
    /// Maximum direct `inbox:` `EmitEvent` operations permitted in a single commit
    /// (`specs/packages.md` §2.4 / `specs/agentic-calculus.md` §4.5).
    pub const MAX_DIRECT_INBOX_FANOUT_PER_COMMIT: usize = 32;

    /// Rejects commits emitting more than [`Self::MAX_DIRECT_INBOX_FANOUT_PER_COMMIT`]
    /// direct `inbox:` events in one atomic commit.
    pub fn validate_commit_emit_limits(ops: &[CommitOp]) -> Result<(), CommitError> {
        let mut inbox_emits = 0usize;
        for op in ops {
            if let CommitOp::EmitEvent { target, .. } = op {
                let clean = clean_node_id(target.trim());
                if clean.starts_with("inbox:") {
                    inbox_emits += 1;
                    if inbox_emits > Self::MAX_DIRECT_INBOX_FANOUT_PER_COMMIT {
                        return Err(CommitError::Validation(format!(
                            "direct inbox fan-out {inbox_emits} exceeds maximum {} per commit; publish wider broadcasts to a shared channel:<id> topic",
                            Self::MAX_DIRECT_INBOX_FANOUT_PER_COMMIT
                        )));
                    }
                }
            }
        }
        Ok(())
    }

    fn allows_unbacked_pubsub_topic(
        &self,
        backend: &dyn StoreBackend,
        sm_memo: Option<&Cell<Option<bool>>>,
    ) -> Result<bool, RpcError> {
        if let Some(ok) = sm_memo.and_then(Cell::get) {
            return Ok(ok);
        }
        Ok(self.resolve_principal_access_inner(backend, None, false, sm_memo, false)?
            != PrincipalAccess::Restricted)
    }

    fn allows_inbox_target_id(
        &self,
        backend: &dyn StoreBackend,
        raw_id: &str,
        sm_memo: Option<&Cell<Option<bool>>>,
    ) -> Result<bool, RpcError> {
        if matches!(self, Self::AllowAll) {
            return Ok(true);
        }
        match classify_inbox_target(raw_id) {
            InboxTargetKind::NotInbox => Ok(true),
            InboxTargetKind::Malformed => Ok(false),
            InboxTargetKind::Valid { agent_id, .. } => {
                self.allows_inbox_agent_id(backend, agent_id, sm_memo)
            }
        }
    }

    fn allows_inbox_agent_id(
        &self,
        backend: &dyn StoreBackend,
        agent_id: &str,
        sm_memo: Option<&Cell<Option<bool>>>,
    ) -> Result<bool, RpcError> {
        match self {
            Self::AllowAll => Ok(true),
            Self::DenyAll => Ok(false),
            Self::Principal { bound, is_human, .. } => {
                if *is_human {
                    return Ok(matches!(
                        self.resolve_principal_access(backend, None, false, sm_memo)?,
                        PrincipalAccess::SingleUser
                            | PrincipalAccess::Owner
                            | PrincipalAccess::Admin
                    ));
                }
                let who = bound.trim();
                if who.strip_prefix("agent:") != Some(agent_id) {
                    return Ok(false);
                }
                if let Some(ok) = sm_memo.and_then(Cell::get) {
                    return Ok(ok);
                }
                match self.resolve_principal_access_inner(backend, None, false, sm_memo, false)? {
                    PrincipalAccess::Restricted => Ok(false),
                    PrincipalAccess::SingleUser => {
                        if read_active_node(backend, who)?.is_some_and(|n| node_is_revoked(&n)) {
                            return Ok(false);
                        }
                        if let Some(ctrl) = owned_agent_namespace_owner(who) {
                            if ctrl.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)
                                || read_active_node(backend, &ctrl)?.is_some_and(|n| {
                                    node_is_revoked(&n)
                                        || crate::backend::node_has_tag_ci(&n, "role:guest")
                                })
                            {
                                return Ok(false);
                            }
                        }
                        Ok(true)
                    }
                    _ => Ok(true),
                }
            }
        }
    }

    fn resolve_caller_emit_policy(
        &self,
        backend: &dyn StoreBackend,
    ) -> Result<CallerEmitPolicy, CommitError> {
        let Self::Principal { bound, .. } = self else {
            return Ok(CallerEmitPolicy::default());
        };
        let who = bound.trim();
        let mut policy = CallerEmitPolicy::default();

        for pk in [Some(who), who.strip_prefix("agent:")].into_iter().flatten() {
            match backend.read(StoreRead::TableGet {
                table: "plugins".to_string(),
                pk: SqlVal::Text(pk.to_string()),
            }) {
                Ok(StoreReadResult::TableRow(Some(row))) => {
                    if policy.tier.is_none() {
                        policy.tier = row
                            .columns
                            .get("trust_ring")
                            .or_else(|| row.columns.get("ring"))
                            .and_then(|v| match v {
                                SqlVal::Text(s) => CallerTrustTier::parse(s),
                                _ => None,
                            });
                    }
                    if policy.namespace.is_none() {
                        policy.namespace = row.columns.get("namespace").and_then(|v| match v {
                            SqlVal::Text(s) => {
                                let t = s.trim();
                                (!t.is_empty()).then(|| t.to_string())
                            }
                            _ => None,
                        });
                    }
                    if policy.emit_allow.is_none() && policy.emit_allow_err.is_none() {
                        let non_null =
                            |v: &&SqlVal| !matches!(v, SqlVal::Null | SqlVal::Json(Value::Null));
                        if let Some(raw) = row
                            .columns
                            .get("emit_allow")
                            .filter(non_null)
                            .or_else(|| row.columns.get("emit_schemes").filter(non_null))
                        {
                            match extract_str_list_from_sql(raw) {
                                Ok(list) => policy.emit_allow = list,
                                Err(err) => policy.emit_allow_err = Some(err),
                            }
                        }
                    }
                    break;
                }
                Ok(StoreReadResult::TableRow(None)) => {}
                Ok(_) => {}
                Err(e) if is_missing_table_err(&e) => break,
                Err(e) => return Err(CommitError::Backend(e)),
            }
        }

        if let Some(node) = read_active_node(backend, who).map_err(|e| CommitError::Backend(e.message))? {
            if policy.tier.is_none() {
                policy.tier = node
                    .tags
                    .iter()
                    .find_map(|t| CallerTrustTier::parse(t))
                    .or_else(|| {
                        node.body
                            .get("trust_ring")
                            .or_else(|| node.body.get("ring"))
                            .and_then(Value::as_str)
                            .and_then(CallerTrustTier::parse)
                    });
            }
            if policy.namespace.is_none() {
                policy.namespace = node
                    .tags
                    .iter()
                    .find_map(|t| {
                        let low = t.trim();
                        low.strip_prefix("ns:")
                            .or_else(|| low.strip_prefix("namespace:"))
                            .or_else(|| low.strip_prefix("pkg:"))
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                    })
                    .or_else(|| {
                        node.body
                            .get("namespace")
                            .or_else(|| node.body.get("pkg_namespace"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                    });
            }
            if policy.emit_allow.is_none() && policy.emit_allow_err.is_none() {
                let mut has_tag_allow = false;
                let mut tag_allow = Vec::new();
                for raw in node.tags.iter().filter_map(|t| t.trim().strip_prefix("cap:emit:")) {
                    has_tag_allow = true;
                    let trimmed = raw.trim();
                    if trimmed.is_empty() {
                        policy.emit_allow_err = Some("cap:emit: tag must not be empty");
                        break;
                    }
                    tag_allow.push(trimmed.to_string());
                }
                if has_tag_allow {
                    if policy.emit_allow_err.is_none() {
                        policy.emit_allow = Some(tag_allow);
                    }
                } else if let Some(raw) = node
                    .body
                    .get("emit_allow")
                    .filter(|v| !v.is_null())
                    .or_else(|| node.body.get("emit_schemes").filter(|v| !v.is_null()))
                {
                    match extract_str_list_from_json(raw) {
                        Ok(list) => policy.emit_allow = list,
                        Err(err) => policy.emit_allow_err = Some(err),
                    }
                }
            }
        }

        Ok(policy)
    }

    fn authorize_commit_ring_emits(
        &self,
        backend: &dyn StoreBackend,
        ops: &[CommitOp],
    ) -> Result<(), CommitError> {
        let Self::Principal { bound, .. } = self else {
            return Ok(());
        };
        if !ops.iter().any(|op| matches!(op, CommitOp::EmitEvent { .. })) {
            return Ok(());
        }
        let emit_policy = self.resolve_caller_emit_policy(backend)?;
        let Some(tier) = emit_policy.tier else {
            return Ok(());
        };
        if tier == CallerTrustTier::Ring3b {
            return Err(CommitError::PermissionDenied(format!(
                "permission denied: Ring3b caller '{}' cannot emit events",
                bound.trim()
            )));
        }
        let Some(ref ns) = emit_policy.namespace else {
            return Err(CommitError::PermissionDenied(format!(
                "permission denied: caller '{}' lacks declared namespace",
                bound.trim()
            )));
        };
        if !is_valid_inbox_namespace(ns) {
            return Err(CommitError::PermissionDenied(format!(
                "permission denied: caller '{}' has invalid namespace '{ns}'",
                bound.trim()
            )));
        }
        if let Some(err) = emit_policy.emit_allow_err {
            return Err(CommitError::PermissionDenied(format!(
                "permission denied: caller '{}' has malformed emit_allow: {err}",
                bound.trim()
            )));
        }
        if let Some(ref allow) = emit_policy.emit_allow {
            if let Err(err) = validate_emit_allow_scope(ns, allow) {
                return Err(CommitError::PermissionDenied(format!(
                    "permission denied: caller '{}' emit_allow escapes namespace '{ns}': {err}",
                    bound.trim()
                )));
            }
            for pat in allow {
                if !is_valid_ring_emit_pattern(pat) {
                    return Err(CommitError::PermissionDenied(format!(
                        "permission denied: caller '{}' has invalid Ring2/Ring3a emit_allow pattern '{pat}'",
                        bound.trim()
                    )));
                }
            }
        }

        for op in ops {
            let CommitOp::EmitEvent { target, .. } = op else {
                continue;
            };
            let t = target.trim();
            if t.is_empty()
                || t.starts_with("node:")
                || t.contains('*')
                || t.chars().any(char::is_control)
            {
                return Err(CommitError::PermissionDenied(format!(
                    "permission denied: caller '{}' cannot emit malformed or wildcard target '{target}'",
                    bound.trim()
                )));
            }
            if t.starts_with("inbox:") && !matches!(classify_inbox_target(t), InboxTargetKind::Valid { .. }) {
                return Err(CommitError::PermissionDenied(format!(
                    "permission denied: caller '{}' cannot emit malformed inbox target '{target}'",
                    bound.trim()
                )));
            }
            if !is_target_within_namespace(t, ns) {
                return Err(CommitError::PermissionDenied(format!(
                    "permission denied: caller '{}' cannot emit '{t}' outside namespace '{ns}'",
                    bound.trim()
                )));
            }
            if let Some(ref allow) = emit_policy.emit_allow {
                if !allow.iter().any(|pat| emit_target_matches_pattern(t, pat)) {
                    return Err(CommitError::PermissionDenied(format!(
                        "permission denied: caller '{}' cannot emit '{t}' outside declared emit_allow scope",
                        bound.trim()
                    )));
                }
            }
        }
        Ok(())
    }

    fn has_authorizer(&self) -> bool {
        matches!(self, Self::Principal { authorizer: Some(_), .. })
    }

    fn enforces_rbac_for_backend(&self, backend: &dyn StoreBackend) -> Result<bool, RpcError> {
        let Self::Principal { authorizer: Some(authz), .. } = self else { return Ok(false) };
        authz.enforces_rbac(Some(&|r| backend.read(r))).map_err(internal_err)
    }

    fn caller_label(&self) -> &str {
        match self {
            Self::Principal { bound, .. } => bound.as_str(),
            _ => "unauthenticated",
        }
    }

    fn defers_node(&self, node: &Node) -> bool {
        self.has_authorizer()
            || matches!(classify_inbox_target(&node.id), InboxTargetKind::Valid { .. })
            || (matches!(
                self,
                Self::Principal { is_human: true, multi_user: false, authorizer: None, .. }
            ) && is_owner_only_node(node))
    }

    fn auth_ctx(&self) -> Option<(ReadAuthContext, &ReadAuthorizerHandle)> {
        let Self::Principal { bound, is_human, multi_user, authorizer: Some(authz), .. } = self
        else {
            return None;
        };
        let ctx = ReadAuthContext {
            principal: bound.clone(),
            is_human: *is_human,
            multi_user: *multi_user,
        };
        Some((ctx, authz))
    }

    /// Forwards a committed event to any attached [`crate::ReadAuthorizer`] for
    /// cache invalidation, returning `true` when visibility caches should clear.
    pub fn observe_event(&self, ev: &StoreEvent) -> bool {
        match self {
            Self::Principal { bound, is_human, authorizer: Some(authz), .. } => {
                authz.on_event(ev)
                    || (*is_human
                        && event_touches_owner_auth(ev, bound)
                        && !matches!(authz.enforces_rbac(None), Ok(true)))
            }
            Self::Principal { bound, is_human: true, multi_user: false, authorizer: None, .. } => {
                event_touches_owner_auth(ev, bound)
            }
            _ => false,
        }
    }

    fn may_allow_owner_only_static(&self) -> bool {
        match self {
            Self::AllowAll => true,
            Self::DenyAll => false,
            Self::Principal { is_human, multi_user, authorizer, .. } => {
                *is_human && (!*multi_user || authorizer.is_some())
            }
        }
    }

    fn allows_owner_only_cached(
        &self,
        backend: &dyn StoreBackend,
        memo: &OwnerMemo,
    ) -> Result<bool, RpcError> {
        let Self::Principal { bound, is_human, multi_user, .. } = self else {
            return Ok(matches!(self, Self::AllowAll));
        };
        if !*is_human {
            return Ok(false);
        }
        let active_rbac = match self.auth_ctx() {
            Some((ctx, authz)) => {
                let rf = |r| backend.read(r);
                let active = authz.enforces_rbac(Some(&rf)).map_err(internal_err)?;
                if !authz.allows_owner_only(&ctx, Some(&rf)).map_err(internal_err)? {
                    return Ok(false);
                }
                active
            }
            None => false,
        };
        if let Some((_, cached)) = memo.get().filter(|(r, _)| *r == active_rbac) {
            return Ok(cached);
        }
        let who = bound.trim();
        let allowed = match resolve_store_members_caller_auth(backend, who).map_err(internal_err)? {
            Some(a) => {
                a.privilege == CommitPrivilege::Owner
                    && a.provenance == Some(CommitProvenance::Directive)
                    && !read_active_node(backend, who)?.is_some_and(|n| node_is_revoked(&n))
            }
            None => {
                active_rbac
                    || (!*multi_user
                        && !is_multi_user_backend(backend).map_err(|e| internal_err(e.to_string()))?)
            }
        };
        memo.set(Some((active_rbac, allowed)));
        Ok(allowed)
    }

    fn is_node_visible_cached(
        &self,
        node: &Node,
        ctx: Option<(&dyn StoreBackend, &OwnerMemo)>,
    ) -> Result<bool, RpcError> {
        let Self::Principal { bound, is_human, multi_user, .. } = self else {
            return Ok(matches!(self, Self::AllowAll));
        };
        match classify_inbox_target(&node.id) {
            InboxTargetKind::Malformed => return Ok(false),
            InboxTargetKind::Valid { agent_id, .. } => {
                if let Some((backend, _)) = ctx {
                    if !self.allows_inbox_agent_id(backend, agent_id, None)? {
                        return Ok(false);
                    }
                } else if (!*is_human && bound.trim().strip_prefix("agent:") != Some(agent_id))
                    || (*is_human && *multi_user && !self.has_authorizer())
                {
                    return Ok(false);
                }
            }
            InboxTargetKind::NotInbox => {}
        }
        let owner_only = is_owner_only_node(node)
            && !crate::policy::is_host_seal_key_self_access(bound, &node.id, &node.owner);
        if (owner_only && !*is_human)
            || ((has_visibility_marker(node, "private") || has_visibility_marker(node, "self"))
                && node.owner != *bound)
        {
            return Ok(false);
        }
        let auth = self.auth_ctx();
        if owner_only {
            let ok = match (ctx, &auth) {
                (Some((b, memo)), _) => self.allows_owner_only_cached(b, memo)?,
                (None, Some((actx, authz))) => {
                    (!*multi_user || authz.enforces_rbac(None).map_err(internal_err)?)
                        && authz.allows_owner_only(actx, None).map_err(internal_err)?
                }
                (None, None) => !*multi_user,
            };
            if !ok {
                return Ok(false);
            }
        }
        let Some((actx, authz)) = auth else { return Ok(true) };
        let rf = ctx.map(|(b, _)| move |r| b.read(r));
        let read = rf.as_ref().map(|f| f as &StoreReadFn<'_>);
        authz.can_read_node(&actx, node, read).map_err(internal_err)
    }

    /// Returns whether `node` is visible to this session without a backing
    /// store reader. Fails closed (`false`) if an attached `ReadAuthorizer`
    /// returns an error (prefer [`Self::is_node_visible_for_backend`] when a
    /// backend is available).
    pub fn is_node_visible(&self, node: &Node) -> bool {
        self.is_node_visible_cached(node, None).unwrap_or(false)
    }

    /// Returns whether `node` is visible to this session, supplying `backend`
    /// as a [`StoreReadFn`] to any attached `ReadAuthorizer`.
    pub fn is_node_visible_for_backend(
        &self,
        backend: &dyn StoreBackend,
        node: &Node,
    ) -> Result<bool, RpcError> {
        self.is_node_visible_cached(node, Some((backend, &Cell::new(None))))
    }

    pub fn is_table_readable_static(&self, table: &str) -> bool {
        match self {
            Self::AllowAll => true,
            Self::DenyAll => false,
            Self::Principal { restricted_tables, .. } => {
                let low = table.trim().to_ascii_lowercase();
                !restricted_tables.contains(&low)
            }
        }
    }

    fn resolve_principal_access(
        &self,
        backend: &dyn StoreBackend,
        resolver: Option<&CommitAuthResolver>,
        check_owned_edge: bool,
        sm_memo: Option<&Cell<Option<bool>>>,
    ) -> Result<PrincipalAccess, RpcError> {
        self.resolve_principal_access_inner(backend, resolver, check_owned_edge, sm_memo, true)
    }

    fn resolve_principal_access_inner(
        &self,
        backend: &dyn StoreBackend,
        resolver: Option<&CommitAuthResolver>,
        check_owned_edge: bool,
        sm_memo: Option<&Cell<Option<bool>>>,
        check_sm_authz: bool,
    ) -> Result<PrincipalAccess, RpcError> {
        let Self::Principal { bound, is_human, multi_user, .. } = self else {
            return Ok(if matches!(self, Self::AllowAll) {
                PrincipalAccess::SingleUser
            } else {
                PrincipalAccess::Restricted
            });
        };
        let res_auth = resolver
            .map(|r| r.resolve(backend, bound).map_err(internal_err))
            .transpose()?
            .flatten();
        let bound_trim = bound.trim();
        let res_is_mu = res_auth.as_ref().is_some_and(|a| a.multi_user);
        let needs_default_sm_probe = bound_trim == DEFAULT_HUMAN_PRINCIPAL
            || (is_agent_principal(bound)
                && owned_agent_namespace_owner(bound).as_deref() == Some(DEFAULT_HUMAN_PRINCIPAL));
        let sm_auth = if res_is_mu && !needs_default_sm_probe {
            None
        } else {
            resolve_store_members_caller_auth(backend, bound).map_err(internal_err)?
        };
        let is_mu = *multi_user
            || res_is_mu
            || sm_auth.is_some()
            || is_multi_user_backend(backend).map_err(|e| internal_err(e.to_string()))?;
        if !is_mu {
            return Ok(PrincipalAccess::SingleUser);
        }
        let default_sm_trusted = sm_auth.as_ref().is_some_and(|a| {
            a.provenance
                .is_some_and(|p| p != CommitProvenance::UntrustedData)
        });
        let cache_sm = resolver.is_none() && sm_auth.is_some();
        let auth = res_auth.filter(|a| a.multi_user).or(sm_auth);
        let unrostered_default_human = bound_trim.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)
            && (bound_trim != DEFAULT_HUMAN_PRINCIPAL || !default_sm_trusted);
        let untrusted_human = *is_human
            && (unrostered_default_human
                || auth.as_ref().is_some_and(|a| {
                    a.provenance.unwrap_or(CommitProvenance::UntrustedData)
                        == CommitProvenance::UntrustedData
                }));
        let pnode = if untrusted_human { None } else { read_active_node(backend, bound.trim())? };
        let revoked = untrusted_human || pnode.as_ref().is_some_and(node_is_revoked);
        let active_rbac = check_sm_authz
            && !revoked
            && auth.is_none()
            && self.enforces_rbac_for_backend(backend)?;
        let mut access = if revoked {
            PrincipalAccess::Restricted
        } else if *is_human {
            if let Some(a) = auth {
                match a.provenance.unwrap_or(CommitProvenance::UntrustedData) {
                    CommitProvenance::UntrustedData => PrincipalAccess::Restricted,
                    CommitProvenance::Directive if a.privilege == CommitPrivilege::Owner => {
                        PrincipalAccess::Owner
                    }
                    _ if a.privilege == CommitPrivilege::Admin => PrincipalAccess::Admin,
                    _ => PrincipalAccess::Member,
                }
            } else {
                human_access_from_node(pnode.as_ref(), active_rbac)
            }
        } else if is_agent_principal(bound) {
            if let Some(ctrl) = owned_agent_namespace_owner(bound) {
                let cnode = read_active_node(backend, &ctrl)?;
                let unrostered_default_ctrl = ctrl.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)
                    && (ctrl != DEFAULT_HUMAN_PRINCIPAL || !default_sm_trusted);
                if cnode.as_ref().is_some_and(node_is_revoked) || unrostered_default_ctrl {
                    PrincipalAccess::Restricted
                } else {
                    let prov = match auth.as_ref().and_then(|a| a.provenance) {
                        Some(p) => Some(p),
                        None if auth.is_some() => {
                            let from_res = resolver
                                .map(|r| r.resolve(backend, &ctrl).map_err(internal_err))
                                .transpose()?
                                .flatten()
                                .filter(|a| a.multi_user)
                                .and_then(|a| a.provenance);
                            match from_res {
                                Some(p) => Some(p),
                                None => resolve_store_members_caller_auth(backend, &ctrl)
                                    .map_err(internal_err)?
                                    .and_then(|a| a.provenance)
                                    .or(Some(CommitProvenance::UntrustedData)),
                            }
                        }
                        None => None,
                    };
                    match prov {
                        Some(CommitProvenance::UntrustedData) => PrincipalAccess::Restricted,
                        Some(_) => PrincipalAccess::UserAgent,
                        None if human_access_from_node(cnode.as_ref(), active_rbac)
                            != PrincipalAccess::Restricted =>
                        {
                            PrincipalAccess::UserAgent
                        }
                        None => PrincipalAccess::Restricted,
                    }
                }
            } else if check_owned_edge && has_owned_by_human_edge(backend, bound)? {
                PrincipalAccess::UserAgent
            } else {
                PrincipalAccess::TeamAgent
            }
        } else {
            PrincipalAccess::Restricted
        };
        if let Some(m) = sm_memo.filter(|_| cache_sm) {
            m.set(Some(access != PrincipalAccess::Restricted));
        }
        if check_sm_authz && access != PrincipalAccess::Restricted {
            if let Some((mut ctx, authz)) = self.auth_ctx() {
                ctx.multi_user = true;
                let read_fn = |r| backend.read(r);
                if !authz
                    .can_read_table(&ctx, STORE_MEMBERS_TABLE, Some(&read_fn))
                    .map_err(internal_err)?
                {
                    return Ok(PrincipalAccess::Restricted);
                }
                if active_rbac
                    && access == PrincipalAccess::Member
                    && authz.allows_owner_only(&ctx, Some(&read_fn)).map_err(internal_err)?
                {
                    access = PrincipalAccess::Owner;
                }
            }
        }
        Ok(access)
    }

    fn is_table_readable_with_read(
        &self,
        table: &str,
        read: Option<&StoreReadFn<'_>>,
    ) -> Result<bool, RpcError> {
        if !self.is_table_readable_static(table) {
            return Ok(false);
        }
        let clean = table.trim();
        let mu_sm = matches!(self, Self::Principal { multi_user: true, .. })
            && clean.eq_ignore_ascii_case(STORE_MEMBERS_TABLE);
        let Some((ctx, authz)) = self.auth_ctx() else { return Ok(!mu_sm) };
        if mu_sm
            && (ctx.principal.trim().eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)
                || !authz.enforces_rbac(read).map_err(internal_err)?)
        {
            return Ok(false);
        }
        authz.can_read_table(&ctx, clean, read).map_err(internal_err)
    }

    /// Returns whether `table` is readable by this session without a backing
    /// store reader. Fails closed (`false`) if an attached `ReadAuthorizer`
    /// returns an error (prefer [`Self::is_table_readable_for_backend`] when a
    /// backend is available).
    pub fn is_table_readable(&self, table: &str) -> bool {
        self.is_table_readable_with_read(table, None).unwrap_or(false)
    }

    fn check_table_for_backend(
        &self,
        backend: &dyn StoreBackend,
        table: &str,
        for_ensure: bool,
        sm_memo: Option<&Cell<Option<bool>>>,
    ) -> Result<bool, RpcError> {
        if !self.is_table_readable_static(table) {
            return Ok(false);
        }
        let clean = table.trim();
        let auth = self.auth_ctx();
        let rf = |req| backend.read(req);
        if let Some((ref ctx, authz)) = auth {
            if !authz.can_read_table(ctx, clean, Some(&rf)).map_err(internal_err)? {
                return Ok(false);
            }
        }
        if !matches!(self, Self::Principal { .. })
            || !clean.eq_ignore_ascii_case(STORE_MEMBERS_TABLE)
        {
            return Ok(true);
        }
        if let Some(ok) = sm_memo.filter(|_| !for_ensure).and_then(Cell::get) {
            if let Some((mut ctx, authz)) =
                auth.filter(|(c, _)| ok && (!c.multi_user || clean != STORE_MEMBERS_TABLE))
            {
                ctx.multi_user = true;
                return authz
                    .can_read_table(&ctx, STORE_MEMBERS_TABLE, Some(&rf))
                    .map_err(internal_err);
            }
            return Ok(ok);
        }
        use PrincipalAccess as PA;
        Ok(match (for_ensure, self.resolve_principal_access(backend, None, false, sm_memo)?) {
            (true, PA::SingleUser | PA::Owner | PA::Admin) => true,
            (false, a) => a != PA::Restricted,
            _ => false,
        })
    }

    /// Returns whether `table` is readable by this session, supplying `backend`
    /// as a [`StoreReadFn`] to any attached `ReadAuthorizer`.
    pub fn is_table_readable_for_backend(
        &self,
        backend: &dyn StoreBackend,
        table: &str,
    ) -> Result<bool, RpcError> {
        self.check_table_for_backend(backend, table, false, None)
    }

    fn authorize_ensure_table_inner(
        &self,
        table: &str,
        check: impl FnOnce(&str) -> Result<bool, RpcError>,
    ) -> Result<(), RpcError> {
        match self {
            Self::AllowAll => Ok(()),
            Self::DenyAll => Err(RpcError::new(
                RpcErrorCode::Forbidden,
                "permission denied: unauthenticated store client cannot mutate table schemas",
            )),
            Self::Principal { bound, .. } => {
                if check(table)? {
                    Ok(())
                } else {
                    Err(RpcError::new(
                        RpcErrorCode::Forbidden,
                        format!(
                            "permission denied: principal '{bound}' cannot create or modify restricted table '{table}'"
                        ),
                    ))
                }
            }
        }
    }

    pub fn authorize_ensure_table_static(&self, table: &str) -> Result<(), RpcError> {
        self.authorize_ensure_table_inner(table, |t| Ok(self.is_table_readable_static(t)))
    }

    pub fn authorize_ensure_table(&self, table: &str) -> Result<(), RpcError> {
        self.authorize_ensure_table_inner(table, |t| self.is_table_readable_with_read(t, None))
    }

    pub fn authorize_ensure_table_for_backend(
        &self,
        backend: &dyn StoreBackend,
        table: &str,
    ) -> Result<(), RpcError> {
        self.authorize_ensure_table_inner(table, |t| {
            self.check_table_for_backend(backend, t, true, None)
        })
    }

    fn authorize_commit_tables_inner(
        &self,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        check: &dyn Fn(&str) -> Result<bool, CommitError>,
    ) -> Result<(), CommitError> {
        if matches!(self, Self::AllowAll) {
            return Ok(());
        }
        let who = self.caller_label();
        for p in preconditions {
            if let Precondition::TableVersion { table, .. } = p {
                if !check(table)? {
                    return Err(CommitError::PermissionDenied(format!(
                        "permission denied: '{who}' cannot check precondition on restricted table '{table}'"
                    )));
                }
            }
        }
        for op in ops {
            let table = match op {
                CommitOp::TablePut { table, .. }
                | CommitOp::TablePatch { table, .. }
                | CommitOp::TableDelete { table, .. } => Some(table.as_str()),
                _ => None,
            };
            if let Some(table) = table {
                if !check(table)? {
                    return Err(CommitError::PermissionDenied(format!(
                        "permission denied: '{who}' cannot mutate restricted table '{table}'"
                    )));
                }
            }
        }
        Ok(())
    }

    pub fn authorize_commit_tables_static(
        &self,
        preconditions: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<(), CommitError> {
        self.authorize_commit_tables_inner(preconditions, ops, &|t| {
            Ok(self.is_table_readable_static(t))
        })
    }

    pub fn authorize_commit_tables(
        &self,
        preconditions: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<(), CommitError> {
        self.authorize_commit_tables_inner(preconditions, ops, &|t| {
            self.is_table_readable_with_read(t, None)
                .map_err(|e| CommitError::Backend(e.message))
        })
    }

    pub fn authorize_commit_tables_for_backend(
        &self,
        backend: &dyn StoreBackend,
        preconditions: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<(), CommitError> {
        self.authorize_commit_tables_inner(preconditions, ops, &|t| {
            self.is_table_readable_for_backend(backend, t)
                .map_err(|e| CommitError::Backend(e.message))
        })
    }

    /// Rejects commits whose `PutNode`/`PatchNode`/`DeleteNode`/`AddTags`/`RemoveTags` ops or
    /// `Precondition::NodeVersion`/`Precondition::EdgeExists` preconditions reference an existing
    /// active node invisible to this session (`visibility:owner_only`, foreign
    /// `visibility:private`/`visibility:self`, or denied by `ReadAuthorizer`), preventing
    /// exfiltration, declassification, overwrite, deletion, and existence/version probing.
    pub fn authorize_commit_nodes(
        &self,
        backend: &dyn StoreBackend,
        preconditions: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<(), CommitError> {
        Self::validate_commit_emit_limits(ops)?;
        if matches!(self, Self::AllowAll) {
            return Ok(());
        }
        let who = match self {
            Self::Principal { bound, .. } => bound.as_str(),
            Self::DenyAll => {
                return Err(CommitError::PermissionDenied(
                    "permission denied: unauthenticated store client cannot commit".into(),
                ));
            }
            Self::AllowAll => unreachable!(),
        };
        self.authorize_commit_ring_emits(backend, ops)?;
        fn push_commit_id<'a>(raw: &'a str, seen: &mut HashSet<&'a str>, ids: &mut Vec<&'a str>) {
            let nid = clean_node_id(raw.trim());
            if !nid.is_empty() && seen.insert(nid) {
                ids.push(nid);
            }
        }
        let mut seen = HashSet::new();
        let mut ids = Vec::new();
        for p in preconditions {
            match p {
                Precondition::NodeVersion { id, .. } => push_commit_id(id, &mut seen, &mut ids),
                Precondition::EdgeExists { src, dst, .. } => {
                    push_commit_id(src, &mut seen, &mut ids);
                    if let Handle::Node(id) = dst {
                        push_commit_id(id, &mut seen, &mut ids);
                    }
                }
                Precondition::TableVersion { .. } => {}
            }
        }
        for op in ops {
            match op {
                CommitOp::PutNode { id: Some(id), .. }
                | CommitOp::PatchNode { id, .. }
                | CommitOp::DeleteNode { id, .. }
                | CommitOp::AddTags { id, .. }
                | CommitOp::RemoveTags { id, .. } => push_commit_id(id, &mut seen, &mut ids),
                _ => {}
            }
        }
        let mut prefetched = NodePrefetch::default();
        if ids.len() > 1 {
            let missing: Vec<&str> =
                ids.iter().copied().filter(|id| validate_id("node id", id).is_ok()).collect();
            prefetched.fetch_missing(self, backend, &missing);
        }
        let ctx = Some((backend, &prefetched.owner_only));
        let auth_ctx = self.auth_ctx();
        let read_fn = |r: StoreRead| backend.read(r);
        for nid in ids {
            let mut target_ok = self
                .allows_inbox_target_id(backend, nid, Some(&prefetched.sm_read))
                .map_err(|e| CommitError::Backend(e.message))?;
            if target_ok {
                if let Some((ref rctx, authz)) = auth_ctx {
                    target_ok = authz
                        .can_read_target(rctx, &StoreRead::Node { id: nid.to_string() }, &read_fn)
                        .map_err(CommitError::Backend)?;
                }
            }
            let visible = if !target_ok {
                false
            } else {
                match prefetched.entries.get(nid) {
                    Some(PrefetchedNode::Visible(v)) => *v,
                    Some(PrefetchedNode::Deferred(node)) => self
                        .is_node_visible_cached(node, ctx)
                        .map_err(|e| CommitError::Backend(e.message))?,
                    Some(PrefetchedNode::Absent | PrefetchedNode::Unexpected) => true,
                    None => {
                        validate_id("node id", nid).map_err(CommitError::Validation)?;
                        match backend.read(StoreRead::Node { id: nid.to_string() }) {
                            Ok(StoreReadResult::Node(Some(node))) => self
                                .is_node_visible_cached(&node, ctx)
                                .map_err(|e| CommitError::Backend(e.message))?,
                            Ok(_) => true,
                            Err(e) => return Err(CommitError::Backend(e)),
                        }
                    }
                }
            };
            if !visible {
                if self.has_authorizer() {
                    return Err(CommitError::PermissionDenied(
                        crate::policy::OPAQUE_PERMISSION_DENIED.to_string(),
                    ));
                }
                return Err(CommitError::PermissionDenied(format!(
                    "permission denied: '{who}' cannot access restricted node '{nid}'"
                )));
            }
        }
        Ok(())
    }

    fn authorize_scratch_inner(
        &self,
        req: &ScratchCommitRequest,
        check: &dyn Fn(&str) -> Result<bool, RpcError>,
    ) -> Result<(), RpcError> {
        if matches!(self, Self::DenyAll) {
            return Err(RpcError::new(
                RpcErrorCode::Forbidden,
                "permission denied: unauthenticated store client cannot run scratch simulations",
            ));
        }
        if matches!(self, Self::AllowAll) {
            return Ok(());
        }
        self.authorize_commit_tables_inner(&req.preconditions, &req.ops, &|t| {
            check(t).map_err(|e| CommitError::Backend(e.message))
        })
        .map_err(commit_error_to_rpc)?;
        for spec in &req.tables {
            if !check(&spec.name)? {
                return Err(RpcError::new(
                    RpcErrorCode::Forbidden,
                    format!(
                        "permission denied: cannot access restricted table '{}' in scratch",
                        spec.name
                    ),
                ));
            }
        }
        for rd in &req.reads {
            self.authorize_read_req_inner(rd, check)?;
        }
        Ok(())
    }

    pub fn authorize_scratch_request_static(
        &self,
        req: &ScratchCommitRequest,
    ) -> Result<(), RpcError> {
        self.authorize_scratch_inner(req, &|t| Ok(self.is_table_readable_static(t)))
    }

    pub fn authorize_scratch_request(&self, req: &ScratchCommitRequest) -> Result<(), RpcError> {
        self.authorize_scratch_inner(req, &|t| self.is_table_readable_with_read(t, None))
    }

    pub fn authorize_scratch_request_for_backend(
        &self,
        backend: &dyn StoreBackend,
        req: &ScratchCommitRequest,
    ) -> Result<(), RpcError> {
        self.authorize_scratch_inner(req, &|t| self.is_table_readable_for_backend(backend, t))
    }

    /// Static allowlist check for opening a sibling store (pair with
    /// [`Self::authorize_open_sibling_for_backend`] once the primary backend is available).
    pub fn authorize_open_sibling(
        &self,
        allowed: &BTreeSet<String>,
        clean_filename: &str,
    ) -> Result<(), RpcError> {
        match self {
            Self::AllowAll => Ok(()),
            Self::DenyAll => Err(RpcError::new(
                RpcErrorCode::Forbidden,
                "permission denied: unauthenticated store client cannot open sibling stores",
            )),
            Self::Principal { bound, .. } => {
                if allowed.contains(clean_filename) {
                    Ok(())
                } else {
                    Err(RpcError::new(
                        RpcErrorCode::Forbidden,
                        format!(
                            "permission denied: principal '{bound}' cannot open sibling store '{clean_filename}'"
                        ),
                    ))
                }
            }
        }
    }

    /// Authorizes opening `clean_filename` against `backend`, restricting `telemetry.db` on
    /// `MultiUser` stores (including populated `store_members` without `store:meta`) to
    /// `Owner`/`Admin` and un-owned, non-revoked team `agent:*` writers.
    pub fn authorize_open_sibling_for_backend(
        &self,
        backend: &dyn StoreBackend,
        allowed: &BTreeSet<String>,
        clean_filename: &str,
        resolver: Option<&CommitAuthResolver>,
    ) -> Result<(), RpcError> {
        self.authorize_open_sibling(allowed, clean_filename)?;
        let Self::Principal { bound, .. } = self else {
            return Ok(());
        };
        if !clean_filename.eq_ignore_ascii_case(DEFAULT_ALLOWED_SIBLING_DB) {
            return Ok(());
        }
        match self.resolve_principal_access(backend, resolver, true, None)? {
            PrincipalAccess::SingleUser
            | PrincipalAccess::Owner
            | PrincipalAccess::Admin
            | PrincipalAccess::TeamAgent => Ok(()),
            _ => Err(RpcError::new(
                RpcErrorCode::Forbidden,
                format!(
                    "permission denied: principal '{bound}' cannot open sibling store '{clean_filename}' on multi-user store"
                ),
            )),
        }
    }

    fn authorize_file_static(&self, rel: &str, verb: &str) -> Result<(), RpcError> {
        match self {
            Self::AllowAll => Ok(()),
            Self::DenyAll => Err(RpcError::new(
                RpcErrorCode::Forbidden,
                format!("permission denied: unauthenticated store client cannot {verb} store files"),
            )),
            Self::Principal { bound, .. } => {
                if is_principal_file_path(rel) {
                    Ok(())
                } else {
                    Err(RpcError::new(
                        RpcErrorCode::Forbidden,
                        format!("permission denied: principal '{bound}' cannot {verb} store file '{rel}'"),
                    ))
                }
            }
        }
    }

    /// Confines every non-admin principal-bound file read/exists to `blobs/` and `artifacts/`.
    pub fn authorize_file_read(&self, rel: &str) -> Result<(), RpcError> {
        self.authorize_file_static(rel, "read")
    }

    /// Confines every non-admin principal-bound no-clobber file write to `blobs/` and `artifacts/`.
    pub fn authorize_file_write_noclobber(&self, rel: &str) -> Result<(), RpcError> {
        self.authorize_file_static(rel, "write")
    }

    fn authorize_file_for_backend(
        &self,
        backend: &dyn StoreBackend,
        rel: &str,
        resolver: Option<&CommitAuthResolver>,
        is_write: bool,
    ) -> Result<(), RpcError> {
        let verb = if is_write { "write" } else { "read" };
        self.authorize_file_static(rel, verb)?;
        let Self::Principal { bound, .. } = self else {
            return Ok(());
        };
        let deny = || {
            Err(RpcError::new(
                RpcErrorCode::Forbidden,
                format!("permission denied: principal '{bound}' cannot {verb} store file '{rel}'"),
            ))
        };
        let access = self.resolve_principal_access(backend, resolver, false, None)?;
        if is_write && access == PrincipalAccess::Restricted {
            // Raw file_action carries no channel to verify write_roles=[Guest], so fail closed.
            return deny();
        }
        let is_mu = access != PrincipalAccess::SingleUser;
        let Ok(clean) = validate_store_relative_path(rel) else { return deny() };
        if let Some(blob_id) = clean.strip_prefix("blobs/") {
            let nid = format!("blob:{blob_id}");
            if validate_id("node id", &nid).is_ok() {
                if let Some(node) = read_active_node(backend, &nid)? {
                    let denied_oo = is_mu
                        && is_owner_only_node(&node)
                        && access != PrincipalAccess::Owner
                        && !self.enforces_rbac_for_backend(backend)?;
                    if denied_oo || !self.is_node_visible_for_backend(backend, &node)? {
                        return deny();
                    }
                    if access == PrincipalAccess::Restricted
                        && !(node.has_tag("blob_ref") && self.enforces_rbac_for_backend(backend)?)
                    {
                        return deny();
                    }
                    return Ok(());
                }
            }
        }
        if access == PrincipalAccess::Restricted {
            return deny();
        }
        Ok(())
    }

    /// Authorizes a file read/exists against `backend`, enforcing `blob:<id>` pointer visibility
    /// and denying `MultiUser` `Guest`/revoked/unlisted reads without an authorized `blob_ref`.
    pub fn authorize_file_read_for_backend(
        &self,
        backend: &dyn StoreBackend,
        rel: &str,
        resolver: Option<&CommitAuthResolver>,
    ) -> Result<(), RpcError> {
        self.authorize_file_for_backend(backend, rel, resolver, false)
    }

    /// Authorizes a no-clobber file write against `backend`, failing closed for `MultiUser`
    /// `Guest`/revoked/unlisted callers and invisible existing `blob:<id>` pointer nodes.
    pub fn authorize_file_write_noclobber_for_backend(
        &self,
        backend: &dyn StoreBackend,
        rel: &str,
        resolver: Option<&CommitAuthResolver>,
    ) -> Result<(), RpcError> {
        self.authorize_file_for_backend(backend, rel, resolver, true)
    }

    fn authorize_read_req_inner(
        &self,
        req: &StoreRead,
        check: &dyn Fn(&str) -> Result<bool, RpcError>,
    ) -> Result<(), RpcError> {
        match self {
            Self::AllowAll => Ok(()),
            Self::DenyAll => match req {
                StoreRead::HeadSeq => Ok(()),
                _ => Err(RpcError::new(
                    RpcErrorCode::Forbidden,
                    "permission denied: unauthenticated store client cannot read store data",
                )),
            },
            Self::Principal { bound, .. } => match req {
                StoreRead::TableGet { table, .. } | StoreRead::TableQuery { table, .. } => {
                    if check(table)? {
                        Ok(())
                    } else {
                        Err(RpcError::new(
                            RpcErrorCode::Forbidden,
                            format!(
                                "permission denied: principal '{bound}' cannot read restricted table '{table}'"
                            ),
                        ))
                    }
                }
                StoreRead::Snapshot { reads } => {
                    for r in reads {
                        self.authorize_read_req_inner(r, check)?;
                    }
                    Ok(())
                }
                _ => Ok(()),
            },
        }
    }

    pub fn authorize_read_req_static(&self, req: &StoreRead) -> Result<(), RpcError> {
        self.authorize_read_req_inner(req, &|t| Ok(self.is_table_readable_static(t)))
    }

    pub fn authorize_read_req(&self, req: &StoreRead) -> Result<(), RpcError> {
        self.authorize_read_req_inner(req, &|t| self.is_table_readable_with_read(t, None))
    }

    /// Enforces static read-request authorization (failing closed on `DenyAll`
    /// except `HeadSeq` and rejecting statically restricted tables without
    /// backend reads), inbox-target access, and any attached
    /// [`crate::ReadAuthorizer::can_read_target`] check against `backend`.
    pub fn authorize_read_target_for_backend(
        &self,
        backend: &dyn StoreBackend,
        req: &StoreRead,
    ) -> Result<(), RpcError> {
        self.authorize_read_req_static(req)?;
        self.check_target(backend, req)
    }

    fn is_event_statically_hidden(&self, ev: &StoreEvent) -> bool {
        let Self::Principal { bound, is_human, .. } = self else {
            return matches!(self, Self::DenyAll);
        };
        let inbox_hidden = match classify_inbox_target(&ev.target) {
            InboxTargetKind::Malformed => true,
            InboxTargetKind::Valid { agent_id, .. } => {
                !*is_human && bound.trim().strip_prefix("agent:") != Some(agent_id)
            }
            InboxTargetKind::NotInbox => false,
        };
        inbox_hidden
            || event_tables(ev).any(|tbl| !self.is_table_readable_static(tbl))
            || (!self.may_allow_owner_only_static() && event_is_owner_only(ev))
            || event_is_foreign_private(ev, bound)
    }

    fn collect_event_candidates<'a>(
        &self,
        ev: &'a StoreEvent,
        collector: &mut CandidateCollector<'a, '_>,
        evicted: &mut HashSet<&'a str>,
    ) {
        visit_event_evict_ids(ev, |raw| {
            evicted.insert(clean_node_id(raw));
        });
        if self.is_event_statically_hidden(ev) {
            return;
        }
        if !ev.target.trim().is_empty() {
            collector.push(&ev.target, evicted);
        }
        for &key in EVENT_NODE_KEYS {
            if let Some(id) = ev.payload.get(key).and_then(Value::as_str) {
                if !id.trim().is_empty() {
                    collector.push(id, evicted);
                }
            }
        }
        visit_event_parent_ids(ev, |id| collector.push(id, evicted));
    }

    /// Prefetches uncached candidate node IDs referenced by `events`, returning
    /// `true` when any candidate was skipped due to a pre-existing `cache` hit
    /// (so a subsequent `observe_event` cache clear can re-prefetch once).
    fn prefetch_event_nodes<'a>(
        &self,
        backend: &dyn StoreBackend,
        events: impl IntoIterator<Item = &'a StoreEvent>,
        cache: &HashMap<String, bool>,
        prefetched: &mut NodePrefetch,
    ) -> bool {
        if prefetched.snapshot_failed || !matches!(self, Self::Principal { .. }) {
            return false;
        }
        let mut evicted = HashSet::new();
        let mut collector = CandidateCollector::new(cache, prefetched);
        for ev in events {
            self.collect_event_candidates(ev, &mut collector, &mut evicted);
        }
        let skipped_cached = collector.skipped_cached;
        let missing = collector.missing;
        prefetched.fetch_missing(self, backend, &missing);
        skipped_cached
    }

    fn seed_snapshot_nodes(
        &self,
        reqs: &[StoreRead],
        results: &[StoreReadResult],
        prefetched: &mut NodePrefetch,
    ) {
        for (idx, item) in results.iter().enumerate() {
            match item {
                StoreReadResult::Node(Some(node)) => prefetched.seed_node(self, node),
                StoreReadResult::Node(None) => {
                    if let Some(StoreRead::Node { id }) = reqs.get(idx) {
                        prefetched.seed_absent(id);
                    }
                }
                StoreReadResult::Nodes(nodes) => {
                    for node in nodes {
                        prefetched.seed_node(self, node);
                    }
                }
                _ => {}
            }
        }
    }

    fn collect_snapshot_candidates<'a>(
        &self,
        reqs: &[StoreRead],
        results: &'a [StoreReadResult],
        collector: &mut CandidateCollector<'a, '_>,
        evicted: &mut HashSet<&'a str>,
    ) {
        let may_allow_owner = self.may_allow_owner_only_static();
        for (idx, item) in results.iter().enumerate() {
            match item {
                // Stop collecting past a sub-result guaranteed to return
                // `Forbidden` without altering earlier sub-result error order.
                StoreReadResult::Node(Some(node))
                    if !self.has_authorizer()
                        && matches!(self.is_node_visible_cached(node, None), Ok(false)) =>
                {
                    break;
                }
                StoreReadResult::TableRow(_) | StoreReadResult::TableRows(_) => {
                    let sub_req = reqs.get(idx).unwrap_or(&StoreRead::HeadSeq);
                    if !matches!(sub_req, StoreRead::TableGet { .. } | StoreRead::TableQuery { .. })
                        || self.authorize_read_req_static(sub_req).is_err()
                    {
                        break;
                    }
                }
                StoreReadResult::NodeTagEntries(entries) => {
                    for entry in entries {
                        if may_allow_owner || !is_owner_only_tag(&entry.tag) {
                            collector.push(&entry.node_id, evicted);
                        }
                    }
                }
                StoreReadResult::Edges(edges) => {
                    for e in edges {
                        collector.push(&e.src, evicted);
                        collector.push(&e.dst, evicted);
                    }
                }
                StoreReadResult::Events(events) => {
                    for ev in events {
                        self.collect_event_candidates(ev, collector, evicted);
                    }
                }
                _ => {}
            }
        }
    }

    fn filter_tag_entries(
        &self,
        backend: &dyn StoreBackend,
        entries: Vec<NodeTagEntry>,
        cache: &mut HashMap<String, bool>,
        prefetched: &mut NodePrefetch,
    ) -> Result<Vec<NodeTagEntry>, RpcError> {
        let allow_owner = !entries.iter().any(|e| is_owner_only_tag(&e.tag))
            || self.allows_owner_only_cached(backend, &prefetched.owner_only)?;
        prefetched.prefetch_ids(
            self,
            backend,
            entries
                .iter()
                .filter(|e| allow_owner || !is_owner_only_tag(&e.tag))
                .map(|e| e.node_id.as_str()),
            cache,
        );
        let mut out = Vec::with_capacity(entries.len());
        for entry in entries {
            if !allow_owner && is_owner_only_tag(&entry.tag) {
                continue;
            }
            if backend_node_visible(self, backend, &entry.node_id, cache, prefetched, false)? {
                out.push(entry);
            }
        }
        Ok(out)
    }

    fn is_event_visible_observed(
        &self,
        backend: &dyn StoreBackend,
        ev: &StoreEvent,
        cache: &mut HashMap<String, bool>,
        prefetched: &mut NodePrefetch,
    ) -> Result<bool, RpcError> {
        let Self::Principal { bound, .. } = self else {
            return Ok(matches!(self, Self::AllowAll));
        };
        visit_event_evict_ids(ev, |raw| evict_cached_node(cache, raw));
        for tbl in event_tables(ev) {
            if !self.check_table_for_backend(backend, tbl, false, Some(&prefetched.sm_read))? {
                return Ok(false);
            }
        }
        if event_is_owner_only(ev)
            && !self.allows_owner_only_cached(backend, &prefetched.owner_only)?
        {
            return Ok(false);
        }
        if event_is_foreign_private(ev, bound) {
            return Ok(false);
        }
        let inbox_authorized = match classify_inbox_target(&ev.target) {
            InboxTargetKind::NotInbox => false,
            InboxTargetKind::Malformed => return Ok(false),
            InboxTargetKind::Valid { agent_id, .. } => {
                if !self.allows_inbox_agent_id(backend, agent_id, Some(&prefetched.sm_read))? {
                    return Ok(false);
                }
                true
            }
        };
        let has_inline_meta = event_has_inline_visibility_or_channel(&ev.kind, &ev.payload);
        let is_table_event = ev.kind.starts_with("table.")
            && !ev.target.trim().starts_with("node:")
            && ev.payload.get("table").and_then(Value::as_str).is_some_and(|t| !t.trim().is_empty());
        if !ev.target.trim().is_empty() {
            let is_non_node_or_edge =
                !ev.kind.starts_with("node.") && !ev.kind.starts_with("edge.");
            let allow_missing = has_inline_meta
                || is_table_event
                || (!ev.kind.starts_with("node.") && is_non_node_handle(&ev.target))
                || (is_non_node_or_edge && inbox_authorized);
            if !backend_node_visible(self, backend, &ev.target, cache, prefetched, allow_missing)? {
                let clean = clean_node_id(&ev.target);
                let unbacked_pubsub_ok = !allow_missing
                    && is_non_node_or_edge
                    && is_pubsub_topic_handle(&ev.target)
                    && cache.contains_key(&absent_cache_key(clean))
                    && self.allows_unbacked_pubsub_topic(backend, Some(&prefetched.sm_read))?;
                if !unbacked_pubsub_ok {
                    return Ok(false);
                }
            }
        }
        for &key in EVENT_NODE_KEYS {
            if let Some(id) = ev.payload.get(key).and_then(Value::as_str) {
                if !id.trim().is_empty() {
                    let key_inbox_ok = match classify_inbox_target(id) {
                        InboxTargetKind::NotInbox => false,
                        InboxTargetKind::Malformed => return Ok(false),
                        InboxTargetKind::Valid { agent_id, .. } => {
                            if !self.allows_inbox_agent_id(
                                backend,
                                agent_id,
                                Some(&prefetched.sm_read),
                            )? {
                                return Ok(false);
                            }
                            true
                        }
                    };
                    let allow_missing = has_inline_meta
                        || ((key == "dst" || (key == "src" && !ev.kind.starts_with("node.")))
                            && (key_inbox_ok || is_non_node_handle(id)));
                    if !backend_node_visible(self, backend, id, cache, prefetched, allow_missing)? {
                        return Ok(false);
                    }
                }
            }
        }
        let mut parent_ids = Vec::new();
        visit_event_parent_ids(ev, |id| parent_ids.push(id));
        for id in parent_ids {
            if !backend_node_visible(self, backend, id, cache, prefetched, true)? {
                return Ok(false);
            }
        }
        if let Some((ctx, authz)) = self.auth_ctx() {
            let read_fn = |req| backend.read(req);
            return authz.can_read_event(&ctx, ev, &read_fn).map_err(internal_err);
        }
        Ok(true)
    }

    pub fn is_event_visible(
        &self,
        backend: &dyn StoreBackend,
        ev: &StoreEvent,
        cache: &mut HashMap<String, bool>,
    ) -> Result<bool, RpcError> {
        if matches!(self, Self::Principal { .. }) && self.observe_event(ev) {
            cache.clear();
        }
        self.is_event_visible_observed(backend, ev, cache, &mut NodePrefetch::default())
    }

    fn filter_events_inner(
        &self,
        backend: &dyn StoreBackend,
        events: Vec<StoreEvent>,
        opts: EventBatchOpts<'_>,
        cache: &mut HashMap<String, bool>,
        prefetched: &mut NodePrefetch,
    ) -> Result<Vec<StoreEvent>, RpcError> {
        let cap = opts.limit.unwrap_or(events.len());
        if matches!(self, Self::AllowAll) {
            let mut out = Vec::with_capacity(cap.min(events.len()));
            for (i, mut ev) in events.into_iter().enumerate() {
                if out.len() >= cap {
                    break;
                }
                if opts.matched.is_none_or(|m| m[i]) {
                    if let Some(q) = opts.project {
                        q.project(&mut ev);
                    }
                    out.push(ev);
                }
            }
            return Ok(out);
        }
        if matches!(self, Self::DenyAll) {
            return Ok(Vec::new());
        }
        let mut out = if opts.limit.is_some() {
            Vec::new()
        } else {
            Vec::with_capacity(events.len())
        };
        let mut idx = 0usize;
        let mut iter = events.into_iter();
        while out.len() < cap && !iter.as_slice().is_empty() {
            let win_len = match opts.limit {
                Some(_) => iter.as_slice().len().min((cap - out.len()).max(MAX_SNAPSHOT_READS)),
                None => iter.as_slice().len(),
            };
            let win_matched = opts.matched.map(|m| &m[idx..idx + win_len]);
            let mut skipped_cached = self.prefetch_event_nodes(
                backend,
                matched_events(&iter.as_slice()[..win_len], win_matched),
                cache,
                prefetched,
            );
            for offset in 0..win_len {
                let Some(mut ev) = iter.next() else { break };
                let is_match = win_matched.is_none_or(|m| m[offset]);
                let rem = win_len - offset - 1;
                if self.observe_event(&ev) {
                    cache.clear();
                    prefetched.owner_only.set(None);
                    prefetched.sm_read.set(None);
                    if skipped_cached {
                        let rest_matched = win_matched.map(|m| &m[offset + 1..]);
                        let rest = is_match
                            .then_some(&ev)
                            .into_iter()
                            .chain(matched_events(&iter.as_slice()[..rem], rest_matched));
                        skipped_cached =
                            self.prefetch_event_nodes(backend, rest, cache, prefetched);
                    }
                } else if matches!(
                    self,
                    Self::Principal { bound, is_human: true, .. }
                        if prefetched.owner_only.get().is_some()
                            && event_touches_owner_auth(&ev, bound)
                ) {
                    prefetched.owner_only.set(None);
                }
                if !is_match {
                    visit_event_evict_ids(&ev, |raw| evict_cached_node(cache, raw));
                    continue;
                }
                if self.is_event_visible_observed(backend, &ev, cache, prefetched)? {
                    if let Some(q) = opts.project {
                        q.project(&mut ev);
                    }
                    out.push(ev);
                    if out.len() >= cap {
                        break;
                    }
                }
            }
            idx += win_len;
        }
        Ok(out)
    }

    /// Filters a watch batch while prefetching visibility only for `matched`
    /// events and forwarding every event (including unmatched ones) to
    /// [`Self::observe_event`] in exact stream order.
    pub fn filter_watch_events(
        &self,
        backend: &dyn StoreBackend,
        events: Vec<StoreEvent>,
        matched: &[bool],
        cache: &mut HashMap<String, bool>,
    ) -> Result<Vec<StoreEvent>, RpcError> {
        if events.len() != matched.len() {
            return Err(RpcError::new(
                RpcErrorCode::InvalidParams,
                format!(
                    "filter_watch_events length mismatch: events={}, matched={}",
                    events.len(),
                    matched.len()
                ),
            ));
        }
        self.filter_events_inner(
            backend,
            events,
            EventBatchOpts { matched: Some(matched), project: None, limit: None },
            cache,
            &mut NodePrefetch::default(),
        )
    }

    pub fn filter_read_result(
        &self,
        backend: &dyn StoreBackend,
        req: &StoreRead,
        res: StoreReadResult,
        cache: &mut HashMap<String, bool>,
    ) -> Result<StoreReadResult, RpcError> {
        self.filter_read_result_inner(backend, req, res, cache, &mut NodePrefetch::default())
    }

    fn filter_read_result_inner(
        &self,
        backend: &dyn StoreBackend,
        req: &StoreRead,
        res: StoreReadResult,
        cache: &mut HashMap<String, bool>,
        prefetched: &mut NodePrefetch,
    ) -> Result<StoreReadResult, RpcError> {
        if matches!(self, Self::AllowAll) {
            return Ok(res);
        }
        let is_principal = matches!(self, Self::Principal { .. });
        match res {
            StoreReadResult::Node(Some(node)) => {
                if self.is_node_visible_cached(&node, Some((backend, &prefetched.owner_only)))? {
                    if is_principal {
                        seed_active_node_cache(cache, &node, true);
                    }
                    Ok(StoreReadResult::Node(Some(node)))
                } else {
                    if self.has_authorizer() {
                        return Err(forbidden_err(crate::policy::OPAQUE_PERMISSION_DENIED));
                    }
                    let who = self.caller_label();
                    Err(forbidden_err(format!(
                        "permission denied: '{who}' cannot read restricted node '{}'",
                        node.id
                    )))
                }
            }
            StoreReadResult::Nodes(nodes) => {
                let mut out = Vec::with_capacity(nodes.len());
                for n in nodes {
                    let vis =
                        self.is_node_visible_cached(&n, Some((backend, &prefetched.owner_only)))?;
                    if is_principal {
                        seed_active_node_cache(cache, &n, vis);
                    }
                    if vis {
                        out.push(n);
                    }
                }
                Ok(StoreReadResult::Nodes(out))
            }
            StoreReadResult::TagCounts(counts) => {
                if !counts.iter().any(|tc| is_owner_only_tag(&tc.tag))
                    || self.allows_owner_only_cached(backend, &prefetched.owner_only)?
                {
                    Ok(StoreReadResult::TagCounts(counts))
                } else {
                    // Strip owner-only visibility markers themselves; aggregate counts for ordinary
                    // tags avoid full-table scans here while `Nodes`/`NodeTagEntries` filter per-node.
                    Ok(StoreReadResult::TagCounts(
                        counts.into_iter().filter(|tc| !is_owner_only_tag(&tc.tag)).collect(),
                    ))
                }
            }
            StoreReadResult::NodeTagEntries(entries) => {
                let out = self.filter_tag_entries(backend, entries, cache, prefetched)?;
                Ok(StoreReadResult::NodeTagEntries(out))
            }
            StoreReadResult::Edges(edges) => {
                prefetched.prefetch_ids(
                    self,
                    backend,
                    edges.iter().flat_map(|e| [e.src.as_str(), e.dst.as_str()]),
                    cache,
                );
                let mut out = Vec::with_capacity(edges.len());
                for e in edges {
                    if backend_node_visible(self, backend, &e.src, cache, prefetched, true)?
                        && backend_node_visible(self, backend, &e.dst, cache, prefetched, true)?
                    {
                        out.push(e);
                    }
                }
                Ok(StoreReadResult::Edges(out))
            }
            StoreReadResult::Events(events) => {
                let project = match req {
                    StoreRead::EventsQuery { query } if query.omit_payload_body => Some(query),
                    _ => None,
                };
                let out = self.filter_events_inner(
                    backend,
                    events,
                    EventBatchOpts { matched: None, project, limit: None },
                    cache,
                    prefetched,
                )?;
                Ok(StoreReadResult::Events(out))
            }
            StoreReadResult::TableRow(_) | StoreReadResult::TableRows(_) => {
                if !matches!(req, StoreRead::TableGet { .. } | StoreRead::TableQuery { .. }) {
                    return Err(RpcError::new(
                        RpcErrorCode::Forbidden,
                        "permission denied: cannot authorize table read result without matching table request",
                    ));
                }
                self.authorize_read_req_inner(req, &|t| {
                    self.is_table_readable_for_backend(backend, t)
                })?;
                Ok(res)
            }
            StoreReadResult::Snapshot(mut snap) => {
                let reqs = match req {
                    StoreRead::Snapshot { reads } => reads.as_slice(),
                    _ => &[],
                };
                if is_principal && snap.results.iter().any(result_needs_node_lookup) {
                    self.seed_snapshot_nodes(reqs, &snap.results, prefetched);
                    if !prefetched.snapshot_failed {
                        let mut evicted = HashSet::new();
                        let mut collector = CandidateCollector::new(cache, prefetched);
                        self.collect_snapshot_candidates(
                            reqs,
                            &snap.results,
                            &mut collector,
                            &mut evicted,
                        );
                        let missing = collector.missing;
                        prefetched.fetch_missing(self, backend, &missing);
                    }
                }
                let mut filtered = Vec::with_capacity(snap.results.len());
                for (idx, item) in snap.results.into_iter().enumerate() {
                    let sub_req = reqs.get(idx).unwrap_or(&StoreRead::HeadSeq);
                    filtered.push(self.filter_read_result_inner(
                        backend, sub_req, item, cache, prefetched,
                    )?);
                }
                snap.results = filtered;
                Ok(StoreReadResult::Snapshot(snap))
            }
            other => Ok(other),
        }
    }

    pub fn execute_events_page(
        &self,
        backend: &dyn StoreBackend,
        req: &EventsPageQuery,
    ) -> Result<EventsPageResult, RpcError> {
        match self {
            Self::DenyAll => {
                return Err(RpcError::new(
                    RpcErrorCode::Forbidden,
                    "permission denied: unauthenticated store client cannot query events pages",
                ));
            }
            Self::AllowAll => {
                return backend
                    .query_events_page(req)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e));
            }
            Self::Principal { .. } => {}
        }
        req.validate().map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
        if req.is_empty_range() {
            return Ok(EventsPageResult::default());
        }
        let cap = req.clamped_limit();
        let mut cur_since = req.since_seq;
        let mut cur_max = req.max_seq;
        let descending = req.descending;
        let plain_since = req.is_plain_events_since();
        let project_query = req.omit_payload_body.then(|| req.to_event_query_with_limit(cap));
        let mut batch_lim = cap;
        let mut scanned = 0usize;
        let mut out = Vec::new();
        let mut cache = HashMap::new();
        let mut sm_memo = None;
        let mut next_seq = None;
        let mut has_more = false;
        while out.len() < cap && scanned < MAX_EVENT_PAGE_SCAN_EVENTS {
            let fetch_lim = batch_lim.min(MAX_EVENT_PAGE_SCAN_EVENTS - scanned);
            let batch_req = if plain_since {
                StoreRead::EventsSince { since_seq: cur_since, limit: Some(fetch_lim) }
            } else {
                let mut q = req.to_event_query_with_limit(fetch_lim);
                q.since_seq = cur_since;
                q.max_seq = cur_max;
                q.omit_payload_body = false;
                StoreRead::EventsQuery { query: q }
            };
            let raw = match backend
                .read(batch_req)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?
            {
                StoreReadResult::Events(evs) => evs,
                _ => return Err(internal_err("unexpected event read result variant".into())),
            };
            let raw_len = raw.len();
            scanned = scanned.saturating_add(raw_len);
            let Some(last_raw_seq) = raw.last().map(|e| e.seq) else {
                has_more = false;
                break;
            };
            let exhausted_raw = raw_len < fetch_lim;
            let mut prefetched = NodePrefetch { sm_read: Cell::new(sm_memo), ..Default::default() };
            let opts = EventBatchOpts {
                matched: None,
                project: project_query.as_ref(),
                limit: Some(cap - out.len()),
            };
            let kept_events =
                self.filter_events_inner(backend, raw, opts, &mut cache, &mut prefetched)?;
            // Carry only fail-closed denials across refill batches; re-probe grants on new reads.
            sm_memo = prefetched.sm_read.get().filter(|&ok| !ok);
            let kept = kept_events.len();
            out.extend(kept_events);
            if out.len() >= cap {
                let Some(last_kept_seq) = out.last().map(|e| e.seq) else {
                    has_more = false;
                    break;
                };
                let mid_batch_stop = last_kept_seq != last_raw_seq;
                if let Some((cursor, can_advance)) =
                    advance_seq_cursor(last_kept_seq, cur_since, cur_max, descending)
                {
                    next_seq = cursor;
                    has_more = (!exhausted_raw || mid_batch_stop) && can_advance;
                } else {
                    has_more = false;
                }
                break;
            }
            let Some((cursor, can_advance)) =
                advance_seq_cursor(last_raw_seq, cur_since, cur_max, descending)
            else {
                has_more = false;
                break;
            };
            next_seq = cursor;
            if exhausted_raw || !can_advance {
                has_more = false;
                break;
            }
            if scanned >= MAX_EVENT_PAGE_SCAN_EVENTS {
                has_more = true;
                break;
            }
            if descending {
                cur_max = cursor;
            } else {
                cur_since = last_raw_seq;
            }
            batch_lim = next_event_batch_limit(batch_lim, cap - out.len(), kept);
        }
        Ok(EventsPageResult { events: out, next_seq, has_more })
    }

    fn execute_events_read(
        &self,
        backend: &dyn StoreBackend,
        req: &EventsPageQuery,
    ) -> Result<StoreReadResult, RpcError> {
        let page = self.execute_events_page(backend, req)?;
        if page.events.is_empty() && page.has_more {
            return Err(RpcError::new(
                RpcErrorCode::InvalidParams,
                format!(
                    "scoped event scan exceeded per-RPC budget ({MAX_EVENT_PAGE_SCAN_EVENTS} \
                     events) without visible matches; use {METHOD_STORE_EVENTS_PAGE} to advance \
                     cursor"
                ),
            ));
        }
        Ok(StoreReadResult::Events(page.events))
    }

    fn check_inbox_target_id(
        &self,
        backend: &dyn StoreBackend,
        raw_id: &str,
        sm_memo: &Cell<Option<bool>>,
    ) -> Result<(), RpcError> {
        if !self.allows_inbox_target_id(backend, raw_id, Some(sm_memo))? {
            if self.has_authorizer() {
                return Err(forbidden_err(crate::policy::OPAQUE_PERMISSION_DENIED));
            }
            let who = self.caller_label();
            let clean = clean_node_id(raw_id.trim());
            return Err(forbidden_err(format!(
                "permission denied: '{who}' cannot read restricted node '{clean}'"
            )));
        }
        Ok(())
    }

    fn check_inbox_target(
        &self,
        backend: &dyn StoreBackend,
        req: &StoreRead,
        sm_memo: &Cell<Option<bool>>,
    ) -> Result<(), RpcError> {
        match req {
            StoreRead::Node { id } | StoreRead::NodeTagEntries { id: Some(id), .. } => {
                self.check_inbox_target_id(backend, id, sm_memo)
            }
            StoreRead::Edges { src, dst, .. } => {
                for id in [src.as_deref(), dst.as_deref()].into_iter().flatten() {
                    self.check_inbox_target_id(backend, id, sm_memo)?;
                }
                Ok(())
            }
            StoreRead::Snapshot { reads } => {
                for sub in reads {
                    self.check_inbox_target(backend, sub, sm_memo)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn check_target(&self, backend: &dyn StoreBackend, req: &StoreRead) -> Result<(), RpcError> {
        if !matches!(self, Self::AllowAll) {
            let sm_memo = Cell::new(None);
            self.check_inbox_target(backend, req, &sm_memo)?;
        }
        if let Some((ctx, authz)) = self.auth_ctx() {
            if !authz.can_read_target(&ctx, req, &|r| backend.read(r)).map_err(internal_err)? {
                return Err(forbidden_err(crate::policy::OPAQUE_PERMISSION_DENIED));
            }
        }
        Ok(())
    }

    pub fn execute_read(
        &self,
        backend: &dyn StoreBackend,
        req: StoreRead,
    ) -> Result<StoreReadResult, RpcError> {
        self.authorize_read_req_inner(&req, &|t| self.is_table_readable_for_backend(backend, t))?;
        self.check_target(backend, &req)?;
        if matches!(self, Self::Principal { .. }) {
            match &req {
                StoreRead::EventsSince { since_seq, limit } => {
                    let page_req = EventsPageQuery {
                        since_seq: *since_seq,
                        limit: *limit,
                        ..Default::default()
                    };
                    return self.execute_events_read(backend, &page_req);
                }
                StoreRead::EventsQuery { query } => {
                    let page_req = EventsPageQuery::from(query.clone());
                    return self.execute_events_read(backend, &page_req);
                }
                _ => {}
            }
        }
        // Non-AllowAll sessions inspect inline `payload.body` visibility markers in
        // `is_event_visible`, so retain `body` during the backend read and strip it
        // inside `filter_read_result` only after visibility succeeds.
        let backend_req = if matches!(self, Self::AllowAll) {
            req.clone()
        } else {
            retain_event_payload_body(req.clone())
        };
        let res = backend
            .read(backend_req)
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
        let mut cache = HashMap::new();
        self.filter_read_result(backend, &req, res, &mut cache)
    }

    pub fn execute_active_nodes_page(
        &self,
        backend: &dyn StoreBackend,
        after_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Node>, RpcError> {
        match self {
            Self::AllowAll => backend
                .active_nodes_page(after_id, limit)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e)),
            Self::DenyAll => Err(RpcError::new(
                RpcErrorCode::Forbidden,
                "permission denied: unauthenticated store client cannot read nodes",
            )),
            Self::Principal { .. } => {
                let memo = Cell::new(None);
                let cap = limit.clamp(1, 5000);
                let mut cursor = after_id.map(str::to_string);
                let mut out = Vec::new();
                while out.len() < cap {
                    let batch = backend
                        .active_nodes_page(cursor.as_deref(), cap)
                        .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                    if batch.is_empty() {
                        break;
                    }
                    let done = batch.len() < cap;
                    cursor = batch.last().map(|n| n.id.clone());
                    for n in batch {
                        if self.is_node_visible_cached(&n, Some((backend, &memo)))? {
                            out.push(n);
                            if out.len() >= cap {
                                break;
                            }
                        }
                    }
                    if done {
                        break;
                    }
                }
                Ok(out)
            }
        }
    }

    pub fn execute_tagged_page(
        &self,
        backend: &dyn StoreBackend,
        req: &TaggedPageQuery,
    ) -> Result<TaggedPageResult, RpcError> {
        if matches!(self, Self::DenyAll) {
            return Err(RpcError::new(
                RpcErrorCode::Forbidden,
                "permission denied: unauthenticated store client cannot query tagged pages",
            ));
        }
        if matches!(self, Self::AllowAll) {
            return backend
                .query_tagged_page(req)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e));
        }
        let summary_spec = match req.incoming_summary.as_ref() {
            Some(spec) => {
                let kinds = impromptu_core::state::wire::normalize_edge_kinds(&spec.edge_kinds)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let exclusion = spec
                    .exclusion
                    .normalized()
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                Some((spec, kinds, exclusion))
            }
            None => None,
        };
        let owner_memo = Cell::new(None);
        let want = req.limit.unwrap_or(100).clamp(1, 500);
        let mut cur_ts = req.before_ts;
        let mut cur_id = req.before_id.clone();
        let mut visible = Vec::with_capacity(want + 1);
        let mut cache = HashMap::new();
        let mut backend_exhausted = false;

        while visible.len() <= want {
            let batch_lim = (want + 1 - visible.len()).clamp(32, 500);
            // Principal sessions must recompute incoming_summary with per-node visibility
            // filtering; omit it on the raw (possibly over-fetched) page and batch-hydrate
            // only the retained visible roots after truncating to `want`.
            let batch_req = TaggedPageQuery {
                before_ts: cur_ts,
                before_id: cur_id.clone(),
                limit: Some(batch_lim),
                incoming_summary: None,
                ..req.clone()
            };
            let raw_page = backend
                .query_tagged_page(&batch_req)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            let raw_empty = raw_page.items.is_empty();
            let next_cursor = (
                raw_page.next_before_ts.or_else(|| raw_page.items.last().map(|it| it.created_at)),
                raw_page
                    .next_before_id
                    .clone()
                    .or_else(|| raw_page.items.last().map(|it| it.node.id.clone())),
            );

            let mut prefetched =
                NodePrefetch { owner_only: Cell::new(owner_memo.get()), ..Default::default() };
            if raw_page.items.iter().any(|it| !it.out_edges.is_empty()) {
                for item in &raw_page.items {
                    prefetched.seed_node(self, &item.node);
                }
                let need = want + 1 - visible.len();
                let mut seen_visible = 0usize;
                let mut cands = Vec::new();
                for item in &raw_page.items {
                    if !self.has_authorizer() {
                        let ctx = Some((backend, &prefetched.owner_only));
                        if !self.is_node_visible_cached(&item.node, ctx)? {
                            continue;
                        }
                        seen_visible += 1;
                    }
                    cands.extend(item.out_edges.iter().map(|e| e.dst.as_str()));
                    if !self.has_authorizer() && seen_visible >= need {
                        break;
                    }
                }
                prefetched.prefetch_ids(self, backend, cands, &cache);
            }
            for mut item in raw_page.items {
                let vis = self
                    .is_node_visible_cached(&item.node, Some((backend, &prefetched.owner_only)))?;
                seed_active_node_cache(&mut cache, &item.node, vis);
                if !vis {
                    continue;
                }
                if item.tag_entries.iter().any(|e| is_owner_only_tag(&e.tag))
                    && !self.allows_owner_only_cached(backend, &prefetched.owner_only)?
                {
                    item.tag_entries.retain(|e| !is_owner_only_tag(&e.tag));
                }
                let mut filtered_edges = Vec::with_capacity(item.out_edges.len());
                for edge in item.out_edges {
                    if backend_node_visible(
                        self,
                        backend,
                        &edge.dst,
                        &mut cache,
                        &mut prefetched,
                        true,
                    )? {
                        filtered_edges.push(edge);
                    }
                }
                item.out_edges = filtered_edges;
                item.incoming_summary = None;
                visible.push(item);
                if visible.len() > want {
                    break;
                }
            }

            owner_memo.set(prefetched.owner_only.get());
            if raw_page.exhausted || raw_empty {
                backend_exhausted = true;
                break;
            }
            if visible.len() > want {
                break;
            }
            if next_cursor.0.is_none()
                || next_cursor.1.is_none()
                || (next_cursor.0 == cur_ts && next_cursor.1 == cur_id)
            {
                backend_exhausted = true;
                break;
            }
            cur_ts = next_cursor.0;
            cur_id = next_cursor.1;
        }

        let has_more = visible.len() > want;
        if has_more {
            visible.truncate(want);
        }
        if let Some((spec, kinds, exclusion)) = summary_spec {
            if !kinds.is_empty() && !visible.is_empty() {
                self.hydrate_incoming_summaries_batched(
                    backend,
                    &mut visible,
                    SummaryBatchSpec { spec, kinds: &kinds, exclusion: &exclusion },
                    &mut cache,
                    &owner_memo,
                )?;
            }
        }
        let exhausted = !has_more && backend_exhausted;
        let (next_before_ts, next_before_id) = if exhausted {
            (None, None)
        } else {
            visible
                .last()
                .map(|it| (Some(it.created_at), Some(it.node.id.clone())))
                .unwrap_or((None, None))
        };
        Ok(TaggedPageResult { items: visible, exhausted, next_before_ts, next_before_id })
    }

    fn hydrate_incoming_summaries_batched(
        &self,
        backend: &dyn StoreBackend,
        items: &mut [TaggedPageItem],
        batch: SummaryBatchSpec<'_>,
        cache: &mut HashMap<String, bool>,
        owner_memo: &OwnerMemo,
    ) -> Result<(), RpcError> {
        let max_nodes = batch.spec.max_descendants.unwrap_or(2000).clamp(1, 10_000);
        let max_owners = batch.spec.max_owners.min(16);
        let Some(subtrees) = collect_incoming_subtrees_batched(backend, items, &batch, max_nodes)
        else {
            return self.hydrate_incoming_summaries_fallback(
                backend,
                items,
                batch.spec,
                cache,
                owner_memo,
            );
        };
        let BatchedIncomingSubtrees { per_root, nodes } = subtrees;
        let mut prefetched =
            NodePrefetch { owner_only: Cell::new(owner_memo.get()), ..Default::default() };
        for (item, mut desc) in items.iter_mut().zip(per_root) {
            if desc.is_empty() {
                item.incoming_summary = None;
                continue;
            }
            self.check_target(backend, &StoreRead::Node { id: item.node.id.clone() })?;
            if !backend_node_visible(
                self,
                backend,
                &item.node.id,
                cache,
                &mut prefetched,
                true,
            )? {
                return Err(self.forbidden_root_err(&item.node.id));
            }
            desc.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.src.cmp(&b.src)));
            let start = desc.len().saturating_sub(SCOPED_SUMMARY_TREE_LIMIT);
            item.incoming_summary = self.summarize_visible_descendants(
                backend,
                desc[start..].iter().filter_map(|edge| {
                    nodes.get(&edge.src).and_then(Option::as_ref).map(|n| (edge.created_at, n))
                }),
                max_owners,
                cache,
                &prefetched.owner_only,
            )?;
        }
        owner_memo.set(prefetched.owner_only.get());
        Ok(())
    }

    fn hydrate_incoming_summaries_fallback(
        &self,
        backend: &dyn StoreBackend,
        items: &mut [TaggedPageItem],
        spec: &IncomingSummarySpec,
        cache: &mut HashMap<String, bool>,
        owner_memo: &OwnerMemo,
    ) -> Result<(), RpcError> {
        let max_owners = spec.max_owners.min(16);
        let mut prefetched =
            NodePrefetch { owner_only: Cell::new(owner_memo.get()), ..Default::default() };
        for item in items {
            let tree = backend
                .query_incoming_tree(&IncomingTreeQuery {
                    root_id: item.node.id.clone(),
                    edge_kinds: spec.edge_kinds.clone(),
                    exclusion: spec.exclusion.clone(),
                    max_nodes: spec.max_descendants,
                    limit: Some(SCOPED_SUMMARY_TREE_LIMIT),
                    ..Default::default()
                })
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            if tree.items.is_empty() {
                item.incoming_summary = None;
                continue;
            }
            self.check_target(backend, &StoreRead::Node { id: item.node.id.clone() })?;
            if !backend_node_visible(
                self,
                backend,
                &item.node.id,
                cache,
                &mut prefetched,
                true,
            )? {
                return Err(self.forbidden_root_err(&item.node.id));
            }
            item.incoming_summary = self.summarize_visible_descendants(
                backend,
                tree.items.iter().map(|it| (it.edge.created_at, &it.node)),
                max_owners,
                cache,
                &prefetched.owner_only,
            )?;
        }
        owner_memo.set(prefetched.owner_only.get());
        Ok(())
    }

    fn summarize_visible_descendants<'a>(
        &self,
        backend: &dyn StoreBackend,
        entries: impl Iterator<Item = (i64, &'a Node)>,
        max_owners: usize,
        cache: &mut HashMap<String, bool>,
        owner_memo: &OwnerMemo,
    ) -> Result<Option<IncomingSummary>, RpcError> {
        let mut count = 0usize;
        let mut owners = Vec::new();
        let mut last: Option<(i64, String)> = None;
        for (created_at, node) in entries {
            let vis = self.is_node_visible_cached(node, Some((backend, owner_memo)))?;
            seed_active_node_cache(cache, node, vis);
            if !vis {
                continue;
            }
            count += 1;
            if owners.len() < max_owners && !owners.contains(&node.owner) {
                owners.push(node.owner.clone());
            }
            last = Some((created_at, node.id.clone()));
        }
        Ok((count > 0).then(|| IncomingSummary {
            count,
            last_created_at: last.as_ref().map(|(ts, _)| *ts),
            last_id: last.map(|(_, id)| id),
            owners,
        }))
    }

    fn forbidden_root_err(&self, root_id: &str) -> RpcError {
        if self.has_authorizer() {
            return forbidden_err(crate::policy::OPAQUE_PERMISSION_DENIED);
        }
        let who = self.caller_label();
        forbidden_err(format!("permission denied: '{who}' cannot read restricted root node '{root_id}'"))
    }

    pub fn execute_incoming_tree(
        &self,
        backend: &dyn StoreBackend,
        req: &IncomingTreeQuery,
    ) -> Result<IncomingTreeResult, RpcError> {
        self.execute_incoming_tree_with_cache(backend, req, &mut HashMap::new(), &Cell::new(None))
    }

    fn execute_incoming_tree_with_cache(
        &self,
        backend: &dyn StoreBackend,
        req: &IncomingTreeQuery,
        cache: &mut HashMap<String, bool>,
        owner_memo: &OwnerMemo,
    ) -> Result<IncomingTreeResult, RpcError> {
        if matches!(self, Self::DenyAll) {
            return Err(RpcError::new(
                RpcErrorCode::Forbidden,
                "permission denied: unauthenticated store client cannot query incoming trees",
            ));
        }
        let mut prefetched =
            NodePrefetch { owner_only: Cell::new(owner_memo.get()), ..Default::default() };
        self.check_target(backend, &StoreRead::Node { id: req.root_id.clone() })?;
        if !matches!(self, Self::AllowAll)
            && !backend_node_visible(self, backend, &req.root_id, cache, &mut prefetched, true)?
        {
            return Err(self.forbidden_root_err(&req.root_id));
        }
        let mut tree = backend
            .query_incoming_tree(req)
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
        if matches!(self, Self::AllowAll) {
            return Ok(tree);
        }
        let mut visible_items = Vec::with_capacity(tree.items.len());
        for item in tree.items {
            let vis =
                self.is_node_visible_cached(&item.node, Some((backend, &prefetched.owner_only)))?;
            seed_active_node_cache(cache, &item.node, vis);
            if vis {
                visible_items.push(item);
            }
        }
        tree.items = visible_items;
        tree.tag_entries =
            self.filter_tag_entries(backend, tree.tag_entries, cache, &mut prefetched)?;
        owner_memo.set(prefetched.owner_only.get());
        Ok(tree)
    }

    pub fn execute_try_read_table(
        &self,
        backend: &dyn StoreBackend,
        spec: &crate::backend::TableSpec,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, RpcError> {
        if matches!(self, Self::DenyAll) {
            return Err(forbidden_err(
                "permission denied: unauthenticated store client cannot read tables",
            ));
        }
        if !self.is_table_readable_for_backend(backend, &spec.name)? {
            let who = self.caller_label();
            return Err(forbidden_err(format!(
                "permission denied: '{who}' cannot read restricted table '{}'",
                spec.name
            )));
        }
        self.authorize_read_req_inner(&req, &|t| self.is_table_readable_for_backend(backend, t))?;
        self.check_target(backend, &req)?;
        backend
            .try_read_table_spec(spec, req)
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))
    }

    pub fn execute_table_revs(
        &self,
        backend: &dyn StoreBackend,
        tables: &[String],
    ) -> Result<Option<BTreeMap<String, u64>>, RpcError> {
        if matches!(self, Self::DenyAll) {
            return Err(forbidden_err(
                "permission denied: unauthenticated store client cannot read tables",
            ));
        }
        if tables.len() > MAX_SNAPSHOT_READS {
            return Err(RpcError::new(
                RpcErrorCode::InvalidParams,
                format!(
                    "table_revs table count {} exceeds maximum {MAX_SNAPSHOT_READS}",
                    tables.len()
                ),
            ));
        }
        let forbidden = |table: &str| {
            let who = self.caller_label();
            RpcError::new(
                RpcErrorCode::Forbidden,
                format!("permission denied: '{who}' cannot read restricted table '{table}'"),
            )
        };
        for raw in tables {
            if !self.is_table_readable_static(raw) {
                return Err(forbidden(raw));
            }
        }
        let clean = validate_table_revs_request(tables)
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
        for table in &clean {
            if !self.is_table_readable_for_backend(backend, table)? {
                return Err(forbidden(table));
            }
        }
        backend
            .table_revs(&clean)
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))
    }
}

const SCOPED_SUMMARY_TREE_LIMIT: usize = 500;
const MAX_BATCHED_SUMMARY_NODES: usize = 20_000;

struct SummaryBatchSpec<'a> {
    spec: &'a IncomingSummarySpec,
    kinds: &'a [String],
    exclusion: &'a TagExclusion,
}

struct BatchedIncomingSubtrees {
    per_root: Vec<Vec<Edge>>,
    nodes: HashMap<String, Option<Node>>,
}

struct RootBfsState {
    visited: BTreeSet<String>,
    frontier: Vec<String>,
    desc: Vec<Edge>,
}

fn read_snapshot_chunk(
    backend: &dyn StoreBackend,
    reads: Vec<StoreRead>,
) -> Option<Vec<StoreReadResult>> {
    let expected = reads.len();
    if expected == 0 {
        return Some(Vec::new());
    }
    if expected == 1 {
        let single = reads.into_iter().next()?;
        return backend.read(single).ok().map(|r| vec![r]);
    }
    match backend.read(StoreRead::Snapshot { reads }) {
        Ok(StoreReadResult::Snapshot(snap)) if snap.results.len() == expected => Some(snap.results),
        _ => None,
    }
}

/// Level-batched multi-root incoming-edge BFS matching `default_query_incoming_tree` ordering
/// (`(created_at, src, kind)` per parent, `max_nodes` cap, `exclusion` pruning) via bounded
/// `StoreRead::Snapshot` chunks. Returns `None` on any backend/snapshot error or when the total
/// unique candidate node count exceeds `MAX_BATCHED_SUMMARY_NODES` so the caller falls back to
/// per-root `query_incoming_tree`.
fn collect_incoming_subtrees_batched(
    backend: &dyn StoreBackend,
    items: &[TaggedPageItem],
    batch: &SummaryBatchSpec<'_>,
    max_nodes: usize,
) -> Option<BatchedIncomingSubtrees> {
    let single_kind = (batch.kinds.len() == 1).then(|| batch.kinds[0].clone());
    let mut states: Vec<RootBfsState> = items
        .iter()
        .map(|it| {
            let mut visited = BTreeSet::new();
            visited.insert(it.node.id.clone());
            RootBfsState { visited, frontier: vec![it.node.id.clone()], desc: Vec::new() }
        })
        .collect();
    let mut edges_by_dst: HashMap<String, Vec<Edge>> = HashMap::new();
    let mut nodes: HashMap<String, Option<Node>> = HashMap::new();
    for it in items {
        if !it.node.deleted && is_seedable_node_id(&it.node.id) {
            nodes.insert(it.node.id.clone(), Some(it.node.clone()));
        }
    }

    let mut need_nodes = Vec::new();
    let mut seen_nodes = HashSet::new();
    loop {
        let mut need_dsts = Vec::new();
        let mut seen_dsts = HashSet::new();
        for st in &states {
            if st.frontier.is_empty() || st.desc.len() >= max_nodes {
                continue;
            }
            for id in &st.frontier {
                if !edges_by_dst.contains_key(id) && seen_dsts.insert(id.clone()) {
                    need_dsts.push(id.clone());
                }
            }
        }
        for chunk in need_dsts.chunks(MAX_SNAPSHOT_READS) {
            let reads = chunk
                .iter()
                .map(|id| StoreRead::Edges {
                    src: None,
                    dst: Some(format!("node:{id}")),
                    kind: single_kind.clone(),
                })
                .collect();
            let results = read_snapshot_chunk(backend, reads)?;
            for (id, res) in chunk.iter().zip(results) {
                let StoreReadResult::Edges(raw) = res else {
                    return None;
                };
                let mut filtered: Vec<Edge> = raw
                    .into_iter()
                    .filter(|e| {
                        let Some(dst_id) = e.dst.strip_prefix("node:") else {
                            return false;
                        };
                        !dst_id.is_empty()
                            && dst_id != e.src
                            && batch.kinds.iter().any(|k| k == e.kind.trim())
                    })
                    .collect();
                filtered.sort_by(|a, b| {
                    a.created_at
                        .cmp(&b.created_at)
                        .then_with(|| a.src.cmp(&b.src))
                        .then_with(|| a.kind.cmp(&b.kind))
                });
                edges_by_dst.insert(id.clone(), filtered);
            }
        }

        let mut per_root_cands: Vec<Vec<Edge>> = Vec::with_capacity(states.len());
        let mut any_cand = false;
        for st in &mut states {
            if st.frontier.is_empty() || st.desc.len() >= max_nodes {
                st.frontier.clear();
                per_root_cands.push(Vec::new());
                continue;
            }
            let mut cands = Vec::new();
            for parent in &st.frontier {
                if let Some(edges) = edges_by_dst.get(parent) {
                    for e in edges {
                        if st.visited.insert(e.src.clone()) {
                            cands.push(e.clone());
                        }
                    }
                }
            }
            any_cand |= !cands.is_empty();
            per_root_cands.push(cands);
        }
        if !any_cand {
            break;
        }
        // Fetch candidate nodes in bounded windows of each root's remaining `max_nodes` budget
        // so a root with huge fan-in and small `max_descendants` avoids hydrating excess nodes,
        // while still advancing past deleted or excluded candidates to match exact BFS parity.
        let mut cursors = vec![0usize; states.len()];
        let mut next_frontiers = vec![Vec::new(); states.len()];
        let mut refill_step = 0usize;
        loop {
            need_nodes.clear();
            seen_nodes.clear();
            for (idx, (st, cands)) in states.iter().zip(&per_root_cands).enumerate() {
                let rem = max_nodes.saturating_sub(st.desc.len());
                if rem == 0 || cursors[idx] >= cands.len() {
                    continue;
                }
                let win = if refill_step == 0 { rem } else { rem.max(MAX_SNAPSHOT_READS) };
                let end = cursors[idx].saturating_add(win).min(cands.len());
                for e in &cands[cursors[idx]..end] {
                    if !nodes.contains_key(&e.src) && seen_nodes.insert(e.src.clone()) {
                        need_nodes.push(e.src.clone());
                    }
                }
            }
            if nodes.len().saturating_add(need_nodes.len()) > MAX_BATCHED_SUMMARY_NODES {
                return None;
            }
            for chunk in need_nodes.chunks(MAX_SNAPSHOT_READS) {
                let reads = chunk.iter().map(|id| StoreRead::Node { id: id.clone() }).collect();
                let results = read_snapshot_chunk(backend, reads)?;
                for (id, res) in chunk.iter().zip(results) {
                    match res {
                        StoreReadResult::Node(n) => {
                            nodes.insert(id.clone(), n.filter(|node| !node.deleted));
                        }
                        _ => return None,
                    }
                }
            }
            let mut more = false;
            for (idx, (st, cands)) in states.iter_mut().zip(&per_root_cands).enumerate() {
                while cursors[idx] < cands.len() && st.desc.len() < max_nodes {
                    let e = &cands[cursors[idx]];
                    let Some(entry) = nodes.get(&e.src) else {
                        more = true;
                        break;
                    };
                    cursors[idx] += 1;
                    let Some(node) = entry else {
                        continue;
                    };
                    if batch.exclusion.excludes_node(node) {
                        continue;
                    }
                    next_frontiers[idx].push(node.id.clone());
                    st.desc.push(e.clone());
                }
            }
            if !more {
                break;
            }
            refill_step = refill_step.saturating_add(1);
        }
        for (st, next_frontier) in states.iter_mut().zip(next_frontiers) {
            st.frontier = next_frontier;
        }
    }

    Some(BatchedIncomingSubtrees {
        per_root: states.into_iter().map(|s| s.desc).collect(),
        nodes,
    })
}
