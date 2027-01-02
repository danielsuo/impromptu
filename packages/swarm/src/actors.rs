//! Symmetric `N`-Human & `M`-Agent Actor `Node`s (`id = "human:<id>" | "agent:<id>"`,
//! `tags = ["actor", "human"|"agent", "role:<r>", ...]`), `working_on` edges, liveness evaluation,
//! and UI projections. Replaces the former `agents` ORM table completely.

use crate::edges::{
    is_actor_subject_edge_kind, EDGE_KIND_APPROVES, EDGE_KIND_ASSIGNED_TO, EDGE_KIND_CLAIMS,
    EDGE_KIND_REQUESTS_CHANGES, EDGE_KIND_REVIEW_BY, EDGE_KIND_WORKING_ON,
};
use crate::spawn::validate_endpoint_uri;
use impromptu_core::state::{
    canonical_agent_principal, canonical_caller_principal, canonical_human_principal, cas_conflict,
    is_agent_principal, is_human_principal, is_store_principal, normalize_tag, normalize_tags,
    opt_trimmed, validate_id, Caller, CommitError, CommitOp, Edge, Handle, Node, NodeQuery,
    Precondition, StoreEventKind, StoreRecord,
};
use impromptu_core::state::{is_known_node_kind_tag, next_numbered_id, StoreBackend, StoreBackendExt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub const TAG_ACTOR: &str = "actor";
pub const TAG_HUMAN: &str = "human";
pub const TAG_AGENT: &str = "agent";
pub const TAG_OFFLINE: &str = "offline";
pub const TAG_STANDING: &str = "standing";
pub const TAG_SERVICE: &str = "service";
pub const TAG_USER_CREATED: &str = "user_created";
pub const TAG_EPHEMERAL: &str = "ephemeral";
pub const TAG_RETIRED: &str = "retired";
pub const TAG_PREFIX_EPHEMERAL_FOR: &str = "ephemeral_for:";
pub const TAG_PREFIX_MODEL: &str = "model:";
pub use crate::agent_types::{
    AgentTypeId, DEFAULT_AGENT_TYPE_UI_ORDER, MAX_AGENT_TYPE_DEPTH, MAX_AGENT_TYPE_ID_LEN,
    MAX_AGENT_TYPE_SEGMENT_LEN, RESERVED_AGENT_TYPE_IDS, TAG_PREFIX_ROLE,
};
pub const TAG_PREFIX_HOST: &str = "host:";
pub const TAG_PREFIX_SPAWNED_BY: &str = "spawned_by:";
pub const TAG_PREFIX_RUNTIME: &str = "runtime:";
pub const META_MANUALLY_STOPPED: &str = "manually_stopped";
pub const META_LIFECYCLE: &str = "lifecycle";
pub const META_MANAGED_BY: &str = "managed_by";
pub const MANAGED_BY_AGENTS: &str = "agents";
pub const META_RETIRED: &str = "retired";
pub const META_RETIRED_AT_MS: &str = "retired_at_ms";
pub const META_RETIRED_REASON: &str = "retired_reason";

/// Metadata for a dynamically registered agent type surfaced by `/api/agents` and UI ordering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RegisteredAgentType {
    pub id: AgentTypeId,
    pub ui_order: i64,
    pub supervisor: bool,
    pub builtin: bool,
}

/// Default UI sort rank when `ui_order` is omitted (`lead` sorts first at `0`, others at `100`).
pub fn default_ui_order_for_type(id: &str) -> i64 {
    if id.trim().eq_ignore_ascii_case(AgentTypeId::LEAD) {
        0
    } else {
        DEFAULT_AGENT_TYPE_UI_ORDER
    }
}

/// Collects root-visible registered agent types from built-in defaults, optional `config_path`
/// (`[agents.*]`, exported nested sub-agents, and legacy `[roles.*]` / `[swarm.pools.*]`), and
/// optional persisted actor rows, sorted by `(ui_order, id)`.
///
/// Private nested sub-agents (`agents/<parent>/agents/<child>/` without `exported = true`) are
/// excluded so they do not clutter the root swarm UI picker (`specs/agent-types.md` §4.1).
pub fn collect_registered_agent_types(
    config_path: Option<&std::path::Path>,
    actors: &[Actor],
) -> Result<Vec<RegisteredAgentType>, String> {
    let mut orders: BTreeMap<AgentTypeId, i64> = BTreeMap::new();
    for &b in AgentTypeId::BUILTIN {
        let id = AgentTypeId::parse(b).expect("built-in agent type id is valid");
        orders.insert(id, default_ui_order_for_type(b));
    }
    let loaded_root = match config_path.filter(|p| p.is_file()) {
        Some(p) => Some((p, crate::local_io::load_config_json(p)?)),
        None => None,
    };
    if let Some((p, ref root)) = loaded_root {
        let catalog = crate::agent_types::AgentCatalog::from_config_root(root, p)?;
        for (id, entry) in &catalog.agents {
            if !entry.is_root_visible() {
                continue;
            }
            let mut ord = default_ui_order_for_type(id.as_str());
            for aid in catalog.extends_order(id)? {
                if let Some(u) = catalog.agents[&aid].config.ui_order {
                    ord = u;
                }
            }
            orders.insert(id.clone(), ord);
        }
    }
    for actor in actors {
        for raw_role in actor
            .tags
            .iter()
            .filter_map(|t| t.strip_prefix(TAG_PREFIX_ROLE))
            .chain(actor.spec.get("role").and_then(Value::as_str))
        {
            if let Ok(id) = AgentTypeId::parse(raw_role.trim()) {
                let default_ord = default_ui_order_for_type(id.as_str());
                orders.entry(id).or_insert(default_ord);
            }
        }
    }
    let mut out = Vec::with_capacity(orders.len());
    for (id, ui_order) in orders {
        let supervisor = match loaded_root {
            Some((p, ref root)) => crate::spawn::SupervisorConfig::resolve_for_peer_role_from_root(
                root,
                p,
                Some(id.as_str()),
            )?,
            None => crate::spawn::SupervisorConfig::legacy_defaults_for_role(Some(id.as_str())),
        }
        .is_supervisor();
        let builtin = id.is_builtin();
        out.push(RegisteredAgentType { id, ui_order, supervisor, builtin });
    }
    out.sort_by(|a, b| a.ui_order.cmp(&b.ui_order).then_with(|| a.id.cmp(&b.id)));
    Ok(out)
}

/// Returns `true` for lifecycle-marker role names (`standing`, `service`) rather than task-facing
/// agent types.
pub(crate) fn is_lifecycle_role_name(role: &str) -> bool {
    let r = role.trim();
    r.eq_ignore_ascii_case(TAG_STANDING) || r.eq_ignore_ascii_case(TAG_SERVICE)
}

/// Returns `true` for tags marking an actor as a protected standing/service lifecycle instance.
pub(crate) fn is_standing_lifecycle_tag(tag: &str) -> bool {
    let low = tag.trim().to_ascii_lowercase();
    let bare = low.strip_prefix(TAG_PREFIX_ROLE).unwrap_or(&low);
    is_lifecycle_role_name(bare)
}

pub use crate::agent_types::RESERVED_AGENT_IDS;

const MAX_AGENT_ID_LEN: usize = 64;
const MAX_CUSTOM_AGENT_TAGS: usize = 32;

/// Typed error returned by [`actor_create_agent`] and [`actor_update_config`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentCrudError {
    Invalid(String),
    Conflict(String),
    NotFound(String),
    Store(String),
}

impl std::fmt::Display for AgentCrudError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(m) | Self::Conflict(m) | Self::NotFound(m) | Self::Store(m) => {
                f.write_str(m)
            }
        }
    }
}

/// Validated input for creating a new persisted agent actor node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentCreateSpec {
    pub id: String,
    pub role: AgentTypeId,
    pub model: Option<String>,
    pub display_name: Option<String>,
    pub description: Option<String>,
    pub cwd: Option<String>,
    pub host: Option<String>,
    pub tags: Vec<String>,
    pub keep_alive: bool,
}

/// Partial update applied atomically via CAS to an existing agent actor node without clobbering
/// live `heartbeat_ms`, `endpoints`, `meta` (`active_turn`, `active_form`, etc.), or unrelated
/// `spec` fields.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentUpdatePatch {
    pub role: Option<AgentTypeId>,
    pub model: Option<String>,
    pub display_name: Option<String>,
    pub description: Option<String>,
    pub cwd: Option<String>,
    pub host: Option<String>,
    pub tags: Option<Vec<String>>,
    pub keep_alive: Option<bool>,
    pub expected_version: Option<u64>,
}

/// Result of deleting an actor node and removing dangling assignment/review/work edges.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ActorDeleteReport {
    pub deleted: bool,
    pub cleaned_edges: usize,
}

