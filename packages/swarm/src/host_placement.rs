//! Store-free `HostPlacement`: declarative Agent-scope policy selecting a target host URI by
//! `(channel, tag, model)` affinity and per-host active-agent capacity over
//! `spawn.before` / `spawn.started` / `spawn.exited`.
//!
//! `HostPlacement` rewrites `spec.target` via `STATE_SPAWN_TARGET_PREFIX` (`spawn.target.<id>`)
//! in `Output.state_patch` so `Spawn` stays completely decoupled and continues to work unchanged
//! when `[plugins.host_placement]` is disabled or uninstalled.

use crate::process::validate_child_id;
use crate::spawn::{
    parse_emit_scheme, parse_target_uri, ParsedTargetUri, AGENT_SCHEME, EVENT_SPAWN_BEFORE,
    EVENT_SPAWN_EXITED, EVENT_SPAWN_STARTED, INPROC_SCHEME, PROC_SCHEME, STATE_SPAWN_TARGET_PREFIX,
    STDIO_SCHEME, UNIX_SCHEME,
};
use impromptu_core::{state_get_typed, Context, Func, Input, Output, Plugin, StateFn};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;

pub const HOST_PLACEMENT_NAME: &str = "host_placement";
pub const STATE_HOST_PLACEMENT: &str = "spawn.host_placement";
pub const DEFAULT_MAX_ACTIVE_PER_HOST: usize = 4;
/// Runs after `SpawnLimits` (`-50`) so depth/count/circuit vetoes fire first, and before
/// default-priority (`0`) transport validators so they observe the rewritten target URI.
pub const HOST_PLACEMENT_PRIORITY: i32 = -40;

pub const TAG_EXECUTION_SHARED: &str = "execution:shared";
pub const TAG_PREFIX_EXECUTION: &str = "execution:";
pub const TAG_PREFIX_EXECUTION_OWNER: &str = "execution:owner:";
pub const TAG_PREFIX_RUNNER_CAP: &str = "runner_cap:";

const LOCAL_PROC_HOST_URI: &str = "proc://";

fn default_true() -> bool {
    true
}

fn default_max_active_per_host() -> usize {
    DEFAULT_MAX_ACTIVE_PER_HOST
}

/// Behavior when every host matched by the winning affinity entry is at capacity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PreferredUnavailablePolicy {
    /// Fail closed and refuse placement on non-preferred hosts (default).
    #[default]
    Refuse,
    /// Fall back to the least-loaded configured host that still has capacity.
    LeastLoaded,
}

/// Single candidate execution host in [`HostPlacementConfig::hosts`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HostSpec {
    /// Unique host identifier (`[A-Za-z0-9_.-]`, 1..=128 chars, no leading `-`).
    pub id: String,
    /// Base host URI: `"proc://"` (or `"proc://localhost"`) for local OS processes, or a remote
    /// transport base URI `"<scheme>://<authority>[/<base_path>]"` (no query or fragment).
    pub uri: String,
    /// Optional per-host active-agent cap overriding `max_active_per_host` (must be `>= 1`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_active: Option<usize>,
}

/// Declarative `(channel, tag, model)` -> preferred host IDs selector.
///
/// All specified (non-`None`) fields must match (AND semantics), and at least one of `channel`,
/// `tag`, or `model` must be supplied. When multiple entries match a spawn request, the entry with
/// the highest `(matched_dims, exact_dims, model_prefix_len)` wins, breaking remaining ties by
/// earliest declaration order.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct HostAffinity {
    /// Optional channel name (ASCII case-insensitive exact match).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    /// Optional tag required in the spawn's `tags` (ASCII case-insensitive exact match).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    /// Optional model identifier (ASCII case-insensitive exact match, or a non-empty trailing `*`
    /// prefix such as `"model-fast-*"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Ordered list of preferred host IDs (non-empty, unique, each declared in `hosts`).
    pub hosts: Vec<String>,
}

/// Declarative `[plugins.host_placement]` configuration (strictly validated, fail-closed).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct HostPlacementConfig {
    /// Whether this policy registers its `spawn.*` hook (default `true` for direct struct/value
    /// construction; opt-in `false` when absent from a config file via `from_config_path*`).
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Default maximum concurrent active supervised children per host (must be `>= 1`).
    #[serde(default = "default_max_active_per_host")]
    pub max_active_per_host: usize,
    /// Policy when all preferred hosts for the winning affinity entry are at capacity.
    #[serde(default)]
    pub when_preferred_unavailable: PreferredUnavailablePolicy,
    /// Candidate host pool (must be non-empty when `enabled = true`).
    #[serde(default)]
    pub hosts: Vec<HostSpec>,
    /// Optional `(channel, tag, model)` affinity entries.
    #[serde(default)]
    pub affinity: Vec<HostAffinity>,
}

impl Default for HostPlacementConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_active_per_host: default_max_active_per_host(),
            when_preferred_unavailable: PreferredUnavailablePolicy::Refuse,
            hosts: Vec::new(),
            affinity: Vec::new(),
        }
    }
}

impl HostPlacementConfig {
    /// Validates all host URIs, IDs, capacity bounds, and affinity selectors, failing closed on
    /// any malformed field (even when `enabled = false`, except allowing an empty `hosts` list).
    pub fn validate(&self) -> Result<(), PlacementError> {
        compile_config(self).map(|_| ())
    }
}

/// Typed error returned by [`HostPlacement`] validation and placement selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlacementError {
    InvalidConfig(String),
    InvalidPrincipal(String),
    NoHostsConfigured,
    UnconfiguredHost {
        target: String,
    },
    HostAtCapacity {
        host_id: String,
        active: usize,
        max_active: usize,
    },
    PreferredHostsAtCapacity {
        preferred: Vec<String>,
    },
    AllHostsAtCapacity {
        checked: usize,
    },
}

