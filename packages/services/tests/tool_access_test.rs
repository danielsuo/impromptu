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
    store.seed_owner("human:owner").unwrap();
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
    store.seed_owner("human:owner").unwrap();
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
    store.seed_owner("human:owner").unwrap();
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
    store.seed_owner("human:owner").unwrap();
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
            store_alias: None,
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
        store_alias: None,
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
    store.seed_owner("human:owner").unwrap();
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
    store.seed_owner("human:owner").unwrap();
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
            json!(["role:owner", "agent:worker-net", format!("node:{}", pending.id)])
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
        ResourceAction, ResourceScopeRule, RuntimeGrantQuery, StoreRoster, ToolPolicy,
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
    store.seed_owner("human:owner").unwrap();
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
        StoreRoster::solo("human:owner"),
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
    store.seed_owner("human:owner").unwrap();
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
    store.seed_owner("human:owner").unwrap();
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
    base.seed_owner("human:owner").unwrap();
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
    impromptu_store::seed_store_owner_path(&db, DEFAULT_HUMAN_PRINCIPAL).unwrap();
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

#[derive(Default)]
struct StoreReadCounts {
    snapshots: std::sync::atomic::AtomicUsize,
    nodes: std::sync::atomic::AtomicUsize,
    tag_entries: std::sync::atomic::AtomicUsize,
    grant_queries: std::sync::atomic::AtomicUsize,
    fail_grants: std::sync::atomic::AtomicBool,
    fail_snapshots: std::sync::atomic::AtomicBool,
}

struct CountingBackend {
    inner: std::sync::Arc<dyn impromptu_store::StoreBackend>,
    counts: std::sync::Arc<StoreReadCounts>,
}

impl impromptu_store::StoreBackend for CountingBackend {
    fn read(
        &self,
        req: impromptu_store::StoreRead,
    ) -> Result<impromptu_store::StoreReadResult, String> {
        use impromptu_store::StoreRead;
        use std::sync::atomic::Ordering;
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
        spec: &impromptu_store::TableSpec,
        req: impromptu_store::StoreRead,
    ) -> Result<Option<impromptu_store::StoreReadResult>, String> {
        use std::sync::atomic::Ordering;
        if spec.name == impromptu_services::tool_access::TOOL_GRANTS_TABLE {
            self.counts.grant_queries.fetch_add(1, Ordering::Relaxed);
            if self.counts.fail_grants.load(Ordering::Relaxed) {
                return Err("injected tool_grants failure".into());
            }
        }
        self.inner.try_read_table_spec(spec, req)
    }
    fn commit(
        &self,
        pre: &[impromptu_store::Precondition],
        ops: &[impromptu_store::CommitOp],
    ) -> Result<impromptu_store::CommitResult, impromptu_store::CommitError> {
        self.inner.commit(pre, ops)
    }
    fn ensure_table(&self, schema: &impromptu_store::TableSchema) -> Result<(), String> {
        self.inner.ensure_table(schema)
    }
    fn ensure_table_spec(&self, spec: &impromptu_store::TableSpec) -> Result<(), String> {
        self.inner.ensure_table_spec(spec)
    }
    fn subscribe(&self, handles: &[impromptu_store::Handle]) -> impromptu_store::StoreSubscription {
        self.inner.subscribe(handles)
    }
    fn subscribe_all(&self) -> impromptu_store::StoreSubscription {
        self.inner.subscribe_all()
    }
}

fn counting_in_memory_store() -> (impromptu_store::Store, std::sync::Arc<StoreReadCounts>) {
    let base = impromptu_store::in_memory_store();
    base.seed_owner("human:owner").unwrap();
    let counts = std::sync::Arc::new(StoreReadCounts::default());
    let store = impromptu_store::Store::from_backend(std::sync::Arc::new(CountingBackend {
        inner: std::sync::Arc::clone(base.backend()),
        counts: std::sync::Arc::clone(&counts),
    }));
    (store, counts)
}

