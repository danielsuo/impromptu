//! Branch-local cache-sticky virtual-model routing (`register_virtual_model` semantics) and
//! collision-free `(session, branch)`-keyed [`StateFn`] persistence (`models.virtual.<session>.<branch>`).
//!
//! Splits the logical model identifier recorded on the session tape (`models.active`,
//! `model_hint`, `TapeHeader.model`) from per-message physical route dispatch (`Message.model`),
//! governed by typed [`RouteReason`]s (`user` | `continuation` | `retry` | `direct`) and isolated
//! per [`BranchScope`] across `Context::fork`, `/fork`, `--fork`, and `--resume`.

use crate::router::{ActiveModelMeta, ModelRoute, RouteContext};
use impromptu_core::{state_get, Event, StateFn, StatePutFn};
use impromptu_turn::Message;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

pub use impromptu_store::{decode_scope_segment, encode_scope_segment};

pub const DEFAULT_SESSION_ID: &str = "default";
pub const DEFAULT_BRANCH_ID: &str = "main";

pub const STATE_MODELS_VIRTUAL_NS: &str = "models.virtual";
pub const STATE_MODELS_VIRTUAL_PREFIX: &str = "models.virtual.";
pub const STATE_MODELS_VIRTUAL_GLOB: &str = "models.virtual.*";
pub const STATE_MODELS_BRANCH: &str = "models.branch";
pub const STATE_TAPE_META: &str = "tape";

pub const EVENT_MODEL_FORK: &str = "model.fork";

fn non_empty(raw: &str) -> Option<&str> {
    let t = raw.trim();
    (!t.is_empty()).then_some(t)
}

/// Per-call routing reason governing prefix-cache stickiness and branch-state mutation when
/// resolving a virtual model to a physical [`ModelRoute`].
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum RouteReason {
    /// Fresh user turn prompt boundary.
    #[default]
    User,
    /// Mid-turn continuation (e.g. following tool execution results) where switching physical
    /// models would discard the warm KV prefix cache.
    Continuation,
    /// Retry of an in-flight step after a transient error or parked wake.
    Retry,
    /// Direct / side completion (e.g. `advisor` consultation or one-shot utility query) that must
    /// not disturb the active branch's sticky conversation route.
    Direct,
}

impl RouteReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Continuation => "continuation",
            Self::Retry => "retry",
            Self::Direct => "direct",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "user" => Ok(Self::User),
            "continuation" => Ok(Self::Continuation),
            "retry" => Ok(Self::Retry),
            "direct" => Ok(Self::Direct),
            other => Err(format!(
                "invalid route reason '{other}' (expected one of: user, continuation, retry, direct)"
            )),
        }
    }

    /// Returns `true` for mid-turn / retry reasons (`continuation`, `retry`) that default to
    /// pinning the branch's previously resolved healthy physical route.
    pub const fn is_cache_sticky(self) -> bool {
        matches!(self, Self::Continuation | Self::Retry)
    }

    /// Returns `true` when resolutions under this reason persist to the branch's virtual-model
    /// state by default (`true` for `user`/`continuation`/`retry`, `false` for `direct`).
    pub const fn persists_by_default(self) -> bool {
        !matches!(self, Self::Direct)
    }

    /// Classifies a `Turn` `model.call` step (`1`-indexed `step`, `0`-indexed `attempt`).
    pub const fn from_turn_step(step: u64, attempt: u32, has_tool_results: bool) -> Self {
        if attempt > 0 {
            Self::Retry
        } else if step > 1 || has_tool_results {
            Self::Continuation
        } else {
            Self::User
        }
    }

    /// Infers a [`RouteReason`] from conversation shape when invoked outside a `model.call` hook.
    pub fn infer_from_messages(messages: &[Message]) -> Self {
        if !messages.iter().any(|m| m.role != "system") {
            return Self::Direct;
        }
        if messages_have_tool_results(messages) {
            Self::Continuation
        } else {
            Self::User
        }
    }
}

