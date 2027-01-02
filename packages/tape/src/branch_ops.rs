//! Tree branch extraction, O(N) `State` reconstruction, rewind, abandoned-branch summaries,
//! and script-replay JSON export for `impromptu_tape`.

use crate::compact::{
    is_noop_callback_output, read_callback_err_blob, resolve_blob_ref, resolve_callback_output,
    resolve_compact_input, CompactInput, MODEL_HINT_KEY,
};
use crate::{
    blob_ref, non_empty, read_compact_tape_log, read_tape_log, resolve_tape_target,
    truncate_utf8_bytes, CompactTapeLog, TapeBranchSummary, TapeLog, TapeNode, TapeRecord,
    FORK_SUMMARY_PREFIX,
};
use impromptu_core::agent::model::{
    effective_turn_directive, ensure_tool_call_auth_gate, read_output_parts,
    repair_unmatched_tool_calls, turn_output_result_from_json, write_turn_state, EventPartsExt,
};
use impromptu_core::agent::{
    Message, ModelReply, Part, ToolCall, ToolResult, TurnState as State,
};
use impromptu_core::pkg::runtime::{trace_id, TRUSTED_TRACE_ID};
use impromptu_core::redact::redact_secrets;
use impromptu_core::tool::TrustedConfig;
use impromptu_core::{Context, Event};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct BranchResume {
    pub tape_path: PathBuf,
    pub session_id: String,
    pub branch_id: String,
    pub node_id: Option<String>,
    pub state: State,
    pub trace_id: Option<String>,
    pub branch_summary: Option<TapeBranchSummary>,
}

pub(crate) fn inject_branch_summary_message(
    msgs: &mut Vec<Message>,
    summary: &TapeBranchSummary,
) {
    let Some(m) = summary.to_context_message() else {
        return;
    };
    if let Some(existing) = msgs
        .iter_mut()
        .find(|msg| msg.role == "user" && msg.content.starts_with(FORK_SUMMARY_PREFIX))
    {
        if existing.content != m.content {
            existing.content = m.content;
        }
        return;
    }
    msgs.push(m);
}

impl BranchResume {
    pub fn scope(&self) -> crate::TapeBranchScope {
        crate::TapeBranchScope::new(&self.session_id, &self.branch_id)
    }

    pub fn apply(&self, ctx: &mut Context) {
        let mut st = self.state.clone();
        if let Some(summary) = &self.branch_summary {
            inject_branch_summary_message(Arc::make_mut(&mut st.messages), summary);
        }
        write_turn_state(ctx, st);
        if trace_id(&TrustedConfig::get_from(ctx)).is_none() {
            if let Some(tid) = self.trace_id.as_deref() {
                ensure_tool_call_auth_gate(ctx);
                TrustedConfig::set_on(ctx, TRUSTED_TRACE_ID, tid);
            }
        }
    }
}

pub(crate) fn extract_branch_indices(
    log: &TapeLog,
    tid: Option<&str>,
) -> Result<Vec<usize>, String> {
    let nodes = &log.nodes;
    let ids: HashMap<&str, usize> = nodes
        .iter()
        .enumerate()
        .filter_map(|(i, n)| n.id.as_deref().and_then(non_empty).map(|id| (id, i)))
        .collect();
    let mut idx = match tid {
        Some(t) => *ids.get(t).ok_or_else(|| format!("tape node id '{t}' not found"))?,
        None if ids.is_empty() => return Ok((0..nodes.len()).collect()),
        None => {
            let (mut seen, mut roots) = (HashSet::new(), 0usize);
            let br = nodes.iter().any(|n| match n.parent_id.as_deref().and_then(non_empty) {
                Some(p) if ids.contains_key(p) => !seen.insert(p),
                _ => {
                    roots += 1;
                    roots > 1
                }
            });
            if !br {
                return Ok((0..nodes.len()).collect());
            }
            nodes
                .iter()
                .rposition(|n| n.record.kind == "turn.done" && n.id.is_some())
                .unwrap_or(nodes.len() - 1)
        }
    };
    let (mut rev, mut vis) = (Vec::new(), HashSet::new());
    while vis.insert(idx) {
        rev.push(idx);
        match nodes[idx].parent_id.as_deref().and_then(non_empty) {
            Some(p) if ids.contains_key(p) => idx = ids[p],
            Some(p) if log.header.parent_node_id.as_deref() != Some(p) && idx != 0 => {
                return Err(format!("missing parent_id '{p}'"));
            }
            _ => {
                rev.reverse();
                return Ok(rev);
            }
        }
    }
    Err(format!(
        "cycle in tape parent_id at '{}'",
        nodes[idx].id.as_deref().unwrap_or("<unnamed>")
    ))
}

pub fn extract_branch(log: &TapeLog, tid: Option<&str>) -> Result<Vec<TapeNode>, String> {
    Ok(extract_branch_indices(log, tid)?.into_iter().map(|i| log.nodes[i].clone()).collect())
}

