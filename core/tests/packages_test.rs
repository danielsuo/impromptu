//! Shared behavioral tests for `core/{types,state,agent,protocol,tool,pkg}` (`W2.1`–`W2.5` & `A0`).

use impromptu_core::types::{
    is_uuid_v7, AgentId, IfcLabel, RecordClass, RejectionDisposition, TrustClass,
};
use schemars::schema_for;
use serde_json::json;
use std::collections::BTreeSet;

#[test]
fn a0_types_roundtrip_and_schemars_are_clean() {
    let agent = AgentId::new("worker42").expect("valid AgentId");
    assert_eq!(agent.qualified("swarm").unwrap(), "swarm:worker42");
    assert_eq!(agent.inbox_topic("swarm").unwrap(), "inbox:swarm:worker42");
    assert!(agent.qualified("bad:ns").is_err());

    let disp = RejectionDisposition::NeedsElicitation;
    assert_eq!(serde_json::to_value(disp).unwrap(), json!("needs_elicitation"));
    assert_eq!(
        serde_json::from_value::<RejectionDisposition>(json!("terminal_deny")).unwrap(),
        RejectionDisposition::TerminalDeny
    );

    let label = IfcLabel::new(
        TrustClass::ModelGenerated,
        BTreeSet::from(["comp:alpha".to_string()]),
        BTreeSet::from(["agent:a".to_string(), "agent:b".to_string()]),
    );
    let raw = serde_json::to_value(&label).unwrap();
    assert_eq!(serde_json::from_value::<IfcLabel>(raw).unwrap(), label);
    assert_eq!(
        serde_json::to_value(RecordClass::AttestedEvidence).unwrap(),
        json!("attested_evidence")
    );

    let schema = serde_json::to_value(schema_for!(IfcLabel)).unwrap();
    assert!(schema.get("properties").is_some());
}

#[test]
fn a0_ifc_lattice_prevents_laundering_and_caps_compartments() {
    let tainted = IfcLabel::new(
        TrustClass::UntrustedExternal,
        BTreeSet::from(["comp:eval-1".to_string()]),
        BTreeSet::from(["agent:a".to_string()]),
    );
    let clean = IfcLabel::workspace_wide(TrustClass::TrustedSystem);
    let out = clean
        .try_join(&tainted, IfcLabel::MAX_ROSETTA_COMPARTMENTS, false)
        .unwrap();
    assert_eq!(out.trust_class, TrustClass::UntrustedExternal);
    assert!(out.trust_class.is_tainted());
    assert_eq!(out.compartments, tainted.compartments);
    assert_eq!(out.audience, tainted.audience);

    let mut too_many = BTreeSet::new();
    for idx in 0..=IfcLabel::MAX_ROSETTA_COMPARTMENTS {
        too_many.insert(format!("comp:{idx}"));
    }
    let over_cap = IfcLabel::new(TrustClass::InternalTool, too_many, BTreeSet::from(["*".into()]));
    assert!(over_cap
        .validate(IfcLabel::MAX_ROSETTA_COMPARTMENTS, false)
        .is_err());

    let mixed_wildcard = IfcLabel::new(
        TrustClass::InternalTool,
        BTreeSet::new(),
        BTreeSet::from(["*".into(), "agent:a".into()]),
    );
    assert!(mixed_wildcard
        .validate(IfcLabel::MAX_MOVE_COMPARTMENTS, false)
        .is_err());

    assert!(is_uuid_v7("0195a8f0-7c12-7000-8000-0123456789ab"));
    assert!(!is_uuid_v7("0195a8f0-7c12-4000-8000-0123456789ab"));
}

#[test]
fn w2_5b_parse_turn_store_partition_rejects_malformed_host_stores_entries() {
    use impromptu_core::tool::TrustedConfig;
    use serde_json::Value;

    let raw_scope = json!({ "origin_alias": "alpha", "origin_profile": "personal" });

    // Non-bool primary on target entry fails closed instead of falling back to first map key.
    let str_primary = json!({
        "alpha": { "primary": "false" },
        "beta": { "primary": false },
    });
    let err = TrustedConfig::parse_turn_store_partition(Some(&raw_scope), Some(&str_primary))
        .unwrap_err();
    assert_eq!(err, "permission denied: malformed trusted store entry");

    // Non-bool primary on sibling entry also fails closed.
    let sibling_bad_primary = json!({
        "alpha": { "primary": true },
        "beta": { "primary": 1 },
    });
    assert_eq!(
        TrustedConfig::parse_turn_store_partition(Some(&raw_scope), Some(&sibling_bad_primary))
            .unwrap_err(),
        "permission denied: malformed trusted store entry"
    );

    // Non-object entry in host_stores fails closed.
    let non_obj_entry = json!({
        "alpha": { "primary": true },
        "beta": "not-an-object",
    });
    assert_eq!(
        TrustedConfig::parse_turn_store_partition(Some(&raw_scope), Some(&non_obj_entry))
            .unwrap_err(),
        "permission denied: malformed trusted store entry"
    );

    // Null primary falls back to primary-slot check, and Null/None raw_scope returns Ok(None).
    let null_primary = json!({
        "alpha": { "primary": null, "profile": "personal" },
        "beta": { "primary": false },
    });
    let ok = TrustedConfig::parse_turn_store_partition(Some(&raw_scope), Some(&null_primary))
        .unwrap()
        .unwrap();
    assert_eq!(ok.1, TrustedConfig::TRUST_TIER_OWNER);
    assert_eq!(
        TrustedConfig::parse_turn_store_partition(None, Some(&non_obj_entry)).unwrap(),
        None
    );
    assert_eq!(
        TrustedConfig::parse_turn_store_partition(Some(&Value::Null), Some(&str_primary)).unwrap(),
        None
    );
}

#[test]
fn w2_5b_glob_match_supports_nested_braces_char_classes_and_trailing_globstar() {
    use impromptu_core::tool::glob_match;

    assert!(glob_match("{a,{b,c}}", "a"));
    assert!(glob_match("{a,{b,c}}", "b"));
    assert!(glob_match("{a,{b,c}}", "c"));
    assert!(!glob_match("{a,{b,c}}", "d"));

    assert!(glob_match("prefix/{{x,y},{z,w}}/end", "prefix/y/end"));
    assert!(glob_match("prefix/{{x,y},{z,w}}/end", "prefix/z/end"));
    assert!(!glob_match("prefix/{{x,y},{z,w}}/end", "prefix/q/end"));

    // Comma inside character class `[a,b]` must not split the outer brace group.
    assert!(glob_match("tool_{foo_[a,b],bar}", "tool_foo_a"));
    assert!(glob_match("tool_{foo_[a,b],bar}", "tool_foo_,"));
    assert!(glob_match("tool_{foo_[a,b],bar}", "tool_bar"));
    assert!(!glob_match("tool_{foo_[a,b],bar}", "tool_foo_b}"));

    // Trailing `**/` requires a `/` boundary at the end of matched text.
    assert!(glob_match("a/**/", "a/"));
    assert!(!glob_match("a/**/", "a"));
}