/// Returns `true` when the latest non-system message reflects an in-turn tool/model continuation.
pub fn messages_have_tool_results(messages: &[Message]) -> bool {
    messages
        .iter()
        .rev()
        .find(|m| m.role != "system")
        .is_some_and(|m| !m.results.is_empty() || m.role == "tool" || m.role == "model")
}

impl fmt::Display for RouteReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Canonical `(session_id, branch_id)` key scoping branch-local virtual-model state.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
pub struct BranchScope {
    pub session_id: String,
    pub branch_id: String,
}

impl Default for BranchScope {
    fn default() -> Self {
        Self {
            session_id: DEFAULT_SESSION_ID.to_string(),
            branch_id: DEFAULT_BRANCH_ID.to_string(),
        }
    }
}

impl BranchScope {
    pub fn new(session_id: impl Into<String>, branch_id: impl Into<String>) -> Self {
        let s = session_id.into();
        let b = branch_id.into();
        Self {
            session_id: non_empty(&s).unwrap_or(DEFAULT_SESSION_ID).to_string(),
            branch_id: non_empty(&b).unwrap_or(DEFAULT_BRANCH_ID).to_string(),
        }
    }

    pub fn root(session_id: impl Into<String>) -> Self {
        Self::new(session_id, DEFAULT_BRANCH_ID)
    }

    pub fn is_default(&self) -> bool {
        self.session_id == DEFAULT_SESSION_ID && self.branch_id == DEFAULT_BRANCH_ID
    }

    /// Collision-free `StateFn` key `models.virtual.<encode(session_id)>.<encode(branch_id)>`.
    pub fn state_key(&self) -> String {
        format!(
            "{STATE_MODELS_VIRTUAL_PREFIX}{}.{}",
            encode_scope_segment(&self.session_id),
            encode_scope_segment(&self.branch_id),
        )
    }

    /// Inverse of [`Self::state_key`].
    pub fn from_state_key(key: &str) -> Option<Self> {
        let rest = key.strip_prefix(STATE_MODELS_VIRTUAL_PREFIX)?;
        let (enc_s, enc_b) = rest.split_once('.')?;
        if enc_b.contains('.') {
            return None;
        }
        let session_id = decode_scope_segment(enc_s)?;
        let branch_id = decode_scope_segment(enc_b)?;
        Some(Self { session_id, branch_id })
    }
}

/// Convenience helper returning `models.virtual.<encode(session_id)>.<encode(branch_id)>`.
pub fn virtual_model_state_key(session_id: &str, branch_id: &str) -> String {
    BranchScope::new(session_id, branch_id).state_key()
}

/// Convenience helper parsing `models.virtual.<encode(session_id)>.<encode(branch_id)>`.
pub fn parse_virtual_model_state_key(key: &str) -> Option<BranchScope> {
    BranchScope::from_state_key(key)
}

/// Prefix-cache stickiness discipline applied by [`crate::ModelRouter`] around a virtual model's
/// [`VirtualModelResolver`].
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum StickyPolicy {
    /// Pin the branch's resolved healthy physical route on `continuation` and `retry`; re-evaluate
    /// the resolver on fresh `user` prompts and `direct` calls (`direct` leaves branch state intact).
    #[default]
    TurnSticky,
    /// Pin the branch's resolved healthy physical route across `user`, `continuation`, and `retry`
    /// while eligible/uncooled (cross-turn prefix-cache affinity across the branch and `--resume`);
    /// `direct` still resolves without mutating branch state.
    BranchSticky,
    /// Invoke the resolver on every [`RouteReason`] with the current [`VirtualModelState`] so the
    /// resolver controls stickiness directly (`direct` still defaults to non-persisting).
    ResolverControlled,
}

