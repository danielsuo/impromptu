//! Execution trace [`Tape`] recorder, branch reconstruction, deterministic [`replay`], and
//! retention.

mod branch_ops;
pub mod branch_state;
pub mod friction;
pub mod lightbulb;
mod plugin_rpc;
mod replay;
mod retention;
pub mod stdio_plugin;
pub mod trace_db;
pub mod widget;

pub use branch_state::{
    branch_state_fn, branch_state_io, branch_state_put_fn, decode_branch_segment,
    encode_branch_segment, extract_branch_scoped_entries, fork_branch_state,
    resolve_tape_branch_meta, TapeBranchMeta, TapeBranchScope, DEFAULT_TAPE_BRANCH_ID,
    DEFAULT_TAPE_SESSION_ID, TAPE_STATE_KEY,
};

pub use friction::{
    diagnose_events, diagnose_friction, diagnose_friction_with_db, format_friction_report,
    ContextualTip, FrictionDiagnosisInput, FrictionDiagnosisReport, FrictionSignal,
    LearningSuggestion, SignalKind, SuggestionKind, TipCategory, METHOD_TAPE_DIAGNOSE_FRICTION,
};
pub use lightbulb::{
    idea_node_id, normalize_fingerprint, stable_idea_key, IdeaProposal, Lightbulb, LightbulbEval,
    LightbulbSignals, SignalBucket, EDGE_IDEA_DISMISSED_BY, EDGE_IDEA_PROMOTED_TO,
    EVENT_TRACE_IDEA_PROPOSED, EVENT_TURN_ERROR, IDEA_STATUS_DISMISSED, IDEA_STATUS_OPEN,
    IDEA_STATUS_PROMOTED, KIND_IDEA, LIGHTBULB_EVENTS, LIGHTBULB_NAME, LIGHTBULB_PRINCIPAL,
    STATE_LIGHTBULB_SIGNALS,
};

pub use branch_ops::{
    export_tape_path_to_script_json, export_tape_to_script_json, reconstruct_branch_from_path,
    resume_branch, resume_branch_with_summary, rewind_tape_turns, summarize_abandoned_branch,
    BranchResume, TapeRewindResult,
};
pub use replay::{replay, run_replay, CallbackRerun, ReplayReport};
pub use retention::{prune_tapes, prune_tapes_on_startup, PruneReport, TapeRetentionConfig};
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
use impromptu_host::config::{redact_json, trace_id};
use impromptu_core::{lock_or_recover, Context, Event, Func, Output};
use impromptu_host::{JsonSchema, Message, overlay_state_keys, ContextTurnExt, InputTurnExt, TurnState as State};
use branch_ops::extract_branch;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use walkdir::WalkDir;

