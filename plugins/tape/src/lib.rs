//! Execution trace [`Tape`] recorder, branch reconstruction, deterministic [`replay`], and
//! retention.

mod branch_ops;
pub mod branch_state;
pub mod friction;
pub mod lightbulb;
mod plugin_rpc;
pub mod rpc {
    //! Canonical `tape/*` RPC contract types and `MethodSpec` helpers.
    pub use crate::plugin_rpc::{
        tape_contract_methods, TapeBranchSummaryParams, TapeBranchSummaryResult,
        TapeLatestSeqParams, TapeLatestSeqResult, TapeLoadParams, TapeLoadResult,
        TapeRewindParams, TapeSinceSeqParams, TapeSinceSeqResult, TapeSkillUsageParams,
        TapeSkillUsageResult, METHOD_TAPE_LATEST_SEQ, METHOD_TAPE_LOAD, METHOD_TAPE_SINCE_SEQ,
        METHOD_TAPE_SKILL_USAGE,
    };
    pub use crate::skill_telemetry::{
        SkillPruneAuditInput, SkillPruneAuditReport, SkillTelemetryInput, SkillTelemetryReport,
        METHOD_TAPE_SKILL_PRUNE_AUDIT, METHOD_TAPE_SKILL_TELEMETRY,
    };
}
mod replay;
mod retention;
pub mod skill_telemetry;
pub mod stdio_plugin;
pub mod trace_db;

pub use branch_state::{
    branch_state_fn, branch_state_io, branch_state_put_fn, decode_branch_segment,
    encode_branch_segment, extract_branch_scoped_entries, fork_branch_state,
    resolve_tape_branch_meta, TapeBranchMeta, TapeBranchScope, DEFAULT_TAPE_BRANCH_ID,
    DEFAULT_TAPE_SESSION_ID, TAPE_STATE_KEY,
};

pub use friction::{
    diagnose_events, diagnose_friction, diagnose_friction_with_db, distill_dream_observations,
    distill_tape_log_observations, format_friction_report, ContextualTip,
    DistilledTapeObservation, DreamDistillInput, DreamDistillReport, FrictionDiagnosisInput,
    FrictionDiagnosisReport, FrictionSignal, LearningSuggestion, SignalKind, SuggestionKind,
    TipCategory, METHOD_TAPE_DIAGNOSE_FRICTION, METHOD_TAPE_DISTILL_DREAM,
};
pub use lightbulb::{
    idea_node_id, normalize_fingerprint, stable_idea_key, IdeaProposal, Lightbulb, LightbulbEval,
    LightbulbSignals, SignalBucket, EDGE_IDEA_DISMISSED_BY, EDGE_IDEA_PROMOTED_TO,
    EVENT_TRACE_IDEA_PROPOSED, EVENT_TURN_ERROR, IDEA_STATUS_DISMISSED, IDEA_STATUS_OPEN,
    IDEA_STATUS_PROMOTED, KIND_IDEA, LIGHTBULB_EVENTS, LIGHTBULB_NAME, LIGHTBULB_PRINCIPAL,
    STATE_LIGHTBULB_SIGNALS,
};

/// Idempotently registers `plugins/tape` lightbulb/friction graph schemas (`idea`, `decision`,
/// `promoted_to`, `dismissed_by`) onto `reg`.
pub fn register_tape_graph_schemas(
    reg: &mut impromptu_store::GraphSchemaRegistry,
) -> Result<(), String> {
    use impromptu_store::{ActorHandleKind, EdgeKind, EdgeSchema, NodeKind, NodeSchema};
    for kind in [KIND_IDEA, "decision"] {
        let schema = NodeSchema::new(NodeKind::new(kind)?);
        if reg.node_schema(kind).is_none_or(|cur| cur != &schema) {
            reg.register_node(schema)?;
        }
    }
    let edges = [
        EdgeSchema::new(
            EdgeKind::new(EDGE_IDEA_PROMOTED_TO)?,
            [
                NodeKind::new(KIND_IDEA)?,
                NodeKind::new("feedback_record")?,
                NodeKind::new("message")?,
            ],
            [NodeKind::new("decision")?, NodeKind::new("task")?],
        ),
        EdgeSchema::new(
            EdgeKind::new(EDGE_IDEA_DISMISSED_BY)?,
            [NodeKind::new(KIND_IDEA)?],
            std::iter::empty(),
        )
        .with_to_actors([ActorHandleKind::Human, ActorHandleKind::Agent]),
    ];
    for schema in edges {
        if reg.edge_schema(schema.kind.as_str()).is_none_or(|cur| cur != &schema) {
            reg.register_edge(schema)?;
        }
    }
    Ok(())
}

pub use branch_ops::{
    export_tape_path_to_script_json, export_tape_to_script_json, reconstruct_branch_from_path,
    resume_branch, resume_branch_with_summary, rewind_tape_turns, summarize_abandoned_branch,
    BranchResume, TapeRewindResult,
};
pub use replay::{replay, run_replay, CallbackRerun, ReplayReport};
pub use retention::{prune_tapes, prune_tapes_on_startup, PruneReport, TapeRetentionConfig};
pub use skill_telemetry::{
    build_skill_prune_audit, collect_skill_telemetry, collect_skill_telemetry_with_db,
    format_skill_prune_audit_report, format_skill_telemetry_report, run_skill_prune_audit,
    run_skill_prune_audit_at, MalformedSkillDoc, PruneAuditTrigger, SkillPruneAudit,
    SkillPruneAuditEval, SkillPruneAuditInput, SkillPruneAuditReport, SkillPruneAuditState,
    SkillPruneCandidate, SkillPruneReason, SkillReadStat, SkillReadStatus, SkillTelemetryInput,
    SkillTelemetryReport, DEFAULT_AUDIT_INTERVAL_SECS, DEFAULT_AUDIT_LOW_READ_THROUGH_PCT,
    DEFAULT_AUDIT_MAX_CANDIDATES, DEFAULT_AUDIT_MIN_HINTS_FOR_LOW_READ, DEFAULT_AUDIT_MIN_SESSIONS,
    EVENT_CRON_TICK, EVENT_TRACE_MODEL_GENERATION_CHANGED, EVENT_TRACE_SKILL_PRUNE_AUDIT,
    EVENT_TRACE_SKILL_PRUNE_AUDIT_REQUEST, EVENT_TRACE_SPARE_QUOTA_DISPATCH,
    METHOD_TAPE_SKILL_PRUNE_AUDIT, METHOD_TAPE_SKILL_TELEMETRY, SKILL_PRUNE_AUDIT_EVENTS,
    SKILL_PRUNE_AUDIT_NAME, SKILL_PRUNE_AUDIT_PRINCIPAL, SPARE_QUOTA_AUDIT_PRIORITY,
    SPARE_QUOTA_AUDIT_TAGS, STATE_SKILL_PRUNE_AUDIT,
};
pub use stdio_plugin::{
    build_tape_plugin, methods, tape_host_methods, tape_plugin_methods, TapeBranchSummaryParams,
    TapeBranchSummaryResult, TapeEnvConfig, TapeHelloConfig, TapePluginRuntime, TapeRewindParams,
    TapeSinceSeqResult, TapeSkillUsageResult, EVENT_APP_SHUTDOWN, EVENT_APP_START,
    EVENT_MODEL_CHUNK, EVENT_MODEL_THOUGHT, EVENT_STEP_DONE, EVENT_STEP_START, EVENT_TOOL_CALL,
    EVENT_TOOL_DONE, EVENT_TRACE_GLOB, EVENT_TRACE_PREFIX, EVENT_TURN_DONE, EVENT_TURN_START,
    METHOD_TAPE_BRANCH_SUMMARY, METHOD_TAPE_REWIND, PLUGIN_NAME, PLUGIN_VERSION, RPC_VERSION,
    TAPE_CONSUMED_EVENTS, TAPE_PLUGIN_TOML,
};
pub use trace_db::{
    format_skill_usage, traces_db_path_for_store, truncate_utf8_bytes, SkillUsageItem,
    SkillUsageRecord, SkillUsageSummary, TapeTrajectory, TraceDb, TraceEntry, TrajectoryRecorder,
    MAX_TRACE_PREVIEW_BYTES,
};