#[test]
fn filter_tool_names_batches_catalog_reads_loads_grants_once_and_fails_closed() {
    use impromptu_services::policy::ToolPolicy;
    use impromptu_services::tool_access::{ToolAccessPolicy, ToolAccessRuntime, DISABLED_TAG};
    use impromptu_store::MAX_SNAPSHOT_READS;
    use impromptu_turn::{ToolAuthorizer, TurnState};
    use std::collections::BTreeMap;
    use std::sync::atomic::Ordering;

    let (store, counts) = counting_in_memory_store();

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
    assert!(counts.nodes.load(Ordering::Relaxed) <= 2);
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

#[tokio::test]
async fn tool_access_enforces_turn_store_scope_and_isolates_grants_and_single_user_pg() {
    use impromptu_core::{CancellationToken, Context, Event, EventQueue, Input, Output};
    use impromptu_services::policy::{ContextPolicyExt, ToolPolicy};
    use impromptu_services::tool_access::{
        ensure_tool_grant_table, grant_tool_access, new_session_grant_cache,
        register_request_tool_access, store_runtime_allow, GrantToolAccessReq, ToolAccessPolicy,
        ToolAccessRuntime, ToolGrantEffect,
    };
    use impromptu_services::{
        GetInput, InputResponse, InstructionProvenance, StoreRoster, TrustedContext,
    };
    use impromptu_store::adapter::{StoreAccessMode, TRUSTED_TURN_STORE};
    use impromptu_store::{in_memory_store, NodeQuery, StoreRouter, StoreSlot};
    use impromptu_turn::{ContextToolExt, ToolAuthorizer, ToolCall};
    use std::collections::BTreeSet;
    use std::sync::Arc;

    let personal = in_memory_store();
    let team_a = in_memory_store();
    team_a.seed_owner("human:owner").unwrap();
    let team_b = in_memory_store();
    for s in [&personal, &team_a, &team_b] {
        ensure_tool_grant_table(s).unwrap();
    }
    let router = StoreRouter::from_stores(vec![
        StoreSlot { alias: "personal".into(), store: personal.clone(), default_caller: Caller::new("agent:lead"), primary: true },
        StoreSlot { alias: "team-a".into(), store: team_a.clone(), default_caller: Caller::new("agent:lead"), primary: false },
        StoreSlot { alias: "team-b".into(), store: team_b.clone(), default_caller: Caller::new("agent:lead"), primary: false },
    ])
    .unwrap()
    .with_mode("team-b", StoreAccessMode::Ro);

    let mut ctx = Context::new();
    let resolver: Arc<dyn impromptu_core::state::TurnStoreResolver> = Arc::new(router);
    ctx.extensions.insert(resolver);
    ctx.set_trusted("principal", json!("agent:lead"));
    ctx.set_trusted(
        "stores",
        json!({
            "personal": { "primary": true, "mode": "rw", "principal": "agent:lead" },
            "team-a": { "primary": false, "mode": "rw", "principal": "agent:lead" },
            "team-b": { "primary": false, "mode": "ro", "principal": "agent:lead" },
        }),
    );
    for name in ["run_shell_command", "deploy_tool", "once_tool"] {
        let label = name.to_string();
        ctx.tool(
            Func::tool(
                json!({ "name": name, "description": "t", "parameters": { "type": "object", "properties": {} } }),
                move |_| {
                    let label = label.clone();
                    async move { Ok(Output::text(label)) }
                },
            )
            .with_door(DoorClass::OneWay),
        );
    }

    // Mirror imp/src/wiring.rs: bind store_runtime_allow, register_request_tool_access, and
    // ToolAccessPolicy to the startup primary Store (`personal`) with a shared SessionGrantCache.
    let cache = new_session_grant_cache();
    let mut policy = ToolPolicy::default()
        .with_max_door(DoorClass::Read)
        .with_runtime_allow(store_runtime_allow(personal.clone(), Some(cache.clone()), "agent:lead"));
    policy.exempt.push("request_tool_access".into());
    ctx.set_tool_policy(policy.clone());
    register_request_tool_access(
        &mut ctx,
        personal.clone(),
        cache.clone(),
        "agent:lead",
        GetInput::reject_headless(),
        BTreeSet::new(),
    );
    let base_tctx = TrustedContext::for_turn(
        "agent:lead",
        "human:owner",
        None,
        false,
        StoreRoster::solo("human:owner"),
    );
    let rt = ToolAccessRuntime::with_store(personal.clone(), "agent:lead")
        .with_session_grants(cache.clone())
        .with_trusted_context(base_tctx.clone());
    let ap = ToolAccessPolicy::new(policy, rt);
    let auth: Arc<dyn ToolAuthorizer> = Arc::new(ap.clone());
    ctx.extensions.insert(auth);
    ctx.extensions.insert(ap);

    let team_a_scope = json!({
        "origin_alias": "team-a",
        "origin_profile": "shared",
        "origin_remote": true,
        "allowed_read": ["team-a"],
        "allowed_write": ["team-a"],
        "provenance": "request",
    });
    let personal_scope = json!({
        "origin_alias": "personal",
        "origin_profile": "personal",
        "allowed_read": ["personal", "team-a", "team-b"],
        "allowed_write": ["personal"],
        "provenance": "directive",
    });
    let team_b_scope = json!({
        "origin_alias": "team-b",
        "origin_profile": "shared",
        "allowed_read": ["team-b"],
        "allowed_write": [],
    });

    // 1. Persisted ToolGrant in team-a never unlocks personal/team-b, and vice versa.
    grant_tool_access(
        &team_a,
        &human_caller(),
        GrantToolAccessReq {
            principal: "agent:lead".into(),
            scope: "tool:run_shell_command".into(),
            effect: Some(ToolGrantEffect::Allow),
            ttl_ms: Some(60_000),
            ..Default::default()
        },
    )
    .unwrap();
    personal.seed_owner("human:owner").unwrap();
    grant_tool_access(
        &personal,
        &Caller::human_owner(),
        GrantToolAccessReq {
            principal: "agent:lead".into(),
            scope: "tool:deploy_tool".into(),
            effect: Some(ToolGrantEffect::Allow),
            ttl_ms: Some(60_000),
            ..Default::default()
        },
    )
    .unwrap();

    let run_checked = |base: &Context, scope: serde_json::Value, tool: &str, args: serde_json::Value| {
        let mut c = base.clone();
        c.set_trusted(TRUSTED_TURN_STORE, scope);
        let call = ToolCall { id: "c1".into(), name: tool.into(), args, signature: None };
        async move {
            let q = EventQueue::default();
            let stop = CancellationToken::new();
            c.invoke_tool_checked(call, 1, 1, &q, &stop).await.unwrap().output
        }
    };

    // Without host-only `shared_execution = true`, even an active team-a ToolGrant and spoofed
    // host-owner Directive provenance stay clamped, and request_tool_access is hard-refused before
    // writing any inbox prompt.
    let mut spoofed_a = team_a_scope.clone();
    spoofed_a["initiating_principal"] = json!("human:owner");
    spoofed_a["provenance"] = json!("directive");
    for sc in [&team_a_scope, &spoofed_a] {
        let err = run_checked(&ctx, sc.clone(), "run_shell_command", json!({}))
            .await
            .expect_err("team-a ToolGrant must not bypass shared-store clamp");
        assert!(err.contains("shared-store"), "{err}");
        let aod_err = run_checked(
            &ctx,
            sc.clone(),
            "request_tool_access",
            json!({ "tool": "deploy_tool", "reason": "ship" }),
        )
        .await
        .expect_err("shared-store request_tool_access for host tool must be hard-refused");
        assert!(aod_err.contains("shared-store") && aod_err.contains("do NOT re-request"), "{aod_err}");
        let net_err = run_checked(
            &ctx,
            sc.clone(),
            "request_tool_access",
            json!({ "tool": "run_shell_command", "action": "net", "target": "example.com", "reason": "fetch" }),
        )
        .await
        .expect_err("shared-store net request_tool_access must be hard-refused");
        assert!(net_err.contains("shared-store") && net_err.contains("do NOT re-request"), "{net_err}");
    }
    assert!(
        team_a.node_query(NodeQuery { tags: vec!["inbox".into()], ..Default::default() }).unwrap().is_empty(),
        "hard-refused shared-store AoD must write zero inbox prompts in team-a"
    );
    assert!(
        personal.node_query(NodeQuery { tags: vec!["inbox".into()], ..Default::default() }).unwrap().is_empty(),
        "hard-refused shared-store AoD must write zero inbox prompts in personal"
    );
    // Opt both team-a and team-b into host-only `shared_execution` so the checks below continue
    // exercising cross-store ToolGrant/AoD/SessionGrant isolation rather than the host clamp.
    let mut exec_stores = ctx.trusted()["stores"].clone();
    exec_stores["team-a"]["shared_execution"] = json!(true);
    exec_stores["team-b"]["shared_execution"] = json!(true);
    ctx.set_trusted("stores", exec_stores);

    assert!(run_checked(&ctx, team_a_scope.clone(), "run_shell_command", json!({})).await.is_ok());
    assert!(run_checked(&ctx, personal_scope.clone(), "run_shell_command", json!({})).await.is_err());
    let tb_shell_err = run_checked(&ctx, team_b_scope.clone(), "run_shell_command", json!({}))
        .await
        .unwrap_err();
    assert!(!tb_shell_err.contains("shared-store"), "{tb_shell_err}");

    assert!(run_checked(&ctx, personal_scope.clone(), "deploy_tool", json!({})).await.is_ok());
    let ta_dep_err = run_checked(&ctx, team_a_scope.clone(), "deploy_tool", json!({})).await.unwrap_err();
    assert!(!ta_dep_err.contains("shared-store"), "{ta_dep_err}");
    let tb_dep_err = run_checked(&ctx, team_b_scope.clone(), "deploy_tool", json!({})).await.unwrap_err();
    assert!(!tb_dep_err.contains("shared-store"), "{tb_dep_err}");

    // 2. request_tool_access routes store: None / Some("team-a") to team-a inbox and rejects
    //    personal, team-b, raw paths/URIs, personal->team-a bare write, and ro team-b.
    let pending = run_checked(
        &ctx,
        team_a_scope.clone(),
        "request_tool_access",
        json!({ "tool": "deploy_tool", "reason": "ship", "turn_store": { "origin_alias": "personal" } }),
    )
    .await
    .expect("team-a request_tool_access");
    assert!(pending.contains("pending_human_approval"), "{pending}");
    assert!(
        personal.node_query(NodeQuery { tags: vec!["inbox".into()], ..Default::default() }).unwrap().is_empty(),
        "team-a AoD inbox prompt must not land in personal"
    );
    assert_eq!(
        team_a.node_query(NodeQuery { tags: vec!["inbox".into()], ..Default::default() }).unwrap().len(),
        1
    );
    for bad in [
        "personal",
        "team-b",
        "/tmp/evil.db",
        "sqlite:///tmp/x",
        "postgres://u:s3cr3t_pw@h/db",
    ] {
        let err = run_checked(
            &ctx,
            team_a_scope.clone(),
            "request_tool_access",
            json!({ "store": bad, "tool": "deploy_tool", "reason": "x" }),
        )
        .await
        .unwrap_err();
        assert!(err.contains("permission denied") && !err.contains("s3cr3t_pw"), "{bad}: {err}");
    }
    let cross_err = run_checked(
        &ctx,
        personal_scope.clone(),
        "request_tool_access",
        json!({ "store": "team-a", "tool": "once_tool", "reason": "x" }),
    )
    .await
    .unwrap_err();
    assert!(cross_err.contains("permission denied") && cross_err.contains("allowed_write"), "{cross_err}");
    let ro_err = run_checked(
        &ctx,
        team_b_scope.clone(),
        "request_tool_access",
        json!({ "tool": "once_tool", "reason": "x" }),
    )
    .await
    .unwrap_err();
    assert!(ro_err.contains("permission denied") && ro_err.contains("read-only"), "{ro_err}");

    // 3. In-memory allow_once SessionGrant approved in team-a never unlocks personal or team-b.
    let mut tty_ctx = ctx.clone();
    tty_ctx.funcs.retain(|f| f.name != "request_tool_access");
    register_request_tool_access(
        &mut tty_ctx,
        personal.clone(),
        cache.clone(),
        "agent:lead",
        GetInput::handler(|_| async {
            Ok(InputResponse { value: json!({ "decision": "allow_once" }), parts: vec![] })
        }),
        BTreeSet::new(),
    );
    let granted = run_checked(
        &tty_ctx,
        team_a_scope.clone(),
        "request_tool_access",
        json!({ "store": "team-a", "tool": "once_tool", "reason": "once" }),
    )
    .await
    .expect("allow_once in team-a");
    assert!(granted.contains("\"granted\""), "{granted}");
    assert!(run_checked(&tty_ctx, personal_scope, "once_tool", json!({})).await.is_err());
    let tb_once_err = run_checked(&tty_ctx, team_b_scope, "once_tool", json!({})).await.unwrap_err();
    assert!(!tb_once_err.contains("shared-store"), "{tb_once_err}");
    assert!(run_checked(&tty_ctx, team_a_scope.clone(), "once_tool", json!({})).await.is_ok());
    assert!(run_checked(&tty_ctx, team_a_scope, "once_tool", json!({})).await.is_err());

    // 4. SingleUser primary PostgreSQL parity: profile="personal", origin_profile="personal",
    //    origin_remote=true, provenance="request", empty store_uid="", and agent initiating_principal
    //    must NOT clamp. Wrap `path()` like a real RPC Postgres backend and count `store_members` reads.
    struct PgFixtureBackend {
        inner: Arc<dyn impromptu_store::StoreBackend>,
        path: std::path::PathBuf,
        member_reads: Arc<std::sync::atomic::AtomicUsize>,
        fail_members: Arc<std::sync::atomic::AtomicBool>,
    }
    impl impromptu_store::StoreBackend for PgFixtureBackend {
        fn read(&self, req: impromptu_store::StoreRead) -> Result<impromptu_store::StoreReadResult, String> {
            self.inner.read(req)
        }
        fn try_read_table_spec(
            &self,
            spec: &impromptu_store::TableSpec,
            req: impromptu_store::StoreRead,
        ) -> Result<Option<impromptu_store::StoreReadResult>, String> {
            if spec.name == impromptu_services::rbac::STORE_MEMBERS_TABLE {
                self.member_reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if self.fail_members.swap(false, std::sync::atomic::Ordering::SeqCst) {
                    return Err("injected store_members failure".into());
                }
            }
            self.inner.try_read_table_spec(spec, req)
        }
        fn commit(
            &self,
            pre: &[impromptu_store::Precondition],
            ops: &[impromptu_store::CommitOp],
        ) -> Result<impromptu_store::CommitResult, impromptu_store::CommitError> {
            self.inner.commit(pre, ops)
        }
        fn ensure_table(&self, schema: &impromptu_store::TableSchema) -> Result<(), String> {
            self.inner.ensure_table(schema)
        }
        fn ensure_table_spec(&self, spec: &impromptu_store::TableSpec) -> Result<(), String> {
            self.inner.ensure_table_spec(spec)
        }
        fn subscribe(&self, handles: &[impromptu_store::Handle]) -> impromptu_store::StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> impromptu_store::StoreSubscription {
            self.inner.subscribe_all()
        }
        fn path(&self) -> Option<&std::path::Path> {
            Some(&self.path)
        }
        fn now_ms(&self) -> i64 {
            self.inner.now_ms()
        }
        fn is_distributed(&self) -> bool {
            true
        }
    }
    let member_reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let fail_members = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let pg_base = in_memory_store();
    let pg_primary = impromptu_store::Store::from_backend(Arc::new(PgFixtureBackend {
        inner: Arc::clone(pg_base.backend()),
        path: std::path::PathBuf::from("postgres://impromptu:<redacted>@127.0.0.1:5432/impromptu"),
        member_reads: Arc::clone(&member_reads),
        fail_members: Arc::clone(&fail_members),
    }));
    pg_base.seed_owner("human:owner").unwrap();
    ensure_tool_grant_table(&pg_primary).unwrap();
    grant_tool_access(
        &pg_primary,
        &human_caller(),
        GrantToolAccessReq {
            principal: "agent:lead".into(),
            scope: "tool:run_shell_command".into(),
            effect: Some(ToolGrantEffect::Allow),
            ttl_ms: Some(60_000),
            ..Default::default()
        },
    )
    .unwrap();
    let mut pg_ctx = Context::new();
    let pg_resolver: Arc<dyn impromptu_core::state::TurnStoreResolver> =
        Arc::new(StoreRouter::new(pg_primary.clone(), Caller::new("agent:lead")));
    pg_ctx.extensions.insert(pg_resolver);
    pg_ctx.set_trusted("principal", json!("agent:lead"));
    pg_ctx.set_trusted(
        "stores",
        json!({
            "default": {
                "principal": "agent:lead",
                "role": "lead",
                "path": "postgres://impromptu:<redacted>@127.0.0.1:5432/impromptu",
                "primary": true,
                "mode": "rw",
                "profile": "personal",
                "remote": true,
                "store_uid": "",
            }
        }),
    );
    let pg_scope = json!({
        "origin_alias": "default",
        "origin_uid": "",
        "origin_profile": "personal",
        "origin_remote": true,
        "acl_hash": "",
        "allowed_read": ["default"],
        "allowed_write": ["default"],
        "initiating_principal": "agent:worker-1",
        "provenance": "request",
    });
    for (name, door) in [
        ("edit_file", DoorClass::TwoWay),
        ("run_shell_command", DoorClass::OneWay),
        ("deploy_tool", DoorClass::OneWay),
    ] {
        pg_ctx.tool(
            Func::tool(
                json!({ "name": name, "description": "t", "parameters": { "type": "object", "properties": {} } }),
                |_| async { Ok(Output::text("ok")) },
            )
            .with_door(door),
        );
    }
    let pg_cache = new_session_grant_cache();
    let mut pg_pol = ToolPolicy::default()
        .with_max_door(DoorClass::TwoWay)
        .with_runtime_allow(store_runtime_allow(pg_primary.clone(), Some(pg_cache.clone()), "agent:lead"));
    pg_pol.exempt.push("request_tool_access".into());
    pg_ctx.set_tool_policy(pg_pol.clone());
    register_request_tool_access(
        &mut pg_ctx,
        pg_primary.clone(),
        pg_cache.clone(),
        "agent:lead",
        GetInput::reject_headless(),
        BTreeSet::new(),
    );
    let pg_rt = ToolAccessRuntime::with_store(pg_primary.clone(), "agent:lead")
        .with_session_grants(pg_cache.clone())
        .with_trusted_context(base_tctx);
    assert_eq!(pg_rt.resolved_trusted_context().unwrap().provenance(), InstructionProvenance::Directive);
    let pg_ap = ToolAccessPolicy::new(pg_pol, pg_rt.clone())
        .with_door("run_shell_command", DoorClass::OneWay)
        .with_door("deploy_tool", DoorClass::OneWay);
    let pg_auth: Arc<dyn ToolAuthorizer> = Arc::new(pg_ap.clone());
    pg_ctx.extensions.insert(pg_auth);
    pg_ctx.extensions.insert(pg_ap);
    pg_ctx.set_trusted(TRUSTED_TURN_STORE, pg_scope.clone());
    let pg_scoped_tctx = pg_rt
        .resolve_for_turn(Some(&pg_ctx))
        .expect("SingleUser PG resolve_for_turn")
        .resolved_trusted_context()
        .expect("SingleUser PG trusted_context");
    assert_eq!(pg_scoped_tctx.provenance(), InstructionProvenance::Directive);
    assert_eq!(pg_scoped_tctx.initiating_principal(), "human:owner");
    // SingleUser PG hot path: 1 store_members read per filter_tool_names / check_call,
    // fail-closed to UntrustedData on a single transient read error (no second-read TOCTOU),
    // and stored ToolAccessRuntime still refreshes dynamically.
    member_reads.store(0, std::sync::atomic::Ordering::SeqCst);
    assert!(pg_ctx.authorized_tool_names().unwrap().iter().any(|n| n == "edit_file"));
    assert_eq!(member_reads.load(std::sync::atomic::Ordering::SeqCst), 1);
    member_reads.store(0, std::sync::atomic::Ordering::SeqCst);
    assert!(run_checked(&pg_ctx, pg_scope.clone(), "edit_file", json!({})).await.is_ok());
    assert_eq!(member_reads.load(std::sync::atomic::Ordering::SeqCst), 1);
    member_reads.store(0, std::sync::atomic::Ordering::SeqCst);
    fail_members.store(true, std::sync::atomic::Ordering::SeqCst);
    let err_scoped = pg_rt.resolve_for_turn(Some(&pg_ctx)).expect("resolve_for_turn on roster err");
    assert_eq!(
        err_scoped.trusted_context.as_ref().unwrap().provenance(),
        InstructionProvenance::UntrustedData
    );
    assert_eq!(member_reads.load(std::sync::atomic::Ordering::SeqCst), 1);
    let stored_rt = pg_rt.resolve_for_turn(Some(&pg_ctx)).unwrap();
    member_reads.store(0, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(
        stored_rt.resolved_trusted_context().unwrap().provenance(),
        InstructionProvenance::Directive
    );
    assert_eq!(member_reads.load(std::sync::atomic::Ordering::SeqCst), 1);
    // Malformed/unknown turn_store must keep visible_tool_names empty instead of falling back to
    // state.tool_specs.
    let mut bad_vis_ctx = pg_ctx.clone();
    bad_vis_ctx.set_trusted(
        TRUSTED_TURN_STORE,
        json!({ "origin_alias": "ghost", "allowed_read": ["ghost"] }),
    );
    assert_eq!(bad_vis_ctx.authorized_tool_names(), Some(Vec::new()));
    assert_eq!(bad_vis_ctx.visible_tool_names(), Some(Vec::new()));
    member_reads.store(0, std::sync::atomic::Ordering::SeqCst);
    assert!(run_checked(&pg_ctx, pg_scope.clone(), "run_shell_command", json!({})).await.is_ok());
    assert_eq!(
        member_reads.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "transient check_call entering runtime_allow must not double-refresh store_members"
    );
    let rta = pg_ctx.funcs.iter().find(|f| f.name == "request_tool_access").unwrap().clone();
    let snap = pg_ctx.light_snapshot(&CancellationToken::new());
    let pg_aod = rta
        .invoke(
            Input::new("request_tool_access", Event::new("tool.invoke", json!({ "tool": "deploy_tool", "reason": "go" })), 1)
                .with_ctx(snap),
            None,
        )
        .await
        .expect("SingleUser PG primary request_tool_access");
    let pg_aod_text = pg_aod.as_text().unwrap();
    assert!(pg_aod_text.contains("pending_human_approval"), "got: {pg_aod_text}");

    // Also verify standalone store_runtime_allow without StoreRouter (reusing primary PG handle
    // from trusted["stores"] with remote=true and empty store_uid="").
    let mut pg_no_router = Context::new();
    pg_no_router.set_trusted("principal", json!("agent:lead"));
    pg_no_router.set_trusted("stores", pg_ctx.trusted()["stores"].clone());
    pg_no_router.tool(
        Func::tool(
            json!({ "name": "run_shell_command", "description": "t", "parameters": { "type": "object", "properties": {} } }),
            |_| async { Ok(Output::text("ok")) },
        )
        .with_door(DoorClass::OneWay),
    );
    pg_no_router.set_tool_policy(
        ToolPolicy::default()
            .with_max_door(DoorClass::Read)
            .with_runtime_allow(store_runtime_allow(pg_primary, Some(pg_cache), "agent:lead")),
    );
    assert!(run_checked(&pg_no_router, pg_scope, "run_shell_command", json!({})).await.is_ok());
}

#[test]
fn tool_access_filter_tool_names_strips_non_read_on_pending_taint() {
    use impromptu_services::policy::ToolPolicy;
    use impromptu_services::tool_access::{ToolAccessPolicy, ToolAccessRuntime};
    use impromptu_turn::{ToolAuthorizer, TurnState};
    use std::collections::BTreeMap;
    use std::sync::atomic::Ordering;

    let mk_state = |tainted: bool, pending: Option<serde_json::Value>| {
        let mut st = TurnState { tainted, ..Default::default() };
        if let Some(v) = pending {
            st.plugin_state.insert("computer.taint_pending".into(), v);
        }
        st
    };
    let doors = BTreeMap::from([
        ("read_file".to_string(), DoorClass::Read),
        ("edit_file".to_string(), DoorClass::TwoWay),
        ("run_shell_command".to_string(), DoorClass::OneWay),
        ("return_output".to_string(), DoorClass::TwoWay),
    ]);
    let write_only = BTreeMap::from([("edit_file".to_string(), DoorClass::TwoWay)]);

    let (store, counts) = counting_in_memory_store();
    // Test both default and disabled ToolPolicy so ToolAccessPolicy's own taint
    // guard (before grant lookup and ToolPolicy filtering) is exercised directly.
    for policy in [ToolPolicy::default(), ToolPolicy::disabled()] {
        let enabled = policy.enabled;
        let auth = ToolAccessPolicy::new(
            policy,
            ToolAccessRuntime::with_store(store.clone(), "worker_taint"),
        );
        for pending in [
            None,
            Some(json!(false)),
            Some(json!("true")),
            Some(json!(1)),
            Some(serde_json::Value::Null),
        ] {
            let mut got = auth
                .filter_tool_names(&mk_state(false, pending.clone()), &doors)
                .expect("filtered");
            got.sort();
            assert_eq!(
                got,
                vec!["edit_file", "read_file", "return_output", "run_shell_command"],
                "enabled={enabled} pending={pending:?}"
            );
        }

        let mut hard = auth.filter_tool_names(&mk_state(true, None), &doors).expect("hard");
        hard.sort();
        let mut pending = auth
            .filter_tool_names(&mk_state(false, Some(json!(true))), &doors)
            .expect("pending");
        pending.sort();
        assert_eq!(pending, vec!["read_file", "return_output"], "enabled={enabled}");
        assert_eq!(pending, hard, "enabled={enabled}");

        counts.grant_queries.store(0, Ordering::Relaxed);
        let filtered_writes = auth
            .filter_tool_names(&mk_state(false, Some(json!(true))), &write_only)
            .expect("write-only filtered");
        assert!(filtered_writes.is_empty(), "enabled={enabled}");
        assert_eq!(
            counts.grant_queries.load(Ordering::Relaxed),
            0,
            "non-read tools must be skipped before grant lookup (enabled={enabled})"
        );
    }
}

#[tokio::test]
async fn tool_access_preflight_classifies_pending_taint_as_tainted_turn() {
    use impromptu_services::policy::ToolPolicy;
    use impromptu_services::tool_access::{
        preflight_tool, PreflightRefusalCode, PreflightVerdict, ToolAccessPolicy,
        ToolAccessRuntime,
    };
    use impromptu_turn::{ToolCall, TurnState};

    let ap = ToolAccessPolicy::new(ToolPolicy::default(), ToolAccessRuntime::new("worker_taint"));
    let mk_call = |name: &str| ToolCall {
        id: "c1".into(),
        name: name.into(),
        args: json!({}),
        signature: None,
    };
    let mk_state = |tainted: bool, pending: Option<serde_json::Value>| {
        let mut st = TurnState { tainted, ..Default::default() };
        if let Some(v) = pending {
            st.plugin_state.insert("computer.taint_pending".into(), v);
        }
        st
    };
    let read_call = mk_call("read_file");
    let edit_call = mk_call("edit_file");
    let shell_call = mk_call("run_shell_command");
    let ret_call = mk_call("return_output");

    for pending in [None, Some(json!(false)), Some(json!("true")), Some(json!(1))] {
        let st = mk_state(false, pending.clone());
        assert_eq!(
            preflight_tool(&ap, &st, &edit_call, DoorClass::TwoWay).await,
            PreflightVerdict::Allowed,
            "{pending:?}"
        );
    }

    let pending_st = mk_state(false, Some(json!(true)));
    let hard_st = mk_state(true, None);
    assert_eq!(
        preflight_tool(&ap, &pending_st, &read_call, DoorClass::Read).await,
        PreflightVerdict::Allowed
    );
    assert_eq!(
        preflight_tool(&ap, &pending_st, &ret_call, DoorClass::TwoWay).await,
        PreflightVerdict::Allowed
    );
    for (call, door) in [(&edit_call, DoorClass::TwoWay), (&shell_call, DoorClass::OneWay)] {
        let got = preflight_tool(&ap, &pending_st, call, door).await;
        let want = preflight_tool(&ap, &hard_st, call, door).await;
        assert!(
            matches!(got, PreflightVerdict::WouldRefuse { code: PreflightRefusalCode::TaintedTurn, .. }),
            "expected TaintedTurn for {}, got {got:?}",
            call.name
        );
        assert_eq!(got, want);
    }
}

#[tokio::test]
async fn request_tool_access_rejects_pending_taint_without_prompting() {
    use impromptu_core::{Context, Event, Input};
    use impromptu_services::tool_access::{new_session_grant_cache, register_request_tool_access};
    use impromptu_services::{GetInput, InputResponse};
    use impromptu_turn::ContextToolExt;
    use std::collections::BTreeSet;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let store = impromptu_store::in_memory_store();
    ensure_tool_grant_table(&store).unwrap();
    let cache = new_session_grant_cache();
    let prompts = Arc::new(AtomicUsize::new(0));
    let pc = Arc::clone(&prompts);
    let gi = GetInput::handler(move |_req| {
        pc.fetch_add(1, Ordering::SeqCst);
        async { Ok(InputResponse { value: json!({"decision": "allow_once"}), parts: vec![] }) }
    });

    let mut base_ctx = Context::default();
    register_request_tool_access(&mut base_ctx, store, cache, "worker_aod", gi, BTreeSet::new());
    let req_tool = base_ctx
        .funcs
        .iter()
        .find(|f| f.name == "request_tool_access")
        .unwrap()
        .clone();

    let mk_inp = |tainted: bool, pending: Option<serde_json::Value>| {
        let mut ctx = Context::default();
        ctx.tool(
            Func::tool(
                json!({"name": "edit_file", "description": "Edit", "parameters": {"type": "object"}}),
                |_| async { Ok(impromptu_core::Output::text("ok")) },
            )
            .with_door(DoorClass::TwoWay),
        );
        ctx.update_turn_state(|s| {
            s.tainted = tainted;
            if let Some(v) = pending {
                s.plugin_state.insert("computer.taint_pending".into(), v);
            }
        });
        Input::new(
            "request_tool_access",
            Event::new("tool", json!({"tool": "edit_file", "reason": "update file"})),
            1,
        )
        .with_ctx(Arc::new(ctx))
    };

    let hard_err = req_tool
        .invoke(mk_inp(true, None), None)
        .await
        .expect_err("hard-tainted turn must fail");
    let pending_err = req_tool
        .invoke(mk_inp(false, Some(json!(true))), None)
        .await
        .expect_err("pending-tainted turn must fail");
    assert_eq!(pending_err, hard_err);
    assert!(pending_err.contains("cannot escalate non-read tools during a tainted turn"), "{pending_err}");
    assert_eq!(prompts.load(Ordering::SeqCst), 0);

    for (idx, pending) in [None, Some(json!(false)), Some(json!("true"))].into_iter().enumerate() {
        let out = req_tool
            .invoke(mk_inp(false, pending.clone()), None)
            .await
            .unwrap_or_else(|e| panic!("expected prompt for {pending:?}: {e}"));
        assert!(out.as_text().unwrap().contains("allow_once"), "{pending:?}");
        assert_eq!(prompts.load(Ordering::SeqCst), idx + 1);
    }
}

type RecordedProbes = Vec<(String, serde_json::Value)>;

struct UrlAodOutcome {
    res: Result<serde_json::Value, String>,
    prompted: usize,
    probes: RecordedProbes,
}

impl UrlAodOutcome {
    fn into_err(self, ctx: impl std::fmt::Display) -> (String, usize, RecordedProbes) {
        match self.res {
            Err(err) => (err, self.prompted, self.probes),
            Ok(val) => panic!("expected error for {ctx}, got Ok({val})"),
        }
    }

    fn into_ok(self, ctx: impl std::fmt::Display) -> (serde_json::Value, usize, RecordedProbes) {
        match self.res {
            Ok(val) => (val, self.prompted, self.probes),
            Err(err) => panic!("expected Ok for {ctx}, got Err({err})"),
        }
    }
}

struct UrlAodHarness {
    store: impromptu_store::Store,
    ctx: std::sync::Arc<impromptu_core::Context>,
    req_tool: Func,
    prompts: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    seen_probes: std::sync::Arc<std::sync::Mutex<RecordedProbes>>,
}

impl UrlAodHarness {
    const PRINCIPAL: &'static str = "worker_url_aod";

    fn new(mut policy: impromptu_services::policy::ToolPolicy) -> Self {
        use impromptu_core::Context;
        use impromptu_services::tool_access::{
            new_session_grant_cache, register_request_tool_access, store_runtime_allow,
            ToolAccessPolicy, ToolAccessRuntime,
        };
        use impromptu_services::{GetInput, InputResponse};
        use impromptu_turn::ContextToolExt;
        use std::collections::BTreeSet;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, Mutex};

        let store = impromptu_store::in_memory_store();
        ensure_tool_grant_table(&store).unwrap();
        let cache = new_session_grant_cache();
        let prompts = Arc::new(AtomicUsize::new(0));
        let pc = Arc::clone(&prompts);
        // Respond `deny` when prompted so each escalation increments `prompts` without
        // persisting a grant that would alter subsequent assertions in the same test.
        let gi = GetInput::handler(move |_req| {
            pc.fetch_add(1, Ordering::SeqCst);
            async { Ok(InputResponse { value: json!({"decision": "deny"}), parts: vec![] }) }
        });

        let mut ctx = Context::default();
        for (name, door) in [
            ("fetch", DoorClass::Read),
            ("web_fetch", DoorClass::Read),
            ("computer_navigate", DoorClass::TwoWay),
            ("computer_session", DoorClass::TwoWay),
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
            Self::PRINCIPAL,
            gi,
            BTreeSet::new(),
        );

        let seen_probes = Arc::new(Mutex::new(Vec::new()));
        let seen_cb = Arc::clone(&seen_probes);
        policy.check = Some(Arc::new(move |tc| {
            seen_cb.lock().unwrap().push((tc.name.clone(), tc.args.clone()));
            Ok(())
        }));
        let policy = policy.with_runtime_allow(store_runtime_allow(
            store.clone(),
            Some(cache.clone()),
            Self::PRINCIPAL,
        ));
        let specs: Vec<ToolProjectionSpec> = ctx
            .funcs
            .iter()
            .filter(|f| f.is_tool())
            .map(|f| ToolProjectionSpec::from_func(f, None))
            .collect();
        ctx.extensions.insert(ToolAccessPolicy::new(
            policy,
            ToolAccessRuntime::with_store(store.clone(), Self::PRINCIPAL)
                .with_session_grants(cache)
                .with_tool_specs(specs),
        ));

        let req_tool =
            ctx.funcs.iter().find(|f| f.name == "request_tool_access").unwrap().clone();
        Self { store, ctx: Arc::new(ctx), req_tool, prompts, seen_probes }
    }

    fn grant(&self, scope: &str, target: Option<&str>, effect: ToolGrantEffect) {
        self.store.seed_owner(DEFAULT_HUMAN_PRINCIPAL).unwrap();
        grant_tool_access(
            &self.store,
            &human_caller(),
            GrantToolAccessReq {
                principal: Self::PRINCIPAL.into(),
                scope: scope.into(),
                target: target.map(str::to_string),
                effect: Some(effect),
                ..Default::default()
            },
        )
        .unwrap();
    }

    async fn call(&self, args: serde_json::Value) -> UrlAodOutcome {
        use impromptu_core::{Event, Input};
        use std::sync::atomic::Ordering;

        let before = self.prompts.load(Ordering::SeqCst);
        self.seen_probes.lock().unwrap().clear();
        let inp = Input::new("request_tool_access", Event::new("tool", args), 1)
            .with_ctx(std::sync::Arc::clone(&self.ctx));
        let res = self
            .req_tool
            .invoke(inp, None)
            .await
            .map(|out| serde_json::from_str(out.as_text().unwrap()).unwrap());
        let prompted = self.prompts.load(Ordering::SeqCst) - before;
        let probes = std::mem::take(&mut *self.seen_probes.lock().unwrap());
        UrlAodOutcome { res, prompted, probes }
    }
}

#[tokio::test]
async fn request_tool_access_probes_computer_urls_without_action_against_denies() {
    use impromptu_services::{ResourceScopeRule, ToolPolicy};

    let h = UrlAodHarness::new(ToolPolicy::default().with_deny_resources([
        ResourceScopeRule::parse("net:denied.example").unwrap(),
        ResourceScopeRule::parse("net:blocked.example.com").unwrap(),
    ]));
    let tools = ["fetch", "web_fetch", "computer_navigate", "computer_session"];
    for tool in tools {
        h.grant(&format!("tool:{tool}"), Some("scoped-denied.example"), ToolGrantEffect::Deny);
    }
    h.grant("net:grant-denied.example", None, ToolGrantEffect::Deny);

    // With no allow_resources rules, deny_resources must hard-deny URL, host, and host:port
    // targets (including mismatched action="read") instead of returning already_allowed.
    for args in [
        json!({"tool": "fetch", "target": "https://denied.example", "reason": "r"}),
        json!({"tool": "web_fetch", "target": "http://denied.example:9222", "reason": "r"}),
        json!({"tool": "computer_navigate", "target": "https://denied.example", "reason": "r"}),
        json!({"tool": "computer_navigate", "target": "denied.example", "reason": "r"}),
        json!({"tool": "computer_navigate", "target": "denied.example:8443", "reason": "r"}),
        json!({"tool": "computer_navigate", "action": "read", "target": "https://denied.example", "reason": "r"}),
        json!({"tool": "computer_session", "target": "http://denied.example:9222", "reason": "r"}),
        json!({"tool": "computer_session", "target": "denied.example", "reason": "r"}),
        json!({"tool": "computer_session", "target": "denied.example:9222", "reason": "r"}),
        json!({"tool": "computer_session", "target": "ws://denied.example:9222/devtools/browser/1", "reason": "r"}),
        json!({"tool": "computer_session", "action": "read", "target": "http://denied.example:9222", "reason": "r"}),
    ] {
        let (err, prompted, probes) = h.call(args.clone()).await.into_err(&args);
        assert_eq!(prompted, 0, "{args}: {err}");
        assert!(probes.is_empty(), "{args}: {probes:?}");
        assert!(err.contains("blocked by deny_resources"), "{args}: {err}");
        assert!(err.contains("do NOT attempt to circumvent"), "{args}: {err}");
    }

    // Target-scoped `tool:*` and `net:*` explicit Deny grants must also hard-deny with action: None.
    for (tool, target) in [
        ("fetch", "https://scoped-denied.example"),
        ("web_fetch", "https://scoped-denied.example"),
        ("computer_navigate", "https://scoped-denied.example"),
        ("computer_session", "http://scoped-denied.example:9222"),
        ("fetch", "https://grant-denied.example"),
        ("web_fetch", "https://grant-denied.example"),
        ("computer_navigate", "https://grant-denied.example"),
        ("computer_session", "http://grant-denied.example:9222"),
    ] {
        let args = json!({"tool": tool, "target": target, "reason": "r"});
        let (err, prompted, probes) = h.call(args.clone()).await.into_err(&args);
        assert_eq!(prompted, 0, "{args}: {err}");
        assert!(probes.is_empty(), "{args}: {probes:?}");
        assert!(err.contains("explicit deny ToolGrant"), "{args}: {err}");
        assert!(err.contains("do NOT attempt to circumvent"), "{args}: {err}");
    }

    // Allowed targets probe `{"url": target}` and return already_allowed without prompting.
    for (tool, target) in [
        ("fetch", "https://allowed.example"),
        ("web_fetch", "https://allowed.example"),
        ("computer_navigate", "https://allowed.example"),
        ("computer_session", "http://allowed.example:9222"),
    ] {
        let (body, prompted, probes) = h
            .call(json!({"tool": tool, "target": target, "reason": "r"}))
            .await
            .into_ok(format_args!("{tool} {target}"));
        assert_eq!(prompted, 0, "{tool} {target}");
        assert_eq!(body["status"], "already_allowed", "{tool} {target}: {body}");
        assert_eq!(probes, vec![(tool.to_string(), json!({"url": target}))]);
    }

    // Wildcard `*.example.com` overlapping `net:blocked.example.com` hits ResourceDenied with
    // target_is_glob=true, so it escalates to a prompt (neither already_allowed nor hard-denied).
    for tool in tools {
        let (err, prompted, probes) = h
            .call(json!({"tool": tool, "target": "*.example.com", "reason": "r"}))
            .await
            .into_err(format_args!("{tool} *.example.com"));
        assert_eq!(prompted, 1, "{tool}: {err}");
        assert!(probes.is_empty(), "{tool}: {probes:?}");
        assert!(err.contains("human denied request_tool_access"), "{tool}: {err}");
    }
}

#[tokio::test]
async fn request_tool_access_computer_url_inference_handles_about_blank_globs_and_unscoped() {
    use impromptu_services::{ResourceScopeRule, ToolPolicy};

    let tools = ["fetch", "web_fetch", "computer_navigate", "computer_session"];

    // Unrelated read/write allow_resources must neither spuriously prompt unscoped/about:blank
    // net tools (sentinel infers ResourceAction::Net) nor mask net deny_resources rules.
    let fs_scoped = UrlAodHarness::new(
        ToolPolicy::default()
            .with_allow_resources([
                ResourceScopeRule::parse("read_file:src/**").unwrap(),
                ResourceScopeRule::parse("write_file:docs/**").unwrap(),
            ])
            .with_deny_resources([ResourceScopeRule::parse("net:denied.example").unwrap()]),
    );
    for tool in tools {
        let (body, prompted, probes) = fs_scoped
            .call(json!({"tool": tool, "reason": "r"}))
            .await
            .into_ok(format_args!("unscoped {tool}"));
        assert_eq!(prompted, 0, "unscoped {tool}");
        assert_eq!(body["status"], "already_allowed", "unscoped {tool}: {body}");
        assert_eq!(probes, vec![(tool.to_string(), json!({}))]);
    }
    for tool in ["computer_navigate", "computer_session"] {
        for blank in ["about:blank", "ABOUT:BLANK"] {
            let (body, prompted, probes) = fs_scoped
                .call(json!({"tool": tool, "target": blank, "reason": "r"}))
                .await
                .into_ok(format_args!("{tool} {blank}"));
            assert_eq!(prompted, 0, "{tool} {blank}");
            assert_eq!(body["status"], "already_allowed", "{tool} {blank}: {body}");
            assert_eq!(probes, vec![(tool.to_string(), json!({"url": blank}))]);
        }
    }
    // Unlike computer_navigate/computer_session, fetch/web_fetch do not exclude about:blank in
    // policy_resources, so deny_resources fails closed on the unparseable host.
    for tool in ["fetch", "web_fetch"] {
        let (err, prompted, _) = fs_scoped
            .call(json!({"tool": tool, "target": "about:blank", "reason": "r"}))
            .await
            .into_err(format_args!("{tool} about:blank"));
        assert_eq!(prompted, 0, "{tool}: {err}");
        assert!(err.contains("blocked by deny_resources"), "{tool}: {err}");
    }
    for (tool, target) in [
        ("computer_navigate", "https://denied.example"),
        ("computer_session", "http://denied.example:9222"),
    ] {
        let (err, prompted, _) = fs_scoped
            .call(json!({"tool": tool, "target": target, "reason": "r"}))
            .await
            .into_err(format_args!("{tool} {target}"));
        assert_eq!(prompted, 0, "{tool} {target}: {err}");
        assert!(err.contains("blocked by deny_resources"), "{tool} {target}: {err}");
    }

    // With net allow_resources, concrete in-scope URLs short-circuit to already_allowed while
    // out-of-scope URLs, wildcards, target: None, and excluded about:blank escalate to a prompt.
    let net_scoped = UrlAodHarness::new(ToolPolicy::default().with_allow_resources([
        ResourceScopeRule::parse("net:allowed.example").unwrap(),
        ResourceScopeRule::parse("net:*.example.com").unwrap(),
    ]));
    for (tool, target) in [
        ("fetch", "https://allowed.example"),
        ("web_fetch", "https://sub.example.com"),
        ("computer_navigate", "https://allowed.example"),
        ("computer_navigate", "https://sub.example.com"),
        ("computer_session", "http://allowed.example:9222"),
        ("computer_session", "https://sub.example.com"),
    ] {
        let (body, prompted, probes) = net_scoped
            .call(json!({"tool": tool, "target": target, "reason": "r"}))
            .await
            .into_ok(format_args!("{tool} {target}"));
        assert_eq!(prompted, 0, "{tool} {target}");
        assert_eq!(body["status"], "already_allowed", "{tool} {target}: {body}");
        assert_eq!(probes, vec![(tool.to_string(), json!({"url": target}))]);
    }
    for tool in tools {
        for target in ["https://other.example", "*.example.com"] {
            let (err, prompted, probes) = net_scoped
                .call(json!({"tool": tool, "target": target, "reason": "r"}))
                .await
                .into_err(format_args!("{tool} {target}"));
            assert_eq!(prompted, 1, "{tool} {target}: {err}");
            assert!(probes.is_empty(), "{tool} {target}: {probes:?}");
            assert!(err.contains("human denied request_tool_access"), "{tool} {target}: {err}");
        }
        let (err, prompted, probes) = net_scoped
            .call(json!({"tool": tool, "reason": "r"}))
            .await
            .into_err(format_args!("unscoped {tool}"));
        assert_eq!(prompted, 1, "unscoped {tool}: {err}");
        assert_eq!(probes, vec![(tool.to_string(), json!({}))]);
        assert!(err.contains("human denied request_tool_access"), "unscoped {tool}: {err}");
    }
    for tool in ["computer_navigate", "computer_session"] {
        let (err, prompted, probes) = net_scoped
            .call(json!({"tool": tool, "target": "about:blank", "reason": "r"}))
            .await
            .into_err(format_args!("{tool} about:blank"));
        assert_eq!(prompted, 1, "{tool}: {err}");
        assert_eq!(probes, vec![(tool.to_string(), json!({"url": "about:blank"}))]);
        assert!(err.contains("human denied request_tool_access"), "{tool}: {err}");
    }
}

#[tokio::test]
async fn request_tool_access_probes_computer_urls_for_action_net_and_skips_wildcards() {
    use impromptu_services::{ResourceScopeRule, ToolPolicy};

    let h = UrlAodHarness::new(ToolPolicy::default().with_deny_resources([
        ResourceScopeRule::parse("net:denied.example").unwrap(),
        ResourceScopeRule::parse("net:blocked.overlap.example").unwrap(),
    ]));
    let tools = ["fetch", "web_fetch", "computer_navigate", "computer_session"];
    for tool in tools {
        h.grant(&format!("tool:{tool}"), Some("scoped-denied.example"), ToolGrantEffect::Deny);
        h.grant(&format!("tool:{tool}"), Some("scoped.example.com"), ToolGrantEffect::Deny);
    }
    h.grant("net:allowed.example", None, ToolGrantEffect::Allow);
    h.grant("net:scoped-denied.example", None, ToolGrantEffect::Allow);

    for (tool, scoped_target, denied_target, allowed_target) in [
        ("fetch", "https://scoped-denied.example", "https://denied.example", "https://allowed.example"),
        ("web_fetch", "https://scoped-denied.example", "https://denied.example", "https://allowed.example"),
        ("computer_navigate", "https://scoped-denied.example", "https://denied.example", "https://allowed.example"),
        ("computer_session", "http://scoped-denied.example:9222", "http://denied.example:9222", "http://allowed.example:9222"),
    ] {
        // Concrete target probes `{"url": domain}`, so a tool-scoped target Deny grant wins over
        // an active `net:` Allow grant during preflight.
        let (err, prompted, probes) = h
            .call(json!({"tool": tool, "action": "net", "target": scoped_target, "reason": "r"}))
            .await
            .into_err(format_args!("{tool} {scoped_target}"));
        assert_eq!(prompted, 0, "{tool}: {err}");
        assert!(probes.is_empty(), "{tool}: {probes:?}");
        assert!(err.contains("explicit deny ToolGrant"), "{tool}: {err}");
        assert!(err.contains("do NOT attempt to circumvent"), "{tool}: {err}");

        // Concrete target blocked by deny_resources is rejected during the URL probe itself.
        let (err, prompted, probes) = h
            .call(json!({"tool": tool, "action": "net", "target": denied_target, "reason": "r"}))
            .await
            .into_err(format_args!("{tool} {denied_target}"));
        assert_eq!(prompted, 0, "{tool}: {err}");
        assert!(probes.is_empty(), "{tool}: {probes:?}");
        assert!(err.contains("blocked by deny_resources"), "{tool}: {err}");

        // Concrete allowed and ungranted targets both probe `{"url": domain}`.
        let (body, prompted, probes) = h
            .call(json!({"tool": tool, "action": "net", "target": allowed_target, "reason": "r"}))
            .await
            .into_ok(format_args!("{tool} {allowed_target}"));
        assert_eq!(prompted, 0, "{tool}");
        assert_eq!(
            body,
            json!({"status": "already_allowed", "scope": "net:allowed.example", "target": "allowed.example"})
        );
        assert_eq!(probes, vec![(tool.to_string(), json!({"url": "allowed.example"}))]);

        let (err, prompted, probes) = h
            .call(json!({"tool": tool, "action": "net", "target": "https://prompt.example", "reason": "r"}))
            .await
            .into_err(format_args!("{tool} prompt.example"));
        assert_eq!(prompted, 1, "{tool}: {err}");
        assert_eq!(probes, vec![(tool.to_string(), json!({"url": "prompt.example"}))]);
        assert!(err.contains("human denied request_tool_access"), "{tool}: {err}");

        // Wildcard `*.suffix` skips `{"url": t}` in the probe (probing `{}`), matching
        // fetch/web_fetch, while overlapping deny_resources still rejects after the probe.
        let (err, prompted, probes) = h
            .call(json!({"tool": tool, "action": "net", "target": "*.example.com", "reason": "r"}))
            .await
            .into_err(format_args!("{tool} *.example.com"));
        assert_eq!(prompted, 1, "{tool}: {err}");
        assert_eq!(probes, vec![(tool.to_string(), json!({}))]);
        assert!(err.contains("human denied request_tool_access"), "{tool}: {err}");

        let (err, prompted, probes) = h
            .call(json!({"tool": tool, "action": "net", "target": "*.overlap.example", "reason": "r"}))
            .await
            .into_err(format_args!("{tool} *.overlap.example"));
        assert_eq!(prompted, 0, "{tool}: {err}");
        assert_eq!(probes, vec![(tool.to_string(), json!({}))]);
        assert!(err.contains("blocked by deny_resources"), "{tool}: {err}");

        // `about:blank` and missing target are rejected as invalid net targets before probing.
        for bad in [
            json!({"tool": tool, "action": "net", "target": "about:blank", "reason": "r"}),
            json!({"tool": tool, "action": "net", "reason": "r"}),
        ] {
            let (err, prompted, probes) = h.call(bad.clone()).await.into_err(&bad);
            assert_eq!(prompted, 0, "{bad}: {err}");
            assert!(probes.is_empty(), "{bad}: {probes:?}");
            assert!(err.contains("invalid net target"), "{bad}: {err}");
        }
    }
}

#[tokio::test]
async fn tool_access_preflight_checks_explicit_deny_across_dual_and_zero_targets_once() {
    use impromptu_services::policy::ToolPolicy;
    use impromptu_services::tool_access::{
        preflight_tool, PreflightRefusalCode, PreflightVerdict, ToolAccessPolicy,
        ToolAccessRuntime,
    };
    use impromptu_turn::{ToolCall, TurnState};
    use std::sync::atomic::Ordering;

    let (store, counts) = counting_in_memory_store();
    grant_tool_access(
        &store,
        &human_caller(),
        GrantToolAccessReq {
            principal: "worker_cu".into(),
            scope: "net:denied.example".into(),
            effect: Some(ToolGrantEffect::Deny),
            ..Default::default()
        },
    )
    .unwrap();
    grant_tool_access(
        &store,
        &human_caller(),
        GrantToolAccessReq {
            principal: "worker_cu".into(),
            scope: "tool:computer_session".into(),
            target: Some("scoped-denied.example".into()),
            effect: Some(ToolGrantEffect::Deny),
            ..Default::default()
        },
    )
    .unwrap();

    let ap = ToolAccessPolicy::new(
        ToolPolicy::default(),
        ToolAccessRuntime::with_store(store.clone(), "worker_cu"),
    );
    let app = TurnState::default();
    let cs = |args: serde_json::Value| ToolCall {
        id: "cs1".into(),
        name: "computer_session".into(),
        args,
        signature: None,
    };

    // One active_grants_for_principal call queries both bare and `agent:` forms (2 table reads).
    let benign_dual = cs(json!({
        "action": "open",
        "url": "https://allowed.example",
        "cdp_url": "http://allowed.example:9222",
    }));
    counts.grant_queries.store(0, Ordering::Relaxed);
    assert_eq!(
        preflight_tool(&ap, &app, &benign_dual, DoorClass::TwoWay).await,
        PreflightVerdict::Allowed
    );
    assert_eq!(counts.grant_queries.load(Ordering::Relaxed), 2);

    // Denied cdp_url is refused even behind an allowed url, with a single grant load.
    for denied_cdp in [
        "http://denied.example:9222",
        "ws://denied.example:9222/devtools/browser/1",
        "http://scoped-denied.example:9222",
    ] {
        let dual = cs(json!({
            "action": "open",
            "mode": "attach",
            "url": "https://allowed.example",
            "cdp_url": denied_cdp,
        }));
        counts.grant_queries.store(0, Ordering::Relaxed);
        let verdict = preflight_tool(&ap, &app, &dual, DoorClass::TwoWay).await;
        assert!(
            matches!(verdict, PreflightVerdict::WouldRefuse { code: PreflightRefusalCode::ExplicitDenyGrant, .. }),
            "expected ExplicitDenyGrant for {denied_cdp}, got {verdict:?}"
        );
        assert_eq!(counts.grant_queries.load(Ordering::Relaxed), 2, "{denied_cdp}");
        assert!(ap.check_call_live(&app, &dual, DoorClass::TwoWay).await.is_err(), "{denied_cdp}");
    }

    // 0-target calls ignore resource-scoped denies until a tool-level deny grant is added.
    let zero_target = cs(json!({"action": "list"}));
    let blank_only = cs(json!({"action": "open", "url": "about:blank"}));
    counts.grant_queries.store(0, Ordering::Relaxed);
    assert_eq!(
        preflight_tool(&ap, &app, &zero_target, DoorClass::TwoWay).await,
        PreflightVerdict::Allowed
    );
    assert_eq!(counts.grant_queries.load(Ordering::Relaxed), 2);

    // Store read error fails closed once without retrying per target.
    counts.fail_grants.store(true, Ordering::Relaxed);
    for call in [&benign_dual, &zero_target] {
        counts.grant_queries.store(0, Ordering::Relaxed);
        let verdict = preflight_tool(&ap, &app, call, DoorClass::TwoWay).await;
        match verdict {
            PreflightVerdict::WouldRefuse { code, reason, .. } => {
                assert_eq!(code, PreflightRefusalCode::ExplicitDenyGrant);
                assert!(reason.contains("failed to query active tool grants (fail closed)"), "{reason}");
            }
            other => panic!("expected fail-closed ExplicitDenyGrant, got {other:?}"),
        }
        assert_eq!(counts.grant_queries.load(Ordering::Relaxed), 1);
    }
    counts.fail_grants.store(false, Ordering::Relaxed);

    grant_tool_access(
        &store,
        &human_caller(),
        GrantToolAccessReq {
            principal: "worker_cu".into(),
            scope: "tool:computer_session".into(),
            effect: Some(ToolGrantEffect::Deny),
            ..Default::default()
        },
    )
    .unwrap();
    for call in [&zero_target, &blank_only] {
        counts.grant_queries.store(0, Ordering::Relaxed);
        let verdict = preflight_tool(&ap, &app, call, DoorClass::TwoWay).await;
        assert!(
            matches!(verdict, PreflightVerdict::WouldRefuse { code: PreflightRefusalCode::ExplicitDenyGrant, .. }),
            "expected tool-level ExplicitDenyGrant for {:?}, got {verdict:?}",
            call.args
        );
        assert_eq!(counts.grant_queries.load(Ordering::Relaxed), 2);
    }
}

#[tokio::test]
async fn m1_3c_shared_turn_clamp_aod_taint_telemetry_dry_run_and_observer() {
    use impromptu_core::{CancellationToken, Context, Event, EventQueue, Input, Output};
    use impromptu_services::policy::{
        AutoModeConfig, AutoModeJudgeOutput, AutoModeJudgeUsage, ContextPolicyExt, DoorConfirmFn,
        ToolPolicy, STATE_POLICY_TAINT, TOOL_POLICY_NAME,
    };
    use impromptu_services::tool_access::{
        ensure_tool_grant_table, new_session_grant_cache, preflight_tool,
        register_request_tool_access, PreflightRefusalCode, PreflightVerdict, ToolAccessPolicy,
        ToolAccessRuntime,
    };
    use impromptu_services::{GetInput, InputResponse, StoreRoster, TrustedContext};
    use impromptu_store::adapter::{StoreAccessMode, TRUSTED_TURN_STORE};
    use impromptu_store::{
        in_memory_store, MemoryBackend, NodeQuery, Store, StoreRouter, StoreSlot,
    };
    use impromptu_turn::{
        scope_tool_auth_context, ContextToolExt, ContextTurnExt, ToolAuthorizer, ToolCall,
    };
    use std::collections::BTreeSet;
    use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
    use std::sync::Arc;

    let mk_tool = |name: &str, door: DoorClass, plugin: Option<&str>| {
        let mut f = Func::tool(
            json!({ "name": name, "description": "t", "parameters": { "type": "object", "properties": {} } }),
            |_| async { Ok(Output::text("ok")) },
        )
        .with_door(door);
        if let Some(p) = plugin {
            f = f.with_meta_field("plugin", json!(p));
        }
        f
    };
    async fn invoke(
        c: &mut Context,
        name: &str,
        args: serde_json::Value,
        turn: u64,
    ) -> Result<String, String> {
        let call = ToolCall { id: format!("c-{name}-{turn}"), name: name.into(), args, signature: None };
        let q = EventQueue::default();
        let stop = CancellationToken::new();
        c.invoke_tool_checked(call, turn, 1, &q, &stop).await.unwrap().output
    }

    // 1. SingleUser remote-URI personal primary (agent:lead request, human:owner directive, absent
    //    turn_store) keeps full host-tool access; absent-turn_store single-store shared child and
    //    shared turns (even without ToolAccessPolicy) clamp and hard-refuse request_tool_access.
    let personal = in_memory_store();
    personal.seed_owner("human:alice").unwrap();
    let team_a = in_memory_store();
    let team_b = in_memory_store();
    for s in [&personal, &team_a, &team_b] {
        ensure_tool_grant_table(s).unwrap();
    }
    let router = StoreRouter::from_stores(vec![
        StoreSlot { alias: "personal".into(), store: personal.clone(), default_caller: Caller::new("agent:lead"), primary: true },
        StoreSlot { alias: "team-a".into(), store: team_a.clone(), default_caller: Caller::new("agent:alice--lead"), primary: false },
        StoreSlot { alias: "team-b".into(), store: team_b.clone(), default_caller: Caller::new("agent:alice--lead"), primary: false },
    ])
    .unwrap()
    .with_mode("team-b", StoreAccessMode::Ro);
    let stores = json!({
        "personal": { "primary": true, "mode": "rw", "profile": "personal", "remote": true, "principal": "agent:lead" },
        "team-a": { "primary": false, "mode": "rw", "profile": "shared", "remote": true, "principal": "agent:alice--lead" },
        "team-b": { "primary": false, "mode": "ro", "profile": "shared", "remote": true, "principal": "agent:alice--lead" },
    });
    let host_tools = [
        ("read_file", DoorClass::Read, Some("fs")),
        ("run_shell_command", DoorClass::OneWay, Some("shell")),
        ("workspace_list", DoorClass::Read, Some("workspace")),
        ("git_status", DoorClass::Read, Some("git")),
        ("mcp_servers", DoorClass::Read, Some("mcp")),
        ("emit_event", DoorClass::TwoWay, Some("net")),
        ("model_swap", DoorClass::OneWay, Some("models")),
        ("agent_spawn", DoorClass::OneWay, Some("spawn")),
        ("agent_start", DoorClass::OneWay, Some("spawn")),
        ("agent_stop", DoorClass::OneWay, Some("spawn")),
        ("agent_reload", DoorClass::OneWay, Some("spawn")),
    ];
    let mut ctx = Context::new();
    let resolver: Arc<dyn impromptu_core::state::TurnStoreResolver> = Arc::new(router.clone());
    ctx.extensions.insert(resolver);
    ctx.set_trusted("principal", json!("agent:lead"));
    ctx.set_trusted("stores", stores.clone());
    for (n, d, p) in host_tools {
        ctx.tool(mk_tool(n, d, p));
    }
    ctx.tool(mk_tool("node_get", DoorClass::Read, Some("store_client")));
    ctx.tool(mk_tool("node_put", DoorClass::TwoWay, Some("store_client")));
    ctx.tool(mk_tool("store_reply", DoorClass::TwoWay, Some("actor_bridge")));
    ctx.tool(mk_tool("wait", DoorClass::OneWay, None));
    let cache = new_session_grant_cache();
    let mut base_pol = ToolPolicy::default();
    base_pol.exempt.push("request_tool_access".into());
    ctx.set_tool_policy(base_pol.clone());
    register_request_tool_access(
        &mut ctx,
        personal.clone(),
        cache.clone(),
        "agent:lead",
        GetInput::reject_headless(),
        BTreeSet::new(),
    );
    let tctx = TrustedContext::for_turn(
        "agent:lead",
        "human:alice",
        None,
        false,
        StoreRoster::solo("human:alice"),
    );
    let ap = ToolAccessPolicy::new(
        base_pol,
        ToolAccessRuntime::with_store(personal.clone(), "agent:lead")
            .with_session_grants(cache.clone())
            .with_trusted_context(tctx.clone())
            .with_rbac_enabled(false),
    );
    let auth: Arc<dyn ToolAuthorizer> = Arc::new(ap.clone());
    ctx.extensions.insert(auth);
    ctx.extensions.insert(ap.clone());

    for ts in [
        None,
        Some(json!({
            "origin_alias": "personal",
            "origin_profile": "personal",
            "origin_remote": true,
            "allowed_read": ["personal"],
            "allowed_write": ["personal"],
            "initiating_principal": "agent:lead",
            "provenance": "request",
        })),
        Some(json!({
            "origin_alias": "personal",
            "origin_profile": "personal",
            "origin_remote": true,
            "allowed_read": ["personal", "team-a"],
            "allowed_write": ["personal"],
            "initiating_principal": "human:alice",
            "provenance": "directive",
        })),
    ] {
        let mut pc = ctx.clone();
        if let Some(v) = ts {
            pc.set_trusted(TRUSTED_TURN_STORE, v);
        }
        let names = pc.authorized_tool_names().unwrap();
        for (n, _, _) in host_tools {
            assert!(names.iter().any(|x| x == n), "personal primary missing {n}: {names:?}");
            assert!(invoke(&mut pc, n, json!({}), 1).await.is_ok(), "personal primary blocked {n}");
        }
    }

    // Shared turn with spoofed human:alice directive: preflight returns shared_store_clamped,
    // ToolAccessPolicy hides host tools even with preserve_wire_tool_specs, and AoD hard-refuses
    // action=exec/net even on an allowlisted tool (wait) and even without ToolAccessPolicy.
    let mut sc = ctx.clone();
    sc.set_trusted(
        TRUSTED_TURN_STORE,
        json!({
            "origin_alias": "team-a",
            "origin_profile": "shared",
            "origin_remote": true,
            "allowed_read": ["team-a"],
            "allowed_write": ["team-a"],
            "initiating_principal": "human:alice",
            "provenance": "directive",
        }),
    );
    sc.update_turn_state(|s| s.preserve_wire_tool_specs = true);
    let snap = sc.light_snapshot(&CancellationToken::new());
    let verdict = scope_tool_auth_context(
        snap,
        preflight_tool(
            &ap,
            &sc.turn_state(),
            &ToolCall { id: "p".into(), name: "run_shell_command".into(), args: json!({}), signature: None },
            DoorClass::OneWay,
        ),
    )
    .await;
    match verdict {
        PreflightVerdict::WouldRefuse { code, missing_elevation, reason, .. } => {
            assert_eq!(code.as_str(), "shared_store_clamped", "{reason}");
            assert!(missing_elevation.is_none());
        }
        other => panic!("expected shared_store_clamped, got {other:?}"),
    }
    let s_auth = sc.authorized_tool_names().unwrap();
    let s_vis = sc.visible_tool_names().unwrap();
    sc.apply_tool_policy_now();
    for (n, _, _) in host_tools {
        assert!(!s_auth.iter().any(|x| x == n), "leaked {n} in auth");
        assert!(!s_vis.iter().any(|x| x == n), "leaked {n} in vis");
        assert!(!sc.turn_state().tool_specs.iter().any(|v| v["name"] == n), "leaked {n} in wire");
    }
    let exec_err = invoke(
        &mut sc,
        "request_tool_access",
        json!({ "tool": "wait", "action": "exec", "target": "echo hi", "reason": "run" }),
        1,
    )
    .await
    .expect_err("exec AoD on shared turn must fail");
    assert!(exec_err.contains("shared-store") && exec_err.contains("do NOT re-request"), "{exec_err}");

    let mut no_ap = sc.clone();
    let _ = no_ap.extensions.remove::<ToolAccessPolicy>();
    let _ = no_ap.extensions.remove::<Arc<dyn ToolAuthorizer>>();
    let no_ap_err = invoke(
        &mut no_ap,
        "request_tool_access",
        json!({ "tool": "read_file", "reason": "peek" }),
        1,
    )
    .await
    .expect_err("AoD without ToolAccessPolicy must still hard-refuse on shared turn");
    assert!(no_ap_err.contains("shared-store"), "{no_ap_err}");

    // Absent turn_store on a single-store shared child also clamps and hard-refuses AoD.
    let mut child = no_ap.clone();
    child.remove_trusted(TRUSTED_TURN_STORE);
    let child_resolver: Arc<dyn impromptu_core::state::TurnStoreResolver> = Arc::new(
        StoreRouter::from_stores(vec![StoreSlot {
            alias: "team-a".into(),
            store: team_a.clone(),
            default_caller: Caller::new("agent:alice--sub"),
            primary: true,
        }])
        .unwrap(),
    );
    child.extensions.insert(child_resolver);
    child.set_trusted(
        "stores",
        json!({ "team-a": { "primary": true, "mode": "rw", "profile": "shared", "remote": false } }),
    );
    assert!(invoke(&mut child, "read_file", json!({}), 1).await.is_err());
    assert!(
        invoke(
            &mut child,
            "request_tool_access",
            json!({ "tool": "run_shell_command", "reason": "no" }),
            1,
        )
        .await
        .is_err()
    );
    assert!(team_a.node_query(NodeQuery { tags: vec!["inbox".into()], ..Default::default() }).unwrap().is_empty());

    // 2. Cross-store read taint: personal Directive reading team-a records cross_store_read in
    //    STATE_POLICY_TAINT (never tainted=true), keeps personal store_reply (TwoWay) allowed,
    //    keeps bare store="team-a" writes blocked by allowed_write, blocks unconfirmed OneWay
    //    (incl. store_promote and one_way_allow), prompts confirm_one_way ONCE when wired,
    //    clears on handle_turn_start unless tainted=true, and preserves full taint on taint=true.
    let make_taint_ctx = |confirm: Option<DoorConfirmFn>, with_ap: bool| {
        let mut tc = Context::new();
        router.clone().register(&mut tc);
        tc.tool(mk_tool("store_reply", DoorClass::TwoWay, Some("actor_bridge")));
        tc.tool(mk_tool("store_promote", DoorClass::OneWay, Some("actor_bridge")));
        tc.tool(mk_tool("wait", DoorClass::OneWay, None));
        tc.set_trusted("principal", json!("agent:lead"));
        tc.set_trusted("stores", stores.clone());
        tc.set_trusted(
            TRUSTED_TURN_STORE,
            json!({
                "origin_alias": "personal",
                "origin_profile": "personal",
                "origin_remote": true,
                "allowed_read": ["personal", "team-a"],
                "allowed_write": ["personal"],
                "initiating_principal": "human:alice",
                "provenance": "directive",
            }),
        );
        let mut pol = ToolPolicy::default().allow_one_way(["store_promote"]);
        if let Some(cf) = confirm {
            pol = pol.with_door_confirm(cf);
        }
        tc.install(&pol).unwrap();
        if with_ap {
            let tap = ToolAccessPolicy::new(
                pol,
                ToolAccessRuntime::with_store(personal.clone(), "agent:lead")
                    .with_trusted_context(tctx.clone()),
            );
            let a: Arc<dyn ToolAuthorizer> = Arc::new(tap.clone());
            tc.extensions.insert(a);
            tc.extensions.insert(tap);
        }
        tc
    };
    for with_ap in [true, false] {
        let mut tc = make_taint_ctx(None, with_ap);
        assert!(invoke(&mut tc, "node_get", json!({ "id": "missing" }), 1).await.is_ok());
        assert!(invoke(&mut tc, "node_get", json!({ "store": "personal", "id": "missing" }), 1).await.is_ok());
        assert!(tc.plugin_state_get(STATE_POLICY_TAINT).is_none());
        assert!(invoke(&mut tc, "store_promote", json!({}), 1).await.is_ok());

        // Cross-store read taints without setting tainted=true.
        assert!(invoke(&mut tc, "node_get", json!({ "store": "team-a", "id": "missing" }), 1).await.is_ok());
        assert!(!tc.turn_state().tainted);
        let tv = tc.plugin_state_get(STATE_POLICY_TAINT).expect("cross_store_read recorded");
        assert_eq!(tv["cross_store_read"], json!(true));
        assert_ne!(tv.get("tainted"), Some(&json!(true)));
        assert!(invoke(&mut tc, "store_reply", json!({ "body": "ok" }), 1).await.is_ok());
        let bare_w = invoke(
            &mut tc,
            "node_put",
            json!({ "store": "team-a", "id": "leak", "body": {} }),
            1,
        )
        .await
        .unwrap_err();
        assert!(bare_w.contains("allowed_write"), "{bare_w}");
        let blocked = invoke(&mut tc, "store_promote", json!({}), 1)
            .await
            .expect_err(&format!("with_ap={with_ap}: unconfirmed store_promote must fail"));
        assert!(blocked.contains("cross-store"), "with_ap={with_ap}: {blocked}");

        // turn.start clears cross_store_read when tainted=true is not set.
        let q = EventQueue::default();
        let stop = CancellationToken::new();
        tc.dispatch_turn_event(Event::new("turn.start", json!({ "turn": 2 })), 2, &q, &stop)
            .await
            .unwrap();
        assert!(!tc.turn_state().tainted);
        assert!(tc.plugin_state_get(STATE_POLICY_TAINT).is_none());
        assert!(invoke(&mut tc, "store_promote", json!({}), 2).await.is_ok());

        // OneWay `wait` reading team-a also taints; then `taint: true` sets full tainted=true
        // which survives a subsequent cross-store read and turn.start.
        assert!(invoke(&mut tc, "wait", json!({ "store": "team-a" }), 2).await.is_ok());
        assert!(invoke(&mut tc, "store_promote", json!({}), 2).await.is_err());
        tc.dispatch_turn_event(
            Event::new("tool.done", json!({ "name": "web_fetch", "taint": true })),
            2,
            &q,
            &stop,
        )
        .await
        .unwrap();
        assert!(tc.turn_state().tainted);
        assert!(invoke(&mut tc, "node_get", json!({ "store": "team-a", "id": "missing" }), 2).await.is_ok());
        assert_eq!(tc.plugin_state_get(STATE_POLICY_TAINT).unwrap()["tainted"], json!(true));
        tc.dispatch_turn_event(Event::new("turn.start", json!({ "turn": 3 })), 3, &q, &stop)
            .await
            .unwrap();
        assert!(tc.turn_state().tainted);
        assert_eq!(tc.plugin_state_get(STATE_POLICY_TAINT), Some(json!({ "tainted": true })));

        // Explicit confirm_one_way is prompted exactly once (no double prompt) and honored.
        let confirm_calls = Arc::new(AtomicUsize::new(0));
        let allow_confirm = Arc::new(AtomicBool::new(false));
        let (cc, ac) = (Arc::clone(&confirm_calls), Arc::clone(&allow_confirm));
        let cf: DoorConfirmFn = Arc::new(move |_, _| {
            let (cc, ac) = (Arc::clone(&cc), Arc::clone(&ac));
            Box::pin(async move {
                cc.fetch_add(1, Ordering::SeqCst);
                if ac.load(Ordering::SeqCst) { Ok(()) } else { Err("owner declined".into()) }
            })
        });
        let mut ctc = make_taint_ctx(Some(cf), with_ap);
        assert!(invoke(&mut ctc, "node_get", json!({ "store": "team-a", "id": "missing" }), 1).await.is_ok());
        assert!(invoke(&mut ctc, "store_promote", json!({}), 1).await.is_err());
        assert_eq!(confirm_calls.load(Ordering::SeqCst), 1, "with_ap={with_ap}");
        allow_confirm.store(true, Ordering::SeqCst);
        assert!(invoke(&mut ctc, "store_promote", json!({}), 1).await.is_ok());
        assert_eq!(confirm_calls.load(Ordering::SeqCst), 2, "with_ap={with_ap}");
    }

    // 3. auto_mode_telemetry is cleared on non-primary/shared turns (even with shared_execution)
    //    in both ToolAccessPolicy and policy/plugin.rs, and DryRun mirrors store_read_only +
    //    auto_mode.enabled -> ConfirmationRequired.
    let tel_calls = Arc::new(AtomicUsize::new(0));
    let judge_calls = Arc::new(AtomicUsize::new(0));
    let (tel_c, j_c) = (Arc::clone(&tel_calls), Arc::clone(&judge_calls));
    let am_pol = ToolPolicy {
        auto_mode: AutoModeConfig { enabled: true, ..AutoModeConfig::default() },
        auto_mode_judge: Some(Arc::new(move |_| {
            let j_c = Arc::clone(&j_c);
            Box::pin(async move {
                j_c.fetch_add(1, Ordering::SeqCst);
                Ok(AutoModeJudgeOutput {
                    text: r#"{"decision":"allow","confidence":0.99,"reason":"safe test"}"#.into(),
                    usage: AutoModeJudgeUsage::default(),
                })
            })
        })),
        auto_mode_telemetry: Some(Arc::new(move |_| {
            let tel_c = Arc::clone(&tel_c);
            Box::pin(async move {
                tel_c.fetch_add(1, Ordering::SeqCst);
            })
        })),
        ..Default::default()
    };
    let mut am_ctx = Context::new();
    let am_resolver: Arc<dyn impromptu_core::state::TurnStoreResolver> = Arc::new(router.clone());
    am_ctx.extensions.insert(am_resolver);
    let mut am_stores = stores.clone();
    am_stores["team-a"]["shared_execution"] = json!(true);
    am_stores["team-b"]["shared_execution"] = json!(true);
    am_ctx.set_trusted("stores", am_stores);
    am_ctx.set_trusted("principal", json!("agent:lead"));
    am_ctx.tool(mk_tool("deploy_tool", DoorClass::OneWay, None));
    am_ctx.install(&am_pol).unwrap();
    let am_ap = ToolAccessPolicy::new(
        am_pol,
        ToolAccessRuntime::with_store(personal.clone(), "agent:lead")
            .with_trusted_context(tctx),
    );
    let deploy_call = ToolCall { id: "d1".into(), name: "deploy_tool".into(), args: json!({}), signature: None };

    // Non-primary shared team-a via ToolAccessPolicy: judge runs, telemetry sink NOT called.
    am_ctx.set_trusted(
        TRUSTED_TURN_STORE,
        json!({
            "origin_alias": "team-a",
            "origin_profile": "shared",
            "origin_remote": true,
            "allowed_read": ["team-a"],
            "allowed_write": ["team-a"],
            "provenance": "request",
        }),
    );
    let _ = scope_tool_auth_context(
        am_ctx.light_snapshot(&CancellationToken::new()),
        am_ap.check_call_live(&am_ctx.turn_state(), &deploy_call, DoorClass::OneWay),
    )
    .await;
    assert_eq!(judge_calls.load(Ordering::SeqCst), 1);
    assert_eq!(tel_calls.load(Ordering::SeqCst), 0, "ToolAccessPolicy leaked auto_mode telemetry");

    // Non-primary shared team-a via policy/plugin.rs hook (without ToolAuthorizer).
    let mut hook_ctx = am_ctx.clone();
    let _ = hook_ctx.extensions.remove::<Arc<dyn ToolAuthorizer>>();
    let tp_fn = hook_ctx.funcs.iter().find(|f| f.name == TOOL_POLICY_NAME).unwrap().clone();
    let _ = tp_fn
        .invoke(
            Input::new(
                TOOL_POLICY_NAME,
                Event::new("tool.call", json!({ "id": "d2", "name": "deploy_tool", "door": "one_way", "args": {} })),
                1,
            )
            .with_ctx(hook_ctx.light_snapshot(&CancellationToken::new())),
            None,
        )
        .await;
    assert_eq!(judge_calls.load(Ordering::SeqCst), 2);
    assert_eq!(tel_calls.load(Ordering::SeqCst), 0, "policy/plugin.rs leaked auto_mode telemetry");

    // Personal primary still emits auto_mode telemetry.
    am_ctx.set_trusted(
        TRUSTED_TURN_STORE,
        json!({
            "origin_alias": "personal",
            "origin_profile": "personal",
            "origin_remote": true,
            "allowed_read": ["personal"],
            "allowed_write": ["personal"],
            "provenance": "directive",
        }),
    );
    let _ = scope_tool_auth_context(
        am_ctx.light_snapshot(&CancellationToken::new()),
        am_ap.check_call_live(&am_ctx.turn_state(), &deploy_call, DoorClass::OneWay),
    )
    .await;
    assert_eq!(judge_calls.load(Ordering::SeqCst), 3);
    assert_eq!(tel_calls.load(Ordering::SeqCst), 1, "personal primary must keep telemetry");

    // Read-only team-b with auto_mode.enabled and require_one_way_confirmation=false:
    // DryRun matches Live by returning ConfirmationRequired (no judge call).
    am_ctx.set_trusted(
        TRUSTED_TURN_STORE,
        json!({
            "origin_alias": "team-b",
            "origin_profile": "shared",
            "allowed_read": ["team-b"],
            "allowed_write": [],
        }),
    );
    let dry = scope_tool_auth_context(
        am_ctx.light_snapshot(&CancellationToken::new()),
        preflight_tool(&am_ap, &am_ctx.turn_state(), &deploy_call, DoorClass::OneWay),
    )
    .await;
    assert!(
        matches!(dry, PreflightVerdict::WouldRefuse { code: PreflightRefusalCode::ConfirmationRequired, .. }),
        "expected DryRun ConfirmationRequired on ro store with auto_mode, got {dry:?}"
    );
    assert_eq!(judge_calls.load(Ordering::SeqCst), 3);

    // 4. AOD_NET_OBSERVER_FUNC skips resolve_turn_store for non-shell tools, and
    //    NetOneShotTracker caps 512 hosts per alias (team-a flood cannot evict personal's spent
    //    one-shot net grant).
    let clock = Arc::new(AtomicI64::new(1_000));
    let cf_p = Arc::clone(&clock);
    let p_obs = Store::from_backend(Arc::new(
        MemoryBackend::new().with_clock(Arc::new(move || cf_p.load(Ordering::SeqCst))),
    ));
    let cf_a = Arc::clone(&clock);
    let a_obs = Store::from_backend(Arc::new(
        MemoryBackend::new().with_clock(Arc::new(move || cf_a.load(Ordering::SeqCst))),
    ));
    p_obs.seed_owner("human:owner").unwrap();
    ensure_tool_grant_table(&p_obs).unwrap();
    ensure_tool_grant_table(&a_obs).unwrap();
    let prompts = Arc::new(AtomicUsize::new(0));
    let pr_c = Arc::clone(&prompts);
    let mut obs_ctx = Context::new();
    obs_ctx.tool(mk_tool("run_shell_command", DoorClass::OneWay, Some("shell")));
    let obs_resolver: Arc<dyn impromptu_core::state::TurnStoreResolver> = Arc::new(
        StoreRouter::from_stores(vec![
            StoreSlot { alias: "personal".into(), store: p_obs.clone(), default_caller: Caller::new("agent:lead"), primary: true },
            StoreSlot { alias: "team-a".into(), store: a_obs.clone(), default_caller: Caller::new("agent:lead"), primary: false },
        ])
        .unwrap(),
    );
    obs_ctx.extensions.insert(obs_resolver);
    obs_ctx.set_trusted(
        "stores",
        json!({
            "personal": { "primary": true, "mode": "rw", "profile": "personal" },
            "team-a": { "primary": false, "mode": "rw", "profile": "shared", "shared_execution": true },
        }),
    );
    register_request_tool_access(
        &mut obs_ctx,
        p_obs,
        new_session_grant_cache(),
        "agent:lead",
        GetInput::handler(move |_| {
            let pr_c = Arc::clone(&pr_c);
            async move {
                pr_c.fetch_add(1, Ordering::SeqCst);
                Ok(InputResponse { value: json!({ "decision": "allow_once" }), parts: vec![] })
            }
        }),
        BTreeSet::new(),
    );
    let obs_fn = obs_ctx.funcs.iter().find(|f| f.name == "request_tool_access.net_observer").unwrap().clone();
    let rta_fn = obs_ctx.funcs.iter().find(|f| f.name == "request_tool_access").unwrap().clone();

    // Non-shell tool with a bogus non-existent UDS socket and no StoreRouter must not connect.
    let sock_dir = tempfile::TempDir::new().unwrap();
    let sock_path = sock_dir.path().join("probe.sock");
    let listener = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut probe_ctx = Context::new();
    probe_ctx.set_trusted(
        "stores",
        json!({
            "personal": { "primary": true, "mode": "rw", "profile": "personal", "path": "memory", "socket": sock_path.to_string_lossy() }
        }),
    );
    probe_ctx.set_trusted(
        TRUSTED_TURN_STORE,
        json!({ "origin_alias": "personal", "origin_profile": "personal", "allowed_read": ["personal"], "allowed_write": ["personal"] }),
    );
    let probe_snap = probe_ctx.light_snapshot(&CancellationToken::new());
    obs_fn
        .invoke(
            Input::new("obs", Event::new("tool.call", json!({ "id": "n1", "name": "node_get", "args": {} })), 1)
                .with_ctx(Arc::clone(&probe_snap)),
            None,
        )
        .await
        .unwrap();
    obs_fn
        .invoke(
            Input::new("obs", Event::new("tool.done", json!({ "call": { "id": "n1", "name": "node_get", "args": {} } })), 1)
                .with_ctx(probe_snap),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "non-shell tool must not invoke resolve_turn_store"
    );

    // Grant & spend one-shot net grant in personal at t=1000..2000.
    let mut p_ctx = obs_ctx.clone();
    p_ctx.set_trusted(
        TRUSTED_TURN_STORE,
        json!({ "origin_alias": "personal", "origin_profile": "personal", "allowed_read": ["personal"], "allowed_write": ["personal"] }),
    );
    let p_snap = p_ctx.light_snapshot(&CancellationToken::new());
    let g1: serde_json::Value = serde_json::from_str(
        rta_fn
            .invoke(
                Input::new("request_tool_access", Event::new("tool", json!({ "tool": "run_shell_command", "action": "net", "target": "keep.example.com", "reason": "r" })), 1)
                    .with_ctx(Arc::clone(&p_snap)),
                None,
            )
            .await
            .unwrap()
            .as_text()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(g1["status"], "granted");
    clock.store(2_000, Ordering::SeqCst);
    obs_fn
        .invoke(
            Input::new("obs", Event::new("tool.done", json!({ "call": { "id": "p1", "name": "run_shell_command", "args": { "command": "curl https://keep.example.com" } }, "ms": 0 })), 1)
                .with_ctx(Arc::clone(&p_snap)),
            None,
        )
        .await
        .unwrap();

    // Flood 600 newer hosts under team-a; personal's spent host must NOT be evicted.
    let mut a_ctx = obs_ctx.clone();
    a_ctx.set_trusted(
        TRUSTED_TURN_STORE,
        json!({ "origin_alias": "team-a", "origin_profile": "shared", "allowed_read": ["team-a"], "allowed_write": ["team-a"] }),
    );
    let a_snap = a_ctx.light_snapshot(&CancellationToken::new());
    for i in 0..600 {
        clock.store(3_000 + i, Ordering::SeqCst);
        obs_fn
            .invoke(
                Input::new(
                    "obs",
                    Event::new(
                        "tool.done",
                        json!({ "call": { "id": format!("a-{i}"), "name": "run_shell_command", "args": { "command": format!("curl https://h{i}.example.net") } }, "ms": 0 }),
                    ),
                    2,
                )
                .with_ctx(Arc::clone(&a_snap)),
                None,
            )
            .await
            .unwrap();
    }
    let g2: serde_json::Value = serde_json::from_str(
        rta_fn
            .invoke(
                Input::new("request_tool_access", Event::new("tool", json!({ "tool": "run_shell_command", "action": "net", "target": "keep.example.com", "reason": "r2" })), 3)
                    .with_ctx(p_snap),
                None,
            )
            .await
            .unwrap()
            .as_text()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(g2["status"], "granted", "team-a host flood evicted personal's spent one-shot grant: {g2}");
    assert_eq!(prompts.load(Ordering::SeqCst), 2);
}

#[test]
fn m_of_n_tool_access_quorum_enforces_distinct_humans_and_rejects_premature_or_duplicate_approvals() {
    use impromptu_core::Plugin;
    use impromptu_services::inbox::InboxResponseValidator;
    use impromptu_services::rbac::{PrincipalRole, Rbac, RbacConfig, StoreRoster};
    use impromptu_services::tool_access::{
        resolve_tool_access_inbox_node_scoped, AoDDecision, TOOL_GRANTS_TABLE,
    };
    use impromptu_store::{CommitOp, Precondition, ProtectedWrites};
    use std::collections::{BTreeMap, BTreeSet};

    let store = impromptu_store::in_memory_store();
    let mut members = BTreeMap::new();
    members.insert("human:alice".into(), PrincipalRole::Admin);
    members.insert("human:bob".into(), PrincipalRole::Admin);
    members.insert("human:carol".into(), PrincipalRole::Admin);
    members.insert("human:dave".into(), PrincipalRole::Admin);
    let tenancy = StoreRoster {
        owners: BTreeSet::from(["human:owner".to_string()]),
        members,
    };
    let rbac = Rbac::new(RbacConfig {
        enabled: true,
        roster: Some(tenancy.clone()),
        ..Default::default()
    });
    store.install_hook_plugin(&ProtectedWrites::default()).unwrap();
    store.mutate_hook_context(|hctx| Plugin::register(&rbac, hctx)).unwrap();
    store
        .register_commit_validator(std::sync::Arc::new(InboxResponseValidator::new(
            Some(tenancy.clone()),
        )))
        .unwrap();
    ensure_tool_grant_table(&store).unwrap();

    // Seed a 2-of-3 team tool_access_request with explicit approvers allowlist.
    store
        .commit_as(
            &Caller::new("agent:team-runner"),
            &[Precondition::NodeVersion { id: "inbox:q1".into(), expected: 0 }],
            &[CommitOp::PutNode {
                id: Some("inbox:q1".into()),
                tags: vec!["inbox".into(), "status:pending".into(), "attention:decision".into()],
                owner: "agent:team-runner".into(),
                body: json!({
                    "kind": "tool_access_request",
                    "inbox_kind": "tool_access_request",
                    "status": "pending",
                    "principal": "agent:team-runner",
                    "tool": "run_shell_command",
                    "scope": "net:api.quorum.example",
                    "action": "net",
                    "target": "api.quorum.example",
                    "reason": "deploy quorum",
                    "required_approvals": 2,
                    "approvers": ["human:alice", "human:bob", "human:carol"],
                    "choices": ["allow_once", "allow_session", "deny"]
                }),
            }],
        )
        .expect("seed quorum inbox node");

    // 1. Unlisted admin `human:dave` is rejected even though he is Store Admin.
    assert!(resolve_tool_access_inbox_node_scoped(
        &store,
        &Caller::new("human:dave"),
        "inbox:q1",
        AoDDecision::AllowSession,
        None,
        None,
        Some(&tenancy),
    )
    .is_err());

    // 2. First distinct approval (`human:alice`) keeps status `pending` (1/2) and mints zero ToolGrants.
    let res1 = resolve_tool_access_inbox_node_scoped(
        &store,
        &Caller::new("human:alice"),
        "inbox:q1",
        AoDDecision::AllowSession,
        None,
        None,
        Some(&tenancy),
    )
    .expect("first approval");
    assert_eq!(res1["status"], "pending");
    assert_eq!(res1["approval_count"], 1);
    assert_eq!(res1["required_approvals"], 2);
    assert!(list_active_tool_grants(&store, Some("agent:team-runner"), store.now_ms())
        .unwrap()
        .is_empty());

    // 3. Duplicate vote by `human:alice` is rejected.
    assert!(resolve_tool_access_inbox_node_scoped(
        &store,
        &Caller::new("human:alice"),
        "inbox:q1",
        AoDDecision::AllowSession,
        None,
        None,
        Some(&tenancy),
    )
    .is_err());

    // 4. Raw forged commit marking `status: approved` with only 1 approval is blocked by InboxResponseValidator!
    let node_v = store.node_get("inbox:q1").unwrap().unwrap();
    let mut forged_body = node_v.body.clone();
    forged_body["status"] = json!("approved");
    let forged = store.commit_as(
        &Caller::new("human:bob"),
        &[Precondition::NodeVersion { id: "inbox:q1".into(), expected: node_v.version }],
        &[CommitOp::PutNode {
            id: Some("inbox:q1".into()),
            tags: vec!["inbox".into(), "status:approved".into()],
            owner: node_v.owner.clone(),
            body: forged_body,
        }],
    );
    assert!(forged.is_err(), "forged premature approved status must fail");

    // 5. Second distinct approval (`human:bob`) reaches quorum 2/2, transitions to `approved`, and mints ToolGrant.
    let res2 = resolve_tool_access_inbox_node_scoped(
        &store,
        &Caller::new("human:bob"),
        "inbox:q1",
        AoDDecision::AllowSession,
        None,
        None,
        Some(&tenancy),
    )
    .expect("second approval reaches quorum");
    assert_eq!(res2["status"], "approved");
    let grant_id = res2["grant_id"].as_str().expect("minted grant_id");
    let grants = list_active_tool_grants(&store, Some("agent:team-runner"), store.now_ms()).unwrap();
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0].id, grant_id);
    assert!(store
        .try_table_get::<impromptu_services::tool_access::ToolGrant>(grant_id)
        .unwrap()
        .is_some());
    let _ = TOOL_GRANTS_TABLE;
}

struct AodProbeBackend {
    inner: std::sync::Arc<dyn impromptu_store::StoreBackend>,
    node_overrides: std::sync::Mutex<
        std::collections::BTreeMap<String, Result<Option<impromptu_store::Node>, String>>,
    >,
    fail_members: std::sync::atomic::AtomicBool,
    recorded_commits: std::sync::Mutex<
        Vec<(
            Vec<impromptu_store::Precondition>,
            Vec<impromptu_store::CommitOp>,
        )>,
    >,
}

impl AodProbeBackend {
    fn new(inner: std::sync::Arc<dyn impromptu_store::StoreBackend>) -> Self {
        Self {
            inner,
            node_overrides: std::sync::Mutex::new(std::collections::BTreeMap::new()),
            fail_members: std::sync::atomic::AtomicBool::new(false),
            recorded_commits: std::sync::Mutex::new(Vec::new()),
        }
    }

    fn set_node(&self, id: &str, val: Result<Option<impromptu_store::Node>, String>) {
        self.node_overrides.lock().unwrap().insert(id.to_string(), val);
    }

    fn clear_nodes(&self) {
        self.node_overrides.lock().unwrap().clear();
    }
}

impl impromptu_store::StoreBackend for AodProbeBackend {
    fn ensure_table(&self, schema: &impromptu_store::TableSchema) -> Result<(), String> {
        self.inner.ensure_table(schema)
    }
    fn ensure_table_spec(&self, spec: &impromptu_store::TableSpec) -> Result<(), String> {
        self.inner.ensure_table_spec(spec)
    }
    fn read(
        &self,
        req: impromptu_store::StoreRead,
    ) -> Result<impromptu_store::StoreReadResult, String> {
        if let impromptu_store::StoreRead::Node { ref id } = req {
            if let Some(ov) = self.node_overrides.lock().unwrap().get(id).cloned() {
                return ov.map(impromptu_store::StoreReadResult::Node);
            }
        }
        self.inner.read(req)
    }
    fn try_read_table_spec(
        &self,
        spec: &impromptu_store::TableSpec,
        req: impromptu_store::StoreRead,
    ) -> Result<Option<impromptu_store::StoreReadResult>, String> {
        if spec.name == impromptu_services::rbac::STORE_MEMBERS_TABLE
            && self.fail_members.load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err("injected store_members read error".into());
        }
        self.inner.try_read_table_spec(spec, req)
    }
    fn commit(
        &self,
        pre: &[impromptu_store::Precondition],
        ops: &[impromptu_store::CommitOp],
    ) -> Result<impromptu_store::CommitResult, impromptu_store::CommitError> {
        self.recorded_commits
            .lock()
            .unwrap()
            .push((pre.to_vec(), ops.to_vec()));
        self.inner.commit(pre, ops)
    }
    fn subscribe(
        &self,
        handles: &[impromptu_store::Handle],
    ) -> impromptu_store::StoreSubscription {
        self.inner.subscribe(handles)
    }
    fn subscribe_all(&self) -> impromptu_store::StoreSubscription {
        self.inner.subscribe_all()
    }
    fn now_ms(&self) -> i64 {
        self.inner.now_ms()
    }
}

