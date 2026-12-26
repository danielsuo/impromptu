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
    write_fixture(
        tmp.path(),
        "plugins/swarm/ui/feed.css",
        ".feed { gap: 4px; }\n",
    );
    write_fixture(
        tmp.path(),
        "vendor/plugins/swarm/ui/panel.css",
        ".panel { gap: 4px; }\n",
    );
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
        vec![
            "plugins/swarm/ui/feed.css",
            "vendor/plugins/swarm/ui/panel.css"
        ]
    );
    let ui_files = to_repo_files(&ui_touched);
    assert_eq!(
        classify_batch_tier(None, &ui_files, PLUGIN_ROOTS),
        BatchTier::UiOnly
    );
    assert_eq!(
        classify_batch_tier(Some(tmp.path()), &ui_files, PLUGIN_ROOTS),
        BatchTier::UiOnly
    );

    let doc_item = candidate("t-doc", BROAD_SCOPES, &["task"], &["README.md"]);
    let doc_touched = collect_touched_files(&[doc_item]);
    assert_eq!(doc_touched, vec!["README.md"]);
    let doc_files = to_repo_files(&doc_touched);
    assert_eq!(
        classify_batch_tier(None, &doc_files, PLUGIN_ROOTS),
        BatchTier::DocsOnly
    );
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

    let ui_item = candidate(
        "t-ui",
        BROAD_SCOPES,
        &["task"],
        &["plugins/swarm/ui/feed.css"],
    );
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
    write_fixture(
        &int_ws,
        "plugins/swarm/ui/feed.css",
        ".feed { gap: 4px; }\n",
    );
    write_fixture(
        &int_ws,
        "vendor/plugins/swarm/ui/panel.css",
        ".panel { gap: 4px; }\n",
    );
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
    cfg.landing.pre_submit_verify_cmds = vec![vec![
        "/bin/sh".to_string(),
        script_path.display().to_string(),
    ]];

    let train = PromoteTrain::new(
        in_memory_store(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
    );
    let coord = MergeTrainCoordinator::new(&train, Arc::new(ShellIntegrationWorkspaceOps));

    let cases: &[(&str, &[&str], &str)] = &[
        (
            "t-ui",
            &[
                "plugins/swarm/ui/feed.css",
                "vendor/plugins/swarm/ui/panel.css",
            ],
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
        let mut bctx = BatchRunCtx::new(1, Some(100), 0, None, None, false, &cfg);
        bctx.phase = PHASE_VERIFYING;
        bctx.workspace_prepared = true;
        coord
            .verify_and_peel(&mut bctx, &mut prep, &mut stacked)
            .await
            .unwrap();
        assert_eq!(
            bctx.peeled_conflicts, 0,
            "unexpected peel for {id}: {:?}",
            bctx.report
        );
        assert_eq!(stacked.len(), 1, "expected {id} to remain stacked");
        assert_eq!(fs::read_to_string(&log_path).unwrap().trim(), *expected);
    }
}

struct AdvancingBaseOps {
    ws_root: PathBuf,
    next_rev: std::sync::atomic::AtomicU64,
    active_ws: std::sync::Mutex<(Option<u64>, Vec<String>)>,
    requested_floors: std::sync::Mutex<Vec<Option<u64>>>,
    clean_probes: std::sync::atomic::AtomicUsize,
    code_red_below: u64,
    solo_bad: Vec<String>,
    pair_bad: Vec<(String, String)>,
}

impl AdvancingBaseOps {
    fn new(
        ws_root: PathBuf,
        start_rev: u64,
        code_red_below: u64,
        solo_bad: &[&str],
        pair_bad: &[(&str, &str)],
    ) -> Self {
        Self {
            ws_root,
            next_rev: std::sync::atomic::AtomicU64::new(start_rev),
            active_ws: std::sync::Mutex::new((Some(start_rev - 1), Vec::new())),
            requested_floors: std::sync::Mutex::new(Vec::new()),
            clean_probes: std::sync::atomic::AtomicUsize::new(0),
            code_red_below,
            solo_bad: solo_bad.iter().map(|s| (*s).to_string()).collect(),
            pair_bad: pair_bad
                .iter()
                .map(|(a, b)| ((*a).to_string(), (*b).to_string()))
                .collect(),
        }
    }

    fn seed_initial(&self, rev: u64, ids: &[&str]) {
        *self.active_ws.lock().unwrap() =
            (Some(rev), ids.iter().map(|s| (*s).to_string()).collect());
    }
}

impl IntegrationWorkspaceOps for AdvancingBaseOps {
    fn reset_and_prepare<'a>(
        &'a self,
        base_rev: Option<u64>,
        _cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<IntegrationPrepReceipt, String>> {
        Box::pin(async move {
            self.requested_floors.lock().unwrap().push(base_rev);
            let next = self
                .next_rev
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let rev = base_rev.map_or(next, |floor| next.max(floor));
            *self.active_ws.lock().unwrap() = (Some(rev), Vec::new());
            Ok(IntegrationPrepReceipt {
                workspace_root: self.ws_root.clone(),
                base_rev: Some(rev),
            })
        })
    }

    fn prepare_candidate_disjoint<'a>(
        &'a self,
        _task: &'a Node,
        _cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<CandidatePrepOutcome, String>> {
        Box::pin(async { Ok(CandidatePrepOutcome::Ready) })
    }

    fn try_stack_candidate<'a>(
        &'a self,
        task: &'a Node,
        prep: &'a IntegrationPrepReceipt,
        _cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<StackCandidateOutcome, String>> {
        Box::pin(async move {
            let mut ws = self.active_ws.lock().unwrap();
            assert_eq!(
                ws.0, prep.base_rev,
                "must stack onto current prepared base_rev"
            );
            ws.1.push(task.id.clone());
            Ok(StackCandidateOutcome::Merged {
                rev_id: format!("rev-{}", task.id),
                changed_files: Vec::new(),
            })
        })
    }

    fn verify_merged_stack<'a>(
        &'a self,
        prep: &'a IntegrationPrepReceipt,
        stacked: &'a [&'a Node],
        _scope: &'a PreSubmitCheckScope,
        touched_files: &'a [String],
        _cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<VerifyStackOutcome, String>> {
        Box::pin(async move {
            let ids: Vec<String> = stacked.iter().map(|n| n.id.clone()).collect();
            {
                let ws = self.active_ws.lock().unwrap();
                assert_eq!(
                    ws.0, prep.base_rev,
                    "verify must run on active workspace base_rev"
                );
                assert_eq!(
                    ws.1, ids,
                    "verify stacked refs must match active workspace commits"
                );
            }
            if ids.is_empty() {
                self.clean_probes
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            let is_code = touched_files.iter().any(|f| f.ends_with(".rs"));
            let rev = prep.base_rev.unwrap_or(0);
            if is_code && rev < self.code_red_below {
                return Ok(VerifyStackOutcome::Failed {
                    failing_check: "rust".to_string(),
                    error: format!("baseline red at {rev}"),
                });
            }
            for bad in &self.solo_bad {
                if ids.iter().any(|id| id == bad) {
                    return Ok(VerifyStackOutcome::Failed {
                        failing_check: "rust".to_string(),
                        error: format!("culprit {bad} failed at {rev}"),
                    });
                }
            }
            for (a, b) in &self.pair_bad {
                if ids.iter().any(|id| id == a) && ids.iter().any(|id| id == b) {
                    return Ok(VerifyStackOutcome::Failed {
                        failing_check: "rust".to_string(),
                        error: format!("interaction {a}+{b} failed at {rev}"),
                    });
                }
            }
            Ok(VerifyStackOutcome::Passed {
                checks: vec!["rust".to_string()],
                duration_ms: 1,
            })
        })
    }

    fn check_head_and_rebase<'a>(
        &'a self,
        _base_rev: Option<u64>,
        _stacked: &'a [&'a Node],
        _touched_files: &'a [String],
        prep: &'a IntegrationPrepReceipt,
        _cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<HeadRebaseOutcome, String>> {
        Box::pin(async move {
            Ok(HeadRebaseOutcome::FastForward {
                head_rev: prep.base_rev.unwrap_or(0),
            })
        })
    }
}