pub(crate) fn parse_tape_event(val: &Value) -> Result<Event, serde_json::Error> {
    let mut ev = Event::deserialize(val)?;
    if !ev.has_parts() {
        if let Some(pv) = val.get("parts") {
            if let Ok(parts) = Vec::<Part>::deserialize(pv) {
                ev.set_parts(parts);
            }
        }
    }
    Ok(ev)
}

pub(crate) fn event_non_turn(ev: &Event) -> bool {
    ev.payload.get("turn").and_then(Value::as_bool) == Some(false)
}

pub(crate) fn event_triggers_turn(ev: &Event) -> bool {
    !event_non_turn(ev) && !ev.kind.starts_with("trace.") && ev.kind != "shutdown"
}

fn flush_turn_msg(state: &mut State, pending: &mut Option<Message>, seen_cfg: bool) {
    if seen_cfg {
        if let Some(user_msg) = pending.take() {
            let sys = state.system_prompt.trim().to_string();
            if !sys.is_empty() {
                let msgs = Arc::make_mut(&mut state.messages);
                if let Some(m) = msgs.first_mut().filter(|m| m.role == "system") {
                    m.content = sys;
                } else {
                    msgs.insert(0, Message { role: "system".into(), ..Message::user(sys) });
                }
            }
            Arc::make_mut(&mut state.messages).push(user_msg);
        }
    }
}

fn flush_tools(state: &mut State, trs: &mut Vec<ToolResult>) {
    if !trs.is_empty() {
        Arc::make_mut(&mut state.messages).push(Message {
            role: "user".into(),
            results: std::mem::take(trs),
            ..Default::default()
        });
    }
}

pub(crate) fn apply_branch_model_record(
    state: &mut State,
    output: &Value,
    pending_calls: &mut Vec<ToolCall>,
) {
    if let Ok(reply) = ModelReply::deserialize(&output["Ok"]) {
        *pending_calls = reply.calls.clone();
        let stamped_model = reply
            .meta
            .get("canonical_model")
            .and_then(Value::as_str)
            .and_then(non_empty)
            .or_else(|| reply.meta.get("model").and_then(Value::as_str).and_then(non_empty))
            .or_else(|| {
                state
                    .plugin_state
                    .get(MODEL_HINT_KEY)
                    .and_then(|v| v.get("model"))
                    .and_then(Value::as_str)
                    .and_then(non_empty)
            })
            .map(String::from);
        let mut m = Message::user(&reply.text);
        m.role = "model".into();
        (m.thought, m.signature, m.calls, m.model) =
            (reply.thought, reply.signature, reply.calls, stamped_model);
        Arc::make_mut(&mut state.messages).push(m);
    }
}

fn stamp_model_done(state: &mut State, input: &CompactInput) {
    if input.kind.as_deref() == Some("model.done") {
        if let Some(mid) = input.payload_model().map(str::trim).filter(|s| !s.is_empty()) {
            if state
                .messages
                .last()
                .is_some_and(|m| m.role == "model" && m.model.is_none())
            {
                if let Some(m) = Arc::make_mut(&mut state.messages).last_mut() {
                    m.model = Some(mid.to_string());
                }
            }
        }
    }
}

pub(crate) fn apply_branch_callback_record(
    state: &mut State,
    input: &CompactInput,
    output: &Value,
    pending_calls: &mut Vec<ToolCall>,
    pending_tools: &mut Vec<ToolResult>,
) {
    let kind = input.kind.as_deref();
    stamp_model_done(state, input);
    match turn_output_result_from_json(output) {
        Ok(Ok(out)) => {
            if kind == Some("tool.done") {
                let cid = input.payload_call_id();
                let idx = cid
                    .and_then(|id| pending_tools.iter().position(|t| t.id == id))
                    .or_else(|| pending_tools.len().checked_sub(1));
                if let Some(tr) = idx.and_then(|i| pending_tools.get_mut(i)) {
                    if let Some(t) = out.as_text() {
                        if tr.output.is_ok() {
                            tr.output = Ok(t.to_string());
                        }
                    }
                    let parts = read_output_parts(&out);
                    if !parts.is_empty() {
                        tr.parts = parts;
                    }
                }
            }
            let eff = effective_turn_directive(&out);
            if !eff.is_noop() {
                let _ = eff.apply_to(state);
            }
        }
        Ok(Err(reason)) if kind == Some("tool.call") => {
            if let Some(cid) = input.payload_id() {
                if let Some(pos) = pending_calls.iter().position(|c| c.id == cid) {
                    let call = pending_calls.remove(pos);
                    pending_tools.push(ToolResult {
                        id: call.id,
                        name: call.name,
                        output: Err(reason),
                        parts: Vec::new(),
                    });
                }
            }
        }
        _ => {}
    }
}