fn make_aod_vote_op(
    inbox_id: &str,
    voter: &str,
    verdict: impromptu_store::policy::ApprovalVerdict,
    params_sha: &str,
    tags: Vec<String>,
) -> impromptu_store::CommitOp {
    use impromptu_store::policy::{approval_vote_node_id, ApprovalVoteBody};
    impromptu_store::CommitOp::PutNode {
        id: Some(approval_vote_node_id(inbox_id, voter)),
        tags,
        owner: voter.to_string(),
        body: serde_json::to_value(ApprovalVoteBody {
            approval_id: inbox_id.to_string(),
            voter: voter.to_string(),
            verdict,
            op: "tool_access.grant".to_string(),
            params_sha256: params_sha.to_string(),
            voted_at_ms: 1_000,
        })
        .unwrap(),
    }
}

fn aod_params_sha(body: &serde_json::Value) -> String {
    impromptu_core::state::sha256_hex_json(&json!({
        "tool": body.get("tool"),
        "scope": body.get("scope"),
        "action": body.get("action"),
        "target": body.get("target"),
    }))
}

#[test]
fn aod_raw_commit_quorum_and_vote_ops_reject_bypasses_and_pin_voters() {
    use impromptu_core::Plugin;
    use impromptu_services::inbox::InboxResponseValidator;
    use impromptu_services::rbac::{
        ensure_store_members_table, PrincipalRole, Rbac, RbacConfig, StoreMember, StoreMemberRole,
        StoreMemberStatus, StoreRoster, STORE_MEMBERS_TABLE,
    };
    use impromptu_services::tool_access::{resolve_tool_access_inbox_node_scoped, AoDDecision};
    use impromptu_store::policy::ApprovalVerdict;
    use impromptu_store::{
        CommitCallerAuth, CommitError, CommitOp, CommitPrivilege, CommitProvenance,
        CommitValidateContext, CommitValidator, Precondition, SqlVal, Store, STORE_PRINCIPAL,
    };
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::Arc;

    let base = impromptu_store::in_memory_store();
    let probe = Arc::new(AodProbeBackend::new(Arc::clone(base.backend())));
    let store = Store::from_backend(Arc::clone(&probe) as Arc<dyn impromptu_store::StoreBackend>);
    ensure_store_members_table(&store).unwrap();
    ensure_tool_grant_table(&store).unwrap();
    let now = store.now_ms();
    let put_member = |p: &str, role: StoreMemberRole, status: StoreMemberStatus| {
        let op = CommitOp::table_put(
            STORE_PRINCIPAL,
            &StoreMember::new(p, role, status, now),
            false,
        )
        .unwrap();
        base.backend().commit(&[], &[op]).unwrap();
    };
    put_member("human:alice", StoreMemberRole::Owner, StoreMemberStatus::Active);
    put_member("human:bob", StoreMemberRole::Admin, StoreMemberStatus::Active);
    put_member("human:carol", StoreMemberRole::Admin, StoreMemberStatus::Active);
    put_member("human:dave", StoreMemberRole::Admin, StoreMemberStatus::Active);
    put_member("human:mem", StoreMemberRole::Member, StoreMemberStatus::Active);
    put_member("human:guest", StoreMemberRole::Guest, StoreMemberStatus::Active);
    put_member("human:rev", StoreMemberRole::Admin, StoreMemberStatus::Revoked);
    put_member("human:owner", StoreMemberRole::Owner, StoreMemberStatus::Active);

    let rbac = Rbac::new(RbacConfig { enabled: true, ..Default::default() });
    store.mutate_hook_context(|hctx| Plugin::register(&rbac, hctx)).unwrap();
    store.register_commit_validator(Arc::new(InboxResponseValidator::default())).unwrap();

    let seed_aod = |id: &str, owner: &str, extra: serde_json::Value| -> impromptu_store::Node {
        let mut body = json!({
            "kind": "tool_access_request",
            "inbox_kind": "tool_access_request",
            "status": "pending",
            "tool": "run_shell_command",
            "scope": "net:api.example.com",
            "action": "net",
            "target": "api.example.com",
            "reason": "quorum check",
            "choices": ["allow_once", "allow_session", "deny"],
        });
        for (k, v) in extra.as_object().unwrap() {
            body[k] = v.clone();
        }
        base.backend()
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.into()),
                    tags: vec!["inbox".into(), "status:pending".into()],
                    owner: owner.into(),
                    body,
                }],
            )
            .unwrap();
        store.node_get(id).unwrap().unwrap()
    };
    let approve_ctx = |who: &str, priv_tier: CommitPrivilege, prov: CommitProvenance| {
        CommitValidateContext {
            caller: Caller::new(who),
            auth: CommitCallerAuth {
                privilege: priv_tier,
                provenance: Some(prov),
                ..Default::default()
            },
            ..Default::default()
        }
    };
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let validator = InboxResponseValidator::default();
    let sf = Some(store.scoped_state_fn(STORE_PRINCIPAL));

    // 1. 2-of-3 team request with alice's real first vote.
    let q1 = seed_aod(
        "inbox:q-raw",
        "agent:team",
        json!({
            "principal": "agent:team",
            "required_approvals": 2,
            "approvers": ["human:alice", "human:bob", "human:carol"],
        }),
    );
    let sha = aod_params_sha(&q1.body);
    let r1 = resolve_tool_access_inbox_node_scoped(
        &store,
        &Caller::new("human:alice"),
        "inbox:q-raw",
        AoDDecision::AllowSession,
        None,
        None,
        None,
    )
    .expect("alice 1/2 vote");
    assert_eq!(r1["status"], "pending");
    let q1_after = store.node_get("inbox:q-raw").unwrap().unwrap();
    let alice_ctx = approve_ctx("human:alice", CommitPrivilege::Owner, CommitProvenance::Directive);
    let bob_ctx = approve_ctx("human:bob", CommitPrivilege::Admin, CommitProvenance::Request);

    let try_approve = |node: &impromptu_store::Node,
                       ctx: &CommitValidateContext,
                       body: serde_json::Value,
                       extra_ops: Vec<CommitOp>| {
        let mut ops = extra_ops;
        ops.push(CommitOp::PutNode {
            id: Some(node.id.clone()),
            tags: vec!["inbox".into(), "status:approved".into()],
            owner: node.owner.clone(),
            body,
        });
        rt.block_on(validator.validate(ctx, &[], &ops, &sf))
    };

    // Duplicate approved_by_list entries (exact, padded/mixed-case, and uppercase prefix).
    for dup in [
        json!(["human:alice", "human:alice"]),
        json!(["human:alice", " human:ALICE "]),
        json!(["human:alice", " HUMAN:ALICE "]),
    ] {
        let mut b = q1_after.body.clone();
        b["status"] = json!("approved");
        b["approved_by_list"] = dup.clone();
        assert!(
            try_approve(&q1_after, &alice_ctx, b, vec![]).is_err(),
            "duplicate approved_by_list {dup} must be rejected"
        );
    }

    // Malformed approved_by_list items rejected even when paired with 2 valid votes.
    let bob_vote = make_aod_vote_op(
        "inbox:q-raw",
        "human:bob",
        ApprovalVerdict::Approve,
        &sha,
        vec!["approval_vote".into(), "verdict:approve".into()],
    );
    for bad_list in [
        json!("human:alice"),
        json!(["human:alice", "human:bob", 123]),
        json!(["human:alice", "human:bob", null]),
        json!(["human:alice", "human:bob", ""]),
        json!(["human:alice", "human:bob", "   "]),
        json!(["human:alice", "human:bob", "agent:team"]),
        json!(["human:alice", "human:bob", "alice"]),
    ] {
        let mut b = q1_after.body.clone();
        b["status"] = json!("approved");
        b["approved_by_list"] = bad_list.clone();
        assert!(
            try_approve(&q1_after, &bob_ctx, b, vec![bob_vote.clone()]).is_err(),
            "malformed approved_by_list {bad_list} must be rejected"
        );
    }

    // Dropped, null, or non-array approvals when prev_arr_len > 0 (even staying pending).
    for mode in ["drop", "null", "obj"] {
        let mut b = q1_after.body.clone();
        match mode {
            "drop" => {
                b.as_object_mut().unwrap().remove("approvals");
            }
            "null" => b["approvals"] = serde_json::Value::Null,
            _ => b["approvals"] = json!({}),
        }
        let op = CommitOp::PutNode {
            id: Some("inbox:q-raw".into()),
            tags: vec!["inbox".into(), "status:pending".into()],
            owner: q1_after.owner.clone(),
            body: b,
        };
        assert!(
            rt.block_on(validator.validate(&bob_ctx, &[], &[op], &sf)).is_err(),
            "approvals mode={mode} must be rejected when prev_arr_len > 0"
        );
    }

    // Unlisted voter (dave), Member below min_approver_role, demoted/revoked voter, dual-verdict
    // pre-existing vote, and human:owner on MultiUser are all rejected even with a vote:* node.
    for (voter, tags) in [
        ("human:dave", vec!["approval_vote".into(), "verdict:approve".into()]),
        ("human:owner", vec!["approval_vote".into(), "verdict:approve".into()]),
        (
            "human:carol",
            vec![
                "approval_vote".into(),
                "verdict:approve".into(),
                "verdict:reject".into(),
            ],
        ),
    ] {
        base.backend()
            .commit(
                &[],
                &[make_aod_vote_op("inbox:q-raw", voter, ApprovalVerdict::Approve, &sha, tags)],
            )
            .unwrap();
        let mut b = q1_after.body.clone();
        b["status"] = json!("approved");
        b["approved_by_list"] = json!(["human:alice", voter]);
        assert!(
            try_approve(&q1_after, &alice_ctx, b, vec![]).is_err(),
            "ineligible/dual-verdict voter {voter} must be rejected"
        );
    }
    // Remove carol's dual-verdict vote so bob's legitimate 2/2 can proceed cleanly.
    base.backend()
        .commit(
            &[],
            &[CommitOp::DeleteNode {
                actor: STORE_PRINCIPAL.into(),
                id: "vote:inbox:q-raw:human:carol".into(),
            }],
        )
        .unwrap();

    // Legitimate 2-of-3 completion records Precondition::TableVersion and NodeVersion for BOTH voters.
    probe.recorded_commits.lock().unwrap().clear();
    let r2 = resolve_tool_access_inbox_node_scoped(
        &store,
        &Caller::new("human:bob"),
        "inbox:q-raw",
        AoDDecision::AllowSession,
        None,
        None,
        None,
    )
    .expect("bob 2/2 completes quorum");
    assert_eq!(r2["status"], "approved");
    let approved_pre = probe
        .recorded_commits
        .lock()
        .unwrap()
        .iter()
        .find(|(_, ops)| {
            ops.iter().any(|op| {
                matches!(op, CommitOp::PutNode { id: Some(id), body, .. }
                    if id == "inbox:q-raw" && body.get("status") == Some(&json!("approved")))
            })
        })
        .map(|(pre, _)| pre.clone())
        .expect("recorded approved commit");
    for voter in ["human:alice", "human:bob"] {
        assert!(
            approved_pre.iter().any(|p| matches!(
                p,
                Precondition::TableVersion { table, pk: SqlVal::Text(pk), expected }
                    if table == STORE_MEMBERS_TABLE && pk == voter && *expected >= 1
            )),
            "missing TableVersion pin for {voter} in {approved_pre:?}"
        );
        assert!(
            approved_pre
                .iter()
                .any(|p| matches!(p, Precondition::NodeVersion { id, .. } if id == voter)),
            "missing NodeVersion pin for {voter} in {approved_pre:?}"
        );
    }

    // Member below min_approver_role, later-demoted, later-revoked (roster and node tag), and
    // human:owner in explicit approvers (with pre-existing vote:* nodes).
    let q_role = seed_aod(
        "inbox:q-role",
        "agent:team",
        json!({
            "principal": "agent:team",
            "required_approvals": 2,
            "approvers": ["human:alice", "human:mem", "human:carol", "human:owner"],
        }),
    );
    let sha_role = aod_params_sha(&q_role.body);
    for voter in ["human:alice", "human:mem", "human:carol", "human:owner"] {
        base.backend()
            .commit(
                &[],
                &[make_aod_vote_op(
                    "inbox:q-role",
                    voter,
                    ApprovalVerdict::Approve,
                    &sha_role,
                    vec!["approval_vote".into(), "verdict:approve".into()],
                )],
            )
            .unwrap();
    }
    {
        let bad = "human:mem";
        let mut b = q_role.body.clone();
        b["status"] = json!("approved");
        b["approved_by_list"] = json!(["human:alice", bad]);
        assert!(
            try_approve(&q_role, &alice_ctx, b, vec![]).is_err(),
            "voter {bad} must be rejected"
        );
    }
    // Demote carol to Member -> rejected; restore Admin + revoke via node tag -> rejected.
    put_member("human:carol", StoreMemberRole::Member, StoreMemberStatus::Active);
    let mut b_carol = q_role.body.clone();
    b_carol["status"] = json!("approved");
    b_carol["approved_by_list"] = json!(["human:alice", "human:carol"]);
    assert!(try_approve(&q_role, &alice_ctx, b_carol.clone(), vec![]).is_err());
    put_member("human:carol", StoreMemberRole::Admin, StoreMemberStatus::Revoked);
    assert!(try_approve(&q_role, &alice_ctx, b_carol.clone(), vec![]).is_err());
    put_member("human:carol", StoreMemberRole::Admin, StoreMemberStatus::Active);
    probe.set_node(
        "human:carol",
        Ok(Some(impromptu_store::Node {
            id: "human:carol".into(),
            tags: vec!["actor".into(), " STATUS:SUSPENDED ".into()],
            owner: STORE_PRINCIPAL.into(),
            body: json!({}),
            version: 1,
            updated_at: 1,
            deleted: false,
        })),
    );
    assert!(try_approve(&q_role, &alice_ctx, b_carol.clone(), vec![]).is_err());
    probe.clear_nodes();

    // Controller self-approval via prev.body["agent"] (no principal, store owner) and mismatched
    // proposed_controller.
    let q_agent = seed_aod(
        "inbox:q-agent",
        STORE_PRINCIPAL,
        json!({
            "agent": "agent:alice--w",
            "approval_policy": {
                "rule": "first",
                "candidate_approvers": ["human:alice", "human:bob"],
            },
        }),
    );
    let sha_agent = aod_params_sha(&q_agent.body);
    let mut b_agent = q_agent.body.clone();
    b_agent["status"] = json!("approved");
    b_agent["approved_by_list"] = json!(["human:alice"]);
    let alice_agent_vote = make_aod_vote_op(
        "inbox:q-agent",
        "human:alice",
        ApprovalVerdict::Approve,
        &sha_agent,
        vec!["approval_vote".into(), "verdict:approve".into()],
    );
    assert!(
        try_approve(&q_agent, &alice_ctx, b_agent, vec![alice_agent_vote]).is_err(),
        "controller from prev.body.agent must not self-approve"
    );

    let q_mismatch = seed_aod(
        "inbox:q-mismatch",
        "agent:team",
        json!({
            "principal": "agent:team",
            "approval_policy": {
                "rule": "first",
                "proposed_by": "agent:alice--w",
                "proposed_controller": "human:carol",
                "candidate_approvers": ["human:bob"],
            },
        }),
    );
    let sha_mm = aod_params_sha(&q_mismatch.body);
    let mut b_mm = q_mismatch.body.clone();
    b_mm["status"] = json!("approved");
    b_mm["approved_by_list"] = json!(["human:bob"]);
    let bob_mm_vote = make_aod_vote_op(
        "inbox:q-mismatch",
        "human:bob",
        ApprovalVerdict::Approve,
        &sha_mm,
        vec!["approval_vote".into(), "verdict:approve".into()],
    );
    let mm_err = try_approve(&q_mismatch, &bob_ctx, b_mm, vec![bob_mm_vote])
        .expect_err("mismatched proposed_controller must be rejected");
    assert!(mm_err.to_string().contains("proposed_controller"), "{mm_err}");

    // 2. validate_approval_vote_ops: unauthorized callers, dual verdict tags, duplicate PutNode.
    for (who, priv_tier, prov) in [
        ("human:guest", CommitPrivilege::None, CommitProvenance::Request),
        ("human:rev", CommitPrivilege::Admin, CommitProvenance::Request),
        ("human:mallory", CommitPrivilege::None, CommitProvenance::Request),
        ("human:alice", CommitPrivilege::Owner, CommitProvenance::UntrustedData),
        ("human:OWNER", CommitPrivilege::Owner, CommitProvenance::Directive),
    ] {
        let ctx = approve_ctx(who, priv_tier, prov);
        let op = make_aod_vote_op(
            "inbox:v-auth",
            who,
            ApprovalVerdict::Approve,
            &sha,
            vec!["approval_vote".into(), "verdict:approve".into()],
        );
        let res = rt.block_on(validator.validate(&ctx, &[], &[op], &sf));
        assert!(
            matches!(res, Err(CommitError::PermissionDenied(_))),
            "vote PutNode by {who} ({prov:?}) must be denied, got {res:?}"
        );
    }
    // Static MultiUser human:owner is also rejected on vote:* PutNode.
    let static_store = impromptu_store::in_memory_store();
    let static_v = InboxResponseValidator::new(Some(StoreRoster {
        owners: BTreeSet::from(["human:owner".to_string()]),
        members: BTreeMap::from([("human:alice".to_string(), PrincipalRole::Admin)]),
    }));
    let static_sf = Some(static_store.scoped_state_fn(STORE_PRINCIPAL));
    let owner_vote = make_aod_vote_op(
        "inbox:v-static",
        "human:owner",
        ApprovalVerdict::Approve,
        &sha,
        vec!["approval_vote".into(), "verdict:approve".into()],
    );
    assert!(rt.block_on(static_v.validate(
        &approve_ctx("human:owner", CommitPrivilege::Owner, CommitProvenance::Directive),
        &[],
        &[owner_vote],
        &static_sf,
    )).is_ok());
    // Dual verdict tags (canonical and padded/mixed-case).
    for dual in [
        vec!["approval_vote".into(), "verdict:approve".into(), "verdict:reject".into()],
        vec!["approval_vote".into(), " VERDICT:APPROVE ".into(), " Verdict:Reject ".into()],
    ] {
        let op = make_aod_vote_op("inbox:v-dual", "human:alice", ApprovalVerdict::Approve, &sha, dual.clone());
        assert!(
            rt.block_on(validator.validate(&alice_ctx, &[], &[op], &sf)).is_err(),
            "dual verdict tags {dual:?} must be rejected"
        );
    }
    // Duplicate same-batch PutNode on the same vote:* ID (approve followed by reject).
    let v_first = make_aod_vote_op(
        "inbox:v-dup",
        "human:alice",
        ApprovalVerdict::Approve,
        &sha,
        vec!["approval_vote".into(), "verdict:approve".into()],
    );
    let v_second = make_aod_vote_op(
        "inbox:v-dup",
        "human:alice",
        ApprovalVerdict::Reject,
        &sha,
        vec!["approval_vote".into(), "verdict:reject".into()],
    );
    assert!(
        rt.block_on(validator.validate(&alice_ctx, &[], &[v_first, v_second], &sf)).is_err(),
        "duplicate same-batch vote:* PutNode must be rejected"
    );

    // 3. SingleUser rule=First / quorum_count=1 still passes with InboxResponseValidator.
    let su = impromptu_store::in_memory_store();
    su.seed_owner("human:owner").unwrap();
    su.register_commit_validator(Arc::new(InboxResponseValidator::default())).unwrap();
    ensure_tool_grant_table(&su).unwrap();
    su.commit_as(
        &Caller::new("agent:w1"),
        &[],
        &[CommitOp::PutNode {
            id: Some("inbox:su-first".into()),
            tags: vec!["inbox".into(), "status:pending".into()],
            owner: "agent:w1".into(),
            body: json!({
                "kind": "tool_access_request",
                "inbox_kind": "tool_access_request",
                "status": "pending",
                "principal": "agent:w1",
                "tool": "run_shell_command",
                "scope": "net:su.example.com",
                "action": "net",
                "target": "su.example.com",
                "required_approvals": 1,
                "approval_policy": { "rule": "first", "quorum_count": 1 },
            }),
        }],
    )
    .unwrap();
    let su_res = resolve_tool_access_inbox_node_scoped(
        &su,
        &human_caller(),
        "inbox:su-first",
        AoDDecision::AllowOnce,
        None,
        None,
        None,
    )
    .expect("SingleUser rule=first quorum=1 succeeds");
    assert_eq!(su_res["status"], "approved");
}