use chrono::Utc;
use impromptu_core::config::trace_id;
use impromptu_core::redact::redact_json;
use impromptu_core::{lock_or_recover, Context, Event, Func, Output};
use impromptu_turn::{
    JsonSchema,
    Message,
    overlay_state_keys,
    ContextTurnExt,
    InputTurnExt,
    TurnState as State,
};
use branch_ops::extract_branch;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use walkdir::WalkDir;

const SPILL_BYTES: usize = 2048;
const BLOB_KEY: &str = "$blob";
pub(crate) const ACTIVE_GRACE: Duration = Duration::from_secs(300);

fn is_zero_i32(v: &i32) -> bool {
    *v == 0
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subscription {
    pub name: String,
    pub on: Vec<String>,
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub priority: i32,
}

pub fn subscriptions(ctx: &Context) -> Vec<Subscription> {
    ctx.funcs
        .iter()
        .filter(|f| {
            !f.on.is_empty()
                && f.name != "tape"
                && f.name != "oop.tape"
                && !f.on.iter().all(|p| p.starts_with("trace."))
        })
        .map(|f| Subscription { name: f.name.clone(), on: f.on.clone(), priority: f.priority })
        .collect()
}

pub const FORK_SUMMARY_PREFIX: &str = "[fork branch summary]";

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TapeBranchSummary {
    pub attempt_summary: String,
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lessons: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abandoned_branch_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_node_id: Option<String>,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub turns_before_fork: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed_tools: Vec<String>,
}

impl TapeBranchSummary {
    pub fn has_content(&self) -> bool {
        !self.attempt_summary.trim().is_empty()
            || !self.lessons.is_empty()
            || !self.failed_tools.is_empty()
    }

    pub fn to_context_message(&self) -> Option<Message> {
        if !self.has_content() {
            return None;
        }
        let mut lines = vec![format!(
            "{FORK_SUMMARY_PREFIX} (outcome: {}, turns_before_fork: {})",
            self.outcome, self.turns_before_fork
        )];
        if !self.attempt_summary.trim().is_empty() {
            lines.push(format!("Attempt: {}", self.attempt_summary.trim()));
        }
        if !self.failed_tools.is_empty() {
            lines.push(format!("Failed tools: {}", self.failed_tools.join("; ")));
        }
        if !self.lessons.is_empty() {
            lines.push("Lessons:".to_string());
            for l in &self.lessons {
                lines.push(format!("- {l}"));
            }
        }
        Some(Message::user(lines.join("\n")))
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TapeHeader {
    pub init_state: Option<State>,
    pub base_tools: Vec<Value>,
    pub subscriptions: Vec<Subscription>,
    pub terminal_tool: Option<String>,
    pub trace_id: Option<String>,
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub parent_tape: Option<PathBuf>,
    pub parent_node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_summary: Option<TapeBranchSummary>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TapeRecord {
    pub seq: u64,
    pub ts_ms: u64,
    pub kind: String,
    pub input: Value,
    pub output: Value,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub plugin_state: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TapeNode {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    #[serde(flatten)]
    pub record: TapeRecord,
}

#[derive(Debug, Clone, Default)]
pub struct TapeLog {
    pub header: TapeHeader,
    pub nodes: Vec<TapeNode>,
}

#[derive(Debug, Clone)]
enum Target {
    Session(PathBuf, String),
    Create(PathBuf),
    Append(PathBuf),
}

#[derive(Debug, Clone)]
pub struct TapeTargetSpec {
    pub path: PathBuf,
    pub is_append: bool,
    pub parent_tape: Option<PathBuf>,
    pub parent_node_id: Option<String>,
    pub restore_on_turn_start: bool,
    pub branch_summary: Option<TapeBranchSummary>,
}

pub struct TapeRecorder {
    target: Option<TapeTargetSpec>,
    active: Option<(u64, TapeWriter, Instant, u64)>,
    branch_meta: Option<TapeBranchMeta>,
    subscriptions: Vec<Subscription>,
    trace_id_override: Option<String>,
    model_override: Option<String>,
    open_error: Option<String>,
}

impl TapeRecorder {
    pub fn new(
        target: TapeTargetSpec,
        subscriptions: Vec<Subscription>,
        trace_id_override: Option<String>,
        model_override: Option<String>,
    ) -> Self {
        Self {
            target: Some(target),
            active: None,
            branch_meta: None,
            subscriptions,
            trace_id_override,
            model_override,
            open_error: None,
        }
    }

    pub fn error(&self) -> Option<&str> {
        self.open_error.as_deref()
    }

    pub fn take_error(&mut self) -> Option<String> {
        self.open_error.take()
    }

    pub fn branch_meta(&self) -> Option<&TapeBranchMeta> {
        self.branch_meta.as_ref()
    }

    pub fn preview_branch_meta(&self) -> Option<TapeBranchMeta> {
        self.branch_meta
            .clone()
            .or_else(|| self.target.as_ref().map(|spec| resolve_tape_branch_meta(spec, None)))
    }

    pub fn on_app_start(
        &mut self,
        rid: u64,
        app_st: &State,
        base_tools: Vec<Value>,
        ctx_subs: Vec<Subscription>,
        ctx_trace_id: Option<String>,
        ctx_model: Option<String>,
    ) -> Option<TapeBranchMeta> {
        let spec = self.target.take()?;
        let meta = resolve_tape_branch_meta(&spec, None);
        let mut init_st = app_st.clone();
        if let Ok(mv) = serde_json::to_value(&meta) {
            init_st.plugin_state.insert(TAPE_STATE_KEY.to_string(), mv);
        }
        let subs = if !ctx_subs.is_empty() { ctx_subs } else { self.subscriptions.clone() };
        let hdr = TapeHeader {
            init_state: Some(init_st),
            base_tools,
            subscriptions: subs,
            trace_id: ctx_trace_id.or_else(|| self.trace_id_override.clone()),
            session_id: Some(meta.session_id.clone()),
            branch_id: Some(meta.branch_id.clone()),
            model: active_model(app_st, None)
                .or(ctx_model)
                .or_else(|| self.model_override.clone()),
            parent_tape: spec.parent_tape,
            parent_node_id: spec.parent_node_id,
            branch_summary: spec.branch_summary,
            ..Default::default()
        };
        let wr = if spec.is_append {
            TapeWriter::open(&spec.path, None, hdr.parent_node_id)
        } else {
            TapeWriter::open(&spec.path, Some(hdr), None)
        };
        match wr {
            Ok(w) => {
                self.active = Some((rid, w, Instant::now(), 0));
                self.branch_meta = Some(meta.clone());
                Some(meta)
            }
            Err(e) => {
                self.open_error.get_or_insert(e);
                None
            }
        }
    }

    pub fn on_app_shutdown(&mut self, rid: u64) {
        if let Some((active_rid, wr, _, _)) = self.active.as_mut() {
            if *active_rid == rid {
                if let Err(e) = wr.flush_sync() {
                    self.open_error.get_or_insert(e);
                }
                self.active = None;
            }
        }
    }

    pub fn flush(&mut self) -> Result<(), String> {
        if let Some((_, wr, _, _)) = self.active.as_mut() {
            wr.flush_sync()?;
        }
        Ok(())
    }

    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    pub fn active_head_id(&self) -> Option<&str> {
        self.active.as_ref().and_then(|(_, wr, _, _)| wr.last_id.as_deref())
    }

    pub fn set_branch_meta(&mut self, meta: Option<TapeBranchMeta>) {
        self.branch_meta = meta;
    }

    pub fn set_branch_head(&mut self, head_id: Option<String>) -> Result<(), String> {
        if let Some((_, wr, _, _)) = self.active.as_mut() {
            wr.file.flush().map_err(str_err)?;
            wr.set_branch_head(head_id);
        } else if let Some(spec) = self.target.as_mut() {
            spec.parent_node_id = head_id;
        }
        Ok(())
    }

    pub fn on_event(&mut self, raw_kind: &str, mut pl: Value, app_st: &State) {
        let kind = raw_kind.strip_prefix("trace.").unwrap_or(raw_kind).to_string();
        let (mut inp_v, mut out, ms) =
            (pl["input"].take(), pl["output"].take(), pl["ms"].as_u64().unwrap_or(0));
        if kind == "callback"
            && matches!(inp_v["name"].as_str(), Some("tape" | "oop.tape"))
        {
            return;
        }
        let model = active_model(app_st, Some(&pl));
        let mut sync_now = false;
        if kind == "turn.done" {
            if !should_record_turn_done(&pl) {
                return;
            }
            // Flush and sync completed and preempted turns immediately so post-tape hooks
            // (priority `i32::MAX`) observe a durable `turn.done` node in both in-proc and OOP modes.
            sync_now = matches!(pl["status"].as_str(), Some("completed" | "preempted"));
            inp_v = json!({"turn": pl["turn"], "steps": pl["steps"], "status": pl["status"]});
            out = json!({"reply": pl["reply"]});
        }
        let Some((_, wr, started, seq)) = self.active.as_mut() else {
            return;
        };
        *seq += 1;
        let ts_ms = started.elapsed().as_millis() as u64;
        if let Err(e) = wr.append(
            TapeRecord {
                seq: *seq,
                ts_ms,
                kind,
                input: inp_v,
                output: out,
                duration_ms: ms,
                model,
                plugin_state: BTreeMap::new(),
            },
            &app_st.plugin_state,
        ) {
            self.open_error.get_or_insert(e);
        } else if sync_now {
            if let Err(e) = wr.flush_sync() {
                self.open_error.get_or_insert(e);
            }
        }
    }
}

/// Returns `true` when a `turn.done` payload belongs on the persisted tape log (shared between
/// [`TapeRecorder`] and deterministic replay so preempted turns stay aligned).
pub(crate) fn should_record_turn_done(pl: &Value) -> bool {
    let st = pl["status"].as_str();
    matches!(st, Some("completed" | "error" | "preempted"))
        || (st == Some("denied") && pl["event"].is_object())
}

#[derive(Clone)]
pub struct Tape {
    target: Target,
    parent_tape: Option<PathBuf>,
    parent_node_id: Option<String>,
    branch_summary: Option<TapeBranchSummary>,
    open_error: Arc<Mutex<Option<String>>>,
}
pub type TapeRun = Tape;

impl Tape {
    fn of(target: Target) -> Self {
        Self {
            target,
            parent_tape: None,
            parent_node_id: None,
            branch_summary: None,
            open_error: Default::default(),
        }
    }
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self::of(Target::Create(path.into()))
    }
    pub fn session(root: impl Into<PathBuf>, sess: impl Into<String>) -> Self {
        Self::of(Target::Session(root.into(), sess.into()))
    }
    pub fn append(path: impl Into<PathBuf>) -> Self {
        Self::of(Target::Append(path.into()))
    }
    pub fn parent(mut self, tape: Option<PathBuf>, node: Option<String>) -> Self {
        (self.parent_tape, self.parent_node_id) = (tape, node);
        self
    }
    pub fn parent_node(mut self, node: Option<String>) -> Self {
        self.parent_node_id = node;
        self
    }
    pub fn branch_summary(mut self, summary: Option<TapeBranchSummary>) -> Self {
        self.branch_summary = summary;
        self
    }
    pub fn error_slot(&self) -> Arc<Mutex<Option<String>>> {
        self.open_error.clone()
    }

    pub fn into_spec(mut self, restore_on_turn_start: bool) -> Result<TapeTargetSpec, String> {
        let (path, is_append) = match &self.target {
            Target::Session(root, session) => {
                let day = Utc::now().format("%Y-%m-%d").to_string();
                let path = root.join("trajectories").join(day).join(format!("{session}.jsonl"));
                fs::create_dir_all(path.parent().unwrap()).map_err(str_err)?;
                File::create(&path).map_err(str_err)?;
                self.target = Target::Create(path.clone());
                (path, false)
            }
            Target::Create(p) => (p.clone(), false),
            Target::Append(p) => (p.clone(), true),
        };
        Ok(TapeTargetSpec {
            path,
            is_append,
            parent_tape: self.parent_tape,
            parent_node_id: self.parent_node_id,
            restore_on_turn_start,
            branch_summary: self.branch_summary,
        })
    }

    pub fn into_tape(mut self) -> Result<(PathBuf, Tape), String> {
        let path = match &self.target {
            Target::Session(root, session) => {
                let day = Utc::now().format("%Y-%m-%d").to_string();
                let path = root.join("trajectories").join(day).join(format!("{session}.jsonl"));
                fs::create_dir_all(path.parent().unwrap()).map_err(str_err)?;
                File::create(&path).map_err(str_err)?;
                self.target = Target::Create(path.clone());
                path
            }
            Target::Create(p) | Target::Append(p) => p.clone(),
        };
        Ok((path, self))
    }

    pub async fn run(self, ctx: &mut Context) -> Result<PathBuf, String> {
        let (path, tape) = self.into_tape()?;
        let err = tape.open_error.clone();
        tape.attach(ctx);
        let res = ctx.run().await;
        let msg = lock_or_recover(&err).take();
        msg.map_or(res.map(|_| path), Err)
    }

    pub async fn prompt(self, cx: &mut Context, text: String) -> Result<(String, PathBuf), String> {
        non_empty(&text).ok_or("prompt must not be empty")?;
        let done = Arc::new((Mutex::new(String::new()), tokio::sync::Notify::new()));
        let (d, d2) = (done.clone(), done.clone());
        cx.on("__imp_oneshot_prompt", ["turn.done"], move |inp, _| {
            let d = d.clone();
            async move {
                if let Some(ft) = inp.event.payload["final_text"].as_str() {
                    *lock_or_recover(&d.0) = ft.into();
                }
                (d.1.notify_one(), Ok(Output::default())).1
            }
        });
        cx.source(move |sink, stop| {
            let (text, d2) = (text.clone(), d2.clone());
            async move {
                sink.push(Event::new("external", json!({"source": "cli", "text": text})));
                if stop.run_until_cancelled(d2.1.notified()).await.is_some() {
                    tokio::task::yield_now().await;
                    sink.push(Event::new("shutdown", json!({"reason": "prompt_done"})));
                }
            }
        });
        let path = self.run(cx).await?;
        let reply = std::mem::take(&mut *lock_or_recover(&done.0));
        Ok((reply, path))
    }
}

fn active_model(app_st: &State, pl: Option<&Value>) -> Option<String> {
    pl.and_then(|v| v.get("model").or_else(|| v.pointer("/reply/model")))
        .and_then(Value::as_str)
        .and_then(non_empty)
        .or_else(|| {
            app_st
                .plugin_state
                .get("model_hint")
                .and_then(|v| v.get("model"))
                .and_then(Value::as_str)
                .and_then(non_empty)
        })
        .map(String::from)
}

impl impromptu_core::Plugin for Tape {
    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        self.clone().attach(ctx);
        Ok(())
    }
}

impl Tape {
    pub fn attach(self, ctx: &mut Context) {
        let err = self.open_error.clone();
        let rec_res = self.into_spec(false).map(|spec| TapeRecorder::new(spec, Vec::new(), None, None));
        if let Ok(ref rec) = rec_res {
            if let Some(meta) = rec.preview_branch_meta() {
                if let Ok(mv) = serde_json::to_value(&meta) {
                    use impromptu_turn::ContextTurnExt as _;
                    ctx.plugin_state_insert(TAPE_STATE_KEY, mv);
                }
            }
        }
        let slot = Arc::new(Mutex::new(rec_res));
        let f = Func::on(
            "tape",
            ["app.start", "turn.done", "app.shutdown", "trace.*"],
            move |inp, state| {
                let (err, slot) = (err.clone(), slot.clone());
                async move {
                    let app_st = overlay_state_keys(&inp.turn_state(), &state, []).await;
                    let mut guard = lock_or_recover(&slot);
                    let rec = match &mut *guard {
                        Ok(r) => r,
                        Err(e) => {
                            lock_or_recover(&err).get_or_insert_with(|| e.clone());
                            return Ok(Output::default());
                        }
                    };
                    let mut pl = inp.event.payload;
                    let mut out = Output::default();
                    match inp.event.kind.as_str() {
                        "app.start" => {
                            let rid = pl["runtime_id"].as_u64().unwrap_or(0);
                            let bt = serde_json::from_value(pl["base_tools"].take())
                                .unwrap_or_default();
                            let (subs, tid, mdl) = match inp.ctx.as_deref() {
                                Some(c) => (
                                    subscriptions(c),
                                    trace_id(&c.trusted()).map(String::from),
                                    c.trusted()
                                        .get("model")
                                        .and_then(Value::as_str)
                                        .and_then(non_empty)
                                        .map(String::from),
                                ),
                                None => (Vec::new(), None, None),
                            };
                            if let Some(meta) =
                                rec.on_app_start(rid, &app_st, bt, subs, tid, mdl)
                            {
                                use impromptu_turn::OutputTurnExt as _;
                                out = out.with_plugin_state(TAPE_STATE_KEY, &meta);
                            }
                        }
                        "app.shutdown" => {
                            let rid = pl["runtime_id"].as_u64().unwrap_or(0);
                            rec.on_app_shutdown(rid);
                        }
                        kind => {
                            let undeclared = if kind == "trace.callback" {
                                inp.ctx
                                    .as_deref()
                                    .map(|c| {
                                        impromptu_core::contracts::detect_undeclared_emits_in_callback(
                                            c, &pl,
                                        )
                                    })
                                    .unwrap_or_default()
                            } else {
                                Vec::new()
                            };
                            rec.on_event(kind, pl, &app_st);
                            for warn in undeclared {
                                out.emit.push(impromptu_core::Event::new(
                                    impromptu_core::contracts::TRACE_CONTRACT_UNDECLARED_EMIT,
                                    json!({
                                        "input": {
                                            "plugin": warn["plugin"],
                                            "func": warn["func"],
                                            "event": warn["event"],
                                            "trigger": warn["trigger"],
                                        },
                                        "output": warn,
                                        "ms": 0,
                                    }),
                                ));
                            }
                        }
                    }
                    if let Some(msg) = rec.take_error() {
                        lock_or_recover(&err).get_or_insert(msg);
                    }
                    Ok(out)
                }
            },
        );
        static NEXT_TAPE_HOOK_ID: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(1);
        let hook_id = NEXT_TAPE_HOOK_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // Match `stdio_plugin::TAPE_CALLBACK_PRIORITY` (`i32::MAX - 1`) so post-flush shutdown
        // sidecars (e.g. pause checkpoints at `i32::MAX`) always observe a synced tape on disk.
        let mut f = f.with_priority(i32::MAX - 1);
        f.meta["tape_hook_id"] = json!(hook_id);
        struct TapeForkIsolator(u64);
        impl impromptu_core::ForkHook for TapeForkIsolator {
            fn on_fork(&self, _parent: &Context, child: &mut Context) {
                child
                    .funcs
                    .retain(|cf| cf.meta.get("tape_hook_id").and_then(Value::as_u64) != Some(self.0));
            }
        }
        ctx.func(f);
        ctx.on_fork(Arc::new(TapeForkIsolator(hook_id)));
    }
}

pub(crate) fn str_err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

fn io_err(path: &Path) -> impl FnOnce(std::io::Error) -> String + '_ {
    move |err| format!("{}: {err}", path.display())
}

fn blobs_dir(path: &Path) -> PathBuf {
    let par = path.parent().unwrap_or(Path::new("."));
    par.parent()
        .filter(|gd| gd.ends_with("trajectories"))
        .and_then(Path::parent)
        .unwrap_or(par)
        .join("blobs")
}

pub(crate) fn non_empty(s: &str) -> Option<&str> {
    let t = s.trim();
    (!t.is_empty()).then_some(t)
}

pub(crate) fn sess_id(explicit: Option<&str>, path: &Path) -> String {
    let stem = || path.file_stem().and_then(OsStr::to_str).unwrap_or("tape");
    explicit.and_then(non_empty).unwrap_or_else(stem).into()
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PluginStateDelta {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    set: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    removed: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct MessagesPrefix {
    base: String,
    len: usize,
}

#[derive(Debug, Serialize, Deserialize)]
struct WireTapeNode {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parent_id: Option<String>,
    #[serde(flatten)]
    record: TapeRecord,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    plugin_state_delta: Option<PluginStateDelta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    input_messages_prefix: Option<MessagesPrefix>,
}

#[derive(Deserialize)]
struct TapeIndexHeader {
    #[serde(default)]
    session_id: Option<String>,
}

#[derive(Deserialize)]
struct TapeIndexLine {
    #[serde(default)]
    header: Option<TapeIndexHeader>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    seq: u64,
}

struct TapeIndex {
    session_id: Option<String>,
    known_ids: HashSet<String>,
    tail_id: Option<String>,
    max_seq: u64,
}

fn read_tape_index(path: &Path) -> Result<TapeIndex, String> {
    let mut idx =
        TapeIndex { session_id: None, known_ids: HashSet::new(), tail_id: None, max_seq: 0 };
    let mut reader = BufReader::new(File::open(path).map_err(io_err(path))?);
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).map_err(io_err(path))? == 0 {
            break;
        }
        if line.trim().is_empty() {
            continue;
        }
        let entry: TapeIndexLine = serde_json::from_str(&line).map_err(str_err)?;
        if let Some(hdr) = entry.header {
            idx.session_id = hdr.session_id;
        } else {
            idx.max_seq = idx.max_seq.max(entry.seq);
            if let Some(id) = entry.id.as_deref().and_then(non_empty) {
                idx.known_ids.insert(id.into());
                idx.tail_id = Some(id.into());
            }
        }
    }
    Ok(idx)
}

fn blob_ref(val: &Value) -> Option<&str> {
    let obj = val.as_object()?;
    (obj.len() == 1).then(|| obj.get(BLOB_KEY)?.as_str()).flatten()
}

struct EncodedInput {
    value: Value,
    messages_prefix: Option<MessagesPrefix>,
    raw_messages: Option<Vec<Value>>,
}

struct TapeWriter {
    blobs_dir: PathBuf,
    file: File,
    session_id: String,
    last_id: Option<String>,
    known_ids: HashSet<String>,
    next_seq: u64,
    dirty: bool,
    // Unredacted baselines for the active branch so unchanged keys/prefixes skip `redact_json`
    // and serialization. Reset on open (create/append/fork) and `set_branch_head` so every new
    // segment starts with a self-contained keyframe.
    last_plugin_state: Option<BTreeMap<String, Value>>,
    last_model_messages: Option<(String, Vec<Value>)>,
}

impl TapeWriter {
    fn open(p: &Path, header: Option<TapeHeader>, pid: Option<String>) -> Result<Self, String> {
        let blobs_dir = blobs_dir(p);
        fs::create_dir_all(&blobs_dir).map_err(io_err(&blobs_dir))?;
        let (file, session_id, last_id, known_ids, next_seq, dirty) = if let Some(mut hdr) = header {
            if let Some(par) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
                fs::create_dir_all(par).map_err(io_err(par))?;
            }
            let sid = sess_id(hdr.session_id.as_deref(), p);
            hdr.session_id.get_or_insert_with(|| sid.clone());
            let mut file = File::create(p).map_err(io_err(p))?;
            let hdr_val = redact_json(&serde_json::to_value(&hdr).map_err(str_err)?);
            writeln!(file, "{}", json!({"header": hdr_val})).map_err(io_err(p))?;
            (file, sid, hdr.parent_node_id, HashSet::new(), 0, true)
        } else {
            let idx = read_tape_index(p)?;
            let last_id = match pid.as_deref().map(str::trim) {
                Some("") => return Err("parent_id must not be empty".into()),
                Some(t) if !idx.known_ids.contains(t) => {
                    return Err(format!("parent_id '{t}' not found in {}", p.display()))
                }
                Some(t) => Some(t.into()),
                None => idx.tail_id,
            };
            let file = File::options().append(true).open(p).map_err(io_err(p))?;
            (file, sess_id(idx.session_id.as_deref(), p), last_id, idx.known_ids, idx.max_seq, false)
        };
        Ok(Self {
            blobs_dir,
            file,
            session_id,
            last_id,
            known_ids,
            next_seq,
            dirty,
            last_plugin_state: None,
            last_model_messages: None,
        })
    }

    fn flush_sync(&mut self) -> Result<(), String> {
        if !self.dirty {
            return Ok(());
        }
        self.file.flush().and_then(|()| self.file.sync_data()).map_err(str_err)?;
        self.dirty = false;
        Ok(())
    }

    fn set_branch_head(&mut self, head_id: Option<String>) {
        self.last_id = head_id;
        self.last_plugin_state = None;
        self.last_model_messages = None;
    }

    fn spill_value(&self, val: Value) -> Result<(Value, bool), String> {
        let raw = val.to_string();
        // Also spill literal single-key `{"$blob": ...}` objects so one-level resolution on read
        // stays bijective for arbitrary user/plugin payloads.
        if raw.len() <= SPILL_BYTES && blob_ref(&val).is_none() {
            return Ok((val, false));
        }
        let sha = hex::encode(Sha256::digest(raw.as_bytes()));
        let bp = self.blobs_dir.join(format!("{sha}.json"));
        let touch = File::options()
            .write(true)
            .open(&bp)
            .and_then(|f| f.set_modified(SystemTime::now()));
        if touch.is_err() {
            fs::write(&bp, raw).map_err(io_err(&bp))?;
        }
        Ok((json!({ BLOB_KEY: sha }), true))
    }

    fn encode_input(&self, kind: &str, mut input: Value) -> Result<EncodedInput, String> {
        let raw_msgs = (kind == "model")
            .then(|| input.as_object_mut())
            .flatten()
            .filter(|obj| obj.get("messages").is_some_and(Value::is_array))
            .and_then(|obj| match obj.remove("messages") {
                Some(Value::Array(msgs)) => Some(msgs),
                _ => None,
            });
        let Some(msgs) = raw_msgs else {
            let (value, _) = self.spill_value(redact_json(&input))?;
            return Ok(EncodedInput { value, messages_prefix: None, raw_messages: None });
        };

        let messages_prefix = self.last_model_messages.as_ref().and_then(|(base_id, prev)| {
            let len = prev.iter().zip(&msgs).take_while(|(a, b)| a == b).count();
            (len > 0).then(|| MessagesPrefix { base: base_id.clone(), len })
        });
        let prefix_len = messages_prefix.as_ref().map_or(0, |p| p.len);

        let mut has_inner_blob = false;
        let mut encoded_suffix = Vec::with_capacity(msgs.len() - prefix_len);
        for msg in &msgs[prefix_len..] {
            let (enc, spilled) = self.spill_value(redact_json(msg))?;
            has_inner_blob |= spilled;
            encoded_suffix.push(enc);
        }

        let mut redacted = redact_json(&input);
        if let Some(obj) = redacted.as_object_mut() {
            if let Some(tools) = obj.remove("tools") {
                let (enc_tools, spilled) = self.spill_value(tools)?;
                has_inner_blob |= spilled;
                obj.insert("tools".into(), enc_tools);
            }
            obj.insert("messages".into(), Value::Array(encoded_suffix));
        }
        // Keep `$blob` pointers strictly flat in the `.jsonl` so single-pass blob copiers find
        // every referenced blob without traversing spilled blob files.
        let value = if has_inner_blob { redacted } else { self.spill_value(redacted)?.0 };
        Ok(EncodedInput { value, messages_prefix, raw_messages: Some(msgs) })
    }

    fn encode_plugin_state(
        &self,
        plugin_state: &BTreeMap<String, Value>,
    ) -> Result<(BTreeMap<String, Value>, Option<PluginStateDelta>), String> {
        if plugin_state.is_empty() {
            return Ok((BTreeMap::new(), None));
        }
        if let Some(prev) = self.last_plugin_state.as_ref().filter(|p| !p.is_empty()) {
            let mut delta = PluginStateDelta::default();
            for (k, v) in plugin_state {
                if prev.get(k) != Some(v) {
                    let (encoded, _) = self.spill_value(redact_json(v))?;
                    delta.set.insert(k.clone(), encoded);
                }
            }
            for k in prev.keys() {
                if !plugin_state.contains_key(k) {
                    delta.removed.push(k.clone());
                }
            }
            return Ok((BTreeMap::new(), Some(delta)));
        }
        let mut full = BTreeMap::new();
        for (k, v) in plugin_state {
            let (encoded, _) = self.spill_value(redact_json(v))?;
            full.insert(k.clone(), encoded);
        }
        Ok((full, None))
    }

    fn commit_plugin_state(
        &mut self,
        plugin_state: &BTreeMap<String, Value>,
        delta: Option<&PluginStateDelta>,
    ) {
        match (self.last_plugin_state.as_mut(), delta) {
            (Some(prev), Some(d)) => {
                for k in &d.removed {
                    prev.remove(k);
                }
                for k in d.set.keys() {
                    if let Some(v) = plugin_state.get(k) {
                        prev.insert(k.clone(), v.clone());
                    }
                }
            }
            _ => self.last_plugin_state = Some(plugin_state.clone()),
        }
    }

    fn append(
        &mut self,
        mut rec: TapeRecord,
        plugin_state: &BTreeMap<String, Value>,
    ) -> Result<(), String> {
        let base = if rec.kind == "turn.done" {
            format!("{}:turn-{}", self.session_id, rec.input["turn"].as_u64().unwrap_or(1))
        } else {
            format!("{}:r{}", self.session_id, rec.seq.max(self.next_seq + 1))
        };
        let (mut id, mut idx) = (base.clone(), 2u64);
        while self.known_ids.contains(&id) {
            (id, idx) = (format!("{base}.b{idx}"), idx + 1);
        }
        let enc_input = self.encode_input(&rec.kind, std::mem::take(&mut rec.input))?;
        rec.input = enc_input.value;
        rec.output = self.spill_value(redact_json(&rec.output))?.0;
        let (full_ps, plugin_state_delta) = self.encode_plugin_state(plugin_state)?;
        rec.plugin_state = full_ps;

        let rec_seq = rec.seq;
        let wire = WireTapeNode {
            id: Some(id.clone()),
            parent_id: self.last_id.clone(),
            record: rec,
            plugin_state_delta,
            input_messages_prefix: enc_input.messages_prefix,
        };
        let mut line = serde_json::to_string(&wire).map_err(str_err)?;
        line.push('\n');
        self.dirty = true;
        self.file.write_all(line.as_bytes()).map_err(str_err)?;

        self.commit_plugin_state(plugin_state, wire.plugin_state_delta.as_ref());
        if let Some(msgs) = enc_input.raw_messages {
            self.last_model_messages = Some((id.clone(), msgs));
        }
        self.known_ids.insert(id.clone());
        self.last_id = Some(id);
        self.next_seq = rec_seq.max(self.next_seq.saturating_add(1));
        Ok(())
    }
}

fn read_blob(tape: &Path, sha: &str) -> Result<Value, String> {
    let sha = non_empty(sha)
        .filter(|s| !s.contains(['/', '\\', '\0']) && !s.contains(".."))
        .ok_or_else(|| format!("invalid tape blob id '{}'", sha.trim()))?;
    let fname = format!("{sha}.json");
    let bp = Some(blobs_dir(tape).join(&fname))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| tape.parent().unwrap_or(Path::new(".")).join("blobs").join(fname));
    serde_json::from_slice(&fs::read(&bp).map_err(io_err(&bp))?).map_err(str_err)
}

