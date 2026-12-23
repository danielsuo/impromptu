use super::*;

#[test]
fn role_tool_policy_config_parses_valid_and_rejects_invalid_fail_closed() {
    let cfg: RoleToolPolicyConfig = serde_json::from_value(serde_json::json!({
        "max_door": "TwoWay",
        "allow": ["read_*", "node_*"],
        "deny": ["run_shell_command"],
        "one_way_allow": ["verify_build"],
        "require_one_way_confirmation": true
    }))
    .unwrap();
    assert_eq!(cfg.max_door, Some(DoorClass::TwoWay));
    assert_eq!(cfg.allow, vec!["read_*", "node_*"]);
    assert_eq!(cfg.deny, vec!["run_shell_command"]);
    assert_eq!(cfg.one_way_allow, vec!["verify_build"]);
    assert_eq!(cfg.require_one_way_confirmation, Some(true));

    let bad_door = serde_json::from_value::<RoleToolPolicyConfig>(serde_json::json!({
        "max_door": "nuclear"
    }));
    assert!(bad_door.is_err(), "unknown max_door must fail closed");

    let bad_field = serde_json::from_value::<RoleToolPolicyConfig>(serde_json::json!({
        "max_doors": "read"
    }));
    assert!(bad_field.is_err(), "unknown fields must fail closed");
}

fn call(name: &str) -> ToolCall {
    ToolCall { id: "1".into(), name: name.into(), args: serde_json::json!({}), signature: None }
}

#[tokio::test]
async fn default_role_ceilings_enforce_least_privilege_for_standard_roles() {
    let st = State::default();
    let chat = ToolPolicy::resolve_for_role(Some("chat"), None, true);
    assert_eq!(chat.max_door, Some(DoorClass::TwoWay));
    assert!(chat.require_one_way_confirmation);
    assert!(chat.check_call_with_door(&st, &call("read_file"), DoorClass::Read).await.is_ok());
    assert!(chat.check_call_with_door(&st, &call("run_shell_command"), DoorClass::OneWay).await.is_err());
    assert!(chat.check_call_with_door(&st, &call("node_delete"), DoorClass::TwoWay).await.is_err());

    let reviewer = ToolPolicy::resolve_for_role(Some("reviewer"), None, true);
    assert_eq!(reviewer.max_door, Some(DoorClass::Read));
    assert!(reviewer.check_call_with_door(&st, &call("read_file"), DoorClass::Read).await.is_ok());
    assert!(reviewer.check_call_with_door(&st, &call("node_put"), DoorClass::TwoWay).await.is_ok());
    assert!(reviewer.check_call_with_door(&st, &call("edit_file"), DoorClass::TwoWay).await.is_err());

    let worker = ToolPolicy::resolve_for_role(Some("worker"), None, true);
    assert_eq!(worker.max_door, Some(DoorClass::TwoWay));
    assert!(worker.require_one_way_confirmation);
    assert!(worker.check_call_with_door(&st, &call("edit_file"), DoorClass::TwoWay).await.is_ok());
    assert!(worker.check_call_with_door(&st, &call("run_shell_command"), DoorClass::OneWay).await.is_err());

    let lead = ToolPolicy::resolve_for_role(Some("lead"), None, true);
    assert_eq!(lead.max_door, Some(DoorClass::TwoWay));
    assert!(lead.check_call_with_door(&st, &call("node_put"), DoorClass::TwoWay).await.is_ok());
    assert!(lead.check_call_with_door(&st, &call("edit_file"), DoorClass::TwoWay).await.is_err());
    assert!(lead.check_call_with_door(&st, &call("run_shell_command"), DoorClass::OneWay).await.is_err());

    // Role override with `max_door = OneWay` + `one_way_allow` carve-out permits listed tool while blocking unlisted OneWay tools.
    let scoped_worker = ToolPolicy::resolve_for_role(
        Some("worker"),
        Some(&RoleToolPolicyConfig {
            max_door: Some(DoorClass::OneWay),
            one_way_allow: vec!["cargo_test".into()],
            ..RoleToolPolicyConfig::default()
        }),
        true,
    );
    assert!(scoped_worker.check_call_with_door(&st, &call("cargo_test"), DoorClass::OneWay).await.is_ok());
    assert!(scoped_worker.check_call_with_door(&st, &call("rm_rf"), DoorClass::OneWay).await.is_err());
}