impl fmt::Display for PlacementError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(msg) => write!(f, "invalid {HOST_PLACEMENT_NAME} config: {msg}"),
            Self::InvalidPrincipal(msg) => write!(f, "{HOST_PLACEMENT_NAME}: {msg}"),
            Self::NoHostsConfigured => {
                write!(f, "{HOST_PLACEMENT_NAME}: no hosts configured for placement")
            }
            Self::UnconfiguredHost { target } => write!(
                f,
                "{HOST_PLACEMENT_NAME}: target '{target}' does not match any configured host"
            ),
            Self::HostAtCapacity { host_id, active, max_active } => write!(
                f,
                "{HOST_PLACEMENT_NAME}: host '{host_id}' is at capacity ({active}/{max_active} active)"
            ),
            Self::PreferredHostsAtCapacity { preferred } => write!(
                f,
                "{HOST_PLACEMENT_NAME}: all preferred hosts [{}] are at capacity (when_preferred_unavailable = \"refuse\")",
                preferred.join(", ")
            ),
            Self::AllHostsAtCapacity { checked } => write!(
                f,
                "{HOST_PLACEMENT_NAME}: all {checked} configured host(s) are at capacity"
            ),
        }
    }
}

impl std::error::Error for PlacementError {}

/// Pure placement input describing a single candidate child spawn.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlacementRequest<'a> {
    pub principal: &'a str,
    pub channel: Option<&'a str>,
    pub tags: &'a [String],
    pub model: Option<&'a str>,
}

/// Selected host and rendered canonical target URI for a child spawn.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlacementDecision {
    pub host_id: String,
    pub host_uri: String,
    pub target: String,
    pub fallback_used: bool,
    pub active_before: usize,
    pub max_active: usize,
}

/// Serialized state stored at [`STATE_HOST_PLACEMENT`], mapping active `principal -> host_id` so
/// `spawn.started` and `spawn.exited` updates are idempotent and reloads exclude themselves.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostPlacementState {
    #[serde(default)]
    pub active: BTreeMap<String, String>,
}

