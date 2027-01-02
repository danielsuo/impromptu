//! Store actor presence, durable inbox/thread cursors, visibility filtering, and
//! the 11 strictly-scoped external-agent MCP tools (zero host shell/fs/admin access).

use super::auth::{McpSessionMode, SessionUuid, SESSION_UUID_PATTERN};
use crate::config::normalize_channel_slug;
use crate::hook_bridge::constant_time_token_eq;
use crate::mcp_bridge::mcp_tools::mcp_tools_lead::{
    clean_node_id, collect_thread_messages, commit_store_message, exec_task_create, is_chat_msg,
    msg_sort_key, node_channel, query_tasks, task_relations, StoreMessageInput, CHANNEL_TAG_PREFIX,
    MAIN_CHANNEL, MAX_THREAD_SCAN_NODES,
};
use crate::mcp_bridge::mcp_tools::{clamp_limit, opt_str_vec, req_arg_str};
use crate::mcp_bridge::{
    opt_non_empty_str, register_bridge_node_kinds, McpCallContext, McpToolRegistry, McpToolSpec,
    EDGE_REPLIES_TO, NODE_KIND_MESSAGE, NODE_KIND_TASK,
};
use crate::standing::{
    clear_active_turn_keys, ensure_actor_body, ensure_obj_field, mark_standing_actor_offline,
    node_is_manually_stopped, privileged_sourced_tags, resolve_thread_root,
    try_remove_offline_as_store, EVENT_WAKE_DELIVER, MANAGED_BY_AGENTS,
};
use crate::wire::DoorClass;
use impromptu_core::state::{
    format_state_node_id, host_protected_writes_rules, node_visibility_markers, normalize_tag,
    normalize_tags, redact_json_uri_passwords_in_place, redact_uri_passwords_in_text, Caller,
    CommitError, CommitOp, Node, NodeQuery, Precondition, StoreBackend, StoreBackendExt,
    StoreEvent, OPAQUE_PERMISSION_DENIED, PERMISSION_DENIED_PREFIX,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

/// Capability tag grouping all external-agent Store messaging tools.
pub const EXTERNAL_CAP_MESSAGING: &str = "messaging";
/// Capability tag grouping all external-agent Store task delegation/read tools.
pub const EXTERNAL_CAP_TASKS: &str = "tasks";
/// Runtime identifier stamped on external MCP actor nodes (`spec.runtime` and `runtime:mcp`).
pub const MCP_RUNTIME_ID: &str = "mcp";
/// State-node key suffix storing an external MCP agent's durable inbox/thread cursors.
pub const MCP_CURSOR_STATE_KEY: &str = "agents.mcp.cursor";
/// Minimum `wait_for_reply` long-poll timeout (seconds).
pub const MIN_WAIT_TIMEOUT_SECS: u64 = 1;
/// Default `wait_for_reply` long-poll timeout (seconds).
pub const DEFAULT_WAIT_TIMEOUT_SECS: u64 = 30;
/// Maximum `wait_for_reply` long-poll timeout (seconds).
pub const MAX_WAIT_TIMEOUT_SECS: u64 = 60;
/// Maximum message content length accepted by `post_message` / `reply_thread` (bytes).
pub const MAX_MESSAGE_CONTENT_BYTES: usize = 65_536;
/// Default agent heartbeat staleness threshold (seconds), matching swarm watchdog default.
pub const DEFAULT_AGENT_STALE_SECS: u64 = 90;

const TAG_ACTOR: &str = "actor";
const TAG_AGENT: &str = "agent";
const TAG_MCP: &str = "mcp";
const TAG_MCP_SESSION_PREFIX: &str = "mcp_session:";
const TAG_RUNTIME_MCP: &str = "runtime:mcp";
const TAG_RUNTIME_PREFIX: &str = "runtime:";
const TAG_ROLE_PREFIX: &str = "role:";
const TAG_OFFLINE: &str = "offline";
const TAG_STANDING: &str = "standing";
const TAG_STATE: &str = "state";
const TAG_POST: &str = "post";
const TAG_CHANNEL: &str = "channel";
const TAG_PLUGIN_CHANNEL: &str = "plugin_channel";
const TAG_EPHEMERAL: &str = "ephemeral";
const TAG_EPHEMERAL_FOR_PREFIX: &str = "ephemeral_for:";
const TAG_RETIRED: &str = "retired";
const TAG_PAGED_OUT: &str = "paged_out";
const TAG_STATUS_STARTING: &str = "status:starting";
const PLUGIN_CHANNEL_PREFIX: &str = "imp::";

pub(crate) const SESSION_ID_ARG: &str = "session_id";
const META_MCP_SESSION_ID: &str = "mcp_session_id";
const META_TOKEN_LABEL: &str = "token_label";
const META_MCP_TOKEN_FINGERPRINT: &str = "mcp_token_fingerprint";
const META_CONNECTED_AT: &str = "connected_at";
const META_LAST_SEEN_AT: &str = "last_seen_at";
const META_MCP_SESSION_ENDED_AT: &str = "mcp_session_ended_at";
const META_MCP_SESSION_END_REASON: &str = "mcp_session_end_reason";

const REVOKED_ACTOR_TAGS: &[&str] = &["disabled", "status:suspended", "role:revoked", "rbac:denied"];
const ALLOWED_EXTERNAL_TASK_STATUSES: &[&str] = &["todo", "blocked"];

const CURSOR_SCHEMA_VERSION: u32 = 1;
const MAX_CAS_RETRIES: usize = 8;
const MAX_OFFSET: usize = 10_000;
const MAX_CLIENT_META_BYTES: usize = 128;
const MAX_TRACKED_THREADS: usize = 128;
const MAX_RECENT_SEEN_IDS: usize = 128;
const EVENT_SCAN_BATCH: usize = 256;
const MAX_EVENT_SCAN_PAGES: usize = 8;

/// Optional sanitized client metadata captured from MCP `initialize` `params.clientInfo`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ClientMeta {
    pub name: Option<String>,
    pub version: Option<String>,
}

impl ClientMeta {
    pub(crate) fn from_init_params(params: Option<&Value>) -> Self {
        let info = params.and_then(|p| p.get("clientInfo"));
        Self {
            name: sanitize_short_meta(info.and_then(|i| i.get("name")).and_then(Value::as_str)),
            version: sanitize_short_meta(
                info.and_then(|i| i.get("version")).and_then(Value::as_str),
            ),
        }
    }
}

fn sanitize_short_meta(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut out = String::new();
    for ch in trimmed.chars() {
        if ch.is_control() {
            continue;
        }
        if out.len() + ch.len_utf8() > MAX_CLIENT_META_BYTES {
            break;
        }
        out.push(ch);
    }
    let out = out.trim().to_string();
    (!out.is_empty()).then_some(out)
}

/// Durable cursor state persisted at `state:agent:<name>:agents.mcp.cursor`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpCursorState {
    pub schema_version: u32,
    pub inbox_cursor: u64,
    pub recent_inbox_ids: Vec<String>,
    pub thread_cursors: BTreeMap<String, u64>,
    pub updated_at_ms: i64,
}

impl Default for McpCursorState {
    fn default() -> Self {
        Self {
            schema_version: CURSOR_SCHEMA_VERSION,
            inbox_cursor: 0,
            recent_inbox_ids: Vec::new(),
            thread_cursors: BTreeMap::new(),
            updated_at_ms: 0,
        }
    }
}

/// Returns the canonical Store state-node ID for an external MCP agent's durable cursor.
pub fn mcp_cursor_state_node_id(principal: &str) -> Result<String, String> {
    format_state_node_id(principal, MCP_CURSOR_STATE_KEY)
}

/// Returns the canonical per-session Store state-node ID used when multiple MCP
/// sessions share a single pinned `agent:<name>` principal ([`McpSessionMode::Static`]).
pub fn mcp_session_cursor_state_node_id(
    principal: &str,
    session_id: &SessionUuid,
) -> Result<String, String> {
    format_state_node_id(
        principal,
        &format!("{MCP_CURSOR_STATE_KEY}.{}", session_id.as_str()),
    )
}

pub(crate) fn cursor_state_id_for_mode(
    mode: McpSessionMode,
    principal: &str,
    session_id: &str,
) -> Result<String, String> {
    match mode {
        McpSessionMode::Dynamic => mcp_cursor_state_node_id(principal),
        McpSessionMode::Static => {
            format_state_node_id(principal, &format!("{MCP_CURSOR_STATE_KEY}.{session_id}"))
        }
    }
}

/// Reason recorded when a dynamic MCP session actor transitions offline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionEndReason {
    Deleted,
    IdleTimeout,
    Shutdown,
}

impl SessionEndReason {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Deleted => "deleted",
            Self::IdleTimeout => "idle_timeout",
            Self::Shutdown => "shutdown",
        }
    }
}

/// Typed failure returned by [`init_mcp_agent_presence`] and [`upsert_mcp_actor`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PresenceError {
    SessionForbidden,
    SessionClosed,
    SessionNotFound,
    Store(String),
}

impl From<String> for PresenceError {
    fn from(err: String) -> Self {
        Self::Store(err)
    }
}

/// Parameters describing the Store actor + cursor to initialize or resume for an MCP session.
pub(crate) struct SessionPresenceSpec<'a> {
    pub caller: &'a Caller,
    pub name: &'a str,
    pub display_name: &'a str,
    pub token_label: &'a str,
    pub base_principal: &'a str,
    pub token_fingerprint: &'a str,
    pub session_id: &'a SessionUuid,
    pub cursor_state_id: &'a str,
    pub mode: McpSessionMode,
    pub require_existing: bool,
    pub client: &'a ClientMeta,
}

fn load_cursor_state(
    store: &dyn StoreBackend,
    state_id: &str,
) -> Result<Option<McpCursorState>, String> {
    let Some(node) = store.node_get(state_id)?.filter(|n| !n.deleted) else {
        return Ok(None);
    };
    serde_json::from_value::<McpCursorState>(node.body)
        .map(Some)
        .map_err(|e| format!("decode MCP cursor state '{state_id}': {e}"))
}

fn save_cursor_state<F>(
    store: &dyn StoreBackend,
    caller: &Caller,
    state_id: &str,
    mut apply: F,
) -> Result<McpCursorState, String>
where
    F: FnMut(&mut McpCursorState, bool),
{
    for _ in 0..MAX_CAS_RETRIES {
        let cur = store.node_get(state_id)?.filter(|n| !n.deleted);
        let exp = cur.as_ref().map_or(0, |n| n.version);
        let owner = cur
            .as_ref()
            .map_or_else(|| caller.principal.clone(), |n| n.owner.clone());
        let existed = cur.is_some();
        let mut state = match cur {
            Some(node) => serde_json::from_value::<McpCursorState>(node.body)
                .map_err(|e| format!("decode MCP cursor state '{state_id}': {e}"))?,
            None => McpCursorState::default(),
        };
        let before = state.clone();
        apply(&mut state, existed);
        state.schema_version = CURSOR_SCHEMA_VERSION;
        if existed && state == before {
            return Ok(state);
        }
        state.updated_at_ms = store.now_ms();
        let body = serde_json::to_value(&state).map_err(|e| e.to_string())?;
        match store.commit_as(
            caller,
            &[Precondition::NodeVersion {
                id: state_id.to_string(),
                expected: exp,
            }],
            &[CommitOp::PutNode {
                id: Some(state_id.to_string()),
                tags: vec![TAG_STATE.into()],
                owner,
                body,
            }],
        ) {
            Ok(_) => return Ok(state),
            Err(CommitError::PreconditionFailed(_)) => continue,
            Err(e) => return Err(format!("persist MCP cursor state '{state_id}': {e}")),
        }
    }
    Err(format!("CAS contention persisting '{state_id}'"))
}

