//! OOP `plugin.toml` + `impromptu-swarm` binary parity test: loads the real `packages/swarm/plugin.toml`
//! and `impromptu-swarm` binary onto a live `Store` via Wave 2's `Store::load_oop_store_plugins`
//! (zero direct DB access; all reads through `state/get` and all follow-up writes through
//! `store.commit.apply`) and asserts identical before-veto and after-commit transition behavior
//! to in-process `Swarm`.

use impromptu_core::{Context, Plugin};
use impromptu_core::plugin::{HostContext, PluginManifest};
use impromptu_store::rpc::StoreOpenParams;
use impromptu_store::rpc_server::{connect_in_process_for_test, MemoryStoreServerOpener};
use impromptu_store::{in_memory_store, Caller, CommitOp, Handle, NodePutReq, Store};
use impromptu_swarm::{EDGE_KIND_DEPENDS_ON};
use std::sync::Arc;
use impromptu_swarm::{
    Swarm, EDGE_APPROVES, EVENT_TASK_APPROVED, EVENT_TASK_UNBLOCKED, STATUS_DONE, STATUS_TODO,
    SWARM_NAME,
};
const STATUS_BLOCKED: &str = "status:blocked";
use serde_json::json;
use std::collections::BTreeSet;
use std::path::PathBuf;

fn swarm_bin() -> PathBuf {
    for p in
        [option_env!("CARGO_BIN_EXE_impromptu-swarm"), option_env!("IMP_SWARM_BIN_REL")].into_iter().flatten()
    {
        let pb = PathBuf::from(p);
        if pb.exists() {
            return std::fs::canonicalize(&pb).unwrap_or(pb);
        }
    }
    let self_exe = std::env::current_exe().unwrap();
    let dir = self_exe.parent().unwrap();
    for base in [Some(dir), dir.parent()] {
        let Some(base) = base else { continue };
        for name in ["impromptu-swarm", "impromptu_swarm_bin", "impromptu_swarm"] {
            let candidate = base.join(name);
            if candidate.exists() {
                return candidate;
            }
        }
    }
    let candidate = PathBuf::from("packages/swarm/impromptu-swarm");
    if candidate.exists() {
        return std::fs::canonicalize(&candidate).unwrap_or(candidate);
    }
    panic!("could not locate impromptu-swarm binary next to {}", self_exe.display());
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
        for candidate in [base.join("swarm_host_bin"), base.join("examples").join("swarm_host_bin")]
        {
            if candidate.exists() {
                return candidate;
            }
        }
    }
    let candidate = PathBuf::from("packages/swarm/swarm_host_bin");
    if candidate.exists() {
        return std::fs::canonicalize(&candidate).unwrap_or(candidate);
    }
    panic!("could not locate swarm_host_bin binary next to {}", self_exe.display());
}

fn raw_plugin_toml() -> String {
    if let Some(rel) = option_env!("IMP_SWARM_MANIFEST_REL") {
        let p = PathBuf::from(rel);
        if p.exists() {
            return std::fs::read_to_string(&p)
                .unwrap_or_else(|e| panic!("read {}: {e}", p.display()));
        }
    }
    let manifest_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("plugin.toml");
    std::fs::read_to_string(&manifest_path).expect("read packages/swarm/plugin.toml")
}

#[test]
fn plugin_toml_callbacks_and_emits_match_in_process_swarm() {
    let raw = raw_plugin_toml();
    let manifest: PluginManifest = toml::from_str(&raw).expect("parse packages/swarm/plugin.toml");
    assert_eq!(manifest.name.as_deref(), Some(SWARM_NAME));
    assert_eq!(manifest.scope.as_deref(), Some("store"));
    assert_eq!(manifest.handshake, Some(true));

    let mut store_ctx = Context::default();
    Swarm::default().register(&mut store_ctx).unwrap();
    let inproc_on: BTreeSet<String> =
        store_ctx.funcs.iter().flat_map(|f| f.on.iter().cloned()).collect();
    let manifest_consumes: BTreeSet<String> = manifest.consumes.iter().cloned().collect();
    let manifest_callbacks: BTreeSet<String> =
        manifest.callbacks.iter().map(|c| c.pattern.clone()).collect();
    assert_eq!(manifest_consumes, inproc_on, "consumes must match in-process Swarm::register");
    assert_eq!(
        manifest_callbacks, inproc_on,
        "[[callbacks]] must match in-process Swarm::register"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oop_binary_enforces_vetoes_and_applies_follow_up_transitions_over_jsonrpc() {
    let bin = swarm_bin();
    let dir = tempfile::tempdir().unwrap();
    let plug_dir = dir.path().join("swarm");
    std::fs::create_dir_all(&plug_dir).unwrap();
    let rewritten = raw_plugin_toml().replace(
        "cmd = [\"impromptu-swarm\"]",
        &format!("cmd = [\"{}\"]", bin.display()),
    );
    assert!(rewritten.contains(&bin.display().to_string()));
    std::fs::write(plug_dir.join("plugin.toml"), rewritten).unwrap();

    let cfg_path = dir.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.swarm]\nenabled = true\ngrant_manifest = true\n",
            plug_dir.display()
        ),
    )
    .unwrap();

    let st = in_memory_store();
    st.install_hook_plugin(&impromptu_tasks::TaskDag::default()).unwrap();
    let loaded = st
        .hooks()
        .expect("local SQLite Store has authoritative StoreHooks")
        .load_oop_store_plugins(Some(&cfg_path), &[], HostContext::default())
        .await
        .expect("load OOP swarm plugin");
    assert_eq!(loaded, 1);

    let lead = Caller::new("agent:lead");
    let rev = Caller::new("agent:reviewer");

    // 1. TaskDag cycle veto + follow-up auto-unblock (`store.commit.apply` over OOP stdio).
    st.node_put(
        &lead,
        NodePutReq {
            id: Some("t-pre".into()),
            tags: vec!["task".into(), "status:in_review".into()],
            body: json!({"required_approvals": 1}),
            expected_version: None,
        },
    )
    .unwrap();
    st.node_put(
        &lead,
        NodePutReq {
            id: Some("t-next".into()),
            tags: vec!["task".into(), STATUS_BLOCKED.into()],
            body: json!({}),
            expected_version: None,
        },
    )
    .unwrap();

    let cyc = st
        .edge_put_kind(&lead, "t-pre", &Handle::Node("t-pre".into()), EDGE_KIND_DEPENDS_ON)
        .unwrap_err();
    assert!(cyc.to_ascii_lowercase().contains("self-loop") || cyc.to_ascii_lowercase().contains("cycle"), "expected TaskDag self-loop/cycle veto: {cyc}");

    impromptu_tasks::link_task_in_store(
        &st,
        &lead,
        impromptu_tasks::TaskLinkReq {
            task_id: "t-next".into(),
            add_depends_on: vec!["t-pre".into()],
            ..Default::default()
        },
    )
    .unwrap();

    // 2. ReviewGate self-approve veto + quorum auto-transition to `status:approved`.
    let self_app = st
        .edge_put_kind(&lead, "agent:lead", &Handle::Node("t-pre".into()), EDGE_APPROVES)
        .unwrap_err();
    assert!(
        self_app.to_ascii_lowercase().contains("self"),
        "expected OOP self-approve veto: {self_app}"
    );

    st.edge_put_kind(&rev, "agent:reviewer", &Handle::Node("t-pre".into()), EDGE_APPROVES)
        .unwrap();
    assert!(
        st.node_get("t-pre").unwrap().unwrap().has_tag("status:approved"),
        "OOP ReviewGate must auto-transition t-pre to status:approved"
    );

    // 3. Completing `t-pre` auto-unblocks `t-next` via OOP TaskDag follow-up commit.
    st.commit_as(
        &lead,
        &[],
        &[
            CommitOp::RemoveTags {
                id: "t-pre".into(),
                tags: vec!["status:approved".into()],
                actor: lead.principal.clone(),
            },
            CommitOp::AddTags {
                id: "t-pre".into(),
                tags: vec![STATUS_DONE.into()],
                actor: lead.principal.clone(),
            },
        ],
    )
    .unwrap();
    let next = st.node_get("t-next").unwrap().unwrap();
    assert!(
        !next.has_tag(STATUS_BLOCKED) && next.has_tag(STATUS_TODO),
        "OOP TaskDag must auto-unblock t-next: {:?}",
        next.tags
    );

    // 4. AttentionCap no longer vetoes open `idea` commits over OOP stdio.
    for id in ["idea-a", "idea-b"] {
        st.node_put(
            &lead,
            NodePutReq {
                id: Some(id.into()),
                tags: vec!["idea".into(), "scope:oop".into()],
                body: json!({"title": "Unify wave 3 coordination"}),
                expected_version: None,
            },
        )
        .unwrap();
    }

    let evs = st.events_since(0, None).unwrap();
    assert!(evs.iter().any(|e| e.kind == EVENT_TASK_APPROVED), "{evs:?}");
    assert!(evs.iter().any(|e| e.kind == EVENT_TASK_UNBLOCKED), "{evs:?}");

    // 5. End-to-end `rpc_server` (`impromptu-store` / remote RPC store shared server path)
    //    auto-loading OOP `impromptu-swarm` from `[plugins]` on `store/open` (zero `rusqlite`).
    let shared_opener: Arc<dyn impromptu_store::StoreServerOpener> =
        Arc::new(impromptu_store::SharedStoreOpener::new(MemoryStoreServerOpener));
    let open_params = StoreOpenParams {
        target: ":memory:".into(),
        config_path: Some(cfg_path.to_string_lossy().into_owned()),
        ..Default::default()
    };
    let _seeded = shared_opener.open(&open_params).unwrap();
    impromptu_store::seed_store_owner(_seeded.backend.as_ref(), "human:admin").unwrap();
    let rpc_backend = connect_in_process_for_test(
        shared_opener,
        open_params,
    )
    .expect("open store via rpc_server with [plugins]");
    let rpc_store = Store::from_backend_unhooked(Arc::new(rpc_backend));
    rpc_store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("t-rpc".into()),
                tags: vec!["task".into(), "status:in_review".into()],
                body: json!({"required_approvals": 1}),
                expected_version: None,
            },
        )
        .unwrap();
    assert!(
        rpc_store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::PutEdge {
                    actor: lead.principal.clone(),
                    src: "agent:reviewer".into(),
                    dst: Handle::Node("t-rpc".into()),
                    kind: Some(EDGE_APPROVES.into()),
                }],
            )
            .is_err(),
        "OOP impromptu-swarm must veto actor-subject edge forgery (src != caller)"
    );
    assert!(
        rpc_store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::PutEdge {
                    actor: lead.principal.clone(),
                    src: "agent:reviewer".into(),
                    dst: Handle::Node("t-rpc".into()),
                    kind: Some(impromptu_swarm::EDGE_KIND_CLAIMS.into()),
                }],
            )
            .is_err(),
        "OOP impromptu-swarm must veto claims edge forgery (src != caller)"
    );
    assert!(
        rpc_store
            .edge_put_kind(&lead, "agent:lead", &Handle::Node("t-rpc".into()), EDGE_APPROVES)
            .is_err(),
        "impromptu-store daemon hosting OOP impromptu-swarm must veto self-approve"
    );
    rpc_store
        .edge_put_kind(&rev, "agent:reviewer", &Handle::Node("t-rpc".into()), EDGE_APPROVES)
        .unwrap();
    assert!(rpc_store.node_get("t-rpc").unwrap().unwrap().has_tag("status:approved"));
}

