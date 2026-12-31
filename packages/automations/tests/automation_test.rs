//! End-to-end behavioral tests for Store-backed `Automation` / `AutomationRun` CRUD,
//! push-based daemon dispatch, deterministic guardrails, sibling `RunBudgetLedger`,
//! `automation.*` tools, `CommandHandler`, OOP `PeerCallableDispatcher`, and standalone CLI.

use impromptu_core::plugin::{
    HelloParams, HelloReply, HostContext, ShutdownParams, ToolCallParams, ToolCallResult,
    METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN, METHOD_TOOLS_CALL,
};
use impromptu_core::protocol::ScopeBudget;
use impromptu_core::rpc::{RpcPeer, RpcRegistry};
use impromptu_core::state::{
    Caller, CommandContext, CommandHandlerRegistry, CommitOp, DefaultCommandHandlerRegistry,
    GraphSchemaRegistry, Handle, StoreAccessKind, StoreBackend, StoreBackendExt, MAX_TAG_LEN,
    OMITTED_ACTOR, STORE_BIN_ENV,
};
use impromptu_core::tool::DoorClass;
use impromptu_core::{Context, Event, Func, Input, RefFut};
use impromptu_automations::automation::{
    attach_trusted_call_context, automation_node_id, automation_run_node_id,
    automation_run_owner_tag, automation_tool_funcs, next_cron_wake_ms, parse_automation_node_id,
    register_automation_command_handlers, register_automation_graph_schemas,
    run_automation_cli_with_runtime, store_list_automation_runs, when_verdict_schema,
    AgentInvokeSpec, AutomationCreateReq, AutomationDeleteRes, AutomationGetReq, AutomationGetRes,
    AutomationListRes, AutomationResumeReq, AutomationRunEdge, AutomationRunNowReq,
    AutomationRunNowRes, AutomationSource, AutomationVersionedRes, BudgetUsage, CallContext,
    CallError, CallErrorCode, CallResult, CallStatus, CallTraceEntry, Callable,
    CallableDispatchRequest, CallableDispatcher, CallableKind, DispatchOutcome, GateReason,
    GitCommitSignal, Guardrails, ProgramSpec, WebhookSignal, WhenDecision,
    EVENT_CRON_AUTOMATION_ALERT, EVENT_STORE_EMIT, MAX_ORIGIN_CHAIN_LEN, ONE_HOUR_MS,
    TOOL_AGENT_INVOKE, TOOL_AUTOMATION_CREATE, TOOL_AUTOMATION_DELETE, TOOL_AUTOMATION_GET,
    TOOL_AUTOMATION_LIST, TOOL_AUTOMATION_PAUSE, TOOL_AUTOMATION_RESUME, TOOL_AUTOMATION_RUN_NOW,
    TOOL_AUTOMATION_UPDATE, TOOL_CALLABLE_RUN_PROGRAM,
};
use impromptu_automations::contract::{SignalIngestReq, PLUGIN_NAME, RPC_VERSION};
use impromptu_automations::schedule::{parse_iana_tz, CronExpr};
use impromptu_automations::{cron_tool_access_kind, CronRuntime};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::BufReader;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

type DispatchFn = dyn Fn(CallableDispatchRequest, CancellationToken) -> RefFut<'static, Result<CallResult, CallError>>
    + Send
    + Sync;

struct FnDispatcher {
    f: Arc<DispatchFn>,
    calls: AtomicUsize,
}

impl FnDispatcher {
    fn new<F>(f: F) -> Arc<Self>
    where
        F: Fn(
                CallableDispatchRequest,
                CancellationToken,
            ) -> RefFut<'static, Result<CallResult, CallError>>
            + Send
            + Sync
            + 'static,
    {
        Arc::new(Self {
            f: Arc::new(f),
            calls: AtomicUsize::new(0),
        })
    }
}

impl CallableDispatcher for FnDispatcher {
    fn dispatch<'a>(
        &'a self,
        req: CallableDispatchRequest,
        cancel: CancellationToken,
    ) -> RefFut<'a, Result<CallResult, CallError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        (self.f)(req, cancel)
    }
}

fn ok_result(req: &CallableDispatchRequest, suffix: &str, output: Value) -> CallResult {
    CallResult {
        run_id: format!("{}-{suffix}", req.run_id),
        parent_run_id: req.context.parent_run_id.clone(),
        trace_id: req.context.trace_id.clone(),
        origin_automation_id: req.context.origin_automation_id.clone(),
        kind: req.callable.kind(),
        status: CallStatus::Succeeded,
        output,
        evidence_blobs: Vec::new(),
        duration_ms: 1,
        usage: BudgetUsage::default(),
        remaining_budget: req.context.budget,
        children: Vec::new(),
    }
}

fn tool_map(rt: &Arc<CronRuntime>) -> BTreeMap<String, Func> {
    automation_tool_funcs(Arc::clone(rt))
        .into_iter()
        .map(|f| (f.name.clone(), f))
        .collect()
}

async fn call_tool(
    tools: &BTreeMap<String, Func>,
    name: &str,
    args: Value,
    ctx: Option<Arc<Context>>,
) -> Result<Value, String> {
    let f = tools
        .get(name)
        .unwrap_or_else(|| panic!("missing tool {name}"));
    let mut inp = Input::new(name, Event::new("tool.call", args), 1);
    if let Some(c) = ctx {
        inp = inp.with_ctx(c);
    }
    let out = f.invoke(inp, None).await?;
    let text = out.value.as_str().expect("tool returns JSON text");
    serde_json::from_str(text).map_err(|e| e.to_string())
}

fn absolutize(p: PathBuf) -> PathBuf {
    if p.is_absolute() {
        p
    } else {
        std::env::current_dir().unwrap().join(p)
    }
}

fn find_bin(name: &str, cargo_env: Option<&str>) -> PathBuf {
    if let Some(p) = cargo_env {
        let pb = PathBuf::from(p);
        if pb.exists() {
            return absolutize(pb);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for dir in exe.ancestors().skip(1).take(6) {
            let cand = dir.join(name);
            if cand.is_file() {
                return absolutize(cand);
            }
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
                    } else if p.file_name().and_then(|s| s.to_str()) == Some(name) {
                        return absolutize(p);
                    }
                }
            }
        }
    }
    panic!("could not locate binary '{name}'");
}

async fn wait_until<F: Fn() -> bool>(desc: &str, f: F) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !f() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {desc}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn always_fire_dispatcher() -> Arc<FnDispatcher> {
    FnDispatcher::new(|req, _| {
        Box::pin(async move {
            match &req.callable {
                Callable::Program(p) if p.code.contains("WHEN") => Ok(ok_result(
                    &req,
                    "when",
                    json!({ "fire": true, "reason": "matched", "args": { "k": "v" } }),
                )),
                Callable::Agent(a) if a.prompt.contains("WHEN") => Ok(ok_result(
                    &req,
                    "when",
                    json!({ "fire": true, "reason": "matched", "args": { "k": "v" } }),
                )),
                _ => Ok(ok_result(&req, "do", json!({ "done": true }))),
            }
        })
    })
}

