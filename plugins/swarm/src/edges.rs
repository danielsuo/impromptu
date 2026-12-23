//! Swarm domain edge ontology, dependency readiness, steering, supervisor-target authorization,
//! and watcher urgency/control event policy built on top of `impromptu_store`.

use crate::actors::{actor_cursor_get, canonical_actor_id, touch_actor_heartbeat};
use crate::conversation::{require_existing_node, EDGE_KIND_FORKED_FROM};
use impromptu_store::backend::{
    canonical_caller_principal, epoch_now_ms, next_node_id, validate_id, validate_non_empty,
};
use impromptu_store::{
    host_protected_writes_rules, is_authorized_self_target_caller, matches_urgent_kind,
    store_table, urgent_targets_principal, Caller, CommitError, CommitOp, Handle, Node,
    ProtectedWritesRules, Store, StoreError, StoreEvent, StoreRecord, StoreWatchFilter,
    StoreWatcherConfig, StoreWatcherHooks,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

// --- Domain event kinds ---

pub const EVENT_KIND_STEER: &str = "steer";
pub const EVENT_KIND_MESSAGE: &str = "message";
pub const EVENT_KIND_SHUTDOWN: &str = "shutdown";
pub const EVENT_TASK_UNBLOCKED: &str = "task.unblocked";

// --- Domain watcher urgency & control policy ---

pub const SWARM_URGENT_KINDS: &[&str] = &["cancel", "abort", "interrupt", "preempt", "stop"];
pub const SWARM_URGENT_FIELDS: &[&str] =
    &["urgent", "interrupt", "preempt", "cancel", "abort", "stop"];
pub const SWARM_CONTROL_KINDS: &[&str] = &[EVENT_KIND_SHUTDOWN];

pub fn is_urgent_event(ev: &StoreEvent) -> bool {
    let k = ev.kind.trim().to_ascii_lowercase();
    matches_urgent_kind(&k, SWARM_URGENT_KINDS.iter().copied())
        || SWARM_URGENT_FIELDS
            .iter()
            .any(|f| ev.payload[*f].as_bool() == Some(true))
}

pub fn is_urgent_event_for(ev: &StoreEvent, principal: &str) -> bool {
    is_urgent_event(ev) && urgent_targets_principal(ev, principal)
}

pub fn is_swarm_control_event(ev: &StoreEvent) -> bool {
    SWARM_CONTROL_KINDS
        .iter()
        .any(|k| ev.kind.eq_ignore_ascii_case(k))
}

/// Decorates a [`StoreWatchFilter`] with Swarm's default urgent and control (`shutdown`) policy
/// where the caller did not already specify explicit overrides.
pub fn with_swarm_watch_defaults(mut filter: StoreWatchFilter) -> StoreWatchFilter {
    if filter.urgent_kinds.is_none() {
        filter.urgent_kinds = Some(
            SWARM_URGENT_KINDS
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
        );
    }
    if filter.urgent_fields.is_none() {
        filter.urgent_fields = Some(
            SWARM_URGENT_FIELDS
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
        );
    }
    if filter.control_kinds.is_none() {
        filter.control_kinds = Some(
            SWARM_CONTROL_KINDS
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
        );
    }
    if !filter
        .exclude_target_prefixes
        .iter()
        .any(|p| p == "supervisor:")
    {
        filter
            .exclude_target_prefixes
            .push("supervisor:".to_string());
    }
    filter
}

store_table! {
    #[derive(Default, Serialize, Deserialize)]
    pub struct WatcherCursor {
        table: "watcher_cursors",
        pk: id,
        versioned: false,
        columns: {
            #[serde(default)] id: Text,
            #[serde(default)] last_seq: Int,
            #[serde(default)] updated_at: Int,
        },
        indexes: [],
    }
}

pub fn watcher_cursor_get(store: &Store, id: &str) -> Result<Option<u64>, String> {
    let aid = canonical_actor_id(id)?;
    store.ensure_table(&WatcherCursor::SCHEMA)?;
    let table_seq = store
        .table_get::<WatcherCursor>(aid.as_str())?
        .map(|r| r.last_seq.max(0) as u64);
    let legacy_seq = actor_cursor_get(store, id)?;
    Ok(match (table_seq, legacy_seq) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, b) => b,
    })
}

