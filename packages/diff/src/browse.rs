//! Host `agent_command` handlers behind the Diff page (`diff.changes`, `.snapshot`, `.file`,
//! `.tour`, `.review`, `.snapshot_capture`, `.progress`, `.reviews`, `.comment.reply`,
//! `.comment.resolve`, `.sync`).
//!
//! `patch:`/`jj:` refs are served by [`DiffEngine`]. Every other scheme is routed to the in-process
//! `diff_provider/*` [`Func`]s the host injects (`DiffCommandRuntime::with_provider_funcs`), so this
//! crate never depends on a sibling provider package.

use crate::command_handlers::{
    command_engine, err_failed, err_invalid, load_and_verify_command_async, map_diff_err, parse_params_object,
    resolve_workspace_root, run_cmd_blocking, DiffCommandRuntime,
};
use crate::engine::DiffEngine;
use crate::refs::{sha256_hex, ChangeRef, ChangeScheme};
use crate::types::{
    ChangeSnapshot, DiffFileReq, DiffIngestSnapshotReq, DiffListReq, DiffProgressReq,
    DiffProviderDescribe, DiffReplyReq, DiffResolveReq, DiffReviewReq, DiffSnapshotReq,
    DiffSubmitReviewReq, DiffTourReq, FileDiff,
};
use base64::Engine as _;
use impromptu_core::state::{
    resolve_command_backend, AgentCommandError, AgentCommandResult, Caller, CommandContext,
    CommandHandler, CommandHandlerRegistry, DEFAULT_MAX_COMMAND_RESULT_BYTES,
};
use impromptu_core::tool::DoorClass;
use impromptu_core::{Event, Func, Input, RefFut};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};

pub const OP_DIFF_CHANGES: &str = "diff.changes";
pub const OP_DIFF_SNAPSHOT: &str = "diff.snapshot";
pub const OP_DIFF_FILE: &str = "diff.file";
pub const OP_DIFF_TOUR: &str = "diff.tour";
pub const OP_DIFF_REVIEW: &str = "diff.review";
pub const OP_DIFF_SNAPSHOT_CAPTURE: &str = "diff.snapshot_capture";
pub const OP_DIFF_PROGRESS: &str = "diff.progress";
pub const OP_DIFF_REVIEWS: &str = "diff.reviews";
pub const OP_DIFF_COMMENT_REPLY: &str = "diff.comment.reply";
pub const OP_DIFF_COMMENT_RESOLVE: &str = "diff.comment.resolve";
pub const OP_DIFF_SYNC: &str = "diff.sync";

pub const OP_DIFF_RESULT_PART: &str = "diff.result_part";

/// Marks a result too large for one command node: `{ "result_parts": n, "result_id": sha256 }`.
/// The page then reads `n` base64 parts with `diff.result_part`. (Agent Store sessions cannot write
/// blobs, so the bytes travel as ordinary command results.)
pub const RESULT_PARTS_KEY: &str = "result_parts";

const LIVE_WORKTREE_REF: &str = "git:@worktree";
/// Leaves room for the command envelope under the executor's result ceiling.
const MAX_INLINE_RESULT_BYTES: usize = DEFAULT_MAX_COMMAND_RESULT_BYTES - 16 * 1024;
/// Files whose hunks are loaded for a tour; larger changes are reviewed from the file list.
const MAX_TOUR_FILES: usize = 400;
const MAX_RECENT_SNAPSHOTS: usize = 16;
const RESULT_PART_BYTES: usize = 150 * 1024;
const MAX_LARGE_RESULT_BYTES: usize = 4 * 1024 * 1024;
const MAX_PENDING_RESULTS: usize = 8;

/// Recently opened snapshots, so a tour uses the exact manifest (interdiffs included) the page shows.
#[derive(Debug, Default)]
pub struct RecentSnapshots(Mutex<VecDeque<ChangeSnapshot>>);

impl RecentSnapshots {
    fn put(&self, snap: &ChangeSnapshot) {
        let mut q = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        q.retain(|s| !Self::matches(s, &snap.change_ref, &snap.rev.snapshot_hash));
        q.push_back(snap.clone());
        while q.len() > MAX_RECENT_SNAPSHOTS {
            q.pop_front();
        }
    }

    fn get(&self, change_ref: &str, hash: &str) -> Option<ChangeSnapshot> {
        let q = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        q.iter().find(|s| Self::matches(s, change_ref, hash)).cloned()
    }

    fn matches(s: &ChangeSnapshot, change_ref: &str, hash: &str) -> bool {
        s.change_ref == change_ref && s.rev.snapshot_hash == hash
    }
}

