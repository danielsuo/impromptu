---
title: Unified Tasks Plugin, Provenance, Navigation & Self-Organizing DAG
status: review
summary: Unified recursive tasks plugin, provenance, nav tab, badge, and DAG.
updated: 2026-12-23
---

# Unified Tasks (`plugins/tasks`)

Living specification for elevating outcomes to a first-class citizen in
Impromptu: extracting a standalone `plugins/tasks` plugin (`pub struct Tasks`)
that merges split `goal` and `task` nodes into one recursive `task` model over
`plugins/store`'s domain-agnostic typed nodes and edges
([`store.md`](store.md)), linking messages and tasks through bidirectional
`derived_from` provenance, preserving the unified `waiting:<target>` node-tag
contract (solely owned by `plugins/swarm`) while projecting human-only triage
into four typed `Needs You` buckets (`decision`, `review`, `triage`, `stalled`),
placing `Tasks` immediately to the right of `Chat` with a calm configurable
badge, organizing `Tasks` navigation into two non-overlapping tabs
(`Pipeline | Explore`, with `Pipeline` as default) paired with a list-detail
right drawer and keyboard navigation (`1`/`2`, `j`/`k`, `Enter`, `/`, `Escape`)
while keeping `Project Health` (suites, triaging, and autofixing) in
`plugins/flywheel`'s standalone `Flywheel` view, and growing a hybrid,
reversible self-organizing DAG.

All changes keep `0 LOC` in `core/` and `imp/` and obey
the five coordination axioms codified in
[`swarm-and-pm.md`](swarm-and-pm.md#coordination-axioms--structural-contracts)
(Axiom 1 single-owner typed graph, Axiom 2 pure `O(1)` commit gates, Axiom 3
single lease/wake/landing owners, Axiom 4 unified `waiting:<target>` interrupts
and capability ACLs, Axiom 5 structure vs. single-namespace `[plugins.tasks]`
TOML vs. bounded `AGENT.md`/`SKILL.md` prompts).

## 1. Locked-In Decisions & Design Principles

1.  **Outcome-first naming (`Tasks`):** One countable, scale-free concept
    replaces both `goal` and `task`. A multi-week initiative and a one-line fix
    are both `task` nodes, oriented around the outcome to make true rather than
    a rigid `Epic -> Project -> Task -> Subtask` taxonomy.
2.  **Standalone plugin, zero kernel or assembly bloat:** `plugins/tasks` sits
    on `impromptu_core` and `impromptu_store` (plus `impromptu_turn` solely for
    tool and `DoorClass` registration), registering its typed node and edge
    schemas on `impromptu_store`'s generic `GraphSchemaRegistry`. It has zero
    dependency on `swarm`, `flywheel`, `pulse`, `workbench`, or `ui`, adds zero
    `Store` ORM tables, keeps `plugins/store` 100% domain-free, and requires
    `0 LOC` in `core/` and `imp/` (`"tasks"` is already registered in
    `imp/src/builtins.rs`).
3.  **Typed `Needs You` buckets & calm badge (strict noise rule):** Coarse
    `waiting on` lists are replaced at the human surface by four typed
    `Needs You` action buckets (`attention_reason`: `decision` | `review` |
    `triage` | `stalled`). Autonomous agent and pipeline handoffs (waiting on a
    worker, reviewer, or merge train) **never** appear in `Needs You` or inflate
    the badge unless they cross a configured stall/failure threshold. When
    empty, `Needs You` collapses cleanly to `0px` at the top of `Pipeline`, and
    `[plugins.tasks.badge]` hides at `0`.
4.  **Unified `waiting:<target>` tags, solely owned by `plugins/swarm`:**
    Durable principal-wait state ("who has the ball right now") lives strictly
    as canonical `waiting:<target>` tags on *any* `Store` node, orthogonal to
    `TaskStatus`, `attention_reason`, and `depends_on` edges. `plugins/swarm` is
    the sole owner, reader, writer, formatter, parser, and commit-time validator
    of `waiting:*` via typed `WaitTarget` (`Human | Agent | Role | External`),
    exposing `set_waiting_on` alongside `set_working_on` and pairing tag flips
    with `wait.opened` / `wait.resolved` events. Sibling plugins (`services`,
    `tasks`, `flywheel`, `pulse`, `feedback`, `knowledge`), plus
    `plugins/store`, `core/`, `imp/`, and `ui/` tag-string paths, contain zero
    `"waiting:"` strings and decouple via events, typed `WaitTarget`
    projections, and optional hooks — zero per-agent mailbox, zero new plugin
    crate, and zero separate `needs_decision` task status.
5.  **Two lenses on one conversation:** Messages (append-only, time-ordered) and
    tasks (mutable, DAG-ordered) stay distinct primitives bridged by
    many-to-many `derived_from` edges. Chat-first intake and inverted
    chat-in-task inside the list-detail right drawer read and write the same
    `Store` thread; internal execution logs stay tucked into a collapsible
    activity trail.
6.  **Nav slot right of `Chat` & standalone `Flywheel` boundary:** `Tasks` sits
    immediately to the right of `Chat` on both the mobile bottom bar and the
    desktop start rail, while `Flywheel` (`/?view=flywheel`) stays an
    independent, plugin-owned page declared by `plugins/flywheel` (aligning with
    [`workbench.md`](workbench.md) §7 `[[ui.pages]]`). Primary navigation reads
    `Chat · Tasks · Flywheel · Agents · Quota · Settings` (preceded by the fixed
    `Back` slot) when `plugins/flywheel` is loaded, and omits `Flywheel` cleanly
    (`Chat · Tasks · Agents · Quota · Settings`) when `plugins/flywheel` is
    absent or disabled. `Project Health` (suites, triaging, and autofixing)
    stays owned by standalone `Flywheel`, while task execution `Pipeline`
    (stages, 1:1 lanes and controls, pipeline items, and trends and dwell) lives
    as a first-class tab in `Tasks` owned by `plugins/tasks`.
7.  **Two non-overlapping tabs (`Pipeline | Explore`) + drawer:**
    `Tasks` (`plugins/tasks`) owns `Pipeline` (default: *What needs me right
    now, and how are tasks flowing through stages and lanes?*,
    `/?view=tasks` or `/?view=tasks&tab=pipeline`, `tasks.pipeline`,
    `/tasks pipeline`, and `>` omnibox entry, lazy-loaded via
    `plugins/tasks/ui/tasks_pipeline.ts` with zero `plugins/flywheel/ui`
    imports) — pinning the four typed `Needs You` buckets (collapsing to `0px`
    when empty) above five interlocking RTL-aware stage chevrons (`Queued`,
    `In Flight`, `Approved`, `Promoting`, `Landed`) with problem-only
    warn/danger cues, 1:1 column-aligned engine lanes (`Breaker`, `Workers`,
    `Submit` with folded batch history and `lane:train` compatibility,
    `Promote` with reason-confirmed culprit override, and `Cycle` under
    `Landed`), `Pipeline Items` (opening `tasks.detail` via `?task=<id>` while
    preserving `tab=pipeline`, `window`, and `stage`), and a
    collapsed-by-default `6h|24h|4d|7d` `Trends & Dwell` `<imp-section>`
    (auto-expanded on `section=trends`) — and `Explore` (*How does all the work
    relate?*, lazy-loaded via `plugins/tasks/ui/tasks_explore.ts`) — providing
    the live `Map | Flow | Asks` lenses, `Now | 24h | 7d | All` horizon,
    `Task Compass`, and page-scoped `/` search. `Pipeline` fetches
    `GET /api/tasks/pipeline` (viewer/store-scoped private weak `ETag`/`304`,
    `Vary: Cookie`, partitioned frame-0 `peekPage` SWR) and dispatches
    direct-human/owner-gated lane actions via
    `POST /api/tasks/pipeline/control`. When `plugins/flywheel` is disabled,
    `Pipeline` stays error-free with live task stages/items/dwell, swarm
    `Breaker`/`Workers` lanes, and calm unconfigured `Submit`/`Promote` states
    (never fake `0`s). Clicking any task opens the list-detail right drawer
    without losing scroll or filter state, backed by `1` (`Pipeline`), `2`
    (`Explore`), `j`/`k`, `Enter`, `/`, and `Escape` keyboard navigation
    (leaving key `3` unbound).
8.  **Soft grouping, conservative blocking:** Auto-grouping is reversible and
    yields permanently to human overrides. Execution-blocking `depends_on` edges
    are never added silently from heuristic similarity.

## 2. Current Baseline Audit

Read-only audit of the repository at the time of authoring:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Area | Verified Baseline | Concrete Gap |
|---|---|---|
| `plugins/swarm/` (workflow & tasks) | `src/workflow.rs`: `task_create`, `task_update`, `task_review`, `TaskStatus` (`todo`, `in_progress`, `in_review`, `approved`, `blocked`, `done`), `TASK_SEQ_NODE_ID` (`swarm:task_seq`), `MAX_ACTIVE_FORM_CHARS` (160), `MAX_TASK_STEPS` (20), `MAX_TASK_STEP_CHARS` (200), `is_quiet_progress_only`, `FORCE_OVERRIDE_ROLES`. `src/goal_sync.rs`: `GoalSync`, `goal_upsert`, `goal_steps`, `goal_timeline`, legacy `GoalStatus` (`active`, `waiting_on_human`, `shipped`, `archived`), `GoalDirective`, `EDGE_KIND_STEP_OF` (`step_of`), `auto_goal_id` (`goal-auto-<seg>` / `goal-autoh-<32-hex>`), `body.origin_task_id`, `MAX_GOAL_TITLE_CHARS` (160), `MAX_GOAL_SUMMARY_CHARS` (1024). | Work graph is fused into the multi-agent runtime. `GoalSync` auto-creates 1:1 `goal-auto-*` wrappers for standalone tasks and never transitions them to `shipped` when `step_of` tasks finish, leaving orphaned active wrappers. Legacy `waiting_on_human` is goal-only and conflates wait state with status; tasks and other nodes lack a unified `waiting:<target>` tag. |
| `plugins/swarm/` (DAG, review, dispatch) | `src/edges.rs`: `EDGE_KIND_DEPENDS_ON` (`depends_on`), `EDGE_KIND_BLOCKS` (`blocks`), `EDGE_KIND_SUBTASK_OF` (`subtask_of`), `EDGE_KIND_CHILD_OF` (`child_of`), `EDGE_KIND_STEP_OF` (`step_of`), `EDGE_KIND_DERIVED_FROM` (`derived_from`), `EDGE_KIND_RELATES_TO` (`relates_to`), `EDGE_KIND_SUPERSEDED_BY` (`superseded_by`), `EDGE_KIND_ASSIGNED_TO` (`assigned_to`), `EDGE_KIND_WORKING_ON` (`working_on`), `EDGE_KIND_REVIEW_BY` (`review_by`), `EDGE_KIND_APPROVES` (`approves`), `EDGE_KIND_REQUESTS_CHANGES` (`requests_changes`), `dependency_pair`, `detect_dependency_cycle`, `node_readiness`, `BlockingDepState::{Missing, Unresolved}`, `NON_POST_NODE_TAGS`. `src/task_dag.rs`: `TaskDag`, `EVENT_TASK_UNBLOCKED`, `NodeWatch`. `src/review_gate.rs`: `ReviewGate`, `ReviewMode`, `EVENT_TASK_APPROVED`, `EVENT_REVIEW_CHANGES_REQUESTED`. `src/task_dispatch.rs`: `TaskDispatcher`, `TaskDispatchConfig` (`max_consecutive_failures`, `max_canary_failures`, `max_global_canary_failures`, `timeout_secs`), `dispatch_attempts`, `TAG_PARKED`, `TAG_CIRCUIT_OPEN`, `TAG_MANUAL`, `RESOLUTION_ALREADY_SHIPPED`, `extract_task_file_scopes`. `src/actor_bridge/watchdog.rs`: `stall_checkpoint_secs` (900), `stall_escalate_secs` (1800). `src/dedup.rs`: `node_merge`, `node_tag_jaccard`, `TAG_SUPERSEDED`. | Legacy `TaskDag` and `GoalSync` shims coexist during cutover with `plugins/tasks`'s fail-closed `task_dag`. `resolve_node_watch_enabled` and `FORCE_OVERRIDE_ROLES` still hardcode role names. Retry-cap, stall-escalation, and review-round projections are not yet surfaced as structured `attention_reason` and `In Review` fields on `/api/tasks*`. |
| `plugins/swarm/` (chat & wakes) | `Cargo.toml`: sits on `impromptu_core`, `impromptu_turn`, and optional `impromptu_store` (plus optional `impromptu_knowledge`; zero runtime dependency on `services`, `tasks`, `pulse`, or `feedback`). `plugin.toml`: declares `owns_tags = ["waiting:"]` and `lifecycle_emits = ["wait.opened", "wait.resolved"]`. `src/waiting.rs`: `WaitTarget`, `WaitTargetKind` (`Human \| Agent \| Role \| External`), `WaitTargetView` (`{ kind, id, wait_target, since_ms? }`), `WAIT_REASON_{CLOSED,CLEARED,REPLACED,REPLIED,REVIEW_REQUESTED,REVIEWED,CHANGES_REQUESTED}`, `set_waiting_on` (with optional `reason`), `validate_waiting_before_commit{,_async}`, `reconcile_waiting_after_commit`, `collect_waiting_for_pulse`. `src/conversation.rs`: `MESSAGE_TAG`, `BRANCH_TAG`, `EDGE_KIND_FORKED_FROM`, `EXCLUDED_CHAT_POST_TAGS`, `is_chat_message_node`, `walk_to_thread_root` (`MAX_THREAD_ROOT_HOPS = 32`). `src/actors.rs` & `src/actor_bridge/store_wiring.rs`: `set_working_on`. `src/tools.rs`: `store_reply` (with `waiting_on`), `set_waiting_on`, and optional non-tool `pulse.collect.waiting`. `src/wake_router.rs`: `WakeRouter` (`wait.opened` / `wait.resolved` wakes + `reconcile_waiting_after_commit`). `ui/`: `feed.ts`, `thread.ts`, `message_status.ts`, `agents_pet.ts`, `index.ts` (`swarm.omnibox.store` on `?`). | `append_audit_post_ops` tags `[task] ...` audit posts with `MESSAGE_TAG` and emits `message` events; `is_chat_message_node` accepts every `MESSAGE_TAG` node unconditionally, and `wake_router.rs` filters `[task] ` / `[goal] ` by string prefix. Backend `waiting:<target>` sole ownership and `EDGE_KIND_DERIVED_FROM` are landed; `Global` still needs typed `Needs You` classification on top of `WaitTarget` so autonomous agent handoffs never leak into human attention. |
| `plugins/services/` (inbox & input) | `src/inbox.rs`: `INBOX_NODE_KIND` (`inbox`), `input_request`, `tool_access_request`, `review_request`, `digest`, `elevation_request`, `create_inbox_node_and_emit`, `resolve_review_inbox_node`, `acknowledge_digest_inbox_node`, `review.responded`, `task.reviewed`, `digest.acknowledged` (zero `"waiting:"` strings and zero `swarm` dependency). `src/input.rs` & `src/input_bridge.rs`: `get_input`, `store_get_input_handler`, `input.requested` / `input.responded`. `src/tool_access.rs` & `src/tool_access_aod.rs`: `tool_access.requested` / `tool_access.resolved`. `src/elevations.rs`: `elevation.{requested,approved,dropped,expired,consumed}` (carrying `inbox_node_id`, plus owner `handles` on pending `elevation.requested`). | Direct `waiting:*` helpers are removed from `src/inbox.rs`; `plugins/swarm` observes `services` lifecycle commit events and terminal inbox transitions to attach and clear durable `waiting:human:<id>` tags while standalone `services` works unchanged without `swarm`. |
| `plugins/store/` | `src/orm.rs` & `src/store.rs` ([`store.md`](store.md)): domain-agnostic `NodeKind` & `EdgeKind` (`GRAPH_KIND_PATTERN`, `MAX_GRAPH_KIND_LEN = 64`), `TypedNode`, `VersionedNode<T>`, `TypedEdge`, `TypedEdgeRecord<E>`, `NodeSchema`, `EdgeSchema`, `ActorHandleKind::{Human, Agent, Role}`, O(1) `GraphSchemaRegistry` & `GraphSchemaProvider` (enforced inside `ProtectedWrites` at `store.commit.before` priority `-100`), `Store::{put_typed, put_typed_cas, get_typed, query_typed, link_typed, unlink_typed, edges_typed, edge_put_typed}`, and idempotent `backfill_typed_edges` (`EdgeBackfillRule`, `EdgeBackfillReport`). `src/backend.rs`: `Node`, `Edge`, `NodeQuery`, `Handle`, `normalize_tag` (`MAX_TAG_LEN = 128`), `Precondition::{NodeVersion, EdgeExists, TableVersion}`, `CommitOp` (incl. RFC 7396 `PatchNode`), `StoreEvent`, `StoreRead`. `src/tags.rs`: `query_tags`, `node_tag_entries`. `src/hooks.rs`: `EVENT_STORE_COMMIT_{BEFORE,AFTER,APPLY}`, `StoreAfterCommit`, `commit_gate`, `DEFAULT_MAX_COMMIT_DEPTH = 16`. `src/pubsub.rs`: `isolate_edge_kind`. `src/watcher.rs`: `TagPredicate`. | Already enforces typed node/edge schemas and indexes `waiting:<target>` tags with zero domain policy (stays 100% domain-free and untouched). `StoreRead::Nodes` clamps `limit` to `1..=500` with no cursor, whereas `StoreRead::NodeTagEntries` supports `(before_ts, before_id)` cursor pagination clamped to `1..=5000`. `plugins/tasks` should register its `TypedNode`/`TypedEdge` schemas via `GraphSchemaProvider` and consume typed edges in `Explore` and the detail drawer. |
| `plugins/tasks/` | `src/{types,config,badge,dag,engine,migrate,organize,pulse,tools}.rs` & `plugin.toml` (registered in `imp/src/builtins.rs`): `Tasks`, `EDGE_KIND_{SUBTASK_OF,DEPENDS_ON,DERIVED_FROM,RELATES_TO,SUPERSEDED_BY,ASSIGNED_TO,REVIEW_BY}`, `MAX_TASK_DEPTH = 8`, `TaskRollup`, `TaskBadgeSummary`, `TaskListReq`, `task_link`, `task_organize`, `task_readiness`, `task_migrate`, `pulse.collect.tasks`, `isolated_edge_kinds = ["derived_from"]`, `DEFAULT_STALE_AFTER_MS = 3_600_000`. `ui/`: `index.ts` (eager badge), `tasks_board.ts` (`createFilterBoxDisclosure`, topbar `search` + `+` actions), `tasks_detail.ts`, `tasks_model.ts`, `tasks.css`. | Ships legacy two-tab `attention \| global` board (`default_tab = "auto"`), retains pre-cutover `TaskStatus::NeedsDecision` / `task_decide`, lacks typed `AttentionReason` (`decision \| review \| triage \| stalled`) and `[plugins.tasks.sla]`, expands `approved` as flat rows, lacks `Explore` workstream cards/mini-DAG/facets, and lacks `1`/`2`, `j`/`k`, `Enter`, `/`, `Escape` keyboard navigation. |
| `plugins/workbench/` & `plugins/models/` | `plugins/workbench/src/lib.rs`: `WorkbenchView`, `WorkbenchConfig`. `ui/bottombar.{ts,css}`: `RAIL_BREAKPOINT_PX = 600`, `formatNavBadgeCount`, `selectNavSlots`, always-mounted `back`. `ui/topbar.{ts,css}`: `ChromeSlotContribution`, `ChromeIndicator`, `VIEW_TITLES`, `TopbarViewTabs`, `TopbarViewAction`. `ui/shell.ts`: `WorkbenchViewId`, `WorkbenchParams` (`view`, `channel`, `thread`, `task`, `tab`, `scope`, `executor`, `source`, `window`, `focus`, `agent`, `human`, `pool`, `model`, `section`, `status`, `q`, `filter`, `modified`), `bindPageSearchViewActions`, `hasDetailRoute`, `goBack`. `ui/omnibox.ts`: `WorkbenchOmniboxTarget`, `createWorkbenchPageSearch` (`PAGE_SEARCH_OMNIBOX_ID = "imp-wb-page-search"`, `collectPageSearchItems`, `revealPageSearchTarget` over `<imp-omnibox mode="search">`). `ui/layouts/default.layout.json`: `tasks` `imp-split` (`pane-tasks` + `pane-task-detail` when `param.task != ""`, `ratios: [0.58, 0.42]`, `minSizesPx: [340, 320]`, `belowPx: 1120` `drawer-trail`, `belowPx: 768` `nav-stack`, `edgePeek: true`) and standalone `flywheel` pane (`maxKeepAlive: 6`). | `tasks` (`order = 30`) and standalone `flywheel` (`order = 35`) both remain distinct plugin-owned pages (transitioning to declarative `[[ui.pages]]` per [`workbench.md`](workbench.md) §7 so omitting a plugin omits its slot, pane, and routes completely). Page-scoped `<imp-omnibox mode="search">` is wired to topbar `icon: 'search'` actions; `tasks.board` still needs a view-owned `PageSearchSource` (`registerPageSearch`) indexing collapsed workstreams/batches and a `/` shortcut in `Tasks`. |
| `plugins/flywheel/` | `src/merge_train.rs`: `MergeTrainCoordinator`, `ActivePrepState` (`batch_id`, `base_rev`, `phase`, `candidate_task_ids`, `pid`, `started_at_ms`), `ActivePromoteBatch`, `EVENT_BATCH_{ASSEMBLED,PEELED,VERIFIED,SUBMITTED,PROMOTED}` (target `batch:<id>`; `flywheel.batch.peeled` carries `batch_id`, `task_id`, `conflict_files`, `error`). `src/promote_train.rs`: `PromoteTrain`, `MergeTrainState` (`flywheel.merge_train.state`), `PromoteTrainState` (`flywheel.promote_train.state`: `last_promoted_rev`, `last_promoted_binary_rev`, `consecutive_canary_failures`, `blocked_culprit_cl`, `blocked_batch_tip`, `last_batch_tier`, `last_error`), `BatchTier` (`docs_only \| ui_only \| binary`), `PromoteTier` (`docs_only \| ui_assets_only \| full_binary`), `EVENT_TASK_PROMOTED` (`task.promoted`), `build_submit_rebound_patch`. `src/config.rs`: `LandingConfig`, `PromotionConfig` (`canary_timeout_secs`, `max_canary_failures`), `ShiftLeftConfig`. `src/shift_left.rs`: `ShiftLeftSubscriber` (`SHIFT_LEFT_SOURCE_NAME = "shift_left"`, `EVENT_REVIEW_SHIFT_LEFT`). `src/pipeline.rs` & `src/triage.rs`: `FlywheelPipeline`, `FlywheelTriage` (`accept \| reject \| defer`). `src/health.rs`: Project Health suites/ratchets. `src/diff_stat.rs`: `DiffStatReport`. `src/{landing_gate,cleanup,channel}.rs`. `ui/`: `index.ts`, `flywheel_render.ts` (`bottom-nav` `id = "flywheel"`, `order = 35`). | Owns and retains standalone `/?view=flywheel` for self-hosting `Pipeline` (operational flow, merge/promote trains, canary/LKG health, lead-time/throughput telemetry) and `Project Health`, omitting cleanly when `plugins/flywheel` is not loaded ([`workbench.md`](workbench.md) §7). For decoupled `Tasks` cooperation, still needs optional `tasks.attention` (`Needs You -> Triage`) registration and cumulative `peel_count` increments in `build_submit_rebound_patch` (alongside `last_submit_error`, `submit_consecutive_failures`, and `conflict_files`) for `stalled` detection. `LandingGate` must skip container rollups only when the node has live `subtask_of` children and no own pending change. |
| Optional `pulse` seam & `plugins/feedback/` | The unmounted `plugins/pulse` crate is currently absent from the workspace; optional zero-dependency cooperation uses the `pulse.collect.<source>` (`{ items, cursor }`), `pulse.collected`, and `pulse.signal` (`silent` / `digest` / `urgent`) wire contract (`pulse.collect.tasks` in `plugins/tasks`, `pulse.collect.waiting` in `plugins/swarm`). `plugins/feedback/`: `feedback_promote` creates `P0` tasks with `promotes`/`addresses` edges and `source:human_feedback` (zero `"waiting:"` strings). | `GoalSync` sends its own `cron.tick` nudges; `feedback_promote` targets legacy `task` nodes and `promoted_task_id`. |
| `ui/` & `imp/` | `ui/Cargo.toml` (depends on `impromptu_swarm` and `impromptu_tasks`). `ui/src/api_tasks.rs` (`/api/tasks*`), `api_feed.rs`, `api_inbox.rs`, `api_threads.rs`, `api_flywheel_hot.rs` (`GET /api/flywheel/dashboard`), `api_flywheel_health_hot.rs` (`/api/flywheel/health*`), `flywheel_rpc.rs` (`/api/flywheel/triage*`), `flywheel_index.rs` & `flywheel_snapshot.rs` (`PipelineStage`, `STALE_SNAPSHOT_AFTER_MS = 300_000`, incremental `EventsSince` indexer). `ui/components/drawer.ts`: `<imp-drawer>` (`side = "start" \| "end"`, `pin = "none" \| "docked"`, `modal`, `size`, `width`, `dismissible`, `DrawerCloseReason`, 0-reparent slot, focus restore, edge-swipe). `ui/components/omnibox{,_helpers}.ts`: `<imp-omnibox>` (`OmniboxMode = "dock" \| "modal" \| "search"`, `PageSearchSource`, `PageSearchItem`, `registerPageSearch`, `findPageSearch`). `ui/components/{split,filter_box,select,plot,badge,icon}.ts`. `ui/core/{key,dispatch,widgets,state}.ts` (`KeyEngine`, `WidgetRegistry.list(slot)`, `StateStorage`). `imp/src/builtins.rs`: `OSS_BUILTIN_PLUGIN_NAMES` (includes `"tasks"`). | `/api/tasks` and `/api/tasks/summary` still lack typed `attention_reason` (`decision \| review \| triage \| stalled`), `done_30m_count`/`done_24h_count`, optional decoupled `merge_train` batch summary, and full typed-edge & review-round projections. `/api/flywheel/dashboard` and `/api/flywheel/health*` continue serving standalone `/?view=flywheel` (`Pipeline` and `Project Health`) rather than a `Tasks` endpoint. |
| Agent types & `cos` | `specs/agent-types.md` (open-ended `AgentTypeId`, `[agents.<id>]` stack layers, dual-Store `cos` topology) and `agents/cos/AGENT.md` (optional `pulse`, `store`, `swarm`, `knowledge`, `cron`). | Solo users and `cos` need tasks without loading `swarm` or `flywheel`, without role-name hardcoding, and without coding dispatchers claiming personal or planning tasks. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

## 3. Unified Recursive `Task` Model

### 3.1 One Node, Two Graph Shapes

Every task is a plain `Store` `Node` tagged `task` (zero new `Store` tables).
Shape is derived from live incoming `subtask_of` edges, never a rigid type tier:

-   **Leaf task** (0 live `subtask_of` children): one concrete, achievable
    outcome (a single change, a research answer, a personal commitment). Holds
    its own mutable `status`, optional `acceptance` list, lightweight inline
    `steps` checklist (`<= 20` items, `<= 200` chars each), and `active_form`
    (`<= 160` chars).
-   **Container task** (`>= 1` live `subtask_of` children): a higher-altitude
    outcome composed of subtasks. Its `status`, progress counts, and live pulse
    are computed deterministically from its children and stored in `body.rollup`
    (plus the engine-managed `task:container` tag). Standalone one-offs stay
    leaves; 1:1 `goal-auto-*` wrapper creation and `GoalDirective` /
    `allow_unbound` are retired.

**IDs and sequence watermark:** New tasks allocate `task-<N>` atomically via a
CAS-guarded `tasks:seq` node (`tags: ["state"]`, `{"max_seq": <u64>}`),
mirroring `swarm:task_seq` so authenticated callers over RPC can advance it
under `ProtectedWrites`. Reserved prefixes (`agent:`, `human:`, `state:`,
`channel:`, `tool:`) remain forbidden. Migrated `task-*` and `goal-*` nodes keep
their existing IDs verbatim.

### 3.2 Status Lifecycle & Unified `waiting:<target>` Tags

One 7-variant `TaskStatus` enum replaces `swarm`'s 6-variant `TaskStatus` and
legacy `GoalStatus` (retiring both legacy `waiting_on_human` and any separate
task-only `needs_decision` status), stored identically in `status:<variant>`
(strictly one `status:*` tag per node) and `body.status`. `TaskStatus` tracks
strictly *where the work is*:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Status | Meaning | Terminal? | Auto-cleared by `depends_on`? |
|---|---|---|---|
| `todo` | Queued or not yet started. | No | N/A |
| `in_progress` | Actively being worked on (or container with partial progress). | No | N/A |
| `in_review` | Outcome submitted for review (optional; skipped when `required_approvals == 0`). | No | N/A |
| `approved` | Review quorum met; awaiting landing/promotion or close. | No | N/A |
| `blocked` | Cannot proceed due to unresolved `depends_on`, external hold, owner hold, `parked`, or `circuit-open`. | No | Only when `blocked_kind == "dependency"` and no `parked`/`circuit-open` tag (never clears `waiting:*`) |
| `done` | Outcome achieved (or closed with an exempt `resolution`); `plugins/swarm` strips leftover `waiting:*` tags. | Yes | N/A |
| `archived` | Retired, cancelled, ungrouped wrapper, or superseded (`body.resolution` explains why); `plugins/swarm` strips leftover `waiting:*` tags. | Yes | N/A |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

`body.resolution` reuses `LandingGate`'s exempt values (`already_shipped`,
`no_code`, `duplicate`, `wontfix`) and adds `cancelled`, `superseded`,
`ungrouped`, and `orphan_wrapper`.

