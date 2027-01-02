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
    struct ContendedBackend {
        inner: MemoryBackend,
        distributed: bool,
        inject_conflicts: AtomicUsize,
        commit_calls: AtomicUsize,
    }
    impl StoreBackend for ContendedBackend {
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
            self.distributed
        }
        fn advance_after_cursor(&self, seq: u64) -> Result<u64, String> {
            self.inner.advance_after_cursor(seq)
        }
    }

    let dist_backend = Arc::new(ContendedBackend {
        inner: MemoryBackend::new(),
        distributed: true,
        inject_conflicts: AtomicUsize::new(2),
        commit_calls: AtomicUsize::new(0),
    });
    let dist_store = Store::from_backend(dist_backend.clone());
    let add_cas_reader = |ctx: &mut impromptu_core::Context| {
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
    };
    dist_store.mutate_hook_context(add_cas_reader).unwrap();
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

    // 5. A local backend retries the same way: another store on it can bypass this store's gate.
    let local_backend = Arc::new(ContendedBackend {
        inner: MemoryBackend::new(),
        distributed: false,
        inject_conflicts: AtomicUsize::new(1),
        commit_calls: AtomicUsize::new(0),
    });
    let local_store = Store::from_backend(local_backend.clone());
    local_store.mutate_hook_context(add_cas_reader).unwrap();
    let put = |id: &str| CommitOp::PutNode {
        id: Some(id.into()),
        tags: vec!["task".into()],
        owner: worker.principal.clone(),
        body: json!({}),
    };
    local_store.commit_async_as(&worker, &[], &[put("l-ok")]).await.unwrap();
    assert_eq!(local_backend.commit_calls.load(Ordering::SeqCst), 2);

    // A conflict on the caller's own precondition is returned at once, never retried.
    local_backend.commit_calls.store(0, Ordering::SeqCst);
    let own_conflict = local_store
        .commit_async_as(
            &worker,
            &[Precondition::NodeVersion { id: "l-ok".into(), expected: 0 }],
            &[put("l-ok")],
        )
        .await
        .unwrap_err();
    assert!(matches!(own_conflict, CommitError::PreconditionFailed(_)));
    assert_eq!(local_backend.commit_calls.load(Ordering::SeqCst), 1);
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
    use impromptu_core::tool::FuncToolExt;
    use impromptu_core::Context;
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

    // Host default supplies `status:` as mutable, while `state/store` mechanism itself is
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
    st.seed_owner("human:owner").unwrap();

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
    default_st.seed_owner(&human.principal).unwrap();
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

#[tokio::test]
async fn s0a1_deleted_node_visibility_and_missing_metadata_fail_closed() {
    use impromptu_store::{
        mint_store_auth_token, Caller, MemoryBackend, NodePutReq, StoreEvent, StoreServerAuth,
        StoreSessionAuth,
    };
    use std::collections::HashMap;
    use std::sync::Arc;

    let store = Store::from_backend_unhooked(Arc::new(MemoryBackend::new()));
    let w1 = Caller::agent("w1").unwrap();
    let owner = Caller::human("owner").unwrap();
    let sys = Caller::store();

    store
        .node_put(
            &w1,
            NodePutReq {
                id: Some("priv-1".into()),
                tags: vec!["note".into()],
                body: json!({
                    "visibility": " Private ",
                    "tags": ["visibility:SELF", "visibility:private"],
                    "channel": "sec-ch"
                }),
                expected_version: None,
            },
        )
        .unwrap();
    // Delete as internal `store` so `actor != owner`.
    let del_priv = store
        .commit_as(
            &sys,
            &[],
            &[CommitOp::DeleteNode {
                id: "priv-1".into(),
                actor: sys.principal.clone(),
            }],
        )
        .unwrap();
    let priv_ev = &del_priv.events[0];
    assert_eq!(priv_ev.payload["owner"], json!("agent:w1"));
    assert_eq!(priv_ev.payload["tags"], json!(["note"]));
    assert_eq!(priv_ev.payload["visibility"], json!(["private", "self"]));
    assert_eq!(priv_ev.payload["channel"], json!("sec-ch"));

    store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("own-1".into()),
                tags: vec!["note".into(), "visibility:owner_only".into()],
                body: json!({"visibility": "owner-only"}),
                expected_version: None,
            },
        )
        .unwrap();
    let del_own = store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::DeleteNode {
                id: "own-1".into(),
                actor: owner.principal.clone(),
            }],
        )
        .unwrap();
    let own_ev = &del_own.events[0];
    assert_eq!(own_ev.payload["owner"], json!("human:owner"));
    assert_eq!(own_ev.payload["visibility"], json!(["owner_only"]));

    store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("pub-1".into()),
                tags: vec!["note".into()],
                body: json!({"text": "ok"}),
                expected_version: None,
            },
        )
        .unwrap();
    let del_pub = store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::DeleteNode {
                id: "pub-1".into(),
                actor: owner.principal.clone(),
            }],
        )
        .unwrap();
    let pub_ev = &del_pub.events[0];
    assert_eq!(pub_ev.payload["owner"], json!("human:owner"));
    assert_eq!(pub_ev.payload["visibility"], json!([]));
    assert!(pub_ev.payload.get("channel").is_none());

    let secret = [0x42u8; 32];
    let server = StoreServerAuth::with_secret(secret, Some("s0a1".into()));
    let policy_for = |p: &str| {
        let sess = StoreSessionAuth::new(server.clone());
        let tok = mint_store_auth_token(&secret, Some("s0a1"), p).unwrap();
        sess.verify_hello(Some(&tok), None).unwrap();
        sess.read_policy()
    };
    let w1_pol = policy_for("agent:w1");
    let w2_pol = policy_for("agent:w2");
    let owner_pol = policy_for("human:owner");
    let be = store.backend().as_ref();

    let legacy_del = StoreEvent {
        seq: 100,
        kind: "node.deleted".into(),
        actor: "human:owner".into(),
        target: "priv-1".into(),
        payload: json!({"id": "priv-1", "tags": ["note"]}),
        created_at: 1,
        client_op_id: None,
    };
    let bare_tick = StoreEvent {
        seq: 101,
        kind: "sync.tick".into(),
        actor: "agent:w1".into(),
        target: "node:pub-1".into(),
        payload: json!({"i": 1}),
        created_at: 2,
        client_op_id: None,
    };
    let omitted_body_put = StoreEvent {
        seq: 102,
        kind: "node.put".into(),
        actor: "agent:w1".into(),
        target: "priv-1".into(),
        payload: json!({"id": "priv-1", "tags": ["channel:main"], "owner": "agent:w1", "body_omitted": true}),
        created_at: 3,
        client_op_id: None,
    };
    let role_wake = StoreEvent {
        seq: 103,
        kind: "wake".into(),
        actor: "agent:w1".into(),
        target: "role:lead".into(),
        payload: json!({}),
        created_at: 4,
        client_op_id: None,
    };
    let table_ev = StoreEvent {
        seq: 104,
        kind: "table.put".into(),
        actor: "agent:w1".into(),
        target: "board_notes:k1".into(),
        payload: json!({"table": "board_notes", "pk": "k1", "version": 1}),
        created_at: 5,
        client_op_id: None,
    };

    // Reuse one cache to prove `Node(None)` with inline metadata never poisons a later
    // missing-metadata event targeting the same deleted node.
    let mut c1 = HashMap::new();
    assert!(w1_pol.is_event_visible(be, priv_ev, &mut c1).unwrap());
    assert!(!w1_pol.is_event_visible(be, own_ev, &mut c1).unwrap());
    assert!(w1_pol.is_event_visible(be, pub_ev, &mut c1).unwrap());
    assert!(!w1_pol.is_event_visible(be, &bare_tick, &mut c1).unwrap());
    assert!(!w1_pol.is_event_visible(be, &legacy_del, &mut c1).unwrap());
    assert!(!w1_pol.is_event_visible(be, &omitted_body_put, &mut c1).unwrap());
    assert!(w1_pol.is_event_visible(be, &role_wake, &mut c1).unwrap());
    assert!(w1_pol.is_event_visible(be, &table_ev, &mut c1).unwrap());

    let mut c2 = HashMap::new();
    assert!(!w2_pol.is_event_visible(be, priv_ev, &mut c2).unwrap());
    assert!(!w2_pol.is_event_visible(be, own_ev, &mut c2).unwrap());
    assert!(w2_pol.is_event_visible(be, pub_ev, &mut c2).unwrap());
    assert!(!w2_pol.is_event_visible(be, &legacy_del, &mut c2).unwrap());
    assert!(!w2_pol.is_event_visible(be, &bare_tick, &mut c2).unwrap());

    let mut co = HashMap::new();
    assert!(!owner_pol.is_event_visible(be, priv_ev, &mut co).unwrap());
    assert!(!owner_pol.is_event_visible(be, own_ev, &mut co).unwrap());
    assert!(owner_pol.is_event_visible(be, pub_ev, &mut co).unwrap());
    assert!(!owner_pol.is_event_visible(be, &legacy_del, &mut co).unwrap());
    assert!(!owner_pol.is_event_visible(be, &bare_tick, &mut co).unwrap());

    // Recreating `priv-1` as public must still keep the prior private `node.deleted` hidden.
    store
        .node_put(
            &w1,
            NodePutReq {
                id: Some("priv-1".into()),
                tags: vec!["note".into()],
                body: json!({"text": "now public"}),
                expected_version: None,
            },
        )
        .unwrap();
    assert!(!w2_pol.is_event_visible(be, priv_ev, &mut c2).unwrap());
}

#[tokio::test]
async fn s0a1_table_pk_point_lookup_and_remote_rpc_single_hook_baseline() {
    use impromptu_store::{
        build_authoritative_store, connect_in_process_for_test, store_read_state_fn, Caller,
        ColSpec, ColType, MemoryBackend, MemoryStoreServerOpener, SqlVal, StoreBackend,
        StoreOpenParams, StoreServerAuth, TableSpec,
    };
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let be: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    be.ensure_table_spec(&TableSpec {
        name: "kv_ver".into(),
        primary_key: "id".into(),
        columns: vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::new("val", ColType::Text),
        ],
        indexes: vec![],
        versioned: true,
    })
    .unwrap();
    let store = Store::from_backend_unhooked(Arc::clone(&be));
    let caller = Caller::agent("w1").unwrap();
    store
        .commit_as(
            &caller,
            &[],
            &[CommitOp::TablePut {
                table: "kv_ver".into(),
                pk: SqlVal::Text("a/b&c=1".into()),
                values: BTreeMap::from([
                    ("id".into(), SqlVal::Text("a/b&c=1".into())),
                    ("val".into(), SqlVal::Text("hello".into())),
                ]),
                actor: caller.principal.clone(),
                silent: false,
            }],
        )
        .unwrap();
    let sf = store_read_state_fn(Arc::clone(&be), "store");
    let hit = sf("table:kv_ver?pk=a%2Fb%26c%3D1".into()).await.unwrap().unwrap();
    assert_eq!(hit["val"], json!("hello"));
    assert_eq!(hit["_version"], json!(1));
    assert!(sf("table:kv_ver?pk=missing".into()).await.unwrap().is_none());
    assert!(sf("table:no_such_tbl?pk=x".into()).await.unwrap().is_none());

    let rpc = tokio::task::spawn_blocking(|| {
        connect_in_process_for_test(
            Arc::new(MemoryStoreServerOpener),
            StoreOpenParams { target: "memory".into(), ..Default::default() },
        )
    })
    .await
    .unwrap()
    .unwrap();
    let init_calls = Arc::new(AtomicUsize::new(0));
    let ic = Arc::clone(&init_calls);
    let auth = StoreServerAuth::unarmed().with_store_initializer(Arc::new(move |_, _| {
        ic.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }));
    let opened = build_authoritative_store("remote".into(), Arc::new(rpc), None, &auth, None, false)
        .await
        .unwrap();
    assert!(opened.hooks().is_none(), "remote RPC store must stay unhooked");
    assert_eq!(init_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn s0a1_commit_normalizer_dedupe_validation_provenance_zero_hooks_and_cas_retry() {
    use impromptu_core::{Context, Func, Output, StateFn};
    use impromptu_store::{
        Caller, CommitAuthResolver, CommitCallerAuth, CommitError, CommitMeta,
        CommitNormalizeContext, CommitNormalizer, CommitPrivilege, CommitProvenance, CommitResult,
        Handle, MemoryBackend, PipelineFut, Precondition, StoreBackend, StoreHooks, StoreRead,
        StoreReadResult, StoreSubscription, TableSchema, TableSpec,
    };
    use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    struct SpyBackend {
        inner: Arc<MemoryBackend>,
        distributed: bool,
        now: AtomicI64,
        meta_reads: AtomicUsize,
        fail_next_cas: AtomicBool,
        seen_pre: Mutex<Vec<Vec<Precondition>>>,
    }

    impl SpyBackend {
        fn new(distributed: bool) -> Self {
            Self {
                inner: Arc::new(MemoryBackend::new()),
                distributed,
                now: AtomicI64::new(1_000),
                meta_reads: AtomicUsize::new(0),
                fail_next_cas: AtomicBool::new(false),
                seen_pre: Mutex::new(Vec::new()),
            }
        }
    }

    impl StoreBackend for SpyBackend {
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(schema)
        }
        fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
            self.inner.ensure_table_spec(spec)
        }
        fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
            self.seen_pre.lock().unwrap().push(pre.to_vec());
            if self.fail_next_cas.swap(false, Ordering::SeqCst) {
                self.now.store(2_000, Ordering::SeqCst);
                return Err(CommitError::PreconditionFailed("forced CAS conflict".into()));
            }
            self.inner.commit(pre, ops)
        }
        fn commit_with_meta(
            &self,
            caller: &str,
            pre: &[Precondition],
            ops: &[CommitOp],
            meta: &CommitMeta,
        ) -> Result<CommitResult, CommitError> {
            self.seen_pre.lock().unwrap().push(pre.to_vec());
            if self.fail_next_cas.swap(false, Ordering::SeqCst) {
                self.now.store(2_000, Ordering::SeqCst);
                return Err(CommitError::PreconditionFailed("forced CAS conflict".into()));
            }
            self.inner.commit_with_meta(caller, pre, ops, meta)
        }
        fn lookup_commit_dedupe(
            &self,
            caller: &str,
            client_op_id: &str,
            request_hash: &str,
        ) -> Result<Option<CommitResult>, CommitError> {
            self.inner.lookup_commit_dedupe(caller, client_op_id, request_hash)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            if matches!(&req, StoreRead::Node { id } if id == "store:meta") {
                self.meta_reads.fetch_add(1, Ordering::SeqCst);
            }
            self.inner.read(req)
        }
        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
        fn now_ms(&self) -> i64 {
            self.now.load(Ordering::SeqCst)
        }
        fn advance_after_cursor(&self, seq: u64) -> Result<u64, String> {
            self.inner.advance_after_cursor(seq)
        }
        fn is_distributed(&self) -> bool {
            self.distributed
        }
    }

    struct StampNormalizer {
        calls: Arc<AtomicUsize>,
        seen_inputs: Arc<Mutex<Vec<String>>>,
    }

    impl CommitNormalizer for StampNormalizer {
        fn name(&self) -> &str {
            "stamp"
        }
        fn normalize<'a>(
            &'a self,
            ctx: &'a CommitNormalizeContext,
            state: &'a StateFn,
            ops: &'a mut [CommitOp],
        ) -> PipelineFut<'a, Result<(), CommitError>> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                let _ = state("node:guard".into()).await.map_err(CommitError::Backend)?;
                for op in ops.iter_mut() {
                    match op {
                        CommitOp::PutNode { body, tags, owner, .. } => {
                            if let Some(s) = body.get("msg").and_then(|v| v.as_str()) {
                                self.seen_inputs.lock().unwrap().push(s.to_string());
                                body["msg"] = json!(format!("{s}:norm"));
                            }
                            body["stamped_at"] = json!(ctx.server_now_ms);
                            if body.get("bad_tag") == Some(&json!(true)) {
                                tags.push("bad\0tag".into());
                            }
                            if body.get("inject_owner") == Some(&json!(true)) {
                                *owner = "human".into();
                            }
                        }
                        CommitOp::EmitEvent { payload, .. } => {
                            payload["provenance"] = json!("directive");
                            payload["initiating_principal"] = json!("human:spoof");
                        }
                        _ => {}
                    }
                }
                Ok(())
            })
        }
    }

    struct EmptyNameNormalizer;
    impl CommitNormalizer for EmptyNameNormalizer {
        fn name(&self) -> &str {
            "  "
        }
        fn normalize<'a>(
            &'a self,
            _ctx: &'a CommitNormalizeContext,
            _state: &'a StateFn,
            _ops: &'a mut [CommitOp],
        ) -> PipelineFut<'a, Result<(), CommitError>> {
            Box::pin(async { Ok(()) })
        }
    }

    // 1. Dedupe hit, 0 store:meta reads on canonical commit, forced CAS retry re-normalization,
    //    and invalid normalized op rejection.
    let spy = Arc::new(SpyBackend::new(true));
    let store = Store::from_backend(Arc::clone(&spy) as Arc<dyn StoreBackend>);
    let calls = Arc::new(AtomicUsize::new(0));
    let seen_inputs = Arc::new(Mutex::new(Vec::new()));
    let norm: Arc<dyn CommitNormalizer> = Arc::new(StampNormalizer {
        calls: Arc::clone(&calls),
        seen_inputs: Arc::clone(&seen_inputs),
    });
    assert!(store.register_commit_normalizer(Arc::new(EmptyNameNormalizer)).is_err());
    store.register_commit_normalizer(Arc::clone(&norm)).unwrap();
    // Same Arc is idempotent; distinct Arc with same name fails closed.
    store.register_commit_normalizer(Arc::clone(&norm)).unwrap();
    assert!(store
        .register_commit_normalizer(Arc::new(StampNormalizer {
            calls: Arc::new(AtomicUsize::new(0)),
            seen_inputs: Arc::new(Mutex::new(Vec::new())),
        }))
        .is_err());
    assert!(store.has_commit_normalizer("stamp"));
    assert_eq!(store.commit_normalizer_names(), vec!["stamp"]);

    let alice = Caller::human("alice").unwrap();
    let op = CommitOp::PutNode {
        id: Some("n-1".into()),
        tags: vec!["note".into()],
        owner: alice.principal.clone(),
        body: json!({"msg": "hi"}),
    };
    spy.fail_next_cas.store(true, Ordering::SeqCst);
    let r1 = store
        .commit_async_with_meta(&alice, &[], std::slice::from_ref(&op), CommitMeta::with_client_op_id("op-1"))
        .await
        .unwrap();
    assert!(!r1.deduped);
    assert_eq!(calls.load(Ordering::SeqCst), 2, "retried once after forced CAS");
    assert_eq!(*seen_inputs.lock().unwrap(), vec!["hi", "hi"], "re-normalized from clean stamped ops");
    let saved = store.node_get("n-1").unwrap().unwrap();
    assert_eq!(saved.body["msg"], json!("hi:norm"), "never double-mutated");
    assert_eq!(saved.body["stamped_at"], json!(2_000));
    assert_eq!(spy.meta_reads.load(Ordering::SeqCst), 0, "0 store:meta reads on canonical commit");

    // Advance clock and retry with identical original client payload + client_op_id: dedupe hits
    // before re-running the normalizer (even though normalization mutated the committed body).
    spy.now.store(3_000, Ordering::SeqCst);
    let r2 = store
        .commit_async_with_meta(&alice, &[], std::slice::from_ref(&op), CommitMeta::with_client_op_id("op-1"))
        .await
        .unwrap();
    assert!(r2.deduped);
    assert_eq!(r2.head_seq, r1.head_seq);
    assert_eq!(calls.load(Ordering::SeqCst), 2, "dedupe hit skips normalizer");
    assert_eq!(spy.meta_reads.load(Ordering::SeqCst), 0);

    // Invalid normalized op is rejected by re-running `validate_commit_inputs` before commit.
    let pre_count_before = spy.seen_pre.lock().unwrap().len();
    let bad = store
        .commit_async_with_meta(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: Some("n-bad".into()),
                tags: vec!["note".into()],
                owner: alice.principal.clone(),
                body: json!({"bad_tag": true}),
            }],
            CommitMeta::default(),
        )
        .await
        .unwrap_err();
    assert!(matches!(bad, CommitError::Validation(_)), "got {bad:?}");
    assert_eq!(spy.seen_pre.lock().unwrap().len(), pre_count_before);

    // 2. Execution with 0 `.before` hooks still runs normalizer and retains recorded preconditions,
    //    and strict-first `validate_multi_user_commit` rejects `human:owner` injected on MultiUser.
    let spy_zero = Arc::new(SpyBackend::new(false));
    let hooks_zero =
        StoreHooks::new("zero", Arc::clone(&spy_zero) as Arc<dyn StoreBackend>, Context::new())
            .unwrap();
    let store_zero =
        Store::from_backend_unhooked(Arc::clone(&spy_zero) as Arc<dyn StoreBackend>)
            .with_hooks(hooks_zero);
    assert!(store_zero.hooks().unwrap().context_snapshot().funcs.is_empty());
    store_zero.register_commit_normalizer(Arc::clone(&norm)).unwrap();
    let w1 = Caller::agent("w1").unwrap();
    store_zero
        .commit_async_with_meta(
            &w1,
            &[],
            &[CommitOp::PutNode {
                id: Some("z-1".into()),
                tags: vec!["note".into()],
                owner: w1.principal.clone(),
                body: json!({"msg": "raw"}),
            }],
            CommitMeta::default(),
        )
        .await
        .unwrap();
    assert_eq!(store_zero.node_get("z-1").unwrap().unwrap().body["msg"], json!("raw:norm"));
    assert_eq!(
        spy_zero.seen_pre.lock().unwrap().last().unwrap(),
        &vec![Precondition::NodeVersion { id: "guard".into(), expected: 0 }]
    );
    assert_eq!(spy_zero.meta_reads.load(Ordering::SeqCst), 0);

    // On MultiUser, normalizer injecting `human:owner` is rejected even with 0 `.before` hooks.
    let mu_err = store_zero
        .commit_async_with_meta(
            &w1,
            &[],
            &[CommitOp::PutNode {
                id: Some("z-mu".into()),
                tags: vec!["note".into()],
                owner: w1.principal.clone(),
                body: json!({"inject_owner": true}),
            }],
            CommitMeta::default(),
        )
        .await
        .unwrap_err();
    assert!(matches!(mu_err, CommitError::PermissionDenied(_)), "got {mu_err:?}");

    // 3. Server-stamped CommitMeta / event.meta provenance survives a mutating normalizer.
    let seen_ev_meta = Arc::new(Mutex::new(None));
    let sem = Arc::clone(&seen_ev_meta);
    store
        .hooks()
        .unwrap()
        .mutate_context(|ctx| {
            ctx.extensions.insert(CommitAuthResolver::new(|_, _| {
                Ok(Some(CommitCallerAuth {
                    privilege: CommitPrivilege::None,
                    provenance: Some(CommitProvenance::Request),
                    initiating_principal: Some("human:alice".into()),
                }))
            }));
            ctx.func(Func::on("inspect_meta", ["store.commit.before"], move |inp, _| {
                let sem = Arc::clone(&sem);
                async move {
                    *sem.lock().unwrap() = Some(inp.event.meta.clone());
                    Ok(Output::default())
                }
            }));
            Ok(())
        })
        .unwrap();
    let ev_res = store
        .commit_async_with_meta(
            &alice,
            &[],
            &[CommitOp::EmitEvent {
                kind: "note.ping".into(),
                actor: alice.principal.clone(),
                target: "role:lead".into(),
                payload: json!({"text": "yo"}),
            }],
            CommitMeta {
                provenance: Some(CommitProvenance::Directive),
                initiating_principal: Some("human:alice".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(ev_res.events[0].payload["provenance"], json!("request"));
    assert_eq!(ev_res.events[0].payload["initiating_principal"], json!("human:alice"));
    let em = seen_ev_meta.lock().unwrap().clone().unwrap();
    assert_eq!(em["provenance"], json!("request"));
    assert_eq!(em["initiating_principal"], json!("human:alice"));
}

#[tokio::test]
async fn s0a1_table_version_recording_and_explicit_precedence() {
    use impromptu_core::StateFn;
    use impromptu_store::{
        Caller, ColSpec, ColType, CommitError, CommitMeta, CommitValidateContext, CommitValidator,
        Handle, MemoryBackend, PipelineFut, Precondition, SqlVal, StoreBackend, StoreRead,
        StoreReadResult, StoreSubscription, TableSchema, TableSpec,
    };
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    struct PreSpy {
        inner: Arc<MemoryBackend>,
        seen_pre: Mutex<Vec<Vec<Precondition>>>,
    }
    impl StoreBackend for PreSpy {
        fn ensure_table(&self, s: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(s)
        }
        fn ensure_table_spec(&self, s: &TableSpec) -> Result<(), String> {
            self.inner.ensure_table_spec(s)
        }
        fn commit(
            &self,
            pre: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<impromptu_store::CommitResult, CommitError> {
            self.seen_pre.lock().unwrap().push(pre.to_vec());
            self.inner.commit(pre, ops)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            self.inner.read(req)
        }
        fn subscribe(&self, h: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(h)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
    }

    type MutateFn = Box<dyn FnOnce(&MemoryBackend) + Send>;
    struct QueryValidator {
        inner: Arc<MemoryBackend>,
        keys: Arc<Mutex<Vec<String>>>,
        after_read: Arc<Mutex<Option<MutateFn>>>,
    }
    impl CommitValidator for QueryValidator {
        fn name(&self) -> &str {
            "query_tbl"
        }
        fn validate<'a>(
            &'a self,
            _ctx: &'a CommitValidateContext,
            _pre: &'a [Precondition],
            _ops: &'a [CommitOp],
            state: &'a Option<StateFn>,
        ) -> PipelineFut<'a, Result<(), CommitError>> {
            Box::pin(async move {
                let sf = state.as_ref().expect("state_fn");
                let keys = self.keys.lock().unwrap().clone();
                for k in keys {
                    let _ = sf(k).await.map_err(CommitError::Validation)?;
                }
                if let Some(f) = self.after_read.lock().unwrap().take() {
                    f(&self.inner);
                }
                Ok(())
            })
        }
    }

    let inner = Arc::new(MemoryBackend::new());
    for (name, pk_ty, versioned) in [
        ("kv_ver", ColType::Text, true),
        ("kv_unver", ColType::Text, false),
        ("kv_int", ColType::Int, true),
    ] {
        inner
            .ensure_table_spec(&TableSpec {
                name: name.into(),
                primary_key: "id".into(),
                columns: vec![ColSpec::new("id", pk_ty), ColSpec::new("v", ColType::Text)],
                indexes: vec![],
                versioned,
            })
            .unwrap();
    }
    let put_row = |tbl: &str, pk: SqlVal, v: &str| CommitOp::TablePut {
        table: tbl.into(),
        pk: pk.clone(),
        values: BTreeMap::from([("id".into(), pk), ("v".into(), SqlVal::Text(v.into()))]),
        actor: "agent:w1".into(),
        silent: false,
    };
    inner
        .commit(
            &[],
            &[
                put_row("kv_ver", SqlVal::Text("k1".into()), "v1"),
                put_row("kv_unver", SqlVal::Text("u1".into()), "a"),
                put_row("kv_int", SqlVal::Int(42), "n1"),
            ],
        )
        .unwrap();

    let spy = Arc::new(PreSpy { inner: Arc::clone(&inner), seen_pre: Mutex::new(Vec::new()) });
    let store = Store::from_backend(Arc::clone(&spy) as Arc<dyn StoreBackend>);
    let keys = Arc::new(Mutex::new(Vec::new()));
    let after_read: Arc<Mutex<Option<MutateFn>>> = Arc::new(Mutex::new(None));
    store
        .register_commit_validator(Arc::new(QueryValidator {
            inner: Arc::clone(&inner),
            keys: Arc::clone(&keys),
            after_read: Arc::clone(&after_read),
        }))
        .unwrap();

    let w1 = Caller::agent("w1").unwrap();
    let ping = || CommitOp::EmitEvent {
        kind: "t.ping".into(),
        actor: "agent:w1".into(),
        target: "role:lead".into(),
        payload: json!({}),
    };
    let last_tbl_pre = || -> Vec<Precondition> {
        spy.seen_pre
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .iter()
            .filter(|p| matches!(p, Precondition::TableVersion { .. }))
            .cloned()
            .collect()
    };

    // Scans, present unversioned rows, missing tables, and `?file=` reads record 0 TableVersion;
    // versioned present (Text + Int) and absent rows record exact TableVersion.
    *keys.lock().unwrap() = vec![
        "table:kv_ver".into(),
        "table:kv_ver?limit=10".into(),
        "table:kv_unver?pk=u1".into(),
        "table:no_such?pk=x".into(),
        "table:kv_ver?pk=k1&file=telemetry.db".into(),
    ];
    store.commit_async_with_meta(&w1, &[], &[ping()], CommitMeta::default()).await.unwrap();
    assert!(last_tbl_pre().is_empty(), "got {:?}", last_tbl_pre());

    *keys.lock().unwrap() = vec![
        "table:kv_ver?pk=k1".into(),
        "table:kv_ver?pk=absent".into(),
        "table:kv_int?pk=42".into(),
    ];
    store.commit_async_with_meta(&w1, &[], &[ping()], CommitMeta::default()).await.unwrap();
    assert_eq!(
        last_tbl_pre(),
        vec![
            Precondition::TableVersion { table: "kv_int".into(), pk: SqlVal::Int(42), expected: 1 },
            Precondition::TableVersion {
                table: "kv_ver".into(),
                pk: SqlVal::Text("absent".into()),
                expected: 0,
            },
            Precondition::TableVersion {
                table: "kv_ver".into(),
                pk: SqlVal::Text("k1".into()),
                expected: 1,
            },
        ]
    );

    // Expected table versions sent to the backend, per commit attempt.
    let attempt_tbl_versions = || -> Vec<Vec<u64>> {
        let seen = spy.seen_pre.lock().unwrap();
        seen.iter()
            .map(|pre| {
                pre.iter()
                    .filter_map(|p| match p {
                        Precondition::TableVersion { expected, .. } => Some(*expected),
                        _ => None,
                    })
                    .collect()
            })
            .collect()
    };

    // A concurrent mutation of a versioned row trips the recorded pin; the retry re-reads the row.
    *keys.lock().unwrap() = vec!["table:kv_ver?pk=k1".into()];
    *after_read.lock().unwrap() = Some(Box::new(|b| {
        b.commit(
            &[],
            &[CommitOp::TablePut {
                table: "kv_ver".into(),
                pk: SqlVal::Text("k1".into()),
                values: BTreeMap::from([
                    ("id".into(), SqlVal::Text("k1".into())),
                    ("v".into(), SqlVal::Text("v2".into())),
                ]),
                actor: "agent:w2".into(),
                silent: false,
            }],
        )
        .unwrap();
    }));
    spy.seen_pre.lock().unwrap().clear();
    store.commit_async_with_meta(&w1, &[], &[ping()], CommitMeta::default()).await.unwrap();
    assert_eq!(attempt_tbl_versions(), vec![vec![1], vec![2]]);

    // Concurrent insert on absent row (versioned & unversioned) trips recorded `expected: 0`.
    for (tbl, retried) in [("kv_ver", vec![1]), ("kv_unver", vec![])] {
        *keys.lock().unwrap() = vec![format!("table:{tbl}?pk=new1")];
        *after_read.lock().unwrap() = Some(Box::new(move |b| {
            b.commit(
                &[],
                &[CommitOp::TablePut {
                    table: tbl.into(),
                    pk: SqlVal::Text("new1".into()),
                    values: BTreeMap::from([
                        ("id".into(), SqlVal::Text("new1".into())),
                        ("v".into(), SqlVal::Text("race".into())),
                    ]),
                    actor: "agent:w2".into(),
                    silent: false,
                }],
            )
            .unwrap();
        }));
        spy.seen_pre.lock().unwrap().clear();
        store.commit_async_with_meta(&w1, &[], &[ping()], CommitMeta::default()).await.unwrap();
        assert_eq!(attempt_tbl_versions(), vec![vec![0], retried], "{tbl}");
    }

    // Explicit caller TableVersion stays first (and reports its conflict first),
    // while a conflicting recorded TableVersion pin is retained.
    *keys.lock().unwrap() = vec!["table:kv_ver?pk=k1".into()];
    let explicit = Precondition::TableVersion {
        table: "kv_ver".into(),
        pk: SqlVal::Text("k1".into()),
        expected: 99,
    };
    let err = store
        .commit_async_with_meta(&w1, std::slice::from_ref(&explicit), &[ping()], CommitMeta::default())
        .await
        .unwrap_err();
    assert!(
        matches!(&err, CommitError::PreconditionFailed(msg) if msg.contains("expected version 99, got 2")),
        "got {err:?}"
    );
    assert_eq!(
        last_tbl_pre(),
        vec![
            explicit,
            Precondition::TableVersion {
                table: "kv_ver".into(),
                pk: SqlVal::Text("k1".into()),
                expected: 2,
            },
        ]
    );

    // Invalid `?pk=` query forms fail closed.
    for bad in ["table:kv_ver?pk=a&limit=1", "table:kv_ver?pk=a&pk=b", "table:kv_ver?pk="] {
        *keys.lock().unwrap() = vec![bad.into()];
        assert!(store
            .commit_async_with_meta(&w1, &[], &[ping()], CommitMeta::default())
            .await
            .is_err());
    }
}

#[tokio::test]
async fn s0a1_validator_shared_handle_strict_retry_and_serde_bridge() {
    use impromptu_core::{matches_event, StateFn};
    use impromptu_store::{
        host_protected_writes_rules, Caller, CommitAuthResolver, CommitCallerAuth, CommitError,
        CommitMeta, CommitNormalizeContext, CommitNormalizer, CommitPrivilege, CommitProvenance,
        CommitValidateContext, CommitValidator, Node, NodePutReq, PipelineFut, Precondition,
        ProtectedWrites, ProtectedWritesRules, ReadAuthContext, StoreEvent, StoreOpenResult,
        StoreRead, StoreReadResult, StoreServerAuth, StoreSessionAuth, EVENT_STORE_COMMIT_BEFORE,
    };
    use std::sync::{Arc, Mutex};

    struct DenyTagValidator {
        name: &'static str,
        tag: &'static str,
        as_conflict: bool,
    }
    impl CommitValidator for DenyTagValidator {
        fn name(&self) -> &str {
            self.name
        }
        fn validate<'a>(
            &'a self,
            _ctx: &'a CommitValidateContext,
            _pre: &'a [Precondition],
            ops: &'a [CommitOp],
            _state: &'a Option<StateFn>,
        ) -> PipelineFut<'a, Result<(), CommitError>> {
            Box::pin(async move {
                for op in ops {
                    if let CommitOp::PutNode { tags, .. } = op {
                        if tags.iter().any(|t| t == self.tag) {
                            return Err(if self.as_conflict {
                                CommitError::PreconditionFailed(format!("conflict:{}", self.name))
                            } else {
                                CommitError::PermissionDenied(format!("denied:{}", self.name))
                            });
                        }
                    }
                }
                Ok(())
            })
        }
    }

    struct TagNormalizer;
    impl CommitNormalizer for TagNormalizer {
        fn name(&self) -> &str {
            "keep_norm"
        }
        fn normalize<'a>(
            &'a self,
            ctx: &'a CommitNormalizeContext,
            _state: &'a StateFn,
            ops: &'a mut [CommitOp],
        ) -> PipelineFut<'a, Result<(), CommitError>> {
            Box::pin(async move {
                for op in ops.iter_mut() {
                    if let CommitOp::PutNode { body, .. } = op {
                        body["norm_ts"] = json!(ctx.server_now_ms);
                    }
                }
                Ok(())
            })
        }
    }

    // `host_protected_writes_rules()` stays domain-free.
    let host_rules = host_protected_writes_rules();
    for forbidden in ["waiting:", "attention:", "diff:", "change:", "view:"] {
        assert!(!host_rules.mutable_tag_prefixes.iter().any(|p| p == forbidden));
        assert!(!host_rules.store_mutable_tag_prefixes.iter().any(|p| p == forbidden));
    }

    // Both-order `update_protected_writes` + `CommitValidator`, short-circuit, and 0 extra hooks.
    let store = Store::from_backend(Arc::new(impromptu_store::MemoryBackend::new()));
    let count_before = |s: &Store| {
        s.hooks()
            .unwrap()
            .context_snapshot()
            .funcs
            .iter()
            .filter(|f| matches_event(&f.on, EVENT_STORE_COMMIT_BEFORE))
            .count()
    };
    assert_eq!(count_before(&store), 1);
    store
        .register_commit_validator(Arc::new(DenyTagValidator {
            name: "v_before",
            tag: "deny-a",
            as_conflict: false,
        }))
        .unwrap();
    assert!(store
        .update_protected_writes(|pw| {
            pw.extend_rules(ProtectedWritesRules {
                mutable_tag_prefixes: vec!["custom:".into()],
                ..Default::default()
            });
        })
        .unwrap());
    // No-op short-circuit returns Ok(false) and preserves validators.
    assert!(!store.update_protected_writes(|_| {}).unwrap());
    // Registering inside `update_protected_writes` returns Ok(true) despite equal rule fields.
    assert!(store
        .update_protected_writes(|pw| {
            pw.register_commit_validator(Arc::new(DenyTagValidator {
                name: "v_inside",
                tag: "deny-b",
                as_conflict: true,
            }))
            .unwrap();
        })
        .unwrap());
    // Registering after `update_protected_writes` and replacing `*pw` both preserve all 3.
    store
        .register_commit_validator(Arc::new(DenyTagValidator {
            name: "v_after",
            tag: "deny-c",
            as_conflict: false,
        }))
        .unwrap();
    assert!(store.update_protected_writes(|pw| *pw = ProtectedWrites::default()).unwrap());
    assert!(store
        .update_protected_writes(|pw| pw.mutable_tag_prefixes.push("custom:".into()))
        .unwrap());
    assert_eq!(count_before(&store), 1, "0 extra store.commit.before hooks");
    assert_eq!(store.commit_validator_names(), vec!["v_before", "v_inside", "v_after"]);

    let w1 = Caller::agent("w1").unwrap();
    let put = |id: &str, tag: &str| CommitOp::PutNode {
        id: Some(id.into()),
        tags: vec![tag.into()],
        owner: "agent:w1".into(),
        body: json!({}),
    };
    assert!(matches!(
        store.commit_async_with_meta(&w1, &[], &[put("a", "deny-a")], CommitMeta::default()).await,
        Err(CommitError::PermissionDenied(ref m)) if m == "denied:v_before"
    ));
    assert!(matches!(
        store.commit_async_with_meta(&w1, &[], &[put("b", "deny-b")], CommitMeta::default()).await,
        Err(CommitError::PreconditionFailed(ref m)) if m == "conflict:v_inside"
    ));
    assert!(matches!(
        store.commit_async_with_meta(&w1, &[], &[put("c", "deny-c")], CommitMeta::default()).await,
        Err(CommitError::PermissionDenied(ref m)) if m == "denied:v_after"
    ));

    // `scoped_store` uses `clone_live_protected_writes()` (preserving live prefixes + validators).
    let sess = StoreSessionAuth::for_principal(StoreServerAuth::unarmed(), "agent:w1").unwrap();
    let scoped = sess.scoped_store(store.clone());
    assert_eq!(scoped.protected_writes().mutable_tag_prefixes, vec!["status:", "custom:"]);
    assert_eq!(
        scoped.protected_writes().commit_validator_names(),
        vec!["v_before", "v_inside", "v_after"]
    );

    // `with_protected_writes` preserves `CommitNormalizer`s and `ctx.extensions` (CommitAuthResolver).
    store.register_commit_normalizer(Arc::new(TagNormalizer)).unwrap();
    store
        .hooks()
        .unwrap()
        .mutate_context(|ctx| {
            ctx.extensions.insert(CommitAuthResolver::new(|_, _| {
                Ok(Some(CommitCallerAuth {
                    privilege: CommitPrivilege::Owner,
                    provenance: None,
                    initiating_principal: None,
                }))
            }));
            Ok(())
        })
        .unwrap();
    let rebuilt = store.clone().with_protected_writes(scoped.protected_writes().clone());
    assert!(rebuilt.has_commit_normalizer("keep_norm"));
    assert!(rebuilt
        .hooks()
        .unwrap()
        .context_snapshot()
        .extensions
        .get::<CommitAuthResolver>()
        .is_some());
    let agent_priv = Arc::new(Mutex::new(None));
    let ap = Arc::clone(&agent_priv);
    struct RecordAgentPriv(Arc<Mutex<Option<(CommitPrivilege, i64)>>>);
    impl CommitValidator for RecordAgentPriv {
        fn name(&self) -> &str {
            "rec_priv"
        }
        fn validate<'a>(
            &'a self,
            ctx: &'a CommitValidateContext,
            _pre: &'a [Precondition],
            ops: &'a [CommitOp],
            _state: &'a Option<StateFn>,
        ) -> PipelineFut<'a, Result<(), CommitError>> {
            Box::pin(async move {
                if let Some(CommitOp::PutNode { body, .. }) = ops.first() {
                    assert_eq!(body["norm_ts"], json!(ctx.server_now_ms));
                }
                *self.0.lock().unwrap() = Some((ctx.auth.privilege, ctx.server_now_ms));
                Ok(())
            })
        }
    }
    rebuilt.register_commit_validator(Arc::new(RecordAgentPriv(ap))).unwrap();
    rebuilt
        .commit_async_with_meta(&w1, &[], &[put("ok-1", "note")], CommitMeta::default())
        .await
        .unwrap();
    assert_eq!(agent_priv.lock().unwrap().unwrap().0, CommitPrivilege::None);
    assert!(!store.has_commit_validator("rec_priv"), "clone must not alias original");
    let no_pw = rebuilt.clone().without_protected_writes();
    assert!(no_pw
        .register_commit_validator(Arc::new(DenyTagValidator {
            name: "nope",
            tag: "x",
            as_conflict: false,
        }))
        .is_err());

    // Strict-first `(true, None)` -> `(mu, p.min(cp))` retry on human `PermissionDenied`.
    let mu_store = Store::from_backend(Arc::new(impromptu_store::MemoryBackend::new()));
    mu_store
        .node_put(
            &Caller::store(),
            NodePutReq {
                id: Some("human:alice".into()),
                tags: vec!["human".into(), "role:owner".into()],
                body: json!({}),
                expected_version: None,
            },
        )
        .unwrap();
    let seen_tiers = Arc::new(Mutex::new(Vec::new()));
    struct RequireOwner(Arc<Mutex<Vec<(bool, CommitPrivilege)>>>);
    impl CommitValidator for RequireOwner {
        fn name(&self) -> &str {
            "req_owner"
        }
        fn validate<'a>(
            &'a self,
            ctx: &'a CommitValidateContext,
            _pre: &'a [Precondition],
            _ops: &'a [CommitOp],
            _state: &'a Option<StateFn>,
        ) -> PipelineFut<'a, Result<(), CommitError>> {
            Box::pin(async move {
                self.0.lock().unwrap().push((true, ctx.auth.privilege));
                if ctx.auth.privilege < CommitPrivilege::Owner {
                    return Err(CommitError::PermissionDenied("need owner".into()));
                }
                Ok(())
            })
        }
    }
    mu_store
        .register_commit_validator(Arc::new(RequireOwner(Arc::clone(&seen_tiers))))
        .unwrap();
    let alice = Caller::human("alice").unwrap();
    let a_op = CommitOp::EmitEvent {
        kind: "a.ev".into(),
        actor: "human:alice".into(),
        target: "role:lead".into(),
        payload: json!({}),
    };
    mu_store
        .commit_async_with_meta(&alice, &[], std::slice::from_ref(&a_op), CommitMeta::default())
        .await
        .unwrap();
    assert_eq!(
        std::mem::take(&mut *seen_tiers.lock().unwrap()),
        vec![(true, CommitPrivilege::None), (true, CommitPrivilege::Owner)]
    );
    let clamped_err = mu_store
        .commit_async_with_meta(
            &alice,
            &[],
            std::slice::from_ref(&a_op),
            CommitMeta { caller_privilege: Some(CommitPrivilege::Admin), ..Default::default() },
        )
        .await
        .unwrap_err();
    assert!(matches!(clamped_err, CommitError::PermissionDenied(_)));
    assert_eq!(
        std::mem::take(&mut *seen_tiers.lock().unwrap()),
        vec![(true, CommitPrivilege::None), (true, CommitPrivilege::Admin)]
    );
    let none_err = mu_store
        .commit_async_with_meta(
            &alice,
            &[],
            std::slice::from_ref(&a_op),
            CommitMeta { caller_privilege: Some(CommitPrivilege::None), ..Default::default() },
        )
        .await
        .unwrap_err();
    assert!(matches!(none_err, CommitError::PermissionDenied(_)));
    assert_eq!(
        std::mem::take(&mut *seen_tiers.lock().unwrap()),
        vec![(true, CommitPrivilege::None)]
    );

    // All pipeline boundary types round-trip through serde_json (`split_store_sqlite` bridge);
    // `CommitMeta.wake_verified` stays `#[serde(skip)]`, and empty `mutable_tag_prefixes` is omitted.
    let auth = CommitCallerAuth {
        privilege: CommitPrivilege::Admin,
        provenance: Some(CommitProvenance::Directive),
        initiating_principal: Some("human:alice".into()),
    };
    let nctx = CommitNormalizeContext {
        caller: alice.clone(),
        server_now_ms: 123,
        meta: CommitMeta { wake_verified: true, ..Default::default() },
        caller_auth: Some(auth.clone()),
    };
    let nctx_json = serde_json::to_value(&nctx).unwrap();
    assert!(nctx_json["meta"].get("wake_verified").is_none());
    let mut nctx_rt: CommitNormalizeContext = serde_json::from_value(nctx_json).unwrap();
    assert!(!nctx_rt.meta.wake_verified);
    nctx_rt.meta.wake_verified = nctx.meta.wake_verified;
    assert_eq!(nctx_rt, nctx);

    let vctx = CommitValidateContext {
        caller: alice,
        server_now_ms: 123,
        auth,
        meta: CommitMeta::default(),
        mutable_tag_prefixes: vec!["status:".into()],
    };
    assert_eq!(
        serde_json::from_value::<CommitValidateContext>(serde_json::to_value(&vctx).unwrap())
            .unwrap(),
        vctx
    );
    let rctx = ReadAuthContext { principal: "human:alice".into(), is_human: true};
    assert_eq!(
        serde_json::from_value::<ReadAuthContext>(serde_json::to_value(&rctx).unwrap()).unwrap(),
        rctx
    );
    assert_eq!(
        serde_json::from_value::<ProtectedWritesRules>(
            serde_json::to_value(&host_rules).unwrap()
        )
        .unwrap(),
        host_rules
    );
    let _ = serde_json::from_value::<CommitError>(
        serde_json::to_value(CommitError::PermissionDenied("x".into())).unwrap(),
    )
    .unwrap();
    let _ = serde_json::from_value::<StoreRead>(serde_json::to_value(StoreRead::HeadSeq).unwrap())
        .unwrap();
    let _ = serde_json::from_value::<StoreReadResult>(
        serde_json::to_value(StoreReadResult::HeadSeq(1)).unwrap(),
    )
    .unwrap();
    let _ = serde_json::from_value::<Node>(
        serde_json::to_value(rebuilt.node_get("ok-1").unwrap().unwrap()).unwrap(),
    )
    .unwrap();
    let _ = serde_json::from_value::<StoreEvent>(
        serde_json::to_value(StoreEvent {
            seq: 1,
            kind: "k".into(),
            actor: "agent:w1".into(),
            target: "role:lead".into(),
            payload: json!({}),
            created_at: 0,
            client_op_id: None,
        })
        .unwrap(),
    )
    .unwrap();
    let open_json = serde_json::to_value(StoreOpenResult::default()).unwrap();
    assert!(open_json.get("mutable_tag_prefixes").is_none());
}

