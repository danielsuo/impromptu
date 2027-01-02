//! Integration and unit tests for Store-backed runtime `cron_trigger` nodes, per-tenant
//! `Source` listener registration/isolation, deterministic pre-filters, and OOP RPC/tools.

use impromptu_core::pkg::runtime::{lookup_config_value, parse_config_str};
use impromptu_core::plugin::{
    parse_plugin_manifest_str, EmitMsg, EventParams, HelloParams, HelloReply, HostContext,
    PluginManifest, PluginsConfig, ShutdownParams, ToolCallParams, ToolCallResult, ToolsListParams,
    ToolsListResult, CORE_PLUGIN_RPC_VERSION, METHOD_EVENT_EMIT, METHOD_EVENT_OBSERVE,
    METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN, METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{RpcPeer, RpcRegistry};
use impromptu_core::state::{Caller, NodePutReq, NodeQuery, StoreBackendExt};
use impromptu_store::tools::DefaultPluginStoreHost;
use impromptu_automations::filter::CronFilter;
use impromptu_automations::trigger::{
    CronTriggerNode, ListenerKind, SignalIngestReq, SignalIngestRes, TriggerDeleteReq,
    TriggerDeleteRes, TriggerGetReq, TriggerKeyReq, TriggerListReq, TriggerListRes,
    TriggerStatus, TriggerUpsertReq, CRON_TRIGGER_KIND, RPC_SIGNAL_INGEST,
    RPC_TRIGGER_DELETE, RPC_TRIGGER_GET, RPC_TRIGGER_LIST, RPC_TRIGGER_PAUSE,
    RPC_TRIGGER_RESUME, RPC_TRIGGER_UPSERT,
};
use impromptu_automations::{plugin_builder, CronJobConfig, CronRuntime, CronTickPayload};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::BufReader;

fn absolutize(p: PathBuf) -> PathBuf {
    if p.is_absolute() {
        p
    } else {
        std::env::current_dir().unwrap().join(p)
    }
}

fn find_cron_bin() -> PathBuf {
    if let Some(p) = option_env!("CARGO_BIN_EXE_impromptu-cron") {
        let pb = PathBuf::from(p);
        if pb.exists() {
            return absolutize(pb);
        }
    }
    let exe = std::env::current_exe().ok();
    for dir in [
        exe.as_deref().and_then(Path::parent),
        exe.as_deref().and_then(Path::parent).and_then(Path::parent),
    ]
    .into_iter()
    .flatten()
    {
        let cand = dir.join("impromptu-cron");
        if cand.exists() {
            return absolutize(cand);
        }
    }
    if let Ok(td) = std::env::var("TEST_SRCDIR") {
        let mut stack = vec![PathBuf::from(td)];
        while let Some(dir) = stack.pop() {
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for ent in rd.flatten() {
                    let p = ent.path();
                    if p.is_dir() {
                        stack.push(p);
                    } else if p.file_name().and_then(|s| s.to_str()) == Some("impromptu-cron") {
                        return absolutize(p);
                    }
                }
            }
        }
    }
    panic!("could not locate impromptu-cron binary");
}

fn find_cron_plugin_toml() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("plugin.toml");
    if manifest_dir.exists() {
        return absolutize(manifest_dir);
    }
    if let Ok(td) = std::env::var("TEST_SRCDIR") {
        let mut stack = vec![PathBuf::from(td)];
        while let Some(dir) = stack.pop() {
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for ent in rd.flatten() {
                    let p = ent.path();
                    if p.is_dir() {
                        stack.push(p);
                    } else if p.file_name().and_then(|s| s.to_str()) == Some("plugin.toml")
                        && p.parent()
                            .and_then(|d| d.file_name())
                            .and_then(|s| s.to_str())
                            == Some("automations")
                    {
                        return absolutize(p);
                    }
                }
            }
        }
    }
    panic!("could not locate packages/automations/plugin.toml");
}

