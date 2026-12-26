//! Runtime driver trait ([`AgentRuntime`]), live event sink ([`AgentEventSink`]), and
//! transactional Plugin-vs-Agent composition registry ([`AgentRegistry`]).

use crate::config::{
    compose_agent_profile, merge_runtime_config, validate_runtime_config,
    validate_runtime_config_layer, validate_runtime_config_schema, AgentProfileSource,
    AgentsConfigSet, AgentsCoordinatorConfig, ComposedAgentProfile, ConfigError,
    ProfileComposeInput,
};
use crate::hook_bridge::HookBridgeDescriptor;
use crate::mcp_bridge::McpBridgeDescriptor;
use crate::wire::{
    validate_identifier_slug, AgentEvent, AgentRuntimeDescriptor, AgentSessionSpec, CancelReason,
    InteractionDecision, RuntimeSessionHandle, RuntimeUsageSnapshot, SessionCheckpoint, SteerInput,
    TurnInput,
};
use async_trait::async_trait;
use impromptu_core::BoxFut;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};

type EventCb = Arc<dyn Fn(Option<String>, AgentEvent) -> BoxFut<Result<(), String>> + Send + Sync>;
type DisconnectCb = Arc<dyn Fn(String) -> BoxFut<()> + Send + Sync>;

#[derive(Clone)]
pub struct AgentEventSink {
    on_event: EventCb,
    on_disconnect: DisconnectCb,
    mcp_bridge: Option<Arc<McpBridgeDescriptor>>,
    hook_bridge: Option<Arc<HookBridgeDescriptor>>,
}

impl AgentEventSink {
    pub fn new(on_event: EventCb, on_disconnect: DisconnectCb) -> Self {
        Self {
            on_event,
            on_disconnect,
            mcp_bridge: None,
            hook_bridge: None,
        }
    }
    pub fn with_bridges(
        mut self,
        mcp_bridge: Option<McpBridgeDescriptor>,
        hook_bridge: Option<HookBridgeDescriptor>,
    ) -> Self {
        self.mcp_bridge = mcp_bridge.map(Arc::new);
        self.hook_bridge = hook_bridge.map(Arc::new);
        self
    }
    /// Ephemeral loopback `impromptu` MCP server descriptor spun up for this session (if enabled).
    pub fn mcp_bridge(&self) -> Option<&McpBridgeDescriptor> {
        self.mcp_bridge.as_deref()
    }
    /// Ephemeral non-clobbering hook bridge descriptor spun up for this session (if enabled).
    pub fn hook_bridge(&self) -> Option<&HookBridgeDescriptor> {
        self.hook_bridge.as_deref()
    }
    pub async fn emit(&self, turn_id: Option<&str>, event: AgentEvent) -> Result<(), String> {
        (self.on_event)(turn_id.map(Into::into), event).await
    }
    pub async fn notify_disconnected(&self, reason: impl Into<String>) {
        (self.on_disconnect)(reason.into()).await;
    }
}

#[async_trait]
pub trait AgentRuntime: Send + Sync {
    fn descriptor(&self) -> &AgentRuntimeDescriptor;
    async fn open_session(
        &self,
        spec: AgentSessionSpec,
        events: AgentEventSink,
    ) -> Result<RuntimeSessionHandle, String>;
    async fn start_turn(&self, runtime_session_id: &str, input: TurnInput) -> Result<(), String>;
    async fn steer_turn(&self, _rsid: &str, _input: SteerInput) -> Result<(), String> {
        Err(format!(
            "runtime '{}' does not support steer",
            self.descriptor().runtime_id
        ))
    }
    async fn cancel_turn(
        &self,
        runtime_session_id: &str,
        reason: CancelReason,
    ) -> Result<(), String>;
    async fn reply_interaction(
        &self,
        runtime_session_id: &str,
        decision: InteractionDecision,
    ) -> Result<(), String>;
    async fn revert_session(
        &self,
        _rsid: &str,
        _ckpt: &SessionCheckpoint,
    ) -> Result<SessionCheckpoint, String> {
        Err(format!(
            "runtime '{}' does not support revert",
            self.descriptor().runtime_id
        ))
    }
    async fn close_session(&self, runtime_session_id: &str) -> Result<(), String>;
    async fn usage_snapshot(&self, _rsid: &str) -> Result<RuntimeUsageSnapshot, String> {
        Ok(RuntimeUsageSnapshot::default())
    }
}

#[derive(Default)]
struct RegistryState {
    runtimes: BTreeMap<String, Arc<dyn AgentRuntime>>,
    config: AgentsConfigSet,
    profiles: BTreeMap<String, ComposedAgentProfile>,
}

#[derive(Clone, Default)]
pub struct AgentRegistry {
    state: Arc<RwLock<RegistryState>>,
}

