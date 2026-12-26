//! Contract tests for the zero-SQLite, zero-clap default-feature `impromptu_store` wire client.

use impromptu_store::{
    canonical_store_path_str, resolve_shared_store_lock_path, resolve_shared_store_pid_path,
    resolve_shared_store_socket_path, resolve_ui_discovery_path, store_methods, CommitOp,
    ScratchCommitRequest, Store, StoreTarget, METHOD_STORE_SIMULATE_SCRATCH,
};
use serde_json::json;
use std::path::Path;

#[test]
fn store_methods_advertise_simulate_scratch_and_noop_store_validates_inputs() {
    let methods = store_methods();
    assert!(
        methods
            .iter()
            .any(|m| m.method == METHOD_STORE_SIMULATE_SCRATCH),
        "store_methods() must advertise {METHOD_STORE_SIMULATE_SCRATCH}"
    );

    let noop = Store::noop();
    assert_eq!(noop.head_seq().unwrap(), 0);
    assert!(noop.node_get("missing-1").unwrap().is_none());
    let empty_id_err = noop.node_get(" ").unwrap_err();
    assert!(empty_id_err.contains("empty") || empty_id_err.contains("node"));

    let ok = noop
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("n1".into()),
                tags: vec!["note".into()],
                owner: "agent".into(),
                body: json!({ "text": "hello" }),
            }],
        )
        .unwrap();
    assert!(ok.nodes.is_empty());

    assert!(noop
        .simulate_scratch(&[], &ScratchCommitRequest::default())
        .is_err());
}

#[test]
fn daemon_and_discovery_path_helpers_respect_sun_path_and_uri_targets() {
    let db = Path::new("/tmp/short_store.db");
    let sock = resolve_shared_store_socket_path(db);
    assert!(sock.to_string_lossy().len() <= 104);
    assert!(resolve_shared_store_pid_path(&sock)
        .to_string_lossy()
        .ends_with(".pid"));
    assert!(resolve_shared_store_lock_path(&sock)
        .to_string_lossy()
        .ends_with(".lock"));
    assert!(resolve_ui_discovery_path(db)
        .to_string_lossy()
        .ends_with(".ui.json"));

    let long_dir = format!("/tmp/{}/store.db", "a".repeat(120));
    let hashed_sock = resolve_shared_store_socket_path(Path::new(&long_dir));
    assert!(hashed_sock.to_string_lossy().len() <= 104);
    assert!(hashed_sock
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("imp-store-"));

    assert_eq!(
        canonical_store_path_str(Path::new("custom://proj/inst/db")),
        "custom://proj/inst/db"
    );
    assert_eq!(
        impromptu_store::resolve_store_sidecar_path(Path::new("/tmp/store.db"), "traces.db"),
        Path::new("/tmp/traces.db")
    );
    let side_a = impromptu_store::resolve_store_sidecar_path(
        Path::new("postgres://alice:pw_a@db.example.com:5432/app?sslmode=verify-full&sslrootcert=/etc/ca.crt"),
        "traces.db",
    );
    let side_b = impromptu_store::resolve_store_sidecar_path(
        Path::new("postgres://alice:pw_b@db.example.com:5432/app?sslmode=verify-full&sslrootcert=/etc/ca.crt"),
        "traces.db",
    );
    let side_other = impromptu_store::resolve_store_sidecar_path(
        Path::new("postgres://alice:pw_a@db.example.com:5433/other?sslmode=require"),
        "traces.db",
    );
    assert_eq!(side_a, side_b);
    assert_ne!(side_a, side_other);
    let side_s = side_a.to_string_lossy();
    assert!(!side_s.contains("pw_a") && !side_s.contains("postgres:"), "{side_s}");
    assert!(side_s.contains("remote-stores") && side_a.ends_with("traces.db"), "{side_s}");
    assert_eq!(StoreTarget::parse("memory").unwrap(), StoreTarget::Memory);
    assert!(matches!(
        StoreTarget::parse("custom://proj/inst/db").unwrap(),
        StoreTarget::Uri(_)
    ));
}

