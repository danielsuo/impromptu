//! Non-destructive context deltas (`SystemCheckpointRecord`, `SystemDeltaRecord`,
//! `CompactionCheckpointRecord`, `ContextEditRecord`) and dual-consumer branch reconstruction
//! (`reconstruct_ui_transcript` vs. `reconstruct_model_context`).
//!
//! Raw `TapeRecord` entries on disk are strictly append-only and never rewritten, truncated, or
//! deleted (`INV-MP-09`). Model context assembly projects the active window from the newest
//! `CompactionCheckpointRecord` (`head` pointer), applies branch-relative `ContextEditRecord`s,
//! emits `SystemDeltaRecord`s at their exact chronological positions while keeping the leading
//! system checkpoint (and persisted UUIDv7 `provider_cache_uuid`) byte-identical at index `0`,
//! and enforces `tool_pairing_is_valid()` (`INV-MP-10`).

use crate::branch_ops::{
    apply_branch_callback_record, apply_branch_model_record, event_non_turn, event_triggers_turn,
    extract_branch_indices, parse_tape_event,
};
use crate::compact::{
    is_noop_callback_output, resolve_blob_ref, resolve_callback_output, resolve_compact_input,
    CompactInput,
};
use crate::{
    non_empty, read_compact_tape_log, CompactTapeLog, TapeLog, TapeNode, TapeRecord,
};
use impromptu_core::agent::model::{repair_unmatched_tool_calls, EventPartsExt as _};
use impromptu_core::agent::{Message, ToolCall, ToolResult, TurnState as State};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::hash::{BuildHasher as _, Hasher as _};
use std::io::Read as _;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

pub const KIND_SYSTEM_CHECKPOINT: &str = "system.checkpoint";
pub const KIND_SYSTEM_DELTA: &str = "system.delta";
pub const KIND_COMPACTION_CHECKPOINT: &str = "compaction.checkpoint";
pub const KIND_CONTEXT_EDIT: &str = "context.edit";

const SYSTEM_DELTA_PREFIX: &str = "<system_delta";
const COMPACTION_MARKER_PREFIX: &str = "[Compacted history]";

static UUID_V7_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Mints an RFC 9562 UUIDv7 string (`xxxxxxxx-xxxx-7xxx-[89ab]xxx-xxxxxxxxxxxx`) using the
/// current 48-bit Unix millisecond timestamp and OS `/dev/urandom` entropy (with atomic counter
/// fallback).
pub fn mint_uuid_v7() -> String {
    let ts_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0u64, |d| d.as_millis() as u64)
        & ((1u64 << 48) - 1);

    let mut rand_bytes = [0u8; 10];
    let urandom_ok = File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut rand_bytes))
        .is_ok();
    if !urandom_ok {
        let seq = UUID_V7_COUNTER.fetch_add(1, Ordering::Relaxed);
        let mut h = RandomState::new().build_hasher();
        h.write_u64(ts_ms);
        h.write_u64(seq);
        h.write_u32(std::process::id());
        let hi = h.finish().to_be_bytes();
        let lo = seq.to_be_bytes();
        rand_bytes[..8].copy_from_slice(&hi);
        rand_bytes[8..].copy_from_slice(&lo[..2]);
    }

    let mut b = [0u8; 16];
    b[0] = ((ts_ms >> 40) & 0xff) as u8;
    b[1] = ((ts_ms >> 32) & 0xff) as u8;
    b[2] = ((ts_ms >> 24) & 0xff) as u8;
    b[3] = ((ts_ms >> 16) & 0xff) as u8;
    b[4] = ((ts_ms >> 8) & 0xff) as u8;
    b[5] = (ts_ms & 0xff) as u8;
    b[6] = 0x70 | (rand_bytes[0] & 0x0f);
    b[7] = rand_bytes[1];
    b[8] = 0x80 | (rand_bytes[2] & 0x3f);
    b[9..16].copy_from_slice(&rand_bytes[3..10]);

    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

/// Returns `true` when `s` is a canonical lowercase/hex RFC 9562 UUIDv7 string.
pub fn is_uuid_v7(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (i, &ch) in bytes.iter().enumerate() {
        if matches!(i, 8 | 13 | 18 | 23) {
            if ch != b'-' {
                return false;
            }
        } else if !ch.is_ascii_hexdigit() {
            return false;
        }
    }
    bytes[14] == b'7' && matches!(bytes[19], b'8' | b'9' | b'a' | b'b' | b'A' | b'B')
}

/// Canonical digest of a tool declaration at a system checkpoint or delta.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolDeclDigest {
    pub name: String,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub schema: Value,
}

impl Ord for ToolDeclDigest {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (&self.name, &self.sha256).cmp(&(&other.name, &other.sha256))
    }
}

impl PartialOrd for ToolDeclDigest {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl ToolDeclDigest {
    pub fn from_value(val: &Value) -> Self {
        let name = val
            .get("name")
            .or_else(|| val.pointer("/function/name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("unnamed_tool")
            .to_string();
        let canonical = serde_json::to_vec(val).unwrap_or_default();
        let digest = hex::encode(Sha256::digest(&canonical));
        Self { name, sha256: digest, schema: Value::Null }
    }

    pub fn from_value_with_schema(val: &Value) -> Self {
        let mut out = Self::from_value(val);
        out.schema = val.clone();
        out
    }
}

/// Produces a canonically sorted list of [`ToolDeclDigest`] entries from raw tool JSON values.
pub fn canonical_tool_digests(tools: &[Value]) -> Vec<ToolDeclDigest> {
    let mut out: Vec<ToolDeclDigest> = tools.iter().map(ToolDeclDigest::from_value).collect();
    out.sort();
    out.dedup();
    out
}

/// Persisted baseline system prompt + toolset anchored at branch root or a compaction boundary.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SystemCheckpointRecord {
    pub provider_cache_uuid: String,
    pub baseline_sections: BTreeMap<String, String>,
    pub baseline_tools: Vec<ToolDeclDigest>,
}

impl SystemCheckpointRecord {
    pub fn new(
        baseline_sections: BTreeMap<String, String>,
        baseline_tools: Vec<ToolDeclDigest>,
    ) -> Self {
        let mut tools = baseline_tools;
        tools.sort();
        tools.dedup();
        Self {
            provider_cache_uuid: mint_uuid_v7(),
            baseline_sections,
            baseline_tools: tools,
        }
    }

    pub fn with_uuid(
        provider_cache_uuid: impl Into<String>,
        baseline_sections: BTreeMap<String, String>,
        mut baseline_tools: Vec<ToolDeclDigest>,
    ) -> Result<Self, String> {
        let uuid = provider_cache_uuid.into();
        if !is_uuid_v7(&uuid) {
            return Err(format!("invalid provider_cache_uuid '{uuid}': expected RFC 9562 UUIDv7"));
        }
        baseline_tools.sort();
        baseline_tools.dedup();
        Ok(Self {
            provider_cache_uuid: uuid,
            baseline_sections,
            baseline_tools,
        })
    }