impl StickyPolicy {
    pub const fn pins_reason(self, reason: RouteReason) -> bool {
        match self {
            Self::TurnSticky => reason.is_cache_sticky(),
            Self::BranchSticky => matches!(
                reason,
                RouteReason::User | RouteReason::Continuation | RouteReason::Retry
            ),
            Self::ResolverControlled => false,
        }
    }
}

/// Persisted per-virtual-model state within a single [`BranchScope`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VirtualModelState {
    pub logical_model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_reason: Option<RouteReason>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub custom: Value,
    pub dispatches: u64,
    pub updated_at_ms: u64,
}

/// Persisted branch-local virtual-model record stored at
/// `state["models.virtual.<encode(session_id)>.<encode(branch_id)>"]`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BranchVirtualState {
    pub scope: BranchScope,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_scope: Option<BranchScope>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logical_model: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub entries: BTreeMap<String, VirtualModelState>,
    #[serde(default)]
    pub revision: u64,
    pub updated_at_ms: u64,
}

impl BranchVirtualState {
    pub fn new(scope: BranchScope) -> Self {
        Self { scope, ..Default::default() }
    }

    /// Deep-clones this branch's logical selection and per-virtual-model sticky/custom state into
    /// an isolated child [`BranchScope`], recording `parent_scope` without mutating `self`.
    pub fn fork_to(&self, child_scope: BranchScope, now_ms: u64) -> Self {
        Self {
            scope: child_scope,
            parent_scope: Some(self.scope.clone()),
            logical_model: self.logical_model.clone(),
            entries: self.entries.clone(),
            revision: 0,
            updated_at_ms: now_ms,
        }
    }

    pub fn entry(&self, logical_id: &str) -> Option<&VirtualModelState> {
        self.entries.get(logical_id)
    }
}

/// Active branch pointer written at `state["models.branch"]` so in-session `/fork` and
/// `Context::fork` scopes survive across turns and override an unchanged parent `state["tape"]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ActiveBranchRecord {
    pub scope: BranchScope,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_scope: Option<BranchScope>,
    /// The `state["tape"]` scope that was active when this record was pinned; if `state["tape"]`
    /// subsequently changes (e.g. `--resume`, `--fork`, or `tape/rewind`), the new tape scope wins.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tape_scope: Option<BranchScope>,
    pub fork_count: u64,
}

/// Resolved active `(session, branch)` lineage derived from `state["tape"]` and
/// `state["models.branch"]`.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedBranchLineage {
    pub scope: BranchScope,
    pub parent_scope: Option<BranchScope>,
    pub tape_scope: Option<BranchScope>,
    /// Optional fork-point [`BranchVirtualState`] captured by `plugins/tape/` at `parent_node_id`.
    pub fork_seed: Option<BranchVirtualState>,
}

/// Per-dispatch input passed to [`VirtualModelResolver::resolve`].
pub struct VirtualResolveInput<'a> {
    pub logical_model: &'a str,
    pub reason: RouteReason,
    pub scope: &'a BranchScope,
    pub state: &'a VirtualModelState,
    pub messages: &'a [Message],
    pub tools: &'a [Value],
    pub routes: &'a [ModelRoute],
    pub route_ctx: &'a RouteContext,
}

/// Physical dispatch decision and optional branch-local state update returned by a
/// [`VirtualModelResolver`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VirtualResolution {
    /// Ordered concrete physical route IDs (primary first, then pre-first-chunk 429 fallbacks).
    pub candidates: Vec<String>,
    /// Optional replacement for [`VirtualModelState::custom`] on the current branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom: Option<Value>,
    /// Explicit persistence override (`None` applies [`RouteReason::persists_by_default`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persist: Option<bool>,
}

impl VirtualResolution {
    pub fn model(id: impl Into<String>) -> Self {
        Self { candidates: vec![id.into()], custom: None, persist: None }
    }