/// Strictly validates a bare agent ID for creation. Fails closed on empty values, any whitespace,
/// `@` or `agent:` / `:` prefixes, invalid characters, leading `-`/`_`, and reserved names.
pub fn validate_new_agent_id(raw: &str) -> Result<String, String> {
    if raw.is_empty() {
        return Err("agent id must not be empty".into());
    }
    if raw.chars().any(char::is_whitespace) {
        return Err(format!("invalid agent id '{raw}': whitespace is not allowed"));
    }
    if raw.starts_with('@') {
        return Err(format!("invalid agent id '{raw}': omit the leading '@' prefix"));
    }
    if raw.contains(':') {
        return Err(format!(
            "invalid agent id '{raw}': omit namespace prefixes such as 'agent:' and ':' characters"
        ));
    }
    if raw.len() > MAX_AGENT_ID_LEN {
        return Err(format!("invalid agent id: exceeds {MAX_AGENT_ID_LEN} characters"));
    }
    let bytes = raw.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return Err(format!("invalid agent id '{raw}': must start with an ASCII letter or digit"));
    }
    if !bytes.iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')) {
        return Err(format!(
            "invalid agent id '{raw}': only ASCII letters, digits, '-' and '_' are allowed"
        ));
    }
    if raw.contains(impromptu_core::state::OWNER_HANDLE_DELIM) {
        return Err(format!(
            "invalid agent id '{raw}': '--' is reserved for user-owned agent handles"
        ));
    }
    let low = raw.to_ascii_lowercase();
    if RESERVED_AGENT_IDS.contains(&low.as_str()) {
        return Err(format!("agent id '{raw}' is reserved"));
    }
    let _ = canonical_agent_principal(raw)?;
    Ok(raw.to_string())
}

fn is_managed_actor_tag(tag: &str) -> bool {
    matches!(
        tag,
        TAG_ACTOR
            | TAG_AGENT
            | TAG_HUMAN
            | TAG_OFFLINE
            | TAG_RETIRED
            | TAG_STANDING
            | TAG_USER_CREATED
            | TAG_EPHEMERAL
            | "tool"
            | "disabled"
            | "pinned"
    ) || tag.starts_with(TAG_PREFIX_ROLE)
        || tag.starts_with(TAG_PREFIX_MODEL)
        || tag.starts_with(TAG_PREFIX_HOST)
        || tag.starts_with(TAG_PREFIX_EPHEMERAL_FOR)
        || tag.starts_with(TAG_PREFIX_SPAWNED_BY)
        || tag.starts_with("status:")
}

/// Returns `true` when `tag` is a known sibling `NodeKind` (distinct from `"actor"`) that must be
/// namespaced as `topic:<tag>` on actor nodes under single-kind strict `GraphSchemaRegistry`
/// enforcement. Combines the process-wide `impromptu_store::is_known_node_kind_tag` table
/// (including any overlay kinds registered by embedding hosts) with an optional store-local check
/// and standalone OSS fallback.
fn is_actor_sibling_kind_tag(_store: Option<&dyn StoreBackend>, tag: &str) -> bool {
    if tag == TAG_ACTOR {
        return false;
    }
    is_known_node_kind_tag(tag)
        || matches!(
            tag,
            "task"
                | "review"
                | "task_proposal"
                | "task_seq"
                | "task_dag_epoch"
                | "task_migration"
                | "defect_rollup"
                | "message"
                | "branch"
                | "note"
                | "goal"
                | "channel"
                | "lock"
                | "swarm_wake"
                | "fork_receipt"
                | "feedback_record"
                | "flywheel_binding"
                | "shift_left_state"
                | "flywheel_health_snapshot"
                | "media_cursor"
                | "media_item"
                | "media_cluster"
                | "media_proposal"
                | "media_budget"
                | "media_calibration"
                | "inbox"
                | "tool"
                | "blob_ref"
                | "kind:policy"
                | "kind:human"
                | "kind:agent"
                | "kind:rbac_policy"
                | "kind:plugin_policy"
                | "kind:elevation"
                | "kind:channel_acl"
                | "ui_construction"
                | "onboarding_state"
                | "artifact"
                | "artifact_version"
                | "idea"
                | "decision"
                | "cron_trigger"
                | "github_issue"
                | "github_comment"
                | "github_sync_state"
                | "github_comment_idem"
                | "github_issue_idem"
                | "reply"
        )
}

fn sanitize_actor_topic_tag(store: Option<&dyn StoreBackend>, tag: &str) -> String {
    if is_actor_sibling_kind_tag(store, tag) {
        format!("{}{tag}", impromptu_core::state::TOPIC_TAG_PREFIX)
    } else {
        tag.to_string()
    }
}

/// Validates and normalizes user-supplied custom tags on an agent, rejecting managed/system tags
/// and namespacing sibling `NodeKind` tags as `topic:<tag>`.
pub fn validate_custom_agent_tags(raw_tags: &[String]) -> Result<Vec<String>, String> {
    validate_custom_agent_tags_for_store(None, raw_tags)
}

fn validate_custom_agent_tags_for_store(
    store: Option<&dyn StoreBackend>,
    raw_tags: &[String],
) -> Result<Vec<String>, String> {
    if raw_tags.len() > MAX_CUSTOM_AGENT_TAGS {
        return Err(format!("too many tags: maximum is {MAX_CUSTOM_AGENT_TAGS}"));
    }
    let mut out = BTreeSet::new();
    for raw in raw_tags {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.len() > 64 {
            return Err(format!("tag '{trimmed}' exceeds 64 characters"));
        }
        let norm = normalize_tag(trimmed)?;
        if is_managed_actor_tag(&norm) {
            return Err(format!("tag '{trimmed}' is reserved and managed by the system"));
        }
        out.insert(sanitize_actor_topic_tag(store, &norm));
    }
    Ok(out.into_iter().collect())
}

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
    /// Editable human profile fields preserved verbatim across actor upserts/heartbeats.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bio: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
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

    /// Returns all normalized role names carried by this actor across `handles_list()` (`role:*`)
    /// and `spec.role`.
    pub fn roles_list(&self) -> Vec<String> {
        let mut roles = Vec::new();
        let mut push_role = |raw: &str| {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return;
            }
            if !roles.iter().any(|r: &String| r.eq_ignore_ascii_case(trimmed)) {
                roles.push(trimmed.to_string());
            }
        };
        for h in self.handles_list() {
            if let Some(rest) =
                h.get(..5).filter(|p| p.eq_ignore_ascii_case("role:")).map(|_| &h[5..])
            {
                push_role(rest);
            }
        }
        if let Some(spec_role) = self.spec.get("role").and_then(Value::as_str) {
            push_role(spec_role);
        }
        roles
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
        !self.offline && self.meta[crate::activity::META_ACTIVE_TURN].as_bool() == Some(true)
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

fn is_non_native_runtime_id(raw: &str) -> bool {
    let low = raw.trim().to_ascii_lowercase();
    !low.is_empty() && !crate::agent_types::NATIVE_AGENT_RUNTIMES.contains(&low.as_str())
}

/// Returns `true` when `actor` is an agent supervised by the `agent` peer-runtime
/// coordinator (`meta.managed_by == "agents"`, non-native `runtime:<id>` tag, or non-native
/// `spec.runtime`), so native `ActorBridge`/`CapacityWatchdog` never retire, page out, or
/// `proc://`-respawn it.
pub fn is_peer_runtime_actor(actor: &Actor) -> bool {
    if !actor.is_agent() || actor.is_human() {
        return false;
    }
    actor
        .meta
        .get(META_MANAGED_BY)
        .and_then(Value::as_str)
        .is_some_and(|v| v.trim().eq_ignore_ascii_case(MANAGED_BY_AGENTS))
        || actor.spec.get("runtime").and_then(Value::as_str).is_some_and(is_non_native_runtime_id)
        || actor.tags.iter().any(|t| {
            t.trim()
                .to_ascii_lowercase()
                .strip_prefix(TAG_PREFIX_RUNTIME)
                .is_some_and(is_non_native_runtime_id)
        })
}

pub fn is_protected_standing_actor(actor: &Actor) -> bool {
    if actor.is_human() && !actor.tags.iter().any(|t| t == TAG_AGENT) {
        return true;
    }
    let markers = collect_actor_marker_tags(actor);
    if markers
        .iter()
        .any(|t| is_standing_lifecycle_tag(t) || t.trim().eq_ignore_ascii_case(TAG_USER_CREATED))
    {
        return true;
    }
    if has_explicit_ephemeral_marker(actor) {
        return false;
    }
    if is_peer_runtime_actor(actor)
        || actor
            .meta
            .get(META_LIFECYCLE)
            .and_then(Value::as_str)
            .is_some_and(|v| v.trim().eq_ignore_ascii_case(TAG_STANDING))
    {
        return true;
    }
    if markers.iter().any(|t| {
        matches!(
            t.trim().to_ascii_lowercase().as_str(),
            "role:lead" | "role:reviewer" | "role:chat"
        )
    }) {
        return true;
    }
    actor.spec.get("keep_alive").and_then(Value::as_bool) == Some(true)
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
        || actor.meta.get("status").and_then(Value::as_str).is_some_and(|s| {
            matches!(s.trim().to_ascii_lowercase().as_str(), "blocked" | "needs_decision")
        })
}