pub fn watcher_cursor_set(store: &Store, id: &str, seq: u64) -> Result<(), String> {
    let aid = canonical_actor_id(id)?;
    store.ensure_table(&WatcherCursor::SCHEMA)?;
    let row = WatcherCursor {
        id: aid.clone(),
        last_seq: i64::try_from(seq).unwrap_or(i64::MAX),
        updated_at: store.now_ms(),
    };
    store
        .table_put(&Caller::raw(aid), &row, None, true)
        .map(|_| ())
}

/// Swarm actor-lifecycle hooks injected into [`StoreWatcherConfig::hooks`] (persists per-actor
/// watch cursor silently in `watcher_cursors`, heartbeat touch, and `offline` tag on shutdown).
#[derive(Debug, Default)]
pub struct SwarmWatcherHooks;

impl StoreWatcherHooks for SwarmWatcherHooks {
    fn cursor_get(&self, store: &Store, principal: &str) -> Result<Option<u64>, String> {
        watcher_cursor_get(store, principal)
    }
    fn cursor_set(&self, store: &Store, principal: &str, seq: u64) -> Result<(), String> {
        watcher_cursor_set(store, principal, seq)
    }
    fn on_heartbeat(&self, store: &Store, principal: &str, _interval_ms: i64) {
        touch_actor_heartbeat(store, principal);
    }
}

pub fn swarm_watcher_hooks() -> Arc<dyn StoreWatcherHooks> {
    Arc::new(SwarmWatcherHooks)
}

/// Decorates a [`StoreWatcherConfig`] with Swarm's urgent/control/supervisor filter defaults and
/// [`SwarmWatcherHooks`] (unless custom hooks are already attached).
pub fn with_swarm_watcher_defaults(mut cfg: StoreWatcherConfig) -> StoreWatcherConfig {
    cfg.filter = with_swarm_watch_defaults(cfg.filter);
    if cfg.hooks.is_none() {
        cfg.hooks = Some(swarm_watcher_hooks());
    }
    cfg
}

/// Registers Swarm's pub/sub-isolated provenance and lock edge kinds (`forked_from`, `claims`,
/// `derived_from`), marks `waiting:` mutable on the local `protected_writes` hook so targeted
/// agents and terminal auto-clear hooks can resolve privileged waits, and ensures Swarm's typed
/// reaction tables exist on writable stores.
pub fn configure_swarm_store(store: &Store) {
    store.isolate_edge_kind(EDGE_KIND_FORKED_FROM);
    store.isolate_edge_kind(EDGE_KIND_CLAIMS);
    store.isolate_edge_kind(EDGE_KIND_DERIVED_FROM);
    store.isolate_edge_kind(crate::waiting::EDGE_KIND_AWAITS);
    let _ = store.register_graph_schemas(crate::waiting::register_waiting_graph_schemas);
    let mut pw = store.protected_writes().clone();
    let mut changed = false;
    for raw_prefix in [crate::waiting::WAITING_TAG_PREFIX, crate::waiting::ATTENTION_TAG_PREFIX] {
        let prefix = raw_prefix.to_string();
        if !pw.mutable_tag_prefixes.contains(&prefix) {
            pw.mutable_tag_prefixes.push(prefix.clone());
            changed = true;
        }
        if !pw.store_mutable_tag_prefixes.contains(&prefix) {
            pw.store_mutable_tag_prefixes.push(prefix);
            changed = true;
        }
    }
    if changed {
        let _ = store.mutate_hook_context(|ctx| {
            let is_pw = |f: &impromptu_core::Func| {
                f.name == impromptu_store::PROTECTED_WRITES_PLUGIN
                    || f.meta.get("plugin").and_then(Value::as_str)
                        == Some(impromptu_store::PROTECTED_WRITES_PLUGIN)
            };
            if ctx.funcs.iter().any(is_pw) {
                let mut tmp = impromptu_core::Context::new();
                tmp.install(&pw)?;
                ctx.funcs.retain(|f| !is_pw(f));
                for f in tmp.funcs {
                    ctx.func(f);
                }
            }
            Ok(())
        });
    }
    let _ = crate::schema::register_swarm_schemas_on_store(store);
    let _ = crate::reactions::ensure_reaction_tables(store);
    let _ = crate::read_markers::ensure_read_marker_table(store);
}