#[tokio::test]
async fn commit_hooks_before_veto_cas_overlay_after_nest_depth_sync_and_cursor_replay() {
    use impromptu_core::{Func, Output};
    use impromptu_store::{
        in_memory_store, Caller, CommitError, CommitResult, Handle, MemoryBackend, Precondition,
        StoreBackend, StoreRead, StoreReadResult, StoreSubscription, TableSchema,
        DEFAULT_MAX_COMMIT_DEPTH, EVENT_STORE_COMMIT_AFTER, EVENT_STORE_COMMIT_BEFORE,
        MAX_DISTRIBUTED_BEFORE_RETRIES,
    };
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    };

    let backend = Arc::new(MemoryBackend::new());
    let store = Store::from_backend(backend.clone());
    let owner = Caller::human("owner").unwrap();
    let worker = Caller::new("agent:w1");

    // 1. Priority-ordered `.before`: earlier func reads `node:gate` + exact edge + `<rule_key>`,
    //    writes `state_patch` (overlay visible to later `.before` func), and vetoes `veto: true`.
    store
        .mutate_hook_context(|ctx| {
            let mut first = Func::on(
                "rule_counter",
                [EVENT_STORE_COMMIT_BEFORE],
                |inp, state| async move {
                    let st = state.expect("before hook must receive read-recording StateFn");
                    let ops: Vec<CommitOp> =
                        serde_json::from_value(inp.event.payload["ops"].clone())
                            .map_err(|e| e.to_string())?;
                    let dominated_by_veto = ops.iter().any(|op| {
                        matches!(op, CommitOp::PutNode { body, .. } if body["veto"] == json!(true))
                    });
                    if dominated_by_veto {
                        return Err("blocked by rule_counter".into());
                    }
                    let _gate = st("node:gate".into()).await?;
                    let _edge = st("edges?src=n-1&dst=agent:w1&kind=assigned".into()).await?;
                    let prev = st("commits".into())
                        .await?
                        .and_then(|v| v.get("n").and_then(|x| x.as_u64()))
                        .unwrap_or(0);
                    let mut out = Output::default();
                    out.state_patch
                        .insert("commits".into(), Some(json!({ "n": prev + 1 })));
                    Ok(out)
                },
            );
            first.priority = 10;
            ctx.func(first);

            let mut second = Func::on(
                "overlay_observer",
                [EVENT_STORE_COMMIT_BEFORE],
                |_inp, state| async move {
                    let st = state.expect("overlay StateFn");
                    let seen = st("commits".into())
                        .await?
                        .and_then(|v| v.get("n").and_then(|x| x.as_u64()))
                        .unwrap_or(0);
                    assert!(
                        seen >= 1,
                        "later .before func must observe earlier state_patch"
                    );
                    let mut out = Output::default();
                    out.state_patch
                        .insert("last_seen".into(), Some(json!({ "n": seen })));
                    Ok(out)
                },
            );
            second.priority = 20;
            ctx.func(second);
            Ok(())
        })
        .unwrap();

    // Veto aborts transaction without writing nodes, state_patch, or events.
    let veto = store
        .commit_async_as(
            &worker,
            &[],
            &[CommitOp::PutNode {
                id: Some("bad-1".into()),
                tags: vec!["task".into()],
                owner: worker.principal.clone(),
                body: json!({ "veto": true }),
            }],
        )
        .await
        .unwrap_err();
    assert!(
        matches!(
            &veto,
            CommitError::Vetoed { func, reason }
                if func == "rule_counter" && reason.contains("blocked by rule_counter")
        ),
        "expected Vetoed, got {veto:?}"
    );
    assert!(store.node_get("bad-1").unwrap().is_none());
    assert!(store.node_get("state:store:commits").unwrap().is_none());
    assert_eq!(store.head_seq().unwrap(), 0);

    // Allowed commit folds `state_patch` atomically into `state:swarm:*` (`owner = "store"`).
    let res = store
        .commit_async_as(
            &worker,
            &[],
            &[CommitOp::PutNode {
                id: Some("n-1".into()),
                tags: vec!["Task".into(), "task".into(), "p1".into()],
                owner: worker.principal.clone(),
                body: json!({ "title": "ship wave 2" }),
            }],
        )
        .await
        .unwrap();
    assert_eq!(res.nodes[0].tags, vec!["p1", "task"]);
    let counter = store.node_get("state:store:commits").unwrap().unwrap();
    assert_eq!(counter.owner, "store");
    assert_eq!(counter.tags, vec!["state"]);
    assert_eq!(counter.body["n"], json!(1));
    assert_eq!(
        store
            .node_get("state:store:last_seen")
            .unwrap()
            .unwrap()
            .body["n"],
        json!(1)
    );

    // 2. `.after` runs with commit gate released (nested `commit_async_as` succeeds without
    //    deadlock), advances `after_cursor` monotonically without emitting events, and replays
    //    unapplied `events.seq > after_cursor` after simulated crash.
    let seen_after = Arc::new(Mutex::new(Vec::<(u64, String)>::new()));
    let seen_clone = Arc::clone(&seen_after);
    let store_for_after = store.clone();
    store
        .mutate_hook_context(|ctx| {
            ctx.func(Func::on(
                "audit_after",
                [EVENT_STORE_COMMIT_AFTER],
                move |inp, _state| {
                    let seen = Arc::clone(&seen_clone);
                    let st = store_for_after.clone();
                    async move {
                        let seq = inp.event.payload["seq"].as_u64().unwrap_or(0);
                        let target = inp.event.payload["target"]
                            .as_str()
                            .unwrap_or_default()
                            .to_string();
                        seen.lock().unwrap().push((seq, target.clone()));
                        if target == "trigger-nested" {
                            st.commit_async_as(
                                &Caller::new("agent:audit"),
                                &[],
                                &[CommitOp::PutNode {
                                    id: Some("nested-child".into()),
                                    tags: vec!["audit".into()],
                                    owner: "agent:audit".into(),
                                    body: json!({ "from_seq": seq }),
                                }],
                            )
                            .await
                            .map_err(|e| e.to_string())?;
                        }
                        Ok(Output::default())
                    }
                },
            ));
            Ok(())
        })
        .unwrap();

    store
        .commit_async_as(
            &owner,
            &[],
            &[CommitOp::PutNode {
                id: Some("trigger-nested".into()),
                tags: vec!["task".into()],
                owner: owner.principal.clone(),
                body: json!({}),
            }],
        )
        .await
        .unwrap();
    assert!(store.node_get("nested-child").unwrap().is_some());
    let head = store.head_seq().unwrap();
    assert_eq!(store.after_cursor().unwrap(), head);
    // Monotonic `advance_after_cursor` never regresses and emits zero `StoreEvent`s.
    assert_eq!(store.advance_after_cursor(1).unwrap(), head);
    assert_eq!(store.after_cursor().unwrap(), head);
    assert_eq!(store.head_seq().unwrap(), head);

    // Sync `commit_as` on a hooked Store never panics on current-thread, plain thread, or
    // multi-thread Tokio runtimes.
    store
        .commit_as(
            &worker,
            &[],
            &[CommitOp::PutNode {
                id: Some("sync-current".into()),
                tags: vec!["note".into()],
                owner: worker.principal.clone(),
                body: json!({}),
            }],
        )
        .unwrap();
    let s_plain = store.clone();
    std::thread::spawn(move || {
        s_plain
            .commit_as(
                &Caller::new("agent:w1"),
                &[],
                &[CommitOp::PutNode {
                    id: Some("sync-plain".into()),
                    tags: vec!["note".into()],
                    owner: "agent:w1".into(),
                    body: json!({}),
                }],
            )
            .unwrap();
    })
    .join()
    .unwrap();
    let s_mt = store.clone();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            s_mt.commit_as(
                &Caller::new("agent:w1"),
                &[],
                &[CommitOp::PutNode {
                    id: Some("sync-mt".into()),
                    tags: vec!["note".into()],
                    owner: "agent:w1".into(),
                    body: json!({}),
                }],
            )
            .unwrap();
        });
    })
    .join()
    .unwrap();
    assert_eq!(store.after_cursor().unwrap(), store.head_seq().unwrap());

    // Simulate process crash after backend commit but before `.after` cursor advance: write two
    // events directly to `backend`, re-attach a fresh hooked Store, and replay.
    let pre_crash_cursor = backend.after_cursor().unwrap();
    backend
        .commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("crash-1".into()),
                    tags: vec!["note".into()],
                    owner: "human:owner".into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("crash-2".into()),
                    tags: vec!["note".into()],
                    owner: "human:owner".into(),
                    body: json!({}),
                },
            ],
        )
        .unwrap();
    assert_eq!(backend.after_cursor().unwrap(), pre_crash_cursor);
    let recovered = Store::from_backend(backend.clone());
    let replayed_targets = Arc::new(Mutex::new(Vec::<String>::new()));
    let rt_clone = Arc::clone(&replayed_targets);
    recovered
        .mutate_hook_context(|ctx| {
            ctx.func(Func::on(
                "recover_after",
                [EVENT_STORE_COMMIT_AFTER],
                move |inp, _| {
                    let out = Arc::clone(&rt_clone);
                    async move {
                        if let Some(t) = inp.event.payload["target"].as_str() {
                            out.lock().unwrap().push(t.to_string());
                        }
                        Ok(Output::default())
                    }
                },
            ));
            Ok(())
        })
        .unwrap();
    let replayed = recovered.replay_after_cursor().await.unwrap();
    assert_eq!(replayed, 2);
    assert_eq!(
        *replayed_targets.lock().unwrap(),
        vec!["crash-1".to_string(), "crash-2".to_string()]
    );
    assert_eq!(
        recovered.after_cursor().unwrap(),
        recovered.head_seq().unwrap()
    );
    assert_eq!(recovered.replay_after_cursor().await.unwrap(), 0);

    // 3. Bounded cascade depth: runaway `.after -> commit` aborts with `DepthExceeded { max: 16 }`.
    let loop_store = in_memory_store();
    let depth_err = Arc::new(Mutex::new(None::<CommitError>));
    let depth_err_c = Arc::clone(&depth_err);
    let ls = loop_store.clone();
    loop_store
        .mutate_hook_context(|ctx| {
            assert_eq!(ctx.max_event_depth, DEFAULT_MAX_COMMIT_DEPTH);
            ctx.func(Func::on(
                "infinite_cascade",
                [EVENT_STORE_COMMIT_AFTER],
                move |inp, _| {
                    let ls = ls.clone();
                    let slot = Arc::clone(&depth_err_c);
                    async move {
                        let seq = inp.event.payload["seq"].as_u64().unwrap_or(0);
                        if let Err(e) = ls
                            .commit_async_as(
                                &Caller::new("agent:loop"),
                                &[],
                                &[CommitOp::PutNode {
                                    id: Some(format!("loop-{seq}")),
                                    tags: vec!["loop".into()],
                                    owner: "agent:loop".into(),
                                    body: json!({}),
                                }],
                            )
                            .await
                        {
                            *slot.lock().unwrap() = Some(e);
                        }
                        Ok(Output::default())
                    }
                },
            ));
            Ok(())
        })
        .unwrap();
    loop_store
        .commit_async_as(
            &owner,
            &[],
            &[CommitOp::PutNode {
                id: Some("loop-seed".into()),
                tags: vec!["loop".into()],
                owner: owner.principal.clone(),
                body: json!({}),
            }],
        )
        .await
        .unwrap();
    let caught = depth_err.lock().unwrap().take();
    assert!(
        matches!(
            caught,
            Some(CommitError::DepthExceeded { depth, max })
                if depth >= DEFAULT_MAX_COMMIT_DEPTH && max == DEFAULT_MAX_COMMIT_DEPTH
        ),
        "expected DepthExceeded(max={DEFAULT_MAX_COMMIT_DEPTH}), got {caught:?}"
    );

    // 4. Distributed multi-writer backend runs `.before` lock-free and retries <= 3 times on
    //    recorded-precondition CAS contention, then fails with `PreconditionFailed` when exceeded.
    struct ContendedDistributed {
        inner: MemoryBackend,
        inject_conflicts: AtomicUsize,
        commit_calls: AtomicUsize,
    }
    impl StoreBackend for ContendedDistributed {
        fn read(&self, q: StoreRead) -> Result<StoreReadResult, String> {
            self.inner.read(q)
        }
        fn commit(
            &self,
            pre: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<CommitResult, CommitError> {
            self.commit_calls.fetch_add(1, Ordering::SeqCst);
            let rem = self.inject_conflicts.load(Ordering::SeqCst);
            if rem > 0 {
                self.inject_conflicts.fetch_sub(1, Ordering::SeqCst);
                let _ = self.inner.commit(
                    &[],
                    &[CommitOp::PutNode {
                        id: Some("shared".into()),
                        tags: vec!["lock".into()],
                        owner: "human:owner".into(),
                        body: json!({ "bump": rem }),
                    }],
                );
            }
            self.inner.commit(pre, ops)
        }
        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
        fn ensure_table(&self, spec: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(spec)
        }
        fn now_ms(&self) -> i64 {
            self.inner.now_ms()
        }
        fn is_distributed(&self) -> bool {
            true
        }
        fn advance_after_cursor(&self, seq: u64) -> Result<u64, String> {
            self.inner.advance_after_cursor(seq)
        }
    }

    let dist_backend = Arc::new(ContendedDistributed {
        inner: MemoryBackend::new(),
        inject_conflicts: AtomicUsize::new(2),
        commit_calls: AtomicUsize::new(0),
    });
    let dist_store = Store::from_backend(dist_backend.clone());
    dist_store
        .mutate_hook_context(|ctx| {
            ctx.func(Func::on(
                "cas_reader",
                [EVENT_STORE_COMMIT_BEFORE],
                |_inp, state| async move {
                    let st = state.unwrap();
                    let v = st("node:shared".into())
                        .await?
                        .and_then(|n| n.get("version").and_then(|x| x.as_u64()))
                        .unwrap_or(0);
                    let mut out = Output::default();
                    out.state_patch
                        .insert("observed_shared_v".into(), Some(json!({ "v": v })));
                    Ok(out)
                },
            ));
            Ok(())
        })
        .unwrap();
    // 2 conflicts -> succeeds on attempt 3 (`MAX_DISTRIBUTED_BEFORE_RETRIES == 3`).
    dist_store
        .commit_async_as(
            &worker,
            &[],
            &[CommitOp::PutNode {
                id: Some("d-ok".into()),
                tags: vec!["task".into()],
                owner: worker.principal.clone(),
                body: json!({}),
            }],
        )
        .await
        .unwrap();
    assert_eq!(
        dist_backend.commit_calls.load(Ordering::SeqCst),
        MAX_DISTRIBUTED_BEFORE_RETRIES
    );
    assert_eq!(
        dist_store
            .node_get("state:store:observed_shared_v")
            .unwrap()
            .unwrap()
            .body["v"],
        json!(2)
    );

    // 3 consecutive conflicts -> exhausts `MAX_DISTRIBUTED_BEFORE_RETRIES` with PreconditionFailed.
    dist_backend.commit_calls.store(0, Ordering::SeqCst);
    dist_backend
        .inject_conflicts
        .store(MAX_DISTRIBUTED_BEFORE_RETRIES, Ordering::SeqCst);
    let exhausted = dist_store
        .commit_async_as(
            &worker,
            &[],
            &[CommitOp::PutNode {
                id: Some("d-fail".into()),
                tags: vec!["task".into()],
                owner: worker.principal.clone(),
                body: json!({}),
            }],
        )
        .await
        .unwrap_err();
    assert!(matches!(exhausted, CommitError::PreconditionFailed(_)));
    assert_eq!(
        dist_backend.commit_calls.load(Ordering::SeqCst),
        MAX_DISTRIBUTED_BEFORE_RETRIES
    );
}

