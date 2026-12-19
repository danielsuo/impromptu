//! Symmetric `N`-Human & `M`-Agent Actor `Node`s (`id = "human:<id>" | "agent:<id>"`,
//! `tags = ["actor", "human"|"agent", "role:<r>", ...]`), `working_on` edges, liveness evaluation,
//! and UI projections. Replaces the former `agents` ORM table completely.

use crate::edges::EDGE_KIND_WORKING_ON;
use crate::spawn::validate_endpoint_uri;
use impromptu_store::backend::{
    canonical_agent_principal, canonical_caller_principal, canonical_human_principal, cas_conflict,
    is_agent_principal, is_human_principal, is_store_principal, normalize_tag, normalize_tags,
    opt_trimmed, validate_id, Caller, CommitError, CommitOp, Edge, Handle, Node, NodeQuery,
    Precondition,
};
use impromptu_store::{next_numbered_id, Store, StoreRecord};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub const TAG_ACTOR: &str = "actor";
pub const TAG_HUMAN: &str = "human";
pub const TAG_AGENT: &str = "agent";
pub const TAG_OFFLINE: &str = "offline";
pub const TAG_STANDING: &str = "standing";
pub const TAG_USER_CREATED: &str = "user_created";
pub const TAG_EPHEMERAL: &str = "ephemeral";
pub const TAG_RETIRED: &str = "retired";
pub const TAG_PREFIX_EPHEMERAL_FOR: &str = "ephemeral_for:";
pub const META_MANUALLY_STOPPED: &str = "manually_stopped";
pub const META_LIFECYCLE: &str = "lifecycle";
pub const META_RETIRED: &str = "retired";
pub const META_RETIRED_AT_MS: &str = "retired_at_ms";
pub const META_RETIRED_REASON: &str = "retired_reason";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ActorLifecycle {
    Standing,
    EphemeralActive,
    EphemeralRetired,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ActorBody {
    /// Canonical transport endpoint URIs (`inproc://<name>`, `proc://<name>`, `stdio://<cmd>`,
    /// `unix:///path.sock`, `http(s)://...`, `ui://<id>`, `ssh://...`, etc.) routable via
    /// `core::emit::EmitRouter`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub endpoints: Vec<String>,
    #[serde(default)]
    pub spec: Value,
    #[serde(default)]
    pub meta: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heartbeat_ms: Option<i64>,
}

/// Hydrated view over an Actor [`Node`] and its optional `working_on` edge target.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Actor {
    /// Canonical actor node ID: `"human:<id>"` or `"agent:<id>"`.
    pub id: String,
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub endpoints: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_on: Option<String>,
    #[serde(default)]
    pub spec: Value,
    #[serde(default)]
    pub meta: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heartbeat_ms: Option<i64>,
    #[serde(default)]
    pub offline: bool,
    pub version: u64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ActorUpsertReq {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub handles: Vec<String>,
    #[serde(default)]
    pub endpoints: Option<Vec<String>>,
    #[serde(default)]
    pub working_on: Option<String>,
    #[serde(default)]
    pub spec: Option<Value>,
    #[serde(default)]
    pub meta: Option<Value>,
    #[serde(default)]
    pub expected_version: Option<u64>,
}

impl Actor {
    pub fn from_node(node: &Node, working_on: Option<String>) -> Self {
        let mut body: ActorBody = serde_json::from_value(node.body.clone()).unwrap_or_default();
        if body.spec.is_null() {
            body.spec = json!({});
        }
        if body.meta.is_null() {
            body.meta = json!({});
        }
        let offline = node.has_tag(TAG_OFFLINE);
        Self {
            id: node.id.clone(),
            tags: node.tags.clone(),
            endpoints: body.endpoints,
            working_on,
            spec: body.spec,
            meta: body.meta,
            heartbeat_ms: body.heartbeat_ms,
            offline,
            version: node.version,
            updated_at: node.updated_at,
        }
    }

    pub fn is_human(&self) -> bool {
        self.tags.iter().any(|t| t == TAG_HUMAN) || is_human_principal(&self.id)
    }

    pub fn is_agent(&self) -> bool {
        self.tags.iter().any(|t| t == TAG_AGENT) || is_agent_principal(&self.id)
    }

    pub fn short_id(&self) -> &str {
        strip_actor_prefix(&self.id)
    }

    pub fn handles_list(&self) -> Vec<String> {
        let mut out = vec![self.id.clone()];
        for t in &self.tags {
            if !matches!(t.as_str(), TAG_ACTOR | TAG_AGENT | TAG_HUMAN | TAG_OFFLINE)
                && !out.contains(t)
            {
                out.push(t.clone());
            }
        }
        if let Some(extra) = self.meta.get("handles").and_then(Value::as_array) {
            for h in extra.iter().filter_map(Value::as_str) {
                let h = h.trim();
                if !h.is_empty() && !out.iter().any(|x| x == h) {
                    out.push(h.to_string());
                }
            }
        }
        out
    }

    pub fn has_handle(&self, handle: &str) -> bool {
        let want = handle.trim();
        if want.is_empty() {
            return false;
        }
        if self.id == want {
            return true;
        }
        if want.starts_with("role:") && self.tags.iter().any(|t| t == want) {
            return true;
        }
        self.handles_list().iter().any(|h| h == want)
    }

    pub fn has_role(&self, role: &str) -> bool {
        let want = format!("role:{}", role.trim().to_ascii_lowercase());
        self.tags.iter().any(|t| t == &want)
    }

    pub fn primary_role(&self) -> Option<String> {
        self.tags
            .iter()
            .find_map(|t| t.strip_prefix("role:").filter(|r| !r.is_empty()).map(str::to_string))
    }

    pub fn is_turn_active(&self) -> bool {
        !self.offline && self.meta["active_turn"].as_bool() == Some(true)
    }

    pub fn parent_actor_id(&self) -> Option<String> {
        self.meta
            .get("parent_agent_id")
            .or_else(|| self.meta.get("parent_actor_id"))
            .and_then(Value::as_str)
            .and_then(|s| opt_trimmed(Some(s)))
    }
}

pub fn strip_agent_prefix(raw: &str) -> &str {
    let t = raw.trim();
    t.strip_prefix("agent:").unwrap_or(t)
}

pub fn strip_human_prefix(raw: &str) -> &str {
    let t = raw.trim();
    t.strip_prefix("human:").unwrap_or(t)
}

pub fn strip_actor_prefix(raw: &str) -> &str {
    let t = raw.trim();
    t.strip_prefix("agent:").or_else(|| t.strip_prefix("human:")).unwrap_or(t)
}

/// Canonicalizes an actor identifier into `"human:<id>"` or `"agent:<id>"` (defaulting unprefixed
/// identifiers to `"agent:<id>"`; rejecting bare `"human"` and `"store"`).
pub fn canonical_actor_id(raw: &str) -> Result<String, String> {
    let t = raw.trim();
    if t.starts_with("human:") || t == "human" {
        canonical_human_principal(t)
    } else if t == "store" {
        Err("'store' is not an actor principal".into())
    } else {
        canonical_agent_principal(t)
    }
}

/// Evaluates actor liveness `(online, stale, last_seen_age_secs)`.
///
/// Heartbeat TTL applies **only** to `agent`-tagged actors so `human` actors never flap offline.
pub fn eval_actor_liveness(actor: &Actor, stale_secs: u64, now_ms: i64) -> (bool, bool, u64) {
    let last_ms = actor.heartbeat_ms.unwrap_or(actor.updated_at);
    let age_secs =
        if last_ms <= 0 || now_ms <= last_ms { 0 } else { (now_ms - last_ms) as u64 / 1000 };
    if actor.is_human() && !actor.tags.iter().any(|t| t == TAG_AGENT) {
        return (!actor.offline, false, age_secs);
    }
    let stale = last_ms <= 0 || age_secs > stale_secs;
    (!actor.offline && !stale, stale, age_secs)
}

/// Matches canonical `TaskDispatcher` ephemeral worker IDs (`w-<task_id>-a<attempt>`) while never
/// matching standing worker names such as `worker`, `worker1`, `worker1000`, `writer`, or `watchdog`.
pub fn is_task_dispatch_worker_id(id: &str) -> bool {
    let bare = strip_actor_prefix(id);
    let Some(rest) = bare.strip_prefix("w-") else {
        return false;
    };
    let Some((task_part, attempt_digits)) = rest.rsplit_once("-a") else {
        return false;
    };
    !task_part.is_empty()
        && !attempt_digits.is_empty()
        && attempt_digits.bytes().all(|b| b.is_ascii_digit())
}

fn collect_actor_marker_tags(actor: &Actor) -> Vec<String> {
    let mut tags = actor.tags.clone();
    tags.extend(actor.handles_list());
    for val in [actor.meta.get("tags"), actor.spec.get("tags")] {
        if let Some(arr) = val.and_then(Value::as_array) {
            for item in arr {
                if let Some(s) = item.as_str().and_then(|v| opt_trimmed(Some(v))) {
                    tags.push(s.to_string());
                }
            }
        }
    }
    tags
}

fn has_explicit_ephemeral_marker(actor: &Actor) -> bool {
    if actor.meta.get(TAG_EPHEMERAL).and_then(Value::as_bool) == Some(true)
        || actor
            .meta
            .get(META_LIFECYCLE)
            .and_then(Value::as_str)
            .is_some_and(|v| v.trim().eq_ignore_ascii_case(TAG_EPHEMERAL))
        || actor
            .meta
            .get("ephemeral_for")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
    {
        return true;
    }
    collect_actor_marker_tags(actor).iter().any(|t| {
        let low = t.trim().to_ascii_lowercase();
        low == TAG_EPHEMERAL || low.starts_with(TAG_PREFIX_EPHEMERAL_FOR)
    })
}

pub fn is_protected_standing_actor(actor: &Actor) -> bool {
    if actor.is_human() && !actor.tags.iter().any(|t| t == TAG_AGENT) {
        return true;
    }
    if collect_actor_marker_tags(actor).iter().any(|t| {
        matches!(
            t.trim().to_ascii_lowercase().as_str(),
            TAG_STANDING
                | TAG_USER_CREATED
                | "service"
                | "role:standing"
                | "role:service"
                | "role:lead"
                | "role:reviewer"
                | "role:chat"
        )
    }) {
        return true;
    }
    actor.spec.get("keep_alive").and_then(Value::as_bool) == Some(true)
        && !has_explicit_ephemeral_marker(actor)
}

/// Returns `true` when `actor` is an ephemeral worker (by structured tags/meta or legacy
/// `w-<task_id>-a<N>` principal) and NOT protected as a standing/service/role/user-created agent.
pub fn is_ephemeral_actor(actor: &Actor) -> bool {
    if is_protected_standing_actor(actor) {
        return false;
    }
    has_explicit_ephemeral_marker(actor) || is_task_dispatch_worker_id(actor.short_id())
}

pub fn is_retired_actor(actor: &Actor) -> bool {
    if is_protected_standing_actor(actor) {
        return false;
    }
    actor.meta.get(META_RETIRED).and_then(Value::as_bool) == Some(true)
        || actor
            .meta
            .get(META_LIFECYCLE)
            .and_then(Value::as_str)
            .is_some_and(|v| v.trim().eq_ignore_ascii_case(TAG_RETIRED))
        || actor
            .meta
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|v| v.trim().eq_ignore_ascii_case(TAG_RETIRED))
        || collect_actor_marker_tags(actor)
            .iter()
            .any(|t| t.trim().eq_ignore_ascii_case(TAG_RETIRED))
}