const SPILL_BYTES: usize = 2048;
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
                if let Err(e) = wr.file.flush() {
                    self.open_error.get_or_insert_with(|| e.to_string());
                }
                self.active = None;
            }
        }
    }

    pub fn flush(&mut self) -> Result<(), String> {
        if let Some((_, wr, _, _)) = self.active.as_mut() {
            wr.file.flush().map_err(str_err)?;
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
            wr.last_id = head_id;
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
        if kind == "turn.done" {
            let st = pl["status"].as_str();
            let keep = matches!(st, Some("completed" | "error"))
                || (st == Some("denied") && pl["event"].is_object());
            if !keep {
                return;
            }
            inp_v = json!({"turn": pl["turn"], "steps": pl["steps"], "status": pl["status"]});
            out = json!({"reply": pl["reply"]});
        }
        let Some((_, wr, started, seq)) = self.active.as_mut() else {
            return;
        };
        *seq += 1;
        let (ts_ms, plugin_state) =
            (started.elapsed().as_millis() as u64, app_st.plugin_state.clone());
        if let Err(e) = wr.append(TapeRecord {
            seq: *seq,
            ts_ms,
            kind,
            input: inp_v,
            output: out,
            duration_ms: ms,
            model,
            plugin_state,
        }) {
            self.open_error.get_or_insert(e);
        }
    }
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
                    use impromptu_host::ContextTurnExt as _;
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
                                use impromptu_host::OutputTurnExt as _;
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
                                        impromptu_host::plugin::detect_undeclared_emits_in_callback(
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
                                    impromptu_host::plugin::TRACE_CONTRACT_UNDECLARED_EMIT,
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
        let mut f = f.with_priority(i32::MAX);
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

struct TapeWriter {
    blobs_dir: PathBuf,
    file: File,
    session_id: String,
    last_id: Option<String>,
    known_ids: HashSet<String>,
    next_seq: u64,
}

impl TapeWriter {
    fn open(p: &Path, header: Option<TapeHeader>, pid: Option<String>) -> Result<Self, String> {
        let blobs_dir = blobs_dir(p);
        fs::create_dir_all(&blobs_dir).map_err(io_err(&blobs_dir))?;
        let (file, session_id, last_id, known_ids, next_seq) = if let Some(mut hdr) = header {
            if let Some(par) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
                fs::create_dir_all(par).map_err(io_err(par))?;
            }
            let sid = sess_id(hdr.session_id.as_deref(), p);
            hdr.session_id.get_or_insert_with(|| sid.clone());
            let mut file = File::create(p).map_err(io_err(p))?;
            let hdr_val = redact_json(&serde_json::to_value(&hdr).map_err(str_err)?);
            writeln!(file, "{}", json!({"header": hdr_val})).map_err(io_err(p))?;
            (file, sid, hdr.parent_node_id, HashSet::new(), 0)
        } else {
            let log = read_tape_log(p)?;
            let (mut known, mut tail, mut seq) = (HashSet::new(), None, 0u64);
            for n in &log.nodes {
                seq = seq.max(n.record.seq);
                if let Some(id) = n.id.as_deref().and_then(non_empty) {
                    known.insert(id.into());
                    tail = Some(id.into());
                }
            }
            let last_id = match pid.as_deref().map(str::trim) {
                Some("") => return Err("parent_id must not be empty".into()),
                Some(t) if !known.contains(t) => {
                    return Err(format!("parent_id '{t}' not found in {}", p.display()))
                }
                Some(t) => Some(t.into()),
                None => tail,
            };
            let file = File::options().append(true).open(p).map_err(io_err(p))?;
            (file, sess_id(log.header.session_id.as_deref(), p), last_id, known, seq)
        };
        Ok(Self { blobs_dir, file, session_id, last_id, known_ids, next_seq })
    }

    fn append(&mut self, mut rec: TapeRecord) -> Result<(), String> {
        let base = if rec.kind == "turn.done" {
            format!("{}:turn-{}", self.session_id, rec.input["turn"].as_u64().unwrap_or(1))
        } else {
            format!("{}:r{}", self.session_id, rec.seq.max(self.next_seq + 1))
        };
        let (mut id, mut idx) = (base.clone(), 2u64);
        while self.known_ids.contains(&id) {
            (id, idx) = (format!("{base}.b{idx}"), idx + 1);
        }
        rec.input = redact_json(&rec.input);
        rec.output = redact_json(&rec.output);
        for val in rec.plugin_state.values_mut() {
            *val = redact_json(val);
        }
        for slot in [&mut rec.input, &mut rec.output] {
            let raw = slot.to_string();
            if raw.len() > SPILL_BYTES {
                let sha = hex::encode(Sha256::digest(raw.as_bytes()));
                let bp = self.blobs_dir.join(format!("{sha}.json"));
                let touch = File::options()
                    .write(true)
                    .open(&bp)
                    .and_then(|f| f.set_modified(SystemTime::now()));
                if touch.is_err() {
                    fs::write(&bp, raw).map_err(io_err(&bp))?;
                }
                *slot = json!({"$blob": sha});
            }
        }
        self.known_ids.insert(id.clone());
        let parent_id = self.last_id.replace(id.clone());
        self.next_seq = rec.seq.max(self.next_seq.saturating_add(1));
        let line = serde_json::to_string(&TapeNode { id: Some(id), parent_id, record: rec })
            .map_err(str_err)?;
        writeln!(self.file, "{line}").map_err(str_err)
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

pub fn read_tape_log(path: &Path) -> Result<TapeLog, String> {
    let mut log = TapeLog::default();
    for line in
        fs::read_to_string(path).map_err(io_err(path))?.lines().filter(|l| !l.trim().is_empty())
    {
        let val: Value = serde_json::from_str(line).map_err(str_err)?;
        if let Some(hdr) = val.get("header") {
            log.header = serde_json::from_value(hdr.clone()).map_err(str_err)?;
        } else {
            let mut node: TapeNode = serde_json::from_value(val).map_err(str_err)?;
            for slot in [&mut node.record.input, &mut node.record.output] {
                if let Some(sha) = slot.get("$blob").and_then(Value::as_str) {
                    *slot = read_blob(path, sha)?;
                }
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