fn fold_branch_records(
    tape: &Path,
    state: &mut State,
    nodes: &mut [TapeNode],
    inputs: &[CompactInput],
    branch_idx: &[usize],
    keep_full_plugin_state: bool,
) -> Result<(), String> {
    let mut pending_calls: Vec<ToolCall> = Vec::new();
    let mut pending_tools: Vec<ToolResult> = Vec::new();
    let mut pending_turn_msg: Option<Message> = None;
    let mut seen_turn_config = false;
    let mut input_cache: HashMap<String, CompactInput> = HashMap::new();
    let mut blob_cache: HashMap<String, Value> = HashMap::new();
    let mut cb_out_cache: HashMap<String, Value> = HashMap::new();
    for &i in branch_idx {
        let r = &mut nodes[i].record;
        let raw_in = &inputs[i];
        match r.kind.as_str() {
            "event" => {
                let inp = resolve_compact_input(tape, raw_in, &mut input_cache)?;
                let out = resolve_blob_ref(tape, &r.output, &mut blob_cache)?;
                if inp.mid_turn {
                    if let Ok(ev) = parse_tape_event(out) {
                        if ev.kind == "steer" && !event_non_turn(&ev) {
                            let txt = ev.payload["text"].as_str().unwrap_or("").trim();
                            if !txt.is_empty() {
                                flush_turn_msg(state, &mut pending_turn_msg, seen_turn_config);
                                flush_tools(state, &mut pending_tools);
                                Arc::make_mut(&mut state.messages)
                                    .push(Message { parts: ev.parts(), ..Message::user(txt) });
                            }
                        }
                    }
                } else {
                    if out["kind"] == "shutdown" {
                        continue;
                    }
                    if let Ok(ev) = parse_tape_event(out) {
                        let txt = ev.payload["text"].as_str().unwrap_or("").trim().to_string();
                        if event_triggers_turn(&ev) && !txt.is_empty() {
                            if seen_turn_config
                                || !pending_tools.is_empty()
                                || !pending_calls.is_empty()
                            {
                                flush_turn_msg(state, &mut pending_turn_msg, seen_turn_config);
                                flush_tools(state, &mut pending_tools);
                                if !pending_calls.is_empty() {
                                    let _ = repair_unmatched_tool_calls(
                                        Arc::make_mut(&mut state.messages),
                                        "interrupted",
                                    );
                                    pending_calls.clear();
                                }
                                seen_turn_config = false;
                            }
                            pending_turn_msg =
                                Some(Message { parts: ev.parts(), ..Message::user(txt) });
                        }
                    }
                }
            }
            "config" => {
                let out = resolve_blob_ref(tape, &r.output, &mut blob_cache)?;
                if let Some(p) = out["prompt"].as_str() {
                    state.system_prompt = p.to_string();
                }
                seen_turn_config = true;
            }
            "model" => {
                let out = resolve_blob_ref(tape, &r.output, &mut blob_cache)?;
                flush_turn_msg(state, &mut pending_turn_msg, seen_turn_config);
                flush_tools(state, &mut pending_tools);
                pending_calls.clear();
                apply_branch_model_record(state, out, &mut pending_calls);
            }
            "tool" => {
                let out = resolve_blob_ref(tape, &r.output, &mut blob_cache)?;
                flush_turn_msg(state, &mut pending_turn_msg, seen_turn_config);
                if let Ok(tr) = ToolResult::deserialize(out) {
                    pending_calls.retain(|c| c.id != tr.id);
                    pending_tools.push(tr);
                }
            }
            "callback" => {
                if raw_in.blob.is_none() && raw_in.kind.as_deref() == Some("app.start") {
                    continue;
                }
                let out = resolve_callback_output(
                    tape,
                    &mut r.output,
                    keep_full_plugin_state,
                    &mut cb_out_cache,
                )?;
                let out_noop = is_noop_callback_output(out);
                let needs_flush_check = seen_turn_config && pending_turn_msg.is_some();
                let needs_model_stamp = state
                    .messages
                    .last()
                    .is_some_and(|m| m.role == "model" && m.model.is_none());
                if out_noop && !needs_flush_check && !needs_model_stamp {
                    continue;
                }
                let inp = resolve_compact_input(tape, raw_in, &mut input_cache)?;
                if inp.kind.as_deref() == Some("app.start") {
                    continue;
                }
                if inp.kind.as_deref() != Some("turn.start") {
                    flush_turn_msg(state, &mut pending_turn_msg, seen_turn_config);
                }
                if out_noop {
                    stamp_model_done(state, inp);
                } else {
                    apply_branch_callback_record(
                        state,
                        inp,
                        out,
                        &mut pending_calls,
                        &mut pending_tools,
                    );
                }
            }
            "turn.done" => {
                let inp = resolve_compact_input(tape, raw_in, &mut input_cache)?;
                flush_turn_msg(state, &mut pending_turn_msg, seen_turn_config);
                flush_tools(state, &mut pending_tools);
                let st = inp.status.as_deref();
                if !pending_calls.is_empty() {
                    let _ = repair_unmatched_tool_calls(
                        Arc::make_mut(&mut state.messages),
                        st.unwrap_or("interrupted"),
                    );
                    pending_calls.clear();
                }
                if st != Some("preempted") && (st != Some("denied") || seen_turn_config) {
                    state.turns += 1;
                }
                if matches!(st, Some("error" | "denied" | "preempted"))
                    && (st != Some("denied") || seen_turn_config)
                {
                    let out = resolve_blob_ref(tape, &r.output, &mut blob_cache)?;
                    if let Some(reply) = out["reply"].as_str().filter(|s| !s.is_empty()) {
                        let mut m = Message::user(reply);
                        m.role = "model".into();
                        Arc::make_mut(&mut state.messages).push(m);
                    }
                }
                pending_turn_msg = None;
                seen_turn_config = false;
            }
            _ => {}
        }
    }
    // Close any trailing turn interrupted without a `turn.done` record (e.g. abrupt signal) so
    // resumed branches never expose an orphaned `ToolCall` or drop already-recorded tool results.
    flush_turn_msg(state, &mut pending_turn_msg, seen_turn_config);
    flush_tools(state, &mut pending_tools);
    let _ = repair_unmatched_tool_calls(
        Arc::make_mut(&mut state.messages),
        "interrupted",
    );
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TapeRewindResult {
    pub tape_path: String,
    pub target_node_id: Option<String>,
    pub rewound_turns: usize,
    pub turns: u64,
    #[schemars(with = "Vec<serde_json::Value>")]
    pub messages: Vec<Message>,
    #[schemars(with = "serde_json::Value")]
    pub state: State,
}

/// Rewinds an append-only tape branch by `steps` completed turns (default `1`) or to an explicit
/// `target_node_id`, returning the reconstructed `State` & target branch head without truncating
/// the underlying `.jsonl` log.
pub fn rewind_tape_turns(
    path: &Path,
    current_head: Option<&str>,
    steps: Option<usize>,
    target_node_id: Option<&str>,
) -> Result<TapeRewindResult, String> {
    if steps.is_some() && target_node_id.is_some() {
        return Err("specify either 'steps' or 'node_id', not both".into());
    }
    if steps == Some(0) {
        return Err("undo steps must be >= 1".into());
    }

    let compact = read_compact_tape_log(path)?;
    let branch_idx = extract_branch_indices(&compact.log, current_head)?;
    let turn_ids: Vec<Option<String>> = branch_idx
        .iter()
        .filter_map(|&i| {
            let n = &compact.log.nodes[i];
            (n.record.kind == "turn.done" && n.id.is_some()).then(|| n.id.clone())
        })
        .collect();

    if let Some(nid) = target_node_id.and_then(non_empty) {
        if !compact.log.nodes.iter().any(|n| n.id.as_deref() == Some(nid)) {
            return Err(format!("tape node '{nid}' not found in {}", path.display()));
        }
        let target_pos =
            branch_idx.iter().position(|&i| compact.log.nodes[i].id.as_deref() == Some(nid));
        let rewound_turns = match target_pos {
            Some(pos) => branch_idx[pos + 1..]
                .iter()
                .filter(|&&i| compact.log.nodes[i].record.kind == "turn.done")
                .count(),
            None => 0,
        };
        let resumed = reconstruct_branch_from_compact(path, compact, Some(nid))?;
        return Ok(TapeRewindResult {
            tape_path: path.display().to_string(),
            target_node_id: Some(nid.to_string()),
            rewound_turns,
            turns: resumed.state.turns,
            messages: resumed.state.messages.to_vec(),
            state: resumed.state,
        });
    }

    let n_steps = steps.unwrap_or(1);
    if turn_ids.is_empty() {
        return Err("nothing to undo on current tape branch".into());
    }
    if n_steps > turn_ids.len() {
        return Err(format!(
            "cannot undo {n_steps} turn(s): only {} turn(s) recorded on current branch",
            turn_ids.len()
        ));
    }

    if n_steps == turn_ids.len() {
        let state = if let Some(pt) = compact.log.header.parent_tape.as_deref() {
            reconstruct_branch_from_path(pt, compact.log.header.parent_node_id.as_deref())?.state
        } else {
            compact.log.header.init_state.clone().unwrap_or_default()
        };
        return Ok(TapeRewindResult {
            tape_path: path.display().to_string(),
            target_node_id: None,
            rewound_turns: n_steps,
            turns: state.turns,
            messages: state.messages.to_vec(),
            state,
        });
    }

    let target = turn_ids[turn_ids.len() - 1 - n_steps].clone();
    let resumed = reconstruct_branch_from_compact(path, compact, target.as_deref())?;
    Ok(TapeRewindResult {
        tape_path: path.display().to_string(),
        target_node_id: target,
        rewound_turns: n_steps,
        turns: resumed.state.turns,
        messages: resumed.state.messages.to_vec(),
        state: resumed.state,
    })
}

pub fn reconstruct_branch_from_path(pt: &Path, tid: Option<&str>) -> Result<BranchResume, String> {
    let compact = read_compact_tape_log(pt)?;
    reconstruct_branch_from_compact(pt, compact, tid)
}

pub(crate) fn reconstruct_branch_from_compact(
    pt: &Path,
    mut compact: CompactTapeLog,
    tid: Option<&str>,
) -> Result<BranchResume, String> {
    let branch_idx = extract_branch_indices(&compact.log, tid)?;
    let scope = crate::branch_state::branch_scope_from_compact(&compact, pt, &branch_idx);
    let node_id = tid
        .map(str::to_string)
        .or_else(|| branch_idx.iter().rev().find_map(|&i| compact.log.nodes[i].id.clone()));
    let last_ps = compact.last_non_empty_plugin_state(pt, &branch_idx)?;
    let mut hdr = compact.log.header;
    let mut state = hdr.init_state.take().unwrap_or_default();
    if let Some(parent_tape) = hdr.parent_tape.as_deref() {
        let need_msgs = state.messages.is_empty();
        let need_ps = last_ps.is_empty();
        if need_msgs || need_ps {
            if let Ok(parent) =
                reconstruct_branch_from_path(parent_tape, hdr.parent_node_id.as_deref())
            {
                if need_msgs {
                    state.messages = parent.state.messages;
                    if state.turns == 0 {
                        state.turns = parent.state.turns;
                    }
                }
                if need_ps {
                    for (k, v) in parent.state.plugin_state {
                        state.plugin_state.entry(k).or_insert(v);
                    }
                }
            }
        }
    }
    fold_branch_records(
        pt,
        &mut state,
        &mut compact.log.nodes,
        &compact.inputs,
        &branch_idx,
        last_ps.is_empty(),
    )?;
    state.shutting_down = false;
    if !last_ps.is_empty() {
        state.plugin_state = last_ps;
    }
    let branch_summary = hdr.branch_summary.map(redact_branch_summary);
    if let Some(summary) = &branch_summary {
        inject_branch_summary_message(Arc::make_mut(&mut state.messages), summary);
    }
    Ok(BranchResume {
        tape_path: pt.into(),
        session_id: scope.session_id,
        branch_id: scope.branch_id,
        node_id,
        state,
        trace_id: hdr.trace_id,
        branch_summary,
    })
}

fn sanitize_summary_str(s: &str, max_bytes: usize) -> String {
    truncate_utf8_bytes(&redact_secrets(s.trim()), max_bytes).0
}

fn redact_branch_summary(mut s: TapeBranchSummary) -> TapeBranchSummary {
    s.attempt_summary = sanitize_summary_str(&s.attempt_summary, 240);
    s.outcome = sanitize_summary_str(&s.outcome, 48);
    s.lessons = s
        .lessons
        .into_iter()
        .map(|l| sanitize_summary_str(&l, 200))
        .filter(|l| !l.is_empty())
        .collect();
    s.failed_tools = s
        .failed_tools
        .into_iter()
        .map(|t| sanitize_summary_str(&t, 160))
        .filter(|t| !t.is_empty())
        .collect();
    s
}

fn push_unique_capped(out: &mut Vec<String>, item: String, max_items: usize) {
    if !item.is_empty() && out.len() < max_items && !out.contains(&item) {
        out.push(item);
    }
}

fn is_strict_descendant(
    nodes: &[TapeNode],
    ids: &HashMap<&str, usize>,
    mut idx: usize,
    ancestor_id: &str,
) -> bool {
    if nodes[idx].id.as_deref() == Some(ancestor_id) {
        return false;
    }
    let mut vis = HashSet::new();
    while vis.insert(idx) {
        match nodes[idx].parent_id.as_deref().and_then(non_empty) {
            Some(p) if p == ancestor_id => return true,
            Some(p) if ids.contains_key(p) => idx = ids[p],
            _ => return false,
        }
    }
    false
}

#[derive(Default)]
struct AbandonedSummaryAcc {
    prompts: Vec<String>,
    failed_tools: Vec<String>,
    lessons: Vec<String>,
    last_reply: String,
    abandoned_turns: u64,
    saw_error: bool,
    saw_preempted: bool,
    last_completed: bool,
}

impl AbandonedSummaryAcc {
    fn fold_blocked_tool(&mut self, name: &str, reason: &str) {
        self.saw_error = true;
        let entry = format!("{name}: {}", sanitize_summary_str(reason, 120));
        push_unique_capped(&mut self.failed_tools, sanitize_summary_str(&entry, 160), 8);
        push_unique_capped(
            &mut self.lessons,
            sanitize_summary_str(&format!("Blocked tool '{name}' failed: {reason}"), 200),
            8,
        );
    }

    fn fold_parts(&mut self, kind: &str, status: Option<&str>, output: &Value) {
        match kind {
            "event" => {
                if let Ok(ev) = parse_tape_event(output) {
                    if event_triggers_turn(&ev) {
                        if let Some(t) = ev.payload["text"].as_str().and_then(non_empty) {
                            push_unique_capped(&mut self.prompts, sanitize_summary_str(t, 120), 3);
                        }
                    }
                }
            }
            "tool" => {
                if let Ok(tr) = ToolResult::deserialize(output) {
                    if let Err(err) = tr.output {
                        self.saw_error = true;
                        let entry = format!("{}: {}", tr.name, sanitize_summary_str(&err, 120));
                        push_unique_capped(
                            &mut self.failed_tools,
                            sanitize_summary_str(&entry, 160),
                            8,
                        );
                        push_unique_capped(
                            &mut self.lessons,
                            sanitize_summary_str(
                                &format!("Avoid repeating failing tool '{}': {}", tr.name, err),
                                200,
                            ),
                            8,
                        );
                    }
                }
            }
            "model" => {
                if let Some(err) = output["Err"].as_str().and_then(non_empty) {
                    self.saw_error = true;
                    push_unique_capped(
                        &mut self.lessons,
                        sanitize_summary_str(&format!("Model error on abandoned branch: {err}"), 200),
                        8,
                    );
                } else if let Some(txt) = output["Ok"]["text"].as_str().and_then(non_empty) {
                    self.last_reply = sanitize_summary_str(txt, 140);
                }
            }
            "turn.done" => {
                self.abandoned_turns += 1;
                let st = status.unwrap_or("completed");
                let reply = output["reply"].as_str().and_then(non_empty).unwrap_or("");
                if !reply.is_empty() {
                    self.last_reply = sanitize_summary_str(reply, 140);
                }
                match st {
                    "error" | "denied" => {
                        self.saw_error = true;
                        self.last_completed = false;
                        if !reply.is_empty() {
                            push_unique_capped(
                                &mut self.lessons,
                                sanitize_summary_str(
                                    &format!("Abandoned turn ended with '{st}': {reply}"),
                                    200,
                                ),
                                8,
                            );
                        }
                    }
                    "preempted" => {
                        self.saw_preempted = true;
                        self.last_completed = false;
                    }
                    _ => self.last_completed = true,
                }
            }
            _ => {}
        }
    }

    fn fold_node(&mut self, r: &TapeRecord) {
        if r.kind == "callback" {
            if r.input["kind"] == "tool.call" {
                if let Some(reason) = r.output["Err"].as_str().and_then(non_empty) {
                    let name = r.input["payload"]["name"].as_str().unwrap_or("tool");
                    self.fold_blocked_tool(name, reason);
                }
            }
            return;
        }
        self.fold_parts(&r.kind, r.input["status"].as_str(), &r.output);
    }

    fn fold_compact_node(
        &mut self,
        tape: &Path,
        r: &TapeRecord,
        raw_in: &CompactInput,
        input_cache: &mut HashMap<String, CompactInput>,
        blob_cache: &mut HashMap<String, Value>,
        cb_err_cache: &mut HashMap<String, Option<String>>,
    ) -> Result<(), String> {
        match r.kind.as_str() {
            "callback" => {
                if raw_in.blob.is_none() && raw_in.kind.as_deref() != Some("tool.call") {
                    return Ok(());
                }
                let reason = if let Some(sha) = blob_ref(&r.output) {
                    if !cb_err_cache.contains_key(sha) {
                        cb_err_cache.insert(sha.to_owned(), read_callback_err_blob(tape, sha)?);
                    }
                    cb_err_cache[sha].as_deref().and_then(non_empty)
                } else {
                    r.output["Err"].as_str().and_then(non_empty)
                };
                let Some(reason) = reason else {
                    return Ok(());
                };
                let inp = resolve_compact_input(tape, raw_in, input_cache)?;
                if inp.kind.as_deref() == Some("tool.call") {
                    self.fold_blocked_tool(inp.payload_name().unwrap_or("tool"), reason);
                }
            }
            "turn.done" => {
                let inp = resolve_compact_input(tape, raw_in, input_cache)?;
                let out = resolve_blob_ref(tape, &r.output, blob_cache)?;
                self.fold_parts("turn.done", inp.status.as_deref(), out);
            }
            kind @ ("event" | "tool" | "model") => {
                let out = resolve_blob_ref(tape, &r.output, blob_cache)?;
                self.fold_parts(kind, None, out);
            }
            _ => {}
        }
        Ok(())
    }
}

fn summarize_abandoned_branch_inner(
    log: &TapeLog,
    compact_src: Option<(&Path, &[CompactInput])>,
    fork_node_id: Option<&str>,
) -> Result<TapeBranchSummary, String> {
    let kept_idx = extract_branch_indices(log, fork_node_id)?;
    let mut input_cache: HashMap<String, CompactInput> = HashMap::new();
    let mut turns_before_fork = 0u64;
    for &i in &kept_idx {
        let r = &log.nodes[i].record;
        if r.kind != "turn.done" {
            continue;
        }
        let status = match compact_src {
            Some((tape, inputs)) => {
                resolve_compact_input(tape, &inputs[i], &mut input_cache)?.status.as_deref()
            }
            None => r.input["status"].as_str(),
        };
        if status != Some("denied") {
            turns_before_fork += 1;
        }
    }
    let Some(fid) = fork_node_id.and_then(non_empty) else {
        return Ok(TapeBranchSummary {
            outcome: "clean_fork".into(),
            turns_before_fork,
            ..Default::default()
        });
    };
    let kept_seqs: HashSet<u64> = kept_idx.iter().map(|&i| log.nodes[i].record.seq).collect();
    let ids: HashMap<&str, usize> = log
        .nodes
        .iter()
        .enumerate()
        .filter_map(|(i, n)| n.id.as_deref().and_then(non_empty).map(|id| (id, i)))
        .collect();
    let tail_tip = (!ids.is_empty()).then(|| {
        log.nodes
            .iter()
            .enumerate()
            .rev()
            .find(|(i, n)| {
                !kept_seqs.contains(&n.record.seq)
                    && n.id.is_some()
                    && is_strict_descendant(&log.nodes, &ids, *i, fid)
            })
            .and_then(|(_, n)| n.id.clone())
    }).flatten();
    let abandoned_idx: Vec<usize> = if let Some(tip) = tail_tip.as_deref() {
        extract_branch_indices(log, Some(tip))?
            .into_iter()
            .filter(|&i| !kept_seqs.contains(&log.nodes[i].record.seq))
            .collect()
    } else if ids.is_empty() {
        let fork_idx = log
            .nodes
            .iter()
            .position(|n| n.id.as_deref() == Some(fid))
            .unwrap_or(log.nodes.len());
        (fork_idx.saturating_add(1)..log.nodes.len()).collect()
    } else {
        Vec::new()
    };

    if abandoned_idx.is_empty() {
        return Ok(TapeBranchSummary {
            outcome: "clean_fork".into(),
            fork_node_id: Some(fid.to_owned()),
            turns_before_fork,
            ..Default::default()
        });
    }

    let abandoned_branch_id =
        tail_tip.or_else(|| abandoned_idx.iter().rev().find_map(|&i| log.nodes[i].id.clone()));
    let mut acc = AbandonedSummaryAcc::default();
    match compact_src {
        Some((tape, inputs)) => {
            let mut blob_cache = HashMap::new();
            let mut cb_err_cache = HashMap::new();
            for i in abandoned_idx {
                acc.fold_compact_node(
                    tape,
                    &log.nodes[i].record,
                    &inputs[i],
                    &mut input_cache,
                    &mut blob_cache,
                    &mut cb_err_cache,
                )?;
            }
        }
        None => {
            for i in abandoned_idx {
                acc.fold_node(&log.nodes[i].record);
            }
        }
    }

    let outcome = if (acc.saw_error && !acc.last_completed) || !acc.failed_tools.is_empty() {
        "failed"
    } else if acc.saw_preempted && !acc.last_completed {
        "abandoned_preempted"
    } else {
        "abandoned"
    };

    if acc.lessons.is_empty() {
        let note = match (acc.prompts.last(), acc.last_reply.is_empty()) {
            (Some(p), false) => format!("Prior branch explored '{p}' -> '{}'", acc.last_reply),
            (Some(p), true) => format!("Prior branch attempted '{p}'"),
            (None, false) => format!("Prior branch concluded: {}", acc.last_reply),
            (None, true) => String::new(),
        };
        push_unique_capped(&mut acc.lessons, sanitize_summary_str(&note, 200), 8);
    }

    let turn_cnt = acc.abandoned_turns.max(1);
    let detail = acc.prompts.join(" | ");
    let raw_summary = if detail.is_empty() {
        format!("Abandoned {turn_cnt} turn(s) ({outcome}) after fork '{fid}'")
    } else {
        format!("Abandoned {turn_cnt} turn(s) ({outcome}) after fork '{fid}': {detail}")
    };

    Ok(redact_branch_summary(TapeBranchSummary {
        attempt_summary: raw_summary,
        outcome: outcome.into(),
        lessons: acc.lessons,
        abandoned_branch_id,
        fork_node_id: Some(fid.to_owned()),
        turns_before_fork,
        failed_tools: acc.failed_tools,
    }))
}

pub fn summarize_abandoned_branch(
    log: &TapeLog,
    fork_node_id: Option<&str>,
) -> Result<TapeBranchSummary, String> {
    summarize_abandoned_branch_inner(log, None, fork_node_id)
}

pub(crate) fn summarize_abandoned_branch_compact(
    path: &Path,
    compact: &CompactTapeLog,
    fork_node_id: Option<&str>,
) -> Result<TapeBranchSummary, String> {
    summarize_abandoned_branch_inner(&compact.log, Some((path, &compact.inputs)), fork_node_id)
}

pub fn resume_branch(root: &Path, spec: &str) -> Result<BranchResume, String> {
    resume_branch_with_summary(root, spec, false)
}

pub fn resume_branch_with_summary(
    root: &Path,
    spec: &str,
    include_summary: bool,
) -> Result<BranchResume, String> {
    let (path, node_id) = resolve_tape_target(root, spec)?;
    let compact = read_compact_tape_log(&path)?;
    let summary = if include_summary {
        Some(summarize_abandoned_branch_compact(&path, &compact, node_id.as_deref())?)
            .filter(TapeBranchSummary::has_content)
    } else {
        None
    };
    let mut br = reconstruct_branch_from_compact(&path, compact, node_id.as_deref())?;
    if let Some(summary) = summary {
        inject_branch_summary_message(Arc::make_mut(&mut br.state.messages), &summary);
        br.branch_summary = Some(summary);
    }
    Ok(br)
}

fn export_model_step(reply: &ModelReply) -> Value {
    let mut step = serde_json::Map::new();
    if !reply.text.is_empty() {
        step.insert("text".into(), json!(reply.text));
    }
    if !reply.thought.is_empty() {
        step.insert("thought".into(), json!(reply.thought));
    }
    if let Some(sig) = reply.signature.as_deref().filter(|s| !s.is_empty()) {
        step.insert("signature".into(), json!(sig));
    }
    if !reply.calls.is_empty() {
        let calls: Vec<Value> = reply
            .calls
            .iter()
            .map(|c| json!({"id": c.id, "name": c.name, "args": c.args}))
            .collect();
        step.insert("calls".into(), Value::Array(calls));
    }
    let mut usage = serde_json::Map::new();
    for k in ["tokens_in", "tokens_out", "tokens_thought", "tokens_cached", "cost_usd"] {
        if let Some(v) = reply.meta.get(k) {
            usage.insert(k.into(), v.clone());
        }
    }
    if !usage.is_empty() {
        step.insert("usage".into(), Value::Object(usage));
    }
    if reply.ms > 0 {
        step.insert("ms".into(), json!(reply.ms));
    }
    if let Some(ttft) = reply.ttft_ms {
        step.insert("ttft_ms".into(), json!(ttft));
    }
    Value::Object(step)
}

fn export_step_done_fallback(nodes: &[TapeNode]) -> Vec<Value> {
    let mut steps = Vec::new();
    for node in nodes {
        let rec = &node.record;
        if rec.kind != "step.done" {
            continue;
        }
        let payload = rec.input.get("payload").unwrap_or(&rec.output);
        let Some(obj) = payload.as_object() else { continue };
        let mut step = serde_json::Map::new();
        if let Some(err) = obj.get("error").and_then(Value::as_str) {
            step.insert("error".into(), json!({"kind": "other", "message": err}));
        } else {
            if let Some(text) = obj.get("text").and_then(Value::as_str) {
                step.insert("text".into(), json!(text));
            }
            if let Some(thought) = obj.get("thought").and_then(Value::as_str) {
                step.insert("thought".into(), json!(thought));
            }
            if let Some(calls) = obj.get("calls").and_then(Value::as_array) {
                if !calls.is_empty() {
                    step.insert("calls".into(), Value::Array(calls.clone()));
                }
            }
            let mut usage = serde_json::Map::new();
            for k in ["tokens_in", "tokens_out", "tokens_thought", "tokens_cached", "cost_usd"] {
                if let Some(v) = obj.get(k) {
                    usage.insert(k.into(), v.clone());
                }
            }
            if !usage.is_empty() {
                step.insert("usage".into(), Value::Object(usage));
            }
        }
        if !step.is_empty() {
            steps.push(Value::Object(step));
        }
    }
    steps
}

/// Exports recorded model turns from a [`TapeLog`] branch into a declarative `script:<path>`
/// JSON document (`{ "model_name", "on_exhausted": "error", "steps": [...] }`).
///
/// Prefers native `kind == "model"` records (decoded from `Result<ModelReply, String>`) and
/// falls back to OOP `step.done` records when no native `model` records exist on the branch.
pub fn export_tape_to_script_json(log: &TapeLog, branch: Option<&str>) -> Result<Value, String> {
    let nodes = extract_branch(log, branch)?;
    let mut steps: Vec<Value> = Vec::new();
    let mut model_name = log.header.model.clone();

    for node in &nodes {
        let rec = &node.record;
        if rec.kind != "model" {
            continue;
        }
        if model_name.is_none() {
            model_name = rec.model.clone();
        }
        let Ok(res) = serde_json::from_value::<Result<ModelReply, String>>(rec.output.clone())
        else {
            continue;
        };
        match res {
            Ok(reply) => steps.push(export_model_step(&reply)),
            Err(err_msg) => steps.push(json!({"error": {"kind": "other", "message": err_msg}})),
        }
    }

    if steps.is_empty() {
        steps = export_step_done_fallback(&nodes);
    }

    if steps.is_empty() {
        return Err("tape branch contains no recorded model or step.done turns".into());
    }

    let mut doc = serde_json::Map::new();
    doc.insert("on_exhausted".into(), json!("error"));
    if let Some(m) = model_name {
        doc.insert("model_name".into(), json!(m));
    }
    doc.insert("steps".into(), Value::Array(steps));
    Ok(Value::Object(doc))
}

/// Reads a tape JSONL file from disk and exports the selected branch as a `script:<path>` JSON
/// document.
pub fn export_tape_path_to_script_json(path: &Path, branch: Option<&str>) -> Result<Value, String> {
    let log = read_tape_log(path)?;
    export_tape_to_script_json(&log, branch)
}
