//! In-turn tool-less `advisor` consultation tool (`packages/models/`).
//!
//! Invokes a stronger model directly over bounded executor context with `tools: &[]` and
//! [`RouteReason::Direct`] without mutating `ModelSlot`, `models.active`/`model_hint`, or branch
//! `models.virtual.*` state, under atomic per-turn/per-branch call, token, and timeout budgets.

use crate::policy::active_router_from_ctx;
use crate::router::ModelRouter;
use crate::virtual_model::{
    resolve_branch_lineage_from_state, BranchScope, RouteReason, STATE_MODELS_BRANCH,
    STATE_TAPE_META,
};
use impromptu_core::agent::model::{ModelSlot, TurnTranscriptSnapshot};
use impromptu_core::agent::models_wire::{reply_usage, Usage};
use impromptu_core::agent::{Message, Model, ModelReply, StreamChunk};
use impromptu_core::annotate_contract;
use impromptu_core::plugin::ToolDecl;
use impromptu_core::rpc::schema::schema_for;
use impromptu_core::tool::{glob_match, ContextToolExt, DoorClass, FuncToolExt};
use impromptu_core::{Context, Event, Func, Input, Output, StateFn};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

pub const ADVISOR_TOOL_NAME: &str = "advisor";
/// Telemetry event emitted after every completed tool-less `advisor` consultation.
pub const EVENT_MODEL_ADVISOR_COMPLETED: &str = "model.advisor.completed";
/// Route tag recorded on [`EVENT_MODEL_ADVISOR_COMPLETED`] payloads.
pub const ADVISOR_ROUTE: &str = "advisor";
pub const ADVISOR_TOOL_DESCRIPTION: &str = "Consult a stronger advisor model with no tools over the current conversation context for concise strategic guidance, architecture/plan verification, or tricky decisions.";

pub const DEFAULT_ADVISOR_SYSTEM_PROMPT: &str = "\
You are a senior technical advisor consulted mid-turn by an executor agent. \
You have no tools and cannot take actions directly. Review the conversation and progress so far, \
then respond with concise, concrete, high-signal strategic guidance the executor can act on \
immediately (key decision, pitfalls/edge cases to avoid, and recommended next steps). \
Do not repeat full file contents or ask the user questions directly.";

pub const DEFAULT_ADVISOR_MAX_CALLS_PER_TURN: u32 = 3;
pub const DEFAULT_ADVISOR_MAX_OUTPUT_TOKENS: u64 = 1024;
pub const DEFAULT_ADVISOR_MAX_CONTEXT_TOKENS: u64 = 16_384;
pub const DEFAULT_ADVISOR_MAX_TOTAL_TOKENS: u64 = 32_768;
pub const DEFAULT_ADVISOR_TIMEOUT_MS: u64 = 60_000;

const DEFAULT_CONSULTATION_PROMPT: &str = "Review the conversation and progress so far and give concise, actionable strategic guidance for the executor's next steps.";
const MAX_TOOL_ARG_PREVIEW_CHARS: usize = 400;
const MAX_SINGLE_TOOL_RESULT_CHARS: usize = 4_000;
const TRUNCATION_SUFFIX: &str = " [truncated to advisor output budget]";

/// Input schema for `advisor` (`advisor({})` or `advisor({"question": "...", "focus": "..."})`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct AdvisorArgs {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focus: Option<String>,
}

/// Explicit configuration and bounded budgets for `advisor` (`[models.advisor]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct AdvisorConfig {
    pub enabled: bool,
    pub model: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cmd: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    pub max_calls_per_turn: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_calls_per_branch: Option<u32>,
    pub max_output_tokens: u64,
    pub max_context_tokens: u64,
    pub max_total_tokens: u64,
    pub timeout_ms: u64,
}

impl Default for AdvisorConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            model: String::new(),
            cmd: Vec::new(),
            system_prompt: None,
            max_calls_per_turn: DEFAULT_ADVISOR_MAX_CALLS_PER_TURN,
            max_calls_per_branch: None,
            max_output_tokens: DEFAULT_ADVISOR_MAX_OUTPUT_TOKENS,
            max_context_tokens: DEFAULT_ADVISOR_MAX_CONTEXT_TOKENS,
            max_total_tokens: DEFAULT_ADVISOR_MAX_TOTAL_TOKENS,
            timeout_ms: DEFAULT_ADVISOR_TIMEOUT_MS,
        }
    }
}

impl AdvisorConfig {
    pub fn new(model: impl Into<String>) -> Self {
        Self { model: model.into().trim().to_string(), ..Self::default() }
    }
    pub fn with_system_prompt(mut self, prompt: impl Into<String>) -> Self {
        let p = prompt.into();
        self.system_prompt = (!p.trim().is_empty()).then_some(p);
        self
    }
    pub fn with_max_calls_per_turn(mut self, n: u32) -> Self { self.max_calls_per_turn = n; self }
    pub fn with_max_calls_per_branch(mut self, n: u32) -> Self { self.max_calls_per_branch = Some(n); self }
    pub fn with_max_output_tokens(mut self, n: u64) -> Self { self.max_output_tokens = n; self }
    pub fn with_max_context_tokens(mut self, n: u64) -> Self { self.max_context_tokens = n; self }
    pub fn with_max_total_tokens(mut self, n: u64) -> Self { self.max_total_tokens = n; self }
    pub fn with_timeout_ms(mut self, ms: u64) -> Self { self.timeout_ms = ms; self }