/// Returns `true` when `actor` is intentionally paged out / hibernated rather than retired.
pub fn is_paged_out_actor(actor: &Actor) -> bool {
    actor.meta.get(crate::actor_bridge::watchdog::META_PAGED_OUT).and_then(Value::as_bool)
        == Some(true)
        || actor
            .meta
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("paged_out"))
        || collect_actor_marker_tags(actor)
            .iter()
            .any(|t| t.trim().eq_ignore_ascii_case("paged_out"))
}

fn is_manually_stopped_actor(actor: &Actor) -> bool {
    actor.meta.get(META_MANUALLY_STOPPED).and_then(Value::as_bool) == Some(true)
}

fn is_actively_paging_in_actor(actor: &Actor) -> bool {
    !actor.offline
        && actor.tags.iter().any(|t| t == crate::actor_bridge::TAG_STATUS_STARTING)
        && !is_retired_actor(actor)
        && !is_manually_stopped_actor(actor)
}

/// Returns `true` when `actor` is retired, manually stopped, or paged out (outside the active host
/// `before_spawn` -> `after_started` page-in window where `offline` is already cleared and
/// `status:starting` is present), fencing out late/in-flight self presence and upsert writes.
pub(crate) fn is_fenced_inactive_actor(actor: &Actor) -> bool {
    is_retired_actor(actor)
        || is_manually_stopped_actor(actor)
        || (is_paged_out_actor(actor) && !is_actively_paging_in_actor(actor))
}

pub(crate) fn fenced_inactive_actor_reason(actor: &Actor) -> &'static str {
    if is_retired_actor(actor) {
        "retired"
    } else if is_manually_stopped_actor(actor) {
        "manually stopped"
    } else {
        "paged out"
    }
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

