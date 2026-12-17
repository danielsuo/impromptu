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
