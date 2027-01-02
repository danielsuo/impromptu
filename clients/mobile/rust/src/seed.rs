//! Compact Sudoku-game sample Store seeder (`demo.sqlite`) with deterministic timestamps & counts.
//!
//! Seeds through the canonical domain engines (`impromptu_swarm`, `impromptu_tasks`,
//! `impromptu_knowledge`, `impromptu_diff`, `impromptu_flywheel`, `impromptu_views`,
//! and `impromptu_models`) under an enforced strict `GraphSchemaRegistry` so
//! `demo.sqlite` can never drift from the live `impromptu_store` schema or node contracts.

use crate::bundle::{sha256_hex, write_atomic_file};
use crate::runtime::register_embedded_mobile_builtins;
use impromptu_diff::{
    AnchorTarget, AttentionEntry, AuthorKind, ChangeState, CheckRun, CheckState, CommentAnchor,
    CommentAuthor, CommentKind, DiffCaptureReq, DiffEngine, DiffIngestReviewReq, DiffSide,
    ParticipantRole, ReviewCommentUpsert, ReviewParticipant, ReviewState, ReviewStatus,
    ReviewSyncDelta, ReviewVerdict, ViewerRelation, DIFF_SCHEMA_VERSION,
};
use impromptu_flywheel::coordination_health::{
    evaluate_coordination_axioms, CoordinationAuditOptions, COORDINATION_AXIOMS_SUITE_ID,
};
use impromptu_flywheel::health::{
    health_snapshot_node_id, FlywheelHealthSnapshot, HealthHistoryPoint,
    FLYWHEEL_HEALTH_SNAPSHOT_TAG,
};
use impromptu_flywheel::{HealthGateMode, HealthSuiteKind};
use impromptu_knowledge::{
    CreateKnowledgeReq, Knowledge, KnowledgeConfig, KnowledgeLinks, ARTIFACT_NODE_KIND,
};
use impromptu_models::catalog::apply_catalog_delta;
use impromptu_models::wire::derive_guardrail_share;
use impromptu_models::{
    CapabilityValue, CatalogDelta, CatalogModelEntry, GuardrailAxis, GuardrailAxisKind,
    GuardrailCompleteness, QuotaConstraint, QuotaPoolKind, QuotaProfile, QuotaSnapshot,
};
use impromptu_store::{
    open_store_path, Caller, CommitOp, GraphSchemaRegistry, NodeKind, NodeQuery, NodeSchema, Store,
};
use impromptu_swarm::actors::{actor_upsert, ActorUpsertReq};
use impromptu_swarm::conversation::{reply_in_store, ReplyReq};
use impromptu_swarm::{channel_create, ChannelCreateReq};
use impromptu_tasks::{TaskCreateReq, TaskEngine, TaskStatus, TaskUpdateReq, TasksConfig};
use impromptu_views::{
    ViewClassSaveReq, ViewInstanceCreateReq, ViewOrigin, ViewParadigm, ViewSurface, ViewsConfig,
    ViewsEngine, DEFAULT_WORKBENCH_ID,
};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

pub const DEMO_SEED_VERSION: u32 = 2;
/// Fixed base epoch (`2026-12-01T17:00:00Z`) used to normalize seeded timestamps deterministically.
pub const DEMO_BASE_EPOCH_MS: i64 = 1_796_144_400_000;
/// Human handle shown in Demo Mode (resolved to canonical single-user `human:owner` for writes).
pub const DEMO_HUMAN_HANDLE: &str = "alex";
const DEMO_CHANNEL: &str = "sudoku";
pub(crate) const DEMO_OWNER_ID: &str = "human:owner";
/// Total timeline span of the seeded Sudoku narrative (`48 minutes`), ending at `DEMO_BASE_EPOCH_MS`.
const DEMO_TIMELINE_SPAN_MS: i64 = 48 * 60_000;

