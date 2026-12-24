//! Deterministic compact Sudoku-game sample Store seeder (`demo.sqlite`).
//!
//! Seeds through the canonical domain engines (`impromptu_swarm`, `impromptu_tasks`,
//! `impromptu_knowledge`, `impromptu_diff`, `impromptu_flywheel`, and `impromptu_ui`)
//! under an enforced strict `GraphSchemaRegistry` so `demo.sqlite` can never drift
//! from the live `impromptu_store` schema or node contracts.

use crate::bundle::{sha256_hex, write_atomic_file};
use crate::runtime::register_embedded_mobile_builtins;
use impromptu_diff::{DiffCaptureReq, DiffEngine};
use impromptu_flywheel::health::{
    health_snapshot_node_id, FlywheelHealthSnapshot, HealthHistoryPoint,
    FLYWHEEL_HEALTH_SNAPSHOT_TAG,
};
use impromptu_flywheel::{HealthGateMode, HealthMetric, HealthSuiteKind, MetricDirection};
use impromptu_knowledge::{
    CreateKnowledgeReq, Knowledge, KnowledgeConfig, KnowledgeLinks, ARTIFACT_NODE_KIND,
};
use impromptu_store::{
    open_store_path, Caller, CommitOp, GraphSchemaRegistry, NodeKind, NodeQuery, NodeSchema, Store,
};
use impromptu_swarm::actors::{actor_upsert, ActorUpsertReq};
use impromptu_swarm::conversation::{reply_in_store, ReplyReq};
use impromptu_swarm::{channel_create, ChannelCreateReq};
use impromptu_tasks::{TaskCreateReq, TaskEngine, TaskStatus, TaskUpdateReq, TasksConfig};
use impromptu_ui::{apply_ui_construct, UiConstructArgs, UiConstructStage};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;

