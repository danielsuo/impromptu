use super::*;
use impromptu_store::{Caller, Store};
use std::fs;
use std::path::Path;

fn in_memory_store() -> Store {
    let s = impromptu_store::in_memory_store();
    s.seed_owner("human:owner").unwrap();
    s
}

const BROAD_SCOPES: &[&str] = &["clients/web/**", "packages/swarm/**", "vendor/plugins/swarm/**"];
const PLUGIN_ROOTS: &[&str] = &["packages", "vendor/plugins"];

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
        "packages/swarm/ui/feed.css",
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
        &["task", "scope:packages/flywheel/**"],
        &[
            " vendor/plugins/swarm/ui/panel.css ",
            "packages/swarm/ui/feed.css",
            "",
            "   ",
        ],
    );
    let ui_touched = collect_touched_files(&[ui_item]);
    assert_eq!(
        ui_touched,
        vec![
            "packages/swarm/ui/feed.css",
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
    let expected_scopes = vec!["clients/web", "packages/swarm", "vendor/plugins/swarm"];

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
        &["packages/swarm/ui/feed.css"],
    );
    let empty_sibling = candidate("t-fb", &["packages/feedback/**"], &["task"], &[]);
    assert_eq!(
        collect_touched_files(&[ui_item, empty_sibling]),
        vec!["packages/feedback", "packages/swarm/ui/feed.css"]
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
        "packages/swarm/ui/feed.css",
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
        in_memory_store().as_hooked_backend(),
        Caller::new("human:owner"),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
    );
    let coord = MergeTrainCoordinator::new(&train, Arc::new(ShellIntegrationWorkspaceOps));

    let cases: &[(&str, &[&str], &str)] = &[
        (
            "t-ui",
            &[
                "packages/swarm/ui/feed.css",
                "vendor/plugins/swarm/ui/panel.css",
            ],
            "ui_only|packages/swarm/ui/feed.css,vendor/plugins/swarm/ui/panel.css",
        ),
        ("t-doc", &["README.md"], "docs_only|README.md"),
        ("t-empty", &[], "code|clients/web,packages/swarm,vendor/plugins/swarm"),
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
    let train = PromoteTrain::new(store.as_hooked_backend(), lead, Arc::new(std::sync::RwLock::new(cfg.clone())));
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
        let p = format!("packages/swarm/src/{id}.rs");
        candidate(id, &["packages/swarm/**"], &["task"], &[p.as_str()])
    };
    let ui = |id: &str| {
        let p = format!("packages/swarm/ui/{id}.css");
        candidate(id, &["packages/swarm/ui/**"], &["task"], &[p.as_str()])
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
            Some(103),
        ],
        "bisection steps must ratchet the requested floor and extend live passed [g0, g1] without resetting at 104"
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
        store.as_hooked_backend(),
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
    seed_approved_task(&store, "task-hang", "packages/a/**", "9001");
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
            let f = format!("packages/{}/lib.rs", task.id);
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
        seed_approved_task(&store_b, id, &format!("packages/{id}/**"), cl);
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
                    changed_files: vec!["packages/p/lib.rs".to_string()],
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
    seed_approved_task(&store_c, "task-pending", "packages/p/**", "9200");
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
        r#"printf '{"changed_files":["packages/a/lib.rs"]}\n'"#.to_string(),
    ]);

    let store = in_memory_store();
    let train = new_test_train(store.clone(), cfg.clone());
    // Complete initial boot recovery (no tasks queued yet).
    assert!(train.run_submit_once().await.unwrap().submitted.is_empty());
    assert!(train.is_boot_recovered());

    seed_approved_task(&store, "task-after-wedge", "packages/a/**", "9301");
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
        seed_approved_task(&store, "task-dead-pid", "packages/b/**", "9302");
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
        r#"printf '{"changed_files":["packages/a/lib.rs"]}\n'"#.to_string(),
    ]);
    cfg.landing.pre_submit_verify_cmds = vec![vec!["/bin/true".to_string()]];

    let store = in_memory_store();
    seed_approved_task(&store, "task-lag-1", "packages/a/**", "4201");
    seed_approved_task(&store, "task-lag-2", "packages/b/**", "4202");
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
        r#"printf '{"changed_files":["packages/c/lib.rs"]}\n'"#.to_string(),
    ]);
    mid_cfg.landing.pre_submit_verify_cmds = vec![vec!["/bin/false".to_string()]];
    seed_approved_task(&store, "task-mid-lag", "packages/c/**", "4203");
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
                    changed_files: vec!["packages/d/lib.rs".to_string()],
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
    seed_approved_task(&adv_store, "task-adv", "packages/d/**", "4204");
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
                    changed_files: vec![format!("packages/{}/lib.rs", task.id)],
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
    seed_approved_task(&store1, "t-a", "packages/t-a/**", "5001");
    seed_approved_task(&store1, "t-b", "packages/t-b/**", "5002");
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
    seed_approved_task(&store2, "t-a", "packages/t-a/**", "5101");
    seed_approved_task(&store2, "t-b", "packages/t-b/**", "5102");
    seed_approved_task(&store2, "t-c", "packages/t-c/**", "5103");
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
        seed_approved_task(&store3, "t-x", "packages/t-x/**", "5201");
        seed_approved_task(&store3, "t-y", "packages/t-y/**", "5202");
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
            "  t-clean) printf '{\"rev_id\":\"rev-6001\",\"changed_files\":[\"packages/a/src/lib.rs\"]}\\n' ;;\n",
            "  t-sib) printf '{\"conflict\":true,\"sibling_only\":true,\"conflict_files\":[\"packages/a/src/lib.rs\"],\"error\":\"stack conflict; clean on submitted base\"}\\n' ;;\n",
            "  t-head) printf '{\"conflict\":true,\"conflict_files\":[\"packages/b/src/lib.rs\"],\"error\":\"real textual conflict against HEAD\"}\\n' ;;\n",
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
    seed_approved_task(&store, "t-clean", "packages/a/**", "6001");
    seed_approved_task(&store, "t-sib", "packages/a/**", "6002");
    seed_approved_task(&store, "t-head", "packages/b/**", "6003");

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
            && sib_err.contains("packages/a/src/lib.rs"),
        "unexpected deferred error: {sib_err}"
    );
    let head_node = store.node_get("t-head").unwrap().unwrap();
    assert!(
        !head_node.tags.iter().any(|t| t == "status:approved"),
        "real HEAD conflict must peel out of approved: {:?}",
        head_node.tags
    );
}

