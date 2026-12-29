//! Additive [`ModelRouter`] (`impl impromptu_core::agent::Model`) combinator owning lock-free active
//! route selection & hot-swap ([`ArcSwap`]), extensible quota/cost/task routing
//! ([`RouteSelector`], [`RouteStrategy`]), in-call pre-first-chunk `429`/overload failover with
//! shared `quota.mark.*` writes, active model metadata persistence/reload ([`ActiveModelMeta`]),
//! cross-model history boundary annotation, and [`CancellationToken`] first-token
//! hedged stream racing.

use crate::policy::{
    classify_quota_error_str, clear_shared_quota_mark_as, is_content_safety_block_str,
    now_epoch_ms, persist_active_model_meta, read_shared_quota_marks, write_shared_quota_mark_as,
    QuotaMark, DEFAULT_MAX_QUOTA_COOLDOWN_MS, DEFAULT_QUOTA_COOLDOWN_MS, STATE_MODELS_ACTIVE,
};
use crate::virtual_model::{
    branch_scope_state_key, load_branch_virtual_state, resolve_branch_lineage_from_state,
    save_branch_virtual_state, sticky_policy_pins_reason, BranchScope, BranchVirtualState,
    RouteReason, VirtualModelSpec, VirtualModelState, VirtualResolveInput,
};
use arc_swap::ArcSwap;
use impromptu_core::agent::{
    ChunkSink, Message, Model, ModelReply, ReasoningEffort, StreamChunk,
};
use impromptu_core::{state_get, RefFut, StateFn, StatePutFn};

/// Returns the index in `messages` of the last assistant/model [`Message`] produced by a model
/// different from `target_model`.
pub fn last_cross_model_boundary_index(messages: &[Message], target_model: &str) -> Option<usize> {
    let target = target_model.trim();
    if target.is_empty() {
        return None;
    }
    messages.iter().rposition(|m| {
        matches!(m.role.as_str(), "model" | "assistant")
            && m.model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_some_and(|producer| !producer.eq_ignore_ascii_case(target))
    })
}
use impromptu_core::state::{Caller, StoreBackend};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

static NEXT_ROUTER_INSTANCE_ID: AtomicU64 = AtomicU64::new(1);

/// Persisted active model metadata written to `state["models.active"]` (and mirrored into
/// `state["model_hint"]`) on route initialization and hot-swap.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ActiveModelMeta {
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_per_million_tokens: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
    pub updated_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<BranchScope>,
}

/// One candidate route registered inside a [`ModelRouter`].
#[derive(Clone)]
pub struct ModelRoute {
    pub id: String,
    pub model: Arc<dyn Model>,
    pub priority: i32,
    pub cost_per_million_tokens: Option<f64>,
    pub context_tokens: Option<u64>,
    pub tags: Vec<String>,
}

impl ModelRoute {
    pub fn new(id: impl Into<String>, model: Arc<dyn Model>) -> Self {
        Self {
            id: id.into(),
            model,
            priority: 0,
            cost_per_million_tokens: None,
            context_tokens: None,
            tags: Vec::new(),
        }
    }

    pub fn with_priority(mut self, priority: i32) -> Self {
        self.priority = priority;
        self
    }

    pub fn with_cost_per_million(mut self, cost: f64) -> Self {
        self.cost_per_million_tokens = Some(cost);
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

    pub fn has_tag(&self, tag: &str) -> bool {
        self.tags.iter().any(|t| t.eq_ignore_ascii_case(tag.trim()))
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
            cost_per_million_tokens: self.cost_per_million_tokens,
            tags: self.tags.clone(),
            reason: reason.into(),
            updated_at_ms: now_ms,
            scope: None,
        }
    }
}

/// Per-call context inspected by [`RouteSelector`] implementations for quota, cost, and task routing.
#[derive(Debug, Clone, Default)]
pub struct RouteContext {
    pub now_ms: u64,
    pub reason: RouteReason,
    pub marks: BTreeMap<String, QuotaMark>,
    pub task_tag: Option<String>,
    pub max_cost_per_million: Option<f64>,
    pub has_tool_results: bool,
    pub message_count: usize,
    pub tool_count: usize,
    pub estimated_chars: usize,
}

impl RouteContext {
    pub fn from_call(
        messages: &[Message],
        tools: &[Value],
        marks: BTreeMap<String, QuotaMark>,
        now_ms: u64,
        task_tag: Option<String>,
        max_cost_per_million: Option<f64>,
    ) -> Self {
        let has_tool_results = messages.last().is_some_and(|m| !m.results.is_empty());
        let estimated_chars = messages
            .iter()
            .map(|m| m.content.len() + m.thought.len() + m.calls.len() * 64 + m.results.len() * 64)
            .sum();
        Self {
            now_ms,
            reason: RouteReason::infer_from_messages(messages),
            marks,
            task_tag,
            max_cost_per_million,
            has_tool_results,
            message_count: messages.len(),
            tool_count: tools.len(),
            estimated_chars,
        }
    }

    pub fn with_reason(mut self, reason: RouteReason) -> Self {
        self.reason = reason;
        self
    }

    pub fn is_cooled(&self, model_id: &str) -> bool {
        self.marks.get(model_id).is_some_and(|m| m.is_active(self.now_ms))
    }
}

/// Extensible route-ranking interface returning candidate indices in descending preference order.
pub trait RouteSelector: Send + Sync {
    fn rank(
        &self,
        routes: &[ModelRoute],
        active_id: Option<&str>,
        ctx: &RouteContext,
    ) -> Vec<usize>;
}

/// Built-in route selection strategies covering pinned hot-swap, quota-aware priority failover,
/// cost ceilings / lowest-cost optimization, and task-tag / turn-phase selection.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RouteStrategy {
    /// Prefer the pinned active route (when healthy), falling back by `(priority, index)`.
    #[default]
    ActiveFirst,
    /// Prefer the lowest-cost healthy route within optional `max_cost_per_million`.
    LowestCost {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_cost_per_million: Option<f64>,
    },
    /// Prefer healthy routes carrying the active task tag (or `tool_followup_tag` after tool
    /// results, else `default_tag`), falling back to remaining healthy routes by priority.
    TaskTag {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default_tag: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_followup_tag: Option<String>,
    },
}

fn cost_within(route: &ModelRoute, ceiling: Option<f64>) -> bool {
    match (route.cost_per_million_tokens, ceiling) {
        (Some(c), Some(max)) => c <= max,
        (None, Some(_)) => true,
        (_, None) => true,
    }
}

impl RouteSelector for RouteStrategy {
    fn rank(
        &self,
        routes: &[ModelRoute],
        active_id: Option<&str>,
        ctx: &RouteContext,
    ) -> Vec<usize> {
        let ceiling = match self {
            Self::LowestCost { max_cost_per_million } => {
                ctx.max_cost_per_million.or(*max_cost_per_million)
            }
            _ => ctx.max_cost_per_million,
        };
        let mut idxs: Vec<usize> = (0..routes.len())
            .filter(|&i| !ctx.is_cooled(&routes[i].id) && cost_within(&routes[i], ceiling))
            .collect();
        match self {
            Self::ActiveFirst => {
                idxs.sort_by_key(|&i| {
                    let is_active = active_id.is_some_and(|a| routes[i].id == a);
                    (!is_active, routes[i].priority, i)
                });
            }
            Self::LowestCost { .. } => {
                idxs.sort_by(|&a, &b| {
                    let ca = routes[a].cost_per_million_tokens.unwrap_or(f64::INFINITY);
                    let cb = routes[b].cost_per_million_tokens.unwrap_or(f64::INFINITY);
                    ca.total_cmp(&cb)
                        .then_with(|| routes[a].priority.cmp(&routes[b].priority))
                        .then_with(|| a.cmp(&b))
                });
            }
            Self::TaskTag { default_tag, tool_followup_tag } => {
                let desired = ctx
                    .task_tag
                    .as_deref()
                    .or(if ctx.has_tool_results { tool_followup_tag.as_deref() } else { None })
                    .or(default_tag.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                idxs.sort_by_key(|&i| {
                    let tag_hit = desired.is_some_and(|t| routes[i].has_tag(t));
                    let is_active = active_id.is_some_and(|a| routes[i].id == a);
                    (!tag_hit, !is_active, routes[i].priority, i)
                });
            }
        }
        idxs
    }
}

/// First-token hedged racing configuration for [`ModelRouter`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HedgeConfig {
    /// Stagger delay before spawning each additional candidate when no leg has emitted a chunk yet.
    pub delay: Duration,
    /// Maximum concurrent in-flight legs (`>= 2`).
    pub max_parallel: usize,
}

impl HedgeConfig {
    pub fn new(delay: Duration, max_parallel: usize) -> Self {
        Self { delay, max_parallel: max_parallel.max(2) }
    }
}

#[derive(Clone)]
struct RouterSnapshot {
    routes: Vec<ModelRoute>,
    virtual_models: BTreeMap<String, VirtualModelSpec>,
    active_id: Option<String>,
    strategy: RouteStrategy,
    custom_selector: Option<Arc<dyn RouteSelector>>,
    hedge: Option<HedgeConfig>,
    task_tag: Option<String>,
    max_cost_per_million: Option<f64>,
    failover_on_rate_limit: bool,
    default_cooldown_ms: u64,
    max_cooldown_ms: u64,
}

impl Default for RouterSnapshot {
    fn default() -> Self {
        Self {
            routes: Vec::new(),
            virtual_models: BTreeMap::new(),
            active_id: None,
            strategy: RouteStrategy::ActiveFirst,
            custom_selector: None,
            hedge: None,
            task_tag: None,
            max_cost_per_million: None,
            failover_on_rate_limit: true,
            default_cooldown_ms: DEFAULT_QUOTA_COOLDOWN_MS,
            max_cooldown_ms: DEFAULT_MAX_QUOTA_COOLDOWN_MS,
        }
    }
}