fn push_recent_ids(recent: &mut Vec<String>, added: &[String]) {
    for id in added {
        if !recent.iter().any(|x| x == id) {
            recent.push(id.clone());
        }
    }
    if recent.len() > MAX_RECENT_SEEN_IDS {
        let drop_n = recent.len() - MAX_RECENT_SEEN_IDS;
        recent.drain(0..drop_n);
    }
}

fn prune_thread_cursors(map: &mut BTreeMap<String, u64>) {
    while map.len() > MAX_TRACKED_THREADS {
        let oldest = map
            .iter()
            .min_by_key(|(k, seq)| (**seq, (*k).as_str()))
            .map(|(k, _)| k.clone());
        match oldest {
            Some(k) => {
                map.remove(&k);
            }
            None => break,
        }
    }
}

/// Initializes the session's durable cursor (capturing `head_seq` before registration
/// when absent so wakes routed immediately on registration are never missed) and
/// upserts its Store actor node with online presence.
pub(crate) fn init_mcp_agent_presence(
    store: &dyn StoreBackend,
    spec: &SessionPresenceSpec<'_>,
) -> Result<u64, PresenceError> {
    if spec.base_principal != spec.caller.principal {
        check_base_mcp_actor_if_present(store, spec.base_principal)?;
    }
    check_session_tag_ownership(store, spec)?;
    let existing_cursor = load_cursor_state(store, spec.cursor_state_id)?;
    if spec.mode == McpSessionMode::Static && spec.require_existing && existing_cursor.is_none() {
        return Err(PresenceError::SessionNotFound);
    }
    let initial_seq = if existing_cursor.is_none() {
        Some(store.head_seq()?)
    } else {
        None
    };
    upsert_mcp_actor(store, spec)?;
    let state = save_cursor_state(store, spec.caller, spec.cursor_state_id, |st, existed| {
        if !existed {
            if let Some(seq) = initial_seq {
                st.inbox_cursor = seq;
            }
        }
    })?;
    Ok(state.inbox_cursor)
}

fn check_existing_mcp_actor_node(node: &Node, actor_id: &str) -> Result<(), String> {
    if REVOKED_ACTOR_TAGS.iter().any(|t| node.has_tag(t)) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}actor '{actor_id}' is disabled or suspended"
        ));
    }
    let is_mcp_actor = node.has_tag(TAG_MCP)
        || node
            .body
            .pointer("/spec/runtime")
            .and_then(Value::as_str)
            .is_some_and(|r| r.trim().eq_ignore_ascii_case(MCP_RUNTIME_ID));
    if node.has_tag(TAG_ACTOR) && !is_mcp_actor {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}actor '{actor_id}' already exists as a non-MCP actor"
        ));
    }
    if !node.has_tag(TAG_ACTOR) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}node '{actor_id}' already exists and is not an actor"
        ));
    }
    Ok(())
}

fn check_base_mcp_actor_if_present(
    store: &dyn StoreBackend,
    base_principal: &str,
) -> Result<(), String> {
    if let Some(node) = store.node_get(base_principal)?.filter(|n| !n.deleted) {
        check_existing_mcp_actor_node(&node, base_principal)?;
    }
    Ok(())
}

fn check_session_tag_ownership(
    store: &dyn StoreBackend,
    spec: &SessionPresenceSpec<'_>,
) -> Result<(), PresenceError> {
    let session_tag = format!("{TAG_MCP_SESSION_PREFIX}{}", spec.session_id.as_str());
    let matches = store.node_query(NodeQuery {
        tags: vec![TAG_ACTOR.into(), TAG_MCP.into(), session_tag],
        limit: Some(4),
        ..Default::default()
    })?;
    for node in matches.iter().filter(|n| !n.deleted) {
        let fp_ok = node
            .body
            .get("meta")
            .and_then(|m| m.get(META_MCP_TOKEN_FINGERPRINT))
            .and_then(Value::as_str)
            .is_some_and(|fp| constant_time_token_eq(fp, spec.token_fingerprint));
        if !fp_ok || (spec.mode == McpSessionMode::Dynamic && node.id != spec.caller.principal) {
            return Err(PresenceError::SessionForbidden);
        }
    }
    Ok(())
}

/// Verifies that an already-registered external MCP actor still exists, remains an
/// MCP actor, and has not been tagged with any revocation marker mid-session (also
/// checking its parent `agent:<token_label>` node when present for dynamic sessions).
pub(crate) fn ensure_mcp_actor_active(
    store: &dyn StoreBackend,
    actor_id: &str,
) -> Result<(), String> {
    let Some(node) = store.node_get(actor_id)?.filter(|n| !n.deleted) else {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}actor '{actor_id}' is not active"
        ));
    };
    check_existing_mcp_actor_node(&node, actor_id)?;
    if let Some(label) = node
        .body
        .get("meta")
        .and_then(|m| m.get(META_TOKEN_LABEL))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let base_principal = format!("agent:{label}");
        if base_principal != actor_id {
            check_base_mcp_actor_if_present(store, &base_principal)?;
        }
    }
    Ok(())
}

/// Upserts `agent:<name>` as a first-class MCP actor node (`tags: ["actor", "agent",
/// "mcp", "runtime:mcp"]`, `spec.runtime = "mcp"`, `spec.display_name`) using `commit_as`
/// with empty `delegated_tags` so it works identically on direct and HTTP Stores.
///
/// Fails closed if the node is disabled/suspended, already belongs to a non-MCP actor,
/// or (in [`McpSessionMode::Dynamic`]) belongs to a different session/token or was
/// explicitly closed via `DELETE /mcp`.
pub(crate) fn upsert_mcp_actor(
    store: &dyn StoreBackend,
    spec: &SessionPresenceSpec<'_>,
) -> Result<(), PresenceError> {
    let actor_id = spec.caller.principal.clone();
    let sid = spec.session_id.as_str();
    let session_tag = format!("{TAG_MCP_SESSION_PREFIX}{sid}");
    for _ in 0..MAX_CAS_RETRIES {
        let existing = store.node_get(&actor_id)?.filter(|n| !n.deleted);
        if let Some(ref node) = existing {
            check_existing_mcp_actor_node(node, &actor_id)?;
            if spec.mode == McpSessionMode::Dynamic {
                let meta = node.body.get("meta");
                let sid_ok = meta
                    .and_then(|m| m.get(META_MCP_SESSION_ID))
                    .and_then(Value::as_str)
                    .is_some_and(|v| constant_time_token_eq(v, sid));
                let fp_ok = meta
                    .and_then(|m| m.get(META_MCP_TOKEN_FINGERPRINT))
                    .and_then(Value::as_str)
                    .is_some_and(|v| constant_time_token_eq(v, spec.token_fingerprint));
                if !sid_ok || !fp_ok {
                    return Err(PresenceError::SessionForbidden);
                }
                if meta
                    .and_then(|m| m.get(META_MCP_SESSION_END_REASON))
                    .and_then(Value::as_str)
                    == Some(SessionEndReason::Deleted.as_str())
                {
                    return Err(PresenceError::SessionClosed);
                }
            }
        } else if spec.mode == McpSessionMode::Dynamic && spec.require_existing {
            return Err(PresenceError::SessionNotFound);
        }
        let exp = existing.as_ref().map_or(0, |n| n.version);
        let stopped = existing.as_ref().is_some_and(node_is_manually_stopped);
        let pinned = if existing.is_some() {
            privileged_sourced_tags(store, &actor_id)
        } else {
            BTreeSet::new()
        };
        let mut tag_set: BTreeSet<String> = existing
            .as_ref()
            .map(|n| n.tags.iter().cloned().collect())
            .unwrap_or_default();
        let mut had_pinned_offline = false;
        tag_set.retain(|t| {
            let drop_tag = t == TAG_EPHEMERAL
                || t.starts_with(TAG_EPHEMERAL_FOR_PREFIX)
                || t == TAG_RETIRED
                || t == TAG_PAGED_OUT
                || t == TAG_STATUS_STARTING
                || (t.starts_with(TAG_RUNTIME_PREFIX) && t != TAG_RUNTIME_MCP)
                || (spec.mode == McpSessionMode::Dynamic
                    && t.starts_with(TAG_MCP_SESSION_PREFIX)
                    && t != &session_tag)
                || (!stopped && t == TAG_OFFLINE);
            if drop_tag && pinned.contains(t) && !t.starts_with("status:") {
                if t == TAG_OFFLINE {
                    had_pinned_offline = true;
                }
                return true;
            }
            !drop_tag
        });
        tag_set.insert(TAG_ACTOR.into());
        tag_set.insert(TAG_AGENT.into());
        tag_set.insert(TAG_MCP.into());
        tag_set.insert(TAG_RUNTIME_MCP.into());
        if spec.mode == McpSessionMode::Dynamic {
            tag_set.insert(session_tag.clone());
        }
        if stopped {
            tag_set.insert(TAG_OFFLINE.into());
        }
        let tags = normalize_tags(tag_set)?;

        let now_ms = store.now_ms();
        let mut body = ensure_actor_body(
            existing
                .as_ref()
                .map_or_else(|| Value::Object(Map::new()), |n| n.body.clone()),
        );
        body.remove("endpoints");
        if !stopped {
            body.insert("heartbeat_ms".into(), json!(now_ms));
        }
        let keep_custom_display_name = body
            .get("meta")
            .and_then(|m| m.get("display_name_custom"))
            .and_then(Value::as_bool)
            == Some(true)
            && body
                .get("spec")
                .and_then(|s| s.get("display_name"))
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
        {
            let sp = ensure_obj_field(&mut body, "spec");
            sp.remove("ephemeral");
            sp.insert("runtime".into(), json!(MCP_RUNTIME_ID));
            sp.insert("agent_id".into(), json!(spec.name));
            sp.insert(
                "capabilities".into(),
                json!([EXTERNAL_CAP_MESSAGING, EXTERNAL_CAP_TASKS]),
            );
            if !keep_custom_display_name {
                sp.insert("display_name".into(), json!(spec.display_name));
            }
        }
        {
            let meta = ensure_obj_field(&mut body, "meta");
            for stale in [
                "ephemeral",
                "ephemeral_for",
                "retired",
                "retired_at_ms",
                "retired_reason",
                "paged_out",
                "paged_out_at_ms",
                "paged_out_reason",
                "offline",
                META_MCP_SESSION_ENDED_AT,
                META_MCP_SESSION_END_REASON,
            ] {
                meta.remove(stale);
            }
            clear_active_turn_keys(meta);
            if !stopped
                && meta.get("status").and_then(Value::as_str).is_some_and(|s| {
                    matches!(
                        s.trim().to_ascii_lowercase().as_str(),
                        "offline" | "stopped" | "paged_out" | "retired"
                    )
                })
            {
                meta.remove("status");
            }
            meta.insert("lifecycle".into(), json!(TAG_STANDING));
            meta.insert("managed_by".into(), json!(MANAGED_BY_AGENTS));
            meta.insert("runtime".into(), json!(MCP_RUNTIME_ID));
            meta.insert("agent_id".into(), json!(spec.name));
            meta.insert(META_MCP_SESSION_ID.into(), json!(sid));
            meta.insert(META_TOKEN_LABEL.into(), json!(spec.token_label));
            if spec.mode == McpSessionMode::Dynamic {
                meta.insert(
                    META_MCP_TOKEN_FINGERPRINT.into(),
                    json!(spec.token_fingerprint),
                );
            }
            if !meta.get(META_CONNECTED_AT).is_some_and(Value::is_i64) {
                meta.insert(META_CONNECTED_AT.into(), json!(now_ms));
            }
            meta.insert(META_LAST_SEEN_AT.into(), json!(now_ms));
            if let Some(ref cn) = spec.client.name {
                meta.insert("mcp_client_name".into(), json!(cn));
            }
            if let Some(ref cv) = spec.client.version {
                meta.insert("mcp_client_version".into(), json!(cv));
            }
        }
        let owner = existing
            .as_ref()
            .map_or_else(|| actor_id.clone(), |n| n.owner.clone());
        match store.commit_as(
            spec.caller,
            &[Precondition::NodeVersion {
                id: actor_id.clone(),
                expected: exp,
            }],
            &[CommitOp::PutNode {
                id: Some(actor_id.clone()),
                tags,
                owner,
                body: Value::Object(body),
            }],
        ) {
            Ok(_) => {
                if !stopped && had_pinned_offline {
                    try_remove_offline_as_store(store, &actor_id);
                }
                return Ok(());
            }
            Err(CommitError::PreconditionFailed(_)) => continue,
            // A scope-bound Store hides a record registered outside its scopes, so the refused
            // write is the only sign of it.
            Err(CommitError::PermissionDenied(e)) if existing.is_none() && store.is_scope_bound() => {
                return Err(PresenceError::Store(format!(
                    "register MCP actor '{actor_id}': {e}; the scope token must grant write on \
                     one scope, and '{actor_id}' must not already be registered outside it (use \
                     another --name with its own token)"
                )));
            }
            Err(e) => {
                return Err(PresenceError::Store(format!(
                    "register MCP actor '{actor_id}': {e}"
                )));
            }
        }
    }
    Err(PresenceError::Store(format!(
        "CAS contention registering '{actor_id}'"
    )))
}

