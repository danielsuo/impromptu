//! Committed-turn tape verification and partitioned [`ForkPrefixSnapshot`] persistence.
//!
//! Default primary `personal` turns (including loopback PostgreSQL with `origin_remote = true` and
//! `origin_profile = "personal"`) retain the flat `fork_prefixes/<trunk>/` layout and host tape
//! paths. Non-default (shared, non-primary, or non-default-ACL) partitions write snapshots under
//! `fork_prefixes/<store_alias>/<trust_tier>/<acl_hash>/<trunk>/` and persist strictly validated
//! partition-relative keys in `last_committed_{tape_path,prefix_path}` (never raw host paths).

use super::{
    agent_principal, fork_parent_of_actor, LocalTapeSession, VerifiedCheckpoint,
    COMMITTED_META_KEYS, COMPACTION_STATE_KEY, ENV_FORK_OF, ENV_FORK_PREFIX_PATH, ENV_FORK_TURN_ID,
    FORK_PREFIX_DIR, FORK_PREFIX_SNAPSHOT_VERSION, MAX_FORK_PREFIX_SNAPSHOT_BYTES,
    MAX_RETAINED_SNAPSHOTS, META_FORKED_FROM_TURN_ID, META_LAST_COMMITTED_PREFIX_PATH,
    META_LAST_COMMITTED_SESSION_ID, META_LAST_COMMITTED_TAPE_PATH, META_LAST_COMMITTED_TURN_ID,
    META_LAST_TURN_STATUS, META_SESSION_ID, TAPE_SCAN_CHUNK_BYTES, TAPE_SCAN_MAX_BYTES,
    TAPE_STATE_KEY,
};
use crate::actors::{actor_get, actor_patch_meta, strip_agent_prefix, Actor};
use crate::checkpoint::{
    sanitize_partition_tape_key, validate_partition_relative_key, CheckpointPartition,
};
use crate::process::opt_trimmed as trimmed;
use crate::local_io::{state_dir, write_file_atomic_mode};
use impromptu_core::pkg::runtime::trace_id;
use impromptu_core::Context;
use impromptu_core::state::Caller;
use impromptu_core::state::{StoreBackend};
use impromptu_core::agent::model::read_turn_state;
use impromptu_core::agent::{Message, TurnDirective, TurnMutation, TurnState};
use impromptu_core::tool::{ContextToolExt, TrustedConfig};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::ops::ControlFlow;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

fn is_inside_partition_layout(path: &Path) -> bool {
    let segs: Vec<&str> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => s.to_str(),
            _ => None,
        })
        .collect();
    segs.windows(4).any(|w| {
        w[0] == "partitions"
            && matches!(w[2], TrustedConfig::TRUST_TIER_OWNER | TrustedConfig::TRUST_TIER_SHARED)
    })
}

pub(super) fn derive_state_root_from_tape_path(tape: &Path) -> Option<PathBuf> {
    fn dir_name(p: &Path) -> Option<&str> {
        p.file_name().and_then(|s| s.to_str())
    }
    if is_inside_partition_layout(tape) {
        return None;
    }
    let parent = tape.parent()?;
    let root = if matches!(dir_name(parent), Some("tapes" | "trajectories")) {
        parent.parent()
    } else {
        let grand = parent.parent()?;
        (dir_name(grand) == Some("trajectories")).then(|| grand.parent()).flatten()
    };
    root.filter(|p| !p.as_os_str().is_empty()).map(Path::to_path_buf)
}

pub fn derive_state_home_from_tape_path(tape: &Path) -> Option<PathBuf> {
    let imp = derive_state_root_from_tape_path(tape)?;
    (imp.file_name().and_then(|s| s.to_str()) == Some("impromptu"))
        .then(|| imp.parent().filter(|p| !p.as_os_str().is_empty()).map(Path::to_path_buf))
        .flatten()
}

pub(crate) fn resolve_partition_state_root(
    explicit: Option<&Path>,
    spawn_state_dir: Option<&Path>,
) -> PathBuf {
    if let Some(p) = explicit.filter(|p| !p.as_os_str().is_empty()) {
        return p.to_path_buf();
    }
    if let Some(sd) = spawn_state_dir.filter(|p| !p.as_os_str().is_empty()) {
        // Production assembly sets `SpawnConfig.state_dir` to `<state_dir>/agents` while `tape`
        // writes partitioned tapes under `<state_dir>/partitions/`; step up to `impromptu/`.
        if sd.file_name().and_then(|s| s.to_str()) == Some("agents") {
            if let Some(parent) = sd
                .parent()
                .filter(|p| p.file_name().and_then(|s| s.to_str()) == Some("impromptu"))
            {
                return parent.to_path_buf();
            }
        }
        return sd.to_path_buf();
    }
    state_dir()
}

/// Returns `<state_root>/fork_prefixes/<store_alias>/<trust_tier>/<acl_hash>` after validating
/// every partition segment via [`TrustedConfig::validate_partition`].
pub fn fork_prefix_partition_dir(
    state_root: &Path,
    partition: &CheckpointPartition,
) -> Result<PathBuf, String> {
    let (alias, tier, acl) = TrustedConfig::validate_partition(
        &partition.store_alias,
        &partition.trust_tier,
        &partition.acl_hash,
    )?;
    Ok(state_root.join(FORK_PREFIX_DIR).join(alias).join(tier).join(acl))
}

