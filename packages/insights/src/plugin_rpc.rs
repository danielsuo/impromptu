//! OOP `impromptu-insights` plugin server (`core::plugin::PluginBuilder`) hosting the `lightbulb`
//! and `skill_prune_audit` policy groups and `insights/*` diagnostic/telemetry RPCs.

use crate::friction::{
    diagnose_friction_from_entries, distill_dream_from_entries, DreamDistillInput,
    DreamDistillReport, FrictionDiagnosisInput, FrictionDiagnosisReport,
    DEFAULT_DREAM_DISTILL_LIMIT, DEFAULT_FRICTION_EVENT_LIMIT, MAX_FRICTION_EVENT_LIMIT,
    METHOD_INSIGHTS_DIAGNOSE_FRICTION, METHOD_INSIGHTS_DISTILL_DREAM,
};
#[cfg(feature = "store")]
use crate::lightbulb::{
    open_existing_primary_store, resolve_lightbulb_store_from_trusted, resolve_primary_store_write,
    PrimaryStoreWrite,
};
use crate::lightbulb::{
    Lightbulb, LightbulbSignals, EVENT_TURN_ERROR, LIGHTBULB_EVENTS, LIGHTBULB_NAME,
    STATE_LIGHTBULB_SIGNALS,
};
use crate::skill_telemetry::{
    build_skill_prune_audit, collect_skill_telemetry_from_entries, load_input_tapes,
    SkillPruneAudit, SkillPruneAuditInput, SkillPruneAuditReport, SkillPruneAuditState,
    SkillTelemetryInput, SkillTelemetryReport, DEFAULT_TELEMETRY_TRACE_LIMIT,
    EVENT_TRACE_MODEL_GENERATION_CHANGED, EVENT_TRACE_SKILL_PRUNE_AUDIT_REQUEST,
    EVENT_TRACE_SPARE_QUOTA_DISPATCH, MAX_TELEMETRY_TRACE_LIMIT, METHOD_INSIGHTS_SKILL_PRUNE_AUDIT,
    METHOD_INSIGHTS_SKILL_TELEMETRY, SKILL_PRUNE_AUDIT_EVENTS, SKILL_PRUNE_AUDIT_NAME,
    STATE_SKILL_PRUNE_AUDIT,
};
use crate::local_io::{env_or_process, state_dir};
use crate::tape_io::{
    infer_partition_root, non_empty, read_tape_log, traces_db_path_for_store, InsightsPartition,
    TapeRpcTraceClient,
};
use impromptu_core::plugin::{
    CallbackDecl, CallbackDelivery, CallbackMode, ConfigReloadParams, ConfigReloadResult, EmitMsg,
    EventHandleResult, EventParams, GroupConfigEntry, HelloParams, OnTimeout, PluginBuilder,
    StateView, CORE_PLUGIN_RPC_VERSION,
};
use impromptu_core::rpc::{MethodSpec, RpcError, RpcErrorCode};
use impromptu_core::state::epoch_now_ms;
#[cfg(feature = "store")]
use impromptu_core::tool::TrustedConfig;
#[cfg(feature = "store")]
use impromptu_store::Store;
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Mutex as AsyncMutex;

pub const INSIGHTS_PACKAGE_TOML: &str = include_str!("../package.toml");
pub const INSIGHTS_PLUGIN_TOML: &str = include_str!("../agent/insights/plugin.toml");
pub const PLUGIN_NAME: &str = "insights";
pub const PLUGIN_VERSION: &str = "0.1.0";
pub const RPC_VERSION: u32 = CORE_PLUGIN_RPC_VERSION;

pub const EVENT_APP_START: &str = "app.start";
pub const EVENT_TOOL_DONE: &str = "tool.done";
pub const EVENT_TURN_DONE: &str = "turn.done";
pub const EVENT_APP_SHUTDOWN: &str = "app.shutdown";

pub const INSIGHTS_CONSUMED_EVENTS: &[&str] = &[
    EVENT_APP_START,
    EVENT_TOOL_DONE,
    EVENT_TURN_DONE,
    EVENT_TURN_ERROR,
    EVENT_APP_SHUTDOWN,
    EVENT_TRACE_SPARE_QUOTA_DISPATCH,
    EVENT_TRACE_MODEL_GENERATION_CHANGED,
    EVENT_TRACE_SKILL_PRUNE_AUDIT_REQUEST,
];

const INSIGHTS_CALLBACK_PRIORITY: i32 = 2_147_483_645;
const MAX_ACTIVE_PARTITIONS: usize = 64;
const MAX_TRACKED_TURNS: usize = 256;

fn callback_decl(pattern: &str, mode: CallbackMode, state: StateView) -> CallbackDecl {
    CallbackDecl {
        pattern: pattern.into(),
        mode,
        command: None,
        priority: INSIGHTS_CALLBACK_PRIORITY,
        timeout_ms: None,
        on_timeout: OnTimeout::default(),
        include_state: state != StateView::None,
        state,
        non_lossy: true,
        delivery: CallbackDelivery::Reliable,
    }
}

pub(crate) fn insights_callback_decls() -> Vec<CallbackDecl> {
    vec![
        callback_decl(EVENT_APP_START, CallbackMode::Blocking, StateView::Own),
        callback_decl(EVENT_TOOL_DONE, CallbackMode::Async, StateView::None),
        callback_decl(EVENT_TURN_DONE, CallbackMode::Blocking, StateView::Delta),
        callback_decl(EVENT_TURN_ERROR, CallbackMode::Blocking, StateView::None),
        callback_decl(EVENT_APP_SHUTDOWN, CallbackMode::Blocking, StateView::None),
        callback_decl(EVENT_TRACE_SPARE_QUOTA_DISPATCH, CallbackMode::Async, StateView::Delta),
        callback_decl(EVENT_TRACE_MODEL_GENERATION_CHANGED, CallbackMode::Async, StateView::Delta),
        callback_decl(EVENT_TRACE_SKILL_PRUNE_AUDIT_REQUEST, CallbackMode::Async, StateView::Delta),
    ]
}