#[tokio::test]
async fn clamp_with_is_strictly_monotonic_and_never_loosens_ceilings() {
    let st = State::default();
    let role = ToolPolicy::from_role_config(&RoleToolPolicyConfig {
        max_door: Some(DoorClass::Read),
        allow: vec!["read_*".into(), "node_*".into()],
        deny: vec!["node_delete".into()],
        exempt: vec!["return_output".into(), "node_put".into()],
        one_way_allow: vec!["verify_*".into()],
        require_one_way_confirmation: Some(true),
        respect_skills: Some(true),
        ..RoleToolPolicyConfig::default()
    });
    // Attempt to widen max_door to OneWay, allow everything, and disable confirmation — must NOT loosen!
    let looser_env = ToolPolicy {
        allow: vec!["read_file".into(), "edit_file".into()],
        deny: vec!["node_put".into()],
        max_door: Some(DoorClass::OneWay),
        require_one_way_confirmation: false,
        respect_skills: false,
        ..ToolPolicy::default()
    };
    let clamped = role.clamp_with(&looser_env);
    assert_eq!(clamped.max_door, Some(DoorClass::Read), "max_door cannot widen");
    assert!(clamped.require_one_way_confirmation, "confirmation cannot be disabled");
    assert!(clamped.respect_skills, "respect_skills cannot be disabled");
    assert!(clamped.check_call_with_door(&st, &call("read_file"), DoorClass::Read).await.is_ok());
    assert!(clamped.check_call_with_door(&st, &call("read_dir"), DoorClass::Read).await.is_err(), "allow intersection must restrict to read_file");
    assert!(clamped.check_call_with_door(&st, &call("edit_file"), DoorClass::Read).await.is_err(), "allow intersection must block edit_file");
    assert!(clamped.check_call_with_door(&st, &call("node_put"), DoorClass::Read).await.is_err(), "clamp.deny must override earlier exempt");
}

#[tokio::test]
async fn clamp_with_one_way_allow_preserves_monotonicity_and_glob_intersection() {
    let st = State::default();
    let role = ToolPolicy::from_role_config(&RoleToolPolicyConfig {
        max_door: Some(DoorClass::OneWay),
        one_way_allow: vec!["cargo_*".into()],
        require_one_way_confirmation: Some(true),
        ..RoleToolPolicyConfig::default()
    });
    assert!(role.check_call_with_door(&st, &call("cargo_test"), DoorClass::OneWay).await.is_ok());

    // Case 1: clamp sets require_one_way_confirmation=true with empty one_way_allow -> must block ALL OneWay tools!
    let strict_env = ToolPolicy {
        require_one_way_confirmation: true,
        ..ToolPolicy::default()
    };
    let strictly_clamped = role.clamp_with(&strict_env);
    assert!(
        strictly_clamped.check_call_with_door(&st, &call("cargo_test"), DoorClass::OneWay).await.is_err(),
        "clamp requiring universal one-way confirmation must clear role one_way_allow bypass"
    );

    // Case 2: glob intersection ["cargo_*"] ∩ ["cargo_test"] allows "cargo_test" and blocks "cargo_publish".
    let narrow_env = ToolPolicy {
        one_way_allow: vec!["cargo_test".into()],
        require_one_way_confirmation: true,
        ..ToolPolicy::default()
    };
    let intersected = role.clamp_with(&narrow_env);
    assert!(
        intersected.check_call_with_door(&st, &call("cargo_test"), DoorClass::OneWay).await.is_ok(),
        "cargo_test matches both cargo_* and cargo_test"
    );
    assert!(
        intersected.check_call_with_door(&st, &call("cargo_publish"), DoorClass::OneWay).await.is_err(),
        "cargo_publish must be blocked by narrow one_way_allow clamp"
    );

    // Case 3: role requires universal confirmation (empty one_way_allow) -> clamp with one_way_allow cannot widen!
    let locked_role = ToolPolicy::from_role_config(&RoleToolPolicyConfig {
        max_door: Some(DoorClass::OneWay),
        require_one_way_confirmation: Some(true),
        ..RoleToolPolicyConfig::default()
    });
    let widened_attempt = locked_role.clamp_with(&narrow_env);
    assert!(
        widened_attempt.check_call_with_door(&st, &call("cargo_test"), DoorClass::OneWay).await.is_err(),
        "clamp must not add one_way_allow bypasses when role requires universal confirmation"
    );
}