fn sanitize_partition_prefix_key(raw: &str, part: &CheckpointPartition) -> Option<String> {
    let rel = validate_partition_relative_key(raw).ok()?;
    if rel.starts_with("partitions/") {
        return None;
    }
    if let Some(rest) = rel.strip_prefix("fork_prefixes/") {
        let prefix = format!("{}/", part.key());
        let inner = rest.strip_prefix(&prefix)?;
        return validate_partition_relative_key(inner).ok();
    }
    Some(rel)
}

fn resolve_confined_file(root: &Path, rel_key: &str) -> Result<PathBuf, String> {
    let rel = validate_partition_relative_key(rel_key)?;
    let canon_root =
        std::fs::canonicalize(root).map_err(|e| format!("partition root unavailable: {e}"))?;
    let mut cur = canon_root.clone();
    let segs: Vec<&str> = rel.split('/').collect();
    for (idx, seg) in segs.iter().enumerate() {
        cur.push(seg);
        let lm = std::fs::symlink_metadata(&cur)
            .map_err(|e| format!("stat partition entry failed: {e}"))?;
        let ft = lm.file_type();
        if ft.is_symlink() {
            return Err("partition entry must not be a symlink".into());
        }
        if idx + 1 < segs.len() {
            if !ft.is_dir() {
                return Err("partition parent entry is not a directory".into());
            }
        } else if !ft.is_file() {
            return Err("partition entry is not a regular file".into());
        }
    }
    let canon = std::fs::canonicalize(&cur)
        .map_err(|e| format!("canonicalize partition entry failed: {e}"))?;
    if !canon.starts_with(&canon_root) {
        return Err("partition entry escapes partition root".into());
    }
    Ok(canon)
}

/// Resolves a stored partition-relative tape key strictly inside
/// `<state_root>/partitions/<store_alias>/<trust_tier>/<acl_hash>/`, rejecting absolute paths,
/// `..`, `\`, NUL, wrong-partition prefixes, and symlinks.
pub fn resolve_partition_tape_path(
    state_root: &Path,
    partition: &CheckpointPartition,
    raw_key: &str,
) -> Result<PathBuf, String> {
    let rel = sanitize_partition_tape_key(raw_key, partition)
        .ok_or_else(|| "invalid partition-relative tape key".to_string())?;
    let root = partition.dir(state_root)?;
    resolve_confined_file(&root, &rel)
}

/// Resolves a stored partition-relative prefix-snapshot key strictly inside
/// `<state_root>/fork_prefixes/<store_alias>/<trust_tier>/<acl_hash>/`, rejecting absolute paths,
/// `..`, `\`, NUL, wrong-partition prefixes, and symlinks.
pub fn resolve_partition_prefix_path(
    state_root: &Path,
    partition: &CheckpointPartition,
    raw_key: &str,
) -> Result<PathBuf, String> {
    let rel = sanitize_partition_prefix_key(raw_key, partition)
        .ok_or_else(|| "invalid partition-relative prefix key".to_string())?;
    let root = fork_prefix_partition_dir(state_root, partition)?;
    resolve_confined_file(&root, &rel)
}

fn relativize_local_input_under(root: &Path, raw: &str) -> Option<String> {
    if raw.contains('\0') || raw.contains('\\') || raw.contains("..") {
        return None;
    }
    let p = Path::new(raw);
    if !p.is_absolute() {
        return None;
    }
    let canon_root = std::fs::canonicalize(root).ok()?;
    let lm = std::fs::symlink_metadata(p).ok()?;
    if lm.file_type().is_symlink() || !lm.file_type().is_file() {
        return None;
    }
    let canon = std::fs::canonicalize(p).ok()?;
    let rel = canon.strip_prefix(&canon_root).ok()?.to_str()?;
    let valid = validate_partition_relative_key(rel).ok()?;
    resolve_confined_file(&canon_root, &valid).ok()?;
    Some(valid)
}

pub(super) fn normalize_checkpoint_tape_input(
    raw: &str,
    part: &CheckpointPartition,
    state_root: &Path,
) -> Option<String> {
    if let Some(rel) = sanitize_partition_tape_key(raw, part) {
        return Some(rel);
    }
    let root = part.dir(state_root).ok()?;
    relativize_local_input_under(&root, raw)
}

fn normalize_checkpoint_prefix_input(
    raw: &str,
    part: &CheckpointPartition,
    state_root: &Path,
) -> Option<String> {
    if let Some(rel) = sanitize_partition_prefix_key(raw, part) {
        return Some(rel);
    }
    let root = fork_prefix_partition_dir(state_root, part).ok()?;
    relativize_local_input_under(&root, raw)
}

fn path_has_partition_prefix_segment(path: &Path, part: &CheckpointPartition) -> bool {
    let segs: Vec<&str> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => s.to_str(),
            _ => None,
        })
        .collect();
    segs.windows(4).any(|w| {
        w[0] == FORK_PREFIX_DIR
            && w[1] == part.store_alias
            && w[2] == part.trust_tier
            && w[3] == part.acl_hash
    })
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct PartitionCheckpointCtx<'a> {
    pub partition: &'a CheckpointPartition,
    pub state_root: &'a Path,
}

