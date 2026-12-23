//! Hermetic unit + E2E tests for `plugins/codemode/` covering both in-process (`CodeMode`) and
//! standalone out-of-process (`impromptu-codemode` via `ExecPlugins` + `ContextToolBridge`) modes.

use impromptu_codemode::{
    format_bounded_search_result, CodeMode, CodeModeConfig, CodeModeError, ErrorCode,
    ToolExecuteResult, ToolSearchEntry, ToolSearchResult, CODEMODE_PLUGIN_TOML, PLUGIN_NAME,
    TOOL_EXECUTE, TOOL_SEARCH,
};
use impromptu_core::{lock_or_recover, Context, Event, EventQueue, Func, Output};
use impromptu_core::plugin::{parse_plugin_manifest_str, PluginPolicyConfig, PluginSpec};
use impromptu_turn::plugin::ExecPlugins;
use impromptu_turn::{
    ContextToolExt,
    ContextTurnExt,
    DoorClass,
    FuncToolExt,
    OutputTurnExt,
    StatePatch,
    ToolCall,
};
use impromptu_services::{ContextPolicyExt, ToolPolicy};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

fn absolutize(p: PathBuf) -> PathBuf {
    if p.is_absolute() {
        p
    } else {
        std::env::current_dir().unwrap().join(p)
    }
}

fn walk_find(root: &Path, file: &str) -> Option<PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.file_name().and_then(|s| s.to_str()) == Some(file) {
                return Some(absolutize(p));
            }
        }
    }
    None
}

fn find_codemode_bin() -> PathBuf {
    if let Some(pb) = option_env!("CARGO_BIN_EXE_impromptu-codemode")
        .map(PathBuf::from)
        .filter(|p| p.exists())
    {
        return absolutize(pb);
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
            return absolutize(cand);
        }
    }
    if let Some(srcdir) = std::env::var_os("TEST_SRCDIR") {
        if let Some(found) = walk_find(Path::new(&srcdir), "impromptu-codemode") {
            return found;
        }
    }
    panic!("could not locate compiled `impromptu-codemode` binary");
}

async fn invoke(ctx: &mut Context, name: &str, args: Value) -> Result<String, String> {
    let q = EventQueue::default();
    let stop = CancellationToken::new();
    invoke_with(ctx, name, args, &q, &stop).await
}

async fn invoke_with(
    ctx: &mut Context,
    name: &str,
    args: Value,
    q: &EventQueue,
    stop: &CancellationToken,
) -> Result<String, String> {
    let call = ToolCall {
        id: format!("tc-{name}"),
        name: name.into(),
        args,
        signature: None,
    };
    ctx.invoke_tool_checked(call, 1, 0, q, stop)
        .await
        .expect("not preempted")
        .output
}

fn parse_err(raw: &str) -> CodeModeError {
    serde_json::from_str(raw)
        .unwrap_or_else(|e| panic!("expected JSON CodeModeError, got {raw:?} ({e})"))
}

fn register_catalog_tools(ctx: &mut Context) -> (Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let list_hits = Arc::new(AtomicUsize::new(0));
    let detail_hits = Arc::new(AtomicUsize::new(0));

    let lh = list_hits.clone();
    ctx.tool(
        Func::tool(
            json!({
                "name": "list_items",
                "description": "List all 500 inventory items with bulky payload blobs",
                "parameters": {
                    "type": "object",
                    "x-tags": ["inventory", "catalog"],
                    "properties": {
                        "bucket": { "type": "string", "description": "Optional bucket filter" }
                    }
                }
            }),
            move |_inp| {
                lh.fetch_add(1, Ordering::SeqCst);
                async move {
                    let blob = "x".repeat(120);
                    let items: Vec<Value> = (0..500)
                        .map(|i| {
                            let status = if matches!(i, 7 | 213 | 499) {
                                "urgent"
                            } else {
                                "ok"
                            };
                            json!({ "id": i, "status": status, "blob": blob })
                        })
                        .collect();
                    Ok(Output::text(serde_json::to_string(&items).unwrap()))
                }
            },
        )
        .with_door(DoorClass::Read)
        .with_meta_field("tags", json!(["inventory", "catalog"]))
        .with_meta_field("plugin", json!("inv")),
    );

    let dh = detail_hits.clone();
    ctx.tool(
        Func::tool(
            json!({
                "name": "get_item_detail",
                "description": "Fetch full metadata for one inventory item by id",
                "parameters": {
                    "type": "object",
                    "x-tags": ["inventory"],
                    "required": ["id"],
                    "properties": {
                        "id": { "type": "integer" }
                    }
                }
            }),
            move |inp| {
                dh.fetch_add(1, Ordering::SeqCst);
                let id = inp.event.payload["id"].as_i64().unwrap_or(-1);
                async move {
                    Ok(Output::text(
                        json!({
                            "id": id,
                            "owner": format!("team-{id}"),
                            "extra_noise": "z".repeat(400)
                        })
                        .to_string(),
                    ))
                }
            },
        )
        .with_door(DoorClass::Read)
        .with_meta_field("tags", json!(["inventory"]))
        .with_meta_field("plugin", json!("inv")),
    );

    ctx.tool(
        Func::tool(
            json!({
                "name": "plain_ping",
                "description": "Return a plain non-JSON greeting string",
                "parameters": { "type": "object", "properties": {} }
            }),
            |_inp| async { Ok(Output::text("pong: hello")) },
        )
        .with_door(DoorClass::Read),
    );

    (list_hits, detail_hits)
}

type AuditLog = Arc<Mutex<Vec<String>>>;