#[test]
fn r1_p1_live_rpc_server_periodic_cron_tick_flushes_coalesced_oop_attention_wakes() {
    use impromptu_swarm::EVENT_WAKE_DELIVER;
    use std::time::{Duration, Instant};

    let swarm_bin = swarm_bin();
    let tmp = tempfile::tempdir().unwrap();
    let plugin_dir = tmp.path().join("swarm_plugin");
    std::fs::create_dir_all(&plugin_dir).unwrap();
    let rewritten = raw_plugin_toml().replace(
        "cmd = [\"impromptu-swarm\"]",
        &format!("cmd = [\"{}\"]", swarm_bin.display()),
    );
    assert!(rewritten.contains(&swarm_bin.display().to_string()));
    std::fs::write(plugin_dir.join("plugin.toml"), rewritten).unwrap();

    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        format!(
            r#"
[plugins]
paths = ["{}"]

[plugins.swarm]
enabled = true
grant_manifest = true

[plugins.swarm.attention_cap]
window_ms = 180
deliver_leading_edge = false
"#,
            plugin_dir.display()
        ),
    )
    .unwrap();

    let shared_opener: Arc<dyn impromptu_store::StoreServerOpener> =
        Arc::new(impromptu_store::SharedStoreOpener::new(MemoryStoreServerOpener));
    let open_params = StoreOpenParams {
        target: ":memory:".into(),
        config_path: Some(cfg_path.to_string_lossy().into_owned()),
        ..Default::default()
    };
    let _seeded = shared_opener.open(&open_params).unwrap();
    impromptu_store::seed_store_owner(_seeded.backend.as_ref(), "human:admin").unwrap();
    let rpc_backend = connect_in_process_for_test(
        shared_opener,
        open_params,
    )
    .expect("open live rpc_server with OOP impromptu-swarm");
    let st = Store::from_backend_unhooked(Arc::new(rpc_backend));
    let lead = Caller::new("agent:lead");
    let w1 = Caller::new("agent:w1");
    impromptu_swarm::actor_upsert(
        &st,
        &lead,
        impromptu_swarm::ActorUpsertReq {
            id: Some("lead".into()),
            ..Default::default()
        },
    )
    .unwrap();

    // Post two rapid non-urgent `@lead` messages: 1st delivers immediately, 2nd is buffered by
    // `AttentionCap::on_wake` awaiting the live store server's automatic periodic `cron.tick`.
    for (id, text) in [("msg:burst-1", "hi @lead one"), ("msg:burst-2", "hi @lead two")] {
        st.node_put(
            &w1,
            NodePutReq {
                id: Some(id.into()),
                tags: vec!["message".into()],
                body: json!({"text": text}),
                expected_version: None,
            },
        )
        .unwrap();
    }

    // Without injecting ANY manual `cron.tick`, the live authoritative store server must flush
    // the buffered second wake into a coalesced `wake.deliver` event once the window elapses.
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut flushed = false;
    while Instant::now() < deadline {
        let delivers: Vec<_> = st
            .events_since(0, None)
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == EVENT_WAKE_DELIVER && e.target == "agent:lead")
            .collect();
        if delivers
            .iter()
            .any(|e| e.payload["coalesced_count"].as_u64() == Some(2))
        {
            flushed = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    let final_evs = st.events_since(0, None).unwrap();
    assert!(
        flushed,
        "live rpc_server periodic cron.tick must automatically flush buffered AttentionCap wakes; events={final_evs:?}"
    );

    // Also verify OOP `spare_quota` over live `rpc_server` periodic `cron.tick` +
    // `table:quota_profiles?file=telemetry.db`: register a near-reset profile (70% left, resets in
    // 5m) in sibling `telemetry.db` and a P4 backlog task -> automatic periodic `cron.tick` wakes
    // idle `agent:w1` once and records `trace.spare_quota_dispatch`.
    {
        use impromptu_store::{store_table, StoreRecord};
        use impromptu_swarm::{now_epoch_ms, EVENT_TRACE_SPARE_QUOTA_DISPATCH};
        store_table! {
            pub struct LiveQuotaProfile {
                table: "quota_profiles",
                pk: bucket_key,
                versioned: true,
                columns: {
                    bucket_key: Text,
                    provider: Text,
                    surface: Text,
                    constraints: Json,
                    meta: Json,
                    updated_ms: Int,
                },
            }
        }
        let now_ms = now_epoch_ms();
        let sc = &lead;
        let ts = st
            .open_sibling("telemetry.db")
            .unwrap()
            .expect("sqlite store must resolve sibling telemetry.db");
        ts.ensure_table(&LiveQuotaProfile::SCHEMA).unwrap();
        ts.table_put(
            sc,
            &LiveQuotaProfile {
                bucket_key: "gemini/flash-pool".into(),
                provider: "gemini".into(),
                surface: "gemini".into(),
                constraints: json!([{
                    "kind": "rolling_budget",
                    "id": "pool",
                    "window_ms": 18_000_000,
                    "unit": "percent",
                    "remaining_fraction": 0.70,
                    "reset_at_ms": now_ms + 5 * 60 * 1_000,
                }]),
                meta: json!({ "models": ["gemini/gemini-2.5-flash"] }),
                updated_ms: now_ms,
            },
            None,
            true,
        )
        .unwrap();
        impromptu_swarm::actor_upsert(
            &st,
            &Caller::human("admin").unwrap(),
            impromptu_swarm::ActorUpsertReq {
                id: Some("agent:w1".into()),
                tags: vec!["agent".into(), "role:worker".into()],
                ..Default::default()
            },
        )
        .unwrap();
        st.node_put(
            sc,
            NodePutReq {
                id: Some("task:oop-spare-1".into()),
                tags: vec!["task".into(), "status:todo".into(), "spare-quota".into()],
                body: json!({ "title": "OOP spare backlog sweep", "priority": 4 }),
                expected_version: None,
            },
        )
        .unwrap();
        let sq_deadline = Instant::now() + Duration::from_secs(3);
        let mut dispatched = false;
        while Instant::now() < sq_deadline {
            let evs = st.events_since(0, None).unwrap();
            if evs.iter().any(|e| {
                e.kind == EVENT_TRACE_SPARE_QUOTA_DISPATCH
                    && e.target == "task:oop-spare-1"
                    && e.payload["target"] == json!("agent:w1")
                    && e.payload["bucket_key"] == json!("gemini/flash-pool")
            }) && evs.iter().any(|e| {
                e.kind == EVENT_WAKE_DELIVER
                    && e.target == "agent:w1"
                    && e.payload["reason"] == json!("spare_quota")
                    && e.payload["task_id"] == json!("task:oop-spare-1")
            }) {
                dispatched = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        assert!(
            dispatched,
            "live OOP impromptu-swarm must dispatch spare-quota backlog via table:quota_profiles on periodic cron.tick"
        );
    }
    drop(st);
}

#[tokio::test]
async fn oop_swarm_multi_group_toggles_individual_policy_groups_and_reloads_live() {
    use impromptu_core::plugin::{
        parse_plugin_manifest_str,
        ConfigReloadParams,
        ConfigReloadResult,
        EventParams,
        GroupConfigEntry,
        HelloParams,
        CORE_PLUGIN_RPC_VERSION,
        METHOD_CONFIG_RELOAD,
        METHOD_EVENT_HANDLE,
        METHOD_PLUGIN_HELLO,
    };
    use impromptu_core::plugin::EventHandleResult;
    use impromptu_store::{CommitOp, EVENT_STORE_COMMIT_BEFORE};
    use std::collections::BTreeMap;

    let raw = include_str!("../plugin.toml");
    let (spec, _) = parse_plugin_manifest_str("swarm", std::path::Path::new("."), raw, None)
        .expect("parse swarm plugin.toml [[groups]]");
    assert_eq!(spec.groups.len(), 10);
    assert_eq!(
        spec.groups
            .iter()
            .filter(|g| g.effective_scope(spec.scope.as_deref()) == "store")
            .count(),
        7
    );
    assert_eq!(
        spec.groups
            .iter()
            .filter(|g| g.effective_scope(spec.scope.as_deref()) == "agent")
            .count(),
        3
    );

    // Boot OOP `impromptu-swarm` store plugin with `review_gate` disabled via `group_configs`,
    // then hot-enable `review_gate` via `config/reload`.
    let (host_io, plugin_io) = tokio::io::duplex(64 * 1024);
    let (pr, pw) = tokio::io::split(plugin_io);
    let srv = tokio::spawn(async move {
        let _ = impromptu_swarm::store_util::build_oop_store_plugin(
            impromptu_swarm::SWARM_NAME,
            "0.1.0",
            &[EVENT_STORE_COMMIT_BEFORE],
            impromptu_swarm::Swarm::from_config_value,
        )
        .serve_io(pr, pw)
        .await;
    });
    let (hr, hw) = tokio::io::split(host_io);
    let mut router = impromptu_core::rpc::RpcRegistry::new();
    let _ = router.register_rpc("state/get", |_: serde_json::Value| async move {
        Ok(serde_json::json!({ "value": serde_json::Value::Null }))
    });
    let peer =
        impromptu_core::rpc::RpcPeer::spawn(tokio::io::BufReader::new(hr), hw, router);
    let to = Some(std::time::Duration::from_secs(5));
    let mut groups = BTreeMap::new();
    groups.insert("review_gate".to_string(), GroupConfigEntry::disabled());
    peer.call(
        METHOD_PLUGIN_HELLO,
        serde_json::to_value(HelloParams {
            rpc_version: CORE_PLUGIN_RPC_VERSION,
            granted: vec!["events.blocking".into(), "events.emit".into()],
            group_configs: groups,
            ..Default::default()
        })
        .unwrap(),
        to,
        None,
    )
    .await
    .expect("hello with review_gate disabled");

    // Unapproved `status:done` task with `required_approvals: 1` passes when `review_gate` is off!
    let done_commit = serde_json::to_value(EventParams {
        kind: EVENT_STORE_COMMIT_BEFORE.into(),
        payload: serde_json::json!({
            "store_id": "s",
            "caller": "agent:w1",
            "preconditions": [],
            "ops": [CommitOp::PutNode {
                id: Some("task:1".into()),
                tags: vec!["task".into(), "status:done".into()],
                owner: "agent:w1".into(),
                body: serde_json::json!({"title": "t1", "required_approvals": 1}),
            }],
        }),
        turn: 1,
        ..Default::default()
    })
    .unwrap();
    let _: EventHandleResult = serde_json::from_value(
        peer.call(METHOD_EVENT_HANDLE, done_commit.clone(), to, None)
            .await
            .expect("review_gate=false must permit unapproved done transition"),
    )
    .unwrap();

    // Live `config/reload` re-enabling `review_gate` immediately restores the quorum veto!
    let mut reenable = BTreeMap::new();
    reenable.insert("review_gate".to_string(), GroupConfigEntry::default());
    let rel: ConfigReloadResult = serde_json::from_value(
        peer.call(
            METHOD_CONFIG_RELOAD,
            serde_json::to_value(ConfigReloadParams {
                config: serde_json::Value::Null,
                group_configs: reenable,
            })
            .unwrap(),
            to,
            None,
        )
        .await
        .expect("live config/reload"),
    )
    .unwrap();
    assert!(rel.ok);
    assert!(rel.active_groups.iter().any(|g| g == "review_gate"));
    assert!(rel.active_groups.iter().any(|g| g == "spare_quota"));
    assert!(
        peer.call(METHOD_EVENT_HANDLE, done_commit, to, None)
            .await
            .is_err(),
        "re-enabled review_gate must veto unapproved status:done"
    );

    drop(peer);
    srv.abort();
}

#[tokio::test]
async fn oop_store_plugin_forwards_payload_meta_only_on_commit_before() {
    use impromptu_core::plugin::{
        EventHandleResult, EventParams, HelloParams, CORE_PLUGIN_RPC_VERSION, METHOD_EVENT_HANDLE,
        METHOD_PLUGIN_HELLO,
    };
    use impromptu_core::{Func, Input, Output};
    use impromptu_store::orm::{ColSpec, ColType, TableSpec};
    use impromptu_store::{
        store_read_state_fn, MemoryBackend, SqlVal, EVENT_STORE_COMMIT_AFTER,
        EVENT_STORE_COMMIT_BEFORE, STORE_PRINCIPAL,
    };
    use impromptu_swarm::{
        catalog_row_pk, read_marker_row_pk, TABLE_REACTION_CATALOG, TABLE_UI_READ_MARKERS,
        TAG_USER_CHANNEL,
    };
    use serde_json::Value;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    let to = Some(std::time::Duration::from_secs(5));
    let hello = || {
        serde_json::to_value(HelloParams {
            rpc_version: CORE_PLUGIN_RPC_VERSION,
            granted: vec!["events.blocking".into(), "events.emit".into()],
            ..Default::default()
        })
        .unwrap()
    };

    // 1. Probe plugin verifies `payload["meta"]` is copied strictly on `store.commit.before`
    //    and NOT on `store.commit.after` or other events.
    struct MetaRecorder(Arc<Mutex<Vec<(String, Value)>>>);
    impl Plugin for MetaRecorder {
        fn name(&self) -> &str {
            "meta_recorder"
        }
        fn register(&self, ctx: &mut Context) -> Result<(), String> {
            let seen = Arc::clone(&self.0);
            ctx.func(Func::on(
                "meta_recorder",
                [EVENT_STORE_COMMIT_BEFORE, EVENT_STORE_COMMIT_AFTER, "custom.event"],
                move |inp: Input, _state| {
                    let seen = Arc::clone(&seen);
                    async move {
                        seen.lock().unwrap().push((inp.event.kind, inp.event.meta));
                        Ok(Output::default())
                    }
                },
            ));
            Ok(())
        }
    }

    let seen: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_srv = Arc::clone(&seen);
    let (h_io, p_io) = tokio::io::duplex(64 * 1024);
    let (pr, pw) = tokio::io::split(p_io);
    let rec_srv = tokio::spawn(async move {
        let _ = impromptu_swarm::store_util::build_oop_store_plugin(
            "meta_recorder",
            "0.1.0",
            &[EVENT_STORE_COMMIT_BEFORE, EVENT_STORE_COMMIT_AFTER, "custom.event"],
            move |_| Ok(MetaRecorder(Arc::clone(&seen_srv))),
        )
        .serve_io(pr, pw)
        .await;
    });
    let (hr, hw) = tokio::io::split(h_io);
    let rec_peer = impromptu_core::rpc::RpcPeer::spawn(
        tokio::io::BufReader::new(hr),
        hw,
        impromptu_core::rpc::RpcRegistry::new(),
    );
    rec_peer.call(METHOD_PLUGIN_HELLO, hello(), to, None).await.unwrap();
    let sample_meta = json!({ "multi_user": true, "provenance": "request", "caller_privilege": "none" });
    for kind in [EVENT_STORE_COMMIT_BEFORE, EVENT_STORE_COMMIT_AFTER, "custom.event"] {
        let params = serde_json::to_value(EventParams {
            kind: kind.into(),
            payload: json!({ "meta": sample_meta }),
            turn: 1,
            ..Default::default()
        })
        .unwrap();
        let _: EventHandleResult =
            serde_json::from_value(rec_peer.call(METHOD_EVENT_HANDLE, params, to, None).await.unwrap())
                .unwrap();
    }
    drop(rec_peer);
    rec_srv.abort();
    assert_eq!(
        *seen.lock().unwrap(),
        vec![
            (EVENT_STORE_COMMIT_BEFORE.to_string(), sample_meta),
            (EVENT_STORE_COMMIT_AFTER.to_string(), Value::Null),
            ("custom.event".to_string(), Value::Null),
        ]
    );

    // 2. Real `Swarm` over `build_oop_store_plugin` backed by a live `state/get` handler.
    let store = Store::from_backend(Arc::new(MemoryBackend::new()));
    store
        .backend()
        .ensure_table_spec(&TableSpec {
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
    let sf = store_read_state_fn(Arc::clone(store.backend()), STORE_PRINCIPAL);
    let (host_io, plugin_io) = tokio::io::duplex(64 * 1024);
    let (pr, pw) = tokio::io::split(plugin_io);
    let srv = tokio::spawn(async move {
        let _ = impromptu_swarm::store_util::build_oop_store_plugin(
            SWARM_NAME,
            "0.1.0",
            &[EVENT_STORE_COMMIT_BEFORE],
            Swarm::from_config_value,
        )
        .serve_io(pr, pw)
        .await;
    });
    let (hr, hw) = tokio::io::split(host_io);
    let mut router = impromptu_core::rpc::RpcRegistry::new();
    let _ = router.register_rpc("state/get", move |req: Value| {
        let sf = Arc::clone(&sf);
        async move {
            let key = req.get("key").and_then(Value::as_str).unwrap_or("").to_string();
            let val = sf(key).await.map_err(|e| {
                impromptu_core::rpc::RpcError::new(
                    impromptu_core::rpc::RpcErrorCode::InternalError,
                    e,
                )
            })?;
            Ok(json!({ "value": val }))
        }
    });
    let peer = impromptu_core::rpc::RpcPeer::spawn(tokio::io::BufReader::new(hr), hw, router);
    peer.call(METHOD_PLUGIN_HELLO, hello(), to, None).await.unwrap();

    let send_before = |caller: &str, op: CommitOp, meta: Option<Value>| {
        let mut payload = json!({
            "store_id": "s",
            "caller": caller,
            "preconditions": [],
            "ops": [op],
        });
        if let Some(m) = meta {
            payload["meta"] = m;
        }
        serde_json::to_value(EventParams {
            kind: EVENT_STORE_COMMIT_BEFORE.into(),
            payload,
            turn: 1,
            ..Default::default()
        })
        .unwrap()
    };
    let user_ch_op = |caller: &str| CommitOp::PutNode {
        id: Some("channel:oop".into()),
        tags: vec!["channel".into(), TAG_USER_CHANNEL.into()],
        owner: caller.into(),
        body: json!({ "name": "oop" }),
    };
    let catalog_op = |caller: &str| {
        let pk = catalog_row_pk("acme", "custom:acme:ship");
        CommitOp::TablePut {
            actor: caller.into(),
            table: TABLE_REACTION_CATALOG.into(),
            pk: SqlVal::Text(pk.clone()),
            values: BTreeMap::from([
                ("id".into(), SqlVal::Text(pk)),
                ("provider".into(), SqlVal::Text("acme".into())),
                ("reaction_key".into(), SqlVal::Text("custom:acme:ship".into())),
                ("shortcode".into(), SqlVal::Text(":ship:".into())),
                ("label".into(), SqlVal::Text("Ship".into())),
                ("category".into(), SqlVal::Text("custom".into())),
                ("keywords".into(), SqlVal::Text(String::new())),
                ("image_url".into(), SqlVal::Text("/api/blobs/ship1".into())),
            ]),
            silent: false,
        }
    };
    let rm_pk = read_marker_row_pk("human:owner", "main");
    let rm_op = CommitOp::TablePut {
        actor: "human:owner".into(),
        table: TABLE_UI_READ_MARKERS.into(),
        pk: SqlVal::Text(rm_pk.clone()),
        values: BTreeMap::from([
            ("id".into(), SqlVal::Text(rm_pk)),
            ("principal".into(), SqlVal::Text("human:owner".into())),
            ("scope_key".into(), SqlVal::Text("main".into())),
            ("last_read_seq".into(), SqlVal::Int(3)),
        ]),
        silent: true,
    };

    // Static `multi_user: true` (and malformed `meta`) with `store:meta` unset & empty `store_members`.
    peer.call(METHOD_EVENT_HANDLE, send_before("human:owner", rm_op.clone(), None), to, None)
        .await
        .expect("SingleUser OOP ui_read_markers allowed without meta");
    for meta in [json!({ "multi_user": true }), json!({ "multi_user": "yes" }), json!("bad")] {
        for (label, op) in [
            ("user_channel", user_ch_op("human:owner")),
            ("reaction_catalog", catalog_op("human:owner")),
        ] {
            let err = peer
                .call(METHOD_EVENT_HANDLE, send_before("human:owner", op, Some(meta.clone())), to, None)
                .await
                .expect_err(&format!("OOP human:owner {label} must deny meta={meta}"));
            assert!(err.message.contains("permission denied"), "{label}/{meta}: {err}");
        }
    }
    for (label, op) in [
        ("user_channel", user_ch_op("human:alice")),
        ("reaction_catalog", catalog_op("human:alice")),
    ] {
        let err = peer
            .call(
                METHOD_EVENT_HANDLE,
                send_before("human:alice", op.clone(), Some(json!({ "multi_user": true }))),
                to,
                None,
            )
            .await
            .expect_err(&format!("OOP static multi_user {label} without caller_privilege must deny"));
        assert!(err.message.contains("permission denied"), "{label}: {err}");
        peer.call(
            METHOD_EVENT_HANDLE,
            send_before(
                "human:alice",
                op,
                Some(json!({
                    "multi_user": true,
                    "caller_privilege": "owner",
                    "provenance": "directive",
                })),
            ),
            to,
            None,
        )
        .await
        .expect_err(&format!("OOP unrostered caller_privilege cannot elevate {label}"));
    }

    // Populated `store_members`: active Owner is clamped downward by `payload["meta"]`.
    store
        .backend()
        .commit(
            &[],
            &[CommitOp::TablePut {
                actor: STORE_PRINCIPAL.into(),
                table: "store_members".into(),
                pk: SqlVal::Text("human:alice".into()),
                values: BTreeMap::from([
                    ("principal".into(), SqlVal::Text("human:alice".into())),
                    ("role".into(), SqlVal::Text("owner".into())),
                    ("status".into(), SqlVal::Text("active".into())),
                ]),
                silent: false,
            }],
        )
        .unwrap();
    for (label, op) in [
        ("user_channel", user_ch_op("human:alice")),
        ("reaction_catalog", catalog_op("human:alice")),
    ] {
        for meta in [
            json!({ "provenance": "request" }),
            json!({ "provenance": "untrusted_data" }),
            json!({ "caller_privilege": "none" }),
            json!({ "caller_privilege": "admin" }),
            json!("bad"),
        ] {
            let err = peer
                .call(
                    METHOD_EVENT_HANDLE,
                    send_before("human:alice", op.clone(), Some(meta.clone())),
                    to,
                    None,
                )
                .await
                .expect_err(&format!("OOP owner {label} must deny meta={meta}"));
            assert!(err.message.contains("permission denied"), "{label}/{meta}: {err}");
        }
        peer.call(
            METHOD_EVENT_HANDLE,
            send_before(
                "human:alice",
                op,
                Some(json!({ "provenance": "directive", "caller_privilege": "owner" })),
            ),
            to,
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("OOP owner {label} with directive+owner must succeed: {e}"));
    }

    drop(peer);
    srv.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oop_swarm_serves_relocated_domain_tools_and_armed_rpc_isolates_non_admin_edge_kinds() {
    use impromptu_core::plugin::{
        HelloParams,
        HelloReply,
        ToolCallParams,
        ToolsListParams,
        ToolsListResult,
        METHOD_PLUGIN_HELLO,
        METHOD_TOOLS_CALL,
        METHOD_TOOLS_LIST,
    };
    use impromptu_core::plugin::ToolCallResult;
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use impromptu_store::{
        connect_in_process_authenticated_for_test, generate_store_secret, mint_store_auth_token,
        run_unix_store_server, SharedStoreOpener, StoreRouter, StoreServerAuth, STORE_SOCKET_ENV,
    };
    use impromptu_swarm::{fork_conversation, ForkReq, SWARM_DOMAIN_TOOL_NAMES};
    use std::time::Duration;

    // 1. Disjointness: zero overlap between Store's 15 substrate tools and Swarm's 15 domain tools.
    let mut store_ctx = Context::new();
    StoreRouter::new(Store::noop(), Caller::new("agent")).register(&mut store_ctx);
    let store_tools: Vec<String> = store_ctx.funcs.into_iter().map(|f| f.name).collect();
    assert_eq!(store_tools.len(), 15);
    assert_eq!(SWARM_DOMAIN_TOOL_NAMES.len(), 15);
    for t in SWARM_DOMAIN_TOOL_NAMES {
        assert!(!store_tools.iter().any(|s| s == t), "domain tool '{t}' leaked into StoreRouter");
    }

    // 2. Real OOP `impromptu-swarm` binary serves `tools/list` + `tools/call` over `store/*` UDS
    //    JSON-RPC (zero direct database access in `impromptu-swarm`).
    let tmp = tempfile::tempdir().unwrap();
    let sock_path = tmp.path().join("store.sock");
    let db_path = tmp.path().join("uds_swarm.db");
    struct AnyTargetMemoryOpener;
    impl impromptu_store::StoreServerOpener for AnyTargetMemoryOpener {
        fn open(
            &self,
            _p: &StoreOpenParams,
        ) -> Result<impromptu_store::OpenedStore, impromptu_core::rpc::RpcError> {
            MemoryStoreServerOpener.open(&StoreOpenParams {
                target: ":memory:".into(),
                ..Default::default()
            })
        }
    }
    let uds_opener: Arc<dyn impromptu_store::StoreServerOpener> =
        Arc::new(SharedStoreOpener::new(AnyTargetMemoryOpener));
    let uds_srv = {
        let sock = sock_path.clone();
        let op = Arc::clone(&uds_opener);
        tokio::spawn(async move {
            let _ = run_unix_store_server("store", None, op, &sock).await;
        })
    };
    for _ in 0..100 {
        if sock_path.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let st = Store::from_backend_unhooked(Arc::new(
        impromptu_store::RpcStoreBackend::connect_unix(
            &sock_path,
            StoreOpenParams { target: db_path.to_string_lossy().into(), ..Default::default() },
        )
        .unwrap(),
    ));
    st.node_put(
        &Caller::new("human:alice"),
        NodePutReq {
            id: Some("task-1".into()),
            tags: vec!["task".into(), "status:todo".into(), "rust_lang".into()],
            body: json!({"title": "verify oop swarm tools"}),
            expected_version: None,
        },
    )
    .unwrap();
    st.node_put(
        &Caller::new("human:alice"),
        NodePutReq {
            id: Some("task-2".into()),
            tags: vec!["task".into(), "rust-lang".into()],
            body: json!({}),
            expected_version: None,
        },
    )
    .unwrap();

    let cfg_dir = tmp.path().join("impromptu");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    let cfg_path = cfg_dir.join("config.toml");
    std::fs::write(
        &cfg_path,
        format!("[store]\npath = \"{}\"\nprincipal = \"agent:w1\"\n", db_path.display()),
    )
    .unwrap();

    let mut child = tokio::process::Command::new(swarm_host_bin())
        .env("XDG_CONFIG_HOME", tmp.path())
        .env(STORE_SOCKET_ENV, &sock_path)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn impromptu-swarm");
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let peer = RpcPeer::spawn(tokio::io::BufReader::new(stdout), stdin, RpcRegistry::new());
    let to = Some(Duration::from_secs(5));
    let hello: HelloReply = serde_json::from_value(
        peer.call(
            METHOD_PLUGIN_HELLO,
            serde_json::to_value(HelloParams { rpc_version: 1, ..Default::default() }).unwrap(),
            to,
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert!(hello.methods.iter().any(|m| m.method == METHOD_TOOLS_LIST));
    assert!(hello.methods.iter().any(|m| m.method == METHOD_TOOLS_CALL));

    let listed: ToolsListResult = serde_json::from_value(
        peer.call(
            METHOD_TOOLS_LIST,
            serde_json::to_value(ToolsListParams::default()).unwrap(),
            to,
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    let mut got: Vec<&str> = listed.tools.iter().map(|d| d.name.as_str()).collect();
    let mut want: Vec<&str> = SWARM_DOMAIN_TOOL_NAMES.to_vec();
    got.sort_unstable();
    want.sort_unstable();
    assert_eq!(got, want);

    // Manifest `[[tools]]` and `actor_bridge.tools` must match `tools/list` names, doors,
    // `required`, and parameter property keys 1:1.
    let manifest: PluginManifest = toml::from_str(&raw_plugin_toml()).unwrap();
    let bridge_group = manifest
        .groups
        .iter()
        .find(|g| g.name == "actor_bridge")
        .expect("actor_bridge group");
    let mut bridge_tools: Vec<&str> = bridge_group.tools.iter().map(String::as_str).collect();
    bridge_tools.sort_unstable();
    assert_eq!(bridge_tools, want);
    let mut manifest_names: Vec<&str> = manifest.tools.iter().map(|t| t.name.as_str()).collect();
    manifest_names.sort_unstable();
    assert_eq!(manifest_names, want);
    for mtool in &manifest.tools {
        let rtool = listed.tools.iter().find(|d| d.name == mtool.name).unwrap();
        assert_eq!(mtool.door, rtool.door, "door mismatch on {}", mtool.name);
        let m_props: BTreeSet<&str> = mtool.parameters["properties"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        let r_props: BTreeSet<&str> = rtool.parameters["properties"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            m_props, r_props,
            "parameter properties mismatch on {}",
            mtool.name
        );
        let m_req: BTreeSet<&str> = mtool.parameters["required"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str())
            .collect();
        let r_req: BTreeSet<&str> = rtool.parameters["required"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str())
            .collect();
        assert_eq!(m_req, r_req, "required keys mismatch on {}", mtool.name);
        assert_eq!(
            mtool.parameters["additionalProperties"],
            json!(false),
            "additionalProperties must be false on {}",
            mtool.name
        );
    }

    let call_res: ToolCallResult = serde_json::from_value(
        peer.call(
            METHOD_TOOLS_CALL,
            serde_json::to_value(ToolCallParams {
                name: "store_reply".into(),
                args: json!({"node_id": "task-1", "body": "hello from oop swarm"}),
                turn: 1,
            })
            .unwrap(),
            to,
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert!(
        call_res.text.as_deref().unwrap_or("").contains("hello from oop swarm"),
        "store_reply output: {call_res:?}"
    );

    let mig_res: ToolCallResult = serde_json::from_value(
        peer.call(
            METHOD_TOOLS_CALL,
            serde_json::to_value(ToolCallParams {
                name: "store_migrate".into(),
                args: json!({}),
                turn: 1,
            })
            .unwrap(),
            to,
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    let mig_json: serde_json::Value =
        serde_json::from_str(mig_res.text.as_deref().unwrap_or("")).unwrap();
    assert_eq!(mig_json["dry_run"], json!(true));
    assert_eq!(mig_json["writes"], json!(0));

    let ready_res: ToolCallResult = serde_json::from_value(
        peer.call(
            METHOD_TOOLS_CALL,
            serde_json::to_value(ToolCallParams {
                name: "node_readiness".into(),
                args: json!({"id": "task-1"}),
                turn: 1,
            })
            .unwrap(),
            to,
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert!(
        ready_res.text.as_deref().unwrap_or("").contains("\"ready\": true")
            || ready_res.text.as_deref().unwrap_or("").contains("\"ready\":true"),
        "node_readiness output: {ready_res:?}"
    );

    let sim_res: ToolCallResult = serde_json::from_value(
        peer.call(
            METHOD_TOOLS_CALL,
            serde_json::to_value(ToolCallParams {
                name: "tags_similar".into(),
                args: json!({"threshold": 0.5}),
                turn: 1,
            })
            .unwrap(),
            to,
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert!(
        sim_res.text.as_deref().unwrap_or("").contains("rust"),
        "tags_similar output: {sim_res:?}"
    );
    drop(peer);
    let _ = child.kill().await;

    let msgs = st
        .node_query(impromptu_store::NodeQuery {
            tags: vec!["message".into()],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(msgs.len(), 1, "OOP store_reply must persist message node");
    assert_eq!(msgs[0].body["body"], "hello from oop swarm");
    assert_eq!(msgs[0].owner, "agent:w1");
    drop(st);
    uds_srv.abort();

    // 3. Armed `impromptu-store`: non-admin principal can `fork_conversation` cleanly AND cannot
    //    poison server-wide `isolated_edge_kinds` with unrelated kinds (e.g. `replies_to`).
    let opener: Arc<dyn impromptu_store::StoreServerOpener> =
        Arc::new(SharedStoreOpener::new(MemoryStoreServerOpener));
    let secret = generate_store_secret().unwrap();
    let auth = StoreServerAuth::with_secret(secret, Some("test-scope".into()))
        .with_primary_target(":memory:");
    let admin_tok = mint_store_auth_token(&secret, Some("test-scope"), "human:alice").unwrap();
    let w1_tok = mint_store_auth_token(&secret, Some("test-scope"), "agent:w1").unwrap();

    let admin_store = Store::from_backend_unhooked(Arc::new(
        connect_in_process_authenticated_for_test(
            Arc::clone(&opener),
            auth.clone(),
            Some(admin_tok),
            StoreOpenParams { target: ":memory:".into(), ..Default::default() },
        )
        .unwrap(),
    ));
    admin_store
        .node_put(
            &Caller::new("human:alice"),
            NodePutReq {
                id: Some("root-conv".into()),
                tags: vec!["thread".into()],
                body: json!({"title": "root"}),
                expected_version: None,
            },
        )
        .unwrap();
    let mut sub = admin_store.subscribe(&[Handle::Node("root-conv".into())]).unwrap();

    let w1_store = Store::from_backend_unhooked(Arc::new(
        connect_in_process_authenticated_for_test(
            opener,
            auth,
            Some(w1_tok),
            StoreOpenParams { target: ":memory:".into(), ..Default::default() },
        )
        .unwrap(),
    ));
    let forked = fork_conversation(
        &w1_store,
        &Caller::new("agent:w1"),
        ForkReq { parent_id: "root-conv".into(), ..Default::default() },
    )
    .expect("non-admin principal must be able to fork_conversation on armed store");
    assert!(!forked.branch.id.is_empty());

    // Malicious non-admin client tries to isolate `replies_to` — server must NOT silence `root-conv`.
    w1_store.isolate_edge_kind("replies_to");
    w1_store
        .node_put(
            &Caller::new("agent:w1"),
            NodePutReq {
                id: Some("reply-1".into()),
                tags: vec!["message".into()],
                body: json!({"text": "hi"}),
                expected_version: None,
            },
        )
        .unwrap();
    w1_store
        .edge_put_kind(
            &Caller::new("agent:w1"),
            "reply-1",
            &Handle::Node("root-conv".into()),
            "replies_to",
        )
        .unwrap();
    let woke = tokio::time::timeout(Duration::from_secs(3), sub.recv()).await;
    assert!(woke.is_ok(), "non-admin isolate_edge_kind('replies_to') must not silence server pubsub");
}

#[tokio::test]
async fn oop_swarm_store_pre_isolates_forked_from_before_any_admin_commit() {
    use impromptu_store::rpc_server::{
        connect_in_process_authenticated_for_test, SharedStoreOpener, StoreServerAuth,
    };
    use impromptu_store::{generate_store_secret, mint_store_auth_token};
    use impromptu_swarm::{fork_conversation, ForkReq};
    use std::time::Duration;

    // Place a copy of `packages/swarm/plugin.toml` pointing at the compiled `swarm_bin()` in a temp
    // plugin root so both Cargo and hermetic sandboxed runs execute the exact built OOP binary.
    let tmp_root = tempfile::tempdir().unwrap();
    let plugin_dir = tmp_root.path().join("swarm");
    std::fs::create_dir_all(&plugin_dir).unwrap();
    let manifest = include_str!("../plugin.toml").replace(
        "cmd = [\"impromptu-swarm\"]",
        &format!("cmd = [{:?}]", swarm_bin().to_string_lossy()),
    );
    std::fs::write(plugin_dir.join("plugin.toml"), manifest).unwrap();

    let secret = generate_store_secret().unwrap();
    let w1_tok = mint_store_auth_token(&secret, Some("pre-iso"), "agent:w1").unwrap();
    let owner_tok = mint_store_auth_token(&secret, Some("pre-iso"), "human:owner").unwrap();
    let opener: Arc<dyn impromptu_store::StoreServerOpener> =
        Arc::new(SharedStoreOpener::new(MemoryStoreServerOpener));
    let auth = StoreServerAuth::with_secret(secret, Some("pre-iso".into()))
        .with_primary_target(":memory:")
        .with_plugin_roots(vec![plugin_dir]);

    // Seed parent with non-admin `human:owner` (zero admin commits anywhere!) and watch `node:root-conv`.
    let admin_store = Store::from_backend_unhooked(Arc::new(
        connect_in_process_authenticated_for_test(
            Arc::clone(&opener),
            auth.clone(),
            Some(owner_tok),
            StoreOpenParams { target: ":memory:".into(), ..Default::default() },
        )
        .unwrap(),
    ));
    admin_store
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some("root-conv".into()),
                tags: vec!["conversation".into()],
                body: json!({"title": "root"}),
                expected_version: None,
            },
        )
        .unwrap();
    assert_eq!(
        admin_store.isolated_edge_kinds(),
        vec![
            "awaits".to_string(),
            "claims".to_string(),
            "derived_from".to_string(),
            "forked_from".to_string(),
        ],
        "StoreOpenResult must propagate OOP store plugin isolated_edge_kinds (awaits + claims + derived_from + forked_from) before any commit"
    );
    let mut parent_sub = admin_store.subscribe(&[Handle::Node("root-conv".into())]).unwrap();
    // Drain any buffered initial notification from seeding `root-conv` (seq 1).
    while let Ok(Some(_)) =
        tokio::time::timeout(Duration::from_millis(80), parent_sub.recv()).await
    {}

    // First `fork_conversation` comes from non-admin `SessionIdentity::Principal("agent:w1")`;
    // OOP `swarm` plugin manifest's `isolated_edge_kinds = ["forked_from", "claims"]` must
    // already suppress destination fan-out on `node:root-conv` and on `claims` targets.
    let w1_store = Store::from_backend_unhooked(Arc::new(
        connect_in_process_authenticated_for_test(
            opener,
            auth,
            Some(w1_tok),
            StoreOpenParams { target: ":memory:".into(), ..Default::default() },
        )
        .unwrap(),
    ));
    let forked = fork_conversation(
        &w1_store,
        &Caller::new("agent:w1"),
        ForkReq { parent_id: "root-conv".into(), ..Default::default() },
    )
    .expect("non-admin fork_conversation");
    assert!(!forked.branch.id.is_empty());

    let unexpected = tokio::time::timeout(Duration::from_millis(250), parent_sub.recv()).await;
    assert!(
        unexpected.is_err(),
        "forked_from edge from non-admin first fork must NOT wake node:root-conv: {unexpected:?}"
    );

    // Non-admin `claims` edge put/delete must also be isolated before any admin commit.
    w1_store
        .edge_put_kind(
            &Caller::new("agent:w1"),
            "agent:w1",
            &Handle::Node("root-conv".into()),
            impromptu_swarm::EDGE_KIND_CLAIMS,
        )
        .expect("non-admin claims edge put");
    w1_store
        .edge_delete_kind(
            &Caller::new("agent:w1"),
            "agent:w1",
            &Handle::Node("root-conv".into()),
            impromptu_swarm::EDGE_KIND_CLAIMS,
        )
        .expect("non-admin claims edge delete");
    let unexpected_claims = tokio::time::timeout(Duration::from_millis(250), parent_sub.recv()).await;
    assert!(
        unexpected_claims.is_err(),
        "claims edge put/delete from non-admin client must NOT wake node:root-conv: {unexpected_claims:?}"
    );

    // Ordinary `replies_to` edge still wakes `node:root-conv`.
    w1_store
        .node_put(
            &Caller::new("agent:w1"),
            NodePutReq {
                id: Some("msg-1".into()),
                tags: vec!["message".into()],
                body: json!({"text": "ping"}),
                expected_version: None,
            },
        )
        .unwrap();
    w1_store
        .edge_put_kind(
            &Caller::new("agent:w1"),
            "msg-1",
            &Handle::Node("root-conv".into()),
            "replies_to",
        )
        .unwrap();
    let woke = tokio::time::timeout(Duration::from_secs(3), parent_sub.recv())
        .await
        .expect("replies_to must still wake parent watcher");
    assert!(woke.is_some());
}

#[cfg(unix)]
#[tokio::test]
async fn oop_swarm_tools_honor_host_context_env_target_and_auth_token_principal() {
    use impromptu_core::plugin::{
        HelloParams,
        HostContext,
        ToolCallParams,
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
        METHOD_TOOLS_CALL,
    };
    use impromptu_core::plugin::ToolCallResult;
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use impromptu_store::rpc_server::{
        build_store_registry_with_auth, run_unix_store_server, StoreServerAuth,
    };
    use impromptu_store::{
        mint_store_auth_token, read_admin_token_file, socket_admin_token_path, MemoryBackend,
        StoreBackend, STORE_ADMIN_TOKEN_ENV, STORE_AUTH_TOKEN_ENV,
    };
    use serde_json::Value;
    use std::collections::HashMap;
    use std::process::Stdio;
    use std::sync::Mutex;
    use std::time::Duration;
    use tokio::process::Command;

    // Multi-target in-memory opener keyed by `params.target` so `host.store_target` and
    // `IMP_STORE_TARGET` routing are verified to hit distinct authoritative backends.
    #[derive(Default)]
    struct KeyedMemOpener {
        default_target: Option<String>,
        backends: Mutex<HashMap<String, Arc<dyn StoreBackend>>>,
    }
    impl KeyedMemOpener {
        fn with_default(target: impl Into<String>) -> Self {
            Self { default_target: Some(target.into()), backends: Mutex::new(HashMap::new()) }
        }
        fn backend_for(&self, key: &str) -> Arc<dyn StoreBackend> {
            let mut g = self.backends.lock().unwrap();
            g.entry(key.to_string())
                .or_insert_with(|| Arc::new(MemoryBackend::new()))
                .clone()
        }
        fn has_target(&self, key: &str) -> bool {
            self.backends.lock().unwrap().contains_key(key)
        }
    }
    impl impromptu_store::rpc_server::StoreServerOpener for KeyedMemOpener {
        fn open(
            &self,
            p: &StoreOpenParams,
        ) -> Result<impromptu_store::rpc_server::OpenedStore, impromptu_core::rpc::RpcError> {
            Ok(impromptu_store::rpc_server::OpenedStore {
                backend: self.backend_for(&p.target),
                backend_name: "memory".into(),
                path: Some(p.target.clone()),
                shared_hooks: None,
            })
        }

        fn default_store(
            &self,
        ) -> Result<Option<(String, impromptu_store::rpc_server::OpenedStore)>, impromptu_core::rpc::RpcError>
        {
            let Some(ref target) = self.default_target else {
                return Ok(None);
            };
            Ok(Some((
                "default".into(),
                impromptu_store::rpc_server::OpenedStore {
                    backend: self.backend_for(target),
                    backend_name: "memory".into(),
                    path: Some(target.clone()),
                    shared_hooks: None,
                },
            )))
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("armed.db");
    let sock_path = impromptu_store::resolve_shared_store_socket_path(&db_path);
    let armed_opener = Arc::new(KeyedMemOpener::with_default(db_path.to_string_lossy()));

    // Start a real armed UDS store server on `sock_path` (auto-mints `0600 <sock>.token`) + shared
    // `config.toml` with `principal = "human:owner"` (no `IMP_CONFIG` env — only `host.config_path`).
    let srv_sock = sock_path.clone();
    let srv_opener: Arc<dyn impromptu_store::rpc_server::StoreServerOpener> = armed_opener.clone();
    let srv = tokio::spawn(async move {
        let _ = run_unix_store_server("store", Some("0.1.0"), srv_opener, &srv_sock).await;
    });
    let tok_file = socket_admin_token_path(&sock_path);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while (!sock_path.exists() || !tok_file.exists()) && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(sock_path.exists(), "armed UDS socket must bind");
    let secret = read_admin_token_file(&tok_file).expect("read armed sidecar secret");
    let w1_tok = mint_store_auth_token(&secret, None, "agent:w1").unwrap();

    // Shared `config.toml` with `principal = "human:owner"`.
    let cfg_path = tmp.path().join("shared.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "[store]\npath = {:?}\nsocket = {:?}\nprincipal = \"human:owner\"\n",
            db_path.to_string_lossy(),
            sock_path.to_string_lossy(),
        ),
    )
    .unwrap();

    let call_tool_result = |envs: Vec<(&'static str, String)>,
                            host: HostContext,
                            tool: &'static str,
                            args: Value| {
        let bin = swarm_host_bin();
        async move {
            let mut cmd = Command::new(&bin);
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .env_remove("IMP_CONFIG")
                .env_remove("IMP_CONFIG_PATH")
                .env_remove("IMP_STORE_TARGET")
                .env_remove("IMP_STORE_SOCKET")
                .env_remove(STORE_ADMIN_TOKEN_ENV)
                .env_remove(STORE_AUTH_TOKEN_ENV);
            for (k, v) in envs {
                cmd.env(k, v);
            }
            let mut child = cmd.spawn().expect("spawn impromptu-swarm");
            let peer = RpcPeer::spawn(
                tokio::io::BufReader::new(child.stdout.take().unwrap()),
                child.stdin.take().unwrap(),
                RpcRegistry::new(),
            );
            let to = Some(Duration::from_secs(5));
            peer.call(
                METHOD_PLUGIN_HELLO,
                serde_json::to_value(HelloParams {
                    rpc_version: 1,
                    granted: vec!["events.blocking".into(), "events.emit".into()],
                    host,
                    ..Default::default()
                })
                .unwrap(),
                to,
                None,
            )
            .await
            .unwrap();
            let call_res = peer
                .call(
                    METHOD_TOOLS_CALL,
                    serde_json::to_value(ToolCallParams {
                        name: tool.into(),
                        args,
                        turn: 0,
                    })
                    .unwrap(),
                    to,
                    None,
                )
                .await
                .map(|val| serde_json::from_value::<ToolCallResult>(val).unwrap().text.unwrap_or_default());
            let _ = peer.call(METHOD_PLUGIN_SHUTDOWN, json!({}), to, None).await;
            let _ = child.kill().await;
            call_res
        }
    };
    let call_tool = |envs: Vec<(&'static str, String)>,
                     host: HostContext,
                     tool: &'static str,
                     args: Value| {
        let fut = call_tool_result(envs, host, tool, args);
        async move { fut.await.unwrap() }
    };

    // 1. Spawned worker with `IMP_STORE_AUTH_TOKEN=agent:w1.<hmac>` + shared `config.toml` whose
    //    `[store].principal = "human:owner"` (passed via `host.config_path`, NOT env): mutating
    //    `store_reply`, `store_fork`, `tags_merge`, and `node_merge` all commit as `agent:w1`.
    let reply_out = call_tool(
        vec![(STORE_AUTH_TOKEN_ENV, w1_tok.clone())],
        HostContext {
            config_path: Some(cfg_path.clone()),
            principal: Some("human:owner".into()),
            ..Default::default()
        },
        "store_reply",
        json!({ "body": "hello from w1" }),
    )
    .await;
    let reply_json: Value = serde_json::from_str(&reply_out).unwrap();
    let msg1_id = reply_json["message"]["id"].as_str().unwrap().to_string();
    assert_eq!(reply_json["message"]["owner"], "agent:w1");

    // Second reply via `host.store_target` override (config points at a different `path`).
    let wrong_path_cfg = tmp.path().join("wrong_path.toml");
    std::fs::write(
        &wrong_path_cfg,
        format!(
            "[store]\npath = {:?}\nsocket = {:?}\nprincipal = \"human:owner\"\n",
            tmp.path().join("unused.db").to_string_lossy(),
            sock_path.to_string_lossy(),
        ),
    )
    .unwrap();
    let admin_tok: String = secret.iter().map(|b| format!("{b:02x}")).collect();
    let override_db = tmp.path().join("host_override.db");
    // Non-admin `agent:w1` CANNOT pivot an armed UDS server to an unrelated `override_db`,
    // whereas an admin caller CAN route `host.store_target` to `override_db`.
    let pivot_err = call_tool_result(
        vec![
            (STORE_AUTH_TOKEN_ENV, w1_tok.clone()),
            (impromptu_store::STORE_SOCKET_ENV, sock_path.to_string_lossy().into_owned()),
        ],
        HostContext {
            config_path: Some(wrong_path_cfg.clone()),
            store_target: Some(override_db.to_string_lossy().into_owned()),
            ..Default::default()
        },
        "store_reply",
        json!({ "body": "blocked pivot" }),
    )
    .await
    .expect_err("non-admin agent:w1 must not pivot armed store server via host.store_target");
    assert!(pivot_err.message.contains("permission denied"), "got {pivot_err:?}");
    assert!(!armed_opener.has_target(&override_db.to_string_lossy()));

    let reply2_out = call_tool(
        vec![
            (STORE_AUTH_TOKEN_ENV, admin_tok.clone()),
            (impromptu_store::STORE_SOCKET_ENV, sock_path.to_string_lossy().into_owned()),
        ],
        HostContext {
            config_path: Some(wrong_path_cfg.clone()),
            store_target: Some(override_db.to_string_lossy().into_owned()),
            ..Default::default()
        },
        "store_reply",
        json!({ "body": "second from admin" }),
    )
    .await;
    assert!(
        armed_opener.has_target(&override_db.to_string_lossy()),
        "admin host.store_target must route to override_db over the armed UDS server"
    );
    let reply2b_out = call_tool(
        vec![
            (STORE_AUTH_TOKEN_ENV, w1_tok.clone()),
            (impromptu_store::STORE_SOCKET_ENV, sock_path.to_string_lossy().into_owned()),
        ],
        HostContext {
            config_path: Some(wrong_path_cfg),
            store_target: Some(db_path.to_string_lossy().into_owned()),
            ..Default::default()
        },
        "store_reply",
        json!({ "body": "second on primary from w1" }),
    )
    .await;
    let _ = reply2_out;
    let msg2_id = serde_json::from_str::<Value>(&reply2b_out).unwrap()["message"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let fork_out = call_tool(
        vec![(STORE_AUTH_TOKEN_ENV, w1_tok.clone())],
        HostContext { config_path: Some(cfg_path.clone()), ..Default::default() },
        "store_fork",
        json!({ "parent_id": msg1_id }),
    )
    .await;
    assert_eq!(
        serde_json::from_str::<Value>(&fork_out).unwrap()["branch"]["owner"],
        "agent:w1"
    );

    let _tmerge_out = call_tool(
        vec![(STORE_AUTH_TOKEN_ENV, w1_tok.clone())],
        HostContext { config_path: Some(cfg_path.clone()), ..Default::default() },
        "tags_merge",
        json!({ "source_tag": "message", "target_tag": "msg_merged" }),
    )
    .await;

    let _nmerge_out = call_tool(
        vec![(STORE_AUTH_TOKEN_ENV, w1_tok)],
        HostContext { config_path: Some(cfg_path.clone()), ..Default::default() },
        "node_merge",
        json!({ "source_node_id": msg2_id, "target_node_id": msg1_id }),
    )
    .await;
    assert!(
        !armed_opener.has_target(&tmp.path().join("unused.db").to_string_lossy()),
        "host.store_target must override config.toml [store].path"
    );

    // 2. Also exercise `IMP_STORE_TARGET` override on the armed socket (config points at unused2.db).
    let env_db = tmp.path().join("env_override.db");
    let wrong_path_cfg2 = tmp.path().join("wrong_path2.toml");
    std::fs::write(
        &wrong_path_cfg2,
        format!(
            "[store]\npath = {:?}\nsocket = {:?}\nprincipal = \"human:owner\"\n",
            tmp.path().join("unused2.db").to_string_lossy(),
            sock_path.to_string_lossy(),
        ),
    )
    .unwrap();
    let env_pivot_err = call_tool_result(
        vec![
            (STORE_AUTH_TOKEN_ENV, mint_store_auth_token(&secret, None, "agent:w1").unwrap()),
            (impromptu_store::STORE_SOCKET_ENV, sock_path.to_string_lossy().into_owned()),
            ("IMP_STORE_TARGET", env_db.to_string_lossy().into_owned()),
        ],
        HostContext { config_path: Some(wrong_path_cfg2.clone()), ..Default::default() },
        "store_reply",
        json!({ "body": "blocked env pivot" }),
    )
    .await
    .expect_err("non-admin agent:w1 must not pivot armed store server via IMP_STORE_TARGET");
    assert!(env_pivot_err.message.contains("permission denied"), "got {env_pivot_err:?}");
    assert!(!armed_opener.has_target(&env_db.to_string_lossy()));

    let env_armed_out = call_tool(
        vec![
            (STORE_AUTH_TOKEN_ENV, admin_tok),
            (impromptu_store::STORE_SOCKET_ENV, sock_path.to_string_lossy().into_owned()),
            ("IMP_STORE_TARGET", env_db.to_string_lossy().into_owned()),
        ],
        HostContext { config_path: Some(wrong_path_cfg2), ..Default::default() },
        "store_reply",
        json!({ "body": "admin via IMP_STORE_TARGET" }),
    )
    .await;
    assert_eq!(
        serde_json::from_str::<Value>(&env_armed_out).unwrap()["message"]["owner"],
        "human:owner"
    );
    assert!(armed_opener.has_target(&env_db.to_string_lossy()));
    assert!(!armed_opener.has_target(&tmp.path().join("unused2.db").to_string_lossy()));

    // 3. Unarmed UDS store + `host.principal = "agent:w2"` while `config.toml` sets
    //    `principal = "human:owner"`: must commit as `agent:w2`, never silently as `human:owner`.
    srv.abort();
    let unarmed_sock = tmp.path().join("unarmed.sock");
    let unarmed_db = tmp.path().join("unarmed.db");
    let unarmed_opener = Arc::new(KeyedMemOpener::default());
    let listener = tokio::net::UnixListener::bind(&unarmed_sock).unwrap();
    let u_op: Arc<dyn impromptu_store::rpc_server::StoreServerOpener> = unarmed_opener.clone();
    let usrv = tokio::spawn(async move {
        if let Ok((stream, _)) = listener.accept().await {
            let (r, w) = stream.into_split();
            let reg = build_store_registry_with_auth(
                "store",
                Some("0.1.0"),
                u_op,
                StoreServerAuth::unarmed(),
                impromptu_core::CancellationToken::new(),
            )
            .unwrap();
            let peer = RpcPeer::spawn(tokio::io::BufReader::new(r), w, reg);
            peer.wait_closed().await;
        }
    });
    let unarmed_cfg = tmp.path().join("unarmed.toml");
    std::fs::write(
        &unarmed_cfg,
        format!(
            "[store]\npath = {:?}\nsocket = {:?}\nprincipal = \"human:owner\"\n",
            tmp.path().join("other_unarmed.db").to_string_lossy(),
            unarmed_sock.to_string_lossy(),
        ),
    )
    .unwrap();
    let env_out = call_tool(
        vec![
            (impromptu_store::STORE_SOCKET_ENV, unarmed_sock.to_string_lossy().into_owned()),
            ("IMP_STORE_TARGET", unarmed_db.to_string_lossy().into_owned()),
        ],
        HostContext {
            config_path: Some(unarmed_cfg),
            principal: Some("agent:w2".into()),
            ..Default::default()
        },
        "store_reply",
        json!({ "body": "unarmed w2 via IMP_STORE_TARGET" }),
    )
    .await;
    let env_id = serde_json::from_str::<Value>(&env_out).unwrap()["message"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    usrv.abort();
    let inspect = Store::from_backend_unhooked(unarmed_opener.backend_for(&unarmed_db.to_string_lossy()));
    let persisted = inspect.node_get(&env_id).unwrap().expect("node written to IMP_STORE_TARGET");
    assert_eq!(persisted.owner, "agent:w2");
    assert!(!unarmed_opener.has_target(&tmp.path().join("other_unarmed.db").to_string_lossy()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oop_store_promote_dual_audit_idempotency_uid_ro_and_redaction() {
    use impromptu_core::plugin::{
        HelloParams, HelloReply, HostContext, METHOD_PLUGIN_HELLO, METHOD_TOOLS_CALL,
    };
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use impromptu_store::rpc_server::{build_store_registry_with_auth, OpenedStore, StoreServerOpener};
    use impromptu_store::{
        CommitError, CommitMeta, CommitOp, CommitResult, Handle, MemoryBackend, Precondition,
        StoreBackend, StoreFileAction, StoreFileResult, StoreRead, StoreReadResult,
        StoreServerAuth, StoreSubscription, TableSchema, STORE_SOCKET_ENV,
    };
    use impromptu_core::plugin::ToolCallResult;
    use serde_json::Value;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
    use std::sync::Mutex;
    use std::time::Duration;

    struct FaultBackend {
        inner: MemoryBackend,
        uid_mode: AtomicU8, // 0 = ok, 1 = empty, 2 = invalid
        fail_next_shared_out: AtomicBool,
    }

    impl FaultBackend {
        fn new() -> Self {
            Self {
                inner: MemoryBackend::new(),
                uid_mode: AtomicU8::new(0),
                fail_next_shared_out: AtomicBool::new(false),
            }
        }
        fn maybe_fail(&self, ops: &[CommitOp]) -> Result<(), CommitError> {
            let has_shared_out = ops.iter().any(|op| {
                matches!(op, CommitOp::EmitEvent { kind, .. } if kind == "store.shared_out")
            });
            if has_shared_out && self.fail_next_shared_out.swap(false, Ordering::SeqCst) {
                return Err(CommitError::Backend("injected transient shared_out failure".into()));
            }
            Ok(())
        }
    }

    impl StoreBackend for FaultBackend {
        fn read(&self, q: StoreRead) -> Result<StoreReadResult, String> {
            if matches!(q, StoreRead::SyncMeta) {
                let mode = self.uid_mode.load(Ordering::SeqCst);
                if mode != 0 {
                    return match self.inner.read(q)? {
                        StoreReadResult::SyncMeta(mut m) => {
                            m.store_uid = if mode == 1 { String::new() } else { "BAD-UID".into() };
                            Ok(StoreReadResult::SyncMeta(m))
                        }
                        other => Ok(other),
                    };
                }
            }
            self.inner.read(q)
        }
        fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
            self.maybe_fail(ops)?;
            self.inner.commit(pre, ops)
        }
        fn commit_with_meta(
            &self,
            caller: &str,
            pre: &[Precondition],
            ops: &[CommitOp],
            meta: &CommitMeta,
        ) -> Result<CommitResult, CommitError> {
            self.maybe_fail(ops)?;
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
        fn file_action(&self, path: &str, action: StoreFileAction) -> Result<StoreFileResult, String> {
            self.inner.file_action(path, action)
        }
        fn try_read_table_spec(
            &self,
            spec: &impromptu_store::TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            self.inner.try_read_table_spec(spec, req)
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
        fn advance_after_cursor(&self, seq: u64) -> Result<u64, String> {
            self.inner.advance_after_cursor(seq)
        }
    }

    struct MapServerOpener(Mutex<HashMap<String, Arc<FaultBackend>>>);
    impl StoreServerOpener for MapServerOpener {
        fn open(&self, p: &StoreOpenParams) -> Result<OpenedStore, impromptu_core::rpc::RpcError> {
            let be = self
                .0
                .lock()
                .unwrap()
                .entry(p.target.clone())
                .or_insert_with(|| Arc::new(FaultBackend::new()))
                .clone();
            Ok(OpenedStore {
                backend: be,
                backend_name: "memory".into(),
                path: Some(p.target.clone()),
                shared_hooks: None,
            })
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let sock_path = tmp.path().join("promote.sock");
    let p_path = tmp.path().join("personal.db").to_string_lossy().into_owned();
    let t_path = tmp.path().join("team-a.db").to_string_lossy().into_owned();
    let ro_path = tmp.path().join("team-ro.db").to_string_lossy().into_owned();

    let p_be = Arc::new(FaultBackend::new());
    let t_be = Arc::new(FaultBackend::new());
    let ro_be = Arc::new(FaultBackend::new());
    let opener: Arc<dyn StoreServerOpener> = Arc::new(MapServerOpener(Mutex::new(HashMap::from([
        (p_path.clone(), Arc::clone(&p_be)),
        (t_path.clone(), Arc::clone(&t_be)),
        (ro_path.clone(), Arc::clone(&ro_be)),
    ]))));

    let p_store = Store::from_backend_unhooked(Arc::clone(&p_be) as Arc<dyn StoreBackend>);
    let t_store = Store::from_backend_unhooked(Arc::clone(&t_be) as Arc<dyn StoreBackend>);
    let ro_store = Store::from_backend_unhooked(Arc::clone(&ro_be) as Arc<dyn StoreBackend>);
    impromptu_store::seed_store_owner(&p_be.inner, "human:alice").unwrap();
    impromptu_store::seed_store_owner(&t_be.inner, "human:alice").unwrap();
    impromptu_store::seed_store_owner(&ro_be.inner, "human:alice").unwrap();
    let p_uid = p_store.sync_meta().unwrap().store_uid;
    let t_uid = t_store.sync_meta().unwrap().store_uid;
    let ro_uid = ro_store.sync_meta().unwrap().store_uid;

    // Seed personal task (with 1 selected blob, 1 unselected blob, 1 unreferenced blob) & RO team note.
    let blob_keep = "a".repeat(64);
    let blob_skip = "b".repeat(64);
    let blob_unref = "c".repeat(64);
    p_store.file_write(&format!("blobs/{blob_keep}"), b"keep-bytes", true).unwrap();
    p_store.file_write(&format!("blobs/{blob_skip}"), b"skip-bytes", true).unwrap();
    p_store.file_write(&format!("blobs/{blob_unref}"), b"unref-bytes", true).unwrap();
    p_store
        .node_put(
            &Caller::new("human:alice"),
            NodePutReq {
                id: Some("task-local-1".into()),
                tags: vec!["task".into(), "status:in_progress".into(), "rust".into()],
                body: json!({
                    "title": "Ship shared spec",
                    "description": "Clean summary for team",
                    "memory": "PRIVATE_MEMORY_CANARY",
                    "attachments": [
                        { "blobId": blob_keep, "name": "keep.txt", "mime": "text/plain" },
                        { "blobId": blob_skip, "name": "skip.txt", "mime": "text/plain" }
                    ]
                }),
                expected_version: None,
            },
        )
        .unwrap();
    ro_store
        .node_put(
            &Caller::new("human:bob"),
            NodePutReq {
                id: Some("msg-team-1".into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({
                    "body": "EXTERNAL_TEAM_BODY_CANARY do not echo in tool JSON",
                    "channel": "main"
                }),
                expected_version: None,
            },
        )
        .unwrap();

    let listener = tokio::net::UnixListener::bind(&sock_path).unwrap();
    let srv = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let op = Arc::clone(&opener);
            tokio::spawn(async move {
                let (r, w) = stream.into_split();
                let reg = build_store_registry_with_auth(
                    "store",
                    Some("0.1.0"),
                    op,
                    StoreServerAuth::unarmed(),
                    impromptu_core::CancellationToken::new(),
                )
                .unwrap();
                let peer = RpcPeer::spawn(tokio::io::BufReader::new(r), w, reg);
                peer.wait_closed().await;
            });
        }
    });

    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "[[stores]]\nalias = \"personal\"\npath = {p_path:?}\nprincipal = \"agent:alice-personal\"\nprimary = true\nmode = \"rw\"\n\n\
             [[stores]]\nalias = \"team-a\"\npath = {t_path:?}\nprincipal = \"agent:alice--lead\"\nprimary = false\nmode = \"rw\"\n\n\
             [[stores]]\nalias = \"team-ro\"\npath = {ro_path:?}\nprincipal = \"agent:alice--lead\"\nprimary = false\nmode = \"ro\"\n"
        ),
    )
    .unwrap();

    let mut child = tokio::process::Command::new(swarm_host_bin())
        .env(STORE_SOCKET_ENV, &sock_path)
        .env_remove("IMP_STORE_TARGET")
        .env_remove("IMP_STORE_AUTH_TOKEN")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn impromptu-swarm");
    let peer = RpcPeer::spawn(
        tokio::io::BufReader::new(child.stdout.take().unwrap()),
        child.stdin.take().unwrap(),
        RpcRegistry::new(),
    );
    let to = Some(Duration::from_secs(10));
    let _hello: HelloReply = serde_json::from_value(
        peer.call(
            METHOD_PLUGIN_HELLO,
            serde_json::to_value(HelloParams {
                rpc_version: 1,
                host: HostContext {
                    config_path: Some(cfg_path),
                    principal: Some("agent:alice-personal".into()),
                    ..Default::default()
                },
                ..Default::default()
            })
            .unwrap(),
            to,
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();

    let call = |name: &str, args: Value, trusted: Value| {
        let peer = &peer;
        let payload = json!({ "name": name, "args": args, "turn": 1, "trusted": trusted });
        async move {
            let raw = peer.call(METHOD_TOOLS_CALL, payload, to, None).await.map_err(|e| e.to_string())?;
            let res: ToolCallResult = serde_json::from_value(raw).unwrap();
            let text = res.text.unwrap_or_default();
            Ok::<(String, Value), String>((text.clone(), serde_json::from_str(&text).unwrap()))
        }
    };

    // Note: mimics tool_proxy.rs FORWARDED_TRUSTED_KEYS (no `stores` key forwarded, only
    // `principal` and `turn_store` with `allowed_write = ["personal"]`).
    let personal_trusted = json!({
        "principal": "agent:alice-personal",
        "turn_store": {
            "origin_alias": "personal",
            "origin_uid": p_uid,
            "origin_profile": "personal",
            "origin_remote": false,
            "allowed_read": ["personal", "team-a", "team-ro"],
            "allowed_write": ["personal"],
            "initiating_principal": "human:alice",
            "provenance": "directive"
        }
    });

    // 1. Raw path/URI store args (with multi-'@' password) and mode=ro destination fail closed.
    let ro_before = ro_store.head_seq().unwrap();
    let t_before = t_store.head_seq().unwrap();
    let uri_err = call(
        "store_promote",
        json!({
            "from_store": "personal",
            "to_store": "postgres://alice:p@ss@word@db.example/team",
            "node_id": "task-local-1",
            "preview_only": true
        }),
        personal_trusted.clone(),
    )
    .await
    .expect_err("raw URI to_store must fail closed");
    assert!(!uri_err.contains("p@ss@word") && !uri_err.contains("word@db"), "leaked: {uri_err}");

    let path_err = call(
        "store_promote",
        json!({
            "from_store": "/tmp/personal.db",
            "to_store": "team-a",
            "node_id": "task-local-1",
            "preview_only": true
        }),
        personal_trusted.clone(),
    )
    .await
    .expect_err("raw path from_store must fail closed");
    assert!(path_err.contains("invalid store alias"), "{path_err}");

    let ro_err = call(
        "store_promote",
        json!({
            "from_store": "personal",
            "to_store": "team-ro",
            "node_id": "task-local-1",
            "preview_only": true
        }),
        personal_trusted.clone(),
    )
    .await
    .expect_err("mode=ro destination must fail closed");
    assert!(ro_err.contains("read-only"), "{ro_err}");
    assert_eq!(ro_store.head_seq().unwrap(), ro_before);

    // 2. Empty and invalid src_uid fail closed with 0 destination writes.
    for mode in [1u8, 2u8] {
        p_be.uid_mode.store(mode, Ordering::SeqCst);
        let err = call(
            "store_promote",
            json!({
                "from_store": "personal",
                "to_store": "team-a",
                "node_id": "task-local-1",
                "preview_only": true
            }),
            personal_trusted.clone(),
        )
        .await
        .expect_err("empty/invalid src_uid must fail closed");
        assert!(err.contains("store_uid"), "mode={mode}: {err}");
        assert_eq!(t_store.head_seq().unwrap(), t_before);
    }
    p_be.uid_mode.store(0, Ordering::SeqCst);

    // 3. Unstamped agent call and shared-turn call fail closed.
    assert!(call(
        "store_promote",
        json!({ "from_store": "personal", "to_store": "team-a", "node_id": "task-local-1", "preview_only": true }),
        json!({ "principal": "agent:alice-personal" }),
    )
    .await
    .is_err());
    assert!(call(
        "store_save_to_personal",
        json!({ "from_store": "team-ro", "to_store": "personal", "node_id": "msg-team-1" }),
        json!({
            "principal": "agent:alice--lead",
            "turn_store": {
                "origin_alias": "team-a",
                "origin_uid": t_uid,
                "origin_profile": "shared",
                "origin_remote": true,
                "allowed_read": ["team-a"],
                "allowed_write": ["team-a"],
                "initiating_principal": "human:alice",
                "provenance": "request"
            }
        }),
    )
    .await
    .is_err());

    // 4. Preview -> partial failure on personal store.shared_out -> retry with same client_op_id
    //    converges with 1 dst node, 1 store.promoted_in, 1 store.shared_out, and mapped caller.
    let (_ptxt, prev) = call(
        "store_promote",
        json!({
            "from_store": "personal",
            "to_store": "team-a",
            "node_id": "task-local-1",
            "include_blobs": [blob_keep],
            "preview_only": true
        }),
        personal_trusted.clone(),
    )
    .await
    .expect("preview succeeds");
    assert_eq!(prev["committed"], json!(false));
    let digest = prev["preview"]["preview_digest"].as_str().unwrap().to_string();
    let expected_uri = format!("imp-store://{p_uid}/node/task-local-1@v1");
    assert_eq!(prev["preview"]["promoted_from"], json!(expected_uri));
    assert_eq!(t_store.head_seq().unwrap(), t_before);

    p_be.fail_next_shared_out.store(true, Ordering::SeqCst);
    let commit_args = json!({
        "from_store": "personal",
        "to_store": "team-a",
        "node_id": "task-local-1",
        "expected_version": 1,
        "include_blobs": [blob_keep],
        "confirm": true,
        "preview_digest": digest,
        "client_op_id": "oop-prom-op-1"
    });
    let partial_err = call("store_promote", commit_args.clone(), personal_trusted.clone())
        .await
        .expect_err("injected shared_out failure surfaces");
    assert!(partial_err.contains("oop-prom-op-1"), "{partial_err}");

    let (_r1, res1) = call("store_promote", commit_args.clone(), personal_trusted.clone())
        .await
        .expect("retry after partial failure converges");
    assert_eq!(res1["committed"], json!(true));
    assert_eq!(res1["dst_deduped"], json!(true));
    let dst_id = res1["dst_node_id"].as_str().unwrap().to_string();

    let (_r2, res2) = call("store_promote", commit_args, personal_trusted.clone())
        .await
        .expect("second retry is fully idempotent");
    assert_eq!(res2["dst_node_id"], json!(dst_id));
    assert_eq!(res2["dst_deduped"], json!(true));
    assert_eq!(res2["src_audit_deduped"], json!(true));

    let dst_node = t_store.node_get(&dst_id).unwrap().expect("promoted node in team-a");
    assert_eq!(dst_node.owner, "agent:alice--lead", "OOP must use mapped team-a caller");
    assert_eq!(dst_node.body["promoted_from"], json!(expected_uri));
    assert!(dst_node.body.get("memory").is_none());
    assert_eq!(t_store.file_read(&format!("blobs/{blob_keep}")).unwrap().as_deref(), Some(&b"keep-bytes"[..]));
    assert_eq!(t_store.file_read(&format!("blobs/{blob_skip}")).unwrap(), None);
    assert_eq!(t_store.file_read(&format!("blobs/{blob_unref}")).unwrap(), None);

    let p_shared: Vec<_> = p_store
        .events_since(0, Some(200))
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "store.shared_out")
        .collect();
    let t_prom: Vec<_> = t_store
        .events_since(0, Some(200))
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "store.promoted_in")
        .collect();
    assert_eq!(p_shared.len(), 1, "exactly one store.shared_out");
    assert_eq!(t_prom.len(), 1, "exactly one store.promoted_in");
    assert_eq!(p_shared[0].payload["promoted_from"], json!(expected_uri));
    assert_eq!(t_prom[0].payload["promoted_from"], json!(expected_uri));
    assert_eq!(p_shared[0].payload["dst_store_uid"], json!(t_uid));
    assert_eq!(t_prom[0].payload["dst_store_uid"], json!(t_uid));
    assert_eq!(p_shared[0].payload["dst_node_id"], json!(dst_id));
    assert_eq!(t_prom[0].payload["dst_node_id"], json!(dst_id));
    assert_eq!(p_shared[0].actor, "agent:alice-personal");
    assert_eq!(t_prom[0].actor, "agent:alice--lead");

    // 5. store_save_to_personal from mode=ro team-ro: 0 writes to team-ro, omits raw body text,
    //    records store.promoted_in in personal, idempotent via client_op_id.
    let save_args = json!({
        "from_store": "team-ro",
        "to_store": "personal",
        "node_id": "msg-team-1",
        "client_op_id": "oop-save-op-1"
    });
    let (save_txt, save_res) = call("store_save_to_personal", save_args.clone(), personal_trusted.clone())
        .await
        .expect("save to personal from ro source");
    assert!(!save_txt.contains("EXTERNAL_TEAM_BODY_CANARY"), "must not echo team body: {save_txt}");
    assert_eq!(ro_store.head_seq().unwrap(), ro_before, "0 writes to team-ro");
    let saved_id = save_res["dst_node_id"].as_str().unwrap().to_string();
    let saved = p_store.node_get(&saved_id).unwrap().unwrap();
    assert!(saved.has_tag("origin:external_store"));
    assert_eq!(saved.body["promoted_from"], json!(format!("imp-store://{ro_uid}/node/msg-team-1@v1")));
    assert_eq!(saved.body["body"], json!("EXTERNAL_TEAM_BODY_CANARY do not echo in tool JSON"));
    let (_s2, save_res2) = call("store_save_to_personal", save_args, personal_trusted)
        .await
        .expect("idempotent save retry");
    assert_eq!(save_res2["dst_node_id"], json!(saved_id));
    assert_eq!(save_res2["dst_deduped"], json!(true));
    assert_eq!(ro_store.head_seq().unwrap(), ro_before);

    srv.abort();
}

#[test]
fn swarm_ui_blocks_declare_explicit_non_wildcard_reads() {
    use impromptu_core::pkg::{is_valid_capability_scope, is_wildcard_scope};
    use std::collections::BTreeMap;

    let raw = include_str!("../plugin.toml");
    let manifest: toml::Value = toml::from_str(raw).expect("parse packages/swarm/plugin.toml");
    let blocks = manifest
        .get("ui")
        .and_then(|ui| ui.get("blocks"))
        .and_then(toml::Value::as_array)
        .expect("packages/swarm/plugin.toml must declare [[ui.blocks]]");

    let mut actual: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for block in blocks {
        let kind = block
            .get("kind")
            .and_then(toml::Value::as_str)
            .expect("[[ui.blocks]] entry must have string kind");
        let reads_val = block
            .get("capabilities")
            .and_then(|caps| caps.get("reads"))
            .and_then(toml::Value::as_array)
            .unwrap_or_else(|| panic!("block '{kind}' must declare capabilities.reads array"));
        assert!(!reads_val.is_empty(), "block '{kind}' must declare non-empty capabilities.reads");

        let mut seen = BTreeSet::new();
        let mut reads = Vec::with_capacity(reads_val.len());
        for entry in reads_val {
            let scope = entry
                .as_str()
                .unwrap_or_else(|| panic!("block '{kind}' has non-string read scope: {entry:?}"));
            assert!(
                is_valid_capability_scope(scope),
                "block '{kind}' has invalid read scope '{scope}'"
            );
            assert!(
                !is_wildcard_scope(scope),
                "block '{kind}' must not declare wildcard read scope '{scope}'"
            );
            assert!(
                seen.insert(scope),
                "block '{kind}' declares duplicate read scope '{scope}'"
            );
            reads.push(scope);
        }
        assert!(actual.insert(kind, reads).is_none(), "duplicate [[ui.blocks]] kind '{kind}'");
    }

    let expected: BTreeMap<&str, Vec<&str>> = BTreeMap::from([
        (
            "swarm.feed",
            vec![
                "message",
                "post",
                "branch",
                "actor",
                "agent",
                "channel",
                "plugin_channel",
                "user_channel",
                "task",
                "review",
                "goal",
                "swarm_wake",
                "knowledge",
                "artifact",
                "aux",
                "doc",
                "report",
                "plot",
                "dataset",
                "snapshot",
                "decision",
                "inbox",
                "runbook",
                "note",
                "blob_ref",
                "message_reactions",
                "reaction_catalog",
                "ui_read_markers",
                "edges",
            ],
        ),
        (
            "swarm.thread",
            vec![
                "message",
                "post",
                "branch",
                "actor",
                "agent",
                "plugin_channel",
                "user_channel",
                "task",
                "review",
                "goal",
                "swarm_wake",
                "queued_input",
                "turn_checkpoint",
                "knowledge",
                "artifact",
                "aux",
                "doc",
                "report",
                "plot",
                "dataset",
                "snapshot",
                "decision",
                "inbox",
                "runbook",
                "note",
                "blob_ref",
                "message_reactions",
                "reaction_catalog",
                "ui_read_markers",
                "edges",
            ],
        ),
        ("swarm.agents_pet", vec!["actor", "agent", "message", "post", "edges"]),
        (
            "swarm.agents",
            vec![
                "actor",
                "agent",
                "agent_runtime",
                "lease",
                "plugin_setup",
                "role_pool",
                "message",
                "channel",
                "task",
                "review",
                "goal",
                "models",
                "plugins",
                "state",
                "config",
                "edges",
            ],
        ),
        (
            "swarm.agent_detail",
            vec![
                "actor",
                "agent",
                "agent_runtime",
                "lease",
                "plugin_setup",
                "role_pool",
                "message",
                "task",
                "review",
                "goal",
                "models",
                "state",
                "edges",
            ],
        ),
        (
            "swarm.brief",
            vec![
                "inbox",
                "task",
                "goal",
                "message",
                "actor",
                "agent",
                "triage:pending",
                "flywheel",
                "flywheel_binding",
                "flywheel_health_snapshot",
                "view_class",
                "diff_review",
                "state",
                "edges",
            ],
        ),
        (
            "swarm.brief_detail",
            vec![
                "inbox",
                "task",
                "goal",
                "message",
                "post",
                "branch",
                "actor",
                "agent",
                "triage:pending",
                "flywheel",
                "flywheel_binding",
                "flywheel_health_snapshot",
                "view_class",
                "diff_review",
                "state",
                "edges",
            ],
        ),
    ]);
    assert_eq!(actual, expected);
}