/// Marks an MCP actor offline in the Store; in [`McpSessionMode::Dynamic`], also
/// records `meta.mcp_session_ended_at`, `meta.mcp_session_end_reason`, and
/// `meta.last_seen_at` so explicit `DELETE /mcp` stays closed while idle-expired
/// or shut-down sessions remain resumable by the owning token.
pub(crate) fn mark_mcp_session_offline(
    store: &dyn StoreBackend,
    caller: &Caller,
    mode: McpSessionMode,
    reason: SessionEndReason,
) -> Result<(), String> {
    if mode == McpSessionMode::Static {
        return mark_standing_actor_offline(store, caller);
    }
    let actor_id = &caller.principal;
    for _ in 0..MAX_CAS_RETRIES {
        let Some(cur) = store
            .node_get(actor_id)?
            .filter(|n| !n.deleted && n.has_tag(TAG_ACTOR))
        else {
            return Ok(());
        };
        let now_ms = store.now_ms();
        let was_offline = cur.has_tag(TAG_OFFLINE);
        let mut body = ensure_actor_body(cur.body.clone());
        {
            let meta = ensure_obj_field(&mut body, "meta");
            clear_active_turn_keys(meta);
            let already_deleted = meta
                .get(META_MCP_SESSION_END_REASON)
                .and_then(Value::as_str)
                == Some(SessionEndReason::Deleted.as_str());
            if !already_deleted {
                meta.insert(META_MCP_SESSION_END_REASON.into(), json!(reason.as_str()));
            }
            meta.insert(META_MCP_SESSION_ENDED_AT.into(), json!(now_ms));
            meta.insert(META_LAST_SEEN_AT.into(), json!(now_ms));
        }
        let mut ops = vec![CommitOp::PutNode {
            id: Some(actor_id.clone()),
            tags: cur.tags.clone(),
            owner: cur.owner,
            body: Value::Object(body),
        }];
        if !was_offline {
            ops.push(CommitOp::AddTags {
                id: actor_id.clone(),
                tags: vec![TAG_OFFLINE.into()],
                actor: actor_id.clone(),
            });
        }
        match store.commit_as(
            caller,
            &[Precondition::NodeVersion {
                id: actor_id.clone(),
                expected: cur.version,
            }],
            &ops,
        ) {
            Ok(_) => return Ok(()),
            Err(CommitError::PreconditionFailed(_)) => continue,
            Err(e) => return Err(format!("mark MCP actor '{actor_id}' offline: {e}")),
        }
    }
    Err(format!("CAS contention marking '{actor_id}' offline"))
}

// ---------------------------------------------------------------------------
// Visibility, tag-safety, and @mention helpers
// ---------------------------------------------------------------------------

const HTTP_PERMISSION_DENIED_PREFIX: &str = "E_PERMISSION_DENIED:";

/// Matches both in-process `PERMISSION_DENIED_PREFIX` (`"permission denied: "`) and
/// `HttpStoreBackend` 403 errors (`"E_PERMISSION_DENIED: <reason>"`).
pub(crate) fn is_permission_denied_err(err: &str) -> bool {
    err.contains(PERMISSION_DENIED_PREFIX) || err.starts_with(HTTP_PERMISSION_DENIED_PREFIX)
}

fn is_normalized_owner_only(raw: &str) -> bool {
    let Ok(norm) = normalize_tag(raw) else {
        return false;
    };
    let bare = norm.strip_prefix("visibility:").unwrap_or(&norm);
    matches!(bare, "owner_only" | "owner-only")
}

fn is_people_only_tag(tag: &str) -> bool {
    let t = tag.trim();
    t.eq_ignore_ascii_case("audience:people")
        || t.eq_ignore_ascii_case("audience:humans")
        || t.eq_ignore_ascii_case("side_chat")
}

fn is_people_only_node(node: &Node) -> bool {
    if node.tags.iter().any(|t| is_people_only_tag(t)) {
        return true;
    }
    if node.body.get("audience").and_then(Value::as_str).is_some_and(|a| {
        let a = a.trim();
        a.eq_ignore_ascii_case("people")
            || a.eq_ignore_ascii_case("humans")
            || a.eq_ignore_ascii_case("side_chat")
    }) {
        return true;
    }
    node.body
        .get("tags")
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().filter_map(Value::as_str).any(is_people_only_tag))
}

/// Returns `true` when `node` may be viewed by `caller_principal` (`agent:<id>`).
///
/// Mirrors Store read-policy visibility gates (`owner_only`, `private`/`self`,
/// and people-only side-chat) via [`node_visibility_markers`] so shared direct
/// `StoreBackend` deployments enforce the same isolation as `HttpStoreBackend`.
pub(crate) fn is_node_visible_to_agent(node: &Node, caller_principal: &str) -> bool {
    if node.deleted {
        return false;
    }
    let markers = node_visibility_markers(&node.tags, &node.body);
    if markers
        .iter()
        .any(|m| m == "owner_only" || is_normalized_owner_only(m))
    {
        return false;
    }
    if markers.iter().any(|m| m == "private" || m == "self")
        && node.owner.trim() != caller_principal
    {
        return false;
    }
    if is_people_only_node(node) {
        return false;
    }
    true
}

fn is_channel_visible_cached(
    store: &dyn StoreBackend,
    slug: &str,
    caller_principal: &str,
    cache: &mut BTreeMap<String, bool>,
) -> Result<bool, String> {
    if let Some(&cached) = cache.get(slug) {
        return Ok(cached);
    }
    let visible = match store.node_get(&format!("{CHANNEL_TAG_PREFIX}{slug}")) {
        Ok(Some(ch_node)) if !ch_node.deleted && ch_node.has_tag(TAG_CHANNEL) => {
            is_node_visible_to_agent(&ch_node, caller_principal)
        }
        Ok(_) => true,
        Err(e) if is_permission_denied_err(&e) => false,
        Err(e) => return Err(e),
    };
    cache.insert(slug.to_string(), visible);
    Ok(visible)
}

fn require_visible_channel(
    store: &dyn StoreBackend,
    slug: &str,
    caller_principal: &str,
    cache: &mut BTreeMap<String, bool>,
) -> Result<(), String> {
    if is_channel_visible_cached(store, slug, caller_principal, cache)? {
        Ok(())
    } else {
        Err(OPAQUE_PERMISSION_DENIED.to_string())
    }
}

fn is_node_and_channel_visible(
    store: &dyn StoreBackend,
    node: &Node,
    caller_principal: &str,
    channel_cache: &mut BTreeMap<String, bool>,
) -> Result<bool, String> {
    if !is_node_visible_to_agent(node, caller_principal) {
        return Ok(false);
    }
    if let Some(ch) = node_channel(node) {
        if !is_channel_visible_cached(store, &ch, caller_principal, channel_cache)? {
            return Ok(false);
        }
    }
    for tag in &node.tags {
        if let Some(raw_slug) = tag.strip_prefix(CHANNEL_TAG_PREFIX) {
            if let Ok(slug) = normalize_channel_slug(raw_slug) {
                if !is_channel_visible_cached(store, &slug, caller_principal, channel_cache)? {
                    return Ok(false);
                }
            }
        }
    }
    Ok(true)
}

fn require_visible_node_matching<F>(
    store: &dyn StoreBackend,
    id: &str,
    caller_principal: &str,
    channel_cache: &mut BTreeMap<String, bool>,
    pred: F,
) -> Result<Node, String>
where
    F: FnOnce(&Node) -> bool,
{
    let node = match store.node_get(id) {
        Ok(Some(n)) => n,
        Ok(None) => return Err(OPAQUE_PERMISSION_DENIED.to_string()),
        Err(e) if is_permission_denied_err(&e) => return Err(OPAQUE_PERMISSION_DENIED.to_string()),
        Err(e) => return Err(e),
    };
    if pred(&node) && is_node_and_channel_visible(store, &node, caller_principal, channel_cache)? {
        Ok(node)
    } else {
        Err(OPAQUE_PERMISSION_DENIED.to_string())
    }
}