#[derive(Debug, Clone)]
struct InFlightVirtualAttempt {
    primary_model: String,
    pending_custom: Option<Value>,
    fingerprint: u64,
    failed: bool,
}

#[derive(Debug, Default)]
struct VirtualRuntime {
    scope: BranchScope,
    parent_scope: Option<BranchScope>,
    fork_seed: Option<BranchVirtualState>,
    last_tape_scope: Option<BranchScope>,
    hydrated_scope: Option<BranchScope>,
    pending_reason: Option<RouteReason>,
    branch_cache: BTreeMap<BranchScope, BranchVirtualState>,
    dirty_branches: BTreeMap<BranchScope, BranchVirtualState>,
    in_flight: BTreeMap<(BranchScope, String), InFlightVirtualAttempt>,
}

fn call_fingerprint(logical_id: &str, messages: &[Message]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    logical_id.hash(&mut h);
    messages.len().hash(&mut h);
    for m in messages.iter().rev().take(4) {
        m.role.hash(&mut h);
        m.content.hash(&mut h);
        m.calls.len().hash(&mut h);
        m.results.len().hash(&mut h);
    }
    h.finish()
}

struct StateBindings {
    state: Option<StateFn>,
    state_put: Option<StatePutFn>,
    store: Option<Arc<dyn StoreBackend>>,
    store_caller: Option<Caller>,
    actor: Option<String>,
}

fn resolve_bound_caller(store: &dyn StoreBackend, actor: Option<&str>) -> Caller {
    if let Some(caller) = store.explicit_caller() {
        return caller;
    }
    match actor.map(str::trim).filter(|s| !s.is_empty()) {
        Some(a) => Caller::new(a),
        None => Caller::default(),
    }
}

/// Lock-free (`ArcSwap`) routing, hot-swap, cache-sticky branch-local virtual-model resolution,
/// 429 failover, and `CancellationToken` hedged-race [`Model`] combinator.
#[derive(Clone)]
pub struct ModelRouter {
    instance_id: u64,
    fork_seq: Arc<AtomicU64>,
    snap: Arc<ArcSwap<RouterSnapshot>>,
    io: Arc<ArcSwap<StateBindings>>,
    virt: Arc<Mutex<VirtualRuntime>>,
}

impl Default for ModelRouter {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

impl ModelRouter {
    pub fn new(routes: Vec<ModelRoute>) -> Self {
        let active_id = routes.first().map(|r| r.id.clone());
        Self {
            instance_id: NEXT_ROUTER_INSTANCE_ID.fetch_add(1, Ordering::Relaxed),
            fork_seq: Arc::new(AtomicU64::new(0)),
            snap: Arc::new(ArcSwap::from_pointee(RouterSnapshot {
                routes,
                active_id,
                ..Default::default()
            })),
            io: Arc::new(ArcSwap::from_pointee(StateBindings {
                state: None,
                state_put: None,
                store: None,
                store_caller: None,
                actor: None,
            })),
            virt: Arc::new(Mutex::new(VirtualRuntime::default())),
        }
    }

    /// Monotonic identifier unique to this router (and distinct across [`Self::fork_isolated`]).
    pub fn instance_id(&self) -> u64 {
        self.instance_id
    }

    pub fn with_active(self, id: impl Into<String>) -> Self {
        let id = id.into();
        let trimmed = id.trim().to_string();
        self.update_snap(|s| {
            if s.routes.iter().any(|r| r.id == trimmed) || s.virtual_models.contains_key(&trimmed) {
                s.active_id = Some(trimmed.clone());
            }
        });
        self
    }

    /// Registers a cache-sticky logical virtual model whose physical dispatch target is resolved
    /// dynamically per [`RouteReason`] and persisted per [`BranchScope`] under
    /// `state["models.virtual.<session>.<branch>"]`.
    pub fn register_virtual_model(&self, mut spec: VirtualModelSpec) -> Result<(), String> {
        spec.id = spec.id.trim().to_string();
        if spec.id.is_empty() {
            return Err("virtual model id must not be empty".into());
        }
        let cur = self.snap.load();
        if cur.routes.iter().any(|r| r.id == spec.id) {
            return Err(format!(
                "virtual model '{}' collides with an existing physical route id",
                spec.id
            ));
        }
        drop(cur);
        self.update_snap(|s| {
            if s.active_id.is_none() && s.routes.is_empty() {
                s.active_id = Some(spec.id.clone());
            }
            s.virtual_models.insert(spec.id.clone(), spec.clone());
        });
        Ok(())
    }

    /// Builder variant of [`Self::register_virtual_model`].
    pub fn with_virtual_model(self, spec: VirtualModelSpec) -> Result<Self, String> {
        self.register_virtual_model(spec)?;
        Ok(self)
    }

    /// Removes a previously registered virtual model by logical ID.
    pub fn unregister_virtual_model(&self, id: &str) -> bool {
        let target = id.trim();
        if !self.is_virtual_model(target) {
            return false;
        }
        self.update_snap(|s| {
            s.virtual_models.remove(target);
            if s.active_id.as_deref() == Some(target) {
                s.active_id = s.routes.first().map(|r| r.id.clone());
            }
        });
        true
    }

    pub fn with_branch_scope(self, scope: BranchScope) -> Self {
        self.set_branch_scope(scope);
        self
    }

    pub fn branch_scope(&self) -> BranchScope {
        self.virt.lock().unwrap_or_else(|e| e.into_inner()).scope.clone()
    }

    pub fn set_branch_scope(&self, scope: BranchScope) {
        self.set_branch_lineage(scope, None, None);
    }

    pub fn set_branch_lineage(
        &self,
        scope: BranchScope,
        parent_scope: Option<BranchScope>,
        fork_seed: Option<BranchVirtualState>,
    ) {
        let mut rt = self.virt.lock().unwrap_or_else(|e| e.into_inner());
        if rt.scope != scope {
            rt.pending_reason = None;
        }
        rt.scope = scope;
        rt.parent_scope = parent_scope;
        rt.fork_seed = fork_seed;
    }

    /// Allocates a collision-free child branch ID derived from `base` (`<branch>-fork-<n>`).
    pub fn allocate_child_branch_id(&self, base: &BranchScope) -> String {
        let seq = self.fork_seq.fetch_add(1, Ordering::Relaxed) + 1;
        format!("{}-fork-{seq}", base.branch_id)
    }

    /// Stages the [`RouteReason`] for the next turn model dispatch (called by `models.route` on
    /// `model.call`). Direct/out-of-band calls passing an explicit reason never consume it.
    pub fn stage_next_reason(&self, reason: RouteReason) {
        let mut rt = self.virt.lock().unwrap_or_else(|e| e.into_inner());
        rt.pending_reason = Some(reason);
    }

    /// Drains pending `(state_key, json_value)` branch virtual-model updates so hook handlers
    /// (`models.route` / `models.swap` / `models.fork`) mirror them into `TurnState.plugin_state`
    /// and `Tape` snapshots.
    pub fn take_dirty_branch_patches(&self) -> Vec<(String, Value)> {
        let drained = {
            let mut rt = self.virt.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut rt.dirty_branches)
        };
        drained
            .into_values()
            .filter_map(|b| {
                let key = branch_scope_state_key(&b.scope);
                serde_json::to_value(b).ok().map(|v| (key, v))
            })
            .collect()
    }

    /// Synchronizes the router's active [`BranchScope`] and fork lineage from `state["tape"]` /
    /// `state["models.branch"]`, preserving isolated child scopes when `state["tape"]` has not
    /// changed.
    pub async fn sync_branch_from_state(
        &self,
        state: &Option<StateFn>,
    ) -> Result<BranchScope, String> {
        let Some(lin) = resolve_branch_lineage_from_state(state).await? else {
            return Ok(self.branch_scope());
        };
        let mut rt = self.virt.lock().unwrap_or_else(|e| e.into_inner());
        // Preserve a `Context::fork` auto-isolated child scope when `state["tape"]` still points
        // at the pre-fork parent tape and no explicit new branch was opened.
        let keep_auto_fork = lin.tape_scope.is_some()
            && rt.last_tape_scope == lin.tape_scope
            && rt.parent_scope.as_ref() == Some(&lin.scope)
            && rt.scope != lin.scope;
        if !keep_auto_fork {
            if rt.scope != lin.scope {
                rt.pending_reason = None;
            }
            rt.scope = lin.scope;
            rt.parent_scope = lin.parent_scope;
            if lin.fork_seed.is_some() {
                rt.fork_seed = lin.fork_seed;
            }
            rt.last_tape_scope = lin.tape_scope;
        }
        Ok(rt.scope.clone())
    }

    async fn read_effective_branch_state(
        &self,
        state: &Option<StateFn>,
        scope: &BranchScope,
    ) -> Result<Option<BranchVirtualState>, String> {
        let (dirty, cached) = {
            let rt = self.virt.lock().unwrap_or_else(|e| e.into_inner());
            (rt.dirty_branches.get(scope).cloned(), rt.branch_cache.get(scope).cloned())
        };
        if let Some(d) = dirty {
            return Ok(Some(d));
        }
        if let Some(persisted) = load_branch_virtual_state(state, scope).await? {
            if let Some(ref c) = cached {
                if c.revision > persisted.revision {
                    return Ok(Some(c.clone()));
                }
            }
            let mut rt = self.virt.lock().unwrap_or_else(|e| e.into_inner());
            rt.branch_cache.insert(scope.clone(), persisted.clone());
            return Ok(Some(persisted));
        }
        Ok(cached)
    }