#[tokio::test]
async fn clamp_with_restricts_role_exemptions_under_explicit_clamp_allow() {
    let st = State::default();
    let reviewer = ToolPolicy::resolve_for_role(Some("reviewer"), None, true);
    assert!(reviewer.check_call_with_door(&st, &call("node_put"), DoorClass::TwoWay).await.is_ok());

    let narrow_allow = ToolPolicy {
        allow: vec!["read_file".into()],
        ..ToolPolicy::default()
    };
    let clamped = reviewer.clamp_with(&narrow_allow);
    assert!(clamped.check_call_with_door(&st, &call("read_file"), DoorClass::Read).await.is_ok());
    assert!(
        clamped.check_call_with_door(&st, &call("return_output"), DoorClass::Read).await.is_ok(),
        "clamp.exempt still permits return_output"
    );
    assert!(
        clamped.check_call_with_door(&st, &call("node_put"), DoorClass::TwoWay).await.is_err(),
        "role exempt tool must not bypass explicit clamp.allow"
    );
}

#[test]
fn filter_tool_names_with_doors_respects_allow_ceilings_when_allow_empty() {
    let st = State {
        tool_specs: vec![
            serde_json::json!({"name": "read_file"}),
            serde_json::json!({"name": "edit_file"}),
            serde_json::json!({"name": "return_output"}),
        ],
        ..State::default()
    };
    let policy = ToolPolicy {
        allow_ceilings: vec![vec!["read_*".into()]],
        ..ToolPolicy::default()
    };
    let filtered = policy
        .filter_tool_names_with_doors(&st, &BTreeMap::new())
        .expect("non-empty allow_ceilings must trigger schema filtering");
    assert_eq!(filtered, vec!["read_file", "return_output"]);
}

#[test]
fn loads_role_tool_policy_from_toml_and_fails_closed_on_invalid_config() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.toml");
    std::fs::write(
        &cfg,
        r#"
[roles.Worker.tool_policy]
max_door = "two_way"
allow = ["read_*", "edit_file"]
deny = ["run_shell_command"]
one_way_allow = ["cargo_test"]
require_one_way_confirmation = true

[roles.bad.tool_policy]
max_door = "bogus_door"
"#,
    )
    .unwrap();

    let worker = load_role_tool_policy_from_path(Some(&cfg), Some("worker"))
        .unwrap()
        .expect("worker policy should load case-insensitively");
    assert_eq!(worker.max_door, Some(DoorClass::TwoWay));
    assert_eq!(worker.allow, vec!["read_*", "edit_file"]);
    assert_eq!(worker.deny, vec!["run_shell_command"]);
    assert_eq!(worker.one_way_allow, vec!["cargo_test"]);
    assert_eq!(worker.require_one_way_confirmation, Some(true));

    assert!(load_role_tool_policy_from_path(Some(&cfg), Some("unconfigured"))
        .unwrap()
        .is_none());

    let err = load_role_tool_policy_from_path(Some(&cfg), Some("bad")).unwrap_err();
    assert!(err.contains("roles.bad.tool_policy"), "unexpected err: {err}");
}