impl AgentRegistry {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn with_config(cfg: AgentsConfigSet) -> Result<Self, ConfigError> {
        let r = Self::new();
        r.apply_config(cfg)?;
        Ok(r)
    }
    fn rd(&self) -> RwLockReadGuard<'_, RegistryState> {
        self.state.read().unwrap_or_else(|e| e.into_inner())
    }
    fn wr(&self) -> RwLockWriteGuard<'_, RegistryState> {
        self.state.write().unwrap_or_else(|e| e.into_inner())
    }

    pub fn register_runtime(&self, runtime: Arc<dyn AgentRuntime>) -> Result<(), ConfigError> {
        let d = runtime.descriptor();
        let rid = validate_identifier_slug("runtime_id", &d.runtime_id)
            .map_err(|m| ConfigError::new("runtime.runtime_id", m))?;
        if d.display_name.trim().is_empty() {
            return Err(ConfigError::new(
                format!("plugins.{rid}.display_name"),
                "must not be empty",
            ));
        }
        validate_identifier_slug("provider_family", &d.provider_family)
            .map_err(|m| ConfigError::new(format!("plugins.{rid}.provider_family"), m))?;
        validate_identifier_slug("default_preset.agent_id", &d.default_preset.agent_id)
            .map_err(|m| ConfigError::new(format!("plugins.{rid}.default_preset.agent_id"), m))?;
        validate_runtime_config_schema(&rid, &d.config_schema)?;
        validate_runtime_config(
            &rid,
            &d.config_schema,
            &d.default_config,
            &format!("plugins.{rid}.default_config"),
        )?;
        let mut g = self.wr();
        let mut next = g.runtimes.clone();
        next.insert(rid, runtime);
        g.profiles = recompute(&next, &g.config)?;
        g.runtimes = next;
        Ok(())
    }

    pub fn unregister_runtime(&self, runtime_id: &str) -> Result<bool, ConfigError> {
        let mut g = self.wr();
        if !g.runtimes.contains_key(runtime_id) {
            return Ok(false);
        }
        let mut next = g.runtimes.clone();
        next.remove(runtime_id);
        g.profiles = recompute(&next, &g.config)?;
        g.runtimes = next;
        Ok(true)
    }

    /// Unregisters a removed/disabled RPC runtime while deferring any enabled `[agents.<id>]`
    /// profiles or `default_agent` pointing at it so sibling runtimes stay active and the stale
    /// runtime never remains registered in limbo.
    pub(crate) fn unregister_runtime_deferring_dependents(
        &self,
        runtime_id: &str,
    ) -> Result<Vec<String>, ConfigError> {
        let mut g = self.wr();
        let Some(removed) = g.runtimes.get(runtime_id).cloned() else {
            return Ok(Vec::new());
        };
        let removed_preset = removed.descriptor().default_preset.agent_id.clone();
        let mut next_rts = g.runtimes.clone();
        next_rts.remove(runtime_id);
        let mut next_cfg = g.config.clone();
        let mut deferred = Vec::new();
        next_cfg.agents.retain(|aid, prof| {
            if prof.enabled && prof.runtime == runtime_id {
                deferred.push(aid.clone());
                false
            } else {
                true
            }
        });
        let mut warnings: Vec<String> = deferred
            .iter()
            .map(|aid| {
                format!(
                    "agents.{aid}.runtime: deferred because runtime '{runtime_id}' is no longer registered"
                )
            })
            .collect();
        if let Some(def) = next_cfg.coordinator.default_agent.clone() {
            let hits_deferred = deferred.iter().any(|aid| aid == &def);
            let hits_preset = def == removed_preset && !next_cfg.agents.contains_key(&def);
            if hits_deferred || hits_preset {
                warnings.push(format!(
                    "plugins.agents.default_agent: deferred '{def}' because runtime '{runtime_id}' is no longer registered"
                ));
                next_cfg.coordinator.default_agent = None;
            }
        }
        g.profiles = recompute(&next_rts, &next_cfg)?;
        g.runtimes = next_rts;
        g.config = next_cfg;
        Ok(warnings)
    }

    pub fn apply_config(&self, mut cfg: AgentsConfigSet) -> Result<(), ConfigError> {
        cfg.coordinator = cfg.coordinator.validated()?;
        let mut g = self.wr();
        g.profiles = recompute(&g.runtimes, &cfg)?;
        g.config = cfg;
        Ok(())
    }

    pub fn config(&self) -> AgentsConfigSet {
        self.rd().config.clone()
    }
    pub fn coordinator_config(&self) -> AgentsCoordinatorConfig {
        self.rd().config.coordinator.clone()
    }
    pub fn runtime(&self, id: &str) -> Option<Arc<dyn AgentRuntime>> {
        self.rd().runtimes.get(id).cloned()
    }
    pub fn list_runtimes(&self) -> Vec<AgentRuntimeDescriptor> {
        self.rd()
            .runtimes
            .values()
            .map(|r| r.descriptor().clone())
            .collect()
    }
    pub fn profile(&self, id: &str) -> Option<ComposedAgentProfile> {
        self.rd().profiles.get(id).cloned()
    }
    pub fn list_profiles(&self) -> Vec<ComposedAgentProfile> {
        self.rd().profiles.values().cloned().collect()
    }

    pub fn resolve_for_session(
        &self,
        agent_id: &str,
        ov: Option<&Value>,
    ) -> Result<(ComposedAgentProfile, Arc<dyn AgentRuntime>, Value), ConfigError> {
        let g = self.rd();
        let p = g.profiles.get(agent_id).cloned().ok_or_else(|| {
            ConfigError::new(
                format!("agents.{agent_id}"),
                format!("unknown agent '{agent_id}'"),
            )
        })?;
        let rt = g.runtimes.get(&p.runtime_id).cloned().ok_or_else(|| {
            ConfigError::new(
                format!("agents.{agent_id}.runtime"),
                "runtime not registered",
            )
        })?;
        let cfg = match ov {
            None => p.runtime_config.clone(),
            Some(ov) => {
                let op = format!("sessions.{agent_id}.runtime_config");
                let sc = &rt.descriptor().config_schema;
                validate_runtime_config_layer(&p.runtime_id, sc, ov, &op)?;
                let m = merge_runtime_config(&[("profile", &p.runtime_config), (&op, ov)])?;
                validate_runtime_config(&p.runtime_id, sc, &m, &op)?;
                m
            }
        };
        Ok((p, rt, cfg))
    }
}

