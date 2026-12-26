//! Deferred, cancel-safe target resolution and single-pass resume/fork preloading for
//! [`TapePluginRuntime`].

use super::{TapeEnvConfig, TapePluginRuntime, EVENT_APP_SHUTDOWN, EVENT_APP_START};
use crate::branch_ops::{
    extract_branch_indices, reconstruct_branch_from_compact, summarize_abandoned_branch_compact,
};
use crate::branch_state::{
    resolve_append_branch_meta_from_compact, resolve_fork_branch_meta_from_resume,
};
use crate::replay::inject_branch_summary_message;
use crate::{
    non_empty, read_compact_tape_log, resolve_tape_target, BranchResume, PreloadedOpen,
    TapeBranchSummary, TapeRecorder, TapeRun, TapeTargetSpec,
};
use impromptu_turn::{Message, TurnState as State};
use serde::Deserialize;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct ResolvedTarget {
    target: Option<TapeTargetSpec>,
    branch: Option<BranchResume>,
    preloaded: Option<PreloadedOpen>,
    pending_prune: Option<(PathBuf, Option<PathBuf>)>,
}

pub(super) struct PendingAppStart {
    pub(super) rid: u64,
    pub(super) state: State,
    pub(super) base_tools: Vec<Value>,
}

pub(super) struct PendingInit {
    pub(super) cfg: TapeEnvConfig,
    pub(super) hello_agent_id: String,
    pub(super) app_start: Option<PendingAppStart>,
}

pub(super) struct TargetInit {
    pub(super) cfg: TapeEnvConfig,
    pub(super) hello_agent_id: String,
    pub(super) handle: tokio::task::JoinHandle<Result<InitializedTarget, String>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TargetInitJoin {
    None,
    AlreadyFinished,
    Awaited,
}

#[derive(Default)]
pub(super) struct InitializedTarget {
    pub(super) recorder: Option<TapeRecorder>,
    pub(super) tape_path: Option<PathBuf>,
    pub(super) branch_summary: Option<TapeBranchSummary>,
    pub(super) pending_restore_messages: Option<Vec<Message>>,
    pub(super) pending_startup_prune: Option<(PathBuf, Option<PathBuf>)>,
}

fn check_init_cancelled(cancel: Option<&CancellationToken>) -> Result<(), String> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err("tape initialization cancelled".into());
    }
    Ok(())
}

impl TapeEnvConfig {
    /// Returns `true` when initializing this target reads/decodes an existing tape file and must
    /// therefore be deferred off the synchronous `plugin/hello` handshake.
    pub(crate) fn needs_tape_load(&self) -> bool {
        if self.disabled {
            return false;
        }
        if self.tape_path.is_some() {
            return self.restore_on_turn_start
                || (self.branch_summary && self.parent_tape.is_some());
        }
        self.state_dir.is_some() && (self.resume.is_some() ^ self.fork.is_some())
    }