/// Returns the collected [`MethodSpec`] catalog exposed by `impromptu-insights` over `core::rpc`.
pub fn insights_plugin_methods() -> Vec<MethodSpec> {
    let runtime: Arc<AsyncMutex<Option<InsightsPluginRuntime>>> = Arc::default();
    build_insights_plugin(runtime, InsightsEnvConfig::default())
        .method_specs()
        .expect("insights_plugin_methods")
}

/// Returns the host-bound [`MethodSpec`] catalog invoked by `impromptu-insights` (none).
pub fn insights_host_methods() -> Vec<MethodSpec> {
    Vec::new()
}

/// Returns domain `insights/*` [`MethodSpec`] contracts exposed by `impromptu-insights`
/// (excluding generic `plugin/*`, `event/*`, and `config/*` lifecycle RPCs).
pub fn insights_contract_methods() -> Vec<MethodSpec> {
    vec![
        MethodSpec::rpc::<FrictionDiagnosisInput, FrictionDiagnosisReport>(
            METHOD_INSIGHTS_DIAGNOSE_FRICTION,
        ),
        MethodSpec::rpc::<DreamDistillInput, DreamDistillReport>(METHOD_INSIGHTS_DISTILL_DREAM),
        MethodSpec::rpc::<SkillTelemetryInput, SkillTelemetryReport>(
            METHOD_INSIGHTS_SKILL_TELEMETRY,
        ),
        MethodSpec::rpc::<SkillPruneAuditInput, SkillPruneAuditReport>(
            METHOD_INSIGHTS_SKILL_PRUNE_AUDIT,
        ),
    ]
}

/// Returns the deduplicated [`MethodSpec`] contract catalog for `impromptu-insights`.
pub fn methods() -> Vec<MethodSpec> {
    insights_plugin_methods()
}

pub(crate) fn parse_lightbulb_group(
    groups: &BTreeMap<String, GroupConfigEntry>,
) -> Result<Lightbulb, String> {
    match groups.get(LIGHTBULB_NAME) {
        Some(g) => {
            let mut lb = Lightbulb::from_config_value(&g.config)?;
            if !g.enabled {
                lb.enabled = false;
            }
            Ok(lb)
        }
        None => Ok(Lightbulb::default()),
    }
}

pub(crate) fn parse_skill_prune_audit_group(
    groups: &BTreeMap<String, GroupConfigEntry>,
) -> Result<SkillPruneAudit, String> {
    match groups.get(SKILL_PRUNE_AUDIT_NAME) {
        Some(g) => {
            let mut spa = SkillPruneAudit::from_config_value(&g.config)?;
            if !g.enabled {
                spa.enabled = false;
            }
            Ok(spa)
        }
        None => Ok(SkillPruneAudit::default()),
    }
}

#[derive(Debug, Clone, Default)]
pub struct InsightsEnvConfig {
    pub tape_path: Option<PathBuf>,
    pub store_path: Option<PathBuf>,
    pub principal: Option<String>,
    pub state_dir: Option<PathBuf>,
    pub cfg_path: Option<PathBuf>,
}

impl InsightsEnvConfig {
    pub fn from_env() -> Self {
        Self::from_env_map(&BTreeMap::new())
    }

    pub fn from_env_map(env: &BTreeMap<String, String>) -> Self {
        let env_str = |k: &str| env_or_process(env, k).and_then(|v| non_empty(&v).map(str::to_owned));
        let env_path = |k: &str| env_str(k).map(PathBuf::from);
        let tape_path = env_path("IMP_TAPE_PATH");
        let state_dir = env_path("IMP_STATE_DIR").or_else(|| tape_path.is_none().then(state_dir));
        Self {
            tape_path,
            store_path: env_path("IMP_STORE_PATH"),
            principal: env_str("IMP_PRINCIPAL"),
            state_dir,
            cfg_path: env_path("IMP_CONFIG_PATH"),
        }
    }

    pub fn apply_hello_checked(&mut self, hello: &HelloParams) -> Result<(), String> {
        if !hello.config.is_null() {
            let obj = hello
                .config
                .as_object()
                .ok_or_else(|| "invalid insights config: expected object".to_string())?;
            if !obj.is_empty() {
                if let Some(first) = obj.keys().next() {
                    return Err(format!("invalid insights config: unknown field `{first}`"));
                }
            }
        }
        if let Some(d) = &hello.host.state_dir {
            self.state_dir = Some(d.clone());
        }
        if let Some(p) = &hello.host.config_path {
            self.cfg_path = Some(p.clone());
        }
        if let Some(sp) = hello.host.store_target.as_deref().and_then(non_empty) {
            self.store_path = Some(PathBuf::from(sp));
        }
        if let Some(pr) = hello.host.principal.as_deref().and_then(non_empty) {
            self.principal = Some(pr.to_string());
        }
        Ok(())
    }
}

fn extract_plugin_state_map(
    cache: &mut BTreeMap<String, Value>,
    raw_state: Option<Value>,
    replace_on_reset: bool,
) -> Result<(), RpcError> {
    let Some(val) = raw_state else {
        return Ok(());
    };
    if val.is_null() {
        return Ok(());
    }
    let obj = val.as_object().ok_or_else(|| {
        RpcError::new(RpcErrorCode::InvalidParams, "invalid event state: expected object")
    })?;
    let reset = obj
        .get("__delta")
        .and_then(|d| d.get("reset"))
        .and_then(Value::as_bool)
        .unwrap_or(!obj.contains_key("__delta"));
    if replace_on_reset && reset {
        cache.clear();
    }
    if let Some(ps) = obj.get("plugin_state") {
        if ps.is_null() {
            return Ok(());
        }
        let ps_obj = ps.as_object().ok_or_else(|| {
            RpcError::new(RpcErrorCode::InvalidParams, "invalid plugin_state: expected object")
        })?;
        for (k, v) in ps_obj {
            if v.is_null() {
                cache.remove(k);
            } else {
                cache.insert(k.clone(), v.clone());
            }
        }
    }
    Ok(())
}