async fn run_advancing_verify(
    ops: Arc<AdvancingBaseOps>,
    initial_rev: u64,
    items: Vec<StackedCandidate>,
) -> (
    Result<(), String>,
    Vec<String>,
    Vec<String>,
    Option<BaselineRedDiagnostic>,
) {
    let store = in_memory_store();
    let lead = Caller::agent("lead").unwrap();
    for item in &items {
        store
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some(item.task.id.clone()),
                    tags: vec![
                        "task".into(),
                        "channel:imp::flywheel".into(),
                        "status:approved".into(),
                    ],
                    owner: "agent:lead".into(),
                    body: item.task.body.clone(),
                }],
            )
            .unwrap();
    }
    let mut cfg = FlywheelConfig::default();
    cfg.landing.merge_train_enabled = true;
    cfg.promotion.plugin_roots = PLUGIN_ROOTS.iter().map(|s| (*s).to_string()).collect();
    let train = PromoteTrain::new(store, lead, Arc::new(std::sync::RwLock::new(cfg.clone())));
    let dyn_ops: Arc<dyn IntegrationWorkspaceOps> = ops.clone();
    let coord = MergeTrainCoordinator::new(&train, dyn_ops);
    let ids: Vec<&str> = items.iter().map(|c| c.task.id.as_str()).collect();
    ops.seed_initial(initial_rev, &ids);
    let mut prep = IntegrationPrepReceipt {
        workspace_root: ops.ws_root.clone(),
        base_rev: Some(initial_rev),
    };
    let mut stacked = items;
    let mut bctx = BatchRunCtx::new(1, Some(initial_rev), 0, None, None, false, &cfg);
    bctx.phase = PHASE_VERIFYING;
    bctx.workspace_prepared = true;
    let res = coord
        .verify_and_peel(&mut bctx, &mut prep, &mut stacked)
        .await
        .map_err(|e| format!("{e:?}"));
    let kept = stacked.into_iter().map(|s| s.task.id).collect();
    let peeled = bctx.report.conflicts;
    (res, kept, peeled, bctx.report.baseline_red)
}

#[tokio::test]
async fn bisect_with_monotonically_advancing_base_rev_isolates_culprits_without_livelock() {
    let tmp = tempfile::tempdir().unwrap();
    let code = |id: &str| {
        let p = format!("plugins/swarm/src/{id}.rs");
        candidate(id, &["plugins/swarm/**"], &["task"], &[p.as_str()])
    };
    let ui = |id: &str| {
        let p = format!("plugins/swarm/ui/{id}.css");
        candidate(id, &["plugins/swarm/ui/**"], &["task"], &[p.as_str()])
    };

    // 1. Same-tier 5-task stack with two culprits at `lo >= 1` (`bad2` solo, `bad4` interacting
    //    with `g0`) while global `@HEAD` advances on every prepare: isolates both with 0 clean
    //    probes and never aborts with `base_rev kept advancing`.
    let ops1 = Arc::new(AdvancingBaseOps::new(
        tmp.path().to_path_buf(),
        101,
        0,
        &["bad2"],
        &[("g0", "bad4")],
    ));
    let (res1, kept1, peeled1, red1) = run_advancing_verify(
        ops1.clone(),
        100,
        vec![
            code("g0"),
            code("g1"),
            code("bad2"),
            code("g3"),
            code("bad4"),
        ],
    )
    .await;
    res1.expect("same-tier advancing base_rev must not livelock");
    assert_eq!(kept1, vec!["g0", "g1", "g3"]);
    assert_eq!(peeled1, vec!["bad2", "bad4"]);
    assert!(red1.is_none());
    assert_eq!(
        ops1.clean_probes.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "same-tier bisection must run zero clean-baseline probes"
    );
    assert_eq!(
        *ops1.requested_floors.lock().unwrap(),
        vec![
            Some(100),
            Some(101),
            Some(100),
            Some(103),
            Some(104),
            Some(103),
        ],
        "bisection steps must ratchet the requested floor to each resolved sub_prep base_rev"
    );

    // 2. Baseline red for `rev < 202` and healed mid-bisect at `202` on all-healthy `[g0, g1, g2]`:
    //    recheck on `202` passes -> `BaselineAdvanced` reuses `[g0, g1]` in place, stacks only `g2`
    //    (zero redundant rebuild reset), and lands all 3 with 0 false peels.
    let ops2 = Arc::new(AdvancingBaseOps::new(
        tmp.path().to_path_buf(),
        201,
        202,
        &[],
        &[],
    ));
    let (res2, kept2, peeled2, red2) =
        run_advancing_verify(ops2.clone(), 200, vec![code("g0"), code("g1"), code("g2")]).await;
    res2.expect("healed mid-bisect baseline must succeed");
    assert_eq!(kept2, vec!["g0", "g1", "g2"]);
    assert!(peeled2.is_empty());
    assert!(red2.is_none());
    assert_eq!(
        *ops2.requested_floors.lock().unwrap(),
        vec![Some(200), Some(201)],
        "complete verified prefix on 202 must be reused without a third reset_and_prepare"
    );
    assert_eq!(ops2.active_ws.lock().unwrap().0, Some(202));

    // 3. Baseline heals at `302` mid-bisect while tail `bad2` is genuinely broken: `g1` is NOT
    //    falsely peeled, and `bad2` is subsequently isolated on the healed baseline.
    let ops3 = Arc::new(AdvancingBaseOps::new(
        tmp.path().to_path_buf(),
        301,
        302,
        &["bad2"],
        &[],
    ));
    let (res3, kept3, peeled3, red3) =
        run_advancing_verify(ops3, 300, vec![code("g0"), code("g1"), code("bad2")]).await;
    res3.expect("healed baseline followed by genuine tail culprit must isolate bad2");
    assert_eq!(kept3, vec!["g0", "g1"]);
    assert_eq!(peeled3, vec!["bad2"]);
    assert!(red3.is_none());

    // 4. Mixed-tier `[ui0, code1, code2]` with advancing `base_rev`:
    //    (a) persistently red code baseline reports `BaselineRed` (0 false peels, 0 error);
    //    (b) green baseline isolates cross-tier `ui0 + code1` culprit and retains `[ui0, code2]`;
    //    (c) baseline healing on clean probe (`403`) lands all 3 with 0 false peels.
    let ops4a = Arc::new(AdvancingBaseOps::new(
        tmp.path().to_path_buf(),
        401,
        u64::MAX,
        &[],
        &[],
    ));
    let (res4a, kept4a, peeled4a, red4a) =
        run_advancing_verify(ops4a, 400, vec![ui("ui0"), code("code1"), code("code2")]).await;
    res4a.expect("mixed-tier red baseline on advancing base_rev must record BaselineRed");
    assert!(kept4a.is_empty() && peeled4a.is_empty());
    assert_eq!(
        red4a.expect("expected BaselineRed").deferred_task_ids,
        vec!["ui0", "code1", "code2"]
    );

    let ops4b = Arc::new(AdvancingBaseOps::new(
        tmp.path().to_path_buf(),
        501,
        0,
        &[],
        &[("ui0", "code1")],
    ));
    let (res4b, kept4b, peeled4b, red4b) = run_advancing_verify(
        ops4b.clone(),
        500,
        vec![ui("ui0"), code("code1"), code("code2")],
    )
    .await;
    res4b.expect("mixed-tier cross-candidate culprit on advancing base_rev must isolate code1");
    assert_eq!(kept4b, vec!["ui0", "code2"]);
    assert_eq!(peeled4b, vec!["code1"]);
    assert!(red4b.is_none());
    assert_eq!(
        ops4b.clean_probes.load(std::sync::atomic::Ordering::SeqCst),
        1
    );

    let ops4c = Arc::new(AdvancingBaseOps::new(
        tmp.path().to_path_buf(),
        601,
        603,
        &[],
        &[],
    ));
    let (res4c, kept4c, peeled4c, red4c) =
        run_advancing_verify(ops4c, 600, vec![ui("ui0"), code("code1"), code("code2")]).await;
    res4c.expect("mixed-tier baseline healing on clean probe must land all 3");
    assert_eq!(kept4c, vec!["ui0", "code1", "code2"]);
    assert!(peeled4c.is_empty() && red4c.is_none());
}

