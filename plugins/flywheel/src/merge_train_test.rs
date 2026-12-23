use super::*;
use impromptu_store::{in_memory_store, Caller};
use std::fs;
use std::path::Path;

const BROAD_SCOPES: &[&str] = &["ui/**", "plugins/swarm/**", "vendor/plugins/swarm/**"];
const PLUGIN_ROOTS: &[&str] = &["plugins", "vendor/plugins"];

fn candidate(id: &str, scopes: &[&str], tags: &[&str], changed: &[&str]) -> StackedCandidate {
    StackedCandidate {
        task: Node {
            id: id.to_string(),
            tags: tags.iter().map(|t| (*t).to_string()).collect(),
            owner: "agent:lead".to_string(),
            body: json!({
                "pending_cl": "209",
                "file_scopes": scopes,
            }),
            version: 1,
            updated_at: 1,
            deleted: false,
        },
        changed_files: changed.iter().map(|f| (*f).to_string()).collect(),
    }
}

fn to_repo_files(paths: &[String]) -> Vec<RepoChangedFile> {
    paths
        .iter()
        .map(|p| RepoChangedFile::new(p.clone(), false))
        .collect()
}

fn write_fixture(root: &Path, rel: &str, content: &str) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(full, content).unwrap();
}

#[test]
fn compute_merge_train_backoff_is_exponential_and_bounded() {
    let cap = crate::promote_train::MAX_MERGE_TRAIN_BACKOFF_MS as i64;
    assert_eq!(compute_merge_train_backoff_ms(0, 1), 0);
    assert_eq!(compute_merge_train_backoff_ms(0, 10), 0);
    assert_eq!(compute_merge_train_backoff_ms(30_000, 0), 30_000);
    assert_eq!(compute_merge_train_backoff_ms(30_000, 1), 30_000);
    assert_eq!(compute_merge_train_backoff_ms(30_000, 2), 60_000);
    assert_eq!(compute_merge_train_backoff_ms(30_000, 3), 120_000);
    assert_eq!(compute_merge_train_backoff_ms(30_000, 4), 240_000);
    assert_eq!(compute_merge_train_backoff_ms(30_000, 5), cap);
    assert_eq!(compute_merge_train_backoff_ms(30_000, u32::MAX), cap);
    assert_eq!(compute_merge_train_backoff_ms(10, 20), cap);
    assert_eq!(compute_merge_train_backoff_ms(1, 20), 65_536);
    assert_eq!(compute_merge_train_backoff_ms(u64::MAX, 1), cap);

    let legacy: MergeTrainState =
        serde_json::from_value(json!({ "next_batch_seq": 42, "updated_at_ms": 99 })).unwrap();
    assert_eq!(legacy.next_batch_seq, 42);
    assert_eq!(legacy.last_error, None);
    assert_eq!(legacy.last_error_phase, None);
    assert_eq!(legacy.last_error_at_ms, None);
    assert_eq!(legacy.consecutive_errors, 0);
    assert_eq!(legacy.backoff_until_ms, None);
    assert_eq!(legacy.baseline_red, None);
    assert_eq!(
        serde_json::to_value(&legacy).unwrap(),
        json!({ "next_batch_seq": 42, "updated_at_ms": 99 })
    );
}

#[test]
fn collect_touched_files_preserves_ui_and_docs_tiers_despite_broad_scopes() {
    let tmp = tempfile::tempdir().unwrap();
    write_fixture(tmp.path(), "plugins/swarm/ui/feed.css", ".feed { gap: 4px; }\n");
    write_fixture(tmp.path(), "vendor/plugins/swarm/ui/panel.css", ".panel { gap: 4px; }\n");
    write_fixture(tmp.path(), "README.md", "# Docs\n");

    let ui_item = candidate(
        "t-ui",
        BROAD_SCOPES,
        &["task", "scope:plugins/flywheel/**"],
        &[
            " vendor/plugins/swarm/ui/panel.css ",
            "plugins/swarm/ui/feed.css",
            "",
            "   ",
        ],
    );
    let ui_touched = collect_touched_files(&[ui_item]);
    assert_eq!(
        ui_touched,
        vec!["plugins/swarm/ui/feed.css", "vendor/plugins/swarm/ui/panel.css"]
    );
    let ui_files = to_repo_files(&ui_touched);
    assert_eq!(classify_batch_tier(None, &ui_files, PLUGIN_ROOTS), BatchTier::UiOnly);
    assert_eq!(
        classify_batch_tier(Some(tmp.path()), &ui_files, PLUGIN_ROOTS),
        BatchTier::UiOnly
    );

    let doc_item = candidate("t-doc", BROAD_SCOPES, &["task"], &["README.md"]);
    let doc_touched = collect_touched_files(&[doc_item]);
    assert_eq!(doc_touched, vec!["README.md"]);
    let doc_files = to_repo_files(&doc_touched);
    assert_eq!(classify_batch_tier(None, &doc_files, PLUGIN_ROOTS), BatchTier::DocsOnly);
    assert_eq!(
        classify_batch_tier(Some(tmp.path()), &doc_files, PLUGIN_ROOTS),
        BatchTier::DocsOnly
    );
}

