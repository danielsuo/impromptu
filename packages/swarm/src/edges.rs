//! Swarm domain edge ontology, dependency readiness, steering, supervisor-target authorization,
//! and watcher urgency/control event policy built on top of `impromptu_store`.

use crate::store_host::StoreError;
use crate::actors::{actor_cursor_get, canonical_actor_id, touch_actor_heartbeat};
use crate::conversation::{
    require_existing_node, DIFF_COMMENT_TAG, DIFF_REVIEW_TAG, EDGE_KIND_FORKED_FROM,
};
use impromptu_core::state::{
    canonical_caller_principal, epoch_now_ms, is_store_principal, next_node_id, validate_id,
    validate_non_empty, ActorHandleKind, Caller, CommitOp, EdgeKind, EdgeSchema, Handle, Node,
    StoreEvent, StoreRecord, TypedEdge,
};
use impromptu_core::store_table;
use crate::store_config::{SwarmWatcherConfig, SwarmWatcherHooks as SwarmWatcherHooksTrait};
use crate::store_host::{SwarmHookTarget, SwarmHookRegistrar};
use impromptu_core::state::{
    actor_has_fork_marker, can_act_in_owner_namespace, controller_of_backend,
    effective_controller_backend, host_protected_writes_rules, immediate_parent_agents,
    is_authorized_self_target_caller, matches_urgent_kind, resolve_store_members_caller_auth,
    store_members_is_populated,
    parse_owned_agent_id, urgent_targets_principal, validate_member_id, validate_team_agent_id,
    ProtectedWritesRules, StoreBackend, StoreBackendExt, StoreWatchFilter,
    MAX_OWNED_AGENT_LOCAL_LEN, OWNER_HANDLE_DELIM,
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
    for pfx in ["supervisor:", crate::actor_bridge::PRE_PROMOTE_TARGET_PREFIX] {
        if !filter.exclude_target_prefixes.iter().any(|p| p == pfx) {
            filter.exclude_target_prefixes.push(pfx.to_string());
        }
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

pub fn watcher_cursor_get(store: &dyn StoreBackend, id: &str) -> Result<Option<u64>, String> {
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

pub fn watcher_cursor_set(store: &dyn StoreBackend, id: &str, seq: u64) -> Result<(), String> {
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

/// Swarm actor-lifecycle hooks injected into [`SwarmWatcherConfig::hooks`] (persists per-actor
/// watch cursor silently in `watcher_cursors` and touches heartbeat).
#[derive(Debug, Default)]
pub struct SwarmWatcherHooks;

impl SwarmWatcherHooksTrait for SwarmWatcherHooks {
    fn cursor_get(&self, store: &dyn StoreBackend, principal: &str) -> Result<Option<u64>, String> {
        watcher_cursor_get(store, principal)
    }
    fn cursor_set(&self, store: &dyn StoreBackend, principal: &str, seq: u64) -> Result<(), String> {
        watcher_cursor_set(store, principal, seq)
    }
    fn on_heartbeat(&self, store: &dyn StoreBackend, principal: &str, _interval_ms: i64) {
        touch_actor_heartbeat(store, principal);
    }
}

pub fn swarm_watcher_hooks() -> Arc<dyn SwarmWatcherHooksTrait> {
    Arc::new(SwarmWatcherHooks)
}

/// Decorates a [`SwarmWatcherConfig`] with Swarm's urgent/control/supervisor filter defaults and
/// [`SwarmWatcherHooks`] (unless custom hooks are already attached).
pub fn with_swarm_watcher_defaults(mut cfg: SwarmWatcherConfig) -> SwarmWatcherConfig {
    cfg.filter = with_swarm_watch_defaults(cfg.filter);
    if cfg.hooks.is_none() {
        cfg.hooks = Some(swarm_watcher_hooks());
    }
    cfg
}

/// Canonical Swarm/Diff tag prefixes placed in both `mutable_tag_prefixes` and
/// `store_mutable_tag_prefixes` by [`swarm_protected_writes_rules`] and [`configure_swarm_store`].
pub const SWARM_MUTABLE_TAG_PREFIXES: &[&str] = &[
    crate::waiting::WAITING_TAG_PREFIX,
    crate::waiting::ATTENTION_TAG_PREFIX,
    "diff:",
    "change:",
];

fn push_unique_prefixes(dst: &mut Vec<String>, prefixes: &[&str]) {
    for raw_prefix in prefixes {
        if !dst.iter().any(|p| p == raw_prefix) {
            dst.push((*raw_prefix).to_string());
        }
    }
}

/// Applies [`SWARM_MUTABLE_TAG_PREFIXES`] onto an authoritative hooked store's live
/// `ProtectedWrites` policy without running DDL. Explicitly returns `Ok(false)` when
/// `!hooks.has_hooks()` (unhooked/remote stores) and propagates any error on hooked stores.
pub fn apply_swarm_mutable_tag_prefixes(hooks: &dyn SwarmHookRegistrar) -> Result<bool, String> {
    if !hooks.has_hooks() {
        return Ok(false);
    }
    hooks.add_mutable_tag_prefixes(SWARM_MUTABLE_TAG_PREFIXES, SWARM_MUTABLE_TAG_PREFIXES)
}

/// Installs Swarm's pub/sub-isolated edge kinds and reaction/read-marker tables on any
/// [`StoreBackend`] (without touching commit hooks or `ProtectedWrites`).
pub fn configure_swarm_backend(store: &dyn StoreBackend) {
    store.isolate_edge_kind(EDGE_KIND_FORKED_FROM);
    store.isolate_edge_kind(EDGE_KIND_CLAIMS);
    store.isolate_edge_kind(EDGE_KIND_DERIVED_FROM);
    store.isolate_edge_kind(crate::waiting::EDGE_KIND_AWAITS);
    let _ = crate::reactions::ensure_reaction_tables(store);
    let _ = crate::read_markers::ensure_read_marker_table(store);
}

/// Registers Swarm's waiting + domain graph schemas and [`SWARM_MUTABLE_TAG_PREFIXES`] onto `hooks`
/// when hooked (no-op when `!hooks.has_hooks()`).
pub fn configure_swarm_hooks(hooks: &dyn SwarmHookRegistrar) {
    if !hooks.has_hooks() {
        return;
    }
    let mut once = Some(crate::waiting::register_waiting_graph_schemas);
    if let Err(err) = hooks.register_graph_schemas(&mut |reg| match once.take() {
        Some(f) => f(reg),
        None => Ok(()),
    }) {
        eprintln!("[swarm] configure_swarm_store: register_waiting_graph_schemas failed: {err}");
    }
    if let Err(err) = apply_swarm_mutable_tag_prefixes(hooks) {
        eprintln!("[swarm] configure_swarm_store: update_protected_writes failed: {err}");
    }
    if let Err(err) = crate::schema::register_swarm_schemas_on_store(hooks) {
        eprintln!("[swarm] configure_swarm_store: register_swarm_schemas_on_store failed: {err}");
    }
}

/// Registers Swarm's pub/sub-isolated provenance and lock edge kinds (`forked_from`, `claims`,
/// `derived_from`, `awaits`), marks [`SWARM_MUTABLE_TAG_PREFIXES`] mutable on the local
/// `protected_writes` hook (when hooked) alongside waiting + swarm graph schemas, and ensures
/// Swarm's typed reaction/read-marker tables exist on writable stores.
pub fn configure_swarm_store<S: SwarmHookTarget>(store: &S) {
    store.store_backend().isolate_edge_kind(EDGE_KIND_FORKED_FROM);
    store.store_backend().isolate_edge_kind(EDGE_KIND_CLAIMS);
    store.store_backend().isolate_edge_kind(EDGE_KIND_DERIVED_FROM);
    store.store_backend().isolate_edge_kind(crate::waiting::EDGE_KIND_AWAITS);
    configure_swarm_hooks(store);
    let _ = crate::reactions::ensure_reaction_tables(store.store_backend());
    let _ = crate::read_markers::ensure_read_marker_table(store.store_backend());
}

// --- Domain node & edge ontology ---

pub const NOTE_TAG: &str = "note";
/// Legacy `goal` container tag kept for read compatibility with pre-migration `store.db` rows
/// (explicit parent tasks with `subtask_of` edges in `packages/tasks` are the canonical model).
pub const TAG_GOAL: &str = "goal";
pub const STATUS_TODO: &str = "status:todo";
pub const STATUS_DONE: &str = "status:done";
/// Explicit namespaced tag gating a dependent task (and its `subtask_of` descendants) on full
/// live-promoted `status:done` prerequisites instead of `status:approved` + `submitted_change`.
pub const TAG_REQUIRES_PROMOTED: &str = "requires:promoted";

pub const EDGE_KIND_ABOUT: &str = "about";
pub const EDGE_KIND_CITES: &str = "cites";
pub const EDGE_KIND_MENTIONS: &str = "mentions";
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
pub const EDGE_KIND_INBOX_FOR: &str = "inbox_for";
pub const EDGE_KIND_RESOLVES: &str = "resolves";
/// Immutable single-source
pub use impromptu_core::state::EDGE_KIND_OWNED_BY;

/// Immutable single-source user-owned agent ownership edge:
/// `agent:<owner>--<name> --owned_by--> human:<owner>` (`specs/multi-user.md` §3.2).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OwnedByEdge;

impl TypedEdge for OwnedByEdge {
    const KIND: &'static str = EDGE_KIND_OWNED_BY;

    fn schema() -> EdgeSchema {
        EdgeSchema::new(
            EdgeKind::parse(Self::KIND).expect("canonical owned_by EdgeKind"),
            std::iter::empty(),
            std::iter::empty(),
        )
        .with_from_actors([ActorHandleKind::Agent])
        .with_to_actors([ActorHandleKind::Human])
    }
}

/// Validates multi-user handle grammar, bare-ID uniqueness, namespace binding, and 1-hop parent
/// ownership inheritance for an actor write, appending an atomic direct `owned_by` `PutEdge` when
/// registering (or repairing an un-edged) `agent:<owner>--<name>`.
pub(crate) fn prepare_actor_ownership_ops(
    store: &dyn StoreBackend,
    caller_principal: &str,
    actor_id: &str,
    existing: Option<&Node>,
    tags: &[String],
    meta: Option<&Value>,
    ops: &mut Vec<CommitOp>,
) -> Result<(), String> {
    if let Some(bare) = actor_id.strip_prefix("human:") {
        if bare.contains(OWNER_HANDLE_DELIM) {
            return Err(format!(
                "invalid human principal '{actor_id}': '{OWNER_HANDLE_DELIM}' is reserved for user-owned agent handles"
            ));
        }
        if existing.is_none() && store_members_is_populated(store)? {
            let rostered_default_owner = actor_id == impromptu_core::state::DEFAULT_HUMAN_PRINCIPAL
                && resolve_store_members_caller_auth(store, actor_id)?.is_some_and(|a| {
                    a.provenance.is_some_and(|p| {
                        p != impromptu_core::state::CommitProvenance::UntrustedData
                    })
                });
            if !rostered_default_owner {
                validate_member_id(bare)?;
            }
            if store.node_get(&format!("agent:{bare}"))?.is_some_and(|n| !n.deleted) {
                return Err(format!(
                    "human principal '{actor_id}' collides with existing team agent 'agent:{bare}'"
                ));
            }
        }
        return Ok(());
    }
    let Some(bare) = actor_id.strip_prefix("agent:") else {
        return Ok(());
    };
    let is_fork = actor_has_fork_marker(tags, meta)
        || existing.is_some_and(|n| actor_has_fork_marker(&n.tags, n.body.get("meta")));
    let mut expected_ctrl: Option<String> = None;
    if bare.contains(OWNER_HANDLE_DELIM) {
        let (owner, _) = parse_owned_agent_id(bare, is_fork)?;
        if !is_store_principal(caller_principal)
            && !can_act_in_owner_namespace(caller_principal, owner)
        {
            return Err(format!(
                "permission denied: caller '{caller_principal}' cannot register or modify '{actor_id}' (requires 'human:{owner}' or delegated 'agent:{owner}--*')"
            ));
        }
        let target = format!("human:{owner}");
        match controller_of_backend(store, actor_id)? {
            Some(prev) if prev != target => {
                return Err(format!(
                    "permission denied: edge '{EDGE_KIND_OWNED_BY}' on '{actor_id}' is immutable and cannot be repointed from '{prev}' to '{target}'"
                ));
            }
            Some(_) => {}
            None => ops.push(CommitOp::PutEdge {
                actor: caller_principal.to_string(),
                src: actor_id.to_string(),
                dst: Handle::Human(owner.to_string()),
                kind: Some(EDGE_KIND_OWNED_BY.to_string()),
            }),
        }
        expected_ctrl = Some(target);
    } else if existing.is_none() && store_members_is_populated(store)? {
        validate_team_agent_id(bare, is_fork)?;
        if store.node_get(&format!("human:{bare}"))?.is_some_and(|n| !n.deleted) {
            return Err(format!(
                "team agent '{actor_id}' collides with existing human 'human:{bare}'"
            ));
        }
    }
    for parent in immediate_parent_agents(tags, meta) {
        if let Some(parent_ctrl) = effective_controller_backend(store, &parent)? {
            if expected_ctrl.as_deref() != Some(parent_ctrl.as_str()) {
                return Err(format!(
                    "permission denied: child agent '{actor_id}' of '{parent}' must reside in '{parent_ctrl}' namespace and carry direct '{EDGE_KIND_OWNED_BY}' edge to '{parent_ctrl}'"
                ));
            }
        }
    }
    Ok(())
}

/// Verifies bidirectional ownership binding for an `ActorBridge` spawn:
/// 1. Any child of a user-owned agent must stay in that parent's `<owner>--*` namespace.
/// 2. Any `agent:<owner>--*` child may only be spawned by `"store"` or a parent (`human:<owner>` or
///    `agent:<owner>--*`) whose `effective_controller_in_store` equals `Some("human:<owner>")`.
pub(crate) fn validate_spawn_child_ownership(
    store: &dyn StoreBackend,
    parent: &str,
    child_principal: &str,
    is_fork: bool,
) -> Result<(), String> {
    let parent_trimmed = parent.trim();
    let child_bare = crate::actors::strip_agent_prefix(child_principal).trim();
    if is_store_principal(parent_trimmed) {
        if child_bare.contains(OWNER_HANDLE_DELIM) {
            parse_owned_agent_id(child_bare, is_fork)?;
        }
        return Ok(());
    }
    let parent_id = canonical_actor_id(parent_trimmed).map_err(|e| {
        format!(
            "permission denied: invalid spawn parent '{parent}' for child 'agent:{child_bare}': {e}"
        )
    })?;
    if child_bare.contains(OWNER_HANDLE_DELIM) {
        let (owner, _) = parse_owned_agent_id(child_bare, is_fork).map_err(|e| {
            format!(
                "permission denied: invalid user-owned child 'agent:{child_bare}' spawned by '{parent_id}': {e}"
            )
        })?;
        let expected = format!("human:{owner}");
        let parent_ctrl = effective_controller_backend(store, &parent_id)?;
        if parent_ctrl.as_deref() != Some(expected.as_str()) {
            return Err(format!(
                "permission denied: parent '{parent_id}' cannot spawn user-owned child 'agent:{child_bare}' outside '{expected}' namespace"
            ));
        }
        return Ok(());
    }
    if parent_id.starts_with("agent:") {
        if let Some(parent_ctrl) = effective_controller_backend(store, &parent_id)? {
            return Err(format!(
                "permission denied: child agent 'agent:{child_bare}' of '{parent_id}' must inherit '{parent_ctrl}' namespace"
            ));
        }
    }
    Ok(())
}

fn sanitize_fork_segment(raw: &str, max_len: usize, fallback: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(max_len));
    let mut prev_dash = false;
    for c in raw.chars() {
        if out.len() >= max_len {
            break;
        }
        let ch = if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '-' };
        if ch == '-' && prev_dash {
            continue;
        }
        prev_dash = ch == '-';
        out.push(ch);
    }
    let trimmed = out.trim_matches(['-', '_', '.']);
    if trimmed.is_empty() {
        fallback.chars().take(max_len.max(1)).collect()
    } else {
        trimmed.to_string()
    }
}

/// Formats a fork principal `<base>-f-<hex>` within `max_len`, preserving `<owner>--` intact and
/// never introducing a duplicate `--` delimiter (even across repeated grandchild forks).
pub(crate) fn format_fork_principal(bare_trunk: &str, counter: u64, max_len: usize) -> String {
    let suffix = format!("-f-{counter:x}");
    let clean = bare_trunk.trim();
    if let Some((owner, local)) = clean.split_once(OWNER_HANDLE_DELIM) {
        let prefix_len = owner.len() + OWNER_HANDLE_DELIM.len();
        if validate_member_id(owner).is_ok() && prefix_len + 1 + suffix.len() <= max_len {
            let max_local = max_len - prefix_len - suffix.len();
            let stem = sanitize_fork_segment(local, max_local, "f");
            return format!("{owner}{OWNER_HANDLE_DELIM}{stem}{suffix}");
        }
    }
    let max_base = max_len.saturating_sub(suffix.len()).max(1);
    let base = sanitize_fork_segment(clean, max_base, "trunk");
    format!("{base}{suffix}")
}

/// Sanitizes a role prefix into a lowercase local-name stem fitting `<owner>--<stem><num>` within
/// [`MAX_OWNED_AGENT_LOCAL_LEN`] without introducing `--`.
pub(crate) fn format_owned_child_candidate(owner: &str, raw_prefix: &str, idx: u32) -> String {
    let num = idx.to_string();
    let max_stem = MAX_OWNED_AGENT_LOCAL_LEN.saturating_sub(num.len()).max(1);
    let mut stem = String::with_capacity(max_stem);
    let mut prev_dash = false;
    for ch in raw_prefix.trim().chars() {
        if stem.len() >= max_stem {
            break;
        }
        let lc = ch.to_ascii_lowercase();
        let out = if lc.is_ascii_alphanumeric() || matches!(lc, '_' | '-' | '.') { lc } else { '-' };
        if stem.is_empty() && !out.is_ascii_alphanumeric() {
            continue;
        }
        if out == '-' && prev_dash {
            continue;
        }
        prev_dash = out == '-';
        stem.push(out);
    }
    if stem.is_empty() {
        stem.push('w');
    }
    format!("{owner}{OWNER_HANDLE_DELIM}{stem}{num}")
}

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
            push_unique_prefixes(&mut p, SWARM_MUTABLE_TAG_PREFIXES);
            p
        },
        store_mutable_tag_prefixes: {
            let mut p = host.store_mutable_tag_prefixes;
            push_unique_prefixes(&mut p, SWARM_MUTABLE_TAG_PREFIXES);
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
    impromptu_core::state::LEASE_NODE_KIND,
    DIFF_COMMENT_TAG,
    DIFF_REVIEW_TAG,
    crate::activity::TAG_SWARM_WAKE,
    crate::schema::BRIEF_NOTE_NODE_KIND,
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

/// Returns `true` when `tags` carries [`TAG_REQUIRES_PROMOTED`].
pub fn requires_promoted_prereqs(tags: &[String]) -> bool {
    crate::store_util::has_tag(tags, TAG_REQUIRES_PROMOTED)
}

/// Returns `true` when `node` is a live `task` strictly in `status:approved` (no conflicting
/// `status:blocked` or multi-status tag), unparked, and carrying a non-empty `submitted_change`
/// (preferring canonical `submitted_change` over legacy `submitted_cl`).
pub fn is_task_prereq_verified_submitted(node: &Node) -> bool {
    if node.deleted || !crate::store_util::has_tag(&node.tags, TAG_TASK) {
        return false;
    }
    if crate::store_util::has_tag(&node.tags, crate::task_dispatch::TAG_PARKED)
        || node.body.get("parked").and_then(Value::as_bool) == Some(true)
        || node
            .body
            .get("blocked_kind")
            .and_then(Value::as_str)
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("parked"))
    {
        return false;
    }
    let statuses = crate::store_util::statuses_of(&node.tags, &node.body);
    statuses.len() == 1
        && (statuses.contains("approved") || statuses.contains("submitted"))
        && crate::checkpoint::extract_submitted_change_id(&node.body).is_some()
}

/// Returns `true` when `node` satisfies a task's `depends_on` / `blocks` prerequisite gate:
/// live `task` nodes require `status:done`, or verified-submitted `status:approved` when
/// `!requires_promoted`; non-task nodes fall back to [`is_node_resolved_default`].
pub fn is_task_prereq_resolved(node: &Node, requires_promoted: bool) -> bool {
    if node.deleted {
        return false;
    }
    if crate::store_util::has_tag(&node.tags, TAG_TASK) {
        return crate::store_util::status_of(&node.tags, &node.body)
            .is_some_and(|s| s.eq_ignore_ascii_case("done"))
            || (!requires_promoted && is_task_prereq_verified_submitted(node));
    }
    is_node_resolved_default(node)
}

pub fn dependency_edges_for(store: &dyn StoreBackend, node_id: &str) -> Result<Vec<(String, String)>, String> {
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

pub fn dependent_edges_for(store: &dyn StoreBackend, node_id: &str) -> Result<Vec<(String, String)>, String> {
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
    store: &dyn StoreBackend,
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

pub fn blocking_deps(store: &dyn StoreBackend, node_id: &str) -> Result<Vec<BlockingDep>, String> {
    blocking_deps_with(store, node_id, is_node_resolved_default)
}

pub fn node_readiness(store: &dyn StoreBackend, node_id: &str) -> Result<NodeReadiness, String> {
    let id = validate_id("node id", node_id)?.to_string();
    let Some(root) = store
        .node_get(&id)
        .map_err(|e| e.to_string())?
        .filter(|n| !n.deleted && n.has_tag(TAG_TASK))
    else {
        let blocking = blocking_deps(store, &id)?;
        return Ok(NodeReadiness {
            node_id: id,
            ready: blocking.is_empty(),
            blocking,
        });
    };
    let mut requires_promoted = requires_promoted_prereqs(&root.tags);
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
            .edge_list_kind(Some(&cur), None, Some(EDGE_KIND_SUBTASK_OF))
            .map_err(|e| e.to_string())?
            .into_iter()
            .find_map(|e| e.dst.strip_prefix("node:").map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
        else {
            break;
        };
        if !anc_seen.insert(next_anc.clone()) {
            break;
        }
        if !requires_promoted {
            if let Some(an) = store.node_get(&next_anc).map_err(|e| e.to_string())? {
                if !an.deleted && an.has_tag(TAG_TASK) {
                    requires_promoted = requires_promoted_prereqs(&an.tags);
                }
            }
        }
        cur = next_anc;
    }
    let is_resolved = |rn: &Node| {
        is_node_resolved_default(rn)
            || (!requires_promoted && is_task_prereq_verified_submitted(rn))
    };
    let mut blocking: Vec<BlockingDep> = Vec::new();
    for rid in prereq_ids {
        match store.node_get(&rid).map_err(|e| e.to_string())? {
            Some(rn) if !rn.deleted => {
                if !is_resolved(&rn) {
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
    for b in blocking_deps_with(store, &id, is_resolved)? {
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

pub fn is_node_ready(store: &dyn StoreBackend, node_id: &str) -> Result<bool, String> {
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

pub fn steer_in_store(s: &dyn StoreBackend, c: &Caller, req: SteerReq) -> Result<SteerOutcome, StoreError> {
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

#[cfg(test)]
mod m03_ownership_tests {
    use impromptu_store::Store;
    use super::*;
    use crate::actors::{actor_upsert, validate_new_agent_id, ActorUpsertReq};
    use crate::review_gate::{check_not_self_approver, ReviewGate};
    use crate::role_fork::{next_fork_principal, MAX_FORK_PRINCIPAL_LEN};
    use impromptu_core::Plugin;
    use impromptu_store::in_memory_store;

    fn make_task(store: &Store, caller: &Caller, id: &str, req_approvals: u64, body_extra: Value) {
        let mut body = json!({
            "title": id,
            "status": "in_review",
            "required_approvals": req_approvals,
        });
        if let (Some(dst), Some(src)) = (body.as_object_mut(), body_extra.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        store
            .commit_as(
                caller,
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.into()),
                    tags: vec!["task".into(), "status:in_review".into()],
                    owner: caller.principal.clone(),
                    body,
                }],
            )
            .unwrap();
    }

    fn approve(store: &Store, caller: &Caller, task_id: &str) -> Result<(), String> {
        store
            .commit_as(
                caller,
                &[],
                &[CommitOp::PutEdge {
                    actor: caller.principal.clone(),
                    src: caller.principal.clone(),
                    dst: Handle::Node(task_id.into()),
                    kind: Some(EDGE_KIND_APPROVES.into()),
                }],
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    #[test]
    fn m03_fork_principals_preserve_owner_prefix_and_64b_cap() {
        assert!(validate_new_agent_id("alice--lead").is_err());
        let owner = "a".repeat(24);
        let local = "b12345678901234567-90123"; // 24 B with '-' right at truncation offset 19
        let trunk = format!("{owner}--{local}");
        let child = next_fork_principal(&trunk, u64::MAX);
        assert!(child.len() <= MAX_FORK_PRINCIPAL_LEN, "len={}: {child}", child.len());
        assert!(child.starts_with(&format!("{owner}--")), "{child}");
        let child_local = child.strip_prefix(&format!("{owner}--")).unwrap();
        assert!(!child_local.contains("--"), "unexpected -- in {child}");

        let grandchild = next_fork_principal(&child, 0x2a);
        assert!(grandchild.len() <= MAX_FORK_PRINCIPAL_LEN, "{grandchild}");
        assert!(grandchild.starts_with(&format!("{owner}--")), "{grandchild}");
        assert!(!grandchild.strip_prefix(&format!("{owner}--")).unwrap().contains("--"));

        let dotted = next_fork_principal("alice.s--lead", 7);
        assert_eq!(dotted, "alice.s--lead-f-7");

        // `format_owned_child_candidate` stays within MAX_OWNED_AGENT_LOCAL_LEN without `--`.
        for (raw, idx) in [
            ("worker", 1),
            ("very-long-role-prefix--with--dashes-1234567890", 42),
            ("---///...", 9),
            ("", 3),
        ] {
            let cand = format_owned_child_candidate("alice", raw, idx);
            let (own, local) = parse_owned_agent_id(&cand, false)
                .unwrap_or_else(|e| panic!("invalid candidate '{cand}' for '{raw}': {e}"));
            assert_eq!(own, "alice");
            assert!(local.len() <= MAX_OWNED_AGENT_LOCAL_LEN, "{cand}");
        }
    }

    #[test]
    fn m03_actor_upsert_stamps_direct_owned_by_and_review_gate_vetoes_collusion() {
        let store = in_memory_store();
        configure_swarm_store(&store);
        assert!(store.graph_schema_registry().edge_schema("owned_by").is_some());
        store
            .mutate_hook_context(|hctx| Plugin::register(&ReviewGate::default(), hctx))
            .unwrap();

        let alice = Caller::human("alice").unwrap();
        let bob = Caller::human("bob").unwrap();
        let carol = Caller::human("carol").unwrap();

        // Register alice's worker, rev1, rev2, child fork, and grandchild fork.
        for (id, parent) in [
            ("agent:alice--w", None),
            ("agent:alice--rev1", None),
            ("agent:alice--rev2", None),
            ("agent:alice--rev1-f-1", Some("agent:alice--rev1")),
            ("agent:alice--rev1-f-1-f-2", Some("agent:alice--rev1-f-1")),
        ] {
            let meta = parent.map(|p| json!({ "parent_agent_id": p, "fork_of": p }));
            let caller = Caller::new(id);
            actor_upsert(
                &store,
                &caller,
                ActorUpsertReq { id: Some(id.into()), meta, ..Default::default() },
            )
            .unwrap();
            let edges = store.edge_list_kind(Some(id), None, Some("owned_by")).unwrap();
            assert_eq!(edges.len(), 1, "missing direct owned_by on {id}");
            assert_eq!(edges[0].dst, "human:alice");
            let node = store.node_get(id).unwrap().unwrap();
            assert!(node.body.get("controller").is_none(), "zero duplicated body.controller");
        }
        // Owned parent cannot spawn an unprefixed child escaping its namespace.
        assert!(actor_upsert(
            &store,
            &Caller::agent("escaped").unwrap(),
            ActorUpsertReq {
                id: Some("agent:escaped".into()),
                meta: Some(json!({ "parent_agent_id": "agent:alice--rev1" })),
                ..Default::default()
            },
        )
        .is_err());

        // Bidirectional `validate_spawn_child_ownership`: unowned team agent, another human, or
        // another user's agent cannot spawn `agent:alice--spoof`; invalid parents fail closed.
        for bad_parent in ["agent:lead", "lead", "human:bob", "human:carol", "agent:bob--rev1", "", "human"] {
            assert!(
                validate_spawn_child_ownership(&store, bad_parent, "alice--spoof", false).is_err(),
                "parent '{bad_parent}' must not spawn agent:alice--spoof"
            );
        }
        assert!(
            validate_spawn_child_ownership(&store, "agent:alice--rev1", "escaped", false).is_err(),
            "owned parent must not spawn unprefixed child"
        );
        for ok_parent in ["human:alice", "agent:alice--rev1", "store"] {
            validate_spawn_child_ownership(&store, ok_parent, "alice--child1", false)
                .unwrap_or_else(|e| panic!("parent '{ok_parent}' should spawn alice--child1: {e}"));
        }
        validate_spawn_child_ownership(&store, "agent:lead", "worker-1", false)
            .expect("team parent spawns team child");
        validate_spawn_child_ownership(&store, "human:bob", "worker-1", false)
            .expect("human parent spawns team child");
        // human:alice can also directly upsert agent:alice--cos; human:bob cannot.
        actor_upsert(
            &store,
            &alice,
            ActorUpsertReq { id: Some("agent:alice--cos".into()), ..Default::default() },
        )
        .unwrap();
        assert!(actor_upsert(
            &store,
            &bob,
            ActorUpsertReq { id: Some("agent:alice--spoof".into()), ..Default::default() },
        )
        .is_err());
        assert!(actor_upsert(
            &store,
            &alice,
            ActorUpsertReq { id: Some("human:alice--ops".into()), ..Default::default() },
        )
        .is_err());

        let bob_rev = Caller::agent("bob--rev1").unwrap();
        actor_upsert(
            &store,
            &bob_rev,
            ActorUpsertReq { id: Some("agent:bob--rev1".into()), ..Default::default() },
        )
        .unwrap();

        let alice_w = Caller::agent("alice--w").unwrap();
        let alice_rev1 = Caller::agent("alice--rev1").unwrap();
        let alice_rev2 = Caller::agent("alice--rev2").unwrap();
        let alice_gc = Caller::agent("alice--rev1-f-1-f-2").unwrap();

        // Tasks created by human:alice, created by agent:alice--w, or created by human:carol
        // and worked on (`assigned_to` / `working_on`) by agent:alice--w: rev1, grandchild fork,
        // and human:alice are all vetoed.
        make_task(&store, &alice, "t-alice", 1, json!({}));
        make_task(&store, &alice_w, "t-alice-w", 1, json!({}));
        make_task(&store, &carol, "t-carol-worked", 1, json!({}));
        store
            .commit_as(
                &alice_w,
                &[],
                &[
                    CommitOp::PutEdge {
                        actor: alice_w.principal.clone(),
                        src: alice_w.principal.clone(),
                        dst: Handle::Node("t-carol-worked".into()),
                        kind: Some(EDGE_KIND_WORKING_ON.into()),
                    },
                    CommitOp::PutEdge {
                        actor: alice_w.principal.clone(),
                        src: alice_w.principal.clone(),
                        dst: Handle::Node("t-carol-worked".into()),
                        kind: Some(EDGE_KIND_ASSIGNED_TO.into()),
                    },
                ],
            )
            .unwrap();
        for tid in ["t-alice", "t-alice-w", "t-carol-worked"] {
            let task = store.node_get(tid).unwrap().unwrap();
            for rev in [&alice_rev1, &alice_gc, &alice] {
                let err = approve(&store, rev, tid).unwrap_err();
                assert!(err.contains("self-approval forbidden"), "{tid} {}: {err}", rev.principal);
                assert!(check_not_self_approver(&store, &task, &rev.principal).is_err());
            }
        }
        approve(&store, &bob_rev, "t-alice").expect("agent:bob--rev1 approves t-alice");
        approve(&store, &bob, "t-alice-w").expect("human:bob approves t-alice-w");
        approve(&store, &bob_rev, "t-carol-worked").expect("agent:bob--rev1 approves t-carol-worked");

        // 2/2 quorum on Carol's task: alice--rev1 + alice--rev2 (or human:alice) blocked at 1/2.
        make_task(&store, &carol, "t-carol", 2, json!({}));
        approve(&store, &alice_rev1, "t-carol").expect("first alice approval");
        approve(&store, &alice_rev1, "t-carol").expect("idempotent same-reviewer re-approval");
        let dup_err = approve(&store, &alice_rev2, "t-carol").unwrap_err();
        assert!(dup_err.contains("self-approval forbidden"), "{dup_err}");
        let dup_human = approve(&store, &alice, "t-carol").unwrap_err();
        assert!(dup_human.contains("self-approval forbidden"), "{dup_human}");
        let carol_node = store.node_get("t-carol").unwrap().unwrap();
        assert!(carol_node.has_tag("status:in_review"));
        approve(&store, &bob_rev, "t-carol").expect("bob--rev1 completes 2/2 quorum");
        store
            .commit_as(
                &bob_rev,
                &[],
                &[
                    CommitOp::RemoveTags {
                        id: "t-carol".into(),
                        tags: vec!["status:in_review".into()],
                        actor: bob_rev.principal.clone(),
                    },
                    CommitOp::AddTags {
                        id: "t-carol".into(),
                        tags: vec!["status:approved".into()],
                        actor: bob_rev.principal.clone(),
                    },
                    CommitOp::PatchNode {
                        id: "t-carol".into(),
                        patch: json!({ "status": "approved" }),
                        actor: bob_rev.principal.clone(),
                    },
                ],
            )
            .expect("2/2 distinct controllers reach approved");

        // Pre-seeded duplicate-controller approves edges still cap quorum at 1/2.
        make_task(&store, &carol, "t-preseed", 2, json!({}));
        store
            .backend()
            .commit(
                &[],
                &[
                    CommitOp::PutEdge {
                        actor: "agent:alice--rev1".into(),
                        src: "agent:alice--rev1".into(),
                        dst: Handle::Node("t-preseed".into()),
                        kind: Some(EDGE_KIND_APPROVES.into()),
                    },
                    CommitOp::PutEdge {
                        actor: "agent:alice--rev2".into(),
                        src: "agent:alice--rev2".into(),
                        dst: Handle::Node("t-preseed".into()),
                        kind: Some(EDGE_KIND_APPROVES.into()),
                    },
                ],
            )
            .unwrap();
        let cap_err = store
            .commit_as(
                &bob_rev,
                &[],
                &[
                    CommitOp::RemoveTags {
                        id: "t-preseed".into(),
                        tags: vec!["status:in_review".into()],
                        actor: bob_rev.principal.clone(),
                    },
                    CommitOp::AddTags {
                        id: "t-preseed".into(),
                        tags: vec!["status:approved".into()],
                        actor: bob_rev.principal.clone(),
                    },
                    CommitOp::PatchNode {
                        id: "t-preseed".into(),
                        patch: json!({ "status": "approved" }),
                        actor: bob_rev.principal.clone(),
                    },
                ],
            )
            .unwrap_err()
            .to_string();
        assert!(cap_err.contains("1/2 required approvals"), "{cap_err}");

        // Two distinct unowned team reviewers satisfy 2/2; solo human:owner approves worker task.
        make_task(&store, &carol, "t-team", 2, json!({}));
        let rev1 = Caller::agent("rev-1").unwrap();
        let rev2 = Caller::agent("rev-2").unwrap();
        approve(&store, &rev1, "t-team").unwrap();
        approve(&store, &rev2, "t-team").unwrap();
        make_task(&store, &Caller::agent("worker-task-1").unwrap(), "t-solo", 1, json!({}));
        approve(&store, &Caller::human_owner(), "t-solo").unwrap();

        // Fast-track completion by same-controller agent is rejected.
        store
            .backend()
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some("t-ft".into()),
                    tags: vec!["task".into(), "status:in_review".into()],
                    owner: "human:alice".into(),
                    body: json!({
                        "title": "ft",
                        "status": "in_review",
                        "required_approvals": 1,
                        "dispatched_worker": "agent:bob--rev1",
                        "pending_change": "12345",
                    }),
                }],
            )
            .unwrap();
        let ft_err = store
            .commit_as(
                &alice_rev1,
                &[],
                &[
                    CommitOp::RemoveTags {
                        id: "t-ft".into(),
                        tags: vec!["status:in_review".into()],
                        actor: alice_rev1.principal.clone(),
                    },
                    CommitOp::AddTags {
                        id: "t-ft".into(),
                        tags: vec!["status:approved".into()],
                        actor: alice_rev1.principal.clone(),
                    },
                    CommitOp::PatchNode {
                        id: "t-ft".into(),
                        patch: json!({
                            "status": "approved",
                            "fast_track_approval": {
                                "change_id": "12345",
                                "snapshot_hash": "sha256:deadbeef",
                                "non_test_lines": 1,
                                "test_lines": 0,
                                "dist_lines": 0,
                                "total_lines": 1,
                                "file_count": 1,
                                "scope": "docs",
                                "files": ["README.md"],
                                "summary": "typo",
                                "approved_at_ms": 1
                            }
                        }),
                        actor: alice_rev1.principal.clone(),
                    },
                ],
            )
            .unwrap_err()
            .to_string();
        assert!(ft_err.contains("cannot fast-track its own task"), "{ft_err}");
    }

    #[test]
    fn prepare_actor_ownership_ops_uses_lazy_effective_tenancy() {
        use crate::migrate::tests::TenancyProbeBackend;

        let (probe, store) = TenancyProbeBackend::new_unhooked();
        store
            .backend()
            .commit(
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("human:alice".into()),
                        tags: vec!["actor".into()],
                        owner: "human:alice".into(),
                        body: json!({}),
                    },
                    CommitOp::PutNode {
                        id: Some("agent:scout".into()),
                        tags: vec!["actor".into()],
                        owner: "agent:scout".into(),
                        body: json!({}),
                    },
                ],
            )
            .unwrap();
        let existing_human = store.node_get("human:alice").unwrap().unwrap();
        let existing_agent = store.node_get("agent:scout").unwrap().unwrap();

        // SingleUser (absent and empty store_members) preserves existing behavior with 0 DDL.
        for with_empty_table in [false, true] {
            if with_empty_table {
                probe.ensure_empty_store_members();
            }
            probe.reset_counts();
            let mut ops = Vec::new();
            prepare_actor_ownership_ops(
                &store,
                "store",
                "human:scout",
                None,
                &[],
                None,
                &mut ops,
            )
            .unwrap();
            let st = probe.state.lock().unwrap();
            assert_eq!(st.store_members_reads(), 1);
            assert!(st.ddl_tables.is_empty(), "{:?}", st.ddl_tables);
        }

        // Populated store_members with store:meta unset enforces ID grammar and collisions.
        probe.seed_member("human:alice", "owner", "active");

        let mut ops = Vec::new();
        let h_collide =
            prepare_actor_ownership_ops(&store, "store", "human:scout", None, &[], None, &mut ops)
                .unwrap_err();
        assert!(h_collide.contains("collides with existing team agent 'agent:scout'"), "{h_collide}");

        let a_collide =
            prepare_actor_ownership_ops(&store, "store", "agent:alice", None, &[], None, &mut ops)
                .unwrap_err();
        assert!(a_collide.contains("collides with existing human 'human:alice'"), "{a_collide}");

        let bad_member =
            prepare_actor_ownership_ops(&store, "store", "human:Alice", None, &[], None, &mut ops)
                .unwrap_err();
        assert!(bad_member.contains("invalid member id"), "{bad_member}");

        let bad_team = prepare_actor_ownership_ops(
            &store,
            "store",
            "agent:BadAgent",
            None,
            &[],
            None,
            &mut ops,
        )
        .unwrap_err();
        assert!(bad_team.contains("invalid team agent id"), "{bad_team}");

        prepare_actor_ownership_ops(&store, "store", "human:bob", None, &[], None, &mut ops)
            .unwrap();
        prepare_actor_ownership_ops(&store, "store", "agent:triage", None, &[], None, &mut ops)
            .unwrap();
        assert!(ops.is_empty());

        // Existing-actor updates and agent:<owner>--* writes do 0 store:meta and 0 store_members
        // reads, even when store_members returns Err.
        let fault = "permission denied: store_members restricted";
        probe.set_store_members_err(Some(fault));
        probe.reset_counts();
        prepare_actor_ownership_ops(
            &store,
            "human:alice",
            "human:alice",
            Some(&existing_human),
            &[],
            None,
            &mut ops,
        )
        .unwrap();
        prepare_actor_ownership_ops(
            &store,
            "agent:scout",
            "agent:scout",
            Some(&existing_agent),
            &[],
            None,
            &mut ops,
        )
        .unwrap();
        prepare_actor_ownership_ops(
            &store,
            "human:alice",
            "agent:alice--w",
            None,
            &[],
            None,
            &mut ops,
        )
        .unwrap();
        assert_eq!(ops.len(), 1, "expected direct owned_by PutEdge for agent:alice--w");
        {
            let st = probe.state.lock().unwrap();
            assert_eq!(st.store_meta_reads, 0);
            assert_eq!(st.store_members_reads(), 0);
            assert!(st.ddl_tables.is_empty(), "{:?}", st.ddl_tables);
        }

        // New human:* and unprefixed agent:* fail closed when store_members is unreadable.
        for actor_id in ["human:bob", "agent:triage"] {
            let err =
                prepare_actor_ownership_ops(&store, "store", actor_id, None, &[], None, &mut ops)
                    .unwrap_err();
            assert!(err.contains(fault), "{actor_id}: {err}");
        }

        // ADR 0001: no store:meta short-circuit; restricted store_members stays fail-closed.
        probe.reset_counts();
        assert!(prepare_actor_ownership_ops(&store, "store", "human:bob", None, &[], None, &mut ops).is_err());
    }
}
