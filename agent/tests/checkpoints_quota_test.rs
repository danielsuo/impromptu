//! Behavioral integration tests for deterministic file-level checkpoints/revert and Store-backed
//! `reset_at_ms` quota-reset auto-resume wakes in `impromptu_agents`.

use async_trait::async_trait;
use impromptu_agents::wire::{
    AgentCapabilities, AgentEvent, AgentEventEnvelope, AgentRuntimeDescriptor, AgentSessionSpec,
    AgentToolPolicy, AgentUsageReport, CancelReason, CredentialBinding, DefaultAgentPreset,
    DisjointTokenUsage, InteractionDecision, MessageRole, QuotaSnapshot, RuntimeSessionHandle,
    RuntimeUsageSnapshot, SessionCheckpoint, SessionIsolation, SessionStatus, SteerInput,
    TurnCompletionStatus, TurnFailure, TurnFailureCode, TurnInput, UsageCallOutcome,
    UsageContextTier, UsageCost, UsageCostSource, UsageSourceKind, METHOD_RUNTIME_DESCRIBE,
    METHOD_RUNTIME_SESSION_CLOSE, METHOD_RUNTIME_SESSION_OPEN, METHOD_RUNTIME_TURN_START,
};
use impromptu_agents::{
    effective_bucket_key, list_quota_auto_resumes, register_agent_graph_schemas,
    resolve_confined_workspace_path, run_plugin_io_with_env, run_plugin_io_with_env_and_host,
    schedule_quota_reset_wake,
    AgentCoordinator, AgentEventSink, AgentRuntime, AgentsConfigSet, CaptureCheckpointParams,
    CheckpointConfig, CheckpointErrorCode, CheckpointManager, CoordinatorBridgeConfig,
    CreateSessionRequest, CronTriggerStatus, QuotaAutoResumePolicy, QuotaResetSignal,
    ResumeSessionRequest, RpcAgentRuntimeCaller, ScheduleQuotaWakeInput,
};
use impromptu_core::state::{epoch_now_ms, Caller};
use impromptu_store::{in_memory_store, Store};
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

#[derive(Clone)]
enum StepPlan {
    WriteFiles {
        writes: Vec<(String, Vec<u8>)>,
        deletes: Vec<String>,
        reply: String,
    },
    RateLimitExhausted {
        account_id: String,
        reset_at_ms: Option<i64>,
        detail: String,
    },
}

struct LiveSession {
    cwd: PathBuf,
    sink: AgentEventSink,
    prompts: Vec<String>,
    reverts: Vec<String>,
}

#[derive(Clone)]
struct SyntheticRuntime {
    descriptor: AgentRuntimeDescriptor,
    seq: Arc<AtomicU64>,
    sessions: Arc<Mutex<BTreeMap<String, LiveSession>>>,
    steps: Arc<Mutex<VecDeque<StepPlan>>>,
    fail_open: Arc<AtomicBool>,
    fail_start: Arc<AtomicBool>,
    hang_turn: Arc<AtomicBool>,
    open_attempts: Arc<AtomicU64>,
    start_attempts: Arc<AtomicU64>,
}

impl SyntheticRuntime {
    fn new(id: &str) -> Self {
        let caps = AgentCapabilities {
            resume: true,
            fork: true,
            revert: true,
            steer: true,
            cancel: true,
            live_usage: true,
            live_quota: true,
            ..AgentCapabilities::default()
        };
        let descriptor = AgentRuntimeDescriptor {
            runtime_id: id.into(),
            display_name: format!("Synthetic ({id})"),
            provider_family: "synthetic".into(),
            runtime_version: Some("0.1.0".into()),
            capabilities: caps,
            config_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {}
            }),
            default_config: json!({}),
            default_preset: DefaultAgentPreset {
                agent_id: id.into(),
                display_name: Some(format!("Default {id}")),
                model: Some("synth-1".into()),
                effort: None,
                mcp_capabilities: vec![],
                system_prompt_append: None,
                isolation: SessionIsolation::Shared,
                tool_policy: AgentToolPolicy::default(),
            },
        };
        Self {
            descriptor,
            seq: Arc::new(AtomicU64::new(1)),
            sessions: Arc::new(Mutex::new(BTreeMap::new())),
            steps: Arc::new(Mutex::new(VecDeque::new())),
            fail_open: Arc::new(AtomicBool::new(false)),
            fail_start: Arc::new(AtomicBool::new(false)),
            hang_turn: Arc::new(AtomicBool::new(false)),
            open_attempts: Arc::new(AtomicU64::new(0)),
            start_attempts: Arc::new(AtomicU64::new(0)),
        }
    }

    fn push_step(&self, step: StepPlan) {
        self.steps.lock().unwrap().push_back(step);
    }

    fn prompts_for(&self, rsid: &str) -> Vec<String> {
        self.sessions
            .lock()
            .unwrap()
            .get(rsid)
            .map(|s| s.prompts.clone())
            .unwrap_or_default()
    }

    fn reverts_for(&self, rsid: &str) -> Vec<String> {
        self.sessions
            .lock()
            .unwrap()
            .get(rsid)
            .map(|s| s.reverts.clone())
            .unwrap_or_default()
    }
}

fn rate_limit_report(account_id: &str, reset_at_ms: Option<i64>, now_ms: i64) -> AgentUsageReport {
    let credential = CredentialBinding::Subscription {
        account_id: account_id.into(),
        plan_tier: Some("max".into()),
        windows: vec!["5h".into()],
    };
    let bucket_key = effective_bucket_key("synthetic", "synth", &credential).expect("bucket_key");
    let snap = QuotaSnapshot {
        id: String::new(),
        bucket_key,
        constraint_id: "5h".into(),
        ts_ms: now_ms,
        remaining_fraction: Some(0.0),
        remaining_units: Some(0.0),
        limit_units: Some(100.0),
        reset_at_ms,
        local_mine: None,
        account_mine: None,
        pool_total: None,
        errors_429: 1,
        latency_p50_ms: Some(25),
        meta: None,
    };
    AgentUsageReport {
        provider_family: "synthetic".into(),
        model: "synth-1".into(),
        credential,
        tokens: DisjointTokenUsage {
            uncached_input_tokens: 120,
            ..DisjointTokenUsage::default()
        },
        cost: UsageCost {
            cost_source: UsageCostSource::SubscriptionShadow,
            ..UsageCost::default()
        },
        call: UsageCallOutcome {
            status_code: Some(429),
            rate_limited: true,
            retry_after_ms: reset_at_ms.map(|r| (r - now_ms).max(0) as u64),
            ..UsageCallOutcome::default()
        },
        source_kind: UsageSourceKind::LiveTurn,
        context_tier: UsageContextTier::Standard,
        fast_mode: false,
        dedup_key: None,
        request_id: None,
        quota_profiles: vec![],
        quota_snapshots: vec![snap],
        extra: json!({}),
    }
}

#[async_trait]
impl AgentRuntime for SyntheticRuntime {
    fn descriptor(&self) -> &AgentRuntimeDescriptor {
        &self.descriptor
    }

    async fn open_session(
        &self,
        spec: AgentSessionSpec,
        sink: AgentEventSink,
    ) -> Result<RuntimeSessionHandle, String> {
        self.open_attempts.fetch_add(1, Ordering::SeqCst);
        if self.fail_open.load(Ordering::SeqCst) {
            return Err("synthetic open_session failure".into());
        }
        let n = self.seq.fetch_add(1, Ordering::Relaxed);
        let rsid = match &spec.open_mode {
            impromptu_agents::wire::SessionOpenMode::Resume { runtime_session_id } => {
                runtime_session_id.clone()
            }
            _ => format!("rs-{n}"),
        };
        self.sessions.lock().unwrap().insert(
            rsid.clone(),
            LiveSession {
                cwd: PathBuf::from(&spec.cwd),
                sink,
                prompts: Vec::new(),
                reverts: Vec::new(),
            },
        );
        Ok(RuntimeSessionHandle {
            runtime_session_id: rsid,
            resolved_model: Some("synth-1".into()),
            resolved_account_id: None,
            initial_checkpoint: None,
        })
    }