#[tokio::test]
async fn dirty_stack_failure_resets_and_rebuilds_across_first_middle_last_and_only_positions() {
    #[derive(Clone, Debug)]
    enum ScriptedStack {
        DirtyTempFail(&'static str),
        DirtyFatal(&'static str),
    }

    type VerifyLogEntry = (Option<u64>, Vec<String>, Vec<String>);

    struct DirtyTrackingOps {
        ws_root: PathBuf,
        next_rev: std::sync::atomic::AtomicU64,
        ws_base: std::sync::Mutex<Option<u64>>,
        ws_commits: std::sync::Mutex<Vec<String>>,
        ws_dirty: std::sync::Mutex<Vec<String>>,
        reset_floors: std::sync::Mutex<Vec<Option<u64>>>,
        stack_log: std::sync::Mutex<Vec<(String, Option<u64>)>>,
        verify_log: std::sync::Mutex<Vec<VerifyLogEntry>>,
        failures: std::sync::Mutex<BTreeMap<String, ScriptedStack>>,
    }

    impl DirtyTrackingOps {
        fn new(ws_root: PathBuf, start_rev: u64, fails: Vec<(&str, ScriptedStack)>) -> Self {
            Self {
                ws_root,
                next_rev: std::sync::atomic::AtomicU64::new(start_rev),
                ws_base: std::sync::Mutex::new(None),
                ws_commits: std::sync::Mutex::new(Vec::new()),
                ws_dirty: std::sync::Mutex::new(Vec::new()),
                reset_floors: std::sync::Mutex::new(Vec::new()),
                stack_log: std::sync::Mutex::new(Vec::new()),
                verify_log: std::sync::Mutex::new(Vec::new()),
                failures: std::sync::Mutex::new(
                    fails.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
                ),
            }
        }
    }

    impl IntegrationWorkspaceOps for DirtyTrackingOps {
        fn reset_and_prepare<'a>(
            &'a self,
            base_rev: Option<u64>,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<IntegrationPrepReceipt, String>> {
            Box::pin(async move {
                self.reset_floors.lock().unwrap().push(base_rev);
                let next = self
                    .next_rev
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let rev = base_rev.map_or(next, |floor| next.max(floor));
                *self.ws_base.lock().unwrap() = Some(rev);
                self.ws_commits.lock().unwrap().clear();
                self.ws_dirty.lock().unwrap().clear();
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
                self.stack_log
                    .lock()
                    .unwrap()
                    .push((task.id.clone(), prep.base_rev));
                assert_eq!(
                    *self.ws_base.lock().unwrap(),
                    prep.base_rev,
                    "stack must target current prepared base_rev"
                );
                if let Some(fail) = self.failures.lock().unwrap().get(&task.id).cloned() {
                    // Simulate partial commit/files left behind by an aborted/unrolled-back stack.
                    self.ws_dirty.lock().unwrap().push(task.id.clone());
                    return Ok(match fail {
                        ScriptedStack::DirtyTempFail(msg) => StackCandidateOutcome::TempFail {
                            error: msg.to_string(),
                        },
                        ScriptedStack::DirtyFatal(msg) => StackCandidateOutcome::Fatal {
                            error: msg.to_string(),
                        },
                    });
                }
                assert!(
                    self.ws_dirty.lock().unwrap().is_empty(),
                    "must never stack healthy `{}` onto dirty workspace containing {:?}",
                    task.id,
                    *self.ws_dirty.lock().unwrap()
                );
                self.ws_commits.lock().unwrap().push(task.id.clone());
                Ok(StackCandidateOutcome::Merged {
                    rev_id: format!("rev-{}", task.id),
                    changed_files: vec![format!("packages/{}/lib.rs", task.id)],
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
                let dirty = self.ws_dirty.lock().unwrap().clone();
                self.verify_log
                    .lock()
                    .unwrap()
                    .push((prep.base_rev, ids.clone(), dirty.clone()));
                assert_eq!(
                    *self.ws_base.lock().unwrap(),
                    prep.base_rev,
                    "verify must match active base_rev"
                );
                assert_eq!(
                    *self.ws_commits.lock().unwrap(),
                    ids,
                    "verify commits must match stacked list"
                );
                if !dirty.is_empty() {
                    return Ok(VerifyStackOutcome::Failed {
                        failing_check: "frontend".to_string(),
                        error: format!("poisoned workspace leftover from {dirty:?}"),
                    });
                }
                Ok(VerifyStackOutcome::Passed {
                    checks: vec!["rust".to_string()],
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

    // 1. First candidate dirty failure ([B_timeout, C]): resets before stacking C.
    {
        let store = in_memory_store();
        seed_approved_task(&store, "t-b", "packages/b/**", "7101");
        seed_approved_task(&store, "t-c", "packages/c/**", "7102");
        let ops = Arc::new(DirtyTrackingOps::new(
            int_ws.clone(),
            100,
            vec![("t-b", ScriptedStack::DirtyTempFail("integration_stack timed out after 10s"))],
        ));
        let train = new_test_train(store, cfg.clone()).with_integration_ops(ops.clone());
        let rep = train.run_submit_once().await.unwrap();
        assert_eq!(rep.submitted, vec![("t-c".to_string(), 7102)]);
        assert_eq!(rep.tempfails, vec!["t-b".to_string()]);
        assert!(rep.conflicts.is_empty() && rep.failed.is_empty(), "{rep:?}");
        assert_eq!(*ops.reset_floors.lock().unwrap(), vec![None, Some(100)]);
        assert_eq!(
            *ops.stack_log.lock().unwrap(),
            vec![("t-b".into(), Some(100)), ("t-c".into(), Some(101))]
        );
        assert_eq!(
            *ops.verify_log.lock().unwrap(),
            vec![(Some(101), vec!["t-c".into()], vec![])]
        );
    }

    // 2. Middle candidate dirty failure ([A, B_timeout, C]): resets + re-stacks [A] on newer
    //    base_rev 201, then stacks C; C never sees B's residue and is not falsely peeled.
    {
        let store = in_memory_store();
        seed_approved_task(&store, "t-a", "packages/a/**", "7201");
        seed_approved_task(&store, "t-b", "packages/b/**", "7202");
        seed_approved_task(&store, "t-c", "packages/c/**", "7203");
        let ops = Arc::new(DirtyTrackingOps::new(
            int_ws.clone(),
            200,
            vec![("t-b", ScriptedStack::DirtyTempFail("integration_stack timed out after 10s"))],
        ));
        let train = new_test_train(store, cfg.clone()).with_integration_ops(ops.clone());
        let rep = train.run_submit_once().await.unwrap();
        let mut landed = rep.submitted.clone();
        landed.sort();
        assert_eq!(
            landed,
            vec![("t-a".to_string(), 7201), ("t-c".to_string(), 7203)]
        );
        assert_eq!(rep.tempfails, vec!["t-b".to_string()]);
        assert!(rep.conflicts.is_empty() && rep.failed.is_empty(), "{rep:?}");
        assert_eq!(*ops.reset_floors.lock().unwrap(), vec![None, Some(200)]);
        assert_eq!(
            *ops.stack_log.lock().unwrap(),
            vec![
                ("t-a".into(), Some(200)),
                ("t-b".into(), Some(200)),
                ("t-a".into(), Some(201)),
                ("t-c".into(), Some(201)),
            ]
        );
        assert_eq!(
            *ops.verify_log.lock().unwrap(),
            vec![(Some(201), vec!["t-a".into(), "t-c".into()], vec![])]
        );
    }

    // 3. Last candidate dirty failure ([A, B_fatal]): resets + re-stacks [A] BEFORE verify_stack.
    {
        let store = in_memory_store();
        seed_approved_task(&store, "t-a", "packages/a/**", "7301");
        seed_approved_task(&store, "t-b", "packages/b/**", "7302");
        let ops = Arc::new(DirtyTrackingOps::new(
            int_ws.clone(),
            300,
            vec![("t-b", ScriptedStack::DirtyFatal("integration_stack exited 1: rollback failed"))],
        ));
        let train = new_test_train(store, cfg.clone()).with_integration_ops(ops.clone());
        let rep = train.run_submit_once().await.unwrap();
        assert_eq!(rep.submitted, vec![("t-a".to_string(), 7301)]);
        assert_eq!(rep.failed, vec!["t-b".to_string()]);
        assert!(rep.conflicts.is_empty(), "{rep:?}");
        assert_eq!(*ops.reset_floors.lock().unwrap(), vec![None, Some(300)]);
        assert_eq!(
            *ops.stack_log.lock().unwrap(),
            vec![
                ("t-a".into(), Some(300)),
                ("t-b".into(), Some(300)),
                ("t-a".into(), Some(301)),
            ]
        );
        assert_eq!(
            *ops.verify_log.lock().unwrap(),
            vec![(Some(301), vec!["t-a".into()], vec![])]
        );
    }

    // 4. Only candidate dirty failure ([B_timeout]): skips redundant reset when nothing remains.
    {
        let store = in_memory_store();
        seed_approved_task(&store, "t-b", "packages/b/**", "7401");
        let ops = Arc::new(DirtyTrackingOps::new(
            int_ws.clone(),
            400,
            vec![("t-b", ScriptedStack::DirtyTempFail("integration_stack timed out after 10s"))],
        ));
        let train = new_test_train(store, cfg).with_integration_ops(ops.clone());
        let rep = train.run_submit_once().await.unwrap();
        assert!(rep.submitted.is_empty() && rep.conflicts.is_empty());
        assert_eq!(rep.tempfails, vec!["t-b".to_string()]);
        assert_eq!(
            *ops.reset_floors.lock().unwrap(),
            vec![None],
            "must skip redundant reset when stacked is empty and no candidates remain"
        );
        assert!(ops.verify_log.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn shell_stack_classifies_clean_rollbacks_vs_dirty_non_zero_and_timeout_with_pgid_reaping() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_root = tmp.path().join("live");
    let int_ws = tmp.path().join("int_ws");
    fs::create_dir_all(&repo_root).unwrap();
    fs::create_dir_all(&int_ws).unwrap();

    // (a) Clean exit-0 rollbacks (sibling_only, conflict, already_submitted_cl) trigger ZERO rebuilds.
    {
        let prep_log = tmp.path().join("clean_prep.log");
        let prep_script = tmp.path().join("clean_prep.sh");
        write_exec_script(
            &prep_script,
            &format!(
                "#!/bin/sh\necho x >> '{}'\nprintf '{{\"workspace_root\":\"{}\",\"base_rev\":500}}\\n'\n",
                prep_log.display(),
                int_ws.display()
            ),
        );
        let stack_script = tmp.path().join("clean_stack.sh");
        write_exec_script(
            &stack_script,
            concat!(
                "#!/bin/sh\n",
                "case \"$FLYWHEEL_TASK_ID\" in\n",
                "  t-a) printf '{\"rev_id\":\"r1\",\"changed_files\":[\"packages/a/lib.rs\"]}\\n' ;;\n",
                "  t-sib) printf '{\"conflict\":true,\"sibling_only\":true,\"conflict_files\":[\"packages/a/lib.rs\"],\"error\":\"sibling\"}\\n' ;;\n",
                "  t-conf) printf '{\"conflict\":true,\"conflict_files\":[\"packages/x/lib.rs\"],\"error\":\"head conflict\"}\\n' ;;\n",
                "  t-done) printf '{\"already_submitted_cl\":7504}\\n' ;;\n",
                "  t-b) printf '{\"rev_id\":\"r2\",\"changed_files\":[\"packages/b/lib.rs\"]}\\n' ;;\n",
                "  *) exit 1 ;;\n",
                "esac\n",
            ),
        );
        let mut cfg = shell_train_cfg(&int_ws, &repo_root);
        cfg.landing.verify_timeout_secs = Some(10);
        cfg.landing.submit_timeout_secs = 10;
        cfg.landing.integration_prepare_cmd = Some(vec![prep_script.display().to_string()]);
        cfg.landing.integration_stack_cmd = Some(vec![stack_script.display().to_string()]);
        cfg.landing.pre_submit_verify_cmds = vec![vec!["/bin/true".to_string()]];

        let store = in_memory_store();
        seed_approved_task(&store, "t-a", "packages/a/**", "7501");
        seed_approved_task(&store, "t-sib", "packages/a/**", "7502");
        seed_approved_task(&store, "t-conf", "packages/x/**", "7503");
        seed_approved_task(&store, "t-done", "packages/d/**", "7504");
        seed_approved_task(&store, "t-b", "packages/b/**", "7505");

        let train = new_test_train(store, cfg);
        let rep = train.run_submit_once().await.unwrap();
        let mut landed = rep.submitted.clone();
        landed.sort();
        assert_eq!(
            landed,
            vec![
                ("t-a".to_string(), 7501),
                ("t-b".to_string(), 7505),
                ("t-done".to_string(), 7504),
            ]
        );
        assert_eq!(rep.tempfails, vec!["t-sib".to_string()]);
        assert_eq!(rep.conflicts, vec!["t-conf".to_string()]);
        let prep_calls = fs::read_to_string(&prep_log).unwrap().lines().count();
        assert_eq!(
            prep_calls, 1,
            "clean exit-0 rollbacks must not trigger workspace rebuilds"
        );
    }

    // (b) Non-zero exits (75 TempFail, 143 signal, 1 looks_like_conflict, 1 Fatal) all trigger
    //     workspace reset + prefix rebuild so dirty markers are wiped before stacking/verifying.
    for (case_name, exit_code, stderr_msg, expect_bucket) in [
        ("exit75", 75, "rollback failed", "tempfail"),
        ("sig143", 143, "terminated by signal", "tempfail"),
        ("conflict_nonzero", 1, "merge conflict leaving dirty tree", "conflict"),
        ("fatal_nonzero", 1, "unexpected vcs failure", "failed"),
    ] {
        let case_dir = tmp.path().join(case_name);
        let ws = case_dir.join("ws");
        fs::create_dir_all(&ws).unwrap();
        let prep_log = case_dir.join("prep.log");
        let prep_script = case_dir.join("prep.sh");
        write_exec_script(
            &prep_script,
            &format!(
                "#!/bin/sh\nrm -f '{ws}/dirty' '{ws}/a.ok' '{ws}/c.ok'\necho x >> '{log}'\nprintf '{{\"workspace_root\":\"{ws}\",\"base_rev\":600}}\\n'\n",
                ws = ws.display(),
                log = prep_log.display(),
            ),
        );
        let stack_script = case_dir.join("stack.sh");
        write_exec_script(
            &stack_script,
            &format!(
                "#!/bin/sh\nset -e\ncase \"$FLYWHEEL_TASK_ID\" in\n  t-a)\n    [ ! -f '{ws}/dirty' ]\n    touch '{ws}/a.ok'\n    printf '{{\"changed_files\":[\"packages/a/lib.rs\"]}}\\n'\n    ;;\n  t-bad)\n    touch '{ws}/dirty'\n    echo '{err}' >&2\n    exit {code}\n    ;;\n  t-c)\n    [ ! -f '{ws}/dirty' ]\n    [ -f '{ws}/a.ok' ]\n    touch '{ws}/c.ok'\n    printf '{{\"changed_files\":[\"packages/c/lib.rs\"]}}\\n'\n    ;;\nesac\n",
                ws = ws.display(),
                err = stderr_msg,
                code = exit_code,
            ),
        );
        let verify_script = case_dir.join("verify.sh");
        write_exec_script(
            &verify_script,
            &format!(
                "#!/bin/sh\n[ ! -f '{ws}/dirty' ] && [ -f '{ws}/a.ok' ] && [ -f '{ws}/c.ok' ]\n",
                ws = ws.display()
            ),
        );

        let mut cfg = shell_train_cfg(&ws, &repo_root);
        cfg.landing.verify_timeout_secs = Some(10);
        cfg.landing.submit_timeout_secs = 10;
        cfg.landing.integration_prepare_cmd = Some(vec![prep_script.display().to_string()]);
        cfg.landing.integration_stack_cmd = Some(vec![stack_script.display().to_string()]);
        cfg.landing.pre_submit_verify_cmds = vec![vec![verify_script.display().to_string()]];

        let store = in_memory_store();
        seed_approved_task(&store, "t-a", "packages/a/**", "7601");
        seed_approved_task(&store, "t-bad", "packages/b/**", "7602");
        seed_approved_task(&store, "t-c", "packages/c/**", "7603");

        let train = new_test_train(store, cfg);
        let rep = train.run_submit_once().await.unwrap();
        let mut landed = rep.submitted.clone();
        landed.sort();
        assert_eq!(
            landed,
            vec![("t-a".to_string(), 7601), ("t-c".to_string(), 7603)],
            "case={case_name} rep={rep:?}"
        );
        match expect_bucket {
            "tempfail" => assert_eq!(rep.tempfails, vec!["t-bad".to_string()], "{case_name}"),
            "conflict" => assert_eq!(rep.conflicts, vec!["t-bad".to_string()], "{case_name}"),
            "failed" => assert_eq!(rep.failed, vec!["t-bad".to_string()], "{case_name}"),
            _ => unreachable!(),
        }
        let prep_calls = fs::read_to_string(&prep_log).unwrap().lines().count();
        assert_eq!(
            prep_calls, 2,
            "case={case_name} must reset and rebuild workspace after non-zero stack exit"
        );
    }

    // (c) Real subprocess timeout leaving a dirty file AND spawning a delayed-writing grandchild:
    //     PGID must be killed and reaped before prepare_workspace resets the tree so the grandchild
    //     cannot write into the workspace after reset and healthy siblings land cleanly.
    {
        let case_dir = tmp.path().join("real_timeout");
        let ws = case_dir.join("ws");
        fs::create_dir_all(&ws).unwrap();
        let prep_log = case_dir.join("prep.log");
        let grandchild_pid_file = case_dir.join("grandchild.pid");
        let late_file = ws.join("late_grandchild_dirty");
        let prep_script = case_dir.join("prep.sh");
        write_exec_script(
            &prep_script,
            &format!(
                "#!/bin/sh\nrm -f '{ws}/dirty' '{ws}/a.ok' '{ws}/c.ok' '{late}'\necho x >> '{log}'\nrev=$((700 + $(wc -l < '{log}')))\nprintf '{{\"workspace_root\":\"{ws}\",\"base_rev\":%d}}\\n' \"$rev\"\n",
                ws = ws.display(),
                late = late_file.display(),
                log = prep_log.display(),
            ),
        );
        let stack_script = case_dir.join("stack.sh");
        write_exec_script(
            &stack_script,
            &format!(
                "#!/bin/sh\nset -e\ncase \"$FLYWHEEL_TASK_ID\" in\n  t-a)\n    [ ! -f '{ws}/dirty' ]\n    touch '{ws}/a.ok'\n    printf '{{\"changed_files\":[\"packages/a/lib.rs\"]}}\\n'\n    ;;\n  t-slow)\n    touch '{ws}/dirty'\n    (sleep 1.4; echo late > '{late}') &\n    echo $! > '{gpid}'\n    sleep 30\n    ;;\n  t-c)\n    [ ! -f '{ws}/dirty' ]\n    [ ! -f '{late}' ]\n    [ -f '{ws}/a.ok' ]\n    touch '{ws}/c.ok'\n    printf '{{\"changed_files\":[\"packages/c/lib.rs\"]}}\\n'\n    ;;\nesac\n",
                ws = ws.display(),
                late = late_file.display(),
                gpid = grandchild_pid_file.display(),
            ),
        );
        let verify_script = case_dir.join("verify.sh");
        write_exec_script(
            &verify_script,
            &format!(
                "#!/bin/sh\nsleep 0.6\n[ ! -f '{ws}/dirty' ] && [ ! -f '{late}' ] && [ -f '{ws}/a.ok' ] && [ -f '{ws}/c.ok' ]\n",
                ws = ws.display(),
                late = late_file.display(),
            ),
        );

        let mut cfg = shell_train_cfg(&ws, &repo_root);
        cfg.landing.submit_timeout_secs = 1;
        cfg.landing.verify_timeout_secs = Some(5);
        cfg.landing.integration_prepare_cmd = Some(vec![prep_script.display().to_string()]);
        cfg.landing.integration_stack_cmd = Some(vec![stack_script.display().to_string()]);
        cfg.landing.pre_submit_verify_cmds = vec![vec![verify_script.display().to_string()]];

        let store = in_memory_store();
        seed_approved_task(&store, "t-a", "packages/a/**", "7701");
        seed_approved_task(&store, "t-slow", "packages/b/**", "7702");
        seed_approved_task(&store, "t-c", "packages/c/**", "7703");

        let train = new_test_train(store, cfg);
        let rep = train.run_submit_once().await.unwrap();
        let mut landed = rep.submitted.clone();
        landed.sort();
        assert_eq!(
            landed,
            vec![("t-a".to_string(), 7701), ("t-c".to_string(), 7703)],
            "real timeout recovery must submit healthy siblings: {rep:?}"
        );
        assert_eq!(rep.tempfails, vec!["t-slow".to_string()]);
        assert!(rep.conflicts.is_empty() && rep.failed.is_empty(), "{rep:?}");
        assert!(!late_file.exists(), "reaped grandchild must never write late file");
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
            "timed-out stack grandchild pid {gpid} must be reaped before recovery continues"
        );
        let prep_calls = fs::read_to_string(&prep_log).unwrap().lines().count();
        assert_eq!(prep_calls, 2);
    }
}

#[tokio::test]
async fn dirty_stack_recovery_handles_baseline_advanced_tail_and_bounded_rebuild_failures() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_root = tmp.path().join("live");
    let int_ws = tmp.path().join("int_ws");
    fs::create_dir_all(&repo_root).unwrap();
    fs::create_dir_all(&int_ws).unwrap();
    let mut cfg = shell_train_cfg(&int_ws, &repo_root);
    cfg.landing.verify_timeout_secs = Some(10);
    cfg.landing.submit_timeout_secs = 10;

    // (a) BisectOutcome::BaselineAdvanced tail dirty failure resets, advances prep_receipt, and
    //     re-stacks verified prefix [t-a] before stacking tail sibling [t-c].
    {
        struct BaselineAdvancedTailOps {
            ws_root: PathBuf,
            next_rev: std::sync::atomic::AtomicU64,
            ws_base: std::sync::Mutex<Option<u64>>,
            ws_commits: std::sync::Mutex<Vec<String>>,
            ws_dirty: std::sync::Mutex<bool>,
            tail_b_failed_once: std::sync::atomic::AtomicBool,
            verify_bases: std::sync::Mutex<Vec<(Option<u64>, Vec<String>)>>,
        }

        impl IntegrationWorkspaceOps for BaselineAdvancedTailOps {
            fn reset_and_prepare<'a>(
                &'a self,
                base_rev: Option<u64>,
                _cfg: &'a FlywheelConfig,
            ) -> BoxFuture<'a, Result<IntegrationPrepReceipt, String>> {
                Box::pin(async move {
                    let next = self
                        .next_rev
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let rev = base_rev.map_or(next, |floor| next.max(floor));
                    *self.ws_base.lock().unwrap() = Some(rev);
                    self.ws_commits.lock().unwrap().clear();
                    *self.ws_dirty.lock().unwrap() = false;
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
                    assert_eq!(*self.ws_base.lock().unwrap(), prep.base_rev);
                    // On the BaselineAdvanced tail re-stack (rev == 2003, after bisect failed at
                    // 2000..=2002 and clean-base probe + [t-a] recheck passed at 2003), t-b fails
                    // dirty once.
                    if task.id == "t-b"
                        && prep.base_rev == Some(2003)
                        && !self
                            .tail_b_failed_once
                            .swap(true, std::sync::atomic::Ordering::SeqCst)
                    {
                        *self.ws_dirty.lock().unwrap() = true;
                        return Ok(StackCandidateOutcome::TempFail {
                            error: "integration_stack timed out during BaselineAdvanced tail"
                                .to_string(),
                        });
                    }
                    assert!(
                        !*self.ws_dirty.lock().unwrap(),
                        "must not stack `{}` onto dirty workspace",
                        task.id
                    );
                    self.ws_commits.lock().unwrap().push(task.id.clone());
                    Ok(StackCandidateOutcome::Merged {
                        rev_id: format!("rev-{}", task.id),
                        changed_files: vec![format!("packages/{}/lib.rs", task.id)],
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
                    assert_eq!(*self.ws_base.lock().unwrap(), prep.base_rev);
                    assert_eq!(*self.ws_commits.lock().unwrap(), ids);
                    assert!(
                        !*self.ws_dirty.lock().unwrap(),
                        "verify must never run on dirty workspace"
                    );
                    self.verify_bases
                        .lock()
                        .unwrap()
                        .push((prep.base_rev, ids.clone()));
                    // Fail stacked verification at revs <= 2002 so bisection narrows to index 0,
                    // probes clean base (advancing to 2003), re-verifies [t-a] at 2003, and
                    // returns BisectOutcome::BaselineAdvanced with verified prefix [t-a].
                    if prep.base_rev.unwrap_or(0) <= 2002 && !ids.is_empty() {
                        return Ok(VerifyStackOutcome::Failed {
                            failing_check: "rust".to_string(),
                            error: format!("test result: FAILED at {:?}", prep.base_rev),
                        });
                    }
                    Ok(VerifyStackOutcome::Passed {
                        checks: vec!["rust".to_string()],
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

        let store = in_memory_store();
        seed_approved_task(&store, "t-a", "packages/a/**", "7801");
        seed_approved_task(&store, "t-b", "packages/b/**", "7802");
        seed_approved_task(&store, "t-c", "packages/c/**", "7803");
        let ops = Arc::new(BaselineAdvancedTailOps {
            ws_root: int_ws.clone(),
            next_rev: std::sync::atomic::AtomicU64::new(2000),
            ws_base: std::sync::Mutex::new(None),
            ws_commits: std::sync::Mutex::new(Vec::new()),
            ws_dirty: std::sync::Mutex::new(false),
            tail_b_failed_once: std::sync::atomic::AtomicBool::new(false),
            verify_bases: std::sync::Mutex::new(Vec::new()),
        });
        let train = new_test_train(store, cfg.clone()).with_integration_ops(ops.clone());
        let rep = train.run_submit_once().await.unwrap();
        let mut landed = rep.submitted.clone();
        landed.sort();
        assert_eq!(
            landed,
            vec![("t-a".to_string(), 7801), ("t-c".to_string(), 7803)]
        );
        assert_eq!(rep.tempfails, vec!["t-b".to_string()]);
        assert!(rep.conflicts.is_empty() && rep.failed.is_empty(), "{rep:?}");
        assert!(
            ops.tail_b_failed_once
                .load(std::sync::atomic::Ordering::SeqCst),
            "test must exercise BaselineAdvanced tail dirty failure at rev 2003"
        );
        let last_verify = ops.verify_bases.lock().unwrap().last().cloned().unwrap();
        assert_eq!(
            last_verify.1,
            vec!["t-a".to_string(), "t-c".to_string()],
            "BaselineAdvanced tail recovery must verify rebuilt [t-a, t-c]"
        );
        assert_eq!(
            last_verify.0,
            Some(2004),
            "recovery must advance prep_receipt.base_rev from 2003 to 2004"
        );
    }

    // (b) Bounded failure during recovery: both prepare_workspace failure AND re-stack failure on
    //     an already-stacked prefix item must terminate immediately without recursing, skip
    //     verify_merged_stack, and defer all affected candidates cleanly as TempFail.
    for fail_mode in ["prepare_fail", "restack_fail"] {
        struct BoundedRebuildFailOps {
            ws_root: PathBuf,
            fail_mode: &'static str,
            reset_count: std::sync::atomic::AtomicUsize,
            a_stack_count: std::sync::atomic::AtomicUsize,
            verify_count: std::sync::atomic::AtomicUsize,
        }

        impl IntegrationWorkspaceOps for BoundedRebuildFailOps {
            fn reset_and_prepare<'a>(
                &'a self,
                base_rev: Option<u64>,
                _cfg: &'a FlywheelConfig,
            ) -> BoxFuture<'a, Result<IntegrationPrepReceipt, String>> {
                Box::pin(async move {
                    let n = self
                        .reset_count
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                        + 1;
                    if self.fail_mode == "prepare_fail" && n >= 2 {
                        return Err("recovery prepare failed".to_string());
                    }
                    Ok(IntegrationPrepReceipt {
                        workspace_root: self.ws_root.clone(),
                        base_rev: Some(base_rev.unwrap_or(3000) + n as u64),
                    })
                })
            }

            fn reset_and_prepare_checked<'a>(
                &'a self,
                base_rev: Option<u64>,
                cfg: &'a FlywheelConfig,
            ) -> BoxFuture<'a, Result<IntegrationPrepReceipt, PromoteCmdError>> {
                Box::pin(async move {
                    self.reset_and_prepare(base_rev, cfg)
                        .await
                        .map_err(PromoteCmdError::TempFail)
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
                _prep: &'a IntegrationPrepReceipt,
                _cfg: &'a FlywheelConfig,
            ) -> BoxFuture<'a, Result<StackCandidateOutcome, String>> {
                Box::pin(async move {
                    if task.id == "t-b" {
                        return Ok(StackCandidateOutcome::TempFail {
                            error: "t-b timed out".to_string(),
                        });
                    }
                    if task.id == "t-a" {
                        let count = self
                            .a_stack_count
                            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                            + 1;
                        if self.fail_mode == "restack_fail" && count >= 2 {
                            return Ok(StackCandidateOutcome::TempFail {
                                error: "t-a timed out during prefix rebuild".to_string(),
                            });
                        }
                    }
                    Ok(StackCandidateOutcome::Merged {
                        rev_id: format!("rev-{}", task.id),
                        changed_files: vec![format!("packages/{}/lib.rs", task.id)],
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
                Box::pin(async move {
                    self.verify_count
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Ok(VerifyStackOutcome::Passed {
                        checks: vec!["rust".to_string()],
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

        let store = in_memory_store();
        seed_approved_task(&store, "t-a", "packages/a/**", "7901");
        seed_approved_task(&store, "t-b", "packages/b/**", "7902");
        seed_approved_task(&store, "t-c", "packages/c/**", "7903");
        let ops = Arc::new(BoundedRebuildFailOps {
            ws_root: int_ws.clone(),
            fail_mode,
            reset_count: std::sync::atomic::AtomicUsize::new(0),
            a_stack_count: std::sync::atomic::AtomicUsize::new(0),
            verify_count: std::sync::atomic::AtomicUsize::new(0),
        });
        let train = new_test_train(store.clone(), cfg.clone()).with_integration_ops(ops.clone());
        let rep = train.run_submit_once().await.unwrap();
        assert_eq!(
            ops.verify_count.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "{fail_mode}: must never verify a dirty workspace after failed recovery"
        );
        assert_eq!(
            ops.reset_count.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "{fail_mode}: recovery must be bounded (1 initial + 1 recovery, no recursion)"
        );
        assert!(rep.submitted.is_empty() && rep.conflicts.is_empty() && rep.failed.is_empty());
        let mut tempfails = rep.tempfails.clone();
        tempfails.sort();
        assert_eq!(
            tempfails,
            vec!["t-a".to_string(), "t-b".to_string(), "t-c".to_string()],
            "{fail_mode}: all affected candidates must defer cleanly as TempFail"
        );
        for id in ["t-a", "t-b", "t-c"] {
            let n = store.node_get(id).unwrap().unwrap();
            assert!(
                n.tags.iter().any(|t| t == "status:approved"),
                "{fail_mode}: `{id}` must stay approved without false peel"
            );
        }
    }

    // (c) Pre-invocation budget exhaustion (`remaining_op_budget == None`) must NOT invoke
    //     `try_stack_candidate` or trigger a workspace rebuild, while outer `run_with_op_deadline`
    //     expiry must cancel and reap a grandchild PGID before returning.
    {
        struct CountingNoOpOps {
            resets: std::sync::atomic::AtomicUsize,
            stacks: std::sync::atomic::AtomicUsize,
        }
        impl IntegrationWorkspaceOps for CountingNoOpOps {
            fn reset_and_prepare<'a>(
                &'a self,
                _base_rev: Option<u64>,
                _cfg: &'a FlywheelConfig,
            ) -> BoxFuture<'a, Result<IntegrationPrepReceipt, String>> {
                self.resets.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Box::pin(async { Err("unexpected reset".to_string()) })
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
                _task: &'a Node,
                _prep: &'a IntegrationPrepReceipt,
                _cfg: &'a FlywheelConfig,
            ) -> BoxFuture<'a, Result<StackCandidateOutcome, String>> {
                self.stacks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Box::pin(async { Err("unexpected stack".to_string()) })
            }
            fn verify_merged_stack<'a>(
                &'a self,
                _prep: &'a IntegrationPrepReceipt,
                _stacked: &'a [&'a Node],
                _scope: &'a PreSubmitCheckScope,
                _touched: &'a [String],
                _cfg: &'a FlywheelConfig,
            ) -> BoxFuture<'a, Result<VerifyStackOutcome, String>> {
                Box::pin(async { Err("unexpected verify".to_string()) })
            }
            fn check_head_and_rebase<'a>(
                &'a self,
                _base_rev: Option<u64>,
                _stacked: &'a [&'a Node],
                _touched: &'a [String],
                _prep: &'a IntegrationPrepReceipt,
                _cfg: &'a FlywheelConfig,
            ) -> BoxFuture<'a, Result<HeadRebaseOutcome, String>> {
                Box::pin(async { Err("unexpected rebase".to_string()) })
            }
        }

        let store = in_memory_store();
        seed_approved_task(&store, "t-budget-a", "packages/a/**", "7951");
        seed_approved_task(&store, "t-budget-b", "packages/b/**", "7952");
        let ops = Arc::new(CountingNoOpOps {
            resets: std::sync::atomic::AtomicUsize::new(0),
            stacks: std::sync::atomic::AtomicUsize::new(0),
        });
        let train = new_test_train(store.clone(), cfg.clone());
        let coord = MergeTrainCoordinator::new(&train, ops.clone());
        let mut bctx = BatchRunCtx::new(1, Some(4000), 0, None, None, false, &cfg);
        bctx.phase = PHASE_VERIFYING;
        bctx.verify_deadline = Some(Instant::now().checked_sub(Duration::from_secs(1)).unwrap());
        let mut prep = IntegrationPrepReceipt {
            workspace_root: int_ws.clone(),
            base_rev: Some(4000),
        };
        let node_a = store.node_get("t-budget-a").unwrap().unwrap();
        let node_b = store.node_get("t-budget-b").unwrap().unwrap();
        let mut stacked = vec![StackedCandidate {
            task: node_a,
            changed_files: vec!["packages/a/lib.rs".to_string()],
        }];
        coord
            .stack_candidates_onto(&mut bctx, &mut prep, &mut stacked, vec![node_b])
            .await
            .unwrap();
        assert_eq!(
            ops.resets.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "pre-invocation budget exhaustion must not trigger workspace rebuild"
        );
        assert_eq!(
            ops.stacks.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "pre-invocation budget exhaustion must not invoke try_stack_candidate"
        );
        assert_eq!(bctx.report.tempfails, vec!["t-budget-b".to_string()]);
        assert_eq!(stacked.len(), 1);

        // Outer `run_with_op_deadline` fires while `run_task_subcmd_cancellable` has a much longer
        // inner timeout (30s): cancellation must kill and reap the grandchild before returning.
        let outer_dir = tmp.path().join("outer_deadline");
        fs::create_dir_all(&outer_dir).unwrap();
        let gpid_file = outer_dir.join("gpid");
        let late_marker = outer_dir.join("late_write");
        let script = outer_dir.join("slow_outer.sh");
        write_exec_script(
            &script,
            &format!(
                "#!/bin/sh\n(sleep 0.6; echo late > '{}') &\necho $! > '{}'\nsleep 30\n",
                late_marker.display(),
                gpid_file.display(),
            ),
        );
        let argv = vec![script.display().to_string()];
        let task = store.node_get("t-budget-a").unwrap().unwrap();
        let res = run_with_op_deadline(Duration::from_millis(150), async {
            let cancel = current_op_cancel();
            crate::promote_train::run_task_subcmd_cancellable(
                &argv,
                &task,
                &[],
                "integration_stack",
                Duration::from_secs(30),
                cancel.as_ref(),
            )
            .await
        })
        .await;
        assert!(res.is_err(), "outer deadline must fire: {res:?}");
        let gpid: u32 = fs::read_to_string(&gpid_file)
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
            "outer deadline must reap child PGID {gpid} before returning"
        );
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert!(
            !late_marker.exists(),
            "reaped grandchild must not write into workspace after outer deadline returns"
        );
    }
}

#[tokio::test]
async fn bisect_peel_reuses_live_verified_prefix_and_skips_passed_check_fail_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_root = tmp.path().join("live");
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&repo_root).unwrap();
    fs::create_dir_all(&ws).unwrap();

    // 1. Sole-gate tail peel via real `ShellIntegrationWorkspaceOps`: after bisect passes `[t0, t1]`
    //    on the sole configured gate and peels `bad2`, `verify_and_peel` must NOT rebuild the
    //    workspace and must NOT spawn the already-passed sole gate a second time on `[t0, t1]`.
    {
        let log_path = tmp.path().join("sole_gate.log");
        let prep_script = tmp.path().join("sole_prep.sh");
        let stack_script = tmp.path().join("sole_stack.sh");
        let verify_script = tmp.path().join("sole_verify.sh");
        write_exec_script(
            &prep_script,
            &format!(
                "#!/bin/sh\necho \"prep\" >> '{}'\nprintf '{{\"base_rev\":100}}\\n'\n",
                log_path.display()
            ),
        );
        write_exec_script(
            &stack_script,
            &format!(
                "#!/bin/sh\necho \"stack:$FLYWHEEL_TASK_ID\" >> '{}'\nprintf '{{\"rev_id\":\"r-$FLYWHEEL_TASK_ID\",\"changed_files\":[\"packages/a/src/$FLYWHEEL_TASK_ID.rs\"]}}\\n'\n",
                log_path.display()
            ),
        );
        write_exec_script(
            &verify_script,
            &format!(
                "#!/bin/sh\necho \"verify:$FLYWHEEL_BATCH_TASKS\" >> '{}'\ncase \",$FLYWHEEL_BATCH_TASKS,\" in\n  *,bad2,*) echo \"bad2 broke rust\" >&2; exit 1 ;;\n  *) exit 0 ;;\nesac\n",
                log_path.display()
            ),
        );

        let mut cfg = shell_train_cfg(&ws, &repo_root);
        cfg.landing.verify_timeout_secs = Some(10);
        cfg.landing.submit_timeout_secs = 10;
        cfg.landing.integration_prepare_cmd = Some(vec![prep_script.display().to_string()]);
        cfg.landing.integration_stack_cmd = Some(vec![stack_script.display().to_string()]);
        cfg.landing.pre_submit_verify_cmds = vec![vec![verify_script.display().to_string()]];

        let store = in_memory_store();
        seed_approved_task(&store, "t0", "packages/a/**", "9001");
        seed_approved_task(&store, "t1", "packages/a/**", "9002");
        seed_approved_task(&store, "bad2", "packages/a/**", "9003");
        let train = new_test_train(store.clone(), cfg.clone());
        let coord = MergeTrainCoordinator::new(&train, Arc::new(ShellIntegrationWorkspaceOps));
        let mut prep = IntegrationPrepReceipt {
            workspace_root: ws.clone(),
            base_rev: Some(100),
        };
        let mut stacked = vec![
            StackedCandidate {
                task: store.node_get("t0").unwrap().unwrap(),
                changed_files: vec!["packages/a/src/t0.rs".into()],
            },
            StackedCandidate {
                task: store.node_get("t1").unwrap().unwrap(),
                changed_files: vec!["packages/a/src/t1.rs".into()],
            },
            StackedCandidate {
                task: store.node_get("bad2").unwrap().unwrap(),
                changed_files: vec!["packages/a/src/bad2.rs".into()],
            },
        ];
        let mut bctx = BatchRunCtx::new(1, Some(100), 0, None, None, false, &cfg);
        bctx.phase = PHASE_VERIFYING;
        bctx.workspace_prepared = true;
        coord
            .verify_and_peel(&mut bctx, &mut prep, &mut stacked)
            .await
            .unwrap();
        assert!(bctx.stack_verified, "reused sole-gate prefix must verify");
        assert_eq!(
            stacked.iter().map(|s| s.task.id.as_str()).collect::<Vec<_>>(),
            vec!["t0", "t1"]
        );
        assert_eq!(bctx.report.conflicts, vec!["bad2".to_string()]);
        let lines: Vec<String> = fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        assert_eq!(
            lines,
            vec![
                "verify:t0,t1,bad2".to_string(),
                "prep".to_string(),
                "stack:t0".to_string(),
                "stack:t1".to_string(),
                "verify:t0,t1".to_string(),
            ],
            "sole-gate tail peel must reuse [t0, t1] with 0 rebuilds and 0 duplicate verify spawns"
        );
    }

    // 2. Multi-gate tail peel reuse + skip-check + `sub_kept.changed_files` / `protected_root_overrides`
    //    preservation, AND interior peel tail-only `stack_candidates_onto` + full verify (including
    //    dirty-tail conflict recovery under `task-518`'s post-abort reset contract).
    {
        #[derive(Clone, Debug, PartialEq, Eq)]
        enum VerifyCallKind {
            Full,
            Only(String),
            Except(String),
        }

        #[derive(Clone, Debug)]
        struct VerifyCall {
            kind: VerifyCallKind,
            base_rev: Option<u64>,
            ids: Vec<String>,
            touched: Vec<String>,
        }

        struct ScriptedPrefixReuseOps {
            ws_root: PathBuf,
            next_rev: std::sync::atomic::AtomicU64,
            advance_on_reset: bool,
            active_ws: std::sync::Mutex<(Option<u64>, Vec<String>, bool)>,
            resets: std::sync::atomic::AtomicUsize,
            stack_calls: std::sync::Mutex<Vec<(Option<u64>, String)>>,
            verify_calls: std::sync::Mutex<Vec<VerifyCall>>,
            /// `(task_id, failing_check)` rules: if any stacked task matches and filter includes
            /// `failing_check`, return `Failed`.
            fail_rules: Vec<(String, String)>,
            /// Optional `(task_id, changed_files)` reported on `try_stack_candidate` Merged.
            stack_files: BTreeMap<String, Vec<String>>,
            /// Optional task ID that returns `AlreadySubmitted` on its first bisect stack attempt.
            already_submitted_in_bisect: std::sync::Mutex<Option<(String, u64)>>,
            /// Optional task ID that returns a dirty `Conflict` on its first post-bisect tail stack.
            dirty_tail_conflict_once: std::sync::Mutex<Option<String>>,
        }

        impl ScriptedPrefixReuseOps {
            fn new(
                ws_root: PathBuf,
                start_rev: u64,
                advance_on_reset: bool,
                fail_rules: &[(&str, &str)],
            ) -> Self {
                Self {
                    ws_root,
                    next_rev: std::sync::atomic::AtomicU64::new(start_rev),
                    advance_on_reset,
                    active_ws: std::sync::Mutex::new((Some(start_rev), Vec::new(), false)),
                    resets: std::sync::atomic::AtomicUsize::new(0),
                    stack_calls: std::sync::Mutex::new(Vec::new()),
                    verify_calls: std::sync::Mutex::new(Vec::new()),
                    fail_rules: fail_rules
                        .iter()
                        .map(|(t, c)| ((*t).to_string(), (*c).to_string()))
                        .collect(),
                    stack_files: BTreeMap::new(),
                    already_submitted_in_bisect: std::sync::Mutex::new(None),
                    dirty_tail_conflict_once: std::sync::Mutex::new(None),
                }
            }

            fn seed(&self, rev: u64, ids: &[&str]) {
                *self.active_ws.lock().unwrap() =
                    (Some(rev), ids.iter().map(|s| (*s).to_string()).collect(), false);
            }

            fn run_verify(
                &self,
                prep: &IntegrationPrepReceipt,
                stacked: &[&Node],
                touched_files: &[String],
                kind: VerifyCallKind,
            ) -> VerifyStackOutcome {
                let ids: Vec<String> = stacked.iter().map(|n| n.id.clone()).collect();
                {
                    let ws = self.active_ws.lock().unwrap();
                    assert!(!ws.2, "verify must never run on a dirty workspace");
                    assert_eq!(ws.0, prep.base_rev, "verify base_rev mismatch");
                    assert_eq!(ws.1, ids, "verify stacked IDs must match live workspace");
                }
                self.verify_calls.lock().unwrap().push(VerifyCall {
                    kind: kind.clone(),
                    base_rev: prep.base_rev,
                    ids: ids.clone(),
                    touched: touched_files.to_vec(),
                });
                let includes = |chk: &str| match &kind {
                    VerifyCallKind::Full => true,
                    VerifyCallKind::Only(t) => t == chk,
                    VerifyCallKind::Except(s) => s != chk,
                };
                for (bad_id, bad_check) in &self.fail_rules {
                    if includes(bad_check) && ids.iter().any(|id| id == bad_id) {
                        return VerifyStackOutcome::Failed {
                            failing_check: bad_check.clone(),
                            error: format!("{bad_id} failed {bad_check}"),
                        };
                    }
                }
                VerifyStackOutcome::Passed {
                    checks: Vec::new(),
                    duration_ms: 1,
                }
            }
        }

        impl IntegrationWorkspaceOps for ScriptedPrefixReuseOps {
            fn reset_and_prepare<'a>(
                &'a self,
                base_rev: Option<u64>,
                _cfg: &'a FlywheelConfig,
            ) -> BoxFuture<'a, Result<IntegrationPrepReceipt, String>> {
                Box::pin(async move {
                    self.resets.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let rev = if self.advance_on_reset {
                        let next = self
                            .next_rev
                            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                            + 1;
                        base_rev.map_or(next, |floor| next.max(floor))
                    } else {
                        let cur = self.next_rev.load(std::sync::atomic::Ordering::SeqCst);
                        base_rev.map_or(cur, |floor| cur.max(floor))
                    };
                    *self.active_ws.lock().unwrap() = (Some(rev), Vec::new(), false);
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
                    self.stack_calls
                        .lock()
                        .unwrap()
                        .push((prep.base_rev, task.id.clone()));
                    if let Some((ref target, cl)) = *self.already_submitted_in_bisect.lock().unwrap()
                    {
                        if target == &task.id {
                            return Ok(StackCandidateOutcome::AlreadySubmitted {
                                submitted_cl: cl,
                                receipt: json!({"submitted_cl": cl}),
                            });
                        }
                    }
                    {
                        let mut dirty_slot = self.dirty_tail_conflict_once.lock().unwrap();
                        if dirty_slot.as_deref() == Some(task.id.as_str()) {
                            *dirty_slot = None;
                            self.active_ws.lock().unwrap().2 = true;
                            return Ok(StackCandidateOutcome::TempFail {
                                error: "dirty tail abort during interior peel".to_string(),
                            });
                        }
                    }
                    let mut ws = self.active_ws.lock().unwrap();
                    assert!(!ws.2, "must not stack onto a dirty workspace");
                    assert_eq!(ws.0, prep.base_rev);
                    ws.1.push(task.id.clone());
                    let changed = self
                        .stack_files
                        .get(&task.id)
                        .cloned()
                        .unwrap_or_default();
                    Ok(StackCandidateOutcome::Merged {
                        rev_id: format!("rev-{}", task.id),
                        changed_files: changed,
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
                    Ok(self.run_verify(prep, stacked, touched_files, VerifyCallKind::Full))
                })
            }

            fn verify_stack_check<'a>(
                &'a self,
                prep: &'a IntegrationPrepReceipt,
                stacked: &'a [&'a Node],
                _scope: &'a PreSubmitCheckScope,
                touched_files: &'a [String],
                check: &'a str,
                _cfg: &'a FlywheelConfig,
            ) -> BoxFuture<'a, Result<VerifyStackOutcome, String>> {
                Box::pin(async move {
                    Ok(self.run_verify(
                        prep,
                        stacked,
                        touched_files,
                        VerifyCallKind::Only(check.to_string()),
                    ))
                })
            }

            fn verify_merged_stack_except<'a>(
                &'a self,
                prep: &'a IntegrationPrepReceipt,
                stacked: &'a [&'a Node],
                _scope: &'a PreSubmitCheckScope,
                touched_files: &'a [String],
                skip_check: &'a str,
                _cfg: &'a FlywheelConfig,
            ) -> BoxFuture<'a, Result<VerifyStackOutcome, String>> {
                Box::pin(async move {
                    Ok(self.run_verify(
                        prep,
                        stacked,
                        touched_files,
                        VerifyCallKind::Except(skip_check.to_string()),
                    ))
                })
            }

            fn check_head_and_rebase<'a>(
                &'a self,
                base_rev: Option<u64>,
                _stacked: &'a [&'a Node],
                _touched_files: &'a [String],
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

        let make_task = |id: &str, cl: &str, path: &str| {
            let mut item = candidate(id, &[path], &["task"], &[path]);
            item.task.body["pending_cl"] = json!(cl);
            item
        };

        async fn run_case(
            ws: &Path,
            ops: Arc<ScriptedPrefixReuseOps>,
            start_rev: u64,
            items: Vec<StackedCandidate>,
        ) -> (bool, SubmitRunReport, IntegrationPrepReceipt, Vec<StackedCandidate>) {
            let store = in_memory_store();
            for item in &items {
                seed_approved_task(
                    &store,
                    &item.task.id,
                    item.changed_files.first().map_or("packages/**", String::as_str),
                    item.task.body["pending_cl"].as_str().unwrap_or("1"),
                );
            }
            let mut cfg = FlywheelConfig::default();
            cfg.landing.merge_train_enabled = true;
            cfg.promotion.plugin_roots = PLUGIN_ROOTS.iter().map(|s| (*s).to_string()).collect();
            let train = new_test_train(store, cfg.clone());
            let coord = MergeTrainCoordinator::new(&train, ops.clone());
            let ids: Vec<&str> = items.iter().map(|i| i.task.id.as_str()).collect();
            ops.seed(start_rev, &ids);
            let mut prep = IntegrationPrepReceipt {
                workspace_root: ws.to_path_buf(),
                base_rev: Some(start_rev),
            };
            let mut stacked = items;
            let mut bctx = BatchRunCtx::new(1, Some(start_rev), 0, None, None, false, &cfg);
            bctx.phase = PHASE_VERIFYING;
            bctx.workspace_prepared = true;
            coord
                .verify_and_peel(&mut bctx, &mut prep, &mut stacked)
                .await
                .unwrap();
            (bctx.stack_verified, bctx.report, prep, stacked)
        }

        // 2a. Tail peel reuse + skip-check + `sub_kept` exact `changed_files` propagation.
        let mut ops_tail_raw =
            ScriptedPrefixReuseOps::new(ws.clone(), 200, false, &[("bad2", "rust")]);
        ops_tail_raw.stack_files.insert(
            "t0".to_string(),
            vec!["packages/a/src/exact_t0.rs".to_string()],
        );
        ops_tail_raw.stack_files.insert(
            "t1".to_string(),
            vec!["packages/a/src/exact_t1.rs".to_string()],
        );
        let ops_tail = Arc::new(ops_tail_raw);
        let (verified_tail, rep_tail, _prep_tail, kept_tail) = run_case(
            &ws,
            ops_tail.clone(),
            200,
            vec![
                make_task("t0", "9101", "packages/a/src/t0.rs"),
                make_task("t1", "9102", "packages/a/src/t1.rs"),
                make_task("bad2", "9103", "packages/a/src/bad2.rs"),
            ],
        )
        .await;
        assert!(verified_tail);
        assert_eq!(rep_tail.conflicts, vec!["bad2"]);
        assert_eq!(
            kept_tail.iter().map(|s| s.task.id.as_str()).collect::<Vec<_>>(),
            vec!["t0", "t1"]
        );
        assert_eq!(
            ops_tail.resets.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "tail peel must reuse live last_passed_prefix with 0 post-peel rebuild resets"
        );
        let vcalls_tail = ops_tail.verify_calls.lock().unwrap().clone();
        assert_eq!(vcalls_tail.len(), 3);
        assert_eq!(vcalls_tail[0].kind, VerifyCallKind::Full);
        assert_eq!(vcalls_tail[1].kind, VerifyCallKind::Only("rust".into()));
        assert_eq!(vcalls_tail[2].kind, VerifyCallKind::Except("rust".into()));
        assert_eq!(vcalls_tail[2].base_rev, Some(200));
        assert_eq!(vcalls_tail[2].ids, vec!["t0", "t1"]);
        assert_eq!(
            vcalls_tail[2].touched,
            vec![
                "packages/a/src/exact_t0.rs".to_string(),
                "packages/a/src/exact_t1.rs".to_string(),
            ],
            "reused prefix must keep sub_kept's exact changed_files"
        );

        // 2b. Interior peel `[t0, bad1, t2]`: bisect fails `[t0, bad1]`, then passes `[t0]` ->
        //     reuses `[t0]` in place, appends ONLY `t2`, and runs FULL verify (never skipping).
        let ops_int = Arc::new(ScriptedPrefixReuseOps::new(
            ws.clone(),
            210,
            false,
            &[("bad1", "rust")],
        ));
        let (verified_int, rep_int, _prep_int, kept_int) = run_case(
            &ws,
            ops_int.clone(),
            210,
            vec![
                make_task("t0", "9201", "packages/a/src/t0.rs"),
                make_task("bad1", "9202", "packages/a/src/bad1.rs"),
                make_task("t2", "9203", "packages/a/src/t2.rs"),
            ],
        )
        .await;
        assert!(verified_int);
        assert_eq!(rep_int.conflicts, vec!["bad1"]);
        assert_eq!(
            kept_int.iter().map(|s| s.task.id.as_str()).collect::<Vec<_>>(),
            vec!["t0", "t2"]
        );
        assert_eq!(
            ops_int.resets.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "interior peel must reuse [t0] (only the 2 bisect resets, 0 post-peel rebuild reset)"
        );
        let stacks_int: Vec<String> = ops_int
            .stack_calls
            .lock()
            .unwrap()
            .iter()
            .map(|(_, id)| id.clone())
            .collect();
        assert_eq!(
            stacks_int,
            vec!["t0", "bad1", "t0", "t2"],
            "interior peel must append only remaining tail t2 onto live [t0]"
        );
        let vcalls_int = ops_int.verify_calls.lock().unwrap().clone();
        assert_eq!(
            vcalls_int.last().unwrap().kind,
            VerifyCallKind::Full,
            "interior peel must run full verification (never skip target_check)"
        );
        assert_eq!(vcalls_int.last().unwrap().ids, vec!["t0", "t2"]);

        // 2c. Interior peel where stacking tail `t2` hits a dirty conflict: respects `task-518`
        //     post-abort reset contract, never verifies a dirty workspace, never skips target_check.
        let ops_int_dirty = Arc::new(ScriptedPrefixReuseOps::new(
            ws.clone(),
            220,
            false,
            &[("bad1", "rust")],
        ));
        *ops_int_dirty.dirty_tail_conflict_once.lock().unwrap() = Some("t2".to_string());
        let (verified_dirty, rep_dirty, _prep_dirty, kept_dirty) = run_case(
            &ws,
            ops_int_dirty.clone(),
            220,
            vec![
                make_task("t0", "9211", "packages/a/src/t0.rs"),
                make_task("bad1", "9212", "packages/a/src/bad1.rs"),
                make_task("t2", "9213", "packages/a/src/t2.rs"),
                make_task("t3", "9214", "packages/a/src/t3.rs"),
            ],
        )
        .await;
        assert!(verified_dirty);
        assert_eq!(rep_dirty.conflicts, vec!["bad1"]);
        assert_eq!(rep_dirty.tempfails, vec!["t2"]);
        assert_eq!(
            kept_dirty.iter().map(|s| s.task.id.as_str()).collect::<Vec<_>>(),
            vec!["t0", "t3"]
        );
        assert_eq!(
            ops_int_dirty
                .resets
                .load(std::sync::atomic::Ordering::SeqCst),
            3,
            "dirty tail conflict must trigger 1 recovery reset after the 2 bisect resets"
        );
        assert_eq!(
            ops_int_dirty.verify_calls.lock().unwrap().last().unwrap().kind,
            VerifyCallKind::Full
        );

        // 3a. Stale prefix after a later failed `mid` (`[t0, t1, bad2, t3]`):
        //     mid=1 `[t0, t1]` passes, then mid=2 `[t0, t1, bad2]` fails -> `last_passed_prefix`
        //     was cleared -> MUST rebuild `[t0, t1, t3]` cleanly and run full verify.
        let ops_stale_mid = Arc::new(ScriptedPrefixReuseOps::new(
            ws.clone(),
            230,
            false,
            &[("bad2", "rust")],
        ));
        let (verified_sm, rep_sm, _prep_sm, kept_sm) = run_case(
            &ws,
            ops_stale_mid.clone(),
            230,
            vec![
                make_task("t0", "9301", "packages/a/src/t0.rs"),
                make_task("t1", "9302", "packages/a/src/t1.rs"),
                make_task("bad2", "9303", "packages/a/src/bad2.rs"),
                make_task("t3", "9304", "packages/a/src/t3.rs"),
            ],
        )
        .await;
        assert!(verified_sm);
        assert_eq!(rep_sm.conflicts, vec!["bad2"]);
        assert_eq!(
            kept_sm.iter().map(|s| s.task.id.as_str()).collect::<Vec<_>>(),
            vec!["t0", "t1", "t3"]
        );
        assert_eq!(
            ops_stale_mid
                .resets
                .load(std::sync::atomic::Ordering::SeqCst),
            2,
            "mid=2 extends live [t0, t1] in place, then failed mid=2 must rebuild cleanly (1 bisect reset + 1 rebuild)"
        );
        assert_eq!(
            ops_stale_mid.verify_calls.lock().unwrap().last().unwrap().kind,
            VerifyCallKind::Full
        );

        // 3b. Stale prefix after `probe_baseline_for_candidate` (mixed-tier `[ui0, bad_code1]`):
        //     mid=0 `[ui0]` passes `ui_only`, then `probe_baseline_for_candidate` resets to empty
        //     clean baseline to probe `code` -> MUST NOT reuse empty workspace or skip target_check.
        let ops_probe = Arc::new(ScriptedPrefixReuseOps::new(
            ws.clone(),
            240,
            false,
            &[("bad_code1", "rust")],
        ));
        let (verified_probe, rep_probe, _prep_probe, kept_probe) = run_case(
            &ws,
            ops_probe.clone(),
            240,
            vec![
                make_task("ui0", "9401", "packages/swarm/ui/panel.css"),
                make_task("bad_code1", "9402", "packages/swarm/src/lib.rs"),
            ],
        )
        .await;
        assert!(verified_probe);
        assert_eq!(rep_probe.conflicts, vec!["bad_code1"]);
        assert_eq!(
            kept_probe.iter().map(|s| s.task.id.as_str()).collect::<Vec<_>>(),
            vec!["ui0"]
        );
        assert_eq!(
            ops_probe.resets.load(std::sync::atomic::Ordering::SeqCst),
            3,
            "baseline probe mutates workspace; must rebuild [ui0] (1 bisect + 1 probe + 1 rebuild)"
        );
        assert_eq!(
            ops_probe.verify_calls.lock().unwrap().last().unwrap().kind,
            VerifyCallKind::Full
        );

        // 3c. Stale prefix after `recheck_on_base` (advancing `base_rev`):
        //     initial fail at 250, bisect `[t0, t1]` passes at 251 > 250, `recheck_on_base` stacks
        //     `bad2` onto `[t0, t1]` at 251 and fails -> MUST rebuild `[t0, t1]` cleanly + full verify.
        let ops_recheck = Arc::new(ScriptedPrefixReuseOps::new(
            ws.clone(),
            250,
            true,
            &[("bad2", "rust")],
        ));
        let (verified_rc, rep_rc, _prep_rc, kept_rc) = run_case(
            &ws,
            ops_recheck.clone(),
            250,
            vec![
                make_task("t0", "9501", "packages/a/src/t0.rs"),
                make_task("t1", "9502", "packages/a/src/t1.rs"),
                make_task("bad2", "9503", "packages/a/src/bad2.rs"),
            ],
        )
        .await;
        assert!(verified_rc);
        assert_eq!(rep_rc.conflicts, vec!["bad2"]);
        assert_eq!(
            kept_rc.iter().map(|s| s.task.id.as_str()).collect::<Vec<_>>(),
            vec!["t0", "t1"]
        );
        assert_eq!(
            ops_recheck.resets.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "recheck_on_base dirties prefix with bad2; must rebuild cleanly (1 bisect + 1 rebuild)"
        );
        assert_eq!(
            ops_recheck.verify_calls.lock().unwrap().last().unwrap().kind,
            VerifyCallKind::Full
        );

        // 4. `AlreadySubmitted` mismatch fallback (+ direct `verified_prefix_matches` invariants):
        //    during bisect `[t0, t1]`, `t0` returns `AlreadySubmitted`, so `sub_kept` is `[t1]`
        //    which passes `rust`. Because `[t1] != [t0, t1]`, `verify_and_peel` must fall back to
        //    `rebuild_stack` (recording `t0`'s `Submitted` receipt) and run full verify on `[t1]`.
        let ops_already = Arc::new(ScriptedPrefixReuseOps::new(
            ws.clone(),
            260,
            false,
            &[("bad2", "rust")],
        ));
        *ops_already.already_submitted_in_bisect.lock().unwrap() = Some(("t0".to_string(), 9601));
        let (verified_as, rep_as, _prep_as, kept_as) = run_case(
            &ws,
            ops_already.clone(),
            260,
            vec![
                make_task("t0", "9601", "packages/a/src/t0.rs"),
                make_task("t1", "9602", "packages/a/src/t1.rs"),
                make_task("bad2", "9603", "packages/a/src/bad2.rs"),
            ],
        )
        .await;
        assert!(verified_as);
        assert_eq!(rep_as.conflicts, vec!["bad2"]);
        assert_eq!(rep_as.submitted, vec![("t0".to_string(), 9601)]);
        assert_eq!(
            kept_as.iter().map(|s| s.task.id.as_str()).collect::<Vec<_>>(),
            vec!["t1"]
        );
        assert_eq!(
            ops_already.resets.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "AlreadySubmitted prefix shrinkage must fall back to rebuild_stack"
        );
        assert_eq!(
            ops_already.verify_calls.lock().unwrap().last().unwrap().kind,
            VerifyCallKind::Full
        );

        let p_t0 = make_task("t0", "111", "packages/a/src/t0.rs");
        let p_t0_new_cl = make_task("t0", "222", "packages/a/src/t0.rs");
        let p_t1 = make_task("t1", "112", "packages/a/src/t1.rs");
        let vp = VerifiedBisectPrefix {
            prep: IntegrationPrepReceipt {
                workspace_root: ws.clone(),
                base_rev: Some(500),
            },
            stacked: vec![p_t0.clone(), p_t1.clone()],
            passed_check: "rust".to_string(),
        };
        assert!(verified_prefix_matches(&vp, &[p_t0.clone(), p_t1.clone()], Some(500)));
        assert!(verified_prefix_matches(&vp, &[p_t0.clone(), p_t1.clone()], Some(499)));
        assert!(
            !verified_prefix_matches(&vp, &[p_t0.clone(), p_t1.clone()], Some(501)),
            "must reject sub_prep.base_rev < prep.base_rev"
        );
        assert!(
            !verified_prefix_matches(&vp, &[p_t0_new_cl, p_t1.clone()], Some(500)),
            "must reject mismatched pending_cl"
        );
        assert!(
            !verified_prefix_matches(&vp, &[p_t1.clone(), p_t0.clone()], Some(500)),
            "must reject reordered prefix"
        );
        assert!(
            !verified_prefix_matches(&vp, &[], Some(500)),
            "must reject empty prefix"
        );

        // 5. One-shot `skip_check` & second-gate failure:
        //    (a) `[t0, bad_doc1, bad_rust2]`: `bad_rust2` peeled for `rust` -> reused `[t0, bad_doc1]`
        //        runs `Except("rust")` -> fails `doctor` -> bisects `doctor` on `[t0]` -> peels
        //        `bad_doc1` -> reused `[t0]` runs `Except("doctor")` (NOT `"rust"`!), proving
        //        `rust` is NOT carried onto the shrunk stack `[t0]`.
        let ops_second = Arc::new(ScriptedPrefixReuseOps::new(
            ws.clone(),
            270,
            false,
            &[("bad_rust2", "rust"), ("bad_doc1", "doctor")],
        ));
        let (verified_s2, rep_s2, _prep_s2, kept_s2) = run_case(
            &ws,
            ops_second.clone(),
            270,
            vec![
                make_task("t0", "9701", "packages/a/src/t0.rs"),
                make_task("bad_doc1", "9702", "packages/a/src/bad_doc1.rs"),
                make_task("bad_rust2", "9703", "packages/a/src/bad_rust2.rs"),
            ],
        )
        .await;
        assert!(verified_s2);
        assert_eq!(rep_s2.conflicts, vec!["bad_rust2", "bad_doc1"]);
        assert_eq!(
            kept_s2.iter().map(|s| s.task.id.as_str()).collect::<Vec<_>>(),
            vec!["t0"]
        );
        let vcalls_s2 = ops_second.verify_calls.lock().unwrap().clone();
        assert_eq!(
            vcalls_s2.iter().map(|c| (&c.kind, c.ids.clone())).collect::<Vec<_>>(),
            vec![
                (&VerifyCallKind::Full, vec!["t0".into(), "bad_doc1".into(), "bad_rust2".into()]),
                (&VerifyCallKind::Only("rust".into()), vec!["t0".into(), "bad_doc1".into()]),
                (&VerifyCallKind::Except("rust".into()), vec!["t0".into(), "bad_doc1".into()]),
                (&VerifyCallKind::Only("doctor".into()), vec!["t0".into()]),
                (&VerifyCallKind::Except("doctor".into()), vec!["t0".into()]),
            ],
            "second-gate failure must clear prior skip_check and run rust on shrunk [t0]"
        );

        //    (b) `[bad_doc0, t1, bad_rust2]`: after `bad_rust2` peels for `rust`, `Except("rust")`
        //        fails `doctor` at index 0 (`bad_doc0`) -> clean probe -> rebuilds `[t1]` with
        //        `skip_check` cleared -> runs FULL verify (both `doctor` and `rust`) on `[t1]`.
        let ops_second_head = Arc::new(ScriptedPrefixReuseOps::new(
            ws.clone(),
            280,
            false,
            &[("bad_rust2", "rust"), ("bad_doc0", "doctor")],
        ));
        let (verified_s2h, rep_s2h, _prep_s2h, kept_s2h) = run_case(
            &ws,
            ops_second_head.clone(),
            280,
            vec![
                make_task("bad_doc0", "9801", "packages/a/src/bad_doc0.rs"),
                make_task("t1", "9802", "packages/a/src/t1.rs"),
                make_task("bad_rust2", "9803", "packages/a/src/bad_rust2.rs"),
            ],
        )
        .await;
        assert!(verified_s2h);
        assert_eq!(rep_s2h.conflicts, vec!["bad_rust2", "bad_doc0"]);
        assert_eq!(
            kept_s2h.iter().map(|s| s.task.id.as_str()).collect::<Vec<_>>(),
            vec!["t1"]
        );
        assert_eq!(
            ops_second_head
                .verify_calls
                .lock()
                .unwrap()
                .last()
                .unwrap()
                .kind,
            VerifyCallKind::Full,
            "head peel on second gate must run full verify with cleared skip_check"
        );
    }

    // 6. Default `IntegrationWorkspaceOps::verify_merged_stack_except` delegates to
    //    `verify_merged_stack` for backward compatibility with custom implementations.
    {
        struct LegacyOnlyOps {
            full_calls: std::sync::atomic::AtomicUsize,
        }
        impl IntegrationWorkspaceOps for LegacyOnlyOps {
            fn reset_and_prepare<'a>(
                &'a self,
                _base_rev: Option<u64>,
                _cfg: &'a FlywheelConfig,
            ) -> BoxFuture<'a, Result<IntegrationPrepReceipt, String>> {
                Box::pin(async { Err("unused".into()) })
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
                _task: &'a Node,
                _prep: &'a IntegrationPrepReceipt,
                _cfg: &'a FlywheelConfig,
            ) -> BoxFuture<'a, Result<StackCandidateOutcome, String>> {
                Box::pin(async { Err("unused".into()) })
            }
            fn verify_merged_stack<'a>(
                &'a self,
                _prep: &'a IntegrationPrepReceipt,
                _stacked: &'a [&'a Node],
                _scope: &'a PreSubmitCheckScope,
                _touched_files: &'a [String],
                _cfg: &'a FlywheelConfig,
            ) -> BoxFuture<'a, Result<VerifyStackOutcome, String>> {
                Box::pin(async move {
                    self.full_calls
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Ok(VerifyStackOutcome::Passed {
                        checks: vec!["legacy".into()],
                        duration_ms: 1,
                    })
                })
            }
            fn check_head_and_rebase<'a>(
                &'a self,
                _base_rev: Option<u64>,
                _stacked: &'a [&'a Node],
                _touched_files: &'a [String],
                _prep: &'a IntegrationPrepReceipt,
                _cfg: &'a FlywheelConfig,
            ) -> BoxFuture<'a, Result<HeadRebaseOutcome, String>> {
                Box::pin(async { Err("unused".into()) })
            }
        }
        let legacy = LegacyOnlyOps {
            full_calls: std::sync::atomic::AtomicUsize::new(0),
        };
        let prep = IntegrationPrepReceipt {
            workspace_root: ws.clone(),
            base_rev: Some(1),
        };
        let out = legacy
            .verify_merged_stack_except(
                &prep,
                &[],
                &PreSubmitCheckScope::default(),
                &[],
                "rust",
                &FlywheelConfig::default(),
            )
            .await
            .unwrap();
        assert!(matches!(out, VerifyStackOutcome::Passed { .. }));
        assert_eq!(legacy.full_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    // 7. `ShellIntegrationWorkspaceOps::verify_merged_stack_except` exclusion semantics:
    //    - excludes only the requested check while still running `doc_hygiene`, remaining
    //      `pre_submit_verify_cmds`, and enabled blocking health gates;
    //    - skips `doc_hygiene` when `skip_check == CHECK_DOC_HYGIENE`;
    //    - skips blocking health gates when `skip_check == CHECK_BLOCKING_HEALTH_GATES`;
    //    - returns `Passed` with 0 subprocess spawns when `skip_check` was the sole active gate;
    //    - scopes `proof_receipt` cache keys strictly to the executed check subset.
    {
        let shell_ws = tmp.path().join("shell_except_ws");
        fs::create_dir_all(shell_ws.join("src")).unwrap();
        fs::write(shell_ws.join("src/lib.rs"), "pub fn ok() -> u32 { 1 }\n").unwrap();
        let bad_doc = shell_ws.join("README.md");
        fs::write(&bad_doc, "").unwrap(); // 0-byte markdown triggers `doc_hygiene` failure

        let cmd_log = tmp.path().join("shell_except_cmds.log");
        let cmd_a = tmp.path().join("gate_a.sh");
        let cmd_b = tmp.path().join("gate_b.sh");
        let health_cmd = tmp.path().join("health_fail.sh");
        write_exec_script(
            &cmd_a,
            &format!("#!/bin/sh\necho a >> '{}'\nexit 0\n", cmd_log.display()),
        );
        write_exec_script(
            &cmd_b,
            &format!("#!/bin/sh\necho b >> '{}'\nexit 0\n", cmd_log.display()),
        );
        write_exec_script(
            &health_cmd,
            &format!(
                "#!/bin/sh\necho health >> '{}'\necho 'blocking health failed' >&2\nexit 1\n",
                cmd_log.display()
            ),
        );

        let label_a = format!("{}#0", cmd_a.display());
        let label_b = format!("{}#1", cmd_b.display());
        let cache_dir = tmp.path().join("proof_cache");

        let mut cfg = FlywheelConfig {
            enabled: true,
            ..Default::default()
        };
        cfg.landing.verify_timeout_secs = Some(10);
        cfg.landing.pre_submit_verify_cmds = vec![
            vec![cmd_a.display().to_string()],
            vec![cmd_b.display().to_string()],
        ];
        cfg.health.enabled = true;
        cfg.health.suites = vec![crate::config::HealthSuiteConfig {
            id: "blocking_suite".to_string(),
            kind: crate::config::HealthSuiteKind::Static,
            enabled: true,
            check_cmd: vec![health_cmd.display().to_string()],
            gate: crate::config::HealthGateMode::Blocking,
            trigger_paths: vec!["src/**".to_string()],
            ..Default::default()
        }];
        cfg.verify.receipt_cache_dir = Some(cache_dir.display().to_string());

        let prep = IntegrationPrepReceipt {
            workspace_root: shell_ws.clone(),
            base_rev: Some(300),
        };
        let fw_task = Node {
            id: "t-fw-proof".to_string(),
            tags: vec![
                "task".to_string(),
                "channel:imp::flywheel".to_string(),
                "status:approved".to_string(),
            ],
            owner: "human:owner".to_string(),
            body: json!({"pending_cl": "9901", "file_scopes": ["src/**"]}),
            version: 1,
            updated_at: 1,
            deleted: false,
        };
        let ops = ShellIntegrationWorkspaceOps;

        // 7a. Skipping `label_b` STILL enforces `doc_hygiene` when `needs_doc_hygiene_check` is true.
        let doc_touched = vec!["README.md".to_string(), "src/lib.rs".to_string()];
        let doc_scope = classify_presubmit_scope(&doc_touched);
        let out_doc_fail = ops
            .verify_merged_stack_except(&prep, &[&fw_task], &doc_scope, &doc_touched, &label_b, &cfg)
            .await
            .unwrap();
        assert!(
            matches!(out_doc_fail, VerifyStackOutcome::Failed { ref failing_check, .. } if failing_check == CHECK_DOC_HYGIENE),
            "skipping shell cmd must still enforce doc_hygiene: {out_doc_fail:?}"
        );
        assert!(
            !cmd_log.exists(),
            "failing doc_hygiene must short-circuit before spawning shell commands"
        );

        // 7b. Skipping `CHECK_DOC_HYGIENE` skips the 0-byte doc failure, runs both shell cmds, and
        //     still runs the enabled blocking health gate (which fails).
        let out_health_fail = ops
            .verify_merged_stack_except(
                &prep,
                &[&fw_task],
                &doc_scope,
                &doc_touched,
                CHECK_DOC_HYGIENE,
                &cfg,
            )
            .await
            .unwrap();
        assert!(
            matches!(out_health_fail, VerifyStackOutcome::Failed { ref failing_check, .. } if failing_check == CHECK_BLOCKING_HEALTH_GATES),
            "skipping doc_hygiene must still run shell cmds and blocking health gates: {out_health_fail:?}"
        );
        let mut ran_7b: Vec<String> = fs::read_to_string(&cmd_log)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        ran_7b.sort();
        assert_eq!(ran_7b, vec!["a", "b", "health"]);

        // 7c. Fix README.md and skip `CHECK_BLOCKING_HEALTH_GATES`: doc_hygiene + shell cmds pass,
        //     health gate is skipped.
        fs::write(&bad_doc, "# Clean doc\n").unwrap();
        fs::write(&cmd_log, "").unwrap();
        cfg.verify.receipt_cache_dir = None;
        let out_skip_health = ops
            .verify_merged_stack_except(
                &prep,
                &[&fw_task],
                &doc_scope,
                &doc_touched,
                CHECK_BLOCKING_HEALTH_GATES,
                &cfg,
            )
            .await
            .unwrap();
        match out_skip_health {
            VerifyStackOutcome::Passed { mut checks, .. } => {
                checks.sort();
                let mut expected = vec![CHECK_DOC_HYGIENE.to_string(), label_a.clone(), label_b.clone()];
                expected.sort();
                assert_eq!(checks, expected);
            }
            other => panic!("expected Passed when skipping failing health gate, got {other:?}"),
        }
        let mut ran_7c: Vec<String> = fs::read_to_string(&cmd_log)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        ran_7c.sort();
        assert_eq!(ran_7c, vec!["a", "b"]);

        // 7d. Skipping `label_b` with health enabled STILL runs `label_a` and STILL runs blocking
        //     health gates (failing on health, never spawning `label_b`).
        fs::write(&cmd_log, "").unwrap();
        let code_touched = vec!["src/lib.rs".to_string()];
        let code_scope = classify_presubmit_scope(&code_touched);
        let out_skip_b_health = ops
            .verify_merged_stack_except(
                &prep,
                &[&fw_task],
                &code_scope,
                &code_touched,
                &label_b,
                &cfg,
            )
            .await
            .unwrap();
        assert!(
            matches!(out_skip_b_health, VerifyStackOutcome::Failed { ref failing_check, .. } if failing_check == CHECK_BLOCKING_HEALTH_GATES),
            "skipping label_b must still execute blocking health gates: {out_skip_b_health:?}"
        );
        let ran_7d: Vec<String> = fs::read_to_string(&cmd_log)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        assert_eq!(ran_7d, vec!["a", "health"]);

        // 7e. `proof_receipt` scoping: `verify_merged_stack_except(label_b)` caches ONLY `[label_a]`,
        //     so repeating `except(label_b)` hits cache (0 spawns), while a full `verify_merged_stack`
        //     misses cache and runs `[label_a, label_b]` (never poisoned by the subset receipt!).
        cfg.health.enabled = false;
        cfg.verify.receipt_cache_dir = Some(cache_dir.display().to_string());
        fs::remove_dir_all(&cache_dir).ok();
        fs::write(&cmd_log, "").unwrap();
        let out_subset_1 = ops
            .verify_merged_stack_except(
                &prep,
                &[&fw_task],
                &code_scope,
                &code_touched,
                &label_b,
                &cfg,
            )
            .await
            .unwrap();
        assert!(matches!(
            out_subset_1,
            VerifyStackOutcome::Passed { ref checks, .. } if checks == std::slice::from_ref(&label_a)
        ));
        assert_eq!(fs::read_to_string(&cmd_log).unwrap().lines().collect::<Vec<_>>(), vec!["a"]);

        let out_subset_2 = ops
            .verify_merged_stack_except(
                &prep,
                &[&fw_task],
                &code_scope,
                &code_touched,
                &label_b,
                &cfg,
            )
            .await
            .unwrap();
        assert!(matches!(
            out_subset_2,
            VerifyStackOutcome::Passed { ref checks, .. } if checks == std::slice::from_ref(&label_a)
        ));
        assert_eq!(
            fs::read_to_string(&cmd_log).unwrap().lines().collect::<Vec<_>>(),
            vec!["a"],
            "identical except(label_b) suite must hit its own subset proof receipt"
        );

        let out_full = ops
            .verify_merged_stack(&prep, &[&fw_task], &code_scope, &code_touched, &cfg)
            .await
            .unwrap();
        assert!(matches!(out_full, VerifyStackOutcome::Passed { ref checks, .. } if checks.len() == 2));
        let mut ran_after_full: Vec<String> = fs::read_to_string(&cmd_log)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        ran_after_full.sort();
        assert_eq!(
            ran_after_full,
            vec!["a", "a", "b"],
            "full verify suite must miss the subset proof receipt and run both gates"
        );

        // 7f. Sole active gate skipped returns `Passed { checks: [] }` with zero subprocess spawns.
        cfg.landing.pre_submit_verify_cmds = vec![vec![cmd_a.display().to_string()]];
        fs::write(&cmd_log, "").unwrap();
        let out_sole = ops
            .verify_merged_stack_except(
                &prep,
                &[&fw_task],
                &code_scope,
                &code_touched,
                &label_a,
                &cfg,
            )
            .await
            .unwrap();
        match out_sole {
            VerifyStackOutcome::Passed { checks, .. } => assert!(checks.is_empty()),
            other => panic!("expected Passed with empty checks on sole-gate skip, got {other:?}"),
        }
        assert!(
            fs::read_to_string(&cmd_log).unwrap().trim().is_empty(),
            "sole-gate skip must spawn 0 subprocesses"
        );
    }
}