#[derive(Clone, Debug, Default)]
pub struct TurnCheckpoint {
    pub status: Option<String>,
    pub turn: Option<u64>,
    pub session_id: Option<String>,
    pub tape_path: Option<String>,
    /// Retained for caller compatibility; never used as a tape node ID.
    pub trace_id: Option<String>,
    pub prefix_path: Option<String>,
}

pub(crate) fn extract_turn_tape_pointers(
    ctx: Option<&Context>,
) -> (Option<String>, Option<String>, Option<String>) {
    let Some(c) = ctx else { return (None, None, None) };
    let ts = read_turn_state(c);
    let tape = ts.plugin_state.get(TAPE_STATE_KEY);
    (
        tape.and_then(|v| trimmed(v.get("session_id").and_then(Value::as_str))),
        tape.and_then(|v| trimmed(v.get("path").and_then(Value::as_str))),
        trace_id(&c.trusted()).and_then(|s| trimmed(Some(s))),
    )
}

pub(crate) fn extract_turn_tape_parent_node(ctx: Option<&Context>) -> Option<String> {
    read_turn_state(ctx?)
        .plugin_state
        .get(TAPE_STATE_KEY)
        .and_then(|v| trimmed(v.get("parent_node_id").and_then(Value::as_str)))
}

fn meta_str(actor: &Actor, key: &str) -> Option<String> {
    trimmed(actor.meta.get(key).and_then(Value::as_str))
}

fn session_id_from_turn_id(turn_id: &str) -> Option<&str> {
    let (sid, rest) = turn_id.rsplit_once(":turn-")?;
    let sid = sid.trim();
    (!sid.is_empty() && rest.as_bytes().first().is_some_and(u8::is_ascii_digit)).then_some(sid)
}

#[derive(Deserialize)]
struct TapeHeaderMeta {
    #[serde(default)]
    session_id: Option<String>,
}

#[derive(Deserialize)]
struct TapeHeaderLine {
    #[serde(default)]
    header: Option<TapeHeaderMeta>,
}

#[derive(Deserialize)]
struct TapeInputProbe {
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    turn: Option<u64>,
    #[serde(default)]
    status: Option<String>,
}

#[derive(Deserialize)]
struct TapeLineProbe {
    #[serde(default)]
    header: Option<TapeHeaderMeta>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    input: Option<TapeInputProbe>,
    #[serde(default)]
    turn: Option<u64>,
}

impl TapeLineProbe {
    fn is_completed_turn_done(&self) -> bool {
        self.header.is_none()
            && self.kind.as_deref() == Some("turn.done")
            && self.input.as_ref().and_then(|i| i.status.as_deref()) == Some("completed")
    }
}

fn open_tape_with_header(path: &Path) -> Option<(std::fs::File, u64, Option<String>)> {
    let mut file = std::fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }
    let len = meta.len();
    let mut line = Vec::new();
    {
        let mut reader = BufReader::new((&mut file).take(TAPE_SCAN_MAX_BYTES + 1));
        loop {
            line.clear();
            if reader.read_until(b'\n', &mut line).ok()? == 0 {
                return None;
            }
            if line.len() as u64 > TAPE_SCAN_MAX_BYTES {
                return None;
            }
            if !line.iter().all(u8::is_ascii_whitespace) {
                break;
            }
        }
    }
    let parsed: TapeHeaderLine = serde_json::from_slice(&line).ok()?;
    let hdr_sid = parsed.header.and_then(|h| trimmed(h.session_id.as_deref()));
    Some((file, len, hdr_sid))
}

/// Scans non-empty UTF-8 JSONL lines backwards from EOF within [`TAPE_SCAN_MAX_BYTES`],
/// skipping any partial leading line when the scan stops before byte 0.
fn scan_tape_lines_rev<T>(
    file: &mut std::fs::File,
    len: u64,
    mut visit: impl FnMut(&str) -> ControlFlow<Option<T>>,
) -> Option<T> {
    let mut run = |bytes: &[u8]| -> ControlFlow<Option<T>> {
        let Ok(text) = std::str::from_utf8(bytes) else { return ControlFlow::Continue(()) };
        let line = text.trim();
        if line.is_empty() {
            ControlFlow::Continue(())
        } else {
            visit(line)
        }
    };
    let join_carry = |prefix: &[u8], carry: &mut Vec<Vec<u8>>| -> Vec<u8> {
        let total = prefix.len() + carry.iter().map(Vec::len).sum::<usize>();
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(prefix);
        for part in carry.drain(..).rev() {
            out.extend_from_slice(&part);
        }
        out
    };
    let floor = len.saturating_sub(TAPE_SCAN_MAX_BYTES);
    let mut pos = len;
    let mut carry: Vec<Vec<u8>> = Vec::new();
    let mut chunk = vec![0u8; TAPE_SCAN_CHUNK_BYTES];
    while pos > floor {
        let step = (pos - floor).min(TAPE_SCAN_CHUNK_BYTES as u64) as usize;
        pos -= step as u64;
        file.seek(SeekFrom::Start(pos)).ok()?;
        let buf = &mut chunk[..step];
        file.read_exact(buf).ok()?;
        let mut end = buf.len();
        while let Some(nl) = buf[..end].iter().rposition(|&b| b == b'\n') {
            let tail = &buf[nl + 1..end];
            let flow = if carry.is_empty() {
                run(tail)
            } else {
                let full = join_carry(tail, &mut carry);
                run(&full)
            };
            if let ControlFlow::Break(res) = flow {
                return res;
            }
            end = nl;
        }
        if end > 0 {
            carry.push(buf[..end].to_vec());
        }
    }
    if pos == 0 && !carry.is_empty() {
        let full = join_carry(&[], &mut carry);
        if let ControlFlow::Break(res) = run(&full) {
            return res;
        }
    }
    None
}