#[test]
fn caller_new_and_from_external_never_yield_reserved_store_principal() {
    use impromptu_store::{Caller, CommitError, MemoryBackend};
    // Structural P0 guard: `Caller::new` on any untrusted string never produces internal `"store"`.
    for raw in ["store", " store ", "\tstore\n"] {
        let c = Caller::new(raw);
        assert_eq!(c.principal, "agent:store", "raw={raw:?}");
        assert!(!impromptu_store::is_store_principal(&c.principal));
    }
    assert!(impromptu_store::is_store_principal(
        &Caller::store().principal
    ));

    // `Caller::new("store")` cannot bypass `ProtectedWrites` or `state:swarm:*` on hooked Store.
    let store = Store::from_backend(std::sync::Arc::new(MemoryBackend::new()));
    let untrusted = Caller::new("store");
    let err = store
        .commit_as(
            &untrusted,
            &[],
            &[CommitOp::PutNode {
                id: Some("state:swarm:pwn".into()),
                tags: vec!["state".into()],
                owner: untrusted.principal.clone(),
                body: json!({"pwn": true}),
            }],
        )
        .unwrap_err();
    assert!(
        matches!(err, CommitError::PermissionDenied(_)),
        "got {err:?}"
    );

    // `Caller::from_external` explicitly rejects `"store"` with permission denied.
    for forbidden in ["store", " store "] {
        let e = Caller::from_external(forbidden).unwrap_err();
        assert!(
            e.starts_with(impromptu_store::PERMISSION_DENIED_PREFIX),
            "got {e}"
        );
    }
    assert_eq!(
        Caller::from_external("alice").unwrap().principal,
        "agent:alice"
    );
    assert_eq!(
        Caller::from_external("agent:bob").unwrap().principal,
        "agent:bob"
    );
    assert_eq!(
        Caller::from_external("human:owner").unwrap().principal,
        "human:owner"
    );
    assert!(Caller::from_external("human").is_err());
    assert!(Caller::from_external("role:owner").is_err());
}