pub const DEMO_SEED_VERSION: u32 = 1;
/// Fixed base epoch (`2026-12-01T17:00:00Z`) used to normalize seeded timestamps deterministically.
pub const DEMO_BASE_EPOCH_MS: i64 = 1_796_144_400_000;
const DEMO_CHANNEL: &str = "sudoku";
const DEMO_OWNER_HANDLE: &str = "owner";
const DEMO_OWNER_ID: &str = "human:owner";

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
@@ -18,6 +18,12 @@ impl Board {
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
    impromptu_tape::register_tape_graph_schemas(reg)?;
    impromptu_diff::policy::register_diff_graph_schemas(reg)?;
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
    register_embedded_mobile_builtins();
    let store = open_store_path(path)?;
    Ok(Arc::new(store))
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

    // Fold WAL into a single self-contained immutable SQLite file and verify integrity.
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
        store,
        &owner,
        ActorUpsertReq {
            id: Some(DEMO_OWNER_ID.into()),
            tags: vec!["human".into(), "role:owner".into()],
            handles: vec![DEMO_OWNER_HANDLE.into()],
            endpoints: None,
            working_on: None,
            spec: Some(json!({ "display_name": "You", "role": "owner" })),
            meta: Some(json!({ "status": "online" })),
            expected_version: None,
        },
    )?;
    let solver_actor = actor_upsert(
        store,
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
                "activity": "Wiring mobile touch keypad, pencil marks, and undo stack",
                "workspace": "sudoku"
            })),
            expected_version: None,
        },
    )?;
    actor_upsert(
        store,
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
        store,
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
        store,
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
        store,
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
        store,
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
        store,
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
        store,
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
        store,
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
        store,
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

    // 5. One compact Sudoku diff artifact (`src/hint.rs` + `src/solver.rs`).
    let diff = DiffEngine::new(store.clone());
    let patch_sha = sha256_hex(SUDOKU_HINT_PATCH.as_bytes());
    diff.capture(
        &builder,
        &DiffCaptureReq {
            store: None,
            change_ref: format!("patch:blob:{patch_sha}"),
            patch: Some(SUDOKU_HINT_PATCH.to_string()),
            title: Some("sudoku: add non-spoiling next_hint() and uniqueness helper".into()),
            label: Some("v1".into()),
            include_untracked: Some(false),
        },
    )
    .map_err(|e| format!("capture sudoku diff: {e}"))?;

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

    // 7. One light Flywheel verification snapshot (`sudoku-verify`).
    let run_ms = DEMO_BASE_EPOCH_MS + 300_000;
    let fw_snap = FlywheelHealthSnapshot {
        suite_id: "sudoku-verify".into(),
        label: "Sudoku Engine & UI Checks".into(),
        description: Some(
            "Unit tests for puzzle uniqueness, hint rules, and touch grid layout.".into(),
        ),
        kind: HealthSuiteKind::Runtime,
        gate: HealthGateMode::Blocking,
        last_run_at_ms: run_ms,
        last_duration_ms: Some(1_420),
        last_trigger: Some("post-commit".into()),
        last_revision: Some("8f310ab".into()),
        last_promoted_rev: Some(3),
        last_relevant_rev: Some(3),
        last_relevant_at_ms: Some(run_ms),
        last_status: "pass".into(),
        last_error: None,
        has_ratchet: true,
        ratchet_ok: true,
        ratchet_failures: Vec::new(),
        ratchet_binding_id: None,
        metrics: vec![
            HealthMetric {
                id: "tests_passed".into(),
                label: "Tests Passed".into(),
                description: Some("Generator, solver, and hint unit tests.".into()),
                value: 42.0,
                unit: "count".into(),
                direction: MetricDirection::Up,
                baseline: Some(42.0),
                target: Some(42.0),
            },
            HealthMetric {
                id: "gen_p95_ms".into(),
                label: "Generator p95".into(),
                description: Some("95th-percentile 9x9 unique board generation latency.".into()),
                value: 0.8,
                unit: "ms".into(),
                direction: MetricDirection::Down,
                baseline: Some(1.0),
                target: Some(2.0),
            },
        ],
        open_violations: Vec::new(),
        resolved_fingerprints: BTreeMap::new(),
        history: vec![HealthHistoryPoint {
            ts_ms: run_ms,
            status: "pass".into(),
            ratchet_ok: true,
            violation_count: 0,
            duration_ms: 1_420,
            trigger: Some("post-commit".into()),
            revision: Some("8f310ab".into()),
            promoted_rev: Some(3),
            error_summary: None,
            severity_counts: None,
            metric_values: BTreeMap::from([
                ("tests_passed".into(), 42.0),
                ("gen_p95_ms".into(), 0.8),
            ]),
        }],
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
                    "suite:sudoku-verify".into(),
                    "kind:runtime".into(),
                    "gate:blocking".into(),
                    "status:pass".into(),
                ],
                owner: flywheel.principal.clone(),
                body: fw_body,
            }],
        )
        .map_err(|e| format!("commit flywheel snapshot: {e}"))?;

    // 8. One compact live ViewSpec (`sudoku-progress`) + pre-dismissed onboarding checklist
    // so first launch on iOS drops straight into the interactive Sudoku workspace.
    apply_ui_construct(
        store,
        &owner,
        UiConstructArgs {
            stage: UiConstructStage::Live,
            session_id: Some("sudoku-progress".into()),
            title: Some("Sudoku Progress".into()),
            status_text: Some("Compact overview of Sudoku tasks and verification health.".into()),
            regions: None,
            controls: None,
            view_spec: Some(json!({
                "v": 1,
                "id": "sudoku-progress",
                "title": "Sudoku Progress",
                "layout": "stack",
                "sources": {
                    "tasks": {
                        "read": { "Nodes": { "tags": ["task", "sudoku"], "limit": 20 } }
                    }
                },
                "capabilities": ["store.read:nodes"],
                "atoms": [
                    {
                        "kind": "metric_chip",
                        "id": "sudoku-tasks",
                        "label": "Sudoku Tasks",
                        "source": "tasks",
                        "agg": "count",
                        "unit": "tasks",
                        "explain": "Total active and completed tasks in the #sudoku workspace.",
                        "tone": "accent",
                        "empty_label": "0 tasks"
                    }
                ]
            })),
            source_message_id: None,
            target: None,
        },
    )?;

    let onboard_ms = DEMO_BASE_EPOCH_MS + 360_000;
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
                    "updated_ms": onboard_ms,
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
    let views = live_with_tag("ui_construction")?.len();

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