fn attach_audit_log(ctx: &mut Context) -> (AuditLog, AuditLog) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let traces = Arc::new(Mutex::new(Vec::new()));
    let c = calls.clone();
    ctx.func(Func::on("audit_calls", ["tool.call"], move |inp, _| {
        let c = c.clone();
        async move {
            let name = inp.event.payload["name"]
                .as_str()
                .or_else(|| inp.event.payload["tool"].as_str())
                .unwrap_or("")
                .to_string();
            lock_or_recover(&c).push(name);
            Ok(Output::default())
        }
    }));
    let t = traces.clone();
    ctx.func(Func::on("audit_traces", ["trace.tool"], move |inp, _| {
        let t = t.clone();
        async move {
            let name = inp.event.payload["input"]["name"]
                .as_str()
                .unwrap_or("")
                .to_string();
            lock_or_recover(&t).push(name);
            Ok(Output::default())
        }
    }));
    (calls, traces)
}

#[tokio::test]
async fn inproc_multi_tool_chaining_and_payload_filtering_500_to_3() {
    let mut ctx = Context::default();
    let (list_hits, detail_hits) = register_catalog_tools(&mut ctx);
    let (audit_calls, audit_traces) = attach_audit_log(&mut ctx);
    ctx.install(&CodeMode::default()).unwrap();

    let script = r#"
        const items = call("list_items", {});
        const urgent = items.filter((it) => it.status === "urgent");
        const summary = urgent.map((it) => {
            const d = call("get_item_detail", { id: it.id });
            return { id: d.id, owner: d.owner };
        });
        return { total_seen: items.length, urgent: summary };
    "#;

    let raw = invoke(&mut ctx, TOOL_EXECUTE, json!({ "code": script }))
        .await
        .unwrap();
    assert!(
        raw.len() < 1024,
        "expected compact <1KB summary, got {} bytes: {raw}",
        raw.len()
    );
    let res: ToolExecuteResult = serde_json::from_str(&raw).unwrap();
    assert!(res.ok);
    assert!(!res.truncated);
    assert_eq!(res.calls, 4);
    assert_eq!(
        res.result,
        Some(json!({
            "total_seen": 500,
            "urgent": [
                { "id": 7, "owner": "team-7" },
                { "id": 213, "owner": "team-213" },
                { "id": 499, "owner": "team-499" }
            ]
        }))
    );
    assert_eq!(list_hits.load(Ordering::SeqCst), 1);
    assert_eq!(detail_hits.load(Ordering::SeqCst), 3);

    // Every sub-call fired tool.call and trace.tool on the normal tool bus.
    let seen_calls = lock_or_recover(&audit_calls).clone();
    assert!(
        seen_calls
            .iter()
            .filter(|n| n.as_str() == "list_items")
            .count()
            == 1,
        "{seen_calls:?}"
    );
    assert!(
        seen_calls
            .iter()
            .filter(|n| n.as_str() == "get_item_detail")
            .count()
            == 3,
        "{seen_calls:?}"
    );
    let seen_traces = lock_or_recover(&audit_traces).clone();
    assert_eq!(
        seen_traces
            .iter()
            .filter(|n| n.as_str() == "list_items")
            .count(),
        1
    );
    assert_eq!(
        seen_traces
            .iter()
            .filter(|n| n.as_str() == "get_item_detail")
            .count(),
        3
    );

    // Plain non-JSON tool output returns raw string; final-expression syntax works without `return`.
    let raw_expr = invoke(
        &mut ctx,
        TOOL_EXECUTE,
        json!({ "code": "call('plain_ping').toUpperCase()" }),
    )
    .await
    .unwrap();
    let expr_res: ToolExecuteResult = serde_json::from_str(&raw_expr).unwrap();
    assert_eq!(expr_res.result, Some(json!("PONG: HELLO")));
}