    fn resolve_target(
        &self,
        agent_id: &str,
        cancel: Option<&CancellationToken>,
    ) -> Result<ResolvedTarget, String> {
        if self.disabled {
            return Ok(ResolvedTarget::default());
        }
        check_init_cancelled(cancel)?;
        if let Some(p) = &self.tape_path {
            let need_summary = self.branch_summary && self.parent_tape.is_some();
            let need_restore = self.restore_on_turn_start;
            let read_path = self.parent_tape.as_deref().unwrap_or(p.as_path());
            let mut compact = if need_summary || need_restore {
                Some(read_compact_tape_log(read_path)?)
            } else {
                None
            };
            let branch_summary = match (need_summary, compact.as_ref()) {
                (true, Some(c)) => {
                    let s = summarize_abandoned_branch_compact(
                        read_path,
                        c,
                        self.parent_node_id.as_deref(),
                    )?;
                    s.has_content().then_some(s)
                }
                _ => None,
            };
            let spec = TapeTargetSpec {
                path: p.clone(),
                is_append: self.append,
                parent_tape: self.parent_tape.clone(),
                parent_node_id: self.parent_node_id.clone(),
                restore_on_turn_start: self.restore_on_turn_start,
                branch_summary,
            };
            let stamp = compact.as_ref().and_then(|c| c.stamp);
            let mut preloaded = if self.append && read_path == p.as_path() {
                compact.as_ref().zip(stamp).map(|(c, stamp)| PreloadedOpen {
                    source_path: p.clone(),
                    stamp,
                    meta: resolve_append_branch_meta_from_compact(&spec, c),
                    index: Some(c.to_tape_index()),
                })
            } else {
                None
            };
            let branch = if let Some(c) = compact.take().filter(|_| need_restore) {
                let br =
                    reconstruct_branch_from_compact(read_path, c, self.parent_node_id.as_deref())?;
                if !self.append && self.parent_tape.as_deref() == Some(read_path) {
                    preloaded = stamp.map(|stamp| PreloadedOpen {
                        source_path: read_path.to_path_buf(),
                        stamp,
                        meta: resolve_fork_branch_meta_from_resume(&spec, None, &br),
                        index: None,
                    });
                }
                Some(br)
            } else {
                None
            };
            return Ok(ResolvedTarget {
                target: Some(spec),
                branch,
                preloaded,
                pending_prune: None,
            });
        }
        let Some(dir) = &self.state_dir else {
            return Ok(ResolvedTarget::default());
        };
        let session = self.session.as_deref().or_else(|| non_empty(agent_id)).unwrap_or("agent");
        match (self.resume.as_deref(), self.fork.as_deref()) {
            (Some(_), Some(_)) => Err("--resume and --fork are mutually exclusive".into()),
            (None, None) => {
                let target = crate::BranchMode::Fresh.prepare_tape_target(dir, session)?;
                // Defer retention pruning until `app.start` finishes preparing its reply so
                // scanning a large `blobs/` directory never contends with `plugin/hello` or the
                // blocking `app.start` RPC.
                let pending_prune = self.prune.then(|| (dir.clone(), self.cfg_path.clone()));
                Ok(ResolvedTarget {
                    target: Some(target),
                    branch: None,
                    preloaded: None,
                    pending_prune,
                })
            }
            (Some(s), None) => {
                let (path, node_id) = resolve_tape_target(dir, s)?;
                check_init_cancelled(cancel)?;
                let compact = read_compact_tape_log(&path)?;
                let branch_idx = extract_branch_indices(&compact.log, node_id.as_deref())?;
                let resolved_nid = node_id.clone().or_else(|| {
                    branch_idx.iter().rev().find_map(|&i| compact.log.nodes[i].id.clone())
                });
                let spec = TapeRun::append(&path).parent_node(resolved_nid).into_spec(true)?;
                let preloaded = compact.stamp.map(|stamp| PreloadedOpen {
                    source_path: path.clone(),
                    stamp,
                    meta: resolve_append_branch_meta_from_compact(&spec, &compact),
                    index: Some(compact.to_tape_index()),
                });
                let br = reconstruct_branch_from_compact(&path, compact, node_id.as_deref())?;
                Ok(ResolvedTarget {
                    target: Some(spec),
                    branch: Some(br),
                    preloaded,
                    pending_prune: None,
                })
            }
            (None, Some(s)) => {
                let (path, node_id) = resolve_tape_target(dir, s)?;
                check_init_cancelled(cancel)?;
                let compact = read_compact_tape_log(&path)?;
                let stamp = compact.stamp;
                let summary = if self.branch_summary {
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
                check_init_cancelled(cancel)?;
                let spec = TapeRun::session(dir, session)
                    .parent(Some(br.tape_path.clone()), br.node_id.clone())
                    .branch_summary(br.branch_summary.clone().filter(TapeBranchSummary::has_content))
                    .into_spec(true)?;
                let preloaded = stamp.map(|stamp| PreloadedOpen {
                    source_path: path,
                    stamp,
                    meta: resolve_fork_branch_meta_from_resume(&spec, None, &br),
                    index: None,
                });
                Ok(ResolvedTarget {
                    target: Some(spec),
                    branch: Some(br),
                    preloaded,
                    pending_prune: None,
                })
            }
        }
    }
}

pub(super) fn init_target(
    cfg: &TapeEnvConfig,
    hello_agent_id: &str,
    cancel: Option<&CancellationToken>,
) -> Result<InitializedTarget, String> {
    let ResolvedTarget {
        target,
        branch: resolved_branch,
        preloaded,
        pending_prune: pending_startup_prune,
    } = cfg.resolve_target(hello_agent_id, cancel)?;
    let tape_path = target.as_ref().map(|t| t.path.clone());
    let mut branch_summary = target.as_ref().and_then(|t| t.branch_summary.clone());
    let mut pending_restore_messages = None;
    if target.as_ref().is_some_and(|t| t.restore_on_turn_start) {
        if let Some(br) = resolved_branch {
            let mut msgs = (*br.state.messages).clone();
            if branch_summary.is_none() {
                branch_summary = br.branch_summary;
            }
            if let Some(summary) = &branch_summary {
                inject_branch_summary_message(&mut msgs, summary);
            }
            pending_restore_messages = Some(msgs);
        }
    }
    let recorder = target.map(|spec| {
        TapeRecorder::new(spec, cfg.subscriptions.clone(), cfg.trace_id.clone(), cfg.model.clone())
            .with_preloaded_open(preloaded)
    });
    Ok(InitializedTarget {
        recorder,
        tape_path,
        branch_summary,
        pending_restore_messages,
        pending_startup_prune,
    })
}

pub(super) fn spawn_target_init(
    rt: &tokio::runtime::Handle,
    cfg: TapeEnvConfig,
    hello_agent_id: String,
    stop: &CancellationToken,
) -> TargetInit {
    let cfg_bg = cfg.clone();
    let aid_bg = hello_agent_id.clone();
    let cancel = stop.child_token();
    let handle = rt.spawn_blocking(move || init_target(&cfg_bg, &aid_bg, Some(&cancel)));
    TargetInit { cfg, hello_agent_id, handle }
}

impl TapePluginRuntime {
    fn apply_init_ok(&mut self, init: InitializedTarget) {
        self.recorder = init.recorder;
        self.tape_path = init.tape_path;
        self.branch_summary = init.branch_summary;
        self.pending_restore_messages = init.pending_restore_messages;
        self.pending_startup_prune = init.pending_startup_prune;
        self.init_error = None;
    }

