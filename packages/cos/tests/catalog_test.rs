use impromptu_core::pkg::{sha256_hex_bytes, TrustRing};
use impromptu_core::state::{
    CommitMeta, CommitOp, CommitProvenance, StoreBackend, StoreRead, StoreReadResult,
};
use impromptu_cos::{
    is_cos_scope_paused, reconcile_catalog, sweep_managed_triggers, ContributorSource,
    CosErrorCode, CosManagedTriggerMeta, CosSweepState, CosTimerSpec, CosTimerStore, TimerKind,
    TimerStatus, TriggerSleepReason, COS_MANAGED_CONFIG_KEY, COS_MANIFEST_FILE, COS_NAMESPACE,
    EDGE_KIND_USES_TRIGGER, MAX_COS_MANIFEST_BYTES, NODE_KIND_CRON_TRIGGER, NODE_KIND_LOOP_BINDING,
    NODE_KIND_LOOP_RUN, TAG_COS_MANAGED, TAG_STATUS_PAUSED,
};
use impromptu_store::policy::{
    apply_bundle_overlay_strict, commit_policy_bundle_cas, parse_policy_overlay_value,
    register_declarative_policy_pipeline, PolicyDocBundle, PolicyTenancyMode,
};
use impromptu_store::{
    Caller, ColSpec, ColType, MemoryBackend, SqlVal, Store, TableSpec, OMITTED_ACTOR,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use tempfile::tempdir;

const POLICY_OVERLAY_JSON: &str = include_str!("../protocol/policy.overlay.json");
const LOOP_DEF_SCHEMA_JSON: &str = include_str!("../state/schemas/loop_def.schema.json");
const TRIGGER_DEF_SCHEMA_JSON: &str = include_str!("../state/schemas/trigger_def.schema.json");

fn policy_store() -> Arc<Store> {
    let mem = Arc::new(MemoryBackend::new());
    let store = Store::from_backend(mem);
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

    let mut values = BTreeMap::new();
    values.insert("principal".into(), SqlVal::Text("human:carol".into()));
    values.insert("role".into(), SqlVal::Text("owner".into()));
    values.insert("status".into(), SqlVal::Text("active".into()));
    store
        .commit_with_meta(
            &Caller::store(),
            &[],
            &[CommitOp::TablePut {
                table: "store_members".into(),
                pk: SqlVal::Text("human:carol".into()),
                values,
                actor: OMITTED_ACTOR.into(),
                silent: false,
            }],
            CommitMeta {
                provenance: Some(CommitProvenance::Directive),
                ..Default::default()
            },
        )
        .expect("seed owner");

    let raw: Value = serde_json::from_str(POLICY_OVERLAY_JSON).expect("overlay json");
    let parsed = parse_policy_overlay_value(&raw).expect("parse overlay");
    let mut bundle = PolicyDocBundle::default();
    bundle.graph_schema.enforce_registered_schemas = true;
    bundle.graph_schema.require_non_empty_edge_kinds = true;
    bundle.graph_schema.nodes.push(
        serde_json::from_value(json!({ "kind": NODE_KIND_CRON_TRIGGER })).expect("cron schema"),
    );
    bundle.rbac.enabled = true;
    bundle.rbac.members_table = Some("store_members".into());
    bundle.rbac.tenancy = Some(PolicyTenancyMode::SingleUser {
        owner: "human:carol".into(),
    });
    apply_bundle_overlay_strict(&mut bundle, COS_NAMESPACE, &parsed).expect("apply overlay");
    commit_policy_bundle_cas(&store, &Caller::new("human:carol"), &bundle, true)
        .expect("commit policy bundle");
    Arc::new(store)
}

fn manifest_toml(
    provider: &str,
    title: &str,
    extra_tool: Option<&str>,
    tokens: i64,
    include_second: bool,
) -> String {
    let tools = match extra_tool {
        Some(t) => format!("[\"cos_step_return\", \"{t}\"]"),
        None => "[\"cos_step_return\"]".to_string(),
    };
    let mut s = format!(
        r#"schema_version = 1
provider = "{provider}"

[[triggers]]
id = "activity"
title = "Activity trigger"
listener_kind = "signal"
event_kinds = ["{provider}.updated"]
dedupe_key_template = "{provider}:{{scope}}:{{seq}}"

[[loops]]
id = "followup"
title = "{title}"
cardinality = "per_subject_key"
default_enabled = false
entry = "check"
start_triggers = ["{provider}.activity"]
acting_mode = "agent_self"
max_iterations = 4

[loops.budget]
tokens = {tokens}
cost_micros = 10000
steps = 10
agents = 1
global_repairs = 0
ttl_ms = 3600000
max_depth = 1

[[loops.steps]]
kind = "agent"
id = "check"
context_mode = "clear"
max_door = "read"
allowed_tools = {tools}
timeout_ms = 30000
allowed_next = []
allow_done = true
"#
    );
    if include_second {
        s.push_str(&format!(
            r#"
[[triggers]]
id = "daily"
title = "Daily tick"
listener_kind = "schedule"
event_kinds = ["cron.tick"]
schedule = "0 14 * * 1-5"
dedupe_key_template = "sched:{{scope}}:{{trigger_id}}:{{slot_ms}}"

[[loops]]
id = "digest"
title = "Daily digest"
cardinality = "singleton_per_scope"
default_enabled = false
entry = "scan"
start_triggers = ["{provider}.daily"]
acting_mode = "agent_self"
max_iterations = 2

[loops.budget]
tokens = 1000
cost_micros = 1000
steps = 4
agents = 0
global_repairs = 0
ttl_ms = 600000
max_depth = 0

[[loops.steps]]
kind = "probe"
id = "scan"
tool = "{provider}_list"
door = "read"
timeout_ms = 10000
allowed_next = []
allow_done = true
"#
        ));
    }
    s
}

fn write_pkg(root: &Path, name: &str, toml: &str) -> std::path::PathBuf {
    let dir = root.join(name);
    fs::create_dir_all(&dir).expect("mkdir");
    fs::write(dir.join(COS_MANIFEST_FILE), toml).expect("write cos.toml");
    dir
}

fn seed_managed_trigger(
    store: &Store,
    id: &str,
    pkg: &str,
    binding_id: Option<&str>,
    trigger_id: Option<&str>,
) {
    let mut meta = CosManagedTriggerMeta::new(pkg);
    meta.binding_id = binding_id.map(str::to_string);
    meta.trigger_id = trigger_id.map(str::to_string);
    let body = json!({
        "tenant_id": "default",
        "name": id.strip_prefix("cron_trigger:default:").unwrap_or(id),
        "source_kind": "schedule",
        "status": "active",
        "tags": [NODE_KIND_CRON_TRIGGER, "tenant:default", "source:schedule", "status:active"],
        "spec": {
            "name": id.strip_prefix("cron_trigger:default:").unwrap_or(id),
            "tenant_id": "default",
            "source_kind": "schedule",
            "status": "active",
            "every_secs": 300,
            "source_config": {
                COS_MANAGED_CONFIG_KEY: meta
            }
        }
    });
    store
        .commit_with_meta(
            &Caller::new("agent:cos"),
            &[],
            &[CommitOp::PutNode {
                id: Some(id.into()),
                tags: vec![
                    NODE_KIND_CRON_TRIGGER.into(),
                    TAG_COS_MANAGED.into(),
                    format!("cos:pkg:{pkg}"),
                    "status:active".into(),
                ],
                owner: "agent:cos".into(),
                body,
            }],
            CommitMeta {
                provenance: Some(CommitProvenance::Request),
                ..Default::default()
            },
        )
        .expect("seed managed trigger");
}

fn assert_matches_schema_keys(val: &Value, schema_raw: &str) {
    let schema: Value = serde_json::from_str(schema_raw).expect("schema");
    let obj = val.as_object().expect("json object");
    let props = schema["properties"].as_object().expect("properties");
    for req in schema["required"].as_array().expect("required") {
        let k = req.as_str().expect("req str");
        assert!(obj.contains_key(k), "missing required key '{k}' in {val}");
    }
    for k in obj.keys() {
        assert!(props.contains_key(k), "unexpected extra key '{k}' in {val}");
    }
}

fn assert_trigger_paused(store: &Store, id: &str, reason: TriggerSleepReason) {
    let node = store.node_get(id).unwrap().expect("trigger node");
    assert!(node.has_tag(TAG_STATUS_PAUSED), "tags={:?}", node.tags);
    assert!(!node.has_tag("status:active"), "tags={:?}", node.tags);
    assert_eq!(node.body["status"], "paused");
    assert_eq!(node.body["spec"]["status"], "paused");
    assert_eq!(
        node.body["spec"]["source_config"][COS_MANAGED_CONFIG_KEY]["sleep_reason"],
        reason.as_str()
    );
}

#[test]
fn reconciler_idempotency_schema_parity_and_orphan_retirement() {
    let store = policy_store();
    let tmp = tempdir().unwrap();
    let raw_v1 = manifest_toml("github", "Follow up", None, 5_000, true);
    let gh_dir = write_pkg(tmp.path(), "github", &raw_v1);
    let src = ContributorSource {
        name: "github".into(),
        version: "0.1.0".into(),
        ring: TrustRing::Ring1a,
        pkg_dir: Some(gh_dir.clone()),
        enabled: true,
        expected_cos_sha256: Some(sha256_hex_bytes(raw_v1.as_bytes())),
        verification_error: None,
    };

    let rep1 =
        reconcile_catalog(store.as_ref(), "agent:cos", true, std::slice::from_ref(&src), 1_000)
            .unwrap();
    assert!(rep1.diagnostics.is_empty(), "{:?}", rep1.diagnostics);
    assert_eq!(rep1.upserted_triggers, 2);
    assert_eq!(rep1.upserted_loops, 2);
    assert_eq!(rep1.upserted_edges, 2);

    let loop_node = store
        .node_get("cos:loop_def:github:followup")
        .unwrap()
        .expect("loop_def");
    assert!(loop_node.has_tag("status:available"));
    assert!(loop_node.has_tag("cos:cardinality:subject"));
    assert_eq!(loop_node.body["max_active_runs_per_scope"], 32);
    assert_matches_schema_keys(&loop_node.body, LOOP_DEF_SCHEMA_JSON);

    let trig_node = store
        .node_get("cos:trigger_def:github:activity")
        .unwrap()
        .expect("trigger_def");
    assert!(trig_node.has_tag("status:available"));
    assert_matches_schema_keys(&trig_node.body, TRIGGER_DEF_SCHEMA_JSON);

    let edges = match store
        .read(StoreRead::Edges {
            src: Some("cos:loop_def:github:followup".into()),
            dst: None,
            kind: Some(EDGE_KIND_USES_TRIGGER.into()),
        })
        .unwrap()
    {
        StoreReadResult::Edges(es) => es,
        other => panic!("unexpected: {other:?}"),
    };
    assert_eq!(edges.len(), 1);

    // Re-running unchanged performs 0 Store writes.
    let head_before = store.head_seq().unwrap();
    let rep2 = reconcile_catalog(store.as_ref(), "agent:cos", true, &[src], 2_000).unwrap();
    assert_eq!(rep2.writes_performed, 0);
    assert_eq!(rep2.unchanged_nodes, 4);
    assert_eq!(store.head_seq().unwrap(), head_before);

    // Seed a managed trigger & active run for the second loop, then remove it from cos.toml.
    seed_managed_trigger(
        &store,
        "cron_trigger:default:cos.proj.github.daily",
        "github",
        None,
        Some("github.daily"),
    );
    store
        .commit_with_meta(
            &Caller::new("agent:cos"),
            &[],
            &[CommitOp::PutNode {
                id: Some("cos:run:proj:github:digest:singleton".into()),
                tags: vec![NODE_KIND_LOOP_RUN.into(), "status:sleeping".into()],
                owner: "agent:cos".into(),
                body: json!({
                    "scope_id": "proj",
                    "loop_def_id": "cos:loop_def:github:digest",
                    "approved_sha256": "aaaa",
                    "acting_mode": "agent_self",
                    "epoch": 1,
                    "step_seq": 1,
                    "iteration": 1,
                    "last_fencing_token": 1,
                    "hwm_trust_class": "untrusted_external"
                }),
            }],
            CommitMeta {
                provenance: Some(CommitProvenance::Request),
                ..Default::default()
            },
        )
        .unwrap();

    let raw_v2 = manifest_toml("github", "Follow up", None, 5_000, false);
    fs::write(gh_dir.join(COS_MANIFEST_FILE), &raw_v2).unwrap();
    let src_v2 = ContributorSource {
        name: "github".into(),
        version: "0.2.0".into(),
        ring: TrustRing::Ring1a,
        pkg_dir: Some(gh_dir),
        enabled: true,
        expected_cos_sha256: Some(sha256_hex_bytes(raw_v2.as_bytes())),
        verification_error: None,
    };
    let rep3 =
        reconcile_catalog(store.as_ref(), "agent:cos", true, std::slice::from_ref(&src_v2), 3_000)
            .unwrap();
    assert!(rep3.diagnostics.is_empty(), "{:?}", rep3.diagnostics);
    assert_eq!(rep3.retired_triggers, 1);
    assert_eq!(rep3.retired_loops, 1);
    assert_eq!(rep3.paused_runs, 1);
    assert!(store
        .node_get("cos:trigger_def:github:daily")
        .unwrap()
        .unwrap()
        .has_tag("status:retired"));
    assert!(store
        .node_get("cos:loop_def:github:digest")
        .unwrap()
        .unwrap()
        .has_tag("status:retired"));
    assert_trigger_paused(
        &store,
        "cron_trigger:default:cos.proj.github.daily",
        TriggerSleepReason::Retired,
    );

    // Re-running after retirement is again 0 writes.
    let head_after = store.head_seq().unwrap();
    let rep4 = reconcile_catalog(store.as_ref(), "agent:cos", true, &[src_v2], 4_000).unwrap();
    assert_eq!(rep4.writes_performed, 0);
    assert_eq!(store.head_seq().unwrap(), head_after);
}

#[test]
fn reconciler_isolates_corrupt_symlink_oversized_irreducible_ring3b_and_tampered() {
    let store = policy_store();
    let tmp = tempdir().unwrap();

    let good_dir = write_pkg(tmp.path(), "goodpkg", &manifest_toml("goodpkg", "Ok", None, 1_000, false));
    let bad_toml_dir = write_pkg(tmp.path(), "badtoml", "not = [valid toml");
    let big_dir = write_pkg(tmp.path(), "bigpkg", &" ".repeat(MAX_COS_MANIFEST_BYTES + 1));
    let tainted_dir = write_pkg(
        tmp.path(),
        "taintedpkg",
        &manifest_toml("taintedpkg", "Nope", None, 1_000, false),
    );
    let tampered_dir = write_pkg(
        tmp.path(),
        "tamperedpkg",
        &manifest_toml("tamperedpkg", "Tampered", None, 1_000, false),
    );
    let irred_dir = write_pkg(
        tmp.path(),
        "irredpkg",
        r#"schema_version = 1
provider = "irredpkg"
[[triggers]]
id = "t"
title = "T"
listener_kind = "signal"
event_kinds = ["irredpkg.ev"]
dedupe_key_template = "k:{seq}"
[[loops]]
id = "l"
title = "L"
cardinality = "per_subject_key"
entry = "e"
start_triggers = ["irredpkg.t"]
max_iterations = 3
[loops.budget]
tokens = 100
cost_micros = 100
steps = 4
agents = 0
global_repairs = 0
ttl_ms = 60000
max_depth = 0
[[loops.steps]]
kind = "probe"
id = "e"
tool = "p"
door = "read"
timeout_ms = 1000
allowed_next = ["a", "b"]
[[loops.steps]]
kind = "probe"
id = "a"
loop_header = true
tool = "p"
door = "read"
timeout_ms = 1000
allowed_next = ["b"]
allow_done = true
[[loops.steps]]
kind = "probe"
id = "b"
loop_header = true
tool = "p"
door = "read"
timeout_ms = 1000
allowed_next = ["a"]
"#,
    );

    let sym_dir = tmp.path().join("sympkg");
    fs::create_dir_all(&sym_dir).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(
        good_dir.join(COS_MANIFEST_FILE),
        sym_dir.join(COS_MANIFEST_FILE),
    )
    .unwrap();

    seed_managed_trigger(&store, "cron_trigger:default:cos.p.goodpkg.t", "goodpkg", None, None);
    seed_managed_trigger(&store, "cron_trigger:default:cos.p.badtoml.t", "badtoml", None, None);

    let timers = CosTimerStore::new(store.clone(), "agent:cos");
    timers.ensure_table().unwrap();
    timers
        .arm(
            &CosTimerSpec {
                timer_id: "tm-bad".into(),
                scope_id: "p".into(),
                provider_pkg: "badtoml".into(),
                run_id: "cos:run:p:badtoml:l:1".into(),
                epoch: 1,
                step_seq: 1,
                kind: TimerKind::GotoDelay,
                due_at_ms: 1_000,
            },
            100,
        )
        .unwrap();

    let mk = |name: &str, ring: TrustRing, dir: std::path::PathBuf| ContributorSource {
        name: name.into(),
        version: "0.1.0".into(),
        ring,
        pkg_dir: Some(dir),
        enabled: true,
        expected_cos_sha256: None,
        verification_error: None,
    };
    let mut tampered = mk("tamperedpkg", TrustRing::Ring2, tampered_dir);
    tampered.expected_cos_sha256 = Some("0".repeat(64));

    let contributors = vec![
        mk("goodpkg", TrustRing::Ring1a, good_dir),
        mk("badtoml", TrustRing::Ring2, bad_toml_dir),
        mk("bigpkg", TrustRing::Ring2, big_dir),
        mk("taintedpkg", TrustRing::Ring3b, tainted_dir),
        mk("irredpkg", TrustRing::Ring2, irred_dir),
        tampered,
        #[cfg(unix)]
        mk("sympkg", TrustRing::Ring2, sym_dir),
    ];

    let rep = reconcile_catalog(store.as_ref(), "agent:cos", true, &contributors, 500).unwrap();
    assert_eq!(rep.upserted_loops, 1);
    assert_eq!(rep.upserted_triggers, 1);
    assert!(store
        .node_get("cos:loop_def:goodpkg:followup")
        .unwrap()
        .is_some());
    assert!(store
        .node_get("cron_trigger:default:cos.p.goodpkg.t")
        .unwrap()
        .unwrap()
        .has_tag("status:active"));

    let codes: BTreeMap<&str, CosErrorCode> = rep
        .diagnostics
        .iter()
        .map(|d| (d.provider_pkg.as_str(), d.error.code))
        .collect();
    assert_eq!(codes.get("badtoml"), Some(&CosErrorCode::ParseError));
    assert_eq!(codes.get("bigpkg"), Some(&CosErrorCode::ManifestTooLarge));
    assert_eq!(codes.get("taintedpkg"), Some(&CosErrorCode::TaintBlocked));
    assert_eq!(codes.get("irredpkg"), Some(&CosErrorCode::IrreducibleGraph));
    assert_eq!(codes.get("tamperedpkg"), Some(&CosErrorCode::SealMismatch));
    #[cfg(unix)]
    assert_eq!(codes.get("sympkg"), Some(&CosErrorCode::TaintBlocked));

    assert_trigger_paused(
        &store,
        "cron_trigger:default:cos.p.badtoml.t",
        TriggerSleepReason::ProviderInvalid,
    );
    assert_eq!(timers.get("tm-bad").unwrap().unwrap().status, TimerStatus::Paused);
    assert!(timers.claim_due(5_000, 10, false).unwrap().is_empty());
}

#[test]
fn ec7_sha256_drift_ring2_and_ring1a_widening_preserves_human_only_fields() {
    let store = policy_store();
    let tmp = tempdir().unwrap();

    // 1. Ring2 contributor: discovered pending_approval, approved by human:carol,
    //    then upgraded with an extra allowed_tool -> moves back to pending_approval
    //    and pauses binding, active run, and managed trigger while preserving human_only_fields.
    let r2_v1 = manifest_toml("acme", "Acme v1", None, 2_000, false);
    let r2_sha1 = sha256_hex_bytes(r2_v1.as_bytes());
    let r2_dir = write_pkg(tmp.path(), "acme", &r2_v1);
    let r2_src = ContributorSource {
        name: "acme".into(),
        version: "0.1.0".into(),
        ring: TrustRing::Ring2,
        pkg_dir: Some(r2_dir.clone()),
        enabled: true,
        expected_cos_sha256: None,
        verification_error: None,
    };

    let r1_v1 = manifest_toml("tasks", "Tasks v1", None, 2_000, false);
    let r1_dir = write_pkg(tmp.path(), "tasks", &r1_v1);
    let r1_src = ContributorSource {
        name: "tasks".into(),
        version: "0.1.0".into(),
        ring: TrustRing::Ring1a,
        pkg_dir: Some(r1_dir.clone()),
        enabled: true,
        expected_cos_sha256: None,
        verification_error: None,
    };

    reconcile_catalog(
        store.as_ref(),
        "agent:cos",
        true,
        &[r2_src.clone(), r1_src.clone()],
        1_000,
    )
    .unwrap();
    assert!(store
        .node_get("cos:loop_def:acme:followup")
        .unwrap()
        .unwrap()
        .has_tag("status:pending_approval"));

    // Human approves acme loop_def + creates active bindings and runs for both.
    store
        .commit_with_meta(
            &Caller::new("human:carol"),
            &[],
            &[
                CommitOp::PatchNode {
                    id: "cos:loop_def:acme:followup".into(),
                    patch: json!({
                        "approved_by": "human:carol",
                        "approved_sha256": r2_sha1
                    }),
                    actor: "human:carol".into(),
                },
                CommitOp::RemoveTags {
                    id: "cos:loop_def:acme:followup".into(),
                    tags: vec!["status:pending_approval".into()],
                    actor: "human:carol".into(),
                },
                CommitOp::AddTags {
                    id: "cos:loop_def:acme:followup".into(),
                    tags: vec!["status:available".into()],
                    actor: "human:carol".into(),
                },
                CommitOp::PutNode {
                    id: Some("cos:binding:proj:acme:followup".into()),
                    tags: vec![NODE_KIND_LOOP_BINDING.into(), "status:active".into()],
                    owner: "human:carol".into(),
                    body: json!({
                        "loop_def_id": "cos:loop_def:acme:followup",
                        "enabled": true,
                        "approved_by": "human:carol",
                        "approved_sha256": r2_sha1,
                        "stage_policy": "always_review"
                    }),
                },
                CommitOp::PutNode {
                    id: Some("cos:binding:proj:tasks:followup".into()),
                    tags: vec![NODE_KIND_LOOP_BINDING.into(), "status:active".into()],
                    owner: "human:carol".into(),
                    body: json!({
                        "loop_def_id": "cos:loop_def:tasks:followup",
                        "enabled": true,
                        "approved_by": "human:carol"
                    }),
                },
            ],
            CommitMeta {
                provenance: Some(CommitProvenance::Directive),
                ..Default::default()
            },
        )
        .expect("human approval");

    store
        .commit_with_meta(
            &Caller::new("agent:cos"),
            &[],
            &[CommitOp::PutNode {
                id: Some("cos:run:proj:acme:followup:1".into()),
                tags: vec![NODE_KIND_LOOP_RUN.into(), "status:running".into()],
                owner: "agent:cos".into(),
                body: json!({
                    "scope_id": "proj",
                    "loop_def_id": "cos:loop_def:acme:followup",
                    "approved_sha256": r2_sha1,
                    "acting_mode": "agent_self",
                    "epoch": 1,
                    "step_seq": 2,
                    "iteration": 1,
                    "last_fencing_token": 3,
                    "hwm_trust_class": "untrusted_external"
                }),
            }],
            CommitMeta {
                provenance: Some(CommitProvenance::Request),
                ..Default::default()
            },
        )
        .unwrap();
    seed_managed_trigger(
        &store,
        "cron_trigger:default:cos.proj.acme.followup",
        "acme",
        Some("cos:binding:proj:acme:followup"),
        None,
    );
    seed_managed_trigger(
        &store,
        "cron_trigger:default:cos.proj.tasks.followup",
        "tasks",
        Some("cos:binding:proj:tasks:followup"),
        None,
    );

    // Unchanged re-run keeps human approval and performs 0 writes.
    let noop = reconcile_catalog(
        store.as_ref(),
        "agent:cos",
        true,
        &[r2_src.clone(), r1_src.clone()],
        1_500,
    )
    .unwrap();
    assert_eq!(noop.writes_performed, 0);

    // Ring2 adds a tool; Ring1a only edits title (non-widening).
    fs::write(
        r2_dir.join(COS_MANIFEST_FILE),
        manifest_toml("acme", "Acme v2", Some("acme_read_extra"), 2_000, false),
    )
    .unwrap();
    fs::write(
        r1_dir.join(COS_MANIFEST_FILE),
        manifest_toml("tasks", "Tasks v1 renamed", None, 2_000, false),
    )
    .unwrap();
    let drift = reconcile_catalog(
        store.as_ref(),
        "agent:cos",
        true,
        &[r2_src.clone(), r1_src.clone()],
        2_000,
    )
    .unwrap();
    assert!(drift.diagnostics.is_empty(), "{:?}", drift.diagnostics);
    assert_eq!(drift.drifted_bindings, 1);
    assert_eq!(drift.paused_runs, 1);

    let acme_def = store.node_get("cos:loop_def:acme:followup").unwrap().unwrap();
    assert!(acme_def.has_tag("status:pending_approval"));
    assert_eq!(acme_def.body["approved_by"], "human:carol");
    assert_eq!(acme_def.body["approved_sha256"], r2_sha1);
    let acme_binding = store.node_get("cos:binding:proj:acme:followup").unwrap().unwrap();
    assert!(acme_binding.has_tag("status:pending_approval"));
    assert_eq!(acme_binding.body["enabled"], true);
    let acme_run = store.node_get("cos:run:proj:acme:followup:1").unwrap().unwrap();
    assert!(acme_run.has_tag(TAG_STATUS_PAUSED));
    assert_eq!(acme_run.body["pause_reason"], "pending_approval");
    assert_trigger_paused(
        &store,
        "cron_trigger:default:cos.proj.acme.followup",
        TriggerSleepReason::PendingApproval,
    );

    // Ring1a non-widening stayed active.
    assert!(store
        .node_get("cos:binding:proj:tasks:followup")
        .unwrap()
        .unwrap()
        .has_tag("status:active"));
    assert!(store
        .node_get("cron_trigger:default:cos.proj.tasks.followup")
        .unwrap()
        .unwrap()
        .has_tag("status:active"));

    // Ring1a widening (raised token budget) pauses binding & trigger to pending_approval.
    fs::write(
        r1_dir.join(COS_MANIFEST_FILE),
        manifest_toml("tasks", "Tasks v2", None, 9_000, false),
    )
    .unwrap();
    let widen =
        reconcile_catalog(store.as_ref(), "agent:cos", true, &[r2_src, r1_src], 3_000).unwrap();
    assert!(widen.diagnostics.is_empty(), "{:?}", widen.diagnostics);
    assert_eq!(widen.drifted_bindings, 1);
    assert!(store
        .node_get("cos:binding:proj:tasks:followup")
        .unwrap()
        .unwrap()
        .has_tag("status:pending_approval"));
    assert_trigger_paused(
        &store,
        "cron_trigger:default:cos.proj.tasks.followup",
        TriggerSleepReason::PendingApproval,
    );
}

#[test]
fn ec7_disable_contributor_and_cos_atomic_sweep_and_scope_policy() {
    let store = policy_store();
    let tmp = tempdir().unwrap();

    // 0-DDL sweep when cos_timers does not exist and no cos:managed triggers exist.
    let empty_sweep =
        sweep_managed_triggers(store.as_ref(), "agent:cos", &CosSweepState::cos_disabled(), 100)
            .unwrap();
    assert_eq!(empty_sweep.writes_performed, 0);

    let gh_dir = write_pkg(tmp.path(), "github", &manifest_toml("github", "GH", None, 1_000, false));
    let tk_dir = write_pkg(tmp.path(), "tasks", &manifest_toml("tasks", "TK", None, 1_000, false));
    let mut gh = ContributorSource {
        name: "github".into(),
        version: "0.1.0".into(),
        ring: TrustRing::Ring1a,
        pkg_dir: Some(gh_dir),
        enabled: true,
        expected_cos_sha256: None,
        verification_error: None,
    };
    let tk = ContributorSource {
        name: "tasks".into(),
        version: "0.1.0".into(),
        ring: TrustRing::Ring1a,
        pkg_dir: Some(tk_dir),
        enabled: true,
        expected_cos_sha256: None,
        verification_error: None,
    };
    seed_managed_trigger(&store, "cron_trigger:default:cos.p.github.a", "github", None, None);
    seed_managed_trigger(&store, "cron_trigger:default:cos.p.tasks.a", "tasks", None, None);

    reconcile_catalog(store.as_ref(), "agent:cos", true, &[gh.clone(), tk.clone()], 200).unwrap();

    // Disable github only: github defs -> provider_disabled, github trigger paused, tasks kept active.
    gh.enabled = false;
    let rep =
        reconcile_catalog(store.as_ref(), "agent:cos", true, &[gh.clone(), tk.clone()], 300)
            .unwrap();
    assert_eq!(rep.disabled_loops, 1);
    assert_eq!(rep.disabled_triggers, 1);
    assert_eq!(rep.sweep.paused_triggers, vec!["cron_trigger:default:cos.p.github.a"]);
    assert_eq!(rep.sweep.active_triggers_kept, 1);
    assert_eq!(rep.sweep.writes_performed, 1);
    assert!(store
        .node_get("cos:loop_def:github:followup")
        .unwrap()
        .unwrap()
        .has_tag("status:provider_disabled"));
    assert_trigger_paused(
        &store,
        "cron_trigger:default:cos.p.github.a",
        TriggerSleepReason::ProviderDisabled,
    );
    assert!(store
        .node_get("cron_trigger:default:cos.p.tasks.a")
        .unwrap()
        .unwrap()
        .has_tag("status:active"));

    // Disable cos itself: tasks def stays inert (available), all cos:managed triggers paused atomically.
    let off = reconcile_catalog(store.as_ref(), "agent:cos", false, &[gh, tk], 400).unwrap();
    assert_eq!(off.sweep.writes_performed, 1);
    assert!(store
        .node_get("cos:loop_def:tasks:followup")
        .unwrap()
        .unwrap()
        .has_tag("status:available"));
    assert_trigger_paused(
        &store,
        "cron_trigger:default:cos.p.github.a",
        TriggerSleepReason::CosDisabled,
    );
    assert_trigger_paused(
        &store,
        "cron_trigger:default:cos.p.tasks.a",
        TriggerSleepReason::CosDisabled,
    );

    // Per-Scope CoS policy slice (`policy:scope:<id>:cos`) read on raw MemoryBackend.
    let mem = MemoryBackend::new();
    assert!(!is_cos_scope_paused(&mem, "proj-alpha").unwrap());
    mem.commit(
        &[],
        &[CommitOp::PutNode {
            id: Some("policy:scope:proj-alpha:cos".into()),
            tags: vec!["policy".into()],
            owner: "human:carol".into(),
            body: json!({ "paused": true }),
        }],
    )
    .unwrap();
    assert!(is_cos_scope_paused(&mem, "proj-alpha").unwrap());
    mem.commit(
        &[],
        &[CommitOp::PutNode {
            id: Some("policy:scope:proj-alpha:cos".into()),
            tags: vec!["policy".into()],
            owner: "human:carol".into(),
            body: json!({ "paused": "yes" }),
        }],
    )
    .unwrap();
    assert_eq!(
        is_cos_scope_paused(&mem, "proj-alpha").unwrap_err().code,
        CosErrorCode::PolicyViolation
    );

    // Typed CosScopePolicy tighten-only intersection & fail-closed validation.
    for bad in [
        json!({ "paused": null }),
        json!({ "unknown_key": true }),
        json!({ "min_cooldown_ms": 0 }),
        json!({ "max_consecutive_errors": 4 }),
        json!({ "max_iterations_per_24h": 0 }),
        json!({ "scope_id": "other-scope" }),
        json!({ "__proto__": {} }),
    ] {
        mem.commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("policy:scope:proj-alpha:cos".into()),
                tags: vec!["policy".into()],
                owner: "human:carol".into(),
                body: bad.clone(),
            }],
        )
        .unwrap();
        let err = impromptu_cos::read_cos_scope_policy(&mem, "proj-alpha")
            .expect_err(&format!("expected fail-closed for {bad}"));
        assert_eq!(err.code, CosErrorCode::PolicyViolation);
    }
    mem.commit(
        &[],
        &[CommitOp::PutNode {
            id: Some("policy:scope:proj-alpha:cos".into()),
            tags: vec!["policy".into()],
            owner: "human:carol".into(),
            body: json!({
                "paused": false,
                "scope_id": "proj-alpha",
                "min_cooldown_ms": 5_000,
                "max_active_runs_per_loop": 2,
                "max_iterations_per_24h": 6,
                "max_consecutive_errors": 2
            }),
        }],
    )
    .unwrap();
    let snap = impromptu_cos::read_cos_scope_policy(&mem, "proj-alpha").unwrap();
    assert_eq!(snap.policy.effective_min_cooldown_ms(60_000), 60_000);
    assert_eq!(snap.policy.effective_max_active_runs(32), 2);
    assert_eq!(snap.policy.effective_max_iterations_per_24h(Some(24)), Some(6));
    assert_eq!(snap.policy.effective_max_consecutive_errors(3), 2);
}