fn require_visible_thread_node(
    store: &dyn StoreBackend,
    id: &str,
    caller_principal: &str,
    channel_cache: &mut BTreeMap<String, bool>,
) -> Result<Node, String> {
    require_visible_node_matching(store, id, caller_principal, channel_cache, |n| {
        is_chat_msg(n) || n.has_tag("branch")
    })
}

fn require_visible_thread_and_root(
    store: &dyn StoreBackend,
    id: &str,
    caller_principal: &str,
    channel_cache: &mut BTreeMap<String, bool>,
) -> Result<(String, Node), String> {
    let target = require_visible_thread_node(store, id, caller_principal, channel_cache)?;
    let root_id = resolve_thread_root(store, id).unwrap_or_else(|| id.to_string());
    if root_id == id {
        Ok((root_id, target))
    } else {
        let root = require_visible_thread_node(store, &root_id, caller_principal, channel_cache)?;
        Ok((root_id, root))
    }
}

fn require_visible_task_node(
    store: &dyn StoreBackend,
    id: &str,
    caller_principal: &str,
    channel_cache: &mut BTreeMap<String, bool>,
) -> Result<Node, String> {
    require_visible_node_matching(store, id, caller_principal, channel_cache, |n| {
        n.has_tag(NODE_KIND_TASK)
    })
}

fn validate_external_task_tags(tags: &[String]) -> Result<(), String> {
    let rules = host_protected_writes_rules();
    for raw in tags {
        let norm = normalize_tag(raw)?;
        if rules
            .protected_node_tags
            .iter()
            .any(|t| t.eq_ignore_ascii_case(&norm))
            || rules
                .protected_tag_prefixes
                .iter()
                .any(|p| !p.is_empty() && norm.starts_with(&p.to_ascii_lowercase()))
        {
            return Err(format!(
                "{PERMISSION_DENIED_PREFIX}tag '{norm}' is protected and cannot be set via external MCP"
            ));
        }
        if matches!(norm.as_str(), TAG_ACTOR | TAG_AGENT | TAG_STATE | TAG_CHANNEL | "human") {
            return Err(format!(
                "{PERMISSION_DENIED_PREFIX}reserved tag '{norm}' cannot be attached to a task"
            ));
        }
        if norm.starts_with("status:")
            || norm.starts_with("priority:")
            || norm.starts_with(CHANNEL_TAG_PREFIX)
        {
            return Err(format!(
                "{PERMISSION_DENIED_PREFIX}tag '{norm}' cannot be set in tags; use the dedicated status, priority, or channel field"
            ));
        }
    }
    Ok(())
}

fn is_mention_lead_blocked(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'+' | b'/' | b'@' | b':')
}

fn is_mention_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
}

/// Returns `true` when `text` contains a bare prose `@<bare>` or `@agent:<bare>` mention,
/// ignoring backtick-delimited inline/fenced code spans, email/URL-like prefixes, and
/// longer identifier suffixes (`@muse-a` does not match `@muse-ab` or `@muse-a-2`).
pub(crate) fn text_mentions_agent(text: &str, bare_name: &str) -> bool {
    if bare_name.is_empty() || !text.contains('@') {
        return false;
    }
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let mut ticks = 0;
            while i + ticks < bytes.len() && bytes[i + ticks] == b'`' {
                ticks += 1;
            }
            let mut j = i + ticks;
            let mut closed = false;
            while j < bytes.len() {
                if bytes[j] == b'`' {
                    let mut run = 0;
                    while j + run < bytes.len() && bytes[j + run] == b'`' {
                        run += 1;
                    }
                    if run == ticks || (ticks >= 3 && run >= ticks) {
                        i = j + run;
                        closed = true;
                        break;
                    }
                    j += run;
                } else {
                    j += 1;
                }
            }
            if !closed {
                if ticks >= 3 {
                    break;
                }
                i += ticks;
            }
            continue;
        }
        if bytes[i] == b'@' && (i == 0 || !is_mention_lead_blocked(bytes[i - 1])) {
            let mut start = i + 1;
            if bytes.len() >= start + 6 && bytes[start..start + 6].eq_ignore_ascii_case(b"agent:") {
                start += 6;
            }
            let mut end = start;
            while end < bytes.len() && is_mention_ident_byte(bytes[end]) {
                end += 1;
            }
            if end > start {
                let candidate = &text[start..end];
                let trailing_colon = bytes.get(end) == Some(&b':')
                    && bytes.get(end + 1).is_some_and(|b| b.is_ascii_alphanumeric());
                if !trailing_colon && candidate.eq_ignore_ascii_case(bare_name) {
                    return true;
                }
            }
            i = end.max(i + 1);
            continue;
        }
        i += 1;
    }
    false
}

fn matches_actor_ref(raw: &str, principal: &str, bare_name: &str) -> bool {
    let t = raw.trim().trim_start_matches('@');
    t.eq_ignore_ascii_case(principal) || t.eq_ignore_ascii_case(bare_name)
}

fn value_array_targets_actor(val: Option<&Value>, principal: &str, bare_name: &str) -> bool {
    val.and_then(Value::as_array).is_some_and(|arr| {
        arr.iter()
            .filter_map(Value::as_str)
            .any(|s| matches_actor_ref(s, principal, bare_name))
    })
}

fn message_text(node: &Node) -> &str {
    node.body
        .get("text")
        .or_else(|| node.body.get("body"))
        .or_else(|| node.body.get("content"))
        .and_then(Value::as_str)
        .unwrap_or("")
}

fn message_author(node: &Node) -> &str {
    node.body
        .get("author")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| node.owner.trim())
}

fn message_thread_id(node: &Node) -> String {
    node.body
        .get("thread_id")
        .or_else(|| node.body.get(EDGE_REPLIES_TO))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            node.tags
                .iter()
                .find_map(|t| t.strip_prefix("thread:"))
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(|| node.id.clone())
}

fn project_message(node: &Node, seq: Option<u64>) -> Value {
    let content = redact_uri_passwords_in_text(message_text(node));
    let channel = node_channel(node).unwrap_or_else(|| MAIN_CHANNEL.to_string());
    let created_at = node
        .body
        .get("created_at")
        .and_then(Value::as_i64)
        .unwrap_or(node.updated_at);
    let to: Vec<String> = node
        .body
        .get("to")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    let mut obj = json!({
        "id": node.id,
        "thread_id": message_thread_id(node),
        "channel": channel,
        "author": message_author(node),
        "content": content,
        "created_at": created_at,
        "to": to,
        "tags": node.tags,
    });
    if let Some(s) = seq {
        obj["seq"] = json!(s);
    }
    obj
}

fn project_task(node: &Node) -> Value {
    let mut body = node.body.clone();
    redact_json_uri_passwords_in_place(&mut body);
    json!({
        "id": node.id,
        "owner": node.owner,
        "tags": node.tags,
        "version": node.version,
        "updated_at": node.updated_at,
        "body": body,
    })
}

