//! Deterministic behavioral tests for the canonical Feature Map manifest validator,
//! `feature_map` Flywheel intake source, idempotent sweep, auto-resolve, and CLI/API hooks.

use impromptu_core::state::{
    AgentCommandSpec, CommandHandlerRegistry, DefaultCommandHandlerRegistry, NodeQuery,
    StoreBackend, StoreBackendExt,
};
use impromptu_core::tool::DoorClass;
use impromptu_flywheel::cli::run_cli_from_args;
use impromptu_flywheel::triage::{
    binding_node_id, commit_binding_cas, effective_triage_status, handle_triage_rpc,
    load_all_bindings, load_binding_node, ExecutionPhase, TriageAction, TriageReq, TriageState,
};
use impromptu_flywheel::{
    build_source, load_and_audit_feature_map, parse_feature_map_str,
    register_flywheel_command_handlers, register_flywheel_graph_schemas, run_feature_map_sweep,
    run_health_suites, FeatureGapKind, FeatureMapSweepOptions, FeatureStatus, FeatureSurface,
    FeatureTier, FlywheelCommandRuntime, FlywheelConfig, FlywheelExecutorConfig, FlywheelPipeline,
    FlywheelSourceConfig, HealthGateMode, HealthRunReq, HealthStatus, HealthSuiteConfig,
    HealthSuiteKind, SyncSourcesReq, TriageMode, TriageModeKind, BUILTIN_FEATURE_MAP_AUDIT_CMD,
    DEFAULT_FEATURE_MAP_MANIFEST, DEFAULT_FEATURE_MAP_SOURCE_ID, FEATURE_MAP_ITEM_KIND,
    META_FEATURE_MAP_RESOLVED, OP_FLYWHEEL_STATUS, SOURCE_KIND_FEATURE_MAP,
};
use impromptu_store::{
    in_memory_store, register_agent_command_graph_schema, Caller, CommandExecutor,
    CommandExecutorConfig, CommandProcessOutcome, CommitMeta, CommitOp, Handle, Precondition,
    Store, StoreCommandLeaseBackend, DEFAULT_HUMAN_PRINCIPAL,
};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

const CHECKED_IN_OSS_MANIFEST: &str = include_str!("../../../specs/feature-map.toml");

fn write_file(root: &Path, rel: &str, content: &str) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).expect("mkdir parent");
    }
    fs::write(full, content).expect("write file");
}

fn new_store() -> Store {
    let store = in_memory_store();
    store
        .register_graph_schemas(register_agent_command_graph_schema)
        .expect("register agent command schemas");
    store
        .register_graph_schemas(register_flywheel_graph_schemas)
        .expect("register flywheel schemas");
    store
}

