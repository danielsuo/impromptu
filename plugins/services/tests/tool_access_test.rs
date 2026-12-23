use impromptu_turn::{ContextTurnExt, FuncToolExt};
use impromptu_core::Func;
use impromptu_turn::DoorClass;
use impromptu_services::tool_access::{
    compile_tool_access, ensure_tool_grant_table, grant_tool_access, list_active_tool_grants,
    revoke_tool_grant, sync_tools_into_store, tool_node_id, GrantToolAccessReq, ToolGrantEffect,
    ToolProjectionSpec, TOOL_NODE_KIND,
};
use impromptu_store::{human_caller, store_caller, Caller, DEFAULT_HUMAN_PRINCIPAL};
use serde_json::json;

#[test]
fn sync_tools_projects_kind_tool_preserves_human_overrides_and_enforces_immutable_baselines() {
    let store = impromptu_store::in_memory_store();
    let plugin = store_caller();
    let human = human_caller();
    let agent = Caller::new("worker1");

    let mut f_read = Func::tool(
        json!({"name": "read_file", "description": "Read a file", "parameters": {"type": "object"}}),
        |_| async { Ok(impromptu_core::Output::text("ok")) },
    );
    f_read = f_read.with_door(DoorClass::Read);

    let mut f_shell = Func::tool(
        json!({"name": "run_shell_command", "description": "Run shell"}),
        |_| async { Ok(impromptu_core::Output::text("ok")) },
    );
    f_shell = f_shell.with_door(DoorClass::OneWay);

    let mut f_tier3 = Func::tool(
        json!({"name": "swarm_upgrade", "description": "Upgrade binary"}),
        |_| async { Ok(impromptu_core::Output::text("ok")) },
    );
    f_tier3 = f_tier3.with_door(DoorClass::OneWay);

    let specs = vec![
        ToolProjectionSpec::from_func(&f_read, None)
            .with_capabilities(["fs"])
            .with_default_roles(["chat", "worker"]),
        ToolProjectionSpec::from_func(&f_shell, Some("shell"))
            .with_capabilities(["shell"])
            .with_default_roles(["worker"]),
        ToolProjectionSpec::from_func(&f_tier3, Some("ops"))
            .with_capabilities(["ops"])
            .with_default_roles(["lead"])
            .with_tier3(true),
    ];

    // Agent caller cannot sync tools.
    assert!(sync_tools_into_store(&store, &agent, &specs).is_err());

    // Plugin caller projects kind="tool" nodes + source="plugin" tags.
    let rep1 = sync_tools_into_store(&store, &plugin, &specs).unwrap();
    assert_eq!(rep1.synced_nodes, 3);
    assert_eq!(rep1.updated_tags, 3);

    let read_node = store.node_get(&tool_node_id("read_file")).unwrap().unwrap();
    assert!(read_node.has_tag(TOOL_NODE_KIND));
    assert_eq!(read_node.body["door_floor"], "read");

    // Second run is idempotent with zero writes.
    let rep2 = sync_tools_into_store(&store, &plugin, &specs).unwrap();
    assert_eq!(rep2.synced_nodes, 0);
    assert_eq!(rep2.updated_tags, 0);

    // Human tightens read_file to risk:two-way and restricts role to reviewer only.
    store
        .node_add_tags(
            &human,
            &tool_node_id("read_file"),
            vec!["risk:two-way".into(), "role:reviewer".into()],
            None,
        )
        .unwrap();

    // Human tries to weaken Tier 3 tool with role:worker + override:allow; baseline must still block.
    store
        .node_add_tags(
            &human,
            &tool_node_id("swarm_upgrade"),
            vec!["role:worker".into(), "override:allow".into(), "risk:read".into()],
            None,
        )
        .unwrap();

    // Live evaluation immediately matches post-restart state: human `role:reviewer` supersedes
    // plugin `role:chat` / `role:worker` BEFORE restart sync runs.
    let read_tags_live = store.tag_entries(Some("tool:read_file"), None, None).unwrap();
    let eff_read_live = compile_tool_access(&specs[0], &read_tags_live);
    assert_eq!(eff_read_live.allowed_roles, std::collections::BTreeSet::from(["reviewer".to_string()]));

    // Human also adds override:deny:reviewer on read_file (verify survival across restart sync).
    store
        .node_add_tags(
            &human,
            &tool_node_id("read_file"),
            vec!["override:deny:reviewer".into()],
            None,
        )
        .unwrap();

    // Re-syncing as store preserves human overrides without overwriting or deleting them.
    let rep3 = sync_tools_into_store(&store, &plugin, &specs).unwrap();
    assert_eq!(rep3.synced_nodes, 0);
    assert!(rep3.preserved_human_tags >= 3);

    let read_tags = store.tag_entries(Some("tool:read_file"), None, None).unwrap();
    assert!(read_tags
        .iter()
        .any(|t| t.tag == "risk:two-way" && t.source == DEFAULT_HUMAN_PRINCIPAL));
    assert!(read_tags
        .iter()
        .any(|t| t.tag == "role:reviewer" && t.source == DEFAULT_HUMAN_PRINCIPAL));
    assert!(read_tags
        .iter()
        .any(|t| t.tag == "override:deny:reviewer" && t.source == DEFAULT_HUMAN_PRINCIPAL));

    let eff_read = compile_tool_access(&specs[0], &read_tags);
    assert_eq!(eff_read.door_floor, DoorClass::Read);
    assert_eq!(eff_read.effective_door, DoorClass::TwoWay);
    assert!(!eff_read.exposed_to_agents);
    assert!(eff_read.allowed_roles.is_empty());

    // Immutable DoorClass floor: risk:read without human override:allow cannot loosen OneWay.
    store
        .node_add_tags(&human, &tool_node_id("run_shell_command"), vec!["risk:read".into()], None)
        .unwrap();
    let shell_tags =
        store.tag_entries(Some("tool:run_shell_command"), None, None).unwrap();
    let eff_shell_locked = compile_tool_access(&specs[1], &shell_tags);
    assert_eq!(eff_shell_locked.effective_door, DoorClass::OneWay);

    // Explicit human override:allow loosens non-Tier-3 OneWay when paired with human risk:two-way.
    store
        .node_add_tags(
            &human,
            &tool_node_id("run_shell_command"),
            vec!["override:allow".into(), "risk:two-way".into()],
            None,
        )
        .unwrap();
    let shell_tags_2 =
        store.tag_entries(Some("tool:run_shell_command"), None, None).unwrap();
    let eff_shell_override = compile_tool_access(&specs[1], &shell_tags_2);
    assert_eq!(eff_shell_override.effective_door, DoorClass::TwoWay);

    // Tier 3 exclusion is strictly immutable even with human override:allow + role:worker.
    let tier3_tags = store.tag_entries(Some("tool:swarm_upgrade"), None, None).unwrap();
    let eff_tier3 = compile_tool_access(&specs[2], &tier3_tags);
    assert!(eff_tier3.tier3_owner_only);
    assert!(!eff_tier3.exposed_to_agents);
    assert!(eff_tier3.allowed_roles.is_empty());
    assert_eq!(eff_tier3.effective_door, DoorClass::OneWay);
}

