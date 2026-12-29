//! Friction-diagnosis & proactive learning analyzer across [`TapeLog`] and `tape/*` trace streams.

use crate::tape_io::{
    extract_branch, extract_skills_usage_from_state, infer_partition_root, is_remote_store_target,
    non_empty, read_tape_log, traces_db_path_for_store, truncate_utf8_bytes, InsightsPartition,
    SkillUsageSummary, TapeLog, TapeRpcTraceClient, TraceEntry, TraceSource,
};
use impromptu_core::redact::redact_secrets;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

pub const METHOD_INSIGHTS_DIAGNOSE_FRICTION: &str = "insights/diagnose_friction";
pub const METHOD_INSIGHTS_DISTILL_DREAM: &str = "insights/distill_dream";
pub const DEFAULT_DREAM_DISTILL_LIMIT: usize = 1000;
pub const DEFAULT_FRICTION_EVENT_LIMIT: usize = 500;
pub const MAX_FRICTION_EVENT_LIMIT: usize = 5000;
pub const DEFAULT_MAX_SUGGESTIONS: usize = 5;
pub const MAX_SUGGESTIONS_CAP: usize = 10;
pub const DEFAULT_MAX_TIPS: usize = 3;
pub const MAX_TIPS_CAP: usize = 6;
pub const DEFAULT_MIN_CONFIDENCE: u8 = 55;