    pub fn candidates<I, S>(ids: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            candidates: ids.into_iter().map(Into::into).collect(),
            custom: None,
            persist: None,
        }
    }

    pub fn with_state(mut self, custom: Value) -> Self {
        self.custom = Some(custom);
        self
    }

    pub fn with_persist(mut self, persist: bool) -> Self {
        self.persist = Some(persist);
        self
    }
}

/// Dynamic physical-model resolver registered for a logical virtual model ID via
/// [`crate::ModelRouter::register_virtual_model`].
pub trait VirtualModelResolver: Send + Sync {
    fn resolve(&self, input: &VirtualResolveInput<'_>) -> Result<VirtualResolution, String>;
}

impl<F> VirtualModelResolver for F
where
    F: Fn(&VirtualResolveInput<'_>) -> Result<VirtualResolution, String> + Send + Sync,
{
    fn resolve(&self, input: &VirtualResolveInput<'_>) -> Result<VirtualResolution, String> {
        (self)(input)
    }
}

fn default_branch_sticky() -> StickyPolicy {
    StickyPolicy::BranchSticky
}

/// Deterministic FNV-1a 64-bit hash used to shard equal-tier peer pool slots across sessions.
fn fnv1a_hash(s: &str) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    for &b in s.as_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Rotates only the leading equal-tier peer slice `candidates[..n]` (`n = shard_count` clamped to
/// `1..=candidates.len()`) deterministically by `scope.session_id`, leaving any lower-tier tail
/// fallbacks (`candidates[n..]`) strictly after the sharded peer tier.
pub fn shard_candidates_for_scope(
    candidates: &[String],
    scope: &BranchScope,
    shard_count: Option<usize>,
) -> Vec<String> {
    if candidates.len() <= 1 {
        return candidates.to_vec();
    }
    let n = shard_count.unwrap_or(candidates.len()).clamp(1, candidates.len());
    if n <= 1 {
        return candidates.to_vec();
    }
    let offset = (fnv1a_hash(&scope.session_id) as usize) % n;
    let mut out = Vec::with_capacity(candidates.len());
    out.extend(candidates[offset..n].iter().cloned());
    out.extend(candidates[..offset].iter().cloned());
    out.extend(candidates[n..].iter().cloned());
    out
}

/// Registration descriptor for a logical virtual model on [`crate::ModelRouter`].
#[derive(Clone)]
pub struct VirtualModelSpec {
    pub id: String,
    pub resolver: Arc<dyn VirtualModelResolver>,
    pub sticky: StickyPolicy,
    pub context_tokens: Option<u64>,
    pub tags: Vec<String>,
    pub initial_state: Value,
}

impl VirtualModelSpec {
    pub fn new(id: impl Into<String>, resolver: Arc<dyn VirtualModelResolver>) -> Self {
        Self {
            id: id.into().trim().to_string(),
            resolver,
            sticky: StickyPolicy::TurnSticky,
            context_tokens: None,
            tags: Vec::new(),
            initial_state: Value::Null,
        }
    }

    pub fn from_fn<F>(id: impl Into<String>, resolver: F) -> Self
    where
        F: Fn(&VirtualResolveInput<'_>) -> Result<VirtualResolution, String>
            + Send
            + Sync
            + 'static,
    {
        Self::new(id, Arc::new(resolver))
    }

    /// Registers a cache-sticky ordered candidate pool under logical ID `id`.
    pub fn sticky_candidates<I, S>(id: impl Into<String>, candidates: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let ordered: Vec<String> = candidates
            .into_iter()
            .map(|s| s.into().trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        Self::from_fn(id, move |_inp| Ok(VirtualResolution::candidates(ordered.clone())))
            .with_sticky(StickyPolicy::BranchSticky)
    }

    /// Registers a branch-sticky candidate pool whose top `shard_count` equal-tier peer slots are
    /// deterministically sharded across `scope.session_id` while keeping any tail fallbacks in
    /// order behind the sharded peer tier.
    pub fn sharded_sticky_candidates<I, S>(
        id: impl Into<String>,
        candidates: I,
        shard_count: Option<usize>,
    ) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let ordered: Vec<String> = candidates
            .into_iter()
            .map(|s| s.into().trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        Self::from_fn(id, move |inp| {
            Ok(VirtualResolution::candidates(shard_candidates_for_scope(
                &ordered,
                inp.scope,
                shard_count,
            )))
        })
        .with_sticky(StickyPolicy::BranchSticky)
    }

    pub fn with_sticky(mut self, sticky: StickyPolicy) -> Self {
        self.sticky = sticky;
        self
    }

    pub fn with_context_tokens(mut self, tokens: u64) -> Self {
        self.context_tokens = Some(tokens);
        self
    }

    pub fn with_tags<I, S>(mut self, tags: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.tags = tags.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_initial_state(mut self, state: Value) -> Self {
        self.initial_state = state;
        self
    }

    pub fn to_active_meta(
        &self,
        previous_model: Option<String>,
        reason: impl Into<String>,
        now_ms: u64,
    ) -> ActiveModelMeta {
        ActiveModelMeta {
            model: self.id.clone(),
            previous_model,
            context_tokens: self.context_tokens,
            cost_per_million_tokens: None,
            tags: self.tags.clone(),
            reason: reason.into(),
            updated_at_ms: now_ms,
            scope: None,
        }
    }
}

/// Declarative TOML/JSON configuration entry for `[[models.virtual]]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct DeclarativeVirtualModel {
    pub id: String,
    pub candidates: Vec<String>,
    #[serde(default = "default_branch_sticky")]
    pub sticky: StickyPolicy,
    /// When `true`, shard the leading equal-tier peer slots (`shard_count`, or all candidates if
    /// omitted) across `scope.session_id` while staying `BranchSticky` within each branch/tape.
    #[serde(default)]
    pub sharded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shard_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub initial_state: Value,
}

impl Default for DeclarativeVirtualModel {
    fn default() -> Self {
        Self {
            id: String::new(),
            candidates: Vec::new(),
            sticky: StickyPolicy::BranchSticky,
            sharded: false,
            shard_count: None,
            context_tokens: None,
            tags: Vec::new(),
            initial_state: Value::Null,
        }
    }
}

impl DeclarativeVirtualModel {
    pub fn ordered_candidates_for_scope(&self, scope: &BranchScope) -> Vec<String> {
        if self.sharded {
            shard_candidates_for_scope(&self.candidates, scope, self.shard_count)
        } else {
            self.candidates.clone()
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        let id = self.id.trim();
        if id.is_empty() {
            return Err("virtual model 'id' must not be empty".into());
        }
        let clean: Vec<&str> =
            self.candidates.iter().filter_map(|c| non_empty(c.as_str())).collect();
        if clean.is_empty() {
            return Err(format!("virtual model '{id}' requires at least one candidate"));
        }
        if matches!(self.shard_count, Some(0)) {
            return Err(format!("virtual model '{id}': shard_count must be >= 1"));
        }
        Ok(())
    }

    pub fn into_spec(self) -> Result<VirtualModelSpec, String> {
        self.validate()?;
        let mut spec = if self.sharded {
            VirtualModelSpec::sharded_sticky_candidates(&self.id, self.candidates, self.shard_count)
        } else {
            VirtualModelSpec::sticky_candidates(&self.id, self.candidates)
        }
        .with_sticky(self.sticky);
        if let Some(ct) = self.context_tokens {
            spec = spec.with_context_tokens(ct);
        }
        if !self.tags.is_empty() {
            spec = spec.with_tags(self.tags);
        }
        if !self.initial_state.is_null() {
            spec = spec.with_initial_state(self.initial_state);
        }
        Ok(spec)
    }
}

/// Loads and validates `[[models.virtual]]` declarations from `config_path`.
///
/// Returns an empty map when `config_path` does not exist or omits `[models]`, and propagates
/// read, parse, and validation errors without silently falling back to defaults.
pub fn load_declarative_virtual_models(
    config_path: &std::path::Path,
) -> Result<BTreeMap<String, DeclarativeVirtualModel>, String> {
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct ModelsVirtualSection {
        #[serde(default, rename = "virtual")]
        virtual_models: Vec<DeclarativeVirtualModel>,
    }
    let section: ModelsVirtualSection =
        impromptu_core::config::try_load_config_section(config_path, "models")?;
    let mut out = BTreeMap::new();
    for mut vm in section.virtual_models {
        vm.validate()?;
        let id = vm.id.trim().to_string();
        vm.id = id.clone();
        out.insert(id, vm);
    }
    Ok(out)
}

/// Reads `BranchVirtualState` for `scope` from `StateFn`.
pub async fn load_branch_virtual_state(
    state: &Option<StateFn>,
    scope: &BranchScope,
) -> Result<Option<BranchVirtualState>, String> {
    let Some(raw) = state_get(state, &scope.state_key()).await? else {
        return Ok(None);
    };
    let mut parsed: BranchVirtualState = serde_json::from_value(raw)
        .map_err(|e| format!("invalid branch virtual-model state for {}: {e}", scope.state_key()))?;
    parsed.scope = scope.clone();
    Ok(Some(parsed))
}

/// Writes `BranchVirtualState` to `state["models.virtual.<session>.<branch>"]` via `StatePutFn`.
pub async fn save_branch_virtual_state(
    state_put: &Option<StatePutFn>,
    branch: &BranchVirtualState,
) -> Result<(), String> {
    let Some(put) = state_put.as_ref() else {
        return Ok(());
    };
    let encoded = serde_json::to_value(branch)
        .map_err(|e| format!("serialize branch virtual-model state: {e}"))?;
    let mut patch = BTreeMap::new();
    patch.insert(branch.scope.state_key(), Some(encoded));
    put(patch).await
}

/// Clones `parent`'s persisted [`BranchVirtualState`] into `child`'s distinct
/// `models.virtual.<session>.<branch>` key without mutating `parent`.
pub async fn fork_branch_virtual_state(
    state: &Option<StateFn>,
    state_put: &Option<StatePutFn>,
    parent: &BranchScope,
    child: &BranchScope,
    now_ms: u64,
) -> Result<BranchVirtualState, String> {
    if parent == child {
        return Err(format!(
            "cannot fork branch ('{}', '{}') onto itself",
            parent.session_id, parent.branch_id
        ));
    }
    let forked = match load_branch_virtual_state(state, parent).await? {
        Some(base) => base.fork_to(child.clone(), now_ms),
        None => BranchVirtualState {
            scope: child.clone(),
            parent_scope: Some(parent.clone()),
            logical_model: None,
            entries: BTreeMap::new(),
            revision: 0,
            updated_at_ms: now_ms,
        },
    };
    save_branch_virtual_state(state_put, &forked).await?;
    Ok(forked)
}

fn extract_fork_seed(tape_val: &Value, scope: &BranchScope) -> Option<BranchVirtualState> {
    let raw = tape_val.get("fork_state")?.get(scope.state_key())?;
    let mut parsed = serde_json::from_value::<BranchVirtualState>(raw.clone()).ok()?;
    parsed.scope = scope.clone();
    Some(parsed)
}

fn parse_tape_lineage(val: &Value) -> Option<(ResolvedBranchLineage, bool)> {
    let sid = val.get("session_id").and_then(Value::as_str).and_then(non_empty)?;
    let bid = val
        .get("branch_id")
        .and_then(Value::as_str)
        .and_then(non_empty)
        .unwrap_or(DEFAULT_BRANCH_ID);
    let scope = BranchScope::new(sid, bid);
    let base_parent = match (
        val.get("parent_session_id").and_then(Value::as_str).and_then(non_empty),
        val.get("parent_branch_id").and_then(Value::as_str).and_then(non_empty),
    ) {
        (Some(ps), Some(pb)) => Some(BranchScope::new(ps, pb)),
        _ => None,
    };
    // If the anchored fork node was recorded while an in-session `/fork` (`models.branch`)
    // overlay was active on `base_parent`, seed from that overlay scope's fork-point snapshot.
    let overlay_parent = base_parent.as_ref().and_then(|bp| {
        let raw_br = val.get("fork_state")?.get(STATE_MODELS_BRANCH)?;
        let rec = serde_json::from_value::<ActiveBranchRecord>(raw_br.clone()).ok()?;
        (rec.tape_scope.as_ref() == Some(bp) && &rec.scope != bp).then_some(rec.scope)
    });
    let from_overlay = overlay_parent.is_some();
    let parent_scope = overlay_parent.or(base_parent);
    let fork_seed = parent_scope.as_ref().and_then(|ps| extract_fork_seed(val, ps));
    Some((
        ResolvedBranchLineage {
            tape_scope: Some(scope.clone()),
            scope,
            parent_scope,
            fork_seed,
        },
        from_overlay,
    ))
}

/// Resolves the active [`ResolvedBranchLineage`] from `state["tape"]` and
/// `state["models.branch"]`, honoring explicit in-session `/fork` overrides while allowing new
/// `Tape` opens (`--resume`, `--fork`, in-tape fork, `tape/rewind`) to advance the branch scope.
pub async fn resolve_branch_lineage_from_state(
    state: &Option<StateFn>,
) -> Result<Option<ResolvedBranchLineage>, String> {
    let tape_raw = state_get(state, STATE_TAPE_META).await?;
    let tape_lin = tape_raw.as_ref().and_then(parse_tape_lineage);
    let branch_rec = match state_get(state, STATE_MODELS_BRANCH).await? {
        Some(v) => Some(
            serde_json::from_value::<ActiveBranchRecord>(v)
                .map_err(|e| format!("invalid '{STATE_MODELS_BRANCH}' state: {e}"))?,
        ),
        None => None,
    };

    match (tape_lin, branch_rec) {
        (Some((mut tl, from_overlay)), Some(br)) => {
            if br.tape_scope == tl.tape_scope {
                let fork_seed = if br.parent_scope == tl.parent_scope {
                    tl.fork_seed
                } else {
                    None
                };
                Ok(Some(ResolvedBranchLineage {
                    scope: br.scope,
                    parent_scope: br.parent_scope,
                    tape_scope: tl.tape_scope,
                    fork_seed,
                }))
            } else if !from_overlay
                && br.tape_scope.is_some()
                && br.tape_scope == tl.parent_scope
                && (tl.fork_seed.is_none()
                    || tape_raw
                        .as_ref()
                        .and_then(|v| extract_fork_seed(v, &br.scope))
                        .is_some())
            {
                let ov_seed = tape_raw.as_ref().and_then(|v| extract_fork_seed(v, &br.scope));
                tl.parent_scope = Some(br.scope);
                tl.fork_seed = ov_seed;
                Ok(Some(tl))
            } else {
                Ok(Some(tl))
            }
        }
        (Some((tl, _)), None) => Ok(Some(tl)),
        (None, Some(br)) => Ok(Some(ResolvedBranchLineage {
            scope: br.scope,
            parent_scope: br.parent_scope,
            tape_scope: None,
            fork_seed: None,
        })),
        (None, None) => Ok(None),
    }
}

/// Validated target transition for [`EVENT_MODEL_FORK`] shared by in-process `Models` and OOP
/// `impromptu-models`.
#[derive(Debug, Clone)]
pub struct PlannedModelFork {
    pub parent_scope: BranchScope,
    pub child_scope: BranchScope,
    pub branch_rec: ActiveBranchRecord,
}

/// Resolves and validates a [`EVENT_MODEL_FORK`] payload against `state`, rejecting self-forks and
/// colliding child branches (unless `allow_existing == true`) and allocating a collision-free
/// `<parent>-fork-<N>` branch name when `branch_id` is omitted.
pub async fn plan_model_fork(
    state: &Option<StateFn>,
    payload: &Value,
    fallback_parent: Option<BranchScope>,
    mut alloc_branch_id: impl FnMut(&BranchScope, u64) -> String,
) -> Result<PlannedModelFork, String> {
    let prev_rec: Option<ActiveBranchRecord> = match state_get(state, STATE_MODELS_BRANCH).await? {
        Some(v) => Some(
            serde_json::from_value(v)
                .map_err(|e| format!("invalid '{STATE_MODELS_BRANCH}' state: {e}"))?,
        ),
        None => None,
    };
    let next_count = prev_rec.as_ref().map_or(1, |r| r.fork_count.saturating_add(1));
    let lineage = resolve_branch_lineage_from_state(state).await?;
    let tape_scope = lineage.as_ref().and_then(|l| l.tape_scope.clone());
    let parent_scope = match lineage {
        Some(lin) => lin.scope,
        None => fallback_parent.unwrap_or_default(),
    };
    let req_session = payload["session_id"]
        .as_str()
        .and_then(non_empty)
        .map(String::from)
        .unwrap_or_else(|| parent_scope.session_id.clone());
    let explicit_branch = payload["branch_id"].as_str().and_then(non_empty).map(String::from);
    let child_scope = match explicit_branch {
        Some(bid) => {
            let candidate = BranchScope::new(req_session, bid);
            if candidate == parent_scope {
                return Err(format!(
                    "model.fork target branch '{}' matches active branch",
                    candidate.branch_id
                ));
            }
            let allow_existing = payload["allow_existing"].as_bool().unwrap_or(false);
            if !allow_existing && load_branch_virtual_state(state, &candidate).await?.is_some() {
                return Err(format!(
                    "model.fork target branch '{}/{}' already exists",
                    candidate.session_id, candidate.branch_id
                ));
            }
            candidate
        }
        None => {
            let mut idx = next_count;
            loop {
                let candidate =
                    BranchScope::new(&req_session, alloc_branch_id(&parent_scope, idx));
                if candidate != parent_scope
                    && load_branch_virtual_state(state, &candidate).await?.is_none()
                {
                    break candidate;
                }
                idx = idx.saturating_add(1);
            }
        }
    };
    let branch_rec = ActiveBranchRecord {
        scope: child_scope.clone(),
        parent_scope: Some(parent_scope.clone()),
        tape_scope,
        fork_count: next_count,
    };
    Ok(PlannedModelFork { parent_scope, child_scope, branch_rec })
}

/// Constructs a high-priority non-turn [`EVENT_MODEL_FORK`] event forking the active branch's
/// virtual-model state into a fresh isolated child branch (preserving parent branch state).
pub fn model_fork_event(
    branch_id: Option<String>,
    session_id: Option<String>,
    reason: impl Into<String>,
) -> Event {
    let mut pl = json!({
        "reason": reason.into(),
        "turn": false,
    });
    if let Some(b) = branch_id.as_deref().and_then(non_empty) {
        pl["branch_id"] = json!(b);
    }
    if let Some(s) = session_id.as_deref().and_then(non_empty) {
        pl["session_id"] = json!(s);
    }
    Event::new(EVENT_MODEL_FORK, pl).with_priority(1)
}

/// Parses an in-session `/fork [branch_id]` slash command into a [`model_fork_event`].
pub fn parse_fork_slash_command(input: &str) -> Option<Event> {
    let trimmed = input.trim();
    let rest = trimmed.strip_prefix("/fork")?;
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let branch_id = non_empty(rest).map(String::from);
    Some(model_fork_event(branch_id, None, "slash_command"))
}