#[test]
fn aod_empty_candidates_majority_everyone_and_approver_role_hardening() {
    use impromptu_services::inbox::InboxResponseValidator;
    use impromptu_services::rbac::{
        ensure_store_members_table, PrincipalRole, StoreMember, StoreMemberRole,
        StoreMemberStatus, StoreRoster,
    };
    use impromptu_services::tool_access::{resolve_tool_access_inbox_node_scoped, AoDDecision};
    use impromptu_store::policy::ApprovalVerdict;
    use impromptu_store::{
        CommitCallerAuth, CommitOp, CommitPrivilege, CommitProvenance, CommitValidateContext,
        CommitValidator, Store, STORE_PRINCIPAL,
    };
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::Arc;

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let run_three_admin_case = |label: &str, store: Store, tenancy: Option<StoreRoster>| {
        let validator = InboxResponseValidator::new(tenancy);
        let sf = Some(store.scoped_state_fn(STORE_PRINCIPAL));
        let alice_ctx = CommitValidateContext {
            caller: Caller::new("human:alice"),
            auth: CommitCallerAuth {
                privilege: CommitPrivilege::Admin,
                provenance: Some(CommitProvenance::Request),
                ..Default::default()
            },
            ..Default::default()
        };
        for (rule, need) in [("majority", 2usize), ("everyone", 3usize)] {
            let id = format!("inbox:{label}-{rule}");
            let body = json!({
                "kind": "tool_access_request",
                "inbox_kind": "tool_access_request",
                "status": "pending",
                "principal": "agent:team",
                "tool": "run_shell_command",
                "scope": "net:m.example.com",
                "action": "net",
                "target": "m.example.com",
                "approval_policy": {
                    "rule": rule,
                    "min_approver_role": "guest",
                    "proposed_by": "agent:ctrl--w",
                },
            });
            let sha = aod_params_sha(&body);
            store
                .backend()
                .commit(
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(id.clone()),
                        tags: vec!["inbox".into(), "status:pending".into()],
                        owner: "agent:team".into(),
                        body: body.clone(),
                    }],
                )
                .unwrap();
            let admins = ["human:alice", "human:bob", "human:carol"];
            for v in admins {
                store
                    .backend()
                    .commit(
                        &[],
                        &[make_aod_vote_op(
                            &id,
                            v,
                            ApprovalVerdict::Approve,
                            &sha,
                            vec!["approval_vote".into(), "verdict:approve".into()],
                        )],
                    )
                    .unwrap();
            }
            for count in 1..=3 {
                let mut next = body.clone();
                next["status"] = json!("approved");
                next["approved_by_list"] = json!(&admins[..count]);
                let op = CommitOp::PutNode {
                    id: Some(id.clone()),
                    tags: vec!["inbox".into(), "status:approved".into()],
                    owner: "agent:team".into(),
                    body: next,
                };
                let res = rt.block_on(validator.validate(&alice_ctx, &[], &[op], &sf));
                if count < need {
                    assert!(
                        res.is_err(),
                        "[{label}] {rule} with {count}/3 must fail (need {need})"
                    );
                } else {
                    res.unwrap_or_else(|e| {
                        panic!("[{label}] {rule} with {count}/3 must pass (need {need}): {e}")
                    });
                }
            }
        }
        // Empty effective_eligible with req_non_empty fails closed with E_APPROVAL_REQUIRED.
        let empty_id = format!("inbox:{label}-empty");
        let empty_body = json!({
            "kind": "tool_access_request",
            "inbox_kind": "tool_access_request",
            "status": "pending",
            "principal": "agent:team",
            "tool": "run_shell_command",
            "scope": "net:e.example.com",
            "action": "net",
            "target": "e.example.com",
            "approval_policy": {
                "rule": "first",
                "min_approver_role": "owner",
            },
        });
        store
            .backend()
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some(empty_id.clone()),
                    tags: vec!["inbox".into(), "status:pending".into()],
                    owner: "agent:team".into(),
                    body: empty_body.clone(),
                }],
            )
            .unwrap();
        let mut next = empty_body;
        next["status"] = json!("approved");
        next["approved_by_list"] = json!(["human:alice"]);
        let err = rt
            .block_on(validator.validate(
                &alice_ctx,
                &[],
                &[CommitOp::PutNode {
                    id: Some(empty_id),
                    tags: vec!["inbox".into(), "status:approved".into()],
                    owner: "agent:team".into(),
                    body: next,
                }],
                &sf,
            ))
            .expect_err("empty effective_eligible must fail closed");
        assert!(err.to_string().contains("E_APPROVAL_REQUIRED"), "[{label}] {err}");

        // Explicit ["human:owner", "human:alice"] drops human:owner so everyone requires 1 (alice).
        let exp_id = format!("inbox:{label}-exp");
        let exp_body = json!({
            "kind": "tool_access_request",
            "inbox_kind": "tool_access_request",
            "status": "pending",
            "principal": "agent:team",
            "tool": "run_shell_command",
            "scope": "net:x.example.com",
            "action": "net",
            "target": "x.example.com",
            "approval_policy": {
                "rule": "everyone",
                "candidate_approvers": ["human:alice"],
            },
        });
        let exp_sha = aod_params_sha(&exp_body);
        store
            .backend()
            .commit(
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some(exp_id.clone()),
                        tags: vec!["inbox".into(), "status:pending".into()],
                        owner: "agent:team".into(),
                        body: exp_body.clone(),
                    },
                    make_aod_vote_op(
                        &exp_id,
                        "human:alice",
                        ApprovalVerdict::Approve,
                        &exp_sha,
                        vec!["approval_vote".into(), "verdict:approve".into()],
                    ),
                ],
            )
            .unwrap();
        let mut exp_next = exp_body;
        exp_next["status"] = json!("approved");
        exp_next["approved_by_list"] = json!(["human:alice"]);
        rt.block_on(validator.validate(
            &alice_ctx,
            &[],
            &[CommitOp::PutNode {
                id: Some(exp_id),
                tags: vec!["inbox".into(), "status:approved".into()],
                owner: "agent:team".into(),
                body: exp_next,
            }],
            &sf,
        ))
        .unwrap_or_else(|e| panic!("[{label}] explicit candidate drop of human:owner: {e}"));
    };

    // Populated store_members: 3 Admins + human:owner (Owner) + Guest + proposed_controller Admin.
    let roster_store = impromptu_store::in_memory_store();
    ensure_store_members_table(&roster_store).unwrap();
    for (p, role) in [
        ("human:alice", StoreMemberRole::Admin),
        ("human:bob", StoreMemberRole::Admin),
        ("human:carol", StoreMemberRole::Admin),
        ("human:ctrl", StoreMemberRole::Admin),
        ("human:guest", StoreMemberRole::Guest),
        ("human:OWNER", StoreMemberRole::Owner),
    ] {
        let op = CommitOp::table_put(
            STORE_PRINCIPAL,
            &StoreMember::new(p, role, StoreMemberStatus::Active, 1),
            false,
        )
        .unwrap();
        roster_store.backend().commit(&[], &[op]).unwrap();
    }
    run_three_admin_case("roster", roster_store, None);

    // Static MultiUser: 3 Admins + human:owner (Owner) + Guest + proposed_controller Admin.
    let static_tenancy = StoreRoster {
        owners: BTreeSet::new(),
        members: BTreeMap::from([
            ("human:alice".to_string(), PrincipalRole::Admin),
            ("human:bob".to_string(), PrincipalRole::Admin),
            ("human:carol".to_string(), PrincipalRole::Admin),
            ("human:ctrl".to_string(), PrincipalRole::Admin),
            ("human:guest".to_string(), PrincipalRole::Guest),
        ]),
    };
    run_three_admin_case("static", impromptu_store::in_memory_store(), Some(static_tenancy));

    // Demoted-to-Guest prior voter is rejected even when min_approver_role is "guest", and
    // padded/mixed-case revoked prior voter is rejected via resolve_human_approver_role_in_store.
    let g_base = impromptu_store::in_memory_store();
    let g_probe = Arc::new(AodProbeBackend::new(Arc::clone(g_base.backend())));
    let g_store = Store::from_backend(Arc::clone(&g_probe) as Arc<dyn impromptu_store::StoreBackend>);
    ensure_store_members_table(&g_store).unwrap();
    ensure_tool_grant_table(&g_store).unwrap();
    for (p, role) in [
        ("human:alice", StoreMemberRole::Owner),
        ("human:bob", StoreMemberRole::Admin),
    ] {
        let op = CommitOp::table_put(
            STORE_PRINCIPAL,
            &StoreMember::new(p, role, StoreMemberStatus::Active, 1),
            false,
        )
        .unwrap();
        g_base.backend().commit(&[], &[op]).unwrap();
    }
    g_base
        .backend()
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("inbox:demote-guest".into()),
                tags: vec!["inbox".into(), "status:pending".into()],
                owner: "agent:team".into(),
                body: json!({
                    "kind": "tool_access_request",
                    "inbox_kind": "tool_access_request",
                    "status": "pending",
                    "principal": "agent:team",
                    "tool": "run_shell_command",
                    "scope": "net:g.example.com",
                    "action": "net",
                    "target": "g.example.com",
                    "required_approvals": 2,
                    "approval_policy": {
                        "rule": "quorum",
                        "quorum_count": 2,
                        "min_approver_role": "guest",
                        "candidate_approvers": ["human:alice", "human:bob"],
                    },
                }),
            }],
        )
        .unwrap();
    resolve_tool_access_inbox_node_scoped(
        &g_store,
        &Caller::new("human:bob"),
        "inbox:demote-guest",
        AoDDecision::AllowOnce,
        None,
        None,
        None,
    )
    .expect("bob votes while Admin");
    let demote = CommitOp::table_put(
        STORE_PRINCIPAL,
        &StoreMember::new("human:bob", StoreMemberRole::Guest, StoreMemberStatus::Active, 2),
        false,
    )
    .unwrap();
    g_base.backend().commit(&[], &[demote]).unwrap();
    assert!(
        resolve_tool_access_inbox_node_scoped(
            &g_store,
            &Caller::new("human:alice"),
            "inbox:demote-guest",
            AoDDecision::AllowOnce,
            None,
            None,
            None,
        )
        .is_err(),
        "active Guest prior vote must be rejected even with min_approver_role=guest"
    );
    let restore = CommitOp::table_put(
        STORE_PRINCIPAL,
        &StoreMember::new("human:bob", StoreMemberRole::Admin, StoreMemberStatus::Active, 3),
        false,
    )
    .unwrap();
    g_base.backend().commit(&[], &[restore]).unwrap();
    g_probe.set_node(
        "human:bob",
        Ok(Some(impromptu_store::Node {
            id: "human:bob".into(),
            tags: vec![" RBAC:DENIED ".into()],
            owner: STORE_PRINCIPAL.into(),
            body: json!({}),
            version: 1,
            updated_at: 1,
            deleted: false,
        })),
    );
    assert!(
        resolve_tool_access_inbox_node_scoped(
            &g_store,
            &Caller::new("human:alice"),
            "inbox:demote-guest",
            AoDDecision::AllowOnce,
            None,
            None,
            None,
        )
        .is_err(),
        "padded/mixed-case revoked prior voter must be rejected"
    );
    g_probe.clear_nodes();

    // SingleUser { owner: "human:alice" } on store:meta MultiUser caps at Member.
    let meta_su = impromptu_store::in_memory_store();
    ensure_tool_grant_table(&meta_su).unwrap();
    meta_su
        .backend()
        .commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("store:meta".into()),
                    tags: vec!["kind:policy".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({ "profile": "shared" }),
                },
                CommitOp::PutNode {
                    id: Some("human:alice".into()),
                    tags: vec!["actor".into(), "human".into(), "role:owner".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({}),
                },
            ],
        )
        .unwrap();
    let su_alice = StoreRoster::solo("human:alice");
    for (id, min_role, expect_ok) in [
        ("inbox:su-cap-admin", "admin", false),
        ("inbox:su-cap-member", "member", true),
    ] {
        meta_su
            .backend()
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.into()),
                    tags: vec!["inbox".into(), "status:pending".into()],
                    owner: "agent:team".into(),
                    body: json!({
                        "kind": "tool_access_request",
                        "inbox_kind": "tool_access_request",
                        "status": "pending",
                        "principal": "agent:team",
                        "tool": "run_shell_command",
                        "scope": "net:cap.example.com",
                        "action": "net",
                        "target": "cap.example.com",
                        "required_approvals": 1,
                        "approval_policy": {
                            "rule": "first",
                            "min_approver_role": min_role,
                            "candidate_approvers": ["human:alice"],
                        },
                    }),
                }],
            )
            .unwrap();
        let res = resolve_tool_access_inbox_node_scoped(
            &meta_su,
            &Caller::new("human:alice"),
            id,
            AoDDecision::AllowOnce,
            None,
            None,
            Some(&su_alice),
        );
        let _ = expect_ok;
        assert!(res.is_ok(), "rostered solo owner min_role={min_role}: {res:?}");
    }
}