fn has_active_human_escalation(actor: &Actor) -> bool {
    actor.meta.get("waiting_on_human").and_then(Value::as_bool) == Some(true)
        || actor
            .meta
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "blocked" | "needs_decision"))
}

/// Returns `true` when `actor` is intentionally paged out / hibernated rather than retired.
pub fn is_paged_out_actor(actor: &Actor) -> bool {
    actor.meta.get("paged_out").and_then(Value::as_bool) == Some(true)
        || actor
            .meta
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("paged_out"))
        || collect_actor_marker_tags(actor)
            .iter()
            .any(|t| t.trim().eq_ignore_ascii_case("paged_out"))
}

/// Classifies an actor's canonical roster lifecycle (`Standing`, `EphemeralActive`, or
/// `EphemeralRetired`). Retired or offline stale ephemeral workers are `EphemeralRetired`, while
/// running, paged-out, and unresolved human-escalation workers remain `EphemeralActive`.
pub fn classify_actor_lifecycle(actor: &Actor, stale_secs: u64, now_ms: i64) -> ActorLifecycle {
    if !is_ephemeral_actor(actor) {
        return ActorLifecycle::Standing;
    }
    if is_retired_actor(actor) {
        return ActorLifecycle::EphemeralRetired;
    }
    if is_paged_out_actor(actor) {
        return ActorLifecycle::EphemeralActive;
    }
    let (online, stale, age_secs) = eval_actor_liveness(actor, stale_secs, now_ms);
    let offline_meta = actor.meta.get("offline").and_then(Value::as_bool) == Some(true)
        || actor.meta.get(META_MANUALLY_STOPPED).and_then(Value::as_bool) == Some(true)
        || actor.meta.get("status").and_then(Value::as_str).is_some_and(|s| {
            matches!(s.trim().to_ascii_lowercase().as_str(), "offline" | "stopped" | "retired")
        });
    let offline_ttl_secs = stale_secs.max(300);
    let ttl_expired = age_secs >= offline_ttl_secs;
    if has_active_human_escalation(actor) && !offline_meta && !ttl_expired {
        return ActorLifecycle::EphemeralActive;
    }
    if actor.offline || offline_meta || (!online && stale && ttl_expired) {
        return ActorLifecycle::EphemeralRetired;
    }
    ActorLifecycle::EphemeralActive
}