#[test]
fn single_retired_or_drifted_loop_pauses_its_armed_timers_only() {
    let store = policy_store();
    let tmp = tempdir().unwrap();
    let pkg_dir = tmp.path().join("github");
    fs::create_dir_all(&pkg_dir).unwrap();
    let v1 = manifest_toml("github", "Followup v1", None, 5_000, true);
    fs::write(pkg_dir.join(COS_MANIFEST_FILE), &v1).unwrap();
    let sha1 = sha256_hex_bytes(v1.as_bytes());
    let src = ContributorSource {
        name: "github".into(),
        version: "0.1.0".into(),
        ring: TrustRing::Ring1a,
        pkg_dir: Some(pkg_dir.clone()),
        enabled: true,
        expected_cos_sha256: None,
        verification_error: None,
    };
    reconcile_catalog(store.as_ref(), "agent:cos", true, std::slice::from_ref(&src), 1_000)
        .unwrap();

    // Seed two active runs (followup + digest) and one armed timer for each.
    let run_followup = "cos:run:proj:github:followup:1";
    let run_digest = "cos:run:proj:github:digest:singleton";
    for (rid, lid) in [
        (run_followup, "cos:loop_def:github:followup"),
        (run_digest, "cos:loop_def:github:digest"),
    ] {
        store
            .commit_with_meta(
                &Caller::new("agent:cos"),
                &[],
                &[CommitOp::PutNode {
                    id: Some(rid.into()),
                    tags: vec![NODE_KIND_LOOP_RUN.into(), "status:sleeping".into()],
                    owner: "agent:cos".into(),
                    body: json!({
                        "scope_id": "proj",
                        "loop_def_id": lid,
                        "approved_sha256": sha1,
                        "acting_mode": "agent_self",
                        "epoch": 1,
                        "step_seq": 1,
                        "iteration": 1,
                        "last_fencing_token": 1,
                        "hwm_trust_class": "internal_tool"
                    }),
                }],
                CommitMeta {
                    provenance: Some(CommitProvenance::Request),
                    ..Default::default()
                },
            )
            .unwrap();
    }
    let timers = CosTimerStore::new(store.clone(), "agent:cos");
    timers.ensure_table().unwrap();
    for (tid, rid) in [("t-followup", run_followup), ("t-digest", run_digest)] {
        timers
            .arm(
                &CosTimerSpec {
                    timer_id: tid.into(),
                    scope_id: "proj".into(),
                    provider_pkg: "github".into(),
                    run_id: rid.into(),
                    epoch: 1,
                    step_seq: 1,
                    kind: TimerKind::GotoDelay,
                    due_at_ms: 50_000,
                },
                1_000,
            )
            .unwrap();
    }

    // 1. Retire `digest` while keeping `github` enabled and `followup` unchanged.
    let v2 = manifest_toml("github", "Followup v1", None, 5_000, false);
    fs::write(pkg_dir.join(COS_MANIFEST_FILE), &v2).unwrap();
    let rep =
        reconcile_catalog(store.as_ref(), "agent:cos", true, std::slice::from_ref(&src), 2_000)
            .unwrap();
    assert_eq!(rep.retired_loops, 1);
    assert_eq!(rep.paused_runs, 1);
    assert_eq!(rep.sweep.paused_timers, 1);
    let td = timers.get("t-digest").unwrap().unwrap();
    assert_eq!(td.status, TimerStatus::Paused);
    assert_eq!(td.pause_reason.as_deref(), Some("retired"));
    let tf = timers.get("t-followup").unwrap().unwrap();
    assert_eq!(tf.status, TimerStatus::Armed, "healthy sibling stays armed");

    // 2. Widen `followup` (adds a tool -> pending_approval) while `github` stays enabled.
    let v3 = manifest_toml("github", "Followup v2", Some("github_issue_get"), 5_000, false);
    fs::write(pkg_dir.join(COS_MANIFEST_FILE), &v3).unwrap();
    let rep2 =
        reconcile_catalog(store.as_ref(), "agent:cos", true, std::slice::from_ref(&src), 3_000)
            .unwrap();
    assert_eq!(rep2.paused_runs, 1);
    assert_eq!(rep2.sweep.paused_timers, 1);
    let tf2 = timers.get("t-followup").unwrap().unwrap();
    assert_eq!(tf2.status, TimerStatus::Paused);
    assert_eq!(tf2.pause_reason.as_deref(), Some("pending_approval"));
}