fn resolve_blob_slot(
    tape: &Path,
    slot: &mut Value,
    cache: &mut HashMap<String, Value>,
) -> Result<bool, String> {
    let Some(sha) = blob_ref(slot).map(str::to_owned) else {
        return Ok(false);
    };
    if let Some(cached) = cache.get(&sha) {
        *slot = cached.clone();
        return Ok(true);
    }
    let val = read_blob(tape, &sha)?;
    cache.insert(sha, val.clone());
    *slot = val;
    Ok(true)
}

fn decode_wire_node(
    path: &Path,
    wire: WireTapeNode,
    nodes: &[TapeNode],
    id_to_idx: &HashMap<String, usize>,
    blob_cache: &mut HashMap<String, Value>,
) -> Result<TapeNode, String> {
    let mut node = TapeNode { id: wire.id, parent_id: wire.parent_id, record: wire.record };
    let label = node.id.as_deref().unwrap_or("<unnamed>");

    let input_was_blob = resolve_blob_slot(path, &mut node.record.input, blob_cache)?;
    if !input_was_blob && node.record.kind == "model" {
        if let Some(obj) = node.record.input.as_object_mut() {
            if let Some(msgs) = obj.get_mut("messages").and_then(Value::as_array_mut) {
                for msg in msgs {
                    resolve_blob_slot(path, msg, blob_cache)?;
                }
            }
            if let Some(tools) = obj.get_mut("tools") {
                resolve_blob_slot(path, tools, blob_cache)?;
            }
        }
    }
    if let Some(prefix) = wire.input_messages_prefix {
        let base_idx = *id_to_idx.get(&prefix.base).ok_or_else(|| {
            format!("tape node '{label}' references missing messages base '{}'", prefix.base)
        })?;
        let base_msgs = nodes[base_idx]
            .record
            .input
            .get("messages")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                format!(
                    "tape node '{label}' messages base '{}' has no messages array",
                    prefix.base
                )
            })?;
        if prefix.len > base_msgs.len() {
            return Err(format!(
                "tape node '{label}' messages prefix len {} exceeds base '{}' len {}",
                prefix.len,
                prefix.base,
                base_msgs.len()
            ));
        }
        let suffix = node
            .record
            .input
            .get_mut("messages")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| {
                format!("tape node '{label}' has input_messages_prefix without messages array")
            })?;
        let mut full = Vec::with_capacity(prefix.len + suffix.len());
        full.extend_from_slice(&base_msgs[..prefix.len]);
        full.append(suffix);
        *suffix = full;
    }

    resolve_blob_slot(path, &mut node.record.output, blob_cache)?;

    if let Some(delta) = wire.plugin_state_delta {
        if !node.record.plugin_state.is_empty() {
            return Err(format!(
                "tape node '{label}' specifies both plugin_state and plugin_state_delta"
            ));
        }
        let pid = node.parent_id.as_deref().and_then(non_empty).ok_or_else(|| {
            format!("tape node '{label}' has plugin_state_delta without parent_id")
        })?;
        let parent_idx = *id_to_idx.get(pid).ok_or_else(|| {
            format!("tape node '{label}' plugin_state_delta references missing parent '{pid}'")
        })?;
        let mut ps = nodes[parent_idx].record.plugin_state.clone();
        for k in delta.removed {
            ps.remove(&k);
        }
        for (k, mut v) in delta.set {
            resolve_blob_slot(path, &mut v, blob_cache)?;
            ps.insert(k, v);
        }
        node.record.plugin_state = ps;
    } else {
        for v in node.record.plugin_state.values_mut() {
            resolve_blob_slot(path, v, blob_cache)?;
        }
    }
    Ok(node)
}

