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
        (
            "inbox_net_star",
            json!({"kind": "tool_access_request", "status": "pending", "principal": "worker2", "action": "net", "scope": "net:*"}),
        ),
        (
            "inbox_net_tld",
            json!({"kind": "tool_access_request", "status": "pending", "principal": "worker2", "action": "net", "scope": "net:*.com"}),
        ),
        (
            "inbox_net_midglob",
            json!({"kind": "tool_access_request", "status": "pending", "principal": "worker2", "action": "net", "scope": "net:foo*bar.com"}),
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
            grant_id: None,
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
        grant_id: None,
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
        new_session_grant_cache, register_request_tool_access, resolve_tool_access_inbox_node,
        store_runtime_allow, AoDDecision, PreflightVerdict, ToolAccessPolicy, ToolAccessRuntime,
    };
    use impromptu_store::{in_memory_store, NodeQuery};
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
            assert!(
                pending.id.starts_with("inbox_aod"),
                "expected inbox_aod* node, got {}",
                pending.id
            );
            assert_eq!(pending.body["kind"], "tool_access_request");
            resolve_tool_access_inbox_node(
                &store_bg,
                &human_caller(),
                &pending.id,
                AoDDecision::parse(decision).unwrap(),
                None,
                None,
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
            ..Default::default()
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

#[test]
fn net_grant_target_normalization_matching_and_command_sanitization() {
    use impromptu_services::tool_access::{sanitize_aod_command, MAX_AOD_COMMAND_CHARS};
    use impromptu_services::{
        any_rule_denies_access, net_deny_matches_target, net_grant_covers_target,
        normalize_net_grant_target, rules_allow_access, ResourceAction, ResourceScopeRule,
        ToolResourceAccess,
    };

    for (raw, want) in [
        ("api.github.com", "api.github.com"),
        ("  API.GitHub.COM. ", "api.github.com"),
        ("https://api.github.com/repos", "api.github.com"),
        ("HTTP://Api.Example.com:8443/v1/items?token=abc#top", "api.example.com"),
        ("*.github.com", "*.github.com"),
        ("*.Sub.Example.COM.", "*.sub.example.com"),
        ("localhost", "localhost"),
        ("93.184.216.34", "93.184.216.34"),
        ("2001:0DB8::1", "2001:db8::1"),
        ("https://[2001:0db8::1]:443/health", "2001:db8::1"),
        ("https://93.184.216.34:8080/ok", "93.184.216.34"),
        ("bücher.example", "xn--bcher-kva.example"),
    ] {
        assert_eq!(
            normalize_net_grant_target(raw).unwrap_or_else(|e| panic!("{raw:?} failed: {e}")),
            want,
            "input={raw:?}"
        );
    }

    let long_label = format!("{}.example.com", "a".repeat(64));
    let long_host = format!(
        "{}.{}.{}.{}.example.com",
        "a".repeat(60),
        "b".repeat(60),
        "c".repeat(60),
        "d".repeat(60)
    );
    let long_wildcard = format!("*.{}.{}.{}.{}.com", "a".repeat(62), "b".repeat(62), "c".repeat(62), "d".repeat(62));
    for bad in [
        "",
        "   ",
        "*",
        "*.",
        "*.com",
        "*.com.",
        "foo*bar.com",
        "example.*",
        "a.*.example.com",
        "*.*.example.com",
        "*.168.1.1",
        "*.2001:db8::1",
        "api?.example.com",
        "api[0].example.com",
        "[2001:db8::1]",
        "https://user:pass@example.com",
        "https://user@example.com/path",
        "https://@example.com/path",
        "user@example.com",
        "api.github.com/repos",
        "api.github.com#frag",
        "api.github.com:443",
        "ftp://example.com/file",
        "ssh://example.com",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "https://",
        "https://*.example.com/path",
        "https://evil.example\\@good.example/",
        "https://ex%61mple.com/",
        "https://0x7f000001/",
        "0x7f000001",
        "127.1",
        "example.123",
        "example..com",
        "example.com..",
        ".example.com",
        "-bad.example.com",
        "bad-.example.com",
        "bad_host.example.com",
        "api.example.com evil.example",
        "api.example.com\n",
        "api.\x00example.com",
        long_label.as_str(),
        long_host.as_str(),
        long_wildcard.as_str(),
    ] {
        let err = normalize_net_grant_target(bad)
            .expect_err(&format!("expected {bad:?} to be rejected"));
        assert!(!err.contains("user:pass"), "userinfo leaked in error: {err}");
    }

    // Strict allow-mode matching (no apex match on `*.suffix`, no glob_match fallback).
    assert!(net_grant_covers_target("*.example.com", "a.example.com"));
    assert!(net_grant_covers_target("*.example.com", "a.b.example.com"));
    assert!(net_grant_covers_target("*.example.com", "*.example.com"));
    assert!(net_grant_covers_target("*.example.com", "*.sub.example.com"));
    assert!(!net_grant_covers_target("*.example.com", "example.com"));
    assert!(!net_grant_covers_target("*.example.com", "badexample.com"));
    assert!(!net_grant_covers_target("*.sub.example.com", "*.example.com"));
    assert!(net_grant_covers_target("example.com", "example.com"));
    assert!(!net_grant_covers_target("example.com", "a.example.com"));
    assert!(!net_grant_covers_target("*", "example.com"));
    assert!(!net_grant_covers_target("*.com", "example.com"));
    assert!(!net_grant_covers_target("foo*bar.com", "fooxbar.com"));

    let acc = |raw_target: &str| ToolResourceAccess {
        action: ResourceAction::Net,
        raw_target: raw_target.into(),
    };
    let broad_allow = [
        ResourceScopeRule::parse("net:*").unwrap(),
        ResourceScopeRule::parse("net:*.com").unwrap(),
        ResourceScopeRule::parse("net:foo*bar.org").unwrap(),
    ];
    assert!(!rules_allow_access(&broad_allow, "fetch", &acc("https://example.com")));
    assert!(!rules_allow_access(&broad_allow, "fetch", &acc("https://fooxbar.org")));
    let strict_allow = [ResourceScopeRule::parse("net:*.github.com").unwrap()];
    assert!(rules_allow_access(&strict_allow, "fetch", &acc("api.github.com:443")));
    assert!(!rules_allow_access(&strict_allow, "fetch", &acc("https://github.com")));
    assert!(!rules_allow_access(&strict_allow, "fetch", &acc("https://u:p@api.github.com")));

    // Broad operator deny rules stay active, catch wildcard overlap, and fail closed on malformed targets.
    assert!(net_deny_matches_target("*", "api.example.com"));
    assert!(net_deny_matches_target("*.com", "api.example.com"));
    assert!(net_deny_matches_target("*.com", "*.example.com"));
    assert!(net_deny_matches_target("secret.example.com", "*.example.com"));
    assert!(net_deny_matches_target("*.secret.example.com", "*.example.com"));
    assert!(!net_deny_matches_target("*.example.com", "example.com"));
    assert!(net_deny_matches_target("*.evil*.com", "a.evil1.com"));
    assert!(net_deny_matches_target("blocked.example", "https://u:p@blocked.example/x"));
    assert!(net_deny_matches_target("blocked.example", "bad host with spaces"));
    let deny_rules = [ResourceScopeRule::parse("net:*.blocked").unwrap()];
    assert!(any_rule_denies_access(&deny_rules, "run_shell_command", &acc("api.blocked")));

    // Command preview sanitization: trim, collapse control chars, scrub URL userinfo, cap at 512 chars.
    assert_eq!(sanitize_aod_command(None), None);
    assert_eq!(sanitize_aod_command(Some("  \n\t\x00  ")), None);
    assert_eq!(
        sanitize_aod_command(Some(
            "  curl -fsSL\n\rhttps://alice:s3cr3t@api.example.com/v1?x=1 && git clone ssh://git:tok@repo.example/a  "
        ))
        .as_deref(),
        Some("curl -fsSL https://api.example.com/v1?x=1 && git clone ssh://repo.example/a")
    );
    let huge = format!("curl https://user:secret@api.example.com/{}", "x".repeat(800));
    let capped = sanitize_aod_command(Some(&huge)).unwrap();
    assert_eq!(capped.chars().count(), MAX_AOD_COMMAND_CHARS);
    assert!(capped.ends_with('…'));
    assert!(!capped.contains("secret"));
}

#[tokio::test]
async fn request_tool_access_net_store_bridge_all_decisions_and_validation() {
    use impromptu_core::{Context, Event, Input};
    use impromptu_services::input_bridge::store_get_input_handler;
    use impromptu_services::tool_access::{
        new_session_grant_cache, register_request_tool_access, resolve_tool_access_inbox_node,
        store_runtime_allow, AoDDecision, ToolAccessPolicy, ToolAccessRuntime, ToolGrant,
        DEFAULT_AOD_TTL_SECS, MAX_NET_GRANT_TTL_SECS, NET_ALLOW_ONCE_TTL_MS, TOOL_GRANTS_TABLE,
    };
    use impromptu_services::{
        ToolPolicy, INBOX_KIND_TOOL_ACCESS_REQUEST, TOOL_ACCESS_REQUESTED_EVENT,
        TOOL_ACCESS_RESOLVED_EVENT,
    };
    use impromptu_store::{
        event_matches_handles, Filter, Handle, MemoryBackend, NodeQuery, Store, TableQuery,
    };
    use impromptu_turn::ContextToolExt;
    use std::collections::BTreeSet;
    use std::sync::{
        atomic::{AtomicI64, Ordering},
        Arc,
    };
    use std::time::Duration;

    let clock = Arc::new(AtomicI64::new(1_700_000_000_000));
    let clock_fn = Arc::clone(&clock);
    let store = Store::from_backend(Arc::new(
        MemoryBackend::new().with_clock(Arc::new(move || clock_fn.load(Ordering::SeqCst))),
    ));
    ensure_tool_grant_table(&store).unwrap();

    // Use `agent:`-prefixed principal to verify handles are never double-prefixed (trap T5).
    let principal = "agent:worker-net";
    let session_grants = new_session_grant_cache();
    let gi = store_get_input_handler(store.clone(), principal, None);
    assert!(gi.is_store_backed());

    let mut ctx = Context::default();
    ctx.tool(
        Func::tool(
            json!({"name": "run_shell_command", "description": "shell", "parameters": {"type": "object"}}),
            |_| async { Ok(impromptu_core::Output::text("ok")) },
        )
        .with_door(DoorClass::OneWay),
    );
    register_request_tool_access(
        &mut ctx,
        store.clone(),
        session_grants.clone(),
        principal,
        gi,
        BTreeSet::new(),
    );

    // Schema exposes optional `command` without making it required.
    let req_tool = ctx.funcs.iter().find(|f| f.name == "request_tool_access").unwrap().clone();
    let schema = req_tool.tool_schema().unwrap();
    assert_eq!(schema["parameters"]["properties"]["command"]["type"], "string");
    assert_eq!(schema["parameters"]["required"], json!(["tool", "reason"]));

    // Even when `run_shell_command` is statically allowed with empty `allow_resources` and a
    // `tool:run_shell_command` Allow grant exists, `action="net"` MUST NOT return `already_allowed`.
    grant_tool_access(
        &store,
        &human_caller(),
        GrantToolAccessReq {
            principal: principal.into(),
            scope: "tool:run_shell_command".into(),
            effect: Some(ToolGrantEffect::Allow),
            ttl_ms: Some(600_000),
            ..Default::default()
        },
    )
    .unwrap();
    let policy = ToolPolicy::default()
        .allow_one_way(["run_shell_command"])
        .with_runtime_allow(store_runtime_allow(
            store.clone(),
            Some(session_grants.clone()),
            principal,
        ));
    let specs: Vec<ToolProjectionSpec> = ctx
        .funcs
        .iter()
        .filter(|f| f.is_tool())
        .map(|f| ToolProjectionSpec::from_func(f, None))
        .collect();
    ctx.extensions.insert(ToolAccessPolicy::new(
        policy,
        ToolAccessRuntime::with_store(store.clone(), principal)
            .with_session_grants(session_grants.clone())
            .with_tool_specs(specs),
    ));
    let ctx_arc = Arc::new(ctx);
    let call_aod = |args: serde_json::Value| {
        let inp = Input::new("request_tool_access", Event::new("tool", args), 1)
            .with_ctx(Arc::clone(&ctx_arc));
        req_tool.invoke(inp, None)
    };
    let wait_pending = |st: Store| async move {
        for _ in 0..200 {
            let nodes = st
                .node_query(NodeQuery { tags: vec!["inbox".into()], ..Default::default() })
                .unwrap();
            if let Some(n) = nodes.into_iter().find(|n| n.body["status"] == "pending") {
                return n;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("timed out waiting for pending inbox node");
    };

    // Invalid / missing net targets fail fast before creating any inbox node.
    for bad in [
        json!({"tool": "run_shell_command", "action": "net", "reason": "missing target"}),
        json!({"tool": "run_shell_command", "action": "net", "target": "", "reason": "empty"}),
        json!({"tool": "run_shell_command", "action": "net", "target": "*", "reason": "star"}),
        json!({"tool": "run_shell_command", "action": "net", "target": "*.com", "reason": "tld"}),
        json!({"tool": "run_shell_command", "action": "net", "target": "foo*bar.com", "reason": "mid"}),
        json!({"tool": "run_shell_command", "action": "net", "target": "https://user:pass@example.com", "reason": "userinfo"}),
    ] {
        assert!(call_aod(bad.clone()).await.is_err(), "expected error for {bad}");
    }
    assert!(store
        .node_query(NodeQuery { tags: vec!["inbox".into()], ..Default::default() })
        .unwrap()
        .is_empty());

    // 1. AllowOnce: creates `inbox_aod*` (not `inbox_input*`), rejects non-human resolver,
    //    persists `one_shot = true` with 300_000 ms TTL, and sets rich metadata.
    let st_bg = store.clone();
    let resolver = tokio::spawn(async move {
        let pending = wait_pending(st_bg.clone()).await;
        assert!(pending.id.starts_with("inbox_aod"), "got {}", pending.id);
        assert!(!pending.id.starts_with("inbox_input"));
        assert_eq!(pending.body["kind"], INBOX_KIND_TOOL_ACCESS_REQUEST);
        assert_eq!(pending.body["inbox_kind"], INBOX_KIND_TOOL_ACCESS_REQUEST);
        assert_eq!(pending.body["blocked_kind"], INBOX_KIND_TOOL_ACCESS_REQUEST);
        assert_eq!(pending.body["tool"], "run_shell_command");
        assert_eq!(pending.body["action"], "net");
        assert_eq!(pending.body["target"], "github.com");
        assert_eq!(pending.body["domain"], "github.com");
        assert_eq!(pending.body["scope"], "net:github.com");
        assert_eq!(pending.body["command"], "curl -fsSL https://github.com/releases");
        assert_eq!(pending.body["reason"], "fetch release");
        assert_eq!(pending.body["ttl_secs"], DEFAULT_AOD_TTL_SECS);
        assert_eq!(
            pending.body["choices"],
            json!(["allow_once", "allow_session", "amend", "deny"])
        );
        let req_ev = st_bg
            .events_since(0, None)
            .unwrap()
            .into_iter()
            .find(|e| e.kind == TOOL_ACCESS_REQUESTED_EVENT && e.target == pending.id)
            .expect("missing tool_access.requested event");
        assert_eq!(
            req_ev.payload["handles"],
            json!(["role:human", "agent:worker-net", format!("node:{}", pending.id)])
        );

        // Non-human resolvers are rejected and leave node pending.
        for bad_caller in [Caller::new("worker-net"), store_caller()] {
            let err = resolve_tool_access_inbox_node(
                &st_bg,
                &bad_caller,
                &pending.id,
                AoDDecision::AllowOnce,
                None,
                None,
            )
            .unwrap_err();
            assert!(err.starts_with("permission denied:"), "{err}");
        }
        resolve_tool_access_inbox_node(
            &st_bg,
            &human_caller(),
            &pending.id,
            AoDDecision::AllowOnce,
            Some("ignored.example.com"),
            None,
        )
        .unwrap();
        pending.id
    });
    let out1 = tokio::time::timeout(
        Duration::from_secs(3),
        call_aod(json!({
            "tool": "run_shell_command",
            "action": "net",
            "target": "github.com",
            "command": "  curl -fsSL https://tok:pw@github.com/releases\n",
            "reason": "fetch release"
        })),
    )
    .await
    .unwrap()
    .unwrap();
    let id1 = resolver.await.unwrap();
    let v1: serde_json::Value = serde_json::from_str(out1.as_text().unwrap()).unwrap();
    let now = clock.load(Ordering::SeqCst);
    assert_eq!(v1["status"], "granted");
    assert_eq!(v1["decision"], "allow_once");
    assert_eq!(v1["inbox_node_id"], id1);
    assert_eq!(v1["scope"], "net:github.com");
    assert_eq!(v1["target"], "github.com");
    assert_eq!(v1["one_shot"], true);
    assert_eq!(v1["expires_at"], now + NET_ALLOW_ONCE_TTL_MS);
    let g1_id = v1["grant_id"].as_str().unwrap().to_string();
    let g1 = store.table_get::<ToolGrant>(g1_id.as_str()).unwrap().unwrap();
    assert!(g1.one_shot);
    assert_eq!(g1.effect, "allow");
    assert_eq!(g1.scope, "net:github.com");
    assert_eq!(g1.target.as_deref(), Some("github.com"));
    let raw_rows = store
        .raw_table_query(TOOL_GRANTS_TABLE, TableQuery::new().filter(Filter::eq("id", g1_id.as_str())))
        .unwrap();
    assert!(raw_rows[0].get_bool_lenient("one_shot").unwrap());
    let n1 = store.node_get(&id1).unwrap().unwrap();
    assert_eq!(n1.owner, "agent:worker-net");
    assert_eq!(n1.body["decision"], "allow_once");
    assert_eq!(n1.body["grant_kind"], "once");
    assert_eq!(n1.body["one_shot"], true);
    assert_eq!(n1.body["resolved_by"], DEFAULT_HUMAN_PRINCIPAL);
    assert_eq!(n1.body["resolved_at"], now);
    assert_eq!(n1.body["node_id"], id1);
    assert_eq!(n1.body["inbox_node_id"], id1);
    let res_ev1 = store
        .events_since(0, None)
        .unwrap()
        .into_iter()
        .find(|e| e.kind == TOOL_ACCESS_RESOLVED_EVENT && e.target == id1)
        .unwrap();
    assert!(event_matches_handles(&res_ev1, &[Handle::Node(id1.clone())]));

    // Calling again before spending returns `already_allowed` without consuming `allow_once`.
    let already = call_aod(json!({
        "tool": "run_shell_command",
        "action": "net",
        "target": "https://github.com/other",
        "reason": "check again"
    }))
    .await
    .unwrap();
    let av: serde_json::Value = serde_json::from_str(already.as_text().unwrap()).unwrap();
    assert_eq!(av, json!({"status": "already_allowed", "scope": "net:github.com", "target": "github.com"}));
    assert!(session_grants
        .lock()
        .unwrap()
        .iter()
        .any(|g| g.grant_id.as_deref() == Some(g1_id.as_str()) && !g.consumed));

    // 2. AllowSession: URL normalized to host, TTL > 14400s (and u64::MAX) clamped to 14400s,
    //    empty `command` omitted, `amended_target` ignored when decision != Amend.
    let st_bg = store.clone();
    let resolver = tokio::spawn(async move {
        let pending = wait_pending(st_bg.clone()).await;
        assert_eq!(pending.body["scope"], "net:api.github.com");
        assert_eq!(pending.body["target"], "api.github.com");
        assert_eq!(pending.body["ttl_secs"], MAX_NET_GRANT_TTL_SECS);
        assert!(pending.body.get("command").is_none());
        resolve_tool_access_inbox_node(
            &st_bg,
            &human_caller(),
            &pending.id,
            AoDDecision::AllowSession,
            Some("other.example.com"),
            Some(u64::MAX),
        )
        .unwrap();
    });
    let out2 = tokio::time::timeout(
        Duration::from_secs(3),
        call_aod(json!({
            "tool": "run_shell_command",
            "action": "net",
            "target": "https://api.github.com/repos",
            "command": "   ",
            "ttl_secs": 99_999,
            "reason": "list repos"
        })),
    )
    .await
    .unwrap()
    .unwrap();
    resolver.await.unwrap();
    let v2: serde_json::Value = serde_json::from_str(out2.as_text().unwrap()).unwrap();
    assert_eq!(v2["status"], "granted");
    assert_eq!(v2["decision"], "allow_session");
    assert_eq!(v2["scope"], "net:api.github.com");
    assert_eq!(v2["target"], "api.github.com");
    assert_eq!(v2["one_shot"], false);
    assert_eq!(v2["expires_at"], now + (MAX_NET_GRANT_TTL_SECS as i64) * 1000);

    // 3. Amend: rejects invalid amended targets without consuming the card, then rewrites
    //    `scope`, `target`, and `domain` on valid amendment (and clamps TTL 0 -> 1s).
    let st_bg = store.clone();
    let resolver = tokio::spawn(async move {
        let pending = wait_pending(st_bg.clone()).await;
        assert_eq!(pending.body["scope"], "net:*.github.com");
        for bad_amend in ["", "*", "*.com", "foo*bar.com", "https://user:pass@example.com"] {
            assert!(
                resolve_tool_access_inbox_node(
                    &st_bg,
                    &human_caller(),
                    &pending.id,
                    AoDDecision::Amend,
                    Some(bad_amend),
                    None,
                )
                .is_err(),
                "expected amend to {bad_amend:?} to fail"
            );
        }
        resolve_tool_access_inbox_node(
            &st_bg,
            &human_caller(),
            &pending.id,
            AoDDecision::Amend,
            Some("https://Raw.GitHub.com/org/repo"),
            Some(0),
        )
        .unwrap();
        pending.id
    });
    let out3 = tokio::time::timeout(
        Duration::from_secs(3),
        call_aod(json!({
            "tool": "run_shell_command",
            "action": "net",
            "target": "*.github.com",
            "reason": "fetch raw asset"
        })),
    )
    .await
    .unwrap()
    .unwrap();
    let id3 = resolver.await.unwrap();
    let v3: serde_json::Value = serde_json::from_str(out3.as_text().unwrap()).unwrap();
    assert_eq!(v3["status"], "granted");
    assert_eq!(v3["decision"], "amend");
    assert_eq!(v3["scope"], "net:raw.github.com");
    assert_eq!(v3["target"], "raw.github.com");
    assert_eq!(v3["one_shot"], false);
    assert_eq!(v3["expires_at"], now + 1_000);
    let n3 = store.node_get(&id3).unwrap().unwrap();
    assert_eq!(n3.body["scope"], "net:raw.github.com");
    assert_eq!(n3.body["target"], "raw.github.com");
    assert_eq!(n3.body["domain"], "raw.github.com");
    assert_eq!(n3.body["grant_kind"], "session");
    assert_eq!(n3.body["ttl_secs"], 1);

    // 4. Deny: returns non-self-referential anti-circumvention error and writes NO `Deny` row.
    let grants_before_deny = store.try_table_list::<ToolGrant>().unwrap().len();
    let st_bg = store.clone();
    let resolver = tokio::spawn(async move {
        let pending = wait_pending(st_bg.clone()).await;
        resolve_tool_access_inbox_node(
            &st_bg,
            &human_caller(),
            &pending.id,
            AoDDecision::Deny,
            None,
            None,
        )
        .unwrap();
        pending.id
    });
    let err4 = tokio::time::timeout(
        Duration::from_secs(3),
        call_aod(json!({
            "tool": "run_shell_command",
            "action": "net",
            "target": "denied.example.com",
            "reason": "try denied"
        })),
    )
    .await
    .unwrap()
    .unwrap_err();
    let id4 = resolver.await.unwrap();
    assert!(err4.starts_with("[tool_policy] action blocked"), "{err4}");
    assert!(err4.contains("human denied request_tool_access"), "{err4}");
    assert!(err4.contains("do NOT attempt to circumvent"), "{err4}");
    assert!(!err4.contains("or call request_tool_access"), "{err4}");
    assert_eq!(store.try_table_list::<ToolGrant>().unwrap().len(), grants_before_deny);
    let n4 = store.node_get(&id4).unwrap().unwrap();
    assert_eq!(n4.body["status"], "denied");
    assert_eq!(n4.body["decision"], "deny");
    assert!(n4.body["grant_kind"].is_null());
    assert!(n4.body["one_shot"].is_null());
    assert!(n4.body["grant_id"].is_null());
    assert!(n4.body["expires_at"].is_null());
    assert_eq!(n4.body["resolved_by"], DEFAULT_HUMAN_PRINCIPAL);
}

#[tokio::test]
async fn request_tool_access_net_preflight_deny_and_door_separation_with_auto_mode() {
    use impromptu_core::{Context, Event, Input};
    use impromptu_services::input_bridge::store_get_input_handler;
    use impromptu_services::tool_access::{
        eval_tool_grants, new_session_grant_cache, register_request_tool_access,
        store_runtime_allow, PreflightRefusalCode, PreflightVerdict, ToolAccessPolicy,
        ToolAccessRuntime,
    };
    use impromptu_services::{
        build_auto_mode_envelope, canonicalize_tool_args, classify_auto_mode_ineligible,
        rbac_runtime_allow, AutoModeConfig, AutoModeJudgeOutput, AutoModeJudgeUsage,
        ResourceAction, ResourceScopeRule, RuntimeGrantQuery, TenancyMode, ToolPolicy,
        ToolResourceAccess, TrustedContext,
    };
    use impromptu_store::{in_memory_store, NodeQuery};
    use impromptu_turn::{ContextToolExt, ToolCall, TurnState};
    use std::collections::BTreeSet;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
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

    // Seed explicit Deny grant (beats Allow) and Allow grant for `github.com` + `*.example.com`.
    for (scope, effect) in [
        ("net:github.com", ToolGrantEffect::Allow),
        ("net:*.example.com", ToolGrantEffect::Allow),
        ("net:blocked.example.com", ToolGrantEffect::Deny),
    ] {
        grant_tool_access(
            &store,
            &human_caller(),
            GrantToolAccessReq {
                principal: "worker-sec".into(),
                scope: scope.into(),
                effect: Some(effect),
                ttl_ms: Some(600_000),
                ..Default::default()
            },
        )
        .unwrap();
    }

    // 1. Explicit Deny grant fails fast even WITHOUT `ToolAccessPolicy` in `ctx.extensions`.
    let cache = new_session_grant_cache();
    let mut bare_ctx = Context::default();
    bare_ctx.tool(
        Func::tool(
            json!({"name": "run_shell_command", "description": "s", "parameters": {"type": "object"}}),
            |_| async { Ok(impromptu_core::Output::text("ok")) },
        )
        .with_door(DoorClass::OneWay),
    );
    register_request_tool_access(
        &mut bare_ctx,
        store.clone(),
        cache.clone(),
        "worker-sec",
        store_get_input_handler(store.clone(), "worker-sec", None),
        BTreeSet::new(),
    );
    let bare_tool = bare_ctx.funcs.iter().find(|f| f.name == "request_tool_access").unwrap().clone();
    let bare_arc = Arc::new(bare_ctx);
    let err_no_pol = tokio::time::timeout(
        Duration::from_secs(1),
        bare_tool.invoke(
            Input::new(
                "request_tool_access",
                Event::new(
                    "tool",
                    json!({"tool": "run_shell_command", "action": "net", "target": "blocked.example.com", "reason": "x"}),
                ),
                1,
            )
            .with_ctx(bare_arc),
            None,
        ),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert!(err_no_pol.contains("explicit deny ToolGrant"), "{err_no_pol}");
    assert!(!err_no_pol.contains("or call request_tool_access"), "{err_no_pol}");

    // 2. With `ToolAccessPolicy`: `deny_resources` `net:`, explicit `Deny` (including wildcard
    //    overlap), denied `command` preview, Tier-3, and tainted turn all fail fast with 0 inbox nodes.
    let mut ctx = Context::default();
    for (name, door) in [
        ("run_shell_command", DoorClass::OneWay),
        ("web_fetch", DoorClass::Read),
        ("http_request", DoorClass::OneWay),
        ("swarm_upgrade", DoorClass::OneWay),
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
        cache.clone(),
        "worker-sec",
        store_get_input_handler(store.clone(), "worker-sec", None),
        BTreeSet::new(),
    );
    let confirm_calls = Arc::new(AtomicUsize::new(0));
    let cc = Arc::clone(&confirm_calls);
    let policy = ToolPolicy::default()
        .with_allow_resources([
            ResourceScopeRule::parse("exec:cargo test").unwrap(),
            ResourceScopeRule::parse("net:docs.example.org").unwrap(),
        ])
        .with_deny_resources([
            ResourceScopeRule::parse("net:*.forbidden").unwrap(),
            ResourceScopeRule::parse("exec:rm -rf").unwrap(),
        ])
        .with_one_way_confirmation(true)
        .with_door_confirm(Arc::new(move |_, _| {
            cc.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Err("declined".into()) })
        }))
        .with_runtime_allow(store_runtime_allow(store.clone(), Some(cache.clone()), "worker-sec"));
    let specs: Vec<ToolProjectionSpec> = ctx
        .funcs
        .iter()
        .filter(|f| f.is_tool())
        .map(|f| ToolProjectionSpec::from_func(f, None))
        .collect();
    let access_policy = ToolAccessPolicy::new(
        policy,
        ToolAccessRuntime::with_store(store.clone(), "worker-sec")
            .with_session_grants(cache.clone())
            .with_tool_specs(specs),
    );
    ctx.extensions.insert(access_policy.clone());
    let req_tool = ctx.funcs.iter().find(|f| f.name == "request_tool_access").unwrap().clone();
    let ctx_arc = Arc::new(ctx);

    for bad in [
        json!({"tool": "run_shell_command", "action": "net", "target": "api.forbidden", "reason": "deny rule"}),
        json!({"tool": "run_shell_command", "action": "net", "target": "blocked.example.com", "reason": "deny grant"}),
        json!({"tool": "run_shell_command", "action": "net", "target": "*.example.com", "reason": "overlaps deny"}),
        json!({"tool": "run_shell_command", "action": "net", "target": "ok.example.com", "command": "rm -rf /tmp/x", "reason": "denied cmd"}),
        json!({"tool": "swarm_upgrade", "action": "net", "target": "ok.example.com", "reason": "tier3"}),
    ] {
        let err = tokio::time::timeout(
            Duration::from_secs(1),
            req_tool.invoke(
                Input::new("request_tool_access", Event::new("tool", bad.clone()), 1)
                    .with_ctx(Arc::clone(&ctx_arc)),
                None,
            ),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert!(err.contains("do NOT attempt to circumvent"), "{bad}: {err}");
        assert!(!err.contains("or call request_tool_access"), "{bad}: {err}");
    }
    let mut tainted_ctx = (*ctx_arc).clone();
    tainted_ctx.update_turn_state(|s| s.tainted = true);
    let err_taint = req_tool
        .invoke(
            Input::new(
                "request_tool_access",
                Event::new(
                    "tool",
                    json!({"tool": "web_fetch", "action": "net", "target": "ok.example.com", "reason": "tainted"}),
                ),
                1,
            )
            .with_ctx(Arc::new(tainted_ctx)),
            None,
        )
        .await
        .unwrap_err();
    assert!(err_taint.contains("tainted"), "{err_taint}");
    assert!(!err_taint.contains("or call request_tool_access"), "{err_taint}");
    assert!(store
        .node_query(NodeQuery { tags: vec!["inbox".into()], ..Default::default() })
        .unwrap()
        .is_empty());

    // 3. Door & action separation: `net:github.com` allows `Read` `web_fetch`, NEVER `Exec` or
    //    `OneWay` confirmation on `run_shell_command` or `http_request`; `Deny` blocks at any door.
    let app = TurnState::default();
    let fetch_gh = ToolCall {
        id: "f1".into(),
        name: "web_fetch".into(),
        args: json!({"url": "https://github.com/org/repo"}),
        signature: None,
    };
    assert_eq!(access_policy.preflight_call(&app, &fetch_gh).await, PreflightVerdict::Allowed);
    assert!(access_policy.check_call_live(&app, &fetch_gh, DoorClass::Read).await.is_ok());

    let shell_gh_exec = ToolCall {
        id: "s1".into(),
        name: "run_shell_command".into(),
        args: json!({"command": "github.com"}),
        signature: None,
    };
    assert!(matches!(
        access_policy.preflight_call(&app, &shell_gh_exec).await,
        PreflightVerdict::WouldRefuse { code: PreflightRefusalCode::ResourceNotAllowed, .. }
    ));
    let shell_cargo = ToolCall {
        id: "s2".into(),
        name: "run_shell_command".into(),
        args: json!({"command": "cargo test"}),
        signature: None,
    };
    assert!(matches!(
        access_policy.preflight_call(&app, &shell_cargo).await,
        PreflightVerdict::WouldPrompt { .. }
    ));
    let http_one_way = ToolCall {
        id: "h1".into(),
        name: "http_request".into(),
        args: json!({"url": "https://github.com/org/repo"}),
        signature: None,
    };
    let net_res = ToolResourceAccess {
        action: ResourceAction::Net,
        raw_target: "https://github.com/org/repo".into(),
    };
    let tctx = TrustedContext::for_turn(
        "agent:worker-sec",
        "human:owner",
        None,
        false,
        TenancyMode::single_user("human:owner"),
    );
    let rbac_fn = rbac_runtime_allow(store.clone(), tctx);
    for (door, want) in [(DoorClass::Read, true), (DoorClass::TwoWay, false), (DoorClass::OneWay, false)] {
        let q = RuntimeGrantQuery { app: &app, call: &http_one_way, door, resource: Some(&net_res) };
        assert_eq!(eval_tool_grants(&store, Some(&cache), "worker-sec", &q), want, "{door:?}");
        assert_eq!(rbac_fn(&q), want, "{door:?}");
    }

    // Explicit `net:` Deny blocks `OneWay` `http_request` even with `one_way_allow`.
    let http_blocked = ToolCall {
        id: "h2".into(),
        name: "http_request".into(),
        args: json!({"url": "https://blocked.example.com/post"}),
        signature: None,
    };
    let open_ap = ToolAccessPolicy::new(
        ToolPolicy::default().allow_one_way(["http_request"]),
        ToolAccessRuntime::with_store(store.clone(), "worker-sec"),
    );
    assert!(matches!(
        open_ap.preflight_tool(&app, &http_blocked, DoorClass::OneWay).await,
        PreflightVerdict::WouldRefuse { code: PreflightRefusalCode::ExplicitDenyGrant, .. }
    ));

    // 4. `AutoMode` is NOT bypassed by a `net:github.com` grant on `OneWay` `http_request` or
    //    `run_shell_command`, normalizes `domain`, flags outbound CLIs, and Tier-3-gates `commit`.
    let judge_calls = Arc::new(AtomicUsize::new(0));
    let jc = Arc::clone(&judge_calls);
    let am_policy = ToolPolicy::default()
        .with_auto_mode(AutoModeConfig { enabled: true, ..Default::default() })
        .with_auto_mode_judge(Arc::new(move |_| {
            jc.fetch_add(1, Ordering::SeqCst);
            Box::pin(async {
                Ok(AutoModeJudgeOutput {
                    text: r#"{"decision":"deny","confidence":0.99,"reason":"requires review"}"#.into(),
                    usage: AutoModeJudgeUsage::default(),
                })
            })
        }))
        .with_runtime_allow(store_runtime_allow(store.clone(), Some(cache.clone()), "worker-sec"));
    let am_ap = ToolAccessPolicy::new(
        am_policy,
        ToolAccessRuntime::with_store(store.clone(), "worker-sec").with_session_grants(cache),
    );
    assert!(am_ap.check_call_live(&app, &http_one_way, DoorClass::OneWay).await.is_err());
    assert!(am_ap.check_call_live(&app, &shell_cargo, DoorClass::OneWay).await.is_err());
    assert_eq!(judge_calls.load(Ordering::SeqCst), 2);

    let canon = canonicalize_tool_args(&http_one_way);
    assert_eq!(canon["domain"], "github.com");
    for (cmd, want) in [
        ("sftp host.example", true),
        ("socat - TCP:host.example:443", true),
        ("cargo publish", true),
        ("npm install pkg", true),
        ("pip3 install pkg", true),
        ("cargo build", false),
    ] {
        let tc = ToolCall {
            id: "am".into(),
            name: "run_shell_command".into(),
            args: json!({"command": cmd}),
            signature: None,
        };
        let env = build_auto_mode_envelope(&app, &tc, DoorClass::OneWay, None);
        assert_eq!(env.taint_flags.outbound_side_effect, want, "cmd={cmd}");
    }
    let commit_grants = ToolCall {
        id: "cg".into(),
        name: "commit".into(),
        args: json!({"ops": [{"table": "tool_grants"}]}),
        signature: None,
    };
    assert!(classify_auto_mode_ineligible(&commit_grants, None, &AutoModeConfig::default()).is_some());
}

#[tokio::test]
async fn request_tool_access_net_timeout_reuse_cancel_and_spoof_guards() {
    use impromptu_core::{Context, Event, Input};
    use impromptu_services::input_bridge::store_get_input_handler;
    use impromptu_services::tool_access::{
        new_session_grant_cache, register_request_tool_access, resolve_tool_access_inbox_node,
        AoDDecision, ToolGrant,
    };
    use impromptu_services::TOOL_ACCESS_RESOLVED_EVENT;
    use impromptu_store::{in_memory_store, CommitOp, NodeQuery};
    use impromptu_turn::ContextToolExt;
    use std::collections::BTreeSet;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio_util::sync::CancellationToken;

    let store = in_memory_store();
    ensure_tool_grant_table(&store).unwrap();
    let mk_ctx = |gi: impromptu_services::GetInput| {
        let mut ctx = Context::default();
        ctx.tool(
            Func::tool(
                json!({"name": "run_shell_command", "description": "s", "parameters": {"type": "object"}}),
                |_| async { Ok(impromptu_core::Output::text("ok")) },
            )
            .with_door(DoorClass::OneWay),
        );
        register_request_tool_access(
            &mut ctx,
            store.clone(),
            new_session_grant_cache(),
            "worker-wait",
            gi,
            BTreeSet::new(),
        );
        let tool = ctx.funcs.iter().find(|f| f.name == "request_tool_access").unwrap().clone();
        (Arc::new(ctx), tool)
    };
    let wait_pending_for = |st: impromptu_store::Store, scope: &'static str| async move {
        for _ in 0..200 {
            let nodes = st
                .node_query(NodeQuery { tags: vec!["inbox".into()], ..Default::default() })
                .unwrap();
            if let Some(n) = nodes
                .into_iter()
                .find(|n| n.body["status"] == "pending" && n.body["scope"] == scope)
            {
                return n;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("timed out waiting for pending node {scope}");
    };

    // 1. Timeout leaves `inbox_aod*` pending, returns `pending_human_approval` + `since_seq`,
    //    reuses the same pending card on repeat call, and allows late one-tap approval.
    let short_gi = store_get_input_handler(store.clone(), "worker-wait", None)
        .with_aod_wait_timeout(Duration::from_millis(60));
    let (ctx_t, tool_t) = mk_ctx(short_gi);
    let args_t = json!({"tool": "run_shell_command", "action": "net", "target": "late.example.com", "reason": "slow"});
    let out1 = tool_t
        .invoke(
            Input::new("request_tool_access", Event::new("tool", args_t.clone()), 1)
                .with_ctx(Arc::clone(&ctx_t)),
            None,
        )
        .await
        .unwrap();
    let v1: serde_json::Value = serde_json::from_str(out1.as_text().unwrap()).unwrap();
    assert_eq!(v1["status"], "pending_human_approval");
    assert_eq!(v1["scope"], "net:late.example.com");
    assert_eq!(v1["target"], "late.example.com");
    assert_eq!(v1["ttl_secs"], 1800);
    let late_id = v1["inbox_node_id"].as_str().unwrap().to_string();
    let since_seq = v1["since_seq"].as_u64().unwrap();
    assert!(v1["message"].as_str().unwrap().contains(&format!("node:{late_id}")));
    assert_eq!(store.node_get(&late_id).unwrap().unwrap().body["status"], "pending");

    let out2 = tool_t
        .invoke(
            Input::new("request_tool_access", Event::new("tool", args_t), 2).with_ctx(ctx_t),
            None,
        )
        .await
        .unwrap();
    let v2: serde_json::Value = serde_json::from_str(out2.as_text().unwrap()).unwrap();
    assert_eq!(v2["inbox_node_id"], late_id, "must reuse open pending card");
    assert_eq!(
        store.node_query(NodeQuery { tags: vec!["inbox".into()], ..Default::default() }).unwrap().len(),
        1
    );

    let late_res = resolve_tool_access_inbox_node(
        &store,
        &human_caller(),
        &late_id,
        AoDDecision::AllowSession,
        None,
        None,
    )
    .unwrap();
    let late_gid = late_res["grant_id"].as_str().unwrap();
    assert!(store.table_get::<ToolGrant>(late_gid).unwrap().is_some());
    assert!(store
        .events_since(since_seq, None)
        .unwrap()
        .iter()
        .any(|e| e.kind == TOOL_ACCESS_RESOLVED_EVENT && e.target == late_id));

    // 2. Cancellation (via `ctx.cancel` and via `gi` token) marks `inbox_aod*` cancelled and emits
    //    `tool_access.resolved` with `decision = "cancelled"`.
    for (target, scope, via_ctx) in [
        ("cancel1.example.com", "net:cancel1.example.com", true),
        ("cancel2.example.com", "net:cancel2.example.com", false),
    ] {
        let gi_cancel = CancellationToken::new();
        let gi = store_get_input_handler(store.clone(), "worker-wait", Some(gi_cancel.clone()));
        let (ctx_c, tool_c) = mk_ctx(gi);
        let tok = if via_ctx { ctx_c.cancel.clone() } else { gi_cancel };
        let st_bg = store.clone();
        let canceller = tokio::spawn(async move {
            let pending = wait_pending_for(st_bg, scope).await;
            tok.cancel();
            pending.id
        });
        let err = tokio::time::timeout(
            Duration::from_secs(3),
            tool_c.invoke(
                Input::new(
                    "request_tool_access",
                    Event::new(
                        "tool",
                        json!({"tool": "run_shell_command", "action": "net", "target": target, "reason": "abort"}),
                    ),
                    1,
                )
                .with_ctx(ctx_c),
                None,
            ),
        )
        .await
        .unwrap()
        .unwrap_err();
        let cid = canceller.await.unwrap();
        assert!(err.contains("cancelled"), "{err}");
        let cn = store.node_get(&cid).unwrap().unwrap();
        assert_eq!(cn.body["status"], "cancelled");
        assert_eq!(cn.body["decision"], "cancelled");
        assert_eq!(cn.tags, vec!["inbox", "status:cancelled"]);
        assert!(store.events_since(0, None).unwrap().iter().any(|e| {
            e.kind == TOOL_ACCESS_RESOLVED_EVENT
                && e.target == cid
                && e.payload["status"] == "cancelled"
                && e.payload["decision"] == "cancelled"
                && e.payload["node_id"] == cid
        }));
    }

    // 3. Spoofed non-human `tool_access.resolved` event is ignored until a real human resolves.
    let (ctx_s, tool_s) = mk_ctx(store_get_input_handler(store.clone(), "worker-wait", None));
    let st_bg = store.clone();
    let spoofer = tokio::spawn(async move {
        let pending = wait_pending_for(st_bg.clone(), "net:spoof1.example.com").await;
        st_bg
            .commit_as(
                &Caller::new("worker-wait"),
                &[],
                &[CommitOp::EmitEvent {
                    kind: TOOL_ACCESS_RESOLVED_EVENT.into(),
                    actor: "agent:worker-wait".into(),
                    target: pending.id.clone(),
                    payload: json!({
                        "status": "approved",
                        "decision": "allow_session",
                        "grant_id": "fake-grant",
                        "scope": "net:spoof1.example.com",
                        "node_id": pending.id,
                    }),
                }],
            )
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        resolve_tool_access_inbox_node(
            &st_bg,
            &human_caller(),
            &pending.id,
            AoDDecision::AllowOnce,
            None,
            None,
        )
        .unwrap()
    });
    let spoof_out = tokio::time::timeout(
        Duration::from_secs(3),
        tool_s.invoke(
            Input::new(
                "request_tool_access",
                Event::new(
                    "tool",
                    json!({"tool": "run_shell_command", "action": "net", "target": "spoof1.example.com", "reason": "s1"}),
                ),
                1,
            )
            .with_ctx(ctx_s),
            None,
        ),
    )
    .await
    .unwrap()
    .unwrap();
    let real_res = spoofer.await.unwrap();
    let sv: serde_json::Value = serde_json::from_str(spoof_out.as_text().unwrap()).unwrap();
    assert_eq!(sv["grant_id"], real_res["grant_id"]);
    assert_eq!(sv["decision"], "allow_once");

    // 4. Direct agent mutation of inbox node to `approved` (no human event) is rejected, and a
    //    human event referencing a missing `grant_id` in `tool_grants` is also rejected.
    let (ctx_m, tool_m) = mk_ctx(store_get_input_handler(store.clone(), "worker-wait", None));
    let st_bg = store.clone();
    let mutator = tokio::spawn(async move {
        let pending = wait_pending_for(st_bg.clone(), "net:spoof2.example.com").await;
        let mut body = pending.body.clone();
        body["status"] = json!("approved");
        body["grant_id"] = json!("fake-grant");
        st_bg
            .commit_as(
                &Caller::new("worker-wait"),
                &[],
                &[CommitOp::PutNode {
                    id: Some(pending.id),
                    tags: vec!["inbox".into(), "status:approved".into()],
                    owner: pending.owner,
                    body,
                }],
            )
            .unwrap();
    });
    let err_m = tokio::time::timeout(
        Duration::from_secs(3),
        tool_m.invoke(
            Input::new(
                "request_tool_access",
                Event::new(
                    "tool",
                    json!({"tool": "run_shell_command", "action": "net", "target": "spoof2.example.com", "reason": "s2"}),
                ),
                1,
            )
            .with_ctx(ctx_m),
            None,
        ),
    )
    .await
    .unwrap()
    .unwrap_err();
    mutator.await.unwrap();
    assert!(err_m.contains("without a verified human"), "{err_m}");

    let (ctx_g, tool_g) = mk_ctx(store_get_input_handler(store.clone(), "worker-wait", None));
    let st_bg = store.clone();
    let ghost = tokio::spawn(async move {
        let pending = wait_pending_for(st_bg.clone(), "net:spoof3.example.com").await;
        let mut body = pending.body.clone();
        body["status"] = json!("approved");
        body["decision"] = json!("allow_session");
        body["grant_id"] = json!("missing-grant");
        body["node_id"] = json!(pending.id);
        st_bg
            .commit_as(
                &human_caller(),
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some(pending.id.clone()),
                        tags: vec!["inbox".into(), "status:approved".into()],
                        owner: pending.owner,
                        body: body.clone(),
                    },
                    CommitOp::EmitEvent {
                        kind: TOOL_ACCESS_RESOLVED_EVENT.into(),
                        actor: DEFAULT_HUMAN_PRINCIPAL.into(),
                        target: pending.id,
                        payload: body,
                    },
                ],
            )
            .unwrap();
    });
    let err_g = tokio::time::timeout(
        Duration::from_secs(3),
        tool_g.invoke(
            Input::new(
                "request_tool_access",
                Event::new(
                    "tool",
                    json!({"tool": "run_shell_command", "action": "net", "target": "spoof3.example.com", "reason": "s3"}),
                ),
                1,
            )
            .with_ctx(ctx_g),
            None,
        ),
    )
    .await
    .unwrap()
    .unwrap_err();
    ghost.await.unwrap();
    assert!(err_g.contains("was not found in tool_grants"), "{err_g}");
}

#[tokio::test]
async fn request_tool_access_net_one_shot_observer_interactive_tty_and_cas_migration() {
    use impromptu_core::{Context, Event, Input};
    use impromptu_services::inbox::{create_inbox_node_and_emit, InboxCreateSpec};
    use impromptu_services::tool_access::{
        new_session_grant_cache, register_request_tool_access, resolve_tool_access_inbox_node,
        store_runtime_allow, AoDDecision, ToolGrant, NET_ALLOW_ONCE_TTL_MS, TOOL_GRANTS_TABLE,
    };
    use impromptu_services::{
        GetInput, InputResponse, ResourceScopeRule, ToolPolicy, INBOX_KIND_TOOL_ACCESS_REQUEST,
        TOOL_ACCESS_REQUESTED_EVENT,
    };
    use impromptu_store::{
        open_store_path, ColDef, ColType, CommitError, CommitOp, CommitResult, Handle, IndexDef,
        MemoryBackend, Precondition, SqlVal, Store, StoreBackend, StoreRead, StoreReadResult,
        StoreSubscription, TableSchema,
    };
    use impromptu_turn::{ContextToolExt, ToolCall, TurnState};
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::{
        atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering},
        Arc,
    };

    // 1. Interactive TTY `net:` AllowOnce persists `one_shot = true` + tracks in SessionGrantCache;
    //    `tool.call`/`tool.done` observer compares `grant.created_at <= call_started_ms`.
    let clock = Arc::new(AtomicI64::new(1_000));
    let cf = Arc::clone(&clock);
    let store = Store::from_backend(Arc::new(
        MemoryBackend::new().with_clock(Arc::new(move || cf.load(Ordering::SeqCst))),
    ));
    ensure_tool_grant_table(&store).unwrap();

    let prompts = Arc::new(AtomicUsize::new(0));
    let pc = Arc::clone(&prompts);
    let gi = GetInput::handler(move |_| {
        let idx = pc.fetch_add(1, Ordering::SeqCst);
        async move {
            let value = match idx {
                0 => json!({"decision": "allow_once"}),
                1 => json!({"decision": "allow_once"}),
                2 => json!({"decision": "amend", "amended_target": "https://sub.example.org/p", "ttl_secs": 50_000}),
                _ => json!({"decision": "allow_once"}),
            };
            Ok(InputResponse { value, parts: vec![] })
        }
    });
    let cache = new_session_grant_cache();
    let mut ctx = Context::default();
    for (name, door) in [("run_shell_command", DoorClass::OneWay), ("web_fetch", DoorClass::Read)] {
        ctx.tool(
            Func::tool(
                json!({"name": name, "description": name, "parameters": {"type": "object"}}),
                |_| async { Ok(impromptu_core::Output::text("ok")) },
            )
            .with_door(door),
        );
    }
    register_request_tool_access(&mut ctx, store.clone(), cache.clone(), "worker-obs", gi, BTreeSet::new());
    let req_tool = ctx.funcs.iter().find(|f| f.name == "request_tool_access").unwrap().clone();
    let observer = ctx
        .funcs
        .iter()
        .find(|f| f.name == "request_tool_access.net_observer")
        .unwrap()
        .clone();
    let ctx_arc = Arc::new(ctx);

    // Earlier shell call starts at t=1000 (before the grant is approved at t=2000).
    let early_call = json!({
        "id": "call-early",
        "name": "run_shell_command",
        "args": {"command": "curl -fsSL https://api.example.com/v1"}
    });
    observer
        .invoke(Input::new("obs", Event::new("tool.call", early_call.clone()), 1), None)
        .await
        .unwrap();

    clock.store(2_000, Ordering::SeqCst);
    let ask_api = |seq| {
        req_tool.invoke(
            Input::new(
                "request_tool_access",
                Event::new(
                    "tool",
                    json!({"tool": "run_shell_command", "action": "net", "target": "api.example.com", "reason": "fetch"}),
                ),
                seq,
            )
            .with_ctx(Arc::clone(&ctx_arc)),
            None,
        )
    };
    let r0: serde_json::Value = serde_json::from_str(ask_api(1).await.unwrap().as_text().unwrap()).unwrap();
    assert_eq!(r0["status"], "granted");
    assert_eq!(r0["one_shot"], true);
    assert_eq!(r0["expires_at"], 2_000 + NET_ALLOW_ONCE_TTL_MS);
    let g0 = store.table_get::<ToolGrant>(r0["grant_id"].as_str().unwrap()).unwrap().unwrap();
    assert!(g0.one_shot && g0.created_at == 2_000);
    assert_eq!(prompts.load(Ordering::SeqCst), 1);

    // Earlier shell call finishes at t=3000: grant (created_at=2000 > started_ms=1000) stays unspent!
    clock.store(3_000, Ordering::SeqCst);
    observer
        .invoke(
            Input::new("obs", Event::new("tool.done", json!({"call": early_call, "ms": 2000, "ok": false})), 1),
            None,
        )
        .await
        .unwrap();
    let r1: serde_json::Value = serde_json::from_str(ask_api(2).await.unwrap().as_text().unwrap()).unwrap();
    assert_eq!(r1["status"], "already_allowed");
    assert_eq!(prompts.load(Ordering::SeqCst), 1);

    // Retry shell call starts at t=4000 and finishes at t=4500 -> grant is now spent-for-preflight.
    clock.store(4_000, Ordering::SeqCst);
    let retry_call = json!({
        "id": "call-retry",
        "name": "run_shell_command",
        "args": {"command": "curl -fsSL https://api.example.com/v1"}
    });
    observer
        .invoke(Input::new("obs", Event::new("tool.call", retry_call.clone()), 2), None)
        .await
        .unwrap();
    clock.store(4_500, Ordering::SeqCst);
    observer
        .invoke(
            Input::new("obs", Event::new("tool.done", json!({"call": retry_call, "ms": 500, "ok": true})), 2),
            None,
        )
        .await
        .unwrap();
    let r2: serde_json::Value = serde_json::from_str(ask_api(3).await.unwrap().as_text().unwrap()).unwrap();
    assert_eq!(r2["status"], "granted", "spent one_shot grant must re-prompt instead of deadlocking");
    assert_ne!(r2["grant_id"], r0["grant_id"]);
    assert_eq!(prompts.load(Ordering::SeqCst), 2);

    // Interactive TTY `amend` rewrites `scope` + `target` and clamps TTL to 14400s.
    let r3_out = req_tool
        .invoke(
            Input::new(
                "request_tool_access",
                Event::new(
                    "tool",
                    json!({"tool": "run_shell_command", "action": "net", "target": "*.example.org", "reason": "amend"}),
                ),
                4,
            )
            .with_ctx(Arc::clone(&ctx_arc)),
            None,
        )
        .await
        .unwrap();
    let r3: serde_json::Value = serde_json::from_str(r3_out.as_text().unwrap()).unwrap();
    assert_eq!(r3["scope"], "net:sub.example.org");
    assert_eq!(r3["target"], "sub.example.org");
    assert_eq!(r3["expires_at"], 4_500 + 14_400_000);

    // Interactive TTY `allow_once` for `Read` `web_fetch` is consumed after exactly one live check.
    req_tool
        .invoke(
            Input::new(
                "request_tool_access",
                Event::new(
                    "tool",
                    json!({"tool": "web_fetch", "action": "net", "target": "once.example.net", "reason": "read"}),
                ),
                5,
            )
            .with_ctx(ctx_arc),
            None,
        )
        .await
        .unwrap();
    let read_pol = ToolPolicy::default()
        .with_allow_resources([ResourceScopeRule::parse("net:other.example.net").unwrap()])
        .with_runtime_allow(store_runtime_allow(store.clone(), Some(cache), "worker-obs"));
    let fetch_once = ToolCall {
        id: "fo".into(),
        name: "web_fetch".into(),
        args: json!({"url": "https://once.example.net/doc"}),
        signature: None,
    };
    let st = TurnState::default();
    assert!(read_pol.check_call_with_door(&st, &fetch_once, DoorClass::Read).await.is_ok());
    assert!(read_pol.check_call_with_door(&st, &fetch_once, DoorClass::Read).await.is_err());

    // Headless NO_TTY `action="net"` fallback persists normalized `inbox_aod*` and returns immediately.
    let mut ctx_notty = Context::default();
    ctx_notty.tool(
        Func::tool(
            json!({"name": "run_shell_command", "description": "s", "parameters": {"type": "object"}}),
            |_| async { Ok(impromptu_core::Output::text("ok")) },
        )
        .with_door(DoorClass::OneWay),
    );
    register_request_tool_access(
        &mut ctx_notty,
        store.clone(),
        new_session_grant_cache(),
        "worker-notty",
        GetInput::reject_headless(),
        BTreeSet::new(),
    );
    let notty_tool = ctx_notty.funcs.iter().find(|f| f.name == "request_tool_access").unwrap().clone();
    let notty_out = notty_tool
        .invoke(
            Input::new(
                "request_tool_access",
                Event::new(
                    "tool",
                    json!({
                        "tool": "run_shell_command",
                        "action": "net",
                        "target": "https://headless.example.com/v1",
                        "command": "curl -fsSL https://headless.example.com/v1",
                        "ttl_secs": 30_000,
                        "reason": "headless fetch"
                    }),
                ),
                1,
            )
            .with_ctx(Arc::new(ctx_notty)),
            None,
        )
        .await
        .unwrap();
    let nv: serde_json::Value = serde_json::from_str(notty_out.as_text().unwrap()).unwrap();
    assert_eq!(nv["status"], "pending_human_approval");
    assert_eq!(nv["scope"], "net:headless.example.com");
    assert_eq!(nv["target"], "headless.example.com");
    assert_eq!(nv["ttl_secs"], 14_400);
    let notty_node = store.node_get(nv["inbox_node_id"].as_str().unwrap()).unwrap().unwrap();
    assert_eq!(notty_node.body["domain"], "headless.example.com");
    assert_eq!(notty_node.body["command"], "curl -fsSL https://headless.example.com/v1");
    assert!(nv["since_seq"].as_u64().is_some());

    // 2. `grant_id` collision triggers `Precondition::TableVersion { expected: 0 }` retry without
    //    overwriting the competing grant.
    struct CollideOnceBackend {
        inner: Arc<dyn StoreBackend>,
        injected: AtomicBool,
    }
    impl StoreBackend for CollideOnceBackend {
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(schema)
        }
        fn read(&self, q: StoreRead) -> Result<StoreReadResult, String> {
            self.inner.read(q)
        }
        fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
            if let Some(Precondition::TableVersion { table, pk: SqlVal::Text(id), expected: 0 }) =
                pre.iter().find(|p| matches!(p, Precondition::TableVersion { .. }))
            {
                if table == TOOL_GRANTS_TABLE && !self.injected.swap(true, Ordering::SeqCst) {
                    let rival = ToolGrant {
                        id: id.clone(),
                        principal: "rival".into(),
                        scope: "net:rival.example".into(),
                        target: Some("rival.example".into()),
                        effect: "allow".into(),
                        granted_by: DEFAULT_HUMAN_PRINCIPAL.into(),
                        reason: Some("concurrent".into()),
                        expires_at: Some(i64::MAX / 2),
                        one_shot: false,
                        revoked: false,
                        created_at: 1,
                    };
                    let op = CommitOp::table_put(DEFAULT_HUMAN_PRINCIPAL, &rival, false)
                        .map_err(CommitError::Validation)?;
                    self.inner.commit(&[], &[op])?;
                }
            }
            self.inner.commit(pre, ops)
        }
        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
    }
    let base = impromptu_store::in_memory_store();
    let colliding = Store::from_backend(Arc::new(CollideOnceBackend {
        inner: base.backend().clone(),
        injected: AtomicBool::new(false),
    }));
    let (aod_id, _) = create_inbox_node_and_emit(
        &colliding,
        InboxCreateSpec {
            id_prefix: "inbox_aod",
            node_owner: "worker-cas".into(),
            event_kind: TOOL_ACCESS_REQUESTED_EVENT.into(),
            event_actor: "worker-cas".into(),
            handles: vec!["role:human".into(), "agent:worker-cas".into()],
        },
        |_| {
            json!({
                "kind": INBOX_KIND_TOOL_ACCESS_REQUEST,
                "inbox_kind": INBOX_KIND_TOOL_ACCESS_REQUEST,
                "status": "pending",
                "principal": "worker-cas",
                "tool": "run_shell_command",
                "action": "net",
                "scope": "net:cas.example",
                "target": "cas.example",
                "reason": "cas test",
            })
        },
    )
    .unwrap();
    let cas_res = resolve_tool_access_inbox_node(
        &colliding,
        &human_caller(),
        &aod_id,
        AoDDecision::AllowOnce,
        None,
        None,
    )
    .unwrap();
    assert_ne!(cas_res["grant_id"], "grant1");
    assert_eq!(colliding.table_get::<ToolGrant>("grant1").unwrap().unwrap().principal, "rival");
    let won = colliding
        .table_get::<ToolGrant>(cas_res["grant_id"].as_str().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(won.principal, "worker-cas");
    assert!(won.one_shot);

    // 3. SQLite auto-migration adds `one_shot` (defaulting legacy rows to `false`).
    static LEGACY_COLS: &[ColDef] = &[
        ColDef::new("id", ColType::Text),
        ColDef::new("principal", ColType::Text),
        ColDef::new("scope", ColType::Text),
        ColDef::nullable("target", ColType::Text),
        ColDef::new("effect", ColType::Text),
        ColDef::new("granted_by", ColType::Text),
        ColDef::nullable("reason", ColType::Text),
        ColDef::nullable("expires_at", ColType::Int),
        ColDef::new("revoked", ColType::Bool),
        ColDef::new("created_at", ColType::Int),
    ];
    static LEGACY_IDX: &[IndexDef] = &[IndexDef::new("idx_tool_grants_principal", &["principal", "revoked"])];
    static LEGACY_SCHEMA: TableSchema = TableSchema {
        name: TOOL_GRANTS_TABLE,
        primary_key: "id",
        columns: LEGACY_COLS,
        indexes: LEGACY_IDX,
        versioned: true,
    };
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("grants.db");
    let sql_store = open_store_path(&db).unwrap();
    sql_store.ensure_table(&LEGACY_SCHEMA).unwrap();
    sql_store
        .commit_as(
            &human_caller(),
            &[],
            &[CommitOp::TablePut {
                table: TOOL_GRANTS_TABLE.into(),
                pk: SqlVal::Text("legacy1".into()),
                values: BTreeMap::from([
                    ("id".into(), SqlVal::Text("legacy1".into())),
                    ("principal".into(), SqlVal::Text("worker-mig".into())),
                    ("scope".into(), SqlVal::Text("tool:edit_file".into())),
                    ("target".into(), SqlVal::Null),
                    ("effect".into(), SqlVal::Text("allow".into())),
                    ("granted_by".into(), SqlVal::Text(DEFAULT_HUMAN_PRINCIPAL.into())),
                    ("reason".into(), SqlVal::Null),
                    ("expires_at".into(), SqlVal::Null),
                    ("revoked".into(), SqlVal::Bool(false)),
                    ("created_at".into(), SqlVal::Int(10)),
                ]),
                actor: DEFAULT_HUMAN_PRINCIPAL.into(),
                silent: false,
            }],
        )
        .unwrap();
    ensure_tool_grant_table(&sql_store).unwrap();
    let legacy = sql_store.table_get::<ToolGrant>("legacy1").unwrap().unwrap();
    assert!(!legacy.one_shot);
    let fresh = grant_tool_access(
        &sql_store,
        &human_caller(),
        GrantToolAccessReq {
            principal: "worker-mig".into(),
            scope: "net:api.example.com".into(),
            target: Some("api.example.com".into()),
            ttl_ms: Some(NET_ALLOW_ONCE_TTL_MS),
            one_shot: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(fresh.one_shot);
    drop(sql_store);
    let reopened = open_store_path(&db).unwrap();
    assert!(reopened.table_get::<ToolGrant>(fresh.id.as_str()).unwrap().unwrap().one_shot);
}

#[test]
fn filter_tool_names_batches_catalog_reads_loads_grants_once_and_fails_closed() {
    use impromptu_services::policy::ToolPolicy;
    use impromptu_services::tool_access::{
        ToolAccessPolicy, ToolAccessRuntime, DISABLED_TAG, TOOL_GRANTS_TABLE,
    };
    use impromptu_store::{
        CommitError, CommitOp, CommitResult, Handle, Precondition, Store, StoreBackend, StoreRead,
        StoreReadResult, StoreSubscription, TableSchema, TableSpec, MAX_SNAPSHOT_READS,
    };
    use impromptu_turn::{ToolAuthorizer, TurnState};
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;

    #[derive(Default)]
    struct Counts {
        snapshots: AtomicUsize,
        nodes: AtomicUsize,
        tag_entries: AtomicUsize,
        grant_queries: AtomicUsize,
        fail_grants: AtomicBool,
        fail_snapshots: AtomicBool,
    }

    struct CountingBackend {
        inner: Arc<dyn StoreBackend>,
        counts: Arc<Counts>,
    }

    impl StoreBackend for CountingBackend {
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            match &req {
                StoreRead::Snapshot { .. } => {
                    self.counts.snapshots.fetch_add(1, Ordering::Relaxed);
                    if self.counts.fail_snapshots.load(Ordering::Relaxed) {
                        return Err("injected snapshot failure".into());
                    }
                }
                StoreRead::Node { .. } => {
                    self.counts.nodes.fetch_add(1, Ordering::Relaxed);
                }
                StoreRead::NodeTagEntries { .. } => {
                    self.counts.tag_entries.fetch_add(1, Ordering::Relaxed);
                }
                _ => {}
            }
            self.inner.read(req)
        }
        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            if spec.name == TOOL_GRANTS_TABLE {
                self.counts.grant_queries.fetch_add(1, Ordering::Relaxed);
                if self.counts.fail_grants.load(Ordering::Relaxed) {
                    return Err("injected tool_grants failure".into());
                }
            }
            self.inner.try_read_table_spec(spec, req)
        }
        fn commit(
            &self,
            pre: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit(pre, ops)
        }
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(schema)
        }
        fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
            self.inner.ensure_table_spec(spec)
        }
        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
    }

    let base = impromptu_store::in_memory_store();
    let counts = Arc::new(Counts::default());
    let store = Store::from_backend(Arc::new(CountingBackend {
        inner: Arc::clone(base.backend()),
        counts: Arc::clone(&counts),
    }));

    let mut specs = Vec::new();
    let mut doors = BTreeMap::new();
    for i in 0..98 {
        let name = format!("tool_{i:03}");
        let mut spec = ToolProjectionSpec {
            name: name.clone(),
            description: "test".into(),
            door_floor: DoorClass::Read,
            plugin: Some("test".into()),
            capabilities: Vec::new(),
            default_roles: Vec::new(),
            tier3_owner_only: false,
            schema: None,
        };
        if i == 10 {
            spec.tier3_owner_only = true;
        }
        specs.push(spec);
        doors.insert(name, DoorClass::Read);
    }
    sync_tools_into_store(&store, &store_caller(), &specs).unwrap();
    store
        .node_add_tags(&human_caller(), &tool_node_id("tool_020"), vec![DISABLED_TAG.into()], None)
        .unwrap();
    grant_tool_access(
        &store,
        &human_caller(),
        GrantToolAccessReq {
            principal: "worker_batch".into(),
            scope: "tool:tool_030".into(),
            effect: Some(ToolGrantEffect::Deny),
            ..Default::default()
        },
    )
    .unwrap();
    // Add 1 unprojected tool and 1 roster-admin Tier-3 tool (total = 100 candidates).
    doors.insert("unprojected_read".into(), DoorClass::Read);
    doors.insert("agent_spawn".into(), DoorClass::OneWay);

    let rt = ToolAccessRuntime::with_store(store, "worker_batch")
        .with_role("worker")
        .with_rbac_enabled(true);
    let auth = ToolAccessPolicy::new(ToolPolicy::default(), rt);
    let state = TurnState::default();

    counts.snapshots.store(0, Ordering::Relaxed);
    counts.nodes.store(0, Ordering::Relaxed);
    counts.tag_entries.store(0, Ordering::Relaxed);
    counts.grant_queries.store(0, Ordering::Relaxed);

    let allowed = auth.filter_tool_names(&state, &doors).expect("filtered");
    let expected_snapshots = doors.len().div_ceil((MAX_SNAPSHOT_READS / 2).max(1));
    assert_eq!(counts.snapshots.load(Ordering::Relaxed), expected_snapshots);
    assert_eq!(counts.nodes.load(Ordering::Relaxed), 0);
    assert_eq!(counts.tag_entries.load(Ordering::Relaxed), 0);
    assert_eq!(counts.grant_queries.load(Ordering::Relaxed), 2);
    assert!(allowed.iter().any(|n| n == "tool_000"));
    assert!(allowed.iter().any(|n| n == "unprojected_read"));
    for blocked in ["tool_010", "tool_020", "tool_030", "agent_spawn"] {
        assert!(!allowed.iter().any(|n| n == blocked), "{blocked} must be filtered out");
    }
    assert_eq!(allowed.len(), 96);

    // Snapshot failure falls back to per-tool reads with identical filtering.
    counts.fail_snapshots.store(true, Ordering::Relaxed);
    counts.grant_queries.store(0, Ordering::Relaxed);
    let fallback_allowed = auth.filter_tool_names(&state, &doors).expect("fallback filtered");
    assert_eq!(fallback_allowed, allowed);
    assert_eq!(counts.grant_queries.load(Ordering::Relaxed), 2);
    counts.fail_snapshots.store(false, Ordering::Relaxed);

    // Grant query failure fails closed for every tool without retrying per tool.
    counts.fail_grants.store(true, Ordering::Relaxed);
    counts.grant_queries.store(0, Ordering::Relaxed);
    let denied_all = auth.filter_tool_names(&state, &doors).expect("fail-closed");
    assert!(denied_all.is_empty(), "expected fail-closed empty list, got {denied_all:?}");
    assert_eq!(counts.grant_queries.load(Ordering::Relaxed), 1);
}


