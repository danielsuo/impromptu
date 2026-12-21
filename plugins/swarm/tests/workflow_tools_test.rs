//! Behavioral and in-process / out-of-process parity tests for Swarm's canonical typed workflow
//! tools (`task_create`, `task_update`, `task_review`, `channel_subscribe`, `channel_unsubscribe`)
//! built over `Store` graph primitives.

use impromptu_core::{Context, Event, Input};
use impromptu_core::plugin::HostContext;
use impromptu_core::rpc::{RpcPeer, RpcRegistry};
use impromptu_turn::FuncToolExt;
use impromptu_store::rpc::StoreOpenParams;
use impromptu_store::{
    in_memory_store, mint_store_auth_token, read_admin_token_file, run_unix_store_server,
    socket_admin_token_path, Caller, CommitError, Handle, MemoryBackend, NodePutReq, Store,
    StoreRouter, StoreSlot, STORE_ADMIN_TOKEN_ENV, STORE_AUTH_TOKEN_ENV, STORE_SOCKET_ENV,
};
use impromptu_swarm::edges::{
    channel_subscribe, channel_unsubscribe, task_create, task_review, task_update, ChannelSubReq,
    ReviewVerdict, SubscriptionStatus, SubscriptionTargetKind, TaskCreateReq, TaskReviewReq,
    TaskStatus, TaskUpdateReq, SELF_CLAIM_GRACE_MS, STALLED_OWNER_STEAL_MS, TAG_REVIEW, TAG_TASK,
};
use impromptu_swarm::{
    actor_upsert, configure_swarm_store, query_conversation, register_swarm_domain_tools,
    reply_in_store, ActorUpsertReq, ConversationQuery, ReplyReq, Swarm, EDGE_KIND_APPROVES,
    EDGE_KIND_ASSIGNED_TO, EDGE_KIND_RELATES_TO, EDGE_KIND_REQUESTS_CHANGES, EDGE_KIND_REVIEW_BY,
    EDGE_KIND_SUBSCRIBES, EDGE_KIND_WORKING_ON, EVENT_KIND_MESSAGE, EVENT_REVIEW_CHANGES_REQUESTED,
    EVENT_TASK_APPROVED, EVENT_WAKE_DELIVER,
};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Barrier};
use std::time::Duration;

fn clocked_swarm_store(start_ms: i64) -> (Store, Arc<AtomicI64>) {
    let clock = Arc::new(AtomicI64::new(start_ms));
    let clk = Arc::clone(&clock);
    let backend =
        Arc::new(MemoryBackend::new().with_clock(Arc::new(move || clk.load(Ordering::SeqCst))));
    let store = Store::from_backend(backend);
    configure_swarm_store(&store);
    store.install_hook_plugin(&Swarm::default()).unwrap();
    (store, clock)
}

fn swarm_bin() -> PathBuf {
    for p in [option_env!("CARGO_BIN_EXE_impromptu-swarm"), option_env!("IMP_SWARM_BIN_REL")]
        .into_iter()
        .flatten()
    {
        let pb = PathBuf::from(p);
        if pb.exists() {
            return std::fs::canonicalize(&pb).unwrap_or(pb);
        }
    }
    let self_exe = std::env::current_exe().unwrap();
    let dir = self_exe.parent().unwrap();
    for base in [Some(dir), dir.parent()].into_iter().flatten() {
        for name in ["impromptu-swarm", "impromptu_swarm_bin", "impromptu_swarm"] {
            let c = base.join(name);
            if c.exists() {
                return c;
            }
        }
    }
    panic!("could not locate impromptu-swarm binary next to {}", self_exe.display());
}

fn raw_plugin_toml() -> String {
    if let Some(rel) = option_env!("IMP_SWARM_MANIFEST_REL") {
        let p = PathBuf::from(rel);
        if p.exists() {
            return std::fs::read_to_string(&p).unwrap();
        }
    }
    std::fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("plugin.toml")).unwrap()
}

async fn call_inproc_tool(
    store: &Store,
    principal: &str,
    name: &str,
    args: Value,
) -> Result<Value, String> {
    let mut ctx = Context::new();
    let caller = if principal == "store" {
        Caller::store()
    } else {
        Caller::new(principal)
    };
    let router = StoreRouter::new(store.clone(), caller);
    register_swarm_domain_tools(&mut ctx, &router);
    let func = ctx
        .funcs
        .into_iter()
        .find(|f| f.is_tool() && f.name == name)
        .unwrap_or_else(|| panic!("missing in-proc tool {name}"));
    let out = func.invoke(Input::new(name, Event::new("tool.call", args), 1), None).await?;
    Ok(serde_json::from_str(out.as_text().unwrap()).unwrap())
}