    async fn load_or_seed_branch_state(
        &self,
        state: &Option<StateFn>,
        scope: &BranchScope,
        now_ms: u64,
    ) -> Result<BranchVirtualState, String> {
        if let Some(existing) = self.read_effective_branch_state(state, scope).await? {
            return Ok(existing);
        }
        let (parent, seed) = {
            let rt = self.virt.lock().unwrap_or_else(|e| e.into_inner());
            if &rt.scope == scope {
                (rt.parent_scope.clone(), rt.fork_seed.clone())
            } else {
                (None, None)
            }
        };
        if let Some(seed_state) = seed {
            return Ok(seed_state.fork_to(scope.clone(), now_ms));
        }
        if let Some(parent_scope) = parent.filter(|p| p != scope) {
            if let Some(parent_state) =
                self.read_effective_branch_state(state, &parent_scope).await?
            {
                return Ok(parent_state.fork_to(scope.clone(), now_ms));
            }
            let mut fresh = BranchVirtualState::new(scope.clone());
            fresh.parent_scope = Some(parent_scope);
            return Ok(fresh);
        }
        Ok(BranchVirtualState::new(scope.clone()))
    }

    async fn commit_branch_state(
        &self,
        state_put: &Option<StatePutFn>,
        mut branch: BranchVirtualState,
    ) -> Result<(), String> {
        branch.revision = branch.revision.saturating_add(1);
        {
            let mut rt = self.virt.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(prev) = rt.branch_cache.get(&branch.scope) {
                branch.revision = branch.revision.max(prev.revision.saturating_add(1));
            }
            rt.branch_cache.insert(branch.scope.clone(), branch.clone());
            rt.dirty_branches.insert(branch.scope.clone(), branch.clone());
        }
        save_branch_virtual_state(state_put, &branch).await
    }

    /// Reads the persisted/cached [`BranchVirtualState`] for the active branch.
    pub async fn branch_virtual_state(&self) -> Result<Option<BranchVirtualState>, String> {
        let scope = self.branch_scope();
        self.branch_virtual_state_for(&scope).await
    }

    /// Reads the persisted/cached [`BranchVirtualState`] for `scope`.
    pub async fn branch_virtual_state_for(
        &self,
        scope: &BranchScope,
    ) -> Result<Option<BranchVirtualState>, String> {
        let io = self.io.load();
        self.read_effective_branch_state(&io.state, scope).await
    }

    /// Reads the persisted/cached [`VirtualModelState`] for `logical_id` on the active branch.
    pub async fn virtual_model_state(
        &self,
        logical_id: &str,
    ) -> Result<Option<VirtualModelState>, String> {
        let target = logical_id.trim();
        Ok(self.branch_virtual_state().await?.and_then(|b| b.entries.get(target).cloned()))
    }

    /// Forks the active branch's virtual-model state into `child_scope`, persisting the cloned
    /// state under `models.virtual.<child_session>.<child_branch>` and advancing this router to
    /// `child_scope` while leaving the parent branch's state completely untouched.
    pub async fn fork_branch(
        &self,
        child_scope: BranchScope,
    ) -> Result<BranchVirtualState, String> {
        let io = self.io.load();
        self.fork_branch_with_io(&io.state, &io.state_put, child_scope).await
    }

    /// Same as [`Self::fork_branch`] with explicit per-call `state` / `state_put` handles.
    pub async fn fork_branch_with_io(
        &self,
        state: &Option<StateFn>,
        state_put: &Option<StatePutFn>,
        child_scope: BranchScope,
    ) -> Result<BranchVirtualState, String> {
        let parent_scope = self.branch_scope();
        if parent_scope == child_scope {
            return Err(format!(
                "cannot fork branch ('{}', '{}') onto itself",
                parent_scope.session_id, parent_scope.branch_id
            ));
        }
        let now_ms = now_epoch_ms();
        let active_id = self.active_model_id();
        let parent_existing = self.read_effective_branch_state(state, &parent_scope).await?;
        if parent_existing.is_none() && !parent_scope.is_default() {
            if let Some(ref cur) = active_id {
                let mut pinned = BranchVirtualState::new(parent_scope.clone());
                pinned.logical_model = Some(cur.clone());
                pinned.updated_at_ms = now_ms;
                self.commit_branch_state(state_put, pinned).await?;
            }
        }
        let mut forked = match parent_existing {
            Some(base) => base.fork_to(child_scope.clone(), now_ms),
            None => BranchVirtualState {
                scope: child_scope.clone(),
                parent_scope: Some(parent_scope.clone()),
                logical_model: active_id.clone(),
                entries: BTreeMap::new(),
                revision: 0,
                updated_at_ms: now_ms,
            },
        };
        if forked.logical_model.is_none() {
            forked.logical_model = active_id;
        }
        {
            let mut rt = self.virt.lock().unwrap_or_else(|e| e.into_inner());
            rt.scope = child_scope.clone();
            rt.parent_scope = Some(parent_scope);
            rt.fork_seed = None;
            rt.hydrated_scope = Some(child_scope);
            rt.pending_reason = None;
        }
        self.commit_branch_state(state_put, forked.clone()).await?;
        Ok(forked)
    }

    pub fn with_strategy(self, strategy: RouteStrategy) -> Self {
        self.update_snap(|s| {
            s.strategy = strategy.clone();
            s.custom_selector = None;
        });
        self
    }

    pub fn with_selector(self, selector: Arc<dyn RouteSelector>) -> Self {
        self.update_snap(|s| s.custom_selector = Some(selector.clone()));
        self
    }

    pub fn with_hedge(self, hedge: HedgeConfig) -> Self {
        self.update_snap(|s| s.hedge = Some(hedge));
        self
    }

    pub fn with_cooldown_ms(self, default_ms: u64, max_ms: u64) -> Self {
        self.update_snap(|s| {
            s.default_cooldown_ms = default_ms;
            s.max_cooldown_ms = max_ms.max(default_ms);
        });
        self
    }

    pub fn with_failover(self, enabled: bool) -> Self {
        self.update_snap(|s| s.failover_on_rate_limit = enabled);
        self
    }

    pub fn with_store(
        self,
        store: impl Into<Arc<dyn StoreBackend>>,
        actor: impl Into<String>,
    ) -> Self {
        let bound_store: Arc<dyn StoreBackend> = store.into();
        let actor_str = actor.into();
        let caller = resolve_bound_caller(bound_store.as_ref(), Some(actor_str.as_str()));
        let eff_actor = caller.principal.clone();
        self.io.rcu(|cur| {
            let state = cur
                .state
                .clone()
                .or_else(|| Some(crate::policy::scoped_backend_state_fn(&bound_store, &eff_actor)));
            let state_put = cur
                .state_put
                .clone()
                .or_else(|| Some(crate::policy::delegated_state_put_fn(&bound_store, &eff_actor)));
            StateBindings {
                state,
                state_put,
                store: Some(Arc::clone(&bound_store)),
                store_caller: Some(caller.clone()),
                actor: Some(eff_actor.clone()),
            }
        });
        self
    }

    pub fn bind_state_io(&self, state: Option<StateFn>, state_put: Option<StatePutFn>) {
        self.io.rcu(|cur| StateBindings {
            state: state.clone().or_else(|| cur.state.clone()),
            state_put: state_put.clone().or_else(|| cur.state_put.clone()),
            store: cur.store.clone(),
            store_caller: cur.store_caller.clone(),
            actor: cur.actor.clone(),
        });
    }

    /// Rebinds this router's live read/write `Store` state namespace for `ctx` so forked `inproc://`
    /// children persist `model_hint` / `models.active` / branch state under their own principal and
    /// `AttachedBackend` rather than overwriting the parent's `Store` principal.
    pub(crate) fn rebind_context_io(
        &self,
        state: Option<StateFn>,
        store_target: Option<(Arc<dyn StoreBackend>, String)>,
    ) {
        self.io.rcu(|cur| {
            let (state_put, store, store_caller, actor) = match store_target.as_ref() {
                Some((st, principal)) => {
                    let caller = st
                        .explicit_caller()
                        .filter(|c| c.principal == *principal)
                        .unwrap_or_else(|| Caller::new(principal));
                    (
                        Some(crate::policy::delegated_state_put_fn(st, principal)),
                        Some(Arc::clone(st)),
                        Some(caller),
                        Some(principal.clone()),
                    )
                }
                None => (
                    cur.state_put.clone(),
                    cur.store.clone(),
                    cur.store_caller.clone(),
                    cur.actor.clone(),
                ),
            };
            StateBindings {
                state: state.clone().or_else(|| cur.state.clone()),
                state_put,
                store,
                store_caller,
                actor,
            }
        });
    }

    /// Refreshes the per-context live read [`StateFn`] (used by `models.route` so forked contexts
    /// always read their own `TurnState.plugin_state` overlay rather than their parent's).
    pub(crate) fn refresh_live_state(&self, state: Option<StateFn>) {
        if state.is_none() {
            return;
        }
        self.io.rcu(|cur| StateBindings {
            state: state.clone(),
            state_put: cur.state_put.clone(),
            store: cur.store.clone(),
            store_caller: cur.store_caller.clone(),
            actor: cur.actor.clone(),
        });
    }

    pub fn bind_store(&self, store: impl Into<Arc<dyn StoreBackend>>, actor: Option<String>) {
        let bound_store: Arc<dyn StoreBackend> = store.into();
        let caller = resolve_bound_caller(bound_store.as_ref(), actor.as_deref());
        let eff_actor = caller.principal.clone();
        self.io.rcu(|cur| StateBindings {
            state: cur.state.clone(),
            state_put: cur.state_put.clone(),
            store: Some(Arc::clone(&bound_store)),
            store_caller: Some(caller.clone()),
            actor: Some(eff_actor.clone()),
        });
    }

    fn update_snap<F: Fn(&mut RouterSnapshot)>(&self, f: F) {
        self.snap.rcu(|cur| {
            let mut next = (**cur).clone();
            f(&mut next);
            next
        });
    }