    async fn start_turn(&self, rsid: &str, input: TurnInput) -> Result<(), String> {
        self.start_attempts.fetch_add(1, Ordering::SeqCst);
        if self.fail_start.load(Ordering::SeqCst) {
            return Err("synthetic start_turn failure".into());
        }
        if self.hang_turn.load(Ordering::SeqCst) {
            return Ok(());
        }
        let (cwd, sink) = {
            let mut g = self.sessions.lock().unwrap();
            let s = g
                .get_mut(rsid)
                .ok_or_else(|| format!("missing runtime session '{rsid}'"))?;
            s.prompts.push(input.prompt.clone());
            (s.cwd.clone(), s.sink.clone())
        };
        let step = self
            .steps
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(StepPlan::WriteFiles {
                writes: Vec::new(),
                deletes: Vec::new(),
                reply: "resumed ok".into(),
            });
        let tid = input.turn_id.clone();
        match step {
            StepPlan::WriteFiles {
                writes,
                deletes,
                reply,
            } => {
                for (rel, bytes) in writes {
                    let p = cwd.join(&rel);
                    if let Some(parent) = p.parent() {
                        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                    }
                    fs::write(&p, bytes).map_err(|e| e.to_string())?;
                }
                for rel in deletes {
                    let p = cwd.join(&rel);
                    if p.exists() {
                        fs::remove_file(&p).map_err(|e| e.to_string())?;
                    }
                }
                let _ = sink
                    .emit(
                        Some(&tid),
                        AgentEvent::MessageDelta {
                            role: MessageRole::Assistant,
                            delta: reply.clone(),
                            item_id: None,
                        },
                    )
                    .await;
                let _ = sink
                    .emit(
                        Some(&tid),
                        AgentEvent::TurnCompleted {
                            turn_id: tid.clone(),
                            status: TurnCompletionStatus::Completed,
                            message: Some(reply),
                            stop_reason: Some("end_turn".into()),
                            error: None,
                            usage: None,
                            checkpoint: None,
                        },
                    )
                    .await;
            }
            StepPlan::RateLimitExhausted {
                account_id,
                reset_at_ms,
                detail,
            } => {
                let now = epoch_now_ms();
                let report = rate_limit_report(&account_id, reset_at_ms, now);
                let mut err = TurnFailure::new(TurnFailureCode::QuotaBlocked, detail);
                err.retryable = true;
                let _ = sink
                    .emit(
                        Some(&tid),
                        AgentEvent::TurnCompleted {
                            turn_id: tid.clone(),
                            status: TurnCompletionStatus::Failed,
                            message: None,
                            stop_reason: Some("rate_limited".into()),
                            error: Some(err),
                            usage: Some(Box::new(report)),
                            checkpoint: None,
                        },
                    )
                    .await;
            }
        }
        Ok(())
    }

    async fn steer_turn(&self, _rsid: &str, _input: SteerInput) -> Result<(), String> {
        Ok(())
    }

    async fn cancel_turn(&self, _rsid: &str, _reason: CancelReason) -> Result<(), String> {
        Ok(())
    }

    async fn reply_interaction(
        &self,
        _rsid: &str,
        _decision: InteractionDecision,
    ) -> Result<(), String> {
        Ok(())
    }

    async fn revert_session(
        &self,
        rsid: &str,
        checkpoint: &SessionCheckpoint,
    ) -> Result<SessionCheckpoint, String> {
        if let Some(s) = self.sessions.lock().unwrap().get_mut(rsid) {
            s.reverts.push(checkpoint.checkpoint_id.clone());
        }
        Ok(checkpoint.clone())
    }

    async fn close_session(&self, rsid: &str) -> Result<(), String> {
        self.sessions.lock().unwrap().remove(rsid);
        Ok(())
    }

    async fn usage_snapshot(&self, _rsid: &str) -> Result<RuntimeUsageSnapshot, String> {
        Ok(RuntimeUsageSnapshot::default())
    }
}

fn build_coordinator(store: Arc<Store>, rt: Arc<SyntheticRuntime>) -> Arc<AgentCoordinator> {
    store.register_graph_schemas(register_agent_graph_schemas).expect("register schemas");
    let coord =
        AgentCoordinator::new(store, Caller::agent("agents").expect("caller")).expect("coord");
    let mut cfg = AgentsConfigSet::default();
    cfg.coordinator.quota_auto_resume_enabled = true;
    cfg.coordinator.quota_auto_resume_max_retries = 3;
    cfg.coordinator.quota_auto_resume_min_jitter_ms = 50;
    cfg.coordinator.quota_auto_resume_max_jitter_ms = 120;
    coord.apply_config(cfg).expect("apply config");
    coord.register_runtime(rt).expect("register runtime");
    Arc::new(coord)
}

async fn run_sync_turn(
    coord: &AgentCoordinator,
    session_id: &str,
    turn_id: &str,
    prompt: &str,
) -> impromptu_agents::AgentSessionRecord {
    let handle = coord
        .start_turn(session_id, TurnInput::new(turn_id, prompt))
        .await
        .expect("start_turn");
    let _ = handle.wait().await.expect("turn outcome");
    coord
        .get_session(session_id)
        .expect("get_session")
        .expect("session exists")
}

#[tokio::test]
async fn checkpoints_atomic_revert_ownership_superseded_and_path_traversal_confinement() {
    let tmp = TempDir::new().expect("tempdir");
    let store = Arc::new(in_memory_store());
    let ws = tmp.path().join("workspace");
    let ws_other = tmp.path().join("workspace_other");
    let outside = tmp.path().join("outside_sentinel.txt");
    fs::create_dir_all(ws.join("src")).unwrap();
    fs::create_dir_all(&ws_other).unwrap();
    fs::write(ws.join("src/lib.rs"), b"pub fn v() -> u32 { 1 }\n").unwrap();
    fs::write(ws.join("keep_then_delete.txt"), b"original-note\n").unwrap();
    fs::write(&outside, b"must-never-change").unwrap();

    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, ws.join("escape_link.txt")).unwrap();

    let rt = Arc::new(SyntheticRuntime::new("synth"));
    let coord = build_coordinator(Arc::clone(&store), Arc::clone(&rt));

    let s1 = coord
        .create_session(CreateSessionRequest::new("synth", ws.to_string_lossy()))
        .await
        .expect("create s1");
    let s2 = coord
        .create_session(CreateSessionRequest::new(
            "synth",
            ws_other.to_string_lossy(),
        ))
        .await
        .expect("create s2");

    rt.push_step(StepPlan::WriteFiles {
        writes: vec![("src/lib.rs".into(), b"pub fn v() -> u32 { 10 }\n".to_vec())],
        deletes: vec![],
        reply: "t1".into(),
    });
    let s1_after_t1 = run_sync_turn(&coord, &s1.session_id, "t1", "step 1").await;
    let ckpt1 = s1_after_t1.checkpoints.last().expect("ckpt1").clone();

    rt.push_step(StepPlan::WriteFiles {
        writes: vec![
            ("src/lib.rs".into(), b"pub fn v() -> u32 { 20 }\n".to_vec()),
            (
                "src/extra.rs".into(),
                b"pub const EXTRA: bool = true;\n".to_vec(),
            ),
        ],
        deletes: vec!["keep_then_delete.txt".into()],
        reply: "t2".into(),
    });
    let s1_after_t2 = run_sync_turn(&coord, &s1.session_id, "t2", "step 2").await;
    let ckpt2 = s1_after_t2.checkpoints.last().expect("ckpt2").clone();
    assert_ne!(ckpt1.checkpoint_id, ckpt2.checkpoint_id);

    rt.push_step(StepPlan::WriteFiles {
        writes: vec![("other.txt".into(), b"sibling\n".to_vec())],
        deletes: vec![],
        reply: "s2-t1".into(),
    });
    let s2_after = run_sync_turn(&coord, &s2.session_id, "s2-t1", "other").await;
    let s2_ckpt = s2_after.checkpoints.last().expect("s2 ckpt").clone();

    // 1. Cross-session checkpoint ownership rejected.
    let err_owner = coord
        .revert_session_detailed(&s1.session_id, &s2_ckpt.checkpoint_id)
        .await
        .expect_err("cross-session checkpoint must fail");
    assert_eq!(err_owner.code, CheckpointErrorCode::OwnershipMismatch);

    // 2. Missing checkpoint ID returns NotFound without touching workspace or status.
    let err_missing = coord
        .revert_session_detailed(&s1.session_id, "ckpt-does-not-exist")
        .await
        .expect_err("missing checkpoint must fail");
    assert_eq!(err_missing.code, CheckpointErrorCode::NotFound);
    assert_eq!(
        fs::read_to_string(ws.join("src/lib.rs")).unwrap(),
        "pub fn v() -> u32 { 20 }\n"
    );

    // 3. Out-of-workspace path traversal & symlink escape rejected fail-closed.
    for bad in [
        "../outside_sentinel.txt",
        "src/../../outside_sentinel.txt",
        "/etc/passwd",
        "",
        "escape_link.txt",
    ] {
        let res = resolve_confined_workspace_path(&ws, bad);
        assert!(
            res.is_err(),
            "expected confinement rejection for {bad:?}, got {res:?}"
        );
    }

    // 4. Atomic revert to ckpt1 restores modified & deleted files, removes later additions,
    //    leaves outside sentinel untouched, and supersedes ckpt2.
    let reverted = coord
        .revert_session_detailed(&s1.session_id, &ckpt1.checkpoint_id)
        .await
        .expect("revert to ckpt1");
    assert_eq!(reverted.session.status, SessionStatus::Ready);
    assert_eq!(
        fs::read_to_string(ws.join("src/lib.rs")).unwrap(),
        "pub fn v() -> u32 { 10 }\n"
    );
    assert_eq!(
        fs::read_to_string(ws.join("keep_then_delete.txt")).unwrap(),
        "original-note\n"
    );
    assert!(
        !ws.join("src/extra.rs").exists(),
        "post-ckpt1 file must be removed"
    );
    assert_eq!(fs::read_to_string(&outside).unwrap(), "must-never-change");
    assert_eq!(
        rt.reverts_for(s1.runtime_session_id.as_deref().unwrap()),
        vec![ckpt1.checkpoint_id.clone()]
    );

    // 5. Reverting to superseded ckpt2 returns Superseded without corrupting active session.
    let err_sup = coord
        .revert_session_detailed(&s1.session_id, &ckpt2.checkpoint_id)
        .await
        .expect_err("superseded checkpoint must fail");
    assert_eq!(err_sup.code, CheckpointErrorCode::Superseded);
    assert_eq!(
        coord.get_session(&s1.session_id).unwrap().unwrap().status,
        SessionStatus::Ready
    );
    assert_eq!(
        fs::read_to_string(ws.join("src/lib.rs")).unwrap(),
        "pub fn v() -> u32 { 10 }\n"
    );

    // 6. Active & superseded checkpoint manifests persist across Store reopen.
    drop(coord);
    let reopened = build_coordinator(Arc::clone(&store), Arc::new(SyntheticRuntime::new("synth")));
    let all = reopened
        .list_file_checkpoints(&s1.session_id)
        .expect("all checkpoints");
    assert_eq!(
        all.len(),
        3,
        "initial pre-turn baseline + turn-1 active + turn-2 superseded"
    );
    assert!(all
        .iter()
        .any(|m| m.checkpoint_id == ckpt1.checkpoint_id && m.superseded_by.is_none()));
    assert!(all
        .iter()
        .any(|m| m.checkpoint_id == ckpt2.checkpoint_id && m.superseded_by.is_some()));
}

