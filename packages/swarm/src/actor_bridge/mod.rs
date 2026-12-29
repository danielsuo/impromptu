//! `ActorBridge` (Agent scope) & `ActorLiveness` (Store scope): symmetric `Handle::Human` /
//! `Handle::Agent` addressing (`human://` & `agent://`), synchronous `spawn.before` Actor Node
//! pre-commit + constant-time HMAC child token minting, supervisor control-event dispatch,
//! heartbeat TTL liveness, and Store-backed agent lifecycle/escalation wiring.

type StoreBackendHandle = Arc<dyn StoreBackend>;
type ChildStoreAndExtras = (StoreBackendHandle, Vec<StoreBackendHandle>, Option<String>, bool);
type RunningChildStores = (String, StoreBackendHandle, Vec<StoreBackendHandle>);
pub(crate) mod escalation;
mod liveness;
mod pre_promote;
mod relay;
mod review_reconcile;
mod spawn_ext;
mod store_wiring;
pub(crate) mod watchdog;
pub(crate) use watchdog::{
    collect_active_locks, is_bound_task_retirable, is_infra_node, is_owned_by_supervisor,
    is_terminal_node, is_workspace_dirty_err, is_workspace_not_found_err, live_store_parents,
};

pub use escalation::{attach_error_escalation, ErrorRelay};
pub use liveness::ActorLiveness;
pub use pre_promote::{
    format_pre_promote_resume_brief, install_pre_promote_handler, load_pre_promote_checkpoint,
    load_unconsumed_pre_promote_checkpoint, mark_pre_promote_checkpoint_consumed,
    pre_promote_checkpoint_node_id, PrePromoteAckEvent, PrePromoteAckStatus, PrePromoteCheckpoint,
    PrePromoteConfig, PrePromoteEvent, PrePromoteHandle, PrePromoteHandleOutcome, PrePromoteKey,
    EVENT_PRE_PROMOTE, EVENT_PRE_PROMOTE_ACK, PRE_PROMOTE_ACK_NODE, PRE_PROMOTE_DRAIN_NODE,
    PRE_PROMOTE_RESUME_PREFIX, PRE_PROMOTE_SCHEMA_VERSION, PRE_PROMOTE_TARGET_PREFIX,
    STATE_PRE_PROMOTE_CHECKPOINT, TARGET_PRE_PROMOTE_ACK, TARGET_PRE_PROMOTE_DRAIN,
};
pub use review_reconcile::{
    load_pending_in_review_cards, InReviewReconcileConfig, InReviewReconciler, PendingReviewCard,
    DEFAULT_IN_REVIEW_COOLDOWN_MS, DEFAULT_IN_REVIEW_POLL_INTERVAL_MS,
    DEFAULT_IN_REVIEW_STARTUP_DELAY_MS, IN_REVIEW_RECONCILE_PREFIX, IN_REVIEW_RECONCILE_SOURCE,
};
pub use store_wiring::{
    register_agent_spec, register_agent_tools, wire_store_agent_lifecycle, StoreAgentSpec,
    StoreWireResult, StoreWiringOpts, WiredStore, EVENT_WAKE_RETRY_EXHAUSTED,
    MAX_WAKE_CRASH_ATTEMPTS, REPLY_BOUNDARY_PROMPT,
};
pub use watchdog::{
    ephemeral_for_tasks, has_live_child_processes, is_actor_node_wakeable, is_ephemeral_agent,
    is_paged_out_actor, is_paged_out_wakeable_actor, prune_agent_state_nodes, AgentCapacityEntry,
    CapacitySweepReport, CapacityWatchdogConfig, NudgeAction, NudgeKind, SwarmCapacityWatchdog,
    WatchdogActionKind, WatchdogActionReport, WatchdogSkip, WatchdogSkipReason,
    DEFAULT_PAGE_IN_BACKOFF_MS, DEFAULT_PAGE_IN_MAX_ATTEMPTS, DEFAULT_PAGE_OUT_IDLE_MINS,
    EVENT_AGENT_PAGED_IN, EVENT_AGENT_PAGED_OUT, EVENT_AGENT_PAGE_IN_FAILED, EVENT_AGENT_RETIRED,
    MAX_PAGE_IN_BACKOFF_MS, META_LAST_TURN_MS, META_PAGED_OUT, META_PAGED_OUT_AT_MS,
    META_PAGED_OUT_REASON,
};

use crate::actors::{actor_get, canonical_actor_id, strip_agent_prefix};
use crate::edges::{is_node_ready, EDGE_KIND_ASSIGNED_TO, EVENT_KIND_STEER};
use crate::process::opt_trimmed;
use crate::role_fork::{
    collect_turn_start_appended_messages, extract_turn_active_threads,
    extract_turn_tape_parent_node, extract_turn_tape_pointers, is_fork_actor, is_fork_process_env,
    load_fork_prefix_snapshot_for_actor, persist_turn_done_checkpoint,
    record_actor_turn_checkpoint_inner, resolve_actor_role, resolve_partition_state_root,
    ForkStoreContext, ForkWakeRequest, PartitionCheckpointCtx, RoleForkConfig,
    RoleForkCoordinator, TurnCheckpoint, WakeForkDecision,
};
use crate::spawn::{
    SpawnHandle, EVENT_SPAWN_BEFORE, EVENT_SPAWN_EXITED, EVENT_SPAWN_RELOADED, EVENT_SPAWN_STARTED,
};
use crate::task_dispatch::{
    TaskDispatchConfig, TAG_CIRCUIT_OPEN, TAG_PARKED, TAG_STATUS_APPROVED, TAG_STATUS_BLOCKED,
    TAG_STATUS_DONE, TAG_STATUS_IN_PROGRESS, TAG_STATUS_IN_REVIEW, TAG_TASK,
};
use impromptu_core::agent::models_wire::{BillingScope, QuotaScope};
use impromptu_core::{Context, Event, EventQueue, Func, Input, Output, Plugin};
use impromptu_core::agent::model::{push_turn_patch, read_turn_state};
use impromptu_core::agent::{Message, StatePatch, TurnDirective};
use impromptu_core::tool::ContextToolExt;
use crate::agent_types::{AgentCatalog, DeployStoreBinding, StoreAccessMode};
use impromptu_core::state::{epoch_now_ms, Handle, Node, StoreEvent};
use crate::store_config::SwarmStoreConfig;
use crate::store_host::{
    backends_share_storage, ctx_swarm_store_host, resolve_ctx_attached_backend,
    resolve_ctx_turn_resolver, SwarmBackendSlot, SwarmStoreHost,
};
use impromptu_core::state::{
    is_memory_target, is_remote_store_target, owned_agent_namespace_owner,
    parse_trusted_stores_map, read_wake_origin, redact_store_uri,
    resolve_store_members_caller_auth, store_members_is_populated, truncate_preview_chars,
    trusted_store_is_read_only, trusted_stores_primary_alias, turn_store_scope_from_trusted,
    validate_store_identifier, StoreAccessKind, StoreBackend,
    StoreBackendExt, StoreProfile, DEFAULT_STORE_ALIAS, META_WAKE_ORIGIN_KEY,
};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

pub const ACTOR_BRIDGE_NAME: &str = "actor_bridge";
pub const ACTOR_LIVENESS_NAME: &str = "actor_liveness";
pub const HUMAN_SCHEME: &str = "human";
pub const EVENT_TRACE_ACTOR_OFFLINE: &str = "trace.actor_offline";
pub const TAG_STATUS_STARTING: &str = "status:starting";
pub const DEFAULT_ACTOR_TTL_MS: i64 = 120_000;
pub const IN_PROGRESS_CARD_PREFIX: &str = "[in_progress_card]";
pub const IN_PROGRESS_BRIEFING_SOURCE: &str = "actor_bridge:in_progress_card";
pub const IN_PROGRESS_NUDGE_SOURCE: &str = "actor_bridge:in_progress_nudge";
pub const DEFAULT_IN_PROGRESS_NUDGE_BACKOFF_MS: u64 = 30_000;
pub const MAX_IN_PROGRESS_NUDGE_BACKOFF_MS: u64 = 300_000;
pub const DEFAULT_INPROC_HEARTBEAT_INTERVAL_SECS: u64 = 30;
const MAX_BRIEFING_CARDS: usize = 8;
const MAX_BRIEFING_TITLE_CHARS: usize = 120;
const MAX_BRIEFING_ACTIVE_FORM_CHARS: usize = 160;
const MAX_BRIEFING_META_CHARS: usize = 128;

/// Configuration for [`ActorBridge`].
#[derive(Clone)]
pub struct ActorBridgeConfig {
    pub store: Arc<dyn StoreBackend>,
    pub extra_stores: Vec<Arc<dyn StoreBackend>>,
    pub store_host: Option<Arc<dyn SwarmStoreHost>>,
    pub spawn: SpawnHandle,
    pub default_model: Option<String>,
    pub config_path: Option<PathBuf>,
    pub store_socket: Option<PathBuf>,
    /// Optional explicit HMAC secret (used in direct/test mode; otherwise resolved from `store_socket`).
    pub store_secret: Option<Vec<u8>>,
    pub auth_scope: Option<String>,
    pub human_sink: Option<EventQueue>,
    pub poll_control_events: bool,
}

impl ActorBridgeConfig {
    #[must_use]
    pub fn with_store_host(mut self, host: Arc<dyn SwarmStoreHost>) -> Self {
        self.store_host = Some(host);
        self
    }

    pub fn new(store: impl Into<Arc<dyn StoreBackend>>, spawn: SpawnHandle) -> Self {
        let store = store.into();
        let persistent = spawn.config().persistent;
        let cfg_p = spawn.config().config_path;
        Self {
            store,
            store_host: None,
            extra_stores: Vec::new(),
            spawn,
            default_model: None,
            config_path: cfg_p,
            store_socket: None,
            store_secret: None,
            auth_scope: None,
            human_sink: None,
            poll_control_events: persistent,
        }
    }
}

/// Optional authorization callback invoked by [`ActorBridge::handle_control_event`] for
/// non-human `supervisor:*` agent-management control events.
pub type ControlAuthorizer = Arc<dyn Fn(&impromptu_core::state::StoreEvent) -> bool + Send + Sync>;

const REVOKED_ACTOR_TAGS: [&str; 4] =
    ["disabled", "status:suspended", "role:revoked", "rbac:denied"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum BridgeTenancy {
    SingleUser,
    MultiUser { members_populated: bool },
}

fn probe_multi_user_tenancy(store: &dyn StoreBackend) -> Result<BridgeTenancy, String> {
    if store_members_is_populated(store)? {
        return Ok(BridgeTenancy::MultiUser { members_populated: true });
    }
    if store.is_multi_user()? {
        Ok(BridgeTenancy::MultiUser { members_populated: false })
    } else {
        Ok(BridgeTenancy::SingleUser)
    }
}

fn is_default_human(principal: &str) -> bool {
    principal
        .trim()
        .eq_ignore_ascii_case(impromptu_core::state::DEFAULT_HUMAN_PRINCIPAL)
}

fn node_is_revoked(node: &Node) -> bool {
    !node.deleted
        && node.tags.iter().any(|tag| {
            let t = tag.trim();
            REVOKED_ACTOR_TAGS.iter().any(|rev| t.eq_ignore_ascii_case(rev))
        })
}

fn single_node_is_unrevoked(store: &dyn StoreBackend, id: &str) -> bool {
    matches!(store.node_get(id), Ok(node) if !node.as_ref().is_some_and(node_is_revoked))
}

fn principal_is_unrevoked(store: &dyn StoreBackend, principal: &str) -> bool {
    let p = principal.trim();
    if p.is_empty() || !single_node_is_unrevoked(store, p) {
        return false;
    }
    let lc = p.to_ascii_lowercase();
    lc == p || single_node_is_unrevoked(store, &lc)
}

fn actor_is_unrevoked(store: &dyn StoreBackend, actor: &str, ctrl: Option<&str>) -> bool {
    principal_is_unrevoked(store, actor) && ctrl.is_none_or(|c| principal_is_unrevoked(store, c))
}

fn human_node_is_active_owner(store: &dyn StoreBackend, principal: &str) -> bool {
    let Ok(p) = impromptu_core::state::validate_id("principal", principal) else {
        return false;
    };
    if !impromptu_core::state::is_human_principal(p) || is_default_human(p) {
        return false;
    }
    let Ok(Some(node)) = store.node_get(p) else {
        return false;
    };
    if node.deleted || !node.has_tag("role:owner") || node_is_revoked(&node) {
        return false;
    }
    let lc = p.to_ascii_lowercase();
    lc == p || single_node_is_unrevoked(store, &lc)
}

fn wake_actor_provenance(
    store: &dyn StoreBackend,
    members_populated: bool,
    actor: &str,
) -> impromptu_core::state::CommitProvenance {
    use impromptu_core::state::CommitProvenance;
    let Ok(a) = impromptu_core::state::validate_id("principal", actor) else {
        return CommitProvenance::UntrustedData;
    };
    let (ctrl, cap) = if impromptu_core::state::is_human_principal(a) {
        if is_default_human(a) {
            return CommitProvenance::UntrustedData;
        }
        (None, CommitProvenance::Directive)
    } else if let Some(ctrl) = owned_agent_namespace_owner(a) {
        if is_default_human(&ctrl) {
            return CommitProvenance::UntrustedData;
        }
        (Some(ctrl), CommitProvenance::Request)
    } else {
        return CommitProvenance::UntrustedData;
    };
    if !members_populated {
        let ok = match ctrl.as_deref() {
            None => human_node_is_active_owner(store, a),
            Some(c) => human_node_is_active_owner(store, c) && principal_is_unrevoked(store, a),
        };
        return if ok { cap } else { CommitProvenance::UntrustedData };
    }
    let prov = match resolve_store_members_caller_auth(
        store,
        a,
    ) {
        Ok(Some(auth)) => auth.provenance.unwrap_or(CommitProvenance::UntrustedData).min(cap),
        Ok(None) | Err(_) => CommitProvenance::UntrustedData,
    };
    if prov == CommitProvenance::UntrustedData || !actor_is_unrevoked(store, a, ctrl.as_deref()) {
        return CommitProvenance::UntrustedData;
    }
    prov
}

pub(super) fn stamp_wake_provenance(store: &dyn StoreBackend, wake_ev: &StoreEvent, mut out: Event) -> Event {
    use impromptu_core::state::CommitProvenance;
    let parse_decl = |v: &Value| match v.get("provenance") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            Some(CommitProvenance::parse(s).unwrap_or(CommitProvenance::UntrustedData))
        }
        Some(_) => Some(CommitProvenance::UntrustedData),
    };
    let prov = match probe_multi_user_tenancy(store) {
        Ok(BridgeTenancy::SingleUser) => return out,
        Err(_) => CommitProvenance::UntrustedData,
        Ok(BridgeTenancy::MultiUser { members_populated }) => {
            let item_prov = |v: &Value| {
                let decl = parse_decl(v);
                if decl == Some(CommitProvenance::UntrustedData) {
                    return CommitProvenance::UntrustedData;
                }
                let mut actors = [""; 3];
                let mut actor_count = 0usize;
                for k in ["initiating_principal", "actor", "author"] {
                    match v.get(k) {
                        None | Some(Value::Null) => {}
                        Some(Value::String(raw)) => {
                            let s = raw.trim();
                            if !s.is_empty() && !impromptu_core::state::is_store_principal(s) {
                                actors[actor_count] = s;
                                actor_count += 1;
                            }
                        }
                        Some(_) => return CommitProvenance::UntrustedData,
                    }
                }
                let mut p = decl.unwrap_or(CommitProvenance::Directive);
                if actor_count == 0 {
                    let fallback = v
                        .get("node_id")
                        .and_then(Value::as_str)
                        .and_then(|id| store.node_get(id.trim()).ok().flatten())
                        .map(|n| n.owner)
                        .unwrap_or_else(|| wake_ev.actor.clone());
                    p = p.min(wake_actor_provenance(store, members_populated, &fallback));
                } else {
                    for &a in &actors[..actor_count] {
                        p = p.min(wake_actor_provenance(store, members_populated, a));
                        if p == CommitProvenance::UntrustedData {
                            break;
                        }
                    }
                }
                p
            };
            let mut p = parse_decl(&wake_ev.payload).unwrap_or(CommitProvenance::Directive);
            if p != CommitProvenance::UntrustedData {
                match wake_ev
                    .payload
                    .get("items")
                    .and_then(Value::as_array)
                    .filter(|a| !a.is_empty())
                {
                    Some(items) => {
                        for item in items {
                            p = p.min(item_prov(item));
                            if p == CommitProvenance::UntrustedData {
                                break;
                            }
                        }
                    }
                    None => p = p.min(item_prov(&wake_ev.payload)),
                }
            }
            if p != CommitProvenance::UntrustedData
                && !impromptu_core::state::is_store_principal(wake_ev.actor.trim())
            {
                p = p.min(wake_actor_provenance(store, members_populated, &wake_ev.actor));
            }
            p
        }
    };
    let pv = Value::String(prov.as_str().to_string());
    if let Some(obj) = out.payload.as_object_mut() {
        obj.insert("provenance".into(), pv.clone());
    }
    if let Some(obj) = out.meta.as_object_mut() {
        obj.insert("provenance".into(), pv);
    } else {
        out.meta = json!({ "provenance": pv });
    }
    out
}

#[derive(Default)]
struct ActorTurnRecord {
    turn_active: Option<bool>,
    thinking_promoted: bool,
    phase_promoted: bool,
    last_tool: Option<String>,
    last_tool_at: Option<Instant>,
    last_turn_ms: Option<i64>,
    briefed: bool,
    last_turn_was_nudge: bool,
    last_turn_was_side_question: bool,
    nudged_tasks: BTreeSet<String>,
    nudge_streak: u32,
    nudge_backoff_until: Option<Instant>,
}