fn project_agent(node: &Node, now_ms: i64, stale_secs: u64) -> (bool, bool, String, Value) {
    let short_id = node
        .id
        .strip_prefix("agent:")
        .unwrap_or(&node.id)
        .to_string();
    let spec = node.body.get("spec");
    let meta = node.body.get("meta");
    let display_name = spec
        .and_then(|s| s.get("display_name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&short_id)
        .to_string();
    let role = node
        .tags
        .iter()
        .find_map(|t| t.strip_prefix(TAG_ROLE_PREFIX))
        .or_else(|| spec.and_then(|s| s.get("role")).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let model = spec
        .and_then(|s| s.get("model"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let runtime = spec
        .and_then(|s| s.get("runtime"))
        .and_then(Value::as_str)
        .or_else(|| node.tags.iter().find_map(|t| t.strip_prefix(TAG_RUNTIME_PREFIX)))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let capabilities: Vec<String> = spec
        .and_then(|s| s.get("capabilities"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    let retired = node.has_tag(TAG_RETIRED)
        || meta
            .and_then(|m| m.get("retired"))
            .and_then(Value::as_bool)
            == Some(true);
    let offline = node.has_tag(TAG_OFFLINE)
        || meta
            .and_then(|m| m.get("offline"))
            .and_then(Value::as_bool)
            == Some(true);
    let last_ms = node
        .body
        .get("heartbeat_ms")
        .and_then(Value::as_i64)
        .unwrap_or(node.updated_at);
    let age_secs = if last_ms <= 0 || now_ms <= last_ms {
        0
    } else {
        (now_ms - last_ms) as u64 / 1000
    };
    let stale = last_ms <= 0 || age_secs > stale_secs;
    let online = !offline && !retired && !stale;
    let val = json!({
        "id": short_id,
        "actor_id": node.id,
        "display_name": display_name,
        "role": role,
        "model": model,
        "runtime": runtime,
        "online": online,
        "capabilities": capabilities,
    });
    (online, retired, short_id, val)
}

fn clamp_offset(raw: Option<&Value>) -> usize {
    raw.and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .map(|n| n.min(MAX_OFFSET))
        .unwrap_or(0)
}

/// Clamps `wait_for_reply`'s `timeout_secs` argument to `1..=60` (default `30`).
pub(crate) fn clamp_wait_timeout_secs(raw: Option<&Value>) -> u64 {
    match raw.and_then(Value::as_i64) {
        Some(n) if n <= 0 => MIN_WAIT_TIMEOUT_SECS,
        Some(n) => (n as u64).clamp(MIN_WAIT_TIMEOUT_SECS, MAX_WAIT_TIMEOUT_SECS),
        None => match raw.and_then(Value::as_u64) {
            Some(n) => n.clamp(MIN_WAIT_TIMEOUT_SECS, MAX_WAIT_TIMEOUT_SECS),
            None => DEFAULT_WAIT_TIMEOUT_SECS,
        },
    }
}

// ---------------------------------------------------------------------------
// Inbox / thread event scanning
// ---------------------------------------------------------------------------

pub(crate) struct ScanRequest<'a> {
    pub caller: &'a Caller,
    pub bare_name: &'a str,
    pub cursor_state_id: &'a str,
    pub thread_id: Option<&'a str>,
    pub since_seq: Option<u64>,
    pub limit: usize,
    pub mark_read: bool,
}

pub(crate) struct ScanOutcome {
    pub previous_cursor: u64,
    pub cursor: u64,
    pub has_more: bool,
    pub messages: Vec<Value>,
}

fn candidate_message_ids(ev: &StoreEvent, principal: &str, include_wakes: bool) -> Vec<String> {
    let mut out = Vec::new();
    let push = |out: &mut Vec<String>, raw: Option<&str>| {
        if let Some(id) = raw.map(str::trim).filter(|s| !s.is_empty()) {
            let id = id.strip_prefix("node:").unwrap_or(id);
            if !id.is_empty() && !out.iter().any(|x| x == id) {
                out.push(id.to_string());
            }
        }
    };
    match ev.kind.as_str() {
        "node.put" => push(&mut out, Some(&ev.target)),
        "message" => {
            push(
                &mut out,
                ev.payload.get("message_id").and_then(Value::as_str),
            );
            push(&mut out, ev.payload.get("id").and_then(Value::as_str));
        }
        k if include_wakes && k == EVENT_WAKE_DELIVER && ev.target.trim() == principal => {
            push(
                &mut out,
                ev.payload.get("message_id").and_then(Value::as_str),
            );
            push(&mut out, ev.payload.get("node_id").and_then(Value::as_str));
            if let Some(items) = ev.payload.get("items").and_then(Value::as_array) {
                for it in items {
                    push(&mut out, it.get("message_id").and_then(Value::as_str));
                    push(&mut out, it.get("node_id").and_then(Value::as_str));
                }
            }
        }
        _ => {}
    }
    out
}

fn is_reply_to_actor_thread(
    store: &dyn StoreBackend,
    node: &Node,
    principal: &str,
    bare_name: &str,
    owner_cache: &mut BTreeMap<String, bool>,
) -> bool {
    let parent = message_thread_id(node);
    if parent == node.id {
        return false;
    }
    let mut check_id = |id: &str| -> bool {
        if let Some(&cached) = owner_cache.get(id) {
            return cached;
        }
        let owned = store
            .node_get(id)
            .ok()
            .flatten()
            .filter(|n| !n.deleted)
            .is_some_and(|n| {
                matches_actor_ref(&n.owner, principal, bare_name)
                    || matches_actor_ref(message_author(&n), principal, bare_name)
            });
        owner_cache.insert(id.to_string(), owned);
        owned
    };
    if check_id(&parent) {
        return true;
    }
    resolve_thread_root(store, &parent).is_some_and(|root| root != node.id && check_id(&root))
}

fn is_message_addressed_to(
    store: &dyn StoreBackend,
    ev: &StoreEvent,
    node: &Node,
    principal: &str,
    bare_name: &str,
    owner_cache: &mut BTreeMap<String, bool>,
) -> bool {
    if ev.kind == EVENT_WAKE_DELIVER && ev.target.trim() == principal {
        return true;
    }
    if ev.kind == "message" && matches_actor_ref(&ev.target, principal, bare_name) {
        return true;
    }
    for key in ["to", "notify", "agents_to_notify"] {
        if value_array_targets_actor(node.body.get(key), principal, bare_name)
            || value_array_targets_actor(ev.payload.get(key), principal, bare_name)
        {
            return true;
        }
    }
    if text_mentions_agent(message_text(node), bare_name) {
        return true;
    }
    is_reply_to_actor_thread(store, node, principal, bare_name, owner_cache)
}

fn node_belongs_to_thread(
    store: &dyn StoreBackend,
    node: &Node,
    target_tid: &str,
    target_root: &str,
) -> bool {
    let tid = message_thread_id(node);
    if node.id == target_tid
        || node.id == target_root
        || tid == target_tid
        || tid == target_root
    {
        return true;
    }
    resolve_thread_root(store, &node.id)
        .is_some_and(|root| root == target_tid || root == target_root)
}

pub(crate) fn scan_messages(
    store: &dyn StoreBackend,
    req: &ScanRequest<'_>,
) -> Result<ScanOutcome, String> {
    let principal = req.caller.principal.as_str();
    ensure_mcp_actor_active(store, principal)?;
    let state_id = req.cursor_state_id;
    let persisted = if req.since_seq.is_none() {
        load_cursor_state(store, state_id)?.unwrap_or_default()
    } else {
        McpCursorState::default()
    };

    let mut channel_cache: BTreeMap<String, bool> = BTreeMap::new();
    let thread_scope = if let Some(tid) = req.thread_id {
        let (root, _) =
            require_visible_thread_and_root(store, tid, principal, &mut channel_cache)?;
        Some((tid.to_string(), root))
    } else {
        None
    };

    let start_cursor = match req.since_seq {
        Some(seq) => seq,
        None => match thread_scope.as_ref() {
            Some((_, root)) => persisted
                .thread_cursors
                .get(root)
                .copied()
                .unwrap_or(persisted.inbox_cursor),
            None => persisted.inbox_cursor,
        },
    };

    let mut seen_ids: BTreeSet<String> =
        if req.since_seq.is_none() && thread_scope.is_none() {
            persisted.recent_inbox_ids.iter().cloned().collect()
        } else {
            BTreeSet::new()
        };
    let mut newly_seen: Vec<String> = Vec::new();
    let mut owner_cache: BTreeMap<String, bool> = BTreeMap::new();
    let mut node_cache: BTreeMap<String, Option<Node>> = BTreeMap::new();
    let mut messages = Vec::new();
    let mut cursor = start_cursor;
    let mut persist_cursor = start_cursor;
    let mut has_more = false;
    let include_wakes = thread_scope.is_none();

    'pages: for page in 0..MAX_EVENT_SCAN_PAGES {
        let batch = store.events_since(cursor, Some(EVENT_SCAN_BATCH))?;
        if batch.is_empty() {
            break;
        }
        let full = batch.len() >= EVENT_SCAN_BATCH;
        let prev_cursor = cursor;
        for ev in batch {
            if ev.seq <= cursor {
                continue;
            }
            let target_trimmed = ev.target.trim();
            let is_housekeeping = matches!(
                ev.kind.as_str(),
                "node.put" | "node.tags_added" | "node.tags_removed"
            ) && (target_trimmed.starts_with("state:")
                || target_trimmed.starts_with("agent:")
                || target_trimmed.starts_with("lease:"));
            if is_housekeeping {
                cursor = ev.seq;
                continue;
            }
            let cands = candidate_message_ids(&ev, principal, include_wakes);
            let mut matched_in_event: Vec<(String, Value)> = Vec::new();
            for mid in cands {
                if seen_ids.contains(&mid)
                    || mid.starts_with("state:")
                    || mid.starts_with("agent:")
                    || mid.starts_with("human:")
                    || mid.starts_with("lease:")
                    || mid.starts_with("store:")
                    || mid.starts_with("inbox:")
                {
                    continue;
                }
                let node_opt = if let Some(cached) = node_cache.get(&mid) {
                    cached.clone()
                } else {
                    let fetched = match store.node_get(&mid) {
                        Ok(n) => n,
                        Err(e) if is_permission_denied_err(&e) => None,
                        Err(e) => return Err(e),
                    };
                    node_cache.insert(mid.clone(), fetched.clone());
                    fetched
                };
                let Some(node) = node_opt else {
                    continue;
                };
                if !is_chat_msg(&node)
                    || !is_node_and_channel_visible(store, &node, principal, &mut channel_cache)?
                {
                    continue;
                }
                let root_tid = message_thread_id(&node);
                if root_tid != node.id && thread_scope.is_none() {
                    let root_opt = if let Some(cached) = node_cache.get(&root_tid) {
                        cached.clone()
                    } else {
                        let fetched = match store.node_get(&root_tid) {
                            Ok(n) => n,
                            Err(e) if is_permission_denied_err(&e) => None,
                            Err(e) => return Err(e),
                        };
                        node_cache.insert(root_tid.clone(), fetched.clone());
                        fetched
                    };
                    if let Some(ref root_node) = root_opt {
                        if !is_node_and_channel_visible(
                            store,
                            root_node,
                            principal,
                            &mut channel_cache,
                        )? {
                            continue;
                        }
                    }
                }
                if matches_actor_ref(&node.owner, principal, req.bare_name)
                    || matches_actor_ref(message_author(&node), principal, req.bare_name)
                {
                    continue;
                }
                let matched = match thread_scope.as_ref() {
                    Some((tid, root)) => node_belongs_to_thread(store, &node, tid, root),
                    None => is_message_addressed_to(
                        store,
                        &ev,
                        &node,
                        principal,
                        req.bare_name,
                        &mut owner_cache,
                    ),
                };
                if matched {
                    matched_in_event.push((mid, project_message(&node, Some(ev.seq))));
                }
            }
            if !matched_in_event.is_empty() && messages.len() >= req.limit {
                has_more = true;
                break 'pages;
            }
            let mut truncated_event = false;
            for (mid, proj) in matched_in_event {
                if messages.len() >= req.limit {
                    truncated_event = true;
                    break;
                }
                seen_ids.insert(mid.clone());
                newly_seen.push(mid);
                messages.push(proj);
            }
            if truncated_event {
                // Coalesced wake.deliver held more items than remaining `limit`; keep
                // `cursor` before `ev.seq` and rely on `recent_inbox_ids` to skip returned ones.
                has_more = true;
                break 'pages;
            }
            cursor = ev.seq;
            persist_cursor = ev.seq;
        }
        if !full || cursor == prev_cursor {
            break;
        }
        if page + 1 == MAX_EVENT_SCAN_PAGES {
            has_more = true;
        }
    }

    // When a full scan window ends with more events pending (e.g. >= 2,048 housekeeping
    // heartbeats), persist `cursor` so `check_messages` and `wait_for_reply` advance past
    // the wall (at most 1 write per window) without self-amplifying when `!has_more`.
    if has_more && cursor > persist_cursor {
        persist_cursor = cursor;
    }

    if req.mark_read && (persist_cursor > start_cursor || !newly_seen.is_empty()) {
        let root_key = thread_scope.as_ref().map(|(_, r)| r.clone());
        save_cursor_state(store, req.caller, state_id, |st, _| match root_key.as_ref() {
            Some(root) => {
                let entry = st.thread_cursors.entry(root.clone()).or_insert(0);
                *entry = (*entry).max(persist_cursor);
                prune_thread_cursors(&mut st.thread_cursors);
            }
            None => {
                st.inbox_cursor = st.inbox_cursor.max(persist_cursor);
                push_recent_ids(&mut st.recent_inbox_ids, &newly_seen);
            }
        })?;
    }

    Ok(ScanOutcome {
        previous_cursor: start_cursor,
        cursor,
        has_more,
        messages,
    })
}

// ---------------------------------------------------------------------------
// Tool registry (11 strictly-scoped Store messaging & task tools)
// ---------------------------------------------------------------------------

pub(crate) fn build_external_tool_registry(
    poll_interval: Duration,
    agent_stale_secs: u64,
    session_mode: McpSessionMode,
) -> McpToolRegistry {
    register_bridge_node_kinds();
    let reg = McpToolRegistry::empty();
    for mut spec in external_tool_specs(poll_interval, agent_stale_secs, session_mode) {
        attach_session_id_contract(&mut spec, session_mode);
        reg.register(spec)
            .expect("valid external-agent MCP tool spec");
    }
    reg
}

fn attach_session_id_contract(spec: &mut McpToolSpec, session_mode: McpSessionMode) {
    let (prop_desc, suffix) = match session_mode {
        McpSessionMode::Dynamic => (
            "Optional RFC 9562 session UUID (e.g. UUIDv4 or UUIDv7). Reuse your active \
             session_id UUID (returned by initialize and every tool response) to continue \
             the same Impromptu agent identity, threads, and inbox cursor. Pass a brand-new \
             UUID (or open a fresh MCP connection without Mcp-Session-Id) whenever starting \
             an unrelated conversation or wanting a fresh Impromptu agent session.",
            " Accepts optional session_id UUID (reuse to continue the same agent identity, \
             threads, and inbox cursor; pass a new UUID for a fresh agent session); \
             responses echo active session_id and agent_id.",
        ),
        McpSessionMode::Static => (
            "Optional RFC 9562 session UUID (e.g. UUIDv4 or UUIDv7). Reuse your active \
             session_id UUID (returned by initialize and every tool response) to continue \
             the same inbox cursor session, or pass a brand-new UUID (or open a fresh MCP \
             connection without Mcp-Session-Id) for a fresh inbox cursor session \
             (static-agent mode keeps the pinned agent_id).",
            " Accepts optional session_id UUID (reuse to continue the same inbox cursor; \
             pass a new UUID for a fresh cursor session under the pinned agent_id); \
             responses echo active session_id and agent_id.",
        ),
    };
    if let Some(props) = spec
        .input_schema
        .get_mut("properties")
        .and_then(Value::as_object_mut)
    {
        props.insert(
            SESSION_ID_ARG.into(),
            json!({
                "type": ["string", "null"],
                "format": "uuid",
                "pattern": SESSION_UUID_PATTERN,
                "description": prop_desc,
            }),
        );
    }
    spec.description.push_str(suffix);
}

fn external_tool_specs(
    poll_interval: Duration,
    agent_stale_secs: u64,
    session_mode: McpSessionMode,
) -> Vec<McpToolSpec> {
    vec![
        list_agents_tool(agent_stale_secs),
        list_channels_tool(),
        read_channel_tool(),
        read_thread_tool(),
        post_message_tool(),
        reply_thread_tool(),
        check_messages_tool(session_mode),
        wait_for_reply_tool(poll_interval, session_mode),
        create_task_tool(),
        list_tasks_tool(),
        get_task_tool(),
    ]
}

fn list_agents_tool(agent_stale_secs: u64) -> McpToolSpec {
    McpToolSpec::new_blocking(
        "list_agents",
        EXTERNAL_CAP_MESSAGING,
        "List agents registered in the Impromptu Store with display name, role, model, runtime, online presence, and capabilities.",
        DoorClass::Read,
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "online_only": { "type": ["boolean", "null"], "description": "Return only currently online agents." },
                "include_retired": { "type": ["boolean", "null"], "description": "Include retired agents (default false)." },
                "limit": { "type": ["integer", "null"], "minimum": 1, "maximum": 200 }
            }
        }),
        move |ctx, args| {
            let limit = clamp_limit(args.get("limit"));
            let online_only = args.get("online_only").and_then(Value::as_bool).unwrap_or(false);
            let include_retired = args
                .get("include_retired")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let now_ms = ctx.store.now_ms();
            let nodes = ctx.store.node_query(NodeQuery {
                tags: vec![TAG_ACTOR.into(), TAG_AGENT.into()],
                limit: Some(MAX_THREAD_SCAN_NODES),
                ..Default::default()
            })?;
            let mut rows: Vec<(bool, String, Value)> = nodes
                .iter()
                .filter(|n| is_node_visible_to_agent(n, &ctx.caller.principal))
                .map(|n| project_agent(n, now_ms, agent_stale_secs))
                .filter(|(online, retired, _, _)| {
                    (!online_only || *online) && (include_retired || !*retired)
                })
                .map(|(online, _, id, val)| (online, id, val))
                .collect();
            rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
            rows.truncate(limit);
            let agents: Vec<Value> = rows.into_iter().map(|(_, _, v)| v).collect();
            Ok(json!({ "count": agents.len(), "agents": agents }))
        },
    )
    .expect("list_agents")
}

fn list_channels_tool() -> McpToolSpec {
    McpToolSpec::new_blocking(
        "list_channels",
        EXTERNAL_CAP_MESSAGING,
        "List chat channels available in the Impromptu Store.",
        DoorClass::Read,
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "limit": { "type": ["integer", "null"], "minimum": 1, "maximum": 200 }
            }
        }),
        |ctx, args| {
            let limit = clamp_limit(args.get("limit"));
            let principal = ctx.caller.principal.as_str();
            let mut channels: BTreeMap<String, Value> = BTreeMap::new();
            let mut hidden_channels: BTreeSet<String> = BTreeSet::new();

            for node in ctx.store.node_query(NodeQuery {
                tags: vec![TAG_CHANNEL.into()],
                limit: Some(MAX_THREAD_SCAN_NODES),
                ..Default::default()
            })? {
                let Some(raw_slug) = node.id.strip_prefix(CHANNEL_TAG_PREFIX) else {
                    continue;
                };
                let Ok(slug) = normalize_channel_slug(raw_slug) else {
                    continue;
                };
                if !is_node_visible_to_agent(&node, principal) {
                    hidden_channels.insert(slug);
                    continue;
                }
                if node.has_tag(TAG_PLUGIN_CHANNEL) || slug.starts_with(PLUGIN_CHANNEL_PREFIX) {
                    let enabled = node.body.get("enabled").and_then(Value::as_bool).unwrap_or(false);
                    let show = node
                        .body
                        .get("show_in_chat")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let visible = node.body.get("visible").and_then(Value::as_bool).unwrap_or(true);
                    if !(enabled && show && visible) {
                        hidden_channels.insert(slug);
                        continue;
                    }
                }
                let label = node
                    .body
                    .get("label")
                    .or_else(|| node.body.get("name"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&slug)
                    .to_string();
                let description = redact_uri_passwords_in_text(
                    node.body
                        .get("description")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .unwrap_or(""),
                );
                channels.insert(
                    slug.clone(),
                    json!({
                        "name": slug,
                        "id": format!("{CHANNEL_TAG_PREFIX}{slug}"),
                        "label": label,
                        "description": description,
                    }),
                );
            }

            if let Ok(counts) = ctx.store.tag_counts(Some(CHANNEL_TAG_PREFIX)) {
                for tc in counts {
                    if tc.count == 0 {
                        continue;
                    }
                    let Some(raw_slug) = tc.tag.strip_prefix(CHANNEL_TAG_PREFIX) else {
                        continue;
                    };
                    let Ok(slug) = normalize_channel_slug(raw_slug) else {
                        continue;
                    };
                    if slug.starts_with(PLUGIN_CHANNEL_PREFIX)
                        || hidden_channels.contains(&slug)
                        || channels.contains_key(&slug)
                    {
                        continue;
                    }
                    let has_visible = ctx
                        .store
                        .node_query(NodeQuery {
                            tags: vec![format!("{CHANNEL_TAG_PREFIX}{slug}")],
                            limit: Some(32),
                            ..Default::default()
                        })?
                        .iter()
                        .any(|n| is_node_visible_to_agent(n, principal));
                    if !has_visible {
                        continue;
                    }
                    channels.insert(
                        slug.clone(),
                        json!({
                            "name": slug,
                            "id": format!("{CHANNEL_TAG_PREFIX}{slug}"),
                            "label": slug,
                            "description": "",
                        }),
                    );
                }
            }

            if !hidden_channels.contains(MAIN_CHANNEL) {
                channels.entry(MAIN_CHANNEL.to_string()).or_insert_with(|| {
                    json!({
                        "name": MAIN_CHANNEL,
                        "id": format!("{CHANNEL_TAG_PREFIX}{MAIN_CHANNEL}"),
                        "label": MAIN_CHANNEL,
                        "description": "",
                    })
                });
            }

            let mut out = Vec::with_capacity(channels.len().min(limit));
            if let Some(main) = channels.remove(MAIN_CHANNEL) {
                out.push(main);
            }
            for (_, val) in channels {
                if out.len() >= limit {
                    break;
                }
                out.push(val);
            }
            out.truncate(limit);
            Ok(json!({ "count": out.len(), "channels": out }))
        },
    )
    .expect("list_channels")
}