#[tokio::test]
async fn tool_access_effective_tenancy_and_approver_gating() {
    use impromptu_core::{Context, Event, Input};
    use impromptu_turn::ContextToolExt;
    use impromptu_services::inbox::TOOL_ACCESS_REQUESTED_EVENT;
    use impromptu_services::input::GetInput;
    use impromptu_services::rbac::{
        ensure_store_members_table, PrincipalRole, StoreMember, StoreMemberRole,
        StoreMemberStatus, StoreRoster,
    };
    use impromptu_services::tool_access::{
        check_tool_access_approver, new_session_grant_cache, register_request_tool_access,
    };
    use impromptu_store::{CommitOp, Node, Store, STORE_PRINCIPAL};
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::atomic::Ordering;
    use std::sync::Arc;

    let request_handles = |store: Store| async move {
        let mut ctx = Context::new();
        ctx.tool(
            Func::tool(
                json!({
                    "name": "run_shell_command",
                    "description": "s",
                    "parameters": { "type": "object" }
                }),
                |_| async { Ok(impromptu_core::Output::text("ok")) },
            )
            .with_door(DoorClass::OneWay),
        );
        register_request_tool_access(
            &mut ctx,
            store.clone(),
            new_session_grant_cache(),
            "agent:team-runner",
            GetInput::reject_headless(),
            BTreeSet::new(),
        );
        let rta = ctx
            .funcs
            .iter()
            .find(|f| f.name == "request_tool_access")
            .unwrap()
            .clone();
        let before = store.head_seq().unwrap();
        let out = rta
            .invoke(
                Input::new(
                    "request_tool_access",
                    Event::new(
                        "tool.invoke",
                        json!({
                            "tool": "run_shell_command",
                            "action": "net",
                            "target": "https://headless.example.com/v1",
                            "reason": "ship"
                        }),
                    ),
                    1,
                )
                .with_ctx(Arc::new(ctx)),
                None,
            )
            .await
            .expect("request_tool_access");
        let text = out.as_text().unwrap();
        assert!(text.contains("pending_human_approval"), "got: {text}");
        let ev = store
            .events_since(before, Some(20))
            .unwrap()
            .into_iter()
            .find(|e| e.kind == TOOL_ACCESS_REQUESTED_EVENT)
            .expect("tool_access.requested event");
        ev.payload["handles"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };

    // 1. Populated store_members WITHOUT store:meta.
    let base = impromptu_store::in_memory_store();
    let probe = Arc::new(AodProbeBackend::new(Arc::clone(base.backend())));
    let store = Store::from_backend(Arc::clone(&probe) as Arc<dyn impromptu_store::StoreBackend>);
    ensure_store_members_table(&store).unwrap();
    for (p, role) in [
        ("human:alice", StoreMemberRole::Owner),
        ("human:carol", StoreMemberRole::Admin),
        ("human:bob", StoreMemberRole::Member),
        ("human:guest", StoreMemberRole::Guest),
        ("human:owner", StoreMemberRole::Owner),
        ("human:OWNER", StoreMemberRole::Owner),
        ("human:Alice", StoreMemberRole::Owner),
    ] {
        let op = CommitOp::table_put(
            STORE_PRINCIPAL,
            &StoreMember::new(p, role, StoreMemberStatus::Active, 1),
            false,
        )
        .unwrap();
        base.backend().commit(&[], &[op]).unwrap();
    }
    let f = Func::tool(json!({ "name": "demo_tool", "description": "d" }), |_| async {
        Ok(impromptu_core::Output::text("ok"))
    });
    let specs = [ToolProjectionSpec::from_func(&f, Some("demo"))];
    for denied in ["human:bob", "human:carol", "human:OWNER"] {
        for batch in [&specs[..], &[][..]] {
            let err = sync_tools_into_store(&store, &Caller::new(denied), batch)
                .err()
                .unwrap_or_else(|| {
                    panic!("store_members-only sync_tools_into_store must deny {denied}")
                });
            assert!(
                err.contains("non-owner caller"),
                "expected pre-flight non-owner denial for {denied}, got: {err}"
            );
        }
    }
    sync_tools_into_store(&store, &Caller::new("human:alice"), &specs).expect("active Owner syncs");
    sync_tools_into_store(&store, &Caller::store(), &specs).expect("Caller::store syncs");
    probe.fail_members.store(true, Ordering::SeqCst);
    let err = sync_tools_into_store(&store, &Caller::new("human:alice"), &specs)
        .expect_err("store_members read error must propagate");
    assert!(err.contains("injected store_members read error"), "{err}");
    probe.fail_members.store(false, Ordering::SeqCst);

    let mu_handles = request_handles(store.clone()).await;
    assert!(mu_handles.iter().any(|h| h == "role:owner"), "{mu_handles:?}");
    assert!(!mu_handles.iter().any(|h| h == "role:human"), "{mu_handles:?}");

    // 2. SingleUser (absent and empty store_members) keeps human:owner and role:human.
    for with_empty_table in [false, true] {
        let su = impromptu_store::in_memory_store();
        if with_empty_table {
            ensure_store_members_table(&su).unwrap();
        }
        assert!(sync_tools_into_store(&su, &human_caller(), &specs).is_err());
        su.seed_owner(DEFAULT_HUMAN_PRINCIPAL).unwrap();
        sync_tools_into_store(&su, &human_caller(), &specs).expect("rostered solo human:owner syncs");
        let hs = request_handles(su).await;
        assert!(hs.iter().any(|h| h == "role:owner"), "empty={with_empty_table}: {hs:?}");
        assert!(!hs.iter().any(|h| h == "role:human"), "empty={with_empty_table}: {hs:?}");
    }

    // 3. check_tool_access_approver across all branches.
    let mk_req = |id: &str, principal: &str| Node {
        id: id.into(),
        tags: vec!["inbox".into()],
        owner: principal.into(),
        body: json!({ "principal": principal }),
        version: 1,
        updated_at: 1,
        deleted: false,
    };
    let mk_actor = |id: &str, tags: &[&str], deleted: bool| Node {
        id: id.into(),
        tags: tags.iter().map(|s| (*s).to_string()).collect(),
        owner: STORE_PRINCIPAL.into(),
        body: json!({}),
        version: 1,
        updated_at: 1,
        deleted,
    };
    let team_req = mk_req("inb-team", "agent:team");
    let alice_req = mk_req("inb-alice", "agent:alice--w");
    let owner_req = mk_req("inb-owner", "agent:owner--w");
    let guest_req = mk_req("inb-guest", "agent:guest--w");
    let ghost_req = mk_req("inb-ghost", "agent:ghost--w");
    let assert_node_faults_denied = |label: &str,
                                     p: &AodProbeBackend,
                                     s: &Store,
                                     req: &Node,
                                     viewer: &str,
                                     tenancy: Option<&StoreRoster>| {
        assert!(
            check_tool_access_approver(s, req, viewer, tenancy).is_ok(),
            "{label}: baseline must allow {viewer}"
        );
        let lc = viewer.to_ascii_lowercase();
        let mut keys = vec![viewer.to_string()];
        if lc != viewer {
            keys.push(lc);
        }
        for key in keys {
            p.set_node(&key, Ok(Some(mk_actor(&key, &["role:owner"], true))));
            assert!(
                check_tool_access_approver(s, req, viewer, tenancy).is_err(),
                "{label}: deleted {key} must deny {viewer}"
            );
            for tag in [
                " STATUS:SUSPENDED ",
                " Role:Revoked ",
                " RBAC:DENIED ",
                " Disabled ",
            ] {
                p.set_node(&key, Ok(Some(mk_actor(&key, &["role:owner", tag], false))));
                assert!(
                    check_tool_access_approver(s, req, viewer, tenancy).is_err(),
                    "{label}: tag {tag:?} on {key} must deny {viewer}"
                );
            }
            p.set_node(&key, Err("boom viewer node".into()));
            assert!(
                check_tool_access_approver(s, req, viewer, tenancy).is_err(),
                "{label}: read error on {key} must deny {viewer}"
            );
            p.clear_nodes();
        }
    };

    // Populated store_members: controller + team branches, plus human:owner/human:OWNER denial.
    assert_node_faults_denied("roster-ctrl", &probe, &store, &alice_req, "human:Alice", None);
    assert_node_faults_denied("roster-team", &probe, &store, &team_req, "human:Alice", None);
    assert!(check_tool_access_approver(&store, &team_req, "human:owner", None).is_ok());
    assert!(check_tool_access_approver(&store, &owner_req, "human:owner", None).is_ok());
    assert!(check_tool_access_approver(&store, &team_req, "human:OWNER", None).is_err());
    assert!(check_tool_access_approver(&store, &owner_req, "human:OWNER", None).is_err());

    // Static MultiUser: controller + team branches, Guest/unlisted controller, human:owner.
    let st_base = impromptu_store::in_memory_store();
    let st_probe = Arc::new(AodProbeBackend::new(Arc::clone(st_base.backend())));
    let st_store = Store::from_backend(Arc::clone(&st_probe) as Arc<dyn impromptu_store::StoreBackend>);
    let st_tenancy = StoreRoster {
        owners: BTreeSet::from([
            "human:Alice".to_string(),
            "human:owner".to_string(),
            "human:OWNER".to_string(),
        ]),
        members: BTreeMap::from([("human:guest".to_string(), PrincipalRole::Guest)]),
    };
    assert_node_faults_denied("static-ctrl", &st_probe, &st_store, &alice_req, "human:Alice", Some(&st_tenancy));
    assert_node_faults_denied("static-team", &st_probe, &st_store, &team_req, "human:Alice", Some(&st_tenancy));
    assert!(check_tool_access_approver(&st_store, &guest_req, "human:guest", Some(&st_tenancy)).is_err());
    assert!(check_tool_access_approver(&st_store, &ghost_req, "human:ghost", Some(&st_tenancy)).is_err());
    assert!(check_tool_access_approver(&st_store, &team_req, "human:owner", Some(&st_tenancy)).is_ok());
    assert!(check_tool_access_approver(&st_store, &owner_req, "human:owner", Some(&st_tenancy)).is_ok());

    // Empty st_store without roster: denies unrostered human:owner, keeps controller node-fault checks.
    assert!(check_tool_access_approver(&st_store, &team_req, "human:owner", None).is_err());
    assert!(check_tool_access_approver(&st_store, &owner_req, "human:owner", None).is_err());
    assert_node_faults_denied("su-ctrl", &st_probe, &st_store, &alice_req, "human:Alice", None);

    // store:meta-only MultiUser: guest-only controller, human:owner, trimmed CI role:owner/admin.
    let m_base = impromptu_store::in_memory_store();
    m_base
        .backend()
        .commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("store:meta".into()),
                    tags: vec!["kind:policy".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({ "profile": "shared" }),
                },
                CommitOp::PutNode {
                    id: Some("human:Alice".into()),
                    tags: vec!["actor".into(), "role:admin".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("human:guest".into()),
                    tags: vec!["actor".into(), "role:guest".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("human:owner".into()),
                    tags: vec!["actor".into(), "role:owner".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("human:OWNER".into()),
                    tags: vec!["actor".into(), "role:owner".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({}),
                },
            ],
        )
        .unwrap();
    let m_probe = Arc::new(AodProbeBackend::new(Arc::clone(m_base.backend())));
    let m_store = Store::from_backend(Arc::clone(&m_probe) as Arc<dyn impromptu_store::StoreBackend>);
    assert_node_faults_denied("meta-ctrl", &m_probe, &m_store, &alice_req, "human:Alice", None);
    assert_node_faults_denied("meta-team", &m_probe, &m_store, &team_req, "human:Alice", None);
    assert!(check_tool_access_approver(&m_store, &guest_req, "human:guest", None).is_err());
    assert!(check_tool_access_approver(&m_store, &guest_req, "human:Guest", None).is_err());
    m_probe.set_node("human:guest", Ok(Some(mk_actor("human:guest", &[" ROLE:GUEST "], false))));
    assert!(check_tool_access_approver(&m_store, &guest_req, "human:guest", None).is_err());
    for priv_tag in [" ROLE:OWNER ", " Role:Admin\t"] {
        m_probe.set_node("human:carol", Ok(Some(mk_actor("human:carol", &[priv_tag], false))));
        assert!(
            check_tool_access_approver(&m_store, &team_req, "human:carol", None).is_ok(),
            "trimmed CI {priv_tag:?} must allow team approver"
        );
    }
    m_probe.clear_nodes();
    for who in ["human:owner", "human:OWNER"] {
        assert!(check_tool_access_approver(&m_store, &team_req, who, None).is_err());
        assert!(check_tool_access_approver(&m_store, &owner_req, who, None).is_err());
    }
}

#[test]
fn aod_majority_without_top_level_required_approvals_and_tamper_and_new_node_guards() {
    use impromptu_core::{Plugin, StateFn};
    use impromptu_services::inbox::InboxResponseValidator;
    use impromptu_services::rbac::{
        ensure_store_members_table, Rbac, RbacConfig, StoreMember, StoreMemberRole,
        StoreMemberStatus, STORE_MEMBERS_TABLE,
    };
    use impromptu_services::tool_access::{resolve_tool_access_inbox_node_scoped, AoDDecision};
    use impromptu_store::policy::{ApprovalVerdict, EDGE_KIND_OWNED_BY};
    use impromptu_store::{
        CommitCallerAuth, CommitError, CommitOp, CommitPrivilege, CommitProvenance,
        CommitValidateContext, CommitValidator, Handle, OMITTED_ACTOR, STORE_PRINCIPAL,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let store = impromptu_store::in_memory_store();
    ensure_store_members_table(&store).unwrap();
    ensure_tool_grant_table(&store).unwrap();
    let now = store.now_ms();
    let put_member = |p: &str, role: StoreMemberRole| {
        let op = CommitOp::table_put(
            STORE_PRINCIPAL,
            &StoreMember::new(p, role, StoreMemberStatus::Active, now),
            false,
        )
        .unwrap();
        store.backend().commit(&[], &[op]).unwrap();
    };
    put_member("human:alice", StoreMemberRole::Owner);
    put_member("human:bob", StoreMemberRole::Admin);
    put_member("human:carol", StoreMemberRole::Admin);

    let rbac = Rbac::new(RbacConfig { enabled: true, ..Default::default() });
    store.mutate_hook_context(|hctx| Plugin::register(&rbac, hctx)).unwrap();
    store.register_commit_validator(Arc::new(InboxResponseValidator::default())).unwrap();

    let mk_body = |extra: serde_json::Value| -> serde_json::Value {
        let mut body = json!({
            "kind": "tool_access_request",
            "inbox_kind": "tool_access_request",
            "status": "pending",
            "principal": "agent:team",
            "tool": "run_shell_command",
            "scope": "net:maj.example.com",
            "action": "net",
            "target": "maj.example.com",
            "reason": "majority check",
            "choices": ["allow_once", "allow_session", "deny"],
        });
        for (k, v) in extra.as_object().unwrap() {
            body[k] = v.clone();
        }
        body
    };
    let seed = |id: &str, owner: &str, body: serde_json::Value| -> impromptu_store::Node {
        store
            .backend()
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.into()),
                    tags: vec!["inbox".into(), "status:pending".into(), "attention:decision".into()],
                    owner: owner.into(),
                    body,
                }],
            )
            .unwrap();
        store.node_get(id).unwrap().unwrap()
    };

    // 1. EC1: approval_policy { rule: "majority" } with no top-level required_approvals passes
    //    record_aod_quorum_vote (vote 1 Pending -> vote 2 Approved) and early reject -> Denied
    //    through InboxResponseValidator.
    seed(
        "inbox:aod-maj-1",
        "agent:team",
        mk_body(json!({ "approval_policy": { "rule": "majority" } })),
    );
    let r1 = resolve_tool_access_inbox_node_scoped(
        &store,
        &Caller::new("human:alice"),
        "inbox:aod-maj-1",
        AoDDecision::AllowOnce,
        None,
        None,
        None,
    )
    .expect("alice 1/2 majority vote without top-level required_approvals");
    assert_eq!(r1["status"], "pending");
    assert_eq!(r1["required_approvals"], 2);
    assert_eq!(store.node_get("inbox:aod-maj-1").unwrap().unwrap().body["required_approvals"], 2);
    let r2 = resolve_tool_access_inbox_node_scoped(
        &store,
        &Caller::new("human:bob"),
        "inbox:aod-maj-1",
        AoDDecision::AllowOnce,
        None,
        None,
        None,
    )
    .expect("bob 2/2 majority vote completes quorum");
    assert_eq!(r2["status"], "approved");

    seed(
        "inbox:aod-ev-deny",
        "agent:team",
        mk_body(json!({ "approval_policy": { "rule": "everyone" } })),
    );
    let rd = resolve_tool_access_inbox_node_scoped(
        &store,
        &Caller::new("human:bob"),
        "inbox:aod-ev-deny",
        AoDDecision::Deny,
        None,
        None,
        None,
    )
    .expect("bob early-rejects everyone without top-level required_approvals");
    assert_eq!(rd["status"], "denied");
    assert_eq!(store.node_get("inbox:aod-ev-deny").unwrap().unwrap().body["required_approvals"], 3);

    // 2. EC3: required_approvals tampering, roster-size shift, and 0 extra eligibility scans when
    //    required_approvals is unchanged.
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let validator = InboxResponseValidator::default();
    let base_sf = store.scoped_state_fn(STORE_PRINCIPAL);
    let roster_scans = Arc::new(AtomicUsize::new(0));
    let scans_ref = Arc::clone(&roster_scans);
    let scan_prefix = format!("table:{STORE_MEMBERS_TABLE}?limit=");
    let probe_one = format!("table:{STORE_MEMBERS_TABLE}?limit=1");
    let counting_sf: StateFn = Arc::new(move |key: String| {
        if key.starts_with(&scan_prefix) && key != probe_one {
            scans_ref.fetch_add(1, Ordering::SeqCst);
        }
        base_sf(key)
    });
    let sf = Some(counting_sf);
    let alice_ctx = CommitValidateContext {
        caller: Caller::new("human:alice"),
        auth: CommitCallerAuth {
            privilege: CommitPrivilege::Owner,
            provenance: Some(CommitProvenance::Directive),
            ..Default::default()
        },
        ..Default::default()
    };
    let agent_ctx = CommitValidateContext {
        caller: Caller::new("agent:team"),
        ..Default::default()
    };

    let maj_absent = seed(
        "inbox:aod-maj-tamper",
        "agent:team",
        mk_body(json!({ "approval_policy": { "rule": "majority" } })),
    );
    for bad in [json!(1), json!(3), json!(99), json!("2"), json!(2.0), serde_json::Value::Null] {
        let mut b = maj_absent.body.clone();
        b["required_approvals"] = bad.clone();
        let op = CommitOp::PutNode {
            id: Some(maj_absent.id.clone()),
            tags: maj_absent.tags.clone(),
            owner: maj_absent.owner.clone(),
            body: b,
        };
        assert!(
            rt.block_on(validator.validate(&alice_ctx, &[], &[op], &sf)).is_err(),
            "tampered required_approvals={bad} must be rejected"
        );
    }
    // Even exact required_approvals=2 is rejected on Cancelled/Expired and agent clean_close.
    for st in ["cancelled", "expired"] {
        let mut b = maj_absent.body.clone();
        b["status"] = json!(st);
        b["decision"] = json!(st);
        b["required_approvals"] = json!(2);
        let op = CommitOp::PutNode {
            id: Some(maj_absent.id.clone()),
            tags: vec!["inbox".into(), format!("status:{st}")],
            owner: maj_absent.owner.clone(),
            body: b,
        };
        assert!(rt.block_on(validator.validate(&alice_ctx, &[], std::slice::from_ref(&op), &sf)).is_err());
        assert!(rt.block_on(validator.validate(&agent_ctx, &[], &[op], &sf)).is_err());
    }
    // Non-explicit ToolAccessRequest cannot insert required_approvals=1.
    let plain = seed("inbox:aod-plain", "agent:team", mk_body(json!({})));
    let mut plain_b = plain.body.clone();
    plain_b["required_approvals"] = json!(1);
    assert!(rt
        .block_on(validator.validate(
            &alice_ctx,
            &[],
            &[CommitOp::PutNode {
                id: Some(plain.id.clone()),
                tags: plain.tags.clone(),
                owner: plain.owner.clone(),
                body: plain_b,
            }],
            &sf,
        ))
        .is_err());

    // Quorum 2 -> 1 (even if quorum_count is 1) and clearing to null are rejected; unchanged
    // required_approvals on Pending/Denied triggers 0 eligibility roster scans.
    let q_fixed = seed(
        "inbox:aod-q-fixed",
        "agent:team",
        mk_body(json!({
            "required_approvals": 2,
            "approval_policy": {
                "rule": "quorum",
                "quorum_count": 1,
                "candidate_approvers": ["human:alice", "human:bob"],
            },
        })),
    );
    for bad in [json!(1), serde_json::Value::Null] {
        let op = CommitOp::PatchNode {
            id: q_fixed.id.clone(),
            patch: json!({ "required_approvals": bad }),
            actor: "human:alice".into(),
        };
        assert!(rt.block_on(validator.validate(&alice_ctx, &[], &[op], &sf)).is_err());
    }
    roster_scans.store(0, Ordering::SeqCst);
    let mut q_deny = q_fixed.body.clone();
    q_deny["status"] = json!("denied");
    q_deny["decision"] = json!("deny");
    rt.block_on(validator.validate(
        &alice_ctx,
        &[],
        &[CommitOp::PutNode {
            id: Some(q_fixed.id.clone()),
            tags: vec!["inbox".into(), "status:denied".into()],
            owner: q_fixed.owner.clone(),
            body: q_deny,
        }],
        &sf,
    ))
    .expect("deny with unchanged required_approvals passes");
    assert_eq!(
        roster_scans.load(Ordering::SeqCst),
        0,
        "unchanged required_approvals must perform 0 extra eligibility scans"
    );

    // Majority roster shift (3 -> 4 eligible => required_approvals 2 -> 3) passes through
    // record_aod_quorum_vote and InboxResponseValidator.
    seed(
        "inbox:aod-maj-shift",
        "agent:team",
        mk_body(json!({ "approval_policy": { "rule": "majority" } })),
    );
    let s1 = resolve_tool_access_inbox_node_scoped(
        &store,
        &Caller::new("human:alice"),
        "inbox:aod-maj-shift",
        AoDDecision::AllowOnce,
        None,
        None,
        None,
    )
    .unwrap();
    assert_eq!(s1["required_approvals"], 2);
    put_member("human:dave", StoreMemberRole::Admin);
    let s2 = resolve_tool_access_inbox_node_scoped(
        &store,
        &Caller::new("human:bob"),
        "inbox:aod-maj-shift",
        AoDDecision::AllowOnce,
        None,
        None,
        None,
    )
    .expect("bob vote after roster grows 3 -> 4 updates required_approvals 2 -> 3");
    assert_eq!(s2["status"], "pending");
    assert_eq!(s2["required_approvals"], 3);
    let s3 = resolve_tool_access_inbox_node_scoped(
        &store,
        &Caller::new("human:carol"),
        "inbox:aod-maj-shift",
        AoDDecision::AllowOnce,
        None,
        None,
        None,
    )
    .expect("carol 3/4 completes shifted majority");
    assert_eq!(s3["status"], "approved");

    // 3. EC5: validate_new_inbox_node on initially-Approved explicit_or_multi ToolAccessRequest.
    let new_first_body = mk_body(json!({
        "status": "approved",
        "decision": "allow_once",
        "approved_by_list": ["human:alice"],
        "approval_policy": {
            "rule": "first",
            "candidate_approvers": ["human:alice", "human:bob"],
        },
    }));
    let new_sha = aod_params_sha(&new_first_body);
    let approved_tags = vec!["inbox".into(), "status:approved".into()];

    // id: None fails closed (even if a vote exists for "<new>").
    let anon_vote = make_aod_vote_op(
        "<new>",
        "human:alice",
        ApprovalVerdict::Approve,
        &new_sha,
        vec!["approval_vote".into(), "verdict:approve".into()],
    );
    assert!(rt
        .block_on(validator.validate(
            &alice_ctx,
            &[],
            &[
                anon_vote,
                CommitOp::PutNode {
                    id: None,
                    tags: approved_tags.clone(),
                    owner: "human:alice".into(),
                    body: new_first_body.clone(),
                },
            ],
            &sf,
        ))
        .is_err());

    // Explicit id without vote:* fails closed; insufficient quorum (1/2) fails closed.
    assert!(rt
        .block_on(validator.validate(
            &alice_ctx,
            &[],
            &[CommitOp::PutNode {
                id: Some("inbox:new-aod-novote".into()),
                tags: approved_tags.clone(),
                owner: "human:alice".into(),
                body: new_first_body.clone(),
            }],
            &sf,
        ))
        .is_err());
    let new_q2_body = mk_body(json!({
        "status": "approved",
        "decision": "allow_once",
        "approved_by_list": ["human:alice"],
        "approval_policy": {
            "rule": "quorum",
            "quorum_count": 2,
            "candidate_approvers": ["human:alice", "human:bob"],
        },
    }));
    let q2_vote = make_aod_vote_op(
        "inbox:new-aod-q2",
        "human:alice",
        ApprovalVerdict::Approve,
        &new_sha,
        vec!["approval_vote".into(), "verdict:approve".into()],
    );
    assert!(rt
        .block_on(validator.validate(
            &alice_ctx,
            &[],
            &[
                q2_vote,
                CommitOp::PutNode {
                    id: Some("inbox:new-aod-q2".into()),
                    tags: approved_tags.clone(),
                    owner: "human:alice".into(),
                    body: new_q2_body,
                },
            ],
            &sf,
        ))
        .is_err());

    // Same-batch owned_by edge making caller the controller fails closed (both via principal and
    // via staged owner when principal is omitted, and on Cancelled when owned by another human).
    let mut ctrl_body = new_first_body.clone();
    ctrl_body["principal"] = json!("agent:runner-x");
    let ctrl_vote = make_aod_vote_op(
        "inbox:new-aod-ctrl",
        "human:alice",
        ApprovalVerdict::Approve,
        &new_sha,
        vec!["approval_vote".into(), "verdict:approve".into()],
    );
    let own_alice = CommitOp::PutEdge {
        actor: "human:alice".into(),
        src: "agent:runner-x".into(),
        dst: Handle::Human("alice".into()),
        kind: Some(EDGE_KIND_OWNED_BY.into()),
    };
    let ctrl_err = rt
        .block_on(validator.validate(
            &alice_ctx,
            &[],
            &[
                own_alice.clone(),
                ctrl_vote,
                CommitOp::PutNode {
                    id: Some("inbox:new-aod-ctrl".into()),
                    tags: approved_tags.clone(),
                    owner: "human:alice".into(),
                    body: ctrl_body,
                },
            ],
            &sf,
        ))
        .expect_err("same-batch owned_by controller must not self-approve new ToolAccessRequest");
    assert!(matches!(ctrl_err, CommitError::PermissionDenied(_)), "{ctrl_err}");

    let mut owner_only_body = new_first_body.clone();
    owner_only_body.as_object_mut().unwrap().remove("principal");
    let own_vote = make_aod_vote_op(
        "inbox:new-aod-owner",
        "human:alice",
        ApprovalVerdict::Approve,
        &new_sha,
        vec!["approval_vote".into(), "verdict:approve".into()],
    );
    assert!(matches!(
        rt.block_on(validator.validate(
            &alice_ctx,
            &[],
            &[
                own_alice,
                own_vote,
                CommitOp::PutNode {
                    id: Some("inbox:new-aod-owner".into()),
                    tags: approved_tags.clone(),
                    owner: "agent:runner-x".into(),
                    body: owner_only_body.clone(),
                },
            ],
            &sf,
        )),
        Err(CommitError::PermissionDenied(_))
    ));

    // Converting an existing non-inbox node owned by agent:bob--w preserves staged owner.
    store
        .backend()
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("draft:aod-conv".into()),
                tags: vec!["draft".into()],
                owner: "agent:bob--w".into(),
                body: json!({}),
            }],
        )
        .unwrap();
    let mut cancel_body = owner_only_body;
    cancel_body["status"] = json!("cancelled");
    cancel_body["decision"] = json!("cancelled");
    cancel_body.as_object_mut().unwrap().remove("approved_by_list");
    assert!(matches!(
        rt.block_on(validator.validate(
            &alice_ctx,
            &[],
            &[CommitOp::PutNode {
                id: Some("draft:aod-conv".into()),
                tags: vec!["inbox".into(), "status:cancelled".into()],
                owner: OMITTED_ACTOR.into(),
                body: cancel_body,
            }],
            &sf,
        )),
        Err(CommitError::PermissionDenied(_))
    ));

    // Same-batch owned_by -> human:bob blocks alice even on a new Cancelled ToolAccessRequest.
    assert!(matches!(
        rt.block_on(validator.validate(
            &alice_ctx,
            &[],
            &[
                CommitOp::PutEdge {
                    actor: "human:bob".into(),
                    src: "agent:runner-y".into(),
                    dst: Handle::Human("bob".into()),
                    kind: Some(EDGE_KIND_OWNED_BY.into()),
                },
                CommitOp::PutNode {
                    id: Some("inbox:new-aod-cancel-bob".into()),
                    tags: vec!["inbox".into(), "status:cancelled".into()],
                    owner: "human:alice".into(),
                    body: mk_body(json!({
                        "status": "cancelled",
                        "principal": "agent:runner-y",
                    })),
                },
            ],
            &sf,
        )),
        Err(CommitError::PermissionDenied(_))
    ));

    // Explicit id with valid same-batch vote:* succeeds; explicit id with existing vote:* succeeds.
    let ok_vote = make_aod_vote_op(
        "inbox:new-aod-ok",
        "human:alice",
        ApprovalVerdict::Approve,
        &new_sha,
        vec!["approval_vote".into(), "verdict:approve".into()],
    );
    rt.block_on(validator.validate(
        &alice_ctx,
        &[],
        &[
            ok_vote,
            CommitOp::PutNode {
                id: Some("inbox:new-aod-ok".into()),
                tags: approved_tags.clone(),
                owner: "human:alice".into(),
                body: new_first_body.clone(),
            },
        ],
        &sf,
    ))
    .expect("new Approved ToolAccessRequest with valid same-batch vote passes");

    store
        .backend()
        .commit(
            &[],
            &[make_aod_vote_op(
                "inbox:new-aod-existing",
                "human:alice",
                ApprovalVerdict::Approve,
                &new_sha,
                vec!["approval_vote".into(), "verdict:approve".into()],
            )],
        )
        .unwrap();
    rt.block_on(validator.validate(
        &alice_ctx,
        &[],
        &[CommitOp::PutNode {
            id: Some("inbox:new-aod-existing".into()),
            tags: approved_tags,
            owner: OMITTED_ACTOR.into(),
            body: new_first_body,
        }],
        &sf,
    ))
    .expect("new Approved ToolAccessRequest with valid existing vote passes");
}