fn merge_lightbulb_signals(dst: &mut LightbulbSignals, plugin_state: &BTreeMap<String, Value>) {
    if let Some(sv) = plugin_state.get(STATE_LIGHTBULB_SIGNALS) {
        if let Ok(parsed) = LightbulbSignals::deserialize(sv) {
            if parsed.turns_observed > dst.turns_observed
                || (dst.buckets.is_empty() && !parsed.buckets.is_empty())
            {
                *dst = parsed;
            } else {
                for k in parsed.proposed_keys {
                    dst.proposed_keys.insert(k);
                }
            }
        }
    }
}

#[derive(Clone)]
enum TurnBinding {
    Primary,
    Partition(InsightsPartition),
    Invalid,
}

enum TurnRoute {
    Primary,
    Partition(InsightsPartition),
    SkipInvalid,
}

#[derive(Default)]
struct PartitionSlot {
    plugin_state: BTreeMap<String, Value>,
    signals: LightbulbSignals,
}

#[derive(Default)]
struct PartitionTracker {
    turns: BTreeMap<u64, TurnBinding>,
    turn_order: VecDeque<u64>,
    slots: BTreeMap<InsightsPartition, PartitionSlot>,
    slot_order: VecDeque<InsightsPartition>,
}

impl PartitionTracker {
    fn reset_turns(&mut self) {
        self.turns.clear();
        self.turn_order.clear();
    }

    fn bind_turn(&mut self, turn: u64, b: TurnBinding) {
        if turn == 0 {
            return;
        }
        self.turn_order.retain(|&t| t != turn);
        self.turn_order.push_back(turn);
        self.turns.insert(turn, b);
        while self.turns.len() > MAX_TRACKED_TURNS {
            if let Some(old) = self.turn_order.pop_front() {
                self.turns.remove(&old);
            }
        }
    }

    fn route(
        &mut self,
        kind: &str,
        turn: u64,
        trusted: &BTreeMap<String, Value>,
    ) -> Result<TurnRoute, String> {
        if matches!(kind, EVENT_APP_START | EVENT_APP_SHUTDOWN) {
            return Ok(TurnRoute::Primary);
        }
        let has_ts = trusted.get("turn_store").is_some_and(|v| !v.is_null());
        if has_ts {
            return match InsightsPartition::from_trusted_non_default(trusted) {
                Ok(Some(p)) => {
                    self.bind_turn(turn, TurnBinding::Partition(p.clone()));
                    Ok(TurnRoute::Partition(p))
                }
                Ok(None) => {
                    self.bind_turn(turn, TurnBinding::Primary);
                    Ok(TurnRoute::Primary)
                }
                Err(e) => {
                    self.bind_turn(turn, TurnBinding::Invalid);
                    if matches!(kind, EVENT_TURN_DONE | EVENT_TURN_ERROR)
                        || kind.starts_with("trace.")
                    {
                        Ok(TurnRoute::SkipInvalid)
                    } else {
                        Err(e)
                    }
                }
            };
        }
        if turn > 0 {
            if let Some(b) = self.turns.get(&turn).cloned() {
                return Ok(match b {
                    TurnBinding::Primary => TurnRoute::Primary,
                    TurnBinding::Partition(p) => TurnRoute::Partition(p),
                    TurnBinding::Invalid => TurnRoute::SkipInvalid,
                });
            }
        }
        Ok(TurnRoute::Primary)
    }

    fn slot_mut(&mut self, part: &InsightsPartition) -> &mut PartitionSlot {
        self.slot_order.retain(|k| k != part);
        self.slot_order.push_back(part.clone());
        if !self.slots.contains_key(part) {
            while self.slots.len() >= MAX_ACTIVE_PARTITIONS {
                let Some(oldest) = self.slot_order.pop_front() else {
                    break;
                };
                if &oldest != part {
                    self.slots.remove(&oldest);
                }
            }
            self.slots.insert(part.clone(), PartitionSlot::default());
        }
        self.slots.get_mut(part).expect("inserted partition slot")
    }
}

pub struct InsightsPluginRuntime {
    pub(crate) lightbulb: Lightbulb,
    pub(crate) lightbulb_signals: LightbulbSignals,
    pub(crate) skill_prune_audit: SkillPruneAudit,
    pub(crate) skill_prune_audit_state: SkillPruneAuditState,
    pub(crate) pending_audit_emits: Vec<EmitMsg>,
    pub(crate) plugin_state: BTreeMap<String, Value>,
    pub(crate) store_path: Option<PathBuf>,
    pub(crate) tape_path: Option<PathBuf>,
    #[cfg(feature = "store")]
    pub(crate) cfg_path: Option<PathBuf>,
    pub(crate) partition_root: Option<PathBuf>,
    #[cfg(feature = "store")]
    pub(crate) attached_store: Option<Store>,
    pub(crate) agent_id: String,
    partitions: PartitionTracker,
}

impl InsightsPluginRuntime {
    pub fn from_config(cfg: InsightsEnvConfig, hello_agent_id: &str) -> Self {
        Self::from_config_with_groups(
            cfg,
            hello_agent_id,
            Lightbulb::default(),
            SkillPruneAudit::default(),
        )
    }