fn new_test_train(store: Store, cfg: FlywheelConfig) -> PromoteTrain {
    PromoteTrain::new(
        store,
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg)),
    )
}

fn trace_events(store: &Store) -> Vec<serde_json::Value> {
    store
        .events_since(0, Some(256))
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == EVENT_TRACE_PROMOTE_TRAIN)
        .map(|e| e.payload)
        .collect()
}

fn seed_approved_task(store: &Store, id: &str, scope: &str, cl: &str) {
    let caller = Caller::new("human:owner");
    store
        .commit_as(
            &caller,
            &[],
            &[impromptu_store::CommitOp::PutNode {
                id: Some(id.to_string()),
                owner: "human:owner".to_string(),
                body: json!({
                    "title": id,
                    "priority": 2,
                    "file_scopes": [scope],
                    "pending_cl": cl,
                }),
                tags: vec![
                    "task".to_string(),
                    "channel:imp::flywheel".to_string(),
                    "status:approved".to_string(),
                ],
            }],
        )
        .unwrap();
}

fn shell_train_cfg(int_ws: &std::path::Path, repo_root: &std::path::Path) -> FlywheelConfig {
    let mut cfg = FlywheelConfig {
        enabled: true,
        ..Default::default()
    };
    cfg.workspace.root = Some(repo_root.display().to_string());
    cfg.landing.merge_train_enabled = true;
    cfg.landing.integration_workspace_root = Some(int_ws.display().to_string());
    cfg.landing.verify_timeout_secs = Some(1);
    cfg.landing.submit_timeout_secs = 1;
    cfg.landing.retry_backoff_ms = 30_000;
    cfg.landing.submit_cmd = Some(vec![
        "/bin/sh".to_string(),
        "-c".to_string(),
        r#"printf '{"submitted_cl":%s}\n' "$FLYWHEEL_PENDING_CL""#.to_string(),
    ]);
    cfg
}

