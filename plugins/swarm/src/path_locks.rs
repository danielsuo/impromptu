//! `PathLocks` (Store scope): exclusive/shared path & glob lease claims over `lock` Nodes and
//! `claims` edges, with automatic release on task `status:done`, actor `offline`/delete, unclaim,
//! or `cron.tick` TTL expiry.

use crate::process::now_epoch_ms;
use crate::store_util::{
    has_tag, parse_after_event, parse_before_commit, project_batch_nodes, read_edges, read_node,
    read_state_typed, status_of, ProjectedNode,
};
use globset::Glob;
use impromptu_core::{Context, Event, Func, Input, Output, Plugin, StateFn};
use crate::actors::{TAG_ACTOR, TAG_OFFLINE};
use impromptu_store::{
    CommitOp, Handle, Node, StoreAfterCommit, EVENT_STORE_COMMIT_AFTER, EVENT_STORE_COMMIT_BEFORE,
    STORE_PRINCIPAL,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub const PATH_LOCKS_NAME: &str = "path_locks";
pub const STATE_LOCKS_INDEX: &str = "swarm.locks.index";
pub const EVENT_CRON_TICK: &str = "cron.tick";
pub const EVENT_TRACE_LOCK_RELEASED: &str = "trace.lock_released";
pub const EVENT_TRACE_LOCK_EXPIRED: &str = "trace.lock_expired";

fn default_ttl_ms() -> i64 {
    300_000
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LockMode {
    #[default]
    Exclusive,
    Shared,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockLease {
    pub lock_id: String,
    pub holder: String,
    pub paths: Vec<String>,
    pub mode: LockMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    pub claimed_at_ms: i64,
    pub expires_at_ms: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockIndex {
    #[serde(default)]
    pub leases: Vec<LockLease>,
}

/// Opt-in Store-scoped file/glob lease arbitration rule for shared-tree mode
/// (`name() == "path_locks"`, disabled by default for isolated workspaces).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PathLocks {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_ttl_ms")]
    pub default_ttl_ms: i64,
}

impl Default for PathLocks {
    fn default() -> Self {
        Self { enabled: false, default_ttl_ms: default_ttl_ms() }
    }
}

impl PathLocks {
    /// Returns an enabled [`PathLocks`] instance for shared-tree mode with default TTL.
    pub fn shared_tree() -> Self {
        Self { enabled: true, default_ttl_ms: default_ttl_ms() }
    }
}

impl Plugin for PathLocks {
    fn name(&self) -> &str {
        PATH_LOCKS_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        let cfg = self.clone();
        ctx.func(impromptu_core::annotate_contract(
            Func::on(
                PATH_LOCKS_NAME,
                [EVENT_STORE_COMMIT_BEFORE, EVENT_STORE_COMMIT_AFTER, EVENT_CRON_TICK],
                move |inp: Input, state: Option<StateFn>| {
                    let cfg = cfg.clone();
                    async move {
                        let Some(sf) = state else {
                            return Ok(Output::default());
                        };
                        match inp.event.kind.as_str() {
                            EVENT_STORE_COMMIT_BEFORE => cfg.on_before(&inp.event.payload, &sf).await,
                            EVENT_STORE_COMMIT_AFTER => cfg.on_after(&inp.event.payload, &sf).await,
                            EVENT_CRON_TICK => cfg.on_tick(&inp.event.payload, &sf).await,
                            _ => Ok(Output::default()),
                        }
                    }
                },
            ),
            "Enforce exclusive/shared path and glob lock claims and auto-release on task done, actor offline, or TTL expiry.",
            &[EVENT_TRACE_LOCK_RELEASED, EVENT_TRACE_LOCK_EXPIRED],
            &["node:*", "edges?*", STATE_LOCKS_INDEX],
            &[STATE_LOCKS_INDEX],
            &["store"],
        ));
        Ok(())
    }
}

struct LockOpCtx<'a> {
    caller: &'a str,
    caller_trimmed: &'a str,
    is_priv: bool,
    now_ms: i64,
    projected: &'a BTreeMap<String, ProjectedNode>,
    sf: &'a StateFn,
}

impl PathLocks {
    async fn on_before(&self, payload: &Value, sf: &StateFn) -> Result<Output, String> {
        let (caller, ops) = parse_before_commit(payload)?;
        let has_claim_edge = ops.iter().any(|op| match op {
            CommitOp::PutEdge { kind, .. } | CommitOp::DeleteEdge { kind, .. } => {
                kind.as_deref().map(str::trim) == Some("claims")
            }
            _ => false,
        });
        let touched_node_ids: Vec<&str> = ops
            .iter()
            .filter_map(|op| match op {
                CommitOp::PutNode { id: Some(id), .. }
                | CommitOp::PatchNode { id, .. }
                | CommitOp::AddTags { id, .. }
                | CommitOp::RemoveTags { id, .. }
                | CommitOp::DeleteNode { id, .. } => {
                    let t = id.trim();
                    (!t.is_empty()).then_some(t)
                }
                _ => None,
            })
            .collect();
        if !has_claim_edge && touched_node_ids.is_empty() {
            return Ok(Output::default());
        }

        let mut idx: LockIndex = read_state_typed(sf, STATE_LOCKS_INDEX).await?.unwrap_or_default();
        if !has_claim_edge
            && !idx
                .leases
                .iter()
                .any(|l| touched_node_ids.iter().any(|tid| *tid == l.lock_id))
        {
            return Ok(Output::default());
        }

        let now_ms = payload
            .get("now_ms")
            .and_then(Value::as_i64)
            .unwrap_or_else(now_epoch_ms);
        let projected = project_batch_nodes(&ops, sf).await?;
        let orig = idx.clone();
        // Prune already-expired leases so stale locks never block fresh claims.
        idx.leases
            .retain(|l| l.expires_at_ms <= 0 || l.expires_at_ms > now_ms);

        let caller_trimmed = caller.trim();
        let is_priv = caller == STORE_PRINCIPAL
            || caller_trimmed == "human"
            || caller_trimmed.starts_with("human:");
        let op_ctx = LockOpCtx {
            caller: &caller,
            caller_trimmed,
            is_priv,
            now_ms,
            projected: &projected,
            sf,
        };
        for op in &ops {
            self.apply_lock_op(op, &op_ctx, &mut idx).await?;
        }
        self.validate_leased_lock_mutations(&caller, caller_trimmed, is_priv, &projected, &mut idx)?;

        if idx != orig {
            Ok(Output::default().with_state_put(STATE_LOCKS_INDEX, json!(idx)))
        } else {
            Ok(Output::default())
        }
    }

    async fn apply_lock_op(
        &self,
        op: &CommitOp,
        ctx: &LockOpCtx<'_>,
        idx: &mut LockIndex,
    ) -> Result<(), String> {
        let LockOpCtx { caller, caller_trimmed, is_priv, now_ms, projected, sf } = *ctx;
        match op {
            CommitOp::DeleteEdge { src, dst: Handle::Node(raw_lock_id), kind, .. }
                if kind.as_deref().map(str::trim) == Some("claims") =>
            {
                let lock_id = raw_lock_id.trim();
                let src_trimmed = src.trim();
                if !is_priv
                    && src_trimmed != caller_trimmed
                    && idx
                        .leases
                        .iter()
                        .any(|l| l.lock_id == lock_id && l.holder == src_trimmed)
                {
                    return Err(format!(
                        "path lock release forbidden on '{lock_id}': caller '{caller}' cannot release lease held by '{src_trimmed}'"
                    ));
                }
                idx.leases.retain(|l| !(l.lock_id == lock_id && l.holder == src_trimmed));
            }
            CommitOp::DeleteNode { id, .. } => {
                let lock_id = id.trim();
                if !is_priv {
                    if let Some(foreign) = idx
                        .leases
                        .iter()
                        .find(|l| l.lock_id == lock_id && l.holder != caller_trimmed)
                    {
                        return Err(format!(
                            "path lock delete forbidden on '{lock_id}': caller '{caller}' cannot delete active lease held by '{}'",
                            foreign.holder
                        ));
                    }
                }
                idx.leases.retain(|l| l.lock_id != lock_id);
            }
            CommitOp::PutEdge { src, dst, kind, .. }
                if kind.as_deref().map(str::trim) == Some("claims") =>
            {
                let Handle::Node(raw_lock_id) = dst else {
                    return Ok(());
                };
                let lock_id = raw_lock_id.trim();
                let src_trimmed = src.trim();
                if !is_priv && src_trimmed != caller_trimmed {
                    return Err(format!(
                        "path lock claim forbidden on '{lock_id}': caller '{caller}' cannot claim on behalf of '{src_trimmed}'"
                    ));
                }
                let Some((paths, mode, ttl_opt, task_id)) =
                    resolve_lock_spec(lock_id, projected, sf, self.default_ttl_ms).await?
                else {
                    return Ok(());
                };
                validate_lock_paths(lock_id, &paths)?;
                for active in &idx.leases {
                    if active.holder == src_trimmed
                        || (active.mode == LockMode::Shared && mode == LockMode::Shared)
                    {
                        continue;
                    }
                    if let Some((a, b)) = find_overlapping_paths(&paths, &active.paths) {
                        return Err(format!(
                            "path lock conflict on '{lock_id}': '{src_trimmed}' ({mode:?} '{a}') overlaps '{b}' held by '{}' ({:?} on '{}')",
                            active.holder, active.mode, active.lock_id
                        ));
                    }
                }
                let expires_at_ms = match ttl_opt {
                    Some(ttl) if ttl > 0 => now_ms.saturating_add(ttl),
                    _ => 0,
                };
                idx.leases.retain(|l| !(l.lock_id == lock_id && l.holder == src_trimmed));
                idx.leases.push(LockLease {
                    lock_id: lock_id.to_string(),
                    holder: src_trimmed.to_string(),
                    paths,
                    mode,
                    task_id,
                    claimed_at_ms: now_ms,
                    expires_at_ms,
                });
            }
            _ => {}
        }
        Ok(())
    }

    /// Guards mutations (`PutNode` / `RemoveTags` / `AddTags`) on actively leased lock nodes.
    fn validate_leased_lock_mutations(
        &self,
        caller: &str,
        caller_trimmed: &str,
        is_priv: bool,
        projected: &BTreeMap<String, ProjectedNode>,
        idx: &mut LockIndex,
    ) -> Result<(), String> {
        for (lock_id, proj) in projected {
            if proj.deleted || !idx.leases.iter().any(|l| l.lock_id == *lock_id) {
                continue;
            }
            let foreign_holder = idx
                .leases
                .iter()
                .find(|l| l.lock_id == *lock_id && l.holder != caller_trimmed)
                .map(|l| l.holder.clone());
            let Some((new_paths, new_mode, _ttl, new_task_id)) =
                parse_lock_spec(lock_id, &proj.tags, &proj.body, self.default_ttl_ms)?
            else {
                return Err(match foreign_holder {
                    Some(h) if !is_priv => format!(
                        "path lock mutation forbidden on '{lock_id}': caller '{caller}' cannot remove 'lock' tag while leased by '{h}'"
                    ),
                    _ => format!(
                        "cannot remove 'lock' tag from actively leased lock node '{lock_id}'; release claims edge first"
                    ),
                });
            };
            let body_changed = proj.body != proj.prev_body;
            let mutated = idx
                .leases
                .iter()
                .any(|l| l.lock_id == *lock_id && (l.paths != new_paths || l.mode != new_mode));
            if !is_priv && (mutated || body_changed) {
                if let Some(h) = foreign_holder {
                    return Err(format!(
                        "path lock mutation forbidden on '{lock_id}': caller '{caller}' cannot modify active lease held by '{h}'"
                    ));
                }
            }
            if !mutated {
                continue;
            }
            validate_lock_paths(lock_id, &new_paths)?;
            let holders: Vec<String> = idx
                .leases
                .iter()
                .filter(|l| l.lock_id == *lock_id)
                .map(|l| l.holder.clone())
                .collect();
            if new_mode == LockMode::Exclusive && holders.len() > 1 {
                return Err(format!(
                    "path lock conflict on '{lock_id}': cannot upgrade to Exclusive while held by {} actors",
                    holders.len()
                ));
            }
            for holder in &holders {
                for active in &idx.leases {
                    if active.lock_id == *lock_id
                        || active.holder == *holder
                        || (active.mode == LockMode::Shared && new_mode == LockMode::Shared)
                    {
                        continue;
                    }
                    if let Some((a, b)) = find_overlapping_paths(&new_paths, &active.paths) {
                        return Err(format!(
                            "path lock conflict on '{lock_id}': '{holder}' ({new_mode:?} '{a}') overlaps '{b}' held by '{}' ({:?} on '{}')",
                            active.holder, active.mode, active.lock_id
                        ));
                    }
                }
            }
            for lease in &mut idx.leases {
                if lease.lock_id == *lock_id {
                    lease.paths = new_paths.clone();
                    lease.mode = new_mode;
                    lease.task_id = new_task_id.clone();
                }
            }
        }
        Ok(())
    }

    async fn on_after(&self, payload: &Value, sf: &StateFn) -> Result<Output, String> {
        let Some(ev) = parse_after_event(payload) else {
            return Ok(Output::default());
        };
        match ev.kind.as_str() {
            "node.put" | "node.tags_added" | "node.deleted" => {}
            _ => return Ok(Output::default()),
        }
        let idx: LockIndex = read_state_typed(sf, STATE_LOCKS_INDEX).await?.unwrap_or_default();
        if idx.leases.is_empty() {
            return Ok(Output::default());
        }

        let target = ev.target.as_str();
        let node = read_node(sf, target).await?;
        let deleted = ev.kind == "node.deleted" || node.as_ref().is_none_or(|n| n.deleted);

        // Case A: Actor went `offline` or was deleted -> release all locks held by that actor.
        let actor_offline = deleted
            || node
                .as_ref()
                .is_some_and(|n| has_tag(&n.tags, TAG_ACTOR) && has_tag(&n.tags, TAG_OFFLINE));
        if actor_offline && idx.leases.iter().any(|l| l.holder == target) {
            let reason = if deleted { "holder_deleted" } else { "holder_offline" };
            return Ok(release_matching(
                idx,
                |l| l.holder == target,
                EVENT_TRACE_LOCK_RELEASED,
                reason,
            ));
        }

        // Case B: Task reached `status:done` (or deleted) -> release locks bound via `task_id`
        // or held by actors whose `working_on` edge pointed at this task.
        let task_done = node
            .as_ref()
            .is_some_and(|n| status_of(&n.tags, &n.body).as_deref() == Some("done"));
        if task_done {
            let workers: Vec<String> =
                read_edges(sf, &format!("edges?dst=node:{target}&kind=working_on"))
                .await?
                .into_iter()
                .map(|e| e.src)
                .collect();
            let matches_task = |l: &LockLease| {
                l.task_id.as_deref() == Some(target)
                    || (l.task_id.is_none() && workers.iter().any(|w| w == &l.holder))
            };
            if idx.leases.iter().any(matches_task) {
                return Ok(release_matching(
                    idx,
                    matches_task,
                    EVENT_TRACE_LOCK_RELEASED,
                    "task_done",
                ));
            }
        }
        Ok(Output::default())
    }

    async fn on_tick(&self, payload: &Value, sf: &StateFn) -> Result<Output, String> {
        let now_ms = payload
            .get("now_ms")
            .and_then(Value::as_i64)
            .unwrap_or_else(now_epoch_ms);
        let idx: LockIndex = read_state_typed(sf, STATE_LOCKS_INDEX).await?.unwrap_or_default();
        if !idx.leases.iter().any(|l| l.expires_at_ms > 0 && l.expires_at_ms <= now_ms) {
            return Ok(Output::default());
        }
        Ok(release_matching(
            idx,
            |l| l.expires_at_ms > 0 && l.expires_at_ms <= now_ms,
            EVENT_TRACE_LOCK_EXPIRED,
            "ttl_expired",
        ))
    }
}

fn release_matching(
    mut idx: LockIndex,
    pred: impl Fn(&LockLease) -> bool,
    event_kind: &str,
    reason: &str,
) -> Output {
    let mut released = Vec::new();
    idx.leases.retain(|l| {
        if pred(l) {
            released.push(l.clone());
            false
        } else {
            true
        }
    });
    if released.is_empty() {
        return Output::default();
    }
    let mut ops = Vec::new();
    let mut emits = Vec::new();
    for lease in released {
        ops.push(CommitOp::DeleteEdge {
            src: lease.holder.clone(),
            dst: Handle::Node(lease.lock_id.clone()),
            kind: Some("claims".into()),
            actor: STORE_PRINCIPAL.into(),
        });
        let p = json!({
            "lock_id": lease.lock_id,
            "holder": lease.holder,
            "paths": lease.paths,
            "mode": lease.mode,
            "task_id": lease.task_id,
            "reason": reason,
        });
        ops.push(CommitOp::EmitEvent {
            kind: event_kind.into(),
            target: lease.lock_id,
            payload: p.clone(),
            actor: STORE_PRINCIPAL.into(),
        });
        emits.push(Event::new(event_kind, p));
    }
    Output::default()
        .with_state_put(STATE_LOCKS_INDEX, json!(idx))
        .with_emit(StoreAfterCommit { preconditions: Vec::new(), ops, on_ok_emit: emits }.into_event())
}

type ParsedLockSpec = (Vec<String>, LockMode, Option<i64>, Option<String>);

async fn resolve_lock_spec(
    lock_id: &str,
    projected: &BTreeMap<String, ProjectedNode>,
    sf: &StateFn,
    default_ttl_ms: i64,
) -> Result<Option<ParsedLockSpec>, String> {
    let (tags, body): (Vec<String>, Value) = if let Some(p) = projected.get(lock_id) {
        if p.deleted {
            return Ok(None);
        }
        (p.tags.clone(), p.body.clone())
    } else {
        let Some(Node { tags, body, deleted, .. }) = read_node(sf, lock_id).await? else {
            return Ok(None);
        };
        if deleted {
            return Ok(None);
        }
        (tags, body)
    };
    parse_lock_spec(lock_id, &tags, &body, default_ttl_ms)
}

const MAX_LOCK_PATTERN_LEN: usize = 1024;
const MAX_LOCK_PATTERN_SEGMENTS: usize = 64;

fn validate_lock_paths(lock_id: &str, paths: &[String]) -> Result<(), String> {
    if paths.is_empty() {
        return Err(format!(
            "lock node '{lock_id}' must declare non-empty 'paths' (or 'path')"
        ));
    }
    for pat in paths {
        if pat.len() > MAX_LOCK_PATTERN_LEN {
            return Err(format!(
                "path glob on '{lock_id}' exceeds max length {MAX_LOCK_PATTERN_LEN}"
            ));
        }
        if pat.split('/').count() > MAX_LOCK_PATTERN_SEGMENTS {
            return Err(format!(
                "path glob '{pat}' on '{lock_id}' exceeds max {MAX_LOCK_PATTERN_SEGMENTS} segments"
            ));
        }
        Glob::new(pat).map_err(|e| format!("invalid path glob '{pat}' on '{lock_id}': {e}"))?;
    }
    Ok(())
}

fn parse_lock_spec(
    lock_id: &str,
    tags: &[String],
    body: &Value,
    default_ttl_ms: i64,
) -> Result<Option<ParsedLockSpec>, String> {
    if !lock_id.starts_with("lock:") && !has_tag(tags, "lock") {
        return Ok(None);
    }
    let mut paths: Vec<String> = Vec::new();
    if let Some(arr) = body.get("paths").and_then(Value::as_array) {
        for item in arr {
            if let Some(raw) = item.as_str() {
                let n = normalize_lock_path(raw)?;
                if !n.is_empty() && !paths.contains(&n) {
                    paths.push(n);
                }
            }
        }
    }
    if let Some(single) = body.get("path").and_then(Value::as_str) {
        let n = normalize_lock_path(single)?;
        if !n.is_empty() && !paths.contains(&n) {
            paths.push(n);
        }
    }
    let mode = match body.get("mode").and_then(Value::as_str).map(str::trim) {
        Some("shared") => LockMode::Shared,
        Some("exclusive") | None => LockMode::Exclusive,
        Some(other) => {
            return Err(format!(
                "invalid lock mode '{other}' on '{lock_id}' (expected 'exclusive' or 'shared')"
            ));
        }
    };
    let ttl = match body.get("ttl_ms").and_then(Value::as_i64) {
        Some(v) if v <= 0 => None,
        Some(v) => Some(v),
        None if default_ttl_ms > 0 => Some(default_ttl_ms),
        None => None,
    };
    let task_id = body
        .get("task_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Ok(Some((paths, mode, ttl, task_id)))
}

/// Canonicalizes a lock path/glob: converts `\` to `/`, collapses repeated `/` and `.` segments,
/// collapses consecutive `**` globstars, strips leading/trailing `/`, and rejects `..` traversal
/// and NUL/control bytes.
pub(crate) fn normalize_lock_path(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.bytes().any(|b| b == 0 || b == b'\n' || b == b'\r') {
        return Err(format!("invalid lock path '{raw}': control bytes are forbidden"));
    }
    let unified = trimmed.replace('\\', "/");
    let mut segs: Vec<&str> = Vec::new();
    for seg in unified.split('/') {
        match seg {
            "" | "." => continue,
            ".." => {
                return Err(format!(
                    "invalid lock path '{raw}': parent-directory '..' segments are forbidden"
                ));
            }
            "**" if segs.last().copied() == Some("**") => continue,
            other => segs.push(other),
        }
    }
    Ok(segs.join("/"))
}

fn find_overlapping_paths<'a>(a: &'a [String], b: &'a [String]) -> Option<(&'a str, &'a str)> {
    for pa in a {
        for pb in b {
            if patterns_overlap(pa, pb) {
                return Some((pa.as_str(), pb.as_str()));
            }
        }
    }
    None
}

/// Returns `true` when two path or glob expressions can match a common path (including directory
/// containment such as `"core/src"` vs `"core/src/*.rs"`). Runs in bounded $O(M \cdot N)$ time.
pub fn patterns_overlap(a: &str, b: &str) -> bool {
    let (Ok(ca), Ok(cb)) = (normalize_lock_path(a), normalize_lock_path(b)) else {
        // Fail closed on unnormalized traversal input passed directly to `patterns_overlap`.
        return true;
    };
    if ca.is_empty() || cb.is_empty() {
        return false;
    }
    if ca == cb {
        return true;
    }
    let a_glob = is_glob(&ca);
    let b_glob = is_glob(&cb);
    if !a_glob && !b_glob {
        // Directory prefix overlap: `core/src` overlaps `core/src/lib.rs`.
        return is_dir_prefix(&ca, &cb) || is_dir_prefix(&cb, &ca);
    }
    if !b_glob {
        if let Ok(ga) = Glob::new(&ca) {
            if ga.compile_matcher().is_match(&cb) {
                return true;
            }
        }
    }
    if !a_glob {
        if let Ok(gb) = Glob::new(&cb) {
            if gb.compile_matcher().is_match(&ca) {
                return true;
            }
        }
    }
    let sa = collapsed_segments(&ca);
    let sb = collapsed_segments(&cb);
    if segments_intersect(&sa, &sb) {
        return true;
    }
    // Directory lock vs child glob: literal `"core/src"` covers `"core/src/**"` and thus overlaps
    // `"core/src/*.rs"` and `"core/src/**/mod.rs"`, without matching sibling `"core/src_ext/*.rs"`.
    if !a_glob {
        let mut a_desc = sa;
        a_desc.push("**");
        return segments_intersect(&a_desc, &sb);
    }
    if !b_glob {
        let mut b_desc = sb;
        b_desc.push("**");
        return segments_intersect(&sa, &b_desc);
    }
    false
}

fn collapsed_segments(path: &str) -> Vec<&str> {
    let mut out = Vec::new();
    for seg in path.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == "**" && out.last().copied() == Some("**") {
            continue;
        }
        out.push(seg);
    }
    out
}

fn is_glob(s: &str) -> bool {
    s.bytes().any(|c| matches!(c, b'*' | b'?' | b'[' | b'{'))
}

fn is_dir_prefix(dir: &str, path: &str) -> bool {
    path.strip_prefix(dir).is_some_and(|rest| rest.starts_with('/'))
}

/// Bottom-up $O(M \cdot N)$ dynamic-programming intersection of two normalized segment patterns.
fn segments_intersect(a: &[&str], b: &[&str]) -> bool {
    let m = a.len();
    let n = b.len();
    let stride = n + 1;
    let mut dp = vec![false; (m + 1) * stride];
    dp[m * stride + n] = true;
    for i in (0..=m).rev() {
        for j in (0..=n).rev() {
            if i == m && j == n {
                continue;
            }
            let mut ok = false;
            if i < m && a[i] == "**" {
                ok = dp[(i + 1) * stride + j] || (j < n && dp[i * stride + j + 1]);
            }
            if !ok && j < n && b[j] == "**" {
                ok = dp[i * stride + j + 1] || (i < m && dp[(i + 1) * stride + j]);
            }
            if !ok && i < m && j < n && a[i] != "**" && b[j] != "**" {
                ok = seg_overlap(a[i], b[j]) && dp[(i + 1) * stride + j + 1];
            }
            dp[i * stride + j] = ok;
        }
    }
    dp[0]
}

fn seg_overlap(a: &str, b: &str) -> bool {
    if a == b || a == "*" || b == "*" {
        return true;
    }
    if !is_glob(a) {
        return Glob::new(b).map(|g| g.compile_matcher().is_match(a)).unwrap_or(false);
    }
    if !is_glob(b) {
        return Glob::new(a).map(|g| g.compile_matcher().is_match(b)).unwrap_or(false);
    }
    // Check shared literal prefix/suffix compatibility for two single-segment globs (e.g. `*.rs` vs `foo_*`).
    let pa = a.split(['*', '?', '[', '{']).next().unwrap_or("");
    let pb = b.split(['*', '?', '[', '{']).next().unwrap_or("");
    if !(pa.starts_with(pb) || pb.starts_with(pa)) {
        return false;
    }
    let sa = a.rsplit(['*', '?', ']', '}']).next().unwrap_or("");
    let sb = b.rsplit(['*', '?', ']', '}']).next().unwrap_or("");
    sa.ends_with(sb) || sb.ends_with(sa)
}
