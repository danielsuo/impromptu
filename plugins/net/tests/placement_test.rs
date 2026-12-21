use impromptu_core::emit::{EmitRouter, EmitStatus};
use impromptu_core::plugin::{
    EmitMsg,
    HelloParams,
    HelloReply,
    ShutdownParams,
    CORE_PLUGIN_RPC_VERSION,
    METHOD_EVENT_EMIT,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
};
use impromptu_core::rpc::{MethodSpec, RpcPeer, RpcRegistry, RPC_METHODS_METHOD};
use impromptu_core::{Func, Output};
use impromptu_net::{
    normalize_workspace_path, place_and_emit, redact_target_string, run_plugin_io_with_opts,
    select_host_target, HostEndpoint, HostPool, HostRoutingPolicy, NetEventsConfig,
    NetPlaceEmitParams, NetPlaceEmitResult, PlacementReason, PlacementRegistry, PlacementSnapshot,
    PlacementTarget, UnavailablePreferredPolicy, WorkspaceLeaseLock, WorkspaceLockTable,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::BufReader;

fn ep(
    id: &str,
    target: &str,
    labels: &[&str],
    active: u32,
    max: u32,
    healthy: bool,
    hb_ms: u64,
) -> HostEndpoint {
    HostEndpoint {
        host_id: id.into(),
        target: target.into(),
        labels: labels.iter().map(|s| (*s).to_string()).collect(),
        active_workers: active,
        max_workers: max,
        healthy,
        last_heartbeat_ms: hb_ms,
    }
}

#[test]
fn select_host_target_preferred_tag_affinity_and_deterministic_tie_break() {
    let mut pool = HostPool::new();
    pool.upsert(ep("h-b", "http://10.0.0.2:8080/spawn", &["gpu"], 1, 4, true, 10_000))
        .unwrap();
    pool.upsert(ep("h-a", "http://10.0.0.1:8080/spawn", &["gpu"], 1, 4, true, 10_000))
        .unwrap();
    pool.upsert(ep("h-pref-bad", "http://10.0.0.3:8080/spawn", &["gpu"], 0, 4, false, 10_000))
        .unwrap();
    pool.upsert(ep("h-pref-2", "http://10.0.0.4:8080/spawn", &["gpu"], 3, 4, true, 10_000))
        .unwrap();

    let mut prefs = BTreeMap::new();
    prefs.insert("gpu".into(), vec!["h-pref-bad".into(), "h-pref-2".into()]);
    let policy = HostRoutingPolicy {
        tag_preferred_hosts: prefs,
        when_preferred_unavailable: UnavailablePreferredPolicy::Refuse,
        stale_window_secs: 60,
    };

    // Skips unhealthy `h-pref-bad`, picks `h-pref-2`.
    let sel = select_host_target(&pool, &policy, &["gpu".into()], None, 15_000).unwrap();
    assert_eq!(sel.host_id, "h-pref-2");
    assert_eq!(sel.reason, PlacementReason::PreferredTagHost);
    assert_eq!(sel.matched_tag.as_deref(), Some("gpu"));

    // Untargeted call breaks equal load `(1, "h-a") < (1, "h-b")` deterministically.
    let tie = select_host_target(&pool, &policy, &[], None, 15_000).unwrap();
    assert_eq!(tie.host_id, "h-a");
    assert_eq!(tie.reason, PlacementReason::LeastLoadedFallback);
}

#[test]
fn select_host_target_refuse_vs_least_loaded_fallback_and_explicit_host() {
    let mut pool = HostPool::new();
    // Stale heartbeat (now=100_000, hb=1_000, stale=30s)
    pool.upsert(ep("h-pref", "http://10.0.0.1:8080/spawn", &["tpu"], 0, 4, true, 1_000))
        .unwrap();
    // At capacity (4/4)
    pool.upsert(ep("h-full", "http://10.0.0.2:8080/spawn", &["tpu"], 4, 4, true, 95_000))
        .unwrap();
    // Healthy fallback host without `tpu` label
    pool.upsert(ep("h-cpu", "http://10.0.0.3:8080/spawn", &["cpu"], 1, 8, true, 95_000))
        .unwrap();

    let mut prefs = BTreeMap::new();
    prefs.insert("tpu".into(), vec!["h-pref".into(), "h-full".into()]);

    let refuse_policy = HostRoutingPolicy {
        tag_preferred_hosts: prefs.clone(),
        when_preferred_unavailable: UnavailablePreferredPolicy::Refuse,
        stale_window_secs: 30,
    };
    let err = select_host_target(&pool, &refuse_policy, &["tpu".into()], None, 100_000).unwrap_err();
    assert!(err.contains("refuse"), "{err}");

    let fallback_policy = HostRoutingPolicy {
        tag_preferred_hosts: prefs,
        when_preferred_unavailable: UnavailablePreferredPolicy::LeastLoaded,
        stale_window_secs: 30,
    };
    let sel = select_host_target(&pool, &fallback_policy, &["tpu".into()], None, 100_000).unwrap();
    assert_eq!(sel.host_id, "h-cpu");
    assert_eq!(sel.reason, PlacementReason::LeastLoadedFallback);

    // Explicit pinned host fails closed when stale or unknown.
    let stale_err =
        select_host_target(&pool, &fallback_policy, &[], Some("h-pref"), 100_000).unwrap_err();
    assert!(stale_err.contains("stale"), "{stale_err}");
    let ok_explicit =
        select_host_target(&pool, &fallback_policy, &[], Some("h-cpu"), 100_000).unwrap();
    assert_eq!(ok_explicit.host_id, "h-cpu");
    assert_eq!(ok_explicit.reason, PlacementReason::ExplicitHost);
}

#[test]
fn redacts_credentials_from_snapshots_summaries_and_errors() {
    let secret_url = "https://alice:SuperSecretPass@gpu.internal:8443/spawn?token=sk-TopSecret999";
    let redacted = redact_target_string(secret_url);
    assert!(!redacted.contains("SuperSecretPass"), "{redacted}");
    assert!(!redacted.contains("sk-TopSecret999"), "{redacted}");
    assert!(redacted.contains("[REDACTED]"), "{redacted}");

    let mut pool = HostPool::new();
    for bad in [
        "http://127.0.0.1:8080/events extra",
        "unix:///tmp/a b.sock",
        "agent://my worker",
        "http://127.0.0.1:8080/\x07events",
        "stdio://   ",
    ] {
        assert!(PlacementTarget::parse(bad).is_err(), "expected whitespace/ctl rejection for {bad:?}");
    }
    assert!(PlacementTarget::parse("stdio://ssh -T -o BatchMode=yes -- host imp").is_ok());
    pool.upsert(ep("h-sec", secret_url, &["sec"], 0, 2, true, 10_000)).unwrap();
    for h in pool.redacted_hosts() {
        assert!(!h.target.contains("SuperSecretPass"), "{h:?}");
        assert!(!h.target.contains("sk-TopSecret999"), "{h:?}");
    }

    let sel = select_host_target(&pool, &HostRoutingPolicy::default(), &[], None, 10_000).unwrap();
    assert!(!sel.target_redacted.contains("SuperSecretPass"), "{sel:?}");
    assert!(!sel.target_redacted.contains("sk-TopSecret999"), "{sel:?}");

    // Prose containing `@` after whitespace must not corrupt authority or email.
    let prose = "connect http://host-a:8080 failed for alice@example.com";
    assert_eq!(redact_target_string(prose), prose);

    // Non-HTTP schemes, multiple URLs, `#fragment`, and trailing prose stay delimited.
    let multi = "ws://bob:secret@relay:9000/ws?token=abc&keep=1#frag and https://carol:pw@h2/p?api_key=xyz, retry";
    let multi_redacted = redact_target_string(multi);
    assert_eq!(
        multi_redacted,
        "ws://[REDACTED]@relay:9000/ws?token=[REDACTED]&keep=1#frag and https://[REDACTED]@h2/p?api_key=[REDACTED], retry"
    );
}

#[test]
fn workspace_lease_lock_normalizes_paths_enforces_conflicts_renews_and_expires() {
    let mut table = WorkspaceLockTable::default();
    let l1 = table
        .acquire("host-a", "/tmp//ws/./repo/../repo/", "worker-1", 5_000, 1_000)
        .unwrap();
    assert_eq!(l1.workspace_path, "/tmp/ws/repo");

    // Different formatting of the same path on the same host conflicts for another holder.
    let conflict = table
        .acquire("host-a", "/tmp/ws/repo", "worker-2", 5_000, 2_000)
        .unwrap_err();
    assert!(conflict.contains("conflict"), "{conflict}");

    // Same path on a distinct host does NOT conflict.
    let other_host = table.acquire("host-b", "/tmp/ws/repo", "worker-2", 5_000, 2_000).unwrap();
    assert_eq!(other_host.host_id, "host-b");

    // Same holder can renew reentrantly.
    let renewed = table.acquire("host-a", "/tmp/ws/repo", "worker-1", 10_000, 3_000).unwrap();
    assert_eq!(renewed.lease_token, l1.lease_token);
    assert_eq!(renewed.expires_at_ms, 13_000);

    // Non-holder or mismatched lease_token cannot release.
    assert!(table
        .release("host-a", "/tmp/ws/repo", "worker-2", None, 4_000)
        .is_err());
    assert!(table
        .release("host-a", "/tmp/ws/repo", "worker-1", Some("wrong-tok"), 4_000)
        .is_err());

    // After TTL expiry, worker-2 can acquire cleanly.
    let takeover = table.acquire("host-a", "/tmp/ws/repo", "worker-2", 5_000, 13_000).unwrap();
    assert_eq!(takeover.holder_id, "worker-2");
    assert!(table
        .release("host-a", "/tmp/ws/repo", "worker-2", Some(&takeover.lease_token), 14_000)
        .unwrap());

    // Local symlink normalization collides on `host_id == "local"`.
    let td = tempfile::tempdir().unwrap();
    let real_dir = td.path().join("real_ws");
    let link_dir = td.path().join("link_ws");
    std::fs::create_dir_all(&real_dir).unwrap();
    std::os::unix::fs::symlink(&real_dir, &link_dir).unwrap();
    let p_real = normalize_workspace_path("local", &real_dir.display().to_string()).unwrap();
    let p_link = normalize_workspace_path("local", &link_dir.display().to_string()).unwrap();
    assert_eq!(p_real, p_link);
}

#[tokio::test]
async fn place_and_emit_with_emit_router_and_raii_cleanup() {
    let calls = Arc::new(AtomicUsize::new(0));
    let router = EmitRouter::default();
    {
        let calls = calls.clone();
        router.register(
            "http",
            Func::on("emit.http", std::iter::empty::<&str>(), move |_inp, _| {
                let calls = calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(Output::default())
                }
            }),
        );
    }
    let reg = PlacementRegistry::new();
    reg.upsert_host(ep("h1", "http://127.0.0.1:9001/events", &["build"], 0, 2, true, 1_000), 1_000)
        .unwrap();

    // Pre-hold workspace lock from another actor -> place_and_emit must fail closed without emitting!
    reg.acquire_workspace_lock("h1", "/work/repo", "other-agent", 60_000, 1_000).unwrap();
    let blocked = place_and_emit(
        &router,
        &reg,
        &NetPlaceEmitParams {
            tags: vec!["build".into()],
            workspace_path: Some("/work/repo/".into()),
            holder_id: Some("w-new".into()),
            kind: "external".into(),
            payload: json!({"msg": "blocked"}),
            now_ms: Some(1_100),
            ..Default::default()
        },
        0,
        None,
        None,
    )
    .await
    .unwrap_err();
    assert!(blocked.contains("conflict"), "{blocked}");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(reg.snapshot(1_100).hosts[0].active_workers, 0);

    // Release external lock -> live place_and_emit succeeds and releases its RAII reservation & lease.
    reg.release_workspace_lock("h1", "/work/repo", "other-agent", None, 1_100).unwrap();
    let ok = place_and_emit(
        &router,
        &reg,
        &NetPlaceEmitParams {
            tags: vec!["build".into()],
            workspace_path: Some("/work/repo".into()),
            holder_id: Some("w-new".into()),
            kind: "external".into(),
            payload: json!({"msg": "hi"}),
            now_ms: Some(1_200),
            ..Default::default()
        },
        0,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(ok.placement.host_id, "h1");
    assert!(ok.lease_acquired);
    assert_eq!(ok.receipts.len(), 1);
    assert_eq!(ok.receipts[0].status, EmitStatus::Sent);
    assert_eq!(ok.receipts[0].target, "http://127.0.0.1:9001/events");
    let snap = reg.snapshot(1_200);
    assert_eq!(snap.hosts[0].active_workers, 0);
    assert!(snap.locks.is_empty());

    // Failing emit also cleans up RAII guard & lease.
    let fail_router = EmitRouter::default();
    fail_router.register(
        "http",
        Func::on("emit.http", std::iter::empty::<&str>(), |_inp, _| async move {
            Err("simulated remote emit error".into())
        }),
    );
    let err = place_and_emit(
        &fail_router,
        &reg,
        &NetPlaceEmitParams {
            tags: vec!["build".into()],
            workspace_path: Some("/work/repo".into()),
            holder_id: Some("w-fail".into()),
            kind: "external".into(),
            payload: json!({"msg": "fail"}),
            now_ms: Some(1_300),
            ..Default::default()
        },
        0,
        None,
        None,
    )
    .await
    .unwrap_err();
    assert!(err.contains("simulated remote emit error"), "{err}");
    let snap2 = reg.snapshot(1_300);
    assert_eq!(snap2.hosts[0].active_workers, 0);
    assert!(snap2.locks.is_empty());
}

#[tokio::test]
async fn oop_rpc_host_heartbeat_placement_policy_workspace_lock_and_place_emit() {
    let (client_in, plugin_in) = tokio::io::duplex(64 * 1024);
    let (plugin_out, client_out) = tokio::io::duplex(64 * 1024);
    let task = tokio::spawn(async move {
        run_plugin_io_with_opts(plugin_in, plugin_out, NetEventsConfig::default(), None, true).await
    });

    let emitted = Arc::new(Mutex::new(Vec::<EmitMsg>::new()));
    let emitted_cb = emitted.clone();
    let mut reg = RpcRegistry::new();
    reg.register_notify(METHOD_EVENT_EMIT, move |msg: EmitMsg| {
        let emitted_cb = emitted_cb.clone();
        async move {
            emitted_cb.lock().unwrap().push(msg);
            Ok(())
        }
    })
    .unwrap();
    let peer = RpcPeer::spawn(BufReader::new(client_out), client_in, reg);

    let hello: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "lead".into(),
                runtime_id: 1,
                granted: vec!["events.emit".into()],
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(hello.name.as_deref(), Some("net"));

    let methods: Vec<MethodSpec> = peer.call_typed(RPC_METHODS_METHOD, &(), None, None).await.unwrap();
    for expected in [
        "net/host_heartbeat",
        "net/placement_policy",
        "net/placement_snapshot",
        "net/workspace_lock",
        "net/workspace_unlock",
        "net/place_emit",
    ] {
        assert!(methods.iter().any(|m| m.method == expected), "missing {expected}");
    }

    let saved: HostEndpoint = peer
        .call_typed(
            "net/host_heartbeat",
            &ep("local-box", "local", &["fast"], 0, 4, true, 0),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(saved.host_id, "local-box");

    let mut prefs = BTreeMap::new();
    prefs.insert("fast".into(), vec!["local-box".into()]);
    let _: HostRoutingPolicy = peer
        .call_typed(
            "net/placement_policy",
            &HostRoutingPolicy {
                tag_preferred_hosts: prefs,
                when_preferred_unavailable: UnavailablePreferredPolicy::Refuse,
                stale_window_secs: 60,
            },
            None,
            None,
        )
        .await
        .unwrap();

    // Explicit workspace lock + unlock over RPC.
    let lock: WorkspaceLeaseLock = peer
        .call_typed(
            "net/workspace_lock",
            &json!({ "host_id": "local-box", "workspace_path": "/tmp/ws/", "holder_id": "h1" }),
            None,
            None,
        )
        .await
        .unwrap();
    let unlocked: Value = peer
        .call_typed(
            "net/workspace_unlock",
            &json!({
                "host_id": "local-box",
                "workspace_path": "/tmp/ws",
                "holder_id": "h1",
                "lease_token": lock.lease_token,
            }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(unlocked["released"], true);

    // Dry-run placement preview.
    let dry: NetPlaceEmitResult = peer
        .call_typed(
            "net/place_emit",
            &NetPlaceEmitParams {
                tags: vec!["fast".into()],
                dry_run: true,
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(dry.placement.host_id, "local-box");
    assert!(!dry.lease_acquired);
    assert!(dry.receipts.is_empty());

    // Live placed emit on `local-box` via `METHOD_EVENT_EMIT`.
    let live: NetPlaceEmitResult = peer
        .call_typed(
            "net/place_emit",
            &NetPlaceEmitParams {
                tags: vec!["fast".into()],
                workspace_path: Some("/tmp/ws".into()),
                holder_id: Some("w1".into()),
                kind: "external".into(),
                payload: json!({"msg": "run"}),
                priority: 3,
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(live.lease_acquired);
    assert_eq!(live.receipts.len(), 1);
    assert_eq!(live.receipts[0].status, EmitStatus::Queued);
    assert_eq!(live.receipts[0].target, "self");
    {
        let msgs = emitted.lock().unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].kind, "external");
        assert_eq!(msgs[0].payload, json!({"msg": "run"}));
        assert_eq!(msgs[0].priority, 3);
    }

    // Live placed emit targeting a custom scheme URI (`PlacementTarget::Uri`) via notify-only `METHOD_EVENT_EMIT`.
    let _: HostEndpoint = peer
        .call_typed(
            "net/host_heartbeat",
            &ep("uri-box", "agent://worker-1", &["remote"], 0, 2, true, 0),
            None,
            None,
        )
        .await
        .unwrap();
    let uri_live: NetPlaceEmitResult = peer
        .call_typed(
            "net/place_emit",
            &NetPlaceEmitParams {
                explicit_host: Some("uri-box".into()),
                kind: "external".into(),
                payload: json!({"msg": "uri-run"}),
                priority: 2,
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(uri_live.placement.host_id, "uri-box");
    assert_eq!(uri_live.receipts.len(), 1);
    assert_eq!(uri_live.receipts[0].status, EmitStatus::Sent);
    assert_eq!(uri_live.receipts[0].target, "agent://worker-1");
    {
        let msgs = emitted.lock().unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[1].kind, "external");
        assert_eq!(msgs[1].payload, json!({"msg": "uri-run"}));
        assert_eq!(msgs[1].targets, vec!["agent://worker-1"]);
    }

    let snap: PlacementSnapshot =
        peer.call_typed("net/placement_snapshot", &json!({}), None, None).await.unwrap();
    assert_eq!(snap.hosts[0].active_workers, 0);
    assert!(snap.locks.is_empty());

    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams { reason: "test_done".into() }).unwrap(),
    )
    .await
    .unwrap();
    drop(peer);
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn unlabeled_emits_collide_and_caller_owned_or_synthetic_locks_are_preserved() {
    let reg = PlacementRegistry::new();
    reg.upsert_host(ep("h1", "http://127.0.0.1:9001/events", &["build"], 0, 4, true, 1_000), 1_000)
        .unwrap();
    reg.upsert_host(ep("h2", "http://127.0.0.1:9002/events", &["cpu"], 0, 4, true, 1_000), 1_000)
        .unwrap();

    // 1. Two concurrent unlabeled (`holder_id: ""`) reservations on same workspace must conflict.
    let (_s1, mut g1) =
        reg.reserve_placement(&["build".into()], None, Some("/work/ws"), "", 60_000, 1_100).unwrap();
    assert!(g1.owns_lease());
    let conflict = reg
        .reserve_placement(&["build".into()], None, Some("/work/ws/"), "   ", 60_000, 1_200)
        .err()
        .expect("unlabeled concurrent emit must conflict");
    assert!(conflict.contains("conflict"), "{conflict}");
    g1.release_now();

    // 2. Synthetic-clock lock on `h2` must NOT be pruned when a guard on `h1` drops!
    reg.acquire_workspace_lock("h2", "/syn/ws", "syn-holder", 5_000, 1_000).unwrap();

    // 3. Pre-existing caller-owned lock on `h1` must NOT be released when caller runs `place_and_emit`.
    let caller_lock =
        reg.acquire_workspace_lock("h1", "/work/ws", "worker-a", 60_000, 1_300).unwrap();
    let router = EmitRouter::default();
    router.register(
        "http",
        Func::on("emit.http", std::iter::empty::<&str>(), |_inp, _| async move {
            Ok(Output::default())
        }),
    );
    let res = place_and_emit(
        &router,
        &reg,
        &NetPlaceEmitParams {
            tags: vec!["build".into()],
            workspace_path: Some("/work/ws".into()),
            holder_id: Some("worker-a".into()),
            kind: "external".into(),
            payload: json!({"msg": "work"}),
            now_ms: Some(1_400),
            ..Default::default()
        },
        0,
        None,
        None,
    )
    .await
    .unwrap();
    assert!(!res.lease_acquired, "pre-existing caller lock should not report newly acquired");
    assert_eq!(res.lease.as_ref().unwrap().lease_token, caller_lock.lease_token);

    // Check at synthetic `now_ms = 2_000`: BOTH `worker-a` pre-existing lock AND `syn-holder` synthetic lock remain!
    let snap = reg.snapshot(2_000);
    assert_eq!(snap.locks.len(), 2, "{snap:?}");
    assert!(snap.locks.iter().any(|l| l.holder_id == "worker-a"));
    assert!(snap.locks.iter().any(|l| l.holder_id == "syn-holder"));
}