const SUDOKU_HINT_PATCH: &str = "\
diff --git a/src/hint.rs b/src/hint.rs
new file mode 100644
index 0000000..c91a4e2
--- /dev/null
+++ b/src/hint.rs
@@ -0,0 +1,27 @@
+use crate::solver::Board;
+
+#[derive(Debug, Clone, PartialEq, Eq)]
+pub struct Hint {
+    pub row: usize,
+    pub col: usize,
+    pub digit: u8,
+    pub strategy: &'static str,
+    pub candidate_mask: u16,
+}
+
+/// Finds the simplest non-spoiling next move (naked single before hidden single).
+pub fn next_hint(board: &Board) -> Option<Hint> {
+    for row in 0..9 {
+        for col in 0..9 {
+            if board.cell(row, col) != 0 {
+                continue;
+            }
+            let mask = board.candidates(row, col);
+            if mask.count_ones() == 1 {
+                let digit = (mask.trailing_zeros() + 1) as u8;
+                return Some(Hint { row, col, digit, strategy: \"naked_single\", candidate_mask: mask });
+            }
+        }
+    }
+    board.find_hidden_single()
+}
diff --git a/src/solver.rs b/src/solver.rs
index 4b82d10..8f310ab 100644
--- a/src/solver.rs
+++ b/src/solver.rs
@@ -18,6 +18,11 @@ impl Board {
         !(self.row_mask[row] | self.col_mask[col] | self.box_mask[box_index(row, col)]) & 0x1ff
     }
 
+    pub fn has_unique_solution(&self) -> bool {
+        let mut scratch = self.clone();
+        scratch.count_solutions(2) == 1
+    }
+
     pub fn cell(&self, row: usize, col: usize) -> u8 {
         self.cells[row * 9 + col]
     }
";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DemoSeedCounts {
    pub channels: usize,
    pub threads: usize,
    pub messages: usize,
    pub tasks: usize,
    pub actors: usize,
    pub knowledge_docs: usize,
    pub diff_snapshots: usize,
    pub flywheel_snapshots: usize,
    pub views: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DemoManifest {
    pub schema_version: u32,
    pub seed_version: u32,
    pub app_version: String,
    pub ui_version: String,
    pub workspace: String,
    pub sqlite_sha256: String,
    pub sqlite_bytes: u64,
    pub counts: DemoSeedCounts,
}

/// Builds the strict first-party `GraphSchemaRegistry` covering every node and
/// edge kind in `demo.sqlite` (and in live embedded Demo Mode mutations).
pub fn build_strict_demo_schema_registry() -> Result<GraphSchemaRegistry, String> {
    let mut reg = GraphSchemaRegistry::new()
        .with_enforce_registered_schemas(true)
        .with_require_non_empty_edge_kinds(true);
    register_demo_graph_schemas(&mut reg)?;
    Ok(reg)
}

pub fn register_demo_graph_schemas(reg: &mut GraphSchemaRegistry) -> Result<(), String> {
    impromptu_tasks::register_tasks_graph_schemas(reg)?;
    impromptu_swarm::register_swarm_graph_schemas(reg)?;
    impromptu_swarm::register_legacy_goal_graph_schema(reg)?;
    impromptu_flywheel::register_flywheel_graph_schemas(reg)?;
    impromptu_feedback::register_feedback_graph_schemas(reg)?;
    impromptu_services::register_services_graph_schemas(reg)?;
    impromptu_knowledge::register_knowledge_graph_schemas(reg)?;
    impromptu_insights::register_insights_graph_schemas(reg)?;
    impromptu_diff::policy::register_diff_graph_schemas(reg)?;
    impromptu_views::register_views_graph_schemas(reg)?;
    impromptu_agents::coordinator::register_agent_graph_schemas(reg)?;
    for kind in ["ui_construction", "onboarding_state"] {
        let schema = NodeSchema::new(NodeKind::new(kind)?);
        if reg.node_schema(kind).is_none_or(|cur| cur != &schema) {
            reg.register_node(schema)?;
        }
    }
    impromptu_store::register_known_node_kinds(
        reg.node_schemas().into_iter().map(|s| s.kind.as_str()),
    );
    Ok(())
}

fn open_strict_seeded_store(path: &Path) -> Result<Arc<Store>, String> {
    seed_owner_sqlite_path(path, DEMO_OWNER_ID)?;
    register_embedded_mobile_builtins();
    let store = open_store_path(path)?;
    Ok(Arc::new(store))
}

/// Seeds `principal` as an active `owner` row in the local SQLite store at `path`
/// before opening it through the in-process `impromptu-store` RPC server
/// (works uniformly with both unified `impromptu_store/sqlite` and split
/// `--cfg=split_store_sqlite` builds with zero child-process spawning).
pub fn seed_owner_sqlite_path(path: &Path, principal: &str) -> Result<(), String> {
    #[cfg(not(split_store_sqlite))]
    {
        impromptu_store::seed_store_owner_path(path, principal)
    }
    #[cfg(split_store_sqlite)]
    {
        impromptu_store_sqlite::seed_store_owner_path(path, principal)
    }
}

/// Generates a fresh, compact, WAL-checkpointed `demo.sqlite` (and optional
/// `demo-manifest.json`) focused on developing a Sudoku game.
pub fn seed_demo_store(
    output_db: &Path,
    manifest_out: Option<&Path>,
    app_version: &str,
    ui_version: &str,
) -> Result<DemoManifest, String> {
    crate::bundle::parse_semver(app_version)?;
    if !crate::bundle::is_valid_ui_version(ui_version) {
        return Err(format!("invalid ui_version '{ui_version}'"));
    }
    let parent = output_db
        .parent()
        .ok_or_else(|| format!("output_db has no parent: {}", output_db.display()))?;
    fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;

    let tmp_dir = tempfile::tempdir_in(parent).map_err(|e| format!("create seed tempdir: {e}"))?;
    let staged_db = tmp_dir.path().join("demo.sqlite");

    let counts = {
        let store = open_strict_seeded_store(&staged_db)?;
        populate_sudoku_workspace(&store)?
    };

    // Normalize all seeded timestamps onto a deterministic staggered 48m timeline
    // ending at `DEMO_BASE_EPOCH_MS`, then fold WAL into a single compact SQLite file.
    normalize_seeded_timestamps(&staged_db)?;
    checkpoint_and_vacuum(&staged_db)?;
    let verified = verify_seeded_demo_store(&staged_db)?;
    if verified != counts {
        return Err(format!(
            "demo.sqlite post-seed count mismatch: expected {counts:?}, got {verified:?}"
        ));
    }

    let bytes = fs::read(&staged_db).map_err(|e| format!("read staged demo.sqlite: {e}"))?;
    let sqlite_sha256 = sha256_hex(&bytes);
    let sqlite_bytes = bytes.len() as u64;

    // Remove any stale sidecars next to `output_db` before atomically installing.
    remove_sqlite_sidecars(output_db);
    write_atomic_file(output_db, &bytes)?;

    let manifest = DemoManifest {
        schema_version: 1,
        seed_version: DEMO_SEED_VERSION,
        app_version: app_version.to_string(),
        ui_version: ui_version.to_string(),
        workspace: DEMO_CHANNEL.to_string(),
        sqlite_sha256,
        sqlite_bytes,
        counts,
    };
    if let Some(mpath) = manifest_out {
        let mut json_bytes = serde_json::to_vec_pretty(&manifest)
            .map_err(|e| format!("serialize demo-manifest.json: {e}"))?;
        json_bytes.push(b'\n');
        write_atomic_file(mpath, &json_bytes)?;
    }
    Ok(manifest)
}

fn populate_sudoku_workspace(store: &Arc<Store>) -> Result<DemoSeedCounts, String> {
    let owner = Caller::human(DEMO_OWNER_ID)?;
    let builder = Caller::new("agent:solver");
    let reviewer = Caller::new("agent:reviewer");
    let flywheel = Caller::new("agent:flywheel");

    // 1. Actors: owner + 2 compact Sudoku agents (builder + reviewer).
    actor_upsert(
        store.as_ref(),
        &owner,
        ActorUpsertReq {
            id: Some(DEMO_OWNER_ID.into()),
            tags: vec!["human".into(), "role:owner".into()],
            handles: vec![DEMO_HUMAN_HANDLE.into(), "owner".into()],
            endpoints: None,
            working_on: None,
            spec: Some(json!({ "display_name": "Alex", "role": "owner" })),
            meta: Some(json!({ "status": "online" })),
            expected_version: None,
        },
    )?;
    let solver_actor = actor_upsert(
        store.as_ref(),
        &owner,
        ActorUpsertReq {
            id: Some("agent:solver".into()),
            tags: vec![
                "agent".into(),
                "role:worker".into(),
                "sudoku".into(),
                "rust".into(),
                "ui".into(),
            ],
            handles: vec!["solver".into()],
            endpoints: None,
            working_on: None,
            spec: Some(json!({
                "display_name": "solver",
                "role": "worker",
                "model": "claude-sonnet-4-6",
                "description": "Implements Sudoku generator, bitmask solver, and touch grid UI."
            })),
            meta: Some(json!({
                "status": "working",
                "active_form": "Implementing pencil-mark auto-clear on digit placement",
                "activity": "Wiring mobile touch keypad, pencil marks, and undo stack",
                "workspace": "sudoku"
            })),
            expected_version: None,
        },
    )?;
    actor_upsert(
        store.as_ref(),
        &owner,
        ActorUpsertReq {
            id: Some("agent:reviewer".into()),
            tags: vec!["agent".into(), "role:reviewer".into(), "sudoku".into()],
            handles: vec!["reviewer".into()],
            endpoints: None,
            working_on: None,
            spec: Some(json!({
                "display_name": "reviewer",
                "role": "reviewer",
                "model": "gemini-2.5-pro",
                "description": "Verifies puzzle uniqueness invariants, hint clarity, and touch ergonomics."
            })),
            meta: Some(json!({
                "status": "idle",
                "activity": "Reviewing non-spoiling hint highlighter patch",
                "workspace": "sudoku"
            })),
            expected_version: None,
        },
    )?;

    // 2. Channel: `#sudoku`.
    channel_create(
        store.as_ref(),
        &owner,
        ChannelCreateReq {
            name: DEMO_CHANNEL.into(),
            description: Some(
                "Developing a clean 9x9 Sudoku game: generator, solver, hints, and touch input."
                    .into(),
            ),
        },
    )
    .map_err(|e| format!("create #sudoku channel: {e}"))?;

    // 3. Two concise, realistic Sudoku threads (6 messages total).
    let t1 = reply_in_store(
        store.as_ref(),
        &owner,
        ReplyReq {
            body: "Let's build a clean 9x9 Sudoku game with guaranteed unique-solution puzzles, pencil marks, and a thumb-friendly number keypad.".into(),
            channel: Some(DEMO_CHANNEL.into()),
            to: vec!["solver".into()],
            ..Default::default()
        },
    )
    .map_err(|e| format!("seed thread 1 root: {e}"))?;

    reply_in_store(
        store.as_ref(),
        &builder,
        ReplyReq {
            body: "Shipped the symmetric clue-removal generator and 9-bit row/col/box constraint solver (sub-millisecond uniqueness check across Easy/Medium/Hard). Moving on to the touch keypad, pencil-mark toggle, and undo stack next.".into(),
            thread_id: Some(t1.message.id.clone()),
            channel: Some(DEMO_CHANNEL.into()),
            ..Default::default()
        },
    )
    .map_err(|e| format!("seed thread 1 reply 1: {e}"))?;

    reply_in_store(
        store.as_ref(),
        &reviewer,
        ReplyReq {
            body: "Verified `has_unique_solution()` stops counting at 2 and rejects ambiguous 24-clue boards; 42/42 solver and symmetry tests pass.".into(),
            thread_id: Some(t1.message.id.clone()),
            channel: Some(DEMO_CHANNEL.into()),
            ..Default::default()
        },
    )
    .map_err(|e| format!("seed thread 1 reply 2: {e}"))?;

    let t2 = reply_in_store(
        store.as_ref(),
        &owner,
        ReplyReq {
            body: "For the hint button, highlight the target cell and explain the rule first instead of filling the digit right away.".into(),
            channel: Some(DEMO_CHANNEL.into()),
            to: vec!["solver".into()],
            ..Default::default()
        },
    )
    .map_err(|e| format!("seed thread 2 root: {e}"))?;

    reply_in_store(
        store.as_ref(),
        &builder,
        ReplyReq {
            body: "Added `next_hint()` in `src/hint.rs`: first tap spotlights the cell + remaining candidate mask (`naked_single` before `hidden_single`), and a second tap fills the digit. Ready for review.".into(),
            thread_id: Some(t2.message.id.clone()),
            channel: Some(DEMO_CHANNEL.into()),
            to: vec!["reviewer".into()],
            ..Default::default()
        },
    )
    .map_err(|e| format!("seed thread 2 reply 1: {e}"))?;

    reply_in_store(
        store.as_ref(),
        &reviewer,
        ReplyReq {
            body: "Checking edge cases when a user has conflicting pencil marks entered — patch looks crisp and stays under 30 lines.".into(),
            thread_id: Some(t2.message.id.clone()),
            channel: Some(DEMO_CHANNEL.into()),
            ..Default::default()
        },
    )
    .map_err(|e| format!("seed thread 2 reply 2: {e}"))?;

    // 4. Five cohesive Sudoku tasks spanning done / in_review / in_progress / todo.
    let tasks = TaskEngine::new(store.clone());
    let tasks_cfg = TasksConfig::default();

    let task_gen = tasks.create(
        &owner,
        TaskCreateReq {
            id: Some("task-1".into()),
            title: "9x9 puzzle generator with unique-solution check".into(),
            summary: Some(
                "Generate rotational-symmetry puzzles across Easy, Medium, and Hard with exact single-solution verification.".into(),
            ),
            status: Some(TaskStatus::Done),
            priority: Some(1),
            owner: Some("solver".into()),
            channel: Some(DEMO_CHANNEL.into()),
            thread_id: Some(t1.message.id.clone()),
            tags: vec!["sudoku".into(), "engine".into()],
            acceptance: vec![
                "Every generated board has count_solutions(2) == 1".into(),
                "Deterministic output for a given 64-bit seed".into(),
            ],
            ..Default::default()
        },
    )?;

    let task_solver = tasks.create(
        &owner,
        TaskCreateReq {
            id: Some("task-2".into()),
            title: "Bitmask constraint solver (naked and hidden singles)".into(),
            summary: Some(
                "Track 9-bit row, column, and 3x3 box candidate masks with minimum-remaining-value search.".into(),
            ),
            status: Some(TaskStatus::Done),
            priority: Some(1),
            owner: Some("solver".into()),
            channel: Some(DEMO_CHANNEL.into()),
            thread_id: Some(t1.message.id.clone()),
            tags: vec!["sudoku".into(), "solver".into()],
            depends_on: vec![task_gen.task.id.clone()],
            ..Default::default()
        },
    )?;

    let task_hint = tasks.create(
        &owner,
        TaskCreateReq {
            id: Some("task-3".into()),
            title: "Non-spoiling hint highlighter with candidate overlay".into(),
            summary: Some(
                "Two-step hint flow: highlight the next deducible cell and rule on first tap, reveal digit on second tap.".into(),
            ),
            status: Some(TaskStatus::InProgress),
            priority: Some(1),
            owner: Some("solver".into()),
            channel: Some(DEMO_CHANNEL.into()),
            thread_id: Some(t2.message.id.clone()),
            reviewers: vec!["reviewer".into()],
            required_approvals: Some(1),
            tags: vec!["sudoku".into(), "hints".into(), "ux".into()],
            depends_on: vec![task_solver.task.id.clone()],
            ..Default::default()
        },
    )?;
    tasks.update(
        &builder,
        &tasks_cfg,
        TaskUpdateReq {
            task_id: task_hint.task.id.clone(),
            status: Some(TaskStatus::InReview),
            comment: Some("src/hint.rs ready with naked-single and hidden-single spotlight".into()),
            ..Default::default()
        },
    )?;

    let task_touch = tasks.create(
        &owner,
        TaskCreateReq {
            id: Some("task-4".into()),
            title: "Mobile touch keypad, pencil marks, and undo stack".into(),
            summary: Some(
                "44pt digit bar, one-tap notes toggle, conflict highlight, and reversible move history.".into(),
            ),
            status: Some(TaskStatus::InProgress),
            priority: Some(1),
            owner: Some("solver".into()),
            channel: Some(DEMO_CHANNEL.into()),
            thread_id: Some(t1.message.id.clone()),
            active_form: Some("Implementing pencil-mark auto-clear on digit placement".into()),
            steps: vec![
                "[x] 9x9 grid selection and peer row/col/box shading".into(),
                "[~] Pencil-mark toggle and auto-prune on placement".into(),
                "[ ] Multi-step undo/redo stack".into(),
            ],
            tags: vec!["sudoku".into(), "mobile".into(), "ui".into()],
            depends_on: vec![task_solver.task.id.clone()],
            ..Default::default()
        },
    )?;

    let _task_daily = tasks.create(
        &owner,
        TaskCreateReq {
            id: Some("task-5".into()),
            title: "Daily puzzle seed and pause-aware timer".into(),
            summary: Some(
                "Derive one shared Medium puzzle per calendar date and pause elapsed time when backgrounded.".into(),
            ),
            status: Some(TaskStatus::Todo),
            priority: Some(2),
            owner: Some("solver".into()),
            channel: Some(DEMO_CHANNEL.into()),
            thread_id: Some(t1.message.id.clone()),
            tags: vec!["sudoku".into(), "gameplay".into()],
            depends_on: vec![task_gen.task.id.clone(), task_touch.task.id.clone()],
            ..Default::default()
        },
    )?;

    // Link `agent:solver`'s `working_on` edge to `task-4`.
    actor_upsert(
        store.as_ref(),
        &builder,
        ActorUpsertReq {
            id: Some(solver_actor.id),
            tags: solver_actor.tags,
            handles: vec!["solver".into()],
            endpoints: None,
            working_on: Some(task_touch.task.id.clone()),
            spec: Some(solver_actor.spec),
            meta: Some(solver_actor.meta),
            expected_version: Some(solver_actor.version),
        },
    )?;

    // 5. One compact Sudoku diff artifact (`src/hint.rs` + `src/solver.rs`) with live review state.
    let diff = DiffEngine::new(store.as_hooked_backend());
    let patch_sha = sha256_hex(SUDOKU_HINT_PATCH.as_bytes());
    let change_ref = format!("patch:blob:{patch_sha}");
    let captured = diff
        .capture(
            &builder,
            &DiffCaptureReq {
                store: None,
                change_ref: change_ref.clone(),
                patch: Some(SUDOKU_HINT_PATCH.to_string()),
                title: Some("sudoku: add non-spoiling next_hint() and uniqueness helper".into()),
                label: Some("v1".into()),
                include_untracked: Some(false),
            },
        )
        .map_err(|e| format!("capture sudoku diff: {e}"))?;
    let snap_hash = captured.rev.snapshot_hash.clone();
    let rev_id = captured.rev.rev_id.clone();
    diff.ingest_review(
        &reviewer,
        &DiffIngestReviewReq {
            store: None,
            delta: ReviewSyncDelta {
                schema_version: DIFF_SCHEMA_VERSION,
                review: ReviewState {
                    schema_version: DIFF_SCHEMA_VERSION,
                    change_ref: change_ref.clone(),
                    provider: "patch".into(),
                    state: ChangeState::Pending,
                    status: Some(ReviewStatus::Open),
                    viewer_relation: ViewerRelation::Incoming,
                    latest_rev: rev_id.clone(),
                    participants: vec![
                        ReviewParticipant {
                            id: "solver".into(),
                            display_name: "solver".into(),
                            principal: Some("agent:solver".into()),
                            kind: AuthorKind::Agent,
                            role: ParticipantRole::Author,
                            verdict: ReviewVerdict::Pending,
                            verdict_rev: None,
                            in_attention: false,
                            attention_reason: None,
                            labels: Vec::new(),
                        },
                        ReviewParticipant {
                            id: "reviewer".into(),
                            display_name: "reviewer".into(),
                            principal: Some("agent:reviewer".into()),
                            kind: AuthorKind::Agent,
                            role: ParticipantRole::Reviewer,
                            verdict: ReviewVerdict::Approved,
                            verdict_rev: Some(rev_id.clone()),
                            in_attention: false,
                            attention_reason: None,
                            labels: Vec::new(),
                        },
                        ReviewParticipant {
                            id: DEMO_HUMAN_HANDLE.into(),
                            display_name: "Alex".into(),
                            principal: Some(DEMO_OWNER_ID.into()),
                            kind: AuthorKind::Human,
                            role: ParticipantRole::Reviewer,
                            verdict: ReviewVerdict::Pending,
                            verdict_rev: None,
                            in_attention: true,
                            attention_reason: Some("Confirm two-tap hint UX".into()),
                            labels: Vec::new(),
                        },
                    ],
                    requirements: Vec::new(),
                    checks: vec![CheckRun {
                        id: "sudoku-verify".into(),
                        name: "sudoku-verify (42/42)".into(),
                        state: CheckState::Passed,
                        rev_id: rev_id.clone(),
                        url: None,
                        findings: 0,
                        stale_snapshot: false,
                        detail: Some("0.8 ms generator p95".into()),
                    }],
                    attention_set: vec![AttentionEntry {
                        participant_id: DEMO_HUMAN_HANDLE.into(),
                        reason: Some("Confirm two-tap hint UX".into()),
                        at_ms: Some(DEMO_BASE_EPOCH_MS - 120_000),
                    }],
                    unresolved_count: 1,
                    external_url: None,
                    ..Default::default()
                },
                upserts: vec![ReviewCommentUpsert {
                    external_id: "c-hint-1".into(),
                    external_thread_id: "t-hint-1".into(),
                    parent_external_id: None,
                    anchor: CommentAnchor {
                        target: AnchorTarget::Line {
                            path: "src/hint.rs".into(),
                            side: DiffSide::New,
                            line: 22,
                            hunk_id: None,
                        },
                        rev_id,
                        snapshot_hash: snap_hash,
                        base_rev: None,
                        slice_id: None,
                        symbol: Some("next_hint".into()),
                        quote: Some(
                            "return Some(Hint { row, col, digit, strategy: \"naked_single\", candidate_mask: mask });"
                                .into(),
                        ),
                        quote_sha256: None,
                        context_before: Vec::new(),
                        context_after: Vec::new(),
                    },
                    body: "Clean ordering: trying `naked_single` across all 81 cells before `find_hidden_single()` always surfaces the easiest human deduction first. Consider ignoring user pencil-mark conflicts when computing `candidate_mask`.".into(),
                    kind: CommentKind::Note,
                    author: CommentAuthor {
                        id: "reviewer".into(),
                        display_name: "reviewer".into(),
                        principal: Some("agent:reviewer".into()),
                        kind: AuthorKind::Agent,
                        is_self: false,
                        trusted: true,
                    },
                    finding: None,
                    suggested_fix: None,
                    external_url: None,
                    remote_resolved: Some(false),
                    remote_etag: None,
                    start_column: None,
                    end_column: None,
                    reply_action: None,
                    resolved_reason: None,
                    provider_meta: None,
                    created_at_ms: Some(DEMO_BASE_EPOCH_MS - 240_000),
                    updated_at_ms: Some(DEMO_BASE_EPOCH_MS - 240_000),
                    publish_state: None,
                    status: None,
                }],
                ..Default::default()
            },
        },
    )
    .map_err(|e| format!("ingest sudoku review: {e}"))?;

    // 6. One compact Sudoku knowledge note.
    let knowledge = Knowledge::with_caller(store.clone(), KnowledgeConfig::default(), builder);
    knowledge.engine().create(CreateKnowledgeReq {
        id: Some("kn-000001".into()),
        kind: Some("doc".into()),
        title: "Sudoku Difficulty Tiers & Hint Ladder".into(),
        summary: Some(
            "Clue budgets, bitmask candidate representation, and two-tap hint progression for the Sudoku game.".into(),
        ),
        body: Some(json!(
            "## Difficulty Tiers\n\
             - **Easy** (36-40 clues): solvable with naked singles alone.\n\
             - **Medium** (30-35 clues): naked + hidden singles across rows, columns, and 3x3 boxes.\n\
             - **Hard** (24-29 clues): adds pointing pairs and naked pairs while keeping `count_solutions(2) == 1`.\n\n\
             ## Two-Tap Hint Flow\n\
             1. **Spotlight**: highlight `(row, col)`, its constraining unit, and the 9-bit `candidate_mask`.\n\
             2. **Apply**: place `digit` and push a reversible entry onto the undo stack.\n"
        )),
        format: Some("markdown".into()),
        scope: Some("shared".into()),
        tags: vec!["sudoku".into(), "design".into()],
        links: Some(KnowledgeLinks {
            threads: vec![t1.message.id, t2.message.id],
            tasks: vec![task_hint.task.id, task_touch.task.id],
            ..Default::default()
        }),
        user_facing: Some(true),
        ..Default::default()
    })?;

    // 7. One active Flywheel verification snapshot (`coordination_axioms`) generated by the exact
    // in-process `builtin:coordination_axioms --no-workspace` evaluator configured in `runtime.rs`,
    // so initial metrics and interactive `Run Due` / `Run All` stay 100% identical offline.
    let run_ms = DEMO_BASE_EPOCH_MS - 180_000;
    let audit_opts = CoordinationAuditOptions {
        suite_id: COORDINATION_AXIOMS_SUITE_ID.into(),
        scan_workspace: false,
        scan_store: true,
        ..CoordinationAuditOptions::default()
    };
    let audit_report = evaluate_coordination_axioms(store.as_ref(), None, &audit_opts)
        .map_err(|e| format!("evaluate demo coordination_axioms: {e}"))?;
    if !audit_report.violations.is_empty() {
        return Err(format!(
            "seeded demo store failed coordination_axioms: {:?}",
            audit_report.violations
        ));
    }
    let metric_values: BTreeMap<String, f64> = audit_report
        .metrics
        .iter()
        .map(|m| (m.id.clone(), m.value))
        .collect();
    let history_point =
        |offset_min: i64, rev: &str, promoted_rev: u64, dur_ms: u64| HealthHistoryPoint {
            ts_ms: DEMO_BASE_EPOCH_MS - offset_min * 60_000,
            status: "pass".into(),
            ratchet_ok: true,
            violation_count: 0,
            duration_ms: dur_ms,
            trigger: Some("post-commit".into()),
            revision: Some(rev.into()),
            promoted_rev: Some(promoted_rev),
            error_summary: None,
            severity_counts: None,
            metric_values: metric_values.clone(),
        };
    let fw_snap = FlywheelHealthSnapshot {
        suite_id: COORDINATION_AXIOMS_SUITE_ID.into(),
        label: "Workspace Checks".into(),
        description: Some(
            "Task ownership, typed blocker edges, and coordination hygiene in #sudoku.".into(),
        ),
        kind: HealthSuiteKind::Static,
        gate: HealthGateMode::Triage,
        last_run_at_ms: run_ms,
        last_duration_ms: Some(12),
        last_trigger: Some("post-commit".into()),
        last_revision: Some("8f310ab".into()),
        last_promoted_rev: Some(4),
        last_relevant_rev: Some(4),
        last_relevant_at_ms: Some(run_ms),
        last_status: "pass".into(),
        last_error: None,
        has_ratchet: false,
        ratchet_ok: true,
        ratchet_failures: Vec::new(),
        ratchet_binding_id: None,
        metrics: audit_report.metrics,
        open_violations: Vec::new(),
        resolved_fingerprints: BTreeMap::new(),
        history: vec![
            history_point(39, "3a10c14", 1, 16),
            history_point(27, "4b82d10", 2, 14),
            history_point(14, "c91a4e2", 3, 13),
            history_point(3, "8f310ab", 4, 12),
        ],
    };
    let fw_id = health_snapshot_node_id(&fw_snap.suite_id);
    let fw_body =
        serde_json::to_value(&fw_snap).map_err(|e| format!("encode flywheel snapshot: {e}"))?;
    store
        .commit_as(
            &flywheel,
            &[],
            &[CommitOp::PutNode {
                id: Some(fw_id),
                tags: vec![
                    FLYWHEEL_HEALTH_SNAPSHOT_TAG.into(),
                    format!("suite:{COORDINATION_AXIOMS_SUITE_ID}"),
                    "kind:static".into(),
                    "gate:triage".into(),
                    "status:pass".into(),
                ],
                owner: flywheel.principal.clone(),
                body: fw_body,
            }],
        )
        .map_err(|e| format!("commit flywheel snapshot: {e}"))?;

    // 8. One saved View (`sudoku-progress`) in the Views catalog + default dashboard
    // (never an auto-docked `ui_construction` split pane that obscures mobile pages),
    // plus a pre-dismissed onboarding checklist so first launch drops straight into `#sudoku`.
    let views = ViewsEngine::new(store.clone());
    let views_cfg = ViewsConfig::default();
    let saved_view = views
        .class_save(
            &owner,
            &views_cfg,
            None,
            &ViewClassSaveReq {
                store: None,
                slug: "sudoku-progress".into(),
                title: "Sudoku Progress".into(),
                description: Some(
                    "Live task backlog and verification health across the #sudoku workspace."
                        .into(),
                ),
                icon: Some("layout-grid".into()),
                origin: Some(ViewOrigin::User),
                plugin: None,
                paradigm: Some(ViewParadigm::ImpViewV1),
                spec: json!({
                    "v": 1,
                    "id": "sudoku-progress",
                    "title": "Sudoku Progress",
                    "layout": "stack",
                    "sources": {
                        "tasks": {
                            "read": { "Nodes": { "tags": ["task", "sudoku"], "limit": 20 } }
                        }
                    },
                    "atoms": [
                        {
                            "kind": "metric_chip",
                            "id": "sudoku-tasks",
                            "label": "Sudoku Tasks",
                            "source": "tasks",
                            "agg": "count",
                            "unit": "tasks",
                            "explain": "Active, in-review, and completed tasks in #sudoku.",
                            "tone": "accent",
                            "empty_label": "0 tasks"
                        },
                        {
                            "kind": "list",
                            "id": "sudoku-task-list",
                            "source": "tasks",
                            "row_key": "$row.id",
                            "primary": "$row.body.title",
                            "secondary": "$row.body.status",
                            "empty_label": "No Sudoku tasks yet"
                        }
                    ]
                }),
                params_schema: None,
                param_migrations: None,
                capabilities: None,
                data_ownership: None,
                federated_store_badge: None,
                supported_surfaces: Some(vec![ViewSurface::Grid, ViewSurface::Pane]),
                default_size_slot: None,
                tainted: None,
                deprecated: None,
                approve_widening: None,
                summary: Some("Initial Sudoku progress view".into()),
                expected_version: None,
            },
        )
        .map_err(|e| format!("save sudoku-progress view class: {e}"))?;
    views
        .instance_create(
            &owner,
            &ViewInstanceCreateReq {
                store: None,
                class_id: saved_view.record.class.id,
                clone_from_instance_id: None,
                block_id: None,
                title_override: None,
                upgrade_policy: None,
                pinned_class_version: None,
                surface: Some(ViewSurface::Grid),
                workbench_id: DEFAULT_WORKBENCH_ID.into(),
                workbench_scope: None,
                container_id: None,
                page_slug: None,
                page_nav: None,
                order: Some(0),
                grid: None,
                split_ratio: None,
                size_slot: None,
                pinned: Some(true),
                tier_deltas: None,
                param_values: None,
                filter_state: None,
                link_bindings: None,
                follows_selection_of: None,
            },
        )
        .map_err(|e| format!("place sudoku-progress view instance: {e}"))?;

    // 9. Compact model catalog (3 models in `store.db`; live quota gauges hydrate on boot).
    seed_demo_models_and_quota(store, DEMO_BASE_EPOCH_MS, false)?;

    store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PutNode {
                id: Some("onboarding_state_default".into()),
                tags: vec!["onboarding_state".into()],
                owner: owner.principal.clone(),
                body: json!({
                    "dismissed": true,
                    "completed_steps": ["palette", "inspector", "windows", "plugins"],
                    "updated_ms": DEMO_BASE_EPOCH_MS,
                }),
            }],
        )
        .map_err(|e| format!("commit onboarding_state_default: {e}"))?;

    Ok(DemoSeedCounts {
        channels: 1,
        threads: 2,
        messages: 6,
        tasks: 5,
        actors: 3,
        knowledge_docs: 1,
        diff_snapshots: 1,
        flywheel_snapshots: 1,
        views: 1,
    })
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(DEMO_BASE_EPOCH_MS)
}

