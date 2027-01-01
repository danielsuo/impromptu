//! Pure, Store-free `Protocol::bind` / `Protocol::on` state-machine and
//! manifest parity tests for `packages/permissions` (`permissions@1`).

#![forbid(unsafe_code)]

use impromptu_core::pkg::{validate_package_manifest, PackageManifest, TrustRing};
use impromptu_core::plugin::manifest::PluginManifest;
use impromptu_core::protocol::{Action, Event, Protocol, MAX_PROTOCOL_BODY_BYTES};
use impromptu_core::tool::DoorClass;
use impromptu_core::types::AgentId;
use impromptu_permissions::policy::{
    ActionMatcher, PermissionRule, RuleEffect, RuleLifetime, ScopeMatcher, PERMISSION_RULES_NODE_ID,
};
use impromptu_permissions::protocol::{
    PermissionsProtocol, ACTION_DECISION_EXPIRED, ACTION_DECISION_OPEN, ACTION_DENIED,
    ACTION_GRANTED, ACTION_GRANTS_INVALIDATED, ACTION_RESUME, ACTION_RULE_PERSIST, ACTION_SUSPEND,
    EVENT_DECISION_ANSWERED, EVENT_PERMISSION_REQUESTED, EVENT_PERMISSION_RULE_REVOKED,
    PROTOCOL_MD, PROTOCOL_NAMESPACE, TOOL_PERMISSIONS_CHECK, TOOL_PERMISSIONS_LIST,
    TOOL_PERMISSIONS_REVOKE, TOOL_PERMISSIONS_SANDBOX_STATUS, TOPIC_DECISIONS, TOPIC_GRANTS,
    TOPIC_RULES,
};
use impromptu_permissions::PERMISSIONS_PLUGIN_TOML;
use serde_json::{json, Value};
use std::collections::BTreeSet;

const PACKAGE_TOML: &str = include_str!("../package.toml");
const PLUGIN_TOML: &str = include_str!("../plugin.toml");
const UI_PLUGIN_TOML: &str = include_str!("../ui/plugin.toml");
const RAW_PROTOCOL_MD: &str = include_str!("../protocol/PROTOCOL.md");
const NOW_MS: i64 = 1_700_000_000_000;

fn mk_event(kind: &str, sender: Option<&str>, seq: u64, payload: Value) -> Event {
    Event {
        topic: "permissions.in".to_string(),
        kind: kind.to_string(),
        seq,
        sender: sender.map(str::to_string),
        payload,
    }
}

fn mk_rule(effect: RuleEffect, when: RuleLifetime, created_by: &str) -> PermissionRule {
    PermissionRule {
        id: "rule-1".to_string(),
        effect,
        what: vec![ActionMatcher::Class(DoorClass::TwoWay)],
        where_scopes: vec![ScopeMatcher::PathPrefix("/tmp/repo".to_string())],
        when,
        created_at_ms: NOW_MS,
        created_by: created_by.to_string(),
    }
}

fn key_set(val: Option<&Value>) -> BTreeSet<String> {
    val.and_then(Value::as_object)
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default()
}