#[test]
fn hmac_rfc4231_and_write_admin_token_file_o_excl_hardening() {
    // RFC 4231 Test Case 2: Key = "Jefe", Data = "what do ya want for nothing?"
    let mac = impromptu_store::hmac_sha256(b"Jefe", &[b"what do ya ", b"want for nothing?"]);
    let expected: [u8; 32] = [
        0x5b, 0xdc, 0xc1, 0x46, 0xbf, 0x60, 0x75, 0x4e, 0x6a, 0x04, 0x24, 0x26, 0x08, 0x95, 0x75,
        0xc7, 0x5a, 0x00, 0x3f, 0x08, 0x9d, 0x27, 0x39, 0x83, 0x9d, 0xec, 0x58, 0xb9, 0x64, 0xec,
        0x38, 0x43,
    ];
    assert_eq!(mac, expected);

    // `write_admin_token_file` creates a fresh 0600 file via random-suffixed `create_new(true)`,
    // ignoring any pre-placed predictable `token.tmp.<pid>` symlink/decoy and leaving no tmp file.
    let dir = tempfile::tempdir().unwrap();
    let victim = dir.path().join("victim.txt");
    std::fs::write(&victim, "untouched").unwrap();
    let tok_path = dir.path().join("store.sock.token");
    #[cfg(unix)]
    {
        let decoy = tok_path.with_extension(format!("token.tmp.{}", std::process::id()));
        std::os::unix::fs::symlink(&victim, &decoy).unwrap();
    }
    let secret = impromptu_store::generate_store_secret().unwrap();
    impromptu_store::write_admin_token_file(&tok_path, &secret).unwrap();
    assert_eq!(
        impromptu_store::read_admin_token_file(&tok_path),
        Some(secret)
    );
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "untouched");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&tok_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o600,
            "token file must be strictly 0600, got {mode:o}"
        );
    }
}