fn read_channel_tool() -> McpToolSpec {
    McpToolSpec::new_blocking(
        "read_channel",
        EXTERNAL_CAP_MESSAGING,
        "Read messages in a Store channel in chronological order with bounded pagination.",
        DoorClass::Read,
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "channel": { "type": ["string", "null"], "description": "Channel name (default 'main')." },
                "limit": { "type": ["integer", "null"], "minimum": 1, "maximum": 200 },
                "offset": { "type": ["integer", "null"], "minimum": 0, "maximum": 10000 },
                "top_level_only": { "type": ["boolean", "null"], "description": "Exclude thread replies and return only root posts." },
                "after_id": { "type": ["string", "null"], "description": "Return only messages strictly after this message ID." }
            }
        }),
        |ctx, args| {
            let channel = match opt_non_empty_str(args.get("channel")) {
                Some(raw) => normalize_channel_slug(&raw)?,
                None => MAIN_CHANNEL.to_string(),
            };
            let limit = clamp_limit(args.get("limit"));
            let offset = clamp_offset(args.get("offset"));
            let top_level_only = args
                .get("top_level_only")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let after_id = opt_non_empty_str(args.get("after_id"))
                .map(|r| clean_node_id("after_id", &r))
                .transpose()?;
            let principal = ctx.caller.principal.as_str();

            let mut channel_cache = BTreeMap::new();
            require_visible_channel(ctx.store.as_ref(), &channel, principal, &mut channel_cache)?;

            let mut by_id: BTreeMap<String, Node> = BTreeMap::new();
            let channel_tag = format!("{CHANNEL_TAG_PREFIX}{channel}");
            for kind in [NODE_KIND_MESSAGE, TAG_POST] {
                for n in ctx.store.node_query(NodeQuery {
                    tags: vec![kind.to_string(), channel_tag.clone()],
                    limit: Some(MAX_THREAD_SCAN_NODES),
                    ..Default::default()
                })? {
                    if is_chat_msg(&n)
                        && node_channel(&n).as_deref().unwrap_or(MAIN_CHANNEL) == channel
                        && (!top_level_only || message_thread_id(&n) == n.id)
                        && is_node_and_channel_visible(
                            ctx.store.as_ref(),
                            &n,
                            principal,
                            &mut channel_cache,
                        )?
                    {
                        by_id.insert(n.id.clone(), n);
                    }
                }
            }
            // Legacy untagged #main messages lack `channel:main`; query them only after
            // tagged #main messages so busy sibling channels cannot crowd #main out.
            if channel == MAIN_CHANNEL && by_id.len() < MAX_THREAD_SCAN_NODES {
                for kind in [NODE_KIND_MESSAGE, TAG_POST] {
                    if by_id.len() >= MAX_THREAD_SCAN_NODES {
                        break;
                    }
                    for n in ctx.store.node_query(NodeQuery {
                        tags: vec![kind.to_string()],
                        limit: Some(MAX_THREAD_SCAN_NODES),
                        ..Default::default()
                    })? {
                        if by_id.len() >= MAX_THREAD_SCAN_NODES {
                            break;
                        }
                        if !by_id.contains_key(&n.id)
                            && is_chat_msg(&n)
                            && node_channel(&n).as_deref().unwrap_or(MAIN_CHANNEL) == MAIN_CHANNEL
                            && (!top_level_only || message_thread_id(&n) == n.id)
                            && is_node_and_channel_visible(
                                ctx.store.as_ref(),
                                &n,
                                principal,
                                &mut channel_cache,
                            )?
                        {
                            by_id.insert(n.id.clone(), n);
                        }
                    }
                }
            }

            let mut msgs: Vec<Node> = by_id.into_values().collect();
            msgs.sort_by_key(msg_sort_key);
            if let Some(ref aid) = after_id {
                let pos = msgs
                    .iter()
                    .position(|n| &n.id == aid)
                    .ok_or_else(|| format!("after_id: unknown message '{aid}' in #{channel}"))?;
                msgs.drain(0..=pos);
            }
            let total = msgs.len();
            let page: Vec<Value> = msgs
                .iter()
                .skip(offset)
                .take(limit)
                .map(|n| project_message(n, None))
                .collect();
            let has_more = offset.saturating_add(page.len()) < total;
            Ok(json!({
                "channel": channel,
                "count": page.len(),
                "total": total,
                "offset": offset,
                "has_more": has_more,
                "messages": page,
            }))
        },
    )
    .expect("read_channel")
}

