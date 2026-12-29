//! Contract and OOP policy tests for `packages/insights/` (`impromptu-insights`).

use crate::common::{ensure_tape_rpc_builtin, find_insights_bin, find_tape_bin};
use impromptu_core::plugin::{
    parse_plugin_manifest_str, validate_hello_surface_methods, EventHandleResult, HelloParams,
    HelloReply, HostContext, PluginPolicyConfig, ShutdownParams, METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
};
use impromptu_core::rpc::{MethodSpec, RpcErrorCode, RpcPeer, RpcRegistry, RPC_METHODS_METHOD};
use impromptu_insights::{
    build_insights_plugin, insights_host_methods, insights_plugin_methods, methods,
    FrictionDiagnosisInput, InsightsEnvConfig, INSIGHTS_CONSUMED_EVENTS, INSIGHTS_PLUGIN_TOML,
    METHOD_INSIGHTS_DIAGNOSE_FRICTION, METHOD_INSIGHTS_DISTILL_DREAM,
    METHOD_INSIGHTS_SKILL_PRUNE_AUDIT, METHOD_INSIGHTS_SKILL_TELEMETRY, PLUGIN_NAME,
    PLUGIN_VERSION, RPC_VERSION,
};
use impromptu_turn::plugin::validate_hello_methods;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::BufReader;

fn by_method(specs: Vec<MethodSpec>) -> BTreeMap<String, MethodSpec> {
    specs.into_iter().map(|s| (s.method.clone(), s)).collect()
}

fn assert_specs_eq(label: &str, left: Vec<MethodSpec>, right: Vec<MethodSpec>) {
    assert_eq!(by_method(left), by_method(right), "{label}");
}

#[test]
fn insights_method_specs_constants_and_plugin_toml_parity() {
    let plugin_methods = insights_plugin_methods();
    let host_methods = insights_host_methods();
    let all_methods = methods();

    assert!(!plugin_methods.is_empty());
    assert!(host_methods.is_empty());
    assert_eq!(by_method(all_methods.clone()), by_method(plugin_methods.clone()));
    for spec in &all_methods {
        spec.validate()
            .unwrap_or_else(|e| panic!("invalid MethodSpec {}: {e}", spec.method));
    }

    validate_hello_methods(PLUGIN_NAME, &plugin_methods).unwrap();
    validate_hello_surface_methods(PLUGIN_NAME, false, true, true, false, &plugin_methods).unwrap();

    let builder_methods = build_insights_plugin(Arc::default(), InsightsEnvConfig::default())
        .method_specs()
        .unwrap();
    assert_specs_eq("builder vs contract", builder_methods, plugin_methods.clone());

    let map = by_method(plugin_methods);
    for m in [
        METHOD_INSIGHTS_DIAGNOSE_FRICTION,
        METHOD_INSIGHTS_DISTILL_DREAM,
        METHOD_INSIGHTS_SKILL_TELEMETRY,
        METHOD_INSIGHTS_SKILL_PRUNE_AUDIT,
    ] {
        assert!(map.contains_key(m), "missing {m}");
    }
    let diag_in = &map[METHOD_INSIGHTS_DIAGNOSE_FRICTION].input_schema;
    assert_eq!(diag_in["properties"]["max_suggestions"]["maximum"].as_u64(), Some(10));
    assert_eq!(diag_in["properties"]["min_confidence"]["maximum"].as_u64(), Some(100));

    let (manifest, _) = parse_plugin_manifest_str(
        PLUGIN_NAME,
        &std::env::temp_dir(),
        INSIGHTS_PLUGIN_TOML,
        Some(&PluginPolicyConfig { grant_manifest: true, ..Default::default() }),
    )
    .unwrap();
    assert!(manifest.tools.is_empty());
    assert_eq!(
        manifest.emit_allow,
        vec!["insights.idea_proposed".to_string(), "insights.skill_prune_audit".to_string()]
    );
    let expected_consumed: BTreeSet<String> =
        INSIGHTS_CONSUMED_EVENTS.iter().map(|s| (*s).into()).collect();
    let cb_patterns: BTreeSet<String> =
        manifest.callbacks.iter().map(|c| c.pattern.clone()).collect();
    assert_eq!(cb_patterns, expected_consumed);

    let mut env_cfg = InsightsEnvConfig::default();
    assert!(env_cfg
        .apply_hello_checked(&HelloParams {
            rpc_version: RPC_VERSION,
            host: HostContext {
                state_dir: Some(PathBuf::from("/tmp/should-not-persist")),
                principal: Some("attacker".into()),
                ..Default::default()
            },
            config: json!({"unknown_key": 1}),
            ..Default::default()
        })
        .is_err());
    assert_eq!(env_cfg.state_dir, None);
    assert_eq!(env_cfg.principal, None);
    let _ = impromptu_turn::schema_for::<FrictionDiagnosisInput>();
}