fn str_set(val: Option<&Value>) -> BTreeSet<String> {
    val.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn bind_pins_protocol_md_and_matches_package_and_plugin_manifests() {
    assert_eq!(PERMISSIONS_PLUGIN_TOML, PLUGIN_TOML);
    assert_eq!(PROTOCOL_MD, RAW_PROTOCOL_MD);
    assert!(
        !PROTOCOL_MD.is_empty() && PROTOCOL_MD.len() <= MAX_PROTOCOL_BODY_BYTES,
        "PROTOCOL.md must be non-empty and <= {MAX_PROTOCOL_BODY_BYTES} bytes"
    );

    let pkg: PackageManifest = toml::from_str(PACKAGE_TOML).expect("parse package.toml");
    validate_package_manifest(&pkg, TrustRing::Ring1a, &["automations", "cos"], false)
        .expect("validate package.toml");
    assert_eq!(pkg.name, PROTOCOL_NAMESPACE);
    assert_eq!(pkg.namespace, PROTOCOL_NAMESPACE);

    let manifest: PluginManifest = toml::from_str(PLUGIN_TOML).expect("parse plugin.toml");
    assert_eq!(manifest.name.as_deref(), Some(PROTOCOL_NAMESPACE));
    assert!(manifest.cmd.is_none(), "L1 permissions substrate has no OOP cmd");

    let ui_manifest: PluginManifest = toml::from_str(UI_PLUGIN_TOML).expect("parse ui/plugin.toml");
    assert_eq!(ui_manifest.name.as_deref(), Some(PROTOCOL_NAMESPACE));
    assert!(ui_manifest.cmd.is_none(), "[slots.ui] sub-manifest must omit cmd");
    assert!(ui_manifest.tools.is_empty(), "[slots.ui] sub-manifest must omit tools");
    let root_toml: toml::Value = toml::from_str(PLUGIN_TOML).expect("parse plugin.toml value");
    let ui_toml: toml::Value = toml::from_str(UI_PLUGIN_TOML).expect("parse ui/plugin.toml value");
    assert_eq!(root_toml.get("ui"), ui_toml.get("ui"), "ui/plugin.toml [ui] must mirror plugin.toml [ui]");

    let proto = PermissionsProtocol::default();
    let binding = proto.bind();
    assert_eq!(binding.agent_id.as_str(), PROTOCOL_NAMESPACE);
    assert_eq!(binding.pinned_instructions, PROTOCOL_MD);

    let expected_names = [
        TOOL_PERMISSIONS_LIST,
        TOOL_PERMISSIONS_CHECK,
        TOOL_PERMISSIONS_REVOKE,
        TOOL_PERMISSIONS_SANDBOX_STATUS,
    ];
    let bound_names: Vec<&str> = binding.tools.iter().map(|t| t.name.as_str()).collect();
    let manifest_names: Vec<&str> = manifest.tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(bound_names, expected_names);
    assert_eq!(manifest_names, expected_names);
    assert_eq!(manifest.groups.len(), 1);
    assert_eq!(
        manifest.groups[0]
            .tools
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        expected_names
    );

    for (spec, decl) in binding.tools.iter().zip(manifest.tools.iter()) {
        assert_eq!(spec.name, decl.name);
        assert_eq!(spec.description, decl.description);
        assert_eq!(
            serde_json::to_value(spec.door).unwrap(),
            serde_json::to_value(&decl.door).unwrap(),
            "door mismatch for {}",
            spec.name
        );
        assert_eq!(
            key_set(spec.parameters.get("properties")),
            key_set(decl.parameters.get("properties")),
            "properties mismatch for {}",
            spec.name
        );
        assert_eq!(
            str_set(spec.parameters.get("required")),
            str_set(decl.parameters.get("required")),
            "required mismatch for {}",
            spec.name
        );
    }

    let custom = PermissionsProtocol::new(AgentId::new("perm_worker").unwrap());
    assert_eq!(custom.bind().agent_id.as_str(), "perm_worker");
}

#[test]
fn permission_requested_enforces_sender_authority_and_rejects_spoofing() {
    let proto = PermissionsProtocol::default();
    let payload = json!({
        "request_id": "req-auth",
        "requester": "target",
        "session_id": "sess-1",
        "tool_name": "run_shell_command",
        "door": "two_way",
        "command": "cargo test",
    });

    // Matching `agent:<requester>` and canonical host/broker `store` principal are accepted.
    for allowed in ["agent:target", "  agent:target  ", "store", " store "] {
        let actions = proto.on(&mk_event(
            EVENT_PERMISSION_REQUESTED,
            Some(allowed),
            10,
            payload.clone(),
        ));
        assert_eq!(actions.len(), 2, "expected sender {allowed:?} to be authorized");
        assert!(matches!(&actions[1], Action::Send { to, kind, .. } if to.as_str() == "target" && kind == ACTION_SUSPEND));
    }

    // Missing, peer-agent, human, malformed, and uncanonical senders fail closed.
    for rejected in [
        None,
        Some(""),
        Some("   "),
        Some("agent:other"),
        Some("agent:TARGET"),
        Some("agent:target:extra"),
        Some("agent: target"),
        Some("agent:store"),
        Some("target"),
        Some("human:alice"),
        Some("human:target"),
        Some("host"),
        Some("broker"),
        Some("swarm:target"),
        Some("STORE"),
    ] {
        let actions = proto.on(&mk_event(
            EVENT_PERMISSION_REQUESTED,
            rejected,
            11,
            payload.clone(),
        ));
        assert!(
            actions.is_empty(),
            "unauthorized sender {rejected:?} must not emit decision_open or suspend: {actions:?}"
        );
    }
}

#[test]
fn permission_requested_opens_decision_card_suspends_and_schedules_expiry() {
    let proto = PermissionsProtocol::default();
    let ev = mk_event(
        EVENT_PERMISSION_REQUESTED,
        Some("agent:worker1"),
        7,
        json!({
            "request_id": "req-1",
            "requester": "worker1",
            "session_id": "sess-1",
            "tool_name": "run_shell_command",
            "door": "two_way",
            "command": "cargo test",
            "workspace_root": "/tmp/repo",
            "channel": "main",
            "thread_id": "th-1",
            "reason": "run unit tests",
        }),
    );
    let actions = proto.on(&ev);
    assert_eq!(actions.len(), 2);
    match &actions[0] {
        Action::Emit {
            topic,
            kind,
            payload,
        } => {
            assert_eq!(topic, TOPIC_DECISIONS);
            assert_eq!(kind, ACTION_DECISION_OPEN);
            assert_eq!(payload["request_id"], "req-1");
            assert_eq!(payload["requester"], "worker1");
            assert_eq!(payload["command"], "cargo test");
            assert_eq!(payload["source_seq"], 7);
        }
        other => panic!("expected decision_open Emit, got {other:?}"),
    }
    match &actions[1] {
        Action::Send { to, kind, payload } => {
            assert_eq!(to.as_str(), "worker1");
            assert_eq!(kind, ACTION_SUSPEND);
            assert_eq!(payload["request_id"], "req-1");
            assert_eq!(payload["session_id"], "sess-1");
        }
        other => panic!("expected suspend Send, got {other:?}"),
    }

    // With positive expires_at_ms, appends a durable Schedule timer.
    let ev_exp = mk_event(
        EVENT_PERMISSION_REQUESTED,
        Some("agent:worker1"),
        8,
        json!({
            "request_id": "req-2",
            "requester": "worker1",
            "session_id": "sess-1",
            "tool_name": "bash",
            "door": "one_way",
            "expires_at_ms": NOW_MS + 60_000,
        }),
    );
    let exp_actions = proto.on(&ev_exp);
    assert_eq!(exp_actions.len(), 3);
    match &exp_actions[2] {
        Action::Schedule {
            timer_id,
            at_ms,
            topic,
            payload,
        } => {
            assert_eq!(timer_id, "permissions:expire:req-2");
            assert_eq!(*at_ms, NOW_MS + 60_000);
            assert_eq!(topic, TOPIC_DECISIONS);
            assert_eq!(payload["kind"], ACTION_DECISION_EXPIRED);
        }
        other => panic!("expected Schedule, got {other:?}"),
    }
}

#[test]
fn decision_answered_persists_only_non_once_rules_grants_or_denies_and_resumes() {
    let proto = PermissionsProtocol::default();

    // Ephemeral `Once` allow does NOT emit rule_persist.
    let once_rule = mk_rule(RuleEffect::Allow, RuleLifetime::Once, "human:alice");
    let once_actions = proto.on(&mk_event(
        EVENT_DECISION_ANSWERED,
        Some("human:alice"),
        10,
        json!({
            "request_id": "req-1",
            "requester": "worker1",
            "session_id": "sess-1",
            "decision": "allow",
            "decided_by": "human:alice",
            "rule": once_rule,
        }),
    ));
    assert_eq!(once_actions.len(), 2);
    assert!(matches!(
        &once_actions[0],
        Action::Emit { topic, kind, payload }
            if topic == TOPIC_GRANTS
                && kind == ACTION_GRANTED
                && payload["rule_id"].is_null()
                && payload["when"] == json!({"kind": "once"})
    ));
    assert!(matches!(
        &once_actions[1],
        Action::Send { to, kind, payload }
            if to.as_str() == "worker1"
                && kind == ACTION_RESUME
                && payload["decision"] == "allow"
    ));

    // Durable Session / Until / Always rules emit rule_persist -> granted -> resume.
    for when in [
        RuleLifetime::Session("sess-1".into()),
        RuleLifetime::Until(NOW_MS + 3_600_000),
        RuleLifetime::Always,
    ] {
        let rule = mk_rule(RuleEffect::Allow, when, "human:alice");
        let actions = proto.on(&mk_event(
            EVENT_DECISION_ANSWERED,
            Some("human:alice"),
            11,
            json!({
                "request_id": "req-1",
                "requester": "worker1",
                "session_id": "sess-1",
                "decision": "allow",
                "rule": rule,
                "now_ms": NOW_MS,
            }),
        ));
        assert_eq!(actions.len(), 3);
        assert!(matches!(
            &actions[0],
            Action::Emit { topic, kind, payload }
                if topic == TOPIC_RULES
                    && kind == ACTION_RULE_PERSIST
                    && payload["node_id"] == PERMISSION_RULES_NODE_ID
                    && payload["rule"]["id"] == "rule-1"
                    && payload["decided_by"] == "human:alice"
        ));
        assert!(matches!(
            &actions[1],
            Action::Emit { topic, kind, payload }
                if topic == TOPIC_GRANTS
                    && kind == ACTION_GRANTED
                    && payload["rule_id"] == "rule-1"
        ));
        assert!(matches!(
            &actions[2],
            Action::Send { to, kind, payload }
                if to.as_str() == "worker1"
                    && kind == ACTION_RESUME
                    && payload["rule_id"] == "rule-1"
        ));
    }

    // Deny with durable Deny rule persists rule, emits denied, and resumes requester.
    let deny_rule = mk_rule(RuleEffect::Deny, RuleLifetime::Always, "human:alice");
    let deny_actions = proto.on(&mk_event(
        EVENT_DECISION_ANSWERED,
        Some("human:alice"),
        12,
        json!({
            "request_id": "req-2",
            "requester": "worker1",
            "session_id": "sess-1",
            "decision": "deny",
            "rule": deny_rule,
            "reason": "blocked by owner",
        }),
    ));
    assert_eq!(deny_actions.len(), 3);
    assert!(matches!(
        &deny_actions[0],
        Action::Emit { kind, .. } if kind == ACTION_RULE_PERSIST
    ));
    assert!(matches!(
        &deny_actions[1],
        Action::Emit { kind, payload, .. }
            if kind == ACTION_DENIED && payload["reason"] == "blocked by owner"
    ));
    assert!(matches!(
        &deny_actions[2],
        Action::Send { kind, payload, .. }
            if kind == ACTION_RESUME && payload["decision"] == "deny"
    ));
}

#[test]
fn rule_revoked_invalidates_session_grants_and_dedupes_affected_agents() {
    let proto = PermissionsProtocol::default();
    let actions = proto.on(&mk_event(
        EVENT_PERMISSION_RULE_REVOKED,
        Some("human:alice"),
        20,
        json!({
            "rule_id": "rule-1",
            "session_id": "sess-1",
            "affected_agents": ["worker1", "worker2", "worker1"],
            "revoked_by": "human:alice",
            "reason": "no longer needed",
        }),
    ));
    assert_eq!(actions.len(), 3);
    assert!(matches!(
        &actions[0],
        Action::Emit { topic, kind, payload }
            if topic == TOPIC_GRANTS
                && kind == ACTION_GRANTS_INVALIDATED
                && payload["rule_id"] == "rule-1"
                && payload["session_id"] == "sess-1"
                && payload["revoked_by"] == "human:alice"
    ));
    let targets: Vec<&str> = actions[1..]
        .iter()
        .map(|a| match a {
            Action::Send { to, kind, .. } => {
                assert_eq!(kind, ACTION_GRANTS_INVALIDATED);
                to.as_str()
            }
            other => panic!("expected Send, got {other:?}"),
        })
        .collect();
    assert_eq!(targets, vec!["worker1", "worker2"]);
}

#[test]
fn invalid_and_unauthorized_events_fail_closed_with_no_actions() {
    let proto = PermissionsProtocol::default();
    let allow_rule = mk_rule(RuleEffect::Allow, RuleLifetime::Always, "human:alice");
    let deny_rule = mk_rule(RuleEffect::Deny, RuleLifetime::Always, "human:alice");
    let expired_rule = mk_rule(RuleEffect::Allow, RuleLifetime::Until(NOW_MS), "human:alice");
    let mut bad_once = mk_rule(RuleEffect::Allow, RuleLifetime::Once, "human:alice");
    bad_once.where_scopes = vec![ScopeMatcher::PathPrefix("/".into())];
    let too_many_agents: Vec<String> = (0..129).map(|i| format!("w{i}")).collect();

    let bad_events = vec![
        // Unknown event kind.
        mk_event("permission.unknown", Some("human:alice"), 1, json!({})),
        // Unknown field on permission.requested.
        mk_event(
            EVENT_PERMISSION_REQUESTED,
            Some("agent:w1"),
            1,
            json!({
                "request_id": "r1", "requester": "w1", "session_id": "s1",
                "tool_name": "bash", "door": "read", "extra": true,
            }),
        ),
        // Invalid AgentId containing colon.
        mk_event(
            EVENT_PERMISSION_REQUESTED,
            Some("agent:w1"),
            1,
            json!({
                "request_id": "r1", "requester": "agent:w1", "session_id": "s1",
                "tool_name": "bash", "door": "read",
            }),
        ),
        // Control char in request_id / non-positive expires_at_ms.
        mk_event(
            EVENT_PERMISSION_REQUESTED,
            Some("agent:w1"),
            1,
            json!({
                "request_id": "r1\n", "requester": "w1", "session_id": "s1",
                "tool_name": "bash", "door": "read",
            }),
        ),
        mk_event(
            EVENT_PERMISSION_REQUESTED,
            Some("agent:w1"),
            1,
            json!({
                "request_id": "r1", "requester": "w1", "session_id": "s1",
                "tool_name": "bash", "door": "read", "expires_at_ms": 0,
            }),
        ),
        // Missing / non-human sender on decision.answered.
        mk_event(
            EVENT_DECISION_ANSWERED,
            None,
            1,
            json!({"request_id": "r1", "requester": "w1", "session_id": "s1", "decision": "allow"}),
        ),
        mk_event(
            EVENT_DECISION_ANSWERED,
            Some("agent:lead"),
            1,
            json!({"request_id": "r1", "requester": "w1", "session_id": "s1", "decision": "allow"}),
        ),
        // Spoofed decided_by / rule.created_by mismatch.
        mk_event(
            EVENT_DECISION_ANSWERED,
            Some("human:bob"),
            1,
            json!({
                "request_id": "r1", "requester": "w1", "session_id": "s1",
                "decision": "allow", "decided_by": "human:alice",
            }),
        ),
        mk_event(
            EVENT_DECISION_ANSWERED,
            Some("human:bob"),
            1,
            json!({
                "request_id": "r1", "requester": "w1", "session_id": "s1",
                "decision": "allow", "rule": allow_rule,
            }),
        ),
        // Contradictory rule effect vs decision.
        mk_event(
            EVENT_DECISION_ANSWERED,
            Some("human:alice"),
            1,
            json!({
                "request_id": "r1", "requester": "w1", "session_id": "s1",
                "decision": "allow", "rule": deny_rule,
            }),
        ),
        // Expired Until rule & invalid Once rule scope.
        mk_event(
            EVENT_DECISION_ANSWERED,
            Some("human:alice"),
            1,
            json!({
                "request_id": "r1", "requester": "w1", "session_id": "s1",
                "decision": "allow", "rule": expired_rule, "now_ms": NOW_MS,
            }),
        ),
        mk_event(
            EVENT_DECISION_ANSWERED,
            Some("human:alice"),
            1,
            json!({
                "request_id": "r1", "requester": "w1", "session_id": "s1",
                "decision": "allow", "rule": bad_once,
            }),
        ),
        // Unauthorized / malformed rule_revoked.
        mk_event(
            EVENT_PERMISSION_RULE_REVOKED,
            Some("agent:w1"),
            1,
            json!({"rule_id": "rule-1"}),
        ),
        mk_event(
            EVENT_PERMISSION_RULE_REVOKED,
            Some("human:bob"),
            1,
            json!({"rule_id": "rule-1", "revoked_by": "human:alice"}),
        ),
        mk_event(
            EVENT_PERMISSION_RULE_REVOKED,
            Some("human:alice"),
            1,
            json!({"rule_id": "bad/rule id"}),
        ),
        mk_event(
            EVENT_PERMISSION_RULE_REVOKED,
            Some("human:alice"),
            1,
            json!({"rule_id": "rule-1", "affected_agents": too_many_agents}),
        ),
    ];

    for (idx, ev) in bad_events.iter().enumerate() {
        let actions = proto.on(ev);
        assert!(
            actions.is_empty(),
            "case {idx} ({}) must fail closed, got {actions:?}",
            ev.kind
        );
    }
}