pub(crate) type SharedPluginState = Arc<BTreeMap<String, Arc<Value>>>;

/// Memory-compact decoded tape log used by branch reconstruction, fork/resume, rewind, and
/// abandoned-branch summaries.
///
/// Unlike [`read_tape_log`], each node's `record.plugin_state` is kept empty while
/// `plugin_states[i]` shares unchanged entries structurally via `Arc` (O(1) on empty deltas) and
/// leaves `$blob` values unresolved until a caller materializes the winning node. Unused `model`
/// `record.input` payloads (`messages` / `tools` blobs and `input_messages_prefix` copies) are
/// likewise skipped because branch folding only inspects `model` `record.output`.
#[derive(Default)]
pub(crate) struct CompactTapeLog {
    pub(crate) log: TapeLog,
    pub(crate) plugin_states: Vec<SharedPluginState>,
}

impl CompactTapeLog {
    pub(crate) fn materialize_plugin_state(
        &self,
        path: &Path,
        idx: usize,
    ) -> Result<BTreeMap<String, Value>, String> {
        let mut blob_cache = HashMap::new();
        let mut out = BTreeMap::new();
        for (k, v) in self.plugin_states[idx].iter() {
            let mut val = (**v).clone();
            resolve_blob_slot(path, &mut val, &mut blob_cache)?;
            out.insert(k.clone(), val);
        }
        Ok(out)
    }

