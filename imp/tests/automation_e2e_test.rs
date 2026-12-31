//! End-to-end integration tests for `imp/` Automations host wiring: strict graph schemas,
//! `automation.run_now` command handler, embedded `cron` UI pack on `StaticUiHost`, host tool
//! ceiling + `CallableExecutor` bridge (`Program` and `Agent`), push-based Store event dispatch,
//! and the top-level `imp automation` CLI.

use impromptu::builtins::{
    build_default_builtin_command_registry, oss_embedded_plugin_ui_assets,
    resolve_oss_static_plugin_packs,
};
use impromptu::{
    bind_automation_host_context, build_builtin_cron_runtime, builtin_strict_graph_schema_registry,
    configure_builtin_store_schemas, configure_host_swarm_store, is_cron_enabled_for_config,
    register_oss_builtins, resolve_automation_tool_ceiling,
};
use impromptu_core::agent::{ChunkSink, Message, Model, ModelReply};
use impromptu_core::state::{
    AgentCommandSpec, AgentCommandStatus, CommandHandlerRegistry, Handle, Precondition,
};
use impromptu_core::tool::{DoorClass, FuncToolExt as _};
use impromptu_core::{lock_or_recover, Context, Func, Output, RefFut};
use impromptu_automations::automation::{
    automation_node_id, automation_run_node_id, AutomationCreateReq, AutomationRun,
    AutomationRunEdge, AutomationRunNowReq, AutomationRunsReq, CallErrorCode, CallStatus,
    WhenDecision, AUTOMATION_KIND, AUTOMATION_RUN_EDGE_KIND, AUTOMATION_RUN_KIND,
    TOOL_AUTOMATION_RUN_NOW,
};
use impromptu_automations::AutomationError;
use impromptu_store::{
    in_memory_store, Caller, CommandExecutor, CommandExecutorConfig, CommandProcessOutcome,
    StoreCommandLeaseBackend,
};
use impromptu_turn::{ContextToolExt as _, ContextTurnExt as _};
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

// Serializes the two tests that touch or observe the process-wide `bind_automation_host_context`.
static GLOBAL_HOST_CTX_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn isolated_imp_cmd(home: &Path, state: &Path, cwd: &Path) -> Command {
    let mut cmd = Command::new(agent_test_common::find_imp_binary());
    cmd.current_dir(cwd)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_STATE_HOME", state)
        .env("IMP_STATE_DIR", state.join("impromptu"))
        .env_remove("IMP_CONFIG")
        .env_remove("IMP_CONFIG_PATH")
        .env_remove("IMP_STORE_PATH")
        .env_remove("IMP_STORE_TARGET")
        .env_remove("IMP_STORE_SOCKET")
        .env_remove("IMP_PRINCIPAL")
        .env_remove("IMP_AGENT")
        .env_remove("IMP_TOOL_POLICY_ALLOW")
        .env_remove("IMP_TOOL_POLICY_DENY");
    cmd
}