fn open_decisions_for_binding(store: &dyn StoreBackend, binding_id: &str) -> Vec<String> {
    let nodes = store
        .node_query(NodeQuery {
            tags: vec!["inbox".to_string(), "decision:v1".to_string()],
            limit: Some(200),
            ..NodeQuery::default()
        })
        .expect("query decisions");
    nodes
        .into_iter()
        .filter(|n| {
            let target = n
                .body
                .get("target_ref")
                .and_then(Value::as_str)
                .unwrap_or("");
            let meta_bid = n
                .body
                .get("metadata")
                .and_then(|m| m.get("binding_id"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let status = n
                .body
                .get("decision_status")
                .and_then(Value::as_str)
                .unwrap_or("");
            (target == binding_id || meta_bid == binding_id)
                && matches!(status, "open" | "clarifying")
        })
        .map(|n| n.id)
        .collect()
}

fn base_entry_toml(overrides: &str) -> String {
    format!(
        r#"schema_version = 1

[[feature]]
id = "pkg.demo"
title = "Demo package"
surface = "plugin"
category = "package"
tier = "core_keep"
status = "implemented"
priority = 1
paths = ["packages/demo"]
{overrides}
[feature.test_layers]
l1_unit = ["packages/demo/tests/demo_test.rs"]
l2_ui = "na"
l3_e2e = "na"
"#
    )
}

#[test]
fn checked_in_oss_feature_map_parses_and_covers_all_surfaces_and_statuses() {
    let manifest = parse_feature_map_str(CHECKED_IN_OSS_MANIFEST, DEFAULT_FEATURE_MAP_MANIFEST)
        .expect("checked-in specs/feature-map.toml must validate");
    assert_eq!(manifest.schema_version, 1);
    assert!(
        manifest.feature.len() >= 100,
        "expected full OSS inventory, got {}",
        manifest.feature.len()
    );

    let surfaces: BTreeSet<FeatureSurface> = manifest.feature.iter().map(|f| f.surface).collect();
    assert_eq!(
        surfaces,
        BTreeSet::from([
            FeatureSurface::Web,
            FeatureSurface::Mobile,
            FeatureSurface::Cli,
            FeatureSurface::Sdk,
            FeatureSurface::Plugin,
        ])
    );
    let statuses: BTreeSet<FeatureStatus> = manifest.feature.iter().map(|f| f.status).collect();
    assert_eq!(
        statuses,
        BTreeSet::from([
            FeatureStatus::Implemented,
            FeatureStatus::Partial,
            FeatureStatus::Degraded,
            FeatureStatus::Deprecated,
        ])
    );
    let tiers: BTreeSet<FeatureTier> = manifest.feature.iter().map(|f| f.tier).collect();
    assert_eq!(
        tiers,
        BTreeSet::from([
            FeatureTier::CoreKeep,
            FeatureTier::OptInKeep,
            FeatureTier::CandidateCruft,
            FeatureTier::Deprecated,
        ])
    );

    let count_prefix = |pfx: &str| {
        manifest
            .feature
            .iter()
            .filter(|f| f.id.starts_with(pfx))
            .count()
    };
    assert_eq!(count_prefix("pkg."), 41);
    assert_eq!(count_prefix("ui.page."), 14);
    assert_eq!(count_prefix("cli."), 10);
    assert_eq!(count_prefix("workflow."), 6);
}

#[test]
fn schema_validator_rejects_invalid_manifests_and_duplicate_overlays() {
    let bad_cases = [
        (
            "schema_version",
            base_entry_toml("").replace("schema_version = 1", "schema_version = 2"),
        ),
        ("unknown_field", base_entry_toml("extra = true")),
        (
            "bad_id",
            base_entry_toml("").replace("pkg.demo", "Pkg:Demo"),
        ),
        (
            "empty_title",
            base_entry_toml("").replace("Demo package", "   "),
        ),
        (
            "priority_oob",
            base_entry_toml("").replace("priority = 1", "priority = 5"),
        ),
        (
            "empty_paths",
            base_entry_toml("").replace("[\"packages/demo\"]", "[]"),
        ),
        (
            "traversal_path",
            base_entry_toml("").replace("packages/demo\"", "../escape\""),
        ),
        (
            "abs_path",
            base_entry_toml("").replace("packages/demo\"", "/etc/passwd\""),
        ),
        (
            "trailing_slash",
            base_entry_toml("").replace("packages/demo\"", "packages/demo/\""),
        ),
        (
            "backslash_path",
            base_entry_toml("").replace("packages/demo\"", "packages\\\\demo\""),
        ),
        (
            "empty_layer_arr",
            base_entry_toml("").replace("[\"packages/demo/tests/demo_test.rs\"]", "[]"),
        ),
        (
            "bad_sentinel",
            base_entry_toml("").replace("l2_ui = \"na\"", "l2_ui = \"later\""),
        ),
        (
            "pkg_l1_na",
            base_entry_toml("").replace("[\"packages/demo/tests/demo_test.rs\"]", "\"na\""),
        ),
        (
            "ui_page_l2_na",
            base_entry_toml("notes = \"nope\"")
                .replace("surface = \"plugin\"", "surface = \"web\"")
                .replace("category = \"package\"", "category = \"ui_page\""),
        ),
        (
            "web_l2_na_no_notes",
            base_entry_toml("")
                .replace("surface = \"plugin\"", "surface = \"web\"")
                .replace("category = \"package\"", "category = \"ui_surface\""),
        ),
        (
            "proto_rel_route",
            base_entry_toml("route = \"//evil.example\""),
        ),
        (
            "scheme_route",
            base_entry_toml("route = \"javascript:alert(1)\""),
        ),
        ("dotdot_route", base_entry_toml("route = \"/a/../b\"")),
    ];
    for (name, raw) in bad_cases {
        assert!(
            parse_feature_map_str(&raw, name).is_err(),
            "expected schema rejection for case '{name}'"
        );
    }

    let dup = format!(
        "{}\n{}",
        base_entry_toml(""),
        base_entry_toml("").replace("schema_version = 1", "")
    );
    assert!(parse_feature_map_str(&dup, "dup").is_err());

    let tmp = TempDir::new().expect("tempdir");
    write_file(tmp.path(), "specs/feature-map.toml", &base_entry_toml(""));
    write_file(tmp.path(), "overlay/feature-map.toml", &base_entry_toml(""));
    let err = load_and_audit_feature_map(
        tmp.path(),
        Path::new("specs/feature-map.toml"),
        &[PathBuf::from("overlay/feature-map.toml")],
    )
    .expect_err("duplicate id across overlay must fail");
    assert!(err.contains("duplicate feature id 'pkg.demo'"), "{err}");
}

#[test]
fn audit_detects_gaps_stale_paths_missing_layers_and_symlink_escape() {
    let tmp = TempDir::new().expect("tempdir");
    let outside = TempDir::new().expect("outside");
    let root = tmp.path();
    write_file(root, "src/ok.rs", "");
    write_file(root, "tests/ok_test.rs", "");
    write_file(root, "src/part.ts", "");
    write_file(root, "src/deg.rs", "");
    write_file(root, "src/plan.sh", "");
    write_file(root, "src/dep_ok.rs", "");
    write_file(outside.path(), "secret.txt", "x");
    #[cfg(unix)]
    std::os::unix::fs::symlink(
        outside.path().join("secret.txt"),
        root.join("src/escape.rs"),
    )
    .expect("symlink");

    let manifest = r#"schema_version = 1

[[feature]]
id = "a.ok"
title = "Verified"
surface = "sdk"
category = "package"
tier = "core_keep"
status = "implemented"
priority = 2
paths = ["src/ok.rs"]
[feature.test_layers]
l1_unit = ["tests/ok_test.rs"]
l2_ui = "na"
l3_e2e = "na"

[[feature]]
id = "b.partial"
title = "Partial UI"
surface = "web"
category = "ui_page"
tier = "core_keep"
status = "partial"
priority = 2
paths = ["src/part.ts"]
route = "/?view=part"
[feature.test_layers]
l1_unit = ["tests/ok_test.rs"]
l2_ui = ["tests/missing_cdp.test.ts"]
l3_e2e = "na"

[[feature]]
id = "c.degraded"
title = "Degraded CLI"
surface = "cli"
category = "cli"
tier = "core_keep"
status = "degraded"
priority = 3
paths = ["src/deg.rs"]
[feature.test_layers]
l1_unit = ["tests/ok_test.rs"]
l2_ui = "na"
l3_e2e = "missing"

[[feature]]
id = "d.planned"
title = "Planned stub"
surface = "mobile"
category = "mobile_native"
tier = "candidate_cruft"
status = "planned"
priority = 3
paths = ["src/plan.sh"]
[feature.test_layers]
l1_unit = "missing"
l2_ui = "missing"
l3_e2e = "na"

[[feature]]
id = "e.dep_ok"
title = "Deprecated intact"
surface = "sdk"
category = "tool"
tier = "deprecated"
status = "deprecated"
priority = 4
paths = ["src/dep_ok.rs"]
[feature.test_layers]
l1_unit = "missing"
l2_ui = "na"
l3_e2e = "na"

[[feature]]
id = "f.dep_stale"
title = "Deprecated ghost"
surface = "sdk"
category = "tool"
tier = "deprecated"
status = "deprecated"
priority = 4
paths = ["src/escape.rs"]
[feature.test_layers]
l1_unit = "na"
l2_ui = "na"
l3_e2e = "na"
"#;
    write_file(root, "specs/feature-map.toml", manifest);

    let audit = load_and_audit_feature_map(root, Path::new("specs/feature-map.toml"), &[])
        .expect("audit must not crash on broken paths");
    assert_eq!(audit.counts.total_features, 6);
    assert_eq!(audit.counts.verified_implemented, 1);

    let keys: Vec<&str> = audit
        .findings
        .iter()
        .map(|f| f.dedup_key.as_str())
        .collect();
    assert_eq!(
        keys,
        vec![
            "feature_map:b.partial:stale_path",
            "feature_map:b.partial:status_partial",
            "feature_map:b.partial:missing_test_layer",
            "feature_map:c.degraded:status_degraded",
            "feature_map:c.degraded:missing_test_layer",
            "feature_map:d.planned:status_planned",
            "feature_map:f.dep_stale:stale_path",
        ]
    );

    let deg = audit
        .findings
        .iter()
        .find(|f| f.dedup_key == "feature_map:c.degraded:status_degraded")
        .unwrap();
    assert_eq!(deg.priority, 1, "degraded priority clamps to <= P1");

    let stale = audit
        .findings
        .iter()
        .find(|f| f.dedup_key == "feature_map:b.partial:stale_path")
        .unwrap();
    assert_eq!(stale.stale_paths, vec!["tests/missing_cdp.test.ts"]);
    assert_eq!(stale.manifest_ref, "specs/feature-map.toml#b.partial");

    // Timestamp-free deterministic SourceItem & revision fingerprint.
    let i1 = stale.to_source_item("feature_map", 1_000);
    let i2 = stale.to_source_item("feature_map", 9_999_999);
    assert_eq!(i1.revision_fingerprint, i2.revision_fingerprint);
    assert_eq!(i1.metadata, i2.metadata);
    assert_eq!(i1.item_kind.as_str(), FEATURE_MAP_ITEM_KIND);
    assert_eq!(i1.metadata["route"], json!("/?view=part"));
    assert_eq!(i1.metadata["gap_kind"], json!("stale_path"));

    let hr = audit.to_health_report("feature-map-audit");
    assert_eq!(hr.status, HealthStatus::Fail);
    assert_eq!(hr.violations.len(), 7);
}

#[test]
fn sweep_is_strictly_idempotent_auto_resolves_reopens_and_fails_closed() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path();
    write_file(root, "ui/pair.ts", "");
    write_file(root, "ui/pair.test.ts", "");
    write_file(root, "cli/tool.rs", "");
    write_file(root, "cli/tool_test.rs", "");

    let initial = r#"schema_version = 1

[[feature]]
id = "ui.pair"
title = "Pair page"
surface = "web"
category = "ui_page"
tier = "core_keep"
status = "partial"
priority = 1
paths = ["ui/pair.ts"]
route = "/pair"
[feature.test_layers]
l1_unit = ["ui/pair.test.ts"]
l2_ui = "missing"
l3_e2e = "na"

[[feature]]
id = "cli.tool"
title = "Tool CLI"
surface = "cli"
category = "cli"
tier = "opt_in_keep"
status = "partial"
priority = 2
paths = ["cli/tool.rs"]
[feature.test_layers]
l1_unit = ["cli/tool_test.rs"]
l2_ui = "na"
l3_e2e = "na"
"#;
    write_file(root, "specs/feature-map.toml", initial);

    let store = new_store();
    let backend = store.backend();
    let caller = Caller::raw("agent:flywheel");
    let opts = |now_ms: i64| FeatureMapSweepOptions {
        source_id: DEFAULT_FEATURE_MAP_SOURCE_ID.to_string(),
        repo_root: root.to_path_buf(),
        manifest_path: PathBuf::from(DEFAULT_FEATURE_MAP_MANIFEST),
        overlay_paths: Vec::new(),
        triage_mode: TriageMode::Manual,
        default_executor: Some("impromptu".to_string()),
        dry_run: false,
        now_ms,
    };

    // Dry run performs 0 commits.
    let seq0 = backend.head_seq().unwrap();
    let mut dry_opts = opts(1_000);
    dry_opts.dry_run = true;
    let dry = run_feature_map_sweep(Some(backend.as_ref()), &caller, &dry_opts).unwrap();
    assert_eq!(dry.audit.counts.total_findings, 3);
    assert_eq!(backend.head_seq().unwrap(), seq0);

    // Run 1 ingests 3 bindings.
    let r1 = run_feature_map_sweep(Some(backend.as_ref()), &caller, &opts(10_000)).unwrap();
    assert_eq!(
        (r1.ingested, r1.updated, r1.unchanged, r1.resolved),
        (3, 0, 0, 0)
    );
    let seq1 = backend.head_seq().unwrap();
    assert!(seq1 > seq0);
    assert_eq!(load_all_bindings(backend.as_ref()).unwrap().len(), 3);

    let pair_partial_id = binding_node_id("feature_map", "ui.pair:status_partial");
    let pair_l2_id = binding_node_id("feature_map", "ui.pair:missing_test_layer");
    let cli_partial_id = binding_node_id("feature_map", "cli.tool:status_partial");
    assert_eq!(
        open_decisions_for_binding(backend.as_ref(), &pair_partial_id).len(),
        1
    );
    assert_eq!(
        open_decisions_for_binding(backend.as_ref(), &pair_l2_id).len(),
        1
    );

    // Runs 2 and 3 (advancing timestamps): strictly 0 new commits, 0 duplicate nodes.
    for ts in [20_000, 30_000] {
        let r = run_feature_map_sweep(Some(backend.as_ref()), &caller, &opts(ts)).unwrap();
        assert_eq!(
            (r.ingested, r.updated, r.unchanged, r.resolved, r.reopened),
            (0, 0, 3, 0, 0)
        );
        assert_eq!(
            backend.head_seq().unwrap(),
            seq1,
            "0 commits on repeat sweep at {ts}"
        );
        assert_eq!(load_all_bindings(backend.as_ref()).unwrap().len(), 3);
    }

    // Corrupt manifest fails closed with 0 commits and does not auto-resolve.
    write_file(root, "specs/feature-map.toml", "schema_version = [broken");
    assert!(run_feature_map_sweep(Some(backend.as_ref()), &caller, &opts(35_000)).is_err());
    assert_eq!(backend.head_seq().unwrap(), seq1);

    // Human-reject cli.tool; it must stay Rejected when cleared.
    let (cli_node, mut cli_b) = load_binding_node(backend.as_ref(), &cli_partial_id)
        .unwrap()
        .unwrap();
    cli_b.triage_state = TriageState::Rejected {
        rejected_by: DEFAULT_HUMAN_PRINCIPAL.to_string(),
        rejected_at: 36_000,
        rejected_revision: cli_b.revision_fingerprint.clone(),
        reason: Some("wont_fix".to_string()),
    };
    commit_binding_cas(
        backend.as_ref(),
        &caller,
        &cli_b,
        Some(cli_node.version),
        None,
    )
    .unwrap();

    // Mark both features implemented with verified existing L2 test path.
    write_file(root, "ui/pair_cdp.test.ts", "");
    let fixed = initial
        .replace("status = \"partial\"", "status = \"implemented\"")
        .replace("l2_ui = \"missing\"", "l2_ui = [\"ui/pair_cdp.test.ts\"]");
    write_file(root, "specs/feature-map.toml", &fixed);

    let r4 = run_feature_map_sweep(Some(backend.as_ref()), &caller, &opts(40_000)).unwrap();
    assert_eq!(
        (r4.ingested, r4.updated, r4.resolved, r4.reopened),
        (0, 0, 2, 0)
    );
    for bid in [&pair_partial_id, &pair_l2_id] {
        let (node, b) = load_binding_node(backend.as_ref(), bid).unwrap().unwrap();
        assert_eq!(b.execution_phase, ExecutionPhase::Landed);
        assert!(
            node.tags.contains(&"triage:resolved".to_string()),
            "{:?}",
            node.tags
        );
        assert!(
            node.tags.contains(&"phase:landed".to_string()),
            "{:?}",
            node.tags
        );
        assert!(
            !node.tags.contains(&"triage:pending".to_string()),
            "{:?}",
            node.tags
        );
        assert_eq!(effective_triage_status(&b, 40_000).0, "resolved");
        assert_eq!(b.metadata[META_FEATURE_MAP_RESOLVED], json!(true));
        assert_eq!(
            b.metadata["auto_resolve_reason"],
            json!("feature_map_verified")
        );
        assert!(
            open_decisions_for_binding(backend.as_ref(), bid).is_empty(),
            "linked open decision must be cancelled on auto-resolve"
        );
    }
    let (_, cli_after) = load_binding_node(backend.as_ref(), &cli_partial_id)
        .unwrap()
        .unwrap();
    assert!(matches!(
        cli_after.triage_state,
        TriageState::Rejected { .. }
    ));
    assert_ne!(cli_after.execution_phase, ExecutionPhase::Landed);

    // Repeat after auto-resolve: strictly 0 commits.
    let seq4 = backend.head_seq().unwrap();
    let r5 = run_feature_map_sweep(Some(backend.as_ref()), &caller, &opts(50_000)).unwrap();
    assert_eq!(
        (r5.ingested, r5.updated, r5.resolved, r5.reopened),
        (0, 0, 0, 0)
    );
    assert_eq!(backend.head_seq().unwrap(), seq4);

    // Recurrence: delete L2 test file -> auto-reopens missing_test_layer + ingests stale_path.
    fs::remove_file(root.join("ui/pair_cdp.test.ts")).unwrap();
    let r6 = run_feature_map_sweep(Some(backend.as_ref()), &caller, &opts(60_000)).unwrap();
    assert_eq!((r6.ingested, r6.reopened, r6.resolved), (1, 1, 0));
    let (l2_node, l2_b) = load_binding_node(backend.as_ref(), &pair_l2_id)
        .unwrap()
        .unwrap();
    assert_eq!(l2_b.execution_phase, ExecutionPhase::AwaitingTriage);
    assert!(l2_node.tags.contains(&"triage:pending".to_string()));
    assert!(l2_b.metadata.get(META_FEATURE_MAP_RESOLVED).is_none());
    assert_eq!(
        open_decisions_for_binding(backend.as_ref(), &pair_l2_id).len(),
        1
    );
    assert!(matches!(
        l2_b.triage_state,
        TriageState::Pending { re_triage_reason: Some(ref r), .. } if r == "recurred"
    ));

    // Manual reopen works on auto-resolved feature_map binding (pair_partial_id).
    let (_, pp_before) = load_binding_node(backend.as_ref(), &pair_partial_id)
        .unwrap()
        .unwrap();
    let cfg = FlywheelConfig::default();
    let human = Caller::raw(DEFAULT_HUMAN_PRINCIPAL);
    let reopened = handle_triage_rpc(
        backend.as_ref(),
        &human,
        true,
        &cfg,
        &TriageReq {
            action: TriageAction::Reopen,
            binding_id: Some(pair_partial_id.clone()),
            source_name: None,
            source_item_id: None,
            expected_revision: Some(pp_before.revision_fingerprint),
            executor: None,
            reason: Some("manual_check".into()),
            until_ms: None,
            status_filter: None,
            caller_principal: Some(DEFAULT_HUMAN_PRINCIPAL.into()),
        },
    )
    .expect("manual reopen of auto-resolved feature_map binding");
    assert!(reopened.ok && reopened.changed);
    let (_, pp_after) = load_binding_node(backend.as_ref(), &pair_partial_id)
        .unwrap()
        .unwrap();
    assert_eq!(pp_after.execution_phase, ExecutionPhase::AwaitingTriage);
    assert!(pp_after.metadata.get(META_FEATURE_MAP_RESOLVED).is_none());
}

#[test]
fn accepted_binding_waits_for_done_task_then_emits_canonical_resolves_edge() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path();
    write_file(root, "packages/demo/lib.rs", "");
    write_file(root, "packages/demo/tests/demo_test.rs", "");
    let partial = base_entry_toml("").replace("status = \"implemented\"", "status = \"partial\"");
    write_file(root, "specs/feature-map.toml", &partial);

    let store = new_store();
    let backend = store.backend();
    let caller = Caller::raw("agent:flywheel");
    let opts = |now_ms: i64| FeatureMapSweepOptions {
        repo_root: root.to_path_buf(),
        now_ms,
        ..FeatureMapSweepOptions::default()
    };

    run_feature_map_sweep(Some(backend.as_ref()), &caller, &opts(1_000)).unwrap();
    let bid = binding_node_id("feature_map", "pkg.demo:status_partial");
    let task_id = "task-fm-1";

    // Seed in-progress task and link accepted binding to it.
    backend
        .commit_with_meta(
            "store",
            &[],
            &[CommitOp::PutNode {
                id: Some(task_id.into()),
                tags: vec!["task".into(), "status:in_progress".into()],
                owner: "agent:flywheel".into(),
                body: json!({ "status": "in_progress", "title": "Finish demo" }),
            }],
            &CommitMeta::default(),
        )
        .unwrap();
    let (bnode, mut b) = load_binding_node(backend.as_ref(), &bid).unwrap().unwrap();
    b.triage_state = TriageState::Accepted {
        accepted_by: DEFAULT_HUMAN_PRINCIPAL.into(),
        accepted_at: 2_000,
        accepted_revision: b.revision_fingerprint.clone(),
    };
    b.execution_id = Some(task_id.into());
    b.execution_phase = ExecutionPhase::InProgress;
    commit_binding_cas(backend.as_ref(), &caller, &b, Some(bnode.version), None).unwrap();

    // Clear gap while task is still in_progress -> must NOT clobber active task.
    write_file(root, "specs/feature-map.toml", &base_entry_toml(""));
    let seq_active = backend.head_seq().unwrap();
    let r_active = run_feature_map_sweep(Some(backend.as_ref()), &caller, &opts(3_000)).unwrap();
    assert_eq!(r_active.resolved, 0);
    assert_eq!(backend.head_seq().unwrap(), seq_active);

    // Mark task done -> auto-resolves binding and emits `task --resolves--> node:binding`.
    backend
        .commit_with_meta(
            "store",
            &[],
            &[CommitOp::PutNode {
                id: Some(task_id.into()),
                tags: vec!["task".into(), "status:done".into()],
                owner: "agent:flywheel".into(),
                body: json!({ "status": "done", "title": "Finish demo" }),
            }],
            &CommitMeta::default(),
        )
        .unwrap();
    let r_done = run_feature_map_sweep(Some(backend.as_ref()), &caller, &opts(4_000)).unwrap();
    assert_eq!(r_done.resolved, 1);
    assert_eq!(r_done.resolves_edges_emitted, 1);
    let dst = Handle::Node(bid.clone());
    let edges = backend
        .edge_list_kind(Some(task_id), Some(&dst.as_str()), Some("resolves"))
        .unwrap();
    assert_eq!(edges.len(), 1);

    // Repeat emits 0 commits and 0 duplicate edges.
    let seq_done = backend.head_seq().unwrap();
    let r_again = run_feature_map_sweep(Some(backend.as_ref()), &caller, &opts(5_000)).unwrap();
    assert_eq!((r_again.resolved, r_again.resolves_edges_emitted), (0, 0));
    assert_eq!(backend.head_seq().unwrap(), seq_done);
}