    pub(crate) fn last_non_empty_plugin_state(
        &self,
        path: &Path,
        branch: &[usize],
    ) -> Result<BTreeMap<String, Value>, String> {
        match branch.iter().rev().find(|&&i| !self.plugin_states[i].is_empty()) {
            Some(&idx) => self.materialize_plugin_state(path, idx),
            None => Ok(BTreeMap::new()),
        }
    }

    pub(crate) fn branch_id_at(
        &self,
        path: &Path,
        idx: usize,
        blob_cache: &mut HashMap<String, Value>,
    ) -> Option<String> {
        let raw = self.plugin_states[idx].get(TAPE_STATE_KEY)?;
        if blob_ref(raw).is_some() {
            let mut resolved = (**raw).clone();
            resolve_blob_slot(path, &mut resolved, blob_cache).ok()?;
            return resolved
                .get("branch_id")
                .and_then(Value::as_str)
                .and_then(non_empty)
                .map(String::from);
        }
        raw.get("branch_id").and_then(Value::as_str).and_then(non_empty).map(String::from)
    }
}

pub(crate) fn read_compact_tape_log(path: &Path) -> Result<CompactTapeLog, String> {
    let mut out = CompactTapeLog::default();
    let mut id_to_idx: HashMap<String, usize> = HashMap::new();
    let mut model_msg_lens: Vec<Option<usize>> = Vec::new();
    let mut blob_cache: HashMap<String, Value> = HashMap::new();
    let empty_ps: SharedPluginState = Arc::new(BTreeMap::new());
    let mut reader = BufReader::new(File::open(path).map_err(io_err(path))?);
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).map_err(io_err(path))? == 0 {
            break;
        }
        if line.trim().is_empty() {
            continue;
        }
        let val: Value = serde_json::from_str(&line).map_err(str_err)?;
        if let Some(hdr) = val.get("header") {
            out.log.header = serde_json::from_value(hdr.clone()).map_err(str_err)?;
            continue;
        }
        let wire: WireTapeNode = serde_json::from_value(val).map_err(str_err)?;
        let mut node = TapeNode { id: wire.id, parent_id: wire.parent_id, record: wire.record };
        let label = node.id.as_deref().unwrap_or("<unnamed>");

        if node.record.kind == "model" {
            let input_is_blob = blob_ref(&node.record.input).is_some();
            let suffix_len =
                node.record.input.get("messages").and_then(Value::as_array).map(Vec::len);
            let full_len = if let Some(prefix) = wire.input_messages_prefix {
                let base_idx = *id_to_idx.get(&prefix.base).ok_or_else(|| {
                    format!(
                        "tape node '{label}' references missing messages base '{}'",
                        prefix.base
                    )
                })?;
                if let Some(base_len) = model_msg_lens[base_idx] {
                    if prefix.len > base_len {
                        return Err(format!(
                            "tape node '{label}' messages prefix len {} exceeds base '{}' len {base_len}",
                            prefix.len, prefix.base
                        ));
                    }
                }
                match suffix_len {
                    Some(sl) => Some(prefix.len + sl),
                    None if input_is_blob => None,
                    None => {
                        return Err(format!(
                            "tape node '{label}' has input_messages_prefix without messages array"
                        ));
                    }
                }
            } else {
                suffix_len
            };
            model_msg_lens.push(full_len);
            node.record.input = Value::Null;
        } else {
            model_msg_lens.push(None);
            resolve_blob_slot(path, &mut node.record.input, &mut blob_cache)?;
        }

        resolve_blob_slot(path, &mut node.record.output, &mut blob_cache)?;

        let ps = if let Some(delta) = wire.plugin_state_delta {
            if !node.record.plugin_state.is_empty() {
                return Err(format!(
                    "tape node '{label}' specifies both plugin_state and plugin_state_delta"
                ));
            }
            let pid = node.parent_id.as_deref().and_then(non_empty).ok_or_else(|| {
                format!("tape node '{label}' has plugin_state_delta without parent_id")
            })?;
            let parent_idx = *id_to_idx.get(pid).ok_or_else(|| {
                format!(
                    "tape node '{label}' plugin_state_delta references missing parent '{pid}'"
                )
            })?;
            if delta.removed.is_empty() && delta.set.is_empty() {
                Arc::clone(&out.plugin_states[parent_idx])
            } else {
                let mut next = (*out.plugin_states[parent_idx]).clone();
                for k in delta.removed {
                    next.remove(&k);
                }
                for (k, v) in delta.set {
                    next.insert(k, Arc::new(v));
                }
                Arc::new(next)
            }
        } else if node.record.plugin_state.is_empty() {
            Arc::clone(&empty_ps)
        } else {
            Arc::new(
                std::mem::take(&mut node.record.plugin_state)
                    .into_iter()
                    .map(|(k, v)| (k, Arc::new(v)))
                    .collect(),
            )
        };

        if let Some(id) = node.id.as_deref().and_then(non_empty) {
            id_to_idx.insert(id.to_string(), out.log.nodes.len());
        }
        out.log.nodes.push(node);
        out.plugin_states.push(ps);
    }
    Ok(out)
}