    pub fn effective_system_prompt(&self) -> &str {
        self.system_prompt.as_deref().map(str::trim).filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_ADVISOR_SYSTEM_PROMPT)
    }

    pub fn validate(&self) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        if self.model.trim().is_empty() && self.cmd.is_empty() {
            return Err("advisor config requires a non-empty 'model' identifier".into());
        }
        if self.cmd.iter().any(|c| c.trim().is_empty()) {
            return Err("advisor config 'cmd' entries must not be empty".into());
        }
        for (name, val) in [
            ("max_calls_per_turn", u64::from(self.max_calls_per_turn)),
            ("max_output_tokens", self.max_output_tokens),
            ("max_context_tokens", self.max_context_tokens),
            ("max_total_tokens", self.max_total_tokens),
            ("timeout_ms", self.timeout_ms),
        ] {
            if val == 0 {
                return Err(format!("advisor config '{name}' must be >= 1"));
            }
        }
        if self.max_calls_per_branch == Some(0) {
            return Err("advisor config 'max_calls_per_branch' must be >= 1 when set".into());
        }
        if self.max_output_tokens > self.max_total_tokens {
            return Err(format!(
                "advisor config 'max_output_tokens' ({}) must not exceed 'max_total_tokens' ({})",
                self.max_output_tokens, self.max_total_tokens
            ));
        }
        Ok(())
    }
}

/// Read-only budget accounting snapshot for a single `(session, branch)` and turn.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdvisorBudgetSnapshot {
    pub scope: BranchScope,
    pub turn: u64,
    pub turn_calls: u32,
    pub branch_calls: u32,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub remaining_turn_calls: u32,
    pub remaining_branch_calls: Option<u32>,
    pub remaining_total_tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct LedgerKey {
    router_instance_id: u64,
    scope: BranchScope,
}

#[derive(Debug, Clone, Default)]
struct BranchBudgetEntry {
    turn_calls: BTreeMap<u64, u32>,
    branch_calls: u32,
    in_flight: u32,
    reserved_tokens: u64,
    input_tokens: u64,
    output_tokens: u64,
    total_tokens: u64,
}

/// Thread-safe per-branch call & token ledger shared by an [`Advisor`] instance.
#[derive(Clone, Default)]
pub struct AdvisorLedger(Arc<Mutex<BTreeMap<LedgerKey, BranchBudgetEntry>>>);

impl AdvisorLedger {
    fn reserve(
        &self,
        cfg: &AdvisorConfig,
        key: &LedgerKey,
        turn: u64,
        estimated_input_tokens: u64,
    ) -> Result<(), String> {
        let mut map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let entry = map.entry(key.clone()).or_default();
        let turn_used = entry.turn_calls.get(&turn).copied().unwrap_or(0);
        if turn_used >= cfg.max_calls_per_turn {
            return Err(format!(
                "advisor budget exceeded: max_calls_per_turn ({}) reached on turn {turn}",
                cfg.max_calls_per_turn
            ));
        }
        if let Some(branch_cap) = cfg.max_calls_per_branch {
            if entry.branch_calls >= branch_cap {
                return Err(format!(
                    "advisor budget exceeded: max_calls_per_branch ({branch_cap}) reached for branch '{}/{}'",
                    key.scope.session_id, key.scope.branch_id
                ));
            }
        }
        let committed_plus_reserved = entry.total_tokens.saturating_add(entry.reserved_tokens);
        if committed_plus_reserved >= cfg.max_total_tokens
            || committed_plus_reserved.saturating_add(estimated_input_tokens) > cfg.max_total_tokens
        {
            return Err(format!(
                "advisor budget exceeded: token budget ({}/{}) exhausted for branch '{}/{}' (estimated input: {estimated_input_tokens})",
                committed_plus_reserved,
                cfg.max_total_tokens,
                key.scope.session_id,
                key.scope.branch_id
            ));
        }
        entry.turn_calls.insert(turn, turn_used.saturating_add(1));
        entry.branch_calls = entry.branch_calls.saturating_add(1);
        entry.in_flight = entry.in_flight.saturating_add(1);
        entry.reserved_tokens = entry.reserved_tokens.saturating_add(estimated_input_tokens);
        Ok(())
    }

    fn settle(
        &self,
        key: &LedgerKey,
        reserved_input: u64,
        actual_input: u64,
        actual_output: u64,
    ) {
        let mut map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = map.get_mut(key) {
            entry.in_flight = entry.in_flight.saturating_sub(1);
            entry.reserved_tokens = entry.reserved_tokens.saturating_sub(reserved_input);
            entry.input_tokens = entry.input_tokens.saturating_add(actual_input);
            entry.output_tokens = entry.output_tokens.saturating_add(actual_output);
            entry.total_tokens = entry
                .total_tokens
                .saturating_add(actual_input.saturating_add(actual_output));
        }
    }