    pub fn from_config_with_groups(
        cfg: InsightsEnvConfig,
        hello_agent_id: &str,
        lightbulb: Lightbulb,
        skill_prune_audit: SkillPruneAudit,
    ) -> Self {
        let explicit_principal = cfg
            .principal
            .as_deref()
            .and_then(non_empty)
            .or_else(|| non_empty(hello_agent_id))
            .map(str::to_owned);
        let lightbulb = match explicit_principal.as_deref() {
            Some(p) => lightbulb.with_principal(p),
            None => lightbulb,
        };
        let skill_prune_audit = {
            let base = skill_prune_audit.with_store_path(cfg.store_path.clone());
            match explicit_principal.as_deref() {
                Some(p) => base.with_principal(p),
                None => base,
            }
        };
        let partition_root =
            infer_partition_root(cfg.state_dir.as_deref(), cfg.tape_path.as_deref()).or_else(
                || {
                    cfg.store_path
                        .as_deref()
                        .and_then(|sp| traces_db_path_for_store(sp).parent().map(Path::to_path_buf))
                },
            );
        Self {
            lightbulb,
            lightbulb_signals: LightbulbSignals::default(),
            skill_prune_audit,
            skill_prune_audit_state: SkillPruneAuditState::default(),
            pending_audit_emits: Vec::new(),
            plugin_state: BTreeMap::new(),
            store_path: cfg.store_path,
            tape_path: cfg.tape_path,
            #[cfg(feature = "store")]
            cfg_path: cfg.cfg_path,
            partition_root,
            #[cfg(feature = "store")]
            attached_store: None,
            agent_id: explicit_principal.unwrap_or_else(|| "agent".to_string()),
            partitions: PartitionTracker::default(),
        }
    }

    pub(crate) fn apply_group_reload(
        &mut self,
        groups: &BTreeMap<String, GroupConfigEntry>,
    ) -> Result<(), String> {
        let next_lb = if groups.contains_key(LIGHTBULB_NAME) {
            let prev_principal = self.lightbulb.principal.clone();
            let mut next = parse_lightbulb_group(groups)?;
            #[cfg(feature = "store")]
            {
                next = next.with_optional_store(self.attached_store.clone());
            }
            if let Some(p) = prev_principal {
                next = next.with_principal(p);
            }
            Some(next)
        } else {
            None
        };
        let next_audit = if groups.contains_key(SKILL_PRUNE_AUDIT_NAME) {
            let prev_principal = self.skill_prune_audit.principal.clone();
            let mut next =
                parse_skill_prune_audit_group(groups)?.with_store_path(self.store_path.clone());
            #[cfg(feature = "store")]
            {
                next = next.with_optional_store(self.attached_store.clone());
            }
            if let Some(p) = prev_principal {
                next = next.with_principal(p);
            }
            Some(next)
        } else {
            None
        };
        if let Some(next) = next_lb {
            self.lightbulb = next;
        }
        if let Some(next) = next_audit {
            self.skill_prune_audit = next;
        }
        Ok(())
    }

    #[cfg(feature = "store")]
    fn attach_primary_store(&mut self, store: Store) {
        self.attached_store = Some(store.clone());
        self.lightbulb = self.lightbulb.clone().with_store(store.clone());
        self.skill_prune_audit = self.skill_prune_audit.clone().with_store(store);
    }

    #[cfg(feature = "store")]
    async fn ensure_primary_store(&mut self) {
        if self.attached_store.is_some() {
            return;
        }
        let Some(sp) = self.store_path.clone() else {
            return;
        };
        let opened = tokio::task::spawn_blocking(move || open_existing_primary_store(&sp))
            .await
            .ok()
            .flatten();
        if let Some(store) = opened {
            self.attach_primary_store(store);
        }
    }

    async fn handle_partition_event(
        &mut self,
        part: &InsightsPartition,
        ev: EventParams,
        trusted: &BTreeMap<String, Value>,
        is_rpc: bool,
    ) -> Result<EventHandleResult, RpcError> {
        let EventParams { kind: kind_owned, turn, payload, state: raw_state, .. } = ev;
        let kind = kind_owned.as_str();
        #[cfg(not(feature = "store"))]
        let _ = (part, trusted);
        #[cfg(feature = "store")]
        let (cfg_path, pri_path) = (self.cfg_path.clone(), self.store_path.clone());
        let lb_base = self.lightbulb.clone();
        let agent_id_owned = self.agent_id.clone();
        let slot = self.partitions.slot_mut(part);
        extract_plugin_state_map(&mut slot.plugin_state, raw_state, true)?;
        if !(lb_base.enabled && LIGHTBULB_EVENTS.contains(&kind)) {
            return Ok(EventHandleResult::default());
        }
        merge_lightbulb_signals(&mut slot.signals, &slot.plugin_state);
        let force_stop = kind == EVENT_TURN_DONE
            && payload["status"] == "preempted"
            && payload["force_stop"].as_bool() == Some(true);
        if force_stop {
            return Ok(EventHandleResult::default());
        }
        let dry_run = payload.get("dry_run").and_then(Value::as_bool) == Some(true);
        #[cfg(feature = "store")]
        let mut policy = lb_base.clone().with_optional_store(None);
        #[cfg(not(feature = "store"))]
        let policy = lb_base.clone();
        #[cfg(feature = "store")]
        let mut resolved_principal: Option<String> = None;
        #[cfg(not(feature = "store"))]
        let resolved_principal: Option<String> = None;
        #[cfg(feature = "store")]
        {
            let has_candidates = !slot.signals.buckets.is_empty()
                || payload.get("status").and_then(Value::as_str) == Some("error");
            if kind == EVENT_TURN_DONE
                && !dry_run
                && has_candidates
                && trusted.get("turn_store").is_some_and(|v| !v.is_null())
            {
                if let Some((store, principal)) = resolve_lightbulb_store_from_trusted(
                    trusted.clone(),
                    cfg_path,
                    pri_path,
                    lb_base.principal.clone(),
                    part.trust_tier == TrustedConfig::TRUST_TIER_SHARED,
                )
                .await
                {
                    resolved_principal = Some(principal.clone());
                    policy = policy.with_store(store).with_principal(principal);
                }
            }
        }
        let agent_id = resolved_principal.as_deref().or_else(|| {
            (!agent_id_owned.is_empty() && agent_id_owned != "agent")
                .then_some(agent_id_owned.as_str())
        });
        let signals = std::mem::take(&mut slot.signals);
        let eval = policy.evaluate_event(kind, turn, &payload, signals, dry_run, agent_id).await;
        slot.signals = eval.signals;
        if !is_rpc {
            return Ok(EventHandleResult::default());
        }
        let mut state_patch = BTreeMap::new();
        if eval.signals_changed && matches!(kind, EVENT_TURN_DONE | EVENT_TURN_ERROR) {
            if let Ok(encoded) = serde_json::to_value(&slot.signals) {
                state_patch.insert(STATE_LIGHTBULB_SIGNALS.to_string(), Some(encoded));
            }
        }
        let emit = eval
            .emit
            .into_iter()
            .map(|ev| EmitMsg {
                kind: ev.kind,
                payload: ev.payload,
                parts: Vec::new(),
                priority: 0,
                targets: Vec::new(),
            })
            .collect();
        Ok(EventHandleResult { state_patch, emit, ..Default::default() })
    }