pub fn read_tape_log(path: &Path) -> Result<TapeLog, String> {
    let mut log = TapeLog::default();
    let mut id_to_idx: HashMap<String, usize> = HashMap::new();
    let mut blob_cache: HashMap<String, Value> = HashMap::new();
    let mut reader = BufReader::new(File::open(path).map_err(io_err(path))?);
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).map_err(io_err(path))? == 0 {
            break;
        }
        if line.trim().is_empty() {
            continue;
        }
        let val: Value = serde_json::from_str(&line).map_err(str_err)?;
        if let Some(hdr) = val.get("header") {
            log.header = serde_json::from_value(hdr.clone()).map_err(str_err)?;
        } else {
            let wire: WireTapeNode = serde_json::from_value(val).map_err(str_err)?;
            let node = decode_wire_node(path, wire, &log.nodes, &id_to_idx, &mut blob_cache)?;
            if let Some(id) = node.id.as_deref().and_then(non_empty) {
                id_to_idx.insert(id.to_string(), log.nodes.len());
            }
            log.nodes.push(node);
        }
    }
    Ok(log)
}

pub fn trace(path: &Path) -> Result<String, String> {
    let log = read_tape_log(path)?;
    let mut out = String::new();
    let mut used_summary: BTreeMap<String, (u64, String, String)> = BTreeMap::new();
    for node in extract_branch(&log, None)? {
        let r = &node.record;
        let id = node.id.as_deref().map(|v| format!(" id={v}")).unwrap_or_default();
        let keys: Vec<_> = r.plugin_state.keys().collect();
        let mut sk_tag = String::new();
        if r.kind == "turn.done" {
            if let Some(sk) = r.plugin_state.get("skills") {
                let ex = trace_db::extract_skills_usage_from_state(sk);
                if !ex.items.is_empty() {
                    let labels: Vec<String> = ex
                        .items
                        .iter()
                        .map(|it| {
                            let e = used_summary
                                .entry(it.skill_name.clone())
                                .or_insert_with(|| (0, it.origin.clone(), it.trigger.clone()));
                            e.0 += 1;
                            match (it.origin.as_str(), it.trigger.as_str()) {
                                ("", "") => it.skill_name.clone(),
                                (o, "") => format!("{}({o})", it.skill_name),
                                ("", t) => format!("{}({t})", it.skill_name),
                                (o, t) => format!("{}({o}/{t})", it.skill_name),
                            }
                        })
                        .collect();
                    sk_tag = format!(" skills=[{}]", labels.join(", "));
                }
            }
        }
        let _ = writeln!(
            out,
            "{:>7}ms #{:<4} {:<12} ({}ms) plugins={keys:?}{id}{sk_tag}",
            r.ts_ms, r.seq, r.kind, r.duration_ms
        );
    }
    if !used_summary.is_empty() {
        let _ = writeln!(out, "Skills used:");
        for (name, (n, orig, trig)) in used_summary {
            let _ = writeln!(
                out,
                "  {name}: uses={n} origin={} trigger={}",
                if orig.is_empty() { "-" } else { &orig },
                if trig.is_empty() { "-" } else { &trig }
            );
        }
    }
    Ok(out)
}

