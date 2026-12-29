//! Execution trace [`Tape`] recorder, branch reconstruction, deterministic [`replay`], and
//! retention.

#![forbid(unsafe_code)]

mod branch_ops;
pub mod branch_state;
mod compact;
pub mod context_deltas;
mod local_io;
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
}
mod replay;
mod retention;
pub mod stdio_plugin;
#[cfg(feature = "sqlite")]
pub mod trace_db;
mod trace_wire;

pub use branch_state::{
    branch_state_fn, branch_state_io, branch_state_put_fn, decode_branch_segment,
    encode_branch_segment, extract_branch_scoped_entries, fork_branch_state,
    partition_branch_state_io, resolve_tape_branch_meta, TapeBranchMeta, TapeBranchScope,
    TapePartition, DEFAULT_TAPE_BRANCH_ID, DEFAULT_TAPE_SESSION_ID, TAPE_STATE_KEY,
};

pub use branch_ops::{
    export_tape_path_to_script_json, export_tape_to_script_json, reconstruct_branch_from_path,
    resume_branch, resume_branch_with_summary, rewind_tape_turns, summarize_abandoned_branch,
    BranchResume, TapeRewindResult,
};
pub use context_deltas::{
    align_compaction_boundary_on_log, canonical_tool_digests, compaction_checkpoint_record,
    context_edit_record, ensure_leading_user_turn, fold_system_checkpoint_through, is_uuid_v7,
    mint_uuid_v7, parse_compaction_checkpoint_from_done_payload, reconstruct_model_context,
    reconstruct_model_context_from_log, reconstruct_ui_transcript,
    reconstruct_ui_transcript_from_log, system_checkpoint_record, system_delta_record,
    tool_pairing_is_valid, CompactionCheckpointRecord, ContextEditOp, ContextEditReason,
    ContextEditRecord, ModelContext, SystemCheckpointRecord, SystemDeltaRecord, ToolDeclDigest,
    UiCompactionBadge, UiTranscript, KIND_COMPACTION_CHECKPOINT, KIND_CONTEXT_EDIT,
    KIND_SYSTEM_CHECKPOINT, KIND_SYSTEM_DELTA,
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
#[cfg(feature = "sqlite")]
pub use trace_db::{TapeTrajectory, TraceDb, TrajectoryRecorder};
pub use trace_wire::{
    format_skill_usage, traces_db_path_for_store, truncate_utf8_bytes, SkillUsageItem,
    SkillUsageRecord, SkillUsageSummary, TraceEntry, MAX_SUMMARY_TRACES_PER_AGENT,
    MAX_TRACES_PER_AGENT, MAX_TRACE_PREVIEW_BYTES,
};

use chrono::Utc;
use impromptu_core::agent::model::{insert_turn_plugin_state, overlay_state_keys, read_turn_state};
use impromptu_core::agent::{Message, TurnState as State};
use impromptu_core::pkg::runtime::trace_id;
use impromptu_core::redact::redact_json;
use impromptu_core::tool::{OutputTurnExt as _, TrustedConfig};
use impromptu_core::{lock_or_recover, Context, Event, Func, Output};
use schemars::JsonSchema;
use branch_ops::extract_branch;
pub(crate) use compact::{
    extract_context_delta_tracking_from_log, read_compact_tape_log, read_context_delta_tape_log,
    read_tape_meta_log, CompactTapeLog, ContextDeltaTracking, FileStamp, TAPE_READ_BUF_BYTES,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use walkdir::WalkDir;

const SPILL_BYTES: usize = 2048;
/// Size of the blank-line recovery probe written (and immediately truncated back) after a failed
/// tape write; 4 KiB crosses a standard filesystem block boundary so a full disk still returns
/// `ENOSPC` instead of fitting inside the tail of an already-allocated block.
const RECOVERY_PROBE_BYTES: usize = 4096;
const BLOB_KEY: &str = "$blob";
pub(crate) const ACTIVE_GRACE: Duration = Duration::from_secs(300);
static NEXT_BLOB_TMP_ID: AtomicU64 = AtomicU64::new(1);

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

#[derive(Debug, Clone)]
enum RecorderError {
    Open(String),
    Write(String),
    Blob(String),
    Sync(String),
}

impl RecorderError {
    fn message(&self) -> &str {
        match self {
            Self::Open(m) | Self::Write(m) | Self::Blob(m) | Self::Sync(m) => m,
        }
    }

    fn into_message(self) -> String {
        match self {
            Self::Open(m) | Self::Write(m) | Self::Blob(m) | Self::Sync(m) => m,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RecordOutcome {
    Skipped,
    Recorded,
    Failed,
}

struct PendingOpen {
    rid: u64,
    spec: TapeTargetSpec,
    header: TapeHeader,
    started: Instant,
}

/// File-stamped branch metadata (and optional append index + context-delta tracking) computed
/// during `init_target` so `TapeRecorder::on_app_start` does not re-read an unchanged resumed or
/// forked tape.
pub(crate) struct PreloadedOpen {
    pub(crate) source_path: PathBuf,
    pub(crate) stamp: FileStamp,
    pub(crate) meta: TapeBranchMeta,
    pub(crate) index: Option<TapeIndex>,
    pub(crate) context_deltas: Option<ContextDeltaTracking>,
}

impl PreloadedOpen {
    fn matches_spec(&self, spec: &TapeTargetSpec) -> bool {
        let expected = if spec.is_append {
            Some(spec.path.as_path())
        } else {
            spec.parent_tape.as_deref()
        };
        expected == Some(self.source_path.as_path())
            && FileStamp::of_path(&self.source_path) == Some(self.stamp)
    }
}

pub struct TapeRecorder {
    target: Option<TapeTargetSpec>,
    preloaded: Option<PreloadedOpen>,
    pending_open: Option<PendingOpen>,
    active: Option<(u64, TapeWriter, Instant, u64)>,
    branch_meta: Option<TapeBranchMeta>,
    subscriptions: Vec<Subscription>,
    trace_id_override: Option<String>,
    model_override: Option<String>,
    open_error: Option<RecorderError>,
    active_path: Option<PathBuf>,
    context_deltas: ContextDeltaTracking,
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
            preloaded: None,
            pending_open: None,
            active: None,
            branch_meta: None,
            subscriptions,
            trace_id_override,
            model_override,
            open_error: None,
            active_path: None,
            context_deltas: ContextDeltaTracking::default(),
        }
    }

    fn reset_context_delta_tracking(&mut self) {
        self.context_deltas = ContextDeltaTracking::default();
    }

    fn record_branch_node_ordinal(&mut self, id: Option<&str>) -> u64 {
        self.context_deltas.record_node_ordinal(id)
    }

    fn reload_context_delta_tracking(&mut self, path: &Path, branch_tip_id: Option<&str>) {
        self.context_deltas = read_context_delta_tape_log(path)
            .and_then(|log| extract_context_delta_tracking_from_log(path, &log, branch_tip_id))
            .unwrap_or_default();
    }

    pub(crate) fn with_preloaded_open(mut self, preloaded: Option<PreloadedOpen>) -> Self {
        self.preloaded = preloaded;
        self
    }

    pub fn error(&self) -> Option<&str> {
        self.open_error.as_ref().map(RecorderError::message)
    }

    pub fn take_error(&mut self) -> Option<String> {
        self.open_error.take().map(RecorderError::into_message)
    }

    pub(crate) fn can_open(&self) -> bool {
        self.target.is_some() || self.pending_open.is_some()
    }

    pub fn branch_meta(&self) -> Option<&TapeBranchMeta> {
        self.branch_meta.as_ref()
    }

    pub fn preview_branch_meta(&self) -> Option<TapeBranchMeta> {
        self.branch_meta.clone().or_else(|| {
            self.pending_open
                .as_ref()
                .map(|p| &p.spec)
                .or(self.target.as_ref())
                .map(|spec| {
                    self.preloaded
                        .as_ref()
                        .filter(|p| p.matches_spec(spec))
                        .map(|p| p.meta.clone())
                        .unwrap_or_else(|| resolve_tape_branch_meta(spec, None))
                })
        })
    }

    fn try_open_pending(&mut self) -> Result<Option<TapeBranchMeta>, String> {
        let Some(pending) = self.pending_open.take() else {
            return Ok(None);
        };
        let preloaded = self.preloaded.take().filter(|p| p.matches_spec(&pending.spec));
        let had_preloaded = preloaded.is_some();
        let (mut meta, preloaded_index, preloaded_deltas) = match preloaded {
            Some(p) => (p.meta, p.index.map(|idx| (p.stamp, idx)), p.context_deltas),
            None => (resolve_tape_branch_meta(&pending.spec, None), None, None),
        };
        let wr = if pending.spec.is_append {
            TapeWriter::open_with_index(
                &pending.spec.path,
                None,
                pending.spec.parent_node_id.clone(),
                preloaded_index,
            )
        } else {
            let mut hdr = pending.header.clone();
            hdr.session_id = Some(meta.session_id.clone());
            hdr.branch_id = Some(meta.branch_id.clone());
            if let (Some(init_st), Ok(mv)) = (hdr.init_state.as_mut(), serde_json::to_value(&meta))
            {
                init_st.plugin_state.insert(TAPE_STATE_KEY.to_string(), mv);
            }
            TapeWriter::open(&pending.spec.path, Some(hdr), None).map(|w| (w, false))
        };
        let open_path = pending.spec.path.clone();
        let is_append = pending.spec.is_append;
        let append_parent = pending.spec.parent_node_id.clone();
        match wr {
            Ok((w, used_preloaded)) => {
                if is_append && had_preloaded && !used_preloaded {
                    meta = resolve_tape_branch_meta(&pending.spec, None);
                }
                self.active = Some((pending.rid, w, pending.started, 0));
                self.active_path = Some(open_path.clone());
                self.branch_meta = Some(meta.clone());
                self.open_error = None;
                if is_append {
                    match preloaded_deltas.filter(|_| used_preloaded) {
                        Some(tracking) => self.context_deltas = tracking,
                        None => {
                            self.reload_context_delta_tracking(&open_path, append_parent.as_deref());
                        }
                    }
                } else {
                    self.reset_context_delta_tracking();
                }
                Ok(Some(meta))
            }
            Err(e) => {
                self.pending_open = Some(pending);
                self.open_error = Some(RecorderError::Open(e.clone()));
                Err(e)
            }
        }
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
        let spec = self.target.take().or_else(|| self.pending_open.take().map(|p| p.spec))?;
        let subs = if !ctx_subs.is_empty() { ctx_subs } else { self.subscriptions.clone() };
        let header = TapeHeader {
            init_state: Some(app_st.clone()),
            base_tools,
            subscriptions: subs,
            trace_id: ctx_trace_id.or_else(|| self.trace_id_override.clone()),
            model: active_model(app_st, None)
                .or(ctx_model)
                .or_else(|| self.model_override.clone()),
            parent_tape: spec.parent_tape.clone(),
            parent_node_id: spec.parent_node_id.clone(),
            branch_summary: spec.branch_summary.clone(),
            ..Default::default()
        };
        self.pending_open = Some(PendingOpen { rid, spec, header, started: Instant::now() });
        self.try_open_pending().ok().flatten()
    }

    pub fn on_app_shutdown(&mut self, rid: u64) {
        if self.pending_open.as_ref().is_some_and(|p| p.rid == rid) {
            self.pending_open = None;
            return;
        }
        if let Some((active_rid, wr, _, _)) = self.active.as_mut() {
            if *active_rid == rid {
                match wr.flush_sync() {
                    Ok(()) => {
                        if matches!(self.open_error, Some(RecorderError::Sync(_))) {
                            self.open_error = None;
                        }
                    }
                    Err(e) => self.open_error = Some(RecorderError::Sync(e)),
                }
                self.active = None;
                self.active_path = None;
                self.reset_context_delta_tracking();
            }
        }
    }

    pub fn flush(&mut self) -> Result<(), String> {
        if let Some((_, wr, _, _)) = self.active.as_mut() {
            match wr.flush_sync() {
                Ok(()) => {
                    // Only clear a prior sync failure; a flush/sync alone does not allocate and
                    // must not clear a prior write or blob failure while the disk may stay full.
                    if matches!(self.open_error, Some(RecorderError::Sync(_))) {
                        self.open_error = None;
                    }
                }
                Err(e) => {
                    self.open_error = Some(match self.open_error {
                        Some(RecorderError::Write(_)) => RecorderError::Write(e.clone()),
                        Some(RecorderError::Blob(_)) => RecorderError::Blob(e.clone()),
                        _ => RecorderError::Sync(e.clone()),
                    });
                    return Err(e);
                }
            }
        }
        Ok(())
    }

    /// Attempts to recover from a previously recorded transient open, write, blob, or sync error
    /// without altering committed JSONL bytes. No-op when healthy (`self.open_error` is `None`).
    pub(crate) fn probe_recovery(&mut self) -> Result<(), String> {
        let Some(prev) = self.open_error.as_ref() else {
            return Ok(());
        };
        let check_blobs = matches!(prev, RecorderError::Blob(_));
        if self.active.is_none() {
            let Some(was_append) = self.pending_open.as_ref().map(|p| p.spec.is_append) else {
                return Err(prev.message().to_owned());
            };
            self.try_open_pending()?;
            if let Some((_, wr, _, _)) = self.active.as_mut() {
                let res = if was_append {
                    wr.probe_writable().map_err(RecorderError::Write)
                } else {
                    wr.flush_sync().map_err(RecorderError::Sync)
                };
                if let Err(err) = res {
                    let msg = err.message().to_owned();
                    self.open_error = Some(err);
                    return Err(msg);
                }
            }
            self.open_error = None;
            return Ok(());
        }
        let Some((_, wr, _, _)) = self.active.as_mut() else {
            return Ok(());
        };
        if let Err(e) = wr.probe_writable() {
            self.open_error = Some(if check_blobs {
                RecorderError::Blob(e.clone())
            } else {
                RecorderError::Write(e.clone())
            });
            return Err(e);
        }
        if check_blobs {
            if let Err(e) = wr.probe_blobs_dir() {
                self.open_error = Some(RecorderError::Blob(e.clone()));
                return Err(e);
            }
        }
        self.open_error = None;
        Ok(())
    }

    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    pub fn active_head_id(&self) -> Option<&str> {
        self.active.as_ref().and_then(|(_, wr, _, _)| wr.last_id.as_deref())
    }

    fn append_custom_record(
        &mut self,
        rec_builder: impl FnOnce(u64, u64) -> TapeRecord,
        app_st: &State,
        sync_now: bool,
    ) -> Result<String, String> {
        if self.active.is_none() && self.pending_open.is_some() {
            self.try_open_pending()?;
        }
        let Some((_, wr, started, seq)) = self.active.as_mut() else {
            return Err("tape recorder is not active".into());
        };
        let next_seq = seq.saturating_add(1);
        let ts_ms = started.elapsed().as_millis() as u64;
        let rec = rec_builder(next_seq, ts_ms);
        match wr.append(rec, &app_st.plugin_state) {
            Ok(()) => {
                *seq = next_seq;
                if sync_now {
                    if let Err(e) = wr.flush_sync() {
                        self.open_error = Some(RecorderError::Sync(e.clone()));
                        return Err(e);
                    }
                }
                self.open_error = None;
                let id = wr.last_id.clone().unwrap_or_default();
                let _ = self.record_branch_node_ordinal(Some(id.as_str()));
                Ok(id)
            }
            Err(err) => {
                let msg = err.message().to_owned();
                self.open_error = Some(err);
                Err(msg)
            }
        }
    }

    pub fn append_system_checkpoint(
        &mut self,
        ckpt: &SystemCheckpointRecord,
        app_st: &State,
    ) -> Result<String, String> {
        if !is_uuid_v7(&ckpt.provider_cache_uuid) {
            return Err(format!(
                "invalid provider_cache_uuid '{}': expected RFC 9562 UUIDv7",
                ckpt.provider_cache_uuid
            ));
        }
        let id = self.append_custom_record(
            |seq, ts| system_checkpoint_record(seq, ts, ckpt),
            app_st,
            true,
        )?;
        self.context_deltas.active_system_checkpoint = Some(ckpt.clone());
        self.context_deltas.pending_system_deltas.clear();
        Ok(id)
    }

    pub fn append_system_delta(
        &mut self,
        delta: &SystemDeltaRecord,
        app_st: &State,
    ) -> Result<String, String> {
        let id = self.append_custom_record(
            |seq, ts| system_delta_record(seq, ts, delta),
            app_st,
            false,
        )?;
        let dseq = self.context_deltas.recorded_node_seqs.get(&id).copied().unwrap_or(u64::MAX);
        self.context_deltas.pending_system_deltas.push((dseq, delta.clone()));
        Ok(id)
    }

    pub fn append_compaction_checkpoint(
        &mut self,
        ckpt: &CompactionCheckpointRecord,
        app_st: &State,
    ) -> Result<String, String> {
        if !is_uuid_v7(&ckpt.system_checkpoint.provider_cache_uuid) {
            return Err(format!(
                "invalid provider_cache_uuid '{}': expected RFC 9562 UUIDv7",
                ckpt.system_checkpoint.provider_cache_uuid
            ));
        }
        let id = self.append_custom_record(
            |seq, ts| compaction_checkpoint_record(seq, ts, ckpt),
            app_st,
            true,
        )?;
        let bseq = self
            .context_deltas
            .recorded_node_seqs
            .get(&ckpt.boundary_record_id)
            .copied()
            .unwrap_or(u64::MAX);
        self.context_deltas.active_system_checkpoint = Some(ckpt.system_checkpoint.clone());
        self.context_deltas.pending_system_deltas.retain(|(s, _)| *s > bseq);
        Ok(id)
    }

    pub fn append_context_edit(
        &mut self,
        edit: &ContextEditRecord,
        app_st: &State,
    ) -> Result<String, String> {
        edit.validate()?;
        self.append_custom_record(|seq, ts| context_edit_record(seq, ts, edit), app_st, false)
    }

    pub fn set_branch_meta(&mut self, meta: Option<TapeBranchMeta>) {
        self.branch_meta = meta;
    }

    pub fn set_branch_head(&mut self, head_id: Option<String>) -> Result<(), String> {
        if let Some((_, wr, _, _)) = self.active.as_mut() {
            wr.recover_pending_rollback()?;
            wr.file.flush().map_err(str_err)?;
            wr.set_branch_head(head_id.clone());
            if let Some(path) = self.active_path.clone() {
                self.reload_context_delta_tracking(&path, head_id.as_deref());
            }
        } else if let Some(pending) = self.pending_open.as_mut() {
            pending.spec.parent_node_id = head_id.clone();
            pending.header.parent_node_id = head_id;
            self.preloaded = None;
        } else if let Some(spec) = self.target.as_mut() {
            spec.parent_node_id = head_id;
            self.preloaded = None;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn context_delta_tracking(&self) -> &ContextDeltaTracking {
        &self.context_deltas
    }

    #[cfg(test)]
    pub(crate) fn preloaded_open_mut(&mut self) -> Option<&mut PreloadedOpen> {
        self.preloaded.as_mut()
    }

    #[cfg(test)]
    pub(crate) fn open_with_index_used_preloaded_for_test(
        path: &Path,
        stamp: FileStamp,
        idx: TapeIndex,
    ) -> Result<bool, String> {
        TapeWriter::open_with_index(path, None, None, Some((stamp, idx))).map(|(_, used)| used)
    }

    #[cfg(test)]
    pub(crate) fn wrap_sink_for_test<F>(&mut self, wrap: F)
    where
        F: FnOnce(Box<dyn TapeSink>) -> Box<dyn TapeSink>,
    {
        let (_, wr, _, _) = self.active.as_mut().expect("recorder must be active");
        let prev = std::mem::replace(&mut wr.file, Box::new(NullSink));
        wr.file = wrap(prev);
    }

    pub fn on_event(&mut self, raw_kind: &str, pl: Value, app_st: &State) {
        let _ = self.record_event(raw_kind, pl, app_st);
    }

    pub(crate) fn record_event(
        &mut self,
        raw_kind: &str,
        mut pl: Value,
        app_st: &State,
    ) -> RecordOutcome {
        let kind = raw_kind.strip_prefix("trace.").unwrap_or(raw_kind).to_string();
        let (mut inp_v, mut out, ms) =
            (pl["input"].take(), pl["output"].take(), pl["ms"].as_u64().unwrap_or(0));
        if kind == "callback"
            && matches!(inp_v["name"].as_str(), Some("tape" | "oop.tape"))
        {
            return RecordOutcome::Skipped;
        }
        let model = active_model(app_st, Some(&pl));
        let mut sync_now = false;
        if kind == "compaction.done" {
            if self.active.is_none()
                && self.pending_open.is_some()
                && self.try_open_pending().is_err()
            {
                return RecordOutcome::Failed;
            }
            let ckpt_pl = pl.get("checkpoint").unwrap_or(&pl);
            if let Some(ckpt_branch) = ckpt_pl
                .get("branch_id")
                .and_then(Value::as_str)
                .and_then(non_empty)
            {
                if let Some(active_branch) = self.branch_meta.as_ref().map(|m| m.branch_id.as_str())
                {
                    if ckpt_branch != active_branch {
                        self.open_error = Some(RecorderError::Write(format!(
                            "compaction.done branch_id '{ckpt_branch}' does not match active branch '{active_branch}'"
                        )));
                        return RecordOutcome::Failed;
                    }
                }
            }
            let boundary_id = ckpt_pl
                .get("boundary_record_id")
                .and_then(Value::as_str)
                .and_then(non_empty);
            let boundary_seq = if let Some(bid) = boundary_id {
                let Some(seq) = self.context_deltas.recorded_node_seqs.get(bid).copied() else {
                    self.open_error = Some(RecorderError::Write(format!(
                        "compaction.done boundary_record_id '{bid}' not found on active branch"
                    )));
                    return RecordOutcome::Failed;
                };
                Some(seq)
            } else {
                None
            };
            let fallback_sc = boundary_seq.and_then(|bseq| {
                self.context_deltas.active_system_checkpoint.as_ref().map(|base| {
                    let mut folded = base.clone();
                    for (dseq, delta) in &self.context_deltas.pending_system_deltas {
                        if *dseq <= bseq {
                            folded.apply_delta(delta);
                        }
                    }
                    folded
                })
            });
            match context_deltas::parse_compaction_checkpoint_from_done_payload(
                &pl,
                fallback_sc.as_ref(),
            ) {
                Ok(Some(ckpt)) => {
                    return match self.append_compaction_checkpoint(&ckpt, app_st) {
                        Ok(_) => RecordOutcome::Recorded,
                        Err(_) => RecordOutcome::Failed,
                    };
                }
                Ok(None) => {}
                Err(e) => {
                    self.open_error = Some(RecorderError::Write(e));
                    return RecordOutcome::Failed;
                }
            }
        }
        if kind == "turn.done" {
            if !should_record_turn_done(&pl) {
                return RecordOutcome::Skipped;
            }
            // Flush and sync completed and preempted turns immediately so post-tape hooks
            // (priority `i32::MAX`) observe a durable `turn.done` node in both in-proc and OOP modes.
            sync_now = matches!(pl["status"].as_str(), Some("completed" | "preempted"));
            inp_v = json!({"turn": pl["turn"], "steps": pl["steps"], "status": pl["status"]});
            out = json!({"reply": pl["reply"]});
        }
        let had_error = self.open_error.is_some();
        let had_blob_error = matches!(self.open_error, Some(RecorderError::Blob(_)));
        if self.active.is_none()
            && self.pending_open.is_some()
            && self.try_open_pending().is_err()
        {
            return RecordOutcome::Failed;
        }
        let Some((_, wr, started, seq)) = self.active.as_mut() else {
            return RecordOutcome::Skipped;
        };
        let next_seq = seq.saturating_add(1);
        let ts_ms = started.elapsed().as_millis() as u64;
        match wr.append(
            TapeRecord {
                seq: next_seq,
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
            Ok(()) => {
                // Advance `seq` once the complete JSONL line is committed so failed appends leave
                // no gaps and a subsequent `sync_data` failure never reuses this record's `seq`.
                *seq = next_seq;
                let recorded_id = wr.last_id.clone();
                if sync_now || had_error {
                    if let Err(e) = wr.flush_sync() {
                        self.open_error = Some(if had_blob_error {
                            RecorderError::Blob(e)
                        } else {
                            RecorderError::Sync(e)
                        });
                        return RecordOutcome::Failed;
                    }
                    if had_blob_error {
                        if let Err(e) = wr.probe_blobs_dir() {
                            self.open_error = Some(RecorderError::Blob(e));
                            return RecordOutcome::Failed;
                        }
                    }
                }
                let _ = self.record_branch_node_ordinal(recorded_id.as_deref());
                self.open_error = None;
                RecordOutcome::Recorded
            }
            Err(err) => {
                self.open_error = Some(if had_blob_error {
                    RecorderError::Blob(err.message().to_owned())
                } else {
                    err
                });
                RecordOutcome::Failed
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
    state_dir: Option<PathBuf>,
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
            state_dir: None,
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
        let root = root.into();
        let mut tape = Self::of(Target::Session(root.clone(), sess.into()));
        tape.state_dir = Some(root);
        tape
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

    fn target_spec(&self, restore_on_turn_start: bool) -> TapeTargetSpec {
        let (path, is_append) = match &self.target {
            Target::Session(root, session) => {
                let day = Utc::now().format("%Y-%m-%d").to_string();
                (root.join("trajectories").join(day).join(format!("{session}.jsonl")), false)
            }
            Target::Create(p) => (p.clone(), false),
            Target::Append(p) => (p.clone(), true),
        };
        TapeTargetSpec {
            path,
            is_append,
            parent_tape: self.parent_tape.clone(),
            parent_node_id: self.parent_node_id.clone(),
            restore_on_turn_start,
            branch_summary: self.branch_summary.clone(),
        }
    }

    pub fn into_spec(self, restore_on_turn_start: bool) -> Result<TapeTargetSpec, String> {
        let spec = self.target_spec(restore_on_turn_start);
        if matches!(self.target, Target::Session(_, _)) {
            if let Some(par) = spec.path.parent().filter(|d| !d.as_os_str().is_empty()) {
                fs::create_dir_all(par).map_err(str_err)?;
            }
            File::create(&spec.path).map_err(str_err)?;
        }
        Ok(spec)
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
        let fallback = self.target_spec(false);
        let part_root =
            branch_state::infer_partition_root(self.state_dir.as_deref(), Some(&fallback.path));
        let rec = match self.into_spec(false) {
            Ok(spec) => TapeRecorder::new(spec, Vec::new(), None, None),
            Err(e) => {
                let mut r = TapeRecorder::new(fallback, Vec::new(), None, None);
                r.open_error = Some(RecorderError::Open(e));
                r
            }
        };
        if rec.error().is_none() {
            if let Some(meta) = rec.preview_branch_meta() {
                if let Ok(mv) = serde_json::to_value(&meta) {
                    insert_turn_plugin_state(ctx, TAPE_STATE_KEY, mv);
                }
            }
        }
        let slot = Arc::new(Mutex::new((rec, branch_state::InProcPartitionMap::new(part_root))));
        let f = Func::on(
            "tape",
            ["app.start", "turn.done", "compaction.done", "app.shutdown", "trace.*"],
            move |inp, state| {
                let (err, slot) = (err.clone(), slot.clone());
                async move {
                    let base_st = inp.ctx().map(read_turn_state).unwrap_or_default();
                    let app_st = overlay_state_keys(&base_st, &state, []).await;
                    let mut guard = lock_or_recover(&slot);
                    let (rec, parts) = &mut *guard;
                    let mut pl = inp.event.payload;
                    let mut out = Output::default();
                    let mut part_err = None;
                    match inp.event.kind.as_str() {
                        "app.start" => {
                            let rid = pl["runtime_id"].as_u64().unwrap_or(0);
                            let bt = serde_json::from_value(pl["base_tools"].take())
                                .unwrap_or_default();
                            let (subs, tid, mdl) = match inp.ctx.as_deref() {
                                Some(c) => {
                                    let trusted = TrustedConfig::get_from(c);
                                    (
                                        subscriptions(c),
                                        trace_id(&trusted).map(String::from),
                                        trusted
                                            .get("model")
                                            .and_then(Value::as_str)
                                            .and_then(non_empty)
                                            .map(String::from),
                                    )
                                }
                                None => (Vec::new(), None, None),
                            };
                            parts.set_app_start(branch_state::PartitionAppStart {
                                rid,
                                subscriptions: subs.clone(),
                                trace_id: tid.clone(),
                                model: mdl.clone(),
                            });
                            if let Some(meta) =
                                rec.on_app_start(rid, &app_st, bt, subs, tid, mdl)
                            {
                                out = out.with_plugin_state(TAPE_STATE_KEY, &meta);
                            }
                        }
                        "app.shutdown" => {
                            let rid = pl["runtime_id"].as_u64().unwrap_or(0);
                            rec.on_app_shutdown(rid);
                            parts.on_app_shutdown(rid);
                        }
                        kind => {
                            let part = match inp.ctx.as_deref() {
                                Some(c) => match TapePartition::from_ctx_non_default(c) {
                                    Ok(p) => p,
                                    Err(_) => return Ok(Output::default()),
                                },
                                None => None,
                            };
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
                            if let Some(ref p) = part {
                                let (new_meta, pe) = parts.record_event(p, kind, pl, &app_st);
                                part_err = pe;
                                if let Some(meta) = new_meta {
                                    out = out.with_plugin_state(TAPE_STATE_KEY, &meta);
                                }
                            } else {
                                let had_meta = rec.branch_meta().is_some();
                                rec.on_event(kind, pl, &app_st);
                                if !had_meta {
                                    if let Some(meta) = rec.branch_meta().cloned() {
                                        out = out.with_plugin_state(TAPE_STATE_KEY, &meta);
                                    }
                                }
                            }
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
                    *lock_or_recover(&err) = part_err.or_else(|| rec.error().map(str::to_owned));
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

pub(crate) fn blobs_dir(path: &Path) -> PathBuf {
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
pub(crate) struct PluginStateDelta {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) set: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) removed: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct MessagesPrefix {
    pub(crate) base: String,
    pub(crate) len: usize,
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

pub(crate) struct TapeIndex {
    pub(crate) session_id: Option<String>,
    pub(crate) known_ids: HashSet<String>,
    pub(crate) tail_id: Option<String>,
    pub(crate) max_seq: u64,
}

fn read_tape_index(path: &Path) -> Result<TapeIndex, String> {
    let mut idx =
        TapeIndex { session_id: None, known_ids: HashSet::new(), tail_id: None, max_seq: 0 };
    let mut reader =
        BufReader::with_capacity(TAPE_READ_BUF_BYTES, File::open(path).map_err(io_err(path))?);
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

pub(crate) trait TapeSink: Write + Send {
    fn seek_end(&mut self) -> std::io::Result<u64>;
    /// Discards any uncommitted buffered bytes, truncates the underlying file to `len`, and resets
    /// the write cursor to `len`.
    fn rollback(&mut self, len: u64) -> std::io::Result<()>;
    fn sync_data(&mut self) -> std::io::Result<()>;
}

impl TapeSink for File {
    fn seek_end(&mut self) -> std::io::Result<u64> {
        self.seek(SeekFrom::End(0))
    }

    fn rollback(&mut self, len: u64) -> std::io::Result<()> {
        self.set_len(len)?;
        self.seek(SeekFrom::Start(len))?;
        Ok(())
    }

    fn sync_data(&mut self) -> std::io::Result<()> {
        File::sync_data(self)
    }
}

#[cfg(test)]
struct NullSink;

#[cfg(test)]
impl Write for NullSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
impl TapeSink for NullSink {
    fn seek_end(&mut self) -> std::io::Result<u64> {
        Ok(0)
    }

    fn rollback(&mut self, _len: u64) -> std::io::Result<()> {
        Ok(())
    }

    fn sync_data(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(crate) struct WriteLineError {
    err: std::io::Error,
    pending_rollback: Option<u64>,
    rollback_err: Option<std::io::Error>,
}

impl WriteLineError {
    fn format(&self) -> String {
        match &self.rollback_err {
            Some(rb) => format!("{} (rollback failed: {rb})", self.err),
            None => self.err.to_string(),
        }
    }
}

pub(crate) fn write_line_with_rollback(
    sink: &mut dyn TapeSink,
    line: &[u8],
) -> Result<(), WriteLineError> {
    let good_len = sink.seek_end().map_err(|err| WriteLineError {
        err,
        pending_rollback: None,
        rollback_err: None,
    })?;
    if let Err(err) = sink.write_all(line).and_then(|()| sink.flush()) {
        return match sink.rollback(good_len) {
            Ok(()) => Err(WriteLineError { err, pending_rollback: None, rollback_err: None }),
            Err(rb) => {
                Err(WriteLineError { err, pending_rollback: Some(good_len), rollback_err: Some(rb) })
            }
        };
    }
    Ok(())
}

fn next_blob_tmp_path(blobs_dir: &Path, stem: &str) -> PathBuf {
    let seq = NEXT_BLOB_TMP_ID.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    blobs_dir.join(format!(".{stem}.tmp.{}.{nanos}.{seq}", std::process::id()))
}

struct TapeWriter {
    blobs_dir: PathBuf,
    file: Box<dyn TapeSink>,
    session_id: String,
    last_id: Option<String>,
    known_ids: HashSet<String>,
    next_seq: u64,
    dirty: bool,
    pending_rollback_len: Option<u64>,
    // Unredacted baselines for the active branch so unchanged keys/prefixes skip `redact_json`
    // and serialization. Reset on open (create/append/fork) and `set_branch_head` so every new
    // segment starts with a self-contained keyframe.
    last_plugin_state: Option<BTreeMap<String, Value>>,
    last_model_messages: Option<(String, Vec<Value>)>,
}

impl TapeWriter {
    fn open(p: &Path, header: Option<TapeHeader>, pid: Option<String>) -> Result<Self, String> {
        Self::open_with_index(p, header, pid, None).map(|(w, _)| w)
    }

    fn open_with_index(
        p: &Path,
        header: Option<TapeHeader>,
        pid: Option<String>,
        preloaded_index: Option<(FileStamp, TapeIndex)>,
    ) -> Result<(Self, bool), String> {
        let blobs_dir = blobs_dir(p);
        fs::create_dir_all(&blobs_dir).map_err(io_err(&blobs_dir))?;
        let (file, session_id, last_id, known_ids, next_seq, dirty, used_preloaded) =
            if let Some(mut hdr) = header {
                if let Some(par) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
                    fs::create_dir_all(par).map_err(io_err(par))?;
                }
                let sid = sess_id(hdr.session_id.as_deref(), p);
                hdr.session_id.get_or_insert_with(|| sid.clone());
                let mut file = File::create(p).map_err(io_err(p))?;
                let hdr_val = redact_json(&serde_json::to_value(&hdr).map_err(str_err)?);
                let mut line =
                    serde_json::to_string(&json!({"header": hdr_val})).map_err(str_err)?;
                line.push('\n');
                write_line_with_rollback(&mut file, line.as_bytes())
                    .map_err(|e| format!("{}: {}", p.display(), e.format()))?;
                (file, sid, hdr.parent_node_id, HashSet::new(), 0, true, false)
            } else {
                let (idx, opened_file) = match preloaded_index {
                    Some((stamp, idx)) => {
                        let file = File::options().append(true).open(p).map_err(io_err(p))?;
                        let cur = file.metadata().ok().and_then(|m| FileStamp::from_metadata(&m));
                        if cur == Some(stamp) {
                            (idx, Some(file))
                        } else {
                            (read_tape_index(p)?, None)
                        }
                    }
                    None => (read_tape_index(p)?, None),
                };
                let used_preloaded = opened_file.is_some();
                let last_id = match pid.as_deref().map(str::trim) {
                    Some("") => return Err("parent_id must not be empty".into()),
                    Some(t) if !idx.known_ids.contains(t) => {
                        return Err(format!("parent_id '{t}' not found in {}", p.display()))
                    }
                    Some(t) => Some(t.into()),
                    None => idx.tail_id,
                };
                let file = match opened_file {
                    Some(file) => file,
                    None => File::options().append(true).open(p).map_err(io_err(p))?,
                };
                (
                    file,
                    sess_id(idx.session_id.as_deref(), p),
                    last_id,
                    idx.known_ids,
                    idx.max_seq,
                    false,
                    used_preloaded,
                )
            };
        Ok((
            Self {
                blobs_dir,
                file: Box::new(file),
                session_id,
                last_id,
                known_ids,
                next_seq,
                dirty,
                pending_rollback_len: None,
                last_plugin_state: None,
                last_model_messages: None,
            },
            used_preloaded,
        ))
    }

    fn recover_pending_rollback(&mut self) -> Result<(), String> {
        let Some(good_len) = self.pending_rollback_len else {
            return Ok(());
        };
        self.file.rollback(good_len).map_err(|e| format!("tape rollback failed: {e}"))?;
        self.pending_rollback_len = None;
        Ok(())
    }

    fn flush_sync(&mut self) -> Result<(), String> {
        self.recover_pending_rollback()?;
        if !self.dirty {
            return Ok(());
        }
        self.file.flush().and_then(|()| self.file.sync_data()).map_err(str_err)?;
        self.dirty = false;
        Ok(())
    }

    /// Probes that the tape sink can allocate, flush, and sync a fresh block, then truncates back
    /// to the prior committed length. Uses newlines so even a concurrent reader or crash mid-probe
    /// sees only ignorable blank lines.
    fn probe_writable(&mut self) -> Result<(), String> {
        self.recover_pending_rollback()?;
        let good_len = self.file.seek_end().map_err(str_err)?;
        let probe_res = self
            .file
            .write_all(&[b'\n'; RECOVERY_PROBE_BYTES])
            .and_then(|()| self.file.flush())
            .and_then(|()| self.file.sync_data());
        let rollback_res = self.file.rollback(good_len);
        if rollback_res.is_err() {
            self.pending_rollback_len = Some(good_len);
            self.dirty = true;
        }
        match (probe_res, rollback_res) {
            (Ok(()), Ok(())) => {
                // Mark dirty so the truncated file length is synced on the next `flush_sync`.
                self.dirty = true;
                Ok(())
            }
            (Err(e), Ok(())) => Err(str_err(e)),
            (Err(e), Err(rb)) => Err(format!("{e} (rollback failed: {rb})")),
            (Ok(()), Err(rb)) => Err(format!("tape probe rollback failed: {rb}")),
        }
    }

    fn probe_blobs_dir(&self) -> Result<(), String> {
        fs::create_dir_all(&self.blobs_dir).map_err(io_err(&self.blobs_dir))?;
        let tmp = next_blob_tmp_path(&self.blobs_dir, "probe");
        let mut file = File::options()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(io_err(&self.blobs_dir))?;
        let res = file
            .write_all(&[b'\n'; RECOVERY_PROBE_BYTES])
            .and_then(|()| file.flush())
            .and_then(|()| file.sync_data());
        drop(file);
        let _ = fs::remove_file(&tmp);
        res.map_err(io_err(&self.blobs_dir))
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
        let expected_len = raw.len() as u64;
        let touch = File::options().write(true).open(&bp).and_then(|f| {
            if f.metadata()?.len() != expected_len {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "truncated cached tape blob",
                ));
            }
            f.set_modified(SystemTime::now())
        });
        if touch.is_err() {
            // Stage via a sibling temp file + rename without `sync_all` (unlike an fsyncing
            // atomic config write) to preserve the deferred-fsync hot path while ensuring a
            // short write never leaves a truncated `{sha}.json`.
            let tmp = next_blob_tmp_path(&self.blobs_dir, &sha);
            let open_tmp = || File::options().write(true).create_new(true).open(&tmp);
            let mut file = open_tmp()
                .or_else(|e| {
                    if e.kind() == std::io::ErrorKind::NotFound {
                        fs::create_dir_all(&self.blobs_dir)?;
                        open_tmp()
                    } else {
                        Err(e)
                    }
                })
                .map_err(io_err(&bp))?;
            let write_res = file
                .write_all(raw.as_bytes())
                .and_then(|()| file.flush())
                .and_then(|()| {
                    drop(file);
                    fs::rename(&tmp, &bp)
                });
            if let Err(err) = write_res {
                let _ = fs::remove_file(&tmp);
                return Err(io_err(&bp)(err));
            }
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
    ) -> Result<(), RecorderError> {
        self.recover_pending_rollback().map_err(RecorderError::Write)?;
        let base = if rec.kind == "turn.done" {
            format!("{}:turn-{}", self.session_id, rec.input["turn"].as_u64().unwrap_or(1))
        } else {
            format!("{}:r{}", self.session_id, rec.seq.max(self.next_seq + 1))
        };
        let (mut id, mut idx) = (base.clone(), 2u64);
        while self.known_ids.contains(&id) {
            (id, idx) = (format!("{base}.b{idx}"), idx + 1);
        }
        let enc_input = self
            .encode_input(&rec.kind, std::mem::take(&mut rec.input))
            .map_err(RecorderError::Blob)?;
        rec.input = enc_input.value;
        rec.output = self.spill_value(redact_json(&rec.output)).map_err(RecorderError::Blob)?.0;
        let (full_ps, plugin_state_delta) =
            self.encode_plugin_state(plugin_state).map_err(RecorderError::Blob)?;
        rec.plugin_state = full_ps;

        let rec_seq = rec.seq;
        let wire = WireTapeNode {
            id: Some(id.clone()),
            parent_id: self.last_id.clone(),
            record: rec,
            plugin_state_delta,
            input_messages_prefix: enc_input.messages_prefix,
        };
        let mut line =
            serde_json::to_string(&wire).map_err(|e| RecorderError::Write(str_err(e)))?;
        line.push('\n');
        if let Err(werr) = write_line_with_rollback(self.file.as_mut(), line.as_bytes()) {
            if let Some(len) = werr.pending_rollback {
                self.pending_rollback_len = Some(len);
                self.dirty = true;
            }
            return Err(RecorderError::Write(werr.format()));
        }
        self.dirty = true;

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

pub(crate) fn read_blob_bytes(tape: &Path, sha: &str) -> Result<Vec<u8>, String> {
    let sha = non_empty(sha)
        .filter(|s| !s.contains(['/', '\\', '\0']) && !s.contains(".."))
        .ok_or_else(|| format!("invalid tape blob id '{}'", sha.trim()))?;
    let fname = format!("{sha}.json");
    let primary = blobs_dir(tape).join(&fname);
    match fs::read(&primary) {
        Ok(bytes) => Ok(bytes),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound || !primary.is_file() => {
            let fallback = tape.parent().unwrap_or(Path::new(".")).join("blobs").join(fname);
            if fallback == primary {
                Err(io_err(&primary)(err))
            } else {
                fs::read(&fallback).map_err(io_err(&fallback))
            }
        }
        Err(err) => Err(io_err(&primary)(err)),
    }
}

fn read_blob(tape: &Path, sha: &str) -> Result<Value, String> {
    serde_json::from_slice(&read_blob_bytes(tape, sha)?).map_err(str_err)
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
                let items = trace_wire::extract_skill_usage_items_from_state(sk);
                if !items.is_empty() {
                    let labels: Vec<String> = items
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