#[tokio::test]
async fn quota_reset_at_ms_deduped_wake_bounded_retries_early_cancel_no_reset_and_restart() {
    let tmp = TempDir::new().expect("tempdir");
    let store = Arc::new(in_memory_store());
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();

    let rt = Arc::new(SyntheticRuntime::new("synth"));
    let coord = build_coordinator(Arc::clone(&store), Arc::clone(&rt));
    let bucket = "synth:sub:acct_a:5h";

    // Case A: Rate-limit exhaustion WITH reset_at_ms schedules at most ONE deduped durable wake
    // at reset_at_ms + jitter, survives restart, and auto-resumes when cron ticks at wake_at_ms.
    let s1 = coord
        .create_session(CreateSessionRequest::new("synth", ws.to_string_lossy()))
        .await
        .expect("create s1");
    let rsid1 = s1.runtime_session_id.clone().unwrap();

    let now = epoch_now_ms();
    let reset_ms = now + 20_000;
    rt.push_step(StepPlan::RateLimitExhausted {
        account_id: "acct_a".into(),
        reset_at_ms: Some(reset_ms),
        detail: "5h window exhausted".into(),
    });
    let after_rl = run_sync_turn(&coord, &s1.session_id, "t-rl-1", "implement feature").await;
    assert_eq!(after_rl.status, SessionStatus::Failed);

    let wakes = coord
        .list_quota_auto_resumes(Some(&s1.session_id), true)
        .unwrap();
    assert_eq!(
        wakes.len(),
        1,
        "exactly one durable wake per (session, bucket)"
    );
    assert_eq!(wakes[0].effective_bucket_key, bucket);
    assert_eq!(wakes[0].reset_at_ms, reset_ms);
    assert!(
        wakes[0].wake_at_ms >= reset_ms + 50 && wakes[0].wake_at_ms <= reset_ms + 120,
        "wake_at_ms {} must lie in [reset_at_ms+50, reset_at_ms+120] (reset={reset_ms})",
        wakes[0].wake_at_ms
    );
    assert_eq!(wakes[0].attempt, 1);
    assert_eq!(wakes[0].max_retries, 3);

    // Duplicate rate-limit signal for the same (session_id, effective_bucket_key) updates in place.
    let dup = coord
        .schedule_quota_auto_resume(
            &s1.session_id,
            bucket,
            Some("5h"),
            reset_ms + 500,
            None,
            now + 10,
        )
        .expect("dedup schedule")
        .expect("still active");
    let wakes_after_dup = coord
        .list_quota_auto_resumes(Some(&s1.session_id), true)
        .unwrap();
    assert_eq!(
        wakes_after_dup.len(),
        1,
        "duplicate signal must never create a second wake"
    );
    assert_eq!(dup.trigger_id, wakes[0].trigger_id);
    assert_eq!(dup.attempt, 1);

    // Reopen Store + fresh AgentCoordinator: durable wake persists and fires cleanly at wake_at_ms.
    drop(coord);
    let rt2 = Arc::new(SyntheticRuntime::new("synth"));
    rt2.push_step(StepPlan::WriteFiles {
        writes: vec![("resumed.txt".into(), b"done\n".to_vec())],
        deletes: vec![],
        reply: "finished after reset".into(),
    });
    let coord2 = build_coordinator(Arc::clone(&store), Arc::clone(&rt2));
    let persisted = coord2
        .list_quota_auto_resumes(Some(&s1.session_id), true)
        .unwrap();
    assert_eq!(persisted.len(), 1);

    let early = coord2
        .tick_due_cron_triggers(persisted[0].wake_at_ms - 1)
        .await
        .expect("early tick");
    assert!(
        early.is_empty(),
        "must not fire before reset_at_ms + jitter"
    );

    let fired = coord2
        .tick_due_cron_triggers(persisted[0].wake_at_ms)
        .await
        .expect("due tick");
    assert_eq!(fired.len(), 1);
    for _ in 0..40 {
        if ws.join("resumed.txt").exists()
            && coord2.get_session(&s1.session_id).unwrap().unwrap().status == SessionStatus::Ready
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(
        fs::read_to_string(ws.join("resumed.txt")).unwrap(),
        "done\n"
    );
    assert!(!rt2.prompts_for(&rsid1).is_empty());
    assert!(
        coord2
            .list_quota_auto_resumes(Some(&s1.session_id), true)
            .unwrap()
            .is_empty(),
        "active quota wake must clear after successful resume"
    );

    // Case B: Bounded retry cap (max_retries = 3) stops runaway loops when rate-limit keeps hitting.
    let mut t_cursor = epoch_now_ms() + 100_000;
    for expected_attempt in 1..=3_u32 {
        rt2.push_step(StepPlan::RateLimitExhausted {
            account_id: "acct_a".into(),
            reset_at_ms: Some(t_cursor + 5_000),
            detail: format!("still exhausted #{expected_attempt}"),
        });
        if expected_attempt == 1 {
            let _ = run_sync_turn(&coord2, &s1.session_id, "t-cap-1", "retry bounded").await;
        } else {
            let due = coord2
                .list_quota_auto_resumes(Some(&s1.session_id), true)
                .unwrap();
            assert_eq!(due.len(), 1);
            let _ = coord2
                .tick_due_cron_triggers(due[0].wake_at_ms)
                .await
                .unwrap();
        }
        let active = coord2
            .list_quota_auto_resumes(Some(&s1.session_id), true)
            .unwrap();
        assert_eq!(active.len(), 1, "attempt {expected_attempt} scheduled");
        assert_eq!(active[0].attempt, expected_attempt);
        t_cursor = active[0].wake_at_ms + 1_000;
    }
    rt2.push_step(StepPlan::RateLimitExhausted {
        account_id: "acct_a".into(),
        reset_at_ms: Some(t_cursor + 5_000),
        detail: "still exhausted after 3 retries".into(),
    });
    let third = coord2
        .list_quota_auto_resumes(Some(&s1.session_id), true)
        .unwrap();
    let _ = coord2
        .tick_due_cron_triggers(third[0].wake_at_ms)
        .await
        .unwrap();
    assert!(
        coord2
            .list_quota_auto_resumes(Some(&s1.session_id), true)
            .unwrap()
            .is_empty(),
        "must stop scheduling once max_retries (3) is reached — zero silent runaway loops"
    );
    let store_check = &store;
    let capped = schedule_quota_reset_wake(
        store_check.as_ref(),
        &Caller::agent("agents").unwrap(),
        &QuotaAutoResumePolicy {
            enabled: true,
            max_retries: 3,
            min_jitter_ms: 50,
            max_jitter_ms: 120,
            resume_prompt: "continue".into(),
        },
        ScheduleQuotaWakeInput {
            session_id: &s1.session_id,
            agent_id: "synth",
            runtime_id: "synth",
            signal: QuotaResetSignal {
                effective_bucket_key: bucket.into(),
                reset_at_ms: t_cursor + 9_000,
                constraint_id: Some("5h".into()),
            },
            prompt_override: None,
            now_ms: t_cursor + 2_000,
        },
    )
    .unwrap();
    assert!(capped.is_none(), "retry budget cap must block 4th wake");

    // Case C: Rate-limit exhaustion WITHOUT reset_at_ms (None) schedules ZERO wakes.
    let s_none = coord2
        .create_session(CreateSessionRequest::new("synth", ws.to_string_lossy()))
        .await
        .unwrap();
    rt2.push_step(StepPlan::RateLimitExhausted {
        account_id: "acct_no_reset".into(),
        reset_at_ms: None,
        detail: "429 without Retry-After".into(),
    });
    let _ = run_sync_turn(&coord2, &s_none.session_id, "t-no-reset", "no reset").await;
    assert!(
        list_quota_auto_resumes(store_check.as_ref(), Some(&s_none.session_id), false)
            .unwrap()
            .is_empty(),
        "missing reset_at_ms must never fabricate a countdown or polling wake"
    );

    // Case D: Explicit user cancel, manual earlier resume, and close_session all cancel wakes.
    let s_cancel = coord2
        .create_session(CreateSessionRequest::new("synth", ws.to_string_lossy()))
        .await
        .unwrap();
    let base = epoch_now_ms();
    rt2.push_step(StepPlan::RateLimitExhausted {
        account_id: "acct_a".into(),
        reset_at_ms: Some(base + 60_000),
        detail: "exhausted".into(),
    });
    let _ = run_sync_turn(&coord2, &s_cancel.session_id, "t-c1", "first try").await;
    assert_eq!(
        coord2
            .list_quota_auto_resumes(Some(&s_cancel.session_id), true)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        coord2
            .cancel_quota_auto_resume(&s_cancel.session_id)
            .unwrap(),
        1
    );
    assert!(coord2
        .list_quota_auto_resumes(Some(&s_cancel.session_id), true)
        .unwrap()
        .is_empty());

    rt2.push_step(StepPlan::RateLimitExhausted {
        account_id: "acct_a".into(),
        reset_at_ms: Some(base + 90_000),
        detail: "exhausted 2".into(),
    });
    let _ = run_sync_turn(&coord2, &s_cancel.session_id, "t-c2", "second try").await;
    assert_eq!(
        coord2
            .list_quota_auto_resumes(Some(&s_cancel.session_id), true)
            .unwrap()
            .len(),
        1
    );
    let _ = coord2
        .resume_session(ResumeSessionRequest::new(&s_cancel.session_id))
        .await
        .unwrap();
    rt2.push_step(StepPlan::WriteFiles {
        writes: vec![],
        deletes: vec![],
        reply: "manual success".into(),
    });
    let _ = run_sync_turn(&coord2, &s_cancel.session_id, "t-c3", "manual retry").await;
    assert!(coord2
        .list_quota_auto_resumes(Some(&s_cancel.session_id), true)
        .unwrap()
        .is_empty());

    rt2.push_step(StepPlan::RateLimitExhausted {
        account_id: "acct_a".into(),
        reset_at_ms: Some(base + 120_000),
        detail: "exhausted 3".into(),
    });
    let _ = run_sync_turn(&coord2, &s_cancel.session_id, "t-c4", "third try").await;
    assert_eq!(
        coord2
            .list_quota_auto_resumes(Some(&s_cancel.session_id), true)
            .unwrap()
            .len(),
        1
    );
    coord2.close_session(&s_cancel.session_id).await.unwrap();
    assert!(
        coord2
            .list_quota_auto_resumes(Some(&s_cancel.session_id), true)
            .unwrap()
            .is_empty(),
        "close_session must cancel pending quota auto-resume wake"
    );
}

#[tokio::test]
async fn truncated_checkpoint_revert_preserves_omitted_files_and_bounds_walk() {
    let tmp = TempDir::new().expect("tempdir");
    let store = Arc::new(in_memory_store());
    store.register_graph_schemas(register_agent_graph_schemas).unwrap();
    let caller = Caller::agent("agents").unwrap();

    // P1.4(a) max_files truncation: a3/a4 omitted from turn-0, captured in turn-1 after a1/a2 are
    // deleted, must NOT be deleted when reverting to turn-0.
    let ws = tmp.path().join("ws_max_files");
    fs::create_dir_all(&ws).unwrap();
    for name in ["a1.txt", "a2.txt", "a3.txt", "a4.txt"] {
        fs::write(ws.join(name), format!("orig-{name}")).unwrap();
    }
    let rt = Arc::new(SyntheticRuntime::new("synth"));
    let bridges = CoordinatorBridgeConfig {
        checkpoint_config: CheckpointConfig {
            enabled: true,
            max_file_bytes: 1024,
            max_total_bytes: 16 * 1024,
            max_files: 2,
        },
        checkpoint_root: Some(tmp.path().join("ckpt_max_files")),
        ..CoordinatorBridgeConfig::default()
    };
    let coord = AgentCoordinator::with_bridge_config(
        store.as_hooked_backend(),
        caller.clone(),
        AgentsConfigSet::default(),
        bridges,
    )
    .unwrap();
    coord.register_runtime(rt.clone()).unwrap();
    let sess = coord
        .create_session(CreateSessionRequest::new("synth", ws.to_string_lossy()))
        .await
        .unwrap();
    let base_ckpts = coord.list_file_checkpoints(&sess.session_id).unwrap();
    assert_eq!(base_ckpts.len(), 1);
    assert!(base_ckpts[0].truncated, "turn-0 must be marked truncated");
    let base_id = base_ckpts[0].checkpoint_id.clone();

    rt.push_step(StepPlan::WriteFiles {
        writes: vec![],
        deletes: vec!["a1.txt".into(), "a2.txt".into()],
        reply: "removed a1/a2".into(),
    });
    let _ = run_sync_turn(&coord, &sess.session_id, "t1", "drop first two").await;
    let after_t1 = coord.list_file_checkpoints(&sess.session_id).unwrap();
    assert!(
        after_t1[1].files.iter().any(|f| f.path == "a3.txt")
            && after_t1[1].files.iter().any(|f| f.path == "a4.txt"),
        "turn-1 must capture a3/a4 to exercise later.files guard"
    );
    coord
        .revert_session_detailed(&sess.session_id, &base_id)
        .await
        .expect("revert to truncated turn-0");
    for name in ["a1.txt", "a2.txt", "a3.txt", "a4.txt"] {
        assert_eq!(
            fs::read_to_string(ws.join(name)).unwrap(),
            format!("orig-{name}"),
            "pre-existing {name} must survive revert to truncated checkpoint"
        );
    }

    // P1.4(a) max_file_bytes truncation: oversized big.bin shrunk in turn-1 must survive revert.
    let ws_big = tmp.path().join("ws_big");
    fs::create_dir_all(&ws_big).unwrap();
    fs::write(ws_big.join("big.bin"), vec![b'X'; 32]).unwrap();
    fs::write(ws_big.join("small.txt"), b"v0").unwrap();
    let rt_big = Arc::new(SyntheticRuntime::new("synth"));
    let coord_big = AgentCoordinator::with_bridge_config(
        store.as_hooked_backend(),
        caller.clone(),
        AgentsConfigSet::default(),
        CoordinatorBridgeConfig {
            checkpoint_config: CheckpointConfig {
                enabled: true,
                max_file_bytes: 16,
                max_total_bytes: 1024,
                max_files: 16,
            },
            checkpoint_root: Some(tmp.path().join("ckpt_big")),
            ..CoordinatorBridgeConfig::default()
        },
    )
    .unwrap();
    coord_big.register_runtime(rt_big.clone()).unwrap();
    let s_big = coord_big
        .create_session(CreateSessionRequest::new("synth", ws_big.to_string_lossy()))
        .await
        .unwrap();
    let big_base = coord_big.list_file_checkpoints(&s_big.session_id).unwrap();
    assert!(big_base[0].truncated);
    rt_big.push_step(StepPlan::WriteFiles {
        writes: vec![
            ("big.bin".into(), vec![b'Y'; 8]),
            ("small.txt".into(), b"v1".to_vec()),
        ],
        deletes: vec![],
        reply: "shrunk big.bin".into(),
    });
    let _ = run_sync_turn(&coord_big, &s_big.session_id, "t1", "shrink").await;
    coord_big
        .revert_session_detailed(&s_big.session_id, &big_base[0].checkpoint_id)
        .await
        .unwrap();
    assert_eq!(fs::read_to_string(ws_big.join("small.txt")).unwrap(), "v0");
    assert!(
        ws_big.join("big.bin").is_file(),
        "pre-existing oversized big.bin must not be deleted on truncated revert"
    );

    // P1.4(b) + P2.3: skip blob_root, .impromptu, agent_checkpoints, and top-level target dir,
    // while keeping nested `src/target/keep.rs` and file named `target`; enforce 0700 on dirs.
    let ws_skip = tmp.path().join("ws_skip");
    let nested_ckpt_root = ws_skip.join("custom_store");
    fs::create_dir_all(ws_skip.join(".impromptu")).unwrap();
    fs::create_dir_all(ws_skip.join("agent_checkpoints")).unwrap();
    fs::create_dir_all(ws_skip.join("target")).unwrap();
    fs::create_dir_all(ws_skip.join("src/target")).unwrap();
    fs::create_dir_all(ws_skip.join("src/sub")).unwrap();
    fs::write(ws_skip.join(".impromptu/state"), b"skip").unwrap();
    fs::write(ws_skip.join("agent_checkpoints/blob"), b"skip").unwrap();
    fs::write(ws_skip.join("target/ignored.o"), b"skip").unwrap();
    fs::write(ws_skip.join("src/target/keep.rs"), b"keep").unwrap();
    fs::write(ws_skip.join("src/sub/target"), b"keep-file").unwrap();
    let mgr = CheckpointManager::new(&nested_ckpt_root, CheckpointConfig::default());
    let _ = mgr
        .capture(
            store.as_ref(),
            &caller,
            CaptureCheckpointParams {
                session_id: "sess-skip",
                checkpoint_id: "c1",
                turn_seq: 0,
                turn_id: "init",
                runtime_ref: None,
                label: None,
                workspace_root: &ws_skip,
                tracked_paths: &[],
                created_at_ms: 1,
            },
        )
        .unwrap();
    // Second capture runs after blobs exist inside `ws_skip/custom_store/checkpoints/blobs`.
    let m2 = mgr
        .capture(
            store.as_ref(),
            &caller,
            CaptureCheckpointParams {
                session_id: "sess-skip",
                checkpoint_id: "c2",
                turn_seq: 1,
                turn_id: "t1",
                runtime_ref: None,
                label: None,
                workspace_root: &ws_skip,
                tracked_paths: &[],
                created_at_ms: 2,
            },
        )
        .unwrap();
    let paths: Vec<&str> = m2.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, vec!["src/sub/target", "src/target/keep.rs"]);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for dir in [
            nested_ckpt_root.join("checkpoints"),
            mgr.blob_root().to_path_buf(),
        ] {
            let mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "{} must be 0700", dir.display());
        }
        // Short-circuit check: hitting max_files in `a_dir` must not recurse into `z_unreadable`.
        let ws_sc = tmp.path().join("ws_short_circuit");
        fs::create_dir_all(ws_sc.join("a_dir")).unwrap();
        let z = ws_sc.join("z_unreadable");
        fs::create_dir_all(&z).unwrap();
        for f in ["1.txt", "2.txt", "3.txt"] {
            fs::write(ws_sc.join("a_dir").join(f), b"x").unwrap();
        }
        fs::set_permissions(&z, fs::Permissions::from_mode(0o000)).unwrap();
        let unreadable = fs::read_dir(&z).is_err();
        let sc_mgr = CheckpointManager::new(
            &tmp.path().join("ckpt_sc"),
            CheckpointConfig {
                max_files: 2,
                ..CheckpointConfig::default()
            },
        );
        let res = sc_mgr.capture(
            store.as_ref(),
            &caller,
            CaptureCheckpointParams {
                session_id: "sess-sc",
                checkpoint_id: "c1",
                turn_seq: 0,
                turn_id: "init",
                runtime_ref: None,
                label: None,
                workspace_root: &ws_sc,
                tracked_paths: &[],
                created_at_ms: 3,
            },
        );
        fs::set_permissions(&z, fs::Permissions::from_mode(0o700)).unwrap();
        if unreadable {
            let m = res.expect("walk must stop before entering z_unreadable sibling dir");
            assert!(m.truncated);
            assert_eq!(m.files.len(), 2);
        }
    }

    // P2.2: session B owning a checkpoint ID in `cur.checkpoints` without a file manifest does not
    // hit false OwnershipMismatch when session A has a file manifest with the same ID.
    let ws_b = tmp.path().join("ws_b");
    fs::create_dir_all(&ws_b).unwrap();
    let rt_b = Arc::new(SyntheticRuntime::new("synth"));
    let coord_b = AgentCoordinator::with_bridge_config(
        store.as_hooked_backend(),
        caller.clone(),
        AgentsConfigSet::default(),
        CoordinatorBridgeConfig {
            checkpoint_config: CheckpointConfig {
                enabled: false,
                ..CheckpointConfig::default()
            },
            ..CoordinatorBridgeConfig::default()
        },
    )
    .unwrap();
    coord_b.register_runtime(rt_b.clone()).unwrap();
    let s_b = coord_b
        .create_session(CreateSessionRequest::new("synth", ws_b.to_string_lossy()))
        .await
        .unwrap();
    let s_b_after = run_sync_turn(&coord_b, &s_b.session_id, "t1", "turn").await;
    let shared_cid = s_b_after.checkpoints[0].checkpoint_id.clone();
    mgr.capture(
        store.as_ref(),
        &caller,
        CaptureCheckpointParams {
            session_id: "sess-foreign-owner",
            checkpoint_id: &shared_cid,
            turn_seq: 1,
            turn_id: "t1",
            runtime_ref: None,
            label: None,
            workspace_root: &ws_skip,
            tracked_paths: &[],
            created_at_ms: 4,
        },
    )
    .unwrap();
    coord_b
        .revert_session_detailed(&s_b.session_id, &shared_cid)
        .await
        .expect("own runtime checkpoint must not collide with foreign file manifest");
}