**Unified `waiting:<target>` node-tag contract:** Durable wait state tracks *who
has the ball right now* as canonical `waiting:<target>` tags on **any** `Store`
node — a task (leaf or container), message or thread root, knowledge/spec doc,
feedback item, or approval/`get_input` request — with no fake task required for
a standalone question or approval. It is strictly orthogonal to both
`TaskStatus` (a task stays `todo`, `in_progress`, `in_review`, `approved`, or
`blocked` while waiting, so no `resume_status` is needed) and `depends_on` edges
(node-to-node prerequisite work). The prompt already lives in the node's body or
linked discussion message, and who to wake on resolution is the requester,
`owner`, or `author`; no bespoke task-only decision record or duplicate inbox
node schema is added.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| `WaitTarget` Kind | Canonical Tag | Example | Meaning | Wake on `wait.opened` |
|---|---|---|---|---|
| `Human` | `waiting:human:<id>` | `waiting:human:alice` | Decision, answer, approval, or sign-off from a human principal (supports multi-human Stores). | Wakes `human:<id>`. |
| `Agent` | `waiting:agent:<id>` | `waiting:agent:lead` | Delegated handoff, assigned review, or input from a specific agent. | Wakes `agent:<id>`. |
| `Role` | `waiting:role:<name>` | `waiting:role:reviewer` | Review or action claimable by a role (including `/`-nested names allowed by `normalize_tag`). | Wakes `role:<name>`. |
| `External` | `waiting:external:<label>` | `waiting:external:ci` | External wait (CI, timer, third party) so stall detectors and `pulse` skip normal waits. | **Never** wakes or spawns an agent. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

`plugins/store` stays 100% domain-free: it holds zero `waiting:` policy and
simply normalizes (`normalize_tag`, `1..=128` bytes, lowercase `[a-z0-9:._/-]`,
no leading/trailing `:`, no `:::` or `://`), stores, and indexes tags for
existing `node_query`, `tags_query(prefix="waiting:")`, `TagPredicate`, and
`StoreRead::NodeTagEntries` lookups executed by `plugins/swarm`.

-   **Sole ownership in `plugins/swarm` (zero sibling `"waiting:"` strings):**
    Because `plugins/swarm` coordinates principals and carries zero runtime
    dependency on `services`, `tasks`, `pulse`, or `feedback`, it is the
    **sole** owner, reader, writer, formatter, parser, and validator of
    `waiting:*` tags via its single typed `WaitTarget`
    (`Human | Agent | Role | External`), declared in `plugins/swarm/plugin.toml`
    via `owns_tags = ["waiting:"]` and
    `lifecycle_emits = ["wait.opened", "wait.resolved"]`. Sibling plugins
    (`plugins/services`, `plugins/tasks`, any optional `pulse` plugin,
    `plugins/feedback`, `plugins/knowledge`), plus `plugins/store`, `core/`, and
    `imp/`, contain zero `"waiting:"` tag construction or parsing and decouple
    purely via events and optional hooks (no unchecked cross-plugin string
    conventions, no new crate, and no DAG cycles). `ui/src` already depends
    directly on `impromptu_swarm`, so it imports `WaitTarget` directly to
    project structured `waiting_on` (`WaitTargetView`:
    `{ kind, id, wait_target, since_ms? }`) API fields on `/api/feed`,
    `/api/inbox`, `/api/threads/*`, and `/api/tasks*` instead of hand-parsing
    raw tags; `plugins/swarm/ui` owns Chat/Threads, and `plugins/tasks/ui` reads
    those typed API fields rather than parsing raw `waiting:*` tags.
-   **Durable open-interval projection (no per-agent mailbox):** An event is a
    point in time; a `waiting:<target>` tag is the materialized open interval
    between paired `wait.opened` and `wait.resolved` `StoreEvent`s (semantically
    `wait.opened` minus `wait.resolved`). Unlike event cursors (which track
    *seen/delivered*), a wait stays open after reading until explicitly
    resolved, superseded, or closed. Storing it as a tag survives server
    restarts and event-log pruning, respects CAS versioning, and rides on every
    SSE node snapshot and offline cache entry with zero extra joins. Delivery
    remains 100% events — there is no per-agent mailbox or new plugin crate, and
    any principal's queue is simply a `WaitTarget` filter. Routine status
    changes (such as moving to `done`) emit plain `task.*` events and never open
    a wait.
-   **`set_waiting_on` & commit-time validation (`plugins/swarm`):** Rather than
    relying on raw `node_tag`, `plugins/swarm` exposes `set_waiting_on`
    alongside `set_working_on` (supporting `add`, `remove`, `set`, and `clear`
    on any existing `Store` node, with optional `reason`, `expected_version`
    CAS, and `store` alias). It parses targets strictly through `WaitTarget`
    (rejecting empty, malformed, or spoofed values so typos never miss filters)
    and mutates **only** `waiting:*` tags — never granting blanket edits to
    non-`waiting:*` or reserved `wl:*` tags on other principals' nodes. In
    addition, a `plugins/swarm` `store.commit.before` validator rejects any
    malformed `waiting:*` tag (e.g. `waiting:`, `waiting:human:`, unknown kind,
    or invalid segments) from any caller — including RPC, UI, and out-of-process
    writes across node puts, tag ops, and merges — while preserving valid
    multi-target `waiting:*` tags and leaving non-`waiting:*` tags untouched.
-   **Atomic paired events, idempotency & fan-out:** Each tag flip emits
    `wait.opened` or `wait.resolved` in the same `Store` commit. `wait.resolved`
    wakes the requester, `owner`, or `author` (suppressing self-wake loops when
    the requester clears their own wait). One node may hold multiple
    `waiting:<target>` tags at once (e.g. two reviewers or sign-offs); re-adding
    an active target is an idempotent no-op (no duplicate `wait.opened`), and
    clearing one target leaves sibling `waiting:*` tags intact.
-   **Convenience `waiting_on` delegation:** `store_reply` (and pre-extraction
    `task_create`, `task_update`, and `goal_upsert`) in `plugins/swarm` accept
    optional `waiting_on` delegating directly to the same `WaitTarget` /
    `set_waiting_on` helper (zero duplicate logic). Post-extraction
    `task_update` in `plugins/tasks` accepts optional `waiting_on` strictly as a
    convenience that invokes `swarm`'s registered `set_waiting_on` tool/hook
    (keeping zero compile-time dependency on `swarm` and zero `"waiting:"`
    strings or duplicate parser in `plugins/tasks`); if `swarm` is absent,
    passing `waiting_on` fails with an explicit unavailable error rather than
    silently dropping it or writing raw tags. Agents may also call
    `set_waiting_on(node_id=...)` directly on any node. Unlike blocking mid-turn
    `get_input`, setting `waiting_on` lets an agent ask once, yield at zero
    tokens and worker slots, and resume on `wait.resolved`.
-   **Automatic cleanup & event-driven runtime wiring (in `plugins/swarm`):**
    -   *Terminal close:* `plugins/swarm` observes terminal status transitions
        (`done`, `archived`, `closed`, `cancelled`) on task, legacy goal,
        feedback, or request nodes, strips all leftover `waiting:*` tags, and
        emits `wait.resolved` (`reason: "closed"`) only for targets that were
        actually open. Sibling plugins never strip `waiting:*` tags themselves.
    -   *Review handoffs (`plugins/swarm`):* Entering `in_review` sets
        `waiting:agent:<reviewer>` (or `waiting:role:reviewer` when no specific
        reviewer is assigned); submitting `task_review` clears that reviewer's
        wait and sets `waiting:agent:<owner>` on `changes`.
    -   *Approvals & `get_input` (`plugins/services` -> `plugins/swarm`):*
        `plugins/services` keeps zero dependency on `swarm` and zero
        `"waiting:"` strings. It emits its own lifecycle commit events —
        `input.requested` / `input.responded`, `tool_access.requested` /
        `tool_access.resolved`, `elevation.requested` / `elevation.approved` /
        `elevation.dropped` / `elevation.expired` / `elevation.consumed`
        (carrying `inbox_node_id`, plus owner `handles` on pending
        `elevation.requested`), `review.requested` / `review.responded`,
        `digest.created` / `digest.acknowledged`, and `task.reviewed` (clearing
        only `waiting:human:*` on `task` nodes) — and `plugins/swarm` observes
        them (plus terminal request transitions) via `store.commit.after` to
        idempotently attach `waiting:human:<id>` on open and clear it on
        respond, approve, deny, drop, expire, consume, or cancel (surviving
        restarts, staying active even when `wake_router` is disabled, and
        retiring redundant `plugins/services/src/inbox.rs` wait-tag helpers
        rather than duplicating them). Standalone `services` works unchanged
        without `swarm`.

### 3.3 Node Body, Cross-Cutting Facets & Typed `Needs You` (`AttentionReason`)

-   **Core `body` fields:** `title` (`<= 160` chars, single line), `summary`
    (`<= 1024` chars, optional), `description`, `status`, `priority` (`0..=4`,
    default `2`), `created_by`, `created_ms`, `updated_at_ms`,
    `stage_entered_ms` (falls back to `updated_at_ms`), `completed_at_ms` (set
    on transition to `done`), `channel`, `acceptance`, `steps`, `active_form`,
    `active_form_at_ms`, `blocked_kind`
    (`dependency | external | parked | owner`, where an owner hold also sets
    `waiting:human:<id>` via `set_waiting_on` when `swarm` is active),
    `blocked_reason`, `deferred_until_ms` (optional snooze timestamp set by
    inline `Defer`), `resolution`, `origin_message_id`, `origin_thread_id`,
    `discussion_thread_id`, `activity_thread_id`, `rollup` (containers only),
    `grouping`, `parent_lock`, `grouping_exclusions`, and optional
    `file_scopes`.
-   **Opaque sibling fields:** `task_update` preserves unknown plugin-owned keys
    (via `CommitOp::PatchNode` semantics) such as `workspace_id`,
    `dispatched_worker`, `dispatch_attempts`, `max_attempts`,
    `required_approvals`, `pending_change` (aliasing legacy `pending_cl`),
    `submitted_change` (aliasing legacy `submitted_cl`), `promotion_receipt`,
    `last_submit_error`, `submit_consecutive_failures`, `peel_count`, and
    `conflict_files`.
-   **Managed tags:** `plugins/tasks` strips/owns `task`, `task:container`,
    `status:*`, `priority:*`, `channel:*`, `auto_grouped`, and `superseded` (and
    `Store` owns `wl:*`). `waiting:*` is owned and enforced solely by
    `plugins/swarm` via `set_waiting_on` and its `store.commit.before` guard;
    `task_update` mutates only its own topic/managed tags (preserving peer-owned
    tags via incremental `AddTags`/`RemoveTags` and `swarm`'s commit guard,
    without hardcoding `"waiting:"` in `plugins/tasks`) so waits cannot be
    dropped silently or bypass `WaitTarget` validation and `wait.opened` /
    `wait.resolved` emission.
-   **Cross-cutting facet tags:** Area/plugin (`area:<slug>` and plugin/topic
    tags such as `ui`, `swarm`, `store`, `flywheel`, `tasks`, `mobile`, `specs`,
    augmented at read time from leading `plugins/<slug>/` or `<slug>/`
    `file_scopes`), channel (`channel:<c>`), origin
    (`origin:{human,agent,pulse,cron,feedback,external}`), execution hints
    (`manual`, `parked`, `circuit-open`, `triage`, `exec:<target>`), and
    `swarm`-managed `waiting:<target>` tags slice *across* the containment tree
    rather than forcing a single folder root.
-   **Typed control tags vs. inert freeform tags:** Runtime dispatch,
    file-scope locking, worker-actor tag forwarding, wake urgency, attention
    classification, and quota admission act strictly on explicit typed
    `namespace:value` tags (`status:*`, `priority:*`, `channel:*`, `waiting:*`,
    `attention:*`, `wl:*`, `scope:*`, `role:*`, `source:*`, `exec:*`), typed
    body fields, and registered node-kind or lifecycle constants (`task`,
    `task:container`, `decision`, `manual`, `parked`, `circuit-open`,
    `hold_pending`, `superseded`, and actor-scoped `user_created`).
    `[swarm.dispatch.tags]` rejects bare untyped tags (requiring
    `namespace:value`, or `namespace:` in `prefix`), and
    `extract_task_file_scopes` reads only
    `body.{file_scopes,paths,scopes,component}` plus `scope:<pattern>` tags
    (defaulting to `["**"]`), forwarding only `scope:<pattern>` tags onto
    spawned workers. Freeform tags (e.g. `personal`, `cos`, `ui`, `swarm`,
    `docs`, `skills`, `urgent`, `p0`, `interactive`, `stalled`, `escalated`,
    `needs_decision`) remain freely attachable and strictly inert for search and
    filtering (explicit operator-configured `model_by_tag` remains honored).