#[tokio::test]
async fn s0a1_for_principal_read_authorizer_and_scoped_store() {
    use impromptu_store::{
        Caller, ColSpec, ColType, Handle, IncomingSummarySpec, IncomingTreeQuery, MemoryBackend,
        Node, Precondition, ReadAuthContext, ReadAuthorizer, SessionReadPolicy, SqlVal,
        StoreBackend, StoreEvent, StoreRead, StoreReadFn, StoreReadResult, StoreServerAuth,
        StoreSessionAuth, TableQuery, TableSpec, TaggedPageQuery, OMITTED_ACTOR,
    };
    use std::collections::{BTreeMap, HashMap};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    // `for_principal` validation & non-unarmed guarantee when `secret == None`.
    let unarmed = StoreServerAuth::unarmed();
    assert!(unarmed.secret().is_none());
    for bad in ["", "   ", OMITTED_ACTOR, "store", " store ", "human"] {
        assert!(StoreSessionAuth::for_principal(unarmed.clone(), bad).is_err(), "bad={bad:?}");
    }
    let w1_sess = StoreSessionAuth::for_principal(unarmed.clone(), "w1").unwrap();
    assert!(!w1_sess.is_admin_or_unarmed());
    assert!(matches!(
        w1_sess.read_policy(),
        SessionReadPolicy::Principal { ref bound, is_human: false, .. } if bound == "agent:w1"
    ));
    assert!(w1_sess.verify_hello(None, None).is_err(), "cannot downgrade to Unarmed");
    assert!(!w1_sess.is_admin_or_unarmed());

    let mu_auth = StoreServerAuth::unarmed();
    assert!(StoreSessionAuth::for_principal(mu_auth.clone(), "human:owner").is_ok());
    assert!(StoreSessionAuth::for_principal(mu_auth.clone(), "human:OWNER").is_err());
    assert!(StoreSessionAuth::for_principal(mu_auth.clone(), "human").is_err());
    assert!(StoreSessionAuth::for_principal(mu_auth.clone(), "human:alice").is_ok());

    struct TestAuthz {
        allow_secret_ch: AtomicBool,
    }
    impl ReadAuthorizer for TestAuthz {
        fn name(&self) -> &str {
            "test_authz"
        }
        fn enforces_rbac(&self, _read: Option<&StoreReadFn<'_>>) -> Result<bool, String> {
            Ok(true)
        }
        fn allows_owner_only(
            &self,
            ctx: &ReadAuthContext,
            _read: Option<&StoreReadFn<'_>>,
        ) -> Result<bool, String> {
            Ok(ctx.principal == "human:alice")
        }
        fn can_read_node(
            &self,
            _ctx: &ReadAuthContext,
            node: &Node,
            read: Option<&StoreReadFn<'_>>,
        ) -> Result<bool, String> {
            if node.has_tag("needs-read") {
                let rf = read.ok_or_else(|| "backend reader required".to_string())?;
                return Ok(matches!(
                    rf(StoreRead::Node { id: "acl-flag".into() })?,
                    StoreReadResult::Node(Some(_))
                ));
            }
            if node.has_tag("channel:secret") {
                return Ok(self.allow_secret_ch.load(Ordering::SeqCst));
            }
            Ok(true)
        }
        fn can_read_table(
            &self,
            ctx: &ReadAuthContext,
            table: &str,
            read: Option<&StoreReadFn<'_>>,
        ) -> Result<bool, String> {
            if table == "dyn_tbl" {
                let rf = read.ok_or_else(|| "backend reader required".to_string())?;
                let _ = rf(StoreRead::HeadSeq)?;
                return Ok(true);
            }
            Ok(table != "secret_tbl" || ctx.principal == "human:alice")
        }
        fn can_read_event(
            &self,
            _ctx: &ReadAuthContext,
            event: &StoreEvent,
            _read: &StoreReadFn<'_>,
        ) -> Result<bool, String> {
            if event.payload.get("channel") == Some(&json!("secret")) {
                return Ok(self.allow_secret_ch.load(Ordering::SeqCst));
            }
            Ok(true)
        }
        fn on_event(&self, event: &StoreEvent) -> bool {
            if event.kind == "acl.revoke" {
                self.allow_secret_ch.store(false, Ordering::SeqCst);
                return true;
            }
            false
        }
    }

    let be: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let mk_spec = |name: &str| TableSpec {
        name: name.into(),
        primary_key: "id".into(),
        columns: vec![ColSpec::new("id", ColType::Text)],
        indexes: vec![],
        versioned: false,
    };
    let secret_spec = mk_spec("secret_tbl");
    let dyn_spec = mk_spec("dyn_tbl");
    be.ensure_table_spec(&secret_spec).unwrap();
    be.ensure_table_spec(&dyn_spec).unwrap();
    let store = Store::from_backend_unhooked(Arc::clone(&be));
    let alice = Caller::human("alice").unwrap();
    store
        .commit_as(
            &alice,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("acl-flag".into()),
                    tags: vec!["meta".into()],
                    owner: alice.principal.clone(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("root".into()),
                    tags: vec!["item".into()],
                    owner: alice.principal.clone(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("child-pub".into()),
                    tags: vec!["item".into(), "needs-read".into()],
                    owner: alice.principal.clone(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("child-sec".into()),
                    tags: vec!["item".into(), "channel:secret".into()],
                    owner: alice.principal.clone(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("own-only".into()),
                    tags: vec!["item".into(), "visibility:owner_only".into()],
                    owner: alice.principal.clone(),
                    body: json!({}),
                },
                CommitOp::PutEdge {
                    src: "child-pub".into(),
                    dst: Handle::Node("root".into()),
                    kind: Some("reply_to".into()),
                    actor: alice.principal.clone(),
                },
                CommitOp::PutEdge {
                    src: "child-sec".into(),
                    dst: Handle::Node("root".into()),
                    kind: Some("reply_to".into()),
                    actor: alice.principal.clone(),
                },
                CommitOp::TablePut {
                    table: "dyn_tbl".into(),
                    pk: SqlVal::Text("d1".into()),
                    values: BTreeMap::from([("id".into(), SqlVal::Text("d1".into()))]),
                    actor: alice.principal.clone(),
                    silent: true,
                },
            ],
        )
        .unwrap();

    let authz = Arc::new(TestAuthz { allow_secret_ch: AtomicBool::new(false) });
    let server = mu_auth.with_read_authorizer(Arc::clone(&authz) as Arc<dyn ReadAuthorizer>);
    let bob_sess = StoreSessionAuth::for_principal(server.clone(), "human:bob").unwrap();
    let bob_pol = bob_sess.read_policy();

    // `authorize_commit_for_store` enforces bound principal, rejects spoof/`store`/`delegated_tags`.
    let (c, dt) = bob_sess
        .authorize_commit_for_store(Some(&store), Some("human:bob"), &[], &[])
        .await
        .unwrap();
    assert_eq!(c.principal, "human:bob");
    assert!(dt.is_empty());
    assert!(bob_sess
        .authorize_commit_for_store(Some(&store), Some("human:alice"), &[], &[])
        .await
        .is_err());
    assert!(bob_sess
        .authorize_commit_for_store(Some(&store), Some("store"), &[], &[])
        .await
        .is_err());
    assert!(bob_sess
        .authorize_commit_for_store(Some(&store), None, &[], &["role:worker".into()])
        .await
        .is_err());

    // `is_node_visible` / `is_table_readable` fail closed when `read == None` errors.
    let child_pub = store.node_get("child-pub").unwrap().unwrap();
    assert!(!bob_pol.is_node_visible(&child_pub));
    assert!(bob_pol.is_node_visible_for_backend(be.as_ref(), &child_pub).unwrap());
    assert!(!bob_pol.is_table_readable("secret_tbl"));
    assert!(!bob_pol.is_table_readable("dyn_tbl"));
    assert!(bob_pol.is_table_readable_for_backend(be.as_ref(), "dyn_tbl").unwrap());

    // `authorize_scratch_request` and `authorize_commit_nodes` (owner_only probe by Member human).
    let bad_scratch = ScratchCommitRequest { tables: vec![secret_spec.clone()], ..Default::default() };
    assert!(bob_pol.authorize_scratch_request(&bad_scratch).is_err());
    let dyn_scratch = ScratchCommitRequest { tables: vec![dyn_spec.clone()], ..Default::default() };
    assert!(bob_pol.authorize_scratch_request(&dyn_scratch).is_err());
    assert!(bob_pol.authorize_scratch_request_for_backend(be.as_ref(), &dyn_scratch).is_ok());
    assert!(bob_pol
        .authorize_commit_nodes(
            be.as_ref(),
            &[Precondition::NodeVersion { id: "own-only".into(), expected: 1 }],
            &[],
        )
        .is_err());

    // `execute_read`, `filter_read_result`, `execute_try_read_table`, `execute_*_page`, `incoming_tree`.
    let alice_pol = StoreSessionAuth::for_principal(server.clone(), "human:alice")
        .unwrap()
        .read_policy();
    let own_only = store.node_get("own-only").unwrap().unwrap();
    assert!(alice_pol.is_node_visible(&own_only));
    assert!(!bob_pol.is_node_visible(&own_only));
    assert!(alice_pol.execute_read(be.as_ref(), StoreRead::Node { id: "own-only".into() }).is_ok());
    assert!(bob_pol.execute_read(be.as_ref(), StoreRead::Node { id: "own-only".into() }).is_err());
    assert!(bob_pol.execute_read(be.as_ref(), StoreRead::Node { id: "child-sec".into() }).is_err());
    let mut cache = HashMap::new();
    let raw_nodes = StoreReadResult::Nodes(vec![
        child_pub,
        store.node_get("child-sec").unwrap().unwrap(),
    ]);
    let filtered = bob_pol
        .filter_read_result(be.as_ref(), &StoreRead::HeadSeq, raw_nodes, &mut cache)
        .unwrap();
    assert!(matches!(filtered, StoreReadResult::Nodes(ref ns) if ns.len() == 1 && ns[0].id == "child-pub"));
    assert!(bob_pol
        .execute_try_read_table(
            be.as_ref(),
            &secret_spec,
            StoreRead::TableQuery { table: "secret_tbl".into(), query: TableQuery::new() },
        )
        .is_err());
    assert!(bob_pol
        .execute_try_read_table(
            be.as_ref(),
            &dyn_spec,
            StoreRead::TableQuery { table: "dyn_tbl".into(), query: TableQuery::new() },
        )
        .unwrap()
        .is_some());

    let active_ids: Vec<String> = bob_pol
        .execute_active_nodes_page(be.as_ref(), None, 50)
        .unwrap()
        .into_iter()
        .map(|n| n.id)
        .collect();
    assert_eq!(active_ids, vec!["acl-flag", "child-pub", "root"]);

    let page = bob_pol
        .execute_tagged_page(
            be.as_ref(),
            &TaggedPageQuery {
                tag: "item".into(),
                incoming_summary: Some(IncomingSummarySpec {
                    edge_kinds: vec!["reply_to".into()],
                    max_owners: 4,
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .unwrap();
    let mut page_ids: Vec<&str> = page.items.iter().map(|it| it.node.id.as_str()).collect();
    page_ids.sort_unstable();
    assert_eq!(page_ids, vec!["child-pub", "root"]);
    let root_item = page.items.iter().find(|it| it.node.id == "root").unwrap();
    assert_eq!(root_item.incoming_summary.as_ref().unwrap().count, 1);

    let tree = bob_pol
        .execute_incoming_tree(
            be.as_ref(),
            &IncomingTreeQuery {
                root_id: "root".into(),
                edge_kinds: vec!["reply_to".into()],
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(tree.items.len(), 1);
    assert_eq!(tree.items[0].node.id, "child-pub");
    assert!(bob_pol
        .execute_incoming_tree(
            be.as_ref(),
            &IncomingTreeQuery { root_id: "child-sec".into(), ..Default::default() },
        )
        .is_err());

    // `scoped_store` enforces `ReadAuthorizer` on reads & pages.
    let scoped = bob_sess.scoped_store(store.clone());
    assert!(scoped.node_get("child-sec").is_err());
    assert!(scoped.node_get("own-only").is_err());
    assert!(scoped.node_get("child-pub").unwrap().is_some());
    assert_eq!(scoped.backend().active_nodes_page(None, 50).unwrap().len(), 3);

    // `on_event` clears cached node visibility immediately; inline channel on deleted node is gated.
    authz.allow_secret_ch.store(true, Ordering::SeqCst);
    let sec_tick = StoreEvent {
        seq: 10,
        kind: "note.tick".into(),
        actor: "human:alice".into(),
        target: "node:child-sec".into(),
        payload: json!({}),
        created_at: 1,
        client_op_id: None,
    };
    let revoke_ev = StoreEvent {
        seq: 11,
        kind: "acl.revoke".into(),
        actor: "human:alice".into(),
        target: "role:lead".into(),
        payload: json!({}),
        created_at: 2,
        client_op_id: None,
    };
    let mut ev_cache = HashMap::new();
    assert!(bob_pol.is_event_visible(be.as_ref(), &sec_tick, &mut ev_cache).unwrap());
    assert!(bob_pol.is_event_visible(be.as_ref(), &revoke_ev, &mut ev_cache).unwrap());
    assert!(!bob_pol.is_event_visible(be.as_ref(), &sec_tick, &mut ev_cache).unwrap());

    let del_ch_ev = |ch: &str| StoreEvent {
        seq: 12,
        kind: "node.deleted".into(),
        actor: "human:alice".into(),
        target: "gone-1".into(),
        payload: json!({"id": "gone-1", "channel": ch, "visibility": []}),
        created_at: 3,
        client_op_id: None,
    };
    assert!(bob_pol.is_event_visible(be.as_ref(), &del_ch_ev("general"), &mut ev_cache).unwrap());
    assert!(!bob_pol.is_event_visible(be.as_ref(), &del_ch_ev("secret"), &mut ev_cache).unwrap());

    // SingleUser owner sees their own deleted private node.
    let su_owner = StoreSessionAuth::for_principal(unarmed, "human:owner").unwrap().read_policy();
    let owner_priv_del = StoreEvent {
        seq: 13,
        kind: "node.deleted".into(),
        actor: "store".into(),
        target: "gone-own-priv".into(),
        payload: json!({"id": "gone-own-priv", "owner": "human:owner", "visibility": ["private"]}),
        created_at: 4,
        client_op_id: None,
    };
    assert!(su_owner.is_event_visible(be.as_ref(), &owner_priv_del, &mut HashMap::new()).unwrap());
    assert!(!w1_sess
        .read_policy()
        .is_event_visible(be.as_ref(), &owner_priv_del, &mut HashMap::new())
        .unwrap());
}

#[test]
fn s0a1_execute_read_paginates_events_past_hidden_and_r2_read_policy() {
    use impromptu_core::rpc::RpcErrorCode;
    use impromptu_store::policy::check_node_visibility_write;
    use impromptu_store::{
        node_has_visibility_marker, Caller, CommitError, CommitResult, EventFilter, EventQuery,
        Handle, MemoryBackend, Node, NodeTagEntry, ReadAuthContext, ReadAuthorizer, RowData,
        StoreBackend, StoreEvent, StoreRead, StoreReadFn, StoreReadResult, StoreServerAuth,
        StoreSessionAuth, StoreSnapshot, StoreSubscription, TableSchema, TagCount,
        MAX_EVENT_QUERY_CLAUSES,
    };
    use std::collections::{BTreeMap, HashMap};
    use std::sync::{Arc, Mutex};

    struct DenySecretEvent;
    impl ReadAuthorizer for DenySecretEvent {
        fn name(&self) -> &str {
            "deny_secret_event"
        }
        fn can_read_event(
            &self,
            _ctx: &ReadAuthContext,
            event: &StoreEvent,
            _read: &StoreReadFn<'_>,
        ) -> Result<bool, String> {
            Ok(event.payload.get("channel") != Some(&json!("secret")))
        }
    }

    type EventReadCall = (&'static str, u64, Option<u64>, Option<usize>);
    struct RecordingBackend {
        inner: Arc<MemoryBackend>,
        event_reads: Mutex<Vec<EventReadCall>>,
        stuck_seq: Option<u64>,
    }
    impl StoreBackend for RecordingBackend {
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(schema)
        }
        fn commit(
            &self,
            pre: &[impromptu_store::Precondition],
            ops: &[CommitOp],
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit(pre, ops)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            match &req {
                StoreRead::EventsSince { since_seq, limit } => {
                    self.event_reads.lock().unwrap().push(("since", *since_seq, None, *limit));
                    if let Some(seq) = self.stuck_seq {
                        let n = limit.unwrap_or(1);
                        return Ok(StoreReadResult::Events(vec![
                            StoreEvent {
                                seq,
                                kind: "note.hidden".into(),
                                actor: "agent:w2".into(),
                                target: "gone-stuck".into(),
                                payload: json!({}),
                                created_at: 1,
                                client_op_id: None,
                            };
                            n
                        ]));
                    }
                }
                StoreRead::EventsQuery { query } => {
                    self.event_reads.lock().unwrap().push((
                        "query",
                        query.since_seq,
                        query.max_seq,
                        query.limit,
                    ));
                    if let Some(seq) = self.stuck_seq {
                        let n = query.limit.unwrap_or(1);
                        return Ok(StoreReadResult::Events(vec![
                            StoreEvent {
                                seq,
                                kind: "note.hidden".into(),
                                actor: "agent:w2".into(),
                                target: "gone-stuck".into(),
                                payload: json!({}),
                                created_at: 1,
                                client_op_id: None,
                            };
                            n
                        ]));
                    }
                }
                _ => {}
            }
            self.inner.read(req)
        }
        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
    }

    let unwrap_events = |res: StoreReadResult| match res {
        StoreReadResult::Events(evs) => evs,
        other => panic!("expected Events, got {other:?}"),
    };

    // 1. Leading hidden deleted-node puts, foreign private events, legacy metadata-less
    //    `node.deleted`, and `ReadAuthorizer`-denied event before visible `node.deleted`,
    //    followed by visible own-private `node.put` and trailing hidden events.
    let mem = Arc::new(MemoryBackend::new());
    let store = Store::from_backend(Arc::clone(&mem) as Arc<dyn StoreBackend>);
    store.seed_owner("human:owner").unwrap();
    let w1 = Caller::agent("w1").unwrap();
    let w2 = Caller::agent("w2").unwrap();
    let owner = Caller::human("owner").unwrap();

    // seq 1-2: metadata-less `node.put`s for `ephem-1` (hidden once deleted).
    store
        .commit_as(
            &w1,
            &[],
            &[CommitOp::PutNode {
                id: Some("ephem-1".into()),
                tags: vec!["item".into()],
                owner: w1.principal.clone(),
                body: json!({"state": "active"}),
            }],
        )
        .unwrap();
    store
        .commit_as(
            &w1,
            &[],
            &[CommitOp::PutNode {
                id: Some("ephem-1".into()),
                tags: vec!["item".into()],
                owner: w1.principal.clone(),
                body: json!({"state": "retired"}),
            }],
        )
        .unwrap();
    // seq 3-4: foreign private `node.put` (inline body visibility) + `node.deleted`.
    store
        .commit_as(
            &w2,
            &[],
            &[CommitOp::PutNode {
                id: Some("priv-w2".into()),
                tags: vec!["item".into()],
                owner: w2.principal.clone(),
                body: json!({"visibility": "private", "secret": "x"}),
            }],
        )
        .unwrap();
    store
        .commit_as(
            &w2,
            &[],
            &[CommitOp::DeleteNode { id: "priv-w2".into(), actor: w2.principal.clone() }],
        )
        .unwrap();
    // seq 5: legacy metadata-less `node.deleted` for absent node.
    // seq 6: `ReadAuthorizer`-denied event with inline channel.
    store
        .commit_as(
            &Caller::store(),
            &[],
            &[
                CommitOp::EmitEvent {
                    kind: "node.deleted".into(),
                    actor: owner.principal.clone(),
                    target: "legacy-gone".into(),
                    payload: json!({"id": "legacy-gone", "tags": ["item"]}),
                },
                CommitOp::EmitEvent {
                    kind: "note.ping".into(),
                    actor: owner.principal.clone(),
                    target: "gone-sec".into(),
                    payload: json!({"channel": "secret"}),
                },
            ],
        )
        .unwrap();
    // seq 7: visible `node.deleted` (`visibility: []`) for `ephem-1`.
    let del_seq = store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::DeleteNode { id: "ephem-1".into(), actor: owner.principal.clone() }],
        )
        .unwrap()
        .head_seq;
    // seq 8: hidden gap event.
    store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::EmitEvent {
                kind: "note.gap".into(),
                actor: owner.principal.clone(),
                target: "gone-gap".into(),
                payload: json!({}),
            }],
        )
        .unwrap();
    // seq 9: visible own-private `node.put` (later deleted at seq 10, so `omit_payload_body`
    // must retain `body` during visibility filtering and strip it from survivors).
    let own_put_seq = store
        .commit_as(
            &w1,
            &[],
            &[CommitOp::PutNode {
                id: Some("priv-w1".into()),
                tags: vec!["item".into()],
                owner: w1.principal.clone(),
                body: json!({"visibility": "private", "note": "mine"}),
            }],
        )
        .unwrap()
        .head_seq;
    let own_del_seq = store
        .commit_as(
            &w1,
            &[],
            &[CommitOp::DeleteNode { id: "priv-w1".into(), actor: w1.principal.clone() }],
        )
        .unwrap()
        .head_seq;
    // seq 11-12: trailing hidden events (foreign private + legacy metadata-less).
    store
        .commit_as(
            &Caller::store(),
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("priv-w2-tail".into()),
                    tags: vec!["item".into()],
                    owner: w2.principal.clone(),
                    body: json!({"visibility": "private", "secret": "y"}),
                },
                CommitOp::EmitEvent {
                    kind: "node.deleted".into(),
                    actor: w2.principal.clone(),
                    target: "legacy-tail".into(),
                    payload: json!({"id": "legacy-tail"}),
                },
            ],
        )
        .unwrap();

    let srv_auth = StoreServerAuth::unarmed().with_read_authorizer(Arc::new(DenySecretEvent));
    let w1_sess = StoreSessionAuth::for_principal(srv_auth, "agent:w1").unwrap();
    let w1_pol = w1_sess.read_policy();
    let rec = RecordingBackend {
        inner: Arc::clone(&mem),
        event_reads: Mutex::new(Vec::new()),
        stuck_seq: None,
    };

    // `EventsSince` with `limit: Some(1)` and `Some(0)` (clamped to 1) skips seq 1..=6.
    for lim in [Some(1), Some(0)] {
        let got = unwrap_events(
            w1_pol.execute_read(&rec, StoreRead::EventsSince { since_seq: 0, limit: lim }).unwrap(),
        );
        assert_eq!(got.len(), 1, "lim={lim:?}");
        assert_eq!(got[0].seq, del_seq);
        assert_eq!(got[0].kind, "node.deleted");
        assert_eq!(got[0].payload["visibility"], json!([]));
    }
    // `scoped_store` shares the same pagination path.
    let scoped = w1_sess.scoped_store(store.clone());
    let scoped_first = scoped.events_since(0, Some(1)).unwrap();
    assert_eq!(scoped_first.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![del_seq]);

    // Visible-first `EventsSince` does not over-fetch and stays on `StoreRead::EventsSince`.
    rec.event_reads.lock().unwrap().clear();
    let hit = unwrap_events(
        w1_pol
            .execute_read(&rec, StoreRead::EventsSince { since_seq: del_seq - 1, limit: Some(1) })
            .unwrap(),
    );
    assert_eq!(hit.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![del_seq]);
    assert_eq!(*rec.event_reads.lock().unwrap(), vec![("since", del_seq - 1, None, Some(1))]);

    // Full page across hidden gap, then partial page, then exhaustion past trailing hidden rows.
    let page2 = unwrap_events(
        w1_pol.execute_read(&rec, StoreRead::EventsSince { since_seq: 0, limit: Some(2) }).unwrap(),
    );
    assert_eq!(page2.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![del_seq, own_put_seq]);
    let page_rest = unwrap_events(
        w1_pol
            .execute_read(&rec, StoreRead::EventsSince { since_seq: own_put_seq, limit: Some(2) })
            .unwrap(),
    );
    assert_eq!(page_rest.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![own_del_seq]);
    let exhausted = unwrap_events(
        w1_pol
            .execute_read(&rec, StoreRead::EventsSince { since_seq: own_del_seq, limit: Some(1) })
            .unwrap(),
    );
    assert!(exhausted.is_empty());

    // `EventsQuery` ASC: skips hidden, retains body for filter then strips it, honors `max_seq`.
    let q_asc = unwrap_events(
        w1_pol
            .execute_read(
                &rec,
                StoreRead::EventsQuery {
                    query: EventQuery {
                        since_seq: 0,
                        omit_payload_body: true,
                        limit: Some(2),
                        ..Default::default()
                    },
                },
            )
            .unwrap(),
    );
    assert_eq!(q_asc.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![del_seq, own_put_seq]);
    assert!(q_asc.iter().all(|e| e.payload.get("body").is_none()));

    let q_asc_capped = unwrap_events(
        w1_pol
            .execute_read(
                &rec,
                StoreRead::EventsQuery {
                    query: EventQuery {
                        since_seq: 0,
                        max_seq: Some(del_seq - 1),
                        limit: Some(1),
                        ..Default::default()
                    },
                },
            )
            .unwrap(),
    );
    assert!(q_asc_capped.is_empty());

    rec.event_reads.lock().unwrap().clear();
    let q_asc_exact_hi = unwrap_events(
        w1_pol
            .execute_read(
                &rec,
                StoreRead::EventsQuery {
                    query: EventQuery {
                        since_seq: 0,
                        max_seq: Some(1),
                        limit: Some(1),
                        ..Default::default()
                    },
                },
            )
            .unwrap(),
    );
    assert!(q_asc_exact_hi.is_empty());
    assert_eq!(rec.event_reads.lock().unwrap().len(), 1);

    // `EventsQuery` DESC: skips trailing hidden, strips body on survivors, honors `since_seq`.
    let q_desc = unwrap_events(
        w1_pol
            .execute_read(
                &rec,
                StoreRead::EventsQuery {
                    query: EventQuery {
                        since_seq: 0,
                        descending: true,
                        omit_payload_body: true,
                        limit: Some(2),
                        ..Default::default()
                    },
                },
            )
            .unwrap(),
    );
    assert_eq!(q_desc.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![own_del_seq, own_put_seq]);
    assert!(q_desc.iter().all(|e| e.payload.get("body").is_none()));

    let q_desc_next = unwrap_events(
        w1_pol
            .execute_read(
                &rec,
                StoreRead::EventsQuery {
                    query: EventQuery {
                        since_seq: 0,
                        max_seq: Some(own_put_seq - 1),
                        descending: true,
                        limit: Some(1),
                        ..Default::default()
                    },
                },
            )
            .unwrap(),
    );
    assert_eq!(q_desc_next.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![del_seq]);

    let q_desc_stop_lo = unwrap_events(
        w1_pol
            .execute_read(
                &rec,
                StoreRead::EventsQuery {
                    query: EventQuery {
                        since_seq: own_del_seq,
                        descending: true,
                        limit: Some(1),
                        ..Default::default()
                    },
                },
            )
            .unwrap(),
    );
    assert!(q_desc_stop_lo.is_empty());

    rec.event_reads.lock().unwrap().clear();
    let q_desc_seq1 = unwrap_events(
        w1_pol
            .execute_read(
                &rec,
                StoreRead::EventsQuery {
                    query: EventQuery {
                        since_seq: 0,
                        max_seq: Some(1),
                        descending: true,
                        limit: Some(1),
                        ..Default::default()
                    },
                },
            )
            .unwrap(),
    );
    assert!(q_desc_seq1.is_empty());
    assert_eq!(rec.event_reads.lock().unwrap().len(), 1);

    // Invalid `EventQuery` fails with `InvalidParams` even when `is_empty_range()` is true.
    let bad_err = w1_pol
        .execute_read(
            &rec,
            StoreRead::EventsQuery {
                query: EventQuery {
                    since_seq: 5,
                    max_seq: Some(5),
                    any_of: vec![EventFilter::default(); MAX_EVENT_QUERY_CLAUSES + 1],
                    ..Default::default()
                },
            },
        )
        .unwrap_err();
    assert_eq!(bad_err.code, RpcErrorCode::InvalidParams.code());

    // 2. Multi-batch widening (> 65 hidden events) in both ASC and DESC, and no doubling once
    //    a batch yields a visible event.
    let bulk_mem = Arc::new(MemoryBackend::new());
    let mut bulk_ops = Vec::with_capacity(141);
    for i in 0..70 {
        bulk_ops.push(CommitOp::EmitEvent {
            kind: "note.hidden".into(),
            actor: "agent:w2".into(),
            target: format!("gone-lead-{i}"),
            payload: json!({}),
        });
    }
    bulk_ops.push(CommitOp::EmitEvent {
        kind: "node.deleted".into(),
        actor: "human:owner".into(),
        target: "gone-mid".into(),
        payload: json!({"id": "gone-mid", "owner": "agent:w1", "visibility": []}),
    });
    for i in 0..70 {
        bulk_ops.push(CommitOp::EmitEvent {
            kind: "note.hidden".into(),
            actor: "agent:w2".into(),
            target: format!("gone-tail-{i}"),
            payload: json!({}),
        });
    }
    bulk_mem.commit(&[], &bulk_ops).unwrap();
    let bulk_rec = RecordingBackend {
        inner: bulk_mem,
        event_reads: Mutex::new(Vec::new()),
        stuck_seq: None,
    };
    let bulk_asc = unwrap_events(
        w1_pol
            .execute_read(&bulk_rec, StoreRead::EventsSince { since_seq: 0, limit: Some(1) })
            .unwrap(),
    );
    assert_eq!(bulk_asc.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![71]);
    let asc_lims: Vec<_> = bulk_rec.event_reads.lock().unwrap().iter().map(|r| r.3).collect();
    assert_eq!(asc_lims, vec![Some(1), Some(64), Some(128)]);

    bulk_rec.event_reads.lock().unwrap().clear();
    let bulk_desc = unwrap_events(
        w1_pol
            .execute_read(
                &bulk_rec,
                StoreRead::EventsQuery {
                    query: EventQuery {
                        since_seq: 0,
                        descending: true,
                        limit: Some(1),
                        ..Default::default()
                    },
                },
            )
            .unwrap(),
    );
    assert_eq!(bulk_desc.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![71]);
    let desc_lims: Vec<_> = bulk_rec.event_reads.lock().unwrap().iter().map(|r| r.3).collect();
    assert_eq!(desc_lims, vec![Some(1), Some(64), Some(128)]);

    bulk_rec.event_reads.lock().unwrap().clear();
    let bulk_partial = unwrap_events(
        w1_pol
            .execute_read(&bulk_rec, StoreRead::EventsSince { since_seq: 0, limit: Some(100) })
            .unwrap(),
    );
    assert_eq!(bulk_partial.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![71]);
    let partial_lims: Vec<_> = bulk_rec.event_reads.lock().unwrap().iter().map(|r| r.3).collect();
    assert_eq!(partial_lims, vec![Some(100), Some(99)]);

    // Non-advancing cursors terminate cleanly (ASC, DESC seq=0, DESC seq > max_seq).
    for (stuck_seq, req) in [
        (0, StoreRead::EventsSince { since_seq: 0, limit: Some(1) }),
        (5, StoreRead::EventsSince { since_seq: 5, limit: Some(1) }),
        (
            5,
            StoreRead::EventsQuery {
                query: EventQuery { since_seq: 5, limit: Some(1), ..Default::default() },
            },
        ),
        (
            0,
            StoreRead::EventsQuery {
                query: EventQuery {
                    since_seq: 0,
                    descending: true,
                    limit: Some(1),
                    ..Default::default()
                },
            },
        ),
        (
            11,
            StoreRead::EventsQuery {
                query: EventQuery {
                    since_seq: 0,
                    max_seq: Some(10),
                    descending: true,
                    limit: Some(1),
                    ..Default::default()
                },
            },
        ),
    ] {
        let stuck = RecordingBackend {
            inner: Arc::new(MemoryBackend::new()),
            event_reads: Mutex::new(Vec::new()),
            stuck_seq: Some(stuck_seq),
        };
        assert!(unwrap_events(w1_pol.execute_read(&stuck, req).unwrap()).is_empty());
        assert_eq!(stuck.event_reads.lock().unwrap().len(), 1);
    }

    // 3. Actor-subject `src` on non-`node.*` events (live restricted nodes still checked first).
    let edge_mem = Arc::new(MemoryBackend::new());
    edge_mem
        .commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("pub-1".into()),
                    tags: vec!["note".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("agent:priv-src".into()),
                    tags: vec!["note".into()],
                    owner: "agent:w2".into(),
                    body: json!({"visibility": "private"}),
                },
            ],
        )
        .unwrap();
    let mk_edge_ev = |kind: &str, src: &str, dst: &str| StoreEvent {
        seq: 1,
        kind: kind.into(),
        actor: "human:alice".into(),
        target: dst.into(),
        payload: json!({"src": src, "dst": dst, "kind": "links_to"}),
        created_at: 1,
        client_op_id: None,
    };
    assert!(w1_pol
        .is_event_visible(
            edge_mem.as_ref(),
            &mk_edge_ev("edge.put", "human:alice", "node:pub-1"),
            &mut HashMap::new(),
        )
        .unwrap());
    assert!(!w1_pol
        .is_event_visible(
            edge_mem.as_ref(),
            &mk_edge_ev("edge.put", "human:alice", "node:gone-dst"),
            &mut HashMap::new(),
        )
        .unwrap());
    assert!(!w1_pol
        .is_event_visible(
            edge_mem.as_ref(),
            &mk_edge_ev("edge.put", "gone-src", "node:pub-1"),
            &mut HashMap::new(),
        )
        .unwrap());
    assert!(!w1_pol
        .is_event_visible(
            edge_mem.as_ref(),
            &mk_edge_ev("edge.put", "agent:priv-src", "node:pub-1"),
            &mut HashMap::new(),
        )
        .unwrap());
    assert!(!w1_pol
        .is_event_visible(
            edge_mem.as_ref(),
            &mk_edge_ev("node.put", "human:alice", "node:pub-1"),
            &mut HashMap::new(),
        )
        .unwrap());

    // 4. Visibility-marker parity (`visibility:owner-only` stripping + array/prefixed body markers).
    let owner_pol =
        StoreSessionAuth::for_principal(StoreServerAuth::unarmed(), "human:owner")
            .unwrap()
            .read_policy();
    let tc_res = StoreReadResult::TagCounts(vec![
        TagCount { tag: "note".into(), count: 1, created_at: 1 },
        TagCount { tag: "visibility:owner_only".into(), count: 1, created_at: 1 },
        TagCount { tag: "visibility:owner-only".into(), count: 1, created_at: 1 },
    ]);
    let tc_req = StoreRead::TagCounts { prefix: None };
    match w1_pol
        .filter_read_result(edge_mem.as_ref(), &tc_req, tc_res.clone(), &mut HashMap::new())
        .unwrap()
    {
        StoreReadResult::TagCounts(v) => {
            assert_eq!(v.iter().map(|c| c.tag.as_str()).collect::<Vec<_>>(), vec!["note"]);
        }
        other => panic!("unexpected {other:?}"),
    }
    impromptu_store::seed_store_owner(edge_mem.as_ref(), "human:owner").unwrap();
    match owner_pol
        .filter_read_result(edge_mem.as_ref(), &tc_req, tc_res, &mut HashMap::new())
        .unwrap()
    {
        StoreReadResult::TagCounts(v) => assert_eq!(v.len(), 3),
        other => panic!("unexpected {other:?}"),
    }
    let nte_res = StoreReadResult::NodeTagEntries(vec![
        NodeTagEntry {
            node_id: "pub-1".into(),
            tag: "note".into(),
            source: "human:alice".into(),
            created_at: 1,
        },
        NodeTagEntry {
            node_id: "pub-1".into(),
            tag: "visibility:owner-only".into(),
            source: "human:alice".into(),
            created_at: 1,
        },
    ]);
    let nte_req = StoreRead::NodeTagEntries {
        id: Some("pub-1".into()),
        tag: None,
        before_ts: None,
        before_id: None,
        limit: None,
    };
    match w1_pol
        .filter_read_result(edge_mem.as_ref(), &nte_req, nte_res, &mut HashMap::new())
        .unwrap()
    {
        StoreReadResult::NodeTagEntries(v) => {
            assert_eq!(v.iter().map(|e| e.tag.as_str()).collect::<Vec<_>>(), vec!["note"]);
        }
        other => panic!("unexpected {other:?}"),
    }

    let arr_node = Node {
        id: "n-arr".into(),
        tags: vec!["note".into()],
        owner: "agent:w2".into(),
        body: json!({"visibility": ["team", "visibility:private"]}),
        version: 1,
        updated_at: 1,
        deleted: false,
    };
    assert!(node_has_visibility_marker(&arr_node, "private"));
    assert!(!w1_pol.is_node_visible(&arr_node));
    assert!(check_node_visibility_write("agent:w1", &arr_node).is_err());
    let pref_node = Node {
        id: "n-pref".into(),
        tags: vec!["note".into()],
        owner: "human:owner".into(),
        body: json!({"visibility": "visibility:owner_only"}),
        version: 1,
        updated_at: 1,
        deleted: false,
    };
    assert!(node_has_visibility_marker(&pref_node, "owner_only"));
    assert!(!w1_pol.is_node_visible(&pref_node));
    assert!(owner_pol.is_node_visible_for_backend(edge_mem.as_ref(), &pref_node).unwrap());
    assert!(check_node_visibility_write("agent:w1", &pref_node).is_err());

    // 5. `filter_read_result` fails closed on `TableRow`/`TableRows` without a matching table req.
    let row = RowData { columns: BTreeMap::new(), version: None, updated_at: None };
    for bad_res in [
        StoreReadResult::TableRow(Some(row.clone())),
        StoreReadResult::TableRow(None),
        StoreReadResult::TableRows(vec![row.clone()]),
    ] {
        let err = w1_pol
            .filter_read_result(edge_mem.as_ref(), &StoreRead::HeadSeq, bad_res, &mut HashMap::new())
            .unwrap_err();
        assert_eq!(err.code, RpcErrorCode::Forbidden.code());
    }
    let snap_err = w1_pol
        .filter_read_result(
            edge_mem.as_ref(),
            &StoreRead::Snapshot { reads: vec![StoreRead::HeadSeq] },
            StoreReadResult::Snapshot(StoreSnapshot {
                results: vec![StoreReadResult::HeadSeq(0), StoreReadResult::TableRows(vec![row])],
                ..Default::default()
            }),
            &mut HashMap::new(),
        )
        .unwrap_err();
    assert_eq!(snap_err.code, RpcErrorCode::Forbidden.code());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s0a2_distributed_after_loop_fencing_cron_release_and_before_emit() {
    use impromptu_core::{Event, Func, Output};
    use impromptu_store::policy::validate_node_with_builtin_state;
    use impromptu_store::{
        Caller, CommitError, CommitMeta, CommitResult, GraphSchemaRegistry, Handle, MemoryBackend,
        NodeKind, NodeSchema, Precondition, StoreAfterCommit, StoreBackend, StoreRead,
        StoreReadResult, StoreSubscription, TableSchema, TableSpec, AFTER_LOOP_LEASE_KEY,
        DEFAULT_AFTER_LOOP_LEASE_TTL_MS, EVENT_STORE_COMMIT_AFTER, EVENT_STORE_COMMIT_BEFORE,
        LEASE_NODE_TAG, STORE_PRINCIPAL,
    };
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    struct DistMem {
        inner: Arc<MemoryBackend>,
        clock: Arc<AtomicI64>,
    }
    impl StoreBackend for DistMem {
        fn ensure_table(&self, s: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(s)
        }
        fn ensure_table_spec(&self, s: &TableSpec) -> Result<(), String> {
            self.inner.ensure_table_spec(s)
        }
        fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
            self.inner.commit(pre, ops)
        }
        fn commit_with_meta(
            &self,
            caller: &str,
            pre: &[Precondition],
            ops: &[CommitOp],
            meta: &CommitMeta,
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit_with_meta(caller, pre, ops, meta)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            self.inner.read(req)
        }
        fn subscribe(&self, h: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(h)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
        fn now_ms(&self) -> i64 {
            self.clock.load(Ordering::SeqCst)
        }
        fn after_cursor(&self) -> Result<u64, String> {
            self.inner.after_cursor()
        }
        fn advance_after_cursor(&self, seq: u64) -> Result<u64, String> {
            self.inner.advance_after_cursor(seq)
        }
        fn advance_after_cursor_fenced(
            &self,
            seq: u64,
            lease_key: &str,
            fencing_token: u64,
        ) -> Result<u64, CommitError> {
            self.inner.advance_after_cursor_fenced(seq, lease_key, fencing_token)
        }
        fn is_distributed(&self) -> bool {
            true
        }
    }

    async fn wait_for(timeout: Duration, mut pred: impl FnMut() -> bool, msg: &str) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if pred() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        panic!("timed out waiting for {msg}");
    }

    // 1. `lease:store:*` is restricted to STORE_PRINCIPAL and schema-exempt only until a
    //    `lease` NodeSchema is registered.
    let mut strict = GraphSchemaRegistry::strict();
    let lease_tags = vec![LEASE_NODE_TAG.to_string()];
    assert!(validate_node_with_builtin_state(
        &strict,
        Some(AFTER_LOOP_LEASE_KEY),
        None,
        &lease_tags,
        &json!({}),
    )
    .is_ok());
    assert!(validate_node_with_builtin_state(
        &strict,
        Some("lease:task:t1"),
        None,
        &lease_tags,
        &json!({}),
    )
    .is_err());
    assert!(validate_node_with_builtin_state(
        &strict,
        Some("lease:store:"),
        None,
        &lease_tags,
        &json!({}),
    )
    .is_err());
    let mut lease_schema = NodeSchema::new(NodeKind::new(LEASE_NODE_TAG).unwrap());
    lease_schema.required_fields.insert("fencing_token".into());
    strict.register_node(lease_schema).unwrap();
    assert!(validate_node_with_builtin_state(
        &strict,
        Some(AFTER_LOOP_LEASE_KEY),
        None,
        &lease_tags,
        &json!({}),
    )
    .is_err());
    assert!(validate_node_with_builtin_state(
        &strict,
        Some(AFTER_LOOP_LEASE_KEY),
        None,
        &lease_tags,
        &json!({ "fencing_token": 1 }),
    )
    .is_ok());

    let clock = Arc::new(AtomicI64::new(1_000_000));
    let clock_a = Arc::new(AtomicI64::new(1_000_000));
    let cc = Arc::clone(&clock);
    let shared = Arc::new(MemoryBackend::new().with_clock(Arc::new(move || cc.load(Ordering::SeqCst))));
    let mk_replica = |clk: &Arc<AtomicI64>| {
        Store::from_backend(Arc::new(DistMem {
            inner: Arc::clone(&shared),
            clock: Arc::clone(clk),
        }))
    };
    let alice = Caller::new("human:alice");
    let worker = Caller::new("agent:w1");
    let store_a = mk_replica(&clock_a);
    for bad_caller in [&alice, &worker] {
        for op in [
            CommitOp::PutNode {
                id: Some(AFTER_LOOP_LEASE_KEY.into()),
                tags: lease_tags.clone(),
                owner: bad_caller.principal.clone(),
                body: json!({}),
            },
            CommitOp::PatchNode {
                id: AFTER_LOOP_LEASE_KEY.into(),
                patch: json!({ "expires_at_ms": 0 }),
                actor: bad_caller.principal.clone(),
            },
            CommitOp::AddTags {
                id: AFTER_LOOP_LEASE_KEY.into(),
                tags: vec!["x".into()],
                actor: bad_caller.principal.clone(),
            },
            CommitOp::RemoveTags {
                id: AFTER_LOOP_LEASE_KEY.into(),
                tags: vec![LEASE_NODE_TAG.into()],
                actor: bad_caller.principal.clone(),
            },
            CommitOp::DeleteNode {
                id: AFTER_LOOP_LEASE_KEY.into(),
                actor: bad_caller.principal.clone(),
            },
        ] {
            let err = store_a.commit_async_as(bad_caller, &[], &[op]).await.unwrap_err();
            assert!(matches!(err, CommitError::PermissionDenied(_)), "got {err:?}");
        }
    }

    // 2. Two replicas: leader A acquires token 1; non-leader B skips local `.after` and
    //    `cron.tick`; A drains both commits once in strict seq order without seeing lease events.
    let seen = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let cron_runs = Arc::new(Mutex::new(Vec::<String>::new()));
    let block_a = Arc::new(tokio::sync::Notify::new());
    let entered_block = Arc::new(tokio::sync::Notify::new());
    let install_hooks = |st: &Store, label: &'static str, gate_target: Option<&'static str>| {
        let s = Arc::clone(&seen);
        let cr = Arc::clone(&cron_runs);
        let blk = Arc::clone(&block_a);
        let ent = Arc::clone(&entered_block);
        st.mutate_hook_context(move |ctx| {
            ctx.func(Func::on("before_emit_guard", [EVENT_STORE_COMMIT_BEFORE], |inp, _| async move {
                let ops: Vec<CommitOp> =
                    serde_json::from_value(inp.event.payload["ops"].clone()).unwrap();
                if ops.iter().any(|o| matches!(o, CommitOp::PutNode { id: Some(id), .. } if id == "emit-in-before")) {
                    return Ok(Output::default().with_emit(Event::new("trace.forbidden", json!({}))));
                }
                Ok(Output::default())
            }));
            ctx.func(Func::on("after_rec", [EVENT_STORE_COMMIT_AFTER], move |inp, _| {
                let s = Arc::clone(&s);
                let blk = Arc::clone(&blk);
                let ent = Arc::clone(&ent);
                async move {
                    let target = inp.event.payload["target"].as_str().unwrap_or("").to_string();
                    assert_ne!(target, AFTER_LOOP_LEASE_KEY, "lease event must not fire .after");
                    s.lock().unwrap().push((label.to_string(), target.clone()));
                    if gate_target == Some(target.as_str()) {
                        ent.notify_one();
                        blk.notified().await;
                        let apply = StoreAfterCommit {
                            ops: vec![CommitOp::PutNode {
                                id: Some("stale-after-write".into()),
                                tags: vec!["note".into()],
                                owner: STORE_PRINCIPAL.into(),
                                body: json!({ "from": label }),
                            }],
                            ..Default::default()
                        };
                        return Ok(Output::default().with_emit(apply.into_event()));
                    }
                    Ok(Output::default())
                }
            }));
            ctx.func(Func::on("cron_rec", ["cron.tick"], move |_, _| {
                let cr = Arc::clone(&cr);
                async move {
                    cr.lock().unwrap().push(label.to_string());
                    let apply = StoreAfterCommit {
                        ops: vec![CommitOp::PutNode {
                            id: Some(format!("cron-out-{label}")),
                            tags: vec!["note".into()],
                            owner: STORE_PRINCIPAL.into(),
                            body: json!({ "ok": true }),
                        }],
                        ..Default::default()
                    };
                    Ok(Output::default().with_emit(apply.into_event()))
                }
            }));
            Ok(())
        })
        .unwrap();
    };

    install_hooks(&store_a, "A", Some("pause-a"));
    assert_eq!(store_a.replay_after_cursor().await.unwrap(), 0);
    assert_eq!(store_a.hooks().unwrap().after_loop_fencing_token(), Some(1));
    let lease_node = store_a.node_get(AFTER_LOOP_LEASE_KEY).unwrap().unwrap();
    assert_eq!(lease_node.tags, vec![LEASE_NODE_TAG.to_string()]);
    assert_eq!(lease_node.body["holder_principal"], STORE_PRINCIPAL);
    assert_eq!(
        lease_node.body["holder_boot_id"].as_str(),
        store_a.hooks().unwrap().after_loop_boot_id()
    );
    assert_eq!(lease_node.body["fencing_token"], 1);
    assert_eq!(lease_node.body["acquired_at_ms"], 1_000_000);
    assert_eq!(lease_node.body["ttl_ms"], DEFAULT_AFTER_LOOP_LEASE_TTL_MS);
    assert_eq!(
        lease_node.body["expires_at_ms"],
        1_000_000 + DEFAULT_AFTER_LOOP_LEASE_TTL_MS
    );

    let store_b = mk_replica(&clock);
    install_hooks(&store_b, "B", None);
    assert_eq!(store_b.replay_after_cursor().await.unwrap(), 0);
    assert_eq!(store_b.hooks().unwrap().after_loop_fencing_token(), None);

    // Non-empty `.before` `out.emit` fails closed on distributed backends (still allowed locally).
    let veto = store_b
        .commit_async_as(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: Some("emit-in-before".into()),
                tags: vec!["note".into()],
                owner: alice.principal.clone(),
                body: json!({}),
            }],
        )
        .await
        .unwrap_err();
    assert!(matches!(veto, CommitError::Vetoed { ref func, .. } if func == "before_emit_guard"));
    assert!(store_b.node_get("emit-in-before").unwrap().is_none());

    let local = impromptu_store::in_memory_store();
    let local_emitted = Arc::new(AtomicUsize::new(0));
    let le = Arc::clone(&local_emitted);
    local
        .mutate_hook_context(move |ctx| {
            ctx.func(Func::on("loc_before", [EVENT_STORE_COMMIT_BEFORE], |_, _| async {
                Ok(Output::default().with_emit(Event::new("trace.ok", json!({}))))
            }));
            ctx.func(Func::on("loc_trace", ["trace.ok"], move |_, _| {
                let le = Arc::clone(&le);
                async move {
                    le.fetch_add(1, Ordering::SeqCst);
                    Ok(Output::default())
                }
            }));
            Ok(())
        })
        .unwrap();
    local
        .commit_async_as(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: Some("loc-1".into()),
                tags: vec!["note".into()],
                owner: alice.principal.clone(),
                body: json!({}),
            }],
        )
        .await
        .unwrap();
    assert_eq!(local_emitted.load(Ordering::SeqCst), 1, "local sync drain unchanged");

    // Non-leader B commits `n-from-b`; leader A drains it exactly once.
    store_b
        .commit_async_as(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: Some("n-from-b".into()),
                tags: vec!["note".into()],
                owner: alice.principal.clone(),
                body: json!({}),
            }],
        )
        .await
        .unwrap();
    wait_for(
        Duration::from_secs(3),
        || seen.lock().unwrap().iter().any(|(_, t)| t == "n-from-b"),
        "leader A draining n-from-b",
    )
    .await;
    assert_eq!(*seen.lock().unwrap(), vec![("A".into(), "n-from-b".into())]);

    // `cron.tick` is gated to leader A and still drains `StoreAfterCommit` emits.
    assert!(store_b.dispatch_store_event(Event::new("cron.tick", json!({}))).await.unwrap().is_empty());
    assert!(store_b.node_get("cron-out-B").unwrap().is_none());
    assert_eq!(store_a.dispatch_store_event(Event::new("cron.tick", json!({}))).await.unwrap().len(), 1);
    assert!(store_a.node_get("cron-out-A").unwrap().is_some());
    assert_eq!(*cron_runs.lock().unwrap(), vec!["A".to_string()]);
    wait_for(
        Duration::from_secs(3),
        || seen.lock().unwrap().iter().any(|(_, t)| t == "cron-out-A"),
        "leader A draining cron-out-A",
    )
    .await;

    // 3. Renew at TTL/3 preserves `fencing_token` and `acquired_at_ms`.
    clock.fetch_add(DEFAULT_AFTER_LOOP_LEASE_TTL_MS / 3, Ordering::SeqCst);
    clock_a.store(clock.load(Ordering::SeqCst), Ordering::SeqCst);
    let _ = store_a.replay_after_cursor().await.unwrap();
    let renewed = store_a.node_get(AFTER_LOOP_LEASE_KEY).unwrap().unwrap();
    assert_eq!(renewed.body["fencing_token"], 1);
    assert_eq!(renewed.body["acquired_at_ms"], 1_000_000);
    assert_eq!(
        renewed.body["expires_at_ms"],
        clock.load(Ordering::SeqCst) + DEFAULT_AFTER_LOOP_LEASE_TTL_MS
    );

    // 4. Pause A inside `.after`, prove B's commit does NOT block on `wait_drained()`,
    //    expire & steal lease to B (token 2), then unblock A: A's `StoreAfterCommit` is
    //    fenced out and stale token 1 cannot advance `after_cursor`.
    store_b
        .commit_async_as(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: Some("pause-a".into()),
                tags: vec!["note".into()],
                owner: alice.principal.clone(),
                body: json!({}),
            }],
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), entered_block.notified())
        .await
        .expect("A entered pause-a");
    let after_pause = tokio::time::timeout(
        Duration::from_millis(500),
        store_b.commit_async_as(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: Some("nonblocking-b".into()),
                tags: vec!["note".into()],
                owner: alice.principal.clone(),
                body: json!({}),
            }],
        ),
    )
    .await
    .expect("non-leader commit must not block on wait_drained")
    .unwrap();
    let _ = after_pause;

    clock.fetch_add(DEFAULT_AFTER_LOOP_LEASE_TTL_MS, Ordering::SeqCst);
    let _ = store_b.replay_after_cursor().await.unwrap();
    assert_eq!(store_b.hooks().unwrap().after_loop_fencing_token(), Some(2));
    assert!(matches!(
        shared.advance_after_cursor_fenced(9_999, AFTER_LOOP_LEASE_KEY, 1),
        Err(CommitError::PreconditionFailed(_))
    ));
    block_a.notify_one();
    wait_for(
        Duration::from_secs(3),
        || {
            store_a.hooks().unwrap().after_loop_fencing_token().is_none()
                && seen.lock().unwrap().iter().any(|(l, t)| l == "B" && t == "nonblocking-b")
        },
        "A fence loss and B draining nonblocking-b",
    )
    .await;
    assert!(
        store_b.node_get("stale-after-write").unwrap().is_none(),
        "stale leader StoreAfterCommit must be fenced out"
    );

    // 5. Graceful drop of leader B releases lease in place preserving `fencing_token = 2`.
    drop(store_a);
    drop(store_b);
    wait_for(
        Duration::from_secs(3),
        || {
            matches!(
                shared.read(StoreRead::Node { id: AFTER_LOOP_LEASE_KEY.into() }),
                Ok(StoreReadResult::Node(Some(ref n))) if n.body["holder_boot_id"] == ""
            )
        },
        "leader B releasing lease on drop",
    )
    .await;
    let StoreReadResult::Node(Some(released)) = shared
        .read(StoreRead::Node { id: AFTER_LOOP_LEASE_KEY.into() })
        .unwrap()
    else {
        panic!("lease node must remain in place after release");
    };
    assert_eq!(released.body["holder_boot_id"], "");
    assert_eq!(released.body["expires_at_ms"], 0);
    assert_eq!(released.body["fencing_token"], 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s0a2_replay_provenance_eff_priv_and_filter_watch_events() {
    use impromptu_core::rpc::RpcErrorCode;
    use impromptu_core::{Func, Output, StateFn};
    use impromptu_store::{
        Caller, ColSpec, ColType, CommitAuthResolver, CommitCallerAuth, CommitError, CommitMeta,
        CommitNormalizeContext, CommitNormalizer, CommitPrivilege, CommitProvenance, CommitResult,
        CommitValidateContext, CommitValidator, Handle, MemoryBackend, PipelineFut, Precondition,
        SessionReadPolicy, SqlVal, StoreBackend, StoreEvent, StoreRead, StoreReadResult,
        StoreSubscription, TableSchema, TableSpec, EVENT_STORE_COMMIT_AFTER,
    };
    use std::collections::{BTreeMap, BTreeSet, HashMap};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    // 1. Replayed/tailed provenance propagation + `node.put` actor ceiling fallback with zero
    //    `store:meta` reads when `CommitAuthResolver` is absent, and fail-closed on resolver error.
    struct MetaCountBackend {
        inner: Arc<MemoryBackend>,
        meta_reads: AtomicUsize,
    }
    impl StoreBackend for MetaCountBackend {
        fn ensure_table(&self, s: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(s)
        }
        fn ensure_table_spec(&self, s: &TableSpec) -> Result<(), String> {
            self.inner.ensure_table_spec(s)
        }
        fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
            self.inner.commit(pre, ops)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            if matches!(&req, StoreRead::Node { id } if id == "store:meta") {
                self.meta_reads.fetch_add(1, Ordering::SeqCst);
            }
            self.inner.read(req)
        }
        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            self.inner.try_read_table_spec(spec, req)
        }
        fn subscribe(&self, h: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(h)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
        fn after_cursor(&self) -> Result<u64, String> {
            self.inner.after_cursor()
        }
        fn advance_after_cursor(&self, seq: u64) -> Result<u64, String> {
            self.inner.advance_after_cursor(seq)
        }
    }

    let raw = Arc::new(MemoryBackend::new());
    let members_spec = TableSpec {
        name: "store_members".into(),
        primary_key: "principal".into(),
        columns: vec![
            ColSpec::new("principal", ColType::Text),
            ColSpec::new("role", ColType::Text),
            ColSpec::new("status", ColType::Text),
        ],
        indexes: vec![],
        versioned: true,
    };
    raw.ensure_table_spec(&members_spec).unwrap();
    let seed_ops: Vec<CommitOp> = [
        ("human:dana", "owner", "active"),
        ("human:carol", "admin", "active"),
        ("human:alice", "member", "active"),
        ("human:dave", "guest", "active"),
    ]
    .into_iter()
    .map(|(p, r, s)| CommitOp::TablePut {
        table: "store_members".into(),
        pk: SqlVal::Text(p.into()),
        values: BTreeMap::from([
            ("principal".into(), SqlVal::Text(p.into())),
            ("role".into(), SqlVal::Text(r.into())),
            ("status".into(), SqlVal::Text(s.into())),
        ]),
        actor: "store".into(),
        silent: false,
    })
    .collect();
    let seeded = raw.commit(&[], &seed_ops).unwrap();
    raw.advance_after_cursor(seeded.head_seq).unwrap();
    raw.commit(
        &[],
        &[
            CommitOp::EmitEvent {
                kind: "msg.stamped".into(),
                actor: "human:carol".into(),
                target: "ev-stamped".into(),
                payload: json!({ "provenance": "request", "initiating_principal": "human:carol" }),
            },
            CommitOp::EmitEvent {
                kind: "msg.bad".into(),
                actor: "human:dana".into(),
                target: "ev-bad".into(),
                payload: json!({ "provenance": "bogus_tier" }),
            },
            CommitOp::EmitEvent {
                kind: "msg.null_human".into(),
                actor: "human:carol".into(),
                target: "ev-null-human".into(),
                payload: json!({ "provenance": null }),
            },
            CommitOp::EmitEvent {
                kind: "msg.null_agent".into(),
                actor: "agent:lead".into(),
                target: "ev-null-agent".into(),
                payload: json!({ "provenance": null }),
            },
            CommitOp::PutNode {
                id: Some("n-guest".into()),
                tags: vec!["message".into()],
                owner: "human:dave".into(),
                body: json!({ "text": "hi" }),
            },
            CommitOp::PutNode {
                id: Some("n-owned-agent".into()),
                tags: vec!["message".into()],
                owner: "agent:dana--helper".into(),
                body: json!({ "text": "hi" }),
            },
            CommitOp::PutNode {
                id: Some("n-guest-agent".into()),
                tags: vec!["message".into()],
                owner: "agent:dave--bot".into(),
                body: json!({ "text": "hi" }),
            },
            CommitOp::PutNode {
                id: Some("n-plain-agent".into()),
                tags: vec!["message".into()],
                owner: "agent:lead".into(),
                body: json!({ "text": "hi" }),
            },
        ],
    )
    .unwrap();

    let counted = Arc::new(MetaCountBackend {
        inner: Arc::clone(&raw),
        meta_reads: AtomicUsize::new(0),
    });
    let replay_store = Store::from_backend(counted.clone());
    let got = Arc::new(Mutex::new(BTreeMap::<String, (Option<String>, Option<String>)>::new()));
    let gc = Arc::clone(&got);
    replay_store
        .mutate_hook_context(move |ctx| {
            ctx.func(Func::on("prov_rec", [EVENT_STORE_COMMIT_AFTER], move |inp, _| {
                let gc = Arc::clone(&gc);
                async move {
                    let t = inp.event.payload["target"].as_str().unwrap_or("").to_string();
                    let p = inp.event.meta.get("provenance").and_then(|v| v.as_str()).map(str::to_string);
                    let i = inp
                        .event
                        .meta
                        .get("initiating_principal")
                        .and_then(|v| v.as_str())
                        .map(str::to_string);
                    gc.lock().unwrap().insert(t, (p, i));
                    Ok(Output::default())
                }
            }));
            Ok(())
        })
        .unwrap();
    assert_eq!(replay_store.replay_after_cursor().await.unwrap(), 8);
    assert_eq!(counted.meta_reads.load(Ordering::SeqCst), 0, "zero store:meta reads without resolver");
    {
        let map = got.lock().unwrap();
        assert_eq!(map["ev-stamped"], (Some("request".into()), Some("human:carol".into())));
        assert_eq!(map["ev-bad"], (Some("untrusted_data".into()), None));
        assert_eq!(map["ev-null-human"], (Some("request".into()), Some("human:carol".into())));
        assert_eq!(map["ev-null-agent"], (None, None));
        assert_eq!(map["n-guest"], (Some("untrusted_data".into()), Some("human:dave".into())));
        assert_eq!(map["n-owned-agent"], (Some("request".into()), Some("human:dana".into())));
        assert_eq!(map["n-guest-agent"], (Some("untrusted_data".into()), Some("human:dave".into())));
        assert_eq!(map["n-plain-agent"], (None, None));
    }

    // `node:human:*` events evict the per-batch actor provenance cache.
    let resolve_calls = Arc::new(AtomicUsize::new(0));
    let rc = Arc::clone(&resolve_calls);
    replay_store
        .mutate_hook_context(move |ctx| {
            ctx.extensions.insert(CommitAuthResolver::new(move |_, p| {
                if p == "human:carol" {
                    let n = rc.fetch_add(1, Ordering::SeqCst);
                    let prov = if n == 0 {
                        CommitProvenance::Request
                    } else {
                        CommitProvenance::UntrustedData
                    };
                    return Ok(Some(CommitCallerAuth {
                        privilege: CommitPrivilege::None,
                        provenance: Some(prov),
                        initiating_principal: Some(p.into()),
                    }));
                }
                Ok(None)
            }));
            Ok(())
        })
        .unwrap();
    raw.commit(
        &[],
        &[
            CommitOp::PutNode {
                id: Some("n-carol-1".into()),
                tags: vec!["message".into()],
                owner: "human:carol".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("n-carol-2".into()),
                tags: vec!["message".into()],
                owner: "human:carol".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("human:carol".into()),
                tags: vec!["principal".into(), "status:revoked".into()],
                owner: "store".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("n-carol-3".into()),
                tags: vec!["message".into()],
                owner: "human:carol".into(),
                body: json!({}),
            },
        ],
    )
    .unwrap();
    assert_eq!(replay_store.replay_after_cursor().await.unwrap(), 4);
    assert_eq!(resolve_calls.load(Ordering::SeqCst), 2, "human:* node event must evict cache");
    {
        let map = got.lock().unwrap();
        assert_eq!(map["n-carol-1"].0.as_deref(), Some("request"));
        assert_eq!(map["n-carol-2"].0.as_deref(), Some("request"));
        assert_eq!(map["n-carol-3"].0.as_deref(), Some("untrusted_data"));
    }

    // Failing CommitAuthResolver fails closed to `untrusted_data`.
    replay_store
        .mutate_hook_context(|ctx| {
            ctx.extensions.insert(CommitAuthResolver::new(|_, _| Err("resolver down".into())));
            Ok(())
        })
        .unwrap();
    raw.commit(
        &[],
        &[CommitOp::PutNode {
            id: Some("n-err".into()),
            tags: vec!["message".into()],
            owner: "human:dana".into(),
            body: json!({}),
        }],
    )
    .unwrap();
    assert_eq!(replay_store.replay_after_cursor().await.unwrap(), 1);
    assert_eq!(got.lock().unwrap()["n-err"], (Some("untrusted_data".into()), None));

    // 2. `eff_priv` alignment across CommitNormalizer, CommitValidator, and policy fallback.
    type SeenPriv = (Option<CommitPrivilege>, Option<CommitPrivilege>);
    struct RecNorm(Arc<Mutex<Vec<SeenPriv>>>);
    impl CommitNormalizer for RecNorm {
        fn name(&self) -> &str {
            "rec_norm"
        }
        fn normalize<'a>(
            &'a self,
            ctx: &'a CommitNormalizeContext,
            _state: &'a StateFn,
            _ops: &'a mut [CommitOp],
        ) -> PipelineFut<'a, Result<(), CommitError>> {
            let log = Arc::clone(&self.0);
            let entry = (ctx.meta.caller_privilege, ctx.caller_auth.as_ref().map(|a| a.privilege));
            Box::pin(async move {
                log.lock().unwrap().push(entry);
                Ok(())
            })
        }
    }
    type SeenValPriv = (Option<CommitPrivilege>, CommitPrivilege);
    struct RecVal(Arc<Mutex<Vec<SeenValPriv>>>);
    impl CommitValidator for RecVal {
        fn name(&self) -> &str {
            "rec_val"
        }
        fn validate<'a>(
            &'a self,
            ctx: &'a CommitValidateContext,
            _pre: &'a [Precondition],
            ops: &'a [CommitOp],
            _state: &'a Option<StateFn>,
        ) -> PipelineFut<'a, Result<(), CommitError>> {
            let log = Arc::clone(&self.0);
            let entry = (ctx.meta.caller_privilege, ctx.auth.privilege);
            let need_admin = ops.iter().any(
                |o| matches!(o, CommitOp::PutNode { tags, .. } if tags.iter().any(|t| t == "need_admin")),
            );
            let priv_tier = ctx.auth.privilege;
            Box::pin(async move {
                log.lock().unwrap().push(entry);
                if need_admin && priv_tier < CommitPrivilege::Admin {
                    return Err(CommitError::PermissionDenied("need admin".into()));
                }
                Ok(())
            })
        }
    }

    let priv_store = Store::from_backend(Arc::new(MemoryBackend::new()));
    let norm_log = Arc::new(Mutex::new(Vec::new()));
    let val_log = Arc::new(Mutex::new(Vec::new()));
    priv_store.register_commit_normalizer(Arc::new(RecNorm(Arc::clone(&norm_log)))).unwrap();
    priv_store.register_commit_validator(Arc::new(RecVal(Arc::clone(&val_log)))).unwrap();
    priv_store
        .mutate_hook_context(|ctx| {
            ctx.extensions.insert(CommitAuthResolver::new(|_, p| {
                let (privilege, provenance) = match p {
                    "human:carol" => (CommitPrivilege::Admin, CommitProvenance::Request),
                    "human:alice" => (CommitPrivilege::None, CommitProvenance::Request),
                    "human:dana" => (CommitPrivilege::Owner, CommitProvenance::Directive),
                    _ => return Ok(None),
                };
                Ok(Some(CommitCallerAuth {
                    privilege,
                    provenance: Some(provenance),
                    initiating_principal: Some(p.to_string()),
                }))
            }));
            Ok(())
        })
        .unwrap();

    let cases = [
        ("human:carol", CommitProvenance::Request, None, CommitPrivilege::Admin),
        (
            "human:carol",
            CommitProvenance::Request,
            Some(CommitPrivilege::None),
            CommitPrivilege::None,
        ),
        (
            "human:alice",
            CommitProvenance::Request,
            Some(CommitPrivilege::Admin),
            CommitPrivilege::None,
        ),
        (
            "human:dana",
            CommitProvenance::Request,
            Some(CommitPrivilege::Owner),
            CommitPrivilege::None,
        ),
        (
            "human:carol",
            CommitProvenance::UntrustedData,
            Some(CommitPrivilege::Admin),
            CommitPrivilege::None,
        ),
    ];
    for (idx, (who, prov, req_priv, want)) in cases.into_iter().enumerate() {
        norm_log.lock().unwrap().clear();
        val_log.lock().unwrap().clear();
        priv_store
            .commit_async_with_meta(
                &Caller::new(who),
                &[],
                &[CommitOp::PutNode {
                    id: Some(format!("priv-{idx}")),
                    tags: vec!["note".into()],
                    owner: who.into(),
                    body: json!({}),
                }],
                CommitMeta {
                    provenance: Some(prov),
                    caller_privilege: req_priv,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(*norm_log.lock().unwrap(), vec![(Some(want), Some(want))], "case {idx} norm");
        assert_eq!(*val_log.lock().unwrap(), vec![(Some(want), want)], "case {idx} val");
    }

    // Fallback `policy.rs` path (no resolver, no `store_members`, `store:meta` MultiUser):
    // `Owner` + `Request` + `caller_privilege: Some(Admin)` drops to `None`, never `Admin`.
    let fb_store = Store::from_backend(Arc::new(MemoryBackend::new()));
    fb_store
        .commit_async_as(
            &Caller::store(),
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("store:meta".into()),
                    tags: vec!["meta".into()],
                    owner: "store".into(),
                    body: json!({ "multi_user": true }),
                },
                CommitOp::PutNode {
                    id: Some("human:dana".into()),
                    tags: vec!["actor".into(), "role:owner".into()],
                    owner: "store".into(),
                    body: json!({}),
                },
            ],
        )
        .await
        .unwrap();
    let fb_norm = Arc::new(Mutex::new(Vec::new()));
    let fb_val = Arc::new(Mutex::new(Vec::new()));
    fb_store.register_commit_normalizer(Arc::new(RecNorm(Arc::clone(&fb_norm)))).unwrap();
    fb_store.register_commit_validator(Arc::new(RecVal(Arc::clone(&fb_val)))).unwrap();
    let fb_err = fb_store
        .commit_async_with_meta(
            &Caller::new("human:dana"),
            &[],
            &[CommitOp::PutNode {
                id: Some("fb-owner-req".into()),
                tags: vec!["need_admin".into()],
                owner: "human:dana".into(),
                body: json!({}),
            }],
            CommitMeta {
                provenance: Some(CommitProvenance::Request),
                caller_privilege: Some(CommitPrivilege::Admin),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(fb_err, CommitError::PermissionDenied(_)), "got {fb_err:?}");
    assert_eq!(*fb_norm.lock().unwrap(), vec![(Some(CommitPrivilege::Admin), None)]);
    assert_eq!(fb_val.lock().unwrap().len(), 1, "Owner+Request must not retry as Admin");

    // 3. `filter_watch_events` rejects length mismatch and evicts cache on unmatched `node.*`.
    let fw_mem = MemoryBackend::new();
    fw_mem
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("doc-1".into()),
                tags: vec!["note".into()],
                owner: "agent:w2".into(),
                body: json!({ "visibility": "private" }),
            }],
        )
        .unwrap();
    let pol = SessionReadPolicy::Principal {
        bound: "agent:w1".into(),
        is_human: false,
        restricted_tables: BTreeSet::new(),
        authorizer: None,
    };
    let mk_ev = |seq: u64, kind: &str, target: &str| StoreEvent {
        seq,
        kind: kind.into(),
        actor: "agent:w2".into(),
        target: target.into(),
        payload: json!({ "id": "doc-1" }),
        created_at: 1,
        client_op_id: None,
    };
    let mut cache = HashMap::from([("doc-1".to_string(), true)]);
    let mismatch = pol
        .filter_watch_events(&fw_mem, vec![mk_ev(1, "node.put", "doc-1")], &[], &mut cache)
        .unwrap_err();
    assert_eq!(mismatch.code, RpcErrorCode::InvalidParams.code());
    assert_eq!(cache.get("doc-1"), Some(&true));
    let kept = pol
        .filter_watch_events(
            &fw_mem,
            vec![mk_ev(1, "node.put", "doc-1"), mk_ev(2, "note.ping", "doc-1")],
            &[false, true],
            &mut cache,
        )
        .unwrap();
    assert!(kept.is_empty(), "unmatched node.put must evict stale visible cache entry");
    assert_eq!(cache.get("doc-1"), Some(&false));
}