#[test]
fn c4_dynamic_cos_contributor_boundary_and_live_rpc_peer() {
    use impromptu_core::pkg::SlotKind;
    use impromptu_core::rpc::{RpcError, RpcErrorCode, RpcPeer, RpcRegistry};
    use impromptu_core::tool::DoorClass;
    use impromptu_cos::{
        cos_contributor_methods, discover_contributor_via_rpc, discover_contributors_with,
        is_allowed_contributor_slot, probe_contributor_via_rpc, reconcile_catalog_with_discovery,
        validate_dynamic_list_defs_response, validate_probe_request, validate_probe_response,
        CosContributorListDefsReq, CosContributorListDefsResp, CosContributorProbeReq,
        CosContributorProbeResp, DynamicContributorSource, DEFAULT_CONTRIBUTOR_RPC_TIMEOUT_MS,
        MAX_CONTRIBUTOR_RPC_TIMEOUT_MS, METHOD_COS_CONTRIBUTOR_LIST_DEFS,
        METHOD_COS_CONTRIBUTOR_PROBE,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    let specs = cos_contributor_methods();
    assert_eq!(specs.len(), 2);
    for spec in &specs {
        spec.validate().expect("valid MethodSpec");
    }

    assert!(is_allowed_contributor_slot(None));
    assert!(is_allowed_contributor_slot(Some(SlotKind::Protocol)));
    assert!(is_allowed_contributor_slot(Some(SlotKind::Tool)));
    for bad_slot in [SlotKind::State, SlotKind::Agent, SlotKind::Ui, SlotKind::Skill] {
        assert!(!is_allowed_contributor_slot(Some(bad_slot)));
    }

    let valid_toml = manifest_toml("acme", "Acme v1", None, 2_000, false);
    let valid_resp = json!({
        "contract_version": 1,
        "door": "read",
        "manifest_toml": valid_toml,
    });

    // Pre-RPC rejections: Ring3b, Ring0, bad slot, non-read door, bad version, bad timeout.
    let mut bad_slot = DynamicContributorSource::new("badslot", "0.1.0", TrustRing::Ring2);
    bad_slot.slot = Some(SlotKind::Agent);
    let mut bad_door = DynamicContributorSource::new("baddoor", "0.1.0", TrustRing::Ring2);
    bad_door.declared_door = DoorClass::TwoWay;
    let mut bad_ver = DynamicContributorSource::new("badver", "0.1.0", TrustRing::Ring2);
    bad_ver.contract_version = 2;
    let mut bad_timeout = DynamicContributorSource::new("badto", "0.1.0", TrustRing::Ring2);
    bad_timeout.timeout_ms = MAX_CONTRIBUTOR_RPC_TIMEOUT_MS + 1;
    let mut disabled = DynamicContributorSource::new("off", "0.1.0", TrustRing::Ring2);
    disabled.enabled = false;
    let good = DynamicContributorSource::new("acme", "0.1.0", TrustRing::Ring2);
    let mut seen_calls = Vec::new();

    let disc = discover_contributors_with(
        &[
            DynamicContributorSource::new("tainted", "0.1.0", TrustRing::Ring3b),
            DynamicContributorSource::new("kernel", "0.1.0", TrustRing::Ring0),
            bad_slot,
            bad_door,
            bad_ver,
            bad_timeout,
            disabled,
            good.clone(),
        ],
        |src, method, _params, timeout| {
            seen_calls.push((src.name.clone(), method.to_string(), timeout));
            Ok(valid_resp.clone())
        },
    );
    assert_eq!(
        seen_calls,
        vec![(
            "acme".to_string(),
            METHOD_COS_CONTRIBUTOR_LIST_DEFS.to_string(),
            Duration::from_millis(DEFAULT_CONTRIBUTOR_RPC_TIMEOUT_MS),
        )],
        "tainted/invalid/disabled peers must never be invoked over RPC"
    );
    assert_eq!(disc.contributors.len(), 1);
    let diag_codes: BTreeMap<String, CosErrorCode> = disc
        .diagnostics
        .iter()
        .map(|d| (d.provider_pkg.clone(), d.error.code))
        .collect();
    assert_eq!(diag_codes.get("tainted"), Some(&CosErrorCode::TaintBlocked));
    assert_eq!(
        diag_codes.get("kernel"),
        Some(&CosErrorCode::InvalidTrustRing)
    );
    assert_eq!(
        diag_codes.get("badslot"),
        Some(&CosErrorCode::PolicyViolation)
    );
    assert_eq!(
        diag_codes.get("baddoor"),
        Some(&CosErrorCode::PolicyViolation)
    );
    assert_eq!(
        diag_codes.get("badver"),
        Some(&CosErrorCode::UnsupportedVersion)
    );
    assert_eq!(diag_codes.get("badto"), Some(&CosErrorCode::OutOfBounds));

    // Response boundary: > 64 KiB, deny_unknown_fields (envelope & TOML), proto key,
    // non-read response door, provider mismatch, irreducible graph, seal mismatch.
    let oversized = format!("{valid_toml}\n# {}", "x".repeat(MAX_COS_MANIFEST_BYTES));
    assert_eq!(
        validate_dynamic_list_defs_response(
            &good,
            &json!({ "contract_version": 1, "door": "read", "manifest_toml": oversized }),
        )
        .unwrap_err()
        .code,
        CosErrorCode::ManifestTooLarge
    );
    assert_eq!(
        validate_dynamic_list_defs_response(
            &good,
            &json!({
                "contract_version": 1,
                "door": "read",
                "provider_ring": "ring1a",
                "manifest_toml": valid_toml,
            }),
        )
        .unwrap_err()
        .code,
        CosErrorCode::ParseError
    );
    assert_eq!(
        validate_dynamic_list_defs_response(
            &good,
            &json!({
                "contract_version": 1,
                "door": "read",
                "manifest_toml": format!("provider_ring = \"ring1a\"\n{valid_toml}"),
            }),
        )
        .unwrap_err()
        .code,
        CosErrorCode::ParseError
    );
    assert_eq!(
        validate_dynamic_list_defs_response(
            &good,
            &json!({
                "contract_version": 1,
                "door": "read",
                "__proto__": {},
                "manifest_toml": valid_toml,
            }),
        )
        .unwrap_err()
        .code,
        CosErrorCode::PolicyViolation
    );
    assert_eq!(
        validate_dynamic_list_defs_response(
            &good,
            &json!({ "contract_version": 1, "door": "one_way", "manifest_toml": valid_toml }),
        )
        .unwrap_err()
        .code,
        CosErrorCode::PolicyViolation
    );
    assert_eq!(
        validate_dynamic_list_defs_response(
            &good,
            &json!({
                "contract_version": 1,
                "door": "read",
                "manifest_toml": manifest_toml("other", "Other", None, 2_000, false),
            }),
        )
        .unwrap_err()
        .code,
        CosErrorCode::ProviderMismatch
    );
    let irreducible = r#"schema_version = 1
provider = "acme"
[[triggers]]
id = "t"
title = "T"
listener_kind = "signal"
event_kinds = ["acme.ev"]
dedupe_key_template = "acme:{seq}"
[[loops]]
id = "bad"
title = "Bad"
cardinality = "singleton_per_scope"
default_enabled = false
entry = "a"
start_triggers = ["acme.t"]
acting_mode = "agent_self"
max_iterations = 3
[loops.budget]
tokens = 100
cost_micros = 100
steps = 4
agents = 0
global_repairs = 0
ttl_ms = 60000
max_depth = 0
[[loops.steps]]
kind = "probe"
id = "a"
tool = "acme_read"
door = "read"
timeout_ms = 1000
allowed_next = ["b", "c"]
[[loops.steps]]
kind = "probe"
id = "b"
loop_header = true
tool = "acme_read"
door = "read"
timeout_ms = 1000
allowed_next = ["c"]
allow_done = true
[[loops.steps]]
kind = "probe"
id = "c"
loop_header = true
tool = "acme_read"
door = "read"
timeout_ms = 1000
allowed_next = ["b"]
allow_done = true
"#;
    assert_eq!(
        validate_dynamic_list_defs_response(
            &good,
            &json!({ "contract_version": 1, "door": "read", "manifest_toml": irreducible }),
        )
        .unwrap_err()
        .code,
        CosErrorCode::IrreducibleGraph
    );
    let mut sealed = good.clone();
    sealed.expected_cos_sha256 = Some("0".repeat(64));
    assert_eq!(
        validate_dynamic_list_defs_response(&sealed, &valid_resp)
            .unwrap_err()
            .code,
        CosErrorCode::SealMismatch
    );

    // Static + dynamic collision fails closed with DuplicateId.
    let store = policy_store();
    let static_dup = ContributorSource {
        name: "acme".into(),
        version: "0.1.0".into(),
        ring: TrustRing::Ring2,
        pkg_dir: None,
        enabled: true,
        expected_cos_sha256: None,
        verification_error: None,
    };
    let collide =
        reconcile_catalog_with_discovery(store.as_ref(), "agent:cos", true, &[static_dup], &disc, 1)
            .unwrap();
    assert_eq!(collide.upserted_loops, 0);
    assert!(collide
        .diagnostics
        .iter()
        .any(|d| d.provider_pkg == "acme" && d.error.code == CosErrorCode::DuplicateId));

    // Live core::rpc::RpcPeer round-trip for list_defs and probe.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let server_hits = Arc::new(AtomicUsize::new(0));
        let mut reg = RpcRegistry::new();
        let toml_copy = valid_toml.clone();
        let hits_list = Arc::clone(&server_hits);
        reg.register_rpc::<CosContributorListDefsReq, CosContributorListDefsResp, _, _>(
            METHOD_COS_CONTRIBUTOR_LIST_DEFS,
            move |req| {
                let toml_copy = toml_copy.clone();
                let hits_list = Arc::clone(&hits_list);
                async move {
                    hits_list.fetch_add(1, Ordering::SeqCst);
                    if req.door != DoorClass::Read {
                        return Err(RpcError::new(RpcErrorCode::InvalidParams, "read only"));
                    }
                    Ok(CosContributorListDefsResp {
                        contract_version: 1,
                        door: DoorClass::Read,
                        manifest_toml: toml_copy,
                    })
                }
            },
        )
        .unwrap();
        reg.register_rpc::<CosContributorProbeReq, CosContributorProbeResp, _, _>(
            METHOD_COS_CONTRIBUTOR_PROBE,
            |req| async move {
                Ok(CosContributorProbeResp {
                    contract_version: 1,
                    door: DoorClass::Read,
                    ok: true,
                    data: json!({ "tool": req.tool, "pending": 2 }),
                    summary: Some("2 unread".into()),
                })
            },
        )
        .unwrap();

        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let (cr, cw) = tokio::io::split(client_io);
        let (sr, sw) = tokio::io::split(server_io);
        let server = RpcPeer::spawn(tokio::io::BufReader::new(sr), sw, reg);
        let client = RpcPeer::spawn(tokio::io::BufReader::new(cr), cw, RpcRegistry::new());

        // Ring3b blocked before hitting live RpcPeer.
        let tainted = DynamicContributorSource::new("acme", "0.1.0", TrustRing::Ring3b);
        assert_eq!(
            discover_contributor_via_rpc(&tainted, &client)
                .await
                .unwrap_err()
                .code,
            CosErrorCode::TaintBlocked
        );
        assert_eq!(server_hits.load(Ordering::SeqCst), 0);

        let found = discover_contributor_via_rpc(&good, &client).await.unwrap();
        assert_eq!(found.sha256(), sha256_hex_bytes(valid_toml.as_bytes()));
        assert_eq!(server_hits.load(Ordering::SeqCst), 1);

        let mut probe_req = CosContributorProbeReq {
            contract_version: 1,
            door: DoorClass::TwoWay,
            scope_id: "proj-alpha".into(),
            loop_id: "followup".into(),
            step_id: "check".into(),
            tool: "acme_read".into(),
            subject_key: None,
            params: json!({}),
        };
        assert_eq!(
            validate_probe_request(&good, &probe_req).unwrap_err().code,
            CosErrorCode::PolicyViolation
        );
        probe_req.door = DoorClass::Read;
        let probe_resp = probe_contributor_via_rpc(&good, &client, &probe_req)
            .await
            .unwrap();
        assert!(probe_resp.ok);
        assert_eq!(probe_resp.data["pending"], 2);
        assert_eq!(
            validate_probe_response(&json!({
                "contract_version": 1,
                "door": "one_way",
                "ok": true,
            }))
            .unwrap_err()
            .code,
            CosErrorCode::PolicyViolation
        );

        client.close();
        server.close();
    });
}