#[test]
fn collect_touched_files_falls_back_to_scopes_only_when_changed_files_empty() {
    let expected_scopes = vec!["plugins/swarm", "ui", "vendor/plugins/swarm"];

    for changed in [&[][..], &["", "   ", "\t"][..]] {
        let item = candidate("t-empty", BROAD_SCOPES, &["task"], changed);
        let touched = collect_touched_files(&[item]);
        assert_eq!(touched, expected_scopes);
        assert_eq!(
            classify_batch_tier(None, &to_repo_files(&touched), PLUGIN_ROOTS),
            BatchTier::Binary
        );
    }

    let ui_item = candidate("t-ui", BROAD_SCOPES, &["task"], &["plugins/swarm/ui/feed.css"]);
    let empty_sibling = candidate("t-fb", &["plugins/feedback/**"], &["task"], &[]);
    assert_eq!(
        collect_touched_files(&[ui_item, empty_sibling]),
        vec!["plugins/feedback", "plugins/swarm/ui/feed.css"]
    );
}

#[tokio::test]
async fn verify_and_peel_emits_exact_scope_and_touched_files_for_broad_scoped_tasks() {
    let tmp = tempfile::tempdir().unwrap();
    let int_ws = tmp.path().join("int_ws");
    let log_path = tmp.path().join("verify.log");
    let script_path = tmp.path().join("verify.sh");
    write_fixture(&int_ws, "plugins/swarm/ui/feed.css", ".feed { gap: 4px; }\n");
    write_fixture(&int_ws, "vendor/plugins/swarm/ui/panel.css", ".panel { gap: 4px; }\n");
    write_fixture(&int_ws, "README.md", "# Docs\n");
    fs::write(
        &script_path,
        format!(
            "#!/bin/sh\nprintf '%s|%s\\n' \"$FLYWHEEL_PRESUBMIT_SCOPE\" \"$FLYWHEEL_TOUCHED_FILES\" > \"{}\"\n",
            log_path.display()
        ),
    )
    .unwrap();

    let mut cfg = FlywheelConfig::default();
    cfg.promotion.plugin_roots = PLUGIN_ROOTS.iter().map(|s| (*s).to_string()).collect();
    cfg.landing.pre_submit_verify_cmds =
        vec![vec!["/bin/sh".to_string(), script_path.display().to_string()]];

    let train = PromoteTrain::new(
        in_memory_store(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
    );
    let coord = MergeTrainCoordinator::new(&train, Arc::new(ShellIntegrationWorkspaceOps));

    let cases: &[(&str, &[&str], &str)] = &[
        (
            "t-ui",
            &["plugins/swarm/ui/feed.css", "vendor/plugins/swarm/ui/panel.css"],
            "ui_only|plugins/swarm/ui/feed.css,vendor/plugins/swarm/ui/panel.css",
        ),
        ("t-doc", &["README.md"], "docs_only|README.md"),
        ("t-empty", &[], "code|plugins/swarm,ui,vendor/plugins/swarm"),
    ];

    for (id, changed, expected) in cases {
        let mut prep = IntegrationPrepReceipt {
            workspace_root: int_ws.clone(),
            base_rev: Some(100),
        };
        let mut stacked = vec![candidate(id, BROAD_SCOPES, &["task"], changed)];
        let mut bctx = BatchRunCtx {
            batch_id: 1,
            min_base_rev: Some(100),
            prep_start_ms: 0,
            active_promote: None,
            prior_baseline_red: None,
            baseline_recovery: false,
            shrunk_for_timeout: false,
            baseline_confirmed_green: false,
            stack_verified: false,
            phase: PHASE_VERIFYING,
            workspace_prepared: true,
            report: SubmitRunReport::default(),
            peeled_conflicts: 0,
            isolated_commit_err: None,
            cfg: &cfg,
        };
        coord
            .verify_and_peel(&mut bctx, &mut prep, &mut stacked)
            .await
            .unwrap();
        assert_eq!(bctx.peeled_conflicts, 0, "unexpected peel for {id}: {:?}", bctx.report);
        assert_eq!(stacked.len(), 1, "expected {id} to remain stacked");
        assert_eq!(fs::read_to_string(&log_path).unwrap().trim(), *expected);
    }
}