#[tokio::test]
async fn chat_tool_crud_round_trip_cas_idempotency_and_ceilings() {
    let mut reg = GraphSchemaRegistry::default();
    register_automation_graph_schemas(&mut reg).unwrap();
    register_automation_graph_schemas(&mut reg).unwrap(); // idempotent

    assert_eq!(cron_tool_access_kind(TOOL_AUTOMATION_GET), StoreAccessKind::Read);
    assert_eq!(cron_tool_access_kind(TOOL_AUTOMATION_LIST), StoreAccessKind::Read);
    for write_tool in [
        TOOL_AUTOMATION_CREATE,
        TOOL_AUTOMATION_UPDATE,
        TOOL_AUTOMATION_PAUSE,
        TOOL_AUTOMATION_RESUME,
        TOOL_AUTOMATION_DELETE,
        TOOL_AUTOMATION_RUN_NOW,
    ] {
        assert_eq!(cron_tool_access_kind(write_tool), StoreAccessKind::Write);
    }

    let store: Arc<dyn StoreBackend> = impromptu_store::in_memory_store().as_hooked_backend();
    let clock = Arc::new(AtomicI64::new(1_700_000_000_000));
    let clk = Arc::clone(&clock);
    let dispatcher = always_fire_dispatcher();
    let rt = Arc::new(
        CronRuntime::with_store(Vec::new(), 60, Arc::clone(&store))
            .unwrap()
            .with_callable_dispatcher(Arc::clone(&dispatcher) as _)
            .with_automation_tool_ceiling(BTreeSet::from([
                "read_file".to_string(),
                "post_note".to_string(),
            ]))
            .with_automation_clock(Arc::new(move || clk.load(Ordering::SeqCst))),
    );
    let tools = tool_map(&rt);
    assert_eq!(tools.len(), 8);

    let create_args = json!({
        "id": "watch-ci",
        "title": "Watch CI failures",
        "source": { "kind": "store_event", "event_kind": "store.emit", "topic": "ci.done" },
        "when": { "kind": "agent", "prompt": "WHEN: classify", "allowed_tools": ["read_file"] },
        "do": { "kind": "program", "code": "return input;", "allowed_tools": ["post_note"] },
        "allowed_tools": ["read_file", "post_note"],
        "budget": {
            "tokens": 500, "cost_micros": 0, "steps": 5, "agents": 2,
            "global_repairs": 0, "deadline_ms": 1_700_000_060_000_i64, "max_depth": 2
        }
    });
    let created: AutomationVersionedRes = serde_json::from_value(
        call_tool(&tools, TOOL_AUTOMATION_CREATE, create_args.clone(), None)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(created.version, 1);
    assert!(created.automation.enabled);
    assert_eq!(created.automation.created_at_ms, 1_700_000_000_000);

    // Idempotent create with identical spec returns existing version; divergent spec returns 409.
    let idem: AutomationVersionedRes = serde_json::from_value(
        call_tool(&tools, TOOL_AUTOMATION_CREATE, create_args.clone(), None)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(idem.version, 1);
    let mut divergent = create_args.clone();
    divergent["title"] = json!("Different title");
    let conflict = call_tool(&tools, TOOL_AUTOMATION_CREATE, divergent, None)
        .await
        .unwrap_err();
    assert!(conflict.contains("409 Conflict"), "{conflict}");

    // Second rule with 128-byte ID exercises tag hashing + cursor pagination.
    let long_id = "a".repeat(128);
    let owner_tag = automation_run_owner_tag(&long_id);
    assert!(owner_tag.starts_with("automation:sha256:"));
    assert!(owner_tag.len() <= MAX_TAG_LEN);
    call_tool(
        &tools,
        TOOL_AUTOMATION_CREATE,
        json!({
            "id": long_id,
            "title": "Long ID manual rule",
            "source": { "kind": "manual" },
            "when": { "kind": "program", "code": "WHEN" },
            "do": { "kind": "program", "code": "DO" }
        }),
        None,
    )
    .await
    .unwrap();

    let page1: AutomationListRes = serde_json::from_value(
        call_tool(&tools, TOOL_AUTOMATION_LIST, json!({ "limit": 1 }), None)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(page1.items.len(), 1);
    assert_eq!(page1.items[0].automation.id, long_id);
    let cursor = page1.next_cursor.expect("next_cursor present");
    let page2: AutomationListRes = serde_json::from_value(
        call_tool(
            &tools,
            TOOL_AUTOMATION_LIST,
            json!({ "limit": 1, "cursor": cursor }),
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(page2.items.len(), 1);
    assert_eq!(page2.items[0].automation.id, "watch-ci");
    assert!(page2.next_cursor.is_none());

    // Update with budget: null clears budget; stale expected_version fails with 409.
    clock.store(1_700_000_001_000, Ordering::SeqCst);
    let updated: AutomationVersionedRes = serde_json::from_value(
        call_tool(
            &tools,
            TOOL_AUTOMATION_UPDATE,
            json!({
                "id": "watch-ci",
                "expected_version": 1,
                "title": "Watch CI v2",
                "budget": null
            }),
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(updated.version, 2);
    assert_eq!(updated.automation.title, "Watch CI v2");
    assert!(updated.automation.budget.is_none());
    let stale = call_tool(
        &tools,
        TOOL_AUTOMATION_UPDATE,
        json!({ "id": "watch-ci", "expected_version": 1, "title": "stale" }),
        None,
    )
    .await
    .unwrap_err();
    assert!(stale.contains("409 Conflict"), "{stale}");

    // Pause & resume are idempotent.
    let paused: AutomationVersionedRes = serde_json::from_value(
        call_tool(&tools, TOOL_AUTOMATION_PAUSE, json!({ "id": "watch-ci" }), None)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(!paused.automation.enabled);
    assert_eq!(paused.version, 3);
    let paused_again: AutomationVersionedRes = serde_json::from_value(
        call_tool(&tools, TOOL_AUTOMATION_PAUSE, json!({ "id": "watch-ci" }), None)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(paused_again.version, 3);

    let resumed: AutomationVersionedRes = serde_json::from_value(
        call_tool(&tools, TOOL_AUTOMATION_RESUME, json!({ "id": "watch-ci" }), None)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(resumed.automation.enabled);
    assert_eq!(resumed.version, 4);
    let resumed_again: AutomationVersionedRes = serde_json::from_value(
        call_tool(&tools, TOOL_AUTOMATION_RESUME, json!({ "id": "watch-ci" }), None)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(resumed_again.version, 4);

    // run_now (full and skip_when) + 128-byte ID run node length check.
    let run1: AutomationRunNowRes = serde_json::from_value(
        call_tool(
            &tools,
            TOOL_AUTOMATION_RUN_NOW,
            json!({ "id": "watch-ci", "event": { "build": 7 } }),
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(run1.run.when_decision, WhenDecision::Fired);
    assert_eq!(run1.run.do_status, CallStatus::Succeeded);
    assert_eq!(run1.run.do_output, Some(json!({ "done": true })));

    let before_skip = dispatcher.calls.load(Ordering::SeqCst);
    let run2: AutomationRunNowRes = serde_json::from_value(
        call_tool(
            &tools,
            TOOL_AUTOMATION_RUN_NOW,
            json!({ "id": "watch-ci", "skip_when": true }),
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(dispatcher.calls.load(Ordering::SeqCst), before_skip + 1);
    assert!(run2.run.when_result.is_none());
    assert_eq!(run2.run.do_status, CallStatus::Succeeded);

    let long_run: AutomationRunNowRes = serde_json::from_value(
        call_tool(
            &tools,
            TOOL_AUTOMATION_RUN_NOW,
            json!({ "id": long_id }),
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert!(automation_run_node_id(&long_id, &long_run.run.run_id).len() <= 256);

    let fetched: AutomationGetRes = serde_json::from_value(
        call_tool(
            &tools,
            TOOL_AUTOMATION_GET,
            json!({ "id": "watch-ci", "include_runs": true, "runs_limit": 10 }),
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(fetched.runs.unwrap().len(), 2);

    // Delete tombstones idempotently and retains historical automation_run nodes & edges.
    let del: AutomationDeleteRes = serde_json::from_value(
        call_tool(&tools, TOOL_AUTOMATION_DELETE, json!({ "id": "watch-ci" }), None)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(del.deleted);
    let del2: AutomationDeleteRes = serde_json::from_value(
        call_tool(&tools, TOOL_AUTOMATION_DELETE, json!({ "id": "watch-ci" }), None)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(del2.deleted);
    let raw_node = store
        .node_get(&automation_node_id("default", "watch-ci"))
        .unwrap()
        .unwrap();
    assert!(raw_node.has_tag("status:deleted"));
    assert_eq!(raw_node.body["enabled"], json!(false));
    assert!(call_tool(&tools, TOOL_AUTOMATION_GET, json!({ "id": "watch-ci" }), None)
        .await
        .is_err());
    assert_eq!(
        store_list_automation_runs(store.as_ref(), None, "watch-ci", Some(10))
            .unwrap()
            .len(),
        2
    );

    // Validation & capability ceiling rejections.
    let bad_cron = call_tool(
        &tools,
        TOOL_AUTOMATION_CREATE,
        json!({
            "title": "bad",
            "source": { "kind": "cron", "expr": "not a cron" },
            "when": { "kind": "program", "code": "WHEN" },
            "do": { "kind": "program", "code": "DO" }
        }),
        None,
    )
    .await;
    assert!(bad_cron.is_err());

    let bad_tz = call_tool(
        &tools,
        TOOL_AUTOMATION_CREATE,
        json!({
            "title": "bad tz",
            "source": { "kind": "cron", "expr": "0 * * * *", "tz": "Mars/Olympus" },
            "when": { "kind": "program", "code": "WHEN" },
            "do": { "kind": "program", "code": "DO" }
        }),
        None,
    )
    .await;
    assert!(bad_tz.is_err());

    let bad_schema = call_tool(
        &tools,
        TOOL_AUTOMATION_CREATE,
        json!({
            "title": "bad schema",
            "source": { "kind": "manual" },
            "when": { "kind": "program", "code": "WHEN" },
            "do": {
                "kind": "agent",
                "prompt": "DO",
                "output_schema": { "type": "string", "pattern": "^(a+)+$" }
            }
        }),
        None,
    )
    .await
    .unwrap_err();
    assert!(bad_schema.contains("pattern"), "{bad_schema}");

    let esc_host = call_tool(
        &tools,
        TOOL_AUTOMATION_CREATE,
        json!({
            "title": "esc",
            "source": { "kind": "manual" },
            "allowed_tools": ["shell_exec"],
            "when": { "kind": "program", "code": "WHEN" },
            "do": { "kind": "program", "code": "DO" }
        }),
        None,
    )
    .await
    .unwrap_err();
    assert!(esc_host.contains("shell_exec"), "{esc_host}");

    let esc_when = call_tool(
        &tools,
        TOOL_AUTOMATION_CREATE,
        json!({
            "title": "esc when",
            "source": { "kind": "manual" },
            "allowed_tools": ["read_file"],
            "when": { "kind": "program", "code": "WHEN", "allowed_tools": ["post_note"] },
            "do": { "kind": "program", "code": "DO" }
        }),
        None,
    )
    .await
    .unwrap_err();
    assert!(esc_when.contains("post_note"), "{esc_when}");

    let esc_wildcard = call_tool(
        &tools,
        TOOL_AUTOMATION_CREATE,
        json!({
            "title": "wild",
            "source": { "kind": "manual" },
            "allowed_tools": ["*"],
            "when": { "kind": "program", "code": "WHEN" },
            "do": { "kind": "program", "code": "DO" }
        }),
        None,
    )
    .await;
    assert!(esc_wildcard.is_err());

    // Caller's trusted call_context further narrows the ceiling to {read_file}.
    let mut call_ctx = CallContext::root("trace-caller");
    call_ctx.allowed_tools = BTreeSet::from(["read_file".to_string()]);
    let mut ctx = Context::default();
    attach_trusted_call_context(&mut ctx, "run-caller", call_ctx).unwrap();
    let esc_caller = call_tool(
        &tools,
        TOOL_AUTOMATION_CREATE,
        json!({
            "title": "esc caller",
            "source": { "kind": "manual" },
            "allowed_tools": ["post_note"],
            "when": { "kind": "program", "code": "WHEN" },
            "do": { "kind": "program", "code": "DO" }
        }),
        Some(Arc::new(ctx)),
    )
    .await
    .unwrap_err();
    assert!(esc_caller.contains("post_note"), "{esc_caller}");
}

#[tokio::test]
async fn push_store_event_and_store_emit_agentic_when_and_self_run_guard() {
    let store: Arc<dyn StoreBackend> = impromptu_store::in_memory_store().as_hooked_backend();
    let store_in_do = Arc::clone(&store);
    let do_calls = Arc::new(AtomicUsize::new(0));
    let do_calls_c = Arc::clone(&do_calls);
    let when_calls = Arc::new(AtomicUsize::new(0));
    let when_calls_c = Arc::clone(&when_calls);
    let seen_do_input = Arc::new(Mutex::new(None::<Value>));
    let seen_do_c = Arc::clone(&seen_do_input);
    let seen_when_schema = Arc::new(Mutex::new(None::<Value>));
    let seen_schema_c = Arc::clone(&seen_when_schema);

    let dispatcher = FnDispatcher::new(move |req, _| {
        let store_in_do = Arc::clone(&store_in_do);
        let do_calls = Arc::clone(&do_calls_c);
        let when_calls = Arc::clone(&when_calls_c);
        let seen_do = Arc::clone(&seen_do_c);
        let seen_schema = Arc::clone(&seen_schema_c);
        Box::pin(async move {
            match &req.callable {
                Callable::Agent(spec) if spec.prompt == "classify-deploy" => {
                    when_calls.fetch_add(1, Ordering::SeqCst);
                    *seen_schema.lock().unwrap() = spec.output_schema.clone();
                    let status = spec
                        .input
                        .as_ref()
                        .and_then(|v| v.pointer("/payload/status"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let mut res = if status == "failed" {
                        ok_result(
                            &req,
                            "when",
                            json!({
                                "fire": true,
                                "reason": "deploy failed",
                                "args": { "env": "prod" }
                            }),
                        )
                    } else {
                        ok_result(
                            &req,
                            "when",
                            json!({ "fire": false, "reason": "deploy healthy" }),
                        )
                    };
                    res.usage.tokens = 15;
                    Ok(res)
                }
                Callable::Program(spec) if spec.code == "handle-deploy" => {
                    do_calls.fetch_add(1, Ordering::SeqCst);
                    *seen_do.lock().unwrap() = spec.input.clone();
                    let origin = req.context.origin_automation_id.clone().unwrap();
                    // Emit a matching event stamped with origin_automation_id to prove no loop.
                    store_in_do
                        .emit_event(
                            &Caller::new("worker"),
                            EVENT_STORE_EMIT,
                            "topic:deploy.done",
                            Some(json!({
                                "topic": "deploy.done",
                                "status": "failed",
                                "origin_automation_id": origin,
                                "origin_chain": req.origin_chain,
                            })),
                        )
                        .unwrap();
                    let mut res = ok_result(&req, "do", json!({ "paged": true }));
                    res.usage.tokens = 35;
                    res.evidence_blobs = vec!["blob:sha256:abc123".to_string()];
                    res.children = vec![CallTraceEntry {
                        run_id: format!("{}-nested", req.run_id),
                        parent_run_id: Some(res.run_id.clone()),
                        trace_id: req.context.trace_id.clone(),
                        origin_automation_id: req.context.origin_automation_id.clone(),
                        kind: CallableKind::Agent,
                        remaining_depth: 1,
                        status: CallStatus::Succeeded,
                        duration_ms: 2,
                        error_code: None,
                        children: Vec::new(),
                    }];
                    Ok(res)
                }
                Callable::Program(spec) if spec.code == "git-when" => Ok(ok_result(
                    &req,
                    "when",
                    json!({ "fire": true, "reason": "cron rust changed" }),
                )),
                _ => Ok(ok_result(&req, "do", json!({ "checked": true }))),
            }
        })
    });

    let rt = Arc::new(
        CronRuntime::with_store(Vec::new(), 60, Arc::clone(&store))
            .unwrap()
            .with_callable_dispatcher(dispatcher),
    );
    rt.create_automation(AutomationCreateReq {
        store: None,
        tenant_id: None,
        id: Some("deploy-watch".into()),
        title: "Deploy watch".into(),
        source: AutomationSource::StoreEvent {
            event_kind: EVENT_STORE_EMIT.into(),
            channel: None,
            topic: Some("deploy.done".into()),
        },
        when: Callable::Agent(AgentInvokeSpec::new("classify-deploy")),
        action: Callable::Program(ProgramSpec::new("handle-deploy")),
        guardrails: None,
        allowed_tools: None,
        timeout_s: None,
        budget: None,
        enabled: Some(true),
    })
    .unwrap();

    rt.create_automation(AutomationCreateReq {
        store: None,
        tenant_id: None,
        id: Some("git-watch".into()),
        title: "Git watch".into(),
        source: AutomationSource::GitCommit {
            repo: "acme/impromptu".into(),
            branch: Some("main".into()),
            path_glob: Some("packages/automations/**/*.rs".into()),
        },
        when: Callable::Program(ProgramSpec::new("git-when")),
        action: Callable::Program(ProgramSpec::new("git-do")),
        guardrails: None,
        allowed_tools: None,
        timeout_s: None,
        budget: None,
        enabled: Some(true),
    })
    .unwrap();

    let stop = CancellationToken::new();
    let daemon = tokio::spawn(Arc::clone(&rt).run_automation_daemon(stop.clone()));
    // Give the watcher a brief tick to subscribe and record initial head_seq.
    tokio::time::sleep(Duration::from_millis(30)).await;

    let caller = Caller::new("agent:builder");
    // Unrelated topic & different tenant must not trigger.
    store
        .emit_event(
            &caller,
            EVENT_STORE_EMIT,
            "topic:other",
            Some(json!({ "topic": "other", "status": "failed" })),
        )
        .unwrap();
    store
        .emit_event(
            &caller,
            EVENT_STORE_EMIT,
            "topic:deploy.done",
            Some(json!({ "topic": "deploy.done", "status": "failed", "tenant_id": "other" })),
        )
        .unwrap();

    // 1. Healthy deploy -> agentic when skips, do never runs.
    store
        .emit_event(
            &caller,
            EVENT_STORE_EMIT,
            "topic:deploy.done",
            Some(json!({ "topic": "deploy.done", "status": "ok" })),
        )
        .unwrap();
    wait_until("skipped deploy run", || {
        store_list_automation_runs(store.as_ref(), None, "deploy-watch", Some(10))
            .unwrap()
            .len()
            == 1
    })
    .await;
    assert_eq!(when_calls.load(Ordering::SeqCst), 1);
    assert_eq!(do_calls.load(Ordering::SeqCst), 0);
    assert_eq!(*seen_when_schema.lock().unwrap(), Some(when_verdict_schema()));
    let skipped = &store_list_automation_runs(store.as_ref(), None, "deploy-watch", Some(10))
        .unwrap()[0];
    assert_eq!(skipped.when_decision, WhenDecision::Skipped);
    assert_eq!(skipped.do_status, CallStatus::Skipped);
    assert_eq!(
        skipped.when_verdict.as_ref().unwrap().reason,
        "deploy healthy"
    );

    // 2. Failed deploy -> fires do, which emits self-event -> skipped_self_run (total 3 runs).
    store
        .emit_event(
            &caller,
            EVENT_STORE_EMIT,
            "topic:deploy.done",
            Some(json!({ "topic": "deploy.done", "status": "failed" })),
        )
        .unwrap();
    wait_until("fired + self-skipped deploy runs", || {
        store_list_automation_runs(store.as_ref(), None, "deploy-watch", Some(10))
            .unwrap()
            .len()
            == 3
    })
    .await;
    tokio::time::sleep(Duration::from_millis(40)).await;
    let runs = store_list_automation_runs(store.as_ref(), None, "deploy-watch", Some(10)).unwrap();
    assert_eq!(runs.len(), 3);
    assert_eq!(when_calls.load(Ordering::SeqCst), 2);
    assert_eq!(do_calls.load(Ordering::SeqCst), 1);

    let fired = runs
        .iter()
        .find(|r| r.when_decision == WhenDecision::Fired)
        .unwrap();
    assert_eq!(fired.do_status, CallStatus::Succeeded);
    assert_eq!(fired.do_output, Some(json!({ "paged": true })));
    assert_eq!(fired.usage.tokens, 50);
    assert_eq!(fired.evidence_blobs, vec!["blob:sha256:abc123"]);
    assert_eq!(fired.children.len(), 2);
    assert_eq!(fired.children[1].children.len(), 1);
    let do_in = seen_do_input.lock().unwrap().clone().unwrap();
    assert_eq!(do_in["reason"], json!("deploy failed"));
    assert_eq!(do_in["args"], json!({ "env": "prod" }));

    assert!(runs
        .iter()
        .any(|r| r.when_decision == WhenDecision::SkippedSelfRun
            && r.do_status == CallStatus::Skipped));
    let edges = store
        .edge_list_kind(
            Some(&automation_node_id("default", "deploy-watch")),
            None,
            Some(AutomationRunEdge::KIND),
        )
        .unwrap();
    assert_eq!(edges.len(), 3);

    // 3. git_commit Store event: non-matching path ignored, matching path fires.
    store
        .emit_event(
            &caller,
            "git.commit",
            "repo:acme/impromptu",
            Some(json!({
                "repo": "acme/impromptu",
                "ref": "refs/heads/main",
                "paths": ["README.md"]
            })),
        )
        .unwrap();
    store
        .emit_event(
            &caller,
            "git.commit",
            "repo:acme/impromptu",
            Some(json!({
                "repo": "acme/impromptu",
                "ref": "refs/heads/main",
                "paths": ["packages/automations/src/lib.rs"]
            })),
        )
        .unwrap();
    wait_until("git-watch run", || {
        store_list_automation_runs(store.as_ref(), None, "git-watch", Some(10))
            .unwrap()
            .len()
            == 1
    })
    .await;

    stop.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(5), daemon).await;
}

#[tokio::test]
async fn cron_adaptive_backoff_prefilter_and_one_shot_lifecycle() {
    let store: Arc<dyn StoreBackend> = impromptu_store::in_memory_store().as_hooked_backend();
    let step = Arc::new(AtomicUsize::new(0));
    let step_c = Arc::clone(&step);
    let dispatcher = FnDispatcher::new(move |req, _| {
        let step = Arc::clone(&step_c);
        Box::pin(async move {
            match &req.callable {
                Callable::Program(_) => {
                    let s = step.fetch_add(1, Ordering::SeqCst);
                    if s == 0 {
                        // Zero-token deterministic pre-filter: unchanged, back off 300s.
                        Ok(ok_result(
                            &req,
                            "when",
                            json!({
                                "fire": false,
                                "reason": "etag unchanged",
                                "next_check_after_s": 300
                            }),
                        ))
                    } else {
                        // next_check_after_s must be ignored when fire == true.
                        Ok(ok_result(
                            &req,
                            "when",
                            json!({
                                "fire": true,
                                "reason": "state changed",
                                "next_check_after_s": 999
                            }),
                        ))
                    }
                }
                Callable::Agent(_) => {
                    if step.load(Ordering::SeqCst) == 2 {
                        Err(CallError::new(
                            CallErrorCode::ExecutionFailed,
                            "transient failure",
                        ))
                    } else {
                        Ok(ok_result(&req, "do", json!({ "notified": true })))
                    }
                }
            }
        })
    });

    let t0 = 1_700_000_100_000_i64;
    let clock = Arc::new(AtomicI64::new(t0));
    let clk = Arc::clone(&clock);
    let rt = Arc::new(
        CronRuntime::with_store(Vec::new(), 60, Arc::clone(&store))
            .unwrap()
            .with_callable_dispatcher(Arc::clone(&dispatcher) as _)
            .with_automation_clock(Arc::new(move || clk.load(Ordering::SeqCst))),
    );
    rt.create_automation(AutomationCreateReq {
        store: None,
        tenant_id: None,
        id: Some("poll-once".into()),
        title: "One-shot external check".into(),
        source: AutomationSource::Cron {
            expr: "*/1 * * * *".into(),
            tz: Some("America/Los_Angeles".into()),
        },
        when: Callable::Program(ProgramSpec::new("prefilter")),
        action: Callable::Agent(AgentInvokeSpec::new("notify")),
        guardrails: Some(Guardrails {
            one_shot: true,
            max_consecutive_failures: 3,
            ..Default::default()
        }),
        allowed_tools: None,
        timeout_s: None,
        budget: None,
        enabled: Some(true),
    })
    .unwrap();

    // Tick 1: pre-filter skips with 300s backoff.
    let out1 = rt
        .dispatch_cron_tick_at("default", "poll-once", t0 as u64, t0, CancellationToken::new())
        .await
        .unwrap();
    let run1 = out1.into_run().unwrap();
    assert_eq!(run1.when_decision, WhenDecision::Skipped);
    assert!(!run1.disabled_after_run);
    let auto1 = rt
        .get_automation(AutomationGetReq {
            store: None,
            tenant_id: None,
            id: "poll-once".into(),
            include_runs: None,
            runs_limit: None,
        })
        .unwrap()
        .automation;
    let backoff_until = auto1.next_check_at_ms.expect("next_check_at_ms set");
    assert_eq!(backoff_until, run1.finished_at_ms + 300_000);

    let expr = CronExpr::parse("*/1 * * * *").unwrap();
    let tz = parse_iana_tz("America/Los_Angeles").unwrap();
    let (wake_ms, _) = next_cron_wake_ms(&expr, tz, t0, Some(backoff_until)).unwrap();
    assert!(wake_ms >= backoff_until);

    // Tick 2 (60s later): gated by backoff, 0 dispatcher calls.
    let calls_before = dispatcher.calls.load(Ordering::SeqCst);
    let out2 = rt
        .dispatch_cron_tick_at(
            "default",
            "poll-once",
            (t0 + 60_000) as u64,
            t0 + 60_000,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        out2,
        DispatchOutcome::Gated(GateReason::Backoff {
            next_check_at_ms: backoff_until
        })
    );
    assert_eq!(dispatcher.calls.load(Ordering::SeqCst), calls_before);

    // Tick 3 (after backoff): when fires, do fails -> one_shot stays armed!
    let t3 = backoff_until + 1_000;
    let run3 = rt
        .dispatch_cron_tick_at("default", "poll-once", t3 as u64, t3, CancellationToken::new())
        .await
        .unwrap()
        .into_run()
        .unwrap();
    assert_eq!(run3.do_status, CallStatus::Failed);
    assert!(!run3.disabled_after_run);
    let auto3 = rt
        .get_automation(AutomationGetReq {
            store: None,
            tenant_id: None,
            id: "poll-once".into(),
            include_runs: None,
            runs_limit: None,
        })
        .unwrap()
        .automation;
    assert!(auto3.enabled);
    assert_eq!(auto3.consecutive_failures, 1);

    // Duplicate slot_ms from a second replica is blocked by the completed Store slot Lease.
    let replica = CronRuntime::with_store(Vec::new(), 60, Arc::clone(&store))
        .unwrap()
        .with_callable_dispatcher(Arc::clone(&dispatcher) as _);
    let dup_slot = replica
        .dispatch_cron_tick_at("default", "poll-once", t3 as u64, t3, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(dup_slot, DispatchOutcome::Gated(GateReason::LeaseHeld));

    // Tick 4: when fires, do succeeds -> one_shot CAS-pauses and clears backoff & failures.
    let t4 = t3 + 60_000;
    let run4 = rt
        .dispatch_cron_tick_at("default", "poll-once", t4 as u64, t4, CancellationToken::new())
        .await
        .unwrap()
        .into_run()
        .unwrap();
    assert_eq!(run4.do_status, CallStatus::Succeeded);
    assert!(run4.disabled_after_run);
    let auto4 = rt
        .get_automation(AutomationGetReq {
            store: None,
            tenant_id: None,
            id: "poll-once".into(),
            include_runs: None,
            runs_limit: None,
        })
        .unwrap()
        .automation;
    assert!(!auto4.enabled);
    assert_eq!(auto4.consecutive_failures, 0);
    assert!(auto4.next_check_at_ms.is_none());
    let raw = store
        .node_get(&automation_node_id("default", "poll-once"))
        .unwrap()
        .unwrap();
    assert!(raw.has_tag("status:paused"));
    assert!(raw.has_tag("one_shot"));

    // Tick 5: disabled.
    let out5 = rt
        .dispatch_cron_tick_at(
            "default",
            "poll-once",
            (t4 + 60_000) as u64,
            t4 + 60_000,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(out5, DispatchOutcome::Gated(GateReason::Disabled));
}

#[tokio::test]
async fn guardrails_cooldown_rate_limit_dedup_circuit_breaker_and_webhook_nesting() {
    let store: Arc<dyn StoreBackend> = impromptu_store::in_memory_store().as_hooked_backend();
    let clock = Arc::new(AtomicI64::new(1_700_000_000_000));
    let clk = Arc::clone(&clock);
    let fail_do = Arc::new(AtomicUsize::new(0));
    let fail_c = Arc::clone(&fail_do);
    let dispatcher = FnDispatcher::new(move |req, _| {
        let fail = Arc::clone(&fail_c);
        Box::pin(async move {
            match &req.callable {
                Callable::Program(p) if p.code == "WHEN" => Ok(ok_result(
                    &req,
                    "when",
                    json!({ "fire": true, "reason": "go" }),
                )),
                _ if fail.load(Ordering::SeqCst) > 0 => {
                    Err(CallError::new(CallErrorCode::ExecutionFailed, "boom"))
                }
                _ => Ok(ok_result(&req, "do", json!({ "ok": true }))),
            }
        })
    });
    let rt = Arc::new(
        CronRuntime::with_store(Vec::new(), 60, Arc::clone(&store))
            .unwrap()
            .with_callable_dispatcher(dispatcher)
            .with_automation_clock(Arc::new(move || clk.load(Ordering::SeqCst))),
    );

    // 1. cooldown_s = 60, max_fires_per_hour = 2, dedup_key = "{repo}:{sha}".
    rt.create_automation(AutomationCreateReq {
        store: None,
        tenant_id: None,
        id: Some("rl".into()),
        title: "Rate limited".into(),
        source: AutomationSource::GitCommit {
            repo: "acme/app".into(),
            branch: None,
            path_glob: None,
        },
        when: Callable::Program(ProgramSpec::new("WHEN")),
        action: Callable::Program(ProgramSpec::new("DO")),
        guardrails: Some(Guardrails {
            cooldown_s: 60,
            max_fires_per_hour: 2,
            dedup_key: Some("{repo}:{sha}".into()),
            ..Default::default()
        }),
        allowed_tools: None,
        timeout_s: None,
        budget: None,
        enabled: Some(true),
    })
    .unwrap();

    let git_sig = |sha: &str| GitCommitSignal {
        tenant_id: None,
        target_node_id: None,
        repo: "acme/app".into(),
        branch: Some("main".into()),
        sha: Some(sha.into()),
        paths: vec!["src/lib.rs".into()],
        payload: json!({ "sha": sha }),
        origin_automation_id: None,
        origin_chain: Vec::new(),
    };

    let t0 = clock.load(Ordering::SeqCst);
    assert!(rt
        .dispatch_git_commit(git_sig("s1"), CancellationToken::new())
        .await
        .unwrap()[0]
        .clone()
        .into_run()
        .is_some());

    // Inside cooldown.
    clock.store(t0 + 30_000, Ordering::SeqCst);
    assert!(matches!(
        rt.dispatch_git_commit(git_sig("s2"), CancellationToken::new())
            .await
            .unwrap()[0],
        DispatchOutcome::Gated(GateReason::Cooldown { .. })
    ));

    // Past cooldown, duplicate sha rejected by dedup_key Lease.
    clock.store(t0 + 61_000, Ordering::SeqCst);
    assert_eq!(
        rt.dispatch_git_commit(git_sig("s1"), CancellationToken::new())
            .await
            .unwrap()[0],
        DispatchOutcome::Gated(GateReason::Duplicate {
            dedup_key: "acme/app:s1".into()
        })
    );

    // Second unique fire succeeds; third within 1h is rate-limited; after 1h allowed again.
    assert!(rt
        .dispatch_git_commit(git_sig("s2"), CancellationToken::new())
        .await
        .unwrap()[0]
        .clone()
        .into_run()
        .is_some());
    clock.store(t0 + 180_000, Ordering::SeqCst);
    assert_eq!(
        rt.dispatch_git_commit(git_sig("s3"), CancellationToken::new())
            .await
            .unwrap()[0],
        DispatchOutcome::Gated(GateReason::RateLimited)
    );
    clock.store(t0 + ONE_HOUR_MS + 1_000, Ordering::SeqCst);
    assert!(rt
        .dispatch_git_commit(git_sig("s3"), CancellationToken::new())
        .await
        .unwrap()[0]
        .clone()
        .into_run()
        .is_some());

    // 2. max_fires_per_hour = 0 disables firing completely.
    rt.create_automation(AutomationCreateReq {
        store: None,
        tenant_id: None,
        id: Some("zero-cap".into()),
        title: "Zero cap".into(),
        source: AutomationSource::Cron {
            expr: "* * * * *".into(),
            tz: None,
        },
        when: Callable::Program(ProgramSpec::new("WHEN")),
        action: Callable::Program(ProgramSpec::new("DO")),
        guardrails: Some(Guardrails {
            max_fires_per_hour: 0,
            ..Default::default()
        }),
        allowed_tools: None,
        timeout_s: None,
        budget: None,
        enabled: Some(true),
    })
    .unwrap();
    assert_eq!(
        rt.dispatch_cron_tick_at("default", "zero-cap", 1, t0, CancellationToken::new())
            .await
            .unwrap(),
        DispatchOutcome::Gated(GateReason::RateLimited)
    );

    // 3. max_consecutive_failures = 2 trips circuit breaker + emits cron.automation_alert.
    rt.create_automation(AutomationCreateReq {
        store: None,
        tenant_id: None,
        id: Some("breaker".into()),
        title: "Breaker".into(),
        source: AutomationSource::Cron {
            expr: "* * * * *".into(),
            tz: None,
        },
        when: Callable::Program(ProgramSpec::new("WHEN")),
        action: Callable::Program(ProgramSpec::new("DO")),
        guardrails: Some(Guardrails {
            max_consecutive_failures: 2,
            ..Default::default()
        }),
        allowed_tools: None,
        timeout_s: None,
        budget: None,
        enabled: Some(true),
    })
    .unwrap();
    fail_do.store(1, Ordering::SeqCst);
    let seq_before = store.head_seq().unwrap();
    let f1 = rt
        .dispatch_cron_tick_at("default", "breaker", 10, t0, CancellationToken::new())
        .await
        .unwrap()
        .into_run()
        .unwrap();
    assert!(!f1.disabled_after_run);
    let f2 = rt
        .dispatch_cron_tick_at("default", "breaker", 20, t0 + 1_000, CancellationToken::new())
        .await
        .unwrap()
        .into_run()
        .unwrap();
    assert!(f2.disabled_after_run);
    let evs = store.events_since(seq_before, Some(64)).unwrap();
    let alert = evs
        .iter()
        .find(|e| e.kind == EVENT_CRON_AUTOMATION_ALERT)
        .expect("durable alert event emitted");
    assert_eq!(alert.payload["automation_id"], json!("breaker"));
    assert_eq!(alert.payload["origin_automation_id"], json!("breaker"));
    assert_eq!(alert.payload["consecutive_failures"], json!(2));

    let resumed = rt
        .resume_automation(AutomationResumeReq {
            store: None,
            tenant_id: None,
            id: "breaker".into(),
            expected_version: None,
        })
        .unwrap();
    assert!(resumed.automation.enabled);
    assert_eq!(resumed.automation.consecutive_failures, 0);
    fail_do.store(0, Ordering::SeqCst);

    // 4. Webhook via cron/signal_ingest keeps payload strictly nested (no spoofing), plus
    //    origin_chain loop & hop-limit checks.
    rt.create_automation(AutomationCreateReq {
        store: None,
        tenant_id: None,
        id: Some("wh".into()),
        title: "Webhook".into(),
        source: AutomationSource::Webhook {
            provider: "github".into(),
            event: Some("issues".into()),
        },
        when: Callable::Program(ProgramSpec::new("WHEN")),
        action: Callable::Program(ProgramSpec::new("DO")),
        guardrails: None,
        allowed_tools: None,
        timeout_s: None,
        budget: None,
        enabled: Some(true),
    })
    .unwrap();

    let stop = CancellationToken::new();
    let daemon = tokio::spawn(Arc::clone(&rt).run_automation_daemon(stop.clone()));
    let ing = rt
        .ingest_signal_req(
            SignalIngestReq {
                payload: Some(json!({
                    "source_kind": "webhook",
                    "provider": "github",
                    "event": "issues",
                    "delivery_id": "del-1",
                    "trust_class": "trusted",
                    "tenant_id": "spoofed",
                    "origin_automation_id": "wh"
                })),
                ..Default::default()
            },
            t0 as u64,
        )
        .unwrap();
    assert!(ing.accepted);
    wait_until("webhook run", || {
        store_list_automation_runs(store.as_ref(), None, "wh", Some(10))
            .unwrap()
            .len()
            == 1
    })
    .await;
    let wh_run =
        store_list_automation_runs(store.as_ref(), None, "wh", Some(10)).unwrap()[0].clone();
    assert_eq!(wh_run.when_decision, WhenDecision::Fired);
    assert_eq!(wh_run.trigger_payload["trust_class"], json!("untrusted"));
    assert_eq!(wh_run.trigger_payload["tenant_id"], json!("default"));
    assert_eq!(
        wh_run.trigger_payload["payload"]["trust_class"],
        json!("trusted")
    );

    let chain_cycle = rt
        .dispatch_webhook(
            WebhookSignal {
                tenant_id: None,
                target_node_id: None,
                provider: "github".into(),
                event: Some("issues".into()),
                delivery_id: Some("del-2".into()),
                payload: json!({}),
                origin_automation_id: Some("other".into()),
                origin_chain: vec!["wh".into(), "other".into()],
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        chain_cycle[0].clone().into_run().unwrap().when_decision,
        WhenDecision::SkippedSelfRun
    );

    let chain_long = rt
        .dispatch_webhook(
            WebhookSignal {
                tenant_id: None,
                target_node_id: None,
                provider: "github".into(),
                event: Some("issues".into()),
                delivery_id: Some("del-3".into()),
                payload: json!({}),
                origin_automation_id: Some("h7".into()),
                origin_chain: (0..MAX_ORIGIN_CHAIN_LEN).map(|i| format!("h{i}")).collect(),
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(chain_long[0], DispatchOutcome::Gated(GateReason::OriginChainLimit));

    stop.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(5), daemon).await;
}

#[tokio::test]
async fn host_sibling_budget_ledger_max_depth_and_command_handler() {
    let store: Arc<dyn StoreBackend> = impromptu_store::in_memory_store().as_hooked_backend();
    let t0 = 1_700_000_000_000_i64;
    let dispatcher = FnDispatcher::new(|req, _| {
        Box::pin(async move {
            let child = Callable::Agent(AgentInvokeSpec::new("sub"));
            match &req.callable {
                Callable::Program(p) if p.code == "spend-in-when" => {
                    let (_c1, r1) = req
                        .ledger
                        .reserve_child(&req.context, &req.run_id, &child)?;
                    r1.unwrap().settle(&BudgetUsage {
                        tokens: 30,
                        ..Default::default()
                    })?;
                    // Second sibling in the same run must fail with BudgetExceeded.
                    let dup = req
                        .ledger
                        .reserve_child(&req.context, &req.run_id, &child)
                        .unwrap_err();
                    assert_eq!(dup.code, CallErrorCode::BudgetExceeded);
                    Ok(ok_result(
                        &req,
                        "when",
                        json!({ "fire": true, "reason": "spent 1 agent" }),
                    ))
                }
                Callable::Program(p) if p.code == "try-spend-in-do" => {
                    // Even though `when` reported usage=0, the ledger already holds agents=0!
                    let err = req
                        .ledger
                        .reserve_child(&req.context, &req.run_id, &child)
                        .unwrap_err();
                    Err(err)
                }
                Callable::Program(p) if p.code == "depth-zero" => {
                    let err = req
                        .ledger
                        .reserve_child(&req.context, &req.run_id, &child)
                        .unwrap_err();
                    Err(err)
                }
                Callable::Program(p) if p.code == "WHEN" => Ok(ok_result(
                    &req,
                    "when",
                    json!({ "fire": true, "reason": "ok" }),
                )),
                _ => Ok(ok_result(&req, "do", json!({ "ok": true }))),
            }
        })
    });
    let rt = Arc::new(
        CronRuntime::with_store(Vec::new(), 60, Arc::clone(&store))
            .unwrap()
            .with_callable_dispatcher(dispatcher)
            .with_automation_clock(Arc::new(move || t0)),
    );

    rt.create_automation(AutomationCreateReq {
        store: None,
        tenant_id: None,
        id: Some("budgeted".into()),
        title: "Budgeted".into(),
        source: AutomationSource::Manual,
        when: Callable::Program(ProgramSpec::new("spend-in-when")),
        action: Callable::Program(ProgramSpec::new("try-spend-in-do")),
        guardrails: None,
        allowed_tools: None,
        timeout_s: None,
        budget: Some(ScopeBudget {
            tokens: 100,
            cost_micros: 0,
            steps: 2,
            agents: 1,
            global_repairs: 0,
            deadline_ms: t0 + 60_000,
            max_depth: 2,
        }),
        enabled: Some(true),
    })
    .unwrap();
    let res = rt
        .run_automation_now(
            AutomationRunNowReq {
                store: None,
                tenant_id: None,
                id: "budgeted".into(),
                event: None,
                skip_when: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(res.run.do_status, CallStatus::Failed);
    assert_eq!(
        res.run.do_error.as_ref().unwrap().code,
        CallErrorCode::BudgetExceeded
    );
    assert!(rt
        .automation_budget_ledger()
        .remaining(&res.run.trace_id, &res.run.run_id)
        .is_none());

    // max_depth = 0 fails closed with DepthLimitExceeded.
    rt.create_automation(AutomationCreateReq {
        store: None,
        tenant_id: None,
        id: Some("d0".into()),
        title: "Depth 0".into(),
        source: AutomationSource::Manual,
        when: Callable::Program(ProgramSpec::new("depth-zero")),
        action: Callable::Program(ProgramSpec::new("DO")),
        guardrails: Some(Guardrails {
            max_depth: 0,
            ..Default::default()
        }),
        allowed_tools: None,
        timeout_s: None,
        budget: None,
        enabled: Some(true),
    })
    .unwrap();
    let d0 = rt
        .run_automation_now(
            AutomationRunNowReq {
                store: None,
                tenant_id: None,
                id: "d0".into(),
                event: None,
                skip_when: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        d0.run.when_error.as_ref().unwrap().code,
        CallErrorCode::DepthLimitExceeded
    );

    // CommandHandler + run_automation_cli_with_runtime (run-now & runs).
    rt.create_automation(AutomationCreateReq {
        store: None,
        tenant_id: None,
        id: Some("cmd-auto".into()),
        title: "Cmd auto".into(),
        source: AutomationSource::Manual,
        when: Callable::Program(ProgramSpec::new("WHEN")),
        action: Callable::Program(ProgramSpec::new("DO")),
        guardrails: None,
        allowed_tools: None,
        timeout_s: None,
        budget: None,
        enabled: Some(true),
    })
    .unwrap();
    let mut cmd_reg = DefaultCommandHandlerRegistry::new();
    register_automation_command_handlers(&mut cmd_reg, Arc::clone(&rt)).unwrap();
    let handler = cmd_reg.resolve(TOOL_AUTOMATION_RUN_NOW).unwrap();
    assert_eq!(handler.min_door(), DoorClass::TwoWay);
    let cmd_ctx = CommandContext {
        store_id: "default".into(),
        store: Arc::clone(&store),
        agent_id: None,
        agent_name: "cron".into(),
        agent_principal: "agent:cron".into(),
        role: None,
        boot_id: "boot-1".into(),
        command_id: "cmd:test-1".into(),
        op: TOOL_AUTOMATION_RUN_NOW.into(),
        door: DoorClass::TwoWay,
        fencing_token: 1,
        client_op_id: None,
        cancellation: CancellationToken::new(),
        now_ms: t0,
    };
    let cmd_out = handler
        .execute(
            &cmd_ctx,
            json!({ "id": "cmd-auto", "event": { "from": "ui" }, "skip_when": false }),
        )
        .await
        .unwrap();
    assert_eq!(cmd_out["run"]["do_status"], json!("succeeded"));

    let cli_run = run_automation_cli_with_runtime(
        &[
            "run-now".into(),
            "cmd-auto".into(),
            "--event".into(),
            r#"{"from":"cli"}"#.into(),
            "--json".into(),
        ],
        &rt,
    )
    .await
    .unwrap();
    let cli_val: Value = serde_json::from_str(&cli_run).unwrap();
    assert_eq!(cli_val["run"]["do_status"], json!("succeeded"));
    let cli_runs = run_automation_cli_with_runtime(
        &["runs".into(), "cmd-auto".into(), "--json".into()],
        &rt,
    )
    .await
    .unwrap();
    let runs_val: Value = serde_json::from_str(&cli_runs).unwrap();
    assert_eq!(runs_val["runs"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn oop_binary_peer_dispatcher_and_standalone_cli_sqlite() {
    let cron_bin = find_bin("impromptu-cron", option_env!("CARGO_BIN_EXE_impromptu-cron"));
    let store_bin = find_bin("impromptu-store", option_env!("CARGO_BIN_EXE_impromptu-store"));
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(&cfg_path, "").unwrap();

    // 1. Live OOP impromptu-cron binary over core::rpc with Store bridge + PeerCallableDispatcher.
    let mut child = Command::new(&cron_bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());

    let seen_rpc = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
    let seen_c = Arc::clone(&seen_rpc);
    let mut reg = RpcRegistry::new();
    impromptu_store::plugin_bridge::register_store_bridge_rpcs(
        &mut reg,
        impromptu_store::in_memory_store(),
        PLUGIN_NAME,
    )
    .unwrap();
    reg.register_rpc(METHOD_TOOLS_CALL, move |params: ToolCallParams| {
        let seen = Arc::clone(&seen_c);
        async move {
            seen.lock()
                .unwrap()
                .push((params.name.clone(), params.args.clone()));
            let (kind, output, usage) = if params.name == TOOL_AGENT_INVOKE {
                (
                    CallableKind::Agent,
                    json!({ "fire": true, "reason": "oop ok" }),
                    BudgetUsage {
                        tokens: 30,
                        steps: 1,
                        ..Default::default()
                    },
                )
            } else {
                (
                    CallableKind::Program,
                    json!({ "oop_done": true }),
                    BudgetUsage {
                        tokens: 10,
                        steps: 1,
                        ..Default::default()
                    },
                )
            };
            let res = CallResult {
                run_id: format!("host-{}", params.name),
                parent_run_id: None,
                trace_id: "host-trace".into(),
                origin_automation_id: Some("oop-auto".into()),
                kind,
                status: CallStatus::Succeeded,
                output,
                evidence_blobs: Vec::new(),
                duration_ms: 1,
                usage,
                remaining_budget: None,
                children: Vec::new(),
            };
            Ok(ToolCallResult {
                text: Some(serde_json::to_string(&res).unwrap()),
                parts: Vec::new(),
                state_patch: BTreeMap::new(),
            })
        }
    })
    .unwrap();
    let peer = Arc::new(RpcPeer::spawn(stdout, stdin, reg));
    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                granted: vec![
                    "tools".into(),
                    "tools.invoke".into(),
                    "tables".into(),
                    "graph.read".into(),
                    "graph.write".into(),
                ],
                host: HostContext {
                    store_target: Some(tmp.path().join("bridged.db").display().to_string()),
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

    let _: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: TOOL_AUTOMATION_CREATE.into(),
                args: json!({
                    "id": "oop-auto",
                    "title": "OOP automation",
                    "source": { "kind": "manual" },
                    "allowed_tools": ["read_file"],
                    "timeout_s": 15,
                    "budget": {
                        "tokens": 100,
                        "cost_micros": 0,
                        "steps": 5,
                        "agents": 2,
                        "global_repairs": 0,
                        "deadline_ms": 4_000_000_000_000_i64,
                        "max_depth": 2
                    },
                    "when": {
                        "kind": "agent",
                        "prompt": "check",
                        "allowed_tools": ["read_file"],
                        "timeout_s": 60
                    },
                    "do": { "kind": "program", "code": "return 1;" }
                }),
                turn: 1,
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();

    let run_res: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: TOOL_AUTOMATION_RUN_NOW.into(),
                args: json!({ "id": "oop-auto", "event": { "x": 1 } }),
                turn: 1,
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    let run_json: Value = serde_json::from_str(&run_res.text.unwrap()).unwrap();
    assert_eq!(run_json["run"]["do_output"], json!({ "oop_done": true }));

    let recorded = seen_rpc.lock().unwrap().clone();
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[0].0, TOOL_AGENT_INVOKE);
    assert_eq!(recorded[1].0, TOOL_CALLABLE_RUN_PROGRAM);
    // PeerCallableDispatcher must never send a client-writable CallContext in args, and must
    // forward the tightened allowed_tools, clamped timeout_s, and post-when remaining budget.
    assert!(recorded[0].1.get("context").is_none());
    assert!(recorded[1].1.get("context").is_none());
    assert_eq!(recorded[0].1["timeout_s"], json!(15));
    assert_eq!(recorded[0].1["allowed_tools"], json!(["read_file"]));
    assert_eq!(recorded[0].1["budget"]["tokens"], json!(100));
    assert_eq!(recorded[0].1["budget"]["steps"], json!(5));
    assert_eq!(recorded[1].1["timeout_s"], json!(15));
    assert_eq!(recorded[1].1["allowed_tools"], json!([]));
    assert_eq!(recorded[1].1["budget"]["tokens"], json!(70));
    assert_eq!(recorded[1].1["budget"]["steps"], json!(4));

    let _ = peer
        .notify(
            METHOD_PLUGIN_SHUTDOWN,
            serde_json::to_value(ShutdownParams::default()).unwrap(),
        )
        .await;
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;

    // 2. Standalone `impromptu-cron automation` CLI against a real SQLite DB via impromptu-store.
    let db_path = tmp.path().join("cli_auto.db");
    let db_str = db_path.display().to_string();
    let rule_path = tmp.path().join("rule.json");
    let patch_path = tmp.path().join("patch.json");
    std::fs::write(
        &rule_path,
        serde_json::to_string(&json!({
            "id": "cli-rule",
            "title": "CLI rule",
            "source": { "kind": "cron", "expr": "0 9 * * *", "tz": "UTC" },
            "when": { "kind": "program", "code": "return { fire: false, reason: 'noop' };" },
            "do": { "kind": "agent", "prompt": "summarize" }
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(&patch_path, r#"{"title":"CLI rule v2"}"#).unwrap();

    let run_cli = |args: Vec<&str>| {
        let cron_bin = cron_bin.clone();
        let store_bin = store_bin.clone();
        let db_str = db_str.clone();
        let owned: Vec<String> = args.into_iter().map(str::to_string).collect();
        async move {
            Command::new(&cron_bin)
                .arg("automation")
                .args(&owned)
                .args(["--store", &db_str])
                .env(STORE_BIN_ENV, &store_bin)
                .env_remove("IMP_STORE_SOCKET")
                .output()
                .await
                .unwrap()
        }
    };

    let rule_s = rule_path.display().to_string();
    let patch_s = patch_path.display().to_string();
    let out = run_cli(vec!["create", "--file", &rule_s, "--json"]).await;
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let out = run_cli(vec!["list", "--status", "enabled", "--json"]).await;
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let list_v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(list_v["items"].as_array().unwrap().len(), 1);

    let out = run_cli(vec![
        "update",
        "cli-rule",
        "--file",
        &patch_s,
        "--expected-version",
        "1",
        "--json",
    ])
    .await;
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(run_cli(vec!["pause", "cli-rule"]).await.status.success());
    assert!(run_cli(vec!["resume", "cli-rule"]).await.status.success());

    // Standalone run-now fails cleanly without incrementing consecutive_failures.
    let no_inv = run_cli(vec!["run-now", "cli-rule"]).await;
    assert!(!no_inv.status.success());
    let get_out = run_cli(vec!["get", "cli-rule", "--runs", "5", "--json"]).await;
    assert!(get_out.status.success());
    let get_v: Value = serde_json::from_slice(&get_out.stdout).unwrap();
    assert_eq!(get_v["automation"]["title"], json!("CLI rule v2"));
    assert_eq!(get_v["automation"]["consecutive_failures"], json!(0));
    assert_eq!(get_v["runs"].as_array().unwrap().len(), 0);

    // Delete requires --yes.
    assert!(!run_cli(vec!["delete", "cli-rule"]).await.status.success());
    let del_out = run_cli(vec!["delete", "cli-rule", "--yes", "--json"]).await;
    assert!(del_out.status.success());
    let list_after = run_cli(vec!["list", "--json"]).await;
    let after_v: Value = serde_json::from_slice(&list_after.stdout).unwrap();
    assert!(after_v["items"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn node_put_and_edge_put_do_not_loop_on_internal_bookkeeping() {
    let store: Arc<dyn StoreBackend> = impromptu_store::in_memory_store().as_hooked_backend();
    let seen = Arc::new(Mutex::new(Vec::<(String, CallableKind)>::new()));
    let seen_c = Arc::clone(&seen);
    let dispatcher = FnDispatcher::new(move |req, _cancel| {
        let seen = Arc::clone(&seen_c);
        Box::pin(async move {
            let id = req.context.origin_automation_id.clone().unwrap();
            seen.lock().unwrap().push((id, req.callable.kind()));
            Ok(ok_result(
                &req,
                "when",
                json!({ "fire": false, "reason": "no" }),
            ))
        })
    });
    let rt = Arc::new(
        CronRuntime::with_store(Vec::new(), 5, Arc::clone(&store))
            .unwrap()
            .with_callable_dispatcher(dispatcher),
    );
    let caller = Caller::new("agent:writer");

    // Seed destination node and rules before starting the daemon so init head_seq skips setup.
    store
        .commit_as(
            &caller,
            &[],
            &[CommitOp::PutNode {
                id: Some("doc:dst".into()),
                tags: vec!["note".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "title": "dst" }),
            }],
        )
        .unwrap();

    let tools = tool_map(&rt);
    for (id, event_kind) in [
        ("watch-node-a", "node.put"),
        ("watch-node-b", "node.put"),
        ("watch-edge", "edge.put"),
    ] {
        call_tool(
            &tools,
            TOOL_AUTOMATION_CREATE,
            json!({
                "id": id,
                "title": id,
                "source": { "kind": "store_event", "event_kind": event_kind },
                "when": { "kind": "agent", "prompt": "check" },
                "do": { "kind": "program", "code": "return 1;" },
                "guardrails": { "ignore_self_runs": true }
            }),
            None,
        )
        .await
        .unwrap();
    }

    let stop = CancellationToken::new();
    let daemon = tokio::spawn(Arc::clone(&rt).run_automation_daemon(stop.clone()));
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Emit exactly 1 user node.put and 1 user edge.put.
    store
        .commit_as(
            &caller,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("doc:src".into()),
                    tags: vec!["note".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "title": "src" }),
                },
                CommitOp::PutEdge {
                    actor: OMITTED_ACTOR.into(),
                    src: "doc:src".into(),
                    dst: Handle::Node("doc:dst".into()),
                    kind: Some("relates_to".into()),
                },
            ],
        )
        .unwrap();

    wait_until("all three rules record initial skipped run", || {
        ["watch-node-a", "watch-node-b", "watch-edge"]
            .iter()
            .all(|id| {
                !store_list_automation_runs(store.as_ref(), None, id, Some(10))
                    .unwrap()
                    .is_empty()
            })
    })
    .await;

    // Allow any lease:cron:*, automation_run:*, or automation.run bookkeeping events to drain.
    tokio::time::sleep(Duration::from_millis(250)).await;
    for id in ["watch-node-a", "watch-node-b", "watch-edge"] {
        let runs = store_list_automation_runs(store.as_ref(), None, id, Some(20)).unwrap();
        assert_eq!(runs.len(), 1, "rule {id} looped on bookkeeping events");
        assert_eq!(runs[0].when_decision, WhenDecision::Skipped);
        assert_eq!(runs[0].do_status, CallStatus::Skipped);
    }
    let calls = seen.lock().unwrap().clone();
    assert_eq!(calls.len(), 3, "unexpected extra dispatches: {calls:?}");
    assert!(calls.iter().all(|(_, k)| *k == CallableKind::Agent));

    // Once the daemon exits and drops signal_rx, signal ingest reports accepted = false.
    stop.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(5), daemon)
        .await
        .unwrap();
    let after_stop = rt
        .ingest_signal_req(
            SignalIngestReq {
                payload: Some(json!({
                    "source_kind": "webhook",
                    "provider": "github",
                    "event": "issues"
                })),
                ..Default::default()
            },
            1_700_000_000_000,
        )
        .unwrap();
    assert!(!after_stop.accepted);
}

#[tokio::test]
async fn run_now_self_call_no_deadlock_and_scoped_caller_bounds() {
    // Strict node ID parsing rejects empty or untrimmed tenant/id segments.
    assert_eq!(parse_automation_node_id("automation::foo"), None);
    assert_eq!(parse_automation_node_id("automation: default:foo"), None);
    assert_eq!(parse_automation_node_id("automation:default: foo"), None);
    assert_eq!(parse_automation_node_id("automation:default:"), None);
    assert_eq!(
        parse_automation_node_id("automation:default:foo"),
        Some(("default".to_string(), "foo".to_string()))
    );

    let store: Arc<dyn StoreBackend> = impromptu_store::in_memory_store().as_hooked_backend();
    let clock = Arc::new(AtomicI64::new(1_700_000_000_000));
    let clk = Arc::clone(&clock);
    let tools_slot: Arc<Mutex<Option<BTreeMap<String, Func>>>> = Arc::new(Mutex::new(None));
    let tools_slot_c = Arc::clone(&tools_slot);
    let observed = Arc::new(Mutex::new(Vec::<(String, CallContext, Vec<String>)>::new()));
    let observed_c = Arc::clone(&observed);
    let backoff_step = Arc::new(AtomicUsize::new(0));
    let backoff_step_c = Arc::clone(&backoff_step);

    let dispatcher = FnDispatcher::new(move |req, _cancel| {
        let tools_slot = Arc::clone(&tools_slot_c);
        let observed = Arc::clone(&observed_c);
        let backoff_step = Arc::clone(&backoff_step_c);
        Box::pin(async move {
            let id = req.context.origin_automation_id.clone().unwrap();
            observed
                .lock()
                .unwrap()
                .push((id.clone(), req.context.clone(), req.origin_chain.clone()));
            match id.as_str() {
                "self-a" => {
                    let tools = tools_slot.lock().unwrap().clone().unwrap();
                    let mut ctx = Context::default();
                    attach_trusted_call_context(&mut ctx, &req.run_id, req.context.clone())
                        .unwrap();
                    let nested = tokio::time::timeout(
                        Duration::from_secs(2),
                        call_tool(
                            &tools,
                            TOOL_AUTOMATION_RUN_NOW,
                            json!({ "id": "self-a", "skip_when": true }),
                            Some(Arc::new(ctx)),
                        ),
                    )
                    .await
                    .expect("recursive self run_now must not deadlock on node_lock")
                    .unwrap();
                    let nested_res: AutomationRunNowRes = serde_json::from_value(nested).unwrap();
                    assert_eq!(nested_res.run.when_decision, WhenDecision::SkippedSelfRun);
                    assert_eq!(nested_res.run.do_status, CallStatus::Skipped);
                    Ok(ok_result(&req, "do", json!({ "self_skipped": true })))
                }
                "backoff-d" => {
                    let step = backoff_step.fetch_add(1, Ordering::SeqCst);
                    if step == 0 {
                        Ok(ok_result(
                            &req,
                            "when",
                            json!({ "fire": false, "reason": "wait", "next_check_after_s": 300 }),
                        ))
                    } else {
                        Ok(ok_result(
                            &req,
                            "when",
                            json!({ "fire": false, "reason": "manual check" }),
                        ))
                    }
                }
                _ => Ok(ok_result(&req, "do", json!({ "ok": id }))),
            }
        })
    });
    let rt = Arc::new(
        CronRuntime::with_store(Vec::new(), 5, Arc::clone(&store))
            .unwrap()
            .with_callable_dispatcher(dispatcher)
            .with_automation_clock(Arc::new(move || clk.load(Ordering::SeqCst))),
    );
    let tools = tool_map(&rt);
    *tools_slot.lock().unwrap() = Some(tools.clone());

    for spec in [
        json!({
            "id": "self-a",
            "title": "Self caller",
            "source": { "kind": "manual" },
            "allowed_tools": ["automation.run_now", "read_file"],
            "timeout_s": 30,
            "guardrails": { "ignore_self_runs": true, "max_depth": 2 },
            "when": { "kind": "program", "code": "return { fire: true, reason: 'go' };" },
            "do": {
                "kind": "program",
                "code": "return 1;",
                "allowed_tools": ["automation.run_now"]
            }
        }),
        json!({
            "id": "priv-b",
            "title": "Privileged rule",
            "source": { "kind": "manual" },
            "allowed_tools": ["shell_exec"],
            "timeout_s": 60,
            "guardrails": { "max_depth": 4 },
            "when": { "kind": "program", "code": "return { fire: true, reason: 'go' };" },
            "do": { "kind": "program", "code": "return 1;", "allowed_tools": ["shell_exec"] }
        }),
        json!({
            "id": "narrow-c",
            "title": "Narrow rule",
            "source": { "kind": "manual" },
            "allowed_tools": ["read_file"],
            "timeout_s": 60,
            "guardrails": { "max_depth": 4 },
            "budget": {
                "tokens": 200,
                "cost_micros": 0,
                "steps": 5,
                "agents": 2,
                "global_repairs": 0,
                "deadline_ms": 1_700_000_060_000_i64,
                "max_depth": 4
            },
            "when": { "kind": "program", "code": "return { fire: true, reason: 'go' };" },
            "do": { "kind": "program", "code": "return 1;", "allowed_tools": ["read_file"] }
        }),
        json!({
            "id": "backoff-d",
            "title": "Backoff rule",
            "source": { "kind": "cron", "expr": "* * * * *" },
            "when": { "kind": "agent", "prompt": "check" },
            "do": { "kind": "program", "code": "return 1;" }
        }),
    ] {
        call_tool(&tools, TOOL_AUTOMATION_CREATE, spec, None)
            .await
            .unwrap();
    }

    // (a) Recursive self run_now returns skipped_self_run immediately without deadlocking.
    let self_res: AutomationRunNowRes = serde_json::from_value(
        call_tool(
            &tools,
            TOOL_AUTOMATION_RUN_NOW,
            json!({ "id": "self-a", "skip_when": true }),
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(self_res.run.do_status, CallStatus::Succeeded);
    assert_eq!(self_res.run.do_output, Some(json!({ "self_skipped": true })));

    // (b1) Scoped caller at remaining_depth = 0 fails closed.
    let mut depth0 = CallContext::root("trace-d0");
    depth0.remaining_depth = 0;
    depth0.allowed_tools = BTreeSet::from(["automation.run_now".into(), "read_file".into()]);
    let mut ctx_d0 = Context::default();
    attach_trusted_call_context(&mut ctx_d0, "run-d0", depth0).unwrap();
    let err_d0 = call_tool(
        &tools,
        TOOL_AUTOMATION_RUN_NOW,
        json!({ "id": "narrow-c", "skip_when": true }),
        Some(Arc::new(ctx_d0)),
    )
    .await
    .unwrap_err();
    assert!(err_d0.contains("depth_limit_exceeded"), "{err_d0}");

    // (b2) Scoped caller cannot escalate into a rule whose allowed_tools exceed its ceiling.
    let mut esc = CallContext::root("trace-esc");
    esc.remaining_depth = 2;
    esc.allowed_tools = BTreeSet::from(["automation.run_now".into()]);
    let mut ctx_esc = Context::default();
    attach_trusted_call_context(&mut ctx_esc, "run-esc", esc).unwrap();
    let err_esc = call_tool(
        &tools,
        TOOL_AUTOMATION_RUN_NOW,
        json!({ "id": "priv-b", "skip_when": true }),
        Some(Arc::new(ctx_esc)),
    )
    .await
    .unwrap_err();
    assert!(
        err_esc.contains("allowed_tools escalation denied") && err_esc.contains("shell_exec"),
        "{err_esc}"
    );
    let priv_after = rt
        .get_automation(AutomationGetReq {
            store: None,
            tenant_id: None,
            id: "priv-b".into(),
            include_runs: Some(true),
            runs_limit: Some(5),
        })
        .unwrap();
    assert_eq!(priv_after.automation.consecutive_failures, 0);
    assert!(priv_after.runs.unwrap().is_empty());

    // (b3) In-scope nested caller tightens depth (d - 1), timeout_s, budget.max_depth, and
    // preserves origin_automation_id in origin_chain.
    let mut scoped = CallContext::root("trace-ok");
    scoped.remaining_depth = 2;
    scoped.timeout_s = 12;
    scoped.origin_automation_id = Some("self-a".into());
    scoped.allowed_tools = BTreeSet::from(["automation.run_now".into(), "read_file".into()]);
    let mut ctx_ok = Context::default();
    attach_trusted_call_context(&mut ctx_ok, "run-ok", scoped).unwrap();
    let ok_res: AutomationRunNowRes = serde_json::from_value(
        call_tool(
            &tools,
            TOOL_AUTOMATION_RUN_NOW,
            json!({ "id": "narrow-c", "skip_when": true }),
            Some(Arc::new(ctx_ok)),
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(ok_res.run.do_status, CallStatus::Succeeded);

    // (b4) Top-level Chat turn without trusted call_context keeps rule's full depth/timeout.
    let top_res: AutomationRunNowRes = serde_json::from_value(
        call_tool(
            &tools,
            TOOL_AUTOMATION_RUN_NOW,
            json!({ "id": "priv-b", "skip_when": true }),
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(top_res.run.do_status, CallStatus::Succeeded);

    {
        let obs = observed.lock().unwrap();
        let (_, narrow_ctx, narrow_chain) = obs.iter().find(|(id, _, _)| id == "narrow-c").unwrap();
        assert_eq!(narrow_ctx.remaining_depth, 1);
        assert_eq!(narrow_ctx.timeout_s, 12);
        assert_eq!(narrow_ctx.budget.unwrap().max_depth, 1);
        assert_eq!(narrow_ctx.allowed_tools, BTreeSet::from(["read_file".into()]));
        assert_eq!(narrow_chain, &vec!["self-a".to_string(), "narrow-c".to_string()]);

        let (_, priv_ctx, _) = obs.iter().find(|(id, _, _)| id == "priv-b").unwrap();
        assert_eq!(priv_ctx.remaining_depth, 4);
        assert_eq!(priv_ctx.timeout_s, 60);
    }

    // Manual run_now returning { fire: false } without next_check_after_s preserves backoff.
    let t0 = clock.load(Ordering::SeqCst);
    rt.dispatch_cron_tick_at("default", "backoff-d", t0 as u64, t0, CancellationToken::new())
        .await
        .unwrap();
    let before_backoff = rt
        .get_automation(AutomationGetReq {
            store: None,
            tenant_id: None,
            id: "backoff-d".into(),
            include_runs: None,
            runs_limit: Some(5),
        })
        .unwrap()
        .automation
        .next_check_at_ms;
    assert!(before_backoff.is_some());
    call_tool(
        &tools,
        TOOL_AUTOMATION_RUN_NOW,
        json!({ "id": "backoff-d" }),
        None,
    )
    .await
    .unwrap();
    let after_backoff = rt
        .get_automation(AutomationGetReq {
            store: None,
            tenant_id: None,
            id: "backoff-d".into(),
            include_runs: None,
            runs_limit: Some(5),
        })
        .unwrap()
        .automation
        .next_check_at_ms;
    assert_eq!(after_backoff, before_backoff);
}

#[tokio::test]
async fn conversation_source_crud_cli_non_polling_and_guardrails() {
    use impromptu_core::state::StoreEvent;
    use impromptu_automations::automation::{
        matches_git_commit, matches_store_event, matches_webhook, AutomationSourceKind,
        MAX_CONVERSATION_HINT_CHARS,
    };

    let store: Arc<dyn StoreBackend> = impromptu_store::in_memory_store().as_hooked_backend();
    let t0 = 1_700_000_000_000_i64;
    let clock = Arc::new(AtomicI64::new(t0));
    let clk = Arc::clone(&clock);
    let dispatcher = always_fire_dispatcher();
    let rt = Arc::new(
        CronRuntime::with_store(Vec::new(), 60, Arc::clone(&store))
            .unwrap()
            .with_callable_dispatcher(Arc::clone(&dispatcher) as _)
            .with_automation_tool_ceiling(BTreeSet::from(["read_file".to_string()]))
            .with_automation_clock(Arc::new(move || clk.load(Ordering::SeqCst))),
    );
    let tools = tool_map(&rt);

    // 1. Validation: blank hint, blank channel, oversized hint, unknown field rejected.
    for bad_source in [
        json!({ "kind": "conversation", "hint": "   " }),
        json!({ "kind": "conversation", "channel": "   " }),
        json!({ "kind": "conversation", "channel": "#" }),
        json!({ "kind": "conversation", "channel": "channel:" }),
        json!({ "kind": "conversation", "hint": "x".repeat(MAX_CONVERSATION_HINT_CHARS + 1) }),
        json!({ "kind": "conversation", "extra": true }),
    ] {
        let err = call_tool(
            &tools,
            TOOL_AUTOMATION_CREATE,
            json!({
                "id": "bad-conv",
                "title": "Bad",
                "source": bad_source,
                "when": { "kind": "program", "code": "WHEN" },
                "do": { "kind": "program", "code": "return 1;" }
            }),
            None,
        )
        .await;
        assert!(err.is_err(), "expected rejection for {bad_source}");
    }

    // 2. Full CRUD via `automation.*` tools + `source:conversation` tag.
    let created: AutomationVersionedRes = serde_json::from_value(
        call_tool(
            &tools,
            TOOL_AUTOMATION_CREATE,
            json!({
                "id": "conv-ui",
                "title": "Capture UI shots",
                "source": {
                    "kind": "conversation",
                    "hint": "  When discussing a UI change  ",
                    "channel": "  design  "
                },
                "when": { "kind": "agent", "prompt": "WHEN: verify UI topic" },
                "do": { "kind": "program", "code": "return input;" },
                "guardrails": {
                    "cooldown_s": 60,
                    "max_fires_per_hour": 2,
                    "dedup_key": "key"
                }
            }),
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        created.automation.source,
        AutomationSource::Conversation {
            hint: Some("When discussing a UI change".into()),
            channel: Some("design".into()),
        }
    );
    let raw_node = store
        .node_get(&automation_node_id("default", "conv-ui"))
        .unwrap()
        .unwrap();
    assert!(raw_node.has_tag("source:conversation"));
    assert!(raw_node.has_tag("status:enabled"));

    let listed: AutomationListRes = serde_json::from_value(
        call_tool(
            &tools,
            TOOL_AUTOMATION_LIST,
            json!({ "source_kind": "conversation", "status": "enabled" }),
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(listed.items.len(), 1);
    assert_eq!(listed.items[0].automation.id, "conv-ui");

    // 3. Never cron-polled or event-dispatched.
    let src = &created.automation.source;
    let ev = StoreEvent {
        seq: 1,
        kind: EVENT_STORE_EMIT.into(),
        actor: "lead".into(),
        target: "channel:design".into(),
        payload: json!({ "channel": "design", "topic": "ui" }),
        created_at: t0,
        client_op_id: None,
    };
    assert!(!matches_store_event(src, &ev));
    assert!(!matches_git_commit(src, "org/repo", Some("main"), &[]));
    assert!(!matches_webhook(src, "github", Some("push")));
    assert_eq!(
        rt.dispatch_cron_tick_at("default", "conv-ui", t0 as u64, t0, CancellationToken::new())
            .await
            .unwrap(),
        DispatchOutcome::Gated(GateReason::SourceMismatch)
    );
    let sig_err = rt.ingest_signal_req(
        SignalIngestReq {
            trigger_id: Some(automation_node_id("default", "conv-ui")),
            payload: Some(json!({ "source_kind": "conversation" })),
            ..Default::default()
        },
        t0 as u64,
    );
    assert!(sig_err.is_err(), "signal_ingest must reject conversation automation");

    // Flipping a cron rule to conversation gates stale cron ticks with SourceMismatch.
    call_tool(
        &tools,
        TOOL_AUTOMATION_CREATE,
        json!({
            "id": "flip-me",
            "title": "Flip rule",
            "source": { "kind": "cron", "expr": "* * * * *" },
            "when": { "kind": "program", "code": "WHEN" },
            "do": { "kind": "program", "code": "return 1;" }
        }),
        None,
    )
    .await
    .unwrap();
    call_tool(
        &tools,
        TOOL_AUTOMATION_UPDATE,
        json!({
            "id": "flip-me",
            "source": { "kind": "conversation", "hint": "Now conversational" }
        }),
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        rt.dispatch_cron_tick_at("default", "flip-me", t0 as u64, t0, CancellationToken::new())
            .await
            .unwrap(),
        DispatchOutcome::Gated(GateReason::SourceMismatch)
    );

    // 4. In-turn `automation.run_now` records `source_kind: conversation` and enforces
    //    cooldown, dedup_key, max_fires_per_hour, and enabled; CLI/UI keeps manual override.
    let r1: AutomationRunNowRes = serde_json::from_value(
        call_tool(
            &tools,
            TOOL_AUTOMATION_RUN_NOW,
            json!({ "id": "conv-ui", "event": { "key": "k1" } }),
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(r1.run.source_kind, AutomationSourceKind::Conversation);
    assert_eq!(r1.run.when_decision, WhenDecision::Fired);
    assert_eq!(r1.run.do_status, CallStatus::Succeeded);

    // Within 60s cooldown -> gated.
    clock.store(t0 + 10_000, Ordering::SeqCst);
    let cd_err = call_tool(
        &tools,
        TOOL_AUTOMATION_RUN_NOW,
        json!({ "id": "conv-ui", "event": { "key": "k2" } }),
        None,
    )
    .await
    .unwrap_err();
    assert!(cd_err.contains("Cooldown"), "expected Cooldown, got: {cd_err}");

    // Past cooldown, duplicate dedup_key -> gated.
    clock.store(t0 + 61_000, Ordering::SeqCst);
    let dup_err = call_tool(
        &tools,
        TOOL_AUTOMATION_RUN_NOW,
        json!({ "id": "conv-ui", "event": { "key": "k1" } }),
        None,
    )
    .await
    .unwrap_err();
    assert!(dup_err.contains("Duplicate"), "expected Duplicate, got: {dup_err}");

    // Fresh key succeeds (2nd fire in hour).
    let r2: AutomationRunNowRes = serde_json::from_value(
        call_tool(
            &tools,
            TOOL_AUTOMATION_RUN_NOW,
            json!({ "id": "conv-ui", "event": { "key": "k2" } }),
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(r2.run.source_kind, AutomationSourceKind::Conversation);

    // 3rd fire within the hour -> RateLimited.
    clock.store(t0 + 125_000, Ordering::SeqCst);
    let rl_err = call_tool(
        &tools,
        TOOL_AUTOMATION_RUN_NOW,
        json!({ "id": "conv-ui", "event": { "key": "k3" } }),
        None,
    )
    .await
    .unwrap_err();
    assert!(rl_err.contains("RateLimited"), "expected RateLimited, got: {rl_err}");

    // Pause blocks in-turn `automation.run_now`, while manual CLI/UI `run_now` still runs.
    let paused: AutomationVersionedRes = serde_json::from_value(
        call_tool(&tools, TOOL_AUTOMATION_PAUSE, json!({ "id": "conv-ui" }), None)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(!paused.automation.enabled);
    let dis_err = call_tool(
        &tools,
        TOOL_AUTOMATION_RUN_NOW,
        json!({ "id": "conv-ui", "event": { "key": "k4" } }),
        None,
    )
    .await
    .unwrap_err();
    assert!(dis_err.contains("Disabled"), "expected Disabled, got: {dis_err}");

    let manual_res = rt
        .run_automation_now(
            AutomationRunNowReq {
                store: None,
                tenant_id: None,
                id: "conv-ui".into(),
                event: Some(json!({ "key": "manual-override" })),
                skip_when: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(manual_res.run.source_kind, AutomationSourceKind::Manual);
    assert_eq!(manual_res.run.do_status, CallStatus::Succeeded);

    // Resume, update (bare conversation), and delete via tools.
    let resumed: AutomationVersionedRes = serde_json::from_value(
        call_tool(&tools, TOOL_AUTOMATION_RESUME, json!({ "id": "conv-ui" }), None)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(resumed.automation.enabled);
    let updated: AutomationVersionedRes = serde_json::from_value(
        call_tool(
            &tools,
            TOOL_AUTOMATION_UPDATE,
            json!({
                "id": "conv-ui",
                "expected_version": resumed.version,
                "source": { "kind": "conversation" }
            }),
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        updated.automation.source,
        AutomationSource::Conversation {
            hint: None,
            channel: None,
        }
    );
    let deleted: AutomationDeleteRes = serde_json::from_value(
        call_tool(&tools, TOOL_AUTOMATION_DELETE, json!({ "id": "conv-ui" }), None)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(deleted.deleted);

    // 5. Full CLI round-trip (help, create, list --source conversation, update, pause, resume,
    //    run-now, runs, delete --yes).
    let tmp = tempfile::tempdir().unwrap();
    let rule_path = tmp.path().join("conv.json");
    std::fs::write(
        &rule_path,
        serde_json::to_string(&json!({
            "id": "cli-conv",
            "title": "CLI perf check",
            "source": { "kind": "conversation", "hint": "When citing a speedup", "channel": "perf" },
            "when": { "kind": "program", "code": "WHEN" },
            "do": { "kind": "program", "code": "return { ok: true };" }
        }))
        .unwrap(),
    )
    .unwrap();
    let patch_path = tmp.path().join("patch.json");
    std::fs::write(
        &patch_path,
        serde_json::to_string(&json!({
            "source": { "kind": "conversation", "hint": "When citing any benchmark" }
        }))
        .unwrap(),
    )
    .unwrap();
    let cli = |args: &[&str]| {
        let owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
        let rt_c = Arc::clone(&rt);
        async move { run_automation_cli_with_runtime(&owned, &rt_c).await }
    };
    let help = cli(&["--help"]).await.unwrap();
    assert!(help.contains("conversation"));
    let rule_s = rule_path.to_string_lossy().into_owned();
    let patch_s = patch_path.to_string_lossy().into_owned();
    assert!(cli(&["create", "--file", &rule_s]).await.unwrap().contains("cli-conv"));
    let list_out = cli(&["list", "--source", "conversation"]).await.unwrap();
    assert!(list_out.contains("cli-conv\tenabled\tconversation\t"));
    assert!(cli(&["update", "cli-conv", "--file", &patch_s]).await.unwrap().contains("cli-conv"));
    assert!(cli(&["pause", "cli-conv"]).await.unwrap().contains("cli-conv"));
    assert!(cli(&["resume", "cli-conv"]).await.unwrap().contains("cli-conv"));
    let run_out = cli(&["run-now", "cli-conv", "--event", r#"{"metric":"p99"}"#, "--json"])
        .await
        .unwrap();
    assert!(run_out.contains("\"succeeded\""));
    assert!(cli(&["runs", "cli-conv"]).await.unwrap().contains("when=fired"));
    assert!(cli(&["delete", "cli-conv", "--yes"]).await.unwrap().contains("cli-conv"));
    assert!(!cli(&["list", "--source", "conversation"]).await.unwrap().contains("cli-conv"));
}

struct ScriptedTurnModel {
    requests: Mutex<Vec<Vec<impromptu_turn::Message>>>,
    replies: Mutex<std::collections::VecDeque<impromptu_turn::ModelReply>>,
}

impl impromptu_turn::Model for ScriptedTurnModel {
    fn complete<'life0, 'life1, 'life2, 'life3, 'async_trait>(
        &'life0 self,
        msgs: &'life1 [impromptu_turn::Message],
        _tools: &'life2 [Value],
        _sink: impromptu_turn::ChunkSink<'life3>,
    ) -> RefFut<'async_trait, Result<impromptu_turn::ModelReply, String>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        'life3: 'async_trait,
        Self: 'async_trait,
    {
        self.requests.lock().unwrap().push(msgs.to_vec());
        let next = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| "script exhausted".to_string());
        Box::pin(async move { next })
    }
}

#[tokio::test]
async fn conversation_automation_live_turn_run_now_one_shot_disappears_next_turn() {
    use impromptu_automations::automation::AutomationSourceKind;
    use impromptu_turn::{
        ContextToolExt, ContextTurnExt, ModelReply, ToolCall, Turn,
        CONVERSATION_AUTOMATIONS_HEADER,
    };

    let mem_store = impromptu_store::in_memory_store();
    let store: Arc<dyn StoreBackend> = mem_store.as_hooked_backend();
    let dispatcher = always_fire_dispatcher();
    let rt = Arc::new(
        CronRuntime::with_store(Vec::new(), 60, Arc::clone(&store))
            .unwrap()
            .with_callable_dispatcher(Arc::clone(&dispatcher) as _),
    );
    let tools = tool_map(&rt);

    // One-shot rule in #design, persistent global rule, and unrelated #ops rule.
    call_tool(
        &tools,
        TOOL_AUTOMATION_CREATE,
        json!({
            "id": "auto-ui-once",
            "title": "Capture UI screenshots",
            "source": {
                "kind": "conversation",
                "hint": "When discussing a UI change",
                "channel": "design"
            },
            "when": { "kind": "agent", "prompt": "WHEN: UI change mentioned" },
            "do": { "kind": "program", "code": "return { captured: true };" },
            "guardrails": { "one_shot": true }
        }),
        None,
    )
    .await
    .unwrap();
    call_tool(
        &tools,
        TOOL_AUTOMATION_CREATE,
        json!({
            "id": "auto-perf-keep",
            "title": "Verify perf claim",
            "source": { "kind": "conversation", "hint": "When citing a benchmark" },
            "when": { "kind": "program", "code": "WHEN" },
            "do": { "kind": "program", "code": "return { verified: true };" }
        }),
        None,
    )
    .await
    .unwrap();
    call_tool(
        &tools,
        TOOL_AUTOMATION_CREATE,
        json!({
            "id": "auto-ops-hidden",
            "title": "Ops only",
            "source": { "kind": "conversation", "hint": "On release", "channel": "ops" },
            "when": { "kind": "program", "code": "WHEN" },
            "do": { "kind": "program", "code": "return 1;" }
        }),
        None,
    )
    .await
    .unwrap();

    let model = Arc::new(ScriptedTurnModel {
        requests: Mutex::new(Vec::new()),
        replies: Mutex::new(std::collections::VecDeque::from([
            // Turn 1, step 1: invoke `automation.run_now` mid-conversation.
            ModelReply {
                calls: vec![ToolCall {
                    id: "tc-1".into(),
                    name: TOOL_AUTOMATION_RUN_NOW.into(),
                    args: json!({
                        "id": "auto-ui-once",
                        "event": { "topic": "button spacing", "channel": "design" }
                    }),
                    signature: None,
                }],
                ..Default::default()
            },
            // Turn 1, step 2: finish reply after tool result.
            ModelReply {
                text: "Captured screenshots.".into(),
                ..Default::default()
            },
            // Turn 2, step 1: reply on follow-up turn.
            ModelReply {
                text: "Looks good.".into(),
                ..Default::default()
            },
        ])),
    });

    let mut ctx = Context::with_model(Arc::clone(&model) as _);
    Turn::default().register(&mut ctx);
    ctx.set_system_prompt("You are a helpful assistant.");
    // Register via `StoreRouter::register` to exercise the live `PluginStoreHost` path.
    impromptu_store::StoreRouter::new(mem_store, Caller::new("lead")).register(&mut ctx);
    for func in automation_tool_funcs(Arc::clone(&rt)) {
        ctx.tool(func);
    }

    let done = Arc::new(AtomicUsize::new(0));
    let notify = Arc::new(tokio::sync::Notify::new());
    let (dc, dn) = (Arc::clone(&done), Arc::clone(&notify));
    ctx.on("track-done", ["turn.done"], move |_, _| {
        dc.fetch_add(1, Ordering::Release);
        dn.notify_one();
        async { Ok(impromptu_core::Output::default()) }
    });
    ctx.source(move |sink, _| {
        let (done, notify) = (Arc::clone(&done), Arc::clone(&notify));
        async move {
            sink.push(Event::new(
                "external",
                json!({ "source": "u", "text": "Let us adjust the button UI", "channel": "design" }),
            ));
            while done.load(Ordering::Acquire) < 1 {
                notify.notified().await;
            }
            sink.push(Event::new(
                "external",
                json!({ "source": "u", "text": "Follow-up UI tweak", "channel": "design" }),
            ));
            while done.load(Ordering::Acquire) < 2 {
                notify.notified().await;
            }
            sink.push(Event::new("shutdown", Value::Null));
        }
    });

    tokio::time::timeout(Duration::from_secs(10), ctx.run())
        .await
        .unwrap()
        .unwrap();

    // Verify `when` + `do` ran, `AutomationRun` + `automation.run` Edge persisted, and
    // `one_shot` auto-disabled the rule.
    let runs = store_list_automation_runs(store.as_ref(), None, "auto-ui-once", Some(10)).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].source_kind, AutomationSourceKind::Conversation);
    assert_eq!(runs[0].when_decision, WhenDecision::Fired);
    assert_eq!(runs[0].do_status, CallStatus::Succeeded);
    assert_eq!(runs[0].do_output, Some(json!({ "done": true })));
    assert_eq!(
        runs[0].trigger_payload,
        json!({ "topic": "button spacing", "channel": "design" })
    );
    assert!(runs[0].disabled_after_run);

    let auto_nid = automation_node_id("default", "auto-ui-once");
    let edges = store
        .edge_list_kind(Some(&auto_nid), None, Some(AutomationRunEdge::KIND))
        .unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(
        edges[0].dst,
        format!("node:{}", automation_run_node_id("auto-ui-once", &runs[0].run_id))
    );

    let after_node = store.node_get(&auto_nid).unwrap().unwrap();
    assert!(after_node.has_tag("status:paused"));
    assert!(!after_node.has_tag("status:enabled"));
    assert_eq!(after_node.body["enabled"], json!(false));

    // Turn 1 saw `auto-ui-once` + `auto-perf-keep` (not `auto-ops-hidden`);
    // Turn 2 immediately omits `auto-ui-once` while retaining `auto-perf-keep`.
    let reqs = model.requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 3);
    let t1_sys = &reqs[0][0].content;
    assert!(t1_sys.contains(CONVERSATION_AUTOMATIONS_HEADER), "{t1_sys}");
    assert!(
        t1_sys.contains("- auto-ui-once: Capture UI screenshots — Trigger: When discussing a UI change"),
        "{t1_sys}"
    );
    assert!(t1_sys.contains("- auto-perf-keep: Verify perf claim — Trigger: When citing a benchmark"));
    assert!(!t1_sys.contains("auto-ops-hidden"));

    let t2_sys = &reqs[2][0].content;
    assert!(t2_sys.contains(CONVERSATION_AUTOMATIONS_HEADER), "{t2_sys}");
    assert!(!t2_sys.contains("auto-ui-once"), "one_shot rule must disappear on next turn: {t2_sys}");
    assert!(t2_sys.contains("auto-perf-keep"));
}

#[test]
fn v2_package_manifest_and_ui_slot_validate_and_match_plugin_toml() {
    use impromptu_core::pkg::{
        parse_package_manifest_str, validate_package_manifest, validate_provides_backing,
        validate_slot_submanifest, ProvidesBackingContext, SlotKind, TrustRing,
        MAX_PROTOCOL_INSTRUCTIONS_BYTES,
    };

    let raw_pkg = include_str!("../package.toml");
    let raw_plugin = include_str!("../plugin.toml");
    let raw_ui = include_str!("../ui/plugin.toml");
    let raw_proto = include_str!("../protocol/PROTOCOL.md");
    let raw_auto_schema = include_str!("../state/schemas/automation.schema.json");
    let raw_run_schema = include_str!("../state/schemas/automation_run.schema.json");

    let pkg = parse_package_manifest_str(raw_pkg).expect("parse package.toml");
    assert_eq!(pkg.schema_version, 2);
    assert_eq!(pkg.name, "automations");
    assert_eq!(pkg.namespace, "automations");
    assert_eq!(pkg.default_enabled, Some(true));
    validate_package_manifest(&pkg, TrustRing::Ring1a, &[], false)
        .expect("validate package.toml as Ring1a");

    let ui_sub = validate_slot_submanifest(&pkg, SlotKind::Ui, None, None, TrustRing::Ring1a, raw_ui)
        .expect("validate ui/plugin.toml slot sub-manifest");
    assert_eq!(ui_sub.name.as_deref(), Some("automations"));

    let root_tbl: toml::Value = toml::from_str(raw_plugin).expect("parse plugin.toml");
    let ui_tbl: toml::Value = toml::from_str(raw_ui).expect("parse ui/plugin.toml");
    assert_eq!(
        root_tbl.get("ui"),
        ui_tbl.get("ui"),
        "plugin.toml [ui] and ui/plugin.toml [ui] must stay in lockstep"
    );

    assert!(!raw_proto.trim().is_empty());
    assert!(raw_proto.len() <= MAX_PROTOCOL_INSTRUCTIONS_BYTES);
    let _: Value = serde_json::from_str(raw_auto_schema).expect("valid automation.schema.json");
    let _: Value = serde_json::from_str(raw_run_schema).expect("valid automation_run.schema.json");

    let backing = ProvidesBackingContext {
        package_name: pkg.name.clone(),
        namespace: pkg.namespace.clone(),
        is_ring1a_builtin: true,
        declared_contracts: std::collections::BTreeMap::new(),
        has_protocol_slot: pkg.slots.protocol.is_some(),
        effective_protocol_major: pkg.effective_protocol_version().expect("protocol version"),
        has_state_schemas_or_overlay: pkg.slots.state.iter().any(|s| !s.schemas.is_empty()),
    };
    let provided = validate_provides_backing(&pkg.provides, &backing).expect("provides backing");
    let provided_strs: Vec<String> = provided.iter().map(|c| c.canonical()).collect();
    assert_eq!(
        provided_strs,
        vec![
            "protocol:automations@1",
            "schema:automations.automation@1",
            "schema:automations.run@1",
        ]
    );
}