    /// Renders `baseline_sections` deterministically in `BTreeMap` key order.
    pub fn render_system_prompt(&self) -> String {
        if self.baseline_sections.is_empty() {
            return String::new();
        }
        if self.baseline_sections.len() == 1 {
            if let Some(only) = self.baseline_sections.get("system") {
                return only.clone();
            }
        }
        self.baseline_sections
            .iter()
            .filter_map(|(k, v)| {
                let t = v.trim();
                (!t.is_empty()).then(|| format!("[section:{k}]\n{t}"))
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    /// Folds a [`SystemDeltaRecord`] into this checkpoint (used only when building a new
    /// [`CompactionCheckpointRecord`] at a compaction boundary; preserves `provider_cache_uuid`).
    pub fn apply_delta(&mut self, delta: &SystemDeltaRecord) {
        for (k, patch) in &delta.section_patches {
            match patch {
                Some(text) => {
                    self.baseline_sections.insert(k.clone(), text.clone());
                }
                None => {
                    self.baseline_sections.remove(k);
                }
            }
        }
        let mut by_name: BTreeMap<String, ToolDeclDigest> = self
            .baseline_tools
            .drain(..)
            .map(|t| (t.name.clone(), t))
            .collect();
        for (name, patch) in &delta.tool_patches {
            match patch {
                Some(digest) => {
                    by_name.insert(name.clone(), digest.clone());
                }
                None => {
                    by_name.remove(name);
                }
            }
        }
        self.baseline_tools = by_name.into_values().collect();
        self.baseline_tools.sort();
    }
}

/// Positional mid-branch update to system sections or tools, appended without mutating index `0`
/// so the leading KV-cached prefix remains byte-identical (`INV-MP-10`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SystemDeltaRecord {
    pub record_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub section_patches: BTreeMap<String, Option<String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tool_patches: BTreeMap<String, Option<ToolDeclDigest>>,
}

impl SystemDeltaRecord {
    pub fn is_empty(&self) -> bool {
        self.section_patches.is_empty() && self.tool_patches.is_empty()
    }

    /// Renders this delta as a deterministic positional system message at its chronological turn
    /// boundary.
    pub fn render_positional_message(&self) -> Message {
        let mut lines = vec![format!(
            "{SYSTEM_DELTA_PREFIX} record_id=\"{}\">",
            self.record_id
        )];
        for (k, v) in &self.section_patches {
            match v {
                Some(text) => lines.push(format!("[section.upsert:{k}]\n{text}")),
                None => lines.push(format!("[section.delete:{k}]")),
            }
        }
        for (k, v) in &self.tool_patches {
            match v {
                Some(d) => lines.push(format!("[tool.upsert:{k} sha256={}]", d.sha256)),
                None => lines.push(format!("[tool.delete:{k}]")),
            }
        }
        lines.push("</system_delta>".to_string());
        Message {
            role: "system".into(),
            content: lines.join("\n"),
            ..Default::default()
        }
    }
}

/// Non-destructive compaction checkpoint (`head` pointer) appended to the immutable tape.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CompactionCheckpointRecord {
    pub boundary_record_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_record_id: Option<String>,
    pub summary_message: Message,
    pub system_checkpoint: SystemCheckpointRecord,
    pub strategy: String,
    pub pre_tokens: u32,
    pub post_tokens: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextEditOp {
    Omit,
    Replace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextEditReason {
    OversizedToolOutput,
    StaleRead,
    UserPrune,
}

impl ContextEditReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OversizedToolOutput => "oversized_tool_output",
            Self::StaleRead => "stale_read",
            Self::UserPrune => "user_prune",
        }
    }
}

/// Branch-relative non-destructive edit (`omit` or `replace`) over an earlier tape record or
/// specific `ToolCall` / `ToolResult` ID (`INV-MP-09`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextEditRecord {
    pub target_record_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_call_id: Option<String>,
    pub op: ContextEditOp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacement_text: Option<String>,
    pub reason: ContextEditReason,
}

impl ContextEditRecord {
    pub fn validate(&self) -> Result<(), String> {
        if self.target_record_id.trim().is_empty() {
            return Err("context edit target_record_id must not be empty".into());
        }
        if let Some(cid) = &self.target_call_id {
            if cid.trim().is_empty() {
                return Err("context edit target_call_id must not be empty when set".into());
            }
        }
        Ok(())
    }

