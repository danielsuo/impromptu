use super::model::Message;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;

mod arc_vec_serde {
    use super::Message;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::sync::Arc;

    pub fn serialize<S: Serializer>(v: &Arc<Vec<Message>>, s: S) -> Result<S::Ok, S::Error> {
        v.as_ref().serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Arc<Vec<Message>>, D::Error> {
        Vec::<Message>::deserialize(d).map(Arc::new)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StatePatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub append_system: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prepend_system: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_tools: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deny_tools: Option<Vec<String>>,
    /// Sets turn taint monotonically (`Some(true)` clamps to `Read`; `Some(false)` cannot untaint).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tainted: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<Vec<Value>>")]
    pub replace_messages: Option<Vec<Message>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<Value>")]
    pub append_messages: Vec<Message>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub plugin_state_patch: BTreeMap<String, Value>,
}

fn join_trimmed_prompt(first: Option<&str>, second: Option<&str>) -> Option<String> {
    let a = first.map(str::trim).filter(|s| !s.is_empty());
    let b = second.map(str::trim).filter(|s| !s.is_empty());
    match (a, b) {
        (Some(x), Some(y)) => Some(format!("{x}\n{y}")),
        (Some(x), None) => Some(x.to_string()),
        (None, Some(y)) => Some(y.to_string()),
        (None, None) => None,
    }
}

impl StatePatch {
    /// Compose two sequential [`StatePatch`] values so applying `self.merge(rhs)` is equivalent to
    /// applying `self` followed by `rhs` via [`TurnState::apply_patch`].
    pub fn merge(&self, rhs: &Self) -> Self {
        let tainted = if self.tainted == Some(true) || rhs.tainted == Some(true) {
            Some(true)
        } else {
            rhs.tainted.or(self.tainted)
        };
        // `self` prepends A (`A\nS`), then `rhs` prepends B (`B\nA\nS`).
        let prepend_system =
            join_trimmed_prompt(rhs.prepend_system.as_deref(), self.prepend_system.as_deref());
        // `self` appends A (`S\nA`), then `rhs` appends B (`S\nA\nB`).
        let append_system =
            join_trimmed_prompt(self.append_system.as_deref(), rhs.append_system.as_deref());
        let allow_tools = match (&self.allow_tools, &rhs.allow_tools) {
            (Some(a), Some(b)) => {
                Some(a.iter().filter(|x| b.iter().any(|y| y == *x)).cloned().collect())
            }
            (Some(a), None) => Some(a.clone()),
            (None, Some(b)) => Some(b.clone()),
            (None, None) => None,
        };
        let deny_tools = match (&self.deny_tools, &rhs.deny_tools) {
            (Some(a), Some(b)) => {
                let mut u = a.clone();
                for x in b {
                    if !u.iter().any(|y| y == x) {
                        u.push(x.clone());
                    }
                }
                Some(u)
            }
            (Some(a), None) => Some(a.clone()),
            (None, Some(b)) => Some(b.clone()),
            (None, None) => None,
        };
        let (replace_messages, append_messages) = match &rhs.replace_messages {
            Some(rm) => (Some(rm.clone()), rhs.append_messages.clone()),
            None => {
                let mut app =
                    Vec::with_capacity(self.append_messages.len() + rhs.append_messages.len());
                app.extend(self.append_messages.iter().cloned());
                app.extend(rhs.append_messages.iter().cloned());
                (self.replace_messages.clone(), app)
            }
        };
        let mut plugin_state_patch = self.plugin_state_patch.clone();
        plugin_state_patch.extend(rhs.plugin_state_patch.iter().map(|(k, v)| (k.clone(), v.clone())));
        Self {
            prepend_system,
            append_system,
            allow_tools,
            deny_tools,
            tainted,
            replace_messages,
            append_messages,
            plugin_state_patch,
        }
    }

    pub fn merge_all<'a>(patches: impl IntoIterator<Item = &'a Self>) -> Option<Self> {
        let mut iter = patches.into_iter();
        let first = iter.next()?.clone();
        Some(iter.fold(first, |acc, p| acc.merge(p)))
    }
}

/// Agent conversation & turn state (stored in [`Context::extensions`]; wire-compatible with OOP v1
/// `event/handle` and persisted Tape JSONL headers/records).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TurnState {
    pub turns: u64,
    pub shutting_down: bool,
    /// Sticky untrusted-input taint flag: when `true`, `ToolPolicy` clamps `max_door` to `Read`.
    pub tainted: bool,
    /// When `true`, `apply_tool_policy_now` keeps wire `tool_specs` intact for KV-cache prefix
    /// parity while call-time authorization (`ToolAuthorizer` / `tool.call` hooks) still enforces
    /// all restrictions.
    #[serde(default, skip_serializing_if = "crate::is_false")]
    pub preserve_wire_tool_specs: bool,
    #[serde(default, with = "arc_vec_serde")]
    pub messages: Arc<Vec<Message>>,
    pub plugin_state: BTreeMap<String, Value>,
    pub system_prompt: String,
    pub tool_specs: Vec<Value>,
}