    pub fn snapshot(
        &self,
        cfg: &AdvisorConfig,
        router_instance_id: u64,
        scope: &BranchScope,
        turn: u64,
    ) -> AdvisorBudgetSnapshot {
        let map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let key = LedgerKey { router_instance_id, scope: scope.clone() };
        let (tc, bc, in_t, out_t, tot_t) = match map.get(&key) {
            Some(e) => (
                e.turn_calls.get(&turn).copied().unwrap_or(0),
                e.branch_calls,
                e.input_tokens,
                e.output_tokens,
                e.total_tokens,
            ),
            None => (0, 0, 0, 0, 0),
        };
        AdvisorBudgetSnapshot {
            scope: scope.clone(),
            turn,
            turn_calls: tc,
            branch_calls: bc,
            input_tokens: in_t,
            output_tokens: out_t,
            total_tokens: tot_t,
            remaining_turn_calls: cfg.max_calls_per_turn.saturating_sub(tc),
            remaining_branch_calls: cfg.max_calls_per_branch.map(|c| c.saturating_sub(bc)),
            remaining_total_tokens: cfg.max_total_tokens.saturating_sub(tot_t),
        }
    }

    pub fn clear(&self) { self.0.lock().unwrap_or_else(|e| e.into_inner()).clear(); }
}

pub fn advisor_parameters_schema() -> Value { schema_for::<AdvisorArgs>() }

pub fn advisor_tool_schema() -> Value {
    json!({
        "name": ADVISOR_TOOL_NAME,
        "description": ADVISOR_TOOL_DESCRIPTION,
        "parameters": advisor_parameters_schema(),
    })
}

pub fn advisor_tool_decl() -> ToolDecl {
    ToolDecl {
        name: ADVISOR_TOOL_NAME.to_string(),
        description: ADVISOR_TOOL_DESCRIPTION.to_string(),
        parameters: advisor_parameters_schema(),
        door: Some(DoorClass::Read.as_str().to_string()),
        ..Default::default()
    }
}

/// Deterministic conservative token estimate (`ceil(chars / 4)`).
pub fn estimate_text_tokens(text: &str) -> u64 {
    (text.chars().count() as u64).saturating_add(3) / 4
}

pub fn estimate_messages_tokens(messages: &[Message]) -> u64 {
    messages.iter().map(|m| estimate_text_tokens(&m.content).saturating_add(4)).fold(0, u64::saturating_add)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let prefix: String = text.chars().take(max_chars.saturating_sub(3)).collect();
    format!("{prefix}...")
}

fn usage_u64(u: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter().find_map(|k| u[k].as_u64())
}

fn extract_reply_token_usage(reply: &ModelReply, fallback_in: u64, final_text: &str) -> (u64, u64) {
    let est_out = || estimate_text_tokens(final_text).max(1);
    let canonical = reply_usage(reply);
    if canonical.has_tokens() {
        let in_t = if canonical.tokens_in > 0 { canonical.tokens_in } else { fallback_in };
        let out_t = canonical.tokens_out.saturating_add(canonical.tokens_thought);
        return (in_t, if out_t > 0 { out_t } else { est_out() });
    }
    let Some(u) = reply.meta.get("usage").filter(|v| v.is_object()) else {
        return (fallback_in, est_out());
    };
    let in_t = usage_u64(u, &["input_tokens", "prompt_tokens", "prompt_token_count"]);
    let out_t = usage_u64(u, &["output_tokens", "completion_tokens", "candidates_token_count"]);
    let th_t = usage_u64(u, &["reasoning_tokens", "thoughts_token_count"]).unwrap_or(0);
    match (in_t, out_t) {
        (Some(i), Some(o)) => (i, o.saturating_add(th_t)),
        (Some(i), None) => (i, est_out().saturating_add(th_t)),
        (None, Some(o)) => (fallback_in, o.saturating_add(th_t)),
        (None, None) => match usage_u64(u, &["total_tokens", "total_token_count"]) {
            Some(total) => (fallback_in.min(total), total.saturating_sub(fallback_in.min(total))),
            None => (fallback_in, est_out()),
        },
    }
}

fn extract_advisor_usage(
    reply: &ModelReply,
    target_model: &str,
    billed_in: u64,
    billed_out: u64,
) -> Usage {
    let mut u = reply_usage(reply);
    let nested = reply.meta.get("usage").filter(|v| v.is_object());
    if !u.has_tokens() {
        let th_t = nested
            .and_then(|m| usage_u64(m, &["reasoning_tokens", "thoughts_token_count"]))
            .unwrap_or(0);
        let cached_t = nested
            .and_then(|m| {
                usage_u64(m, &["cached_tokens", "cache_read_input_tokens", "tokens_cached"])
            })
            .unwrap_or(0);
        u.tokens_in = billed_in;
        u.tokens_thought = th_t.min(billed_out);
        u.tokens_out = billed_out.saturating_sub(u.tokens_thought);
        u.tokens_cached = cached_t.min(u.tokens_in);
    } else {
        if u.tokens_in == 0 {
            u.tokens_in = billed_in;
        }
        if u.tokens_out == 0 && u.tokens_thought == 0 {
            u.tokens_out = billed_out;
        }
    }
    if u.cost_usd.is_none() {
        u.cost_usd = nested
            .and_then(|m| m.get("cost_usd"))
            .and_then(Value::as_f64)
            .filter(|c| c.is_finite() && *c >= 0.0);
    }
    u.model = u
        .model
        .filter(|m| !m.trim().is_empty())
        .or_else(|| Some(target_model.trim().to_string()));
    u.endpoint =
        u.endpoint.filter(|e| !e.trim().is_empty()).or_else(|| Some("models.advisor".to_string()));
    u
}