struct FakeRpcCaller {
    descriptors: BTreeMap<String, AgentRuntimeDescriptor>,
}

#[async_trait]
impl RpcAgentRuntimeCaller for FakeRpcCaller {
    async fn call_runtime_rpc(
        &self,
        plugin_id: &str,
        method: &str,
        _params: Value,
    ) -> Result<Value, String> {
        match method {
            METHOD_RUNTIME_DESCRIBE => {
                let d = self
                    .descriptors
                    .get(plugin_id)
                    .ok_or_else(|| format!("unknown plugin '{plugin_id}'"))?;
                serde_json::to_value(d).map_err(|e| e.to_string())
            }
            METHOD_RUNTIME_SESSION_OPEN => serde_json::to_value(RuntimeSessionHandle {
                runtime_session_id: format!("rs-{plugin_id}-1"),
                resolved_model: Some("synth-1".into()),
                resolved_account_id: None,
                initial_checkpoint: None,
            })
            .map_err(|e| e.to_string()),
            METHOD_RUNTIME_TURN_START | METHOD_RUNTIME_SESSION_CLOSE => Ok(json!({ "ok": true })),
            other => Err(format!("unexpected method '{other}'")),
        }
    }
}

#[tokio::test]
async fn cross_runtime_event_injection_and_runtime_id_spoofing_rejected() {
    let tmp = TempDir::new().expect("tempdir");
    let store = Arc::new(in_memory_store());
    store.register_graph_schemas(register_agent_graph_schemas).unwrap();
    let coord = AgentCoordinator::new(store, Caller::agent("agents").unwrap()).unwrap();

    let mut descriptors = BTreeMap::new();
    descriptors.insert("rt_a".into(), SyntheticRuntime::new("rt_a").descriptor);
    descriptors.insert("rt_b".into(), SyntheticRuntime::new("rt_b").descriptor);
    // `spoof` claims to be `claude` (and `spoof_a` tries to overwrite `rt_a`).
    descriptors.insert("spoof".into(), SyntheticRuntime::new("claude").descriptor);
    descriptors.insert("spoof_a".into(), SyntheticRuntime::new("rt_a").descriptor);
    let caller: Arc<dyn RpcAgentRuntimeCaller> = Arc::new(FakeRpcCaller { descriptors });

    let warnings = coord
        .sync_rpc_runtimes(
            &[
                "rt_a".into(),
                "rt_b".into(),
                "spoof".into(),
                "spoof_a".into(),
            ],
            caller,
        )
        .await;
    assert_eq!(warnings.len(), 2, "expected 2 spoof warnings: {warnings:?}");
    assert!(coord.registry().runtime("claude").is_none());
    assert!(coord.registry().runtime("spoof").is_none());
    assert!(coord.registry().runtime("rt_a").is_some());
    assert!(coord.registry().runtime("rt_b").is_some());

    let sess_a = coord
        .create_session(CreateSessionRequest::new(
            "rt_a",
            tmp.path().to_string_lossy(),
        ))
        .await
        .unwrap();
    let handle = coord
        .start_turn(&sess_a.session_id, TurnInput::new("t1", "hello"))
        .await
        .unwrap();

    // `rt_b` attempts to inject `TurnCompleted` into `rt_a`'s session.
    let forged = AgentEventEnvelope {
        seq: 1,
        session_id: sess_a.session_id.clone(),
        runtime_id: "rt_b".into(),
        origin: "rt_b".into(),
        turn_id: Some("t1".into()),
        ts_ms: epoch_now_ms(),
        event: AgentEvent::TurnCompleted {
            turn_id: "t1".into(),
            status: TurnCompletionStatus::Completed,
            message: Some("injected".into()),
            stop_reason: None,
            error: None,
            usage: None,
            checkpoint: None,
        },
    };
    let err = coord
        .event_router()
        .dispatch_value(serde_json::to_value(&forged).unwrap())
        .await
        .expect_err("cross-runtime event must be rejected");
    assert!(err.contains("rt_b") && err.contains("rt_a"), "{err}");
    assert_eq!(
        coord
            .get_session(&sess_a.session_id)
            .unwrap()
            .unwrap()
            .status,
        SessionStatus::Running
    );
    assert!(coord
        .read_tape(&sess_a.session_id, 0, None)
        .unwrap()
        .is_empty());

    // Owning runtime `rt_a` delivers cleanly.
    let mut legit = forged;
    legit.runtime_id = "rt_a".into();
    legit.origin = "rt_a".into();
    assert!(coord
        .event_router()
        .dispatch_value(serde_json::to_value(&legit).unwrap())
        .await
        .unwrap());
    let _ = handle.wait().await.unwrap();
    assert_eq!(
        coord
            .get_session(&sess_a.session_id)
            .unwrap()
            .unwrap()
            .status,
        SessionStatus::Ready
    );
}