/// Large results waiting to be read in parts, scoped to the principal they were computed for.
#[derive(Debug, Default)]
pub struct PendingResults(Mutex<VecDeque<(String, String, Arc<Vec<u8>>)>>);

impl PendingResults {
    fn put(&self, principal: &str, bytes: Vec<u8>) -> (String, usize) {
        let id = sha256_hex(&bytes);
        let parts = bytes.len().div_ceil(RESULT_PART_BYTES);
        let mut q = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        q.retain(|(p, i, _)| p != principal || *i != id);
        q.push_back((principal.to_string(), id.clone(), Arc::new(bytes)));
        while q.len() > MAX_PENDING_RESULTS {
            q.pop_front();
        }
        (id, parts)
    }

    fn part(&self, principal: &str, id: &str, index: usize) -> Option<String> {
        let q = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let bytes = Arc::clone(&q.iter().find(|(p, i, _)| p == principal && i == id)?.2);
        drop(q);
        let chunk = bytes.chunks(RESULT_PART_BYTES).nth(index)?;
        Some(base64::engine::general_purpose::STANDARD.encode(chunk))
    }
}

fn to_value<T: Serialize>(v: T) -> Result<Value, AgentCommandError> {
    serde_json::to_value(v).map_err(|e| err_failed(e.to_string()))
}

fn from_value<T: DeserializeOwned>(what: &str, v: Value) -> Result<T, AgentCommandError> {
    serde_json::from_value(v).map_err(|e| err_invalid(format!("invalid {what}: {e}")))
}

struct Browse<'a> {
    rt: &'a DiffCommandRuntime,
    engine: DiffEngine,
    caller: Caller,
}