impl TurnState {
    pub fn apply_patch(&mut self, patch: StatePatch) {
        if patch.tainted == Some(true) {
            self.tainted = true;
        }
        for (prepend, raw) in [(true, patch.prepend_system), (false, patch.append_system)] {
            if let Some(t) = raw.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
                self.system_prompt = match (self.system_prompt.trim().is_empty(), prepend) {
                    (true, _) => t.to_string(),
                    (false, true) => format!("{t}\n{}", self.system_prompt),
                    (false, false) => format!("{}\n{t}", self.system_prompt),
                };
            }
        }
        if let Some(allow) = patch.allow_tools {
            self.tool_specs
                .retain(|v| v["name"].as_str().is_some_and(|n| allow.iter().any(|a| a == n)));
            crate::sort_tool_specs(&mut self.tool_specs);
        }
        if let Some(deny) = patch.deny_tools {
            self.tool_specs
                .retain(|v| v["name"].as_str().is_none_or(|n| !deny.iter().any(|d| d == n)));
            crate::sort_tool_specs(&mut self.tool_specs);
        }
        if let Some(msgs) = patch.replace_messages {
            self.messages = Arc::new(msgs);
        }
        if !patch.append_messages.is_empty() {
            Arc::make_mut(&mut self.messages).extend(patch.append_messages);
        }
        for (k, v) in patch.plugin_state_patch {
            self.plugin_state.insert(k, v);
        }
    }
}

/// Parameters suspending an active turn step in memory until a matching event or timer wakes it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TurnPark {
    pub reason: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wake_on: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_after_ms: Option<u64>,
    /// Optional stagger delay in ms applied after waking on any pattern in [`Self::jitter_on`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jitter_ms: Option<u64>,
    /// Event patterns (e.g. shared broadcast wakes) that trigger [`Self::jitter_ms`] before retry.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub jitter_on: Vec<String>,
}

impl TurnPark {
    pub fn new<I, S>(reason: impl Into<String>, wake_on: I, wake_after_ms: Option<u64>) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut deduped = Vec::new();
        for w in wake_on {
            let s = w.into();
            let t = s.trim();
            if !t.is_empty() && !deduped.iter().any(|x| x == t) {
                deduped.push(t.to_string());
            }
        }
        Self {
            reason: reason.into(),
            wake_on: deduped,
            wake_after_ms,
            jitter_ms: None,
            jitter_on: Vec::new(),
        }
    }

    pub fn with_jitter<I, S>(mut self, jitter_ms: u64, jitter_on: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.jitter_ms = (jitter_ms > 0).then_some(jitter_ms);
        let mut deduped = Vec::new();
        for p in jitter_on {
            let s = p.into();
            let t = s.trim();
            if !t.is_empty() && !deduped.iter().any(|x| x == t) {
                deduped.push(t.to_string());
            }
        }
        self.jitter_on = deduped;
        self
    }

    pub fn merge(lhs: &Self, rhs: &Self) -> Self {
        let reason = if !lhs.reason.trim().is_empty() {
            lhs.reason.clone()
        } else {
            rhs.reason.clone()
        };
        let mut wake_on = lhs.wake_on.clone();
        for w in &rhs.wake_on {
            if !w.trim().is_empty() && !wake_on.contains(w) {
                wake_on.push(w.clone());
            }
        }
        let wake_after_ms = match (lhs.wake_after_ms, rhs.wake_after_ms) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        let jitter_ms = match (lhs.jitter_ms, rhs.jitter_ms) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        let mut jitter_on = lhs.jitter_on.clone();
        for p in &rhs.jitter_on {
            if !p.trim().is_empty() && !jitter_on.contains(p) {
                jitter_on.push(p.clone());
            }
        }
        Self { reason, wake_on, wake_after_ms, jitter_ms, jitter_on }
    }
}