pub(crate) fn walk_files(dir: &Path, max_depth: Option<usize>) -> impl Iterator<Item = PathBuf> {
    WalkDir::new(dir)
        .max_depth(max_depth.unwrap_or(usize::MAX))
        .into_iter()
        .flatten()
        .filter(|e| e.file_type().is_file())
        .map(walkdir::DirEntry::into_path)
}

pub(crate) fn split_tape_ref(spec: &str) -> (&str, Option<&str>) {
    if Path::new(spec).is_file() {
        return (spec, None);
    }
    // Prefer the rightmost separator whose left-hand side is an existing tape file so
    // `<tape_path>@<node_id>` still splits cleanly when the path or node ID contains `@`/`#`.
    for sep in ['@', '#'] {
        for (idx, _) in spec.rmatch_indices(sep) {
            let (p, rest) = (&spec[..idx], &spec[idx + 1..]);
            if non_empty(p).is_some() && Path::new(p).is_file() {
                if let Some(nid) = non_empty(rest) {
                    return (p, Some(nid));
                }
            }
        }
    }
    for sep in ['@', '#'] {
        if let Some((p, nid)) = spec.rsplit_once(sep) {
            if non_empty(p).is_some() {
                return (p, non_empty(nid));
            }
        }
    }
    (spec, None)
}