fn write_exec_script(path: &std::path::Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[tokio::test]
async fn hung_verifying_reaps_child_pgid_caps_bisect_budget_and_unblocks_siblings() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_root = tmp.path().join("live");
    let int_ws = tmp.path().join("int_ws");
    fs::create_dir_all(&repo_root).unwrap();
    fs::create_dir_all(&int_ws).unwrap();

    // (a) Shell verify spawns a background grandchild that sleeps 300s and hangs: timeout kills the
    //     entire child PGID, clears `active_prep`, leaves `consecutive_errors == 0`, and recovers.
    let grandchild_pid_file = tmp.path().join("grandchild.pid");
    let pass_flag = tmp.path().join("verify_pass");
    let verify_script = tmp.path().join("verify_hang.sh");
    write_exec_script(
        &verify_script,
        &format!(
            "#!/bin/sh\nif [ -f '{}' ]; then exit 0; fi\nsleep 300 &\necho $! > '{}'\nwait\n",
            pass_flag.display(),
            grandchild_pid_file.display()
        ),
    );
    let mut cfg = shell_train_cfg(&int_ws, &repo_root);
    cfg.landing.retry_backoff_ms = 0;
    cfg.landing.pre_submit_verify_cmds = vec![vec![verify_script.display().to_string()]];

    let store = in_memory_store();
    seed_approved_task(&store, "task-hang", "plugins/a/**", "9001");
    let train = new_test_train(store.clone(), cfg);

    let started = Instant::now();
    let rep1 = train.run_submit_once().await.unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "hung verify must terminate within verify_timeout_secs, took {:?}",
        started.elapsed()
    );
    assert_eq!(rep1.tempfails, vec!["task-hang"]);
    assert!(rep1.conflicts.is_empty() && rep1.failed.is_empty());

    let gpid: u32 = fs::read_to_string(&grandchild_pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    for _ in 0..20 {
        if !is_prep_pid_alive(gpid) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        !is_prep_pid_alive(gpid),
        "grandchild pid {gpid} must be reaped with its process group on verify timeout"
    );
    let (mt1, _) = train.load_merge_train_state().unwrap();
    assert!(mt1.active_prep.is_none());
    assert_eq!(mt1.consecutive_errors, 0);
    assert!(mt1.backoff_until_ms.is_none());

    fs::write(&pass_flag, "ok").unwrap();
    let rep2 = train.run_submit_once().await.unwrap();
    assert_eq!(rep2.submitted, vec![("task-hang".to_string(), 9001)]);

    // (b) Multi-step bisect exceeding `verify_phase_budget` (2s) aborts cleanly without peeling
    //     innocent cards, cools down only head `t0`, heartbeats `active_prep`, and lets the very
    //     next tick submit healthy siblings `t1..t3`.
    struct SlowBisectOps {
        ws_root: PathBuf,
        slow_fail_all: Arc<std::sync::atomic::AtomicBool>,
    }
    impl IntegrationWorkspaceOps for SlowBisectOps {
        fn prepare_candidate_disjoint<'a>(
            &'a self,
            _task: &'a Node,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<CandidatePrepOutcome, String>> {
            Box::pin(async { Ok(CandidatePrepOutcome::Ready) })
        }
        fn check_head_and_rebase<'a>(
            &'a self,
            base_rev: Option<u64>,
            _stacked: &'a [&'a Node],
            _touched: &'a [String],
            _prep: &'a IntegrationPrepReceipt,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<HeadRebaseOutcome, String>> {
            Box::pin(async move {
                Ok(HeadRebaseOutcome::FastForward {
                    head_rev: base_rev.unwrap_or(100),
                })
            })
        }
        fn reset_and_prepare<'a>(
            &'a self,
            base_rev: Option<u64>,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<IntegrationPrepReceipt, String>> {
            Box::pin(async move {
                Ok(IntegrationPrepReceipt {
                    workspace_root: self.ws_root.clone(),
                    base_rev: Some(base_rev.unwrap_or(100)),
                })
            })
        }
        fn try_stack_candidate<'a>(
            &'a self,
            task: &'a Node,
            _prep: &'a IntegrationPrepReceipt,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<StackCandidateOutcome, String>> {
            let f = format!("plugins/{}/lib.rs", task.id);
            Box::pin(async move {
                Ok(StackCandidateOutcome::Merged {
                    changed_files: vec![f],
                    rev_id: String::new(),
                })
            })
        }
        fn verify_merged_stack<'a>(
            &'a self,
            _prep: &'a IntegrationPrepReceipt,
            stacked: &'a [&'a Node],
            _scope: &'a PreSubmitCheckScope,
            _touched: &'a [String],
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<VerifyStackOutcome, String>> {
            let should_fail = !stacked.is_empty()
                && (self.slow_fail_all.load(std::sync::atomic::Ordering::SeqCst)
                    || stacked.iter().any(|n| n.id == "t0"));
            Box::pin(async move {
                if should_fail {
                    tokio::time::sleep(Duration::from_millis(800)).await;
                    Ok(VerifyStackOutcome::Failed {
                        failing_check: "rust#0".to_string(),
                        error: "compile error".to_string(),
                    })
                } else {
                    Ok(VerifyStackOutcome::Passed {
                        checks: vec!["rust#0".to_string()],
                        duration_ms: 1,
                    })
                }
            })
        }
    }

    let cfg_b = shell_train_cfg(&int_ws, &repo_root);
    let store_b = in_memory_store();
    for (id, cl) in [
        ("t0", "9100"),
        ("t1", "9101"),
        ("t2", "9102"),
        ("t3", "9103"),
    ] {
        seed_approved_task(&store_b, id, &format!("plugins/{id}/**"), cl);
    }
    let slow_fail_all = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let train_b =
        new_test_train(store_b.clone(), cfg_b).with_integration_ops(Arc::new(SlowBisectOps {
            ws_root: int_ws.clone(),
            slow_fail_all: Arc::clone(&slow_fail_all),
        }));
    let started_b = Instant::now();
    let rep_b1 = train_b.run_submit_once().await.unwrap();
    assert!(
        started_b.elapsed() < Duration::from_secs(4),
        "verify phase budget must cap multi-step bisection, took {:?}",
        started_b.elapsed()
    );
    assert_eq!(rep_b1.tempfails, vec!["t0"]);
    assert_eq!(rep_b1.deferred, vec!["t1", "t2", "t3"]);
    assert!(rep_b1.conflicts.is_empty() && rep_b1.failed.is_empty());
    let (mt_b1, _) = train_b.load_merge_train_state().unwrap();
    assert!(mt_b1.active_prep.is_none());
    assert_eq!(mt_b1.consecutive_errors, 0);

    // Next tick drains healthy siblings immediately while `t0` sits in per-task cooldown.
    slow_fail_all.store(false, std::sync::atomic::Ordering::SeqCst);
    let rep_b2 = train_b.run_submit_once().await.unwrap();
    let mut landed: Vec<&str> = rep_b2.submitted.iter().map(|(id, _)| id.as_str()).collect();
    // Disjoint-scope candidates submit concurrently in a JoinSet, so completion order varies.
    landed.sort_unstable();
    assert_eq!(landed, vec!["t1", "t2", "t3"]);

    // (c) Even an `ops` future stuck in `future::pending()` times out and clears `active_prep`.
    struct PendingVerifyOps(PathBuf);
    impl IntegrationWorkspaceOps for PendingVerifyOps {
        fn prepare_candidate_disjoint<'a>(
            &'a self,
            _task: &'a Node,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<CandidatePrepOutcome, String>> {
            Box::pin(async { Ok(CandidatePrepOutcome::Ready) })
        }
        fn check_head_and_rebase<'a>(
            &'a self,
            base_rev: Option<u64>,
            _stacked: &'a [&'a Node],
            _touched: &'a [String],
            _prep: &'a IntegrationPrepReceipt,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<HeadRebaseOutcome, String>> {
            Box::pin(async move {
                Ok(HeadRebaseOutcome::FastForward {
                    head_rev: base_rev.unwrap_or(100),
                })
            })
        }
        fn reset_and_prepare<'a>(
            &'a self,
            _base_rev: Option<u64>,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<IntegrationPrepReceipt, String>> {
            Box::pin(async move {
                Ok(IntegrationPrepReceipt {
                    workspace_root: self.0.clone(),
                    base_rev: Some(100),
                })
            })
        }
        fn try_stack_candidate<'a>(
            &'a self,
            _task: &'a Node,
            _prep: &'a IntegrationPrepReceipt,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<StackCandidateOutcome, String>> {
            Box::pin(async {
                Ok(StackCandidateOutcome::Merged {
                    changed_files: vec!["plugins/p/lib.rs".to_string()],
                    rev_id: String::new(),
                })
            })
        }
        fn verify_merged_stack<'a>(
            &'a self,
            _prep: &'a IntegrationPrepReceipt,
            _stacked: &'a [&'a Node],
            _scope: &'a PreSubmitCheckScope,
            _touched: &'a [String],
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<VerifyStackOutcome, String>> {
            Box::pin(std::future::pending())
        }
    }
    let cfg_c = shell_train_cfg(&int_ws, &repo_root);
    let store_c = in_memory_store();
    seed_approved_task(&store_c, "task-pending", "plugins/p/**", "9200");
    let train_c =
        new_test_train(store_c, cfg_c).with_integration_ops(Arc::new(PendingVerifyOps(int_ws)));
    let started_c = Instant::now();
    let rep_c = train_c.run_submit_once().await.unwrap();
    assert!(started_c.elapsed() < Duration::from_secs(4));
    assert_eq!(rep_c.tempfails, vec!["task-pending"]);
    assert!(train_c
        .load_merge_train_state()
        .unwrap()
        .0
        .active_prep
        .is_none());
}

