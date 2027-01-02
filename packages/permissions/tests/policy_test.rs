//! Integration tests for `impromptu_permissions::policy` and
//! `impromptu_permissions::sandbox_profile_for_rule`.

#![forbid(unsafe_code)]

use impromptu_core::state::{Caller, CommitError, CommitOp, OMITTED_ACTOR};
use impromptu_core::tool::DoorClass;
use impromptu_permissions::policy::{
    classify_shell_permission, effective_permission_class, evaluate_permission_rules,
    is_known_shell_tool_name, is_permission_rules_node_id, is_provably_read_only_shell_command,
    is_workspace_scoped_non_destructive_shell_command, load_permission_rules,
    revoke_permission_rule, save_permission_rule, set_default_permission_policy, ActionMatcher,
    AgentPermissionPolicy, PermissionRule, PermissionRuleMatch, PermissionRuleRequest,
    PermissionRulesDoc, RuleEffect, RuleLifetime, ScopeMatcher, ShellInvocation,
    ShellPermissionMatch, KNOWN_SHELL_TOOL_NAMES, PERMISSION_RULES_KIND_TAG,
    PERMISSION_RULES_NODE_ID, PERMISSION_RULES_SCHEMA_VERSION, PERMISSION_RULES_TAG,
};
use impromptu_permissions::sandbox::{sensitive_home_denylist, SandboxProfile};
use impromptu_permissions::{sandbox_profile_for_rule, EvalContext};
use impromptu_store::{host_protected_writes_rules, in_memory_store, ProtectedWrites};
use serde_json::json;
use std::path::{Path, PathBuf};

const NOW_MS: i64 = 1_700_000_000_000;

fn mk_rule(
    id: &str,
    effect: RuleEffect,
    what: Vec<ActionMatcher>,
    where_scopes: Vec<ScopeMatcher>,
    when: RuleLifetime,
) -> PermissionRule {
    PermissionRule {
        id: id.to_string(),
        effect,
        what,
        where_scopes,
        when,
        created_at_ms: NOW_MS,
        created_by: "human:owner".to_string(),
    }
}

fn shell_match(cmd: &str, cwd: Option<&str>) -> ShellPermissionMatch {
    ShellPermissionMatch::Shell(ShellInvocation {
        command: cmd.to_string(),
        cwd: cwd.map(str::to_string),
    })
}

#[test]
fn widened_read_only_classifier_and_adversarial_rejections() {
    for safe in [
        "ls -la",
        "find . -name '*.rs' 2>/dev/null",
        "find src -maxdepth 2 -type f 2>/dev/null | sort | uniq",
        "grep -rn TODO src 2>&1 | head -n 20",
        "cat Cargo.toml | cut -d= -f1 | sort",
        "git status --short",
    ] {
        assert!(
            is_provably_read_only_shell_command(safe),
            "expected provably read-only: {safe}"
        );
    }

    for hostile in [
        "find . -exec rm -rf {} +",
        "find . -delete",
        "find . -fprint /tmp/out",
        "sort -o /tmp/out input.txt",
        "uniq in.txt out.txt",
        "ls > /tmp/out",
        "ls 2>/tmp/err",
        "ls 2>&1",
        "ls $(touch /tmp/pwn)",
        "ls `id`",
        "cat a | sh",
        "cat a | tee /tmp/out",
        "python3 -c 'print(1)'",
        "rm -rf /tmp/x",
        "git push origin main",
    ] {
        assert!(
            !is_provably_read_only_shell_command(hostile),
            "expected rejection: {hostile}"
        );
    }

    // Known shell tool names & fail-closed classification.
    assert!(KNOWN_SHELL_TOOL_NAMES.len() >= 16);
    for name in KNOWN_SHELL_TOOL_NAMES {
        assert!(is_known_shell_tool_name(name));
        assert!(is_known_shell_tool_name(&format!("  {}  ", name.to_ascii_uppercase())));
    }
    assert!(!is_known_shell_tool_name("read_file"));
    assert_eq!(
        classify_shell_permission("bash", None, &json!({"command": "ls", "env": {"A": "1"}})),
        ShellPermissionMatch::ShellUnparseable
    );
    assert_eq!(
        classify_shell_permission("bash", Some("mcp:fs"), &json!({"command": "ls"})),
        ShellPermissionMatch::ShellUnparseable
    );
    let ws = Path::new("/tmp/repo");
    assert!(is_workspace_scoped_non_destructive_shell_command(
        "cargo test -p impromptu_permissions",
        None,
        ws,
    ));
    assert!(!is_workspace_scoped_non_destructive_shell_command(
        "touch ../escape.txt",
        None,
        ws,
    ));
    assert_eq!(
        effective_permission_class(
            DoorClass::Read,
            &ShellPermissionMatch::ShellUnparseable,
            Some(ws),
        ),
        DoorClass::OneWay
    );
}