#[tokio::test]
async fn custom_and_unknown_agent_types_fail_closed_without_explicit_tool_policy() {
    let st = State::default();
    for custom in ["cos", "release-steward", "cos/workflow-auditor", "service"] {
        assert!(!RoleToolPolicyConfig::is_standard_role(custom));
        let def = RoleToolPolicyConfig::default_for_role(custom);
        assert_eq!(def.max_door, Some(DoorClass::Read), "{custom}");
        assert_eq!(def.deny, vec!["run_shell_command"], "{custom}");

        for apply_defaults in [false, true] {
            let pol = ToolPolicy::resolve_for_role(Some(custom), None, apply_defaults);
            assert_eq!(pol.max_door, Some(DoorClass::Read), "{custom} apply={apply_defaults}");
            assert!(pol.deny.iter().any(|d| d == "run_shell_command"));
            assert!(pol.require_one_way_confirmation);
            assert!(pol.check_call_with_door(&st, &call("read_file"), DoorClass::Read).await.is_ok());
            assert!(pol.check_call_with_door(&st, &call("edit_file"), DoorClass::TwoWay).await.is_err());
            assert!(pol.check_call_with_door(&st, &call("run_shell_command"), DoorClass::Read).await.is_err());
            assert!(pol.check_call_with_door(&st, &call("run_shell_command"), DoorClass::OneWay).await.is_err());

            let env_pol = ToolPolicy::from_role_and_env(Some(custom), None, apply_defaults);
            assert_eq!(env_pol.max_door, Some(DoorClass::Read));
            assert!(env_pol.deny.iter().any(|d| d == "run_shell_command"));
        }
    }

    // Standard roles with `apply_role_defaults = false` and `role = None` keep prior behavior.
    let unroled = ToolPolicy::resolve_for_role(None, None, false);
    assert_eq!(unroled.max_door, None);
    let worker_no_def = ToolPolicy::resolve_for_role(Some("worker"), None, false);
    assert_eq!(worker_no_def.max_door, None);

    // Explicit `[roles.<id>.tool_policy]` overrides apply directly for custom & nested types.
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.toml");
    std::fs::write(
        &cfg,
        r#"
[roles.cos.tool_policy]
max_door = "two_way"
deny = ["run_shell_command", "edit_file"]
require_one_way_confirmation = true

[roles."cos/workflow-auditor".tool_policy]
max_door = "read"
allow = ["node_get", "node_query"]
"#,
    )
    .unwrap();
    let cos_cfg = load_role_tool_policy_from_path(Some(&cfg), Some("cos")).unwrap().unwrap();
    let cos_pol = ToolPolicy::resolve_for_role(Some("cos"), Some(&cos_cfg), true);
    assert_eq!(cos_pol.max_door, Some(DoorClass::TwoWay));
    assert!(cos_pol.check_call_with_door(&st, &call("store_reply"), DoorClass::TwoWay).await.is_ok());
    assert!(cos_pol.check_call_with_door(&st, &call("edit_file"), DoorClass::TwoWay).await.is_err());
    assert!(cos_pol.check_call_with_door(&st, &call("run_shell_command"), DoorClass::OneWay).await.is_err());

    let nested_cfg =
        load_role_tool_policy_from_path(Some(&cfg), Some("cos/workflow-auditor")).unwrap().unwrap();
    assert_eq!(nested_cfg.allow, vec!["node_get", "node_query"]);

    // `ServicesRolePolicyHook` installs fail-closed policy for unconfigured custom types even
    // when no config file is present.
    let mut child_ctx = impromptu_core::Context::default();
    let filter = ServicesRolePolicyHook
        .load_and_install_role_policy(&mut child_ctx, None, Some("cos/workflow-auditor"))
        .unwrap()
        .expect("custom type must install fail-closed filter");
    assert_eq!(filter.deny, vec!["run_shell_command"]);
    assert!(child_ctx.funcs.iter().any(|f| f.name == TOOL_POLICY_NAME));
}

