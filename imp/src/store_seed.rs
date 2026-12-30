//! Idempotent declarative `policy:*` seeding (`imp store seed`) for pure
//! 6-primitive [`impromptu_store::Store`] databases (`OSS` default profile +
//! `--extra-policy-file` overlay composition).
//!
//! Zero Google-internal strings or policy presets live here; host/deployment
//! overlays compose cleanly via `--extra-policy-file <path.json>` and are
//! validated with `#[serde(deny_unknown_fields)]` and
//! [`CompiledPolicyBundle::from_raw_docs`] before any Store write.

use impromptu_services::rbac::{
    ensure_store_members_table, StoreMember, StoreMemberRole, StoreMemberStatus,
};
use impromptu_store::policy::model::TableTargetNodeCheck;
pub use impromptu_store::policy::PolicyDocBundle;
use impromptu_store::policy::{
    parse_policy_overlay_value, AclScopeColRule, AcyclicEdgeRule, BlobRefAclRule,
    BlockTagsWhileOpenEdgesRule, CompiledPolicyBundle, DeclarativeNodeSchema, EdgePolicyRule,
    FieldIdSuffixRule, ForbidDstPrefixesWhenSrcTags, ForbidSelfExemptRule, NodePolicyRule,
    NodeSelector, PartyThresholds, PkPartKind, PolicyEdgeRulesDoc, PolicyGraphSchemaDoc,
    PolicyNodeRulesDoc, PolicyProtectedWritesDoc, PolicyProvenance, PolicyRbacDoc, PolicyRole,
    PolicyStateMachineDoc, PolicyTableRulesDoc, PolicyTagRulesDoc, RbacEventRule, RbacNodeRule,
    RbacTableRule, RequireIncomingEdgesRule, RoleGatedKindsRule, SchemaFromFieldRule,
    StateMachineRule, TableOpKind, TablePkFormat, TablePkPart, TablePolicyRule, TagNamespaceRule,
    UniqueActiveLockRule, ALL_POLICY_NODE_IDS, POLICY_EDGE_RULES, POLICY_GRAPH_SCHEMA,
    POLICY_NODE_RULES, POLICY_PROTECTED_WRITES, POLICY_RBAC, POLICY_STATE_MACHINE,
    POLICY_TABLE_RULES, POLICY_TAG_RULES,
};
use impromptu_store::{
    is_human_principal, normalize_tag, validate_id, Caller, CommitError, CommitOp, EdgeKind,
    EdgeSchema, FieldType, NodeKind, Precondition, Store, StoreBackend, StoreBackendExt,
    DEFAULT_HUMAN_PRINCIPAL, OMITTED_ACTOR,
};
use impromptu_swarm::waiting::{ATTENTION_TAG_PREFIX, EDGE_KIND_AWAITS, WAITING_TAG_PREFIX};
use impromptu_swarm::{EDGE_KIND_CLAIMS, EDGE_KIND_DERIVED_FROM, EDGE_KIND_FORKED_FROM};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Canonical default OSS policy profile name.
pub const DEFAULT_SEED_PROFILE: &str = "oss";
const MAX_OVERLAY_FILE_BYTES: u64 = 1024 * 1024;
const DEFAULT_MAX_BFS_DEPTH: usize = 64;
const DEFAULT_MAX_BFS_VISITED: usize = 1024;
const OSS_ISOLATED_EDGE_KINDS: &[&str] =
    &[EDGE_KIND_FORKED_FROM, EDGE_KIND_CLAIMS, EDGE_KIND_DERIVED_FROM, EDGE_KIND_AWAITS];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeedItemAction {
    Create,
    Update,
    Unchanged,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeedItemReport {
    pub id: String,
    pub action: SeedItemAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_version: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreSeedReport {
    pub profile: String,
    pub dry_run: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub multi_user: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_seeded: Option<String>,
    pub created: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub items: Vec<SeedItemReport>,
}

#[derive(Debug, Clone, Default)]
pub struct SeedApplyOpts {
    pub profile: String,
    pub dry_run: bool,
    pub multi_user: Option<bool>,
    pub owner: Option<String>,
}

fn sset(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

fn svec(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

fn nkind(raw: &str) -> NodeKind {
    NodeKind::parse(raw).expect("valid static NodeKind")
}

fn ekind(raw: &str) -> EdgeKind {
    EdgeKind::parse(raw).expect("valid static EdgeKind")
}

fn es_any(raw: &str) -> EdgeSchema {
    EdgeSchema::new(
        ekind(raw),
        std::iter::empty::<NodeKind>(),
        std::iter::empty::<NodeKind>(),
    )
}

fn decl_node(kind: &str) -> DeclarativeNodeSchema {
    DeclarativeNodeSchema {
        kind: nkind(kind),
        required_fields: BTreeSet::new(),
        field_types: BTreeMap::new(),
        deny_unknown_fields: false,
        allowed_status_tags: BTreeSet::new(),
        require_status_tag: false,
        json_schema: None,
        id_regex: None,
        id_prefix: None,
        field_equals_id_suffix: Vec::new(),
        exempt_tags: BTreeSet::new(),
    }
}

/// Builds the canonical OSS default `policy:*` bundle covering all 20 OSS
/// declarative invariants (`ProtectedWrites`, `Lease`, `GraphSchema`,
/// `AgentIdentity`, `SwarmMutableTags`, `ChannelPolicy`, `BriefPolicy`,
/// `ReadMarkers`, `Reactions`, `PathLocks`, `TaskDag`, `ReviewGate`,
/// `RbacPolicy`, `StoreMembers` + `last_owner_guard`, `ChannelAcls`,
/// `Elevations`, `ToolGrants`, `FlywheelGate`, `OwnerOnly`/`BlobRef` read ACLs,
/// `Services`, `Views` ring & `schema_from_field`, and `Plugins`/`Skills`/`Oop`).
pub fn build_oss_policy_bundle() -> PolicyDocBundle {
    let protected_writes = PolicyProtectedWritesDoc {
        replace_defaults: false,
        enforce_leases: true,
        protected_node_tags: sset(&[
            "tool",
            "disabled",
            "pinned",
            "status:suspended",
            "rbac:denied",
            "plugin_channel",
            "user_channel",
        ]),
        protected_node_id_prefixes: svec(&[
            "tool:",
            "channel:imp::",
            "approval:",
            "policy:elevations",
            "policy:trusted_owners:",
            "policy:flywheel.",
            "policy:swarm.",
            "policy:retention",
            "policy:quotas",
            "policy:review_gate",
            "policy:tool_access",
            "policy:store.settings.",
            "policy:store.settings:",
            "policy:store.settings_",
            "policy:store.settings-",
        ]),
        protected_tag_prefixes: svec(&[
            "risk:",
            "door:",
            "role:",
            "tier:",
            "override:",
            "cap:",
            "policy:",
            "elevation:",
            "approval:",
        ]),
        human_only_tables: sset(&[
            "tool_grants",
            "store_members",
            "plugins",
            "skill_paths",
            "oop_widgets",
            "oop_layouts",
            "reaction_catalog",
            "channel_acls",
        ]),
        self_pk_tables: sset(&["watcher_cursors", "ui_read_markers"]),
        caller_subject_edge_kinds: sset(&[
            "approves",
            "requests_changes",
            "claims",
            "working_on",
            "proposes",
            "dismisses",
            "subscribes",
        ]),
        non_delegable_tags: sset(&["role:owner", "role:admin", "role:editor"]),
        delegable_tag_prefixes: svec(&["role:"]),
        mutable_tag_prefixes: svec(&[
            "status:",
            WAITING_TAG_PREFIX,
            ATTENTION_TAG_PREFIX,
            "diff:",
            "change:",
        ]),
        store_mutable_tag_prefixes: svec(&[
            "channel:",
            WAITING_TAG_PREFIX,
            ATTENTION_TAG_PREFIX,
            "diff:",
            "change:",
            "view:",
            "view_data_orphaned:",
        ]),
        self_target_event_prefixes: svec(&["supervisor:"]),
        isolated_edge_kinds: sset(OSS_ISOLATED_EDGE_KINDS),
    };

    let mut rbac_tables = BTreeMap::new();
    rbac_tables.insert(
        "store_members".to_string(),
        RbacTableRule {
            read_min_role: Some(PolicyRole::Agent),
            write_min_role: Some(PolicyRole::Admin),
            admin_max_role_value: Some(PolicyRole::Member),
            role_col: Some("role".to_string()),
            status_col: Some("status".to_string()),
            immutable_cols: svec(&["external_iss", "external_sub"]),
            last_owner_guard: true,
            silent_forbidden: true,
            ..Default::default()
        },
    );
    rbac_tables.insert(
        "channel_acls".to_string(),
        RbacTableRule {
            write_min_role: Some(PolicyRole::Admin),
            silent_forbidden: true,
            ..Default::default()
        },
    );
    let mut elev_status_gates = BTreeMap::new();
    elev_status_gates.insert("active".to_string(), PolicyRole::Owner);
    rbac_tables.insert(
        "elevations".to_string(),
        RbacTableRule {
            write_min_role: Some(PolicyRole::Owner),
            allow_self_pending_insert: true,
            status_gate_roles: elev_status_gates,
            silent_forbidden: true,
            ..Default::default()
        },
    );
    rbac_tables.insert(
        "tool_grants".to_string(),
        RbacTableRule {
            read_min_role: Some(PolicyRole::Admin),
            write_min_role: Some(PolicyRole::Owner),
            ..Default::default()
        },
    );
    for tbl in ["plugins", "skill_paths", "oop_widgets", "oop_layouts"] {
        rbac_tables.insert(
            tbl.to_string(),
            RbacTableRule { write_min_role: Some(PolicyRole::Owner), ..Default::default() },
        );
    }
    rbac_tables.insert(
        "reaction_catalog".to_string(),
        RbacTableRule { write_min_role: Some(PolicyRole::Admin), ..Default::default() },
    );
    rbac_tables.insert(
        "agent_profiles".to_string(),
        RbacTableRule {
            write_min_role: Some(PolicyRole::Admin),
            create_only_self_owned_agent_allowed: true,
            ..Default::default()
        },
    );

    let mut node_kind_rules = BTreeMap::new();
    node_kind_rules.insert(
        "service_descriptor".to_string(),
        RbacNodeRule { min_write_role: Some(PolicyRole::Admin), ..Default::default() },
    );
    node_kind_rules.insert(
        "flywheel_binding".to_string(),
        RbacNodeRule {
            min_write_role: Some(PolicyRole::Admin),
            allowed_elevation: Some("goals_staffing".to_string()),
            ..Default::default()
        },
    );
    node_kind_rules.insert(
        "tool_access_request".to_string(),
        RbacNodeRule { min_write_role: Some(PolicyRole::Admin), ..Default::default() },
    );
    node_kind_rules.insert(
        "queued_input".to_string(),
        RbacNodeRule {
            sender_and_assignee_only: true,
            assignee_field: Some("target_agent".to_string()),
            read_party: Some(PartyThresholds {
                human: PolicyRole::Guest,
                agent: Some(PolicyRole::Agent),
            }),
            write_party: Some(PartyThresholds {
                human: PolicyRole::Guest,
                agent: Some(PolicyRole::Agent),
            }),
            ..Default::default()
        },
    );
    node_kind_rules.insert(
        "policy".to_string(),
        RbacNodeRule { min_write_role: Some(PolicyRole::Owner), ..Default::default() },
    );
    node_kind_rules.insert(
        "approval_vote".to_string(),
        RbacNodeRule {
            write_party: Some(PartyThresholds {
                human: PolicyRole::Member,
                agent: None,
            }),
            ..Default::default()
        },
    );

    let mut node_id_prefix_rules = BTreeMap::new();
    node_id_prefix_rules.insert(
        "service:".to_string(),
        RbacNodeRule { min_write_role: Some(PolicyRole::Admin), ..Default::default() },
    );
    node_id_prefix_rules.insert(
        "policy:".to_string(),
        RbacNodeRule {
            min_write_role: Some(PolicyRole::Admin),
            write_party: Some(PartyThresholds {
                human: PolicyRole::Admin,
                agent: None,
            }),
            ..Default::default()
        },
    );
    // Per-Scope descriptors and opaque package policy slices (`policy:scope:<id>[:<pkg>]`)
    // allow active human `Member`+ scope owners once `ScopeDescriptor.owner` (or nearest
    // ancestor owner) matches the caller; top-level creation remains store-owner-only and
    // agents are always denied writes.
    node_id_prefix_rules.insert(
        "policy:scope:".to_string(),
        RbacNodeRule {
            min_write_role: Some(PolicyRole::Member),
            write_party: Some(PartyThresholds {
                human: PolicyRole::Member,
                agent: None,
            }),
            ..Default::default()
        },
    );
    for pid in ALL_POLICY_NODE_IDS.into_iter().chain([
        "policy:elevations",
        "policy:trusted_owners:",
        "policy:flywheel.",
        "policy:swarm.",
        "policy:retention",
        "policy:quotas",
        "policy:review_gate",
        "policy:tool_access",
        "policy:store.settings.",
        "policy:store.settings:",
        "policy:store.settings_",
        "policy:store.settings-",
    ]) {
        node_id_prefix_rules.insert(
            pid.to_string(),
            RbacNodeRule { min_write_role: Some(PolicyRole::Owner), ..Default::default() },
        );
    }
    node_id_prefix_rules.insert(
        "state:human:".to_string(),
        RbacNodeRule {
            min_read_role: Some(PolicyRole::Member),
            min_write_role: Some(PolicyRole::Member),
            self_owned_human_allowed: true,
            ..Default::default()
        },
    );
    node_id_prefix_rules.insert(
        "policy:store.settings".to_string(),
        RbacNodeRule {
            min_read_role: Some(PolicyRole::Guest),
            min_write_role: Some(PolicyRole::Admin),
            ..Default::default()
        },
    );
    node_id_prefix_rules.insert(
        "state:store.settings".to_string(),
        RbacNodeRule {
            min_read_role: Some(PolicyRole::Guest),
            min_write_role: Some(PolicyRole::Admin),
            ..Default::default()
        },
    );
    node_id_prefix_rules.insert(
        "vote:".to_string(),
        RbacNodeRule {
            write_party: Some(PartyThresholds {
                human: PolicyRole::Member,
                agent: None,
            }),
            ..Default::default()
        },
    );

    let mut event_rules = BTreeMap::new();
    event_rules.insert(
        "elevation.".to_string(),
        RbacEventRule {
            min_role: PolicyRole::Owner,
            allowed_elevation: Some("roster_admin".to_string()),
            require_atomic_table_op: None,
        },
    );

    let rbac = PolicyRbacDoc {
        enabled: true,
        tenancy: None,
        members_table: Some("store_members".to_string()),
        scope_acl_table: Some("channel_acls".to_string()),
        scope_acl_node_prefix: Some("channel_acl:".to_string()),
        scope_tag_prefix: Some("channel:".to_string()),
        scope_body_fields: svec(&["channel", "channels"]),
        scope_node_id_prefix: Some("channel:".to_string()),
        enforce_scope_acls: true,
        elevations_table: Some("elevations".to_string()),
        elevations_node_prefix: Some("elevation:".to_string()),
        acl_tables: sset(&["channel_acls"]),
        acl_manage_min_role: PolicyRole::Admin,
        acl_manage_elevation: Some("channels_admin".to_string()),
        revoked_tags: svec(&["status:suspended", "rbac:denied", "disabled", "role:revoked"]),
        restricted_read_tables: sset(&["elevations", "tool_grants", "audit_log"]),
        table_rules: rbac_tables,
        node_kind_rules,
        node_id_prefix_rules,
        event_rules,
        blob_ref: Some(BlobRefAclRule {
            tag: "blob_ref".to_string(),
            id_prefix: "blob:".to_string(),
            check_scope_acls: true,
            check_visibility: true,
        }),
        guest_allow_read_own_node: true,
        guest_read_allow_tags: sset(&["channel"]),
        guest_write_allow_tags: sset(&["message", "comment"]),
        guest_write_allow_tables: sset(&["message_reactions", "ui_read_markers"]),
        reject_untrusted_writes: true,
        enforce_owner_only_in_multi_user: true,
        ..PolicyRbacDoc::default()
    };

    let mut channel_schema = decl_node("channel");
    channel_schema.id_prefix = Some("channel:".to_string());
    channel_schema.field_types.insert("name".to_string(), FieldType::NonEmptyString);
    channel_schema.field_equals_id_suffix.push(FieldIdSuffixRule::Spec {
        field: "name".to_string(),
        strip_prefix: Some("channel:".to_string()),
    });

    let mut blob_schema = decl_node("blob_ref");
    blob_schema.id_prefix = Some("blob:".to_string());
    blob_schema.id_regex = Some("^blob:[0-9a-f]{64}$".to_string());
    blob_schema.field_equals_id_suffix.push(FieldIdSuffixRule::Spec {
        field: "id".to_string(),
        strip_prefix: Some("blob:".to_string()),
    });

    let mut branch_schema = decl_node("branch");
    branch_schema.field_types.insert("parent_id".to_string(), FieldType::NonEmptyString);

    let mut task_schema = decl_node("task");
    task_schema.field_types.insert("title".to_string(), FieldType::NonEmptyString);
    task_schema.field_types.insert("priority".to_string(), FieldType::Integer);

    let mut msg_schema = decl_node("message");
    msg_schema.field_types.insert("channel".to_string(), FieldType::String);
    msg_schema.field_types.insert("audience".to_string(), FieldType::String);
    msg_schema.json_schema = Some(json!({
        "type": "object",
        "properties": {
            "audience": {
                "type": "string",
                "enum": ["people", "agent"]
            }
        }
    }));

    let mut actor_schema = decl_node("actor");
    actor_schema.field_types.insert("controller".to_string(), FieldType::NonEmptyString);

    let mut queued_input_schema = decl_node("queued_input");
    queued_input_schema.id_prefix = Some("qinput:".to_string());
    queued_input_schema.required_fields = sset(&[
        "scope_id",
        "target_agent",
        "sender_principal",
        "on_abort",
        "text",
        "claim_state",
        "created_at_ms",
    ]);
    for (k, ty) in [
        ("scope_id", FieldType::NonEmptyString),
        ("target_agent", FieldType::NonEmptyString),
        ("sender_principal", FieldType::NonEmptyString),
        ("sender_device_id", FieldType::String),
        ("client_op_id", FieldType::String),
        ("audience", FieldType::NonEmptyString),
        ("on_abort", FieldType::NonEmptyString),
        ("text", FieldType::String),
        ("attachments", FieldType::Array),
        ("claim_state", FieldType::NonEmptyString),
        ("claimed_by_device", FieldType::String),
        ("returned_from_turn_id", FieldType::String),
        ("created_at_ms", FieldType::Integer),
    ] {
        queued_input_schema.field_types.insert(k.to_string(), ty);
    }
    queued_input_schema.allowed_status_tags = sset(&[
        "status:queued",
        "status:placed",
        "status:returned",
        "status:claimed",
        "status:kept",
    ]);
    queued_input_schema.require_status_tag = true;

    let mut turn_cp_schema = decl_node("turn_checkpoint");
    turn_cp_schema.id_prefix = Some("turn_checkpoint:".to_string());
    turn_cp_schema.required_fields = sset(&[
        "turn_id",
        "phase",
        "step",
        "last_fencing_token",
        "crash_restarts",
        "max_crash_restarts",
    ]);
    for (k, ty) in [
        ("turn_id", FieldType::NonEmptyString),
        ("phase", FieldType::NonEmptyString),
        ("step", FieldType::Integer),
        ("last_fencing_token", FieldType::Integer),
        ("crash_restarts", FieldType::Integer),
        ("max_crash_restarts", FieldType::Integer),
        ("clean_shutdown", FieldType::Boolean),
        ("updated_at_ms", FieldType::Integer),
    ] {
        turn_cp_schema.field_types.insert(k.to_string(), ty);
    }
    turn_cp_schema.field_equals_id_suffix.push(FieldIdSuffixRule::Spec {
        field: "turn_id".to_string(),
        strip_prefix: Some("turn_checkpoint:".to_string()),
    });
    turn_cp_schema.allowed_status_tags = sset(&[
        "status:running",
        "status:parked",
        "status:resuming",
        "status:done",
        "status:aborted",
        "status:failed",
    ]);
    turn_cp_schema.require_status_tag = true;

    let mut turn_sig_schema = decl_node("turn_signal");
    turn_sig_schema.id_prefix = Some("sig:".to_string());
    turn_sig_schema.required_fields = sset(&[
        "turn_id",
        "signal_key",
        "signal_kind",
        "created_at_ms",
    ]);
    for (k, ty) in [
        ("turn_id", FieldType::NonEmptyString),
        ("signal_key", FieldType::NonEmptyString),
        ("signal_kind", FieldType::NonEmptyString),
        ("created_at_ms", FieldType::Integer),
        ("expires_at_ms", FieldType::Integer),
    ] {
        turn_sig_schema.field_types.insert(k.to_string(), ty);
    }
    turn_sig_schema.allowed_status_tags = sset(&[
        "status:pending",
        "status:consumed",
        "status:expired",
    ]);
    turn_sig_schema.require_status_tag = true;

    let mut widget_state_schema = decl_node("widget_state");
    widget_state_schema.id_regex = Some("^widget_state:[a-zA-Z0-9._:-]+:[a-zA-Z0-9._-]+$".to_string());
    widget_state_schema.required_fields = sset(&[
        "scope_id",
        "widget_id",
        "schema_version",
        "state",
        "updated_by",
        "updated_at_ms",
    ]);
    for (k, ty) in [
        ("scope_id", FieldType::NonEmptyString),
        ("widget_id", FieldType::NonEmptyString),
        ("schema_version", FieldType::Integer),
        ("state", FieldType::Object),
        ("updated_by", FieldType::NonEmptyString),
        ("updated_at_ms", FieldType::Integer),
    ] {
        widget_state_schema.field_types.insert(k.to_string(), ty);
    }
    widget_state_schema.deny_unknown_fields = true;
    widget_state_schema.json_schema = Some(json!({
        "type": "object",
        "properties": {
            "schema_version": {
                "type": "integer",
                "minimum": 1,
                "maximum": 1
            }
        },
        "additionalProperties": true
    }));

    let mut vote_schema = decl_node("approval_vote");
    vote_schema.id_prefix = Some("vote:".to_string());
    vote_schema.required_fields = sset(&[
        "approval_id",
        "voter",
        "verdict",
        "op",
        "params_sha256",
        "voted_at_ms",
    ]);
    for (k, ty) in [
        ("approval_id", FieldType::NonEmptyString),
        ("voter", FieldType::NonEmptyString),
        ("verdict", FieldType::NonEmptyString),
        ("op", FieldType::NonEmptyString),
        ("params_sha256", FieldType::NonEmptyString),
        ("voted_at_ms", FieldType::Integer),
    ] {
        vote_schema.field_types.insert(k.to_string(), ty);
    }

    let graph_schema = PolicyGraphSchemaDoc {
        enforce_registered_schemas: false,
        require_non_empty_edge_kinds: false,
        warn_only: false,
        isolated_edge_kinds: svec(OSS_ISOLATED_EDGE_KINDS),
        nodes: vec![
            channel_schema,
            blob_schema,
            branch_schema,
            task_schema,
            msg_schema,
            actor_schema,
            queued_input_schema,
            turn_cp_schema,
            turn_sig_schema,
            widget_state_schema,
            vote_schema,
            decl_node("note"),
            decl_node("goal"),
            decl_node("review"),
            decl_node("path_lock"),
            decl_node("write_lock"),
            decl_node("view_class"),
            decl_node("view_instance"),
            decl_node("view_record"),
            decl_node("service_descriptor"),
            decl_node("agent_command"),
            decl_node("flywheel_binding"),
            decl_node("tool_access_request"),
            decl_node("elevation"),
            decl_node("ac.protocol"),
        ],
        edges: vec![
            es_any("depends_on"),
            es_any("blocks"),
            es_any("subtask_of"),
            es_any("approves"),
            es_any("rejects"),
            es_any("requests_changes"),
            es_any("assigned_to"),
            es_any("working_on"),
            es_any("review_by"),
            es_any("about"),
            es_any("claims"),
            es_any("derived_from"),
            es_any("forked_from"),
            es_any("replies_to"),
            es_any("mentions"),
            es_any("relates_to"),
            es_any("step_of"),
            es_any("child_of"),
            es_any("follows_selection"),
        ],
    };

    let mut tables = BTreeMap::new();
    tables.insert("watcher_cursors".to_string(), watcher_cursors_table_rule());
    tables.insert("ui_read_markers".to_string(), ui_read_markers_table_rule());
    tables.insert(
        "message_reactions".to_string(),
        TablePolicyRule {
            pk_format: Some(TablePkFormat::SelfLengthPrefixed {
                prefix: "rx:".to_string(),
                principal_col: Some("principal".to_string()),
                scope_col: Some("emoji".to_string()),
                id_col: Some("message_id".to_string()),
                max_scope_bytes: Some(128),
            }),
            caller_col: Some("principal".to_string()),
            target_node_checks: vec![TableTargetNodeCheck {
                col: "message_id".to_string(),
                must_exist: true,
                check_scope_acl_read: true,
                check_scope_acl_write: true,
                required_tags: svec(&["message"]),
            }],
            stamp_now_cols: svec(&["created_at_ms"]),
            ..Default::default()
        },
    );
    tables.insert(
        "channel_acls".to_string(),
        TablePolicyRule {
            allowed_ops: Some(vec![TableOpKind::Put, TableOpKind::Patch, TableOpKind::Delete]),
            require_silent: Some(false),
            reject_untrusted_provenance: true,
            ..Default::default()
        },
    );
    tables.insert(
        "agent_chat_watermarks".to_string(),
        TablePolicyRule {
            pk_format: Some(TablePkFormat::SelfLengthPrefixed {
                prefix: "acw:".to_string(),
                principal_col: Some("agent_principal".to_string()),
                scope_col: Some("scope_id".to_string()),
                id_col: Some("pk".to_string()),
                max_scope_bytes: None,
            }),
            caller_col: Some("agent_principal".to_string()),
            allowed_columns: Some(sset(&[
                "pk",
                "agent_principal",
                "scope_id",
                "last_seen_seq",
                "last_digest_msg_id",
                "updated_at_ms",
            ])),
            non_negative_cols: svec(&["last_seen_seq"]),
            monotonic_max_cols: svec(&["last_seen_seq"]),
            stamp_now_cols: svec(&["updated_at_ms"]),
            ..Default::default()
        },
    );
    let table_rules = PolicyTableRulesDoc { tables };

    let tag_rules = PolicyTagRulesDoc {
        rules: vec![
            TagNamespaceRule {
                prefix: "channel:".to_string(),
                syntax_regex: Some("^[a-z0-9][a-z0-9._:-]{0,127}$".to_string()),
                exclude_kinds: svec(&["policy"]),
                single_segment_suffix: true,
                ..Default::default()
            },
            TagNamespaceRule {
                prefix: "audience:".to_string(),
                syntax_regex: Some("^audience:(people|agent)$".to_string()),
                max_per_node: Some(1),
                applies_to_kinds: svec(&["message"]),
                ..Default::default()
            },
            TagNamespaceRule {
                prefix: "verdict:".to_string(),
                syntax_regex: Some("^verdict:(approve|reject)$".to_string()),
                max_per_node: Some(1),
                applies_to_kinds: svec(&["approval_vote"]),
                ..Default::default()
            },
            TagNamespaceRule {
                prefix: format!("{WAITING_TAG_PREFIX}human:"),
                provenance_min_for_human_target: Some(PolicyProvenance::Directive),
                allow_self_human_target: true,
                human_target_prefix: Some(format!("{WAITING_TAG_PREFIX}human:")),
                ..Default::default()
            },
            TagNamespaceRule {
                prefix: format!("{ATTENTION_TAG_PREFIX}human"),
                provenance_min_for_human_target: Some(PolicyProvenance::Request),
                allow_self_human_target: true,
                ..Default::default()
            },
            TagNamespaceRule {
                prefix: "decision:".to_string(),
                provenance_min_for_human_target: Some(PolicyProvenance::Request),
                allow_self_human_target: true,
                ..Default::default()
            },
        ],
    };

    let mut view_role_fields = BTreeMap::new();
    view_role_fields.insert("ring".to_string(), PolicyRole::Admin);
    view_role_fields.insert("trust".to_string(), PolicyRole::Admin);
    view_role_fields.insert("origin".to_string(), PolicyRole::Admin);
    view_role_fields.insert("enforce_ring".to_string(), PolicyRole::Admin);

    let mut view_role_tags = BTreeMap::new();
    view_role_tags.insert("view:builtin".to_string(), PolicyRole::Owner);
    view_role_tags.insert("tier:ring1a".to_string(), PolicyRole::Owner);
    view_role_tags.insert("tier:ring1b".to_string(), PolicyRole::Owner);

    let mut view_monotonic_enum = BTreeMap::new();
    view_monotonic_enum.insert(
        "ring".to_string(),
        svec(&["ring1a", "ring1b", "ring2", "ring3a", "ring3b"]),
    );

    let mut inbox_resolve_roles = BTreeMap::new();
    inbox_resolve_roles.insert("owner_approval".to_string(), PolicyRole::Owner);

    let node_rules = PolicyNodeRulesDoc {
        rules: vec![
            NodePolicyRule {
                selector: NodeSelector {
                    kinds: svec(&["path_lock", "write_lock"]),
                    ..Default::default()
                },
                unique_active_lock: Some(UniqueActiveLockRule {
                    paths_field: "paths".to_string(),
                    path_field: Some("path".to_string()),
                    mode_field: "mode".to_string(),
                    expires_at_ms_field: Some("expires_at_ms".to_string()),
                    claim_edge_kind: Some("claims".to_string()),
                }),
                ..Default::default()
            },
            NodePolicyRule {
                selector: NodeSelector {
                    kinds: svec(&["view_class"]),
                    ..Default::default()
                },
                role_gated_fields: view_role_fields,
                role_gated_tags: view_role_tags,
                forbid_tags: svec(&["message", "comment", "thread", "chat", "post"]),
                monotonic_min_enum: view_monotonic_enum,
                monotonic_false_only_fields: svec(&["enforce_ring"]),
                immutable_fields_for_non_human: svec(&[
                    "ring",
                    "trust",
                    "tainted",
                    "enforce_ring",
                    "origin",
                    "granted_manifest",
                ]),
                ..Default::default()
            },
            NodePolicyRule {
                selector: NodeSelector {
                    kinds: svec(&["view_instance"]),
                    ..Default::default()
                },
                forbid_tags: svec(&["message", "comment", "thread", "chat", "post"]),
                ..Default::default()
            },
            NodePolicyRule {
                selector: NodeSelector {
                    kinds: svec(&["view_record", "view_data"]),
                    ..Default::default()
                },
                forbid_tags: svec(&["message", "comment", "thread", "chat", "post"]),
                schema_from_field: Some(SchemaFromFieldRule {
                    schema_field: "data_schema".to_string(),
                    target_field: "data".to_string(),
                    require_when_tags: Vec::new(),
                    target_must_be_present_when_tags: svec(&["view_record"]),
                }),
                ..Default::default()
            },
            NodePolicyRule {
                selector: NodeSelector {
                    kinds: svec(&["brief_note"]),
                    ..Default::default()
                },
                forbid_self_exempt: Some(ForbidSelfExemptRule {
                    exempt_tags: svec(&["brief:exempt"]),
                    exempt_bool_false_fields: svec(&["enforce"]),
                    min_exempt_role: PolicyRole::Admin,
                }),
                ..Default::default()
            },
            NodePolicyRule {
                selector: NodeSelector {
                    kinds: svec(&["agent_command"]),
                    ..Default::default()
                },
                human_only_fields: svec(&["approval"]),
                immutable_fields_for_non_human: svec(&[
                    "op",
                    "door",
                    "params",
                    "expires_at_ms",
                    "timeout_ms",
                ]),
                ..Default::default()
            },
            NodePolicyRule {
                selector: NodeSelector {
                    kinds: svec(&["inbox"]),
                    ..Default::default()
                },
                role_gated_kinds: Some(RoleGatedKindsRule {
                    field: "kind".to_string(),
                    fallback_field: None,
                    roles: inbox_resolve_roles,
                    check_on_create: false,
                    check_on_resolve: true,
                    resolve_tags: svec(&["status:resolved"]),
                }),
                schema_from_field: Some(SchemaFromFieldRule {
                    schema_field: "response_schema".to_string(),
                    target_field: "response".to_string(),
                    require_when_tags: svec(&["status:resolved"]),
                    target_must_be_present_when_tags: svec(&["status:resolved"]),
                }),
                ..Default::default()
            },
            NodePolicyRule {
                selector: NodeSelector {
                    kinds: svec(&["message"]),
                    ..Default::default()
                },
                human_only_tag_values: svec(&["audience:people", "audience:humans", "side_chat"]),
                ..Default::default()
            },
            NodePolicyRule {
                selector: NodeSelector {
                    kinds: svec(&["message"]),
                    require_tags: svec(&["audience:people"]),
                    ..Default::default()
                },
                forbid_proto_keys: true,
                ..Default::default()
            },
            NodePolicyRule {
                selector: NodeSelector {
                    kinds: svec(&["queued_input"]),
                    ..Default::default()
                },
                role_gated_kinds: Some(RoleGatedKindsRule {
                    field: "on_abort".to_string(),
                    fallback_field: None,
                    roles: BTreeMap::from([
                        ("keep".to_string(), PolicyRole::Guest),
                        ("return".to_string(), PolicyRole::Member),
                    ]),
                    check_on_create: true,
                    check_on_resolve: true,
                    resolve_tags: Vec::new(),
                }),
                forbid_tags: svec(&["message", "comment", "thread", "chat", "post"]),
                forbid_proto_keys: true,
                json_schema: Some(json!({
                    "type": "object",
                    "properties": {
                        "on_abort": {
                            "type": "string",
                            "enum": ["return", "keep"]
                        },
                        "audience": {
                            "type": "string",
                            "enum": ["agent", "people"]
                        },
                        "claim_state": {
                            "type": "string",
                            "enum": ["none", "pending", "claimed"]
                        }
                    }
                })),
                ..Default::default()
            },
            NodePolicyRule {
                selector: NodeSelector {
                    kinds: svec(&["turn_checkpoint", "turn_signal"]),
                    ..Default::default()
                },
                reject_provenance: vec![PolicyProvenance::UntrustedData],
                forbid_tags: svec(&["message", "comment", "thread", "chat", "post"]),
                forbid_proto_keys: true,
                ..Default::default()
            },
            NodePolicyRule {
                selector: NodeSelector {
                    kinds: svec(&["turn_checkpoint"]),
                    ..Default::default()
                },
                monotonic_max_fields: svec(&["last_fencing_token", "crash_restarts"]),
                ..Default::default()
            },
            NodePolicyRule {
                selector: NodeSelector {
                    id_prefixes: svec(&["lease:turn:"]),
                    ..Default::default()
                },
                reject_provenance: vec![PolicyProvenance::UntrustedData],
                monotonic_max_fields: svec(&["fencing_token"]),
                ..Default::default()
            },
            NodePolicyRule {
                selector: NodeSelector {
                    kinds: svec(&["approval_vote"]),
                    id_prefixes: svec(&["vote:"]),
                    ..Default::default()
                },
                reject_provenance: vec![PolicyProvenance::UntrustedData],
                forbid_tags: svec(&["message", "comment", "thread", "chat", "post"]),
                forbid_proto_keys: true,
                ..Default::default()
            },
            NodePolicyRule {
                selector: NodeSelector {
                    kinds: svec(&["widget_state"]),
                    id_prefixes: svec(&["widget_state:"]),
                    ..Default::default()
                },
                reject_provenance: vec![PolicyProvenance::UntrustedData],
                forbid_tags: svec(&["message", "comment", "thread", "chat", "post"]),
                max_body_bytes: Some(256 * 1024),
                forbid_proto_keys: true,
                ..Default::default()
            },
            NodePolicyRule {
                selector: NodeSelector {
                    id_prefixes: svec(&["state:human:"]),
                    ..Default::default()
                },
                reject_provenance: vec![PolicyProvenance::UntrustedData],
                forbid_tags: svec(&["kind:policy", "role:owner", "role:admin"]),
                ..Default::default()
            },
            NodePolicyRule {
                selector: NodeSelector {
                    id_prefixes: svec(&["policy:store.settings", "state:store.settings"]),
                    ..Default::default()
                },
                human_only_fields: svec(&[
                    "display_name",
                    "description",
                    "accent",
                    "icon",
                    "default_channels",
                    "models.default",
                    "updated_by",
                    "updated_at_ms",
                ]),
                role_gated_fields: BTreeMap::from([
                    ("display_name".to_string(), PolicyRole::Admin),
                    ("description".to_string(), PolicyRole::Admin),
                    ("accent".to_string(), PolicyRole::Admin),
                    ("icon".to_string(), PolicyRole::Admin),
                    ("default_channels".to_string(), PolicyRole::Admin),
                    ("models.default".to_string(), PolicyRole::Admin),
                ]),
                reject_provenance: vec![PolicyProvenance::UntrustedData],
                role_gated_tags: BTreeMap::from([
                    ("visibility:owner_only".to_string(), PolicyRole::Owner),
                    ("kind:policy".to_string(), PolicyRole::Admin),
                ]),
                forbid_tag_prefixes: svec(&["visibility:self", "visibility:private"]),
                immutable_fields_for_non_human: svec(&[
                    "display_name",
                    "description",
                    "accent",
                    "icon",
                    "default_channels",
                    "models.default",
                    "updated_by",
                    "updated_at_ms",
                ]),
                json_schema: Some(json!({
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "display_name": { "type": "string", "minLength": 1, "maxLength": 128 },
                        "description": { "type": "string", "minLength": 1, "maxLength": 1024 },
                        "accent": { "type": "string", "minLength": 1, "maxLength": 64 },
                        "icon": { "type": "string", "minLength": 1, "maxLength": 64 },
                        "default_channels": {
                            "type": "array",
                            "maxItems": 64,
                            "items": { "type": "string", "minLength": 1 }
                        },
                        "models.default": { "type": "string", "minLength": 1, "maxLength": 128 },
                        "updated_by": { "type": "string", "minLength": 1 },
                        "updated_at_ms": { "type": "integer" }
                    }
                })),
                ..Default::default()
            },
            NodePolicyRule {
                selector: NodeSelector {
                    id_prefixes: svec(&["policy:scope:"]),
                    ..Default::default()
                },
                reject_provenance: vec![PolicyProvenance::UntrustedData],
                role_gated_tags: BTreeMap::from([
                    ("kind:policy".to_string(), PolicyRole::Owner),
                    ("policy".to_string(), PolicyRole::Member),
                ]),
                ..Default::default()
            },
            NodePolicyRule {
                selector: NodeSelector {
                    id_prefixes: svec(&["policy:"]),
                    exclude_id_prefixes: svec(&["policy:store.settings", "policy:scope:"]),
                    ..Default::default()
                },
                role_gated_tags: BTreeMap::from([
                    ("kind:policy".to_string(), PolicyRole::Owner),
                    ("policy".to_string(), PolicyRole::Owner),
                ]),
                ..Default::default()
            },
        ],
    };

    let mut edge_rules_map = BTreeMap::new();
    edge_rules_map.insert(
        "approves".to_string(),
        EdgePolicyRule {
            src_must_equal_caller: true,
            forbid_self_target_owner: true,
            owner_fields: svec(&["owner", "author", "created_by"]),
            implementer_edge_kinds: svec(&["working_on", "assigned_to", "claims"]),
            check_controller_conflict: true,
            mutually_exclusive_with: svec(&["requests_changes", "rejects"]),
            require_dst_exists: true,
            ..Default::default()
        },
    );
    edge_rules_map.insert(
        "rejects".to_string(),
        EdgePolicyRule {
            src_must_equal_caller: true,
            check_controller_conflict: true,
            mutually_exclusive_with: svec(&["approves"]),
            require_dst_exists: true,
            ..Default::default()
        },
    );
    edge_rules_map.insert(
        "requests_changes".to_string(),
        EdgePolicyRule {
            src_must_equal_caller: true,
            mutually_exclusive_with: svec(&["approves"]),
            require_dst_exists: true,
            ..Default::default()
        },
    );
    edge_rules_map.insert(
        "mentions".to_string(),
        EdgePolicyRule {
            forbid_dst_prefixes_when_src_tags: Some(ForbidDstPrefixesWhenSrcTags::Map(
                BTreeMap::from([
                    ("audience:people".to_string(), svec(&["agent:", "role:"])),
                    ("audience:humans".to_string(), svec(&["agent:", "role:"])),
                    ("side_chat".to_string(), svec(&["agent:", "role:"])),
                ]),
            )),
            ..Default::default()
        },
    );
    edge_rules_map.insert(
        "depends_on".to_string(),
        EdgePolicyRule {
            acyclic: Some(AcyclicEdgeRule {
                max_depth: DEFAULT_MAX_BFS_DEPTH,
                max_visited: DEFAULT_MAX_BFS_VISITED,
                reverse_kinds: svec(&["blocks"]),
            }),
            require_src_exists: true,
            require_dst_exists: true,
            ..Default::default()
        },
    );
    edge_rules_map.insert(
        "blocks".to_string(),
        EdgePolicyRule {
            acyclic: Some(AcyclicEdgeRule {
                max_depth: DEFAULT_MAX_BFS_DEPTH,
                max_visited: DEFAULT_MAX_BFS_VISITED,
                reverse_kinds: svec(&["depends_on"]),
            }),
            require_src_exists: true,
            require_dst_exists: true,
            ..Default::default()
        },
    );
    for edge in ["subtask_of", "child_of", "step_of", "follows_selection"] {
        edge_rules_map.insert(
            edge.to_string(),
            EdgePolicyRule {
                acyclic: Some(AcyclicEdgeRule {
                    max_depth: DEFAULT_MAX_BFS_DEPTH,
                    max_visited: DEFAULT_MAX_BFS_VISITED,
                    reverse_kinds: Vec::new(),
                }),
                require_src_exists: true,
                require_dst_exists: true,
                ..Default::default()
            },
        );
    }
    let edge_rules = PolicyEdgeRulesDoc { rules: edge_rules_map };

    let state_machine = PolicyStateMachineDoc {
        machines: vec![StateMachineRule {
            kind: "task".to_string(),
            tag_prefix: "status:".to_string(),
            single_value: true,
            allowed_values: svec(&[
                "todo",
                "in_progress",
                "in_review",
                "approved",
                "blocked",
                "done",
                "cancelled",
            ]),
            require_incoming_edges: vec![
                RequireIncomingEdgesRule {
                    status: "approved".to_string(),
                    edge_kind: "approves".to_string(),
                    count_field: Some("required_approvals".to_string()),
                    default_count: 1,
                    blocking_edge_kinds: svec(&["requests_changes"]),
                    exempt_when_child_edge_kind: None,
                    bypass_roles: vec![PolicyRole::Owner],
                    collapse_by_controller: true,
                },
                RequireIncomingEdgesRule {
                    status: "done".to_string(),
                    edge_kind: "approves".to_string(),
                    count_field: Some("required_approvals".to_string()),
                    default_count: 1,
                    blocking_edge_kinds: svec(&["requests_changes"]),
                    exempt_when_child_edge_kind: Some("subtask_of".to_string()),
                    bypass_roles: vec![PolicyRole::Owner],
                    collapse_by_controller: true,
                },
            ],
            block_tags_while_open_edges: vec![BlockTagsWhileOpenEdgesRule {
                edge_kinds: svec(&["depends_on"]),
                reverse_edge_kinds: svec(&["blocks"]),
                blocked_tags: svec(&["status:in_progress", "status:in_review", "status:approved", "status:done"]),
                resolved_tags: svec(&["status:done", "status:cancelled"]),
                resolved_body_fields: BTreeMap::new(),
                bypass_roles: vec![PolicyRole::Owner],
            }],
            require_field_if_tag: Vec::new(),
            require_linked_node_or_field: Vec::new(),
        },
        StateMachineRule {
            kind: "queued_input".to_string(),
            tag_prefix: "status:".to_string(),
            single_value: true,
            allowed_values: svec(&["queued", "placed", "returned", "claimed", "kept"]),
            ..Default::default()
        },
        StateMachineRule {
            kind: "turn_checkpoint".to_string(),
            tag_prefix: "status:".to_string(),
            single_value: true,
            allowed_values: svec(&[
                "running",
                "parked",
                "resuming",
                "done",
                "aborted",
                "failed",
            ]),
            ..Default::default()
        },
        StateMachineRule {
            kind: "turn_signal".to_string(),
            tag_prefix: "status:".to_string(),
            single_value: true,
            allowed_values: svec(&["pending", "consumed", "expired"]),
            ..Default::default()
        },
        ],
    };

    PolicyDocBundle {
        protected_writes,
        rbac,
        graph_schema,
        table_rules,
        tag_rules,
        node_rules,
        edge_rules,
        state_machine,
    }
}

fn read_bounded_overlay_file(path: &Path) -> Result<String, String> {
    let meta = fs::metadata(path)
        .map_err(|e| format!("failed to stat overlay '{}': {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("overlay '{}' is not a regular file", path.display()));
    }
    if meta.len() > MAX_OVERLAY_FILE_BYTES {
        return Err(format!(
            "overlay '{}' exceeds maximum {} bytes",
            path.display(),
            MAX_OVERLAY_FILE_BYTES
        ));
    }
    let file = fs::File::open(path)
        .map_err(|e| format!("failed to open overlay '{}': {e}", path.display()))?;
    let mut raw = String::new();
    file.take(MAX_OVERLAY_FILE_BYTES + 1)
        .read_to_string(&mut raw)
        .map_err(|e| format!("failed to read overlay '{}': {e}", path.display()))?;
    if raw.len() as u64 > MAX_OVERLAY_FILE_BYTES {
        return Err(format!(
            "overlay '{}' exceeds maximum {} bytes",
            path.display(),
            MAX_OVERLAY_FILE_BYTES
        ));
    }
    Ok(raw)
}

fn parse_overlay_raw_map(path: &Path) -> Result<BTreeMap<String, Value>, String> {
    let raw = read_bounded_overlay_file(path)?;
    let is_toml = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("toml"));
    let root: Value = if is_toml {
        let tv: toml::Value = toml::from_str(&raw)
            .map_err(|e| format!("invalid TOML overlay '{}': {e}", path.display()))?;
        serde_json::to_value(tv).map_err(|e| e.to_string())?
    } else {
        serde_json::from_str(&raw)
            .map_err(|e| format!("invalid JSON overlay '{}': {e}", path.display()))?
    };

    let out = parse_policy_overlay_value(&root)
        .map_err(|e| format!("overlay '{}': {}", path.display(), e.message))?;
    for k in out.keys() {
        if !ALL_POLICY_NODE_IDS.contains(&k.as_str()) {
            return Err(format!(
                "overlay '{}' contains invalid policy key '{k}' (expected one of {})",
                path.display(),
                ALL_POLICY_NODE_IDS.join(", ")
            ));
        }
    }
    Ok(out)
}

fn extend_unique(dst: &mut Vec<String>, src: Vec<String>) {
    for item in src {
        if !dst.contains(&item) {
            dst.push(item);
        }
    }
}

/// Applies a trusted host/deployment `--extra-policy-file` overlay.
/// External package overlays must use [`impromptu_store::policy::apply_bundle_overlay_strict`].
fn apply_overlay_to_bundle(
    bundle: &mut PolicyDocBundle,
    overlay: BTreeMap<String, Value>,
    src_path: &Path,
) -> Result<(), String> {
    for (id, body) in overlay {
        let parse_err = |e: serde_json::Error| {
            format!("overlay '{}' failed schema for '{id}': {e}", src_path.display())
        };
        match id.as_str() {
            POLICY_PROTECTED_WRITES => {
                let ov: PolicyProtectedWritesDoc = serde_json::from_value(body).map_err(parse_err)?;
                if ov.replace_defaults {
                    bundle.protected_writes = ov;
                } else {
                    bundle.protected_writes.enforce_leases |= ov.enforce_leases;
                    bundle.protected_writes.protected_node_tags.extend(ov.protected_node_tags);
                    extend_unique(
                        &mut bundle.protected_writes.protected_node_id_prefixes,
                        ov.protected_node_id_prefixes,
                    );
                    extend_unique(
                        &mut bundle.protected_writes.protected_tag_prefixes,
                        ov.protected_tag_prefixes,
                    );
                    bundle.protected_writes.human_only_tables.extend(ov.human_only_tables);
                    bundle.protected_writes.self_pk_tables.extend(ov.self_pk_tables);
                    bundle
                        .protected_writes
                        .caller_subject_edge_kinds
                        .extend(ov.caller_subject_edge_kinds);
                    bundle.protected_writes.non_delegable_tags.extend(ov.non_delegable_tags);
                    extend_unique(
                        &mut bundle.protected_writes.delegable_tag_prefixes,
                        ov.delegable_tag_prefixes,
                    );
                    extend_unique(
                        &mut bundle.protected_writes.mutable_tag_prefixes,
                        ov.mutable_tag_prefixes,
                    );
                    extend_unique(
                        &mut bundle.protected_writes.store_mutable_tag_prefixes,
                        ov.store_mutable_tag_prefixes,
                    );
                    extend_unique(
                        &mut bundle.protected_writes.self_target_event_prefixes,
                        ov.self_target_event_prefixes,
                    );
                    bundle.protected_writes.isolated_edge_kinds.extend(ov.isolated_edge_kinds);
                }
            }
            POLICY_RBAC => {
                let ov: PolicyRbacDoc = serde_json::from_value(body).map_err(parse_err)?;
                if ov.tenancy.is_some() {
                    bundle.rbac.tenancy = ov.tenancy;
                }
                if ov.members_table.is_some() {
                    bundle.rbac.members_table = ov.members_table;
                }
                if ov.scope_acl_table.is_some() {
                    bundle.rbac.scope_acl_table = ov.scope_acl_table;
                }
                if ov.scope_acl_node_prefix.is_some() {
                    bundle.rbac.scope_acl_node_prefix = ov.scope_acl_node_prefix;
                }
                if ov.scope_tag_prefix.is_some() {
                    bundle.rbac.scope_tag_prefix = ov.scope_tag_prefix;
                }
                extend_unique(&mut bundle.rbac.scope_body_fields, ov.scope_body_fields);
                if ov.scope_node_id_prefix.is_some() {
                    bundle.rbac.scope_node_id_prefix = ov.scope_node_id_prefix;
                }
                if ov.scope_parent_edge_kind.is_some() {
                    bundle.rbac.scope_parent_edge_kind = ov.scope_parent_edge_kind;
                }
                if ov.scope_parent_body_field.is_some() {
                    bundle.rbac.scope_parent_body_field = ov.scope_parent_body_field;
                }
                bundle.rbac.scope_acl_rules.extend(ov.scope_acl_rules);
                if ov.scope_acl_manage_party.is_some() {
                    bundle.rbac.scope_acl_manage_party = ov.scope_acl_manage_party;
                }
                bundle.rbac.enforce_scope_acls |= ov.enforce_scope_acls;
                if ov.elevations_table.is_some() {
                    bundle.rbac.elevations_table = ov.elevations_table;
                }
                if ov.elevations_node_prefix.is_some() {
                    bundle.rbac.elevations_node_prefix = ov.elevations_node_prefix;
                }
                bundle.rbac.acl_tables.extend(ov.acl_tables);
                if ov.acl_manage_elevation.is_some() {
                    bundle.rbac.acl_manage_elevation = ov.acl_manage_elevation;
                }
                bundle.rbac.revoked_tags.extend(ov.revoked_tags);
                bundle.rbac.restricted_read_tables.extend(ov.restricted_read_tables);
                bundle.rbac.table_rules.extend(ov.table_rules);
                bundle.rbac.node_kind_rules.extend(ov.node_kind_rules);
                bundle.rbac.node_id_prefix_rules.extend(ov.node_id_prefix_rules);
                bundle.rbac.event_rules.extend(ov.event_rules);
                if ov.blob_ref.is_some() {
                    bundle.rbac.blob_ref = ov.blob_ref;
                }
                bundle.rbac.guest_allow_read_own_node |= ov.guest_allow_read_own_node;
                bundle.rbac.guest_read_allow_tags.extend(ov.guest_read_allow_tags);
                bundle.rbac.guest_write_allow_tags.extend(ov.guest_write_allow_tags);
                bundle.rbac.guest_write_allow_tables.extend(ov.guest_write_allow_tables);
            }
            POLICY_GRAPH_SCHEMA => {
                let ov: PolicyGraphSchemaDoc = serde_json::from_value(body).map_err(parse_err)?;
                bundle.graph_schema.enforce_registered_schemas |= ov.enforce_registered_schemas;
                bundle.graph_schema.require_non_empty_edge_kinds |= ov.require_non_empty_edge_kinds;
                extend_unique(&mut bundle.graph_schema.isolated_edge_kinds, ov.isolated_edge_kinds);
                for ns in ov.nodes {
                    if let Some(slot) =
                        bundle.graph_schema.nodes.iter_mut().find(|cur| cur.kind == ns.kind)
                    {
                        *slot = ns;
                    } else {
                        bundle.graph_schema.nodes.push(ns);
                    }
                }
                for es in ov.edges {
                    if let Some(slot) =
                        bundle.graph_schema.edges.iter_mut().find(|cur| cur.kind == es.kind)
                    {
                        *slot = es;
                    } else {
                        bundle.graph_schema.edges.push(es);
                    }
                }
            }
            POLICY_TABLE_RULES => {
                let ov: PolicyTableRulesDoc = serde_json::from_value(body).map_err(parse_err)?;
                bundle.table_rules.tables.extend(ov.tables);
            }
            POLICY_TAG_RULES => {
                let ov: PolicyTagRulesDoc = serde_json::from_value(body).map_err(parse_err)?;
                bundle.tag_rules.rules.extend(ov.rules);
            }
            POLICY_NODE_RULES => {
                let ov: PolicyNodeRulesDoc = serde_json::from_value(body).map_err(parse_err)?;
                bundle.node_rules.rules.extend(ov.rules);
            }
            POLICY_EDGE_RULES => {
                let ov: PolicyEdgeRulesDoc = serde_json::from_value(body).map_err(parse_err)?;
                bundle.edge_rules.rules.extend(ov.rules);
            }
            POLICY_STATE_MACHINE => {
                let ov: PolicyStateMachineDoc = serde_json::from_value(body).map_err(parse_err)?;
                for sm in ov.machines {
                    if let Some(cur) = bundle
                        .state_machine
                        .machines
                        .iter_mut()
                        .find(|m| m.kind == sm.kind && m.tag_prefix == sm.tag_prefix)
                    {
                        extend_unique(&mut cur.allowed_values, sm.allowed_values);
                        cur.require_incoming_edges.extend(sm.require_incoming_edges);
                        cur.block_tags_while_open_edges.extend(sm.block_tags_while_open_edges);
                        cur.require_field_if_tag.extend(sm.require_field_if_tag);
                        cur.require_linked_node_or_field.extend(sm.require_linked_node_or_field);
                    } else {
                        bundle.state_machine.machines.push(sm);
                    }
                }
            }
            other => {
                return Err(format!("unsupported policy doc '{other}' in '{}'", src_path.display()));
            }
        }
    }
    Ok(())
}

/// Composes the requested profile (`oss` only inside OSS `imp`) plus optional
/// `--extra-policy-file` overlays, and compiles the full bundle via
/// [`CompiledPolicyBundle::from_raw_docs`] so any invalid regex/glob/schema
/// fails closed before touching a Store.
pub fn compose_policy_docs(
    profile: &str,
    extra_policy_files: &[PathBuf],
) -> Result<BTreeMap<String, Value>, String> {
    let norm = profile.trim().to_ascii_lowercase();
    if norm != DEFAULT_SEED_PROFILE {
        return Err(format!(
            "unsupported policy profile '{profile}' (expected '{DEFAULT_SEED_PROFILE}'; pass host-specific overlays via --extra-policy-file)"
        ));
    }
    let mut bundle = build_oss_policy_bundle();
    for path in extra_policy_files {
        let overlay = parse_overlay_raw_map(path)?;
        apply_overlay_to_bundle(&mut bundle, overlay, path)?;
    }
    let raw_docs = bundle.to_raw_docs()?;
    CompiledPolicyBundle::from_raw_docs(&raw_docs)?;
    Ok(raw_docs)
}

pub(crate) fn normalized_tags(tags: &[String]) -> Vec<String> {
    let mut set = BTreeSet::new();
    for raw in tags {
        if let Ok(t) = normalize_tag(raw) {
            if !t.is_empty() {
                set.insert(t);
            }
        }
    }
    set.into_iter().collect()
}

/// Validates an optional `--owner` principal for `imp store seed` before any
/// Store open or mutation, returning the trimmed canonical `human:<id>`.
pub(crate) fn validate_seed_owner(
    owner: Option<&str>,
    multi_user: Option<bool>,
) -> Result<Option<&str>, String> {
    let Some(raw_owner) = owner else {
        return Ok(None);
    };
    if multi_user != Some(true) {
        return Err(
            "--owner requires --multi-user (seeding store_members switches the Store to shared multi-user mode)"
                .to_string(),
        );
    }
    let trimmed = raw_owner.trim();
    if trimmed.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
        return Err(format!(
            "--owner '{raw_owner}' cannot be the default single-user principal '{DEFAULT_HUMAN_PRINCIPAL}'"
        ));
    }
    // `is_human_principal` trims the suffix after `human:`, so also run
    // `validate_id` on the full trimmed principal to reject internal whitespace.
    if !is_human_principal(trimmed) || validate_id("--owner", trimmed).is_err() {
        return Err(format!("--owner '{raw_owner}' must be a canonical human:* principal"));
    }
    Ok(Some(trimmed))
}

/// Idempotently seeds all 8 `policy:*` nodes into `store` (and optionally sets
/// `multi_user` + seeds an active `owner` in `store_members`).
pub fn seed_policy_docs_into_store(
    store: &Store,
    caller: &Caller,
    docs: &BTreeMap<String, Value>,
    opts: &SeedApplyOpts,
) -> Result<StoreSeedReport, String> {
    let validated_owner = validate_seed_owner(opts.owner.as_deref(), opts.multi_user)?;
    if opts.multi_user == Some(true) && !opts.dry_run && !store.is_multi_user()? {
        if store.backend().is_remote_rpc() {
            return Err(
                "cannot flip store:meta multi_user=true over remote RPC; start target store with IMP_MULTI_USER=1 or seed the local store directly"
                    .to_string(),
            );
        }
        store.set_multi_user(true)?;
    }

    let expected_tags = vec!["policy".to_string()];
    let mut items = Vec::with_capacity(ALL_POLICY_NODE_IDS.len());
    let mut preconditions = Vec::new();
    let mut ops = Vec::new();
    let mut created = 0usize;
    let mut updated = 0usize;
    let mut unchanged = 0usize;

    for id in ALL_POLICY_NODE_IDS.iter().copied() {
        let body = docs
            .get(id)
            .ok_or_else(|| format!("missing composed policy document '{id}'"))?;
        let existing = store.node_get(id).map_err(|e| format!("node_get('{id}') failed: {e}"))?;
        let matches = existing.as_ref().is_some_and(|node| {
            !node.deleted && normalized_tags(&node.tags) == expected_tags && &node.body == body
        });
        if matches {
            unchanged += 1;
            items.push(SeedItemReport {
                id: id.to_string(),
                action: SeedItemAction::Unchanged,
                prev_version: existing.as_ref().map(|n| n.version),
            });
            continue;
        }
        let prev_version = existing.as_ref().map(|n| n.version);
        if prev_version.is_some() {
            updated += 1;
            items.push(SeedItemReport {
                id: id.to_string(),
                action: SeedItemAction::Update,
                prev_version,
            });
        } else {
            created += 1;
            items.push(SeedItemReport {
                id: id.to_string(),
                action: SeedItemAction::Create,
                prev_version: None,
            });
        }
        preconditions.push(Precondition::NodeVersion {
            id: id.to_string(),
            expected: prev_version.unwrap_or(0),
        });
        ops.push(CommitOp::PutNode {
            id: Some(id.to_string()),
            tags: expected_tags.clone(),
            owner: OMITTED_ACTOR.to_string(),
            body: body.clone(),
        });
    }

    if !opts.dry_run && !ops.is_empty() {
        store
            .commit_as(caller, &preconditions, &ops)
            .map_err(|e| format!("policy seed commit failed: {e}"))?;
    }

    let mut owner_seeded = None;
    if let Some(owner) = validated_owner {
        if !opts.dry_run {
            ensure_store_members_table(store)?;
            let existing_row = store.try_table_get_versioned::<StoreMember>(owner)?;
            let (needs_upsert, expected_ver) = match existing_row {
                Some(ref vr) => (
                    vr.record.role != StoreMemberRole::Owner.as_str()
                        || vr.record.status != StoreMemberStatus::Active.as_str(),
                    Some(vr.version),
                ),
                None => (true, None),
            };
            if needs_upsert {
                let now_ms = store.backend().now_ms();
                let mut member = StoreMember::new(
                    owner,
                    StoreMemberRole::Owner,
                    StoreMemberStatus::Active,
                    now_ms,
                );
                member.invited_by = Some(caller.principal.clone());
                store.table_put(caller, &member, expected_ver, false)?;
            }
        }
        owner_seeded = Some(owner.to_string());
    }

    Ok(StoreSeedReport {
        profile: opts.profile.clone(),
        dry_run: opts.dry_run,
        multi_user: opts.multi_user,
        owner_seeded,
        created,
        updated,
        unchanged,
        items,
    })
}

fn watcher_cursors_table_rule() -> TablePolicyRule {
    TablePolicyRule {
        pk_format: Some(TablePkFormat::CallerSelf),
        caller_col: Some("id".to_string()),
        allowed_columns: Some(sset(&["id", "last_seq", "updated_at"])),
        require_silent: Some(true),
        non_negative_cols: svec(&["last_seq"]),
        monotonic_max_cols: svec(&["last_seq"]),
        stamp_now_cols: svec(&["updated_at"]),
        ..Default::default()
    }
}

fn ui_read_markers_table_rule() -> TablePolicyRule {
    TablePolicyRule {
        pk_format: Some(TablePkFormat::SelfLengthPrefixed {
            prefix: "rm:".to_string(),
            principal_col: Some("principal".to_string()),
            scope_col: Some("scope_key".to_string()),
            id_col: Some("id".to_string()),
            max_scope_bytes: Some(impromptu_swarm::MAX_READ_MARKER_SCOPE_KEY_BYTES),
        }),
        caller_col: Some("principal".to_string()),
        allowed_ops: Some(vec![TableOpKind::Put]),
        allowed_columns: Some(sset(&["id", "principal", "scope_key", "last_read_seq"])),
        require_silent: Some(true),
        non_negative_cols: svec(&["last_read_seq"]),
        monotonic_max_cols: svec(&["last_read_seq"]),
        ..Default::default()
    }
}

fn legacy_watcher_cursors_table_rule() -> TablePolicyRule {
    TablePolicyRule {
        pk_format: Some(TablePkFormat::CompositeDelimited {
            delimiter: ":".to_string(),
            parts: vec![
                TablePkPart { col: "agent".to_string(), kind: PkPartKind::Caller },
                TablePkPart { col: "channel".to_string(), kind: PkPartKind::NonEmpty },
            ],
        }),
        caller_col: Some("agent".to_string()),
        acl_scope_col: Some(AclScopeColRule {
            col: "channel".to_string(),
            strip_prefix: Some("channel:".to_string()),
            require_read: true,
            require_write: false,
        }),
        non_negative_cols: svec(&["last_seq"]),
        monotonic_max_cols: svec(&["last_seq"]),
        stamp_now_cols: svec(&["updated_at_ms"]),
        ..Default::default()
    }
}

fn legacy_ui_read_markers_table_rule() -> TablePolicyRule {
    TablePolicyRule {
        pk_format: Some(TablePkFormat::SelfLengthPrefixed {
            prefix: "rm:".to_string(),
            principal_col: Some("principal".to_string()),
            scope_col: Some("scope".to_string()),
            id_col: Some("target_id".to_string()),
            max_scope_bytes: Some(256),
        }),
        caller_col: Some("principal".to_string()),
        target_node_checks: vec![TableTargetNodeCheck {
            col: "target_id".to_string(),
            must_exist: true,
            check_scope_acl_read: true,
            check_scope_acl_write: false,
            required_tags: Vec::new(),
        }],
        non_negative_cols: svec(&["last_seq"]),
        monotonic_max_cols: svec(&["last_seq"]),
        stamp_now_cols: svec(&["updated_at_ms"]),
        ..Default::default()
    }
}

/// Rewrites exact legacy-seeded `ui_read_markers` and `watcher_cursors` entries in a
/// `policy:table_rules` body (which injected a nonexistent `updated_at_ms` column) to match their
/// canonical ORM schemas, preserving all other and customized table rules.
pub fn migrate_legacy_table_rules_body(body: &Value) -> Option<Value> {
    let tables = body.get("tables")?.as_object()?;
    let mut updated_tables = None;
    let replacements = [
        ("ui_read_markers", legacy_ui_read_markers_table_rule(), ui_read_markers_table_rule()),
        ("watcher_cursors", legacy_watcher_cursors_table_rule(), watcher_cursors_table_rule()),
    ];
    for (name, legacy, canonical) in replacements {
        let Some(raw) = tables.get(name) else {
            continue;
        };
        let Ok(parsed) = serde_json::from_value::<TablePolicyRule>(raw.clone()) else {
            continue;
        };
        if parsed != legacy {
            continue;
        }
        let Ok(next_val) = serde_json::to_value(&canonical) else {
            continue;
        };
        updated_tables
            .get_or_insert_with(|| tables.clone())
            .insert(name.to_string(), next_val);
    }
    let next_tables = updated_tables?;
    let mut next_body = body.clone();
    next_body.as_object_mut()?.insert("tables".to_string(), Value::Object(next_tables));
    Some(next_body)
}

/// Idempotently upgrades an existing `policy:table_rules` node in place when it still carries the
/// exact legacy-seeded `ui_read_markers` or `watcher_cursors` rules (zero writes on unseeded,
/// already-migrated, or customized stores).
pub fn migrate_legacy_seeded_table_rules(store: &dyn StoreBackend) -> Result<bool, String> {
    let caller = Caller::store();
    for _ in 0..4 {
        let Some(node) = store
            .node_get(POLICY_TABLE_RULES)
            .map_err(|e| format!("node_get('{POLICY_TABLE_RULES}') failed: {e}"))?
            .filter(|n| !n.deleted)
        else {
            return Ok(false);
        };
        let Some(updated) = migrate_legacy_table_rules_body(&node.body) else {
            return Ok(false);
        };
        CompiledPolicyBundle::compile_policy_node(POLICY_TABLE_RULES, &updated)?;
        match store.commit_as(
            &caller,
            &[Precondition::NodeVersion {
                id: POLICY_TABLE_RULES.to_string(),
                expected: node.version,
            }],
            &[CommitOp::PutNode {
                id: Some(POLICY_TABLE_RULES.to_string()),
                tags: node.tags,
                owner: OMITTED_ACTOR.to_string(),
                body: updated,
            }],
        ) {
            Ok(_) => return Ok(true),
            Err(CommitError::PreconditionFailed(_)) => continue,
            Err(e) => return Err(format!("legacy {POLICY_TABLE_RULES} migration failed: {e}")),
        }
    }
    Err(format!("CAS contention migrating legacy {POLICY_TABLE_RULES}"))
}