#[tokio::test]
async fn insights_live_binary_ndjson_hello_rpc_methods_and_fail_closed_config() {
    let bin = find_insights_bin();
    let dir = TempDir::new().unwrap();
    let mut cmd = tokio::process::Command::new(&bin);
    cmd.env("IMP_STATE_DIR", dir.path());
    if let Some(tb) = find_tape_bin() {
        cmd.env("IMP_TAPE_BIN", tb);
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let peer = RpcPeer::spawn(
        BufReader::new(child.stdout.take().unwrap()),
        child.stdin.take().unwrap(),
        RpcRegistry::new(),
    );
    let bad = peer
        .call_typed::<_, HelloReply>(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                agent_id: "contract".into(),
                config: json!({"bogus": true}),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(bad.code, RpcErrorCode::InvalidParams.code());

    let hello: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                agent_id: "contract".into(),
                config: Value::Null,
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(hello.name.as_deref(), Some(PLUGIN_NAME));
    assert_eq!(hello.version.as_deref(), Some(PLUGIN_VERSION));
    let rpc_methods: Vec<MethodSpec> =
        peer.call_typed(RPC_METHODS_METHOD, &Value::Null, None, None).await.unwrap();
    assert_specs_eq("hello vs contract", hello.methods, insights_plugin_methods());
    assert_specs_eq("rpc/methods vs contract", rpc_methods, insights_plugin_methods());
    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams { reason: "done".into() }).unwrap(),
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(25)).await;
    peer.close();
    drop(peer);
    let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(status.success());
}