fn read_thread_tool() -> McpToolSpec {
    McpToolSpec::new_blocking(
        "read_thread",
        EXTERNAL_CAP_MESSAGING,
        "Read a thread root message and its replies in chronological order (accepts root or reply ID).",
        DoorClass::Read,
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["thread_id"],
            "properties": {
                "thread_id": { "type": "string", "minLength": 1 },
                "limit": { "type": ["integer", "null"], "minimum": 1, "maximum": 200 },
                "offset": { "type": ["integer", "null"], "minimum": 0, "maximum": 10000 }
            }
        }),
        |ctx, args| {
            let raw_tid = clean_node_id("thread_id", req_arg_str(&args, "thread_id")?)?;
            let limit = clamp_limit(args.get("limit"));
            let offset = clamp_offset(args.get("offset"));
            let principal = ctx.caller.principal.as_str();
            let mut channel_cache = BTreeMap::new();
            let (root_id, root_node) = require_visible_thread_and_root(
                ctx.store.as_ref(),
                &raw_tid,
                principal,
                &mut channel_cache,
            )?;
            let channel = node_channel(&root_node).unwrap_or_else(|| MAIN_CHANNEL.to_string());

            let mut by_id = BTreeMap::new();
            collect_thread_messages(ctx.store.as_ref(), &root_id, &mut by_id)?;
            let mut msgs: Vec<Node> = Vec::with_capacity(by_id.len());
            for n in by_id.into_values() {
                if is_node_and_channel_visible(
                    ctx.store.as_ref(),
                    &n,
                    principal,
                    &mut channel_cache,
                )? {
                    msgs.push(n);
                }
            }
            msgs.sort_by_key(msg_sort_key);
            let total = msgs.len();
            let page: Vec<Value> = msgs
                .iter()
                .skip(offset)
                .take(limit)
                .map(|n| project_message(n, None))
                .collect();
            let has_more = offset.saturating_add(page.len()) < total;
            Ok(json!({
                "thread_id": root_id,
                "channel": channel,
                "count": page.len(),
                "total": total,
                "offset": offset,
                "has_more": has_more,
                "messages": page,
            }))
        },
    )
    .expect("read_thread")
}

fn validate_message_content(args: &Value) -> Result<String, String> {
    let content = req_arg_str(args, "content")?;
    if content.len() > MAX_MESSAGE_CONTENT_BYTES {
        return Err(format!(
            "'content' exceeds maximum of {MAX_MESSAGE_CONTENT_BYTES} bytes"
        ));
    }
    Ok(content.to_string())
}

fn post_message_tool() -> McpToolSpec {
    McpToolSpec::new(
        "post_message",
        EXTERNAL_CAP_MESSAGING,
        "Post a new message thread in a Store channel as your authenticated agent identity. Include @mentions (for example @lead) to wake agents or swarms.",
        DoorClass::TwoWay,
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["content"],
            "properties": {
                "channel": { "type": ["string", "null"], "description": "Target channel name (default 'main')." },
                "content": { "type": "string", "minLength": 1, "maxLength": 65536 },
                "to": {
                    "type": ["array", "null"],
                    "description": "Optional explicit recipient handles (agent:<id>, human:<id>, or role:<id>).",
                    "items": { "type": "string", "minLength": 1 }
                }
            }
        }),
        |ctx, args| async move {
            let text = validate_message_content(&args)?;
            let channel = match opt_non_empty_str(args.get("channel")) {
                Some(raw) => normalize_channel_slug(&raw)?,
                None => MAIN_CHANNEL.to_string(),
            };
            {
                let st = Arc::clone(&ctx.store);
                let ch = channel.clone();
                let principal = ctx.caller.principal.clone();
                crate::run_store_blocking(move || {
                    let mut channel_cache = BTreeMap::new();
                    require_visible_channel(st.as_ref(), &ch, &principal, &mut channel_cache)
                })
                .await?;
            }
            let committed = commit_store_message(
                &ctx,
                StoreMessageInput {
                    text,
                    thread_id: None,
                    node_id: None,
                    channel: Some(channel),
                    to: opt_str_vec(args.get("to")),
                    waiting_on: Vec::new(),
                    waiting_on_explicit: true,
                    decision: None,
                },
            )
            .await?;
            Ok(json!({
                "message_id": committed.message_id,
                "thread_id": committed.thread_id,
                "channel": committed.channel,
                "author": committed.author,
                "seq": committed.head_seq,
            }))
        },
    )
    .expect("post_message")
}

fn reply_thread_tool() -> McpToolSpec {
    McpToolSpec::new(
        "reply_thread",
        EXTERNAL_CAP_MESSAGING,
        "Reply inside an existing Store thread as your authenticated agent identity. Include @mentions (for example @lead) to wake agents or swarms.",
        DoorClass::TwoWay,
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["thread_id", "content"],
            "properties": {
                "thread_id": { "type": "string", "minLength": 1, "description": "Root thread ID or message ID to reply to." },
                "content": { "type": "string", "minLength": 1, "maxLength": 65536 },
                "to": {
                    "type": ["array", "null"],
                    "description": "Optional explicit recipient handles (agent:<id>, human:<id>, or role:<id>).",
                    "items": { "type": "string", "minLength": 1 }
                }
            }
        }),
        |ctx, args| async move {
            let thread_id = clean_node_id("thread_id", req_arg_str(&args, "thread_id")?)?;
            let text = validate_message_content(&args)?;
            {
                let st = Arc::clone(&ctx.store);
                let tid = thread_id.clone();
                let principal = ctx.caller.principal.clone();
                crate::run_store_blocking(move || {
                    let mut channel_cache = BTreeMap::new();
                    let _ = require_visible_thread_and_root(
                        st.as_ref(),
                        &tid,
                        &principal,
                        &mut channel_cache,
                    )?;
                    Ok(())
                })
                .await?;
            }
            let committed = commit_store_message(
                &ctx,
                StoreMessageInput {
                    text,
                    thread_id: Some(thread_id),
                    node_id: None,
                    channel: None,
                    to: opt_str_vec(args.get("to")),
                    waiting_on: Vec::new(),
                    waiting_on_explicit: true,
                    decision: None,
                },
            )
            .await?;
            Ok(json!({
                "message_id": committed.message_id,
                "thread_id": committed.thread_id,
                "channel": committed.channel,
                "author": committed.author,
                "seq": committed.head_seq,
            }))
        },
    )
    .expect("reply_thread")
}

fn check_messages_tool(session_mode: McpSessionMode) -> McpToolSpec {
    McpToolSpec::new_blocking(
        "check_messages",
        EXTERNAL_CAP_MESSAGING,
        "Check unread @mentions, wakes, and replies addressed to your agent (or new replies in a specific thread_id) using a durable Store cursor.",
        DoorClass::Read,
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "thread_id": { "type": ["string", "null"], "description": "Optional thread ID to check without advancing the global inbox cursor." },
                "since_seq": { "type": ["integer", "null"], "minimum": 0, "description": "Optional explicit Store event sequence override (0 scans from start)." },
                "limit": { "type": ["integer", "null"], "minimum": 1, "maximum": 200 },
                "mark_read": { "type": ["boolean", "null"], "description": "Advance the durable cursor to the returned position (default true)." }
            }
        }),
        move |ctx, args| {
            let thread_id = opt_non_empty_str(args.get("thread_id"))
                .map(|r| clean_node_id("thread_id", &r))
                .transpose()?;
            let since_seq = args.get("since_seq").and_then(Value::as_u64);
            let limit = clamp_limit(args.get("limit"));
            let mark_read = args.get("mark_read").and_then(Value::as_bool).unwrap_or(true);
            let cursor_state_id =
                cursor_state_id_for_mode(session_mode, &ctx.caller.principal, &ctx.session_id)?;
            let out = scan_messages(
                ctx.store.as_ref(),
                &ScanRequest {
                    caller: &ctx.caller,
                    bare_name: &ctx.agent_id,
                    cursor_state_id: &cursor_state_id,
                    thread_id: thread_id.as_deref(),
                    since_seq,
                    limit,
                    mark_read,
                },
            )?;
            Ok(json!({
                "agent": ctx.caller.principal,
                "thread_id": thread_id,
                "previous_cursor": out.previous_cursor,
                "cursor": out.cursor,
                "count": out.messages.len(),
                "has_more": out.has_more,
                "messages": out.messages,
            }))
        },
    )
    .expect("check_messages")
}