impl HostPlacementState {
    /// Counts active children per `host_id`, optionally excluding `exclude_principal` (e.g. a
    /// child being reloaded in place).
    pub fn counts_excluding(&self, exclude_principal: Option<&str>) -> BTreeMap<String, usize> {
        let mut counts = BTreeMap::new();
        for (principal, host_id) in &self.active {
            if exclude_principal == Some(principal.as_str()) {
                continue;
            }
            *counts.entry(host_id.clone()).or_insert(0) += 1;
        }
        counts
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CompiledHost {
    id: String,
    canonical_uri: String,
    max_active: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ModelMatcher {
    Exact(String),
    Prefix(String),
}

impl ModelMatcher {
    fn matches(&self, model_lower: &str) -> bool {
        match self {
            Self::Exact(want) => model_lower == want,
            Self::Prefix(prefix) => model_lower.starts_with(prefix),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CompiledAffinity {
    channel: Option<String>,
    tag: Option<String>,
    model: Option<ModelMatcher>,
    hosts: Vec<usize>,
    dims: u8,
    exact_dims: u8,
    prefix_len: usize,
}

impl CompiledAffinity {
    fn matches(&self, channel: Option<&str>, tags: &[String], model: Option<&str>) -> bool {
        if let Some(ref want_ch) = self.channel {
            if channel != Some(want_ch.as_str()) {
                return false;
            }
        }
        if let Some(ref want_tag) = self.tag {
            if !tags.iter().any(|t| t.trim().eq_ignore_ascii_case(want_tag)) {
                return false;
            }
        }
        if let Some(ref want_model) = self.model {
            let Some(m) = model else {
                return false;
            };
            if !want_model.matches(m) {
                return false;
            }
        }
        true
    }
}

/// Validated, Store-free Agent-scope host placement policy (`name() == "host_placement"`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostPlacement {
    cfg: HostPlacementConfig,
    hosts: Vec<CompiledHost>,
    affinity: Vec<CompiledAffinity>,
}

impl HostPlacement {
    /// Validates `cfg` once at construction and returns a ready-to-install [`HostPlacement`].
    pub fn new(cfg: HostPlacementConfig) -> Result<Self, PlacementError> {
        let (hosts, affinity) = compile_config(&cfg)?;
        Ok(Self { cfg, hosts, affinity })
    }

    /// Parses and validates a `[plugins.host_placement]` JSON/TOML value strictly.
    pub fn from_config_value(val: &Value) -> Result<Self, String> {
        let cfg: HostPlacementConfig = if val.is_null() {
            HostPlacementConfig::default()
        } else {
            serde_json::from_value(val.clone())
                .map_err(|e| format!("invalid {HOST_PLACEMENT_NAME} config: {e}"))?
        };
        Self::new(cfg).map_err(|e| e.to_string())
    }

    /// Loads opt-in `[plugins.host_placement]` (or top-level `[host_placement]`) from `config_path`.
    /// Returns `Ok(None)` when absent or disabled, while still rejecting malformed fields.
    pub fn from_config_path(config_path: Option<&Path>) -> Result<Option<Self>, String> {
        Self::from_config_path_for_role(config_path, None)
    }

    /// Role-aware variant of [`Self::from_config_path`], honoring `[host_placement]`,
    /// `[plugins].disabled`, `[plugins.host_placement]`,
    /// `[agents.<id>.config.plugins.host_placement]`, and legacy
    /// `[roles.<role>.plugins.host_placement]`.
    pub fn from_config_path_for_role(
        config_path: Option<&Path>,
        role: Option<&str>,
    ) -> Result<Option<Self>, String> {
        let Some(path) = config_path.filter(|p| p.exists()) else {
            return Ok(None);
        };
        let raw_root = crate::local_io::load_config_json(path)?;
        let root_val = crate::agent_types::config_root_with_agent_role_overlay(&raw_root, path, role)?;
        let root = root_val.as_object();
        if let Some(obj) = root {
            impromptu_core::pkg::runtime::reject_legacy_plugin_config_keys(obj, Some(path))?;
        }
        let mut default_enabled = false;
        if let Some(top) = root.and_then(|r| r.get(HOST_PLACEMENT_NAME)) {
            let Some(tbl) = top.as_object() else {
                return Err(format!(
                    "invalid [{HOST_PLACEMENT_NAME}] in {}: expected table",
                    path.display()
                ));
            };
            default_enabled = !tbl.contains_key("enabled");
        }
        let entry = impromptu_core::plugin::resolve_named_plugin_group(
            root,
            "agent",
            HOST_PLACEMENT_NAME,
            default_enabled,
            role,
            None,
        )?;
        let mut cfg: HostPlacementConfig = if entry.config.is_null() {
            HostPlacementConfig::default()
        } else {
            serde_json::from_value(entry.config).map_err(|e| {
                format!("invalid [plugins.{HOST_PLACEMENT_NAME}] in {}: {e}", path.display())
            })?
        };
        cfg.enabled = entry.enabled;
        let compiled =
            Self::new(cfg).map_err(|e| format!("{e} (in {})", path.display()))?;
        if !compiled.cfg.enabled {
            return Ok(None);
        }
        Ok(Some(compiled))
    }

    pub fn config(&self) -> &HostPlacementConfig {
        &self.cfg
    }

    /// Returns the configured host ID matching `target` (using longest canonical URI prefix match
    /// on path-segment boundaries), or `None` if `target` does not belong to any configured host.
    pub fn host_id_for_target(&self, target: &str) -> Option<&str> {
        self.match_host_for_target(target).map(|h| h.id.as_str())
    }

    /// Selects a host for `req` using active assignments in `state` (excluding `req.principal` so
    /// in-place reloads do not count against themselves).
    pub fn select(
        &self,
        req: &PlacementRequest<'_>,
        state: &HostPlacementState,
    ) -> Result<PlacementDecision, PlacementError> {
        let counts = state.counts_excluding(Some(req.principal.trim()));
        self.select_with_counts(req, &counts)
    }

    /// Pure host selection given pre-aggregated active counts keyed by `host_id`.
    ///
    /// - If an affinity entry matches, picks the least-loaded preferred host with remaining
    ///   capacity, breaking ties by preference order in `affinity.hosts` (then `host_id`).
    /// - If all preferred hosts are at capacity, fails closed with
    ///   [`PlacementError::PreferredHostsAtCapacity`] unless `when_preferred_unavailable` is
    ///   [`PreferredUnavailablePolicy::LeastLoaded`].
    /// - When no affinity matches (or on `LeastLoaded` fallback), picks the least-loaded host
    ///   across all configured hosts with remaining capacity, breaking ties lexicographically by
    ///   `host_id`, or fails closed with [`PlacementError::AllHostsAtCapacity`].
    pub fn select_with_counts(
        &self,
        req: &PlacementRequest<'_>,
        active_by_host: &BTreeMap<String, usize>,
    ) -> Result<PlacementDecision, PlacementError> {
        if self.hosts.is_empty() {
            return Err(PlacementError::NoHostsConfigured);
        }
        let principal =
            validate_child_id(req.principal).map_err(PlacementError::InvalidPrincipal)?;
        let channel = normalize_opt_lower(req.channel);
        let model = normalize_opt_lower(req.model);

        let winning = self
            .affinity
            .iter()
            .enumerate()
            .filter(|(_, a)| a.matches(channel.as_deref(), req.tags, model.as_deref()))
            .max_by_key(|(idx, a)| (a.dims, a.exact_dims, a.prefix_len, Reverse(*idx)))
            .map(|(_, a)| a);

        let mut fallback_used = false;
        if let Some(aff) = winning {
            let best_pref = aff
                .hosts
                .iter()
                .enumerate()
                .filter_map(|(rank, &hidx)| {
                    let host = &self.hosts[hidx];
                    let active = active_by_host.get(&host.id).copied().unwrap_or(0);
                    (active < host.max_active).then_some((active, rank, host))
                })
                .min_by(|a, b| (a.0, a.1, &a.2.id).cmp(&(b.0, b.1, &b.2.id)));
            if let Some((active, _, host)) = best_pref {
                return Ok(build_decision(host, &principal, active, false));
            }
            match self.cfg.when_preferred_unavailable {
                PreferredUnavailablePolicy::Refuse => {
                    let preferred =
                        aff.hosts.iter().map(|&hidx| self.hosts[hidx].id.clone()).collect();
                    return Err(PlacementError::PreferredHostsAtCapacity { preferred });
                }
                PreferredUnavailablePolicy::LeastLoaded => {
                    fallback_used = true;
                }
            }
        }

        let best_any = self
            .hosts
            .iter()
            .filter_map(|host| {
                let active = active_by_host.get(&host.id).copied().unwrap_or(0);
                (active < host.max_active).then_some((active, host))
            })
            .min_by(|a, b| (a.0, &a.1.id).cmp(&(b.0, &b.1.id)));
        match best_any {
            Some((active, host)) => Ok(build_decision(host, &principal, active, fallback_used)),
            None => Err(PlacementError::AllHostsAtCapacity { checked: self.hosts.len() }),
        }
    }

    /// Validates an explicitly pinned target URI against the configured host pool and enforces its
    /// capacity cap without redirecting to another host.
    pub fn check_explicit_target(
        &self,
        principal: &str,
        target: &str,
        active_by_host: &BTreeMap<String, usize>,
    ) -> Result<PlacementDecision, PlacementError> {
        let _ = validate_child_id(principal).map_err(PlacementError::InvalidPrincipal)?;
        let Some(host) = self.match_host_for_target(target) else {
            return Err(PlacementError::UnconfiguredHost { target: target.to_string() });
        };
        let active = active_by_host.get(&host.id).copied().unwrap_or(0);
        if active >= host.max_active {
            return Err(PlacementError::HostAtCapacity {
                host_id: host.id.clone(),
                active,
                max_active: host.max_active,
            });
        }
        Ok(PlacementDecision {
            host_id: host.id.clone(),
            host_uri: host.canonical_uri.clone(),
            target: target.to_string(),
            fallback_used: false,
            active_before: active,
            max_active: host.max_active,
        })
    }

    fn match_host_for_target(&self, target: &str) -> Option<&CompiledHost> {
        let parsed = parse_target_uri(target).ok()?;
        match parsed {
            ParsedTargetUri::Proc { .. } => {
                self.hosts.iter().find(|h| h.canonical_uri == LOCAL_PROC_HOST_URI)
            }
            ParsedTargetUri::Other { scheme, authority, path, .. } => {
                let norm_auth = normalize_authority(&authority);
                let trimmed_path = path.trim_end_matches('/');
                let candidate = format!("{scheme}://{norm_auth}{trimmed_path}");
                self.hosts
                    .iter()
                    .filter(|h| {
                        h.canonical_uri != LOCAL_PROC_HOST_URI
                            && (candidate == h.canonical_uri
                                || candidate
                                    .strip_prefix(&h.canonical_uri)
                                    .is_some_and(|rest| rest.starts_with('/')))
                    })
                    .max_by_key(|h| h.canonical_uri.len())
            }
            _ => None,
        }
    }

    async fn handle(&self, inp: Input, state: Option<StateFn>) -> Result<Output, String> {
        let p = &inp.event.payload;
        let child_id = p
            .get("principal")
            .or_else(|| p.get("child_id"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        match inp.event.kind.as_str() {
            EVENT_SPAWN_BEFORE => self.handle_before(p, child_id, &state).await,
            EVENT_SPAWN_STARTED => self.handle_started(p, child_id, &state).await,
            EVENT_SPAWN_EXITED => self.handle_exited(child_id, &state).await,
            _ => Ok(Output::default()),
        }
    }

    async fn handle_before(
        &self,
        p: &Value,
        child_id: &str,
        state: &Option<StateFn>,
    ) -> Result<Output, String> {
        if p.get("supervised").and_then(Value::as_bool) == Some(false) {
            return Ok(Output::default());
        }
        if child_id.is_empty() {
            return Err(format!("{HOST_PLACEMENT_NAME}: {EVENT_SPAWN_BEFORE} missing principal"));
        }
        let target = p.get("target").and_then(Value::as_str).map(str::trim).unwrap_or("");
        let scheme = p
            .get("scheme")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .or_else(|| parse_emit_scheme(target))
            .unwrap_or_default();
        let target_explicit =
            p.get("target_explicit").and_then(Value::as_bool).unwrap_or(!target.is_empty());
        let inproc_explicit = p.get("inproc_explicit").and_then(Value::as_bool).unwrap_or(false);
        let is_reload = p.get("is_reload").and_then(Value::as_bool).unwrap_or(false);

        if scheme == STDIO_SCHEME {
            return Ok(Output::default());
        }
        if scheme == INPROC_SCHEME && (target_explicit || inproc_explicit) {
            return Ok(Output::default());
        }

        let current: HostPlacementState =
            state_get_typed(state, STATE_HOST_PLACEMENT).await?.unwrap_or_default();
        let counts = current.counts_excluding(Some(child_id));

        let is_placeable_default = !target_explicit || scheme.is_empty() || scheme == PROC_SCHEME;
        if !is_placeable_default
            || (is_reload && scheme == PROC_SCHEME && self.match_host_for_target(target).is_some())
        {
            self.check_explicit_target(child_id, target, &counts).map_err(|e| e.to_string())?;
            return Ok(Output::default());
        }

        let tags: Vec<String> = match p.get("tags") {
            None | Some(Value::Null) => Vec::new(),
            Some(v) => serde_json::from_value(v.clone())
                .map_err(|e| format!("{HOST_PLACEMENT_NAME}: invalid spawn.before tags: {e}"))?,
        };
        let req = PlacementRequest {
            principal: child_id,
            channel: p.get("channel").and_then(Value::as_str),
            tags: &tags,
            model: p.get("model").and_then(Value::as_str),
        };
        let decision = self.select_with_counts(&req, &counts).map_err(|e| e.to_string())?;
        if decision.target == target {
            return Ok(Output::default());
        }
        Ok(Output::default().with_state_put(
            format!("{STATE_SPAWN_TARGET_PREFIX}{child_id}"),
            json!(decision.target),
        ))
    }

    async fn handle_started(
        &self,
        p: &Value,
        child_id: &str,
        state: &Option<StateFn>,
    ) -> Result<Output, String> {
        if child_id.is_empty() || p.get("supervised").and_then(Value::as_bool) == Some(false) {
            return Ok(Output::default());
        }
        let target = p
            .get("target")
            .or_else(|| p.get("endpoint"))
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let mut current: HostPlacementState =
            state_get_typed(state, STATE_HOST_PLACEMENT).await?.unwrap_or_default();
        let changed = match self.match_host_for_target(target) {
            Some(host) => {
                current.active.insert(child_id.to_string(), host.id.clone()).as_deref()
                    != Some(host.id.as_str())
            }
            None => current.active.remove(child_id).is_some(),
        };
        if !changed {
            return Ok(Output::default());
        }
        Ok(Output::default().with_state_put(STATE_HOST_PLACEMENT, json!(current)))
    }

    async fn handle_exited(
        &self,
        child_id: &str,
        state: &Option<StateFn>,
    ) -> Result<Output, String> {
        if child_id.is_empty() {
            return Ok(Output::default());
        }
        let mut current: HostPlacementState =
            state_get_typed(state, STATE_HOST_PLACEMENT).await?.unwrap_or_default();
        if current.active.remove(child_id).is_none() {
            return Ok(Output::default());
        }
        Ok(Output::default().with_state_put(STATE_HOST_PLACEMENT, json!(current)))
    }
}

impl Plugin for HostPlacement {
    fn name(&self) -> &str {
        HOST_PLACEMENT_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        if !self.cfg.enabled {
            return Ok(());
        }
        let policy = self.clone();
        let func = impromptu_core::annotate_contract(
            Func::on(
                HOST_PLACEMENT_NAME,
                [EVENT_SPAWN_BEFORE, EVENT_SPAWN_STARTED, EVENT_SPAWN_EXITED],
                move |inp: Input, state: Option<StateFn>| {
                    let policy = policy.clone();
                    async move { policy.handle(inp, state).await }
                },
            )
            .with_priority(HOST_PLACEMENT_PRIORITY),
            "Select spawn target host URI by (channel, tag, model) affinity and enforce per-host active capacity caps.",
            &[],
            &[STATE_HOST_PLACEMENT],
            &[STATE_HOST_PLACEMENT, "spawn.target.*"],
            &["spawn"],
        );
        ctx.func(func);
        Ok(())
    }
}

fn build_decision(
    host: &CompiledHost,
    principal: &str,
    active_before: usize,
    fallback_used: bool,
) -> PlacementDecision {
    let target = if host.canonical_uri == LOCAL_PROC_HOST_URI {
        format!("{PROC_SCHEME}://{principal}")
    } else {
        format!("{}/{principal}", host.canonical_uri)
    };
    PlacementDecision {
        host_id: host.id.clone(),
        host_uri: host.canonical_uri.clone(),
        target,
        fallback_used,
        active_before,
        max_active: host.max_active,
    }
}

fn compile_config(
    cfg: &HostPlacementConfig,
) -> Result<(Vec<CompiledHost>, Vec<CompiledAffinity>), PlacementError> {
    let err = |msg: String| PlacementError::InvalidConfig(msg);
    if cfg.max_active_per_host == 0 {
        return Err(err("max_active_per_host must be >= 1".into()));
    }
    if cfg.enabled && cfg.hosts.is_empty() {
        return Err(err("hosts must not be empty when enabled".into()));
    }

    let mut hosts = Vec::with_capacity(cfg.hosts.len());
    let mut id_to_idx = BTreeMap::new();
    let mut seen_uris = BTreeSet::new();
    for (idx, h) in cfg.hosts.iter().enumerate() {
        if h.id != h.id.trim() {
            return Err(err(format!(
                "hosts[{idx}].id '{}' must not have leading or trailing whitespace",
                h.id
            )));
        }
        let id = validate_child_id(&h.id)
            .map_err(|e| err(format!("hosts[{idx}].id invalid: {e}")))?;
        if id_to_idx.contains_key(&id) {
            return Err(err(format!("duplicate host id '{id}'")));
        }
        let canonical_uri = validate_host_uri(&h.uri)
            .map_err(|e| err(format!("hosts[{idx}] ('{id}'): {e}")))?;
        if !seen_uris.insert(canonical_uri.clone()) {
            return Err(err(format!(
                "duplicate host uri '{canonical_uri}' on host '{id}'"
            )));
        }
        let max_active = match h.max_active {
            Some(0) => {
                return Err(err(format!("hosts[{idx}] ('{id}').max_active must be >= 1")));
            }
            Some(cap) => cap,
            None => cfg.max_active_per_host,
        };
        id_to_idx.insert(id.clone(), idx);
        hosts.push(CompiledHost { id, canonical_uri, max_active });
    }

    let mut affinity = Vec::with_capacity(cfg.affinity.len());
    for (idx, a) in cfg.affinity.iter().enumerate() {
        let channel = a
            .channel
            .as_deref()
            .map(|v| validate_selector_token(&format!("affinity[{idx}].channel"), v))
            .transpose()
            .map_err(err)?;
        let tag = a
            .tag
            .as_deref()
            .map(|v| validate_selector_token(&format!("affinity[{idx}].tag"), v))
            .transpose()
            .map_err(err)?;
        let model = a
            .model
            .as_deref()
            .map(|v| validate_model_selector(&format!("affinity[{idx}].model"), v))
            .transpose()
            .map_err(err)?;

        let dims = u8::from(channel.is_some()) + u8::from(tag.is_some()) + u8::from(model.is_some());
        if dims == 0 {
            return Err(err(format!(
                "affinity[{idx}] must specify at least one of 'channel', 'tag', or 'model'"
            )));
        }
        if a.hosts.is_empty() {
            return Err(err(format!("affinity[{idx}].hosts must not be empty")));
        }
        let mut seen_refs = BTreeSet::new();
        let mut host_indices = Vec::with_capacity(a.hosts.len());
        for raw_ref in &a.hosts {
            let Some(&hidx) = id_to_idx.get(raw_ref) else {
                return Err(err(format!(
                    "affinity[{idx}].hosts references unknown host '{raw_ref}'"
                )));
            };
            if !seen_refs.insert(hidx) {
                return Err(err(format!(
                    "affinity[{idx}].hosts contains duplicate host '{raw_ref}'"
                )));
            }
            host_indices.push(hidx);
        }
        let (model_exact, prefix_len) = match &model {
            Some(ModelMatcher::Exact(_)) => (1u8, 0usize),
            Some(ModelMatcher::Prefix(p)) => (0u8, p.len()),
            None => (0u8, 0usize),
        };
        let exact_dims = u8::from(channel.is_some()) + u8::from(tag.is_some()) + model_exact;
        affinity.push(CompiledAffinity {
            channel,
            tag,
            model,
            hosts: host_indices,
            dims,
            exact_dims,
            prefix_len,
        });
    }

    Ok((hosts, affinity))
}

fn validate_selector_token(label: &str, raw: &str) -> Result<String, String> {
    if raw.is_empty() || raw != raw.trim() {
        return Err(format!("{label} must be non-empty without leading/trailing whitespace"));
    }
    if raw.bytes().any(|b| b <= b' ' || b == 0x7f) {
        return Err(format!("{label} '{raw}' must not contain whitespace or control characters"));
    }
    Ok(raw.to_ascii_lowercase())
}

fn validate_model_selector(label: &str, raw: &str) -> Result<ModelMatcher, String> {
    let norm = validate_selector_token(label, raw)?;
    if let Some(prefix) = norm.strip_suffix('*') {
        if prefix.is_empty() || prefix.contains('*') {
            return Err(format!(
                "{label} '{raw}' only supports a single trailing '*' after a non-empty prefix"
            ));
        }
        return Ok(ModelMatcher::Prefix(prefix.to_string()));
    }
    if norm.contains('*') {
        return Err(format!(
            "{label} '{raw}' only supports a single trailing '*' wildcard"
        ));
    }
    Ok(ModelMatcher::Exact(norm))
}

fn normalize_opt_lower(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim).filter(|s| !s.is_empty()).map(str::to_ascii_lowercase)
}

fn normalize_authority(authority: &str) -> String {
    match authority.split_once('@') {
        Some((user, host_port)) => format!("{user}@{}", host_port.to_ascii_lowercase()),
        None => authority.to_ascii_lowercase(),
    }
}

/// Validates and canonicalizes a base host URI (`"proc://"`, `"proc://localhost"`, or
/// `"<scheme>://<authority>[/<base_path>]"`).
pub fn validate_host_uri(raw: &str) -> Result<String, String> {
    if raw.is_empty() || raw != raw.trim() {
        return Err(format!(
            "invalid host URI '{raw}': must be non-empty without leading/trailing whitespace"
        ));
    }
    if raw.bytes().any(|b| b <= b' ' || b == 0x7f) {
        return Err(format!(
            "invalid host URI '{raw}': whitespace and control characters are forbidden"
        ));
    }
    if raw.contains('?') || raw.contains('#') {
        return Err(format!(
            "invalid host URI '{raw}': query strings and fragments are forbidden"
        ));
    }
    let Some(scheme) = parse_emit_scheme(raw) else {
        return Err(format!(
            "invalid host URI '{raw}': expected '<scheme>://<host>' with RFC 3986 scheme"
        ));
    };
    let rest = &raw[scheme.len() + 3..];
    match scheme.as_str() {
        PROC_SCHEME => {
            if rest.is_empty()
                || rest.eq_ignore_ascii_case("localhost")
                || rest.eq_ignore_ascii_case("localhost/")
            {
                Ok(LOCAL_PROC_HOST_URI.to_string())
            } else {
                Err(format!(
                    "invalid proc:// host URI '{raw}': expected 'proc://' or 'proc://localhost'"
                ))
            }
        }
        INPROC_SCHEME | STDIO_SCHEME | UNIX_SCHEME | AGENT_SCHEME | "human" | "store" | "ui" => {
            Err(format!(
                "unsupported host URI scheme '{scheme}' in '{raw}': expected 'proc://' or a remote transport scheme"
            ))
        }
        _ => match parse_target_uri(raw)? {
            ParsedTargetUri::Other { scheme, authority, path, .. } => {
                let clean_path = if path.is_empty() || path == "/" {
                    String::new()
                } else {
                    let without_trailing = path.strip_suffix('/').unwrap_or(&path);
                    let inner = without_trailing.strip_prefix('/').unwrap_or(without_trailing);
                    if inner.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..") {
                        return Err(format!(
                            "invalid host URI '{raw}': empty, '.', and '..' path segments are forbidden"
                        ));
                    }
                    format!("/{inner}")
                };
                let canonical = format!("{scheme}://{}{clean_path}", normalize_authority(&authority));
                let _ = parse_target_uri(&format!("{canonical}/probe"))?;
                Ok(canonical)
            }
            _ => Err(format!("unsupported host URI '{raw}'")),
        },
    }
}

/// Execution domain classification for a runner instance (`shared` team fleet vs. `personal` user host).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RunnerKind {
    Shared,
    Personal { owner_principal: String },
}

/// Task execution affinity parsed from `execution:*` tags (`execution:shared` default).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ExecutionAffinity {
    Shared,
    Owner { owner_principal: String },
}

/// Runner identity, execution domain, and optional capability tags (`runner_cap:<cap>`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RunnerExecutionProfile {
    pub runner_id: String,
    pub kind: RunnerKind,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub capabilities: BTreeSet<String>,
}

impl RunnerExecutionProfile {
    pub fn shared(runner_id: impl Into<String>) -> Result<Self, String> {
        let runner_id = validate_runner_id(&runner_id.into())?;
        Ok(Self { runner_id, kind: RunnerKind::Shared, capabilities: BTreeSet::new() })
    }

    pub fn personal(
        runner_id: impl Into<String>,
        owner_principal: impl AsRef<str>,
    ) -> Result<Self, String> {
        let runner_id = validate_runner_id(&runner_id.into())?;
        let owner_principal = validate_human_principal_strict(owner_principal.as_ref())?;
        Ok(Self {
            runner_id,
            kind: RunnerKind::Personal { owner_principal },
            capabilities: BTreeSet::new(),
        })
    }

    pub fn with_capabilities<I, S>(mut self, caps: I) -> Result<Self, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        for raw in caps {
            self.capabilities.insert(validate_runner_cap_token(raw.as_ref())?);
        }
        Ok(self)
    }

    pub fn validated(&self) -> Result<(), String> {
        let _ = validate_runner_id(&self.runner_id)?;
        if let RunnerKind::Personal { ref owner_principal } = self.kind {
            let _ = validate_human_principal_strict(owner_principal)?;
        }
        for c in &self.capabilities {
            let _ = validate_runner_cap_token(c)?;
        }
        Ok(())
    }
}

/// Store-free descriptor of a candidate task being evaluated for runner claim eligibility.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskExecutionClaimCheck<'a> {
    pub store_uid: &'a str,
    pub task_id: &'a str,
    pub task_version: u64,
    pub tags: &'a [String],
    pub is_remote_shared_store: bool,
}