#[test]
fn loads_agent_and_bundle_tool_policy_with_narrowing_and_fail_closed_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let cos_dir = dir.path().join("agents/cos");
    std::fs::create_dir_all(&cos_dir).unwrap();
    std::fs::write(cos_dir.join("AGENT.md"), "---\nname: cos\n---\n# CoS\n").unwrap();

    let ops_dir = dir.path().join("agents/ops");
    let ops_sub = ops_dir.join("agents/auditor");
    let ops_bad_sub = ops_dir.join("agents/escalator");
    std::fs::create_dir_all(&ops_sub).unwrap();
    std::fs::create_dir_all(&ops_bad_sub).unwrap();
    std::fs::write(
        ops_dir.join("config.toml"),
        "[tool_policy]\nmax_door = \"two_way\"\nallow = [\"node_*\", \"store_reply\"]\ndeny = [\"run_shell_command\"]\nrequire_one_way_confirmation = true\n",
    )
    .unwrap();
    std::fs::write(
        ops_sub.join("config.toml"),
        "[tool_policy]\nmax_door = \"read\"\nallow = [\"node_get\"]\ndeny = [\"edit_file\"]\n",
    )
    .unwrap();
    std::fs::write(
        ops_bad_sub.join("config.toml"),
        "[tool_policy]\nmax_door = \"one_way\"\n",
    )
    .unwrap();

    let cfg = dir.path().join("config.toml");
    std::fs::write(
        &cfg,
        r#"
[agents.cos]
bundle = "agents/cos"

[agents.cos-granted]
bundle = "agents/cos"
[agents.cos-granted.tool_policy]
max_door = "two_way"
deny = ["run_shell_command", "edit_file"]

[agents.ops]
bundle = "agents/ops"

[agents.ops-narrow]
extends = "ops"
[agents.ops-narrow.config.tool_policy]
max_door = "read"
deny = ["node_delete"]

[agents.ops-widen]
extends = "ops"
[agents.ops-widen.tool_policy]
max_door = "one_way"

[agents.cyc-a]
extends = "cyc-b"
[agents.cyc-b]
extends = "cyc-a"

[roles.legacy]
[roles.legacy.tool_policy]
max_door = "read"
"#,
    )
    .unwrap();

    // Minimal AGENT.md-only bundle returns None -> fail-closed read-only + deny run_shell_command.
    let cos_raw = load_role_tool_policy_from_path(Some(&cfg), Some("cos")).unwrap();
    assert!(cos_raw.is_none());
    let cos_pol = ToolPolicy::resolve_for_role(Some("cos"), cos_raw.as_ref(), false);
    assert_eq!(cos_pol.max_door, Some(DoorClass::Read));
    assert!(cos_pol.deny.iter().any(|d| d == "run_shell_command"));

    // Explicit `[agents.<id>.tool_policy]` applies cleanly.
    let granted = load_role_tool_policy_from_path(Some(&cfg), Some("cos-granted")).unwrap().unwrap();
    assert_eq!(granted.max_door, Some(DoorClass::TwoWay));

    // Bundle-level `[tool_policy]`, `extends` narrowing, and nested sub-agent narrowing.
    let ops = load_role_tool_policy_from_path(Some(&cfg), Some("ops")).unwrap().unwrap();
    assert_eq!(ops.max_door, Some(DoorClass::TwoWay));
    let narrow = load_role_tool_policy_from_path(Some(&cfg), Some("ops-narrow")).unwrap().unwrap();
    assert_eq!(narrow.max_door, Some(DoorClass::Read));
    assert_eq!(narrow.deny, vec!["run_shell_command", "node_delete"]);
    let sub = load_role_tool_policy_from_path(Some(&cfg), Some("ops/auditor")).unwrap().unwrap();
    assert_eq!(sub.max_door, Some(DoorClass::Read));
    assert_eq!(sub.allow, vec!["node_get"]);
    assert_eq!(sub.deny, vec!["run_shell_command", "edit_file"]);

    // Widening and cycles fail closed.
    assert!(load_role_tool_policy_from_path(Some(&cfg), Some("ops-widen"))
        .unwrap_err()
        .contains("cannot widen"));
    assert!(load_role_tool_policy_from_path(Some(&cfg), Some("ops/escalator"))
        .unwrap_err()
        .contains("cannot widen"));
    assert!(load_role_tool_policy_from_path(Some(&cfg), Some("cyc-a"))
        .unwrap_err()
        .contains("cycle"));

    // Legacy `[roles.<name>.tool_policy]` fallback works when non-conflicting.
    let leg = load_role_tool_policy_from_path(Some(&cfg), Some("legacy")).unwrap().unwrap();
    assert_eq!(leg.max_door, Some(DoorClass::Read));

    // Duplicate `[roles.foo]` + `[agents.foo]` fails loudly.
    let dup = dir.path().join("dup.toml");
    std::fs::write(&dup, "[roles.foo]\n[agents.foo]\n").unwrap();
    assert!(load_role_tool_policy_from_path(Some(&dup), Some("foo"))
        .unwrap_err()
        .contains("conflicting"));
}