fn is_epoch_ms(v: i64) -> bool {
    (1_500_000_000_000..=4_102_444_800_000).contains(&v)
}

fn map_json_epoch_ms(val: &mut Value, f: &dyn Fn(i64) -> i64) -> bool {
    match val {
        Value::Number(n) => {
            if let Some(ms) = n.as_i64() {
                if is_epoch_ms(ms) {
                    let next = f(ms);
                    if next != ms {
                        *val = Value::Number(next.into());
                        return true;
                    }
                }
            }
            false
        }
        Value::Array(items) => {
            let mut changed = false;
            for item in items {
                changed |= map_json_epoch_ms(item, f);
            }
            changed
        }
        Value::Object(map) => {
            let mut changed = false;
            for v in map.values_mut() {
                changed |= map_json_epoch_ms(v, f);
            }
            changed
        }
        _ => false,
    }
}

fn rewrite_json_column_epochs(
    conn: &Connection,
    table: &str,
    pk_col: &str,
    json_col: &str,
    f: &dyn Fn(i64) -> i64,
) -> Result<(), String> {
    let mut stmt = conn
        .prepare(&format!("SELECT {pk_col}, {json_col} FROM {table}"))
        .map_err(|e| format!("select {table}.{json_col}: {e}"))?;
    let rows: Vec<(Value, String)> = stmt
        .query_map([], |r| {
            let pk = match r.get_ref(0)? {
                rusqlite::types::ValueRef::Integer(i) => Value::Number(i.into()),
                rusqlite::types::ValueRef::Text(t) => {
                    Value::String(String::from_utf8_lossy(t).into_owned())
                }
                _ => Value::Null,
            };
            let body: String = r.get(1)?;
            Ok((pk, body))
        })
        .map_err(|e| format!("read {table}.{json_col}: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("collect {table}.{json_col}: {e}"))?;
    let mut upd = conn
        .prepare(&format!(
            "UPDATE {table} SET {json_col} = ?1 WHERE {pk_col} = ?2"
        ))
        .map_err(|e| format!("prepare update {table}.{json_col}: {e}"))?;
    for (pk, raw) in rows {
        let Ok(mut parsed) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        if !map_json_epoch_ms(&mut parsed, f) {
            continue;
        }
        let next = serde_json::to_string(&parsed)
            .map_err(|e| format!("re-encode {table}.{json_col}: {e}"))?;
        match pk {
            Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    upd.execute(params![next, i])
                        .map_err(|e| format!("update {table}.{json_col}: {e}"))?;
                }
            }
            Value::String(s) => {
                upd.execute(params![next, s])
                    .map_err(|e| format!("update {table}.{json_col}: {e}"))?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// Deterministically places all seeded events, nodes, and edges onto a staggered
/// 48-minute narrative window ending at `DEMO_BASE_EPOCH_MS` so `demo.sqlite` has
/// realistic message/task/review cadence and zero live build-clock timestamps.
fn normalize_seeded_timestamps(db_path: &Path) -> Result<(), String> {
    let conn =
        Connection::open(db_path).map_err(|e| format!("open sqlite {}: {e}", db_path.display()))?;
    let max_seq: i64 = conn
        .query_row("SELECT COALESCE(MAX(seq), 1) FROM events", [], |r| r.get(0))
        .map_err(|e| format!("max(events.seq): {e}"))?;
    let start_ms = DEMO_BASE_EPOCH_MS - DEMO_TIMELINE_SPAN_MS;
    let denom = (max_seq - 1).max(1);
    let seq_ts = |seq: i64| -> i64 {
        start_ms + ((seq - 1).clamp(0, denom) * DEMO_TIMELINE_SPAN_MS) / denom
    };
    let seeded_band_end = DEMO_BASE_EPOCH_MS + 60_000;
    let seeded_band_start = start_ms - 60_000;
    let clamp_runtime_epoch = |ms: i64| -> i64 {
        if (seeded_band_start..=seeded_band_end).contains(&ms) {
            ms
        } else {
            DEMO_BASE_EPOCH_MS
        }
    };

    conn.execute_batch("BEGIN IMMEDIATE;")
        .map_err(|e| format!("begin normalize tx: {e}"))?;

    // Stagger events strictly monotonically across [start_ms, DEMO_BASE_EPOCH_MS].
    let mut target_last_ts: BTreeMap<String, i64> = BTreeMap::new();
    {
        let mut stmt = conn
            .prepare("SELECT seq, target, payload FROM events ORDER BY seq ASC")
            .map_err(|e| format!("select events: {e}"))?;
        let evs: Vec<(i64, Option<String>, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(|e| format!("query events: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("collect events: {e}"))?;
        let mut upd = conn
            .prepare("UPDATE events SET created_at = ?1, payload = ?2 WHERE seq = ?3")
            .map_err(|e| format!("prepare update events: {e}"))?;
        for (seq, target, payload) in evs {
            let ts = seq_ts(seq);
            if let Some(t) = target {
                if !t.is_empty() {
                    target_last_ts.insert(t, ts);
                }
            }
            let next_payload = match serde_json::from_str::<Value>(&payload) {
                Ok(mut v) => {
                    let remap = |ms: i64| {
                        if (seeded_band_start..=seeded_band_end).contains(&ms) {
                            ms
                        } else {
                            ts
                        }
                    };
                    if map_json_epoch_ms(&mut v, &remap) {
                        serde_json::to_string(&v).unwrap_or(payload)
                    } else {
                        payload
                    }
                }
                Err(_) => payload,
            };
            upd.execute(params![ts, next_payload, seq])
                .map_err(|e| format!("update event {seq}: {e}"))?;
        }
    }

    // Align each node's `updated_at`, tag index `created_at`, and embedded JSON
    // timestamps with its commit position in the narrative (keeping already-placed
    // `DEMO_BASE_EPOCH_MS - offset` points intact).
    {
        let mut stmt = conn
            .prepare("SELECT id, body FROM nodes ORDER BY rowid ASC")
            .map_err(|e| format!("select nodes: {e}"))?;
        let nodes: Vec<(String, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(|e| format!("query nodes: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("collect nodes: {e}"))?;
        let mut upd_node = conn
            .prepare("UPDATE nodes SET updated_at = ?1, body = ?2 WHERE id = ?3")
            .map_err(|e| format!("prepare update nodes: {e}"))?;
        let mut upd_tag = conn
            .prepare("UPDATE node_tag_index SET created_at = ?1 WHERE node_id = ?2")
            .map_err(|e| format!("prepare update node_tag_index: {e}"))?;
        let mut upd_edge = conn
            .prepare("UPDATE edges SET created_at = ?1 WHERE src = ?2")
            .map_err(|e| format!("prepare update edges: {e}"))?;
        for (id, body) in nodes {
            let ts = target_last_ts
                .get(&id)
                .copied()
                .unwrap_or(DEMO_BASE_EPOCH_MS);
            let next_body = match serde_json::from_str::<Value>(&body) {
                Ok(mut v) => {
                    let remap = |ms: i64| {
                        if (seeded_band_start..=seeded_band_end).contains(&ms) {
                            ms
                        } else {
                            ts
                        }
                    };
                    if map_json_epoch_ms(&mut v, &remap) {
                        serde_json::to_string(&v).unwrap_or(body)
                    } else {
                        body
                    }
                }
                Err(_) => body,
            };
            upd_node
                .execute(params![ts, next_body, id])
                .map_err(|e| format!("update node {id}: {e}"))?;
            upd_tag
                .execute(params![ts, id])
                .map_err(|e| format!("update tag index {id}: {e}"))?;
            upd_edge
                .execute(params![ts, id])
                .map_err(|e| format!("update edge {id}: {e}"))?;
        }
    }

    // Normalize the `store_members` ORM table (`seed_owner` stamps live `now_ms`) so
    // zero live build-clock epochs remain in `demo.sqlite`.
    let has_store_members_table: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'store_members')",
            [],
            |r| r.get(0),
        )
        .map_err(|e| format!("check store_members table: {e}"))?;
    if has_store_members_table {
        conn.execute(
            "UPDATE store_members SET joined_at_ms = ?1, updated_at_ms = ?1, updated_at = ?1",
            params![start_ms],
        )
        .map_err(|e| format!("normalize store_members timestamps: {e}"))?;
    }

    // Normalize the `models` ORM table (`state/store` names ORM tables `spec.name` directly
    // with JSON metadata column `meta`) so zero live build-clock epochs remain in `demo.sqlite`.
    let has_models_table: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'models')",
            [],
            |r| r.get(0),
        )
        .map_err(|e| format!("check models table: {e}"))?;
    if has_models_table {
        conn.execute(
            "UPDATE models SET updated_at = ?1",
            params![DEMO_BASE_EPOCH_MS],
        )
        .map_err(|e| format!("normalize models.updated_at: {e}"))?;
        rewrite_json_column_epochs(&conn, "models", "id", "meta", &clamp_runtime_epoch)?;
    }

    conn.execute_batch("COMMIT;")
        .map_err(|e| format!("commit normalize tx: {e}"))?;
    Ok(())
}

struct DemoQuotaSpec<'a> {
    bucket_key: &'a str,
    provider: &'a str,
    surface: &'a str,
    bucket_id: &'a str,
    display_name: &'a str,
    remaining_fraction: f64,
    burn_pct_per_hr: f64,
    anchor_ms: i64,
    reset_at_ms: i64,
    scopes: &'a [&'a str],
    /// `(axis, unit, mine, pool_total, min_floor)` over a 5m shared team-pool window.
    axes: &'a [(GuardrailAxisKind, &'a str, f64, f64, f64)],
}

fn demo_guardrail_axis(
    axis: GuardrailAxisKind,
    unit: &str,
    mine: f64,
    pool_total: f64,
    min_floor: f64,
    as_of_ms: i64,
) -> GuardrailAxis {
    let local_mine = CapabilityValue::reported(mine, as_of_ms);
    let account_mine = CapabilityValue::reported(mine, as_of_ms);
    let pool = CapabilityValue::reported(pool_total, as_of_ms);
    let share = derive_guardrail_share(&local_mine, &account_mine, &pool);
    GuardrailAxis {
        axis,
        unit: Some(unit.into()),
        local_mine,
        account_mine,
        pool_total: pool,
        share,
        limit_share: Some(0.25),
        min_floor: Some(min_floor),
    }
}

fn demo_quota_profile(spec: DemoQuotaSpec<'_>) -> QuotaProfile {
    QuotaProfile {
        bucket_key: spec.bucket_key.into(),
        provider: spec.provider.into(),
        surface: spec.surface.into(),
        bucket_id: spec.bucket_id.into(),
        display_name: spec.display_name.into(),
        rollup_group: Some(spec.provider.into()),
        pool_kind: QuotaPoolKind::Slot,
        constraints: vec![
            QuotaConstraint::RollingBudget {
                id: "pool".into(),
                window_ms: 18_000_000,
                unit: "percent".into(),
                remaining_fraction: Some(spec.remaining_fraction),
                remaining_units: None,
                limit_units: None,
                reset_at_ms: Some(spec.reset_at_ms),
                burn_pct_per_hr: Some(spec.burn_pct_per_hr),
                eta_to_exhaust_ms: None,
                scopes_sharing_cap: spec.scopes.iter().map(|s| (*s).to_string()).collect(),
            },
            QuotaConstraint::SharedPoolGuardrail {
                id: "guardrail_5m".into(),
                window_ms: 300_000,
                require_overload: true,
                endpoint_overloaded: Some(false),
                overload_error_rate: Some(0.0),
                volume_floor_met: Some(true),
                would_trigger: Some(false),
                sample_ts_ms: Some(spec.anchor_ms),
                clamp_hours: Some(1.0),
                completeness: GuardrailCompleteness::Complete,
                upstream_lag_ms: Some(15_000),
                axes: spec
                    .axes
                    .iter()
                    .map(|(axis, unit, mine, total, floor)| {
                        demo_guardrail_axis(*axis, unit, *mine, *total, *floor, spec.anchor_ms)
                    })
                    .collect(),
            },
        ],
        errors_429_tracked: true,
        ..Default::default()
    }
}

fn demo_quota_history(
    bucket_key: &str,
    anchor_ms: i64,
    reset_at_ms: i64,
    points: &[(i64, f64)],
) -> Vec<QuotaSnapshot> {
    points
        .iter()
        .map(|(mins_ago, frac)| QuotaSnapshot {
            ts_ms: anchor_ms - mins_ago * 60_000,
            bucket_key: bucket_key.into(),
            constraint_id: "pool".into(),
            remaining_fraction: Some(*frac),
            reset_at_ms: Some(reset_at_ms),
            ..Default::default()
        })
        .collect()
}

fn seed_demo_models_and_quota(
    store: &Store,
    anchor_ms: i64,
    include_quota: bool,
) -> Result<(), String> {
    let anthropic_caller = Caller::new("models");
    let anthropic_reset = anchor_ms + 3 * 3_600_000 + 40 * 60_000;
    let anthropic_delta = CatalogDelta {
        provider: "anthropic".into(),
        discovered_at_ms: anchor_ms,
        replace_provider_models: true,
        models: vec![
            CatalogModelEntry {
                id: "anthropic:claude-sonnet-4-6".into(),
                bare_id: "claude-sonnet-4-6".into(),
                display_name: "Claude Sonnet 4.6".into(),
                provider: "anthropic".into(),
                tier: "pro".into(),
                surface: "anthropic:messages".into(),
                bucket_id: "sonnet".into(),
                bucket_key: "anthropic:messages:sonnet".into(),
                max_tokens: Some(200_000),
                max_output_tokens: Some(64_000),
                available: true,
                status: "live".into(),
                ..Default::default()
            },
            CatalogModelEntry {
                id: "anthropic:claude-haiku-4-5".into(),
                bare_id: "claude-haiku-4-5".into(),
                display_name: "Claude Haiku 4.5".into(),
                provider: "anthropic".into(),
                tier: "fast".into(),
                surface: "anthropic:messages".into(),
                bucket_id: "sonnet".into(),
                bucket_key: "anthropic:messages:sonnet".into(),
                max_tokens: Some(200_000),
                max_output_tokens: Some(32_000),
                available: true,
                status: "live".into(),
                ..Default::default()
            },
        ],
        quota_profiles: if include_quota {
            vec![demo_quota_profile(DemoQuotaSpec {
                bucket_key: "anthropic:messages:sonnet",
                provider: "anthropic",
                surface: "anthropic:messages",
                bucket_id: "sonnet",
                display_name: "Claude Messages (5h)",
                remaining_fraction: 0.84,
                burn_pct_per_hr: 4.2,
                anchor_ms,
                reset_at_ms: anthropic_reset,
                scopes: &["claude-sonnet-4-6", "claude-haiku-4-5"],
                axes: &[
                    (GuardrailAxisKind::Qps, "req/s", 0.14, 1.80, 0.25),
                    (GuardrailAxisKind::InputTps, "tok/s", 1_420.0, 18_600.0, 2_500.0),
                    (GuardrailAxisKind::UncachedInputTps, "tok/s", 310.0, 4_900.0, 1_000.0),
                    (GuardrailAxisKind::OutputTps, "tok/s", 185.0, 2_450.0, 500.0),
                    (GuardrailAxisKind::WeightedTps, "tok/s", 1_605.0, 21_050.0, 3_000.0),
                ],
            })]
        } else {
            Vec::new()
        },
        quota_snapshots: if include_quota {
            demo_quota_history(
                "anthropic:messages:sonnet",
                anchor_ms,
                anthropic_reset,
                &[(48, 0.96), (34, 0.93), (20, 0.89), (8, 0.86)],
            )
        } else {
            Vec::new()
        },
        health_events: Vec::new(),
    };
    apply_catalog_delta(store, &anthropic_caller, &anthropic_delta)?;

    let google_reset = anchor_ms + 4 * 3_600_000 + 15 * 60_000;
    let google_delta = CatalogDelta {
        provider: "google".into(),
        discovered_at_ms: anchor_ms,
        replace_provider_models: true,
        models: vec![CatalogModelEntry {
            id: "google:gemini-2.5-pro".into(),
            bare_id: "gemini-2.5-pro".into(),
            display_name: "Gemini 2.5 Pro".into(),
            provider: "google".into(),
            tier: "pro".into(),
            surface: "google:gemini".into(),
            bucket_id: "pro".into(),
            bucket_key: "google:gemini:pro".into(),
            max_tokens: Some(1_048_576),
            max_output_tokens: Some(65_536),
            available: true,
            status: "live".into(),
            ..Default::default()
        }],
        quota_profiles: if include_quota {
            vec![demo_quota_profile(DemoQuotaSpec {
                bucket_key: "google:gemini:pro",
                provider: "google",
                surface: "google:gemini",
                bucket_id: "pro",
                display_name: "Gemini Pro (5h)",
                remaining_fraction: 0.91,
                burn_pct_per_hr: 2.1,
                anchor_ms,
                reset_at_ms: google_reset,
                scopes: &["gemini-2.5-pro"],
                axes: &[
                    (GuardrailAxisKind::Qps, "req/s", 0.06, 1.20, 0.25),
                    (GuardrailAxisKind::InputTps, "tok/s", 640.0, 14_200.0, 2_500.0),
                    (GuardrailAxisKind::UncachedInputTps, "tok/s", 120.0, 3_400.0, 1_000.0),
                    (GuardrailAxisKind::OutputTps, "tok/s", 92.0, 1_780.0, 500.0),
                    (GuardrailAxisKind::WeightedTps, "tok/s", 732.0, 15_980.0, 3_000.0),
                ],
            })]
        } else {
            Vec::new()
        },
        quota_snapshots: if include_quota {
            demo_quota_history(
                "google:gemini:pro",
                anchor_ms,
                google_reset,
                &[(48, 0.98), (30, 0.96), (16, 0.93), (6, 0.92)],
            )
        } else {
            Vec::new()
        },
        health_events: Vec::new(),
    };
    apply_catalog_delta(store, &anthropic_caller, &google_delta)?;
    if !include_quota {
        // Keep seeded output strictly single-file (no sibling `telemetry.db` next to staged db).
        if let Some(dir) = store.path().and_then(Path::parent) {
            let tele = dir.join("telemetry.db");
            let _ = fs::remove_file(&tele);
            remove_sqlite_sidecars(&tele);
        }
    }
    Ok(())
}

/// Hydrates the writable `<app_support>/demo/store.db` right before booting
/// `EmbeddedDemoServer` without mutating user-created data across re-opens:
/// - On a fresh copy or reset (`rebase_timeline = true`), shifts the seeded
///   `DEMO_BASE_EPOCH_MS` timeline to `now - 90s` so messages, tasks, diffs,
///   Flywheel history, and views show natural recent timestamps (`49m ago`..`1m ago`).
/// - Refreshes standing demo agent presence (`agent:solver`, `agent:reviewer`)
///   and local offline model + quota profiles in sibling `demo/telemetry.db`.
pub(crate) fn hydrate_demo_runtime_state(
    store_path: &Path,
    rebase_timeline: bool,
) -> Result<(), String> {
    let now_ms = now_unix_ms();
    {
        let conn = Connection::open(store_path)
            .map_err(|e| format!("open demo store {}: {e}", store_path.display()))?;
        conn.execute_batch("BEGIN IMMEDIATE;")
            .map_err(|e| format!("begin hydrate tx: {e}"))?;
        if rebase_timeline {
            let anchor_ms = now_ms - 90_000;
            let delta = anchor_ms - DEMO_BASE_EPOCH_MS;
            if delta != 0 {
                let shift = |ms: i64| ms.saturating_add(delta);
                conn.execute(
                    "UPDATE events SET created_at = created_at + ?1 WHERE created_at > 0",
                    params![delta],
                )
                .map_err(|e| format!("rebase events: {e}"))?;
                conn.execute(
                    "UPDATE nodes SET updated_at = updated_at + ?1 WHERE updated_at > 0",
                    params![delta],
                )
                .map_err(|e| format!("rebase nodes: {e}"))?;
                conn.execute(
                    "UPDATE edges SET created_at = created_at + ?1 WHERE created_at > 0",
                    params![delta],
                )
                .map_err(|e| format!("rebase edges: {e}"))?;
                conn.execute(
                    "UPDATE node_tag_index SET created_at = created_at + ?1 WHERE created_at > 0",
                    params![delta],
                )
                .map_err(|e| format!("rebase node_tag_index: {e}"))?;
                rewrite_json_column_epochs(&conn, "events", "seq", "payload", &shift)?;
                rewrite_json_column_epochs(&conn, "nodes", "id", "body", &shift)?;
            }
        }
        // Keep standing demo agents live (`agent:solver` Working, `agent:reviewer` Idle) on boot.
        for (agent_id, age_ms) in [("agent:solver", 12_000_i64), ("agent:reviewer", 28_000_i64)] {
            let beat_ms = now_ms - age_ms;
            let _ = conn.execute(
                "UPDATE nodes SET updated_at = ?1 WHERE id = ?2 AND deleted = 0",
                params![beat_ms, agent_id],
            );
        }
        conn.execute_batch("COMMIT;")
            .map_err(|e| format!("commit hydrate tx: {e}"))?;
    }

    let refresh_quota = rebase_timeline || demo_quota_needs_refresh(store_path, now_ms)?;
    if refresh_quota {
        clear_demo_quota_snapshots(store_path)?;
        let store = open_store_path(store_path)?;
        seed_demo_models_and_quota(&store, now_ms - 30_000, true)?;
    }
    Ok(())
}

const DEMO_QUOTA_BUCKETS: [&str; 2] = ["anthropic:messages:sonnet", "google:gemini:pro"];

/// Returns `true` when sibling `telemetry.db` is missing or its seeded demo quota windows are
/// absent or within 30 minutes of expiry, keeping ordinary reopens idempotent.
fn demo_quota_needs_refresh(store_path: &Path, now_ms: i64) -> Result<bool, String> {
    let Some(parent) = store_path.parent() else {
        return Ok(true);
    };
    let telemetry_path = parent.join("telemetry.db");
    if !telemetry_path.is_file() {
        return Ok(true);
    }
    let conn = Connection::open(&telemetry_path)
        .map_err(|e| format!("open {}: {e}", telemetry_path.display()))?;
    let has_snapshots: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'quota_snapshots')",
            [],
            |r| r.get(0),
        )
        .map_err(|e| format!("check quota_snapshots: {e}"))?;
    if !has_snapshots {
        return Ok(true);
    }
    let min_horizon = now_ms + 30 * 60_000;
    for bucket in DEMO_QUOTA_BUCKETS {
        let reset_ms: Option<i64> = conn
            .query_row(
                "SELECT MAX(reset_at_ms) FROM quota_snapshots WHERE bucket_key = ?1",
                params![bucket],
                |r| r.get(0),
            )
            .map_err(|e| format!("query quota_snapshots horizon for {bucket}: {e}"))?;
        if reset_ms.is_none_or(|ms| ms <= min_horizon) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn clear_demo_quota_snapshots(store_path: &Path) -> Result<(), String> {
    let Some(parent) = store_path.parent() else {
        return Ok(());
    };
    let telemetry_path = parent.join("telemetry.db");
    if !telemetry_path.is_file() {
        return Ok(());
    }
    let conn = Connection::open(&telemetry_path)
        .map_err(|e| format!("open {}: {e}", telemetry_path.display()))?;
    let has_snapshots: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'quota_snapshots')",
            [],
            |r| r.get(0),
        )
        .map_err(|e| format!("check quota_snapshots: {e}"))?;
    if has_snapshots {
        for bucket in DEMO_QUOTA_BUCKETS {
            conn.execute(
                "DELETE FROM quota_snapshots WHERE bucket_key = ?1",
                params![bucket],
            )
            .map_err(|e| format!("clear quota_snapshots for {bucket}: {e}"))?;
        }
    }
    Ok(())
}