#[test]
fn deny_beats_allow_and_turbo_and_lifetimes_are_strict() {
    assert_eq!(AgentPermissionPolicy::default(), AgentPermissionPolicy::AutoAllowReadOnly);
    assert_eq!(AgentPermissionPolicy::AutoAllowAll.as_str(), "auto_allow_all");
    assert_eq!(
        AgentPermissionPolicy::AutoAllowAll.decided_by(),
        "policy:auto_allow_all"
    );
    assert_eq!(
        serde_json::from_value::<AgentPermissionPolicy>(json!("auto_allow_all")).unwrap(),
        AgentPermissionPolicy::AutoAllowAll
    );

    let ws = Path::new("/tmp/repo");
    let rules = vec![
        mk_rule(
            "allow-turbo",
            RuleEffect::Allow,
            vec![ActionMatcher::Any],
            vec![],
            RuleLifetime::Always,
        ),
        mk_rule(
            "deny-push",
            RuleEffect::Deny,
            vec![ActionMatcher::ShellPrefix("git push".into())],
            vec![ScopeMatcher::Workspace("/tmp/repo".into())],
            RuleLifetime::Always,
        ),
    ];
    let push = shell_match("git push origin main", None);
    let req = PermissionRuleRequest {
        tool_name: "bash",
        door: DoorClass::OneWay,
        shell: &push,
        session_id: "s1",
        workspace_root: Some(ws),
        channel: Some("#main"),
        thread_id: Some("node:t1"),
        now_ms: NOW_MS,
    };
    assert_eq!(
        evaluate_permission_rules(&rules, &req),
        Some(PermissionRuleMatch {
            rule_id: "deny-push".into(),
            effect: RuleEffect::Deny,
        })
    );

    // Expired `Until` and ephemeral `Once` never match as stored rules.
    let expired = mk_rule(
        "r-exp",
        RuleEffect::Allow,
        vec![ActionMatcher::Class(DoorClass::Read)],
        vec![],
        RuleLifetime::Until(NOW_MS),
    );
    let once = mk_rule(
        "r-once",
        RuleEffect::Allow,
        vec![ActionMatcher::Class(DoorClass::Read)],
        vec![],
        RuleLifetime::Once,
    );
    assert!(once.validate_shape().is_ok());
    assert!(once.validate_persisted().is_err());
    let ls = shell_match("ls", None);
    let ls_req = PermissionRuleRequest {
        tool_name: "bash",
        door: DoorClass::Read,
        shell: &ls,
        session_id: "s1",
        workspace_root: Some(ws),
        channel: None,
        thread_id: None,
        now_ms: NOW_MS,
    };
    assert_eq!(evaluate_permission_rules(&[expired, once], &ls_req), None);

    // Opaque / chained shell command never matches `ShellPrefix` Allow.
    let prefix_allow = mk_rule(
        "r-cargo",
        RuleEffect::Allow,
        vec![ActionMatcher::ShellPrefix("cargo".into())],
        vec![],
        RuleLifetime::Session("s1".into()),
    );
    let chained = shell_match("cargo test && rm -rf /tmp/x", None);
    assert_eq!(
        evaluate_permission_rules(
            &[prefix_allow],
            &PermissionRuleRequest {
                shell: &chained,
                door: DoorClass::Read,
                ..ls_req
            },
        ),
        None
    );
}