fn enforce_output_token_cap(text: &str, max_output_tokens: u64, reported_out: Option<u64>) -> String {
    let est = reported_out.unwrap_or(0).max(estimate_text_tokens(text));
    if est <= max_output_tokens {
        return text.to_string();
    }
    if max_output_tokens == 0 {
        return String::new();
    }
    let scaled_bytes = usize::try_from(
        (text.len() as u128).saturating_mul(max_output_tokens as u128) / (est.max(1) as u128),
    )
    .unwrap_or(text.len());
    let max_bytes =
        usize::try_from(max_output_tokens.saturating_mul(4)).unwrap_or(usize::MAX).min(scaled_bytes);
    let mut end = text.len().min(max_bytes);
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    while end > 0 && estimate_text_tokens(&text[..end]) > max_output_tokens {
        end -= 1;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
    }
    format!("{}{TRUNCATION_SUFFIX}", text[..end].trim_end())
}

fn push_coalesced(out: &mut Vec<Message>, role: &str, text: String) {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }
    if let Some(last) = out.last_mut().filter(|m| m.role == role) {
        last.content.push_str("\n\n");
        last.content.push_str(trimmed);
        return;
    }
    let mut msg = Message::user(trimmed);
    msg.role = role.to_string();
    out.push(msg);
}

/// Extracts unique, non-empty executor tool names (excluding `"advisor"`) from tool spec JSONs.
pub fn extract_executor_tool_names(tool_specs: &[Value]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for spec in tool_specs {
        let name = spec
            .as_str()
            .or_else(|| spec.get("name").and_then(Value::as_str))
            .or_else(|| spec.get("function").and_then(|f| f.get("name")).and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != ADVISOR_TOOL_NAME);
        if let Some(n) = name.filter(|n| !out.iter().any(|x| x == n)) {
            out.push(n.to_string());
        }
    }
    out
}

/// Projects `history` and `args` into a clean, tool-free advisor prompt bounded by `max_context_tokens`.
pub fn build_advisor_messages(
    history: &[Message],
    system_prompt: &str,
    args: &AdvisorArgs,
    max_context_tokens: u64,
) -> Vec<Message> {
    build_advisor_messages_with_tools(history, &[], system_prompt, args, max_context_tokens)
}

/// Projects `history`, optional read-only executor `tool_names` (excluding `"advisor"`), and `args`
/// into a tool-less advisor prompt bounded by `max_context_tokens`.
pub fn build_advisor_messages_with_tools(
    history: &[Message],
    tool_names: &[String],
    system_prompt: &str,
    args: &AdvisorArgs,
    max_context_tokens: u64,
) -> Vec<Message> {
    let mut dialogue: Vec<Message> = Vec::new();
    let mut call_names: BTreeMap<String, String> = BTreeMap::new();

    for (idx, m) in history.iter().enumerate() {
        let is_last = idx + 1 == history.len();
        match m.role.as_str() {
            "system" => {
                if !m.content.trim().is_empty() {
                    push_coalesced(
                        &mut dialogue,
                        "user",
                        format!(
                            "[Executor system context]\n{}",
                            truncate_chars(m.content.trim(), MAX_SINGLE_TOOL_RESULT_CHARS)
                        ),
                    );
                }
            }
            "model" | "assistant" => {
                let mut parts: Vec<String> = Vec::new();
                if !m.content.trim().is_empty() {
                    parts.push(m.content.trim().to_string());
                }
                for c in &m.calls {
                    if !c.id.is_empty() {
                        call_names.insert(c.id.clone(), c.name.clone());
                    }
                    if is_last && c.name == ADVISOR_TOOL_NAME {
                        continue;
                    }
                    let compact_args =
                        serde_json::to_string(&c.args).unwrap_or_else(|_| "{}".into());
                    parts.push(format!(
                        "[Tool call: {}({})]",
                        c.name,
                        truncate_chars(&compact_args, MAX_TOOL_ARG_PREVIEW_CHARS)
                    ));
                }
                if !parts.is_empty() {
                    push_coalesced(&mut dialogue, "model", parts.join("\n"));
                }
            }
            _ => {
                let mut parts: Vec<String> = Vec::new();
                if !m.content.trim().is_empty() {
                    parts.push(m.content.trim().to_string());
                }
                for r in &m.results {
                    let label = if !r.name.is_empty() {
                        r.name.as_str()
                    } else {
                        call_names.get(&r.id).map(String::as_str).unwrap_or("tool")
                    };
                    let (status, body) = match &r.output {
                        Ok(s) => ("", s.as_str()),
                        Err(e) => (" error", e.as_str()),
                    };
                    parts.push(format!(
                        "[Tool result ({label}{status})]: {}",
                        truncate_chars(body.trim(), MAX_SINGLE_TOOL_RESULT_CHARS)
                    ));
                }
                if !parts.is_empty() {
                    push_coalesced(&mut dialogue, "user", parts.join("\n"));
                }
            }
        }
    }

    let question = args.question.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let focus = args.focus.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let mut consult = match (question, focus) {
        (Some(q), Some(f)) => format!("[Advisor consultation]\nQuestion: {q}\nFocus: {f}"),
        (Some(q), None) => format!("[Advisor consultation]\nQuestion: {q}"),
        (None, Some(f)) => {
            format!("[Advisor consultation]\n{DEFAULT_CONSULTATION_PROMPT}\nFocus: {f}")
        }
        (None, None) => format!("[Advisor consultation]\n{DEFAULT_CONSULTATION_PROMPT}"),
    };
    let filtered_tools: Vec<&str> = tool_names
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != ADVISOR_TOOL_NAME)
        .collect();
    if !filtered_tools.is_empty() {
        let joined = truncate_chars(&filtered_tools.join(", "), MAX_TOOL_ARG_PREVIEW_CHARS);
        consult.push_str(&format!("\nExecutor available tools: {joined}"));
    }

    // Enforce `max_context_tokens` by preserving the system prompt, the consultation prompt, the
    // initial user goal (when it fits), and the most recent dialogue suffix.
    let sys_msg = Message {
        role: "system".into(),
        content: system_prompt.trim().to_string(),
        ..Default::default()
    };
    let fixed_tokens = estimate_text_tokens(&sys_msg.content)
        .saturating_add(estimate_text_tokens(&consult))
        .saturating_add(8);
    let mut history_budget = max_context_tokens.saturating_sub(fixed_tokens);

    let selected: Vec<Message> = if history_budget == 0 || dialogue.is_empty() {
        Vec::new()
    } else {
        let total_hist: u64 = dialogue
            .iter()
            .map(|m| estimate_text_tokens(&m.content).saturating_add(4))
            .fold(0u64, u64::saturating_add);
        if total_hist <= history_budget {
            dialogue
        } else {
            let mut kept_rev: Vec<Message> = Vec::new();
            let first_user_idx = dialogue.iter().position(|m| m.role == "user");
            let anchor = first_user_idx.and_then(|idx| {
                let cost = estimate_text_tokens(&dialogue[idx].content).saturating_add(4);
                if idx + 1 < dialogue.len() && cost.saturating_mul(2) <= history_budget {
                    history_budget = history_budget.saturating_sub(cost);
                    Some((idx, dialogue[idx].clone()))
                } else {
                    None
                }
            });
            let stop_idx = anchor.as_ref().map(|(i, _)| *i + 1).unwrap_or(0);
            for m in dialogue[stop_idx..].iter().rev() {
                let cost = estimate_text_tokens(&m.content).saturating_add(4);
                if cost <= history_budget {
                    history_budget = history_budget.saturating_sub(cost);
                    kept_rev.push(m.clone());
                } else {
                    if kept_rev.is_empty() && history_budget > 4 {
                        let max_chars =
                            usize::try_from((history_budget - 4).saturating_mul(4)).unwrap_or(0);
                        if max_chars > 8 {
                            let mut clipped = m.clone();
                            clipped.content = truncate_chars(&m.content, max_chars);
                            kept_rev.push(clipped);
                        }
                    }
                    break;
                }
            }
            kept_rev.reverse();
            let mut merged = Vec::with_capacity(kept_rev.len() + 1);
            if let Some((_, first)) = anchor {
                push_coalesced(&mut merged, &first.role, first.content);
            }
            for m in kept_rev {
                push_coalesced(&mut merged, &m.role, m.content);
            }
            merged
        }
    };

    let mut out = Vec::with_capacity(selected.len() + 2);
    if !sys_msg.content.is_empty() {
        out.push(sys_msg);
    }
    for m in selected {
        push_coalesced(&mut out, &m.role, m.content);
    }
    // Ensure first non-system turn is `user` for strict alternating providers.
    let first_non_sys = out.iter().position(|m| m.role != "system");
    if first_non_sys.is_some_and(|i| out[i].role != "user") {
        let idx = first_non_sys.unwrap_or(0);
        out.insert(idx, Message::user("[Prior conversation context]"));
    }
    push_coalesced(&mut out, "user", consult);
    out
}