fn checkpoint_and_vacuum(db_path: &Path) -> Result<(), String> {
    let conn =
        Connection::open(db_path).map_err(|e| format!("open sqlite {}: {e}", db_path.display()))?;
    conn.execute_batch(
        "PRAGMA wal_checkpoint(TRUNCATE);\
         PRAGMA journal_mode = DELETE;\
         VACUUM;",
    )
    .map_err(|e| format!("checkpoint/vacuum {}: {e}", db_path.display()))?;
    let integrity: String = conn
        .query_row("PRAGMA integrity_check;", [], |r| r.get(0))
        .map_err(|e| format!("integrity_check {}: {e}", db_path.display()))?;
    if integrity != "ok" {
        return Err(format!(
            "sqlite integrity_check failed on {}: {integrity}",
            db_path.display()
        ));
    }
    drop(conn);
    remove_sqlite_sidecars(db_path);
    Ok(())
}

pub(crate) fn remove_sqlite_sidecars(db_path: &Path) {
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut s = db_path.as_os_str().to_os_string();
        s.push(suffix);
        let _ = fs::remove_file(Path::new(&s));
    }
}

/// Opens a seeded `demo.sqlite` and verifies SQLite integrity plus every
/// expected Sudoku workspace entity count through `impromptu_store`.
pub fn verify_seeded_demo_store(db_path: &Path) -> Result<DemoSeedCounts, String> {
    if !db_path.is_file() {
        return Err(format!("demo.sqlite does not exist: {}", db_path.display()));
    }
    {
        let conn = Connection::open_with_flags(
            db_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| format!("open read-only {}: {e}", db_path.display()))?;
        let integrity: String = conn
            .query_row("PRAGMA integrity_check;", [], |r| r.get(0))
            .map_err(|e| format!("integrity_check {}: {e}", db_path.display()))?;
        if integrity != "ok" {
            return Err(format!("demo.sqlite failed integrity_check: {integrity}"));
        }
    }

    let tmp = tempfile::tempdir().map_err(|e| format!("verify tempdir: {e}"))?;
    let copy = tmp.path().join("verify.sqlite");
    fs::copy(db_path, &copy).map_err(|e| format!("copy for verify: {e}"))?;
    register_embedded_mobile_builtins();
    let store = open_store_path(&copy)?;

    let live_with_tag = |tag: &str| -> Result<Vec<impromptu_store::Node>, String> {
        Ok(store
            .node_query(NodeQuery {
                tags: vec![tag.to_string()],
                ..Default::default()
            })?
            .into_iter()
            .filter(|n| !n.deleted)
            .collect())
    };

    let channels = live_with_tag("user_channel")?.len();
    let msgs: Vec<_> = live_with_tag("message")?
        .into_iter()
        .filter(impromptu_swarm::conversation::is_chat_message_node)
        .collect();
    let threads = msgs
        .iter()
        .filter(|n| {
            n.body
                .get("thread_id")
                .and_then(serde_json::Value::as_str)
                .is_none_or(str::is_empty)
        })
        .count();
    let messages = msgs.len();
    let tasks = live_with_tag("task")?.len();
    let actors = live_with_tag("human")?.len() + live_with_tag("agent")?.len();
    let knowledge_docs = live_with_tag(ARTIFACT_NODE_KIND)?.len();
    let diff_snapshots = live_with_tag("diff_snapshot")?.len();
    let flywheel_snapshots = live_with_tag(FLYWHEEL_HEALTH_SNAPSHOT_TAG)?.len();
    let docked_overlays = live_with_tag("ui_construction")?.len();
    if docked_overlays != 0 {
        return Err(format!(
            "demo.sqlite must not contain auto-docked ui_construction nodes (found {docked_overlays})"
        ));
    }
    let views = live_with_tag("view_class")?.len();

    Ok(DemoSeedCounts {
        channels,
        threads,
        messages,
        tasks,
        actors,
        knowledge_docs,
        diff_snapshots,
        flywheel_snapshots,
        views,
    })
}