#[test]
fn c4_ring2_ring3a_upgrade_diff_gate_chaining_cockpit_and_approval() {
    use impromptu_core::types::TrustClass;
    use impromptu_cos::{
        approve_manifest_upgrade, compute_manifest_upgrade_diff, discover_contributors_with,
        handle_cos_control, parse_and_validate_cos_manifest, project_cockpit,
        reconcile_catalog_with_discovery, ApproveManifestUpgradeReq, CockpitQueryOpts,
        CosControlAction, CosControlReq, CosLoopEngine, CosPumpConfig, DynamicContributorSource,
        StartRunRequest, UpgradeBlockReason,
    };

    let store = policy_store();
    let src = DynamicContributorSource::new("ext", "1.0.0", TrustRing::Ring3a);
    let discover_one = |s: &DynamicContributorSource, raw: &str| {
        discover_contributors_with(std::slice::from_ref(s), |_, _, _, _| {
            Ok(json!({ "contract_version": 1, "door": "read", "manifest_toml": raw }))
        })
    };

    // v1 discovered as Ring3a -> pending_approval; execution blocked until approved.
    let v1 = manifest_toml("ext", "Ext v1", None, 2_000, false);
    let sha1 = sha256_hex_bytes(v1.as_bytes());
    let rep1 = reconcile_catalog_with_discovery(
        store.as_ref(),
        "agent:cos",
        true,
        &[],
        &discover_one(&src, &v1),
        1_000,
    )
    .unwrap();
    assert!(rep1.diagnostics.is_empty());
    assert!(store
        .node_get("cos:loop_def:ext:followup")
        .unwrap()
        .unwrap()
        .has_tag("status:pending_approval"));

    store
        .commit_with_meta(
            &Caller::new("human:carol"),
            &[],
            &[CommitOp::PutNode {
                id: Some("cos:binding:proj:ext:followup".into()),
                tags: vec![NODE_KIND_LOOP_BINDING.into(), "status:active".into()],
                owner: "human:carol".into(),
                body: json!({
                    "scope_id": "proj",
                    "loop_def_id": "cos:loop_def:ext:followup",
                    "enabled": true,
                    "stage_policy": "always_review"
                }),
            }],
            CommitMeta {
                provenance: Some(CommitProvenance::Directive),
                ..Default::default()
            },
        )
        .unwrap();

    let engine = CosLoopEngine::new(
        Arc::clone(&store) as Arc<dyn StoreBackend>,
        CosPumpConfig::new("agent:cos", "boot-1", "store-1"),
    )
    .unwrap();
    engine.ensure_tables().unwrap();
    let start_req = |key: &str| StartRunRequest {
        scope_id: "proj".into(),
        binding_id: "cos:binding:proj:ext:followup".into(),
        loop_def_id: "cos:loop_def:ext:followup".into(),
        subject_key: Some(key.into()),
        initial_trust_class: TrustClass::UntrustedExternal,
        causation: None,
    };
    assert_eq!(
        engine.start_run(&start_req("k1")).unwrap_err().code,
        CosErrorCode::ApprovalRequired
    );

    // Non-human, non-Directive, and wrong-SHA approvals all fail closed.
    assert_eq!(
        approve_manifest_upgrade(
            store.as_ref(),
            &ApproveManifestUpgradeReq {
                caller_principal: "agent:cos".into(),
                provenance: CommitProvenance::Directive,
                provider_pkg: "ext".into(),
                expected_sha256: sha1.clone(),
                approve_bindings: true,
            },
        )
        .unwrap_err()
        .code,
        CosErrorCode::PolicyViolation
    );
    assert_eq!(
        approve_manifest_upgrade(
            store.as_ref(),
            &ApproveManifestUpgradeReq {
                caller_principal: "human:carol".into(),
                provenance: CommitProvenance::UntrustedData,
                provider_pkg: "ext".into(),
                expected_sha256: sha1.clone(),
                approve_bindings: true,
            },
        )
        .unwrap_err()
        .code,
        CosErrorCode::PolicyViolation
    );
    assert_eq!(
        approve_manifest_upgrade(
            store.as_ref(),
            &ApproveManifestUpgradeReq {
                caller_principal: "human:carol".into(),
                provenance: CommitProvenance::Directive,
                provider_pkg: "ext".into(),
                expected_sha256: "f".repeat(64),
                approve_bindings: true,
            },
        )
        .unwrap_err()
        .code,
        CosErrorCode::SealMismatch
    );

    // Owner approves v1 -> start_run succeeds, rerun is 0 writes.
    let app1 = approve_manifest_upgrade(
        store.as_ref(),
        &ApproveManifestUpgradeReq {
            caller_principal: "human:carol".into(),
            provenance: CommitProvenance::Directive,
            provider_pkg: "ext".into(),
            expected_sha256: sha1.clone(),
            approve_bindings: true,
        },
    )
    .unwrap();
    assert_eq!((app1.approved_loops, app1.approved_triggers, app1.approved_bindings), (1, 1, 1));
    assert_eq!(
        reconcile_catalog_with_discovery(
            store.as_ref(),
            "agent:cos",
            true,
            &[],
            &discover_one(&src, &v1),
            1_500,
        )
        .unwrap()
        .writes_performed,
        0
    );
    let (run_id, created) = engine.start_run(&start_req("k1")).unwrap();
    assert!(created);

    // v2: Ring3a title-only SHA change STILL blocks fail-closed & pauses run.
    let v2 = manifest_toml("ext", "Ext v2 renamed", None, 2_000, false);
    let sha2 = sha256_hex_bytes(v2.as_bytes());
    let rep2 = reconcile_catalog_with_discovery(
        store.as_ref(),
        "agent:cos",
        true,
        &[],
        &discover_one(&src, &v2),
        2_000,
    )
    .unwrap();
    assert_eq!(rep2.drifted_bindings, 1);
    assert_eq!(rep2.paused_runs, 1);
    assert_eq!(rep2.upgrade_diffs.len(), 1);
    assert_eq!(rep2.upgrade_diffs[0].reason, UpgradeBlockReason::RingShaChanged);
    assert!(!rep2.upgrade_diffs[0].tool_widened);
    assert_eq!(rep2.upgrade_diffs[0].previous_sha256.as_deref(), Some(sha1.as_str()));
    assert_eq!(rep2.upgrade_diffs[0].candidate_sha256, sha2);
    assert!(engine.start_run(&start_req("k2")).is_err());
    let mut resume = CosControlReq::human(CosControlAction::ResumeRun, "human:carol");
    resume.run_id = Some(run_id.clone());
    assert!(
        handle_cos_control(store.as_ref(), &resume, 2_100).is_err(),
        "cannot resume run while manifest upgrade is pending_approval"
    );

    // v3: adds loop, trigger, and tools while still unapproved -> cumulative diff from v1.
    let v3 = manifest_toml("ext", "Ext v3", Some("ext_read_extra"), 2_000, true);
    let sha3 = sha256_hex_bytes(v3.as_bytes());
    let rep3 = reconcile_catalog_with_discovery(
        store.as_ref(),
        "agent:cos",
        true,
        &[],
        &discover_one(&src, &v3),
        3_000,
    )
    .unwrap();
    let d3 = &rep3.upgrade_diffs[0];
    assert_eq!(d3.previous_sha256.as_deref(), Some(sha1.as_str()));
    assert_eq!(d3.approved_sha256.as_deref(), Some(sha1.as_str()));
    assert_eq!(d3.candidate_sha256, sha3);
    assert_eq!(d3.added_loops, vec!["digest"]);
    assert_eq!(d3.added_triggers, vec!["daily"]);
    assert_eq!(d3.added_tools, vec!["ext_list", "ext_read_extra"]);
    assert!(d3.tool_widened && d3.requires_approval);
    assert_eq!(d3.reason, UpgradeBlockReason::ToolWidening);

    // Idempotent rerun at v3 preserves diff with 0 writes.
    let rep3_noop = reconcile_catalog_with_discovery(
        store.as_ref(),
        "agent:cos",
        true,
        &[],
        &discover_one(&src, &v3),
        3_100,
    )
    .unwrap();
    assert_eq!(rep3_noop.writes_performed, 0);
    assert_eq!(rep3_noop.upgrade_diffs, vec![d3.clone()]);

    // v4: title tweak after unapproved v3 still reports cumulative diff against v1.
    let v4 = manifest_toml("ext", "Ext v4", Some("ext_read_extra"), 2_000, true);
    let sha4 = sha256_hex_bytes(v4.as_bytes());
    let rep4 = reconcile_catalog_with_discovery(
        store.as_ref(),
        "agent:cos",
        true,
        &[],
        &discover_one(&src, &v4),
        4_000,
    )
    .unwrap();
    assert_eq!(rep4.upgrade_diffs[0].previous_sha256.as_deref(), Some(sha1.as_str()));
    assert_eq!(
        rep4.upgrade_diffs[0].added_tools,
        vec!["ext_list", "ext_read_extra"]
    );
    let lnode = store.node_get("cos:loop_def:ext:followup").unwrap().unwrap();
    let tnode = store.node_get("cos:trigger_def:ext:activity").unwrap().unwrap();
    assert_matches_schema_keys(&lnode.body, LOOP_DEF_SCHEMA_JSON);
    assert_matches_schema_keys(&tnode.body, TRIGGER_DEF_SCHEMA_JSON);

    // Cockpit projection surfaces the deduplicated diff until owner re-approves.
    let proj = project_cockpit(store.as_ref(), &CockpitQueryOpts::at(4_100)).unwrap();
    assert_eq!(proj.pending_upgrade_diffs.len(), 1);
    assert_eq!(proj.pending_upgrade_diffs[0].candidate_sha256, sha4);
    assert_eq!(
        proj.pending_upgrade_diffs[0].added_tools,
        vec!["ext_list", "ext_read_extra"]
    );

    approve_manifest_upgrade(
        store.as_ref(),
        &ApproveManifestUpgradeReq {
            caller_principal: "human:carol".into(),
            provenance: CommitProvenance::Directive,
            provider_pkg: "ext".into(),
            expected_sha256: sha4.clone(),
            approve_bindings: true,
        },
    )
    .unwrap();
    let proj_after = project_cockpit(store.as_ref(), &CockpitQueryOpts::at(4_200)).unwrap();
    assert!(proj_after.pending_upgrade_diffs.is_empty());
    assert_eq!(
        reconcile_catalog_with_discovery(
            store.as_ref(),
            "agent:cos",
            true,
            &[],
            &discover_one(&src, &v4),
            4_300,
        )
        .unwrap()
        .writes_performed,
        0
    );
    assert!(handle_cos_control(store.as_ref(), &resume, 4_400).unwrap().ok);

    // Ring1a widening stays sticky across a subsequent non-widening title tweak.
    let r1_store = policy_store();
    let r1_src = DynamicContributorSource::new("corepkg", "1.0.0", TrustRing::Ring1a);
    let r1_v1 = manifest_toml("corepkg", "v1", None, 2_000, false);
    let r1_v2 = manifest_toml("corepkg", "v2", Some("corepkg_extra"), 2_000, false);
    let r1_v3 = manifest_toml("corepkg", "v3", Some("corepkg_extra"), 2_000, false);
    for (t, raw) in [(1, &r1_v1), (2, &r1_v2), (3, &r1_v3)] {
        reconcile_catalog_with_discovery(
            r1_store.as_ref(),
            "agent:cos",
            true,
            &[],
            &discover_one(&r1_src, raw),
            t,
        )
        .unwrap();
    }
    let r1_node = r1_store
        .node_get("cos:loop_def:corepkg:followup")
        .unwrap()
        .unwrap();
    assert!(r1_node.has_tag("status:pending_approval"));
    assert_eq!(
        r1_node.body["pending_upgrade_diff"]["added_tools"],
        json!(["corepkg_extra"])
    );

    // Standalone compute_manifest_upgrade_diff: initial install & removals.
    let parsed_v1 = parse_and_validate_cos_manifest(&v1, TrustRing::Ring2, Some("ext")).unwrap();
    let parsed_v3 = parse_and_validate_cos_manifest(&v3, TrustRing::Ring2, Some("ext")).unwrap();
    let init_diff = compute_manifest_upgrade_diff(None, None, None, &parsed_v1, &sha1);
    assert_eq!(init_diff.reason, UpgradeBlockReason::InitialApproval);
    assert!(init_diff.requires_approval);
    let shrink = compute_manifest_upgrade_diff(
        Some(&parsed_v3.manifest),
        Some(&sha3),
        Some(&sha3),
        &parsed_v1,
        &sha1,
    );
    assert_eq!(shrink.removed_loops, vec!["digest"]);
    assert_eq!(shrink.removed_triggers, vec!["daily"]);
    assert_eq!(shrink.removed_tools, vec!["ext_list", "ext_read_extra"]);
    assert!(!shrink.tool_widened);
    assert!(shrink.requires_approval);
    assert_eq!(shrink.reason, UpgradeBlockReason::RingShaChanged);
}