    pub fn active_model_id(&self) -> Option<String> {
        let s = self.snap.load();
        s.active_id.clone().or_else(|| s.routes.first().map(|r| r.id.clone()))
    }

    pub fn route_ids(&self) -> Vec<String> {
        self.snap.load().routes.iter().map(|r| r.id.clone()).collect()
    }

    pub fn virtual_model_ids(&self) -> Vec<String> {
        self.snap.load().virtual_models.keys().cloned().collect()
    }

    pub fn has_route(&self, id: &str) -> bool {
        let t = id.trim();
        self.snap.load().routes.iter().any(|r| r.id == t)
    }

    pub fn is_virtual_model(&self, id: &str) -> bool {
        let t = id.trim();
        self.snap.load().virtual_models.contains_key(t)
    }

    /// Returns `true` if `id` is either a physical route or a registered virtual model.
    pub fn has_model(&self, id: &str) -> bool {
        let t = id.trim();
        let s = self.snap.load();
        s.routes.iter().any(|r| r.id == t) || s.virtual_models.contains_key(t)
    }

    pub fn set_strategy(&self, strategy: RouteStrategy) {
        self.update_snap(|s| {
            s.strategy = strategy.clone();
            s.custom_selector = None;
        });
    }

    pub fn set_hedge(&self, hedge: Option<HedgeConfig>) {
        self.update_snap(|s| s.hedge = hedge);
    }

    pub fn set_task_tag(&self, tag: Option<String>) {
        let clean = tag.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        self.update_snap(|s| s.task_tag = clean.clone());
    }

    pub fn set_max_cost_per_million(&self, ceiling: Option<f64>) {
        self.update_snap(|s| s.max_cost_per_million = ceiling);
    }

    fn swap_internal(
        &self,
        target_id: &str,
        reason: impl Into<String>,
        touch_branch: bool,
    ) -> Result<ActiveModelMeta, String> {
        let target = target_id.trim();
        if target.is_empty() {
            return Err("model swap target must not be empty".into());
        }
        let reason_str = reason.into();
        let now_ms = now_epoch_ms();
        let cur = self.snap.load();
        let route_hit = cur.routes.iter().find(|r| r.id == target).cloned();
        let virt_hit = cur.virtual_models.get(target).cloned();
        if route_hit.is_none() && virt_hit.is_none() {
            let mut known: Vec<&str> = cur.routes.iter().map(|r| r.id.as_str()).collect();
            known.extend(cur.virtual_models.keys().map(String::as_str));
            return Err(format!(
                "unknown model route '{target}' (available: [{}])",
                known.join(", ")
            ));
        }
        drop(cur);
        let mut prev_id = None;
        self.snap.rcu(|s| {
            let mut next = (**s).clone();
            prev_id = next.active_id.clone();
            next.active_id = Some(target.to_string());
            next
        });
        let prev = prev_id.filter(|p| p != target);
        let mut active_scope: Option<BranchScope> = None;
        if touch_branch {
            let mut rt = self.virt.lock().unwrap_or_else(|e| e.into_inner());
            let scope = rt.scope.clone();
            if !scope.is_default() {
                active_scope = Some(scope.clone());
            }
            rt.hydrated_scope = Some(scope.clone());
            let should_record = virt_hit.is_some()
                || !scope.is_default()
                || rt.branch_cache.contains_key(&scope)
                || rt.dirty_branches.contains_key(&scope);
            if should_record {
                let mut branch = rt
                    .dirty_branches
                    .get(&scope)
                    .or_else(|| rt.branch_cache.get(&scope))
                    .cloned()
                    .unwrap_or_else(|| {
                        let mut b = BranchVirtualState::new(scope.clone());
                        b.parent_scope = rt.parent_scope.clone();
                        b
                    });
                let switched = prev.is_some();
                branch.logical_model = Some(target.to_string());
                branch.revision = branch.revision.saturating_add(1);
                branch.updated_at_ms = now_ms;
                if switched && virt_hit.is_some() {
                    if let Some(entry) = branch.entries.get_mut(target) {
                        // A cross-model turn invalidates the previous warm prefix; preserve
                        // `entry.custom` while allowing the next `user` turn to re-resolve cleanly.
                        entry.resolved_model = None;
                        entry.updated_at_ms = now_ms;
                    }
                }
                rt.branch_cache.insert(scope.clone(), branch.clone());
                rt.dirty_branches.insert(scope, branch);
            }
        }
        let mut meta = match (route_hit, virt_hit) {
            (Some(route), _) => route.to_active_meta(prev, reason_str, now_ms),
            (None, Some(vm)) => vm.to_active_meta(prev, reason_str, now_ms),
            (None, None) => unreachable!("checked above"),
        };
        meta.scope = active_scope;
        Ok(meta)
    }

    /// Atomically hot-swap the active physical or virtual route to `target_id` in memory via
    /// [`ArcSwap`]. Returns `Err` without mutating the current route if `target_id` is unknown.
    pub fn swap_now(
        &self,
        target_id: &str,
        reason: impl Into<String>,
    ) -> Result<ActiveModelMeta, String> {
        self.swap_internal(target_id, reason, true)
    }

    /// Atomically hot-swap the active physical or virtual route and persist [`ActiveModelMeta`]
    /// (plus branch-local `models.virtual.<session>.<branch>` selection when active) to bound
    /// `StatePutFn` / `Store`.
    pub async fn swap(
        &self,
        target_id: &str,
        reason: impl Into<String>,
    ) -> Result<ActiveModelMeta, String> {
        let io = self.io.load();
        // Hydrate any persisted branch record first so swapping updates rather than clobbers
        // per-virtual-model `entries` already on disk for this branch.
        let scope = self.sync_branch_from_state(&io.state).await?;
        let _ = self.read_effective_branch_state(&io.state, &scope).await?;
        let meta = self.swap_now(target_id, reason)?;
        self.persist_meta(&meta).await?;
        let pending_branch = {
            let rt = self.virt.lock().unwrap_or_else(|e| e.into_inner());
            rt.dirty_branches.get(&scope).cloned()
        };
        if let Some(branch) = pending_branch {
            save_branch_virtual_state(&io.state_put, &branch).await?;
        }
        Ok(meta)
    }

    /// Persist `meta` to `state["models.active"]` + `state["model_hint"]` on bound state/store.
    pub async fn persist_meta(&self, meta: &ActiveModelMeta) -> Result<(), String> {
        let io = self.io.load();
        persist_active_model_meta(
            &io.state,
            &io.state_put,
            io.store.as_ref(),
            io.actor.as_deref(),
            meta,
        )
        .await
    }