#[test]
fn bare_store_is_domain_free_on_edges_pubsub_policy_watch_and_tools() {
    use impromptu_core::Context;
    use impromptu_turn::tools::FuncToolExt;
    use impromptu_store::{
        in_memory_store, Caller, Handle, NodePutReq, ProtectedWrites, StoreRouter, StoreWatchFilter,
    };

    let st = in_memory_store();
    let w1 = Caller::new("w1");
    for id in ["a", "b"] {
        st.node_put(
            &w1,
            NodePutReq {
                id: Some(id.into()),
                body: json!({}),
                ..Default::default()
            },
        )
        .unwrap();
    }
    // 1. Free-form edge kinds have no hardcoded cycle/target rules in bare Store.
    st.edge_put_kind(&w1, "a", &Handle::Node("b".into()), "depends_on")
        .unwrap();
    st.edge_put_kind(&w1, "b", &Handle::Node("a".into()), "depends_on")
        .unwrap();
    st.edge_put_kind(&w1, "a", &Handle::Agent("w2".into()), "depends_on")
        .unwrap();

    // 2. Destination fan-out isolation is generic opt-in (`isolate_edge_kind`), never hardcoded.
    let mut sub_a = st.subscribe(&[Handle::Node("a".into())]).unwrap();
    st.edge_put_kind(&w1, "b", &Handle::Node("a".into()), "provenance_link")
        .unwrap();
    assert!(
        sub_a.try_recv().is_some(),
        "unisolated edge must wake dst subscriber"
    );
    st.isolate_edge_kind("provenance_link");
    st.edge_put_kind(&w1, "b", &Handle::Node("a".into()), "provenance_link")
        .unwrap();
    assert!(
        sub_a.try_recv().is_none(),
        "isolated edge kind must suppress dst subscriber wake"
    );

    // 3. Default ProtectedWrites delegates solely to host rules (0 swarm edge kinds; empty() is bare)
    //    and StoreWatchFilter::default() contains zero hardcoded urgent/control/prefix opinion.
    let pw = ProtectedWrites::default();
    assert_eq!(
        pw,
        ProtectedWrites::from(impromptu_store::host_protected_writes_rules())
    );
    assert!(pw.actor_subject_edge_kinds.is_empty());
    assert!(ProtectedWrites::empty()
        .self_target_event_prefixes
        .is_empty());
    let wf = StoreWatchFilter::default();
    assert!(wf.urgent_kinds.is_none() && wf.urgent_fields.is_none() && wf.control_kinds.is_none());
    assert!(wf.exclude_target_prefixes.is_empty());

    // 3b. Delegated-tag token helpers accept custom `ProtectedWritesRules` (`*_with_rules`) in
    //     lockstep with `ProtectedWrites` enforcement (no hardcoded `role:*` assumption).
    let custom_rules = impromptu_store::ProtectedWritesRules {
        protected_tag_prefixes: vec!["tier:".into()],
        delegable_tag_prefixes: vec!["tier:".into()],
        non_delegable_tags: ["tier:root".to_string()].into_iter().collect(),
        ..Default::default()
    };
    let secret = impromptu_store::generate_store_secret().unwrap();
    let tok = impromptu_store::mint_delegated_tag_token_with_rules(
        &secret,
        Some("custom-scope"),
        "agent:w1",
        "tier:standard",
        &custom_rules,
    )
    .expect("custom delegable prefix must mint");
    assert_eq!(
        impromptu_store::verify_delegated_tag_token_with_rules(
            &secret,
            Some("custom-scope"),
            "agent:w1",
            &tok,
            &custom_rules,
        )
        .unwrap(),
        "tier:standard"
    );
    assert!(
        impromptu_store::mint_delegated_tag_token_with_rules(
            &secret,
            Some("custom-scope"),
            "agent:w1",
            "tier:root",
            &custom_rules,
        )
        .is_err(),
        "custom non_delegable_tags must be rejected"
    );
    assert!(
        impromptu_store::mint_delegated_tag_token_with_rules(
            &secret,
            Some("custom-scope"),
            "agent:w1",
            "role:worker",
            &custom_rules,
        )
        .is_err(),
        "unconfigured role:* prefix must be rejected under custom rules"
    );
    assert!(
        impromptu_store::verify_delegated_tag_token(
            &secret,
            Some("custom-scope"),
            "agent:w1",
            &tok,
        )
        .is_err(),
        "default host rules must reject tier:standard token"
    );
    let custom_backend: std::sync::Arc<dyn impromptu_store::StoreBackend> =
        std::sync::Arc::new(impromptu_store::MemoryBackend::new());
    let mut custom_ctx = Context::new();
    custom_ctx
        .install(&ProtectedWrites::from(custom_rules))
        .unwrap();
    let custom_hooks =
        impromptu_store::StoreHooks::new("custom-pw", custom_backend.clone(), custom_ctx).unwrap();
    let custom_st =
        impromptu_store::Store::from_backend_unhooked(custom_backend).with_hooks(custom_hooks);
    custom_st
        .commit_with_delegated_tags(
            &w1,
            &[],
            &[impromptu_store::CommitOp::PutNode {
                id: Some("agent:w1".into()),
                tags: vec!["tier:standard".into()],
                owner: "agent:w1".into(),
                body: json!({}),
            }],
            vec!["tier:standard".into()],
        )
        .expect("ProtectedWrites must accept custom delegated tag");
    assert!(
        custom_st
            .commit_with_delegated_tags(
                &w1,
                &[],
                &[impromptu_store::CommitOp::AddTags {
                    id: "agent:w1".into(),
                    tags: vec!["tier:root".into()],
                    actor: "agent:w1".into(),
                }],
                vec!["tier:root".into()],
            )
            .is_err(),
        "ProtectedWrites must reject custom non_delegable_tag even if passed in delegated_tags"
    );

    // 4. StoreRouter registers strictly the 15 domain-free graph/tag/event/commit tools.
    let mut ctx = Context::new();
    StoreRouter::new(st, w1).register(&mut ctx);
    let mut names: Vec<String> = ctx
        .funcs
        .iter()
        .filter(|f| f.is_tool())
        .map(|f| f.name.clone())
        .collect();
    names.sort();
    assert_eq!(
        names,
        vec![
            "commit",
            "edge_delete",
            "edge_list",
            "edge_put",
            "event_emit",
            "events_since",
            "node_delete",
            "node_get",
            "node_put",
            "node_query",
            "node_tag",
            "node_untag",
            "tags_apply",
            "tags_list",
            "tags_query",
        ]
    );
}

#[test]
fn normalize_fingerprint_normalizes_and_bounds_text() {
    use impromptu_store::normalize_fingerprint;

    assert_eq!(normalize_fingerprint("  Hello,   World!! "), "hello world");
    assert_eq!(normalize_fingerprint("---...---"), "");
    assert_eq!(normalize_fingerprint("Café_123"), "café 123");

    let long = "a".repeat(250);
    assert_eq!(normalize_fingerprint(&long).len(), 160);
}