#[tokio::test]
async fn recovers_expired_or_dead_owner_active_prep_even_when_host_pid_alive() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_root = tmp.path().join("live");
    let int_ws = tmp.path().join("int_ws");
    fs::create_dir_all(&repo_root).unwrap();
    fs::create_dir_all(&int_ws).unwrap();

    let prep_count = tmp.path().join("prep_count");
    let prep_script = tmp.path().join("prep.sh");
    write_exec_script(
        &prep_script,
        &format!(
            "#!/bin/sh\necho x >> '{}'\nprintf '{{\"workspace_root\":\"{}\",\"base_rev\":9500}}\\n'\n",
            prep_count.display(),
            int_ws.display()
        ),
    );
    let mut cfg = shell_train_cfg(&int_ws, &repo_root);
    cfg.landing.integration_prepare_cmd = Some(vec![prep_script.display().to_string()]);
    cfg.landing.integration_stack_cmd = Some(vec![
        "/bin/sh".to_string(),
        "-c".to_string(),
        r#"printf '{"changed_files":["plugins/a/lib.rs"]}\n'"#.to_string(),
    ]);

    let store = in_memory_store();
    let train = new_test_train(store.clone(), cfg.clone());
    // Complete initial boot recovery (no tasks queued yet).
    assert!(train.run_submit_once().await.unwrap().submitted.is_empty());
    assert!(train.is_boot_recovered());

    seed_approved_task(&store, "task-after-wedge", "plugins/a/**", "9301");
    let now_ms = store.now_ms();

    // 1. Fresh in-lease `active_prep` owned by live host PID holds the lease (no clobber).
    let (_, ver) = train.load_merge_train_state().unwrap();
    let held = MergeTrainState {
        next_batch_seq: 1484,
        updated_at_ms: now_ms,
        active_prep: Some(ActivePrepState {
            batch_id: 1484,
            base_rev: Some(499),
            phase: PHASE_VERIFYING.to_string(),
            candidate_task_ids: vec!["task-after-wedge".to_string()],
            pid: std::process::id(),
            started_at_ms: now_ms,
        }),
        ..Default::default()
    };
    train.save_merge_train_state(&held, ver).unwrap();
    let rep_held = train.run_submit_once().await.unwrap();
    assert!(rep_held.submitted.is_empty());
    assert_eq!(
        train
            .load_merge_train_state()
            .unwrap()
            .0
            .active_prep
            .unwrap()
            .batch_id,
        1484
    );

    // 2. Expired `active_prep` owned by STILL-ALIVE host PID (`imp store --listen`) is
    //    deterministically recovered post-boot: workspace resets, `stale_prep_recovered` emits,
    //    `next_batch_seq` advances monotonically past 1484, and the queued card submits.
    let lease_ms = active_prep_lease_ms(&cfg, PHASE_VERIFYING);
    let (mut expired, ver2) = train.load_merge_train_state().unwrap();
    expired.updated_at_ms = now_ms - lease_ms - 1_000;
    expired.active_prep.as_mut().unwrap().started_at_ms = now_ms - lease_ms - 5_000;
    train.save_merge_train_state(&expired, ver2).unwrap();

    let rep_recovered = train.run_submit_once().await.unwrap();
    assert_eq!(
        rep_recovered.submitted,
        vec![("task-after-wedge".to_string(), 9301)]
    );
    let (post, _) = train.load_merge_train_state().unwrap();
    assert!(post.active_prep.is_none());
    assert_eq!(post.next_batch_seq, 1485);
    assert_eq!(post.consecutive_errors, 0);

    let events = trace_events(&store);
    let rec_ev = events
        .iter()
        .find(|e| e["action"] == ACTION_STALE_PREP_RECOVERED)
        .expect("expected stale_prep_recovered trace event");
    assert_eq!(rec_ev["reason"], REASON_PREP_LEASE_EXPIRED);
    assert_eq!(rec_ev["batch_id"], 1484);
    assert_eq!(rec_ev["stale_pid"], std::process::id());

    // 3. Fresh in-lease `active_prep` owned by a DEAD non-self PID recovers immediately without
    //    waiting for lease expiry (`reason == "prep_owner_dead"`).
    let mut exited = std::process::Command::new("/bin/true").spawn().unwrap();
    let dead_pid = exited.id();
    let _ = exited.wait();
    if !is_prep_pid_alive(dead_pid) {
        seed_approved_task(&store, "task-dead-pid", "plugins/b/**", "9302");
        let now2 = store.now_ms();
        let (mut dead_st, ver3) = train.load_merge_train_state().unwrap();
        dead_st.updated_at_ms = now2;
        dead_st.active_prep = Some(ActivePrepState {
            batch_id: 1485,
            base_rev: Some(500),
            phase: PHASE_VERIFYING.to_string(),
            candidate_task_ids: vec!["task-dead-pid".to_string()],
            pid: dead_pid,
            started_at_ms: now2,
        });
        train.save_merge_train_state(&dead_st, ver3).unwrap();
        let rep_dead = train.run_submit_once().await.unwrap();
        assert_eq!(
            rep_dead.submitted,
            vec![("task-dead-pid".to_string(), 9302)]
        );
        let evs2 = trace_events(&store);
        assert!(evs2.iter().any(|e| {
            e["action"] == ACTION_STALE_PREP_RECOVERED
                && e["reason"] == REASON_PREP_OWNER_DEAD
                && e["batch_id"] == 1485
        }));
    }
}