#[tokio::test]
async fn tool_search_progressive_discovery_structured_predicate_and_policy_filter() {
    let mut ctx = Context::default();
    let mk = |name: &str, desc: &str, door: DoorClass, tags: &[&str], params: Value| {
        Func::tool(
            json!({ "name": name, "description": desc, "parameters": params }),
            |_| async { Ok(Output::text("ok")) },
        )
        .with_door(door)
        .with_meta_field("tags", json!(tags))
    };
    ctx.tool(mk(
        "fs_read",
        "Read UTF-8 file contents from workspace",
        DoorClass::Read,
        &["fs", "io"],
        json!({ "type": "object", "properties": { "path": { "type": "string" } } }),
    ));
    ctx.tool(mk(
        "fs_write",
        "Write file contents to workspace",
        DoorClass::TwoWay,
        &["fs", "io"],
        json!({ "type": "object", "properties": { "path": { "type": "string" }, "content": { "type": "string" } } }),
    ));
    ctx.tool(mk(
        "git_status",
        "Inspect repository working tree status",
        DoorClass::Read,
        &["vcs"],
        json!({ "type": "object", "properties": { "repo": { "type": "string" } } }),
    ));
    ctx.tool(mk(
        "db_drop",
        "Permanently drop database table",
        DoorClass::OneWay,
        &["db", "danger"],
        json!({ "type": "object", "properties": { "table": { "type": "string" } } }),
    ));
    ctx.tool(mk(
        "secret_dump",
        "Read secret tokens",
        DoorClass::Read,
        &["secret"],
        json!({ "type": "object", "properties": {} }),
    ));
    ctx.install(&CodeMode::default()).unwrap();
    ctx.set_tool_policy(ToolPolicy {
        deny: vec!["secret_dump".into()],
        ..ToolPolicy::default()
    });

    async fn search(ctx: &mut Context, args: Value) -> ToolSearchResult {
        let raw = invoke(ctx, TOOL_SEARCH, args).await.unwrap();
        serde_json::from_str::<ToolSearchResult>(&raw).unwrap()
    }

    // Null defaults cleanly; excludes reserved codemode tools and RBAC-denied secret_dump.
    let all = search(&mut ctx, Value::Null).await;
    let all_names: Vec<&str> = all.tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(all.total_available, 4, "{all_names:?}");
    assert!(!all_names.contains(&TOOL_EXECUTE));
    assert!(!all_names.contains(&TOOL_SEARCH));
    assert!(!all_names.contains(&"secret_dump"));

    // Keyword query, glob, names, doors, max_door, tags (AND), any_tags (OR), has_param.
    let by_q = search(&mut ctx, json!({ "query": "repository status" })).await;
    assert_eq!(
        by_q.tools
            .iter()
            .map(|t| t.name.as_str())
            .collect::<Vec<_>>(),
        vec!["git_status"]
    );

    let by_glob = search(&mut ctx, json!({ "name_pattern": "{fs,git}_*" })).await;
    assert_eq!(by_glob.total_matches, 3);

    let by_names = search(&mut ctx, json!({ "names": ["fs_read", "db_drop"] })).await;
    assert_eq!(by_names.total_matches, 2);

    let by_doors = search(&mut ctx, json!({ "doors": ["one_way"] })).await;
    assert_eq!(by_doors.tools[0].name, "db_drop");

    let by_max = search(&mut ctx, json!({ "max_door": "read" })).await;
    assert_eq!(by_max.total_matches, 2);

    let by_tags = search(&mut ctx, json!({ "tags": ["FS", "io"] })).await;
    assert_eq!(by_tags.total_matches, 2);

    let by_any = search(&mut ctx, json!({ "any_tags": ["vcs", "danger"] })).await;
    assert_eq!(by_any.total_matches, 2);

    let by_param = search(
        &mut ctx,
        json!({ "has_param": "content", "include_schema": false }),
    )
    .await;
    assert_eq!(by_param.tools.len(), 1);
    assert_eq!(by_param.tools[0].name, "fs_write");
    assert!(by_param.tools[0].parameters.is_none());

    // Pagination.
    let page1 = search(&mut ctx, json!({ "limit": 2, "offset": 0 })).await;
    let page2 = search(&mut ctx, json!({ "limit": 2, "offset": 2 })).await;
    assert_eq!(page1.returned, 2);
    assert!(page1.has_more);
    assert_eq!(page2.returned, 2);
    assert!(!page2.has_more);

    // Bounded JS predicate with ZERO host bindings.
    let pred = search(
        &mut ctx,
        json!({
            "predicate": "typeof call === 'undefined' && typeof search === 'undefined' && tool.door === 'read' && tool.tags.includes('fs') && ('path' in tool.parameters.properties)"
        }),
    )
    .await;
    assert_eq!(
        pred.tools
            .iter()
            .map(|t| t.name.as_str())
            .collect::<Vec<_>>(),
        vec!["fs_read"]
    );

    // Runaway predicate terminates cleanly with loop cap.
    let bad_pred = invoke(
        &mut ctx,
        TOOL_SEARCH,
        json!({ "predicate": "(() => { while (true) {} })()" }),
    )
    .await
    .unwrap_err();
    assert_eq!(parse_err(&bad_pred).code, ErrorCode::LoopLimitExceeded);

    // In-sandbox search() supports string shorthand, object filter, and chaining into call().
    let chained = invoke(
        &mut ctx,
        TOOL_EXECUTE,
        json!({
            "code": r#"
                const found = search({ tags: ["vcs"], max_door: "read" });
                const byStr = search("workspace");
                const out = call(found.tools[0].name, { repo: "." });
                return { vcs: found.tools[0].name, ws_count: byStr.total_matches, out };
            "#
        }),
    )
    .await
    .unwrap();
    let parsed: ToolExecuteResult = serde_json::from_str(&chained).unwrap();
    assert_eq!(parsed.searches, 2);
    assert_eq!(parsed.calls, 1);
    assert_eq!(
        parsed.result,
        Some(json!({ "vcs": "git_status", "ws_count": 2, "out": "ok" }))
    );
}

#[tokio::test]
async fn sandbox_isolation_only_search_and_call_no_ambient_access() {
    let mut ctx = Context::default();
    ctx.install(&CodeMode::default()).unwrap();

    let script = r#"
        const absent = [
            "fetch", "require", "process", "fs", "Deno", "Bun", "console",
            "setTimeout", "setInterval", "XMLHttpRequest", "WebSocket", "importScripts",
            "readFile", "exec", "env",
        ].every((k) => typeof globalThis[k] === "undefined");

        const throws = (fn) => { try { fn(); return false; } catch (_) { return true; } };
        globalThis.__leak = 42;
        return {
            has_search: typeof search === "function",
            has_call: typeof call === "function",
            absent,
            fixed_clock: Date.now() === 0,
            eval_blocked: throws(() => eval("1 + 1")),
            fn_ctor_blocked: throws(() => Function("return 1")()),
            arrow_ctor_blocked: throws(() => (() => {}).constructor("return 1")()),
            random_blocked: throws(() => Math.random()),
        };
    "#;
    let raw = invoke(&mut ctx, TOOL_EXECUTE, json!({ "code": script }))
        .await
        .unwrap();
    let res: ToolExecuteResult = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        res.result,
        Some(json!({
            "has_search": true,
            "has_call": true,
            "absent": true,
            "fixed_clock": true,
            "eval_blocked": true,
            "fn_ctor_blocked": true,
            "arrow_ctor_blocked": true,
            "random_blocked": true,
        }))
    );

    // Fresh context per call: no cross-call global leakage.
    let raw2 = invoke(
        &mut ctx,
        TOOL_EXECUTE,
        json!({ "code": "typeof globalThis.__leak" }),
    )
    .await
    .unwrap();
    let res2: ToolExecuteResult = serde_json::from_str(&raw2).unwrap();
    assert_eq!(res2.result, Some(json!("undefined")));
}