// --- Domain node & edge ontology ---

pub const NOTE_TAG: &str = "note";
pub const STATUS_TODO: &str = "status:todo";
pub const STATUS_DONE: &str = "status:done";

pub const EDGE_KIND_ABOUT: &str = "about";
pub const EDGE_KIND_LEADS: &str = "leads";
pub const EDGE_KIND_DEPENDS_ON: &str = "depends_on";
pub const EDGE_KIND_BLOCKS: &str = "blocks";
pub const EDGE_KIND_WORKING_ON: &str = "working_on";
pub const EDGE_KIND_ASSIGNED_TO: &str = "assigned_to";
pub const EDGE_KIND_REVIEW_BY: &str = "review_by";
pub const EDGE_KIND_APPROVES: &str = "approves";
pub const EDGE_KIND_REQUESTS_CHANGES: &str = "requests_changes";
pub const EDGE_KIND_CLAIMS: &str = "claims";
pub const EDGE_KIND_PROPOSES: &str = "proposes";
pub const EDGE_KIND_DISMISSES: &str = "dismisses";
pub const EDGE_KIND_SUBSCRIBES: &str = "subscribes";
pub const EDGE_KIND_CHILD_OF: &str = "child_of";
pub const EDGE_KIND_SUBTASK_OF: &str = "subtask_of";
pub const EDGE_KIND_STEP_OF: &str = "step_of";
pub const EDGE_KIND_RELATES_TO: &str = "relates_to";
pub const EDGE_KIND_REPLIES_TO: &str = "replies_to";
pub const EDGE_KIND_SUPERSEDED_BY: &str = "superseded_by";
pub const EDGE_KIND_DERIVED_FROM: &str = "derived_from";

pub const ACTOR_SUBJECT_EDGE_KINDS: &[&str] = &[
    EDGE_KIND_APPROVES,
    EDGE_KIND_REQUESTS_CHANGES,
    EDGE_KIND_CLAIMS,
    EDGE_KIND_WORKING_ON,
    EDGE_KIND_PROPOSES,
    EDGE_KIND_DISMISSES,
    EDGE_KIND_SUBSCRIBES,
];

pub fn is_dependency_edge_kind(kind: &str) -> bool {
    matches!(kind.trim(), EDGE_KIND_DEPENDS_ON | EDGE_KIND_BLOCKS)
}

pub fn is_actor_subject_edge_kind(kind: &str) -> bool {
    ACTOR_SUBJECT_EDGE_KINDS.contains(&kind.trim())
}

/// Swarm-domain [`ProtectedWritesRules`] extension (actor-subject edge kinds + `supervisor:` target).
pub fn swarm_protected_writes_rules() -> ProtectedWritesRules {
    let host = host_protected_writes_rules();
    ProtectedWritesRules {
        protected_node_tags: [
            "status:suspended".to_string(),
            workflow::TAG_PLUGIN_CHANNEL.to_string(),
            workflow::TAG_USER_CHANNEL.to_string(),
        ]
        .into_iter()
        .collect(),
        protected_node_id_prefixes: vec![format!("channel:{}", workflow::PLUGIN_CHANNEL_PREFIX)],
        human_only_tables: [crate::reactions::TABLE_REACTION_CATALOG.to_string()]
            .into_iter()
            .collect(),
        self_pk_tables: ["watcher_cursors".to_string()].into_iter().collect(),
        caller_subject_edge_kinds: ACTOR_SUBJECT_EDGE_KINDS
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
        mutable_tag_prefixes: {
            let mut p = host.mutable_tag_prefixes;
            for raw_prefix in
                [crate::waiting::WAITING_TAG_PREFIX, crate::waiting::ATTENTION_TAG_PREFIX]
            {
                let prefix = raw_prefix.to_string();
                if !p.contains(&prefix) {
                    p.push(prefix);
                }
            }
            p
        },
        store_mutable_tag_prefixes: {
            let mut p = host.store_mutable_tag_prefixes;
            for raw_prefix in
                [crate::waiting::WAITING_TAG_PREFIX, crate::waiting::ATTENTION_TAG_PREFIX]
            {
                let prefix = raw_prefix.to_string();
                if !p.contains(&prefix) {
                    p.push(prefix);
                }
            }
            p
        },
        self_target_event_prefixes: vec!["supervisor:".to_string()],
        ..Default::default()
    }
}

