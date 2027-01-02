//! Behavioral and in-process / out-of-process parity tests for Swarm's canonical typed workflow
//! tools (`task_create`, `task_update`, `task_review`, `channel_subscribe`, `channel_unsubscribe`)
//! built over `Store` graph primitives.

mod support;
#[allow(unused_imports)]
use support::configure_swarm_store;
#[allow(unused_imports)]
use impromptu_core::state::StoreBackendExt;
use impromptu_core::{Context, Event, Input};
use impromptu_core::plugin::HostContext;
use impromptu_core::rpc::{RpcPeer, RpcRegistry};
use impromptu_core::tool::FuncToolExt;
use impromptu_store::rpc::StoreOpenParams;
use impromptu_store::{
    in_memory_store, mint_store_auth_token, read_admin_token_file, run_unix_store_server,
    socket_admin_token_path, Caller, CommitError, Handle, MemoryBackend, NodePutReq, Store,
    StoreRouter, StoreSlot, STORE_ADMIN_TOKEN_ENV, STORE_AUTH_TOKEN_ENV, STORE_SOCKET_ENV,
};
use impromptu_swarm::edges::{
    channel_subscribe, channel_unsubscribe, ChannelSubReq, SubscriptionStatus,
    SubscriptionTargetKind, TAG_REVIEW, TAG_TASK,
};
use impromptu_tasks::{review_task_in_store as task_review, ReviewVerdict, TaskReviewReq};
use impromptu_tasks::{
    build_task_tools, TaskCreateReq, TaskStatus, TaskStoreSlot, TaskUpdateReq, TasksConfig,
    SELF_CLAIM_GRACE_MS, STALLED_OWNER_STEAL_MS, TASKS_SEQ_NODE_ID,
};

#[derive(Debug, Clone)]
#[allow(dead_code)]
struct TestTaskOut {
    task: impromptu_store::Node,
    thread_id: Option<String>,
    owner: Option<String>,
    reviewers: Vec<String>,
    origins: Vec<String>,
    origin_message_id: Option<String>,
    origin_thread_id: Option<String>,
    audit_post_id: Option<String>,
}
fn parse_task_err(e: String) -> impromptu_store::CommitError {
    if let Some(rest) = e.strip_prefix("commit vetoed by '") {
        if let Some((plugin, reason)) = rest.split_once("': ") {
            return impromptu_store::CommitError::Vetoed { func: plugin.into(), reason: reason.into() };
        }
    }
    if let Some(m) = e.strip_prefix("PermissionDenied: ") {
        impromptu_store::CommitError::PermissionDenied(m.into())
    } else if let Some(m) = e.strip_prefix("PreconditionFailed: ") {
        impromptu_store::CommitError::PreconditionFailed(m.into())
    } else if let Some(m) = e.strip_prefix("Validation: ") {
        impromptu_store::CommitError::Validation(m.into())
    } else if let Some(m) = e.strip_prefix("NotFound: ") {
        impromptu_store::CommitError::Validation(m.into())
    } else if e.contains("version mismatch") || e.contains("already exists") || e.contains("already owned") || e.contains("cannot claim") {
        impromptu_store::CommitError::PreconditionFailed(e)
    } else if e.contains("not permitted") || e.contains("permission") || e.contains("ChannelPolicy") || e.contains("ReviewGate") {
        impromptu_store::CommitError::PermissionDenied(e)
    } else {
        impromptu_store::CommitError::Validation(e)
    }
}
fn wrap_task_resp(view: impromptu_tasks::TaskView, node: impromptu_store::Node) -> TestTaskOut {
    let thread_id = view.thread_id.or_else(|| Some(node.id.clone()));
    TestTaskOut {
        thread_id,
        owner: view.owner,
        reviewers: view.reviewers,
        origins: node
            .body
            .get("origins")
            .and_then(serde_json::Value::as_array)
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
            .unwrap_or_default(),
        origin_message_id: view.origin_message_id,
        origin_thread_id: view.origin_thread_id,
        audit_post_id: None,
        task: node,
    }
}
fn task_create(
    store: &Store,
    caller: &Caller,
    req: impromptu_tasks::TaskCreateReq,
) -> Result<TestTaskOut, impromptu_store::CommitError> {
    impromptu_tasks::create_task_in_store(store, caller, req)
        .map(|r| wrap_task_resp(r.task, r.node))
        .map_err(parse_task_err)
}
#[allow(dead_code)]
fn task_update(
    store: &Store,
    caller: &Caller,
    req: impromptu_tasks::TaskUpdateReq,
) -> Result<TestTaskOut, impromptu_store::CommitError> {
    impromptu_tasks::update_task_in_store(store, caller, &impromptu_tasks::TasksConfig::default(), req)
        .map(|r| wrap_task_resp(r.task, r.node))
        .map_err(parse_task_err)
}
use impromptu_swarm::{
    actor_upsert, query_conversation, register_swarm_domain_tools,
    reply_in_store, ActorUpsertReq, ConversationQuery, ReplyReq, Swarm, EDGE_KIND_APPROVES,
    EDGE_KIND_ABOUT, EDGE_KIND_ASSIGNED_TO, EDGE_KIND_REQUESTS_CHANGES, EDGE_KIND_REVIEW_BY,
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


fn swarm_host_bin() -> PathBuf {
    if let Some(p) = option_env!("IMP_SWARM_HOST_BIN_REL") {
        let pb = PathBuf::from(p);
        if pb.exists() {
            return std::fs::canonicalize(&pb).unwrap_or(pb);
        }
    }
    let self_exe = std::env::current_exe().unwrap();
    for base in self_exe.ancestors().skip(1).take(6) {
        for c in [base.join("swarm_host_bin"), base.join("examples").join("swarm_host_bin")] {
            if c.exists() {
                return c;
            }
        }
    }
    panic!("could not locate swarm_host_bin next to {}", self_exe.display());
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
    if matches!(name, "task_create" | "task_update" | "task_get" | "task_list" | "task_review") {
        assert!(
            !ctx.funcs.iter().any(|f| f.name == name),
            "impromptu_swarm must NOT register duplicate task CRUD tool {name}"
        );
        let tslot = TaskStoreSlot::with_store(Arc::new(store.clone()), if principal == "store" { Caller::store() } else { Caller::new(principal) }, TasksConfig::default());
        for f in build_task_tools(&tslot) { ctx.func(f); }
    }
    let func = ctx
        .funcs
        .into_iter()
        .find(|f| f.is_tool() && f.name == name)
        .unwrap_or_else(|| panic!("missing in-proc tool {name}"));
    let out = func.invoke(Input::new(name, Event::new("tool.call", args), 1), None).await?;
    Ok(match out.as_text() { Some(t) => serde_json::from_str(t).unwrap(), None => out.value })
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
                            claim_if_unassigned: Some(true),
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
            claim_if_unassigned: Some(true),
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
        TaskUpdateReq { task_id: "task-1".into(), claim_if_unassigned: Some(true), ..Default::default() },
    )
    .unwrap_err();
    assert!(matches!(parked_err, CommitError::PreconditionFailed(_)), "got {parked_err:?}");
}