fn recompute(
    rts: &BTreeMap<String, Arc<dyn AgentRuntime>>,
    cfg: &AgentsConfigSet,
) -> Result<BTreeMap<String, ComposedAgentProfile>, ConfigError> {
    for (pid, pc) in &cfg.plugin_configs {
        if let Some(rt) = rts.get(pid) {
            validate_runtime_config_layer(
                pid,
                &rt.descriptor().config_schema,
                pc,
                &format!("plugins.{pid}"),
            )?;
        }
    }
    let is_enabled = |rid: &str| cfg.plugin_enabled.get(rid).copied().unwrap_or(true);
    let mut out = BTreeMap::new();
    let allowed_mcp_caps = &cfg.coordinator.allowed_mcp_capabilities;
    if cfg.coordinator.auto_register_default_presets {
        for (rid, rt) in rts {
            if !is_enabled(rid) {
                continue;
            }
            let d = rt.descriptor();
            let pid = &d.default_preset.agent_id;
            if cfg.agents.contains_key(pid) {
                continue;
            }
            if let Some(prev) = out.get(pid) as Option<&ComposedAgentProfile> {
                return Err(ConfigError::new(
                    format!("plugins.{rid}.default_preset.agent_id"),
                    format!(
                        "collides with default preset of runtime '{}'",
                        prev.runtime_id
                    ),
                ));
            }
            out.insert(
                pid.clone(),
                compose_agent_profile(ProfileComposeInput {
                    agent_id: pid,
                    runtime_id: rid,
                    config_schema: &d.config_schema,
                    default_config: &d.default_config,
                    plugin_config: cfg.plugin_configs.get(rid),
                    preset: Some(&d.default_preset),
                    explicit: None,
                    source: AgentProfileSource::DefaultPreset,
                    allowed_mcp_caps,
                })?,
            );
        }
    }
    for (aid, explicit) in &cfg.agents {
        if !explicit.enabled {
            continue;
        }
        let rt = rts
            .get(&explicit.runtime)
            .filter(|_| is_enabled(&explicit.runtime))
            .ok_or_else(|| {
                ConfigError::new(
                    format!("agents.{aid}.runtime"),
                    format!("unknown or disabled agent runtime '{}'", explicit.runtime),
                )
            })?;
        let d = rt.descriptor();
        out.insert(
            aid.clone(),
            compose_agent_profile(ProfileComposeInput {
                agent_id: aid,
                runtime_id: &d.runtime_id,
                config_schema: &d.config_schema,
                default_config: &d.default_config,
                plugin_config: cfg.plugin_configs.get(&d.runtime_id),
                preset: (d.default_preset.agent_id == *aid).then_some(&d.default_preset),
                explicit: Some(explicit),
                source: AgentProfileSource::Configured,
                allowed_mcp_caps,
            })?,
        );
    }
    if let Some(def) = &cfg.coordinator.default_agent {
        if !rts.is_empty() && !out.contains_key(def) {
            return Err(ConfigError::new(
                "plugins.agents.default_agent",
                format!("unknown default_agent '{def}'"),
            ));
        }
    }
    Ok(out)
}
