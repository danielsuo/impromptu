use impromptu_core::pkg::{
    has_proto_key, parse_package_manifest_str, validate_package_manifest,
    validate_provides_backing, validate_slot_submanifest, ProvidesBackingContext, SlotKind,
    TrustRing, MAX_PROTOCOL_INSTRUCTIONS_BYTES,
};
use impromptu_cos::{
    COS_EDGE_KINDS, COS_NAMESPACE, COS_NODE_KINDS, ID_PREFIX_DRAFT, LOOP_RUN_STATUSES,
    NODE_KIND_DRAFT, NODE_KIND_LOOP_BINDING, NODE_KIND_LOOP_DEF, NODE_KIND_LOOP_RUN,
    NODE_KIND_TRIGGER_DEF,
};
use impromptu_store::policy::{
    apply_bundle_overlay_strict, commit_policy_bundle_cas, parse_policy_overlay_value,
    register_declarative_policy_pipeline, PolicyDocBundle, PolicyProvenance, PolicyTenancyMode,
};
use impromptu_store::SqlVal::Text;
use impromptu_store::{
    Caller, ColSpec, ColType, CommitError, CommitMeta, CommitOp, CommitProvenance, MemoryBackend,
    Precondition, ReadAuthorizerHandle, SessionReadPolicy, SqlVal, Store, StoreRead, TableSpec,
    OMITTED_ACTOR,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

const PACKAGE_TOML: &str = include_str!("../package.toml");
const PROTOCOL_MD: &str = include_str!("../protocol/PROTOCOL.md");
const POLICY_OVERLAY_JSON: &str = include_str!("../protocol/policy.overlay.json");
const SKILL_MD: &str = include_str!("../skill/cos/SKILL.md");
const UI_PLUGIN_TOML: &str = include_str!("../ui/plugin.toml");
const COS_VIEW_JSON: &str = include_str!("../ui/cos.view.json");

const SCHEMAS: &[(&str, &str)] = &[
    (
        "state/schemas/commitment.schema.json",
        include_str!("../state/schemas/commitment.schema.json"),
    ),
    (
        "state/schemas/draft.schema.json",
        include_str!("../state/schemas/draft.schema.json"),
    ),
    (
        "state/schemas/event.schema.json",
        include_str!("../state/schemas/event.schema.json"),
    ),
    (
        "state/schemas/loop_def.schema.json",
        include_str!("../state/schemas/loop_def.schema.json"),
    ),
    (
        "state/schemas/loop_run.schema.json",
        include_str!("../state/schemas/loop_run.schema.json"),
    ),
    (
        "state/schemas/trigger_def.schema.json",
        include_str!("../state/schemas/trigger_def.schema.json"),
    ),
];

fn commit_as(
    store: &Store,
    principal: &str,
    prov: CommitProvenance,
    pre: &[Precondition],
    ops: &[CommitOp],
) -> Result<(), CommitError> {
    let caller = if principal == "store" {
        Caller::store()
    } else {
        Caller::new(principal)
    };
    store
        .commit_with_meta(
            &caller,
            pre,
            ops,
            CommitMeta {
                provenance: Some(prov),
                ..Default::default()
            },
        )
        .map(|_| ())
}

fn member_row(principal: &str, role: &str) -> CommitOp {
    let mut values = BTreeMap::new();
    values.insert("principal".to_string(), Text(principal.to_string()));
    values.insert("role".to_string(), Text(role.to_string()));
    values.insert("status".to_string(), Text("active".to_string()));
    CommitOp::TablePut {
        table: "store_members".to_string(),
        pk: SqlVal::Text(principal.to_string()),
        actor: OMITTED_ACTOR.into(),
        values,
        silent: false,
    }
}

fn draft_body(approver: &str) -> Value {
    json!({
        "scope_id": "proj-alpha",
        "loop_run_id": "cos:run:proj-alpha:github:issue_followup:412",
        "target_tool": "github_issue_comment",
        "execution_door": "one_way",
        "stage_policy": "always_review",
        "approver_principal": approver,
        "payload_sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "payload": { "body": "Thanks for reporting!" },
        "preview_summary": "Reply to issue 412",
        "hwm_trust_class": "untrusted_external",
        "created_at_ms": 1000
    })
}

#[test]
fn package_manifest_and_schemas_match_v2_contract() {
    let pkg = parse_package_manifest_str(PACKAGE_TOML).expect("parse package.toml");
    assert_eq!(pkg.name, COS_NAMESPACE);
    assert_eq!(pkg.namespace, COS_NAMESPACE);
    assert_eq!(
        pkg.default_enabled,
        Some(false),
        "packages/cos must stay default_enabled = false"
    );
    let ui_slot = pkg.slots.ui.as_ref().expect("C3 declares [slots.ui]");
    assert_eq!(ui_slot.manifest, "ui/plugin.toml");
    assert_eq!(ui_slot.effective_types_out(), "ui/types.gen.d.ts");
    assert_eq!(ui_slot.protocol_refs, vec!["cos@1".to_string()]);
    assert!(ui_slot.effective_requires_tier1_fallback());
    let ui_sub = validate_slot_submanifest(
        &pkg,
        SlotKind::Ui,
        None,
        None,
        TrustRing::Ring1a,
        UI_PLUGIN_TOML,
    )
    .expect("validate ui/plugin.toml");
    assert_eq!(ui_sub.name.as_deref(), Some(COS_NAMESPACE));
    assert!(ui_sub.cmd.is_none(), "[slots.ui] must not declare cmd");
    let view_val: Value = serde_json::from_str(COS_VIEW_JSON).expect("parse ui/cos.view.json");
    assert_eq!(view_val["v"], 1);
    assert!(!has_proto_key(&view_val, 0));
    assert!(
        pkg.slots
            .protocol
            .as_ref()
            .expect("protocol slot")
            .coordinator
            .is_none(),
        "C0 omits runtime coordinator"
    );

    validate_package_manifest(
        &pkg,
        TrustRing::Ring1a,
        &["imp", "insights", "media"],
        false,
    )
    .expect("validate package.toml");
    let ctx = ProvidesBackingContext {
        package_name: pkg.name.clone(),
        namespace: pkg.namespace.clone(),
        is_ring1a_builtin: true,
        declared_contracts: BTreeMap::new(),
        has_protocol_slot: pkg.slots.protocol.is_some(),
        effective_protocol_major: pkg.effective_protocol_version().unwrap(),
        has_state_schemas_or_overlay: true,
    };
    validate_provides_backing(&pkg.provides, &ctx).expect("provides backing");

    assert!(PROTOCOL_MD.len() <= MAX_PROTOCOL_INSTRUCTIONS_BYTES);
    assert!(SKILL_MD.starts_with("---\nname: cos\n"));

    let declared: BTreeSet<&str> = pkg
        .slots
        .state
        .iter()
        .flat_map(|s| s.schemas.iter().map(String::as_str))
        .collect();
    let embedded: BTreeSet<&str> = SCHEMAS.iter().map(|(p, _)| *p).collect();
    assert_eq!(declared, embedded);

    for (path, raw) in SCHEMAS {
        assert!(
            raw.len() <= 12 * 1024,
            "{path} exceeds 12 KiB bounded schema limit"
        );
        let val: Value = serde_json::from_str(raw).unwrap_or_else(|e| panic!("{path}: {e}"));
        assert!(
            !has_proto_key(&val, 0),
            "{path} must not contain prototype keys"
        );
        assert_eq!(val["type"], "object", "{path}");
        assert_eq!(val["additionalProperties"], false, "{path}");
    }
}

#[test]
fn policy_overlay_passes_strict_apply_and_pins_draft_guards() {
    let raw_val: Value = serde_json::from_str(POLICY_OVERLAY_JSON).expect("valid overlay JSON");
    let parsed = parse_policy_overlay_value(&raw_val).expect("parse overlay");

    let mut bundle = PolicyDocBundle::default();
    bundle.graph_schema.enforce_registered_schemas = true;
    bundle.graph_schema.require_non_empty_edge_kinds = true;
    apply_bundle_overlay_strict(&mut bundle, COS_NAMESPACE, &parsed)
        .expect("apply_bundle_overlay_strict must pass");

    // All 6 dotted node kinds and ID prefixes are pinned (plus id_regex).
    let nodes: BTreeMap<&str, Option<&str>> = bundle
        .graph_schema
        .nodes
        .iter()
        .map(|n| (n.kind.as_str(), n.id_prefix.as_deref()))
        .collect();
    for &(kind, prefix) in COS_NODE_KINDS {
        assert_eq!(
            nodes.get(kind).copied().flatten(),
            Some(prefix),
            "missing {kind} -> {prefix}"
        );
    }
    let edges: BTreeSet<&str> = bundle
        .graph_schema
        .edges
        .iter()
        .map(|e| e.kind.as_str())
        .collect();
    assert_eq!(edges, COS_EDGE_KINDS.iter().copied().collect());

    // Both node_kind_rules["cos.draft"] and node_id_prefix_rules["cos:draft:"] enforce
    // sender_and_assignee_only on approver_principal.
    let kind_rule = bundle
        .rbac
        .node_kind_rules
        .get(NODE_KIND_DRAFT)
        .expect("draft kind rule");
    assert!(kind_rule.sender_and_assignee_only);
    assert_eq!(
        kind_rule.assignee_field.as_deref(),
        Some("approver_principal")
    );

    let pfx_rule = bundle
        .rbac
        .node_id_prefix_rules
        .get(ID_PREFIX_DRAFT)
        .expect("draft prefix rule");
    assert!(pfx_rule.sender_and_assignee_only);
    assert_eq!(
        pfx_rule.assignee_field.as_deref(),
        Some("approver_principal")
    );

    // UntrustedData rejected on cos.{loop_def,trigger_def,loop_binding,draft}.
    for kind in [
        NODE_KIND_LOOP_DEF,
        NODE_KIND_TRIGGER_DEF,
        NODE_KIND_LOOP_BINDING,
        NODE_KIND_DRAFT,
    ] {
        let rejects = bundle.node_rules.rules.iter().any(|r| {
            r.selector.kinds.iter().any(|k| k == kind)
                && r.reject_provenance
                    .contains(&PolicyProvenance::UntrustedData)
        });
        assert!(
            rejects,
            "{kind} must set reject_provenance: [\"untrusted_data\"]"
        );
    }

    // cos.loop_run state machine matches LOOP_RUN_STATUSES.
    let sm = bundle
        .state_machine
        .machines
        .iter()
        .find(|m| m.kind == NODE_KIND_LOOP_RUN && m.tag_prefix == "status:")
        .expect("cos.loop_run state machine");
    assert!(sm.single_value);
    let allowed: Vec<&str> = sm.allowed_values.iter().map(String::as_str).collect();
    assert_eq!(allowed, LOOP_RUN_STATUSES);

    // Re-applying under a different namespace fails closed.
    let mut other = PolicyDocBundle::default();
    assert!(apply_bundle_overlay_strict(&mut other, "other", &parsed).is_err());
}

#[test]
fn policy_overlay_enforces_prefix_provenance_rbac_and_monotonicity_in_store() {
    let mem = Arc::new(MemoryBackend::new());
    let store = Store::from_backend(mem.clone());
    register_declarative_policy_pipeline(&store).expect("register policy pipeline");

    store
        .ensure_table_spec(
            &TableSpec::new(
                "store_members",
                "principal",
                vec![
                    ColSpec::new("principal", ColType::Text),
                    ColSpec::new("role", ColType::Text),
                    ColSpec::new("status", ColType::Text),
                ],
            )
            .with_versioned(true),
        )
        .expect("store_members");

    commit_as(
        &store,
        "store",
        CommitProvenance::Directive,
        &[],
        &[
            member_row("human:carol", "owner"),
            member_row("human:alice", "member"),
            member_row("human:bob", "admin"),
        ],
    )
    .expect("seed members");

    let raw_val: Value = serde_json::from_str(POLICY_OVERLAY_JSON).unwrap();
    let parsed = parse_policy_overlay_value(&raw_val).unwrap();
    let mut bundle = PolicyDocBundle::default();
    bundle.graph_schema.enforce_registered_schemas = true;
    bundle.graph_schema.require_non_empty_edge_kinds = true;
    bundle.rbac.enabled = true;
    bundle.rbac.members_table = Some("store_members".to_string());
    bundle.rbac.tenancy = Some(PolicyTenancyMode::SingleUser {
        owner: "human:carol".to_string(),
    });
    apply_bundle_overlay_strict(&mut bundle, COS_NAMESPACE, &parsed).unwrap();
    commit_policy_bundle_cas(&store, &Caller::new("human:carol"), &bundle, true)
        .expect("commit policy bundle");

    // 1. Anonymous and non-prefixed cos.draft nodes are rejected.
    for bad_id in [
        None,
        Some("evil:draft-1"),
        Some("cos:other:1"),
        Some("cos:draft:"),
    ] {
        let res = commit_as(
            &store,
            "agent:cos",
            CommitProvenance::Request,
            &[],
            &[CommitOp::PutNode {
                id: bad_id.map(str::to_string),
                tags: vec![NODE_KIND_DRAFT.to_string()],
                owner: "agent:cos".to_string(),
                body: draft_body("human:alice"),
            }],
        );
        assert!(
            res.is_err(),
            "expected rejection for cos.draft id {bad_id:?}"
        );
    }

    // 2. UntrustedData provenance cannot write cos.draft or cos.loop_binding.
    let tainted_draft = commit_as(
        &store,
        "agent:cos",
        CommitProvenance::UntrustedData,
        &[],
        &[CommitOp::PutNode {
            id: Some("cos:draft:proj-alpha:d-1".to_string()),
            tags: vec![NODE_KIND_DRAFT.to_string()],
            owner: "agent:cos".to_string(),
            body: draft_body("human:alice"),
        }],
    );
    assert!(
        matches!(tainted_draft, Err(CommitError::PermissionDenied(_))),
        "{tainted_draft:?}"
    );

    let tainted_binding = commit_as(
        &store,
        "agent:cos",
        CommitProvenance::UntrustedData,
        &[],
        &[CommitOp::PutNode {
            id: Some("cos:binding:proj-alpha:github:issue_followup".to_string()),
            tags: vec![NODE_KIND_LOOP_BINDING.to_string()],
            owner: "agent:cos".to_string(),
            body: json!({ "scope_id": "proj-alpha" }),
        }],
    );
    assert!(
        matches!(tainted_binding, Err(CommitError::PermissionDenied(_))),
        "{tainted_binding:?}"
    );

    // 3. Non-human cannot pre-approve a cos.draft.
    let mut forged = draft_body("human:alice");
    forged["approved_by"] = json!("human:alice");
    let forged_res = commit_as(
        &store,
        "agent:cos",
        CommitProvenance::Request,
        &[],
        &[CommitOp::PutNode {
            id: Some("cos:draft:proj-alpha:d-1".to_string()),
            tags: vec![NODE_KIND_DRAFT.to_string()],
            owner: "agent:cos".to_string(),
            body: forged,
        }],
    );
    assert!(
        matches!(forged_res, Err(CommitError::PermissionDenied(_))),
        "{forged_res:?}"
    );

    // 4. Valid cos.draft under Request provenance succeeds and enforces sender_and_assignee_only.
    commit_as(
        &store,
        "agent:cos",
        CommitProvenance::Request,
        &[],
        &[CommitOp::PutNode {
            id: Some("cos:draft:proj-alpha:d-1".to_string()),
            tags: vec![NODE_KIND_DRAFT.to_string()],
            owner: "agent:cos".to_string(),
            body: draft_body("human:alice"),
        }],
    )
    .expect("valid cos.draft should commit");

    let authz = store
        .policy_engine()
        .expect("policy engine")
        .read_authorizer();
    let read_as = |principal: &str, is_human: bool| {
        SessionReadPolicy::Principal {
            bound: principal.to_string(),
            is_human,
            restricted_tables: Default::default(),
            multi_user: true,
            authorizer: Some(ReadAuthorizerHandle::new(authz.clone())),
        }
        .execute_read(
            mem.as_ref(),
            StoreRead::Node {
                id: "cos:draft:proj-alpha:d-1".to_string(),
            },
        )
    };
    assert!(read_as("agent:cos", false).is_ok(), "sender can read draft");
    assert!(
        read_as("human:alice", true).is_ok(),
        "approver can read draft"
    );
    assert!(
        read_as("human:bob", true).is_err(),
        "unrelated admin cannot read draft"
    );

    // 5. cos.loop_run enforces monotonic counters, non-regressing hwm_trust_class, and status tags.
    let run_id = "cos:run:proj-alpha:github:issue_followup:412";
    let run_body = |iter: u64, trust: &str| {
        json!({
            "scope_id": "proj-alpha",
            "loop_def_id": "cos:loop_def:github:issue_followup",
            "approved_sha256": "bbbb",
            "acting_mode": "agent_self",
            "epoch": 1,
            "step_seq": 1,
            "iteration": iter,
            "last_fencing_token": 1,
            "hwm_trust_class": trust
        })
    };
    let bad_status = commit_as(
        &store,
        "agent:cos",
        CommitProvenance::Request,
        &[],
        &[CommitOp::PutNode {
            id: Some(run_id.to_string()),
            tags: vec![NODE_KIND_LOOP_RUN.to_string(), "status:bogus".to_string()],
            owner: "agent:cos".to_string(),
            body: run_body(2, "untrusted_external"),
        }],
    );
    assert!(bad_status.is_err(), "invalid status tag must fail");

    commit_as(
        &store,
        "agent:cos",
        CommitProvenance::Request,
        &[],
        &[CommitOp::PutNode {
            id: Some(run_id.to_string()),
            tags: vec![NODE_KIND_LOOP_RUN.to_string(), "status:ready".to_string()],
            owner: "agent:cos".to_string(),
            body: run_body(2, "untrusted_external"),
        }],
    )
    .expect("valid cos.loop_run should commit");

    let regress_trust = commit_as(
        &store,
        "agent:cos",
        CommitProvenance::Request,
        &[],
        &[CommitOp::PutNode {
            id: Some(run_id.to_string()),
            tags: vec![NODE_KIND_LOOP_RUN.to_string(), "status:running".to_string()],
            owner: "agent:cos".to_string(),
            body: run_body(2, "verified_human"),
        }],
    );
    assert!(
        regress_trust.is_err(),
        "hwm_trust_class regression must fail"
    );

    let regress_iter = commit_as(
        &store,
        "agent:cos",
        CommitProvenance::Request,
        &[],
        &[CommitOp::PutNode {
            id: Some(run_id.to_string()),
            tags: vec![NODE_KIND_LOOP_RUN.to_string(), "status:running".to_string()],
            owner: "agent:cos".to_string(),
            body: run_body(1, "untrusted_external"),
        }],
    );
    assert!(regress_iter.is_err(), "iteration regression must fail");
}
