//! OOP `plugin.toml` + `impromptu-swarm` binary parity test: loads the real `plugins/swarm/plugin.toml`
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
    let candidate = PathBuf::from("plugins/swarm/impromptu-swarm");
    if candidate.exists() {
        return std::fs::canonicalize(&candidate).unwrap_or(candidate);
    }
    panic!("could not locate impromptu-swarm binary next to {}", self_exe.display());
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
    std::fs::read_to_string(&manifest_path).expect("read plugins/swarm/plugin.toml")
}

#[test]
fn plugin_toml_callbacks_and_emits_match_in_process_swarm() {
    let raw = raw_plugin_toml();
    let manifest: PluginManifest = toml::from_str(&raw).expect("parse plugins/swarm/plugin.toml");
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
    let rpc_backend = connect_in_process_for_test(
        Arc::new(MemoryStoreServerOpener),
        StoreOpenParams {
            target: "memory".into(),
            config_path: Some(cfg_path.to_string_lossy().into_owned()),
            ..Default::default()
        },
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

    let rpc_backend = connect_in_process_for_test(
        Arc::new(MemoryStoreServerOpener),
        StoreOpenParams {
            target: "memory".into(),
            config_path: Some(cfg_path.to_string_lossy().into_owned()),
            ..Default::default()
        },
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
    use impromptu_turn::plugin::EventHandleResult;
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
    use impromptu_turn::plugin::ToolCallResult;
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use impromptu_store::{
        connect_in_process_authenticated_for_test, generate_store_secret, mint_store_auth_token,
        run_unix_store_server, SharedStoreOpener, StoreRouter, StoreServerAuth, STORE_SOCKET_ENV,
    };
    use impromptu_swarm::{fork_conversation, ForkReq, SWARM_DOMAIN_TOOL_NAMES};
    use std::time::Duration;

    // 1. Disjointness: zero overlap between Store's 15 substrate tools and Swarm's 13 domain tools.
    let mut store_ctx = Context::new();
    StoreRouter::new(Store::noop(), Caller::new("agent")).register(&mut store_ctx);
    let store_tools: Vec<String> = store_ctx.funcs.into_iter().map(|f| f.name).collect();
    assert_eq!(store_tools.len(), 15);
    assert_eq!(SWARM_DOMAIN_TOOL_NAMES.len(), 13);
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

    let mut child = tokio::process::Command::new(swarm_bin())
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

    // Place a copy of `plugins/swarm/plugin.toml` pointing at the compiled `swarm_bin()` in a temp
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
    use impromptu_turn::plugin::ToolCallResult;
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
        let bin = swarm_bin();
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