#[test]
fn scope_segment_encoding_is_bijective_and_rejects_malformed_inputs() {
    use impromptu_store::{decode_scope_segment, encode_scope_segment};

    for raw in [
        "main",
        "session_1-abc",
        "fork@node:1/a.b%c",
        "unicode-café-🚀",
        "...",
    ] {
        let enc = encode_scope_segment(raw);
        assert!(
            enc.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'%')),
            "encoded '{enc}' must be dot-delimiter safe"
        );
        assert_eq!(decode_scope_segment(&enc).as_deref(), Some(raw));
    }

    assert_eq!(decode_scope_segment(""), None);
    assert_eq!(decode_scope_segment("a.b"), None);
    assert_eq!(decode_scope_segment("bad%2"), None);
    assert_eq!(decode_scope_segment("bad%ZZ"), None);
    assert_eq!(decode_scope_segment("%FF"), None);
    assert_eq!(decode_scope_segment("%2f"), Some("/".to_string()));
}

#[test]
fn protected_writes_mutable_tag_prefixes_allows_configured_prefix_while_locking_other_tags_owner_and_delete(
) {
    use impromptu_core::Context;
    use impromptu_store::{
        Caller, CommitOp, MemoryBackend, NodePutReq, ProtectedWrites, ProtectedWritesRules, Store,
        StoreBackend,
    };
    use serde_json::json;

    // Host default supplies `status:` as mutable, while `plugins/store` mechanism itself is
    // declarative (`ProtectedWrites::empty()` has no hardcoded prefixes).
    assert!(ProtectedWrites::empty().mutable_tag_prefixes.is_empty());
    assert!(ProtectedWrites::default()
        .mutable_tag_prefixes
        .iter()
        .any(|p| p == "status:"));

    let backend: std::sync::Arc<dyn StoreBackend> = std::sync::Arc::new(MemoryBackend::new());
    let rules = ProtectedWritesRules {
        protected_tag_prefixes: vec!["risk:".into(), "role:".into()],
        mutable_tag_prefixes: vec!["phase:".into(), "risk:".into()],
        ..Default::default()
    };
    let mut ctx = Context::new();
    ctx.install(&ProtectedWrites::from(rules)).unwrap();
    let hooks = impromptu_store::StoreHooks::new("pw-mutable", backend.clone(), ctx).unwrap();
    let st = Store::from_backend_unhooked(backend).with_hooks(hooks);

    let human = Caller::new("human:owner");
    let agent = Caller::new("agent:lead");
    st.node_put(
        &human,
        NodePutReq {
            id: Some("item-1".into()),
            tags: vec![
                "item".into(),
                "phase:todo".into(),
                "priority:0".into(),
                "risk:high".into(),
            ],
            body: json!({ "phase": "todo" }),
            expected_version: None,
        },
    )
    .unwrap();

    // 1. Agent can replace `phase:todo` -> `phase:active` via `PutNode` while preserving owner & other tags.
    st.commit_as(
        &agent,
        &[],
        &[CommitOp::PutNode {
            id: Some("item-1".into()),
            tags: vec![
                "item".into(),
                "phase:active".into(),
                "priority:0".into(),
                "risk:high".into(),
            ],
            owner: "human:owner".into(),
            body: json!({ "phase": "active" }),
        }],
    )
    .expect("agent must be able to transition configured mutable_tag_prefixes tag");

    // 2. Agent can also remove a mutable prefix tag via `RemoveTags`.
    st.commit_as(
        &agent,
        &[],
        &[CommitOp::RemoveTags {
            id: "item-1".into(),
            tags: vec!["phase:active".into()],
            actor: "agent:lead".into(),
        }],
    )
    .expect("agent must be able to RemoveTags a configured mutable_tag_prefixes tag");

    // 3. Agent STILL cannot take over `owner` of a human-owned node.
    let err = st
        .commit_as(
            &agent,
            &[],
            &[CommitOp::PutNode {
                id: Some("item-1".into()),
                tags: vec!["item".into(), "priority:0".into(), "risk:high".into()],
                owner: "agent:lead".into(),
                body: json!({}),
            }],
        )
        .unwrap_err();
    assert!(
        err.to_string().contains("cannot take over owner"),
        "unexpected err: {err}"
    );

    // 4. Agent STILL cannot remove non-mutable human-applied tags (`priority:0`).
    let err = st
        .commit_as(
            &agent,
            &[],
            &[CommitOp::RemoveTags {
                id: "item-1".into(),
                tags: vec!["priority:0".into()],
                actor: "agent:lead".into(),
            }],
        )
        .unwrap_err();
    assert!(
        err.to_string().contains("cannot remove privileged tag"),
        "unexpected err: {err}"
    );

    // 5. Protected tags (`risk:high`) remain non-mutable even if listed in `mutable_tag_prefixes`.
    let err = st
        .commit_as(
            &agent,
            &[],
            &[CommitOp::RemoveTags {
                id: "item-1".into(),
                tags: vec!["risk:high".into()],
                actor: "agent:lead".into(),
            }],
        )
        .unwrap_err();
    assert!(
        err.to_string().contains("cannot remove protected tag"),
        "unexpected err: {err}"
    );

    // 6. `DeleteNode` remains strictly locked on nodes owned by human / carrying privileged tags.
    let err = st
        .commit_as(
            &agent,
            &[],
            &[CommitOp::DeleteNode {
                id: "item-1".into(),
                actor: "agent:lead".into(),
            }],
        )
        .unwrap_err();
    assert!(
        err.to_string().contains("cannot delete node"),
        "unexpected err: {err}"
    );

    // 7. Under `ProtectedWrites::default()`, `status:suspended` is in `protected_node_tags` so an
    //    agent cannot self-unsuspend via `RemoveTags` or `PutNode`, nor assign `status:suspended`.
    let default_st = impromptu_store::in_memory_store();
    default_st
        .node_put(
            &human,
            NodePutReq {
                id: Some("agent:x".into()),
                tags: vec!["agent".into(), "status:suspended".into()],
                body: json!({}),
                expected_version: None,
            },
        )
        .unwrap();
    let agent_x = Caller::new("agent:x");
    let strip_err = default_st
        .commit_as(
            &agent_x,
            &[],
            &[CommitOp::RemoveTags {
                id: "agent:x".into(),
                tags: vec!["status:suspended".into()],
                actor: "agent:x".into(),
            }],
        )
        .unwrap_err();
    assert!(
        strip_err.to_string().contains("protected"),
        "agent:x must not strip status:suspended via RemoveTags: {strip_err}"
    );
    let put_strip_err = default_st
        .commit_as(
            &agent_x,
            &[],
            &[CommitOp::PutNode {
                id: Some("agent:x".into()),
                tags: vec!["agent".into(), "status:ready".into()],
                owner: "human:owner".into(),
                body: json!({}),
            }],
        )
        .unwrap_err();
    assert!(
        put_strip_err.to_string().contains("protected"),
        "agent:x must not strip status:suspended via PutNode: {put_strip_err}"
    );
    let self_grant_err = default_st
        .commit_as(
            &Caller::new("agent:y"),
            &[],
            &[CommitOp::PutNode {
                id: Some("agent:y".into()),
                tags: vec!["agent".into(), "status:suspended".into()],
                owner: "agent:y".into(),
                body: json!({}),
            }],
        )
        .unwrap_err();
    assert!(
        self_grant_err.to_string().contains("protected"),
        "unprivileged caller must not assign status:suspended: {self_grant_err}"
    );
}