**Four typed `Needs You` human-action buckets (`AttentionReason`):** Raw
`waiting:<target>` tags answer *which principal has the ball* across humans,
agents, roles, and external systems; they are too coarse to render directly as
the human's top-of-page queue. At read time, `/api/tasks*` (composing
`impromptu_tasks` with `impromptu_swarm::WaitTarget` — zero raw `"waiting:"`
parsing outside `plugins/swarm`) projects each human-actionable item into one
typed `attention_reason` (`"decision" | "review" | "triage" | "stalled"`, else
`null`) and structured `attention` object
(`{ reason, ask, unblocks_count, since_ms, stall_kind?, inline_actions }`). When
multiple predicates match one item, deterministic precedence is
`decision > review > triage > stalled` so no item appears twice:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| `attention_reason` | Bucket Label | Qualifying Signals (non-deleted, non-terminal, non-`superseded`, not snoozed past `now_ms`) | Row Context & Blast Radius | Inline Quick Actions |
|---|---|---|---|---|
| `decision` | `Decision` | Task (leaf or container) or provenance-linked question message carrying viewer `WaitTarget` (`waiting:human:<id>`) that does not match `review` or `triage` (including `blocked_kind == "owner"` scope/trade-off holds, or `blocked_kind == "owner"` when `swarm` is absent); plus `plugins/services` `input_request` (`get_input`), `tool_access_request`, and `elevation_request` nodes carrying viewer `waiting:human:<id>`. | 1-line ask (wait reason / question / `blocked_reason`), **blast radius** (`unblocks N tasks` from exact transitive non-terminal dependents when `N > 0`), `TaskStatus` badge, workstream/parent chip, and wait age. | `Decide` (inline 1-line reply or option/approve/deny clearing viewer `waiting:human:<id>` via `PATCH /api/tasks/{id}` / `POST /api/inbox/{id}/respond`; `one-way` approvals keep `<imp-confirm-gate>`) and `Defer`. |
| `review` | `Review` | Task carrying viewer `WaitTarget` (`waiting:human:<id>`) with explicit human sign-off intent — `status == "in_review"`, a typed `review_by -> human:<id>` edge, or `wait.opened` reason `"review_requested"` (covering code/PR `pending_change`, spec, and UX deliverables, while an `in_progress` task with an early draft `pending_change` asking a scope question stays in `decision`); plus `plugins/services` `review_request` nodes carrying viewer `waiting:human:<id>`. | 1-line review ask, deliverable chip (spec path, UX surface, or change/PR ref + compact diffstat), blast radius (`unblocks N tasks` when `N > 0`), round, and wait age. | `Approve` (records human sign-off via `task_review` / `POST /api/inbox/{id}/respond` and clears viewer `waiting:human:<id>`), `Decide` (request changes with 1-line note), and `Defer`. |
| `triage` | `Triage` | Pending `task_proposal` nodes (`group \| depends_on \| merge`); untrusted/external or feedback intake `todo` tasks tagged `triage` (carrying viewer `waiting:human:<id>` when `swarm` is active); plus optional decoupled `tasks.attention` peer intake items (when `plugins/flywheel` is enabled and in scope: pending external issues, PRs, health findings, and `shift_left` recurring-defect proposals from `GET /api/flywheel/triage?status=pending`). | 1-line intake summary, source & trust badge (`issue`, `pr`, `shift-left`, `proposal`, author/trust), target area/scope, priority, and age. | `Accept`, `Reject` (or `Dismiss` for proposals), and `Defer` (routing to `POST /api/tasks/proposals/{id}/resolve`, `PATCH /api/tasks/{id}`, or peer `POST /api/flywheel/triage/{binding_id}`). |
| `stalled` | `Stalled / Failed` | Non-`parked` task hitting any failure/SLA ceiling without an open `decision`/`review`/`triage` ask and **not** actively handled by automation (`auto_handling == null`): (a) `retry_capped` (`circuit-open`, `blocked_kind == "external"`, `dispatch_attempts >= max_attempts` / `max_consecutive_failures`, or `submit_consecutive_failures >= max_consecutive_failures`), (b) `conflict_peeled` (`peel_count >= [plugins.tasks.sla].peel_threshold`, default `2`), or (c) `idle_past_sla` (`in_progress`, `in_review`, or `approved` — including autonomous agent/role/merge-train waits — with `now_ms - last_progress_ms >= stage_sla_ms`, where `last_progress_ms = max(updated_at_ms, active_form_at_ms, stage_entered_ms)` and no healthy `waiting:external:*` wait is active). | Plain-English diagnosis via `attention.stall` (headline + attempt/SLA threshold, summarized failure cause or conflicting paths while keeping raw `last_*_error` stripped from lists, host-supplied worker/reviewer liveness when `swarm` is enabled, step progress, and 1-line decision guidance), blast radius (`unblocks N tasks` when `N > 0`), `TaskStatus`, and stall age. | Direct contextual 1-tap `Retry` / `Resume` / `Unblock` / `Details` / `Park` / `Defer <dur>` (`Retry` omitted on already-submitted changes and idle `in_review`/`approved` tasks; `Resume` returns a `blocked` task to `in_progress`; when `swarm` is enabled, `Unblock` posts an idempotent, 5-minute-cooldown structured `[unblock]` nudge to `role:lead` via `POST /api/tasks/{id}/nudge` on the task's canonical `activity_thread_id` — never a human-authored origin thread — without resetting `last_progress_ms`, also shown on blocked rows and the task detail drawer). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**Strict `Needs You` noise rule:**

-   Autonomous handoffs — `waiting:agent:<id>` (worker, reviewer, lead),
    `waiting:role:worker`, `waiting:role:reviewer`, `waiting:role:merge-train`,
    `in_review` tasks awaiting an agent reviewer, and `approved` tasks queued or
    verifying in `MergeTrain` / `PromoteTrain` — **MUST NOT** appear in
    `Needs You` unless they cross a `stalled` threshold (`retry_capped`,
    `conflict_peeled`, or `idle_past_sla`) and automation is no longer actively
    handling them.
-   **Disjoint `auto_handling` projection (no action needed):** Non-`blocked`,
    non-`parked`, non-`circuit-open`, non-external tasks that cross a `stalled`
    threshold while automation is still active are partitioned out of
    `attention` (`attention_reason = null`, excluded from `needs_you_counts`,
    nav badges, `?view=needs_you`, `#reason:stalled`, and Explore
    `critical_blocker`) into `auto_handling` (`kind`: `long_running`,
    `auto_retrying`, `auto_rebasing`, or `auto_landing`). This covers live
    `actor_state == "working"` workers/reviewers, below-cap queued redispatches
    or `todo` conflict-peel requeues while dispatch is active, and `approved`
    tasks queued/retrying on an active unpaused, unblocked submit or promote
    lane. When `swarm` is disabled, an actor stops/goes stale without queued
    recovery, `circuit-open` or `blocked` trips, or the lane pauses/blocks, the
    task promotes immediately back into `stalled` with full `stall` diagnostics.
-   Ordinary `blocked_kind == "dependency"` tasks (whose upstream prerequisite
    is moving normally), intentionally `parked` tasks, items snoozed via
    `deferred_until_ms > now_ms` (until expiry or a newer `wait.opened` /
    failure event), `waiting:human:<other>` waits for a different human in a
    multi-human Store, and healthy `waiting:external:<label>` waits (unless they
    exceed optional `external_ms > 0`) are likewise excluded from `Needs You`.
-   When all four buckets are empty, the `Needs You` strip omits itself (`0px`
    height, zero empty bucket cards) so `Pipeline`'s stage funnel and lanes
    start immediately under the topbar (`GET /api/tasks/summary` still reports
    `running_count` and optional `merge_train` counts for API/summary callers).

### 3.4 Typed Graph Schema, Orthogonal Edges & Atomic Cycle Prevention

`plugins/tasks` (`src/schema.rs`, `TasksSchemaProvider`) defines concrete
`TypedNode` schemas (`TaskGraphNode` -> `task`, `ReviewGraphNode` -> `review`,
`TaskProposalGraphNode` -> `task_proposal`, plus internal state nodes
`task_seq`, `task_dag_epoch`, and `defect_rollup`) and thirteen `TypedEdge`
schemas (`about`, `depends_on`, `blocks`, `subtask_of`, `derived_from`,
`relates_to`, `superseded_by`, `assigned_to`, `review_by`, `working_on`,
`claims`, `approves`, `requests_changes`) implementing `GraphSchemaProvider`
over `plugins/store`'s domain-agnostic typed graph registry (`NodeKind`,
`EdgeKind`, `NodeSchema`, `EdgeSchema`, `ActorHandleKind`, and O(1)
`GraphSchemaRegistry` in `plugins/store/src/orm.rs`; [`store.md`](store.md)
§§1–4). Registration enforces non-empty canonical edge kinds (never untyped `""`
or retired `reply_to`), allowed endpoint kinds, and single `status:*` tags
inside `ProtectedWrites` (priority `-100`, zero extra `store.commit.before`
hooks) while keeping `plugins/store` 100% domain-free (and preserving opaque
sibling body keys via non-denying `additionalProperties`). Containment
(altitude), dependency (time/frontier), assignment/review (`ActorHandleKind`),
and `waiting:<target>` tags (who has the ball; no `waiting_on` edge) stay
strictly separate:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Typed Edge (`src --kind--> dst`) | Meaning | Cardinality & Read/Write Contract | Pub/sub isolated? |
|---|---|---|---|
| `<child> --subtask_of--> node:<parent>` | Containment (altitude). Canonical write kind; dual-reads `child_of` and legacy `step_of` on read (`backfill_typed_edges` upgrades `child_of`/`step_of` -> `subtask_of`). | Strict forest (`task -> task`): `0..=1` parent per task, depth `<= 8` (`MAX_TASK_DEPTH`). | No |
| `<dep> --depends_on--> node:<prereq>` | Execution dependency (time). Canonical write kind; dual-reads inverse `<prereq> --blocks--> node:<dep>` via `(dep, prereq)` normalization (`task_migrate` rewrites `blocks` -> reversed `depends_on`). | DAG (`task -> task`, many-to-many). | No |
| `<task> --derived_from--> node:<origin>` | Provenance to `message`, `feedback`, or intake/signal node. | Many-to-many (`0..N` each side). | **Yes** |
| `<task> --relates_to--> node:<other>` | Soft non-blocking association (cross-workstream links, follow-ups). | Many-to-many. | No |
| `<old> --superseded_by--> node:<new>` | Merge or retired-wrapper lineage (reuses `edges.rs` / `dedup.rs`). | `0..=1` outgoing (`task -> task`). | No |
| `<task> --assigned_to\|review_by--> <actor>` | Principal ownership (`node.owner` stays immutable creator; `assigned_to` is sole current assignee) & requested reviewer (`ActorHandleKind::{Human, Agent, Role}`); paired with typed `working_on`, `claims`, `approves`, `requests_changes`, and `about` edges registered in `TasksSchemaProvider`. | Many-to-many (read in `Pipeline`, `Explore` facets, and detail drawer). | No |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

Single-parent `subtask_of` is deliberate: it prevents double-counting progress
in rollups, gives every task one unambiguous breadcrumb and `Back` path, and
leaves cross-cutting grouping to tags and `relates_to`.

The `task_dag` policy group runs in `store.commit.before` and **fails closed**
(returning an error when `state` is `None`, unlike legacy `TaskDag`). Across
existing plus staged batch edges, it vetoes:

1.  **Missing or non-task endpoints:** `subtask_of` and `depends_on` must target
    an existing, non-deleted `node:<id>` tagged `task` (reconciling `TaskDag`
    with `BlockingDepState::Missing`).
2.  **Containment violations:** self-loops, `subtask_of` cycles, a second live
    `subtask_of` parent (reparenting deletes the old edge and puts the new edge
    in one commit), and resulting depth `> MAX_TASK_DEPTH` (`8`).
3.  **Dependency & cross-axis deadlocks:** `depends_on` self-loops/cycles, any
    direct `depends_on` between an ancestor and descendant, and any cycle in the
    combined wait-for graph
    `{(parent, child)} U {(dep, prereq)} U {(child, ancestor_prereq)}`. This
    catches `C1 -> P2 -> C2 -> P1 -> C1` and inherited-prerequisite deadlocks
    before commit.
4.  **Premature start:** moving a leaf into `in_progress`, `in_review`, or
    `approved` while any own or ancestor `depends_on` prerequisite is missing or
    unsatisfied. A prerequisite is satisfied when it is `status:done`, or
    (for code-level dependents) strictly `status:approved` with a non-empty
    `submitted_change` (preferring canonical `submitted_change` over legacy
    `submitted_cl`) and no `status:blocked` or `parked` hold. Dependents (or
    descendants of a container) carrying the explicit `requires:promoted` tag
    stay gated on full live-promoted `status:done`. Reverting a prerequisite
    from `approved` + `submitted_change` (e.g. promotion rollback to
    `status:blocked`, parking, or clearing `submitted_change`) immediately
    re-blocks unstarted dependents, and an `archived` prerequisite does not
    silently count as `done` (callers explicitly unlink or replace it).
5.  **Spoofed container state:** non-`store` callers adding/removing
    `task:container`, or directly overwriting a container's `status` (except
    `archived`; setting or clearing a container's own `waiting:<target>` tags
    via `set_waiting_on` / `waiting_on` remains allowed without changing
    `status`).
6.  **No prose-only task blockers (`depends_on` DAG invariant):**
    `validate_reason_task_deps` (`plugins/tasks/src/types.rs`) rejects any
    `parked_reason` or `blocked_reason` on `task_create` / `task_update` that
    cites a `task-*` ID without a corresponding typed `depends_on` DAG edge.
    Task-to-task prerequisites live exclusively in `depends_on` edges so
    `TaskDag` computes readiness and emits `task.unblocked` deterministically;
    `parked_reason` and `blocked_reason` are reserved for non-task `human:<id>`
    and `external:<label>` waits (audited continuously in background by
    `plugins/flywheel`'s `builtin:coordination_axioms` health sweep and paired
    with `verifiers/doctor.sh` static edge-write and hook-cap ratchets).

**CAS atomicity across single-node and distributed stores:** Single-node
backends serialize `store.commit.before` under `commit_gate`
(`plugins/store/src/hooks.rs`). Because distributed backends skip `commit_gate`
and only record `Precondition::EdgeExists` for exact `(src, dst)` queries, every
`subtask_of` or `depends_on` mutation also carries `Precondition::NodeVersion`
on the touched endpoints and atomically increments a shared `tasks:dag_epoch`
node (`tags: ["state"]`, `{"epoch": <u64>}`) with `Precondition::NodeVersion`.
`task_dag` reads `node:tasks:dag_epoch` in `store.commit.before` and rejects
`subtask_of`/`depends_on` edge mutations that omit the epoch bump, closing
concurrent `A -> B` / `B -> A` races (with `MAX_DISTRIBUTED_BEFORE_RETRIES = 3`
and bounded caller CAS retry).

**Automatic DAG unlock & recovery reconciliation:** Projected prerequisite
entries report `state` (`done | submitted | unresolved | missing`) plus boolean
`resolved` (honoring `requires:promoted`). When `TaskDispatcher` is enabled,
`plugins/swarm/src/dag_reconcile.rs` (`[swarm.task_dispatch.dag_reconcile]`,
default `interval_secs = 300`, `wake_cooldown_secs = 3600`,
`min_free_disk_mib = 256`, `min_free_mem_mib = 256`) runs an idempotent,
zero-token sweep immediately on boot (after persisted-child and role-slot
reconciliation), immediately when a pause (`policy:swarm.task_dispatch.pause`),
circuit breaker, pool stop, quota cooldown/scale cap, or disk/memory resource
block clears, and on the periodic cadence. It CAS-promotes satisfied
`status:blocked` (`blocked_kind == "dependency"`) leaves back to `status:todo`
(retaining open `waiting:*` tags), recovers orphaned `in_progress` and
`in_review` work, and dispatches strictly under existing dependency,
`file_scopes`, concurrency, pool, quota, and host disk/memory gates (skipping
`manual`, user-stopped, `needs_decision`, and active human-wait holds). When
idle claim capacity remains alongside residual non-automatic bottlenecks
(blocked tasks with landed `submitted_change`, transient error/escalation holds,
repeatedly conflict-peeled or oversized cards, or disjoint-scope serial
`depends_on` chains), it emits one consolidated, fingerprint-deduplicated
`task_dispatch.dag_reconcile` event to `escalation_target` (default `role:lead`)
— immediate on boot/recovery, silent when clean, unchanged within cooldown, or
saturated/gated.

### 3.5 Deterministic Container Rollup

Given a container's live, non-deleted, non-`archived` direct children `S`,
`task_dag` computes its `status` by the first matching rule:

1.  `S` is empty (all children are `archived`) -> `archived`.
2.  All `c in S` are `done` -> `done`.
3.  All non-`done` `c in S` are `blocked` -> `blocked`.
4.  Any `c in S` is `in_progress` -> `in_progress`.
5.  Any `c in S` is `in_review` -> `in_review`.
6.  All non-`done` `c in S` are `approved` -> `approved`.
7.  Any `c in S` is `done` or `approved` (with remaining `todo`) ->
    `in_progress` (partially achieved; `rollup.live` stays `false` when no leaf
    is actively running).
8.  Otherwise (`todo`, or `todo` + `blocked`) -> `todo`.

`body.rollup` stays purely task-domain (zero `"waiting:"` reads in `task_dag`):
it stores both `direct_counts` and recursive `leaf_counts` (keyed by
`TaskStatus`), `leaf_done`, `leaf_total` (excluding `archived`), `active_leaves`
(`in_progress + in_review + approved`), `live` (`active_leaves > 0`), and
`frontier` (up to 3 active leaf summaries `{ id, title, status, active_form }`).

`waiting:<target>` tags stay orthogonal to rolled-up `status` and are **never**
copied from descendants onto an ancestor's `tags` (so direct `WaitTarget`
queries never double-count a parent and child). A container's own waits live on
its own `waiting:*` tags; if a container rolls up to `done` or `archived`,
`plugins/swarm` observes the terminal transition and strips any leftover
`waiting:*` tags with `wait.resolved` (`reason: "closed"`), so sign-offs that
must gate completion live on an open or `in_review` leaf task. Typed
`waiting_on` and `descendant_waiting` (map of `WaitTarget` to count of distinct
non-terminal descendants carrying that wait, plus waiting-leaf highlights in the
projected frontier) are computed at read time from `plugins/swarm`'s
`WaitTarget` query — directly in `ui/src/api_tasks.rs` and via an optional
`swarm` read hook for `task_get` / `task_list` (empty when `swarm` is absent),
walking `subtask_of` ancestors at most `MAX_TASK_DEPTH = 8` hops from the open
waiting set.

**Single-commit ancestor propagation:** On `store.commit.after`, `task_dag`
walks the `subtask_of` ancestor chain bottom-up (at most `MAX_TASK_DEPTH = 8`
hops) and writes **all** changed ancestors in **one** batched `StoreAfterCommit`
guarded by each ancestor's `Precondition::NodeVersion`, skipping unchanged
ancestors. This finishes in `+1` commit depth instead of `+depth`, staying far
below `DEFAULT_MAX_COMMIT_DEPTH = 16` (`plugins/store/src/hooks.rs`). Reopening
a `done` child or attaching a new `todo` child automatically reopens a `done`
ancestor and emits `task.reopened`.

**Last-child removal:** If reparenting or deletion leaves a container with zero
children (not even `archived` ones), `task:container` and `body.rollup` are
cleared. The node becomes a leaf tagged `manual` (preventing accidental
auto-dispatch of an emptied wrapper) retaining `done` if already `done`, else
`todo` (leaving any peer-owned `waiting:*` tags intact when non-terminal).

## 4. First-Class Provenance & Messages <-> Tasks

### 4.1 Distinct Primitives, Many-to-Many Bridge

Messages are immutable, chronological communication events (`message` nodes).
Tasks are mutable, DAG-ordered outcome nodes (`task` nodes). They connect via
`<task_id> --derived_from--> node:<message_id>`, registered in
`isolated_edge_kinds` (`store.isolate_edge_kind("derived_from")`) so linking or
unlinking a task notifies `node:<task_id>` without spuriously waking subscribers
of the originating message, while UI SSE streams still receive the edge and node
deltas to refresh status chips live.

Creation accepts optional `origin_message_id` (and resolves `origin_thread_id`
by walking `reply_to`/`thread_id`/`replies_to` up to 32 hops, stopping at any
`branch` node, matching `walk_to_thread_root` without depending on `swarm`).
Updates accept `add_origins` / `remove_origins` without overwriting the primary
`origin_message_id`. This matches the immediate provenance slice 1:1 so edges
created before full `plugins/tasks` extraction require zero rewriting.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Cardinality (msg : task) | Example | `derived_from` & `discussion_thread_id` | Chat & Tasks Behavior |
|---|---|---|---|
| `1 : 0` | Pure Q&A or brainstorm. | None. | Unchanged message; zero task chrome. A standalone question may still carry `waiting:human:<id>` directly on the message/thread with no fake task. |
| `0 : 1` | Created in Tasks tab, `pulse`, `cron`, or agent decomposition. | Empty `derived_from`; `discussion_thread_id = null` until first human-facing post. | No fake root post in `main`. First steering reply or question waiting on a human lazily creates one canonical thread and CAS-sets `discussion_thread_id`. |
| `1 : 1` | Single user request spawns one task. | 1 edge; `discussion_thread_id = origin_thread_id`. | Compact live chip on message; Task Detail embeds the exact same thread. |
| `1 : N` | One request decomposes into parent + subtasks or `N` siblings. | `N` edges to the message; each starts with `discussion_thread_id = origin_thread_id`. | Message shows one rolled-up chip (e.g. `2 working · 1 done`). Subtask replies post to `origin_thread_id` with `body.node_id = <subtask_id>`; deep side-topics can explicitly `store_fork` (`forked_from`). |
| `N : 1` | Follow-up messages refine or steer an existing task (same or other thread). | `N` edges from the task; primary `origin_message_id` and `discussion_thread_id` stay pinned to the first origin. | Every linked message shows the task's live chip. Task Detail lists the primary origin plus "Also linked from" back-links; replies go once to `discussion_thread_id` (no cross-thread spam). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 4.2 Live Status on Chat Messages, `Working` & `Waiting on me` Filters