const MAX_SNIPPET_BYTES: usize = 160;
const MAX_SAMPLES_PER_SIGNAL: usize = 3;
const CORRECTION_MARKERS: [&str; 17] = [
    "no,",
    "no ",
    "not that",
    "wrong",
    "don't",
    "do not",
    "stop ",
    "instead",
    "actually,",
    "actually ",
    "revert",
    "undo",
    "why did you",
    "still failing",
    "fix that",
    "you forgot",
    "try again",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SignalKind {
    RepeatedUserCorrection,
    ToolErrorLoop,
    RetryLoop,
    TurnPreemptionChurn,
    ModelErrorBurst,
    UnusedSkillDiscoveryGap,
    HighLatencyStepChurn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SuggestionKind {
    Decision,
    Skill,
    Simplification,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TipCategory {
    OopPlugin,
    SkillIdiom,
    RecordedDecision,
    TapeWorkflow,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct FrictionSignal {
    pub kind: SignalKind,
    pub occurrences: usize,
    pub confidence: u8,
    pub summary: String,
    pub turns: Vec<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_or_target: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub samples: Vec<String>,
}

impl Default for FrictionSignal {
    fn default() -> Self {
        Self {
            kind: SignalKind::ToolErrorLoop,
            occurrences: 0,
            confidence: 0,
            summary: String::new(),
            turns: Vec::new(),
            tool_or_target: None,
            samples: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LearningSuggestion {
    pub kind: SuggestionKind,
    pub title: String,
    pub rationale: String,
    pub action_hint: String,
    pub confidence: u8,
    pub signal_kinds: Vec<SignalKind>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ContextualTip {
    pub category: TipCategory,
    pub title: String,
    pub body: String,
    pub trigger_signal: SignalKind,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct FrictionDiagnosisInput {
    pub agent_id: Option<String>,
    pub store_path: Option<String>,
    pub tape_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_alias: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust_tier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acl_hash: Option<String>,
    #[schemars(range(min = 0))]
    pub after_seq: i64,
    #[schemars(range(min = 0, max = 5000))]
    pub limit: usize,
    #[schemars(range(min = 0, max = 10))]
    pub max_suggestions: usize,
    #[schemars(range(min = 0, max = 6))]
    pub max_tips: usize,
    #[schemars(range(min = 0, max = 100))]
    pub min_confidence: u8,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct FrictionDiagnosisReport {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    pub turns_analyzed: usize,
    pub events_analyzed: usize,
    pub tape_nodes_analyzed: usize,
    pub skills_used_count: usize,
    pub friction_score: u8,
    pub signals: Vec<FrictionSignal>,
    pub suggestions: Vec<LearningSuggestion>,
    pub tips: Vec<ContextualTip>,
    pub summary: String,
}

#[derive(Debug, Clone)]
struct ObservedStepEvent {
    agent_id: String,
    turn: u64,
    kind: String,
    payload: Value,
    duration_ms: u64,
}

#[derive(Debug, Clone)]
struct EffectiveBounds {
    max_suggestions: usize,
    max_tips: usize,
    min_confidence: u8,
}

impl EffectiveBounds {
    fn from_input(input: &FrictionDiagnosisInput) -> Self {
        let max_suggestions = if input.max_suggestions == 0 {
            DEFAULT_MAX_SUGGESTIONS
        } else {
            input.max_suggestions.clamp(1, MAX_SUGGESTIONS_CAP)
        };
        let max_tips =
            if input.max_tips == 0 { DEFAULT_MAX_TIPS } else { input.max_tips.clamp(1, MAX_TIPS_CAP) };
        let min_confidence = if input.min_confidence == 0 {
            DEFAULT_MIN_CONFIDENCE
        } else {
            input.min_confidence.clamp(1, 100)
        };
        Self { max_suggestions, max_tips, min_confidence }
    }
}

fn clean_snippet(raw: &str) -> Option<String> {
    let redacted = redact_secrets(raw);
    let compact = redacted.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = non_empty(&compact)?;
    let (short, trunc) = truncate_utf8_bytes(trimmed, MAX_SNIPPET_BYTES);
    Some(if trunc { format!("{short}...") } else { short })
}

fn push_sample(samples: &mut Vec<String>, raw: &str) {
    if samples.len() >= MAX_SAMPLES_PER_SIGNAL {
        return;
    }
    if let Some(s) = clean_snippet(raw) {
        if !samples.contains(&s) {
            samples.push(s);
        }
    }
}

fn normalize_tokens(text: &str) -> BTreeSet<String> {
    redact_secrets(text)
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| w.len() >= 2)
        .map(str::to_string)
        .collect()
}

fn jaccard(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f32 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count() as f32;
    let union = a.union(b).count() as f32;
    if union == 0.0 { 0.0 } else { inter / union }
}

fn has_correction_marker(lower: &str) -> bool {
    CORRECTION_MARKERS.iter().any(|m| {
        if let Some(rest) = lower.strip_prefix(m.trim_end()) {
            rest.is_empty() || rest.starts_with(|c: char| !c.is_ascii_alphanumeric())
        } else {
            lower.contains(m)
        }
    })
}

fn extract_tape_events(tape: &TapeLog) -> Result<(Vec<ObservedStepEvent>, usize, usize), String> {
    let nodes = extract_branch(tape, None)?;
    let count = nodes.len();
    let tape_agent = tape
        .header
        .session_id
        .as_deref()
        .and_then(non_empty)
        .unwrap_or("tape")
        .to_string();
    let mut events = Vec::new();
    let mut tape_skills = BTreeSet::new();
    let mut seen_turn_starts = BTreeSet::new();
    let mut current_turn = 0u64;
    for node in nodes {
        let r = node.record;
        match r.kind.as_str() {
            "event" => {
                let ev_kind = r.output["kind"].as_str().unwrap_or("");
                let mid_turn = r.input["mid_turn"].as_bool().unwrap_or(false);
                if mid_turn {
                    let force_sd =
                        ev_kind == "shutdown" && r.output["payload"]["force"].as_bool() == Some(true);
                    if (ev_kind == "interrupt" || force_sd) && current_turn > 0 {
                        events.push(ObservedStepEvent {
                            agent_id: tape_agent.clone(),
                            turn: current_turn,
                            kind: "turn.preempted".into(),
                            payload: serde_json::json!({ "status": "preempted" }),
                            duration_ms: r.duration_ms,
                        });
                    }
                    continue;
                }
                if matches!(ev_kind, "shutdown" | "interrupt") {
                    continue;
                }
                if let Some(text) = r.output["payload"]["text"].as_str().and_then(non_empty) {
                    current_turn = current_turn.saturating_add(1);
                    if seen_turn_starts.insert(current_turn) {
                        events.push(ObservedStepEvent {
                            agent_id: tape_agent.clone(),
                            turn: current_turn,
                            kind: "turn.start".into(),
                            payload: serde_json::json!({
                                "turn": current_turn,
                                "user_input": text,
                                "source": r.output["payload"]["source"],
                            }),
                            duration_ms: r.duration_ms,
                        });
                    }
                }
            }
            "callback" => {
                let ev_kind = r.input["kind"].as_str().unwrap_or("");
                let turn = r.input["turn"].as_u64().unwrap_or(current_turn);
                current_turn = current_turn.max(turn);
                if ev_kind == "turn.start" && turn > 0 && seen_turn_starts.insert(turn) {
                    events.push(ObservedStepEvent {
                        agent_id: tape_agent.clone(),
                        turn,
                        kind: "turn.start".into(),
                        payload: r.input["payload"].clone(),
                        duration_ms: r.duration_ms,
                    });
                }
            }
            "model" => {
                let turn = current_turn.max(1);
                current_turn = turn;
                if let Some(err) = r.output.get("Err").and_then(Value::as_str) {
                    events.push(ObservedStepEvent {
                        agent_id: tape_agent.clone(),
                        turn,
                        kind: "model.error".into(),
                        payload: serde_json::json!({ "error": err, "ms": r.duration_ms }),
                        duration_ms: r.duration_ms,
                    });
                } else {
                    events.push(ObservedStepEvent {
                        agent_id: tape_agent.clone(),
                        turn,
                        kind: "step.done".into(),
                        payload: serde_json::json!({ "ms": r.duration_ms }),
                        duration_ms: r.duration_ms,
                    });
                }
            }
            "tool" => {
                let name = r.input["name"].as_str().unwrap_or("tool");
                let args = r.input["args"].clone();
                let err = r.output.get("output").and_then(|o| o.get("Err")).and_then(Value::as_str);
                let ok_text = r.output.get("output").and_then(|o| o.get("Ok")).and_then(Value::as_str);
                let ok = err.is_none();
                let out_str = err.or(ok_text).unwrap_or("");
                let turn = current_turn.max(1);
                events.push(ObservedStepEvent {
                    agent_id: tape_agent.clone(),
                    turn,
                    kind: "tool.call".into(),
                    payload: serde_json::json!({ "name": name, "args": args }),
                    duration_ms: 0,
                });
                events.push(ObservedStepEvent {
                    agent_id: tape_agent.clone(),
                    turn,
                    kind: "tool.done".into(),
                    payload: serde_json::json!({
                        "name": name,
                        "ok": ok,
                        "ms": r.duration_ms,
                        "output": out_str,
                    }),
                    duration_ms: r.duration_ms,
                });
            }
            "turn.done" => {
                let turn = r.input["turn"].as_u64().unwrap_or(current_turn);
                current_turn = current_turn.max(turn);
                if let Some(sk) = r.plugin_state.get("skills") {
                    for it in extract_skills_usage_from_state(sk).items {
                        tape_skills.insert(it.skill_name);
                    }
                }
                let status = r.input["status"].as_str().unwrap_or("completed");
                let kind = if status == "preempted" { "turn.preempted" } else { "turn.done" };
                events.push(ObservedStepEvent {
                    agent_id: tape_agent.clone(),
                    turn,
                    kind: kind.into(),
                    payload: serde_json::json!({
                        "turn": turn,
                        "steps": r.input["steps"],
                        "status": status,
                    }),
                    duration_ms: r.duration_ms,
                });
            }
            _ => {}
        }
    }
    Ok((events, count, tape_skills.len()))
}

fn collect_events(
    entries: &[TraceEntry],
    tape: Option<&TapeLog>,
) -> Result<(Vec<ObservedStepEvent>, usize, usize), String> {
    if !entries.is_empty() {
        let mut out = Vec::with_capacity(entries.len());
        let mut tape_skills = 0usize;
        for e in entries {
            let ms = e.payload["ms"].as_u64().unwrap_or(0);
            if e.kind == "skills.usage" {
                tape_skills = tape_skills
                    .max(e.payload["injected_count"].as_u64().unwrap_or(0) as usize);
            }
            out.push(ObservedStepEvent {
                agent_id: e.agent_id.clone(),
                turn: e.turn,
                kind: e.kind.clone(),
                payload: e.payload.clone(),
                duration_ms: ms,
            });
        }
        return Ok((out, 0, tape_skills));
    }
    match tape {
        Some(t) => extract_tape_events(t),
        None => Ok((Vec::new(), 0, 0)),
    }
}

#[derive(Default)]
struct ToolErrorAcc {
    turns: Vec<u64>,
    samples: Vec<String>,
    count: usize,
}

#[derive(Default)]
struct SignalAcc {
    turns: BTreeSet<(String, u64)>,
    user_turns: BTreeMap<String, Vec<(u64, String, BTreeSet<String>)>>,
    tool_errors: BTreeMap<(String, String), ToolErrorAcc>,
    call_hist: BTreeMap<(String, String, String), (Vec<u64>, usize)>,
    preempted_turns: BTreeMap<String, Vec<u64>>,
    model_error_turns: BTreeMap<String, (Vec<u64>, Vec<String>)>,
    steps_per_turn: BTreeMap<(String, u64), usize>,
    slow_turns: BTreeSet<(String, u64)>,
}

impl SignalAcc {
    fn fold_event(&mut self, ev: &ObservedStepEvent) {
        if ev.turn > 0 {
            self.turns.insert((ev.agent_id.clone(), ev.turn));
        }
        match ev.kind.as_str() {
            "turn.start" => {
                if let Some(inp) = ev.payload["user_input"].as_str().and_then(non_empty) {
                    self.user_turns.entry(ev.agent_id.clone()).or_default().push((
                        ev.turn,
                        inp.to_string(),
                        normalize_tokens(inp),
                    ));
                }
            }
            "tool.call" => {
                if let Some(name) = ev.payload["name"].as_str().and_then(non_empty) {
                    let args = redact_secrets(&ev.payload["args"].to_string());
                    let key = (ev.agent_id.clone(), name.to_string(), truncate_utf8_bytes(&args, 120).0);
                    let entry = self.call_hist.entry(key).or_default();
                    entry.0.push(ev.turn);
                    entry.1 += 1;
                }
            }
            "tool.done" if !ev.payload["ok"].as_bool().unwrap_or(true) => {
                let name = ev.payload["name"].as_str().and_then(non_empty).unwrap_or("tool");
                let out = ev.payload["output"]
                    .as_str()
                    .or_else(|| ev.payload["error"].as_str())
                    .unwrap_or("tool error");
                let e = self.tool_errors.entry((ev.agent_id.clone(), name.to_string())).or_default();
                e.turns.push(ev.turn);
                e.count += 1;
                push_sample(&mut e.samples, out);
            }
            "model.error" => {
                let e = self.model_error_turns.entry(ev.agent_id.clone()).or_default();
                e.0.push(ev.turn);
                if let Some(err) = ev.payload["error"].as_str() {
                    push_sample(&mut e.1, err);
                }
            }
            "step.done" => {
                *self.steps_per_turn.entry((ev.agent_id.clone(), ev.turn)).or_default() += 1;
                if let Some(err) = ev.payload["error"].as_str() {
                    let e = self.model_error_turns.entry(ev.agent_id.clone()).or_default();
                    e.0.push(ev.turn);
                    push_sample(&mut e.1, err);
                }
                if ev.duration_ms >= 15_000 {
                    self.slow_turns.insert((ev.agent_id.clone(), ev.turn));
                }
            }
            "turn.preempted" => {
                self.preempted_turns.entry(ev.agent_id.clone()).or_default().push(ev.turn);
            }
            "turn.done" => {
                let st = ev.payload["status"].as_str().unwrap_or("");
                if matches!(st, "preempted" | "denied") {
                    self.preempted_turns.entry(ev.agent_id.clone()).or_default().push(ev.turn);
                } else if st == "error" {
                    self.model_error_turns.entry(ev.agent_id.clone()).or_default().0.push(ev.turn);
                }
                if let Some(s) = ev.payload["steps"].as_u64() {
                    let e = self.steps_per_turn.entry((ev.agent_id.clone(), ev.turn)).or_default();
                    *e = (*e).max(s as usize);
                }
            }
            _ => {}
        }
    }

    fn push_correction_signals(&self, signals: &mut Vec<FrictionSignal>) {
        for (agent, prompts) in &self.user_turns {
            let mut corr_turns = BTreeSet::new();
            let mut corr_samples = Vec::new();
            for (i, (turn, raw, toks)) in prompts.iter().enumerate() {
                let marked = has_correction_marker(&raw.to_ascii_lowercase());
                let repeat_prev = i > 0
                    && turn.saturating_sub(prompts[i - 1].0) <= 2
                    && toks.len() >= 3
                    && jaccard(toks, &prompts[i - 1].2) >= 0.65;
                if marked || repeat_prev {
                    corr_turns.insert(*turn);
                    push_sample(&mut corr_samples, raw);
                }
            }
            if corr_turns.len() >= 2 {
                let n = corr_turns.len();
                signals.push(FrictionSignal {
                    kind: SignalKind::RepeatedUserCorrection,
                    occurrences: n,
                    confidence: (65 + (n * 8).min(30)) as u8,
                    summary: format!(
                        "Detected {n} turn(s) with user corrections or repeated steering prompts ({agent})."
                    ),
                    turns: corr_turns.into_iter().collect(),
                    tool_or_target: Some(agent.clone()),
                    samples: corr_samples,
                });
            }
        }
    }

    fn push_tool_and_retry_signals(&self, signals: &mut Vec<FrictionSignal>) {
        for ((agent, tool), acc) in &self.tool_errors {
            if acc.count >= 2 {
                let unique_turns: Vec<u64> =
                    acc.turns.iter().copied().collect::<BTreeSet<_>>().into_iter().collect();
                signals.push(FrictionSignal {
                    kind: SignalKind::ToolErrorLoop,
                    occurrences: acc.count,
                    confidence: (65 + (acc.count * 7).min(30)) as u8,
                    summary: format!(
                        "Tool `{tool}` failed {} time(s) across {} turn(s) ({agent}).",
                        acc.count,
                        unique_turns.len()
                    ),
                    turns: unique_turns,
                    tool_or_target: Some(tool.clone()),
                    samples: acc.samples.clone(),
                });
            }
        }
        for ((agent, tool, args), (call_turns, count)) in &self.call_hist {
            let has_err = self.tool_errors.contains_key(&(agent.clone(), tool.clone()));
            if *count >= 3 || (*count >= 2 && has_err) {
                let unique_turns: Vec<u64> =
                    call_turns.iter().copied().collect::<BTreeSet<_>>().into_iter().collect();
                let mut samples = Vec::new();
                push_sample(&mut samples, &format!("{tool} {args}"));
                signals.push(FrictionSignal {
                    kind: SignalKind::RetryLoop,
                    occurrences: *count,
                    confidence: (60 + (count * 7).min(35)) as u8,
                    summary: format!("Repeated identical `{tool}` call {count} time(s) ({agent})."),
                    turns: unique_turns,
                    tool_or_target: Some(tool.clone()),
                    samples,
                });
            }
        }
    }

    fn push_execution_churn_signals(&self, signals: &mut Vec<FrictionSignal>) {
        for (agent, pturns) in &self.preempted_turns {
            if pturns.len() >= 2 {
                let unique: Vec<u64> =
                    pturns.iter().copied().collect::<BTreeSet<_>>().into_iter().collect();
                signals.push(FrictionSignal {
                    kind: SignalKind::TurnPreemptionChurn,
                    occurrences: pturns.len(),
                    confidence: (68 + (pturns.len() * 8).min(27)) as u8,
                    summary: format!(
                        "{} turn(s) were preempted or denied mid-execution ({agent}).",
                        pturns.len()
                    ),
                    turns: unique,
                    tool_or_target: Some(agent.clone()),
                    samples: Vec::new(),
                });
            }
        }
        for (agent, (mturns, msamples)) in &self.model_error_turns {
            if mturns.len() >= 2 {
                let unique: Vec<u64> =
                    mturns.iter().copied().collect::<BTreeSet<_>>().into_iter().collect();
                signals.push(FrictionSignal {
                    kind: SignalKind::ModelErrorBurst,
                    occurrences: mturns.len(),
                    confidence: (70 + (mturns.len() * 7).min(25)) as u8,
                    summary: format!(
                        "Recorded {} model/turn error(s) across {} turn(s) ({agent}).",
                        mturns.len(),
                        unique.len()
                    ),
                    turns: unique,
                    tool_or_target: Some(agent.clone()),
                    samples: msamples.clone(),
                });
            }
        }
        let mut churn_by_agent: BTreeMap<String, Vec<u64>> = BTreeMap::new();
        for ((agent, turn), &steps) in &self.steps_per_turn {
            if steps >= 8 || (steps >= 6 && self.slow_turns.contains(&(agent.clone(), *turn))) {
                churn_by_agent.entry(agent.clone()).or_default().push(*turn);
            }
        }
        for (agent, churn_turns) in churn_by_agent {
            if self.tool_errors.keys().any(|(a, _)| a == &agent) || churn_turns.len() >= 2 {
                signals.push(FrictionSignal {
                    kind: SignalKind::HighLatencyStepChurn,
                    occurrences: churn_turns.len(),
                    confidence: (60 + (churn_turns.len() * 10).min(30)) as u8,
                    summary: format!(
                        "{} turn(s) required excessive step churn (>=6-8 steps) ({agent}).",
                        churn_turns.len()
                    ),
                    turns: churn_turns,
                    tool_or_target: Some(agent),
                    samples: Vec::new(),
                });
            }
        }
    }
}

fn detect_signals(
    events: &[ObservedStepEvent],
    skills_used_count: usize,
) -> (Vec<FrictionSignal>, usize) {
    let mut acc = SignalAcc::default();
    for ev in events {
        acc.fold_event(ev);
    }
    let mut signals = Vec::new();
    acc.push_correction_signals(&mut signals);
    acc.push_tool_and_retry_signals(&mut signals);
    acc.push_execution_churn_signals(&mut signals);
    let has_active_friction = signals.iter().any(|s| {
        matches!(
            s.kind,
            SignalKind::ToolErrorLoop | SignalKind::RetryLoop | SignalKind::RepeatedUserCorrection
        )
    });
    if skills_used_count == 0 && has_active_friction {
        let sample_turns: BTreeSet<u64> = acc.turns.iter().map(|(_, t)| *t).collect();
        signals.push(FrictionSignal {
            kind: SignalKind::UnusedSkillDiscoveryGap,
            occurrences: 1,
            confidence: 62,
            summary:
                "Active tool/steering friction occurred with 0 matching Skills loaded or triggered."
                    .into(),
            turns: sample_turns.into_iter().take(5).collect(),
            tool_or_target: None,
            samples: Vec::new(),
        });
    }
    signals.sort_by(|a, b| b.confidence.cmp(&a.confidence).then_with(|| b.occurrences.cmp(&a.occurrences)));
    (signals, acc.turns.len())
}

fn synthesize_suggestions_and_tips(
    signals: &[FrictionSignal],
    bounds: &EffectiveBounds,
) -> (Vec<LearningSuggestion>, Vec<ContextualTip>) {
    let mut suggestions = Vec::new();
    let mut tips = Vec::new();
    let mut seen_titles = BTreeSet::new();
    let mut seen_tip_cats = BTreeSet::new();

    for sig in signals {
        let kind = sig.kind;
        if sig.confidence < bounds.min_confidence {
            continue;
        }
        match kind {
            SignalKind::ToolErrorLoop => {
                let target = sig.tool_or_target.as_deref().unwrap_or("tool");
                let title = format!("Codify `{target}` preflight & recovery into a Skill");
                if seen_titles.insert(title.clone()) {
                    suggestions.push(LearningSuggestion {
                        kind: SuggestionKind::Skill,
                        title,
                        rationale: format!("{target} failed {} time(s); encoding prechecks prevents repeated loop failures.", sig.occurrences),
                        action_hint: format!("Create or attach a reusable Skill documenting `{target}` preconditions and fast failure checks."),
                        confidence: sig.confidence,
                        signal_kinds: vec![SignalKind::ToolErrorLoop],
                    });
                }
                if seen_tip_cats.insert(TipCategory::OopPlugin) {
                    tips.push(ContextualTip {
                        category: TipCategory::OopPlugin,
                        title: "Prefer typed OOP plugin tools over fragile shell parsing".into(),
                        body: format!("Repeated `{target}` failures can often be eliminated by wrapping structured operations in an OOP plugin RPC/tool with explicit schema validation."),
                        trigger_signal: SignalKind::ToolErrorLoop,
                    });
                }
            }
            SignalKind::RepeatedUserCorrection => {
                let title = "Crystallize repeated user steering into a recorded Decision";
                if seen_titles.insert(title.to_string()) {
                    suggestions.push(LearningSuggestion {
                        kind: SuggestionKind::Decision,
                        title: title.to_string(),
                        rationale: format!("Detected {} correction/steering turns; persisting the constraint prevents future drift.", sig.occurrences),
                        action_hint: "Record an explicit architectural/workflow decision or AGENTS.md rule capturing the user's preferred behavior.".into(),
                        confidence: sig.confidence,
                        signal_kinds: vec![SignalKind::RepeatedUserCorrection],
                    });
                }
                if seen_tip_cats.insert(TipCategory::RecordedDecision) {
                    tips.push(ContextualTip {
                        category: TipCategory::RecordedDecision,
                        title: "Pin recurring preferences as durable Decisions".into(),
                        body: "When you correct an agent more than once on the same convention, record a shared Decision so future sessions inherit it automatically.".into(),
                        trigger_signal: SignalKind::RepeatedUserCorrection,
                    });
                }
            }
            SignalKind::RetryLoop | SignalKind::HighLatencyStepChurn => {
                let title = "Simplify multi-step retry loop into a single verified command";
                if seen_titles.insert(title.to_string()) {
                    suggestions.push(LearningSuggestion {
                        kind: SuggestionKind::Simplification,
                        title: title.to_string(),
                        rationale: sig.summary.clone(),
                        action_hint: "Consolidate repeated probe/retry steps into a single idempotent verifier or structured tool call.".into(),
                        confidence: sig.confidence,
                        signal_kinds: vec![kind],
                    });
                }
                if seen_tip_cats.insert(TipCategory::TapeWorkflow) {
                    tips.push(ContextualTip {
                        category: TipCategory::TapeWorkflow,
                        title: "Fork & replay from a clean Tape node instead of retrying in-place".into(),
                        body: "Use `impromptu` Tape branching (`--fork <node-id>`) and deterministic `replay` to isolate regressions without polluting live context.".into(),
                        trigger_signal: kind,
                    });
                }
            }
            SignalKind::TurnPreemptionChurn | SignalKind::ModelErrorBurst => {
                let title = "Stabilize failing/preempted turns with checkpointed branching";
                if seen_titles.insert(title.to_string()) {
                    suggestions.push(LearningSuggestion {
                        kind: SuggestionKind::Decision,
                        title: title.to_string(),
                        rationale: sig.summary.clone(),
                        action_hint: "Inspect `traces.db` / Tape branch state before resuming and add an early-exit guard for transient model/tool errors.".into(),
                        confidence: sig.confidence,
                        signal_kinds: vec![kind],
                    });
                }
                if seen_tip_cats.insert(TipCategory::TapeWorkflow) {
                    tips.push(ContextualTip {
                        category: TipCategory::TapeWorkflow,
                        title: "Inspect `traces.db` errors and fork from the last healthy turn".into(),
                        body: "Preempted or errored turns remain preserved in `Tape` (`id`/`parent_id`); fork from the prior turn node to resume cleanly.".into(),
                        trigger_signal: kind,
                    });
                }
            }
            SignalKind::UnusedSkillDiscoveryGap => {
                let title = "Attach or refine Skill triggers for recurring tasks";
                if seen_titles.insert(title.to_string()) {
                    suggestions.push(LearningSuggestion {
                        kind: SuggestionKind::Skill,
                        title: title.to_string(),
                        rationale: sig.summary.clone(),
                        action_hint: "Register a workspace `SKILL.md` with explicit keyword/workflow triggers so agents load proven steps on turn 1.".into(),
                        confidence: sig.confidence,
                        signal_kinds: vec![SignalKind::UnusedSkillDiscoveryGap],
                    });
                }
                if seen_tip_cats.insert(TipCategory::SkillIdiom) {
                    tips.push(ContextualTip {
                        category: TipCategory::SkillIdiom,
                        title: "Discover & reuse workflow Skills".into(),
                        body: "Skills encode repeatable commands and verification checklists so agents avoid trial-and-error loops across sessions.".into(),
                        trigger_signal: SignalKind::UnusedSkillDiscoveryGap,
                    });
                }
            }
        }
    }

    suggestions.sort_by_key(|a| std::cmp::Reverse(a.confidence));
    suggestions.truncate(bounds.max_suggestions);
    tips.truncate(bounds.max_tips);
    (suggestions, tips)
}

pub fn diagnose_events(
    entries: &[TraceEntry],
    skill_summary: &[SkillUsageSummary],
    tape: Option<&TapeLog>,
    input: &FrictionDiagnosisInput,
) -> Result<FrictionDiagnosisReport, String> {
    let bounds = EffectiveBounds::from_input(input);
    let (events, tape_nodes_analyzed, tape_skills) = collect_events(entries, tape)?;
    let events_analyzed = events.len();
    let skills_used_count = skill_summary.len().max(tape_skills);
    let (signals, turns_analyzed) = detect_signals(&events, skills_used_count);
    let (suggestions, tips) = synthesize_suggestions_and_tips(&signals, &bounds);

    let raw_score: usize = signals
        .iter()
        .map(|s| (usize::from(s.confidence) * s.occurrences.min(4)) / 6)
        .sum();
    let friction_score = if signals.is_empty() { 0 } else { raw_score.clamp(10, 100) as u8 };

    let summary = if signals.is_empty() {
        format!(
            "No significant friction detected across {turns_analyzed} turn(s) and {events_analyzed} event(s)."
        )
    } else {
        format!(
            "Friction score {friction_score}/100: {} signal(s), {} suggestion(s), {} tip(s) across {turns_analyzed} turn(s).",
            signals.len(),
            suggestions.len(),
            tips.len()
        )
    };

    Ok(FrictionDiagnosisReport {
        agent_id: input.agent_id.as_deref().and_then(non_empty).map(str::to_string),
        turns_analyzed,
        events_analyzed,
        tape_nodes_analyzed,
        skills_used_count,
        friction_score,
        signals,
        suggestions,
        tips,
        summary,
    })
}

fn filter_entries_for_store(entries: Vec<TraceEntry>, store_alias: &str) -> Vec<TraceEntry> {
    let mut turn_aliases: BTreeMap<(String, u64), String> = BTreeMap::new();
    for e in &entries {
        if e.turn == 0 {
            continue;
        }
        if let Some(sa) = e.payload.get("store_alias").and_then(Value::as_str).and_then(non_empty) {
            turn_aliases.insert((e.agent_id.clone(), e.turn), sa.to_string());
        }
    }
    entries
        .into_iter()
        .filter(|e| {
            let own = e.payload.get("store_alias").and_then(Value::as_str).and_then(non_empty);
            if let Some(sa) = own {
                return sa == store_alias;
            }
            if e.turn > 0 {
                if let Some(sa) = turn_aliases.get(&(e.agent_id.clone(), e.turn)) {
                    return sa == store_alias;
                }
            }
            false
        })
        .collect()
}

pub fn diagnose_friction_from_entries(
    entries: &[TraceEntry],
    skill_summary: &[SkillUsageSummary],
    tape: Option<&TapeLog>,
    input: &FrictionDiagnosisInput,
) -> Result<FrictionDiagnosisReport, String> {
    let part = InsightsPartition::from_optional_fields(
        input.store_alias.as_deref(),
        input.trust_tier.as_deref(),
        input.acl_hash.as_deref(),
    )?;
    if let Some(ref p) = part {
        let filtered = filter_entries_for_store(entries.to_vec(), &p.store_alias);
        return diagnose_events(&filtered, skill_summary, tape, input);
    }
    diagnose_events(entries, skill_summary, tape, input)
}

pub fn diagnose_friction_with_source(
    source: Option<&dyn TraceSource>,
    tape: Option<&TapeLog>,
    input: &FrictionDiagnosisInput,
) -> Result<FrictionDiagnosisReport, String> {
    let part = InsightsPartition::from_optional_fields(
        input.store_alias.as_deref(),
        input.trust_tier.as_deref(),
        input.acl_hash.as_deref(),
    )?;
    let limit = if input.limit == 0 {
        DEFAULT_FRICTION_EVENT_LIMIT
    } else {
        input.limit.clamp(1, MAX_FRICTION_EVENT_LIMIT)
    };
    let agent = input.agent_id.as_deref().and_then(non_empty);
    let (entries, skill_summary) = match source {
        Some(d) => {
            let mut e = if input.after_seq > 0 {
                d.since_seq(input.after_seq, agent, limit)?
            } else {
                d.tail(agent, limit)?
            };
            if let Some(ref p) = part {
                e = filter_entries_for_store(e, &p.store_alias);
            }
            let (_, s) = d.skill_usage(agent, 100)?;
            (e, s)
        }
        None => (Vec::new(), Vec::new()),
    };
    diagnose_events(&entries, &skill_summary, tape, input)
}

pub fn diagnose_friction(input: &FrictionDiagnosisInput) -> Result<FrictionDiagnosisReport, String> {
    let part = InsightsPartition::from_optional_fields(
        input.store_alias.as_deref(),
        input.trust_tier.as_deref(),
        input.acl_hash.as_deref(),
    )?;
    let resolve_tape = |tp: &str| -> Result<std::path::PathBuf, String> {
        let p = Path::new(tp);
        let Some(ref pt) = part else {
            return Ok(p.to_path_buf());
        };
        if p.ends_with(pt.relative_tape_path()) {
            return Ok(p.to_path_buf());
        }
        let root = infer_partition_root(None, Some(p))
            .ok_or_else(|| "cannot resolve partition root for tape_path".to_string())?;
        pt.tape_path(&root)
    };
    let client = match input.store_path.as_deref().and_then(non_empty) {
        Some(sp) => {
            let p = Path::new(sp);
            let mut db_path =
                if !is_remote_store_target(sp) && p.file_name().is_some_and(|n| n == "traces.db") {
                    p.to_path_buf()
                } else {
                    traces_db_path_for_store(p)
                };
            if let Some(ref pt) = part {
                let rel_db = format!("partitions/{}/traces.db", pt.key());
                if !db_path.ends_with(&rel_db) {
                    let root = db_path
                        .parent()
                        .filter(|d| !d.as_os_str().is_empty())
                        .unwrap_or_else(|| Path::new("."));
                    db_path = pt.traces_db_path(root)?;
                }
            }
            TapeRpcTraceClient::for_traces_db(db_path.clone())
                .ok_or_else(|| format!("traces.db not found at {}", db_path.display()))?
        }
        None => {
            return match input.tape_path.as_deref().and_then(non_empty) {
                Some(tp) => {
                    let log = read_tape_log(&resolve_tape(tp)?)?;
                    diagnose_friction_with_source(None, Some(&log), input)
                }
                None => Err("either store_path or tape_path must be provided".into()),
            };
        }
    };
    let tape = input
        .tape_path
        .as_deref()
        .and_then(non_empty)
        .map(|tp| resolve_tape(tp).and_then(|p| read_tape_log(&p)))
        .transpose()?;
    diagnose_friction_with_source(Some(&client), tape.as_ref(), input)
}

pub fn format_friction_report(report: &FrictionDiagnosisReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "{}", report.summary);
    if !report.signals.is_empty() {
        let _ = writeln!(out, "Signals:");
        for s in &report.signals {
            let _ = writeln!(
                out,
                "  - [{:?}] conf={} count={} turns={:?}: {}",
                s.kind, s.confidence, s.occurrences, s.turns, s.summary
            );
            for sample in &s.samples {
                let _ = writeln!(out, "      sample: {sample}");
            }
        }
    }
    if !report.suggestions.is_empty() {
        let _ = writeln!(out, "Suggestions:");
        for sg in &report.suggestions {
            let _ = writeln!(
                out,
                "  - [{:?}] {} (conf={}): {} -> {}",
                sg.kind, sg.title, sg.confidence, sg.rationale, sg.action_hint
            );
        }
    }
    if !report.tips.is_empty() {
        let _ = writeln!(out, "Tips:");
        for t in &report.tips {
            let _ = writeln!(out, "  - [{:?}] {}: {}", t.category, t.title, t.body);
        }
    }
    out
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct DreamDistillInput {
    pub store_path: Option<String>,
    pub tape_path: Option<String>,
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_alias: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust_tier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acl_hash: Option<String>,
    #[schemars(range(min = 0))]
    pub after_seq: i64,
    #[schemars(range(min = 0, max = 5000))]
    pub limit: usize,
    #[schemars(range(min = 0, max = 100))]
    pub min_confidence: u8,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct DistilledTapeObservation {
    pub kind: String,
    pub session_id: String,
    pub fingerprint: String,
    pub title: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applies_when: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    pub confidence: u8,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct DreamDistillReport {
    pub sessions_scanned: usize,
    pub events_scanned: usize,
    pub next_seq: i64,
    pub observations: Vec<DistilledTapeObservation>,
}

fn signal_kind_slug(k: SignalKind) -> &'static str {
    match k {
        SignalKind::RepeatedUserCorrection => "user_correction",
        SignalKind::ToolErrorLoop => "tool_error_loop",
        SignalKind::RetryLoop => "retry_loop",
        SignalKind::TurnPreemptionChurn => "preemption_churn",
        SignalKind::ModelErrorBurst => "model_error_burst",
        SignalKind::UnusedSkillDiscoveryGap => "unused_skill_gap",
        SignalKind::HighLatencyStepChurn => "step_churn",
    }
}

fn norm_fp_token(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_sep = false;
    for ch in raw.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_sep = false;
        } else if !prev_sep && !out.is_empty() {
            out.push('_');
            prev_sep = true;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    out
}

fn observations_from_diagnosis(
    session_id: &str,
    report: &FrictionDiagnosisReport,
    min_confidence: u8,
) -> Vec<DistilledTapeObservation> {
    let mut out = Vec::new();
    let sess = norm_fp_token(session_id);
    if sess.is_empty() {
        return out;
    }
    for sig in &report.signals {
        if sig.confidence < min_confidence {
            continue;
        }
        let slug = signal_kind_slug(sig.kind);
        let target = sig
            .tool_or_target
            .as_deref()
            .map(norm_fp_token)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "general".to_string());
        let fp = format!("tape_{slug}_{target}");
        let matching_suggestion = report
            .suggestions
            .iter()
            .find(|sg| sg.signal_kinds.contains(&sig.kind));
        let raw_title = matching_suggestion
            .map(|sg| sg.title.as_str())
            .unwrap_or(&sig.summary);
        let title = clean_snippet(raw_title).unwrap_or_else(|| format!("Avoid {slug} on {target}"));
        let raw_summary = matching_suggestion
            .map(|sg| format!("{} — {}", sig.summary, sg.action_hint))
            .unwrap_or_else(|| sig.summary.clone());
        let summary = clean_snippet(&raw_summary).unwrap_or_else(|| title.clone());
        let mut tags = vec!["tape-friction".to_string(), format!("signal:{slug}")];
        if target != "general" {
            tags.push(target.clone());
        }
        out.push(DistilledTapeObservation {
            kind: "tape_friction".to_string(),
            session_id: sess.clone(),
            fingerprint: fp,
            title,
            summary,
            applies_when: (target != "general").then_some(target),
            tags,
            confidence: sig.confidence,
        });
    }
    out
}

/// Distills friction/learning observations from a standalone [`TapeLog`] for one session.
pub fn distill_tape_log_observations(
    tape: &TapeLog,
    session_id: &str,
    min_confidence: u8,
) -> Result<Vec<DistilledTapeObservation>, String> {
    let min_conf = if min_confidence == 0 { DEFAULT_MIN_CONFIDENCE } else { min_confidence.clamp(1, 100) };
    let diag_in = FrictionDiagnosisInput {
        agent_id: Some(session_id.to_string()),
        min_confidence: min_conf,
        ..Default::default()
    };
    let report = diagnose_events(&[], &[], Some(tape), &diag_in)?;
    Ok(observations_from_diagnosis(session_id, &report, min_conf))
}

/// Distills per-session `TapeFriction` observations from a pre-fetched `(entries,
/// skills_by_agent)` snapshot (used by [`TapeRpcTraceClient::fetch_dream_snapshot`] to batch all
/// per-agent skill lookups into one `impromptu-tape` RPC session) and/or a [`TapeLog`].
pub fn distill_dream_from_entries(
    snapshot: Option<crate::tape_io::DreamTraceSnapshot>,
    tape: Option<&TapeLog>,
    input: &DreamDistillInput,
) -> Result<DreamDistillReport, String> {
    let part = InsightsPartition::from_optional_fields(
        input.store_alias.as_deref(),
        input.trust_tier.as_deref(),
        input.acl_hash.as_deref(),
    )?;
    let min_conf = if input.min_confidence == 0 {
        DEFAULT_MIN_CONFIDENCE
    } else {
        input.min_confidence.clamp(1, 100)
    };
    let agent_filter = input.agent_id.as_deref().and_then(non_empty);

    let mut report = DreamDistillReport {
        next_seq: input.after_seq.max(0),
        ..Default::default()
    };

    if let Some((mut entries, skills_by_agent)) = snapshot {
        if let Some(max_seq) = entries.iter().map(|e| e.seq).max() {
            report.next_seq = report.next_seq.max(max_seq);
        }
        if let Some(ref p) = part {
            entries = filter_entries_for_store(entries, &p.store_alias);
        }
        report.events_scanned = entries.len();
        let mut by_agent: BTreeMap<String, Vec<TraceEntry>> = BTreeMap::new();
        for e in entries {
            by_agent.entry(e.agent_id.clone()).or_default().push(e);
        }
        report.sessions_scanned = by_agent.len();
        for (aid, agent_entries) in by_agent {
            let skills = skills_by_agent.get(&aid).map(Vec::as_slice).unwrap_or(&[]);
            let diag_in = FrictionDiagnosisInput {
                agent_id: Some(aid.clone()),
                min_confidence: min_conf,
                ..Default::default()
            };
            let diag = diagnose_events(&agent_entries, skills, None, &diag_in)?;
            report.observations.extend(observations_from_diagnosis(&aid, &diag, min_conf));
        }
    }

    if let Some(t) = tape {
        let sid = agent_filter
            .or_else(|| t.header.session_id.as_deref().and_then(non_empty))
            .unwrap_or("tape_session");
        report.sessions_scanned = report.sessions_scanned.saturating_add(1);
        report.observations.extend(distill_tape_log_observations(t, sid, min_conf)?);
    }

    if let Some(ref p) = part {
        let store_tag = format!("store:{}", p.store_alias);
        for obs in &mut report.observations {
            if !obs.tags.iter().any(|t| t == &store_tag) {
                obs.tags.push(store_tag.clone());
            }
        }
    }

    Ok(report)
}

/// Incrementally scans a [`TraceSource`] (`seq > after_seq`, bounded by `limit`) and/or a
/// [`TapeLog`] to distill per-session `TapeFriction` observations plus an idempotent `next_seq`.
pub fn distill_dream_observations(
    source: Option<&dyn TraceSource>,
    tape: Option<&TapeLog>,
    input: &DreamDistillInput,
) -> Result<DreamDistillReport, String> {
    let _ = InsightsPartition::from_optional_fields(
        input.store_alias.as_deref(),
        input.trust_tier.as_deref(),
        input.acl_hash.as_deref(),
    )?;
    let limit = if input.limit == 0 {
        DEFAULT_DREAM_DISTILL_LIMIT
    } else {
        input.limit.clamp(1, MAX_FRICTION_EVENT_LIMIT)
    };
    let agent_filter = input.agent_id.as_deref().and_then(non_empty);
    if let Some(d) = source {
        let snap = d.dream_snapshot(input.after_seq.max(0), agent_filter, limit)?;
        return distill_dream_from_entries(Some(snap), tape, input);
    }
    distill_dream_from_entries(None, tape, input)
}