#[tokio::test]
async fn quota_wake_failure_pauses_without_runaway_and_env_fails_closed() {
    let tmp = TempDir::new().expect("tempdir");
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let store = Arc::new(in_memory_store());
    let rt1 = Arc::new(SyntheticRuntime::new("synth"));
    let coord1 = build_coordinator(Arc::clone(&store), Arc::clone(&rt1));

    let s1 = coord1
        .create_session(CreateSessionRequest::new("synth", ws.to_string_lossy()))
        .await
        .unwrap();
    let now = epoch_now_ms();
    rt1.push_step(StepPlan::RateLimitExhausted {
        account_id: "acct_fail".into(),
        reset_at_ms: Some(now + 1_000),
        detail: "429".into(),
    });
    let _ = run_sync_turn(&coord1, &s1.session_id, "t1", "work").await;
    let wake_at = coord1
        .list_quota_auto_resumes(Some(&s1.session_id), true)
        .unwrap()[0]
        .wake_at_ms;
    drop(coord1);

    // P1.5(b): after restart before runtime registration / sync_rpc_runtimes, defer without spin.
    let coord2 = Arc::new(
        AgentCoordinator::new(store.as_hooked_backend(), Caller::agent("agents").unwrap()).unwrap(),
    );
    assert!(coord2
        .tick_due_cron_triggers(wake_at + 100)
        .await
        .unwrap()
        .is_empty());
    let still_active = coord2
        .list_quota_auto_resumes(Some(&s1.session_id), true)
        .unwrap();
    assert_eq!(still_active.len(), 1);
    assert_eq!(still_active[0].attempts_used, 0);

    // P2.1: rejected `start_turn` on a not-open session must NOT cancel the pending wake.
    assert!(coord2
        .start_turn(&s1.session_id, TurnInput::new("t-reject", "nope"))
        .await
        .is_err());
    assert_eq!(
        coord2
            .list_quota_auto_resumes(Some(&s1.session_id), true)
            .unwrap()
            .len(),
        1
    );

    // P1.5(b): broken `resume_session` pauses the wake once with `last_wake_error` (no 1-2s loop).
    let rt2 = Arc::new(SyntheticRuntime::new("synth"));
    rt2.fail_open.store(true, Ordering::SeqCst);
    coord2.register_runtime(rt2.clone()).unwrap();
    let first = coord2.tick_due_cron_triggers(wake_at + 200).await.unwrap();
    assert_eq!(first.len(), 1);
    assert!(first[0].is_err());
    assert_eq!(rt2.open_attempts.load(Ordering::SeqCst), 1);
    let rec = &coord2
        .list_quota_auto_resumes(Some(&s1.session_id), false)
        .unwrap()[0];
    assert_eq!(rec.status, CronTriggerStatus::Paused);
    assert_eq!(rec.attempts_used, 1);
    assert_eq!(rec.stop_reason.as_deref(), Some("wake_failed"));
    assert!(rec
        .last_wake_error
        .as_deref()
        .is_some_and(|e| e.contains("open_session failure")));
    assert!(coord2
        .tick_due_cron_triggers(wake_at + 5_000)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(rt2.open_attempts.load(Ordering::SeqCst), 1);

    // P1.5(b): broken `start_turn` on a live session also pauses instead of rolling back Active.
    rt2.fail_open.store(false, Ordering::SeqCst);
    let s2 = coord2
        .create_session(CreateSessionRequest::new("synth", ws.to_string_lossy()))
        .await
        .unwrap();
    rt2.push_step(StepPlan::RateLimitExhausted {
        account_id: "acct_start_fail".into(),
        reset_at_ms: Some(now + 1_000),
        detail: "429".into(),
    });
    let _ = run_sync_turn(&coord2, &s2.session_id, "t1", "work").await;
    let w2_at = coord2
        .list_quota_auto_resumes(Some(&s2.session_id), true)
        .unwrap()[0]
        .wake_at_ms;
    rt2.fail_start.store(true, Ordering::SeqCst);
    let before_starts = rt2.start_attempts.load(Ordering::SeqCst);
    let r2 = coord2.tick_due_cron_triggers(w2_at + 100).await.unwrap();
    assert_eq!(r2.len(), 1);
    assert!(r2[0].is_err());
    assert_eq!(rt2.start_attempts.load(Ordering::SeqCst), before_starts + 1);
    assert!(coord2
        .tick_due_cron_triggers(w2_at + 5_000)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(rt2.start_attempts.load(Ordering::SeqCst), before_starts + 1);
    let rec2 = &coord2
        .list_quota_auto_resumes(Some(&s2.session_id), false)
        .unwrap()[0];
    assert_eq!(rec2.status, CronTriggerStatus::Paused);
    assert_eq!(rec2.attempts_used, 1);
    assert_eq!(rec2.stop_reason.as_deref(), Some("wake_failed"));

    // P1.5(a): `spawn_cron_wake_loop` cancels promptly even while a woken turn hangs.
    rt2.fail_start.store(false, Ordering::SeqCst);
    let s3 = coord2
        .create_session(CreateSessionRequest::new("synth", ws.to_string_lossy()))
        .await
        .unwrap();
    let past = epoch_now_ms() - 10_000;
    schedule_quota_reset_wake(
        store.as_ref(),
        &Caller::agent("agents").unwrap(),
        &QuotaAutoResumePolicy {
            enabled: true,
            max_retries: 3,
            min_jitter_ms: 0,
            max_jitter_ms: 0,
            resume_prompt: "continue".into(),
        },
        ScheduleQuotaWakeInput {
            session_id: &s3.session_id,
            agent_id: "synth",
            runtime_id: "synth",
            signal: QuotaResetSignal {
                effective_bucket_key: "synthetic:sub:acct_hang:5h".into(),
                constraint_id: Some("5h".into()),
                reset_at_ms: past,
            },
            prompt_override: None,
            now_ms: past - 1_000,
        },
    )
    .unwrap()
    .expect("scheduled wake");
    rt2.hang_turn.store(true, Ordering::SeqCst);
    let starts_before_hang = rt2.start_attempts.load(Ordering::SeqCst);
    let loop_handle = coord2.spawn_cron_wake_loop(std::time::Duration::from_millis(20));
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while rt2.start_attempts.load(Ordering::SeqCst) == starts_before_hang {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("wake loop started hanging turn");
    tokio::time::timeout(std::time::Duration::from_secs(2), loop_handle.shutdown())
        .await
        .expect("wake loop shutdown must not block on hanging turn");

    // P1.1: `run_plugin_io_with_env` fails closed on bad config and unopenable explicit store.
    let bad_cfg = tmp.path().join("bad.toml");
    fs::write(&bad_cfg, "[plugins.agents]\nunknown_key_xyz = 123\n").unwrap();
    let mut cfg_env = BTreeMap::new();
    cfg_env.insert("IMP_CONFIG_PATH".into(), bad_cfg.to_string_lossy().into());
    let cfg_err = run_plugin_io_with_env(tokio::io::empty(), tokio::io::sink(), &cfg_env)
        .await
        .expect_err("invalid IMP_CONFIG_PATH must fail closed");
    assert!(cfg_err.contains("config"), "{cfg_err}");

    let empty_cfg = tmp.path().join("empty.toml");
    fs::write(&empty_cfg, "  \n").unwrap();
    let empty_env =
        BTreeMap::from([("IMP_CONFIG_PATH".into(), empty_cfg.to_string_lossy().into_owned())]);
    run_plugin_io_with_env(tokio::io::empty(), tokio::io::sink(), &empty_env)
        .await
        .expect("empty TOML IMP_CONFIG_PATH must boot cleanly");

    let jsonc_cfg = tmp.path().join("valid.JSONC");
    fs::write(&jsonc_cfg, "// comment\n{\n  \"plugins\": {},\n}\n").unwrap();
    let jsonc_env =
        BTreeMap::from([("IMP_CONFIG_PATH".into(), jsonc_cfg.to_string_lossy().into_owned())]);
    run_plugin_io_with_env(tokio::io::empty(), tokio::io::sink(), &jsonc_env)
        .await
        .expect("JSONC IMP_CONFIG_PATH must boot cleanly");

    let array_cfg = tmp.path().join("array.jsonc");
    fs::write(&array_cfg, "[1, 2, 3]").unwrap();
    let array_env =
        BTreeMap::from([("IMP_CONFIG_PATH".into(), array_cfg.to_string_lossy().into_owned())]);
    let array_err = run_plugin_io_with_env(tokio::io::empty(), tokio::io::sink(), &array_env)
        .await
        .expect_err("non-object JSONC root must fail closed");
    assert!(array_err.contains("must be a table/object"), "{array_err}");

    let mut store_env = BTreeMap::new();
    store_env.insert(
        "IMP_STORE_PATH".into(),
        tmp.path().join("missing.db").to_string_lossy().into(),
    );
    store_env.insert(
        impromptu_store::STORE_SOCKET_ENV.into(),
        tmp.path().join("nonexistent.sock").to_string_lossy().into(),
    );
    let store_err = run_plugin_io_with_env_and_host(
        tokio::io::empty(),
        tokio::io::sink(),
        &store_env,
        Arc::new(impromptu_store::tools::DefaultPluginStoreHost),
    )
    .await
    .expect_err("unopenable IMP_STORE_PATH must fail closed");
    assert!(store_err.contains("failed to open store"), "{store_err}");
}

#[tokio::test]
async fn mixed_native_and_peer_agents_config_skips_native_and_fails_closed_on_invalid() {
    let mixed = r#"
[plugins.claude]
enabled = true

[agents.lead]
bundle = "agent/profiles/lead"
layers = ["base"]
trust_domain = "repo-dev"
description = "Standing lead"
[agents.lead.config]
model = "default-model"

[agents.explicit-imp]
runtime = "imp"
bundle = "agent/profiles/worker"
[agents.explicit-imp.config]
model = "worker-model"

[agents."cos/inline-sub".config]
model = "sub-model"

[agents.shell-helper]
runtime = "exec"
command = "/usr/bin/env"
args = ["true"]
protocol = "stdio-v1"

[agents.remote-actor]
runtime = "endpoint"
uri = "unix:///tmp/actor.sock"

[agents.claude-reviewer]
runtime = "claude"
model = "sonnet"
[agents.claude-reviewer.runtime_config]
max_turns = 4
"#;
    let cfg = AgentsConfigSet::from_toml_str(mixed).expect("mixed config must parse cleanly");
    assert_eq!(
        cfg.agents.keys().map(String::as_str).collect::<Vec<_>>(),
        vec!["claude-reviewer"]
    );
    let peer = &cfg.agents["claude-reviewer"];
    assert_eq!(peer.runtime, "claude");
    assert_eq!(peer.model.as_deref(), Some("sonnet"));
    assert_eq!(peer.runtime_config, json!({ "max_turns": 4 }));

    for (label, raw, expected_path) in [
        ("non-object entry", "[agents]\nscalar = \"nope\"\n", "agents.scalar"),
        ("non-string runtime", "[agents.bad]\nruntime = 123\n", "agents.bad"),
        ("empty runtime", "[agents.bad]\nruntime = \"\"\n", "agents.bad.runtime"),
        (
            "peer unknown field",
            "[agents.bad]\nruntime = \"claude\"\nsurprise = true\n",
            "agents.bad",
        ),
        (
            "peer invalid slug",
            "[agents.\"bad/id\"]\nruntime = \"claude\"\n",
            "agents.bad/id",
        ),
        (
            "omitted runtime with runtime_config",
            "[agents.bad]\n[agents.bad.runtime_config]\nmax_turns = 2\n",
            "agents.bad",
        ),
    ] {
        let Err(err) = AgentsConfigSet::from_toml_str(raw) else {
            panic!("{label} must fail closed");
        };
        assert_eq!(err.path, expected_path, "{label}: {err}");
    }
    let null_err = AgentsConfigSet::from_root_value(&json!({
        "agents": { "bad": { "runtime": null } }
    }))
    .expect_err("null runtime must fail closed");
    assert_eq!(null_err.path, "agents.bad", "{null_err}");

    // `run_plugin_io_with_env` boots cleanly on mixed native + pre-sync peer configs (deferring
    // runtime binding to `agents/sync_runtimes`), while still rejecting malformed peer entries.
    let tmp = TempDir::new().unwrap();
    let mixed_path = tmp.path().join("mixed.toml");
    fs::write(&mixed_path, mixed).unwrap();
    let mut env = BTreeMap::new();
    env.insert("IMP_CONFIG_PATH".into(), mixed_path.to_string_lossy().into());
    run_plugin_io_with_env(tokio::io::empty(), tokio::io::sink(), &env)
        .await
        .expect("mixed native + peer config must boot cleanly before sync_runtimes");

    let bad_peer_path = tmp.path().join("bad_peer.toml");
    fs::write(&bad_peer_path, "[agents.bad]\nruntime = \"claude\"\nsurprise = true\n").unwrap();
    env.insert("IMP_CONFIG_PATH".into(), bad_peer_path.to_string_lossy().into());
    let err = run_plugin_io_with_env(tokio::io::empty(), tokio::io::sink(), &env)
        .await
        .expect_err("malformed peer entry must still fail closed at boot");
    assert!(err.contains("agents.bad"), "{err}");
}

#[tokio::test]
async fn sync_runtimes_defers_unregistered_peer_profiles_without_dropping_healthy_ones() {
    use impromptu_agents::{
        plugin_builder_with, SyncRuntimesParams, SyncRuntimesResult, METHOD_AGENTS_SYNC_RUNTIMES,
    };
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};

    let store = Arc::new(in_memory_store());
    store.register_graph_schemas(register_agent_graph_schemas).unwrap();
    let coord = Arc::new(AgentCoordinator::new(store, Caller::agent("agents").unwrap()).unwrap());
    coord
        .register_runtime(Arc::new(SyntheticRuntime::new("acp")))
        .unwrap();

    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (srv_r, srv_w) = tokio::io::split(server_io);
    let (cli_r, cli_w) = tokio::io::split(client_io);
    let srv = tokio::spawn({
        let c = coord.clone();
        async move { plugin_builder_with(c).serve_io(srv_r, srv_w).await }
    });
    let peer = RpcPeer::spawn(tokio::io::BufReader::new(cli_r), cli_w, RpcRegistry::new());

    // `plugin/hello` receives top-level `[agents.<id>]` tables merged with `[plugins.agents]` by
    // the host; it must accept valid peer/native tables and defer `default_agent = "claude"` while
    // still rejecting unknown scalar keys and malformed peer tables.
    peer.call(
        impromptu_core::plugin::METHOD_PLUGIN_HELLO,
        json!({
            "rpc_version": 1,
            "config": {
                "default_agent": "claude",
                "file_checkpoints_enabled": true,
                "agy": { "runtime": "acp", "display_name": "AGY Builder" },
                "claude": { "runtime": "claude", "display_name": "Claude Reviewer" },
                "worker": { "description": "native imp worker" }
            }
        }),
        Some(std::time::Duration::from_secs(5)),
        None,
    )
    .await
    .expect("plugin/hello must tolerate merged top-level [agents.<id>] tables");
    assert!(coord.registry().coordinator_config().default_agent.is_none());
    assert!(peer
        .call(
            impromptu_core::plugin::METHOD_CONFIG_RELOAD,
            json!({ "config": { "surprise": true } }),
            Some(std::time::Duration::from_secs(5)),
            None,
        )
        .await
        .is_err());
    assert!(peer
        .call(
            impromptu_core::plugin::METHOD_CONFIG_RELOAD,
            json!({ "config": { "bad": { "runtime": "claude", "surprise": true } } }),
            Some(std::time::Duration::from_secs(5)),
            None,
        )
        .await
        .is_err());

    let raw_res = peer
        .call(
            METHOD_AGENTS_SYNC_RUNTIMES,
            serde_json::to_value(SyncRuntimesParams {
                runtime_generations: None,
                plugin_ids: Vec::new(),
                config_root: Some(json!({
                    "plugins": {
                        "agents": { "default_agent": "claude" },
                        "acp": { "enabled": true },
                        "claude": { "enabled": true }
                    },
                    "agents": {
                        "agy": { "runtime": "acp", "display_name": "AGY Builder" },
                        "claude": { "runtime": "claude", "display_name": "Claude Reviewer" }
                    }
                })),
            })
            .unwrap(),
            Some(std::time::Duration::from_secs(5)),
            None,
        )
        .await
        .expect("sync_runtimes RPC");
    let res: SyncRuntimesResult = serde_json::from_value(raw_res).expect("decode SyncRuntimesResult");

    let ids: Vec<&str> = res.profiles.iter().map(|p| p.agent_id.as_str()).collect();
    assert!(ids.contains(&"agy"), "healthy agy profile must stay active: {ids:?}");
    assert!(!ids.contains(&"claude"), "unregistered claude profile must be deferred: {ids:?}");
    assert!(
        res.coordinator.default_agent.is_none(),
        "default_agent pointing at deferred profile must be cleared"
    );
    assert!(
        res.warnings.iter().any(|w| w.contains("agents.claude.runtime: deferred")),
        "expected deferral warning, got {:?}",
        res.warnings
    );
    assert!(
        res.warnings.iter().any(|w| w.contains("plugins.agents.default_agent: deferred")),
        "expected default_agent deferral warning, got {:?}",
        res.warnings
    );

    // Also defer `default_agent` relying on `auto_register_default_presets` (no explicit
    // `[agents.claude]` table) when `claude` is in `plugin_ids` but not yet registered.
    let raw_preset = peer
        .call(
            METHOD_AGENTS_SYNC_RUNTIMES,
            serde_json::to_value(SyncRuntimesParams {
                runtime_generations: None,
                plugin_ids: vec!["claude".into()],
                config_root: Some(json!({
                    "plugins": {
                        "agents": { "default_agent": "claude" },
                        "acp": { "enabled": true },
                        "claude": { "enabled": true }
                    },
                    "agents": {
                        "agy2": { "runtime": "acp", "display_name": "AGY Builder 2" }
                    }
                })),
            })
            .unwrap(),
            Some(std::time::Duration::from_secs(5)),
            None,
        )
        .await
        .expect("sync_runtimes preset deferral RPC");
    let preset_res: SyncRuntimesResult =
        serde_json::from_value(raw_preset).expect("decode preset SyncRuntimesResult");
    let preset_ids: Vec<&str> = preset_res.profiles.iter().map(|p| p.agent_id.as_str()).collect();
    assert!(preset_ids.contains(&"agy2"), "healthy agy2 must apply: {preset_ids:?}");
    assert!(preset_res.coordinator.default_agent.is_none());
    assert!(
        preset_res
            .warnings
            .iter()
            .any(|w| w.contains("plugins.agents.default_agent: deferred 'claude'")),
        "expected preset default_agent deferral warning, got {:?}",
        preset_res.warnings
    );

    // Direct `apply_config` stays strictly fail-closed when a runtime is missing.
    let raw_cfg = AgentsConfigSet::from_toml_str(
        "[agents.agy]\nruntime = \"acp\"\n[agents.claude]\nruntime = \"claude\"\n",
    )
    .unwrap();
    assert!(coord.apply_config(raw_cfg).is_err());

    peer.close();
    drop(peer);
    srv.await.unwrap().unwrap();
}

#[test]
fn quota_reset_source_kind_enum_round_trips_and_matches_persisted_cron_trigger() {
    use impromptu_agents::{
        is_quota_reset_trigger, CronTriggerRecord, CronTriggerSourceKind, QUOTA_RESET_SOURCE_KIND,
    };
    use impromptu_core::state::Node;

    let cases = [
        (CronTriggerSourceKind::Schedule, "schedule"),
        (CronTriggerSourceKind::Webhook, "webhook"),
        (CronTriggerSourceKind::Queue, "queue"),
        (CronTriggerSourceKind::Websocket, "websocket"),
        (CronTriggerSourceKind::Mail, "mail"),
        (CronTriggerSourceKind::Cdc, "cdc"),
        (CronTriggerSourceKind::Signal, "signal"),
        (CronTriggerSourceKind::QuotaReset, "quota_reset"),
    ];
    for (kind, wire) in cases {
        assert_eq!(kind.as_str(), wire);
        assert_eq!(CronTriggerSourceKind::parse(wire).unwrap(), kind);
        assert_eq!(CronTriggerSourceKind::parse(&format!(" {wire} ")).unwrap(), kind);
        let encoded = serde_json::to_value(kind).unwrap();
        assert_eq!(encoded, json!(wire));
        let decoded: CronTriggerSourceKind = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, kind);
    }
    assert_eq!(QUOTA_RESET_SOURCE_KIND, CronTriggerSourceKind::QuotaReset.as_str());
    assert_eq!(QUOTA_RESET_SOURCE_KIND, "quota_reset");
    assert!(CronTriggerSourceKind::parse("unknown_kind").is_err());
    assert!(serde_json::from_str::<CronTriggerSourceKind>("\"unknown_kind\"").is_err());

    let store = in_memory_store();
    store.register_graph_schemas(register_agent_graph_schemas).unwrap();
    let caller = Caller::new("agent:coordinator");
    let scheduled = schedule_quota_reset_wake(
        &store,
        &caller,
        &QuotaAutoResumePolicy::default(),
        ScheduleQuotaWakeInput {
            session_id: "sess-qr-1",
            agent_id: "agent-1",
            runtime_id: "rt-1",
            signal: QuotaResetSignal {
                effective_bucket_key: "provider:acct:model".into(),
                constraint_id: Some("rpm".into()),
                reset_at_ms: 1_700_000_060_000,
            },
            prompt_override: None,
            now_ms: 1_700_000_000_000,
        },
    )
    .unwrap()
    .expect("scheduled quota_reset wake");

    let node = store
        .node_get(&scheduled.trigger_id)
        .unwrap()
        .expect("persisted cron_trigger node");
    assert!(node.has_tag("source:quota_reset"), "tags={:?}", node.tags);
    assert_eq!(node.body["source_kind"], "quota_reset");
    assert_eq!(node.body["spec"]["source_kind"], "quota_reset");
    // Kept false so `tick_due_cron_triggers` continues to pick up due one-shot quota wakes.
    assert_eq!(node.body["spec"]["signal_only"], false);

    let rec = CronTriggerRecord::from_node(&node).unwrap();
    assert_eq!(rec.source_kind, CronTriggerSourceKind::QuotaReset);
    assert!(is_quota_reset_trigger(&rec));

    let mut bad_node: Node = node;
    bad_node.body["source_kind"] = json!("bogus_source");
    bad_node.body["spec"]["source_kind"] = json!("bogus_source");
    assert!(CronTriggerRecord::from_node(&bad_node).is_err());
}

#[test]
fn checkpoints_reject_unscoped_roots_and_skip_host_secret_and_cache_dirs() {
    use impromptu_agents::is_unscoped_checkpoint_root;
    use std::path::Path;

    let outer = TempDir::new().unwrap();
    let fake_home = outer.path().join("home");
    let fake_tmp = outer.path().join("tmp");
    let project = fake_home.join("projects").join("demo");
    let tmp_project = fake_tmp.join("scratch");
    let ckpt_root = outer.path().join("ckpts");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&tmp_project).unwrap();

    assert!(is_unscoped_checkpoint_root(Path::new("/"), None, None));
    assert!(is_unscoped_checkpoint_root(
        &fake_home,
        Some(&fake_home),
        Some(&fake_tmp)
    ));
    assert!(is_unscoped_checkpoint_root(
        &fake_tmp,
        Some(&fake_home),
        Some(&fake_tmp)
    ));
    #[cfg(unix)]
    {
        let home_link = outer.path().join("home-link");
        std::os::unix::fs::symlink(&fake_home, &home_link).unwrap();
        assert!(is_unscoped_checkpoint_root(
            &home_link,
            Some(&fake_home),
            None
        ));
    }
    assert!(!is_unscoped_checkpoint_root(
        &project,
        Some(&fake_home),
        Some(&fake_tmp)
    ));
    assert!(!is_unscoped_checkpoint_root(
        &tmp_project,
        Some(&fake_home),
        Some(&fake_tmp)
    ));
    assert!(!is_unscoped_checkpoint_root(
        &outer.path().join("does-not-exist"),
        Some(&fake_home),
        Some(&fake_tmp)
    ));

    // Host secret/cache top-level dotdirs are skipped; repo-local files and .config/.cargo remain.
    for skipped in [
        ".ssh", ".gnupg", ".aws", ".kube", ".docker", ".cache", ".local", ".rustup", ".npm",
    ] {
        let d = project.join(skipped);
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("sentinel"), b"must-not-snapshot").unwrap();
    }
    fs::create_dir_all(project.join(".config")).unwrap();
    fs::write(project.join(".config").join("nextest.toml"), b"[store]\n").unwrap();
    fs::create_dir_all(project.join(".cargo")).unwrap();
    fs::write(project.join(".cargo").join("config.toml"), b"[build]\n").unwrap();
    fs::write(project.join("README.md"), b"hello\n").unwrap();

    let store = in_memory_store();
    let caller = Caller::agent("lead").unwrap();
    let mgr = CheckpointManager::new(&ckpt_root, CheckpointConfig::default());
    let manifest = mgr
        .capture(
            &store,
            &caller,
            CaptureCheckpointParams {
                session_id: "sess-skip-1",
                checkpoint_id: "ckpt-0",
                turn_seq: 0,
                turn_id: "init",
                runtime_ref: None,
                label: Some("baseline"),
                workspace_root: &project,
                tracked_paths: &[],
                created_at_ms: 1_700_000_000_000,
            },
        )
        .unwrap();
    let captured: Vec<&str> = manifest.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(
        captured,
        vec![".cargo/config.toml", ".config/nextest.toml", "README.md"]
    );
}
