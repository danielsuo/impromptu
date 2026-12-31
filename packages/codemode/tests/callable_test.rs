//! Behavioral unit and integration tests for recursive `Callable = Program | Agent`,
//! bounded `await agent.invoke(...)`, `WhenVerdict`, and OOP `trusted["call_context"]`
//! propagation (`specs/automations.md` §§2–3).

use impromptu_codemode::{
    attach_trusted_call_context, narrow_allowed_tools, run_tool_execute,
    run_tool_execute_with_callable, settle_child_budget, validate_output_schema,
    when_verdict_schema, AgentInvokeOutput, AgentInvokeRequest, AgentInvokeSpec, AgentInvoker,
    BoxFuture, BudgetUsage, CallContext, CallError, CallErrorCode, CallResult, CallStatus, Callable,
    CallableExecutor, CallableKind, CodeModeConfig, CodeModeError, ErrorCode, HostToolClient,
    ProgramSpec, ToolDescriptor, ToolExecuteArgs, ToolExecuteResult, TrustedCallEnvelope,
    WhenDecision, WhenDoOptions, WhenDoRequest, WhenVerdict, DEFAULT_PROGRAM_TOOL_NAME,
    MAX_CALL_ID_LEN, MAX_NEXT_CHECK_AFTER_S, MAX_OUTPUT_SCHEMA_BYTES, RPC_VERSION,
    TOOL_AGENT_INVOKE, TOOL_EXECUTE, TRUSTED_CALL_CONTEXT_KEY,
};
use impromptu_core::plugin::{
    HelloParams, HelloReply, ShutdownParams, ToolCallEnvelope, ToolCallParams, ToolCallResult,
    ToolsListParams, ToolsListResult, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
    METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
};
use impromptu_core::protocol::ScopeBudget;
use impromptu_core::rpc::{RpcError, RpcErrorCode, RpcPeer, RpcRegistry};
use impromptu_core::tool::DoorClass;
use impromptu_core::{Context, Event, Input};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::BufReader;
use tokio_util::sync::CancellationToken;

fn now_ms() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

fn tool_set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|s| (*s).to_string()).collect()
}

struct FakeTools {
    catalog: Vec<ToolDescriptor>,
    calls: Mutex<Vec<(String, Value)>>,
}

impl FakeTools {
    fn new(names: &[&str]) -> Arc<Self> {
        let catalog = names
            .iter()
            .map(|name| ToolDescriptor {
                name: (*name).to_string(),
                description: format!("fake tool {name}"),
                door: DoorClass::Read,
                tags: vec!["test".to_string()],
                plugin: Some("fake".to_string()),
                parameters: json!({ "type": "object", "properties": {} }),
            })
            .collect();
        Arc::new(Self {
            catalog,
            calls: Mutex::new(Vec::new()),
        })
    }

    fn recorded(&self) -> Vec<(String, Value)> {
        self.calls.lock().unwrap().clone()
    }
}

impl HostToolClient for FakeTools {
    fn list_tools(&self) -> BoxFuture<'_, Result<Vec<ToolDescriptor>, CodeModeError>> {
        let catalog = self.catalog.clone();
        Box::pin(async move { Ok(catalog) })
    }

    fn call_tool(&self, name: String, args: Value) -> BoxFuture<'_, Result<String, CodeModeError>> {
        self.calls.lock().unwrap().push((name.clone(), args.clone()));
        Box::pin(async move { Ok(json!({ "tool": name, "args": args }).to_string()) })
    }
}

type InvokeFn = dyn Fn(AgentInvokeRequest, CancellationToken) -> BoxFuture<'static, Result<AgentInvokeOutput, CallError>>
    + Send
    + Sync;

struct FnInvoker {
    f: Arc<InvokeFn>,
    count: AtomicUsize,
}

impl FnInvoker {
    fn new<F>(f: F) -> Arc<Self>
    where
        F: Fn(
                AgentInvokeRequest,
                CancellationToken,
            ) -> BoxFuture<'static, Result<AgentInvokeOutput, CallError>>
            + Send
            + Sync
            + 'static,
    {
        Arc::new(Self {
            f: Arc::new(f),
            count: AtomicUsize::new(0),
        })
    }

    fn calls(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }
}

impl AgentInvoker for FnInvoker {
    fn invoke(
        &self,
        req: AgentInvokeRequest,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<AgentInvokeOutput, CallError>> {
        self.count.fetch_add(1, Ordering::SeqCst);
        (self.f)(req, cancel)
    }
}

fn find_codemode_bin() -> PathBuf {
    if let Some(pb) = option_env!("CARGO_BIN_EXE_impromptu-codemode")
        .map(PathBuf::from)
        .filter(|p| p.exists())
    {
        return pb;
    }
    let exe = std::env::current_exe().ok();
    for dir in [
        exe.as_deref().and_then(Path::parent),
        exe.as_deref().and_then(Path::parent).and_then(Path::parent),
    ]
    .into_iter()
    .flatten()
    {
        let cand = dir.join("impromptu-codemode");
        if cand.exists() {
            return cand;
        }
    }
    if let Some(srcdir) = std::env::var_os("TEST_SRCDIR") {
        let mut stack = vec![PathBuf::from(srcdir)];
        while let Some(dir) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&dir) else {
                continue;
            };
            for ent in rd.flatten() {
                let p = ent.path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.file_name().and_then(|s| s.to_str()) == Some("impromptu-codemode") {
                    return p;
                }
            }
        }
    }
    panic!("could not locate compiled `impromptu-codemode` binary");
}