#[test]
fn tool_grant_table_lives_outside_store_and_enforces_human_caller_and_ttl() {
    let store = impromptu_store::in_memory_store();
    ensure_tool_grant_table(&store).unwrap();
    let human = human_caller();
    let agent = Caller::new("worker1");
    let plugin = store_caller();

    // Non-human callers (both agent and plugin) cannot mint or revoke ToolGrants.
    for bad in [&agent, &plugin] {
        assert!(grant_tool_access(
            &store,
            bad,
            GrantToolAccessReq {
                principal: "worker1".into(),
                scope: "tool:run_shell_command".into(),
                ..Default::default()
            }
        )
        .is_err());
    }

    let g1 = grant_tool_access(
        &store,
        &human,
        GrantToolAccessReq {
            principal: "worker1".into(),
            scope: "tool:run_shell_command".into(),
            target: Some("cargo test".into()),
            effect: Some(ToolGrantEffect::Allow),
            reason: Some("run unit tests".into()),
            ttl_ms: Some(5_000),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(g1.principal, "worker1");
    assert_eq!(g1.granted_by, DEFAULT_HUMAN_PRINCIPAL);
    let exp = g1.expires_at.unwrap();

    // Active before expiry, absent after expiry.
    assert_eq!(list_active_tool_grants(&store, Some("worker1"), exp - 1).unwrap().len(), 1);
    assert!(list_active_tool_grants(&store, Some("worker1"), exp).unwrap().is_empty());

    // Agent cannot revoke human's grant.
    assert!(revoke_tool_grant(&store, &agent, &g1.id).is_err());
    assert!(revoke_tool_grant(&store, &human, &g1.id).unwrap());
    assert!(list_active_tool_grants(&store, Some("worker1"), exp - 1).unwrap().is_empty());
}

#[tokio::test]
async fn request_tool_access_interactive_and_headless_inbox_flow_and_reversibility() {
    use impromptu_core::{Context, Input};
    use impromptu_turn::ToolCall;
    use impromptu_services::{GetInput, InputResponse, ResourceScopeRule, ToolPolicy};
    use impromptu_services::tool_access::{
        new_session_grant_cache, register_request_tool_access, resolve_tool_access_inbox_node,
        store_runtime_allow, workspace_one_way_is_reversible, AoDDecision,
    };
    use impromptu_store::NodeQuery;
    use std::collections::BTreeSet;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    // 1. Reversibility classifier sanity checks (including P2 flag & unclosed-quote hardening).
    assert!(workspace_one_way_is_reversible("git status"));
    assert!(workspace_one_way_is_reversible("git diff --check"));
    assert!(workspace_one_way_is_reversible("cargo test --lib"));
    assert!(!workspace_one_way_is_reversible("rm -rf /"));
    assert!(!workspace_one_way_is_reversible("cargo test && rm -rf /"));
    assert!(!workspace_one_way_is_reversible("echo hi > out.txt"));
    assert!(!workspace_one_way_is_reversible("echo $(id)"));
    assert!(!workspace_one_way_is_reversible("git diff --output=/tmp/leak"));
    assert!(!workspace_one_way_is_reversible("git diff --ext-diff"));
    assert!(!workspace_one_way_is_reversible("git -c core.pager=sh log"));
    assert!(!workspace_one_way_is_reversible("echo \"unclosed"));

    let store = impromptu_store::in_memory_store();
    ensure_tool_grant_table(&store).unwrap();
    let plugin = store_caller();

    // Seed Tier 3 tool in Store.
    let mut f_tier3 = Func::tool(
        json!({"name": "swarm_upgrade", "description": "Upgrade"}),
        |_| async { Ok(impromptu_core::Output::text("ok")) },
    );
    f_tier3 = f_tier3.with_door(DoorClass::OneWay);
    sync_tools_into_store(
        &store,
        &plugin,
        &[ToolProjectionSpec::from_func(&f_tier3, Some("ops")).with_tier3(true)],
    )
    .unwrap();

    // 2. Interactive AoD flow: allow_once (one-shot consume), amend (persisted narrowed target),
    //    deny, Tier 3 refusal, and tainted turn refusal.
    let session_cache = new_session_grant_cache();
    let turn_step = Arc::new(AtomicUsize::new(0));
    let step_clone = turn_step.clone();
    let gi = GetInput::handler(move |_req| {
        let idx = step_clone.fetch_add(1, Ordering::Relaxed);
        async move {
            let value = match idx {
                0 => json!({"decision": "allow_once"}),
                1 => json!({"decision": "amend", "amended_target": "src/**", "ttl_secs": 300}),
                _ => json!({"decision": "deny"}),
            };
            Ok(InputResponse { value, parts: vec![] })
        }
    });

    let mut ctx = Context::default();
    register_request_tool_access(
        &mut ctx,
        store.clone(),
        session_cache.clone(),
        "worker1",
        gi,
        BTreeSet::new(),
    );
    let req_tool = ctx.funcs.iter().find(|f| f.name == "request_tool_access").unwrap().clone();

    let policy = ToolPolicy::default()
        .with_max_door(DoorClass::Read)
        .with_allow_resources([ResourceScopeRule::parse("write_file:docs/**").unwrap()])
        .with_runtime_allow(store_runtime_allow(
            store.clone(),
            Some(session_cache.clone()),
            "worker1",
        ));

    let st_arc = impromptu_turn::TurnState::default();
    let mk_inp = |args: serde_json::Value, c: Option<Arc<Context>>| { let i = Input::new("request_tool_access", impromptu_core::Event::new("tool", args), 1); match c { Some(ctx) => i.with_ctx(ctx), None => i } };

    // Call 0 -> allow_once for edit_file on Cargo.toml (consumed on 1st policy check!).
    let r0 = req_tool
        .invoke(
            mk_inp(
                json!({"tool": "edit_file", "action": "write", "target": "Cargo.toml", "reason": "bump version"}),
                None,
            ),
            None,
        )
        .await
        .unwrap();
    assert!(r0.as_text().unwrap().contains("allow_once"));
    let edit_cargo = ToolCall {
        id: "c1".into(),
        name: "edit_file".into(),
        args: json!({"path": "Cargo.toml"}),
        signature: None,
    };
    assert!(policy.check_call_with_door(&st_arc, &edit_cargo, DoorClass::TwoWay).await.is_ok());
    // Second use of the consumed allow_once grant fails.
    assert!(policy.check_call_with_door(&st_arc, &edit_cargo, DoorClass::TwoWay).await.is_err());

    // Call 1 -> amend to `src/**` (persisted in tool_grants).
    let r1 = req_tool
        .invoke(
            mk_inp(
                json!({"tool": "edit_file", "action": "write", "target": "**", "reason": "fix bug"}),
                None,
            ),
            None,
        )
        .await
        .unwrap();
    assert!(r1.as_text().unwrap().contains("amend"));
    let edit_src = ToolCall {
        id: "c2".into(),
        name: "edit_file".into(),
        args: json!({"path": "src/lib.rs"}),
        signature: None,
    };
    assert!(policy.check_call_with_door(&st_arc, &edit_src, DoorClass::TwoWay).await.is_ok());
    // Amended grant does NOT cover Cargo.toml.
    assert!(policy.check_call_with_door(&st_arc, &edit_cargo, DoorClass::TwoWay).await.is_err());

    // Call 2 -> deny returns anti-circumvention error.
    let err_deny = req_tool
        .invoke(
            mk_inp(json!({"tool": "run_shell_command", "reason": "need shell"}), None),
            None,
        )
        .await
        .unwrap_err();
    assert!(err_deny.contains("do NOT attempt to circumvent"), "{err_deny}");

    // Tier 3 and tainted turn requests are rejected immediately without invoking GetInput.
    let err_t3 = req_tool
        .invoke(
            mk_inp(json!({"tool": "swarm_upgrade", "reason": "upgrade"}), None),
            None,
        )
        .await
        .unwrap_err();
    assert!(err_t3.contains("Tier 3"), "{err_t3}");

    let mut tainted_ctx = Context::default();
    tainted_ctx.update_turn_state(|s| s.tainted = true);
    let tainted_arc = Arc::new(tainted_ctx);
    let err_taint = req_tool
        .invoke(
            mk_inp(json!({"tool": "edit_file", "reason": "edit"}), Some(tainted_arc)),
            None,
        )
        .await
        .unwrap_err();
    assert!(err_taint.contains("tainted"), "{err_taint}");

    // 3. Headless fallback creates kind="inbox" node; human resolves into ToolGrant.
    let mut ctx_bg = Context::default();
    register_request_tool_access(
        &mut ctx_bg,
        store.clone(),
        session_cache.clone(),
        "worker2",
        GetInput::reject_headless(),
        BTreeSet::new(),
    );
    let bg_tool = ctx_bg.funcs.iter().find(|f| f.name == "request_tool_access").unwrap().clone();
    let bg_out = bg_tool
        .invoke(
            mk_inp(
                json!({"tool": "run_shell_command", "action": "exec", "target": "cargo test", "reason": "verify"}),
                None,
            ),
            None,
        )
        .await
        .unwrap();
    let bg_json: serde_json::Value = serde_json::from_str(bg_out.as_text().unwrap()).unwrap();
    assert_eq!(bg_json["status"], "pending_human_approval");
    let inbox_id = bg_json["inbox_node_id"].as_str().unwrap();

    let inbox_nodes =
        store.node_query(NodeQuery { tags: vec!["inbox".into()], ..Default::default() }).unwrap();
    assert!(inbox_nodes.iter().any(|n| n.id == inbox_id
        && n.body["status"] == "pending"
        && n.tags == vec!["attention:decision", "inbox", "status:pending"]));

    // Non-human caller cannot resolve inbox node.
    assert!(resolve_tool_access_inbox_node(
        &store,
        &Caller::new("worker2"),
        inbox_id,
        AoDDecision::AllowSession,
        None,
        None,
    )
    .is_err());

    // Human resolves inbox node -> mints ToolGrant allowing `cargo test` for worker2.
    resolve_tool_access_inbox_node(
        &store,
        &human_caller(),
        inbox_id,
        AoDDecision::AllowSession,
        None,
        Some(600),
    )
    .unwrap();
    let resolved_inbox = store.node_get(inbox_id).unwrap().unwrap();
    assert_eq!(resolved_inbox.tags, vec!["inbox", "status:approved"]);
    assert_eq!(resolved_inbox.body["status"], "approved");
    assert!(store.events_since(0, None).unwrap().iter().any(|e| {
        e.kind == "tool_access.resolved"
            && e.target == inbox_id
            && e.payload["status"] == json!("approved")
    }));
    let w2_policy = ToolPolicy::default()
        .with_max_door(DoorClass::Read)
        .with_runtime_allow(store_runtime_allow(store.clone(), None, "worker2"));
    let cmd_ok = ToolCall {
        id: "c3".into(),
        name: "run_shell_command".into(),
        args: json!({"command": "cargo test --lib"}),
        signature: None,
    };
    let cmd_bad = ToolCall {
        id: "c4".into(),
        name: "run_shell_command".into(),
        args: json!({"command": "cargo test && rm -rf /"}),
        signature: None,
    };
    assert!(w2_policy.check_call_with_door(&st_arc, &cmd_ok, DoorClass::OneWay).await.is_ok());
    assert!(w2_policy.check_call_with_door(&st_arc, &cmd_bad, DoorClass::OneWay).await.is_err());

    // P0 #3: resolve_tool_access_inbox_node rejects forged kind, wildcard, invalid scope, Tier 3,
    // and never leaks grants on stale/duplicate resolution.
    let agent_caller = Caller::new("worker2");
    for (bad_id, bad_body) in [
        (
            "inbox_forged_kind",
            json!({"kind": "other", "status": "pending", "principal": "worker2", "scope": "tool:edit_file"}),
        ),
        (
            "inbox_wildcard",
            json!({"kind": "tool_access_request", "status": "pending", "principal": "worker2", "scope": "*"}),
        ),
        (
            "inbox_bad_scope",
            json!({"kind": "tool_access_request", "status": "pending", "principal": "worker2", "scope": "bogus:scope"}),
        ),
        (
            "inbox_tier3",
            json!({"kind": "tool_access_request", "status": "pending", "principal": "worker2", "scope": "tool:swarm_upgrade"}),
        ),
    ] {
        store
            .node_put(
                &agent_caller,
                impromptu_store::NodePutReq {
                    id: Some(bad_id.into()),
                    tags: vec!["inbox".into()],
                    body: bad_body,
                    expected_version: None,
                },
            )
            .unwrap();
        let before = list_active_tool_grants(&store, Some("worker2"), store.now_ms()).unwrap().len();
        assert!(resolve_tool_access_inbox_node(
            &store,
            &human_caller(),
            bad_id,
            AoDDecision::AllowSession,
            None,
            None,
        )
        .is_err());
        let after = list_active_tool_grants(&store, Some("worker2"), store.now_ms()).unwrap().len();
        assert_eq!(before, after, "{bad_id} must not leak ToolGrant");
    }

    // Re-resolving an already resolved inbox node fails cleanly without minting a second grant.
    let before_dup = list_active_tool_grants(&store, Some("worker2"), store.now_ms()).unwrap().len();
    assert!(resolve_tool_access_inbox_node(
        &store,
        &human_caller(),
        inbox_id,
        AoDDecision::AllowSession,
        None,
        None,
    )
    .is_err());
    let after_dup = list_active_tool_grants(&store, Some("worker2"), store.now_ms()).unwrap().len();
    assert_eq!(before_dup, after_dup);

    // P1 #4: Case-sensitive resource scope grants preserve path case.
    grant_tool_access(
        &store,
        &human_caller(),
        GrantToolAccessReq {
            principal: "worker_case".into(),
            scope: "write_file:Src/Foo.rs".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let case_policy = ToolPolicy::default()
        .with_max_door(DoorClass::Read)
        .with_runtime_allow(store_runtime_allow(store.clone(), None, "worker_case"));
    let exact_case = ToolCall {
        id: "c5".into(),
        name: "edit_file".into(),
        args: json!({"path": "Src/Foo.rs"}),
        signature: None,
    };
    let lower_case = ToolCall {
        id: "c6".into(),
        name: "edit_file".into(),
        args: json!({"path": "src/foo.rs"}),
        signature: None,
    };
    assert!(case_policy.check_call_with_door(&st_arc, &exact_case, DoorClass::TwoWay).await.is_ok());
    assert!(case_policy.check_call_with_door(&st_arc, &lower_case, DoorClass::TwoWay).await.is_err());
}

#[tokio::test]
async fn preflight_matches_live_policy_and_is_strictly_side_effect_free() {
    use impromptu_turn::{TurnState as State, ToolCall};
    use impromptu_services::ToolPolicy;
    use impromptu_services::tool_access::{
        new_session_grant_cache, preflight_tool, preflight_tools, would_refuse,
        PreflightRefusalCode, PreflightVerdict, SessionGrant, ToolAccessPolicy, ToolAccessRuntime,
    };
    use impromptu_services::PowerGroup;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let store = impromptu_store::in_memory_store();
    let plugin = store_caller();
    let human = human_caller();

    let mut f_read = Func::tool(json!({"name": "read_file"}), |_| async {
        Ok(impromptu_core::Output::text("ok"))
    });
    f_read = f_read.with_door(DoorClass::Read);
    let mut f_edit = Func::tool(json!({"name": "edit_file"}), |_| async {
        Ok(impromptu_core::Output::text("ok"))
    });
    f_edit = f_edit.with_door(DoorClass::TwoWay);
    let mut f_shell = Func::tool(json!({"name": "run_shell_command"}), |_| async {
        Ok(impromptu_core::Output::text("ok"))
    });
    f_shell = f_shell.with_door(DoorClass::OneWay);
    let mut f_tier3 = Func::tool(json!({"name": "swarm_upgrade"}), |_| async {
        Ok(impromptu_core::Output::text("ok"))
    });
    f_tier3 = f_tier3.with_door(DoorClass::OneWay);

    let specs = vec![
        ToolProjectionSpec::from_func(&f_read, Some("fs")).with_default_roles(["worker"]),
        ToolProjectionSpec::from_func(&f_edit, Some("fs")).with_default_roles(["worker"]),
        ToolProjectionSpec::from_func(&f_shell, Some("shell")).with_default_roles(["worker"]),
        ToolProjectionSpec::from_func(&f_tier3, Some("ops")).with_tier3(true),
    ];
    sync_tools_into_store(&store, &plugin, &specs).unwrap();

    // Human disables `edit_file` via tag override.
    store
        .node_add_tags(&human, &tool_node_id("edit_file"), vec!["disabled".into()], None)
        .unwrap();

    let prompt_count = Arc::new(AtomicUsize::new(0));
    let prompt_count_hook = prompt_count.clone();
    let session_grants = new_session_grant_cache();

    let base_policy = ToolPolicy::default()
        .deny(["blocked_tool"])
        .with_one_way_confirmation(true)
        .with_door_confirm(Arc::new(move |_tc, _door| {
            let prompt_count_hook = prompt_count_hook.clone();
            Box::pin(async move {
                prompt_count_hook.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        }));

    let runtime = ToolAccessRuntime::with_store(store.clone(), "worker1")
        .with_role("worker")
        .with_session_grants(session_grants.clone())
        .with_tool_specs(specs);
    let access_policy = ToolAccessPolicy::new(base_policy, runtime);

    let clean_app = State::default();
    let read_call = ToolCall {
        id: "p1".into(),
        name: "read_file".into(),
        args: json!({"path": "foo.rs"}),
        signature: None,
    };
    let edit_call = ToolCall {
        id: "p2".into(),
        name: "edit_file".into(),
        args: json!({"path": "foo.rs"}),
        signature: None,
    };
    let shell_call = ToolCall {
        id: "p3".into(),
        name: "run_shell_command".into(),
        args: json!({"command": "echo hi"}),
        signature: None,
    };
    let denied_call = ToolCall {
        id: "p4".into(),
        name: "blocked_tool".into(),
        args: json!({}),
        signature: None,
    };
    let tier3_call = ToolCall {
        id: "p5".into(),
        name: "swarm_upgrade".into(),
        args: json!({}),
        signature: None,
    };

    let head_before = store.head_seq().unwrap();
    let events_before = store.events_since(0, None).unwrap().len();

    // 1. Batch preflight and `would_refuse` / `preflight_tool` classify every case cleanly.
    let batch = preflight_tools(
        &access_policy,
        &clean_app,
        &[
            (read_call.clone(), DoorClass::Read),
            (edit_call.clone(), DoorClass::TwoWay),
            (shell_call.clone(), DoorClass::OneWay),
            (denied_call.clone(), DoorClass::Read),
            (tier3_call.clone(), DoorClass::OneWay),
        ],
    )
    .await;
    assert_eq!(batch[0], PreflightVerdict::Allowed);
    assert!(matches!(
        &batch[1],
        PreflightVerdict::WouldRefuse {
            code: PreflightRefusalCode::ToolDisabled,
            missing_elevation: None,
            ..
        }
    ));
    assert!(matches!(
        &batch[2],
        PreflightVerdict::WouldPrompt {
            power_group: Some(PowerGroup::ShellAndFiles),
            ..
        }
    ));
    assert!(matches!(
        &batch[3],
        PreflightVerdict::WouldRefuse {
            code: PreflightRefusalCode::PolicyDenyList,
            missing_elevation: None,
            ..
        }
    ));
    assert!(matches!(
        &batch[4],
        PreflightVerdict::WouldRefuse {
            code: PreflightRefusalCode::Tier3OwnerOnly,
            missing_elevation: None,
            ..
        }
    ));
    assert_eq!(
        would_refuse(&access_policy, &clean_app, &shell_call, DoorClass::OneWay).await,
        batch[2]
    );

    // Zero GetInput prompts, zero Store mutations, zero Audit events!
    assert_eq!(prompt_count.load(Ordering::SeqCst), 0);
    assert_eq!(store.head_seq().unwrap(), head_before);
    assert_eq!(store.events_since(0, None).unwrap().len(), events_before);

    // 2. One-shot (`allow_once`) session grant is NOT consumed by repeated preflight calls,
    //    and IS consumed once by live `check_call_live`.
    {
        let mut g = session_grants.lock().unwrap();
        g.push(SessionGrant {
            principal: "worker1".into(),
            scope: "tool:run_shell_command".into(),
            target: None,
            one_shot: true,
            consumed: false,
        });
    }
    assert_eq!(
        preflight_tool(&access_policy, &clean_app, &shell_call, DoorClass::OneWay).await,
        PreflightVerdict::Allowed
    );
    assert_eq!(
        preflight_tool(&access_policy, &clean_app, &shell_call, DoorClass::OneWay).await,
        PreflightVerdict::Allowed
    );
    assert_eq!(prompt_count.load(Ordering::SeqCst), 0);

    // Live call #1 succeeds without prompting and consumes the one-shot grant.
    assert!(access_policy
        .check_call_live(&clean_app, &shell_call, DoorClass::OneWay)
        .await
        .is_ok());
    assert_eq!(prompt_count.load(Ordering::SeqCst), 0);

    // After consumption, preflight accurately reverts to WouldPrompt, and live call #2 prompts.
    assert!(preflight_tool(&access_policy, &clean_app, &shell_call, DoorClass::OneWay)
        .await
        .is_would_prompt());
    assert!(access_policy
        .check_call_live(&clean_app, &shell_call, DoorClass::OneWay)
        .await
        .is_ok());
    assert_eq!(prompt_count.load(Ordering::SeqCst), 1);

    // 3. Tainted turn refuses OneWay/TwoWay while allowing Read, matching live enforcement.
    let tainted_app = State {
        tainted: true,
        ..State::default()
    };
    assert!(preflight_tool(&access_policy, &tainted_app, &read_call, DoorClass::Read)
        .await
        .is_allowed());
    assert!(access_policy
        .check_call_live(&tainted_app, &read_call, DoorClass::Read)
        .await
        .is_ok());
    let tainted_shell = preflight_tool(&access_policy, &tainted_app, &shell_call, DoorClass::OneWay).await;
    assert!(matches!(
        tainted_shell,
        PreflightVerdict::WouldRefuse {
            code: PreflightRefusalCode::TaintedTurn,
            missing_elevation: None,
            ..
        }
    ));
    assert!(access_policy
        .check_call_live(&tainted_app, &shell_call, DoorClass::OneWay)
        .await
        .is_err());

    // 4. Explicit Deny ToolGrant beats everything.
    grant_tool_access(
        &store,
        &human,
        GrantToolAccessReq {
            principal: "worker1".into(),
            scope: "tool:run_shell_command".into(),
            effect: Some(ToolGrantEffect::Deny),
            ..Default::default()
        },
    )
    .unwrap();
    let max_door_policy = ToolAccessPolicy::new(
        ToolPolicy::default().with_max_door(DoorClass::Read),
        ToolAccessRuntime::with_store(store.clone(), "worker1"),
    );
    let deny_v = max_door_policy
        .preflight_tool(&clean_app, &shell_call, DoorClass::OneWay)
        .await;
    assert!(matches!(
        deny_v,
        PreflightVerdict::WouldRefuse {
            code: PreflightRefusalCode::ExplicitDenyGrant,
            missing_elevation: None,
            ..
        }
    ));
    assert!(max_door_policy
        .check_call_live(&clean_app, &shell_call, DoorClass::OneWay)
        .await
        .is_err());

    // 5. Role restriction check (`role:*` tag mismatch).
    let wrong_role_rt = ToolAccessPolicy::new(
        ToolPolicy::default(),
        ToolAccessRuntime::with_store(store.clone(), "observer1")
            .with_role("reviewer")
            .with_tool_specs(vec![ToolProjectionSpec::from_func(&f_read, Some("fs"))
                .with_default_roles(["worker"])]),
    );
    let role_v = wrong_role_rt
        .preflight_tool(&clean_app, &read_call, DoorClass::Read)
        .await;
    assert!(matches!(
        role_v,
        PreflightVerdict::WouldRefuse {
            code: PreflightRefusalCode::RoleNotAllowed,
            ..
        }
    ));
    assert!(wrong_role_rt
        .check_call_live(&clean_app, &read_call, DoorClass::Read)
        .await
        .is_err());

    // 6. [Review #1 & #3] Unsynced `default_roles` & `session_grants` work without a `Store`.
    let no_store_specs = vec![ToolProjectionSpec::from_func(&f_read, Some("fs"))
        .with_default_roles(["worker"])];
    let no_store_allowed = ToolAccessPolicy::new(
        ToolPolicy::default(),
        ToolAccessRuntime::new("worker1")
            .with_role("worker")
            .with_tool_specs(no_store_specs.clone()),
    );
    assert_eq!(
        no_store_allowed
            .preflight_tool(&clean_app, &read_call, DoorClass::Read)
            .await,
        PreflightVerdict::Allowed
    );
    assert!(no_store_allowed
        .check_call_live(&clean_app, &read_call, DoorClass::Read)
        .await
        .is_ok());

    let no_store_denied_role = ToolAccessPolicy::new(
        ToolPolicy::default(),
        ToolAccessRuntime::new("observer1")
            .with_role("reviewer")
            .with_tool_specs(no_store_specs),
    );
    assert!(matches!(
        no_store_denied_role
            .preflight_tool(&clean_app, &read_call, DoorClass::Read)
            .await,
        PreflightVerdict::WouldRefuse {
            code: PreflightRefusalCode::RoleNotAllowed,
            ..
        }
    ));

    // `effective_tool_policy()` honors `session_grants` even when `store` is `None`.
    let mem_grants = new_session_grant_cache();
    mem_grants.lock().unwrap().push(SessionGrant {
        principal: "worker_mem".into(),
        scope: "tool:run_shell_command".into(),
        target: None,
        one_shot: false,
        consumed: false,
    });
    let mem_policy = ToolAccessPolicy::new(
        ToolPolicy::default().with_max_door(DoorClass::Read),
        ToolAccessRuntime::new("worker_mem").with_session_grants(mem_grants),
    );
    assert!(mem_policy.runtime.runtime_allow_fn().is_some());
    assert_eq!(
        mem_policy
            .preflight_tool(&clean_app, &shell_call, DoorClass::OneWay)
            .await,
        PreflightVerdict::Allowed
    );
    assert!(mem_policy
        .effective_tool_policy()
        .check_call_with_door(&clean_app, &shell_call, DoorClass::OneWay)
        .await
        .is_ok());

    // 7. [Review #2] Explicit persisted `ToolGrant::Deny` blocks even statically-allowed
    //    `Read`/`TwoWay` tools under `ToolPolicy::default()` and `one_way_allow`.
    grant_tool_access(
        &store,
        &human,
        GrantToolAccessReq {
            principal: "worker_deny_static".into(),
            scope: "tool:read_file".into(),
            effect: Some(ToolGrantEffect::Deny),
            ..Default::default()
        },
    )
    .unwrap();
    grant_tool_access(
        &store,
        &human,
        GrantToolAccessReq {
            principal: "worker_deny_static".into(),
            scope: "tool:run_shell_command".into(),
            effect: Some(ToolGrantEffect::Deny),
            ..Default::default()
        },
    )
    .unwrap();
    let static_allow_pol = ToolAccessPolicy::new(
        ToolPolicy::default().allow_one_way(["run_shell_command"]),
        ToolAccessRuntime::with_store(store.clone(), "worker_deny_static"),
    );
    assert!(matches!(
        static_allow_pol
            .preflight_tool(&clean_app, &read_call, DoorClass::Read)
            .await,
        PreflightVerdict::WouldRefuse {
            code: PreflightRefusalCode::ExplicitDenyGrant,
            missing_elevation: None,
            ..
        }
    ));
    assert!(static_allow_pol
        .check_call_live(&clean_app, &read_call, DoorClass::Read)
        .await
        .is_err());
    assert!(matches!(
        static_allow_pol
            .preflight_tool(&clean_app, &shell_call, DoorClass::OneWay)
            .await,
        PreflightVerdict::WouldRefuse {
            code: PreflightRefusalCode::ExplicitDenyGrant,
            missing_elevation: None,
            ..
        }
    ));
    assert!(static_allow_pol
        .check_call_live(&clean_app, &shell_call, DoorClass::OneWay)
        .await
        .is_err());
}

#[tokio::test]
async fn request_tool_access_preflights_unregistered_allowed_and_escalatable_tools() {
    use impromptu_core::{Context, Input};
    use impromptu_turn::{ContextToolExt, ToolCall};
    use impromptu_services::{ResourceScopeRule, ToolPolicy};
    use impromptu_services::input_bridge::store_get_input_handler;
    use impromptu_services::tool_access::{
        new_session_grant_cache, register_request_tool_access, store_runtime_allow,
        PreflightVerdict, ToolAccessPolicy, ToolAccessRuntime,
    };
    use impromptu_store::{in_memory_store, CommitOp, NodeQuery};
    use std::collections::BTreeSet;
    use std::sync::Arc;
    use std::time::Duration;

    let store = in_memory_store();
    ensure_tool_grant_table(&store).unwrap();
    let tier3_fn = Func::tool(
        json!({"name": "swarm_upgrade", "description": "u", "parameters": {"type": "object"}}),
        |_| async { Ok(impromptu_core::Output::text("ok")) },
    )
    .with_door(DoorClass::OneWay);
    sync_tools_into_store(
        &store,
        &human_caller(),
        &[ToolProjectionSpec::from_func(&tier3_fn, None).with_tier3(true)],
    )
    .unwrap();

    let session_grants = new_session_grant_cache();
    let gi = store_get_input_handler(store.clone(), "worker4", None);
    let mut ctx = Context::default();
    // Register read_file (Read), edit_file (TwoWay), locked_deny (TwoWay), and run_shell_command (OneWay);
    // intentionally omit `grep` and `glob` to reproduce an unloaded plugin tool call.
    for (name, door) in [
        ("read_file", DoorClass::Read),
        ("edit_file", DoorClass::TwoWay),
        ("locked_deny", DoorClass::TwoWay),
        ("run_shell_command", DoorClass::OneWay),
    ] {
        ctx.tool(
            Func::tool(
                json!({"name": name, "description": name, "parameters": {"type": "object"}}),
                |_| async { Ok(impromptu_core::Output::text("ok")) },
            )
            .with_door(door),
        );
    }
    register_request_tool_access(
        &mut ctx,
        store.clone(),
        session_grants.clone(),
        "worker4",
        gi.clone(),
        BTreeSet::new(),
    );

    let policy = ToolPolicy::default()
        .deny(["locked_deny"])
        .with_allow_resources([ResourceScopeRule::parse("write_file:docs/**").unwrap()])
        .with_deny_resources([
            ResourceScopeRule::parse("read_file:**/.env").unwrap(),
            ResourceScopeRule::parse("exec:rm -rf").unwrap(),
        ])
        .with_one_way_confirmation(true)
        .with_door_confirm(gi.into_door_confirm())
        .with_runtime_allow(store_runtime_allow(
            store.clone(),
            Some(session_grants.clone()),
            "worker4",
        ));
    let specs: Vec<ToolProjectionSpec> = ctx
        .funcs
        .iter()
        .filter(|f| f.is_tool())
        .map(|f| ToolProjectionSpec::from_func(f, None))
        .collect();
    let access_policy = ToolAccessPolicy::new(
        policy,
        ToolAccessRuntime::with_store(store.clone(), "worker4")
            .with_session_grants(session_grants)
            .with_tool_specs(specs),
    );
    ctx.extensions.insert(access_policy.clone());

    let req_tool = ctx.funcs.iter().find(|f| f.name == "request_tool_access").unwrap().clone();
    let ctx_arc = Arc::new(ctx);
    let call_aod = |args: serde_json::Value| {
        let inp = Input::new("request_tool_access", impromptu_core::Event::new("tool", args), 1)
            .with_ctx(ctx_arc.clone());
        req_tool.invoke(inp, None)
    };
    let inbox_count = || {
        store
            .node_query(NodeQuery {
                tags: vec!["inbox".into()],
                ..Default::default()
            })
            .unwrap()
            .len()
    };

    // 1. Unregistered tools & self-escalation fail fast without creating inbox prompts or blocking 300s.
    for missing in ["grep", "glob", "request_tool_access"] {
        let err = tokio::time::timeout(
            Duration::from_secs(1),
            call_aod(json!({
                "tool": missing,
                "action": "read",
                "target": "/workspace/project",
                "reason": "inspect repo"
            })),
        )
        .await
        .expect("unregistered tool must not block waiting for human input")
        .unwrap_err();
        assert!(err.contains(missing), "unexpected error for {missing}: {err}");
    }
    assert_eq!(inbox_count(), 0, "unregistered tools must emit zero inbox requests");

    // 2. Non-escalatable hard denials (policy deny list, deny_resources, & Tier 3 owner-only) fail fast.
    for args in [
        json!({"tool": "locked_deny", "reason": "need denied tool"}),
        json!({"tool": "swarm_upgrade", "reason": "need tier3 tool"}),
        json!({"tool": "read_file", "action": "read", "target": "secrets/.env", "reason": "read env"}),
        json!({"tool": "run_shell_command", "action": "read", "target": "rm -rf /tmp/x", "reason": "mismatched action still probes exec"}),
    ] {
        let err = tokio::time::timeout(Duration::from_secs(1), call_aod(args.clone()))
            .await
            .expect("hard-denied tool must not block on inbox")
            .unwrap_err();
        assert!(err.contains("do NOT attempt to circumvent"), "{args}: {err}");
    }
    assert_eq!(inbox_count(), 0, "hard-denied tools must emit zero inbox requests");

    // 3. Already-allowed Read (scoped or unscoped) & in-scope TwoWay tools return `already_allowed` with zero inbox prompts.
    for args in [
        json!({"tool": "read_file", "reason": "inspect any non-denied file"}),
        json!({"tool": "read_file", "action": "read", "target": "src/lib.rs", "reason": "inspect"}),
        json!({"tool": "edit_file", "action": "write", "target": "docs/guide.md", "reason": "update doc"}),
    ] {
        let out = tokio::time::timeout(Duration::from_secs(1), call_aod(args.clone()))
            .await
            .expect("already-allowed tool must not block on inbox")
            .unwrap();
        let body: serde_json::Value = serde_json::from_str(out.as_text().unwrap()).unwrap();
        assert_eq!(body["status"], "already_allowed", "{args}: {body}");
    }
    assert_eq!(inbox_count(), 0, "already-allowed tools must emit zero inbox requests");

    // 4. Out-of-scope TwoWay write (`src/lib.rs`), unscoped `edit_file` (still bounded by `write_file:docs/**`),
    //    and OneWay tool (`run_shell_command`) STILL require explicit human approval through the Inbox.
    for (idx, (args, decision)) in [
        (
            json!({"tool": "edit_file", "action": "write", "target": "src/lib.rs", "reason": "patch src"}),
            "allow_once",
        ),
        (
            json!({"tool": "edit_file", "reason": "unscoped write access"}),
            "deny",
        ),
        (
            json!({"tool": "run_shell_command", "action": "exec", "target": "cargo test", "reason": "run suite"}),
            "allow_once",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let store_bg = store.clone();
        let expected_total = idx + 1;
        let resolver = tokio::spawn(async move {
            let pending = loop {
                let nodes = store_bg
                    .node_query(NodeQuery {
                        tags: vec!["inbox".into()],
                        ..Default::default()
                    })
                    .unwrap();
                if let Some(n) = nodes.into_iter().find(|n| n.body["status"] == "pending") {
                    break n;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            };
            let mut body = pending.body.clone();
            body["status"] = json!("responded");
            body["response"] = json!({"value": {"decision": decision}});
            store_bg
                .commit(
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(pending.id),
                        tags: vec!["inbox".into()],
                        owner: "human:owner".into(),
                        body,
                    }],
                )
                .unwrap();
        });
        let res = tokio::time::timeout(Duration::from_secs(3), call_aod(args.clone()))
            .await
            .expect("escalatable tool must resolve once human responds");
        resolver.await.unwrap();
        if decision == "deny" {
            let err = res.unwrap_err();
            assert!(err.contains("human denied request_tool_access"), "{args}: {err}");
        } else {
            let out = res.unwrap();
            let body: serde_json::Value = serde_json::from_str(out.as_text().unwrap()).unwrap();
            assert_eq!(body["status"], "granted", "{args}: {body}");
        }
        assert_eq!(inbox_count(), expected_total);
    }

    // 5. When the human records an explicit `Deny` `ToolGrant` for `edit_file`, `request_tool_access`
    //    fails fast without spamming the human's Inbox (explicit `Deny` cannot be unlocked by AoD).
    let deny_grant = grant_tool_access(
        &store,
        &human_caller(),
        GrantToolAccessReq {
            id: None,
            principal: "worker4".into(),
            scope: "tool:edit_file".into(),
            target: None,
            effect: Some(ToolGrantEffect::Deny),
            reason: Some("lock edit_file".into()),
            ttl_ms: Some(60_000),
        },
    )
    .unwrap();
    let repeat_err = tokio::time::timeout(
        Duration::from_secs(1),
        call_aod(json!({"tool": "edit_file", "reason": "ask again under explicit deny grant"})),
    )
    .await
    .expect("explicit deny grant must not re-prompt inbox")
    .unwrap_err();
    assert!(repeat_err.contains("do NOT attempt to circumvent"), "{repeat_err}");
    assert_eq!(inbox_count(), 3, "request under explicit deny grant must emit zero new inbox items");

    // Revoke the explicit deny grant and confirm the earlier scoped `allow_once` unlocks `src/lib.rs` once.
    revoke_tool_grant(&store, &human_caller(), &deny_grant.id).unwrap();

    // Granted `allow_once` unlocks the exact scoped calls once, then reverts to refusing/prompting.
    let app = impromptu_turn::TurnState::default();
    let edit_src = ToolCall {
        id: "e1".into(),
        name: "edit_file".into(),
        args: json!({"path": "src/lib.rs"}),
        signature: None,
    };
    let shell_test = ToolCall {
        id: "s1".into(),
        name: "run_shell_command".into(),
        args: json!({"command": "cargo test"}),
        signature: None,
    };
    assert!(access_policy.check_call_live(&app, &edit_src, DoorClass::TwoWay).await.is_ok());
    assert!(access_policy.check_call_live(&app, &edit_src, DoorClass::TwoWay).await.is_err());
    assert!(access_policy.check_call_live(&app, &shell_test, DoorClass::OneWay).await.is_ok());
    assert!(matches!(
        access_policy.preflight_call(&app, &shell_test).await,
        PreflightVerdict::WouldPrompt { .. }
    ));
}

#[tokio::test]
async fn tool_authorizer_dry_run_never_invokes_confirm_one_way() {
    use impromptu_turn::ToolCall;
    use impromptu_services::{ToolAccessPolicy, ToolAccessRuntime, ToolPolicy};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    let confirm_calls = Arc::new(AtomicUsize::new(0));
    let confirm_c = Arc::clone(&confirm_calls);
    let mut policy = ToolPolicy::default().allow(["run_shell_command"]);
    policy.require_one_way_confirmation = true;
    policy.confirm_one_way = Some(Arc::new(move |_, _| {
        confirm_c.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }));

    let access_policy = ToolAccessPolicy::new(policy, ToolAccessRuntime::default());
    let authorizer: &dyn impromptu_turn::ToolAuthorizer = &access_policy;
    let state = impromptu_turn::TurnState::default();
    let call = ToolCall {
        id: "dry-1".into(),
        name: "run_shell_command".into(),
        args: json!({"command": "echo hi"}),
        signature: None,
    };

    let err = authorizer
        .check_call_dry_run(&state, &call, DoorClass::OneWay)
        .await
        .expect_err("dry-run must refuse OneWay tool requiring confirmation");
    assert!(err.contains("requires interactive confirmation"), "got: {err}");
    assert_eq!(
        confirm_calls.load(Ordering::SeqCst),
        0,
        "confirm_one_way must never run during ToolAuthorizer::check_call_dry_run"
    );
}

#[test]
fn tool_access_filter_visible_preserves_tier3_exclusion_without_codemode() {
    use impromptu_services::{ToolAccessPolicy, ToolAccessRuntime, ToolPolicy};
    use impromptu_turn::ToolAuthorizer;
    use std::collections::BTreeMap;

    let specs = vec![
        ToolProjectionSpec {
            name: "read_file".into(),
            description: "Read".into(),
            schema: Some(json!({"type": "object"})),
            plugin: Some("fs".into()),
            capabilities: vec![],
            door_floor: DoorClass::Read,
            default_roles: vec![],
            tier3_owner_only: false,
        },
        ToolProjectionSpec {
            name: "agent_upsert".into(),
            description: "Admin".into(),
            schema: Some(json!({"type": "object"})),
            plugin: Some("swarm".into()),
            capabilities: vec![],
            door_floor: DoorClass::OneWay,
            default_roles: vec![],
            tier3_owner_only: true,
        },
    ];
    let runtime = ToolAccessRuntime::new("chat").with_role("chat").with_tool_specs(specs);
    let access_policy = ToolAccessPolicy::new(ToolPolicy::default(), runtime);
    let doors = BTreeMap::from([
        ("read_file".to_string(), DoorClass::Read),
        ("agent_upsert".to_string(), DoorClass::OneWay),
    ]);
    let state = impromptu_turn::TurnState::default();
    let vis = access_policy
        .filter_visible_tool_names(&state, &doors)
        .expect("ToolAccessPolicy must return Some(visible) even when codemode is absent");
    assert!(vis.contains(&"read_file".to_string()));
    assert!(
        !vis.contains(&"agent_upsert".to_string()),
        "Tier-3 owner-only tool must stay hidden when codemode is absent: {vis:?}"
    );
}