/// Generic domain-free step recovery directive returned by policy [`impromptu_core::Func`]s on
/// `model.call`, `model.error`, `tool.error`, and `turn.error`.
///
/// Composes with strict precedence `Fail > Park > Retry`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum StepDecision {
    Retry {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after_ms: Option<u64>,
    },
    Park(TurnPark),
    Fail {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
}

impl StepDecision {
    pub fn retry(after_ms: Option<u64>) -> Self {
        Self::Retry { after_ms }
    }

    pub fn park(park: TurnPark) -> Self {
        Self::Park(park)
    }

    pub fn fail(reason: Option<String>) -> Self {
        Self::Fail {
            reason: reason.map(|r| r.trim().to_string()).filter(|r| !r.is_empty()),
        }
    }

    pub fn merge(lhs: &Self, rhs: &Self) -> Self {
        match (lhs, rhs) {
            (Self::Fail { reason: a }, Self::Fail { reason: b }) => Self::Fail {
                reason: a
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| b.clone().filter(|s| !s.trim().is_empty())),
            },
            (f @ Self::Fail { .. }, _) | (_, f @ Self::Fail { .. }) => f.clone(),
            (Self::Park(a), Self::Park(b)) => Self::Park(TurnPark::merge(a, b)),
            (p @ Self::Park(_), _) | (_, p @ Self::Park(_)) => p.clone(),
            (Self::Retry { after_ms: a }, Self::Retry { after_ms: b }) => Self::Retry {
                after_ms: match (*a, *b) {
                    (Some(x), Some(y)) => Some(x.max(y)),
                    (x, y) => x.or(y),
                },
            },
        }
    }

    pub fn merge_opt(lhs: Option<&Self>, rhs: Option<&Self>) -> Option<Self> {
        match (lhs, rhs) {
            (Some(a), Some(b)) => Some(Self::merge(a, b)),
            (Some(a), None) => Some(a.clone()),
            (None, Some(b)) => Some(b.clone()),
            (None, None) => None,
        }
    }
}

/// Ordered state transformation recorded inside [`TurnDirective`].
#[derive(Debug, Clone, PartialEq)]
pub enum TurnMutation {
    Next(Box<TurnState>),
    Patch(StatePatch),
    StatePatch(BTreeMap<String, Option<Value>>),
}

/// Additive turn-control directive stored in [`Output::extensions`] and composed across multiple
/// [`impromptu_core::Func`] handlers on the same event via [`TurnDirective::merge`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TurnDirective {
    pub mutations: Vec<TurnMutation>,
    pub retry: bool,
    pub compact: bool,
    pub decision: Option<StepDecision>,
}

impl TurnDirective {
    pub fn from_patch(patch: StatePatch) -> Self {
        Self {
            mutations: vec![TurnMutation::Patch(patch)],
            retry: false,
            compact: false,
            decision: None,
        }
    }

    pub fn from_next(next: TurnState) -> Self {
        Self {
            mutations: vec![TurnMutation::Next(Box::new(next))],
            retry: false,
            compact: false,
            decision: None,
        }
    }

    pub fn from_decision(decision: StepDecision) -> Self {
        let retry = matches!(decision, StepDecision::Retry { .. });
        Self { mutations: Vec::new(), retry, compact: false, decision: Some(decision) }
    }

    pub fn merge(lhs: &Self, rhs: &Self) -> Self {
        let mut mutations = Vec::with_capacity(lhs.mutations.len() + rhs.mutations.len());
        mutations.extend(lhs.mutations.iter().cloned());
        mutations.extend(rhs.mutations.iter().cloned());
        let decision = StepDecision::merge_opt(lhs.decision.as_ref(), rhs.decision.as_ref());
        let retry = (lhs.retry || rhs.retry)
            && !matches!(decision, Some(StepDecision::Park(_) | StepDecision::Fail { .. }));
        Self {
            mutations,
            retry,
            compact: lhs.compact || rhs.compact,
            decision,
        }
    }

    pub fn is_noop(&self) -> bool {
        self.mutations.is_empty() && !self.retry && !self.compact && self.decision.is_none()
    }

    pub fn retry_hint(&self) -> bool {
        if matches!(self.decision, Some(StepDecision::Park(_) | StepDecision::Fail { .. })) {
            return false;
        }
        matches!(self.decision, Some(StepDecision::Retry { .. }))
            || self.retry
            || self.mutations.iter().any(|m| match m {
                TurnMutation::Next(_) => true,
                TurnMutation::Patch(p) => p.replace_messages.is_some(),
                TurnMutation::StatePatch(_) => false,
            })
    }