    pub fn effective_stub_text(&self) -> String {
        match (self.op, self.replacement_text.as_deref()) {
            (ContextEditOp::Omit, _) => format!("[omitted: {}]", self.reason.as_str()),
            (ContextEditOp::Replace, Some(txt)) => txt.to_string(),
            (ContextEditOp::Replace, None) => format!("[replaced: {}]", self.reason.as_str()),
        }
    }
}

/// Verifies that no `ToolResult` is orphaned at index `0` or after a non-calling message, and no
/// `ToolCall` message is left without its immediately following `ToolResult`.
pub fn tool_pairing_is_valid(msgs: &[Message]) -> bool {
    for (i, m) in msgs.iter().enumerate() {
        if !m.results.is_empty() && (i == 0 || msgs[i - 1].calls.is_empty()) {
            return false;
        }
        if !m.calls.is_empty() && msgs.get(i + 1).is_none_or(|n| n.results.is_empty()) {
            return false;
        }
    }
    true
}

/// Ensures compacted/reconstructed non-system messages never begin with a `"model"` turn.
pub fn ensure_leading_user_turn(msgs: &mut Vec<Message>) {
    if let Some(idx) = msgs.iter().position(|m| m.role != "system") {
        if msgs[idx].role == "model" {
            msgs.insert(
                idx,
                Message::user(format!("{COMPACTION_MARKER_PREFIX} (resumed before model turn)")),
            );
        }
    }
}

/// Builds a [`TapeRecord`] wrapping [`SystemCheckpointRecord`].
pub fn system_checkpoint_record(seq: u64, ts_ms: u64, ckpt: &SystemCheckpointRecord) -> TapeRecord {
    TapeRecord {
        seq,
        ts_ms,
        kind: KIND_SYSTEM_CHECKPOINT.to_string(),
        input: json!({ "provider_cache_uuid": ckpt.provider_cache_uuid }),
        output: serde_json::to_value(ckpt).unwrap_or(Value::Null),
        duration_ms: 0,
        model: None,
        plugin_state: BTreeMap::new(),
    }
}

/// Builds a [`TapeRecord`] wrapping [`SystemDeltaRecord`].
pub fn system_delta_record(seq: u64, ts_ms: u64, delta: &SystemDeltaRecord) -> TapeRecord {
    TapeRecord {
        seq,
        ts_ms,
        kind: KIND_SYSTEM_DELTA.to_string(),
        input: json!({ "record_id": delta.record_id, "parent_id": delta.parent_id }),
        output: serde_json::to_value(delta).unwrap_or(Value::Null),
        duration_ms: 0,
        model: None,
        plugin_state: BTreeMap::new(),
    }
}

/// Builds a [`TapeRecord`] wrapping [`CompactionCheckpointRecord`].
pub fn compaction_checkpoint_record(
    seq: u64,
    ts_ms: u64,
    ckpt: &CompactionCheckpointRecord,
) -> TapeRecord {
    TapeRecord {
        seq,
        ts_ms,
        kind: KIND_COMPACTION_CHECKPOINT.to_string(),
        input: json!({
            "boundary_record_id": ckpt.boundary_record_id,
            "head_record_id": ckpt.head_record_id,
            "strategy": ckpt.strategy,
        }),
        output: serde_json::to_value(ckpt).unwrap_or(Value::Null),
        duration_ms: 0,
        model: None,
        plugin_state: BTreeMap::new(),
    }
}

/// Builds a [`TapeRecord`] wrapping [`ContextEditRecord`].
pub fn context_edit_record(seq: u64, ts_ms: u64, edit: &ContextEditRecord) -> TapeRecord {
    TapeRecord {
        seq,
        ts_ms,
        kind: KIND_CONTEXT_EDIT.to_string(),
        input: json!({
            "target_record_id": edit.target_record_id,
            "target_call_id": edit.target_call_id,
            "op": edit.op,
        }),
        output: serde_json::to_value(edit).unwrap_or(Value::Null),
        duration_ms: 0,
        model: None,
        plugin_state: BTreeMap::new(),
    }
}

/// Attempts to decode a `compaction.done` event payload carrying checkpoint metadata into a
/// [`CompactionCheckpointRecord`]. Returns `Ok(None)` when `payload` is a legacy summary-only
/// `compaction.done` signal without `boundary_record_id` / `checkpoint`.
pub fn parse_compaction_checkpoint_from_done_payload(
    payload: &Value,
    fallback_system_checkpoint: Option<&SystemCheckpointRecord>,
) -> Result<Option<CompactionCheckpointRecord>, String> {
    let raw = payload.get("checkpoint").unwrap_or(payload);
    let Some(boundary) = raw
        .get("boundary_record_id")
        .and_then(Value::as_str)
        .and_then(non_empty)
    else {
        return Ok(None);
    };
    let head_record_id = raw
        .get("head_record_id")
        .and_then(Value::as_str)
        .and_then(non_empty)
        .map(String::from);
    let summary_message = if let Some(msg_v) = raw.get("summary_message") {
        Message::deserialize(msg_v)
            .map_err(|e| format!("invalid compaction.done summary_message: {e}"))?
    } else if let Some(txt) = raw.get("summary_text").and_then(Value::as_str) {
        Message::user(txt)
    } else {
        return Err("compaction.done checkpoint missing summary_message".into());
    };
    let system_checkpoint = if let Some(sc_v) = raw.get("system_checkpoint") {
        SystemCheckpointRecord::deserialize(sc_v)
            .map_err(|e| format!("invalid compaction.done system_checkpoint: {e}"))?
    } else if let Some(fb) = fallback_system_checkpoint {
        fb.clone()
    } else {
        let mut sections = BTreeMap::new();
        if let Some(obj) = raw.get("system_sections").and_then(Value::as_object) {
            for (k, v) in obj {
                if let Some(s) = v.as_str() {
                    sections.insert(k.clone(), s.to_string());
                }
            }
        }
        let tools = raw
            .get("tool_digests")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| serde_json::from_value::<ToolDeclDigest>(v.clone()).ok())
                    .collect()
            })
            .unwrap_or_default();
        SystemCheckpointRecord::new(sections, tools)
    };
    let strategy = raw
        .get("strategy")
        .and_then(Value::as_str)
        .unwrap_or("cache_preserving")
        .to_string();
    let pre_tokens = raw.get("pre_tokens").and_then(Value::as_u64).unwrap_or(0) as u32;
    let post_tokens = raw.get("post_tokens").and_then(Value::as_u64).unwrap_or(0) as u32;
    Ok(Some(CompactionCheckpointRecord {
        boundary_record_id: boundary.to_string(),
        head_record_id,
        summary_message,
        system_checkpoint,
        strategy,
        pre_tokens,
        post_tokens,
    }))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiCompactionBadge {
    pub checkpoint_node_id: Option<String>,
    pub boundary_record_id: String,
    pub head_record_id: Option<String>,
    pub strategy: String,
    pub pre_tokens: u32,
    pub post_tokens: u32,
}

#[derive(Debug, Clone, Default)]
pub struct UiTranscript {
    pub session_id: String,
    pub branch_id: String,
    pub state: State,
    pub system_checkpoint: Option<SystemCheckpointRecord>,
    pub system_deltas: Vec<SystemDeltaRecord>,
    pub compaction_badges: Vec<UiCompactionBadge>,
    pub context_edits: Vec<ContextEditRecord>,
}

#[derive(Debug, Clone, Default)]
pub struct ModelContext {
    pub session_id: String,
    pub branch_id: String,
    pub provider_cache_uuid: String,
    pub system_checkpoint: SystemCheckpointRecord,
    pub boundary_record_id: Option<String>,
    pub active_head_record_id: Option<String>,
    pub messages: Vec<Message>,
    pub applied_edits: Vec<ContextEditRecord>,
    pub state: State,
}

impl ModelContext {
    pub fn tool_pairing_is_valid(&self) -> bool {
        tool_pairing_is_valid(&self.messages)
    }
}

fn default_system_checkpoint_from_header(log: &TapeLog) -> SystemCheckpointRecord {
    let mut sections = BTreeMap::new();
    if let Some(init) = log.header.init_state.as_ref() {
        let trimmed = init.system_prompt.trim();
        if !trimmed.is_empty() {
            sections.insert("system".to_string(), trimmed.to_string());
        }
    }
    let tools = canonical_tool_digests(&log.header.base_tools);
    SystemCheckpointRecord::new(sections, tools)
}

fn synthesize_branch_base_state(log: &TapeLog, pt: Option<&Path>) -> State {
    let mut state = log.header.init_state.clone().unwrap_or_default();
    if let Some(parent_tape) = log.header.parent_tape.as_deref() {
        let parent_path = if parent_tape.is_absolute() {
            parent_tape.to_path_buf()
        } else if let Some(base) = pt.and_then(Path::parent) {
            base.join(parent_tape)
        } else {
            parent_tape.to_path_buf()
        };
        if state.messages.is_empty() {
            if let Ok(parent) =
                crate::branch_ops::reconstruct_branch_from_path(&parent_path, log.header.parent_node_id.as_deref())
            {
                state.messages = parent.state.messages;
                if state.turns == 0 {
                    state.turns = parent.state.turns;
                }
                for (k, v) in parent.state.plugin_state {
                    state.plugin_state.entry(k).or_insert(v);
                }
            }
        }
    }
    state
}

fn resolve_record_input<'a>(
    tape: Option<&Path>,
    node: &'a TapeNode,
    raw_in: Option<&'a CompactInput>,
    input_cache: &'a mut HashMap<String, CompactInput>,
) -> Result<CompactInput, String> {
    if let (Some(pt), Some(ci)) = (tape, raw_in) {
        return resolve_compact_input(pt, ci, input_cache).cloned();
    }
    if let Some(pt) = tape {
        let mut bcache = HashMap::new();
        let resolved = resolve_blob_ref(pt, &node.record.input, &mut bcache)?;
        serde_json::from_value(resolved.clone()).map_err(|e| format!("decode compact input: {e}"))
    } else {
        serde_json::from_value(node.record.input.clone())
            .map_err(|e| format!("decode compact input: {e}"))
    }
}