pub(crate) fn resolve_tape_target(
    root: &Path,
    spec: &str,
) -> Result<(PathBuf, Option<String>), String> {
    let tgt = non_empty(spec).ok_or("tape target id must not be empty")?;
    if Path::new(tgt).is_file() {
        return Ok((tgt.into(), None));
    }
    let (p_ref, nid) = split_tape_ref(tgt);
    if nid.is_some() && Path::new(p_ref).is_file() {
        return Ok((p_ref.into(), nid.map(Into::into)));
    }
    let traj = root.join("trajectories");
    let mut cands: Vec<_> = walk_files(&traj, None)
        .filter(|p| {
            p.file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|n| n.ends_with(".jsonl") && !n.contains(".segments.jsonl"))
        })
        .map(|p| (fs::metadata(&p).ok().and_then(|m| m.modified().ok()).unwrap_or(UNIX_EPOCH), p))
        .collect();
    cands.sort_by(|a, b| b.cmp(a));
    if p_ref == "latest" {
        if let Some((_, path)) = cands.first() {
            return Ok((path.clone(), nid.map(Into::into)));
        }
    }
    if let Some((_, path)) = cands.iter().find(|(_, p)| p.file_stem() == Some(OsStr::new(p_ref))) {
        return Ok((path.clone(), nid.map(Into::into)));
    }
    if nid.is_some() {
        return Err(format!("tape target '{tgt}' not found under {}", traj.display()));
    }
    let needle = format!("\"{tgt}\"");
    let hit = |l: &str| {
        l.contains(&needle) && serde_json::from_str::<Value>(l).is_ok_and(|v| v["id"] == tgt)
    };
    cands
        .into_iter()
        .find_map(|(_, p)| {
            fs::read_to_string(&p)
                .ok()
                .filter(|r| r.lines().any(hit))
                .map(|_| (p, Some(tgt.into())))
        })
        .ok_or_else(|| format!("tape or node id '{tgt}' not found under {}", traj.display()))
}

#[derive(Clone)]
pub enum BranchMode {
    Fresh,
    Resume(BranchResume),
    Fork(BranchResume),
}

impl BranchMode {
    pub fn resolve(dir: &Path, resume: Option<&str>, fork: Option<&str>) -> Result<Self, String> {
        Self::resolve_with_summary(dir, resume, fork, false)
    }

    pub fn resolve_with_summary(
        dir: &Path,
        resume: Option<&str>,
        fork: Option<&str>,
        include_summary: bool,
    ) -> Result<Self, String> {
        match (resume, fork) {
            (Some(_), Some(_)) => Err("--resume and --fork are mutually exclusive".into()),
            (Some(s), None) => Ok(Self::Resume(resume_branch(dir, s)?)),
            (None, Some(s)) => Ok(Self::Fork(resume_branch_with_summary(dir, s, include_summary)?)),
            (None, None) => Ok(Self::Fresh),
        }
    }

    pub fn apply(&self, ctx: &mut Context) {
        if let Self::Resume(b) | Self::Fork(b) = self {
            b.apply(ctx);
        }
    }

    pub fn prepare_tape_target(&self, dir: &Path, session: &str) -> Result<TapeTargetSpec, String> {
        let restore = !matches!(self, Self::Fresh);
        self.tape_run(dir, session).into_spec(restore)
    }

    pub fn tape_run(&self, dir: &Path, session: &str) -> TapeRun {
        match self {
            Self::Fresh => TapeRun::session(dir, session),
            Self::Fork(b) => TapeRun::session(dir, session)
                .parent(Some(b.tape_path.clone()), b.node_id.clone())
                .branch_summary(b.branch_summary.clone().filter(|s| s.has_content())),
            Self::Resume(b) => TapeRun::append(&b.tape_path).parent_node(b.node_id.clone()),
        }
    }
}