/// Local host receipt verifier verifying that the local owner explicitly approved
/// `(store_uid, task_id, task_version)` for `owner_principal`.
pub trait OwnerExecutionReceiptVerifier: Send + Sync {
    fn verify_owner_execution(
        &self,
        store_uid: &str,
        task_id: &str,
        task_version: u64,
        owner_principal: &str,
        now_ms: i64,
    ) -> Result<(), String>;
}

/// Structured fail-closed reason why a runner rejected claiming a task.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunnerRejectionReason {
    InvalidProfile(String),
    InvalidAffinity(String),
    MissingCapabilities(Vec<String>),
    OwnerTaskOnSharedRunner { owner_principal: String },
    SharedTaskOnPersonalRunner { runner_owner: String },
    ForeignOwnerTask { task_owner: String, runner_owner: String },
    MissingOrInvalidOwnerReceipt { owner_principal: String, detail: String },
}

impl fmt::Display for RunnerRejectionReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidProfile(msg) => write!(f, "invalid runner profile: {msg}"),
            Self::InvalidAffinity(msg) => write!(f, "invalid execution affinity: {msg}"),
            Self::MissingCapabilities(caps) => {
                write!(f, "runner missing required capabilities [{}]", caps.join(", "))
            }
            Self::OwnerTaskOnSharedRunner { owner_principal } => {
                write!(f, "shared runner cannot claim execution:owner:{owner_principal} task")
            }
            Self::SharedTaskOnPersonalRunner { runner_owner } => {
                write!(f, "personal runner ({runner_owner}) cannot claim execution:shared task")
            }
            Self::ForeignOwnerTask { task_owner, runner_owner } => write!(
                f,
                "personal runner ({runner_owner}) cannot claim task owned by {task_owner}"
            ),
            Self::MissingOrInvalidOwnerReceipt { owner_principal, detail } => write!(
                f,
                "personal runner ({owner_principal}) refused unapproved remote owner task: {detail}"
            ),
        }
    }
}