#[test]
fn self_claim_grace_window_and_stalled_owner_steal_boundaries() {
    let t0 = 10_000_000_i64;
    let (store, clock) = clocked_swarm_store(t0);
    store.seed_owner("human:owner").unwrap();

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
            claim_if_unassigned: Some(true),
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
            force: Some(true),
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
            claim_if_unassigned: Some(true),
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
            force: Some(true),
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
                    claim_if_unassigned: Some(true),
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
            claim_if_unassigned: Some(true),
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
        TaskUpdateReq { task_id: t_busy.clone(), claim_if_unassigned: Some(true), ..Default::default() },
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
    assert_eq!(count_messages(), 0);
    assert_eq!(count_msg_events(), 0);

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
    assert_eq!(count_messages(), 0, "quiet progress updates must emit zero thread audit posts");
    assert_eq!(count_msg_events(), 0, "quiet progress updates must emit zero message events");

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
    assert!(r4.audit_post_id.is_none());
    assert_eq!(count_messages(), 0);

    task_review(
        &store,
        &Caller::new("agent:rev1"),
        TaskReviewReq {
            task_id: tid.clone(),
            verdict: ReviewVerdict::Approve,
            comment: Some("ship it".into()),
            store: None,
            defect_class: None,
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
            defect_class: None,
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
            defect_class: None,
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
    assert!(r_changes.node.has_tag("status:in_progress"));
    assert_eq!(
        store
            .edge_list_kind(Some(&r_changes.review.id), Some(&task_dst), Some(EDGE_KIND_ABOUT))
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
            defect_class: None,
        },
    )
    .unwrap();
    assert_eq!(r_app1.retracted_verdict, Some(ReviewVerdict::Changes));
    assert_eq!(r_app1.approvals, 1);
    assert_eq!(r_app1.outstanding_changes, 0);
    assert!(r_app1.node.has_tag("status:in_review"));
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
            defect_class: None,
        },
    )
    .unwrap();
    assert_eq!(r_app2.retracted_verdict, None);
    assert_eq!(r_app2.approvals, 2);
    assert!(r_app2.node.has_tag("status:approved"));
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
            defect_class: None,
        },
    )
    .unwrap();
    assert_eq!(r_flip.retracted_verdict, Some(ReviewVerdict::Approve));
    assert_eq!(r_flip.approvals, 1);
    assert_eq!(r_flip.outstanding_changes, 1);
    assert!(r_flip.node.has_tag("status:in_progress"));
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
            defect_class: None,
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
    for retired in ["task_create", "task_update", "task_get", "task_list"] {
        assert!(
            !ctx.funcs.iter().any(|f| f.name == retired),
            "impromptu_swarm must NOT duplicate impromptu_tasks tool {retired}"
        );
    }
    let sub_fn = ctx.funcs.iter().find(|f| f.name == "channel_subscribe").unwrap();
    let out = sub_fn
        .invoke(
            Input::new(
                "channel_subscribe",
                Event::new("tool.call", json!({ "store": "sec", "channel": "main" })),
                1,
            ),
            None,
        )
        .await
        .unwrap();
    let val: Value = serde_json::from_str(out.as_text().unwrap()).unwrap();
    assert_eq!(val["status"], json!("subscribed"));
    assert!(primary.edge_list(None, None).unwrap().is_empty());
    assert_eq!(secondary.edge_list(None, None).unwrap().len(), 1);

    let tid = task_create(
        &secondary,
        &Caller::new("agent:lead"),
        TaskCreateReq { title: "Secondary task".into(), ..Default::default() },
    )
    .unwrap()
    .task
    .id;

    // Reserved `"store"` principal is rejected on all workflow tools (both canonical
    // `impromptu_tasks` CRUD tools and `impromptu_swarm` review/subscription tools).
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
    let thread_id = created["task"]["thread_id"].as_str().unwrap_or(&tid).to_string();

    // 2. Worker w1 self-claims; worker w2 loses with PreconditionFailed.
    let claimed =
        call("agent:w1", "task_update", json!({ "task_id": tid, "claim_if_unassigned": true }))
            .await
            .unwrap();
    assert_eq!(claimed["task"]["owner"], json!("agent:w1"));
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn in_process_and_oop_impromptu_swarm_workflow_tools_match_one_to_one() {
    use impromptu_core::plugin::{
        HelloParams,
        ToolCallParams,
        CORE_PLUGIN_RPC_VERSION,
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
        METHOD_TOOLS_CALL,
    };
    use impromptu_core::plugin::ToolCallResult;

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
    let bin = swarm_host_bin();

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
    backing.register_graph_schemas(impromptu_tasks::register_tasks_graph_schemas).unwrap();
    let hooks = backing.hooks().unwrap().clone();
    let loaded =
        hooks.load_oop_store_plugins(Some(&cfg_path), &[], HostContext::default()).await.unwrap();
    assert_eq!(loaded, 1);

    struct SharedHookedMem {
        default_target: String,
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

        fn default_store(
            &self,
        ) -> Result<Option<(String, impromptu_store::rpc_server::OpenedStore)>, impromptu_core::rpc::RpcError>
        {
            Ok(Some((
                "default".into(),
                impromptu_store::rpc_server::OpenedStore {
                    backend: Arc::clone(&self.backend),
                    backend_name: "memory".into(),
                    path: Some(self.default_target.clone()),
                    shared_hooks: Some(Arc::clone(&self.hooks)),
                },
            )))
        }
    }
    let opener: Arc<dyn impromptu_store::rpc_server::StoreServerOpener> =
        Arc::new(SharedHookedMem {
            default_target: db_path.to_string_lossy().into_owned(),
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

    let oop_backing = backing.clone();
    let oop_snap = run_workflow_scenario(&backing, |principal, tool, args| {
        let bin = bin.clone();
        let sock = sock_path.clone();
        let cfg = cfg_path.clone();
        let db = db_path.clone();
        let st = oop_backing.clone();
        async move {
            if matches!(tool, "task_create" | "task_update" | "task_review") {
                return call_inproc_tool(&st, principal, tool, args).await;
            }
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
    assert_eq!(inproc_snap.audit_count_after_quiet, 0); // zero chat [task] audit spam posts
    assert_eq!(inproc_snap.audit_count_final, 0);
}

#[test]
fn parked_tag_and_reason_survive_status_changes_across_human_store_and_agent_callers() {
    let store = in_memory_store();
    configure_swarm_store(&store);
    store.install_hook_plugin(&Swarm::default()).unwrap();
    for (id, role) in [("agent:lead", "role:lead"), ("agent:worker1", "role:worker")] {
        store
            .node_put(
                &Caller::store(),
                impromptu_store::NodePutReq {
                    id: Some(id.into()),
                    tags: vec!["actor".into(), "agent".into(), role.into()],
                    body: json!({}),
                    expected_version: None,
                },
            )
            .unwrap();
    }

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
    assert!(unparked.audit_post_id.is_none());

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
    assert!(agent_moved.audit_post_id.is_none());
    // Non-override role:worker cannot clear agent:lead's parked tag or parked_reason.
    let worker_try = task_update(
        &store,
        &Caller::new("agent:worker1"),
        TaskUpdateReq {
            task_id: t_agent.id.clone(),
            status: Some(TaskStatus::Todo),
            parked_reason: Some(String::new()),
            remove_tags: vec!["parked".into(), "circuit-open".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .task;
    assert!(worker_try.has_tag("parked"));
    assert_eq!(worker_try.body["parked_reason"], json!("cap wait"));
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
                body: json!({ "title": format!("t{n}"), "status": "done", "required_approvals": 0 }),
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
            body: json!({ "title": format!("t{n}-touched"), "status": "done", "required_approvals": 0 }),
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
            claim_if_unassigned: Some(true),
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
                claim_if_unassigned: Some(true),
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
            claim_if_unassigned: Some(true),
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
            claim_if_unassigned: Some(true),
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
            defect_class: None,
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
            claim_if_unassigned: Some(true),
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
            claim_if_unassigned: Some(true),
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
            defect_class: None,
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
            defect_class: None,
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
            defect_class: None,
        },
    )
    .unwrap();
    assert_eq!(r1.approvals, 1);
    assert!(r1.node.has_tag("status:in_review"));

    // Outstanding requests_changes bounces `in_review -> in_progress` (even without ReviewGate)
    // and blocks auto-approval after the worker re-requests review with 2 other approvals.
    let r2_chg = task_review(
        &store,
        &Caller::new("agent:rev2"),
        TaskReviewReq {
            task_id: tid.clone(),
            verdict: ReviewVerdict::Changes,
            comment: Some("fix edge case".into()),
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    assert!(r2_chg.node.has_tag("status:in_progress"));
    task_update(
        &store,
        &Caller::new("agent:worker1"),
        TaskUpdateReq {
            task_id: tid.clone(),
            status: Some(TaskStatus::InReview),
            ..Default::default()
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
            defect_class: None,
        },
    )
    .unwrap();
    assert_eq!(r3.approvals, 2);
    assert_eq!(r3.outstanding_changes, 1);
    assert!(r3.node.has_tag("status:in_review"));

    // rev2 retracts changes -> approve: atomically flips in_review -> approved and emits once.
    let r2_ok = task_review(
        &store,
        &Caller::new("agent:rev2"),
        TaskReviewReq {
            task_id: tid.clone(),
            verdict: ReviewVerdict::Approve,
            comment: Some("fixed".into()),
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    assert_eq!(r2_ok.retracted_verdict, Some(ReviewVerdict::Changes));
    assert_eq!(r2_ok.outstanding_changes, 0);
    assert!(r2_ok.node.has_tag("status:approved"));
    assert!(!r2_ok.node.has_tag("status:in_review"));
    assert_eq!(r2_ok.node.body["status"], json!("approved"));

    // Repeated approve is idempotent: stays approved, approvals unchanged, no duplicate event.
    let r2_dup = task_review(
        &store,
        &Caller::new("agent:rev2"),
        TaskReviewReq {
            task_id: tid.clone(),
            verdict: ReviewVerdict::Approve,
            comment: Some("repeat".into()),
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    assert!(r2_dup.node.has_tag("status:approved"));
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
            pending_change: Some(json!("cl/4701")),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(set_cl.task.body["pending_change"], json!("cl/4701"));

    assert!(task_update(
        &store,
        &Caller::new("agent:w1"),
        TaskUpdateReq {
            task_id: tid.clone(),
            pending_change: Some(json!("cl/4701 extra")),
            ..Default::default()
        },
    )
    .is_err());

    let cleared = task_update(
        &store,
        &Caller::new("agent:w1"),
        TaskUpdateReq {
            task_id: tid.clone(),
            pending_change: Some(Value::Null),
            resolution: Some(impromptu_tasks::TaskResolution::AlreadyShipped),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(cleared.task.body.get("pending_change").is_none());
    assert!(cleared.task.body.get("pending_cl").is_none());
    assert_eq!(cleared.task.body["resolution"], json!("already_shipped"));

    let cleared_res = task_update(
        &store,
        &Caller::new("agent:w1"),
        TaskUpdateReq { task_id: tid, clear_resolution: Some(true), ..Default::default() },
    )
    .unwrap();
    assert!(cleared_res.task.body.get("resolution").is_none());
}

#[test]
fn consolidate_main_channel_is_idempotent_preserves_threads_and_emits_zero_spurious_wakes() {
    use impromptu_store::CommitOp;
    let (store, _) = clocked_swarm_store(1_000_000);
    store.seed_owner("human:owner").unwrap();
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
    assert_eq!(r1.migrated_tasks_goals, 1);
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
    store.seed_owner("human:owner").unwrap();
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
    store.seed_owner("human:owner").unwrap();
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
            defect_class: None,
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
            defect_class: None,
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
fn task_linked_reply_on_non_flywheel_chat_thread_stays_on_parent_channel() {
    use impromptu_swarm::{
        channel_create, ChannelCreateReq, MAIN_CHANNEL, TAG_PLUGIN_CHANNEL,
    };

    let (store, _clock) = clocked_swarm_store(2_000_000);
    store.seed_owner("human:owner").unwrap();
    let owner = Caller::human("owner").unwrap();
    let lead = Caller::agent("lead").unwrap();
    let worker = Caller::agent("worker1").unwrap();

    // Register `channel:imp::flywheel` (`route_about_tags = ["task"]`) and user channel `eng`.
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
    channel_create(
        &store,
        &owner,
        ChannelCreateReq { name: "eng".into(), description: Some("Engineering".into()) },
    )
    .unwrap();

    // Create a flywheel task (`channel:imp::flywheel`, dedicated `thread_id = fw_root`).
    let created = task_create(
        &store,
        &lead,
        TaskCreateReq {
            title: "Task with dedicated flywheel thread".into(),
            owner: Some("worker1".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let task_id = created.task.id.clone();
    let fw_root_id = created.thread_id.expect("task root thread_id");
    assert!(created.task.has_tag("channel:imp::flywheel"));

    // Seed explicit `channel:main` root, untagged legacy `main` message root, untagged `post`
    // root, `channel:eng` root, and a non-post `doc` node.
    for (id, tags, body) in [
        (
            "msg-main-explicit",
            vec!["message", "channel:main", "view:chat"],
            json!({ "body": "Explicit main root", "channel": "main" }),
        ),
        (
            "msg-main-untagged",
            vec!["message", "view:chat"],
            json!({ "body": "Untagged legacy main root" }),
        ),
        (
            "post-main-untagged",
            vec!["post"],
            json!({ "body": "Untagged legacy post root" }),
        ),
        (
            "msg-eng-root",
            vec!["message", "channel:eng"],
            json!({ "body": "Engineering root", "channel": "eng" }),
        ),
        (
            "doc-non-post",
            vec!["doc"],
            json!({ "title": "Design doc" }),
        ),
    ] {
        store
            .node_put(
                &owner,
                NodePutReq {
                    id: Some(id.into()),
                    tags: tags.into_iter().map(str::to_string).collect(),
                    body,
                    expected_version: None,
                },
            )
            .unwrap();
    }

    // 1. Explicit `channel:main` root + `node_id: task` stays on `main` for both `channel: None`
    //    and `channel: Some("main")` (including Brief 1-tap decision replies).
    let main_reply_none = reply_in_store(
        &store,
        &owner,
        ReplyReq {
            thread_id: Some("msg-main-explicit".into()),
            node_id: Some(task_id.clone()),
            body: "Owner reply with channel None".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(main_reply_none.message.body["channel"], json!(MAIN_CHANNEL));
    assert!(main_reply_none.message.has_tag("channel:main"));
    assert!(!main_reply_none.message.has_tag("channel:imp::flywheel"));

    let main_reply_explicit = reply_in_store(
        &store,
        &owner,
        ReplyReq {
            thread_id: Some("msg-main-explicit".into()),
            node_id: Some(task_id.clone()),
            channel: Some("main".into()),
            source_view: Some("brief".into()),
            body: "Brief 1-tap decision reply".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(main_reply_explicit.message.body["channel"], json!(MAIN_CHANNEL));
    assert!(main_reply_explicit.message.has_tag("channel:main"));
    assert!(!main_reply_explicit.message.has_tag("channel:imp::flywheel"));

    // 2. Untagged legacy `main` message root & untagged `post` root + `node_id: task` stay on `main`.
    for (tid, ch_arg) in [
        ("msg-main-untagged", None),
        ("msg-main-untagged", Some("main".to_string())),
        ("post-main-untagged", None),
    ] {
        let out = reply_in_store(
            &store,
            &owner,
            ReplyReq {
                thread_id: Some(tid.into()),
                node_id: Some(task_id.clone()),
                channel: ch_arg,
                body: format!("Reply on {tid}"),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(out.message.body["channel"], json!(MAIN_CHANNEL), "parent={tid}");
        assert!(out.message.has_tag("channel:main"), "parent={tid}");
        assert!(!out.message.has_tag("channel:imp::flywheel"), "parent={tid}");
    }

    // 3. Nested reply whose parent is a `main`-thread message carrying `node_id: task` stays on `main`.
    let nested = reply_in_store(
        &store,
        &owner,
        ReplyReq {
            thread_id: Some(main_reply_none.message.id.clone()),
            node_id: Some(task_id.clone()),
            body: "Nested follow-up on main".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(nested.message.body["channel"], json!(MAIN_CHANNEL));
    assert!(nested.message.has_tag("channel:main"));
    assert!(!nested.message.has_tag("channel:imp::flywheel"));

    // 4. User-channel parent (`channel:eng`) + `node_id: task` inherits `eng`.
    let eng_reply = reply_in_store(
        &store,
        &owner,
        ReplyReq {
            thread_id: Some("msg-eng-root".into()),
            node_id: Some(task_id.clone()),
            channel: Some("main".into()),
            body: "Task note on eng thread".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(eng_reply.message.body["channel"], json!("eng"));
    assert!(eng_reply.message.has_tag("channel:eng"));
    assert!(!eng_reply.message.has_tag("channel:imp::flywheel"));

    // 5. Preserved flywheel inheritance: standalone `node_id: task` (`thread_id: None`),
    //    `thread_id: task_id`, non-post `thread_id: doc-non-post`, and `thread_id: fw_root`.
    for (label, tid, ch_arg) in [
        ("standalone node_id=task", None, None),
        ("thread_id=task", Some(task_id.clone()), None),
        ("non-post thread_id=doc", Some("doc-non-post".to_string()), None),
        ("thread_id=fw_root", Some(fw_root_id), Some("main".to_string())),
    ] {
        let out = reply_in_store(
            &store,
            &worker,
            ReplyReq {
                thread_id: tid,
                node_id: Some(task_id.clone()),
                channel: ch_arg,
                body: format!("Flywheel reply ({label})"),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(out.message.body["channel"], json!("imp::flywheel"), "{label}");
        assert!(out.message.has_tag("channel:imp::flywheel"), "{label}");
        assert!(!out.message.has_tag("channel:main"), "{label}");
    }
}

#[test]
fn task_create_ids_stay_monotonic_after_soft_delete_and_compaction() {
    use impromptu_store::{CommitOp, NodeQuery, ProtectedWrites};
    use impromptu_swarm::edges::{is_non_post_node, swarm_protected_writes_rules};

    let open_configured = |backend: Arc<MemoryBackend>| {
        let mut pw = ProtectedWrites::default();
        pw.extend_rules(swarm_protected_writes_rules());
        let st = Store::from_backend(backend).with_protected_writes(pw);
        st.seed_owner("human:owner").unwrap();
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
        if let Some(aid) = created.audit_post_id { old_audit_ids.push(aid); }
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
    assert!(t6_edges.is_empty(), "unexpected edges on task-6: {t6_edges:?}");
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
    // `impromptu_store_sqlite` is private to `state/store`).
    let hwm_node = store.node_get(TASKS_SEQ_NODE_ID).unwrap().expect("hwm node");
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
                    body: json!({ "title": format!("legacy-{n}"), "status": "done", "required_approvals": 0 }),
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
                    kind: Some("about".into()),
                },
            ],
        )
        .unwrap();
    for n in 1..=3 {
        assert!(store.node_delete(&lead, &format!("task-{n}"), None).unwrap());
    }
    assert!(store.node_get(TASKS_SEQ_NODE_ID).unwrap().is_none());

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
                    kind: Some("about".into()),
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
                body: json!({ "title": "legacy-5", "status": "done", "required_approvals": 0 }),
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
    store.seed_owner("human:owner").unwrap();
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
    store.seed_owner("human:owner").unwrap();
    store.seed_owner("human:alice").unwrap();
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
    let rep = consolidate_main_channel(&store.clone().with_caller(alice.clone())).unwrap();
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
    let rep2 = consolidate_main_channel(&store.clone().with_caller(alice.clone())).unwrap();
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

#[test]
fn consolidate_main_channel_preserves_non_channel_nodes_with_bare_channel_tag() {
    use impromptu_store::CommitOp;
    use impromptu_swarm::{
        channel_create, channel_delete, channel_update, channel_usage_counts,
        consolidate_main_channel, ChannelCreateReq, ChannelUpdateReq, ConsolidateMainChannelReport,
        TAG_CHANNEL, TAG_PLUGIN_CHANNEL, TAG_USER_CHANNEL,
    };

    let (store, clock) = clocked_swarm_store(2_000_000);
    store.seed_owner("human:owner").unwrap();
    let owner = Caller::new("human:owner");

    // Seed a valid plugin channel (`imp::flywheel`) and a valid user channel (`design`).
    store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("channel:imp::flywheel".into()),
                tags: vec![
                    TAG_CHANNEL.into(),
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
                    "show_in_chat": true,
                    "visible": true,
                }),
                expected_version: None,
            },
        )
        .unwrap();
    channel_create(
        &store,
        &owner,
        ChannelCreateReq { name: "design".into(), description: Some("Design notes".into()) },
    )
    .unwrap();

    // Seed a real task created via `task_create` carrying the bare `"channel"` topic tag.
    let created_task = task_create(
        &store,
        &owner,
        TaskCreateReq {
            id: Some("task-49".into()),
            title: "Keep bare channel topic tag".into(),
            channel: Some("imp::flywheel".into()),
            tags: vec![TAG_CHANNEL.into(), "bug".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(created_task.task.has_tag("topic:channel"));
    assert!(!created_task.task.has_tag(TAG_CHANNEL));
    assert!(created_task.task.has_tag("channel:imp::flywheel"));

    // Seed legacy pre-W5 non-`channel:*` entity nodes carrying bare `"channel"` +
    // `"channel:imp::flywheel"` (plus `channel:main` / unscoped variants and a `channel:*` node
    // carrying an entity tag) via `warn_only` to verify `consolidate_main_channel`'s guard.
    store.set_schema_warn_only(true).unwrap();
    store
        .commit_as(
            &owner,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("msg-ch-1".into()),
                    tags: vec!["message".into(), TAG_CHANNEL.into(), "channel:imp::flywheel".into()],
                    owner: owner.principal.clone(),
                    body: json!({"body": "Discussing channel UX", "channel": "imp::flywheel"}),
                },
                CommitOp::PutNode {
                    id: Some("goal-ch-1".into()),
                    tags: vec![
                        "goal".into(),
                        "status:active".into(),
                        TAG_CHANNEL.into(),
                        "channel:imp::flywheel".into(),
                    ],
                    owner: owner.principal.clone(),
                    body: json!({"title": "Channel polish", "status": "active", "channel": "imp::flywheel"}),
                },
                CommitOp::PutNode {
                    id: Some("fb-ch-1".into()),
                    tags: vec!["feedback".into(), TAG_CHANNEL.into(), "channel:imp::flywheel".into()],
                    owner: owner.principal.clone(),
                    body: json!({"summary": "Channel switcher feedback", "channel": "imp::flywheel"}),
                },
                CommitOp::PutNode {
                    id: Some("rev-ch-1".into()),
                    tags: vec!["review".into(), TAG_CHANNEL.into(), "channel:imp::flywheel".into()],
                    owner: owner.principal.clone(),
                    body: json!({"verdict": "approve", "channel": "imp::flywheel"}),
                },
                CommitOp::PutNode {
                    id: Some("kn-ch-1".into()),
                    tags: vec!["knowledge".into(), TAG_CHANNEL.into(), "channel:imp::flywheel".into()],
                    owner: owner.principal.clone(),
                    body: json!({"title": "Channel runbook", "channel": "imp::flywheel"}),
                },
                CommitOp::PutNode {
                    id: Some("misc-ch-1".into()),
                    tags: vec![TAG_CHANNEL.into(), "channel:imp::flywheel".into()],
                    owner: owner.principal.clone(),
                    body: json!({"note": "Untyped node tagged channel"}),
                },
                CommitOp::PutNode {
                    id: Some("task-main-ch".into()),
                    tags: vec![
                        "task".into(),
                        "status:todo".into(),
                        TAG_CHANNEL.into(),
                        "channel:main".into(),
                    ],
                    owner: owner.principal.clone(),
                    body: json!({"title": "Main channel task", "channel": "main"}),
                },
                CommitOp::PutNode {
                    id: Some("msg-bare-ch".into()),
                    tags: vec!["message".into(), TAG_CHANNEL.into()],
                    owner: owner.principal.clone(),
                    body: json!({"body": "Unscoped message tagged channel"}),
                },
                CommitOp::PutNode {
                    id: Some("channel:entity-collision".into()),
                    tags: vec![TAG_CHANNEL.into(), "task".into(), "channel:ops".into()],
                    owner: owner.principal.clone(),
                    body: json!({"title": "Defensive non-channel entity tag guard"}),
                },
                // Bare-`"channel"`-tagged members of a preserved user channel (`design`).
                CommitOp::PutNode {
                    id: Some("task-design-ch".into()),
                    tags: vec![
                        "task".into(),
                        "status:todo".into(),
                        TAG_CHANNEL.into(),
                        "channel:design".into(),
                    ],
                    owner: owner.principal.clone(),
                    body: json!({"title": "Design channel task", "channel": "design"}),
                },
                CommitOp::PutNode {
                    id: Some("msg-design-ch".into()),
                    tags: vec!["message".into(), TAG_CHANNEL.into(), "channel:design".into()],
                    owner: owner.principal.clone(),
                    body: json!({"body": "Design channel message", "channel": "design"}),
                },
                // Bare-`"channel"`-tagged members of a legacy channel (`ops`) that should migrate
                // to `main` (not be deleted or stranded) while keeping their `"channel"` topic tag.
                CommitOp::PutNode {
                    id: Some("task-legacy-ch".into()),
                    tags: vec![
                        "task".into(),
                        "status:todo".into(),
                        TAG_CHANNEL.into(),
                        "channel:ops".into(),
                    ],
                    owner: owner.principal.clone(),
                    body: json!({"title": "Legacy ops task", "channel": "ops"}),
                },
                CommitOp::PutNode {
                    id: Some("msg-legacy-ch".into()),
                    tags: vec!["message".into(), TAG_CHANNEL.into(), "channel:ops".into()],
                    owner: owner.principal.clone(),
                    body: json!({"body": "Legacy ops message", "channel": "ops"}),
                },
                // Genuine legacy/malformed `channel:*` metadata nodes that MUST still be deleted.
                CommitOp::PutNode {
                    id: Some("channel:ops".into()),
                    tags: vec![TAG_CHANNEL.into()],
                    owner: owner.principal.clone(),
                    body: json!({"name": "ops"}),
                },
                CommitOp::PutNode {
                    id: Some("channel:main".into()),
                    tags: vec![TAG_CHANNEL.into()],
                    owner: owner.principal.clone(),
                    body: json!({"name": "main"}),
                },
                CommitOp::PutNode {
                    id: Some("channel:bad-user".into()),
                    tags: vec![TAG_CHANNEL.into(), TAG_USER_CHANNEL.into()],
                    owner: owner.principal.clone(),
                    body: json!({"name": "bad-user"}),
                },
                CommitOp::PutNode {
                    id: Some("channel:imp::spoof".into()),
                    tags: vec![TAG_CHANNEL.into(), TAG_PLUGIN_CHANNEL.into()],
                    owner: owner.principal.clone(),
                    body: json!({"name": "imp::spoof", "source": "plugin", "plugin": "other"}),
                },
            ],
        )
        .unwrap();
    actor_upsert(
        &store,
        &owner,
        ActorUpsertReq {
            id: Some("agent:ch-worker".into()),
            tags: vec!["role:worker".into(), TAG_CHANNEL.into(), "channel:imp::flywheel".into()],
            meta: Some(json!({"channel": "imp::flywheel"})),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(store.node_get("agent:ch-worker").unwrap().unwrap().has_tag("topic:channel"));

    let untouched_ids = [
        "channel:imp::flywheel",
        "channel:design",
        "task-49",
        "msg-ch-1",
        "goal-ch-1",
        "fb-ch-1",
        "rev-ch-1",
        "kn-ch-1",
        "agent:ch-worker",
        "misc-ch-1",
        "task-main-ch",
        "msg-bare-ch",
        "channel:entity-collision",
        "task-design-ch",
        "msg-design-ch",
    ];
    let snapshots: Vec<(&str, u64, Vec<String>, Value)> = untouched_ids
        .iter()
        .map(|id| {
            let n = store.node_get(id).unwrap().unwrap();
            assert!(!n.deleted, "{id} should exist before consolidation");
            (*id, n.version, n.tags, n.body)
        })
        .collect();

    // `GoalSync` auto-creates a goal on `channel:ops` for each human-authored task seeded on
    // `channel:ops` (`task-legacy-ch` and `channel:entity-collision`); those goals migrate to
    // `channel:main` alongside `task-legacy-ch`, while `channel:entity-collision` stays untouched.
    let legacy_ops_goals = store
        .node_query(impromptu_store::NodeQuery {
            tags: vec!["goal".into(), "channel:ops".into()],
            ..Default::default()
        })
        .unwrap()
        .len();

    clock.store(2_005_000, Ordering::SeqCst);
    let report = consolidate_main_channel(&store).unwrap();
    assert_eq!(report.deleted_channel_nodes, 4, "report={report:?}");
    assert_eq!(report.migrated_tasks_goals, 1 + legacy_ops_goals, "report={report:?}");
    assert_eq!(report.migrated_messages, 1, "report={report:?}");
    assert_eq!(report.migrated_actors, 0, "report={report:?}");

    for (id, version, tags, body) in snapshots {
        let after = store.node_get(id).unwrap().unwrap_or_else(|| panic!("{id} missing"));
        assert!(!after.deleted, "{id} must not be soft-deleted");
        assert_eq!(after.version, version, "{id} version changed");
        assert_eq!(after.tags, tags, "{id} tags changed");
        assert_eq!(after.body, body, "{id} body changed");
    }

    for stale_id in ["channel:ops", "channel:main", "channel:bad-user", "channel:imp::spoof"] {
        assert!(
            store.node_get(stale_id).unwrap().is_none_or(|n| n.deleted),
            "{stale_id} should be soft-deleted"
        );
    }

    for migrated_id in ["task-legacy-ch", "msg-legacy-ch"] {
        let after = store.node_get(migrated_id).unwrap().unwrap();
        assert!(!after.deleted, "{migrated_id} must not be deleted");
        assert!(after.has_tag(TAG_CHANNEL), "{migrated_id} must retain bare channel tag");
        assert!(after.has_tag("channel:main") && !after.has_tag("channel:ops"));
        assert_eq!(after.body["channel"], json!("main"));
    }

    // Consolidation remains idempotent on a second pass.
    assert_eq!(consolidate_main_channel(&store).unwrap(), ConsolidateMainChannelReport::default());

    // `channel_usage_counts` and rename/delete migrations also treat bare-`"channel"`-tagged
    // tasks and messages as channel members rather than channel metadata nodes.
    let counts = channel_usage_counts(&store, "design").unwrap();
    assert_eq!(counts.task_count, 1);
    assert_eq!(counts.message_count, 1);

    let renamed = channel_update(
        &store,
        &owner,
        "design",
        ChannelUpdateReq { name: Some("ux".into()), ..Default::default() },
    )
    .unwrap();
    assert_eq!(renamed.migrated_tasks, 1);
    assert_eq!(renamed.migrated_messages, 1);
    for id in ["task-design-ch", "msg-design-ch"] {
        let n = store.node_get(id).unwrap().unwrap();
        assert!(n.has_tag(TAG_CHANNEL) && n.has_tag("channel:ux") && !n.has_tag("channel:design"));
        assert_eq!(n.body["channel"], json!("ux"));
    }

    let deleted = channel_delete(&store, &owner, "ux").unwrap();
    assert!(deleted.deleted);
    assert_eq!(deleted.moved_tasks, 1);
    assert_eq!(deleted.moved_messages, 1);
    for id in ["task-design-ch", "msg-design-ch"] {
        let n = store.node_get(id).unwrap().unwrap();
        assert!(n.has_tag(TAG_CHANNEL) && n.has_tag("channel:main") && !n.has_tag("channel:ux"));
        assert_eq!(n.body["channel"], json!("main"));
    }
    store.set_schema_warn_only(false).unwrap();
}

#[test]
fn task_provenance_bidirectional_round_trips_cas_and_deleted_origins() {
    use impromptu_swarm::{
        derived_work_for_message, derived_work_for_messages, origin_message_ids,
        origin_messages_for, DerivedWorkKind, EDGE_KIND_DERIVED_FROM,
    };

    let store = in_memory_store();
    configure_swarm_store(&store);
    let alice = Caller::new("human:alice");
    let lead = Caller::new("agent:lead");

    let root = reply_in_store(
        &store,
        &alice,
        ReplyReq { body: "Please add provenance tracking".into(), ..Default::default() },
    )
    .unwrap()
    .message;
    let reply1 = reply_in_store(
        &store,
        &alice,
        ReplyReq {
            thread_id: Some(root.id.clone()),
            body: "Also support multiple follow-ups".into(),
            ..Default::default()
        },
    )
    .unwrap()
    .message;
    let reply2 = reply_in_store(
        &store,
        &alice,
        ReplyReq {
            thread_id: Some(root.id.clone()),
            body: "And show live status on mobile".into(),
            ..Default::default()
        },
    )
    .unwrap()
    .message;
    let plain = reply_in_store(
        &store,
        &alice,
        ReplyReq { body: "Just chatting".into(), ..Default::default() },
    )
    .unwrap()
    .message;

    // 0-origin task and 0-work message stay clean.
    let self_task = task_create(
        &store,
        &lead,
        TaskCreateReq { id: Some("t-self".into()), title: "Cron cleanup".into(), ..Default::default() },
    )
    .unwrap();
    assert!(self_task.origin_message_id.is_none());
    assert!(self_task.origin_thread_id.is_none());
    assert!(self_task.origins.is_empty());
    assert!(origin_messages_for(&store, &self_task.task).unwrap().is_empty());
    assert!(derived_work_for_message(&store, &plain.id).unwrap().is_empty());

    // Subscribe to reply1 to verify `derived_from` is pub/sub-isolated (no spurious fan-out).
    let mut sub = store.subscribe(&[Handle::Node(reply1.id.clone())]).unwrap();

    // 1:1 creation from a reply derives `origin_thread_id = root.id` and records `derived_from`,
    // without posting the task's audit message into the human thread.
    let t1 = task_create(
        &store,
        &lead,
        TaskCreateReq {
            id: Some("t-prov-1".into()),
            title: "Store provenance edges".into(),
            origin_message_id: Some(format!("node:{}", reply1.id)),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(t1.origin_message_id.as_deref(), Some(reply1.id.as_str()));
    assert_eq!(t1.origin_thread_id.as_deref(), Some(root.id.as_str()));
    assert_eq!(t1.origins, vec![reply1.id.clone()]);
    assert_eq!(t1.task.body["origin_message_id"], json!(reply1.id));
    assert_eq!(t1.task.body["origin_thread_id"], json!(root.id));
    assert_ne!(t1.thread_id.as_deref(), Some(root.id.as_str()));
    assert_eq!(
        store.edge_list_kind(Some("t-prov-1"), None, Some(EDGE_KIND_DERIVED_FROM)).unwrap().len(),
        1
    );
    assert!(sub.try_recv().is_none(), "derived_from must not wake origin message subscribers");

    // 1:N: a second task spawned from the same reply.
    let t2 = task_create(
        &store,
        &lead,
        TaskCreateReq {
            id: Some("t-prov-2".into()),
            title: "Render provenance pill".into(),
            origin_message_id: Some(reply1.id.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    let linked = derived_work_for_message(&store, &reply1.id).unwrap();
    assert_eq!(linked.len(), 2);
    assert!(linked.iter().all(|w| w.kind == DerivedWorkKind::Task && w.status == "todo"));

    // Live status transitions reflected immediately in `derived_work_for_message` with status rank order.
    for (status, expected, step) in [
        (TaskStatus::InProgress, "in_progress", Some("Editing workflow.rs")),
        (TaskStatus::InReview, "in_review", None),
        (TaskStatus::Blocked, "blocked", None),
        (TaskStatus::Done, "done", None),
    ] {
        task_update(
            &store,
            &lead,
            TaskUpdateReq {
                task_id: t1.task.id.clone(),
                status: Some(status),
                active_form: step.map(str::to_string),
                ..Default::default()
            },
        )
        .unwrap();
        let list = derived_work_for_message(&store, &reply1.id).unwrap();
        let item = list.iter().find(|w| w.id == "t-prov-1").unwrap();
        assert_eq!(item.status, expected);
        if let Some(s) = step {
            assert_eq!(item.active_form.as_deref(), Some(s));
        }
        if expected == "blocked" {
            assert_eq!(list[0].id, "t-prov-1", "blocked sorts ahead of todo");
        }
        if expected == "done" {
            assert_eq!(list[0].id, "t-prov-2", "todo sorts ahead of done");
        }
    }

    // N:1: attaching follow-up messages preserves the original primary `origin_message_id`.
    let cur_t1 = store.node_get("t-prov-1").unwrap().unwrap();
    let stale_err = task_update(
        &store,
        &lead,
        TaskUpdateReq {
            task_id: "t-prov-1".into(),
            add_origins: vec![reply2.id.clone()],
            expected_version: Some(cur_t1.version.saturating_sub(1)),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(matches!(stale_err, CommitError::PreconditionFailed(_)), "got {stale_err:?}");
    assert_eq!(origin_message_ids(&store, "t-prov-1").unwrap(), vec![reply1.id.clone()]);

    let updated = task_update(
        &store,
        &lead,
        TaskUpdateReq {
            task_id: "t-prov-1".into(),
            origin_message_id: Some(reply2.id.clone()),
            add_origins: vec![root.id.clone(), reply2.id.clone()],
            expected_version: Some(cur_t1.version),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(updated.origin_message_id.as_deref(), Some(reply1.id.as_str()));
    assert_eq!(updated.origin_thread_id.as_deref(), Some(root.id.as_str()));
    assert_eq!(updated.origins.len(), 3);
    assert_eq!(updated.origins[0], reply1.id);
    assert_eq!(derived_work_for_message(&store, &reply2.id).unwrap()[0].id, "t-prov-1");

    // Backfill an existing 0-origin task.
    let backfilled = task_update(
        &store,
        &lead,
        TaskUpdateReq {
            task_id: "t-self".into(),
            origin_message_id: Some(reply2.id.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(backfilled.origin_message_id.as_deref(), Some(reply2.id.as_str()));
    assert_eq!(backfilled.origin_thread_id.as_deref(), Some(root.id.as_str()));

    // Validation: missing, non-message, self-ref, and add+remove conflict are rejected.
    for bad in ["msg-does-not-exist", "t-prov-1"] {
        let err = task_create(
            &store,
            &lead,
            TaskCreateReq {
                title: "Bad origin".into(),
                origin_message_id: Some(bad.into()),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(matches!(err, CommitError::Validation(_)), "bad={bad}: {err:?}");
    }
    let conflict = task_update(
        &store,
        &lead,
        TaskUpdateReq {
            task_id: "t-prov-1".into(),
            add_origins: vec![plain.id.clone()],
            remove_origins: vec![plain.id.clone()],
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(matches!(conflict, CommitError::Validation(_)));

    // Deleting an origin message after linking yields `deleted: true` without breaking updates,
    // and removing the primary origin promotes the next remaining origin.
    store.node_delete(&alice, &reply1.id, None).unwrap();
    let del_err = task_create(
        &store,
        &lead,
        TaskCreateReq {
            title: "Deleted origin".into(),
            origin_message_id: Some(reply1.id.clone()),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(matches!(del_err, CommitError::Validation(_)));

    let t1_node = store.node_get("t-prov-1").unwrap().unwrap();
    let origins = origin_messages_for(&store, &t1_node).unwrap();
    assert_eq!(origins.len(), 3);
    assert_eq!(origins[0].message_id, reply1.id);
    assert!(origins[0].primary && origins[0].deleted);
    assert_eq!(origins[0].thread_id.as_deref(), Some(root.id.as_str()));
    assert!(origins[1..].iter().all(|o| !o.primary && !o.deleted && o.snippet.is_some()));

    let promoted = task_update(
        &store,
        &lead,
        TaskUpdateReq {
            task_id: "t-prov-1".into(),
            remove_origins: vec![reply1.id.clone()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_ne!(promoted.origin_message_id.as_deref(), Some(reply1.id.as_str()));
    assert_eq!(promoted.origin_thread_id.as_deref(), Some(root.id.as_str()));
    assert_eq!(promoted.origins.len(), 2);

    // Superseded and deleted tasks are excluded from `derived_work_for_messages`,
    // and batching works across > MAX_SNAPSHOT_READS (64) message IDs.
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some(t2.task.id.clone()),
                tags: vec![TAG_TASK.into(), "status:todo".into(), "superseded".into()],
                body: t2.task.body.clone(),
                expected_version: None,
            },
        )
        .unwrap();
    let mut batch_ids: Vec<String> = (0..75).map(|i| format!("msg-empty-{i}")).collect();
    batch_ids.push(reply2.id.clone());
    batch_ids.push(reply1.id.clone());
    let batch = derived_work_for_messages(&store, &batch_ids).unwrap();
    assert!(!batch.contains_key(&plain.id));
    assert!(!batch.contains_key(&reply1.id));
    assert_eq!(batch.get(&reply2.id).unwrap().len(), 2);
}

fn create_in_review_task(store: &Store, title: &str, reviewer: &str) -> String {
    let created = task_create(
        store,
        &Caller::new("agent:lead"),
        TaskCreateReq {
            title: title.into(),
            owner: Some("agent:w1".into()),
            reviewers: vec![reviewer.into()],
            status: Some(TaskStatus::InReview),
            ..Default::default()
        },
    )
    .unwrap();
    created.task.id
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_review_defect_class_validation_persistence_dedup_retraction_and_shift_left() {
    use impromptu_store::backend::normalize_tag;
    use impromptu_tasks::{
        defect_rollup_node_id, review_defect_rollup, DefectClass, DefectRollupQuery,
        DEFAULT_SHIFT_LEFT_THRESHOLD, DEFAULT_SHIFT_LEFT_WINDOW_MS, EVENT_REVIEW_DEFECT_RECORDED,
        EVENT_REVIEW_SHIFT_LEFT, TAG_DEFECT_ROLLUP,
    };

    // Every typed DefectClass maps to an already-canonical normalized `defect:<class>` tag,
    // and `plugin.toml` stays in 1:1 sync with `DefectClass::ALL`.
    let expected_variants: Vec<&str> = DefectClass::ALL.iter().map(|d| d.as_str()).collect();
    for dc in DefectClass::ALL {
        assert_eq!(normalize_tag(&dc.tag()).unwrap(), dc.tag());
    }
    let manifest: Value = impromptu_core::pkg::runtime::parse_toml_str(&raw_plugin_toml()).unwrap();
    assert!(!manifest["tools"].as_array().unwrap().iter().any(|t| t["name"].as_str() == Some("task_review")), "task_review moved to single-owner packages/tasks/plugin.toml");
    let tasks_manifest: Value =
        impromptu_core::pkg::runtime::parse_toml_str(impromptu_tasks::TASKS_PLUGIN_TOML).unwrap();
    let tr_tool = tasks_manifest["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"].as_str() == Some("task_review"))
        .expect("task_review in packages/tasks/plugin.toml");
    let manifest_enum: Vec<&str> = tr_tool["parameters"]["properties"]["defect_class"]["anyOf"][0]
        ["enum"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(manifest_enum, expected_variants);

    let t0 = 1_700_000_000_000i64;
    let (store, clock) = clocked_swarm_store(t0);
    let t1 = create_in_review_task(&store, "First defect task", "agent:rev1");
    let t2 = create_in_review_task(&store, "Second defect task", "agent:rev1");
    let t3 = create_in_review_task(&store, "Third defect task", "agent:rev2");
    let t_plain = create_in_review_task(&store, "Legacy task without defect_class", "agent:rev1");

    // 1. Invalid `defect_class` value and `defect_class` on `verdict="approve"` are rejected cleanly
    //    without writing a review node or verdict edge.
    let bad_enum = call_inproc_tool(
        &store,
        "agent:rev1",
        "task_review",
        json!({ "task_id": t1, "verdict": "changes", "defect_class": "not_a_real_class" }),
    )
    .await
    .expect_err("invalid defect_class must be rejected");
    assert!(bad_enum.contains("not_a_real_class"), "unexpected error: {bad_enum}");

    let bad_approve = call_inproc_tool(
        &store,
        "agent:rev1",
        "task_review",
        json!({ "task_id": t1, "verdict": "approve", "defect_class": "missing_test" }),
    )
    .await
    .expect_err("defect_class on approve must be rejected");
    assert!(bad_approve.contains("changes"), "unexpected error: {bad_approve}");
    assert!(store
        .node_query(impromptu_store::NodeQuery {
            tags: vec![TAG_REVIEW.into()],
            ..Default::default()
        })
        .unwrap()
        .is_empty());

    // 2. Omitting `defect_class` remains 100% backward-compatible (no defect tag, rollup, or event).
    let plain = call_inproc_tool(
        &store,
        "agent:rev1",
        "task_review",
        json!({ "task_id": t_plain, "verdict": "changes", "comment": "needs tweak" }),
    )
    .await
    .unwrap();
    assert!(plain.get("defect_class").is_none());
    assert!(plain.get("shift_left").is_none());
    assert!(!plain["review"]["tags"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t.as_str().unwrap().starts_with("defect:")));
    assert!(review_defect_rollup(&store, DefectRollupQuery::default()).unwrap().is_empty());

    // 3. First `changes` with `defect_class = missing_test` persists tag/body/event/rollup,
    //    does NOT yet emit `review.shift_left` (1 < 2).
    clock.store(t0 + 1_000, Ordering::SeqCst);
    let r1 = task_review(
        &store,
        &Caller::new("agent:rev1"),
        TaskReviewReq {
            task_id: t1.clone(),
            verdict: ReviewVerdict::Changes,
            comment: Some("add edge-case test".into()),
            defect_class: Some(DefectClass::MissingTest),
            store: None,
        },
    )
    .unwrap();
    assert_eq!(r1.defect_class, Some(DefectClass::MissingTest));
    assert!(r1.shift_left.is_none());
    assert!(r1.review.has_tag("defect:missing_test"));
    assert_eq!(r1.review.body["defect_class"], json!("missing_test"));
    let r1_rev = r1.review.body["task_revision"].as_str().unwrap().to_string();
    assert!(r1.node.has_tag("status:in_progress"), "ReviewGate flipped t1 back to in_progress");

    // 4. Re-submitting `changes` from the same reviewer on the same task revision (even after
    //    ReviewGate bumped `task.version` for `in_review -> in_progress`) does NOT double-count.
    clock.store(t0 + 2_000, Ordering::SeqCst);
    let r1_dup = task_review(
        &store,
        &Caller::new("agent:rev1"),
        TaskReviewReq {
            task_id: t1.clone(),
            verdict: ReviewVerdict::Changes,
            comment: Some("clarifying same missing test".into()),
            defect_class: Some(DefectClass::MissingTest),
            store: None,
        },
    )
    .unwrap();
    assert_eq!(r1_dup.review.body["task_revision"].as_str(), Some(r1_rev.as_str()));
    assert!(r1_dup.shift_left.is_none());
    let rollups = review_defect_rollup(&store, DefectRollupQuery::default()).unwrap();
    assert_eq!(rollups.len(), 1);
    assert_eq!(rollups[0].count, 1);
    assert!(!rollups[0].shift_left);

    let events_after_dup = store.events_since(0, Some(500)).unwrap();
    let recorded: Vec<_> =
        events_after_dup.iter().filter(|e| e.kind == EVENT_REVIEW_DEFECT_RECORDED).collect();
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[0].payload["defect_class"], json!("missing_test"));
    assert_eq!(recorded[0].payload["defect_tag"], json!("defect:missing_test"));
    assert_eq!(recorded[0].payload["duplicate"], json!(false));
    assert_eq!(recorded[1].payload["duplicate"], json!(true));
    assert_eq!(recorded[1].payload["window_count"], json!(1));
    assert!(!events_after_dup.iter().any(|e| e.kind == EVENT_REVIEW_SHIFT_LEFT));

    // 5. Retracting `t1`'s `changes` with a subsequent `approve` clears active change-request
    //    blocking while preserving historical defect telemetry for shift-left counting.
    clock.store(t0 + 3_000, Ordering::SeqCst);
    task_update(
        &store,
        &Caller::new("agent:w1"),
        TaskUpdateReq {
            task_id: t1.clone(),
            status: Some(TaskStatus::InReview),
            ..Default::default()
        },
    )
    .unwrap();
    let r1_app = task_review(
        &store,
        &Caller::new("agent:rev1"),
        TaskReviewReq {
            task_id: t1.clone(),
            verdict: ReviewVerdict::Approve,
            comment: Some("test added".into()),
            defect_class: None,
            store: None,
        },
    )
    .unwrap();
    assert_eq!(r1_app.retracted_verdict, Some(ReviewVerdict::Changes));
    assert_eq!(r1_app.outstanding_changes, 0);
    assert!(r1_app.node.has_tag("status:approved"));
    assert!(store
        .edge_list_kind(None, Some(&Handle::Node(t1.clone()).as_str()), Some(EDGE_KIND_REQUESTS_CHANGES))
        .unwrap()
        .is_empty());
    assert_eq!(review_defect_rollup(&store, DefectRollupQuery::default()).unwrap()[0].count, 1);

    // 6. Second distinct occurrence on `t2` (via tool JSON) crosses threshold (>= 2) and emits
    //    `review.shift_left` + updates queryable `swarm:defect_rollup:missing_test`.
    clock.store(t0 + 4_000, Ordering::SeqCst);
    let r2 = call_inproc_tool(
        &store,
        "agent:rev1",
        "task_review",
        json!({
            "task_id": t2,
            "verdict": "changes",
            "comment": "missing regression test",
            "defect_class": "missing_test",
        }),
    )
    .await
    .unwrap();
    assert_eq!(r2["defect_class"], json!("missing_test"));
    assert_eq!(r2["shift_left"]["count"], json!(2));
    assert_eq!(r2["shift_left"]["threshold"], json!(DEFAULT_SHIFT_LEFT_THRESHOLD));
    assert_eq!(r2["shift_left"]["shift_left"], json!(true));
    assert_eq!(r2["shift_left"]["task_ids"], json!([t1, t2]));

    // Re-submitting on `t2` at the same revision must NOT emit a second `review.shift_left`.
    clock.store(t0 + 5_000, Ordering::SeqCst);
    let r2_dup = task_review(
        &store,
        &Caller::new("agent:rev1"),
        TaskReviewReq {
            task_id: t2.clone(),
            verdict: ReviewVerdict::Changes,
            comment: Some("same revision follow-up".into()),
            defect_class: Some(DefectClass::MissingTest),
            store: None,
        },
    )
    .unwrap();
    assert!(r2_dup.shift_left.is_none());

    let rollup_id = defect_rollup_node_id(DefectClass::MissingTest);
    let rollup_node = store.node_get(&rollup_id).unwrap().expect("rollup node persisted");
    assert!(rollup_node.has_tag(TAG_DEFECT_ROLLUP));
    assert!(rollup_node.has_tag("state"));
    assert_eq!(rollup_node.body["count"], json!(2));
    assert_eq!(rollup_node.body["shift_left"], json!(true));

    let shift_events: Vec<_> = store
        .events_since(0, Some(1000))
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == EVENT_REVIEW_SHIFT_LEFT)
        .collect();
    assert_eq!(shift_events.len(), 1);
    assert_eq!(shift_events[0].target, format!("node:{rollup_id}"));
    assert_eq!(shift_events[0].payload["defect_class"], json!("missing_test"));
    assert_eq!(shift_events[0].payload["count"], json!(2));
    assert_eq!(shift_events[0].payload["trigger_task_id"], json!(t2));

    // 7. Re-reviewing `t2` after worker moves it back to `in_review` (new task revision) counts as
    //    a distinct 3rd occurrence.
    clock.store(t0 + 6_000, Ordering::SeqCst);
    task_update(
        &store,
        &Caller::new("agent:w1"),
        TaskUpdateReq {
            task_id: t2.clone(),
            status: Some(TaskStatus::InReview),
            ..Default::default()
        },
    )
    .unwrap();
    let r2_new_rev = task_review(
        &store,
        &Caller::new("agent:rev1"),
        TaskReviewReq {
            task_id: t2.clone(),
            verdict: ReviewVerdict::Changes,
            comment: Some("still missing negative test".into()),
            defect_class: Some(DefectClass::MissingTest),
            store: None,
        },
    )
    .unwrap();
    assert_eq!(r2_new_rev.shift_left.as_ref().map(|s| s.count), Some(3));

    // 8. Window expiry: advancing past `DEFAULT_SHIFT_LEFT_WINDOW_MS` drops stale occurrences so
    //    a fresh single occurrence on `t3` has count 1 and does not trigger `review.shift_left`.
    clock.store(t0 + 6_000 + DEFAULT_SHIFT_LEFT_WINDOW_MS + 1, Ordering::SeqCst);
    assert!(review_defect_rollup(&store, DefectRollupQuery::default()).unwrap().is_empty());
    let r3 = task_review(
        &store,
        &Caller::new("agent:rev2"),
        TaskReviewReq {
            task_id: t3.clone(),
            verdict: ReviewVerdict::Changes,
            comment: Some("fresh window defect".into()),
            defect_class: Some(DefectClass::MissingTest),
            store: None,
        },
    )
    .unwrap();
    assert!(r3.shift_left.is_none());
    let after_expiry = review_defect_rollup(&store, DefectRollupQuery::default()).unwrap();
    assert_eq!(after_expiry.len(), 1);
    assert_eq!(after_expiry[0].count, 1);
    assert_eq!(after_expiry[0].task_ids, vec![t3]);

    // 9. Query validation rejects negative window_ms and zero threshold.
    assert!(
        review_defect_rollup(
            &store,
            DefectRollupQuery { window_ms: Some(-1), ..Default::default() }
        )
        .is_err_and(|e| e.starts_with("Validation:"))
    );
    assert!(
        review_defect_rollup(
            &store,
            DefectRollupQuery { threshold: Some(0), ..Default::default() }
        )
        .is_err_and(|e| e.starts_with("Validation:"))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_review_defect_rollup_concurrent_cas_and_dedup() {
    use impromptu_tasks::{defect_rollup_node_id, DefectClass, EVENT_REVIEW_SHIFT_LEFT};

    let t0 = 1_700_000_000_000i64;
    let (store, clock) = clocked_swarm_store(t0);
    let ta = create_in_review_task(&store, "Concurrent A", "agent:rev1");
    let tb = create_in_review_task(&store, "Concurrent B", "agent:rev2");
    let tc = create_in_review_task(&store, "Single hygiene", "human:owner");
    let td = create_in_review_task(&store, "Agent after human hygiene", "agent:rev1");

    // 1. Concurrent reviews of the same `defect_class` on different tasks serialize cleanly on the
    //    CAS-guarded rollup node so the 2nd committer sees count == 2 and emits `review.shift_left`.
    let barrier = Arc::new(Barrier::new(2));
    let mut handles = Vec::new();
    for (tid, reviewer) in [(ta.clone(), "agent:rev1"), (tb.clone(), "agent:rev2")] {
        let st = store.clone();
        let b = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            b.wait();
            task_review(
                &st,
                &Caller::new(reviewer),
                TaskReviewReq {
                    task_id: tid,
                    verdict: ReviewVerdict::Changes,
                    comment: Some("boundary leak".into()),
                    defect_class: Some(DefectClass::Boundary),
                    store: None,
                },
            )
        }));
    }
    let outcomes: Vec<_> = handles.into_iter().map(|h| h.join().unwrap().unwrap()).collect();
    let triggered: Vec<usize> =
        outcomes.iter().filter_map(|o| o.shift_left.as_ref().map(|s| s.count)).collect();
    assert_eq!(triggered, vec![2]);
    assert_eq!(
        store
            .events_since(0, Some(500))
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == EVENT_REVIEW_SHIFT_LEFT
                && e.payload["defect_class"] == json!("boundary"))
            .count(),
        1
    );

    // 2. Human-created rollup node can be updated by a subsequent agent reviewer without owner
    //    takeover or privileged-tag-removal errors under `ProtectedWrites`.
    clock.store(t0 + 1_000, Ordering::SeqCst);
    store.seed_owner("human:owner").unwrap();
    task_review(
        &store,
        &Caller::new("human:owner"),
        TaskReviewReq {
            task_id: tc.clone(),
            verdict: ReviewVerdict::Changes,
            comment: Some("unused helper".into()),
            defect_class: Some(DefectClass::Hygiene),
            store: None,
        },
    )
    .unwrap();

    // 3. Second hygiene review by agent advances human-owned rollup node.
    clock.store(t0 + 2_000, Ordering::SeqCst);
    let h2 = task_review(
        &store,
        &Caller::new("agent:rev1"),
        TaskReviewReq {
            task_id: td,
            verdict: ReviewVerdict::Changes,
            comment: Some("duplicate helper".into()),
            defect_class: Some(DefectClass::Hygiene),
            store: None,
        },
    )
    .unwrap();
    assert_eq!(h2.shift_left.as_ref().map(|s| s.count), Some(2));
    assert_eq!(
        store.node_get(&defect_rollup_node_id(DefectClass::Hygiene)).unwrap().unwrap().owner,
        "human:owner"
    );

    // 4. Without `ReviewGate` installed (task.version unchanged), re-submitting `changes` from the
    //    same reviewer on the same task revision is also deduplicated.
    let raw_store = in_memory_store();
    configure_swarm_store(&raw_store);
    let tr = create_in_review_task(&raw_store, "No hook task", "agent:rev1");
    let first = task_review(
        &raw_store,
        &Caller::new("agent:rev1"),
        TaskReviewReq {
            task_id: tr.clone(),
            verdict: ReviewVerdict::Changes,
            comment: Some("first".into()),
            defect_class: Some(DefectClass::Safety),
            store: None,
        },
    )
    .unwrap();
    let second = task_review(
        &raw_store,
        &Caller::new("agent:rev1"),
        TaskReviewReq {
            task_id: tr,
            verdict: ReviewVerdict::Changes,
            comment: Some("retry".into()),
            defect_class: Some(DefectClass::Safety),
            store: None,
        },
    )
    .unwrap();
    assert_eq!(first.review.body["task_revision"], second.review.body["task_revision"]);
    assert!(second.shift_left.is_none());
}

#[test]
fn task_create_and_node_readiness_delegate_to_impromptu_tasks_with_shared_seq_and_subtask_blocking() {
    let store = in_memory_store();
    store.seed_owner("human:lead").unwrap();
    store.install_hook_plugin(&impromptu_tasks::TaskDag::default()).unwrap();
    store.install_hook_plugin(&impromptu_swarm::Swarm::default()).unwrap();

    let lead = Caller::new("human:lead");
    let worker = Caller::new("agent:w1");
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("human:lead".into()),
                tags: vec!["kind:human".into(), "role:owner".into()],
                body: json!({}),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some(impromptu_tasks::TASKS_MIGRATION_V1_NODE_ID.into()),
                tags: vec!["meta".into()],
                body: json!({"v": 1}),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some(impromptu_tasks::TASKS_DAG_EPOCH_NODE_ID.into()),
                tags: vec!["meta".into()],
                body: json!({"v": 1}),
                expected_version: None,
            },
        )
        .unwrap();

    // Alternating `impromptu_tasks::create_task_in_store` and `swarm::task_create` shares
    // `tasks:seq` monotonically with zero ID collisions.
    let t1 = impromptu_tasks::create_task_in_store(
        &store,
        &lead,
        impromptu_tasks::TaskCreateReq {
            title: "Direct tasks parent".into(),
            ..Default::default()
        }
    )
    .unwrap();
    assert_eq!(t1.node.id, "task-1");

    let t2 = task_create(
        &store,
        &worker,
        TaskCreateReq {
            title: "Swarm child".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(t2.task.id, "task-2");

    let t3 = impromptu_tasks::create_task_in_store(
        &store,
        &lead,
        impromptu_tasks::TaskCreateReq {
            title: "Blocker".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(t3.node.id, "task-3");

    // Parent `task-1` depends_on `task-3` -> `task-2` (`subtask_of` `task-1`) must be
    // reported unready by `swarm::node_readiness` via `impromptu_tasks::compute_task_readiness`.
    impromptu_tasks::link_task_in_store(
        &store,
        &lead,
        impromptu_tasks::TaskLinkReq {
            task_id: t2.task.id.clone(),
            parent_id: Some(t1.node.id.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    impromptu_tasks::link_task_in_store(
        &store,
        &lead,
        impromptu_tasks::TaskLinkReq {
            task_id: t1.node.id.clone(),
            add_depends_on: vec![t3.node.id.clone()],
            ..Default::default()
        },
    )
    .unwrap();

    let readiness = impromptu_swarm::node_readiness(&store, &t2.task.id).unwrap();
    assert!(!readiness.ready, "subtask of blocked parent must be unready: {readiness:?}");
    assert!(readiness.blocking.iter().any(|b| b.node_id == t3.node.id), "{readiness:?}");

    store
        .edge_put_kind(
            &Caller::new("rev1"),
            "agent:rev1",
            &Handle::Node(t3.node.id.clone()),
            "approves",
        )
        .unwrap();
    impromptu_tasks::update_task_in_store(
        &store,
        &lead,
        &impromptu_tasks::TasksConfig::default(),
        impromptu_tasks::TaskUpdateReq {
            task_id: t3.node.id.clone(),
            status: Some(impromptu_tasks::TaskStatus::Done),
            ..Default::default()
        },
    )
    .unwrap();
    let readiness_after = impromptu_swarm::node_readiness(&store, &t2.task.id).unwrap();
    assert!(readiness_after.ready, "subtask must become ready once parent blocker finishes: {readiness_after:?}");

    // 4. swarm::task_create(goal_id = "<existing live task>") atomically writes `subtask_of` +
    //    bumps `tasks:dag_epoch` + populates `parent_id` on `task.created` even with `goal_sync` off,
    //    while `goal_id = "new"` stays a no-op (zero wrapper creation).
    let ep_before = impromptu_tasks::read_dag_epoch_state(
        store.node_get(impromptu_tasks::TASKS_DAG_EPOCH_NODE_ID).unwrap().as_ref(),
    )
    .0;
    let before_seq = store.head_seq().unwrap();
    let child_via_goal_id = task_create(
        &store,
        &lead,
        TaskCreateReq {
            title: "Child attached via goal_id".into(),
            goal_id: Some(t1.node.id.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        !store
            .edge_list_kind(
                Some(&child_via_goal_id.task.id),
                Some(&Handle::Node(t1.node.id.clone()).as_str()),
                Some(impromptu_tasks::EDGE_KIND_SUBTASK_OF),
            )
            .unwrap()
            .is_empty()
    );
    let ep_after = impromptu_tasks::read_dag_epoch_state(
        store.node_get(impromptu_tasks::TASKS_DAG_EPOCH_NODE_ID).unwrap().as_ref(),
    )
    .0;
    assert!(ep_after > ep_before, "goal_id attachment must bump dag_epoch");
    let created_ev = store
        .events_since(before_seq, None)
        .unwrap()
        .into_iter()
        .find(|e| e.kind == impromptu_tasks::EVENT_TASK_CREATED && e.target == child_via_goal_id.task.id)
        .expect("task.created event emitted");
    assert_eq!(created_ev.payload["parent_id"], json!(t1.node.id));

    let standalone_new = task_create(
        &store,
        &lead,
        TaskCreateReq {
            title: "Standalone new".into(),
            goal_id: Some("new".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        store
            .edge_list_kind(
                Some(&standalone_new.task.id),
                None,
                Some(impromptu_tasks::EDGE_KIND_SUBTASK_OF),
            )
            .unwrap()
            .is_empty()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tasks_review_single_owner_parity_approved_event_waiting_defer_strict_schema_and_bare_caller()
{
    use impromptu_swarm::review_gate::{ReviewGate, EVENT_TASK_APPROVED};
    use impromptu_swarm::{
        set_waiting_on_typed, SetWaitingOnReq, WaitingGraphSchemas, EDGE_KIND_AWAITS,
        EVENT_WAIT_OPENED, EVENT_WAIT_RESOLVED,
    };
    use impromptu_tasks::{
        create_task_in_store, review_task_in_store, DefectClass, TaskEngine,
        EVENT_REVIEW_DEFECT_RECORDED, EVENT_REVIEW_SHIFT_LEFT, TASKS_PLUGIN_TOML,
    };

    // 1. Manifest parity: `packages/tasks/plugin.toml` declares every lifecycle event emitted by
    //    `review_task_in_store` in both `lifecycle_emits` and `[capabilities].emit_allow`.
    let manifest: Value = impromptu_core::pkg::runtime::parse_toml_str(TASKS_PLUGIN_TOML).unwrap();
    let lifecycle: Vec<&str> = manifest["lifecycle_emits"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let emit_allow: Vec<&str> = manifest["capabilities"]["emit_allow"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    for ev in [
        impromptu_tasks::EVENT_TASK_REVIEWED,
        EVENT_TASK_APPROVED,
        EVENT_REVIEW_DEFECT_RECORDED,
        EVENT_REVIEW_SHIFT_LEFT,
        "message",
    ] {
        assert!(lifecycle.contains(&ev), "missing {ev} in tasks lifecycle_emits");
        assert!(emit_allow.contains(&ev), "missing {ev} in tasks capabilities.emit_allow");
    }
    for swarm_owned in [EVENT_WAIT_OPENED, EVENT_WAIT_RESOLVED] {
        assert!(!lifecycle.contains(&swarm_owned), "tasks must not declare {swarm_owned}");
        assert!(!emit_allow.contains(&swarm_owned), "tasks must not emit {swarm_owned}");
    }

    // 2. `register_tasks_graph_schemas` registers task schemas idempotently and
    //    co-registers cleanly with `configure_swarm_store` (`SwarmSchemaProvider` +
    //    `WaitingGraphSchemas`) under strict `enforce_registered_schemas = true` (including
    //    `goal_upsert_via_tasks`, `commit_review_with_defect`, `task.approved`, `waiting:*` +
    //    `awaits` edges, live `thread_id` audit note, and bare caller principals).
    let store = in_memory_store();
    configure_swarm_store(&store);
    store.register_graph_schemas(impromptu_tasks::register_tasks_graph_schemas).unwrap();
    store.register_graph_schemas(impromptu_tasks::register_tasks_graph_schemas).unwrap();
    let _engine = TaskEngine::new(Arc::new(store.clone()));
    store.register_schema_provider(&impromptu_store::CoreSchemaProvider(WaitingGraphSchemas)).unwrap();
    store
        .install_hook_plugin(&impromptu_tasks::TaskDag::default())
        .unwrap();
    store
        .install_hook_plugin(&Swarm {
            review_gate: ReviewGate {
                default_required_approvals: 2,
                ..ReviewGate::default()
            },
            ..Swarm::default()
        })
        .unwrap();
    // Register a human actor so bare "alice" resolves to `human:alice`.
    store
        .node_put(
            &Caller::new("human:alice"),
            NodePutReq {
                id: Some("human:alice".into()),
                tags: vec!["actor".into(), "human".into()],
                body: json!({ "id": "alice" }),
                expected_version: None,
            },
        )
        .unwrap();
    store.set_enforce_registered_schemas(true).unwrap();

    // Explicit parent task (`task_create`) passes under strict co-registered Swarm + Tasks schemas
    // without minting any shadow `goal` node.
    let parent = create_task_in_store(
        &store,
        &Caller::new("agent:lead"),
        impromptu_tasks::TaskCreateReq {
            title: "Ship M3 single-owner tasks".into(),
            description: Some("Verify strict co-registered schemas".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(parent.task.title, "Ship M3 single-owner tasks");

    // Seed a live root thread message + an `in_review` task without explicit `required_approvals`.
    let root = store
        .node_put(
            &Caller::new("agent:lead"),
            NodePutReq {
                id: Some("thread-r2".into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({ "body": "Task root thread", "channel": "main" }),
                expected_version: None,
            },
        )
        .unwrap();
    let created = create_task_in_store(
        &store,
        &Caller::new("agent:worker1"),
        TaskCreateReq {
            title: "Strict review parity".into(),
            owner: Some("agent:worker1".into()),
            status: Some(TaskStatus::InReview),
            thread_id: Some(root.id.clone()),
            channel: Some("main".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let tid = created.task.id.clone();
    set_waiting_on_typed(
        &store,
        &Caller::new("agent:worker1"),
        SetWaitingOnReq {
            node_id: tid.clone(),
            add: vec!["agent:rev1".into(), "role:reviewer".into()],
            ..Default::default()
        },
    )
    .unwrap();

    // 3. `changes` + `defect_class` from bare caller `"rev1"` passes strict schema (`ApprovesEdge`
    //    / `RequestsChangesEdge` `from_actors` + `ReviewGraphNode` `task_revision`/`task_version`/
    //    `task_post_version`), clears `waiting:agent:rev1` + `waiting:role:reviewer`, opens
    //    `waiting:agent:worker1` + `awaits` edge, posts thread audit note, and bounces to
    //    `in_progress`.
    let bare_rev1 = Caller { principal: "rev1".into() };
    let bare_alice = Caller { principal: "alice".into() };
    let chg = review_task_in_store(
        &store,
        &bare_rev1,
        TaskReviewReq {
            task_id: tid.clone(),
            verdict: ReviewVerdict::Changes,
            comment: Some("fix edge case".into()),
            defect_class: Some(DefectClass::Correctness),
            store: None,
        },
    )
    .unwrap();
    assert_eq!(chg.edge.src, "agent:rev1");
    assert_eq!(chg.task.status, TaskStatus::InProgress);
    assert!(!chg.node.has_tag("waiting:agent:rev1"));
    assert!(!chg.node.has_tag("waiting:role:reviewer"));
    assert!(chg.node.has_tag("waiting:agent:worker1"));
    let awaits: Vec<String> = store
        .edge_list_kind(Some(&tid), None, Some(EDGE_KIND_AWAITS))
        .unwrap()
        .into_iter()
        .map(|e| e.dst)
        .collect();
    assert_eq!(awaits, vec!["agent:worker1".to_string()]);
    let aid = chg.audit_post_id.expect("live thread audit post id");
    let audit_node = store.node_get(&aid).unwrap().unwrap();
    assert!(audit_node.body["body"].as_str().unwrap().contains("[defect:correctness]"));
    assert_eq!(
        store
            .edge_list_kind(Some(&aid), None, Some("replies_to"))
            .unwrap()
            .len(),
        1
    );

    // Move back to `in_review` and arm reviewer waits for 2-reviewer quorum via `ReviewGate`.
    impromptu_tasks::update_task_in_store(
        &store,
        &Caller::new("agent:worker1"),
        &TasksConfig::default(),
        TaskUpdateReq {
            task_id: tid.clone(),
            status: Some(TaskStatus::InReview),
            ..Default::default()
        },
    )
    .unwrap();
    set_waiting_on_typed(
        &store,
        &Caller::new("agent:worker1"),
        SetWaitingOnReq {
            node_id: tid.clone(),
            remove: vec!["agent:worker1".into()],
            add: vec!["agent:rev1".into(), "human:alice".into(), "role:reviewer".into()],
            ..Default::default()
        },
    )
    .unwrap();

    // 4. 1st approve (bare `"rev1"`) retracts prior `requests_changes`, defers auto-approve to
    //    `ReviewGate` (`default_required_approvals = 2`) without veto, clears `waiting:agent:rev1`,
    //    and preserves `waiting:role:reviewer` + `waiting:human:alice`.
    let r1 = review_task_in_store(
        &store,
        &bare_rev1,
        TaskReviewReq {
            task_id: tid.clone(),
            verdict: ReviewVerdict::Approve,
            comment: Some("LGTM 1/2".into()),
            defect_class: None,
            store: None,
        },
    )
    .unwrap();
    assert_eq!(r1.retracted_verdict, Some(ReviewVerdict::Changes));
    assert_eq!(r1.approvals, 1);
    assert_eq!(r1.outstanding_changes, 0);
    assert!(!r1.quorum_met);
    assert_eq!(r1.task.status, TaskStatus::InReview);
    assert!(!r1.node.has_tag("waiting:agent:rev1"));
    assert!(r1.node.has_tag("waiting:role:reviewer"));
    assert!(r1.node.has_tag("waiting:human:alice"));
    assert!(
        store
            .events_since(0, Some(500))
            .unwrap()
            .iter()
            .all(|e| e.kind != EVENT_TASK_APPROVED || e.target != tid),
        "1/2 approval must not emit task.approved prematurely"
    );

    // 5. 2nd approve (bare `"alice"` -> `human:alice`) meets `2/2` quorum, transitions
    //    `in_review -> approved`, bumps `updated_at_ms`, clears `waiting:human:alice` +
    //    `waiting:role:reviewer` + all `awaits` edges, and emits `task.approved` + `wait.resolved`.
    let r2 = review_task_in_store(
        &store,
        &bare_alice,
        TaskReviewReq {
            task_id: tid.clone(),
            verdict: ReviewVerdict::Approve,
            comment: Some("LGTM 2/2".into()),
            defect_class: None,
            store: None,
        },
    )
    .unwrap();
    assert_eq!(r2.edge.src, "human:alice");
    assert_eq!(r2.approvals, 2);
    assert!(r2.quorum_met);
    assert_eq!(r2.task.status, TaskStatus::Approved);
    assert!(r2.node.body["updated_at_ms"].as_i64().is_some_and(|ts| ts > 0));
    assert!(!r2.node.has_tag("waiting:human:alice"));
    assert!(!r2.node.has_tag("waiting:role:reviewer"));
    assert!(store
        .edge_list_kind(Some(&tid), None, Some(EDGE_KIND_AWAITS))
        .unwrap()
        .is_empty());

    let evs = store.events_since(0, Some(500)).unwrap();
    let approved_evs: Vec<_> = evs
        .iter()
        .filter(|e| e.kind == EVENT_TASK_APPROVED && e.target == tid)
        .collect();
    assert_eq!(approved_evs.len(), 1, "expected exactly 1 task.approved event");
    assert_eq!(approved_evs[0].payload["task_id"], json!(tid));
    assert_eq!(approved_evs[0].payload["owner"], json!("agent:worker1"));
    assert_eq!(
        approved_evs[0].payload["approvers"],
        json!(["agent:rev1", "human:alice"])
    );
    assert!(evs.iter().any(|e| {
        e.kind == EVENT_WAIT_RESOLVED
            && e.target == tid
            && e.payload["wait_target"] == json!("role:reviewer")
            && e.payload["reason"] == json!("reviewed")
            && e.payload["wake_via_lifecycle"] == json!(true)
    }));
    assert!(evs.iter().any(|e| {
        e.kind == EVENT_WAIT_OPENED
            && e.target == tid
            && e.payload["wait_target"] == json!("agent:worker1")
            && e.payload["reason"] == json!("changes_requested")
            && e.payload["wake_via_lifecycle"] == json!(true)
    }));
}


#[test]
fn terminal_done_resolutions_enforce_review_gate_clear_stale_state_and_link_superseded_by() {
    use impromptu_store::CommitOp;
    use impromptu_swarm::{
        collect_waiting_tags, node_merge, set_waiting_on_typed, AttentionReason, NodeMergeReq,
        SetWaitingOnReq, WaitTarget, EDGE_KIND_AWAITS, EDGE_KIND_SUPERSEDED_BY,
        EVENT_WAIT_RESOLVED, RESOLUTION_ALREADY_SHIPPED, RESOLUTION_DUPLICATE,
        RESOLUTION_SUPERSEDED, TAG_CIRCUIT_OPEN, TAG_PARKED,
    };
    use impromptu_tasks::TaskResolution;

    let (store, _) = clocked_swarm_store(2_000_000);
    store.seed_owner("human:owner").unwrap();
    let human = Caller::new("human:owner");
    let lead = Caller::new("agent:lead");
    let pm = Caller::new("agent:pm-task-1");
    let reviewer = Caller::new("agent:rev1");
    let worker = Caller::new("agent:w1");
    let unreg = Caller::new("agent:stranger");

    for (id, role) in [
        ("agent:lead", "role:lead"),
        ("agent:pm-task-1", "role:pm"),
        ("agent:rev1", "role:reviewer"),
        ("agent:w1", "role:worker"),
    ] {
        actor_upsert(
            &store,
            &human,
            ActorUpsertReq {
                id: Some(id.into()),
                tags: vec![role.into()],
                ..Default::default()
            },
        )
        .unwrap();
    }

    let repl = task_create(
        &store,
        &lead,
        TaskCreateReq {
            id: Some("t-repl".into()),
            title: "Replacement".into(),
            ..Default::default()
        },
    )
    .unwrap()
    .task;

    // 1. Blocked + parked + circuit-open + waiting + abandoned pending_cl + outstanding
    //    requests_changes + required_approvals=1: worker & unregistered fail closed, missing
    //    resolution fails closed, status:approved fails closed, status:blocked fails closed,
    //    and role:lead closes directly to status:done without zeroing required_approvals.
    let t_sup = task_create(
        &store,
        &lead,
        TaskCreateReq {
            id: Some("t-sup".into()),
            title: "Superseded draft".into(),
            owner: Some("agent:w1".into()),
            required_approvals: Some(1),
            status: Some(TaskStatus::InReview),
            ..Default::default()
        },
    )
    .unwrap()
    .task;
    task_review(
        &store,
        &reviewer,
        TaskReviewReq {
            task_id: t_sup.id.clone(),
            verdict: ReviewVerdict::Changes,
            comment: Some("needs rebase".into()),
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    task_update(
        &store,
        &lead,
        TaskUpdateReq {
            task_id: t_sup.id.clone(),
            status: Some(TaskStatus::Blocked),
            pending_change: Some(json!("cl/5001")),
            parked_reason: Some("merge conflict".into()),
            ..Default::default()
        },
    )
    .unwrap();
    set_waiting_on_typed(
        &store,
        &lead,
        SetWaitingOnReq {
            node_id: t_sup.id.clone(),
            set: Some(vec!["human:owner".into(), "role:lead".into()]),
            attention_reason: Some(AttentionReason::Decision),
            ..Default::default()
        },
    )
    .unwrap();
    store
        .commit_as(
            &lead,
            &[],
            &[
                CommitOp::AddTags {
                    id: t_sup.id.clone(),
                    tags: vec![TAG_CIRCUIT_OPEN.into()],
                    actor: "agent:lead".into(),
                },
                CommitOp::PatchNode {
                    id: t_sup.id.clone(),
                    patch: json!({
                        "circuit_open": true,
                        "parked_stage": "submit",
                        "dispatched_workers": ["worker-t-sup", "agent:w1"],
                    }),
                    actor: "agent:lead".into(),
                },
            ],
        )
        .unwrap();

    for res in [
        TaskResolution::Superseded,
        TaskResolution::AlreadyShipped,
        TaskResolution::Duplicate,
    ] {
        assert!(
            task_update(
                &store,
                &worker,
                TaskUpdateReq {
                    task_id: t_sup.id.clone(),
                    status: Some(TaskStatus::Done),
                    resolution: Some(res),
                    ..Default::default()
                },
            )
            .is_err(),
            "worker must not self-close via {}",
            res.as_str()
        );
    }
    assert!(task_update(
        &store,
        &unreg,
        TaskUpdateReq {
            task_id: t_sup.id.clone(),
            status: Some(TaskStatus::Done),
            resolution: Some(TaskResolution::Superseded),
            ..Default::default()
        },
    )
    .is_err());
    // Same-batch role:lead self-grant cannot bypass ReviewGate / ProtectedWrites.
    assert!(store
        .commit_as(
            &unreg,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("agent:stranger".into()),
                    tags: vec!["actor".into(), "agent".into(), "role:lead".into()],
                    owner: "agent:stranger".into(),
                    body: json!({}),
                },
                CommitOp::RemoveTags {
                    id: t_sup.id.clone(),
                    tags: vec!["status:blocked".into()],
                    actor: "agent:stranger".into(),
                },
                CommitOp::AddTags {
                    id: t_sup.id.clone(),
                    tags: vec!["status:done".into()],
                    actor: "agent:stranger".into(),
                },
                CommitOp::PatchNode {
                    id: t_sup.id.clone(),
                    patch: json!({ "status": "done", "resolution": RESOLUTION_SUPERSEDED }),
                    actor: "agent:stranger".into(),
                },
            ],
        )
        .is_err());
    // Bare `superseded` tag without explicit resolution still fails closed (both via task_update
    // and via a raw commit carrying the `superseded` tag directly).
    assert!(task_update(
        &store,
        &lead,
        TaskUpdateReq {
            task_id: t_sup.id.clone(),
            status: Some(TaskStatus::Done),
            tags: Some(vec!["superseded".into()]),
            ..Default::default()
        },
    )
    .is_err());
    assert!(store
        .commit_as(
            &lead,
            &[],
            &[
                CommitOp::RemoveTags {
                    id: t_sup.id.clone(),
                    tags: vec!["status:blocked".into()],
                    actor: "agent:lead".into(),
                },
                CommitOp::AddTags {
                    id: t_sup.id.clone(),
                    tags: vec!["status:done".into(), "superseded".into()],
                    actor: "agent:lead".into(),
                },
                CommitOp::PatchNode {
                    id: t_sup.id.clone(),
                    patch: json!({ "status": "done" }),
                    actor: "agent:lead".into(),
                },
            ],
        )
        .is_err());
    // Terminal resolution never bypasses status:approved.
    assert!(task_update(
        &store,
        &lead,
        TaskUpdateReq {
            task_id: t_sup.id.clone(),
            status: Some(TaskStatus::Approved),
            resolution: Some(TaskResolution::Superseded),
            ..Default::default()
        },
    )
    .is_err());
    // Cannot park in status:blocked with a terminal resolution or superseded_by.
    assert!(task_update(
        &store,
        &lead,
        TaskUpdateReq {
            task_id: t_sup.id.clone(),
            status: Some(TaskStatus::Blocked),
            resolution: Some(TaskResolution::Superseded),
            ..Default::default()
        },
    )
    .is_err());
    assert!(task_update(
        &store,
        &lead,
        TaskUpdateReq {
            task_id: t_sup.id.clone(),
            status: Some(TaskStatus::Blocked),
            superseded_by: Some(repl.id.clone()),
            ..Default::default()
        },
    )
    .is_err());

    // Coordinator closes directly (status omitted -> done) preserving required_approvals=1,
    // including case-insensitive JSON deserialization of `resolution`.
    let close_req: TaskUpdateReq = serde_json::from_value(json!({
        "task_id": t_sup.id,
        "resolution": "SUPERSEDED",
        "superseded_by": format!("node:{}", repl.id),
    }))
    .unwrap();
    let closed = task_update(&store, &lead, close_req).unwrap().task;
    assert!(closed.has_tag("status:done") && closed.has_tag("superseded"));
    assert!(!closed.has_tag(TAG_PARKED) && !closed.has_tag(TAG_CIRCUIT_OPEN));
    assert!(collect_waiting_tags(&closed.tags).is_empty());
    assert!(!closed.tags.iter().any(|t| impromptu_swarm::is_attention_tag(t)));
    assert!(store
        .edge_list_kind(Some(&t_sup.id), None, Some(EDGE_KIND_AWAITS))
        .unwrap()
        .is_empty());
    assert_eq!(closed.body["resolution"], json!(RESOLUTION_SUPERSEDED));
    assert_eq!(closed.body["superseded_by"], json!(repl.id));
    assert_eq!(closed.body["required_approvals"], json!(1));
    assert_eq!(closed.body["pending_change"], json!("cl/5001"));
    assert!(closed.body.get("parked_reason").is_none());
    assert!(closed.body.get("parked_stage").is_none());
    assert!(closed.body.get("circuit_open").is_none());
    assert_eq!(
        store
            .edge_list_kind(Some(&t_sup.id), Some("node:t-repl"), Some(EDGE_KIND_SUPERSEDED_BY))
            .unwrap()
            .len(),
        1
    );
    assert!(store
        .events_since(0, None)
        .unwrap()
        .iter()
        .any(|e| e.kind == EVENT_WAIT_RESOLVED
            && (e.target == t_sup.id || e.payload["node_id"] == json!(t_sup.id))));

    // Stripping resolution while status:done without quorum fails closed for non-human.
    assert!(task_update(
        &store,
        &lead,
        TaskUpdateReq {
            task_id: t_sup.id.clone(),
            clear_resolution: Some(true),
            ..Default::default()
        },
    )
    .is_err());

    // 2. Worker step-1 `already_shipped` stays in_progress -> in_review -> reviewer approves -> done.
    let t_ship = task_create(
        &store,
        &lead,
        TaskCreateReq {
            id: Some("t-ship".into()),
            title: "Already shipped claim".into(),
            owner: Some("agent:w1".into()),
            required_approvals: Some(1),
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
    )
    .unwrap()
    .task;
    let step1 = task_update(
        &store,
        &worker,
        TaskUpdateReq {
            task_id: t_ship.id.clone(),
            resolution: Some(TaskResolution::AlreadyShipped),
            ..Default::default()
        },
    )
    .unwrap()
    .task;
    assert!(step1.has_tag("status:in_progress"));
    assert_eq!(step1.body["resolution"], json!(RESOLUTION_ALREADY_SHIPPED));
    assert!(task_update(
        &store,
        &worker,
        TaskUpdateReq {
            task_id: t_ship.id.clone(),
            status: Some(TaskStatus::Done),
            ..Default::default()
        },
    )
    .is_err());
    task_update(
        &store,
        &worker,
        TaskUpdateReq {
            task_id: t_ship.id.clone(),
            status: Some(TaskStatus::InReview),
            ..Default::default()
        },
    )
    .unwrap();
    task_review(
        &store,
        &reviewer,
        TaskReviewReq {
            task_id: t_ship.id.clone(),
            verdict: ReviewVerdict::Approve,
            comment: Some("verified at HEAD".into()),
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    let ship_done = task_update(
        &store,
        &lead,
        TaskUpdateReq {
            task_id: t_ship.id.clone(),
            status: Some(TaskStatus::Done),
            ..Default::default()
        },
    )
    .unwrap()
    .task;
    assert!(ship_done.has_tag("status:done"));

    // 3. Implementer with role:lead cannot self-close; role:pm can close duplicate/already_shipped;
    //    altering submitted_cl during terminal closeout fails closed.
    let t_lead_impl = task_create(
        &store,
        &lead,
        TaskCreateReq {
            id: Some("t-lead-impl".into()),
            title: "Lead-owned task".into(),
            owner: Some("agent:lead".into()),
            required_approvals: Some(1),
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
    )
    .unwrap()
    .task;
    assert!(task_update(
        &store,
        &lead,
        TaskUpdateReq {
            task_id: t_lead_impl.id.clone(),
            status: Some(TaskStatus::Done),
            resolution: Some(TaskResolution::Duplicate),
            ..Default::default()
        },
    )
    .is_err());
    assert!(store
        .commit_as(
            &pm,
            &[],
            &[
                CommitOp::RemoveTags {
                    id: t_lead_impl.id.clone(),
                    tags: vec!["status:in_progress".into()],
                    actor: "agent:pm-task-1".into(),
                },
                CommitOp::AddTags {
                    id: t_lead_impl.id.clone(),
                    tags: vec!["status:done".into()],
                    actor: "agent:pm-task-1".into(),
                },
                CommitOp::PatchNode {
                    id: t_lead_impl.id.clone(),
                    patch: json!({
                        "status": "done",
                        "resolution": RESOLUTION_DUPLICATE,
                        "submitted_cl": 99999,
                    }),
                    actor: "agent:pm-task-1".into(),
                },
            ],
        )
        .is_err());
    let pm_closed = task_update(
        &store,
        &pm,
        TaskUpdateReq {
            task_id: t_lead_impl.id.clone(),
            resolution: Some(TaskResolution::Duplicate),
            ..Default::default()
        },
    )
    .unwrap()
    .task;
    assert!(pm_closed.has_tag("status:done"));
    assert_eq!(pm_closed.body["resolution"], json!(RESOLUTION_DUPLICATE));

    // 4. Human-pinned `parked` tag does not wedge lead closeout; agent-sourced `circuit-open`
    //    clears immediately and human clears `parked`.
    let t_pinned = task_create(
        &store,
        &lead,
        TaskCreateReq {
            id: Some("t-pinned".into()),
            title: "Human-parked".into(),
            required_approvals: Some(1),
            status: Some(TaskStatus::Blocked),
            ..Default::default()
        },
    )
    .unwrap()
    .task;
    task_update(
        &store,
        &human,
        TaskUpdateReq {
            task_id: t_pinned.id.clone(),
            parked_reason: Some("owner hold".into()),
            ..Default::default()
        },
    )
    .unwrap();
    store
        .node_add_tags(&lead, &t_pinned.id, vec![TAG_CIRCUIT_OPEN.into()], None)
        .unwrap();
    let lead_closed = task_update(
        &store,
        &lead,
        TaskUpdateReq {
            task_id: t_pinned.id.clone(),
            status: Some(TaskStatus::Done),
            resolution: Some(TaskResolution::AlreadyShipped),
            ..Default::default()
        },
    )
    .unwrap()
    .task;
    assert!(lead_closed.has_tag("status:done"));
    assert!(lead_closed.has_tag(TAG_PARKED));
    assert!(!lead_closed.has_tag(TAG_CIRCUIT_OPEN));
    let human_closed = task_update(
        &store,
        &human,
        TaskUpdateReq {
            task_id: t_pinned.id.clone(),
            resolution: Some(TaskResolution::AlreadyShipped),
            ..Default::default()
        },
    )
    .unwrap()
    .task;
    assert!(!human_closed.has_tag(TAG_PARKED));
    assert!(human_closed.body.get("parked_reason").is_none());

    // 5. `node_merge` on a task source closes it as status:done + resolution=superseded without
    //    leaking status:*/parked/circuit-open onto dst, and blocks worker self-close.
    let wait_tag = WaitTarget::parse("role:lead").unwrap().to_tag();
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("t-merge-src".into()),
                tags: vec![
                    TAG_TASK.into(),
                    "status:blocked".into(),
                    TAG_PARKED.into(),
                    TAG_CIRCUIT_OPEN.into(),
                    "ui".into(),
                    wait_tag,
                    impromptu_swarm::AttentionReason::Stalled.to_tag(),
                ],
                body: json!({
                    "title": "Dup task",
                    "status": "blocked",
                    "owner": "agent:w1",
                    "required_approvals": 1,
                    "parked_reason": "dup",
                    "circuit_open": true,
                }),
                expected_version: None,
            },
        )
        .unwrap();
    assert!(node_merge(
        &store,
        &worker,
        NodeMergeReq {
            source_node_id: "t-merge-src".into(),
            target_node_id: repl.id.clone(),
            ..Default::default()
        },
    )
    .is_err());
    node_merge(
        &store,
        &lead,
        NodeMergeReq {
            source_node_id: "t-merge-src".into(),
            target_node_id: repl.id.clone(),
            ..Default::default()
        },
    )
    .unwrap();
    let merged_src = store.node_get("t-merge-src").unwrap().unwrap();
    assert!(merged_src.has_tag(TAG_TASK));
    assert!(merged_src.has_tag("status:done"));
    assert!(merged_src.has_tag("superseded"));
    assert!(!merged_src.has_tag(TAG_PARKED) && !merged_src.has_tag(TAG_CIRCUIT_OPEN));
    assert!(collect_waiting_tags(&merged_src.tags).is_empty());
    assert!(!merged_src.tags.iter().any(|t| impromptu_swarm::is_attention_tag(t)));
    assert_eq!(merged_src.body["status"], json!("done"));
    assert_eq!(merged_src.body["resolution"], json!(RESOLUTION_SUPERSEDED));
    assert_eq!(merged_src.body["superseded_by"], json!(repl.id));
    let merged_dst = store.node_get(&repl.id).unwrap().unwrap();
    assert!(merged_dst.has_tag("status:todo") && !merged_dst.has_tag("status:blocked"));
    assert!(!merged_dst.has_tag(TAG_PARKED) && !merged_dst.has_tag(TAG_CIRCUIT_OPEN));
    assert!(!merged_dst.tags.iter().any(|t| impromptu_swarm::is_attention_tag(t)));
    assert!(merged_dst.has_tag("ui"));
}

fn make_strict_promote_store() -> Store {
    use impromptu_store::{FieldType, NodeKind, NodeSchema};
    let store = Store::from_backend(Arc::new(MemoryBackend::new()));
    configure_swarm_store(&store);
    store.register_graph_schemas(impromptu_tasks::register_tasks_graph_schemas).unwrap();
    store
        .register_graph_schemas(|reg| {
            for kind in ["artifact", "artifact_version", "blob_ref"] {
                let schema = NodeSchema::new(NodeKind::new(kind)?);
                if reg.node_schema(kind).is_none_or(|cur| cur != &schema) {
                    reg.register_node(schema)?;
                }
            }
            Ok(())
        })
        .unwrap();
    store.register_graph_schemas(impromptu_services::register_services_graph_schemas).unwrap();
    // Mirror packages/views view_class schema strictly (with deny_unknown_fields and promoted_from)
    // without adding a new Cargo.toml dev-dependency on impromptu_views.
    let vc_schema = NodeSchema::new(NodeKind::parse("view_class").unwrap())
        .with_required_fields([
            "id", "slug", "title", "description", "icon", "origin", "paradigm", "class_version",
            "lkg_version", "spec", "spec_sha256", "params_schema", "capabilities",
            "granted_manifest", "data_ownership", "supported_surfaces", "default_size_slot",
            "ring", "trust", "tainted", "lifecycle",
        ])
        .with_field_type("id", FieldType::NonEmptyString)
        .with_field_type("slug", FieldType::NonEmptyString)
        .with_field_type("title", FieldType::NonEmptyString)
        .with_field_type("description", FieldType::NonEmptyString)
        .with_field_type("icon", FieldType::NonEmptyString)
        .with_field_type("origin", FieldType::NonEmptyString)
        .with_field_type("plugin", FieldType::NonEmptyString)
        .with_field_type("paradigm", FieldType::NonEmptyString)
        .with_field_type("class_version", FieldType::Integer)
        .with_field_type("lkg_version", FieldType::Integer)
        .with_field_type("prev_version", FieldType::Integer)
        .with_field_type("staged_version", FieldType::Integer)
        .with_field_type("spec", FieldType::Object)
        .with_field_type("spec_sha256", FieldType::NonEmptyString)
        .with_field_type("disk_mirror_path", FieldType::NonEmptyString)
        .with_field_type("params_schema", FieldType::Object)
        .with_field_type("param_migrations", FieldType::Array)
        .with_field_type("capabilities", FieldType::Object)
        .with_field_type("granted_manifest", FieldType::Object)
        .with_field_type("data_ownership", FieldType::Object)
        .with_field_type("federated_store_badge", FieldType::Boolean)
        .with_field_type("page", FieldType::Object)
        .with_field_type("supported_surfaces", FieldType::Array)
        .with_field_type("default_size_slot", FieldType::NonEmptyString)
        .with_field_type("ring", FieldType::NonEmptyString)
        .with_field_type("trust", FieldType::NonEmptyString)
        .with_field_type("tainted", FieldType::Boolean)
        .with_field_type("lifecycle", FieldType::NonEmptyString)
        .with_field_type("trash_expires_ms", FieldType::Integer)
        .with_field_type("deletion_journal_id", FieldType::NonEmptyString)
        .with_field_type("promoted_from", FieldType::NonEmptyString)
        .with_deny_unknown_fields(true)
        .with_allowed_status_tags([
            "status:active", "status:deprecated", "status:trashed", "status:deleted",
        ])
        .with_require_status_tag(true);
    store.register_graph_schemas(|reg| reg.register_node(vc_schema)).unwrap();
    store.set_enforce_registered_schemas(true).unwrap();
    store.set_require_non_empty_edge_kinds(true).unwrap();
    store
}

fn make_promote_ctx(
    router: &StoreRouter,
    principal: &str,
    stores_map: Value,
    turn_store: Option<Value>,
    authz: Option<impromptu_store::ReadAuthorizerHandle>,
) -> Arc<Context> {
    use impromptu_core::tool::ContextToolExt;
    let mut ctx = Context::new();
    ctx.set_trusted("principal", json!(principal));
    ctx.set_trusted("stores", stores_map);
    if let Some(ts) = turn_store {
        ctx.set_trusted("turn_store", ts);
    }
    if let Some(a) = authz {
        ctx.extensions.insert(a);
    }
    register_swarm_domain_tools(&mut ctx, router);
    Arc::new(ctx)
}

async fn invoke_promote_tool(
    ctx: &Arc<Context>,
    name: &str,
    args: Value,
) -> Result<(String, Value), String> {
    let func = ctx
        .funcs
        .iter()
        .find(|f| f.is_tool() && f.name == name)
        .cloned()
        .unwrap_or_else(|| panic!("missing in-proc tool {name}"));
    let inp = Input::new(name, Event::new("tool.call", args), 1).with_ctx(Arc::clone(ctx));
    let out = func.invoke(inp, None).await?;
    let text = out.as_text().map(str::to_string).unwrap_or_else(|| out.value.to_string());
    let val: Value = serde_json::from_str(&text).unwrap();
    Ok((text, val))
}

fn three_store_promote_fixture() -> (Store, Store, Store, StoreRouter, Value, Value) {
    use impromptu_store::StoreSlot;
    let personal = make_strict_promote_store();
    personal.seed_owner("human:alice").unwrap();
    let team_a = make_strict_promote_store();
    team_a.seed_owner("human:alice").unwrap();
    let team_b = make_strict_promote_store();
    team_b.seed_owner("human:alice").unwrap();
    let p_uid = personal.sync_meta().unwrap().store_uid;
    let a_uid = team_a.sync_meta().unwrap().store_uid;
    let b_uid = team_b.sync_meta().unwrap().store_uid;
    let router = StoreRouter::from_stores(vec![
        StoreSlot {
            alias: "personal".into(),
            store: personal.clone(),
            default_caller: Caller::new("agent:alice-personal"),
            primary: true,
        },
        StoreSlot {
            alias: "team-a".into(),
            store: team_a.clone(),
            default_caller: Caller::new("agent:alice--lead"),
            primary: false,
        },
        StoreSlot {
            alias: "team-b".into(),
            store: team_b.clone(),
            default_caller: Caller::new("agent:alice--lead"),
            primary: false,
        },
    ])
    .unwrap();
    let stores_map = json!({
        "personal": { "principal": "agent:alice-personal", "primary": true, "mode": "rw", "profile": "personal", "remote": false, "store_uid": p_uid },
        "team-a": { "principal": "agent:alice--lead", "primary": false, "mode": "rw", "profile": "shared", "remote": true, "store_uid": a_uid },
        "team-b": { "principal": "agent:alice--lead", "primary": false, "mode": "rw", "profile": "shared", "remote": true, "store_uid": b_uid },
    });
    let personal_ts = json!({
        "origin_alias": "personal",
        "origin_uid": p_uid,
        "origin_profile": "personal",
        "origin_remote": false,
        "allowed_read": ["personal", "team-a", "team-b"],
        "allowed_write": ["personal"],
        "initiating_principal": "human:alice",
        "provenance": "directive",
    });
    (personal, team_a, team_b, router, stores_map, personal_ts)
}

#[tokio::test]
async fn m1_4a_store_promote_doors_confirmation_provenance_and_shared_turn_gates() {
    use impromptu_services::{
        upsert_store_member, PrincipalRole, StoreMember, StoreMemberRole, StoreMemberStatus,
        StoreRoster, TrustedContext,
    };
    use impromptu_swarm::swarm_domain_tool_door;
    use impromptu_core::tool::DoorClass;
    use std::collections::BTreeMap;

    assert_eq!(swarm_domain_tool_door("store_promote"), Some(DoorClass::OneWay));
    assert_eq!(swarm_domain_tool_door("store_save_to_personal"), Some(DoorClass::TwoWay));

    let (personal, team_a, team_b, router, stores_map, personal_ts) = three_store_promote_fixture();
    let p_uid = personal.sync_meta().unwrap().store_uid;
    let a_uid = team_a.sync_meta().unwrap().store_uid;
    let alice = Caller::new("human:alice");
    personal
        .node_put(
            &alice,
            NodePutReq {
                id: Some("draft-1".into()),
                tags: vec!["note".into(), "draft".into(), "channel:main".into()],
                body: json!({ "title": "Proposal", "message": "Initial draft v1" }),
                expected_version: None,
            },
        )
        .unwrap();
    team_a
        .node_put(
            &alice,
            NodePutReq {
                id: Some("team-note-1".into()),
                tags: vec!["note".into(), "draft".into(), "channel:main".into()],
                body: json!({ "message": "Team note" }),
                expected_version: None,
            },
        )
        .unwrap();

    let ctx = make_promote_ctx(&router, "agent:alice-personal", stores_map.clone(), Some(personal_ts.clone()), None);
    let prom_fn = ctx.funcs.iter().find(|f| f.name == "store_promote").unwrap();
    let save_fn = ctx.funcs.iter().find(|f| f.name == "store_save_to_personal").unwrap();
    assert_eq!(prom_fn.door(), DoorClass::OneWay);
    assert_eq!(save_fn.door(), DoorClass::TwoWay);
    assert!(
        prom_fn.meta.to_string().contains("require_one_way_confirmation"),
        "store_promote description should guide cross-store-tainted OneWay confirmation: {}",
        prom_fn.meta
    );

    let p_before = personal.head_seq().unwrap();
    let a_before = team_a.head_seq().unwrap();
    let b_before = team_b.head_seq().unwrap();

    // Unconfirmed personal -> team, missing digest, wrong digest, and conflicting flags fail closed.
    let unconf = invoke_promote_tool(
        &ctx,
        "store_promote",
        json!({ "from_store": "personal", "to_store": "team-a", "node_id": "draft-1" }),
    )
    .await
    .expect_err("unconfirmed personal -> team must fail");
    assert!(unconf.contains("confirmation required"), "{unconf}");
    assert!(unconf.contains("require_one_way_confirmation"), "{unconf}");

    assert!(invoke_promote_tool(
        &ctx,
        "store_promote",
        json!({ "from_store": "personal", "to_store": "team-a", "node_id": "draft-1", "confirm": true }),
    )
    .await
    .is_err());
    assert!(invoke_promote_tool(
        &ctx,
        "store_promote",
        json!({
            "from_store": "personal", "to_store": "team-a", "node_id": "draft-1",
            "confirm": true, "preview_digest": "0".repeat(64)
        }),
    )
    .await
    .is_err());
    assert!(invoke_promote_tool(
        &ctx,
        "store_promote",
        json!({
            "from_store": "personal", "to_store": "team-a", "node_id": "draft-1",
            "preview_only": true, "confirm": true
        }),
    )
    .await
    .is_err());
    // Bare `store` argument is rejected (deny_unknown_fields).
    assert!(invoke_promote_tool(
        &ctx,
        "store_promote",
        json!({ "store": "team-a", "from_store": "personal", "to_store": "team-a", "node_id": "draft-1", "preview_only": true }),
    )
    .await
    .is_err());
    // TwoWay store_save_to_personal can NEVER promote personal -> team or team-a -> team-b.
    assert!(invoke_promote_tool(
        &ctx,
        "store_save_to_personal",
        json!({ "from_store": "personal", "to_store": "team-a", "node_id": "draft-1" }),
    )
    .await
    .is_err());
    assert!(invoke_promote_tool(
        &ctx,
        "store_promote",
        json!({ "from_store": "team-a", "to_store": "team-b", "node_id": "team-note-1", "preview_only": true }),
    )
    .await
    .is_err());
    assert!(invoke_promote_tool(
        &ctx,
        "store_promote",
        json!({ "from_store": "personal", "to_store": "personal", "node_id": "draft-1", "preview_only": true }),
    )
    .await
    .is_err());

    // Preview v1, then verify stale expected_version and stale preview_digest after v2 edit.
    let (_, prev1) = invoke_promote_tool(
        &ctx,
        "store_promote",
        json!({ "from_store": "personal", "to_store": "team-a", "node_id": "draft-1", "preview_only": true }),
    )
    .await
    .expect("preview v1");
    let digest1 = prev1["preview"]["preview_digest"].as_str().unwrap().to_string();
    assert_eq!(prev1["preview"]["dst_store"], json!("team-a"));
    assert_eq!(prev1["preview"]["dst_store_uid"], json!(a_uid));
    assert_eq!(prev1["preview"]["channel"], json!("main"));
    assert_eq!(prev1["preview"]["visibility"], json!("board"));
    assert_eq!(team_a.head_seq().unwrap(), a_before);

    // Non-Directive provenance, agent initiating_principal, and narrowed allowed_read fail closed.
    for (prov, init) in [
        ("request", "human:alice"),
        ("untrusted_data", "human:alice"),
        ("bogus", "human:alice"),
        ("directive", "agent:bob"),
    ] {
        let mut bad_ts = personal_ts.clone();
        bad_ts["provenance"] = json!(prov);
        bad_ts["initiating_principal"] = json!(init);
        let bad_ctx = make_promote_ctx(&router, "agent:alice-personal", stores_map.clone(), Some(bad_ts), None);
        assert!(
            invoke_promote_tool(
                &bad_ctx,
                "store_promote",
                json!({
                    "from_store": "personal", "to_store": "team-a", "node_id": "draft-1",
                    "confirm": true, "preview_digest": digest1
                }),
            )
            .await
            .is_err(),
            "must reject prov={prov} init={init}"
        );
    }
    let mut narrow_ts = personal_ts.clone();
    narrow_ts["allowed_read"] = json!(["personal"]);
    let narrow_ctx =
        make_promote_ctx(&router, "agent:alice-personal", stores_map.clone(), Some(narrow_ts), None);
    assert!(invoke_promote_tool(
        &narrow_ctx,
        "store_promote",
        json!({
            "from_store": "personal", "to_store": "team-a", "node_id": "draft-1",
            "confirm": true, "preview_digest": digest1
        }),
    )
    .await
    .is_err());

    // Shared-turn calls (personal -> team, team-a -> personal, team-a -> team-b) all fail closed,
    // even if provenance is forged as directive or shared_execution is true.
    let mut shared_stores = stores_map.clone();
    shared_stores["team-a"]["shared_execution"] = json!(true);
    let shared_ts = json!({
        "origin_alias": "team-a",
        "origin_uid": a_uid,
        "origin_profile": "shared",
        "origin_remote": true,
        "allowed_read": ["personal", "team-a", "team-b"],
        "allowed_write": ["personal", "team-a", "team-b"],
        "initiating_principal": "human:alice",
        "provenance": "directive",
    });
    let shared_ctx = make_promote_ctx(&router, "agent:alice--lead", shared_stores, Some(shared_ts), None);
    for (tool, from, to, nid) in [
        ("store_promote", "personal", "team-a", "draft-1"),
        ("store_promote", "team-a", "personal", "team-note-1"),
        ("store_save_to_personal", "team-a", "personal", "team-note-1"),
        ("store_promote", "team-a", "team-b", "team-note-1"),
        ("store_save_to_personal", "team-a", "team-b", "team-note-1"),
    ] {
        assert!(
            invoke_promote_tool(
                &shared_ctx,
                tool,
                json!({ "from_store": from, "to_store": to, "node_id": nid }),
            )
            .await
            .is_err(),
            "shared turn must deny {tool} {from} -> {to}"
        );
    }
    assert_eq!(personal.head_seq().unwrap(), p_before);
    assert_eq!(team_a.head_seq().unwrap(), a_before);
    assert_eq!(team_b.head_seq().unwrap(), b_before);

    // Mutate draft-1 to v2 -> stale expected_version=1 and stale digest1 both fail closed.
    personal
        .node_put(
            &alice,
            NodePutReq {
                id: Some("draft-1".into()),
                tags: vec!["note".into(), "draft".into(), "channel:main".into()],
                body: json!({ "title": "Proposal", "message": "Edited draft v2" }),
                expected_version: Some(1),
            },
        )
        .unwrap();
    assert!(invoke_promote_tool(
        &ctx,
        "store_promote",
        json!({
            "from_store": "personal", "to_store": "team-a", "node_id": "draft-1",
            "expected_version": 1, "confirm": true, "preview_digest": digest1
        }),
    )
    .await
    .is_err());
    assert!(invoke_promote_tool(
        &ctx,
        "store_promote",
        json!({
            "from_store": "personal", "to_store": "team-a", "node_id": "draft-1",
            "expected_version": 2, "confirm": true, "preview_digest": digest1
        }),
    )
    .await
    .is_err());
    assert_eq!(team_a.head_seq().unwrap(), a_before);

    // Non-owner human:bob on a store_members-populated personal store fails closed, while owner
    // human:alice succeeds with fresh v2 digest (and SingleUser loopback remote=true also works).
    let (_, prev2) = invoke_promote_tool(
        &ctx,
        "store_promote",
        json!({ "from_store": "personal", "to_store": "team-a", "node_id": "draft-1", "preview_only": true }),
    )
    .await
    .unwrap();
    let digest2 = prev2["preview"]["preview_digest"].as_str().unwrap().to_string();
    let tenancy = StoreRoster::new(
        ["human:alice"],
        BTreeMap::from([("human:bob".into(), PrincipalRole::Member)]),
    );
    let alice_tctx = TrustedContext::for_turn("human:alice", "human:alice", None, false, tenancy);
    let now = personal.now_ms();
    upsert_store_member(&personal, &alice_tctx, StoreMember::new("human:alice", StoreMemberRole::Owner, StoreMemberStatus::Active, now), None, now).unwrap();
    upsert_store_member(&personal, &alice_tctx, StoreMember::new("human:bob", StoreMemberRole::Member, StoreMemberStatus::Active, now), None, now).unwrap();

    let mut bob_ts = personal_ts.clone();
    bob_ts["initiating_principal"] = json!("human:bob");
    let bob_ctx = make_promote_ctx(&router, "agent:alice-personal", stores_map.clone(), Some(bob_ts), None);
    let bob_err = invoke_promote_tool(
        &bob_ctx,
        "store_promote",
        json!({
            "from_store": "personal", "to_store": "team-a", "node_id": "draft-1",
            "expected_version": 2, "confirm": true, "preview_digest": digest2
        }),
    )
    .await
    .expect_err("non-owner human:bob must fail closed");
    assert!(bob_err.contains("owner"), "{bob_err}");
    assert_eq!(team_a.head_seq().unwrap(), a_before);

    // Revoked-node store_members Owner and non-declarative policy:* source nodes also fail closed.
    upsert_store_member(&personal, &alice_tctx, StoreMember::new("human:carol", StoreMemberRole::Owner, StoreMemberStatus::Active, now), None, now).unwrap();
    personal.node_put(&alice, NodePutReq {
        id: Some("human:carol".into()),
        tags: vec!["human".into(), "actor".into(), "status:suspended".into()],
        body: json!({}),
        expected_version: None,
    }).unwrap();
    let mut carol_ts = personal_ts.clone();
    carol_ts["initiating_principal"] = json!("human:carol");
    let carol_ctx = make_promote_ctx(&router, "agent:alice-personal", stores_map.clone(), Some(carol_ts), None);
    assert!(
        invoke_promote_tool(
            &carol_ctx,
            "store_promote",
            json!({
                "from_store": "personal", "to_store": "team-a", "node_id": "draft-1",
                "expected_version": 2, "confirm": true, "preview_digest": digest2
            }),
        )
        .await
        .expect_err("revoked-node owner human:carol must fail closed")
        .contains("owner")
    );
    personal
        .backend()
        .commit(
            &[],
            &[impromptu_store::CommitOp::PutNode {
                id: Some("policy:app.setting".into()),
                tags: vec!["note".into(), "draft".into()],
                owner: "human:alice".into(),
                body: json!({ "message": "policy setting" }),
            }],
        )
        .unwrap();
    assert!(
        invoke_promote_tool(
            &ctx,
            "store_promote",
            json!({ "from_store": "personal", "to_store": "team-a", "node_id": "policy:app.setting", "preview_only": true }),
        )
        .await
        .expect_err("policy:* node must not be promotable")
        .contains("protected node")
    );
    assert_eq!(team_a.head_seq().unwrap(), a_before);

    // Owner human:alice with origin_remote=true + profile=personal (e.g. personal PG primary) succeeds.
    let mut pg_stores = stores_map;
    pg_stores["personal"]["remote"] = json!(true);
    let mut pg_ts = personal_ts;
    pg_ts["origin_remote"] = json!(true);
    let pg_ctx = make_promote_ctx(&router, "agent:alice-personal", pg_stores, Some(pg_ts), None);
    let (_, ok) = invoke_promote_tool(
        &pg_ctx,
        "store_promote",
        json!({
            "from_store": "personal", "to_store": "team-a", "node_id": "draft-1",
            "expected_version": 2, "confirm": true, "preview_digest": digest2,
            "client_op_id": "wf-draft-v2"
        }),
    )
    .await
    .expect("owner v2 promote succeeds");
    assert_eq!(ok["committed"], json!(true));
    let dst_id = ok["dst_node_id"].as_str().unwrap();
    let dst_node = team_a.node_get(dst_id).unwrap().unwrap();
    assert!(dst_node.has_tag("note") && dst_node.has_tag("draft"));
    assert_eq!(dst_node.body["promoted_from"], json!(format!("imp-store://{p_uid}/node/draft-1@v2")));
    assert_eq!(team_a.edge_list(None, None).unwrap().len(), 0, "zero cross-store edges");
}

#[tokio::test]
async fn m1_4a_store_promote_artifacts_redaction_blobs_view_class_and_strict_schema() {
    use impromptu_store::sha256_hex_json;

    let (personal, team_a, _team_b, router, stores_map, personal_ts) = three_store_promote_fixture();
    let p_uid = personal.sync_meta().unwrap().store_uid;
    let a_uid = team_a.sync_meta().unwrap().store_uid;
    let alice = Caller::new("human:alice");
    let ctx = make_promote_ctx(&router, "agent:alice-personal", stores_map, Some(personal_ts), None);

    // 1. Secret scrubbing: fail-closed on raw secret (body, nested JSON, blob); redact=true requires
    //    re-confirming the redacted digest and never publishes raw secret bytes.
    let secret_tok = concat!("sk-proj-", "abcdefghijklmnopqrstuvwxyz0123456789");
    let secret_uri = "postgres://svc:pa@ss@w0rd@db.example/prod";
    personal
        .node_put(
            &alice,
            NodePutReq {
                id: Some("msg-root-priv".into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({ "body": "PRIVATE_ANCESTOR_CANARY" }),
                expected_version: None,
            },
        )
        .unwrap();
    let blob_ok = "1".repeat(64);
    let blob_sec = "2".repeat(64);
    let blob_unref = "3".repeat(64);
    personal.file_write(&format!("blobs/{blob_ok}"), b"public-diagram", true).unwrap();
    personal
        .node_put(
            &alice,
            NodePutReq {
                id: Some(format!("blob:{blob_ok}")),
                tags: vec!["blob_ref".into()],
                body: json!({
                    "id": blob_ok,
                    "path": format!("blobs/{blob_ok}"),
                    "mime_type": "text/plain",
                    "filename": "diagram.txt",
                    "size_bytes": 14,
                    "created_ms": 1234
                }),
                expected_version: None,
            },
        )
        .unwrap();
    personal
        .file_write(&format!("blobs/{blob_sec}"), format!("api_key={secret_tok}").as_bytes(), true)
        .unwrap();
    personal.file_write(&format!("blobs/{blob_unref}"), b"UNREF_BLOB_CANARY", true).unwrap();
    personal
        .node_put(
            &alice,
            NodePutReq {
                id: Some("msg-child".into()),
                tags: vec!["message".into(), "channel:main".into(), "role:owner".into(), "policy:x".into(), "rust".into()],
                body: json!({
                    "body": format!("Use {secret_uri} and api_key={secret_tok}"),
                    "thread_id": "msg-root-priv",
                    "node_id": "msg-root-priv",
                    "transcript": "PRIVATE_TRANSCRIPT_CANARY",
                    "memory": "PRIVATE_MEMORY_CANARY",
                    "attachments": [
                        { "blobId": blob_ok, "name": "diagram.txt", "mime": "text/plain", "size": 14 },
                        { "blobId": blob_sec, "name": "leak.txt", "mime": "text/plain" }
                    ]
                }),
                expected_version: None,
            },
        )
        .unwrap();
    personal
        .edge_put_kind(&alice, "msg-child", &Handle::Node("msg-root-priv".into()), "replies_to")
        .unwrap();
    personal
        .edge_put_kind(&alice, "msg-child", &Handle::Node("msg-root-priv".into()), "derived_from")
        .unwrap();

    let a_before = team_a.head_seq().unwrap();
    let sec_err = invoke_promote_tool(
        &ctx,
        "store_promote",
        json!({ "from_store": "personal", "to_store": "team-a", "node_id": "msg-child", "preview_only": true }),
    )
    .await
    .expect_err("secret-bearing body must fail closed without redact=true");
    assert!(!sec_err.contains(secret_tok) && !sec_err.contains("pa@ss@w0rd") && !sec_err.contains("w0rd"), "{sec_err}");
    assert!(sec_err.contains("redact"), "{sec_err}");

    // Secret-bearing blob and unreferenced/traversal blobs fail closed even with redact=true.
    let blob_sec_err = invoke_promote_tool(
        &ctx,
        "store_promote",
        json!({
            "from_store": "personal", "to_store": "team-a", "node_id": "msg-child",
            "include_blobs": [blob_sec], "redact": true, "preview_only": true
        }),
    )
    .await
    .expect_err("secret-bearing blob must fail closed");
    assert!(!blob_sec_err.contains(secret_tok), "{blob_sec_err}");
    for bad_blob in [blob_unref.as_str(), "../escape.bin"] {
        assert!(invoke_promote_tool(
            &ctx,
            "store_promote",
            json!({
                "from_store": "personal", "to_store": "team-a", "node_id": "msg-child",
                "include_blobs": [bad_blob], "redact": true, "preview_only": true
            }),
        )
        .await
        .is_err());
    }
    assert_eq!(team_a.head_seq().unwrap(), a_before);

    // redact=true preview -> confirm publishes redacted message_summary + selected blob_ok only.
    let (_, red_prev) = invoke_promote_tool(
        &ctx,
        "store_promote",
        json!({
            "from_store": "personal", "to_store": "team-a", "node_id": "msg-child",
            "include_blobs": [blob_ok], "redact": true, "preview_only": true
        }),
    )
    .await
    .expect("redacted preview");
    assert_eq!(red_prev["preview"]["redacted"], json!(true));
    assert_eq!(red_prev["preview"]["referenced_blobs"].as_array().unwrap().len(), 2);
    let red_digest = red_prev["preview"]["preview_digest"].as_str().unwrap().to_string();
    let (_, red_ok) = invoke_promote_tool(
        &ctx,
        "store_promote",
        json!({
            "from_store": "personal", "to_store": "team-a", "node_id": "msg-child",
            "include_blobs": [blob_ok], "redact": true, "confirm": true,
            "preview_digest": red_digest, "client_op_id": "wf-msg-1"
        }),
    )
    .await
    .expect("redacted commit");
    let msg_dst = team_a.node_get(red_ok["dst_node_id"].as_str().unwrap()).unwrap().unwrap();
    let msg_dump = msg_dst.body.to_string();
    assert!(
        !msg_dump.contains(secret_tok)
            && !msg_dump.contains("svc")
            && !msg_dump.contains("pa@ss")
            && !msg_dump.contains("w0rd"),
        "{msg_dump}"
    );
    assert!(!msg_dump.contains("PRIVATE_ANCESTOR_CANARY") && !msg_dump.contains("PRIVATE_TRANSCRIPT_CANARY") && !msg_dump.contains("PRIVATE_MEMORY_CANARY"));
    assert!(msg_dst.body.get("thread_id").is_none() && msg_dst.body.get("node_id").is_none());
    assert_eq!(msg_dst.body["attachments"].as_array().unwrap().len(), 1);
    assert!(!msg_dst.has_tag("role:owner") && !msg_dst.has_tag("policy:x") && msg_dst.has_tag("rust"));
    assert!(team_a.node_get("msg-root-priv").unwrap().is_none());
    let blob_ok_ptr = team_a.node_get(&format!("blob:{blob_ok}")).unwrap().expect("blob pointer");
    assert!(blob_ok_ptr.has_tag("channel:main"), "blob pointer tags: {:?}", blob_ok_ptr.tags);
    assert_eq!(team_a.file_read(&format!("blobs/{blob_ok}")).unwrap().as_deref(), Some(&b"public-diagram"[..]));
    assert_eq!(team_a.file_read(&format!("blobs/{blob_sec}")).unwrap(), None);
    assert_eq!(team_a.file_read(&format!("blobs/{blob_unref}")).unwrap(), None);
    assert!(team_a.edge_list(None, None).unwrap().is_empty());

    // 2. Knowledge artifact & task (status reset to todo, no links/revisions/origins).
    personal
        .node_put(
            &alice,
            NodePutReq {
                id: Some("kn-1".into()),
                tags: vec!["artifact".into(), "kind:runbook".into(), "scope:personal".into(), "ops".into()],
                body: json!({
                    "id": "kn-1", "kind": "runbook", "format": "markdown", "scope": "personal",
                    "title": "Deploy guide", "summary": "Steps", "body": "Run checks.",
                    "links": { "thread_id": "msg-root-priv" },
                    "revisions": [{ "version": 1, "note": "PRIVATE_REV" }]
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let (_, kn_p) = invoke_promote_tool(
        &ctx, "store_promote",
        json!({ "from_store": "personal", "to_store": "team-a", "node_id": "kn-1", "preview_only": true }),
    ).await.unwrap();
    let (_, kn_ok) = invoke_promote_tool(
        &ctx, "store_promote",
        json!({
            "from_store": "personal", "to_store": "team-a", "node_id": "kn-1",
            "confirm": true, "preview_digest": kn_p["preview"]["preview_digest"], "client_op_id": "wf-kn-1"
        }),
    ).await.unwrap();
    let kn_dst = team_a.node_get(kn_ok["dst_node_id"].as_str().unwrap()).unwrap().unwrap();
    assert!(kn_dst.has_tag("artifact") && kn_dst.has_tag("kind:runbook") && kn_dst.has_tag("scope:board"));
    assert_eq!(kn_dst.body["links"], json!({}));
    assert_eq!(kn_dst.body["revisions"], json!([]));
    assert_eq!(kn_dst.body["promoted_from"], json!(format!("imp-store://{p_uid}/node/kn-1@v1")));

    // 3. ViewClass: personal -> team clamps ring1a/first-party/writes -> ring3a/sandboxed/read-only,
    //    rejects imp.module@1, detects nested JSON secret in spec, and strips disk_mirror_path &
    //    markdown_paths. team -> personal clamps to ring3b/sandboxed/tainted=true + origin:external_store
    //    and omits raw team body text from BOTH store_promote and store_save_to_personal tool JSON.
    let spec = json!({ "v": 1, "id": "ops_dash", "title": "TEAM_VIEW_CANARY", "atoms": [] });
    let vc_body = json!({
        "id": "vc_ops_dash",
        "slug": "ops_dash",
        "title": "Ops Dash",
        "description": "Shared dashboard",
        "icon": "eye",
        "origin": "user",
        "paradigm": "imp.view@1",
        "class_version": 4,
        "lkg_version": 3,
        "prev_version": 2,
        "staged_version": 4,
        "spec": spec,
        "spec_sha256": sha256_hex_json(&spec),
        "disk_mirror_path": "widgets/ops_dash.view.json",
        "params_schema": {},
        "capabilities": { "capabilities": ["ui.read", "state.write:ops", "shell"], "reads": ["task"], "writes": ["task"] },
        "granted_manifest": { "capabilities": ["ui.read", "store.read", "state.write:ops", "plugin.action:x"], "reads": ["task"], "writes": ["task"] },
        "data_ownership": {
            "shared_reads": [{ "kind": "nodes", "tags": ["task"], "store_id": "personal" }],
            "owned_data": { "store_id": "personal", "markdown_paths": [{ "path": "notes/priv.md" }], "annotations_enabled": true }
        },
        "supported_surfaces": ["page"],
        "default_size_slot": "md",
        "ring": "ring1a",
        "trust": "first-party",
        "tainted": false,
        "lifecycle": "active"
    });
    personal
        .node_put(
            &alice,
            NodePutReq {
                id: Some("vc_ops_dash".into()),
                tags: vec!["view_class".into(), "status:active".into(), "view:slug:ops_dash".into()],
                body: vc_body.clone(),
                expected_version: None,
            },
        )
        .unwrap();
    let (_, vc_p) = invoke_promote_tool(
        &ctx, "store_promote",
        json!({ "from_store": "personal", "to_store": "team-a", "node_id": "vc_ops_dash", "preview_only": true }),
    ).await.unwrap();
    let (_, vc_ok) = invoke_promote_tool(
        &ctx, "store_promote",
        json!({
            "from_store": "personal", "to_store": "team-a", "node_id": "vc_ops_dash",
            "confirm": true, "preview_digest": vc_p["preview"]["preview_digest"], "client_op_id": "wf-vc-1"
        }),
    ).await.unwrap();
    let vc_dst = team_a.node_get(vc_ok["dst_node_id"].as_str().unwrap()).unwrap().unwrap();
    assert_eq!(vc_dst.body["ring"], json!("ring3a"));
    assert_eq!(vc_dst.body["trust"], json!("sandboxed"));
    assert_eq!(vc_dst.body["tainted"], json!(false));
    assert_eq!(vc_dst.body["class_version"], json!(1));
    assert_eq!(vc_dst.body["lkg_version"], json!(1));
    assert!(vc_dst.body.get("disk_mirror_path").is_none());
    assert!(vc_dst.body.get("staged_version").is_none());
    assert!(vc_dst.body["data_ownership"]["owned_data"].get("markdown_paths").is_none());
    assert!(vc_dst.body["granted_manifest"].get("writes").is_none());
    assert_eq!(vc_dst.body["granted_manifest"]["capabilities"], json!(["ui.read", "store.read"]));
    assert_eq!(vc_dst.body["spec_sha256"], json!(sha256_hex_json(&vc_dst.body["spec"])));
    assert_eq!(vc_dst.body["promoted_from"], json!(format!("imp-store://{p_uid}/node/vc_ops_dash@v1")));

    // Nested JSON secret in ViewClass spec fails closed without redact=true, and imp.module@1 fails.
    let mut vc_sec = vc_body.clone();
    vc_sec["id"] = json!("vc_sec");
    vc_sec["slug"] = json!("sec_v");
    vc_sec["spec"] = json!({ "v": 1, "title": "S", "atoms": [{ "api_key": "super-secret-value-123" }] });
    vc_sec["spec_sha256"] = json!(sha256_hex_json(&vc_sec["spec"]));
    personal.node_put(&alice, NodePutReq {
        id: Some("vc_sec".into()),
        tags: vec!["view_class".into(), "status:active".into(), "view:slug:sec_v".into()],
        body: vc_sec,
        expected_version: None,
    }).unwrap();
    assert!(invoke_promote_tool(
        &ctx, "store_promote",
        json!({ "from_store": "personal", "to_store": "team-a", "node_id": "vc_sec", "preview_only": true }),
    ).await.is_err());

    let mut vc_mod = vc_body.clone();
    vc_mod["id"] = json!("vc_mod");
    vc_mod["slug"] = json!("mod_v");
    vc_mod["paradigm"] = json!("imp.module@1");
    personal.node_put(&alice, NodePutReq {
        id: Some("vc_mod".into()),
        tags: vec!["view_class".into(), "status:active".into(), "view:slug:mod_v".into()],
        body: vc_mod,
        expected_version: None,
    }).unwrap();
    assert!(invoke_promote_tool(
        &ctx, "store_promote",
        json!({ "from_store": "personal", "to_store": "team-a", "node_id": "vc_mod", "preview_only": true }),
    ).await.is_err());

    // team -> personal ViewClass capture clamps to ring3b + tainted=true + taint-safe caps only,
    // strips protected tags, adds origin:external_store, and omits raw body text from tool JSON.
    let mut vc_ext = vc_body;
    vc_ext["id"] = json!("vc_ext_dash");
    vc_ext["slug"] = json!("ext_dash");
    team_a.node_put(&alice, NodePutReq {
        id: Some("vc_ext_dash".into()),
        tags: vec!["view_class".into(), "status:active".into(), "view:slug:ext_dash".into(), "role:admin".into()],
        body: vc_ext,
        expected_version: None,
    }).unwrap();
    let a_seq_before_save = team_a.head_seq().unwrap();
    let (prev_txt, _) = invoke_promote_tool(
        &ctx, "store_promote",
        json!({ "from_store": "team-a", "to_store": "personal", "node_id": "vc_ext_dash", "preview_only": true }),
    ).await.unwrap();
    assert!(!prev_txt.contains("TEAM_VIEW_CANARY"), "store_promote must omit team body: {prev_txt}");
    let (save_txt, save_ok) = invoke_promote_tool(
        &ctx, "store_save_to_personal",
        json!({ "from_store": "team-a", "to_store": "personal", "node_id": "vc_ext_dash", "client_op_id": "wf-vc-ext" }),
    ).await.unwrap();
    assert!(!save_txt.contains("TEAM_VIEW_CANARY"), "store_save_to_personal must omit team body: {save_txt}");
    assert_eq!(team_a.head_seq().unwrap(), a_seq_before_save, "0 writes to team-a");
    let vc_in = personal.node_get(save_ok["dst_node_id"].as_str().unwrap()).unwrap().unwrap();
    assert!(vc_in.has_tag("origin:external_store") && !vc_in.has_tag("role:admin"));
    assert_eq!(vc_in.body["ring"], json!("ring3b"));
    assert_eq!(vc_in.body["trust"], json!("sandboxed"));
    assert_eq!(vc_in.body["tainted"], json!(true));
    assert_eq!(vc_in.body["granted_manifest"]["capabilities"], json!(["ui.read"]));
    assert_eq!(vc_in.body["granted_manifest"]["tainted"], json!(true));
    assert!(vc_in.body["granted_manifest"].get("writes").is_none());
    assert_eq!(vc_in.body["spec_sha256"], json!(sha256_hex_json(&vc_in.body["spec"])));
    assert_eq!(vc_in.body["promoted_from"], json!(format!("imp-store://{a_uid}/node/vc_ext_dash@v1")));

    // team -> personal task resets status:approved -> status:todo and strips execution:owner:*.
    team_a.node_put(&alice, NodePutReq {
        id: Some("t-ext".into()),
        tags: vec!["task".into(), "status:approved".into(), "execution:owner:human:alice".into(), "role:owner".into(), "cap:all".into(), "ui".into()],
        body: json!({ "title": "External task", "status": "approved", "priority": 2, "origin_thread_id": "priv-t" }),
        expected_version: None,
    }).unwrap();
    let (_, t_ok) = invoke_promote_tool(
        &ctx, "store_save_to_personal",
        json!({ "from_store": "team-a", "to_store": "personal", "node_id": "t-ext", "client_op_id": "wf-t-ext" }),
    ).await.unwrap();
    let t_in = personal.node_get(t_ok["dst_node_id"].as_str().unwrap()).unwrap().unwrap();
    assert!(t_in.has_tag("status:todo") && !t_in.has_tag("status:approved"));
    assert!(t_in.has_tag("origin:external_store") && t_in.has_tag("ui"));
    assert!(!t_in.has_tag("execution:owner:human:alice") && !t_in.has_tag("role:owner") && !t_in.has_tag("cap:all"));
    assert_eq!(t_in.body["status"], json!("todo"));
    assert!(t_in.body.get("origin_thread_id").is_none());
}

#[tokio::test]
async fn m1_4a_store_promote_rbac_and_source_read_visibility() {
    use impromptu_services::rbac::commit_meta_for_context;
    use impromptu_services::{
        upsert_channel_acl, upsert_store_member, ChannelAcl, PrincipalRole, Rbac, RbacConfig,
        StoreMember, StoreMemberRole, StoreMemberStatus, StoreRoster, TrustedContext,
    };
    use impromptu_store::{ReadAuthorizerHandle, StoreSlot};
    use std::collections::BTreeMap;

    let personal = make_strict_promote_store();
    personal.seed_owner("human:bob").unwrap();
    let team = make_strict_promote_store();
    let p_uid = personal.sync_meta().unwrap().store_uid;
    let t_uid = team.sync_meta().unwrap().store_uid;
    let alice = Caller::new("human:alice");
    let now = team.now_ms();
    let tenancy = StoreRoster::new(
        ["human:alice"],
        BTreeMap::from([
            ("human:bob".into(), PrincipalRole::Member),
            ("human:dave".into(), PrincipalRole::Guest),
        ]),
    );
    let alice_tctx = TrustedContext::for_turn("human:alice", "human:alice", None, false, tenancy.clone());
    personal.seed_owner("human:alice").unwrap();
    team.seed_owner("human:alice").unwrap();
    team.node_put(&Caller::store(), NodePutReq {
        id: Some("human:alice".into()),
        tags: vec!["human".into(), "actor".into(), "role:owner".into()],
        body: json!({}),
        expected_version: None,
    }).unwrap();
    for id in ["agent:bob--lead", "agent:dave--lead"] {
        actor_upsert(
            &team,
            &Caller::new(id),
            ActorUpsertReq { id: Some(id.into()), ..Default::default() },
        )
        .unwrap();
    }
    for (p, role) in [
        ("human:alice", StoreMemberRole::Owner),
        ("human:bob", StoreMemberRole::Member),
        ("human:dave", StoreMemberRole::Guest),
    ] {
        upsert_store_member(&team, &alice_tctx, StoreMember::new(p, role, StoreMemberStatus::Active, now), None, now).unwrap();
    }
    upsert_channel_acl(
        &team,
        &alice_tctx,
        ChannelAcl::new(
            "imp::secret",
            vec![PrincipalRole::Owner],
            vec![PrincipalRole::Owner],
            vec![],
            vec![],
            false,
        ),
        now,
    )
    .unwrap();
    let rbac = Rbac::new(RbacConfig {
        enabled: true,
        roster: Some(tenancy.clone()),
        enforce_channel_acls: true,
        protected_kinds: vec!["decision".into()],
        ..Default::default()
    });
    let authz = ReadAuthorizerHandle::new(Arc::new(rbac.read_authorizer()));
    team.install_hook_plugin(&rbac).unwrap();

    // Seed hidden nodes in team (secret channel, private to alice, owner_only) and owner_only in personal.
    let team_alice = team.clone().with_commit_meta(commit_meta_for_context(&alice_tctx, None));
    team_alice.node_put(&alice, NodePutReq {
        id: Some("sec-msg".into()),
        tags: vec!["message".into(), "channel:imp::secret".into()],
        body: json!({ "body": "SECRET_CH_CANARY", "channel": "imp::secret" }),
        expected_version: None,
    }).unwrap();
    team_alice.node_put(&alice, NodePutReq {
        id: Some("priv-msg".into()),
        tags: vec!["message".into(), "channel:main".into(), "visibility:private".into()],
        body: json!({ "body": "ALICE_PRIV_CANARY", "channel": "main" }),
        expected_version: None,
    }).unwrap();
    team_alice.node_put(&alice, NodePutReq {
        id: Some("oo-msg".into()),
        tags: vec!["message".into(), "channel:main".into(), "visibility:owner_only".into()],
        body: json!({ "body": "OWNER_ONLY_CANARY", "channel": "main" }),
        expected_version: None,
    }).unwrap();
    personal.node_put(&Caller::new("human:bob"), NodePutReq {
        id: Some("p-oo".into()),
        tags: vec!["note".into(), "draft".into(), "visibility:owner_only".into()],
        body: json!({ "message": "BOB_OWNER_ONLY_CANARY" }),
        expected_version: None,
    }).unwrap();
    personal.node_put(&Caller::new("human:bob"), NodePutReq {
        id: Some("p-dec".into()),
        tags: vec!["artifact".into(), "kind:decision".into(), "scope:board".into()],
        body: json!({ "title": "Protected decision", "kind": "decision", "body": "Change policy" }),
        expected_version: None,
    }).unwrap();
    let blob_g = "9".repeat(64);
    personal.file_write(&format!("blobs/{blob_g}"), b"must-not-write-on-deny", true).unwrap();
    personal.node_put(&Caller::new("human:bob"), NodePutReq {
        id: Some("p-note".into()),
        tags: vec!["note".into(), "draft".into()],
        body: json!({ "message": "Hello team", "blob_id": blob_g }),
        expected_version: None,
    }).unwrap();

    let mk_bob = |team_principal: &str, team_handle: Store| {
        let router = StoreRouter::from_stores(vec![
            StoreSlot { alias: "personal".into(), store: personal.clone(), default_caller: Caller::new("agent:bob-local"), primary: true },
            StoreSlot { alias: "team-a".into(), store: team_handle, default_caller: Caller::new(team_principal), primary: false },
        ]).unwrap();
        let stores = json!({
            "personal": { "principal": "agent:bob-local", "primary": true, "mode": "rw", "profile": "personal", "remote": false, "store_uid": p_uid },
            "team-a": { "principal": team_principal, "primary": false, "mode": "rw", "profile": "shared", "remote": true, "store_uid": t_uid },
        });
        let ts = json!({
            "origin_alias": "personal", "origin_uid": p_uid, "origin_profile": "personal",
            "origin_remote": false, "allowed_read": ["personal", "team-a"],
            "allowed_write": ["personal"], "initiating_principal": "human:bob", "provenance": "directive"
        });
        make_promote_ctx(&router, "agent:bob-local", stores, Some(ts), Some(authz.clone()))
    };

    // Bob's agent cannot read sec-msg, priv-msg, or oo-msg (errors match missing node format).
    let bob_ctx = mk_bob("agent:bob--lead", team.clone());
    let missing_err = invoke_promote_tool(
        &bob_ctx, "store_save_to_personal",
        json!({ "from_store": "team-a", "to_store": "personal", "node_id": "no-such" }),
    ).await.unwrap_err();
    for hidden in ["sec-msg", "priv-msg", "oo-msg"] {
        let err = invoke_promote_tool(
            &bob_ctx, "store_save_to_personal",
            json!({ "from_store": "team-a", "to_store": "personal", "node_id": hidden }),
        ).await.expect_err("hidden node must be denied");
        assert_eq!(err, missing_err.replace("no-such", hidden), "existence leak on {hidden}");
    }
    // Agent cannot promote personal visibility:owner_only node either.
    let p_oo_err = invoke_promote_tool(
        &bob_ctx, "store_promote",
        json!({ "from_store": "personal", "to_store": "team-a", "node_id": "p-oo", "preview_only": true }),
    ).await.expect_err("agent cannot promote owner_only");
    assert!(p_oo_err.contains("not found"), "{p_oo_err}");

    // Destination Rbac rejects Member bob promoting protected kind:decision (0 dst writes, 0 shared_out).
    let t_before = team.head_seq().unwrap();
    let p_before = personal.head_seq().unwrap();
    let (_, dec_p) = invoke_promote_tool(
        &bob_ctx, "store_promote",
        json!({ "from_store": "personal", "to_store": "team-a", "node_id": "p-dec", "preview_only": true }),
    ).await.unwrap();
    let dec_err = invoke_promote_tool(
        &bob_ctx, "store_promote",
        json!({
            "from_store": "personal", "to_store": "team-a", "node_id": "p-dec",
            "confirm": true, "preview_digest": dec_p["preview"]["preview_digest"]
        }),
    ).await.expect_err("member agent:bob--lead cannot promote protected kind:decision");
    assert!(dec_err.contains("kind:decision"), "{dec_err}");
    assert_eq!(team.head_seq().unwrap(), t_before);
    assert_eq!(personal.head_seq().unwrap(), p_before);

    // Guest dave (agent:dave--lead, UntrustedData) is rejected with 0 dst writes & 0 blob writes.
    let dave_tctx = TrustedContext::for_turn("human:dave", "human:dave", None, false, tenancy.clone());
    let dave_ctx = mk_bob("agent:dave--lead", team.clone().with_commit_meta(commit_meta_for_context(&dave_tctx, None)));
    let (_, dave_note_p) = invoke_promote_tool(
        &dave_ctx, "store_promote",
        json!({ "from_store": "personal", "to_store": "team-a", "node_id": "p-note", "include_blobs": [blob_g], "preview_only": true }),
    ).await.unwrap();
    let dave_err = invoke_promote_tool(
        &dave_ctx, "store_promote",
        json!({
            "from_store": "personal", "to_store": "team-a", "node_id": "p-note",
            "include_blobs": [blob_g], "confirm": true, "preview_digest": dave_note_p["preview"]["preview_digest"]
        }),
    ).await.expect_err("guest agent:dave--lead must be rejected by destination Rbac");
    assert!(dave_err.contains("untrusted_data"), "{dave_err}");
    assert_eq!(team.head_seq().unwrap(), t_before);
    assert_eq!(personal.head_seq().unwrap(), p_before);
    assert_eq!(team.file_read(&format!("blobs/{blob_g}")).unwrap(), None);

    // Member bob (agent:bob--lead) succeeds promoting normal p-note + blob_g into team-a.
    let (_, note_p) = invoke_promote_tool(
        &bob_ctx, "store_promote",
        json!({ "from_store": "personal", "to_store": "team-a", "node_id": "p-note", "include_blobs": [blob_g], "preview_only": true }),
    ).await.unwrap();
    let (_, bob_ok) = invoke_promote_tool(
        &bob_ctx, "store_promote",
        json!({
            "from_store": "personal", "to_store": "team-a", "node_id": "p-note",
            "include_blobs": [blob_g], "confirm": true,
            "preview_digest": note_p["preview"]["preview_digest"], "client_op_id": "wf-bob-note"
        }),
    ).await.expect("member agent:bob--lead promotes normal note");
    let dst = team.node_get(bob_ok["dst_node_id"].as_str().unwrap()).unwrap().unwrap();
    assert_eq!(dst.owner, "agent:bob--lead");
    assert_eq!(team.file_read(&format!("blobs/{blob_g}")).unwrap().as_deref(), Some(&b"must-not-write-on-deny"[..]));

    // Reusable preview_store_promote / execute_store_promote helpers: visible main message in team
    // is readable and captured by agent:bob--lead with body omitted, while explicit dst_commit_meta
    // from commit_meta_for_context is honored on personal -> team.
    team_alice.node_put(&alice, NodePutReq {
        id: Some("pub-msg".into()),
        tags: vec!["message".into(), "channel:main".into()],
        body: json!({ "body": "PUBLIC_TEAM_CANARY", "channel": "main" }),
        expected_version: None,
    }).unwrap();
    let save_pctx = impromptu_swarm::tools::StorePromoteContext {
        store_host: Some(support::test_swarm_store_host()),
        direction: impromptu_swarm::tools::PromoteDirection::TeamToPersonal,
        src_alias: "team-a".into(),
        src_store: support::wrap_test_store(team.clone()),
        src_caller: Caller::new("agent:bob--lead"),
        src_read_only: true,
        expected_src_uid: Some(t_uid.clone()),
        dst_alias: "personal".into(),
        dst_store: support::wrap_test_store(personal.clone()),
        dst_caller: Caller::new("agent:bob-local"),
        dst_read_only: false,
        expected_dst_uid: Some(p_uid.clone()),
        initiating_principal: "human:bob".into(),
        provenance: impromptu_store::CommitProvenance::Directive,
        src_read_authorizer: Some(authz),
        src_commit_meta: None,
        dst_commit_meta: None,
    };
    let mut save_req = impromptu_swarm::tools::StorePromoteReq {
        from_store: "team-a".into(),
        to_store: "personal".into(),
        node_id: "pub-msg".into(),
        client_op_id: Some("wf-helper-save".into()),
        ..Default::default()
    };
    let helper_prev = impromptu_swarm::tools::preview_store_promote(&save_pctx, &save_req).unwrap();
    assert!(helper_prev.body_omitted && helper_prev.body_preview.is_none());
    save_req.preview_digest = Some(helper_prev.preview_digest);
    let t_after_pub = team.head_seq().unwrap();
    let helper_res = impromptu_swarm::tools::execute_store_promote(&save_pctx, &save_req).unwrap();
    assert!(helper_res.committed);
    assert_eq!(team.head_seq().unwrap(), t_after_pub);
    let pub_in = personal.node_get(helper_res.dst_node_id.as_deref().unwrap()).unwrap().unwrap();
    assert_eq!(pub_in.body["body"], json!("PUBLIC_TEAM_CANARY"));
    assert!(pub_in.has_tag(impromptu_swarm::tools::TAG_ORIGIN_EXTERNAL_STORE));

    let bob_tctx = TrustedContext::for_turn("agent:bob--lead", "human:bob", None, false, tenancy);
    let pub_pctx = impromptu_swarm::tools::StorePromoteContext {
        store_host: Some(support::test_swarm_store_host()),
        direction: impromptu_swarm::tools::PromoteDirection::PersonalToTeam,
        src_alias: "personal".into(),
        src_store: support::wrap_test_store(personal),
        src_caller: Caller::new("agent:bob-local"),
        src_read_only: false,
        expected_src_uid: Some(p_uid),
        dst_alias: "team-a".into(),
        dst_store: support::wrap_test_store(team),
        dst_caller: Caller::new("agent:bob--lead"),
        dst_read_only: false,
        expected_dst_uid: Some(t_uid),
        initiating_principal: "human:bob".into(),
        provenance: impromptu_store::CommitProvenance::Directive,
        src_read_authorizer: None,
        src_commit_meta: None,
        dst_commit_meta: Some(commit_meta_for_context(&bob_tctx, None)),
    };
    let mut pub_req = impromptu_swarm::tools::StorePromoteReq {
        from_store: "personal".into(),
        to_store: "team-a".into(),
        node_id: "p-note".into(),
        client_op_id: Some("wf-helper-pub".into()),
        ..Default::default()
    };
    let pub_prev = impromptu_swarm::tools::preview_store_promote(&pub_pctx, &pub_req).unwrap();
    pub_req.confirm = true;
    pub_req.preview_digest = Some(pub_prev.preview_digest);
    let pub_res = impromptu_swarm::tools::execute_store_promote(&pub_pctx, &pub_req).unwrap();
    assert!(pub_res.committed);
}

#[tokio::test]
async fn m1_4a_store_promote_redacts_uri_userinfo_and_registered_literals() {
    use impromptu_core::redact::{register_secret_literal, unregister_secret_literal};
    use impromptu_store::sha256_hex_json;

    struct SecretSlotGuard(&'static str);
    impl Drop for SecretSlotGuard {
        fn drop(&mut self) {
            unregister_secret_literal(self.0);
        }
    }

    let dsn_slot = "workflow_tools_test.m1_4a.registered_dsn";
    let pw_slot = "workflow_tools_test.m1_4a.registered_pw";
    let reg_dsn = "postgres://secuser_r2:secpw_r2@sechost-r2.example/secdb_r2?sig=xyz123_r2";
    let reg_pw = "partpw_r2_secret";
    assert!(register_secret_literal(dsn_slot, reg_dsn));
    let _dsn_guard = SecretSlotGuard(dsn_slot);
    assert!(register_secret_literal(pw_slot, reg_pw));
    let _pw_guard = SecretSlotGuard(pw_slot);

    let (personal, team_a, _team_b, router, stores_map, personal_ts) = three_store_promote_fixture();
    let alice = Caller::new("human:alice");
    let ctx = make_promote_ctx(&router, "agent:alice-personal", stores_map, Some(personal_ts), None);

    let oauth_tok = "tok_oauth_9f8e7d6c5b";
    let basic_tok = "tok_basic_4a3b2c1d0e";
    let payload = [
        format!("https://{oauth_tok}:x-oauth-basic@example.com/repo"),
        format!("https://{basic_tok}:@api.example.com/v1"),
        "postgres://svc:pa@ss@w0rd@db.example/prod".to_string(),
        "postgres://ipv6u:ip@v6@ipw9@[2001:db8::1]:5432/prod".to_string(),
        "custom_long_store_scheme://longu:longp@lx9@custom.example/db".to_string(),
        "postgres://poolu:poolp@pool.example/app?direct_url=postgres://diru:dp@ss@dw0rd@dir.example/app&sslmode=require".to_string(),
        "postgres://enc.example/app?direct_url=postgres%3A%2F%2Fencu%3Aep%40ss%40ew0rd%40edir.example%2Fdb&password=qpw_plain_99&%70assword=qpw_enc_88".to_string(),
        "https://pretok_r2:<redacted>@pre.example/repo".to_string(),
        format!("postgres://partu_r2:{reg_pw}@part.example/db"),
        reg_dsn.to_string(),
    ]
    .join(" ");
    let forbidden = [
        oauth_tok,
        "x-oauth-basic",
        basic_tok,
        "svc",
        "pa@ss",
        "w0rd",
        "ipv6u",
        "ipw9",
        "longu",
        "longp",
        "lx9",
        "poolu",
        "poolp",
        "diru",
        "dw0rd",
        "encu",
        "ew0rd",
        "qpw_plain_99",
        "qpw_enc_88",
        "pretok_r2",
        "partu_r2",
        reg_pw,
        "secuser_r2",
        "secpw_r2",
        "sechost-r2.example",
        "secdb_r2",
        "xyz123_r2",
        "[REDACTED]>",
    ];

    personal
        .node_put(
            &alice,
            NodePutReq {
                id: Some("msg-uri-sec".into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({ "body": payload }),
                expected_version: None,
            },
        )
        .unwrap();

    let a_before = team_a.head_seq().unwrap();
    let blocked = invoke_promote_tool(
        &ctx,
        "store_promote",
        json!({ "from_store": "personal", "to_store": "team-a", "node_id": "msg-uri-sec", "preview_only": true }),
    )
    .await
    .expect_err("URI credentials must fail closed under redact=false");
    for needle in forbidden {
        assert!(!blocked.contains(needle), "error leaked {needle}: {blocked}");
    }
    assert_eq!(team_a.head_seq().unwrap(), a_before);

    let (prev_txt, prev) = invoke_promote_tool(
        &ctx,
        "store_promote",
        json!({
            "from_store": "personal", "to_store": "team-a", "node_id": "msg-uri-sec",
            "redact": true, "preview_only": true
        }),
    )
    .await
    .expect("redacted preview");
    assert_eq!(prev["preview"]["redacted"], json!(true));
    let (_, committed) = invoke_promote_tool(
        &ctx,
        "store_promote",
        json!({
            "from_store": "personal", "to_store": "team-a", "node_id": "msg-uri-sec",
            "redact": true, "confirm": true,
            "preview_digest": prev["preview"]["preview_digest"],
            "client_op_id": "wf-uri-sec-1"
        }),
    )
    .await
    .expect("redacted commit");
    let dst = team_a.node_get(committed["dst_node_id"].as_str().unwrap()).unwrap().unwrap();
    let dst_body = dst.body["body"].as_str().unwrap();
    for needle in forbidden {
        assert!(!prev_txt.contains(needle), "preview leaked {needle}: {prev_txt}");
        assert!(!dst_body.contains(needle), "published body leaked {needle}: {dst_body}");
    }
    for expected in [
        "https://[REDACTED]@example.com/repo",
        "https://[REDACTED]@api.example.com/v1",
        "postgres://[REDACTED]@db.example/prod",
        "postgres://[REDACTED]@[2001:db8::1]:5432/prod",
        "custom_long_store_scheme://[REDACTED]@custom.example/db",
        "postgres://[REDACTED]@pool.example/app?direct_url=postgres://[REDACTED]@dir.example/app&sslmode=require",
        "https://[REDACTED]@pre.example/repo",
        "postgres://[REDACTED]@part.example/db",
    ] {
        assert!(dst_body.contains(expected), "missing {expected} in {dst_body}");
    }

    // Nested JSON strings in a ViewClass spec follow the same scrub_json ordering and re-hash.
    let spec = json!({
        "v": 1,
        "id": "uri_dash",
        "title": "URI Dash",
        "atoms": [{
            "repo": format!("https://{oauth_tok}:x-oauth-basic@example.com/repo"),
            "dsn": reg_dsn,
            "multi": "postgres://svc:pa@ss@w0rd@db.example/prod"
        }]
    });
    personal
        .node_put(
            &alice,
            NodePutReq {
                id: Some("vc_uri_dash".into()),
                tags: vec!["view_class".into(), "status:active".into(), "view:slug:uri_dash".into()],
                body: json!({
                    "id": "vc_uri_dash", "slug": "uri_dash", "title": "URI Dash",
                    "description": "Dash", "icon": "eye", "origin": "user",
                    "paradigm": "imp.view@1", "class_version": 1, "lkg_version": 1,
                    "spec": spec, "spec_sha256": sha256_hex_json(&spec), "params_schema": {},
                    "capabilities": { "capabilities": ["ui.read"] },
                    "granted_manifest": { "capabilities": ["ui.read"] },
                    "data_ownership": { "shared_reads": [] },
                    "supported_surfaces": ["page"], "default_size_slot": "md",
                    "ring": "ring3a", "trust": "sandboxed", "tainted": false, "lifecycle": "active"
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let (_, vc_prev) = invoke_promote_tool(
        &ctx,
        "store_promote",
        json!({
            "from_store": "personal", "to_store": "team-a", "node_id": "vc_uri_dash",
            "redact": true, "preview_only": true
        }),
    )
    .await
    .expect("redacted view_class preview");
    let (_, vc_ok) = invoke_promote_tool(
        &ctx,
        "store_promote",
        json!({
            "from_store": "personal", "to_store": "team-a", "node_id": "vc_uri_dash",
            "redact": true, "confirm": true,
            "preview_digest": vc_prev["preview"]["preview_digest"],
            "client_op_id": "wf-vc-uri-1"
        }),
    )
    .await
    .expect("redacted view_class commit");
    let vc_dst = team_a.node_get(vc_ok["dst_node_id"].as_str().unwrap()).unwrap().unwrap();
    let vc_dump = vc_dst.body["spec"].to_string();
    for needle in [oauth_tok, "svc", "w0rd", "secuser_r2", "sechost-r2.example", "xyz123_r2"] {
        assert!(!vc_dump.contains(needle), "view_class spec leaked {needle}: {vc_dump}");
    }
    assert_eq!(vc_dst.body["spec"]["atoms"][0]["dsn"], json!("[REDACTED]"));
    assert_eq!(vc_dst.body["spec_sha256"], json!(sha256_hex_json(&vc_dst.body["spec"])));

    // Passwordless and already-scrubbed URIs do not false-positive under redact=false.
    let benign = "https://alice@example.com https://alice@example.com:8443/repo https://alice@[::1]:8443/repo https://[REDACTED]@example.com/repo";
    personal
        .node_put(
            &alice,
            NodePutReq {
                id: Some("msg-uri-benign".into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({ "body": benign }),
                expected_version: None,
            },
        )
        .unwrap();
    let (_, ok_prev) = invoke_promote_tool(
        &ctx,
        "store_promote",
        json!({ "from_store": "personal", "to_store": "team-a", "node_id": "msg-uri-benign", "preview_only": true }),
    )
    .await
    .expect("passwordless and already-scrubbed URIs must not false-positive");
    assert_eq!(ok_prev["preview"]["redacted"], json!(false));
    assert_eq!(ok_prev["preview"]["body_preview"]["body"], json!(benign));
}

#[tokio::test]
async fn m1_4a_store_promote_view_class_blocks_tainted_frame_and_clamps_workspace_repo() {
    use impromptu_services::{Rbac, RbacConfig};
    use impromptu_store::sha256_hex_json;

    let (personal, team_a, _team_b, router, stores_map, personal_ts) = three_store_promote_fixture();
    let alice = Caller::new("human:alice");
    let ctx = make_promote_ctx(&router, "agent:alice-personal", stores_map.clone(), Some(personal_ts.clone()), None);

    let put_vc = |store: &Store, slug: &str, origin: &str, paradigm: &str, ring: &str, tainted: bool, spec: Value| {
        let id = format!("vc_{slug}");
        store
            .node_put(
                &alice,
                NodePutReq {
                    id: Some(id.clone()),
                    tags: vec!["view_class".into(), "status:active".into(), format!("view:slug:{slug}")],
                    body: json!({
                        "id": id, "slug": slug, "title": "View", "description": "Desc",
                        "icon": "eye", "origin": origin, "paradigm": paradigm,
                        "class_version": 1, "lkg_version": 1,
                        "spec": spec, "spec_sha256": sha256_hex_json(&spec), "params_schema": {},
                        "capabilities": { "capabilities": ["ui.read", "store.read", "api.read", "state.write:ops"], "writes": ["task"] },
                        "granted_manifest": { "capabilities": ["ui.read", "store.read", "api.read", "state.write:ops"], "writes": ["task"] },
                        "data_ownership": {
                            "shared_reads": [{ "kind": "nodes", "tags": ["task"] }],
                            "owned_data": { "annotations_enabled": true }
                        },
                        "supported_surfaces": ["page"], "default_size_slot": "md",
                        "ring": ring, "trust": "sandboxed", "tainted": tainted, "lifecycle": "active"
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
    };
    let frame_spec = json!({ "module_ts": "export const run = () => 1;", "protocol": "imp" });
    let view_spec = json!({ "v": 1, "id": "repo_v", "title": "Repo View", "atoms": [] });

    // 1. team -> personal imp.frame@1 fails closed on both tools with 0 destination/source writes.
    put_vc(&team_a, "team_frame", "user", "imp.frame@1", "ring3a", false, frame_spec.clone());
    let p_before = personal.head_seq().unwrap();
    let a_before = team_a.head_seq().unwrap();
    for (tool, args) in [
        ("store_save_to_personal", json!({ "from_store": "team-a", "to_store": "personal", "node_id": "vc_team_frame", "client_op_id": "wf-tf-1" })),
        ("store_promote", json!({ "from_store": "team-a", "to_store": "personal", "node_id": "vc_team_frame", "preview_only": true })),
        ("store_promote", json!({ "from_store": "team-a", "to_store": "personal", "node_id": "vc_team_frame", "client_op_id": "wf-tf-2" })),
    ] {
        let err = invoke_promote_tool(&ctx, tool, args)
            .await
            .expect_err("team -> personal imp.frame@1 must fail closed");
        assert!(err.contains("permission denied") && err.contains("imp.frame@1"), "{err}");
    }
    assert_eq!(personal.head_seq().unwrap(), p_before);
    assert_eq!(team_a.head_seq().unwrap(), a_before);
    assert!(personal.node_get("vc_team_frame").unwrap().is_none());

    // 2. Tainted, ring3b, and workspace_repo personal -> team imp.frame@1 fail closed (0 dst writes).
    put_vc(&personal, "taint_frame", "user", "imp.frame@1", "ring3a", true, frame_spec.clone());
    put_vc(&personal, "r3b_frame", "user", "imp.frame@1", "ring3b", false, frame_spec.clone());
    put_vc(&personal, "repo_frame", "workspace_repo", "imp.frame@1", "ring3a", false, frame_spec.clone());
    let a_before_pub = team_a.head_seq().unwrap();
    for slug in ["taint_frame", "r3b_frame", "repo_frame"] {
        let nid = format!("vc_{slug}");
        let err = invoke_promote_tool(
            &ctx,
            "store_promote",
            json!({ "from_store": "personal", "to_store": "team-a", "node_id": nid, "preview_only": true }),
        )
        .await
        .expect_err("tainted/ring3b/workspace_repo imp.frame@1 must fail closed");
        assert!(err.contains("permission denied") && err.contains("imp.frame@1"), "{slug}: {err}");
        assert!(team_a.node_get(&nid).unwrap().is_none());
    }
    assert_eq!(team_a.head_seq().unwrap(), a_before_pub);

    // Untainted user-origin personal -> team imp.frame@1 remains permitted at ring3a.
    put_vc(&personal, "user_frame", "user", "imp.frame@1", "ring3a", false, frame_spec);
    let (_, uf_prev) = invoke_promote_tool(
        &ctx,
        "store_promote",
        json!({ "from_store": "personal", "to_store": "team-a", "node_id": "vc_user_frame", "preview_only": true }),
    )
    .await
    .expect("untainted user imp.frame@1 stays allowed at ring3a");
    assert_eq!(uf_prev["preview"]["body_preview"]["ring"], json!("ring3a"));
    assert_eq!(uf_prev["preview"]["body_preview"]["tainted"], json!(false));

    // 3. personal -> team workspace_repo imp.view@1 with ring3a/tainted=false clamps to ring3b/tainted=true.
    put_vc(&personal, "repo_view", "workspace_repo", "imp.view@1", "ring3a", false, view_spec);
    let (_, rv_prev) = invoke_promote_tool(
        &ctx,
        "store_promote",
        json!({ "from_store": "personal", "to_store": "team-a", "node_id": "vc_repo_view", "preview_only": true }),
    )
    .await
    .expect("workspace_repo imp.view@1 preview");
    let (_, rv_ok) = invoke_promote_tool(
        &ctx,
        "store_promote",
        json!({
            "from_store": "personal", "to_store": "team-a", "node_id": "vc_repo_view",
            "confirm": true, "preview_digest": rv_prev["preview"]["preview_digest"],
            "client_op_id": "wf-repo-view-1"
        }),
    )
    .await
    .expect("workspace_repo imp.view@1 commit");
    let rv_dst = team_a.node_get(rv_ok["dst_node_id"].as_str().unwrap()).unwrap().unwrap();
    assert_eq!(rv_dst.body["origin"], json!("workspace_repo"));
    assert_eq!(rv_dst.body["ring"], json!("ring3b"));
    assert_eq!(rv_dst.body["trust"], json!("sandboxed"));
    assert_eq!(rv_dst.body["tainted"], json!(true));
    assert_eq!(rv_dst.body["capabilities"]["capabilities"], json!(["ui.read"]));
    assert_eq!(rv_dst.body["capabilities"]["tainted"], json!(true));
    assert_eq!(rv_dst.body["granted_manifest"]["capabilities"], json!(["ui.read"]));
    assert_eq!(rv_dst.body["granted_manifest"]["tainted"], json!(true));
    assert!(rv_dst.body["granted_manifest"].get("writes").is_none());
    assert!(rv_dst.body["data_ownership"].get("owned_data").is_none());

    // 4. Out-of-range task priority (> 4) and SingleUser role:guest with CommitAuthResolver fail closed.
    personal
        .backend()
        .commit(
            &[],
            &[
                impromptu_store::CommitOp::PutNode {
                    id: Some("t-bad-prio".into()),
                    tags: vec!["task".into(), "status:todo".into()],
                    owner: "human:alice".into(),
                    body: json!({ "title": "Bad prio", "status": "todo", "priority": 5 }),
                },
                impromptu_store::CommitOp::PutNode {
                    id: Some("human:guest1".into()),
                    tags: vec!["human".into(), "actor".into(), "role:guest".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                },
            ],
        )
        .unwrap();
    let prio_err = invoke_promote_tool(
        &ctx,
        "store_promote",
        json!({ "from_store": "personal", "to_store": "team-a", "node_id": "t-bad-prio", "preview_only": true }),
    )
    .await
    .expect_err("task priority 5 must fail closed");
    assert!(prio_err.contains("0..=4"), "{prio_err}");

    personal.install_hook_plugin(&Rbac::new(RbacConfig { enabled: true, ..Default::default() })).unwrap();
    let mut guest_ts = personal_ts;
    guest_ts["initiating_principal"] = json!("human:guest1");
    let guest_ctx = make_promote_ctx(&router, "agent:alice-personal", stores_map, Some(guest_ts), None);
    let guest_err = invoke_promote_tool(
        &guest_ctx,
        "store_promote",
        json!({ "from_store": "personal", "to_store": "team-a", "node_id": "vc_repo_view", "preview_only": true }),
    )
    .await
    .expect_err("SingleUser role:guest must fail closed even with CommitAuthResolver installed");
    assert!(guest_err.contains("owner"), "{guest_err}");
}

#[tokio::test]
async fn store_promote_rejects_reserved_store_and_system_nodes() {
    let (personal, team_a, _team_b, router, stores_map, personal_ts) = three_store_promote_fixture();
    let cases = [
        ("store:owner_pin", "note"),
        ("system:maintenance", "note"),
        ("system:host_seal_key", "message"),
        ("system:custom", "message"),
    ];
    let ops: Vec<impromptu_store::CommitOp> = cases
        .iter()
        .map(|(id, tag)| impromptu_store::CommitOp::PutNode {
            id: Some((*id).into()),
            tags: vec![(*tag).into()],
            owner: "human:alice".into(),
            body: json!({ "message": "reserved payload" }),
        })
        .collect();
    personal.backend().commit(&[], &ops).unwrap();

    let a_before = team_a.head_seq().unwrap();
    // Direct human owner caller can read `store:*` and `system:*`, so all four reach
    // `classify_artifact` and fail closed with `"protected node"`.
    let mut owner_stores = stores_map.clone();
    owner_stores["personal"]["principal"] = json!("human:alice");
    let owner_ctx = make_promote_ctx(
        &router,
        "human:alice",
        owner_stores,
        Some(personal_ts.clone()),
        None,
    );
    for (id, _) in cases {
        let err = invoke_promote_tool(
            &owner_ctx,
            "store_promote",
            json!({
                "from_store": "personal",
                "to_store": "team-a",
                "node_id": id,
                "preview_only": true,
            }),
        )
        .await
        .expect_err(&format!("owner store_promote must reject {id}"));
        assert!(err.contains("protected node"), "owner {id}: {err}");
    }

    // Agent caller also fails closed on `system:*` with `"protected node"`, and cannot even see
    // `store:owner_pin` under pure read visibility (matching missing-node format).
    let agent_ctx = make_promote_ctx(
        &router,
        "agent:alice-personal",
        stores_map,
        Some(personal_ts),
        None,
    );
    for id in ["system:maintenance", "system:host_seal_key", "system:custom"] {
        let err = invoke_promote_tool(
            &agent_ctx,
            "store_promote",
            json!({
                "from_store": "personal",
                "to_store": "team-a",
                "node_id": id,
                "preview_only": true,
            }),
        )
        .await
        .expect_err(&format!("agent store_promote must reject {id}"));
        assert!(err.contains("protected node"), "agent {id}: {err}");
    }
    let pin_err = invoke_promote_tool(
        &agent_ctx,
        "store_promote",
        json!({
            "from_store": "personal",
            "to_store": "team-a",
            "node_id": "store:owner_pin",
            "preview_only": true,
        }),
    )
    .await
    .expect_err("agent store_promote must reject store:owner_pin");
    assert!(pin_err.contains("not found"), "agent store:owner_pin: {pin_err}");

    assert_eq!(team_a.head_seq().unwrap(), a_before, "zero destination writes");
}