pub fn is_roster_visible_actor(actor: &Actor, stale_secs: u64, now_ms: i64) -> bool {
    classify_actor_lifecycle(actor, stale_secs, now_ms) != ActorLifecycle::EphemeralRetired
}

pub fn actor_to_ui_json(
    actor: &Actor,
    stale_secs: u64,
    now_ms: i64,
) -> (bool, i64, String, Value) {
    let (online, stale, age_secs) = eval_actor_liveness(actor, stale_secs, now_ms);
    let ephemeral = is_ephemeral_actor(actor);
    let lifecycle = classify_actor_lifecycle(actor, stale_secs, now_ms);
    let retired = lifecycle == ActorLifecycle::EphemeralRetired;
    let online = online && !retired;
    let active_turn = actor.is_turn_active();
    let parent_agent_id =
        actor.parent_actor_id().map(|p| strip_actor_prefix(&p).to_string());
    let depth = actor.meta.get("depth").and_then(Value::as_u64);
    let live_status = if retired {
        "retired"
    } else if actor.offline {
        "offline"
    } else if stale {
        "stale"
    } else if actor.working_on.is_some() || active_turn {
        "working"
    } else {
        "idle"
    };
    let kind = if actor.is_human() { TAG_HUMAN } else { TAG_AGENT };
    let short_id = actor.short_id().to_string();
    let val = json!({
        "id": short_id,
        "actor_id": actor.id,
        "actor_kind": kind,
        "tags": actor.tags,
        "handles": actor.handles_list(),
        "endpoints": actor.endpoints,
        "working_on": actor.working_on,
        "live_status": live_status,
        "ephemeral": ephemeral,
        "retired": retired,
        "lifecycle": lifecycle,
        "spec": actor.spec,
        "meta": actor.meta,
        "parent_agent_id": parent_agent_id,
        "depth": depth,
        "heartbeat_ms": actor.heartbeat_ms,
        "offline": actor.offline,
        "updated_at": actor.updated_at,
        "version": actor.version,
        "online": online,
        "stale": stale,
        "last_seen_age_secs": age_secs,
    });
    (online, actor.updated_at, short_id, val)
}

fn working_on_for_actor(store: &Store, actor_id: &str) -> Result<Option<String>, String> {
    let edges = store.edge_list_by_kind(Some(actor_id), None, Some(EDGE_KIND_WORKING_ON))?;
    Ok(latest_working_on(&edges))
}

fn latest_working_on(edges: &[Edge]) -> Option<String> {
    edges
        .iter()
        .filter(|e| e.kind == EDGE_KIND_WORKING_ON)
        .max_by_key(|e| e.created_at)
        .and_then(|e| e.dst.strip_prefix("node:").map(str::to_string))
}