    fn save_pending_app_start(&mut self, kind: &str, payload: &Value, state: &State) {
        if kind != EVENT_APP_START {
            return;
        }
        if let Some(pending) = self.pending_init.as_mut() {
            let rid = payload["runtime_id"].as_u64().unwrap_or(0);
            let base_tools = Vec::<Value>::deserialize(&payload["base_tools"]).unwrap_or_default();
            pending.app_start = Some(PendingAppStart { rid, state: state.clone(), base_tools });
        }
    }

    /// Cancel-safely awaits any deferred background `init_target` started during `plugin/hello`
    /// (or spawns one if `from_config` ran outside a Tokio runtime). Leaves `self.target_init`
    /// intact if the caller future is dropped mid-await so the next RPC joins the same task.
    pub(crate) async fn ensure_target_init(&mut self) -> TargetInitJoin {
        if self.target_init.is_none() && self.init_error.is_none() {
            if let Some(pending) = self.pending_init.take() {
                let rt = tokio::runtime::Handle::current();
                self.target_init =
                    Some(spawn_target_init(&rt, pending.cfg, pending.hello_agent_id, &self.stop));
            }
        }
        let Some(init) = self.target_init.as_mut() else {
            return TargetInitJoin::None;
        };
        let was_finished = init.handle.is_finished();
        let joined = (&mut init.handle).await;
        let Some(init) = self.target_init.take() else {
            return TargetInitJoin::None;
        };
        match joined {
            Ok(Ok(initialized)) => self.apply_init_ok(initialized),
            Ok(Err(e)) => {
                self.init_error = Some(e);
                self.pending_init = Some(PendingInit {
                    cfg: init.cfg,
                    hello_agent_id: init.hello_agent_id,
                    app_start: None,
                });
            }
            Err(e) => {
                self.init_error = Some(format!("tape initialization task failed: {e}"));
                self.pending_init = Some(PendingInit {
                    cfg: init.cfg,
                    hello_agent_id: init.hello_agent_id,
                    app_start: None,
                });
            }
        }
        if was_finished {
            TargetInitJoin::AlreadyFinished
        } else {
            TargetInitJoin::Awaited
        }
    }