    pub async fn handle_event_trusted(
        &mut self,
        ev: EventParams,
        trusted: &BTreeMap<String, Value>,
        is_rpc: bool,
    ) -> Result<EventHandleResult, RpcError> {
        match self
            .partitions
            .route(&ev.kind, ev.turn, trusted)
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?
        {
            TurnRoute::SkipInvalid => return Ok(EventHandleResult::default()),
            TurnRoute::Partition(part) => {
                return self.handle_partition_event(&part, ev, trusted, is_rpc).await;
            }
            TurnRoute::Primary => {}
        }
        let EventParams { kind: kind_owned, turn, payload, state: raw_state, .. } = ev;
        let kind = kind_owned.as_str();
        if kind == EVENT_APP_START {
            self.partitions.reset_turns();
        }
        extract_plugin_state_map(&mut self.plugin_state, raw_state, false)?;

        let force_stop = kind == EVENT_TURN_DONE
            && payload["status"] == "preempted"
            && payload["force_stop"].as_bool() == Some(true);
        #[cfg(feature = "store")]
        if kind == EVENT_APP_SHUTDOWN || force_stop {
            if let Some(ref st) = self.attached_store {
                st.cancel_reconnect();
            }
        }
        #[cfg(feature = "store")]
        let allow_store_write = {
            let has_store_scope = trusted.get("turn_store").is_some_and(|v| !v.is_null())
                || trusted.get("stores").is_some_and(|v| !v.is_null());
            let may_write = (kind == EVENT_TURN_DONE || SKILL_PRUNE_AUDIT_EVENTS.contains(&kind))
                && payload.get("dry_run").and_then(Value::as_bool) != Some(true)
                && (self.lightbulb.enabled || self.skill_prune_audit.enabled);
            if has_store_scope && force_stop {
                false
            } else if has_store_scope && may_write {
                match resolve_primary_store_write(
                    trusted.clone(),
                    self.cfg_path.clone(),
                    self.store_path.clone(),
                    self.attached_store.clone(),
                    self.lightbulb.principal.clone(),
                )
                .await
                {
                    PrimaryStoreWrite::Deny => false,
                    PrimaryStoreWrite::AllowDefault => true,
                    PrimaryStoreWrite::AllowOpened(store) => {
                        self.attach_primary_store(*store);
                        true
                    }
                }
            } else {
                true
            }
        };
        #[cfg(not(feature = "store"))]
        let allow_store_write = true;

        let mut state_patch = BTreeMap::new();
        let mut emit = Vec::new();

        if self.lightbulb.enabled && LIGHTBULB_EVENTS.contains(&kind) && !force_stop {
            merge_lightbulb_signals(&mut self.lightbulb_signals, &self.plugin_state);
            let dry_run = payload.get("dry_run").and_then(Value::as_bool) == Some(true);
            #[cfg(feature = "store")]
            if kind == EVENT_TURN_DONE && !dry_run && allow_store_write {
                self.ensure_primary_store().await;
            }
            let agent_id = (!self.agent_id.is_empty() && self.agent_id != "agent")
                .then_some(self.agent_id.as_str());
            let signals = std::mem::take(&mut self.lightbulb_signals);
            #[cfg(feature = "store")]
            let eval = if allow_store_write {
                self.lightbulb
                    .evaluate_event(kind, turn, &payload, signals, dry_run, agent_id)
                    .await
            } else {
                self.lightbulb
                    .clone()
                    .with_optional_store(None)
                    .evaluate_event(kind, turn, &payload, signals, dry_run, agent_id)
                    .await
            };
            #[cfg(not(feature = "store"))]
            let eval = self
                .lightbulb
                .evaluate_event(kind, turn, &payload, signals, dry_run, agent_id)
                .await;
            self.lightbulb_signals = eval.signals;
            if eval.signals_changed && is_rpc && matches!(kind, EVENT_TURN_DONE | EVENT_TURN_ERROR)
            {
                if let Ok(encoded) = serde_json::to_value(&self.lightbulb_signals) {
                    state_patch.insert(STATE_LIGHTBULB_SIGNALS.to_string(), Some(encoded));
                }
            }
            for ev in eval.emit {
                emit.push(EmitMsg {
                    kind: ev.kind,
                    payload: ev.payload,
                    parts: Vec::new(),
                    priority: 0,
                    targets: Vec::new(),
                });
            }
        }

        if allow_store_write {
            if is_rpc && !self.pending_audit_emits.is_empty() {
                emit.append(&mut self.pending_audit_emits);
            }
            if self.skill_prune_audit.enabled && SKILL_PRUNE_AUDIT_EVENTS.contains(&kind) {
                if let Some(sv) = self.plugin_state.get(STATE_SKILL_PRUNE_AUDIT) {
                    if let Ok(parsed) = serde_json::from_value::<SkillPruneAuditState>(sv.clone()) {
                        if parsed.audits_run > self.skill_prune_audit_state.audits_run
                            || parsed.last_audit_ms > self.skill_prune_audit_state.last_audit_ms
                        {
                            self.skill_prune_audit_state = parsed;
                        }
                    }
                }
                let dry_run = payload.get("dry_run").and_then(Value::as_bool) == Some(true);
                #[cfg(feature = "store")]
                if self.skill_prune_audit.enqueue_backlog_task
                    && !dry_run
                    && (self.skill_prune_audit.has_configured_roots() || kind != EVENT_TURN_DONE)
                {
                    self.ensure_primary_store().await;
                }
                let now_ms = payload
                    .get("now_ms")
                    .and_then(Value::as_i64)
                    .unwrap_or_else(epoch_now_ms);
                let eval = self
                    .skill_prune_audit
                    .evaluate_event(
                        kind,
                        &payload,
                        self.skill_prune_audit_state.clone(),
                        dry_run,
                        now_ms,
                    )
                    .await;
                self.skill_prune_audit_state = eval.state;
                if eval.state_changed && is_rpc {
                    if let Ok(encoded) = serde_json::to_value(&self.skill_prune_audit_state) {
                        state_patch.insert(STATE_SKILL_PRUNE_AUDIT.to_string(), Some(encoded));
                    }
                }
                for ev in eval.emit {
                    let msg = EmitMsg {
                        kind: ev.kind,
                        payload: ev.payload,
                        parts: Vec::new(),
                        priority: 0,
                        targets: Vec::new(),
                    };
                    if is_rpc {
                        emit.push(msg);
                    } else if self.pending_audit_emits.len() < 8 {
                        self.pending_audit_emits.push(msg);
                    }
                }
            }
        }

        if !is_rpc {
            return Ok(EventHandleResult::default());
        }
        Ok(EventHandleResult { state_patch, emit, ..Default::default() })
    }
}