pub fn actor_to_ui_json(actor: &Actor, stale_secs: u64, now_ms: i64) -> (bool, i64, String, Value) {
    let (online, stale, age_secs) = eval_actor_liveness(actor, stale_secs, now_ms);
    let ephemeral = is_ephemeral_actor(actor);
    let lifecycle = classify_actor_lifecycle(actor, stale_secs, now_ms);
    let retired = lifecycle == ActorLifecycle::EphemeralRetired;
    let online = online && !retired;
    let active_turn = actor.is_turn_active();
    let parent_agent_id = actor.parent_actor_id().map(|p| strip_actor_prefix(&p).to_string());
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
    let mut spec = actor.spec.clone();
    impromptu_core::state::redact_json_uri_passwords_in_place(&mut spec);
    let mut meta = actor.meta.clone();
    impromptu_core::state::redact_json_uri_passwords_in_place(&mut meta);
    let val = json!({
        "id": short_id,
        "actor_id": actor.id,
        "actor_kind": kind,
        "tags": actor.tags,
        "handles": actor.handles_list(),
        "endpoints": actor.endpoints,
        "working_on": actor.working_on,
        "active_turn": active_turn,
        "live_status": live_status,
        "ephemeral": ephemeral,
        "retired": retired,
        "lifecycle": lifecycle,
        "spec": spec,
        "meta": meta,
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

fn working_on_for_actor(store: &dyn StoreBackend, actor_id: &str) -> Result<Option<String>, String> {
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

fn working_on_map(store: &dyn StoreBackend) -> Result<BTreeMap<String, String>, String> {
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

pub fn actor_get(store: &dyn StoreBackend, id: &str) -> Result<Option<Actor>, String> {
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
    store: &dyn StoreBackend,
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
    store: &dyn StoreBackend,
    handle: Option<&str>,
    idle: Option<bool>,
) -> Result<Vec<Actor>, String> {
    actor_list(store, Some(TAG_AGENT), handle, idle)
}

/// Lists active/standing roster agent actors, excluding `EphemeralRetired` workers while keeping
/// standing agents (even when offline) and live/escalated ephemeral workers visible.
pub fn roster_agent_list(
    store: &dyn StoreBackend,
    stale_secs: u64,
    now_ms: i64,
) -> Result<Vec<Actor>, String> {
    let mut rows = agent_list(store, None, None)?;
    rows.retain(|a| is_roster_visible_actor(a, stale_secs, now_ms));
    Ok(rows)
}

/// Lists human actors (`tags` containing `["actor", "human"]`).
pub fn human_list(store: &dyn StoreBackend, handle: Option<&str>) -> Result<Vec<Actor>, String> {
    actor_list(store, Some(TAG_HUMAN), handle, None)
}

pub fn actor_delete(store: &dyn StoreBackend, caller: &Caller, id: &str) -> Result<bool, String> {
    Ok(actor_delete_with_report(store, caller, id)?.deleted)
}

/// Deletes an actor node and removes dangling `working_on`, `assigned_to`, `review_by`, and
/// `claims` edges referencing it. Non-actor-subject edges are removed atomically in the caller's
/// commit; actor-subject edges owned by the deleted agent (or another agent referencing it) are
/// removed under that edge's `src` principal immediately after a `human:*` caller's `DeleteNode`
/// commit succeeds (matching `mark_actor_offline` / `Store::delete_legacy_nodes`, because Store
/// RPC rejects external `store` principals while `ProtectedWrites` gates `DeleteNode` first).
pub fn actor_delete_with_report(
    store: &dyn StoreBackend,
    caller: &Caller,
    id: &str,
) -> Result<ActorDeleteReport, String> {
    let actor_id = canonical_actor_id(id)?;
    let Some(cur) = store.node_get(&actor_id)? else {
        return Ok(ActorDeleteReport::default());
    };
    if cur.deleted || !cur.has_tag(TAG_ACTOR) {
        return Ok(ActorDeleteReport::default());
    }
    let was_ephemeral = is_ephemeral_actor(&Actor::from_node(&cur, None));
    let actor_str = canonical_caller_principal(&caller.principal)?;
    let is_store = is_store_principal(&actor_str);
    let is_human = is_human_principal(&actor_str);
    let mut ops = Vec::new();
    let mut deferred_by_src: BTreeMap<String, Vec<CommitOp>> = BTreeMap::new();
    let mut seen_edges = BTreeSet::new();
    let mut cleaned_edges = 0usize;
    for kind in [EDGE_KIND_WORKING_ON, EDGE_KIND_ASSIGNED_TO, EDGE_KIND_REVIEW_BY, EDGE_KIND_CLAIMS]
    {
        let mut edges = store.edge_list_by_kind(Some(&actor_id), None, Some(kind))?;
        edges.extend(store.edge_list_by_kind(None, Some(&actor_id), Some(kind))?);
        for e in edges {
            if !seen_edges.insert((e.src.clone(), e.dst.clone(), kind)) {
                continue;
            }
            let Ok(dst) = Handle::parse(&e.dst) else {
                continue;
            };
            let src_is_actor = is_agent_principal(&e.src)
                || is_human_principal(&e.src)
                || is_store_principal(&e.src);
            let needs_subject = src_is_actor || is_actor_subject_edge_kind(kind);
            if !needs_subject || is_store || actor_str == e.src {
                ops.push(CommitOp::DeleteEdge {
                    actor: actor_str.clone(),
                    src: e.src,
                    dst,
                    kind: Some(kind.into()),
                });
                cleaned_edges += 1;
            } else if is_human
                && !is_store_principal(&e.src)
                && (e.src == actor_id || (e.dst == actor_id && is_agent_principal(&e.src)))
            {
                let src = e.src;
                deferred_by_src.entry(src.clone()).or_default().push(CommitOp::DeleteEdge {
                    actor: src.clone(),
                    src,
                    dst,
                    kind: Some(kind.into()),
                });
            }
        }
    }
    if store.ensure_table(&crate::edges::WatcherCursor::SCHEMA).is_ok() {
        let defer = !is_store && actor_str != actor_id;
        let actor = if defer { Caller::store().principal } else { actor_str.clone() };
        let op = CommitOp::TableDelete {
            table: "watcher_cursors".into(),
            pk: impromptu_core::state::SqlVal::Text(actor_id.clone()),
            actor: actor.clone(),
            silent: true,
        };
        if defer { deferred_by_src.entry(actor).or_default().push(op); } else { ops.push(op); }
    }
    ops.push(CommitOp::DeleteNode { id: actor_id.clone(), actor: actor_str });
    store
        .commit_as(
            caller,
            &[Precondition::NodeVersion { id: actor_id.clone(), expected: cur.version }],
            &ops,
        )
        .map_err(String::from)?;
    for (src, src_ops) in deferred_by_src {
        let count = src_ops.iter().filter(|op| matches!(op, CommitOp::DeleteEdge { .. })).count();
        let who = if is_store_principal(&src) { Caller::store() } else { Caller::raw(src) };
        match store.commit_as(&who, &[], &src_ops) {
            Ok(_) => cleaned_edges += count,
            // Scoped single-principal RPC sessions cannot act as the deleted agent principal;
            // the actor node and non-actor-subject edges are already deleted above.
            Err(CommitError::PermissionDenied(_)) => {}
            Err(e) => return Err(String::from(e)),
        }
    }
    if was_ephemeral {
        if let Err(err) =
            crate::actor_bridge::watchdog::prune_agent_skills_for_actor(store, caller, &actor_id)
        {
            eprintln!("[actors] failed to prune agent_skills for deleted '{actor_id}': {err}");
        }
    }
    Ok(ActorDeleteReport { deleted: true, cleaned_edges })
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

#[derive(Clone, Copy)]
struct ActorUpsertAuth {
    host_spawn: bool,
    require_existing: bool,
    require_online: bool,
}

pub fn actor_upsert(store: &dyn StoreBackend, caller: &Caller, req: ActorUpsertReq) -> Result<Actor, String> {
    actor_upsert_inner(
        store,
        caller,
        req,
        &[],
        ActorUpsertAuth { host_spawn: false, require_existing: false, require_online: false },
    )
}

pub(crate) fn actor_upsert_existing(
    store: &dyn StoreBackend,
    caller: &Caller,
    req: ActorUpsertReq,
) -> Result<Actor, String> {
    actor_upsert_inner(
        store,
        caller,
        req,
        &[],
        ActorUpsertAuth { host_spawn: false, require_existing: true, require_online: false },
    )
}

/// Trusted host-authorized actor registration allowing initial non-privileged `role:*` tags on
/// `caller`'s own `agent:<id>` node (`role:owner|admin|editor` still require a `human:*` caller;
/// over RPC requires host admin auth — scoped `agent:*` tokens cannot pass `delegated_tags`).
pub fn actor_upsert_host_spawn(
    store: &dyn StoreBackend,
    caller: &Caller,
    req: ActorUpsertReq,
    delegated_tags: &[String],
) -> Result<Actor, String> {
    actor_upsert_inner(
        store,
        caller,
        req,
        delegated_tags,
        ActorUpsertAuth { host_spawn: true, require_existing: false, require_online: false },
    )
}

/// Returns `true` when `actor_id` (already observed absent from active nodes) has a `node.deleted`
/// tombstone in the store's event log. Because a superseding host or `human:*` respawn makes the
/// node active (`existing.is_some()`, bypassing this check) unless deleted again, ignoring
/// `node.put` events also prevents a forged `EmitEvent("node.put")` from clearing a tombstone.
fn has_actor_delete_tombstone(store: &dyn StoreBackend, actor_id: &str) -> Result<bool, String> {
    const WINDOW: u64 = 5_000;
    let head = store.head_seq()?;
    if head == 0 {
        return Ok(false);
    }
    let Some(first) = store.events_since(0, Some(1))?.into_iter().next() else {
        return Ok(false);
    };
    let min_seq = first.seq;
    if min_seq == 0 {
        return Ok(false);
    }
    let mut hi = head;
    while hi >= min_seq {
        let lo = hi.saturating_sub(WINDOW).max(min_seq - 1);
        let mut cur = lo;
        while cur < hi {
            let step = (hi - cur).min(WINDOW) as usize;
            let batch = store.events_since(cur, Some(step))?;
            let Some(last) = batch.last() else { break };
            if last.seq <= cur {
                break;
            }
            let next_cur = last.seq;
            for ev in batch {
                if ev.seq > hi {
                    break;
                }
                if ev.kind == StoreEventKind::NodeDeleted.as_str()
                    && ev.target == actor_id
                    && ev.payload.get("id").and_then(Value::as_str) == Some(actor_id)
                {
                    return Ok(true);
                }
            }
            cur = next_cur;
        }
        hi = lo;
    }
    Ok(false)
}

fn actor_upsert_inner(
    store: &dyn StoreBackend,
    caller: &Caller,
    req: ActorUpsertReq,
    delegated_tags: &[String],
    auth: ActorUpsertAuth,
) -> Result<Actor, String> {
    let caller_principal = canonical_caller_principal(&caller.principal)?;
    let raw_id = req.id.clone().unwrap_or_else(|| caller_principal.clone());
    let actor_id = canonical_actor_id(&raw_id)?;
    let is_human = is_human_principal(&actor_id);
    let privileged_caller =
        is_human_principal(&caller_principal) || is_store_principal(&caller_principal);
    let authorized_spawn = privileged_caller || auth.host_spawn;
    let now = store.now_ms();

    for _ in 0..8 {
        let existing = store.node_get(&actor_id)?.filter(|n| !n.deleted);
        if auth.require_existing && existing.is_none() {
            return Err(format!(
                "permission denied: actor '{actor_id}' does not exist or was deleted"
            ));
        }
        if !authorized_spawn || auth.require_existing {
            match existing.as_ref() {
                Some(cur) => {
                    let cur_actor = Actor::from_node(cur, None);
                    if is_fenced_inactive_actor(&cur_actor) {
                        return Err(format!(
                            "permission denied: actor '{actor_id}' is {} and cannot self-reactivate",
                            fenced_inactive_actor_reason(&cur_actor)
                        ));
                    }
                    if auth.require_online && cur_actor.offline {
                        return Err(format!(
                            "permission denied: actor '{actor_id}' is offline and cannot set_working_on"
                        ));
                    }
                }
                None => {
                    if has_actor_delete_tombstone(store, &actor_id)? {
                        return Err(format!(
                            "permission denied: actor '{actor_id}' was deleted and cannot self-recreate"
                        ));
                    }
                }
            }
        }
        let exp_ver =
            req.expected_version.unwrap_or_else(|| existing.as_ref().map_or(0, |n| n.version));
        if let Some(exp) = req.expected_version {
            let cur_v = existing.as_ref().map_or(0, |n| n.version);
            if cur_v != exp {
                return Err(cas_conflict("actor", &actor_id, exp, cur_v));
            }
        }
        let (mut tags, extra_handles) =
            build_actor_tags_and_handles(store, &actor_id, is_human, existing.as_ref(), &req)?;
        if !privileged_caller {
            if let Some(ref cur) = existing {
                let dropped_model =
                    cur.tags.iter().any(|t| t.starts_with(TAG_PREFIX_MODEL) && !tags.contains(t));
                if dropped_model {
                    let pinned = privileged_model_tags(store, &actor_id)?;
                    if !pinned.is_empty() {
                        tags.extend(pinned);
                        tags = normalize_tags(tags)?;
                    }
                }
            }
        }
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
            tags: tags.clone(),
            owner,
            body: serde_json::to_value(&body).map_err(|e| e.to_string())?,
        }];
        crate::edges::prepare_actor_ownership_ops(
            store,
            &caller_principal,
            &actor_id,
            existing.as_ref(),
            &tags,
            Some(&body.meta),
            &mut ops,
        )?;
        if let Some(raw_wo) = &req.working_on {
            let next_wo = opt_trimmed(Some(raw_wo));
            append_working_on_ops(
                store,
                &caller_principal,
                &actor_id,
                next_wo.as_deref(),
                &mut ops,
            )?;
        }

        let pre = vec![Precondition::NodeVersion { id: actor_id.clone(), expected: exp_ver }];
        let cas_caller = Caller::raw(caller_principal.clone());
        let needs_host_delegation = auth.host_spawn
            && !privileged_caller
            && delegated_tags.is_empty()
            && match existing.as_ref() {
                Some(cur) => is_fenced_inactive_actor(&Actor::from_node(cur, None)),
                None => has_actor_delete_tombstone(store, &actor_id)?,
            };
        let commit_res = if !delegated_tags.is_empty() {
            store.commit_with_meta(
                &cas_caller.principal,
                &pre,
                &ops,
                &impromptu_core::state::CommitMeta {
                    delegated_tags: delegated_tags.to_vec(),
                    ..Default::default()
                },
            )
        } else if needs_host_delegation {
            store.commit_with_meta(
                &cas_caller.principal,
                &pre,
                &ops,
                &impromptu_core::state::CommitMeta {
                    delegated_tags: vec![TAG_ACTOR.to_string()],
                    ..Default::default()
                },
            )
        } else {
            store.commit_as(&cas_caller, &pre, &ops)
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
            Err(CommitError::PreconditionFailed(_)) => {
                let cur_v = store
                    .node_get(&actor_id)
                    .ok()
                    .flatten()
                    .filter(|n| !n.deleted)
                    .map_or(0, |n| n.version);
                return Err(cas_conflict("actor", &actor_id, exp_ver, cur_v));
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    Err(format!("actor_upsert CAS contention exceeded for '{actor_id}'"))
}

fn active_model_tag_from_parts(spec: Option<&Value>, meta: Option<&Value>) -> Option<String> {
    let raw = spec
        .and_then(|v| opt_trimmed(v.get("model").and_then(Value::as_str)))
        .or_else(|| meta.and_then(|v| opt_trimmed(v.get("model").and_then(Value::as_str))))?;
    normalize_tag(&format!("{TAG_PREFIX_MODEL}{raw}")).ok()
}

fn privileged_model_tags(store: &dyn StoreBackend, actor_id: &str) -> Result<BTreeSet<String>, String> {
    Ok(store
        .tag_entries(Some(actor_id), None, None)?
        .into_iter()
        .filter(|e| {
            e.tag.starts_with(TAG_PREFIX_MODEL)
                && (is_human_principal(&e.source) || is_store_principal(&e.source))
        })
        .map(|e| e.tag)
        .collect())
}

fn build_actor_tags_and_handles(
    store: &dyn StoreBackend,
    actor_id: &str,
    is_human: bool,
    existing: Option<&Node>,
    req: &ActorUpsertReq,
) -> Result<(Vec<String>, Vec<String>), String> {
    let mut tag_set: BTreeSet<String> = existing
        .map(|n| n.tags.iter().map(|t| sanitize_actor_topic_tag(Some(store), t)).collect())
        .unwrap_or_default();
    tag_set.insert(TAG_ACTOR.into());
    tag_set.insert(if is_human { TAG_HUMAN } else { TAG_AGENT }.into());
    tag_set.remove(TAG_OFFLINE);
    tag_set.remove(TAG_RETIRED);
    let mut req_model_tags: BTreeSet<String> = BTreeSet::new();
    for t in &req.tags {
        let nt = normalize_tag(t)?;
        if nt != TAG_OFFLINE && nt != TAG_RETIRED {
            if nt.starts_with(TAG_PREFIX_MODEL) {
                req_model_tags.insert(nt.clone());
            }
            tag_set.insert(sanitize_actor_topic_tag(Some(store), &nt));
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
            let nt = normalize_tag(&clean)?;
            if nt != TAG_OFFLINE && nt != TAG_RETIRED {
                tag_set.insert(sanitize_actor_topic_tag(Some(store), &nt));
            }
        }
    }
    // Prune stale `model:*` tags AFTER merging `req.handles`, because callers pass
    // `Actor::handles_list()` which echoes prior `model:*` tags back into `req.handles`.
    if !req_model_tags.is_empty() {
        tag_set.retain(|t| !t.starts_with(TAG_PREFIX_MODEL) || req_model_tags.contains(t));
    } else if let Some(active) = active_model_tag_from_parts(req.spec.as_ref(), req.meta.as_ref()) {
        if tag_set.iter().any(|t| t.starts_with(TAG_PREFIX_MODEL)) {
            tag_set.retain(|t| !t.starts_with(TAG_PREFIX_MODEL) || t == &active);
            tag_set.insert(active);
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
            ..Default::default()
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
    store: &dyn StoreBackend,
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
    store: &dyn StoreBackend,
    caller: &Caller,
    working_on: Option<&str>,
) -> Result<Actor, String> {
    let caller_principal = canonical_caller_principal(&caller.principal)?;
    let actor_id = canonical_actor_id(&caller_principal)?;
    let wo = opt_trimmed(working_on);
    if let Some(ref target) = wo {
        validate_id("working_on node id", target)?;
    }
    actor_upsert_inner(
        store,
        &Caller::raw(caller_principal),
        ActorUpsertReq {
            id: Some(actor_id),
            working_on: Some(wo.unwrap_or_default()),
            ..Default::default()
        },
        &[],
        ActorUpsertAuth { host_spawn: false, require_existing: true, require_online: true },
    )
}

/// Allows post-exit workspace-GC and stop/page-out cleanup patches on a `retired` actor without
/// refreshing `heartbeat_ms`, removing `TAG_OFFLINE`, or clearing any retirement marker.
fn is_retired_housekeeping_meta_patch(
    cur_meta: &serde_json::Map<String, Value>,
    key: &str,
    val: &Option<Value>,
) -> bool {
    use crate::actor_bridge::watchdog::{
        META_PAGED_OUT, META_PAGED_OUT_AT_MS, META_PAGED_OUT_REASON,
    };
    match key {
        "workspace_id" | "workspace_uri" | "workspace_backend" | "workspace_path" => true,
        META_MANUALLY_STOPPED => matches!(val, Some(Value::Bool(true)) | None),
        META_PAGED_OUT | META_PAGED_OUT_AT_MS | META_PAGED_OUT_REASON => val.is_none(),
        "last_turn_error" => val.is_none(),
        "status" => {
            val.is_none()
                && cur_meta
                    .get("status")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s.trim().eq_ignore_ascii_case("paged_out"))
        }
        _ => false,
    }
}

/// Rejects late/in-flight turn, checkpoint, and cursor writes on a `paged_out` or
/// `manually_stopped` actor while still allowing removal of any lingering active-turn key.
fn is_inactive_turn_or_checkpoint_meta_patch(
    cur_meta: &serde_json::Map<String, Value>,
    key: &str,
    val: &Option<Value>,
) -> bool {
    if crate::activity::ACTIVE_TURN_META_KEYS.contains(&key) {
        return val.is_some() || !cur_meta.contains_key(key);
    }
    matches!(
        key,
        crate::actor_bridge::watchdog::META_LAST_TURN_MS
            | crate::activity::META_LAST_TURN_DONE_MS
            | crate::activity::META_CONSUMED_WAKE_SEQ
            | crate::role_fork::META_SESSION_ID
            | crate::role_fork::META_LAST_TURN_STATUS
            | crate::role_fork::META_LAST_COMMITTED_TURN_ID
            | crate::role_fork::META_LAST_COMMITTED_SESSION_ID
            | crate::role_fork::META_LAST_COMMITTED_TAPE_PATH
            | crate::role_fork::META_LAST_COMMITTED_PREFIX_PATH
            | "last_seq"
    )
}

/// Atomically merges `(key, value)` patches (`None` removes key) into an actor's `meta` JSON map.
pub fn actor_patch_meta(
    store: &dyn StoreBackend,
    caller: &Caller,
    actor_id: &str,
    patches: impl IntoIterator<Item = (String, Option<Value>)>,
    expected_version: Option<u64>,
) -> Result<Option<Actor>, String> {
    actor_patch_field(store, caller, actor_id, false, patches, expected_version)
}

pub fn actor_patch_spec(
    store: &dyn StoreBackend,
    caller: &Caller,
    actor_id: &str,
    patches: impl IntoIterator<Item = (String, Option<Value>)>,
    expected_version: Option<u64>,
) -> Result<Option<Actor>, String> {
    actor_patch_field(store, caller, actor_id, true, patches, expected_version)
}

fn actor_patch_field(
    store: &dyn StoreBackend,
    caller: &Caller,
    actor_id: &str,
    is_spec: bool,
    patches: impl IntoIterator<Item = (String, Option<Value>)>,
    expected_version: Option<u64>,
) -> Result<Option<Actor>, String> {
    let caller_principal = canonical_caller_principal(&caller.principal)?;
    let aid = canonical_actor_id(actor_id)?;
    let privileged_caller =
        is_human_principal(&caller_principal) || is_store_principal(&caller_principal);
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
        let cur_actor = Actor::from_node(&cur, None);
        let pre_retired = is_retired_actor(&cur_actor);
        let pre_fenced = is_fenced_inactive_actor(&cur_actor);
        if is_spec && pre_retired && !privileged_caller {
            return Ok(None);
        }
        let mut body: ActorBody = serde_json::from_value(cur.body.clone()).unwrap_or_default();
        let slot = if is_spec { &mut body.spec } else { &mut body.meta };
        let mut obj = match std::mem::take(slot) {
            Value::Object(m) => m,
            _ => serde_json::Map::new(),
        };
        let mut applied_any = false;
        let mut sets_active_turn_true = false;
        for (k, v) in &patch_vec {
            if !is_spec && !privileged_caller {
                if pre_retired && !is_retired_housekeeping_meta_patch(&obj, k, v) {
                    continue;
                }
                if !pre_retired
                    && pre_fenced
                    && is_inactive_turn_or_checkpoint_meta_patch(&obj, k, v)
                {
                    continue;
                }
            }
            if !is_spec
                && k == crate::activity::META_ACTIVE_TURN
                && v.as_ref().and_then(Value::as_bool) == Some(true)
            {
                sets_active_turn_true = true;
            }
            applied_any = true;
            match v {
                Some(val) => {
                    obj.insert(k.clone(), val.clone());
                }
                None => {
                    obj.remove(k);
                }
            }
        }
        if !is_spec && !privileged_caller && !applied_any && (pre_fenced || !patch_vec.is_empty()) {
            return Ok(None);
        }
        *slot = Value::Object(obj);
        let skip_presence_refresh = !is_spec && {
            let mut next_actor = cur_actor;
            next_actor.meta = body.meta.clone();
            pre_fenced || is_fenced_inactive_actor(&next_actor)
        };
        if !is_spec && !skip_presence_refresh {
            body.heartbeat_ms = Some(store.now_ms());
        }
        let pre = vec![Precondition::NodeVersion { id: aid.clone(), expected: cur.version }];
        let mut ops = vec![CommitOp::PutNode {
            id: Some(aid.clone()),
            tags: Vec::new(),
            owner: cur.owner.clone(),
            body: serde_json::to_value(&body).map_err(|e| e.to_string())?,
        }];
        if is_spec && privileged_caller && patch_vec.iter().any(|(k, _)| k == "model") {
            append_model_tag_sync_ops(&cur, &body.spec, &caller_principal, &mut ops);
        }
        if !is_spec && !skip_presence_refresh && cur.has_tag(TAG_OFFLINE) && sets_active_turn_true {
            ops.push(CommitOp::RemoveTags {
                id: aid.clone(),
                tags: vec![TAG_OFFLINE.into()],
                actor: caller_principal.clone(),
            });
        }
        match store.commit_as(&Caller::raw(caller_principal.clone()), &pre, &ops) {
            Ok(_) => {
                let node = store
                    .node_get(&aid)?
                    .ok_or_else(|| format!("actor '{aid}' missing after patch"))?;
                let wo = working_on_for_actor(store, &aid)?;
                return Ok(Some(Actor::from_node(&node, wo)));
            }
            Err(CommitError::PreconditionFailed(_)) if expected_version.is_none() => {
                continue;
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    Err(format!("actor_patch_meta CAS contention exceeded for '{aid}'"))
}

fn append_model_tag_sync_ops(
    cur: &Node,
    spec: &Value,
    caller_principal: &str,
    ops: &mut Vec<CommitOp>,
) {
    let existing: Vec<String> =
        cur.tags.iter().filter(|t| t.starts_with(TAG_PREFIX_MODEL)).cloned().collect();
    if existing.is_empty() {
        return;
    }
    let next = active_model_tag_from_parts(Some(spec), None);
    let stale: Vec<String> =
        existing.iter().filter(|t| next.as_ref() != Some(*t)).cloned().collect();
    if !stale.is_empty() {
        ops.push(CommitOp::RemoveTags {
            id: cur.id.clone(),
            tags: stale,
            actor: caller_principal.to_string(),
        });
    }
    if let Some(tag) = next {
        if !existing.iter().any(|t| t == &tag) {
            ops.push(CommitOp::AddTags {
                id: cur.id.clone(),
                tags: vec![tag],
                actor: caller_principal.to_string(),
            });
        }
    }
}

fn validate_optional_host(raw: Option<&str>) -> Result<Option<String>, AgentCrudError> {
    let Some(h) = opt_trimmed(raw) else {
        return Ok(None);
    };
    if h.len() > 64
        || h.starts_with('-')
        || !h.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(AgentCrudError::Invalid(format!(
            "invalid host '{h}': use 1..=64 ASCII letters, digits, '.', '-', or '_'"
        )));
    }
    let _ = normalize_tag(&format!("{TAG_PREFIX_HOST}{h}")).map_err(AgentCrudError::Invalid)?;
    Ok(Some(h))
}

fn validate_optional_text(
    field: &str,
    raw: Option<&str>,
    max_len: usize,
) -> Result<Option<String>, AgentCrudError> {
    let Some(s) = opt_trimmed(raw) else {
        return Ok(None);
    };
    if s.contains('\0') {
        return Err(AgentCrudError::Invalid(format!("{field} must not contain NUL bytes")));
    }
    if s.chars().count() > max_len {
        return Err(AgentCrudError::Invalid(format!("{field} exceeds {max_len} characters")));
    }
    Ok(Some(s))
}

fn validate_optional_cwd(raw: Option<&str>) -> Result<Option<String>, AgentCrudError> {
    let Some(c) = opt_trimmed(raw) else {
        return Ok(None);
    };
    if c.starts_with('-') || c.contains('\0') || c.chars().any(char::is_control) || c.len() > 1024 {
        return Err(AgentCrudError::Invalid(format!("invalid cwd '{c}'")));
    }
    Ok(Some(c))
}

fn set_opt_spec_str(obj: &mut serde_json::Map<String, Value>, key: &str, val: Option<String>) {
    match val {
        Some(v) => {
            obj.insert(key.to_string(), Value::String(v));
        }
        None => {
            obj.remove(key);
        }
    }
}

/// Atomically creates a new `agent:<id>` actor node (`expected: 0`), failing closed on invalid,
/// reserved, or duplicate (case-insensitive) IDs. Newly created agents start marked `offline` with
/// `heartbeat_ms: None` until a live runtime registers/heartbeats.
pub fn actor_create_agent(
    store: &dyn StoreBackend,
    caller: &Caller,
    input: AgentCreateSpec,
) -> Result<Actor, AgentCrudError> {
    let caller_principal =
        canonical_caller_principal(&caller.principal).map_err(AgentCrudError::Invalid)?;
    let id = validate_new_agent_id(&input.id).map_err(AgentCrudError::Invalid)?;
    let actor_id = canonical_agent_principal(&id).map_err(AgentCrudError::Invalid)?;
    let display_name = validate_optional_text("display_name", input.display_name.as_deref(), 120)?;
    let description = validate_optional_text("description", input.description.as_deref(), 500)?;
    let cwd = validate_optional_cwd(input.cwd.as_deref())?;
    let host = validate_optional_host(input.host.as_deref())?;
    let custom_tags =
        validate_custom_agent_tags_for_store(Some(store), &input.tags).map_err(AgentCrudError::Invalid)?;

    let low = id.to_ascii_lowercase();
    for existing in actor_list(store, None, None, None).map_err(AgentCrudError::Store)? {
        if existing.short_id().eq_ignore_ascii_case(&low) {
            return Err(AgentCrudError::Conflict(format!("agent '{id}' already exists")));
        }
    }

    // Omit `TAG_OFFLINE` from the `human:*`-sourced `PutNode` so `ProtectedWrites` does not pin it
    // as a privileged tag that blocks `agent:<id>` from clearing `offline` on startup/heartbeat;
    // stamp it via `mark_actor_offline` (sourced to `agent:<id>`) immediately after creation.
    let mut tag_set = BTreeSet::from([
        TAG_ACTOR.to_string(),
        TAG_AGENT.to_string(),
        TAG_USER_CREATED.to_string(),
        input.role.tag(),
    ]);
    if input.keep_alive {
        tag_set.insert(TAG_STANDING.to_string());
    }
    if let Some(ref h) = host {
        tag_set.insert(
            normalize_tag(&format!("{TAG_PREFIX_HOST}{h}")).map_err(AgentCrudError::Invalid)?,
        );
    }
    for t in custom_tags {
        tag_set.insert(t);
    }
    let tags = normalize_tags(tag_set).map_err(AgentCrudError::Invalid)?;

    let mut spec = serde_json::Map::new();
    spec.insert("role".into(), json!(input.role.as_str()));
    spec.insert("keep_alive".into(), json!(input.keep_alive));
    set_opt_spec_str(&mut spec, "model", input.model);
    set_opt_spec_str(&mut spec, "display_name", display_name);
    set_opt_spec_str(&mut spec, "description", description);
    set_opt_spec_str(&mut spec, "cwd", cwd);
    set_opt_spec_str(&mut spec, "host", host);

    let body = ActorBody {
        endpoints: Vec::new(),
        spec: Value::Object(spec),
        meta: json!({ "status": TAG_OFFLINE }),
        heartbeat_ms: None,
        ..Default::default()
    };
    let mut ops = vec![CommitOp::PutNode {
        id: Some(actor_id.clone()),
        tags: tags.clone(),
        owner: caller_principal.clone(),
        body: serde_json::to_value(&body).map_err(|e| AgentCrudError::Store(e.to_string()))?,
    }];
    crate::edges::prepare_actor_ownership_ops(
        store,
        &caller_principal,
        &actor_id,
        None,
        &tags,
        Some(&body.meta),
        &mut ops,
    )
    .map_err(AgentCrudError::Invalid)?;
    let pre = vec![Precondition::NodeVersion { id: actor_id.clone(), expected: 0 }];
    match store.commit_as(&Caller::raw(caller_principal), &pre, &ops) {
        Ok(res) => {
            let node = res
                .nodes
                .into_iter()
                .find(|n| n.id == actor_id)
                .ok_or_else(|| AgentCrudError::Store(format!("actor '{actor_id}' missing")))?;
            mark_actor_offline(store, &actor_id);
            let final_node = store
                .node_get(&actor_id)
                .map_err(AgentCrudError::Store)?
                .filter(|n| !n.deleted)
                .unwrap_or(node);
            Ok(Actor::from_node(&final_node, None))
        }
        Err(CommitError::PreconditionFailed(_)) => {
            Err(AgentCrudError::Conflict(format!("agent '{id}' already exists")))
        }
        Err(CommitError::Validation(m)) => Err(AgentCrudError::Invalid(m)),
        Err(e) => Err(AgentCrudError::Store(e.to_string())),
    }
}

/// Atomically updates an existing agent's configured `role`, `model`, metadata (`display_name`,
/// `description`, `cwd`, `host`), custom `tags`, and `keep_alive` flag via CAS without modifying
/// `heartbeat_ms`, `endpoints`, live `meta` (`active_turn`, `active_form`, etc.), or unrelated
/// `spec` entries.
pub fn actor_update_config(
    store: &dyn StoreBackend,
    caller: &Caller,
    actor_id: &str,
    patch: AgentUpdatePatch,
) -> Result<Actor, AgentCrudError> {
    let caller_principal =
        canonical_caller_principal(&caller.principal).map_err(AgentCrudError::Invalid)?;
    let aid = canonical_agent_principal(actor_id).map_err(AgentCrudError::Invalid)?;
    let display_name = match patch.display_name.as_deref() {
        Some(v) => Some(validate_optional_text("display_name", Some(v), 120)?),
        None => None,
    };
    let description = match patch.description.as_deref() {
        Some(v) => Some(validate_optional_text("description", Some(v), 500)?),
        None => None,
    };
    let cwd = match patch.cwd.as_deref() {
        Some(v) => Some(validate_optional_cwd(Some(v))?),
        None => None,
    };
    let host = match patch.host.as_deref() {
        Some(v) => Some(validate_optional_host(Some(v))?),
        None => None,
    };
    let custom_tags = match patch.tags.as_deref() {
        Some(ts) => {
            Some(validate_custom_agent_tags_for_store(Some(store), ts).map_err(AgentCrudError::Invalid)?)
        }
        None => None,
    };

    for _ in 0..8 {
        let Some(cur) = store
            .node_get(&aid)
            .map_err(AgentCrudError::Store)?
            .filter(|n| !n.deleted && n.has_tag(TAG_ACTOR) && !n.has_tag(TAG_HUMAN))
        else {
            return Err(AgentCrudError::NotFound(format!(
                "agent '{}' not found",
                strip_agent_prefix(&aid)
            )));
        };
        if let Some(exp) = patch.expected_version {
            if cur.version != exp {
                return Err(AgentCrudError::Conflict(cas_conflict(
                    "actor",
                    &aid,
                    exp,
                    cur.version,
                )));
            }
        }
        let mut body: ActorBody = serde_json::from_value(cur.body.clone()).unwrap_or_default();
        let mut spec = match std::mem::take(&mut body.spec) {
            Value::Object(m) => m,
            _ => serde_json::Map::new(),
        };
        let mut add_tags = BTreeSet::new();
        let mut remove_tags = BTreeSet::new();

        if let Some(ref role) = patch.role {
            let new_tag = role.tag();
            spec.insert("role".into(), json!(role.as_str()));
            for t in &cur.tags {
                if t.starts_with(TAG_PREFIX_ROLE) && *t != new_tag {
                    remove_tags.insert(t.clone());
                }
            }
            if !cur.tags.iter().any(|t| t == &new_tag) {
                add_tags.insert(new_tag);
            }
        }
        if let Some(ref model) = patch.model {
            spec.insert("model".into(), json!(model));
        }
        if let Some(ref v) = display_name {
            set_opt_spec_str(&mut spec, "display_name", v.clone());
        }
        if let Some(ref v) = description {
            set_opt_spec_str(&mut spec, "description", v.clone());
        }
        if let Some(ref v) = cwd {
            set_opt_spec_str(&mut spec, "cwd", v.clone());
        }
        if let Some(ref v) = host {
            set_opt_spec_str(&mut spec, "host", v.clone());
            let next_tag = v
                .as_deref()
                .map(|h| normalize_tag(&format!("{TAG_PREFIX_HOST}{h}")))
                .transpose()
                .map_err(AgentCrudError::Invalid)?;
            for t in &cur.tags {
                if t.starts_with(TAG_PREFIX_HOST) && next_tag.as_ref() != Some(t) {
                    remove_tags.insert(t.clone());
                }
            }
            if let Some(nt) = next_tag {
                if !cur.tags.iter().any(|t| t == &nt) {
                    add_tags.insert(nt);
                }
            }
        }
        if let Some(ka) = patch.keep_alive {
            spec.insert("keep_alive".into(), json!(ka));
            if ka {
                if !cur.tags.iter().any(|t| t == TAG_STANDING) {
                    add_tags.insert(TAG_STANDING.to_string());
                }
            } else if cur.tags.iter().any(|t| t == TAG_STANDING) {
                remove_tags.insert(TAG_STANDING.to_string());
            }
        }
        if let Some(ref wanted) = custom_tags {
            let wanted_set: BTreeSet<&str> = wanted.iter().map(String::as_str).collect();
            for t in &cur.tags {
                if !is_managed_actor_tag(t) && !wanted_set.contains(t.as_str()) {
                    remove_tags.insert(t.clone());
                }
            }
            for t in wanted {
                if !cur.tags.iter().any(|c| c == t) {
                    add_tags.insert(t.clone());
                }
            }
        }

        body.spec = Value::Object(spec);
        let mut ops = vec![CommitOp::PutNode {
            id: Some(aid.clone()),
            tags: Vec::new(),
            owner: cur.owner.clone(),
            body: serde_json::to_value(&body).map_err(|e| AgentCrudError::Store(e.to_string()))?,
        }];
        if patch.model.is_some() {
            append_model_tag_sync_ops(&cur, &body.spec, &caller_principal, &mut ops);
        }
        if !remove_tags.is_empty() {
            ops.push(CommitOp::RemoveTags {
                id: aid.clone(),
                tags: remove_tags.into_iter().collect(),
                actor: caller_principal.clone(),
            });
        }
        if !add_tags.is_empty() {
            ops.push(CommitOp::AddTags {
                id: aid.clone(),
                tags: add_tags.into_iter().collect(),
                actor: caller_principal.clone(),
            });
        }
        let pre = vec![Precondition::NodeVersion { id: aid.clone(), expected: cur.version }];
        match store.commit_as(&Caller::raw(caller_principal.clone()), &pre, &ops) {
            Ok(_) => {
                let node = store
                    .node_get(&aid)
                    .map_err(AgentCrudError::Store)?
                    .ok_or_else(|| AgentCrudError::Store(format!("actor '{aid}' missing")))?;
                let wo = working_on_for_actor(store, &aid).map_err(AgentCrudError::Store)?;
                return Ok(Actor::from_node(&node, wo));
            }
            Err(CommitError::PreconditionFailed(_)) if patch.expected_version.is_none() => {
                continue;
            }
            Err(CommitError::PreconditionFailed(m)) => return Err(AgentCrudError::Conflict(m)),
            Err(CommitError::Validation(m)) => return Err(AgentCrudError::Invalid(m)),
            Err(e) => return Err(AgentCrudError::Store(e.to_string())),
        }
    }
    Err(AgentCrudError::Conflict(format!(
        "actor_update_config CAS contention exceeded for '{aid}'"
    )))
}

pub fn actor_merge_meta(
    store: &dyn StoreBackend,
    caller: &Caller,
    key: &str,
    value: Value,
) -> Result<bool, String> {
    let caller_principal = canonical_caller_principal(&caller.principal)?;
    Ok(actor_patch_meta(store, caller, &caller_principal, [(key.to_owned(), Some(value))], None)?
        .is_some())
}

pub fn touch_actor_heartbeat(store: &dyn StoreBackend, id: &str) {
    touch_actor_heartbeat_inner(store, id, false, || true);
}

/// Refreshes `heartbeat_ms` for an actively running actor and clears any stale `offline` tag
/// only while `still_running()` stays true across each Store read + CAS attempt (and never
/// un-offlines a `paged_out` actor).
pub fn touch_actor_heartbeat_online_if(store: &dyn StoreBackend, id: &str, still_running: impl Fn() -> bool) {
    touch_actor_heartbeat_inner(store, id, true, still_running);
}

fn touch_actor_heartbeat_inner(
    store: &dyn StoreBackend,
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
        if is_fenced_inactive_actor(&cur_actor) {
            return;
        }
        let mut body: ActorBody = serde_json::from_value(cur.body).unwrap_or_default();
        body.heartbeat_ms = Some(now);
        let active_model_tag = active_model_tag_from_parts(Some(&body.spec), Some(&body.meta));
        let Ok(val) = serde_json::to_value(&body) else { return };
        let mut ops = vec![CommitOp::PutNode {
            id: Some(aid.clone()),
            tags: Vec::new(),
            owner: cur.owner.clone(),
            body: val,
        }];
        let mut remove_tags = Vec::new();
        if clear_offline && had_offline {
            remove_tags.push(TAG_OFFLINE.to_string());
        }
        if let Some(ref active) = active_model_tag {
            let stale: Vec<String> = cur
                .tags
                .iter()
                .filter(|t| t.starts_with(TAG_PREFIX_MODEL) && *t != active)
                .cloned()
                .collect();
            if !stale.is_empty() {
                if let Ok(pinned) = privileged_model_tags(store, &aid) {
                    let removable: Vec<String> =
                        stale.into_iter().filter(|t| !pinned.contains(t)).collect();
                    if !removable.is_empty() {
                        remove_tags.extend(removable);
                        if !cur.tags.iter().any(|t| t == active) {
                            ops.push(CommitOp::AddTags {
                                id: aid.clone(),
                                tags: vec![active.clone()],
                                actor: aid.clone(),
                            });
                        }
                    }
                }
            }
        }
        if !remove_tags.is_empty() {
            ops.push(CommitOp::RemoveTags {
                id: aid.clone(),
                tags: remove_tags,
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

pub fn mark_actor_offline(store: &dyn StoreBackend, id: &str) {
    mark_actor_offline_as(store, None, id);
}

pub fn mark_actor_offline_as(store: &dyn StoreBackend, caller: Option<&Caller>, id: &str) {
    let Ok(aid) = canonical_actor_id(id) else { return };
    let caller_principal = caller
        .and_then(|c| canonical_caller_principal(&c.principal).ok())
        .unwrap_or_else(|| aid.clone());
    for _ in 0..4 {
        let Some(cur) =
            store.node_get(&aid).ok().flatten().filter(|n| !n.deleted && n.has_tag(TAG_ACTOR))
        else {
            return;
        };
        let was_offline = cur.has_tag(TAG_OFFLINE);
        let mut body: ActorBody = serde_json::from_value(cur.body).unwrap_or_default();
        let mut meta_changed = false;
        if let Some(obj) = body.meta.as_object_mut() {
            meta_changed = crate::activity::clear_active_turn_meta(obj);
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
        if ops.is_empty() {
            return;
        }
        match store.commit_as(
            &Caller::raw(caller_principal.clone()),
            &[Precondition::NodeVersion { id: aid.clone(), expected: cur.version }],
            &ops,
        ) {
            Err(CommitError::PreconditionFailed(_)) => continue,
            _ => return,
        }
    }
}

/// Marks an exited ephemeral actor `offline` + `retired` with structured `meta.retired` metadata
/// while preserving its `Actor` node (for workspace GC / audit / deferred reap) and leaving all
/// task, message, and trace attribution nodes untouched.
pub fn mark_actor_retired_as(
    store: &dyn StoreBackend,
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
            meta_changed |= crate::activity::clear_active_turn_meta(obj);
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
        let prune_caller = Caller::raw(caller_principal.clone());
        if !ops.is_empty() {
            match store.commit_as(
                &prune_caller,
                &[Precondition::NodeVersion { id: aid.clone(), expected: cur.version }],
                &ops,
            ) {
                Ok(_) => {}
                Err(CommitError::PreconditionFailed(_)) => continue,
                Err(e) => return Err(e.to_string()),
            }
        }
        if let Err(err) =
            crate::actor_bridge::watchdog::prune_agent_skills_for_actor(store, &prune_caller, &aid)
        {
            eprintln!("[actors] failed to prune agent_skills for retired '{aid}': {err}");
        }
        return Ok(true);
    }
    Err(format!("mark_actor_retired_as CAS contention exceeded for '{aid}'"))
}

pub fn actor_cursor_get(store: &dyn StoreBackend, id: &str) -> Result<Option<u64>, String> {
    Ok(actor_get(store, id)?.and_then(|a| a.meta["last_seq"].as_u64()))
}

pub fn actor_cursor_set(store: &dyn StoreBackend, id: &str, seq: u64) -> Result<bool, String> {
    let aid = canonical_actor_id(id)?;
    actor_merge_meta(store, &Caller::raw(aid), "last_seq", json!(seq))
}

pub(crate) fn actor_has_fresh_review_verdict(
    store: &dyn StoreBackend,
    actor_id: &str,
    task: &Node,
    review_by_created_at: Option<i64>,
) -> bool {
    let task_dst = Handle::Node(task.id.clone()).as_str();
    let rb_ts = review_by_created_at.or_else(|| {
        store
            .edge_list_by_kind(Some(&task.id), Some(actor_id), Some(EDGE_KIND_REVIEW_BY))
            .ok()
            .and_then(|edges| edges.into_iter().map(|e| e.created_at).max())
    });
    let in_review = crate::store_util::status_of(&task.tags, &task.body).as_deref()
        == Some(crate::review_gate::STATUS_IN_REVIEW_NAME);
    let stage_ms = in_review
        .then(|| task.body.get("stage_entered_ms").and_then(Value::as_i64).filter(|&v| v > 0))
        .flatten();
    let floor_ms = rb_ts.unwrap_or(0).max(stage_ms.unwrap_or(0));
    [EDGE_KIND_APPROVES, EDGE_KIND_REQUESTS_CHANGES].into_iter().any(|kind| {
        store
            .edge_list_by_kind(Some(actor_id), Some(&task_dst), Some(kind))
            .unwrap_or_default()
            .iter()
            .any(|e| e.created_at >= floor_ms)
    })
}

pub fn actor_active_node_ids(store: &dyn StoreBackend, principal: &str) -> Vec<String> {
    let Ok(aid) = canonical_actor_id(principal) else {
        return Vec::new();
    };
    let mut direct: BTreeSet<String> =
        working_on_for_actor(store, &aid).ok().flatten().into_iter().collect();
    for kind in [EDGE_KIND_ASSIGNED_TO, EDGE_KIND_CLAIMS] {
        direct.extend(
            store
                .edge_list_by_kind(None, Some(&aid), Some(kind))
                .unwrap_or_default()
                .into_iter()
                .map(|e| e.src),
        );
    }
    let mut review_by_ts: BTreeMap<String, i64> = BTreeMap::new();
    for e in store.edge_list_by_kind(None, Some(&aid), Some(EDGE_KIND_REVIEW_BY)).unwrap_or_default()
    {
        review_by_ts.entry(e.src).and_modify(|ts| *ts = (*ts).max(e.created_at)).or_insert(e.created_at);
    }
    let mut ids = direct.clone();
    ids.extend(review_by_ts.keys().cloned());
    ids.into_iter()
        .filter(|id| {
            let Some(node) = store.node_get(id).ok().flatten() else {
                return false;
            };
            if node.deleted
                || node.has_tag(TAG_ACTOR)
                || crate::conversation::is_chat_message_node(&node)
                || crate::waiting::is_inactive_work_node(&node)
            {
                return false;
            }
            direct.contains(id)
                || (crate::store_util::status_of(&node.tags, &node.body).as_deref()
                    == Some(crate::review_gate::STATUS_IN_REVIEW_NAME)
                    && !actor_has_fresh_review_verdict(
                        store,
                        &aid,
                        &node,
                        review_by_ts.get(id).copied(),
                    ))
        })
        .collect()
}

/// Allocates the next unused `agent:<prefix><N>` principal for `agent_type` (mapping `/` in nested
/// types such as `cos/workflow-auditor` to `-`).
pub fn next_agent_principal<'a>(
    store: &dyn StoreBackend,
    agent_type: &AgentTypeId,
    extra: impl IntoIterator<Item = &'a str>,
) -> Result<String, String> {
    let ag = agent_list(store, None, None)?;
    let mut ids: Vec<&str> = extra.into_iter().map(strip_agent_prefix).collect();
    ids.extend(ag.iter().map(Actor::short_id));
    let prefix = agent_type.principal_prefix();
    Ok(format!("agent:{}", next_numbered_id(&prefix, ids)))
}

pub fn next_worker_principal<'a>(
    store: &dyn StoreBackend,
    extra: impl IntoIterator<Item = &'a str>,
) -> Result<String, String> {
    next_agent_principal(store, &AgentTypeId::worker(), extra)
}

#[cfg(test)]
mod profile_preservation_tests {
    use super::*;

    #[test]
    fn build_actor_body_preserves_human_profile_fields_and_omits_when_unset() {
        let avatar = format!("/api/v1/blobs/{}", "a".repeat(64));
        let existing = Node {
            id: "human:alice".into(),
            tags: vec![TAG_ACTOR.into(), TAG_HUMAN.into()],
            owner: "human:alice".into(),
            body: json!({
                "display_name": "Alice Chen",
                "handle": "alice.c",
                "title": "Staff Engineer",
                "bio": "Building tools.\nLine two.",
                "avatar": avatar,
                "meta": { "paged_out": false },
            }),
            version: 2,
            updated_at: 100,
            deleted: false,
        };
        let req = ActorUpsertReq {
            meta: Some(json!({ "paged_out": true })),
            ..Default::default()
        };
        let next = build_actor_body(true, 200, Some(&existing), &req, Vec::new()).unwrap();
        let encoded = serde_json::to_value(&next).unwrap();
        assert_eq!(encoded["display_name"], "Alice Chen");
        assert_eq!(encoded["handle"], "alice.c");
        assert_eq!(encoded["title"], "Staff Engineer");
        assert_eq!(encoded["bio"], "Building tools.\nLine two.");
        assert_eq!(encoded["avatar"], avatar);
        assert_eq!(encoded["meta"]["paged_out"], true);

        let empty = build_actor_body(false, 200, None, &ActorUpsertReq::default(), Vec::new()).unwrap();
        let empty_json = serde_json::to_value(&empty).unwrap();
        for key in ["display_name", "handle", "title", "bio", "avatar"] {
            assert!(empty_json.get(key).is_none(), "unset {key} must be omitted");
        }
    }
}