#[tokio::test]
async fn pipeline_status_triage_filter_health_suite_and_cli_wire_feature_map() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path();
    write_file(root, "packages/demo/lib.rs", "");
    write_file(root, "packages/demo/tests/demo_test.rs", "");
    let partial = base_entry_toml("").replace("status = \"implemented\"", "status = \"partial\"");
    write_file(root, "specs/feature-map.toml", &partial);

    // Config validation: rejects trusted_owners and blank manifest_path.
    let mut bad_src = FlywheelSourceConfig::stock_feature_map();
    bad_src.triage = TriageModeKind::TrustedOwners;
    assert!(bad_src.validate().is_err());
    let mut bad_path = FlywheelSourceConfig::stock_feature_map();
    bad_path.manifest_path = Some("   ".into());
    assert!(bad_path.validate().is_err());

    // builtin:feature_map_audit rejects non-advisory gates.
    for gate in [HealthGateMode::Triage, HealthGateMode::Blocking] {
        let suite = HealthSuiteConfig {
            id: "fm-audit".into(),
            kind: HealthSuiteKind::Static,
            gate,
            check_cmd: vec![BUILTIN_FEATURE_MAP_AUDIT_CMD.into()],
            ..HealthSuiteConfig::default()
        };
        assert!(suite.validate().is_err(), "gate {gate:?} must be rejected");
    }

    // Configure custom-id feature_map source + advisory builtin health suite.
    let mut src_cfg = FlywheelSourceConfig::stock_feature_map();
    src_cfg.id = "repo_feature_map".into();
    src_cfg.repo_root = Some(root.to_string_lossy().into_owned());
    src_cfg.validate().expect("valid feature_map source");
    let built = build_source(&src_cfg).unwrap().expect("enabled source");
    assert_eq!(built.kind(), SOURCE_KIND_FEATURE_MAP);

    let mut cfg = FlywheelConfig {
        enabled: true,
        ..FlywheelConfig::default()
    };
    cfg.executors.push(FlywheelExecutorConfig {
        id: "impromptu".into(),
        kind: Some("impromptu".into()),
        enabled: true,
        ..FlywheelExecutorConfig::default()
    });
    cfg.sources.push(src_cfg);
    cfg.health.enabled = false;

    let store = new_store();
    let backend = store.backend();
    let caller = Caller::raw("agent:flywheel");
    let pipe = FlywheelPipeline::new(
        Arc::clone(backend),
        caller.clone(),
        Arc::new(RwLock::new(cfg.clone())),
    );

    // 3x pipeline sync_once: run 1 ingests 1, runs 2 & 3 emit 0 commits.
    let s1 = pipe.sync_once(&SyncSourcesReq::default()).await.unwrap();
    assert_eq!((s1.ingested, s1.updated, s1.pruned), (1, 0, 0));
    assert!(s1.errors.is_empty(), "{:?}", s1.errors);
    let seq1 = backend.head_seq().unwrap();
    for _ in 0..2 {
        let s = pipe.sync_once(&SyncSourcesReq::default()).await.unwrap();
        assert_eq!((s.ingested, s.updated, s.pruned), (0, 0, 0));
        assert_eq!(backend.head_seq().unwrap(), seq1);
    }

    // TriageAction::List with source_name = "feature_map" matches custom-id feature_map binding.
    let listed = handle_triage_rpc(
        backend.as_ref(),
        &Caller::raw(DEFAULT_HUMAN_PRINCIPAL),
        true,
        &cfg,
        &TriageReq {
            action: TriageAction::List,
            binding_id: None,
            source_name: Some(SOURCE_KIND_FEATURE_MAP.into()),
            source_item_id: None,
            expected_revision: None,
            executor: None,
            reason: None,
            until_ms: None,
            status_filter: Some("pending".into()),
            caller_principal: Some(DEFAULT_HUMAN_PRINCIPAL.into()),
        },
    )
    .unwrap();
    assert_eq!(listed.bindings.len(), 1);
    assert_eq!(
        listed.bindings[0].dedup_key,
        "feature_map:pkg.demo:status_partial"
    );

    // Detailed triage_hot projection matches custom-id feature_map (even without explicit source
    // config) and includes structured feature_map provenance.
    let hot = impromptu_flywheel::build_triage_list_payload(
        backend.as_ref(),
        &FlywheelConfig::default(),
        Some("pending"),
        Some(SOURCE_KIND_FEATURE_MAP),
    )
    .unwrap();
    let hot_items = hot["items"].as_array().unwrap();
    assert_eq!(hot_items.len(), 1);
    assert_eq!(hot_items[0]["feature_map"]["feature_id"], json!("pkg.demo"));
    assert_eq!(
        hot_items[0]["feature_map"]["gap_kind"],
        json!("status_partial")
    );
    assert_eq!(
        hot_items[0]["feature_map"]["manifest_ref"],
        json!("specs/feature-map.toml#pkg.demo")
    );
    assert!(hot["sources"].as_array().unwrap().iter().any(|s| {
        s["id"] == json!("repo_feature_map") && s["kind"] == json!(SOURCE_KIND_FEATURE_MAP)
    }));

    // Advisory builtin:feature_map_audit runs without creating duplicate health:* bindings.
    let mut hcfg = cfg.clone();
    hcfg.health.enabled = true;
    hcfg.health.suites.push(HealthSuiteConfig {
        id: "feature-map-audit".into(),
        kind: HealthSuiteKind::Static,
        gate: HealthGateMode::Advisory,
        check_cmd: vec![
            BUILTIN_FEATURE_MAP_AUDIT_CMD.into(),
            "--root".into(),
            root.to_string_lossy().into_owned(),
        ],
        ..HealthSuiteConfig::default()
    });
    hcfg.health.suites[0].validate().unwrap();
    let hr = run_health_suites(
        Arc::clone(backend),
        &caller,
        &hcfg,
        &HealthRunReq {
            suite_id: Some("feature-map-audit".into()),
            only_due: false,
            force: true,
            changed_paths: Vec::new(),
            path_changed_at_ms: std::collections::BTreeMap::new(),
            store_path: None,
        },
        100_000,
    )
    .await
    .unwrap();
    assert_eq!(hr.suites_run, 1);
    assert_eq!(hr.triage_emitted, 0);
    assert_eq!(load_all_bindings(backend.as_ref()).unwrap().len(), 1);

    // Fix manifest and run pipeline sync_once -> auto-resolves via prune_stale_bindings.
    write_file(root, "specs/feature-map.toml", &base_entry_toml(""));
    let s_fix = pipe.sync_once(&SyncSourcesReq::default()).await.unwrap();
    assert_eq!((s_fix.ingested, s_fix.updated, s_fix.pruned), (0, 0, 1));

    // flywheel.status exposes sources, supported_source_kinds, source_counts, and resolved count.
    let mut reg = DefaultCommandHandlerRegistry::new();
    let runtime = Arc::new(FlywheelCommandRuntime::new(cfg));
    register_flywheel_command_handlers(&mut reg, runtime).unwrap();
    let reg: Arc<dyn CommandHandlerRegistry> = Arc::new(reg);
    let lease = Arc::new(StoreCommandLeaseBackend::new(
        store.clone(),
        "agent:worker-fw",
    ));
    let exec = CommandExecutor::new(
        CommandExecutorConfig::new(
            "primary",
            "worker-fw",
            "agent:worker-fw",
            Some("worker".into()),
            "boot-1",
        ),
        lease,
        reg,
    );
    let mut spec = AgentCommandSpec::new(
        "cmd:fm-status",
        Handle::Agent("worker-fw".into()),
        OP_FLYWHEEL_STATUS,
        DoorClass::Read,
    );
    spec.params = json!({});
    store.seed_owner(DEFAULT_HUMAN_PRINCIPAL).unwrap();
    let ops = spec.to_commit_ops(DEFAULT_HUMAN_PRINCIPAL).unwrap();
    backend
        .commit_with_meta(
            DEFAULT_HUMAN_PRINCIPAL,
            &[Precondition::NodeVersion {
                id: "cmd:fm-status".into(),
                expected: 0,
            }],
            &ops,
            &CommitMeta::default(),
        )
        .unwrap();
    let out = exec
        .process_command("cmd:fm-status", &CancellationToken::new())
        .await
        .unwrap();
    assert!(
        matches!(out, CommandProcessOutcome::Executed { .. }),
        "expected executed flywheel.status, got {out:?}"
    );
    let status_node = store.node_get("cmd:fm-status").unwrap().unwrap();
    let result = &status_node.body["result"];
    assert!(result["supported_source_kinds"]
        .as_array()
        .unwrap()
        .contains(&json!(SOURCE_KIND_FEATURE_MAP)));
    assert_eq!(result["sources"][0]["id"], json!("repo_feature_map"));
    assert_eq!(result["sources"][0]["kind"], json!(SOURCE_KIND_FEATURE_MAP));
    assert_eq!(result["triage_counts"]["pending"], json!(0));
    assert_eq!(result["triage_counts"]["resolved"], json!(1));
    assert_eq!(
        result["source_counts"]["repo_feature_map"]["resolved"],
        json!(1)
    );

    // CLI: --list-sources, --check (passes on clean, passes on partial, fails on stale_path).
    let root_s = root.to_string_lossy().into_owned();
    run_cli_from_args(
        &[
            "feature-map".into(),
            "--list-sources".into(),
            "--json".into(),
        ],
        false,
    )
    .await
    .expect("--list-sources");
    run_cli_from_args(
        &[
            "feature-map".into(),
            "--root".into(),
            root_s.clone(),
            "--check".into(),
            "--fail-on-gaps".into(),
        ],
        false,
    )
    .await
    .expect("clean --check --fail-on-gaps");

    write_file(root, "specs/feature-map.toml", &partial);
    run_cli_from_args(
        &[
            "feature-map".into(),
            "--root".into(),
            root_s.clone(),
            "--check".into(),
        ],
        false,
    )
    .await
    .expect("partial without stale paths passes --check");
    assert!(run_cli_from_args(
        &[
            "feature-map".into(),
            "--root".into(),
            root_s.clone(),
            "--fail-on-gaps".into(),
        ],
        false,
    )
    .await
    .is_err());

    fs::remove_file(root.join("packages/demo/tests/demo_test.rs")).unwrap();
    let stale_err = run_cli_from_args(
        &[
            "feature-map".into(),
            "--root".into(),
            root_s,
            "--check".into(),
        ],
        false,
    )
    .await
    .expect_err("stale path must fail --check");
    assert!(
        stale_err.contains(FeatureGapKind::StalePath.as_str()),
        "{stale_err}"
    );
}