async fn resolve_trace_client_and_tape(
    rt: &Arc<AsyncMutex<Option<InsightsPluginRuntime>>>,
    cfg: &InsightsEnvConfig,
    explicit_store: Option<&str>,
    explicit_tape: Option<&PathBuf>,
    part: Option<&InsightsPartition>,
) -> Result<(Option<TapeRpcTraceClient>, Option<PathBuf>), RpcError> {
    let (rt_store, rt_tape, rt_root) = {
        let g = rt.lock().await;
        match g.as_ref() {
            Some(r) => (r.store_path.clone(), r.tape_path.clone(), r.partition_root.clone()),
            None => (
                cfg.store_path.clone(),
                cfg.tape_path.clone(),
                infer_partition_root(cfg.state_dir.as_deref(), cfg.tape_path.as_deref()).or_else(
                    || {
                        cfg.store_path.as_deref().and_then(|sp| {
                            traces_db_path_for_store(sp).parent().map(Path::to_path_buf)
                        })
                    },
                ),
            ),
        }
    };
    if let Some(pt) = part {
        if explicit_store.is_some() || explicit_tape.is_some() {
            return Err(RpcError::new(
                RpcErrorCode::InvalidParams,
                "permission denied: store_alias cannot be combined with store_path or tape_path",
            ));
        }
        let Some(root) = rt_root else {
            return Ok((None, None));
        };
        let db_path = pt
            .traces_db_path(&root)
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
        let tp = pt
            .tape_path(&root)
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
        return Ok((TapeRpcTraceClient::for_traces_db(db_path), Some(tp)));
    }
    let client = if let Some(sp) = explicit_store {
        TapeRpcTraceClient::open_if_exists(sp)
    } else if explicit_tape.is_some() {
        None
    } else {
        rt_store
            .as_deref()
            .and_then(|p| TapeRpcTraceClient::open_if_exists(&p.to_string_lossy()))
    };
    let active_tape = if explicit_tape.is_none() && client.is_none() { rt_tape } else { None };
    Ok((client, active_tape))
}

async fn handle_diagnose_friction_rpc(
    rt: &Arc<AsyncMutex<Option<InsightsPluginRuntime>>>,
    cfg: &InsightsEnvConfig,
    p: FrictionDiagnosisInput,
) -> Result<FrictionDiagnosisReport, RpcError> {
    let part = InsightsPartition::from_optional_fields(
        p.store_alias.as_deref(),
        p.trust_tier.as_deref(),
        p.acl_hash.as_deref(),
    )
    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
    let explicit_store = p.store_path.as_deref().and_then(non_empty);
    let explicit_tape = p.tape_path.as_deref().and_then(non_empty).map(PathBuf::from);
    let (client, active_tape) =
        resolve_trace_client_and_tape(rt, cfg, explicit_store, explicit_tape.as_ref(), part.as_ref())
            .await?;
    let limit = if p.limit == 0 {
        DEFAULT_FRICTION_EVENT_LIMIT
    } else {
        p.limit.clamp(1, MAX_FRICTION_EVENT_LIMIT)
    };
    let agent = p.agent_id.as_deref().and_then(non_empty);
    let has_client = client.is_some();
    let (entries, skill_summary) = match client {
        Some(c) => c
            .fetch_friction_snapshot(p.after_seq, agent, limit)
            .await
            .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?,
        None => (Vec::new(), Vec::new()),
    };
    tokio::task::spawn_blocking(move || {
        let tape_log = if let Some(tp) = explicit_tape {
            Some(read_tape_log(&tp)?)
        } else if !has_client {
            active_tape.filter(|tp| tp.is_file()).map(|tp| read_tape_log(&tp)).transpose()?
        } else {
            None
        };
        diagnose_friction_from_entries(&entries, &skill_summary, tape_log.as_ref(), &p)
    })
    .await
    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?
    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))
}

