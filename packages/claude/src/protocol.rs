//! Stateful Claude Code `stream-json` NDJSON event translator (`ClaudeStreamParser`): normalizes
//! `system`, `assistant`, `user`, `stream_event`, `control_request`, `control_response`,
//! `control_cancel_request`, `hook_*`, `rate_limit_event`, and `result` lines into
//! `impromptu_core::agent::wire::AgentEvent` values without losing causality.

pub use crate::control::*;
use crate::usage::{
    build_live_usage_report, build_secondary_model_event, claude_request_dedup_key,
    extract_disjoint_tokens, parse_rate_limit_event, subscription_window_profiles, LiteralRedactor,
    LiveUsageInput, SecondaryModelUsageInput,
};
use impromptu_core::agent::wire::{
    AgentEvent, CancelReason, CredentialBinding, DiffFileStatus, DiffFileSummary,
    DisjointTokenUsage, DoorClass, ElicitationMode, HookPhase, InteractionPayload,
    InteractionRequest, MessageRole, QuotaProfile, QuotaSnapshot, SessionCheckpoint,
    SubagentStatus, ToolCallPhase, TurnCompletionStatus, TurnFailure, TurnFailureCode,
};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone)]
struct TrackedToolCall {
    tool_name: String,
    door: DoorClass,
    input: Option<Value>,
    is_subagent: bool,
    subagent_name: Option<String>,
}

#[derive(Debug, Clone)]
enum StreamBlockState {
    Text,
    Thinking,
    ToolUse {
        call_id: String,
        tool_name: String,
        json_buf: String,
        overflowed: bool,
    },
}

#[derive(Debug, Clone)]
struct ActiveTurnState {
    turn_id: String,
    turn_seq: u64,
    assistant_text: String,
    streamed_text_ids: BTreeSet<String>,
    streamed_thought_ids: BTreeSet<String>,
    streamed_any_text: bool,
    streamed_any_thought: bool,
    emitted_tool_starts: BTreeSet<String>,
    emitted_subagents: BTreeSet<String>,
    active_message_id: Option<String>,
    active_message_model: Option<String>,
    stream_blocks: BTreeMap<u64, StreamBlockState>,
    tracked_tools: BTreeMap<String, TrackedToolCall>,
    per_call_usage: BTreeMap<String, DisjointTokenUsage>,
    observed_request_ids: BTreeSet<String>,
    observed_dedup_keys: BTreeSet<String>,
    max_single_call_prompt: u64,
    last_assistant_error: Option<String>,
    last_checkpoint_ref: Option<String>,
    rate_limited: bool,
    retry_after_ms: Option<u64>,
    quota_profiles: Vec<QuotaProfile>,
    quota_snapshots: Vec<QuotaSnapshot>,
    cancel_requested: Option<CancelReason>,
    stop_continuations: u32,
    malformed_lines: u64,
    oversized_lines: u64,
}

impl ActiveTurnState {
    fn new(turn_id: String, turn_seq: u64) -> Self {
        Self {
            turn_id,
            turn_seq,
            assistant_text: String::new(),
            streamed_text_ids: BTreeSet::new(),
            streamed_thought_ids: BTreeSet::new(),
            streamed_any_text: false,
            streamed_any_thought: false,
            emitted_tool_starts: BTreeSet::new(),
            emitted_subagents: BTreeSet::new(),
            active_message_id: None,
            active_message_model: None,
            stream_blocks: BTreeMap::new(),
            tracked_tools: BTreeMap::new(),
            per_call_usage: BTreeMap::new(),
            observed_request_ids: BTreeSet::new(),
            observed_dedup_keys: BTreeSet::new(),
            max_single_call_prompt: 0,
            last_assistant_error: None,
            last_checkpoint_ref: None,
            rate_limited: false,
            retry_after_ms: None,
            quota_profiles: Vec::new(),
            quota_snapshots: Vec::new(),
            cancel_requested: None,
            stop_continuations: 0,
            malformed_lines: 0,
            oversized_lines: 0,
        }
    }

    fn summed_call_usage(&self) -> DisjointTokenUsage {
        let mut acc = DisjointTokenUsage::default();
        for u in self.per_call_usage.values() {
            acc.accumulate(u);
        }
        acc
    }
}

/// Session-scoped configuration handed to [`ClaudeStreamParser`].
#[derive(Debug, Clone)]
pub struct StreamParserConfig {
    pub session_id: String,
    pub agent_id: String,
    pub task_id: Option<String>,
    pub host: String,
    pub default_model: String,
    pub credential: CredentialBinding,
    pub max_stop_continuations: u32,
    pub single_gate_mcp_servers: BTreeSet<String>,
    pub denied_tools: BTreeSet<String>,
    pub always_ask_tools: BTreeSet<String>,
    pub redactor: LiteralRedactor,
}

/// Stateful per-session Claude Code `stream-json` NDJSON parser (pure; zero I/O).
pub struct ClaudeStreamParser {
    cfg: StreamParserConfig,
    generation: u64,
    next_interaction_seq: u64,
    turn_seq: u64,
    current_model: String,
    native_session_id: String,
    active_turn: Option<ActiveTurnState>,
    observed_windows: BTreeSet<String>,
    live_accounted_dedup_keys: BTreeSet<String>,
}

impl ClaudeStreamParser {
    pub fn new(cfg: StreamParserConfig, native_session_id: String, generation: u64) -> Self {
        let current_model = cfg.default_model.clone();
        Self {
            cfg,
            generation,
            next_interaction_seq: 0,
            turn_seq: 0,
            current_model,
            native_session_id,
            active_turn: None,
            observed_windows: BTreeSet::new(),
            live_accounted_dedup_keys: BTreeSet::new(),
        }
    }

    pub fn live_accounted_dedup_keys(&self) -> &BTreeSet<String> {
        &self.live_accounted_dedup_keys
    }

    pub fn set_generation(&mut self, generation: u64) {
        self.generation = generation;
    }

    pub fn set_model(&mut self, model: String) {
        if !model.trim().is_empty() {
            self.current_model = model.trim().to_string();
        }
    }

    pub fn current_model(&self) -> &str {
        &self.current_model
    }

    pub fn native_session_id(&self) -> &str {
        &self.native_session_id
    }

    pub fn active_turn_id(&self) -> Option<&str> {
        self.active_turn.as_ref().map(|t| t.turn_id.as_str())
    }

    pub fn credential(&self) -> &CredentialBinding {
        &self.cfg.credential
    }

    pub fn redactor(&self) -> &LiteralRedactor {
        &self.cfg.redactor
    }

    pub fn begin_turn(
        &mut self,
        turn_id: String,
        model_override: Option<&str>,
    ) -> Result<u64, String> {
        if let Some(active) = &self.active_turn {
            return Err(format!(
                "turn '{}' is already active on session '{}'",
                active.turn_id, self.cfg.session_id
            ));
        }
        if let Some(m) = model_override.map(str::trim).filter(|s| !s.is_empty()) {
            self.current_model = m.to_string();
        }
        self.turn_seq += 1;
        self.active_turn = Some(ActiveTurnState::new(turn_id, self.turn_seq));
        Ok(self.turn_seq)
    }

    pub fn mark_cancel_requested(&mut self, reason: CancelReason) -> bool {
        if let Some(turn) = self.active_turn.as_mut() {
            turn.cancel_requested = Some(reason);
            true
        } else {
            false
        }
    }