    /// Resolve the effective [`StepDecision`] on an error/recovery hook, folding legacy
    /// `retry = true` / `replace_messages` rewrites into `StepDecision::Retry { after_ms: None }`.
    pub fn effective_decision(&self) -> Option<StepDecision> {
        self.decision
            .clone()
            .or_else(|| self.retry_hint().then_some(StepDecision::Retry { after_ms: None }))
    }

    pub fn has_taint(&self) -> bool {
        self.mutations.iter().any(|m| match m {
            TurnMutation::Next(s) => s.tainted,
            TurnMutation::Patch(p) => p.tainted == Some(true),
            TurnMutation::StatePatch(_) => false,
        })
    }

    pub fn last_next(&self) -> Option<&TurnState> {
        self.mutations.iter().rev().find_map(|m| match m {
            TurnMutation::Next(s) => Some(s.as_ref()),
            TurnMutation::Patch(_) | TurnMutation::StatePatch(_) => None,
        })
    }

    pub fn patches(&self) -> impl Iterator<Item = &StatePatch> {
        self.mutations.iter().filter_map(|m| match m {
            TurnMutation::Patch(p) => Some(p),
            TurnMutation::Next(_) | TurnMutation::StatePatch(_) => None,
        })
    }

    /// Collapse ordered [`TurnMutation::Next`] and [`TurnMutation::Patch`] entries into a single
    /// `(Option<TurnState>, Option<StatePatch>)` pair using [`StatePatch::merge_all`], preserving
    /// monotonic `tainted` across any earlier patch or snapshot.
    pub fn collapse_next_and_patch(&self) -> (Option<TurnState>, Option<StatePatch>) {
        let mut last_next: Option<TurnState> = None;
        let mut patches: Vec<&StatePatch> = Vec::new();
        let mut sticky_taint = false;
        for m in &self.mutations {
            match m {
                TurnMutation::Next(s) => {
                    sticky_taint |= s.tainted;
                    let mut snap = (**s).clone();
                    snap.tainted |= sticky_taint;
                    last_next = Some(snap);
                    patches.clear();
                }
                TurnMutation::Patch(p) => {
                    sticky_taint |= p.tainted == Some(true);
                    patches.push(p);
                }
                TurnMutation::StatePatch(sp) => {
                    if let Some(ref mut snap) = last_next {
                        if let Some(merged) = StatePatch::merge_all(patches.drain(..)) {
                            snap.apply_patch(merged);
                        }
                        for (k, v) in sp {
                            match v {
                                Some(val) => drop(snap.plugin_state.insert(k.clone(), val.clone())),
                                None => drop(snap.plugin_state.remove(k)),
                            }
                        }
                    }
                }
            }
        }
        (last_next, StatePatch::merge_all(patches))
    }

    /// Fold all ordered mutations onto `state` (enforcing monotonic `tainted`) and return any
    /// resulting `plugin_state` key-value diff (`Some` upsert, `None` delete from `Next`).
    pub fn apply_to(&self, state: &mut TurnState) -> BTreeMap<String, Option<Value>> {
        let mut kv_diff = BTreeMap::new();
        for m in &self.mutations {
            let was_tainted = state.tainted;
            match m {
                TurnMutation::Next(next) => {
                    let prev_keys: Vec<String> = state.plugin_state.keys().cloned().collect();
                    *state = (**next).clone();
                    for k in prev_keys {
                        if !state.plugin_state.contains_key(&k) {
                            kv_diff.insert(k, None);
                        }
                    }
                    for (k, v) in &state.plugin_state {
                        kv_diff.insert(k.clone(), Some(v.clone()));
                    }
                }
                TurnMutation::Patch(patch) => {
                    for (k, v) in &patch.plugin_state_patch {
                        kv_diff.insert(k.clone(), Some(v.clone()));
                    }
                    state.apply_patch(patch.clone());
                }
                TurnMutation::StatePatch(sp) => {
                    for (k, v) in sp {
                        match v {
                            Some(val) => {
                                state.plugin_state.insert(k.clone(), val.clone());
                                kv_diff.insert(k.clone(), Some(val.clone()));
                            }
                            None => {
                                state.plugin_state.remove(k);
                                kv_diff.insert(k.clone(), None);
                            }
                        }
                    }
                }
            }
            state.tainted |= was_tainted;
        }
        kv_diff
    }
}