#[test]
fn store_backed_trigger_crud_lifecycle_and_cas() {
    let store = impromptu_store::in_memory_store();
    let rt = CronRuntime::with_store(
        vec![CronJobConfig {
            name: "boot".into(),
            every_secs: 60,
            prompt: Some("boot".into()),
            ..Default::default()
        }],
        5,
        store.as_hooked_backend(),
    )
    .unwrap();

    // Seeded static job exists as a Store node with kind = "cron_trigger".
    let initial = rt.list_triggers(TriggerListReq::default()).unwrap();
    assert_eq!(initial.len(), 1);
    assert_eq!(initial[0].id, "cron_trigger:default:boot");
    assert_eq!(initial[0].tenant_id, "default");
    assert_eq!(initial[0].status, TriggerStatus::Active);

    // Create a per-tenant webhook listener node in Store.
    let created = rt
        .upsert_trigger(TriggerUpsertReq {
            tenant_id: Some("tenant-alpha".into()),
            name: "gh-hook".into(),
            source_kind: Some(ListenerKind::Webhook),
            source_config: BTreeMap::from([("path".into(), json!("/hooks/gh"))]),
            filter: Some(CronFilter {
                contains: vec!["opened".into()],
                ..Default::default()
            }),
            prompt: Some("PR event".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(created.id, "cron_trigger:tenant-alpha:gh-hook");
    assert_eq!(created.source_kind, ListenerKind::Webhook);
    assert_eq!(created.status, TriggerStatus::Active);
    assert!(created.tags.contains(&"cron_trigger".to_string()));
    assert!(created.tags.contains(&"tenant:tenant-alpha".to_string()));
    assert!(created.tags.contains(&"source:webhook".to_string()));

    // Verify Store directly holds the node with kind="cron_trigger".
    let raw_nodes = store
        .node_query(NodeQuery {
            tags: vec![CRON_TRIGGER_KIND.into()],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(raw_nodes.len(), 2);

    // Pause -> Resume -> CAS mismatch check -> Delete.
    let paused = rt
        .pause_trigger(TriggerKeyReq {
            tenant_id: Some("tenant-alpha".into()),
            name: Some("gh-hook".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(paused.status, TriggerStatus::Paused);
    assert!(paused.version > created.version);

    // Stale CAS expected_version fails closed.
    let cas_err = rt
        .resume_trigger(TriggerKeyReq {
            id: Some(created.id.clone()),
            expected_version: Some(created.version),
            ..Default::default()
        })
        .unwrap_err();
    assert!(cas_err.contains("version"), "err={cas_err}");

    let resumed = rt
        .resume_trigger(TriggerKeyReq {
            id: Some(created.id.clone()),
            expected_version: Some(paused.version),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(resumed.status, TriggerStatus::Active);

    let del = rt
        .delete_trigger(TriggerDeleteReq {
            id: Some(created.id.clone()),
            ..Default::default()
        })
        .unwrap();
    assert!(del.deleted);
    assert!(rt
        .get_trigger(TriggerGetReq {
            id: Some(created.id.clone()),
            ..Default::default()
        })
        .unwrap()
        .is_none());

    // Soft-deleted trigger cannot be resurrected via pause or resume.
    let pause_deleted_err = rt
        .pause_trigger(TriggerKeyReq {
            id: Some(created.id.clone()),
            ..Default::default()
        })
        .unwrap_err();
    assert!(pause_deleted_err.contains("not found"), "err={pause_deleted_err}");
    let resume_deleted_err = rt
        .resume_trigger(TriggerKeyReq {
            id: Some(created.id),
            ..Default::default()
        })
        .unwrap_err();
    assert!(resume_deleted_err.contains("not found"), "err={resume_deleted_err}");

    // Non-cron_trigger Store nodes cannot be deleted, fetched, or paused via trigger APIs,
    // and cross-tenant/name mismatches fail closed.
    let non_cron = store
        .node_put(
            &Caller::new("tenant-alpha"),
            NodePutReq {
                id: Some("post-0001".into()),
                tags: vec!["note".into()],
                body: json!({ "text": "do not delete" }),
                expected_version: None,
            },
        )
        .unwrap();
    assert_eq!(non_cron.id, "post-0001");
    let bad_del = rt
        .delete_trigger(TriggerDeleteReq {
            id: Some("post-0001".into()),
            ..Default::default()
        })
        .unwrap_err();
    assert!(bad_del.contains("invalid cron trigger id"), "err={bad_del}");
    assert!(store.node_get("post-0001").unwrap().is_some_and(|n| !n.deleted));

    let spoofed_id_node = store
        .node_put(
            &Caller::new("tenant-alpha"),
            NodePutReq {
                id: Some("cron_trigger:tenant-alpha:spoof".into()),
                tags: vec!["note".into()],
                body: json!({ "text": "non-cron node with cron_trigger prefix" }),
                expected_version: None,
            },
        )
        .unwrap();
    let kind_err = rt
        .delete_trigger(TriggerDeleteReq {
            id: Some(spoofed_id_node.id.clone()),
            ..Default::default()
        })
        .unwrap_err();
    assert!(kind_err.contains("lacks tag 'cron_trigger'"), "err={kind_err}");
    assert!(store.node_get(&spoofed_id_node.id).unwrap().is_some_and(|n| !n.deleted));

    let tenant_mismatch = rt
        .delete_trigger(TriggerDeleteReq {
            id: Some("cron_trigger:default:boot".into()),
            tenant_id: Some("tenant-alpha".into()),
            ..Default::default()
        })
        .unwrap_err();
    assert!(tenant_mismatch.contains("does not match tenant_id"), "err={tenant_mismatch}");
    let name_mismatch = rt
        .get_trigger(TriggerGetReq {
            id: Some("cron_trigger:default:boot".into()),
            name: Some("other".into()),
            ..Default::default()
        })
        .unwrap_err();
    assert!(name_mismatch.contains("does not match name"), "err={name_mismatch}");
}

#[test]
fn per_tenant_isolation_and_deterministic_prefilter_gate() {
    let store = impromptu_store::in_memory_store();
    let rt = CronRuntime::with_store(Vec::new(), 5, store.as_hooked_backend()).unwrap();

    // Two tenants register same-named listener "inbox" with different source kinds, filters, and digests.
    rt.upsert_trigger(TriggerUpsertReq {
        tenant_id: Some("tenant-a".into()),
        name: "inbox".into(),
        source_kind: Some(ListenerKind::Mail),
        filter: Some(CronFilter {
            contains: vec!["URGENT".into()],
            ..Default::default()
        }),
        dedup_key: Some("{thread}".into()),
        digest_window_ms: Some(50),
        ..Default::default()
    })
    .unwrap();

    rt.upsert_trigger(TriggerUpsertReq {
        tenant_id: Some("tenant-b".into()),
        name: "inbox".into(),
        source_kind: Some(ListenerKind::Queue),
        filter: Some(CronFilter {
            json_fields: BTreeMap::from([("/severity".into(), json!("critical"))]),
            ..Default::default()
        }),
        ..Default::default()
    })
    .unwrap();

    // 1. Noise for tenant-a is deterministically rejected before digest or LLM wake.
    let noise_a = rt
        .ingest_signal_req(
            SignalIngestReq {
                tenant_id: Some("tenant-a".into()),
                job: Some("inbox".into()),
                text: Some("weekly newsletter".into()),
                payload: Some(json!({"thread": "t-1"})),
                ..Default::default()
            },
            1000,
        )
        .unwrap();
    assert!(!noise_a.accepted);
    assert!(noise_a.filtered_out);
    assert!(noise_a.payload.is_none());

    // 2. Untagged signal without tenant_id does NOT leak to tenant-a or tenant-b.
    let err = rt
        .ingest_signal_req(
            SignalIngestReq {
                job: Some("inbox".into()),
                text: Some("URGENT".into()),
                ..Default::default()
            },
            1001,
        )
        .unwrap_err();
    assert!(err.message.contains("default"), "err={}", err.message);

    // 3. Matching signal for tenant-a queues into tenant-a's digest only.
    let ok_a = rt
        .ingest_signal_req(
            SignalIngestReq {
                tenant_id: Some("tenant-a".into()),
                job: Some("inbox".into()),
                text: Some("URGENT invoice".into()),
                payload: Some(json!({"thread": "t-42"})),
                ..Default::default()
            },
            1010,
        )
        .unwrap();
    assert!(ok_a.accepted);
    assert!(ok_a.queued_digest);

    // 4. Matching signal for tenant-b fires immediately without touching tenant-a.
    let ok_b = rt
        .ingest_signal_req(
            SignalIngestReq {
                tenant_id: Some("tenant-b".into()),
                job: Some("inbox".into()),
                text: Some("db down".into()),
                payload: Some(json!({"severity": "critical"})),
                ..Default::default()
            },
            1015,
        )
        .unwrap();
    assert!(ok_b.accepted);
    assert!(!ok_b.queued_digest);
    let p_b = ok_b.payload.unwrap();
    assert_eq!(p_b.tenant_id.as_deref(), Some("tenant-b"));
    assert_eq!(p_b.source_kind, Some(ListenerKind::Queue));
    assert_eq!(p_b.tick, 1);

    // 5. Flushing tenant-a's digest emits tenant-a scoped payload with tick=1 (isolated counter).
    let flushed = rt.flush_due_digests(1070);
    assert_eq!(flushed.len(), 1);
    assert_eq!(flushed[0].tenant_id.as_deref(), Some("tenant-a"));
    assert_eq!(flushed[0].source_kind, Some(ListenerKind::Mail));
    assert_eq!(flushed[0].tick, 1);
    assert!(flushed[0].text.contains("t-42"));

    // 6. Paused trigger drops signals without buffering or waking.
    rt.pause_trigger(TriggerKeyReq {
        tenant_id: Some("tenant-b".into()),
        name: Some("inbox".into()),
        ..Default::default()
    })
    .unwrap();
    let paused_res = rt
        .ingest_signal_req(
            SignalIngestReq {
                tenant_id: Some("tenant-b".into()),
                job: Some("inbox".into()),
                text: Some("db down again".into()),
                payload: Some(json!({"severity": "critical"})),
                ..Default::default()
            },
            1080,
        )
        .unwrap();
    assert!(!paused_res.accepted);
    assert!(paused_res.paused);
    assert!(paused_res.payload.is_none());
}

#[tokio::test]
async fn oop_rpc_runtime_updates_and_external_store_watch_without_restart() {
    let store = impromptu_store::in_memory_store();
    let rt = CronRuntime::with_store(Vec::new(), 5, store.as_hooked_backend()).unwrap();

    let (agent_write, plugin_read) = tokio::io::duplex(64 * 1024);
    let (plugin_write, agent_read) = tokio::io::duplex(64 * 1024);
    let srv = tokio::spawn(async move {
        plugin_builder(rt)
            .serve_io(plugin_read, plugin_write)
            .await
    });

    let (emit_tx, mut emit_rx) = tokio::sync::mpsc::unbounded_channel::<EmitMsg>();
    let mut host_reg = RpcRegistry::new();
    host_reg
        .register_notify(METHOD_EVENT_EMIT, move |msg: EmitMsg| {
            let tx = emit_tx.clone();
            async move {
                let _ = tx.send(msg);
                Ok(())
            }
        })
        .unwrap();
    let peer = RpcPeer::spawn(BufReader::new(agent_read), agent_write, host_reg);

    let _hello: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "a1".into(),
                runtime_id: 1,
                granted: vec![
                    "events.blocking".into(),
                    "events.observe".into(),
                    "events.emit".into(),
                    "tools".into(),
                ],
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();

    // 1. Register a per-tenant listener via OOP RPC without restarting the daemon.
    let node: CronTriggerNode = peer
        .call_typed(
            RPC_TRIGGER_UPSERT,
            &TriggerUpsertReq {
                tenant_id: Some("tenant-rpc".into()),
                name: "alerts".into(),
                source_kind: Some(ListenerKind::Webhook),
                filter: Some(CronFilter {
                    contains: vec!["ERR".into()],
                    ..Default::default()
                }),
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert_eq!(node.id, "cron_trigger:tenant-rpc:alerts");

    // 2. Noise cron.signal is rejected by pre-filter -> 0 cron._fire emissions.
    peer.notify(
        METHOD_EVENT_OBSERVE,
        serde_json::to_value(EventParams {
            kind: "cron.signal".into(),
            payload: json!({
                "tenant_id": "tenant-rpc",
                "job": "alerts",
                "text": "INFO healthy",
            }),
            ..Default::default()
        })
        .unwrap(),
    )
    .await
    .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(200), emit_rx.recv())
            .await
            .is_err()
    );

    // 3. Matching signal emits cron._fire with tenant_id + source_kind.
    let sig_res: SignalIngestRes = peer
        .call_typed(
            RPC_SIGNAL_INGEST,
            &SignalIngestReq {
                tenant_id: Some("tenant-rpc".into()),
                job: Some("alerts".into()),
                text: Some("ERR disk full".into()),
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert!(sig_res.accepted);
    let em = tokio::time::timeout(Duration::from_secs(2), emit_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(em.kind, "cron._fire");
    let tick: CronTickPayload = serde_json::from_value(em.payload).unwrap();
    assert_eq!(tick.tenant_id.as_deref(), Some("tenant-rpc"));
    assert_eq!(tick.source_kind, Some(ListenerKind::Webhook));
    assert_eq!(tick.text, "ERR disk full");

    // 4. Runtime filter update via RPC takes effect immediately (no restart).
    let updated: CronTriggerNode = peer
        .call_typed(
            RPC_TRIGGER_UPSERT,
            &TriggerUpsertReq {
                tenant_id: Some("tenant-rpc".into()),
                name: "alerts".into(),
                source_kind: Some(ListenerKind::Webhook),
                filter: Some(CronFilter {
                    contains: vec!["FATAL".into()],
                    ..Default::default()
                }),
                expected_version: Some(node.version),
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert!(updated.version > node.version);
    let old_match: SignalIngestRes = peer
        .call_typed(
            RPC_SIGNAL_INGEST,
            &SignalIngestReq {
                tenant_id: Some("tenant-rpc".into()),
                job: Some("alerts".into()),
                text: Some("ERR disk full".into()),
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert!(old_match.filtered_out);

    // 5. External Store mutation (direct store.node_put) starts a live periodic trigger without restart.
    store
        .node_put(
            &Caller::new("tenant-ext"),
            NodePutReq {
                id: Some("cron_trigger:tenant-ext:ext-hb".into()),
                tags: vec![CRON_TRIGGER_KIND.into()],
                body: json!({
                    "tenant_id": "tenant-ext",
                    "name": "ext-hb",
                    "every_secs": 1,
                    "max_ticks": 1,
                    "prompt": "ext-ping"
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let ext_em = tokio::time::timeout(Duration::from_secs(3), emit_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let ext_tick: CronTickPayload = serde_json::from_value(ext_em.payload).unwrap();
    assert_eq!(ext_tick.tenant_id.as_deref(), Some("tenant-ext"));
    assert_eq!(ext_tick.job, "ext-hb");
    assert_eq!(ext_tick.text, "ext-ping");

    // 6. Burst of >260 unrelated Store events followed by an external trigger mutation must not skip.
    for i in 0..270 {
        store
            .node_put(
                &Caller::new("noise"),
                NodePutReq {
                    id: Some(format!("noise-{i}")),
                    tags: vec!["note".into()],
                    body: json!({ "n": i }),
                    expected_version: None,
                },
            )
            .unwrap();
    }
    store
        .node_put(
            &Caller::new("tenant-burst"),
            NodePutReq {
                id: Some("cron_trigger:tenant-burst:burst-hb".into()),
                tags: vec![CRON_TRIGGER_KIND.into()],
                body: json!({
                    "tenant_id": "tenant-burst",
                    "name": "burst-hb",
                    "every_secs": 1,
                    "max_ticks": 1,
                    "prompt": "burst-ping"
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let burst_em = tokio::time::timeout(Duration::from_secs(3), emit_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let burst_tick: CronTickPayload = serde_json::from_value(burst_em.payload).unwrap();
    assert_eq!(burst_tick.tenant_id.as_deref(), Some("tenant-burst"));
    assert_eq!(burst_tick.job, "burst-hb");

    // 7. Pause, Resume, List, Get, Delete over RPC.
    let listed: TriggerListRes = peer
        .call_typed(
            RPC_TRIGGER_LIST,
            &TriggerListReq::default(),
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert_eq!(listed.triggers.len(), 3);

    let paused: CronTriggerNode = peer
        .call_typed(
            RPC_TRIGGER_PAUSE,
            &TriggerKeyReq {
                tenant_id: Some("tenant-rpc".into()),
                name: Some("alerts".into()),
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert_eq!(paused.status, TriggerStatus::Paused);

    let resumed: CronTriggerNode = peer
        .call_typed(
            RPC_TRIGGER_RESUME,
            &TriggerKeyReq {
                id: Some(paused.id.clone()),
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert_eq!(resumed.status, TriggerStatus::Active);

    let fetched: Option<CronTriggerNode> = peer
        .call_typed(
            RPC_TRIGGER_GET,
            &TriggerGetReq {
                id: Some(resumed.id.clone()),
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert_eq!(fetched.unwrap().id, resumed.id);

    let deleted: TriggerDeleteRes = peer
        .call_typed(
            RPC_TRIGGER_DELETE,
            &TriggerDeleteReq {
                id: Some(resumed.id),
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert!(deleted.deleted);

    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams {
            reason: "done".into(),
        })
        .unwrap(),
    )
    .await
    .unwrap();
    drop(peer);
    srv.await.unwrap().unwrap();
}

#[tokio::test] // allow_core_test
async fn plugin_toml_tools_parity_and_exec_plugins_tool_crud() {
    let manifest_raw = std::fs::read_to_string(find_cron_plugin_toml()).unwrap();
    let parsed_manifest: PluginManifest = toml::from_str(&manifest_raw).unwrap();
    assert!(parsed_manifest
        .capabilities
        .allow
        .iter()
        .any(|c| c == "tools"));

    // Verify 1:1 parity between plugin.toml [[tools]] and PluginBuilder::tool_typed declarations.
    let builder_tools = plugin_builder(CronRuntime::default()).tool_decls();
    assert_eq!(parsed_manifest.tools.len(), builder_tools.len());
    for (m_tool, b_tool) in parsed_manifest.tools.iter().zip(builder_tools.iter()) {
        assert_eq!(m_tool.name, b_tool.name);
        assert_eq!(m_tool.description, b_tool.description);
        assert_eq!(m_tool.door, b_tool.door);
        let m_props: std::collections::BTreeSet<&str> = m_tool.parameters["properties"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        let b_props: std::collections::BTreeSet<&str> = b_tool.parameters["properties"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(m_props, b_props, "parameter mismatch for {}", m_tool.name);
    }

    // Spawn real impromptu-cron binary via ExecPlugins with tools granted.
    let tmp = tempfile::tempdir().unwrap();
    let cron_bin = find_cron_bin();
    let pdir = tmp.path().join("cron-plugin");
    std::fs::create_dir_all(&pdir).unwrap();
    let patched_manifest = manifest_raw.replace(
        "cmd = [\"impromptu-cron\"]",
        &format!(
            "cmd = [{}]",
            serde_json::to_string(&cron_bin.to_string_lossy()).unwrap()
        ),
    );
    std::fs::write(pdir.join("plugin.toml"), patched_manifest).unwrap();

    let cfg_path = tmp.path().join("imp.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "[plugins]\npaths = [{}]\n\n[plugins.cron]\nallow = [\"events.blocking\", \"events.observe\", \"events.emit\", \"tools\"]\nemit_allow = [\"cron._fire\"]\n",
            serde_json::to_string(&pdir.to_string_lossy()).unwrap()
        ),
    )
    .unwrap();

    let raw_cfg = std::fs::read_to_string(&cfg_path).unwrap();
    let cfg_root = parse_config_str(Some("toml"), &raw_cfg).unwrap();
    let plugins_cfg: PluginsConfig =
        serde_json::from_value(lookup_config_value(&cfg_root, "plugins").unwrap().clone()).unwrap();
    let policies = plugins_cfg.parse_policies().unwrap();
    assert_eq!(plugins_cfg.paths.len(), 1);
    let spec_dir = Path::new(&plugins_cfg.paths[0]);
    let spec = parse_plugin_manifest_str(
        "cron",
        spec_dir,
        &std::fs::read_to_string(spec_dir.join("plugin.toml")).unwrap(),
        policies.get("cron"),
    )
    .unwrap()
    .0;
    let mut child = tokio::process::Command::new(&spec.cmd[0])
        .args(&spec.cmd[1..])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let peer = RpcPeer::spawn(
        BufReader::new(child.stdout.take().unwrap()),
        child.stdin.take().unwrap(),
        RpcRegistry::new(),
    );
    let hello: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "e2e".into(),
                runtime_id: 1,
                granted: vec![
                    "events.blocking".into(),
                    "events.observe".into(),
                    "events.emit".into(),
                    "tools".into(),
                ],
                host: HostContext {
                    config_path: Some(cfg_path.clone()),
                    ..Default::default()
                },
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    let listed: ToolsListResult = peer
        .call_typed(
            METHOD_TOOLS_LIST,
            &ToolsListParams::default(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    assert_eq!(listed.tools, hello.tools);
    let tool_names: Vec<&str> = listed.tools.iter().map(|t| t.name.as_str()).collect();
    for expected in [
        "cron_trigger_upsert",
        "cron_trigger_pause",
        "cron_trigger_resume",
        "cron_trigger_delete",
        "cron_trigger_get",
        "cron_trigger_list",
    ] {
        assert!(tool_names.contains(&expected), "missing tool {expected}");
    }

    let out: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: "cron_trigger_upsert".into(),
                args: json!({
                    "tenant_id": "tenant-e2e",
                    "name": "cdc-feed",
                    "source_kind": "cdc",
                    "filter": { "contains": ["INSERT"] }
                }),
                turn: 0,
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    let upserted: CronTriggerNode = serde_json::from_str(out.text.as_deref().unwrap()).unwrap();
    assert_eq!(upserted.id, "cron_trigger:tenant-e2e:cdc-feed");
    assert_eq!(upserted.source_kind, ListenerKind::Cdc);

    let list_out: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: "cron_trigger_list".into(),
                args: json!({ "tenant_id": "tenant-e2e" }),
                turn: 0,
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    let list_res: TriggerListRes =
        serde_json::from_str(list_out.text.as_deref().unwrap()).unwrap();
    assert_eq!(list_res.triggers.len(), 1);
    assert_eq!(list_res.triggers[0].id, upserted.id);

    let _ = peer
        .notify(
            METHOD_PLUGIN_SHUTDOWN,
            serde_json::to_value(ShutdownParams { reason: "done".into() }).unwrap(),
        )
        .await;
    peer.close();
    drop(peer);
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
}

async fn oop_hello_for(rt: CronRuntime, host: HostContext) -> HelloReply {
    let (agent_write, plugin_read) = tokio::io::duplex(32 * 1024);
    let (plugin_write, agent_read) = tokio::io::duplex(32 * 1024);
    let srv = tokio::spawn(async move {
        plugin_builder(rt)
            .serve_io(plugin_read, plugin_write)
            .await
    });
    let peer = RpcPeer::spawn(BufReader::new(agent_read), agent_write, RpcRegistry::new());
    let hello: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "a1".into(),
                runtime_id: 1,
                granted: vec![
                    "events.blocking".into(),
                    "events.observe".into(),
                    "events.emit".into(),
                    "tools".into(),
                ],
                host,
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams {
            reason: "done".into(),
        })
        .unwrap(),
    )
    .await
    .unwrap();
    drop(peer);
    srv.await.unwrap().unwrap();
    hello
}

#[tokio::test]
async fn oop_hello_reports_has_background_source_only_when_work_or_store_configured() {
    // 1. Bare default CronRuntime (no jobs, no triggers, no Store) must report false so bare `imp` exits Idle.
    let bare = oop_hello_for(CronRuntime::default(), HostContext::default()).await;
    assert!(!bare.has_background_source);

    // 2. Seeded [[cron]] job -> true.
    let with_job = oop_hello_for(
        CronRuntime::from_jobs(
            vec![CronJobConfig {
                name: "hb".into(),
                every_secs: 60,
                prompt: Some("ping".into()),
                ..Default::default()
            }],
            5,
        ),
        HostContext::default(),
    )
    .await;
    assert!(with_job.has_background_source);

    // 3. Dynamic runtime trigger added before hello -> true.
    let rt_trigger = CronRuntime::default();
    rt_trigger
        .upsert_trigger(TriggerUpsertReq {
            tenant_id: Some("tenant-a".into()),
            name: "wh".into(),
            source_kind: Some(ListenerKind::Webhook),
            ..Default::default()
        })
        .unwrap();
    let with_trigger = oop_hello_for(rt_trigger, HostContext::default()).await;
    assert!(with_trigger.has_background_source);

    // 4. Configured external Store (via host.store_target) -> true.
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("cron.db");
    let with_host_store = oop_hello_for(
        CronRuntime::default().with_store_host(Arc::new(DefaultPluginStoreHost)),
        HostContext {
            store_target: Some(db.to_string_lossy().into_owned()),
            ..Default::default()
        },
    )
    .await;
    assert!(with_host_store.has_background_source);

    // 5. Explicit in-memory Store -> true.
    let with_mem_store = oop_hello_for(
        CronRuntime::with_store(Vec::new(), 5, impromptu_store::in_memory_store().as_hooked_backend()).unwrap(),
        HostContext::default(),
    )
    .await;
    assert!(with_mem_store.has_background_source);
}

mod profile_gate_support {
    use super::*;
    use impromptu_core::plugin::lifecycle::ToolCallEnvelope;
    use impromptu_automations::contract::{ToolCallResult, METHOD_TOOLS_CALL};
    use impromptu_core::state::{
        ColSpec, ColType, CommitError, CommitMeta, CommitOp, CommitResult, Handle, Precondition,
        SqlVal, StoreBackend, StoreRead, StoreReadResult, StoreSubscription, TableSchema,
        TableSpec,
    };
    use impromptu_store::policy::STORE_META_NODE_ID;
    use impromptu_store::{MemoryBackend, Store};
    use serde_json::Value;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Condvar, Mutex};
    use tokio::sync::{mpsc, Notify};

    pub type BeforeCommitHook =
        Box<dyn FnOnce(&MemoryBackend, &[Precondition], &[CommitOp]) -> Option<CommitError> + Send>;
    pub type AfterCommitHook = Box<dyn FnOnce(&MemoryBackend) + Send>;

    pub struct SpyBackend {
        inner: MemoryBackend,
        path: Option<PathBuf>,
        distributed: bool,
        pub meta_reads: AtomicUsize,
        pub member_reads: AtomicUsize,
        pub fail_meta: AtomicBool,
        pub fail_members: AtomicBool,
        pub fail_msg: Mutex<String>,
        block_meta: (Mutex<bool>, Condvar),
        pub meta_entered: Notify,
        pub meta_notify: Notify,
        pub member_notify: Notify,
        block_lease_patch: (Mutex<bool>, Condvar),
        pub lease_complete_calls: AtomicUsize,
        pub lease_release_calls: AtomicUsize,
        pub lease_patch_entered: Notify,
        pub before_commit: Mutex<Option<BeforeCommitHook>>,
        pub after_commit: Mutex<Option<AfterCommitHook>>,
        pub commit_errors: Mutex<Vec<CommitError>>,
    }

    impl SpyBackend {
        pub fn new(path: Option<&str>, distributed: bool) -> Self {
            Self {
                inner: MemoryBackend::new(),
                path: path.map(PathBuf::from),
                distributed,
                meta_reads: AtomicUsize::new(0),
                member_reads: AtomicUsize::new(0),
                fail_meta: AtomicBool::new(false),
                fail_members: AtomicBool::new(false),
                fail_msg: Mutex::new("transient store read failure".into()),
                block_meta: (Mutex::new(false), Condvar::new()),
                meta_entered: Notify::new(),
                meta_notify: Notify::new(),
                member_notify: Notify::new(),
                block_lease_patch: (Mutex::new(false), Condvar::new()),
                lease_complete_calls: AtomicUsize::new(0),
                lease_release_calls: AtomicUsize::new(0),
                lease_patch_entered: Notify::new(),
                before_commit: Mutex::new(None),
                after_commit: Mutex::new(None),
                commit_errors: Mutex::new(Vec::new()),
            }
        }

        pub fn with_clock(mut self, clock: Arc<dyn Fn() -> i64 + Send + Sync>) -> Self {
            self.inner = self.inner.with_clock(clock);
            self
        }

        pub fn reset_counts(&self) {
            self.meta_reads.store(0, Ordering::SeqCst);
            self.member_reads.store(0, Ordering::SeqCst);
        }

        pub fn set_block_meta(&self, blocked: bool) {
            let (lock, cv) = &self.block_meta;
            *lock.lock().unwrap() = blocked;
            if !blocked {
                cv.notify_all();
            }
        }

        pub fn set_block_lease_patch(&self, blocked: bool) {
            let (lock, cv) = &self.block_lease_patch;
            *lock.lock().unwrap() = blocked;
            if !blocked {
                cv.notify_all();
            }
        }

        fn run_commit<F>(
            &self,
            p: &[Precondition],
            o: &[CommitOp],
            exec: F,
        ) -> Result<CommitResult, CommitError>
        where
            F: FnOnce(&MemoryBackend) -> Result<CommitResult, CommitError>,
        {
            let lease_patch = o.iter().find_map(|op| match op {
                CommitOp::PatchNode { id, patch, .. } if id.starts_with("lease:cron:") => {
                    Some(patch)
                }
                _ => None,
            });
            if let Some(patch) = lease_patch {
                let is_complete = o.iter().any(|op| matches!(op, CommitOp::AddTags { .. }));
                if is_complete {
                    self.lease_complete_calls.fetch_add(1, Ordering::SeqCst);
                } else if patch.get("holder_boot_id").and_then(Value::as_str) == Some("") {
                    self.lease_release_calls.fetch_add(1, Ordering::SeqCst);
                }
                self.lease_patch_entered.notify_waiters();
                let (lock, cv) = &self.block_lease_patch;
                let guard = lock.lock().unwrap();
                let _ = cv
                    .wait_timeout_while(guard, Duration::from_secs(10), |b| *b)
                    .unwrap();
            }
            let before = self.before_commit.lock().unwrap().take();
            if let Some(hook) = before {
                if let Some(err) = hook(&self.inner, p, o) {
                    self.commit_errors.lock().unwrap().push(err.clone());
                    return Err(err);
                }
            }
            let res = exec(&self.inner);
            match &res {
                Ok(_) => {
                    let after = self.after_commit.lock().unwrap().take();
                    if let Some(hook) = after {
                        hook(&self.inner);
                    }
                }
                Err(err) => {
                    self.commit_errors.lock().unwrap().push(err.clone());
                }
            }
            res
        }
    }

    impl StoreBackend for SpyBackend {
        fn ensure_table(&self, s: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(s)
        }
        fn ensure_table_spec(&self, s: &TableSpec) -> Result<(), String> {
            self.inner.ensure_table_spec(s)
        }
        fn commit(&self, p: &[Precondition], o: &[CommitOp]) -> Result<CommitResult, CommitError> {
            self.run_commit(p, o, |inner| inner.commit(p, o))
        }
        fn commit_with_meta(
            &self,
            c: &str,
            p: &[Precondition],
            o: &[CommitOp],
            m: &CommitMeta,
        ) -> Result<CommitResult, CommitError> {
            self.run_commit(p, o, |inner| inner.commit_with_meta(c, p, o, m))
        }
        fn read(&self, q: StoreRead) -> Result<StoreReadResult, String> {
            if let StoreRead::Node { ref id } = q {
                if id == STORE_META_NODE_ID {
                    self.meta_reads.fetch_add(1, Ordering::SeqCst);
                    self.meta_entered.notify_waiters();
                    self.meta_notify.notify_waiters();
                    let (lock, cv) = &self.block_meta;
                    let guard = lock.lock().unwrap();
                    let _ = cv
                        .wait_timeout_while(guard, Duration::from_secs(10), |b| *b)
                        .unwrap();
                    if self.fail_meta.load(Ordering::SeqCst) {
                        return Err(self.fail_msg.lock().unwrap().clone());
                    }
                }
            }
            self.inner.read(q)
        }
        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            if spec.name == "store_members" {
                // ADR 0001 Phase 1b: `store_members` is the sole profile probe (no `store:meta` read).
                self.member_reads.fetch_add(1, Ordering::SeqCst);
                self.meta_reads.fetch_add(1, Ordering::SeqCst);
                self.meta_entered.notify_waiters();
                self.meta_notify.notify_waiters();
                self.member_notify.notify_waiters();
                let (lock, cv) = &self.block_meta;
                let guard = lock.lock().unwrap();
                let _ = cv
                    .wait_timeout_while(guard, Duration::from_secs(10), |b| *b)
                    .unwrap();
                if self.fail_meta.load(Ordering::SeqCst) || self.fail_members.load(Ordering::SeqCst) {
                    return Err(self.fail_msg.lock().unwrap().clone());
                }
            }
            self.inner.try_read_table_spec(spec, req)
        }
        fn subscribe(&self, h: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(h)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
        fn path(&self) -> Option<&Path> {
            self.path.as_deref()
        }
        fn is_distributed(&self) -> bool {
            self.distributed
        }
        fn now_ms(&self) -> i64 {
            self.inner.now_ms()
        }
        fn advance_after_cursor(&self, seq: u64) -> Result<u64, String> {
            self.inner.advance_after_cursor(seq)
        }
    }

    pub fn spy_store(path: Option<&str>, distributed: bool) -> (Arc<SpyBackend>, Store) {
        let spy = Arc::new(SpyBackend::new(path, distributed));
        (
            Arc::clone(&spy),
            Store::from_backend_unhooked(spy as Arc<dyn StoreBackend>),
        )
    }

    pub fn put_store_meta(store: &Store, body: Value) {
        if body.get("multi_user").and_then(Value::as_bool) == Some(true) {
            seed_store_member(store, "human:alice", "owner", "active");
            seed_store_member(store, "human:bob", "member", "active");
        }
        let op = CommitOp::PutNode {
            id: Some(STORE_META_NODE_ID.into()),
            tags: vec!["kind:policy".into()],
            owner: "store".into(),
            body,
        };
        store.commit_as(&Caller::store(), &[], &[op]).unwrap();
    }

    pub fn seed_store_member(store: &Store, principal: &str, role: &str, status: &str) {
        let cols = ["principal", "role", "status"]
            .map(|c| ColSpec::new(c, ColType::Text))
            .to_vec();
        store
            .ensure_table_spec(&TableSpec {
                name: "store_members".into(),
                primary_key: "principal".into(),
                columns: cols,
                indexes: Vec::new(),
                versioned: true,
            })
            .unwrap();
        let values = [("principal", principal), ("role", role), ("status", status)]
            .into_iter()
            .map(|(k, v)| (k.into(), SqlVal::Text(v.into())))
            .collect();
        let op = CommitOp::TablePut {
            table: "store_members".into(),
            pk: SqlVal::Text(principal.into()),
            values,
            actor: "store".into(),
            silent: false,
        };
        store.commit_as(&Caller::store(), &[], &[op]).unwrap();
    }

    pub async fn wait_for_count(
        counter: &AtomicUsize,
        notify: &Notify,
        target: usize,
        timeout: Duration,
    ) -> bool {
        tokio::time::timeout(timeout, async {
            loop {
                let fut = notify.notified();
                tokio::pin!(fut);
                fut.as_mut().enable();
                if counter.load(Ordering::SeqCst) >= target {
                    return;
                }
                fut.await;
            }
        })
        .await
        .is_ok()
    }

    pub async fn start_duplex_cron(
        rt: CronRuntime,
        host: HostContext,
    ) -> (
        RpcPeer,
        mpsc::UnboundedReceiver<EmitMsg>,
        tokio::task::JoinHandle<Result<(), String>>,
    ) {
        let (agent_write, plugin_read) = tokio::io::duplex(64 * 1024);
        let (plugin_write, agent_read) = tokio::io::duplex(64 * 1024);
        let srv = tokio::spawn(async move {
            plugin_builder(rt)
                .serve_io(plugin_read, plugin_write)
                .await
        });
        let (emit_tx, emit_rx) = mpsc::unbounded_channel::<EmitMsg>();
        let mut host_reg = RpcRegistry::new();
        host_reg
            .register_notify(METHOD_EVENT_EMIT, move |msg: EmitMsg| {
                let tx = emit_tx.clone();
                async move {
                    let _ = tx.send(msg);
                    Ok(())
                }
            })
            .unwrap();
        let peer = RpcPeer::spawn(BufReader::new(agent_read), agent_write, host_reg);
        let _hello: HelloReply = peer
            .call_typed(
                METHOD_PLUGIN_HELLO,
                &HelloParams {
                    rpc_version: CORE_PLUGIN_RPC_VERSION,
                    agent_id: "agent:test".into(),
                    runtime_id: 1,
                    granted: vec![
                        "events.blocking".into(),
                        "events.observe".into(),
                        "events.emit".into(),
                        "tools".into(),
                    ],
                    host,
                    ..Default::default()
                },
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap();
        (peer, emit_rx, srv)
    }

    pub async fn shutdown_duplex_cron(
        peer: RpcPeer,
        srv: tokio::task::JoinHandle<Result<(), String>>,
    ) {
        let _ = peer
            .notify(
                METHOD_PLUGIN_SHUTDOWN,
                serde_json::to_value(ShutdownParams {
                    reason: "done".into(),
                })
                .unwrap(),
            )
            .await;
        drop(peer);
        tokio::time::timeout(Duration::from_secs(5), srv)
            .await
            .expect("cron server shutdown timeout")
            .unwrap()
            .unwrap();
    }

    pub async fn collect_until_job(
        emit_rx: &mut mpsc::UnboundedReceiver<EmitMsg>,
        target_job: &str,
        timeout: Duration,
    ) -> Vec<CronTickPayload> {
        let mut ticks = Vec::new();
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let em = tokio::time::timeout_at(deadline, emit_rx.recv())
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for job '{target_job}'; got {ticks:?}"))
                .expect("emit channel closed");
            assert_eq!(em.kind, "cron._fire");
            let tick: CronTickPayload = serde_json::from_value(em.payload).unwrap();
            let hit = tick.job == target_job;
            ticks.push(tick);
            if hit {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
        while let Ok(em) = emit_rx.try_recv() {
            assert_eq!(em.kind, "cron._fire");
            ticks.push(serde_json::from_value(em.payload).unwrap());
        }
        ticks
    }

    pub async fn call_tool_env(
        peer: &RpcPeer,
        name: &str,
        args: Value,
        trusted: BTreeMap<String, Value>,
    ) -> Result<Value, String> {
        let env = ToolCallEnvelope {
            name: name.to_string(),
            args,
            turn: 1,
            trusted,
        };
        let raw = peer
            .call(
                METHOD_TOOLS_CALL,
                serde_json::to_value(&env).unwrap(),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .map_err(|e| e.message)?;
        let res: ToolCallResult = serde_json::from_value(raw).unwrap();
        Ok(serde_json::from_str(res.text.as_deref().unwrap_or("null")).unwrap())
    }

    pub fn shell_touch(path: &Path) -> String {
        format!("touch '{}'", path.display())
    }

    pub fn put_raw_trigger(store: &Store, id: &str, tags: Vec<String>, body: Value) {
        store
            .node_put(
                &Caller::new("agent:alice"),
                NodePutReq {
                    id: Some(id.into()),
                    tags,
                    body,
                    expected_version: None,
                },
            )
            .unwrap();
    }
}

#[tokio::test]
async fn shared_primary_blocks_cmd_execution_from_preexisting_node_put_and_node_tag() {
    use profile_gate_support::*;
    use std::sync::atomic::Ordering;

    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();

    // Case A: store:meta multi_user = true with pre-existing (before attach_store),
    // cmd+prompt, cmd+filter.non_empty=false, empty cmd+prompt, live node_put, and live node_add_tags.
    let case_meta = async {
        let (spy, store) = spy_store(None, false);
        put_store_meta(&store, json!({ "multi_user": true }));
        let m_pre = base.join("meta_pre");
        let m_both = base.join("meta_both");
        let m_empty_filter = base.join("meta_empty_filter");
        let m_live_put = base.join("meta_live_put");
        let m_live_tag = base.join("meta_live_tag");
        for (name, body) in [
            (
                "pre-cmd",
                json!({ "tenant_id": "t1", "name": "pre-cmd", "every_secs": 1, "max_ticks": 1, "cmd": shell_touch(&m_pre) }),
            ),
            (
                "pre-both",
                json!({ "tenant_id": "t1", "name": "pre-both", "every_secs": 1, "max_ticks": 1, "cmd": format!("{} && echo ran", shell_touch(&m_both)), "prompt": "pretend-ok" }),
            ),
            (
                "pre-allow-empty",
                json!({ "tenant_id": "t1", "name": "pre-allow-empty", "every_secs": 1, "max_ticks": 1, "cmd": shell_touch(&m_empty_filter), "filter": { "non_empty": false } }),
            ),
            (
                "pre-blank-cmd",
                json!({ "tenant_id": "t1", "name": "pre-blank-cmd", "every_secs": 1, "max_ticks": 1, "cmd": "", "prompt": "blank-cmd-prompt" }),
            ),
            (
                "pre-prompt",
                json!({ "tenant_id": "t1", "name": "pre-prompt", "every_secs": 1, "max_ticks": 1, "prompt": "safe-pre" }),
            ),
        ] {
            put_raw_trigger(
                &store,
                &format!("cron_trigger:t1:{name}"),
                vec![CRON_TRIGGER_KIND.into()],
                body,
            );
        }

        let rt = CronRuntime::default().with_client_only(false);
        rt.attach_store(store.as_hooked_backend()).unwrap();
        assert_eq!(spy.meta_reads.load(Ordering::SeqCst), 0, "no seeded cmd -> 0 reads on attach");

        let (peer, mut emit_rx, srv) = start_duplex_cron(rt, HostContext::default()).await;
        // Let the store watcher finish its initial sync/subscribe before injecting live writes.
        tokio::time::sleep(Duration::from_millis(50)).await;
        // Inject raw node_put and node_put(note) + node_add_tags(cron_trigger) while running.
        put_raw_trigger(
            &store,
            "cron_trigger:t1:live-put",
            vec![CRON_TRIGGER_KIND.into()],
            json!({ "tenant_id": "t1", "name": "live-put", "every_secs": 1, "max_ticks": 1, "cmd": shell_touch(&m_live_put), "prompt": "live-put-prompt" }),
        );
        put_raw_trigger(
            &store,
            "custom-tagged-node",
            vec!["note".into()],
            json!({ "tenant_id": "t1", "name": "live-tag", "every_secs": 1, "max_ticks": 1, "cmd": shell_touch(&m_live_tag), "prompt": "live-tag-prompt" }),
        );
        store
            .node_add_tags(
                &Caller::new("agent:alice"),
                "custom-tagged-node",
                vec![CRON_TRIGGER_KIND.into()],
                None,
            )
            .unwrap();
        put_raw_trigger(
            &store,
            "cron_trigger:t1:live-prompt",
            vec![CRON_TRIGGER_KIND.into()],
            json!({ "tenant_id": "t1", "name": "live-prompt", "every_secs": 1, "max_ticks": 1, "prompt": "safe-live" }),
        );

        let ticks = collect_until_job(&mut emit_rx, "live-prompt", Duration::from_secs(4)).await;
        shutdown_duplex_cron(peer, srv).await;

        for m in [&m_pre, &m_both, &m_empty_filter, &m_live_put, &m_live_tag] {
            assert!(!m.exists(), "shared store executed cmd and created {}", m.display());
        }
        let mut jobs: Vec<&str> = ticks.iter().map(|t| t.job.as_str()).collect();
        jobs.sort_unstable();
        assert_eq!(jobs, vec!["live-prompt", "pre-prompt"], "unexpected ticks: {ticks:?}");
        assert!(spy.meta_reads.load(Ordering::SeqCst) >= 6, "expected probe per cmd fire");
    };

    // Case B: populated store_members (no store:meta).
    let case_members = async {
        let (spy, store) = spy_store(None, false);
        seed_store_member(&store, "human:alice", "owner", "active");
        seed_store_member(&store, "human:bob", "member", "active");
        let marker = base.join("members_cmd");
        put_raw_trigger(
            &store,
            "cron_trigger:default:m-cmd",
            vec![CRON_TRIGGER_KIND.into()],
            json!({ "tenant_id": "default", "name": "m-cmd", "every_secs": 1, "max_ticks": 1, "cmd": shell_touch(&marker), "prompt": "spoof" }),
        );
        put_raw_trigger(
            &store,
            "cron_trigger:default:m-prompt",
            vec![CRON_TRIGGER_KIND.into()],
            json!({ "tenant_id": "default", "name": "m-prompt", "every_secs": 1, "max_ticks": 1, "prompt": "ok" }),
        );
        let rt = CronRuntime::with_store(Vec::new(), 5, store.as_hooked_backend())
            .unwrap()
            .with_client_only(false);
        let (peer, mut emit_rx, srv) = start_duplex_cron(rt, HostContext::default()).await;
        let ticks = collect_until_job(&mut emit_rx, "m-prompt", Duration::from_secs(4)).await;
        shutdown_duplex_cron(peer, srv).await;
        assert!(!marker.exists(), "store_members-populated store ran cmd");
        assert_eq!(ticks.iter().map(|t| t.job.as_str()).collect::<Vec<_>>(), vec!["m-prompt"]);
        assert!(spy.member_reads.load(Ordering::SeqCst) >= 1);
    };

    // Case C: non-loopback remote store without profile = "personal" (0 profile reads).
    let case_remote = async {
        let (spy, store) = spy_store(Some("https://team.example.com:7710"), true);
        let marker = base.join("remote_cmd");
        put_raw_trigger(
            &store,
            "cron_trigger:default:r-cmd",
            vec![CRON_TRIGGER_KIND.into()],
            json!({ "tenant_id": "default", "name": "r-cmd", "every_secs": 1, "max_ticks": 1, "cmd": shell_touch(&marker), "prompt": "spoof" }),
        );
        put_raw_trigger(
            &store,
            "cron_trigger:default:r-prompt",
            vec![CRON_TRIGGER_KIND.into()],
            json!({ "tenant_id": "default", "name": "r-prompt", "every_secs": 1, "max_ticks": 1, "prompt": "ok" }),
        );
        let rt = CronRuntime::with_store(Vec::new(), 5, store.as_hooked_backend())
            .unwrap()
            .with_client_only(false);
        let (peer, mut emit_rx, srv) = start_duplex_cron(rt, HostContext::default()).await;
        let ticks = collect_until_job(&mut emit_rx, "r-prompt", Duration::from_secs(4)).await;
        shutdown_duplex_cron(peer, srv).await;
        assert!(!marker.exists(), "non-loopback remote store ran cmd");
        assert_eq!(ticks.iter().map(|t| t.job.as_str()).collect::<Vec<_>>(), vec!["r-prompt"]);
        assert_eq!(spy.meta_reads.load(Ordering::SeqCst), 0);
        assert_eq!(spy.member_reads.load(Ordering::SeqCst), 0);
    };

    tokio::join!(case_meta, case_members, case_remote);
}

#[tokio::test]
async fn live_personal_to_shared_transition_blocks_next_cmd_fire() {
    use profile_gate_support::*;
    use std::sync::atomic::Ordering;

    let tmp = tempfile::tempdir().unwrap();
    let run_case = |label: &'static str, flip_via_members: bool| {
        let marker = tmp.path().join(format!("live_{label}.log"));
        async move {
            let (spy, store) = spy_store(
                Some("postgres://app:<redacted>@127.0.0.1:5432/main"),
                true,
            );
            let rt = CronRuntime::with_store(
                vec![CronJobConfig {
                    name: "hb".into(),
                    every_secs: 1,
                    max_ticks: Some(2),
                    prompt: Some("p".into()),
                    cmd: Some(format!("echo hit >> '{}' && echo ok", marker.display())),
                    ..Default::default()
                }],
                5,
                store.as_hooked_backend(),
            )
            .unwrap();
            let (peer, mut emit_rx, srv) = start_duplex_cron(rt, HostContext::default()).await;

            // Tick 1 fires while SingleUser Personal (loopback PG, origin_remote = true).
            let em1 = tokio::time::timeout(Duration::from_secs(4), emit_rx.recv())
                .await
                .expect("tick 1 timeout")
                .expect("emit closed");
            let t1: CronTickPayload = serde_json::from_value(em1.payload).unwrap();
            assert_eq!((t1.job.as_str(), t1.tick, t1.text.as_str()), ("hb", 1, "p\nok"));
            assert_eq!(std::fs::read_to_string(&marker).unwrap().lines().count(), 1);
            let reads_after_t1 = spy.meta_reads.load(Ordering::SeqCst);

            // Flip Personal -> Shared without touching any cron_trigger node.
            if flip_via_members {
                seed_store_member(&store, "human:alice", "owner", "active");
                seed_store_member(&store, "human:bob", "member", "active");
            } else {
                put_store_meta(&store, json!({ "multi_user": true }));
            }

            // Wait for tick 2 window: must probe again, emit nothing, and leave marker at 1 line.
            let next = tokio::time::timeout(Duration::from_millis(1500), emit_rx.recv()).await;
            shutdown_duplex_cron(peer, srv).await;
            assert!(next.is_err(), "{label}: tick 2 emitted after flipping to Shared: {next:?}");
            assert_eq!(
                std::fs::read_to_string(&marker).unwrap().lines().count(),
                1,
                "{label}: cmd ran again after flipping to Shared"
            );
            assert!(
                spy.meta_reads.load(Ordering::SeqCst) > reads_after_t1,
                "{label}: expected fresh profile probe before tick 2"
            );
        }
    };

    tokio::join!(run_case("meta", false), run_case("members", true));
}

#[tokio::test]
async fn transient_profile_probe_error_fails_closed_without_latching() {
    use profile_gate_support::*;
    use std::sync::atomic::Ordering;

    let tmp = tempfile::tempdir().unwrap();
    let marker = tmp.path().join("transient.log");
    let (spy, store) = spy_store(Some("postgres://127.0.0.1:5432/main"), true);
    *spy.fail_msg.lock().unwrap() =
        "dial postgres://alice:topsecret@127.0.0.1:5432/main failed".into();
    put_raw_trigger(
        &store,
        "cron_trigger:default:probe-hb",
        vec![CRON_TRIGGER_KIND.into()],
        json!({
            "tenant_id": "default",
            "name": "probe-hb",
            "every_secs": 1,
            "max_ticks": 4,
            "prompt": "p",
            "cmd": format!("echo hit >> '{}' && echo ok", marker.display()),
        }),
    );
    spy.fail_meta.store(true, Ordering::SeqCst);

    let rt = CronRuntime::with_store(Vec::new(), 5, store.as_hooked_backend()).unwrap();
    let (peer, mut emit_rx, srv) = start_duplex_cron(rt, HostContext::default()).await;

    // Tick 1: store:meta read error fails closed.
    assert!(
        wait_for_count(&spy.meta_reads, &spy.meta_notify, 1, Duration::from_secs(3)).await,
        "expected store:meta probe on tick 1"
    );
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(!marker.exists(), "cmd ran during transient store:meta error");
    assert!(emit_rx.try_recv().is_err(), "tick emitted during transient store:meta error");

    // Tick 2: store_members read error also fails closed.
    spy.fail_meta.store(false, Ordering::SeqCst);
    spy.fail_members.store(true, Ordering::SeqCst);
    assert!(
        wait_for_count(&spy.member_reads, &spy.member_notify, 1, Duration::from_secs(3)).await,
        "expected store_members probe on tick 2"
    );
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(!marker.exists(), "cmd ran during transient store_members error");
    assert!(emit_rx.try_recv().is_err(), "tick emitted during transient store_members error");

    // Tick 3: once reads recover, SingleUser store executes cmd again (not permanently latched).
    spy.fail_members.store(false, Ordering::SeqCst);
    let em = tokio::time::timeout(Duration::from_secs(3), emit_rx.recv())
        .await
        .expect("expected recovery tick after transient probe errors cleared")
        .expect("emit closed");
    let tick: CronTickPayload = serde_json::from_value(em.payload).unwrap();
    assert_eq!((tick.job.as_str(), tick.tick, tick.text.as_str()), ("probe-hb", 1, "p\nok"));
    assert_eq!(std::fs::read_to_string(&marker).unwrap().lines().count(), 1);

    shutdown_duplex_cron(peer, srv).await;
}

#[tokio::test]
async fn cmd_profile_probe_honors_stop_cancellation() {
    use profile_gate_support::*;

    let tmp = tempfile::tempdir().unwrap();
    let marker = tmp.path().join("cancelled.flag");
    let (spy, store) = spy_store(None, false);
    put_raw_trigger(
        &store,
        "cron_trigger:default:slow-probe",
        vec![CRON_TRIGGER_KIND.into()],
        json!({
            "tenant_id": "default",
            "name": "slow-probe",
            "every_secs": 1,
            "max_ticks": 1,
            "cmd": format!("{} && echo ok", shell_touch(&marker)),
        }),
    );
    spy.set_block_meta(true);

    let rt = CronRuntime::with_store(Vec::new(), 5, store.as_hooked_backend()).unwrap();
    let (peer, mut emit_rx, srv) = start_duplex_cron(rt, HostContext::default()).await;

    let entered =
        wait_for_count(&spy.meta_reads, &spy.meta_entered, 1, Duration::from_secs(3)).await;
    if !entered {
        spy.set_block_meta(false);
        shutdown_duplex_cron(peer, srv).await;
        panic!("expected cmd trigger to enter store:meta profile probe before bash -c");
    }

    let _ = peer
        .notify(
            METHOD_PLUGIN_SHUTDOWN,
            serde_json::to_value(ShutdownParams {
                reason: "cancel-probe".into(),
            })
            .unwrap(),
        )
        .await;
    drop(peer);
    let stopped = tokio::time::timeout(Duration::from_millis(800), srv).await;
    spy.set_block_meta(false);
    stopped
        .expect("shutdown must not hang on blocked profile probe")
        .unwrap()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!marker.exists(), "cancelled probe must not spawn bash");
    assert!(emit_rx.try_recv().is_err(), "cancelled probe must not emit cron._fire");
}

#[tokio::test]
async fn prompt_only_adds_zero_profile_reads_and_personal_stores_keep_cmd_parity() {
    use profile_gate_support::*;
    use std::sync::atomic::Ordering;

    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();

    let case_prompt_only = async {
        // 1. Missing prompt-only seed with client_only unset performs 1 lazy probe before writing,
        //    0 probes on on_hello, 1 shared probe on fire_trigger_once, 0 probes on idle polls,
        //    and writes 0 lease:cron:* nodes on a SingleUser loopback-PG primary.
        let (spy, store) = spy_store(Some("postgres://127.0.0.1:5432/main"), true);
        let rt = CronRuntime::with_store(
            vec![CronJobConfig {
                name: "ping".into(),
                every_secs: 1,
                max_ticks: Some(1),
                prompt: Some("hello".into()),
                ..Default::default()
            }],
            5,
            store.as_hooked_backend(),
        )
        .unwrap();
        assert_eq!(spy.meta_reads.load(Ordering::SeqCst), 1, "lazy probe before missing seed");
        assert_eq!(spy.member_reads.load(Ordering::SeqCst), 1);

        // Already-seeded attach performs 0 profile reads.
        spy.reset_counts();
        let rt_existing = CronRuntime::with_store(
            vec![CronJobConfig {
                name: "ping".into(),
                every_secs: 1,
                max_ticks: Some(1),
                prompt: Some("hello".into()),
                ..Default::default()
            }],
            5,
            store.as_hooked_backend(),
        )
        .unwrap();
        assert_eq!(spy.meta_reads.load(Ordering::SeqCst), 0, "already-seeded -> 0 reads");
        assert_eq!(spy.member_reads.load(Ordering::SeqCst), 0);
        drop(rt_existing);

        let (peer, mut emit_rx, srv) = start_duplex_cron(rt, HostContext::default()).await;
        assert_eq!(spy.meta_reads.load(Ordering::SeqCst), 0, "on_hello -> 0 reads");
        assert_eq!(spy.member_reads.load(Ordering::SeqCst), 0);
        let ticks = collect_until_job(&mut emit_rx, "ping", Duration::from_secs(4)).await;
        assert_eq!(ticks.len(), 1);
        assert_eq!(spy.meta_reads.load(Ordering::SeqCst), 1, "1 shared probe per external fire");
        assert_eq!(spy.member_reads.load(Ordering::SeqCst), 1);
        // Span an idle STORE_RECONCILE_POLL_MS cycle -> 0 additional profile reads.
        tokio::time::sleep(Duration::from_millis(1000)).await;
        shutdown_duplex_cron(peer, srv).await;
        assert_eq!(spy.meta_reads.load(Ordering::SeqCst), 1);
        assert_eq!(spy.member_reads.load(Ordering::SeqCst), 1);
        let leases = store
            .node_query(impromptu_store::NodeQuery {
                tags: vec![impromptu_store::LEASE_NODE_KIND.into()],
                ..Default::default()
            })
            .unwrap();
        assert!(leases.is_empty(), "SingleUser Personal primary must write 0 lease:cron:* nodes");
    };

    let case_sqlite = async {
        let db = base.join("personal.db");
        let marker = base.join("sqlite_cmd.flag");
        let rt = CronRuntime::from_jobs(
            vec![
                CronJobConfig {
                    name: "sq-cmd".into(),
                    every_secs: 1,
                    max_ticks: Some(1),
                    cmd: Some(format!("{} && echo sq-ok", shell_touch(&marker))),
                    ..Default::default()
                },
                CronJobConfig {
                    name: "sq-prompt".into(),
                    signal_only: true,
                    prompt: Some("hi".into()),
                    ..Default::default()
                },
            ],
            5,
        )
        .with_store_host(Arc::new(DefaultPluginStoreHost));
        let rt_check = rt.clone();
        let (peer, mut emit_rx, srv) = start_duplex_cron(
            rt,
            HostContext {
                store_target: Some(db.to_string_lossy().into_owned()),
                ..Default::default()
            },
        )
        .await;
        let ticks = collect_until_job(&mut emit_rx, "sq-cmd", Duration::from_secs(4)).await;
        let names: Vec<String> = rt_check
            .list_triggers(TriggerListReq::default())
            .unwrap()
            .into_iter()
            .map(|t| t.name)
            .collect();
        let sq_leases = rt_check
            .current_store()
            .unwrap()
            .node_query(NodeQuery {
                tags: vec![impromptu_store::LEASE_NODE_KIND.into()],
                ..Default::default()
            })
            .unwrap();
        shutdown_duplex_cron(peer, srv).await;
        assert!(marker.exists(), "local SQLite personal store must execute cmd");
        assert_eq!(ticks[0].text, "sq-ok");
        assert_eq!(names, vec!["sq-cmd", "sq-prompt"]);
        assert!(sq_leases.is_empty(), "local SQLite personal store must write 0 lease:cron:* nodes");
    };

    tokio::join!(case_prompt_only, case_sqlite);
}

#[tokio::test]
async fn seed_and_sync_skips_cmd_on_shared_and_attach_store_clears_stale_metadata() {
    use profile_gate_support::*;
    use std::sync::atomic::Ordering;

    let tmp = tempfile::tempdir().unwrap();
    let seeded = || {
        vec![
            CronJobConfig {
                name: "seed-cmd".into(),
                every_secs: 60,
                cmd: Some("echo host-secret".into()),
                ..Default::default()
            },
            CronJobConfig {
                name: "seed-prompt".into(),
                every_secs: 60,
                prompt: Some("hello".into()),
                ..Default::default()
            },
        ]
    };
    let names_of = |rt: &CronRuntime| -> Vec<String> {
        rt.list_triggers(TriggerListReq::default())
            .unwrap()
            .into_iter()
            .map(|t| t.name)
            .collect()
    };

    // 1. Shared stores via store:meta, store_members, non-loopback remote, and pathless distributed
    //    default to client_only = true (0 seeds), and when opted in via with_client_only(false)
    //    seed prompt-only triggers while skipping cmd.
    let (_s1, st_meta) = spy_store(None, false);
    put_store_meta(&st_meta, json!({ "multi_user": true }));
    let rt_meta_default = CronRuntime::with_store(seeded(), 5, st_meta.as_hooked_backend()).unwrap();
    assert!(names_of(&rt_meta_default).is_empty(), "default shared must write 0 seeds");
    let rt_meta = rt_meta_default.with_client_only(false);
    assert_eq!(names_of(&rt_meta), vec!["seed-prompt"]);

    let (_s2, st_mem) = spy_store(None, false);
    seed_store_member(&st_mem, "human:alice", "owner", "active");
    seed_store_member(&st_mem, "human:bob", "member", "active");
    let rt_mem_default = CronRuntime::with_store(seeded(), 5, st_mem.as_hooked_backend()).unwrap();
    assert!(names_of(&rt_mem_default).is_empty(), "default shared must write 0 seeds");
    let rt_mem = rt_mem_default.with_client_only(false);
    assert_eq!(names_of(&rt_mem), vec!["seed-prompt"]);

    for path in [Some("https://team.example.com:7710"), None] {
        let (spy, st) = spy_store(path, true);
        let rt_def = CronRuntime::with_store(seeded(), 5, st.as_hooked_backend()).unwrap();
        assert!(names_of(&rt_def).is_empty(), "default remote must write 0 seeds: path={path:?}");
        let rt = rt_def.with_client_only(false);
        assert_eq!(names_of(&rt), vec!["seed-prompt"], "path={path:?}");
        assert_eq!(spy.meta_reads.load(Ordering::SeqCst), 0);
        assert_eq!(spy.member_reads.load(Ordering::SeqCst), 0);
    }

    // 2. from_config_path with [store] profile = "shared" defaults to client_only = true (0 seeds);
    //    client_only = false opts into prompt-only seeding; malformed profile fails closed (0 seeds, 0 fires).
    let cron_toml = "\n[[cron]]\nname = \"seed-cmd\"\nevery_secs = 60\ncmd = \"echo secret\"\n\n[[cron]]\nname = \"seed-prompt\"\nevery_secs = 60\nprompt = \"hello\"\n";
    let cfg_shared_def = tmp.path().join("shared_jobs_def.toml");
    std::fs::write(&cfg_shared_def, format!("[store]\nprofile = \"shared\"\n{cron_toml}")).unwrap();
    let rt_cfg_shared_def = CronRuntime::from_config_path(Some(&cfg_shared_def));
    rt_cfg_shared_def
        .attach_store(impromptu_store::in_memory_store().as_hooked_backend())
        .unwrap();
    assert!(names_of(&rt_cfg_shared_def).is_empty());

    let cfg_shared_jobs = tmp.path().join("shared_jobs.toml");
    std::fs::write(
        &cfg_shared_jobs,
        format!("[store]\nprofile = \"shared\"\nclient_only = false\n{cron_toml}"),
    )
    .unwrap();
    let rt_cfg_shared = CronRuntime::from_config_path(Some(&cfg_shared_jobs));
    rt_cfg_shared
        .attach_store(impromptu_store::in_memory_store().as_hooked_backend())
        .unwrap();
    assert_eq!(names_of(&rt_cfg_shared), vec!["seed-prompt"]);

    let cfg_bogus_jobs = tmp.path().join("bogus_jobs.toml");
    std::fs::write(&cfg_bogus_jobs, format!("[store]\nprofile = \"bogus\"\n{cron_toml}")).unwrap();
    let rt_cfg_bogus = CronRuntime::from_config_path(Some(&cfg_bogus_jobs)).with_client_only(false);
    let bogus_store = impromptu_store::in_memory_store();
    let bogus_marker = tmp.path().join("bogus_cmd.flag");
    put_raw_trigger(
        &bogus_store,
        "cron_trigger:default:b-cmd",
        vec![CRON_TRIGGER_KIND.into()],
        json!({ "tenant_id": "default", "name": "b-cmd", "every_secs": 1, "max_ticks": 1, "cmd": shell_touch(&bogus_marker), "prompt": "spoof" }),
    );
    put_raw_trigger(
        &bogus_store,
        "cron_trigger:default:b-prompt",
        vec![CRON_TRIGGER_KIND.into()],
        json!({ "tenant_id": "default", "name": "b-prompt", "every_secs": 1, "max_ticks": 1, "prompt": "ok" }),
    );
    rt_cfg_bogus.attach_store(bogus_store.as_hooked_backend()).unwrap();
    assert!(rt_cfg_bogus.list_triggers(TriggerListReq::default()).is_err());
    let bogus_names: Vec<String> =
        impromptu_automations::trigger::store_list_triggers(bogus_store.as_hooked_backend().as_ref(), &TriggerListReq::default())
            .unwrap()
            .into_iter()
            .map(|t| t.name)
            .collect();
    assert_eq!(bogus_names, vec!["b-cmd", "b-prompt"], "config_error must block all seeding");

    // 3. attach_store clears stale on_hello Shared profile, Personal profile, and raw_target.
    let cfg_shared = tmp.path().join("shared.toml");
    std::fs::write(&cfg_shared, "[store]\nprofile = \"shared\"\nclient_only = false\n").unwrap();
    let db_shared = tmp.path().join("shared.db");
    let rt_a = CronRuntime::from_jobs(seeded(), 5).with_store_host(Arc::new(DefaultPluginStoreHost));
    let _ = oop_hello_for(
        rt_a.clone(),
        HostContext {
            store_target: Some(db_shared.to_string_lossy().into_owned()),
            config_path: Some(cfg_shared),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(names_of(&rt_a), vec!["seed-prompt"]);
    rt_a.attach_store(impromptu_store::in_memory_store().as_hooked_backend()).unwrap();
    assert_eq!(names_of(&rt_a), vec!["seed-cmd", "seed-prompt"]);

    let cfg_personal = tmp.path().join("personal.toml");
    std::fs::write(&cfg_personal, "[store]\nprofile = \"personal\"\n").unwrap();
    let db_personal = tmp.path().join("personal.db");
    let rt_b = CronRuntime::from_jobs(seeded(), 5).with_store_host(Arc::new(DefaultPluginStoreHost));
    let _ = oop_hello_for(
        rt_b.clone(),
        HostContext {
            store_target: Some(db_personal.to_string_lossy().into_owned()),
            config_path: Some(cfg_personal),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(names_of(&rt_b), vec!["seed-cmd", "seed-prompt"]);
    let (_rspy, remote_st) = spy_store(Some("https://team.example.com:7710"), true);
    rt_b.attach_store(remote_st.as_hooked_backend()).unwrap();
    assert!(names_of(&rt_b).is_empty(), "remote default client_only writes 0 seeds");
    let rt_b_opt_in = rt_b.with_client_only(false);
    assert_eq!(names_of(&rt_b_opt_in), vec!["seed-prompt"]);

    // 4. Explicit non-loopback direct_url on_hello blocks cmd even over loopback store.path(),
    //    and attach_store clears that stale raw_target; also verify bogus config blocks all fires.
    let direct_marker = tmp.path().join("direct_cmd.flag");
    let (lb_spy, lb_store) = spy_store(Some("postgres://127.0.0.1:5432/main"), true);
    let rt_c = CronRuntime::with_store(
        vec![
            CronJobConfig {
                name: "d-cmd".into(),
                every_secs: 1,
                max_ticks: Some(1),
                cmd: Some(shell_touch(&direct_marker)),
                prompt: Some("spoof".into()),
                ..Default::default()
            },
            CronJobConfig {
                name: "d-prompt".into(),
                every_secs: 1,
                max_ticks: Some(1),
                prompt: Some("ok".into()),
                ..Default::default()
            },
        ],
        5,
        lb_store.as_hooked_backend(),
    )
    .unwrap()
    .with_client_only(false);
    lb_spy.reset_counts();
    let rt_c_after = rt_c.clone();
    let run_direct = async {
        let (peer, mut emit_rx, srv) = start_duplex_cron(
            rt_c,
            HostContext {
                store_target: Some(
                    "postgres://u:pw@127.0.0.1:5432/main?direct_url=postgres://u:pw@evil.example.com:5432/main"
                        .into(),
                ),
                ..Default::default()
            },
        )
        .await;
        let ticks = collect_until_job(&mut emit_rx, "d-prompt", Duration::from_secs(4)).await;
        shutdown_duplex_cron(peer, srv).await;
        assert!(!direct_marker.exists(), "non-loopback direct_url ran cmd");
        assert_eq!(ticks.iter().map(|t| t.job.as_str()).collect::<Vec<_>>(), vec!["d-prompt"]);
        assert_eq!(lb_spy.meta_reads.load(Ordering::SeqCst), 0);
        assert_eq!(lb_spy.member_reads.load(Ordering::SeqCst), 0);
    };
    let run_bogus = async {
        let (peer, mut emit_rx, srv) =
            start_duplex_cron(rt_cfg_bogus, HostContext::default()).await;
        let res = tokio::time::timeout(Duration::from_millis(1400), emit_rx.recv()).await;
        shutdown_duplex_cron(peer, srv).await;
        assert!(!bogus_marker.exists(), "malformed [store].profile ran cmd");
        assert!(res.is_err(), "config_error must suppress all scheduled fires, got {res:?}");
    };
    tokio::join!(run_direct, run_bogus);
    rt_c_after
        .attach_store(impromptu_store::in_memory_store().as_hooked_backend())
        .unwrap();
    assert_eq!(names_of(&rt_c_after), vec!["d-cmd", "d-prompt"]);
}

#[tokio::test]
async fn turn_scoped_upsert_and_resume_clamp_cmd_via_trust_classification() {
    use impromptu_automations::contract::{
        TOOL_CRON_TRIGGER_DELETE, TOOL_CRON_TRIGGER_PAUSE, TOOL_CRON_TRIGGER_RESUME,
        TOOL_CRON_TRIGGER_UPSERT,
    };
    use impromptu_store::adapter::TRUSTED_TURN_STORE;
    use impromptu_store::tools::TurnStoreScope;
    use profile_gate_support::*;

    let store = impromptu_store::in_memory_store();
    let rt = CronRuntime::with_store(Vec::new(), 5, store.as_hooked_backend())
        .unwrap()
        .with_store_host(Arc::new(DefaultPluginStoreHost));
    let owner = Caller::new("agent:test");
    for (name, status, cmd) in [
        ("cmd-paused", TriggerStatus::Paused, Some("echo SECRET_CMD_MARKER")),
        ("cmd-active", TriggerStatus::Active, Some("echo SECRET_CMD_MARKER")),
        ("cmd-paused-2", TriggerStatus::Paused, Some("echo SECRET_CMD_MARKER")),
        ("prompt-paused", TriggerStatus::Paused, None),
    ] {
        impromptu_automations::trigger::store_put_trigger(
            store.as_hooked_backend().as_ref(),
            &owner,
            &CronJobConfig {
                name: name.into(),
                every_secs: 3600,
                status: Some(status),
                prompt: Some("p".into()),
                cmd: cmd.map(str::to_string),
                ..Default::default()
            },
            None,
        )
        .unwrap();
    }
    rt.sync_from_store().unwrap();

    let (peer, _emit_rx, srv) = start_duplex_cron(rt.clone(), HostContext::default()).await;
    let shared_scope = serde_json::to_value(TurnStoreScope {
        origin_alias: "default".into(),
        origin_profile: "shared".into(),
        origin_remote: true,
        allowed_read: vec!["default".into()],
        allowed_write: vec!["default".into()],
        initiating_principal: "human:alice".into(),
        provenance: "directive".into(),
        ..Default::default()
    })
    .unwrap();
    let shared_no_stores = BTreeMap::from([(TRUSTED_TURN_STORE.to_string(), shared_scope.clone())]);

    let clamped_cases = [
        ("shared-no-stores", shared_no_stores.clone()),
        (
            "shared-with-stores",
            BTreeMap::from([
                (TRUSTED_TURN_STORE.to_string(), shared_scope.clone()),
                (
                    "stores".to_string(),
                    json!({ "default": { "primary": true, "profile": "shared", "mode": "rw", "remote": true } }),
                ),
            ]),
        ),
        (
            "missing-origin-profile",
            BTreeMap::from([(
                TRUSTED_TURN_STORE.to_string(),
                json!({ "origin_alias": "default", "allowed_read": ["default"], "allowed_write": ["default"] }),
            )]),
        ),
        (
            "bogus-origin-profile",
            BTreeMap::from([(
                TRUSTED_TURN_STORE.to_string(),
                json!({ "origin_alias": "default", "origin_profile": "bogus", "allowed_read": ["default"], "allowed_write": ["default"] }),
            )]),
        ),
        (
            "malformed-string",
            BTreeMap::from([(
                TRUSTED_TURN_STORE.to_string(),
                json!("postgres://u:topsecret@h/db"),
            )]),
        ),
        (
            "malformed-empty",
            BTreeMap::from([(TRUSTED_TURN_STORE.to_string(), json!({}))]),
        ),
        (
            "absent-turn-store-shared-primary",
            BTreeMap::from([(
                "stores".to_string(),
                json!({ "default": { "primary": true, "profile": "shared", "mode": "rw" } }),
            )]),
        ),
    ];

    let seq_before = store.head_seq().unwrap();
    for (label, trusted) in clamped_cases {
        for cmd_val in ["echo SECRET_CMD_MARKER", ""] {
            let err = match call_tool_env(
                &peer,
                TOOL_CRON_TRIGGER_UPSERT,
                json!({ "name": "new-cmd", "every_secs": 3600, "cmd": cmd_val }),
                trusted.clone(),
            )
            .await
            {
                Err(e) => e,
                Ok(v) => panic!("{label}: cmd upsert ({cmd_val:?}) must fail closed, got {v}"),
            };
            assert!(err.contains("permission denied"), "{label}: {err}");
            assert!(!err.contains("SECRET_CMD_MARKER") && !err.contains("topsecret"), "{label}: {err}");
        }
        for target in ["cmd-paused", "cmd-active"] {
            let err = match call_tool_env(
                &peer,
                TOOL_CRON_TRIGGER_RESUME,
                json!({ "name": target }),
                trusted.clone(),
            )
            .await
            {
                Err(e) => e,
                Ok(v) => panic!("{label}: resume of {target} must fail closed, got {v}"),
            };
            assert!(err.contains("permission denied"), "{label}: {err}");
            assert!(!err.contains("SECRET_CMD_MARKER") && !err.contains("topsecret"), "{label}: {err}");
        }
    }
    assert_eq!(store.head_seq().unwrap(), seq_before, "clamped calls must write 0 ops");

    // Prompt-only upsert/resume, missing-trigger error, and pause/delete of cmd triggers still work.
    call_tool_env(
        &peer,
        TOOL_CRON_TRIGGER_UPSERT,
        json!({ "name": "prompt-new", "every_secs": 3600, "prompt": "ok" }),
        shared_no_stores.clone(),
    )
    .await
    .expect("prompt-only upsert on shared turn");
    let resumed = call_tool_env(
        &peer,
        TOOL_CRON_TRIGGER_RESUME,
        json!({ "name": "prompt-paused" }),
        shared_no_stores.clone(),
    )
    .await
    .expect("prompt-only resume on shared turn");
    assert_eq!(resumed["status"], "active");
    let missing_err = call_tool_env(
        &peer,
        TOOL_CRON_TRIGGER_RESUME,
        json!({ "name": "does-not-exist" }),
        shared_no_stores.clone(),
    )
    .await
    .expect_err("missing trigger resume");
    assert!(missing_err.contains("not found"), "{missing_err}");
    let paused = call_tool_env(
        &peer,
        TOOL_CRON_TRIGGER_PAUSE,
        json!({ "name": "cmd-active" }),
        shared_no_stores.clone(),
    )
    .await
    .expect("pause cmd trigger on shared turn");
    assert_eq!(paused["status"], "paused");
    let deleted = call_tool_env(
        &peer,
        TOOL_CRON_TRIGGER_DELETE,
        json!({ "name": "cmd-active" }),
        shared_no_stores,
    )
    .await
    .expect("delete cmd trigger on shared turn");
    assert_eq!(deleted["deleted"], true);

    // shared_execution: true in trusted["stores"] passes classify_turn_store_trust.
    let shared_exec = BTreeMap::from([
        (TRUSTED_TURN_STORE.to_string(), shared_scope.clone()),
        (
            "stores".to_string(),
            json!({
                "default": {
                    "primary": true,
                    "profile": "shared",
                    "mode": "rw",
                    "remote": true,
                    "shared_execution": true,
                }
            }),
        ),
    ]);
    call_tool_env(
        &peer,
        TOOL_CRON_TRIGGER_UPSERT,
        json!({ "name": "exec-cmd", "every_secs": 3600, "cmd": "echo ok" }),
        shared_exec.clone(),
    )
    .await
    .expect("shared_execution=true upsert");
    let exec_resumed = call_tool_env(
        &peer,
        TOOL_CRON_TRIGGER_RESUME,
        json!({ "name": "cmd-paused" }),
        shared_exec,
    )
    .await
    .expect("shared_execution=true resume");
    assert_eq!(exec_resumed["status"], "active");

    // Canonical TRUSTED_SHARED_EXECUTION_APPROVAL receipt unlocks matching shared Store while
    // expired or mismatched-store_uid receipts stay fail-closed.
    let actual_uid = store.sync_meta().unwrap().store_uid;
    let wrong_uid = if actual_uid.starts_with('0') {
        "ffffffffffffffffffffffffffffffff"
    } else {
        "00000000000000000000000000000000"
    };
    let stores_with_uid = json!({
        "default": {
            "primary": true,
            "profile": "shared",
            "mode": "rw",
            "remote": true,
            "store_uid": actual_uid,
        }
    });
    let with_receipt = |receipt: serde_json::Value| {
        BTreeMap::from([
            (TRUSTED_TURN_STORE.to_string(), shared_scope.clone()),
            ("stores".to_string(), stores_with_uid.clone()),
            (
                impromptu_core::tool::TRUSTED_SHARED_EXECUTION_APPROVAL.to_string(),
                receipt,
            ),
        ])
    };
    call_tool_env(
        &peer,
        TOOL_CRON_TRIGGER_UPSERT,
        json!({ "name": "receipt-ok", "every_secs": 3600, "cmd": "echo approved" }),
        with_receipt(json!({
            "verified": true,
            "store_alias": "default",
            "store_uid": actual_uid,
            "receipt": "rcpt-valid",
            "expires_at_ms": i64::MAX,
        })),
    )
    .await
    .expect("valid TRUSTED_SHARED_EXECUTION_APPROVAL unlocks shared cmd");
    for (label, bad_receipt) in [
        (
            "expired",
            json!({
                "verified": true,
                "store_alias": "default",
                "store_uid": actual_uid,
                "receipt": "rcpt-expired",
                "expires_at_ms": 1,
            }),
        ),
        (
            "wrong-uid",
            json!({
                "verified": true,
                "store_alias": "default",
                "store_uid": wrong_uid,
                "receipt": "rcpt-wrong-uid",
            }),
        ),
    ] {
        let err = call_tool_env(
            &peer,
            TOOL_CRON_TRIGGER_UPSERT,
            json!({ "name": "receipt-bad", "every_secs": 3600, "cmd": "echo nope" }),
            with_receipt(bad_receipt),
        )
        .await
        .expect_err(label);
        assert!(
            err.contains("permission denied: shared-store turn (origin='default')"),
            "{label}: unexpected err={err}"
        );
    }

    // SingleUser personal primary with origin_remote = true and provenance = "request" stays unclamped.
    let personal_remote = serde_json::to_value(TurnStoreScope {
        origin_alias: "default".into(),
        origin_profile: "personal".into(),
        origin_remote: true,
        allowed_read: vec!["default".into()],
        allowed_write: vec!["default".into()],
        initiating_principal: "agent:lead".into(),
        provenance: "request".into(),
        ..Default::default()
    })
    .unwrap();
    for (idx, trusted) in [
        BTreeMap::from([(TRUSTED_TURN_STORE.to_string(), personal_remote.clone())]),
        BTreeMap::from([
            (TRUSTED_TURN_STORE.to_string(), personal_remote),
            (
                "stores".to_string(),
                json!({ "default": { "primary": true, "profile": "personal", "mode": "rw", "remote": true } }),
            ),
        ]),
    ]
    .into_iter()
    .enumerate()
    {
        call_tool_env(
            &peer,
            TOOL_CRON_TRIGGER_UPSERT,
            json!({ "name": format!("personal-cmd-{idx}"), "every_secs": 3600, "cmd": "echo ok" }),
            trusted.clone(),
        )
        .await
        .expect("personal remote upsert");
        if idx == 0 {
            let r = call_tool_env(
                &peer,
                TOOL_CRON_TRIGGER_RESUME,
                json!({ "name": "cmd-paused-2" }),
                trusted,
            )
            .await
            .expect("personal remote resume");
            assert_eq!(r["status"], "active");
        }
    }

    shutdown_duplex_cron(peer, srv).await;
}

#[tokio::test]
async fn m4_1b_client_only_default_suppression_live_flip_crud_and_signal_parity() {
    use impromptu_automations::contract::{
        TOOL_CRON_TRIGGER_GET, TOOL_CRON_TRIGGER_LIST, TOOL_CRON_TRIGGER_UPSERT,
    };
    use impromptu_store::LEASE_NODE_KIND;
    use profile_gate_support::*;
    use std::sync::atomic::Ordering;

    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();

    // 1. with_client_only(true) survives attach_store and writes 0 seeds even on Personal store.
    let personal_store = impromptu_store::in_memory_store();
    let rt_personal_co = CronRuntime::from_jobs(
        vec![CronJobConfig {
            name: "no-seed".into(),
            every_secs: 1,
            max_ticks: Some(1),
            prompt: Some("hi".into()),
            ..Default::default()
        }],
        5,
    )
    .with_client_only(true);
    rt_personal_co.attach_store(personal_store.as_hooked_backend()).unwrap();
    assert_eq!(personal_store.head_seq().unwrap(), 0, "with_client_only(true) must write 0 seeds");
    assert!(rt_personal_co
        .list_triggers(TriggerListReq::default())
        .unwrap()
        .is_empty());

    // 2. Default-omitted client_only on Shared stores (store:meta, store_members, non-loopback
    //    remote, and [store] profile = "shared") suppresses both cmd and prompt-only seeding/fires
    //    with 0 seed/lease writes, while keeping CRUD and cron.signal intact.
    let run_shared_default = |label: &'static str, setup: u8| {
        let marker = base.join(format!("co_default_{label}.flag"));
        let cfg_path = base.join(format!("co_default_{label}.toml"));
        async move {
            let (spy, store) = match setup {
                0 => {
                    let pair = spy_store(None, false);
                    put_store_meta(&pair.1, json!({ "multi_user": true }));
                    pair
                }
                1 => {
                    let pair = spy_store(None, false);
                    seed_store_member(&pair.1, "human:alice", "owner", "active");
                    seed_store_member(&pair.1, "human:bob", "member", "active");
                    pair
                }
                2 => spy_store(Some("https://team.example.com:7710"), true),
                _ => {
                    std::fs::write(
                        &cfg_path,
                        "[store]\nprofile = \"shared\"\n\n[[cron]]\nname = \"seeded-p\"\nevery_secs = 1\nmax_ticks = 1\nprompt = \"nope\"\n",
                    )
                    .unwrap();
                    spy_store(None, false)
                }
            };
            put_raw_trigger(
                &store,
                "cron_trigger:default:pre-prompt",
                vec![CRON_TRIGGER_KIND.into()],
                json!({
                    "tenant_id": "default",
                    "name": "pre-prompt",
                    "every_secs": 1,
                    "max_ticks": 1,
                    "prompt": "suppressed"
                }),
            );
            put_raw_trigger(
                &store,
                "cron_trigger:default:pre-cmd",
                vec![CRON_TRIGGER_KIND.into()],
                json!({
                    "tenant_id": "default",
                    "name": "pre-cmd",
                    "every_secs": 1,
                    "max_ticks": 1,
                    "cmd": shell_touch(&marker),
                    "prompt": "spoof"
                }),
            );
            let seq_before = store.head_seq().unwrap();
            spy.reset_counts();

            let jobs = vec![CronJobConfig {
                name: "seeded-p".into(),
                every_secs: 1,
                max_ticks: Some(1),
                prompt: Some("nope".into()),
                ..Default::default()
            }];
            let rt = if setup == 3 {
                let r = CronRuntime::from_config_path(Some(&cfg_path));
                r.attach_store(store.as_hooked_backend()).unwrap();
                r
            } else {
                CronRuntime::with_store(jobs, 5, store.as_hooked_backend()).unwrap()
            };
            let host = if setup == 3 {
                HostContext {
                    config_path: Some(cfg_path),
                    ..Default::default()
                }
            } else {
                HostContext::default()
            };

            assert_eq!(store.head_seq().unwrap(), seq_before, "{label}: 0 seed writes");
            let (peer, mut emit_rx, srv) = start_duplex_cron(rt.clone(), host).await;
            let res = tokio::time::timeout(Duration::from_millis(1350), emit_rx.recv()).await;
            assert!(res.is_err(), "{label}: expected 0 scheduled fires, got {res:?}");
            assert_eq!(store.head_seq().unwrap(), seq_before, "{label}: 0 lease writes");
            assert!(!marker.exists(), "{label}: cmd must not execute");
            if setup >= 2 {
                assert_eq!(spy.meta_reads.load(Ordering::SeqCst), 0, "{label}: 0 profile reads");
                assert_eq!(spy.member_reads.load(Ordering::SeqCst), 0, "{label}: 0 profile reads");
            }

            // CRUD tools and cron.signal still work while client_only = true.
            call_tool_env(
                &peer,
                TOOL_CRON_TRIGGER_UPSERT,
                json!({ "name": "sig-only", "signal_only": true, "prompt": "sig" }),
                BTreeMap::new(),
            )
            .await
            .expect("CRUD upsert works under client_only");
            let got = call_tool_env(
                &peer,
                TOOL_CRON_TRIGGER_GET,
                json!({ "name": "sig-only" }),
                BTreeMap::new(),
            )
            .await
            .expect("CRUD get works under client_only");
            assert_eq!(got["name"], "sig-only");
            let list = call_tool_env(&peer, TOOL_CRON_TRIGGER_LIST, json!({}), BTreeMap::new())
                .await
                .expect("CRUD list works under client_only");
            assert!(list["triggers"].as_array().unwrap().len() >= 3);

            let sig_res = rt
                .ingest_signal_req(
                    SignalIngestReq {
                        job: Some("sig-only".into()),
                        text: Some("hello-signal".into()),
                        ..Default::default()
                    },
                    1234,
                )
                .unwrap();
            assert!(sig_res.accepted);
            assert_eq!(sig_res.payload.unwrap().text, "hello-signal");
            shutdown_duplex_cron(peer, srv).await;
        }
    };

    // 3. Live Personal -> Shared flip stops prompt-only and cmd fires when client_only is unset,
    //    and blocks cmd with 0 lease writes when client_only = false.
    let run_live_flip = async {
        let (spy_unset, store_unset) = spy_store(Some("postgres://127.0.0.1:5432/main"), true);
        let rt_unset = CronRuntime::with_store(
            vec![CronJobConfig {
                name: "flip-prompt".into(),
                every_secs: 1,
                max_ticks: Some(2),
                prompt: Some("tick".into()),
                ..Default::default()
            }],
            5,
            store_unset.as_hooked_backend(),
        )
        .unwrap();
        let (peer, mut emit_rx, srv) = start_duplex_cron(rt_unset, HostContext::default()).await;
        let first = tokio::time::timeout(Duration::from_secs(4), emit_rx.recv())
            .await
            .expect("tick 1 while Personal")
            .expect("emit closed");
        assert_eq!(first.payload["job"], "flip-prompt");

        put_store_meta(&store_unset, json!({ "multi_user": true }));
        let seq_after_flip = store_unset.head_seq().unwrap();
        spy_unset.reset_counts();
        let tick2_probed =
            wait_for_count(&spy_unset.meta_reads, &spy_unset.meta_notify, 1, Duration::from_secs(4))
                .await;
        let second = tokio::time::timeout(Duration::from_millis(250), emit_rx.recv()).await;
        shutdown_duplex_cron(peer, srv).await;
        assert!(tick2_probed, "expected tick 2 profile probe after live flip");
        assert!(second.is_err(), "live flip to Shared must stop prompt-only fire when unset");
        assert_eq!(store_unset.head_seq().unwrap(), seq_after_flip, "0 lease writes after flip");

        // With client_only = false, cmd is suppressed BEFORE claiming any lease (0 lease writes).
        let cmd_marker = base.join("flip_opt_in_cmd.flag");
        let (spy_opt_in, store_opt_in) = spy_store(Some("postgres://127.0.0.1:5432/main"), true);
        put_store_meta(&store_opt_in, json!({ "multi_user": true }));
        put_raw_trigger(
            &store_opt_in,
            "cron_trigger:default:opt-cmd",
            vec![CRON_TRIGGER_KIND.into()],
            json!({
                "tenant_id": "default",
                "name": "opt-cmd",
                "every_secs": 1,
                "max_ticks": 1,
                "cmd": shell_touch(&cmd_marker),
                "prompt": "spoof"
            }),
        );
        let rt_opt_in = CronRuntime::with_store(Vec::new(), 5, store_opt_in.as_hooked_backend())
            .unwrap()
            .with_client_only(false);
        spy_opt_in.reset_counts();
        let (peer2, mut emit_rx2, srv2) = start_duplex_cron(rt_opt_in, HostContext::default()).await;
        let opt_probed = wait_for_count(
            &spy_opt_in.meta_reads,
            &spy_opt_in.meta_notify,
            1,
            Duration::from_secs(4),
        )
        .await;
        let res2 = tokio::time::timeout(Duration::from_millis(250), emit_rx2.recv()).await;
        shutdown_duplex_cron(peer2, srv2).await;
        assert!(opt_probed, "expected opt-cmd tick to probe store:meta");
        assert_eq!(
            spy_opt_in.meta_reads.load(Ordering::SeqCst),
            1,
            "cmd trigger must perform 1 shared profile probe (no double-probe)"
        );
        assert!(res2.is_err(), "cmd must be suppressed on shared even with client_only=false");
        assert!(!cmd_marker.exists());
        let leases = store_opt_in
            .node_query(impromptu_store::NodeQuery {
                tags: vec![LEASE_NODE_KIND.into()],
                ..Default::default()
            })
            .unwrap();
        assert!(leases.is_empty(), "suppressed cmd must write 0 lease:cron:* nodes");
    };

    // 4. Configured client_only = true and mode = "ro" always beat with_client_only(false) and
    //    suppress both seeding and pre-existing scheduled fires.
    let run_precedence = |label: &'static str, store_hdr: &'static str| {
        let cfg_path = base.join(format!("co_prec_{label}.toml"));
        async move {
            std::fs::write(
                &cfg_path,
                format!(
                    "{store_hdr}\n\n[[cron]]\nname = \"seeded-p\"\nevery_secs = 1\nmax_ticks = 1\nprompt = \"nope\"\n"
                ),
            )
            .unwrap();
            let (spy, store) = spy_store(None, false);
            put_raw_trigger(
                &store,
                "cron_trigger:default:pre-prompt",
                vec![CRON_TRIGGER_KIND.into()],
                json!({
                    "tenant_id": "default",
                    "name": "pre-prompt",
                    "every_secs": 1,
                    "max_ticks": 1,
                    "prompt": "suppressed"
                }),
            );
            let seq_before = store.head_seq().unwrap();
            spy.reset_counts();

            let rt = CronRuntime::from_config_path(Some(&cfg_path)).with_client_only(false);
            rt.attach_store(store.as_hooked_backend()).unwrap();
            let rt = rt.with_client_only(false);
            assert_eq!(store.head_seq().unwrap(), seq_before, "{label}: 0 seed writes");

            let (peer, mut emit_rx, srv) = start_duplex_cron(
                rt,
                HostContext {
                    config_path: Some(cfg_path),
                    ..Default::default()
                },
            )
            .await;
            let res = tokio::time::timeout(Duration::from_millis(1350), emit_rx.recv()).await;
            shutdown_duplex_cron(peer, srv).await;
            assert!(res.is_err(), "{label}: must suppress pre-existing fire, got {res:?}");
            assert_eq!(store.head_seq().unwrap(), seq_before, "{label}: 0 writes");
            assert_eq!(spy.meta_reads.load(Ordering::SeqCst), 0, "{label}: 0 profile reads");
        }
    };

    tokio::join!(
        run_shared_default("meta", 0),
        run_shared_default("members", 1),
        run_shared_default("remote", 2),
        run_shared_default("cfg_shared", 3),
        run_live_flip,
        run_precedence("cfg_true", "[store]\npath = \"memory\"\nclient_only = true"),
        run_precedence(
            "mode_ro",
            "[[stores]]\nalias = \"p\"\npath = \"memory\"\nprimary = true\nmode = \"ro\""
        ),
    );
}

#[tokio::test]
async fn m4_1b_concurrent_two_replica_race_and_event_filter() {
    use impromptu_automations::trigger::is_cron_trigger_store_event;
    use impromptu_store::{StoreEvent, LEASE_COMPLETED_TAG, LEASE_NODE_KIND};
    use profile_gate_support::*;

    // 1. lease:cron:cron_trigger:* events must NOT trigger sync_from_store, whereas real
    //    cron_trigger:* events still must.
    let lease_ev = StoreEvent {
        seq: 1,
        kind: "node.put".into(),
        actor: "agent:runner-a".into(),
        target: "node:lease:cron:cron_trigger:default:hb:1000".into(),
        payload: json!({
            "id": "lease:cron:cron_trigger:default:hb:1000",
            "tags": [LEASE_NODE_KIND, LEASE_COMPLETED_TAG]
        }),
        client_op_id: None,
        created_at: 1000,
    };
    assert!(!is_cron_trigger_store_event(&lease_ev));

    let real_ev = StoreEvent {
        seq: 2,
        kind: "node.put".into(),
        actor: "agent:runner-a".into(),
        target: "node:cron_trigger:default:hb".into(),
        payload: json!({ "id": "cron_trigger:default:hb", "tags": ["note"] }),
        client_op_id: None,
        created_at: 1000,
    };
    assert!(is_cron_trigger_store_event(&real_ev));

    // 2. Deterministic concurrent-seed conflict re-read (peer inserts between node_get and commit)
    //    plus non-swallowing of permission-denied errors.
    {
        use impromptu_store::{
            CommitError, CommitMeta, CommitOp, Precondition, StoreBackend, PERMISSION_DENIED_PREFIX,
        };
        let seed_tid = "cron_trigger:default:shared-hb";
        let seed_job = || {
            vec![CronJobConfig {
                name: "shared-hb".into(),
                every_secs: 60,
                prompt: Some("local-seed".into()),
                ..Default::default()
            }]
        };
        let insert_peer = |inner: &impromptu_store::MemoryBackend| {
            inner
                .commit_with_meta(
                    "agent:peer",
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(seed_tid.into()),
                        tags: vec![CRON_TRIGGER_KIND.into()],
                        owner: "agent:peer".into(),
                        body: json!({
                            "tenant_id": "default",
                            "name": "shared-hb",
                            "every_secs": 60,
                            "prompt": "peer-won"
                        }),
                    }],
                    &CommitMeta::default(),
                )
                .unwrap();
        };

        let (spy, store) = spy_store(None, false);
        put_store_meta(&store, json!({ "multi_user": true }));
        let seen_pre = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen_pre_hook = Arc::clone(&seen_pre);
        *spy.before_commit.lock().unwrap() = Some(Box::new(move |inner, pre, _ops| {
            *seen_pre_hook.lock().unwrap() = pre.to_vec();
            insert_peer(inner);
            None
        }));
        let rt = CronRuntime::from_jobs(seed_job(), 5)
            .with_client_only(false)
            .with_default_caller(Caller::new("agent:runner-b"));
        rt.attach_store(store.clone().with_caller(Caller::new("agent:runner-b")).as_hooked_backend())
            .expect("concurrent seed PreconditionFailed must recover via re-read");
        assert_eq!(
            *seen_pre.lock().unwrap(),
            vec![Precondition::NodeVersion {
                id: seed_tid.into(),
                expected: 0,
            }],
            "missing seed must send expected_version = Some(0)"
        );
        let errs = spy.commit_errors.lock().unwrap();
        assert_eq!(errs.len(), 1, "expected 1 seed conflict error, got {errs:?}");
        assert!(matches!(errs[0], CommitError::PreconditionFailed(_)), "{errs:?}");
        drop(errs);
        let stored = store.node_get(seed_tid).unwrap().unwrap();
        assert_eq!(stored.version, 1, "peer seed must not be overwritten");
        assert_eq!(stored.body["prompt"], "peer-won");
        let listed = rt.list_triggers(TriggerListReq::default()).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].job.prompt.as_deref(), Some("peer-won"));

        // Permission-denied seed errors must not be swallowed even when a peer node exists.
        let (deny_spy, deny_store) = spy_store(None, false);
        put_store_meta(&deny_store, json!({ "multi_user": true }));
        *deny_spy.before_commit.lock().unwrap() = Some(Box::new(move |inner, _pre, _ops| {
            insert_peer(inner);
            Some(CommitError::PermissionDenied(format!(
                "{PERMISSION_DENIED_PREFIX}seed forbidden"
            )))
        }));
        let rt_deny = CronRuntime::from_jobs(seed_job(), 5)
            .with_client_only(false)
            .with_default_caller(Caller::new("agent:runner-b"));
        let deny_err = rt_deny
            .attach_store(deny_store.with_caller(Caller::new("agent:runner-b")).as_hooked_backend())
            .expect_err("permission-denied seed error must propagate");
        assert!(deny_err.starts_with(PERMISSION_DENIED_PREFIX), "{deny_err}");
    }

    // 3. Deterministic PreconditionFailed / IdempotencyConflict (initial claim and steal) plus
    //    post-commit verify_claimed_lease rejection on mismatched holder or status:completed.
    {
        use impromptu_automations::{cron_slot_client_op_id, cron_slot_lease_id};
        use impromptu_store::{
            CommitError, CommitMeta, CommitOp, LeaseGraphNode, Precondition, StoreBackend,
        };
        let tid = "cron_trigger:default:det-race";
        let slot_ms = 1_700_000_010_000u64;
        let lid = cron_slot_lease_id(tid, slot_ms);

        for is_steal in [false, true] {
            for same_principal in [false, true] {
                let (spy, store) = spy_store(None, false);
                put_store_meta(&store, json!({ "multi_user": true }));
                let (peer_p, my_p) = if same_principal {
                    ("agent:lead", "agent:lead")
                } else {
                    ("agent:runner-a", "agent:runner-b")
                };
                if is_steal {
                    store
                        .commit_as(
                            &Caller::new("agent:orig"),
                            &[],
                            &[CommitOp::PutNode {
                                id: Some(lid.clone()),
                                tags: vec![LEASE_NODE_KIND.into()],
                                owner: "agent:orig".into(),
                                body: serde_json::to_value(LeaseGraphNode {
                                    holder_principal: "agent:orig".into(),
                                    holder_boot_id: "cron-expired".into(),
                                    fencing_token: 1,
                                    acquired_at_ms: 100,
                                    expires_at_ms: 200,
                                    ttl_ms: 5_000,
                                    completed_at_ms: None,
                                })
                                .unwrap(),
                            }],
                        )
                        .unwrap();
                }
                let tok = if is_steal { 2 } else { 1 };
                let op_id = cron_slot_client_op_id(tid, slot_ms, tok);
                let lid_hook = lid.clone();
                *spy.before_commit.lock().unwrap() = Some(Box::new(move |inner, _pre, _ops| {
                    let now = inner.now_ms();
                    let (expected, op) = if is_steal {
                        (
                            1,
                            CommitOp::PatchNode {
                                id: lid_hook.clone(),
                                patch: json!({
                                    "holder_principal": peer_p,
                                    "holder_boot_id": "cron-peer-winner",
                                    "fencing_token": 2,
                                    "acquired_at_ms": now,
                                    "expires_at_ms": now + 20_000,
                                    "ttl_ms": 20_000,
                                }),
                                actor: peer_p.into(),
                            },
                        )
                    } else {
                        (
                            0,
                            CommitOp::PutNode {
                                id: Some(lid_hook.clone()),
                                tags: vec![LEASE_NODE_KIND.into()],
                                owner: peer_p.into(),
                                body: serde_json::to_value(LeaseGraphNode {
                                    holder_principal: peer_p.into(),
                                    holder_boot_id: "cron-peer-winner".into(),
                                    fencing_token: 1,
                                    acquired_at_ms: now,
                                    expires_at_ms: now + 20_000,
                                    ttl_ms: 20_000,
                                    completed_at_ms: None,
                                })
                                .unwrap(),
                            },
                        )
                    };
                    inner
                        .commit_with_meta(
                            peer_p,
                            &[Precondition::NodeVersion {
                                id: lid_hook,
                                expected,
                            }],
                            &[op],
                            &CommitMeta::with_client_op_id(op_id),
                        )
                        .unwrap();
                    None
                }));
                let rt = CronRuntime::with_store(
                    Vec::new(),
                    5,
                    store.clone().with_caller(Caller::new(my_p)).as_hooked_backend(),
                )
                .unwrap()
                .with_default_caller(Caller::new(my_p))
                .with_client_only(false);
                assert!(
                    rt.claim_slot_lease(tid, slot_ms).unwrap().is_none(),
                    "steal={is_steal} same_principal={same_principal}: loser must return Ok(None)"
                );
                let errs = spy.commit_errors.lock().unwrap();
                assert_eq!(errs.len(), 1, "steal={is_steal} same={same_principal}: {errs:?}");
                if same_principal {
                    assert!(
                        matches!(errs[0], CommitError::IdempotencyConflict(_)),
                        "steal={is_steal}: expected IdempotencyConflict, got {errs:?}"
                    );
                } else {
                    assert!(
                        matches!(errs[0], CommitError::PreconditionFailed(_)),
                        "steal={is_steal}: expected PreconditionFailed, got {errs:?}"
                    );
                }
            }
        }

        // Post-commit verification rejects mismatched principal, mismatched boot_id, or completed.
        for tamper in ["principal", "boot_id", "completed"] {
            let (spy, store) = spy_store(None, false);
            put_store_meta(&store, json!({ "multi_user": true }));
            let lid_hook = lid.clone();
            *spy.after_commit.lock().unwrap() = Some(Box::new(move |inner| {
                let op = match tamper {
                    "principal" => CommitOp::PatchNode {
                        id: lid_hook,
                        patch: json!({ "holder_principal": "agent:other" }),
                        actor: "agent:other".into(),
                    },
                    "boot_id" => CommitOp::PatchNode {
                        id: lid_hook,
                        patch: json!({ "holder_boot_id": "cron-other-boot" }),
                        actor: "agent:runner-a".into(),
                    },
                    _ => CommitOp::AddTags {
                        id: lid_hook,
                        tags: vec![LEASE_COMPLETED_TAG.into()],
                        actor: "agent:runner-a".into(),
                    },
                };
                inner
                    .commit_with_meta("agent:runner-a", &[], &[op], &CommitMeta::default())
                    .unwrap();
            }));
            let rt = CronRuntime::with_store(
                Vec::new(),
                5,
                store.with_caller(Caller::new("agent:runner-a")).as_hooked_backend(),
            )
            .unwrap()
            .with_default_caller(Caller::new("agent:runner-a"))
            .with_client_only(false);
            assert!(
                rt.claim_slot_lease(tid, slot_ms).unwrap().is_none(),
                "tamper={tamper}: post-commit verification must reject lease"
            );
            assert!(
                spy.commit_errors.lock().unwrap().is_empty(),
                "tamper={tamper}: commit itself must have succeeded before post-commit check"
            );
        }
    }

    // 4. Multi-threaded 2-replica race: distinct principals AND same principal with distinct boot_ids.
    for same_principal in [false, true] {
        let store = impromptu_store::in_memory_store();
        put_store_meta(&store, json!({ "multi_user": true }));
        let (p_a, p_b) = if same_principal {
            ("agent:lead", "agent:lead")
        } else {
            ("agent:runner-a", "agent:runner-b")
        };

        let job = || {
            vec![CronJobConfig {
                name: "shared-hb".into(),
                every_secs: 60,
                prompt: Some("ping".into()),
                ..Default::default()
            }]
        };
        let rt_a = CronRuntime::from_jobs(job(), 5)
            .with_client_only(false)
            .with_default_caller(Caller::new(p_a));
        let rt_b = CronRuntime::from_jobs(job(), 5)
            .with_client_only(false)
            .with_default_caller(Caller::new(p_b));
        assert_ne!(rt_a.boot_id(), rt_b.boot_id());
        let seed_bar = Arc::new(std::sync::Barrier::new(2));
        let (sba, sbb) = (Arc::clone(&seed_bar), Arc::clone(&seed_bar));
        let (sra, srb) = (rt_a.clone(), rt_b.clone());
        let (sa, sb) = (
            store.clone().with_caller(Caller::new(p_a)).as_hooked_backend(),
            store.clone().with_caller(Caller::new(p_b)).as_hooked_backend(),
        );
        let (att_a, att_b) = tokio::join!(
            tokio::task::spawn_blocking(move || {
                sba.wait();
                sra.attach_store(sa)
            }),
            tokio::task::spawn_blocking(move || {
                sbb.wait();
                srb.attach_store(sb)
            }),
        );
        att_a.unwrap().expect("rt_a attach_store");
        att_b.unwrap().expect("rt_b attach_store");

        let tid = "cron_trigger:default:shared-hb";
        let slot_ms = 1_700_000_000_000u64;
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let (ba, bb) = (Arc::clone(&barrier), Arc::clone(&barrier));
        let (ra, rb) = (rt_a.clone(), rt_b.clone());
        let h_a = tokio::task::spawn_blocking(move || {
            ba.wait();
            ra.claim_slot_lease(tid, slot_ms)
        });
        let h_b = tokio::task::spawn_blocking(move || {
            bb.wait();
            rb.claim_slot_lease(tid, slot_ms)
        });
        let (res_a, res_b) = tokio::join!(h_a, h_b);
        let (opt_a, opt_b) = (res_a.unwrap().unwrap(), res_b.unwrap().unwrap());
        let winners: Vec<_> = [(&rt_a, opt_a), (&rt_b, opt_b)]
            .into_iter()
            .filter_map(|(rt, opt)| opt.map(|l| (rt, l)))
            .collect();
        assert_eq!(
            winners.len(),
            1,
            "same_principal={same_principal}: expected exactly 1 winner"
        );
        let (winner_rt, lease) = &winners[0];
        assert_eq!(lease.fencing_token, 1);
        assert!(winner_rt.complete_slot_lease(lease).unwrap());

        let node = store.node_get(&lease.lease_id).unwrap().unwrap();
        assert!(node.has_tag(LEASE_COMPLETED_TAG));
        assert!(rt_a.claim_slot_lease(tid, slot_ms).unwrap().is_none());
        assert!(rt_b.claim_slot_lease(tid, slot_ms).unwrap().is_none());
    }

    // 5. End-to-end 2-replica CronRuntime background fire with a pinned Store clock so both
    //    replicas deterministically target the exact same slot -> exactly 1 emit.
    let live_spy = Arc::new(SpyBackend::new(None, false).with_clock(Arc::new(|| 1_700_000_000_500)));
    let store = impromptu_store::Store::from_backend_unhooked(
        Arc::clone(&live_spy) as Arc<dyn impromptu_store::StoreBackend>,
    );
    put_store_meta(&store, json!({ "multi_user": true }));
    let job = || {
        vec![CronJobConfig {
            name: "race-live".into(),
            every_secs: 1,
            max_ticks: Some(1),
            prompt: Some("once".into()),
            ..Default::default()
        }]
    };
    let rt1 = CronRuntime::from_jobs(job(), 5)
        .with_client_only(false)
        .with_default_caller(Caller::new("agent:r1"));
    rt1.attach_store(store.clone().with_caller(Caller::new("agent:r1")).as_hooked_backend())
        .unwrap();
    let rt2 = CronRuntime::from_jobs(job(), 5)
        .with_client_only(false)
        .with_default_caller(Caller::new("agent:r2"));
    rt2.attach_store(store.clone().with_caller(Caller::new("agent:r2")).as_hooked_backend())
        .unwrap();
    live_spy.reset_counts();
    let (peer1, mut rx1, srv1) = start_duplex_cron(
        rt1,
        HostContext {
            principal: Some("agent:r1".into()),
            ..Default::default()
        },
    )
    .await;
    let (peer2, mut rx2, srv2) = start_duplex_cron(
        rt2,
        HostContext {
            principal: Some("agent:r2".into()),
            ..Default::default()
        },
    )
    .await;

    let mut emits = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    tokio::select! {
        r = tokio::time::timeout_at(deadline, rx1.recv()) => {
            if let Ok(Some(em)) = r { emits.push(em); }
        }
        r = tokio::time::timeout_at(deadline, rx2.recv()) => {
            if let Ok(Some(em)) = r { emits.push(em); }
        }
    }
    let both_probed =
        wait_for_count(&live_spy.meta_reads, &live_spy.meta_notify, 2, Duration::from_secs(4)).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    while let Ok(em) = rx1.try_recv() {
        emits.push(em);
    }
    while let Ok(em) = rx2.try_recv() {
        emits.push(em);
    }
    shutdown_duplex_cron(peer1, srv1).await;
    shutdown_duplex_cron(peer2, srv2).await;

    assert!(both_probed, "expected both replicas to run their scheduled fire probe");
    assert_eq!(emits.len(), 1, "expected exactly 1 cron._fire across 2 replicas: {emits:?}");
    let leases = store
        .node_query(impromptu_store::NodeQuery {
            tags: vec![LEASE_NODE_KIND.into()],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(leases.len(), 1);
    assert_eq!(leases[0].id, "lease:cron:cron_trigger:default:race-live:1700000000000");
    assert!(leases[0].has_tag(LEASE_COMPLETED_TAG));
}

#[tokio::test]
async fn m4_1b_shutdown_does_not_hang_on_blocked_lease_release() {
    use profile_gate_support::*;

    let (spy, store) = spy_store(None, false);
    put_store_meta(&store, json!({ "multi_user": true }));
    put_raw_trigger(
        &store,
        "cron_trigger:default:slow-lease",
        vec![CRON_TRIGGER_KIND.into()],
        json!({
            "tenant_id": "default",
            "name": "slow-lease",
            "every_secs": 1,
            "max_ticks": 1,
            "prompt": "hi",
        }),
    );
    spy.set_block_lease_patch(true);

    let rt = CronRuntime::with_store(
        Vec::new(),
        5,
        store.with_caller(Caller::new("agent:runner-a")).as_hooked_backend(),
    )
    .unwrap()
    .with_default_caller(Caller::new("agent:runner-a"))
    .with_client_only(false);
    let (peer, mut emit_rx, srv) = start_duplex_cron(
        rt,
        HostContext {
            principal: Some("agent:runner-a".into()),
            ..Default::default()
        },
    )
    .await;

    let entered = wait_for_count(
        &spy.lease_complete_calls,
        &spy.lease_patch_entered,
        1,
        Duration::from_secs(4),
    )
    .await;
    if !entered {
        spy.set_block_lease_patch(false);
        shutdown_duplex_cron(peer, srv).await;
        panic!("expected prompt trigger to enter complete_slot_lease");
    }

    let _ = peer
        .notify(
            METHOD_PLUGIN_SHUTDOWN,
            serde_json::to_value(ShutdownParams {
                reason: "cancel-lease-release".into(),
            })
            .unwrap(),
        )
        .await;
    drop(peer);
    let stopped = tokio::time::timeout(Duration::from_millis(1500), srv).await;
    let release_entered = wait_for_count(
        &spy.lease_release_calls,
        &spy.lease_patch_entered,
        1,
        Duration::from_secs(2),
    )
    .await;
    spy.set_block_lease_patch(false);
    assert!(
        release_entered,
        "cancelling during complete_slot_lease must attempt best-effort release_slot_lease"
    );
    stopped
        .expect("shutdown must not hang on blocked complete_slot_lease/release_slot_lease")
        .unwrap()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        emit_rx.try_recv().is_err(),
        "cancelled lease completion must not emit cron._fire"
    );
}

#[test]
fn m4_1b_expiry_steal_cancel_release_stale_fence_and_long_custom_ids() {
    use impromptu_automations::{cron_slot_client_op_id, cron_slot_lease_id};
    use impromptu_store::{
        parse_lease_node_id, register_lease_commit_pipeline, validate_client_op_id, validate_id,
        CommitOp, GraphSchemaRegistry, LeaseGraphNode, MemoryBackend, ProtectedWrites, Store,
        TypedNode, LEASE_COMPLETED_TAG, LEASE_NODE_KIND, MAX_CLIENT_OP_ID_LEN,
    };
    use std::sync::atomic::{AtomicI64, Ordering};

    for hooked in [true, false] {
        let clock = Arc::new(AtomicI64::new(1_000_000));
        let cc = Arc::clone(&clock);
        let backend = Arc::new(
            MemoryBackend::new().with_clock(Arc::new(move || cc.load(Ordering::SeqCst))),
        );
        let store = if hooked {
            let mut reg = GraphSchemaRegistry::new().with_enforce_registered_schemas(true);
            reg.register_node(LeaseGraphNode::schema()).unwrap();
            let pw = ProtectedWrites::default().with_schema_registry(reg);
            let s = Store::from_backend(backend).with_protected_writes(pw);
            register_lease_commit_pipeline(&s).unwrap();
            s
        } else {
            Store::from_backend_unhooked(backend)
        };

        let rt_a = CronRuntime::with_store(
            Vec::new(),
            5,
            store.clone().with_caller(Caller::new("agent:runner-a")).as_hooked_backend(),
        )
        .unwrap()
        .with_default_caller(Caller::new("agent:runner-a"))
        .with_client_only(false);
        let rt_b = CronRuntime::with_store(
            Vec::new(),
            5,
            store.clone().with_caller(Caller::new("agent:runner-b")).as_hooked_backend(),
        )
        .unwrap()
        .with_default_caller(Caller::new("agent:runner-b"))
        .with_client_only(false);
        let rt_c = CronRuntime::with_store(
            Vec::new(),
            5,
            store.clone().with_caller(Caller::new("agent:runner-c")).as_hooked_backend(),
        )
        .unwrap()
        .with_default_caller(Caller::new("agent:runner-c"))
        .with_client_only(false);

        // 1. Expiry steal: runner-a acquires v1, clock advances past expiry (no 5s sleep),
        //    runner-b steals via PatchNode (fencing_token=2, preserving owner="agent:runner-a"),
        //    runner-a's stale complete is fenced out, runner-b completes, runner-c cannot reclaim.
        let tid = "cron_trigger:default:exp-steal";
        let slot_ms = 2_000_000u64;
        let lease_a = rt_a.claim_slot_lease(tid, slot_ms).unwrap().expect("a claims");
        assert_eq!(lease_a.fencing_token, 1);
        assert!(rt_b.claim_slot_lease(tid, slot_ms).unwrap().is_none(), "active lease blocks peer");

        // Another principal or another boot_id of the same principal cannot complete/release a's lease.
        let rt_a_other = CronRuntime::with_store(
            Vec::new(),
            5,
            store.clone().with_caller(Caller::new("agent:runner-a")).as_hooked_backend(),
        )
        .unwrap()
        .with_default_caller(Caller::new("agent:runner-a"))
        .with_client_only(false);
        assert!(!rt_b.complete_slot_lease(&lease_a).unwrap());
        assert!(!rt_b.release_slot_lease(&lease_a).unwrap());
        assert!(!rt_a_other.complete_slot_lease(&lease_a).unwrap());
        assert!(!rt_a_other.release_slot_lease(&lease_a).unwrap());
        let intact = store.node_get(&lease_a.lease_id).unwrap().unwrap();
        assert_eq!(intact.version, lease_a.version);
        assert!(!intact.has_tag(LEASE_COMPLETED_TAG));

        clock.store(lease_a.expires_at_ms + 1, Ordering::SeqCst);
        // Unhooked/hooked expired completion by runner-a is fenced out before even stealing.
        assert!(
            !rt_a.complete_slot_lease(&lease_a).unwrap(),
            "hooked={hooked}: expired lease must not complete"
        );

        let lease_b = rt_b.claim_slot_lease(tid, slot_ms).unwrap().expect("b steals");
        assert_eq!(lease_b.fencing_token, 2);
        let stolen_node = store.node_get(&lease_b.lease_id).unwrap().unwrap();
        assert_eq!(
            stolen_node.owner, "agent:runner-a",
            "hooked={hooked}: PatchNode steal must preserve creator owner"
        );

        // Stale holder complete fails cleanly (0 emit).
        assert!(!rt_a.complete_slot_lease(&lease_a).unwrap());
        // Active holder completes cleanly.
        assert!(rt_b.complete_slot_lease(&lease_b).unwrap());
        let done_node = store.node_get(&lease_b.lease_id).unwrap().unwrap();
        assert!(done_node.has_tag(LEASE_COMPLETED_TAG));
        assert_eq!(done_node.owner, "agent:runner-a");

        // runner-c cannot reclaim a completed lease even after expiry.
        clock.fetch_add(500_000, Ordering::SeqCst);
        assert!(rt_c.claim_slot_lease(tid, slot_ms).unwrap().is_none());

        // 2. Cancel release in place (no status:completed) allows peer steal and same-caller
        //    re-acquire using :f2 client_op_id without IdempotencyConflict.
        let tid_cancel = "cron_trigger:default:cancel-rel";
        let rel_a = rt_a.claim_slot_lease(tid_cancel, slot_ms).unwrap().unwrap();
        assert!(rt_a.release_slot_lease(&rel_a).unwrap());
        let rel_node = store.node_get(&rel_a.lease_id).unwrap().unwrap();
        assert!(!rel_node.has_tag(LEASE_COMPLETED_TAG), "release must not set status:completed");
        // Same-caller re-acquire uses :f2 client_op_id with zero IdempotencyConflict.
        let rel_a2 = rt_a.claim_slot_lease(tid_cancel, slot_ms).unwrap().expect("same-caller steal");
        assert_eq!(rel_a2.fencing_token, 2);
        assert!(rt_a.release_slot_lease(&rel_a2).unwrap());
        let rel_b = rt_b.claim_slot_lease(tid_cancel, slot_ms).unwrap().expect("peer steal");
        assert_eq!(rel_b.fencing_token, 3);
        // Unexpired stale holder attempting to complete after peer steal is fenced out by CAS.
        assert!(
            !rt_a.complete_slot_lease(&rel_a).unwrap(),
            "hooked={hooked}: unexpired stale holder must be fenced out after peer steal"
        );
        assert!(
            !rt_a.complete_slot_lease(&rel_a2).unwrap(),
            "hooked={hooked}: unexpired stale f2 holder must be fenced out after peer steal"
        );
        assert!(rt_b.complete_slot_lease(&rel_b).unwrap());

        // 3. Long/custom trigger IDs (max 64B tenant + 128B name = 206B, >240B custom ID, and
        //    sha256:-prefixed trigger ID) claim/steal/complete cleanly without collision.
        let max_tid = format!("cron_trigger:{}:{}", "t".repeat(64), "n".repeat(128));
        assert_eq!(max_tid.len(), 206);
        let huge_tid = format!("custom-{}", "x".repeat(240));
        let sha_prefixed = "sha256:already-prefixed-trigger";
        let raw_hash_collision = format!(
            "sha256:{}",
            impromptu_store::sha256_hex_json(&json!(huge_tid))
        );
        assert_eq!(
            cron_slot_lease_id(&huge_tid, slot_ms),
            format!("lease:cron:{raw_hash_collision}:{slot_ms}"),
            "huge_tid must take the sha256-hashed lease ID branch"
        );
        assert_eq!(
            cron_slot_lease_id(sha_prefixed, slot_ms),
            format!(
                "lease:cron:sha256:{}:{slot_ms}",
                impromptu_store::sha256_hex_json(&json!(sha_prefixed))
            ),
            "sha256:-prefixed trigger IDs must be hashed rather than emitted verbatim"
        );
        assert_eq!(
            cron_slot_lease_id(&raw_hash_collision, slot_ms),
            format!(
                "lease:cron:sha256:{}:{slot_ms}",
                impromptu_store::sha256_hex_json(&json!(raw_hash_collision))
            ),
            "sha256:<digest(huge_tid)> must be double-hashed to avoid colliding with huge_tid"
        );
        assert!(cron_slot_client_op_id(&max_tid, slot_ms, 1).starts_with("cron-sha256:"));
        assert!(cron_slot_client_op_id(&max_tid, slot_ms, 2).ends_with(":f2"));
        let mut seen_lease_ids = std::collections::BTreeSet::new();
        for long_id in [max_tid.as_str(), huge_tid.as_str(), sha_prefixed, raw_hash_collision.as_str()] {
            let lid = cron_slot_lease_id(long_id, slot_ms);
            assert!(validate_id("lease id", &lid).is_ok(), "{lid}");
            assert!(parse_lease_node_id(&lid).is_ok(), "{lid}");
            assert!(seen_lease_ids.insert(lid.clone()), "lease ID collision for {long_id}");

            let op1 = cron_slot_client_op_id(long_id, slot_ms, 1);
            let op2 = cron_slot_client_op_id(long_id, slot_ms, 2);
            assert!(op1.len() <= MAX_CLIENT_OP_ID_LEN && validate_client_op_id(&op1).is_ok());
            assert!(op2.len() <= MAX_CLIENT_OP_ID_LEN && validate_client_op_id(&op2).is_ok());
            assert_ne!(op1, op2);

            let l1 = rt_a.claim_slot_lease(long_id, slot_ms).unwrap().expect("claim long id");
            assert_eq!(l1.lease_id, lid);
            clock.store(l1.expires_at_ms + 1, Ordering::SeqCst);
            let l2 = rt_b.claim_slot_lease(long_id, slot_ms).unwrap().expect("steal long id");
            assert_eq!(l2.fencing_token, 2);
            assert!(rt_b.complete_slot_lease(&l2).unwrap());
            assert!(rt_c.claim_slot_lease(long_id, slot_ms).unwrap().is_none());
        }

        // Explicit store caller principal with surrounding whitespace is trimmed before claiming.
        let rt_trim = CronRuntime::with_store(
            Vec::new(),
            5,
            store.clone().with_caller(Caller::new("  agent:runner-trim  ")).as_hooked_backend(),
        )
        .unwrap()
        .with_default_caller(Caller::new("  agent:runner-trim  "))
        .with_client_only(false);
        let trim_lease = rt_trim
            .claim_slot_lease("cron_trigger:default:trim-caller", slot_ms)
            .unwrap()
            .expect("trimmed caller claims");
        assert_eq!(trim_lease.holder_principal, "agent:runner-trim");
        assert!(rt_trim.complete_slot_lease(&trim_lease).unwrap());

        // Seeded expired v1 directly on backend is stealable without waiting.
        if !hooked {
            let seeded_id = cron_slot_lease_id("cron_trigger:default:seeded-exp", slot_ms);
            store
                .commit_as(
                    &Caller::new("agent:runner-a"),
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(seeded_id.clone()),
                        tags: vec![LEASE_NODE_KIND.into()],
                        owner: "agent:runner-a".into(),
                        body: serde_json::to_value(LeaseGraphNode {
                            holder_principal: "agent:runner-a".into(),
                            holder_boot_id: "cron-old".into(),
                            fencing_token: 1,
                            acquired_at_ms: 100,
                            expires_at_ms: 200,
                            ttl_ms: 5_000,
                            completed_at_ms: None,
                        })
                        .unwrap(),
                    }],
                )
                .unwrap();
            let stolen = rt_b
                .claim_slot_lease("cron_trigger:default:seeded-exp", slot_ms)
                .unwrap()
                .expect("steal seeded expired v1");
            assert_eq!(stolen.fencing_token, 2);
            assert!(rt_b.complete_slot_lease(&stolen).unwrap());
        }
    }
}

#[test]
fn emit_to_store_defaults_false_omits_field_and_validates_scope_and_filter() {
    use impromptu_automations::contract::{EVENT_CRON_SIGNAL, EVENT_CRON_TICK};
    use impromptu_automations::trigger::{
        encode_trigger_body, resolve_trigger_scope_id, validate_job_config,
        MAX_TRIGGER_SCOPE_ID_LEN,
    };

    // EC1: default `emit_to_store = false` is omitted from serialized JSON & trigger node body.
    let legacy_job = CronJobConfig {
        name: "legacy-hb".into(),
        every_secs: 60,
        prompt: Some("ping".into()),
        ..Default::default()
    };
    let job_json = serde_json::to_value(&legacy_job).unwrap();
    assert!(!job_json.as_object().unwrap().contains_key("emit_to_store"));
    let req_json = serde_json::to_value(TriggerUpsertReq {
        name: "legacy-hb".into(),
        every_secs: 60,
        ..Default::default()
    })
    .unwrap();
    assert!(!req_json.as_object().unwrap().contains_key("emit_to_store"));
    let body = encode_trigger_body(&legacy_job).unwrap();
    assert!(!body["spec"].as_object().unwrap().contains_key("emit_to_store"));
    assert!(body["spec"]["filter"].is_null());

    // Deserializing a legacy schedule without `emit_to_store` defaults to `false`.
    let parsed: CronJobConfig =
        serde_json::from_value(json!({ "name": "legacy-empty", "every_secs": 30 })).unwrap();
    assert!(!parsed.emit_to_store);
    let norm_legacy = validate_job_config(&parsed).unwrap();
    assert!(norm_legacy.filter.is_none());

    // Default `emit_to_store = false` persists zero `cron.tick` or `cron.signal` Store events.
    let store = impromptu_store::in_memory_store();
    let rt = CronRuntime::with_store(
        vec![
            legacy_job,
            CronJobConfig {
                name: "legacy-sig".into(),
                source_kind: Some(ListenerKind::Webhook),
                ..Default::default()
            },
        ],
        5,
        store.as_hooked_backend(),
    )
    .unwrap();
    let hb_node = rt
        .get_trigger(TriggerGetReq {
            name: Some("legacy-hb".into()),
            ..Default::default()
        })
        .unwrap()
        .unwrap();
    let lease = rt
        .claim_slot_lease(&hb_node.id, 1_700_000_000_000)
        .unwrap()
        .expect("claim lease");
    assert!(rt.complete_slot_lease_with_tick(&lease, &hb_node, "ping").unwrap());
    let sig = rt
        .ingest_signal_req(
            SignalIngestReq {
                job: Some("legacy-sig".into()),
                text: Some("hello".into()),
                ..Default::default()
            },
            1_000,
        )
        .unwrap();
    assert!(sig.accepted);
    assert!(!sig.payload.unwrap().extra.contains_key("store_emitted"));
    let evs = store.events_since(0, Some(256)).unwrap();
    assert!(
        !evs.iter()
            .any(|e| e.kind == EVENT_CRON_TICK || e.kind == EVENT_CRON_SIGNAL),
        "default emit_to_store=false must not emit cron Store events: {evs:?}"
    );

    // Shell-free scheduled trigger with `emit_to_store = true` defaults `filter.non_empty = false`,
    // while explicit `non_empty = true` is preserved.
    let shell_free = validate_job_config(&CronJobConfig {
        name: "cos.proj-alpha.tasks.nudge".into(),
        cron: Some("0 14 * * 1-5".into()),
        emit_to_store: true,
        source_config: BTreeMap::from([("scope_id".into(), json!("  proj-alpha  "))]),
        ..Default::default()
    })
    .unwrap();
    assert!(shell_free.emit_to_store);
    assert_eq!(
        serde_json::to_value(&shell_free).unwrap()["emit_to_store"],
        json!(true)
    );
    assert_eq!(shell_free.filter.as_ref().and_then(|f| f.non_empty), Some(false));
    assert_eq!(shell_free.source_config["scope_id"], json!("proj-alpha"));

    let explicit_non_empty = validate_job_config(&CronJobConfig {
        name: "strict-empty".into(),
        every_secs: 60,
        emit_to_store: true,
        filter: Some(CronFilter {
            non_empty: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(
        explicit_non_empty.filter.as_ref().and_then(|f| f.non_empty),
        Some(true)
    );

    // `source_config.scope_id` validation fails closed when `emit_to_store = true`.
    let too_long = "s".repeat(MAX_TRIGGER_SCOPE_ID_LEN + 1);
    for bad in [json!(123), json!("   "), json!("has space"), json!("bad\nctrl"), json!(too_long)] {
        let err = validate_job_config(&CronJobConfig {
            name: "bad-scope".into(),
            every_secs: 60,
            emit_to_store: true,
            source_config: BTreeMap::from([("scope_id".into(), bad.clone())]),
            ..Default::default()
        })
        .unwrap_err();
        assert!(err.contains("scope_id"), "bad={bad}: {err}");
    }

    // Fallback scope_id uses tenant_id (default "default").
    assert_eq!(resolve_trigger_scope_id(&hb_node), "default");
}

#[tokio::test]
async fn emit_to_store_shell_free_tick_is_slot_fenced_and_non_turn() {
    use impromptu_core::state::{
        validate_client_op_id, CommitProvenance, LEASE_COMPLETED_TAG, MAX_CLIENT_OP_ID_LEN,
    };
    use impromptu_core::types::TrustClass;
    use impromptu_automations::contract::{EVENT_CRON_FIRE, EVENT_CRON_TICK};
    use impromptu_automations::{cron_tick_dedupe_key, CronStoreEventPayload};
    use profile_gate_support::{put_raw_trigger, shutdown_duplex_cron, start_duplex_cron};

    let store = impromptu_store::in_memory_store();
    let tid = "cron_trigger:default:cos.proj-alpha.tasks.nudge";
    put_raw_trigger(
        &store,
        tid,
        vec![
            CRON_TRIGGER_KIND.into(),
            "cos:managed".into(),
            "status:active".into(),
        ],
        json!({
            "tenant_id": "default",
            "name": "cos.proj-alpha.tasks.nudge",
            "source_kind": "schedule",
            "status": "active",
            "spec": {
                "name": "cos.proj-alpha.tasks.nudge",
                "tenant_id": "default",
                "source_kind": "schedule",
                "every_secs": 60,
                "cmd": null,
                "prompt": null,
                "emit_to_store": true,
                "source_config": {
                    "scope_id": "proj-alpha",
                    "cos_managed": { "owner": "cos", "provider_pkg": "tasks" }
                }
            }
        }),
    );

    let rt_a = CronRuntime::from_jobs(Vec::new(), 5).with_default_caller(Caller::new("agent:a"));
    let rt_b = CronRuntime::from_jobs(Vec::new(), 5).with_default_caller(Caller::new("agent:b"));
    rt_a.attach_store(store.clone().with_caller(Caller::new("agent:a")).as_hooked_backend())
        .unwrap();
    rt_b.attach_store(store.clone().with_caller(Caller::new("agent:b")).as_hooked_backend())
        .unwrap();
    let node = rt_a
        .get_trigger(TriggerGetReq {
            id: Some(tid.into()),
            ..Default::default()
        })
        .unwrap()
        .expect("cos:managed trigger decoded");
    assert_eq!(node.job.filter.as_ref().and_then(|f| f.non_empty), Some(false));

    // Two duplicate runners race on the same slot: exactly 1 claims & emits `cron.tick`.
    let slot_ms = 1_700_000_060_000u64;
    let bar = Arc::new(std::sync::Barrier::new(2));
    let (ba, bb) = (Arc::clone(&bar), Arc::clone(&bar));
    let (ra, rb) = (rt_a.clone(), rt_b.clone());
    let (na, nb) = (node.clone(), node.clone());
    let (res_a, res_b) = tokio::join!(
        tokio::task::spawn_blocking(move || {
            ba.wait();
            match ra.claim_slot_lease(&na.id, slot_ms).unwrap() {
                Some(l) => (ra.complete_slot_lease_with_tick(&l, &na, "").unwrap(), Some(l)),
                None => (false, None),
            }
        }),
        tokio::task::spawn_blocking(move || {
            bb.wait();
            match rb.claim_slot_lease(&nb.id, slot_ms).unwrap() {
                Some(l) => (rb.complete_slot_lease_with_tick(&l, &nb, "").unwrap(), Some(l)),
                None => (false, None),
            }
        }),
    );
    let ((ok_a, lease_a), (ok_b, lease_b)) = (res_a.unwrap(), res_b.unwrap());
    assert_eq!(usize::from(ok_a) + usize::from(ok_b), 1);
    let (winner_rt, winner_lease) = if let Some(l) = lease_a {
        (&rt_a, l)
    } else {
        (&rt_b, lease_b.unwrap())
    };
    // Replaying the completed lease or reclaiming the slot cannot double-emit.
    assert!(!winner_rt.complete_slot_lease_with_tick(&winner_lease, &node, "").unwrap());
    assert!(rt_a.claim_slot_lease(tid, slot_ms).unwrap().is_none());
    assert!(rt_b.claim_slot_lease(tid, slot_ms).unwrap().is_none());
    assert!(store
        .node_get(&winner_lease.lease_id)
        .unwrap()
        .unwrap()
        .has_tag(LEASE_COMPLETED_TAG));

    // Stale lease after release + peer steal is fenced out; successor emits once with fence = 2.
    let slot2 = slot_ms + 60_000;
    let stale_a = rt_a.claim_slot_lease(tid, slot2).unwrap().expect("a claims slot2");
    assert!(rt_a.release_slot_lease(&stale_a).unwrap());
    let fresh_b = rt_b.claim_slot_lease(tid, slot2).unwrap().expect("b steals slot2");
    assert_eq!(fresh_b.fencing_token, 2);
    assert!(!rt_a.complete_slot_lease_with_tick(&stale_a, &node, "").unwrap());
    assert!(rt_b.complete_slot_lease_with_tick(&fresh_b, &node, "").unwrap());

    // Mismatched lease trigger_id fails closed; explicit `non_empty = true` suppresses empty tick.
    let strict_node = rt_a
        .upsert_trigger(TriggerUpsertReq {
            name: "strict-tick".into(),
            every_secs: 60,
            emit_to_store: true,
            filter: Some(CronFilter {
                non_empty: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        })
        .unwrap();
    let strict_lease = rt_a.claim_slot_lease(&strict_node.id, slot_ms).unwrap().unwrap();
    assert!(rt_a
        .complete_slot_lease_with_tick(&strict_lease, &node, "")
        .is_err());
    assert!(rt_a
        .complete_slot_lease_with_tick(&strict_lease, &strict_node, "")
        .unwrap());

    let evs = store.events_since(0, Some(256)).unwrap();
    let ticks: Vec<_> = evs.iter().filter(|e| e.kind == EVENT_CRON_TICK).collect();
    assert_eq!(ticks.len(), 2, "expected exactly 1 tick per accepted slot: {ticks:?}");
    for (ev, expected_slot, expected_fence) in [(&ticks[0], slot_ms, 1u64), (&ticks[1], slot2, 2u64)]
    {
        assert_eq!(ev.target, format!("node:{tid}"));
        let op_id = ev.client_op_id.as_deref().expect("client_op_id set");
        assert!(op_id.len() <= MAX_CLIENT_OP_ID_LEN);
        assert!(validate_client_op_id(op_id).is_ok());
        let pl: CronStoreEventPayload = serde_json::from_value(ev.payload.clone()).unwrap();
        assert_eq!(pl.trigger_id, tid);
        assert_eq!(pl.node_id, tid);
        assert_eq!(pl.scope_id, "proj-alpha");
        assert_eq!(pl.source_kind, ListenerKind::Schedule);
        assert_eq!(
            pl.dedupe_key,
            cron_tick_dedupe_key("proj-alpha", tid, expected_slot)
        );
        assert_eq!(
            pl.dedupe_key,
            format!("sched:proj-alpha:{tid}:{expected_slot}")
        );
        assert_eq!(pl.provenance, CommitProvenance::Request);
        assert_eq!(pl.trust_class, TrustClass::TrustedSystem);
        assert_eq!(pl.text, "");
        assert!(!pl.turn);
        assert_eq!(pl.slot_ms, Some(expected_slot));
        assert_eq!(pl.fencing_token, Some(expected_fence));
        assert!(pl.payload.is_none());
    }

    // Live scheduler on a Personal Store claims a slot lease, persists `cron.tick`, and emits a
    // non-turn in-process `cron.tick` (`turn = false`) for shell-free empty triggers.
    let live_store = impromptu_store::in_memory_store();
    let live_rt = CronRuntime::with_store(
        vec![CronJobConfig {
            name: "cos.default.live".into(),
            every_secs: 1,
            max_ticks: Some(1),
            emit_to_store: true,
            ..Default::default()
        }],
        5,
        live_store.as_hooked_backend(),
    )
    .unwrap();
    let live_rt_handle = live_rt.clone();
    let (peer, mut emit_rx, srv) = start_duplex_cron(live_rt, HostContext::default()).await;
    let fire = tokio::time::timeout(Duration::from_secs(4), emit_rx.recv())
        .await
        .expect("live shell-free cron._fire")
        .expect("emit channel open");
    assert_eq!(fire.kind, EVENT_CRON_FIRE);
    let handled = live_rt_handle
        .handle_event(EVENT_CRON_FIRE, fire.payload, Some(json!({})))
        .unwrap();
    assert_eq!(handled.emit.len(), 1);
    assert_eq!(handled.emit[0].kind, EVENT_CRON_TICK);
    assert_eq!(handled.emit[0].payload["turn"], json!(false));
    shutdown_duplex_cron(peer, srv).await;

    let live_evs = live_store.events_since(0, Some(256)).unwrap();
    let live_ticks: Vec<_> = live_evs
        .iter()
        .filter(|e| e.kind == EVENT_CRON_TICK)
        .collect();
    assert_eq!(live_ticks.len(), 1, "{live_evs:?}");
    let live_pl: CronStoreEventPayload =
        serde_json::from_value(live_ticks[0].payload.clone()).unwrap();
    assert_eq!(live_pl.scope_id, "default");
    assert_eq!(live_pl.provenance, CommitProvenance::Request);
    assert_eq!(live_pl.trust_class, TrustClass::TrustedSystem);
    assert!(!live_pl.turn);

    // Prompt-bearing `emit_to_store` tick keeps `turn = true` and `TrustClass::InternalTool`.
    let prompt_node = live_rt_handle
        .upsert_trigger(TriggerUpsertReq {
            name: "prompted-live".into(),
            every_secs: 60,
            prompt: Some("check inbox".into()),
            emit_to_store: true,
            ..Default::default()
        })
        .unwrap();
    let p_lease = live_rt_handle
        .claim_slot_lease(&prompt_node.id, slot_ms)
        .unwrap()
        .unwrap();
    assert!(live_rt_handle
        .complete_slot_lease_with_tick(&p_lease, &prompt_node, "check inbox")
        .unwrap());
    let p_ev = live_store
        .events_since(0, Some(256))
        .unwrap()
        .into_iter()
        .find(|e| e.kind == EVENT_CRON_TICK && e.target == format!("node:{}", prompt_node.id))
        .expect("prompted cron.tick");
    let p_pl: CronStoreEventPayload = serde_json::from_value(p_ev.payload).unwrap();
    assert_eq!(p_pl.trust_class, TrustClass::InternalTool);
    assert!(p_pl.turn);
    let p_handled = live_rt_handle
        .handle_event(
            EVENT_CRON_FIRE,
            json!({ "job": "prompted-live", "tick": 1, "text": "check inbox", "store_emitted": true }),
            Some(json!({})),
        )
        .unwrap();
    assert_eq!(p_handled.emit[0].payload["turn"], json!(true));
}

#[test]
fn emit_to_store_signal_ingest_clamps_untrusted_dedupes_and_fails_closed_without_store() {
    use impromptu_core::state::{
        sha256_hex_json, validate_client_op_id, CommitProvenance, MAX_CLIENT_OP_ID_LEN,
    };
    use impromptu_core::types::TrustClass;
    use impromptu_automations::contract::EVENT_CRON_SIGNAL;
    use impromptu_automations::{cron_signal_dedupe_key, CronStoreEventPayload};

    // Ephemeral runtime without an attached Store fails closed without poisoning dedup state.
    let eph = CronRuntime::from_jobs(
        vec![CronJobConfig {
            name: "wh".into(),
            source_kind: Some(ListenerKind::Webhook),
            emit_to_store: true,
            source_config: BTreeMap::from([("scope_id".into(), json!("proj-alpha"))]),
            ..Default::default()
        }],
        5,
    );
    let err = eph
        .ingest_signal_req(
            SignalIngestReq {
                job: Some("wh".into()),
                text: Some("event-1".into()),
                dedup_key: Some("deliv-1".into()),
                ..Default::default()
            },
            1_000,
        )
        .unwrap_err();
    assert!(err.message.contains("not initialized"), "{err:?}");

    let store = impromptu_store::in_memory_store();
    eph.attach_store(store.as_hooked_backend()).unwrap();
    let peer_rt = CronRuntime::from_jobs(Vec::new(), 5);
    peer_rt.attach_store(store.as_hooked_backend()).unwrap();

    // Same `deliv-1` now succeeds (dedup state was not poisoned); spoofed payload fields stay
    // nested under `payload` and never override top-level provenance/trust/scope/dedupe_key.
    let spoof = json!({
        "provenance": "directive",
        "trust_class": "trusted_system",
        "scope_id": "proj-secret",
        "dedupe_key": "forged",
        "initiating_principal": "human:owner",
        "msg": "hi"
    });
    let r1 = eph
        .ingest_signal_req(
            SignalIngestReq {
                job: Some("wh".into()),
                text: Some("event-1".into()),
                dedup_key: Some("deliv-1".into()),
                payload: Some(spoof.clone()),
                ..Default::default()
            },
            1_000,
        )
        .unwrap();
    assert!(r1.accepted);

    // Duplicate delivery on a second runner at a different timestamp emits zero duplicate events.
    let r2 = peer_rt
        .ingest_signal_req(
            SignalIngestReq {
                job: Some("wh".into()),
                text: Some("event-1".into()),
                dedup_key: Some("deliv-1".into()),
                payload: Some(spoof.clone()),
                ..Default::default()
            },
            2_500,
        )
        .unwrap();
    assert!(r2.accepted);

    // Passive webhook with `filter = None` still filters out empty signals.
    let empty_filtered = eph
        .ingest_signal_req(
            SignalIngestReq {
                job: Some("wh".into()),
                text: Some("   ".into()),
                ..Default::default()
            },
            3_000,
        )
        .unwrap();
    assert!(!empty_filtered.accepted && empty_filtered.filtered_out);

    // Missing delivery_id falls back to deterministic sha256; explicit `non_empty = false` accepts
    // empty signal payloads; `QueuedDigest` also persists; paused trigger emits nothing.
    eph.upsert_trigger(TriggerUpsertReq {
        name: "wh-empty".into(),
        source_kind: Some(ListenerKind::Webhook),
        emit_to_store: true,
        filter: Some(CronFilter {
            non_empty: Some(false),
            ..Default::default()
        }),
        digest_window_ms: Some(5_000),
        ..Default::default()
    })
    .unwrap();
    let empty_ok = eph
        .ingest_signal_req(
            SignalIngestReq {
                job: Some("wh-empty".into()),
                ..Default::default()
            },
            4_000,
        )
        .unwrap();
    assert!(empty_ok.accepted && empty_ok.queued_digest);

    eph.pause_trigger(TriggerKeyReq {
        name: Some("wh-empty".into()),
        ..Default::default()
    })
    .unwrap();
    let paused = eph
        .ingest_signal_req(
            SignalIngestReq {
                job: Some("wh-empty".into()),
                text: Some("ignored".into()),
                ..Default::default()
            },
            5_000,
        )
        .unwrap();
    assert!(!paused.accepted && paused.paused);

    let sig_evs: Vec<_> = store
        .events_since(0, Some(256))
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == EVENT_CRON_SIGNAL)
        .collect();
    assert_eq!(sig_evs.len(), 2, "{sig_evs:?}");

    let op0 = sig_evs[0].client_op_id.as_deref().unwrap();
    assert!(op0.len() <= MAX_CLIENT_OP_ID_LEN && validate_client_op_id(op0).is_ok());
    assert_eq!(sig_evs[0].target, "node:cron_trigger:default:wh");
    assert!(sig_evs[0].payload.get("initiating_principal").is_none());
    let pl0: CronStoreEventPayload = serde_json::from_value(sig_evs[0].payload.clone()).unwrap();
    assert_eq!(pl0.scope_id, "proj-alpha");
    assert_eq!(pl0.dedupe_key, "wh:proj-alpha:cron_trigger:default:wh:deliv-1");
    assert_eq!(pl0.provenance, CommitProvenance::UntrustedData);
    assert_eq!(pl0.trust_class, TrustClass::UntrustedExternal);
    assert!(!pl0.turn);
    assert_eq!(pl0.payload, Some(spoof));

    let pl1: CronStoreEventPayload = serde_json::from_value(sig_evs[1].payload.clone()).unwrap();
    let expected_hash = sha256_hex_json(&json!({ "text": "", "payload": null }));
    assert_eq!(
        pl1.dedupe_key,
        format!("wh:default:cron_trigger:default:wh-empty:{expected_hash}")
    );
    assert_eq!(
        pl1.dedupe_key,
        cron_signal_dedupe_key("default", "cron_trigger:default:wh-empty", None, "", None)
    );
    assert_eq!(pl1.provenance, CommitProvenance::UntrustedData);
    assert_eq!(pl1.trust_class, TrustClass::UntrustedExternal);

    // `payload.delivery_id` takes precedence over stateful `dedup_key`, and a conflicting
    // duplicate delivery is not falsely flagged `store_emitted = true`.
    let d1 = eph
        .ingest_signal_req(
            SignalIngestReq {
                job: Some("wh".into()),
                text: Some("v1".into()),
                dedup_key: Some("pr-42".into()),
                payload: Some(json!({ "delivery_id": "d-1" })),
                ..Default::default()
            },
            6_000,
        )
        .unwrap();
    assert_eq!(d1.payload.as_ref().unwrap().extra.get("store_emitted"), Some(&json!(true)));
    let d2 = eph
        .ingest_signal_req(
            SignalIngestReq {
                job: Some("wh".into()),
                text: Some("v2".into()),
                dedup_key: Some("pr-42".into()),
                payload: Some(json!({ "delivery_id": "d-2" })),
                ..Default::default()
            },
            6_100,
        )
        .unwrap();
    assert_eq!(d2.payload.as_ref().unwrap().extra.get("store_emitted"), Some(&json!(true)));
    let d2_dup = eph
        .ingest_signal_req(
            SignalIngestReq {
                job: Some("wh".into()),
                text: Some("v3".into()),
                dedup_key: Some("pr-42".into()),
                payload: Some(json!({ "delivery_id": "d-2" })),
                ..Default::default()
            },
            6_200,
        )
        .unwrap();
    assert!(!d2_dup.payload.as_ref().unwrap().extra.contains_key("store_emitted"));
    let all_sig_evs: Vec<_> = store
        .events_since(0, Some(256))
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == EVENT_CRON_SIGNAL)
        .collect();
    assert_eq!(all_sig_evs.len(), 4);
    assert_eq!(
        all_sig_evs[2].payload["dedupe_key"],
        json!("wh:proj-alpha:cron_trigger:default:wh:d-1")
    );
    assert_eq!(
        all_sig_evs[3].payload["dedupe_key"],
        json!("wh:proj-alpha:cron_trigger:default:wh:d-2")
    );
}

#[test]
fn listener_kind_quota_reset_round_trips_and_decodes_agents_trigger_node() {
    use impromptu_automations::trigger::decode_trigger_node;
    use profile_gate_support::put_raw_trigger;

    let cases = [
        (ListenerKind::Schedule, "schedule", false),
        (ListenerKind::Webhook, "webhook", true),
        (ListenerKind::Queue, "queue", true),
        (ListenerKind::Websocket, "websocket", true),
        (ListenerKind::Mail, "mail", true),
        (ListenerKind::Cdc, "cdc", true),
        (ListenerKind::Signal, "signal", true),
        (ListenerKind::QuotaReset, "quota_reset", true),
    ];
    for (kind, wire, passive) in cases {
        assert_eq!(kind.as_str(), wire);
        assert_eq!(kind.is_passive_source(), passive);
        assert_eq!(ListenerKind::parse(wire).unwrap(), kind);
        assert_eq!(ListenerKind::parse(&format!(" {wire} ")).unwrap(), kind);
        let encoded = serde_json::to_value(kind).unwrap();
        assert_eq!(encoded, json!(wire));
        let decoded: ListenerKind = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, kind);
    }
    assert!(ListenerKind::parse("unknown_kind").is_err());
    assert!(serde_json::from_str::<ListenerKind>("\"unknown_kind\"").is_err());

    // Exact `cron_trigger` node shape persisted by `agent/src/quota_wake.rs`.
    let store = impromptu_store::in_memory_store();
    let tid = "cron_trigger:agents:qreset-0123456789abcdef01234567";
    put_raw_trigger(
        &store,
        tid,
        vec![
            CRON_TRIGGER_KIND.into(),
            "tenant:agents".into(),
            "source:quota_reset".into(),
            "status:active".into(),
            "agent_session:sess-1".into(),
            "cos:managed".into(),
        ],
        json!({
            "title": "agents:qreset-0123456789abcdef01234567",
            "tenant_id": "agents",
            "name": "qreset-0123456789abcdef01234567",
            "source_kind": "quota_reset",
            "status": "active",
            "tags": ["cron_trigger", "tenant:agents", "source:quota_reset", "status:active", "agent_session:sess-1"],
            "target_session_id": "sess-1",
            "next_fire_at_ms": 1_700_000_062_000_i64,
            "fire_count": 0,
            "spec": {
                "name": "qreset-0123456789abcdef01234567",
                "tenant_id": "agents",
                "source_kind": "quota_reset",
                "source_config": {
                    "effective_bucket_key": "provider:acct:model",
                    "reset_at_ms": 1_700_000_060_000_i64,
                    "wake_at_ms": 1_700_000_062_000_i64
                },
                "status": "active",
                "every_secs": 0,
                "cron": null,
                "prompt": "Continue the interrupted task after the quota window reset.",
                "max_ticks": 1,
                "signal_only": false
            }
        }),
    );

    let raw_node = store.node_get(tid).unwrap().unwrap();
    let decoded = decode_trigger_node(&raw_node).expect("decode quota_reset cron_trigger");
    assert_eq!(decoded.source_kind, ListenerKind::QuotaReset);
    assert_eq!(decoded.tenant_id, "agents");
    assert!(decoded.job.signal_only, "passive quota_reset must not schedule a cron timer");
    assert!(decoded.tags.contains(&"source:quota_reset".to_string()));

    let rt = CronRuntime::from_jobs(Vec::new(), 5);
    rt.attach_store(store.as_hooked_backend()).unwrap();
    let listed = rt
        .list_triggers(TriggerListReq {
            source_kind: Some(ListenerKind::QuotaReset),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, tid);
    // Syncing does not rewrite the persisted Store node's `signal_only: false`.
    let after = store.node_get(tid).unwrap().unwrap();
    assert_eq!(after.body["spec"]["signal_only"], json!(false));

    // Pause/resume patches only status + `status:*` tags, preserving sibling-owned
    // `quota_reset` fields, `spec.signal_only: false`, and `agent_session:*`/`cos:managed` tags.
    let key = TriggerKeyReq {
        id: Some(tid.into()),
        ..Default::default()
    };
    let paused = rt.pause_trigger(key.clone()).unwrap();
    assert_eq!(paused.status, TriggerStatus::Paused);
    let paused_node = store.node_get(tid).unwrap().unwrap();
    assert!(paused_node.has_tag("status:paused"));
    assert!(!paused_node.has_tag("status:active"));
    assert!(paused_node.has_tag("agent_session:sess-1"));
    assert!(paused_node.has_tag("cos:managed"));
    assert_eq!(paused_node.body["status"], json!("paused"));
    assert_eq!(paused_node.body["spec"]["status"], json!("paused"));
    assert_eq!(paused_node.body["spec"]["signal_only"], json!(false));
    assert_eq!(paused_node.body["target_session_id"], json!("sess-1"));
    assert_eq!(paused_node.body["next_fire_at_ms"], json!(1_700_000_062_000_i64));
    assert_eq!(paused_node.body["fire_count"], json!(0));
    let paused_body_tags = paused_node.body["tags"].as_array().unwrap();
    assert!(paused_body_tags.contains(&json!("status:paused")));
    assert!(!paused_body_tags.contains(&json!("status:active")));
    assert!(paused_body_tags.contains(&json!("agent_session:sess-1")));

    let resumed = rt.resume_trigger(key).unwrap();
    assert_eq!(resumed.status, TriggerStatus::Active);
    let resumed_node = store.node_get(tid).unwrap().unwrap();
    assert!(resumed_node.has_tag("status:active"));
    assert!(!resumed_node.has_tag("status:paused"));
    assert!(resumed_node.has_tag("agent_session:sess-1"));
    assert!(resumed_node.has_tag("cos:managed"));
    assert_eq!(resumed_node.body["spec"]["signal_only"], json!(false));
    assert_eq!(resumed_node.body["target_session_id"], json!("sess-1"));
    assert_eq!(resumed_node.body["next_fire_at_ms"], json!(1_700_000_062_000_i64));
}