    pub fn record_oversized_line(&mut self, observed_bytes: usize) -> ProtocolOutput {
        if let Some(turn) = self.active_turn.as_mut() {
            turn.oversized_lines += 1;
        }
        ProtocolOutput::Diagnostic(format!(
            "dropped oversized Claude stream-json line ({observed_bytes} bytes > {MAX_NDJSON_LINE_BYTES} limit)"
        ))
    }

    /// Parses one complete NDJSON line (without trailing `\n`) into ordered [`ProtocolOutput`]s.
    /// Never panics on malformed, truncated, or unexpected payloads.
    pub fn ingest_line(&mut self, raw_line: &str, ts_ms: i64) -> Vec<ProtocolOutput> {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        let val = match serde_json::from_str::<Value>(trimmed) {
            Ok(v) => v,
            Err(err) => {
                if let Some(turn) = self.active_turn.as_mut() {
                    turn.malformed_lines += 1;
                }
                let preview: String = trimmed.chars().take(120).collect();
                return vec![ProtocolOutput::Diagnostic(format!(
                    "malformed stream-json line ({err}): {}",
                    self.cfg.redactor.scrub_str(&preview)
                ))];
            }
        };
        let Some(obj) = val.as_object() else {
            if let Some(turn) = self.active_turn.as_mut() {
                turn.malformed_lines += 1;
            }
            return vec![ProtocolOutput::Diagnostic(
                "ignored non-object stream-json value".to_string(),
            )];
        };

        if let Some(sid) = obj
            .get("session_id")
            .or_else(|| obj.get("sessionId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.native_session_id = sid.to_string();
        }

        let frame_type = obj.get("type").and_then(Value::as_str).unwrap_or("");
        match frame_type {
            "system" => self.handle_system(obj),
            "stream_event" => self.handle_stream_event(obj),
            "assistant" => self.handle_assistant(obj),
            "user" => self.handle_user(obj),
            "control_request" => self.handle_control_request(obj),
            "control_cancel_request" => self.handle_control_cancel(obj),
            "control_response" => self.handle_control_response(obj),
            "hook_event" => self.handle_hook_frame("hook_event", obj),
            "subagent_event" | "subagent" => self.handle_subagent_frame("subagent_event", obj),
            "rate_limit_event" => self.handle_rate_limit(&val, ts_ms),
            "file_checkpoint" | "checkpoint" => self.handle_checkpoint_frame(obj),
            "result" => self.handle_result(obj, ts_ms),
            "keep_alive" | "ping" => Vec::new(),
            _ => Vec::new(),
        }
    }

    /// Completes any still-active turn when the child process reaches EOF or is killed.
    pub fn finish_on_eof(
        &mut self,
        exit_code: Option<i32>,
        stderr_tail: &str,
        ts_ms: i64,
    ) -> Option<AgentEvent> {
        let turn = self.active_turn.take()?;
        let clean_stderr = self.cfg.redactor.scrub_str(stderr_tail.trim());

        if let Some(reason) = turn.cancel_requested {
            return Some(AgentEvent::TurnCompleted {
                turn_id: turn.turn_id,
                status: TurnCompletionStatus::Interrupted,
                message: (!turn.assistant_text.is_empty()).then_some(turn.assistant_text),
                stop_reason: Some(reason.as_str().to_string()),
                error: None,
                usage: None,
                checkpoint: None,
            });
        }

        let detail = if turn.oversized_lines > 0 && clean_stderr.is_empty() {
            format!("claude stream-json exceeded maximum line size ({MAX_NDJSON_LINE_BYTES} bytes)")
        } else if turn.malformed_lines > 0 && clean_stderr.is_empty() {
            format!(
                "claude exited (code={exit_code:?}) after {} malformed stream-json line(s)",
                turn.malformed_lines
            )
        } else if !clean_stderr.is_empty() {
            format!("claude exited unexpectedly (code={exit_code:?}): {clean_stderr}")
        } else {
            format!("claude exited before turn result (code={exit_code:?})")
        };

        let code = if turn.oversized_lines > 0 || (turn.malformed_lines > 0 && exit_code == Some(0))
        {
            TurnFailureCode::RuntimeError
        } else {
            let inferred = classify_failure_code(
                None,
                turn.last_assistant_error.as_deref(),
                &clean_stderr,
                turn.rate_limited,
            );
            if inferred == TurnFailureCode::RuntimeError {
                TurnFailureCode::Disconnected
            } else {
                inferred
            }
        };
        let mut failure = TurnFailure::new(code, detail);
        failure.retryable = code == TurnFailureCode::Disconnected;
        let failure = failure.normalized();

        let partial_tokens = turn.summed_call_usage();
        let usage =
            if partial_tokens.effective_total_tokens() > 0 || !turn.quota_snapshots.is_empty() {
                if partial_tokens.effective_total_tokens() > 0 {
                    self.live_accounted_dedup_keys
                        .extend(turn.observed_dedup_keys);
                }
                let eof_req_id = (turn.observed_request_ids.len() == 1)
                    .then(|| turn.observed_request_ids.into_iter().next())
                    .flatten();
                Some(Box::new(build_live_usage_report(LiveUsageInput {
                    session_id: &self.cfg.session_id,
                    turn_id: &turn.turn_id,
                    model: &self.current_model,
                    credential: &self.cfg.credential,
                    tokens: partial_tokens,
                    max_single_call_prompt_tokens: turn.max_single_call_prompt,
                    reported_cost_usd: None,
                    duration_ms: 0,
                    rate_limited: turn.rate_limited,
                    retry_after_ms: turn.retry_after_ms,
                    request_id: eof_req_id,
                    fast_mode: false,
                    quota_profiles: turn.quota_profiles,
                    quota_snapshots: turn.quota_snapshots,
                })))
            } else {
                let _ = ts_ms;
                None
            };

        Some(AgentEvent::TurnCompleted {
            turn_id: turn.turn_id,
            status: TurnCompletionStatus::Failed,
            message: (!turn.assistant_text.is_empty()).then_some(turn.assistant_text),
            stop_reason: Some("process_exit".to_string()),
            error: Some(failure),
            usage,
            checkpoint: None,
        })
    }

    fn handle_system(&mut self, obj: &Map<String, Value>) -> Vec<ProtocolOutput> {
        let subtype = obj.get("subtype").and_then(Value::as_str).unwrap_or("");
        match subtype {
            "init" => {
                let model = obj
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                if let Some(m) = &model {
                    self.current_model = m.clone();
                }
                let native_sid = obj
                    .get("session_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let version = obj
                    .get("claude_code_version")
                    .or_else(|| obj.get("version"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let api_key_source = obj
                    .get("apiKeySource")
                    .or_else(|| obj.get("api_key_source"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                vec![ProtocolOutput::InitObserved {
                    native_session_id: native_sid,
                    model,
                    version,
                    api_key_source,
                }]
            }
            "hook_started" | "hook_progress" | "hook_response" | "hook_completed"
            | "hook_failed" | "hook_event" => self.handle_hook_frame(subtype, obj),
            "compact_boundary" => {
                let trigger = obj
                    .get("compact_metadata")
                    .and_then(|m| m.get("trigger"))
                    .and_then(Value::as_str)
                    .unwrap_or("auto");
                let pre = obj
                    .get("compact_metadata")
                    .and_then(|m| m.get("pre_tokens"))
                    .and_then(Value::as_u64);
                let detail = match pre {
                    Some(toks) => format!("trigger={trigger} pre_tokens={toks}"),
                    None => format!("trigger={trigger}"),
                };
                vec![ProtocolOutput::Event(AgentEvent::HookFired {
                    hook_name: "compact_boundary".to_string(),
                    phase: HookPhase::Completed,
                    stop_hook_active: false,
                    blocked: false,
                    detail: Some(detail),
                })]
            }
            "task_started" | "task_progress" | "task_notification" | "subagent_started"
            | "subagent_progress" | "subagent_completed" | "subagent_stopped"
            | "subagent_updated" => self.handle_subagent_frame(subtype, obj),
            "files_persisted" => self.handle_checkpoint_frame(obj),
            _ => Vec::new(),
        }
    }

    fn handle_hook_frame(
        &mut self,
        subtype: &str,
        obj: &Map<String, Value>,
    ) -> Vec<ProtocolOutput> {
        let hook_name = obj
            .get("hook_event")
            .or_else(|| obj.get("hook_name"))
            .or_else(|| obj.get("hook_event_name"))
            .or_else(|| obj.get("event"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("unknown_hook");
        let (phase, blocked) = parse_hook_phase(
            obj.get("phase").and_then(Value::as_str).unwrap_or(subtype),
            obj,
        );
        let stop_hook_active = obj
            .get("stop_hook_active")
            .or_else(|| obj.get("stopHookActive"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let detail = obj
            .get("output")
            .or_else(|| obj.get("stdout"))
            .or_else(|| obj.get("stderr"))
            .or_else(|| obj.get("detail"))
            .or_else(|| obj.get("message"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|d| self.cfg.redactor.scrub_str(d));
        vec![ProtocolOutput::Event(AgentEvent::HookFired {
            hook_name: self.cfg.redactor.scrub_str(hook_name),
            phase,
            stop_hook_active,
            blocked,
            detail,
        })]
    }

    fn handle_subagent_frame(
        &mut self,
        subtype: &str,
        obj: &Map<String, Value>,
    ) -> Vec<ProtocolOutput> {
        let subagent_id = obj
            .get("subagent_id")
            .or_else(|| obj.get("task_id"))
            .or_else(|| obj.get("agent_id"))
            .or_else(|| obj.get("tool_use_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let Some(subagent_id) = subagent_id else {
            return Vec::new();
        };
        let status_raw = obj.get("status").and_then(Value::as_str).unwrap_or(subtype);
        let status = parse_subagent_status(status_raw);
        let name = obj
            .get("name")
            .or_else(|| obj.get("subagent_type"))
            .or_else(|| obj.get("task_type"))
            .or_else(|| obj.get("agent_type"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|n| self.cfg.redactor.scrub_str(n));
        let summary = obj
            .get("summary")
            .or_else(|| obj.get("description"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| self.cfg.redactor.scrub_str(s));
        if let Some(turn) = self.active_turn.as_mut() {
            turn.emitted_subagents.insert(subagent_id.to_string());
        }
        vec![ProtocolOutput::Event(AgentEvent::SubagentUpdated {
            subagent_id: subagent_id.to_string(),
            status,
            name,
            summary,
        })]
    }

    fn handle_checkpoint_frame(&mut self, obj: &Map<String, Value>) -> Vec<ProtocolOutput> {
        let ckpt_ref = obj
            .get("checkpoint_id")
            .or_else(|| obj.get("user_message_id"))
            .or_else(|| obj.get("uuid"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let files: Vec<DiffFileSummary> = obj
            .get("files")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| {
                        let raw_path = item
                            .as_str()
                            .or_else(|| {
                                item.get("filename")
                                    .or_else(|| item.get("path"))
                                    .and_then(Value::as_str)
                            })?
                            .trim();
                        if raw_path.is_empty() {
                            return None;
                        }
                        let status = match item.get("status").and_then(Value::as_str) {
                            Some("added" | "create") => DiffFileStatus::Added,
                            Some("deleted" | "delete") => DiffFileStatus::Deleted,
                            Some("renamed" | "rename") => DiffFileStatus::Renamed,
                            _ => DiffFileStatus::Modified,
                        };
                        Some(DiffFileSummary {
                            path: self.cfg.redactor.scrub_str(raw_path),
                            status,
                            additions: item.get("additions").and_then(Value::as_u64).unwrap_or(0)
                                as u32,
                            deletions: item.get("deletions").and_then(Value::as_u64).unwrap_or(0)
                                as u32,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        let mut out = Vec::new();
        if let Some(ref_id) = &ckpt_ref {
            if let Some(turn) = self.active_turn.as_mut() {
                turn.last_checkpoint_ref = Some(ref_id.clone());
            }
            out.push(ProtocolOutput::CheckpointObserved {
                runtime_ref: ref_id.clone(),
                files: files.iter().map(|f| f.path.clone()).collect(),
            });
        }
        if !files.is_empty() {
            let unified = obj
                .get("unified_diff")
                .or_else(|| obj.get("diff"))
                .and_then(Value::as_str)
                .map(|d| self.cfg.redactor.scrub_str(d));
            out.push(ProtocolOutput::Event(AgentEvent::DiffUpdated {
                files,
                unified_diff: unified,
                checkpoint_id: ckpt_ref,
            }));
        }
        out
    }

    fn handle_stream_event(&mut self, obj: &Map<String, Value>) -> Vec<ProtocolOutput> {
        let Some(ev) = obj.get("event").and_then(Value::as_object) else {
            return Vec::new();
        };
        let parent_tool = obj
            .get("parent_tool_use_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let ev_type = ev.get("type").and_then(Value::as_str).unwrap_or("");
        let mut out = Vec::new();

        match ev_type {
            "message_start" => {
                if let Some(msg) = ev.get("message").and_then(Value::as_object) {
                    let msg_id = msg
                        .get("id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let model = msg
                        .get("model")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    if let (Some(m), None) = (&model, &parent_tool) {
                        self.current_model = m.clone();
                    }
                    if let Some(turn) = self.active_turn.as_mut() {
                        if let Some(mid) = &msg_id {
                            turn.observed_dedup_keys
                                .insert(claude_request_dedup_key(mid));
                        }
                        turn.active_message_id = msg_id.clone();
                        turn.active_message_model = model;
                        turn.stream_blocks.clear();
                        if let Some(u) = msg.get("usage") {
                            let tokens = extract_disjoint_tokens(u);
                            turn.max_single_call_prompt =
                                turn.max_single_call_prompt.max(tokens.input_tokens());
                            if let Some(id) = msg_id {
                                turn.per_call_usage.insert(id, tokens);
                            }
                        }
                    }
                }
            }
            "content_block_start" => {
                let index = ev.get("index").and_then(Value::as_u64).unwrap_or(0);
                let Some(cb) = ev.get("content_block").and_then(Value::as_object) else {
                    return out;
                };
                let cb_type = cb.get("type").and_then(Value::as_str).unwrap_or("");
                match cb_type {
                    "text" => {
                        if let Some(turn) = self.active_turn.as_mut() {
                            turn.stream_blocks.insert(index, StreamBlockState::Text);
                        }
                    }
                    "thinking" => {
                        if let Some(turn) = self.active_turn.as_mut() {
                            turn.stream_blocks.insert(index, StreamBlockState::Thinking);
                        }
                    }
                    "tool_use" | "server_tool_use" | "mcp_tool_use" => {
                        let call_id = cb
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        let tool_name = cb
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        if !call_id.is_empty() && !tool_name.is_empty() {
                            let initial_input = cb
                                .get("input")
                                .filter(|v| v.as_object().is_some_and(|m| !m.is_empty()))
                                .map(|v| self.cfg.redactor.scrub_json(v));
                            let door = classify_claude_tool_door(&tool_name, cb.get("input"));
                            let is_sub = is_subagent_tool(&tool_name);
                            if let Some(turn) = self.active_turn.as_mut() {
                                turn.stream_blocks.insert(
                                    index,
                                    StreamBlockState::ToolUse {
                                        call_id: call_id.clone(),
                                        tool_name: tool_name.clone(),
                                        json_buf: String::new(),
                                        overflowed: false,
                                    },
                                );
                                turn.tracked_tools.insert(
                                    call_id.clone(),
                                    TrackedToolCall {
                                        tool_name: tool_name.clone(),
                                        door,
                                        input: cb.get("input").cloned(),
                                        is_subagent: is_sub,
                                        subagent_name: None,
                                    },
                                );
                                turn.emitted_tool_starts.insert(call_id.clone());
                            }
                            out.push(ProtocolOutput::Event(AgentEvent::ToolCall {
                                call_id,
                                tool_name,
                                phase: ToolCallPhase::Started,
                                door: Some(door),
                                input: initial_input,
                                output: None,
                                is_error: false,
                            }));
                        }
                    }
                    _ => {}
                }
            }
            "content_block_delta" => {
                let index = ev.get("index").and_then(Value::as_u64).unwrap_or(0);
                let Some(delta) = ev.get("delta").and_then(Value::as_object) else {
                    return out;
                };
                let delta_type = delta.get("type").and_then(Value::as_str).unwrap_or("");
                match delta_type {
                    "text_delta" => {
                        if let Some(text) = delta.get("text").and_then(Value::as_str) {
                            if !text.is_empty() {
                                let clean = self.cfg.redactor.scrub_str(text);
                                let item_id = if let Some(turn) = self.active_turn.as_mut() {
                                    if parent_tool.is_none() {
                                        turn.assistant_text.push_str(&clean);
                                    }
                                    turn.streamed_any_text = true;
                                    if let Some(id) = &turn.active_message_id {
                                        turn.streamed_text_ids.insert(id.clone());
                                    }
                                    turn.active_message_id.clone()
                                } else {
                                    None
                                };
                                out.push(ProtocolOutput::Event(AgentEvent::MessageDelta {
                                    role: MessageRole::Assistant,
                                    delta: clean,
                                    item_id,
                                }));
                            }
                        }
                    }
                    "thinking_delta" => {
                        if let Some(thinking) = delta.get("thinking").and_then(Value::as_str) {
                            if !thinking.is_empty() {
                                let clean = self.cfg.redactor.scrub_str(thinking);
                                let item_id = if let Some(turn) = self.active_turn.as_mut() {
                                    turn.streamed_any_thought = true;
                                    if let Some(id) = &turn.active_message_id {
                                        turn.streamed_thought_ids.insert(id.clone());
                                    }
                                    turn.active_message_id.clone()
                                } else {
                                    None
                                };
                                out.push(ProtocolOutput::Event(AgentEvent::ThoughtDelta {
                                    delta: clean,
                                    item_id,
                                }));
                            }
                        }
                    }
                    "input_json_delta" => {
                        if let (Some(part), Some(turn)) = (
                            delta.get("partial_json").and_then(Value::as_str),
                            self.active_turn.as_mut(),
                        ) {
                            if let Some(StreamBlockState::ToolUse {
                                json_buf,
                                overflowed,
                                ..
                            }) = turn.stream_blocks.get_mut(&index)
                            {
                                if !*overflowed {
                                    if json_buf.len().saturating_add(part.len())
                                        <= MAX_STREAMED_TOOL_JSON_BYTES
                                    {
                                        json_buf.push_str(part);
                                    } else {
                                        json_buf.clear();
                                        *overflowed = true;
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                let index = ev.get("index").and_then(Value::as_u64).unwrap_or(0);
                let finished = self
                    .active_turn
                    .as_mut()
                    .and_then(|t| t.stream_blocks.remove(&index));
                if let Some(StreamBlockState::ToolUse {
                    call_id,
                    tool_name,
                    json_buf,
                    overflowed: false,
                    ..
                }) = finished
                {
                    if !json_buf.trim().is_empty() {
                        if let Ok(parsed) = serde_json::from_str::<Value>(&json_buf) {
                            let door = classify_claude_tool_door(&tool_name, Some(&parsed));
                            let clean = self.cfg.redactor.scrub_json(&parsed);
                            if let Some(turn) = self.active_turn.as_mut() {
                                if let Some(entry) = turn.tracked_tools.get_mut(&call_id) {
                                    entry.door = door;
                                    entry.input = Some(parsed.clone());
                                }
                            }
                            out.push(ProtocolOutput::Event(AgentEvent::ToolCall {
                                call_id: call_id.clone(),
                                tool_name: tool_name.clone(),
                                phase: ToolCallPhase::Progress,
                                door: Some(door),
                                input: Some(clean),
                                output: None,
                                is_error: false,
                            }));
                            if is_subagent_tool(&tool_name) {
                                self.maybe_emit_subagent_spawn(&call_id, &parsed, &mut out);
                            }
                        }
                    }
                }
            }
            "message_delta" => {
                if let (Some(u), Some(turn)) = (ev.get("usage"), self.active_turn.as_mut()) {
                    let delta_toks = extract_disjoint_tokens(u);
                    if let Some(id) = turn.active_message_id.clone() {
                        let entry = turn.per_call_usage.entry(id).or_default();
                        if delta_toks.uncached_input_tokens > 0 {
                            entry.uncached_input_tokens = delta_toks.uncached_input_tokens;
                        }
                        if delta_toks.cache_read_tokens > 0 {
                            entry.cache_read_tokens = delta_toks.cache_read_tokens;
                        }
                        if delta_toks.cache_write_5m_tokens > 0 {
                            entry.cache_write_5m_tokens = delta_toks.cache_write_5m_tokens;
                        }
                        if delta_toks.cache_write_1h_tokens > 0 {
                            entry.cache_write_1h_tokens = delta_toks.cache_write_1h_tokens;
                        }
                        if delta_toks.output_tokens > 0 {
                            entry.output_tokens = delta_toks.output_tokens;
                        }
                        if delta_toks.thinking_tokens > 0 {
                            entry.thinking_tokens = delta_toks.thinking_tokens;
                        }
                        turn.max_single_call_prompt =
                            turn.max_single_call_prompt.max(entry.input_tokens());
                    }
                }
            }
            _ => {}
        }
        out
    }

    fn maybe_emit_subagent_spawn(
        &mut self,
        call_id: &str,
        input: &Value,
        out: &mut Vec<ProtocolOutput>,
    ) {
        let should_emit = match self.active_turn.as_mut() {
            Some(turn) => turn.emitted_subagents.insert(call_id.to_string()),
            None => true,
        };
        let name = input
            .get("subagent_type")
            .or_else(|| input.get("name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|n| self.cfg.redactor.scrub_str(n));
        let summary = input
            .get("description")
            .or_else(|| input.get("prompt"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| {
                let clipped: String = s.chars().take(200).collect();
                self.cfg.redactor.scrub_str(&clipped)
            });
        if let Some(turn) = self.active_turn.as_mut() {
            if let Some(entry) = turn.tracked_tools.get_mut(call_id) {
                entry.subagent_name = name.clone();
            }
        }
        if should_emit {
            out.push(ProtocolOutput::Event(AgentEvent::SubagentUpdated {
                subagent_id: call_id.to_string(),
                status: SubagentStatus::Spawned,
                name,
                summary,
            }));
        }
    }

    fn handle_assistant(&mut self, obj: &Map<String, Value>) -> Vec<ProtocolOutput> {
        let mut out = Vec::new();
        let parent_tool = obj
            .get("parent_tool_use_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if let Some(err) = obj
            .get("error")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Some(turn) = self.active_turn.as_mut() {
                turn.last_assistant_error = Some(err.to_string());
            }
        }
        let req_id = obj
            .get("requestId")
            .or_else(|| obj.get("request_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if let (Some(rid), Some(turn)) = (&req_id, self.active_turn.as_mut()) {
            turn.observed_request_ids.insert(rid.clone());
            turn.observed_dedup_keys
                .insert(claude_request_dedup_key(rid));
        }

        let Some(msg) = obj.get("message").and_then(Value::as_object) else {
            return out;
        };
        let msg_id = msg
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if let (Some(mid), Some(turn)) = (&msg_id, self.active_turn.as_mut()) {
            // Match `scan_transcript_file`'s fallback `claude_request_dedup_key(mid)` verbatim so
            // entries lacking `requestId` still deduplicate cleanly against `LiveTurn`.
            turn.observed_dedup_keys
                .insert(claude_request_dedup_key(mid));
            if req_id.is_none() {
                turn.observed_request_ids.insert(mid.clone());
            }
        }
        if let Some(model) = msg
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "<synthetic>")
        {
            if parent_tool.is_none() {
                self.current_model = model.to_string();
            }
        }
        if let (Some(usage_val), Some(turn)) = (msg.get("usage"), self.active_turn.as_mut()) {
            let tokens = extract_disjoint_tokens(usage_val);
            turn.max_single_call_prompt = turn.max_single_call_prompt.max(tokens.input_tokens());
            let call_key = msg_id
                .clone()
                .or_else(|| req_id.clone())
                .unwrap_or_else(|| format!("call-{}", turn.per_call_usage.len() + 1));
            turn.per_call_usage.insert(call_key, tokens);
        }

        if let Some(parent_id) = &parent_tool {
            let (name, is_known) = self
                .active_turn
                .as_ref()
                .and_then(|t| t.tracked_tools.get(parent_id))
                .map(|tr| (tr.subagent_name.clone(), tr.is_subagent))
                .unwrap_or((None, true));
            if is_known {
                out.push(ProtocolOutput::Event(AgentEvent::SubagentUpdated {
                    subagent_id: parent_id.clone(),
                    status: SubagentStatus::Running,
                    name,
                    summary: None,
                }));
            }
        }

        let Some(content) = msg.get("content").and_then(Value::as_array) else {
            return out;
        };
        for block in content {
            let Some(bobj) = block.as_object() else {
                continue;
            };
            let btype = bobj.get("type").and_then(Value::as_str).unwrap_or("");
            match btype {
                "text" => {
                    let Some(text) = bobj.get("text").and_then(Value::as_str) else {
                        continue;
                    };
                    if text.is_empty() {
                        continue;
                    }
                    let already_streamed =
                        self.active_turn.as_ref().is_some_and(|t| match &msg_id {
                            Some(id) => t.streamed_text_ids.contains(id),
                            None => t.streamed_any_text,
                        });
                    if !already_streamed {
                        let clean = self.cfg.redactor.scrub_str(text);
                        if let (Some(turn), None) = (self.active_turn.as_mut(), &parent_tool) {
                            turn.assistant_text.push_str(&clean);
                        }
                        out.push(ProtocolOutput::Event(AgentEvent::MessageDelta {
                            role: MessageRole::Assistant,
                            delta: clean,
                            item_id: msg_id.clone(),
                        }));
                    }
                }
                "thinking" => {
                    let Some(thought) = bobj.get("thinking").and_then(Value::as_str) else {
                        continue;
                    };
                    if thought.is_empty() {
                        continue;
                    }
                    let already_streamed =
                        self.active_turn.as_ref().is_some_and(|t| match &msg_id {
                            Some(id) => t.streamed_thought_ids.contains(id),
                            None => t.streamed_any_thought,
                        });
                    if !already_streamed {
                        let clean = self.cfg.redactor.scrub_str(thought);
                        out.push(ProtocolOutput::Event(AgentEvent::ThoughtDelta {
                            delta: clean,
                            item_id: msg_id.clone(),
                        }));
                    }
                }
                "tool_use" | "server_tool_use" | "mcp_tool_use" => {
                    let call_id = bobj
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    let tool_name = bobj
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    if call_id.is_empty() || tool_name.is_empty() {
                        continue;
                    }
                    let raw_input = bobj.get("input").cloned().unwrap_or_else(|| json!({}));
                    let door = classify_claude_tool_door(&tool_name, Some(&raw_input));
                    let is_sub = is_subagent_tool(&tool_name);
                    let already_started = if let Some(turn) = self.active_turn.as_mut() {
                        let prev_name = turn
                            .tracked_tools
                            .get(&call_id)
                            .and_then(|tr| tr.subagent_name.clone());
                        turn.tracked_tools.insert(
                            call_id.clone(),
                            TrackedToolCall {
                                tool_name: tool_name.clone(),
                                door,
                                input: Some(raw_input.clone()),
                                is_subagent: is_sub,
                                subagent_name: prev_name,
                            },
                        );
                        !turn.emitted_tool_starts.insert(call_id.clone())
                    } else {
                        false
                    };
                    if !already_started {
                        out.push(ProtocolOutput::Event(AgentEvent::ToolCall {
                            call_id: call_id.clone(),
                            tool_name: tool_name.clone(),
                            phase: ToolCallPhase::Started,
                            door: Some(door),
                            input: Some(self.cfg.redactor.scrub_json(&raw_input)),
                            output: None,
                            is_error: false,
                        }));
                    }
                    if is_sub {
                        self.maybe_emit_subagent_spawn(&call_id, &raw_input, &mut out);
                    }
                }
                _ => {}
            }
        }
        out
    }

    fn handle_user(&mut self, obj: &Map<String, Value>) -> Vec<ProtocolOutput> {
        let mut out = Vec::new();
        let user_uuid = obj
            .get("uuid")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let tool_use_result = obj
            .get("tool_use_result")
            .or_else(|| obj.get("toolUseResult"));

        if let Some(uid) = &user_uuid {
            if let Some(turn) = self.active_turn.as_mut() {
                turn.last_checkpoint_ref = Some(uid.clone());
            }
            out.push(ProtocolOutput::CheckpointObserved {
                runtime_ref: uid.clone(),
                files: Vec::new(),
            });
        }

        let Some(content) = obj
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(Value::as_array)
        else {
            return out;
        };

        for block in content {
            let Some(bobj) = block.as_object() else {
                continue;
            };
            if bobj.get("type").and_then(Value::as_str) != Some("tool_result") {
                continue;
            }
            let call_id = bobj
                .get("tool_use_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if call_id.is_empty() {
                continue;
            }
            let is_error = bobj
                .get("is_error")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let tracked = self
                .active_turn
                .as_ref()
                .and_then(|t| t.tracked_tools.get(&call_id))
                .cloned();
            let tool_name = tracked
                .as_ref()
                .map(|tr| tr.tool_name.clone())
                .or_else(|| {
                    bobj.get("tool_name")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .unwrap_or_else(|| "unknown".to_string());
            let door = tracked.as_ref().map(|tr| tr.door);
            let output = bobj.get("content").map(|c| self.cfg.redactor.scrub_json(c));

            out.push(ProtocolOutput::Event(AgentEvent::ToolCall {
                call_id: call_id.clone(),
                tool_name: tool_name.clone(),
                phase: if is_error {
                    ToolCallPhase::Failed
                } else {
                    ToolCallPhase::Completed
                },
                door,
                input: None,
                output: output.clone(),
                is_error,
            }));

            if !is_error
                && (is_file_edit_tool(&tool_name)
                    || tool_use_result
                        .and_then(|r| r.get("structuredPatch"))
                        .is_some())
            {
                if let Some((files, unified_diff)) = build_diff_from_tool(
                    &tool_name,
                    tracked.as_ref().and_then(|t| t.input.as_ref()),
                    tool_use_result,
                    &self.cfg.redactor,
                ) {
                    out.push(ProtocolOutput::Event(AgentEvent::DiffUpdated {
                        files,
                        unified_diff,
                        checkpoint_id: user_uuid.clone(),
                    }));
                }
            }

            if tracked.as_ref().is_some_and(|t| t.is_subagent) {
                let summary = output
                    .as_ref()
                    .and_then(Value::as_str)
                    .map(|s| s.chars().take(200).collect::<String>())
                    .filter(|s| !s.is_empty());
                out.push(ProtocolOutput::Event(AgentEvent::SubagentUpdated {
                    subagent_id: call_id,
                    status: if is_error {
                        SubagentStatus::Failed
                    } else {
                        SubagentStatus::Completed
                    },
                    name: tracked.and_then(|t| t.subagent_name),
                    summary,
                }));
            }
        }
        out
    }

    fn next_interaction_id(&mut self, request_id: &str) -> String {
        self.next_interaction_seq += 1;
        if self.generation == 1 {
            request_id.to_string()
        } else {
            format!(
                "g{}-s{}-{request_id}",
                self.generation, self.next_interaction_seq
            )
        }
    }

    fn is_single_gate_mounted_mcp(&self, raw_tool_name: &str) -> bool {
        if raw_tool_name.is_empty() || raw_tool_name != raw_tool_name.trim() {
            return false;
        }
        let Some(rest) = raw_tool_name.strip_prefix("mcp__") else {
            return false;
        };
        let Some((server, tool)) = rest.split_once("__") else {
            return false;
        };
        if server.is_empty()
            || tool.is_empty()
            || server != server.trim()
            || tool != tool.trim()
            || tool.contains("__")
        {
            return false;
        }
        if self.cfg.denied_tools.contains(raw_tool_name)
            || self.cfg.denied_tools.contains(tool)
            || self.cfg.always_ask_tools.contains(raw_tool_name)
            || self.cfg.always_ask_tools.contains(tool)
        {
            return false;
        }
        self.cfg.single_gate_mcp_servers.contains(server)
    }

    fn handle_control_request(&mut self, obj: &Map<String, Value>) -> Vec<ProtocolOutput> {
        let Some(request_id) = obj
            .get("request_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Vec::new();
        };
        let Some(req) = obj.get("request").and_then(Value::as_object) else {
            return Vec::new();
        };
        let subtype = req.get("subtype").and_then(Value::as_str).unwrap_or("");

        match subtype {
            "can_use_tool" => {
                let snake_name = req.get("tool_name");
                let camel_name = req.get("toolName");
                let raw_tool_name = snake_name.or(camel_name).and_then(Value::as_str);
                let exact_tool_name = match (snake_name, camel_name) {
                    (Some(a), Some(b)) => a.as_str().filter(|s| Some(*s) == b.as_str()),
                    (Some(a), None) | (None, Some(a)) => a.as_str(),
                    (None, None) => None,
                };
                let tool_name = raw_tool_name
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("unknown_tool")
                    .to_string();
                let raw_input = req.get("input").cloned().unwrap_or_else(|| json!({}));

                // Structured `AskUserQuestion` routes as an Inbox `Question`, keeping
                // interactive questions intact even in `acceptEdits` / `auto` modes.
                if tool_name == "AskUserQuestion" {
                    let questions = parse_questions(&raw_input, &self.cfg.redactor);
                    if !questions.is_empty() {
                        let interaction_id = self.next_interaction_id(request_id);
                        let question_ids = questions.iter().map(|q| q.id.clone()).collect();
                        let pending = PendingControlRequest {
                            interaction_id: interaction_id.clone(),
                            request_id: request_id.to_string(),
                            kind: ControlRequestKind::AskUserQuestion {
                                original_input: raw_input,
                                question_ids,
                            },
                        };
                        let request = InteractionRequest {
                            interaction_id,
                            title: "Claude Code requested user input".to_string(),
                            payload: InteractionPayload::Question { questions },
                            timeout_ms: None,
                        };
                        return vec![ProtocolOutput::OpenInteraction { pending, request }];
                    }
                }

                // Anti-recursion single-gate guard (`specs/agent-runtimes.md`):
                // loopback `mcp__impromptu__*` authorizes inside the Impromptu MCP bridge.
                if exact_tool_name.is_some_and(|raw| self.is_single_gate_mounted_mcp(raw)) {
                    if let Ok(line) = encode_control_success(
                        request_id,
                        json!({
                            "behavior": "allow",
                            "updatedInput": ensure_object_input(raw_input.clone()),
                        }),
                    ) {
                        return vec![ProtocolOutput::ImmediateStdin(line)];
                    }
                }

                let door = classify_claude_tool_door(&tool_name, Some(&raw_input));
                let blocked_path = req
                    .get("blocked_path")
                    .or_else(|| req.get("blockedPath"))
                    .and_then(Value::as_str);
                let scope = extract_tool_scope(&tool_name, &raw_input, blocked_path)
                    .map(|s| self.cfg.redactor.scrub_str(&s));
                let reason = req
                    .get("decision_reason")
                    .or_else(|| req.get("decisionReason"))
                    .or_else(|| req.get("reason"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|r| self.cfg.redactor.scrub_str(r));
                let suggestions = req
                    .get("permission_suggestions")
                    .or_else(|| req.get("permissionSuggestions"))
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let preview = self.cfg.redactor.scrub_json(&raw_input);
                let interaction_id = self.next_interaction_id(request_id);
                let clean_tool = self.cfg.redactor.scrub_str(&tool_name);

                let pending = PendingControlRequest {
                    interaction_id: interaction_id.clone(),
                    request_id: request_id.to_string(),
                    kind: ControlRequestKind::CanUseTool {
                        tool_name: tool_name.clone(),
                        door,
                        scope: scope.clone(),
                        original_input: raw_input,
                        permission_suggestions: suggestions,
                    },
                };
                let request = InteractionRequest {
                    interaction_id,
                    title: format!("Allow Claude Code tool '{clean_tool}'?"),
                    payload: InteractionPayload::Permission {
                        tool_name: clean_tool,
                        door,
                        scope,
                        input_preview: preview,
                        reason,
                    },
                    timeout_ms: None,
                };
                vec![ProtocolOutput::OpenInteraction { pending, request }]
            }
            "elicitation" | "mcp_elicitation" => {
                let server_name = req
                    .get("mcp_server_name")
                    .or_else(|| req.get("server_name"))
                    .or_else(|| req.get("serverName"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("mcp")
                    .to_string();
                let message = req
                    .get("message")
                    .and_then(Value::as_str)
                    .map(|m| self.cfg.redactor.scrub_str(m))
                    .unwrap_or_else(|| format!("MCP server '{server_name}' requested input"));
                let mode = match req.get("mode").and_then(Value::as_str) {
                    Some("url") => ElicitationMode::Url,
                    _ => ElicitationMode::Form,
                };
                let requested_schema = req
                    .get("requested_schema")
                    .or_else(|| req.get("requestedSchema"))
                    .or_else(|| req.get("schema"))
                    .cloned();
                let url = req
                    .get("url")
                    .and_then(Value::as_str)
                    .map(|u| self.cfg.redactor.scrub_str(u));
                let interaction_id = self.next_interaction_id(request_id);
                let clean_server = self.cfg.redactor.scrub_str(&server_name);
                let pending = PendingControlRequest {
                    interaction_id: interaction_id.clone(),
                    request_id: request_id.to_string(),
                    kind: ControlRequestKind::Elicitation { server_name },
                };
                let request = InteractionRequest {
                    interaction_id,
                    title: format!("MCP elicitation from '{clean_server}'"),
                    payload: InteractionPayload::Elicitation {
                        server_name: clean_server,
                        message,
                        mode,
                        requested_schema,
                        url,
                    },
                    timeout_ms: None,
                };
                vec![ProtocolOutput::OpenInteraction { pending, request }]
            }
            "hook_callback" => {
                let input = req.get("input").and_then(Value::as_object);
                let hook_name = input
                    .and_then(|i| i.get("hook_event_name"))
                    .or_else(|| req.get("hook_event_name"))
                    .or_else(|| req.get("callback_id"))
                    .and_then(Value::as_str)
                    .unwrap_or("hook_callback");
                let stop_hook_active = input
                    .and_then(|i| i.get("stop_hook_active"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let is_stop = hook_name.eq_ignore_ascii_case("stop");
                let mut blocked = false;
                if is_stop {
                    if let Some(turn) = self.active_turn.as_mut() {
                        if stop_hook_active
                            || turn.stop_continuations >= self.cfg.max_stop_continuations
                        {
                            blocked = true;
                        } else {
                            turn.stop_continuations += 1;
                        }
                    }
                }
                let mut out = vec![ProtocolOutput::Event(AgentEvent::HookFired {
                    hook_name: self.cfg.redactor.scrub_str(hook_name),
                    phase: HookPhase::Completed,
                    stop_hook_active,
                    blocked,
                    detail: None,
                })];
                if let Ok(line) = encode_hook_callback_response(
                    request_id,
                    !blocked,
                    blocked.then_some("stop-hook circuit breaker tripped"),
                    &self.cfg.redactor,
                ) {
                    out.push(ProtocolOutput::ImmediateStdin(line));
                }
                out
            }
            _ => Vec::new(),
        }
    }

    fn handle_control_cancel(&mut self, obj: &Map<String, Value>) -> Vec<ProtocolOutput> {
        let Some(request_id) = obj
            .get("request_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Vec::new();
        };
        vec![ProtocolOutput::CancelInteraction {
            request_id: request_id.to_string(),
        }]
    }

    fn handle_control_response(&mut self, obj: &Map<String, Value>) -> Vec<ProtocolOutput> {
        let Some(resp) = obj.get("response").and_then(Value::as_object) else {
            return Vec::new();
        };
        let Some(request_id) = resp
            .get("request_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Vec::new();
        };
        let subtype = resp
            .get("subtype")
            .and_then(Value::as_str)
            .unwrap_or("success");
        let ok = subtype == "success";
        let payload = resp
            .get("response")
            .map(|v| self.cfg.redactor.scrub_json(v))
            .unwrap_or_else(|| json!({}));
        let error = (!ok).then(|| {
            let msg = resp
                .get("error")
                .or_else(|| resp.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("control_request failed");
            self.cfg.redactor.scrub_str(msg)
        });
        vec![ProtocolOutput::ControlReply {
            request_id: request_id.to_string(),
            ok,
            payload,
            error,
        }]
    }

    fn handle_rate_limit(&mut self, frame: &Value, ts_ms: i64) -> Vec<ProtocolOutput> {
        let Ok(Some(parsed)) = parse_rate_limit_event(frame, &self.cfg.credential, ts_ms) else {
            return Vec::new();
        };
        self.observed_windows.insert(parsed.window_id.clone());
        if let CredentialBinding::Subscription { windows, .. } = &mut self.cfg.credential {
            if !windows.contains(&parsed.window_id) {
                windows.push(parsed.window_id.clone());
            }
        }
        if let Some(turn) = self.active_turn.as_mut() {
            if parsed.rejected {
                turn.rate_limited = true;
                if let Some(reset_ms) = parsed.snapshot.reset_at_ms {
                    if reset_ms > ts_ms {
                        turn.retry_after_ms = Some((reset_ms - ts_ms) as u64);
                    }
                }
            }
            turn.quota_profiles.push(parsed.profile.clone());
            turn.quota_snapshots.push(parsed.snapshot.clone());
        }
        vec![ProtocolOutput::RateLimitObserved(parsed)]
    }

    fn handle_result(&mut self, obj: &Map<String, Value>, ts_ms: i64) -> Vec<ProtocolOutput> {
        let Some(mut turn) = self.active_turn.take() else {
            return Vec::new();
        };
        let mut out = Vec::new();

        let subtype = obj
            .get("subtype")
            .and_then(Value::as_str)
            .unwrap_or("success");
        let is_error = obj
            .get("is_error")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| subtype.starts_with("error"));
        let result_text = obj
            .get("result")
            .and_then(Value::as_str)
            .map(|s| self.cfg.redactor.scrub_str(s));
        let stop_reason = obj
            .get("stop_reason")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| Some(subtype.to_string()));
        let duration_ms = obj
            .get("duration_ms")
            .or_else(|| obj.get("duration_api_ms"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let reported_cost = obj
            .get("total_cost_usd")
            .or_else(|| obj.get("cost_usd"))
            .and_then(Value::as_f64);
        let fast_mode = obj
            .get("fast_mode")
            .or_else(|| obj.get("fastMode"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let request_id = obj
            .get("request_id")
            .or_else(|| obj.get("requestId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                (turn.observed_request_ids.len() == 1)
                    .then(|| turn.observed_request_ids.iter().next().cloned())
                    .flatten()
            });

        let final_message = match (&turn.assistant_text, &result_text) {
            (s, _) if !s.is_empty() => Some(s.clone()),
            (_, Some(r)) if !r.is_empty() => Some(r.clone()),
            _ => None,
        };

        // Resolve primary + optional secondary per-model usage (e.g. Opus turn + Haiku subagent).
        let (primary_model, primary_tokens, primary_cost) =
            self.extract_result_usage(obj, &turn, reported_cost, ts_ms, &mut out);

        let max_call_prompt = if turn.max_single_call_prompt > 0 {
            turn.max_single_call_prompt
        } else {
            let num_turns = obj.get("num_turns").and_then(Value::as_u64).unwrap_or(1);
            if num_turns <= 1 {
                primary_tokens.input_tokens()
            } else {
                0
            }
        };

        // Ensure default 5h/7d subscription quota profiles accompany live reports when none fired.
        if turn.quota_profiles.is_empty() {
            if let Ok(defaults) = subscription_window_profiles(&self.cfg.credential, ts_ms) {
                turn.quota_profiles = defaults;
            }
        }

        let has_usage = primary_tokens.effective_total_tokens() > 0
            || primary_cost.is_some_and(|c| c > 0.0)
            || !turn.quota_snapshots.is_empty();
        if primary_tokens.effective_total_tokens() > 0 {
            if let Some(rid) = &request_id {
                self.live_accounted_dedup_keys
                    .insert(claude_request_dedup_key(rid));
            }
            self.live_accounted_dedup_keys
                .extend(turn.observed_dedup_keys);
        }
        let usage_report = has_usage.then(|| {
            Box::new(build_live_usage_report(LiveUsageInput {
                session_id: &self.cfg.session_id,
                turn_id: &turn.turn_id,
                model: &primary_model,
                credential: &self.cfg.credential,
                tokens: primary_tokens,
                max_single_call_prompt_tokens: max_call_prompt,
                reported_cost_usd: primary_cost,
                duration_ms,
                rate_limited: turn.rate_limited,
                retry_after_ms: turn.retry_after_ms,
                request_id,
                fast_mode,
                quota_profiles: turn.quota_profiles,
                quota_snapshots: turn.quota_snapshots,
            }))
        });

        let interrupted = turn.cancel_requested.is_some()
            || subtype == "interrupted"
            || subtype == "cancelled"
            || stop_reason.as_deref() == Some("interrupted");

        let (status, error) = if interrupted {
            (TurnCompletionStatus::Interrupted, None)
        } else if is_error {
            let err_msg = collect_result_error(obj, result_text.as_deref(), &self.cfg.redactor);
            let code = classify_failure_code(
                Some(subtype),
                turn.last_assistant_error.as_deref(),
                &err_msg,
                turn.rate_limited,
            );
            (
                TurnCompletionStatus::Failed,
                Some(TurnFailure::new(code, err_msg).normalized()),
            )
        } else {
            (TurnCompletionStatus::Completed, None)
        };

        let runtime_ref = obj
            .get("checkpoint_id")
            .or_else(|| obj.get("user_message_id"))
            .or_else(|| obj.get("uuid"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or(turn.last_checkpoint_ref);

        let checkpoint =
            (status == TurnCompletionStatus::Completed || runtime_ref.is_some()).then(|| {
                SessionCheckpoint {
                    checkpoint_id: format!("ckpt-{}-{}", self.cfg.session_id, turn.turn_seq),
                    session_id: self.cfg.session_id.clone(),
                    turn_seq: turn.turn_seq,
                    turn_id: turn.turn_id.clone(),
                    runtime_ref,
                    workspace_ref: None,
                    tape_seq: 0,
                    created_at_ms: ts_ms,
                    label: Some(format!("turn-{}", turn.turn_seq)),
                }
            });

        out.push(ProtocolOutput::Event(AgentEvent::TurnCompleted {
            turn_id: turn.turn_id,
            status,
            message: final_message,
            stop_reason,
            error,
            usage: usage_report,
            checkpoint,
        }));
        out
    }

    fn extract_result_usage(
        &self,
        obj: &Map<String, Value>,
        turn: &ActiveTurnState,
        reported_cost: Option<f64>,
        ts_ms: i64,
        out: &mut Vec<ProtocolOutput>,
    ) -> (String, DisjointTokenUsage, Option<f64>) {
        if let Some(mu) = obj
            .get("modelUsage")
            .or_else(|| obj.get("model_usage"))
            .and_then(Value::as_object)
            .filter(|m| !m.is_empty())
        {
            let mut entries: Vec<(String, DisjointTokenUsage, Option<f64>)> = mu
                .iter()
                .filter(|(k, _)| !k.trim().is_empty() && k.trim() != "<synthetic>")
                .map(|(m, v)| {
                    let toks = extract_disjoint_tokens(v);
                    let cost = v
                        .get("costUSD")
                        .or_else(|| v.get("cost_usd"))
                        .and_then(Value::as_f64);
                    (m.trim().to_string(), toks, cost)
                })
                .collect();
            if entries.len() == 1 {
                let (m, toks, c) = entries.remove(0);
                return (m, toks, c.or(reported_cost));
            }
            if entries.len() > 1 {
                let primary_idx = entries
                    .iter()
                    .position(|(m, _, _)| *m == self.current_model)
                    .unwrap_or(0);
                let (pm, ptoks, pcost) = entries.remove(primary_idx);
                for (sm, stoks, scost) in entries {
                    if stoks.effective_total_tokens() == 0 {
                        continue;
                    }
                    if let Ok(sev) = build_secondary_model_event(SecondaryModelUsageInput {
                        agent_id: &self.cfg.agent_id,
                        session_id: &self.cfg.session_id,
                        turn_id: &turn.turn_id,
                        task_id: self.cfg.task_id.as_deref(),
                        host: &self.cfg.host,
                        ts_ms,
                        model: &sm,
                        credential: &self.cfg.credential,
                        tokens: stoks,
                        reported_cost_usd: scost,
                    }) {
                        out.push(ProtocolOutput::SecondaryUsage(sev));
                    }
                }
                return (pm, ptoks, pcost);
            }
        }

        let tokens = obj
            .get("usage")
            .map(extract_disjoint_tokens)
            .filter(|t| t.effective_total_tokens() > 0)
            .unwrap_or_else(|| turn.summed_call_usage());
        let model = obj
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.current_model)
            .to_string();
        (model, tokens, reported_cost)
    }
}

fn collect_result_error(
    obj: &Map<String, Value>,
    result_text: Option<&str>,
    redactor: &LiteralRedactor,
) -> String {
    if let Some(errs) = obj.get("errors").and_then(Value::as_array) {
        let joined: Vec<String> = errs
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|e| redactor.scrub_str(e))
            .collect();
        if !joined.is_empty() {
            return joined.join("; ");
        }
    }
    if let Some(err) = obj
        .get("error")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return redactor.scrub_str(err);
    }
    if let Some(rt) = result_text.map(str::trim).filter(|s| !s.is_empty()) {
        return rt.to_string();
    }
    let subtype = obj
        .get("subtype")
        .and_then(Value::as_str)
        .unwrap_or("runtime_error");
    format!("Claude Code turn failed ({subtype})")
}