/// Authorizes `EmitEvent` targeting `supervisor:<target>`: only `human:*`, `store`, or the exact
/// supervised `agent:<target>` principal itself may emit.
pub fn is_authorized_supervisor_caller(caller: &str, target: &str) -> bool {
    let Some(sup_target) = target.trim().strip_prefix("supervisor:") else {
        return false;
    };
    is_authorized_self_target_caller(caller, sup_target)
}

// --- Non-post / actor staleness conventions ---

pub const DEFAULT_STALE_AFTER_SECS: u64 = 120;

pub const NON_POST_NODE_TAGS: &[&str] = &[
    "actor",
    "agent",
    "blob_ref",
    "human",
    "model",
    "window",
    "health",
    "roadmap",
    "project",
    "tool",
    "state",
    "lock",
    crate::activity::TAG_SWARM_WAKE,
];

pub fn is_non_post_node(node: &Node) -> bool {
    node.tags
        .iter()
        .any(|t| NON_POST_NODE_TAGS.contains(&t.as_str()))
}

pub fn is_non_post_tag(tag: &str) -> bool {
    NON_POST_NODE_TAGS.contains(&tag.trim())
}

// --- Dependency DAG helpers & node readiness ---

/// Returns `(dependent, prerequisite)` for a `depends_on` or `blocks` node-to-node edge.
pub fn dependency_pair(src: &str, dst: &str, kind: &str) -> Option<(String, String)> {
    let src_id = src.trim();
    let dst_id = dst.trim().strip_prefix("node:")?.trim();
    if src_id.is_empty() || dst_id.is_empty() {
        return None;
    }
    match kind.trim() {
        EDGE_KIND_DEPENDS_ON => Some((src_id.to_string(), dst_id.to_string())),
        EDGE_KIND_BLOCKS => Some((dst_id.to_string(), src_id.to_string())),
        _ => None,
    }
}