fn working_on_map(store: &Store) -> Result<BTreeMap<String, String>, String> {
    let edges = store.edge_list_by_kind(None, None, Some(EDGE_KIND_WORKING_ON))?;
    let mut best: BTreeMap<String, (i64, String)> = BTreeMap::new();
    for e in edges {
        let Some(target) = e.dst.strip_prefix("node:") else {
            continue;
        };
        let replace = best.get(&e.src).is_none_or(|(ts, _)| e.created_at >= *ts);
        if replace {
            best.insert(e.src, (e.created_at, target.to_string()));
        }
    }
    Ok(best.into_iter().map(|(k, (_, v))| (k, v)).collect())
}

pub fn actor_get(store: &Store, id: &str) -> Result<Option<Actor>, String> {
    let t = id.trim();
    if t.is_empty() {
        return Ok(None);
    }
    let Ok(actor_id) = canonical_actor_id(t) else {
        return Ok(None);
    };
    let Some(node) = store.node_get(&actor_id)? else {
        return Ok(None);
    };
    if node.deleted || !node.has_tag(TAG_ACTOR) {
        return Ok(None);
    }
    let wo = working_on_for_actor(store, &actor_id)?;
    Ok(Some(Actor::from_node(&node, wo)))
}

/// Lists Actor `Node`s, optionally filtered by kind tag (`"agent"` / `"human"`), handle
/// (`"agent:<id>"`, `"human:<id>"`, `"role:<r>"`), and idle status.
pub fn actor_list(
    store: &Store,
    kind_filter: Option<&str>,
    handle: Option<&str>,
    idle: Option<bool>,
) -> Result<Vec<Actor>, String> {
    let mut tags = vec![TAG_ACTOR.to_string()];
    if let Some(kf) = opt_trimmed(kind_filter) {
        tags.push(normalize_tag(&kf)?);
    }
    let nodes = store.node_query(NodeQuery { tags, ..Default::default() })?;
    if nodes.is_empty() {
        return Ok(Vec::new());
    }
    let wo_map = working_on_map(store)?;
    let mut rows: Vec<Actor> = nodes
        .into_iter()
        .filter(|n| !n.deleted)
        .map(|n| {
            let wo = wo_map.get(&n.id).cloned();
            Actor::from_node(&n, wo)
        })
        .collect();
    if let Some(id_only) = idle {
        rows.retain(|a| (a.working_on.is_none() && !a.is_turn_active()) == id_only);
    }
    if let Some(h) = opt_trimmed(handle) {
        let canonical_h = if h.contains(':') { h } else { format!("agent:{h}") };
        rows.retain(|a| a.has_handle(&canonical_h));
    }
    rows.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| a.id.cmp(&b.id)));
    Ok(rows)
}

/// Lists agent actors (`tags` containing `["actor", "agent"]`).
pub fn agent_list(
    store: &Store,
    handle: Option<&str>,
    idle: Option<bool>,
) -> Result<Vec<Actor>, String> {
    actor_list(store, Some(TAG_AGENT), handle, idle)
}

/// Lists active/standing roster agent actors, excluding `EphemeralRetired` workers while keeping
/// standing agents (even when offline) and live/escalated ephemeral workers visible.
pub fn roster_agent_list(
    store: &Store,
    stale_secs: u64,
    now_ms: i64,
) -> Result<Vec<Actor>, String> {
    let mut rows = agent_list(store, None, None)?;
    rows.retain(|a| is_roster_visible_actor(a, stale_secs, now_ms));
    Ok(rows)
}

/// Lists human actors (`tags` containing `["actor", "human"]`).
pub fn human_list(store: &Store, handle: Option<&str>) -> Result<Vec<Actor>, String> {
    actor_list(store, Some(TAG_HUMAN), handle, None)
}

pub fn actor_delete(store: &Store, caller: &Caller, id: &str) -> Result<bool, String> {
    let actor_id = canonical_actor_id(id)?;
    let Some(cur) = store.node_get(&actor_id)? else {
        return Ok(false);
    };
    if cur.deleted || !cur.has_tag(TAG_ACTOR) {
        return Ok(false);
    }
    let actor_str = canonical_caller_principal(&caller.principal)?;
    let mut ops = Vec::new();
    for e in store.edge_list_by_kind(Some(&actor_id), None, Some(EDGE_KIND_WORKING_ON))? {
        if let Ok(dst) = Handle::parse(&e.dst) {
            if is_store_principal(&actor_str) || actor_str == actor_id {
                ops.push(CommitOp::DeleteEdge {
                    actor: actor_str.clone(),
                    src: actor_id.clone(),
                    dst,
                    kind: Some(EDGE_KIND_WORKING_ON.into()),
                });
            }
        }
    }
    if store.ensure_table(&crate::edges::WatcherCursor::SCHEMA).is_ok() {
        ops.push(CommitOp::TableDelete {
            table: "watcher_cursors".into(),
            pk: impromptu_store::SqlVal::Text(actor_id.clone()),
            actor: actor_str.clone(),
            silent: true,
        });
    }
    ops.push(CommitOp::DeleteNode { id: actor_id.clone(), actor: actor_str });
    store
        .commit_as(
            caller,
            &[Precondition::NodeVersion { id: actor_id, expected: cur.version }],
            &ops,
        )
        .map_err(String::from)?;
    Ok(true)
}

pub fn actor_handles_for(
    principal: Option<&str>,
    role: Option<&str>,
    existing: &[String],
) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(p) = opt_trimmed(principal) {
        if let Ok(cid) = canonical_actor_id(&p) {
            out.push(cid);
        }
    }
    if let Some(r) = opt_trimmed(role) {
        let h = if r.starts_with("role:") { r } else { format!("role:{r}") };
        if let Ok(norm) = normalize_tag(&h) {
            if !out.contains(&norm) {
                out.push(norm);
            }
        }
    }
    for raw in existing {
        if let Some(clean) = opt_trimmed(Some(raw)) {
            if !out.contains(&clean) {
                out.push(clean);
            }
        }
    }
    out
}