fn wait_for_reply_tool(poll_interval: Duration, session_mode: McpSessionMode) -> McpToolSpec {
    McpToolSpec::new(
        "wait_for_reply",
        EXTERNAL_CAP_MESSAGING,
        "Long-poll for a new reply in thread_id (or any unread message addressed to your agent when thread_id is omitted). timeout_secs is clamped to 1..=60 (default 30).",
        DoorClass::Read,
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "thread_id": { "type": ["string", "null"], "description": "Thread ID to wait on (omit to wait on your agent inbox)." },
                "since_seq": { "type": ["integer", "null"], "minimum": 0, "description": "Optional Store event sequence to wait after (e.g. seq returned by post_message)." },
                "timeout_secs": { "type": ["integer", "null"], "description": "Maximum seconds to wait; clamped to 1..=60 (default 30)." },
                "limit": { "type": ["integer", "null"], "minimum": 1, "maximum": 200 }
            }
        }),
        move |ctx: McpCallContext, args: Value| async move {
            let thread_id = opt_non_empty_str(args.get("thread_id"))
                .map(|r| clean_node_id("thread_id", &r))
                .transpose()?;
            let mut since_seq = args.get("since_seq").and_then(Value::as_u64);
            let timeout_secs = clamp_wait_timeout_secs(args.get("timeout_secs"));
            let limit = clamp_limit(args.get("limit"));
            let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);
            let interval = poll_interval.max(Duration::from_millis(20));

            let cursor_state_id =
                cursor_state_id_for_mode(session_mode, &ctx.caller.principal, &ctx.session_id)?;
            loop {
                let st = Arc::clone(&ctx.store);
                let caller = ctx.caller.clone();
                let bare = ctx.agent_id.clone();
                let cid = cursor_state_id.clone();
                let tid = thread_id.clone();
                let cur_since = since_seq;
                let out = crate::run_store_blocking(move || {
                    scan_messages(
                        st.as_ref(),
                        &ScanRequest {
                            caller: &caller,
                            bare_name: &bare,
                            cursor_state_id: &cid,
                            thread_id: tid.as_deref(),
                            since_seq: cur_since,
                            limit,
                            mark_read: true,
                        },
                    )
                })
                .await?;

                if !out.messages.is_empty() {
                    return Ok(json!({
                        "agent": ctx.caller.principal,
                        "thread_id": thread_id,
                        "cursor": out.cursor,
                        "timed_out": false,
                        "timeout_secs": timeout_secs,
                        "count": out.messages.len(),
                        "has_more": out.has_more,
                        "messages": out.messages,
                    }));
                }

                if since_seq.is_some() {
                    since_seq = Some(out.cursor);
                }
                if out.has_more && out.cursor > out.previous_cursor {
                    // Drain backlog immediately before sleeping.
                    if tokio::time::Instant::now() < deadline && !ctx.cancel.is_cancelled() {
                        continue;
                    }
                }

                let now = tokio::time::Instant::now();
                if now >= deadline {
                    return Ok(json!({
                        "agent": ctx.caller.principal,
                        "thread_id": thread_id,
                        "cursor": out.cursor,
                        "timed_out": true,
                        "timeout_secs": timeout_secs,
                        "count": 0,
                        "has_more": out.has_more,
                        "messages": [],
                    }));
                }
                let wake_at = (now + interval).min(deadline);
                tokio::select! {
                    biased;
                    _ = ctx.cancel.cancelled() => {
                        return Err("MCP session closed while waiting for reply".into());
                    }
                    _ = tokio::time::sleep_until(wake_at) => {}
                }
            }
        },
    )
    .expect("wait_for_reply")
}

fn create_task_tool() -> McpToolSpec {
    McpToolSpec::new_blocking(
        "create_task",
        EXTERNAL_CAP_TASKS,
        "Create a new Store task to delegate work to the swarm (authored by your authenticated agent identity; initial status is 'todo' or 'blocked').",
        DoorClass::TwoWay,
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["title"],
            "properties": {
                "title": { "type": "string", "minLength": 1, "maxLength": 512 },
                "description": { "type": ["string", "null"] },
                "status": { "type": ["string", "null"], "enum": ["todo", "blocked", null] },
                "priority": { "type": ["integer", "null"], "minimum": 0, "maximum": 4 },
                "owner": { "type": ["string", "null"], "description": "Optional assignee handle (agent:<id>, human:<id>, or role:<id>)." },
                "channel": { "type": ["string", "null"] },
                "origin_message_id": { "type": ["string", "null"] },
                "parent_id": { "type": ["string", "null"] },
                "acceptance": { "type": ["array", "null"], "items": { "type": "string", "minLength": 1 } },
                "depends_on": { "type": ["array", "null"], "items": { "type": "string", "minLength": 1 } },
                "tags": { "type": ["array", "null"], "items": { "type": "string", "minLength": 1 } }
            }
        }),
        |ctx, args| {
            let status = opt_non_empty_str(args.get("status")).unwrap_or_else(|| "todo".into());
            if !ALLOWED_EXTERNAL_TASK_STATUSES.contains(&status.as_str()) {
                return Err(format!(
                    "external MCP create_task status must be 'todo' or 'blocked', got '{status}'"
                ));
            }
            validate_external_task_tags(&opt_str_vec(args.get("tags")))?;
            let principal = ctx.caller.principal.as_str();
            let mut channel_cache = BTreeMap::new();
            if let Some(raw_ch) = opt_non_empty_str(args.get("channel")) {
                let ch = normalize_channel_slug(&raw_ch)?;
                require_visible_channel(ctx.store.as_ref(), &ch, principal, &mut channel_cache)?;
            }
            if let Some(raw) = opt_non_empty_str(args.get("origin_message_id")) {
                let id = clean_node_id("origin_message_id", &raw)?;
                let _ = require_visible_thread_and_root(
                    ctx.store.as_ref(),
                    &id,
                    principal,
                    &mut channel_cache,
                )?;
            }
            if let Some(raw) = opt_non_empty_str(args.get("parent_id")) {
                let id = clean_node_id("parent_id", &raw)?;
                let _ = require_visible_task_node(
                    ctx.store.as_ref(),
                    &id,
                    principal,
                    &mut channel_cache,
                )?;
            }
            for raw in opt_str_vec(args.get("depends_on")) {
                let id = clean_node_id("depends_on", &raw)?;
                let _ = require_visible_task_node(
                    ctx.store.as_ref(),
                    &id,
                    principal,
                    &mut channel_cache,
                )?;
            }
            let mut created = exec_task_create(&ctx, &args)?;
            redact_json_uri_passwords_in_place(&mut created);
            Ok(created)
        },
    )
    .expect("create_task")
}

fn list_tasks_tool() -> McpToolSpec {
    McpToolSpec::new_blocking(
        "list_tasks",
        EXTERNAL_CAP_TASKS,
        "List visible Store tasks filtered by status, channel, parent_id, depends_on, origin_message_id, and limit.",
        DoorClass::Read,
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "status": { "type": ["string", "null"] },
                "channel": { "type": ["string", "null"] },
                "parent_id": { "type": ["string", "null"] },
                "depends_on": { "type": ["string", "null"] },
                "origin_message_id": { "type": ["string", "null"] },
                "limit": { "type": ["integer", "null"], "minimum": 1, "maximum": 200 }
            }
        }),
        |ctx, args| {
            let limit = clamp_limit(args.get("limit"));
            let principal = ctx.caller.principal.as_str();
            let mut channel_cache = BTreeMap::new();
            if let Some(raw_ch) = opt_non_empty_str(args.get("channel")) {
                let ch = normalize_channel_slug(&raw_ch)?;
                require_visible_channel(ctx.store.as_ref(), &ch, principal, &mut channel_cache)?;
            }
            let mut tasks = Vec::new();
            for n in query_tasks(ctx.store.as_ref(), &args, MAX_THREAD_SCAN_NODES)? {
                if tasks.len() >= limit {
                    break;
                }
                if is_node_and_channel_visible(
                    ctx.store.as_ref(),
                    &n,
                    principal,
                    &mut channel_cache,
                )? {
                    tasks.push(project_task(&n));
                }
            }
            Ok(json!({ "count": tasks.len(), "tasks": tasks }))
        },
    )
    .expect("list_tasks")
}

fn get_task_tool() -> McpToolSpec {
    McpToolSpec::new_blocking(
        "get_task",
        EXTERNAL_CAP_TASKS,
        "Fetch a single visible Store task by task_id along with parent_id, depends_on, and derived_from.",
        DoorClass::Read,
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["task_id"],
            "properties": {
                "task_id": { "type": "string", "minLength": 1 }
            }
        }),
        |ctx, args| {
            let id = clean_node_id("task_id", req_arg_str(&args, "task_id")?)?;
            let principal = ctx.caller.principal.as_str();
            let mut channel_cache = BTreeMap::new();
            let task = match ctx.store.node_get(&id) {
                Ok(Some(n))
                    if n.has_tag(NODE_KIND_TASK)
                        && is_node_and_channel_visible(
                            ctx.store.as_ref(),
                            &n,
                            principal,
                            &mut channel_cache,
                        )? =>
                {
                    Some(n)
                }
                Ok(_) => None,
                Err(e) if is_permission_denied_err(&e) => None,
                Err(e) => return Err(e),
            };
            let (parent_id, depends_on, derived_from) = if task.is_some() {
                task_relations(ctx.store.as_ref(), &id)?
            } else {
                (None, Vec::new(), Vec::new())
            };
            Ok(json!({
                "found": task.is_some(),
                "task": task.as_ref().map(project_task),
                "parent_id": parent_id,
                "depends_on": depends_on,
                "derived_from": derived_from,
            }))
        },
    )
    .expect("get_task")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mention_matcher_respects_boundaries_and_code_spans() {
        assert!(text_mentions_agent("@muse-a hello", "muse-a"));
        assert!(text_mentions_agent("hey @muse-a, thoughts?", "muse-a"));
        assert!(text_mentions_agent("cc (@agent:muse-a)!", "muse-a"));
        assert!(text_mentions_agent("HEY @MUSE-A", "muse-a"));
        assert!(!text_mentions_agent("@muse-ab hello", "muse-a"));
        assert!(!text_mentions_agent("@muse-a-2 hello", "muse-a"));
        assert!(!text_mentions_agent("user@muse-a.example", "muse-a"));
        assert!(!text_mentions_agent("https://x/@muse-a", "muse-a"));
        assert!(!text_mentions_agent("see `@muse-a` in docs", "muse-a"));
        assert!(!text_mentions_agent("```\n@muse-a\n```", "muse-a"));
        assert!(!text_mentions_agent("```\n@muse-a unclosed", "muse-a"));
        assert!(text_mentions_agent("`code` then @muse-a", "muse-a"));
        assert!(!text_mentions_agent("@muse-a:sub", "muse-a"));
        assert!(text_mentions_agent("@muse-a: please check", "muse-a"));
    }

    #[test]
    fn wait_timeout_clamps_to_bounds() {
        assert_eq!(clamp_wait_timeout_secs(None), DEFAULT_WAIT_TIMEOUT_SECS);
        assert_eq!(clamp_wait_timeout_secs(Some(&json!(null))), DEFAULT_WAIT_TIMEOUT_SECS);
        assert_eq!(clamp_wait_timeout_secs(Some(&json!(-5))), MIN_WAIT_TIMEOUT_SECS);
        assert_eq!(clamp_wait_timeout_secs(Some(&json!(0))), MIN_WAIT_TIMEOUT_SECS);
        assert_eq!(clamp_wait_timeout_secs(Some(&json!(1))), 1);
        assert_eq!(clamp_wait_timeout_secs(Some(&json!(15))), 15);
        assert_eq!(clamp_wait_timeout_secs(Some(&json!(60))), 60);
        assert_eq!(clamp_wait_timeout_secs(Some(&json!(600))), MAX_WAIT_TIMEOUT_SECS);
    }
}