pub fn detect_dependency_cycle(
    dependent: &str,
    prerequisite: &str,
    prereqs_of: impl Fn(&str) -> Result<Vec<String>, CommitError>,
) -> Result<(), CommitError> {
    if dependent == prerequisite {
        return Err(CommitError::Validation(format!(
            "dependency cycle detected: {dependent} -> {dependent}"
        )));
    }
    let mut stack = vec![(
        prerequisite.to_string(),
        vec![dependent.to_string(), prerequisite.to_string()],
    )];
    let mut visited = HashSet::new();
    visited.insert(prerequisite.to_string());
    while let Some((cur, path)) = stack.pop() {
        for next in prereqs_of(&cur)? {
            if next == dependent {
                let mut cyc = path;
                cyc.push(dependent.to_string());
                return Err(CommitError::Validation(format!(
                    "dependency cycle detected: {}",
                    cyc.join(" -> ")
                )));
            }
            if visited.insert(next.clone()) {
                let mut next_path = path.clone();
                next_path.push(next.clone());
                stack.push((next, next_path));
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BlockingDepState {
    Missing,
    Unresolved,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BlockingDep {
    pub node_id: String,
    pub via_edge: String,
    pub state: BlockingDepState,
    pub node: Option<Node>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NodeReadiness {
    pub node_id: String,
    pub ready: bool,
    pub blocking: Vec<BlockingDep>,
}

pub fn is_node_resolved_default(node: &Node) -> bool {
    if node.deleted {
        return true;
    }
    if node.body.get("resolved").and_then(Value::as_bool) == Some(true) {
        return true;
    }
    let is_terminal = |s: &str| {
        matches!(
            s.trim().to_ascii_lowercase().as_str(),
            "done" | "closed" | "resolved" | "completed" | "shipped" | "cancelled" | "archived"
        )
    };
    if node.tag_value("status:").is_some_and(is_terminal) {
        return true;
    }
    if node.has_tag("done")
        || node.has_tag("closed")
        || node.has_tag("resolved")
        || node.has_tag("archived")
    {
        return true;
    }
    node.body
        .get("status")
        .and_then(Value::as_str)
        .is_some_and(is_terminal)
}

pub fn dependency_edges_for(store: &Store, node_id: &str) -> Result<Vec<(String, String)>, String> {
    let id = validate_id("node id", node_id)?;
    let mut prereqs = Vec::new();
    let mut seen = BTreeSet::new();
    for e in store.edge_list_kind(Some(id), None, Some(EDGE_KIND_DEPENDS_ON))? {
        if let Some(pid) = e.dst.strip_prefix("node:") {
            let key = (pid.to_string(), EDGE_KIND_DEPENDS_ON.to_string());
            if seen.insert(key.clone()) {
                prereqs.push(key);
            }
        }
    }
    let target = Handle::Node(id.to_string()).as_str();
    for e in store.edge_list_kind(None, Some(&target), Some(EDGE_KIND_BLOCKS))? {
        let key = (e.src, EDGE_KIND_BLOCKS.to_string());
        if seen.insert(key.clone()) {
            prereqs.push(key);
        }
    }
    Ok(prereqs)
}

pub fn dependent_edges_for(store: &Store, node_id: &str) -> Result<Vec<(String, String)>, String> {
    let id = validate_id("node id", node_id)?;
    let mut dependents = Vec::new();
    let mut seen = BTreeSet::new();
    let target = Handle::Node(id.to_string()).as_str();
    for e in store.edge_list_kind(None, Some(&target), Some(EDGE_KIND_DEPENDS_ON))? {
        let key = (e.src, EDGE_KIND_DEPENDS_ON.to_string());
        if seen.insert(key.clone()) {
            dependents.push(key);
        }
    }
    for e in store.edge_list_kind(Some(id), None, Some(EDGE_KIND_BLOCKS))? {
        if let Some(did) = e.dst.strip_prefix("node:") {
            let key = (did.to_string(), EDGE_KIND_BLOCKS.to_string());
            if seen.insert(key.clone()) {
                dependents.push(key);
            }
        }
    }
    Ok(dependents)
}

pub fn blocking_deps_with(
    store: &Store,
    node_id: &str,
    is_resolved: impl Fn(&Node) -> bool,
) -> Result<Vec<BlockingDep>, String> {
    let mut out = Vec::new();
    for (pid, via_edge) in dependency_edges_for(store, node_id)? {
        match store.node_get(&pid)? {
            None => out.push(BlockingDep {
                node_id: pid,
                via_edge,
                state: BlockingDepState::Missing,
                node: None,
            }),
            Some(n) if !is_resolved(&n) => out.push(BlockingDep {
                node_id: pid,
                via_edge,
                state: BlockingDepState::Unresolved,
                node: Some(n),
            }),
            Some(_) => {}
        }
    }
    Ok(out)
}

pub fn blocking_deps(store: &Store, node_id: &str) -> Result<Vec<BlockingDep>, String> {
    blocking_deps_with(store, node_id, is_node_resolved_default)
}

pub fn node_readiness(store: &Store, node_id: &str) -> Result<NodeReadiness, String> {
    let id = validate_id("node id", node_id)?.to_string();
    let is_task = store
        .node_get(&id)
        .map_err(|e| e.to_string())?
        .is_some_and(|n| !n.deleted && n.has_tag(TAG_TASK));
    if !is_task {
        let blocking = blocking_deps(store, &id)?;
        return Ok(NodeReadiness {
            node_id: id,
            ready: blocking.is_empty(),
            blocking,
        });
    }
    // Own + ancestor (`subtask_of`, up to 16 hops) `depends_on` prerequisites plus `blocks`.
    let mut prereq_ids: Vec<String> = Vec::new();
    let mut seen_prereq: HashSet<String> = HashSet::new();
    let mut cur = id.clone();
    let mut anc_seen: HashSet<String> = HashSet::from([cur.clone()]);
    for hop in 0..=16 {
        for e in store
            .edge_list_kind(Some(&cur), None, Some(EDGE_KIND_DEPENDS_ON))
            .map_err(|e| e.to_string())?
        {
            if let Some(rid) = e.dst.strip_prefix("node:").map(str::trim).filter(|s| !s.is_empty()) {
                if seen_prereq.insert(rid.to_string()) {
                    prereq_ids.push(rid.to_string());
                }
            }
        }
        if hop == 16 {
            break;
        }
        let Some(next_anc) = store
            .edge_list_kind(Some(&cur), None, Some(crate::goal_sync_tasks::EDGE_KIND_SUBTASK_OF))
            .map_err(|e| e.to_string())?
            .into_iter()
            .find_map(|e| e.dst.strip_prefix("node:").map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
        else {
            break;
        };
        if !anc_seen.insert(next_anc.clone()) {
            break;
        }
        cur = next_anc;
    }
    let mut blocking: Vec<BlockingDep> = Vec::new();
    for rid in prereq_ids {
        match store.node_get(&rid).map_err(|e| e.to_string())? {
            Some(rn) if !rn.deleted => {
                if !is_node_resolved_default(&rn) {
                    blocking.push(BlockingDep {
                        node_id: rid,
                        via_edge: EDGE_KIND_DEPENDS_ON.to_string(),
                        state: BlockingDepState::Unresolved,
                        node: Some(rn),
                    });
                }
            }
            maybe => {
                blocking.push(BlockingDep {
                    node_id: rid,
                    via_edge: EDGE_KIND_DEPENDS_ON.to_string(),
                    state: BlockingDepState::Missing,
                    node: maybe,
                });
            }
        }
    }
    let mut seen_ids: HashSet<String> = blocking.iter().map(|b| b.node_id.clone()).collect();
    for b in blocking_deps(store, &id)? {
        if b.via_edge == EDGE_KIND_BLOCKS && seen_ids.insert(b.node_id.clone()) {
            blocking.push(b);
        }
    }
    Ok(NodeReadiness {
        node_id: id,
        ready: blocking.is_empty(),
        blocking,
    })
}

pub fn is_node_ready(store: &Store, node_id: &str) -> Result<bool, String> {
    Ok(node_readiness(store, node_id)?.ready)
}

// --- Steer helper ---

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SteerReq {
    pub target: String,
    pub message: String,
    #[serde(default, alias = "task_id")]
    pub node_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SteerOutcome {
    pub note: Node,
    pub event: StoreEvent,
}

pub fn steer_in_store(s: &Store, c: &Caller, req: SteerReq) -> Result<SteerOutcome, StoreError> {
    let tgt = validate_non_empty("target", &req.target)
        .map_err(StoreError::BadRequest)?
        .to_string();
    let msg = validate_non_empty("message", &req.message)
        .map_err(StoreError::BadRequest)?
        .to_string();
    let nid = require_existing_node(s, "node_id", "node", req.node_id.as_deref())?;
    let act = canonical_caller_principal(&c.principal).map_err(StoreError::BadRequest)?;
    let (k, n2) = (EVENT_KIND_STEER, next_node_id(epoch_now_ms()));
    let mut pl = json!({ "kind": k, "target": tgt, "message": msg, "node_id": nid });
    let mut ops = vec![CommitOp::PutNode {
        id: Some(n2.clone()),
        tags: vec![NOTE_TAG.into()],
        owner: act.clone(),
        body: json!({ "target": tgt, "message": msg, "node_id": nid }),
    }];
    if let Some(ref id) = nid {
        ops.push(CommitOp::PutEdge {
            actor: act.clone(),
            src: n2.clone(),
            dst: Handle::Node(id.clone()),
            kind: Some(EDGE_KIND_ABOUT.into()),
        });
    }
    pl["note_id"] = json!(n2);
    ops.push(CommitOp::EmitEvent {
        kind: k.into(),
        actor: act.clone(),
        target: tgt,
        payload: pl,
    });
    let caller = Caller::raw(act);
    let res = s
        .commit_as(&caller, &[], &ops)
        .map_err(|e| StoreError::Internal(e.to_string()))?;
    Ok(SteerOutcome {
        note: res
            .nodes
            .into_iter()
            .next()
            .ok_or_else(|| StoreError::Internal("no note".into()))?,
        event: res
            .events
            .into_iter()
            .last()
            .ok_or_else(|| StoreError::Internal("no event".into()))?,
    })
}

#[path = "workflow.rs"]
pub(crate) mod workflow;
pub use self::workflow::*;