    /// Hydrates the active branch's logical model and sticky/custom state strictly from
    /// branch-local `state["models.virtual.<session>.<branch>"]` (or fork-point lineage), running
    /// at most once per distinct [`BranchScope`] when `only_if_unhydrated` is `true`.
    pub(crate) async fn hydrate_branch_only(
        &self,
        state: &Option<StateFn>,
        only_if_unhydrated: bool,
    ) -> Result<Option<ActiveModelMeta>, String> {
        let scope = self.sync_branch_from_state(state).await?;
        if only_if_unhydrated {
            let already = {
                let rt = self.virt.lock().unwrap_or_else(|e| e.into_inner());
                rt.hydrated_scope.as_ref() == Some(&scope)
            };
            if already {
                return Ok(None);
            }
        }
        let now_ms = now_epoch_ms();
        let branch_model = match load_branch_virtual_state(state, &scope).await? {
            Some(branch) => {
                let logical = branch
                    .logical_model
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from);
                let mut rt = self.virt.lock().unwrap_or_else(|e| e.into_inner());
                rt.branch_cache.insert(scope.clone(), branch);
                rt.hydrated_scope = Some(scope.clone());
                logical
            }
            None => {
                let has_parent = {
                    let rt = self.virt.lock().unwrap_or_else(|e| e.into_inner());
                    rt.fork_seed.is_some() || rt.parent_scope.is_some()
                };
                if has_parent {
                    let seeded = self.load_or_seed_branch_state(state, &scope, now_ms).await?;
                    let logical = seeded
                        .logical_model
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from);
                    let mut rt = self.virt.lock().unwrap_or_else(|e| e.into_inner());
                    if logical.is_some() || !seeded.entries.is_empty() {
                        rt.branch_cache.insert(scope.clone(), seeded.clone());
                        rt.dirty_branches.insert(scope.clone(), seeded);
                    }
                    rt.hydrated_scope = Some(scope.clone());
                    logical
                } else {
                    let mut rt = self.virt.lock().unwrap_or_else(|e| e.into_inner());
                    rt.hydrated_scope = Some(scope.clone());
                    None
                }
            }
        };
        if let Some(logical) = branch_model.filter(|m| self.has_model(m)) {
            let meta = self.swap_internal(&logical, "restored", false)?;
            return Ok(Some(meta));
        }
        Ok(None)
    }

    /// Reload active logical model selection (and active branch virtual-model state) from
    /// `state["models.virtual.<session>.<branch>"]`, falling back to `state["models.active"]` or
    /// `state["model_hint"]`.
    pub async fn restore_from_state(
        &self,
        state: &Option<StateFn>,
    ) -> Result<Option<ActiveModelMeta>, String> {
        if let Some(meta) = self.hydrate_branch_only(state, false).await? {
            return Ok(Some(meta));
        }
        let now_ms = now_epoch_ms();
        let scope = self.branch_scope();

        let raw_active: Option<ActiveModelMeta> = state_get(state, STATE_MODELS_ACTIVE)
            .await?
            .and_then(|v| serde_json::from_value(v).ok())
            .filter(|m: &ActiveModelMeta| !m.model.trim().is_empty());
        // Never allow a sibling/forked branch's global `models.active` write in a shared `Store`
        // to hijack a distinct scoped branch on `--resume`.
        let mut foreign_active_model: Option<String> = None;
        let from_active = match raw_active {
            Some(meta)
                if !scope.is_default() && meta.scope.as_ref().is_some_and(|ws| ws != &scope) =>
            {
                foreign_active_model = Some(meta.model);
                None
            }
            other => other,
        };
        let candidate = match from_active {
            Some(meta) => Some(meta),
            None => state_get(state, "model_hint")
                .await?
                .and_then(|v| v.get("model").and_then(Value::as_str).map(str::to_string))
                .map(|m| m.trim().to_string())
                .filter(|s| !s.is_empty() && foreign_active_model.as_deref() != Some(s.as_str()))
                .map(|model| ActiveModelMeta {
                    model,
                    reason: "restored".into(),
                    updated_at_ms: now_ms,
                    ..Default::default()
                }),
        };
        let Some(meta) = candidate else {
            return Ok(None);
        };
        if self.has_model(&meta.model) {
            let _ = self.swap_internal(&meta.model, "restored", false)?;
            return Ok(Some(meta));
        }
        Ok(None)
    }

    /// Reload active model selection from bound `StateFn` / `Store`.
    pub async fn restore(&self) -> Result<Option<ActiveModelMeta>, String> {
        let io = self.io.load();
        self.restore_from_state(&io.state).await
    }

    fn rank_routes(snap: &RouterSnapshot, ctx: &RouteContext) -> Vec<usize> {
        let raw = match snap.custom_selector.as_ref() {
            Some(sel) => sel.rank(&snap.routes, snap.active_id.as_deref(), ctx),
            None => snap.strategy.rank(&snap.routes, snap.active_id.as_deref(), ctx),
        };
        let len = snap.routes.len();
        let mut seen = vec![false; len];
        let mut out = Vec::with_capacity(raw.len().min(len));
        for idx in raw {
            if idx < len && !seen[idx] {
                seen[idx] = true;
                out.push(idx);
            }
        }
        out
    }

    async fn record_throttle_mark(
        &self,
        snap: &RouterSnapshot,
        model_id: &str,
        err: &str,
    ) -> Option<QuotaMark> {
        let (status, error_kind, retry_after_ms) = classify_quota_error_str(err)?;
        let cooldown_ms =
            retry_after_ms.unwrap_or(snap.default_cooldown_ms).min(snap.max_cooldown_ms);
        if cooldown_ms == 0 {
            return None;
        }
        let now_ms = now_epoch_ms();
        let io = self.io.load();
        let existing =
            read_shared_quota_marks(&io.state, io.store.as_ref(), &[model_id.to_string()])
                .await
                .unwrap_or_default();
        let prev_strikes = existing.get(model_id).map_or(0, |m| m.strikes);
        let mark = QuotaMark {
            model: model_id.to_string(),
            status: Some(status),
            error_kind: Some(error_kind),
            marked_at_ms: now_ms,
            until_ms: now_ms.saturating_add(cooldown_ms),
            cooldown_ms,
            retry_after_ms,
            strikes: prev_strikes.saturating_add(1),
        };
        let _ = write_shared_quota_mark_as(
            &io.state_put,
            io.store.as_ref(),
            io.store_caller.as_ref(),
            &mark,
        )
        .await;
        Some(mark)
    }

    async fn finalize_reply(
        &self,
        call: &RouteCall<'_>,
        model_id: &str,
        hedged: bool,
        mut reply: ModelReply,
    ) -> ModelReply {
        if let Some(b_idx) = last_cross_model_boundary_index(call.messages, model_id) {
            reply.meta.entry("cross_model_boundary_index").or_insert_with(|| json!(b_idx));
        }
        let chosen = reply
            .meta
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| model_id.to_string());
        reply.meta.insert("model".into(), json!(chosen));
        if hedged {
            reply.meta.insert("hedged".into(), json!(true));
        }
        if call.ctx.marks.contains_key(model_id) {
            let io = self.io.load();
            let _ = clear_shared_quota_mark_as(
                &io.state_put,
                io.store.as_ref(),
                io.store_caller.as_ref(),
                model_id,
                now_epoch_ms(),
            )
            .await;
        }
        reply
    }

    async fn execute_sequential(
        &self,
        call: RouteCall<'_>,
        cancel: CancellationToken,
        on_chunk: ChunkSink<'_>,
    ) -> Result<(String, ModelReply), String> {
        let RouteCall { snap, ranked, messages, tools, effort, .. } = call;
        let mut last_err = None;
        for (pos, &route_idx) in ranked.iter().enumerate() {
            if cancel.is_cancelled() {
                return Err("cancelled".into());
            }
            let route = &snap.routes[route_idx];
            let mut emitted_chunk = false;
            let res = {
                let mut sink = |chunk: StreamChunk| {
                    if matches!(&chunk, StreamChunk::Text(s) if !s.is_empty()) {
                        emitted_chunk = true;
                    }
                    on_chunk(chunk);
                };
                route
                    .model
                    .complete_with_effort(messages, tools, effort, cancel.child_token(), &mut sink)
                    .await
            };
            match res {
                Ok(reply) => {
                    let finalized = self.finalize_reply(&call, &route.id, false, reply).await;
                    return Ok((route.id.clone(), finalized));
                }
                Err(err) => {
                    if cancel.is_cancelled() {
                        return Err("cancelled".into());
                    }
                    let is_throttle = classify_quota_error_str(&err).is_some();
                    let is_safety = is_content_safety_block_str(&err);
                    if is_throttle {
                        let _ = self.record_throttle_mark(snap, &route.id, &err).await;
                    }
                    let can_failover = ((snap.failover_on_rate_limit && is_throttle) || is_safety)
                        && !emitted_chunk
                        && pos + 1 < ranked.len();
                    last_err = Some(err);
                    if !can_failover {
                        break;
                    }
                }
            }
        }
        Err(last_err.unwrap_or_else(|| "ModelRouter: no routes registered".into()))
    }

    async fn execute_hedged(
        &self,
        call: RouteCall<'_>,
        hedge: HedgeConfig,
        parent_cancel: CancellationToken,
        on_chunk: ChunkSink<'_>,
    ) -> Result<(String, ModelReply), String> {
        let RouteCall { snap, ranked, messages, tools, effort, .. } = call;
        let race_cancel = parent_cancel.child_token();
        let _race_guard = race_cancel.clone().drop_guard();
        let msgs_arc: Arc<[Message]> = Arc::from(messages);
        let tools_arc: Arc<[Value]> = Arc::from(tools);
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<LegEvent>();

        let mut legs = HedgeLegs(Vec::new());
        let mut next_rank_pos = 0usize;
        let mut active_legs = 0usize;
        let mut total_launched = 0usize;
        let max_parallel = hedge.max_parallel.max(2);

        let spawn_next = |next_pos: &mut usize,
                          active: &mut usize,
                          launched: &mut usize,
                          legs: &mut Vec<Option<HedgeLeg>>|
         -> bool {
            let Some(&route_idx) = ranked.get(*next_pos) else {
                return false;
            };
            *next_pos += 1;
            let leg_id = legs.len();
            let route = snap.routes[route_idx].clone();
            let leg_cancel = race_cancel.child_token();
            let run_cancel = leg_cancel.clone();
            let msgs = Arc::clone(&msgs_arc);
            let tls = Arc::clone(&tools_arc);
            let tx = ev_tx.clone();
            let handle = tokio::spawn(async move {
                let mut sink = |chunk: StreamChunk| {
                    let non_empty = matches!(
                        &chunk,
                        StreamChunk::Thought(s) | StreamChunk::Text(s) if !s.is_empty()
                    );
                    if non_empty {
                        let _ = tx.send(LegEvent::Chunk { leg_id, chunk });
                    }
                };
                let res = route
                    .model
                    .complete_with_effort(&msgs, &tls, effort, run_cancel, &mut sink)
                    .await;
                let _ = tx.send(LegEvent::Done { leg_id, res });
            });
            legs.push(Some(HedgeLeg {
                route_id: snap.routes[route_idx].id.clone(),
                cancel: leg_cancel,
                handle,
            }));
            *active += 1;
            *launched += 1;
            true
        };

        if !spawn_next(&mut next_rank_pos, &mut active_legs, &mut total_launched, &mut legs) {
            return Err("ModelRouter: no routes available".into());
        }

        let mut committed_winner: Option<usize> = None;
        let mut last_err: Option<String> = None;
        let mut next_hedge_at = tokio::time::Instant::now() + hedge.delay;

        let cancel_losers = |winner: usize, legs: &mut [Option<HedgeLeg>], active: &mut usize| {
            for (idx, slot) in legs.iter_mut().enumerate() {
                if idx != winner {
                    if let Some(leg) = slot.take() {
                        leg.cancel.cancel();
                        leg.handle.abort();
                        *active = active.saturating_sub(1);
                    }
                }
            }
        };

        loop {
            let should_arm_hedge = committed_winner.is_none()
                && active_legs < max_parallel
                && next_rank_pos < ranked.len();
            tokio::select! {
                biased;
                () = parent_cancel.cancelled() => {
                    for leg in legs.iter_mut().filter_map(Option::take) {
                        leg.cancel.cancel();
                        leg.handle.abort();
                    }
                    return Err("cancelled".into());
                }
                maybe_ev = ev_rx.recv() => {
                    let Some(ev) = maybe_ev else {
                        break;
                    };
                    match ev {
                        LegEvent::Chunk { leg_id, chunk } => {
                            if let Some(w) = committed_winner {
                                if w == leg_id {
                                    on_chunk(chunk);
                                }
                                continue;
                            }
                            if legs.get(leg_id).and_then(Option::as_ref).is_none() {
                                continue;
                            }
                            committed_winner = Some(leg_id);
                            cancel_losers(leg_id, &mut legs, &mut active_legs);
                            on_chunk(chunk);
                        }
                        LegEvent::Done { leg_id, res } => {
                            if let Some(w) = committed_winner {
                                if w != leg_id {
                                    continue;
                                }
                                let route_id = legs[leg_id].take().map(|l| l.route_id).unwrap_or_default();
                                return match res {
                                    Ok(reply) => {
                                        let fin = self
                                            .finalize_reply(&call, &route_id, total_launched > 1, reply)
                                            .await;
                                        Ok((route_id, fin))
                                    }
                                    Err(err) => {
                                        if classify_quota_error_str(&err).is_some() {
                                            let _ = self.record_throttle_mark(snap, &route_id, &err).await;
                                        }
                                        Err(err)
                                    }
                                };
                            }
                            let Some(leg) = legs.get_mut(leg_id).and_then(Option::take) else {
                                continue;
                            };
                            active_legs = active_legs.saturating_sub(1);
                            match res {
                                Ok(reply) => {
                                    cancel_losers(leg_id, &mut legs, &mut active_legs);
                                    let fin = self
                                        .finalize_reply(&call, &leg.route_id, total_launched > 1, reply)
                                        .await;
                                    return Ok((leg.route_id, fin));
                                }
                                Err(err) => {
                                    let is_throttle = classify_quota_error_str(&err).is_some();
                                    let is_safety = is_content_safety_block_str(&err);
                                    if is_throttle {
                                        let _ = self.record_throttle_mark(snap, &leg.route_id, &err).await;
                                    }
                                    last_err = Some(err);
                                    if active_legs == 0 {
                                        if ((snap.failover_on_rate_limit && is_throttle) || is_safety)
                                            && next_rank_pos < ranked.len()
                                        {
                                            let _ = spawn_next(
                                                &mut next_rank_pos,
                                                &mut active_legs,
                                                &mut total_launched,
                                                &mut legs,
                                            );
                                            next_hedge_at = tokio::time::Instant::now() + hedge.delay;
                                        } else {
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                () = tokio::time::sleep_until(next_hedge_at), if should_arm_hedge => {
                    if spawn_next(&mut next_rank_pos, &mut active_legs, &mut total_launched, &mut legs)
                    {
                        next_hedge_at = tokio::time::Instant::now() + hedge.delay;
                    }
                }
            }
        }
        Err(last_err.unwrap_or_else(|| "ModelRouter: hedged race terminated without reply".into()))
    }

    /// Invokes the active physical or virtual model with an explicit [`RouteReason`].
    ///
    /// [`RouteReason::Direct`] never mutates branch virtual-model state (`models.virtual.*`) and
    /// never consumes a pending turn reason staged by `models.route`.
    pub async fn complete_with_reason(
        &self,
        reason: RouteReason,
        messages: &[Message],
        tools: &[Value],
        on_chunk: ChunkSink<'_>,
    ) -> Result<ModelReply, String> {
        self.run_complete(
            RunCompleteOpts { explicit_reason: Some(reason), ..Default::default() },
            messages,
            tools,
            CancellationToken::new(),
            on_chunk,
        )
        .await
    }

    /// Cancellable variant of [`Self::complete_with_reason`].
    pub async fn complete_with_reason_cancellable(
        &self,
        reason: RouteReason,
        messages: &[Message],
        tools: &[Value],
        cancel: CancellationToken,
        on_chunk: ChunkSink<'_>,
    ) -> Result<ModelReply, String> {
        self.run_complete(
            RunCompleteOpts { explicit_reason: Some(reason), ..Default::default() },
            messages,
            tools,
            cancel,
            on_chunk,
        )
        .await
    }

    /// Invokes a named physical route or virtual model directly with `reason` without changing the
    /// router's active model (`active_id`), `ModelSlot`, or (for [`RouteReason::Direct`]) any
    /// persisted `models.virtual.*` state. Used by in-turn `advisor` consultations.
    pub async fn complete_model_with_reason_cancellable(
        &self,
        model_id: &str,
        reason: RouteReason,
        messages: &[Message],
        tools: &[Value],
        cancel: CancellationToken,
        on_chunk: ChunkSink<'_>,
    ) -> Result<ModelReply, String> {
        let target = model_id.trim();
        if target.is_empty() {
            return Err("target model id must not be empty".into());
        }
        self.run_complete(
            RunCompleteOpts {
                override_model: Some(target),
                explicit_reason: Some(reason),
                effort: None,
            },
            messages,
            tools,
            cancel,
            on_chunk,
        )
        .await
    }

    fn resolve_candidate_indices(
        snap: &RouterSnapshot,
        ctx: &RouteContext,
        logical_id: &str,
        candidates: &[String],
        exclude: Option<&str>,
    ) -> Result<Vec<usize>, String> {
        if candidates.is_empty() {
            return Err(format!(
                "virtual model '{logical_id}' resolver returned no candidate routes"
            ));
        }
        let mut seen = BTreeSet::new();
        let mut eligible = Vec::new();
        let mut cooling_rem: Option<u64> = None;
        for raw in candidates {
            let cid = raw.trim();
            if cid.is_empty() {
                return Err(format!(
                    "virtual model '{logical_id}' resolver returned an empty candidate route id"
                ));
            }
            if snap.virtual_models.contains_key(cid) {
                return Err(format!(
                    "virtual model '{logical_id}' cannot delegate to virtual model '{cid}' (expected a physical route)"
                ));
            }
            let Some(idx) = snap.routes.iter().position(|r| r.id == cid) else {
                return Err(format!(
                    "virtual model '{logical_id}' resolved unknown physical route '{cid}'"
                ));
            };
            if exclude == Some(cid) || !seen.insert(cid) {
                continue;
            }
            if let Some(mark) = ctx.marks.get(cid).filter(|m| m.is_active(ctx.now_ms)) {
                let rem = mark.until_ms.saturating_sub(ctx.now_ms);
                cooling_rem = Some(cooling_rem.map_or(rem, |cur| cur.min(rem)));
                continue;
            }
            if !cost_within(&snap.routes[idx], ctx.max_cost_per_million) {
                continue;
            }
            eligible.push(idx);
        }
        if eligible.is_empty() {
            if let Some(rem) = cooling_rem {
                return Err(format!(
                    "[model_error status=429 error_kind=rate_limit retry_after_ms={rem} retryable=true] all candidate routes for virtual model '{logical_id}' are in quota cooldown (remaining={rem}ms)"
                ));
            }
            return Err(format!(
                "ModelRouter: no eligible physical route matched virtual model '{logical_id}'"
            ));
        }
        Ok(eligible)
    }

    fn select_sticky_candidate(
        snap: &RouterSnapshot,
        vm: &VirtualModelSpec,
        ctx: &RouteContext,
        reason: RouteReason,
        entry: &VirtualModelState,
        failed_attempt: Option<&InFlightVirtualAttempt>,
    ) -> Option<(usize, Option<Value>)> {
        if !sticky_policy_pins_reason(vm.sticky, reason) {
            return None;
        }
        let eligible = |id: &str| -> Option<usize> {
            let idx = snap.routes.iter().position(|r| r.id == id)?;
            (!ctx.is_cooled(id) && cost_within(&snap.routes[idx], ctx.max_cost_per_million))
                .then_some(idx)
        };
        if let Some(att) = failed_attempt.filter(|_| reason == RouteReason::Retry) {
            if let Some(idx) = eligible(&att.primary_model) {
                return Some((idx, att.pending_custom.clone()));
            }
        }
        entry.resolved_model.as_deref().and_then(eligible).map(|idx| (idx, None))
    }

    fn record_failed_virtual_attempt(
        &self,
        scope: &BranchScope,
        logical_id: &str,
        primary_model: String,
        pending_custom: Option<Value>,
        fingerprint: u64,
    ) {
        let mut rt = self.virt.lock().unwrap_or_else(|e| e.into_inner());
        rt.in_flight.insert(
            (scope.clone(), logical_id.to_string()),
            InFlightVirtualAttempt { primary_model, pending_custom, fingerprint, failed: true },
        );
    }

    async fn execute_sticky_virtual(
        &self,
        vm: &VirtualModelSpec,
        step: &mut VirtualStep<'_>,
        sticky_idx: usize,
        carry_custom: Option<Value>,
        cancel: CancellationToken,
        on_chunk: ChunkSink<'_>,
    ) -> Result<VirtualExecOutcome, String> {
        let route = &step.snap.routes[sticky_idx];
        let mut emitted_chunk = false;
        let primary_res = {
            let mut sink = |chunk: StreamChunk| {
                if matches!(
                    &chunk,
                    StreamChunk::Thought(s) | StreamChunk::Text(s) if !s.is_empty()
                ) {
                    emitted_chunk = true;
                }
                on_chunk(chunk);
            };
            route
                .model
                .complete_with_effort(
                    step.messages,
                    step.tools,
                    step.effort,
                    cancel.child_token(),
                    &mut sink,
                )
                .await
        };
        let single = [sticky_idx];
        match primary_res {
            Ok(raw_reply) => {
                let call = RouteCall {
                    snap: step.snap,
                    ranked: &single,
                    ctx: &step.ctx,
                    messages: step.messages,
                    tools: step.tools,
                    effort: step.effort,
                };
                let reply = self.finalize_reply(&call, &route.id, false, raw_reply).await;
                Ok(VirtualExecOutcome {
                    winner_id: route.id.clone(),
                    reply,
                    next_custom: carry_custom,
                    should_persist: step.effective_persist(None),
                    cache_sticky: true,
                })
            }
            Err(err) => {
                if cancel.is_cancelled() {
                    return Err("cancelled".into());
                }
                let is_throttle = classify_quota_error_str(&err).is_some();
                let fresh_mark = if is_throttle {
                    self.record_throttle_mark(step.snap, &route.id, &err).await
                } else {
                    None
                };
                if !(step.snap.failover_on_rate_limit && is_throttle && !emitted_chunk) {
                    if !is_throttle && step.effective_persist(None) {
                        self.record_failed_virtual_attempt(
                            &step.scope,
                            &vm.id,
                            route.id.clone(),
                            carry_custom,
                            step.fingerprint,
                        );
                    }
                    return Err(err);
                }
                if let Some(mark) = fresh_mark {
                    step.ctx.marks.insert(route.id.clone(), mark);
                }
                let resolution = vm.resolver.resolve(&VirtualResolveInput {
                    logical_model: &vm.id,
                    reason: step.ctx.reason,
                    scope: &step.scope,
                    state: &step.entry,
                    messages: step.messages,
                    tools: step.tools,
                    routes: &step.snap.routes,
                    route_ctx: &step.ctx,
                })?;
                let Ok(fallback_idxs) = Self::resolve_candidate_indices(
                    step.snap,
                    &step.ctx,
                    &vm.id,
                    &resolution.candidates,
                    Some(route.id.as_str()),
                ) else {
                    return Err(err);
                };
                let should_persist = step.effective_persist(resolution.persist);
                let call = RouteCall {
                    snap: step.snap,
                    ranked: &fallback_idxs,
                    ctx: &step.ctx,
                    messages: step.messages,
                    tools: step.tools,
                    effort: step.effort,
                };
                let (winner_id, reply) = self.execute_sequential(call, cancel, on_chunk).await?;
                Ok(VirtualExecOutcome {
                    winner_id,
                    reply,
                    next_custom: resolution.custom.or(carry_custom),
                    should_persist,
                    cache_sticky: false,
                })
            }
        }
    }

    async fn execute_resolved_virtual(
        &self,
        vm: &VirtualModelSpec,
        step: &VirtualStep<'_>,
        cancel: CancellationToken,
        on_chunk: ChunkSink<'_>,
    ) -> Result<VirtualExecOutcome, String> {
        let reason = step.ctx.reason;
        let resolution = vm.resolver.resolve(&VirtualResolveInput {
            logical_model: &vm.id,
            reason,
            scope: &step.scope,
            state: &step.entry,
            messages: step.messages,
            tools: step.tools,
            routes: &step.snap.routes,
            route_ctx: &step.ctx,
        })?;
        let ranked = Self::resolve_candidate_indices(
            step.snap,
            &step.ctx,
            &vm.id,
            &resolution.candidates,
            None,
        )?;
        let should_persist = step.effective_persist(resolution.persist);
        let primary_id = step.snap.routes[ranked[0]].id.clone();
        let call = RouteCall {
            snap: step.snap,
            ranked: &ranked,
            ctx: &step.ctx,
            messages: step.messages,
            tools: step.tools,
            effort: step.effort,
        };
        let exec_res = match step.snap.hedge {
            Some(hedge) if ranked.len() >= 2 => {
                self.execute_hedged(call, hedge, cancel, on_chunk).await
            }
            _ => self.execute_sequential(call, cancel, on_chunk).await,
        };
        match exec_res {
            Ok((winner_id, reply)) => {
                let cache_sticky = reason != RouteReason::Direct
                    && step.entry.resolved_model.as_deref() == Some(winner_id.as_str());
                Ok(VirtualExecOutcome {
                    winner_id,
                    reply,
                    next_custom: resolution.custom,
                    should_persist,
                    cache_sticky,
                })
            }
            Err(err) => {
                if should_persist
                    && reason != RouteReason::Direct
                    && classify_quota_error_str(&err).is_none()
                {
                    self.record_failed_virtual_attempt(
                        &step.scope,
                        &vm.id,
                        primary_id,
                        resolution.custom,
                        step.fingerprint,
                    );
                }
                Err(err)
            }
        }
    }

    async fn run_virtual_complete(
        &self,
        vm: &VirtualModelSpec,
        dispatch: VirtualDispatch<'_>,
        cancel: CancellationToken,
        on_chunk: ChunkSink<'_>,
    ) -> Result<ModelReply, String> {
        let VirtualDispatch {
            snap, mut ctx, explicit_reason, is_override, messages, tools, ..
        } = dispatch;
        let io = self.io.load_full();
        let scope = self.sync_branch_from_state(&io.state).await?;
        let fingerprint = call_fingerprint(&vm.id, messages);
        let (reason, failed_attempt) = {
            let mut rt = self.virt.lock().unwrap_or_else(|e| e.into_inner());
            let prior = (!is_override || explicit_reason != Some(RouteReason::Direct))
                .then(|| rt.in_flight.get(&(scope.clone(), vm.id.clone())).cloned())
                .flatten()
                .filter(|a| a.failed);
            let r = match explicit_reason {
                Some(r) => r,
                None => match rt.pending_reason.take() {
                    Some(staged) => staged,
                    None if prior.as_ref().is_some_and(|a| a.fingerprint == fingerprint) => {
                        RouteReason::Retry
                    }
                    None => RouteReason::infer_from_messages(messages),
                },
            };
            (r, prior)
        };
        ctx.reason = reason;
        let stateless_direct = is_override && reason == RouteReason::Direct;
        let mut branch = if stateless_direct {
            self.read_effective_branch_state(&io.state, &scope)
                .await?
                .unwrap_or_else(|| BranchVirtualState::new(scope.clone()))
        } else {
            self.load_or_seed_branch_state(&io.state, &scope, ctx.now_ms).await?
        };
        let entry = branch.entries.get(&vm.id).cloned().unwrap_or_else(|| VirtualModelState {
            logical_model: vm.id.clone(),
            resolved_model: None,
            last_reason: None,
            custom: vm.initial_state.clone(),
            dispatches: 0,
            updated_at_ms: 0,
        });
        let sticky =
            Self::select_sticky_candidate(snap, vm, &ctx, reason, &entry, failed_attempt.as_ref());
        let mut step = VirtualStep {
            snap,
            ctx,
            scope: scope.clone(),
            entry,
            fingerprint,
            stateless_direct,
            messages,
            tools,
            effort: dispatch.effort,
        };
        let mut outcome = match sticky {
            Some((idx, carry)) => {
                self.execute_sticky_virtual(vm, &mut step, idx, carry, cancel, on_chunk).await?
            }
            None => self.execute_resolved_virtual(vm, &step, cancel, on_chunk).await?,
        };

        if reason != RouteReason::Direct {
            let mut rt = self.virt.lock().unwrap_or_else(|e| e.into_inner());
            rt.in_flight.remove(&(scope.clone(), vm.id.clone()));
        }
        if outcome.should_persist {
            let commit_now = now_epoch_ms();
            let mut next_entry = step.entry;
            next_entry.logical_model = vm.id.clone();
            next_entry.resolved_model = Some(outcome.winner_id);
            next_entry.last_reason = Some(reason);
            if let Some(custom) = outcome.next_custom {
                next_entry.custom = custom;
            }
            next_entry.dispatches = next_entry.dispatches.saturating_add(1);
            next_entry.updated_at_ms = commit_now;
            branch.scope = scope.clone();
            // Explicit one-shot `override_model` calls never hijack the branch's active
            // `logical_model` on `--resume` or `/fork`.
            if !is_override {
                branch.logical_model = Some(vm.id.clone());
            }
            branch.entries.insert(vm.id.clone(), next_entry);
            branch.updated_at_ms = commit_now;
            self.commit_branch_state(&io.state_put, branch).await?;
        }
        outcome.reply.meta.insert("logical_model".into(), json!(vm.id));
        outcome.reply.meta.insert("route_reason".into(), json!(reason.as_str()));
        outcome.reply.meta.insert("cache_sticky".into(), json!(outcome.cache_sticky));
        outcome.reply.meta.insert(
            "branch".into(),
            json!({ "session_id": scope.session_id, "branch_id": scope.branch_id }),
        );
        Ok(outcome.reply)
    }

    async fn ensure_physical_branch_recorded(
        &self,
        active_id: &str,
        now_ms: u64,
    ) -> Result<(), String> {
        let io = self.io.load_full();
        let scope = self.sync_branch_from_state(&io.state).await?;
        if scope.is_default() {
            return Ok(());
        }
        let cached_has_model = {
            let rt = self.virt.lock().unwrap_or_else(|e| e.into_inner());
            rt.branch_cache
                .get(&scope)
                .and_then(|b| b.logical_model.as_deref())
                .is_some_and(|m| !m.trim().is_empty())
        };
        if cached_has_model {
            return Ok(());
        }
        let mut branch = self.load_or_seed_branch_state(&io.state, &scope, now_ms).await?;
        if branch.logical_model.as_deref().is_none_or(|m| m.trim().is_empty()) {
            branch.scope = scope;
            branch.logical_model = Some(active_id.to_string());
            branch.updated_at_ms = now_ms;
            self.commit_branch_state(&io.state_put, branch).await?;
        }
        Ok(())
    }

    async fn run_complete(
        &self,
        opts: RunCompleteOpts<'_>,
        messages: &[Message],
        tools: &[Value],
        cancel: CancellationToken,
        on_chunk: ChunkSink<'_>,
    ) -> Result<ModelReply, String> {
        let RunCompleteOpts { override_model, explicit_reason, effort } = opts;
        if override_model.is_none() && explicit_reason != Some(RouteReason::Direct) {
            let io_h = self.io.load_full();
            if io_h.state.is_some() {
                let _ = self.hydrate_branch_only(&io_h.state, false).await;
            }
        }
        let snap = self.snap.load_full();
        if snap.routes.is_empty() {
            return Err("ModelRouter: no routes registered".into());
        }
        let now_ms = now_epoch_ms();
        let ids: Vec<String> = snap.routes.iter().map(|r| r.id.clone()).collect();
        let io = self.io.load();
        let marks =
            read_shared_quota_marks(&io.state, io.store.as_ref(), &ids).await.unwrap_or_default();
        drop(io);
        let mut ctx = RouteContext::from_call(
            messages,
            tools,
            marks,
            now_ms,
            snap.task_tag.clone(),
            snap.max_cost_per_million,
        );

        let target_id = override_model.or(snap.active_id.as_deref());
        if let Some(vm) = target_id.and_then(|id| snap.virtual_models.get(id)) {
            return self
                .run_virtual_complete(
                    vm,
                    VirtualDispatch {
                        snap: &snap,
                        ctx,
                        explicit_reason,
                        is_override: override_model.is_some(),
                        messages,
                        tools,
                        effort,
                    },
                    cancel,
                    on_chunk,
                )
                .await;
        }

        let eff_reason = match explicit_reason {
            Some(r) => r,
            None => {
                let mut rt = self.virt.lock().unwrap_or_else(|e| e.into_inner());
                rt.pending_reason.take().unwrap_or(ctx.reason)
            }
        };
        ctx.reason = eff_reason;

        // Explicit named physical route dispatch (e.g. `advisor` direct call): invoke that route
        // directly (respecting quota cooldowns) without falling over onto the executor route or
        // mutating `snap.active_id`.
        if let Some(explicit_id) = override_model {
            let Some(idx) = snap.routes.iter().position(|r| r.id == explicit_id) else {
                return Err(format!("unknown model route '{explicit_id}'"));
            };
            if let Some(mark) = ctx.marks.get(explicit_id).filter(|m| m.is_active(now_ms)) {
                let rem = mark.until_ms.saturating_sub(now_ms);
                return Err(format!(
                    "[model_error status=429 error_kind=rate_limit retry_after_ms={rem} retryable=true] model route '{explicit_id}' is in quota cooldown (remaining={rem}ms)"
                ));
            }
            let single = [idx];
            let call =
                RouteCall { snap: &snap, ranked: &single, ctx: &ctx, messages, tools, effort };
            let (_, reply) = self.execute_sequential(call, cancel, on_chunk).await?;
            return Ok(reply);
        }

        let ranked = Self::rank_routes(&snap, &ctx);
        if ranked.is_empty() {
            // Check whether all routes were filtered by active quota cooldowns vs cost ceilings.
            let earliest_rem = snap
                .routes
                .iter()
                .filter_map(|r| ctx.marks.get(&r.id).filter(|m| m.is_active(now_ms)))
                .map(|m| m.until_ms.saturating_sub(now_ms))
                .min();
            if let Some(rem) = earliest_rem.filter(|_| snap.custom_selector.is_none()) {
                let primary =
                    snap.active_id.as_deref().unwrap_or_else(|| snap.routes[0].id.as_str());
                return Err(format!(
                    "[model_error status=429 error_kind=rate_limit retry_after_ms={rem} retryable=true] all ModelRouter routes in quota cooldown (active='{primary}', remaining={rem}ms)"
                ));
            }
            return Err("ModelRouter: no eligible route matched active routing constraints".into());
        }
        let call = RouteCall { snap: &snap, ranked: &ranked, ctx: &ctx, messages, tools, effort };
        let (winner, reply) = match snap.hedge {
            Some(hedge) if ranked.len() >= 2 => {
                self.execute_hedged(call, hedge, cancel, on_chunk).await?
            }
            _ => self.execute_sequential(call, cancel, on_chunk).await?,
        };
        if override_model.is_none() && eff_reason != RouteReason::Direct {
            let logical = snap.active_id.as_deref().unwrap_or(winner.as_str());
            let _ = self.ensure_physical_branch_recorded(logical, now_ms).await;
        }
        Ok(reply)
    }
}

struct VirtualDispatch<'a> {
    snap: &'a RouterSnapshot,
    ctx: RouteContext,
    explicit_reason: Option<RouteReason>,
    is_override: bool,
    messages: &'a [Message],
    tools: &'a [Value],
    effort: Option<ReasoningEffort>,
}

struct VirtualStep<'a> {
    snap: &'a RouterSnapshot,
    ctx: RouteContext,
    scope: BranchScope,
    entry: VirtualModelState,
    fingerprint: u64,
    stateless_direct: bool,
    messages: &'a [Message],
    tools: &'a [Value],
    effort: Option<ReasoningEffort>,
}

impl VirtualStep<'_> {
    fn effective_persist(&self, requested: Option<bool>) -> bool {
        if self.stateless_direct {
            false
        } else {
            requested.unwrap_or_else(|| self.ctx.reason.persists_by_default())
        }
    }
}

struct VirtualExecOutcome {
    winner_id: String,
    reply: ModelReply,
    next_custom: Option<Value>,
    should_persist: bool,
    cache_sticky: bool,
}

struct RouteCall<'a> {
    snap: &'a RouterSnapshot,
    ranked: &'a [usize],
    ctx: &'a RouteContext,
    messages: &'a [Message],
    tools: &'a [Value],
    effort: Option<ReasoningEffort>,
}

struct HedgeLeg {
    route_id: String,
    cancel: CancellationToken,
    handle: JoinHandle<()>,
}

struct HedgeLegs(Vec<Option<HedgeLeg>>);

impl std::ops::Deref for HedgeLegs {
    type Target = Vec<Option<HedgeLeg>>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for HedgeLegs {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl Drop for HedgeLegs {
    fn drop(&mut self) {
        for leg in self.0.iter_mut().filter_map(Option::take) {
            leg.cancel.cancel();
            leg.handle.abort();
        }
    }
}

enum LegEvent {
    Chunk { leg_id: usize, chunk: StreamChunk },
    Done { leg_id: usize, res: Result<ModelReply, String> },
}

impl ModelRouter {
    /// Forks an isolated [`ModelRouter`] preserving the current route table, registered virtual
    /// models, active selection, strategy, and shared `Store` quota-mark visibility while
    /// decoupling `snap` and allocating an isolated child [`BranchScope`] seeded with the parent
    /// branch's fork-point [`BranchVirtualState`] so child turns and `model.swap` calls in
    /// `Context::fork` never bleed into the parent branch (or sibling forks).
    pub fn fork_isolated(&self) -> Self {
        let mut next = (**self.snap.load()).clone();
        for route in &mut next.routes {
            if let Some(forked) = route.model.fork() {
                route.model = forked;
            }
        }
        let child_virt = {
            let parent_rt = self.virt.lock().unwrap_or_else(|e| e.into_inner());
            let parent_scope = parent_rt.scope.clone();
            let child_branch = self.allocate_child_branch_id(&parent_scope);
            let child_scope = BranchScope::new(&parent_scope.session_id, child_branch);
            let seed = parent_rt
                .dirty_branches
                .get(&parent_scope)
                .or_else(|| parent_rt.branch_cache.get(&parent_scope))
                .cloned();
            let mut branch_cache = BTreeMap::new();
            if let Some(ref s) = seed {
                branch_cache.insert(parent_scope.clone(), s.clone());
            }
            VirtualRuntime {
                scope: child_scope,
                parent_scope: Some(parent_scope),
                fork_seed: seed,
                last_tape_scope: parent_rt.last_tape_scope.clone(),
                hydrated_scope: None,
                pending_reason: None,
                branch_cache,
                dirty_branches: BTreeMap::new(),
                in_flight: BTreeMap::new(),
            }
        };
        let io = self.io.load();
        let store_state = io
            .store
            .as_ref()
            .zip(io.actor.as_ref())
            .map(|(st, a)| crate::policy::scoped_backend_state_fn(st, a));
        Self {
            instance_id: NEXT_ROUTER_INSTANCE_ID.fetch_add(1, Ordering::Relaxed),
            fork_seq: Arc::new(AtomicU64::new(0)),
            snap: Arc::new(ArcSwap::from_pointee(next)),
            io: Arc::new(ArcSwap::from_pointee(StateBindings {
                state: store_state,
                state_put: io.state_put.clone(),
                store: io.store.clone(),
                store_caller: io.store_caller.clone(),
                actor: io.actor.clone(),
            })),
            virt: Arc::new(Mutex::new(child_virt)),
        }
    }
}

#[derive(Default, Clone, Copy)]
struct RunCompleteOpts<'a> {
    override_model: Option<&'a str>,
    explicit_reason: Option<RouteReason>,
    effort: Option<ReasoningEffort>,
}

impl Model for ModelRouter {
    fn complete<'a>(
        &'a self,
        messages: &'a [Message],
        tools: &'a [Value],
        on_chunk: ChunkSink<'a>,
    ) -> RefFut<'a, Result<ModelReply, String>> {
        Box::pin(self.run_complete(
            RunCompleteOpts::default(),
            messages,
            tools,
            CancellationToken::new(),
            on_chunk,
        ))
    }

    fn complete_cancellable<'a>(
        &'a self,
        messages: &'a [Message],
        tools: &'a [Value],
        cancel: CancellationToken,
        on_chunk: ChunkSink<'a>,
    ) -> RefFut<'a, Result<ModelReply, String>> {
        Box::pin(self.run_complete(RunCompleteOpts::default(), messages, tools, cancel, on_chunk))
    }

    fn complete_with_effort<'a>(
        &'a self,
        messages: &'a [Message],
        tools: &'a [Value],
        effort: Option<ReasoningEffort>,
        cancel: CancellationToken,
        on_chunk: ChunkSink<'a>,
    ) -> RefFut<'a, Result<ModelReply, String>> {
        Box::pin(self.run_complete(
            RunCompleteOpts { effort, ..Default::default() },
            messages,
            tools,
            cancel,
            on_chunk,
        ))
    }

    fn model_id(&self) -> Option<String> {
        self.active_model_id()
    }

    fn fork(&self) -> Option<Arc<dyn Model>> {
        Some(Arc::new(self.fork_isolated()))
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }
}