#[test]
fn transient_error_classifier_and_scope_disjoint_batch_selection() {
    // Strictly transient / stale-base errors qualify.
    for msg in [
        "failed to run 'check': Text file busy (os error 26)",
        "exec failed: ETXTBSY",
        "Resource temporarily unavailable (os error 11)",
        "fork failed: EAGAIN",
        "fatal: Unable to create '.git/index.lock': File exists.",
        "could not acquire lock on target dir",
        "connection reset by peer",
    ] {
        assert!(is_transient_infra_error(msg), "expected transient: {msg}");
        assert!(is_retryable_transient_error(msg), "expected retryable: {msg}");
    }
    for msg in [
        "Error: The working copy is stale (run `jj workspace update-stale`)",
        "rebase aborted: stale base revision",
        "rejected: non-fast-forward",
        "branch is out of date with head",
    ] {
        assert!(is_stale_base_error(msg), "expected stale-base: {msg}");
        assert!(is_retryable_transient_error(msg), "expected retryable: {msg}");
    }
    // Real compile, clippy, test, merge-conflict, and already-retried errors fail closed.
    for msg in [
        "test result: FAILED. 0 passed; 1 failed (text file busy)",
        "error[E0308]: mismatched types; connection reset by peer",
        "error: could not compile `pkg` (stale base)",
        "error: this expression borrows needlessly [clippy::needless_borrow]",
        "CONFLICT (content): Merge conflict in src/lib.rs (stale base)",
        "<<<<<<< HEAD\nfoo",
        "transient full-stack flake",
        "seeagain token",
        "Text file busy [transient retry 1/1 failed]",
    ] {
        assert!(!is_retryable_transient_error(msg), "must fail closed: {msg}");
    }

    let make = |id: &str, prio: i64, scopes: &[&str]| -> Node {
        let mut n = candidate(id, scopes, &[], &[]).task;
        n.body["priority"] = json!(prio);
        n
    };
    let ids = |v: Vec<Node>| v.into_iter().map(|n| n.id).collect::<Vec<_>>();

    // Same-priority tier prefers disjoint candidates first, then fills overlapping in FIFO order.
    let same = vec![
        make("a", 1, &["packages/x/a.rs"]),
        make("b", 1, &["packages/x/a.rs"]),
        make("c", 1, &["packages/y/c.rs"]),
    ];
    assert_eq!(ids(select_scope_disjoint_batch(same.clone(), Some(2))), vec!["a", "c"]);
    assert_eq!(ids(select_scope_disjoint_batch(same, None)), vec!["a", "c", "b"]);

    // Strictly preserves priority tiers (no P1 jumping ahead of overlapping P0).
    let mixed = vec![
        make("p0-a", 0, &["packages/x/a.rs"]),
        make("p0-b", 0, &["packages/x/a.rs"]),
        make("p1-c", 1, &["packages/y/c.rs"]),
    ];
    assert_eq!(ids(select_scope_disjoint_batch(mixed, Some(2))), vec!["p0-a", "p0-b"]);

    // All-unscoped preserves exact FIFO order.
    let unscoped = vec![make("u1", 2, &[]), make("u2", 2, &[]), make("u3", 2, &[])];
    assert_eq!(ids(select_scope_disjoint_batch(unscoped, Some(2))), vec!["u1", "u2"]);
}