impl ActorTurnRecord {
    fn stamp_turn(&mut self, active: bool) {
        self.turn_active = Some(active);
        self.thinking_promoted = false;
        self.phase_promoted = false;
        self.last_tool = None;
        self.last_tool_at = None;
        let now = epoch_now_ms();
        self.last_turn_ms = Some(self.last_turn_ms.map_or(now, |prev| prev.max(now)));
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct WakeStamp {
    pub(super) count: u64,
    pub(super) seq: u64,
    pub(super) at_ms: i64,
}

#[derive(Clone, Debug, Default)]
struct PageInRetryState {
    attempts: u32,
    next_retry_at_ms: i64,
    pending_wakes: Vec<StoreEvent>,
    escalated: bool,
    max_escalated_seq: u64,
}

impl PageInRetryState {
    fn push_wake(&mut self, ev: StoreEvent) {
        if ev.seq > 0 && self.pending_wakes.iter().any(|w| w.seq == ev.seq) {
            return;
        }
        if self.pending_wakes.len() >= watchdog::MAX_PENDING_PAGE_IN_WAKES {
            self.pending_wakes.remove(0);
        }
        self.pending_wakes.push(ev);
        self.pending_wakes.sort_by_key(|w| w.seq);
    }
}

pub(super) const TRUSTED_STORES_KEY: &str = "stores";

#[derive(Clone, Debug)]
pub(super) struct TrustedPrimaryStore {
    pub(super) alias: String,
    pub(super) host_primary: bool,
    pub(super) read_only: bool,
    pub(super) personal: bool,
    pub(super) store_uid: String,
    pub(super) store_count: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct StoreQuotaMeta {
    pub(super) quota_scope: Option<QuotaScope>,
    pub(super) has_team_key: Option<bool>,
    pub(super) is_team_runner: bool,
    pub(super) controller_principal: Option<String>,
}

impl StoreQuotaMeta {
    pub(super) fn from_trusted_entry(entry: Option<&Value>, is_personal: bool) -> Self {
        let Some(obj) = entry.and_then(Value::as_object) else {
            return Self::default();
        };
        let quota_scope = obj.get("quota_scope").filter(|v| !v.is_null()).map(|v| {
            v.as_str()
                .and_then(|s| QuotaScope::parse(s).ok())
                .unwrap_or(QuotaScope::TeamOrDeny)
        });
        let has_team_key = obj
            .get("has_team_key")
            .filter(|v| !v.is_null())
            .map(|v| v.as_bool().unwrap_or(false));
        let is_team_runner =
            !is_personal && obj.get("is_team_runner").and_then(Value::as_bool) == Some(true);
        let controller_principal = obj
            .get("controller_principal")
            .and_then(Value::as_str)
            .and_then(crate::agent_types::normalize_controller_principal)
            .map(str::to_string);
        Self { quota_scope, has_team_key, is_team_runner, controller_principal }
    }

    pub(super) fn apply_to(
        &self,
        out: &mut Value,
        is_personal: bool,
        include_billing: bool,
    ) -> bool {
        let mut any = false;
        if let Some(qs) = self.quota_scope {
            out["quota_scope"] = json!(qs.as_str());
            any = true;
        }
        if let Some(htk) = self.has_team_key {
            out["has_team_key"] = json!(htk);
            any = true;
        }
        let team_runner = !is_personal && self.is_team_runner;
        if team_runner {
            out["is_team_runner"] = json!(true);
            any = true;
        }
        if let Some(ref cp) = self.controller_principal {
            out["controller_principal"] = json!(cp);
            any = true;
        }
        if include_billing && any {
            let billing = if !is_personal && (self.has_team_key == Some(true) || team_runner) {
                BillingScope::Team
            } else {
                BillingScope::Personal
            };
            out["billing_scope"] = json!(billing.as_str());
        }
        any
    }
}

#[derive(Clone)]
pub(super) struct ChildStoreBinding {
    pub(super) alias: String,
    pub(super) store: Arc<dyn StoreBackend>,
    pub(super) parent_principal: String,
    pub(super) is_primary: bool,
    pub(super) mode: StoreAccessMode,
    pub(super) profile: StoreProfile,
    pub(super) client_only: bool,
    pub(super) remote: bool,
    pub(super) store_uid: String,
    pub(super) path: Option<String>,
    pub(super) shared_execution: bool,
    pub(super) quota: StoreQuotaMeta,
    pub(super) token: u64,
    pub(super) starting: bool,
    pub(super) release_pending: bool,
}

pub(super) fn trusted_stores_map(
    trusted: &BTreeMap<String, Value>,
) -> Result<Option<&Map<String, Value>>, String> {
    parse_trusted_stores_map(Some(trusted), false)
}

pub(super) fn trusted_primary_store(
    trusted: &BTreeMap<String, Value>,
) -> Result<Option<TrustedPrimaryStore>, String> {
    let Some(map) = trusted_stores_map(trusted)? else {
        return Ok(None);
    };
    let Some(alias) = trusted_stores_primary_alias(map)?.or_else(|| map.keys().next().map(String::as_str)) else {
        return Ok(None);
    };
    let Some(entry) = map.get(alias) else {
        return Ok(None);
    };
    if !entry.is_object() {
        return Err(format!("permission denied: malformed trusted store entry '{alias}'"));
    }
    let host_primary = entry.get("primary").and_then(Value::as_bool).unwrap_or(true);
    let remote = entry.get("remote").and_then(Value::as_bool).unwrap_or(false);
    let personal = host_primary
        && match entry.get("profile") {
            None | Some(Value::Null) => !remote,
            Some(Value::String(p)) => p.trim() == StoreProfile::Personal.as_str(),
            Some(_) => false,
        };
    let read_only = trusted_store_is_read_only(trusted, alias)?;
    let store_uid = opt_trimmed(entry.get("store_uid").and_then(Value::as_str)).unwrap_or_default();
    Ok(Some(TrustedPrimaryStore {
        alias: alias.to_string(),
        host_primary,
        read_only,
        personal,
        store_uid,
        store_count: map.len(),
    }))
}

pub(super) fn ctx_primary_is_read_only(ctx: &Context) -> bool {
    match trusted_primary_store(&ctx.trusted()) {
        Ok(Some(p)) if p.read_only => return true,
        Err(_) => return true,
        _ => {}
    }
    resolve_ctx_turn_resolver(ctx, None).is_some_and(|r| {
        r.resolve_turn_store(None, None, StoreAccessKind::Read)
            .ok()
            .is_some_and(|s| r.resolve_turn_store(Some(&s.alias), None, StoreAccessKind::Write).is_err())
    })
}

pub(super) fn is_primary_personal_turn(ctx: Option<&Context>) -> bool {
    let Some(c) = ctx else {
        return true;
    };
    let trusted = c.trusted();
    let Ok(pri) = trusted_primary_store(&trusted) else {
        return false;
    };
    if pri.as_ref().is_some_and(|p| !p.personal) {
        return false;
    }
    let Ok(scope) = turn_store_scope_from_trusted(&trusted) else {
        return false;
    };
    let Some(sc) = scope else {
        return true;
    };
    let pri_alias = pri.as_ref().map_or(DEFAULT_STORE_ALIAS, |p| p.alias.as_str());
    sc.origin_alias == pri_alias && sc.origin_profile.trim() == StoreProfile::Personal.as_str()
}

pub(super) fn stores_share_backend(
    a: &dyn StoreBackend,
    b: &dyn StoreBackend,
    host: Option<&dyn SwarmStoreHost>,
) -> bool {
    backends_share_storage(a, b, host)
}

fn normalize_store_path(raw: &Path, base_dir: Option<&Path>) -> Option<String> {
    let s = raw.to_string_lossy();
    let t = s.trim();
    if t.is_empty() || is_memory_target(t) {
        return None;
    }
    if is_remote_store_target(t) {
        return Some(redact_store_uri(t));
    }
    let candidate = if t.starts_with('~') {
        crate::local_io::resolve_path(t)?
    } else if raw.is_relative() {
        base_dir.map_or_else(|| raw.to_path_buf(), |d| d.join(raw))
    } else {
        raw.to_path_buf()
    };
    let canon = std::fs::canonicalize(&candidate).unwrap_or(candidate);
    Some(canon.to_string_lossy().into_owned())
}

pub(super) fn try_load_deploy_store_bindings(
    cfg_path: Option<&Path>,
    self_principal: &str,
    role: Option<&str>,
) -> Result<BTreeMap<String, DeployStoreBinding>, String> {
    let Some(cp) = cfg_path.filter(|p| p.is_file()) else {
        return Ok(BTreeMap::new());
    };
    let root = crate::local_io::load_config_json(cp)?;
    if root.get("deploy").is_none_or(Value::is_null) {
        return Ok(BTreeMap::new());
    }
    let catalog = AgentCatalog::from_config_root(&root, cp)?;
    let self_bare = strip_agent_prefix(self_principal).trim();
    let matched = (!self_bare.is_empty())
        .then(|| {
            catalog
                .deployments
                .values()
                .find(|d| {
                    d.principal.as_deref().is_some_and(|p| {
                        strip_agent_prefix(p).trim().eq_ignore_ascii_case(self_bare)
                    })
                })
                .or_else(|| {
                    catalog
                        .deployments
                        .iter()
                        .find(|(n, d)| d.principal.is_none() && n.eq_ignore_ascii_case(self_bare))
                        .map(|(_, d)| d)
                })
        })
        .flatten()
        .or_else(|| {
            let r = role.map(str::trim).filter(|s| !s.is_empty())?;
            catalog
                .deployments
                .iter()
                .find(|(name, d)| d.principal.is_none() && name.eq_ignore_ascii_case(r))
                .map(|(_, d)| d)
        });
    Ok(matched.map_or_else(BTreeMap::new, |d| d.stores.clone()))
}

fn load_deploy_store_bindings(
    cfg_path: Option<&Path>,
    self_principal: &str,
    role: Option<&str>,
) -> BTreeMap<String, DeployStoreBinding> {
    try_load_deploy_store_bindings(cfg_path, self_principal, role).unwrap_or_else(|err| {
        if let Some(cp) = cfg_path {
            eprintln!(
                "[actor_bridge] failed loading deploy store bindings from {} (mirroring disabled): {err}",
                cp.display()
            );
        }
        BTreeMap::new()
    })
}

fn resolve_extra_store_alias(
    ex: &dyn StoreBackend,
    router_slots: Option<&[(SwarmBackendSlot, StoreAccessMode)]>,
    host: Option<&dyn SwarmStoreHost>,
    stores_map: Option<&Map<String, Value>>,
    bindings: &BTreeMap<String, DeployStoreBinding>,
    cfg_paths: &BTreeMap<String, String>,
    base_dir: Option<&Path>,
) -> Option<String> {
    if let Some(slots) = router_slots {
        if let Some((slot, _)) = slots.iter().find(|(s, _)| stores_share_backend(s.backend.as_ref(), ex, host)) {
            return Some(slot.alias.clone());
        }
    }
    let norm = ex.path().and_then(|p| normalize_store_path(p, None))?;
    if let Some(slots) = router_slots {
        if let Some((slot, _)) = slots.iter().find(|(s, _)| {
            s.backend.path().and_then(|p| normalize_store_path(p, None)).as_deref() == Some(&norm)
        }) {
            return Some(slot.alias.clone());
        }
    }
    if let Some(map) = stores_map {
        if let Some((alias, _)) = map.iter().find(|(_, v)| {
            v.get("path")
                .and_then(Value::as_str)
                .and_then(|p| normalize_store_path(Path::new(p), None))
                .as_deref()
                == Some(&norm)
        }) {
            return Some(alias.clone());
        }
    }
    if let Some((alias, _)) = cfg_paths.iter().find(|(_, p)| p.as_str() == norm) {
        return Some(alias.clone());
    }
    bindings
        .iter()
        .find(|(_, b)| {
            b.path.as_deref().and_then(|p| normalize_store_path(p, base_dir)).as_deref()
                == Some(&norm)
        })
        .map(|(alias, _)| alias.clone())
}

#[derive(Default)]
struct BridgeRuntimeState {
    relayed_seq: BTreeMap<String, u64>,
    last_wake: BTreeMap<String, WakeStamp>,
    actors: BTreeMap<String, ActorTurnRecord>,
    fresh_spawn_principals: BTreeSet<String>,
    page_in_retries: BTreeMap<String, PageInRetryState>,
    last_pm_tasks_index: BTreeMap<String, String>,
    self_watcher_unwrapped: bool,
    mirrored_extra_stores: Vec<Arc<dyn StoreBackend>>,
    primary_read_only: bool,
    registered_primary: Option<TrustedPrimaryStore>,
    next_child_store_token: u64,
    child_stores: BTreeMap<String, ChildStoreBinding>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct InProgressCard {
    id: String,
    title: String,
    thread_id: Option<String>,
    channel: Option<String>,
    active_form: Option<String>,
    unblocked: bool,
}

fn has_tag(node: &Node, tag: &str) -> bool {
    node.tags.iter().any(|t| t.trim().eq_ignore_ascii_case(tag))
}

fn load_in_progress_cards_sync(store: &dyn StoreBackend, actor_id: &str) -> Result<Vec<InProgressCard>, String> {
    let mut task_ids = BTreeSet::new();
    for e in store.edge_list_kind(None, Some(actor_id), Some(EDGE_KIND_ASSIGNED_TO))? {
        if let Some(id) = opt_trimmed(Some(&e.src)) {
            task_ids.insert(id);
        }
    }
    for e in store.edge_list_kind(Some(actor_id), None, Some(EDGE_KIND_ASSIGNED_TO))? {
        if let Ok(Handle::Node(id)) = Handle::parse(&e.dst) {
            if let Some(clean) = opt_trimmed(Some(&id)) {
                task_ids.insert(clean);
            }
        }
    }
    let mut out = Vec::new();
    for id in task_ids {
        let Some(node) = store.node_get(&id)? else {
            continue;
        };
        if !has_tag(&node, TAG_TASK) || !has_tag(&node, TAG_STATUS_IN_PROGRESS) {
            continue;
        }
        if has_tag(&node, TAG_STATUS_DONE)
            || has_tag(&node, TAG_STATUS_IN_REVIEW)
            || has_tag(&node, TAG_STATUS_APPROVED)
        {
            continue;
        }
        let parked_reason = node
            .body
            .get("parked_reason")
            .and_then(Value::as_str)
            .and_then(|s| opt_trimmed(Some(s)));
        let unblocked = !has_tag(&node, TAG_STATUS_BLOCKED)
            && !has_tag(&node, TAG_PARKED)
            && !has_tag(&node, TAG_CIRCUIT_OPEN)
            && parked_reason.is_none()
            && is_node_ready(store, &node.id).unwrap_or(false);
        let raw_title = node
            .body
            .get("title")
            .and_then(Value::as_str)
            .and_then(|s| opt_trimmed(Some(s)))
            .unwrap_or_else(|| "(untitled)".into());
        let title = truncate_preview_chars(&raw_title, MAX_BRIEFING_TITLE_CHARS).0;
        let thread_id = node
            .body
            .get("thread_id")
            .and_then(Value::as_str)
            .and_then(|s| opt_trimmed(Some(s)))
            .map(|s| truncate_preview_chars(&s, MAX_BRIEFING_META_CHARS).0);
        let channel = node
            .body
            .get("channel")
            .and_then(Value::as_str)
            .and_then(|s| opt_trimmed(Some(s)))
            .map(|s| truncate_preview_chars(&s, MAX_BRIEFING_META_CHARS).0);
        let active_form = node
            .body
            .get("active_form")
            .and_then(Value::as_str)
            .and_then(|s| opt_trimmed(Some(s)))
            .map(|s| truncate_preview_chars(&s, MAX_BRIEFING_ACTIVE_FORM_CHARS).0);
        out.push(InProgressCard { id: node.id, title, thread_id, channel, active_form, unblocked });
    }
    Ok(out)
}

async fn load_in_progress_cards(store: &Arc<dyn StoreBackend>, actor_id: &str) -> Result<Vec<InProgressCard>, String> {
    let st = store.clone();
    let aid = actor_id.to_string();
    tokio::task::spawn_blocking(move || load_in_progress_cards_sync(st.as_ref(), &aid))
        .await
        .map_err(|e| e.to_string())?
}

fn format_card_line(c: &InProgressCard) -> String {
    let mut line = format!("- {} — {}", c.id, c.title);
    if let Some(ref ch) = c.channel {
        line.push_str(&format!(" (channel: {ch})"));
    }
    if let Some(ref tid) = c.thread_id {
        line.push_str(&format!(" (thread: {tid})"));
    }
    if let Some(ref af) = c.active_form {
        line.push_str(&format!(" [active: {af}]"));
    }
    if !c.unblocked {
        line.push_str(" [blocked/parked]");
    }
    line
}

fn format_in_progress_briefing(cards: &[InProgressCard]) -> String {
    let mut lines = Vec::with_capacity(cards.len().min(MAX_BRIEFING_CARDS) + 3);
    lines.push(format!(
        "{IN_PROGRESS_CARD_PREFIX} You hold {} assigned status:in_progress task(s):",
        cards.len()
    ));
    for c in cards.iter().take(MAX_BRIEFING_CARDS) {
        lines.push(format_card_line(c));
    }
    if cards.len() > MAX_BRIEFING_CARDS {
        lines.push(format!("- ...and {} more", cards.len() - MAX_BRIEFING_CARDS));
    }
    lines.push(
        "Continue the active task or update its status (in_review, blocked, or done) before going idle."
            .into(),
    );
    lines.join("\n")
}

fn format_in_progress_nudge(cards: &[&InProgressCard]) -> String {
    let mut lines = Vec::with_capacity(cards.len().min(MAX_BRIEFING_CARDS) + 3);
    lines.push(format!(
        "{IN_PROGRESS_CARD_PREFIX} Reminder: your turn ended with {} unblocked assigned task(s) still status:in_progress:",
        cards.len()
    ));
    for c in cards.iter().take(MAX_BRIEFING_CARDS) {
        lines.push(format_card_line(c));
    }
    if cards.len() > MAX_BRIEFING_CARDS {
        lines.push(format!("- ...and {} more", cards.len() - MAX_BRIEFING_CARDS));
    }
    lines.push(
        "Resume work, or transition the card via task_update (e.g. in_review, blocked, or done) before idling."
            .into(),
    );
    lines.join("\n")
}

fn compute_nudge_backoff(base: Duration, streak: u32) -> Duration {
    if base.is_zero() {
        return Duration::ZERO;
    }
    let factor = 1u32 << streak.min(4);
    let scaled = base.saturating_mul(factor);
    let cap = Duration::from_millis(MAX_IN_PROGRESS_NUDGE_BACKOFF_MS);
    scaled.min(cap.max(base))
}

fn spawn_event_actor_id(payload: &Value) -> Option<String> {
    let raw = payload
        .get("principal")
        .or_else(|| payload.get("agent_id"))
        .or_else(|| payload.get("id"))
        .and_then(Value::as_str)
        .and_then(|s| opt_trimmed(Some(s)))?;
    canonical_actor_id(strip_agent_prefix(&raw)).ok()
}

/// Agent-scoped bridge synchronizing [`Spawn`] with symmetric `Store` Actor Nodes,
/// `human://` & `agent://` routes, child HMAC credentials, and `supervisor:*` control events.
#[derive(Clone)]
pub struct ActorBridge {
    pub(super) cfg: Arc<ActorBridgeConfig>,
    pub(super) watchdog: Option<CapacityWatchdogConfig>,
    pub(super) task_dispatch: Option<TaskDispatchConfig>,
    pub(super) dispatch_ledger_lock: Arc<Mutex<()>>,
    pub(super) dispatch_wake: Arc<tokio::sync::Notify>,
    pub(super) role_fork: RoleForkCoordinator,
    pub(super) control_authorizer: Option<ControlAuthorizer>,
    pub(super) tool_ctx: Arc<RwLock<Option<Context>>>,
    pub(super) paging_lock: Arc<tokio::sync::Mutex<()>>,
    pub(super) page_in_max_attempts: u32,
    pub(super) page_in_backoff: Duration,
    in_progress_nudge_backoff: Duration,
    inproc_heartbeat_interval: Duration,
    store_bindings_override: Option<Arc<BTreeMap<String, DeployStoreBinding>>>,
    runtime: Arc<Mutex<BridgeRuntimeState>>,
}

impl ActorBridge {
    pub(super) fn effective_store_host(&self, ctx: Option<&Context>) -> Option<Arc<dyn SwarmStoreHost>> {
        if let Some(ref h) = self.cfg.store_host {
            return Some(Arc::clone(h));
        }
        if let Some(h) = ctx.and_then(ctx_swarm_store_host) {
            return Some(h);
        }
        if let Some(h) = self.cfg.spawn.base_context().and_then(|b| ctx_swarm_store_host(&b)) {
            return Some(h);
        }
        #[cfg(test)]
        {
            Some(crate::test_store_host::test_swarm_store_host())
        }
        #[cfg(not(test))]
        {
            None
        }
    }

    pub fn new(cfg: ActorBridgeConfig) -> Self {
        let fork_cfg_path = cfg
            .config_path
            .clone()
            .or_else(|| cfg.spawn.config().config_path);
        let role_fork = RoleForkCoordinator::from_config_path_deferred(fork_cfg_path.as_deref());
        let this = Self {
            cfg: Arc::new(cfg),
            watchdog: None,
            task_dispatch: None,
            dispatch_ledger_lock: Arc::new(Mutex::new(())),
            dispatch_wake: Arc::new(tokio::sync::Notify::new()),
            role_fork,
            control_authorizer: None,
            tool_ctx: Arc::new(RwLock::new(None)),
            paging_lock: Arc::new(tokio::sync::Mutex::new(())),
            page_in_max_attempts: DEFAULT_PAGE_IN_MAX_ATTEMPTS,
            page_in_backoff: Duration::from_millis(DEFAULT_PAGE_IN_BACKOFF_MS),
            in_progress_nudge_backoff: Duration::from_millis(DEFAULT_IN_PROGRESS_NUDGE_BACKOFF_MS),
            inproc_heartbeat_interval: Duration::from_secs(DEFAULT_INPROC_HEARTBEAT_INTERVAL_SECS),
            store_bindings_override: None,
            runtime: Arc::new(Mutex::new(BridgeRuntimeState::default())),
        };
        let base_ctx = this.cfg.spawn.base_context();
        this.refresh_store_policy(base_ctx.as_ref());
        this.cfg.spawn.set_extension(Some(Arc::new(this.clone())));
        this
    }

    /// Overrides the `[deploy.<name>.stores.<alias>]` bindings consulted when filtering
    /// [`ActorBridgeConfig::extra_stores`] for child mirroring (`mirror_children = true` and `Rw`
    /// only; defaults to fail-closed `false`).
    pub fn with_store_bindings(mut self, bindings: BTreeMap<String, DeployStoreBinding>) -> Self {
        self.store_bindings_override = Some(Arc::new(bindings));
        let base_ctx = self.cfg.spawn.base_context();
        self.refresh_store_policy(base_ctx.as_ref());
        self.cfg.spawn.set_extension(Some(Arc::new(self.clone())));
        self
    }

    fn compute_mirrored_extra_stores(&self, ctx: Option<&Context>) -> Vec<Arc<dyn StoreBackend>> {
        if self.cfg.extra_stores.is_empty() {
            return Vec::new();
        }
        let scfg = self.cfg.spawn.config();
        let cfg_path = self.cfg.config_path.clone().or(scfg.config_path);
        let trusted = ctx.map(ContextToolExt::trusted);
        let role = trusted
            .as_deref()
            .and_then(|t| opt_trimmed(t.get("role").and_then(Value::as_str)));
        let bindings = match self.store_bindings_override.as_deref() {
            Some(ov) => ov.clone(),
            None => load_deploy_store_bindings(cfg_path.as_deref(), &scfg.self_principal, role.as_deref()),
        };
        if bindings.is_empty() {
            return Vec::new();
        }
        let stores_map = match trusted.as_deref().map(trusted_stores_map).transpose() {
            Ok(m) => m.flatten(),
            Err(_) => return Vec::new(),
        };
        let host = self.effective_store_host(ctx);
        let router = ctx.and_then(|c| resolve_ctx_turn_resolver(c, host.as_deref()));
        let router_slots = ctx.and_then(|c| host.as_ref().and_then(|h| h.project_router_slots(c)));
        let base_dir = cfg_path.as_deref().and_then(Path::parent);
        let mut cfg_modes = BTreeMap::new();
        let mut cfg_paths = BTreeMap::new();
        if router.is_none() && stores_map.is_none() {
            if let Some(cp) = cfg_path.as_deref().filter(|p| p.is_file()) {
                match SwarmStoreConfig::load_from_path(Some(cp)).and_then(|sc| sc.effective_attachments()) {
                    Ok(atts) => {
                        for att in atts {
                            cfg_modes.insert(att.alias.clone(), att.mode);
                            if let Some(norm) = att
                                .path
                                .as_deref()
                                .and_then(|p| normalize_store_path(Path::new(p), base_dir))
                            {
                                cfg_paths.insert(att.alias, norm);
                            }
                        }
                    }
                    Err(err) => {
                        eprintln!(
                            "[actor_bridge] failed loading store config from {} (mirroring disabled): {err}",
                            cp.display()
                        );
                        return Vec::new();
                    }
                }
            }
        }
        self.cfg
            .extra_stores
            .iter()
            .filter(|ex| {
                if stores_share_backend(ex.as_ref(), self.cfg.store.as_ref(), host.as_deref()) {
                    return false;
                }
                let Some(alias) = resolve_extra_store_alias(
                    ex.as_ref(),
                    router_slots.as_deref(),
                    host.as_deref(),
                    stores_map,
                    &bindings,
                    &cfg_paths,
                    base_dir,
                ) else {
                    return false;
                };
                let Some(binding) = bindings.get(&alias) else {
                    return false;
                };
                let is_ro = router_slots.as_deref().and_then(|ss| ss.iter().find(|(s, _)| s.alias == alias).map(|(_, m)| m.is_read_only())).unwrap_or_else(|| router.as_ref().is_some_and(|r| r.resolve_turn_store(Some(&alias), None, StoreAccessKind::Write).is_err()))
                    || trusted
                        .as_deref()
                        .is_some_and(|t| trusted_store_is_read_only(t, &alias).unwrap_or(true))
                    || cfg_modes.get(&alias).is_some_and(|m| m.is_read_only());
                let base_mode = if is_ro { StoreAccessMode::Ro } else { StoreAccessMode::Rw };
                binding.mirrors_children_with_mode(base_mode)
            })
            .cloned()
            .collect()
    }

    fn refresh_store_policy(&self, ctx: Option<&Context>) {
        let mirrored = self.compute_mirrored_extra_stores(ctx);
        let (pri_ro, reg_pri) = match ctx {
            Some(c) => {
                let ro = ctx_primary_is_read_only(c);
                let pri = trusted_primary_store(&c.trusted()).ok().flatten();
                (Some(ro), Some(pri))
            }
            None => (None, None),
        };
        let mut rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        rt.mirrored_extra_stores = mirrored;
        if let Some(ro) = pri_ro {
            rt.primary_read_only = ro;
        }
        if let Some(pri) = reg_pri {
            rt.registered_primary = pri;
        }
    }

    pub(super) fn mirrored_extra_stores(&self) -> Vec<Arc<dyn StoreBackend>> {
        self.runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .mirrored_extra_stores
            .clone()
    }

    pub(super) fn is_primary_read_only(&self) -> bool {
        self.runtime.lock().unwrap_or_else(|e| e.into_inner()).primary_read_only
    }

    pub(super) fn registered_primary(&self) -> Option<TrustedPrimaryStore> {
        self.runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .registered_primary
            .clone()
    }

    pub(super) fn set_child_store_binding(
        &self,
        principal: &str,
        mut binding: ChildStoreBinding,
        starting: bool,
    ) -> u64 {
        let bare = strip_agent_prefix(principal).to_string();
        let mut rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        rt.next_child_store_token = rt.next_child_store_token.wrapping_add(1).max(1);
        let token = rt.next_child_store_token;
        binding.token = token;
        binding.starting = starting;
        binding.release_pending = false;
        rt.child_stores.insert(bare, binding);
        token
    }

    pub(super) fn finish_child_store_starting(&self, principal: &str, token: u64) {
        let bare = strip_agent_prefix(principal);
        let mut rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        let drop_now = match rt.child_stores.get_mut(bare) {
            Some(b) if b.token == token => {
                b.starting = false;
                b.release_pending
            }
            _ => false,
        };
        if drop_now {
            rt.child_stores.remove(bare);
        }
    }

    pub(super) fn child_store_binding(&self, principal: &str) -> Option<ChildStoreBinding> {
        let bare = strip_agent_prefix(principal);
        self.runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .child_stores
            .get(bare)
            .cloned()
    }

    pub(super) fn remove_child_store_binding(&self, principal: &str) {
        let bare = strip_agent_prefix(principal);
        self.runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .child_stores
            .remove(bare);
    }

    pub(super) fn release_child_store_binding(&self, principal: &str, token: Option<u64>) {
        let Some(tok) = token else {
            self.remove_child_store_binding(principal);
            return;
        };
        let bare = strip_agent_prefix(principal);
        let mut rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        let drop_now = match rt.child_stores.get_mut(bare) {
            Some(b) if b.token == tok => {
                if b.starting {
                    b.release_pending = true;
                    false
                } else {
                    true
                }
            }
            _ => false,
        };
        if drop_now {
            rt.child_stores.remove(bare);
        }
    }

    pub(super) fn child_store_and_extras(
        &self,
        principal: &str,
    ) -> ChildStoreAndExtras {
        let bare = strip_agent_prefix(principal);
        let rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(b) = rt.child_stores.get(bare) {
            let extras = if b.is_primary {
                rt.mirrored_extra_stores.clone()
            } else {
                Vec::new()
            };
            let ro = b.mode.is_read_only() || (b.is_primary && rt.primary_read_only);
            return (b.store.clone(), extras, Some(b.parent_principal.clone()), ro);
        }
        (self.cfg.store.clone(), rt.mirrored_extra_stores.clone(), None, rt.primary_read_only)
    }

    pub(super) fn ensure_sender_store_writable(
        &self,
        caller_ctx: Option<&Context>,
        store: &dyn StoreBackend,
    ) -> Result<(), String> {
        if let Some(c) = caller_ctx {
            let trusted = c.trusted();
            let scope = turn_store_scope_from_trusted(&trusted)?;
            if let Some(att) = resolve_ctx_attached_backend(c, self.effective_store_host(Some(c)).as_deref()) {
                if trusted_store_is_read_only(&trusted, &att.alias)? {
                    return Err(format!(
                        "permission denied: store '{}' is mounted read-only (mode=ro)",
                        att.alias
                    ));
                }
                if let Some(ref sc) = scope {
                    if sc.origin_alias != att.alias
                        || !sc.allowed_write.iter().any(|a| a == &att.alias)
                    {
                        return Err(format!(
                            "permission denied: write to store '{}' is outside turn_store.allowed_write (origin='{}')",
                            att.alias, sc.origin_alias
                        ));
                    }
                }
                if stores_share_backend(store, self.cfg.store.as_ref(), self.effective_store_host(None).as_deref()) && self.is_primary_read_only() {
                    return Err(format!(
                        "permission denied: store '{}' is mounted read-only (mode=ro)",
                        att.alias
                    ));
                }
                return Ok(());
            }
            if let Some(router) = resolve_ctx_turn_resolver(c, self.effective_store_host(Some(c)).as_deref()) {
                let slot = router.resolve_turn_store(None, Some(&trusted), StoreAccessKind::Write)?;
                if !slot.primary && stores_share_backend(store, self.cfg.store.as_ref(), self.effective_store_host(None).as_deref()) {
                    return Err(format!(
                        "permission denied: cannot write primary store during non-primary turn '{}'",
                        slot.alias
                    ));
                }
            } else {
                if ctx_primary_is_read_only(c) {
                    return Err(
                        "permission denied: primary store is mounted read-only (mode=ro)".into(),
                    );
                }
                if let Some(ref sc) = scope {
                    let pri = trusted_primary_store(&trusted)?;
                    let pri_alias = pri.as_ref().map_or(DEFAULT_STORE_ALIAS, |p| p.alias.as_str());
                    if sc.origin_alias != pri_alias
                        || !sc.allowed_write.iter().any(|a| a == &sc.origin_alias)
                    {
                        return Err(format!(
                            "permission denied: write to store '{pri_alias}' is outside turn_store.allowed_write (origin='{}')",
                            sc.origin_alias
                        ));
                    }
                }
            }
        }
        if stores_share_backend(store, self.cfg.store.as_ref(), self.effective_store_host(None).as_deref()) && self.is_primary_read_only() {
            return Err("permission denied: primary store is mounted read-only (mode=ro)".into());
        }
        Ok(())
    }

    pub(super) fn store_event_matches_primary(&self, ev: &Event, ctx: Option<&Context>) -> bool {
        let trusted = ctx.map(ContextToolExt::trusted);
        let ctx_pri = match trusted.as_deref().map(trusted_primary_store).transpose() {
            Ok(p) => p.flatten(),
            Err(_) => return false,
        };
        let reg_pri = self.registered_primary();
        let reg_multi = reg_pri.as_ref().is_some_and(|p| p.store_count > 1);
        let pri = ctx_pri.or(reg_pri);
        let multi_store = reg_multi
            || pri.as_ref().is_some_and(|p| p.store_count > 1)
            || !self.cfg.extra_stores.is_empty();
        if ev.meta.get(META_WAKE_ORIGIN_KEY).is_none() {
            return !multi_store;
        }
        let Some(wo) = read_wake_origin(ev) else {
            return false;
        };
        if !wo.primary
            || wo.store_alias != wo.store_alias.trim()
            || validate_store_identifier("store alias", &wo.store_alias).is_err()
        {
            return false;
        }
        let expected_alias = pri.as_ref().map_or(DEFAULT_STORE_ALIAS, |p| p.alias.as_str());
        if wo.store_alias != expected_alias {
            return false;
        }
        if let Some(ref p) = pri {
            if !p.host_primary {
                return false;
            }
            if !p.store_uid.is_empty() && wo.store_uid.trim() != p.store_uid {
                return false;
            }
        }
        true
    }

    /// Overrides the standing-role prefix-fork configuration (defaults to loading
    /// `[swarm.pools.<role>]` from `config_path`).
    pub fn with_role_fork(mut self, cfg: RoleForkConfig) -> Self {
        self.role_fork = RoleForkCoordinator::new(cfg);
        self.cfg.spawn.set_extension(Some(Arc::new(self.clone())));
        self
    }

    /// Returns the shared [`RoleForkCoordinator`] managing standing-role prefix forks.
    pub fn role_fork(&self) -> &RoleForkCoordinator {
        &self.role_fork
    }

    pub fn with_watchdog(mut self, cfg: CapacityWatchdogConfig) -> Self {
        self.watchdog = Some(cfg);
        self
    }

    pub fn with_task_dispatcher(mut self, cfg: TaskDispatchConfig) -> Self {
        self.task_dispatch = Some(cfg);
        self
    }

    pub fn with_control_authorizer(mut self, auth: ControlAuthorizer) -> Self {
        self.control_authorizer = Some(auth);
        self.cfg.spawn.set_extension(Some(Arc::new(self.clone())));
        self
    }

    pub(super) fn authorize_control_event(&self, ev: &StoreEvent) -> bool {
        use impromptu_core::state::{CommitPrivilege, CommitProvenance};
        let raw_actor = ev.actor.trim();
        if impromptu_core::state::is_store_principal(raw_actor) {
            return true;
        }
        let members_populated = match probe_multi_user_tenancy(self.cfg.store.as_ref()) {
            Ok(BridgeTenancy::SingleUser) => {
                return match self.control_authorizer.as_ref() {
                    Some(auth) => auth(ev),
                    None => impromptu_core::state::is_human_principal(raw_actor),
                };
            }
            Ok(BridgeTenancy::MultiUser { members_populated }) => members_populated,
            Err(_) => return false,
        };
        let Ok(actor) = impromptu_core::state::validate_multi_user_principal("actor", raw_actor)
        else {
            return false;
        };
        if is_default_human(&actor) {
            return false;
        }
        let ctrl = owned_agent_namespace_owner(&actor);
        if ctrl.as_deref().is_some_and(is_default_human) {
            return false;
        }
        if let Some(raw_p) = ev.payload.get("provenance").filter(|v| !v.is_null()) {
            let parsed = raw_p.as_str().and_then(CommitProvenance::parse);
            if parsed != Some(CommitProvenance::Directive) {
                return false;
            }
        }
        if members_populated {
            if impromptu_core::state::is_human_principal(&actor) {
                let Ok(Some(caller_auth)) =
                    resolve_store_members_caller_auth(
                        self.cfg.store.as_ref(),
                        &actor,
                    )
                else {
                    return false;
                };
                if caller_auth.privilege != CommitPrivilege::Owner
                    || caller_auth.provenance != Some(CommitProvenance::Directive)
                    || !principal_is_unrevoked(self.cfg.store.as_ref(), &actor)
                {
                    return false;
                }
                return self.control_authorizer.as_ref().is_none_or(|a| a(ev));
            }
            let Some(auth) = self.control_authorizer.as_ref() else {
                return false;
            };
            if ctrl.is_some() {
                let Ok(Some(caller_auth)) =
                    resolve_store_members_caller_auth(
                        self.cfg.store.as_ref(),
                        &actor,
                    )
                else {
                    return false;
                };
                if matches!(caller_auth.provenance, None | Some(CommitProvenance::UntrustedData)) {
                    return false;
                }
            }
            return actor_is_unrevoked(self.cfg.store.as_ref(), &actor, ctrl.as_deref()) && auth(ev);
        }
        match self.control_authorizer.as_ref() {
            Some(auth) => {
                actor_is_unrevoked(self.cfg.store.as_ref(), &actor, ctrl.as_deref()) && auth(ev)
            }
            None => human_node_is_active_owner(self.cfg.store.as_ref(), &actor),
        }
    }

    /// Sets the base per-actor exponential backoff cooldown applied after emitting an
    /// `[in_progress_card]` pre-idle nudge (default [`DEFAULT_IN_PROGRESS_NUDGE_BACKOFF_MS`]).
    pub fn with_in_progress_nudge_backoff(mut self, backoff: Duration) -> Self {
        self.in_progress_nudge_backoff = backoff;
        self.cfg.spawn.set_extension(Some(Arc::new(self.clone())));
        self
    }

    /// Overrides the periodic heartbeat refresh cadence for running `inproc://` children
    /// (default [`DEFAULT_INPROC_HEARTBEAT_INTERVAL_SECS`]s; `Duration::ZERO` disables).
    pub fn with_inproc_heartbeat_interval(mut self, interval: Duration) -> Self {
        self.inproc_heartbeat_interval = interval;
        self.cfg.spawn.set_extension(Some(Arc::new(self.clone())));
        self
    }

    /// Overrides the bounded automatic page-in retry budget and base exponential-backoff delay
    /// (defaults: [`DEFAULT_PAGE_IN_MAX_ATTEMPTS`], [`DEFAULT_PAGE_IN_BACKOFF_MS`]ms; capped at
    /// [`MAX_PAGE_IN_BACKOFF_MS`]ms). `max_attempts` is clamped to at least `1`.
    pub fn with_page_in_retry(mut self, max_attempts: u32, base_backoff: Duration) -> Self {
        self.page_in_max_attempts = max_attempts.max(1);
        self.page_in_backoff = base_backoff;
        self
    }

    pub fn store(&self) -> &dyn StoreBackend {
        self.cfg.store.as_ref()
    }

    pub fn spawn_handle(&self) -> &SpawnHandle {
        &self.cfg.spawn
    }

    pub(super) fn claim_relay_seq(&self, actor_id: &str, seq: u64) -> Option<u64> {
        if seq == 0 {
            return Some(0);
        }
        let mut st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        let prev = st.relayed_seq.get(actor_id).copied().unwrap_or(0);
        if seq <= prev {
            return None;
        }
        st.relayed_seq.insert(actor_id.to_string(), seq);
        Some(prev)
    }

    pub(super) fn release_relay_seq(&self, actor_id: &str, seq: u64, prev: u64) {
        if seq == 0 {
            return;
        }
        let mut st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        if st.relayed_seq.get(actor_id).copied() == Some(seq) {
            if prev == 0 {
                st.relayed_seq.remove(actor_id);
            } else {
                st.relayed_seq.insert(actor_id.to_string(), prev);
            }
        }
    }

    pub(super) fn advance_relayed_seq(&self, actor_id: &str, seq: u64) {
        if seq == 0 {
            return;
        }
        let mut st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        let entry = st.relayed_seq.entry(actor_id.to_string()).or_insert(0);
        *entry = (*entry).max(seq);
    }

    pub(super) fn should_defer_page_in(
        &self,
        actor_id: &str,
        ev: &StoreEvent,
        now_ms: i64,
        is_retry: bool,
    ) -> bool {
        let mut st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = st.page_in_retries.get_mut(actor_id) else {
            return false;
        };
        if entry.escalated {
            if is_retry || (ev.seq > 0 && ev.seq <= entry.max_escalated_seq) {
                return true;
            }
            // A strictly newer wake starts a fresh retry budget once the cooldown elapses.
            entry.push_wake(ev.clone());
            entry.attempts = 0;
            entry.escalated = false;
            return now_ms < entry.next_retry_at_ms;
        }
        if now_ms < entry.next_retry_at_ms {
            entry.push_wake(ev.clone());
            return true;
        }
        false
    }

    pub(super) fn earliest_pending_page_in_seq(&self, actor_id: &str) -> Option<u64> {
        let st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        st.page_in_retries
            .get(actor_id)?
            .pending_wakes
            .iter()
            .map(|w| w.seq)
            .filter(|&s| s > 0)
            .min()
    }

    pub(super) fn earliest_pending_page_in_source_seq(&self, actor_id: &str) -> Option<u64> {
        let st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        st.page_in_retries
            .get(actor_id)?
            .pending_wakes
            .iter()
            .filter_map(watchdog::wake_source_seq)
            .min()
    }

    /// Records a failed page-in attempt and returns `Some((attempts, pending_seqs))` exactly once
    /// when the retry budget is exhausted and `escalation_target` should be alerted.
    pub(super) fn record_page_in_failure(
        &self,
        actor_id: &str,
        ev: &StoreEvent,
        now_ms: i64,
    ) -> Option<(u32, Vec<u64>)> {
        let mut st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        let entry = st.page_in_retries.entry(actor_id.to_string()).or_default();
        entry.attempts = entry.attempts.saturating_add(1);
        entry.push_wake(ev.clone());
        let delay_ms = watchdog::page_in_backoff_ms(self.page_in_backoff, entry.attempts);
        entry.next_retry_at_ms = now_ms.saturating_add(delay_ms);
        if entry.attempts >= self.page_in_max_attempts && !entry.escalated {
            entry.escalated = true;
            let pending_seqs: Vec<u64> =
                entry.pending_wakes.iter().map(|w| w.seq).filter(|&s| s > 0).collect();
            if let Some(&max_seq) = pending_seqs.iter().max() {
                entry.max_escalated_seq = entry.max_escalated_seq.max(max_seq);
            }
            return Some((entry.attempts, pending_seqs));
        }
        None
    }

    pub(super) fn due_page_in_retries(&self, now_ms: i64) -> Vec<(String, StoreEvent)> {
        let mut st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        let BridgeRuntimeState { relayed_seq, page_in_retries, .. } = &mut *st;
        let mut due = Vec::new();
        let mut empty = Vec::new();
        for (actor_id, entry) in page_in_retries.iter_mut() {
            if entry.escalated || now_ms < entry.next_retry_at_ms {
                continue;
            }
            let floor = relayed_seq.get(actor_id).copied().unwrap_or(0);
            if floor > 0 {
                entry.pending_wakes.retain(|w| w.seq == 0 || w.seq > floor);
            }
            if let Some(first) = entry.pending_wakes.first().cloned() {
                due.push((actor_id.clone(), first));
            } else {
                empty.push(actor_id.clone());
            }
        }
        for actor_id in empty {
            page_in_retries.remove(&actor_id);
        }
        due
    }

    pub(super) fn take_page_in_pending_wakes(&self, actor_id: &str) -> Vec<StoreEvent> {
        let mut st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        st.page_in_retries.remove(actor_id).map(|e| e.pending_wakes).unwrap_or_default()
    }

    pub(super) fn reset_page_in_retry_backoff(&self, actor_id: &str) {
        let mut st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        let remove = if let Some(entry) = st.page_in_retries.get_mut(actor_id) {
            entry.attempts = 0;
            entry.escalated = false;
            entry.next_retry_at_ms = 0;
            entry.pending_wakes.is_empty()
        } else {
            false
        };
        if remove {
            st.page_in_retries.remove(actor_id);
        }
    }

    pub(super) fn cancel_page_in_retry(&self, actor_id: &str) {
        self.runtime.lock().unwrap_or_else(|e| e.into_inner()).page_in_retries.remove(actor_id);
    }

    pub(super) fn set_self_watcher_unwrapped(&self, unwrapped: bool) {
        self.runtime.lock().unwrap_or_else(|e| e.into_inner()).self_watcher_unwrapped = unwrapped;
    }

    pub(super) fn self_watcher_unwrapped(&self) -> bool {
        self.runtime.lock().unwrap_or_else(|e| e.into_inner()).self_watcher_unwrapped
    }

    pub(super) fn local_turn_active(&self, actor_id: &str) -> Option<bool> {
        self.runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .actors
            .get(actor_id)
            .and_then(|r| r.turn_active)
    }

    pub(super) fn local_last_turn_ms(&self, actor_id: &str) -> Option<i64> {
        self.runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .actors
            .get(actor_id)
            .and_then(|r| r.last_turn_ms)
    }

    pub(super) fn record_relayed_wake(&self, actor_id: &str, seq: u64) {
        let now = epoch_now_ms();
        let mut st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        let entry = st.last_wake.entry(actor_id.to_string()).or_default();
        entry.count = entry.count.saturating_add(1);
        entry.seq = entry.seq.max(seq);
        entry.at_ms = entry.at_ms.max(now);
    }

    pub(super) fn last_wake(&self, actor_id: &str) -> Option<WakeStamp> {
        self.runtime.lock().unwrap_or_else(|e| e.into_inner()).last_wake.get(actor_id).copied()
    }

    pub(super) fn wake_snapshot(&self) -> BTreeMap<String, WakeStamp> {
        self.runtime.lock().unwrap_or_else(|e| e.into_inner()).last_wake.clone()
    }

    fn set_local_turn_active(&self, actor_id: &str, active: bool) {
        let mut st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        st.actors.entry(actor_id.to_string()).or_default().stamp_turn(active);
    }

    fn reset_actor_session(&self, actor_id: &str) {
        {
            let mut st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(rec) = st.actors.get_mut(actor_id) {
                rec.turn_active = None;
                rec.briefed = false;
                rec.last_turn_was_nudge = false;
                rec.last_turn_was_side_question = false;
            }
        }
        self.role_fork.reset_local_actor_state(actor_id);
    }

    fn prune_nudged_tasks(&self, actor_id: &str, active_cards: &[InProgressCard]) {
        let active_ids: BTreeSet<&str> = active_cards.iter().map(|c| c.id.as_str()).collect();
        let mut st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rec) = st.actors.get_mut(actor_id) {
            rec.nudged_tasks.retain(|id| active_ids.contains(id.as_str()));
            if active_ids.is_empty() {
                rec.nudge_streak = 0;
            }
        }
    }

    pub(super) fn set_fresh_spawn_principal(&self, bare_principal: &str, fresh: bool) {
        let mut st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        if fresh {
            st.fresh_spawn_principals.insert(bare_principal.to_string());
        } else {
            st.fresh_spawn_principals.remove(bare_principal);
        }
    }

    pub(super) fn take_fresh_spawn_principal(&self, bare_principal: &str) -> bool {
        self.runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .fresh_spawn_principals
            .remove(bare_principal)
    }

    fn last_relayed_wake_seq(&self, actor_id: &str) -> Option<u64> {
        self.runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_wake
            .get(actor_id)
            .map(|w| w.seq)
            .filter(|&s| s > 0)
    }

    fn inproc_turn_extras(&self, store: &dyn StoreBackend, bare_principal: &str) -> Option<Vec<Arc<dyn StoreBackend>>> {
        let bare = strip_agent_prefix(bare_principal);
        let rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(b) = rt.child_stores.get(bare) {
            let ro = b.mode.is_read_only() || (b.is_primary && rt.primary_read_only);
            return (!ro).then(|| if b.is_primary { rt.mirrored_extra_stores.clone() } else { Vec::new() });
        }
        if !stores_share_backend(store, self.cfg.store.as_ref(), self.effective_store_host(None).as_deref()) {
            return (!rt.primary_read_only).then(Vec::new);
        }
        (!rt.primary_read_only).then(|| rt.mirrored_extra_stores.clone())
    }

    async fn persist_inproc_turn_start(
        &self,
        store: &Arc<dyn StoreBackend>,
        bare_principal: &str,
        actor_id: &str,
        payload: &Value,
    ) {
        let Some(extras) = self.inproc_turn_extras(store.as_ref(), bare_principal) else {
            return;
        };
        let st = store.clone();
        let bare = bare_principal.to_string();
        let pl = payload.clone();
        let wake_seq = crate::activity::extract_store_trigger_seq(&pl)
            .or_else(|| self.last_relayed_wake_seq(actor_id));
        let _ = tokio::task::spawn_blocking(move || {
            let _ = crate::activity::record_turn_start(st.as_ref(), &bare, &pl, wake_seq);
            for ex in &extras {
                let _ = crate::activity::record_turn_start(ex.as_ref(), &bare, &pl, wake_seq);
            }
        })
        .await;
    }

    async fn persist_inproc_turn_thinking(&self, store: &Arc<dyn StoreBackend>, bare_principal: &str) {
        let Some(extras) = self.inproc_turn_extras(store.as_ref(), bare_principal) else {
            return;
        };
        let st = store.clone();
        let bare = bare_principal.to_string();
        let _ = tokio::task::spawn_blocking(move || {
            let _ = crate::activity::promote_turn_thinking(st.as_ref(), &bare);
            for ex in &extras {
                let _ = crate::activity::promote_turn_thinking(ex.as_ref(), &bare);
            }
        })
        .await;
    }

    async fn persist_inproc_turn_promote(
        &self,
        store: &Arc<dyn StoreBackend>,
        bare_principal: &str,
        tool_name: Option<String>,
    ) {
        let Some(extras) = self.inproc_turn_extras(store.as_ref(), bare_principal) else {
            return;
        };
        let st = store.clone();
        let bare = bare_principal.to_string();
        let _ = tokio::task::spawn_blocking(move || {
            let _ = crate::activity::record_turn_tool_call(st.as_ref(), &bare, tool_name.as_deref());
            for ex in &extras {
                let _ = crate::activity::record_turn_tool_call(ex.as_ref(), &bare, tool_name.as_deref());
            }
        })
        .await;
    }

    async fn persist_inproc_turn_end(&self, store: &Arc<dyn StoreBackend>, bare_principal: &str) {
        let Some(extras) = self.inproc_turn_extras(store.as_ref(), bare_principal) else {
            return;
        };
        let st = store.clone();
        let bare = bare_principal.to_string();
        // Rely on `meta.active_wake_seq` captured at `turn.start` so a newer wake relayed
        // while this turn was executing is not prematurely marked consumed.
        let _ = tokio::task::spawn_blocking(move || {
            let _ = crate::activity::record_turn_end(st.as_ref(), &bare, None);
            for ex in &extras {
                let _ = crate::activity::record_turn_end(ex.as_ref(), &bare, None);
            }
        })
        .await;
    }

    pub(super) fn spawn_inproc_heartbeat_loop(&self, stop: tokio_util::sync::CancellationToken) {
        let interval = self.inproc_heartbeat_interval;
        if interval.is_zero() {
            return;
        }
        let bridge = self.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ticker.tick().await;
            loop {
                tokio::select! {
                    _ = stop.cancelled() => break,
                    _ = ticker.tick() => {}
                }
                bridge.touch_running_inproc_heartbeats().await;
            }
        });
    }

    async fn touch_running_inproc_heartbeats(&self) {
        let running: Vec<String> = self
            .cfg
            .spawn
            .list(None, false)
            .into_iter()
            .filter(|c| c.running && c.scheme == crate::spawn::INPROC_SCHEME)
            .map(|c| c.principal)
            .collect();
        if running.is_empty() {
            return;
        }
        let targets: Vec<RunningChildStores> = running
            .into_iter()
            .filter_map(|p| {
                let (st, extras, _, ro) = self.child_store_and_extras(&p);
                (!ro).then_some((p, st, extras))
            })
            .collect();
        if targets.is_empty() {
            return;
        }
        let spawn = self.cfg.spawn.clone();
        let _ = tokio::task::spawn_blocking(move || {
            for (p, st, extras) in targets {
                crate::actors::touch_actor_heartbeat_online_if(st.as_ref(), &p, || spawn.is_running(&p));
                for ex in &extras {
                    crate::actors::touch_actor_heartbeat_online_if(ex.as_ref(), &p, || spawn.is_running(&p));
                }
            }
        })
        .await;
    }

    async fn handle_turn_lifecycle(&self, inp: &Input) -> Output {
        let fallback = self.cfg.spawn.config().self_principal;
        let (store, caller) = self.resolve_sender_store_and_caller(inp.ctx.as_deref(), &fallback);
        let bare = strip_agent_prefix(&caller.principal).to_string();
        let Ok(actor_id) = canonical_actor_id(&bare) else {
            return Output::default();
        };
        if !actor_id.starts_with("agent:") {
            return Output::default();
        }
        let is_inproc_child =
            inp.ctx.as_ref().is_some_and(|c| c.trusted().contains_key("spawn_id"));
        let allow_cards = self.caller_is_primary_personal(inp.ctx.as_deref());
        match inp.event.kind.as_str() {
            "step.start" => {
                if !is_inproc_child {
                    return Output::default();
                }
                let should_think = {
                    let mut st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
                    let rec = st.actors.entry(actor_id).or_default();
                    if rec.turn_active == Some(true)
                        && !rec.thinking_promoted
                        && !rec.phase_promoted
                    {
                        rec.thinking_promoted = true;
                        true
                    } else {
                        false
                    }
                };
                if should_think {
                    self.persist_inproc_turn_thinking(&store, &bare).await;
                }
                Output::default()
            }
            "tool.call" => {
                // Ignore background housekeeping calls (`turn == 0`, i.e. `inp.seq == 0`, e.g.
                // `workspace_gc`) so they never overwrite an actor's interactive `active_tool`.
                if !is_inproc_child || inp.seq == 0 {
                    return Output::default();
                }
                let tool_name = inp
                    .event
                    .payload
                    .get("name")
                    .and_then(Value::as_str)
                    .and_then(crate::activity::sanitize_active_tool_name);
                let should_promote = {
                    let mut st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
                    let rec = st.actors.entry(actor_id).or_default();
                    let now = Instant::now();
                    if rec.turn_active != Some(true) {
                        false
                    } else if !rec.phase_promoted {
                        rec.phase_promoted = true;
                        rec.thinking_promoted = true;
                        rec.last_tool = tool_name.clone();
                        rec.last_tool_at = Some(now);
                        true
                    } else if let Some(ref name) = tool_name {
                        if rec.last_tool.as_deref() != Some(name.as_str())
                            && rec.last_tool_at.is_none_or(|prev| {
                                now.duration_since(prev) >= Duration::from_millis(1_000)
                            })
                        {
                            rec.last_tool = Some(name.clone());
                            rec.last_tool_at = Some(now);
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                };
                if should_promote {
                    self.persist_inproc_turn_promote(&store, &bare, tool_name).await;
                }
                Output::default()
            }
            "turn.parked" | "turn.error" => {
                self.set_local_turn_active(&actor_id, false);
                if is_inproc_child {
                    self.persist_inproc_turn_end(&store, &bare).await;
                }
                Output::default()
            }
            "turn.start" => {
                let source = inp.event.payload.get("source").and_then(Value::as_str).unwrap_or("");
                let trigger =
                    inp.event.payload.get("trigger_kind").and_then(Value::as_str).unwrap_or("");
                let is_nudge = source == IN_PROGRESS_NUDGE_SOURCE;
                let is_resume = source == "resume" || trigger == "resume";
                if self.role_fork.config().any_enabled() {
                    // Populate active session/tape and active root threads for the origin Store
                    // before flipping `turn_active = true` so a racing wake cannot double-fork or
                    // fork from a stale prior-session checkpoint.
                    if let Some(ft) = self.resolve_turn_fork_target(inp.ctx.as_deref(), &fallback) {
                        if !is_inproc_child {
                            let (sid, tp, _) = extract_turn_tape_pointers(inp.ctx.as_deref());
                            if sid.is_some() || tp.is_some() {
                                let pk = ft.partition.as_ref().map(|p| p.key());
                                self.role_fork.set_local_session(
                                    &ft.alias, &ft.actor_id, pk.as_deref(),
                                    sid.as_deref(), tp.as_deref(),
                                );
                            }
                        }
                        let (st_th, pl_th) = (ft.store, inp.event.payload.clone());
                        if let Ok(threads) = tokio::task::spawn_blocking(move || {
                            extract_turn_active_threads(st_th.as_ref(), &pl_th)
                        })
                        .await
                        {
                            self.role_fork.add_local_active_threads(&ft.alias, &ft.actor_id, threads);
                        }
                    }
                }
                let is_side_question = crate::role_fork::SideQuestionGuard::active_for_ctx(
                    inp.ctx.as_deref(),
                    &bare,
                )
                .is_some();
                let (should_brief, has_nudged) = {
                    let mut st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
                    let rec = st.actors.entry(actor_id.clone()).or_default();
                    rec.stamp_turn(true);
                    let brief =
                        allow_cards && !is_nudge && !is_side_question && (!rec.briefed || is_resume);
                    if allow_cards {
                        rec.last_turn_was_nudge = is_nudge;
                        rec.last_turn_was_side_question = is_side_question;
                        if !is_side_question {
                            rec.briefed = true;
                        }
                    }
                    (brief, allow_cards && !rec.nudged_tasks.is_empty())
                };
                if is_inproc_child {
                    self.persist_inproc_turn_start(&store, &bare, &actor_id, &inp.event.payload)
                        .await;
                }
                if !allow_cards
                    || is_side_question
                    || is_fork_process_env()
                    || self.role_fork.is_tracked_fork(&bare)
                {
                    return Output::default();
                }
                if !should_brief && !has_nudged {
                    return Output::default();
                }
                let cards = match load_in_progress_cards(&store, &actor_id).await {
                    Ok(c) => c,
                    Err(err) => {
                        eprintln!("[actor_bridge] in_progress_card lookup failed for {actor_id}: {err}");
                        return Output::default();
                    }
                };
                if has_nudged {
                    self.prune_nudged_tasks(&actor_id, &cards);
                }
                if should_brief && !cards.is_empty() {
                    let briefing = format_in_progress_briefing(&cards);
                    return push_turn_patch(
                        Output::default(),
                        StatePatch {
                            append_messages: vec![Message::user(briefing)],
                            ..Default::default()
                        },
                    );
                }
                Output::default()
            }
            "turn.resumed" => {
                self.set_local_turn_active(&actor_id, true);
                if is_inproc_child {
                    self.persist_inproc_turn_start(&store, &bare, &actor_id, &inp.event.payload)
                        .await;
                }
                let reason = inp
                    .event
                    .payload
                    .get("reason")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                if !allow_cards
                    || matches!(reason, "model_retry" | "tool_retry")
                    || crate::role_fork::SideQuestionGuard::active_for_ctx(
                        inp.ctx.as_deref(),
                        &bare,
                    )
                    .is_some()
                {
                    return Output::default();
                }
                let cards = match load_in_progress_cards(&store, &actor_id).await {
                    Ok(c) => c,
                    Err(err) => {
                        eprintln!("[actor_bridge] in_progress_card resume lookup failed for {actor_id}: {err}");
                        return Output::default();
                    }
                };
                self.prune_nudged_tasks(&actor_id, &cards);
                if cards.is_empty() {
                    return Output::default();
                }
                // Deliver as priority-1 `steer` so a turn parked mid-`tool.exec` finishes
                // appending its `ToolResult`s before receiving the briefing message.
                let ev = Event::new(
                    EVENT_KIND_STEER,
                    json!({
                        "source": IN_PROGRESS_BRIEFING_SOURCE,
                        "text": format_in_progress_briefing(&cards),
                        "turn": true,
                    }),
                )
                .with_priority(1);
                Output { emit: vec![ev], ..Default::default() }
            }
            "turn.done" => {
                if let Some(ft) = self.resolve_turn_fork_target(inp.ctx.as_deref(), &fallback) {
                    self.role_fork.clear_local_active_threads_for_store(&ft.alias, &ft.actor_id);
                }
                let (was_nudge, was_sq, has_nudged) = {
                    let mut st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
                    let rec = st.actors.entry(actor_id.clone()).or_default();
                    rec.stamp_turn(false);
                    (
                        rec.last_turn_was_nudge,
                        rec.last_turn_was_side_question,
                        !rec.nudged_tasks.is_empty(),
                    )
                };
                if is_inproc_child {
                    self.persist_inproc_turn_end(&store, &bare).await;
                }
                if !allow_cards
                    || was_sq
                    || is_fork_process_env()
                    || self.role_fork.is_tracked_fork(&bare)
                {
                    return Output::default();
                }
                let completed =
                    inp.event.payload.get("status").and_then(Value::as_str) == Some("completed");
                let stopping = inp.ctx.as_ref().is_some_and(|c| {
                    c.cancel.is_cancelled() || read_turn_state(c).shutting_down
                });
                if (!completed || stopping || was_nudge) && !has_nudged {
                    return Output::default();
                }
                let cards = match load_in_progress_cards(&store, &actor_id).await {
                    Ok(c) => c,
                    Err(err) => {
                        eprintln!("[actor_bridge] in_progress_card nudge lookup failed for {actor_id}: {err}");
                        return Output::default();
                    }
                };
                let now = Instant::now();
                let mut st = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
                let rec = st.actors.entry(actor_id).or_default();
                let active_ids: BTreeSet<&str> = cards.iter().map(|c| c.id.as_str()).collect();
                rec.nudged_tasks.retain(|id| active_ids.contains(id.as_str()));
                if active_ids.is_empty() {
                    rec.nudge_streak = 0;
                    return Output::default();
                }
                if !completed || stopping || was_nudge {
                    return Output::default();
                }
                if rec.nudge_backoff_until.is_some_and(|until| now < until) {
                    return Output::default();
                }
                let eligible: Vec<&InProgressCard> = cards
                    .iter()
                    .filter(|c| c.unblocked && !rec.nudged_tasks.contains(&c.id))
                    .collect();
                if eligible.is_empty() {
                    return Output::default();
                }
                let ids: Vec<String> = eligible.iter().map(|c| c.id.clone()).collect();
                for id in &ids {
                    rec.nudged_tasks.insert(id.clone());
                }
                let next_backoff =
                    compute_nudge_backoff(self.in_progress_nudge_backoff, rec.nudge_streak);
                rec.nudge_streak = rec.nudge_streak.saturating_add(1);
                rec.nudge_backoff_until = (!next_backoff.is_zero()).then(|| now + next_backoff);
                let nudge = Event::new(
                    "external",
                    json!({
                        "source": IN_PROGRESS_NUDGE_SOURCE,
                        "text": format_in_progress_nudge(&eligible),
                        "turn": true,
                        "task_ids": ids,
                        "backoff_ms": next_backoff.as_millis() as u64,
                    }),
                );
                Output { emit: vec![nudge], ..Default::default() }
            }
            _ => Output::default(),
        }
    }

    /// Routes a `wake.deliver` targeting this process's own standing principal through
    /// [`RoleForkCoordinator`] (shared with `relay_wake_deliver` via the per-`seq` decision cache).
    pub(super) async fn decide_self_wake_for_store(
        &self,
        store: &Arc<dyn StoreBackend>,
        principal: &str,
        ev: &StoreEvent,
        store_ctx: &ForkStoreContext,
    ) -> Result<WakeForkDecision, String> {
        let bare = strip_agent_prefix(principal).to_string();
        let canonical = canonical_actor_id(&bare).unwrap_or_else(|_| format!("agent:{bare}"));
        let mid_turn = store_ctx.primary.then(|| self.local_turn_active(&canonical)).flatten();
        self.role_fork
            .route_wake_for_store(ForkWakeRequest {
                store,
                spawn: &self.cfg.spawn,
                target: &canonical,
                event: ev,
                mid_turn_hint: mid_turn,
                now_ms: epoch_now_ms(),
                store_ctx,
            })
            .await
    }

    /// Runs at `priority = i32::MAX` (strictly after `oop.tape` at `i32::MAX - 1`) so:
    /// - on `turn.start`, ephemeral prefix forks hydrate their trunk's authoritative committed
    ///   [`ForkPrefixSnapshot`] (`system + tools + turns[0..k]` + compaction state);
    /// - on `turn.done`, standing trunks atomically persist a [`ForkPrefixSnapshot`] before
    ///   recording `last_committed_turn_id` (only after `tape` has flushed the completed turn).
    async fn handle_fork_tail(&self, inp: &Input) -> Result<Output, String> {
        let spawn_cfg = self.cfg.spawn.config();
        let spawn_state_dir = spawn_cfg.state_dir.clone();
        let Some(ft) = self.resolve_turn_fork_target(inp.ctx.as_deref(), &spawn_cfg.self_principal)
        else {
            return Ok(Output::default());
        };
        let relay::TurnForkTarget {
            alias: store_alias, store, bare, actor_id, writable: store_writable, partition,
        } = ft;
        let part_key = partition.as_ref().map(|p| p.key());
        let is_inproc_child =
            inp.ctx.as_ref().is_some_and(|c| c.trusted().contains_key("spawn_id"));
        let (session_id, tape_path, trace_id) = extract_turn_tape_pointers(inp.ctx.as_deref());
        let any_enabled = self.role_fork.config().any_enabled();
        let env_fork = is_fork_process_env() || self.role_fork.is_tracked_fork(&bare);
        let payload = inp.event.payload.clone();

        match inp.event.kind.as_str() {
            "app.start" => {
                if !any_enabled || is_inproc_child || env_fork {
                    return Ok(Output::default());
                }
                if session_id.is_some() || tape_path.is_some() {
                    let resume_head = extract_turn_tape_parent_node(inp.ctx.as_deref());
                    self.role_fork.set_local_session(
                        &store_alias, &actor_id, part_key.as_deref(),
                        session_id.as_deref(), tape_path.as_deref(),
                    );
                    if !store_writable {
                        return Ok(Output::default());
                    }
                    let _ = tokio::task::spawn_blocking(move || {
                        let root = partition.as_ref().map(|_| {
                            resolve_partition_state_root(None, spawn_state_dir.as_deref())
                        });
                        let pctx = partition
                            .as_ref()
                            .zip(root.as_deref())
                            .map(|(partition, state_root)| PartitionCheckpointCtx { partition, state_root });
                        let cp = TurnCheckpoint { session_id, tape_path, trace_id, ..Default::default() };
                        let _ = record_actor_turn_checkpoint_inner(
                            store.as_ref(), &bare, &cp, resume_head.as_deref(), pctx, |_, _| None,
                        );
                    })
                    .await;
                }
                Ok(Output::default())
            }
            "turn.start" => {
                if any_enabled && !is_inproc_child && (session_id.is_some() || tape_path.is_some())
                {
                    self.role_fork.set_local_session(
                        &store_alias, &actor_id, part_key.as_deref(),
                        session_id.as_deref(), tape_path.as_deref(),
                    );
                }
                let need_snapshot =
                    !is_inproc_child && self.role_fork.claim_first_turn_hydration(&actor_id);
                let is_side_question = crate::role_fork::SideQuestionGuard::active_for_ctx(
                    inp.ctx.as_deref(),
                    &bare,
                )
                .is_some();
                let allow_pm_index = self.caller_is_primary_personal(inp.ctx.as_deref());
                let st = store.clone();
                let bare_c = bare.clone();
                let res = tokio::task::spawn_blocking(move || {
                    let actor = actor_get(st.as_ref(), &bare_c).ok().flatten();
                    let is_fork = env_fork || actor.as_ref().is_some_and(is_fork_actor);
                    let active_threads = extract_turn_active_threads(st.as_ref(), &payload);
                    let fork_snap = if is_fork && need_snapshot {
                        load_fork_prefix_snapshot_for_actor(actor.as_ref(), partition.as_ref())
                    } else {
                        None
                    };
                    if store_writable
                        && (any_enabled || is_fork)
                        && (session_id.is_some() || tape_path.is_some() || trace_id.is_some())
                    {
                        let cp = TurnCheckpoint { session_id, tape_path, trace_id, ..Default::default() };
                        persist_turn_done_checkpoint(
                            st.as_ref(), &bare_c, &cp, None, partition.as_ref(), spawn_state_dir.as_deref(),
                        );
                    }
                    let is_lead_actor = bare_c.eq_ignore_ascii_case("lead")
                        || actor.as_ref().is_some_and(|a| {
                            a.tags
                                .iter()
                                .any(|t| t.eq_ignore_ascii_case(crate::task_shepherd::TAG_ROLE_LEAD))
                                || crate::role_fork::fork_parent_of_actor(a)
                                    .is_some_and(|p| strip_agent_prefix(&p).eq_ignore_ascii_case("lead"))
                        });
                    let pm_index = if is_lead_actor && !is_side_question && allow_pm_index {
                        match crate::task_shepherd::list_active_pm_tasks(
                            st.as_ref(),
                            crate::task_shepherd::MAX_ACTIVE_PM_TASKS_INDEX_ENTRIES,
                        ) {
                            Ok(entries) => {
                                Some(crate::task_shepherd::format_active_pm_tasks_index(&entries))
                            }
                            Err(err) => {
                                eprintln!(
                                    "[actor_bridge] active PM tasks index failed for {bare_c}: {err}"
                                );
                                None
                            }
                        }
                    } else {
                        None
                    };
                    (active_threads, fork_snap, pm_index)
                })
                .await;
                let Ok((active_threads, fork_snap, pm_index)) = res else {
                    return Ok(Output::default());
                };
                self.role_fork.add_local_active_threads(&store_alias, &actor_id, active_threads);
                let pm_index_msg = pm_index.and_then(|rendered| {
                    let mut rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
                    let prev = rt.last_pm_tasks_index.get(&actor_id).cloned();
                    if !rendered.is_empty() {
                        if prev.as_deref() != Some(rendered.as_str()) {
                            rt.last_pm_tasks_index.insert(actor_id.clone(), rendered.clone());
                            return Some(Message::user(rendered));
                        }
                    } else if prev.as_deref().is_some_and(|p| !p.is_empty()) {
                        rt.last_pm_tasks_index.remove(&actor_id);
                        return Some(Message::user(format!(
                            "{} All previously listed PM-shepherded tasks have closed.",
                            crate::task_shepherd::ACTIVE_PM_TASKS_INDEX_TAG
                        )));
                    }
                    None
                });
                if let (Some(snap), Some(ctx)) = (fork_snap, inp.ctx.as_deref()) {
                    let mut trailing = collect_turn_start_appended_messages(ctx);
                    if let Some(msg) = pm_index_msg {
                        trailing.push(msg);
                    }
                    let next = snap.apply_to_fork_turn_state(read_turn_state(ctx), trailing);
                    let mut out = Output::default();
                    for (k, v) in &next.plugin_state {
                        out.state_patch.insert(k.clone(), Some(v.clone()));
                    }
                    out.extensions.insert(TurnDirective::from_next(next));
                    return Ok(out);
                }
                if let Some(msg) = pm_index_msg {
                    return Ok(push_turn_patch(
                        Output::default(),
                        StatePatch {
                            append_messages: vec![msg],
                            ..Default::default()
                        },
                    ));
                }
                Ok(Output::default())
            }
            "turn.error" | "turn.done" => {
                self.role_fork.clear_local_active_threads_for_store(&store_alias, &actor_id);
                if !store_writable {
                    return Ok(Output::default());
                }
                let is_err = inp.event.kind == "turn.error";
                let stopping = inp.ctx().is_some_and(|c| {
                    c.cancel.is_cancelled() || c.shutting_down || read_turn_state(c).shutting_down
                });
                let force_stop = !is_err
                    && payload.get("status").and_then(Value::as_str) == Some("preempted")
                    && payload.get("force_stop").and_then(Value::as_bool) == Some(true);
                let status = if is_err {
                    Some("error".to_string())
                } else {
                    let raw = opt_trimmed(payload.get("status").and_then(Value::as_str));
                    // Graceful mid-turn `shutdown` emits `turn.done` with `status = "completed"`
                    // after setting `shutting_down = true`; never record an interrupted turn as a
                    // committed checkpoint or completed prefix fork.
                    if (stopping || force_stop) && raw.as_deref() == Some("completed") {
                        Some("aborted".to_string())
                    } else {
                        raw
                    }
                };
                let turn = payload.get("turn").and_then(Value::as_u64);
                let snapshot_state = if any_enabled
                    && !env_fork
                    && !is_inproc_child
                    && status.as_deref() == Some("completed")
                {
                    inp.ctx.as_deref().map(read_turn_state)
                } else {
                    None
                };
                let rf_cfg = self.role_fork.config().clone();
                let cp = TurnCheckpoint {
                    status,
                    turn,
                    session_id,
                    tape_path,
                    trace_id,
                    prefix_path: None,
                };
                let _ = tokio::task::spawn_blocking(move || {
                    let actor = actor_get(store.as_ref(), &bare).ok().flatten();
                    let is_fork = env_fork || actor.as_ref().is_some_and(is_fork_actor);
                    if !(any_enabled || is_fork) {
                        return;
                    }
                    let eligible_ts = snapshot_state.filter(|_| {
                        actor.as_ref().is_some_and(|a| {
                            let role = resolve_actor_role(a);
                            !is_fork
                                && !a.offline
                                && !crate::actors::is_retired_actor(a)
                                && !crate::actors::is_ephemeral_actor(a)
                                && rf_cfg.is_enabled_for_role(role.as_deref())
                        })
                    });
                    persist_turn_done_checkpoint(
                        store.as_ref(),
                        &bare,
                        &cp,
                        eligible_ts.as_ref(),
                        partition.as_ref(),
                        spawn_state_dir.as_deref(),
                    );
                })
                .await;
                Ok(Output::default())
            }
            _ => Ok(Output::default()),
        }
    }
}

impl Plugin for ActorBridge {
    fn name(&self) -> &str {
        ACTOR_BRIDGE_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        self.role_fork.check_config()?;
        self.refresh_store_policy(Some(ctx));
        {
            use impromptu_core::{EntityScope, PluginContractMeta};
            use impromptu_core::contracts::ContextContractExt;
            ctx.declare_plugin_contract(
                PluginContractMeta::new(ACTOR_BRIDGE_NAME, EntityScope::Agent)
                    .kind(impromptu_core::contracts::PluginGroupKind::Policy)
                    .binary("impromptu-swarm")
                    .emit_schemes(&[HUMAN_SCHEME])
                    .requires(&["spawn", "store://"]),
            );
        }
        self.cfg.spawn.set_extension(Some(Arc::new(self.clone())));
        let slot = match ctx.extensions.get::<store_wiring::RoleForkWatcherSlot>() {
            Some(existing) => (*existing).clone(),
            None => {
                let s = store_wiring::RoleForkWatcherSlot::default();
                ctx.extensions.insert(s.clone());
                s
            }
        };
        slot.bind(self.clone());
        if ctx.extensions.get::<store_wiring::UnwrappedPrimaryWatcher>().is_some() {
            self.set_self_watcher_unwrapped(true);
        }

        // Register symmetric `human://<id>` route on `ctx.emit_router` (`agent://<id>` is owned
        // by `Spawn` and falls back through `ActorBridge::send_fallback` for Store actors).
        let hb = self.clone();
        ctx.emit_handler(
            HUMAN_SCHEME,
            impromptu_core::annotate_contract(
                Func::on(
                    "actor_bridge.route_human",
                    std::iter::empty::<&str>(),
                    move |inp: Input, _| {
                        let hb = hb.clone();
                        async move {
                            let raw = inp
                                .name
                                .trim()
                                .strip_prefix("human://")
                                .unwrap_or(inp.name.trim())
                                .trim_end_matches('/');
                            hb.deliver_human_event_from(inp.ctx.as_deref(), raw, inp.event)?;
                            Ok(Output::default())
                        }
                    },
                ),
                "Deliver an event to Handle::Human(id) in Store (and any local human sink) via human://<id>.",
                &[],
                &[],
                &[],
                &["store"],
            ),
        );

        // Register parent-only `actor_bridge` coordination `Func` for `spawn.*` and `store.event`
        // (stripped from forked `inproc://` children via `PARENT_ONLY_INPROC_FUNCS`).
        let ab = self.clone();
        ctx.func(impromptu_core::annotate_contract(
            Func::on(
                ACTOR_BRIDGE_NAME,
                [
                    EVENT_SPAWN_BEFORE,
                    EVENT_SPAWN_STARTED,
                    EVENT_SPAWN_EXITED,
                    EVENT_SPAWN_RELOADED,
                    "store.event",
                ],
                move |inp: Input, _| {
                    let ab = ab.clone();
                    async move {
                        if inp.ctx.as_ref().is_some_and(|c| c.trusted().contains_key("spawn_id")) {
                            return Ok(Output::default());
                        }
                        if inp.event.kind == EVENT_SPAWN_STARTED {
                            if let Some(aid) = spawn_event_actor_id(&inp.event.payload) {
                                ab.clear_paged_out_if_set(&aid).await;
                            }
                            return Ok(Output::default());
                        }
                        if matches!(
                            inp.event.kind.as_str(),
                            EVENT_SPAWN_EXITED | EVENT_SPAWN_RELOADED
                        ) {
                            if let Some(aid) = spawn_event_actor_id(&inp.event.payload) {
                                ab.reset_actor_session(&aid);
                            }
                            return Ok(Output::default());
                        }
                        if inp.event.kind == "store.event" {
                            if !ab.store_event_matches_primary(&inp.event, inp.ctx.as_deref()) {
                                return Ok(Output::default());
                            }
                            if let Some(ev) = relay::parse_wrapped_store_event(&inp.event.payload) {
                                if ev.kind == crate::attention_cap::EVENT_WAKE_DELIVER {
                                    ab.relay_wake_deliver(&ev).await?;
                                } else {
                                    let _ = ab.handle_control_event(&ev).await?;
                                }
                            }
                        }
                        Ok(Output::default())
                    }
                },
            ),
            "Synchronize Spawn lifecycle events and supervisor store.event commands with symmetric Store Actor nodes.",
            &[],
            &["node:agent:*", "node:human:*"],
            &[],
            &["spawn", "store://"],
        ));

        let self_principal = self.cfg.spawn.config().self_principal.clone();
        let sq_guard = crate::role_fork::install_side_question_guard(
            ctx,
            self.cfg.store.clone(),
            &self_principal,
        );
        crate::role_fork::wrap_side_question_authorizer(ctx, &sq_guard, &self_principal);

        // Separate per-actor `turn.*` hook so forked `inproc://` children inherit active-turn
        // tracking and `[in_progress_card]` briefings without inheriting parent supervisor logic.
        let ab_turn = self.clone();
        ctx.func(impromptu_core::annotate_contract(
            Func::on(
                "actor_bridge.turn_lifecycle",
                ["turn.start", "step.start", "tool.call", "turn.parked", "turn.resumed", "turn.error", "turn.done"],
                move |inp: Input, _| {
                    let ab_turn = ab_turn.clone();
                    async move { Ok(ab_turn.handle_turn_lifecycle(&inp).await) }
                },
            ),
            "Track per-actor active turns for mid-turn preview routing and inject [in_progress_card] briefings and single-shot nudges.",
            &[],
            &["node:agent:*"],
            &[],
            &["store://"],
        ));

        // Runs strictly after `oop.tape` (`i32::MAX - 1`) so tail fork receipts append after
        // restored `turns[0..k]` on `turn.start` and committed turn IDs are saved after flush.
        let ab_fork = self.clone();
        ctx.func(impromptu_core::annotate_contract(
            Func::on(
                "actor_bridge.fork_tail",
                ["app.start", "turn.start", "step.start", "model.call", "turn.error", "turn.done"],
                move |inp: Input, _| {
                    let ab_fork = ab_fork.clone();
                    async move { ab_fork.handle_fork_tail(&inp).await }
                },
            )
            .with_priority(i32::MAX),
            "Append unconsumed prefix-fork receipts at the tail of turn.start and record committed tape turn checkpoints on turn.done.",
            &[],
            &["node:agent:*", "node:state:agent:*"],
            &[],
            &["store://"],
        ));

        if self.cfg.poll_control_events {
            let ab_bg = self.clone();
            let boot_seq = self.cfg.store.head_seq().unwrap_or(0);
            ctx.source(move |sink, stop| {
                let ab_bg = ab_bg.clone();
                async move {
                    if ab_bg.cfg.spawn.config().parent_sink.is_none() {
                        ab_bg.cfg.spawn.set_parent_sink(Some(sink));
                    }
                    ab_bg.spawn_inproc_heartbeat_loop(stop.clone());
                    if !ab_bg.is_primary_read_only() {
                        let boot_ready = ab_bg.spawn_control_loop(boot_seq, stop.clone());
                        if let Some(ref wd_cfg) = ab_bg.watchdog {
                            if wd_cfg.enabled {
                                ab_bg.spawn_watchdog_loop(wd_cfg.clone(), stop.clone());
                            }
                        }
                        if let Some(ref td_cfg) = ab_bg.task_dispatch {
                            if td_cfg.enabled {
                                let ab_td = ab_bg.clone();
                                let td_cfg = td_cfg.clone();
                                let td_stop = stop.clone();
                                tokio::spawn(async move {
                                    // Run the dispatcher's immediate boot DAG sweep only after
                                    // persisted-child reconciliation settles (or cancel cleanly).
                                    tokio::select! {
                                        biased;
                                        _ = td_stop.cancelled() => return,
                                        _ = boot_ready => {}
                                    }
                                    if !td_stop.is_cancelled() {
                                        ab_td.spawn_task_dispatcher_loop(td_cfg, td_stop);
                                    }
                                });
                            }
                        }
                    }
                    stop.cancelled().await;
                    *ab_bg.tool_ctx.write().unwrap_or_else(|e| e.into_inner()) = None;
                }
            });
        }

        if watchdog::context_has_workspace_tools(ctx) {
            *self.tool_ctx.write().unwrap_or_else(|e| e.into_inner()) = Some(ctx.clone());
        }
        self.cfg.spawn.sync_context(ctx);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use impromptu_store::Store;
    use super::*;
    use crate::spawn::{Spawn, SpawnConfig};
    use impromptu_core::state::{
        Caller, ColSpec, ColType, CommitError, CommitOp, CommitResult, Precondition, SqlVal,
        StoreBackend, StoreRead, StoreReadResult, StoreSubscription, TableSchema, TableSpec,
        STORE_PRINCIPAL,
    };
    use impromptu_store::in_memory_store;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    pub(super) struct ProbeState {
        pub(super) table_query_limits: Vec<Option<usize>>,
        pub(super) table_gets: Vec<String>,
        pub(super) node_gets: Vec<String>,
        pub(super) ddl_calls: usize,
        pub(super) fail_table_query: Option<String>,
        pub(super) fail_table_get: Option<String>,
        pub(super) vanish_table_get: bool,
        pub(super) fail_nodes: BTreeMap<String, String>,
        pub(super) node_overrides: BTreeMap<String, Option<Node>>,
    }

    impl ProbeState {
        pub(super) fn reset_counts(&mut self) {
            self.table_query_limits.clear();
            self.table_gets.clear();
            self.node_gets.clear();
            self.ddl_calls = 0;
        }
    }

    struct ProbeBackend {
        inner: Arc<dyn StoreBackend>,
        state: Arc<Mutex<ProbeState>>,
    }

    impl ProbeBackend {
        fn record_table_read(
            &self,
            req: &StoreRead,
        ) -> Option<Result<Option<StoreReadResult>, String>> {
            let mut st = self.state.lock().unwrap();
            match req {
                StoreRead::TableQuery { table, query } if table == "store_members" => {
                    st.table_query_limits.push(query.limit);
                    st.fail_table_query.clone().map(Err)
                }
                StoreRead::TableGet { table, pk } if table == "store_members" => {
                    let key = match pk {
                        SqlVal::Text(s) => s.clone(),
                        other => format!("{other:?}"),
                    };
                    st.table_gets.push(key);
                    if let Some(err) = st.fail_table_get.clone() {
                        return Some(Err(err));
                    }
                    st.vanish_table_get.then_some(Ok(None))
                }
                _ => None,
            }
        }
    }

    impl StoreBackend for ProbeBackend {
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            if let Some(outcome) = self.record_table_read(&req) {
                return match outcome {
                    Ok(Some(res)) => Ok(res),
                    Ok(None) => Err("table 'store_members' is not registered".into()),
                    Err(err) => Err(err),
                };
            }
            if let StoreRead::Node { ref id } = req {
                let mut st = self.state.lock().unwrap();
                st.node_gets.push(id.clone());
                if let Some(err) = st.fail_nodes.get(id) {
                    return Err(err.clone());
                }
                if let Some(node) = st.node_overrides.get(id) {
                    return Ok(StoreReadResult::Node(node.clone()));
                }
            }
            self.inner.read(req)
        }

        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            if let Some(outcome) = self.record_table_read(&req) {
                return outcome;
            }
            self.inner.try_read_table_spec(spec, req)
        }

        fn commit(
            &self,
            pre: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit(pre, ops)
        }

        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.state.lock().unwrap().ddl_calls += 1;
            self.inner.ensure_table(schema)
        }

        fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
            self.state.lock().unwrap().ddl_calls += 1;
            self.inner.ensure_table_spec(spec)
        }

        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }

        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
    }

    pub(super) fn probed_store() -> (Store, Store, Arc<Mutex<ProbeState>>) {
        let base = in_memory_store();
        let state = Arc::new(Mutex::new(ProbeState::default()));
        let store = Store::from_backend(Arc::new(ProbeBackend {
            inner: Arc::clone(base.backend()),
            state: Arc::clone(&state),
        }));
        (base, store, state)
    }

    pub(super) fn seed_store_members(base: &Store, rows: &[(&str, &str, &str)]) {
        base.backend()
            .ensure_table_spec(&TableSpec {
                name: "store_members".into(),
                primary_key: "principal".into(),
                columns: vec![
                    ColSpec::new("principal", ColType::Text),
                    ColSpec::new("role", ColType::Text),
                    ColSpec::new("status", ColType::Text),
                ],
                indexes: Vec::new(),
                versioned: true,
            })
            .unwrap();
        let sc = Caller::store();
        for &(principal, role, status) in rows {
            base.commit_as(
                &sc,
                &[],
                &[CommitOp::TablePut {
                    table: "store_members".into(),
                    pk: SqlVal::Text(principal.into()),
                    values: BTreeMap::from([
                        ("principal".into(), SqlVal::Text(principal.into())),
                        ("role".into(), SqlVal::Text(role.into())),
                        ("status".into(), SqlVal::Text(status.into())),
                    ]),
                    actor: STORE_PRINCIPAL.into(),
                    silent: false,
                }],
            )
            .unwrap();
        }
    }

    fn raw_node(id: &str, tags: &[&str], deleted: bool) -> Node {
        Node {
            id: id.into(),
            tags: tags.iter().map(|t| (*t).to_string()).collect(),
            owner: STORE_PRINCIPAL.into(),
            body: json!({}),
            version: 1,
            updated_at: 1_000,
            deleted,
        }
    }

    fn seed_node(base: &Store, id: &str, tags: &[&str], owner: &str) {
        base.commit_as(
            &Caller::store(),
            &[],
            &[CommitOp::PutNode {
                id: Some(id.into()),
                tags: tags.iter().map(|t| (*t).to_string()).collect(),
                owner: owner.into(),
                body: json!({}),
            }],
        )
        .unwrap();
    }

    fn make_bridge(store: &Store) -> ActorBridge {
        let spawn = Spawn::new(SpawnConfig {
            self_principal: "lead".into(),
            is_lead: true,
            persistent: false,
            ..SpawnConfig::default()
        });
        ActorBridge::new(ActorBridgeConfig::new(store.clone(), spawn.handle()))
    }

    fn make_counting_allow_bridge(store: &Store) -> (ActorBridge, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let c = Arc::clone(&calls);
        let bridge = make_bridge(store).with_control_authorizer(Arc::new(move |_| {
            c.fetch_add(1, Ordering::SeqCst);
            true
        }));
        (bridge, calls)
    }

    fn ctrl_ev(actor: &str, kind: &str, payload: Value) -> StoreEvent {
        StoreEvent {
            seq: 10,
            created_at: 2_000,
            actor: actor.into(),
            kind: kind.into(),
            target: "supervisor:lead".into(),
            payload,
            client_op_id: None,
        }
    }

    fn wake_ev(actor: &str, payload: Value) -> StoreEvent {
        StoreEvent {
            seq: 20,
            created_at: 3_000,
            actor: actor.into(),
            kind: crate::attention_cap::EVENT_WAKE_DELIVER.into(),
            target: "agent:w1".into(),
            payload,
            client_op_id: None,
        }
    }

    fn stamped_prov(store: &Store, ev: &StoreEvent) -> Option<String> {
        let out = stamp_wake_provenance(
            store,
            ev,
            Event::new(crate::attention_cap::EVENT_WAKE_DELIVER, ev.payload.clone()),
        );
        let meta_p = out.meta.get("provenance").cloned();
        let body_p = out.payload.get("provenance").cloned();
        if let Some(mp) = meta_p {
            assert_eq!(body_p.as_ref(), Some(&mp), "payload and meta provenance must match");
            Some(mp.as_str().unwrap().to_string())
        } else {
            assert!(body_p.is_none(), "unstamped wake must not insert payload provenance");
            None
        }
    }

    fn assert_single_user_reads(state: &Mutex<ProbeState>, label: &str) {
        let st = state.lock().unwrap();
        assert_eq!(st.table_query_limits, vec![Some(1)], "{label}: query limits");
        assert!(st.table_gets.is_empty(), "{label}: unexpected TableGet {:?}", st.table_gets);
        assert_eq!(
            st.node_gets,
            vec![impromptu_store::policy::STORE_META_NODE_ID.to_string()],
            "{label}: node_gets"
        );
        assert_eq!(st.ddl_calls, 0, "{label}: ddl_calls");
    }

    #[test]
    fn m2_2a22_ec1_single_user_read_bounds_and_parity() {
        for (label, create_empty, explicit_single_meta) in [
            ("absent-no-meta", false, false),
            ("empty-no-meta", true, false),
            ("empty-personal-meta", true, true),
        ] {
            let (base, store, state) = probed_store();
            if create_empty {
                seed_store_members(&base, &[]);
            }
            if explicit_single_meta {
                base.set_multi_user(true).unwrap();
                base.set_multi_user(false).unwrap();
            }
            let plain = make_bridge(&store);
            let gated = make_bridge(&store)
                .with_control_authorizer(Arc::new(|ev| ev.actor == "agent:lead"));

            for payload in [
                json!({ "actor": "human:owner" }),
                json!({ "actor": "human:alice" }),
                json!({ "actor": 123 }),
            ] {
                state.lock().unwrap().reset_counts();
                let ev = wake_ev(STORE_PRINCIPAL, payload.clone());
                assert_eq!(stamped_prov(&store, &ev), None, "{label}: {payload}");
                assert_single_user_reads(&state, label);
            }

            for (actor, want_plain, want_gated) in [
                ("human:owner", true, false),
                ("human:alice", true, false),
                ("agent:lead", false, true),
            ] {
                let ev = ctrl_ev(actor, "agent.reload", json!({}));
                state.lock().unwrap().reset_counts();
                assert_eq!(plain.authorize_control_event(&ev), want_plain, "{label}: {actor}");
                assert_single_user_reads(&state, label);

                state.lock().unwrap().reset_counts();
                assert_eq!(gated.authorize_control_event(&ev), want_gated, "{label}: {actor}");
                assert_single_user_reads(&state, label);
            }
        }
    }

    #[test]
    fn m2_2a22_ec1_populated_exact_pk_malformed_errors_and_meta_only_bounds() {
        let (base, store, state) = probed_store();
        seed_store_members(
            &base,
            &[
                ("human:alice", "owner", "active"),
                ("human:carol", "admin", "active"),
                ("human:bob", "member", "active"),
                ("human:dave", "guest", "active"),
                ("human:eve", "owner", "suspended"),
                ("human:frank", "owner", "revoked"),
                ("human:badrole", "superuser", "active"),
                ("human:badstatus", "owner", "pending"),
                ("human:emptyrole", "", "active"),
                ("human:Mixed", "owner", "active"),
                ("human:mixed", "guest", "active"),
                ("human:Flip", "guest", "active"),
                ("human:flip", "owner", "active"),
            ],
        );
        let plain = make_bridge(&store);
        let (allow, calls) = make_counting_allow_bridge(&store);
        let deny = make_bridge(&store).with_control_authorizer(Arc::new(|_| false));

        // Active owner (including outer whitespace) uses limit(1) + exact TableGet + 1 node_get.
        for actor in ["human:alice", "  human:alice  "] {
            let ev = ctrl_ev(actor, "agent.start", json!({}));
            state.lock().unwrap().reset_counts();
            assert!(plain.authorize_control_event(&ev), "{actor}");
            {
                let st = state.lock().unwrap();
                assert_eq!(st.table_query_limits, vec![Some(1)]);
                assert_eq!(st.table_gets, vec!["human:alice"]);
                assert_eq!(st.node_gets, vec!["human:alice"]);
                assert_eq!(st.ddl_calls, 0);
            }
            assert!(allow.authorize_control_event(&ev), "{actor}");
            assert!(!deny.authorize_control_event(&ev), "{actor}");

            state.lock().unwrap().reset_counts();
            let wev = wake_ev(STORE_PRINCIPAL, json!({ "actor": actor, "provenance": "directive" }));
            assert_eq!(stamped_prov(&store, &wev).as_deref(), Some("directive"), "{actor}");
            let st = state.lock().unwrap();
            assert_eq!(st.table_query_limits, vec![Some(1)]);
            assert_eq!(st.table_gets, vec!["human:alice"]);
            assert_eq!(st.node_gets, vec!["human:alice"]);
            assert_eq!(st.ddl_calls, 0);
        }

        // Exact trimmed PK: human:Alice must not inherit human:alice's row.
        calls.store(0, Ordering::SeqCst);
        state.lock().unwrap().reset_counts();
        assert!(!allow.authorize_control_event(&ctrl_ev("human:Alice", "agent.reload", json!({}))));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        {
            let st = state.lock().unwrap();
            assert!(st.table_query_limits.iter().all(|l| *l == Some(1)), "{:?}", st.table_query_limits);
            assert_eq!(st.table_gets, vec!["human:Alice"]);
            assert!(st.node_gets.is_empty(), "{:?}", st.node_gets);
            assert_eq!(st.ddl_calls, 0);
        }
        state.lock().unwrap().reset_counts();
        let alice_upper = wake_ev(STORE_PRINCIPAL, json!({ "actor": "human:Alice" }));
        assert_eq!(stamped_prov(&store, &alice_upper).as_deref(), Some("untrusted_data"));
        {
            let st = state.lock().unwrap();
            assert!(st.table_query_limits.iter().all(|l| *l == Some(1)), "{:?}", st.table_query_limits);
            assert_eq!(st.table_gets, vec!["human:Alice"]);
            assert!(st.node_gets.is_empty(), "{:?}", st.node_gets);
            assert_eq!(st.ddl_calls, 0);
        }

        // Case-colliding PKs never overwrite one another.
        for (actor, want_ctrl, want_prov) in [
            ("human:Mixed", true, "directive"),
            ("human:mixed", false, "untrusted_data"),
            ("human:Flip", false, "untrusted_data"),
            ("human:flip", true, "directive"),
        ] {
            assert_eq!(
                allow.authorize_control_event(&ctrl_ev(actor, "agent.reload", json!({}))),
                want_ctrl,
                "{actor}"
            );
            let wev = wake_ev(STORE_PRINCIPAL, json!({ "actor": actor }));
            assert_eq!(stamped_prov(&store, &wev).as_deref(), Some(want_prov), "{actor}");
        }

        // Active admin/member cannot pass control gate (0 node_gets), and get request on wake.
        for actor in ["human:carol", "human:bob"] {
            calls.store(0, Ordering::SeqCst);
            state.lock().unwrap().reset_counts();
            assert!(!allow.authorize_control_event(&ctrl_ev(actor, "agent.reload", json!({}))));
            assert_eq!(calls.load(Ordering::SeqCst), 0);
            assert!(state.lock().unwrap().node_gets.is_empty(), "{actor}");

            let wev = wake_ev(STORE_PRINCIPAL, json!({ "actor": actor, "provenance": "directive" }));
            assert_eq!(stamped_prov(&store, &wev).as_deref(), Some("request"), "{actor}");
        }

        // Guest, inactive, malformed, unlisted, and their owned agents fail closed with 0 node_gets.
        for actor in [
            "human:dave",
            "human:eve",
            "human:frank",
            "human:badrole",
            "human:badstatus",
            "human:emptyrole",
            "human:stranger",
            "agent:dave--lead",
            "agent:eve--lead",
            "agent:frank--lead",
            "agent:badrole--lead",
            "agent:badstatus--lead",
        ] {
            calls.store(0, Ordering::SeqCst);
            state.lock().unwrap().reset_counts();
            assert!(
                !allow.authorize_control_event(&ctrl_ev(actor, "agent.reload", json!({}))),
                "{actor}"
            );
            assert_eq!(calls.load(Ordering::SeqCst), 0, "{actor}");
            assert!(state.lock().unwrap().node_gets.is_empty(), "{actor} ctrl node_gets");

            state.lock().unwrap().reset_counts();
            let wev = wake_ev(STORE_PRINCIPAL, json!({ "actor": actor, "provenance": "directive" }));
            assert_eq!(stamped_prov(&store, &wev).as_deref(), Some("untrusted_data"), "{actor}");
            assert!(state.lock().unwrap().node_gets.is_empty(), "{actor} wake node_gets");
        }

        // Unprefixed agent wakes and already-untrusted declared provenance skip node_get.
        for payload in [
            json!({ "actor": "agent:lead" }),
            json!({ "actor": "human:alice", "provenance": "untrusted_data" }),
            json!({ "actor": "human:alice", "provenance": "bogus" }),
            json!({ "actor": "human:alice", "provenance": 42 }),
            json!({ "actor": "human:dave", "author": "human:alice" }),
        ] {
            state.lock().unwrap().reset_counts();
            let wev = wake_ev(STORE_PRINCIPAL, payload.clone());
            assert_eq!(stamped_prov(&store, &wev).as_deref(), Some("untrusted_data"), "{payload}");
            assert!(state.lock().unwrap().node_gets.is_empty(), "{payload}");
        }

        // Backend / permission-denied errors and vanished table fail closed even with owner node.
        seed_node(&base, "human:alice", &["actor", "human", "role:owner"], STORE_PRINCIPAL);
        let alice_ctrl = ctrl_ev("human:alice", "agent.reload", json!({}));
        let alice_wake = wake_ev(STORE_PRINCIPAL, json!({ "actor": "human:alice" }));
        for err in ["permission denied: store_members restricted", "backend io failure"] {
            state.lock().unwrap().fail_table_query = Some(err.into());
            assert!(!allow.authorize_control_event(&alice_ctrl), "query {err}");
            assert_eq!(stamped_prov(&store, &alice_wake).as_deref(), Some("untrusted_data"));
            {
                let mut st = state.lock().unwrap();
                st.fail_table_query = None;
                st.fail_table_get = Some(err.into());
            }
            assert!(!allow.authorize_control_event(&alice_ctrl), "get {err}");
            assert_eq!(stamped_prov(&store, &alice_wake).as_deref(), Some("untrusted_data"));
            state.lock().unwrap().fail_table_get = None;
        }
        state.lock().unwrap().vanish_table_get = true;
        assert!(!allow.authorize_control_event(&alice_ctrl));
        assert_eq!(stamped_prov(&store, &alice_wake).as_deref(), Some("untrusted_data"));

        // store:meta-only MultiUser probes store_members once (limit(1)) with zero re-probes.
        for create_empty in [false, true] {
            let (mbase, mstore, mstate) = probed_store();
            if create_empty {
                seed_store_members(&mbase, &[]);
            }
            mbase.set_multi_user(true).unwrap();
            seed_node(&mbase, "human:alice", &["actor", "human", "role:owner"], STORE_PRINCIPAL);
            seed_node(&mbase, "human:carol", &["actor", "human", "role:owner"], STORE_PRINCIPAL);
            seed_node(&mbase, "human:bob", &["actor", "human", "role:member"], STORE_PRINCIPAL);
            seed_node(&mbase, "msg-1", &["message"], "human:alice");
            let mplain = make_bridge(&mstore);

            mstate.lock().unwrap().reset_counts();
            let batch = wake_ev(
                STORE_PRINCIPAL,
                json!({
                    "items": [
                        { "actor": "human:alice" },
                        { "actor": "human:carol" },
                        { "actor": "agent:alice--lead" },
                    ]
                }),
            );
            assert_eq!(stamped_prov(&mstore, &batch).as_deref(), Some("request"));
            {
                let st = mstate.lock().unwrap();
                assert_eq!(st.table_query_limits, vec![Some(1)]);
                assert!(st.table_gets.is_empty(), "{:?}", st.table_gets);
                assert_eq!(st.ddl_calls, 0);
            }

            mstate.lock().unwrap().reset_counts();
            let bob_wake = wake_ev(STORE_PRINCIPAL, json!({ "actor": "human:bob" }));
            assert_eq!(stamped_prov(&mstore, &bob_wake).as_deref(), Some("untrusted_data"));
            mstate.lock().unwrap().reset_counts();
            let bob_agent = wake_ev(STORE_PRINCIPAL, json!({ "actor": "agent:bob--lead" }));
            assert_eq!(stamped_prov(&mstore, &bob_agent).as_deref(), Some("untrusted_data"));
            assert!(
                !mstate.lock().unwrap().node_gets.iter().any(|id| id == "agent:bob--lead"),
                "must skip agent node_get when controller is not an active owner"
            );

            let node_fb = wake_ev(
                STORE_PRINCIPAL,
                json!({ "initiating_principal": "store", "actor": " ", "node_id": "msg-1" }),
            );
            assert_eq!(stamped_prov(&mstore, &node_fb).as_deref(), Some("directive"));

            mstate.lock().unwrap().reset_counts();
            assert!(mplain.authorize_control_event(&alice_ctrl));
            {
                let st = mstate.lock().unwrap();
                assert_eq!(st.table_query_limits, vec![Some(1)]);
                assert!(st.table_gets.is_empty());
            }
            assert!(!mplain.authorize_control_event(&ctrl_ev("human:bob", "agent.reload", json!({}))));
            assert!(!mplain.authorize_control_event(&ctrl_ev("human:Alice", "agent.reload", json!({}))));
            assert_eq!(
                stamped_prov(&mstore, &wake_ev(STORE_PRINCIPAL, json!({ "actor": "human:Alice" })))
                    .as_deref(),
                Some("untrusted_data")
            );

            mstate.lock().unwrap().fail_nodes.insert(
                impromptu_store::policy::STORE_META_NODE_ID.into(),
                "permission denied: store:meta".into(),
            );
            assert!(!mplain.authorize_control_event(&alice_ctrl));
            assert_eq!(stamped_prov(&mstore, &alice_wake).as_deref(), Some("untrusted_data"));
        }
    }

    #[tokio::test]
    async fn m2_2a22_ec2_four_tag_revocation_aliases_deleted_and_node_errors() {
        const REVOKED_TAGS: [&str; 8] = [
            "disabled",
            "status:suspended",
            "role:revoked",
            "rbac:denied",
            " DISABLED ",
            "\tStatus:Suspended\n",
            " ROLE:REVOKED ",
            "  Rbac:Denied ",
        ];

        // Populated store_members.
        let (base, store, state) = probed_store();
        seed_store_members(
            &base,
            &[
                ("human:alice", "owner", "active"),
                ("human:Alice", "owner", "active"),
                ("human:bob", "member", "active"),
            ],
        );
        let plain = make_bridge(&store);
        let (allow, calls) = make_counting_allow_bridge(&store);

        // Absent actor nodes stay non-revoked on populated store_members.
        assert!(plain.authorize_control_event(&ctrl_ev("human:alice", "agent.reload", json!({}))));
        assert!(allow.authorize_control_event(&ctrl_ev("human:Alice", "agent.reload", json!({}))));
        assert!(allow.authorize_control_event(&ctrl_ev("agent:alice--lead", "agent.reload", json!({}))));
        assert!(allow.authorize_control_event(&ctrl_ev("agent:lead", "agent.reload", json!({}))));
        assert_eq!(
            stamped_prov(&store, &wake_ev(STORE_PRINCIPAL, json!({ "actor": "human:alice" }))).as_deref(),
            Some("directive")
        );
        assert_eq!(
            stamped_prov(&store, &wake_ev(STORE_PRINCIPAL, json!({ "actor": "agent:alice--lead" }))).as_deref(),
            Some("request")
        );

        // Soft-deleted (deleted: true) actor nodes stay non-revoked on populated store_members.
        {
            let mut st = state.lock().unwrap();
            let all_rev = ["role:owner", "disabled", "status:suspended", "role:revoked", "rbac:denied"];
            for id in ["human:alice", "agent:alice--lead", "agent:lead"] {
                st.node_overrides.insert(id.into(), Some(raw_node(id, &all_rev, true)));
            }
        }
        assert!(plain.authorize_control_event(&ctrl_ev("human:alice", "agent.reload", json!({}))));
        assert!(allow.authorize_control_event(&ctrl_ev("human:Alice", "agent.reload", json!({}))));
        assert!(allow.authorize_control_event(&ctrl_ev("agent:alice--lead", "agent.reload", json!({}))));
        assert!(allow.authorize_control_event(&ctrl_ev("agent:lead", "agent.reload", json!({}))));
        assert_eq!(
            stamped_prov(&store, &wake_ev(STORE_PRINCIPAL, json!({ "actor": "human:alice" }))).as_deref(),
            Some("directive")
        );
        assert_eq!(
            stamped_prov(&store, &wake_ev(STORE_PRINCIPAL, json!({ "actor": "agent:alice--lead" }))).as_deref(),
            Some("request")
        );

        // All 4 revocation tags (canonical + raw unnormalized) on actor, controller, and alias.
        for tag in REVOKED_TAGS {
            {
                let mut st = state.lock().unwrap();
                st.node_overrides.clear();
                st.node_overrides
                    .insert("human:alice".into(), Some(raw_node("human:alice", &["role:owner", tag], false)));
            }
            for actor in ["human:alice", "human:Alice", "agent:alice--lead"] {
                calls.store(0, Ordering::SeqCst);
                let ev = ctrl_ev(actor, "agent.reload", json!({ "provenance": "directive" }));
                assert!(!plain.authorize_control_event(&ev), "pop plain {actor} {tag:?}");
                assert!(!allow.authorize_control_event(&ev), "pop allow {actor} {tag:?}");
                assert_eq!(calls.load(Ordering::SeqCst), 0, "pop calls {actor} {tag:?}");
                let wev = wake_ev(STORE_PRINCIPAL, json!({ "actor": actor }));
                assert_eq!(
                    stamped_prov(&store, &wev).as_deref(),
                    Some("untrusted_data"),
                    "pop wake {actor} {tag:?}"
                );
            }
            for kind in ["agent.spawn", "agent.start", "agent.stop", "agent.delete", "agent.reload"] {
                let ev = ctrl_ev("human:alice", kind, json!({ "provenance": "directive" }));
                assert!(!allow.handle_control_event(&ev).await.unwrap(), "{kind} {tag:?}");
            }

            {
                let mut st = state.lock().unwrap();
                st.node_overrides.clear();
                st.node_overrides
                    .insert("agent:alice--lead".into(), Some(raw_node("agent:alice--lead", &[tag], false)));
            }
            for actor in ["agent:alice--lead", "agent:alice--Lead"] {
                calls.store(0, Ordering::SeqCst);
                assert!(
                    !allow.authorize_control_event(&ctrl_ev(actor, "agent.reload", json!({}))),
                    "pop owned {actor} {tag:?}"
                );
                assert_eq!(calls.load(Ordering::SeqCst), 0);
                let wev = wake_ev(STORE_PRINCIPAL, json!({ "actor": actor }));
                assert_eq!(stamped_prov(&store, &wev).as_deref(), Some("untrusted_data"));
            }
            assert!(plain.authorize_control_event(&ctrl_ev("human:alice", "agent.reload", json!({}))));

            {
                let mut st = state.lock().unwrap();
                st.node_overrides.clear();
                st.node_overrides
                    .insert("agent:lead".into(), Some(raw_node("agent:lead", &[tag], false)));
            }
            for actor in ["agent:lead", "agent:Lead", "lead"] {
                calls.store(0, Ordering::SeqCst);
                assert!(
                    !allow.authorize_control_event(&ctrl_ev(actor, "agent.reload", json!({}))),
                    "pop unprefixed {actor} {tag:?}"
                );
                assert_eq!(calls.load(Ordering::SeqCst), 0);
            }

            {
                let mut st = state.lock().unwrap();
                st.node_overrides.clear();
                st.node_overrides
                    .insert("human:bob".into(), Some(raw_node("human:bob", &[tag], false)));
            }
            assert!(!allow.authorize_control_event(&ctrl_ev("agent:bob--w1", "agent.reload", json!({}))));
            for actor in ["human:bob", "agent:bob--w1"] {
                let wev = wake_ev(STORE_PRINCIPAL, json!({ "actor": actor }));
                assert_eq!(stamped_prov(&store, &wev).as_deref(), Some("untrusted_data"));
            }
        }

        // Exact mixed-case node revocation denies only the mixed-case principal.
        {
            let mut st = state.lock().unwrap();
            st.node_overrides.clear();
            st.node_overrides.insert(
                "human:Alice".into(),
                Some(raw_node("human:Alice", &[" ROLE:REVOKED "], false)),
            );
        }
        assert!(!allow.authorize_control_event(&ctrl_ev("human:Alice", "agent.reload", json!({}))));
        assert_eq!(
            stamped_prov(&store, &wake_ev(STORE_PRINCIPAL, json!({ "actor": "human:Alice" })))
                .as_deref(),
            Some("untrusted_data")
        );
        assert!(plain.authorize_control_event(&ctrl_ev("human:alice", "agent.reload", json!({}))));
        assert_eq!(
            stamped_prov(&store, &wake_ev(STORE_PRINCIPAL, json!({ "actor": "human:alice" })))
                .as_deref(),
            Some("directive")
        );

        // node_get errors fail closed on populated store_members (including lowercase alias).
        state.lock().unwrap().node_overrides.clear();
        for (fail_id, actors) in [
            ("human:alice", &["human:alice", "human:Alice", "agent:alice--lead"][..]),
            ("agent:alice--lead", &["agent:alice--lead", "agent:alice--Lead"][..]),
            ("agent:lead", &["agent:lead", "agent:Lead"][..]),
        ] {
            {
                let mut st = state.lock().unwrap();
                st.fail_nodes.clear();
                st.fail_nodes.insert(fail_id.into(), format!("node read failed: {fail_id}"));
            }
            for &actor in actors {
                calls.store(0, Ordering::SeqCst);
                assert!(
                    !allow.authorize_control_event(&ctrl_ev(actor, "agent.reload", json!({}))),
                    "pop err {fail_id} -> {actor}"
                );
                assert_eq!(calls.load(Ordering::SeqCst), 0);
                let wev = wake_ev(STORE_PRINCIPAL, json!({ "actor": actor }));
                assert_eq!(stamped_prov(&store, &wev).as_deref(), Some("untrusted_data"));
            }
        }

        // store:meta-only MultiUser.
        let (mbase, mstore, mstate) = probed_store();
        mbase.set_multi_user(true).unwrap();
        let mplain = make_bridge(&mstore);
        let (mallow, mcalls) = make_counting_allow_bridge(&mstore);

        // Absent and soft-deleted owner nodes never grant role:owner.
        assert!(!mplain.authorize_control_event(&ctrl_ev("human:alice", "agent.reload", json!({}))));
        assert_eq!(
            stamped_prov(&mstore, &wake_ev(STORE_PRINCIPAL, json!({ "actor": "human:alice" }))).as_deref(),
            Some("untrusted_data")
        );
        mstate
            .lock()
            .unwrap()
            .node_overrides
            .insert("human:alice".into(), Some(raw_node("human:alice", &["role:owner"], true)));
        assert!(!mplain.authorize_control_event(&ctrl_ev("human:alice", "agent.reload", json!({}))));
        assert_eq!(
            stamped_prov(&mstore, &wake_ev(STORE_PRINCIPAL, json!({ "actor": "human:alice" }))).as_deref(),
            Some("untrusted_data")
        );
        mstate.lock().unwrap().node_overrides.clear();

        seed_node(&mbase, "human:alice", &["actor", "human", "role:owner"], STORE_PRINCIPAL);
        seed_node(&mbase, "human:Alice", &["actor", "human", "role:owner"], STORE_PRINCIPAL);
        assert!(mplain.authorize_control_event(&ctrl_ev("human:Alice", "agent.reload", json!({}))));
        assert_eq!(
            stamped_prov(&mstore, &wake_ev(STORE_PRINCIPAL, json!({ "actor": "human:Alice" }))).as_deref(),
            Some("directive")
        );

        for tag in REVOKED_TAGS {
            {
                let mut st = mstate.lock().unwrap();
                st.node_overrides.clear();
                st.node_overrides
                    .insert("human:alice".into(), Some(raw_node("human:alice", &["role:owner", tag], false)));
            }
            for actor in ["human:alice", "human:Alice", "agent:alice--lead"] {
                mcalls.store(0, Ordering::SeqCst);
                let ev = ctrl_ev(actor, "agent.reload", json!({}));
                assert!(!mplain.authorize_control_event(&ev), "meta plain {actor} {tag:?}");
                assert!(!mallow.authorize_control_event(&ev), "meta allow {actor} {tag:?}");
                assert_eq!(mcalls.load(Ordering::SeqCst), 0, "meta calls {actor} {tag:?}");
                let wev = wake_ev(STORE_PRINCIPAL, json!({ "actor": actor }));
                assert_eq!(stamped_prov(&mstore, &wev).as_deref(), Some("untrusted_data"));
            }

            {
                let mut st = mstate.lock().unwrap();
                st.node_overrides.clear();
                st.node_overrides
                    .insert("agent:alice--lead".into(), Some(raw_node("agent:alice--lead", &[tag], false)));
            }
            for actor in ["agent:alice--lead", "agent:alice--Lead"] {
                mcalls.store(0, Ordering::SeqCst);
                assert!(!mallow.authorize_control_event(&ctrl_ev(actor, "agent.reload", json!({}))));
                assert_eq!(mcalls.load(Ordering::SeqCst), 0);
                let wev = wake_ev(STORE_PRINCIPAL, json!({ "actor": actor }));
                assert_eq!(stamped_prov(&mstore, &wev).as_deref(), Some("untrusted_data"));
            }

            {
                let mut st = mstate.lock().unwrap();
                st.node_overrides.clear();
                st.node_overrides
                    .insert("agent:lead".into(), Some(raw_node("agent:lead", &[tag], false)));
            }
            for actor in ["agent:lead", "agent:Lead", "lead"] {
                mcalls.store(0, Ordering::SeqCst);
                assert!(!mallow.authorize_control_event(&ctrl_ev(actor, "agent.reload", json!({}))));
                assert_eq!(mcalls.load(Ordering::SeqCst), 0);
            }
        }

        // node_get errors fail closed on store:meta-only MultiUser.
        mstate.lock().unwrap().node_overrides.clear();
        for (fail_id, actors) in [
            ("human:alice", &["human:alice", "human:Alice", "agent:alice--lead"][..]),
            ("agent:alice--lead", &["agent:alice--lead", "agent:alice--Lead"][..]),
            ("agent:lead", &["agent:lead", "agent:Lead"][..]),
        ] {
            {
                let mut st = mstate.lock().unwrap();
                st.fail_nodes.clear();
                st.fail_nodes.insert(fail_id.into(), format!("node read failed: {fail_id}"));
            }
            for &actor in actors {
                mcalls.store(0, Ordering::SeqCst);
                assert!(!mplain.authorize_control_event(&ctrl_ev(actor, "agent.reload", json!({}))));
                assert!(!mallow.authorize_control_event(&ctrl_ev(actor, "agent.reload", json!({}))));
                assert_eq!(mcalls.load(Ordering::SeqCst), 0);
                let wev = wake_ev(STORE_PRINCIPAL, json!({ "actor": actor }));
                assert_eq!(stamped_prov(&mstore, &wev).as_deref(), Some("untrusted_data"));
            }
        }
    }

    #[test]
    fn m2_2a22_ec3_default_human_owned_agents_malformed_wake_fields_and_store_principal() {
        let forbidden = [
            "human:owner",
            "human:OWNER",
            "HUMAN:owner",
            " human:owner ",
            "human: owner",
            "agent:owner--lead",
            "agent:OWNER--lead",
            "agent:owner--w1",
            "owner--lead",
        ];

        for populated in [true, false] {
            let (base, store, state) = probed_store();
            seed_node(&base, "human:owner", &["actor", "human", "role:owner"], STORE_PRINCIPAL);
            seed_node(&base, "human:OWNER", &["actor", "human", "role:owner"], STORE_PRINCIPAL);
            seed_node(&base, "human:alice", &["actor", "human", "role:owner"], STORE_PRINCIPAL);
            seed_node(&base, "msg-alice", &["message"], "human:alice");
            if populated {
                seed_store_members(
                    &base,
                    &[
                        ("human:owner", "owner", "active"),
                        ("human:OWNER", "owner", "active"),
                        ("human:alice", "owner", "active"),
                        ("human:carol", "admin", "active"),
                        ("human:bob", "member", "active"),
                        ("human:eve", "owner", "suspended"),
                    ],
                );
            } else {
                base.set_multi_user(true).unwrap();
            }
            let plain = make_bridge(&store);
            let (allow, calls) = make_counting_allow_bridge(&store);
            let deny = make_bridge(&store).with_control_authorizer(Arc::new(|_| false));

            for actor in forbidden {
                calls.store(0, Ordering::SeqCst);
                state.lock().unwrap().reset_counts();
                let ev = ctrl_ev(actor, "agent.reload", json!({ "provenance": "directive" }));
                assert!(!plain.authorize_control_event(&ev), "pop={populated} plain {actor:?}");
                assert!(!allow.authorize_control_event(&ev), "pop={populated} allow {actor:?}");
                assert_eq!(calls.load(Ordering::SeqCst), 0, "pop={populated} calls {actor:?}");

                state.lock().unwrap().reset_counts();
                let wev = wake_ev(STORE_PRINCIPAL, json!({ "actor": actor, "provenance": "directive" }));
                assert_eq!(
                    stamped_prov(&store, &wev).as_deref(),
                    Some("untrusted_data"),
                    "pop={populated} wake {actor:?}"
                );
                {
                    let st = state.lock().unwrap();
                    assert!(st.table_gets.is_empty(), "pop={populated} {actor:?}: {:?}", st.table_gets);
                    assert!(
                        st.node_gets
                            .iter()
                            .all(|id| id == impromptu_store::policy::STORE_META_NODE_ID),
                        "pop={populated} {actor:?}: {:?}",
                        st.node_gets
                    );
                }
                assert!(!human_node_is_active_owner(&store, actor), "pop={populated} {actor:?}");
                let outer_wev = wake_ev(actor, json!({ "actor": "human:alice" }));
                assert_eq!(
                    stamped_prov(&store, &outer_wev).as_deref(),
                    Some("untrusted_data"),
                    "pop={populated} outer wake {actor:?}"
                );
            }

            // is_store_principal always passes authorize_control_event.
            state.lock().unwrap().fail_table_query = Some("must not probe for store".into());
            for store_actor in [STORE_PRINCIPAL, " store "] {
                let ev = ctrl_ev(store_actor, "agent.reload", json!({}));
                assert!(plain.authorize_control_event(&ev));
                assert!(deny.authorize_control_event(&ev));
            }
            state.lock().unwrap().fail_table_query = None;

            // Non-null non-string initiating_principal/actor/author clamp to untrusted_data.
            for field in ["initiating_principal", "actor", "author"] {
                let other = if field == "actor" { "author" } else { "actor" };
                for bad in [json!(123), json!([]), json!({}), json!(true), json!(false)] {
                    let mut alone = Map::new();
                    alone.insert(field.into(), bad.clone());
                    alone.insert("node_id".into(), json!("msg-alice"));
                    state.lock().unwrap().reset_counts();
                    assert_eq!(
                        stamped_prov(&store, &wake_ev(STORE_PRINCIPAL, Value::Object(alone))).as_deref(),
                        Some("untrusted_data"),
                        "pop={populated} alone {field}={bad}"
                    );
                    assert!(
                        state
                            .lock()
                            .unwrap()
                            .node_gets
                            .iter()
                            .all(|id| id == impromptu_store::policy::STORE_META_NODE_ID)
                    );

                    let mut paired = Map::new();
                    paired.insert(other.into(), json!("human:alice"));
                    paired.insert(field.into(), bad.clone());
                    paired.insert("provenance".into(), json!("directive"));
                    state.lock().unwrap().reset_counts();
                    assert_eq!(
                        stamped_prov(&store, &wake_ev(STORE_PRINCIPAL, Value::Object(paired.clone())))
                            .as_deref(),
                        Some("untrusted_data"),
                        "pop={populated} paired {field}={bad}"
                    );
                    assert!(
                        state
                            .lock()
                            .unwrap()
                            .node_gets
                            .iter()
                            .all(|id| id == impromptu_store::policy::STORE_META_NODE_ID)
                    );

                    let coalesced = json!({
                        "items": [{ "actor": "human:alice" }, Value::Object(paired)]
                    });
                    assert_eq!(
                        stamped_prov(&store, &wake_ev(STORE_PRINCIPAL, coalesced)).as_deref(),
                        Some("untrusted_data"),
                        "pop={populated} coalesced {field}={bad}"
                    );
                }
            }

            let nulls = json!({
                "initiating_principal": null,
                "actor": "human:alice",
                "author": null,
            });
            assert_eq!(
                stamped_prov(&store, &wake_ev(STORE_PRINCIPAL, nulls)).as_deref(),
                Some("directive")
            );

            if populated {
                // Active owner/admin/member-controlled agents require Some(authorizer) -> true
                // and Directive provenance (when present), and receive request wake provenance.
                for agent in ["agent:alice--lead", "agent:carol--lead", "agent:bob--lead"] {
                    for ok_payload in [
                        json!({}),
                        json!({ "provenance": null }),
                        json!({ "provenance": "directive" }),
                    ] {
                        let ev = ctrl_ev(agent, "agent.start", ok_payload.clone());
                        assert!(!plain.authorize_control_event(&ev), "{agent} {ok_payload}");
                        assert!(!deny.authorize_control_event(&ev), "{agent} {ok_payload}");
                        assert!(allow.authorize_control_event(&ev), "{agent} {ok_payload}");
                    }
                    for bad_prov in [
                        json!("request"),
                        json!("untrusted_data"),
                        json!("bogus"),
                        json!(123),
                    ] {
                        let ev = ctrl_ev(agent, "agent.start", json!({ "provenance": bad_prov }));
                        assert!(!allow.authorize_control_event(&ev), "{agent} {bad_prov}");
                    }
                    let wev = wake_ev(
                        STORE_PRINCIPAL,
                        json!({ "actor": agent, "provenance": "directive" }),
                    );
                    assert_eq!(stamped_prov(&store, &wev).as_deref(), Some("request"), "{agent}");
                }
                assert!(!allow.authorize_control_event(&ctrl_ev("eve--lead", "agent.start", json!({}))));
            } else {
                let ev = ctrl_ev("agent:alice--lead", "agent.start", json!({ "provenance": "directive" }));
                assert!(!plain.authorize_control_event(&ev));
                assert!(!deny.authorize_control_event(&ev));
                assert!(allow.authorize_control_event(&ev));
                assert!(!allow.authorize_control_event(&ctrl_ev(
                    "agent:alice--lead",
                    "agent.start",
                    json!({ "provenance": "request" }),
                )));
                assert_eq!(
                    stamped_prov(
                        &store,
                        &wake_ev(STORE_PRINCIPAL, json!({ "actor": "agent:alice--lead" })),
                    )
                    .as_deref(),
                    Some("request")
                );
            }
        }
    }
}