fn resolve_committed_turn_in_tape(
    path: &Path,
    turn: Option<u64>,
    expected_session: Option<&str>,
) -> Option<(String, Option<String>)> {
    let turn = turn.filter(|&n| n > 0)?;
    let (mut file, len, hdr_sid) = open_tape_with_header(path)?;
    if let (Some(exp), Some(ref actual)) = (expected_session, &hdr_sid) {
        if exp != actual {
            return None;
        }
    }
    let id = scan_tape_lines_rev(&mut file, len, |line| {
        if !line.contains("\"turn.done\"")
            && !line.contains("\"turn.start\"")
            && !line.contains("\"step.start\"")
        {
            return ControlFlow::Continue(());
        }
        let Ok(probe) = serde_json::from_str::<TapeLineProbe>(line) else {
            return ControlFlow::Continue(());
        };
        if probe.header.is_some() {
            return ControlFlow::Continue(());
        }
        match probe.kind.as_deref() {
            Some("turn.done") => {
                let rec_turn = probe.input.as_ref().and_then(|i| i.turn).or(probe.turn);
                let id = (rec_turn == Some(turn) && probe.is_completed_turn_done())
                    .then(|| trimmed(probe.id.as_deref()))
                    .flatten();
                ControlFlow::Break(id)
            }
            Some("callback") => {
                // Stop before reusing a prior branch's `turn.done` when a rewound/replayed
                // turn with the same number has started but not yet flushed its `turn.done`.
                let started_same_turn = probe.input.as_ref().is_some_and(|i| {
                    matches!(i.kind.as_deref(), Some("turn.start" | "step.start"))
                        && i.turn == Some(turn)
                });
                if started_same_turn {
                    ControlFlow::Break(None)
                } else {
                    ControlFlow::Continue(())
                }
            }
            _ => ControlFlow::Continue(()),
        }
    })?;
    Some((id, hdr_sid))
}

fn tape_contains_completed_turn_node(file: &mut std::fs::File, len: u64, node_id: &str) -> bool {
    let Ok(needle) = serde_json::to_string(node_id) else { return false };
    scan_tape_lines_rev(file, len, |line| {
        if !line.contains(&needle) || !line.contains("\"id\"") {
            return ControlFlow::Continue(());
        }
        let Ok(probe) = serde_json::from_str::<TapeLineProbe>(line) else {
            return ControlFlow::Continue(());
        };
        if probe.header.is_none() && trimmed(probe.id.as_deref()).as_deref() == Some(node_id) {
            return ControlFlow::Break(Some(probe.is_completed_turn_done()));
        }
        ControlFlow::Continue(())
    })
    .unwrap_or(false)
}

pub(super) fn verify_committed_checkpoint(
    trunk: &Actor,
    local: Option<&LocalTapeSession>,
    pctx: Option<PartitionCheckpointCtx<'_>>,
) -> Option<VerifiedCheckpoint> {
    let turn_id = meta_str(trunk, META_LAST_COMMITTED_TURN_ID)?;
    if turn_id.contains('\0') {
        return None;
    }
    let raw_tape = trunk.meta.get(META_LAST_COMMITTED_TAPE_PATH)?.as_str()?;
    let (tape_key, resolved_tape, prefix_path) = match pctx {
        Some(pc) => {
            let key = sanitize_partition_tape_key(raw_tape, pc.partition)?;
            let fs_tape = resolve_partition_tape_path(pc.state_root, pc.partition, raw_tape).ok()?;
            let pp = match trunk.meta.get(META_LAST_COMMITTED_PREFIX_PATH) {
                None | Some(Value::Null) => None,
                Some(Value::String(raw_pp)) => {
                    let fs_pp =
                        resolve_partition_prefix_path(pc.state_root, pc.partition, raw_pp).ok()?;
                    Some(fs_pp.to_string_lossy().into_owned())
                }
                Some(_) => return None,
            };
            (key, fs_tape, pp)
        }
        None => {
            let tp = trimmed(Some(raw_tape))?;
            let pp = meta_str(trunk, META_LAST_COMMITTED_PREFIX_PATH)
                .filter(|p| Path::new(p).is_file());
            (tp.clone(), PathBuf::from(tp), pp)
        }
    };
    let resolved_tape_str = resolved_tape.to_string_lossy().into_owned();
    if let Some(lp) = local.and_then(|l| l.tape_path.as_deref()) {
        let local_matches = match pctx {
            Some(pc) => {
                normalize_checkpoint_tape_input(lp, pc.partition, pc.state_root).as_deref()
                    == Some(tape_key.as_str())
            }
            None => lp == tape_key,
        };
        if !local_matches {
            return None;
        }
    }
    let meta_sid = meta_str(trunk, META_SESSION_ID);
    let meta_csid = meta_str(trunk, META_LAST_COMMITTED_SESSION_ID);
    let local_sid = local.and_then(|l| l.session_id.as_deref());
    let active_sid = local_sid.or(meta_sid.as_deref());
    if let Some(act) = active_sid {
        if meta_csid.as_deref().is_some_and(|c| c != act) {
            return None;
        }
    }
    if let (Some(ls), Some(ms)) = (local_sid, meta_sid.as_deref()) {
        if ls != ms && meta_csid.as_deref() != Some(ls) {
            return None;
        }
    }
    let (mut file, len, hdr_sid) = open_tape_with_header(&resolved_tape)?;
    if let Some(ref hs) = hdr_sid {
        if active_sid.is_some_and(|a| a != hs) || meta_csid.as_deref().is_some_and(|c| c != hs) {
            return None;
        }
    }
    let session_id = meta_csid
        .or(hdr_sid)
        .or_else(|| session_id_from_turn_id(&turn_id).map(str::to_string))
        .or_else(|| meta_sid.clone());
    if let Some(act) = active_sid {
        if session_id.as_deref() != Some(act) {
            return None;
        }
    }
    tape_contains_completed_turn_node(&mut file, len, &turn_id).then_some(VerifiedCheckpoint {
        turn_id,
        tape_path: resolved_tape_str,
        tape_key,
        prefix_path,
        session_id,
    })
}