pub fn validate_runner_id(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed != raw || trimmed.len() > 128 || trimmed.starts_with('-') {
        return Err(format!("invalid runner_id '{raw}'"));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
    {
        return Err(format!("invalid runner_id '{raw}': disallowed character"));
    }
    Ok(trimmed.to_string())
}

#[cfg(any(not(feature = "store"), test))]
const RESERVED_MEMBER_IDS: &[&str] = &[
    "store", "system", "plugin", "agent", "role", "human", "owner", "local", "user", "you", "all",
    "personal", "team",
];

pub fn validate_human_principal_strict(raw: &str) -> Result<String, String> {
    let lower = raw.trim().to_ascii_lowercase();
    let Some(id) = lower.strip_prefix("human:") else {
        return Err(format!("invalid human principal '{raw}': expected 'human:<id>'"));
    };
    #[cfg(feature = "store")]
    {
        impromptu_core::state::validate_member_id(id)
            .map_err(|e| format!("invalid human principal '{raw}': {e}"))?;
    }
    #[cfg(not(feature = "store"))]
    {
        if id.is_empty()
            || id.len() > 24
            || id.contains("--")
            || RESERVED_MEMBER_IDS.contains(&id)
        {
            return Err(format!("invalid human principal '{raw}'"));
        }
        let bytes = id.as_bytes();
        if !bytes[0].is_ascii_lowercase() && !bytes[0].is_ascii_digit() {
            return Err(format!("invalid human principal '{raw}'"));
        }
        if !bytes[bytes.len() - 1].is_ascii_lowercase() && !bytes[bytes.len() - 1].is_ascii_digit()
        {
            return Err(format!("invalid human principal '{raw}'"));
        }
        if !bytes.iter().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        }) {
            return Err(format!("invalid human principal '{raw}'"));
        }
    }
    Ok(format!("human:{id}"))
}