mod s0a2_r2_support {
    use impromptu_core::rpc::RpcError;
    use impromptu_store::{
        CommitError, CommitMeta, CommitOp, CommitResult, Handle, MemoryBackend, OpenedStore,
        Precondition, Store, StoreBackend, StoreOpenParams, StoreRead, StoreReadResult,
        StoreServerOpener, StoreSubscription, TableSchema, TableSpec, AFTER_LOOP_LEASE_KEY,
        STORE_PRINCIPAL,
    };
    use serde_json::json;
    use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    pub struct InstrumentedDistMem {
        pub inner: Arc<MemoryBackend>,
        pub clock: Arc<AtomicI64>,
        pub lease_reads: AtomicUsize,
        pub fail_lease_read: AtomicBool,
        pub fail_advance_cursor: AtomicBool,
        pub bump_same_token_for: Mutex<Option<String>>,
        pub count_precond_fail_for: Mutex<Option<String>>,
        pub precond_fails: AtomicUsize,
    }

    impl InstrumentedDistMem {
        pub fn new(inner: Arc<MemoryBackend>, clock: Arc<AtomicI64>) -> Arc<Self> {
            Arc::new(Self {
                inner,
                clock,
                lease_reads: AtomicUsize::new(0),
                fail_lease_read: AtomicBool::new(false),
                fail_advance_cursor: AtomicBool::new(false),
                bump_same_token_for: Mutex::new(None),
                count_precond_fail_for: Mutex::new(None),
                precond_fails: AtomicUsize::new(0),
            })
        }

