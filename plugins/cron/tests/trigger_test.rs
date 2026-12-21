//! Integration and unit tests for Store-backed runtime `cron_trigger` nodes, per-tenant
//! `Source` listener registration/isolation, deterministic pre-filters, and OOP RPC/tools.

use impromptu_turn::ContextTurnExt;
#[path = "../../../plugins/turn/tests/common/mod.rs"]
mod common;

use common::MockModel;
use impromptu_core::plugin::{
    EmitMsg,
    EventParams,
    HelloParams,
    HelloReply,
    HostContext,
    PluginManifest,
    ShutdownParams,
    CORE_PLUGIN_RPC_VERSION,
    METHOD_EVENT_EMIT,
    METHOD_EVENT_OBSERVE,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
};
use impromptu_turn::plugin::ExecPlugins;
use impromptu_core::rpc::{RpcPeer, RpcRegistry};
use impromptu_core::{Context, Input};
use impromptu_cron::filter::CronFilter;
use impromptu_cron::trigger::{
    CronTriggerNode, ListenerKind, SignalIngestReq, SignalIngestRes, TriggerDeleteReq,
    TriggerDeleteRes, TriggerGetReq, TriggerKeyReq, TriggerListReq, TriggerListRes,
    TriggerStatus, TriggerUpsertReq, CRON_TRIGGER_KIND, RPC_SIGNAL_INGEST,
    RPC_TRIGGER_DELETE, RPC_TRIGGER_GET, RPC_TRIGGER_LIST, RPC_TRIGGER_PAUSE,
    RPC_TRIGGER_RESUME, RPC_TRIGGER_UPSERT,
};
use impromptu_cron::{plugin_builder, CronJobConfig, CronRuntime, CronTickPayload};
use impromptu_store::{Caller, NodePutReq, NodeQuery};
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
                            == Some("cron")
                    {
                        return absolutize(p);
                    }
                }
            }
        }
    }
    panic!("could not locate plugins/cron/plugin.toml");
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
        store.clone(),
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
    let rt = CronRuntime::with_store(Vec::new(), 5, store).unwrap();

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
    let rt = CronRuntime::with_store(Vec::new(), 5, store.clone()).unwrap();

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

    let mut plugins = ExecPlugins::load_from_config(Some(&cfg_path)).unwrap();
    plugins.prepare().await.unwrap();
    let mut ctx = Context::with_model(Arc::new(MockModel::static_reply("ok"))).with(|c| plugins.register(c));

    let tool_names: Vec<&str> = ctx.funcs.iter().map(|f| f.name.as_str()).collect();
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

    let upsert_tool = ctx
        .funcs
        .iter()
        .find(|f| f.name == "cron_trigger_upsert")
        .unwrap();
    let out = upsert_tool
        .invoke(
            Input::new("cron_trigger_upsert", impromptu_core::Event::new("tool", json!({
                    "tenant_id": "tenant-e2e",
                    "name": "cdc-feed",
                    "source_kind": "cdc",
                    "filter": { "contains": ["INSERT"] }
                })), 0),
            None,
        )
        .await
        .unwrap();
    let upserted: CronTriggerNode = serde_json::from_str(out.as_text().unwrap()).unwrap();
    assert_eq!(upserted.id, "cron_trigger:tenant-e2e:cdc-feed");
    assert_eq!(upserted.source_kind, ListenerKind::Cdc);

    let list_tool = ctx
        .funcs
        .iter()
        .find(|f| f.name == "cron_trigger_list")
        .unwrap();
    let list_out = list_tool
        .invoke(
            Input::new("cron_trigger_list", impromptu_core::Event::new("tool", json!({ "tenant_id": "tenant-e2e" })), 0),
            None,
        )
        .await
        .unwrap();
    let list_res: TriggerListRes =
        serde_json::from_str(list_out.as_text().unwrap()).unwrap();
    assert_eq!(list_res.triggers.len(), 1);
    assert_eq!(list_res.triggers[0].id, upserted.id);

    ctx.funcs.clear();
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
        CronRuntime::default(),
        HostContext {
            store_target: Some(db.to_string_lossy().into_owned()),
            ..Default::default()
        },
    )
    .await;
    assert!(with_host_store.has_background_source);

    // 5. Explicit in-memory Store -> true.
    let with_mem_store = oop_hello_for(
        CronRuntime::with_store(Vec::new(), 5, impromptu_store::in_memory_store()).unwrap(),
        HostContext::default(),
    )
    .await;
    assert!(with_mem_store.has_background_source);
}