    /// Joins any deferred `init_target`, retries a previously failed `init_target` on non-shutdown
    /// events, and replays a saved `app.start` if one arrived while initialization was failing.
    /// Returns `true` when a saved `app.start` was replayed against the newly created recorder.
    pub(super) async fn retry_pending_init(
        &mut self,
        kind: &str,
        payload: &Value,
        state: &State,
    ) -> bool {
        if kind == EVENT_APP_SHUTDOWN {
            if self.target_init.is_some() {
                let _ = self.ensure_target_init().await;
            }
            if let Some(pending) = self.pending_init.as_mut() {
                let rid = payload["runtime_id"].as_u64().unwrap_or(0);
                if pending.app_start.as_ref().is_some_and(|s| s.rid == rid) {
                    pending.app_start = None;
                }
            }
            return false;
        }
        let joined = self.ensure_target_init().await;
        if joined == TargetInitJoin::Awaited {
            // The background load just settled while this RPC waited; avoid redundantly
            // re-decoding a large failing tape on the same RPC (later RPCs still retry).
            self.save_pending_app_start(kind, payload, state);
            return false;
        }
        let Some((cfg, hello_agent_id)) =
            self.pending_init.as_ref().map(|p| (p.cfg.clone(), p.hello_agent_id.clone()))
        else {
            return false;
        };
        let res = if cfg.needs_tape_load() {
            let cancel = self.stop.child_token();
            tokio::task::spawn_blocking(move || init_target(&cfg, &hello_agent_id, Some(&cancel)))
                .await
                .unwrap_or_else(|e| Err(format!("tape initialization task failed: {e}")))
        } else {
            init_target(&cfg, &hello_agent_id, None)
        };
        match res {
            Ok(init) => {
                let saved_start = self.pending_init.take().and_then(|p| p.app_start);
                self.apply_init_ok(init);
                if kind != EVENT_APP_START {
                    if let (Some(start), Some(rec)) = (saved_start, self.recorder.as_mut()) {
                        rec.on_app_start(
                            start.rid,
                            &start.state,
                            start.base_tools,
                            Vec::new(),
                            None,
                            None,
                        );
                        return true;
                    }
                }
                false
            }
            Err(e) => {
                self.save_pending_app_start(kind, payload, state);
                self.init_error = Some(e);
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{init_target, TapeEnvConfig, TapePluginRuntime, TargetInit, EVENT_APP_START};
    use crate::{read_tape_log, TAPE_STATE_KEY};
    use serde_json::{json, Value};
    use std::fs::{self, File};
    use std::io::Write;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{mpsc, Arc};
    use std::time::{Duration, SystemTime};

    struct TempDirGuard(PathBuf);

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn deferred_target_init_outside_runtime_cancel_safety_and_stamp_invalidation() {
        let dir = std::env::temp_dir().join(format!(
            "impromptu-tape-deferred-init-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let tmp = TempDirGuard(dir);
        let traj_dir = tmp.0.join("trajectories/2026-12-26");
        fs::create_dir_all(&traj_dir).unwrap();
        let tape = traj_dir.join("sess.jsonl");
        let initial = [
            json!({"header": {"session_id": "sess", "branch_id": "main"}}),
            json!({
                "id": "sess:r1",
                "seq": 1,
                "ts_ms": 1,
                "kind": "event",
                "input": {"mid_turn": false},
                "output": {"kind": "external", "payload": {"text": "hi"}},
                "duration_ms": 0,
                "plugin_state": {"tape": {"branch_id": "main"}}
            }),
            json!({
                "id": "sess:r2",
                "parent_id": "sess:r1",
                "seq": 2,
                "ts_ms": 2,
                "kind": "turn.done",
                "input": {"turn": 1, "steps": 1, "status": "completed"},
                "output": {"reply": "ok"},
                "duration_ms": 0,
                "plugin_state_delta": {}
            }),
        ];
        fs::write(
            &tape,
            initial.iter().map(Value::to_string).collect::<Vec<_>>().join("\n") + "\n",
        )
        .unwrap();

        let cfg = TapeEnvConfig {
            state_dir: Some(tmp.0.clone()),
            resume: Some(tape.display().to_string()),
            session: Some("sess".into()),
            ..Default::default()
        };
        assert!(cfg.needs_tape_load());

        // Constructed outside a Tokio runtime: stays lazily deferred without error.
        let mut rt_lazy = TapePluginRuntime::from_config(cfg.clone(), "worker");
        assert!(rt_lazy.target_init.is_none());
        assert!(rt_lazy.pending_init.is_some());
        assert_eq!(rt_lazy.init_error, None);

        let tokio_rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        tokio_rt.block_on(async {
            // 1. Lazy init completes on first `ensure_target_init`, then an external append before
            //    `app.start` invalidates the preloaded FileStamp (no duplicate node id; non-tip).
            let _ = rt_lazy.ensure_target_init().await;
            assert_eq!(rt_lazy.init_error, None);
            assert_eq!(rt_lazy.tape_path.as_deref(), Some(tape.as_path()));

            let mut f = File::options().append(true).open(&tape).unwrap();
            writeln!(
                f,
                "{}",
                json!({
                    "id": "sess:r3",
                    "parent_id": "sess:r2",
                    "seq": 3,
                    "ts_ms": 3,
                    "kind": "event",
                    "input": {"mid_turn": false},
                    "output": {"kind": "external", "payload": {"text": "concurrent"}},
                    "duration_ms": 0,
                    "plugin_state_delta": {}
                })
            )
            .unwrap();
            drop(f);

            let start = rt_lazy
                .handle_event(EVENT_APP_START, 0, json!({"runtime_id": 1}), None, None, true)
                .await
                .unwrap();
            let meta = &start.patch.unwrap().plugin_state_patch[TAPE_STATE_KEY];
            assert_eq!(meta["branch_id"], "branch@sess:r2");
            assert_eq!(meta["parent_node_id"], "sess:r2");
            rt_lazy
                .handle_event("trace.event", 2, json!({"output": {"ok": true}}), None, None, true)
                .await
                .unwrap();
            rt_lazy.shutdown().await;

            let log = read_tape_log(&tape).unwrap();
            assert_eq!(log.nodes.len(), 4);
            assert_eq!(log.nodes[3].id.as_deref(), Some("sess:r4"));
            assert_eq!(log.nodes[3].record.seq, 1);
            assert_eq!(log.nodes[3].parent_id.as_deref(), Some("sess:r2"));

            // 2. Dropping `ensure_target_init` mid-await keeps the same in-flight task alive.
            let mut rt_cancel = TapePluginRuntime::from_config(
                TapeEnvConfig { disabled: true, ..Default::default() },
                "worker",
            );
            let (release_tx, release_rx) = mpsc::channel();
            let runs = Arc::new(AtomicU64::new(0));
            let runs_bg = Arc::clone(&runs);
            let cfg_bg = cfg.clone();
            let handle = tokio::task::spawn_blocking(move || {
                runs_bg.fetch_add(1, Ordering::SeqCst);
                let _ = release_rx.recv();
                init_target(&cfg_bg, "worker", None)
            });
            rt_cancel.target_init =
                Some(TargetInit { cfg: cfg.clone(), hello_agent_id: "worker".into(), handle });
            let timed_out =
                tokio::time::timeout(Duration::from_millis(20), rt_cancel.ensure_target_init())
                    .await;
            assert!(timed_out.is_err(), "gated target_init must still be pending");
            assert!(rt_cancel.target_init.is_some(), "cancelled await must retain JoinHandle");
            release_tx.send(()).unwrap();
            let _ = rt_cancel.ensure_target_init().await;
            assert!(rt_cancel.target_init.is_none());
            assert_eq!(rt_cancel.init_error, None);
            assert_eq!(rt_cancel.tape_path.as_deref(), Some(tape.as_path()));
            assert_eq!(runs.load(Ordering::SeqCst), 1);
            rt_cancel.shutdown().await;
        });
    }
}