pub(crate) fn validate_receipt_binding(
    store_uid: &str,
    task_id: &str,
    task_version: u64,
) -> Result<(), String> {
    for (label, raw) in [("store_uid", store_uid), ("task_id", task_id)] {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed != raw || trimmed.contains('\0') {
            return Err(format!(
                "invalid receipt {label}: must be non-empty, trimmed, and free of NUL bytes"
            ));
        }
    }
    if task_version == 0 {
        return Err("receipt task_version must be >= 1".into());
    }
    Ok(())
}

fn validate_runner_cap_token(raw: &str) -> Result<String, String> {
    let norm = raw.trim().to_ascii_lowercase();
    if norm.is_empty()
        || norm.len() > 64
        || !norm
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err(format!("invalid runner capability '{raw}'"));
    }
    Ok(norm)
}

/// Parses `execution:*` affinity tags from a task (`execution:shared` when omitted).
/// Fails closed on unknown `execution:*` values or multiple conflicting `execution:*` tags.
pub fn parse_execution_affinity(tags: &[String]) -> Result<ExecutionAffinity, String> {
    let mut found: Option<ExecutionAffinity> = None;
    for raw in tags {
        let lower = raw.trim().to_ascii_lowercase();
        if !lower.starts_with(TAG_PREFIX_EXECUTION) {
            continue;
        }
        let parsed = if lower == TAG_EXECUTION_SHARED {
            ExecutionAffinity::Shared
        } else if let Some(owner_raw) = lower.strip_prefix(TAG_PREFIX_EXECUTION_OWNER) {
            let owner_principal = validate_human_principal_strict(owner_raw)?;
            ExecutionAffinity::Owner { owner_principal }
        } else {
            return Err(format!("unsupported execution tag '{raw}'"));
        };
        if let Some(ref prev) = found {
            if prev != &parsed {
                return Err(format!("conflicting execution tags on task ('{raw}')"));
            }
        } else {
            found = Some(parsed);
        }
    }
    Ok(found.unwrap_or(ExecutionAffinity::Shared))
}