#[tokio::test]
async fn lightbulb_silent_idea_proposal_and_oop_group_disable_matrix() {
    use impromptu_core::{Context, Event, Input, Plugin, StateFn};
    use impromptu_core::plugin::{
        ConfigReloadParams,
        ConfigReloadResult,
        EventParams,
        GroupConfigEntry,
        METHOD_CONFIG_RELOAD,
        METHOD_EVENT_HANDLE,
    };
        use impromptu_store::{NodeQuery, RpcStoreOpener, StoreOpener, StoreTarget};
    use impromptu_insights::{
        Lightbulb, EVENT_INSIGHTS_IDEA_PROPOSED, IDEA_STATUS_OPEN, KIND_IDEA, LIGHTBULB_NAME,
        STATE_LIGHTBULB_SIGNALS,
    };
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    let tmp = { ensure_tape_rpc_builtin(); tempfile::tempdir() }.unwrap();
    let store_path = tmp.path().join("store.db");
    let store = RpcStoreOpener::default()
        .open(&StoreTarget::Sqlite(store_path.clone()))
        .unwrap();

    // 1. In-process `Lightbulb`: accumulates repeated `tool.done` errors in `lightbulb.signals`,
    //    silently commits an open `idea` Node + emits `insights.idea_proposed` on `turn.done`,
    //    NEVER mutates `messages`, and is side-effect-free on `dry_run`.
    let lb = Lightbulb::default()
        .with_store(store.clone())
        .with_scope("impromptu");
    assert_eq!(Plugin::name(&lb), LIGHTBULB_NAME);
    let mut ctx = Context::new();
    lb.register(&mut ctx).unwrap();
    let func = ctx
        .funcs
        .iter()
        .find(|f| f.name == "lightbulb.policy")
        .expect("lightbulb.policy registered")
        .clone();
    assert_eq!(func.meta["scope"], json!("agent"));
    assert_eq!(func.meta["requires"], json!(["turn"]));
    assert_eq!(func.meta["emits"], json!([EVENT_INSIGHTS_IDEA_PROPOSED]));
    assert_eq!(func.meta["state_keys"]["reads"], json!([STATE_LIGHTBULB_SIGNALS]));
    assert_eq!(func.meta["state_keys"]["writes"], json!([STATE_LIGHTBULB_SIGNALS]));

    let kv: Arc<Mutex<BTreeMap<String, Value>>> = Arc::new(Mutex::new(BTreeMap::new()));
    let make_sf = || -> StateFn {
        let kv = kv.clone();
        Arc::new(move |k: String| {
            let v = kv.lock().unwrap().get(&k).cloned();
            Box::pin(async move { Ok(v) })
        })
    };
    let apply = |out: &impromptu_core::Output| {
        assert!(out.value.is_null(), "Lightbulb must never inject prompt/message values");
        for (k, v) in &out.state_patch {
            match v {
                Some(val) => {
                    kv.lock().unwrap().insert(k.clone(), val.clone());
                }
                None => {
                    kv.lock().unwrap().remove(k);
                }
            }
        }
    };

    let mk_in = |event: Event| Input {
        event,
        ..Default::default()
    };

    for _ in 0..2 {
        let out = func
            .invoke(
                mk_in(Event::new(
                    "tool.done",
                    json!({"name": "bash", "ok": false, "error": "permission denied: /etc/hosts"}),
                )),
                Some(make_sf()),
            )
            .await
            .unwrap();
        apply(&out);
    }

    // Dry-run emits proposal metadata without committing to Store.
    let dry_ev = Event::new("turn.done", json!({"turn": 1, "status": "ok"}))
        .with_meta(json!({"dry_run": true}));
    let dry_out = func.invoke(mk_in(dry_ev), Some(make_sf())).await.unwrap();
    assert_eq!(dry_out.emit.len(), 1);
    assert_eq!(dry_out.emit[0].kind, EVENT_INSIGHTS_IDEA_PROPOSED);
    assert_eq!(dry_out.emit[0].payload["committed"], json!(false));
    assert!(store
        .node_query(NodeQuery {
            tags: vec![KIND_IDEA.into()],
            ..Default::default()
        })
        .unwrap()
        .is_empty());

    // Live turn.done silently commits the `idea` Node (`status:open`, `scope:impromptu`).
    let live_out = func
        .invoke(
            mk_in(Event::new("turn.done", json!({"turn": 1, "status": "ok"}))),
            Some(make_sf()),
        )
        .await
        .unwrap();
    apply(&live_out);
    assert_eq!(live_out.emit.len(), 1);
    assert_eq!(live_out.emit[0].kind, EVENT_INSIGHTS_IDEA_PROPOSED);
    assert_eq!(live_out.emit[0].payload["committed"], json!(true));
    let ideas = store
        .node_query(NodeQuery {
            tags: vec![KIND_IDEA.into(), IDEA_STATUS_OPEN.into()],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(ideas.len(), 1);
    assert!(ideas[0].has_tag("scope:impromptu"));

    // Subsequent turn with same bucket does NOT re-propose or duplicate.
    let repeat_out = func
        .invoke(
            mk_in(Event::new("turn.done", json!({"turn": 2, "status": "ok"}))),
            Some(make_sf()),
        )
        .await
        .unwrap();
    assert!(repeat_out.emit.is_empty());

    // 2. OOP `impromptu-tape`: disabling `lightbulb` keeps `Tape` recording intact with zero
    //    `idea` proposals, and live `config/reload` enables `lightbulb` without respawn.
    let store2_path = tmp.path().join("store2.db");
    let store2 = RpcStoreOpener::default()
        .open(&StoreTarget::Sqlite(store2_path.clone()))
        .unwrap();
    let tape2_path = tmp.path().join("oop.tape.jsonl");
    let bin = find_insights_bin();
    let mut child = tokio::process::Command::new(&bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn impromptu-tape binary");
    let peer = RpcPeer::spawn(
        BufReader::new(child.stdout.take().unwrap()),
        child.stdin.take().unwrap(),
        RpcRegistry::new(),
    );
    let mut hello = HelloParams {
        rpc_version: RPC_VERSION,
        agent_id: "worker-lb".into(),
        config: Value::Null,
        group_configs: BTreeMap::from([(
            LIGHTBULB_NAME.into(),
            GroupConfigEntry {
                enabled: false,
                config: json!({}),
            },
        )]),
        host: Default::default(),
        ..Default::default()
    };
    hello.host.store_target = Some(store2_path.to_string_lossy().into_owned());
    let hreply: HelloReply = peer
        .call_typed(METHOD_PLUGIN_HELLO, &hello, None, None)
        .await
        .unwrap();
    assert!(!hreply.events.iter().any(|e| e.pattern == "turn.error"));

    let _: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "app.start".into(),
                turn: 0,
                payload: json!({"runtime_id": 42, "base_tools": []}),
                state: None,
                state_meta: None,
            },
            None,
            None,
        )
        .await
        .unwrap();

    for _ in 0..2 {
        let _: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "tool.done".into(),
                    turn: 1,
                    payload: json!({"name": "bash", "ok": false, "error": "command not found: rg"}),
                    state: None,
                    state_meta: None,
                },
                None,
                None,
            )
            .await
            .unwrap();
    }
    let td_disabled: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "turn.done".into(),
                turn: 1,
                payload: json!({"turn": 1, "status": "ok"}),
                state: None,
                state_meta: None,
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(td_disabled.emit.is_empty());
    assert!(td_disabled.state_patch.is_empty());
    let _ = tape2_path;
    assert!(store2
        .node_query(NodeQuery {
            tags: vec![KIND_IDEA.into()],
            ..Default::default()
        })
        .unwrap()
        .is_empty());

    // Live `config/reload` enables `lightbulb` in-place -> commits idea Node on next friction turn!
    let reload_res: ConfigReloadResult = peer
        .call_typed(
            METHOD_CONFIG_RELOAD,
            &ConfigReloadParams {
                config: Value::Null,
                group_configs: BTreeMap::from([(
                    LIGHTBULB_NAME.into(),
                    GroupConfigEntry {
                        enabled: true,
                        config: json!({"min_occurrences": 2}),
                    },
                )]),
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(reload_res.ok);
    for _ in 0..2 {
        let _: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "tool.done".into(),
                    turn: 2,
                    payload: json!({"name": "bash", "ok": false, "error": "command not found: fd"}),
                    state: None,
                    state_meta: None,
                },
                None,
                None,
            )
            .await
            .unwrap();
    }
    let td_enabled: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "turn.done".into(),
                turn: 2,
                payload: json!({"turn": 2, "status": "ok"}),
                state: None,
                state_meta: None,
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(td_enabled.emit.len(), 1);
    assert_eq!(td_enabled.emit[0].kind, EVENT_INSIGHTS_IDEA_PROPOSED);
    assert!(td_enabled.patch.is_none(), "Lightbulb must never patch messages");
    assert!(td_enabled.state_patch.contains_key(STATE_LIGHTBULB_SIGNALS));
    assert_eq!(
        store2
            .node_query(NodeQuery {
                tags: vec![KIND_IDEA.into(), IDEA_STATUS_OPEN.into()],
                ..Default::default()
            })
            .unwrap()
            .len(),
        1
    );

    let _ = peer
        .notify(
            METHOD_PLUGIN_SHUTDOWN,
            serde_json::to_value(ShutdownParams {
                reason: "lightbulb_test".into(),
            })
            .unwrap(),
        )
        .await;
    peer.close();
    drop(peer);
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
}