#[tokio::test]
async fn exit75_index_lag_and_advancing_base_defer_without_consecutive_errors_stall() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_root = tmp.path().join("live");
    let int_ws = tmp.path().join("int_ws");
    fs::create_dir_all(&repo_root).unwrap();
    fs::create_dir_all(&int_ws).unwrap();

    let ready_flag = tmp.path().join("head_caught_up");
    let prep_script = tmp.path().join("prep_lag.sh");
    write_exec_script(
        &prep_script,
        &format!(
            "#!/bin/sh\nif [ ! -f '{}' ]; then\n  echo 'Error: vcs head rev 410 lags required floor rev 420' >&2\n  exit 75\nfi\nprintf '{{\"workspace_root\":\"{}\",\"base_rev\":420}}\\n'\n",
            ready_flag.display(),
            int_ws.display()
        ),
    );
    let mut cfg = shell_train_cfg(&int_ws, &repo_root);
    cfg.landing.retry_backoff_ms = 15_000;
    cfg.landing.integration_prepare_cmd = Some(vec![prep_script.display().to_string()]);
    cfg.landing.integration_stack_cmd = Some(vec![
        "/bin/sh".to_string(),
        "-c".to_string(),
        r#"printf '{"changed_files":["plugins/a/lib.rs"]}\n'"#.to_string(),
    ]);
    cfg.landing.pre_submit_verify_cmds = vec![vec!["/bin/true".to_string()]];

    let store = in_memory_store();
    seed_approved_task(&store, "task-lag-1", "plugins/a/**", "4201");
    seed_approved_task(&store, "task-lag-2", "plugins/b/**", "4202");
    let train = new_test_train(store.clone(), cfg);

    // 5 consecutive `exit 75` ticks (simulating prolonged index lag): never returns Err, never
    // peels either card, keeps `consecutive_errors == 0`, and caps retry backoff at <= 5s.
    for _ in 0..5 {
        let rep = train.run_submit_once().await.unwrap();
        assert_eq!(rep.deferred, vec!["task-lag-1", "task-lag-2"]);
        assert!(rep.conflicts.is_empty() && rep.failed.is_empty() && rep.tempfails.is_empty());
        let (mut st, ver) = train.load_merge_train_state().unwrap();
        assert!(st.active_prep.is_none());
        assert_eq!(
            st.consecutive_errors, 0,
            "exit 75 must never inflate consecutive_errors"
        );
        assert!(
            st.last_error
                .as_deref()
                .is_some_and(|e| e.contains("lags required floor rev 420")),
            "unexpected last_error: {:?}",
            st.last_error
        );
        let delay = st.backoff_until_ms.unwrap() - st.last_error_at_ms.unwrap();
        assert!(
            (1..=MAX_TEMPFAIL_DEFER_BACKOFF_MS as i64).contains(&delay),
            "expected short bounded backoff <= 5s, got {delay}ms"
        );
        // Expire the short backoff window to simulate next poll tick without sleeping 5s.
        st.backoff_until_ms = Some(0);
        train.save_merge_train_state(&st, ver).unwrap();
    }

    // Once the integration head catches up, both queued tasks verify & submit and clear error.
    fs::write(&ready_flag, "ok").unwrap();
    let rep_ok = train.run_submit_once().await.unwrap();
    assert_eq!(rep_ok.submitted.len(), 2);
    let (clean, _) = train.load_merge_train_state().unwrap();
    assert!(clean.active_prep.is_none());
    assert!(clean.last_error.is_none());
    assert_eq!(clean.consecutive_errors, 0);

    // Mid-bisection `exit 75` (during clean-baseline probe) and `BaselineAdvanced` retry exhaustion
    // likewise defer cleanly with `consecutive_errors == 0` and zero false peels.
    let events = trace_events(&store);
    assert!(
        events.iter().any(|e| {
            e["action"] == ACTION_MERGE_TRAIN_DEFERRED
                && e["reason"] == REASON_TEMPFAIL
                && e["consecutive_errors"] == 0
        }),
        "expected merge_train_deferred tempfail event: {events:?}"
    );

    // Mid-bisection `exit 75` (during clean-baseline probe) defers with `consecutive_errors == 0`
    // and zero false peels, while genuine fatal `exit 1` still increments `consecutive_errors`.
    let mid_calls = tmp.path().join("mid_calls");
    let mid_prep = tmp.path().join("mid_prep.sh");
    write_exec_script(
        &mid_prep,
        &format!(
            "#!/bin/sh\necho x >> '{0}'\nif [ \"$(wc -l < '{0}')\" -ge 2 ]; then\n  echo 'Error: vcs head rev 410 lags required floor rev 420' >&2\n  exit 75\nfi\nprintf '{{\"workspace_root\":\"{1}\",\"base_rev\":420}}\\n'\n",
            mid_calls.display(),
            int_ws.display()
        ),
    );
    let mut mid_cfg = shell_train_cfg(&int_ws, &repo_root);
    mid_cfg.landing.retry_backoff_ms = 15_000;
    mid_cfg.landing.integration_prepare_cmd = Some(vec![mid_prep.display().to_string()]);
    mid_cfg.landing.integration_stack_cmd = Some(vec![
        "/bin/sh".to_string(),
        "-c".to_string(),
        r#"printf '{"changed_files":["plugins/c/lib.rs"]}\n'"#.to_string(),
    ]);
    mid_cfg.landing.pre_submit_verify_cmds = vec![vec!["/bin/false".to_string()]];
    seed_approved_task(&store, "task-mid-lag", "plugins/c/**", "4203");
    let mid_train = new_test_train(store.clone(), mid_cfg.clone());
    let mid_rep = mid_train.run_submit_once().await.unwrap();
    assert_eq!(mid_rep.deferred, vec!["task-mid-lag"]);
    assert!(mid_rep.conflicts.is_empty() && mid_rep.failed.is_empty());
    assert_eq!(
        mid_train
            .load_merge_train_state()
            .unwrap()
            .0
            .consecutive_errors,
        0
    );

    // Genuine fatal `integration_prepare` (exit 1) still returns Err and bumps `consecutive_errors`.
    let mut fatal_cfg = mid_cfg;
    fatal_cfg.landing.retry_backoff_ms = 0;
    fatal_cfg.landing.integration_prepare_cmd = Some(vec![
        "/bin/sh".to_string(),
        "-c".to_string(),
        "echo 'fatal config bug' >&2; exit 1".to_string(),
    ]);
    let (mut rst, rver) = mid_train.load_merge_train_state().unwrap();
    rst.backoff_until_ms = None;
    mid_train.save_merge_train_state(&rst, rver).unwrap();
    let fatal_train = new_test_train(store.clone(), fatal_cfg);
    assert!(fatal_train.run_submit_once().await.is_err());
    assert_eq!(
        fatal_train
            .load_merge_train_state()
            .unwrap()
            .0
            .consecutive_errors,
        1
    );

    // Repeated `BaselineAdvanced` (`base_rev kept advancing`) also defers via `TempFail` with 0
    // false peels and `consecutive_errors == 0`.
    struct FlakyAdvancingOps {
        ws_root: PathBuf,
        rev: std::sync::atomic::AtomicU64,
    }
    impl IntegrationWorkspaceOps for FlakyAdvancingOps {
        fn prepare_candidate_disjoint<'a>(
            &'a self,
            _task: &'a Node,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<CandidatePrepOutcome, String>> {
            Box::pin(async { Ok(CandidatePrepOutcome::Ready) })
        }
        fn check_head_and_rebase<'a>(
            &'a self,
            base_rev: Option<u64>,
            _stacked: &'a [&'a Node],
            _touched: &'a [String],
            _prep: &'a IntegrationPrepReceipt,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<HeadRebaseOutcome, String>> {
            Box::pin(async move {
                Ok(HeadRebaseOutcome::FastForward {
                    head_rev: base_rev.unwrap_or(100),
                })
            })
        }
        fn reset_and_prepare<'a>(
            &'a self,
            _base_rev: Option<u64>,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<IntegrationPrepReceipt, String>> {
            let r = self.rev.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async move {
                Ok(IntegrationPrepReceipt {
                    workspace_root: self.ws_root.clone(),
                    base_rev: Some(r),
                })
            })
        }
        fn try_stack_candidate<'a>(
            &'a self,
            _task: &'a Node,
            _prep: &'a IntegrationPrepReceipt,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<StackCandidateOutcome, String>> {
            Box::pin(async {
                Ok(StackCandidateOutcome::Merged {
                    changed_files: vec!["plugins/d/lib.rs".to_string()],
                    rev_id: String::new(),
                })
            })
        }
        fn verify_merged_stack<'a>(
            &'a self,
            _prep: &'a IntegrationPrepReceipt,
            _stacked: &'a [&'a Node],
            _scope: &'a PreSubmitCheckScope,
            _touched: &'a [String],
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<VerifyStackOutcome, String>> {
            Box::pin(async {
                Ok(VerifyStackOutcome::Failed {
                    failing_check: "rust#0".to_string(),
                    error: "transient flake".to_string(),
                })
            })
        }
        fn verify_stack_check<'a>(
            &'a self,
            _prep: &'a IntegrationPrepReceipt,
            _stacked: &'a [&'a Node],
            _scope: &'a PreSubmitCheckScope,
            _touched: &'a [String],
            _check: &'a str,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<VerifyStackOutcome, String>> {
            Box::pin(async {
                Ok(VerifyStackOutcome::Passed {
                    checks: vec!["rust#0".to_string()],
                    duration_ms: 1,
                })
            })
        }
    }
    let adv_store = in_memory_store();
    seed_approved_task(&adv_store, "task-adv", "plugins/d/**", "4204");
    let adv_train = new_test_train(adv_store, shell_train_cfg(&int_ws, &repo_root))
        .with_integration_ops(Arc::new(FlakyAdvancingOps {
            ws_root: int_ws,
            rev: std::sync::atomic::AtomicU64::new(1000),
        }));
    let adv_rep = adv_train.run_submit_once().await.unwrap();
    assert_eq!(adv_rep.deferred, vec!["task-adv"]);
    assert!(adv_rep.conflicts.is_empty() && adv_rep.failed.is_empty());
    let (adv_st, _) = adv_train.load_merge_train_state().unwrap();
    assert_eq!(adv_st.consecutive_errors, 0);
    assert!(adv_st
        .last_error
        .as_deref()
        .is_some_and(|s| s.contains("base_rev kept advancing")));
}