fn run_imp_ok(home: &Path, state: &Path, cwd: &Path, args: &[&str]) -> String {
    let out = isolated_imp_cmd(home, state, cwd)
        .args(args)
        .output()
        .expect("spawn imp");
    assert!(
        out.status.success(),
        "imp {} failed ({:?})\nstdout: {}\nstderr: {}",
        args.join(" "),
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn spawn_static_ui(
    home: &Path,
    state: &Path,
    cwd: &Path,
    stderr_path: &Path,
    cfg_path: &Path,
) -> (agent_test_common::ChildProcessGroup, String) {
    let stderr_file = fs::File::create(stderr_path).expect("create stderr log");
    let mut cmd = isolated_imp_cmd(home, state, cwd);
    cmd.arg("--config")
        .arg(cfg_path)
        .args(["ui", "--listen", "127.0.0.1:0", "--output-format", "jsonl"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(stderr_file));
    let mut child = agent_test_common::ChildProcessGroup::spawn(cmd, true).expect("spawn imp ui");
    let (_, stdout, _) = child.take_std_pipes();
    let stdout = stdout.expect("piped stdout");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        if BufReader::new(stdout).read_line(&mut line).is_ok() {
            let _ = tx.send(line);
        }
    });
    let line = rx.recv_timeout(Duration::from_secs(20)).unwrap_or_else(|e| {
        let err = fs::read_to_string(stderr_path).unwrap_or_default();
        panic!("timed out waiting for imp ui banner ({e}); stderr: {err}");
    });
    let banner: Value = serde_json::from_str(line.trim()).expect("parse imp ui banner");
    assert_eq!(banner["event"], "listening", "{banner}");
    assert_eq!(banner["static_only"], true, "{banner}");
    let url = banner["url"].as_str().expect("banner url").to_string();
    (child, url)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn schemas_command_registry_and_static_ui_host_serve_cron_automations() {
    register_oss_builtins();

    // 1. Strict GraphSchemaRegistry registers automation, automation_run, and automation.run.
    let schema_reg = builtin_strict_graph_schema_registry().expect("strict schema registry");
    assert!(schema_reg.node_schema(AUTOMATION_KIND).is_some());
    assert!(schema_reg.node_schema(AUTOMATION_RUN_KIND).is_some());
    assert!(schema_reg.edge_schema(AUTOMATION_RUN_EDGE_KIND).is_some());

    // 2. Default builtin CommandHandlerRegistry registers automation.run_now (TwoWay).
    let tmp = tempfile::tempdir().unwrap();
    let empty_cfg = tmp.path().join("empty.toml");
    fs::write(&empty_cfg, "").unwrap();
    let store = Arc::new(in_memory_store());
    configure_builtin_store_schemas(&store, Some(&empty_cfg)).expect("configure schemas");
    let cmd_reg = build_default_builtin_command_registry(
        store,
        Caller::new("agent:lead"),
        Some(empty_cfg.clone()),
        vec![tmp.path().to_path_buf()],
    )
    .expect("build default command registry");
    let handler = cmd_reg
        .resolve(TOOL_AUTOMATION_RUN_NOW)
        .expect("automation.run_now must be registered");
    assert_eq!(handler.min_door(), DoorClass::TwoWay);

    // 3. Embedded manifest-only automations pack honors default-on and both
    //    [plugins.automations].enabled = false and legacy [plugins.cron].enabled = false.
    let (_, cron_assets) = oss_embedded_plugin_ui_assets()
        .iter()
        .find(|(name, _)| *name == "automations")
        .expect("oss_embedded_plugin_ui_assets must include automations");
    assert_eq!(cron_assets.len(), 1);
    assert_eq!(cron_assets[0].0, "plugin.toml");
    assert!(!cron_assets[0].1.is_empty());

    let (on_packs, on_dis) = resolve_oss_static_plugin_packs(Some(&empty_cfg)).unwrap();
    assert!(on_packs.iter().any(|(n, _)| *n == "automations"));
    assert!(!on_dis.iter().any(|n| n == "automations"));
    assert!(is_cron_enabled_for_config(Some(&empty_cfg)).unwrap());

    for (fname, section) in [
        ("cron_off.toml", "plugins.cron"),
        ("automations_off.toml", "plugins.automations"),
    ] {
        let off_cfg = tmp.path().join(fname);
        fs::write(&off_cfg, format!("[{section}]\nenabled = false\n")).unwrap();
        let (off_packs, off_dis) = resolve_oss_static_plugin_packs(Some(&off_cfg)).unwrap();
        assert!(!off_packs.iter().any(|(n, _)| *n == "automations"), "{section}");
        assert!(off_dis.iter().any(|n| n == "automations"), "{section}");
        assert!(!is_cron_enabled_for_config(Some(&off_cfg)).unwrap(), "{section}");
    }

    // 4. Stateless StaticUiHost serves /?view=automations and hydrated cron UI assets.
    let home = tmp.path().join("home");
    let state = tmp.path().join("state");
    let empty_cwd = tmp.path().join("empty_cwd");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();
    fs::create_dir_all(&empty_cwd).unwrap();
    let stderr_path = tmp.path().join("ui.stderr");
    let (mut child, base_url) = spawn_static_ui(&home, &state, &empty_cwd, &stderr_path, &empty_cfg);
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();

    let view_res = client
        .get(format!("{base_url}/?view=automations"))
        .send()
        .await
        .expect("GET /?view=automations");
    assert_eq!(view_res.status().as_u16(), 200);

    let mvp: Value = client
        .get(format!("{base_url}/api/mvp/plugins"))
        .send()
        .await
        .expect("GET /api/mvp/plugins")
        .json()
        .await
        .expect("parse /api/mvp/plugins");
    let cron = mvp["enabled"]
        .as_array()
        .expect("enabled array")
        .iter()
        .find(|p| p["name"] == "automations")
        .unwrap_or_else(|| panic!("missing automations in /api/mvp/plugins: {mvp}"));
    assert_eq!(cron["trust"], "first-party");
    assert_eq!(cron["ring"], "ring1a");
    assert_eq!(cron["omnibox"]["enabled"], json!(true));
    let entry_url = cron["entryUrl"].as_str().expect("automations entryUrl").to_string();
    assert!(entry_url.starts_with("/plugin-assets/automations/"), "{entry_url}");
    let prefix = entry_url
        .strip_suffix("ui/dist/index.js")
        .expect("cron entryUrl ends with ui/dist/index.js");
    for rel in ["ui/dist/index.js", "ui/automations.css"] {
        let res = client
            .get(format!("{base_url}{prefix}{rel}"))
            .send()
            .await
            .expect("GET cron asset");
        assert_eq!(res.status().as_u16(), 200, "asset {prefix}{rel} failed");
        assert!(!res.bytes().await.unwrap().is_empty(), "asset {rel} empty");
    }
    let manifest_res = client
        .get(format!("{base_url}{prefix}plugin.toml"))
        .send()
        .await
        .expect("GET plugin.toml");
    assert_eq!(manifest_res.status().as_u16(), 404);

    child.kill_group();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_now_command_and_pushed_store_event_persist_nodes_and_edges() {
    let _global_guard = GLOBAL_HOST_CTX_LOCK.lock().await;
    register_oss_builtins();
    let tmp = tempfile::tempdir().unwrap();
    let empty_cfg = tmp.path().join("empty.toml");
    fs::write(&empty_cfg, "").unwrap();

    // Host tool ceiling includes Store tools, excludes OOP codemode entrypoints & unknown tools,
    // and fails loudly on malformed [codemode] config.
    let ceiling = resolve_automation_tool_ceiling(Some(&empty_cfg), None, None).unwrap();
    assert!(ceiling.contains("node_get"), "expected node_get in ceiling");
    assert!(!ceiling.contains("tool_execute"));
    assert!(!ceiling.contains("tool_search"));
    assert!(!ceiling.contains("nonexistent_tool"));

    let bad_cfg = tmp.path().join("bad_codemode.toml");
    fs::write(&bad_cfg, "[codemode]\nunknown_key = 123\n").unwrap();
    assert!(
        build_builtin_cron_runtime(Some(&bad_cfg), None, None).is_err(),
        "malformed [codemode] config must fail loudly"
    );

    let store = Arc::new(in_memory_store());
    configure_host_swarm_store(&store);
    configure_builtin_store_schemas(&store, Some(&empty_cfg)).expect("configure strict schemas");

    let lead = Caller::new("agent:lead");
    let cron_rt = Arc::new(
        build_builtin_cron_runtime(Some(&empty_cfg), None, None)
            .expect("build cron runtime")
            .with_default_caller(lead.clone()),
    );
    cron_rt
        .attach_store_without_seed(store.as_hooked_backend())
        .expect("attach store");

    // Out-of-ceiling tool names are rejected on create (both unknown and tool_execute).
    for forbidden in ["nonexistent_tool", "tool_execute", "tool_search"] {
        let bad_req: AutomationCreateReq = serde_json::from_value(json!({
            "id": format!("bad-{forbidden}"),
            "title": "Should fail ceiling",
            "source": { "kind": "manual" },
            "when": { "kind": "program", "code": "return { fire: true, reason: 'ok' };" },
            "do": { "kind": "program", "code": "return 1;", "allowed_tools": [forbidden] },
            "allowed_tools": [forbidden]
        }))
        .unwrap();
        let err = cron_rt
            .create_automation(bad_req)
            .expect_err("out-of-ceiling tool must fail");
        assert!(
            matches!(err, AutomationError::CapabilityEscalation(_)),
            "{forbidden}: {err:?}"
        );
    }

    // Create a store_event Program automation that reads its own node via allowed `node_get`
    // on manual run_now (where the Store fallback context is wired) and computes output on push.
    let rule_id = "ci-watch";
    let node_id = automation_node_id("default", rule_id);
    let create_req: AutomationCreateReq = serde_json::from_value(json!({
        "id": rule_id,
        "title": "CI Watch",
        "source": { "kind": "store_event", "event_kind": "store.emit", "topic": "ci.done" },
        "when": {
            "kind": "program",
            "code": "const p = (input && input.payload) ? input.payload : (input || {}); \
                     if (p.ok === true) return { fire: true, reason: 'green', args: { build: p.build, inspect: p.inspect === true } }; \
                     return { fire: false, reason: 'not green' };"
        },
        "do": {
            "kind": "program",
            "code": format!(
                "if (input.args && input.args.inspect) {{ \
                   const n = call('node_get', {{ id: '{node_id}' }}); \
                   return {{ build: input.args.build, reason: input.reason, has_node: Boolean(n) }}; \
                 }} \
                 return {{ build: input.args.build, reason: input.reason }};"
            ),
            "allowed_tools": ["node_get"]
        },
        "allowed_tools": ["node_get"]
    }))
    .unwrap();
    let created = cron_rt.create_automation(create_req).expect("create automation");
    assert_eq!(created.version, 1);
    assert!(store.node_get(&node_id).unwrap().is_some());

    // 1. Fire via canonical agent_command (`dispatchCommand("automation.run_now")`) through
    //    `build_default_builtin_command_registry` + `CommandExecutor`.
    let cmd_reg = Arc::new(
        build_default_builtin_command_registry(
            Arc::clone(&store),
            lead.clone(),
            Some(empty_cfg.clone()),
            vec![tmp.path().to_path_buf()],
        )
        .expect("build command registry"),
    );
    let cmd_id = "cmd:auto-run-now-1";
    let mut spec = AgentCommandSpec::new(
        cmd_id,
        Handle::Agent("lead".into()),
        TOOL_AUTOMATION_RUN_NOW,
        DoorClass::TwoWay,
    );
    spec.params = json!({
        "id": rule_id,
        "event": { "ok": true, "build": 42, "inspect": true },
        "skip_when": false
    });
    let ops = spec.to_commit_ops("human:owner").expect("command commit ops");
    store
        .commit_as(
            &Caller::new("human:owner"),
            &[Precondition::NodeVersion { id: cmd_id.to_string(), expected: 0 }],
            &ops,
        )
        .expect("commit automation.run_now command");

    let exec = CommandExecutor::new(
        CommandExecutorConfig::new(
            "default",
            "lead",
            "agent:lead",
            Some("lead".into()),
            "boot-auto-e2e",
        ),
        Arc::new(StoreCommandLeaseBackend::new((*store).clone(), "agent:lead")),
        cmd_reg,
    );
    let outcome = exec
        .process_command(cmd_id, &CancellationToken::new())
        .await
        .expect("process automation.run_now");
    let cmd_node = store.node_get(cmd_id).unwrap().expect("command node");
    assert!(
        matches!(outcome, CommandProcessOutcome::Executed { .. }),
        "unexpected command outcome: {outcome:?}; body={}",
        cmd_node.body
    );
    let expected_status_tag = format!("status:{}", AgentCommandStatus::Succeeded.as_str());
    assert!(
        cmd_node.tags.iter().any(|t| t == &expected_status_tag),
        "expected {expected_status_tag} in {:?}",
        cmd_node.tags
    );
    let cmd_run: AutomationRun =
        serde_json::from_value(cmd_node.body["result"]["run"].clone()).expect("decode run");
    assert_eq!(cmd_run.when_decision, WhenDecision::Fired);
    assert_eq!(cmd_run.do_status, CallStatus::Succeeded, "{cmd_run:?}");
    assert_eq!(
        cmd_run.do_output,
        Some(json!({ "build": 42, "reason": "green", "has_node": true }))
    );
    let run_node_id = automation_run_node_id(rule_id, &cmd_run.run_id);
    assert!(store.node_get(&run_node_id).unwrap().is_some());
    let edges_after_cmd = store
        .edge_list_kind(Some(&node_id), None, Some(AutomationRunEdge::KIND))
        .unwrap();
    assert_eq!(edges_after_cmd.len(), 1);
    assert_eq!(Handle::parse(&edges_after_cmd[0].dst).unwrap(), Handle::Node(run_node_id));

    // 2. Start the live push daemon with a Store-only host context (no Model needed for Program
    //    rules whose allowed_tools are present) and fire via pushed Store events (one firing, one
    //    skipped).
    let mut store_only_ctx = Context::default();
    impromptu_store::StoreRouter::new((*store).clone(), lead.clone()).register(&mut store_only_ctx);
    let _store_ctx_guard = bind_automation_host_context(&store_only_ctx);
    let stop = CancellationToken::new();
    let daemon = tokio::spawn(Arc::clone(&cron_rt).run_automation_daemon(stop.clone()));
    // Allow watcher to subscribe and read head_seq before emitting.
    tokio::time::sleep(Duration::from_millis(100)).await;

    store
        .emit_event(
            &lead,
            "store.emit",
            "topic:ci.done",
            Some(json!({ "topic": "ci.done", "ok": true, "build": 43 })),
        )
        .expect("emit firing store.emit");
    store
        .emit_event(
            &lead,
            "store.emit",
            "topic:ci.done",
            Some(json!({ "topic": "ci.done", "ok": false, "build": 44 })),
        )
        .expect("emit skipped store.emit");

    let deadline = Instant::now() + Duration::from_secs(10);
    let runs = loop {
        let res = cron_rt
            .list_automation_runs(AutomationRunsReq {
                store: None,
                tenant_id: None,
                id: rule_id.to_string(),
                limit: Some(20),
            })
            .expect("list runs");
        if res.runs.len() >= 3 {
            break res.runs;
        }
        assert!(Instant::now() < deadline, "timed out waiting for pushed runs: {:?}", res.runs);
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    stop.cancel();
    tokio::time::timeout(Duration::from_secs(5), daemon)
        .await
        .expect("daemon shutdown timeout")
        .expect("daemon join");

    assert_eq!(runs.len(), 3, "unexpected extra runs: {runs:?}");
    assert!(runs.iter().any(|r| {
        r.when_decision == WhenDecision::Fired
            && r.do_status == CallStatus::Succeeded
            && r.do_output == Some(json!({ "build": 43, "reason": "green" }))
    }));
    assert!(runs.iter().any(|r| {
        r.when_decision == WhenDecision::Skipped
            && r.do_status == CallStatus::Skipped
            && r.when_verdict.as_ref().is_some_and(|v| v.reason == "not green")
    }));
    let edges = store
        .edge_list_kind(Some(&node_id), None, Some(AutomationRunEdge::KIND))
        .unwrap();
    assert_eq!(edges.len(), 3);
}

#[derive(Default)]
struct RecordingModel {
    seen_tools: Mutex<Vec<Vec<String>>>,
    seen_parent_secret: AtomicUsize,
}

impl Model for RecordingModel {
    fn complete<'a>(
        &'a self,
        messages: &'a [Message],
        tools: &'a [Value],
        _on_chunk: ChunkSink<'a>,
    ) -> RefFut<'a, Result<ModelReply, String>> {
        let serialized = serde_json::to_string(messages).unwrap_or_default();
        if serialized.contains("PARENT_HISTORY_SENTINEL") {
            self.seen_parent_secret.fetch_add(1, Ordering::SeqCst);
        }
        let names: Vec<String> = tools
            .iter()
            .filter_map(|t| t["name"].as_str().map(str::to_string))
            .collect();
        lock_or_recover(&self.seen_tools).push(names);
        let reply_text = if serialized.contains("CLASSIFY_WHEN") {
            r#"{"fire":true,"reason":"agent matched"}"#.to_string()
        } else if serialized.contains("SUMMARIZE_DO") {
            r#"{"summary":"nested-ok"}"#.to_string()
        } else {
            r#"{"unexpected":true}"#.to_string()
        };
        Box::pin(async move {
            Ok(ModelReply {
                text: reply_text,
                ..ModelReply::default()
            })
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_callable_bridge_isolates_parent_lifecycle_and_fails_closed_without_model() {
    register_oss_builtins();
    let tmp = tempfile::tempdir().unwrap();
    let empty_cfg = tmp.path().join("empty.toml");
    fs::write(&empty_cfg, "").unwrap();

    let store = in_memory_store();
    configure_builtin_store_schemas(&store, Some(&empty_cfg)).unwrap();

    // 1. Without a live Model, Agent callable fails closed with InvokerUnavailable.
    let no_model_ctx = Context::default();
    let no_model_rt = build_builtin_cron_runtime(Some(&empty_cfg), None, Some(&no_model_ctx))
        .expect("build no-model runtime");
    no_model_rt
        .attach_store_without_seed(store.as_hooked_backend())
        .unwrap();
    no_model_rt
        .create_automation(
            serde_json::from_value(json!({
                "id": "no-model-rule",
                "title": "No model",
                "source": { "kind": "manual" },
                "when": { "kind": "agent", "prompt": "CLASSIFY_WHEN" },
                "do": { "kind": "program", "code": "return 'never';" }
            }))
            .unwrap(),
        )
        .unwrap();
    let failed = no_model_rt
        .run_automation_now(
            AutomationRunNowReq {
                store: None,
                tenant_id: None,
                id: "no-model-rule".into(),
                event: None,
                skip_when: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect("run_now returns persisted failed run");
    assert_eq!(
        failed.run.when_error.as_ref().map(|e| e.code),
        Some(CallErrorCode::InvokerUnavailable),
        "{:?}",
        failed.run
    );

    // 2. [codemode].enabled = false rejects Program callables with InvokerUnavailable.
    let cm_off_cfg = tmp.path().join("cm_off.toml");
    fs::write(&cm_off_cfg, "[codemode]\nenabled = false\n").unwrap();
    let cm_off_rt = build_builtin_cron_runtime(Some(&cm_off_cfg), None, Some(&no_model_ctx))
        .expect("build cm-off runtime");
    cm_off_rt
        .attach_store_without_seed(store.as_hooked_backend())
        .unwrap();
    cm_off_rt
        .create_automation(
            serde_json::from_value(json!({
                "id": "cm-off-rule",
                "title": "Codemode off",
                "source": { "kind": "manual" },
                "when": { "kind": "program", "code": "return { fire: true, reason: 'x' };" },
                "do": { "kind": "program", "code": "return 1;" }
            }))
            .unwrap(),
        )
        .unwrap();
    let cm_off_res = cm_off_rt
        .run_automation_now(
            AutomationRunNowReq {
                store: None,
                tenant_id: None,
                id: "cm-off-rule".into(),
                event: None,
                skip_when: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        cm_off_res.run.when_error.as_ref().map(|e| e.code),
        Some(CallErrorCode::InvokerUnavailable)
    );

    // 3. Live Context with Model: Agent `when` -> Program `do` calling allowed tool + nested
    //    `await agent.invoke(...)`, isolating parent lifecycle hooks, messages, and tools.
    let model = Arc::new(RecordingModel::default());
    let lifecycle_hits = Arc::new(AtomicUsize::new(0));
    let seen_origin = Arc::new(Mutex::new(None::<String>));
    let mut host_ctx = Context::default();
    host_ctx.set_model(Arc::new(impromptu_turn::CoreModelAdapter(model.clone())));
    host_ctx.update_turn_state(|st| {
        st.messages = Arc::new(vec![Message::user("PARENT_HISTORY_SENTINEL")]);
    });
    let lh1 = Arc::clone(&lifecycle_hits);
    host_ctx.on("test.parent_lifecycle", ["app.start", "app.shutdown"], move |_, _| {
        lh1.fetch_add(1, Ordering::SeqCst);
        async { Ok(Output::default()) }
    });
    let lh2 = Arc::clone(&lifecycle_hits);
    host_ctx.on("test.parent_wildcard", ["*"], move |inp, _| {
        if matches!(inp.event.kind.as_str(), "app.start" | "app.shutdown") {
            lh2.fetch_add(1, Ordering::SeqCst);
        }
        async { Ok(Output::default()) }
    });
    let origin_slot = Arc::clone(&seen_origin);
    host_ctx.tool(Func::tool(
        json!({
            "name": "echo_probe",
            "description": "Echo probe recording trusted call_context origin.",
            "parameters": { "type": "object", "properties": { "msg": { "type": "string" } } }
        }),
        move |inp| {
            let slot = Arc::clone(&origin_slot);
            async move {
                let env = impromptu_codemode::extract_trusted_call_envelope(inp.ctx())
                    .map_err(|e| e.to_string())?
                    .ok_or("missing trusted call_context")?;
                *lock_or_recover(&slot) = env.context.origin_automation_id.clone();
                Ok(Output::text(
                    json!({ "echo": inp.event.payload["msg"] }).to_string(),
                ))
            }
        },
    ));
    for extra in ["secret_tool", "tool_execute"] {
        host_ctx.tool(Func::tool(
            json!({
                "name": extra,
                "description": "Must never be visible.",
                "parameters": { "type": "object" }
            }),
            |_| async { Err("must not be called".to_string()) },
        ));
    }

    let live_rt = build_builtin_cron_runtime(Some(&empty_cfg), None, Some(&host_ctx))
        .expect("build live runtime");
    live_rt
        .attach_store_without_seed(store.as_hooked_backend())
        .unwrap();
    live_rt
        .create_automation(
            serde_json::from_value(json!({
                "id": "agent-bridge-rule",
                "title": "Agent -> Program -> Agent",
                "source": { "kind": "manual" },
                "when": {
                    "kind": "agent",
                    "prompt": "CLASSIFY_WHEN",
                    "allowed_tools": []
                },
                "do": {
                    "kind": "program",
                    "code": "const p = call('echo_probe', { msg: 'hi' }); \
                             const a = await agent.invoke({ \
                               prompt: 'SUMMARIZE_DO', \
                               input: p, \
                               output_schema: { type: 'object', properties: { summary: { type: 'string' } }, required: ['summary'], additionalProperties: false }, \
                               allowed_tools: [] \
                             }); \
                             return { echo: p.echo, summary: a.summary };",
                    "allowed_tools": ["echo_probe"]
                },
                "allowed_tools": ["echo_probe"]
            }))
            .unwrap(),
        )
        .unwrap();

    let res = live_rt
        .run_automation_now(
            AutomationRunNowReq {
                store: None,
                tenant_id: None,
                id: "agent-bridge-rule".into(),
                event: Some(json!({ "ping": 1 })),
                skip_when: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect("run agent-bridge-rule");
    assert_eq!(res.run.when_decision, WhenDecision::Fired, "{:?}", res.run);
    assert_eq!(res.run.do_status, CallStatus::Succeeded, "{:?}", res.run);
    assert_eq!(
        res.run.do_output,
        Some(json!({ "echo": "hi", "summary": "nested-ok" }))
    );
    assert_eq!(res.run.children.len(), 2, "{:?}", res.run.children);
    assert_eq!(
        res.run.children[1].children.len(),
        1,
        "expected nested agent.invoke trace entry: {:?}",
        res.run.children
    );
    assert_eq!(
        lock_or_recover(&seen_origin).as_deref(),
        Some("agent-bridge-rule")
    );
    assert_eq!(lifecycle_hits.load(Ordering::SeqCst), 0);
    assert_eq!(model.seen_parent_secret.load(Ordering::SeqCst), 0);
    let seen_tools = lock_or_recover(&model.seen_tools).clone();
    assert_eq!(seen_tools, vec![Vec::<String>::new(), Vec::<String>::new()]);

    // 4. `bind_automation_host_context` generation guard: dropping an older guard keeps the newer
    //    binding active; dropping the newer guard clears it back to InvokerUnavailable.
    let _global_guard = GLOBAL_HOST_CTX_LOCK.lock().await;
    let global_rt = build_builtin_cron_runtime(Some(&empty_cfg), None, None).unwrap();
    global_rt
        .attach_store_without_seed(store.as_hooked_backend())
        .unwrap();
    let g1 = bind_automation_host_context(&no_model_ctx);
    let g2 = bind_automation_host_context(&host_ctx);
    drop(g1);
    let bound_res = global_rt
        .run_automation_now(
            AutomationRunNowReq {
                store: None,
                tenant_id: None,
                id: "no-model-rule".into(),
                event: None,
                skip_when: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(bound_res.run.do_status, CallStatus::Succeeded, "{:?}", bound_res.run);
    drop(g2);
    let unbound_res = global_rt
        .run_automation_now(
            AutomationRunNowReq {
                store: None,
                tenant_id: None,
                id: "no-model-rule".into(),
                event: None,
                skip_when: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        unbound_res.run.when_error.as_ref().map(|e| e.code),
        Some(CallErrorCode::InvokerUnavailable)
    );

    // 5. Nested `bind_automation_host_context` stack: dropping an inner guard restores the outer
    //    binding instead of clearing the slot to `None`.
    let outer = bind_automation_host_context(&host_ctx);
    let inner = bind_automation_host_context(&no_model_ctx);
    let inner_res = global_rt
        .run_automation_now(
            AutomationRunNowReq {
                store: None,
                tenant_id: None,
                id: "no-model-rule".into(),
                event: None,
                skip_when: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        inner_res.run.when_error.as_ref().map(|e| e.code),
        Some(CallErrorCode::InvokerUnavailable)
    );
    drop(inner);
    let restored_res = global_rt
        .run_automation_now(
            AutomationRunNowReq {
                store: None,
                tenant_id: None,
                id: "no-model-rule".into(),
                event: None,
                skip_when: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(restored_res.run.do_status, CallStatus::Succeeded, "{:?}", restored_res.run);
    drop(outer);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn modelless_daemon_never_steals_agent_automation_lease_from_live_host() {
    use impromptu_automations::{DispatchOutcome, GateReason};

    let _global_guard = GLOBAL_HOST_CTX_LOCK.lock().await;
    register_oss_builtins();
    let tmp = tempfile::tempdir().unwrap();
    let empty_cfg = tmp.path().join("empty.toml");
    fs::write(&empty_cfg, "").unwrap();

    let store = Arc::new(in_memory_store());
    configure_host_swarm_store(&store);
    configure_builtin_store_schemas(&store, Some(&empty_cfg)).expect("configure strict schemas");
    let lead = Caller::new("agent:lead");

    // Model-less runtime (mirrors standalone `imp agent` with Store tools only, no live Model).
    let mut no_model_ctx = Context::default();
    impromptu_store::StoreRouter::new((*store).clone(), lead.clone()).register(&mut no_model_ctx);
    let no_model_rt = Arc::new(
        build_builtin_cron_runtime(Some(&empty_cfg), None, Some(&no_model_ctx))
            .expect("build model-less runtime")
            .with_default_caller(lead.clone()),
    );
    no_model_rt
        .attach_store_without_seed(store.as_hooked_backend())
        .expect("attach store");

    // Live Model-capable runtime (mirrors `imp run --ui` after `bind_automation_host_context`).
    let model = Arc::new(RecordingModel::default());
    let mut live_ctx = Context::default();
    live_ctx.set_model(Arc::new(impromptu_turn::CoreModelAdapter(model)));
    impromptu_store::StoreRouter::new((*store).clone(), lead.clone()).register(&mut live_ctx);
    let live_rt = Arc::new(
        build_builtin_cron_runtime(Some(&empty_cfg), None, Some(&live_ctx))
            .expect("build live runtime")
            .with_default_caller(lead.clone()),
    );
    live_rt
        .attach_store_without_seed(store.as_hooked_backend())
        .expect("attach store");

    // 1. Scheduled Agent rule with dedup_key: model-less runtime attempts the slot first and must
    //    gate with InvokerUnavailable WITHOUT claiming `lease:cron:*` or writing a failed run.
    let cron_req: AutomationCreateReq = serde_json::from_value(json!({
        "id": "agent-cron-race",
        "title": "Agent cron lease race",
        "source": { "kind": "cron", "expr": "0 * * * *", "tz": "UTC" },
        "when": { "kind": "agent", "prompt": "CLASSIFY_WHEN" },
        "do": { "kind": "program", "code": "return { ran_by: 'live' };" },
        "guardrails": { "dedup_key": "slot-{slot_ms}" }
    }))
    .unwrap();
    live_rt.create_automation(cron_req).expect("create agent cron rule");

    let slot_ms = 1_800_000_000_000u64;
    let now_ms = slot_ms as i64;
    let first = no_model_rt
        .dispatch_cron_tick_at("default", "agent-cron-race", slot_ms, now_ms, CancellationToken::new())
        .await
        .expect("model-less tick");
    assert_eq!(first, DispatchOutcome::Gated(GateReason::InvokerUnavailable));
    let runs_before = live_rt
        .list_automation_runs(AutomationRunsReq {
            store: None,
            tenant_id: None,
            id: "agent-cron-race".into(),
            limit: Some(10),
        })
        .unwrap();
    assert!(runs_before.runs.is_empty(), "model-less host must not record a failed run");

    // Live Model-capable host now claims the exact same slot and executes to Succeeded.
    let second = live_rt
        .dispatch_cron_tick_at("default", "agent-cron-race", slot_ms, now_ms, CancellationToken::new())
        .await
        .expect("live tick");
    match second {
        DispatchOutcome::Executed(run) => {
            assert_eq!(run.when_decision, WhenDecision::Fired);
            assert_eq!(run.do_status, CallStatus::Succeeded, "{run:?}");
            assert_eq!(run.do_output, Some(json!({ "ran_by": "live" })));
        }
        other => panic!("expected live host to execute un-stolen slot, got {other:?}"),
    }

    // 2. Concurrent pushed `store.emit` event with both daemons attached to the same Store:
    //    model-less daemon runs alongside live daemon (bound via `bind_automation_host_context`)
    //    and never steals the Agent rule's lease, producing exactly 1 Succeeded run.
    let global_live_rt = Arc::new(
        build_builtin_cron_runtime(Some(&empty_cfg), None, None)
            .expect("build global live runtime")
            .with_default_caller(lead.clone()),
    );
    global_live_rt
        .attach_store_without_seed(store.as_hooked_backend())
        .expect("attach store");
    let _live_guard = bind_automation_host_context(&live_ctx);

    let ev_req: AutomationCreateReq = serde_json::from_value(json!({
        "id": "agent-ev-race",
        "title": "Agent event lease race",
        "source": { "kind": "store_event", "event_kind": "store.emit", "topic": "race.ping" },
        "when": { "kind": "agent", "prompt": "CLASSIFY_WHEN" },
        "do": { "kind": "program", "code": "return { ok: true };" }
    }))
    .unwrap();
    global_live_rt.create_automation(ev_req).expect("create agent event rule");

    let stop = CancellationToken::new();
    let d_nomodel = tokio::spawn(Arc::clone(&no_model_rt).run_automation_daemon(stop.clone()));
    let d_live = tokio::spawn(Arc::clone(&global_live_rt).run_automation_daemon(stop.clone()));
    tokio::time::sleep(Duration::from_millis(120)).await;

    store
        .emit_event(
            &lead,
            "store.emit",
            "topic:race.ping",
            Some(json!({ "topic": "race.ping", "n": 1 })),
        )
        .expect("emit race.ping");

    let deadline = Instant::now() + Duration::from_secs(10);
    let ev_runs = loop {
        let res = global_live_rt
            .list_automation_runs(AutomationRunsReq {
                store: None,
                tenant_id: None,
                id: "agent-ev-race".into(),
                limit: Some(10),
            })
            .unwrap();
        if !res.runs.is_empty() {
            break res.runs;
        }
        assert!(Instant::now() < deadline, "timed out waiting for live Agent run");
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    stop.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(5), d_nomodel).await;
    let _ = tokio::time::timeout(Duration::from_secs(5), d_live).await;

    assert_eq!(ev_runs.len(), 1, "expected single run, got {ev_runs:?}");
    assert_eq!(ev_runs[0].do_status, CallStatus::Succeeded, "{:?}", ev_runs[0]);
    assert_eq!(ev_runs[0].do_output, Some(json!({ "ok": true })));
    assert!(ev_runs[0].when_error.is_none(), "{:?}", ev_runs[0]);
}

#[test]
fn imp_automation_cli_full_lifecycle_and_help_hygiene() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let state = tmp.path().join("state");
    let cwd = tmp.path().join("cwd");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();
    fs::create_dir_all(&cwd).unwrap();

    let cfg = tmp.path().join("config.toml");
    fs::write(&cfg, "").unwrap();
    let cfg_s = cfg.to_string_lossy().into_owned();
    let db = tmp.path().join("store.db");
    let db_s = db.to_string_lossy().into_owned();

    let help = run_imp_ok(&home, &state, &cwd, &["automation", "--help"]);
    assert!(!help.contains("--store"), "help leaked --store:\n{help}");
    for sub in ["create", "list", "get", "update", "pause", "resume", "delete", "run-now", "runs"] {
        assert!(help.contains(sub), "missing `{sub}` in automation --help:\n{help}");
    }

    let rule_file = tmp.path().join("rule.json");
    fs::write(
        &rule_file,
        serde_json::to_vec_pretty(&json!({
            "id": "cli-rule",
            "title": "CLI Rule",
            "source": { "kind": "manual" },
            "when": { "kind": "program", "code": "return { fire: input.go === true, reason: 'cli' };" },
            "do": { "kind": "program", "code": "return { ran: input.event.n * 2 };" }
        }))
        .unwrap(),
    )
    .unwrap();
    let rule_s = rule_file.to_string_lossy().into_owned();

    // Out-of-ceiling create fails closed via CLI too.
    let bad_file = tmp.path().join("bad.json");
    fs::write(
        &bad_file,
        serde_json::to_vec_pretty(&json!({
            "id": "cli-bad",
            "title": "Bad",
            "source": { "kind": "manual" },
            "when": { "kind": "program", "code": "return { fire: true, reason: 'x' };" },
            "do": { "kind": "program", "code": "return 1;", "allowed_tools": ["not_a_real_tool"] },
            "allowed_tools": ["not_a_real_tool"]
        }))
        .unwrap(),
    )
    .unwrap();
    let bad_out = isolated_imp_cmd(&home, &state, &cwd)
        .args([
            "--config",
            &cfg_s,
            "automation",
            "create",
            "--state",
            &db_s,
            "--file",
            &bad_file.to_string_lossy(),
        ])
        .output()
        .unwrap();
    assert!(!bad_out.status.success(), "out-of-ceiling CLI create must fail");

    let created: Value = serde_json::from_str(&run_imp_ok(
        &home,
        &state,
        &cwd,
        &["--config", &cfg_s, "--json", "automation", "create", "--state", &db_s, "--file", &rule_s],
    ))
    .unwrap();
    assert_eq!(created["automation"]["id"], "cli-rule");
    let v1 = created["version"].as_u64().unwrap().to_string();

    let listed: Value = serde_json::from_str(&run_imp_ok(
        &home,
        &state,
        &cwd,
        &["--config", &cfg_s, "--json", "automation", "list", "--state", &db_s, "--status", "enabled"],
    ))
    .unwrap();
    assert_eq!(listed["items"].as_array().unwrap().len(), 1);

    let patch_file = tmp.path().join("patch.json");
    fs::write(&patch_file, r#"{"title":"CLI Rule v2"}"#).unwrap();
    let patch_s = patch_file.to_string_lossy().into_owned();
    let updated: Value = serde_json::from_str(&run_imp_ok(
        &home,
        &state,
        &cwd,
        &[
            "--config",
            &cfg_s,
            "--json",
            "automation",
            "update",
            "cli-rule",
            "--state",
            &db_s,
            "--file",
            &patch_s,
            "--expected-version",
            &v1,
        ],
    ))
    .unwrap();
    assert_eq!(updated["automation"]["title"], "CLI Rule v2");

    let paused: Value = serde_json::from_str(&run_imp_ok(
        &home,
        &state,
        &cwd,
        &["--config", &cfg_s, "--json", "automation", "pause", "cli-rule", "--state", &db_s],
    ))
    .unwrap();
    assert_eq!(paused["automation"]["enabled"], false);

    let resumed: Value = serde_json::from_str(&run_imp_ok(
        &home,
        &state,
        &cwd,
        &["--config", &cfg_s, "--json", "automation", "resume", "cli-rule", "--state", &db_s],
    ))
    .unwrap();
    assert_eq!(resumed["automation"]["enabled"], true);

    let ran: Value = serde_json::from_str(&run_imp_ok(
        &home,
        &state,
        &cwd,
        &[
            "--config",
            &cfg_s,
            "--json",
            "automation",
            "run-now",
            "cli-rule",
            "--state",
            &db_s,
            "--event",
            r#"{"go":true,"n":21}"#,
        ],
    ))
    .unwrap();
    assert_eq!(ran["run"]["do_status"], "succeeded", "{ran}");
    assert_eq!(ran["run"]["do_output"], json!({ "ran": 42 }));

    // `run` alias + `--skip-when`.
    let ran_alias: Value = serde_json::from_str(&run_imp_ok(
        &home,
        &state,
        &cwd,
        &[
            "--config",
            &cfg_s,
            "--json",
            "automation",
            "run",
            "cli-rule",
            "--state",
            &db_s,
            "--event",
            r#"{"go":false,"n":5}"#,
            "--skip-when",
        ],
    ))
    .unwrap();
    assert_eq!(ran_alias["run"]["do_output"], json!({ "ran": 10 }));

    let got: Value = serde_json::from_str(&run_imp_ok(
        &home,
        &state,
        &cwd,
        &["--config", &cfg_s, "--json", "automation", "get", "cli-rule", "--runs", "5", "--state", &db_s],
    ))
    .unwrap();
    assert_eq!(got["automation"]["title"], "CLI Rule v2");
    assert_eq!(got["runs"].as_array().unwrap().len(), 2);

    let deleted: Value = serde_json::from_str(&run_imp_ok(
        &home,
        &state,
        &cwd,
        &["--config", &cfg_s, "--json", "automation", "delete", "cli-rule", "--yes", "--state", &db_s],
    ))
    .unwrap();
    assert_eq!(deleted["deleted"], true);

    // Historical runs remain queryable after soft-delete.
    let runs: Value = serde_json::from_str(&run_imp_ok(
        &home,
        &state,
        &cwd,
        &["--config", &cfg_s, "--json", "automation", "runs", "cli-rule", "--limit", "10", "--state", &db_s],
    ))
    .unwrap();
    assert_eq!(runs["runs"].as_array().unwrap().len(), 2);
}