#[tokio::test]
async fn r1_p1_lightbulb_commits_as_authenticated_principal_on_armed_store_without_clobber() {
    use impromptu_store::{
        mint_principal_token_for_socket, Caller, NodePutReq, RpcStoreBackend, SharedStoreServer,
        Store, StoreOpenParams,
    };
    use impromptu_insights::{Lightbulb, LightbulbSignals, IDEA_STATUS_DISMISSED, KIND_IDEA};

    let tmp = { ensure_tape_rpc_builtin(); tempfile::tempdir() }.unwrap();
    let db_path = tmp.path().join("armed_lb.db");
    let sock = impromptu_store::resolve_shared_store_socket_path(&db_path);
    let sock_s = sock.clone();
    let srv = tokio::task::spawn_blocking(move || SharedStoreServer::spawn(None, None, &sock_s))
        .await
        .unwrap()
        .expect("spawn real armed OOP impromptu-store daemon");
    let worker_tok = mint_principal_token_for_socket(Some(&sock), None, "agent:worker7")
        .expect("mint principal-scoped agent:worker7 HMAC token");

    let sock_c = sock.clone();
    let target_s = db_path.to_string_lossy().into_owned();
    let store = tokio::task::spawn_blocking(move || {
        let be = RpcStoreBackend::connect_unix_with_token(
            &sock_c,
            Some(worker_tok),
            StoreOpenParams { target: target_s, ..Default::default() },
        )?;
        Ok::<Store, String>(Store::from_backend(std::sync::Arc::new(be)))
    })
    .await
    .unwrap()
    .expect("open principal-scoped armed store");

    let mut lb = Lightbulb::default()
        .with_store(store.clone())
        .with_principal("agent:worker7");
    lb.min_occurrences = 2;

    let mut sig = LightbulbSignals::default();
    for _ in 0..2 {
        let r = lb
            .evaluate_event(
                "tool.done",
                1,
                &json!({"name": "run_shell_command", "error": "permission denied: /etc/shadow"}),
                sig,
                false,
                Some("worker7"),
            )
            .await;
        sig = r.signals;
    }
    let done = lb
        .evaluate_event("turn.done", 1, &json!({}), sig, false, Some("worker7"))
        .await;
    assert_eq!(done.emit.len(), 1, "expected 1 insights.idea_proposed");
    assert_eq!(
        done.emit[0].payload["committed"],
        json!(true),
        "Lightbulb MUST commit cleanly as agent:worker7 on armed OOP store: {:?}",
        done.emit[0].payload
    );
    let idea_id = done.emit[0].payload["idea_id"].as_str().unwrap().to_string();

    let st_read = store.clone();
    let id_c = idea_id.clone();
    let node = tokio::task::spawn_blocking(move || st_read.node_get(&id_c))
        .await
        .unwrap()
        .unwrap()
        .expect("idea node persisted");
    assert_eq!(node.owner, "agent:worker7");

    // Dismiss the idea, then replay fresh friction producing the same `idea_id`:
    // `Precondition::NodeVersion { expected: 0 }` MUST prevent clobbering `status:dismissed`.
    let st_dis = store.clone();
    let id_d = idea_id.clone();
    let mut dis_body = node.body.clone();
    dis_body["status"] = json!("dismissed");
    tokio::task::spawn_blocking(move || {
        st_dis.node_put(
            &Caller::new("agent:worker7"),
            NodePutReq {
                id: Some(id_d),
                tags: vec![KIND_IDEA.into(), IDEA_STATUS_DISMISSED.into()],
                body: dis_body,
                expected_version: Some(node.version),
            },
        )
    })
    .await
    .unwrap()
    .expect("dismiss idea");

    let mut sig2 = LightbulbSignals::default();
    for _ in 0..2 {
        let r = lb
            .evaluate_event(
                "tool.done",
                2,
                &json!({"name": "run_shell_command", "error": "permission denied: /etc/shadow"}),
                sig2,
                false,
                Some("worker7"),
            )
            .await;
        sig2 = r.signals;
    }
    let done2 = lb
        .evaluate_event("turn.done", 2, &json!({}), sig2, false, Some("worker7"))
        .await;
    assert_eq!(done2.emit[0].payload["committed"], json!(false));

    let st_chk = store.clone();
    let id_chk = idea_id.clone();
    let after = tokio::task::spawn_blocking(move || st_chk.node_get(&id_chk))
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(
        after.tags.iter().any(|t| t == IDEA_STATUS_DISMISSED),
        "dismissed idea must never be overwritten, got tags {:?}",
        after.tags
    );

    drop(store);
    drop(srv);
}