async fn handle_distill_dream_rpc(
    rt: &Arc<AsyncMutex<Option<InsightsPluginRuntime>>>,
    cfg: &InsightsEnvConfig,
    p: DreamDistillInput,
) -> Result<DreamDistillReport, RpcError> {
    let part = InsightsPartition::from_optional_fields(
        p.store_alias.as_deref(),
        p.trust_tier.as_deref(),
        p.acl_hash.as_deref(),
    )
    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
    let explicit_store = p.store_path.as_deref().and_then(non_empty);
    let explicit_tape = p.tape_path.as_deref().and_then(non_empty).map(PathBuf::from);
    let (client, active_tape) =
        resolve_trace_client_and_tape(rt, cfg, explicit_store, explicit_tape.as_ref(), part.as_ref())
            .await?;
    let limit = if p.limit == 0 {
        DEFAULT_DREAM_DISTILL_LIMIT
    } else {
        p.limit.clamp(1, MAX_FRICTION_EVENT_LIMIT)
    };
    let agent = p.agent_id.as_deref().and_then(non_empty);
    let snapshot = match client {
        Some(c) => Some(
            c.fetch_dream_snapshot(p.after_seq.max(0), agent, limit)
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?,
        ),
        None => None,
    };
    tokio::task::spawn_blocking(move || {
        let tape_log = if let Some(tp) = explicit_tape {
            Some(read_tape_log(&tp)?)
        } else if snapshot.is_none() {
            active_tape.filter(|tp| tp.is_file()).map(|tp| read_tape_log(&tp)).transpose()?
        } else {
            None
        };
        distill_dream_from_entries(snapshot, tape_log.as_ref(), &p)
    })
    .await
    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?
    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))
}

async fn handle_skill_telemetry_rpc(
    rt: &Arc<AsyncMutex<Option<InsightsPluginRuntime>>>,
    cfg: &InsightsEnvConfig,
    p: SkillTelemetryInput,
) -> Result<SkillTelemetryReport, RpcError> {
    let explicit_store = p.store_path.as_deref().and_then(non_empty);
    let has_explicit_tapes =
        !p.tape_paths.is_empty() || p.tape_dir.as_deref().and_then(non_empty).is_some();
    let (client, active_tape) = if explicit_store.is_none() && has_explicit_tapes {
        (None, None)
    } else {
        resolve_trace_client_and_tape(rt, cfg, explicit_store, None, None).await?
    };
    let limit = if p.limit == 0 {
        DEFAULT_TELEMETRY_TRACE_LIMIT
    } else {
        p.limit.clamp(1, MAX_TELEMETRY_TRACE_LIMIT)
    };
    let agent = p.agent_id.as_deref().and_then(non_empty);
    let trace_data = match client {
        Some(c) => Some(
            c.fetch_skill_telemetry_snapshot(p.after_seq, agent, limit)
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?,
        ),
        None => None,
    };
    tokio::task::spawn_blocking(move || {
        let mut tapes = load_input_tapes(&p)?;
        if tapes.is_empty() && !has_explicit_tapes && trace_data.is_none() {
            if let Some(tp) = active_tape.filter(|tp| tp.is_file()) {
                let label = tp.to_string_lossy().into_owned();
                tapes.push((label, read_tape_log(&tp)?));
            }
        }
        collect_skill_telemetry_from_entries(trace_data, &tapes, &p)
    })
    .await
    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?
    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))
}

async fn handle_skill_prune_audit_rpc(
    rt: &Arc<AsyncMutex<Option<InsightsPluginRuntime>>>,
    cfg: &InsightsEnvConfig,
    mut p: SkillPruneAuditInput,
) -> Result<SkillPruneAuditReport, RpcError> {
    if p.low_read_through_pct.is_some_and(|v| v > 100) {
        return Err(RpcError::new(
            RpcErrorCode::InvalidParams,
            "low_read_through_pct must be <= 100",
        ));
    }
    {
        let g = rt.lock().await;
        if let Some(r) = g.as_ref() {
            let spa = &r.skill_prune_audit;
            if p.telemetry.repo_root.is_none() {
                p.telemetry.repo_root = spa.repo_root.clone();
            }
            if p.telemetry.skill_roots.is_empty() {
                p.telemetry.skill_roots = spa.skill_roots.clone();
            }
            if p.telemetry.skills_manifests.is_empty() {
                p.telemetry.skills_manifests = spa.skills_manifests.clone();
            }
            if p.telemetry.tape_dir.is_none() && p.telemetry.tape_paths.is_empty() {
                p.telemetry.tape_dir = spa.tape_dir.clone();
            }
            p.min_sessions.get_or_insert(spa.min_sessions);
            p.min_hints_for_low_read.get_or_insert(spa.min_hints_for_low_read);
            p.low_read_through_pct.get_or_insert(spa.low_read_through_pct);
            p.max_candidates.get_or_insert(spa.max_candidates);
            if p.model_generation.is_none() {
                p.model_generation = spa.model_generation.clone();
            }
            if p.previous_model_generation.is_none() {
                p.previous_model_generation = r.skill_prune_audit_state.last_model_generation.clone();
            }
        }
    }
    let tel = handle_skill_telemetry_rpc(rt, cfg, p.telemetry.clone()).await?;
    Ok(build_skill_prune_audit(tel, &p, epoch_now_ms()))
}