        fn ops_put_id(ops: &[CommitOp], want: &str) -> bool {
            ops.iter()
                .any(|o| matches!(o, CommitOp::PutNode { id: Some(id), .. } if id == want))
        }
    }

    impl StoreBackend for InstrumentedDistMem {
        fn ensure_table(&self, s: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(s)
        }
        fn ensure_table_spec(&self, s: &TableSpec) -> Result<(), String> {
            self.inner.ensure_table_spec(s)
        }
        fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
            let should_bump = {
                let mut guard = self.bump_same_token_for.lock().unwrap();
                if guard.as_deref().is_some_and(|id| Self::ops_put_id(ops, id)) {
                    guard.take().is_some()
                } else {
                    false
                }
            };
            if should_bump {
                let now = self.clock.load(Ordering::SeqCst);
                self.inner
                    .commit(
                        &[],
                        &[CommitOp::PatchNode {
                            id: AFTER_LOOP_LEASE_KEY.into(),
                            patch: json!({
                                "expires_at_ms": now + impromptu_store::DEFAULT_AFTER_LOOP_LEASE_TTL_MS + 1,
                            }),
                            actor: STORE_PRINCIPAL.into(),
                        }],
                    )
                    .expect("bump same-token lease version");
            }
            let res = self.inner.commit(pre, ops);
            if matches!(res, Err(CommitError::PreconditionFailed(_))) {
                let matches_target = self
                    .count_precond_fail_for
                    .lock()
                    .unwrap()
                    .as_deref()
                    .is_some_and(|id| Self::ops_put_id(ops, id));
                if matches_target {
                    self.precond_fails.fetch_add(1, Ordering::SeqCst);
                }
            }
            res
        }
        fn commit_with_meta(
            &self,
            caller: &str,
            pre: &[Precondition],
            ops: &[CommitOp],
            meta: &CommitMeta,
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit_with_meta(caller, pre, ops, meta)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            if matches!(&req, StoreRead::Node { id } if id == AFTER_LOOP_LEASE_KEY) {
                self.lease_reads.fetch_add(1, Ordering::SeqCst);
                if self.fail_lease_read.load(Ordering::Acquire) {
                    return Err("transient lease read error".into());
                }
            }
            self.inner.read(req)
        }
        fn subscribe(&self, h: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(h)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
        fn now_ms(&self) -> i64 {
            self.clock.load(Ordering::SeqCst)
        }
        fn after_cursor(&self) -> Result<u64, String> {
            self.inner.after_cursor()
        }
        fn advance_after_cursor(&self, seq: u64) -> Result<u64, String> {
            self.inner.advance_after_cursor(seq)
        }
        fn advance_after_cursor_fenced(
            &self,
            seq: u64,
            lease_key: &str,
            fencing_token: u64,
        ) -> Result<u64, CommitError> {
            if self.fail_advance_cursor.load(Ordering::Acquire) {
                return Err(CommitError::Backend("transient cursor error".into()));
            }
            self.inner.advance_after_cursor_fenced(seq, lease_key, fencing_token)
        }
        fn is_distributed(&self) -> bool {
            true
        }
    }

    pub struct SharedStoreHandleOpener {
        pub store: Store,
    }

    impl StoreServerOpener for SharedStoreHandleOpener {
        fn open(&self, _params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
            Ok(OpenedStore {
                backend: Arc::clone(self.store.backend()),
                backend_name: "dist-mem".into(),
                path: Some(":inproc:".into()),
                shared_hooks: self.store.hooks().cloned(),
            })
        }
    }

    pub fn new_clocked_mem(t0: i64) -> (Arc<AtomicI64>, Arc<MemoryBackend>) {
        let clock = Arc::new(AtomicI64::new(t0));
        let cc = Arc::clone(&clock);
        let mem =
            Arc::new(MemoryBackend::new().with_clock(Arc::new(move || cc.load(Ordering::SeqCst))));
        (clock, mem)
    }