pub fn actor_upsert(
    store: &Store,
    caller: &Caller,
    req: ActorUpsertReq,
) -> Result<Actor, String> {
    actor_upsert_inner(store, caller, req, &[])
}

/// Trusted host-authorized actor registration allowing initial non-privileged `role:*` tags on
/// `caller`'s own `agent:<id>` node (`role:owner|admin|editor` still require a `human:*` caller;
/// over RPC requires host admin auth — scoped `agent:*` tokens cannot pass `delegated_tags`).
pub fn actor_upsert_host_spawn(
    store: &Store,
    caller: &Caller,
    req: ActorUpsertReq,
    delegated_tags: &[String],
) -> Result<Actor, String> {
    actor_upsert_inner(store, caller, req, delegated_tags)
}

fn actor_upsert_inner(
    store: &Store,
    caller: &Caller,
    req: ActorUpsertReq,
    delegated_tags: &[String],
) -> Result<Actor, String> {
    let caller_principal = canonical_caller_principal(&caller.principal)?;
    let raw_id = req.id.clone().unwrap_or_else(|| caller_principal.clone());
    let actor_id = canonical_actor_id(&raw_id)?;
    let is_human = is_human_principal(&actor_id);
    let privileged_caller =
        is_human_principal(&caller_principal) || is_store_principal(&caller_principal);
    let now = store.now_ms();

    for _ in 0..8 {
        let existing = store.node_get(&actor_id)?.filter(|n| !n.deleted);
        let exp_ver = req.expected_version.unwrap_or_else(|| existing.as_ref().map_or(0, |n| n.version));
        if let Some(exp) = req.expected_version {
            let cur_v = existing.as_ref().map_or(0, |n| n.version);
            if cur_v != exp {
                return Err(cas_conflict("actor", &actor_id, exp, cur_v));
            }
        }
        let (tags, extra_handles) =
            build_actor_tags_and_handles(&actor_id, is_human, existing.as_ref(), &req)?;
        let body = build_actor_body(is_human, now, existing.as_ref(), &req, extra_handles)?;
        let owner = existing.as_ref().map(|n| n.owner.clone()).unwrap_or_else(|| {
            if privileged_caller {
                caller_principal.clone()
            } else {
                actor_id.clone()
            }
        });
        let mut ops = vec![CommitOp::PutNode {
            id: Some(actor_id.clone()),
            tags,
            owner,
            body: serde_json::to_value(&body).map_err(|e| e.to_string())?,
        }];
        if let Some(raw_wo) = &req.working_on {
            let next_wo = opt_trimmed(Some(raw_wo));
            append_working_on_ops(store, &caller_principal, &actor_id, next_wo.as_deref(), &mut ops)?;
        }

        let pre = vec![Precondition::NodeVersion { id: actor_id.clone(), expected: exp_ver }];
        let cas_caller = Caller::raw(caller_principal.clone());
        let commit_res = if delegated_tags.is_empty() {
            store.commit_as(&cas_caller, &pre, &ops)
        } else {
            store.commit_with_delegated_tags(&cas_caller, &pre, &ops, delegated_tags.to_vec())
        };
        match commit_res {
            Ok(res) => {
                let node = res
                    .nodes
                    .into_iter()
                    .find(|n| n.id == actor_id)
                    .ok_or_else(|| format!("actor '{actor_id}' missing from commit result"))?;
                let wo = working_on_for_actor(store, &actor_id)?;
                return Ok(Actor::from_node(&node, wo));
            }
            Err(CommitError::PreconditionFailed(_)) if req.expected_version.is_none() => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err(format!("actor_upsert CAS contention exceeded for '{actor_id}'"))
}

fn build_actor_tags_and_handles(
    actor_id: &str,
    is_human: bool,
    existing: Option<&Node>,
    req: &ActorUpsertReq,
) -> Result<(Vec<String>, Vec<String>), String> {
    let mut tag_set: BTreeSet<String> = existing
        .map(|n| n.tags.iter().cloned().collect())
        .unwrap_or_default();
    tag_set.insert(TAG_ACTOR.into());
    tag_set.insert(if is_human { TAG_HUMAN } else { TAG_AGENT }.into());
    tag_set.remove(TAG_OFFLINE);
    tag_set.remove(TAG_RETIRED);
    for t in &req.tags {
        let nt = normalize_tag(t)?;
        if nt != TAG_OFFLINE && nt != TAG_RETIRED {
            tag_set.insert(nt);
        }
    }
    let mut extra_handles: Vec<String> = Vec::new();
    for h in &req.handles {
        let Some(clean) = opt_trimmed(Some(h)) else { continue };
        if clean == actor_id {
            continue;
        }
        if let Some(r) = clean.strip_prefix("role:") {
            // Only add `role:*` if privileged or host-spawn-authorized; non-privileged callers
            // that attempt to self-grant a `role:*` hit `ProtectedWrites` and fail closed.
            tag_set.insert(normalize_tag(&format!("role:{r}"))?);
        } else if clean.starts_with("agent:") || clean.starts_with("human:") {
            if !extra_handles.contains(&clean) {
                extra_handles.push(clean);
            }
        } else {
            tag_set.insert(normalize_tag(&clean)?);
        }
    }
    Ok((normalize_tags(tag_set)?, extra_handles))
}

fn build_actor_body(
    is_human: bool,
    now: i64,
    existing: Option<&Node>,
    req: &ActorUpsertReq,
    extra_handles: Vec<String>,
) -> Result<ActorBody, String> {
    let mut body: ActorBody = existing
        .and_then(|n| serde_json::from_value(n.body.clone()).ok())
        .unwrap_or_else(|| ActorBody {
            endpoints: Vec::new(),
            spec: json!({}),
            meta: json!({}),
            heartbeat_ms: None,
        });
    if body.spec.is_null() {
        body.spec = json!({});
    }
    if body.meta.is_null() {
        body.meta = json!({});
    }
    if let Some(eps) = &req.endpoints {
        let mut validated = Vec::with_capacity(eps.len());
        for raw in eps {
            let uri = validate_endpoint_uri(raw)?;
            if !validated.contains(&uri) {
                validated.push(uri);
            }
        }
        body.endpoints = validated;
    }
    if let Some(s) = &req.spec {
        body.spec = s.clone();
    }
    if let Some(m) = &req.meta {
        body.meta = m.clone();
    }
    if let Some(obj) = body.meta.as_object_mut() {
        obj.remove("offline");
        obj.remove(META_RETIRED);
        obj.remove(META_RETIRED_AT_MS);
        obj.remove(META_RETIRED_REASON);
        if obj
            .get(META_LIFECYCLE)
            .and_then(Value::as_str)
            .is_some_and(|v| v.trim().eq_ignore_ascii_case(TAG_RETIRED))
        {
            obj.remove(META_LIFECYCLE);
        }
        if obj
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|v| v.trim().eq_ignore_ascii_case(TAG_RETIRED))
        {
            obj.remove("status");
        }
        if !extra_handles.is_empty() {
            let mut cur_hs: Vec<String> = obj
                .get("handles")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect();
            for eh in extra_handles {
                if !cur_hs.contains(&eh) {
                    cur_hs.push(eh);
                }
            }
            obj.insert("handles".into(), json!(cur_hs));
        }
    }
    if !is_human || body.heartbeat_ms.is_none() {
        body.heartbeat_ms = Some(now);
    }
    Ok(body)
}

fn append_working_on_ops(
    store: &Store,
    caller_principal: &str,
    actor_id: &str,
    next_wo: Option<&str>,
    ops: &mut Vec<CommitOp>,
) -> Result<(), String> {
    let existing_edges =
        store.edge_list_by_kind(Some(actor_id), None, Some(EDGE_KIND_WORKING_ON))?;
    let want_dst = next_wo.map(|id| Handle::Node(id.to_string()));
    for e in existing_edges {
        if want_dst.as_ref().is_some_and(|w| w.as_str() == e.dst) {
            continue;
        }
        if let Ok(dst) = Handle::parse(&e.dst) {
            ops.push(CommitOp::DeleteEdge {
                actor: caller_principal.to_string(),
                src: actor_id.to_string(),
                dst,
                kind: Some(EDGE_KIND_WORKING_ON.into()),
            });
        }
    }
    if let Some(dst) = want_dst {
        ops.push(CommitOp::PutEdge {
            actor: caller_principal.to_string(),
            src: actor_id.to_string(),
            dst,
            kind: Some(EDGE_KIND_WORKING_ON.into()),
        });
    }
    Ok(())
}

pub fn set_working_on(
    store: &Store,
    caller: &Caller,
    working_on: Option<&str>,
) -> Result<Actor, String> {
    let caller_principal = canonical_caller_principal(&caller.principal)?;
    let actor_id = canonical_actor_id(&caller_principal)?;
    let wo = opt_trimmed(working_on);
    if let Some(ref target) = wo {
        validate_id("working_on node id", target)?;
    }
    actor_upsert(
        store,
        &Caller::raw(caller_principal),
        ActorUpsertReq {
            id: Some(actor_id),
            working_on: Some(wo.unwrap_or_default()),
            ..Default::default()
        },
    )
}

/// Atomically merges `(key, value)` patches (`None` removes key) into an actor's `meta` JSON map.
pub fn actor_patch_meta(
    store: &Store,
    caller: &Caller,
    actor_id: &str,
    patches: impl IntoIterator<Item = (String, Option<Value>)>,
    expected_version: Option<u64>,
) -> Result<Option<Actor>, String> {
    actor_patch_field(store, caller, actor_id, false, patches, expected_version)
}

pub fn actor_patch_spec(
    store: &Store,
    caller: &Caller,
    actor_id: &str,
    patches: impl IntoIterator<Item = (String, Option<Value>)>,
    expected_version: Option<u64>,
) -> Result<Option<Actor>, String> {
    actor_patch_field(store, caller, actor_id, true, patches, expected_version)
}

fn actor_patch_field(
    store: &Store,
    caller: &Caller,
    actor_id: &str,
    is_spec: bool,
    patches: impl IntoIterator<Item = (String, Option<Value>)>,
    expected_version: Option<u64>,
) -> Result<Option<Actor>, String> {
    let caller_principal = canonical_caller_principal(&caller.principal)?;
    let aid = canonical_actor_id(actor_id)?;
    let patch_vec: Vec<(String, Option<Value>)> = patches.into_iter().collect();
    for _ in 0..8 {
        let Some(cur) = store.node_get(&aid)?.filter(|n| !n.deleted && n.has_tag(TAG_ACTOR)) else {
            return Ok(None);
        };
        if let Some(exp) = expected_version {
            if cur.version != exp {
                return Err(cas_conflict("actor", &aid, exp, cur.version));
            }
        }
        let mut body: ActorBody = serde_json::from_value(cur.body.clone()).unwrap_or_default();
        let slot = if is_spec { &mut body.spec } else { &mut body.meta };
        let mut obj = match std::mem::take(slot) {
            Value::Object(m) => m,
            _ => serde_json::Map::new(),
        };
        for (k, v) in &patch_vec {
            match v {
                Some(val) => {
                    obj.insert(k.clone(), val.clone());
                }
                None => {
                    obj.remove(k);
                }
            }
        }
        if !is_spec {
            body.heartbeat_ms = Some(store.now_ms());
        }
        *slot = Value::Object(obj);
        let pre = vec![Precondition::NodeVersion { id: aid.clone(), expected: cur.version }];
        let mut ops = vec![CommitOp::PutNode {
            id: Some(aid.clone()),
            tags: Vec::new(),
            owner: cur.owner.clone(),
            body: serde_json::to_value(&body).map_err(|e| e.to_string())?,
        }];
        if !is_spec
            && cur.has_tag(TAG_OFFLINE)
            && patch_vec.iter().any(|(k, v)| k == "active_turn" && v.as_ref().and_then(Value::as_bool) == Some(true))
        {
            ops.push(CommitOp::RemoveTags {
                id: aid.clone(),
                tags: vec![TAG_OFFLINE.into()],
                actor: caller_principal.clone(),
            });
        }
        match store.commit_as(&Caller::raw(caller_principal.clone()), &pre, &ops) {
            Ok(res) => {
                let node = res
                    .nodes
                    .into_iter()
                    .find(|n| n.id == aid)
                    .ok_or_else(|| format!("actor '{aid}' missing after patch"))?;
                let wo = working_on_for_actor(store, &aid)?;
                return Ok(Some(Actor::from_node(&node, wo)));
            }
            Err(CommitError::PreconditionFailed(_))
                if expected_version.is_none() =>
            {
                continue;
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    Err(format!("actor_patch_meta CAS contention exceeded for '{aid}'"))
}

pub fn actor_merge_meta(
    store: &Store,
    caller: &Caller,
    key: &str,
    value: Value,
) -> Result<bool, String> {
    let caller_principal = canonical_caller_principal(&caller.principal)?;
    Ok(actor_patch_meta(
        store,
        caller,
        &caller_principal,
        [(key.to_owned(), Some(value))],
        None,
    )?
    .is_some())
}

pub fn touch_actor_heartbeat(store: &Store, id: &str) {
    touch_actor_heartbeat_inner(store, id, false, || true);
}

/// Refreshes `heartbeat_ms` for an actively running actor and clears any stale `offline` tag
/// only while `still_running()` stays true across each Store read + CAS attempt (and never
/// un-offlines a `paged_out` actor).
pub fn touch_actor_heartbeat_online_if(
    store: &Store,
    id: &str,
    still_running: impl Fn() -> bool,
) {
    touch_actor_heartbeat_inner(store, id, true, still_running);
}

fn touch_actor_heartbeat_inner(
    store: &Store,
    id: &str,
    clear_offline: bool,
    still_running: impl Fn() -> bool,
) {
    let Ok(aid) = canonical_actor_id(id) else { return };
    for _ in 0..4 {
        if !still_running() {
            return;
        }
        let now = store.now_ms();
        let Some(cur) =
            store.node_get(&aid).ok().flatten().filter(|n| !n.deleted && n.has_tag(TAG_ACTOR))
        else {
            return;
        };
        if !still_running() {
            return;
        }
        let had_offline = cur.has_tag(TAG_OFFLINE);
        let cur_actor = Actor::from_node(&cur, None);
        if is_paged_out_actor(&cur_actor) || is_retired_actor(&cur_actor) {
            return;
        }
        let mut body: ActorBody = serde_json::from_value(cur.body).unwrap_or_default();
        body.heartbeat_ms = Some(now);
        let Ok(val) = serde_json::to_value(&body) else { return };
        let mut ops = vec![CommitOp::PutNode {
            id: Some(aid.clone()),
            tags: Vec::new(),
            owner: cur.owner.clone(),
            body: val,
        }];
        if clear_offline && had_offline {
            ops.push(CommitOp::RemoveTags {
                id: aid.clone(),
                tags: vec![TAG_OFFLINE.into()],
                actor: aid.clone(),
            });
        }
        match store.commit_as(
            &Caller::raw(aid.clone()),
            &[Precondition::NodeVersion { id: aid.clone(), expected: cur.version }],
            &ops,
        ) {
            Ok(_) => return,
            Err(CommitError::PreconditionFailed(_)) => continue,
            Err(_) => return,
        }
    }
}

pub fn mark_actor_offline(store: &Store, id: &str) {
    mark_actor_offline_as(store, None, id);
}

pub fn mark_actor_offline_as(store: &Store, caller: Option<&Caller>, id: &str) {
    let Ok(aid) = canonical_actor_id(id) else { return };
    let caller_principal = caller
        .and_then(|c| canonical_caller_principal(&c.principal).ok())
        .unwrap_or_else(|| aid.clone());
    let Some(cur) = store.node_get(&aid).ok().flatten().filter(|n| !n.deleted && n.has_tag(TAG_ACTOR))
    else {
        return;
    };
    let was_offline = cur.has_tag(TAG_OFFLINE);
    let mut body: ActorBody = serde_json::from_value(cur.body).unwrap_or_default();
    let mut meta_changed = false;
    if let Some(obj) = body.meta.as_object_mut() {
        meta_changed = obj.remove("active_turn").is_some();
    }
    let mut ops = Vec::new();
    if caller_principal == aid || is_store_principal(&caller_principal) {
        let _ = append_working_on_ops(store, &caller_principal, &aid, None, &mut ops);
    }
    if meta_changed {
        if let Ok(val) = serde_json::to_value(&body) {
            ops.push(CommitOp::PutNode {
                id: Some(aid.clone()),
                tags: Vec::new(),
                owner: cur.owner.clone(),
                body: val,
            });
        }
    }
    if !was_offline {
        ops.push(CommitOp::AddTags {
            id: aid.clone(),
            tags: vec![TAG_OFFLINE.into()],
            actor: caller_principal.clone(),
        });
    }
    if !ops.is_empty() {
        let _ = store.commit_as(
            &Caller::raw(caller_principal),
            &[Precondition::NodeVersion { id: aid, expected: cur.version }],
            &ops,
        );
    }
}

/// Marks an exited ephemeral actor `offline` + `retired` with structured `meta.retired` metadata
/// while preserving its `Actor` node (for workspace GC / audit / deferred reap) and leaving all
/// task, message, and trace attribution nodes untouched.
pub fn mark_actor_retired_as(
    store: &Store,
    caller: Option<&Caller>,
    id: &str,
    reason: Option<&str>,
) -> Result<bool, String> {
    let Ok(aid) = canonical_actor_id(id) else { return Ok(false) };
    let caller_principal = caller
        .and_then(|c| canonical_caller_principal(&c.principal).ok())
        .unwrap_or_else(|| aid.clone());
    for _ in 0..4 {
        let Some(cur) = store.node_get(&aid)?.filter(|n| !n.deleted && n.has_tag(TAG_ACTOR)) else {
            return Ok(false);
        };
        let actor = Actor::from_node(&cur, None);
        if !is_ephemeral_actor(&actor) {
            return Ok(false);
        }
        let was_offline = cur.has_tag(TAG_OFFLINE);
        let was_retired = cur.has_tag(TAG_RETIRED);
        let mut body: ActorBody = serde_json::from_value(cur.body).unwrap_or_default();
        if !body.meta.is_object() {
            body.meta = json!({});
        }
        let mut meta_changed = false;
        if let Some(obj) = body.meta.as_object_mut() {
            meta_changed |= obj.remove("active_turn").is_some();
            if obj.get(TAG_EPHEMERAL).and_then(Value::as_bool) != Some(true) {
                obj.insert(TAG_EPHEMERAL.into(), json!(true));
                meta_changed = true;
            }
            if obj.get(META_RETIRED).and_then(Value::as_bool) != Some(true) {
                obj.insert(META_RETIRED.into(), json!(true));
                meta_changed = true;
            }
            if obj.get(META_LIFECYCLE).and_then(Value::as_str) != Some(TAG_RETIRED) {
                obj.insert(META_LIFECYCLE.into(), json!(TAG_RETIRED));
                meta_changed = true;
            }
            if !obj.contains_key(META_RETIRED_AT_MS) {
                obj.insert(META_RETIRED_AT_MS.into(), json!(store.now_ms()));
                meta_changed = true;
            }
            if !obj.contains_key(META_RETIRED_REASON) {
                if let Some(r) = opt_trimmed(reason) {
                    obj.insert(META_RETIRED_REASON.into(), json!(r));
                    meta_changed = true;
                }
            }
        }
        let mut ops = Vec::new();
        if caller_principal == aid || is_store_principal(&caller_principal) {
            let _ = append_working_on_ops(store, &caller_principal, &aid, None, &mut ops);
        }
        if meta_changed {
            ops.push(CommitOp::PutNode {
                id: Some(aid.clone()),
                tags: Vec::new(),
                owner: cur.owner.clone(),
                body: serde_json::to_value(&body).map_err(|e| e.to_string())?,
            });
        }
        let mut add_tags = Vec::new();
        if !was_offline {
            add_tags.push(TAG_OFFLINE.into());
        }
        if !was_retired {
            add_tags.push(TAG_RETIRED.into());
        }
        if !add_tags.is_empty() {
            ops.push(CommitOp::AddTags {
                id: aid.clone(),
                tags: add_tags,
                actor: caller_principal.clone(),
            });
        }
        if ops.is_empty() {
            return Ok(true);
        }
        match store.commit_as(
            &Caller::raw(caller_principal.clone()),
            &[Precondition::NodeVersion { id: aid.clone(), expected: cur.version }],
            &ops,
        ) {
            Ok(_) => return Ok(true),
            Err(CommitError::PreconditionFailed(_)) => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err(format!("mark_actor_retired_as CAS contention exceeded for '{aid}'"))
}

pub fn actor_cursor_get(store: &Store, id: &str) -> Result<Option<u64>, String> {
    Ok(actor_get(store, id)?.and_then(|a| a.meta["last_seq"].as_u64()))
}

pub fn actor_cursor_set(store: &Store, id: &str, seq: u64) -> Result<bool, String> {
    let aid = canonical_actor_id(id)?;
    actor_merge_meta(store, &Caller::raw(aid), "last_seq", json!(seq))
}

pub fn actor_active_node_ids(store: &Store, principal: &str) -> Vec<String> {
    let Ok(aid) = canonical_actor_id(principal) else {
        return Vec::new();
    };
    let mut ids: BTreeSet<String> = working_on_for_actor(store, &aid)
        .ok()
        .flatten()
        .into_iter()
        .collect();
    ids.extend(
        store
            .edge_list(None, Some(&aid))
            .unwrap_or_default()
            .into_iter()
            .map(|e| e.src),
    );
    ids.into_iter()
        .filter(|id| {
            store
                .node_get(id)
                .ok()
                .flatten()
                .is_some_and(|n| !n.deleted && !n.has_tag(TAG_ACTOR))
        })
        .collect()
}

pub fn next_worker_principal<'a>(
    store: &Store,
    extra: impl IntoIterator<Item = &'a str>,
) -> Result<String, String> {
    let ag = agent_list(store, None, None)?;
    let mut ids: Vec<&str> = extra.into_iter().map(strip_agent_prefix).collect();
    ids.extend(ag.iter().map(Actor::short_id));
    Ok(format!("agent:{}", next_numbered_id("worker", ids)))
}