#[test]
fn claim_if_unassigned_concurrent_cas_race_has_single_winner() {
    let (store, _clock) = clocked_swarm_store(1_000_000);
    let created = task_create(
        &store,
        &Caller::new("agent:lead"),
        TaskCreateReq {
            title: "Concurrent claim target".into(),
            channel: Some("impromptu".into()),
            priority: Some(1),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(created.task.id, "task-1");
    assert_eq!(created.task.version, 1);

    // Repeat barrier-synchronized multi-worker races across 12 fresh todo tasks: every single
    // task must yield exactly 1 winner and N-1 `CommitError::PreconditionFailed` losers.
    const WORKERS: usize = 6;
    for round in 0..12 {
        let tid = task_create(
            &store,
            &Caller::new("agent:lead"),
            TaskCreateReq {
                title: format!("Race task {round}"),
                ..Default::default()
            },
        )
        .unwrap()
        .task
        .id;

        let barrier = Arc::new(Barrier::new(WORKERS));
        let handles: Vec<_> = (0..WORKERS)
            .map(|idx| {
                let st = store.clone();
                let bar = Arc::clone(&barrier);
                let task_id = tid.clone();
                let caller = Caller::new(format!("agent:w{idx}"));
                std::thread::spawn(move || {
                    bar.wait();
                    task_update(
                        &st,
                        &caller,
                        TaskUpdateReq {
                            task_id,
                            claim_if_unassigned: true,
                            ..Default::default()
                        },
                    )
                })
            })
            .collect();

        let mut winners = Vec::new();
        let mut losers = 0usize;
        for (idx, h) in handles.into_iter().enumerate() {
            match h.join().unwrap() {
                Ok(out) => winners.push((format!("agent:w{idx}"), out)),
                Err(CommitError::PreconditionFailed(_)) => losers += 1,
                Err(other) => panic!("expected PreconditionFailed for loser, got {other:?}"),
            }
        }
        assert_eq!(winners.len(), 1, "round {round}: expected exactly 1 winner");
        assert_eq!(losers, WORKERS - 1, "round {round}: all losers must get PreconditionFailed");

        let (winner, out) = &winners[0];
        assert_eq!(out.owner.as_deref(), Some(winner.as_str()));
        assert!(out.task.has_tag("status:in_progress"));
        assert!(!out.task.has_tag("status:todo"));
        assert_eq!(out.task.body["self_claimed_by"], json!(winner));

        let assigned = store.edge_list_kind(Some(&tid), None, Some(EDGE_KIND_ASSIGNED_TO)).unwrap();
        assert_eq!(assigned.len(), 1);
        assert_eq!(assigned[0].dst, *winner);

        let task_dst = Handle::Node(tid.clone()).as_str();
        let working =
            store.edge_list_kind(None, Some(&task_dst), Some(EDGE_KIND_WORKING_ON)).unwrap();
        assert_eq!(working.len(), 1);
        assert_eq!(working[0].src, *winner);
    }

    // Explicit stale `expected_version` also returns `PreconditionFailed`.
    let err = task_update(
        &store,
        &Caller::new("agent:w0"),
        TaskUpdateReq {
            task_id: "task-1".into(),
            claim_if_unassigned: true,
            expected_version: Some(99),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(matches!(err, CommitError::PreconditionFailed(_)), "got {err:?}");

    // Parked tasks reject self-claim with `PreconditionFailed`.
    task_update(
        &store,
        &Caller::new("agent:lead"),
        TaskUpdateReq {
            task_id: "task-1".into(),
            parked_reason: Some("awaiting dependency".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let parked_err = task_update(
        &store,
        &Caller::new("agent:w0"),
        TaskUpdateReq { task_id: "task-1".into(), claim_if_unassigned: true, ..Default::default() },
    )
    .unwrap_err();
    assert!(matches!(parked_err, CommitError::PreconditionFailed(_)), "got {parked_err:?}");
}

#[test]
fn self_claim_grace_window_and_stalled_owner_steal_boundaries() {
    let t0 = 10_000_000_i64;
    let (store, clock) = clocked_swarm_store(t0);

    // Seed actor nodes at t0 (including a role:lead actor and worker actors).
    actor_upsert(
        &store,
        &Caller::new("human:owner"),
        ActorUpsertReq {
            id: Some("agent:lead".into()),
            tags: vec!["role:lead".into()],
            ..Default::default()
        },
    )
    .unwrap();
    for w in ["agent:w1", "agent:w2", "agent:w3"] {
        actor_upsert(
            &store,
            &Caller::new("human:owner"),
            ActorUpsertReq {
                id: Some(w.into()),
                tags: vec!["role:worker".into()],
                ..Default::default()
            },
        )
        .unwrap();
    }

    // --- 60s self-claim overwrite grace window ---
    let t_grace = task_create(
        &store,
        &Caller::new("agent:lead"),
        TaskCreateReq {
            title: "Grace window task".into(),
            ..Default::default()
        },
    )
    .unwrap()
    .task
    .id;

    task_update(
        &store,
        &Caller::new("agent:w1"),
        TaskUpdateReq {
            task_id: t_grace.clone(),
            claim_if_unassigned: true,
            ..Default::default()
        },
    )
    .unwrap();

    // At +30s and exact +60_000ms boundary, unforced owner overwrite/clear is blocked.
    for delta in [0, 30_000, SELF_CLAIM_GRACE_MS] {
        clock.store(t0 + delta, Ordering::SeqCst);
        let err = task_update(
            &store,
            &Caller::new("agent:lead"),
            TaskUpdateReq {
                task_id: t_grace.clone(),
                owner: Some("agent:w2".into()),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(
            matches!(err, CommitError::PreconditionFailed(_)),
            "delta={delta}: expected PreconditionFailed, got {err:?}"
        );
        let clear_err = task_update(
            &store,
            &Caller::new("agent:lead"),
            TaskUpdateReq {
                task_id: t_grace.clone(),
                owner: Some(String::new()),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(matches!(clear_err, CommitError::PreconditionFailed(_)));
    }

    // Non-lead worker cannot bypass grace window with `force = true`.
    let denied = task_update(
        &store,
        &Caller::new("agent:w2"),
        TaskUpdateReq {
            task_id: t_grace.clone(),
            owner: Some("agent:w2".into()),
            force: true,
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(matches!(denied, CommitError::PermissionDenied(_)), "got {denied:?}");

    // At +60_001ms (> 60s), unforced overwrite succeeds.
    clock.store(t0 + SELF_CLAIM_GRACE_MS + 1, Ordering::SeqCst);
    let reassigned = task_update(
        &store,
        &Caller::new("agent:lead"),
        TaskUpdateReq {
            task_id: t_grace.clone(),
            owner: Some("agent:w2".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(reassigned.owner.as_deref(), Some("agent:w2"));

    // `role:lead` with `force = true` can override inside the 60s grace window.
    let t_force = task_create(
        &store,
        &Caller::new("agent:lead"),
        TaskCreateReq {
            title: "Force override task".into(),
            ..Default::default()
        },
    )
    .unwrap()
    .task
    .id;
    let claim_ts = clock.load(Ordering::SeqCst);
    task_update(
        &store,
        &Caller::new("agent:w2"),
        TaskUpdateReq {
            task_id: t_force.clone(),
            claim_if_unassigned: true,
            ..Default::default()
        },
    )
    .unwrap();
    clock.store(claim_ts + 5_000, Ordering::SeqCst);
    let forced = task_update(
        &store,
        &Caller::new("agent:lead"),
        TaskUpdateReq {
            task_id: t_force,
            owner: Some("agent:w3".into()),
            force: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(forced.owner.as_deref(), Some("agent:w3"));
    assert!(forced.task.body.get("self_claimed_by").is_none());

    // --- >10m stalled-owner steal ---
    // Advance clock well past w1's original actor heartbeat, then give w1 a fresh in_progress
    // task `t_busy` and an assigned todo task `t_queued`: must NOT be stealable at <= 10m!
    let t1 = t0 + 2_000_000;
    clock.store(t1, Ordering::SeqCst);
    let t_busy = task_create(
        &store,
        &Caller::new("agent:lead"),
        TaskCreateReq {
            title: "Owner active card".into(),
            owner: Some("agent:w1".into()),
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
    )
    .unwrap()
    .task
    .id;
    let t_queued = task_create(
        &store,
        &Caller::new("agent:lead"),
        TaskCreateReq {
            title: "Queued card on busy owner".into(),
            owner: Some("agent:w1".into()),
            status: Some(TaskStatus::Todo),
            ..Default::default()
        },
    )
    .unwrap()
    .task
    .id;

    // At +5m and exact +600_000ms (10m), neither `t_queued` nor `t_busy` is stealable.
    for delta in [300_000, STALLED_OWNER_STEAL_MS] {
        clock.store(t1 + delta, Ordering::SeqCst);
        for tid in [&t_queued, &t_busy] {
            let err = task_update(
                &store,
                &Caller::new("agent:w2"),
                TaskUpdateReq {
                    task_id: tid.clone(),
                    claim_if_unassigned: true,
                    ..Default::default()
                },
            )
            .unwrap_err();
            assert!(
                matches!(err, CommitError::PreconditionFailed(_)),
                "delta={delta} tid={tid}: expected PreconditionFailed, got {err:?}"
            );
        }
    }

    // At +600_001ms (> 10m), `agent:w2` steals queued `t_queued` and `agent:w3` steals idle `t_busy`.
    clock.store(t1 + STALLED_OWNER_STEAL_MS + 1, Ordering::SeqCst);
    let stolen_todo = task_update(
        &store,
        &Caller::new("agent:w2"),
        TaskUpdateReq {
            task_id: t_queued.clone(),
            claim_if_unassigned: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(stolen_todo.owner.as_deref(), Some("agent:w2"));
    assert!(stolen_todo.task.has_tag("status:in_progress"));
    let edges = store.edge_list_kind(Some(&t_queued), None, Some(EDGE_KIND_ASSIGNED_TO)).unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].dst, "agent:w2");

    let stolen_active = task_update(
        &store,
        &Caller::new("agent:w3"),
        TaskUpdateReq { task_id: t_busy.clone(), claim_if_unassigned: true, ..Default::default() },
    )
    .unwrap();
    assert_eq!(stolen_active.owner.as_deref(), Some("agent:w3"));
    let busy_edges =
        store.edge_list_kind(Some(&t_busy), None, Some(EDGE_KIND_ASSIGNED_TO)).unwrap();
    assert_eq!(busy_edges.len(), 1);
    assert_eq!(busy_edges[0].dst, "agent:w3");
}

#[test]
fn engine_only_wl_tags_stripped_and_wl_model_preserved_and_updated() {
    let (store, _clock) = clocked_swarm_store(2_000_000);

    // 1. `task_create` without `model` strips all caller-supplied `wl:*` (including `wl:model:*`).
    let plain = task_create(
        &store,
        &Caller::new("agent:lead"),
        TaskCreateReq {
            title: "Strip forged wl tags".into(),
            tags: vec![
                "rust".into(),
                "wl:dispatched".into(),
                "wl:model:forged".into(),
                "WL:LEASE:99".into(),
                "wl".into(),
            ],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(plain.task.has_tag("rust"));
    assert!(
        !plain.task.tags.iter().any(|t| t == "wl" || t.starts_with("wl:")),
        "unexpected wl tag on create: {:?}",
        plain.task.tags
    );

    // 2. `task_create` with explicit `model` sets `wl:model:<id>` while stripping forged `wl:*`.
    let created = task_create(
        &store,
        &Caller::new("agent:lead"),
        TaskCreateReq {
            title: "Model-pinned task".into(),
            tags: vec!["rust".into(), "wl:forged".into(), "wl:model:attacker".into()],
            model: Some("model-pro-max".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let tid = created.task.id.clone();
    assert!(created.task.has_tag("wl:model:model-pro-max"));
    assert!(!created.task.has_tag("wl:forged"));
    assert!(!created.task.has_tag("wl:model:attacker"));
    assert_eq!(created.task.body["model"], json!("model-pro-max"));

    // Engine attaches an additional `wl:lease:run1` lifecycle tag directly on the store.
    store
        .commit_as(
            &Caller::store(),
            &[],
            &[impromptu_store::CommitOp::AddTags {
                id: tid.clone(),
                tags: vec!["wl:lease:run1".into()],
                actor: "store".into(),
            }],
        )
        .unwrap();

    // 3. `task_update` replacing `tags` without `model` strips forged `wl:*` while preserving both
    //    `wl:model:model-pro-max` and `wl:lease:run1`.
    let updated = task_update(
        &store,
        &Caller::new("agent:w1"),
        TaskUpdateReq {
            task_id: tid.clone(),
            tags: Some(vec!["swarm".into(), "wl:evil".into(), "wl:model:hijack".into()]),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(updated.task.has_tag("swarm"));
    assert!(!updated.task.has_tag("rust"));
    assert!(updated.task.has_tag("wl:model:model-pro-max"));
    assert!(updated.task.has_tag("wl:lease:run1"));
    assert!(!updated.task.has_tag("wl:evil"));
    assert!(!updated.task.has_tag("wl:model:hijack"));

    // 4. Explicit `model` parameter updates `wl:model:<id>` (supporting provider:model IDs) and
    //    keeps `wl:lease:run1`; `model: ""` clears `wl:model:*` without touching `wl:lease:run1`.
    let retargeted = task_update(
        &store,
        &Caller::new("agent:lead"),
        TaskUpdateReq {
            task_id: tid.clone(),
            tags: Some(vec!["swarm".into(), "wl:model:spoof".into()]),
            model: Some("codex:gpt-5.4".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(retargeted.task.has_tag("wl:model:codex:gpt-5.4"));
    assert!(!retargeted.task.has_tag("wl:model:model-pro-max"));
    assert!(!retargeted.task.has_tag("wl:model:spoof"));
    assert!(retargeted.task.has_tag("wl:lease:run1"));
    assert_eq!(retargeted.task.body["model"], json!("codex:gpt-5.4"));

    let cleared = task_update(
        &store,
        &Caller::new("agent:lead"),
        TaskUpdateReq {
            task_id: tid,
            model: Some(String::new()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!cleared.task.tags.iter().any(|t| t.starts_with("wl:model:")));
    assert!(cleared.task.body.get("model").is_none());
    assert!(cleared.task.has_tag("wl:lease:run1"));
}

#[test]
fn quiet_active_form_and_steps_updates_suppress_audit_posts_and_validate_bounds() {
    let (store, _clock) = clocked_swarm_store(3_000_000);
    let created = task_create(
        &store,
        &Caller::new("agent:lead"),
        TaskCreateReq {
            title: "Quiet progress card".into(),
            channel: Some("impromptu".into()),
            owner: Some("agent:w1".into()),
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
    )
    .unwrap();
    let tid = created.task.id;
    let thread_id = created.thread_id.unwrap();

    let count_messages = || -> usize {
        query_conversation(
            &store,
            ConversationQuery {
                thread_id: Some(thread_id.clone()),
                ..Default::default()
            },
        )
        .unwrap()
        .len()
    };
    let count_msg_events = || -> usize {
        store
            .events_since(0, Some(500))
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == EVENT_KIND_MESSAGE)
            .count()
    };
    assert_eq!(count_messages(), 1);
    assert_eq!(count_msg_events(), 1);

    // `active_form`-only, `steps`-only, combined `active_form`+`steps`, and `active_form: ""` clear
    // must all suppress `[task]` audit message creation.
    let r1 = task_update(
        &store,
        &Caller::new("agent:w1"),
        TaskUpdateReq {
            task_id: tid.clone(),
            active_form: Some("Running workflow_tools_test".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(r1.audit_post_id.is_none());
    assert_eq!(r1.task.body["active_form"], json!("Running workflow_tools_test"));

    let r2 = task_update(
        &store,
        &Caller::new("agent:w1"),
        TaskUpdateReq {
            task_id: tid.clone(),
            steps: Some(vec!["[x] Plan".into(), "[~] Code".into(), "[ ] Test".into()]),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(r2.audit_post_id.is_none());
    assert_eq!(r2.task.body["steps"].as_array().unwrap().len(), 3);

    let r3 = task_update(
        &store,
        &Caller::new("agent:w1"),
        TaskUpdateReq {
            task_id: tid.clone(),
            active_form: Some("x".repeat(160)),
            steps: Some(vec!["[x] Plan".into(), "[x] Code".into(), "[~] Test".into()]),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(r3.audit_post_id.is_none());
    assert_eq!(count_messages(), 1, "quiet progress updates must emit zero thread audit posts");
    assert_eq!(count_msg_events(), 1, "quiet progress updates must emit zero message events");

    // Validation bounds on `active_form` and `steps`.
    assert!(task_update(
        &store,
        &Caller::new("agent:w1"),
        TaskUpdateReq {
            task_id: tid.clone(),
            active_form: Some("x".repeat(161)),
            ..Default::default()
        },
    )
    .is_err());
    assert!(task_update(
        &store,
        &Caller::new("agent:w1"),
        TaskUpdateReq {
            task_id: tid.clone(),
            steps: Some(vec!["missing checkbox prefix".into()]),
            ..Default::default()
        },
    )
    .is_err());
    assert!(task_update(
        &store,
        &Caller::new("agent:w1"),
        TaskUpdateReq {
            task_id: tid.clone(),
            steps: Some((0..21).map(|i| format!("[ ] step {i}")).collect()),
            ..Default::default()
        },
    )
    .is_err());

    // Combining `status` with `active_form`/`steps` IS audited, and `done` auto-clears `active_form`.
    let r4 = task_update(
        &store,
        &Caller::new("agent:w1"),
        TaskUpdateReq {
            task_id: tid.clone(),
            status: Some(TaskStatus::InReview),
            steps: Some(vec!["[x] Plan".into(), "[x] Code".into(), "[x] Test".into()]),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(r4.audit_post_id.is_some());
    assert_eq!(count_messages(), 2);

    task_review(
        &store,
        &Caller::new("agent:rev1"),
        TaskReviewReq {
            task_id: tid.clone(),
            verdict: ReviewVerdict::Approve,
            comment: Some("ship it".into()),
            store: None,
        },
    )
    .unwrap();
    let done = task_update(
        &store,
        &Caller::new("agent:w1"),
        TaskUpdateReq {
            task_id: tid,
            status: Some(TaskStatus::Done),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(done.task.body.get("active_form").is_none());
    assert!(done.task.body.get("active_form_at_ms").is_none());
}

#[test]
fn atomic_task_review_retracts_prior_opposite_edge_and_drives_review_gate_and_wakes() {
    let (store, _clock) = clocked_swarm_store(4_000_000);
    for a in ["agent:w1", "agent:rev1", "agent:rev2"] {
        actor_upsert(
            &store,
            &Caller::new(a),
            ActorUpsertReq {
                id: Some(a.into()),
                ..Default::default()
            },
        )
        .unwrap();
    }

    let created = task_create(
        &store,
        &Caller::new("agent:lead"),
        TaskCreateReq {
            title: "Reviewed task".into(),
            channel: Some("impromptu".into()),
            owner: Some("agent:w1".into()),
            reviewers: vec!["agent:rev1".into(), "agent:rev2".into()],
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
    )
    .unwrap();
    let tid = created.task.id;
    let task_dst = Handle::Node(tid.clone()).as_str();

    // Moving to `in_review` wakes both listed reviewers via `WakeRouter`.
    task_update(
        &store,
        &Caller::new("agent:w1"),
        TaskUpdateReq {
            task_id: tid.clone(),
            status: Some(TaskStatus::InReview),
            ..Default::default()
        },
    )
    .unwrap();
    let wake_targets: BTreeSet<String> = store
        .events_since(0, Some(500))
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == EVENT_WAKE_DELIVER && e.payload["reason"] == "review_requested")
        .map(|e| e.target)
        .collect();
    assert_eq!(
        wake_targets,
        ["agent:rev1".to_string(), "agent:rev2".to_string()].into_iter().collect()
    );

    // Self-approval by assignee `agent:w1` is vetoed atomically: zero review node or edge leaked.
    let reviews_before = store
        .node_query(impromptu_store::NodeQuery {
            tags: vec![TAG_REVIEW.into()],
            ..Default::default()
        })
        .unwrap()
        .len();
    assert!(task_review(
        &store,
        &Caller::new("agent:w1"),
        TaskReviewReq {
            task_id: tid.clone(),
            verdict: ReviewVerdict::Approve,
            comment: Some("self lgtm".into()),
            store: None,
        },
    )
    .is_err());
    assert_eq!(
        store
            .node_query(impromptu_store::NodeQuery {
                tags: vec![TAG_REVIEW.into()],
                ..Default::default()
            })
            .unwrap()
            .len(),
        reviews_before
    );
    assert!(store
        .edge_list_kind(None, Some(&task_dst), Some(EDGE_KIND_APPROVES))
        .unwrap()
        .is_empty());

    // `rev1` requests changes -> atomic review node + `relates_to` + `requests_changes` edge, and
    // `ReviewGate` moves the task back to `status:in_progress`.
    let r_changes = task_review(
        &store,
        &Caller::new("agent:rev1"),
        TaskReviewReq {
            task_id: tid.clone(),
            verdict: ReviewVerdict::Changes,
            comment: Some("handle empty slice".into()),
            store: None,
        },
    )
    .unwrap();
    assert_eq!(r_changes.verdict, ReviewVerdict::Changes);
    assert_eq!(r_changes.retracted_verdict, None);
    assert_eq!(r_changes.approvals, 0);
    assert_eq!(r_changes.outstanding_changes, 1);
    assert_eq!(r_changes.required_approvals, 2);
    assert!(r_changes.review.has_tag(TAG_REVIEW));
    assert!(r_changes.review.has_tag("verdict:changes"));
    assert_eq!(r_changes.edge.kind, EDGE_KIND_REQUESTS_CHANGES);
    assert!(r_changes.task.has_tag("status:in_progress"));
    assert_eq!(
        store
            .edge_list_kind(Some(&r_changes.review.id), Some(&task_dst), Some(EDGE_KIND_RELATES_TO))
            .unwrap()
            .len(),
        1
    );
    assert!(store
        .events_since(0, Some(500))
        .unwrap()
        .iter()
        .any(|e| e.kind == EVENT_REVIEW_CHANGES_REQUESTED && e.target == tid));

    // Worker re-submits for review; `rev1` now approves -> atomically retracts `requests_changes`,
    // records `approves` (1/2 -> stays `in_review`); `rev2` approves -> 2/2 -> `status:approved`.
    task_update(
        &store,
        &Caller::new("agent:w1"),
        TaskUpdateReq {
            task_id: tid.clone(),
            status: Some(TaskStatus::InReview),
            ..Default::default()
        },
    )
    .unwrap();
    let r_app1 = task_review(
        &store,
        &Caller::new("agent:rev1"),
        TaskReviewReq {
            task_id: tid.clone(),
            verdict: ReviewVerdict::Approve,
            comment: Some("fix verified".into()),
            store: None,
        },
    )
    .unwrap();
    assert_eq!(r_app1.retracted_verdict, Some(ReviewVerdict::Changes));
    assert_eq!(r_app1.approvals, 1);
    assert_eq!(r_app1.outstanding_changes, 0);
    assert!(r_app1.task.has_tag("status:in_review"));
    assert!(store
        .edge_list_kind(None, Some(&task_dst), Some(EDGE_KIND_REQUESTS_CHANGES))
        .unwrap()
        .is_empty());

    let r_app2 = task_review(
        &store,
        &Caller::new("agent:rev2"),
        TaskReviewReq {
            task_id: tid.clone(),
            verdict: ReviewVerdict::Approve,
            comment: None,
            store: None,
        },
    )
    .unwrap();
    assert_eq!(r_app2.retracted_verdict, None);
    assert_eq!(r_app2.approvals, 2);
    assert!(r_app2.task.has_tag("status:approved"));
    assert!(store
        .events_since(0, Some(500))
        .unwrap()
        .iter()
        .any(|e| e.kind == EVENT_TASK_APPROVED && e.target == tid));

    // `rev2` flips from `approve` -> `changes`: retracts `rev2`'s `approves`, keeps `rev1`'s
    // `approves`, records `rev2`'s `requests_changes`, and demotes `approved -> in_progress`.
    let r_flip = task_review(
        &store,
        &Caller::new("agent:rev2"),
        TaskReviewReq {
            task_id: tid,
            verdict: ReviewVerdict::Changes,
            comment: Some("spotted regression".into()),
            store: None,
        },
    )
    .unwrap();
    assert_eq!(r_flip.retracted_verdict, Some(ReviewVerdict::Approve));
    assert_eq!(r_flip.approvals, 1);
    assert_eq!(r_flip.outstanding_changes, 1);
    assert!(r_flip.task.has_tag("status:in_progress"));
    let remaining_app =
        store.edge_list_kind(None, Some(&task_dst), Some(EDGE_KIND_APPROVES)).unwrap();
    assert_eq!(remaining_app.len(), 1);
    assert_eq!(remaining_app[0].src, "agent:rev1");

    // Unassigning while in `in_review` preserves `working_on(w1 -> task)` so implementer
    // self-approval remains blocked by `ReviewGate`.
    let tid = r_flip.task.id;
    task_update(
        &store,
        &Caller::new("agent:w1"),
        TaskUpdateReq {
            task_id: tid.clone(),
            status: Some(TaskStatus::InReview),
            ..Default::default()
        },
    )
    .unwrap();
    task_update(
        &store,
        &Caller::new("agent:w1"),
        TaskUpdateReq {
            task_id: tid.clone(),
            owner: Some(String::new()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(task_review(
        &store,
        &Caller::new("agent:w1"),
        TaskReviewReq {
            task_id: tid,
            verdict: ReviewVerdict::Approve,
            comment: Some("self-approve after unassign".into()),
            store: None,
        },
    )
    .is_err());
}

#[test]
fn channel_subscribe_and_unsubscribe_manage_edges_sticky_opt_out_and_wake_router() {
    let store = in_memory_store();
    configure_swarm_store(&store);
    store
        .install_hook_plugin(&Swarm {
            attention_cap: impromptu_swarm::AttentionCap {
                window_ms: 0,
                ..Default::default()
            },
            ..Swarm::default()
        })
        .unwrap();
    actor_upsert(
        &store,
        &Caller::new("agent:sub"),
        ActorUpsertReq {
            id: Some("agent:sub".into()),
            meta: Some(json!({ "mentions_only": false, "unsubscribed": ["#impromptu"] })),
            ..Default::default()
        },
    )
    .unwrap();

    // Mutual-exclusion and input validation.
    assert!(channel_subscribe(&store, &Caller::new("agent:sub"), ChannelSubReq::default()).is_err());
    assert!(channel_subscribe(
        &store,
        &Caller::new("agent:sub"),
        ChannelSubReq {
            channel: Some("impromptu".into()),
            thread_id: Some("t-1".into()),
            store: None,
        },
    )
    .is_err());
    assert!(channel_subscribe(
        &store,
        &Caller::new("agent:sub"),
        ChannelSubReq {
            channel: None,
            thread_id: Some("channel:impromptu".into()),
            store: None,
        },
    )
    .is_err());

    // Subscribe to `#Impromptu` -> canonical `channel:impromptu`, clears legacy `#impromptu` opt-out,
    // idempotent on repeat, and triggers subscription wake on channel post.
    let sub1 = channel_subscribe(
        &store,
        &Caller::new("agent:sub"),
        ChannelSubReq { channel: Some("#Impromptu".into()), ..Default::default() },
    )
    .unwrap();
    assert_eq!(sub1.status, SubscriptionStatus::Subscribed);
    assert_eq!(sub1.target_type, SubscriptionTargetKind::Channel);
    assert_eq!(sub1.target_id, "main");
    assert_eq!(sub1.scope, "channel:main");
    assert!(sub1.changed);
    assert!(!sub1.opt_out);

    let sub_dup = channel_subscribe(
        &store,
        &Caller::new("agent:sub"),
        ChannelSubReq { channel: Some("channel:impromptu".into()), ..Default::default() },
    )
    .unwrap();
    assert!(!sub_dup.changed);

    let sub_wakes = || -> usize {
        store
            .events_since(0, Some(500))
            .unwrap()
            .into_iter()
            .filter(|e| {
                e.kind == EVENT_WAKE_DELIVER
                    && e.target == "agent:sub"
                    && e.payload["reason"] == "subscription"
            })
            .count()
    };

    store
        .node_put(
            &Caller::new("agent:lead"),
            NodePutReq {
                id: Some("post-1".into()),
                tags: vec!["message".into(), "channel:impromptu".into()],
                body: json!({ "text": "hello channel" }),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(sub_wakes(), 1);

    // Unsubscribe atomically drops `subscribes` edge AND records sticky `meta.opt_out`.
    let unsub = channel_unsubscribe(
        &store,
        &Caller::new("agent:sub"),
        ChannelSubReq { channel: Some("impromptu".into()), ..Default::default() },
    )
    .unwrap();
    assert_eq!(unsub.status, SubscriptionStatus::Unsubscribed);
    assert!(unsub.changed);
    assert!(unsub.opt_out);
    assert!(store
        .edge_list_kind(Some("agent:sub"), Some("node:channel:main"), Some(EDGE_KIND_SUBSCRIBES))
        .unwrap()
        .is_empty());
    let actor_node = store.node_get("agent:sub").unwrap().unwrap();
    assert_eq!(actor_node.body.pointer("/meta/opt_out"), Some(&json!(["channel:main"])));
    // Unrelated meta keys (`mentions_only: false`) are preserved.
    assert_eq!(actor_node.body.pointer("/meta/mentions_only"), Some(&json!(false)));

    // Even if a stray `subscribes` edge is re-inserted externally, sticky `meta.opt_out` blocks wakes.
    store
        .edge_put_kind(
            &Caller::new("agent:sub"),
            "agent:sub",
            &Handle::Node("channel:main".into()),
            EDGE_KIND_SUBSCRIBES,
        )
        .unwrap();
    // With `window_ms = 0`, zero coalescing occurs — suppression is due solely to sticky opt_out.
    store
        .node_put(
            &Caller::new("agent:lead"),
            NodePutReq {
                id: Some("post-2".into()),
                tags: vec!["message".into(), "channel:impromptu".into()],
                body: json!({ "text": "suppressed by sticky opt-out" }),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(sub_wakes(), 1, "sticky opt_out must suppress wake delivery");

    // Re-subscribing clears `meta.opt_out` and restores wakes; thread subscribe/unsubscribe works too.
    channel_subscribe(
        &store,
        &Caller::new("agent:sub"),
        ChannelSubReq { channel: Some("impromptu".into()), ..Default::default() },
    )
    .unwrap();
    assert!(store.node_get("agent:sub").unwrap().unwrap().body.pointer("/meta/opt_out").is_none());
    store
        .node_put(
            &Caller::new("agent:lead"),
            NodePutReq {
                id: Some("post-3".into()),
                tags: vec!["message".into(), "channel:impromptu".into()],
                body: json!({ "text": "wakes resume after re-subscribe" }),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(sub_wakes(), 2);

    let tsub = channel_subscribe(
        &store,
        &Caller::new("agent:sub"),
        ChannelSubReq {
            thread_id: Some("post-1".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(tsub.target_type, SubscriptionTargetKind::Thread);
    assert_eq!(tsub.scope, "post-1");
    reply_in_store(
        &store,
        &Caller::new("agent:lead"),
        ReplyReq {
            thread_id: Some("post-1".into()),
            body: "thread follow-up".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(sub_wakes(), 3);
    let tunsub = channel_unsubscribe(
        &store,
        &Caller::new("agent:sub"),
        ChannelSubReq { thread_id: Some("post-1".into()), ..Default::default() },
    )
    .unwrap();
    assert!(tunsub.changed && tunsub.opt_out);
    assert_eq!(
        store.node_get("agent:sub").unwrap().unwrap().body.pointer("/meta/opt_out"),
        Some(&json!(["post-1"]))
    );
}

#[tokio::test]
async fn multi_store_routing_and_reserved_store_principal_rejection() {
    let primary = in_memory_store();
    configure_swarm_store(&primary);
    let secondary = in_memory_store();
    configure_swarm_store(&secondary);
    let router = StoreRouter::from_stores(vec![
        StoreSlot {
            alias: "default".into(),
            store: primary.clone(),
            default_caller: Caller::new("agent:lead"),
            primary: true,
        },
        StoreSlot {
            alias: "sec".into(),
            store: secondary.clone(),
            default_caller: Caller::new("agent:lead"),
            primary: false,
        },
    ])
    .unwrap();
    let mut ctx = Context::new();
    register_swarm_domain_tools(&mut ctx, &router);
    let create_fn = ctx.funcs.iter().find(|f| f.name == "task_create").unwrap();
    let out = create_fn
        .invoke(
            Input::new(
                "task_create",
                Event::new("tool.call", json!({ "store": "sec", "title": "Secondary task" })),
                1,
            ),
            None,
        )
        .await
        .unwrap();
    let val: Value = serde_json::from_str(out.as_text().unwrap()).unwrap();
    let tid = val["task"]["id"].as_str().unwrap();
    assert!(primary.node_get(tid).unwrap().is_none());
    assert!(secondary.node_get(tid).unwrap().is_some());

    // Reserved `"store"` principal is rejected on all 5 workflow tools.
    for (tool, args) in [
        ("task_create", json!({ "title": "x" })),
        ("task_update", json!({ "task_id": tid, "title": "y" })),
        ("task_review", json!({ "task_id": tid, "verdict": "approve" })),
        ("channel_subscribe", json!({ "channel": "general" })),
        ("channel_unsubscribe", json!({ "channel": "general" })),
    ] {
        let err = call_inproc_tool(&secondary, "store", tool, args).await.unwrap_err();
        assert!(
            err.contains("PermissionDenied") && err.contains("store"),
            "{tool} must reject reserved store principal, got: {err}"
        );
    }
}

#[derive(Debug, PartialEq, Eq)]
struct WorkflowSnapshot {
    task_tags: Vec<String>,
    task_status_body: String,
    task_owner: String,
    task_model: String,
    task_steps: Vec<String>,
    has_active_form: bool,
    assigned_to: Vec<String>,
    review_by: Vec<String>,
    approves: Vec<String>,
    requests_changes: Vec<String>,
    review_verdicts: Vec<Vec<String>>,
    audit_count_after_quiet: usize,
    audit_count_final: usize,
    loser_precondition_failed: bool,
    unsub_opt_out: Vec<String>,
    resub_has_edge: bool,
    resub_opt_out_cleared: bool,
}

async fn run_workflow_scenario<F, Fut>(store: &Store, mut call: F) -> WorkflowSnapshot
where
    F: FnMut(&'static str, &'static str, Value) -> Fut,
    Fut: std::future::Future<Output = Result<Value, String>>,
{
    // 1. Create task with forged `wl:*` tags + explicit `model` + reviewer.
    let created = call(
        "agent:lead",
        "task_create",
        json!({
            "title": "Parity workflow card",
            "description": "Verify in-proc == OOP impromptu-swarm",
            "channel": "#Impromptu",
            "priority": 0,
            "tags": ["phase0", "wl:forged", "wl:model:spoof"],
            "reviewers": ["agent:rev1"],
            "model": "model-beta-high",
            "acceptance": ["in-proc and OOP match 1:1"]
        }),
    )
    .await
    .unwrap();
    let tid = created["task"]["id"].as_str().unwrap().to_string();
    let thread_id = created["thread_id"].as_str().unwrap().to_string();

    // 2. Worker w1 self-claims; worker w2 loses with PreconditionFailed.
    let claimed =
        call("agent:w1", "task_update", json!({ "task_id": tid, "claim_if_unassigned": true }))
            .await
            .unwrap();
    assert_eq!(claimed["owner"], json!("agent:w1"));
    let loser_err =
        call("agent:w2", "task_update", json!({ "task_id": tid, "claim_if_unassigned": true }))
            .await
            .unwrap_err();
    let loser_precondition_failed = loser_err.contains("PreconditionFailed");

    // 3. Quiet `active_form` + `steps` updates suppress thread audit posts.
    let audits_before = query_conversation(
        store,
        ConversationQuery { thread_id: Some(thread_id.clone()), ..Default::default() },
    )
    .unwrap()
    .len();
    let q1 = call(
        "agent:w1",
        "task_update",
        json!({
            "task_id": tid,
            "active_form": "Implementing tools",
            "steps": ["[x] Research", "[~] Implement", "[ ] Verify"]
        }),
    )
    .await
    .unwrap();
    assert!(q1.get("audit_post_id").is_none());
    let audit_count_after_quiet = query_conversation(
        store,
        ConversationQuery {
            thread_id: Some(thread_id.clone()),
            ..Default::default()
        },
    )
    .unwrap()
    .len();
    assert_eq!(audit_count_after_quiet, audits_before);

    // 4. Tag update attempts to inject `wl:*` -> stripped while preserving `wl:model:model-beta-high`,
    //    and moves card to `in_review`.
    call(
        "agent:w1",
        "task_update",
        json!({
            "task_id": tid,
            "status": "in_review",
            "tags": ["phase0", "verified", "wl:injected"],
            "steps": ["[x] Research", "[x] Implement", "[x] Verify"]
        }),
    )
    .await
    .unwrap();

    // 5. Reviewer requests changes -> `ReviewGate` flips to `in_progress`; worker re-submits;
    //    same reviewer approves -> retracts `requests_changes` and flips to `approved`.
    let rev_changes = call(
        "agent:rev1",
        "task_review",
        json!({ "task_id": tid, "verdict": "changes", "comment": "tighten helper" }),
    )
    .await
    .unwrap();
    assert_eq!(rev_changes["verdict"], json!("changes"));
    let post_changes = store.node_get(&tid).unwrap().unwrap();
    assert!(
        post_changes.has_tag("status:in_progress"),
        "expected status:in_progress after changes review, got tags={:?} edges={:?}",
        post_changes.tags,
        store.edge_list_kind(None, None, Some(EDGE_KIND_REQUESTS_CHANGES)).unwrap()
    );

    call("agent:w1", "task_update", json!({ "task_id": tid, "status": "in_review" }))
        .await
        .unwrap();
    let rev_approve = call(
        "agent:rev1",
        "task_review",
        json!({ "task_id": tid, "verdict": "approve", "comment": "LGTM" }),
    )
    .await
    .unwrap();
    assert_eq!(rev_approve["retracted_verdict"], json!("changes"));

    // 6. Channel subscribe -> unsubscribe (sticky opt_out) -> re-subscribe (clears opt_out).
    call("agent:w1", "channel_subscribe", json!({ "channel": "general" })).await.unwrap();
    call("agent:w1", "channel_unsubscribe", json!({ "channel": "general" })).await.unwrap();
    let unsub_opt_out: Vec<String> = store
        .node_get("agent:w1")
        .unwrap()
        .unwrap()
        .body
        .pointer("/meta/opt_out")
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    call("agent:w1", "channel_subscribe", json!({ "channel": "#general" })).await.unwrap();
    let resub_has_edge = !store
        .edge_list_kind(Some("agent:w1"), Some("node:channel:main"), Some(EDGE_KIND_SUBSCRIBES))
        .unwrap()
        .is_empty();
    let resub_opt_out_cleared =
        store.node_get("agent:w1").unwrap().unwrap().body.pointer("/meta/opt_out").is_none();

    let final_task = store.node_get(&tid).unwrap().unwrap();
    assert!(final_task.has_tag(TAG_TASK));
    let task_dst = Handle::Node(tid.clone()).as_str();
    let mut review_verdicts: Vec<Vec<String>> = store
        .node_query(impromptu_store::NodeQuery {
            tags: vec![TAG_REVIEW.into()],
            ..Default::default()
        })
        .unwrap()
        .into_iter()
        .map(|n| n.tags)
        .collect();
    review_verdicts.sort();

    WorkflowSnapshot {
        task_tags: final_task.tags.clone(),
        task_status_body: final_task.body["status"].as_str().unwrap().to_string(),
        task_owner: final_task.body["owner"].as_str().unwrap().to_string(),
        task_model: final_task.body["model"].as_str().unwrap().to_string(),
        task_steps: final_task.body["steps"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect(),
        has_active_form: final_task.body.get("active_form").is_some(),
        assigned_to: store
            .edge_list_kind(Some(&tid), None, Some(EDGE_KIND_ASSIGNED_TO))
            .unwrap()
            .into_iter()
            .map(|e| e.dst)
            .collect(),
        review_by: store
            .edge_list_kind(Some(&tid), None, Some(EDGE_KIND_REVIEW_BY))
            .unwrap()
            .into_iter()
            .map(|e| e.dst)
            .collect(),
        approves: store
            .edge_list_kind(None, Some(&task_dst), Some(EDGE_KIND_APPROVES))
            .unwrap()
            .into_iter()
            .map(|e| e.src)
            .collect(),
        requests_changes: store
            .edge_list_kind(None, Some(&task_dst), Some(EDGE_KIND_REQUESTS_CHANGES))
            .unwrap()
            .into_iter()
            .map(|e| e.src)
            .collect(),
        review_verdicts,
        audit_count_after_quiet,
        audit_count_final: query_conversation(
            store,
            ConversationQuery {
                thread_id: Some(thread_id),
                ..Default::default()
            },
        )
        .unwrap()
        .len(),
        loser_precondition_failed,
        unsub_opt_out,
        resub_has_edge,
        resub_opt_out_cleared,
    }
}

#[tokio::test]
async fn in_process_and_oop_impromptu_swarm_workflow_tools_match_one_to_one() {
    use impromptu_core::plugin::{
        HelloParams,
        ToolCallParams,
        CORE_PLUGIN_RPC_VERSION,
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
        METHOD_TOOLS_CALL,
    };
    use impromptu_turn::plugin::ToolCallResult;

    // --- Arm A: in-process `register_swarm_domain_tools` + in-process `Swarm` hooks ---
    let (inproc_store, _) = clocked_swarm_store(6_000_000);
    let inproc_ref = inproc_store.clone();
    let inproc_snap = run_workflow_scenario(&inproc_store, move |principal, tool, args| {
        let st = inproc_ref.clone();
        async move { call_inproc_tool(&st, principal, tool, args).await }
    })
    .await;

    // --- Arm B: live OOP `impromptu-swarm` binary over armed UDS `RpcStoreServer` + OOP `Swarm` ---
    let tmp = tempfile::tempdir().unwrap();
    let sock_path = tmp.path().join("armed_workflow.sock");
    let db_path = tmp.path().join("workflow.db");
    let cfg_path = tmp.path().join("config.toml");
    let bin = swarm_bin();

    // Load OOP `Swarm` store hooks on the shared backend so both `tools/call` and `ReviewGate` /
    // `WakeRouter` execute out-of-process in real `impromptu-swarm` processes.
    let manifest_dir = tmp.path().join("swarm_plugin");
    std::fs::create_dir_all(&manifest_dir).unwrap();
    let patched_manifest = raw_plugin_toml()
        .replace("cmd = [\"impromptu-swarm\"]", &format!("cmd = [{:?}]", bin.to_string_lossy()));
    assert!(patched_manifest.contains(&*bin.to_string_lossy()));
    let manifest_file = manifest_dir.join("plugin.toml");
    std::fs::write(&manifest_file, patched_manifest).unwrap();
    std::fs::write(
        &cfg_path,
        format!(
            "[store]\npath = {:?}\nsocket = {:?}\nprincipal = \"human:owner\"\n\n[plugins]\npaths = [{:?}]\n\n[plugins.swarm]\nenabled = true\ngrant_manifest = true\n",
            db_path.to_string_lossy(),
            sock_path.to_string_lossy(),
            manifest_dir.to_string_lossy(),
        ),
    )
    .unwrap();

    let mem: Arc<dyn impromptu_store::StoreBackend> = Arc::new(MemoryBackend::new());
    let backing = Store::from_backend(Arc::clone(&mem));
    configure_swarm_store(&backing);
    let hooks = backing.hooks().unwrap().clone();
    let loaded =
        hooks.load_oop_store_plugins(Some(&cfg_path), &[], HostContext::default()).await.unwrap();
    assert_eq!(loaded, 1);

    struct SharedHookedMem {
        backend: Arc<dyn impromptu_store::StoreBackend>,
        hooks: Arc<impromptu_store::StoreHooks>,
    }
    impl impromptu_store::rpc_server::StoreServerOpener for SharedHookedMem {
        fn open(
            &self,
            p: &StoreOpenParams,
        ) -> Result<impromptu_store::rpc_server::OpenedStore, impromptu_core::rpc::RpcError>
        {
            Ok(impromptu_store::rpc_server::OpenedStore {
                backend: Arc::clone(&self.backend),
                backend_name: "memory".into(),
                path: Some(p.target.clone()),
                shared_hooks: Some(Arc::clone(&self.hooks)),
            })
        }
    }
    let opener: Arc<dyn impromptu_store::rpc_server::StoreServerOpener> =
        Arc::new(SharedHookedMem {
            backend: mem,
            hooks,
        });
    let srv_sock = sock_path.clone();
    let srv = tokio::spawn(async move {
        let _ = run_unix_store_server("store", Some("0.1.0"), opener, &srv_sock).await;
    });
    let tok_file = socket_admin_token_path(&sock_path);
    for _ in 0..200 {
        if sock_path.exists() && tok_file.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let secret = read_admin_token_file(&tok_file).expect("read armed UDS secret");

    let oop_snap = run_workflow_scenario(&backing, |principal, tool, args| {
        let bin = bin.clone();
        let sock = sock_path.clone();
        let cfg = cfg_path.clone();
        let db = db_path.clone();
        async move {
            let tok = mint_store_auth_token(&secret, None, principal).unwrap();
            let mut cmd = tokio::process::Command::new(&bin);
            cmd.stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .env_remove("IMP_CONFIG")
                .env_remove("IMP_CONFIG_PATH")
                .env_remove("IMP_STORE_TARGET")
                .env_remove(STORE_ADMIN_TOKEN_ENV)
                .env(STORE_AUTH_TOKEN_ENV, tok)
                .env(STORE_SOCKET_ENV, sock.to_string_lossy().as_ref());
            let mut child = cmd.spawn().unwrap();
            let stdin = child.stdin.take().unwrap();
            let stdout = child.stdout.take().unwrap();
            let peer = RpcPeer::spawn(tokio::io::BufReader::new(stdout), stdin, RpcRegistry::new());
            let to = Some(Duration::from_secs(10));
            peer.call(
                METHOD_PLUGIN_HELLO,
                serde_json::to_value(HelloParams {
                    rpc_version: CORE_PLUGIN_RPC_VERSION,
                    config: json!({}),
                    host: HostContext {
                        config_path: Some(cfg),
                        store_target: Some(db.to_string_lossy().into_owned()),
                        principal: Some(principal.into()),
                        ..Default::default()
                    },
                    ..Default::default()
                })
                .unwrap(),
                to,
                None,
            )
            .await
            .unwrap();
            let res = peer
                .call(
                    METHOD_TOOLS_CALL,
                    serde_json::to_value(ToolCallParams {
                        name: tool.into(),
                        args,
                        turn: 1,
                    })
                    .unwrap(),
                    to,
                    None,
                )
                .await;
            let _ = peer.call(METHOD_PLUGIN_SHUTDOWN, json!({}), to, None).await;
            let _ = child.kill().await;
            let _ = child.wait().await;
            match res {
                Ok(v) => {
                    let tr: ToolCallResult = serde_json::from_value(v).unwrap();
                    Ok(serde_json::from_str(tr.text.as_deref().unwrap()).unwrap())
                }
                Err(e) => Err(format!("{e:?}")),
            }
        }
    })
    .await;
    srv.abort();

    assert_eq!(inproc_snap, oop_snap, "in-process vs OOP impromptu-swarm diverged");
    assert!(inproc_snap.loser_precondition_failed);
    assert!(inproc_snap.task_tags.contains(&"status:approved".to_string()));
    assert!(inproc_snap.task_tags.contains(&"wl:model:model-beta-high".to_string()));
    assert!(!inproc_snap
        .task_tags
        .iter()
        .any(|t| t == "wl:forged" || t == "wl:injected" || t == "wl:model:spoof"));
    assert_eq!(inproc_snap.approves, vec!["agent:rev1".to_string()]);
    assert!(inproc_snap.requests_changes.is_empty());
    assert_eq!(inproc_snap.unsub_opt_out, vec!["channel:main".to_string()]);
    assert!(inproc_snap.resub_has_edge && inproc_snap.resub_opt_out_cleared);
    assert_eq!(inproc_snap.audit_count_after_quiet, 2); // create + claim, zero from quiet update
    assert_eq!(inproc_snap.audit_count_final, 6); // + in_review + changes + in_review + approve
}

#[test]
fn parked_tag_and_reason_survive_status_changes_across_human_store_and_agent_callers() {
    let store = in_memory_store();
    configure_swarm_store(&store);
    store.install_hook_plugin(&Swarm::default()).unwrap();

    // 1. Human-parked task: agent moving `todo -> blocked` succeeds and preserves `parked` + reason;
    //    agent cannot clear human's `parked` tag; human explicitly unparks with `Some("")`.
    let t_human = task_create(
        &store,
        &Caller::new("agent:lead"),
        TaskCreateReq {
            title: "human-parked".into(),
            ..Default::default()
        },
    )
    .unwrap()
    .task;
    task_update(
        &store,
        &Caller::new("human:alice"),
        TaskUpdateReq {
            task_id: t_human.id.clone(),
            parked_reason: Some("hold for release".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let moved = task_update(
        &store,
        &Caller::new("agent:lead"),
        TaskUpdateReq {
            task_id: t_human.id.clone(),
            status: Some(TaskStatus::Blocked),
            ..Default::default()
        },
    )
    .unwrap()
    .task;
    assert!(moved.has_tag("status:blocked") && moved.has_tag("parked"));
    assert_eq!(moved.body["parked_reason"], json!("hold for release"));
    assert!(matches!(
        task_update(
            &store,
            &Caller::new("agent:lead"),
            TaskUpdateReq {
                task_id: t_human.id.clone(),
                parked_reason: Some(String::new()),
                ..Default::default()
            },
        ),
        Err(CommitError::PermissionDenied(_))
    ));
    let unparked = task_update(
        &store,
        &Caller::new("human:alice"),
        TaskUpdateReq {
            task_id: t_human.id,
            parked_reason: Some(String::new()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!unparked.task.has_tag("parked"));
    assert!(unparked.task.body.get("parked_reason").is_none());
    let audit = store.node_get(unparked.audit_post_id.as_deref().unwrap()).unwrap().unwrap();
    assert!(audit.body["body"].as_str().unwrap().contains("unparked"));

    // 2. Store-parked task (as set by `TaskDispatcher`): agent status transition succeeds.
    let t_store = task_create(
        &store,
        &Caller::new("agent:lead"),
        TaskCreateReq { title: "store-parked".into(), ..Default::default() },
    )
    .unwrap()
    .task;
    store.node_add_tags(&Caller::store(), &t_store.id, vec!["parked".into()], None).unwrap();
    let store_moved = task_update(
        &store,
        &Caller::new("agent:lead"),
        TaskUpdateReq {
            task_id: t_store.id,
            status: Some(TaskStatus::Blocked),
            ..Default::default()
        },
    )
    .unwrap()
    .task;
    assert!(store_moved.has_tag("status:blocked") && store_moved.has_tag("parked"));

    // 3. Agent-parked task: status transition preserves `parked` + `parked_reason` until explicit `Some("")`.
    let t_agent = task_create(
        &store,
        &Caller::new("agent:lead"),
        TaskCreateReq {
            title: "agent-parked".into(),
            ..Default::default()
        },
    )
    .unwrap()
    .task;
    task_update(
        &store,
        &Caller::new("agent:lead"),
        TaskUpdateReq {
            task_id: t_agent.id.clone(),
            parked_reason: Some("cap wait".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let agent_moved = task_update(
        &store,
        &Caller::new("agent:lead"),
        TaskUpdateReq {
            task_id: t_agent.id.clone(),
            status: Some(TaskStatus::Blocked),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(agent_moved.task.has_tag("parked"));
    assert_eq!(agent_moved.task.body["parked_reason"], json!("cap wait"));
    let agent_audit =
        store.node_get(agent_moved.audit_post_id.as_deref().unwrap()).unwrap().unwrap();
    assert!(!agent_audit.body["body"].as_str().unwrap().contains("unparked"));
    let agent_cleared = task_update(
        &store,
        &Caller::new("agent:lead"),
        TaskUpdateReq {
            task_id: t_agent.id,
            parked_reason: Some(String::new()),
            ..Default::default()
        },
    )
    .unwrap()
    .task;
    assert!(!agent_cleared.has_tag("parked"));
    assert!(agent_cleared.body.get("parked_reason").is_none());
}

#[test]
fn task_create_auto_id_gallops_past_1130_tasks_and_stalled_steal_ignores_500_cap() {
    use impromptu_store::CommitOp;
    let (store, clock) = clocked_swarm_store(10_000_000);
    let lead = Caller::new("agent:lead");

    // Seed `task-1..=task-1130` in chunks, then touch `task-1..=task-100` most recently so
    // `NodeQuery` ordered by `updated_at DESC` returns only low-numbered IDs.
    for start in (1..=1130usize).step_by(200) {
        let end = (start + 199).min(1130);
        let ops: Vec<CommitOp> = (start..=end)
            .map(|n| CommitOp::PutNode {
                id: Some(format!("task-{n}")),
                tags: vec!["task".into(), "status:done".into()],
                owner: "agent:lead".into(),
                body: json!({ "title": format!("t{n}"), "status": "done" }),
            })
            .collect();
        store.commit_as(&lead, &[], &ops).unwrap();
    }
    clock.fetch_add(5_000, Ordering::SeqCst);
    let touch_ops: Vec<CommitOp> = (1..=100usize)
        .map(|n| CommitOp::PutNode {
            id: Some(format!("task-{n}")),
            tags: vec!["task".into(), "status:done".into()],
            owner: "agent:lead".into(),
            body: json!({ "title": format!("t{n}-touched"), "status": "done" }),
        })
        .collect();
    store.commit_as(&lead, &[], &touch_ops).unwrap();

    // Exact single `commit_as` creation of `task-1131` (read-only O(log N) gallop, no 1,024 cliff).
    let before_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let before_calls_h = Arc::clone(&before_calls);
    store
        .hooks()
        .unwrap()
        .mutate_context(|ctx| {
            ctx.on("commit_counter", ["store.commit.before"], move |_, _| {
                before_calls_h.fetch_add(1, Ordering::SeqCst);
                async { Ok(impromptu_core::Output::default()) }
            });
            Ok(())
        })
        .unwrap();
    let created = task_create(
        &store,
        &lead,
        TaskCreateReq {
            title: "past-1130".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(created.task.id, "task-1131");
    assert_eq!(
        before_calls.load(Ordering::SeqCst),
        1,
        "expected exactly 1 write commit via O(log N) read-only gallop"
    );

    // Seed an 11m-stalled `in_progress` task owned by `agent:busy`, then >510 fresher `in_progress`
    // tasks owned by `agent:other` so `NodeQuery(limit: 500)` omits `agent:busy`'s old task; indexed
    // edge lookup in `owner_is_stalled_for_todo_steal` still finds it and allows stealing `todo-steal`.
    task_create(
        &store,
        &Caller::new("agent:busy"),
        TaskCreateReq {
            id: Some("old-stalled".into()),
            title: "old stalled".into(),
            owner: Some("agent:busy".into()),
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
    )
    .unwrap();
    task_create(
        &store,
        &lead,
        TaskCreateReq {
            id: Some("todo-steal".into()),
            title: "queued behind busy".into(),
            owner: Some("agent:busy".into()),
            ..Default::default()
        },
    )
    .unwrap();
    clock.fetch_add(STALLED_OWNER_STEAL_MS + 1, Ordering::SeqCst);
    for start in (1..=520usize).step_by(200) {
        let end = (start + 199).min(520);
        let ops: Vec<CommitOp> = (start..=end)
            .map(|n| CommitOp::PutNode {
                id: Some(format!("fresh-ip-{n}")),
                tags: vec!["task".into(), "status:in_progress".into()],
                owner: "agent:other".into(),
                body: json!({ "title": "fresh", "status": "in_progress", "owner": "agent:other" }),
            })
            .collect();
        store.commit_as(&Caller::new("agent:other"), &[], &ops).unwrap();
    }
    let stolen = task_update(
        &store,
        &Caller::new("agent:helper"),
        TaskUpdateReq {
            task_id: "todo-steal".into(),
            claim_if_unassigned: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(stolen.owner.as_deref(), Some("agent:helper"));
    assert!(stolen.task.has_tag("status:in_progress"));
}

#[test]
fn reverse_assigned_to_and_review_by_edges_retract_for_self_and_fail_closed_for_others() {
    let (store, clock) = clocked_swarm_store(20_000_000);
    let task = task_create(
        &store,
        &Caller::new("agent:lead"),
        TaskCreateReq {
            title: "reverse-edge task".into(),
            ..Default::default()
        },
    )
    .unwrap()
    .task;
    let task_h = Handle::Node(task.id.clone());
    let task_dst = task_h.as_str();

    // `agent:w1` self-asserts reverse `agent:w1 --assigned_to--> node:task-1`.
    store
        .edge_put_kind(&Caller::new("agent:w1"), "agent:w1", &task_h, EDGE_KIND_ASSIGNED_TO)
        .unwrap();

    // Third parties (including human & stalled steal) cannot retract `w1`'s actor-subject edge and
    // fail closed with `PermissionDenied` without mutating the task node.
    let v_before = store.node_get(&task.id).unwrap().unwrap().version;
    for caller in ["agent:lead", "human:alice"] {
        assert!(matches!(
            task_update(
                &store,
                &Caller::new(caller),
                TaskUpdateReq {
                    task_id: task.id.clone(),
                    owner: Some(String::new()),
                    ..Default::default()
                },
            ),
            Err(CommitError::PermissionDenied(_))
        ));
    }
    actor_upsert(
        &store,
        &Caller::new("agent:w1"),
        ActorUpsertReq {
            id: Some("agent:w1".into()),
            ..Default::default()
        },
    )
    .unwrap();
    clock.fetch_add(STALLED_OWNER_STEAL_MS + 1, Ordering::SeqCst);
    assert!(matches!(
        task_update(
            &store,
            &Caller::new("agent:w2"),
            TaskUpdateReq {
                task_id: task.id.clone(),
                claim_if_unassigned: true,
                ..Default::default()
            },
        ),
        Err(CommitError::PermissionDenied(_))
    ));
    assert_eq!(store.node_get(&task.id).unwrap().unwrap().version, v_before);

    // `agent:w1` unassigning itself retracts its own reverse edge cleanly, enabling `agent:w2` claim.
    let cleared = task_update(
        &store,
        &Caller::new("agent:w1"),
        TaskUpdateReq {
            task_id: task.id.clone(),
            owner: Some(String::new()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(cleared.owner, None);
    assert!(store
        .edge_list_kind(None, Some(&task_dst), Some(EDGE_KIND_ASSIGNED_TO))
        .unwrap()
        .is_empty());
    let claimed = task_update(
        &store,
        &Caller::new("agent:w2"),
        TaskUpdateReq {
            task_id: task.id.clone(),
            claim_if_unassigned: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(claimed.owner.as_deref(), Some("agent:w2"));

    // Reverse `agent:rev1 --review_by--> node:task-1`: keeping `rev1` + adding `rev2` succeeds;
    // dropping `rev1` fails closed for `agent:lead`, succeeds for `agent:rev1`.
    store
        .edge_put_kind(&Caller::new("agent:rev1"), "agent:rev1", &task_h, EDGE_KIND_REVIEW_BY)
        .unwrap();
    let added = task_update(
        &store,
        &Caller::new("agent:lead"),
        TaskUpdateReq {
            task_id: task.id.clone(),
            reviewers: Some(vec!["agent:rev1".into(), "agent:rev2".into()]),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(added.reviewers, vec!["agent:rev1".to_string(), "agent:rev2".to_string()]);
    assert!(matches!(
        task_update(
            &store,
            &Caller::new("agent:lead"),
            TaskUpdateReq {
                task_id: task.id.clone(),
                reviewers: Some(vec!["agent:rev2".into()]),
                ..Default::default()
            },
        ),
        Err(CommitError::PermissionDenied(_))
    ));
    let rev_cleared = task_update(
        &store,
        &Caller::new("agent:rev1"),
        TaskUpdateReq {
            task_id: task.id,
            reviewers: Some(Vec::new()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(rev_cleared.reviewers.is_empty());
    assert!(store
        .edge_list_kind(None, Some(&task_dst), Some(EDGE_KIND_REVIEW_BY))
        .unwrap()
        .is_empty());
}

#[test]
fn stale_working_on_edges_pruned_after_third_party_close_preserving_in_review_and_non_task() {
    use impromptu_swarm::actor_get;

    let store = in_memory_store();
    configure_swarm_store(&store);
    store.install_hook_plugin(&Swarm::default()).unwrap();
    actor_upsert(
        &store,
        &Caller::new("agent:w1"),
        ActorUpsertReq {
            id: Some("agent:w1".into()),
            ..Default::default()
        },
    )
    .unwrap();

    // `w1` claims `task-1`, moves `in_review`, `rev1` approves, and `lead` closes `task-1 -> done`.
    let t1 = task_create(
        &store,
        &Caller::new("agent:lead"),
        TaskCreateReq {
            title: "first".into(),
            reviewers: vec!["agent:rev1".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .task;
    task_update(
        &store,
        &Caller::new("agent:w1"),
        TaskUpdateReq {
            task_id: t1.id.clone(),
            claim_if_unassigned: true,
            ..Default::default()
        },
    )
    .unwrap();
    task_update(
        &store,
        &Caller::new("agent:w1"),
        TaskUpdateReq {
            task_id: t1.id.clone(),
            status: Some(TaskStatus::InReview),
            ..Default::default()
        },
    )
    .unwrap();
    task_review(
        &store,
        &Caller::new("agent:rev1"),
        TaskReviewReq {
            task_id: t1.id.clone(),
            verdict: ReviewVerdict::Approve,
            comment: Some("lgtm".into()),
            store: None,
        },
    )
    .unwrap();
    task_update(
        &store,
        &Caller::new("agent:lead"),
        TaskUpdateReq {
            task_id: t1.id.clone(),
            status: Some(TaskStatus::Done),
            ..Default::default()
        },
    )
    .unwrap();

    // `w1` also has `task-2` actively in `in_review` (then unassigned) and a live non-task `doc-1`.
    let t2 = task_create(
        &store,
        &Caller::new("agent:lead"),
        TaskCreateReq {
            title: "still in review".into(),
            reviewers: vec!["agent:rev1".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .task;
    task_update(
        &store,
        &Caller::new("agent:w1"),
        TaskUpdateReq {
            task_id: t2.id.clone(),
            claim_if_unassigned: true,
            ..Default::default()
        },
    )
    .unwrap();
    // Closed `task-1`'s stale `working_on` was already pruned on `task-2` claim!
    assert!(store
        .edge_list_kind(
            Some("agent:w1"),
            Some(&Handle::Node(t1.id).as_str()),
            Some(EDGE_KIND_WORKING_ON),
        )
        .unwrap()
        .is_empty());

    task_update(
        &store,
        &Caller::new("agent:w1"),
        TaskUpdateReq {
            task_id: t2.id.clone(),
            status: Some(TaskStatus::InReview),
            owner: Some(String::new()),
            ..Default::default()
        },
    )
    .unwrap();
    store
        .node_put(
            &Caller::new("agent:w1"),
            NodePutReq {
                id: Some("doc-1".into()),
                tags: vec!["doc".into()],
                body: json!({"title": "scratch"}),
                ..Default::default()
            },
        )
        .unwrap();
    store
        .edge_put_kind(
            &Caller::new("agent:w1"),
            "agent:w1",
            &Handle::Node("doc-1".into()),
            EDGE_KIND_WORKING_ON,
        )
        .unwrap();

    // `w1` claims `task-3`: `t2` (still `in_review`) keeps its `working_on` (self-approve stays blocked)
    // and live non-task `doc-1` keeps its `working_on`.
    let t3 = task_create(
        &store,
        &Caller::new("agent:lead"),
        TaskCreateReq {
            title: "third".into(),
            ..Default::default()
        },
    )
    .unwrap()
    .task;
    task_update(
        &store,
        &Caller::new("agent:w1"),
        TaskUpdateReq {
            task_id: t3.id.clone(),
            claim_if_unassigned: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(task_review(
        &store,
        &Caller::new("agent:w1"),
        TaskReviewReq {
            task_id: t2.id.clone(),
            verdict: ReviewVerdict::Approve,
            comment: None,
            store: None,
        },
    )
    .is_err());
    assert_eq!(
        store
            .edge_list_kind(Some("agent:w1"), Some("node:doc-1"), Some(EDGE_KIND_WORKING_ON))
            .unwrap()
            .len(),
        1
    );

    // Once `rev1` approves `t2`, `doc-1` is removed, and `w1` blocks `t3`, `w1` is completely idle
    // (`actor_get.working_on == None`, zero dangling `working_on` edges).
    task_review(
        &store,
        &Caller::new("agent:rev1"),
        TaskReviewReq {
            task_id: t2.id,
            verdict: ReviewVerdict::Approve,
            comment: Some("approved".into()),
            store: None,
        },
    )
    .unwrap();
    store.node_delete(&Caller::new("agent:w1"), "doc-1", None).unwrap();
    task_update(
        &store,
        &Caller::new("agent:w1"),
        TaskUpdateReq { task_id: t3.id, status: Some(TaskStatus::Blocked), ..Default::default() },
    )
    .unwrap();
    assert!(store
        .edge_list_kind(Some("agent:w1"), None, Some(EDGE_KIND_WORKING_ON))
        .unwrap()
        .is_empty());
    assert_eq!(actor_get(&store, "agent:w1").unwrap().unwrap().working_on, None);
}

#[test]
fn task_review_approve_atomically_flips_in_review_to_approved_without_review_gate_and_is_idempotent(
) {
    // Plain Store with NO ReviewGate hook attached: task_review itself must atomically flip
    // in_review -> approved once quorum is reached with zero outstanding requests_changes.
    let store = in_memory_store();
    let created = task_create(
        &store,
        &Caller::new("agent:lead"),
        TaskCreateReq {
            title: "Atomic approval".into(),
            status: Some(TaskStatus::InReview),
            required_approvals: Some(2),
            ..Default::default()
        },
    )
    .unwrap();
    let tid = created.task.id;

    let r1 = task_review(
        &store,
        &Caller::new("agent:rev1"),
        TaskReviewReq {
            task_id: tid.clone(),
            verdict: ReviewVerdict::Approve,
            comment: Some("lgtm 1".into()),
            store: None,
        },
    )
    .unwrap();
    assert_eq!(r1.approvals, 1);
    assert!(r1.task.has_tag("status:in_review"));

    // Outstanding requests_changes blocks approval even when 2 other reviewers approve.
    task_review(
        &store,
        &Caller::new("agent:rev2"),
        TaskReviewReq {
            task_id: tid.clone(),
            verdict: ReviewVerdict::Changes,
            comment: Some("fix edge case".into()),
            store: None,
        },
    )
    .unwrap();
    let r3 = task_review(
        &store,
        &Caller::new("agent:rev3"),
        TaskReviewReq {
            task_id: tid.clone(),
            verdict: ReviewVerdict::Approve,
            comment: None,
            store: None,
        },
    )
    .unwrap();
    assert_eq!(r3.approvals, 2);
    assert_eq!(r3.outstanding_changes, 1);
    assert!(r3.task.has_tag("status:in_review"));

    // rev2 retracts changes -> approve: atomically flips in_review -> approved and emits once.
    let r2_ok = task_review(
        &store,
        &Caller::new("agent:rev2"),
        TaskReviewReq {
            task_id: tid.clone(),
            verdict: ReviewVerdict::Approve,
            comment: Some("fixed".into()),
            store: None,
        },
    )
    .unwrap();
    assert_eq!(r2_ok.retracted_verdict, Some(ReviewVerdict::Changes));
    assert_eq!(r2_ok.outstanding_changes, 0);
    assert!(r2_ok.task.has_tag("status:approved"));
    assert!(!r2_ok.task.has_tag("status:in_review"));
    assert_eq!(r2_ok.task.body["status"], json!("approved"));

    // Repeated approve is idempotent: stays approved, approvals unchanged, no duplicate event.
    let r2_dup = task_review(
        &store,
        &Caller::new("agent:rev2"),
        TaskReviewReq {
            task_id: tid.clone(),
            verdict: ReviewVerdict::Approve,
            comment: Some("repeat".into()),
            store: None,
        },
    )
    .unwrap();
    assert!(r2_dup.task.has_tag("status:approved"));
    assert_eq!(r2_dup.approvals, 3);
    let approved_events = store
        .events_since(0, Some(200))
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == EVENT_TASK_APPROVED && e.target == tid)
        .count();
    assert_eq!(approved_events, 1);
}

#[test]
fn task_update_sets_validates_and_clears_pending_cl_and_resolution() {
    let store = in_memory_store();
    let created = task_create(
        &store,
        &Caller::new("agent:lead"),
        TaskCreateReq {
            title: "Track pending change".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let tid = created.task.id;

    let set_cl = task_update(
        &store,
        &Caller::new("agent:w1"),
        TaskUpdateReq {
            task_id: tid.clone(),
            pending_cl: Some("cl/4701".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(set_cl.task.body["pending_cl"], json!("cl/4701"));

    assert!(task_update(
        &store,
        &Caller::new("agent:w1"),
        TaskUpdateReq {
            task_id: tid.clone(),
            pending_cl: Some("cl/4701 extra".into()),
            ..Default::default()
        },
    )
    .is_err());

    let cleared = task_update(
        &store,
        &Caller::new("agent:w1"),
        TaskUpdateReq {
            task_id: tid.clone(),
            pending_cl: Some(String::new()),
            resolution: Some("already_shipped".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(cleared.task.body.get("pending_cl").is_none());
    assert_eq!(cleared.task.body["resolution"], json!("already_shipped"));

    let cleared_res = task_update(
        &store,
        &Caller::new("agent:w1"),
        TaskUpdateReq { task_id: tid, resolution: Some(String::new()), ..Default::default() },
    )
    .unwrap();
    assert!(cleared_res.task.body.get("resolution").is_none());
}

#[test]
fn consolidate_main_channel_is_idempotent_preserves_threads_and_emits_zero_spurious_wakes() {
    use impromptu_store::CommitOp;
    let (store, _) = clocked_swarm_store(1_000_000);
    let human = Caller::new("human:owner");
    actor_upsert(
        &store,
        &human,
        ActorUpsertReq {
            id: Some("agent:w1".into()),
            tags: vec!["role:worker".into()],
            ..Default::default()
        },
    )
    .unwrap();
    actor_upsert(
        &store,
        &human,
        ActorUpsertReq {
            id: Some("agent:lead".into()),
            tags: vec!["role:lead".into()],
            ..Default::default()
        },
    )
    .unwrap();

    // Seed legacy multi-channel state: explicit channel nodes, legacy `post` nodes across
    // `general`/`ui-polish`, `channel:impromptu` message with `@w1` mention, threaded reply,
    // `subscribes` + `leads` edges, and legacy `#general` / `#impromptu` opt-outs.
    store
        .commit_as(
            &human,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("channel:ops".into()),
                    tags: vec!["channel".into()],
                    owner: "human:owner".into(),
                    body: json!({"name": "ops"}),
                },
                CommitOp::PutNode {
                    id: Some("legacy-post-1".into()),
                    tags: vec!["post".into(), "ui-polish".into()],
                    owner: "human:owner".into(),
                    body: json!({"text": "UI note", "channel": "ui-polish", "created_ms": 1111}),
                },
                CommitOp::PutNode {
                    id: Some("legacy-reply-1".into()),
                    tags: vec!["post".into()],
                    owner: "human:owner".into(),
                    body: json!({"text": "Reply @w1", "parent_id": "legacy-post-1"}),
                },
                CommitOp::PutNode {
                    id: Some("legacy-msg-1".into()),
                    tags: vec!["message".into(), "channel:impromptu".into()],
                    owner: "human:owner".into(),
                    body: json!({"text": "Ping @w1", "channel": "impromptu"}),
                },
                CommitOp::PutNode {
                    id: Some("legacy-post-bare-channel".into()),
                    tags: vec!["post".into()],
                    owner: "human:owner".into(),
                    body: json!({"text": "Body channel post", "channel": "post"}),
                },
                CommitOp::PutNode {
                    id: Some("legacy-task-1".into()),
                    tags: vec!["task".into(), "status:todo".into(), "channel:ops".into()],
                    owner: "human:owner".into(),
                    body: json!({"title": "Ops task", "channel": "ops"}),
                },
            ],
        )
        .unwrap();
    store
        .commit_as(
            &Caller::new("agent:w1"),
            &[],
            &[CommitOp::PutNode {
                id: Some("legacy-agent-msg-1".into()),
                tags: vec!["message".into(), "channel:impromptu".into()],
                owner: "agent:w1".into(),
                body: json!({"text": "Agent update @lead", "channel": "impromptu"}),
            }],
        )
        .unwrap();
    let orig_reply_ts = store.node_get("legacy-reply-1").unwrap().unwrap().updated_at;
    let orig_msg_ts = store.node_get("legacy-msg-1").unwrap().unwrap().updated_at;

    // Give agent:w1 a legacy `channel:general` opt_out + thread opt_out AND a `leads` edge to `channel:ops`.
    actor_upsert(
        &store,
        &human,
        ActorUpsertReq {
            id: Some("agent:w1".into()),
            tags: vec!["role:worker".into()],
            meta: Some(json!({
                "opt_out": ["channel:general", "node:legacy-post-99"],
                "unsubscribed": ["#ops", "legacy-post-88"]
            })),
            ..Default::default()
        },
    )
    .unwrap();
    store
        .commit_as(
            &Caller::store(),
            &[],
            &[CommitOp::PutEdge {
                actor: "store".into(),
                src: "agent:w1".into(),
                dst: Handle::Node("channel:ops".into()),
                kind: Some("leads".into()),
            }],
        )
        .unwrap();
    store
        .commit_as(
            &Caller::new("agent:w1"),
            &[],
            &[CommitOp::PutEdge {
                actor: "agent:w1".into(),
                src: "agent:w1".into(),
                dst: Handle::Node("channel:ops".into()),
                kind: Some(EDGE_KIND_SUBSCRIBES.into()),
            }],
        )
        .unwrap();

    let seq_before = store.head_seq().unwrap();
    let r1 = impromptu_swarm::consolidate_main_channel(&store).unwrap();
    assert_eq!(r1.deleted_channel_nodes, 1);
    assert_eq!(r1.migrated_messages, 5);
    assert_eq!(r1.migrated_tasks_goals, 2);
    assert_eq!(r1.migrated_actors, 1);
    assert_eq!(r1.migrated_subscriptions, 1);

    // Migration must NOT trigger WakeRouter deliveries for historical @mentions or human posts.
    let wakes: Vec<_> = store
        .events_since(seq_before, None)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == EVENT_WAKE_DELIVER)
        .collect();
    assert!(wakes.is_empty(), "unexpected migration wakes: {wakes:?}");

    assert!(store.node_get("channel:ops").unwrap().is_none_or(|n| n.deleted));
    let p1 = store.node_get("legacy-post-1").unwrap().unwrap();
    assert!(p1.has_tag("post") && p1.has_tag("channel:main") && !p1.has_tag("ui-polish"));
    assert_eq!(p1.body["channel"], json!("main"));
    assert_eq!(p1.body["created_at"], json!(1111));
    let bare_ch = store.node_get("legacy-post-bare-channel").unwrap().unwrap();
    assert!(bare_ch.has_tag("post") && bare_ch.has_tag("channel:main"));
    assert_eq!(bare_ch.body["channel"], json!("main"));
    let agent_msg = store.node_get("legacy-agent-msg-1").unwrap().unwrap();
    assert_eq!(agent_msg.owner, "agent:w1");
    assert!(agent_msg.has_tag("channel:main") && !agent_msg.has_tag("channel:impromptu"));
    let r1_node = store.node_get("legacy-reply-1").unwrap().unwrap();
    assert_eq!(r1_node.body["parent_id"], json!("legacy-post-1"));
    assert_eq!(r1_node.body["created_at"], json!(orig_reply_ts));
    assert!(r1_node.has_tag("post") && r1_node.has_tag("channel:main"));
    let r1_conv = impromptu_swarm::ConversationMessage::from_node(&r1_node).unwrap();
    assert_eq!(r1_conv.thread_id.as_deref(), Some("legacy-post-1"));
    assert_eq!(r1_conv.created_at, orig_reply_ts);
    let m1 = store.node_get("legacy-msg-1").unwrap().unwrap();
    assert!(m1.has_tag("channel:main") && !m1.has_tag("channel:impromptu"));
    assert_eq!(m1.body["created_at"], json!(orig_msg_ts));
    let t1 = store.node_get("legacy-task-1").unwrap().unwrap();
    assert!(t1.has_tag("channel:main") && !t1.has_tag("channel:ops"));
    let w1_actor = store.node_get("agent:w1").unwrap().unwrap();
    assert_eq!(w1_actor.body["meta"]["opt_out"], json!(["node:legacy-post-99"]));
    assert_eq!(w1_actor.body["meta"]["unsubscribed"], json!(["legacy-post-88"]));
    assert!(!store
        .edge_list_kind(Some("agent:w1"), Some("node:channel:main"), Some(EDGE_KIND_SUBSCRIBES))
        .unwrap()
        .is_empty());
    assert!(!store
        .edge_list_kind(Some("agent:w1"), Some("node:channel:main"), Some("leads"))
        .unwrap()
        .is_empty());

    // Idempotent on repeat.
    let r2 = impromptu_swarm::consolidate_main_channel(&store).unwrap();
    assert_eq!(r2, impromptu_swarm::ConsolidateMainChannelReport::default());

    // New `reply_in_store` messages (including with legacy `channel` param) already carry
    // `channel:main` + `created_at` so subsequent `consolidate_main_channel` rewrites 0 nodes.
    let reply_out = impromptu_swarm::reply_in_store(
        &store,
        &Caller::new("agent:w1"),
        impromptu_swarm::ReplyReq {
            body: "clean reply".into(),
            thread_id: Some("legacy-post-1".into()),
            channel: Some("general".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(reply_out.message.has_tag("channel:main"));
    let r3 = impromptu_swarm::consolidate_main_channel(&store).unwrap();
    assert_eq!(r3, impromptu_swarm::ConsolidateMainChannelReport::default());

    // `query_conversation` accepts optional legacy `channel` and is not starved by `any_tags`
    // shared across 500 non-message nodes.
    let noise_ops: Vec<CommitOp> = (0..500)
        .map(|i| CommitOp::PutNode {
            id: Some(format!("noise-tag-{i}")),
            tags: vec!["task".into(), "urgent".into()],
            owner: "human:owner".into(),
            body: json!({"title": format!("n{i}")}),
        })
        .collect();
    store.commit_as(&human, &[], &noise_ops).unwrap();
    store
        .commit_as(
            &Caller::new("agent:w1"),
            &[],
            &[CommitOp::PutNode {
                id: Some("urgent-msg".into()),
                tags: vec!["message".into(), "channel:main".into(), "urgent".into()],
                owner: "agent:w1".into(),
                body: json!({"body": "urgent msg"}),
            }],
        )
        .unwrap();
    let found = impromptu_swarm::query_conversation(
        &store,
        impromptu_swarm::ConversationQuery {
            channel: Some("general".into()),
            tags: impromptu_store::TagPredicate {
                any: vec!["urgent".into()],
                ..Default::default()
            },
            limit: Some(10),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(found.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), vec!["urgent-msg"]);
}

#[test]
fn actor_upsert_and_heartbeat_prune_stale_model_tags() {
    use impromptu_store::CommitOp;
    use impromptu_swarm::{
        actor_get, actor_handles_for, actor_upsert_host_spawn, touch_actor_heartbeat,
    };

    let store = in_memory_store();
    configure_swarm_store(&store);
    let rev = Caller::new("agent:reviewer");
    let first = actor_upsert_host_spawn(
        &store,
        &rev,
        ActorUpsertReq {
            id: Some("reviewer".into()),
            tags: vec!["model:old-model-a".into()],
            handles: vec!["role:reviewer".into()],
            spec: Some(json!({"model": "old-model-a"})),
            meta: Some(json!({"model": "old-model-a"})),
            ..Default::default()
        },
        &["role:reviewer".into()],
    )
    .unwrap();
    assert!(first.tags.contains(&"model:old-model-a".to_string()));

    // Respawn with a new model while echoing `Actor::handles_list()` (which includes the old
    // `model:old-model-a` tag, matching `ActorBridge::build_actor_tags_and_body`).
    let echoed_handles = actor_handles_for(Some("reviewer"), Some("reviewer"), &first.handles_list());
    let second = actor_upsert_host_spawn(
        &store,
        &rev,
        ActorUpsertReq {
            id: Some("reviewer".into()),
            tags: vec!["model:new-model-b".into()],
            handles: echoed_handles,
            spec: Some(json!({"model": "new-model-b"})),
            meta: Some(json!({"model": "new-model-b"})),
            ..Default::default()
        },
        &["role:reviewer".into()],
    )
    .unwrap();
    let model_tags: Vec<&str> =
        second.tags.iter().map(String::as_str).filter(|t| t.starts_with("model:")).collect();
    assert_eq!(model_tags, vec!["model:new-model-b"]);

    // Simulate a legacy node carrying duplicate `model:*` tags; heartbeat prunes the stale one.
    store
        .commit_as(
            &rev,
            &[],
            &[CommitOp::AddTags {
                id: "agent:reviewer".into(),
                tags: vec!["model:legacy-stale".into()],
                actor: "agent:reviewer".into(),
            }],
        )
        .unwrap();
    touch_actor_heartbeat(&store, "reviewer");
    let after_hb = actor_get(&store, "reviewer").unwrap().unwrap();
    let hb_model_tags: Vec<&str> =
        after_hb.tags.iter().map(String::as_str).filter(|t| t.starts_with("model:")).collect();
    assert_eq!(hb_model_tags, vec!["model:new-model-b"]);

    // A human-pinned `model:*` tag must not cause `actor_upsert` or heartbeat to fail with
    // `PermissionDenied` under `ProtectedWrites`.
    store
        .commit_as(
            &Caller::human("owner").unwrap(),
            &[],
            &[CommitOp::AddTags {
                id: "agent:reviewer".into(),
                tags: vec!["model:human-pinned".into()],
                actor: "human:owner".into(),
            }],
        )
        .unwrap();
    let third = actor_upsert_host_spawn(
        &store,
        &rev,
        ActorUpsertReq {
            id: Some("reviewer".into()),
            tags: vec!["model:new-model-c".into()],
            handles: vec!["role:reviewer".into()],
            spec: Some(json!({"model": "new-model-c"})),
            meta: Some(json!({"model": "new-model-c"})),
            ..Default::default()
        },
        &["role:reviewer".into()],
    )
    .unwrap();
    let third_models: Vec<&str> =
        third.tags.iter().map(String::as_str).filter(|t| t.starts_with("model:")).collect();
    assert_eq!(third_models, vec!["model:human-pinned", "model:new-model-c"]);
    touch_actor_heartbeat(&store, "reviewer");
    assert!(actor_get(&store, "reviewer").unwrap().unwrap().heartbeat_ms.is_some());
}

#[test]
fn registered_plugin_channel_routes_tasks_and_replies_while_folding_legacy_to_main() {
    use impromptu_swarm::{
        canonical_channel_for_store, consolidate_main_channel, is_valid_plugin_channel_name,
        list_registered_plugin_channels, MAIN_CHANNEL, TAG_PLUGIN_CHANNEL,
    };

    let (store, _clock) = clocked_swarm_store(1_000_000);
    let owner = Caller::human("owner").unwrap();
    let lead = Caller::agent("lead").unwrap();
    let worker = Caller::agent("worker1").unwrap();
    let reviewer = Caller::agent("reviewer").unwrap();

    assert!(is_valid_plugin_channel_name("imp::flywheel"));
    assert!(!is_valid_plugin_channel_name("imp::"));
    assert!(!is_valid_plugin_channel_name("imp:::flywheel"));
    assert!(!is_valid_plugin_channel_name("general"));
    assert!(!is_valid_plugin_channel_name("foo::bar"));

    // Before registration, even `imp::flywheel` folds to `main`.
    assert_eq!(canonical_channel_for_store(&store, Some("imp::flywheel")).unwrap(), MAIN_CHANNEL);
    assert_eq!(canonical_channel_for_store(&store, Some("general")).unwrap(), MAIN_CHANNEL);

    // Register `channel:imp::flywheel` with `route_about_tags = ["task"]`.
    store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("channel:imp::flywheel".into()),
                tags: vec![
                    "channel".into(),
                    TAG_PLUGIN_CHANNEL.into(),
                    "plugin:flywheel".into(),
                    "channel:imp::flywheel".into(),
                ],
                body: json!({
                    "name": "imp::flywheel",
                    "label": "imp::flywheel",
                    "description": "Task activity",
                    "plugin": "flywheel",
                    "kind": "agent",
                    "source": "plugin",
                    "enabled": true,
                    "show_in_chat": true,
                    "visible": true,
                    "route_about_tags": ["task"],
                    "order": 10,
                }),
                expected_version: None,
            },
        )
        .unwrap();

    let regs = list_registered_plugin_channels(&store).unwrap();
    assert_eq!(regs.len(), 1);
    assert_eq!(regs[0].id, "imp::flywheel");
    assert!(regs[0].visible);

    // Strict folding: only registered `imp::flywheel` survives; everything else folds to `main`.
    assert_eq!(canonical_channel_for_store(&store, Some("imp::flywheel")).unwrap(), "imp::flywheel");
    assert_eq!(
        canonical_channel_for_store(&store, Some("channel:imp::flywheel")).unwrap(),
        "imp::flywheel"
    );
    for legacy in ["general", "random", "ops", "imp::unknown", "main"] {
        assert_eq!(
            canonical_channel_for_store(&store, Some(legacy)).unwrap(),
            MAIN_CHANNEL,
            "legacy channel {legacy} must fold to main"
        );
    }

    // `task_create` without explicit channel routes the task & its audit root thread to `imp::flywheel`.
    let created = task_create(
        &store,
        &lead,
        TaskCreateReq {
            title: "Route flywheel tasks cleanly".into(),
            owner: Some("worker1".into()),
            reviewers: vec!["reviewer".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(created.task.body["channel"], json!("imp::flywheel"));
    assert!(created.task.has_tag("channel:imp::flywheel"));
    assert!(!created.task.has_tag("channel:main"));
    let root_id = created.thread_id.expect("task root thread_id");
    let root_node = store.node_get(&root_id).unwrap().unwrap();
    assert_eq!(root_node.body["channel"], json!("imp::flywheel"));
    assert!(root_node.has_tag("channel:imp::flywheel"));

    // `task_update` and `task_review` keep audit posts in `imp::flywheel`.
    let updated = task_update(
        &store,
        &worker,
        TaskUpdateReq {
            task_id: created.task.id.clone(),
            status: Some(TaskStatus::InReview),
            comment: Some("Ready for review".into()),
            ..Default::default()
        },
    )
    .unwrap();
    if let Some(aid) = updated.audit_post_id {
        let an = store.node_get(&aid).unwrap().unwrap();
        assert_eq!(an.body["channel"], json!("imp::flywheel"));
        assert!(an.has_tag("channel:imp::flywheel"));
    }
    let reviewed = task_review(
        &store,
        &reviewer,
        TaskReviewReq {
            task_id: created.task.id.clone(),
            verdict: ReviewVerdict::Approve,
            comment: Some("LGTM".into()),
            store: None,
        },
    )
    .unwrap();
    if let Some(aid) = reviewed.audit_post_id {
        let an = store.node_get(&aid).unwrap().unwrap();
        assert_eq!(an.body["channel"], json!("imp::flywheel"));
        assert!(an.has_tag("channel:imp::flywheel"));
    }

    // `reply_in_store` on the task thread inherits `imp::flywheel` even with `channel: None` or `Some("main")`.
    let task_reply = reply_in_store(
        &store,
        &worker,
        ReplyReq {
            thread_id: Some(root_id.clone()),
            body: "Plan + CL receipt".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let tr_node = store.node_get(&task_reply.message.id).unwrap().unwrap();
    assert_eq!(tr_node.body["channel"], json!("imp::flywheel"));
    assert!(tr_node.has_tag("channel:imp::flywheel"));

    // Direct message on legacy `general` folds to `main` and stays isolated from `imp::flywheel`.
    let main_msg = reply_in_store(
        &store,
        &owner,
        ReplyReq {
            channel: Some("general".into()),
            body: "Human hello on main".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let mm_node = store.node_get(&main_msg.message.id).unwrap().unwrap();
    assert_eq!(mm_node.body["channel"], json!(MAIN_CHANNEL));
    assert!(mm_node.has_tag("channel:main"));
    assert!(!mm_node.has_tag("channel:imp::flywheel"));

    // Seed a legacy `channel:ops` node + message; `consolidate_main_channel` folds `ops` -> `main`
    // while preserving `channel:imp::flywheel` and its messages intact.
    store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("msg-legacy-ops".into()),
                tags: vec!["message".into(), "channel:ops".into()],
                body: json!({ "author": "human:owner", "body": "Legacy ops note", "channel": "ops" }),
                expected_version: None,
            },
        )
        .unwrap();
    consolidate_main_channel(&store).unwrap();
    let ops_after = store.node_get("msg-legacy-ops").unwrap().unwrap();
    assert_eq!(ops_after.body["channel"], json!(MAIN_CHANNEL));
    assert!(ops_after.has_tag("channel:main"));
    let fw_ch_after = store.node_get("channel:imp::flywheel").unwrap().unwrap();
    assert!(!fw_ch_after.deleted);
    assert!(fw_ch_after.has_tag(TAG_PLUGIN_CHANNEL));
    let fw_root_after = store.node_get(&root_id).unwrap().unwrap();
    assert_eq!(fw_root_after.body["channel"], json!("imp::flywheel"));
    assert!(fw_root_after.has_tag("channel:imp::flywheel"));

    // `query_conversation` filters cleanly between `main` and `imp::flywheel`.
    let main_conv = query_conversation(
        &store,
        ConversationQuery { channel: Some("main".into()), ..Default::default() },
    )
    .unwrap();
    let main_ids: BTreeSet<&str> = main_conv.iter().map(|m| m.id.as_str()).collect();
    assert!(main_ids.contains(main_msg.message.id.as_str()));
    assert!(!main_ids.contains(root_id.as_str()));
    assert!(!main_ids.contains(task_reply.message.id.as_str()));

    let fw_conv = query_conversation(
        &store,
        ConversationQuery { channel: Some("imp::flywheel".into()), ..Default::default() },
    )
    .unwrap();
    let fw_ids: BTreeSet<&str> = fw_conv.iter().map(|m| m.id.as_str()).collect();
    assert!(fw_ids.contains(root_id.as_str()));
    assert!(fw_ids.contains(task_reply.message.id.as_str()));
    assert!(!fw_ids.contains(main_msg.message.id.as_str()));

    // Disabling `channel:imp::flywheel` (`enabled: false, visible: false`) must fold new explicit
    // `imp::flywheel` writes and new `task_create` / `reply_in_store` routing back to `main` (no
    // black hole), while preserving `channel:imp::flywheel` on historical tasks/threads.
    let mut dis_body = fw_ch_after.body.clone();
    dis_body["enabled"] = json!(false);
    dis_body["visible"] = json!(false);
    store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("channel:imp::flywheel".into()),
                tags: fw_ch_after.tags.clone(),
                body: dis_body,
                expected_version: Some(fw_ch_after.version),
            },
        )
        .unwrap();
    assert_eq!(canonical_channel_for_store(&store, Some("imp::flywheel")).unwrap(), MAIN_CHANNEL);

    let dis_task = task_create(
        &store,
        &lead,
        TaskCreateReq {
            title: "Created while flywheel disabled".into(),
            channel: Some("imp::flywheel".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(dis_task.task.body["channel"], json!(MAIN_CHANNEL));
    assert!(dis_task.task.has_tag("channel:main"));
    let dis_root_id = dis_task.thread_id.expect("disabled task root");
    let dis_root = store.node_get(&dis_root_id).unwrap().unwrap();
    assert_eq!(dis_root.body["channel"], json!(MAIN_CHANNEL));

    let dis_reply = reply_in_store(
        &store,
        &worker,
        ReplyReq {
            thread_id: Some(dis_root_id),
            node_id: Some(dis_task.task.id.clone()),
            channel: Some("imp::flywheel".into()),
            body: "Reply on new main task while disabled".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let dis_reply_node = store.node_get(&dis_reply.message.id).unwrap().unwrap();
    assert_eq!(dis_reply_node.body["channel"], json!(MAIN_CHANNEL));
    assert!(dis_reply_node.has_tag("channel:main"));

    let dis_direct = reply_in_store(
        &store,
        &owner,
        ReplyReq {
            channel: Some("imp::flywheel".into()),
            body: "Explicit disabled channel folds to main".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        store.node_get(&dis_direct.message.id).unwrap().unwrap().body["channel"],
        json!(MAIN_CHANNEL)
    );

    // Historical `imp::flywheel` task updates, reviews, and replies remain isolated in `imp::flywheel`.
    let hist_upd = task_update(
        &store,
        &worker,
        TaskUpdateReq {
            task_id: created.task.id.clone(),
            comment: Some("Historical update while disabled".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(hist_upd.task.body["channel"], json!("imp::flywheel"));
    if let Some(aid) = hist_upd.audit_post_id {
        assert_eq!(store.node_get(&aid).unwrap().unwrap().body["channel"], json!("imp::flywheel"));
    }
    let hist_rev = task_review(
        &store,
        &reviewer,
        TaskReviewReq {
            task_id: created.task.id.clone(),
            verdict: ReviewVerdict::Approve,
            comment: Some("Still LGTM".into()),
            store: None,
        },
    )
    .unwrap();
    if let Some(aid) = hist_rev.audit_post_id {
        assert_eq!(store.node_get(&aid).unwrap().unwrap().body["channel"], json!("imp::flywheel"));
    }
    let hist_reply = reply_in_store(
        &store,
        &worker,
        ReplyReq {
            thread_id: Some(root_id.clone()),
            body: "Historical thread reply stays isolated".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        store.node_get(&hist_reply.message.id).unwrap().unwrap().body["channel"],
        json!("imp::flywheel")
    );
}

#[test]
fn task_create_ids_stay_monotonic_after_soft_delete_and_compaction() {
    use impromptu_store::{CommitOp, NodeQuery, ProtectedWrites};
    use impromptu_swarm::edges::{is_non_post_node, swarm_protected_writes_rules, TASK_SEQ_NODE_ID};

    let open_configured = |backend: Arc<MemoryBackend>| {
        let mut pw = ProtectedWrites::default();
        pw.extend_rules(swarm_protected_writes_rules());
        let st = Store::from_backend(backend).with_protected_writes(pw);
        configure_swarm_store(&st);
        st.install_hook_plugin(&Swarm::default()).unwrap();
        st
    };

    let owner = Caller::new("human:owner");
    let lead = Caller::new("agent:lead");
    let worker = Caller::new("agent:worker1");
    let callers = [&owner, &lead, &worker, &lead, &owner];

    let store = open_configured(Arc::new(MemoryBackend::new()));
    let mut old_audit_ids = Vec::new();
    for (idx, caller) in callers.iter().enumerate() {
        let created = task_create(
            &store,
            caller,
            TaskCreateReq {
                title: format!("initial-{}", idx + 1),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(created.task.id, format!("task-{}", idx + 1));
        old_audit_ids.push(created.audit_post_id.unwrap());
    }

    // Soft-delete all of task-1..=task-5; next auto-allocated ID must be task-6 (never task-1),
    // with version 1 and zero cross-attached edges from the deleted tasks.
    for n in 1..=5 {
        assert!(store.node_delete(&owner, &format!("task-{n}"), None).unwrap());
        assert!(store.node_get(&format!("task-{n}")).unwrap().is_none());
    }
    let t6 = task_create(
        &store,
        &worker,
        TaskCreateReq {
            title: "after-soft-delete".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(t6.task.id, "task-6");
    assert_eq!(t6.task.version, 1);
    let t6_edges = store.edge_list(None, Some("node:task-6")).unwrap();
    assert_eq!(t6_edges.len(), 1, "unexpected edges on task-6: {t6_edges:?}");
    assert_eq!(t6_edges[0].src, t6.audit_post_id.unwrap());
    for old_aid in &old_audit_ids {
        assert!(
            store
                .edge_list(Some(old_aid), Some("node:task-6"))
                .unwrap()
                .is_empty()
        );
    }

    // Soft-delete task-6, prune all historical events, and rebuild a fresh backend retaining only
    // live (non-deleted) nodes with zero tombstones, orphan edges, or events (matching SQLite
    // compaction with purge_deleted_nodes + purge_orphan_edges + event pruning, since
    // `impromptu_store_sqlite` is private to `plugins/store`).
    let hwm_node = store.node_get(TASK_SEQ_NODE_ID).unwrap().expect("hwm node");
    assert_eq!(hwm_node.owner, "human:owner");
    assert!(is_non_post_node(&hwm_node));
    assert!(store.node_delete(&owner, "task-6", None).unwrap());
    let head = store.head_seq().unwrap();
    assert!(store.prune_events_through(head).unwrap() > 0);
    assert!(store.events_since(0, None).unwrap().is_empty());

    let live_nodes = store
        .node_query(NodeQuery { limit: Some(1000), ..Default::default() })
        .unwrap();
    for n in 1..=6 {
        assert!(!live_nodes.iter().any(|node| node.id == format!("task-{n}")));
    }
    let compacted_backend = Arc::new(MemoryBackend::new());
    let seed = Store::from_backend(compacted_backend.clone()).without_protected_writes();
    let seed_ops: Vec<CommitOp> = live_nodes
        .into_iter()
        .map(|n| CommitOp::PutNode {
            id: Some(n.id),
            tags: n.tags,
            owner: n.owner,
            body: n.body,
        })
        .collect();
    seed.commit_as(&owner, &[], &seed_ops).unwrap();
    seed.prune_events_through(seed.head_seq().unwrap()).unwrap();
    drop(seed);

    // Reopen fresh store: durable high-water mark survives compaction and event pruning.
    let reopened = open_configured(compacted_backend);
    assert!(reopened.events_since(0, None).unwrap().is_empty());
    assert!(reopened.edge_list(None, None).unwrap().is_empty());
    let t7 = task_create(
        &reopened,
        &lead,
        TaskCreateReq {
            title: "after-compaction".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(t7.task.id, "task-7");

    // Explicit numeric task-12 advances the high-water mark even after it is soft-deleted.
    let t12 = task_create(
        &reopened,
        &lead,
        TaskCreateReq {
            id: Some("task-12".into()),
            title: "explicit-12".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(t12.task.id, "task-12");
    assert!(reopened.node_delete(&owner, "task-12", None).unwrap());
    let t13 = task_create(
        &reopened,
        &lead,
        TaskCreateReq {
            title: "after-explicit-12".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(t13.task.id, "task-13");

    // Explicit custom non-numeric IDs still work, reject active duplicates, and leave seq intact.
    let custom = task_create(
        &reopened,
        &lead,
        TaskCreateReq {
            id: Some("task-embed-channels-1".into()),
            title: "custom".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(custom.task.id, "task-embed-channels-1");
    let dup = task_create(
        &reopened,
        &lead,
        TaskCreateReq {
            id: Some("task-embed-channels-1".into()),
            title: "custom-dup".into(),
            ..Default::default()
        },
    );
    assert!(matches!(dup, Err(CommitError::PreconditionFailed(_))), "got {dup:?}");
    let dup_num = task_create(
        &reopened,
        &lead,
        TaskCreateReq {
            id: Some("task-13".into()),
            title: "num-dup".into(),
            ..Default::default()
        },
    );
    assert!(matches!(dup_num, Err(CommitError::PreconditionFailed(_))), "got {dup_num:?}");
    let t14 = task_create(
        &reopened,
        &lead,
        TaskCreateReq {
            title: "after-custom".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(t14.task.id, "task-14");
}

#[test]
fn task_create_bootstraps_past_legacy_soft_deleted_tasks_and_dangling_edges() {
    use impromptu_store::CommitOp;

    let (store, _clock) = clocked_swarm_store(20_000_000);
    let lead = Caller::new("agent:lead");

    // Simulate a legacy store (no swarm:task_seq node yet) with task-1..=task-3 created directly
    // and then soft-deleted, leaving behind an old audit-message edge on node:task-1.
    for n in 1..=3 {
        store
            .node_put(
                &lead,
                NodePutReq {
                    id: Some(format!("task-{n}")),
                    tags: vec!["task".into(), "status:done".into()],
                    body: json!({ "title": format!("legacy-{n}"), "status": "done" }),
                    expected_version: None,
                },
            )
            .unwrap();
    }
    store
        .commit_as(
            &lead,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("legacy-msg-1".into()),
                    tags: vec!["message".into(), "channel:main".into()],
                    owner: "agent:lead".into(),
                    body: json!({ "body": "old task-1 audit", "channel": "main" }),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "legacy-msg-1".into(),
                    dst: Handle::Node("task-1".into()),
                    kind: None,
                },
            ],
        )
        .unwrap();
    for n in 1..=3 {
        assert!(store.node_delete(&lead, &format!("task-{n}"), None).unwrap());
    }
    assert!(store.node_get(impromptu_swarm::edges::TASK_SEQ_NODE_ID).unwrap().is_none());

    let t4 = task_create(
        &store,
        &lead,
        TaskCreateReq {
            title: "post-upgrade".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(t4.task.id, "task-4");
    assert!(store.edge_list(Some("legacy-msg-1"), Some("node:task-4")).unwrap().is_empty());

    // Even after swarm:task_seq exists, a dangling edge targeting node:task-5 is skipped.
    store
        .commit_as(
            &lead,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("legacy-msg-5".into()),
                    tags: vec!["message".into(), "channel:main".into()],
                    owner: "agent:lead".into(),
                    body: json!({ "body": "dangling task-5 audit", "channel": "main" }),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "legacy-msg-5".into(),
                    dst: Handle::Node("task-5".into()),
                    kind: None,
                },
            ],
        )
        .unwrap();
    let t6 = task_create(
        &store,
        &lead,
        TaskCreateReq {
            title: "skip-dangling-5".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(t6.task.id, "task-6");

    // Creating explicit task-2 on a legacy store with soft-deleted task-5 must still bootstrap
    // the high-water mark to 5 (not 2) so the next auto-allocated ID is task-6.
    let (legacy2, _) = clocked_swarm_store(30_000_000);
    legacy2
        .node_put(
            &lead,
            NodePutReq {
                id: Some("task-5".into()),
                tags: vec!["task".into(), "status:done".into()],
                body: json!({ "title": "legacy-5", "status": "done" }),
                expected_version: None,
            },
        )
        .unwrap();
    assert!(legacy2.node_delete(&lead, "task-5", None).unwrap());
    let exp2 = task_create(
        &legacy2,
        &lead,
        TaskCreateReq {
            id: Some("task-2".into()),
            title: "explicit-2".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(exp2.task.id, "task-2");
    let next = task_create(
        &legacy2,
        &lead,
        TaskCreateReq {
            title: "after-explicit-2".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(next.task.id, "task-6");
}

#[test]
fn consolidate_main_channel_preserves_plugin_channel_actors_and_heals_human_pinned_reap() {
    use impromptu_store::{CommitOp, ProtectedWrites};
    use impromptu_swarm::edges::swarm_protected_writes_rules;
    use impromptu_swarm::{
        actor_delete, consolidate_main_channel, ConsolidateMainChannelReport, TAG_PLUGIN_CHANNEL,
    };

    let mut pw = ProtectedWrites::default();
    pw.extend_rules(swarm_protected_writes_rules());
    let store = Store::from_backend(Arc::new(MemoryBackend::new())).with_protected_writes(pw);
    configure_swarm_store(&store);

    let owner = Caller::new("human:owner");
    store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("channel:imp::flywheel".into()),
                tags: vec![
                    "channel".into(),
                    TAG_PLUGIN_CHANNEL.into(),
                    "plugin:flywheel".into(),
                    "channel:imp::flywheel".into(),
                ],
                body: json!({
                    "name": "imp::flywheel",
                    "label": "imp::flywheel",
                    "plugin": "flywheel",
                    "kind": "agent",
                    "source": "plugin",
                    "enabled": true,
                    "visible": true,
                }),
                expected_version: None,
            },
        )
        .unwrap();

    let put_self_actor = |bare: &str, ch_tag: Option<&str>, meta: Value| {
        let id = format!("agent:{bare}");
        let mut tags = vec!["actor".into(), "agent".into(), "ephemeral".into()];
        if let Some(t) = ch_tag {
            tags.push(t.into());
        }
        store
            .commit_as(
                &Caller::new(&id),
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.clone()),
                    tags,
                    owner: id,
                    body: json!({ "meta": meta }),
                }],
            )
            .unwrap();
    };

    // 1. Fresh plugin-channel worker (self-owned, channel:imp::flywheel).
    put_self_actor(
        "worker-task-23",
        Some("channel:imp::flywheel"),
        json!({"channel": "imp::flywheel", "ephemeral": true}),
    );

    // 2. Already-poisoned worker matching live store.db: meta.channel == imp::flywheel, but a prior
    //    consolidate_main_channel rewrote its tag to channel:main as human:owner.
    put_self_actor(
        "w-task-3-a3",
        Some("channel:imp::flywheel"),
        json!({"channel": "imp::flywheel", "ephemeral": true, "retired": true}),
    );
    store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PutNode {
                id: Some("agent:w-task-3-a3".into()),
                tags: vec![
                    "actor".into(),
                    "agent".into(),
                    "ephemeral".into(),
                    "retired".into(),
                    "channel:main".into(),
                ],
                owner: "agent:w-task-3-a3".into(),
                body: json!({"meta": {"channel": "imp::flywheel", "ephemeral": true, "retired": true}}),
            }],
        )
        .unwrap();
    let pre_err = actor_delete(&store, &Caller::new("w-task-3-a3"), "w-task-3-a3").unwrap_err();
    assert!(
        pre_err.contains("carrying privileged tag"),
        "expected human-stamped tag to block self-delete before healing, got: {pre_err}"
    );
    // Note: strip `retired` only if human-stamped; re-seed `retired` as self-owned so only
    // `channel:main` carries source = human:owner (matching the exact live store.db row).
    store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::RemoveTags {
                id: "agent:w-task-3-a3".into(),
                tags: vec!["retired".into()],
                actor: "human:owner".into(),
            }],
        )
        .unwrap();
    store
        .commit_as(
            &Caller::new("agent:w-task-3-a3"),
            &[],
            &[CommitOp::AddTags {
                id: "agent:w-task-3-a3".into(),
                tags: vec!["retired".into()],
                actor: "agent:w-task-3-a3".into(),
            }],
        )
        .unwrap();
    let pre_err = actor_delete(&store, &Caller::new("w-task-3-a3"), "w-task-3-a3").unwrap_err();
    assert!(
        pre_err.contains("carrying privileged tag 'channel:main'"),
        "expected exact channel:main error before healing, got: {pre_err}"
    );

    // 3. Legacy non-plugin channel actor (channel:ops -> channel:main) stays self-reapable.
    put_self_actor("w-legacy", Some("channel:ops"), json!({"ephemeral": true}));

    // 4. Actor where human:owner explicitly stamped channel:main (no plugin meta.channel) MUST
    //    remain protected by ProtectedWrites.
    put_self_actor("w-pinned", None, json!({"ephemeral": true}));
    store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::AddTags {
                id: "agent:w-pinned".into(),
                tags: vec!["channel:main".into()],
                actor: "human:owner".into(),
            }],
        )
        .unwrap();

    // 5. Protected (`disabled`) actor with legacy channel:ops must not abort consolidation.
    put_self_actor("w-disabled", Some("channel:ops"), json!({"ephemeral": true}));
    store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::AddTags {
                id: "agent:w-disabled".into(),
                tags: vec!["disabled".into()],
                actor: "human:owner".into(),
            }],
        )
        .unwrap();

    let r1 = consolidate_main_channel(&store).unwrap();
    assert_eq!(r1.migrated_actors, 3, "only w-task-3-a3, w-legacy, w-disabled should migrate");
    assert_eq!(
        consolidate_main_channel(&store).unwrap(),
        ConsolidateMainChannelReport::default(),
        "consolidation must be idempotent"
    );

    let fresh = store.node_get("agent:worker-task-23").unwrap().unwrap();
    assert!(fresh.has_tag("channel:imp::flywheel") && !fresh.has_tag("channel:main"));
    assert!(actor_delete(&store, &Caller::new("worker-task-23"), "worker-task-23").unwrap());

    let healed = store.node_get("agent:w-task-3-a3").unwrap().unwrap();
    assert!(healed.has_tag("channel:imp::flywheel") && !healed.has_tag("channel:main"));
    assert!(actor_delete(&store, &Caller::new("w-task-3-a3"), "w-task-3-a3").unwrap());

    let legacy = store.node_get("agent:w-legacy").unwrap().unwrap();
    assert!(legacy.has_tag("channel:main") && !legacy.has_tag("channel:ops"));
    assert!(actor_delete(&store, &Caller::new("w-legacy"), "w-legacy").unwrap());

    // ACL invariants remain intact for explicit human-stamped channel:main and disabled nodes.
    let pinned_err = actor_delete(&store, &Caller::new("w-pinned"), "w-pinned").unwrap_err();
    assert!(pinned_err.contains("carrying privileged tag 'channel:main'"), "got: {pinned_err}");
    let strip_err = store
        .commit_as(
            &Caller::new("agent:w-pinned"),
            &[],
            &[CommitOp::RemoveTags {
                id: "agent:w-pinned".into(),
                tags: vec!["channel:main".into()],
                actor: "agent:w-pinned".into(),
            }],
        )
        .unwrap_err();
    assert!(matches!(strip_err, CommitError::PermissionDenied(_)), "got: {strip_err:?}");

    let disabled = store.node_get("agent:w-disabled").unwrap().unwrap();
    assert!(disabled.has_tag("channel:main") && !disabled.has_tag("channel:ops"));
    assert!(actor_delete(&store, &Caller::new("w-disabled"), "w-disabled").is_err());
}

#[test]
fn user_channel_crud_validation_migration_idempotency_and_consolidation() {
    use impromptu_store::{CommitOp, ProtectedWrites};
    use impromptu_swarm::{
        canonical_channel_for_store, channel_create, channel_delete, channel_update,
        channel_usage_counts, consolidate_main_channel, list_registered_user_channels,
        swarm_protected_writes_rules, ChannelCreateReq, ChannelCrudError, ChannelUpdateReq,
        TAG_PLUGIN_CHANNEL, TAG_USER_CHANNEL,
    };

    let clock = Arc::new(AtomicI64::new(10_000));
    let clk = Arc::clone(&clock);
    let mut pw = ProtectedWrites::default();
    pw.extend_rules(swarm_protected_writes_rules());
    let store = Store::from_backend(Arc::new(
        MemoryBackend::new().with_clock(Arc::new(move || clk.load(Ordering::SeqCst))),
    ))
    .with_protected_writes(pw);
    configure_swarm_store(&store);
    store.install_hook_plugin(&Swarm::default()).unwrap();

    let owner = Caller::new("human:owner");
    let alice = Caller::new("human:alice");
    let w1 = Caller::new("agent:w1");
    let w2 = Caller::new("agent:w2");

    // Seed a plugin-managed channel and two agent actors.
    store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("channel:imp::ops".into()),
                tags: vec!["channel".into(), TAG_PLUGIN_CHANNEL.into(), "channel:imp::ops".into()],
                body: json!({
                    "name": "imp::ops", "label": "imp::ops", "plugin": "ops",
                    "source": "plugin", "enabled": true, "visible": true,
                }),
                expected_version: None,
            },
        )
        .unwrap();
    for id in ["w1", "w2"] {
        actor_upsert(
            &store,
            &owner,
            ActorUpsertReq {
                id: Some(format!("agent:{id}")),
                tags: vec!["role:worker".into()],
                ..Default::default()
            },
        )
        .unwrap();
    }

    // 1. Validation, reserved names, and non-human rejection produce zero partial writes.
    let seq0 = store.head_seq().unwrap();
    for bad in ["", "   ", "#", "-bad", "bad-", "_bad", "bad_", "has space", "a/b", "##x", &"a".repeat(65)] {
        let err = channel_create(&store, &owner, ChannelCreateReq { name: bad.into(), description: None }).unwrap_err();
        assert!(matches!(err, ChannelCrudError::Invalid(_)), "bad={bad:?} got {err:?}");
    }
    assert!(matches!(
        channel_create(&store, &owner, ChannelCreateReq { name: "ok".into(), description: Some("a\nb".into()) }),
        Err(ChannelCrudError::Invalid(_))
    ));
    assert!(matches!(
        channel_create(&store, &owner, ChannelCreateReq { name: "ok".into(), description: Some("x".repeat(241)) }),
        Err(ChannelCrudError::Invalid(_))
    ));
    for reserved in ["main", "#MAIN", "channel:main", "imp::ops", "IMP::new"] {
        assert!(matches!(
            channel_create(&store, &owner, ChannelCreateReq { name: reserved.into(), description: None }),
            Err(ChannelCrudError::Protected(_))
        ));
        assert!(matches!(
            channel_update(&store, &owner, reserved, ChannelUpdateReq { name: Some("other".into()), ..Default::default() }),
            Err(ChannelCrudError::Protected(_))
        ));
        assert!(matches!(channel_delete(&store, &owner, reserved), Err(ChannelCrudError::Protected(_))));
    }
    assert!(matches!(
        channel_create(&store, &w1, ChannelCreateReq { name: "design".into(), description: None }),
        Err(ChannelCrudError::PermissionDenied(_))
    ));
    let direct_err = store
        .commit_as(
            &w1,
            &[],
            &[CommitOp::PutNode {
                id: Some("channel:spoof".into()),
                tags: vec!["channel".into(), TAG_USER_CHANNEL.into()],
                owner: w1.principal.clone(),
                body: json!({ "name": "spoof", "source": "user" }),
            }],
        )
        .unwrap_err();
    assert!(matches!(direct_err, CommitError::PermissionDenied(_)), "{direct_err:?}");
    assert_eq!(store.head_seq().unwrap(), seq0, "rejected creates must emit zero writes");

    // 2. Create empty channels (normalized), reject post-normalization duplicates, preserve across consolidation.
    let design = channel_create(
        &store,
        &owner,
        ChannelCreateReq { name: "  #Design  ".into(), description: Some(" UI critiques ".into()) },
    )
    .unwrap();
    assert_eq!(design.id, "design");
    assert_eq!(design.description, "UI critiques");
    let seq_after_create = store.head_seq().unwrap();
    assert!(matches!(
        channel_create(&store, &alice, ChannelCreateReq { name: "channel:DESIGN".into(), description: None }),
        Err(ChannelCrudError::Conflict(_))
    ));
    assert_eq!(store.head_seq().unwrap(), seq_after_create);
    let _docs = channel_create(&store, &alice, ChannelCreateReq { name: "docs".into(), description: None }).unwrap();
    assert_eq!(canonical_channel_for_store(&store, Some("#DESIGN")).unwrap(), "design");
    assert_eq!(canonical_channel_for_store(&store, Some("unknown")).unwrap(), "main");
    assert_eq!(
        list_registered_user_channels(&store).unwrap().into_iter().map(|c| c.id).collect::<Vec<_>>(),
        vec!["design", "docs"]
    );
    let rep = consolidate_main_channel(&store).unwrap();
    assert_eq!(rep.deleted_channel_nodes, 0);
    assert_eq!(list_registered_user_channels(&store).unwrap().len(), 2);

    // 3. Populate messages (root + reply inheriting channel), task, subscriptions, and opt-out.
    let root = reply_in_store(
        &store,
        &w1,
        ReplyReq { body: "First draft".into(), channel: Some("design".into()), ..Default::default() },
    )
    .unwrap();
    let reply = reply_in_store(
        &store,
        &alice,
        ReplyReq { body: "Looks crisp".into(), thread_id: Some(root.message.id.clone()), ..Default::default() },
    )
    .unwrap();
    assert_eq!(reply.message.body["channel"], json!("design"));
    let task = task_create(
        &store,
        &owner,
        TaskCreateReq { title: "Polish drawer".into(), channel: Some("design".into()), ..Default::default() },
    )
    .unwrap();
    channel_subscribe(&store, &alice, ChannelSubReq { channel: Some("design".into()), ..Default::default() }).unwrap();
    channel_subscribe(&store, &w1, ChannelSubReq { channel: Some("design".into()), ..Default::default() }).unwrap();
    channel_unsubscribe(&store, &w2, ChannelSubReq { channel: Some("design".into()), ..Default::default() }).unwrap();

    let counts = channel_usage_counts(&store, "design").unwrap();
    assert!(counts.message_count >= 2, "counts={counts:?}");
    assert_eq!(counts.task_count, 1);
    assert_eq!(counts.subscription_count, 2);
    let conv_design = query_conversation(&store, ConversationQuery { channel: Some("design".into()), ..Default::default() }).unwrap();
    assert!(conv_design.iter().any(|m| m.id == root.message.id));
    let conv_main = query_conversation(&store, ConversationQuery { channel: Some("main".into()), ..Default::default() }).unwrap();
    assert!(!conv_main.iter().any(|m| m.id == root.message.id));

    // 4. Topic update, idempotent no-op, stale CAS conflict, and duplicate-name rename rejection.
    clock.store(11_000, Ordering::SeqCst);
    let noop = channel_update(&store, &alice, "design", ChannelUpdateReq { description: Some("UI critiques".into()), ..Default::default() }).unwrap();
    assert!(!noop.changed && !noop.renamed);
    let edited = channel_update(
        &store,
        &alice,
        "design",
        ChannelUpdateReq { description: Some("Design reviews".into()), expected_version: Some(design.version), ..Default::default() },
    )
    .unwrap();
    assert!(edited.changed && !edited.renamed);
    assert_eq!(edited.channel.description, "Design reviews");
    assert!(matches!(
        channel_update(&store, &alice, "design", ChannelUpdateReq { description: Some("stale".into()), expected_version: Some(design.version), ..Default::default() }),
        Err(ChannelCrudError::Conflict(_))
    ));
    let seq_before_dup = store.head_seq().unwrap();
    assert!(matches!(
        channel_update(&store, &alice, "design", ChannelUpdateReq { name: Some("#DOCS".into()), ..Default::default() }),
        Err(ChannelCrudError::Conflict(_))
    ));
    assert_eq!(store.head_seq().unwrap(), seq_before_dup);

    // 5. Rename `design` -> `ux` migrates messages, task, subscriptions, and opt-out atomically; retry is idempotent.
    clock.store(12_000, Ordering::SeqCst);
    let renamed = channel_update(
        &store,
        &alice,
        "design",
        ChannelUpdateReq { name: Some("#UX".into()), description: Some("UX reviews".into()), expected_version: Some(edited.channel.version) },
    )
    .unwrap();
    assert!(renamed.renamed && renamed.changed);
    assert_eq!(renamed.channel.id, "ux");
    assert_eq!(renamed.channel.renamed_from.as_deref(), Some("design"));
    assert_eq!(renamed.migrated_tasks, 1);
    assert_eq!(renamed.migrated_subscriptions, 2);
    assert!(renamed.migrated_messages >= 2);
    assert!(store.node_get("channel:design").unwrap().is_none_or(|n| n.deleted));
    for nid in [&root.message.id, &reply.message.id, &task.task.id] {
        let n = store.node_get(nid).unwrap().unwrap();
        assert!(n.has_tag("channel:ux") && !n.has_tag("channel:design"), "{nid}: {:?}", n.tags);
        assert_eq!(n.body["channel"], json!("ux"));
    }
    assert_eq!(store.edge_list_kind(None, Some("node:channel:design"), Some(EDGE_KIND_SUBSCRIBES)).unwrap().len(), 0);
    assert_eq!(store.edge_list_kind(None, Some("node:channel:ux"), Some(EDGE_KIND_SUBSCRIBES)).unwrap().len(), 2);
    let w2_node = store.node_get("agent:w2").unwrap().unwrap();
    let opt_out = w2_node.body["meta"]["opt_out"].as_array().cloned().unwrap_or_default();
    assert!(opt_out.contains(&json!("channel:ux")) && !opt_out.contains(&json!("channel:design")), "{opt_out:?}");

    let retry = channel_update(&store, &alice, "design", ChannelUpdateReq { name: Some("ux".into()), description: Some("UX reviews".into()), expected_version: None }).unwrap();
    assert!(!retry.changed && !retry.renamed && retry.channel.id == "ux");

    // 6. Consolidation still preserves populated user channel + subscriptions.
    let rep2 = consolidate_main_channel(&store).unwrap();
    assert_eq!(rep2.deleted_channel_nodes, 0);
    assert_eq!(rep2.migrated_messages, 0);
    assert_eq!(store.edge_list_kind(None, Some("node:channel:ux"), Some(EDGE_KIND_SUBSCRIBES)).unwrap().len(), 2);

    // 7. Delete `ux` moves content to `main`, drops subscriptions/opt-out, is idempotent, and recreate starts empty.
    clock.store(13_000, Ordering::SeqCst);
    let del = channel_delete(&store, &alice, "ux").unwrap();
    assert!(del.deleted);
    assert_eq!(del.moved_tasks, 1);
    assert_eq!(del.removed_subscriptions, 2);
    assert!(del.moved_messages >= 2);
    for nid in [&root.message.id, &reply.message.id, &task.task.id] {
        let n = store.node_get(nid).unwrap().unwrap();
        assert!(n.has_tag("channel:main") && !n.has_tag("channel:ux"), "{nid}: {:?}", n.tags);
        assert_eq!(n.body["channel"], json!("main"));
    }
    assert_eq!(store.edge_list_kind(None, Some("node:channel:ux"), Some(EDGE_KIND_SUBSCRIBES)).unwrap().len(), 0);
    let w2_after = store.node_get("agent:w2").unwrap().unwrap();
    assert!(w2_after.body["meta"].get("opt_out").is_none(), "{:?}", w2_after.body["meta"]);

    let del2 = channel_delete(&store, &alice, "ux").unwrap();
    assert!(!del2.deleted && del2.moved_messages == 0);

    clock.store(14_000, Ordering::SeqCst);
    let recreated = channel_create(&store, &owner, ChannelCreateReq { name: "ux".into(), description: None }).unwrap();
    assert_eq!(recreated.id, "ux");
    assert_eq!(channel_usage_counts(&store, "ux").unwrap(), Default::default());
}