#[test]
fn default_defer_tools_filters_visible_keeps_authorized_and_honors_override() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("defer.toml");
    std::fs::write(
        &cfg,
        r#"
[roles.custom]
[roles.custom.tool_policy]
defer_tools = ["cron_*"]

[roles.unfiltered]
[roles.unfiltered.tool_policy]
defer_tools = []
"#,
    )
    .unwrap();
    let custom_raw = load_role_tool_policy_from_path(Some(&cfg), Some("custom")).unwrap().unwrap();
    let custom_pol = ToolPolicy::resolve_for_role(Some("custom"), Some(&custom_raw), false);
    assert_eq!(custom_pol.defer_tools, Some(vec!["cron_*".to_string()]));

    let unfilt_raw =
        load_role_tool_policy_from_path(Some(&cfg), Some("unfiltered")).unwrap().unwrap();
    let unfilt_pol = ToolPolicy::resolve_for_role(Some("unfiltered"), Some(&unfilt_raw), false);
    assert_eq!(unfilt_pol.defer_tools, Some(Vec::new()));

    let mut doors = BTreeMap::new();
    for name in [
        "tool_search",
        "tool_execute",
        "read_file",
        "cron_trigger_list",
        "mcp_call",
        "fs_watch",
        "task_update",
        "return_output",
    ] {
        doors.insert(name.to_string(), DoorClass::Read);
    }
    let state = State::default();

    // Default (`defer_tools: None`) defers secondary tools whenever codemode is present,
    // while keeping authorization unrestricted (`filter_tool_names_with_doors` -> `None`).
    let default_pol = ToolPolicy::default();
    assert!(default_pol.filter_tool_names_with_doors(&state, &doors).is_none());
    let vis = default_pol.filter_visible_tool_names_with_doors(&state, &doors).unwrap();
    assert!(!vis.contains(&"cron_trigger_list".to_string()));
    assert!(!vis.contains(&"mcp_call".to_string()));
    assert!(!vis.contains(&"fs_watch".to_string()));
    assert!(vis.contains(&"tool_search".to_string()));
    assert!(vis.contains(&"tool_execute".to_string()));
    assert!(vis.contains(&"read_file".to_string()));
    assert!(vis.contains(&"task_update".to_string()));
    assert!(vis.contains(&"return_output".to_string()));

    // Without codemode (`tool_search` / `tool_execute`), `defer_tools` (both None and Some)
    // is a no-op so sessions without `tool_search` never strand authorized tools!
    let mut no_cm_doors = doors.clone();
    no_cm_doors.remove("tool_search");
    no_cm_doors.remove("tool_execute");
    assert!(default_pol.filter_visible_tool_names_with_doors(&state, &no_cm_doors).is_none());
    let explicit_pol = ToolPolicy::default().with_defer_tools(["cron_*"]);
    assert!(explicit_pol.filter_visible_tool_names_with_doors(&state, &no_cm_doors).is_none());

    // Explicit `defer_tools = []` clears all default deferrals even with codemode active.
    assert!(unfilt_pol.filter_visible_tool_names_with_doors(&state, &doors).is_none());
    let unfilt_allow = unfilt_pol.clone().allow(["cron_trigger_list", "read_file"]);
    let over_vis = unfilt_allow.filter_visible_tool_names_with_doors(&state, &doors).unwrap();
    assert!(over_vis.contains(&"cron_trigger_list".to_string()));
    assert!(over_vis.contains(&"read_file".to_string()));
}