/// Extracts required `runner_cap:<cap>` capability tokens from task tags.
pub fn parse_required_runner_caps(tags: &[String]) -> Result<BTreeSet<String>, String> {
    let mut caps = BTreeSet::new();
    for raw in tags {
        let lower = raw.trim().to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix(TAG_PREFIX_RUNNER_CAP) {
            caps.insert(validate_runner_cap_token(rest)?);
        }
    }
    Ok(caps)
}

/// Evaluates whether `profile` is permitted to claim `task`, failing closed on mismatched
/// execution domain, missing capabilities, foreign owner tags, or missing/invalid local owner
/// execution receipt on `execution:owner:human:<id>`.
pub fn evaluate_runner_task_eligibility(
    profile: &RunnerExecutionProfile,
    task: &TaskExecutionClaimCheck<'_>,
    receipt_verifier: Option<&dyn OwnerExecutionReceiptVerifier>,
    now_ms: i64,
) -> Result<ExecutionAffinity, RunnerRejectionReason> {
    let _ = validate_runner_id(&profile.runner_id).map_err(RunnerRejectionReason::InvalidProfile)?;
    let norm_runner_owner = match &profile.kind {
        RunnerKind::Shared => None,
        RunnerKind::Personal { owner_principal } => Some(
            validate_human_principal_strict(owner_principal)
                .map_err(RunnerRejectionReason::InvalidProfile)?,
        ),
    };
    let norm_caps: BTreeSet<String> = profile
        .capabilities
        .iter()
        .map(|c| validate_runner_cap_token(c))
        .collect::<Result<_, _>>()
        .map_err(RunnerRejectionReason::InvalidProfile)?;
    let affinity =
        parse_execution_affinity(task.tags).map_err(RunnerRejectionReason::InvalidAffinity)?;
    let req_caps =
        parse_required_runner_caps(task.tags).map_err(RunnerRejectionReason::InvalidAffinity)?;
    let missing: Vec<String> = req_caps.difference(&norm_caps).cloned().collect();
    if !missing.is_empty() {
        return Err(RunnerRejectionReason::MissingCapabilities(missing));
    }

    match (&affinity, norm_runner_owner.as_deref()) {
        (ExecutionAffinity::Shared, None) => Ok(affinity),
        (ExecutionAffinity::Shared, Some(runner_owner)) => {
            Err(RunnerRejectionReason::SharedTaskOnPersonalRunner {
                runner_owner: runner_owner.to_string(),
            })
        }
        (ExecutionAffinity::Owner { owner_principal }, None) => {
            Err(RunnerRejectionReason::OwnerTaskOnSharedRunner {
                owner_principal: owner_principal.clone(),
            })
        }
        (ExecutionAffinity::Owner { owner_principal: task_owner }, Some(runner_owner)) => {
            if task_owner != runner_owner {
                return Err(RunnerRejectionReason::ForeignOwnerTask {
                    task_owner: task_owner.clone(),
                    runner_owner: runner_owner.to_string(),
                });
            }
            if task.is_remote_shared_store {
                if let Err(detail) =
                    validate_receipt_binding(task.store_uid, task.task_id, task.task_version)
                {
                    return Err(RunnerRejectionReason::MissingOrInvalidOwnerReceipt {
                        owner_principal: runner_owner.to_string(),
                        detail,
                    });
                }
                let Some(verifier) = receipt_verifier else {
                    return Err(RunnerRejectionReason::MissingOrInvalidOwnerReceipt {
                        owner_principal: runner_owner.to_string(),
                        detail: "no local owner receipt verifier configured".into(),
                    });
                };
                if let Err(detail) = verifier.verify_owner_execution(
                    task.store_uid,
                    task.task_id,
                    task.task_version,
                    runner_owner,
                    now_ms,
                ) {
                    return Err(RunnerRejectionReason::MissingOrInvalidOwnerReceipt {
                        owner_principal: runner_owner.to_string(),
                        detail,
                    });
                }
            }
            Ok(affinity)
        }
    }
}

impl HostPlacement {
    /// Checks runner execution eligibility (`execution:*`, `runner_cap:*`, and local owner receipt)
    /// before delegating to [`Self::select`].
    pub fn select_for_runner(
        &self,
        profile: &RunnerExecutionProfile,
        task: &TaskExecutionClaimCheck<'_>,
        receipt_verifier: Option<&dyn OwnerExecutionReceiptVerifier>,
        now_ms: i64,
        req: &PlacementRequest<'_>,
        state: &HostPlacementState,
    ) -> Result<PlacementDecision, String> {
        evaluate_runner_task_eligibility(profile, task, receipt_verifier, now_ms)
            .map_err(|e| e.to_string())?;
        self.select(req, state).map_err(|e| e.to_string())
    }
}

#[cfg(all(test, feature = "store"))]
mod reserved_member_id_parity_tests {
    #[test]
    fn mirrored_reserved_member_ids_match_store_policy() {
        assert_eq!(super::RESERVED_MEMBER_IDS, impromptu_core::state::RESERVED_MEMBER_IDS);
    }
}