#[test]
fn sqlite_util_tuned_pragmas_and_pool_sizing_work_without_sqlite_feature() {
    use impromptu_store::sqlite_util::{
        ensure_sqlite_parent_dir, sqlite_read_pool_size, sqlite_reader_pragma_sql,
        sqlite_wal_init_sql, SQLITE_BUSY_TIMEOUT_MS, SQLITE_CACHE_SIZE_KIB,
        SQLITE_MMAP_SIZE_BYTES, SQLITE_READ_POOL_MAX_SIZE, SQLITE_READ_POOL_MIN_SIZE,
    };

    assert_eq!(SQLITE_BUSY_TIMEOUT_MS, 5_000);
    assert_eq!(SQLITE_CACHE_SIZE_KIB, -64_000);
    assert_eq!(SQLITE_MMAP_SIZE_BYTES, 268_435_456);
    assert_eq!((SQLITE_READ_POOL_MIN_SIZE, SQLITE_READ_POOL_MAX_SIZE), (4, 8));
    assert_eq!(sqlite_read_pool_size(0), 4);
    assert_eq!(sqlite_read_pool_size(2), 4);
    assert_eq!(sqlite_read_pool_size(6), 6);
    assert_eq!(sqlite_read_pool_size(64), 8);

    let file_sql = sqlite_wal_init_sql(true, "SELECT 1;");
    for needle in [
        "PRAGMA busy_timeout=5000;",
        "PRAGMA journal_mode=WAL;",
        "PRAGMA synchronous=NORMAL;",
        "PRAGMA cache_size=-64000;",
        "PRAGMA mmap_size=268435456;",
        "PRAGMA temp_store=MEMORY;",
        "SELECT 1;",
    ] {
        assert!(file_sql.contains(needle), "missing '{needle}' in '{file_sql}'");
    }
    let mem_sql = sqlite_wal_init_sql(false, "SELECT 1;");
    assert!(!mem_sql.contains("journal_mode=WAL"));
    assert!(!mem_sql.contains("mmap_size="));
    assert!(mem_sql.contains("PRAGMA cache_size=-64000;"));
    assert!(mem_sql.contains("PRAGMA temp_store=MEMORY;"));

    let reader_sql = sqlite_reader_pragma_sql(true);
    for needle in [
        "PRAGMA busy_timeout=5000;",
        "PRAGMA query_only=ON;",
        "PRAGMA cache_size=-64000;",
        "PRAGMA mmap_size=268435456;",
        "PRAGMA temp_store=MEMORY;",
    ] {
        assert!(reader_sql.contains(needle), "missing '{needle}' in '{reader_sql}'");
    }

    // Read-only and in-memory URIs must never create parent directories on disk.
    let dir = tempfile::tempdir().unwrap();
    let ro_nested = dir.path().join("should_not_exist").join("store.db");
    let ro_uri = format!("file:{}?mode=ro", ro_nested.display());
    ensure_sqlite_parent_dir(Some(Path::new(&ro_uri))).unwrap();
    ensure_sqlite_parent_dir(Some(Path::new(":memory:"))).unwrap();
    assert!(!dir.path().join("should_not_exist").exists());

    // Remote store URIs (including derived `parent().join("traces.db")` paths) must
    // fail closed without creating a relative `<scheme>:` directory or leaking passwords.
    let remote_sidecar = Path::new(
        "pgstoreleak://alice:proto_pw_secret@127.0.0.1:5432/app?sslrootcert=/tmp/certs/traces.db",
    );
    let remote_res = ensure_sqlite_parent_dir(Some(remote_sidecar));
    let stray = Path::new("pgstoreleak:");
    let created_stray = stray.exists();
    if created_stray {
        let _ = std::fs::remove_dir_all(stray);
    }
    let err = remote_res.expect_err("ensure_sqlite_parent_dir must reject remote store URIs");
    assert!(!created_stray, "ensure_sqlite_parent_dir created relative pgstoreleak: directory");
    assert!(!err.contains("proto_pw_secret"), "password leaked in error: {err}");
    assert!(err.contains("alice:<redacted>@"), "expected redacted URI in error: {err}");
}