/// Per-call context passed to [`run_advisor_consultation`].
pub struct AdvisorInvocation<'a> {
    pub router_instance_id: u64,
    pub scope: &'a BranchScope,
    pub turn: u64,
    pub history: &'a [Message],
    pub tool_names: &'a [String],
    pub raw_args: &'a Value,
    pub cancel: CancellationToken,
}

/// Typed telemetry payload emitted on [`EVENT_MODEL_ADVISOR_COMPLETED`] so side-channel `advisor`
/// LLM calls are metered alongside primary `step.done` usage.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdvisorUsageEvent {
    pub route: String,
    #[serde(flatten)]
    pub usage: Usage,
    pub ms: u64,
    pub calls: u64,
    pub turn_seq: u64,
    pub dedup_key: String,
}

impl AdvisorUsageEvent {
    /// Converts this record into a [`EVENT_MODEL_ADVISOR_COMPLETED`] kernel [`Event`].
    pub fn to_event(&self) -> Event {
        Event::new(EVENT_MODEL_ADVISOR_COMPLETED, self.to_payload())
    }

    /// Serializes this record as a JSON event payload.
    pub fn to_payload(&self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|_| json!({}))
    }
}

/// Completed `advisor` consultation guidance paired with its metered [`AdvisorUsageEvent`].
#[derive(Debug, Clone, PartialEq)]
pub struct AdvisorConsultation {
    pub guidance: String,
    pub usage: AdvisorUsageEvent,
}

/// Core reusable execution path for a single tool-less `advisor` consultation against an
/// arbitrary async direct completion function (shared by in-process [`Advisor`] and OOP
/// `impromptu-models`).
pub async fn run_advisor_consultation<F, Fut>(
    cfg: &AdvisorConfig,
    ledger: &AdvisorLedger,
    call: AdvisorInvocation<'_>,
    call_model: F,
) -> Result<String, String>
where
    F: FnOnce(Vec<Message>, CancellationToken) -> Fut,
    Fut: std::future::Future<Output = Result<ModelReply, String>>,
{
    run_advisor_consultation_metered(cfg, ledger, call, call_model).await.map(|c| c.guidance)
}

