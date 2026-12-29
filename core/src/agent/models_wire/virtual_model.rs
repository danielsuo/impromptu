//! Pure zero-I/O declarative virtual-model configuration DTOs (`[[models.virtual]]`),
//! [`BranchScope`], [`StickyPolicy`], and deterministic session-sharded candidate ordering.
//!
//! State-key percent-encoding stays in `packages/models` so `core::agent` stays isolated from
//! `core::state`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub const DEFAULT_SESSION_ID: &str = "default";
pub const DEFAULT_BRANCH_ID: &str = "main";

fn non_empty(raw: &str) -> Option<&str> {
    let t = raw.trim();
    (!t.is_empty()).then_some(t)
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
}

/// Prefix-cache stickiness discipline applied around a virtual model's resolver.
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
    /// Invoke the resolver on every route reason with the current virtual-model state so the
    /// resolver controls stickiness directly (`direct` still defaults to non-persisting).
    ResolverControlled,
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
}

/// Minimal `[models]` config projection carrying only `[[models.virtual]]` declarations.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct ModelsVirtualSection {
    #[serde(default, rename = "virtual")]
    pub virtual_models: Vec<DeclarativeVirtualModel>,
}

impl ModelsVirtualSection {
    /// Validates every entry, trims each `id`, and returns them keyed by canonical `id`.
    pub fn into_validated_map(self) -> Result<BTreeMap<String, DeclarativeVirtualModel>, String> {
        let mut out = BTreeMap::new();
        for mut vm in self.virtual_models {
            vm.validate()?;
            let id = vm.id.trim().to_string();
            vm.id = id.clone();
            out.insert(id, vm);
        }
        Ok(out)
    }
}