#[tokio::test]
async fn baseline_advanced_reuses_complete_prefix_rebuilds_skipped_and_caps_retries() {
    struct ScriptedAdvancingOps {
        ws_root: PathBuf,
        next_rev: std::sync::atomic::AtomicU64,
        active_ws: std::sync::Mutex<(Option<u64>, Vec<String>)>,
        requested_floors: std::sync::Mutex<Vec<Option<u64>>>,
        full_fails_left: std::sync::Mutex<usize>,
        already_submitted_from: Option<(String, u64, u64)>,
        tempfail_on_prepare: Option<usize>,
    }

    impl ScriptedAdvancingOps {
        fn new(ws_root: PathBuf, start_rev: u64, full_fails: usize) -> Self {
            Self {
                ws_root,
                next_rev: std::sync::atomic::AtomicU64::new(start_rev),
                active_ws: std::sync::Mutex::new((None, Vec::new())),
                requested_floors: std::sync::Mutex::new(Vec::new()),
                full_fails_left: std::sync::Mutex::new(full_fails),
                already_submitted_from: None,
                tempfail_on_prepare: None,
            }
        }
    }

    impl IntegrationWorkspaceOps for ScriptedAdvancingOps {
        fn reset_and_prepare<'a>(
            &'a self,
            base_rev: Option<u64>,
            cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<IntegrationPrepReceipt, String>> {
            Box::pin(async move {
                self.reset_and_prepare_checked(base_rev, cfg)
                    .await
                    .map_err(|e| e.message().to_string())
            })
        }

        fn reset_and_prepare_checked<'a>(
            &'a self,
            base_rev: Option<u64>,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<IntegrationPrepReceipt, PromoteCmdError>> {
            Box::pin(async move {
                let call_idx = {
                    let mut floors = self.requested_floors.lock().unwrap();
                    floors.push(base_rev);
                    floors.len()
                };
                if self.tempfail_on_prepare == Some(call_idx) {
                    return Err(PromoteCmdError::TempFail(
                        "vcs head lags required floor".to_string(),
                    ));
                }
                let next = self
                    .next_rev
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let rev = base_rev.map_or(next, |floor| next.max(floor));
                *self.active_ws.lock().unwrap() = (Some(rev), Vec::new());
                Ok(IntegrationPrepReceipt {
                    workspace_root: self.ws_root.clone(),
                    base_rev: Some(rev),
                })
            })
        }

        fn prepare_candidate_disjoint<'a>(
            &'a self,
            _task: &'a Node,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<CandidatePrepOutcome, String>> {
            Box::pin(async { Ok(CandidatePrepOutcome::Ready) })
        }

        fn try_stack_candidate<'a>(
            &'a self,
            task: &'a Node,
            prep: &'a IntegrationPrepReceipt,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<StackCandidateOutcome, String>> {
            Box::pin(async move {
                let mut ws = self.active_ws.lock().unwrap();
                assert_eq!(ws.0, prep.base_rev, "must stack onto active base_rev");
                if let Some((ref id, from_rev, cl)) = self.already_submitted_from {
                    if &task.id == id && prep.base_rev.unwrap_or(0) >= from_rev {
                        return Ok(StackCandidateOutcome::AlreadySubmitted {
                            submitted_cl: cl,
                            receipt: json!({ "submitted_cl": cl }),
                        });
                    }
                }
                ws.1.push(task.id.clone());
                Ok(StackCandidateOutcome::Merged {
                    rev_id: format!("rev-{}", task.id),
                    changed_files: vec![format!("plugins/{}/lib.rs", task.id)],
                })
            })
        }

        fn verify_merged_stack<'a>(
            &'a self,
            prep: &'a IntegrationPrepReceipt,
            stacked: &'a [&'a Node],
            _scope: &'a PreSubmitCheckScope,
            _touched: &'a [String],
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<VerifyStackOutcome, String>> {
            Box::pin(async move {
                let ids: Vec<String> = stacked.iter().map(|n| n.id.clone()).collect();
                {
                    let ws = self.active_ws.lock().unwrap();
                    assert_eq!(ws.0, prep.base_rev, "verify must match active base_rev");
                    assert_eq!(ws.1, ids, "verify must match active stacked commits");
                }
                let should_fail = {
                    let mut left = self.full_fails_left.lock().unwrap();
                    if *left > 0 {
                        *left -= 1;
                        true
                    } else {
                        false
                    }
                };
                if should_fail {
                    return Ok(VerifyStackOutcome::Failed {
                        failing_check: "rust#0".to_string(),
                        error: "transient full-stack flake".to_string(),
                    });
                }
                Ok(VerifyStackOutcome::Passed {
                    checks: vec!["rust#0".to_string()],
                    duration_ms: 1,
                })
            })
        }

        fn verify_stack_check<'a>(
            &'a self,
            prep: &'a IntegrationPrepReceipt,
            stacked: &'a [&'a Node],
            _scope: &'a PreSubmitCheckScope,
            _touched: &'a [String],
            check: &'a str,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<VerifyStackOutcome, String>> {
            Box::pin(async move {
                let ids: Vec<String> = stacked.iter().map(|n| n.id.clone()).collect();
                let ws = self.active_ws.lock().unwrap();
                assert_eq!(ws.0, prep.base_rev, "check must match active base_rev");
                assert_eq!(ws.1, ids, "check must match active stacked commits");
                Ok(VerifyStackOutcome::Passed {
                    checks: vec![check.to_string()],
                    duration_ms: 1,
                })
            })
        }

        fn check_head_and_rebase<'a>(
            &'a self,
            base_rev: Option<u64>,
            _stacked: &'a [&'a Node],
            _touched: &'a [String],
            _prep: &'a IntegrationPrepReceipt,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<HeadRebaseOutcome, String>> {
            Box::pin(async move {
                Ok(HeadRebaseOutcome::FastForward {
                    head_rev: base_rev.unwrap_or(0),
                })
            })
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let repo_root = tmp.path().join("live");
    let int_ws = tmp.path().join("int_ws");
    fs::create_dir_all(&repo_root).unwrap();
    fs::create_dir_all(&int_ws).unwrap();
    let mut cfg = shell_train_cfg(&int_ws, &repo_root);
    cfg.landing.verify_timeout_secs = Some(10);
    cfg.landing.submit_timeout_secs = 10;

    // 1. Two transient full-stack failures on advancing `base_rev` reuse the verified `[t-a, t-b]`
    //    prefix in place (3 prepares: 1 initial + 2 bisect prefix, zero redundant rebuild resets)
    //    and submit both tasks without peeling or deferring.
    let store1 = in_memory_store();
    seed_approved_task(&store1, "t-a", "plugins/t-a/**", "5001");
    seed_approved_task(&store1, "t-b", "plugins/t-b/**", "5002");
    let ops1 = Arc::new(ScriptedAdvancingOps::new(int_ws.clone(), 1000, 2));
    let train1 = new_test_train(store1, cfg.clone()).with_integration_ops(ops1.clone());
    let rep1 = train1.run_submit_once().await.unwrap();
    let sub1: BTreeSet<(String, u64)> = rep1.submitted.into_iter().collect();
    assert_eq!(
        sub1,
        BTreeSet::from([("t-a".to_string(), 5001), ("t-b".to_string(), 5002)])
    );
    assert!(rep1.conflicts.is_empty() && rep1.deferred.is_empty());
    assert_eq!(
        *ops1.requested_floors.lock().unwrap(),
        vec![None, Some(1000), Some(1001)],
        "must reuse verified prefix in place without extra rebuild resets"
    );

    // 2. When a prefix item is skipped as `AlreadySubmitted` mid-bisect (`prefix.len() <
    //    culprit_idx + 1`), `BaselineAdvanced` rebuilds instead of reusing in place so its
    //    `Submitted` receipt is recorded, and resets the retry budget on the shrunk stack.
    let store2 = in_memory_store();
    seed_approved_task(&store2, "t-a", "plugins/t-a/**", "5101");
    seed_approved_task(&store2, "t-b", "plugins/t-b/**", "5102");
    seed_approved_task(&store2, "t-c", "plugins/t-c/**", "5103");
    let mut ops2_raw = ScriptedAdvancingOps::new(int_ws.clone(), 2000, 3);
    ops2_raw.already_submitted_from = Some(("t-a".to_string(), 2001, 5101));
    let ops2 = Arc::new(ops2_raw);
    let train2 = new_test_train(store2, cfg.clone()).with_integration_ops(ops2.clone());
    let rep2 = train2.run_submit_once().await.unwrap();
    let sub2: BTreeSet<(String, u64)> = rep2.submitted.into_iter().collect();
    assert_eq!(
        sub2,
        BTreeSet::from([
            ("t-a".to_string(), 5101),
            ("t-b".to_string(), 5102),
            ("t-c".to_string(), 5103),
        ])
    );
    assert!(rep2.conflicts.is_empty() && rep2.deferred.is_empty());
    assert_eq!(
        *ops2.requested_floors.lock().unwrap(),
        vec![None, Some(2000), Some(2001), Some(2002), Some(2003)],
        "must rebuild once at 2001 to record t-a, then reuse [t-b, t-c] across 2 shrunk retries"
    );

    // 3. With a pre-existing 9-error streak, both >2 advancing-base retries and mid-bisect prepare
    //    `TempFail` defer cleanly with `consecutive_errors` kept at 9 (never 10) and backoff <= 5s.
    for (tempfail_at, needle) in [
        (None, "base_rev kept advancing"),
        (Some(2), "vcs head lags required floor"),
    ] {
        let store3 = in_memory_store();
        seed_approved_task(&store3, "t-x", "plugins/t-x/**", "5201");
        seed_approved_task(&store3, "t-y", "plugins/t-y/**", "5202");
        let mut ops3_raw = ScriptedAdvancingOps::new(int_ws.clone(), 3000, usize::MAX);
        ops3_raw.tempfail_on_prepare = tempfail_at;
        let ops3 = Arc::new(ops3_raw);
        let train3 = new_test_train(store3, cfg.clone()).with_integration_ops(ops3);
        let (mut seeded, ver) = train3.load_merge_train_state().unwrap();
        seeded.consecutive_errors = 9;
        seeded.last_error = Some("prior verifying error".to_string());
        seeded.last_error_phase = Some(PHASE_VERIFYING.to_string());
        seeded.backoff_until_ms = Some(0);
        train3.save_merge_train_state(&seeded, ver).unwrap();

        let rep3 = train3.run_submit_once().await.unwrap();
        assert_eq!(rep3.deferred, vec!["t-x", "t-y"]);
        assert!(rep3.conflicts.is_empty() && rep3.failed.is_empty() && rep3.submitted.is_empty());
        let (st3, _) = train3.load_merge_train_state().unwrap();
        assert_eq!(st3.consecutive_errors, 9, "must not escalate 9 -> 10");
        let delay = st3.backoff_until_ms.unwrap() - st3.last_error_at_ms.unwrap();
        assert!(
            (1..=MAX_TEMPFAIL_DEFER_BACKOFF_MS as i64).contains(&delay),
            "expected short bounded backoff <= 5s, got {delay}ms"
        );
        assert!(
            st3.last_error.as_deref().is_some_and(|s| s.contains(needle)),
            "expected `{needle}` in {:?}",
            st3.last_error
        );
    }
}