#[test]
fn shared_store_opener_shares_colon_memory_and_isolates_ephemeral_memory_targets() {
    use impromptu_store::{
        MemoryStoreServerOpener, OpenedStore, SharedStoreOpener, StoreOpenParams,
        StoreServerOpener,
    };
    use std::sync::Arc;

    // Concurrent `:memory:` opens on one `SharedStoreOpener` share one backend + `StoreHooks`
    // (even when a read-only open precedes a writable open) and report `path: None`.
    let opener = SharedStoreOpener::new(MemoryStoreServerOpener);
    let ro = opener
        .open(&StoreOpenParams { target: ":memory:".into(), read_only: true, ..Default::default() })
        .unwrap();
    let rw = opener
        .open(&StoreOpenParams { target: ":memory:".into(), ..Default::default() })
        .unwrap();
    assert!(ro.path.is_none() && rw.path.is_none());
    assert!(Arc::ptr_eq(&ro.backend, &rw.backend));
    assert!(Arc::ptr_eq(ro.shared_hooks.as_ref().unwrap(), rw.shared_hooks.as_ref().unwrap()));

    let weak = Arc::downgrade(&rw.backend);
    drop((ro, rw));
    assert!(weak.upgrade().is_none(), "dropping all `:memory:` handles must release the backend");

    // `"memory"` and `"memory://"` stay isolated per `store/open`.
    for target in ["memory", "memory://"] {
        let a = opener.open(&StoreOpenParams { target: target.into(), ..Default::default() }).unwrap();
        let b = opener.open(&StoreOpenParams { target: target.into(), ..Default::default() }).unwrap();
        assert!(a.path.is_none() && b.path.is_none());
        assert!(!Arc::ptr_eq(&a.backend, &b.backend), "target '{target}' must stay isolated");
    }

    // A `default_store()` reporting `":memory:"` shares the same entry as `open(":memory:")`.
    struct ColonMemoryDefaultOpener;
    impl StoreServerOpener for ColonMemoryDefaultOpener {
        fn open(
            &self,
            params: &StoreOpenParams,
        ) -> Result<OpenedStore, impromptu_core::rpc::RpcError> {
            MemoryStoreServerOpener.open(params)
        }
        fn default_store(
            &self,
        ) -> Result<Option<(String, OpenedStore)>, impromptu_core::rpc::RpcError> {
            let mut opened =
                self.open(&StoreOpenParams { target: ":memory:".into(), ..Default::default() })?;
            opened.path = Some(":memory:".into());
            Ok(Some(("default".into(), opened)))
        }
    }
    let def_opener = SharedStoreOpener::new(ColonMemoryDefaultOpener);
    let (_, def_opened) = def_opener.default_store().unwrap().unwrap();
    let via_open = def_opener
        .open(&StoreOpenParams { target: ":memory:".into(), ..Default::default() })
        .unwrap();
    assert!(via_open.path.is_none());
    assert!(Arc::ptr_eq(&def_opened.backend, &via_open.backend));
    assert!(Arc::ptr_eq(
        def_opened.shared_hooks.as_ref().unwrap(),
        via_open.shared_hooks.as_ref().unwrap()
    ));
}

#[test]
fn resolves_imp_postgres_url_and_redacts_uri_passwords() {
    use impromptu_store::adapter::{
        redact_store_uri, redact_uri_passwords_in_text, CoreStoreSection, StoreBackendKind,
    };
    use std::collections::BTreeMap;

    let mut plugins = BTreeMap::new();
    plugins.insert(
        "postgres".into(),
        json!({ "scope": "cfg-scope", "poll_ms": 400 }),
    );
    let cfg = CoreStoreSection {
        backend: Some("postgres".into()),
        plugins,
        ..Default::default()
    };
    let env = BTreeMap::from([(
        "IMP_POSTGRES_URL".to_string(),
        "postgres://user:pw@db.example.com:5432/app?sslmode=require".to_string(),
    )]);
    // Non-postgres shared IMP_STORE_TARGET (e.g. a SQLite path) is ignored for postgres.
    let resolved = cfg
        .resolve_primary_target_with_env_lookup(
            None,
            Some("/tmp/live/store.db"),
            None,
            |k| env.get(k).cloned(),
        )
        .unwrap();
    assert_eq!(resolved.kind, StoreBackendKind::Plugin("postgres".into()));
    assert_eq!(
        resolved.target.as_deref(),
        Some("postgres://user:pw@db.example.com:5432/app?sslmode=require")
    );
    assert_eq!(resolved.scope.as_deref(), Some("cfg-scope"));
    assert_eq!(resolved.poll_ms, Some(400));
    let dbg = format!("{resolved:?}");
    assert!(!dbg.contains(":pw@") && dbg.contains("user:<redacted>@"), "{dbg}");

    // Explicit URI ?scope= and ?poll_ms= are not shadowed by [store.postgres] defaults.
    let env_q = BTreeMap::from([(
        "IMP_POSTGRES_URL".to_string(),
        "postgresql://user:pw@[::1]:5433/app?scope=uri-s&poll_ms=90".to_string(),
    )]);
    let res_q = cfg
        .resolve_primary_target_with_env_lookup(None, None, None, |k| env_q.get(k).cloned())
        .unwrap();
    assert_eq!(res_q.scope, None);
    assert_eq!(res_q.poll_ms, None);

    // Redaction covers userinfo, IPv6, Unix socket, ?password=, and ?direct_url=, idempotently.
    let cases = [
        (
            "postgres://alice:p@ss:word@[::1]:5432/db?sslmode=require",
            "postgres://alice:<redacted>@[::1]:5432/db?sslmode=require",
        ),
        (
            "postgresql://pg:pw@/db?host=/var/run/postgresql&password=pw2",
            "postgresql://pg:<redacted>@/db?host=/var/run/postgresql&password=<redacted>",
        ),
        (
            "postgres://u:pw@pool:6543/db?direct_url=postgres%3A%2F%2Fu%3Adpw%40dir%3A5432%2Fdb",
            "postgres://u:<redacted>@pool:6543/db?direct_url=<redacted>",
        ),
        ("postgres://alice@db.example.com:5432/db", "postgres://alice@db.example.com:5432/db"),
        ("/tmp/store.db", "/tmp/store.db"),
        ("   ", "   "),
        ("", ""),
    ];
    for (input, want) in cases {
        let once = redact_store_uri(input);
        assert_eq!(once, want, "input={input}");
        assert_eq!(redact_store_uri(&once), want, "idempotent input={input}");
    }
    let msg = "open failed for 'postgres://u:secret@[::1]:5432/app?password=q' (retry)";
    assert_eq!(
        redact_uri_passwords_in_text(msg),
        "open failed for 'postgres://u:<redacted>@[::1]:5432/app?password=<redacted>' (retry)"
    );
    let utf8_msg = "err: postgres://u:päss@db.example.com/café?password=clé done";
    assert_eq!(
        redact_uri_passwords_in_text(utf8_msg),
        "err: postgres://u:<redacted>@db.example.com/café?password=<redacted> done"
    );
}