`GET /api/feed` (`ui/src/api_feed.rs`) projects `derived_tasks` (including typed
`waiting_on` fields decoded via `impromptu_swarm`'s `WaitTarget`) strictly for
the returned page's message IDs via incoming `derived_from` edge lookups
(`O(page_size)`, never a full-table scan), and the client updates chips in place
(`preserveDom`) from SSE deltas:

-   **Inline status/jump chip:** Rendered on root messages (and thread headers)
    that have `>= 1` non-`superseded` linked task, using human-readable labels
    and semantic `--imp-*` tokens — **never** raw `msg-*` or `node-*` ID chips.
    Single task: `Waiting on you` (when `waiting_on` includes the current
    human's `waiting:human:<id>`, taking urgency precedence over status),
    `Queued`, `Working` (with optional truncated `active_form` and pulse),
    `In review`, `Blocked`, or `Done`. Multiple tasks: compact rollup ordered by
    urgency (e.g. `1 waiting on you · 2 working`, `2 working · 1 done`),
    preferring the parent task when a message links both a container and its own
    descendants so counts are never doubled.
-   **One-tap navigation:** Tapping a single-task chip navigates to
    `/?view=tasks&task=<id>`; tapping a multi-task chip opens the parent task
    (if one wraps them) or a compact popover listing each linked task.
-   **Chat `Working` filter:** A message matches `Working` when it has an active
    live agent turn (existing `message_status.ts` projection) **or** at least
    one linked non-`superseded` task in a non-terminal status (`todo`,
    `in_progress`, `in_review`, `approved`, `blocked`).
-   **Chat `Waiting on me` filter & `waiting:` queries:** The top-right Chat
    filter box adds a `Waiting on me` shortcut toggle alongside `Unread` and
    `Working`, plus `waiting:me` (the current user's `waiting:human:<id>`),
    `waiting:@<agent>` (`waiting:agent:<id>`), `waiting:role:<name>`, and
    `waiting:external:<label>` (or `waiting:external:` prefix) queries. All
    resolve through `plugins/swarm`'s single typed `WaitTarget` query over
    `waiting:<target>` tags. A message/thread matches when the message or thread
    itself carries the tag (catching standalone `1:0` questions), when a linked
    non-`superseded`, non-terminal task reachable via `derived_from` (or
    `body.node_id`, including `swarm` review waits) carries it, or when a linked
    `plugins/services` approval/`get_input` request node carries it (tagged by
    `swarm` from `services` events).
-   **Provenance rollup without double-counting:** Never mirror a child's or
    linked node's `waiting:<target>` tag onto an ancestor container or origin
    message; tag only the node owning the open wait. When projecting counts
    across Chat chips, `Pipeline`'s `Needs You` buckets, and the Tasks badge,
    deduplicate by distinct waiting node ID and collapse any task-scoped message
    (`body.node_id == task.id` or `derived_from`-linked message) carrying the
    same `WaitTarget` as its linked task into one `(task.id, target)` entry.
    Thus one task linked from `N` messages (`N:1`) counts as `1`, a container
    plus a waiting descendant counts as `1`, a task plus its own question
    message counts as `1`, two distinct waiting sibling tasks (`1:N`) count as
    `2` inside one Chat thread row, and each distinct `services`
    approval/`get_input` request node counts once without mirroring onto its
    task.

### 4.3 Noise Separation: Discussion vs. Activity Trail

Every task separates two streams cleanly:

1.  **Discussion (`discussion_thread_id`):** Signal-only, human-facing
    conversation shared identically between Chat and Task Detail — originating
    prompt, steering replies, questions carrying `waiting:human:<id>`, and
    concise milestone or completion updates. In a `1:N` shared thread, Task
    Detail highlights/scopes to messages with `body.node_id == task.id` (plus
    the origin message) with a one-tap `Show full thread` toggle.
2.  **Activity trail (`activity_thread_id` + `StoreEvent`s):** Collapsed by
    default inside Task Detail (one summary line: latest step + count). Holds
    `task.*` and `wait.*` (`wait.opened` / `wait.resolved`) lifecycle
    `StoreEvent`s, `review` nodes, change/verification receipts,
    `task_activity`-tagged notes (**never** tagged `message`, and added to
    `NON_POST_NODE_TAGS` and `EXCLUDED_CHAT_POST_TAGS`), and, when `flywheel` is
    active, internal worker/reviewer coordination in `channel:imp::flywheel`
    (`activity_thread_id`).

`plugins/tasks` never calls `append_audit_post_ops` with `MESSAGE_TAG` into a
human thread. This fixes the `is_chat_message_node` leak structurally and lets
`wake_router.rs` drop its `[task] ` / `[goal] ` string-prefix heuristic in M3.2.

### 4.4 `waiting:<target>` Question, Resolution & Milestone Flow

-   When an agent needs a human answer or sign-off on a task, it posts **one**
    concise question message into `discussion_thread_id` (lazily creating it for
    `0:1` tasks) with `body.node_id = task.id` via `store_reply` with optional
    `waiting_on` (or sets `waiting:human:<id>` on the task via `set_waiting_on`
    / `task_update(waiting_on=...)`), then yields at zero tokens. Standalone
    `1:0` chat questions pass `waiting_on` on `store_reply` to tag the
    message/thread directly with no task created.
-   The human can answer or clear from **either** Chat (replying in the thread
    or tapping clear/respond) **or** Tasks (`Pipeline`'s `Needs You` inline
    actions or the Task Detail right drawer). Both paths clear the same
    `waiting:human:<id>` tag through `plugins/swarm` (`set_waiting_on`, or
    `task_update(waiting_on=...)` delegating to it) — or, for `get_input`,
    one-way approval, and elevation nodes, via the `plugins/services`
    respond/approve/deny handler, whose resolution event (`input.responded`,
    `tool_access.resolved`, or `elevation.{approved,dropped,expired}`) triggers
    `plugins/swarm` to clear `waiting:human:<id>` — emitting `wait.resolved`,
    waking the requester/owner/author, and updating the nav badge and message
    chip in one round trip. If both a task and its paired question message
    carried the same target, resolving clears both via `swarm` so neither side
    lingers.
-   A free-form human reply in `discussion_thread_id` wakes the task's
    coordinator/owner (or message author) with the open wait context so it
    clears the task's wait immediately (or keeps/updates it with a follow-up if
    still ambiguous); replying directly to a waiting message via `store_reply`
    can clear the replying human's own wait on that message, and the human can
    always clear directly with one tap via `set_waiting_on`, avoiding stale
    badges.
-   Routine milestones (such as moving to `done`) emit `task.*` events and post
    concise updates without adding `waiting:*`, keeping wait filters strictly
    high-signal.

## 5. Configurable Badge Semantics (`[plugins.tasks]`)

`plugins/tasks` exposes a typed, hot-reloadable (`"x-reload" = "hot"`),
`deny_unknown_fields` configuration schema under `[plugins.tasks]` (surfaced
automatically in Workbench Settings and leaf-merged across `[[stack]]` layers
and per-agent bundles via `merge_config_leaf_keys`):

```toml
[plugins.tasks]
enabled = true
default_tab = "pipeline"      # "pipeline" | "explore" (legacy "global" | "auto" | "attention" -> "pipeline")
override_roles = []           # explicit role tags allowed to pass force = true

[plugins.tasks.badge]
# needs_you | waiting_on_me | active | open | none | custom
preset = "needs_you"
scope = "leaves"              # "leaves" | "roots" | "all"
include_proposals = true      # pending task_proposal nodes in `triage`
tone = "auto"                 # auto | accent | warn | danger | neutral | ok
cap = 99                      # 1..=999; formatted via formatNavBadgeCount
statuses = []                 # optional status filter (custom or preset)

[plugins.tasks.badge.tags]    # reuses impromptu_store::TagPredicate
all = []
any = []
none = ["superseded"]
# prefix = "area:"

[plugins.tasks.sla]           # stall thresholds (`attention_reason: "stalled"`)
in_progress_ms = 1800000      # 30m without progress (above 10m watchdog)
in_review_ms = 1800000        # 30m without review progress
approved_ms = 900000          # 15m stuck awaiting merge/promote advance
external_ms = 0               # 0 = never stall healthy `waiting:external:*`
peel_threshold = 2            # >= 2 conflict peels flags `conflict_peeled`
default_defer_ms = 14400000   # 4h inline `Defer` snooze window

[plugins.tasks.organize]
mode = "hybrid"               # "hybrid" | "propose_only" | "off"
min_cluster_size = 3
cluster_window_ms = 604800000 # 7 days
auto_group_threshold = 0.85
propose_threshold = 0.55
max_open_proposals = 10
```

During cutover, legacy `default_tab` values `"global"`, `"auto"`, and
`"attention"` normalize to `"pipeline"` (since `Needs You` is pinned at the top
of `Pipeline` and `Global` is retired), and legacy badge preset `"attention"`
normalizes to `"needs_you"` (while legacy `"needs_decision"` normalizes to
`"waiting_on_me"`) before being retired from the schema.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Preset | What It Counts (non-deleted, non-`superseded`, non-`archived`, non-snoozed) | Default `tone` | Example `aria-label` (`count = 2`) |
|---|---|---|---|
| `needs_you` (default; alias `attention`) | Exact sum of the four typed `Needs You` buckets (`decision + review + triage + stalled`, §3.3), deduplicated per §4.2 — strictly excluding autonomous worker/reviewer/merge-train waits below `[plugins.tasks.sla]`, normal `dependency` blocks, `parked`, and standalone `1:0` chat messages (which stay in Chat's `Waiting on me` filter). Includes pending `task_proposal`s when `include_proposals` and optional peer `triage` count when mounted. | `warn` (`danger` when `stalled > 0`) | `Tasks · 2 need you` |
| `waiting_on_me` | Strict human-wait subset (`decision + review`, plus `triage` items when `include_proposals`) from `plugins/swarm`'s typed `WaitTarget` (`waiting:human:<id>`) query, omitting non-human-waiting `stalled` items. | `warn` | `Tasks · 2 waiting on you` |
| `active` | Tasks in `in_progress`, `in_review`, or `approved` (respecting `scope`). | `accent` | `Tasks · 2 active` |
| `open` | All non-terminal tasks (`todo`..`blocked`, respecting `scope`). | `neutral` | `Tasks · 2 open` |
| `custom` | Tasks matching `statuses` (if non-empty) AND `tags` (`TagPredicate`), respecting `scope`. | `accent` | `Tasks · 2 matching` |
| `none` | Always `0` (badge hidden). | `neutral` | `Tasks` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**No double-counting & eager loading:**

-   `plugins/tasks` evaluates only task-domain counts (`active`, `open`,
    `custom`, `stalled` thresholds, and pending `task_proposal`s) with zero
    `"waiting:"` strings; viewer `waiting:human:<id>` membership for `decision`
    and `review` is supplied by `plugins/swarm`'s typed `WaitTarget` query
    (composed in `ui/src/api_tasks.rs`, or via an optional `swarm` read hook;
    `0` principal waits when `swarm` is absent, while `triage` proposals and
    `stalled` still work).
-   Under `needs_you` and `waiting_on_me`, because containers never copy
    descendant `waiting:*` tags onto themselves, a container surfacing a child
    only via projected `descendant_waiting` is **not** counted a second time;
    one child wait increments the badge by `1`. Provenance-linked message and
    task waits collapse per §4.2, and owner-held `blocked` tasks set
    `waiting:human:<id>` via `set_waiting_on` (no separate
    `include_owner_blocked` flag). Autonomous `waiting:agent:*` and
    `waiting:role:{worker,reviewer,merge-train}` handoffs increment neither
    `needs_you` nor `waiting_on_me` unless the task enters `stalled`.
-   At `0`, the badge is `hidden` and `aria-label` is `Tasks`.
-   `plugins/tasks` registers its `bottom-nav` slot with an extended
    `ChromeIndicator` (`readonly count?: number`) in
    `plugins/workbench/ui/topbar.ts`. In `bottombar.ts`, `buildNavSlot` wraps
    the slot icon in `.imp-wb-icon-wrap` and mounts `<imp-badge variant="solid"
    size="sm" data-corner="top-end" data-part="count">` formatted with
    `formatNavBadgeCount` — identical to `chat`, with zero custom `mountWidget`
    boilerplate.
-   The badge signal initializes eagerly in `plugins/tasks/ui/index.ts` from
    `GET /api/tasks/summary` and updates from SSE `wait.opened` /
    `wait.resolved` events (refreshing/applying typed `waiting_on` projections,
    never parsing raw `waiting:*` tags), task/proposal deltas, and settings
    reloads, so it stays accurate on `/?view=chat` and every other tab even
    before the lazy `tasks` pane mounts.
-   In `ui/components/badge.css`, add `:not([data-variant='solid'])` to
    `:scope[data-tone='warn']:not([data-variant='dot'])` (matching `danger`) so
    solid `warn` corner badges keep the crisp `var(--imp-surface-1)` cutout ring
    instead of a dashed border.

## 6. Navigation, Layout & Mobile Geometry

### 6.1 Slot Ordering & Standalone `Flywheel` Boundary

`bottombar.ts` keeps `back` pinned first, sorts enabled primary plugin nav slots
by ascending `order` / `nav_order` ([`workbench.md`](workbench.md) §7
`[[ui.pages]]`), and pins `settings` last. `Tasks` sits immediately after `Chat`
at `order = 30`, and standalone `Flywheel` stays mounted right after `Tasks` at
`order = 35` whenever `plugins/flywheel` is enabled:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Position | Slot ID | Owner | Icon | `order` (was) | Target |
|---|---|---|---|---|---|
| 0 | `back` | `workbench` (built-in) | `arrow-left` | `10` (`10`) | `workbench.nav.back` (disabled, mounted when `!canGoBack`) |
| 1 | `chat` | `swarm` / `workbench` | `message-circle` | `20` (`20`) | `view = "chat"` |
| 2 | `tasks` | `tasks` (`[[ui.pages]]` / `[[ui.chrome]]`) | `target` (or `check-square`) | `30` (new) | `view = "tasks"` |
| 3 | `flywheel` *(when `plugins/flywheel` loaded)* | `flywheel` (`[[ui.pages]]` / `[[ui.chrome]]`) | `pinwheel` | `35` (`35`) | `view = "flywheel"` |
| 4 | `swarm.agents_pet` | `swarm` (`[[ui.pages]]` / `[[ui.chrome]]`) | `cat` / pet widget | `40` (`20`) | `view = "agents"` |
| 5 | `quota` | `models` (`[[ui.pages]]` / `[[ui.chrome]]`) | `gauge` / `models.quota_pill` | `50` (`10`) | `view = "quota"` |
| 6 | `settings` | `workbench` (built-in) | `settings` | `100` (`100`) | `view = "settings"` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

Because each non-shell page is owned by its declaring plugin (`plugins/tasks`
for `tasks`, `plugins/flywheel` for `flywheel`, aligning with
[`workbench.md`](workbench.md) §7 `[[ui.pages]]`), disabling or omitting
`plugins/tasks` cleanly removes the `tasks` nav slot, split pane, routes, and
commands without leaving a dead button, and disabling or omitting
`plugins/flywheel` likewise omits `flywheel` completely — collapsing primary
navigation cleanly to `Chat · Tasks · Agents · Quota · Settings`
(`maxKeepAlive: 6` when `flywheel` is loaded; 5 active views without it).

**Keep standalone `Flywheel` (`/?view=flywheel`) for health, triage &
autofix:** `Project Health` (repo-generic health suites and monotonic
ratchets), triaging, and autofixing remain inside `plugins/flywheel`'s
standalone `Flywheel` page (`flywheel.dashboard`, `/?view=flywheel`,
`default_view = "flywheel"`, and `/flywheel` / `workbench.view.flywheel`).
Task execution `Pipeline` (5-stage chevrons, 1:1 lanes and controls, pipeline
items, and trends and dwell) is owned by `plugins/tasks` as the `Pipeline` tab
at `/?view=tasks&tab=pipeline` (§6.3, §7.3).

### 6.2 Responsive Fit & Breakpoint Contract

`back` stays mounted when disabled (`0.0px` shift), giving **6 equal columns**
when `plugins/flywheel` is not loaded
(`Chat · Tasks · Agents · Quota · Settings` + `Back`) and **7 equal columns**
when standalone `Flywheel` is also enabled
(`grid-auto-flow: column; grid-auto-columns: minmax(0, 1fr); column-gap: 0`). At
default density (`--imp-touch-min = 44px`, `--imp-space-2 = 8px` inline padding
per side = `16px` total), the 6-slot floor is `6 * 44 + 16 = 280px` and the
7-slot floor is `7 * 44 + 16 = 324px` (with inline safe-area insets applied once
on `#pane-bottombar[data-slot='bottombar']` in `ui/components/shell.css`, never
double-counted):

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Viewport | Nav Mode (today) | Available Inline Width | Per-Slot (6 slots, no `flywheel`) | Per-Slot (7 slots, with `flywheel`) |
|---|---|---|---|---|
| `320px` portrait | `bottom` | `304px` | `50.7 x 44px` (`+6.7px`) | Compact fit (`0px` document overflow) |
| `375px` portrait | `bottom` | `359px` (`311px` w/ `24px` side insets) | `59.8 x 44px` (`51.8px`, `+15.8px`) | `51.3 x 44px` (`+7.3px`) |
| `443x862` portrait | `bottom` | `427px` | `71.2 x 44px` (`+27.2px`) | `61.0 x 44px` (`+17.0px`) |
| `768px` (if `bottom`) | `rail` today (`>= 600px`) | `752px` | `125.3 x 44px` (`+81.3px`) | `107.4 x 44px` (`+63.4px`) |
| `600-1023px` (`rail`) | `rail` (vertical) | `44px` + `8px` pad | `44 x 44px` (`300px` height) | `44 x 44px` (`348px` height) |
| `1440x900` (`rail`) | `rail` (vertical, fine pointer) | `34px` + `16px` pad | `34 x 34px` (`--imp-control-md`) | `34 x 34px` (`--imp-control-md`) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

-   **Simultaneous `99+` badges at `375px`:** `.imp-wb-icon-wrap` is `20 x 20px`
    centered inside `51.3 x 44px` with `flywheel` loaded (`15.6px` horizontal,
    `12px` vertical margin; `59.8 x 44px` / `19.9px` horizontal margin without
    `flywheel`). `<imp-badge data-corner="top-end">` sits at
    `inset-block-start: -6px`, `inset-inline-end: -10px` (`16px` tall,
    `tabular-nums lining-nums`), staying `6px` inside the button's top edge and
    `>= 5.6px` inside its own right cell edge (`>= 21.3px` before the adjacent
    slot's icon). `Chat`, `Tasks`, `Flywheel`, and `Agents` can all display
    badges simultaneously with zero overlap or clipping.
-   **Vertical rail clearance:** `.imp-wb-nav[data-orientation='vertical']` sets
    `overflow-x: clip`. At `>= 1024px`, `7px` inside the `34px` button plus
    `8px` rail padding gives `15px > 10px` badge overhang; at `600-1023px`,
    `12px + 4px = 16px > 10px`.
-   **Keyboard & dynamic slot discipline:** When `keyboardOpen` is true in
    `bottom` mode, `data-kb-hidden="true"` hides the row and sets `inert` on all
    mounted nav buttons. Only enabled plugins declaring primary `[[ui.pages]]`
    occupy nav slots, keeping every button `>= 44px` on `375px`+ phones without
    retiring standalone `flywheel`.
-   **`600px` vs. `768px` breakpoint:** Today `RAIL_BREAKPOINT_PX = 600`
    (`bottombar.ts`) switches to the vertical rail at `600px`, while
    `default.layout.json` keeps `imp-split` in `nav-stack` mode below `768px`.
    `Tasks` sits immediately after `Chat` with `>= 44px` touch targets in both
    modes across `<= 768px`; §11 item 1 confirms whether to keep `600` or raise
    `RAIL_BREAKPOINT_PX` to `769`.

### 6.3 List-Detail Layout, URL State & `Back` Navigation

`default.layout.json` mounts `tasks` immediately after `chat` as a two-pane
list-detail `imp-split` paired with `@imp/components`'s RTL-logical end-side
`<imp-drawer side="end">` (`ui/components/drawer.ts`: `pin = "none" | "docked"`,
`dismissible`, `DrawerCloseReason`, 0-reparent slot, focus restore, and
edge-swipe; `ui/components/split.ts` `drawer-trail` / `nav-stack`), with
`ratios: [0.58, 0.42]`, `minSizesPx: [340, 320]`, and
`persistKey: "workbench.tasks.split"`:

-   `pane-tasks` (`widget: "tasks.board"`, primary list pane — always retains
    its DOM, active tab, expanded stages/workstreams/batches, active filters,
    keyboard cursor row, and exact `<imp-scroll>` offset)
-   `pane-task-detail` (`widget: "tasks.detail"`, `when: param.task != ""`,
    `edgePeek: true` — right-side detail drawer: docked `pin="docked"` trailing
    split pane at `>= 1120px` with 1-click close/resize, slide-over
    `<imp-drawer side="end">` overlay (`drawer-trail`) at `768..1119px`, and
    full-width `nav-stack` sheet with edge-back swipe and preserved background
    `pane-tasks` scroll/filter state at `< 768px`)

**Canonical URL contract:** Reuses existing `WorkbenchParams` keys in
`plugins/workbench/ui/shell.ts` and `default.layout.json` (zero new top-level
URL param names required):

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Param | Values | Applies To | Semantics |
|---|---|---|---|
| `view` | `tasks` | All | Activates `Tasks`. |
| `tab` | `pipeline` (default) \| `explore` \| `health` *(optional, when `plugins/flywheel` is enabled)* | All | Active tab; bare `/?view=tasks` opens `default_tab` (`pipeline`), `lane:*`/`batch:*`/`kpi:*` `focus` with `tab` omitted opens `pipeline`, and any other `focus` with `tab` omitted opens `explore`. `tab=health` opens the optional `Health` tab when `plugins/flywheel` is enabled; when absent/disabled it falls back via `replace` to `default_tab` (`pipeline` or `explore`), clearing `focus`, `executor`, `source`, and `section`. Legacy `tab=global`, `tab=attention`, `tab=auto`, and unknown values normalize to `tab=pipeline` via `replace`. |
| `task` | `<task_id>` | All | Opens/closes the list-detail right drawer (`tasks.detail`) without losing `tab`, `window`, `stage`, scroll, or filters. |
| `store_id` | `<store_id>` (non-default Store ID; omitted for `default`) | All (`params` only; not in `filter_params`) | Optional non-default Store context for multi-space `tasks.detail` deep links; preserved on legacy `tab` normalization and cleared (`store_id = ""`) whenever closing `task` (including via `unwindTasksPageDetail`). |
| `focus` | `<task_id>`, `batch:<id>`, `lane:<id>`, `kpi:<id>`, or `Health` drawer/target ID (`suite:<id>`, `triage:<id>`, `binding:<id>`, `kpi:revision`, or validated finding/item ID) | All | In `Explore`, expands/focuses a workstream or task neighborhood (`Task Compass`, emitting `imp-workbench-detail` when drilled into `focus`); in `Pipeline`, opens the lane/KPI drawer (`lane:train` and `batch:<id>` alias to `Submit` batch history); in `Health`, forwarded to embedded `flywheel.dashboard` (`suite:*`, `triage:*`/`binding:*`, `kpi:revision`, or validated ID; `task:<id>` opens `tasks.detail` via `task=`), cleared when entering or leaving `health`. |
| `lens` | `map` (default, omitted) \| `flow` \| `asks` | `explore` | Active `Explore` lens (`tasks_explore.ts` falls back to `map` for unimplemented/unknown values and clears `lens` when leaving `explore`). |
| `horizon` | `now` (default, omitted) \| `24h` \| `7d` \| `all` | `explore` | Active `Explore` time horizon (`now` = active work, `24h`/`7d` = active + recently landed within window, `all` = all completed; legacy `filter=completed` maps to `horizon=all`; cleared when leaving `explore`). |
| `scope` | `all` (default), `<area_or_plugin>` (e.g. `ui`, `swarm`, `store`, `flywheel`, `tasks`, `mobile`, `specs`), `area:<slug>`, or `channel:<name>` | All | Area / Plugin / channel facet slice across stages and workstreams (also forwarded to embedded `Health` as a fallback `source` facet when `source` is omitted). |
| `filter` | Comma-separated canonical tokens: `needs_you`, `reason:decision\|review\|triage\|stalled`, `owner:<principal>` (or `owner:me`, `owner:unassigned`), `role:<name>`, `completed` (legacy alias for `horizon=all` in `Explore`), `batch:<id>`, `stage:queued\|in_progress\|in_review\|merge_train\|done` (plus legacy `waiting_on_me` -> `reason:decision,reason:review`) | `pipeline`, `explore` | Typed `Attention Reason`, `Owner / Role`, legacy completed-workstream alias, and stage/batch filter. |
| `status` | `all` (default) \| `todo` \| `in_progress` \| `in_review` \| `approved` \| `blocked` \| `done` \| `archived` | `pipeline`, `explore` | Single lifecycle-status filter across `Pipeline` (`Needs You` & `Pipeline Items`) and `Explore`. |
| `q` | Free-text + structured tokens (`reason:<r>`, `area:<a>`, `owner:<p>`, `role:<r>`, `batch:<n>`, `waiting:me\|@<agent>\|role:<r>\|external:<l>`) | All | Full-depth query synced via `replace: true`. |
| `window` | `6h` \| `24h` (default) \| `4d` \| `7d` | `pipeline`, `health` | Pipeline throughput, cycle, pressure, and dwell window; also forwarded to embedded `Health` (`flywheel.dashboard`). |
| `stage` | `queued` \| `in_flight` \| `approved` \| `promoting` \| `landed` | `pipeline` | Active stage-chevron filter (`working`/`in_review` -> `in_flight`, `submitted` -> `promoting`). |
| `section` | `items` \| `trends` (`pipeline`); `sources` \| `health` (`health`) | `pipeline`, `health` | Optional band/section deep-link anchor (`section=sources` preserved on legacy `/?view=flywheel` redirects; cleared when leaving `pipeline` or `health`). |
| `executor` | `<executor_id>` (`all` default, omitted) | `health` | Optional Flywheel executor facet (`params` & `filter_params`), forwarded to embedded `flywheel.dashboard` and cleared when leaving `health` (or on disabled-`flywheel` fallback). |
| `source` | `<source_id>` (`all` default, omitted) | `health` | Optional Flywheel intake-source facet (`params` & `filter_params`), forwarded to embedded `flywheel.dashboard` and cleared when leaving `health` (or on disabled-`flywheel` fallback). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

-   **Tab normalization & `Flywheel` `Health` routing:**
    -   Legacy `/?view=tasks&tab=global`, `/?view=tasks&tab=attention`,
        `/?view=tasks&tab=auto`, and any unknown `tab` value normalize to
        `/?view=tasks&tab=pipeline` via `replace` (no extra history entry, so
        browser `Back` never loops), preserving all valid `Tasks` query params
        (`task`, `store_id`, `focus`, `scope`, `status`, `filter`, `q`).
    -   `/?view=tasks&tab=health` is active only when `plugins/flywheel` is
        enabled; when `plugins/flywheel` is absent or disabled, it falls back
        via `replace` to `default_tab` (`pipeline` or `explore`) and clears
        `focus`, `executor`, `source`, and `section`. Keyboard shortcuts `1` and
        `2` remain bound to `Pipeline` and `Explore` (`3` remains unbound).
    -   `/?view=flywheel` and `/flywheel` (`flywheel.open`, `nav = "none"` — no
        primary-nav slot) remain owned by `plugins/flywheel` as a legacy route
        shim: when `plugins/flywheel` and `Tasks` are enabled,
        `resolveFlywheelPipelineRedirect` and `resolveFlywheelHealthRedirect`
        redirect via `replace` to `/?view=tasks&tab=health` (preserving
        validated `window`, `section=sources`, `executor`, `source`, `scope`,
        and `focus` facets), or to `/?view=tasks&tab=pipeline` /
        `/?view=tasks&task=<id>` for legacy pipeline and `task:` targets,
        without mounting a second hidden dashboard instance (mounting directly
        only if `Tasks` is absent from the shell). When `plugins/flywheel` is
        absent or disabled, `flywheel` and the `Health` tab omit cleanly per
        [`workbench.md`](workbench.md) §7.3.
-   `hasDetailRoute` (`shell.ts`) returns `true` when `view === 'tasks'` and
    `(task.length > 0 || focus.length > 0)`.
-   `goBack` pops `navStack` first; on a direct deep link with an empty stack,
    it closes the detail drawer (`task = ""`, also clearing `store_id = ""`
    when non-empty) first (restoring focus to the originating row at the exact
    saved scroll position), then steps `focus` up to its `subtask_of` parent
    (or `""` at root / `lane:*` / `batch:*` / `kpi:*`), preserving the active
    `tab` and per-view filters.
-   Entering `Tasks`, switching tabs, or opening the right drawer never
    auto-focuses an editable input or opens the virtual keyboard on
    mobile/coarse-pointer viewports (`shouldSuppressAutoFocus`).

## 7. Views (`Pipeline | Explore` + Optional `Health`), Interaction & HTTP API

`tasks.board` publishes its tab switcher (`Pipeline | Explore`, plus optional
`Health` when `plugins/flywheel` is enabled) via `WORKBENCH_VIEW_ACTIONS_EVENT`
(`TopbarViewTabs`), alongside compact upper-right `TopbarViewAction` buttons
(cleared cleanly when leaving `Tasks`, with zero redundant full-width toolbar or
duplicate `New task` button in the pane body):

-   **Topbar `search` button (`/`):** Bound via `bindPageSearchViewActions` to
    Workbench's lazily mounted page-scoped `<imp-omnibox mode="search">`
    (`createWorkbenchPageSearch`,
    `PAGE_SEARCH_OMNIBOX_ID = "imp-wb-page-search"`), backed by `tasks.board`'s
    registered `PageSearchSource` (`registerPageSearch` in
    `ui/components/omnibox_helpers.ts`, §7.5).
-   **Topbar `filter` button:** Opens the shared `@imp/components`
    `<imp-filter-box>` disclosure (`createFilterBoxDisclosure`) with an
    active-filter indicator, `Area / Plugin`, `Attention Reason`,
    `Owner / Role`, and status facets, and preserved per-view filter state
    (§7.5).
-   **Upper-right `+` New task button:** Icon-only `plus` action (`aria-label` /
    `title` `"New task"`, `>= 44px` coarse touch target, `:focus-visible`)
    opening the task-creation modal.

All tabs share semantic `--imp-*` tokens, `@imp/components` primitives
(`<imp-drawer>`, `<imp-omnibox mode="search">`, `<imp-filter-box>`,
`<imp-select>`, `<imp-badge>`, `<imp-chip>`, `<imp-state-card>` — zero raw
`<select>`), `preserveDom` live SSE updates, single-key keyboard navigation
(§7.4), and `0px` horizontal overflow across `320x568`, `375x812`, `443x862`,
`768x1024`, and `1440x900`.

**Default tab & latch rule:** Explicit valid `param.tab` (`pipeline` |
`explore`, or `health` when `plugins/flywheel` is enabled) always wins;
`tab=health` when `plugins/flywheel` is absent or disabled falls back via
`replace` to `default_tab` (`pipeline` or `explore`), clearing `focus`,
`executor`, `source`, and `section`; legacy `tab=global`, `tab=attention`,
`tab=auto`, and any unknown `param.tab` normalize to `pipeline` via `replace`.
When `param.tab` is empty, `lane:*`, `batch:*`, or `kpi:*` `focus` opens
`pipeline`, and any other `focus` opens `explore` (`Task Compass`) so focused
workstream/neighborhood deep links land in context; otherwise open `default_tab`
(default `pipeline`, mapping legacy `"global"`, `"auto"`, and `"attention"` to
`pipeline`). Once rendered, latch the active tab for the session so a live
`Needs You` or badge flip never yanks the user out of the tab they are reading.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Tab (Key) | URL | Question Answered | Primary Axis | Left Outside This Tab |
|---|---|---|---|---|
| `Pipeline` (`1`, default) | `/?view=tasks` or `&tab=pipeline` | *What needs me right now, and how are tasks flowing through stages and lanes?* | Pinned 4 typed `Needs You` buckets (`0px` when empty) + 5 interlocking RTL-aware stage chevrons, 1:1 lanes (`Breaker`, `Workers`, `Submit`, `Promote`, `Cycle`) + inline controls, `Pipeline Items`, and `6h\|24h\|4d\|7d` `Trends & Dwell` | Workstream/lens DAG (`Explore`, §7.2); `Project Health` suites and `Sources & Executors` (optional `Health`, §7.3). |
| `Explore` (`2`) | `/?view=tasks&tab=explore` | *How does all the work relate?* | Live `Map \| Flow \| Asks` lenses + `Now \| 24h \| 7d \| All` horizon + `Task Compass` + unified `?` facet search | Pinned `Needs You` queue and execution funnel/lanes/trends (`Pipeline`, §7.1); `Project Health` and `Sources & Executors` (optional `Health`, §7.3). |
| `Health` *(optional; no key — `3` unbound)* | `/?view=tasks&tab=health` *(legacy `/?view=flywheel` redirects here)* | *Is the project healthy, and how are intake sources and executors operating?* | Lazily mounts `plugins/flywheel`'s `flywheel.dashboard` via `WidgetRegistry`: `Project Health` suites (retired suites toggled via `?include_retired=1`), finding detail, linked open tasks, and `Sources & Executors` with circuit-breaker controls | Active task execution funnel/lanes (`Pipeline`, §7.1), workstream/lens DAG (`Explore`, §7.2), and decision queue (`Brief` / `Pipeline` `Needs You`). Hidden when `plugins/flywheel` is absent/disabled. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 7.1 Tab 1 — `Pipeline` (*What needs me right now, and how are tasks flowing?*)

Default tab (`/?view=tasks` or `/?view=tasks&tab=pipeline`), combining the
pinned **Top — `Needs You` (4 Typed Human-Action Buckets)** strip (`0px` when
empty, `0` `/api/tasks?view=needs_you` GETs when summary attention counts are
`0`) with the lazy-loaded execution `Pipeline`
(`plugins/tasks/ui/tasks_pipeline.ts`, `0` loads on `Explore`, §7.3). The
retired `Global` split-stage view has been deleted; backend
`GET /api/tasks?view=global` and the `task_list` tool's `view: "global"` enum
remain supported for API/agent callers.

#### Top — `Needs You` (4 Typed Human-Action Buckets)

Pinned directly under the topbar and partitioned strictly by `attention_reason`
(§3.3) in fixed urgency order:

1.  **`Decision` (`attention_reason = "decision"`):** Scope or trade-off rulings
    (and `services` input/tool-access/elevation prompts) explicitly awaiting the
    viewer. Displays a readable ask (clamped to 3 lines on cards), blast-radius
    badge (`unblocks N tasks`, `tabular-nums`, shown whenever
    `unblocks_count > 0`), workstream chip (omitted when identical to the
    compact parent eyebrow), wait age, and inline option buttons / **`Reply`**
    (compact 1-line reply form that resolves the wait in place) +
    **`Defer <dur>`** actions.
2.  **`Review` (`attention_reason = "review"`):** Spec, UX, or change/PR
    deliverables explicitly awaiting the viewer's human sign-off. Displays a
    readable review ask, deliverable chip (spec path or change ref + diffstat),
    optional blast-radius badge, review round (`r<k>`), wait age, and inline
    **`Approve`** + **`Request changes`** (1-line note) + **`Defer <dur>`**
    actions.
3.  **`Triage` (`attention_reason = "triage"`):** Pending `task_proposal`s
    (`group | depends_on | merge`), untrusted/external intake tasks, and
    decoupled `tasks.attention` peer items (external issues, PRs, health
    findings, and recurring-defect `shift-left` proposals from
    `/api/flywheel/triage` when `plugins/flywheel` is enabled and in scope;
    terminal `landed`/`cancelled` bindings are excluded and expired deferrals
    re-surface with `defer_expired`). Displays a plain-English headline and
    summary, source/kind/trust and landing-impact badges, `Why it matters` (plus
    optional caveat), `Relates to` scope with clickable trusted task/view links
    (omitting disabled plugins), inline expandable `Details` (findings,
    evidence, suggested fix — or `Proposed guard` for `shift_left_ratchet` —
    optional `Downsides & trade-offs` from `TaskTriageContext.downsides`,
    related tasks, metadata, and action hints), age,
    and per-card inline **`Accept`** / **`Reject`** (or `Dismiss`) /
    **`Defer <dur>`** actions (`!trusted` items render escaped plain text with
    `https://`-only source URLs and no auto-linked prose task IDs).
4.  **`Stalled / Failed` (`attention_reason = "stalled"`, `· Action needed`):**
    Halted retry-capped, `circuit-open`, repeatedly conflict-peeled
    (`peel_count >= peel_threshold`), or idle-past-SLA tasks where automation is
    no longer handling recovery. Displays a structured, tone-coded diagnosis
    block (`danger` for failures/conflicts, `warn` for quiet/idle) with a
    plain-English headline, summarized failure cause or conflicting paths,
    worker/reviewer liveness (when `swarm` is enabled), step progress (never
    showing stale `active_form` on `status == "blocked"`), and a 1-line decision
    prompt, alongside optional blast-radius badge, age, and direct contextual
    1-tap actions (**`Retry`** / **`Resume`** / **`Unblock`** / **`Details`** /
    **`Park`** / **`Defer <dur>`** — no intermediate `Decide` toggle;
    **`Retry`** is omitted on submitted changes and idle `in_review`/`approved`
    tasks).

-   **Ordering, bucket compaction & empty strip:** Hide any sub-bucket with `0`
    items (never render four empty headers). Within each bucket, sort by
    `unblocks_count` desc, `priority` asc (`P0..P4`), then oldest `since_ms`.
    Enforce §3.3's strict noise rule: autonomous `worker`, `reviewer`, and
    `merge-train` waits never appear here unless `stalled`. Peer `triage` items
    collapse under a compact disclosure row unless explicitly filtered
    (`filter=needs_you`, `reason:triage`, or `#reason:triage`). When all four
    buckets are `0`, the `Needs You` section omits itself (`0px` height) so the
    `Pipeline` funnel starts immediately under the topbar.

### 7.2 Tab 2 — `Explore` (*How does all the work relate?*)

Lazy-loaded via `plugins/tasks/ui/tasks_explore.ts` (`<= 80 KiB` gz, `0` loads
on `Pipeline`, passive `pointerdown` prefetch, module-scoped warm
frame-0 cache). Provides all three live lenses (`Map | Flow | Asks`, `Map`
default, zero placeholder or `"coming soon"` tabs), a `Now | 24h | 7d | All`
horizon selector, and the single-task `Task Compass` hourglass
(`focus=<task_id>`) — zero 2D force-directed hairball canvas.

-   **Single-row lens + horizon bar & unified `?` filtering:** Renders one
    compact row hosting `<imp-tabs>` for the three live lenses
    (`Map | Flow | Asks`, `Map` default) and an `<imp-popover>` horizon selector
    (`Now | 24h | 7d | All`, synced to URL `lens=`/`horizon=` with defaults
    `map`/`now` omitted, mapping legacy `filter=completed` to `horizon=all`).
    Area, attention reason, and normalized deduplicated owner/role facets live
    in the unified `?` `PageSearchSource` rather than a multi-select dropdown
    bar. Explore fetches
    `GET /api/tasks?view=explore&fields=summary&include_proposals=false&horizon=...`
    (never overwriting cached full `description`/`acceptance`/`steps` in detail
    SWR) with honest `has_more` load-more pagination past `500` tasks and
    deduped supplemental `focus=<id>` fetches.
-   **Lens 1 — `Map` (Territory / Workstream overview, `N/N` coverage):**
    Partitions open leaves into mutually exclusive top-level **Territory /
    Workstream** rows (`0` dropped, `0` double-counted; containers excluded from
    leaf counts):
    1.  *Container initiative workstream:* Root container `task` node with
        `>= 1` live incoming `subtask_of` / `child_of` (or cutover `step_of`)
        children (`<= MAX_TASK_DEPTH = 8`; `<= 1`-child legacy auto-wrappers
        collapse at read time).
    2.  *Product-surface territories:* Remaining active `standalone`, Tier-2
        `thread` (grouped by conversation/feedback in `Asks`), and Tier-3
        `chain` (grouped by causality in `Flow`) open leaves partition by
        primary product surface (`origin_context.view` -> ranked areas ->
        `file_scopes` root -> `General`) while preserving server-resolved
        `origin_thread` metadata on `ExploreViewProjection` for `Asks` and
        `Task Compass`.
    -   **Compact pulse line + `N/N` receipt & deduplicated gate banner:**
        Single pulse line (`run`, `prom`, `mrg`, `rev`, `q`, `blk`, `+K landed`
        on `24h`/`7d`, match count when filtered) + `covered/total` receipt, and
        at most one `<imp-callout>` promote gate banner (`Flow ->` + `Pipeline`
        CTAs) when `promote_state` is non-`"active"` or has failed revs holding
        submitted tasks (safe when `error_summary` is omitted).
    -   **High-density territory row (`<= 40px` desktop / `<= 56px` mobile):**
        Uses a non-nested `<button class="imp-tasks-ws-toggle">` sibling to cue
        controls (`0` nested `<button>` or `<a>`), aligned segmented progress
        bar + count column, concise breakdown subtitle, same-store `file_scopes`
        collision radar (`N overlap` revealing exact shared paths without cross-
        store false positives), and clickable `critical-blocker` button (`↗`).
        Plain expand reveals compact member rows (`Open detail` on row click,
        `Compass` button to recenter into `Task Compass`) without hijacking
        `focus`.
-   **Lens 2 — `Flow` (Vertical dependency rail & `0 ms` domino simulation):**
    Replaces horizontal DAG-wave scrolling with a single vertical commit-graph
    rail (`0` cut open `depends_on` edges across workstreams, `100%` open-leaf
    reachability, `0 px` horizontal overflow at `375/443/1440`, `>= 44x44px`
    coarse tap rows, `aria-hidden="true"` RTL-flipped SVG lane connectors capped
    to `4` lanes):
    -   Groups gates into **Awaiting promote** (submitted `approved`, honoring
        `state === "submitted"` / `resolved` code-unlock semantics honestly vs
        awaiting live `done`), **Review / awaiting submit**, and **In progress /
        blocked**, plus a collapsible **Independent · no open deps** section and
        an expandable **Completed ancestors** disclosure (`done` tasks collapsed
        by default).
    -   **`0 ms` read-only "What-if it lands?" domino simulation:** Tapping any
        gate toggle (or `Sim: Promote`) runs pure client-side BFS (`0` Store
        writes/RPCs) with strict multi-parent diamond semantics (a task flips to
        simulated `ready!` only when *all* open deps are satisfied or simulated,
        showing remaining blocker count otherwise; self-loops and multi-node
        cycles terminate cleanly via Tarjan SCC with a visible cycle cue).
        Pressing `Clear` or `Escape` (when `!task && !focus`) resets
        transitively while preserving `lens` and `horizon`.
-   **Lens 3 — `Asks` (Feedback-walk storyboard, true channels & `24h` shipped
    receipts):** Read-time grouping (`0` Store writes, keeping `TaskOrganize`
    opt-in) that maps work back to human asks with exact `100%` open-leaf
    coverage (`walks + threads + initiatives + solo = N`, `0` dropped, `0`
    double-counted; containers excluded from leaf counts):
    1.  *Multi-child initiatives:* Active container leaves (excluding collapsed
        `<= 1`-child legacy auto-wrappers so multi-slice initiatives stay
        intact).
    2.  *Feedback walks:* `>= 2` remaining same-author, same-space human
        feedback tasks (`is_feedback === true`, excluding blank/unknown,
        `agent:*`, `store`, and automated findings) chained with `<= 20 min`
        (`1,200,000 ms`) gap between consecutive origin `created_at_ms`
        timestamps (unsorted-safe), displaying a `context.view` route breadcrumb
        (`Views 4 -> Flywheel 3 -> ...`), time span, and sized/lazy safe-raster
        `?w=320` screenshot thumbnail previews (`image/{png,jpeg,webp,gif}`
        single-`/` relative URLs only, explicit `width`/`height`,
        `loading=lazy`, `decoding=async`, and calm `onerror` / missing-origin /
        unsafe-URL stubs).
    3.  *Shared conversation & feedback threads:* `>= 2` remaining tasks sharing
        `origin_thread_id`, displaying and linking the true origin channel
        (`channel: null` -> `#main`, never mislabeled as the task channel).
    4.  *Solo asks:* All remaining 1-task feedback, thread, and unlinked leaves
        (single-item feedback renders cleanly without a multi-step walk label).
    -   **`24h` "What my asks shipped" receipts (`horizon=24h|7d|all`):**
        Filters individual `done` leaves strictly by
        `completed_at_ms >= nowMs - windowMs` (preventing older `done` siblings
        inside active/completed workstreams from leaking into `24h`/`7d`),
        groups shipped items by ask with clickable `submitted_change` diff refs
        and resolution badges, shows a calm empty state when `0` tasks shipped
        in the window, and honors `has_more` load-more pagination past `500`
        tasks. Group expansion state is keyed in `expandedWorkstreams` under
        `asks:<store>:<groupId>` so render-key caching and multi-space isolation
        stay consistent.
-   **`Task Compass` (`focus=<task_id>`) & detail `Neighborhood` strip:**
    Focusing any task renders an hourglass neighborhood (`North`: primary origin
    ask with `context_view` and safe-raster `?w=320` lazy/sized screenshot thumb
    with calm `onerror` fallback + open/collapsed upstream prereqs; `Center`:
    focused task + root-cause hold + real actions `Open diff`, `Nudge`,
    `Thread` using the true origin channel when discussion falls back to
    `origin_thread_id`, `Open detail`; `South`: direct + transitive unlock tree
    + subtasks; `Neighbors`: same-store concurrent `file_scopes` overlaps,
    `relates_to`, and `superseded_by` lineage rendering `superseded by <id>`
    instead of `Missing prereq`). Tapping any neighbor recenters `focus=<id>`
    (pushing history so browser `Back` walks recenter hops; `Escape` unwinds
    `task -> compass focus (up subtask_of) -> lens root` via
    `unwindTasksPageDetail` and emits `imp-workbench-detail`). Task detail
    (`tasks.detail`) displays a compact `Neighborhood` strip (omitted when a
    task has `0` deps/unblocks/overlaps/lineage/hold) with a `Compass ->` jump.
-   **Unified `?` Page-Scoped Search & Auto-Expand:** Pressing `?`/`/` (or
    tapping the omnibox search trigger) opens `<imp-omnibox mode="search">`
    (§7.4–§7.5) with live `area:*`, `reason:*`, `owner:*`, and `role:*` tags
    indexed across all loaded territories and rows. Active filters auto-expand
    matching territories (bounded for DOM budget), highlight matched rows while
    dimming unmatched on-chain ancestors, and unwind via `Escape` without
    resetting `lens=` or `horizon=`.

### 7.3 `Pipeline` Execution Surface & Optional `Flywheel` `Health` Boundary

`Tasks` owns the default `Pipeline` tab (`/?view=tasks` or
`/?view=tasks&tab=pipeline`, lazy-loaded via
`plugins/tasks/ui/tasks_pipeline.ts`, `<= 80 KiB` gz, exposed via
`tasks.pipeline`, `/tasks pipeline`, and the `>` omnibox) backed by
`GET /api/tasks/pipeline` and `POST /api/tasks/pipeline/control`.
`plugins/flywheel` stays a separate plugin (`nav = "none"`, no primary-nav slot)
owning `Project Health` suites and `Sources & Executors`, surfaced inside
`Tasks` as the optional `Health` tab (`/?view=tasks&tab=health`) by lazily
mounting `flywheel.dashboard` through the shared `WidgetRegistry`
(`createTasksHealthController` in `plugins/tasks/ui/tasks_model.ts`, zero
cross-plugin TypeScript imports):

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Surface | Owning Plugin & Route | What It Answers & Owns | When `plugins/flywheel` Is Not Loaded |
|---|---|---|---|
| **`Tasks`** (`Pipeline \| Explore` + optional `Health` + list-detail drawer) | `plugins/tasks` — `/?view=tasks` (`tab=pipeline \| explore`, plus optional `health` when `plugins/flywheel` is enabled; `task=<id>`, `store_id=<id>`, `tasks.board` + `tasks.detail`, `/api/tasks`, `/api/tasks/summary`, `/api/tasks/pipeline{,/control}`, `/api/tasks/{id}`) | *What outcomes need me, how are tasks flowing, and how does work relate?* Owns `Pipeline` (pinned 4 typed `Needs You` buckets collapsing to `0px` when empty, 5 interlocking RTL-aware chevrons with problem-only `--imp-warn`/`--imp-danger` cues, 1:1 `Breaker`/`Workers`/`Submit`/`Promote`/`Cycle` lanes with always-visible inline actions, folded `Submit` batch history + `lane:train` alias, `Pipeline Items`, and `6h\|24h\|4d\|7d` `Trends & Dwell`), `Explore` (live `Map \| Flow \| Asks` lenses, `Now \| 24h \| 7d \| All` horizon, `Task Compass`, and unified `?` facet search, §7.2), the optional `Health` host slot (lazily mounting `flywheel.dashboard` via `WidgetRegistry`), list-detail right drawer, and `1`/`2`, `j`/`k`, `Enter`, `/`, `Escape` keyboard nav (`3` unbound). | **100% functional.** `Health` tab hides and `tab=health` falls back via `replace` to `default_tab` (clearing `focus`, `executor`, `source`, `section`); `merge_train` is `null`, `Pipeline` stays error-free with live task stages/items/dwell, `0px` empty `Needs You` strip, swarm `Breaker`/`Workers` telemetry and local dispatch/unpark controls, and calm unconfigured/disabled `Submit`/`Promote` lanes (honest "—", never fake `0`s; train POSTs return `409 train_unconfigured`). |
| **`Flywheel`** (optional `Tasks -> Health`: `Project Health`, `Sources & Executors`) | `plugins/flywheel` — `flywheel.dashboard` embedded at `/?view=tasks&tab=health`; legacy `/?view=flywheel` & `/flywheel` (`nav = "none"`, redirecting via `replace` to `/?view=tasks&tab=health`, or `tab=pipeline` / `task=<id>` when `Tasks` is enabled; `/api/flywheel/*`, `/api/flywheel/health*`; [`flywheel.md`](flywheel.md), [`workbench.md`](workbench.md) §7 `[[ui.pages]]`) | *Is the project healthy, and how are intake sources and executors operating?* Owns `Project Health` (repo-generic health suites, monotonic ratchets, `?include_retired=1` retired-suite toggle, finding detail, on-demand runs, and linked open tasks opening `tasks.detail`), `Sources & Executors` (with circuit-breaker controls; `reset_breaker` confirmation-gated), and backend signal/triage/autofix automation (without a duplicate `Needs You` queue or `Auto-Fixing` list in the dashboard), plus backend `MergeTrain`/`PromoteTrain` execution surfaced into `Tasks -> Pipeline` via `ui/src/tasks_pipeline.rs` when enabled. | **Omitted cleanly.** Zero `Health` tab, zero nav slot, zero mounted dashboard pane, and zero `/?view=flywheel` or `/flywheel` route/command ([`workbench.md`](workbench.md) §7.3). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

-   **Compact responsive layout:** `Pipeline` and `Explore` share one horizontal
    gutter (`--imp-space-2` below `768px`). `Pipeline` keeps the window
    switcher, source `<imp-select>`, and `Clear` action on one flush row
    (`32px` painted / `44px` coarse hit boxes), centers mobile stage chevrons
    with mark-only non-color health dots (full labels above `400px`, short at
    `<= 400px`, full reason in `aria-label`/`title` and paired lane sheet),
    aligns all 5 lanes 1:1 with proportional `Submit`/`Promote` tracks at
    `340..444px` so paired icon buttons sit side by side in one row (wrapping
    below `340px` or on 3-action incidents), renders a flush hairline item
    tablist with inline-markdown titles and trailing-aligned status badges, and
    collapses `Trends & Dwell` by default in `<imp-section sticky>`
    (auto-expanded on `section=trends`, hosting borderless
    `imp-plot[data-embedded]` charts and subgrid-aligned dwell bars).
-   **Hierarchical sticky section headers:** Scrollable sectioned surfaces in
    `Pipeline` (`Needs You` bucket heads, peer-triage toggle, `Pipeline Items`
    card header, and `<imp-section sticky>` `Trends & Dwell`), `Explore`
    (territory/workstream headers), and `Task Detail` (section headings and
    collapsible `Activity` summary) adopt `@imp/components/section`
    (`attachStickySections` + `.imp-section-sticky-head`): opaque theme surface
    backing with stuck-only hairline dividers, `--imp-reserve-top` iOS clearance
    and top-gap mask, non-sticky collapsed headers, scroll-anchored collapse
    when toggled while scrolled deep inside a section, and
    `scroll-padding-block-start` plus virtualizer `scrollToKey` clearance so
    `j`/`k`, `Tab`, `scrollIntoView`, and `?` omnibox jumps stay unoccluded
    (WCAG 2.4.11).
-   **Strict coupling boundary:** `plugins/tasks` carries zero crate dependency
    on `plugins/flywheel`, zero `plugins/tasks/ui -> plugins/flywheel/ui`
    import, and zero `flywheel_*` tag/state read. When both plugins are loaded,
    cooperation is limited to §9.2's lazy `WidgetRegistry` mount of
    `flywheel.dashboard` for the optional `Health` tab, optional peer
    `triage_items` (`tasks.attention` seam) and `merge_train` batch summary
    assembled in `ui/src`, capability-gated train projection and control relay
    inside `ui/src/tasks_pipeline.rs`, and plain URL deep links / legacy
    `/?view=flywheel` redirects into `/?view=tasks` (without changing either
    plugin's separate ownership).

### 7.4 Interaction Model: List-Detail Right Drawer, Keyboard & Mobile

#### List-Detail Right Drawer (`tasks.detail`)

Clicking any task row, `Needs You` item, expanded `Merge Train` member, or
`Explore` mini-DAG node (or pressing `Enter` on the active row) sets `task=<id>`
and opens `tasks.detail` in the right-hand drawer (§6.3: docked trailing split
at `>= 1120px`, `<imp-drawer side="end">` overlay at `768..1119px`, full-width
`nav-stack` sheet with edge-back swipe at `< 768px`) **without losing**
`pane-tasks`'s scroll offset, active tab, expanded sections/workstreams/batches,
keyboard cursor, or active filters. Switching between tasks updates
`tasks.detail` in place (`preserveDom`, zero close/reopen flash); closing via
`Escape`, the drawer close button (desktop split, overlay drawer, and
standalone; hidden in the mobile `< 768px` Workbench stack), backdrop/edge-swipe
(overlay/mobile), or `Back` clears `task` and restores keyboard focus to the
originating row.

Ordered top-to-bottom for fast scanning and action:

1.  **Header & quick actions:** Editable title, `task-<N>` copyable ID,
    `TaskStatus` badge, typed `attention_reason` badge (when in `Needs You`),
    priority, owner/reviewer `@` chips, workstream breadcrumb (with reparent /
    `Ungroup` when `auto_grouped`), area/facet tags, and context-sensitive
    **quick actions** (`Decide`, `Approve` / `Request changes`, `Accept` /
    `Reject` / `Defer`, status transition / `Retry` / `Unblock`, clear viewer
    `waiting_on` via `PATCH /api/tasks/{id}`, and `Focus in Explore` ->
    `/?view=tasks&tab=explore&focus=<id>`), all `client_op_id`-idempotent with
    `<imp-confirm-gate>` on any `one-way` action.
2.  **`Needs You` / waiting banner** (when `attention != null` or non-empty
    typed `waiting_on`): full ask or stall/peel diagnosis, blast radius
    (`unblocks N tasks`), open typed `waiting_on` chips (projected from
    `WaitTargetView`, zero raw `"waiting:"` parsing), and inline reply / approve
    / deny / defer form (covering linked `services` requests).
3.  **Change / PR & diff card** (when `pending_change`, `submitted_change`,
    `promotion_receipt`, `conflict_files`, or diffstat metadata is present):
    vendor-neutral change/PR reference and state (`draft`, `in review`,
    `batch:<id> <phase>`, `submitted`, `promoted @ <rev>`), compact `+add/-del`
    and touched-file summary (plus conflicting paths if peeled), review round &
    verdicts (`approves` / `requests_changes`), and 1-tap `Open diff` link into
    full Diff Mode (`/?view=diff&change=<ref>`, [`diff-mode.md`](diff-mode.md))
    or external review/PR URL (validated with `isSafeUrl`) without cramping a
    full multi-file editor inside the drawer.
4.  **Typed edges & outcome:** Grouped, clickable typed-edge inspector over §3.4
    (`Parent` via `subtask_of`/`child_of`, `Subtasks` with `k/N done`,
    `Depends on` and `Unblocks` via normalized `depends_on`/`blocks` with live
    status glyphs, `Derived from` originating message links ->
    `/?view=chat&channel=...&thread=...` with graceful `Origin message deleted`
    stub, `Relates to`, and `Assigned to` / `Review by` actor edges) plus quick
    `+ Link` (`POST /api/tasks/{id}/link`), followed by `<imp-markdown>`
    summary/description, `acceptance`, and interactive `steps` checklist.
5.  **Thread (inline shared conversation):** Live `discussion_thread_id`
    messages (scoped to `body.node_id == task.id` + origin message in `1:N`
    threads with 1-tap `Show full thread`). While the drawer is open, the
    Workbench Omnibox (or drawer reply action) targets
    `{ kind: 'task', taskId, threadId, shortId }` (extending
    `WorkbenchOmniboxTarget` in `plugins/workbench/ui/omnibox.ts`), posting to
    `discussion_thread_id` or lazily creating it on first send for `0:1` tasks.
6.  **Activity trail (collapsed by default):** Single summary line expanding
    `task.*`, `wait.opened` / `wait.resolved`, and batch/promote `StoreEvent`s,
    `review` verdicts, `task_activity` notes, and `activity_thread_id` logs.

#### Keyboard Navigation (`Tasks`-Scoped)

Declared in `plugins/tasks/plugin.toml` `[[ui.shortcuts]]` and dispatched as
`CommandSpec`s over the single shared Workbench `KeyEngine` and `Dispatcher`
(`ui/core/{key,dispatch}.ts`; zero private `createKeyEngine`), editable live in
Settings -> Keyboard Shortcuts (`[ui.shortcuts.plugins.tasks]`). Every default
is scoped to `view.id == 'tasks' && !focus.editable && !focus.capture &&
!overlay.open` and guarded against IME composition (`isComposing` /
`keyCode === 229`), modifier keys (`Ctrl`/`Meta`/`Alt`), `<imp-filter-box>`,
and open popovers/drawers/modals, so typing in the omnibox, drawer reply,
create modal, or filter box is never intercepted (and global defaults stay
untouched outside `Tasks`). Tier-2 `ArrowUp`/`ArrowDown`, `Enter`, and `Escape`
stay local non-remappable accessibility mechanics:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Key | Action in `Tasks` | Guard & Focus Behavior |
|---|---|---|
| `1` / `2` | Switch directly to `Pipeline` (`1`) or `Explore` (`2`). Key `3` is unbound. | Updates `tab` (preserving per-tab saved filters and open `pin="docked"` drawer if any), latches the tab, and keeps `0ms` transition latency via frame-0 `peekPage` SWR. |
| `j` / `k` (and `ArrowDown` / `ArrowUp` when list-focused) | Move active cursor to next / previous visible navigable row (`Needs You` rows, peer-triage toggle, `Pipeline Items` rows, `Explore` workstream cards & expanded lens rows). | Roving active row with crisp `:focus-visible` ring, `scrollIntoView({ block: 'nearest' })`, no wrap bounce; if the right drawer is already docked open, `j`/`k` keeps focus in `pane-tasks` until `Enter`. |
| `Enter` | Open (or update) the list-detail right drawer (`task=<id>`) for the active task row; on a peer-triage toggle or `Explore` workstream card, toggle expansion. | Saves trigger row & scroll offset; restores focus to that exact row when the drawer closes. |
| `/` | Open and focus the page-scoped `<imp-omnibox mode="search">` overlay (`createWorkbenchPageSearch`). | Consumes the keystroke (`preventDefault` so literal `/` is not inserted); never interferes with global `/` slash commands when already inside the docked chat omnibox. |
| `Escape` | Layered unwind: (1) close `<imp-omnibox mode="search">` or `<imp-filter-box>` popover -> (2) close `tasks.detail` drawer and restore row focus -> (3) step `Explore` `focus` up to parent / clear `focus`. | Never drops the user out of `Tasks` or clears saved filters unless inside the filter box's explicit two-stage dismiss. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

#### Mobile & Responsive Behavior

-   `>= 44 x 44px` (`--imp-touch-min`) tap targets on tabs, topbar actions,
    inline `Decide` / `Approve` / `Accept` / `Reject` / `Defer` controls, batch
    and `Done` pills, workstream cards, and mini-DAG pills.
-   Static CSS `touch-action: pan-y` on vertical scrollers,
    `touch-action: pan-x pan-y` on horizontal mini-DAG / chip rails, single
    safe-area inset application, and `0px` horizontal document overflow at
    `320px`, `375x812`, `443x862`, `768x1024`, and `1440x900`.
-   Below `768px`, opening a task pushes `pane-task-detail` via `nav-stack`
    (supporting hardware/edge-swipe `Back` to the exact scroll/filter spot),
    `Needs You` inline actions wrap cleanly to a single compact action row
    without horizontal clipping, and live `<imp-kbd>` shortcut hints (derived
    from `keyEngine.chordsFor()`) hide on coarse pointers.

### 7.5 Filtering, Page-Scoped Search, Omnibox & HTTP API Schemas

-   **Page-scoped `/` search omnibox (`<imp-omnibox mode="search">`):**
    `tasks.board` registers a typed `PageSearchSource` via `registerPageSearch`
    (`ui/components/omnibox_helpers.ts`, discovered automatically by
    `findPageSearch` inside `plugins/workbench/ui/omnibox.ts`'s
    `createWorkbenchPageSearch` with zero cross-plugin imports). Its `version`
    signal bumps on task/summary refreshes and tab changes, and `getItems()`
    indexes the active tab's full loaded dataset — including `Pipeline` (stages,
    lanes incl. `Submit Batch History`, `Needs You` & collapsed peer triage, and
    `Pipeline Items` with in-batch labels) and collapsed `Explore` workstreams —
    with `keywords` covering `task-<N>`, title, workstream, `attention_reason`,
    `area:*`/plugin tags, owner/reviewer, and
    `pending_change`/`submitted_change` refs. Selecting an item auto-expands any
    collapsed batch or workstream, scrolls and highlights the row
    (`revealPageSearchTarget`), and sets the `j`/`k` cursor (opening the right
    drawer directly when the item has no visible row in the current tab);
    committing a filter query syncs `?q=` via `replace: true`.
-   **Topbar facet filter (`<imp-filter-box>`):** Toggled from the topbar
    `filter` button (`createFilterBoxDisclosure`), exposing `Area / Plugin`
    (`scope`), `Attention Reason`
    (`filter=reason:decision|review|triage|stalled` and `needs_you`),
    `Owner / Role` (`filter=owner:*`, `filter=role:*`), status pills with
    `tabular-nums` counts (including `Approved`, `Done`, `Archived`),
    `Explore`'s `Show completed` toggle (`filter=completed`), and `?q=` token
    parsing (including server-side `WaitTarget` parsing for `waiting:me`,
    `waiting:@<agent>`, `waiting:role:<name>`, and `waiting:external:<label>`).
-   **Preserved per-view filters:** Active filter state (`scope`, `filter`,
    `status`, `q`) persists independently per tab (`pipeline`, `explore`;
    legacy `global` keys in `tasks.tab_filters.v1` are ignored) through
    `@imp/core`'s scoped `StateStorage` (`ui/core/state.ts`; zero raw
    `localStorage`/`sessionStorage` outside `ui/core/`), isolated from Chat,
    Flywheel, Agents, and sibling views. Switching views, switching `1`/`2`
    tabs, opening/closing the right drawer, or reloading restores saved state
    and active indicators via `replace`; explicit deep-link params override
    cleanly, and any explicit clear or sign-out wipes active state, URL params,
    and storage.
-   **Global omnibox commands:** Register `tasks.open` (`/tasks`),
    `tasks.tab.pipeline` (`1`), `tasks.tab.explore` (`2`),
    `tasks.pipeline` (`?view=tasks&tab=pipeline`, aliasing `"tasks global"`),
    `tasks.search` (`/`), `tasks.cursor.next` (`j`), `tasks.cursor.prev` (`k`),
    `tasks.row.open` (`Enter`), `/task <title>` (quick-create standalone leaf),
    and `tasks.omnibox` (`?` trigger, deduplicated from `swarm.omnibox.store`).
    Route `tasks.attention` (`/attention`) ->
    `?view=tasks&tab=pipeline&filter=needs_you` (removing `tasks.global` and
    `tasks.tab.global`). `flywheel.open` (`/flywheel`, `nav = "none"`) stays
    owned by `plugins/flywheel` and targets legacy `/?view=flywheel`, which
    redirects to `/?view=tasks&tab=health` when `Tasks` is enabled (omitted
    cleanly when `plugins/flywheel` is not loaded).
-   **HTTP API (`ui/src/api_tasks.rs`):** Thin, authenticated, multi-store-aware
    (`extract_store_id_param`), `client_op_id`-idempotent routes over
    `impromptu_tasks` and `impromptu_swarm::WaitTarget` (zero raw `"waiting:"`
    parsing in `ui/src` or `plugins/tasks/ui`, zero
    `impromptu_tasks -> impromptu_flywheel` dependency):
    -   `GET /api/tasks` — accepts `view=global|explore|needs_you|all` (legacy
        `attention` aliases `needs_you`), `scope` (`leaves|roots|all` or facet
        alias mapped to `area`/`channel`/`tag`), `area`, `attention_reason`
        (repeatable/CSV `decision|review|triage|stalled`), `owner`, `role`,
        `batch_id`, `status`, `parent_id`, `focus`, `include_completed` (default
        `false` for `view=explore`), `include_archived` (default `false`),
        `waiting`, `q`, `cursor_ts`, `cursor_id`, `limit`, and `store_id`.
        Projects on each `TaskView`: `waiting_on` (`WaitTargetView[]`),
        `descendant_waiting`, `attention_reason`
        (`"decision" | "review" | "triage" | "stalled" | null`), `attention` (`{
        reason, ask, unblocks_count, since_ms, stall_kind?, stall?,
        inline_actions } | null`), `stage_entered_ms`, `completed_at_ms`,
        `deferred_until_ms`, `areas` (`string[]`), `review`
        (`{ reviewers, round, approvals, required_approvals } | null`), `change`
        (`{ pending_change?, submitted_change?, batch_id?, batch_phase?,
        peel_count?, conflict_files?, diff_stat? } | null`), `edges` (normalized
        `parent_id`, `child_ids`, `depends_on`, `unblocks`, `derived_from`,
        `relates_to`, `assigned_to`, `review_by`), and `unblocks_count`; for
        `view=explore`, also projects `workstreams[]` (`{ id, kind: "container"
        | "thread" | "chain" | "standalone", title, done_count, total_count,
        leaf_counts, active_agents, critical_blocker, areas, origin_thread?,
        completed }`) plus `completed_workstream_count`.
    -   `GET /api/tasks/summary` — returns `ok`, `store_id`, badge (`count`,
        `preset`, `tone`, `cap`, `truncated`), `default_tab`, `needs_you_counts`
        (`{ total, decision, review, triage, stalled }`), `stage_counts`
        (`{ blocked, in_progress, in_review, approved, todo, done }`),
        `todo_ready_count`, `running_count` (`in_progress + in_review`),
        `done_30m_count`, `done_24h_count`, and optional `merge_train` (`{
        in_train_count, unbatched_count, batches: [{ batch_id, phase, tier?,
        task_ids, count, base_rev?, target_rev?, started_at_ms }] } | null`,
        populated via an optional decoupled train-summary provider in `ui/src`
        when enabled and `null` otherwise).
    -   `GET /api/tasks/pipeline` (`window=6h|24h|4d|7d`, `executor`, `source`,
        `tz_offset_min`, `store_id`): viewer/store-scoped private weak `ETag`
        / `304` (`Cache-Control: private, no-cache`,
        `Vary: Accept-Encoding, Cookie, Authorization`) projecting all
        non-container tasks across the 5 stages, 1:1 lanes, `Pipeline Items`,
        and `Trends & Dwell`, cached client-side under
        `(instanceId, principalHash, storeId)` with frame-0 `peekPage` SWR and
        `<= 100 ms` sign-out wipe. When `plugins/flywheel` is disabled, returns
        `200` with live task/swarm telemetry, `merge_train: null`, and
        `configured: false` `Submit`/`Promote` lanes (no fake `0`s).
    -   `POST /api/tasks/pipeline/control`: direct-human, untrusted/taint-free,
        `DeviceScope::Owner`, RBAC-checked, `client_op_id`-idempotent control
        router (`pause_dispatch`, `resume_dispatch`, `reset_breaker`,
        `unpark_task`, `repark_task`, `unpark_all`, `pause_train`,
        `resume_train`, `kick_train` incl. `override_culprit_rev` + `reason`).
        Delegates to `flywheel/control` when `flywheel` is live (rewriting
        `receipt.undo.endpoint` to `/api/tasks/pipeline/control`); otherwise
        executes dispatch/unpark directly against the Store when `swarm` is
        enabled and returns `409 train_unconfigured` for train actions.
    -   `GET /api/tasks/{id}` (full drawer payload: task, `attention`, typed
        `edges` with resolved titles/statuses, `change` + diff metadata,
        `review` history, and initial thread/activity slice), `POST /api/tasks`,
        `PATCH /api/tasks/{id}` (accepting optional `waiting_on` delegated to
        `impromptu_swarm::set_waiting_on`, `deferred_until_ms` for inline
        `Defer`, `reply` for atomic inline `Decide` reply + wait clear, and
        `verdict` delegating to `impromptu_swarm`'s `task_review` for inline
        `Approve` / request changes — retiring any separate `/decide` endpoint),
        `POST /api/tasks/{id}/link`, `POST /api/tasks/organize`, and
        `POST /api/tasks/proposals/{id}/resolve`.
    -   `GET /api/inbox` and `POST /api/inbox/{id}/respond`
        (`ui/src/api_inbox.rs`) share the same `impromptu_swarm::WaitTarget`
        projection and `waiting:human:<id>` clear path (zero separate inbox wait
        state).

## 8. Hybrid Self-Organizing DAG

Three complementary layers organize the graph without requiring manual ticket
filing or mandatory LLM calls:

1.  **Top-down at intake:** Callers of `task_create` either pass `parent_id`
    (attach to an existing active task), create a parent plus sibling leaves
    with explicit `depends_on` edges, or omit `parent_id` to leave a clean
    standalone leaf (no 1:1 wrapper).
2.  **Deterministic signals (zero-LLM):**
    -   *Provenance & lineage:* Shared `origin_thread_id`, `derived_from`
        message, `forked_from` branch, or follow-up created from a review/task
        (`parent_id` or `relates_to`).
    -   *Scope & change overlap:* Overlapping `file_scopes` globs or shared
        `pending_change` IDs (supplied on the task or via passive `tasks.signal`
        events from `swarm`/`flywheel`).
    -   *Facet similarity:* Shared `channel`, `area:*`, and topic-tag Jaccard
        similarity (matching `node_tag_jaccard` in
        `plugins/swarm/src/dedup.rs`).
    -   *Impact:* Exact transitive `unblocks_count` recomputed on dependency
        changes to display blast radius (`unblocks N tasks`) and rank
        `Pipeline`'s `Needs You` buckets and `Explore`'s critical-path blocker
        badges.
3.  **Bottom-up clustering (`task_organize`):** Runs on bounded `cron.tick`
    sweeps (or on demand via `task_organize(dry_run=...)`) over ungrouped,
    unlocked, non-`archived` standalone leaves updated within
    `cluster_window_ms` (default 7 days). When `>= min_cluster_size` (`3`)
    leaves form a cluster with composite score `s` (weighted across shared
    `origin_thread_id`, `area:*`/channel, `file_scopes`, and tag Jaccard;
    optional agent-supplied title refinement):
    -   `s >= 0.85` (and `mode == "hybrid"`): atomically create a container
        tagged `auto_grouped` with `body.grouping = { source: "auto", rule,
        fingerprint, score, grouped_at_ms }`, attach `subtask_of` edges via CAS,
        and emit `task.grouped`.
    -   `0.55 <= s < 0.85` (or `mode == "propose_only"`): upsert a
        `task_proposal` node (`tags: ["task_proposal", "status:pending"]`,
        **not** tagged `task`, `kind: "group" | "depends_on" | "merge"`,
        deterministic `dedup_key`), capped at `max_open_proposals` (`10`).
    -   `s < 0.55`: leave standalone.

**Conservative `depends_on`:** `task_organize` **never** silently inserts a
`depends_on` edge from heuristic similarity or `file_scopes` overlap. Scope
overlap emits a `task_proposal` (`kind: "depends_on"`) or stays runtime
serialization in `swarm`. Only explicit caller edges or verified structural
lineage (e.g. a stacked change referencing its parent change) create
`depends_on` automatically. Near-duplicates emit `kind: "merge"` proposals,
applied via CAS-guarded `node_merge` (`superseded_by` + `superseded`, preserving
all `derived_from` edges).

**Sticky human overrides:** Any `human:*` reparent or ungroup (or explicit
`pin_parent = true`) writes
`body.parent_lock = { locked_by, locked_at_ms, parent_id }` and appends the
rejected parent ID / cluster `fingerprint` to `body.grouping_exclusions`
(bounded to 32 entries). Dismissing a `task_proposal` marks it
`status:dismissed` and records its `dedup_key` so it is never re-proposed.
Ungrouping an `auto_grouped` container detaches all children atomically, writes
the exclusion fingerprint onto each child, and archives the empty container with
`resolution = "ungrouped"`.

## 9. Extraction, Plugin Cooperation & Live Migration

### 9.1 `plugins/tasks` Surface & Dependencies

`plugins/tasks/` (`impromptu_tasks`, binary `impromptu-tasks`, `plugin.toml`)
defines capability group `tasks` and policy groups `task_dag` (default on),
`task_organize` (default on, `mode = "hybrid"`), and `task_freshness` (optional
bounded `trace.task_nudge` fallback when `pulse` is absent), registering its
`TypedNode` and `TypedEdge` schemas via `impromptu_store::GraphSchemaProvider`
with `0 LOC` in `core/` and `imp/` (`"tasks"` is already wired in
`imp/src/builtins.rs`).

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Tool | `DoorClass` | Replaces | Purpose |
|---|---|---|---|
| `task_create` | `TwoWay` | `task_create`, `goal_upsert` (create) | Create a task (optional `parent_id`, `depends_on`, `origin_message_id`, `store`). |
| `task_update` | `TwoWay` | `task_update`, `goal_upsert` (update) | CAS update (`expected_version`, `claim_if_unassigned`, quiet `active_form`/`steps`, `add_origins`/`remove_origins`, optional `waiting_on` delegating to `swarm`'s `set_waiting_on` hook). |
| `task_get` | `Read` | `node_get` + `goal_steps` + `goal_timeline` | Fetch task, rollup, children, readiness, provenance, optional timeline, and projected `waiting_on` / `descendant_waiting` (via optional `swarm` hook). |
| `task_list` | `Read` | ad-hoc `node_query` | Query `global` (staged), `explore` (workstreams, typed edges, and waves), or `needs_you` (4 typed `attention_reason` buckets; with `scope`, `area`, `owner`, `role`, `status`, `q`, cursor, and optional `waiting` delegated to `swarm`'s hook). |
| `task_review` | `TwoWay` | legacy `swarm` `task_review` | Record structured `approve` / `changes` review nodes and typed `approves` / `requests_changes` edges under single-owner `plugins/tasks`. |
| `task_link` | `TwoWay` | `goal_upsert` `add_steps`/`remove_steps`, `edge_put` | Atomic CAS reparent/ungroup (`pin_parent`), `depends_on`, `derived_from`, `relates_to`. |
| `task_decide` | `TwoWay` | — | Structured task decision request/response (converging onto `waiting:<target>` per Axiom 4). |
| `task_organize` | `TwoWay` | — | Dry-run/run clustering or `accept`/`dismiss` a `task_proposal`. |
| `task_readiness` | `Read` | `node_readiness` | Compute own + inherited ancestor `BlockingDep` readiness and `unblocks_count`. |
| `task_migrate` | `TwoWay` | — | Idempotent, resumable legacy `task`/`goal` migration (`dry_run` supported; also `tasks/migrate` RPC). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

Every tool lives under the single canonical `[plugins.tasks]` TOML namespace and
accepts optional `store` alias for multi-Store agents such as `cos`.
`plugins/tasks` is the sole owner of the entire `task_*` tool surface (including
`task_review`), while `ReviewGate` in `plugins/swarm` consumes typed `review`,
`approves`, and `requests_changes` records as an optional `O(1)` quorum gate.
`WaitTarget` and `set_waiting_on` (alongside `set_working_on` and optional
`waiting_on` on `store_reply`) live solely in `plugins/swarm` because
`waiting:<target>` coordinates principals across any `Store` node, keeping zero
`"waiting:"` strings in `plugins/tasks`.

### 9.2 Optional Vim-Style Cooperation

No peer plugin is required at compile time or runtime; cooperation uses `Store`
hooks, `Func` naming, and passive events (`task.created`, `task.updated`,
`task.unblocked`, `task.done`, `task.reopened`, `task.grouped`,
`task.proposal_created`, plus `swarm`-emitted `wait.opened` and `wait.resolved`)
— never shared raw `"waiting:"` tag strings across sibling plugins:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Peer | Integration Seam | Behavior When Absent |
|---|---|---|
| `plugins/swarm` | Sole owner, reader, writer, and `store.commit.before` validator of `waiting:*` via typed `WaitTarget` (`owns_tags = ["waiting:"]` and `lifecycle_emits = ["wait.opened", "wait.resolved", "task_dispatch.dag_reconcile"]` in `plugins/swarm/plugin.toml`). Exposes `set_waiting_on` (plus optional `waiting_on` on `store_reply` and pre-extraction `task_create`, `task_update`, and `goal_upsert`) and an optional wait-query hook, pairs tag flips with `wait.opened` / `wait.resolved`, observes terminal close transitions and `services` request/resolve events to attach/clear waits, toggles review waits (`in_review` sets `waiting:agent:<reviewer>` / `waiting:role:reviewer`; `task_review` clears that reviewer's wait and sets `waiting:agent:<owner>` on `changes`), and registers the optional non-tool `pulse.collect.waiting` pull `Func`. `TaskDispatcher` dispatches **only** ready **leaf** tasks (0 `subtask_of` children) matching any configured `[swarm.dispatch]` selector (`channel`/`channels` and typed `namespace:value` tags such as `exec:swarm`), excluding PM-owned tasks, `status:needs_decision`, `manual`, `parked`, `circuit-open`, active human-wait (`waiting:human:*` / `waiting:role:{human,owner,admin}`), and `superseded` — keeping freeform tags inert for search and filtering (hold non-dispatched shared-Store tasks with `manual` or an explicit `[swarm.dispatch]` selector). `ReviewGate` skips containers (checking `subtask_of` edges directly) and keeps `approves`/`requests_changes`. `WakeRouter` consumes `task.unblocked`, `wait.opened` (excluding `external:*`), and `wait.resolved` (suppressing self-wakes). | Solo users and `cos` use `tasks` directly with zero actors, pools, review gates, or wait tags; projected `waiting_on` / `descendant_waiting` are empty, `waiting_on_me` contributes `0` waits, and `task_update(waiting_on=...)` / `task_list(waiting=...)` return an explicit unavailable error instead of touching raw `waiting:*` strings. |
| `plugins/services` | Zero dependency on `swarm` and zero `"waiting:"` strings. Emits `input.requested` / `input.responded`, `tool_access.requested` / `tool_access.resolved`, `elevation.{requested,approved,dropped,expired,consumed}` (with `inbox_node_id`, plus owner `handles` on pending open), `review.{requested,responded}`, `digest.{created,acknowledged}`, and `task.reviewed`; `plugins/swarm` observes those commit events (plus terminal request transitions) to attach/clear `waiting:human:<id>` and emit paired `wait.opened` / `wait.resolved`, with redundant `src/inbox.rs` wait-tag helpers removed. | Tasks and `swarm` wait queries run normally with zero `get_input` or approval request nodes (and standalone `services` works without `swarm`). |
| `plugins/flywheel` | Owns `flywheel.dashboard` (`Project Health` suites/ratchets and `Sources & Executors`, lazily mounted inside the optional `Tasks -> Health` tab via `WidgetRegistry` with zero cross-plugin TypeScript imports) and the `nav = "none"` legacy `/?view=flywheel` route ([`workbench.md`](workbench.md) §7 `[[ui.pages]]`, redirecting to `/?view=tasks&tab=health`, or `tab=pipeline` / `task=<id>`, when `Tasks` is enabled), plus backend signal/triage/autofix automation and `MergeTrain` / `PromoteTrain` execution surfaced into `Tasks -> Pipeline` via `ui/src/tasks_pipeline.rs` when enabled. On the `Store`, `LandingGate`, `WorkspaceCleaner`, and `ChannelPopulator` match `task` (and legacy `goal` during cutover); `LandingGate` skips container rollups **only** when the node has live `subtask_of` children **and** carries no `pending_change`/`pending_cl` of its own (closing child-attachment bypasses). `MergeTrainCoordinator` / `PromoteTrain` maintain decoupled `flywheel.merge_train.state` & `flywheel.promote_train.state` snapshots, increment `peel_count` alongside `conflict_files` on conflict peels, and emit `flywheel.batch.{assembled,peeled,verified,submitted,promoted}` + `task.promoted`; `ShiftLeftSubscriber` feeds recurring-defect triage bindings. `ChannelPopulator` writes execution threads to `activity_thread_id` (`imp::flywheel`). `CleanupReq` accepts `task_id`. | The optional `Health` tab, legacy `/?view=flywheel` route, and `/flywheel` command omit cleanly with zero stubs (and `tab=health` falls back via `replace` to `default_tab`, clearing `focus`, `executor`, `source`, `section`); tasks close directly to `done` without landing/dev-gate checks or workspace cleanup; and `Tasks` (`Pipeline \| Explore` + list-detail drawer) runs at full fidelity with `merge_train: null`, empty peer `triage_items`, a `0px` empty `Needs You` strip, live task stages/items/dwell, swarm `Breaker`/`Workers` telemetry, and calm unconfigured `Submit`/`Promote` lanes (honest "—", never fake `0`s; train POSTs return `409 train_unconfigured`). |
| Optional `pulse` consumer | Zero `"waiting:"` strings in any `pulse` consumer or `tasks` (the unmounted `plugins/pulse` crate is currently absent from the workspace). `plugins/tasks` registers `pulse.collect.tasks` (pull, `door = "read"`, returning stale active tasks — consulting `swarm`'s optional wait hook to skip normal external waits when loaded — and pending proposals with stable `dedup_key`s) and emits `pulse.signal` (`digest` for stalls/proposals). `plugins/swarm` registers `pulse.collect.waiting` (non-tool pull `Func`, `on = []`, `door = "read"`, returning open `waiting:human:<id>` waits — or an explicit non-external `config.target` — via `WaitTarget` with `urgent` for P0 human waits and `digest` otherwise, skipping `waiting:external:*` and terminal nodes). | `pulse.collect.*` stays idle with zero dangling contract edges and `pulse.signal` is a safe no-op; optional `task_freshness` emits bounded `trace.task_nudge` on `cron.tick`. |
| `plugins/feedback` | Zero `"waiting:"` strings (matching `plugins/knowledge`). `feedback_promote` creates a leaf `task` with `derived_from -> node:<feedback_id>` (retaining `promotes`/`addresses` and `promoted_task_id` alias during cutover). Agents may attach `waiting:<target>` to feedback nodes via `swarm`'s `set_waiting_on`, and `swarm` auto-clears leftover `waiting:*` on terminal `closed`/`archived`/`cancelled` status. | Feedback promotion simply does not run. |
| `cos` & custom `AgentTypeId`s | Zero hardcoded `"lead"`/`"worker"`/`"reviewer"` checks in `plugins/tasks` (aligning with `specs/agent-types.md`). `cos` keeps private tasks in its isolated `cos` Store and reads/coordinates shared tasks in `main` via `store`, overriding `[plugins.tasks.badge]` in its own stack layer. | Standard single-Store defaults apply. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**Decoupled UI & snapshot extension seams (optional `Health` widget, peer
`triage_items` / `tasks.attention`, and `merge_train` summary):**
`plugins/tasks` integrates with optional peers with zero
`plugins/tasks -> plugins/flywheel` crate dependency, zero cross-plugin
`plugins/<a>/ui -> plugins/<b>/ui` imports, and zero hidden peer tag, body, or
state-key reads inside `plugins/tasks`. When `plugins/flywheel` is enabled, it
registers `flywheel.dashboard` (`slot: "view"`, owning `Project Health`
suites/ratchets and `Sources & Executors` via `/api/flywheel/*` and
`/api/flywheel/health*`, with `nav = "none"` and legacy `/?view=flywheel`
redirecting to `/?view=tasks&tab=health` when `Tasks` is enabled; its duplicate
in-dashboard `Needs You` queue and `Auto-Fixing` list are removed), which
`plugins/tasks/ui` lazily mounts inside the optional `Health` tab via
`@imp/core`'s `WidgetRegistry` (`ui/core/widgets.ts`,
`createTasksHealthController` in `plugins/tasks/ui/tasks_model.ts`). Alongside
`Health`, `ui/src` optionally supplies: (1) peer `triage_items` on
`GET /api/tasks` (folded into `needs_you_counts.triage` on
`GET /api/tasks/summary`, gated on `flywheel_active && include_peers` in
`ui/src/api_tasks_view.rs` via `read_pending_triage_items` — currently no
separate `tasks.attention` widget slot is registered in `plugins/flywheel/ui`)
for `Pipeline -> Needs You -> Triage` (external issues, PRs, health findings,
and `shift_left` proposals with inline `Accept` / `Reject` / `Defer` via
`/api/flywheel/triage/<id>`, collapsed under the compact peer-triage toggle
unless filtered by `needs_you` or `reason:triage`, and filtered against
`area:*`/`channel:*`/`tag:*`/`waiting:me` `scope` in `filterNeedsYou`) and (2)
the optional `merge_train` batch summary field on `GET /api/tasks/summary` (plus
capability-gated `Submit` / `Promote` lane telemetry on
`GET /api/tasks/pipeline`) assembled in `ui/src` from cached train state without
coupling `plugins/tasks` to `plugins/flywheel`.
When `plugins/flywheel` is absent or disabled, the `Health` tab and legacy
`/?view=flywheel` route omit completely (`tab=health` falls back via `replace`
to `default_tab`, clearing `focus`, `executor`, `source`, and `section`), peer
`triage_items` stays empty, `merge_train` is `null`, and `Pipeline` (with `0px`
empty `Needs You` strip and calm unconfigured `Submit`/`Promote` lanes),
`Explore`, and the list-detail drawer operate unchanged.

### 9.3 Idempotent Live-Store Migration & Cutover

Cutover runs in three rollback-safe stages: **(1) dual-read + shims** (all
consumers accept `goal` or `task`; `task_create`, `task_update`, `goal_upsert`,
and `node_readiness` delegate to `impromptu_tasks`; `task` writes also keep the
`task` tag temporarily for in-flight workers), **(2) `task_migrate`**, and **(3)
shim removal** after one clean release cycle.

`task_migrate` runs per-node CAS commits (`Precondition::NodeVersion`), iterates
via `StoreRead::NodeTagEntries` (`before_ts`/`before_id` cursor, up to `5000`
entries per batch; never stopping at `StoreRead::Nodes`'s `500` clamp), records
progress in `tasks:migration_v1` (`tags: ["state"]`), and makes **zero** writes
on re-run:

1.  **Seed `tasks:seq`:** Set
    `max_seq = max(existing task-<N>, swarm:task_seq.max_seq)` so new `task-<N>`
    IDs never share a number with an existing `task-<N>`.
2.  **Convert legacy `task` / `goal` nodes in place (preserve IDs):** Ensure tag
    `task`; keep valid `TaskStatus` values, `body` fields, peer-owned tags
    (including open `waiting:*` tags on non-terminal nodes; when `swarm` is
    registered, `swarm` clears any stale `waiting:*` on already-`done` nodes via
    `set_waiting_on` with `wait.resolved`, `reason: "closed"`), and
    `assigned_to` / `review_by` / `approves` / `requests_changes` / `working_on`
    / `derived_from` / `promotes` / `addresses` edges. If `body.thread_id`
    points into `imp::flywheel` (or a `[task] ` audit root), move it to
    `body.activity_thread_id` and set `body.discussion_thread_id` from
    `origin_thread_id` (else `null`). Do **not** guess `derived_from` from prose
    by default (an explicit `--backfill-prose-origins` dry-run/opt-in may link
    only verified existing `message` node IDs).
3.  **Handle `goal-auto-*` / `goal-autoh-*` wrappers** (identified by ID prefix
    and `body.origin_task_id`):
    -   *0 live `step_of` children:* archive (`status:archived`,
        `resolution = "orphan_wrapper"`, `superseded`); `swarm` observes the
        terminal transition and strips any leftover `waiting:*` tags.
    -   *1 live `step_of` child matching `origin_task_id`:* merge any
        non-duplicate caller tags, non-truncated `summary`, and `derived_from` /
        `relates_to` / `depends_on` edges onto the surviving `task-*` node
        (transferring any open waits onto a non-terminal surviving child via
        `swarm`'s optional wait hook / `set_waiting_on` when registered, never
        parsing `"waiting:"` in `plugins/tasks`); remove `step_of`; archive the
        wrapper (never hard-delete; `swarm` strips its `waiting:*` tags) with
        `superseded`, `resolution = "superseded"`, and
        `<wrapper> --superseded_by--> node:<task_id>`.
    -   *`>= 2` live `step_of` children (multi-step arc):* **keep and promote**
        the wrapper as a real container `task` preserving its ID, converting all
        `step_of` edges to `subtask_of`, and computing `body.rollup`.
4.  **Convert manual `goal` nodes:** Map `waiting_on_human ->` computed rollup
    (if it has children) or `blocked` (`blocked_kind = "owner"`, tagged
    `manual`, `blocked_reason` seeded from `summary`/`title` if absent, if
    childless). When the resulting status is non-terminal and `swarm` is
    registered, invoke `swarm`'s `set_waiting_on` (never formatting a raw
    `"waiting:"` string in `plugins/tasks`) to add `human:<id>` for the
    owning/configured human principal (default `human:owner`) only when no human
    wait is already open; if `swarm` is absent, record the deferred wait in
    `tasks:migration_v1` while keeping `blocked_kind = "owner"`. Map
    `shipped -> done` and `archived -> archived` (`swarm` strips any leftover
    `waiting:*` tags with `wait.resolved`, `reason: "closed"`), and `active ->`
    computed rollup (if it has children) or `todo` tagged `manual` (if
    childless).
5.  **Normalize typed edges:** Using `impromptu_store::backfill_typed_edges`
    (`EdgeBackfillRule`) for same-direction aliases (`step_of` and task-to-task
    `child_of` -> `subtask_of`, enforcing single parent by keeping the
    earliest/pinned parent as `subtask_of` and converting extras to `relates_to`
    with a migration report entry — zero lost links) plus CAS reversal for
    `A --blocks--> node:B` -> `B --depends_on--> node:A`. Reject/report any
    pre-existing cycle into `tasks:migration_v1.conflicts` without dropping
    data.
6.  **Recompute rollups & `tasks:dag_epoch`:** Compute `body.rollup` bottom-up
    for every container (closing all stale active multi-step tasks whose
    children are already `done`) and initialize `tasks:dag_epoch`.

## 10. Sequenced Rollout (`M1` -> `M3`) & Edge Cases

### 10.1 Single-Change Implementation Slices

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Slice | Scope (Primary Paths) | Verification Gate |
|---|---|---|
| **M1.1** Provenance | `derived_from` edge (`isolated_edge_kinds`), `origin_message_id`/`origin_thread_id`/`add_origins` on `task_*` & `goal_upsert`, `O(page_size)` `derived_tasks` in `ui/src/api_feed.rs`, live message chip + Chat `Working` filter hook in `plugins/swarm/ui/`. | Rust + TS tests for `1:0`, `0:1`, `1:1`, `1:N`, `N:1`, deleted origin, no raw `msg-*` chips, no spurious pub/sub wake; live `443x862` & `1440x900` capture; `doctor.sh --strict` & `pre_push_audit.sh --fast`. |
| **M1.1b** Unified `waiting:<target>` | Sole-owner `WaitTarget` + `store.commit.before` validator + `set_waiting_on` + paired `wait.opened`/`wait.resolved` + optional `waiting_on` on `store_reply`/`task_*`/`goal_upsert` + review and terminal-close auto-clear + event-driven `services` observer + `pulse.collect.waiting` in `plugins/swarm`; retire redundant `src/inbox.rs` helpers in `plugins/services` with zero `"waiting:"` strings outside `plugins/swarm` (`plugins/store` untouched); typed `WaitTarget` `waiting_on` projections in `ui/src` (`/api/feed`, `/api/inbox`, `/api/threads/*`, `/api/tasks*`) and follow-on Chat `Waiting on me` toggle, `waiting:me`/`waiting:@<agent>` filter, provenance rollup, and one-tap clear in `plugins/swarm/ui/`. | Rust + TS tests for `WaitTarget` and commit-time rejection of malformed `waiting:*` (incl. RPC/UI/OOP), multi-target CAS idempotency, `wait.opened`/`wait.resolved` wakes (`external:*` and self-wake suppression), review/terminal auto-clear, event-driven `services` `get_input`/approval/elevation lifecycle (incl. fast resolve & standalone `services` without `swarm`), zero raw `"waiting:"` parsing outside `plugins/swarm`, restart durability, and deduplicated Chat provenance rollup; `doctor.sh --strict` & `pre_push_audit.sh --fast`. |
| **M1.2** `plugins/tasks` core | New `plugins/tasks/` (`Tasks`, 7-variant `TaskStatus`, `tasks:seq`, `tasks:dag_epoch`, fail-closed `task_dag`, batched domain rollup, `task_*` tools incl. `task_update(waiting_on=...)` delegating to `swarm`'s optional `set_waiting_on` hook, `[plugins.tasks]` + `waiting_on_me` badge evaluator, `plugin.toml`, `impromptu-tasks`), plus `OSS_BUILTIN_PLUGIN_NAMES` and `BuiltinEntry` registration in `imp/src/builtins.rs`. | Unit/integration tests (memory + SQLite + OOP parity): cycles, cross-axis deadlocks, concurrent `dag_epoch` CAS race, depth-8 single-commit rollup, reopen, last-child removal, `waiting:*` orthogonality & explicit error on `waiting_on` without `swarm`, badge presets & no double-count, zero `"waiting:"` strings, zero `swarm`/`flywheel` deps. |
| **M1.3** Migration & dual-read | `task_migrate` + `tasks/migrate` RPC; delegating `task_*`/`goal_upsert`/`node_readiness` shims & disable `GoalSync` auto-wrappers in `plugins/swarm`; leaf-only + selector dispatch in `TaskDispatcher`; leaf-only `ReviewGate`; dual-read in `plugins/flywheel` & `plugins/feedback`. | Snapshot migration tests (0/1/`>=2`-child `goal-auto-*`, `goal-autoh-*`, `waiting_on_human` via `set_waiting_on` + `swarm` terminal `waiting:*` cleanup + deferred record without `swarm`, multi-parent `step_of`, `blocks`, `> 500` nodes, 2nd-run 0-diff idempotency, live concurrent update CAS retry, dummy-child `LandingGate` bypass veto). |
| **M1.4** API & `pulse` | `ui/src/api_tasks.rs` (`/api/tasks*`, typed `waiting_on` & `descendant_waiting` via `impromptu_swarm`'s `WaitTarget`, `waiting` filter, `PATCH` `waiting_on`, cursor pagination, `client_op_id`, `store_id`), `pulse.collect.tasks` + `pulse.signal` in `plugins/tasks`. | API integration tests (multi-store, pagination, `waiting_on` patch, deduplicated `services` approval/`get_input` and provenance rollup, zero raw `"waiting:"` parsing in `ui/src`) and `pulse` pull/push tests (incl. `pulse.collect.waiting` and external-wait stall skip, with and without `Pulse`/`Swarm` installed). |
| **M2.1** Nav tab & badge | `ChromeIndicator.count` + `buildNavSlot` badge (`topbar.ts`, `bottombar.ts`), `badge.css` solid `warn` fix, `target` in `icon.ts`, `WorkbenchView::Tasks` (`[[ui.pages]]` `order = 30`, keeping standalone `flywheel` at `order = 35` when `plugins/flywheel` is loaded), `default.layout.json` (`tasks` split, `maxKeepAlive: 6`, `task` param), `order` `30/35/40/50` across `tasks`/`flywheel`/`swarm`/`models`, `hasDetailRoute`/`goBack`, eager badge in `plugins/tasks/ui/index.ts`. | Unit + live headless captures at `375x812`, `443x862`, `768x1024`, and `1440x900` with `Chat`, `Tasks`, and `Agents` all at `99+` and at `0` (with and without `plugins/flywheel` loaded), `Back` enabled/disabled, safe-area insets, `>= 44px` tap targets, 0 overflow, gzip budgets green. |
| **M2.2** `Global`, `Explore`, list-detail drawer & keyboard | Replace legacy `attention \| global` board (`0 LOC` in `core/` and `imp/`) with strictly two-tab `Global \| Explore` (keeping `Pipeline` & `Project Health` in standalone `/?view=flywheel`): `Global` (default: 4 typed `Needs You` buckets `decision \| review \| triage \| stalled` with 1-line ask, blast radius `unblocks N tasks`, inline `Decide` / `Approve` / `Accept` / `Reject` / `Defer`, optional `tasks.attention` peer triage, strict autonomous-handoff noise rule, and empty "Nothing needs you — N running, M in merge train" strip; collapsible `Blocked / Stalled`, `In Progress` with owner + live `active_form` + age, `In Review` with reviewer + round, `Approved -> Merge Train` collapsed into expandable `batch:<id> · K <phase>` pill with graceful non-flywheel fallback, compact `Todo`, and collapsed `Done` "N landed (30m) · M (24h) — expand"; legacy `tab=attention` and unknown `tab` values incl. `tab=pipeline` -> `tab=global`), `Explore` (active-by-default Goal/Epic/Thread workstream cards with `k/N done` progress bar, active agents, critical-path blocker badge, show-completed toggle, expandable inline dependency chain/mini-DAG over typed `depends_on`/`blocks` and `subtask_of`/`child_of` edges, and `Area / Plugin`, `Attention Reason`, `Owner / Role` facets), list-detail right drawer (`tasks.detail`: quick actions, thread, change/diff card, typed edges, preserved scroll/filter state), `PageSearchSource` for `<imp-omnibox mode="search">`, `1`/`2`, `j`/`k`, `Enter`, `/`, `Escape` keyboard navigation (no key `3`, no `/api/tasks/pipeline`, and standalone `/?view=flywheel` untouched), and `/api/tasks` + `/api/tasks/summary` + `[plugins.tasks.sla]` projections (plus `peel_count` stamping on conflict peel). | Rust + TS tests for all 4 `attention_reason` buckets, autonomous worker/reviewer/merge-train exclusion + stall promotion, empty `Needs You` strip, `Merge Train` batch pill + non-flywheel fallback, `Done` 30m/24h counter + cursor expand, workstream grouping + mini-DAG + facets + show-completed, unknown/`attention`/`pipeline` tab -> `tab=global` normalization, standalone `/?view=flywheel` untouched & omitted cleanly when `flywheel` absent, drawer scroll/filter preservation, `1`/`2`/`j`/`k`/`Enter`/`/`/`Escape` (no `3`, incl. editable/IME guard), zero raw `"waiting:"` outside `swarm`, zero `tasks -> flywheel` coupling + live `375x812`, `443x862`, `1440x900` captures (0 overflow); `doctor.sh --strict` & `pre_push_audit.sh --fast`. |
| **M2.3** `tasks.detail` chat parity & omnibox polish | Shared `discussion_thread_id` parity with Chat, lazy `0:1` thread creation, `1:N` scoping + `Show full thread`, `WorkbenchOmniboxTarget` `task`, `tasks.omnibox` (`?`), `/tasks` & `/task`, and Chat provenance chip deep-link into the `Tasks` right drawer (`/?view=tasks&task=<id>`). | Unit + live E2E checks: bidirectional Chat <-> drawer replies, inline `Decide`/`Approve` clearing `waiting:human:<id>` in both views, `0:1` creates no post until first send, mobile non-autofocus, `Back` unwinds `task -> focus -> root`. |
| **M3.1** Self-organizing DAG | `task_organize`, deterministic signals, `task_proposal` nodes, `parent_lock` & `grouping_exclusions`, 1-tap `Ungroup`/`Rename` & proposal `Accept`/`Dismiss` (ship `propose_only` verification, enable `hybrid`). | Tests: `min_cluster_size = 3`, threshold bands, zero silent heuristic `depends_on`, sticky human ungroup/reparent across repeated sweeps, dismissed proposal never returns, `max_open_proposals` cap. |
| **M3.2** Audit-noise cutover | Switch remaining lifecycle audit records off `MESSAGE_TAG` onto `StoreEvent` + `task_activity`; remove `wake_router.rs` `[task] `/`[task] ` prefix filter. | Tests confirming zero audit/worker chatter leaks into `GET /api/feed` human channels or `is_chat_message_node`, while `Activity` trail retains full history. |
| **M3.3** Shim retirement | Drop `task` compat tag dual-write, `task_create`/`task_update`/`goal_upsert` shims, `goal_sync.rs`, `task_dag.rs`, and `blocks`/`step_of` writes; update `specs/tasks.md` to `landed`. | Full workspace tests, `doctor.sh --strict`, `pre_push_audit.sh --fast`, and clean live rollback/upgrade check. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**M3 cutover status note:** Canonical CRUD/DAG ownership and `M3.3` shim
retirement are complete: `plugins/tasks` (`impromptu_tasks`) is the sole owner
of `task_*` CRUD/review tools (`expose_task_crud = true` by default, `[ui]`
enabled, and `x-section` manifest contracts declared on `tasks`, `task_dag`,
`task_organize`, and `task_freshness`) and `TaskDag`, with zero `swarm` or
`flywheel` dependencies and zero raw `"waiting:"` strings in
`plugins/tasks/src/`. `review_task_in_store` emits `task.reviewed`, and
`plugins/swarm` (`src/waiting.rs`) solely reconciles `waiting:*`, `attention:*`,
`awaits` edges, and `wait.{opened,resolved}` events (with `ui/src/api_inbox.rs`
clearing the responding human's wait via `set_waiting_on_typed` when `Swarm`
after-commit hooks are absent). Legacy `plugins/swarm` `goal_sync`,
`goal_upsert`, duplicate `task_create`/`task_update`/`TaskDag`/`task_dag`/
`TaskStatus`/`detect_dependency_cycle`/defect-rollup definitions, and
`goal_pm.rs` (`goal_pm_test.rs`) are deleted; scoped PM shepherding lives in
`plugins/swarm/src/task_shepherd.rs` (`tests/task_shepherd_test.rs`), preserving
legacy `goal`/`step_of`/`blocks` read-compatibility and persisted
`binding = "goal_shepherd"` / `goal.pm_receipt` wire names. The `M3.2`
audit-noise cutover (removing the `wake_router.rs` `[task] ` / `[goal] ` prefix
filter) remains tracked separately before flipping this spec's overall status to
`landed`.

### 10.2 Key Edge Cases

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Edge Case | Required Behavior |
|---|---|
| `> 500` total tasks (`StoreRead::Nodes` clamp) | Active/badge queries pass `exclude_tags: ["status:done", "status:archived", "superseded"]` and use `StoreRead::NodeTagEntries` (up to `5000` per batch with `before_ts`/`before_id` cursor); `/api/tasks/summary` reports `truncated: true` if a cap is ever hit, and `task_migrate` scans all pages. |
| Deep rollup vs. `DEFAULT_MAX_COMMIT_DEPTH = 16` | `MAX_TASK_DEPTH = 8` plus single batched `StoreAfterCommit` for the entire changed ancestor chain (`+1` depth). |
| Concurrent `A -> B` and `B -> A` on distributed Store | Both commits CAS-bump `tasks:dag_epoch`; the loser fails `PreconditionFailed`, retries, and is vetoed for a cycle. |
| Dummy child attached to bypass `LandingGate` | `LandingGate` checks live `subtask_of` edges (not just `task:container`) and still gates any node carrying its own `pending_change`/`pending_cl`. |
| `waiting:human:<id>` child alongside `in_progress` sibling | Parent rolls up to `in_progress` (`rollup.live = true`, `active_leaves >= 1`) and projected `descendant_waiting` reports `1` for that `WaitTarget` without copying the tag onto the parent; badge counts only the child (`1`, not `2`). |
| `depends_on` finishes while dependent carries `waiting:*` or `parked` | `task_dag` never reads or clears `waiting:*` tags; only `blocked_kind == "dependency"` without `parked`/`circuit-open` auto-moves to `todo` (retaining open `waiting:*`, so `TaskDispatcher` still skips `waiting:human:*`/`waiting:external:*`), while `blocked_kind == "owner"` and `parked` stay `blocked`. |
| Message and linked task both carry `waiting:human:<id>` (or `N:1` origins) | Provenance rollup collapses a task-scoped message (`body.node_id == task.id` or `derived_from`) and its task into one `(task.id, target)` entry; `N:1` origins count the task once; Chat renders one row per thread; resolving clears both paired tags via `swarm`. |
| Multi-target `waiting:*` fan-out, idempotency & terminal close | Re-adding an active `waiting:<target>` is a no-op (no duplicate `wait.opened`); clearing one target keeps sibling `waiting:*` tags; moving to `done`/`archived`/`closed`/`cancelled` triggers `swarm` to strip all leftover `waiting:*` tags and emit `wait.resolved` (`reason: "closed"`) only for targets that were open. |
| `waiting:external:<label>`, self-clear & commit-time validation | `waiting:external:*` never wakes or spawns an agent; clearing one's own wait suppresses self-wake loops; `swarm`'s `store.commit.before` guard rejects malformed `waiting:*` tags from any caller (RPC/UI/OOP); `set_waiting_on` never mutates non-`waiting:*` or `wl:*` tags. |
| Fast `services` resolve/replay or `swarm` absent | If an input, tool-access, or elevation request resolves/cancels/expires immediately (or is already terminal on replay), `swarm`'s idempotent observer leaves `waiting:human:<id>` strictly cleared and emits `wait.resolved` only if open. Without `swarm`, `services` and `tasks` run with zero `"waiting:"` strings and `task_update(waiting_on=...)` fails explicitly instead of writing raw tags. |
| Soft-deleted origin message or prerequisite | Deleted origin renders a calm `Origin message deleted` stub without breaking Task Detail. Missing/deleted/archived prerequisite stays surfaced in `task_readiness` and blocks start until explicitly unlinked. |
| `goal-auto-*` with `>= 2` children | Promoted to a real container `task` (never collapsed onto one child), preserving its ID and all children. |
| Badge flips `0 -> 1` or `1 -> 0` while viewing `Tasks` | Badge pill (and `Pipeline`'s pinned `Needs You` strip, omitting cleanly at `0px` when empty) updates immediately; active `Pipeline` / `Explore` / `Health` tab stays latched until the user switches or navigates fresh. |
| Autonomous agent/reviewer/merge-train wait vs. `Needs You` noise rule | Tasks carrying only `waiting:agent:*` or `waiting:role:{worker,reviewer,merge-train}` (or sitting in `MergeTrain`/`PromoteTrain`) stay in their lifecycle stage with `attention_reason = null` and `0` badge impact; they promote to `Needs You -> Stalled / Failed` (`attention_reason = "stalled"`) only after crossing retry-cap, `peel_threshold`, or `[plugins.tasks.sla]` stage idle SLA. |
| Task in both `Needs You` and a lifecycle stage (or matching `> 1` bucket) | Precedence `decision > review > triage > stalled` assigns at most one bucket; when unfiltered, rendered once in `Needs You` with its explicit `TaskStatus` badge while its stage header keeps the true total (`· K in Needs You`) matching `/api/tasks/summary`; filtering to a single `status` or `filter=stage:*` lists every matching task in its stage. |
| `approved` leaf inside a partially done container or multi-task batch | Parent rolls up to `in_progress` (§3.5 rule 7), yet `Pipeline` counts the leaf in the `Approved` stage chevron and `Submit` lane batch history (`focus=batch:<id>` / `lane:train`, degrading cleanly to an unconfigured `Submit` lane when `flywheel` is absent) and `Explore`'s workstream progress bar keeps `approved` distinct. |
| Inline `Defer` snooze vs. fresh escalation | Setting `deferred_until_ms > now_ms` suppresses the item from `Needs You` and `needs_you` badge until `now_ms >= deferred_until_ms` or a strictly newer `wait.opened`, `review.requested`, `circuit-open`, or conflict peel arrives. |
| Legacy `tab=global` / `tab=attention` / `tab=auto`, unknown `tab`, `tab=health`, or `/?view=flywheel` link | In `Tasks`, legacy `tab=global`, `tab=attention`, `tab=auto`, and any unknown `tab` normalize via `replace` to `/?view=tasks&tab=pipeline` preserving `task`, `store_id`, `focus`, `scope`, `status`, `filter`, and `q` (no extra history entry, so `Back` never loops); `tab=pipeline` and `tab=explore` open directly, and `tab=health` opens the optional `Health` tab when `plugins/flywheel` is enabled (otherwise falling back via `replace` to `default_tab` and clearing `focus`, `executor`, `source`, and `section`). Legacy `/?view=flywheel` and `/flywheel` (`nav = "none"`) redirect via `replace` to `/?view=tasks&tab=health` (or `tab=pipeline` / `task=<id>` for legacy pipeline and `task:` targets) when `plugins/flywheel` and `Tasks` are enabled, and omit cleanly when `plugins/flywheel` is absent ([`workbench.md`](workbench.md) §7.3). |
| Remembered per-view filter matches `0` tasks on return | Restores the saved filter and active topbar `filter` indicator via `replace` and renders a calm filtered-empty `<imp-state-card>` with one-tap `Clear filter` (never looking like lost data); explicit clear or sign-out wipes the saved entry. |
| `Explore` typed-edge aliases, missing `focus`, or cross-workstream blocker | Dual-reads `subtask_of`/`child_of` (and cutover `step_of`) plus `depends_on` and inverted `blocks` without duplicating tasks across workstreams; cross-workstream blockers appear in the critical-path badge and as clickable `↗` stub pills; missing/deleted `focus` shows a calm state with 1-tap return to root. |
| Drawer open + keyboard `1`/`2`/`j`/`k`/`Enter`/`/`/`Escape` during text input | Opening/closing `tasks.detail` preserves exact `<imp-scroll>` offset, expanded batches/workstreams, and facets; single-key shortcuts (`1`/`2` for `Pipeline`/`Explore`, `j`/`k`, `/`, leaving `3` unbound) are suppressed whenever focus is editable, IME is composing, modifiers are held, or a modal/search overlay is open. |
| `plugins/flywheel` absent, disabled, or out of scope | The optional `Health` tab, legacy `/?view=flywheel` route, and `/flywheel` command omit completely with zero nav icon, mounted dashboard pane, or `/api/flywheel/*` errors (and `tab=health` falls back via `replace` to `default_tab`, clearing `focus`, `executor`, `source`, and `section`); `Tasks` (`Pipeline \| Explore` + list-detail drawer) operates cleanly with `merge_train: null`, empty peer `triage_items` (and non-matching peer `triage_items` filtered out under `area:*`/`channel:*`/`tag:*`/`waiting:me` `scope` when enabled), a `0px` empty `Needs You` strip, and calm unconfigured `Submit`/`Promote` lanes in `Pipeline`. |
| Personal / `cos` task in shared `main` Store | Freeform `personal` / `cos` tags stay inert for search and filtering; exclude a shared-Store task from `TaskDispatcher` explicitly via `manual` (or another lifecycle hold) or a configured `[swarm.dispatch]` `channel`/`channels` or typed `namespace:value` tag selector. Visible in `Tasks` (`Pipeline \| Explore`), and `area:`/`channel:`/`tag:`-scoped views (e.g. `area:cos` or `channel:cos`) filter out non-matching `flywheel` peer `triage_items`. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

## 11. Open Design Decisions

1.  **`RAIL_BREAKPOINT_PX` (`600` vs. `769`):** Keep `bottombar.ts` at `600`
    (bottom row `< 600px`, vertical rail `>= 600px`, matching current Workbench
    tablet/landscape behavior) or raise to `769` so the bottom bar stays
    horizontal across the full `<= 768px` `nav-stack` range? *Recommended:* keep
    `600` unless tablet dogfooding prefers a bottom bar at `600-768px`; both
    render `Tasks` immediately after `Chat` (and keep standalone `Flywheel` at
    `order = 35` when `plugins/flywheel` is loaded) with `>= 44px` targets on
    `375px`+ viewports.
2.  **`include_proposals` in default `needs_you` badge:** Count pending
    `task_proposal`s (under `triage`) in the default badge (`true`, so ambiguous
    groupings are reviewed promptly) or keep the badge strictly for
    `decision + review + stalled` plus external intake (`false`, showing
    grouping proposals only inside `Pipeline -> Needs You -> Triage`)?
    *Recommended:* `true`, guarded by `max_open_proposals = 10` and easily
    toggled off.
3.  **`default_tab = "auto"` (resolved):** Superseded by
    `default_tab = "pipeline"`. Because typed `Needs You` is pinned at the top
    of `Pipeline` and collapses cleanly to `0px` when empty, opening `Pipeline`
    works identically for every badge preset without ever landing on an empty
    triage screen; legacy `"auto"`, `"attention"`, and `"global"` normalize to
    `"pipeline"`.
4.  **`pending_change` vs. `pending_cl`:** Standardize new `task_update` input
    on vendor-neutral `pending_change` / `submitted_change` with `serde(alias)`
    for `pending_cl` / `submitted_cl` during cutover? *Recommended:* yes,
    keeping `plugins/tasks` VCS-agnostic while staying compatible with
    `LandingGate` and `TaskDispatcher`.
5.  **Manifest-level tag-prefix contracts (`owns_tags` / `reads_tags`):** With
    `plugins/swarm` locked in as sole owner of `waiting:*` via `WaitTarget`,
    should `plugin.toml` and `verifiers/doctor.sh` also declare and audit
    `owns_tags` / `reads_tags` (alongside `emits` / `consumes` and
    `isolated_edge_kinds`) across all shared tag prefixes (`status:*`,
    `channel:*`, `role:*`, `waiting:*`), plus generic plugin-declared
    `mutable_tag_prefixes` for remote OOP stores? *Recommended:* evaluate in a
    separate cross-plugin contract follow-up, keeping `plugins/store`
    domain-free.
6.  **`Explore` workstream grouping (resolved):** Group by Workstream across
    container Goal/Epic tasks, shared `origin_thread_id` (`derived_from`) thread
    clusters, and connected dependency chains with active-by-default filtering,
    inline expandable typed-edge mini-DAGs, and `Area / Plugin`,
    `Attention Reason`, and `Owner / Role` facets (§7.2); revisit optional
    multi-workstream comparison modes only after live use.

## 12. Non-Goals

-   Embedding `Project Health` (suites, ratchets, triaging, and autofixing)
    inside `Tasks` or retiring standalone `/?view=flywheel` (owned by
    `plugins/flywheel`, §6.1 & §7.3).
-   Interactive 2D force-directed graph canvas, Kanban board, Gantt timeline, or
    sprint/OKR ceremony in v1 (future lenses can layer over the same graph).
-   Surfacing routine autonomous agent/reviewer/merge-train handoffs inside
    `Needs You` before they cross a configured stall or failure threshold.
-   Renaming the backend `plugins/flywheel` crate/plugin, merging code-landing
    or merge-train policy into `plugins/tasks`, or adding any
    `plugins/tasks -> plugins/flywheel` dependency or cross-plugin `ui/` import.
-   Multi-parent containment DAGs or rigid fixed-depth `Epic/Project/Task`
    schemas.
-   A separate `plugins/inbox` or `plugins/waiting` crate, per-agent mailbox
    queue, `waiting_on` edge, task-only `needs_decision` status, bespoke
    `task_decide` tool, raw `"waiting:"` tag formatting/parsing outside
    `plugins/swarm`, or any task/`waiting:` domain policy inside
    `plugins/store`.
-   Any edits to `core/` or `imp/` (`0 LOC`), new `Store` ORM tables, or
    mandatory LLM calls inside `plugins/tasks`.
-   Silent heuristic `depends_on` edges or auto-merging duplicate tasks without
    approval.
-   Any runtime edits to `core/`, `imp/`, `plugins/`, `ui/`, or `verifiers/` in
    this spec change.