#[tokio::test]
async fn shell_stack_defers_sibling_only_conflict_and_peels_real_head_conflict() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_root = tmp.path().join("live");
    let int_ws = tmp.path().join("int_ws");
    fs::create_dir_all(&repo_root).unwrap();
    fs::create_dir_all(&int_ws).unwrap();

    let stack_script = tmp.path().join("stack.sh");
    fs::write(
        &stack_script,
        concat!(
            "#!/bin/sh\n",
            "case \"$FLYWHEEL_TASK_ID\" in\n",
            "  t-clean) printf '{\"rev_id\":\"rev-6001\",\"changed_files\":[\"plugins/a/src/lib.rs\"]}\\n' ;;\n",
            "  t-sib) printf '{\"conflict\":true,\"sibling_only\":true,\"conflict_files\":[\"plugins/a/src/lib.rs\"],\"error\":\"stack conflict; clean on submitted base\"}\\n' ;;\n",
            "  t-head) printf '{\"conflict\":true,\"conflict_files\":[\"plugins/b/src/lib.rs\"],\"error\":\"real textual conflict against HEAD\"}\\n' ;;\n",
            "  *) exit 1 ;;\n",
            "esac\n",
        ),
    )
    .unwrap();
    let submit_script = tmp.path().join("submit.sh");
    fs::write(
        &submit_script,
        "#!/bin/sh\nprintf '{\"submitted_cl\":%s}\\n' \"$FLYWHEEL_PENDING_CL\"\n",
    )
    .unwrap();

    let mut cfg = shell_train_cfg(&int_ws, &repo_root);
    cfg.landing.integration_stack_cmd = Some(vec![
        "/bin/sh".to_string(),
        stack_script.display().to_string(),
    ]);
    cfg.landing.submit_cmd = Some(vec![
        "/bin/sh".to_string(),
        submit_script.display().to_string(),
    ]);
    cfg.landing.verify_timeout_secs = Some(10);
    cfg.landing.submit_timeout_secs = 10;

    let store = in_memory_store();
    seed_approved_task(&store, "t-clean", "plugins/a/**", "6001");
    seed_approved_task(&store, "t-sib", "plugins/a/**", "6002");
    seed_approved_task(&store, "t-head", "plugins/b/**", "6003");

    let train = new_test_train(store.clone(), cfg);
    let rep = train.run_submit_once().await.unwrap();
    assert_eq!(rep.submitted, vec![("t-clean".to_string(), 6001)]);
    assert_eq!(rep.tempfails, vec!["t-sib".to_string()], "{rep:?}");
    assert_eq!(rep.conflicts, vec!["t-head".to_string()], "{rep:?}");
    assert!(rep.deferred.is_empty(), "unexpected deferred: {rep:?}");
    assert!(rep.failed.is_empty(), "unexpected failures: {:?}", rep.failed);

    let sib_node = store.node_get("t-sib").unwrap().unwrap();
    assert!(
        sib_node.tags.iter().any(|t| t == "status:approved"),
        "sibling-only conflict must remain approved: {:?}",
        sib_node.tags
    );
    let sib_err = sib_node.body["last_submit_error"].as_str().unwrap_or("");
    assert!(
        sib_err.contains("deferred sibling-only stack conflict")
            && sib_err.contains("plugins/a/src/lib.rs"),
        "unexpected deferred error: {sib_err}"
    );
    let head_node = store.node_get("t-head").unwrap().unwrap();
    assert!(
        !head_node.tags.iter().any(|t| t == "status:approved"),
        "real HEAD conflict must peel out of approved: {:?}",
        head_node.tags
    );
}