/// Executes a single tool-less `advisor` consultation and returns both the capped guidance text
/// and the metered [`AdvisorUsageEvent`] for telemetry emission.
pub async fn run_advisor_consultation_metered<F, Fut>(
    cfg: &AdvisorConfig,
    ledger: &AdvisorLedger,
    call: AdvisorInvocation<'_>,
    call_model: F,
) -> Result<AdvisorConsultation, String>
where
    F: FnOnce(Vec<Message>, CancellationToken) -> Fut,
    Fut: std::future::Future<Output = Result<ModelReply, String>>,
{
    cfg.validate()?;
    if !cfg.enabled {
        return Err("advisor tool is disabled".into());
    }
    let normalized = if call.raw_args.is_null() { json!({}) } else { call.raw_args.clone() };
    let args: AdvisorArgs = serde_json::from_value(normalized)
        .map_err(|e| format!("invalid advisor arguments: {e}"))?;

    let projected = build_advisor_messages_with_tools(
        call.history,
        call.tool_names,
        cfg.effective_system_prompt(),
        &args,
        cfg.max_context_tokens,
    );
    let est_in = estimate_messages_tokens(&projected);
    let key = LedgerKey {
        router_instance_id: call.router_instance_id,
        scope: call.scope.clone(),
    };
    ledger.reserve(cfg, &key, call.turn, est_in)?;

    // Drop-safe RAII guard: releases in-flight `reserved_tokens` even if the enclosing future is
    // dropped mid-await on turn cancellation (`interrupt` / `Preempted`) or panic.
    struct ReservationGuard<'a> {
        ledger: &'a AdvisorLedger,
        key: &'a LedgerKey,
        reserved_in: u64,
        settled: bool,
    }
    impl<'a> ReservationGuard<'a> {
        fn settle(mut self, in_tokens: u64, out_tokens: u64) {
            self.settled = true;
            self.ledger.settle(self.key, self.reserved_in, in_tokens, out_tokens);
        }
    }
    impl Drop for ReservationGuard<'_> {
        fn drop(&mut self) {
            if !self.settled {
                self.ledger.settle(self.key, self.reserved_in, 0, 0);
            }
        }
    }
    let guard = ReservationGuard { ledger, key: &key, reserved_in: est_in, settled: false };

    let call_cancel = call.cancel.child_token();
    let timeout = Duration::from_millis(cfg.timeout_ms);
    let started = Instant::now();
    let reply = match tokio::time::timeout(timeout, call_model(projected, call_cancel.clone())).await
    {
        Ok(Ok(r)) => r,
        Ok(Err(err)) => {
            guard.settle(0, 0);
            return Err(format!("advisor consultation failed: {err}"));
        }
        Err(_) => {
            call_cancel.cancel();
            guard.settle(0, 0);
            return Err(format!("advisor consultation timed out after {}ms", cfg.timeout_ms));
        }
    };
    // Advisor runs strictly tool-less (`tools: &[]`): never execute or forward tool calls.
    let raw_text = reply.text.trim();
    if raw_text.is_empty() {
        let (in_tok, _) = extract_reply_token_usage(&reply, est_in, "");
        guard.settle(in_tok, 0);
        return Err(if !reply.calls.is_empty() {
            "advisor model returned tool calls without guidance text (advisor runs with no tools)".into()
        } else {
            "advisor model returned empty guidance".into()
        });
    }
    let reported_out = reply
        .meta
        .get("tokens_out")
        .and_then(Value::as_u64)
        .or_else(|| {
            reply.meta.get("usage").and_then(|u| {
                usage_u64(u, &["output_tokens", "completion_tokens", "candidates_token_count"])
            })
        });
    let capped = enforce_output_token_cap(raw_text, cfg.max_output_tokens, reported_out);
    let (in_tok, actual_out_tok) = extract_reply_token_usage(&reply, est_in, &capped);
    let billed_out_tok = if reported_out.is_none() && capped.len() < raw_text.len() {
        actual_out_tok.min(cfg.max_output_tokens)
    } else {
        actual_out_tok
    };
    guard.settle(in_tok, billed_out_tok);
    static ADVISOR_EVENT_SEQ: AtomicU64 = AtomicU64::new(1);
    let seq = ADVISOR_EVENT_SEQ.fetch_add(1, Ordering::Relaxed);
    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let ts_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let usage = AdvisorUsageEvent {
        route: ADVISOR_ROUTE.to_string(),
        usage: extract_advisor_usage(&reply, &cfg.model, in_tok, billed_out_tok),
        ms: elapsed_ms,
        calls: 1,
        turn_seq: call.turn,
        dedup_key: format!(
            "advisor:{}:{ts_ms}:{}:{}:{seq}",
            std::process::id(),
            call.router_instance_id,
            call.turn
        ),
    };
    Ok(AdvisorConsultation { guidance: capped, usage })
}

#[derive(Clone, Copy)]
struct AdvisorForkTag(u64);

struct AdvisorForkIsolator;

impl impromptu_core::ForkHook for AdvisorForkIsolator {
    fn on_fork(&self, _parent: &Context, child: &mut Context) {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1 << 48);
        child.extensions.insert(AdvisorForkTag(
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        ));
    }
}