#[test]
fn store_persistence_enforces_human_only_rbac_and_provenance() {
    let make_store = || {
        in_memory_store()
            .with_protected_writes(ProtectedWrites::from(host_protected_writes_rules()))
    };
    let store = make_store();
    let human = Caller::human("owner").unwrap();
    let agent = Caller::agent("worker").unwrap();
    assert!(is_permission_rules_node_id(PERMISSION_RULES_NODE_ID));
    assert_eq!(load_permission_rules(&store).unwrap(), None);

    let rule = mk_rule(
        "r-read",
        RuleEffect::Allow,
        vec![ActionMatcher::Class(DoorClass::Read)],
        vec![ScopeMatcher::PathPrefix("/tmp/repo".into())],
        RuleLifetime::Always,
    );
    assert!(save_permission_rule(&store, &agent, rule.clone()).is_err());
    assert!(
        set_default_permission_policy(&store, &agent, Some(AgentPermissionPolicy::AutoAllowAll))
            .is_err()
    );

    let once = mk_rule("r-once", RuleEffect::Allow, vec![], vec![], RuleLifetime::Once);
    assert!(save_permission_rule(&store, &human, once).is_err());

    store.seed_owner(&human.principal).unwrap();
    save_permission_rule(&store, &human, rule.clone()).unwrap();
    set_default_permission_policy(&store, &human, Some(AgentPermissionPolicy::AutoAllowAll))
        .unwrap();
    let loaded = load_permission_rules(&store)
        .unwrap()
        .expect("saved rules doc");
    assert_eq!(loaded.default_policy, Some(AgentPermissionPolicy::AutoAllowAll));
    assert_eq!(loaded.rules, vec![rule]);

    assert!(revoke_permission_rule(&store, &agent, "r-read").is_err());
    let after_revoke = revoke_permission_rule(&store, &human, "r-read").unwrap();
    assert!(after_revoke.rules.is_empty());

    let evil_body = serde_json::to_value(PermissionRulesDoc {
        schema_version: PERMISSION_RULES_SCHEMA_VERSION,
        default_policy: Some(AgentPermissionPolicy::AutoAllowAll),
        rules: vec![],
    })
    .unwrap();

    // Direct agent PatchNode on a human-owned rules node is caught by server-stamped
    // NodePut provenance and fails closed on read.
    store
        .commit_as(
            &agent,
            &[],
            &[CommitOp::PatchNode {
                id: PERMISSION_RULES_NODE_ID.to_string(),
                patch: evil_body.clone(),
                actor: OMITTED_ACTOR.into(),
            }],
        )
        .unwrap();
    assert!(
        load_permission_rules(&store).is_err(),
        "agent-patched NodePut must fail provenance verification"
    );

    // On a fresh bare store, agents cannot forge the protected tag or spoof a human owner,
    // and an untagged agent-owned squat fails provenance on read.
    let bare = make_store();
    let tagged_err = bare
        .commit_as(
            &agent,
            &[],
            &[CommitOp::PutNode {
                id: Some(PERMISSION_RULES_NODE_ID.to_string()),
                owner: agent.principal.clone(),
                tags: vec![
                    PERMISSION_RULES_KIND_TAG.to_string(),
                    PERMISSION_RULES_TAG.to_string(),
                ],
                body: evil_body.clone(),
            }],
        )
        .unwrap_err();
    assert!(
        matches!(tagged_err, CommitError::PermissionDenied(_)),
        "{tagged_err:?}"
    );
    let spoof_err = bare
        .commit_as(
            &agent,
            &[],
            &[CommitOp::PutNode {
                id: Some(PERMISSION_RULES_NODE_ID.to_string()),
                owner: human.principal.clone(),
                tags: vec![PERMISSION_RULES_KIND_TAG.to_string()],
                body: evil_body.clone(),
            }],
        )
        .unwrap_err();
    assert!(
        matches!(spoof_err, CommitError::PermissionDenied(_)),
        "{spoof_err:?}"
    );
    bare.commit_as(
        &agent,
        &[],
        &[CommitOp::PutNode {
            id: Some(PERMISSION_RULES_NODE_ID.to_string()),
            owner: agent.principal.clone(),
            tags: vec![PERMISSION_RULES_KIND_TAG.to_string()],
            body: evil_body,
        }],
    )
    .unwrap();
    assert!(
        load_permission_rules(&bare).is_err(),
        "untagged agent-owned squat must fail provenance verification"
    );
}