#[tokio::test]
async fn three_task_disjoint_batch_peels_only_failing_middle_and_submits_siblings() {
    struct FailMiddleOps {
        ws: PathBuf,
        active: std::sync::Mutex<Vec<String>>,
    }
    impl IntegrationWorkspaceOps for FailMiddleOps {
        fn reset_and_prepare<'a>(
            &'a self,
            base_rev: Option<u64>,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<IntegrationPrepReceipt, String>> {
            Box::pin(async move {
                self.active.lock().unwrap().clear();
                Ok(IntegrationPrepReceipt {
                    workspace_root: self.ws.clone(),
                    base_rev: Some(base_rev.unwrap_or(500)),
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
            _prep: &'a IntegrationPrepReceipt,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<StackCandidateOutcome, String>> {
            Box::pin(async move {
                self.active.lock().unwrap().push(task.id.clone());
                Ok(StackCandidateOutcome::Merged {
                    rev_id: task.id.clone(),
                    changed_files: extract_task_scopes(task),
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
            Box::pin(async move {
                let ids: Vec<String> = stacked.iter().map(|n| n.id.clone()).collect();
                assert_eq!(*self.active.lock().unwrap(), ids);
                if ids.iter().any(|id| id == "t-b") {
                    return Ok(VerifyStackOutcome::Failed {
                        failing_check: "rust#0".into(),
                        error: "test result: FAILED. 0 passed; 1 failed".into(),
                    });
                }
                Ok(VerifyStackOutcome::Passed {
                    checks: vec!["rust#0".into()],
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
                    head_rev: base_rev.unwrap_or(500),
                })
            })
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&ws).unwrap();
    let mut cfg = shell_train_cfg(&ws, &repo);
    cfg.landing.verify_timeout_secs = Some(10);
    cfg.landing.submit_timeout_secs = 10;

    let store = in_memory_store();
    seed_approved_task(&store, "t-a", "packages/a/src/lib.rs", "701");
    seed_approved_task(&store, "t-b", "packages/b/src/lib.rs", "702");
    seed_approved_task(&store, "t-c", "packages/c/src/lib.rs", "703");
    let train = new_test_train(store.clone(), cfg).with_integration_ops(Arc::new(FailMiddleOps {
        ws,
        active: std::sync::Mutex::new(Vec::new()),
    }));
    let rep = train.run_submit_once().await.unwrap();
    let submitted: BTreeSet<(String, u64)> = rep.submitted.into_iter().collect();
    assert_eq!(
        submitted,
        BTreeSet::from([("t-a".to_string(), 701), ("t-c".to_string(), 703)])
    );
    assert_eq!(rep.conflicts, vec!["t-b"]);
    assert!(store.node_get("t-b").unwrap().unwrap().has_tag("status:in_progress"));
}

#[tokio::test]
async fn transient_and_stale_base_errors_retry_once_and_real_failures_peel_immediately() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct RetryOps {
        ws: PathBuf,
        rev: std::sync::Mutex<u64>,
        stack_fails: std::sync::Mutex<Vec<String>>,
        verify_fails: std::sync::Mutex<Vec<String>>,
        rebase_fails: std::sync::Mutex<Vec<String>>,
        stack_calls: AtomicUsize,
        verify_calls: AtomicUsize,
        rebase_calls: AtomicUsize,
        reset_calls: AtomicUsize,
    }
    impl RetryOps {
        fn new(ws: PathBuf) -> Self {
            Self {
                ws,
                rev: std::sync::Mutex::new(100),
                stack_fails: std::sync::Mutex::new(Vec::new()),
                verify_fails: std::sync::Mutex::new(Vec::new()),
                rebase_fails: std::sync::Mutex::new(Vec::new()),
                stack_calls: AtomicUsize::new(0),
                verify_calls: AtomicUsize::new(0),
                rebase_calls: AtomicUsize::new(0),
                reset_calls: AtomicUsize::new(0),
            }
        }
    }
    impl IntegrationWorkspaceOps for RetryOps {
        fn reset_and_prepare<'a>(
            &'a self,
            base_rev: Option<u64>,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<IntegrationPrepReceipt, String>> {
            Box::pin(async move {
                self.reset_calls.fetch_add(1, Ordering::SeqCst);
                let mut r = self.rev.lock().unwrap();
                if let Some(req) = base_rev {
                    *r = (*r).max(req);
                }
                Ok(IntegrationPrepReceipt {
                    workspace_root: self.ws.clone(),
                    base_rev: Some(*r),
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
            _prep: &'a IntegrationPrepReceipt,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<StackCandidateOutcome, String>> {
            Box::pin(async move {
                self.stack_calls.fetch_add(1, Ordering::SeqCst);
                let next = {
                    let mut q = self.stack_fails.lock().unwrap();
                    (!q.is_empty()).then(|| q.remove(0))
                };
                if let Some(error) = next {
                    return Ok(StackCandidateOutcome::Conflict {
                        conflict_files: vec!["packages/a/src/lib.rs".into()],
                        error,
                    });
                }
                Ok(StackCandidateOutcome::Merged {
                    rev_id: task.id.clone(),
                    changed_files: vec!["packages/a/src/lib.rs".into()],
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
            Box::pin(async move {
                if stacked.is_empty() {
                    return Ok(VerifyStackOutcome::Passed {
                        checks: vec!["rust#0".into()],
                        duration_ms: 1,
                    });
                }
                self.verify_calls.fetch_add(1, Ordering::SeqCst);
                let next = {
                    let mut q = self.verify_fails.lock().unwrap();
                    (!q.is_empty()).then(|| q.remove(0))
                };
                if let Some(error) = next {
                    return Ok(VerifyStackOutcome::Failed {
                        failing_check: "rust#0".into(),
                        error,
                    });
                }
                Ok(VerifyStackOutcome::Passed {
                    checks: vec!["rust#0".into()],
                    duration_ms: 1,
                })
            })
        }
        fn check_head_and_rebase<'a>(
            &'a self,
            base_rev: Option<u64>,
            stacked: &'a [&'a Node],
            _touched: &'a [String],
            _prep: &'a IntegrationPrepReceipt,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<HeadRebaseOutcome, String>> {
            Box::pin(async move {
                self.rebase_calls.fetch_add(1, Ordering::SeqCst);
                let next = {
                    let mut q = self.rebase_fails.lock().unwrap();
                    (!q.is_empty()).then(|| q.remove(0))
                };
                if let Some(error) = next {
                    return Ok(HeadRebaseOutcome::Conflict {
                        head_rev: 105,
                        conflicting_task_ids: stacked.iter().map(|t| t.id.clone()).collect(),
                        conflict_files: vec!["packages/a/src/lib.rs".into()],
                        error,
                    });
                }
                Ok(HeadRebaseOutcome::FastForward {
                    head_rev: base_rev.unwrap_or(100),
                })
            })
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&ws).unwrap();
    let mut cfg = shell_train_cfg(&ws, &repo);
    cfg.landing.verify_timeout_secs = Some(10);
    cfg.landing.submit_timeout_secs = 10;

    // 1. Stale-base stack conflict retries once after clean reset and submits with 0 peels.
    let s1 = in_memory_store();
    seed_approved_task(&s1, "t-1", "packages/a/src/lib.rs", "801");
    let o1 = Arc::new(RetryOps::new(ws.clone()));
    *o1.stack_fails.lock().unwrap() = vec!["The working copy is stale".into()];
    let r1 = new_test_train(s1, cfg.clone())
        .with_integration_ops(o1.clone())
        .run_submit_once()
        .await
        .unwrap();
    assert_eq!(r1.submitted, vec![("t-1".into(), 801)]);
    assert!(r1.conflicts.is_empty());
    assert_eq!(o1.stack_calls.load(Ordering::SeqCst), 2);
    assert_eq!(o1.reset_calls.load(Ordering::SeqCst), 2);

    // 2. Persistent stale-base stack conflict retries strictly once, then peels with diagnostics.
    let s2 = in_memory_store();
    seed_approved_task(&s2, "t-2", "packages/a/src/lib.rs", "802");
    let o2 = Arc::new(RetryOps::new(ws.clone()));
    *o2.stack_fails.lock().unwrap() = vec![
        "stale base attempt 1".into(),
        "stale base attempt 2 detail".into(),
        "should never run".into(),
    ];
    let r2 = new_test_train(s2.clone(), cfg.clone())
        .with_integration_ops(o2.clone())
        .run_submit_once()
        .await
        .unwrap();
    assert_eq!(r2.conflicts, vec!["t-2"]);
    assert_eq!(o2.stack_calls.load(Ordering::SeqCst), 2);
    let err2 = s2.node_get("t-2").unwrap().unwrap().body["last_submit_error"]
        .as_str()
        .unwrap_or("")
        .to_string();
    assert!(err2.contains("stale base attempt 2 detail"), "{err2}");
    assert!(err2.contains(TRANSIENT_RETRY_EXHAUSTED_NOTE), "{err2}");

    // 3. Real merge conflict and real clippy failure get 0 retries and peel immediately.
    let s3 = in_memory_store();
    seed_approved_task(&s3, "t-3", "packages/a/src/lib.rs", "803");
    let o3 = Arc::new(RetryOps::new(ws.clone()));
    *o3.stack_fails.lock().unwrap() =
        vec!["CONFLICT (content): Merge conflict in packages/a/src/lib.rs".into()];
    let r3 = new_test_train(s3, cfg.clone())
        .with_integration_ops(o3.clone())
        .run_submit_once()
        .await
        .unwrap();
    assert_eq!(r3.conflicts, vec!["t-3"]);
    assert_eq!(o3.stack_calls.load(Ordering::SeqCst), 1);

    let s4 = in_memory_store();
    seed_approved_task(&s4, "t-4", "packages/a/src/lib.rs", "804");
    let o4 = Arc::new(RetryOps::new(ws.clone()));
    *o4.verify_fails.lock().unwrap() = vec!["error: clippy::needless_borrow".into()];
    let r4 = new_test_train(s4, cfg.clone())
        .with_integration_ops(o4.clone())
        .run_submit_once()
        .await
        .unwrap();
    assert_eq!(r4.conflicts, vec!["t-4"]);
    assert_eq!(o4.verify_calls.load(Ordering::SeqCst), 1);

    // 4. Transient ETXTBSY verify failure retries once and submits; persistent peels after 1 retry.
    let s5 = in_memory_store();
    seed_approved_task(&s5, "t-5", "packages/a/src/lib.rs", "805");
    let o5 = Arc::new(RetryOps::new(ws.clone()));
    *o5.verify_fails.lock().unwrap() = vec!["Text file busy (os error 26)".into()];
    let r5 = new_test_train(s5, cfg.clone())
        .with_integration_ops(o5.clone())
        .run_submit_once()
        .await
        .unwrap();
    assert_eq!(r5.submitted, vec![("t-5".into(), 805)]);
    assert_eq!(o5.verify_calls.load(Ordering::SeqCst), 2);

    // 5. Stale-base @HEAD rebase conflict rebuilds, re-verifies, and submits; persistent peels.
    let s6 = in_memory_store();
    seed_approved_task(&s6, "t-6", "packages/a/src/lib.rs", "806");
    let o6 = Arc::new(RetryOps::new(ws.clone()));
    *o6.rebase_fails.lock().unwrap() = vec!["stale base against head".into()];
    let r6 = new_test_train(s6, cfg.clone())
        .with_integration_ops(o6.clone())
        .run_submit_once()
        .await
        .unwrap();
    assert_eq!(r6.submitted, vec![("t-6".into(), 806)]);
    assert_eq!(o6.rebase_calls.load(Ordering::SeqCst), 2);
    assert_eq!(o6.verify_calls.load(Ordering::SeqCst), 2, "must re-verify after rebuild");

    let s7 = in_memory_store();
    seed_approved_task(&s7, "t-7", "packages/a/src/lib.rs", "807");
    let o7 = Arc::new(RetryOps::new(ws.clone()));
    *o7.rebase_fails.lock().unwrap() = vec![
        "stale base 1".into(),
        "stale base 2 persistent".into(),
        "never".into(),
    ];
    let r7 = new_test_train(s7.clone(), cfg.clone())
        .with_integration_ops(o7.clone())
        .run_submit_once()
        .await
        .unwrap();
    assert_eq!(r7.conflicts, vec!["t-7"]);
    assert_eq!(o7.rebase_calls.load(Ordering::SeqCst), 2);
    let err7 = s7.node_get("t-7").unwrap().unwrap().body["last_submit_error"]
        .as_str()
        .unwrap_or("")
        .to_string();
    assert!(err7.contains("stale base 2 persistent"), "{err7}");
    assert!(err7.contains(TRANSIENT_RETRY_EXHAUSTED_NOTE), "{err7}");

    // 6. ShellIntegrationWorkspaceOps retries a single ETXTBSY gate once in place without
    //    cancelling its healthy sibling gate, and annotates persistent failure (no double-retry).
    let flaky_count = tmp.path().join("flaky.count");
    let sibling_count = tmp.path().join("sibling.count");
    let flaky = tmp.path().join("flaky.sh");
    let sibling = tmp.path().join("sibling.sh");
    write_exec_script(
        &flaky,
        &format!(
            "#!/bin/sh\necho x >> '{}'\nn=$(wc -l < '{}')\nif [ \"$n\" -eq 1 ]; then echo 'Text file busy (os error 26)' >&2; exit 1; fi\nexit 0\n",
            flaky_count.display(),
            flaky_count.display()
        ),
    );
    write_exec_script(
        &sibling,
        &format!("#!/bin/sh\nsleep 0.1\necho ok >> '{}'\nexit 0\n", sibling_count.display()),
    );
    let mut scfg = cfg.clone();
    scfg.landing.pre_submit_verify_cmds = vec![
        vec![flaky.display().to_string()],
        vec![sibling.display().to_string()],
    ];
    let s8 = in_memory_store();
    seed_approved_task(&s8, "t-8", "packages/a/src/lib.rs", "808");
    let r8 = new_test_train(s8, scfg).run_submit_once().await.unwrap();
    assert_eq!(r8.submitted, vec![("t-8".into(), 808)]);
    assert_eq!(fs::read_to_string(&flaky_count).unwrap().lines().count(), 2);
    assert_eq!(fs::read_to_string(&sibling_count).unwrap().lines().count(), 1);

    let persist_count = tmp.path().join("persist.count");
    let persist = tmp.path().join("persist.sh");
    write_exec_script(
        &persist,
        &format!(
            "#!/bin/sh\nif [ -z \"$FLYWHEEL_BATCH_TASKS\" ]; then exit 0; fi\necho x >> '{}'\necho 'Text file busy (os error 26)' >&2\nexit 1\n",
            persist_count.display()
        ),
    );
    let mut pcfg = cfg;
    pcfg.landing.pre_submit_verify_cmds = vec![vec![persist.display().to_string()]];
    let s9 = in_memory_store();
    seed_approved_task(&s9, "t-9", "packages/a/src/lib.rs", "809");
    let r9 = new_test_train(s9, pcfg).run_submit_once().await.unwrap();
    assert_eq!(r9.conflicts, vec!["t-9"]);
    assert_eq!(
        fs::read_to_string(&persist_count).unwrap().lines().count(),
        2,
        "shell retry + coordinator must not double-retry a persistent transient failure"
    );
}

#[tokio::test]
async fn bisect_skips_doc_free_prefix_and_handles_already_submitted_prefix_and_advanced_skip() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    // 1. `doc_hygiene` bisection skips resetting/stacking a doc-free prefix `[t-code]`.
    struct DocOnlyOps {
        ws: PathBuf,
        resets: AtomicUsize,
        only_calls: AtomicUsize,
    }
    impl IntegrationWorkspaceOps for DocOnlyOps {
        fn reset_and_prepare<'a>(
            &'a self,
            base_rev: Option<u64>,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<IntegrationPrepReceipt, String>> {
            Box::pin(async move {
                self.resets.fetch_add(1, Ordering::SeqCst);
                Ok(IntegrationPrepReceipt {
                    workspace_root: self.ws.clone(),
                    base_rev: Some(base_rev.unwrap_or(300)),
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
            _prep: &'a IntegrationPrepReceipt,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<StackCandidateOutcome, String>> {
            Box::pin(async move {
                Ok(StackCandidateOutcome::Merged {
                    rev_id: task.id.clone(),
                    changed_files: extract_task_scopes(task),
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
            Box::pin(async move {
                if stacked.iter().any(|n| n.id == "t-doc") {
                    return Ok(VerifyStackOutcome::Failed {
                        failing_check: CHECK_DOC_HYGIENE.into(),
                        error: "broken doc link".into(),
                    });
                }
                Ok(VerifyStackOutcome::Passed {
                    checks: vec!["ok".into()],
                    duration_ms: 1,
                })
            })
        }
        fn verify_stack_check<'a>(
            &'a self,
            prep: &'a IntegrationPrepReceipt,
            stacked: &'a [&'a Node],
            scope: &'a PreSubmitCheckScope,
            touched: &'a [String],
            _check: &'a str,
            cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<VerifyStackOutcome, String>> {
            self.only_calls.fetch_add(1, Ordering::SeqCst);
            self.verify_merged_stack(prep, stacked, scope, touched, cfg)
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
                    head_rev: base_rev.unwrap_or(300),
                })
            })
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&ws).unwrap();
    let mut cfg = shell_train_cfg(&ws, &repo);
    cfg.landing.verify_timeout_secs = Some(10);
    cfg.landing.submit_timeout_secs = 10;

    let s1 = in_memory_store();
    seed_approved_task(&s1, "t-code", "packages/a/src/lib.rs", "901");
    seed_approved_task(&s1, "t-doc", "specs/guide.md", "902");
    let doc_ops = Arc::new(DocOnlyOps {
        ws: ws.clone(),
        resets: AtomicUsize::new(0),
        only_calls: AtomicUsize::new(0),
    });
    let r1 = new_test_train(s1, cfg.clone())
        .with_integration_ops(doc_ops.clone())
        .run_submit_once()
        .await
        .unwrap();
    assert_eq!(r1.submitted, vec![("t-code".into(), 901)]);
    assert_eq!(r1.conflicts, vec!["t-doc"]);
    assert_eq!(doc_ops.only_calls.load(Ordering::SeqCst), 0);
    assert_eq!(doc_ops.resets.load(Ordering::SeqCst), 2, "initial assemble + post-peel rebuild only");

    // 2. Single-task BaselineAdvanced skips re-running the just-passed check via `Except`.
    struct AdvancedSkipOps {
        ws: PathBuf,
        rev: std::sync::Mutex<u64>,
        skipped: std::sync::Mutex<Vec<String>>,
    }
    impl IntegrationWorkspaceOps for AdvancedSkipOps {
        fn reset_and_prepare<'a>(
            &'a self,
            _base_rev: Option<u64>,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<IntegrationPrepReceipt, String>> {
            Box::pin(async move {
                let mut r = self.rev.lock().unwrap();
                *r += 1;
                Ok(IntegrationPrepReceipt {
                    workspace_root: self.ws.clone(),
                    base_rev: Some(*r),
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
            _prep: &'a IntegrationPrepReceipt,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<StackCandidateOutcome, String>> {
            Box::pin(async move {
                Ok(StackCandidateOutcome::Merged {
                    rev_id: task.id.clone(),
                    changed_files: extract_task_scopes(task),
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
                if prep.base_rev == Some(401) && !stacked.is_empty() {
                    return Ok(VerifyStackOutcome::Failed {
                        failing_check: "rust#0".into(),
                        error: "test result: FAILED on 401".into(),
                    });
                }
                Ok(VerifyStackOutcome::Passed {
                    checks: vec!["rust#0".into(), "doctor#1".into()],
                    duration_ms: 1,
                })
            })
        }
        fn verify_merged_stack_except<'a>(
            &'a self,
            _prep: &'a IntegrationPrepReceipt,
            _stacked: &'a [&'a Node],
            _scope: &'a PreSubmitCheckScope,
            _touched: &'a [String],
            skip_check: &'a str,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<VerifyStackOutcome, String>> {
            Box::pin(async move {
                self.skipped.lock().unwrap().push(skip_check.to_string());
                Ok(VerifyStackOutcome::Passed {
                    checks: vec!["doctor#1".into()],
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
                    head_rev: base_rev.unwrap_or(401),
                })
            })
        }
    }

    let s2 = in_memory_store();
    seed_approved_task(&s2, "t-adv", "packages/a/src/lib.rs", "903");
    let adv_ops = Arc::new(AdvancedSkipOps {
        ws: ws.clone(),
        rev: std::sync::Mutex::new(400),
        skipped: std::sync::Mutex::new(Vec::new()),
    });
    let r2 = new_test_train(s2, cfg.clone())
        .with_integration_ops(adv_ops.clone())
        .run_submit_once()
        .await
        .unwrap();
    assert_eq!(r2.submitted, vec![("t-adv".into(), 903)]);
    assert_eq!(*adv_ops.skipped.lock().unwrap(), vec!["rust#0"]);

    // 3. `AlreadySubmitted`-only bisection prefix terminates cleanly without looping.
    struct AlreadySubPrefixOps {
        ws: PathBuf,
        resets: AtomicUsize,
    }
    impl IntegrationWorkspaceOps for AlreadySubPrefixOps {
        fn reset_and_prepare<'a>(
            &'a self,
            _base_rev: Option<u64>,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<IntegrationPrepReceipt, String>> {
            Box::pin(async move {
                self.resets.fetch_add(1, Ordering::SeqCst);
                Ok(IntegrationPrepReceipt {
                    workspace_root: self.ws.clone(),
                    base_rev: Some(500),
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
            _prep: &'a IntegrationPrepReceipt,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<StackCandidateOutcome, String>> {
            Box::pin(async move {
                if task.id == "t-a" && self.resets.load(Ordering::SeqCst) >= 2 {
                    return Ok(StackCandidateOutcome::AlreadySubmitted {
                        submitted_cl: 904,
                        receipt: json!({ "submitted_cl": 904 }),
                    });
                }
                Ok(StackCandidateOutcome::Merged {
                    rev_id: task.id.clone(),
                    changed_files: extract_task_scopes(task),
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
            Box::pin(async move {
                if stacked.iter().any(|n| n.id == "t-b") {
                    return Ok(VerifyStackOutcome::Failed {
                        failing_check: "rust#0".into(),
                        error: "test result: FAILED".into(),
                    });
                }
                Ok(VerifyStackOutcome::Passed {
                    checks: vec!["rust#0".into()],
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
                    head_rev: base_rev.unwrap_or(500),
                })
            })
        }
    }

    let s3 = in_memory_store();
    seed_approved_task(&s3, "t-a", "packages/a/src/lib.rs", "904");
    seed_approved_task(&s3, "t-b", "packages/b/src/lib.rs", "905");
    let as_ops = Arc::new(AlreadySubPrefixOps {
        ws,
        resets: AtomicUsize::new(0),
    });
    let r3 = new_test_train(s3, cfg)
        .with_integration_ops(as_ops.clone())
        .run_submit_once()
        .await
        .unwrap();
    assert_eq!(r3.submitted, vec![("t-a".into(), 904)]);
    assert_eq!(r3.conflicts, vec!["t-b"]);
    assert_eq!(as_ops.resets.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn fast_path_disjoint_direct_submit_skips_verify_and_falls_back_fail_closed() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    struct ScriptedFastPathOps {
        ws: PathBuf,
        head_rev: u64,
        diff_range_result: Mutex<Option<Vec<String>>>,
        rebase_outcome: Mutex<Option<HeadRebaseOutcome>>,
        verify_calls: AtomicUsize,
        stack_changed: Mutex<Vec<String>>,
    }

    impl IntegrationWorkspaceOps for ScriptedFastPathOps {
        fn reset_and_prepare<'a>(
            &'a self,
            min_rev: Option<u64>,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<IntegrationPrepReceipt, String>> {
            Box::pin(async move {
                Ok(IntegrationPrepReceipt {
                    workspace_root: self.ws.clone(),
                    base_rev: Some(min_rev.unwrap_or(self.head_rev).max(self.head_rev)),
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
            _prep: &'a IntegrationPrepReceipt,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<StackCandidateOutcome, String>> {
            Box::pin(async move {
                let changed = {
                    let custom = self.stack_changed.lock().unwrap();
                    if custom.is_empty() {
                        extract_task_scopes(task)
                    } else {
                        custom.clone()
                    }
                };
                Ok(StackCandidateOutcome::Merged {
                    rev_id: task.id.clone(),
                    changed_files: changed,
                })
            })
        }
        fn diff_rev_range<'a>(
            &'a self,
            _from_rev: u64,
            _to_rev: u64,
            _prep: &'a IntegrationPrepReceipt,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<Option<Vec<String>>, String>> {
            Box::pin(async move { Ok(self.diff_range_result.lock().unwrap().clone()) })
        }
        fn verify_merged_stack<'a>(
            &'a self,
            _prep: &'a IntegrationPrepReceipt,
            _stacked: &'a [&'a Node],
            _scope: &'a PreSubmitCheckScope,
            _touched: &'a [String],
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<VerifyStackOutcome, String>> {
            Box::pin(async move {
                self.verify_calls.fetch_add(1, Ordering::SeqCst);
                Ok(VerifyStackOutcome::Passed {
                    checks: vec!["rust#0".into()],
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
                if let Some(ov) = self.rebase_outcome.lock().unwrap().clone() {
                    return Ok(ov);
                }
                Ok(HeadRebaseOutcome::FastForward {
                    head_rev: base_rev.unwrap_or(self.head_rev),
                })
            })
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().to_path_buf();
    let cfg = FlywheelConfig {
        enabled: true,
        scope_channels: vec!["imp::flywheel".into()],
        landing: crate::config::LandingConfig {
            submit_cmd: Some(vec!["echo".into()]),
            merge_train_enabled: true,
            integration_prepare_cmd: Some(vec!["echo".into()]),
            integration_stack_cmd: Some(vec!["echo".into()]),
            integration_rebase_cmd: Some(vec!["echo".into()]),
            pre_submit_verify_cmds: vec![vec!["echo".into()]],
            ..Default::default()
        },
        ..Default::default()
    };

    let valid_sha = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    let seed_receipt_task = |store: &Store, id: &str, scope: &str, pending_cl: &str, receipt: Value, extra: Value| {
        let mut body = json!({
            "status": "approved",
            "priority": 1,
            "pending_cl": pending_cl,
            "pending_change": pending_cl,
            "file_scopes": [scope],
            "verified_receipt": receipt,
        });
        if let (Some(b), Some(e)) = (body.as_object_mut(), extra.as_object()) {
            for (k, v) in e {
                b.insert(k.clone(), v.clone());
            }
        }
        store
            .commit_as(
                &Caller::new("lead"),
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.to_string()),
                    tags: vec![
                        "task".into(),
                        "status:approved".into(),
                        "channel:imp::flywheel".into(),
                    ],
                    owner: "agent:lead".into(),
                    body,
                }],
            )
            .unwrap();
    };

    // 1. Happy path: fresh valid receipt + disjoint diff_rev_range => fast-path skips verify.
    let s_ok = in_memory_store();
    let now_ok = s_ok.now_ms();
    seed_receipt_task(
        &s_ok,
        "t-fast-1",
        "packages/a/src/lib.rs",
        "1001",
        json!({
            "passed": true,
            "verified_receipt_sha": valid_sha,
            "base_rev": 495,
            "verified_at_ms": now_ok - 60_000,
            "pending_change": "1001",
            "changed_files": ["packages/a/src/lib.rs"],
        }),
        json!({}),
    );
    let ops_ok = Arc::new(ScriptedFastPathOps {
        ws: ws.clone(),
        head_rev: 500,
        diff_range_result: Mutex::new(Some(vec!["packages/z/src/other.rs".into()])),
        rebase_outcome: Mutex::new(None),
        verify_calls: AtomicUsize::new(0),
        stack_changed: Mutex::new(vec![]),
    });
    let r_ok = new_test_train(s_ok.clone(), cfg.clone())
        .with_integration_ops(ops_ok.clone())
        .run_submit_once()
        .await
        .unwrap();
    assert_eq!(r_ok.submitted, vec![("t-fast-1".into(), 1001)]);
    assert_eq!(
        ops_ok.verify_calls.load(Ordering::SeqCst),
        0,
        "fast-path must skip verify_merged_stack"
    );
    let node_ok = s_ok.node_get("t-fast-1").unwrap().unwrap();
    assert_eq!(node_ok.body.get("submitted").and_then(Value::as_bool), Some(true));
    assert_eq!(node_ok.body.get("submitted_cl").and_then(Value::as_u64), Some(1001));
    let query_kind_events = |store: &Store, kind: &str| {
        store
            .events_query(impromptu_store::EventQuery {
                since_seq: 0,
                any_of: vec![impromptu_store::EventFilter {
                    kinds: vec![kind.to_string()],
                    ..Default::default()
                }],
                limit: Some(50),
                ..Default::default()
            })
            .unwrap()
    };
    let events_ok = query_kind_events(&s_ok, EVENT_BATCH_FAST_PATH_SUBMITTED);
    assert_eq!(events_ok.len(), 1);
    let verified_ok = query_kind_events(&s_ok, EVENT_BATCH_VERIFIED);
    assert_eq!(verified_ok[0].payload["fast_path"], json!(true));

    // 2. Fallback matrix: every fail-closed condition runs verify_merged_stack and emits fallback.
    type FallbackCase = (
        &'static str,
        &'static str,
        Value,
        Value,
        Option<Vec<String>>,
        Option<HeadRebaseOutcome>,
    );
    let mut cases: Vec<FallbackCase> = vec![
        (
            "expired",
            "packages/a/src/lib.rs",
            json!({
                "passed": true,
                "verified_receipt_sha": valid_sha,
                "base_rev": 495,
                "verified_at_ms": now_ok - FAST_PATH_RECEIPT_MAX_AGE_MS - 1_000,
                "changed_files": ["packages/a/src/lib.rs"],
            }),
            json!({}),
            Some(vec![]),
            None,
        ),
        (
            "older_than_edit",
            "packages/a/src/lib.rs",
            json!({
                "passed": true,
                "verified_receipt_sha": valid_sha,
                "base_rev": 495,
                "verified_at_ms": now_ok - 60_000,
                "changed_files": ["packages/a/src/lib.rs"],
            }),
            json!({ "last_edit_at_ms": now_ok - 10_000 }),
            Some(vec![]),
            None,
        ),
        (
            "head_range_shared_boundary",
            "packages/a/src/lib.rs",
            json!({
                "passed": true,
                "verified_receipt_sha": valid_sha,
                "base_rev": 495,
                "verified_at_ms": now_ok - 30_000,
                "changed_files": ["packages/a/src/lib.rs"],
            }),
            json!({}),
            Some(vec!["Cargo.toml".into()]),
            None,
        ),
        (
            "head_range_overlap",
            "packages/a/src/lib.rs",
            json!({
                "passed": true,
                "verified_receipt_sha": valid_sha,
                "base_rev": 495,
                "verified_at_ms": now_ok - 30_000,
                "changed_files": ["packages/a/src/lib.rs"],
            }),
            json!({}),
            Some(vec!["packages/a/src/lib.rs".into()]),
            None,
        ),
        (
            "diff_rev_range_none",
            "packages/a/src/lib.rs",
            json!({
                "passed": true,
                "verified_receipt_sha": valid_sha,
                "base_rev": 495,
                "verified_at_ms": now_ok - 30_000,
                "changed_files": ["packages/a/src/lib.rs"],
            }),
            json!({}),
            None,
            None,
        ),
        (
            "cl_shared_boundary",
            "state/store/src/lib.rs",
            json!({
                "passed": true,
                "verified_receipt_sha": valid_sha,
                "base_rev": 495,
                "verified_at_ms": now_ok - 30_000,
                "changed_files": ["state/store/src/lib.rs"],
            }),
            json!({}),
            Some(vec![]),
            None,
        ),
        (
            "multi_approval",
            "packages/a/src/lib.rs",
            json!({
                "passed": true,
                "verified_receipt_sha": valid_sha,
                "base_rev": 495,
                "verified_at_ms": now_ok - 30_000,
                "changed_files": ["packages/a/src/lib.rs"],
            }),
            json!({ "required_approvals": 2 }),
            Some(vec![]),
            None,
        ),
        (
            "rebase_head_shared_boundary",
            "packages/a/src/lib.rs",
            json!({
                "passed": true,
                "verified_receipt_sha": valid_sha,
                "base_rev": 495,
                "verified_at_ms": now_ok - 30_000,
                "changed_files": ["packages/a/src/lib.rs"],
            }),
            json!({}),
            Some(vec![]),
            Some(HeadRebaseOutcome::RebasedCleanNoOverlap {
                head_rev: 505,
                external_files: vec!["core/src/lib.rs".into()],
            }),
        ),
        (
            "missing_receipt_snapshot_hash",
            "packages/a/src/lib.rs",
            json!({
                "passed": true,
                "verified_receipt_sha": valid_sha,
                "base_rev": 495,
                "verified_at_ms": now_ok - 30_000,
                "changed_files": ["packages/a/src/lib.rs"],
            }),
            json!({ "snapshot_hash": "deadbeef" }),
            Some(vec![]),
            None,
        ),
        (
            "build_file_boundary",
            "packages/a/BUILD",
            json!({
                "passed": true,
                "verified_receipt_sha": valid_sha,
                "base_rev": 495,
                "verified_at_ms": now_ok - 30_000,
                "changed_files": ["packages/a/BUILD"],
            }),
            json!({}),
            Some(vec![]),
            None,
        ),
    ];

    for (idx, (label, scope, receipt, extra, diff_res, rebase_ov)) in cases.drain(..).enumerate() {
        let s = in_memory_store();
        let cl = format!("{}", 2000 + idx);
        let id = format!("t-fb-{label}");
        seed_receipt_task(&s, &id, scope, &cl, receipt, extra);
        let ops = Arc::new(ScriptedFastPathOps {
            ws: ws.clone(),
            head_rev: 500,
            diff_range_result: Mutex::new(diff_res),
            rebase_outcome: Mutex::new(rebase_ov),
            verify_calls: AtomicUsize::new(0),
            stack_changed: Mutex::new(vec![]),
        });
        let rep = new_test_train(s.clone(), cfg.clone())
            .with_integration_ops(ops.clone())
            .run_submit_once()
            .await
            .unwrap();
        assert_eq!(rep.submitted.len(), 1, "case={label}");
        assert!(
            ops.verify_calls.load(Ordering::SeqCst) > 0,
            "case={label} must fall back to verify_merged_stack"
        );
        let fb_events = query_kind_events(&s, EVENT_BATCH_FAST_PATH_FALLBACK);
        assert_eq!(fb_events.len(), 1, "case={label} must emit fallback event");
    }

    // 3. Batch isolation & wake_submit_lane: fast-path candidate + unreceipted candidate at same
    //    priority keep fast-path batch isolated and trigger immediate wake when remaining > 0.
    let s_mix = in_memory_store();
    let now_mix = s_mix.now_ms();
    seed_receipt_task(
        &s_mix,
        "t-mix-fast",
        "packages/a/src/lib.rs",
        "3001",
        json!({
            "passed": true,
            "verified_receipt_sha": valid_sha,
            "base_rev": 495,
            "verified_at_ms": now_mix - 30_000,
            "changed_files": ["packages/a/src/lib.rs"],
        }),
        json!({}),
    );
    s_mix
        .commit_as(
            &Caller::new("lead"),
            &[],
            &[CommitOp::PutNode {
                id: Some("t-mix-slow".into()),
                tags: vec![
                    "task".into(),
                    "status:approved".into(),
                    "channel:imp::flywheel".into(),
                ],
                owner: "agent:lead".into(),
                body: json!({
                    "status": "approved",
                    "priority": 1,
                    "pending_cl": "3002",
                    "pending_change": "3002",
                    "file_scopes": ["packages/b/src/lib.rs"],
                }),
            }],
        )
        .unwrap();

    let ops_mix = Arc::new(ScriptedFastPathOps {
        ws: ws.clone(),
        head_rev: 500,
        diff_range_result: Mutex::new(Some(vec![])),
        rebase_outcome: Mutex::new(None),
        verify_calls: AtomicUsize::new(0),
        stack_changed: Mutex::new(vec![]),
    });
    let train_mix = new_test_train(s_mix.clone(), cfg.clone()).with_integration_ops(ops_mix.clone());
    let wake_handle = train_mix.submit_wake_handle();
    let notified = wake_handle.notified();
    tokio::pin!(notified);
    let rep1 = train_mix.run_submit_once().await.unwrap();
    let mix_fb = query_kind_events(&s_mix, EVENT_BATCH_FAST_PATH_FALLBACK);
    assert_eq!(rep1.submitted, vec![("t-mix-fast".into(), 3001)]);
    assert_eq!(
        ops_mix.verify_calls.load(Ordering::SeqCst),
        0,
        "batch 1 must run fast-path alone without t-mix-slow (fb={mix_fb:?})"
    );
    tokio::time::timeout(std::time::Duration::from_millis(200), &mut notified)
        .await
        .expect("remaining_ready_after_pick > 0 must fire submit_wake immediately");
    let rep2 = train_mix.run_submit_once().await.unwrap();
    assert_eq!(rep2.submitted, vec![("t-mix-slow".into(), 3002)]);
    assert_eq!(ops_mix.verify_calls.load(Ordering::SeqCst), 1);

    // 4. `status:submitted` tasks are loaded for promotion, skipped by submit, and closed cleanly.
    s_mix
        .commit_as(
            &Caller::new("lead"),
            &[],
            &[CommitOp::PutNode {
                id: Some("t-sub-state".into()),
                tags: vec![
                    "task".into(),
                    "status:submitted".into(),
                    "channel:imp::flywheel".into(),
                ],
                owner: "agent:lead".into(),
                body: json!({
                    "status": "submitted",
                    "priority": 1,
                    "pending_cl": "3003",
                    "submitted_cl": 3003,
                    "submitted": true,
                    "file_scopes": ["packages/c/src/lib.rs"],
                }),
            }],
        )
        .unwrap();
    let loaded = train_mix.load_approved_flywheel_tasks(&cfg).unwrap();
    assert!(loaded.iter().any(|n| n.id == "t-sub-state"));
    let rep3 = train_mix.run_submit_once().await.unwrap();
    assert!(rep3.submitted.is_empty());
    let close_res = train_mix
        .close_task_promoted(
            &s_mix.node_get("t-sub-state").unwrap().unwrap(),
            510,
            crate::promote_train::BatchTier::Binary,
            &json!({ "ok": true }),
        )
        .unwrap();
    assert!(close_res);
    let closed = s_mix.node_get("t-sub-state").unwrap().unwrap();
    assert!(closed.has_tag("status:done"));
    assert!(!closed.has_tag("status:submitted"));
    assert_eq!(closed.body.get("promoted").and_then(Value::as_bool), Some(true));

    // 5. Two disjoint-file fast-path candidates in the SAME crate fall back to full verify.
    let s_same = in_memory_store();
    let now_same = s_same.now_ms();
    for (id, file, cl) in [
        ("t-sc-1", "packages/a/src/f1.rs", "4001"),
        ("t-sc-2", "packages/a/src/f2.rs", "4002"),
    ] {
        seed_receipt_task(
            &s_same,
            id,
            file,
            cl,
            json!({
                "passed": true,
                "verified_receipt_sha": valid_sha,
                "base_rev": 495,
                "verified_at_ms": now_same - 30_000,
                "changed_files": [file],
            }),
            json!({}),
        );
    }
    let ops_same = Arc::new(ScriptedFastPathOps {
        ws,
        head_rev: 500,
        diff_range_result: Mutex::new(Some(vec![])),
        rebase_outcome: Mutex::new(None),
        verify_calls: AtomicUsize::new(0),
        stack_changed: Mutex::new(vec![]),
    });
    let rep_same = new_test_train(s_same.clone(), cfg)
        .with_integration_ops(ops_same.clone())
        .run_submit_once()
        .await
        .unwrap();
    assert_eq!(rep_same.submitted.len(), 2);
    assert!(
        ops_same.verify_calls.load(Ordering::SeqCst) > 0,
        "two fast-path CLs in the same crate must fall back to full verify"
    );
    let fb_same = query_kind_events(&s_same, EVENT_BATCH_FAST_PATH_FALLBACK);
    assert_eq!(fb_same.len(), 1);
    assert_eq!(fb_same[0].payload["reason"], json!("stacked_candidates_same_crate"));
}

#[test]
fn fast_path_crate_bucket_uses_generic_plugin_roots_longest_prefix() {
    let roots = vec!["packages".to_string(), "vendor/plugins/".to_string()];
    assert_eq!(
        fast_path_crate_bucket("vendor/plugins/a/src/lib.rs", &roots),
        "vendor/plugins/a"
    );
    assert_eq!(
        fast_path_crate_bucket("vendor/plugins/b/src/lib.rs", &roots),
        "vendor/plugins/b"
    );
    assert_eq!(
        fast_path_crate_bucket("vendor/plugins/a/src/f1.rs", &roots),
        fast_path_crate_bucket("vendor/plugins/a/src/f2.rs", &roots)
    );
    assert_eq!(
        fast_path_crate_bucket("vendor/deploy/src/lib.rs", &roots),
        "vendor"
    );
    assert_eq!(
        fast_path_crate_bucket("vendor/agent/src/lib.rs", &roots),
        "vendor"
    );
    assert_eq!(
        fast_path_crate_bucket("packages/alpha/src/lib.rs", &roots),
        "packages/alpha"
    );

    // Empty plugin_roots defaults to ["plugins"].
    let empty_roots: Vec<String> = Vec::new();
    assert_eq!(
        fast_path_crate_bucket("packages/alpha/src/lib.rs", &empty_roots),
        "packages/alpha"
    );
    assert_eq!(
        fast_path_crate_bucket("vendor/plugins/a/src/lib.rs", &empty_roots),
        "vendor"
    );

    // Longest-prefix match wins regardless of order, and never matches partial segment prefixes.
    let nested_roots = vec!["ext".to_string(), "ext/plugins".to_string()];
    assert_eq!(
        fast_path_crate_bucket("ext/plugins/a/src/lib.rs", &nested_roots),
        "ext/plugins/a"
    );
    assert_eq!(
        fast_path_crate_bucket("ext/plugins/b/src/lib.rs", &nested_roots),
        "ext/plugins/b"
    );
    assert_eq!(
        fast_path_crate_bucket("ext/plugins_extra/src/lib.rs", &nested_roots),
        "ext/plugins_extra"
    );

    let only_ext_plugins = vec!["./ext/plugins/".to_string()];
    assert_eq!(
        fast_path_crate_bucket("ext/plugins/a/src/lib.rs", &only_ext_plugins),
        "ext/plugins/a"
    );
    assert_eq!(
        fast_path_crate_bucket("ext/plugins_extra/src/lib.rs", &only_ext_plugins),
        "ext"
    );
}

#[test]
fn fast_path_shared_boundary_precision_positive_and_negative() {
    let scope_repos: Vec<String> = Vec::new();
    for path in [
        "imp/src/lib.rs",
        "clients/web/core/state.ts",
        "agent/profiles/lead/AGENT.md",
        "packages/turn/src/lib.rs",
        "packages/models/src/lib.rs",
        "agent/src/lib.rs",
        "defs.bzl",
        "vendor/packaging.bzl",
        "plugin.toml",
        "packages/a/plugin.toml",
        "src/config.rs",
        "packages/a/src/config.rs",
        "src/config/sub.rs",
        "packages/a/src/config/sub.rs",
    ] {
        assert!(
            is_fast_path_shared_boundary_path(path, &scope_repos),
            "expected shared boundary for {path}"
        );
    }

    for path in [
        "packages/a/src/lib.rs",
        "packages/a/tests/config.rs",
        "packages/a/src/config_helper.rs",
        "packages/z/src/other.rs",
        "imports/foo.rs",
        "packages/agents_extra/src/lib.rs",
    ] {
        assert!(
            !is_fast_path_shared_boundary_path(path, &scope_repos),
            "expected fast-path eligible for {path}"
        );
    }

    // Prefixed scope_repos paths normalize before boundary evaluation.
    let prefixed_repos = vec!["repo/impromptu".to_string()];
    assert!(is_fast_path_shared_boundary_path(
        "repo/impromptu/imp/src/lib.rs",
        &prefixed_repos
    ));
    assert!(is_fast_path_shared_boundary_path(
        "repo/impromptu/packages/a/src/config/sub.rs",
        &prefixed_repos
    ));
    assert!(!is_fast_path_shared_boundary_path(
        "repo/impromptu/packages/a/src/lib.rs",
        &prefixed_repos
    ));
}

#[tokio::test]
async fn fast_path_single_cl_head_range_rebase_precedence_and_scope_repo_bucketing() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    struct ScriptedFastPathOps {
        ws: PathBuf,
        head_rev: u64,
        diff_range_result: Mutex<Option<Vec<String>>>,
        rebase_outcome: Mutex<Option<HeadRebaseOutcome>>,
        verify_calls: AtomicUsize,
    }

    impl IntegrationWorkspaceOps for ScriptedFastPathOps {
        fn reset_and_prepare<'a>(
            &'a self,
            min_rev: Option<u64>,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<IntegrationPrepReceipt, String>> {
            Box::pin(async move {
                Ok(IntegrationPrepReceipt {
                    workspace_root: self.ws.clone(),
                    base_rev: Some(min_rev.unwrap_or(self.head_rev).max(self.head_rev)),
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
            _prep: &'a IntegrationPrepReceipt,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<StackCandidateOutcome, String>> {
            Box::pin(async move {
                Ok(StackCandidateOutcome::Merged {
                    rev_id: task.id.clone(),
                    changed_files: extract_task_scopes(task),
                })
            })
        }
        fn diff_rev_range<'a>(
            &'a self,
            _from_rev: u64,
            _to_rev: u64,
            _prep: &'a IntegrationPrepReceipt,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<Option<Vec<String>>, String>> {
            Box::pin(async move { Ok(self.diff_range_result.lock().unwrap().clone()) })
        }
        fn verify_merged_stack<'a>(
            &'a self,
            _prep: &'a IntegrationPrepReceipt,
            _stacked: &'a [&'a Node],
            _scope: &'a PreSubmitCheckScope,
            _touched: &'a [String],
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<VerifyStackOutcome, String>> {
            Box::pin(async move {
                self.verify_calls.fetch_add(1, Ordering::SeqCst);
                Ok(VerifyStackOutcome::Passed {
                    checks: vec!["rust#0".into()],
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
                if let Some(ov) = self.rebase_outcome.lock().unwrap().clone() {
                    return Ok(ov);
                }
                Ok(HeadRebaseOutcome::FastForward {
                    head_rev: base_rev.unwrap_or(self.head_rev),
                })
            })
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().to_path_buf();
    let valid_sha = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    let base_cfg = |scope_repos: Vec<String>, plugin_roots: Vec<String>| FlywheelConfig {
        enabled: true,
        scope_channels: vec!["imp::flywheel".into()],
        scope_repos,
        promotion: crate::config::PromotionConfig {
            plugin_roots,
            ..Default::default()
        },
        landing: crate::config::LandingConfig {
            submit_cmd: Some(vec!["echo".into()]),
            merge_train_enabled: true,
            integration_prepare_cmd: Some(vec!["echo".into()]),
            integration_stack_cmd: Some(vec!["echo".into()]),
            integration_rebase_cmd: Some(vec!["echo".into()]),
            pre_submit_verify_cmds: vec![vec!["echo".into()]],
            ..Default::default()
        },
        ..Default::default()
    };

    let seed_task = |store: &Store, id: &str, scope: &str, cl: &str| {
        let now_ms = store.now_ms();
        store
            .commit_as(
                &Caller::new("lead"),
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.to_string()),
                    tags: vec![
                        "task".into(),
                        "status:approved".into(),
                        "channel:imp::flywheel".into(),
                    ],
                    owner: "agent:lead".into(),
                    body: json!({
                        "status": "approved",
                        "priority": 1,
                        "pending_cl": cl,
                        "pending_change": cl,
                        "file_scopes": [scope],
                        "verified_receipt": {
                            "passed": true,
                            "verified_receipt_sha": valid_sha,
                            "base_rev": 495,
                            "verified_at_ms": now_ms - 30_000,
                            "changed_files": [scope],
                        },
                    }),
                }],
            )
            .unwrap();
    };

    let fallback_reasons = |store: &Store| -> Vec<String> {
        store
            .events_query(impromptu_store::EventQuery {
                since_seq: 0,
                any_of: vec![impromptu_store::EventFilter {
                    kinds: vec![EVENT_BATCH_FAST_PATH_FALLBACK.to_string()],
                    ..Default::default()
                }],
                limit: Some(20),
                ..Default::default()
            })
            .unwrap()
            .into_iter()
            .filter_map(|ev| ev.payload["reason"].as_str().map(str::to_string))
            .collect()
    };

    let default_cfg = base_cfg(vec![], vec!["packages".into()]);

    struct SingleClCase {
        label: &'static str,
        ext_files: Vec<String>,
        rebase_ov: Option<HeadRebaseOutcome>,
        expected_reason: Option<&'static str>,
    }

    // Single-CL norm_ext precedence: exact overlap -> same crate -> disjoint eligible.
    let single_cl_cases = vec![
        SingleClCase {
            label: "norm_ext_overlap",
            ext_files: vec!["packages/a/src/f1.rs".into()],
            rebase_ov: None,
            expected_reason: Some("head_range_overlap"),
        },
        SingleClCase {
            label: "norm_ext_same_crate",
            ext_files: vec!["packages/a/src/f2.rs".into()],
            rebase_ov: None,
            expected_reason: Some("head_range_same_crate"),
        },
        SingleClCase {
            label: "norm_ext_disjoint_ok",
            ext_files: vec!["packages/z/src/other.rs".into()],
            rebase_ov: None,
            expected_reason: None,
        },
        SingleClCase {
            label: "rebase_shared_boundary",
            ext_files: vec![],
            rebase_ov: Some(HeadRebaseOutcome::RebasedCleanNoOverlap {
                head_rev: 505,
                external_files: vec!["core/src/lib.rs".into()],
            }),
            expected_reason: Some("rebase_head_shared_boundary"),
        },
        SingleClCase {
            label: "rebase_missing_ext",
            ext_files: vec![],
            rebase_ov: Some(HeadRebaseOutcome::RebasedCleanNoOverlap {
                head_rev: 505,
                external_files: vec![],
            }),
            expected_reason: Some("rebase_missing_external_files"),
        },
        SingleClCase {
            label: "rebase_same_crate",
            ext_files: vec![],
            rebase_ov: Some(HeadRebaseOutcome::RebasedCleanNoOverlap {
                head_rev: 505,
                external_files: vec!["packages/a/src/f2.rs".into()],
            }),
            expected_reason: Some("rebase_head_same_crate"),
        },
        SingleClCase {
            label: "rebase_disjoint_ok",
            ext_files: vec![],
            rebase_ov: Some(HeadRebaseOutcome::RebasedCleanNoOverlap {
                head_rev: 505,
                external_files: vec!["packages/z/src/other.rs".into()],
            }),
            expected_reason: None,
        },
    ];

    for (
        idx,
        SingleClCase {
            label,
            ext_files,
            rebase_ov,
            expected_reason,
        },
    ) in single_cl_cases.into_iter().enumerate()
    {
        let store = in_memory_store();
        let cl = format!("{}", 6100 + idx);
        seed_task(&store, &format!("t-{label}"), "packages/a/src/f1.rs", &cl);
        let ops = Arc::new(ScriptedFastPathOps {
            ws: ws.clone(),
            head_rev: 500,
            diff_range_result: Mutex::new(Some(ext_files)),
            rebase_outcome: Mutex::new(rebase_ov),
            verify_calls: AtomicUsize::new(0),
        });
        let rep = new_test_train(store.clone(), default_cfg.clone())
            .with_integration_ops(ops.clone())
            .run_submit_once()
            .await
            .unwrap();
        assert_eq!(rep.submitted.len(), 1, "case={label}");
        let reasons = fallback_reasons(&store);
        match expected_reason {
            Some(reason) => {
                assert!(
                    ops.verify_calls.load(Ordering::SeqCst) > 0,
                    "case={label} must run verify_merged_stack"
                );
                assert_eq!(reasons, vec![reason.to_string()], "case={label}");
            }
            None => {
                assert_eq!(
                    ops.verify_calls.load(Ordering::SeqCst),
                    0,
                    "case={label} must remain fast-path eligible (reasons={reasons:?})"
                );
                assert!(reasons.is_empty(), "case={label}");
            }
        }
    }

    // Rebase normalization with `scope_repos`: prefixed stacked file matches unprefixed rebase file
    // (and unprefixed stacked file matches prefixed rebase file).
    let repo_cfg = base_cfg(
        vec!["repo/impromptu".into()],
        vec!["packages".into(), "vendor/plugins/".into()],
    );
    for (idx, (label, stacked_path, rebase_ext)) in [
        (
            "prefixed_stack_unprefixed_rebase",
            "repo/impromptu/vendor/plugins/a/src/f1.rs",
            "vendor/plugins/a/src/f2.rs",
        ),
        (
            "unprefixed_stack_prefixed_rebase",
            "vendor/plugins/a/src/f1.rs",
            "repo/impromptu/vendor/plugins/a/src/f2.rs",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let store = in_memory_store();
        seed_task(&store, &format!("t-norm-{label}"), stacked_path, &format!("{}", 6200 + idx));
        let ops = Arc::new(ScriptedFastPathOps {
            ws: ws.clone(),
            head_rev: 500,
            diff_range_result: Mutex::new(Some(vec![])),
            rebase_outcome: Mutex::new(Some(HeadRebaseOutcome::RebasedCleanNoOverlap {
                head_rev: 505,
                external_files: vec![rebase_ext.into()],
            })),
            verify_calls: AtomicUsize::new(0),
        });
        let rep = new_test_train(store.clone(), repo_cfg.clone())
            .with_integration_ops(ops.clone())
            .run_submit_once()
            .await
            .unwrap();
        assert_eq!(rep.submitted.len(), 1, "case={label}");
        assert!(
            ops.verify_calls.load(Ordering::SeqCst) > 0,
            "case={label} must fall back after scope_repos normalization"
        );
        assert_eq!(
            fallback_reasons(&store),
            vec!["rebase_head_same_crate".to_string()],
            "case={label}"
        );
    }

    // Distinct plugin crates under configured `vendor/plugins/` stay eligible when stacked together.
    let store_distinct = in_memory_store();
    seed_task(
        &store_distinct,
        "t-vp-a",
        "vendor/plugins/a/src/lib.rs",
        "6301",
    );
    seed_task(
        &store_distinct,
        "t-vp-b",
        "vendor/plugins/b/src/lib.rs",
        "6302",
    );
    let ops_distinct = Arc::new(ScriptedFastPathOps {
        ws: ws.clone(),
        head_rev: 500,
        diff_range_result: Mutex::new(Some(vec![])),
        rebase_outcome: Mutex::new(None),
        verify_calls: AtomicUsize::new(0),
    });
    let rep_distinct = new_test_train(store_distinct.clone(), repo_cfg.clone())
        .with_integration_ops(ops_distinct.clone())
        .run_submit_once()
        .await
        .unwrap();
    assert_eq!(rep_distinct.submitted.len(), 2);
    assert_eq!(
        ops_distinct.verify_calls.load(Ordering::SeqCst),
        0,
        "distinct crates under configured plugin_roots must stay fast-path eligible"
    );

    // Non-plugin subdirs under `vendor/` share conservative bucket `vendor` and fall back.
    let store_vendor_shared = in_memory_store();
    seed_task(
        &store_vendor_shared,
        "t-v-deploy",
        "vendor/deploy/src/lib.rs",
        "6303",
    );
    seed_task(
        &store_vendor_shared,
        "t-v-agent",
        "vendor/agent/src/lib.rs",
        "6304",
    );
    let ops_vendor_shared = Arc::new(ScriptedFastPathOps {
        ws,
        head_rev: 500,
        diff_range_result: Mutex::new(Some(vec![])),
        rebase_outcome: Mutex::new(None),
        verify_calls: AtomicUsize::new(0),
    });
    let rep_vendor_shared = new_test_train(store_vendor_shared.clone(), repo_cfg)
        .with_integration_ops(ops_vendor_shared.clone())
        .run_submit_once()
        .await
        .unwrap();
    assert_eq!(rep_vendor_shared.submitted.len(), 2);
    assert!(
        ops_vendor_shared.verify_calls.load(Ordering::SeqCst) > 0,
        "non-plugin subdirs under vendor/ must share bucket and fall back"
    );
    assert_eq!(
        fallback_reasons(&store_vendor_shared),
        vec!["stacked_candidates_same_crate".to_string()]
    );
}

#[tokio::test]
async fn select_fast_path_or_batch_isolates_head_prio_preeligible_candidates() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    let valid_sha = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let now_ms = 1_700_000_030_000_i64;
    let cfg = FlywheelConfig {
        enabled: true,
        scope_channels: vec!["imp::flywheel".into()],
        promotion: crate::config::PromotionConfig {
            plugin_roots: vec!["packages".into()],
            ..Default::default()
        },
        landing: crate::config::LandingConfig {
            submit_cmd: Some(vec!["echo".into()]),
            merge_train_enabled: true,
            integration_prepare_cmd: Some(vec!["echo".into()]),
            integration_stack_cmd: Some(vec!["echo".into()]),
            integration_rebase_cmd: Some(vec!["echo".into()]),
            pre_submit_verify_cmds: vec![vec!["echo".into()]],
            ..Default::default()
        },
        ..Default::default()
    };

    let mk_node = |id: &str, prio: i64, scope: &str, cl: &str, receipt: Option<Value>| {
        let mut body = json!({
            "status": "approved",
            "priority": prio,
            "pending_cl": cl,
            "pending_change": cl,
            "file_scopes": [scope],
        });
        if let Some(r) = receipt {
            body.as_object_mut()
                .unwrap()
                .insert("verified_receipt".into(), r);
        }
        Node {
            id: id.into(),
            tags: vec![
                "task".into(),
                "status:approved".into(),
                "channel:imp::flywheel".into(),
            ],
            owner: "agent:lead".into(),
            body,
            version: 1,
            updated_at: now_ms,
            deleted: false,
        }
    };
    let valid_receipt = |scope: &str| {
        json!({
            "passed": true,
            "verified_receipt_sha": valid_sha,
            "base_rev": 495,
            "verified_at_ms": now_ms - 30_000,
            "changed_files": [scope],
        })
    };
    let ids = |nodes: Vec<Node>| -> Vec<String> { nodes.into_iter().map(|n| n.id).collect() };

    // Empty input returns [].
    assert!(select_fast_path_or_batch(Vec::new(), Some(4), now_ms, &cfg).is_empty());

    // [P1-no-receipt, P1-fast-a, P1-fast-b, P2-fast] selects [P1-fast-a, P1-fast-b].
    let mixed = vec![
        mk_node("p1-slow", 1, "packages/a/src/lib.rs", "7001", None),
        mk_node(
            "p1-fast-a",
            1,
            "packages/b/src/lib.rs",
            "7002",
            Some(valid_receipt("packages/b/src/lib.rs")),
        ),
        mk_node(
            "p1-fast-b",
            1,
            "packages/c/src/lib.rs",
            "7003",
            Some(valid_receipt("packages/c/src/lib.rs")),
        ),
        mk_node(
            "p2-fast",
            2,
            "packages/d/src/lib.rs",
            "7004",
            Some(valid_receipt("packages/d/src/lib.rs")),
        ),
    ];
    assert_eq!(
        ids(select_fast_path_or_batch(mixed.clone(), None, now_ms, &cfg)),
        vec!["p1-fast-a", "p1-fast-b"]
    );
    assert_eq!(
        ids(select_fast_path_or_batch(mixed, Some(1), now_ms, &cfg)),
        vec!["p1-fast-a"]
    );

    // Scope disjointness and relative order preserved among isolated head_prio fast-path tasks.
    let overlap_mixed = vec![
        mk_node("p1-slow", 1, "packages/a/src/lib.rs", "7011", None),
        mk_node(
            "p1-fast-a",
            1,
            "packages/b/src/lib.rs",
            "7012",
            Some(valid_receipt("packages/b/src/lib.rs")),
        ),
        mk_node(
            "p1-fast-a-overlap",
            1,
            "packages/b/src/lib.rs",
            "7013",
            Some(valid_receipt("packages/b/src/lib.rs")),
        ),
        mk_node(
            "p1-fast-b",
            1,
            "packages/c/src/lib.rs",
            "7014",
            Some(valid_receipt("packages/c/src/lib.rs")),
        ),
    ];
    assert_eq!(
        ids(select_fast_path_or_batch(overlap_mixed, Some(2), now_ms, &cfg)),
        vec!["p1-fast-a", "p1-fast-b"]
    );

    // [P0-no-receipt, P1-fast] never jumps P1-fast ahead of P0-no-receipt.
    let higher_prio = vec![
        mk_node("p0-slow", 0, "packages/a/src/lib.rs", "7021", None),
        mk_node(
            "p1-fast",
            1,
            "packages/b/src/lib.rs",
            "7022",
            Some(valid_receipt("packages/b/src/lib.rs")),
        ),
    ];
    assert_eq!(
        ids(select_fast_path_or_batch(higher_prio.clone(), Some(1), now_ms, &cfg)),
        vec!["p0-slow"]
    );
    assert_eq!(
        ids(select_fast_path_or_batch(higher_prio, None, now_ms, &cfg)),
        vec!["p0-slow", "p1-fast"]
    );

    // [P1-no-receipt, P1-expired] falls back to normal select_scope_disjoint_batch.
    let expired_pair = vec![
        mk_node("p1-slow", 1, "packages/a/src/lib.rs", "7031", None),
        mk_node(
            "p1-expired",
            1,
            "packages/b/src/lib.rs",
            "7032",
            Some(json!({
                "passed": true,
                "verified_receipt_sha": valid_sha,
                "base_rev": 495,
                "verified_at_ms": now_ms - FAST_PATH_RECEIPT_MAX_AGE_MS - 1_000,
                "changed_files": ["packages/b/src/lib.rs"],
            })),
        ),
    ];
    assert_eq!(
        ids(select_fast_path_or_batch(expired_pair, None, now_ms, &cfg)),
        vec!["p1-slow", "p1-expired"]
    );

    // End-to-end: unreceipted head_prio candidate seeded first does not poison a same-priority
    // fast-path sibling; batch 1 submits the fast-path task with 0 verify calls and wakes lane.
    struct MixedFastPathOps {
        ws: PathBuf,
        verify_calls: AtomicUsize,
        diff_range_result: Mutex<Option<Vec<String>>>,
    }
    impl IntegrationWorkspaceOps for MixedFastPathOps {
        fn reset_and_prepare<'a>(
            &'a self,
            min_rev: Option<u64>,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<IntegrationPrepReceipt, String>> {
            Box::pin(async move {
                Ok(IntegrationPrepReceipt {
                    workspace_root: self.ws.clone(),
                    base_rev: Some(min_rev.unwrap_or(500).max(500)),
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
            _prep: &'a IntegrationPrepReceipt,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<StackCandidateOutcome, String>> {
            Box::pin(async move {
                Ok(StackCandidateOutcome::Merged {
                    rev_id: task.id.clone(),
                    changed_files: extract_task_scopes(task),
                })
            })
        }
        fn diff_rev_range<'a>(
            &'a self,
            _from_rev: u64,
            _to_rev: u64,
            _prep: &'a IntegrationPrepReceipt,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<Option<Vec<String>>, String>> {
            Box::pin(async move { Ok(self.diff_range_result.lock().unwrap().clone()) })
        }
        fn verify_merged_stack<'a>(
            &'a self,
            _prep: &'a IntegrationPrepReceipt,
            _stacked: &'a [&'a Node],
            _scope: &'a PreSubmitCheckScope,
            _touched: &'a [String],
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<VerifyStackOutcome, String>> {
            Box::pin(async move {
                self.verify_calls.fetch_add(1, Ordering::SeqCst);
                Ok(VerifyStackOutcome::Passed {
                    checks: vec!["rust#0".into()],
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
                    head_rev: base_rev.unwrap_or(500),
                })
            })
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let store = in_memory_store();
    let store_now = store.now_ms();
    store
        .commit_as(
            &Caller::new("lead"),
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("t-head-slow".into()),
                    tags: vec![
                        "task".into(),
                        "status:approved".into(),
                        "channel:imp::flywheel".into(),
                    ],
                    owner: "agent:lead".into(),
                    body: json!({
                        "status": "approved",
                        "priority": 1,
                        "pending_cl": "7101",
                        "pending_change": "7101",
                        "file_scopes": ["packages/a/src/lib.rs"],
                    }),
                },
                CommitOp::PutNode {
                    id: Some("t-second-fast".into()),
                    tags: vec![
                        "task".into(),
                        "status:approved".into(),
                        "channel:imp::flywheel".into(),
                    ],
                    owner: "agent:lead".into(),
                    body: json!({
                        "status": "approved",
                        "priority": 1,
                        "pending_cl": "7102",
                        "pending_change": "7102",
                        "file_scopes": ["packages/b/src/lib.rs"],
                        "verified_receipt": {
                            "passed": true,
                            "verified_receipt_sha": valid_sha,
                            "base_rev": 495,
                            "verified_at_ms": store_now - 30_000,
                            "changed_files": ["packages/b/src/lib.rs"],
                        },
                    }),
                },
            ],
        )
        .unwrap();
    let ops = Arc::new(MixedFastPathOps {
        ws: tmp.path().to_path_buf(),
        verify_calls: AtomicUsize::new(0),
        diff_range_result: Mutex::new(Some(vec![])),
    });
    let train = new_test_train(store.clone(), cfg).with_integration_ops(ops.clone());
    let wake = train.submit_wake_handle();
    let notified = wake.notified();
    tokio::pin!(notified);

    let rep1 = train.run_submit_once().await.unwrap();
    assert_eq!(rep1.submitted, vec![("t-second-fast".into(), 7102)]);
    assert_eq!(ops.verify_calls.load(Ordering::SeqCst), 0);
    tokio::time::timeout(std::time::Duration::from_millis(200), &mut notified)
        .await
        .expect("remaining unreceipted task must trigger submit_wake immediately");

    let rep2 = train.run_submit_once().await.unwrap();
    assert_eq!(rep2.submitted, vec![("t-head-slow".into(), 7101)]);
    assert_eq!(ops.verify_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn fast_path_cross_plugin_ui_budget_guard_stacked_range_and_rebase() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    struct ScriptedUiOps {
        ws: PathBuf,
        head_rev: u64,
        diff_range_result: Mutex<Option<Vec<String>>>,
        rebase_outcome: Mutex<Option<HeadRebaseOutcome>>,
        verify_calls: AtomicUsize,
    }
    impl IntegrationWorkspaceOps for ScriptedUiOps {
        fn reset_and_prepare<'a>(
            &'a self,
            min_rev: Option<u64>,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<IntegrationPrepReceipt, String>> {
            Box::pin(async move {
                Ok(IntegrationPrepReceipt {
                    workspace_root: self.ws.clone(),
                    base_rev: Some(min_rev.unwrap_or(self.head_rev).max(self.head_rev)),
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
            _prep: &'a IntegrationPrepReceipt,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<StackCandidateOutcome, String>> {
            Box::pin(async move {
                Ok(StackCandidateOutcome::Merged {
                    rev_id: task.id.clone(),
                    changed_files: extract_task_scopes(task),
                })
            })
        }
        fn diff_rev_range<'a>(
            &'a self,
            _from_rev: u64,
            _to_rev: u64,
            _prep: &'a IntegrationPrepReceipt,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<Option<Vec<String>>, String>> {
            Box::pin(async move { Ok(self.diff_range_result.lock().unwrap().clone()) })
        }
        fn verify_merged_stack<'a>(
            &'a self,
            _prep: &'a IntegrationPrepReceipt,
            _stacked: &'a [&'a Node],
            _scope: &'a PreSubmitCheckScope,
            _touched: &'a [String],
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<VerifyStackOutcome, String>> {
            Box::pin(async move {
                self.verify_calls.fetch_add(1, Ordering::SeqCst);
                Ok(VerifyStackOutcome::Passed {
                    checks: vec!["ui#0".into()],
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
                if let Some(ov) = self.rebase_outcome.lock().unwrap().clone() {
                    return Ok(ov);
                }
                Ok(HeadRebaseOutcome::FastForward {
                    head_rev: base_rev.unwrap_or(self.head_rev),
                })
            })
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().to_path_buf();
    let valid_sha = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    let mk_cfg = |plugin_roots: Vec<String>| FlywheelConfig {
        enabled: true,
        scope_channels: vec!["imp::flywheel".into()],
        promotion: crate::config::PromotionConfig {
            plugin_roots,
            ..Default::default()
        },
        landing: crate::config::LandingConfig {
            submit_cmd: Some(vec!["echo".into()]),
            merge_train_enabled: true,
            integration_prepare_cmd: Some(vec!["echo".into()]),
            integration_stack_cmd: Some(vec!["echo".into()]),
            integration_rebase_cmd: Some(vec!["echo".into()]),
            pre_submit_verify_cmds: vec![vec!["echo".into()]],
            ..Default::default()
        },
        ..Default::default()
    };

    let seed = |store: &Store, id: &str, scope: &str, cl: &str| {
        let now_ms = store.now_ms();
        store
            .commit_as(
                &Caller::new("lead"),
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.to_string()),
                    tags: vec![
                        "task".into(),
                        "status:approved".into(),
                        "channel:imp::flywheel".into(),
                    ],
                    owner: "agent:lead".into(),
                    body: json!({
                        "status": "approved",
                        "priority": 1,
                        "pending_cl": cl,
                        "pending_change": cl,
                        "file_scopes": [scope],
                        "verified_receipt": {
                            "passed": true,
                            "verified_receipt_sha": valid_sha,
                            "base_rev": 495,
                            "verified_at_ms": now_ms - 30_000,
                            "changed_files": [scope],
                        },
                    }),
                }],
            )
            .unwrap();
    };

    let fallback_reasons = |store: &Store| -> Vec<String> {
        store
            .events_query(impromptu_store::EventQuery {
                since_seq: 0,
                any_of: vec![impromptu_store::EventFilter {
                    kinds: vec![EVENT_BATCH_FAST_PATH_FALLBACK.to_string()],
                    ..Default::default()
                }],
                limit: Some(20),
                ..Default::default()
            })
            .unwrap()
            .into_iter()
            .filter_map(|ev| ev.payload["reason"].as_str().map(str::to_string))
            .collect()
    };

    let default_cfg = mk_cfg(vec!["packages".into()]);
    let custom_cfg = mk_cfg(vec!["packages".into()]);

    // Stacked cross-plugin UI changes (JS+JS, JS+CSS, custom plugin_roots) fail closed.
    for (idx, (label, cfg_ref, file_a, file_b, expected)) in [
        (
            "stacked_dist_js",
            &default_cfg,
            "packages/swarm/ui/dist/a.js",
            "packages/workbench/ui/dist/b.js",
            Some("stacked_candidates_shared_ui_budget"),
        ),
        (
            "stacked_direct_css",
            &default_cfg,
            "packages/swarm/ui/dist/a.js",
            "packages/workbench/ui/bottombar.css",
            Some("stacked_candidates_shared_ui_budget"),
        ),
        (
            "stacked_custom_root",
            &custom_cfg,
            "packages/foo/ui/dist/x.js",
            "packages/bar/ui/dist/y.js",
            Some("stacked_candidates_shared_ui_budget"),
        ),
        (
            "stacked_ui_plus_rust_eligible",
            &default_cfg,
            "packages/swarm/ui/dist/a.js",
            "packages/diff/src/lib.rs",
            None,
        ),
        (
            "stacked_ui_plus_ui_test_eligible",
            &default_cfg,
            "packages/swarm/ui/dist/a.js",
            "packages/workbench/ui/tests/foo.test.ts",
            None,
        ),
        (
            "stacked_ui_plus_ui_skill_eligible",
            &default_cfg,
            "packages/swarm/ui/dist/a.js",
            "packages/workbench/ui/skills/x/SKILL.md",
            None,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let store = in_memory_store();
        seed(&store, &format!("t-st-a-{idx}"), file_a, &format!("{}", 7200 + idx * 2));
        seed(&store, &format!("t-st-b-{idx}"), file_b, &format!("{}", 7201 + idx * 2));
        let ops = Arc::new(ScriptedUiOps {
            ws: ws.clone(),
            head_rev: 500,
            diff_range_result: Mutex::new(Some(vec![])),
            rebase_outcome: Mutex::new(None),
            verify_calls: AtomicUsize::new(0),
        });
        let rep = new_test_train(store.clone(), cfg_ref.clone())
            .with_integration_ops(ops.clone())
            .run_submit_once()
            .await
            .unwrap();
        assert_eq!(rep.submitted.len(), 2, "case={label}");
        let reasons = fallback_reasons(&store);
        match expected {
            Some(r) => {
                assert!(ops.verify_calls.load(Ordering::SeqCst) > 0, "case={label}");
                assert_eq!(reasons, vec![r.to_string()], "case={label}");
            }
            None => {
                assert_eq!(ops.verify_calls.load(Ordering::SeqCst), 0, "case={label} reasons={reasons:?}");
                assert!(reasons.is_empty(), "case={label}");
            }
        }
    }

    // Single-CL diff_rev_range and post-rebase external_files cross-plugin UI checks.
    struct UiCase {
        label: &'static str,
        use_custom: bool,
        cl_file: &'static str,
        ext_files: Vec<String>,
        rebase_ext: Option<Vec<String>>,
        expected: Option<&'static str>,
    }
    let cases = vec![
        UiCase {
            label: "range_cross_plugin_js",
            use_custom: false,
            cl_file: "packages/swarm/ui/dist/a.js",
            ext_files: vec!["packages/workbench/ui/dist/b.js".into()],
            rebase_ext: None,
            expected: Some("head_range_shared_ui_budget"),
        },
        UiCase {
            label: "range_cross_plugin_css",
            use_custom: false,
            cl_file: "packages/swarm/ui/dist/a.js",
            ext_files: vec!["packages/workbench/ui/bottombar.css".into()],
            rebase_ext: None,
            expected: Some("head_range_shared_ui_budget"),
        },
        UiCase {
            label: "rebase_cross_plugin_js",
            use_custom: false,
            cl_file: "packages/swarm/ui/dist/a.js",
            ext_files: vec![],
            rebase_ext: Some(vec!["packages/workbench/ui/dist/b.js".into()]),
            expected: Some("rebase_head_shared_ui_budget"),
        },
        UiCase {
            label: "rebase_cross_plugin_css",
            use_custom: false,
            cl_file: "packages/swarm/ui/dist/a.js",
            ext_files: vec![],
            rebase_ext: Some(vec!["packages/workbench/ui/bottombar.css".into()]),
            expected: Some("rebase_head_shared_ui_budget"),
        },
        UiCase {
            label: "range_rust_ext_eligible",
            use_custom: false,
            cl_file: "packages/swarm/ui/dist/a.js",
            ext_files: vec!["packages/diff/src/lib.rs".into()],
            rebase_ext: None,
            expected: None,
        },
        UiCase {
            label: "range_ui_test_ext_eligible",
            use_custom: false,
            cl_file: "packages/swarm/ui/dist/a.js",
            ext_files: vec!["packages/workbench/ui/tests/foo.test.ts".into()],
            rebase_ext: None,
            expected: None,
        },
        UiCase {
            label: "range_ui_skill_ext_eligible",
            use_custom: false,
            cl_file: "packages/swarm/ui/dist/a.js",
            ext_files: vec!["packages/workbench/ui/skills/x/SKILL.md".into()],
            rebase_ext: None,
            expected: None,
        },
        UiCase {
            label: "rebase_ui_test_ext_eligible",
            use_custom: false,
            cl_file: "packages/swarm/ui/dist/a.js",
            ext_files: vec![],
            rebase_ext: Some(vec!["packages/workbench/ui/tests/foo.test.ts".into()]),
            expected: None,
        },
        UiCase {
            label: "rebase_ui_skill_ext_eligible",
            use_custom: false,
            cl_file: "packages/swarm/ui/dist/a.js",
            ext_files: vec![],
            rebase_ext: Some(vec!["packages/workbench/ui/skills/x/SKILL.md".into()]),
            expected: None,
        },
        UiCase {
            label: "rust_cl_with_ui_ext_eligible",
            use_custom: false,
            cl_file: "packages/diff/src/lib.rs",
            ext_files: vec!["packages/workbench/ui/dist/b.js".into()],
            rebase_ext: None,
            expected: None,
        },
        UiCase {
            label: "rust_cl_with_ui_rebase_ext_eligible",
            use_custom: false,
            cl_file: "packages/diff/src/lib.rs",
            ext_files: vec![],
            rebase_ext: Some(vec!["packages/workbench/ui/dist/b.js".into()]),
            expected: None,
        },
        UiCase {
            label: "range_custom_root_cross_plugin",
            use_custom: true,
            cl_file: "packages/foo/ui/dist/x.js",
            ext_files: vec!["packages/bar/ui/dist/y.js".into()],
            rebase_ext: None,
            expected: Some("head_range_shared_ui_budget"),
        },
        UiCase {
            label: "rebase_custom_root_cross_plugin",
            use_custom: true,
            cl_file: "packages/foo/ui/dist/x.js",
            ext_files: vec![],
            rebase_ext: Some(vec!["packages/bar/ui/dist/y.js".into()]),
            expected: Some("rebase_head_shared_ui_budget"),
        },
        UiCase {
            label: "range_core_ui_still_shared_boundary",
            use_custom: false,
            cl_file: "packages/swarm/ui/dist/a.js",
            ext_files: vec!["clients/web/core/x.ts".into()],
            rebase_ext: None,
            expected: Some("head_range_shared_boundary"),
        },
    ];

    for (idx, case) in cases.into_iter().enumerate() {
        let store = in_memory_store();
        seed(
            &store,
            &format!("t-ui-{}", case.label),
            case.cl_file,
            &format!("{}", 7300 + idx),
        );
        let rebase_ov = case.rebase_ext.map(|external_files| {
            HeadRebaseOutcome::RebasedCleanNoOverlap {
                head_rev: 505,
                external_files,
            }
        });
        let ops = Arc::new(ScriptedUiOps {
            ws: ws.clone(),
            head_rev: 500,
            diff_range_result: Mutex::new(Some(case.ext_files)),
            rebase_outcome: Mutex::new(rebase_ov),
            verify_calls: AtomicUsize::new(0),
        });
        let cfg_ref = if case.use_custom {
            &custom_cfg
        } else {
            &default_cfg
        };
        let rep = new_test_train(store.clone(), cfg_ref.clone())
            .with_integration_ops(ops.clone())
            .run_submit_once()
            .await
            .unwrap();
        assert_eq!(rep.submitted.len(), 1, "case={}", case.label);
        let reasons = fallback_reasons(&store);
        match case.expected {
            Some(r) => {
                assert!(
                    ops.verify_calls.load(Ordering::SeqCst) > 0,
                    "case={} must run verify_merged_stack",
                    case.label
                );
                assert_eq!(reasons, vec![r.to_string()], "case={}", case.label);
            }
            None => {
                assert_eq!(
                    ops.verify_calls.load(Ordering::SeqCst),
                    0,
                    "case={} must stay fast-path eligible (reasons={reasons:?})",
                    case.label
                );
                assert!(reasons.is_empty(), "case={}", case.label);
            }
        }
    }
}

#[tokio::test]
async fn validate_worker_verify_receipt_timestamps_shadow_receipt_and_baseline_red() {
    let valid_sha = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let now_ms = 1_700_000_030_000_i64;
    let scope_repos: Vec<String> = Vec::new();

    let mk_task = |body: Value| Node {
        id: "t-ts".into(),
        tags: vec![
            "task".into(),
            "status:approved".into(),
            "channel:imp::flywheel".into(),
        ],
        owner: "agent:lead".into(),
        body,
        version: 1,
        updated_at: now_ms,
        deleted: false,
    };

    // Exact integral float <= 2^53 passes.
    let ok_task = mk_task(json!({
        "status": "approved",
        "pending_change": "7401",
        "verified_receipt": {
            "passed": true,
            "verified_receipt_sha": valid_sha,
            "base_rev": 495,
            "verified_at_ms": 1_700_000_000_000.0_f64,
            "changed_files": ["packages/a/src/lib.rs"],
        },
    }));
    let rec = validate_worker_verify_receipt(&ok_task, now_ms, &scope_repos)
        .expect("exact integral float verified_at_ms must pass");
    assert_eq!(rec.verified_at_ms, 1_700_000_000_000_i64);

    // Invalid verified_at_ms values fail closed with missing_receipt_verified_at.
    for (label, bad_ts) in [
        ("zero", json!(0)),
        ("negative", json!(-1)),
        ("fractional", json!(1_700_000_000_000.5_f64)),
        ("above_2_pow_53", json!(1e20_f64)),
        ("string", json!("1700000000000")),
    ] {
        let bad_task = mk_task(json!({
            "status": "approved",
            "pending_change": "7402",
            "verified_receipt": {
                "passed": true,
                "verified_receipt_sha": valid_sha,
                "base_rev": 495,
                "verified_at_ms": bad_ts,
                "changed_files": ["packages/a/src/lib.rs"],
            },
        }));
        assert_eq!(
            validate_worker_verify_receipt(&bad_task, now_ms, &scope_repos),
            Err("missing_receipt_verified_at"),
            "case={label}"
        );
    }

    // edit_ts as exact integral float newer than verified_at_ms fails with receipt_older_than_edit.
    let edited_body_task = mk_task(json!({
        "status": "approved",
        "pending_change": "7403",
        "last_edit_at_ms": 1_700_000_010_000.0_f64,
        "verified_receipt": {
            "passed": true,
            "verified_receipt_sha": valid_sha,
            "base_rev": 495,
            "verified_at_ms": 1_700_000_000_000.0_f64,
            "changed_files": ["packages/a/src/lib.rs"],
        },
    }));
    assert_eq!(
        validate_worker_verify_receipt(&edited_body_task, now_ms, &scope_repos),
        Err("receipt_older_than_edit")
    );
    let edited_receipt_task = mk_task(json!({
        "status": "approved",
        "pending_change": "7404",
        "verified_receipt": {
            "passed": true,
            "verified_receipt_sha": valid_sha,
            "base_rev": 495,
            "verified_at_ms": 1_700_000_000_000_i64,
            "edited_at_ms": 1_700_000_005_000.0_f64,
            "changed_files": ["packages/a/src/lib.rs"],
        },
    }));
    assert_eq!(
        validate_worker_verify_receipt(&edited_receipt_task, now_ms, &scope_repos),
        Err("receipt_older_than_edit")
    );

    // EC4: pending_change.verified_receipt only (no top-level body.verified_receipt) still fails.
    let shadow_receipt_task = mk_task(json!({
        "status": "approved",
        "pending_change": {
            "id": "7405",
            "verified_receipt": {
                "passed": true,
                "verified_receipt_sha": valid_sha,
                "base_rev": 495,
                "verified_at_ms": now_ms - 10_000,
                "changed_files": ["packages/a/src/lib.rs"],
            },
        },
    }));
    assert_eq!(
        validate_worker_verify_receipt(&shadow_receipt_task, now_ms, &scope_repos),
        Err("missing_verified_receipt")
    );

    // EC4: baseline_recovery and prior_baseline_red still return baseline_red_or_empty.
    let cfg = FlywheelConfig {
        enabled: true,
        scope_channels: vec!["imp::flywheel".into()],
        ..Default::default()
    };
    let store = in_memory_store();
    let train = new_test_train(store, cfg.clone());
    let mt = MergeTrainCoordinator::new(&train, Arc::new(ShellIntegrationWorkspaceOps));
    let prep = IntegrationPrepReceipt {
        workspace_root: PathBuf::new(),
        base_rev: Some(500),
    };
    let stacked = vec![StackedCandidate {
        task: ok_task,
        changed_files: vec!["packages/a/src/lib.rs".into()],
    }];

    let bctx_recovery = BatchRunCtx::new(1, Some(500), now_ms, None, None, true, &cfg);
    match mt.evaluate_fast_path(&bctx_recovery, &prep, &stacked).await {
        FastPathEval::Fallback { reason, has_receipt } => {
            assert_eq!(reason, "baseline_red_or_empty");
            assert!(has_receipt);
        }
        FastPathEval::Eligible { .. } => panic!("baseline_recovery must not fast-path"),
    }

    let diag = BaselineRedDiagnostic {
        batch_id: 1,
        base_rev: Some(500),
        failing_check: "rust#0".into(),
        error: "red".into(),
        deferred_task_ids: Vec::new(),
        detected_at_ms: now_ms - 5_000,
    };
    let bctx_prior_red = BatchRunCtx::new(2, Some(500), now_ms, None, Some(diag), false, &cfg);
    match mt.evaluate_fast_path(&bctx_prior_red, &prep, &stacked).await {
        FastPathEval::Fallback { reason, has_receipt } => {
            assert_eq!(reason, "baseline_red_or_empty");
            assert!(has_receipt);
        }
        FastPathEval::Eligible { .. } => panic!("prior_baseline_red must not fast-path"),
    }
}

#[test]
fn verify_phase_upper_bound_lease_watchdog_and_deadline_floor_invariants() {
    let mut cfg = FlywheelConfig::default();
    cfg.landing.verify_timeout_secs = Some(900);
    cfg.landing.submit_timeout_secs = 300;
    cfg.landing.max_batch_size = Some(6);

    assert_eq!(verify_phase_budget(&cfg), Duration::from_secs(1_800));
    let expected_floor_sum_s = verify_phase_budget(&cfg).as_secs() + 2 * 900;
    assert_eq!(
        verify_phase_upper_bound(&cfg),
        Duration::from_secs(expected_floor_sum_s)
    );
    assert!(
        active_prep_lease_ms(&cfg, PHASE_VERIFYING) > (expected_floor_sum_s * 1_000) as i64,
        "verifying lease must exceed verify_phase_budget + 2 * per_verify"
    );
    assert!(
        submit_step_watchdog_budget(&cfg) > Duration::from_secs(expected_floor_sum_s),
        "watchdog budget must exceed verify_phase_budget + 2 * per_verify"
    );
    assert_eq!(
        active_prep_idle_lease_ms(&cfg),
        ((900 + 300) * 1_000) as i64,
        "idle lease must stay verify_s + submit_s"
    );

    let mut fast_cfg = cfg.clone();
    fast_cfg.landing.verify_timeout_secs = Some(1);
    fast_cfg.landing.submit_timeout_secs = 1;
    assert_eq!(verify_phase_budget(&fast_cfg), Duration::from_secs(2));
    assert_eq!(verify_phase_upper_bound(&fast_cfg), Duration::from_secs(4));
    assert!(active_prep_lease_ms(&fast_cfg, PHASE_VERIFYING) > 4_000);
    assert!(submit_step_watchdog_budget(&fast_cfg) > Duration::from_secs(4));
    assert_eq!(active_prep_idle_lease_ms(&fast_cfg), 2_000);

    // Saturation check at u64::MAX must never overflow or panic.
    let mut max_cfg = cfg.clone();
    max_cfg.landing.verify_timeout_secs = Some(u64::MAX);
    max_cfg.landing.submit_timeout_secs = u64::MAX;
    assert_eq!(
        verify_phase_upper_bound(&max_cfg),
        Duration::from_secs(u64::MAX)
    );
    assert_eq!(active_prep_lease_ms(&max_cfg, PHASE_VERIFYING), i64::MAX);
    assert_eq!(
        submit_step_watchdog_budget(&max_cfg),
        Duration::from_secs(u64::MAX)
    );
    assert_eq!(active_prep_idle_lease_ms(&max_cfg), i64::MAX);

    // `ensure_min_verify_remaining` no-shrink and one-shot slot semantics.
    let mut bctx = BatchRunCtx::new(1, None, 0, None, None, false, &cfg);
    assert!(
        !bctx.ensure_min_verify_remaining(Duration::from_secs(900)),
        "unarmed deadline must not extend"
    );
    let long_dl = Instant::now() + Duration::from_secs(1_500);
    bctx.verify_deadline = Some(long_dl);
    assert!(
        !bctx.ensure_min_verify_remaining_once(VerifyFloorSlot::CleanBaseProbe),
        "remaining > per_verify must not extend or shrink"
    );
    assert_eq!(
        bctx.verify_deadline,
        Some(long_dl),
        "deadline must never shrink when remaining > per_verify"
    );
    assert!(
        !bctx.clean_base_probe_floor_used,
        "one-shot flag must not be consumed when remaining >= per_verify"
    );

    // Once remaining drops below per_verify, the slot extends once and refuses a second extension.
    let short_dl = Instant::now() + Duration::from_millis(100);
    bctx.verify_deadline = Some(short_dl);
    assert!(bctx.ensure_min_verify_remaining_once(VerifyFloorSlot::CleanBaseProbe));
    let extended_dl = bctx.verify_deadline.expect("deadline remains armed");
    assert!(extended_dl >= short_dl + Duration::from_secs(899));
    assert!(bctx.clean_base_probe_floor_used);

    let short_again = Instant::now() + Duration::from_millis(50);
    bctx.verify_deadline = Some(short_again);
    assert!(
        !bctx.ensure_min_verify_remaining_once(VerifyFloorSlot::CleanBaseProbe),
        "spent one-shot slot must not extend a second time"
    );
    assert_eq!(bctx.verify_deadline, Some(short_again));

    // Already-exhausted deadline must never be extended, even on an unused slot.
    let expired_dl = Instant::now().checked_sub(Duration::from_millis(10)).unwrap();
    bctx.verify_deadline = Some(expired_dl);
    assert!(bctx.verify_phase_exhausted());
    assert!(
        !bctx.ensure_min_verify_remaining_once(VerifyFloorSlot::SoloP0Rescue),
        "exhausted deadline must not be extended"
    );
    assert_eq!(bctx.verify_deadline, Some(expired_dl));
    assert!(!bctx.solo_p0_rescue_floor_used);
}

#[tokio::test]
async fn empty_rescue_tail_grants_no_solo_p0_deadline_extension() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_root = tmp.path().join("live");
    let int_ws = tmp.path().join("int_ws");
    fs::create_dir_all(&repo_root).unwrap();
    fs::create_dir_all(&int_ws).unwrap();
    let mut cfg = shell_train_cfg(&int_ws, &repo_root);
    cfg.landing.verify_timeout_secs = Some(10);
    let store = in_memory_store();
    let train = new_test_train(store, cfg.clone());
    let coord = MergeTrainCoordinator::new(&train, Arc::new(ShellIntegrationWorkspaceOps));
    let mut bctx = BatchRunCtx::new(1, Some(500), 0, None, None, false, &cfg);
    bctx.phase = PHASE_VERIFYING;
    let short_dl = Instant::now() + Duration::from_secs(2);
    bctx.verify_deadline = Some(short_dl);
    let stacked = vec![
        candidate("t0", &["packages/a/**"], &["priority:2"], &["packages/a/lib.rs"]),
        candidate("t1", &["packages/b/**"], &["priority:2"], &["packages/b/lib.rs"]),
    ];
    let rescued = coord
        .try_rescue_stacked_p0_repair(&mut bctx, Some(500), &stacked, "rust#0")
        .await
        .unwrap();
    assert!(rescued.is_none());
    assert!(!bctx.solo_p0_rescue_floor_used);
    assert_eq!(
        bctx.verify_deadline,
        Some(short_dl),
        "empty rescue_tail must not extend verify_deadline"
    );
}

#[tokio::test]
async fn clean_base_probe_one_shot_floor_handles_red_green_and_already_exhausted() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Mutex;

    struct TailProbeOps {
        ws_root: PathBuf,
        step_sleeps: Mutex<std::collections::VecDeque<Duration>>,
        probe_sleep: Duration,
        clean_base_red: bool,
        clean_probe_calls: AtomicUsize,
        peeled_culprit: AtomicBool,
    }
    impl IntegrationWorkspaceOps for TailProbeOps {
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
                    head_rev: base_rev.unwrap_or(500),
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
                    base_rev: Some(base_rev.unwrap_or(500)),
                })
            })
        }
        fn try_stack_candidate<'a>(
            &'a self,
            task: &'a Node,
            _prep: &'a IntegrationPrepReceipt,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<StackCandidateOutcome, String>> {
            let f = format!("packages/{}/lib.rs", task.id);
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
            let has_t0 = stacked.iter().any(|n| n.id == "t0");
            let is_clean = stacked.is_empty();
            let sleep = if is_clean {
                self.clean_probe_calls.fetch_add(1, Ordering::SeqCst);
                self.probe_sleep
            } else {
                self.step_sleeps
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or(Duration::ZERO)
            };
            let fail = if is_clean {
                self.clean_base_red
            } else if self.clean_base_red {
                true
            } else {
                has_t0 && !self.peeled_culprit.load(Ordering::SeqCst)
            };
            Box::pin(async move {
                if !sleep.is_zero() {
                    tokio::time::sleep(sleep).await;
                }
                if fail {
                    Ok(VerifyStackOutcome::Failed {
                        failing_check: "rust#0".to_string(),
                        error: "failing check".to_string(),
                    })
                } else {
                    Ok(VerifyStackOutcome::Passed {
                        checks: vec!["rust#0".to_string()],
                        duration_ms: sleep.as_millis() as u64,
                    })
                }
            })
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let repo_root = tmp.path().join("live");
    let int_ws = tmp.path().join("int_ws");
    fs::create_dir_all(&repo_root).unwrap();
    fs::create_dir_all(&int_ws).unwrap();
    let mut cfg = shell_train_cfg(&int_ws, &repo_root);
    cfg.landing.verify_timeout_secs = Some(1);
    cfg.landing.submit_timeout_secs = 1;
    cfg.landing.retry_backoff_ms = 0;

    // (a) Red clean-base probe starting with ~200ms left and taking 450ms finishes cleanly.
    let store_red = in_memory_store();
    for (id, cl) in [("t0", "9400"), ("t1", "9401"), ("t2", "9402"), ("t3", "9403")] {
        seed_approved_task(&store_red, id, &format!("packages/{id}/**"), cl);
    }
    let ops_red = Arc::new(TailProbeOps {
        ws_root: int_ws.clone(),
        step_sleeps: Mutex::new(std::collections::VecDeque::from([
            Duration::from_millis(600),
            Duration::from_millis(600),
            Duration::from_millis(600),
        ])),
        probe_sleep: Duration::from_millis(450),
        clean_base_red: true,
        clean_probe_calls: AtomicUsize::new(0),
        peeled_culprit: AtomicBool::new(false),
    });
    let train_red = new_test_train(store_red.clone(), cfg.clone())
        .with_integration_ops(ops_red.clone());
    let rep_red = train_red.run_submit_once().await.unwrap();
    assert_eq!(ops_red.clean_probe_calls.load(Ordering::SeqCst), 1);
    assert!(
        rep_red.tempfails.is_empty() && rep_red.conflicts.is_empty(),
        "red clean-base probe must not peel or TempFail t0: {rep_red:?}"
    );
    let diag = rep_red
        .baseline_red
        .expect("red clean-base probe must finish within one-shot floor and record BaselineRed");
    assert_eq!(diag.deferred_task_ids, vec!["t0", "t1", "t2", "t3"]);

    // (b) Green clean-base probe starting with ~200ms left and taking 450ms isolates t0 cleanly.
    let store_green = in_memory_store();
    for (id, cl) in [("t0", "9410"), ("t1", "9411"), ("t2", "9412"), ("t3", "9413")] {
        seed_approved_task(&store_green, id, &format!("packages/{id}/**"), cl);
    }
    let ops_green = Arc::new(TailProbeOps {
        ws_root: int_ws.clone(),
        step_sleeps: Mutex::new(std::collections::VecDeque::from([
            Duration::from_millis(600),
            Duration::from_millis(600),
            Duration::from_millis(600),
        ])),
        probe_sleep: Duration::from_millis(450),
        clean_base_red: false,
        clean_probe_calls: AtomicUsize::new(0),
        peeled_culprit: AtomicBool::new(false),
    });
    let train_green = new_test_train(store_green.clone(), cfg.clone())
        .with_integration_ops(ops_green.clone());
    let rep_green = train_green.run_submit_once().await.unwrap();
    assert_eq!(ops_green.clean_probe_calls.load(Ordering::SeqCst), 1);
    assert_eq!(rep_green.conflicts, vec!["t0"], "{rep_green:?}");
    assert!(rep_green.tempfails.is_empty() && rep_green.baseline_red.is_none());
    let mut landed: Vec<&str> = rep_green
        .submitted
        .iter()
        .map(|(id, _)| id.as_str())
        .collect();
    landed.sort_unstable();
    assert_eq!(landed, vec!["t1", "t2", "t3"]);

    // (c) Already-exhausted verify_deadline on entry to probe_baseline_for_candidate grants NO
    //     extension and still fires PhaseTimedOut without calling clean-base probe.
    let store_exp = in_memory_store();
    for (id, cl) in [("t0", "9420"), ("t1", "9421"), ("t2", "9422"), ("t3", "9423")] {
        seed_approved_task(&store_exp, id, &format!("packages/{id}/**"), cl);
    }
    let ops_exp = Arc::new(TailProbeOps {
        ws_root: int_ws,
        step_sleeps: Mutex::new(std::collections::VecDeque::from([
            Duration::from_millis(750),
            Duration::from_millis(750),
            // 550ms finishes inside the 250ms OP_TIMEOUT_GRACE right after the 2s deadline.
            Duration::from_millis(550),
        ])),
        probe_sleep: Duration::from_millis(50),
        clean_base_red: true,
        clean_probe_calls: AtomicUsize::new(0),
        peeled_culprit: AtomicBool::new(false),
    });
    let train_exp =
        new_test_train(store_exp.clone(), cfg).with_integration_ops(ops_exp.clone());
    let rep_exp = train_exp.run_submit_once().await.unwrap();
    assert_eq!(
        ops_exp.clean_probe_calls.load(Ordering::SeqCst),
        0,
        "already-exhausted deadline must not invoke clean-base probe"
    );
    assert_eq!(rep_exp.tempfails, vec!["t0"], "{rep_exp:?}");
    assert_eq!(rep_exp.deferred, vec!["t1", "t2", "t3"]);
    assert!(rep_exp.baseline_red.is_none() && rep_exp.conflicts.is_empty());
}

#[tokio::test]
async fn submit_green_batch_rechecks_fresh_eligibility_and_fails_closed_on_store_errors() {
    use crate::promote_train::{CmdPromoteRunner, SubmitRunner};
    use impromptu_store::backend::{StoreRead, StoreReadResult};
    use impromptu_store::{
        CommitResult, Handle, MemoryBackend, StoreBackend, StoreSubscription, TableSchema,
    };
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;

    struct RecordingSubmitRunner {
        seen_nodes: Mutex<Vec<Node>>,
        block_id: Option<String>,
        entered: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
    }

    impl SubmitRunner for RecordingSubmitRunner {
        fn run_submit<'a>(
            &'a self,
            task: &'a Node,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, SubmitOutcome> {
            Box::pin(async move {
                self.seen_nodes.lock().unwrap().push(task.clone());
                if self.block_id.as_deref() == Some(task.id.as_str()) {
                    self.entered.notify_one();
                    self.release.notified().await;
                }
                let cl = task_pending_cl_str(task)
                    .and_then(|s| crate::landing_gate::parse_cl_number(&s))
                    .unwrap_or(1);
                SubmitOutcome::Submitted {
                    submitted_cl: cl,
                    receipt: json!({ "submitted_cl": cl }),
                }
            })
        }
    }

    struct MutateOnVerifyOps {
        ws: PathBuf,
        on_verify: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    }

    impl IntegrationWorkspaceOps for MutateOnVerifyOps {
        fn reset_and_prepare<'a>(
            &'a self,
            base_rev: Option<u64>,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<IntegrationPrepReceipt, String>> {
            Box::pin(async move {
                Ok(IntegrationPrepReceipt {
                    workspace_root: self.ws.clone(),
                    base_rev: Some(base_rev.unwrap_or(700)),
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
            _prep: &'a IntegrationPrepReceipt,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<StackCandidateOutcome, String>> {
            Box::pin(async move {
                Ok(StackCandidateOutcome::Merged {
                    rev_id: task.id.clone(),
                    changed_files: extract_task_scopes(task),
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
            Box::pin(async move {
                if let Some(cb) = self.on_verify.lock().unwrap().take() {
                    cb();
                }
                Ok(VerifyStackOutcome::Passed {
                    checks: vec!["rust#0".into()],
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
                    head_rev: base_rev.unwrap_or(700),
                })
            })
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let mut cfg = shell_train_cfg(&ws, tmp.path());
    cfg.landing.max_concurrent_submits = 1;
    cfg.landing.max_batch_size = Some(16);

    // Part 1: Mid-verify withdrawals & mutations across every invalidation mode + unchanged-CL metadata edit.
    let store = in_memory_store();
    let caller = Caller::new("human:owner");
    let cases = [
        ("t-del", "1001"),
        ("t-todo", "1002"),
        ("t-prog", "1003"),
        ("t-blk", "1004"),
        ("t-done", "1005"),
        ("t-hold", "1006"),
        ("t-exempt", "1007"),
        ("t-subbed", "1008"),
        ("t-cleared", "1009"),
        ("t-swapped", "1010"),
        ("t-rc", "1011"),
        ("t-good", "1012"),
    ];
    for (id, cl) in cases {
        seed_approved_task(&store, id, &format!("packages/{id}/**"), cl);
    }

    let versions_after_mutate = Arc::new(Mutex::new(BTreeMap::<String, Option<u64>>::new()));
    let store_cb = store.clone();
    let caller_cb = caller.clone();
    let versions_cb = Arc::clone(&versions_after_mutate);
    let ops = Arc::new(MutateOnVerifyOps {
        ws: ws.clone(),
        on_verify: Mutex::new(Some(Box::new(move || {
            let put_mut = |id: &str, tags: Vec<&str>, body: Value| {
                store_cb
                    .commit_as(
                        &caller_cb,
                        &[],
                        &[CommitOp::PutNode {
                            id: Some(id.to_string()),
                            owner: caller_cb.principal.clone(),
                            tags: tags.into_iter().map(str::to_string).collect(),
                            body,
                        }],
                    )
                    .unwrap();
            };
            store_cb
                .commit_as(
                    &caller_cb,
                    &[],
                    &[CommitOp::DeleteNode {
                        id: "t-del".into(),
                        actor: caller_cb.principal.clone(),
                    }],
                )
                .unwrap();
            put_mut(
                "t-todo",
                vec!["task", "channel:imp::flywheel", "status:todo"],
                json!({ "status": "todo", "pending_cl": "1002", "file_scopes": ["packages/t-todo/**"] }),
            );
            put_mut(
                "t-prog",
                vec!["task", "channel:imp::flywheel", "status:in_progress"],
                json!({ "status": "in_progress", "pending_cl": "1003", "file_scopes": ["packages/t-prog/**"] }),
            );
            put_mut(
                "t-blk",
                vec!["task", "channel:imp::flywheel", "status:blocked"],
                json!({ "status": "blocked", "pending_cl": "1004", "file_scopes": ["packages/t-blk/**"] }),
            );
            put_mut(
                "t-done",
                vec!["task", "channel:imp::flywheel", "status:done"],
                json!({ "status": "done", "pending_cl": "1005", "file_scopes": ["packages/t-done/**"] }),
            );
            put_mut(
                "t-hold",
                vec!["task", "channel:imp::flywheel", "status:approved", "hold_pending"],
                json!({ "status": "approved", "pending_cl": "1006", "file_scopes": ["packages/t-hold/**"] }),
            );
            put_mut(
                "t-exempt",
                vec!["task", "channel:imp::flywheel", "status:approved"],
                json!({ "status": "approved", "pending_cl": "1007", "resolution": "superseded", "file_scopes": ["packages/t-exempt/**"] }),
            );
            put_mut(
                "t-subbed",
                vec!["task", "channel:imp::flywheel", "status:approved"],
                json!({ "status": "approved", "pending_cl": "1008", "submitted_change": 1008, "file_scopes": ["packages/t-subbed/**"] }),
            );
            put_mut(
                "t-cleared",
                vec!["task", "channel:imp::flywheel", "status:approved"],
                json!({ "status": "approved", "file_scopes": ["packages/t-cleared/**"] }),
            );
            put_mut(
                "t-swapped",
                vec!["task", "channel:imp::flywheel", "status:approved"],
                json!({ "status": "approved", "pending_cl": "1999", "file_scopes": ["packages/t-swapped/**"] }),
            );
            store_cb
                .commit_as(
                    &caller_cb,
                    &[],
                    &[
                        CommitOp::PutNode {
                            id: Some("rev-rc".into()),
                            owner: caller_cb.principal.clone(),
                            tags: vec!["review".into()],
                            body: json!({ "verdict": "changes" }),
                        },
                        CommitOp::PutEdge {
                            actor: caller_cb.principal.clone(),
                            src: "rev-rc".into(),
                            dst: Handle::Node("t-rc".into()),
                            kind: Some("requests_changes".into()),
                        },
                    ],
                )
                .unwrap();
            // Unchanged pending_cl metadata edit on t-good must submit with &latest.
            put_mut(
                "t-good",
                vec!["task", "channel:imp::flywheel", "status:approved"],
                json!({
                    "title": "fresh-title",
                    "status": "approved",
                    "pending_cl": "1012",
                    "file_scopes": ["packages/t-good/**"],
                    "fresh_meta": true,
                }),
            );

            let mut map = versions_cb.lock().unwrap();
            for (id, _) in cases {
                if id != "t-good" {
                    map.insert(
                        id.to_string(),
                        store_cb.node_get(id).unwrap().map(|n| n.version),
                    );
                }
            }
        }))),
    });

    let runner = Arc::new(RecordingSubmitRunner {
        seen_nodes: Mutex::new(Vec::new()),
        block_id: None,
        entered: Arc::new(tokio::sync::Notify::new()),
        release: Arc::new(tokio::sync::Notify::new()),
    });
    let train = PromoteTrain::with_runners(
        store.as_hooked_backend(),
        caller.clone(),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
        runner.clone(),
        Arc::new(CmdPromoteRunner),
    )
    .with_integration_ops(ops);

    let rep = train.run_submit_once().await.unwrap();
    {
        let seen = runner.seen_nodes.lock().unwrap();
        assert_eq!(
            seen.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(),
            vec!["t-good"],
            "only still-approved t-good may reach run_submit"
        );
        assert_eq!(
            seen[0].body["fresh_meta"],
            json!(true),
            "run_submit must receive fresh &latest snapshot, not stale batch-start snapshot"
        );
    }
    assert_eq!(rep.submitted, vec![("t-good".to_string(), 1012)]);
    for (id, expected_ver) in versions_after_mutate.lock().unwrap().iter() {
        assert_eq!(
            store.node_get(id).unwrap().map(|n| n.version),
            *expected_ver,
            "skipped candidate {id} must have 0 task mutations"
        );
    }

    // Part 2: Fail-closed pre-submit and mid-submit is_submit_paused Err + node_get/edge_list_kind Err.
    struct FaultyMtBackend {
        inner: Arc<MemoryBackend>,
        fail_pause: Arc<AtomicBool>,
        fail_node_id: Arc<Mutex<Option<String>>>,
        fail_edge_dst: Arc<Mutex<Option<String>>>,
    }
    impl StoreBackend for FaultyMtBackend {
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(schema)
        }
        fn commit(
            &self,
            pre: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit(pre, ops)
        }
        fn query_tagged_page(
            &self,
            req: &impromptu_store::backend::TaggedPageQuery,
        ) -> Result<impromptu_store::backend::TaggedPageResult, String> {
            self.inner.query_tagged_page(req)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            match &req {
                StoreRead::Node { id } => {
                    if self.fail_pause.load(Ordering::Acquire)
                        && id.ends_with(crate::promote_train::STATE_MERGE_TRAIN_KEY)
                    {
                        return Err("simulated merge_train state read error".into());
                    }
                    if self.fail_node_id.lock().unwrap().as_deref() == Some(id.as_str()) {
                        return Err("simulated node_get error".into());
                    }
                }
                StoreRead::Edges { dst: Some(dst), .. }
                    if self.fail_edge_dst.lock().unwrap().as_deref() == Some(dst.as_str()) =>
                {
                    return Err("simulated edge_list_kind error".into());
                }
                _ => {}
            }
            self.inner.read(req)
        }
        fn subscribe(&self, targets: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(targets)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
    }

    // 2a. Pre-submit pause checkpoint fails closed on is_submit_paused Err (0 run_submit calls).
    let fail_pause = Arc::new(AtomicBool::new(false));
    let b_pre = Arc::new(FaultyMtBackend {
        inner: Arc::new(MemoryBackend::new()),
        fail_pause: Arc::clone(&fail_pause),
        fail_node_id: Arc::new(Mutex::new(None)),
        fail_edge_dst: Arc::new(Mutex::new(None)),
    });
    let s_pre = Store::from_backend_unhooked(b_pre);
    seed_approved_task(&s_pre, "t-pre", "packages/pre/**", "2001");
    let fp_cb = Arc::clone(&fail_pause);
    let ops_pre = Arc::new(MutateOnVerifyOps {
        ws: ws.clone(),
        on_verify: Mutex::new(Some(Box::new(move || {
            fp_cb.store(true, Ordering::Release);
        }))),
    });
    let runner_pre = Arc::new(RecordingSubmitRunner {
        seen_nodes: Mutex::new(Vec::new()),
        block_id: None,
        entered: Arc::new(tokio::sync::Notify::new()),
        release: Arc::new(tokio::sync::Notify::new()),
    });
    let train_pre = PromoteTrain::with_runners(
        s_pre.as_hooked_backend(),
        caller.clone(),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
        runner_pre.clone(),
        Arc::new(CmdPromoteRunner),
    )
    .with_integration_ops(ops_pre);
    let rep_pre = train_pre.run_submit_once().await.unwrap();
    assert!(runner_pre.seen_nodes.lock().unwrap().is_empty());
    assert!(rep_pre.submitted.is_empty());

    // 2b. Mid-submit_green_batch pause Err halts unstarted submits while draining in-flight receipt.
    let fail_pause2 = Arc::new(AtomicBool::new(false));
    let b_mid = Arc::new(FaultyMtBackend {
        inner: Arc::new(MemoryBackend::new()),
        fail_pause: Arc::clone(&fail_pause2),
        fail_node_id: Arc::new(Mutex::new(None)),
        fail_edge_dst: Arc::new(Mutex::new(None)),
    });
    let s_mid = Store::from_backend_unhooked(b_mid);
    seed_approved_task(&s_mid, "t-a", "packages/a/**", "2101");
    seed_approved_task(&s_mid, "t-b", "packages/b/**", "2102");
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let runner_mid = Arc::new(RecordingSubmitRunner {
        seen_nodes: Mutex::new(Vec::new()),
        block_id: Some("t-a".into()),
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
    });
    let ops_mid = Arc::new(MutateOnVerifyOps {
        ws: ws.clone(),
        on_verify: Mutex::new(None),
    });
    let train_mid = PromoteTrain::with_runners(
        s_mid.as_hooked_backend(),
        caller.clone(),
        Arc::new(std::sync::RwLock::new(cfg.clone())),
        runner_mid.clone(),
        Arc::new(CmdPromoteRunner),
    )
    .with_integration_ops(ops_mid);
    let tm = train_mid.clone();
    let h = tokio::spawn(async move { tm.run_submit_once().await.unwrap() });
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .unwrap();
    fail_pause2.store(true, Ordering::Release);
    release.notify_one();
    let rep_mid = h.await.unwrap();
    assert_eq!(
        runner_mid
            .seen_nodes
            .lock()
            .unwrap()
            .iter()
            .map(|n| n.id.as_str())
            .collect::<Vec<_>>(),
        vec!["t-a"]
    );
    assert_eq!(rep_mid.submitted, vec![("t-a".to_string(), 2101)]);
    assert_eq!(
        s_mid.node_get("t-a").unwrap().unwrap().body["submitted_change"],
        json!(2101)
    );
    assert_eq!(s_mid.node_get("t-b").unwrap().unwrap().version, 1);

    // 2c. node_get / edge_list_kind Err inside submit_green_batch skips failing tasks without
    //     mutating or leaking permits/scopes while still submitting healthy sibling t-ok.
    let fail_node = Arc::new(Mutex::new(None::<String>));
    let fail_edge = Arc::new(Mutex::new(None::<String>));
    let b_err = Arc::new(FaultyMtBackend {
        inner: Arc::new(MemoryBackend::new()),
        fail_pause: Arc::new(AtomicBool::new(false)),
        fail_node_id: Arc::clone(&fail_node),
        fail_edge_dst: Arc::clone(&fail_edge),
    });
    let s_err = Store::from_backend_unhooked(b_err);
    seed_approved_task(&s_err, "t-node-err", "packages/ne/**", "2201");
    seed_approved_task(&s_err, "t-edge-err", "packages/ee/**", "2202");
    seed_approved_task(&s_err, "t-ok", "packages/ok/**", "2203");
    let fn_cb = Arc::clone(&fail_node);
    let fe_cb = Arc::clone(&fail_edge);
    let ops_err = Arc::new(MutateOnVerifyOps {
        ws,
        on_verify: Mutex::new(Some(Box::new(move || {
            *fn_cb.lock().unwrap() = Some("t-node-err".into());
            *fe_cb.lock().unwrap() = Some("node:t-edge-err".into());
        }))),
    });
    let runner_err = Arc::new(RecordingSubmitRunner {
        seen_nodes: Mutex::new(Vec::new()),
        block_id: None,
        entered: Arc::new(tokio::sync::Notify::new()),
        release: Arc::new(tokio::sync::Notify::new()),
    });
    let train_err = PromoteTrain::with_runners(
        s_err.as_hooked_backend(),
        caller,
        Arc::new(std::sync::RwLock::new(cfg)),
        runner_err.clone(),
        Arc::new(CmdPromoteRunner),
    )
    .with_integration_ops(ops_err);
    let rep_err = train_err.run_submit_once().await.unwrap();
    assert_eq!(
        runner_err
            .seen_nodes
            .lock()
            .unwrap()
            .iter()
            .map(|n| n.id.as_str())
            .collect::<Vec<_>>(),
        vec!["t-ok"]
    );
    assert_eq!(rep_err.submitted, vec![("t-ok".to_string(), 2203)]);
    *fail_node.lock().unwrap() = None;
    *fail_edge.lock().unwrap() = None;
    for id in ["t-node-err", "t-edge-err"] {
        assert_eq!(s_err.node_get(id).unwrap().unwrap().version, 1);
    }
}

#[tokio::test]
async fn verify_and_peel_prunes_withdrawn_candidates_before_bisect_and_handles_exhaustion_p0_and_errors() {
    use crate::promote_train::{CmdPromoteRunner, SubmitRunner};
    use impromptu_store::backend::{StoreRead, StoreReadResult};
    use impromptu_store::{
        CommitResult, Handle, MemoryBackend, StoreBackend, StoreSubscription, TableSchema,
    };
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Mutex;

    struct SimpleSubmitRunner(Mutex<Vec<String>>);
    impl SubmitRunner for SimpleSubmitRunner {
        fn run_submit<'a>(
            &'a self,
            task: &'a Node,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, SubmitOutcome> {
            Box::pin(async move {
                self.0.lock().unwrap().push(task.id.clone());
                let cl = task_pending_cl_str(task)
                    .and_then(|s| crate::landing_gate::parse_cl_number(&s))
                    .unwrap_or(1);
                SubmitOutcome::Submitted {
                    submitted_cl: cl,
                    receipt: json!({ "submitted_cl": cl }),
                }
            })
        }
    }

    struct PruneTestOps {
        ws: PathBuf,
        resets: AtomicUsize,
        verify_calls: Mutex<Vec<Vec<String>>>,
        observed_active_prep: Mutex<Vec<Vec<String>>>,
        on_first_fail: Mutex<Option<Box<dyn FnOnce() + Send>>>,
        fail_ids: BTreeSet<String>,
        train_for_prep: Mutex<Option<PromoteTrain>>,
        tempfail_rebuild: AtomicBool,
        rebuild_sleep: Duration,
    }

    impl IntegrationWorkspaceOps for PruneTestOps {
        fn reset_and_prepare<'a>(
            &'a self,
            base_rev: Option<u64>,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<IntegrationPrepReceipt, String>> {
            Box::pin(async move {
                self.resets.fetch_add(1, Ordering::SeqCst);
                Ok(IntegrationPrepReceipt {
                    workspace_root: self.ws.clone(),
                    base_rev: Some(base_rev.unwrap_or(800)),
                })
            })
        }
        fn reset_and_prepare_checked<'a>(
            &'a self,
            base_rev: Option<u64>,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<IntegrationPrepReceipt, PromoteCmdError>> {
            Box::pin(async move {
                let n = self.resets.fetch_add(1, Ordering::SeqCst);
                if n > 0 && !self.rebuild_sleep.is_zero() {
                    tokio::time::sleep(self.rebuild_sleep).await;
                }
                if n > 0 && self.tempfail_rebuild.load(Ordering::Acquire) {
                    return Err(PromoteCmdError::TempFail(
                        "exit 75: simulated rebuild tempfail".into(),
                    ));
                }
                Ok(IntegrationPrepReceipt {
                    workspace_root: self.ws.clone(),
                    base_rev: Some(base_rev.unwrap_or(800)),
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
            _prep: &'a IntegrationPrepReceipt,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<StackCandidateOutcome, String>> {
            Box::pin(async move {
                Ok(StackCandidateOutcome::Merged {
                    rev_id: task.id.clone(),
                    changed_files: extract_task_scopes(task),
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
            Box::pin(async move {
                let ids: Vec<String> = stacked.iter().map(|n| n.id.clone()).collect();
                self.verify_calls.lock().unwrap().push(ids.clone());
                if let Some(tr) = self.train_for_prep.lock().unwrap().as_ref() {
                    if let Ok((st, _)) = tr.load_merge_train_state() {
                        if let Some(ap) = st.active_prep {
                            self.observed_active_prep
                                .lock()
                                .unwrap()
                                .push(ap.candidate_task_ids);
                        }
                    }
                }
                if ids.iter().any(|id| self.fail_ids.contains(id)) {
                    if let Some(cb) = self.on_first_fail.lock().unwrap().take() {
                        cb();
                    }
                    return Ok(VerifyStackOutcome::Failed {
                        failing_check: "rust#0".into(),
                        error: "withdrawn bad task broke build".into(),
                    });
                }
                Ok(VerifyStackOutcome::Passed {
                    checks: vec!["rust#0".into()],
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
                    head_rev: base_rev.unwrap_or(800),
                })
            })
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let mut cfg = shell_train_cfg(&ws, tmp.path());
    cfg.landing.verify_timeout_secs = Some(10);
    cfg.landing.submit_timeout_secs = 10;
    cfg.landing.retry_backoff_ms = 0;
    let caller = Caller::new("human:owner");

    // 2a. Subset withdrawn ([good, withdrawn_bad] -> withdrawn_bad moved to todo / requests_changes / swapped CL):
    //     0 bisect steps, 0 penalties, active_prep refreshes to [good], [good] re-verifies and submits.
    for mode in ["todo", "requests_changes", "swapped_cl"] {
        let store = in_memory_store();
        seed_approved_task(&store, "good", "packages/good/**", "3001");
        seed_approved_task(&store, "withdrawn_bad", "packages/bad/**", "3002");
        let store_cb = store.clone();
        let caller_cb = caller.clone();
        let ops = Arc::new(PruneTestOps {
            ws: ws.clone(),
            resets: AtomicUsize::new(0),
            verify_calls: Mutex::new(Vec::new()),
            observed_active_prep: Mutex::new(Vec::new()),
            on_first_fail: Mutex::new(Some(Box::new(move || match mode {
                "todo" => {
                    store_cb
                        .commit_as(
                            &caller_cb,
                            &[],
                            &[CommitOp::PutNode {
                                id: Some("withdrawn_bad".into()),
                                owner: caller_cb.principal.clone(),
                                tags: vec!["task".into(), "channel:imp::flywheel".into(), "status:todo".into()],
                                body: json!({ "status": "todo", "pending_cl": "3002", "file_scopes": ["packages/bad/**"] }),
                            }],
                        )
                        .unwrap();
                }
                "requests_changes" => {
                    store_cb
                        .commit_as(
                            &caller_cb,
                            &[],
                            &[
                                CommitOp::PutNode {
                                    id: Some("rev-bad".into()),
                                    owner: caller_cb.principal.clone(),
                                    tags: vec!["review".into()],
                                    body: json!({ "verdict": "changes" }),
                                },
                                CommitOp::PutEdge {
                                    actor: caller_cb.principal.clone(),
                                    src: "rev-bad".into(),
                                    dst: Handle::Node("withdrawn_bad".into()),
                                    kind: Some("requests_changes".into()),
                                },
                            ],
                        )
                        .unwrap();
                }
                "swapped_cl" => {
                    store_cb
                        .commit_as(
                            &caller_cb,
                            &[],
                            &[CommitOp::PutNode {
                                id: Some("withdrawn_bad".into()),
                                owner: caller_cb.principal.clone(),
                                tags: vec!["task".into(), "channel:imp::flywheel".into(), "status:approved".into()],
                                body: json!({ "status": "approved", "pending_cl": "3999", "file_scopes": ["packages/bad/**"] }),
                            }],
                        )
                        .unwrap();
                }
                _ => unreachable!(),
            }))),
            fail_ids: BTreeSet::from(["withdrawn_bad".to_string()]),
            train_for_prep: Mutex::new(None),
            tempfail_rebuild: AtomicBool::new(false),
            rebuild_sleep: Duration::ZERO,
        });
        let runner = Arc::new(SimpleSubmitRunner(Mutex::new(Vec::new())));
        let train = PromoteTrain::with_runners(
            store.as_hooked_backend(),
            caller.clone(),
            Arc::new(std::sync::RwLock::new(cfg.clone())),
            runner.clone(),
            Arc::new(CmdPromoteRunner),
        )
        .with_integration_ops(ops.clone());
        *ops.train_for_prep.lock().unwrap() = Some(train.clone());

        let rep = train.run_submit_once().await.unwrap();
        assert_eq!(rep.submitted, vec![("good".to_string(), 3001)], "mode={mode}");
        assert!(rep.conflicts.is_empty(), "mode={mode} must not peel withdrawn_bad: {rep:?}");
        assert_eq!(
            *ops.verify_calls.lock().unwrap(),
            vec![
                vec!["good".to_string(), "withdrawn_bad".to_string()],
                vec!["good".to_string()],
            ],
            "mode={mode} must re-verify [good] directly with 0 bisect steps"
        );
        assert_eq!(
            *ops.observed_active_prep.lock().unwrap(),
            vec![
                vec!["good".to_string(), "withdrawn_bad".to_string()],
                vec!["good".to_string()],
            ],
            "mode={mode} must refresh active_prep to [good] before re-verifying"
        );
        let bad_after = store.node_get("withdrawn_bad").unwrap().unwrap();
        assert!(bad_after.body.get("last_submit_error").is_none(), "mode={mode}");
        assert!(bad_after.body.get("submit_consecutive_failures").is_none(), "mode={mode}");
        assert_eq!(
            trace_events(&store)
                .into_iter()
                .filter(|p| p["action"] == ACTION_MERGE_TRAIN_BISECT_STEP)
                .count(),
            0,
            "mode={mode} must execute 0 bisect steps"
        );
    }

    // 2b. All candidates withdrawn -> Ok(()) with 0 rebuilds (only initial prep) and 0 bisects.
    {
        let store = in_memory_store();
        seed_approved_task(&store, "w1", "packages/w1/**", "3101");
        seed_approved_task(&store, "w2", "packages/w2/**", "3102");
        let store_cb = store.clone();
        let caller_cb = caller.clone();
        let ops = Arc::new(PruneTestOps {
            ws: ws.clone(),
            resets: AtomicUsize::new(0),
            verify_calls: Mutex::new(Vec::new()),
            observed_active_prep: Mutex::new(Vec::new()),
            on_first_fail: Mutex::new(Some(Box::new(move || {
                for (id, cl) in [("w1", "3101"), ("w2", "3102")] {
                    store_cb
                        .commit_as(
                            &caller_cb,
                            &[],
                            &[CommitOp::PutNode {
                                id: Some(id.into()),
                                owner: caller_cb.principal.clone(),
                                tags: vec!["task".into(), "channel:imp::flywheel".into(), "status:todo".into()],
                                body: json!({ "status": "todo", "pending_cl": cl, "file_scopes": [format!("packages/{id}/**")] }),
                            }],
                        )
                        .unwrap();
                }
            }))),
            fail_ids: BTreeSet::from(["w2".to_string()]),
            train_for_prep: Mutex::new(None),
            tempfail_rebuild: AtomicBool::new(false),
            rebuild_sleep: Duration::ZERO,
        });
        let runner = Arc::new(SimpleSubmitRunner(Mutex::new(Vec::new())));
        let train = PromoteTrain::with_runners(
            store.as_hooked_backend(),
            caller.clone(),
            Arc::new(std::sync::RwLock::new(cfg.clone())),
            runner.clone(),
            Arc::new(CmdPromoteRunner),
        )
        .with_integration_ops(ops.clone());
        let rep = train.run_submit_once().await.unwrap();
        assert!(rep.submitted.is_empty() && rep.conflicts.is_empty() && rep.tempfails.is_empty());
        assert_eq!(ops.resets.load(Ordering::SeqCst), 1, "0 rebuilds when all withdrawn");
        assert_eq!(ops.verify_calls.lock().unwrap().len(), 1, "0 bisect probes");
        assert!(runner.0.lock().unwrap().is_empty());
    }

    // 2c. Exhausted verify budget before rebuild -> defers remaining [good] cleanly without looping
    //     and leaves withdrawn_bad untouched.
    {
        let store = in_memory_store();
        seed_approved_task(&store, "withdrawn_head", "packages/wh/**", "3201");
        seed_approved_task(&store, "good_tail", "packages/gt/**", "3202");
        let wh = store.node_get("withdrawn_head").unwrap().unwrap();
        let gt = store.node_get("good_tail").unwrap().unwrap();
        store
            .commit_as(
                &caller,
                &[],
                &[CommitOp::PutNode {
                    id: Some("withdrawn_head".into()),
                    owner: caller.principal.clone(),
                    tags: vec!["task".into(), "channel:imp::flywheel".into(), "status:todo".into()],
                    body: json!({ "status": "todo", "pending_cl": "3201", "file_scopes": ["packages/wh/**"] }),
                }],
            )
            .unwrap();
        let ops = Arc::new(PruneTestOps {
            ws: ws.clone(),
            resets: AtomicUsize::new(0),
            verify_calls: Mutex::new(Vec::new()),
            observed_active_prep: Mutex::new(Vec::new()),
            on_first_fail: Mutex::new(None),
            fail_ids: BTreeSet::from(["withdrawn_head".to_string()]),
            train_for_prep: Mutex::new(None),
            tempfail_rebuild: AtomicBool::new(false),
            rebuild_sleep: Duration::ZERO,
        });
        let train = new_test_train(store.clone(), cfg.clone()).with_integration_ops(ops.clone());
        let coord = MergeTrainCoordinator::new(&train, ops.clone());
        let mut prep = IntegrationPrepReceipt {
            workspace_root: ws.clone(),
            base_rev: Some(800),
        };
        let mut stacked = vec![
            StackedCandidate { task: wh, changed_files: vec!["packages/wh/lib.rs".into()] },
            StackedCandidate { task: gt, changed_files: vec!["packages/gt/lib.rs".into()] },
        ];
        let mut bctx = BatchRunCtx::new(1, Some(800), 0, None, None, false, &cfg);
        bctx.phase = PHASE_VERIFYING;
        bctx.workspace_prepared = true;
        // Set verify_deadline to expire right after verify_merged_stack starts (already <= now on
        // return, so verify_phase_exhausted() is true when pruning checks it).
        bctx.verify_deadline = Some(Instant::now() + Duration::from_millis(5));
        *ops.on_first_fail.lock().unwrap() = Some(Box::new(|| {
            std::thread::sleep(Duration::from_millis(15));
        }));
        coord
            .verify_and_peel(&mut bctx, &mut prep, &mut stacked)
            .await
            .unwrap();
        assert!(stacked.is_empty());
        assert_eq!(bctx.report.tempfails, vec!["good_tail".to_string()]);
        assert_eq!(ops.resets.load(Ordering::SeqCst), 0, "must defer without rebuilding");
        let wh_after = store.node_get("withdrawn_head").unwrap().unwrap();
        assert!(wh_after.body.get("last_submit_error").is_none());
    }

    // 2c-ii. Rebuild returns TempFail after verify_phase_exhausted() -> defers cleanly instead of looping.
    {
        let store = in_memory_store();
        seed_approved_task(&store, "withdrawn_head", "packages/wh/**", "3211");
        seed_approved_task(&store, "good_tail", "packages/gt/**", "3212");
        let wh = store.node_get("withdrawn_head").unwrap().unwrap();
        let gt = store.node_get("good_tail").unwrap().unwrap();
        store
            .commit_as(
                &caller,
                &[],
                &[CommitOp::PutNode {
                    id: Some("withdrawn_head".into()),
                    owner: caller.principal.clone(),
                    tags: vec!["task".into(), "channel:imp::flywheel".into(), "status:todo".into()],
                    body: json!({ "status": "todo", "pending_cl": "3211", "file_scopes": ["packages/wh/**"] }),
                }],
            )
            .unwrap();
        let ops = Arc::new(PruneTestOps {
            ws: ws.clone(),
            resets: AtomicUsize::new(1), // >0 so rebuild hits sleep + tempfail_rebuild
            verify_calls: Mutex::new(Vec::new()),
            observed_active_prep: Mutex::new(Vec::new()),
            on_first_fail: Mutex::new(None),
            fail_ids: BTreeSet::from(["withdrawn_head".to_string()]),
            train_for_prep: Mutex::new(None),
            tempfail_rebuild: AtomicBool::new(true),
            rebuild_sleep: Duration::from_millis(120),
        });
        let train = new_test_train(store.clone(), cfg.clone()).with_integration_ops(ops.clone());
        let coord = MergeTrainCoordinator::new(&train, ops.clone());
        let mut prep = IntegrationPrepReceipt {
            workspace_root: ws.clone(),
            base_rev: Some(800),
        };
        let mut stacked = vec![
            StackedCandidate { task: wh, changed_files: vec!["packages/wh/lib.rs".into()] },
            StackedCandidate { task: gt, changed_files: vec!["packages/gt/lib.rs".into()] },
        ];
        let mut bctx = BatchRunCtx::new(1, Some(800), 0, None, None, false, &cfg);
        bctx.phase = PHASE_VERIFYING;
        bctx.workspace_prepared = true;
        // Budget survives initial verify_merged_stack, then expires during rebuild_stack's 120ms sleep.
        bctx.verify_deadline = Some(Instant::now() + Duration::from_millis(60));
        coord
            .verify_and_peel(&mut bctx, &mut prep, &mut stacked)
            .await
            .unwrap();
        assert!(stacked.is_empty());
        assert_eq!(bctx.report.tempfails, vec!["good_tail".to_string()]);
        assert_eq!(ops.resets.load(Ordering::SeqCst), 2, "rebuild_stack must be invoked once");
        assert_eq!(ops.verify_calls.lock().unwrap().len(), 1, "must defer without re-looping");
        let wh_after = store.node_get("withdrawn_head").unwrap().unwrap();
        assert!(wh_after.body.get("last_submit_error").is_none());
    }

    // 2d. P0 preemption still runs before withdrawn-candidate pruning.
    {
        let store = in_memory_store();
        seed_approved_task(&store, "good", "packages/good/**", "3301");
        seed_approved_task(&store, "withdrawn_bad", "packages/bad/**", "3302");
        let store_cb = store.clone();
        let caller_cb = caller.clone();
        let ops = Arc::new(PruneTestOps {
            ws: ws.clone(),
            resets: AtomicUsize::new(0),
            verify_calls: Mutex::new(Vec::new()),
            observed_active_prep: Mutex::new(Vec::new()),
            on_first_fail: Mutex::new(Some(Box::new(move || {
                store_cb
                    .commit_as(
                        &caller_cb,
                        &[],
                        &[
                            CommitOp::PutNode {
                                id: Some("withdrawn_bad".into()),
                                owner: caller_cb.principal.clone(),
                                tags: vec!["task".into(), "channel:imp::flywheel".into(), "status:todo".into()],
                                body: json!({ "status": "todo", "pending_cl": "3302", "file_scopes": ["packages/bad/**"] }),
                            },
                            CommitOp::PutNode {
                                id: Some("p0_urgent".into()),
                                owner: caller_cb.principal.clone(),
                                tags: vec!["task".into(), "channel:imp::flywheel".into(), "status:approved".into()],
                                body: json!({
                                    "title": "p0_urgent",
                                    "priority": 0,
                                    "status": "approved",
                                    "pending_cl": "3300",
                                    "file_scopes": ["packages/p0/**"],
                                }),
                            },
                        ],
                    )
                    .unwrap();
            }))),
            fail_ids: BTreeSet::from(["withdrawn_bad".to_string()]),
            train_for_prep: Mutex::new(None),
            tempfail_rebuild: AtomicBool::new(false),
            rebuild_sleep: Duration::ZERO,
        });
        let runner = Arc::new(SimpleSubmitRunner(Mutex::new(Vec::new())));
        let train = PromoteTrain::with_runners(
            store.as_hooked_backend(),
            caller.clone(),
            Arc::new(std::sync::RwLock::new(cfg.clone())),
            runner,
            Arc::new(CmdPromoteRunner),
        )
        .with_integration_ops(ops.clone());
        let rep = train.run_submit_once().await.unwrap();
        assert_eq!(rep.submitted, vec![("p0_urgent".to_string(), 3300)]);
        assert_eq!(
            *ops.verify_calls.lock().unwrap(),
            vec![
                vec!["good".to_string(), "withdrawn_bad".to_string()],
                vec!["p0_urgent".to_string()],
            ],
            "P0 preemption must run before withdrawn-candidate pruning"
        );
    }

    // 2e. Transient node_get Err in verify_and_peel defers cleanly instead of silently dropping tasks.
    {
        struct FailTaskReadBackend {
            inner: Arc<MemoryBackend>,
            fail_task: Arc<AtomicBool>,
        }
        impl StoreBackend for FailTaskReadBackend {
            fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
                self.inner.ensure_table(schema)
            }
            fn commit(
                &self,
                pre: &[Precondition],
                ops: &[CommitOp],
            ) -> Result<CommitResult, CommitError> {
                self.inner.commit(pre, ops)
            }
            fn query_tagged_page(
                &self,
                req: &impromptu_store::backend::TaggedPageQuery,
            ) -> Result<impromptu_store::backend::TaggedPageResult, String> {
                self.inner.query_tagged_page(req)
            }
            fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
                if self.fail_task.load(Ordering::Acquire) {
                    if let StoreRead::Node { ref id } = req {
                        if id == "t-err" {
                            return Err("simulated transient node_get error".into());
                        }
                    }
                }
                self.inner.read(req)
            }
            fn subscribe(&self, targets: &[Handle]) -> StoreSubscription {
                self.inner.subscribe(targets)
            }
            fn subscribe_all(&self) -> StoreSubscription {
                self.inner.subscribe_all()
            }
        }

        let fail_task = Arc::new(AtomicBool::new(false));
        let backend = Arc::new(FailTaskReadBackend {
            inner: Arc::new(MemoryBackend::new()),
            fail_task: Arc::clone(&fail_task),
        });
        let store = Store::from_backend_unhooked(backend);
        seed_approved_task(&store, "t-err", "packages/err/**", "3401");
        let ft_cb = Arc::clone(&fail_task);
        let ops = Arc::new(PruneTestOps {
            ws,
            resets: AtomicUsize::new(0),
            verify_calls: Mutex::new(Vec::new()),
            observed_active_prep: Mutex::new(Vec::new()),
            on_first_fail: Mutex::new(Some(Box::new(move || {
                ft_cb.store(true, Ordering::Release);
            }))),
            fail_ids: BTreeSet::from(["t-err".to_string()]),
            train_for_prep: Mutex::new(None),
            tempfail_rebuild: AtomicBool::new(false),
            rebuild_sleep: Duration::ZERO,
        });
        let runner = Arc::new(SimpleSubmitRunner(Mutex::new(Vec::new())));
        let train = PromoteTrain::with_runners(
            store.as_hooked_backend(),
            caller,
            Arc::new(std::sync::RwLock::new(cfg)),
            runner.clone(),
            Arc::new(CmdPromoteRunner),
        )
        .with_integration_ops(ops);

        let rep = train.run_submit_once().await.unwrap();
        assert!(rep.submitted.is_empty() && rep.conflicts.is_empty() && rep.failed.is_empty());
        assert_eq!(rep.deferred, vec!["t-err".to_string()]);
        assert!(runner.0.lock().unwrap().is_empty());
        fail_task.store(false, Ordering::Release);
        let n = store.node_get("t-err").unwrap().unwrap();
        assert_eq!(n.version, 1, "transient node_get Err must not mutate t-err");
        assert_eq!(train.load_merge_train_state().unwrap().0.consecutive_errors, 0);
    }
}

#[test]
fn select_fast_path_or_batch_aged_trailing_slot_guards_thresholds_scopes_and_ranking() {
    let four_h_ms: i64 = 4 * 60 * 60 * 1_000;
    let hour_ms: i64 = 60 * 60 * 1_000;
    let now_ms: i64 = 1_798_448_900_000;
    let valid_sha = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let cfg = FlywheelConfig {
        enabled: true,
        scope_channels: vec!["imp::flywheel".into()],
        promotion: crate::config::PromotionConfig {
            plugin_roots: vec!["packages".into()],
            ..Default::default()
        },
        ..Default::default()
    };

    let mk = |id: &str, prio: i64, scopes: &[&str], wait_ts: Option<i64>| -> Node {
        let mut body = json!({
            "status": "approved",
            "priority": prio,
            "pending_change": format!("cl/9{}", id.len()),
            "file_scopes": scopes,
        });
        if let Some(ts) = wait_ts {
            body["approved_at_ms"] = json!(ts);
        }
        Node {
            id: id.into(),
            tags: vec![
                "task".into(),
                "status:approved".into(),
                "channel:imp::flywheel".into(),
            ],
            owner: "agent:lead".into(),
            body,
            version: 1,
            updated_at: wait_ts.unwrap_or(0),
            deleted: false,
        }
    };
    let ids = |nodes: Vec<Node>| -> Vec<String> { nodes.into_iter().map(|n| n.id).collect() };

    let fresh_p2s = |n: usize| -> Vec<Node> {
        (0..n)
            .map(|i| {
                mk(
                    &format!("p2-{i}"),
                    2,
                    &[&format!("packages/p2_{i}/src/lib.rs")],
                    Some(now_ms - 20 * 60 * 1_000),
                )
            })
            .collect()
    };

    // EC1: Any P0 in candidates (1 P0 + 5 P2 + 1 aged P3) leaves selection unchanged.
    {
        let mut cands = vec![mk(
            "p0-0",
            0,
            &["packages/p0/src/lib.rs"],
            Some(now_ms - 60_000),
        )];
        cands.extend(fresh_p2s(5));
        cands.push(mk(
            "p3-aged",
            3,
            &["packages/p3/src/lib.rs"],
            Some(now_ms - 6 * hour_ms),
        ));
        assert_eq!(
            ids(select_fast_path_or_batch(cands, Some(6), now_ms, &cfg)),
            vec!["p0-0", "p2-0", "p2-1", "p2-2", "p2-3", "p2-4"]
        );
    }

    // EC1: All-P1 full batch (6 P1 + 1 aged P3) never displaces a P1.
    {
        let mut cands: Vec<Node> = (0..6)
            .map(|i| {
                mk(
                    &format!("p1-{i}"),
                    1,
                    &[&format!("packages/p1_{i}/src/lib.rs")],
                    Some(now_ms - 60_000),
                )
            })
            .collect();
        cands.push(mk(
            "p3-aged",
            3,
            &["packages/p3/src/lib.rs"],
            Some(now_ms - 6 * hour_ms),
        ));
        assert_eq!(
            ids(select_fast_path_or_batch(cands, Some(6), now_ms, &cfg)),
            vec!["p1-0", "p1-1", "p1-2", "p1-3", "p1-4", "p1-5"]
        );
    }

    // EC1: limit in {None, Some(0), Some(1), Some(2)} and candidates.len() <= cap unchanged.
    {
        let mut cands = fresh_p2s(6);
        cands.push(mk(
            "p3-aged",
            3,
            &["packages/p3/src/lib.rs"],
            Some(now_ms - 6 * hour_ms),
        ));
        assert_eq!(
            ids(select_fast_path_or_batch(cands.clone(), None, now_ms, &cfg)),
            vec!["p2-0", "p2-1", "p2-2", "p2-3", "p2-4", "p2-5", "p3-aged"]
        );
        assert!(select_fast_path_or_batch(cands.clone(), Some(0), now_ms, &cfg).is_empty());
        assert_eq!(
            ids(select_fast_path_or_batch(cands.clone(), Some(1), now_ms, &cfg)),
            vec!["p2-0"]
        );
        assert_eq!(
            ids(select_fast_path_or_batch(cands.clone(), Some(2), now_ms, &cfg)),
            vec!["p2-0", "p2-1"]
        );
        assert_eq!(
            ids(select_fast_path_or_batch(cands, Some(7), now_ms, &cfg)),
            vec!["p2-0", "p2-1", "p2-2", "p2-3", "p2-4", "p2-5", "p3-aged"]
        );

        // Minimum eligible batch cap = 3 replaces trailing slot.
        let mut cap3 = fresh_p2s(3);
        cap3.push(mk(
            "p3-aged",
            3,
            &["packages/p3/src/lib.rs"],
            Some(now_ms - 5 * hour_ms),
        ));
        assert_eq!(
            ids(select_fast_path_or_batch(cap3, Some(3), now_ms, &cfg)),
            vec!["p2-0", "p2-1", "p3-aged"]
        );
    }

    // EC1: Batch already containing a P3+ task leaves selection unchanged.
    {
        let mut cands = fresh_p2s(5);
        cands.push(mk(
            "p3-young",
            3,
            &["packages/p3_y/src/lib.rs"],
            Some(now_ms - 10 * 60 * 1_000),
        ));
        cands.push(mk(
            "p3-aged",
            3,
            &["packages/p3_a/src/lib.rs"],
            Some(now_ms - 8 * hour_ms),
        ));
        assert_eq!(
            ids(select_fast_path_or_batch(cands, Some(6), now_ms, &cfg)),
            vec!["p2-0", "p2-1", "p2-2", "p2-3", "p2-4", "p3-young"]
        );
    }

    // EC1: Head-priority fast-path-isolated batch stays unchanged (no aged P3 injection).
    {
        let mut cands = fresh_p2s(6);
        cands[1].body["verified_receipt"] = json!({
            "passed": true,
            "verified_receipt_sha": valid_sha,
            "base_rev": 500,
            "verified_at_ms": now_ms - 30_000,
            "changed_files": ["packages/p2_1/src/lib.rs"],
        });
        cands.push(mk(
            "p3-aged",
            3,
            &["packages/p3/src/lib.rs"],
            Some(now_ms - 8 * hour_ms),
        ));
        assert_eq!(
            ids(select_fast_path_or_batch(cands, Some(6), now_ms, &cfg)),
            vec!["p2-1"]
        );
    }

    // EC1: [5 P1, 1 P2, 1 aged P3] yields [5 P1, aged P3]; [6 P2, 2 aged P3] replaces only slot 5.
    {
        let mut cands: Vec<Node> = (0..5)
            .map(|i| {
                mk(
                    &format!("p1-{i}"),
                    1,
                    &[&format!("packages/p1_{i}/src/lib.rs")],
                    Some(now_ms - 60_000),
                )
            })
            .collect();
        cands.push(mk(
            "p2-tail",
            2,
            &["packages/p2_tail/src/lib.rs"],
            Some(now_ms - 20 * 60 * 1_000),
        ));
        cands.push(mk(
            "p3-aged",
            3,
            &["packages/p3/src/lib.rs"],
            Some(now_ms - 5 * hour_ms),
        ));
        assert_eq!(
            ids(select_fast_path_or_batch(cands, Some(6), now_ms, &cfg)),
            vec!["p1-0", "p1-1", "p1-2", "p1-3", "p1-4", "p3-aged"]
        );

        let mut two_aged = fresh_p2s(6);
        two_aged.push(mk(
            "p3-aged-5h",
            3,
            &["packages/p3_a/src/lib.rs"],
            Some(now_ms - 5 * hour_ms),
        ));
        two_aged.push(mk(
            "p3-aged-7h",
            3,
            &["packages/p3_b/src/lib.rs"],
            Some(now_ms - 7 * hour_ms),
        ));
        assert_eq!(
            ids(select_fast_path_or_batch(two_aged, Some(6), now_ms, &cfg)),
            vec!["p2-0", "p2-1", "p2-2", "p2-3", "p2-4", "p3-aged-7h"]
        );
    }

    // EC2: Exact 4h threshold, timestamp precedence, missing/0/negative, and future clock skew.
    {
        // 4h - 1ms is ineligible.
        let mut under = fresh_p2s(6);
        under.push(mk(
            "p3-under",
            3,
            &["packages/p3/src/lib.rs"],
            Some(now_ms - (four_h_ms - 1)),
        ));
        assert_eq!(
            ids(select_fast_path_or_batch(under, Some(6), now_ms, &cfg)),
            vec!["p2-0", "p2-1", "p2-2", "p2-3", "p2-4", "p2-5"]
        );

        // Exactly 4h is eligible.
        let mut exact = fresh_p2s(6);
        exact.push(mk(
            "p3-exact",
            3,
            &["packages/p3/src/lib.rs"],
            Some(now_ms - four_h_ms),
        ));
        assert_eq!(
            ids(select_fast_path_or_batch(exact, Some(6), now_ms, &cfg)),
            vec!["p2-0", "p2-1", "p2-2", "p2-3", "p2-4", "p3-exact"]
        );

        // stage_entered_ms beats a freshly bumped updated_at_ms and node.updated_at.
        let mut stage_wins = fresh_p2s(6);
        let mut p3 = mk("p3-stage", 3, &["packages/p3/src/lib.rs"], None);
        p3.body["stage_entered_ms"] = json!(now_ms - 5 * hour_ms);
        p3.body["updated_at_ms"] = json!(now_ms - 60_000);
        p3.updated_at = now_ms - 30_000;
        stage_wins.push(p3);
        assert_eq!(
            ids(select_fast_path_or_batch(stage_wins, Some(6), now_ms, &cfg)),
            vec!["p2-0", "p2-1", "p2-2", "p2-3", "p2-4", "p3-stage"]
        );

        // approved_at_ms beats stage_entered_ms (recent approved_at_ms prevents premature aging).
        let mut approved_wins = fresh_p2s(6);
        let mut p3_app = mk("p3-app", 3, &["packages/p3/src/lib.rs"], None);
        p3_app.body["approved_at_ms"] = json!(now_ms - hour_ms);
        p3_app.body["stage_entered_ms"] = json!(now_ms - 10 * hour_ms);
        approved_wins.push(p3_app);
        assert_eq!(
            ids(select_fast_path_or_batch(approved_wins, Some(6), now_ms, &cfg)),
            vec!["p2-0", "p2-1", "p2-2", "p2-3", "p2-4", "p2-5"]
        );

        // updated_at_ms beats node.updated_at; node.updated_at used when all body ts absent.
        let mut upd_wins = fresh_p2s(6);
        let mut p3_upd = mk("p3-upd", 3, &["packages/p3/src/lib.rs"], None);
        p3_upd.body["updated_at_ms"] = json!(now_ms - 5 * hour_ms);
        p3_upd.updated_at = now_ms - 1_000;
        upd_wins.push(p3_upd);
        assert_eq!(
            ids(select_fast_path_or_batch(upd_wins, Some(6), now_ms, &cfg)),
            vec!["p2-0", "p2-1", "p2-2", "p2-3", "p2-4", "p3-upd"]
        );

        let mut node_upd = fresh_p2s(6);
        let mut p3_node = mk("p3-node-upd", 3, &["packages/p3/src/lib.rs"], None);
        p3_node.body["approved_at_ms"] = json!(0);
        p3_node.body["stage_entered_ms"] = json!(-5);
        p3_node.updated_at = now_ms - 5 * hour_ms;
        node_upd.push(p3_node);
        assert_eq!(
            ids(select_fast_path_or_batch(node_upd, Some(6), now_ms, &cfg)),
            vec!["p2-0", "p2-1", "p2-2", "p2-3", "p2-4", "p3-node-upd"]
        );

        // Future approved_at_ms or stage_entered_ms fails closed without falling back.
        let mut fut_app = fresh_p2s(6);
        let mut p3_fut_app = mk("p3-fut-app", 3, &["packages/p3/src/lib.rs"], None);
        p3_fut_app.body["approved_at_ms"] = json!(now_ms + 1);
        p3_fut_app.body["stage_entered_ms"] = json!(now_ms - 10 * hour_ms);
        p3_fut_app.updated_at = now_ms - 10 * hour_ms;
        fut_app.push(p3_fut_app);
        assert_eq!(
            ids(select_fast_path_or_batch(fut_app, Some(6), now_ms, &cfg)),
            vec!["p2-0", "p2-1", "p2-2", "p2-3", "p2-4", "p2-5"]
        );

        let mut fut_stage = fresh_p2s(6);
        let mut p3_fut_stage = mk("p3-fut-stage", 3, &["packages/p3/src/lib.rs"], None);
        p3_fut_stage.body["stage_entered_ms"] = json!(now_ms + 1);
        p3_fut_stage.body["updated_at_ms"] = json!(now_ms - 10 * hour_ms);
        p3_fut_stage.updated_at = now_ms - 10 * hour_ms;
        fut_stage.push(p3_fut_stage);
        assert_eq!(
            ids(select_fast_path_or_batch(fut_stage, Some(6), now_ms, &cfg)),
            vec!["p2-0", "p2-1", "p2-2", "p2-3", "p2-4", "p2-5"]
        );

        // Missing/0/negative timestamps return None and are ineligible.
        let mut no_ts = fresh_p2s(6);
        let mut p3_zero = mk("p3-zero", 3, &["packages/p3/src/lib.rs"], None);
        p3_zero.body["approved_at_ms"] = json!(0);
        p3_zero.body["stage_entered_ms"] = json!(-100);
        p3_zero.updated_at = 0;
        assert_eq!(task_wait_since_ms(&p3_zero, now_ms), None);
        no_ts.push(p3_zero);
        assert_eq!(
            ids(select_fast_path_or_batch(no_ts, Some(6), now_ms, &cfg)),
            vec!["p2-0", "p2-1", "p2-2", "p2-3", "p2-4", "p2-5"]
        );

        // Future updated_at_ms or node.updated_at also fails closed to None.
        let mut p3_fut_upd = mk("p3-fut-upd", 3, &["packages/p3/src/lib.rs"], None);
        p3_fut_upd.body["updated_at_ms"] = json!(now_ms + 1);
        p3_fut_upd.updated_at = now_ms - 10 * hour_ms;
        assert_eq!(task_wait_since_ms(&p3_fut_upd, now_ms), None);

        let mut p3_fut_node = mk("p3-fut-node", 3, &["packages/p3/src/lib.rs"], None);
        p3_fut_node.updated_at = now_ms + 1;
        assert_eq!(task_wait_since_ms(&p3_fut_node, now_ms), None);
    }

    // EC3: Scope disjointness, unscoped tasks, overlap with displaced slot, and older-P2 protection.
    {
        // Overlapping prefix member skipped in favor of next disjoint aged P3+.
        let mut skip_overlap = fresh_p2s(6);
        skip_overlap.push(mk(
            "p3-overlap-prefix",
            3,
            &["packages/p2_2/src/lib.rs"],
            Some(now_ms - 12 * hour_ms),
        ));
        skip_overlap.push(mk(
            "p3-unscoped",
            3,
            &[],
            Some(now_ms - 11 * hour_ms),
        ));
        skip_overlap.push(mk(
            "p3-disjoint",
            3,
            &["packages/p3_clean/src/lib.rs"],
            Some(now_ms - 5 * hour_ms),
        ));
        assert_eq!(
            ids(select_fast_path_or_batch(skip_overlap, Some(6), now_ms, &cfg)),
            vec!["p2-0", "p2-1", "p2-2", "p2-3", "p2-4", "p3-disjoint"]
        );

        // No disjoint aged P3+ leaves picked unchanged.
        let mut only_overlap = fresh_p2s(6);
        only_overlap.push(mk(
            "p3-overlap-prefix",
            3,
            &["packages/p2_0/src/lib.rs"],
            Some(now_ms - 12 * hour_ms),
        ));
        only_overlap.push(mk("p3-unscoped", 3, &[], Some(now_ms - 11 * hour_ms)));
        assert_eq!(
            ids(select_fast_path_or_batch(only_overlap, Some(6), now_ms, &cfg)),
            vec!["p2-0", "p2-1", "p2-2", "p2-3", "p2-4", "p2-5"]
        );

        // Unscoped member inside prefix blocks aged P3 replacement.
        let mut unscoped_prefix = fresh_p2s(6);
        unscoped_prefix[0].body["file_scopes"] = json!([]);
        unscoped_prefix.push(mk(
            "p3-disjoint",
            3,
            &["packages/p3_clean/src/lib.rs"],
            Some(now_ms - 8 * hour_ms),
        ));
        assert_eq!(
            ids(select_fast_path_or_batch(
                unscoped_prefix,
                Some(6),
                now_ms,
                &cfg
            )),
            vec!["p2-0", "p2-1", "p2-2", "p2-3", "p2-4", "p2-5"]
        );

        // Overlapping ONLY the displaced trailing picked[cap - 1] still qualifies.
        let mut overlap_tail = fresh_p2s(6);
        overlap_tail.push(mk(
            "p3-overlap-tail",
            3,
            &["packages/p2_5/src/lib.rs"],
            Some(now_ms - 5 * hour_ms),
        ));
        assert_eq!(
            ids(select_fast_path_or_batch(overlap_tail, Some(6), now_ms, &cfg)),
            vec!["p2-0", "p2-1", "p2-2", "p2-3", "p2-4", "p3-overlap-tail"]
        );

        // Older trailing P2 (6h vs 5h P3) is kept; exact tie (5h vs 5h) is kept.
        let mut older_p2 = fresh_p2s(6);
        older_p2[5].body["approved_at_ms"] = json!(now_ms - 6 * hour_ms);
        older_p2.push(mk(
            "p3-5h",
            3,
            &["packages/p3/src/lib.rs"],
            Some(now_ms - 5 * hour_ms),
        ));
        assert_eq!(
            ids(select_fast_path_or_batch(older_p2, Some(6), now_ms, &cfg)),
            vec!["p2-0", "p2-1", "p2-2", "p2-3", "p2-4", "p2-5"]
        );

        let mut tied_p2 = fresh_p2s(6);
        tied_p2[5].body["approved_at_ms"] = json!(now_ms - 5 * hour_ms);
        tied_p2.push(mk(
            "p3-5h",
            3,
            &["packages/p3/src/lib.rs"],
            Some(now_ms - 5 * hour_ms),
        ));
        assert_eq!(
            ids(select_fast_path_or_batch(tied_p2, Some(6), now_ms, &cfg)),
            vec!["p2-0", "p2-1", "p2-2", "p2-3", "p2-4", "p2-5"]
        );

        // Trailing P2 with None wait timestamp is replaced by 5h P3.
        let mut none_ts_p2 = fresh_p2s(6);
        none_ts_p2[5].body.as_object_mut().unwrap().remove("approved_at_ms");
        none_ts_p2[5].updated_at = 0;
        none_ts_p2.push(mk(
            "p3-5h",
            3,
            &["packages/p3/src/lib.rs"],
            Some(now_ms - 5 * hour_ms),
        ));
        assert_eq!(
            ids(select_fast_path_or_batch(none_ts_p2, Some(6), now_ms, &cfg)),
            vec!["p2-0", "p2-1", "p2-2", "p2-3", "p2-4", "p3-5h"]
        );
    }

    // EC4: Shared-boundary preference without starvation, boundary prefix, and tie-breaking.
    {
        // Non-boundary prefix: 5h non-boundary P3 beats 10h tools/verify/ P3.
        let mut nb_prefix = fresh_p2s(6);
        nb_prefix.push(mk(
            "p3-boundary-10h",
            3,
            &["tools/verify/doctor.sh"],
            Some(now_ms - 10 * hour_ms),
        ));
        nb_prefix.push(mk(
            "p3-nonboundary-5h",
            3,
            &["packages/p3_nb/src/lib.rs"],
            Some(now_ms - 5 * hour_ms),
        ));
        assert_eq!(
            ids(select_fast_path_or_batch(nb_prefix, Some(6), now_ms, &cfg)),
            vec!["p2-0", "p2-1", "p2-2", "p2-3", "p2-4", "p3-nonboundary-5h"]
        );

        // Non-boundary prefix: sole 10h tools/verify/ P3 is still picked (no permanent starvation).
        let mut sole_boundary = fresh_p2s(6);
        sole_boundary.push(mk(
            "p3-boundary-10h",
            3,
            &["tools/verify/doctor.sh"],
            Some(now_ms - 10 * hour_ms),
        ));
        assert_eq!(
            ids(select_fast_path_or_batch(
                sole_boundary,
                Some(6),
                now_ms,
                &cfg
            )),
            vec!["p2-0", "p2-1", "p2-2", "p2-3", "p2-4", "p3-boundary-10h"]
        );

        // Prefix already containing a shared-boundary path: older 10h tools/verify/ P3 wins.
        let mut boundary_prefix = fresh_p2s(6);
        boundary_prefix[0].body["file_scopes"] = json!(["state/store/src/lib.rs"]);
        boundary_prefix.push(mk(
            "p3-nonboundary-5h",
            3,
            &["packages/p3_nb/src/lib.rs"],
            Some(now_ms - 5 * hour_ms),
        ));
        boundary_prefix.push(mk(
            "p3-boundary-10h",
            3,
            &["tools/verify/doctor.sh"],
            Some(now_ms - 10 * hour_ms),
        ));
        assert_eq!(
            ids(select_fast_path_or_batch(
                boundary_prefix,
                Some(6),
                now_ms,
                &cfg
            )),
            vec!["p2-0", "p2-1", "p2-2", "p2-3", "p2-4", "p3-boundary-10h"]
        );

        // Equal wait_since_ms breaks ties by (task_priority, id).
        let mut tie_prio = fresh_p2s(6);
        tie_prio.push(mk(
            "a-p4",
            4,
            &["packages/p4/src/lib.rs"],
            Some(now_ms - 6 * hour_ms),
        ));
        tie_prio.push(mk(
            "z-p3",
            3,
            &["packages/p3_z/src/lib.rs"],
            Some(now_ms - 6 * hour_ms),
        ));
        tie_prio.push(mk(
            "m-p3",
            3,
            &["packages/p3_m/src/lib.rs"],
            Some(now_ms - 6 * hour_ms),
        ));
        assert_eq!(
            ids(select_fast_path_or_batch(tie_prio, Some(6), now_ms, &cfg)),
            vec!["p2-0", "p2-1", "p2-2", "p2-3", "p2-4", "m-p3"]
        );

        // Older P4 (7h) beats younger P3 (5h).
        let mut older_p4 = fresh_p2s(6);
        older_p4.push(mk(
            "p3-5h",
            3,
            &["packages/p3/src/lib.rs"],
            Some(now_ms - 5 * hour_ms),
        ));
        older_p4.push(mk(
            "p4-7h",
            4,
            &["packages/p4/src/lib.rs"],
            Some(now_ms - 7 * hour_ms),
        ));
        assert_eq!(
            ids(select_fast_path_or_batch(older_p4, Some(6), now_ms, &cfg)),
            vec!["p2-0", "p2-1", "p2-2", "p2-3", "p2-4", "p4-7h"]
        );
    }
}

#[tokio::test]
async fn aged_p3_trailing_slot_does_not_affect_load_ready_candidates_or_prior_baseline_red() {
    use std::sync::Mutex;

    let tmp = tempfile::tempdir().unwrap();
    let store = in_memory_store();
    let caller = Caller::new("human:owner");
    let now_ms = store.now_ms();
    let hour_ms: i64 = 60 * 60 * 1_000;

    let mut cfg = FlywheelConfig {
        enabled: true,
        scope_channels: vec!["imp::flywheel".into()],
        ..Default::default()
    };
    cfg.landing.merge_train_enabled = true;
    cfg.landing.max_batch_size = Some(6);
    cfg.landing.submit_cmd = Some(vec!["echo".into()]);
    cfg.landing.integration_prepare_cmd = Some(vec!["echo".into()]);
    cfg.landing.integration_stack_cmd = Some(vec!["echo".into()]);
    cfg.landing.integration_rebase_cmd = Some(vec!["echo".into()]);
    cfg.landing.pre_submit_verify_cmds = vec![vec!["echo".into()]];

    for i in 0..6 {
        store
            .commit_as(
                &caller,
                &[],
                &[impromptu_store::CommitOp::PutNode {
                    id: Some(format!("p2-{i}")),
                    owner: "human:owner".into(),
                    body: json!({
                        "title": format!("p2-{i}"),
                        "priority": 2,
                        "created_ms": now_ms - 20 * 60 * 1_000 + (i as i64),
                        "approved_at_ms": now_ms - 20 * 60 * 1_000,
                        "file_scopes": [format!("packages/p2_{i}/src/lib.rs")],
                        "pending_change": format!("cl/800{i}"),
                    }),
                    tags: vec![
                        "task".into(),
                        "channel:imp::flywheel".into(),
                        "status:approved".into(),
                    ],
                }],
            )
            .unwrap();
    }
    store
        .commit_as(
            &caller,
            &[],
            &[impromptu_store::CommitOp::PutNode {
                id: Some("p3-aged".into()),
                owner: "human:owner".into(),
                body: json!({
                    "title": "p3-aged",
                    "priority": 3,
                    "created_ms": now_ms - 8 * hour_ms,
                    "approved_at_ms": now_ms - 8 * hour_ms,
                    "file_scopes": ["packages/p3_aged/src/lib.rs"],
                    "pending_change": "cl/8099",
                }),
                tags: vec![
                    "task".into(),
                    "channel:imp::flywheel".into(),
                    "status:approved".into(),
                ],
            }],
        )
        .unwrap();

    // 1. load_ready_candidates (preemption path) remains strictly priority-ordered.
    let train_ro = new_test_train(store.clone(), cfg.clone());
    let mt_ro = MergeTrainCoordinator::new(&train_ro, Arc::new(ShellIntegrationWorkspaceOps));
    let ready_ids: Vec<String> = mt_ro
        .load_ready_candidates(&cfg, now_ms)
        .unwrap()
        .into_iter()
        .map(|n| n.id)
        .collect();
    assert_eq!(
        ready_ids,
        vec!["p2-0", "p2-1", "p2-2", "p2-3", "p2-4", "p2-5"],
        "load_ready_candidates preemption must stay strictly priority-ordered"
    );

    // 2. prior_baseline_red recovery path remains unaffected (no aged P3 injection).
    struct RecordBatchOps {
        ws: PathBuf,
        verified_batches: Mutex<Vec<Vec<String>>>,
    }
    impl IntegrationWorkspaceOps for RecordBatchOps {
        fn reset_and_prepare<'a>(
            &'a self,
            min_rev: Option<u64>,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<IntegrationPrepReceipt, String>> {
            Box::pin(async move {
                Ok(IntegrationPrepReceipt {
                    workspace_root: self.ws.clone(),
                    base_rev: Some(min_rev.unwrap_or(500).max(500)),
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
            _prep: &'a IntegrationPrepReceipt,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, Result<StackCandidateOutcome, String>> {
            Box::pin(async move {
                Ok(StackCandidateOutcome::Merged {
                    rev_id: task.id.clone(),
                    changed_files: extract_task_scopes(task),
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
            Box::pin(async move {
                self.verified_batches
                    .lock()
                    .unwrap()
                    .push(stacked.iter().map(|n| n.id.clone()).collect());
                Ok(VerifyStackOutcome::Passed {
                    checks: vec!["rust#0".into()],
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
                    head_rev: base_rev.unwrap_or(500),
                })
            })
        }
    }

    struct NoopSubmitRunner;
    impl crate::promote_train::SubmitRunner for NoopSubmitRunner {
        fn run_submit<'a>(
            &'a self,
            task: &'a Node,
            _cfg: &'a FlywheelConfig,
        ) -> BoxFuture<'a, SubmitOutcome> {
            Box::pin(async move {
                let cl = task_pending_cl_str(task)
                    .and_then(|s| crate::landing_gate::parse_cl_number(&s))
                    .unwrap_or(9999);
                SubmitOutcome::Submitted {
                    submitted_cl: cl,
                    receipt: json!({ "submitted_cl": cl }),
                }
            })
        }
    }

    let ops = Arc::new(RecordBatchOps {
        ws: tmp.path().to_path_buf(),
        verified_batches: Mutex::new(Vec::new()),
    });
    let train = PromoteTrain::with_runners(
        store.as_hooked_backend(),
        caller,
        Arc::new(std::sync::RwLock::new(cfg.clone())),
        Arc::new(NoopSubmitRunner),
        Arc::new(crate::promote_train::CmdPromoteRunner),
    )
    .with_integration_ops(ops.clone());

    // Seed prior_baseline_red detected before the fresh P2s so all 6 P2s are fresh.
    let (mut mt_state, ver) = train.load_merge_train_state().unwrap();
    mt_state.baseline_red = Some(BaselineRedDiagnostic {
        batch_id: 1,
        base_rev: Some(500),
        failing_check: "rust#0".into(),
        error: "baseline red".into(),
        deferred_task_ids: Vec::new(),
        detected_at_ms: now_ms - 10_000,
    });
    train.save_merge_train_state(&mt_state, ver).unwrap();

    let rep = train.run_submit_once().await.unwrap();
    let submitted_ids: Vec<String> = rep.submitted.into_iter().map(|(id, _)| id).collect();
    assert_eq!(
        submitted_ids,
        vec!["p2-0", "p2-1", "p2-2", "p2-3", "p2-4", "p2-5"],
        "prior_baseline_red selection must stay unaffected by aged P3 trailing-slot rule"
    );
    assert_eq!(
        *ops.verified_batches.lock().unwrap(),
        vec![vec![
            "p2-0".to_string(),
            "p2-1".to_string(),
            "p2-2".to_string(),
            "p2-3".to_string(),
            "p2-4".to_string(),
            "p2-5".to_string(),
        ]]
    );
}

#[tokio::test]
async fn verify_phase_timeout_cools_down_narrowed_bisect_bracket_and_preserves_p0_and_baseline_red_parity()
{
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn seed_task_with_prio(
        store: &impromptu_store::Store,
        id: &str,
        prio: u8,
        cl: &str,
        scope: &str,
        created_offset_ms: i64,
    ) {
        let caller = Caller::new("human:owner");
        let now_ms = store.now_ms();
        store
            .commit_as(
                &caller,
                &[],
                &[impromptu_store::CommitOp::PutNode {
                    id: Some(id.to_string()),
                    owner: "human:owner".into(),
                    body: json!({
                        "title": id,
                        "priority": prio,
                        "created_ms": now_ms - 10_000 + created_offset_ms,
                        "approved_at_ms": now_ms - 10_000 + created_offset_ms,
                        "file_scopes": [scope],
                        "pending_change": format!("cl/{cl}"),
                    }),
                    tags: vec![
                        "task".into(),
                        "channel:imp::flywheel".into(),
                        "status:approved".into(),
                        format!("priority:{prio}"),
                    ],
                }],
            )
            .unwrap();
    }

    fn make_cfg(ws: &Path, retry_backoff_ms: u64) -> FlywheelConfig {
        let mut cfg = FlywheelConfig {
            enabled: true,
            scope_channels: vec!["imp::flywheel".into()],
            ..Default::default()
        };
        cfg.landing.merge_train_enabled = true;
        cfg.landing.max_batch_size = Some(6);
        cfg.landing.submit_timeout_secs = 1;
        cfg.landing.verify_timeout_secs = Some(1);
        cfg.landing.retry_backoff_ms = retry_backoff_ms;
        cfg.landing.integration_workspace_root = Some(ws.to_string_lossy().into_owned());
        cfg.landing.submit_cmd = Some(vec!["echo".into()]);
        cfg.landing.integration_prepare_cmd = Some(vec!["echo".into()]);
        cfg.landing.integration_stack_cmd = Some(vec!["echo".into()]);
        cfg.landing.integration_rebase_cmd = Some(vec!["echo".into()]);
        cfg.landing.pre_submit_verify_cmds = vec![vec!["echo".into()]];
        cfg
    }

    let tmp = tempfile::tempdir().unwrap();
    let cfg = make_cfg(tmp.path(), 60_000);

    // --- EC1: Narrowed bracket lo=3, hi=4 on 6 tasks cools strictly stacked[3..=4] ---
    // Stacked[0..3] (including P0 t0) and stacked[5] stay free of TempFail/cooldown/streak bumps.
    {
        struct NarrowedBracketOps {
            ws: PathBuf,
        }
        impl IntegrationWorkspaceOps for NarrowedBracketOps {
            fn reset_and_prepare<'a>(
                &'a self,
                base_rev: Option<u64>,
                _cfg: &'a FlywheelConfig,
            ) -> BoxFuture<'a, Result<IntegrationPrepReceipt, String>> {
                Box::pin(async move {
                    Ok(IntegrationPrepReceipt {
                        workspace_root: self.ws.clone(),
                        base_rev: Some(base_rev.unwrap_or(900)),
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
                _prep: &'a IntegrationPrepReceipt,
                _cfg: &'a FlywheelConfig,
            ) -> BoxFuture<'a, Result<StackCandidateOutcome, String>> {
                let id = task.id.clone();
                Box::pin(async move {
                    Ok(StackCandidateOutcome::Merged {
                        rev_id: format!("rev/{id}"),
                        changed_files: vec![format!("packages/{id}/src/lib.rs")],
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
                let n = stacked.len();
                Box::pin(async move {
                    match n {
                        6 => {
                            tokio::time::sleep(Duration::from_millis(450)).await;
                            Ok(VerifyStackOutcome::Failed {
                                failing_check: "rust#0".into(),
                                error: "initial fail on //pkg:alpha".into(),
                            })
                        }
                        3 => {
                            tokio::time::sleep(Duration::from_millis(450)).await;
                            Ok(VerifyStackOutcome::Passed {
                                checks: vec!["rust#0".into()],
                                duration_ms: 450,
                            })
                        }
                        5 => {
                            tokio::time::sleep(Duration::from_millis(450)).await;
                            Ok(VerifyStackOutcome::Failed {
                                failing_check: "rust#0".into(),
                                error: "narrowed fail on //pkg:beta".into(),
                            })
                        }
                        _ => {
                            tokio::time::sleep(Duration::from_millis(2_500)).await;
                            Ok(VerifyStackOutcome::Passed {
                                checks: vec!["rust#0".into()],
                                duration_ms: 2_500,
                            })
                        }
                    }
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
                        head_rev: base_rev.unwrap_or(900),
                    })
                })
            }
        }

        let store = in_memory_store();
        seed_task_with_prio(&store, "t0", 0, "9100", "packages/t0/**", 0);
        for (i, id) in ["t1", "t2", "t3", "t4", "t5"].iter().enumerate() {
            seed_task_with_prio(
                &store,
                id,
                1,
                &format!("910{}", i + 1),
                &format!("packages/{id}/**"),
                (i as i64) + 1,
            );
        }
        let train = new_test_train(store.clone(), cfg.clone()).with_integration_ops(Arc::new(
            NarrowedBracketOps {
                ws: tmp.path().to_path_buf(),
            },
        ));
        let rep = train.run_submit_once().await.unwrap();
        assert_eq!(rep.tempfails, vec!["t3", "t4"], "EC1: only [3..=4] cooled: {rep:?}");
        assert_eq!(
            rep.deferred,
            vec!["t0", "t1", "t2", "t5"],
            "EC1: passed prefix + trailing deferred once: {rep:?}"
        );
        for id in ["t0", "t1", "t2", "t5"] {
            let node = store.node_get(id).unwrap().unwrap();
            assert!(node.body.get("last_submit_error").is_none(), "{id} clean");
            assert!(node.body.get("submit_next_retry_at_ms").is_none(), "{id} no cooldown");
            assert_eq!(train.tempfail_streak(id), 0, "{id} streak untouched");
        }
        for id in ["t3", "t4"] {
            let node = store.node_get(id).unwrap().unwrap();
            let err = node.body["last_submit_error"].as_str().expect("cooled error");
            assert!(err.contains("narrowed fail on //pkg:beta"), "{id}: {err}");
            assert!(
                node.body["submit_next_retry_at_ms"].as_i64().unwrap_or(0) > store.now_ms(),
                "{id} cooldown set"
            );
            assert_eq!(
                node.body
                    .get("submit_consecutive_failures")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                0,
                "{id} TempFail must not bump submit_consecutive_failures"
            );
            assert_eq!(train.tempfail_streak(id), 1, "{id} streak == 1");
        }
        let events = store.events_since(0, None).unwrap();
        let dev = events
            .iter()
            .find(|e| {
                e.kind == EVENT_TRACE_PROMOTE_TRAIN
                    && e.payload["action"] == ACTION_MERGE_TRAIN_DEFERRED
            })
            .expect("deferred event")
            .payload
            .clone();
        assert_eq!(dev["tempfail_task_id"], "t3");
        assert_eq!(dev["tempfail_task_ids"], json!(["t3", "t4"]));
        assert_eq!(dev["deferred_task_ids"], json!(["t0", "t1", "t2", "t5"]));

        // EC4a: P0 t0 in stacked[..lo] stays immediately eligible for the next batch (streak == 0),
        // while cooled t3/t4 are excluded.
        let mt = MergeTrainCoordinator::new(&train, Arc::new(ShellIntegrationWorkspaceOps));
        let next_ready: Vec<String> = mt
            .load_ready_candidates(&cfg, store.now_ms())
            .unwrap()
            .into_iter()
            .map(|n| n.id)
            .collect();
        assert_eq!(next_ready, vec!["t0", "t1", "t2", "t5"]);
    }

    // --- EC2: lo == 0 (even with narrowed hi < len - 1 before any narrow_pass) cools strictly [0] ---
    {
        struct LoZeroOps {
            ws: PathBuf,
        }
        impl IntegrationWorkspaceOps for LoZeroOps {
            fn reset_and_prepare<'a>(
                &'a self,
                base_rev: Option<u64>,
                _cfg: &'a FlywheelConfig,
            ) -> BoxFuture<'a, Result<IntegrationPrepReceipt, String>> {
                Box::pin(async move {
                    Ok(IntegrationPrepReceipt {
                        workspace_root: self.ws.clone(),
                        base_rev: Some(base_rev.unwrap_or(910)),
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
                _prep: &'a IntegrationPrepReceipt,
                _cfg: &'a FlywheelConfig,
            ) -> BoxFuture<'a, Result<StackCandidateOutcome, String>> {
                let id = task.id.clone();
                Box::pin(async move {
                    Ok(StackCandidateOutcome::Merged {
                        rev_id: format!("rev/{id}"),
                        changed_files: vec![format!("packages/{id}/src/lib.rs")],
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
                let n = stacked.len();
                Box::pin(async move {
                    match n {
                        4 | 2 => {
                            // n=4 fails, mid=1 (n=2) also fails -> lo=0, hi=1 (< len-1), then
                            // mid=0 (n=1) exhausts budget.
                            tokio::time::sleep(Duration::from_millis(650)).await;
                            Ok(VerifyStackOutcome::Failed {
                                failing_check: "rust#0".into(),
                                error: format!("fail at n={n}"),
                            })
                        }
                        _ => {
                            tokio::time::sleep(Duration::from_millis(2_500)).await;
                            Ok(VerifyStackOutcome::Passed {
                                checks: vec!["rust#0".into()],
                                duration_ms: 2_500,
                            })
                        }
                    }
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
                        head_rev: base_rev.unwrap_or(910),
                    })
                })
            }
        }

        let store = in_memory_store();
        for (i, id) in ["z0", "z1", "z2", "z3"].iter().enumerate() {
            seed_task_with_prio(
                &store,
                id,
                1,
                &format!("920{i}"),
                &format!("packages/{id}/**"),
                i as i64,
            );
        }
        let train = new_test_train(store.clone(), cfg.clone()).with_integration_ops(Arc::new(
            LoZeroOps {
                ws: tmp.path().to_path_buf(),
            },
        ));
        let rep = train.run_submit_once().await.unwrap();
        assert_eq!(rep.tempfails, vec!["z0"], "EC2: lo==0 cools strictly stacked[0]: {rep:?}");
        assert_eq!(rep.deferred, vec!["z1", "z2", "z3"]);
        let events = store.events_since(0, None).unwrap();
        let dev = events
            .iter()
            .find(|e| {
                e.kind == EVENT_TRACE_PROMOTE_TRAIN
                    && e.payload["action"] == ACTION_MERGE_TRAIN_DEFERRED
            })
            .expect("deferred event")
            .payload
            .clone();
        assert_eq!(dev["tempfail_task_id"], "z0");
        assert_eq!(dev["tempfail_task_ids"], json!(["z0"]));
        assert_eq!(dev["deferred_task_ids"], json!(["z1", "z2", "z3"]));
    }

    // --- EC3a: Boundary brackets (empty, hi==lo, hi==len-1, lo>=len clamp, no duplicate deferred) ---
    {
        let store = in_memory_store();
        for (i, id) in ["b0", "b1", "b2", "b3"].iter().enumerate() {
            seed_task_with_prio(
                &store,
                id,
                1,
                &format!("930{i}"),
                &format!("packages/{id}/**"),
                i as i64,
            );
        }
        let train = new_test_train(store.clone(), cfg.clone());
        let mt = MergeTrainCoordinator::new(&train, Arc::new(ShellIntegrationWorkspaceOps));
        let load_stacked = || -> Vec<StackedCandidate> {
            ["b0", "b1", "b2", "b3"]
                .iter()
                .map(|id| StackedCandidate {
                    task: store.node_get(id).unwrap().unwrap(),
                    changed_files: vec![format!("packages/{id}/src/lib.rs")],
                })
                .collect()
        };

        // Empty stack -> no-op.
        let mut bctx_empty = BatchRunCtx::new(1, None, store.now_ms(), None, None, false, &cfg);
        let mut empty_vec = Vec::new();
        mt.defer_on_verify_phase_exhausted(&mut bctx_empty, &mut empty_vec, "timeout", Some((1, 2)));
        assert!(bctx_empty.report.tempfails.is_empty() && bctx_empty.report.deferred.is_empty());

        // hi == lo (lo=2, hi=2) -> cools strictly b2; b0,b1,b3 deferred once (even if b0 pre-deferred).
        let mut bctx_eq = BatchRunCtx::new(2, None, store.now_ms(), None, None, false, &cfg);
        bctx_eq.report.deferred.push("b0".into());
        let mut s_eq = load_stacked();
        mt.defer_on_verify_phase_exhausted(&mut bctx_eq, &mut s_eq, "timeout eq", Some((2, 2)));
        assert_eq!(bctx_eq.report.tempfails, vec!["b2"]);
        assert_eq!(bctx_eq.report.deferred, vec!["b0", "b1", "b3"]);

        // hi == len - 1 (lo=2, hi=3) -> cools b2, b3; b0, b1 deferred.
        let mut bctx_tail = BatchRunCtx::new(3, None, store.now_ms(), None, None, false, &cfg);
        let mut s_tail = load_stacked();
        mt.defer_on_verify_phase_exhausted(&mut bctx_tail, &mut s_tail, "timeout tail", Some((2, 3)));
        assert_eq!(bctx_tail.report.tempfails, vec!["b2", "b3"]);
        assert_eq!(bctx_tail.report.deferred, vec!["b0", "b1"]);

        // Defensive lo >= len (lo=4, hi=5) -> falls back to stacked[0] without panic.
        let mut bctx_oob = BatchRunCtx::new(4, None, store.now_ms(), None, None, false, &cfg);
        let mut s_oob = load_stacked();
        mt.defer_on_verify_phase_exhausted(&mut bctx_oob, &mut s_oob, "timeout oob", Some((4, 5)));
        assert_eq!(bctx_oob.report.tempfails, vec!["b0"]);
        assert_eq!(bctx_oob.report.deferred, vec!["b1", "b2", "b3"]);

        // Non-bisect (bracket = None) -> cools strictly stacked[0].
        let mut bctx_none = BatchRunCtx::new(5, None, store.now_ms(), None, None, false, &cfg);
        let mut s_none = load_stacked();
        mt.defer_on_verify_phase_exhausted(&mut bctx_none, &mut s_none, "timeout non-bisect", None);
        assert_eq!(bctx_none.report.tempfails, vec!["b0"]);
        assert_eq!(bctx_none.report.deferred, vec!["b1", "b2", "b3"]);
    }

    // --- EC3b: Err(TempFail) during prefix prepare after lo > 0 while verify_phase_exhausted() ---
    // Captures (lo, hi) = (2, 3) instead of losing it at the caller's Err(TempFail) fallback.
    {
        struct PrepareTempFailAfterNarrowOps {
            ws: PathBuf,
            prepare_calls: AtomicUsize,
        }
        impl IntegrationWorkspaceOps for PrepareTempFailAfterNarrowOps {
            fn reset_and_prepare<'a>(
                &'a self,
                base_rev: Option<u64>,
                _cfg: &'a FlywheelConfig,
            ) -> BoxFuture<'a, Result<IntegrationPrepReceipt, String>> {
                Box::pin(async move {
                    Ok(IntegrationPrepReceipt {
                        workspace_root: self.ws.clone(),
                        base_rev: Some(base_rev.unwrap_or(920)),
                    })
                })
            }
            fn reset_and_prepare_checked<'a>(
                &'a self,
                base_rev: Option<u64>,
                _cfg: &'a FlywheelConfig,
            ) -> BoxFuture<'a, Result<IntegrationPrepReceipt, PromoteCmdError>> {
                let n = self.prepare_calls.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    // Call 0: initial assemble; Call 1: mid=1 (n=2, passes -> lo=2);
                    // Call 2: mid=2 (n=3) after budget expires (since base_rev advances or reuse
                    // isn't taken after force/stale, or mid=1 skips doc hygiene -> no reusable
                    // prefix) returns TempFail after sleeping past the 2s verify phase budget.
                    if n >= 2 {
                        tokio::time::sleep(Duration::from_millis(900)).await;
                        return Err(PromoteCmdError::TempFail(
                            "exit 75: prepare tempfail after lo>0".into(),
                        ));
                    }
                    Ok(IntegrationPrepReceipt {
                        workspace_root: self.ws.clone(),
                        base_rev: Some(base_rev.unwrap_or(920)),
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
                _prep: &'a IntegrationPrepReceipt,
                _cfg: &'a FlywheelConfig,
            ) -> BoxFuture<'a, Result<StackCandidateOutcome, String>> {
                let id = task.id.clone();
                Box::pin(async move {
                    Ok(StackCandidateOutcome::Merged {
                        rev_id: format!("rev/{id}"),
                        changed_files: vec![format!("packages/{id}/src/lib.rs")],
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
                let n = stacked.len();
                Box::pin(async move {
                    match n {
                        4 => {
                            tokio::time::sleep(Duration::from_millis(700)).await;
                            Ok(VerifyStackOutcome::Failed {
                                failing_check: "rust#0".into(),
                                error: "initial fail on 4".into(),
                            })
                        }
                        2 => {
                            tokio::time::sleep(Duration::from_millis(700)).await;
                            Ok(VerifyStackOutcome::Passed {
                                checks: vec!["rust#0".into()],
                                duration_ms: 700,
                            })
                        }
                        _ => {
                            // First attempt on n=3 returns a retryable stale-base error so
                            // `force_head_reset` forces a `prepare_workspace` call on the next
                            // iteration while `lo == 2, hi == 3`.
                            tokio::time::sleep(Duration::from_millis(200)).await;
                            Ok(VerifyStackOutcome::Failed {
                                failing_check: "rust#0".into(),
                                error: "stale base_rev: please sync".into(),
                            })
                        }
                    }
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
                        head_rev: base_rev.unwrap_or(920),
                    })
                })
            }
        }

        let store = in_memory_store();
        for (i, id) in ["p0", "p1", "p2", "p3"].iter().enumerate() {
            seed_task_with_prio(
                &store,
                id,
                1,
                &format!("940{i}"),
                &format!("packages/{id}/**"),
                i as i64,
            );
        }
        let train = new_test_train(store.clone(), cfg.clone()).with_integration_ops(Arc::new(
            PrepareTempFailAfterNarrowOps {
                ws: tmp.path().to_path_buf(),
                prepare_calls: AtomicUsize::new(0),
            },
        ));
        let rep = train.run_submit_once().await.unwrap();
        assert_eq!(
            rep.tempfails,
            vec!["p2", "p3"],
            "EC3b: prepare Err(TempFail) after lo=2,hi=3 must cool [2..=3]: {rep:?}"
        );
        assert_eq!(rep.deferred, vec!["p0", "p1"]);
    }

    // --- EC4: should_hold_for_imminent_p0 & prior_baseline_red parity ---
    {
        let store = in_memory_store();
        // P0 in stacked[..lo] (p0_head), P1s in [1..3], P0 in narrowed failing bracket [3..=4].
        seed_task_with_prio(&store, "p0_head", 0, "9500", "packages/p0_head/**", 0);
        seed_task_with_prio(&store, "p1_a", 1, "9501", "packages/p1_a/**", 1);
        seed_task_with_prio(&store, "p1_b", 1, "9502", "packages/p1_b/**", 2);
        seed_task_with_prio(&store, "p0_culprit", 0, "9503", "packages/p0_culprit/**", 3);
        seed_task_with_prio(&store, "p1_culprit", 1, "9504", "packages/p1_culprit/**", 4);

        let train = new_test_train(store.clone(), cfg.clone());
        let mt = MergeTrainCoordinator::new(&train, Arc::new(ShellIntegrationWorkspaceOps));
        let mut bctx = BatchRunCtx::new(6, None, store.now_ms(), None, None, false, &cfg);
        let mut stacked: Vec<StackedCandidate> =
            ["p0_head", "p1_a", "p1_b", "p0_culprit", "p1_culprit"]
                .iter()
                .map(|id| StackedCandidate {
                    task: store.node_get(id).unwrap().unwrap(),
                    changed_files: vec![format!("packages/{id}/src/lib.rs")],
                })
                .collect();
        mt.defer_on_verify_phase_exhausted(&mut bctx, &mut stacked, "timeout p0", Some((3, 4)));

        let now_ms = store.now_ms();
        let approved = train.load_approved_flywheel_tasks_pub(&cfg).unwrap();
        let ready = mt.filter_ready_candidates(&approved, now_ms);
        // When stacked[..lo] contains P0 (min_ready_prio == 0), should_hold_for_imminent_p0 is false.
        assert!(
            !mt.should_hold_for_imminent_p0(&approved, &ready, None, now_ms, &cfg),
            "ready P0 in stacked[..lo] must not be held behind cooled P0 in [lo..=hi]"
        );

        // When stacked[..lo] contains only P1+ and cooled P0 is on first TempFail, hold is bounded
        // by retry_backoff_ms (true on streak==1, false once streak > 1 so it never deadlocks).
        let ready_p1_only: Vec<Node> = ready
            .iter()
            .filter(|n| n.id != "p0_head")
            .cloned()
            .collect();
        assert!(
            mt.should_hold_for_imminent_p0(&approved, &ready_p1_only, None, now_ms, &cfg),
            "first TempFail on P0 in [lo..=hi] holds P1+ within retry_backoff_ms"
        );
        // Second TempFail on p0_culprit pushes tempfail_streak to 2 (> 1) -> releases P1+ hold.
        let mut bctx2 = BatchRunCtx::new(7, None, store.now_ms(), None, None, false, &cfg);
        let mut s2 = vec![StackedCandidate {
            task: store.node_get("p0_culprit").unwrap().unwrap(),
            changed_files: vec!["packages/p0_culprit/src/lib.rs".into()],
        }];
        mt.defer_on_verify_phase_exhausted(&mut bctx2, &mut s2, "timeout p0 2nd", None);
        assert_eq!(train.tempfail_streak("p0_culprit"), 2);
        let approved2 = train.load_approved_flywheel_tasks_pub(&cfg).unwrap();
        assert!(
            !mt.should_hold_for_imminent_p0(&approved2, &ready_p1_only, None, store.now_ms(), &cfg),
            "second TempFail (streak > 1) must not hold P1+ indefinitely"
        );

        // prior_baseline_red parity: deferred tasks with updated_at <= detected_at_ms stay deferred.
        let diag = BaselineRedDiagnostic {
            batch_id: 6,
            base_rev: Some(950),
            failing_check: "rust#0".into(),
            error: "base red".into(),
            deferred_task_ids: vec!["p1_a".into()],
            detected_at_ms: store.now_ms() + 1_000,
        };
        let p1_a_node = store.node_get("p1_a").unwrap().unwrap();
        assert!(diag.is_deferred(&p1_a_node));
        assert!(
            !mt.should_hold_for_imminent_p0(&approved2, &ready_p1_only, Some(&diag), store.now_ms(), &cfg)
        );
    }
}