async fn resolve_call_scope(
    c: Option<&Context>,
    fallback: Option<ModelRouter>,
    state: &Option<StateFn>,
) -> Result<(Option<ModelRouter>, BranchScope, u64), String> {
    let router = match c {
        Some(cx) => active_router_from_ctx(cx).or(fallback),
        None => fallback,
    };
    let scope = match resolve_branch_lineage_from_state(state).await? {
        Some(lin) => lin.scope,
        None => router.as_ref().map(ModelRouter::branch_scope).unwrap_or_default(),
    };
    let id = router
        .as_ref()
        .map(ModelRouter::instance_id)
        .or_else(|| c.and_then(|cx| cx.extensions.get::<AdvisorForkTag>().map(|t| t.0)))
        .unwrap_or(0);
    Ok((router, scope, id))
}

/// Checks that `oop` has an explicit [`ModelDecl`] or registered `fallback_plugin` matching
/// `spec` (rejecting [`OopModelRouter::pick`]'s silent `entries.first()` fallback on unknown IDs).
fn oop_router_matches(oop: &crate::OopModelRouter, spec: &str) -> bool {
    let t = spec.trim();
    if t.is_empty() {
        return false;
    }
    if oop.fallback_plugin.as_deref().is_some_and(|fb| oop.entries.iter().any(|(n, _, _)| n == fb))
    {
        return true;
    }
    let (scheme, bare) = t
        .split_once(':')
        .or_else(|| t.split_once('/'))
        .map_or((None, t), |(s, r)| (Some(s.trim()), r.trim()));
    oop.entries.iter().any(|(_, decl, _)| {
        scheme
            .is_some_and(|sc| decl.schemes.iter().any(|s| s != "*" && s.eq_ignore_ascii_case(sc)))
            || decl.models.iter().any(|pat| glob_match(pat, t) || glob_match(pat, bare))
    })
}

fn strict_oop_model(c: &Context, target: &str) -> Option<Arc<dyn Model>> {
    let m = c.extensions.get::<ModelSlot>().map(|s| Arc::clone(&s.0))?;
    let oop = m.as_any()?.downcast_ref::<crate::OopModelRouter>()?;
    oop_router_matches(oop, target)
        .then(|| oop.pick(Some(target)).map(|(_, pm)| Arc::new(pm) as Arc<dyn Model>))
        .flatten()
}

type TurnContextSnap = (Arc<Vec<Message>>, Arc<Vec<String>>);
type HistoryCache = Arc<Mutex<BTreeMap<(u64, BranchScope, u64), TurnContextSnap>>>;

#[derive(Clone)]
pub struct Advisor {
    config: AdvisorConfig,
    explicit_model: Option<Arc<dyn Model>>,
    router: Option<ModelRouter>,
    ledger: AdvisorLedger,
    histories: HistoryCache,
}