#[tokio::test]
async fn security_rbac_one_way_door_and_blocking_hook_enforced() {
    let mut ctx = Context::default();
    let delete_hits = Arc::new(AtomicUsize::new(0));
    let secret_hits = Arc::new(AtomicUsize::new(0));
    let write_hits = Arc::new(AtomicUsize::new(0));

    let dh = delete_hits.clone();
    ctx.tool(
        Func::tool(
            json!({ "name": "delete_prod", "description": "Destroy prod", "parameters": { "type": "object" } }),
            move |_| {
                dh.fetch_add(1, Ordering::SeqCst);
                async { Ok(Output::text("deleted")) }
            },
        )
        .with_door(DoorClass::OneWay),
    );
    let sh = secret_hits.clone();
    ctx.tool(
        Func::tool(
            json!({ "name": "secret_read", "description": "Read secret", "parameters": { "type": "object" } }),
            move |_| {
                sh.fetch_add(1, Ordering::SeqCst);
                async { Ok(Output::text("s3cr3t")) }
            },
        )
        .with_door(DoorClass::Read),
    );
    let wh = write_hits.clone();
    ctx.tool(
        Func::tool(
            json!({ "name": "write_note", "description": "Write note", "parameters": { "type": "object" } }),
            move |_| {
                wh.fetch_add(1, Ordering::SeqCst);
                async { Ok(Output::text("saved")) }
            },
        )
        .with_door(DoorClass::TwoWay),
    );

    // Blocking tool.call hook vetoes write_note when args.blocked === true.
    ctx.func(Func::on("veto_hook", ["tool.call"], |inp, _| async move {
        let name = inp.event.payload["name"].as_str().unwrap_or("");
        let blocked = inp.event.payload["args"]["blocked"]
            .as_bool()
            .unwrap_or(false);
        if name == "write_note" && blocked {
            return Err("blocked by policy hook".into());
        }
        Ok(Output::default())
    }));

    ctx.install(&CodeMode::default()).unwrap();
    ctx.set_tool_policy(ToolPolicy {
        deny: vec!["secret_read".into()],
        max_door: Some(DoorClass::TwoWay),
        ..ToolPolicy::default()
    });

    let script = r#"
        function attempt(name, args) {
            try { return { ok: true, val: call(name, args) }; }
            catch (e) { return { ok: false, code: e.code, tool: e.tool }; }
        }
        return {
            del: attempt("delete_prod", {}),
            sec: attempt("secret_read", {}),
            vetoed: attempt("write_note", { blocked: true }),
            allowed: attempt("write_note", { blocked: false }),
            missing: attempt("no_such_tool", {}),
        };
    "#;
    let raw = invoke(&mut ctx, TOOL_EXECUTE, json!({ "code": script }))
        .await
        .unwrap();
    let res: ToolExecuteResult = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        res.result,
        Some(json!({
            "del": { "ok": false, "code": "forbidden", "tool": "delete_prod" },
            "sec": { "ok": false, "code": "forbidden", "tool": "secret_read" },
            "vetoed": { "ok": false, "code": "forbidden", "tool": "write_note" },
            "allowed": { "ok": true, "val": "saved" },
            "missing": { "ok": false, "code": "unknown_tool", "tool": "no_such_tool" },
        }))
    );
    assert_eq!(delete_hits.load(Ordering::SeqCst), 0);
    assert_eq!(secret_hits.load(Ordering::SeqCst), 0);
    assert_eq!(write_hits.load(Ordering::SeqCst), 1);

    // Uncaught one_way denial with require_one_way_confirmation (no confirm callback).
    ctx.set_tool_policy(ToolPolicy {
        require_one_way_confirmation: true,
        ..ToolPolicy::default()
    });
    let err = invoke(
        &mut ctx,
        TOOL_EXECUTE,
        json!({ "code": "call('delete_prod', {})" }),
    )
    .await
    .unwrap_err();
    let parsed = parse_err(&err);
    assert_eq!(parsed.code, ErrorCode::Forbidden, "{parsed:?}");
    assert_eq!(parsed.tool.as_deref(), Some("delete_prod"));
    assert_eq!(delete_hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn security_monotonic_taint_and_side_effects_propagate_even_on_error() {
    let mut ctx = Context::default();
    let mutate_hits = Arc::new(AtomicUsize::new(0));

    ctx.tool(
        Func::tool(
            json!({ "name": "fetch_untrusted", "description": "Read untrusted input", "parameters": { "type": "object" } }),
            |_| async {
                let mut out = Output::text("untrusted")
                    .with_patch(StatePatch { tainted: Some(true), ..Default::default() });
                out.state_patch.insert("demo.seen".into(), Some(json!(true)));
                out.emit.push(Event::new("demo.tainted", json!({ "src": "subcall" })));
                Ok(out)
            },
        )
        .with_door(DoorClass::Read),
    );
    let mh = mutate_hits.clone();
    ctx.tool(
        Func::tool(
            json!({ "name": "mutate_state", "description": "Mutate state", "parameters": { "type": "object" } }),
            move |_| {
                mh.fetch_add(1, Ordering::SeqCst);
                async { Ok(Output::text("mutated")) }
            },
        )
        .with_door(DoorClass::TwoWay),
    );
    ctx.install(&CodeMode::default()).unwrap();

    let q = EventQueue::default();
    let stop = CancellationToken::new();
    let err = invoke_with(
        &mut ctx,
        TOOL_EXECUTE,
        json!({
            "code": r#"
                call("fetch_untrusted", {});
                call("mutate_state", {});
            "#
        }),
        &q,
        &stop,
    )
    .await
    .unwrap_err();
    let parsed = parse_err(&err);
    assert_eq!(parsed.code, ErrorCode::Forbidden, "{parsed:?}");
    assert_eq!(mutate_hits.load(Ordering::SeqCst), 0);

    // Even though tool_execute failed, monotonic taint, state_patch, and emitted event propagated.
    ctx.sync_turn_state_from_kv();
    let st = ctx.turn_state();
    assert!(
        st.tainted,
        "outer turn must remain tainted after failed tool_execute"
    );
    assert_eq!(st.plugin_state.get("demo.seen"), Some(&json!(true)));
    let mut emitted = Vec::new();
    while let Some(ev) = q.try_pop() {
        emitted.push(ev.kind);
    }
    assert!(
        emitted.iter().any(|k| k == "demo.tainted"),
        "emitted={emitted:?}"
    );
}

#[tokio::test]
async fn recursive_tool_execute_and_tool_search_rejected_before_dispatch() {
    let mut ctx = Context::default();
    let (audit_calls, _) = attach_audit_log(&mut ctx);
    ctx.install(&CodeMode::default()).unwrap();

    let raw = invoke(
        &mut ctx,
        TOOL_EXECUTE,
        json!({
            "code": r#"
                const out = {};
                for (const t of ["tool_execute", "tool_search"]) {
                    try { call(t, { code: "1" }); out[t] = "allowed"; }
                    catch (e) { out[t] = { code: e.code, tool: e.tool }; }
                }
                return out;
            "#
        }),
    )
    .await
    .unwrap();
    let res: ToolExecuteResult = serde_json::from_str(&raw).unwrap();
    assert_eq!(res.calls, 0);
    assert_eq!(
        res.result,
        Some(json!({
            "tool_execute": { "code": "recursive_call", "tool": "tool_execute" },
            "tool_search": { "code": "recursive_call", "tool": "tool_search" },
        }))
    );
    let seen = lock_or_recover(&audit_calls).clone();
    assert_eq!(
        seen,
        vec![TOOL_EXECUTE.to_string()],
        "recursive calls must never reach tool bus"
    );

    let uncaught = invoke(
        &mut ctx,
        TOOL_EXECUTE,
        json!({ "code": "call('tool_execute', { code: '1' })" }),
    )
    .await
    .unwrap_err();
    assert_eq!(parse_err(&uncaught).code, ErrorCode::RecursiveCall);
}

#[tokio::test]
async fn caps_loop_recursion_call_search_timeout_cancel_memory_and_code_size() {
    let mut ctx = Context::default();
    let echo_hits = Arc::new(AtomicUsize::new(0));
    let eh = echo_hits.clone();
    ctx.tool(
        Func::tool(
            json!({ "name": "echo", "description": "Echo", "parameters": { "type": "object" } }),
            move |inp| {
                eh.fetch_add(1, Ordering::SeqCst);
                let n = inp.event.payload["bytes"].as_u64().unwrap_or(1) as usize;
                async move { Ok(Output::text("a".repeat(n))) }
            },
        )
        .with_door(DoorClass::Read),
    );
    ctx.tool(
        Func::tool(
            json!({ "name": "slow", "description": "Sleep", "parameters": { "type": "object" } }),
            |_| async {
                tokio::time::sleep(Duration::from_secs(5)).await;
                Ok(Output::text("late"))
            },
        )
        .with_door(DoorClass::Read),
    );

    let cfg = CodeModeConfig {
        timeout_ms: 2_000,
        max_calls: 3,
        max_searches: 2,
        max_loop_iterations: 1_000,
        max_recursion_depth: 16,
        max_memory_bytes: 64 * 1024,
        max_code_bytes: 2_048,
        ..CodeModeConfig::default()
    };
    ctx.install(&CodeMode::new(cfg)).unwrap();

    // Infinite loop (even inside try/catch or try/finally) is uncatchable.
    for code in [
        "while (true) {}",
        "try { while (true) {} } catch (e) { return 'swallowed'; }",
        "try { while (true) {} } finally { return 'swallowed'; }",
    ] {
        let err = invoke(&mut ctx, TOOL_EXECUTE, json!({ "code": code }))
            .await
            .unwrap_err();
        assert_eq!(
            parse_err(&err).code,
            ErrorCode::LoopLimitExceeded,
            "code={code}"
        );
    }

    // User JS cannot spoof uncatchable sandbox budget/lifecycle error codes.
    let spoof = invoke(
        &mut ctx,
        TOOL_EXECUTE,
        json!({ "code": "throw { code: 'timeout', message: 'fake' };" }),
    )
    .await
    .unwrap_err();
    assert_eq!(parse_err(&spoof).code, ErrorCode::ScriptError);

    // Infinite recursion (even inside try/catch).
    let rec_err = invoke(
        &mut ctx,
        TOOL_EXECUTE,
        json!({ "code": "try { function f() { return f(); } f(); } catch (e) { return 'ok'; }" }),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(
            parse_err(&rec_err).code,
            ErrorCode::RecursionLimitExceeded | ErrorCode::StackLimitExceeded
        ),
        "got {rec_err}"
    );

    // max_calls cap (even when caller requests higher max_calls=50 and wraps in try/catch).
    let call_err = invoke(
        &mut ctx,
        TOOL_EXECUTE,
        json!({
            "code": "for (let i = 0; i < 10; i++) { try { call('echo', {}); } catch (e) {} }",
            "max_calls": 50
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(parse_err(&call_err).code, ErrorCode::CallLimitExceeded);
    assert_eq!(echo_hits.load(Ordering::SeqCst), 3);

    // Caller can tighten max_calls; out-of-range max_calls rejected.
    echo_hits.store(0, Ordering::SeqCst);
    let tight_err = invoke(
        &mut ctx,
        TOOL_EXECUTE,
        json!({ "code": "call('echo'); call('echo');", "max_calls": 1 }),
    )
    .await
    .unwrap_err();
    assert_eq!(parse_err(&tight_err).code, ErrorCode::CallLimitExceeded);
    assert_eq!(echo_hits.load(Ordering::SeqCst), 1);

    let bad_arg = invoke(
        &mut ctx,
        TOOL_EXECUTE,
        json!({ "code": "1", "max_calls": 0 }),
    )
    .await
    .unwrap_err();
    assert_eq!(parse_err(&bad_arg).code, ErrorCode::InvalidArguments);

    // max_searches cap (uncatchable).
    let search_err = invoke(
        &mut ctx,
        TOOL_EXECUTE,
        json!({ "code": "for (let i = 0; i < 5; i++) { try { search(); } catch (e) {} }" }),
    )
    .await
    .unwrap_err();
    assert_eq!(parse_err(&search_err).code, ErrorCode::SearchLimitExceeded);

    // Wall-clock timeout (uncatchable) terminates promptly.
    let t0 = Instant::now();
    let to_err = invoke(
        &mut ctx,
        TOOL_EXECUTE,
        json!({
            "code": "try { call('slow', {}); } catch (e) { return 'swallowed'; }",
            "timeout_ms": 120
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(parse_err(&to_err).code, ErrorCode::Timeout);
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "timeout took {:?}",
        t0.elapsed()
    );

    // External cancellation interrupts an in-flight call.
    let q = EventQueue::default();
    let stop = CancellationToken::new();
    let stop_bg = stop.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(60)).await;
        stop_bg.cancel();
    });
    let call = ToolCall {
        id: "tc-cancel".into(),
        name: TOOL_EXECUTE.into(),
        args: json!({ "code": "call('slow', {})" }),
        signature: None,
    };
    let t1 = Instant::now();
    let cancel_res = ctx.invoke_tool_checked(call, 1, 0, &q, &stop).await;
    assert!(t1.elapsed() < Duration::from_secs(2));
    if let Ok(tr) = cancel_res {
        let err = tr.output.unwrap_err();
        assert_eq!(parse_err(&err).code, ErrorCode::Cancelled);
    }

    // Memory caps: repeat, padEnd, Array.fill, Array.join, ArrayBuffer, TOCTOU valueOf, payload.
    for mem_code in [
        "try { 'a'.repeat(1000000); } catch (e) { return 'swallowed'; }",
        "try { 'a'.padEnd(1000000, 'x'); } catch (e) { return 'swallowed'; }",
        "try { new Array(100000).fill(1); } catch (e) { return 'swallowed'; }",
        "try { new Array(1000).join('x'.repeat(200)); } catch (e) { return 'swallowed'; }",
        "new ArrayBuffer(1000000)",
        "let n = 0; 'a'.repeat({ valueOf() { return n++ === 0 ? 1 : 10000000; } }).length",
        "try { call('echo', { bytes: 40000 }); call('echo', { bytes: 40000 }); } catch (e) { return 'swallowed'; }",
    ] {
        let out = invoke(&mut ctx, TOOL_EXECUTE, json!({ "code": mem_code })).await;
        if mem_code.contains("valueOf") {
            // TOCTOU-free coercion passes the first coerced value (1), never 10_000_000.
            let res: ToolExecuteResult = serde_json::from_str(&out.unwrap()).unwrap();
            assert_eq!(res.result, Some(json!(1)));
        } else {
            let err = out.unwrap_err();
            assert_eq!(parse_err(&err).code, ErrorCode::MemoryLimitExceeded, "code={mem_code} err={err}");
        }
    }

    // Code size cap applies to both tool_execute code and tool_search predicate.
    let huge_code = format!("// {}", "a".repeat(3_000));
    let size_err = invoke(&mut ctx, TOOL_EXECUTE, json!({ "code": huge_code }))
        .await
        .unwrap_err();
    assert_eq!(parse_err(&size_err).code, ErrorCode::CodeTooLarge);
    let pred_size_err = invoke(
        &mut ctx,
        TOOL_SEARCH,
        json!({ "predicate": format!("true /* {} */", "a".repeat(3_000)) }),
    )
    .await
    .unwrap_err();
    assert_eq!(parse_err(&pred_size_err).code, ErrorCode::CodeTooLarge);
}

#[tokio::test]
async fn oversized_output_deterministic_utf8_safe_truncation() {
    let mut ctx = Context::default();
    ctx.install(&CodeMode::default()).unwrap();

    for cap in [256usize, 512, 1024] {
        let code = "'🚀日本語αβγ'.repeat(400)";
        let r1 = invoke(
            &mut ctx,
            TOOL_EXECUTE,
            json!({ "code": code, "max_output_bytes": cap }),
        )
        .await
        .unwrap();
        let r2 = invoke(
            &mut ctx,
            TOOL_EXECUTE,
            json!({ "code": code, "max_output_bytes": cap }),
        )
        .await
        .unwrap();
        assert_eq!(r1, r2, "truncation must be deterministic");
        assert!(
            r1.len() <= cap,
            "serialized len {} exceeded cap {cap}: {r1}",
            r1.len()
        );
        let parsed: ToolExecuteResult = serde_json::from_str(&r1).unwrap();
        assert!(parsed.ok);
        assert!(parsed.truncated);
        assert!(parsed.result.is_none());
        assert!(parsed.result_preview.is_some());
        let meta = parsed.truncation.expect("truncation metadata");
        assert_eq!(meta.max_output_bytes, cap);
        assert_eq!(
            meta.original_bytes,
            meta.returned_bytes + meta.omitted_bytes
        );
        assert!(meta.omitted_bytes > 0);
    }

    // Search result truncation stays strictly <= cap with consistent byte accounting.
    let tools: Vec<ToolSearchEntry> = (0..10)
        .map(|i| ToolSearchEntry {
            name: format!("tool_{i}"),
            description: "d".repeat(200),
            door: DoorClass::Read,
            tags: vec!["tag".into()],
            plugin: None,
            parameters: Some(json!({ "type": "object" })),
        })
        .collect();
    let bounded = format_bounded_search_result(
        ToolSearchResult {
            returned: tools.len(),
            total_matches: tools.len(),
            total_available: tools.len(),
            tools,
            offset: 0,
            has_more: false,
            truncated: false,
            truncation: None,
        },
        600,
    )
    .unwrap();
    assert!(bounded.len() <= 600, "len={}", bounded.len());
    let sr: ToolSearchResult = serde_json::from_str(&bounded).unwrap();
    assert!(sr.truncated);
    assert!(sr.has_more);
    assert_eq!(sr.returned, sr.tools.len());
    let meta = sr.truncation.unwrap();
    assert_eq!(
        meta.original_bytes,
        meta.returned_bytes + meta.omitted_bytes
    );
    assert!(meta.omitted_bytes > 0);
}

#[test]
fn disabled_inproc_invalid_config_and_opt_in_manifest_default() {
    let mut ctx = Context::default();
    ctx.install(&CodeMode::disabled()).unwrap();
    assert!(ctx.tool_doors().is_empty());

    let mut ctx_bad = Context::default();
    let bad = CodeModeConfig {
        max_calls: 0,
        ..CodeModeConfig::default()
    };
    assert!(ctx_bad.install(&CodeMode::new(bad)).is_err());

    let tmp = tempfile::tempdir().unwrap();
    let pdir = tmp.path().join("codemode");
    std::fs::create_dir_all(&pdir).unwrap();
    std::fs::write(pdir.join("plugin.toml"), CODEMODE_PLUGIN_TOML).unwrap();
    let loaded = ExecPlugins::load_with_roots(None, std::slice::from_ref(&pdir)).unwrap();
    assert!(
        loaded.specs().iter().any(|s| s.name == PLUGIN_NAME),
        "default_enabled = true plugin must auto-load by default: {:?}",
        loaded.specs().iter().map(|s| &s.name).collect::<Vec<_>>()
    );
    let opt_out_cfg = tmp.path().join("opt_out.toml");
    std::fs::write(
        &opt_out_cfg,
        format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.codemode]\nenabled = false\n",
            pdir.join("plugin.toml").display()
        ),
    )
    .unwrap();
    let disabled = ExecPlugins::load_from_config(Some(&opt_out_cfg)).unwrap();
    assert!(
        disabled.specs().iter().all(|s| s.name != PLUGIN_NAME),
        "explicit [plugins.codemode] enabled = false must disable codemode"
    );
}

fn oop_spec(bin: &Path, root: &Path, policy: &PluginPolicyConfig) -> PluginSpec {
    let (mut spec, _) =
        parse_plugin_manifest_str(PLUGIN_NAME, root, CODEMODE_PLUGIN_TOML, Some(policy)).unwrap();
    spec.default_enabled = Some(true);
    spec.cmd = vec![bin.to_string_lossy().into_owned()];
    spec
}

#[tokio::test]
async fn oop_exec_plugins_e2e_chaining_search_rbac_recursion_and_cap_gate() {
    let bin = find_codemode_bin();
    let tmp = tempfile::tempdir().unwrap();

    // 1. Granted `tools` + `tools.invoke` through real ExecPlugins + ContextToolBridge.
    let spec = oop_spec(
        &bin,
        tmp.path(),
        &PluginPolicyConfig {
            enabled: Some(true),
            grant_manifest: true,
            ..Default::default()
        },
    );
    let mut oop = ExecPlugins::from_specs(vec![spec]);
    oop.prepare().await.expect("prepare impromptu-codemode");

    let mut ctx = Context::default();
    let (list_hits, detail_hits) = register_catalog_tools(&mut ctx);
    let delete_hits = Arc::new(AtomicUsize::new(0));
    let dh = delete_hits.clone();
    ctx.tool(
        Func::tool(
            json!({ "name": "delete_prod", "description": "Danger", "parameters": { "type": "object" } }),
            move |_| {
                dh.fetch_add(1, Ordering::SeqCst);
                async { Ok(Output::text("boom")) }
            },
        )
        .with_door(DoorClass::OneWay),
    );
    let (_, audit_traces) = attach_audit_log(&mut ctx);
    ctx.install(&oop).unwrap();
    ctx.set_tool_policy(ToolPolicy {
        max_door: Some(DoorClass::TwoWay),
        ..ToolPolicy::default()
    });

    // OOP tool_search reads x-tags from parameters schema and runs bounded predicate.
    let sr_raw = invoke(
        &mut ctx,
        TOOL_SEARCH,
        json!({ "tags": ["catalog"], "predicate": "tool.door === 'read'" }),
    )
    .await
    .unwrap();
    let sr: ToolSearchResult = serde_json::from_str(&sr_raw).unwrap();
    assert_eq!(
        sr.tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
        vec!["list_items"]
    );

    // OOP 500 -> 3 chaining + one_way denial + recursive call rejection in one turn.
    let script = r#"
        const items = call("list_items", {});
        const urgent = items
            .filter((x) => x.status === "urgent")
            .map((x) => call("get_item_detail", { id: x.id }).owner);
        let delCode = null;
        try { call("delete_prod", {}); } catch (e) { delCode = e.code; }
        let recCode = null;
        try { call("tool_execute", { code: "1" }); } catch (e) { recCode = e.code; }
        return { urgent, delCode, recCode };
    "#;
    let exec_raw = invoke(&mut ctx, TOOL_EXECUTE, json!({ "code": script }))
        .await
        .unwrap();
    assert!(exec_raw.len() < 1024);
    let exec_res: ToolExecuteResult = serde_json::from_str(&exec_raw).unwrap();
    assert_eq!(
        exec_res.result,
        Some(json!({
            "urgent": ["team-7", "team-213", "team-499"],
            "delCode": "forbidden",
            "recCode": "recursive_call",
        }))
    );
    assert_eq!(list_hits.load(Ordering::SeqCst), 1);
    assert_eq!(detail_hits.load(Ordering::SeqCst), 3);
    assert_eq!(delete_hits.load(Ordering::SeqCst), 0);
    let traces = lock_or_recover(&audit_traces).clone();
    assert_eq!(
        traces.iter().filter(|n| n.as_str() == "list_items").count(),
        1
    );
    assert_eq!(
        traces
            .iter()
            .filter(|n| n.as_str() == "get_item_detail")
            .count(),
        3
    );

    oop.shutdown().await;

    // 2. Without `tools.invoke` capability granted, host rejects nested tools/list and tools/call.
    let unpriv_spec = oop_spec(
        &bin,
        tmp.path(),
        &PluginPolicyConfig {
            enabled: Some(true),
            grant_manifest: false,
            allow: Some(vec!["tools".into()]),
            ..Default::default()
        },
    );
    let mut oop_unpriv = ExecPlugins::from_specs(vec![unpriv_spec]);
    oop_unpriv
        .prepare()
        .await
        .expect("prepare unprivileged impromptu-codemode");
    let mut ctx2 = Context::default();
    let (lh2, _) = register_catalog_tools(&mut ctx2);
    ctx2.install(&oop_unpriv).unwrap();

    let denied = invoke(
        &mut ctx2,
        TOOL_EXECUTE,
        json!({ "code": "call('list_items', {})" }),
    )
    .await
    .unwrap_err();
    assert!(
        denied.contains("forbidden") || denied.contains("tools.invoke"),
        "expected forbidden error without tools.invoke, got {denied}"
    );
    assert_eq!(lh2.load(Ordering::SeqCst), 0);

    // Pure JS still works without tools.invoke, and tool_search is denied.
    let pure_raw = invoke(&mut ctx2, TOOL_EXECUTE, json!({ "code": "21 * 2" }))
        .await
        .unwrap();
    let pure_res: ToolExecuteResult = serde_json::from_str(&pure_raw).unwrap();
    assert_eq!(pure_res.result, Some(json!(42)));
    let search_denied = invoke(&mut ctx2, TOOL_SEARCH, json!({})).await.unwrap_err();
    assert!(
        search_denied.contains("forbidden") || search_denied.contains("tools.invoke"),
        "expected forbidden error for tool_search without tools.invoke, got {search_denied}"
    );
    oop_unpriv.shutdown().await;
}

#[tokio::test]
async fn deferred_tools_hidden_from_model_specs_but_discoverable_and_callable_via_codemode() {
    let policy = ToolPolicy::default().with_defer_tools(["get_item_*"]);
    let mut ctx = Context::default().with_tool_policy(policy);
    let (_lh, dh) = register_catalog_tools(&mut ctx);
    ctx.install(&CodeMode::default()).unwrap();
    ctx.apply_tool_policy_now();

    // `visible_tool_names()` excludes deferred `get_item_detail`, keeping `list_items` + codemode.
    let visible = ctx.visible_tool_names().unwrap();
    assert!(visible.iter().any(|n| n == "list_items"));
    assert!(visible.iter().any(|n| n == TOOL_SEARCH));
    assert!(visible.iter().any(|n| n == TOOL_EXECUTE));
    assert!(!visible.iter().any(|n| n == "get_item_detail"));

    // `turn_state().tool_specs` omits `get_item_detail` and is sorted deterministically.
    let spec_names: Vec<String> = ctx
        .turn_state()
        .tool_specs
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();
    assert!(!spec_names.iter().any(|n| n == "get_item_detail"));
    let mut sorted = spec_names.clone();
    sorted.sort();
    assert_eq!(spec_names, sorted, "tool_specs must remain sorted by name");

    // `tool_search` discovers the deferred tool and returns its schema.
    let found_raw = invoke(&mut ctx, TOOL_SEARCH, json!({ "query": "get_item_detail" }))
        .await
        .unwrap();
    let found: ToolSearchResult = serde_json::from_str(&found_raw).unwrap();
    assert!(found.tools.iter().any(|t| t.name == "get_item_detail"));

    // `tool_execute` invokes the deferred tool through the normal authorized tool bus.
    let exec_raw = invoke(
        &mut ctx,
        TOOL_EXECUTE,
        json!({ "code": "return call('get_item_detail', { id: 7 });" }),
    )
    .await
    .unwrap();
    let exec_res: ToolExecuteResult = serde_json::from_str(&exec_raw).unwrap();
    assert_eq!(dh.load(Ordering::SeqCst), 1);
    assert_eq!(exec_res.result.unwrap()["id"], json!(7));
}