pub fn build_insights_plugin(
    runtime: Arc<AsyncMutex<Option<InsightsPluginRuntime>>>,
    cfg: InsightsEnvConfig,
) -> PluginBuilder {
    let cfg_shared = Arc::new(AsyncMutex::new(cfg.clone()));
    let (rt_hello, cfg_hello) = (runtime.clone(), cfg_shared);
    let (rt_reload, cfg_reload) = (runtime.clone(), cfg.clone());
    let (rt_ev, cfg_ev) = (runtime.clone(), cfg.clone());
    let (rt_obs, cfg_obs) = (runtime.clone(), cfg.clone());
    let (rt_fr, cfg_fr) = (runtime.clone(), cfg.clone());
    let (rt_dr, cfg_dr) = (runtime.clone(), cfg.clone());
    let (rt_st, cfg_st) = (runtime.clone(), cfg.clone());
    let (rt_pa, cfg_pa) = (runtime, cfg);

    PluginBuilder::new(PLUGIN_NAME)
        .version(PLUGIN_VERSION)
        .callbacks(insights_callback_decls())
        .on_hello(move |p, reply, _| {
            let mut eff = cfg_hello
                .try_lock()
                .map_err(|_| RpcError::new(RpcErrorCode::InternalError, "insights cfg lock busy"))?;
            eff.apply_hello_checked(&p)
                .map_err(|msg| RpcError::new(RpcErrorCode::InvalidParams, msg))?;
            let lightbulb = parse_lightbulb_group(&p.group_configs)
                .map_err(|msg| RpcError::new(RpcErrorCode::InvalidParams, msg))?;
            let skill_prune_audit = parse_skill_prune_audit_group(&p.group_configs)
                .map_err(|msg| RpcError::new(RpcErrorCode::InvalidParams, msg))?;
            if !lightbulb.enabled || !skill_prune_audit.enabled {
                reply.events.retain(|cb| {
                    let pat = cb.pattern.as_str();
                    let wanted_lb = lightbulb.enabled
                        && (LIGHTBULB_EVENTS.contains(&pat)
                            || matches!(pat, EVENT_APP_START | EVENT_APP_SHUTDOWN));
                    let wanted_spa = skill_prune_audit.enabled
                        && (SKILL_PRUNE_AUDIT_EVENTS.contains(&pat)
                            || matches!(pat, EVENT_APP_START | EVENT_APP_SHUTDOWN));
                    wanted_lb || wanted_spa
                });
            }
            let initialized = InsightsPluginRuntime::from_config_with_groups(
                eff.clone(),
                &p.agent_id,
                lightbulb,
                skill_prune_audit,
            );
            let mut g = rt_hello.try_lock().map_err(|_| {
                RpcError::new(RpcErrorCode::InternalError, "insights runtime lock busy")
            })?;
            *g = Some(initialized);
            Ok(())
        })
        .on_config_reload(move |params: ConfigReloadParams| {
            let (rt, cfg) = (rt_reload.clone(), cfg_reload.clone());
            async move {
                if !params.config.is_null() {
                    let obj = params.config.as_object().ok_or_else(|| {
                        RpcError::new(
                            RpcErrorCode::InvalidParams,
                            "invalid insights config: expected object",
                        )
                    })?;
                    if let Some(first) = obj.keys().next() {
                        return Err(RpcError::new(
                            RpcErrorCode::InvalidParams,
                            format!("invalid insights config: unknown field `{first}`"),
                        ));
                    }
                }
                let mut g = rt.lock().await;
                let r = g.get_or_insert_with(|| InsightsPluginRuntime::from_config(cfg, "agent"));
                r.apply_group_reload(&params.group_configs)
                    .map_err(|msg| RpcError::new(RpcErrorCode::InvalidParams, msg))?;
                let mut active_groups = Vec::new();
                if r.lightbulb.enabled {
                    active_groups.push(LIGHTBULB_NAME.to_string());
                }
                if r.skill_prune_audit.enabled {
                    active_groups.push(SKILL_PRUNE_AUDIT_NAME.to_string());
                }
                Ok(ConfigReloadResult { ok: true, active_groups, ..Default::default() })
            }
        })
        .on_event_handle_with_trusted(move |ev: EventParams, trusted| {
            let (rt, cfg) = (rt_ev.clone(), cfg_ev.clone());
            async move {
                let mut g = rt.lock().await;
                let r = g.get_or_insert_with(|| InsightsPluginRuntime::from_config(cfg, "agent"));
                r.handle_event_trusted(ev, &trusted, true).await
            }
        })
        .on_event_observe(move |ev: EventParams| {
            let (rt, cfg) = (rt_obs.clone(), cfg_obs.clone());
            async move {
                let mut g = rt.lock().await;
                let r = g.get_or_insert_with(|| InsightsPluginRuntime::from_config(cfg, "agent"));
                let _ = r.handle_event_trusted(ev, &BTreeMap::new(), false).await?;
                Ok(())
            }
        })
        .rpc_method(METHOD_INSIGHTS_DIAGNOSE_FRICTION, move |p: FrictionDiagnosisInput| {
            let (rt, cfg) = (rt_fr.clone(), cfg_fr.clone());
            async move { handle_diagnose_friction_rpc(&rt, &cfg, p).await }
        })
        .rpc_method(METHOD_INSIGHTS_DISTILL_DREAM, move |p: DreamDistillInput| {
            let (rt, cfg) = (rt_dr.clone(), cfg_dr.clone());
            async move { handle_distill_dream_rpc(&rt, &cfg, p).await }
        })
        .rpc_method(METHOD_INSIGHTS_SKILL_TELEMETRY, move |p: SkillTelemetryInput| {
            let (rt, cfg) = (rt_st.clone(), cfg_st.clone());
            async move { handle_skill_telemetry_rpc(&rt, &cfg, p).await }
        })
        .rpc_method(METHOD_INSIGHTS_SKILL_PRUNE_AUDIT, move |p: SkillPruneAuditInput| {
            let (rt, cfg) = (rt_pa.clone(), cfg_pa.clone());
            async move { handle_skill_prune_audit_rpc(&rt, &cfg, p).await }
        })
}

pub async fn run_plugin_io<R, W>(reader: R, writer: W, cfg: InsightsEnvConfig) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let runtime: Arc<AsyncMutex<Option<InsightsPluginRuntime>>> = Arc::default();
    build_insights_plugin(runtime, cfg).serve_io(reader, writer).await
}

pub async fn run_stdio_plugin() -> Result<(), String> {
    let cfg = InsightsEnvConfig::from_env();
    run_plugin_io(tokio::io::stdin(), tokio::io::stdout(), cfg).await
}