impl Advisor {
    pub fn new(config: AdvisorConfig) -> Self {
        Self {
            config,
            explicit_model: None,
            router: None,
            ledger: AdvisorLedger::default(),
            histories: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    /// Binds a dedicated advisor [`Model`] handle (invoked tool-lessly; never placed in `ModelSlot`).
    pub fn with_model(mut self, model: Arc<dyn Model>) -> Self {
        self.explicit_model = Some(model);
        self
    }

    /// Binds a fallback [`ModelRouter`] used when invoked outside a router-bearing `Context`.
    pub fn with_router(mut self, router: ModelRouter) -> Self {
        self.router = Some(router);
        self
    }

    pub fn config(&self) -> &AdvisorConfig { &self.config }
    pub fn ledger(&self) -> &AdvisorLedger { &self.ledger }

    pub fn budget_snapshot(&self, scope: &BranchScope, turn: u64) -> AdvisorBudgetSnapshot {
        self.ledger.snapshot(&self.config, 0, scope, turn)
    }

    pub fn budget_snapshot_for_router(
        &self,
        router: &ModelRouter,
        scope: &BranchScope,
        turn: u64,
    ) -> AdvisorBudgetSnapshot {
        self.ledger.snapshot(&self.config, router.instance_id(), scope, turn)
    }

    /// Builds the annotated `advisor` tool [`Func`] without mutating `ctx`.
    pub fn build_func(&self) -> Result<Func, String> {
        self.config.validate()?;
        let (cfg, explicit, fb_router) =
            (self.config.clone(), self.explicit_model.clone(), self.router.clone());
        let (ledger, histories) = (self.ledger.clone(), self.histories.clone());
        let func = Func::tool_with_state(
            advisor_tool_schema(),
            move |inp: Input, state: Option<StateFn>| {
                let (cfg, explicit, fb_router) =
                    (cfg.clone(), explicit.clone(), fb_router.clone());
                let (ledger, histories) = (ledger.clone(), histories.clone());
                async move {
                    let (ctx_router, scope, instance_id) =
                        resolve_call_scope(inp.ctx(), fb_router, &state).await?;
                    let turn = inp.seq;
                    // `invoke_tools_checked` uses `light_snapshot` (empty `messages`); fall back
                    // to the O(1) snapshot captured by `models.advisor.context` on `tool.call`.
                    let cached = histories
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(&(instance_id, scope.clone(), turn))
                        .cloned();
                    let direct_st =
                        inp.ctx().and_then(|c| c.extensions.get::<TurnTranscriptSnapshot>());
                    let history: Arc<Vec<Message>> = match direct_st.as_ref() {
                        Some(s) if !s.messages.is_empty() => Arc::clone(&s.messages),
                        _ => cached.as_ref().map(|(m, _)| Arc::clone(m)).unwrap_or_default(),
                    };
                    let tool_names: Arc<Vec<String>> = match direct_st.as_ref() {
                        Some(s) if !s.tool_specs.is_empty() => {
                            Arc::new(extract_executor_tool_names(&s.tool_specs))
                        }
                        _ => cached.map(|(_, t)| t).unwrap_or_default(),
                    };
                    let cancel = inp.ctx().map(|c| c.cancel.clone()).unwrap_or_default();
                    let target = cfg.model.trim().to_string();
                    let direct = explicit
                        .or_else(|| {
                            ctx_router.is_none().then(|| {
                                inp.ctx().and_then(|c| {
                                    crate::policy::lookup_candidate_model(c, &target)
                                        .or_else(|| strict_oop_model(c, &target))
                                })
                            })?
                        });
                    if direct.is_none()
                        && !ctx_router.as_ref().is_some_and(|r| r.has_model(&target))
                    {
                        return Err(format!("advisor model '{target}' is not registered"));
                    }
                    let res = run_advisor_consultation_metered(
                        &cfg,
                        &ledger,
                        AdvisorInvocation {
                            router_instance_id: instance_id,
                            scope: &scope,
                            turn,
                            history: &history,
                            tool_names: &tool_names,
                            raw_args: inp.payload(),
                            cancel,
                        },
                        move |msgs, call_cancel| async move {
                            let mut sink = |_: StreamChunk| {};
                            if let Some(m) = direct {
                                m.complete_cancellable(&msgs, &[], call_cancel, &mut sink).await
                            } else if let Some(router) = ctx_router {
                                router
                                    .complete_model_with_reason_cancellable(
                                        &target,
                                        RouteReason::Direct,
                                        &msgs,
                                        &[],
                                        call_cancel,
                                        &mut sink,
                                    )
                                    .await
                            } else {
                                Err(format!("advisor model '{target}' is not registered"))
                            }
                        },
                    )
                    .await?;
                    Ok(Output::text(res.guidance).with_emit(res.usage.to_event()))
                }
            },
        );
        Ok(annotate_contract(
            func.with_door(DoorClass::Read),
            ADVISOR_TOOL_DESCRIPTION,
            &[EVENT_MODEL_ADVISOR_COMPLETED],
            &[STATE_TAPE_META, STATE_MODELS_BRANCH],
            &[],
            &[],
        )
        .with_meta_field("scope", json!("agent")))
    }

    /// Validates config (and model registration) and installs the `advisor` tool on `ctx`.
    pub fn register(&self, ctx: &mut Context) -> Result<(), String> {
        self.config.validate()?;
        if !self.config.enabled {
            return Ok(());
        }
        let target = self.config.model.trim();
        if self.explicit_model.is_none() {
            if let Some(router) = active_router_from_ctx(ctx).or_else(|| self.router.clone()) {
                if !router.has_model(target) {
                    return Err(format!("advisor model '{target}' is not registered on ModelRouter"));
                }
            } else if crate::policy::has_candidate_pool(ctx)
                && crate::policy::lookup_candidate_model(ctx, target).is_none()
            {
                return Err(format!(
                    "advisor model '{target}' is not registered in Models candidates"
                ));
            } else if ctx.extensions.get::<ModelSlot>().is_some_and(|slot| {
                slot.0
                    .as_any()
                    .and_then(|a| a.downcast_ref::<crate::OopModelRouter>())
                    .is_some_and(|oop| !oop_router_matches(oop, target))
            }) {
                return Err(format!(
                    "advisor model '{target}' is not registered on OopModelRouter"
                ));
            }
        }
        let (histories, fb_router) = (self.histories.clone(), self.router.clone());
        let ctx_hook = annotate_contract(
            Func::on("models.advisor.context", ["tool.call"], move |inp, state| {
                let (histories, fb_router) = (histories.clone(), fb_router.clone());
                async move {
                    if inp.payload()["name"].as_str() != Some(ADVISOR_TOOL_NAME) {
                        return Ok(Output::default());
                    }
                    let Some(c) = inp.ctx() else { return Ok(Output::default()) };
                    let snap = match c.extensions.get::<TurnTranscriptSnapshot>() {
                        Some(ts) => (
                            Arc::clone(&ts.messages),
                            Arc::new(extract_executor_tool_names(&ts.tool_specs)),
                        ),
                        None => (
                            Arc::default(),
                            Arc::new(extract_executor_tool_names(&c.tool_auth_state().tool_specs)),
                        ),
                    };
                    let (_, scope, id) = resolve_call_scope(Some(c), fb_router, &state).await?;
                    let turn = inp.seq;
                    let mut map = histories.lock().unwrap_or_else(|e| e.into_inner());
                    map.retain(|(rid, sc, t), _| !(*rid == id && sc == &scope && *t != turn));
                    if map.len() >= 1_024 {
                        if let Some(oldest) = map.keys().next().cloned() {
                            map.remove(&oldest);
                        }
                    }
                    map.insert((id, scope, turn), snap);
                    Ok(Output::default())
                }
            }),
            "Captures the live turn transcript snapshot immediately before an advisor tool call",
            &[],
            &[STATE_TAPE_META, STATE_MODELS_BRANCH],
            &[],
            &[],
        )
        .with_meta_field("scope", json!("agent"));
        ctx.on_fork(Arc::new(AdvisorForkIsolator));
        ctx.func(ctx_hook);
        ctx.tool(self.build_func()?);
        Ok(())
    }
}