impl Browse<'_> {
    fn provider_func(&self, method: &str) -> Option<&Func> {
        let name = format!("diff_provider/{method}");
        self.rt.provider_funcs.iter().find(|f| f.name == name)
    }

    /// Calls `diff_provider/<method>`, dropping null params so strict requests accept them.
    async fn provide(&self, method: &str, params: Value) -> Result<Value, AgentCommandError> {
        let func = self.provider_func(method).ok_or_else(|| {
            err_failed("no source is connected for this kind of change on this server")
        })?;
        let params = match params {
            Value::Object(m) => Value::Object(m.into_iter().filter(|(_, v)| !v.is_null()).collect()),
            other => other,
        };
        let input = Input::new(func.name.clone(), Event::new("tool.call", params), 0);
        let out = func.invoke(input, None).await.map_err(|e| {
            if e.contains("not a git repository") {
                err_failed(
                    "Diff is not pointed at a Git repository. Set repo_root under [plugins.diff] \
                     in the config to your repository's folder, then restart.",
                )
            } else {
                err_failed(e)
            }
        })?;
        Ok(out.value)
    }

    /// `patch:` and `jj:` are native to the engine; anything else needs an injected provider.
    fn is_native(cref: &ChangeRef) -> bool {
        matches!(cref.scheme, ChangeScheme::Patch | ChangeScheme::Jj)
    }

    /// Git is the only injected provider today; other schemes read what was ingested before.
    fn uses_provider(&self, cref: &ChangeRef) -> bool {
        !Self::is_native(cref)
            && cref.scheme == ChangeScheme::Git
            && self.provider_func("resolve").is_some()
    }

    fn checked_root(&self, raw: Option<&str>) -> Result<Option<String>, AgentCommandError> {
        raw.map(|r| resolve_workspace_root(self.rt, r).map(|p| p.to_string_lossy().into_owned()))
            .transpose()
    }

    async fn ingest(
        &self,
        snapshot: ChangeSnapshot,
        file_diffs: BTreeMap<String, FileDiff>,
    ) -> Result<ChangeSnapshot, AgentCommandError> {
        let (engine, caller) = (self.engine.clone(), self.caller.clone());
        run_cmd_blocking(move || {
            // An interdiff is an ephemeral view, and an unchanged manifest must keep its stored hunks.
            if snapshot.interdiff.is_none()
                && file_diffs.is_empty()
                && engine.stored_snapshot_hash(&snapshot.change_key).map_err(map_diff_err)?.as_deref()
                    == Some(snapshot.rev.snapshot_hash.as_str())
            {
                return Ok(snapshot);
            }
            let req = DiffIngestSnapshotReq { store: None, snapshot, file_diffs, aliases: Vec::new() };
            engine.ingest_snapshot(&caller, &req).map(|r| r.snapshot).map_err(map_diff_err)
        })
        .await
    }

    async fn resolve(
        &self,
        change_ref: &str,
        rev: Option<&str>,
        scope: Option<&str>,
    ) -> Result<ChangeSnapshot, AgentCommandError> {
        let raw = self
            .provide("resolve", json!({ "change_ref": change_ref, "rev": rev, "scope": scope }))
            .await?;
        from_value("provider snapshot", raw)
    }

    async fn snapshot(&self, mut req: DiffSnapshotReq) -> Result<Value, AgentCommandError> {
        let cref = ChangeRef::parse(&req.change_ref).map_err(err_invalid)?;
        req.repo_root = self.checked_root(req.repo_root.as_deref())?;
        if !self.uses_provider(&cref) {
            let snap = self.engine.snapshot(&self.caller, &self.rt.config, &req).await;
            return to_value(snap.map_err(map_diff_err)?);
        }
        let base = match req.base.as_deref() {
            Some("last_seen") => {
                let (engine, caller) = (self.engine.clone(), self.caller.clone());
                run_cmd_blocking(move || {
                    engine.last_seen_rev(&cref, &caller.principal).map_err(map_diff_err)
                })
                .await?
            }
            other => other.map(str::to_string),
        };
        let head = self.resolve(&req.change_ref, req.rev.as_deref(), req.scope.as_deref()).await?;
        let snap = match base {
            Some(from) if from != head.rev.rev_id => {
                let params = json!({
                    "change_ref": head.change_ref,
                    "from_rev": from,
                    "to_rev": head.rev.rev_id,
                });
                from_value("provider interdiff", self.provide("interdiff", params).await?)?
            }
            _ if req.rev.is_some() => head,
            _ => self.ingest(head, BTreeMap::new()).await?,
        };
        self.rt.recent.put(&snap);
        to_value(snap)
    }

    async fn file(&self, params: Value) -> Result<Value, AgentCommandError> {
        let mut obj = parse_params_object(&params)?.clone();
        let kind = obj.remove("kind").and_then(|v| v.as_str().map(str::to_string));
        let root = self.checked_root(obj.remove("repo_root").as_ref().and_then(Value::as_str))?;
        let cref = obj.get("change_ref").and_then(Value::as_str).unwrap_or_default();
        let cref = ChangeRef::parse(cref).map_err(err_invalid)?;
        if !self.uses_provider(&cref) {
            if let Some(kind) = kind {
                return Err(err_failed(format!("{kind} is not available for this change")));
            }
            obj.insert("repo_root".into(), json!(root));
            let req: DiffFileReq = from_value("diff.file params", Value::Object(obj))?;
            let fd = self.engine.file(&self.caller, &self.rt.config, &req).await;
            return to_value(fd.map_err(map_diff_err)?);
        }
        let method = match kind.as_deref() {
            None => "file_diff",
            Some(k @ ("context" | "blame" | "blob")) => k,
            Some(other) => return Err(err_invalid(format!("unknown file kind '{other}'"))),
        };
        let mut out = self.provide(method, Value::Object(obj)).await?;
        // Provider blob references name bytes this Store does not hold. Without them the page asks
        // for `kind: blob`, whose image bytes travel inline.
        if let Some(meta) = out.as_object_mut().filter(|_| method == "blob") {
            meta.remove("blob_ref");
            if meta.get("safe_inline_image").and_then(Value::as_bool) != Some(true) {
                meta.remove("data_base64");
            }
        }
        if let Some(bin) = out.get_mut("binary").and_then(Value::as_object_mut) {
            bin.remove("old_blob_ref");
            bin.remove("new_blob_ref");
        }
        Ok(out)
    }

    async fn provider_file_diffs(
        &self,
        snap: &ChangeSnapshot,
    ) -> Result<BTreeMap<String, FileDiff>, AgentCommandError> {
        let mut out = BTreeMap::new();
        for meta in &snap.files {
            let mut whole: Option<FileDiff> = None;
            let mut cursor: Option<String> = None;
            loop {
                let params = json!({
                    "change_ref": snap.change_ref,
                    "snapshot_hash": snap.rev.snapshot_hash,
                    "path": meta.path,
                    "cursor": cursor,
                });
                let page: FileDiff =
                    from_value("provider file", self.provide("file_diff", params).await?)?;
                cursor = page.next_cursor.clone().filter(|_| page.has_more);
                match whole.as_mut() {
                    Some(w) => w.hunks.extend(page.hunks),
                    None => whole = Some(page),
                }
                if cursor.is_none() {
                    break;
                }
            }
            if let Some(mut fd) = whole {
                fd.next_cursor = None;
                fd.has_more = false;
                out.insert(meta.path.clone(), fd);
            }
        }
        Ok(out)
    }

    async fn tour(&self, mut req: DiffTourReq) -> Result<Value, AgentCommandError> {
        let cref = ChangeRef::parse(&req.change_ref).map_err(err_invalid)?;
        req.repo_root = self.checked_root(req.repo_root.as_deref())?;
        if self.uses_provider(&cref) {
            let want = req.snapshot_hash.as_deref();
            let snap = match want.and_then(|h| self.rt.recent.get(cref.as_str(), h)) {
                Some(s) => s,
                None => self.resolve(cref.as_str(), None, None).await?,
            };
            if want.is_some_and(|h| h != snap.rev.snapshot_hash) {
                return Err(err_failed("The change was updated since it was opened. Refresh to see it."));
            }
            if snap.files.len() > MAX_TOUR_FILES {
                return Err(err_failed(format!(
                    "A tour covers up to {MAX_TOUR_FILES} files; this change has {}. Use the Files tab.",
                    snap.files.len()
                )));
            }
            let diffs = self.provider_file_diffs(&snap).await?;
            self.ingest(snap, diffs).await?;
        }
        let tour = self.engine.tour(&self.caller, &self.rt.config, &req).await;
        to_value(tour.map_err(map_diff_err)?)
    }

    async fn changes(&self, params: Value) -> Result<Value, AgentCommandError> {
        let mut obj = parse_params_object(&params)?.clone();
        // No remote review service is connected in-process, so both values list the same changes.
        obj.remove("remote");
        let req: DiffListReq = from_value("diff.changes params", Value::Object(obj))?;
        if self.provider_func("describe").is_some() {
            let d: DiffProviderDescribe =
                from_value("provider description", self.provide("describe", json!({})).await?)?;
            self.engine
                .register_providers(vec![d], Vec::new(), &self.rt.config.provider_priority)
                .map_err(map_diff_err)?;
            // Surface uncommitted work without asking for its ref. Listing must still work when the
            // workspace is not a repository; opening a `git:` ref reports that case.
            if let Ok(snap) = self.resolve(LIVE_WORKTREE_REF, None, None).await {
                let (engine, key) = (self.engine.clone(), snap.change_key.clone());
                let known = run_cmd_blocking(move || {
                    engine.stored_snapshot_hash(&key).map_err(map_diff_err)
                })
                .await?;
                if known.is_some() || !snap.files.is_empty() {
                    self.ingest(snap, BTreeMap::new()).await?;
                }
            }
        }
        let (engine, caller) = (self.engine.clone(), self.caller.clone());
        to_value(run_cmd_blocking(move || engine.list(&caller, &req).map_err(map_diff_err)).await?)
    }

    async fn capture(&self, params: Value) -> Result<Value, AgentCommandError> {
        let obj = parse_params_object(&params)?;
        let raw = obj.get("change_ref").and_then(Value::as_str).unwrap_or_default();
        let cref = ChangeRef::parse(raw).map_err(err_invalid)?;
        if !self.uses_provider(&cref) {
            let req = from_value("diff.snapshot_capture params", params)?;
            let (engine, caller) = (self.engine.clone(), self.caller.clone());
            return to_value(
                run_cmd_blocking(move || engine.capture(&caller, &req).map_err(map_diff_err)).await?,
            );
        }
        let rev = self
            .provide(
                "snapshot_capture",
                json!({ "change_ref": cref.as_str(), "label": obj.get("label") }),
            )
            .await?;
        Ok(json!({ "change_ref": cref.as_str(), "rev": rev }))
    }

    /// Runs one Store-only engine call with typed params.
    async fn store_call<P, R>(
        &self,
        op: &str,
        params: Value,
        f: impl FnOnce(&DiffEngine, &Caller, &P) -> Result<R, crate::engine::DiffError> + Send + 'static,
    ) -> Result<Value, AgentCommandError>
    where
        P: DeserializeOwned + Send + 'static,
        R: Serialize + Send + 'static,
    {
        let req: P = from_value(&format!("{op} params"), params)?;
        let (engine, caller) = (self.engine.clone(), self.caller.clone());
        to_value(run_cmd_blocking(move || f(&engine, &caller, &req).map_err(map_diff_err)).await?)
    }

    async fn run(&self, op: &'static str, params: Value) -> AgentCommandResult {
        match op {
            OP_DIFF_CHANGES => self.changes(params).await,
            OP_DIFF_SNAPSHOT => self.snapshot(from_value("diff.snapshot params", params)?).await,
            OP_DIFF_FILE => self.file(params).await,
            OP_DIFF_TOUR => self.tour(from_value("diff.tour params", params)?).await,
            OP_DIFF_SNAPSHOT_CAPTURE => self.capture(params).await,
            OP_DIFF_RESULT_PART => {
                let id = params.get("result_id").and_then(Value::as_str).unwrap_or_default();
                let index = params.get("index").and_then(Value::as_u64).unwrap_or(u64::MAX);
                usize::try_from(index)
                    .ok()
                    .and_then(|i| self.rt.pending.part(&self.caller.principal, id, i))
                    .map(|data| json!({ "data": data }))
                    .ok_or_else(|| err_failed("This result has expired. Refresh to load it again."))
            }
            OP_DIFF_REVIEW => {
                self.store_call(op, params, |e, c, r: &DiffReviewReq| e.review(c, r)).await
            }
            OP_DIFF_PROGRESS => {
                let params = without_op_id(params);
                self.store_call(op, params, |e, c, r: &DiffProgressReq| e.progress(c, r)).await
            }
            OP_DIFF_REVIEWS => {
                let cfg = self.rt.config.clone();
                self.store_call(op, params, move |e, c, r: &DiffSubmitReviewReq| {
                    e.submit_review(c, &cfg, r)
                })
                .await
            }
            OP_DIFF_COMMENT_REPLY => {
                let params = without_op_id(params);
                self.store_call(op, params, |e, c, r: &DiffReplyReq| e.reply(c, r)).await
            }
            OP_DIFF_COMMENT_RESOLVE => {
                let params = without_op_id(params);
                self.store_call(op, params, |e, c, r: &DiffResolveReq| e.resolve(c, r)).await
            }
            OP_DIFF_SYNC => Err(err_failed(
                "No review service is connected, so there is nothing to sync. Local comments are already saved.",
            )),
            other => Err(err_invalid(format!("unsupported diff op '{other}'"))),
        }
    }
}