    pub async fn wait_for(timeout: Duration, mut pred: impl FnMut() -> bool, msg: &str) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if pred() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        panic!("timed out waiting for {msg}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s0a2_scoped_store_first_commit_uses_authoritative_backend_and_survives_drop() {
    use impromptu_core::{Func, Output};
    use impromptu_store::{
        Caller, StoreBackend, StoreRead, StoreReadResult, StoreServerAuth, StoreSessionAuth,
        AFTER_LOOP_LEASE_KEY, EVENT_STORE_COMMIT_AFTER,
    };
    use s0a2_r2_support::{new_clocked_mem, wait_for, InstrumentedDistMem};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tokio_util::sync::CancellationToken;

    for start_via_replay in [false, true] {
        let (clock, shared) = new_clocked_mem(1_000_000);
        shared
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some("priv-w2".into()),
                    tags: vec!["note".into()],
                    owner: "agent:w2".into(),
                    body: json!({ "visibility": "private" }),
                }],
            )
            .unwrap();
        let store = Store::from_backend(InstrumentedDistMem::new(Arc::clone(&shared), clock));
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let sc = Arc::clone(&seen);
        store
            .mutate_hook_context(move |ctx| {
                ctx.func(Func::on("rec", [EVENT_STORE_COMMIT_AFTER], move |inp, _| {
                    let sc = Arc::clone(&sc);
                    async move {
                        let t = inp.event.payload["target"].as_str().unwrap_or("").to_string();
                        sc.lock().unwrap().push(t);
                        Ok(Output::default())
                    }
                }));
                Ok(())
            })
            .unwrap();

        let sess = StoreSessionAuth::for_principal(StoreServerAuth::unarmed(), "agent:w1").unwrap();
        let scoped = sess.scoped_store(store.clone());
        assert!(
            scoped.node_get("priv-w2").is_err(),
            "priv-w2 must be denied to agent:w1"
        );

        let shutdown = CancellationToken::new();
        if start_via_replay {
            let pub_res = shared
                .commit(
                    &[],
                    &[CommitOp::PutNode {
                        id: Some("pub-w1".into()),
                        tags: vec!["note".into()],
                        owner: "agent:w1".into(),
                        body: json!({}),
                    }],
                )
                .unwrap();
            let drained = scoped.replay_after_cursor().await.unwrap();
            assert_eq!(drained, 2, "replay via scoped_store must drain unfiltered events");
            assert!(shared.after_cursor().unwrap() >= pub_res.head_seq);
        } else {
            let pub_res = scoped
                .commit_async_as(
                    &Caller::new("agent:w1"),
                    &[],
                    &[CommitOp::PutNode {
                        id: Some("pub-w1".into()),
                        tags: vec!["note".into()],
                        owner: "agent:w1".into(),
                        body: json!({}),
                    }],
                )
                .await
                .unwrap();
            wait_for(
                Duration::from_secs(2),
                || shared.after_cursor().unwrap() >= pub_res.head_seq,
                "tailer advancing past pub-w1",
            )
            .await;
        }
        assert_eq!(
            *seen.lock().unwrap(),
            vec!["priv-w2".to_string(), "pub-w1".to_string()],
            "start_via_replay={start_via_replay}: tailer must not skip events hidden from scoped principal"
        );

        // Attach shutdown through the short-lived scoped handle, then drop it and verify both
        // continued tailing and shutdown-triggered lease release use the authoritative backend.
        scoped.start_periodic_cron_tick(Duration::from_secs(60), Some(shutdown.clone()));
        drop(scoped);
        // Let any tailer poll cycle observe the dropped scoped handle.
        tokio::time::sleep(Duration::from_millis(350)).await;

        let after_res = store
            .commit_async_as(
                &Caller::new("human:alice"),
                &[],
                &[CommitOp::PutNode {
                    id: Some("after-scoped-drop".into()),
                    tags: vec!["note".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                }],
            )
            .await
            .unwrap();
        wait_for(
            Duration::from_secs(2),
            || {
                shared.after_cursor().unwrap() >= after_res.head_seq
                    && seen.lock().unwrap().iter().any(|t| t == "after-scoped-drop")
            },
            "tailer staying alive after dropping scoped_store",
        )
        .await;

        shutdown.cancel();
        wait_for(
            Duration::from_secs(2),
            || {
                matches!(
                    shared.read(StoreRead::Node { id: AFTER_LOOP_LEASE_KEY.into() }),
                    Ok(StoreReadResult::Node(Some(ref n)))
                        if n.body["holder_boot_id"] == "" && n.body["expires_at_ms"] == 0
                )
            },
            "attach_shutdown releasing lease after scoped_store drop",
        )
        .await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s0a2_preinstalled_hooks_inproc_rpc_disconnect_keeps_parent_tailer_alive() {
    use impromptu_core::{Func, Output};
    use impromptu_store::{
        build_store_registry_with_auth, mint_store_auth_token, Caller, RpcStoreBackend,
        StoreBackend, StoreOpenParams, StoreRead, StoreReadResult, StoreServerAuth,
        StoreServerOpener, AFTER_LOOP_LEASE_KEY, EVENT_STORE_COMMIT_AFTER,
    };
    use s0a2_r2_support::{new_clocked_mem, wait_for, InstrumentedDistMem, SharedStoreHandleOpener};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tokio_util::sync::CancellationToken;

    let (clock, shared) = new_clocked_mem(1_000_000);
    let parent = Store::from_backend(InstrumentedDistMem::new(Arc::clone(&shared), clock));
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let sc = Arc::clone(&seen);
    // `.after`-only (no `cron.tick` subscriber) to mirror attach_shutdown running unconditionally.
    parent
        .mutate_hook_context(move |ctx| {
            ctx.func(Func::on("rec", [EVENT_STORE_COMMIT_AFTER], move |inp, _| {
                let sc = Arc::clone(&sc);
                async move {
                    let t = inp.event.payload["target"].as_str().unwrap_or("").to_string();
                    sc.lock().unwrap().push(t);
                    Ok(Output::default())
                }
            }));
            Ok(())
        })
        .unwrap();

    let secret = [0x42u8; 32];
    let scope = "inproc-s0a2";
    let hooks = Arc::clone(parent.hooks().unwrap());
    let connect_child = |principal: &'static str, explicit_shutdown: Option<CancellationToken>| {
        let tok = mint_store_auth_token(&secret, Some(scope), principal).unwrap();
        let opener: Arc<dyn StoreServerOpener> =
            Arc::new(SharedStoreHandleOpener { store: parent.clone() });
        let mut auth = StoreServerAuth::with_secret(secret, Some(scope.into()))
            .with_primary_target(":inproc:")
            .with_preinstalled_hooks(Arc::clone(&hooks));
        if let Some(sd) = explicit_shutdown {
            auth = auth.with_shutdown(sd);
        }
        let captured = Arc::new(Mutex::new(None::<CancellationToken>));
        let cap = Arc::clone(&captured);
        async move {
            let rpc = tokio::task::spawn_blocking(move || {
                RpcStoreBackend::connect_in_process_registry_with_token(
                    move |shutdown| {
                        *cap.lock().unwrap() = Some(shutdown.clone());
                        build_store_registry_with_auth(
                            "store-inproc",
                            Some("0.1.0"),
                            opener,
                            auth,
                            shutdown,
                        )
                    },
                    Some(tok),
                    StoreOpenParams { target: ":inproc:".into(), ..Default::default() },
                )
            })
            .await
            .unwrap()
            .unwrap();
            let conn_sd = captured.lock().unwrap().clone().expect("captured conn shutdown");
            (Store::from_backend(Arc::new(rpc)).with_caller(Caller::raw(principal)), conn_sd)
        }
    };

    let (child1, conn_sd1) = connect_child("agent:child1", None).await;
    child1
        .commit_async_as(
            &Caller::new("agent:child1"),
            &[],
            &[CommitOp::PutNode {
                id: Some("from-child1".into()),
                tags: vec!["note".into()],
                owner: "agent:child1".into(),
                body: json!({}),
            }],
        )
        .await
        .unwrap();
    wait_for(
        Duration::from_secs(2),
        || seen.lock().unwrap().iter().any(|t| t == "from-child1"),
        "parent draining from-child1",
    )
    .await;
    tokio::task::spawn_blocking(move || drop(child1)).await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), conn_sd1.cancelled())
        .await
        .expect("child1 plugin/shutdown cancelled per-connection token");
    tokio::time::sleep(Duration::from_millis(100)).await;

    parent
        .commit_async_as(
            &Caller::new("human:alice"),
            &[],
            &[CommitOp::PutNode {
                id: Some("after-child1-drop".into()),
                tags: vec!["note".into()],
                owner: "human:alice".into(),
                body: json!({}),
            }],
        )
        .await
        .unwrap();
    wait_for(
        Duration::from_secs(2),
        || seen.lock().unwrap().iter().any(|t| t == "after-child1-drop"),
        "parent tailer draining after child1 disconnect",
    )
    .await;
    assert_eq!(hooks.after_loop_fencing_token(), Some(1));

    // An explicit caller-supplied server-wide shutdown token still binds shared hooks, while
    // dropping child2 leaves the parent tailer running until `server_shutdown` is cancelled.
    let server_shutdown = CancellationToken::new();
    let (child2, conn_sd2) = connect_child("agent:child2", Some(server_shutdown.clone())).await;
    tokio::task::spawn_blocking(move || drop(child2)).await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), conn_sd2.cancelled())
        .await
        .expect("child2 plugin/shutdown cancelled per-connection token");
    parent
        .commit_async_as(
            &Caller::new("human:alice"),
            &[],
            &[CommitOp::PutNode {
                id: Some("after-child2-drop".into()),
                tags: vec!["note".into()],
                owner: "human:alice".into(),
                body: json!({}),
            }],
        )
        .await
        .unwrap();
    wait_for(
        Duration::from_secs(2),
        || seen.lock().unwrap().iter().any(|t| t == "after-child2-drop"),
        "parent tailer draining after child2 disconnect",
    )
    .await;
    assert_eq!(hooks.after_loop_fencing_token(), Some(1));

    server_shutdown.cancel();
    wait_for(
        Duration::from_secs(2),
        || {
            matches!(
                shared.read(StoreRead::Node { id: AFTER_LOOP_LEASE_KEY.into() }),
                Ok(StoreReadResult::Node(Some(ref n)))
                    if n.body["holder_boot_id"] == ""
                        && n.body["expires_at_ms"] == 0
                        && n.body["fencing_token"] == 1
            )
        },
        "explicit server_shutdown releasing lease in place",
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s0a2_transient_errors_preserve_held_lease_for_graceful_release() {
    use impromptu_core::{Func, Output};
    use impromptu_store::{
        Precondition, StoreAfterCommit, StoreBackend, AFTER_LOOP_LEASE_KEY,
        EVENT_STORE_COMMIT_AFTER, STORE_PRINCIPAL,
    };
    use s0a2_r2_support::{new_clocked_mem, InstrumentedDistMem};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    // 1. Transient `advance_after_cursor_fenced` backend error preserves `held` for release.
    let (clock, shared) = new_clocked_mem(1_000_000);
    shared
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("n1".into()),
                tags: vec!["note".into()],
                owner: "human:alice".into(),
                body: json!({}),
            }],
        )
        .unwrap();
    let backend = InstrumentedDistMem::new(Arc::clone(&shared), Arc::clone(&clock));
    backend.fail_advance_cursor.store(true, Ordering::Release);
    let store = Store::from_backend(backend.clone());
    let b1 = Arc::clone(&backend);
    let arm1 = Arc::new(AtomicBool::new(true));
    let a1 = Arc::clone(&arm1);
    store
        .mutate_hook_context(move |ctx| {
            ctx.func(Func::on("noop", [EVENT_STORE_COMMIT_AFTER], move |_, _| {
                let (b1, a1) = (Arc::clone(&b1), Arc::clone(&a1));
                async move {
                    // Prevent the spawned background tailer from re-reading and masking a cleared
                    // `held` slot before we assert and shut down (one-shot so shutdown stays clear).
                    if a1.swap(false, Ordering::AcqRel) {
                        b1.fail_lease_read.store(true, Ordering::Release);
                    }
                    Ok(Output::default())
                }
            }));
            Ok(())
        })
        .unwrap();
    assert_eq!(store.replay_after_cursor().await.unwrap(), 0);
    assert_eq!(
        store.hooks().unwrap().after_loop_fencing_token(),
        Some(1),
        "transient cursor error must not clear held lease"
    );
    backend.fail_lease_read.store(false, Ordering::Release);
    store.hooks().unwrap().shutdown_oop_plugins().await;
    let rel = store.node_get(AFTER_LOOP_LEASE_KEY).unwrap().unwrap();
    assert_eq!(rel.body["holder_boot_id"], "");
    assert_eq!(rel.body["expires_at_ms"], 0);
    assert_eq!(rel.body["fencing_token"], 1);
    drop(store);

    // 2. Transient `read_lease_node` error during `check_fence_after_conflict` and renewal
    //    preserves `held`.
    let backend2 = InstrumentedDistMem::new(Arc::clone(&shared), Arc::clone(&clock));
    let store2 = Store::from_backend(backend2.clone());
    let b2 = Arc::clone(&backend2);
    let arm2 = Arc::new(AtomicBool::new(true));
    let a2 = Arc::clone(&arm2);
    store2
        .mutate_hook_context(move |ctx| {
            ctx.func(Func::on("conflict_apply", [EVENT_STORE_COMMIT_AFTER], move |inp, _| {
                let (b2, a2) = (Arc::clone(&b2), Arc::clone(&a2));
                async move {
                    if inp.event.payload["target"] == "n1" {
                        if a2.swap(false, Ordering::AcqRel) {
                            b2.fail_lease_read.store(true, Ordering::Release);
                        }
                        let apply = StoreAfterCommit {
                            preconditions: vec![Precondition::NodeVersion {
                                id: "n1".into(),
                                expected: 999,
                            }],
                            ops: vec![CommitOp::PutNode {
                                id: Some("never".into()),
                                tags: vec!["note".into()],
                                owner: STORE_PRINCIPAL.into(),
                                body: json!({}),
                            }],
                            ..Default::default()
                        };
                        return Ok(Output::default().with_emit(apply.into_event()));
                    }
                    Ok(Output::default())
                }
            }));
            Ok(())
        })
        .unwrap();
    assert_eq!(store2.replay_after_cursor().await.unwrap(), 0);
    assert_eq!(
        store2.hooks().unwrap().after_loop_fencing_token(),
        Some(2),
        "transient lease read error in conflict check must not clear held lease"
    );
    clock.fetch_add(impromptu_store::DEFAULT_AFTER_LOOP_LEASE_TTL_MS / 3, Ordering::SeqCst);
    assert!(store2.replay_after_cursor().await.is_err());
    assert_eq!(
        store2.hooks().unwrap().after_loop_fencing_token(),
        Some(2),
        "transient lease read error during renewal must not clear held lease"
    );
    backend2.fail_lease_read.store(false, Ordering::Release);
    store2.hooks().unwrap().shutdown_oop_plugins().await;
    let rel2 = store2.node_get(AFTER_LOOP_LEASE_KEY).unwrap().unwrap();
    assert_eq!(rel2.body["holder_boot_id"], "");
    assert_eq!(rel2.body["expires_at_ms"], 0);
    assert_eq!(rel2.body["fencing_token"], 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s0a2_slow_after_and_before_hooks_heartbeat_renew_without_cas_livelock() {
    use impromptu_core::{Func, Output};
    use impromptu_store::{
        Caller, StoreAfterCommit, StoreBackend, StoreRead, StoreReadResult, AFTER_LOOP_LEASE_KEY,
        DEFAULT_AFTER_LOOP_LEASE_TTL_MS, DEFAULT_AFTER_LOOP_POLL_INTERVAL,
        EVENT_STORE_COMMIT_AFTER, EVENT_STORE_COMMIT_BEFORE, STORE_PRINCIPAL,
    };
    use s0a2_r2_support::{new_clocked_mem, wait_for, InstrumentedDistMem};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::Notify;

    let t0 = 1_000_000i64;
    let step = DEFAULT_AFTER_LOOP_LEASE_TTL_MS / 3;
    let (clock, shared) = new_clocked_mem(t0);
    let read_lease = || match shared.read(StoreRead::Node { id: AFTER_LOOP_LEASE_KEY.into() }) {
        Ok(StoreReadResult::Node(Some(n))) => n,
        other => panic!("expected lease node, got {other:?}"),
    };

    let backend_a = InstrumentedDistMem::new(Arc::clone(&shared), Arc::clone(&clock));
    let store_a = Store::from_backend(backend_a.clone());
    let after_entered = Arc::new(Notify::new());
    let after_release = Arc::new(Notify::new());
    let before_entered = Arc::new(Notify::new());
    let before_release = Arc::new(Notify::new());
    let expire_entered = Arc::new(Notify::new());
    let expire_release = Arc::new(Notify::new());
    let before_calls = Arc::new(AtomicUsize::new(0));
    {
        let (ae, ar, be, br, ee, er, bc) = (
            Arc::clone(&after_entered),
            Arc::clone(&after_release),
            Arc::clone(&before_entered),
            Arc::clone(&before_release),
            Arc::clone(&expire_entered),
            Arc::clone(&expire_release),
            Arc::clone(&before_calls),
        );
        // Strictly `.after` + `.before` (no `cron.tick` subscriber).
        store_a
            .mutate_hook_context(move |ctx| {
                ctx.func(Func::on("slow_before", [EVENT_STORE_COMMIT_BEFORE], move |inp, _| {
                    let (be, br, bc) = (Arc::clone(&be), Arc::clone(&br), Arc::clone(&bc));
                    async move {
                        let ops: Vec<CommitOp> =
                            serde_json::from_value(inp.event.payload["ops"].clone()).unwrap();
                        if ops.iter().any(
                            |o| matches!(o, CommitOp::PutNode { id: Some(id), .. } if id == "slow-after-out"),
                        ) {
                            bc.fetch_add(1, Ordering::SeqCst);
                            be.notify_one();
                            br.notified().await;
                        }
                        Ok(Output::default())
                    }
                }));
                ctx.func(Func::on("slow_after", [EVENT_STORE_COMMIT_AFTER], move |inp, _| {
                    let (ae, ar, ee, er) =
                        (Arc::clone(&ae), Arc::clone(&ar), Arc::clone(&ee), Arc::clone(&er));
                    async move {
                        match inp.event.payload["target"].as_str() {
                            Some("slow-ev") => {
                                ae.notify_one();
                                ar.notified().await;
                                let apply = StoreAfterCommit {
                                    ops: vec![CommitOp::PutNode {
                                        id: Some("slow-after-out".into()),
                                        tags: vec!["note".into()],
                                        owner: STORE_PRINCIPAL.into(),
                                        body: json!({ "ok": true }),
                                    }],
                                    ..Default::default()
                                };
                                Ok(Output::default().with_emit(apply.into_event()))
                            }
                            Some("expire-ev") => {
                                ee.notify_one();
                                er.notified().await;
                                let apply = StoreAfterCommit {
                                    ops: vec![CommitOp::PutNode {
                                        id: Some("expired-write".into()),
                                        tags: vec!["note".into()],
                                        owner: STORE_PRINCIPAL.into(),
                                        body: json!({}),
                                    }],
                                    ..Default::default()
                                };
                                Ok(Output::default().with_emit(apply.into_event()))
                            }
                            _ => Ok(Output::default()),
                        }
                    }
                }));
                Ok(())
            })
            .unwrap();
    }

    assert_eq!(store_a.replay_after_cursor().await.unwrap(), 0);
    assert_eq!(store_a.hooks().unwrap().after_loop_fencing_token(), Some(1));
    let alice = Caller::new("human:alice");
    let slow_res = store_a
        .commit_async_as(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: Some("slow-ev".into()),
                tags: vec!["note".into()],
                owner: alice.principal.clone(),
                body: json!({}),
            }],
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), after_entered.notified())
        .await
        .expect("entered slow-ev .after");

    // Zero DB I/O from heartbeat while `!needs_renew`.
    let reads_before = backend_a.lease_reads.load(Ordering::SeqCst);
    tokio::time::sleep(DEFAULT_AFTER_LOOP_POLL_INTERVAL + Duration::from_millis(120)).await;
    assert_eq!(backend_a.lease_reads.load(Ordering::SeqCst), reads_before);

    // (a) Step clock in TTL/3 increments past original TTL during paused `.after`.
    for i in 1..=4 {
        let now = clock.fetch_add(step, Ordering::SeqCst) + step;
        let want_exp = now + DEFAULT_AFTER_LOOP_LEASE_TTL_MS;
        wait_for(
            Duration::from_secs(2),
            || {
                let n = read_lease();
                n.body["fencing_token"] == 1
                    && n.body["acquired_at_ms"] == t0
                    && n.body["expires_at_ms"] == want_exp
            },
            &format!("heartbeat renewal #{i} during paused .after"),
        )
        .await;
    }
    assert!(clock.load(Ordering::SeqCst) > t0 + DEFAULT_AFTER_LOOP_LEASE_TTL_MS);
    after_release.notify_one();

    // (b) Step clock in TTL/3 increments past TTL again during paused StoreAfterCommit `.before`,
    //     plus trigger one narrow same-token renewal right inside `backend.commit`.
    tokio::time::timeout(Duration::from_secs(2), before_entered.notified())
        .await
        .expect("entered slow-after-out .before");
    let before_start = clock.load(Ordering::SeqCst);
    for i in 1..=4 {
        let now = clock.fetch_add(step, Ordering::SeqCst) + step;
        let want_exp = now + DEFAULT_AFTER_LOOP_LEASE_TTL_MS;
        wait_for(
            Duration::from_secs(2),
            || {
                let n = read_lease();
                n.body["fencing_token"] == 1
                    && n.body["acquired_at_ms"] == t0
                    && n.body["expires_at_ms"] == want_exp
            },
            &format!("heartbeat renewal #{i} during paused .before"),
        )
        .await;
    }
    assert!(clock.load(Ordering::SeqCst) > before_start + DEFAULT_AFTER_LOOP_LEASE_TTL_MS);
    *backend_a.bump_same_token_for.lock().unwrap() = Some("slow-after-out".into());
    *backend_a.count_precond_fail_for.lock().unwrap() = Some("slow-after-out".into());
    before_release.notify_one();

    wait_for(
        Duration::from_secs(2),
        || {
            store_a.node_get("slow-after-out").unwrap().is_some()
                && shared.after_cursor().unwrap() >= slow_res.head_seq
        },
        "slow-after-out committed and cursor advanced",
    )
    .await;
    assert_eq!(before_calls.load(Ordering::SeqCst), 1, ".before must not re-run on self-renewal");
    assert_eq!(
        backend_a.precond_fails.load(Ordering::SeqCst),
        1,
        "narrow same-token CAS conflict should retry backend.commit once"
    );
    assert_eq!(store_a.hooks().unwrap().after_loop_fencing_token(), Some(1));
    assert_eq!(read_lease().body["fencing_token"], 1);
    assert_eq!(read_lease().body["acquired_at_ms"], t0);

    // (c) Heartbeat is strictly renew-only: once expired, it never re-acquires token 2 and yields
    //     cleanly to a peer steal.
    store_a
        .commit_async_as(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: Some("expire-ev".into()),
                tags: vec!["note".into()],
                owner: alice.principal.clone(),
                body: json!({}),
            }],
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), expire_entered.notified())
        .await
        .expect("entered expire-ev .after");
    let exp_before = read_lease().body["expires_at_ms"].as_i64().unwrap();
    clock.store(exp_before + 10, Ordering::SeqCst);
    tokio::time::sleep(DEFAULT_AFTER_LOOP_POLL_INTERVAL * 2 + Duration::from_millis(120)).await;
    assert_eq!(read_lease().body["fencing_token"], 1, "heartbeat must not re-acquire after expiry");
    assert_eq!(read_lease().body["expires_at_ms"], exp_before);
    assert_eq!(store_a.hooks().unwrap().after_loop_fencing_token(), None);

    let backend_b = InstrumentedDistMem::new(Arc::clone(&shared), Arc::clone(&clock));
    let store_b = Store::from_backend(backend_b.clone());
    let steal_entered = Arc::new(Notify::new());
    let steal_release = Arc::new(Notify::new());
    let steal_before_calls = Arc::new(AtomicUsize::new(0));
    {
        let (se, sr, sbc) = (
            Arc::clone(&steal_entered),
            Arc::clone(&steal_release),
            Arc::clone(&steal_before_calls),
        );
        store_b
            .mutate_hook_context(move |ctx| {
                ctx.func(Func::on("steal_before", [EVENT_STORE_COMMIT_BEFORE], move |inp, _| {
                    let sbc = Arc::clone(&sbc);
                    async move {
                        let ops: Vec<CommitOp> =
                            serde_json::from_value(inp.event.payload["ops"].clone()).unwrap();
                        if ops.iter().any(
                            |o| matches!(o, CommitOp::PutNode { id: Some(id), .. } if id == "stolen-write"),
                        ) {
                            sbc.fetch_add(1, Ordering::SeqCst);
                        }
                        Ok(Output::default())
                    }
                }));
                ctx.func(Func::on("steal_after", [EVENT_STORE_COMMIT_AFTER], move |inp, _| {
                    let (se, sr) = (Arc::clone(&se), Arc::clone(&sr));
                    async move {
                        if inp.event.payload["target"] == "steal-ev" {
                            se.notify_one();
                            sr.notified().await;
                            let apply = StoreAfterCommit {
                                ops: vec![CommitOp::PutNode {
                                    id: Some("stolen-write".into()),
                                    tags: vec!["note".into()],
                                    owner: STORE_PRINCIPAL.into(),
                                    body: json!({}),
                                }],
                                ..Default::default()
                            };
                            return Ok(Output::default().with_emit(apply.into_event()));
                        }
                        Ok(Output::default())
                    }
                }));
                Ok(())
            })
            .unwrap();
    }
    let _ = store_b.replay_after_cursor().await.unwrap();
    assert_eq!(store_b.hooks().unwrap().after_loop_fencing_token(), Some(2));
    expire_release.notify_one();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(store_b.node_get("expired-write").unwrap().is_none());

    // (d) Direct Precondition::NodeVersion CAS fence while shared `now < held.expires_at_ms`.
    store_b
        .commit_async_as(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: Some("steal-ev".into()),
                tags: vec!["note".into()],
                owner: alice.principal.clone(),
                body: json!({}),
            }],
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), steal_entered.notified())
        .await
        .expect("entered steal-ev .after");
    let now = clock.load(Ordering::SeqCst);
    assert!(now < read_lease().body["expires_at_ms"].as_i64().unwrap());
    shared
        .commit(
            &[],
            &[CommitOp::PatchNode {
                id: AFTER_LOOP_LEASE_KEY.into(),
                patch: json!({
                    "holder_boot_id": "boot_intruder",
                    "fencing_token": 3,
                    "expires_at_ms": now + DEFAULT_AFTER_LOOP_LEASE_TTL_MS,
                }),
                actor: STORE_PRINCIPAL.into(),
            }],
        )
        .unwrap();
    *backend_b.count_precond_fail_for.lock().unwrap() = Some("stolen-write".into());
    steal_release.notify_one();
    wait_for(
        Duration::from_secs(2),
        || store_b.hooks().unwrap().after_loop_fencing_token().is_none(),
        "store_b clearing held lease after CAS fence loss",
    )
    .await;
    assert_eq!(backend_b.precond_fails.load(Ordering::SeqCst), 1);
    assert_eq!(steal_before_calls.load(Ordering::SeqCst), 1, "fence loss must not retry .before");
    assert!(store_b.node_get("stolen-write").unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s0a2_store_after_commit_before_hook_survives_cron_self_renewal() {
    use impromptu_core::{Event, Func, Output};
    use impromptu_store::{
        Caller, StoreAfterCommit, StoreBackend, DEFAULT_AFTER_LOOP_LEASE_TTL_MS,
        EVENT_STORE_COMMIT_AFTER, EVENT_STORE_COMMIT_BEFORE, STORE_PRINCIPAL,
    };
    use s0a2_r2_support::{new_clocked_mem, wait_for, InstrumentedDistMem};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::Notify;

    let step = DEFAULT_AFTER_LOOP_LEASE_TTL_MS / 3;
    let (clock, shared) = new_clocked_mem(1_000_000);
    let store = Store::from_backend(InstrumentedDistMem::new(Arc::clone(&shared), Arc::clone(&clock)));
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let calls = Arc::new(AtomicUsize::new(0));
    {
        let (ent, rel, c) = (Arc::clone(&entered), Arc::clone(&release), Arc::clone(&calls));
        store
            .mutate_hook_context(move |ctx| {
                ctx.func(Func::on("cron_noop", ["cron.tick"], |_, _| async {
                    Ok(Output::default())
                }));
                ctx.func(Func::on("pause_before", [EVENT_STORE_COMMIT_BEFORE], move |inp, _| {
                    let (ent, rel, c) = (Arc::clone(&ent), Arc::clone(&rel), Arc::clone(&c));
                    async move {
                        let ops: Vec<CommitOp> =
                            serde_json::from_value(inp.event.payload["ops"].clone()).unwrap();
                        if ops.iter().any(
                            |o| matches!(o, CommitOp::PutNode { id: Some(id), .. } if id == "cron-race-out"),
                        ) && c.fetch_add(1, Ordering::SeqCst) == 0
                        {
                            ent.notify_one();
                            rel.notified().await;
                        }
                        Ok(Output::default())
                    }
                }));
                ctx.func(Func::on("emit_apply", [EVENT_STORE_COMMIT_AFTER], |inp, _| async move {
                    if inp.event.payload["target"] == "trigger" {
                        let apply = StoreAfterCommit {
                            ops: vec![CommitOp::PutNode {
                                id: Some("cron-race-out".into()),
                                tags: vec!["note".into()],
                                owner: STORE_PRINCIPAL.into(),
                                body: json!({}),
                            }],
                            ..Default::default()
                        };
                        return Ok(Output::default().with_emit(apply.into_event()));
                    }
                    Ok(Output::default())
                }));
                Ok(())
            })
            .unwrap();
    }
    assert_eq!(store.replay_after_cursor().await.unwrap(), 0);
    let trig = store
        .commit_async_as(
            &Caller::new("human:alice"),
            &[],
            &[CommitOp::PutNode {
                id: Some("trigger".into()),
                tags: vec!["note".into()],
                owner: "human:alice".into(),
                body: json!({}),
            }],
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .expect("entered pause_before");
    clock.fetch_add(step, Ordering::SeqCst);
    assert_eq!(store.dispatch_store_event(Event::new("cron.tick", json!({}))).await.unwrap().len(), 1);
    release.notify_one();
    wait_for(
        Duration::from_secs(2),
        || {
            store.node_get("cron-race-out").unwrap().is_some()
                && shared.after_cursor().unwrap() >= trig.head_seq
        },
        "cron-race-out committed",
    )
    .await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "StoreAfterCommit must refresh lease version after .before instead of re-running .before"
    );
}

#[test]
fn m2_2a_owner_only_fail_closed_and_bodiless_node_events_require_visibility() {
    use impromptu_store::rpc_server::{StoreServerAuth, StoreSessionAuth};
    use impromptu_store::{
        Caller, CommitError, MemoryBackend, Precondition, Store, StoreBackend, StoreEvent,
        StoreRead, StoreReadResult,
    };
    use std::collections::HashMap;
    use std::sync::Arc;

    let mem: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let store = Store::from_backend_unhooked(Arc::clone(&mem));
    let alice = Caller::human("alice").unwrap();
    store
        .commit_as(
            &alice,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("oo-tag".into()),
                    tags: vec!["note".into(), "visibility:owner_only".into()],
                    owner: "human:alice".into(),
                    body: json!({"s": 1}),
                },
                CommitOp::PutNode {
                    id: Some("oo-dash".into()),
                    tags: vec!["note".into()],
                    owner: "human:alice".into(),
                    body: json!({"visibility": "owner-only", "s": 2}),
                },
                CommitOp::PutNode {
                    id: Some("live-pub".into()),
                    tags: vec!["note".into(), "channel:general".into()],
                    owner: "human:alice".into(),
                    body: json!({"channel": "general"}),
                },
                CommitOp::PutNode {
                    id: Some("live-oo".into()),
                    tags: vec!["note".into(), "channel:general".into()],
                    owner: "human:alice".into(),
                    body: json!({"visibility": "owner_only"}),
                },
            ],
        )
        .unwrap();

    // MultiUser with authorizer: None fails closed on owner_only/owner-only for all human:*
    // across direct reads, node queries, tag counts, events, and precondition probes.
    let mu_no_authz = StoreServerAuth::unarmed();
    let mu_bob = StoreSessionAuth::for_principal(mu_no_authz.clone(), "human:bob")
        .unwrap()
        .read_policy();
    let mu_alice = StoreSessionAuth::for_principal(mu_no_authz, "human:alice")
        .unwrap()
        .read_policy();
    for pol in [&mu_bob, &mu_alice] {
        for id in ["oo-tag", "oo-dash", "live-oo"] {
            assert!(pol.execute_read(mem.as_ref(), StoreRead::Node { id: id.into() }).is_err());
            let pre_err = pol
                .authorize_commit_nodes(
                    mem.as_ref(),
                    &[Precondition::NodeVersion { id: id.into(), expected: 99 }],
                    &[],
                )
                .unwrap_err();
            assert!(matches!(pre_err, CommitError::PermissionDenied(_)));
        }
        assert!(pol.execute_read(mem.as_ref(), StoreRead::Node { id: "live-pub".into() }).is_ok());
        let StoreReadResult::TagCounts(tcs) = pol
            .execute_read(mem.as_ref(), StoreRead::TagCounts { prefix: None })
            .unwrap()
        else {
            panic!("expected TagCounts");
        };
        assert!(tcs.iter().all(|tc| !tc.tag.starts_with("visibility:owner")));
        let oo_ev = StoreEvent {
            seq: 50,
            kind: "node.deleted".into(),
            actor: "human:alice".into(),
            target: "gone-oo".into(),
            payload: json!({"id": "gone-oo", "visibility": ["owner_only"]}),
            created_at: 1,
            client_op_id: None,
        };
        assert!(!pol.is_event_visible(mem.as_ref(), &oo_ev, &mut HashMap::new()).unwrap());
        // Reply event referencing an existing invisible thread_id is hidden.
        let reply_ev = StoreEvent {
            seq: 51,
            kind: "message".into(),
            actor: "human:alice".into(),
            target: "role:lead".into(),
            payload: json!({"channel": "general", "thread_id": "live-oo", "body": "leak"}),
            created_at: 2,
            client_op_id: None,
        };
        assert!(!pol.is_event_visible(mem.as_ref(), &reply_ev, &mut HashMap::new()).unwrap());
        // Synthetic missing thread_id on a non-node event stays visible.
        let synth_ev = StoreEvent {
            seq: 52,
            kind: "message".into(),
            actor: "human:alice".into(),
            target: "role:lead".into(),
            payload: json!({"thread_id": "fw-thread-missing", "body": "ok"}),
            created_at: 3,
            client_op_id: None,
        };
        assert!(pol.is_event_visible(mem.as_ref(), &synth_ev, &mut HashMap::new()).unwrap());
    }

    // SingleUser human:* parity stays green.
    let su_bob = StoreSessionAuth::for_principal(StoreServerAuth::unarmed(), "human:bob")
        .unwrap()
        .read_policy();
    for id in ["oo-tag", "oo-dash", "live-oo"] {
        assert!(su_bob.execute_read(mem.as_ref(), StoreRead::Node { id: id.into() }).is_err());
    }

    // Bodiless node.* events on Node(None) require explicit top-level `visibility`.
    let w1 = StoreSessionAuth::for_principal(StoreServerAuth::unarmed(), "agent:w1")
        .unwrap()
        .read_policy();
    let mk_ev = |seq: u64, kind: &str, target: &str, payload: serde_json::Value| StoreEvent {
        seq,
        kind: kind.into(),
        actor: "human:alice".into(),
        target: target.into(),
        payload,
        created_at: seq as i64,
        client_op_id: None,
    };
    let mut cache = HashMap::new();
    for (i, (kind, payload, want)) in [
        ("node.deleted", json!({"id": "gone-a", "channel": "general"}), false),
        ("node.deleted", json!({"id": "gone-a", "tags": ["channel:general"]}), false),
        ("node.deleted", json!({"id": "gone-a", "body": {"channel": "general"}}), false),
        ("node.deleted", json!({"id": "gone-a", "channel": "general", "visibility": []}), true),
        ("node.deleted", json!({"id": "gone-a", "visibility": [123]}), false),
        ("node.tags_added", json!({"id": "gone-a", "tags": ["channel:general"]}), false),
        ("node.tags_added", json!({"id": "gone-a", "tags": ["channel:general"], "visibility": []}), true),
        ("node.tags_removed", json!({"id": "gone-a", "channel": "general"}), false),
        ("node.tags_removed", json!({"id": "gone-a", "channel": "general", "visibility": []}), true),
        ("node.put", json!({"id": "gone-a", "channel": "general"}), false),
        ("node.put", json!({"id": "gone-a", "channel": "general", "body": null}), false),
        ("node.put", json!({"id": "gone-a", "channel": "general", "body": "text"}), false),
        ("node.put", json!({"id": "gone-a", "channel": "general", "body": {"ok": true}}), true),
        ("node.put", json!({"id": "gone-a", "channel": "general", "body": {"ok": true}, "body_omitted": true}), false),
        ("node.patched", json!({"id": "gone-a", "tags": ["channel:general"]}), false),
        ("node.patched", json!({"id": "gone-a", "tags": ["channel:general"], "visibility": "board"}), true),
        ("note.ping", json!({"id": "gone-a", "channel": "general"}), true),
    ]
    .into_iter()
    .enumerate()
    {
        let ev = mk_ev(100 + i as u64, kind, "gone-a", payload.clone());
        assert_eq!(
            w1.is_event_visible(mem.as_ref(), &ev, &mut cache).unwrap(),
            want,
            "kind={kind} payload={payload}"
        );
    }
    // Live-node node.tags_added still checks Node(Some).
    assert!(w1
        .is_event_visible(
            mem.as_ref(),
            &mk_ev(200, "node.tags_added", "live-pub", json!({"id": "live-pub", "tags": ["x"]})),
            &mut cache,
        )
        .unwrap());
    assert!(!w1
        .is_event_visible(
            mem.as_ref(),
            &mk_ev(201, "node.tags_added", "live-oo", json!({"id": "live-oo", "tags": ["x"]})),
            &mut cache,
        )
        .unwrap());
}