/// Resolves the exact flushed, completed `turn.done` `TapeNode.id` from `cp.tape_path`
/// (preserving `.b2` branch suffixes and custom IDs). Never falls back to `trace_id` or a
/// synthetic ID.
pub fn resolve_committed_turn_id(cp: &TurnCheckpoint) -> Option<String> {
    if cp.status.as_deref() != Some("completed") {
        return None;
    }
    let tp = trimmed(cp.tape_path.as_deref())?;
    let sid = trimmed(cp.session_id.as_deref());
    resolve_committed_turn_in_tape(Path::new(&tp), cp.turn, sid.as_deref()).map(|(id, _)| id)
}

pub fn record_actor_turn_checkpoint(
    store: &dyn StoreBackend,
    actor_id: &str,
    cp: &TurnCheckpoint,
) -> Result<bool, String> {
    record_actor_turn_checkpoint_inner(store, actor_id, cp, None, None, |_, _| {
        trimmed(cp.prefix_path.as_deref())
    })
}

/// Records an actor turn checkpoint for a non-default [`CheckpointPartition`], storing strictly
/// validated partition-relative keys in `last_committed_{tape_path,prefix_path}` (never raw host
/// paths).
pub fn record_actor_turn_checkpoint_for_partition(
    store: &dyn StoreBackend,
    actor_id: &str,
    cp: &TurnCheckpoint,
    partition: &CheckpointPartition,
    state_root: &Path,
) -> Result<bool, String> {
    TrustedConfig::validate_partition(
        &partition.store_alias,
        &partition.trust_tier,
        &partition.acl_hash,
    )?;
    let pctx = PartitionCheckpointCtx { partition, state_root };
    record_actor_turn_checkpoint_inner(store, actor_id, cp, None, Some(pctx), |_, _| {
        cp.prefix_path.as_deref().map(str::to_string)
    })
}