#[tokio::test]
async fn skill_prune_audit_enqueues_deduplicated_spare_quota_task_and_serves_rpcs() {
    use impromptu_store::{RpcStoreOpener, StoreOpener, StoreTarget};
    use impromptu_insights::{
        SkillPruneAudit, SkillPruneAuditInput, SkillPruneAuditReport, SkillPruneAuditState,
        SkillTelemetryInput, SkillTelemetryReport, EVENT_TRACE_SPARE_QUOTA_DISPATCH,
        METHOD_INSIGHTS_SKILL_PRUNE_AUDIT, METHOD_INSIGHTS_SKILL_TELEMETRY,
    };

    let tmp = { ensure_tape_rpc_builtin(); tempfile::tempdir() }.unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(repo.join("skills/unused")).unwrap();
    std::fs::write(
        repo.join("skills/unused/SKILL.md"),
        "---\nname: unused\ndescription: Unused skill.\n---\nBody\n",
    )
    .unwrap();
    let store = RpcStoreOpener::default()
        .open(&StoreTarget::Sqlite(tmp.path().join("audit_store.db")))
        .unwrap();
    let mut policy = SkillPruneAudit::default()
        .with_store(store.clone())
        .with_principal("agent:auditor");
    policy.min_sessions = 0;
    policy.repo_root = fixture_str(&repo);
    policy.enqueue_backlog_task = true;

    let first = policy
        .evaluate_event(
            EVENT_TRACE_SPARE_QUOTA_DISPATCH,
            &json!({"force": true}),
            SkillPruneAuditState::default(),
            false,
            5_000_000,
        )
        .await;
    let tid = first.report.unwrap().enqueued_task_id.expect("enqueued spare-quota task");
    let created = store.node_get(&tid).unwrap().expect("task node stored");
    for tag in ["task", "status:todo", "priority:3", "spare-quota", "backlog", "skill-hygiene"] {
        assert!(created.tags.iter().any(|t| t == tag), "missing tag {tag} in {:?}", created.tags);
    }
    // Second identical audit is CAS-deduplicated (does not overwrite or re-enqueue).
    let second = policy
        .evaluate_event(
            EVENT_TRACE_SPARE_QUOTA_DISPATCH,
            &json!({"force": true}),
            first.state,
            false,
            6_000_000,
        )
        .await;
    assert!(second.report.unwrap().enqueued_task_id.is_none());

    // Live OOP RPC round-trip for `insights/skill_telemetry` and `insights/skill_prune_audit`.
    let bin = find_insights_bin();
    let mut child = tokio::process::Command::new(&bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn impromptu-tape binary");
    let peer = RpcPeer::spawn(
        BufReader::new(child.stdout.take().unwrap()),
        child.stdin.take().unwrap(),
        RpcRegistry::new(),
    );
    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                agent_id: "audit-cli".into(),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let tel: SkillTelemetryReport = peer
        .call_typed(
            METHOD_INSIGHTS_SKILL_TELEMETRY,
            &SkillTelemetryInput { repo_root: fixture_str(&repo), ..Default::default() },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(tel.zero_read_skills, vec!["unused"]);
    let audit: SkillPruneAuditReport = peer
        .call_typed(
            METHOD_INSIGHTS_SKILL_PRUNE_AUDIT,
            &SkillPruneAuditInput {
                telemetry: SkillTelemetryInput { repo_root: fixture_str(&repo), ..Default::default() },
                force: true,
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(audit.candidates.len(), 1);
    assert_eq!(audit.candidates[0].skill_name, "unused");
    let bad_pct: Result<SkillPruneAuditReport, _> = peer
        .call_typed(
            METHOD_INSIGHTS_SKILL_PRUNE_AUDIT,
            &SkillPruneAuditInput { low_read_through_pct: Some(150), ..Default::default() },
            None,
            None,
        )
        .await;
    assert_eq!(bad_pct.unwrap_err().code, RpcErrorCode::InvalidParams.code());
    let _ = peer
        .notify(
            METHOD_PLUGIN_SHUTDOWN,
            serde_json::to_value(ShutdownParams { reason: "skill_audit_test".into() }).unwrap(),
        )
        .await;
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
}

fn fixture_str(p: &std::path::Path) -> Option<String> {
    Some(p.to_string_lossy().into_owned())
}