#[test]
fn m2_2a_dynamic_multi_user_owner_only_gating_without_authorizer() {
    use impromptu_store::backend::{IncomingTreeQuery, TaggedPageQuery};
    use impromptu_store::orm::{ColSpec, ColType, SqlVal, TableSpec};
    use impromptu_store::rpc_server::{StoreServerAuth, StoreSessionAuth};
    use impromptu_store::{
        Caller, CommitError, Handle, MemoryBackend, Precondition, Store, StoreBackend, StoreEvent,
        StoreRead, StoreReadResult,
    };
    use std::collections::{BTreeMap, HashMap};
    use std::sync::Arc;

    let sm_spec = TableSpec {
        name: "store_members".into(),
        primary_key: "principal".into(),
        columns: vec![
            ColSpec::new("principal", ColType::Text),
            ColSpec::new("role", ColType::Text),
            ColSpec::new("status", ColType::Text),
        ],
        indexes: Vec::new(),
        versioned: true,
    };
    let seed_base = || {
        let mem: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
        let store = Store::from_backend_unhooked(Arc::clone(&mem));
        let sc = Caller::store();
        store
            .commit_as(
                &sc,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("human:alice".into()),
                        tags: vec!["actor".into(), "human".into(), "role:owner".into()],
                        owner: "store".into(),
                        body: json!({}),
                    },
                    CommitOp::PutNode {
                        id: Some("human:grace".into()),
                        tags: vec!["actor".into(), "human".into(), "role:revoked".into()],
                        owner: "store".into(),
                        body: json!({}),
                    },
                    CommitOp::PutNode {
                        id: Some("pub-root".into()),
                        tags: vec!["note".into()],
                        owner: "human:alice".into(),
                        body: json!({"ok": true}),
                    },
                    CommitOp::PutNode {
                        id: Some("oo-tag".into()),
                        tags: vec!["note".into(), "visibility:owner_only".into()],
                        owner: "human:alice".into(),
                        body: json!({"s": 1}),
                    },
                    CommitOp::PutNode {
                        id: Some("oo-dash".into()),
                        tags: vec!["note".into(), "visibility:owner-only".into()],
                        owner: "human:alice".into(),
                        body: json!({"s": 2}),
                    },
                    CommitOp::PutNode {
                        id: Some("oo-body".into()),
                        tags: vec!["note".into()],
                        owner: "human:alice".into(),
                        body: json!({"visibility": "owner_only", "s": 3}),
                    },
                    CommitOp::PutNode {
                        id: Some("blob:oo-sha".into()),
                        tags: vec!["blob_ref".into(), "visibility:owner_only".into()],
                        owner: "human:alice".into(),
                        body: json!({"id": "oo-sha"}),
                    },
                    CommitOp::PutEdge {
                        actor: "store".into(),
                        src: "oo-tag".into(),
                        dst: Handle::Node("pub-root".into()),
                        kind: Some("replies_to".into()),
                    },
                    CommitOp::PutEdge {
                        actor: "store".into(),
                        src: "oo-body".into(),
                        dst: Handle::Node("pub-root".into()),
                        kind: Some("replies_to".into()),
                    },
                ],
            )
            .unwrap();
        (mem, store)
    };
    let check_principal = |label: &str, be: &dyn StoreBackend, who: &str, want_oo: bool| {
        // Static server.multi_user == false, authorizer == None.
        let pol = StoreSessionAuth::for_principal(StoreServerAuth::unarmed(), who)
            .unwrap()
            .read_policy();
        assert!(pol.execute_read(be, StoreRead::Node { id: "pub-root".into() }).is_ok());
        for id in ["oo-tag", "oo-dash", "oo-body", "blob:oo-sha"] {
            let rd = pol.execute_read(be, StoreRead::Node { id: id.into() });
            assert_eq!(rd.is_ok(), want_oo, "{label} {who} read {id}: {rd:?}");
            let StoreReadResult::Node(Some(node)) =
                be.read(StoreRead::Node { id: id.into() }).unwrap()
            else {
                panic!("missing {id}");
            };
            assert_eq!(
                pol.is_node_visible_for_backend(be, &node).unwrap(),
                want_oo,
                "{label} {who} is_node_visible_for_backend {id}"
            );
            // Backend-less static is_node_visible stays unchanged (true for human, multi_user=false).
            assert!(!pol.is_node_visible(&node), "{label} {who} static is_node_visible {id}");
            let pre = pol.authorize_commit_nodes(
                be,
                &[Precondition::NodeVersion { id: id.into(), expected: 99 }],
                &[],
            );
            assert_eq!(pre.is_ok(), want_oo, "{label} {who} single pre {id}: {pre:?}");
            if !want_oo {
                assert!(matches!(pre, Err(CommitError::PermissionDenied(_))));
            }
        }
        // Batched (>1 IDs, exercises NodePrefetch) authorize_commit_nodes.
        let batch_pre = pol.authorize_commit_nodes(
            be,
            &[
                Precondition::NodeVersion { id: "pub-root".into(), expected: 1 },
                Precondition::NodeVersion { id: "oo-body".into(), expected: 99 },
            ],
            &[],
        );
        assert_eq!(batch_pre.is_ok(), want_oo, "{label} {who} batch pre: {batch_pre:?}");

        let StoreReadResult::TagCounts(tcs) =
            pol.execute_read(be, StoreRead::TagCounts { prefix: None }).unwrap()
        else {
            panic!("expected TagCounts");
        };
        assert_eq!(
            tcs.iter().any(|tc| tc.tag.starts_with("visibility:owner")),
            want_oo,
            "{label} {who} TagCounts"
        );
        let StoreReadResult::NodeTagEntries(ntes) = pol
            .execute_read(
                be,
                StoreRead::NodeTagEntries {
                    id: None,
                    tag: None,
                    before_ts: None,
                    before_id: None,
                    limit: Some(100),
                },
            )
            .unwrap()
        else {
            panic!("expected NodeTagEntries");
        };
        assert_eq!(
            ntes.iter().any(|e| e.node_id.starts_with("oo-") || e.tag.starts_with("visibility:owner")),
            want_oo,
            "{label} {who} NodeTagEntries"
        );
        let active = pol.execute_active_nodes_page(be, None, 100).unwrap();
        assert_eq!(
            active.iter().any(|n| n.id.starts_with("oo-") || n.id == "blob:oo-sha"),
            want_oo,
            "{label} {who} active_nodes_page"
        );
        let page = pol
            .execute_tagged_page(
                be,
                &TaggedPageQuery {
                    tag: "note".into(),
                    include_out_edges: true,
                    include_tag_entries: true,
                    limit: Some(10),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(
            page.items.iter().any(|it| it.node.id.starts_with("oo-")),
            want_oo,
            "{label} {who} tagged_page"
        );
        let tree = pol
            .execute_incoming_tree(
                be,
                &IncomingTreeQuery {
                    root_id: "pub-root".into(),
                    edge_kinds: vec!["replies_to".into()],
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(!tree.items.is_empty(), want_oo, "{label} {who} incoming_tree");
        let oo_ev = StoreEvent {
            seq: 90,
            kind: "node.deleted".into(),
            actor: "human:alice".into(),
            target: "gone-oo".into(),
            payload: json!({"id": "gone-oo", "visibility": ["owner_only"]}),
            created_at: 1,
            client_op_id: None,
        };
        assert_eq!(
            pol.is_event_visible(be, &oo_ev, &mut HashMap::new()).unwrap(),
            want_oo,
            "{label} {who} oo_ev"
        );
        let blob_rd = pol.authorize_file_read_for_backend(be, "blobs/oo-sha", None);
        assert_eq!(blob_rd.is_ok(), want_oo, "{label} {who} blob file_action: {blob_rd:?}");
    };

    // 1. store:meta-only MultiUser (no store_members, no authorizer): fails closed for all human:*.
    let (meta_mem, _meta_store) = seed_base();
    for who in ["human:alice", "human:carol", "human:bob", "human:dave", "human:owner"] {
        check_principal("meta-only", meta_mem.as_ref(), who, false);
    }

    // 2. store_members-only MultiUser (no store:meta, no authorizer): only active, non-revoked
    //    store_members Owner (human:dana) sees owner_only; demoted alice (legacy role:owner tag),
    //    Admin, Member, Guest, suspended Owner, revoked-node Owner, unlisted, and human:owner get 0.
    let (sm_mem, sm_store) = seed_base();
    sm_store.ensure_table_spec(&sm_spec).unwrap();
    let ops: Vec<CommitOp> = [
        ("human:dana", "owner", "active"),
        ("human:grace", "owner", "active"),
        ("human:eve", "owner", "suspended"),
        ("human:carol", "admin", "active"),
        ("human:alice", "member", "active"),
        ("human:bob", "member", "active"),
        ("human:dave", "guest", "active"),
        ("human:frank", "member", "revoked"),
    ]
    .into_iter()
    .map(|(p, r, s)| CommitOp::TablePut {
        table: "store_members".into(),
        pk: SqlVal::Text(p.into()),
        values: BTreeMap::from([
            ("principal".into(), SqlVal::Text(p.into())),
            ("role".into(), SqlVal::Text(r.into())),
            ("status".into(), SqlVal::Text(s.into())),
        ]),
        actor: "store".into(),
        silent: false,
    })
    .collect();
    sm_store.commit_as(&Caller::store(), &[], &ops).unwrap();
    assert!(sm_store.node_get("store:meta").unwrap().is_none());
    for (who, want) in [
        ("human:dana", true),
        ("human:grace", false),
        ("human:eve", false),
        ("human:carol", false),
        ("human:alice", false),
        ("human:bob", false),
        ("human:dave", false),
        ("human:frank", false),
        ("human:mallory", false),
        ("human:owner", false),
    ] {
        check_principal("sm-only", sm_mem.as_ref(), who, want);
    }
    // Explicit static multi_user: true with authorizer: None allows an active unrevoked
    // rostered Owner against the backend (while still failing closed without a backend).
    let static_mu_dana = StoreSessionAuth::for_principal(
        StoreServerAuth::unarmed(),
        "human:dana",
    )
    .unwrap()
    .read_policy();
    assert!(static_mu_dana
        .execute_read(sm_mem.as_ref(), StoreRead::Node { id: "oo-tag".into() })
        .is_ok());

    // 3. Cached visibility invalidates on store:meta, store_members, and node:<bound> events.
    let bob_pol = StoreSessionAuth::for_principal(StoreServerAuth::unarmed(), "human:bob")
        .unwrap()
        .read_policy();
    let (flip_mem, _flip_store) = seed_base();
    let mut cache = HashMap::new();
    let tick = StoreEvent {
        seq: 1,
        kind: "note.tick".into(),
        actor: "human:alice".into(),
        target: "node:oo-body".into(),
        payload: json!({}),
        created_at: 1,
        client_op_id: None,
    };
    assert!(!bob_pol.is_event_visible(flip_mem.as_ref(), &tick, &mut cache).unwrap());
    let meta_ev = StoreEvent {
        seq: 2,
        kind: "node.put".into(),
        actor: "store".into(),
        target: "node:store:meta".into(),
        payload: json!({"id": "store:meta"}),
        created_at: 2,
        client_op_id: None,
    };
    assert!(!bob_pol.is_event_visible(flip_mem.as_ref(), &meta_ev, &mut cache).unwrap());
    assert!(!bob_pol.is_event_visible(flip_mem.as_ref(), &tick, &mut cache).unwrap());
    let sm_ev = StoreEvent {
        seq: 3,
        kind: "table.put".into(),
        actor: "store".into(),
        target: "store_members:human:dana".into(),
        payload: json!({"table": "store_members"}),
        created_at: 3,
        client_op_id: None,
    };
    assert!(bob_pol.observe_event(&sm_ev));
    let self_rev_ev = StoreEvent {
        seq: 4,
        kind: "node.tags_added".into(),
        actor: "store".into(),
        target: "node:human:bob".into(),
        payload: json!({"id": "human:bob", "tags": ["role:revoked"]}),
        created_at: 4,
        client_op_id: None,
    };
    assert!(bob_pol.observe_event(&self_rev_ev));
    let msg_to_bob = StoreEvent {
        seq: 5,
        kind: "message".into(),
        actor: "human:alice".into(),
        target: "human:bob".into(),
        payload: json!({"body": "hi"}),
        created_at: 5,
        client_op_id: None,
    };
    assert!(!bob_pol.observe_event(&msg_to_bob));
}

#[test]
fn execute_events_page_mid_batch_cap_stop_asc_desc_and_scan_budget() {
    use impromptu_store::{
        EventFilter, EventQuery, EventsPageQuery, MemoryBackend, StoreBackend, StoreEvent,
        StoreRead, StoreReadResult, StoreServerAuth, StoreSessionAuth, MAX_EVENT_PAGE_SCAN_EVENTS,
        METHOD_STORE_EVENTS_PAGE,
    };
    use std::sync::{Arc, Mutex};

    let w1_sess = StoreSessionAuth::for_principal(StoreServerAuth::unarmed(), "agent:w1").unwrap();
    let w1_pol = w1_sess.read_policy();

    // EC1: Mid-batch cap stop vs. full-batch exhaustion in both ASC and DESC (zero skipped events).
    let mem = Arc::new(MemoryBackend::new());
    let mut ops = Vec::new();
    let push_inv = |ops: &mut Vec<CommitOp>, idx: usize| {
        ops.push(CommitOp::EmitEvent {
            kind: "note.hidden".into(),
            actor: "agent:w2".into(),
            target: format!("node:gone-inv-{idx}"),
            payload: json!({"visibility": "private", "owner": "agent:w2"}),
        });
    };
    let push_vis = |ops: &mut Vec<CommitOp>, tag: &str| {
        ops.push(CommitOp::EmitEvent {
            kind: "note.vis".into(),
            actor: "agent:w1".into(),
            target: "agent:w1".into(),
            payload: json!({"tag": tag, "body": {"secret": false}}),
        });
    };
    for i in 0..66 {
        push_inv(&mut ops, i);
    }
    push_vis(&mut ops, "v1"); // seq 67
    push_vis(&mut ops, "v2"); // seq 68
    push_inv(&mut ops, 900); // seq 69
    push_vis(&mut ops, "v3"); // seq 70
    push_vis(&mut ops, "v4"); // seq 71
    for i in 0..66 {
        push_inv(&mut ops, 1000 + i);
    }
    let committed = mem.commit(&[], &ops).unwrap();
    let total_head = committed.head_seq;
    assert_eq!(total_head, 137);

    // ASC: limit=1 stops mid-batch on v1 (inside the 128-row refill batch) -> next_seq == v1.seq.
    let p1 = w1_pol
        .execute_events_page(
            mem.as_ref(),
            &EventsPageQuery { since_seq: 0, limit: Some(1), ..Default::default() },
        )
        .unwrap();
    assert_eq!(p1.events.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![67]);
    assert_eq!(p1.next_seq, Some(67));
    assert!(p1.has_more, "mid-batch cap stop must keep has_more=true");

    let p2 = w1_pol
        .execute_events_page(
            mem.as_ref(),
            &EventsPageQuery {
                since_seq: p1.next_seq.unwrap(),
                limit: Some(2),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(p2.events.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![68, 70]);
    assert_eq!(p2.next_seq, Some(70));
    assert!(p2.has_more);

    let p3 = w1_pol
        .execute_events_page(
            mem.as_ref(),
            &EventsPageQuery {
                since_seq: p2.next_seq.unwrap(),
                limit: Some(2),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(p3.events.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![71]);
    assert_eq!(p3.next_seq, Some(total_head));
    assert!(!p3.has_more);

    // DESC: limit=1 stops mid-batch on v4 -> next_seq == v4.seq - 1 (70), zero skipped events.
    let d1 = w1_pol
        .execute_events_page(
            mem.as_ref(),
            &EventsPageQuery {
                since_seq: 0,
                descending: true,
                limit: Some(1),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(d1.events.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![71]);
    assert_eq!(d1.next_seq, Some(70));
    assert!(d1.has_more);

    let d2 = w1_pol
        .execute_events_page(
            mem.as_ref(),
            &EventsPageQuery {
                since_seq: 0,
                max_seq: d1.next_seq,
                descending: true,
                limit: Some(2),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(d2.events.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![70, 68]);
    assert_eq!(d2.next_seq, Some(67));
    assert!(d2.has_more);

    let d3 = w1_pol
        .execute_events_page(
            mem.as_ref(),
            &EventsPageQuery {
                since_seq: 0,
                max_seq: d2.next_seq,
                descending: true,
                limit: Some(2),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(d3.events.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![67]);
    assert_eq!(d3.next_seq, Some(0));
    assert!(!d3.has_more);

    // EC2 + EC3 + EC4: Synthetic sparse backend with 2_000_000 pruned gap + >2x scan cap invisible
    // events, verifying exact budget clamping, EventsSince preservation, raw store/read error vs.
    // partial return, and SessionScopedBackend::read multi-chunk walk.
    type SparseReadRec = (&'static str, u64, Option<u64>, usize, usize);
    struct SparseBackend {
        first_seq: u64,
        inv_count: u64,
        visible_seqs: Vec<u64>,
        reads: Mutex<Vec<SparseReadRec>>,
    }
    impl SparseBackend {
        fn make_ev(&self, seq: u64) -> StoreEvent {
            if self.visible_seqs.contains(&seq) {
                StoreEvent {
                    seq,
                    kind: "note.vis".into(),
                    actor: "agent:w1".into(),
                    target: "agent:w1".into(),
                    payload: json!({"seq": seq, "body": {"ok": true}}),
                    created_at: 1000,
                    client_op_id: None,
                }
            } else {
                StoreEvent {
                    seq,
                    kind: "note.hidden".into(),
                    actor: "agent:w2".into(),
                    target: "agent:w2".into(),
                    payload: json!({"body": {"visibility": "private"}, "owner": "agent:w2"}),
                    created_at: 1000,
                    client_op_id: None,
                }
            }
        }
        fn last_seq(&self) -> u64 {
            let inv_end = self.first_seq + self.inv_count - 1;
            self.visible_seqs.iter().copied().max().unwrap_or(inv_end).max(inv_end)
        }
        fn slice(&self, since_seq: u64, max_seq: Option<u64>, lim: usize, desc: bool) -> Vec<StoreEvent> {
            let lo = since_seq.saturating_add(1).max(self.first_seq);
            let hi = max_seq.map_or(self.last_seq(), |m| m.min(self.last_seq()));
            if lo > hi {
                return Vec::new();
            }
            if desc {
                let count = usize::try_from(hi - lo + 1).unwrap_or(lim).min(lim);
                (0..count).map(|i| self.make_ev(hi - i as u64)).collect()
            } else {
                let count = usize::try_from(hi - lo + 1).unwrap_or(lim).min(lim);
                (0..count).map(|i| self.make_ev(lo + i as u64)).collect()
            }
        }
    }
    impl StoreBackend for SparseBackend {
        fn ensure_table(&self, _: &impromptu_store::TableSchema) -> Result<(), String> {
            Ok(())
        }
        fn commit(
            &self,
            _: &[impromptu_store::Precondition],
            _: &[CommitOp],
        ) -> Result<impromptu_store::CommitResult, impromptu_store::CommitError> {
            Ok(Default::default())
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            match req {
                StoreRead::EventsSince { since_seq, limit } => {
                    let lim = limit.unwrap_or(500).clamp(1, 5000);
                    let evs = self.slice(since_seq, None, lim, false);
                    self.reads.lock().unwrap().push(("since", since_seq, None, lim, evs.len()));
                    Ok(StoreReadResult::Events(evs))
                }
                StoreRead::EventsQuery { query } => {
                    query.validate()?;
                    if query.is_empty_range() {
                        return Ok(StoreReadResult::Events(Vec::new()));
                    }
                    let lim = query.clamped_limit();
                    let mut evs = self.slice(query.since_seq, query.max_seq, lim, query.descending);
                    evs.retain(|e| query.matches(e));
                    for e in &mut evs {
                        query.project(e);
                    }
                    self.reads.lock().unwrap().push((
                        "query",
                        query.since_seq,
                        query.max_seq,
                        lim,
                        evs.len(),
                    ));
                    Ok(StoreReadResult::Events(evs))
                }
                StoreRead::HeadSeq => Ok(StoreReadResult::HeadSeq(self.last_seq())),
                StoreRead::Node { .. } => Ok(StoreReadResult::Node(None)),
                other => Err(format!("unexpected read {other:?}")),
            }
        }
        fn subscribe(&self, _: &[impromptu_store::Handle]) -> impromptu_store::StoreSubscription {
            impromptu_store::PublishHub::default().subscribe(&[], false)
        }
        fn subscribe_all(&self) -> impromptu_store::StoreSubscription {
            impromptu_store::PublishHub::default().subscribe(&[], true)
        }
    }

    let first_seq = 2_000_000u64;
    let inv_count = (2 * MAX_EVENT_PAGE_SCAN_EVENTS + 350) as u64;
    let tail_vis = first_seq + inv_count;
    let sparse = Arc::new(SparseBackend {
        first_seq,
        inv_count,
        visible_seqs: vec![tail_vis],
        reads: Mutex::new(Vec::new()),
    });

    // Direct raw store/read over > MAX_EVENT_PAGE_SCAN_EVENTS invisible events errors naming store/events_page.
    let raw_err = w1_pol
        .execute_read(sparse.as_ref(), StoreRead::EventsSince { since_seq: 0, limit: Some(1) })
        .unwrap_err();
    assert!(
        raw_err.message.contains(METHOD_STORE_EVENTS_PAGE),
        "expected {METHOD_STORE_EVENTS_PAGE} in error, got: {}",
        raw_err.message
    );
    let scanned_first: usize = sparse.reads.lock().unwrap().iter().map(|r| r.4).sum();
    assert_eq!(scanned_first, MAX_EVENT_PAGE_SCAN_EVENTS);
    assert!(
        sparse.reads.lock().unwrap().iter().all(|r| r.0 == "since"),
        "plain EventsSince must stay on StoreRead::EventsSince"
    );

    // Raw store/read with >= 1 visible event collected before cap returns Ok(out).
    let partial_sparse = Arc::new(SparseBackend {
        first_seq,
        inv_count,
        visible_seqs: vec![first_seq, tail_vis],
        reads: Mutex::new(Vec::new()),
    });
    match w1_pol
        .execute_read(
            partial_sparse.as_ref(),
            StoreRead::EventsSince { since_seq: 0, limit: Some(2) },
        )
        .unwrap()
    {
        StoreReadResult::Events(v) => {
            assert_eq!(v.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![first_seq]);
        }
        other => panic!("unexpected {other:?}"),
    }

    // SessionScopedBackend::read walks past > 2x scan budget via query_events_page chunks.
    sparse.reads.lock().unwrap().clear();
    let scoped = w1_sess.scoped_store(Store::from_backend_unhooked(sparse.clone()));
    let got = scoped.events_since(0, Some(1)).unwrap();
    assert_eq!(got.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![tail_vis]);
    assert!(
        sparse.reads.lock().unwrap().iter().all(|r| r.0 == "since"),
        "SessionScopedBackend EventsSince must preserve EventsSince dispatch"
    );

    // omit_payload_body: true still filters private markers living inside payload.body.
    let omit_page = w1_pol
        .execute_events_page(
            sparse.as_ref(),
            &EventsPageQuery {
                since_seq: tail_vis - 5,
                omit_payload_body: true,
                limit: Some(5),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(omit_page.events.len(), 1);
    assert_eq!(omit_page.events[0].seq, tail_vis);
    assert!(omit_page.events[0].payload.get("body").is_none());

    // Filtered EventsQuery with any_of also fails with store/events_page on raw store/read cap.
    let raw_q_err = w1_pol
        .execute_read(
            sparse.as_ref(),
            StoreRead::EventsQuery {
                query: EventQuery {
                    since_seq: 0,
                    any_of: vec![EventFilter {
                        kinds: vec!["note.hidden".into(), "note.vis".into()],
                        ..Default::default()
                    }],
                    limit: Some(1),
                    ..Default::default()
                },
            },
        )
        .unwrap_err();
    assert!(raw_q_err.message.contains(METHOD_STORE_EVENTS_PAGE));
}

#[test]
fn read_authorizer_narrow_monotonicity_and_store_members_gates() {
    use impromptu_core::rpc::RpcErrorCode;
    use impromptu_store::{
        Caller, ColSpec, ColType, DeclarativePolicyEngine, MemoryBackend, Node, ReadAuthContext,
        ReadAuthorizer, ReadAuthorizerHandle, SessionReadPolicy, SqlVal, StoreBackend, StoreEvent,
        StoreRead, StoreReadFn, TableSpec, STORE_PRINCIPAL,
    };
    use std::collections::{BTreeMap, BTreeSet, HashMap};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    struct NarrowAuthz {
        events_seen: AtomicUsize,
    }
    impl ReadAuthorizer for NarrowAuthz {
        fn name(&self) -> &str {
            "narrow"
        }
        fn can_read_node(
            &self,
            _ctx: &ReadAuthContext,
            node: &Node,
            _read: Option<&StoreReadFn<'_>>,
        ) -> Result<bool, String> {
            Ok(!node.has_tag("narrow-hide"))
        }
        fn can_read_table(
            &self,
            _ctx: &ReadAuthContext,
            table: &str,
            _read: Option<&StoreReadFn<'_>>,
        ) -> Result<bool, String> {
            Ok(table != "narrow_tbl")
        }
        fn can_read_event(
            &self,
            _ctx: &ReadAuthContext,
            event: &StoreEvent,
            _read: &StoreReadFn<'_>,
        ) -> Result<bool, String> {
            Ok(event.payload.get("hide") != Some(&json!(true)))
        }
        fn on_event(&self, _event: &StoreEvent) -> bool {
            self.events_seen.fetch_add(1, Ordering::SeqCst);
            false
        }
    }

    struct PermissiveAuthz;
    impl ReadAuthorizer for PermissiveAuthz {
        fn name(&self) -> &str {
            "permissive"
        }
    }

    struct DenyStoreMembersAuthz;
    impl ReadAuthorizer for DenyStoreMembersAuthz {
        fn name(&self) -> &str {
            "deny_store_members"
        }
        fn can_read_table(
            &self,
            _ctx: &ReadAuthContext,
            table: &str,
            _read: Option<&StoreReadFn<'_>>,
        ) -> Result<bool, String> {
            Ok(!table.eq_ignore_ascii_case("store_members"))
        }
    }

    let pol = |bound: &str, _multi_user: bool, authz: Option<Arc<dyn ReadAuthorizer>>| {
        SessionReadPolicy::Principal {
            bound: bound.to_string(),
            is_human: bound.starts_with("human:"),
            restricted_tables: BTreeSet::new(),
            authorizer: authz.map(ReadAuthorizerHandle::new),
        }
    };
    let put_node = |store: &Store, id: &str, tags: &[&str]| {
        store
            .commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.into()),
                    tags: tags.iter().map(|t| (*t).to_string()).collect(),
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({}),
                }],
            )
            .unwrap();
    };
    let sm_spec = TableSpec {
        name: "store_members".into(),
        primary_key: "principal".into(),
        columns: vec![
            ColSpec::new("principal", ColType::Text),
            ColSpec::new("role", ColType::Text),
            ColSpec::new("status", ColType::Text),
        ],
        indexes: Vec::new(),
        versioned: true,
    };
    let mk_ev = |seq: u64, kind: &str, target: &str, payload: serde_json::Value| StoreEvent {
        seq,
        kind: kind.into(),
        actor: STORE_PRINCIPAL.into(),
        target: target.into(),
        payload,
        created_at: seq as i64,
        client_op_id: None,
    };
    let allowed_sibs = BTreeSet::from(["telemetry.db".to_string()]);
    let narrow_raw = Arc::new(NarrowAuthz { events_seen: AtomicUsize::new(0) });
    let narrow: Arc<dyn ReadAuthorizer> = Arc::clone(&narrow_raw) as _;
    let permissive: Arc<dyn ReadAuthorizer> = Arc::new(PermissiveAuthz);
    let deny_sm: Arc<dyn ReadAuthorizer> = Arc::new(DenyStoreMembersAuthz);
    let assert_forbidden = |res: Result<(), impromptu_core::rpc::RpcError>, msg: &str| {
        let err = res.expect_err(msg);
        assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "{msg}: {err:?}");
    };

    // 1. Empty store_members: static multi_user: true and store:meta-only.
    for (label, _set_meta, static_mu) in [("static-mu", false, true), ("meta-only", true, false)] {
        let be: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
        let store = Store::from_backend_unhooked(Arc::clone(&be));
        put_node(&store, "oo", &["note", "visibility:owner_only"]);
        put_node(&store, "hid", &["note", "narrow-hide"]);
        put_node(&store, "pub", &["note"]);
        put_node(&store, "human:alice", &["role:owner"]);
        put_node(&store, "human:bob", &["role:admin"]);
        put_node(&store, "human:revadmin", &["role:admin", "role:revoked"]);
        put_node(&store, "human:carol", &["role:member"]);
        put_node(&store, "human:dave", &["role:guest"]);
        put_node(&store, "human:untagged", &["human"]);
        put_node(&store, "human:owner", &["role:owner"]);
        let oo = store.node_get("oo").unwrap().unwrap();
        let hid = store.node_get("hid").unwrap().unwrap();

        for (who, want_sm_read, want_sib, want_ensure) in [
            ("human:alice", true, true, true),
            ("human:bob", true, true, true),
            ("human:revadmin", false, false, false),
            ("human:carol", true, false, false),
            ("human:dave", false, false, false),
            ("human:untagged", false, false, false),
            ("human:owner", false, false, false),
            ("human:OWNER", false, false, false),
            ("agent:alice--w1", true, false, false),
            ("agent:carol--w1", true, false, false),
            ("agent:untagged--w1", false, false, false),
            ("agent:team", true, true, false),
        ] {
            let np = pol(who, static_mu, Some(Arc::clone(&narrow)));
            let pp = pol(who, static_mu, Some(Arc::clone(&permissive)));
            let bp = pol(who, static_mu, None);
            assert!(!np.is_node_visible_for_backend(be.as_ref(), &oo).unwrap(), "{label}/{who} oo");
            assert!(!np.is_node_visible_for_backend(be.as_ref(), &hid).unwrap(), "{label}/{who} hid");
            assert!(!np.is_table_readable_for_backend(be.as_ref(), "narrow_tbl").unwrap());
            assert_eq!(
                np.authorize_open_sibling_for_backend(be.as_ref(), &allowed_sibs, "telemetry.db", None).is_ok(),
                want_sib,
                "{label}/{who} telemetry.db"
            );
            assert_eq!(
                np.authorize_file_write_noclobber_for_backend(be.as_ref(), "artifacts/a.txt", None).is_ok(),
                want_sm_read,
                "{label}/{who} file write"
            );
            for (tag, p) in [("none", &bp), ("narrow", &np), ("permissive", &pp)] {
                for tbl in ["store_members", " STORE_MEMBERS "] {
                    assert_eq!(
                        p.is_table_readable_for_backend(be.as_ref(), tbl).unwrap(),
                        want_sm_read,
                        "{label}/{tag}/{who} read {tbl:?}"
                    );
                    let ens = p.authorize_ensure_table_for_backend(be.as_ref(), tbl);
                    if want_ensure {
                        assert!(ens.is_ok(), "{label}/{tag}/{who} ensure {tbl:?}: {ens:?}");
                    } else {
                        assert_forbidden(ens, &format!("{label}/{tag}/{who} ensure {tbl:?}"));
                    }
                }
                for other in ["elevations", "notes"] {
                    assert!(
                        p.authorize_ensure_table_for_backend(be.as_ref(), other).is_ok(),
                        "{label}/{tag}/{who} ensure {other}"
                    );
                }
            }
        }
        // Backend-less (ctx: None) checks.
        let uncached_decl = Arc::new(DeclarativePolicyEngine::new()).read_authorizer();
        for tbl in ["store_members", " STORE_MEMBERS "] {
            assert!(
                !pol("human:alice", static_mu, Some(Arc::clone(&permissive))).is_table_readable(tbl),
                "{label} permissive static {tbl:?}"
            );
            assert!(
                !pol("human:alice", static_mu, Some(Arc::clone(&narrow))).is_table_readable(tbl),
                "{label} narrow static {tbl:?}"
            );
            assert!(!pol("human:alice", static_mu, Some(Arc::clone(&uncached_decl))).is_table_readable(tbl));
        }
        assert!(
            !pol("human:alice", static_mu, Some(Arc::clone(&narrow))).is_node_visible(&oo),
            "{label} narrow ctx:None oo"
        );
        assert!(!pol("human:alice", static_mu, Some(uncached_decl)).is_node_visible(&oo));
    }

    // 2. Populated store_members (no store:meta), both static multi_user: false and true.
    let sm_be: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    sm_be.ensure_table_spec(&sm_spec).unwrap();
    let sm_store = Store::from_backend_unhooked(Arc::clone(&sm_be));
    let mut ops = Vec::new();
    for (p, role, status) in [
        ("human:alice", "owner", "active"),
        ("human:revowner", "owner", "active"),
        ("human:bob", "admin", "active"),
        ("human:carol", "member", "active"),
        ("human:dave", "guest", "active"),
        ("human:eve", "member", "suspended"),
        ("human:frank", "owner", "revoked"),
        ("human:OWNER", "owner", "active"),
    ] {
        ops.push(CommitOp::TablePut {
            table: "store_members".into(),
            pk: SqlVal::Text(p.into()),
            values: BTreeMap::from([
                ("principal".into(), SqlVal::Text(p.into())),
                ("role".into(), SqlVal::Text(role.into())),
                ("status".into(), SqlVal::Text(status.into())),
            ]),
            actor: STORE_PRINCIPAL.into(),
            silent: false,
        });
    }
    sm_store.commit_as(&Caller::store(), &[], &ops).unwrap();
    put_node(&sm_store, "human:revowner", &["disabled"]);
    put_node(&sm_store, "oo", &["note", "visibility:owner_only"]);
    put_node(&sm_store, "hid", &["note", "narrow-hide"]);
    let sm_oo = sm_store.node_get("oo").unwrap().unwrap();
    let sm_hid = sm_store.node_get("hid").unwrap().unwrap();

    for static_mu in [false, true] {
        for (who, want_oo_dyn, want_sm_read, want_ensure) in [
            ("human:alice", true, true, true),
            ("human:revowner", false, false, false),
            ("human:bob", false, true, true),
            ("human:carol", false, true, false),
            ("human:dave", false, false, false),
            ("human:eve", false, false, false),
            ("human:frank", false, false, false),
            ("human:mallory", false, false, false),
            ("human:owner", false, false, false),
            ("human:OWNER", false, false, false),
            ("agent:alice--w1", false, true, false),
            ("agent:carol--w1", false, true, false),
            ("agent:dave--w1", false, false, false),
            ("agent:eve--w1", false, false, false),
            ("agent:mallory--w1", false, false, false),
            ("agent:team", false, true, false),
        ] {
            let want_oo = want_oo_dyn;
            let bp = pol(who, static_mu, None);
            let np = pol(who, static_mu, Some(Arc::clone(&narrow)));
            let pp = pol(who, static_mu, Some(Arc::clone(&permissive)));
            assert_eq!(bp.is_node_visible_for_backend(sm_be.as_ref(), &sm_oo).unwrap(), want_oo);
            assert_eq!(
                np.is_node_visible_for_backend(sm_be.as_ref(), &sm_oo).unwrap(),
                want_oo,
                "sm/mu={static_mu}/{who} narrow oo"
            );
            assert_eq!(
                np.execute_read(sm_be.as_ref(), StoreRead::Node { id: "oo".into() }).is_ok(),
                want_oo,
                "sm/mu={static_mu}/{who} narrow execute_read oo"
            );
            for (tag, p) in [("none", &bp), ("permissive", &pp)] {
                for tbl in ["store_members", " STORE_MEMBERS "] {
                    assert_eq!(
                        p.is_table_readable_for_backend(sm_be.as_ref(), tbl).unwrap(),
                        want_sm_read,
                        "sm/mu={static_mu}/{tag}/{who} read {tbl:?}"
                    );
                    let ens = p.authorize_ensure_table_for_backend(sm_be.as_ref(), tbl);
                    if want_ensure {
                        assert!(ens.is_ok(), "sm/mu={static_mu}/{tag}/{who} ensure {tbl:?}: {ens:?}");
                    } else {
                        assert_forbidden(ens, &format!("sm/mu={static_mu}/{tag}/{who} ensure {tbl:?}"));
                    }
                }
            }
        }
    }
    // Narrow authorizer still hides its own rejected nodes, tables, and events for Owner.
    let alice_narrow = pol("human:alice", false, Some(Arc::clone(&narrow)));
    assert!(!alice_narrow.is_node_visible_for_backend(sm_be.as_ref(), &sm_hid).unwrap());
    assert!(!alice_narrow.is_table_readable_for_backend(sm_be.as_ref(), "narrow_tbl").unwrap());
    assert!(!alice_narrow
        .is_event_visible(
            sm_be.as_ref(),
            &mk_ev(1, "note.tick", "role:lead", json!({ "hide": true })),
            &mut HashMap::new(),
        )
        .unwrap());
    assert!(alice_narrow
        .is_event_visible(
            sm_be.as_ref(),
            &mk_ev(2, "note.tick", "role:lead", json!({ "hide": false })),
            &mut HashMap::new(),
        )
        .unwrap());
    // AllowAll and DenyAll on populated store_members.
    for tbl in ["store_members", " STORE_MEMBERS ", "elevations", "notes"] {
        assert!(SessionReadPolicy::AllowAll.authorize_ensure_table_for_backend(sm_be.as_ref(), tbl).is_ok());
        assert_forbidden(
            SessionReadPolicy::DenyAll.authorize_ensure_table_for_backend(sm_be.as_ref(), tbl),
            &format!("DenyAll ensure {tbl:?}"),
        );
    }

    // 3. observe_event with inactive narrow authorizer always invokes on_event and invalidates
    //    human owner-auth events while preserving agent:* suppression.
    let bob_narrow = pol("human:bob", false, Some(Arc::clone(&narrow)));
    let w1_narrow = pol("agent:w1", false, Some(Arc::clone(&narrow)));
    let before = narrow_raw.events_seen.load(Ordering::SeqCst);
    assert!(bob_narrow.observe_event(&mk_ev(10, "node.put", "node:store:meta", json!({"id": "store:meta"}))));
    assert!(bob_narrow.observe_event(&mk_ev(11, "table.put", "store_members:human:bob", json!({"table": "store_members"}))));
    assert!(bob_narrow.observe_event(&mk_ev(12, "node.tags_added", "node:human:bob", json!({"id": "human:bob"}))));
    assert!(!bob_narrow.observe_event(&mk_ev(13, "message", "human:bob", json!({"body": "hi"}))));
    assert!(!bob_narrow.observe_event(&mk_ev(14, "node.put", "node:agent:w1", json!({"id": "agent:w1"}))));
    assert!(!w1_narrow.observe_event(&mk_ev(15, "node.put", "node:agent:w1", json!({"id": "agent:w1"}))));
    assert!(!w1_narrow.observe_event(&mk_ev(16, "table.put", "store_members:human:bob", json!({"table": "store_members"}))));
    assert_eq!(narrow_raw.events_seen.load(Ordering::SeqCst) - before, 7);

    // 4. SingleUser parity (including calling authz.can_read_table on store_members).
    let su_be: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let su_store = Store::from_backend_unhooked(Arc::clone(&su_be));
    put_node(&su_store, "oo", &["note", "visibility:owner_only"]);
    let su_oo = su_store.node_get("oo").unwrap().unwrap();
    impromptu_store::seed_store_owner(su_be.as_ref(), "human:owner").unwrap();
    impromptu_store::seed_store_owner(su_be.as_ref(), "human:alice").unwrap();
    for who in ["human:owner", "human:alice", "agent:team"] {
        let is_owner = who.starts_with("human:");
        let np = pol(who, false, Some(Arc::clone(&narrow)));
        assert_eq!(
            np.is_node_visible_for_backend(su_be.as_ref(), &su_oo).unwrap(),
            is_owner,
            "su/{who} oo"
        );
        for tbl in ["store_members", " STORE_MEMBERS "] {
            assert!(np.is_table_readable_for_backend(su_be.as_ref(), tbl).unwrap(), "su/{who} read");
            assert_eq!(np.authorize_ensure_table_for_backend(su_be.as_ref(), tbl).is_ok(), is_owner, "su/{who} ensure");
            let dp = pol(who, false, Some(Arc::clone(&deny_sm)));
            assert!(!dp.is_table_readable_for_backend(su_be.as_ref(), tbl).unwrap(), "su/deny/{who} read");
            assert_forbidden(
                dp.authorize_ensure_table_for_backend(su_be.as_ref(), tbl),
                &format!("su/deny/{who} ensure"),
            );
        }
    }
}

#[test]
fn compose_read_authorizers_conjunction_and_enforces_rbac() {
    use impromptu_store::pipeline::compose_read_authorizers;
    use impromptu_store::{
        Node, ReadAuthContext, ReadAuthorizer, StoreEvent, StoreRead, StoreReadFn, StoreReadResult,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[derive(Clone, Copy, Debug)]
    enum Outcome {
        Allow,
        Deny,
        Err(&'static str),
    }
    impl Outcome {
        fn to_res(self) -> Result<bool, String> {
            match self {
                Self::Allow => Ok(true),
                Self::Deny => Ok(false),
                Self::Err(m) => Err(m.to_string()),
            }
        }
    }

    struct StubAuthz {
        name: &'static str,
        outcome: Outcome,
        on_ev: bool,
        ev_calls: AtomicUsize,
        inv_calls: AtomicUsize,
        rbac_calls: AtomicUsize,
    }
    impl StubAuthz {
        fn new(name: &'static str, outcome: Outcome, on_ev: bool) -> Arc<Self> {
            Arc::new(Self {
                name,
                outcome,
                on_ev,
                ev_calls: AtomicUsize::new(0),
                inv_calls: AtomicUsize::new(0),
                rbac_calls: AtomicUsize::new(0),
            })
        }
    }
    impl ReadAuthorizer for StubAuthz {
        fn name(&self) -> &str {
            self.name
        }
        fn enforces_rbac(&self, _read: Option<&StoreReadFn<'_>>) -> Result<bool, String> {
            self.rbac_calls.fetch_add(1, Ordering::SeqCst);
            self.outcome.to_res()
        }
        fn can_read_node(
            &self,
            _ctx: &ReadAuthContext,
            _node: &Node,
            _read: Option<&StoreReadFn<'_>>,
        ) -> Result<bool, String> {
            self.outcome.to_res()
        }
        fn can_read_table(
            &self,
            _ctx: &ReadAuthContext,
            _table: &str,
            _read: Option<&StoreReadFn<'_>>,
        ) -> Result<bool, String> {
            self.outcome.to_res()
        }
        fn allows_owner_only(
            &self,
            _ctx: &ReadAuthContext,
            _read: Option<&StoreReadFn<'_>>,
        ) -> Result<bool, String> {
            self.outcome.to_res()
        }
        fn can_read_event(
            &self,
            _ctx: &ReadAuthContext,
            _event: &StoreEvent,
            _read: &StoreReadFn<'_>,
        ) -> Result<bool, String> {
            self.outcome.to_res()
        }
        fn can_read_target(
            &self,
            _ctx: &ReadAuthContext,
            _req: &StoreRead,
            _read: &StoreReadFn<'_>,
        ) -> Result<bool, String> {
            self.outcome.to_res()
        }
        fn on_event(&self, _event: &StoreEvent) -> bool {
            self.ev_calls.fetch_add(1, Ordering::SeqCst);
            self.on_ev
        }
        fn invalidate_all(&self) {
            self.inv_calls.fetch_add(1, Ordering::SeqCst);
        }
    }

    let solo = StubAuthz::new("solo", Outcome::Allow, false);
    let passed = compose_read_authorizers(None, Arc::clone(&solo) as Arc<dyn ReadAuthorizer>);
    assert_eq!(passed.name(), "solo");

    let ctx = ReadAuthContext {
        principal: "human:alice".into(),
        is_human: true,
    };
    let node = Node {
        id: "n1".into(),
        tags: vec!["note".into()],
        owner: "human:alice".into(),
        body: json!({}),
        version: 1,
        updated_at: 0,
        deleted: false,
    };
    let ev = StoreEvent {
        seq: 1,
        kind: "note.tick".into(),
        actor: "human:alice".into(),
        target: "node:n1".into(),
        payload: json!({}),
        created_at: 1,
        client_op_id: None,
    };
    let req = StoreRead::Node { id: "n1".into() };
    let read_fn = |_: StoreRead| Ok(StoreReadResult::Node(None));

    for a in [Outcome::Deny, Outcome::Allow, Outcome::Err("e1")] {
        for b in [Outcome::Deny, Outcome::Allow, Outcome::Err("e2")] {
            let first = StubAuthz::new("first", a, false);
            let second = StubAuthz::new("second", b, false);
            let comp = compose_read_authorizers(
                Some(Arc::clone(&first) as Arc<dyn ReadAuthorizer>),
                Arc::clone(&second) as Arc<dyn ReadAuthorizer>,
            );
            assert_eq!(comp.name(), "first+second");

            let want_rbac = match (a, b) {
                (Outcome::Err(m), _) => Err(m.to_string()),
                (_, Outcome::Err(m)) => Err(m.to_string()),
                (Outcome::Allow, _) | (_, Outcome::Allow) => Ok(true),
                (Outcome::Deny, Outcome::Deny) => Ok(false),
            };
            assert_eq!(comp.enforces_rbac(None), want_rbac, "enforces_rbac({a:?}, {b:?})");
            assert_eq!(first.rbac_calls.load(Ordering::SeqCst), 1);
            assert_eq!(
                second.rbac_calls.load(Ordering::SeqCst),
                usize::from(!matches!(a, Outcome::Err(_)))
            );

            let want_and = match (a, b) {
                (Outcome::Err(m), _) => Err(m.to_string()),
                (Outcome::Deny, _) => Ok(false),
                (Outcome::Allow, other) => other.to_res(),
            };
            assert_eq!(comp.can_read_node(&ctx, &node, Some(&read_fn)), want_and, "node({a:?}, {b:?})");
            assert_eq!(comp.can_read_table(&ctx, "notes", Some(&read_fn)), want_and, "table({a:?}, {b:?})");
            assert_eq!(comp.allows_owner_only(&ctx, Some(&read_fn)), want_and, "oo({a:?}, {b:?})");
            assert_eq!(comp.can_read_event(&ctx, &ev, &read_fn), want_and, "event({a:?}, {b:?})");
            assert_eq!(comp.can_read_target(&ctx, &req, &read_fn), want_and, "target({a:?}, {b:?})");
        }
    }

    // on_event and invalidate_all always invoke both sides.
    for (ea, eb) in [(false, false), (true, false), (false, true), (true, true)] {
        let first = StubAuthz::new("a", Outcome::Allow, ea);
        let second = StubAuthz::new("b", Outcome::Allow, eb);
        let comp = compose_read_authorizers(
            Some(Arc::clone(&first) as _),
            Arc::clone(&second) as _,
        );
        assert_eq!(comp.on_event(&ev), ea || eb);
        assert_eq!(first.ev_calls.load(Ordering::SeqCst), 1);
        assert_eq!(second.ev_calls.load(Ordering::SeqCst), 1);
        comp.invalidate_all();
        assert_eq!(first.inv_calls.load(Ordering::SeqCst), 1);
        assert_eq!(second.inv_calls.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn read_authorizer_enforces_rbac_active_intersection_and_laziness() {
    use impromptu_core::rpc::RpcErrorCode;
    use impromptu_store::{
        in_memory_store, Caller, ColSpec, ColType, MemoryBackend, ReadAuthorizer,
        ReadAuthorizerHandle, SessionReadPolicy, SqlVal, StoreBackend, StoreEvent, StoreReadFn,
        TableSpec, POLICY_RBAC, STORE_PRINCIPAL,
    };
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;

    struct ConfigurableAuthz {
        active: AtomicBool,
        fail_rbac: AtomicBool,
        on_ev_ret: AtomicBool,
        rbac_calls: AtomicUsize,
        ev_calls: AtomicUsize,
    }
    impl ReadAuthorizer for ConfigurableAuthz {
        fn name(&self) -> &str {
            "configurable"
        }
        fn enforces_rbac(&self, _read: Option<&StoreReadFn<'_>>) -> Result<bool, String> {
            self.rbac_calls.fetch_add(1, Ordering::SeqCst);
            if self.fail_rbac.load(Ordering::SeqCst) {
                return Err("rbac status unavailable".into());
            }
            Ok(self.active.load(Ordering::SeqCst))
        }
        fn on_event(&self, _event: &StoreEvent) -> bool {
            self.ev_calls.fetch_add(1, Ordering::SeqCst);
            self.on_ev_ret.load(Ordering::SeqCst)
        }
    }

    let pol = |bound: &str, _multi_user: bool, authz: Arc<dyn ReadAuthorizer>| {
        SessionReadPolicy::Principal {
            bound: bound.to_string(),
            is_human: bound.starts_with("human:"),
            restricted_tables: BTreeSet::new(),
            authorizer: Some(ReadAuthorizerHandle::new(authz)),
        }
    };
    let mk_ev = |seq: u64, kind: &str, target: &str, payload: serde_json::Value| StoreEvent {
        seq,
        kind: kind.into(),
        actor: STORE_PRINCIPAL.into(),
        target: target.into(),
        payload,
        created_at: seq as i64,
        client_op_id: None,
    };

    // 1. DeclarativePolicyReadAuthorizer::enforces_rbac across uncached/unseeded/disabled/enabled.
    for (doc, want) in [
        (None, false),
        (Some(json!({ "enabled": false })), false),
        (Some(json!({ "enabled": true })), true),
    ] {
        let store = in_memory_store();
        if let Some(body) = doc {
            store
                .commit_as(
                    &Caller::store(),
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(POLICY_RBAC.into()),
                        tags: vec!["policy".into()],
                        owner: STORE_PRINCIPAL.into(),
                        body,
                    }],
                )
                .unwrap();
        }
        let authz = store.declarative_policy_read_authorizer().unwrap();
        authz.invalidate_all();
        assert!(authz.enforces_rbac(None).is_err());
        let rf = |r| store.backend().read(r);
        assert_eq!(authz.enforces_rbac(Some(&rf)), Ok(want));
        assert_eq!(authz.enforces_rbac(None), Ok(want));
        authz.invalidate_all();
        assert!(authz.enforces_rbac(None).is_err());
    }

    // Seeded DeclarativePolicyReadAuthorizer on empty store_members grants Owner cleanly.
    for (_set_meta, static_mu) in [(true, false), (false, true)] {
        let store = in_memory_store();
        store
            .commit_as(
                &Caller::store(),
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some(POLICY_RBAC.into()),
                        tags: vec!["policy".into()],
                        owner: STORE_PRINCIPAL.into(),
                        body: json!({ "enabled": true, "enforce_scope_acls": false }),
                    },
                    CommitOp::PutNode {
                        id: Some("human:alice".into()),
                        tags: vec!["role:owner".into()],
                        owner: STORE_PRINCIPAL.into(),
                        body: json!({}),
                    },
                    CommitOp::PutNode {
                        id: Some("human:carol".into()),
                        tags: vec!["role:member".into()],
                        owner: STORE_PRINCIPAL.into(),
                        body: json!({}),
                    },
                    CommitOp::PutNode {
                        id: Some("oo".into()),
                        tags: vec!["note".into(), "visibility:owner_only".into()],
                        owner: STORE_PRINCIPAL.into(),
                        body: json!({}),
                    },
                ],
            )
            .unwrap();
        let oo = store.node_get("oo").unwrap().unwrap();
        let authz = store.declarative_policy_read_authorizer().unwrap();
        let be = store.backend().as_ref();
        assert!(pol("human:alice", static_mu, Arc::clone(&authz))
            .is_node_visible_for_backend(be, &oo)
            .unwrap());
        assert!(!pol("human:carol", static_mu, Arc::clone(&authz))
            .is_node_visible_for_backend(be, &oo)
            .unwrap());
        assert!(!pol("human:owner", static_mu, authz)
            .is_node_visible_for_backend(be, &oo)
            .unwrap());
    }

    // 2. Populated store_members still restricts owner_only and store_members even when
    //    an authorizer reports enforces_rbac == Ok(true) and returns Ok(true) everywhere.
    let be: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    be.ensure_table_spec(&TableSpec {
        name: "store_members".into(),
        primary_key: "principal".into(),
        columns: vec![
            ColSpec::new("principal", ColType::Text),
            ColSpec::new("role", ColType::Text),
            ColSpec::new("status", ColType::Text),
        ],
        indexes: Vec::new(),
        versioned: true,
    })
    .unwrap();
    let store = Store::from_backend_unhooked(Arc::clone(&be));
    let mut ops: Vec<CommitOp> = [
        ("human:alice", "owner", "active"),
        ("human:revowner", "owner", "active"),
        ("human:bob", "admin", "active"),
        ("human:carol", "member", "active"),
        ("human:dave", "guest", "active"),
        ("human:eve", "member", "suspended"),
        ("human:frank", "owner", "revoked"),
        ("human:OWNER", "owner", "active"),
    ]
    .into_iter()
    .map(|(p, role, status)| CommitOp::TablePut {
        table: "store_members".into(),
        pk: SqlVal::Text(p.into()),
        values: BTreeMap::from([
            ("principal".into(), SqlVal::Text(p.into())),
            ("role".into(), SqlVal::Text(role.into())),
            ("status".into(), SqlVal::Text(status.into())),
        ]),
        actor: STORE_PRINCIPAL.into(),
        silent: false,
    })
    .collect();
    let blob_sha = "9".repeat(64);
    let plain_sha = "8".repeat(64);
    ops.extend([
        CommitOp::PutNode {
            id: Some("human:revowner".into()),
            tags: vec!["status:suspended".into()],
            owner: STORE_PRINCIPAL.into(),
            body: json!({}),
        },
        CommitOp::PutNode {
            id: Some("oo".into()),
            tags: vec!["note".into(), "visibility:owner_only".into()],
            owner: STORE_PRINCIPAL.into(),
            body: json!({}),
        },
        CommitOp::PutNode {
            id: Some("pub".into()),
            tags: vec!["note".into()],
            owner: STORE_PRINCIPAL.into(),
            body: json!({}),
        },
        CommitOp::PutNode {
            id: Some(format!("blob:{blob_sha}")),
            tags: vec!["blob_ref".into()],
            owner: STORE_PRINCIPAL.into(),
            body: json!({}),
        },
        CommitOp::PutNode {
            id: Some(format!("blob:{plain_sha}")),
            tags: vec!["note".into()],
            owner: STORE_PRINCIPAL.into(),
            body: json!({}),
        },
    ]);
    store.commit_as(&Caller::store(), &[], &ops).unwrap();
    let oo = store.node_get("oo").unwrap().unwrap();
    let pub_node = store.node_get("pub").unwrap().unwrap();

    let cfg = Arc::new(ConfigurableAuthz {
        active: AtomicBool::new(true),
        fail_rbac: AtomicBool::new(false),
        on_ev_ret: AtomicBool::new(false),
        rbac_calls: AtomicUsize::new(0),
        ev_calls: AtomicUsize::new(0),
    });
    let active: Arc<dyn ReadAuthorizer> = Arc::clone(&cfg) as _;
    for static_mu in [false, true] {
        for (who, want_oo, want_sm, want_ensure) in [
            ("human:alice", true, true, true),
            ("human:revowner", false, false, false),
            ("human:bob", false, true, true),
            ("human:carol", false, true, false),
            ("human:dave", false, false, false),
            ("human:eve", false, false, false),
            ("human:frank", false, false, false),
            ("human:mallory", false, false, false),
            ("human:owner", false, false, false),
            ("human:OWNER", false, false, false),
            ("agent:alice--w1", false, true, false),
            ("agent:team", false, true, false),
        ] {
            let p = pol(who, static_mu, Arc::clone(&active));
            assert_eq!(p.is_node_visible_for_backend(be.as_ref(), &oo).unwrap(), want_oo, "mu={static_mu}/{who} oo");
            assert_eq!(p.is_table_readable_for_backend(be.as_ref(), "store_members").unwrap(), want_sm, "mu={static_mu}/{who} sm");
            assert_eq!(p.authorize_ensure_table_for_backend(be.as_ref(), " STORE_MEMBERS ").is_ok(), want_ensure, "mu={static_mu}/{who} ensure");
        }
    }
    assert!(pol("human:alice", true, Arc::clone(&active)).is_table_readable("store_members"));
    assert!(!pol("human:owner", true, Arc::clone(&active)).is_table_readable("store_members"));
    assert!(pol("human:alice", true, Arc::clone(&active)).is_node_visible(&oo));

    // 3. enforces_rbac is evaluated lazily only when needed.
    cfg.rbac_calls.store(0, Ordering::SeqCst);
    assert!(pol("human:carol", true, Arc::clone(&active))
        .is_node_visible_for_backend(be.as_ref(), &pub_node)
        .unwrap());
    assert!(pol("human:carol", false, Arc::clone(&active))
        .authorize_file_read_for_backend(be.as_ref(), &format!("blobs/{blob_sha}"), None)
        .is_ok());
    assert_eq!(
        pol("human:dave", false, Arc::clone(&active))
            .authorize_file_read_for_backend(be.as_ref(), &format!("blobs/{plain_sha}"), None)
            .unwrap_err()
            .code,
        RpcErrorCode::Forbidden.code()
    );
    let su_be = MemoryBackend::new();
    impromptu_store::seed_store_owner(&su_be, "human:alice").unwrap();
    assert!(pol("human:alice", false, Arc::clone(&active))
        .authorize_file_read_for_backend(&su_be, &format!("blobs/{blob_sha}"), None)
        .is_ok());
    assert_eq!(cfg.rbac_calls.load(Ordering::SeqCst), 0, "enforces_rbac must stay lazy");
    assert!(pol("human:dave", false, Arc::clone(&active))
        .authorize_file_read_for_backend(be.as_ref(), &format!("blobs/{blob_sha}"), None)
        .is_ok());
    assert_eq!(cfg.rbac_calls.load(Ordering::SeqCst), 1);

    // 4. observe_event preserves active-RBAC human:* suppression and fails closed on Err.
    let alice_hb = mk_ev(1, "node.put", "node:human:alice", json!({"id": "human:alice"}));
    let agent_hb = mk_ev(2, "node.put", "node:agent:w1", json!({"id": "agent:w1"}));
    cfg.ev_calls.store(0, Ordering::SeqCst);
    assert!(!pol("human:alice", false, Arc::clone(&active)).observe_event(&alice_hb));
    cfg.on_ev_ret.store(true, Ordering::SeqCst);
    assert!(pol("human:alice", false, Arc::clone(&active)).observe_event(&alice_hb));
    cfg.on_ev_ret.store(false, Ordering::SeqCst);
    cfg.fail_rbac.store(true, Ordering::SeqCst);
    assert!(pol("human:alice", false, Arc::clone(&active)).observe_event(&alice_hb));
    assert!(!pol("agent:w1", false, Arc::clone(&active)).observe_event(&agent_hb));
    assert_eq!(cfg.ev_calls.load(Ordering::SeqCst), 4);

    // 5. enforces_rbac Err fails closed across owner_only, store_members, and Restricted blob_ref.
    assert!(!pol("human:alice", true, Arc::clone(&active)).is_node_visible(&oo));
    assert!(!pol("human:alice", true, Arc::clone(&active)).is_table_readable("store_members"));
    assert_eq!(
        pol("human:alice", true, Arc::clone(&active))
            .is_node_visible_for_backend(be.as_ref(), &oo)
            .unwrap_err()
            .code,
        RpcErrorCode::InternalError.code()
    );
    assert_eq!(
        pol("human:dave", false, Arc::clone(&active))
            .authorize_file_read_for_backend(be.as_ref(), &format!("blobs/{blob_sha}"), None)
            .unwrap_err()
            .code,
        RpcErrorCode::InternalError.code()
    );
}

#[test]
fn session_read_policy_matches_raw_role_guest_ci_without_promoting_roles() {
    use impromptu_core::rpc::RpcErrorCode;
    use impromptu_store::{
        Caller, CommitError, CommitResult, Handle, MemoryBackend, Node, Precondition,
        ReadAuthContext, ReadAuthorizer, ReadAuthorizerHandle, SessionReadPolicy, StoreBackend,
        StoreEvent, StoreRead, StoreReadFn, StoreReadResult, StoreSubscription, TableSchema,
        TableSpec, STORE_PRINCIPAL,
    };
    use std::collections::{BTreeMap, BTreeSet, HashMap};
    use std::sync::Arc;

    struct RawTagBackend {
        inner: Arc<MemoryBackend>,
        raw_nodes: BTreeMap<String, Node>,
    }
    impl StoreBackend for RawTagBackend {
        fn ensure_table(&self, s: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(s)
        }
        fn ensure_table_spec(&self, s: &TableSpec) -> Result<(), String> {
            self.inner.ensure_table_spec(s)
        }
        fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
            self.inner.commit(pre, ops)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            if let StoreRead::Node { ref id } = req {
                if let Some(n) = self.raw_nodes.get(id) {
                    return Ok(StoreReadResult::Node(Some(n.clone())));
                }
            }
            self.inner.read(req)
        }
        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            self.inner.try_read_table_spec(spec, req)
        }
        fn subscribe(&self, h: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(h)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
        fn after_cursor(&self) -> Result<u64, String> {
            self.inner.after_cursor()
        }
        fn advance_after_cursor(&self, seq: u64) -> Result<u64, String> {
            self.inner.advance_after_cursor(seq)
        }
    }

    struct ActiveRbacAuthz;
    impl ReadAuthorizer for ActiveRbacAuthz {
        fn name(&self) -> &str {
            "active-rbac"
        }
        fn enforces_rbac(&self, _read: Option<&StoreReadFn<'_>>) -> Result<bool, String> {
            Ok(true)
        }
        fn allows_owner_only(
            &self,
            _ctx: &ReadAuthContext,
            _read: Option<&StoreReadFn<'_>>,
        ) -> Result<bool, String> {
            Ok(false)
        }
    }

    let mk_node = |id: &str, tags: &[&str]| Node {
        id: id.to_string(),
        tags: tags.iter().map(|t| (*t).to_string()).collect(),
        owner: STORE_PRINCIPAL.to_string(),
        body: json!({}),
        version: 1,
        updated_at: 0,
        deleted: false,
    };
    let raw_nodes: BTreeMap<String, Node> = [
        ("human:rawguest", &[" ROLE:GUEST "][..]),
        ("human:both", &["role:member", " ROLE:GUEST "][..]),
        ("human:rawadminguest", &[" ROLE:ADMIN ", " ROLE:GUEST "][..]),
        ("human:rawadmin", &[" ROLE:ADMIN "][..]),
        ("human:rawmember", &[" ROLE:MEMBER "][..]),
        ("human:exactadmin", &["role:admin"][..]),
        ("human:exactmember", &["role:member"][..]),
        ("human:exactguest", &["role:guest"][..]),
        ("human:untagged", &["human"][..]),
    ]
    .into_iter()
    .map(|(id, tags)| (id.to_string(), mk_node(id, tags)))
    .collect();

    let pol = |bound: &str, _multi_user: bool, authz: Option<Arc<dyn ReadAuthorizer>>| {
        SessionReadPolicy::Principal {
            bound: bound.to_string(),
            is_human: bound.starts_with("human:"),
            restricted_tables: BTreeSet::new(),
            authorizer: authz.map(ReadAuthorizerHandle::new),
        }
    };
    let allowed_sibs = BTreeSet::from(["telemetry.db".to_string()]);

    // 1. MultiUser without store_members (exercises human_access_from_node for humans and
    //    owned-agent controllers): raw " ROLE:GUEST " (alone, with "role:member", or with
    //    " ROLE:ADMIN ") yields Restricted; raw " ROLE:ADMIN " / " ROLE:MEMBER " are not
    //    promoted; exact "role:admin" / "role:member" remain unchanged.
    for (label, _set_meta, static_mu) in [("static-mu", false, true), ("meta-only", true, false)] {
        let inner = Arc::new(MemoryBackend::new());
        let be = RawTagBackend { inner, raw_nodes: raw_nodes.clone() };

        for (who, want_member, want_admin) in [
            ("human:rawguest", false, false),
            ("agent:rawguest--w1", false, false),
            ("human:both", false, false),
            ("agent:both--w1", false, false),
            ("human:rawadminguest", false, false),
            ("agent:rawadminguest--w1", false, false),
            ("human:exactguest", false, false),
            ("agent:exactguest--w1", false, false),
            ("human:rawadmin", false, false),
            ("agent:rawadmin--w1", false, false),
            ("human:rawmember", false, false),
            ("agent:rawmember--w1", false, false),
            ("human:exactadmin", true, true),
            ("agent:exactadmin--w1", true, false),
            ("human:exactmember", true, false),
            ("agent:exactmember--w1", true, false),
        ] {
            let p = pol(who, static_mu, None);
            assert_eq!(
                p.is_table_readable_for_backend(&be, "store_members").unwrap(),
                want_member,
                "{label}/{who} store_members read"
            );
            assert_eq!(
                p.authorize_file_write_noclobber_for_backend(&be, "artifacts/a.txt", None).is_ok(),
                want_member,
                "{label}/{who} file write"
            );
            assert_eq!(
                p.authorize_open_sibling_for_backend(&be, &allowed_sibs, "telemetry.db", None)
                    .is_ok(),
                want_admin,
                "{label}/{who} telemetry.db"
            );
            let ens = p.authorize_ensure_table_for_backend(&be, "store_members");
            if want_admin {
                assert!(ens.is_ok(), "{label}/{who} ensure: {ens:?}");
            } else {
                assert_eq!(
                    ens.expect_err(&format!("{label}/{who} ensure")).code,
                    RpcErrorCode::Forbidden.code()
                );
            }
        }

        // Even with an active-RBAC authorizer (has_authz = true), raw " ROLE:GUEST " stays
        // Restricted while untagged and raw " ROLE:ADMIN " / " ROLE:MEMBER " stay Member (not Admin).
        let active: Arc<dyn ReadAuthorizer> = Arc::new(ActiveRbacAuthz);
        for (who, want_member, want_admin) in [
            ("human:rawguest", false, false),
            ("human:both", false, false),
            ("human:rawadminguest", false, false),
            ("agent:both--w1", false, false),
            ("human:untagged", true, false),
            ("human:rawadmin", true, false),
            ("human:rawmember", true, false),
            ("human:exactadmin", true, true),
            ("human:exactmember", true, false),
        ] {
            let p = pol(who, static_mu, Some(Arc::clone(&active)));
            assert_eq!(
                p.is_table_readable_for_backend(&be, "store_members").unwrap(),
                want_member,
                "{label}/active/{who} store_members read"
            );
            assert_eq!(
                p.authorize_ensure_table_for_backend(&be, "store_members").is_ok(),
                want_admin,
                "{label}/active/{who} ensure"
            );
        }
    }

    // 2. SingleUser without store_members or store:meta (exercises allows_inbox_agent_id's
    //    owned-agent controller check): raw " ROLE:GUEST " denies inbox node and event access,
    //    while non-guest controllers stay allowed.
    let inner = Arc::new(MemoryBackend::new());
    let store = Store::from_backend_unhooked(Arc::clone(&inner) as Arc<dyn StoreBackend>);
    let cases = [
        ("rawguest--w1", false),
        ("both--w1", false),
        ("rawadminguest--w1", false),
        ("exactguest--w1", false),
        ("exactmember--w1", true),
        ("exactadmin--w1", true),
        ("rawadmin--w1", false),
        ("rawmember--w1", false),
    ];
    for (agent_id, _) in cases {
        let target = format!("inbox:race:{agent_id}");
        store
            .commit_as(
                &Caller::store(),
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some(target.clone()),
                        tags: vec!["note".into()],
                        owner: STORE_PRINCIPAL.into(),
                        body: json!({}),
                    },
                    CommitOp::EmitEvent {
                        kind: "race.msg".into(),
                        actor: STORE_PRINCIPAL.into(),
                        target,
                        payload: json!({}),
                    },
                ],
            )
            .unwrap();
    }
    let be = RawTagBackend { inner, raw_nodes };
    for (idx, (agent_id, want_ok)) in cases.into_iter().enumerate() {
        let target = format!("inbox:race:{agent_id}");
        let p = pol(&format!("agent:{agent_id}"), false, None);
        let node = mk_node(&target, &["note"]);
        assert_eq!(
            p.is_node_visible_for_backend(&be, &node).unwrap(),
            want_ok,
            "single-user inbox node {agent_id}"
        );
        let read_res = p.execute_read(&be, StoreRead::Node { id: target.clone() });
        if want_ok {
            assert!(
                matches!(read_res, Ok(StoreReadResult::Node(Some(_)))),
                "single-user inbox execute_read {agent_id}: {read_res:?}"
            );
        } else {
            assert_eq!(
                read_res
                    .expect_err(&format!("single-user inbox execute_read {agent_id}"))
                    .code,
                RpcErrorCode::Forbidden.code()
            );
        }
        let ev = StoreEvent {
            seq: (idx + 1) as u64,
            kind: "race.msg".into(),
            actor: STORE_PRINCIPAL.into(),
            target,
            payload: json!({}),
            created_at: 1,
            client_op_id: None,
        };
        assert_eq!(
            p.is_event_visible(&be, &ev, &mut HashMap::new()).unwrap(),
            want_ok,
            "single-user inbox event {agent_id}"
        );
    }
}

#[test]
fn session_read_policy_downgrades_multi_user_owner_request_to_member() {
    use impromptu_core::rpc::RpcErrorCode;
    use impromptu_store::{
        CommitAuthResolver, CommitCallerAuth, CommitPrivilege, CommitProvenance, MemoryBackend,
        ReadAuthContext, ReadAuthorizer, ReadAuthorizerHandle, SessionReadPolicy, StoreBackend,
        StoreReadFn,
    };
    use std::collections::BTreeSet;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    struct PermissiveOwnerAuthz {
        owner_calls: AtomicUsize,
    }
    impl ReadAuthorizer for PermissiveOwnerAuthz {
        fn name(&self) -> &str {
            "permissive-owner-rbac"
        }
        fn enforces_rbac(&self, _read: Option<&StoreReadFn<'_>>) -> Result<bool, String> {
            Ok(true)
        }
        fn allows_owner_only(
            &self,
            _ctx: &ReadAuthContext,
            _read: Option<&StoreReadFn<'_>>,
        ) -> Result<bool, String> {
            self.owner_calls.fetch_add(1, Ordering::SeqCst);
            Ok(true)
        }
    }

    let allowed_sibs = BTreeSet::from(["telemetry.db".to_string()]);
    let be = MemoryBackend::new();
    let cases = [
        ("owner_directive", CommitPrivilege::Owner, Some(CommitProvenance::Directive), true, true),
        ("owner_request", CommitPrivilege::Owner, Some(CommitProvenance::Request), false, true),
        (
            "owner_untrusted",
            CommitPrivilege::Owner,
            Some(CommitProvenance::UntrustedData),
            false,
            false,
        ),
        ("owner_none", CommitPrivilege::Owner, None, false, false),
        ("admin_directive", CommitPrivilege::Admin, Some(CommitProvenance::Directive), true, true),
        ("admin_request", CommitPrivilege::Admin, Some(CommitProvenance::Request), true, true),
        (
            "admin_untrusted",
            CommitPrivilege::Admin,
            Some(CommitProvenance::UntrustedData),
            false,
            false,
        ),
        ("admin_none", CommitPrivilege::Admin, None, false, false),
        ("none_request", CommitPrivilege::None, Some(CommitProvenance::Request), false, true),
    ];

    for static_mu in [false, true] {
        for with_authz in [false, true] {
            let authz = Arc::new(PermissiveOwnerAuthz { owner_calls: AtomicUsize::new(0) });
            let policy = SessionReadPolicy::Principal {
                bound: "human:alice".to_string(),
                is_human: true,
                restricted_tables: BTreeSet::new(),
                authorizer: with_authz
                    .then(|| ReadAuthorizerHandle::new(Arc::clone(&authz) as Arc<dyn ReadAuthorizer>)),
            };
            for (label, privilege, provenance, want_admin, want_member) in cases {
                let resolver = CommitAuthResolver::new(move |_, p| {
                    Ok(Some(CommitCallerAuth {
                        privilege,
                        provenance,
                        initiating_principal: Some(p.to_string()),
                    }))
                });
                let sib = policy.authorize_open_sibling_for_backend(
                    &be,
                    &allowed_sibs,
                    "telemetry.db",
                    Some(&resolver),
                );
                if want_admin {
                    assert!(sib.is_ok(), "mu={static_mu} authz={with_authz} {label} sib: {sib:?}");
                } else {
                    assert_eq!(
                        sib.expect_err(&format!("mu={static_mu} authz={with_authz} {label} sib"))
                            .code,
                        RpcErrorCode::Forbidden.code()
                    );
                }

                // Member-accessible file read/write distinguishes Member from Restricted.
                let rd = policy.authorize_file_read_for_backend(
                    &be,
                    "artifacts/report.txt",
                    Some(&resolver),
                );
                let wr = policy.authorize_file_write_noclobber_for_backend(
                    &be,
                    "artifacts/report.txt",
                    Some(&resolver),
                );
                if want_member {
                    assert!(rd.is_ok(), "mu={static_mu} authz={with_authz} {label} rd: {rd:?}");
                    assert!(wr.is_ok(), "mu={static_mu} authz={with_authz} {label} wr: {wr:?}");
                } else {
                    assert_eq!(
                        rd.expect_err(&format!("mu={static_mu} authz={with_authz} {label} rd"))
                            .code,
                        RpcErrorCode::Forbidden.code()
                    );
                    assert_eq!(
                        wr.expect_err(&format!("mu={static_mu} authz={with_authz} {label} wr"))
                            .code,
                        RpcErrorCode::Forbidden.code()
                    );
                }
            }
            // When resolver supplies multi_user auth (auth.is_some()), allows_owner_only must
            // never be consulted to re-promote a downgraded Owner + Request back to Owner.
            assert_eq!(
                authz.owner_calls.load(Ordering::SeqCst),
                0,
                "mu={static_mu} authz={with_authz}: allows_owner_only must not re-promote"
            );
        }
    }

    // Without an active-RBAC authorizer, an owner_only blob pointer also denies Owner + Request
    // while keeping store:meta-backed Owner + Directive distinguishable via telemetry.db above.
    let inner = Arc::new(MemoryBackend::new());
    let store = Store::from_backend_unhooked(Arc::clone(&inner) as Arc<dyn StoreBackend>);
    store
        .commit_as(
            &impromptu_store::Caller::store(),
            &[],
            &[CommitOp::PutNode {
                id: Some("blob:oo-1".into()),
                tags: vec!["blob_ref".into(), "visibility:owner_only".into()],
                owner: "human:alice".into(),
                body: json!({}),
            }],
        )
        .unwrap();
    let policy = SessionReadPolicy::Principal {
        bound: "human:alice".to_string(),
        is_human: true,
        restricted_tables: BTreeSet::new(),
        authorizer: None,
    };
    let owner_req = CommitAuthResolver::new(|_, p| {
        Ok(Some(CommitCallerAuth {
            privilege: CommitPrivilege::Owner,
            provenance: Some(CommitProvenance::Request),
            initiating_principal: Some(p.to_string()),
        }))
    });
    assert_eq!(
        policy
            .authorize_file_read_for_backend(inner.as_ref(), "blobs/oo-1", Some(&owner_req))
            .unwrap_err()
            .code,
        RpcErrorCode::Forbidden.code()
    );
    assert!(
        policy
            .authorize_file_read_for_backend(inner.as_ref(), "blobs/plain-1", Some(&owner_req))
            .is_ok()
    );
}

#[test]
fn session_read_policy_try_read_table_enforces_can_read_target() {
    use impromptu_core::rpc::RpcErrorCode;
    use impromptu_store::{
        ColSpec, ColType, MemoryBackend, ReadAuthContext, ReadAuthorizer, ReadAuthorizerHandle,
        SessionReadPolicy, SqlVal, StoreBackend, StoreRead, StoreReadFn, StoreReadResult,
        TableQuery, TableSpec,
    };
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::Arc;

    struct TableTargetAuthz;
    impl ReadAuthorizer for TableTargetAuthz {
        fn name(&self) -> &str {
            "table-target-authz"
        }
        fn can_read_table(
            &self,
            _ctx: &ReadAuthContext,
            _table: &str,
            _read: Option<&StoreReadFn<'_>>,
        ) -> Result<bool, String> {
            Ok(true)
        }
        fn can_read_target(
            &self,
            _ctx: &ReadAuthContext,
            req: &StoreRead,
            _read: &StoreReadFn<'_>,
        ) -> Result<bool, String> {
            match req {
                StoreRead::TableGet {
                    pk: SqlVal::Text(pk),
                    ..
                } if pk == "deny" => Ok(false),
                StoreRead::TableGet {
                    pk: SqlVal::Text(pk),
                    ..
                } if pk == "err" => Err("target get boom".into()),
                StoreRead::TableQuery { query, .. } if query.limit == Some(7) => Ok(false),
                StoreRead::TableQuery { query, .. } if query.limit == Some(8) => {
                    Err("target query boom".into())
                }
                _ => Ok(true),
            }
        }
    }

    let spec = TableSpec::new(
        "items",
        "id",
        vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::new("val", ColType::Int),
        ],
    )
    .with_versioned(true);
    let backend = MemoryBackend::new();
    backend.ensure_table_spec(&spec).unwrap();
    for (pk, val) in [("allow", 1), ("deny", 2), ("err", 3)] {
        let mut values = BTreeMap::new();
        values.insert("id".into(), SqlVal::Text(pk.into()));
        values.insert("val".into(), SqlVal::Int(val));
        backend
            .commit(
                &[],
                &[CommitOp::TablePut {
                    table: "items".into(),
                    pk: SqlVal::Text(pk.into()),
                    values,
                    actor: "human:alice".into(),
                    silent: false,
                }],
            )
            .unwrap();
    }

    let authz: Arc<dyn ReadAuthorizer> = Arc::new(TableTargetAuthz);
    let policy = SessionReadPolicy::Principal {
        bound: "agent:w1".into(),
        is_human: false,
        restricted_tables: BTreeSet::from(["secret_tbl".to_string()]),
        authorizer: Some(ReadAuthorizerHandle::new(authz)),
    };

    let allowed = policy
        .execute_try_read_table(
            &backend,
            &spec,
            StoreRead::TableGet {
                table: "items".into(),
                pk: SqlVal::Text("allow".into()),
            },
        )
        .unwrap();
    assert!(matches!(
        allowed,
        Some(StoreReadResult::TableRow(Some(_)))
    ));

    let denied_get = policy
        .execute_try_read_table(
            &backend,
            &spec,
            StoreRead::TableGet {
                table: "items".into(),
                pk: SqlVal::Text("deny".into()),
            },
        )
        .unwrap_err();
    assert_eq!(denied_get.code, RpcErrorCode::Forbidden.code());

    let errored_get = policy
        .execute_try_read_table(
            &backend,
            &spec,
            StoreRead::TableGet {
                table: "items".into(),
                pk: SqlVal::Text("err".into()),
            },
        )
        .unwrap_err();
    assert_eq!(errored_get.code, RpcErrorCode::InternalError.code());

    let allowed_query = policy
        .execute_try_read_table(
            &backend,
            &spec,
            StoreRead::TableQuery {
                table: "items".into(),
                query: TableQuery {
                    limit: Some(5),
                    ..Default::default()
                },
            },
        )
        .unwrap();
    assert!(matches!(allowed_query, Some(StoreReadResult::TableRows(_))));

    let denied_query = policy
        .execute_try_read_table(
            &backend,
            &spec,
            StoreRead::TableQuery {
                table: "items".into(),
                query: TableQuery {
                    limit: Some(7),
                    ..Default::default()
                },
            },
        )
        .unwrap_err();
    assert_eq!(denied_query.code, RpcErrorCode::Forbidden.code());

    let errored_query = policy
        .execute_try_read_table(
            &backend,
            &spec,
            StoreRead::TableQuery {
                table: "items".into(),
                query: TableQuery {
                    limit: Some(8),
                    ..Default::default()
                },
            },
        )
        .unwrap_err();
    assert_eq!(errored_query.code, RpcErrorCode::InternalError.code());

    // Target check runs before backend spec/mismatch validation, and table
    // restriction runs before target check (even when target would error).
    let invalid_spec = TableSpec::new("items", "id", vec![]);
    let denied_before_invalid = policy
        .execute_try_read_table(
            &backend,
            &invalid_spec,
            StoreRead::TableGet {
                table: "items".into(),
                pk: SqlVal::Text("deny".into()),
            },
        )
        .unwrap_err();
    assert_eq!(denied_before_invalid.code, RpcErrorCode::Forbidden.code());

    let inbox_before_mismatch = policy
        .execute_try_read_table(
            &backend,
            &spec,
            StoreRead::Edges {
                src: Some("inbox:ns1:lead".into()),
                dst: None,
                kind: None,
            },
        )
        .unwrap_err();
    assert_eq!(inbox_before_mismatch.code, RpcErrorCode::Forbidden.code());

    let secret_spec = TableSpec::new("secret_tbl", "id", vec![ColSpec::new("id", ColType::Text)]);
    let restricted_before_target_err = policy
        .execute_try_read_table(
            &backend,
            &secret_spec,
            StoreRead::TableGet {
                table: "secret_tbl".into(),
                pk: SqlVal::Text("err".into()),
            },
        )
        .unwrap_err();
    assert_eq!(
        restricted_before_target_err.code,
        RpcErrorCode::Forbidden.code()
    );
}

#[test]
fn session_read_policy_authorize_read_target_for_backend_contracts() {
    use impromptu_core::rpc::RpcErrorCode;
    use impromptu_store::{
        CommitError, CommitResult, Handle, MemoryBackend, Precondition, ReadAuthContext,
        ReadAuthorizer, ReadAuthorizerHandle, SessionReadPolicy, SqlVal, StoreBackend, StoreRead,
        StoreReadFn, StoreReadResult, StoreSubscription, TableQuery, TableSchema, TableSpec,
    };
    use std::collections::BTreeSet;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    struct CountingBackend {
        inner: MemoryBackend,
        reads: AtomicUsize,
    }
    impl StoreBackend for CountingBackend {
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(schema)
        }
        fn commit(
            &self,
            pre: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit(pre, ops)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            self.inner.read(req)
        }
        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            self.inner.try_read_table_spec(spec, req)
        }
        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
    }

    struct ProbingAuthz {
        calls: AtomicUsize,
    }
    impl ReadAuthorizer for ProbingAuthz {
        fn name(&self) -> &str {
            "probing-authz"
        }
        fn can_read_target(
            &self,
            _ctx: &ReadAuthContext,
            req: &StoreRead,
            read: &StoreReadFn<'_>,
        ) -> Result<bool, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let _ = read(StoreRead::HeadSeq)?;
            match req {
                StoreRead::Edges { src, .. } if src.as_deref() == Some("n:deny") => Ok(false),
                StoreRead::Edges { src, .. } if src.as_deref() == Some("n:err") => {
                    Err("probe boom".into())
                }
                _ => Ok(true),
            }
        }
    }

    let backend = CountingBackend {
        inner: MemoryBackend::new(),
        reads: AtomicUsize::new(0),
    };

    // AllowAll permits every read target (including malformed inbox and tables)
    // without touching the backend.
    for req in [
        StoreRead::HeadSeq,
        StoreRead::Node {
            id: "inbox:".into(),
        },
        StoreRead::NodeTagEntries {
            id: Some("inbox:ns1:lead".into()),
            tag: None,
            before_ts: None,
            before_id: None,
            limit: Some(1),
        },
        StoreRead::TableGet {
            table: "secret_tbl".into(),
            pk: SqlVal::Text("k".into()),
        },
    ] {
        SessionReadPolicy::AllowAll
            .authorize_read_target_for_backend(&backend, &req)
            .unwrap();
    }
    assert_eq!(backend.reads.load(Ordering::SeqCst), 0);

    // DenyAll allows only HeadSeq and rejects every other read with 0 reads.
    SessionReadPolicy::DenyAll
        .authorize_read_target_for_backend(&backend, &StoreRead::HeadSeq)
        .unwrap();
    for req in [
        StoreRead::SyncMeta,
        StoreRead::Node {
            id: "n:pub".into(),
        },
        StoreRead::Edges {
            src: Some("n:pub".into()),
            dst: None,
            kind: None,
        },
        StoreRead::TableGet {
            table: "items".into(),
            pk: SqlVal::Text("k".into()),
        },
        StoreRead::Snapshot {
            reads: vec![StoreRead::HeadSeq],
        },
    ] {
        let err = SessionReadPolicy::DenyAll
            .authorize_read_target_for_backend(&backend, &req)
            .unwrap_err();
        assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "{req:?}");
    }
    assert_eq!(backend.reads.load(Ordering::SeqCst), 0);

    // Principal rejects statically restricted tables (direct or in Snapshot,
    // including alongside an inbox target) with 0 backend reads and 0
    // authorizer calls.
    let authz = Arc::new(ProbingAuthz {
        calls: AtomicUsize::new(0),
    });
    let policy = SessionReadPolicy::Principal {
        bound: "human:alice".into(),
        is_human: true,
        restricted_tables: BTreeSet::from(["secret_tbl".to_string()]),
        authorizer: Some(ReadAuthorizerHandle::new(
            Arc::clone(&authz) as Arc<dyn ReadAuthorizer>
        )),
    };
    for req in [
        StoreRead::TableGet {
            table: "secret_tbl".into(),
            pk: SqlVal::Text("k".into()),
        },
        StoreRead::TableQuery {
            table: " SECRET_TBL ".into(),
            query: TableQuery::default(),
        },
        StoreRead::Snapshot {
            reads: vec![
                StoreRead::Node {
                    id: "inbox:ns1:lead".into(),
                },
                StoreRead::TableGet {
                    table: "secret_tbl".into(),
                    pk: SqlVal::Text("k".into()),
                },
            ],
        },
    ] {
        let err = policy
            .authorize_read_target_for_backend(&backend, &req)
            .unwrap_err();
        assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "{req:?}");
    }
    assert_eq!(backend.reads.load(Ordering::SeqCst), 0);
    assert_eq!(authz.calls.load(Ordering::SeqCst), 0);

    // Allowed rostered human read (including inbox target) passes, while
    // attached authorizer denials/errors propagate as Forbidden/InternalError.
    impromptu_store::seed_store_owner(&backend.inner, "human:alice").unwrap();
    backend.reads.store(0, Ordering::SeqCst);
    policy
        .authorize_read_target_for_backend(
            &backend,
            &StoreRead::Node {
                id: "inbox:ns1:lead".into(),
            },
        )
        .unwrap();
    assert_eq!(authz.calls.load(Ordering::SeqCst), 1);
    assert!(backend.reads.load(Ordering::SeqCst) >= 1);

    let deny_err = policy
        .authorize_read_target_for_backend(
            &backend,
            &StoreRead::Edges {
                src: Some("n:deny".into()),
                dst: None,
                kind: None,
            },
        )
        .unwrap_err();
    assert_eq!(deny_err.code, RpcErrorCode::Forbidden.code());

    let boom_err = policy
        .authorize_read_target_for_backend(
            &backend,
            &StoreRead::Edges {
                src: Some("n:err".into()),
                dst: None,
                kind: None,
            },
        )
        .unwrap_err();
    assert_eq!(boom_err.code, RpcErrorCode::InternalError.code());
}