pub(crate) fn record_actor_turn_checkpoint_inner(
    store: &dyn StoreBackend,
    actor_id: &str,
    cp: &TurnCheckpoint,
    expected_resume_head: Option<&str>,
    pctx: Option<PartitionCheckpointCtx<'_>>,
    make_prefix: impl FnOnce(&str, &str) -> Option<String>,
) -> Result<bool, String> {
    let bare = strip_agent_prefix(actor_id).trim();
    let Some(ex) = actor_get(store, bare)? else { return Ok(false) };
    let cp_sid = trimmed(cp.session_id.as_deref());
    let (cp_tp, cp_tp_rejected) = match (cp.tape_path.as_deref(), pctx) {
        (Some(raw), Some(pc)) => {
            let norm = normalize_checkpoint_tape_input(raw, pc.partition, pc.state_root);
            let rejected = norm.is_none() && !raw.trim().is_empty();
            (norm, rejected)
        }
        (raw, None) => (trimmed(raw), false),
        (None, Some(_)) => (None, false),
    };
    let prev_sid = meta_str(&ex, META_SESSION_ID);
    let prev_csid = meta_str(&ex, META_LAST_COMMITTED_SESSION_ID);
    let prev_tp = match pctx {
        Some(pc) => ex
            .meta
            .get(META_LAST_COMMITTED_TAPE_PATH)
            .and_then(Value::as_str)
            .and_then(|raw| sanitize_partition_tape_key(raw, pc.partition)),
        None => meta_str(&ex, META_LAST_COMMITTED_TAPE_PATH),
    };
    let prev_tid = meta_str(&ex, META_LAST_COMMITTED_TURN_ID);
    let has_prev_committed = COMMITTED_META_KEYS.iter().any(|k| ex.meta.get(*k).is_some());

    let sid_changed = cp_sid.as_deref().is_some_and(|s| {
        prev_sid.as_deref().is_some_and(|p| p != s)
            || prev_csid.as_deref().is_some_and(|p| p != s)
    });
    let tp_changed =
        cp_tp_rejected || cp_tp.as_deref().is_some_and(|tp| prev_tp.as_deref().is_some_and(|p| p != tp));
    let head_changed = expected_resume_head
        .and_then(|h| trimmed(Some(h)))
        .is_some_and(|h| prev_tid.as_deref() != Some(h.as_str()));
    let active_sid = cp_sid.clone().or_else(|| prev_sid.clone());
    let eff_tp = if sid_changed || tp_changed {
        cp_tp.clone()
    } else {
        cp_tp.clone().or(prev_tp)
    };

    let mut patches: Vec<(String, Option<Value>)> = Vec::new();
    if let Some(ref s) = cp_sid {
        if prev_sid.as_deref() != Some(s.as_str()) {
            patches.push((META_SESSION_ID.into(), Some(json!(s))));
        }
    }
    if let Some(st) = trimmed(cp.status.as_deref()) {
        patches.push((META_LAST_TURN_STATUS.into(), Some(json!(st))));
    }

    let resolved = (cp.status.as_deref() == Some("completed"))
        .then(|| {
            let stored_key = eff_tp.as_deref()?;
            let fs_path = match pctx {
                Some(pc) => {
                    resolve_partition_tape_path(pc.state_root, pc.partition, stored_key).ok()?
                }
                None => PathBuf::from(stored_key),
            };
            let (tid, hdr_sid) =
                resolve_committed_turn_in_tape(&fs_path, cp.turn, active_sid.as_deref())?;
            Some((tid, stored_key.to_string(), fs_path, active_sid.clone().or(hdr_sid)))
        })
        .flatten();

    if let Some((tid, stored_key, fs_path, csid)) = resolved {
        let fs_str = fs_path.to_string_lossy();
        let raw_prefix = make_prefix(&tid, &fs_str);
        let prefix_path = match (raw_prefix, pctx) {
            (Some(rp), Some(pc)) => {
                normalize_checkpoint_prefix_input(&rp, pc.partition, pc.state_root)
            }
            (rp, None) => rp,
            (None, Some(_)) => None,
        };
        patches.push((META_LAST_COMMITTED_TURN_ID.into(), Some(json!(tid))));
        patches.push((META_LAST_COMMITTED_SESSION_ID.into(), csid.map(|s| json!(s))));
        patches.push((META_LAST_COMMITTED_TAPE_PATH.into(), Some(json!(stored_key))));
        patches.push((META_LAST_COMMITTED_PREFIX_PATH.into(), prefix_path.map(|p| json!(p))));
    } else if has_prev_committed {
        let local = LocalTapeSession { session_id: active_sid, tape_path: cp_tp };
        if sid_changed
            || tp_changed
            || head_changed
            || verify_committed_checkpoint(&ex, Some(&local), pctx).is_none()
        {
            for k in COMMITTED_META_KEYS {
                if ex.meta.get(k).is_some() {
                    patches.push((k.into(), None));
                }
            }
        }
    }
    if patches.is_empty() {
        return Ok(true);
    }
    actor_patch_meta(store, &Caller::raw(agent_principal(bare)), bare, patches, None)
        .map(|o| o.is_some())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ForkPrefixSnapshot {
    pub version: u32,
    pub trunk: String,
    pub turn_id: String,
    pub system_prompt: String,
    pub tool_specs: Vec<Value>,
    pub messages: Vec<Message>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction_state: Option<Value>,
    #[serde(default)]
    pub tainted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partition_key: Option<String>,
}

impl ForkPrefixSnapshot {
    pub fn capture(trunk: &str, turn_id: &str, s: &TurnState) -> Self {
        Self::capture_for_partition(trunk, turn_id, s, None)
    }

    pub fn capture_for_partition(
        trunk: &str,
        turn_id: &str,
        s: &TurnState,
        partition: Option<&CheckpointPartition>,
    ) -> Self {
        Self {
            version: FORK_PREFIX_SNAPSHOT_VERSION,
            trunk: strip_agent_prefix(trunk).trim().into(),
            turn_id: turn_id.trim().into(),
            system_prompt: s.system_prompt.clone(),
            tool_specs: s.tool_specs.clone(),
            messages: (*s.messages).clone(),
            compaction_state: s.plugin_state.get(COMPACTION_STATE_KEY).cloned(),
            tainted: s.tainted,
            partition_key: partition.map(CheckpointPartition::key),
        }
    }

    pub fn apply_to_fork_turn_state(&self, mut next: TurnState, tail: Vec<Message>) -> TurnState {
        next.system_prompt = self.system_prompt.clone();
        next.tool_specs = self.tool_specs.clone();
        next.preserve_wire_tool_specs = true;
        next.tainted |= self.tainted;
        let mut msgs = self.messages.clone();
        msgs.extend(tail);
        next.messages = Arc::new(msgs);
        match &self.compaction_state {
            Some(v) => {
                next.plugin_state.insert(COMPACTION_STATE_KEY.into(), v.clone());
            }
            None => {
                next.plugin_state.remove(COMPACTION_STATE_KEY);
            }
        }
        next
    }
}

pub(crate) fn collect_turn_start_appended_messages(ctx: &Context) -> Vec<Message> {
    let Some(dir) = ctx.extensions.get::<TurnDirective>() else { return Vec::new() };
    let mut out = Vec::new();
    for m in &dir.mutations {
        match m {
            TurnMutation::Next(_) => out.clear(),
            TurnMutation::Patch(p) => {
                if p.replace_messages.is_some() {
                    out.clear();
                }
                out.extend(p.append_messages.iter().cloned());
            }
            TurnMutation::StatePatch(_) => {}
        }
    }
    out
}

pub(super) fn safe_slug(raw: &str) -> String {
    let s: String = raw
        .trim()
        .chars()
        .take(48)
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') { c } else { '_' })
        .collect();
    if s.is_empty() { "snap".into() } else { s }
}

fn fnv1a_64(raw: &str) -> u64 {
    raw.as_bytes().iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn snapshot_rel_key(trunk_bare: &str, turn_id: &str) -> String {
    let tid = turn_id.trim();
    format!(
        "{}/{}-{:016x}.json",
        safe_slug(strip_agent_prefix(trunk_bare)),
        safe_slug(tid),
        fnv1a_64(tid)
    )
}

pub fn fork_prefix_snapshot_path(state_root: &Path, trunk_bare: &str, turn_id: &str) -> PathBuf {
    state_root.join(FORK_PREFIX_DIR).join(snapshot_rel_key(trunk_bare, turn_id))
}

/// Returns `<state_root>/fork_prefixes/<store_alias>/<trust_tier>/<acl_hash>/<trunk>/<snap>.json`.
pub fn fork_prefix_snapshot_path_for_partition(
    state_root: &Path,
    partition: &CheckpointPartition,
    trunk_bare: &str,
    turn_id: &str,
) -> Result<PathBuf, String> {
    Ok(fork_prefix_partition_dir(state_root, partition)?.join(snapshot_rel_key(trunk_bare, turn_id)))
}

fn write_and_prune_snapshot(path: &Path, bytes: &[u8]) -> Result<(), String> {
    write_file_atomic_mode(path, bytes, true)?;
    if let Some(rd) = path.parent().and_then(|d| std::fs::read_dir(d).ok()) {
        let mut files: Vec<_> = rd
            .flatten()
            .filter_map(|e| {
                let n = e.file_name().to_str()?.to_string();
                let m = e.metadata().ok().filter(|m| m.is_file())?;
                (!n.starts_with('.') && n.ends_with(".json"))
                    .then(|| (m.modified().unwrap_or(std::time::UNIX_EPOCH), e.path()))
            })
            .collect();
        files.sort_by_key(|a| std::cmp::Reverse(a.0));
        for (_, p) in files.into_iter().skip(MAX_RETAINED_SNAPSHOTS) {
            if p != path {
                let _ = std::fs::remove_file(p);
            }
        }
    }
    Ok(())
}

pub fn write_fork_prefix_snapshot(
    snap: &ForkPrefixSnapshot,
    tape_path: Option<&str>,
    spawn_state_dir: Option<&Path>,
) -> Result<Option<PathBuf>, String> {
    let bytes = serde_json::to_vec(snap)
        .map_err(|e| format!("serialize fork prefix snapshot '{}': {e}", snap.turn_id))?;
    if bytes.len() > MAX_FORK_PREFIX_SNAPSHOT_BYTES {
        return Ok(None);
    }
    let base = trimmed(tape_path)
        .and_then(|tp| derive_state_root_from_tape_path(Path::new(&tp)))
        .or_else(|| spawn_state_dir.filter(|p| !p.as_os_str().is_empty()).map(Path::to_path_buf))
        .unwrap_or_else(state_dir);
    let path = fork_prefix_snapshot_path(&base, &snap.trunk, &snap.turn_id);
    write_and_prune_snapshot(&path, &bytes)?;
    Ok(Some(path))
}

/// Writes a partitioned [`ForkPrefixSnapshot`] under
/// `<state_root>/fork_prefixes/<store_alias>/<trust_tier>/<acl_hash>/` and returns its validated
/// partition-relative key (safe to store on a Shared Store actor node).
pub fn write_fork_prefix_snapshot_for_partition(
    snap: &ForkPrefixSnapshot,
    partition: &CheckpointPartition,
    state_root: &Path,
) -> Result<Option<String>, String> {
    let want_key = partition.key();
    if snap.partition_key.as_deref() != Some(want_key.as_str()) {
        return Err("fork prefix snapshot partition_key mismatch".into());
    }
    let dir = fork_prefix_partition_dir(state_root, partition)?;
    let rel_key = validate_partition_relative_key(&snapshot_rel_key(&snap.trunk, &snap.turn_id))?;
    let bytes = serde_json::to_vec(snap)
        .map_err(|e| format!("serialize fork prefix snapshot '{}': {e}", snap.turn_id))?;
    if bytes.len() > MAX_FORK_PREFIX_SNAPSHOT_BYTES {
        return Ok(None);
    }
    let path = dir.join(&rel_key);
    write_and_prune_snapshot(&path, &bytes)?;
    Ok(Some(rel_key))
}

fn load_fork_prefix_snapshot_with_partition(
    path: &Path,
    expected_trunk: &str,
    expected_turn_id: &str,
    partition: Option<&CheckpointPartition>,
) -> Result<ForkPrefixSnapshot, String> {
    let lm = std::fs::symlink_metadata(path)
        .map_err(|e| format!("stat fork prefix snapshot '{}': {e}", path.display()))?;
    if !lm.file_type().is_file() || lm.len() > MAX_FORK_PREFIX_SNAPSHOT_BYTES as u64 {
        return Err(format!("invalid fork prefix snapshot '{}'", path.display()));
    }
    let mut buf = Vec::new();
    std::fs::File::open(path)
        .map_err(|e| format!("open fork prefix snapshot '{}': {e}", path.display()))?
        .take(MAX_FORK_PREFIX_SNAPSHOT_BYTES as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("read fork prefix snapshot '{}': {e}", path.display()))?;
    if buf.len() > MAX_FORK_PREFIX_SNAPSHOT_BYTES {
        return Err(format!("fork prefix snapshot '{}' exceeds limit", path.display()));
    }
    let snap: ForkPrefixSnapshot = serde_json::from_slice(&buf)
        .map_err(|e| format!("decode fork prefix snapshot '{}': {e}", path.display()))?;
    let want_pk = partition.map(CheckpointPartition::key);
    if snap.version != FORK_PREFIX_SNAPSHOT_VERSION
        || !snap.trunk.eq_ignore_ascii_case(strip_agent_prefix(expected_trunk).trim())
        || snap.turn_id != expected_turn_id.trim()
        || snap.partition_key.as_deref() != want_pk.as_deref()
    {
        return Err(format!("fork prefix snapshot '{}' identity mismatch", path.display()));
    }
    Ok(snap)
}

pub fn load_fork_prefix_snapshot(
    path: &Path,
    expected_trunk: &str,
    expected_turn_id: &str,
) -> Result<ForkPrefixSnapshot, String> {
    load_fork_prefix_snapshot_with_partition(path, expected_trunk, expected_turn_id, None)
}

/// Loads a partitioned [`ForkPrefixSnapshot`] from a validated partition-relative key, rejecting
/// absolute paths, `..`, `\`, NUL, symlinks, and partition/identity mismatches.
pub fn load_fork_prefix_snapshot_for_partition(
    state_root: &Path,
    partition: &CheckpointPartition,
    rel_key: &str,
    expected_trunk: &str,
    expected_turn_id: &str,
) -> Result<ForkPrefixSnapshot, String> {
    let path = resolve_partition_prefix_path(state_root, partition, rel_key)?;
    load_fork_prefix_snapshot_with_partition(&path, expected_trunk, expected_turn_id, Some(partition))
}

pub(crate) fn load_fork_prefix_snapshot_for_actor(
    actor: Option<&Actor>,
    partition: Option<&CheckpointPartition>,
) -> Option<ForkPrefixSnapshot> {
    let raw_path = std::env::var(ENV_FORK_PREFIX_PATH).ok().and_then(|v| trimmed(Some(&v)))?;
    let path = Path::new(&raw_path);
    if let Some(part) = partition {
        if raw_path.contains('\0') || raw_path.contains('\\') || raw_path.contains("..") {
            return None;
        }
        let lm = std::fs::symlink_metadata(path).ok()?;
        if lm.file_type().is_symlink() || !lm.file_type().is_file() {
            return None;
        }
        let canon = std::fs::canonicalize(path).ok()?;
        if !path_has_partition_prefix_segment(&canon, part) {
            return None;
        }
    }
    let trunk = std::env::var(ENV_FORK_OF)
        .ok()
        .and_then(|v| trimmed(Some(&v)))
        .or_else(|| actor.and_then(fork_parent_of_actor))?;
    let turn_id = std::env::var(ENV_FORK_TURN_ID)
        .ok()
        .and_then(|v| trimmed(Some(&v)))
        .or_else(|| {
            actor.and_then(|a| trimmed(a.meta.get(META_FORKED_FROM_TURN_ID).and_then(Value::as_str)))
        })?;
    load_fork_prefix_snapshot_with_partition(path, &trunk, &turn_id, partition).ok()
}

/// Captures and persists a [`ForkPrefixSnapshot`] + committed turn checkpoint on `turn.done`,
/// keeping shared/non-default partitions strictly under `fork_prefixes/<alias>/<tier>/<acl>/`
/// with partition-relative keys on the actor node.
pub(crate) fn persist_turn_done_checkpoint(
    store: &dyn StoreBackend,
    bare: &str,
    cp: &TurnCheckpoint,
    eligible_ts: Option<&TurnState>,
    partition: Option<&CheckpointPartition>,
    spawn_state_dir: Option<&Path>,
) {
    let state_root = partition.map(|_| resolve_partition_state_root(None, spawn_state_dir));
    let pctx = partition
        .zip(state_root.as_deref())
        .map(|(partition, state_root)| PartitionCheckpointCtx { partition, state_root });
    let _ = record_actor_turn_checkpoint_inner(store, bare, cp, None, pctx, |turn_id, fs_tape| {
        let ts = eligible_ts?;
        let snap = ForkPrefixSnapshot::capture_for_partition(bare, turn_id, ts, partition);
        let res = match pctx {
            Some(pc) => write_fork_prefix_snapshot_for_partition(&snap, pc.partition, pc.state_root),
            None => write_fork_prefix_snapshot(&snap, Some(fs_tape), spawn_state_dir)
                .map(|opt| opt.map(|p| p.to_string_lossy().into_owned())),
        };
        match res {
            Ok(val) => val,
            Err(err) => {
                eprintln!("[role_fork] failed writing prefix snapshot for '{bare}' ({turn_id}): {err}");
                None
            }
        }
    });
}