fn resolve_record_output<'a>(
    tape: Option<&Path>,
    slot: &'a mut Value,
    blob_cache: &'a mut HashMap<String, Value>,
) -> Result<&'a Value, String> {
    if let Some(pt) = tape {
        resolve_blob_ref(pt, slot, blob_cache)
    } else {
        Ok(slot)
    }
}

fn flush_ui_turn_msg(state: &mut State, pending: &mut Option<Message>, seen_cfg: bool) {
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

fn flush_tools_to_vec(msgs: &mut Vec<Message>, trs: &mut Vec<ToolResult>) {
    if !trs.is_empty() {
        msgs.push(Message {
            role: "user".into(),
            results: std::mem::take(trs),
            ..Default::default()
        });
    }
}

/// Reconstructs the lossless UI transcript for `branch_tip_id` (ignoring `CompactionCheckpointRecord`
/// and `ContextEditRecord` pruning so UI & audit always observe full raw history, `INV-MP-09`).
pub fn reconstruct_ui_transcript(
    path: &Path,
    branch_tip_id: Option<&str>,
) -> Result<UiTranscript, String> {
    let compact = read_compact_tape_log(path)?;
    reconstruct_ui_transcript_inner(Some(path), compact, branch_tip_id)
}

/// Reconstructs the lossless UI transcript directly from an in-memory [`TapeLog`].
pub fn reconstruct_ui_transcript_from_log(
    log: &TapeLog,
    branch_tip_id: Option<&str>,
) -> Result<UiTranscript, String> {
    let compact = CompactTapeLog {
        log: log.clone(),
        inputs: Vec::new(),
        plugin_states: Vec::new(),
        stamp: None,
    };
    reconstruct_ui_transcript_inner(None, compact, branch_tip_id)
}

fn reconstruct_ui_transcript_inner(
    tape: Option<&Path>,
    mut compact: CompactTapeLog,
    branch_tip_id: Option<&str>,
) -> Result<UiTranscript, String> {
    let branch_idx = extract_branch_indices(&compact.log, branch_tip_id)?;
    let scope = match tape {
        Some(pt) => crate::branch_state::branch_scope_from_compact(&compact, pt, &branch_idx),
        None => crate::TapeBranchScope::new(
            compact
                .log
                .header
                .session_id
                .as_deref()
                .unwrap_or("tape"),
            compact
                .log
                .header
                .branch_id
                .as_deref()
                .unwrap_or(crate::DEFAULT_TAPE_BRANCH_ID),
        ),
    };

    let mut state = synthesize_branch_base_state(&compact.log, tape);
    let mut out = UiTranscript {
        session_id: scope.session_id,
        branch_id: scope.branch_id,
        ..Default::default()
    };

    let mut pending_calls: Vec<ToolCall> = Vec::new();
    let mut pending_tools: Vec<ToolResult> = Vec::new();
    let mut pending_turn_msg: Option<Message> = None;
    let mut seen_turn_config = false;
    let mut input_cache: HashMap<String, CompactInput> = HashMap::new();
    let mut blob_cache: HashMap<String, Value> = HashMap::new();
    let mut cb_out_cache: HashMap<String, Value> = HashMap::new();

    for &i in &branch_idx {
        let raw_in = compact.inputs.get(i).cloned();
        let node_id = compact.log.nodes[i].id.clone();
        let kind = compact.log.nodes[i].record.kind.clone();
        match kind.as_str() {
            KIND_SYSTEM_CHECKPOINT => {
                let out_v = resolve_record_output(
                    tape,
                    &mut compact.log.nodes[i].record.output,
                    &mut blob_cache,
                )?;
                if let Ok(sc) = SystemCheckpointRecord::deserialize(out_v) {
                    let rendered = sc.render_system_prompt();
                    if state.system_prompt.trim().is_empty() && !rendered.is_empty() {
                        state.system_prompt = rendered;
                    }
                    out.system_checkpoint = Some(sc);
                }
            }
            KIND_SYSTEM_DELTA => {
                let out_v = resolve_record_output(
                    tape,
                    &mut compact.log.nodes[i].record.output,
                    &mut blob_cache,
                )?;
                if let Ok(delta) = SystemDeltaRecord::deserialize(out_v) {
                    out.system_deltas.push(delta);
                }
            }
            KIND_COMPACTION_CHECKPOINT => {
                let out_v = resolve_record_output(
                    tape,
                    &mut compact.log.nodes[i].record.output,
                    &mut blob_cache,
                )?;
                if let Ok(ckpt) = CompactionCheckpointRecord::deserialize(out_v) {
                    out.compaction_badges.push(UiCompactionBadge {
                        checkpoint_node_id: node_id,
                        boundary_record_id: ckpt.boundary_record_id,
                        head_record_id: ckpt.head_record_id,
                        strategy: ckpt.strategy,
                        pre_tokens: ckpt.pre_tokens,
                        post_tokens: ckpt.post_tokens,
                    });
                }
            }
            KIND_CONTEXT_EDIT => {
                let out_v = resolve_record_output(
                    tape,
                    &mut compact.log.nodes[i].record.output,
                    &mut blob_cache,
                )?;
                if let Ok(edit) = ContextEditRecord::deserialize(out_v) {
                    out.context_edits.push(edit);
                }
            }
            "event" => {
                let inp = resolve_record_input(
                    tape,
                    &compact.log.nodes[i],
                    raw_in.as_ref(),
                    &mut input_cache,
                )?;
                let out_v = resolve_record_output(
                    tape,
                    &mut compact.log.nodes[i].record.output,
                    &mut blob_cache,
                )?;
                if inp.mid_turn {
                    if let Ok(ev) = parse_tape_event(out_v) {
                        if ev.kind == "steer" && !event_non_turn(&ev) {
                            let txt = ev.payload["text"].as_str().unwrap_or("").trim();
                            if !txt.is_empty() {
                                flush_ui_turn_msg(&mut state, &mut pending_turn_msg, seen_turn_config);
                                flush_tools_to_vec(
                                    Arc::make_mut(&mut state.messages),
                                    &mut pending_tools,
                                );
                                Arc::make_mut(&mut state.messages)
                                    .push(Message { parts: ev.parts(), ..Message::user(txt) });
                            }
                        }
                    }
                } else if out_v["kind"] != "shutdown" {
                    if let Ok(ev) = parse_tape_event(out_v) {
                        let txt = ev.payload["text"].as_str().unwrap_or("").trim().to_string();
                        if event_triggers_turn(&ev) && !txt.is_empty() {
                            if seen_turn_config
                                || !pending_tools.is_empty()
                                || !pending_calls.is_empty()
                            {
                                flush_ui_turn_msg(&mut state, &mut pending_turn_msg, seen_turn_config);
                                flush_tools_to_vec(
                                    Arc::make_mut(&mut state.messages),
                                    &mut pending_tools,
                                );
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
                let out_v = resolve_record_output(
                    tape,
                    &mut compact.log.nodes[i].record.output,
                    &mut blob_cache,
                )?;
                if let Some(p) = out_v["prompt"].as_str() {
                    state.system_prompt = p.to_string();
                }
                seen_turn_config = true;
            }
            "model" => {
                let out_v = resolve_record_output(
                    tape,
                    &mut compact.log.nodes[i].record.output,
                    &mut blob_cache,
                )?;
                flush_ui_turn_msg(&mut state, &mut pending_turn_msg, seen_turn_config);
                flush_tools_to_vec(Arc::make_mut(&mut state.messages), &mut pending_tools);
                pending_calls.clear();
                apply_branch_model_record(&mut state, out_v, &mut pending_calls);
            }
            "tool" => {
                let out_v = resolve_record_output(
                    tape,
                    &mut compact.log.nodes[i].record.output,
                    &mut blob_cache,
                )?;
                flush_ui_turn_msg(&mut state, &mut pending_turn_msg, seen_turn_config);
                if let Ok(tr) = ToolResult::deserialize(out_v) {
                    pending_calls.retain(|c| c.id != tr.id);
                    pending_tools.push(tr);
                }
            }
            "callback" => {
                if raw_in.as_ref().is_some_and(|r| r.blob.is_none() && r.kind.as_deref() == Some("app.start")) {
                    continue;
                }
                let inp = resolve_record_input(
                    tape,
                    &compact.log.nodes[i],
                    raw_in.as_ref(),
                    &mut input_cache,
                )?;
                if inp.kind.as_deref() == Some("app.start") {
                    continue;
                }
                let out_v = match tape {
                    Some(pt) => resolve_callback_output(
                        pt,
                        &mut compact.log.nodes[i].record.output,
                        true,
                        &mut cb_out_cache,
                    )?,
                    None => &compact.log.nodes[i].record.output,
                };
                if is_noop_callback_output(out_v) {
                    continue;
                }
                if inp.kind.as_deref() != Some("turn.start") {
                    flush_ui_turn_msg(&mut state, &mut pending_turn_msg, seen_turn_config);
                }
                apply_branch_callback_record(
                    &mut state,
                    &inp,
                    out_v,
                    &mut pending_calls,
                    &mut pending_tools,
                );
            }
            "turn.done" => {
                let inp = resolve_record_input(
                    tape,
                    &compact.log.nodes[i],
                    raw_in.as_ref(),
                    &mut input_cache,
                )?;
                flush_ui_turn_msg(&mut state, &mut pending_turn_msg, seen_turn_config);
                flush_tools_to_vec(Arc::make_mut(&mut state.messages), &mut pending_tools);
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
                    let out_v = resolve_record_output(
                        tape,
                        &mut compact.log.nodes[i].record.output,
                        &mut blob_cache,
                    )?;
                    if let Some(reply) = out_v["reply"].as_str().filter(|s| !s.is_empty()) {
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
    flush_ui_turn_msg(&mut state, &mut pending_turn_msg, seen_turn_config);
    flush_tools_to_vec(Arc::make_mut(&mut state.messages), &mut pending_tools);
    let _ = repair_unmatched_tool_calls(Arc::make_mut(&mut state.messages), "interrupted");
    out.state = state;
    Ok(out)
}

/// Reconstructs the model-facing context window for `branch_tip_id`:
/// 1. Projects from the newest [`CompactionCheckpointRecord`] `H` (or root [`SystemCheckpointRecord`]).
/// 2. Hoists `H.system_checkpoint` (with `provider_cache_uuid`) strictly to index `0`, followed by
///    `H.summary_message` if present.
/// 3. Scans `[H.head_record_id .. branch_tip]` (or `[0..tip]`), applying branch-relative newest-wins
///    [`ContextEditRecord`]s (`omit` / `replace`) while preserving `ToolCall`/`ToolResult` pairing.
/// 4. Emits [`SystemDeltaRecord`]s inline at their exact chronological position so earlier prefix
///    messages `[0..k]` stay byte-identical.
/// 5. Runs [`ensure_leading_user_turn`] and asserts [`tool_pairing_is_valid`].
pub fn reconstruct_model_context(
    path: &Path,
    branch_tip_id: Option<&str>,
) -> Result<ModelContext, String> {
    let compact = read_compact_tape_log(path)?;
    reconstruct_model_context_inner(Some(path), compact, branch_tip_id)
}

/// Reconstructs the model-facing context window directly from an in-memory [`TapeLog`].
pub fn reconstruct_model_context_from_log(
    log: &TapeLog,
    branch_tip_id: Option<&str>,
) -> Result<ModelContext, String> {
    let compact = CompactTapeLog {
        log: log.clone(),
        inputs: Vec::new(),
        plugin_states: Vec::new(),
        stamp: None,
    };
    reconstruct_model_context_inner(None, compact, branch_tip_id)
}

fn find_branch_pos_by_id(nodes: &[TapeNode], branch_idx: &[usize], id: &str) -> Option<usize> {
    branch_idx
        .iter()
        .position(|&idx| nodes[idx].id.as_deref() == Some(id))
}

fn apply_edit_to_tool_result(tr: &mut ToolResult, edit: &ContextEditRecord) {
    let stub = edit.effective_stub_text();
    tr.output = Ok(stub);
    tr.parts.clear();
}

fn select_winning_tool_edit<'a>(
    node_id: Option<&str>,
    call_id: &str,
    call_level_edits: &HashMap<(&str, &str), (usize, &'a ContextEditRecord)>,
    node_level_edits: &HashMap<&str, (usize, &'a ContextEditRecord)>,
) -> Option<&'a ContextEditRecord> {
    let nid = node_id?;
    let call_hit = call_level_edits.get(&(nid, call_id)).copied();
    let node_hit = node_level_edits.get(nid).copied();
    match (call_hit, node_hit) {
        (Some((cpos, cedit)), Some((npos, nedit))) => {
            if npos > cpos {
                Some(nedit)
            } else {
                Some(cedit)
            }
        }
        (Some((_, cedit)), None) => Some(cedit),
        (None, Some((_, nedit))) => Some(nedit),
        (None, None) => None,
    }
}

fn reconstruct_model_context_inner(
    tape: Option<&Path>,
    mut compact: CompactTapeLog,
    branch_tip_id: Option<&str>,
) -> Result<ModelContext, String> {
    let branch_idx = extract_branch_indices(&compact.log, branch_tip_id)?;
    let scope = match tape {
        Some(pt) => crate::branch_state::branch_scope_from_compact(&compact, pt, &branch_idx),
        None => crate::TapeBranchScope::new(
            compact
                .log
                .header
                .session_id
                .as_deref()
                .unwrap_or("tape"),
            compact
                .log
                .header
                .branch_id
                .as_deref()
                .unwrap_or(crate::DEFAULT_TAPE_BRANCH_ID),
        ),
    };

    let mut blob_cache: HashMap<String, Value> = HashMap::new();
    let mut input_cache: HashMap<String, CompactInput> = HashMap::new();
    let mut cb_out_cache: HashMap<String, Value> = HashMap::new();

    // Locate newest CompactionCheckpointRecord and root SystemCheckpointRecord on this branch.
    let mut newest_compaction: Option<(usize, CompactionCheckpointRecord)> = None;
    let mut root_sys_ckpt: Option<(usize, SystemCheckpointRecord)> = None;
    for (pos, &idx) in branch_idx.iter().enumerate() {
        let kind = compact.log.nodes[idx].record.kind.as_str();
        if kind == KIND_COMPACTION_CHECKPOINT {
            let out_v = resolve_record_output(
                tape,
                &mut compact.log.nodes[idx].record.output,
                &mut blob_cache,
            )?;
            let ckpt = CompactionCheckpointRecord::deserialize(out_v)
                .map_err(|e| format!("invalid compaction.checkpoint record: {e}"))?;
            newest_compaction = Some((pos, ckpt));
        } else if kind == KIND_SYSTEM_CHECKPOINT && root_sys_ckpt.is_none() {
            let out_v = resolve_record_output(
                tape,
                &mut compact.log.nodes[idx].record.output,
                &mut blob_cache,
            )?;
            let sc = SystemCheckpointRecord::deserialize(out_v)
                .map_err(|e| format!("invalid system.checkpoint record: {e}"))?;
            root_sys_ckpt = Some((pos, sc));
        }
    }

    let mut state = synthesize_branch_base_state(&compact.log, tape);
    let mut boundary_record_id: Option<String> = None;
    let mut active_head_record_id: Option<String> = None;
    let mut summary_message: Option<Message> = None;
    let mut boundary_pos: Option<usize> = None;

    let (active_sys_ckpt, has_explicit_sys_ckpt, scan_start_pos) =
        if let Some((ckpt_pos, ckpt)) = newest_compaction {
            let bpos = find_branch_pos_by_id(&compact.log.nodes, &branch_idx, &ckpt.boundary_record_id)
                .ok_or_else(|| {
                    format!(
                        "compaction.checkpoint boundary_record_id '{}' not found on branch",
                        ckpt.boundary_record_id
                    )
                })?;
            let start_pos = if let Some(ref hid) = ckpt.head_record_id {
                let hpos = find_branch_pos_by_id(&compact.log.nodes, &branch_idx, hid)
                    .ok_or_else(|| {
                        format!("compaction.checkpoint head_record_id '{hid}' not found on branch")
                    })?;
                if hpos <= bpos {
                    return Err(format!(
                        "compaction.checkpoint head_record_id '{hid}' is not after boundary '{}'",
                        ckpt.boundary_record_id
                    ));
                }
                hpos
            } else {
                // No explicit head pointer (compacted up to tip when recorded): resume after
                // boundary while skipping the checkpoint node itself.
                bpos.max(ckpt_pos) + 1
            };
            boundary_pos = Some(bpos);
            boundary_record_id = Some(ckpt.boundary_record_id);
            active_head_record_id = ckpt.head_record_id.or_else(|| {
                branch_idx
                    .get(start_pos)
                    .and_then(|&idx| compact.log.nodes[idx].id.clone())
            });
            summary_message = Some(ckpt.summary_message);
            (ckpt.system_checkpoint, true, start_pos)
        } else if let Some((_pos, sc)) = root_sys_ckpt {
            (sc, true, 0)
        } else {
            (default_system_checkpoint_from_header(&compact.log), false, 0)
        };

    // Pass 1 over active window: collect branch-relative ContextEditRecords (latest edit per
    // `(target_record_id, target_call_id)` wins within this branch, ordered deterministically).
    let mut edits_by_key: HashMap<(String, Option<String>), (usize, ContextEditRecord)> =
        HashMap::new();
    let start_clamped = scan_start_pos.min(branch_idx.len());
    for (rel_pos, &idx) in branch_idx[start_clamped..].iter().enumerate() {
        let abs_pos = start_clamped + rel_pos;
        if compact.log.nodes[idx].record.kind == KIND_CONTEXT_EDIT {
            let out_v = resolve_record_output(
                tape,
                &mut compact.log.nodes[idx].record.output,
                &mut blob_cache,
            )?;
            let edit = ContextEditRecord::deserialize(out_v)
                .map_err(|e| format!("invalid context.edit record: {e}"))?;
            edit.validate()?;
            edits_by_key.insert(
                (edit.target_record_id.clone(), edit.target_call_id.clone()),
                (abs_pos, edit),
            );
        }
    }
    let mut ordered_edits: Vec<(usize, ContextEditRecord)> = edits_by_key.into_values().collect();
    ordered_edits.sort_by_key(|(pos, _)| *pos);
    let applied_edits: Vec<ContextEditRecord> =
        ordered_edits.iter().map(|(_, e)| e.clone()).collect();

    // Build lookup maps preserving chronological `abs_pos` for O(1) edit resolution in pass 2.
    let mut node_level_edits: HashMap<&str, (usize, &ContextEditRecord)> = HashMap::new();
    let mut call_level_edits: HashMap<(&str, &str), (usize, &ContextEditRecord)> = HashMap::new();
    for (abs_pos, edit) in &ordered_edits {
        if let Some(cid) = edit.target_call_id.as_deref() {
            call_level_edits.insert((edit.target_record_id.as_str(), cid), (*abs_pos, edit));
        } else {
            node_level_edits.insert(edit.target_record_id.as_str(), (*abs_pos, edit));
        }
    }

    // Track omitted model-call pairs when a model message with `calls` is omitted whole-node.
    let mut omitted_call_ids: HashSet<String> = HashSet::new();

    // Assemble index 0 system checkpoint (+ optional compaction summary).
    let mut msgs: Vec<Message> = Vec::new();
    let rendered_sys = active_sys_ckpt.render_system_prompt();
    if !rendered_sys.is_empty() || has_explicit_sys_ckpt {
        state.system_prompt = rendered_sys.clone();
        if !rendered_sys.is_empty() {
            msgs.push(Message {
                role: "system".into(),
                content: rendered_sys,
                ..Default::default()
            });
        }
    }
    if let Some(sum) = summary_message {
        msgs.push(sum);
    }

    // Pass 2: fold active window `[scan_start_pos .. branch_tip]`.
    let mut pending_calls: Vec<ToolCall> = Vec::new();
    let mut pending_tools: Vec<ToolResult> = Vec::new();
    let mut pending_turn_msg: Option<Message> = None;
    let mut seen_turn_config = false;
    let mut deferred_deltas: Vec<Message> = Vec::new();

    let flush_active_turn_msg = |msgs: &mut Vec<Message>,
                                 state: &mut State,
                                 pending: &mut Option<Message>,
                                 seen_cfg: bool| {
        if seen_cfg {
            if let Some(user_msg) = pending.take() {
                if !has_explicit_sys_ckpt {
                    let sys = state.system_prompt.trim().to_string();
                    if !sys.is_empty() {
                        if let Some(m) = msgs.first_mut().filter(|m| m.role == "system") {
                            m.content = sys;
                        } else {
                            msgs.insert(0, Message { role: "system".into(), ..Message::user(sys) });
                        }
                    }
                }
                msgs.push(user_msg);
            }
        }
    };

    let flush_tools_and_deltas = |msgs: &mut Vec<Message>,
                                  pending_tools: &mut Vec<ToolResult>,
                                  deferred_deltas: &mut Vec<Message>| {
        flush_tools_to_vec(msgs, pending_tools);
        if !deferred_deltas.is_empty() {
            msgs.append(deferred_deltas);
        }
    };

    for (rel_pos, &i) in branch_idx[scan_start_pos.min(branch_idx.len())..]
        .iter()
        .enumerate()
    {
        let abs_pos = scan_start_pos + rel_pos;
        if boundary_pos.is_some_and(|bp| abs_pos <= bp) {
            continue;
        }
        let raw_in = compact.inputs.get(i).cloned();
        let node_id = compact.log.nodes[i].id.clone();
        let kind = compact.log.nodes[i].record.kind.clone();
        match kind.as_str() {
            KIND_SYSTEM_CHECKPOINT | KIND_COMPACTION_CHECKPOINT | KIND_CONTEXT_EDIT => continue,
            KIND_SYSTEM_DELTA => {
                let out_v = resolve_record_output(
                    tape,
                    &mut compact.log.nodes[i].record.output,
                    &mut blob_cache,
                )?;
                let delta = SystemDeltaRecord::deserialize(out_v)
                    .map_err(|e| format!("invalid system.delta record: {e}"))?;
                if !delta.is_empty() {
                    flush_active_turn_msg(
                        &mut msgs,
                        &mut state,
                        &mut pending_turn_msg,
                        seen_turn_config,
                    );
                    let delta_msg = delta.render_positional_message();
                    if pending_calls.is_empty() && pending_tools.is_empty() {
                        msgs.push(delta_msg);
                    } else {
                        deferred_deltas.push(delta_msg);
                    }
                }
            }
            "event" => {
                let inp = resolve_record_input(
                    tape,
                    &compact.log.nodes[i],
                    raw_in.as_ref(),
                    &mut input_cache,
                )?;
                let out_v = resolve_record_output(
                    tape,
                    &mut compact.log.nodes[i].record.output,
                    &mut blob_cache,
                )?;
                let edit = node_id
                    .as_deref()
                    .and_then(|nid| node_level_edits.get(nid).map(|(_, e)| *e));
                if inp.mid_turn {
                    if let Ok(ev) = parse_tape_event(out_v) {
                        if ev.kind == "steer" && !event_non_turn(&ev) {
                            let txt = ev.payload["text"].as_str().unwrap_or("").trim();
                            if !txt.is_empty() {
                                flush_active_turn_msg(
                                    &mut msgs,
                                    &mut state,
                                    &mut pending_turn_msg,
                                    seen_turn_config,
                                );
                                flush_tools_and_deltas(
                                    &mut msgs,
                                    &mut pending_tools,
                                    &mut deferred_deltas,
                                );
                                match edit.map(|e| e.op) {
                                    Some(ContextEditOp::Omit) => {}
                                    Some(ContextEditOp::Replace) => {
                                        let rep = edit.unwrap().effective_stub_text();
                                        msgs.push(Message::user(rep));
                                    }
                                    None => {
                                        msgs.push(Message { parts: ev.parts(), ..Message::user(txt) });
                                    }
                                }
                            }
                        }
                    }
                } else if out_v["kind"] != "shutdown" {
                    if let Ok(ev) = parse_tape_event(out_v) {
                        let txt = ev.payload["text"].as_str().unwrap_or("").trim().to_string();
                        if event_triggers_turn(&ev) && !txt.is_empty() {
                            if seen_turn_config
                                || !pending_tools.is_empty()
                                || !pending_calls.is_empty()
                            {
                                flush_active_turn_msg(
                                    &mut msgs,
                                    &mut state,
                                    &mut pending_turn_msg,
                                    seen_turn_config,
                                );
                                flush_tools_and_deltas(
                                    &mut msgs,
                                    &mut pending_tools,
                                    &mut deferred_deltas,
                                );
                                if !pending_calls.is_empty() {
                                    let _ = repair_unmatched_tool_calls(&mut msgs, "interrupted");
                                    pending_calls.clear();
                                }
                                seen_turn_config = false;
                            }
                            pending_turn_msg = match edit.map(|e| e.op) {
                                Some(ContextEditOp::Omit) => None,
                                Some(ContextEditOp::Replace) => {
                                    Some(Message::user(edit.unwrap().effective_stub_text()))
                                }
                                None => Some(Message { parts: ev.parts(), ..Message::user(txt) }),
                            };
                        }
                    }
                }
            }
            "config" => {
                let out_v = resolve_record_output(
                    tape,
                    &mut compact.log.nodes[i].record.output,
                    &mut blob_cache,
                )?;
                if !has_explicit_sys_ckpt {
                    if let Some(p) = out_v["prompt"].as_str() {
                        state.system_prompt = p.to_string();
                    }
                }
                seen_turn_config = true;
            }
            "model" => {
                let out_v = resolve_record_output(
                    tape,
                    &mut compact.log.nodes[i].record.output,
                    &mut blob_cache,
                )?;
                flush_active_turn_msg(&mut msgs, &mut state, &mut pending_turn_msg, seen_turn_config);
                flush_tools_and_deltas(&mut msgs, &mut pending_tools, &mut deferred_deltas);
                pending_calls.clear();

                let mut tmp_state = State {
                    plugin_state: state.plugin_state.clone(),
                    ..Default::default()
                };
                apply_branch_model_record(&mut tmp_state, out_v, &mut pending_calls);
                let Some(mut m) = tmp_state.messages.last().cloned() else {
                    continue;
                };
                let edit = node_id
                    .as_deref()
                    .and_then(|nid| node_level_edits.get(nid).map(|(_, e)| *e));
                match edit.map(|e| e.op) {
                    Some(ContextEditOp::Omit) => {
                        if m.calls.is_empty() {
                            continue;
                        }
                        // Whole-message omit of a model message that issued tool calls must omit
                        // the paired ToolResults as well to preserve `tool_pairing_is_valid()`.
                        for c in &m.calls {
                            omitted_call_ids.insert(c.id.clone());
                        }
                        pending_calls.clear();
                        continue;
                    }
                    Some(ContextEditOp::Replace) => {
                        m.content = edit.unwrap().effective_stub_text();
                    }
                    None => {}
                }
                msgs.push(m);
            }
            "tool" => {
                let out_v = resolve_record_output(
                    tape,
                    &mut compact.log.nodes[i].record.output,
                    &mut blob_cache,
                )?;
                flush_active_turn_msg(&mut msgs, &mut state, &mut pending_turn_msg, seen_turn_config);
                if let Ok(mut tr) = ToolResult::deserialize(out_v) {
                    pending_calls.retain(|c| c.id != tr.id);
                    if omitted_call_ids.contains(&tr.id) {
                        if pending_calls.is_empty() && !deferred_deltas.is_empty() {
                            msgs.append(&mut deferred_deltas);
                        }
                        continue;
                    }
                    if let Some(edit) = select_winning_tool_edit(
                        node_id.as_deref(),
                        tr.id.as_str(),
                        &call_level_edits,
                        &node_level_edits,
                    ) {
                        apply_edit_to_tool_result(&mut tr, edit);
                    }
                    pending_tools.push(tr);
                    if pending_calls.is_empty() {
                        flush_tools_and_deltas(
                            &mut msgs,
                            &mut pending_tools,
                            &mut deferred_deltas,
                        );
                    }
                }
            }
            "callback" => {
                if raw_in.as_ref().is_some_and(|r| r.blob.is_none() && r.kind.as_deref() == Some("app.start")) {
                    continue;
                }
                let inp = resolve_record_input(
                    tape,
                    &compact.log.nodes[i],
                    raw_in.as_ref(),
                    &mut input_cache,
                )?;
                if inp.kind.as_deref() == Some("app.start") {
                    continue;
                }
                let out_v = match tape {
                    Some(pt) => resolve_callback_output(
                        pt,
                        &mut compact.log.nodes[i].record.output,
                        true,
                        &mut cb_out_cache,
                    )?,
                    None => &compact.log.nodes[i].record.output,
                };
                if is_noop_callback_output(out_v) {
                    continue;
                }
                if inp.kind.as_deref() != Some("turn.start") {
                    flush_active_turn_msg(
                        &mut msgs,
                        &mut state,
                        &mut pending_turn_msg,
                        seen_turn_config,
                    );
                }
                let mut tmp_state = State {
                    messages: Arc::new(msgs),
                    plugin_state: state.plugin_state.clone(),
                    system_prompt: state.system_prompt.clone(),
                    ..Default::default()
                };
                apply_branch_callback_record(
                    &mut tmp_state,
                    &inp,
                    out_v,
                    &mut pending_calls,
                    &mut pending_tools,
                );
                msgs = Arc::try_unwrap(tmp_state.messages).unwrap_or_else(|a| (*a).clone());
                state.plugin_state = tmp_state.plugin_state;
            }
            "turn.done" => {
                let inp = resolve_record_input(
                    tape,
                    &compact.log.nodes[i],
                    raw_in.as_ref(),
                    &mut input_cache,
                )?;
                flush_active_turn_msg(&mut msgs, &mut state, &mut pending_turn_msg, seen_turn_config);
                flush_tools_and_deltas(&mut msgs, &mut pending_tools, &mut deferred_deltas);
                let st = inp.status.as_deref();
                if !pending_calls.is_empty() {
                    let _ = repair_unmatched_tool_calls(&mut msgs, st.unwrap_or("interrupted"));
                    pending_calls.clear();
                }
                if st != Some("preempted") && (st != Some("denied") || seen_turn_config) {
                    state.turns += 1;
                }
                if matches!(st, Some("error" | "denied" | "preempted"))
                    && (st != Some("denied") || seen_turn_config)
                {
                    let out_v = resolve_record_output(
                        tape,
                        &mut compact.log.nodes[i].record.output,
                        &mut blob_cache,
                    )?;
                    if let Some(reply) = out_v["reply"].as_str().filter(|s| !s.is_empty()) {
                        let mut m = Message::user(reply);
                        m.role = "model".into();
                        msgs.push(m);
                    }
                }
                pending_turn_msg = None;
                seen_turn_config = false;
            }
            _ => {}
        }
    }

    flush_active_turn_msg(&mut msgs, &mut state, &mut pending_turn_msg, seen_turn_config);
    flush_tools_and_deltas(&mut msgs, &mut pending_tools, &mut deferred_deltas);
    let _ = repair_unmatched_tool_calls(&mut msgs, "interrupted");
    ensure_leading_user_turn(&mut msgs);
    if !tool_pairing_is_valid(&msgs) {
        return Err("reconstructed model context violated tool_pairing_is_valid()".into());
    }
    state.messages = Arc::new(msgs.clone());
    Ok(ModelContext {
        session_id: scope.session_id,
        branch_id: scope.branch_id,
        provider_cache_uuid: active_sys_ckpt.provider_cache_uuid.clone(),
        system_checkpoint: active_sys_ckpt,
        boundary_record_id,
        active_head_record_id,
        messages: msgs,
        applied_edits,
        state,
    })
}

/// Validates and aligns a candidate `boundary_record_id` backward on `branch_tip_id` so it never
/// splits a `model` tool-call message from its following `tool` result(s), returning
/// `(aligned_boundary_record_id, head_record_id)`.
pub fn align_compaction_boundary_on_log(
    log: &TapeLog,
    branch_tip_id: Option<&str>,
    candidate_boundary_id: &str,
) -> Result<(String, Option<String>), String> {
    let branch_idx = extract_branch_indices(log, branch_tip_id)?;
    let mut pos = find_branch_pos_by_id(&log.nodes, &branch_idx, candidate_boundary_id)
        .ok_or_else(|| format!("candidate boundary '{candidate_boundary_id}' not found on branch"))?;

    // Check whether pos sits in the middle of an open ToolCall -> ToolResult run by checking
    // whether the next non-metadata node after `pos` is `"tool"` (or `pos` itself is `"model"`
    // with calls followed by `"tool"`).
    loop {
        let cur = &log.nodes[branch_idx[pos]].record;
        let next_non_meta = branch_idx[pos + 1..]
            .iter()
            .copied()
            .find(|&idx| {
                !matches!(
                    log.nodes[idx].record.kind.as_str(),
                    KIND_CONTEXT_EDIT | KIND_COMPACTION_CHECKPOINT | KIND_SYSTEM_DELTA
                )
            })
            .map(|idx| log.nodes[idx].record.kind.as_str());
        let splits_tool_pair = (cur.kind == "model" && next_non_meta == Some("tool"))
            || (cur.kind == "tool" && next_non_meta == Some("tool"));
        if !splits_tool_pair || pos == 0 {
            break;
        }
        pos -= 1;
    }

    let aligned_id = log.nodes[branch_idx[pos]]
        .id
        .clone()
        .ok_or_else(|| "aligned boundary tape node missing id".to_string())?;
    let head_id = branch_idx[pos + 1..]
        .iter()
        .copied()
        .find(|&idx| log.nodes[idx].record.kind != KIND_COMPACTION_CHECKPOINT)
        .and_then(|idx| log.nodes[idx].id.clone());
    Ok((aligned_id, head_id))
}

/// Folds all [`SystemDeltaRecord`]s on `branch_tip_id` up through `boundary_record_id` onto the
/// active [`SystemCheckpointRecord`], preserving `provider_cache_uuid`.
pub fn fold_system_checkpoint_through(
    log: &TapeLog,
    branch_tip_id: Option<&str>,
    boundary_record_id: &str,
) -> Result<SystemCheckpointRecord, String> {
    let branch_idx = extract_branch_indices(log, branch_tip_id)?;
    let bpos = find_branch_pos_by_id(&log.nodes, &branch_idx, boundary_record_id)
        .ok_or_else(|| format!("boundary_record_id '{boundary_record_id}' not found on branch"))?;
    let mut active = default_system_checkpoint_from_header(log);
    let mut start = 0usize;
    for (pos, &idx) in branch_idx[..=bpos].iter().enumerate() {
        let rec = &log.nodes[idx].record;
        if rec.kind == KIND_COMPACTION_CHECKPOINT {
            let ckpt = CompactionCheckpointRecord::deserialize(&rec.output)
                .map_err(|e| format!("invalid compaction.checkpoint record: {e}"))?;
            active = ckpt.system_checkpoint;
            start = pos + 1;
        } else if rec.kind == KIND_SYSTEM_CHECKPOINT {
            active = SystemCheckpointRecord::deserialize(&rec.output)
                .map_err(|e| format!("invalid system.checkpoint record: {e}"))?;
            start = pos + 1;
        }
    }
    for &idx in &branch_idx[start..=bpos] {
        let rec = &log.nodes[idx].record;
        if rec.kind == KIND_SYSTEM_DELTA {
            let delta = SystemDeltaRecord::deserialize(&rec.output)
                .map_err(|e| format!("invalid system.delta record: {e}"))?;
            active.apply_delta(&delta);
        }
    }
    Ok(active)
}