#[tokio::test]
async fn program_to_agent_validates_schema_and_branches_deterministically() {
    let tools = FakeTools::new(&["read_file", "post_alert", "shell_exec"]);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_c = Arc::clone(&seen);
    let invoker = FnInvoker::new(move |req, _cancel| {
        seen_c.lock().unwrap().push(req.clone());
        Box::pin(async move {
            let has_bug = req
                .spec
                .input
                .as_ref()
                .and_then(|v| v["diff"].as_str())
                .is_some_and(|s| s.contains("UIKeyboard"));
            let mut out = AgentInvokeOutput::new(if has_bug {
                json!({ "verdict": "fail", "findings": ["native keyboard observer"] })
            } else {
                json!({ "verdict": "pass", "findings": [] })
            });
            out.evidence_blobs = vec!["blob:sha256:abc".to_string()];
            Ok(out)
        })
    });

    let exec = CallableExecutor::new(CodeModeConfig::default(), tools.clone(), invoker).unwrap();
    let script = r#"
        const frozen = Object.isFrozen(agent);
        const schema = {
            type: "object",
            additionalProperties: false,
            required: ["verdict", "findings"],
            properties: {
                verdict: { type: "string", enum: ["pass", "fail"] },
                findings: { type: "array", items: { type: "string" } }
            }
        };
        const audit = await agent.invoke({
            prompt: "Audit diff for native keyboard coupling",
            input: { diff: input.diff },
            output_schema: schema,
            allowed_tools: ["read_file"],
            timeout_s: 15
        });
        if (audit.verdict === "fail") {
            const alert = call("post_alert", { findings: audit.findings });
            return { branch: "blocked", frozen, alert_tool: alert.tool, count: audit.findings.length };
        }
        return { branch: "clean", frozen, count: 0 };
    "#;

    let mut ctx = CallContext::root("trace-p2a");
    ctx.remaining_depth = 2;
    ctx.origin_automation_id = Some("auto-ios-audit".to_string());
    ctx.allowed_tools = tool_set(&["read_file", "post_alert"]);
    ctx.timeout_s = 30;

    let mut fail_prog = ProgramSpec::new(script);
    fail_prog.input = Some(json!({ "diff": "+ UIKeyboardWillShow" }));
    fail_prog.allowed_tools = tool_set(&["read_file", "post_alert"]);
    let res = exec
        .execute(&Callable::Program(fail_prog), &ctx, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(res.status, CallStatus::Succeeded);
    assert_eq!(
        res.output,
        json!({ "branch": "blocked", "frozen": true, "alert_tool": "post_alert", "count": 1 })
    );
    assert_eq!(res.evidence_blobs, vec!["blob:sha256:abc"]);
    assert_eq!(res.children.len(), 1);
    assert_eq!(res.children[0].kind, CallableKind::Agent);
    assert_eq!(res.children[0].remaining_depth, 1);
    assert_eq!(res.children[0].parent_run_id.as_deref(), Some(res.run_id.as_str()));
    assert_eq!(
        res.children[0].origin_automation_id.as_deref(),
        Some("auto-ios-audit")
    );

    let mut pass_prog = ProgramSpec::new(script);
    pass_prog.input = Some(json!({ "diff": "+ const ok = true;" }));
    pass_prog.allowed_tools = tool_set(&["read_file", "post_alert"]);
    let res2 = exec
        .execute(&Callable::Program(pass_prog), &ctx, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(res2.output, json!({ "branch": "clean", "frozen": true, "count": 0 }));
    assert_eq!(tools.recorded().len(), 1);

    {
        let reqs = seen.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[0].context.remaining_depth, 1);
        assert_eq!(reqs[0].context.timeout_s, 15);
        assert_eq!(reqs[0].context.allowed_tools, tool_set(&["read_file"]));
        assert_eq!(reqs[0].context.trace_id, "trace-p2a");
        assert_eq!(
            reqs[0].context.origin_automation_id.as_deref(),
            Some("auto-ios-audit")
        );
    }

    // Single-expression top-level `await` (without explicit `return`) also resolves cleanly.
    let expr_prog = ProgramSpec::new(
        r#"await agent.invoke({ prompt: "expr", input: { diff: "clean" } })"#,
    );
    let expr_res = exec
        .execute(&Callable::Program(expr_prog), &ctx, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(expr_res.output, json!({ "verdict": "pass", "findings": [] }));
    // Omitted allowed_tools defaults to empty (least privilege).
    assert!(seen.lock().unwrap()[2].context.allowed_tools.is_empty());
}

#[tokio::test]
async fn agent_program_agent_program_multihop_decrements_depth_3_2_1_0_and_propagates_ids() {
    let tools = FakeTools::new(&["read_file", "git_diff"]);
    let exec_slot: Arc<OnceLock<Arc<CallableExecutor>>> = Arc::new(OnceLock::new());
    let exec_slot_c = Arc::clone(&exec_slot);
    type HopRecord = (String, u32, String, Option<String>, Option<String>);
    let hops: Arc<Mutex<Vec<HopRecord>>> = Arc::new(Mutex::new(Vec::new()));
    let hops_c = Arc::clone(&hops);

    let invoker = FnInvoker::new(move |req, cancel| {
        let exec = Arc::clone(exec_slot_c.get().expect("executor initialized"));
        let hops = Arc::clone(&hops_c);
        Box::pin(async move {
            hops.lock().unwrap().push((
                req.spec.prompt.clone(),
                req.context.remaining_depth,
                req.context.trace_id.clone(),
                req.context.origin_automation_id.clone(),
                req.context.parent_run_id.clone(),
            ));
            // Dispatch nested Program through the real `impromptu_core::Func` tool seam.
            let prog_tool = exec.program_tool_func(DEFAULT_PROGRAM_TOOL_NAME);
            let mut host_ctx = Context::default();
            host_ctx.cancel = cancel;
            attach_trusted_call_context(&mut host_ctx, &req.run_id, req.context.clone())?;
            let host_ctx = Arc::new(host_ctx);

            match req.spec.prompt.as_str() {
                "agent-root" => {
                    assert_eq!(req.context.remaining_depth, 3);
                    let spec = json!({
                        "code": r#"
                            const file = call("read_file", { path: "a.rs" });
                            const inner = await agent.invoke({
                                prompt: "agent-mid",
                                input: { file: file.args.path },
                                allowed_tools: ["read_file"],
                                output_schema: {
                                    type: "object",
                                    required: ["leaf", "blocked_code"],
                                    properties: {
                                        leaf: { type: "string" },
                                        blocked_code: { type: "string" }
                                    }
                                }
                            });
                            return { from_prog_depth_2: inner };
                        "#,
                        "allowed_tools": ["read_file"]
                    });
                    let inp = Input::new(
                        DEFAULT_PROGRAM_TOOL_NAME,
                        Event::new("tool.call", spec),
                        1,
                    )
                    .with_ctx(host_ctx);
                    let raw = prog_tool
                        .invoke(inp, None)
                        .await
                        .map_err(|e| CallError::new(CallErrorCode::ExecutionFailed, e))?;
                    let prog_res: CallResult =
                        serde_json::from_str(raw.value.as_str().unwrap()).unwrap();
                    assert_eq!(prog_res.parent_run_id.as_deref(), Some(req.run_id.as_str()));
                    assert_eq!(prog_res.trace_id, req.context.trace_id);
                    assert_eq!(
                        prog_res.origin_automation_id.as_deref(),
                        Some("auto-nested")
                    );
                    let mut out = AgentInvokeOutput::new(prog_res.output.clone());
                    out.children.push(prog_res.to_trace_entry(2));
                    Ok(out)
                }
                "agent-mid" => {
                    assert_eq!(req.context.remaining_depth, 1);
                    // Pure leaf Program at remaining_depth == 0 succeeds.
                    let leaf_spec = json!({
                        "code": r#"return "leaf-ok:" + input.file;"#,
                        "input": req.spec.input
                    });
                    let leaf_inp = Input::new(
                        DEFAULT_PROGRAM_TOOL_NAME,
                        Event::new("tool.call", leaf_spec),
                        1,
                    )
                    .with_ctx(Arc::clone(&host_ctx));
                    let leaf_raw = prog_tool
                        .invoke(leaf_inp, None)
                        .await
                        .map_err(|e| CallError::new(CallErrorCode::ExecutionFailed, e))?;
                    let leaf_res: CallResult =
                        serde_json::from_str(leaf_raw.value.as_str().unwrap()).unwrap();
                    assert_eq!(leaf_res.origin_automation_id.as_deref(), Some("auto-nested"));

                    // Leaf Program at remaining_depth == 0 calling agent.invoke fails closed,
                    // even when wrapped in JS try/catch.
                    let boom_spec = json!({
                        "code": r#"
                            try {
                                await agent.invoke({ prompt: "agent-never" });
                                return "unreachable";
                            } catch (_e) {
                                return "swallowed";
                            }
                        "#
                    });
                    let boom_inp = Input::new(
                        DEFAULT_PROGRAM_TOOL_NAME,
                        Event::new("tool.call", boom_spec),
                        2,
                    )
                    .with_ctx(host_ctx);
                    let boom_err_str = prog_tool.invoke(boom_inp, None).await.unwrap_err();
                    let boom_err: CallError = serde_json::from_str(&boom_err_str).unwrap();
                    assert_eq!(boom_err.code, CallErrorCode::DepthLimitExceeded);

                    let mut out = AgentInvokeOutput::new(json!({
                        "leaf": leaf_res.output,
                        "blocked_code": "depth_limit_exceeded"
                    }));
                    out.children.push(leaf_res.to_trace_entry(0));
                    Ok(out)
                }
                other => panic!("unexpected nested agent invocation: {other}"),
            }
        })
    });

    let exec = Arc::new(CallableExecutor::new(CodeModeConfig::default(), tools, invoker).unwrap());
    exec_slot.set(Arc::clone(&exec)).ok().unwrap();

    let mut root_ctx = CallContext::root("trace-3210");
    root_ctx.remaining_depth = 3;
    root_ctx.origin_automation_id = Some("auto-nested".to_string());
    root_ctx.allowed_tools = tool_set(&["read_file", "git_diff"]);

    let mut root_agent = AgentInvokeSpec::new("agent-root");
    root_agent.allowed_tools = tool_set(&["read_file", "git_diff"]);

    let res = exec
        .execute(
            &Callable::Agent(root_agent),
            &root_ctx,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        res.output,
        json!({
            "from_prog_depth_2": {
                "leaf": "leaf-ok:a.rs",
                "blocked_code": "depth_limit_exceeded"
            }
        })
    );

    // Verify full 3 -> 2 -> 1 -> 0 trace tree and lineage.
    let prog2 = &res.children[0];
    let agent1 = &prog2.children[0];
    let prog0 = &agent1.children[0];
    assert_eq!(
        (
            root_ctx.remaining_depth,
            prog2.remaining_depth,
            agent1.remaining_depth,
            prog0.remaining_depth
        ),
        (3, 2, 1, 0)
    );
    for entry in [prog2, agent1, prog0] {
        assert_eq!(entry.trace_id, "trace-3210");
        assert_eq!(entry.origin_automation_id.as_deref(), Some("auto-nested"));
    }
    assert_eq!(prog2.parent_run_id.as_deref(), Some(res.run_id.as_str()));
    assert_eq!(agent1.parent_run_id.as_deref(), Some(prog2.run_id.as_str()));
    assert_eq!(prog0.parent_run_id.as_deref(), Some(agent1.run_id.as_str()));

    let recorded = hops.lock().unwrap();
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[0].0, "agent-root");
    assert_eq!(recorded[1].0, "agent-mid");
}

#[tokio::test]
async fn fail_closed_depth_capability_escalation_and_tool_isolation() {
    let tools = FakeTools::new(&["read_file", "git_diff", "shell_exec", TOOL_AGENT_INVOKE]);
    let invoker = FnInvoker::new(|_, _| Box::pin(async { Ok(AgentInvokeOutput::new(json!({}))) }));
    let exec =
        Arc::new(CallableExecutor::new(CodeModeConfig::default(), tools.clone(), invoker.clone()).unwrap());

    // Plain run_tool_execute exposes no `agent` global and rejects call("agent.invoke").
    let plain = run_tool_execute(
        &ToolExecuteArgs {
            code: "return typeof agent;".to_string(),
            timeout_ms: None,
            max_calls: None,
            max_output_bytes: None,
        },
        &CodeModeConfig::default(),
        tools.clone(),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(plain.result, json!("undefined"));

    let bypass = run_tool_execute(
        &ToolExecuteArgs {
            code: r#"return call("agent.invoke", { prompt: "bypass" });"#.to_string(),
            timeout_ms: None,
            max_calls: None,
            max_output_bytes: None,
        },
        &CodeModeConfig::default(),
        tools.clone(),
        CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert_eq!(bypass.code, ErrorCode::RecursiveCall);

    // Depth 0 execute_child rejected immediately.
    let mut depth0 = CallContext::root("t-d0");
    depth0.remaining_depth = 0;
    let err = exec
        .execute_child(
            &Callable::Agent(AgentInvokeSpec::new("nope")),
            &depth0,
            "r0",
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, CallErrorCode::DepthLimitExceeded);

    // Capability escalation inside JS is uncatchable and never invokes the agent or side-effect.
    let mut ctx = CallContext::root("t-cap");
    ctx.allowed_tools = tool_set(&["read_file", "git_diff"]);
    let mut esc_prog = ProgramSpec::new(
        r#"
        try {
            await agent.invoke({ prompt: "escalate", allowed_tools: ["read_file", "git_diff"] });
        } catch (_e) {
            call("read_file", { leaked: true });
            return "swallowed";
        }
        "#,
    );
    // Program only gets read_file, even though grandparent ctx has git_diff.
    esc_prog.allowed_tools = tool_set(&["read_file"]);
    let esc_err = exec
        .execute(&Callable::Program(esc_prog), &ctx, CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(esc_err.code, CallErrorCode::CapabilityEscalation);
    assert!(esc_err.message.contains("git_diff"));
    assert_eq!(invoker.calls(), 0);
    assert!(tools.recorded().is_empty());

    // Wildcard, empty tool name, and direct narrow_allowed_tools / intersect_tools.
    let wild = narrow_allowed_tools(&tool_set(&["read_file"]), &tool_set(&["*"])).unwrap_err();
    assert_eq!(wild.code, CallErrorCode::CapabilityEscalation);
    assert_eq!(wild.denied_tools, vec!["*"]);
    let empty = narrow_allowed_tools(&tool_set(&["read_file"]), &tool_set(&[" "])).unwrap_err();
    assert_eq!(empty.code, CallErrorCode::InvalidArguments);
    let clamped = ctx.intersect_tools(&tool_set(&["read_file", "other"]));
    assert_eq!(clamped.allowed_tools, tool_set(&["read_file"]));

    // Scoped Program search() and call() respect allowed_tools.
    let mut scope_prog = ProgramSpec::new(
        r#"
        const found = search().tools.map((t) => t.name);
        let denied = null;
        try { call("shell_exec", {}); } catch (e) { denied = e.code; }
        let reserved = null;
        try { call("agent.invoke", { prompt: "x" }); } catch (e) { reserved = e.code; }
        return { found, denied, reserved };
        "#,
    );
    scope_prog.allowed_tools = tool_set(&["read_file"]);
    let scope_res = exec
        .execute(&Callable::Program(scope_prog), &ctx, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        scope_res.output,
        json!({ "found": ["read_file"], "denied": "forbidden", "reserved": "recursive_call" })
    );
    assert!(tools.recorded().is_empty());

    // Missing trusted call_context on host tool fails closed with Forbidden.
    let tool = exec.agent_invoke_tool_func();
    let missing_err = tool
        .invoke(
            Input::new(
                TOOL_AGENT_INVOKE,
                Event::new("tool.call", json!({ "prompt": "hi" })),
                1,
            ),
            None,
        )
        .await
        .unwrap_err();
    let parsed: CallError = serde_json::from_str(&missing_err).unwrap();
    assert_eq!(parsed.code, CallErrorCode::Forbidden);

    // Spoofed `context` in model-writable tool args is rejected (deny_unknown_fields).
    let mut spoof_ctx = Context::default();
    attach_trusted_call_context(&mut spoof_ctx, "r-spoof", depth0.clone()).unwrap();
    let spoof_err = tool
        .invoke(
            Input::new(
                TOOL_AGENT_INVOKE,
                Event::new(
                    "tool.call",
                    json!({ "prompt": "hi", "context": { "remaining_depth": 9 } }),
                ),
                1,
            )
            .with_ctx(Arc::new(spoof_ctx)),
            None,
        )
        .await
        .unwrap_err();
    assert!(spoof_err.contains("unknown field"), "err={spoof_err}");

    // 128-byte trace_id still produces a valid run_id within MAX_CALL_ID_LEN.
    let long_ctx = CallContext::root("a".repeat(MAX_CALL_ID_LEN));
    let long_res = exec
        .execute(
            &Callable::Program(ProgramSpec::new("return 1;")),
            &long_ctx,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(long_res.run_id.len() <= MAX_CALL_ID_LEN);
}

#[tokio::test]
async fn output_schema_rejects_invalid_definitions_and_malformed_responses() {
    let tools = FakeTools::new(&[]);
    let invoker = FnInvoker::new(|req, _| {
        Box::pin(async move {
            match req.spec.prompt.as_str() {
                "raw-text" => AgentInvokeOutput::from_json_text("not valid json at all"),
                "bad-enum" => Ok(AgentInvokeOutput::new(json!({ "verdict": "maybe" }))),
                "extra-field" => Ok(AgentInvokeOutput::new(
                    json!({ "verdict": "pass", "sneaky": 1 }),
                )),
                "missing-req" => Ok(AgentInvokeOutput::new(json!({}))),
                _ => Ok(AgentInvokeOutput::new(json!({ "verdict": "pass" }))),
            }
        })
    });
    let exec =
        CallableExecutor::new(CodeModeConfig::default(), tools, invoker.clone()).unwrap();
    let ctx = CallContext::root("t-schema");

    // Pre-dispatch schema rejections (zero invoker calls).
    let oversized = json!({ "type": "string", "description": "x".repeat(MAX_OUTPUT_SCHEMA_BYTES) });
    for bad_schema in [
        json!({ "type": [] }),
        json!({ "type": "string", "pattern": "^[a-z]+$" }),
        json!({ "$ref": "https://example.com/schema.json" }),
        json!({ "type": "object", "required": "verdict" }),
        json!({ "type": "object", "properties": [] }),
        json!({ "enum": [] }),
        json!("not-a-schema"),
        oversized,
    ] {
        let err = validate_output_schema(&bad_schema).unwrap_err();
        assert_eq!(err.code, CallErrorCode::InvalidSchema, "schema={bad_schema}");
    }
    let bad_prog = ProgramSpec::new(
        r#"return await agent.invoke({ prompt: "ok", output_schema: { type: "string", pattern: "a+" } });"#,
    );
    let err = exec
        .execute(&Callable::Program(bad_prog), &ctx, CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(err.code, CallErrorCode::InvalidSchema);
    assert_eq!(invoker.calls(), 0);

    // Post-dispatch malformed response rejections.
    for prompt in ["raw-text", "bad-enum", "extra-field", "missing-req"] {
        let mut prog = ProgramSpec::new(
            r#"
            return await agent.invoke({
                prompt: input.prompt,
                output_schema: {
                    type: "object",
                    additionalProperties: false,
                    required: ["verdict"],
                    properties: { verdict: { type: "string", enum: ["pass", "fail"] } }
                }
            });
            "#,
        );
        prog.input = Some(json!({ "prompt": prompt }));
        let err = exec
            .execute(&Callable::Program(prog), &ctx, CancellationToken::new())
            .await
            .unwrap_err();
        assert_eq!(err.code, CallErrorCode::SchemaValidationFailed, "prompt={prompt}");
    }
}

#[tokio::test]
async fn timeout_cancellation_and_bounded_microtask_loop_enforced() {
    let tools = FakeTools::new(&[]);
    let observed_cancel: Arc<Mutex<Option<CancellationToken>>> = Arc::new(Mutex::new(None));
    let obs_c = Arc::clone(&observed_cancel);
    let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel::<()>();

    let invoker = FnInvoker::new(move |_req, cancel| {
        *obs_c.lock().unwrap() = Some(cancel.clone());
        let _ = started_tx.send(());
        Box::pin(async move {
            tokio::select! {
                _ = cancel.cancelled() => Err(CallError::new(CallErrorCode::Cancelled, "stopped")),
                _ = tokio::time::sleep(Duration::from_secs(30)) => {
                    Ok(AgentInvokeOutput::new(json!({ "late": true })))
                }
            }
        })
    });

    let exec = CallableExecutor::new(CodeModeConfig::default(), tools.clone(), invoker.clone()).unwrap();
    let mut ctx = CallContext::root("t-timeout");
    ctx.timeout_s = 5;

    // timeout_s = 1 expires cleanly and cancels the child CancellationToken.
    let prog = ProgramSpec::new(
        r#"
        try {
            return await agent.invoke({ prompt: "slow", timeout_s: 1 });
        } catch (_e) {
            return "swallowed";
        }
        "#,
    );
    let err = exec
        .execute(&Callable::Program(prog), &ctx, CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(err.code, CallErrorCode::Timeout);
    let tok = observed_cancel.lock().unwrap().take().expect("invoker saw token");
    assert!(tok.is_cancelled(), "child CancellationToken must be cancelled on timeout");
    assert!(started_rx.recv().await.is_some());

    // Parent cancellation propagates into the in-flight agent.invoke.
    let parent_cancel = CancellationToken::new();
    let pc = parent_cancel.clone();
    let cancel_task = tokio::spawn(async move {
        let _ = started_rx.recv().await;
        pc.cancel();
    });
    let err = exec
        .execute(
            &Callable::Program(ProgramSpec::new(
                r#"return await agent.invoke({ prompt: "slow", timeout_s: 5 });"#,
            )),
            &ctx,
            parent_cancel,
        )
        .await
        .unwrap_err();
    cancel_task.await.unwrap();
    assert_eq!(err.code, CallErrorCode::Cancelled);
    let tok = observed_cancel.lock().unwrap().take().expect("invoker saw token");
    assert!(tok.is_cancelled());

    // Infinite Promise microtask loop hits LoopLimitExceeded instead of hanging.
    let tight_cfg = CodeModeConfig {
        max_loop_iterations: 64,
        ..CodeModeConfig::default()
    };
    let env = TrustedCallEnvelope {
        run_id: "r-spin".to_string(),
        context: ctx.clone(),
    };
    let spin_err = run_tool_execute_with_callable(
        &ToolExecuteArgs {
            code: "function f() { return Promise.resolve().then(f); } return f();".to_string(),
            timeout_ms: None,
            max_calls: None,
            max_output_bytes: None,
        },
        &tight_cfg,
        tools.clone(),
        invoker,
        env,
        CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert_eq!(spin_err.code, ErrorCode::LoopLimitExceeded);

    // Unsettled Promise fails deterministically with ScriptError.
    let pending_err = run_tool_execute(
        &ToolExecuteArgs {
            code: "return new Promise(() => {});".to_string(),
            timeout_ms: None,
            max_calls: None,
            max_output_bytes: None,
        },
        &CodeModeConfig::default(),
        tools,
        CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert_eq!(pending_err.code, ErrorCode::ScriptError);
}

#[tokio::test]
async fn scope_budget_splits_settles_and_fails_closed_on_exhaustion() {
    let tools = FakeTools::new(&[]);
    let invoker = FnInvoker::new(|req, _| {
        Box::pin(async move {
            let mut out = AgentInvokeOutput::new(json!({ "ok": req.spec.prompt }));
            out.usage = match req.spec.prompt.as_str() {
                "overrun" => BudgetUsage {
                    tokens: 5_000,
                    ..Default::default()
                },
                "first" => BudgetUsage {
                    tokens: 300,
                    steps: 2,
                    ..Default::default()
                },
                _ => BudgetUsage {
                    tokens: 400,
                    steps: 1,
                    ..Default::default()
                },
            };
            Ok(out)
        })
    });
    let exec = CallableExecutor::new(CodeModeConfig::default(), tools, invoker).unwrap();

    let budget = ScopeBudget {
        tokens: 1_000,
        cost_micros: 10_000,
        steps: 10,
        agents: 2,
        global_repairs: 1,
        deadline_ms: now_ms() + 60_000,
        max_depth: 2,
    };
    let mut ctx = CallContext::root("t-budget");
    ctx.remaining_depth = 2;
    ctx.budget = Some(budget);

    // Two sequential agent.invoke calls succeed with exact linear settlement.
    let two = ProgramSpec::new(
        r#"
        const a = await agent.invoke({ prompt: "first" });
        const b = await agent.invoke({ prompt: "second" });
        return [a.ok, b.ok];
        "#,
    );
    let res = exec
        .execute(&Callable::Program(two), &ctx, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(res.output, json!(["first", "second"]));
    assert_eq!(
        res.usage,
        BudgetUsage {
            tokens: 700,
            cost_micros: 0,
            steps: 3,
            agents: 2,
            repairs: 0,
        }
    );
    let rem = res.remaining_budget.unwrap();
    assert_eq!((rem.tokens, rem.steps, rem.agents), (300, 7, 0));

    // Third agent.invoke exceeds agents=2 -> BudgetExceeded.
    let three = ProgramSpec::new(
        r#"
        await agent.invoke({ prompt: "first" });
        await agent.invoke({ prompt: "second" });
        return await agent.invoke({ prompt: "third" });
        "#,
    );
    let err = exec
        .execute(&Callable::Program(three), &ctx, CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(err.code, CallErrorCode::BudgetExceeded);

    // Child token overrun -> BudgetExceeded.
    let overrun = ProgramSpec::new(r#"return await agent.invoke({ prompt: "overrun" });"#);
    let err = exec
        .execute(&Callable::Program(overrun), &ctx, CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(err.code, CallErrorCode::BudgetExceeded);

    // Program hop debits 1 step (0 agents) and settles cleanly.
    let (child_ctx, parent_rem) = ctx
        .derive_child("r0", &Callable::Program(ProgramSpec::new("return 1;")))
        .unwrap();
    let child_b = child_ctx.budget.unwrap();
    assert_eq!((child_b.steps, child_b.agents, child_b.max_depth), (9, 2, 1));
    let settled = settle_child_budget(&parent_rem.unwrap(), &child_b, &res.usage).unwrap();
    assert_eq!((settled.tokens, settled.steps, settled.agents), (300, 6, 0));

    // budget.max_depth == 0 fails closed with DepthLimitExceeded even if remaining_depth > 0.
    let mut zero_bd = ctx.clone();
    zero_bd.budget = Some(ScopeBudget {
        max_depth: 0,
        ..budget
    });
    let err = zero_bd
        .derive_child("r0", &Callable::Agent(AgentInvokeSpec::new("x")))
        .unwrap_err();
    assert_eq!(err.code, CallErrorCode::DepthLimitExceeded);
}

#[tokio::test]
async fn when_verdict_skips_do_handles_backoff_one_shot_and_ignore_self_runs() {
    assert!(validate_output_schema(&when_verdict_schema()).is_ok());
    assert_eq!(
        WhenVerdict::parse_value(&json!({ "fire": false, "reason": "   " }))
            .unwrap_err()
            .code,
        CallErrorCode::SchemaValidationFailed
    );
    assert_eq!(
        WhenVerdict::parse_value(&json!({ "fire": false, "reason": "wait", "next_check_after_s": 0 }))
            .unwrap_err()
            .code,
        CallErrorCode::SchemaValidationFailed
    );
    assert_eq!(
        WhenVerdict::parse_value(&json!({
            "fire": false,
            "reason": "wait",
            "next_check_after_s": MAX_NEXT_CHECK_AFTER_S + 1
        }))
        .unwrap_err()
        .code,
        CallErrorCode::SchemaValidationFailed
    );

    let tools = FakeTools::new(&["notify"]);
    let do_calls = Arc::new(AtomicUsize::new(0));
    let do_calls_c = Arc::clone(&do_calls);
    let seen_when_schema = Arc::new(Mutex::new(None));
    let seen_schema_c = Arc::clone(&seen_when_schema);
    let invoker = FnInvoker::new(move |req, _| {
        let do_calls = Arc::clone(&do_calls_c);
        let seen_schema = Arc::clone(&seen_schema_c);
        Box::pin(async move {
            match req.spec.prompt.as_str() {
                "when-agent" => {
                    *seen_schema.lock().unwrap() = req.spec.output_schema.clone();
                    let ready = req
                        .spec
                        .input
                        .as_ref()
                        .and_then(|v| v["ready"].as_bool())
                        .unwrap_or(false);
                    let mut out = AgentInvokeOutput::new(if ready {
                        json!({
                            "fire": true,
                            "reason": "build ready",
                            "args": { "build": "42" },
                            "next_check_after_s": 120
                        })
                    } else {
                        json!({
                            "fire": false,
                            "reason": "still processing",
                            "next_check_after_s": 300
                        })
                    });
                    out.usage.tokens = 100;
                    Ok(out)
                }
                "do-ok" => {
                    do_calls.fetch_add(1, Ordering::SeqCst);
                    assert_eq!(
                        req.context.origin_automation_id.as_deref(),
                        Some("auto-watch")
                    );
                    assert_eq!(req.context.budget.unwrap().tokens, 900);
                    Ok(AgentInvokeOutput::new(json!({
                        "notified": req.spec.input.unwrap()["args"]["build"]
                    })))
                }
                "do-fail" => {
                    do_calls.fetch_add(1, Ordering::SeqCst);
                    Err(CallError::new(CallErrorCode::ExecutionFailed, "boom"))
                }
                other => panic!("unexpected prompt {other}"),
            }
        })
    });

    let exec = CallableExecutor::new(CodeModeConfig::default(), tools, invoker.clone()).unwrap();
    let mut ctx = CallContext::root("t-wd");
    ctx.budget = Some(ScopeBudget {
        tokens: 1_000,
        cost_micros: 0,
        steps: 5,
        agents: 2,
        global_repairs: 0,
        deadline_ms: now_ms() + 60_000,
        max_depth: 2,
    });
    let when = Callable::Agent(AgentInvokeSpec::new("when-agent"));
    let do_ok = Callable::Agent(AgentInvokeSpec::new("do-ok"));
    let do_fail = Callable::Agent(AgentInvokeSpec::new("do-fail"));

    // 1. ignore_self_runs skips BOTH when and do (0 invoker calls).
    let self_skip = exec
        .execute_when_do(
            WhenDoRequest {
                automation_id: "auto-watch",
                when: &when,
                action: &do_ok,
                event: json!({ "ready": true }),
                context: &ctx,
                options: WhenDoOptions {
                    event_origin_automation_id: Some("auto-watch".to_string()),
                    ..Default::default()
                },
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(self_skip.decision, WhenDecision::SkippedSelfRun);
    assert!(self_skip.when_result.is_none() && self_skip.do_result.is_none());
    assert_eq!(invoker.calls(), 0);

    // 2. fire: false skips do and surfaces next_check_after_s (one_shot stays armed).
    let skipped = exec
        .execute_when_do(
            WhenDoRequest {
                automation_id: "auto-watch",
                when: &when,
                action: &do_ok,
                event: json!({ "ready": false }),
                context: &ctx,
                options: WhenDoOptions {
                    one_shot: true,
                    ..Default::default()
                },
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(skipped.decision, WhenDecision::Skipped);
    assert_eq!(skipped.verdict.unwrap().reason, "still processing");
    assert_eq!(skipped.next_check_after_s, Some(300));
    assert!(skipped.do_result.is_none());
    assert!(!skipped.disable_after_run);
    assert_eq!(do_calls.load(Ordering::SeqCst), 0);
    assert_eq!(*seen_when_schema.lock().unwrap(), Some(when_verdict_schema()));

    // 3. fire: true with failing do preserves when_result and keeps one_shot armed.
    let failed = exec
        .execute_when_do(
            WhenDoRequest {
                automation_id: "auto-watch",
                when: &when,
                action: &do_fail,
                event: json!({ "ready": true }),
                context: &ctx,
                options: WhenDoOptions {
                    one_shot: true,
                    ..Default::default()
                },
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(failed.decision, WhenDecision::Fired);
    assert!(failed.when_result.is_some());
    assert_eq!(failed.do_error.unwrap().code, CallErrorCode::ExecutionFailed);
    assert!(!failed.disable_after_run);

    // 4. fire: true with succeeding do debits when usage, ignores backoff, sets disable_after_run.
    let fired = exec
        .execute_when_do(
            WhenDoRequest {
                automation_id: "auto-watch",
                when: &when,
                action: &do_ok,
                event: json!({ "ready": true }),
                context: &ctx,
                options: WhenDoOptions {
                    one_shot: true,
                    event_origin_automation_id: Some("auto-other".to_string()),
                    ..Default::default()
                },
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(fired.decision, WhenDecision::Fired);
    assert_eq!(fired.do_result.unwrap().output, json!({ "notified": "42" }));
    assert_eq!(fired.next_check_after_s, None);
    assert!(fired.disable_after_run);
}

#[tokio::test]
async fn oop_codemode_roundtrips_agent_invoke_via_trusted_call_context_without_double_decrement() {
    let seen_depths = Arc::new(Mutex::new(Vec::new()));
    let seen_c = Arc::clone(&seen_depths);
    let host_invoker = FnInvoker::new(move |req, _| {
        seen_c.lock().unwrap().push((
            req.context.remaining_depth,
            req.context.parent_run_id.clone(),
            req.context.origin_automation_id.clone(),
        ));
        Box::pin(async move { Ok(AgentInvokeOutput::new(json!({ "verdict": "pass" }))) })
    });
    let host_exec = Arc::new(
        CallableExecutor::new(CodeModeConfig::default(), FakeTools::new(&[]), host_invoker)
            .unwrap(),
    );
    let agent_tool = host_exec.agent_invoke_tool_func();

    let mut parent_ctx = CallContext::root("trace-oop");
    parent_ctx.remaining_depth = 2;
    parent_ctx.origin_automation_id = Some("auto-oop".to_string());
    parent_ctx.allowed_tools = tool_set(&["read_file"]);
    let envelope = TrustedCallEnvelope {
        run_id: "prog-oop-1".to_string(),
        context: parent_ctx.clone(),
    };

    let mut reg = RpcRegistry::new();
    reg.register_rpc(METHOD_TOOLS_LIST, |_: ToolsListParams| async {
        Ok(ToolsListResult { tools: Vec::new() })
    })
    .unwrap();
    let rpc_calls = Arc::new(AtomicUsize::new(0));
    let rpc_calls_c = Arc::clone(&rpc_calls);
    let parent_for_rpc = parent_ctx.clone();
    reg.register_rpc(METHOD_TOOLS_CALL, move |params: ToolCallParams| {
        let agent_tool = agent_tool.clone();
        let parent_ctx = parent_for_rpc.clone();
        let rpc_calls = Arc::clone(&rpc_calls_c);
        async move {
            rpc_calls.fetch_add(1, Ordering::SeqCst);
            assert_eq!(params.name, TOOL_AGENT_INVOKE);
            // Plugin must send only AgentInvokeSpec (no spoofable `context` field).
            assert!(params.args.get("context").is_none());
            let mut ctx = Context::default();
            attach_trusted_call_context(&mut ctx, "prog-oop-1", parent_ctx).unwrap();
            let inp = Input::new(params.name, Event::new("tool.call", params.args), 1)
                .with_ctx(Arc::new(ctx));
            let out = agent_tool
                .invoke(inp, None)
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
            Ok(ToolCallResult {
                text: out.value.as_str().map(str::to_string),
                ..Default::default()
            })
        }
    })
    .unwrap();

    let bin = find_codemode_bin();
    assert!(Path::new(&bin).exists());
    let mut child = tokio::process::Command::new(bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let peer = RpcPeer::spawn(
        BufReader::new(child.stdout.take().unwrap()),
        child.stdin.take().unwrap(),
        reg,
    );
    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                ..Default::default()
            },
            Some(Duration::from_secs(10)),
            None,
        )
        .await
        .unwrap();

    let mut trusted = BTreeMap::new();
    trusted.insert(
        TRUSTED_CALL_CONTEXT_KEY.to_string(),
        serde_json::to_value(&envelope).unwrap(),
    );
    let call_res: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallEnvelope {
                name: TOOL_EXECUTE.to_string(),
                args: json!({
                    "code": r#"
                        const r = await agent.invoke({
                            prompt: "check",
                            allowed_tools: ["read_file"],
                            output_schema: {
                                type: "object",
                                required: ["verdict"],
                                properties: { verdict: { type: "string", enum: ["pass"] } }
                            }
                        });
                        return r.verdict;
                    "#
                }),
                turn: 1,
                trusted,
            },
            Some(Duration::from_secs(10)),
            None,
        )
        .await
        .unwrap();
    let exec_res: ToolExecuteResult = serde_json::from_str(&call_res.text.unwrap()).unwrap();
    assert_eq!(exec_res.result, Some(json!("pass")));
    assert_eq!(
        *seen_depths.lock().unwrap(),
        vec![(1, Some("prog-oop-1".to_string()), Some("auto-oop".to_string()))]
    );
    assert_eq!(rpc_calls.load(Ordering::SeqCst), 1);

    // Depth-0 OOP call fails closed locally without issuing a second host RPC.
    let mut zero_env = envelope.clone();
    zero_env.context.remaining_depth = 0;
    let mut zero_trusted = BTreeMap::new();
    zero_trusted.insert(
        TRUSTED_CALL_CONTEXT_KEY.to_string(),
        serde_json::to_value(&zero_env).unwrap(),
    );
    let err = peer
        .call_typed::<_, ToolCallResult>(
            METHOD_TOOLS_CALL,
            &ToolCallEnvelope {
                name: TOOL_EXECUTE.to_string(),
                args: json!({ "code": r#"return await agent.invoke({ prompt: "nope" });"# }),
                turn: 2,
                trusted: zero_trusted,
            },
            Some(Duration::from_secs(10)),
            None,
        )
        .await
        .unwrap_err();
    let cm_err: CodeModeError = serde_json::from_str(&err.message).unwrap();
    assert_eq!(cm_err.code, ErrorCode::DepthLimitExceeded);
    assert_eq!(rpc_calls.load(Ordering::SeqCst), 1);

    // Malformed trusted call_context fails closed with InvalidArguments.
    let mut bad_trusted = BTreeMap::new();
    bad_trusted.insert(TRUSTED_CALL_CONTEXT_KEY.to_string(), json!({ "bogus": true }));
    let bad_err = peer
        .call_typed::<_, ToolCallResult>(
            METHOD_TOOLS_CALL,
            &ToolCallEnvelope {
                name: TOOL_EXECUTE.to_string(),
                args: json!({ "code": "return 1;" }),
                turn: 3,
                trusted: bad_trusted,
            },
            Some(Duration::from_secs(10)),
            None,
        )
        .await
        .unwrap_err();
    let bad_cm: CodeModeError = serde_json::from_str(&bad_err.message).unwrap();
    assert_eq!(bad_cm.code, ErrorCode::InvalidArguments);

    let _ = peer
        .notify(
            METHOD_PLUGIN_SHUTDOWN,
            serde_json::to_value(ShutdownParams::default()).unwrap(),
        )
        .await;
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
}

#[tokio::test]
async fn host_budget_ledger_prevents_sibling_double_spend_and_settles_linearly() {
    let tools = FakeTools::new(&[]);
    let invoker = FnInvoker::new(|req, _cancel| {
        Box::pin(async move {
            match req.spec.prompt.as_str() {
                "slow" => {
                    tokio::time::sleep(Duration::from_millis(60)).await;
                    Ok(AgentInvokeOutput {
                        output: json!({ "ok": true }),
                        evidence_blobs: Vec::new(),
                        usage: BudgetUsage {
                            tokens: 25,
                            ..Default::default()
                        },
                        children: Vec::new(),
                    })
                }
                "boom" => Err(CallError::new(
                    CallErrorCode::ExecutionFailed,
                    "unknown-usage failure",
                )),
                "bad-schema" => Ok(AgentInvokeOutput {
                    output: json!({ "wrong": 1 }),
                    evidence_blobs: Vec::new(),
                    usage: BudgetUsage {
                        tokens: 10,
                        ..Default::default()
                    },
                    children: Vec::new(),
                }),
                _ => Ok(AgentInvokeOutput {
                    output: json!({ "ok": true }),
                    evidence_blobs: Vec::new(),
                    usage: BudgetUsage {
                        tokens: 40,
                        ..Default::default()
                    },
                    children: Vec::new(),
                }),
            }
        })
    });
    let exec = Arc::new(
        CallableExecutor::new(CodeModeConfig::default(), tools, Arc::clone(&invoker) as _)
            .unwrap(),
    );
    let agent_tool = exec.agent_invoke_tool_func();
    let prog_tool = exec.program_tool_func(DEFAULT_PROGRAM_TOOL_NAME);
    let deadline_ms = now_ms() + 60_000;

    // 1. Sequential sibling agent.invoke calls sharing one immutable Context (agents = 1).
    let mut seq_call = CallContext::root("trace-ledger-seq");
    seq_call.remaining_depth = 2;
    seq_call.budget = Some(ScopeBudget {
        tokens: 100,
        cost_micros: 0,
        steps: 2,
        agents: 1,
        global_repairs: 0,
        deadline_ms,
        max_depth: 2,
    });
    let mut seq_ctx = Context::default();
    attach_trusted_call_context(&mut seq_ctx, "run-seq", seq_call).unwrap();
    let seq_ctx = Arc::new(seq_ctx);

    let first = agent_tool
        .invoke(
            Input::new(
                TOOL_AGENT_INVOKE,
                Event::new("tool.call", json!({ "prompt": "one" })),
                1,
            )
            .with_ctx(Arc::clone(&seq_ctx)),
            None,
        )
        .await
        .expect("first sibling succeeds");
    let first_res: CallResult = serde_json::from_str(first.value.as_str().unwrap()).unwrap();
    assert_eq!(first_res.status, CallStatus::Succeeded);
    let rem = exec
        .budget_ledger()
        .remaining("trace-ledger-seq", "run-seq")
        .expect("ledger tracks run");
    assert_eq!(rem.agents, 0);
    assert_eq!(rem.tokens, 60);
    assert_eq!(rem.steps, 2);

    let second_err = agent_tool
        .invoke(
            Input::new(
                TOOL_AGENT_INVOKE,
                Event::new("tool.call", json!({ "prompt": "two" })),
                1,
            )
            .with_ctx(Arc::clone(&seq_ctx)),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(
        serde_json::from_str::<CallError>(&second_err).unwrap().code,
        CallErrorCode::BudgetExceeded
    );

    // Sibling callable.run_program can still spend remaining steps (0 agents), then exhausts steps.
    let prog_agent_err = prog_tool
        .invoke(
            Input::new(
                DEFAULT_PROGRAM_TOOL_NAME,
                Event::new(
                    "tool.call",
                    json!({ "code": r#"return await agent.invoke({ prompt: "sneak" });"# }),
                ),
                1,
            )
            .with_ctx(Arc::clone(&seq_ctx)),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(
        serde_json::from_str::<CallError>(&prog_agent_err)
            .unwrap()
            .code,
        CallErrorCode::BudgetExceeded
    );
    assert_eq!(invoker.count.load(Ordering::SeqCst), 1);
    assert!(exec.release_run_budget("trace-ledger-seq", "run-seq"));
    assert!(exec
        .budget_ledger()
        .remaining("trace-ledger-seq", "run-seq")
        .is_none());

    // 2. Concurrent sibling agent.invoke calls with agents = 1: strictly one succeeds.
    let mut conc_call = CallContext::root("trace-ledger-conc");
    conc_call.remaining_depth = 2;
    conc_call.budget = Some(ScopeBudget {
        tokens: 100,
        cost_micros: 0,
        steps: 1,
        agents: 1,
        global_repairs: 0,
        deadline_ms,
        max_depth: 2,
    });
    let mut conc_ctx = Context::default();
    attach_trusted_call_context(&mut conc_ctx, "run-conc", conc_call).unwrap();
    let conc_ctx = Arc::new(conc_ctx);
    let (r1, r2) = tokio::join!(
        agent_tool.invoke(
            Input::new(
                TOOL_AGENT_INVOKE,
                Event::new("tool.call", json!({ "prompt": "slow" })),
                1,
            )
            .with_ctx(Arc::clone(&conc_ctx)),
            None,
        ),
        agent_tool.invoke(
            Input::new(
                TOOL_AGENT_INVOKE,
                Event::new("tool.call", json!({ "prompt": "slow" })),
                1,
            )
            .with_ctx(Arc::clone(&conc_ctx)),
            None,
        ),
    );
    assert_eq!(usize::from(r1.is_ok()) + usize::from(r2.is_ok()), 1);
    let err_raw = r1.err().or_else(|| r2.err()).unwrap();
    assert_eq!(
        serde_json::from_str::<CallError>(&err_raw).unwrap().code,
        CallErrorCode::BudgetExceeded
    );
    let conc_rem = exec
        .budget_ledger()
        .remaining("trace-ledger-conc", "run-conc")
        .unwrap();
    assert_eq!(conc_rem.agents, 0);
    assert_eq!(conc_rem.tokens, 75);

    // 3. Observed-usage schema failure settles unspent tokens; unknown-usage error holds slice.
    let mut err_call = CallContext::root("trace-ledger-err");
    err_call.remaining_depth = 2;
    err_call.budget = Some(ScopeBudget {
        tokens: 100,
        cost_micros: 0,
        steps: 0,
        agents: 2,
        global_repairs: 0,
        deadline_ms,
        max_depth: 2,
    });
    let mut err_ctx = Context::default();
    attach_trusted_call_context(&mut err_ctx, "run-err", err_call).unwrap();
    let err_ctx = Arc::new(err_ctx);

    let schema_err = agent_tool
        .invoke(
            Input::new(
                TOOL_AGENT_INVOKE,
                Event::new(
                    "tool.call",
                    json!({
                        "prompt": "bad-schema",
                        "output_schema": {
                            "type": "object",
                            "required": ["ok"],
                            "properties": { "ok": { "type": "boolean" } }
                        }
                    }),
                ),
                1,
            )
            .with_ctx(Arc::clone(&err_ctx)),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(
        serde_json::from_str::<CallError>(&schema_err).unwrap().code,
        CallErrorCode::SchemaValidationFailed
    );
    let after_schema = exec
        .budget_ledger()
        .remaining("trace-ledger-err", "run-err")
        .unwrap();
    assert_eq!(after_schema.agents, 1);
    assert_eq!(after_schema.tokens, 90);

    let boom_err = agent_tool
        .invoke(
            Input::new(
                TOOL_AGENT_INVOKE,
                Event::new(
                    "tool.call",
                    json!({
                        "prompt": "boom",
                        "budget": {
                            "tokens": 30,
                            "cost_micros": 0,
                            "steps": 0,
                            "agents": 0,
                            "global_repairs": 0,
                            "deadline_ms": deadline_ms,
                            "max_depth": 0
                        }
                    }),
                ),
                1,
            )
            .with_ctx(Arc::clone(&err_ctx)),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(
        serde_json::from_str::<CallError>(&boom_err).unwrap().code,
        CallErrorCode::ExecutionFailed
    );
    let after_boom = exec
        .budget_ledger()
        .remaining("trace-ledger-err", "run-err")
        .unwrap();
    assert_eq!(after_boom.agents, 0);
    assert_eq!(after_boom.tokens, 60);
}