#[test]
fn sandbox_profile_for_rule_derives_tightest_fail_closed_profile() {
    let empty_ro = SandboxProfile::ReadOnly {
        allowed_read_roots: vec![],
        allow_network: false,
    };
    let default_deny = sensitive_home_denylist();

    // Deny rule always fails closed to empty offline ReadOnly.
    let deny = mk_rule("d1", RuleEffect::Deny, vec![ActionMatcher::Any], vec![], RuleLifetime::Always);
    assert_eq!(
        sandbox_profile_for_rule(
            &deny,
            &EvalContext {
                workspace_root: Some(PathBuf::from("/tmp/repo")),
                allow_network: true,
                ..Default::default()
            }
        ),
        empty_ro
    );

    // Read-only rule stays ReadOnly even when effective_class is OneWay.
    let ro_scoped = mk_rule(
        "ro1",
        RuleEffect::Allow,
        vec![ActionMatcher::Class(DoorClass::Read)],
        vec![ScopeMatcher::PathPrefix("/tmp/repo/./sub/".into())],
        RuleLifetime::Always,
    );
    assert_eq!(
        sandbox_profile_for_rule(
            &ro_scoped,
            &EvalContext {
                workspace_root: Some(PathBuf::from("/tmp/repo")),
                effective_class: Some(DoorClass::OneWay),
                allow_network: false,
                ..Default::default()
            }
        ),
        SandboxProfile::ReadOnly {
            allowed_read_roots: vec![PathBuf::from("/tmp/repo/sub")],
            allow_network: false,
        }
    );

    // Unscoped Read rule uses normalized workspace_root + cwd (deduped).
    let ro_unscoped = mk_rule(
        "ro2",
        RuleEffect::Allow,
        vec![ActionMatcher::Class(DoorClass::Read)],
        vec![ScopeMatcher::Channel("main".into())],
        RuleLifetime::Always,
    );
    assert_eq!(
        sandbox_profile_for_rule(
            &ro_unscoped,
            &EvalContext {
                workspace_root: Some(PathBuf::from("/tmp/repo")),
                cwd: Some(PathBuf::from("sub")),
                allow_network: true,
                ..Default::default()
            }
        ),
        SandboxProfile::ReadOnly {
            allowed_read_roots: vec![PathBuf::from("/tmp/repo"), PathBuf::from("/tmp/repo/sub")],
            allow_network: true,
        }
    );

    // Wildcard rule with AND'd PathPrefix scopes produces WriteScoped on the narrowest root.
    let rw_nested = mk_rule(
        "rw1",
        RuleEffect::Allow,
        vec![ActionMatcher::Any],
        vec![
            ScopeMatcher::Workspace("/tmp/repo".into()),
            ScopeMatcher::PathPrefix("/tmp/repo/pkg".into()),
        ],
        RuleLifetime::Always,
    );
    let mut expected_deny = default_deny.clone();
    expected_deny.push(PathBuf::from("/tmp/custom-secret"));
    assert_eq!(
        sandbox_profile_for_rule(
            &rw_nested,
            &EvalContext {
                workspace_root: Some(PathBuf::from("/tmp/repo")),
                extra_deny_read_paths: vec![
                    PathBuf::from("/tmp/custom-secret"),
                    PathBuf::from("/tmp/custom-secret"),
                ],
                ..Default::default()
            }
        ),
        SandboxProfile::WriteScoped {
            writable_roots: vec![PathBuf::from("/tmp/repo/pkg")],
            deny_read_paths: expected_deny,
            allow_network: false,
        }
    );

    // Mismatched Workspace scope, disjoint AND'd scopes, and root/relative scopes fail closed.
    assert_eq!(
        sandbox_profile_for_rule(
            &rw_nested,
            &EvalContext {
                workspace_root: Some(PathBuf::from("/tmp/other")),
                ..Default::default()
            }
        ),
        empty_ro
    );
    let disjoint = mk_rule(
        "rw-disjoint",
        RuleEffect::Allow,
        vec![ActionMatcher::Class(DoorClass::TwoWay)],
        vec![
            ScopeMatcher::PathPrefix("/tmp/a".into()),
            ScopeMatcher::PathPrefix("/tmp/b".into()),
        ],
        RuleLifetime::Always,
    );
    assert_eq!(sandbox_profile_for_rule(&disjoint, &EvalContext::default()), empty_ro);
    for bad in ["/", "/a/..", "relative/dir", ""] {
        let bad_rule = mk_rule(
            "rw-bad",
            RuleEffect::Allow,
            vec![ActionMatcher::Any],
            vec![ScopeMatcher::PathPrefix(bad.into())],
            RuleLifetime::Always,
        );
        assert_eq!(
            sandbox_profile_for_rule(&bad_rule, &EvalContext::default()),
            empty_ro,
            "bad scope {bad:?} must fail closed"
        );
    }

    // Unscoped TwoWay / ShellPrefix binds to workspace_root, or fails closed to offline ReadOnly.
    let cargo = mk_rule(
        "rw-cargo",
        RuleEffect::Allow,
        vec![ActionMatcher::ShellPrefix("cargo".into())],
        vec![],
        RuleLifetime::Always,
    );
    assert_eq!(
        sandbox_profile_for_rule(
            &cargo,
            &EvalContext {
                workspace_root: Some(PathBuf::from("/tmp/repo")),
                ..Default::default()
            }
        ),
        SandboxProfile::WriteScoped {
            writable_roots: vec![PathBuf::from("/tmp/repo")],
            deny_read_paths: default_deny,
            allow_network: false,
        }
    );
    assert_eq!(
        sandbox_profile_for_rule(
            &cargo,
            &EvalContext {
                cwd: Some(PathBuf::from("/tmp/cwd")),
                allow_network: true,
                ..Default::default()
            }
        ),
        SandboxProfile::ReadOnly {
            allowed_read_roots: vec![PathBuf::from("/tmp/cwd")],
            allow_network: false,
        }
    );

    // Unscoped Turbo (empty `what` or `Any`) returns Unsandboxed unless narrowed by effective_class.
    let turbo = mk_rule("turbo", RuleEffect::Allow, vec![], vec![], RuleLifetime::Always);
    assert_eq!(
        sandbox_profile_for_rule(&turbo, &EvalContext::default()),
        SandboxProfile::Unsandboxed
    );
    assert_eq!(
        sandbox_profile_for_rule(
            &turbo,
            &EvalContext {
                workspace_root: Some(PathBuf::from("/tmp/repo")),
                effective_class: Some(DoorClass::Read),
                ..Default::default()
            }
        ),
        SandboxProfile::ReadOnly {
            allowed_read_roots: vec![PathBuf::from("/tmp/repo")],
            allow_network: false,
        }
    );
}

#[test]
fn default_gated_tool_names_match_case_insensitively_and_exclude_mcp_coordination_tools() {
    use impromptu_permissions::policy::{
        is_default_gated_tool_name, is_known_shell_tool_name, KNOWN_DEFAULT_GATED_TOOL_NAMES,
    };
    for name in KNOWN_DEFAULT_GATED_TOOL_NAMES {
        assert_eq!(*name, name.to_ascii_lowercase(), "entry must be lowercase: {name}");
        assert!(is_default_gated_tool_name(name));
        assert!(!is_known_shell_tool_name(name), "must stay disjoint from shell tools: {name}");
    }
    for mixed in ["Edit", " MultiEdit ", "Write", "NotebookEdit", "CronDelete", "file_change", "permissions", "acp_tool", "ask_fg_permission"] {
        assert!(is_default_gated_tool_name(mixed), "expected gated: {mixed}");
    }
    for allowed in ["store_reply", "store_conversation", "set_waiting_on", "task_create", "task_update", "cron_trigger_delete", "Read", "Bash", ""] {
        assert!(!is_default_gated_tool_name(allowed), "must not be default-gated: {allowed}");
    }
}