/// The page repeats the outbox `client_op_id` in the body; the command envelope already dedupes it.
fn without_op_id(params: Value) -> Value {
    match params {
        Value::Object(mut m) => {
            m.remove("client_op_id");
            Value::Object(m)
        }
        other => other,
    }
}

struct DiffBrowseHandler {
    op: &'static str,
    door: DoorClass,
    runtime: Arc<DiffCommandRuntime>,
}

impl CommandHandler for DiffBrowseHandler {
    fn op(&self) -> &str {
        self.op
    }

    fn min_door(&self) -> DoorClass {
        self.door
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let (_cmd, caller) = load_and_verify_command_async(ctx, self.op, &params).await?;
            let browse = Browse {
                rt: &self.runtime,
                engine: command_engine(ctx, &resolve_command_backend(&ctx.store)),
                caller,
            };
            let out = browse.run(self.op, params).await?;
            let bytes = serde_json::to_vec(&out).map_err(|e| err_failed(e.to_string()))?;
            if bytes.len() <= MAX_INLINE_RESULT_BYTES {
                return Ok(out);
            }
            if bytes.len() > MAX_LARGE_RESULT_BYTES {
                return Err(err_failed("This change is too large to show here."));
            }
            let (id, parts) = self.runtime.pending.put(&browse.caller.principal, bytes);
            Ok(json!({ RESULT_PARTS_KEY: parts, "result_id": id }))
        })
    }
}

pub(crate) fn register(
    registry: &mut dyn CommandHandlerRegistry,
    runtime: &Arc<DiffCommandRuntime>,
) -> Result<(), String> {
    for (op, door) in [
        (OP_DIFF_CHANGES, DoorClass::Read),
        (OP_DIFF_SNAPSHOT, DoorClass::Read),
        (OP_DIFF_FILE, DoorClass::Read),
        (OP_DIFF_TOUR, DoorClass::Read),
        (OP_DIFF_REVIEW, DoorClass::Read),
        (OP_DIFF_RESULT_PART, DoorClass::Read),
        (OP_DIFF_SNAPSHOT_CAPTURE, DoorClass::TwoWay),
        (OP_DIFF_PROGRESS, DoorClass::TwoWay),
        (OP_DIFF_REVIEWS, DoorClass::TwoWay),
        (OP_DIFF_COMMENT_REPLY, DoorClass::TwoWay),
        (OP_DIFF_COMMENT_RESOLVE, DoorClass::TwoWay),
        (OP_DIFF_SYNC, DoorClass::TwoWay),
    ] {
        registry.register(Arc::new(DiffBrowseHandler { op, door, runtime: Arc::clone(runtime) }))?;
    }
    Ok(())
}
