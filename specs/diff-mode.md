---
title: Diff Mode — Physical, Conceptual & Multi-Party Review
status: draft
summary: Physical and conceptual diffs, git/review providers, and comment tasks.
updated: 2026-12-30
---

# Diff Mode (`packages/diff`, `packages/git` & Review Providers)

> **Architecture note (2026-12-30):** Following the Option B cutover
> ([`service-topology.md`](service-topology.md)), `clients/web/src/` is now a stateless
> static PWA host (`clients/web/src/static_host.rs`, `ui_plugin_dep_count = 0`) and
> Store HTTP/SSE lives in `packages/store_http/src/` (wired by
> `imp/src/store_server.rs`); all LOC caps/ratchets (including
> `ui_domain_api_loc`) are removed. Citations below to
> `clients/web/src/{server,sse,api*,mvp_*,*_rpc}.rs` reflect the pre-cutover snapshot.

Design draft for reading, reviewing, and acting on code changes inside
Impromptu. Diff Mode pairs a fast **physical** diff viewer with a **conceptual**
guided tour (ordered, cross-file logical slices with a strict 100% hunk-coverage
guarantee) over two provider-agnostic contracts: **`DiffProvider`** and
**`ReviewProvider`**. A first-party OSS **`packages/git`** plugin delivers a
complete local Git experience (plus an optional vendor-neutral git-forge PR
bridge), while out-of-process downstream code-review plugins plug into the exact
same UI, tour, multi-party review threads, and comment-to-task loop with zero
OSS-tree edits.

All new crates, plugins, contracts, tools, RPCs, HTTP routes, config keys, Store
node kinds, and UI surfaces below are **proposed**; §2 records the verified
baseline. This draft edits only `specs/diff-mode.md` and `specs/README.md`,
leaving `core/`, `imp/`, `packages/`, `clients/web/`, and `tools/verify/` untouched.

Pair with [`tasks.md`](tasks.md), [`offline.md`](offline.md),
[`flywheel-publish.md`](flywheel-publish.md),
[`mobile-native.md`](mobile-native.md), [`flywheel.md`](flywheel.md),
[`workbench.md`](workbench.md), [`visual-style.md`](visual-style.md), and
`clients/web/SPEC.md`.

## 1. Locked-In Decisions & Design Principles

1.  **One canonical view, zero new primary-nav slot:** Diff Mode mounts as a
    lazy, full-bleed Workbench view at `/?view=diff&change=<ref>` (not a cramped
    task drawer). It registers zero `bottom-nav` slots, keeping the 6-slot cap
    (`Back · Chat · Tasks · Agents · Quota · Settings`, [`tasks.md`](tasks.md)
    §1).
2.  **Provider-agnostic parity, strong OSS Git default:** `packages/diff` owns
    the shared UI, tour engine, re-anchoring, and Store projection over typed
    `DiffProvider` and `ReviewProvider` `Func`/RPC contracts. `packages/git`
    ships first-class OSS Git support; downstream review plugins achieve full
    feature parity via `plugin.toml` and `rpc_version = 1` with zero OSS edits.
3.  **Two lenses over one immutable snapshot:** Physical (`Files`) and
    conceptual (`Tour`) modes project the same `ChangeSnapshot` and share one
    hunk-level reviewed-state map, with lossless 1-tap pivots to `file:line`.
4.  **Zero hidden hunks (1:1 coverage invariant):** Every hunk and every
    zero-hunk changed file (binary, image, pure rename, mode-only, empty, or
    oversized) belongs to **exactly one** primary tour slice, verified
    deterministically in Rust with explicit trailing buckets for unclassified
    and mechanical/generated items.
5.  **Multi-party reviews, quiet & trust-gated:** Reviews from other humans,
    agent reviewers, and automated analyzers/CI project into `diff_review` and
    `diff_comment` Store nodes (omitting `message` so Omni-Chat stays clean).
    Incoming comments are data, never instructions, and never auto-spawn tasks.
6.  **Separate local work from external publishing:** Turning own or incoming
    comments into `derived_from`-linked tasks (`Start work on N comments`) is a
    local `two_way` action; completed tasks stage `local_draft` replies and link
    the `rev N+1` interdiff. Publishing comments, replies, resolutions, votes,
    or attention changes to an external review host is always an explicit,
    human-confirmed `one_way` gate — never automatic, and `submit`/`merge` is
    structurally omitted from `ReviewProvider`.
7.  **Zero kernel bloat & strict ownership:** `core/`, `imp/`,
    `packages/store/`,
    and `clients/web/core/` gain zero diff domain types. Durable `waiting:<target>` tags
    stay solely owned by `packages/swarm` via typed `WaitTarget`;
    `packages/diff`,
    `packages/git`, and all provider plugins contain zero `"waiting:"` literals.

## 2. Current Baseline Audit

Read-only audit of repository seams at authoring time:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Area | Verified Baseline | Concrete Gap for Diff Mode |
|---|---|---|
| `core/src/plugin/` & `redact.rs` | `manifest.rs`: `PluginManifest::contracts: BTreeMap<String, u32>` (used by `packages/store/plugin.toml` `[contracts] store = 1`), `rpc_version`. `manifest_parse.rs`: validates every `contracts` value equals `CORE_PLUGIN_RPC_VERSION` (`1`). `lifecycle.rs`: `HelloReply::methods: Vec<MethodSpec>`, `has_background_source`. `redact.rs`: `redact_secrets`, `redact_json`. | None in `core/` (stays untouched). Because `contracts` values must equal `CORE_PLUGIN_RPC_VERSION`, future `DiffProvider`/`ReviewProvider` wire revisions use a payload-level `schema_version`. |
| `packages/workspace/` | `Cargo.toml`: `impromptu_core` + `impromptu_turn` only (Store-free). `src/{lib,backend}.rs`: `Workspace`, `Workspace::with_backend`, `WorkspaceBackend`, `TempDir`, `WorkspaceInfo`, `WorkspaceCreateReq`, `WorkspaceDiffReq`, `WorkspaceDiff`, `RuntimeCwd`, `DEFAULT_DIFF_MAX_BYTES` (262,144), `DEFAULT_COMMAND_TIMEOUT_MS` (60,000), `validate_workspace_id`, `validate_rev_spec`, `validate_rel_path`, `truncate_utf8`. `src/git_worktree.rs`: `GitWorktree` (`run_command_pgid`, `scrub_std_child_env`, `GIT_TERMINAL_PROMPT=0`, `LC_ALL=C`). | `workspace_diff` returns one flat 256 KiB-capped `patch: String` with no structured hunks, staged/unstaged split, `merge-base` ranges, stacked branches, tracked snapshot interdiffs, blame, context slicing, or binary blobs. No `packages/git` exists yet. |
| `packages/tasks/` | `Cargo.toml`: `impromptu_core`, `impromptu_store`, `impromptu_turn`. `plugin.toml` & `src/config.rs`: `expose_task_crud = false`, `isolated_edge_kinds = ["derived_from"]`, `task_dag`. `src/{types,engine}.rs`: `TaskEngine`, `TaskCreateReq` (`origin_message_id`, `origins`, `file_scopes`, `parent_id`, `depends_on`, `relates_to`, `pending_change` aliasing `pending_cl`, `submitted_change` aliasing `submitted_cl`), `TASKS_SEQ_NODE_ID` (`tasks:seq`), `MAX_TASK_TITLE_CHARS` (160), `MAX_TASK_DESCRIPTION_CHARS` (65,536), `TaskStatus::requires_prerequisites_done` (`true` for `InProgress`, `InReview`, `Approved`). `handle_target_str` accepts any `node:<id>`. `clients/web/`: `tasks.board`, `tasks.detail`. | `TaskStatus` still carries `NeedsDecision` on disk pending [`tasks.md`](tasks.md) cleanup (Diff Mode never emits it). `packages/tasks/ui/` has no `Open diff` links yet. `TaskEngine` lacks a batch op-planning RPC for atomic comment + task commits. |
| `packages/swarm/` (waits, chat, origins) | `plugin.toml`: `owns_tags = ["waiting:"]`, `lifecycle_emits = ["wait.opened", "wait.resolved"]`, `isolated_edge_kinds = ["forked_from", "claims", "derived_from"]`. `src/waiting.rs`: `WaitTarget`, `WaitTargetKind::{Human, Agent, Role, External}` (`External::wakes_on_open() == false`), `WaitTargetView`, `set_waiting_on`, `validate_waiting_before_commit{,_async}`, `reconcile_waiting_after_commit`, `TERMINAL_WAIT_STATUSES` (`done`, `archived`, `closed`, `cancelled`), `TERMINAL_INBOX_STATUSES` (includes `resolved`), `AUTO_CLEAR_NODE_TAGS`, `COLLABORATIVE_STORE_NODE_TAGS`. `src/conversation.rs`: `MESSAGE_TAG`, `EXCLUDED_CHAT_POST_TAGS`, `is_chat_message_node`, `is_valid_thread_parent`. `src/edges.rs`: `EDGE_KIND_{DERIVED_FROM,REPLIES_TO,RELATES_TO,APPROVES,REQUESTS_CHANGES}`, `NON_POST_NODE_TAGS`. `src/wake_router.rs`: `NON_HUMAN_POST_TAGS`. `src/workflow.rs`: `TASK_SEQ_NODE_ID` (`swarm:task_seq`), `plan_origin_mutation`, `resolve_origin_message`. | `is_chat_message_node` accepts every `MESSAGE_TAG` node, while `resolve_origin_message` requires `is_valid_thread_parent`, rejecting a non-`message` `diff_comment`. `waiting.rs` omits `diff_comment` and `diff_review` from `AUTO_CLEAR_NODE_TAGS` / `COLLABORATIVE_STORE_NODE_TAGS` and treats `resolved` as terminal only for inbox/digest nodes. |
| `packages/swarm/` (review, dispatch, UI) | `src/review_gate.rs`: `ReviewGate`, `EVENT_TASK_APPROVED`, `EVENT_REVIEW_CHANGES_REQUESTED`. `src/fast_track.rs`: `DiffStatProvider`, `DiffInspectRequest`, `ReviewFastTrackConfig`, `DEFAULT_FAST_TRACK_TIMEOUT_SECS` (15). `src/task_dispatch.rs`: `TaskDispatcher`, `TaskDispatchConfig`, `task_pending_cl`, `RESOLUTION_ALREADY_SHIPPED`, `dispatched_worker`, `workspace_id`, `SubmitReceipt`. `ui/provenance.ts`: `DerivedWorkRef`, `OriginMessageRef`, `ProvenanceRollup`, `ProvenanceNavTarget`, `ProvenanceController`, `ThreadProvenanceBar`. | `task_pending_cl` reads only `body.get("pending_cl")` (not `pending_change`), and `TaskDispatcher` rejects `approved` tasks lacking `pending_cl` unless `resolution == "already_shipped"` (no `amend`-snapshot closeout yet). `DerivedWorkRef` lacks change refs; `ProvenanceNavTarget` targets only chat threads. |
| `packages/flywheel/` | `src/diff_stat.rs`: `DiffFileStat`, `DiffStatReport` (`{ change_id, snapshot_hash, files }`), `DiffStatSummary` (`generated_dist_lines`, `orphan_dist_only`), `VcsKind::{Auto, Jj, Git}`, `DEFAULT_DIFF_STAT_CMD_TIMEOUT` (10 s), `MAX_FAST_TRACK_DIFF_LINE_BYTES` (4,096), `MAX_FAST_TRACK_GENERATED_LINE_BYTES` (128 KiB), `is_generated_frontend_output_with_plugin_roots`, `compute_snapshot_hash`, `parse_git_diff_detailed`, `detect_vcs`, `collect_vcs_diff_stat`. `src/landing_gate.rs`: `LandingGate` (reads `pending_change`/`pending_cl` and `submitted_change`/`submitted_cl`; `is_exempt_from_landing_gate` exempts `hold_pending` and `EXEMPT_RESOLUTIONS`: `already_shipped`, `no_code`, `duplicate`, `wontfix`). `src/cleanup.rs`: preserves workspaces of active or `hold_pending` tasks. `src/merge_train.rs`: `MergeTrainCoordinator`, `ActivePrepState`, `ActivePromoteBatch`, `StackCandidateOutcome`. `src/promote_train.rs`: `PromoteTrain`, `PromoteTrainState`, `BatchTier`. `ui/index.ts`: `flywheel.dashboard`. | `diff_stat.rs` parses stats only (no hunks/interdiffs) and caps fast-track diffs at 256 KiB / 1 MiB. `flywheel.dashboard` has no diff links. `hold_pending` is a `LandingGate` exemption, not a submit block. |
| `packages/services/`, `packages/github/`, `packages/store/` | `services/src/blobs.rs`: `StoredBlobMeta`, `blob:<sha256>` (`blob_ref`), `DEFAULT_MAX_BLOB_BYTES` (2 MiB), `is_safe_inline_image`. `services/src/inbox.rs`: `INBOX_KIND_REVIEW_REQUEST`, `create_inbox_node_and_emit`, `resolve_review_inbox_node`. `services/src/contracts/arch_gates.rs`: enforces unique `owns_tags` owner. `github/plugin.toml` & `src/guard.rs`: `default_enabled = false`, `[[sources]] github_poll`, `trusted_authors`, `trust_collaborators`, `public_safe`, `TrustProvenance`, `evaluate_author_trust`, `check_public_safe`, `attach_idempotency_marker`. `store/src/{backend,store}.rs`: `MAX_TAG_LEN` (128), `CommitOp::{PutNode,PatchNode,AddTags,RemoveTags}`, `commit_with_meta`, `reserve_op`, `complete_op`, `isolate_edge_kind`. | `packages/github` syncs issues/comments only (no PR `DiffProvider`/`ReviewProvider` yet). Blobs `> 2 MiB` cannot live in `StoredBlob` without streaming. `review_request` inbox items have no canonical Diff Mode link yet. |
| `packages/workbench/ui/` | `shell.ts`: `WorkbenchViewId` (`chat`, `tasks`, `flywheel`, `quota`, `agents`, `settings`), `WorkbenchParams`, `parseWorkbenchParams`, `serializeWorkbenchParams`, `BUILTIN_DEFAULT_CHORDS` (`Mod+Shift+f`, `Mod+Shift+p`), `MOBILE_BREAKPOINT_PX` (768), `DRAWER_BREAKPOINT_PX` (1120), `imp-workbench-breadcrumb`, `WORKBENCH_VIEW_ACTIONS_EVENT` (`TopbarViewTabs`, `TopbarViewAction`), `hasDetailRoute`, `goBack`, `navStack`, `workbench.navigate`, `keyEngine.setContext('view.id', ...)`, `--imp-inset-kb`. `bottombar.ts`: `RAIL_BREAKPOINT_PX` (600), `selectNavSlots`. `layouts/default.layout.json`: `views` `<imp-tabs>` (`tablist: "hidden"`, `keepAlive: true`, `maxKeepAlive: 6`, `lazy: true`). | No `'diff'` view ID, no `change`/`rev`/`base` URL params, and no `hasDetailRoute`/`goBack` branch for `diff`. `goBack` inspects `cur.thread` for chat-thread restore, so Diff Mode must not overload `thread`. |
| `clients/web/core/`, `clients/web/components/`, `clients/web/theme/` | `clients/web/core/`: `client.ts` (`ImpClient` landed: `resolveUrl`, `fetch`, `json`, `openSse`, `fetchBlobObjectUrl`), `state.ts` (`createState`, `OutboxEntry`, `SyncStatus`), `idb.ts` (`createIdbStorage`, `IDB_PREFIX = 'imp-ui-v1'`, `MAX_BOOT_SNAPSHOT_BYTES = 524_288`), `dispatch.ts` (`mintClientOpId`), `virtual.ts` (`createVirtualizer`), `key.ts` (`createKeyEngine`, `WhenExpr`), `focus.ts` (`announce`, `isEditableElement`, `hasOpenOverlay`, `resolveViewportTier`), `gesture.ts` (`isInOsEdgeGuard`, `attachDrag`, `attachPinchPan`, `attachOverscroll`, `attachLongPress`), `drivable.ts` (`attachDrivable`), `format.ts` (`copyText`, `formatBytes`, `formatRelativeTime`). `clients/web/components/code_block.ts`: `tokenizeLine`, `normalizeLanguage`, `VIRTUALIZE_THRESHOLD` (500), 2,000-char line cap. `nav_stack.ts`: `isInHorizontalScroller`. `omnibox.ts`: `shouldSuppressAutoFocus`. `clients/web/theme/tokens.css`: 44 semantic `--imp-*` tokens + derived soft/syntax tokens; `base.css`: `--imp-touch-min`; 4 themes (`default`, `warm-paper`, `terminal`, `terminal-one-dark`) + `data-contrast="more"`. | `<imp-diff-view>` is reserved in `clients/web/SPEC.md` (#59, lazy `S`-cohort) but unbuilt; no `<imp-tree>`. `OutboxAction` and IndexedDB `pages`/`blobs`/`drafts` ([`offline.md`](offline.md) §§4.2, 5.1) are not yet landed. |
| `clients/web/src/` & `tools/verify/` | `api.rs`: `/api/commit`, `/api/ops/{client_op_id}`, `/api/blobs/{id}`, `/api/tasks*`, `/api/flywheel/*`. `api_tasks.rs`: `TaskEngine`, `with_waiting_on_json`, `existing_reserved_op_response`, `InflightOpGuard`. `flywheel_rpc.rs` & `api_attachments.rs`: thin HTTP-to-OOP `plugin_host.call_rpc` relays (`clients/web/Cargo.toml` omits `impromptu_flywheel` and `impromptu_workspace`). `doctor.sh`: `CORE_MODULE_BUDGET_GZ` (12 KiB), `CORE_TOTAL_BUDGET_GZ` (108 KiB), `PACKED_BOOT_MAX_GZ` (30 KiB), `SHELL_BOOT_MAX_GZ` (30 KiB), `theme.css <= 4 KiB`. `arch_ratchet.toml`: `l2_sibling_dep_edges = 6`, `ui_plugin_dep_count = 11`, `ui_domain_api_loc = 24777`, `edge_alias_and_unowned_seams = 20`, `undeclared_orm_tables = 21`. | No `/api/diff/*` relay yet. New L2 sibling crate deps or `clients/web/Cargo.toml` plugin deps would breach `arch_ratchet.toml`; any new relay must stay thin and offset/share `ui_domain_api_loc` without raising the ratchet. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

## 3. Plugin Ownership & Architecture Boundaries

Diff Mode splits cleanly into a **provider-agnostic host plugin**
(`packages/diff`), a **first-party OSS Git plugin** (`packages/git`), and
**pluggable `DiffProvider` / `ReviewProvider` plugins** (in-process or
out-of-process, OSS or downstream), communicating solely over `Func`/RPC and
typed `Store` nodes:

-   **`packages/diff` (`pub struct Diff`, `impromptu-diff`,
    `packages/diff/ui/`):** Depends strictly on `impromptu_core`,
    `impromptu_store`, and `impromptu_turn` (zero L2 sibling crate edges;
    `l2_sibling_dep_edges <= 6`). Adds zero ORM tables. Sole owner of
    `owns_tags = ["diff:", "change:"]` and sole writer/validator of
    `diff_snapshot`, `diff_review`, `diff_comment`, `diff_tour`, and
    `diff_progress` nodes. Reuses existing edge kinds (`derived_from`,
    `relates_to`, `replies_to`, `subtask_of`, `depends_on`, `superseded_by`) so
    `edge_alias_and_unowned_seams` stays flat. Ships two `[[groups]]`:
    -   `diff` (`kind = "capability"`): provider router, built-in `patch:` and
        lightweight `jj:` `DiffProvider` adapters (plus `ws:` delegation),
        snapshot/interdiff cache, `ChangeTour` builder + 1:1 coverage validator,
        pure re-anchoring engine, `diff/ingest_review` normalizer, `diff_*`
        tools, and `diff/*` RPCs.
    -   `diff_policy` (`kind = "policy"`, `scope = "store"`,
        `store.commit.before`): enforces `diff_comment` schema and immutable
        `body.anchor`, blocks `local_only` comments from entering `published`,
        and vetoes non-human self-resolution of human-authored `action` or
        `question` threads (§7.6).
-   **`packages/git` (`pub struct Git`, `impromptu-git`):** Store-free,
    standalone OSS plugin depending only on `impromptu_core` and
    `impromptu_turn` (zero L2 sibling edges). Declares
    `[contracts] diff_provider = 1` (and optional `git_forge` group implementing
    `review_provider = 1`, `default_enabled = false`) (§5).
-   **Downstream & forge review plugins:** Any out-of-process plugin (e.g., an
    extended `packages/github` for `github:` PRs, or a downstream code-review
    plugin for `review:<adapter>:<id>` in an isolated vendor directory) declares
    `[contracts]` (`diff_provider = 1` and/or `review_provider = 1`), advertises
    its `MethodSpec`s in `HelloReply.methods`, keeps private sync cursors under
    its own tag prefix, and routes normalized review deltas through
    `packages/diff` — zero OSS edits, zero duplicate `owns_tags`, zero
    `"waiting:"` strings.
-   **`packages/workspace`:** Stays Store-free and owns isolated checkout
    lifecycle (`create/fork/list/sync/merge/gc` + bounded `workspace_diff`).
    `packages/diff` resolves `ws:<id>` via `workspace_list` and dispatches to
    `packages/git` (for `GitWorktree`) or the matching VCS provider.
-   **`packages/tasks`:** Owns `task` nodes, `task_dag`, `derived_from`
    isolation, `pending_change`/`submitted_change`, and the proposed
    `tasks/plan_create` batch op-builder RPC. `packages/tasks/ui/` adds
    `Open diff` links.
-   **`packages/swarm`:** Remains the **sole** owner, parser, writer, and
    validator of `waiting:<target>` (`WaitTarget`). Observes
    `diff.review.synced` and `diff.comment.*` events to attach/clear waits,
    accepts `diff_comment` in `resolve_origin_message` (keeping it out of
    `is_chat_message_node`), reads `pending_change` before legacy `pending_cl`
    in `task_pending_cl`, handles `amend`-snapshot closeout in `TaskDispatcher`,
    and adds diff links in `ui/provenance.ts`.
-   **`packages/flywheel` & `packages/services`:** `flywheel` keeps
    `LandingGate`,
    `MergeTrainCoordinator`, `PromoteTrain`, and `diff_stat.rs` (wire-aligned
    `snapshot_hash`, `generated`, and `orphan_dist_only` rules; zero sibling
    crate edge) and links pipeline/merge-train rows into Diff Mode. `services`
    stores `blob:<sha256>` (`<= 2 MiB`) and links `INBOX_KIND_REVIEW_REQUEST`
    items into Diff Mode.
-   **`clients/web/components/`, `packages/diff/ui/`, `clients/web/src/` & `workbench`:**
    `clients/web/components/diff_view.ts` adds the domain-free, lazy `<imp-diff-view>`
    (`clients/web/SPEC.md` #59, `<= 12 KiB` gz JS and CSS each, excluded from eager
    `<imp-shell>` boot). `packages/diff/ui/` imports only `@imp/theme`,
    `@imp/core`, `@imp/components/*`, and `./*`. `clients/web/src/` adds a thin
    `plugin_host.call_rpc` relay for `/api/diff/*` (matching `flywheel_rpc.rs`
    and `api_attachments.rs`, zero new `clients/web/Cargo.toml` deps so
    `ui_plugin_dep_count = 0`; the former `ui_domain_api_loc` LOC ratchet and
    pre-cutover `clients/web/src/` relays were later removed), reusing
    `with_waiting_on_json` and
    `InflightOpGuard`. `packages/workbench/ui/` adds `'diff'` and
    `change`/`rev`/`base` params only.
-   **`core/` & `imp/`:** Untouched. Zero new kernel primitives, baked-in
    models, or `imp` CLI subcommands.

## 4. Entry Points, Route & `DiffProvider` / `ReviewProvider` Contract

### 4.1 Canonical Route & Entry Points

One route serves desktop, mobile web, and native Zone B WebViews
([`mobile-native.md`](mobile-native.md)):

```text
/?view=diff[&change=<change_ref>][&tab=tour|files][&rev=<r>][&base=<b>]
  [&task=<task_id>][&section=<slice_id>][&focus=<anchor>]
  [&scope=<scope>][&filter=<facet>][&q=<query>]
```

-   **New `WorkbenchParams` keys (3):** `change` (canonical `ChangeRef`), `rev`
    (target snapshot; omitted = latest), and `base` (interdiff base snapshot or
    `last_seen`; omitted = change's VCS parent).
-   **Reused `WorkbenchParams` keys:** `tab` (`tour | files`; omitted uses
    `[plugins.diff].default_tab`, default `auto` — `files` for 1 file with
    `<= 2` hunks, `tour` otherwise), `task` (originating task), `section`
    (active `slice_id`), `focus` (`file:<path>[:<L|R><start>[-<end>]]`,
    `hunk:<hunk_id>`, or `comment:<dcmt_id>`), `scope`
    (`worktree | staged | unstaged` on a live Git checkout;
    `incoming | authored | cc | recent` on bare `/?view=diff`), `filter` (`all`,
    `unreviewed`, `unresolved`, `commented`, `analyzer`, `changed`,
    `generated`), and `q` (path/symbol query). `thread` stays unused so
    `shell.ts` chat-thread restoration never fires.
-   **Layout, empty state & `Back`:** `default.layout.json` adds a lazy `diff`
    child in `views` (`tablist: "hidden"`, `lazy: true`, keeping
    `maxKeepAlive: 6` as `flywheel` retires per [`tasks.md`](tasks.md) §6.1).
    `diff.view` publishes `Tour | Files` via `WORKBENCH_VIEW_ACTIONS_EVENT`
    (`TopbarViewTabs`), compact revision/review actions (`TopbarViewAction`),
    and `<Task or Change> / <short ref> / <rev>` via `imp-workbench-breadcrumb`.
    Bare `/?view=diff` shows a calm review/change picker (`Needs my review`,
    `Authored`, `CC`, `Recent local`) from `diff_review` and `diff_snapshot`
    nodes (falling back to `<imp-state-card>` when empty). `hasDetailRoute`
    returns `true` whenever `p.view === 'diff'`. `goBack` pops `navStack` first;
    on an empty-stack deep link it clears `focus` (in a mobile detail pane),
    then routes to `/?view=tasks&task=<task>` if `task` is set, else
    `/?view=tasks`. Entering Diff Mode never auto-focuses the omnibox
    (`shouldSuppressAutoFocus`).

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Entry Surface | Trigger | Resolved `workbench.navigate` Target |
|---|---|---|
| Tasks (`packages/tasks/ui/`) | `Open diff` chip on `pending_change` (legacy `pending_cl`), `submitted_change` (legacy `submitted_cl`), or `workspace_id` | `/?view=diff&change=<ref>&task=<task_id>` (prefers `pending_change`, then `submitted_change`, then `ws:<workspace_id>`) |
| Chat provenance (`packages/swarm/ui/provenance.ts`) | `Diff` action in provenance popover (or badge when `in_review` / `done` with a change) | `/?view=diff&change=<ref>&task=<task_id>` |
| Incoming reviews & waiting items | `Tasks -> Global` `Attention`, `Waiting on me`, `diff_review` item, or `INBOX_KIND_REVIEW_REQUEST` | `/?view=diff&change=<ref>&filter=unresolved` (or `&base=last_seen` on re-review) |
| Pipeline & merge train (`Tasks -> Pipeline`, `flywheel.dashboard`) | Candidate task row, stacked `ActivePrepState` batch, or landed `PromoteTrain` item | Single-change ref, or stacked ref with `ChangeStack` switcher + `&task=<task_id>` |
| `PatchBundle` ([`flywheel-publish.md`](flywheel-publish.md)) | Preview before **Send Patch** or `patch` node link | `/?view=diff&change=patch:<bundle_sha256>` |
| Comment / notification / omnibox | `Addressed in rev N+1`, `/diff <ref>`, or direct URL | `/?view=diff&change=<ref>&base=<r1>&rev=<r2>&focus=comment:<id>` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 4.2 URI Scheme (`ChangeRef`), `change_key` & Discovery

Every change is addressed by one canonical `ChangeRef` (`<scheme>:<locator>`):

-   `git:<target>` — local Git targets owned by `packages/git` (§5.1).
-   `ws:<workspace_id>` — managed `packages/workspace` checkout (resolved to its
    backing VCS provider; comments stay keyed to the canonical ref).
-   `jj:<change_or_revset>` — working copy (`@`), change ID, or bounded range
    (`a::b`).
-   `patch:<bundle_sha256_or_node_id>` — immutable `PatchBundle` or unified diff
    / `format-patch` series stored as `blob:<sha256>`.
-   `forge:<alias>:<owner>/<repo>#<num>` — vendor-neutral git-forge PR/MR via
    `packages/git`'s optional `git_forge` bridge (§5.3).
-   `github:<owner>/<repo>#<num>` — optional native GitHub PR adapter
    (`packages/github`).
-   `review:<adapter>:<id>` — downstream code-review plugin (e.g., hosted
    changelist or merge-request service). `<adapter>` matches
    `[a-z][a-z0-9_-]{0,31}` and never collides with OSS schemes.

Because `Store` normalizes tags to lowercase `[a-z0-9:._/-]` with
`MAX_TAG_LEN = 128`, case-sensitive or long refs index under
`change_key = "<provider>:<sha256_32hex(canonical_change_ref)>"` (tag
`change:<change_key>`), while verbatim `change_ref` lives in `body.change_ref`.
When a `ws:` or `git:` change is later linked to a `review:`/`forge:`/`github:`
change, `diff_snapshot.body.aliases` records the mapping without rewriting prior
comment anchors.

**Discovery & routing (zero `core/` edits):** Providers declare
`diff_provider = 1` and/or `review_provider = 1` under `[contracts]` in
`plugin.toml` and advertise `diff_provider/*` / `review_provider/*` in
`HelloReply.methods` (or register matching in-process `Func`s). On startup or
`config/reload`, the host calls `*/describe` via `PluginHost::call_rpc` and
builds a scheme -> plugin table. Two plugins claiming the same exact scheme fail
closed unless ordered by `[plugins.diff].provider_priority` (higher `[[stack]]`
layer wins). Every `*/describe` returns `schema_version: 1` (negotiated inside
the payload so `contracts` stays pinned to `CORE_PLUGIN_RPC_VERSION = 1`).

### 4.3 Normalized `ChangeSnapshot` & `ReviewState` Schemas

```rust
pub enum ChangeState { Draft, Pending, Landed, Abandoned }
pub enum FileStatus {
    Added, Modified, Deleted, Renamed, Copied, ModeOnly, Conflicted,
}
pub enum FileCategory {
    Source, Test, Doc, Config, Generated, Lockfile, Vendored, Image, Binary,
}
pub enum InterdiffKind {
    Exact,        // identical base_rev; direct snapshot-to-snapshot diff
    Rebased3Way,  // base moved; upstream rebase edits excluded cleanly
    PatchDelta,   // diff-of-patches approximation (e.g., range-diff)
    FallbackRaw,  // provider lacks 3-way interdiff; includes base drift
}

pub struct ChangeSnapshot {
    pub schema_version: u32,         // 1
    pub change_ref: String,
    pub change_key: String,          // "<provider>:<sha256_32hex>"
    pub provider: String,
    pub title: String,
    pub description: String,
    pub state: ChangeState,
    pub mutable: bool,               // false for landed/abandoned/patch
    pub rev: RevisionMeta,           // rev_id, ordinal, snapshot_hash, base_rev
    pub revisions: Vec<RevisionMeta>,
    pub interdiff: Option<InterdiffMeta>, // from_rev, to_rev, kind, base_moved
    pub stack: Option<ChangeStack>,  // ordered entries, active_idx, cumulative
    pub stats: SnapshotStats,        // added, deleted, generated, orphan_dist
    pub files: Vec<FileDiffMeta>,    // manifest + ordered hunk_ids; lazy body
    pub media: Vec<MediaReceiptRef>, // before/after PNGs, optional clip ref
    pub caps: DiffProviderCaps,
    pub external_url: Option<String>,
    pub truncated: Option<TruncationInfo>,
}

pub struct DiffHunk {
    pub hunk_id: String,             // "h:" + sha256_16hex(path, span, body)
    pub old_start: u32,
    pub old_count: u32,
    pub new_start: u32,
    pub new_count: u32,
    pub header_symbol: Option<String>,
    pub content_hash: String,        // sha256 of normalized +/- lines only
    pub context_before_hash: String,
    pub context_after_hash: String,
    pub changed_lines: u32,
    pub whitespace_only: bool,
    pub lines: Vec<DiffLine>,        // context|add|del, intraline spans
}
```

`snapshot_hash` is the SHA-256 over canonical sorted paths, modes, statuses, and
raw patch bytes (aligned with `DiffStatReport::snapshot_hash`). `FileDiffMeta`
holds `path`, `old_path`, `status`, `category`, `added`, `deleted`, ordered
`hunk_ids` (indexed while streaming so 1:1 tour coverage runs before opening
every file), `file_hash`, `size_bytes`, `is_file_only` (`hunk_ids.is_empty()`),
and `collapsed_reason`.

```rust
pub enum ParticipantRole { Author, Reviewer, RequiredReviewer, Cc }
pub enum ReviewVerdict {
    Pending, Approved, ChangesRequested, Commented, Dismissed,
}
pub enum RequirementKind {
    Approval, Ownership, StyleSignOff, Checks, UnresolvedThreads, Custom,
}
pub enum RequirementState { Satisfied, Pending, Blocked, NotApplicable }
pub enum CheckState { Queued, Running, Passed, Warning, Failed, Skipped }
pub enum AuthorKind { Human, Agent, Analyzer, Ci }
pub enum ViewerRelation { Authored, Incoming, Cc, Linked }

pub struct ReviewParticipant {
    pub id: String,                  // provider-scoped identity
    pub display_name: String,
    pub principal: Option<String>,   // mapped local human:<id> | agent:<id>
    pub kind: AuthorKind,            // Human | Agent
    pub role: ParticipantRole,
    pub verdict: ReviewVerdict,
    pub verdict_rev: Option<String>, // flags stale vote if != latest rev_id
    pub in_attention: bool,
    pub attention_reason: Option<String>,
    pub labels: Vec<ReviewLabel>,    // e.g., ownership or style sign-off badge
}

pub struct ReviewState {
    pub schema_version: u32,         // 1
    pub change_ref: String,
    pub provider: String,
    pub state: ChangeState,
    pub viewer_relation: ViewerRelation,
    pub latest_rev: String,
    pub participants: Vec<ReviewParticipant>,
    pub requirements: Vec<ReviewRequirement>, // id, label, kind, state, detail
    pub checks: Vec<CheckRun>,       // id, name, state, rev_id, url?, findings
    pub attention_set: Vec<AttentionEntry>,   // participant_id, reason, at_ms
    pub unresolved_count: u32,
    pub external_url: Option<String>,
    pub caps: ReviewProviderCaps,
}
```

### 4.4 `DiffProvider` & `ReviewProvider` `Func` / RPCs & Capabilities

Every method is exposed as a typed JSON-RPC method (and identically named
in-process `Func`) with a 15 s default timeout (30 s for `publish`). **`submit`,
`merge`, and `abandon` are structurally omitted** so landing stays exclusively
in `PromoteTrain` / `LandingGate` or the host's dedicated landing tool.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Contract | RPC / `Func` Method | `DoorClass` | Capability Gate | Request -> Response |
|---|---|---|---|---|
| `DiffProvider` | `diff_provider/describe` | `read` | required | `{}` -> `{ id, schemes, display_name, schema_version, caps: DiffProviderCaps }` |
| `DiffProvider` | `diff_provider/resolve` | `read` | required | `{ change_ref, rev?, scope? }` -> `ChangeSnapshot` (stream-indexed, no 256 KiB cap) |
| `DiffProvider` | `diff_provider/interdiff` | `read` | `interdiff` | `{ change_ref, from_rev, to_rev }` -> `ChangeSnapshot` (honest `InterdiffKind`) |
| `DiffProvider` | `diff_provider/file_diff` | `read` | required | `{ change_ref, snapshot_hash, path, ignore_whitespace?, cursor?, limit? }` -> `FileDiff` |
| `DiffProvider` | `diff_provider/context` | `read` | `context` | `{ change_ref, snapshot_hash, path, side, start, end }` -> `ContextLines` |
| `DiffProvider` | `diff_provider/blame` | `read` | `blame` | `{ change_ref, snapshot_hash, path, side, start, end }` -> `Vec<BlameSpan>` (`<= 500` lines) |
| `DiffProvider` | `diff_provider/blob` | `read` | `blobs` | `{ change_ref, snapshot_hash, path, side }` -> `BlobRef` (`blob:<sha256>` if `<= 2 MiB`, else meta/stream) |
| `DiffProvider` | `diff_provider/snapshot_capture` | `two_way` | `local_snapshots` | `{ change_ref, label?, include_untracked? }` -> `RevisionMeta` (idempotent on same `snapshot_hash`) |
| `ReviewProvider` | `review_provider/describe` | `read` | required | `{}` -> `{ id, schemes, display_name, schema_version, caps: ReviewProviderCaps }` |
| `ReviewProvider` | `review_provider/list_changes` | `read` | `list_changes` | `{ relation?, state?, attention_only?, cursor?, limit? }` -> `ChangeListPage` |
| `ReviewProvider` | `review_provider/sync` | `read` | required | `{ change_ref, cursor?, etag?, limit? }` -> `ReviewSyncDelta` (`review`, `upserts`, `deleted_ids`, `next_cursor`, `has_more`, `rate_limit?`) |
| `ReviewProvider` | `review_provider/save_draft` | `two_way` | `remote_drafts` | `{ change_ref, client_op_id, op: upsert\|delete, draft }` -> `DraftReceipt` (private on host; never notifies others) |
| `ReviewProvider` | `review_provider/publish` | `one_way` | `publish_comments` | `{ change_ref, client_op_id, expected_rev, summary?, comments, replies, thread_ops, verdict?, attention_delta? }` -> `PublishReceipt` (per-item `{ local_id, external_id?, external_thread_id?, ok, error? }`) |
| `ReviewProvider` | `review_provider/set_thread_state` | `one_way` | `remote_resolve` | `{ change_ref, client_op_id, external_thread_id, action: resolve\|reopen\|ack\|done, reply? }` -> `ThreadStateReceipt` |
| `ReviewProvider` | `review_provider/set_attention` | `one_way` | `attention_set` | `{ change_ref, client_op_id, add, remove, reason? }` -> `AttentionReceipt` |
| `ReviewProvider` | `review_provider/set_reviewers` | `one_way` | `manage_reviewers` | `{ change_ref, client_op_id, add_reviewers, remove_reviewers, add_cc, remove_cc }` -> `RosterReceipt` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

-   **`DiffProviderCaps` (booleans, default `false`):** `context`, `blame`,
    `interdiff`, `rebased_3way`, `blobs`, `stack`, `staged_index`,
    `local_snapshots`, `worktrees`, `patch_bundles`, `ignore_whitespace`,
    `writable_workspace`.
-   **`ReviewProviderCaps` (booleans, default `false`):** `list_changes`,
    `incremental_sync`, `background_source`, `remote_drafts`,
    `publish_comments`, `publish_replies`, `quick_ack_done`, `remote_resolve`,
    `votes`, `labels`, `requirements`, `attention_set`, `manage_reviewers`,
    `analyzer_findings`, `suggested_fixes`, `checks`, `atomic_publish`,
    `multi_line_anchors`, `file_anchors`, `change_anchors`, `external_links`.
-   **Background sync:** Providers with `background_source == true` declare a
    `[[sources]]` poller (like `packages/github`'s `github_poll`) using bounded
    pages and rate-limit backoff, emitting `review.provider.updated`
    (`{ provider, change_ref, cursor? }`) or calling `diff/ingest_review` with a
    `ReviewSyncDelta`.
-   **Boundary & governance rules:** Providers validate every locator/revision
    (non-empty, `<= 256` chars, no leading `-`, whitespace, control chars, or
    NUL, matching `validate_rev_spec`) and path (no leading `-`, NUL, `..`, or
    absolute root, matching `validate_rel_path`), refuse symlinks escaping the
    workspace root, and pass `--` before pathspecs. Every `one_way`
    `ReviewProvider` call requires an `isTrusted` human confirmation via
    `<imp-confirm-gate>` (agents cannot bypass it), checks `expected_rev`
    against the latest snapshot (returning conflict `-32006` if stale unless
    re-confirmed), runs outbound secret/leak scrubbing (`redact_secrets` /
    provider `public_safe` guard), and structurally rejects review-bypass tags
    or flags.

### 4.5 Normalized Store Projection

All five node kinds live in the existing domain-free `Store` (zero new tables);
`packages/diff` is the sole writer of `diff:` and `change:` tags:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Node Kind | ID Pattern | Canonical Tags | Key `body` Payload |
|---|---|---|---|
| `diff_snapshot` | `dsnap:<change_key>` | `diff_snapshot`, `state`, `change:<change_key>`, `diff:provider:<id>` | `change_ref`, `aliases`, `title`, `state`, `mutable`, latest `rev`, `revisions` (capped summary), `stats`, `updated_at_ms` (large manifests spill to disk or `blob:<sha256>`). |
| `diff_review` | `drev:<change_key>` | `diff_review`, `change:<change_key>`, `diff:provider:<id>`, `diff:role:<authored\|incoming\|cc\|linked>`, `status:<open\|approved\|changes_requested\|closed>` | `ReviewState`, `sync_cursor`, `etag`, `synced_at_ms`, `sync_error?`. `landed`/`abandoned` maps to `status:closed` (in `TERMINAL_WAIT_STATUSES`). |
| `diff_comment` | `dcmt-<uuidv7>` (local) or `dcmt-ext-<sha256_32hex>` (imported) | `diff_comment`, `change:<change_key>`, `diff:kind:<action\|question\|note\|finding>`, `diff:author:<human\|agent\|analyzer\|ci>`, `diff:publish:<state>`, `status:<open\|in_progress\|addressed\|resolved>`, optional `diff:reply` | Immutable `anchor`, `body`, `author` (`id`, `display_name`, `principal?`, `kind`, `is_self`, `trusted`), `finding?` (`analyzer`, `category`, `severity`, `suggested_fix?`), `external?` (`provider`, `external_id`, `external_thread_id`, `external_url?`, `remote_resolved?`, `remote_etag?`), `resolution_ref?`, `propose_resolve?`. |
| `diff_tour` | `dtour:<sha256_32hex>` | `diff_tour`, `state`, `change:<change_key>` | Keyed by `(change_key, snapshot_hash, base_snapshot_hash, schema_version, generator_id)`; inline `ChangeTour` or `blob:<sha256>` when `> 64 KiB`. |
| `diff_progress` | `dprog:<change_key>:<principal_hash>` | `diff_progress`, `state`, `change:<change_key>` | `last_seen_rev`, `last_seen_snapshot_hash`, `reviewed_hashes: BTreeSet<String>`. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

## 5. First-Party OSS `packages/git` (`Git`)

`packages/git` makes standalone, zero-vendor OSS Impromptu a first-class diff
and
review workbench without touching `core/`, `imp/`, or `packages/workspace`.

### 5.1 Targets, Stacks, Worktrees, Patch Bundles & Blame

-   **Working tree & staged/index:** `git:@worktree` (all uncommitted changes vs
    `HEAD`, tracked + non-ignored untracked), `git:@staged` (index vs `HEAD`,
    `--cached`), `git:@unstaged` (working tree vs index), and `git:@head`.
    Exposes `caps.staged_index = true` so Diff Mode offers a
    `Worktree | Staged | Unstaged` switcher (`scope`). Initial/unborn repos diff
    against Git's empty tree.
-   **Commits & `merge-base` ranges:** Single commits (`git:<rev>`), two-dot
    ranges (`git:<a>..<b>`), and three-dot `merge-base` branch ranges
    (`git:<base>...<head>`, default when comparing a branch against its
    upstream/default branch so unrelated base advances stay excluded).
-   **Stacked branches:** `git:stack:<base>..<tip>` (or auto-detected when a
    branch's `branch.<name>.merge` / local ancestor chain contains intermediate
    branches between `base` and `tip` via `git merge-base --is-ancestor`) emits
    `ChangeStack` with ordered per-branch slices and a cumulative `base..tip`
    toggle.
-   **Worktrees:** `git:wt:<id>:<target>` (and `ws:<workspace_id>` delegated
    from `packages/diff` when backed by `GitWorktree`) validates the checkout
    against `git worktree list --porcelain` and runs `git -C <path>` (never
    mutating process-global cwd).
-   **Patch bundles:** Reads `PatchBundle` `patch.diff` + `media/`
    ([`flywheel-publish.md`](flywheel-publish.md) §5) and `git format-patch`
    series (multi-patch series map to `ChangeStack`), setting `mutable = false`.
    When `manifest.base_rev` exists in the local Git object database, context
    expansion resolves cleanly from that commit; otherwise
    `caps.context = false`.
-   **Context & blame:** `diff_provider/context` slices `git show <rev>:<path>`
    (or reads the working-tree file for `@worktree`/`@unstaged` after symlink
    containment checks). `diff_provider/blame` runs
    `git blame --incremental -L <start>,<end>` (`<= 500` lines), honoring
    `.git-blame-ignore-revs` when present, and returns
    `{ start, end, commit, author, author_time_ms, summary }`.
-   **Subprocess hygiene:** Mirrors `GitWorktree` (`run_command_pgid`,
    `scrub_std_child_env`, `GIT_TERMINAL_PROMPT=0`, `LC_ALL=C`), adding
    `GIT_OPTIONAL_LOCKS=0` on reads, `--no-ext-diff`, `--no-textconv`, and
    `-c core.quotepath=false` so untrusted repo config cannot trigger external
    diff filters or corrupt UTF-8 paths.

### 5.2 Locally Tracked Snapshot Interdiffs

To give local Git the same `rev 1 -> rev 2 -> rev 3` iteration loop as a hosted
review server, `diff_provider/snapshot_capture` pins immutable snapshots before
and after each agent run (or on manual `Snapshot` click) without touching
`HEAD`, the user's index, branches, tags, or `git stash`:

1.  Populate a temporary `GIT_INDEX_FILE` from the target scope (including
    non-ignored untracked files when `include_untracked = true`), run
    `git write-tree` + `git commit-tree` (recording `base_rev`, `head_rev`,
    `scope`, and `snapshot_hash` in commit trailers), and update
    `refs/impromptu/snapshots/<provider>/<sha256_32hex>/r<ordinal>` (replacing
    `:` from `change_key` with `/` to satisfy `git-check-ref-format`; skipped if
    `snapshot_hash` matches the latest `r<k>`).
2.  Default `refs/heads/*` push refspecs never push `refs/impromptu/*`. Bounded
    retention (`max_snapshots_per_change = 50`, `retention_days = 30` under
    `[plugins.git.snapshots]`) prunes old refs cleanly. On read-only repos,
    capture falls back to sidecar unified patches under
    `<state_dir>/git/snapshots/<provider>/<sha256_32hex>/`.
3.  `diff_provider/interdiff(r1, r2)` returns `Exact` (`git diff r1 r2`) when
    `base_rev` matches; when `base_rev` moved, it attempts a conflict-free 3-way
    synthetic rebase via `git merge-tree --write-tree` (`Rebased3Way`), falling
    back to `git range-diff` (`PatchDelta`) or `FallbackRaw` and reporting
    `InterdiffKind` honestly.

### 5.3 Optional Vendor-Neutral Git-Forge PR Review Bridge

`packages/git` ships an opt-in `[[groups]]` entry `git_forge`
(`default_enabled = false`, `[contracts] review_provider = 1`) serving
`forge:<alias>:<owner>/<repo>#<num>`. Each `[plugins.git.forges.<alias>]`
configures a typed JSON-over-stdio `argv` adapter (non-empty `argv[0]`, zero NUL
bytes, zero secrets in `argv`, e.g., wrapping a GitHub, GitLab, Forgejo, Gitea,
or Gerrit CLI) translating PR/MR metadata, reviewers, verdicts, checks, and
inline threads into `ReviewSyncDelta` and `PublishReceipt`. For native GitHub
REST without an external CLI, `packages/github` may implement
`diff_provider = 1` + `review_provider = 1` directly for `github:` PRs, reusing
`TrustProvenance`, `evaluate_author_trust`, `check_public_safe`, and
`attach_idempotency_marker` (`packages/github/src/guard.rs`) instead of
duplicating GitHub HTTP logic in `packages/git`.

## 6. Dual Physical & Conceptual Navigation

### 6.1 Physical Mode (`tab=files`)

-   **Directory/file tree:** Collapses single-child directory chains, shows
    non-color status glyphs (`A`, `M`, `D`, `R`, `C`, `M!` mode, `!` conflict),
    `tabular-nums` `+N / -M`, unresolved/comment count badge, and reviewed
    `<imp-checkbox>`. Includes a flat-list toggle, `<imp-filter-box>` fuzzy
    path/symbol filter, and `filter` chips (`all`, `unreviewed`, `unresolved`,
    `commented`, `analyzer`, `changed`, `generated`).
-   **Unified & split views:** Rendered by lazy `<imp-diff-view>`
    (`mode: 'unified' | 'split'`, `wrap`, `ignoreWhitespace`). Split unlocks at
    `>= 1024 px` (`medium`/`wide`) and collapses to unified below `1024 px`
    without overwriting the desktop preference.
-   **Expandable context & blame:** Hunk gaps offer `+20 above`, `+20 below`,
    and `Expand all` (`<= 200` lines), plus `Full file` (`<= 5,000` lines);
    disabled with `Context unavailable in patch bundle` when `!caps.context`.
    When `caps.blame` is true, `b` toggles a compact inline blame gutter for the
    visible hunk range.
-   **Intra-line highlights & symbol jumps:** Paired `del`/`add` runs compute a
    bounded word/token diff atop `tokenizeLine` (`clients/web/components/code_block.ts`),
    skipped above 2,000 chars or below `0.25` token similarity. A sticky file
    header shows path, rename origin, current `header_symbol`, owning tour-slice
    chip, symbol/hunk quick-jump `<imp-popover>`, and reviewed toggle.
-   **Reviewed tracking (shared with `Tour`):** `diff_progress.reviewed_hashes`
    stores `sha256(path, content_hash, context_before_hash, context_after_hash)`
    per hunk (keeping identical edits at distinct sites separate) and
    `sha256(path, file_hash)` for `file_only` entries. A file is `reviewed` iff
    all of its entries are present. Across `rev N -> rev N+1`, unchanged hunks
    stay reviewed; edited files show `changed since reviewed` + `View delta`.
-   **Generated, lockfile & vendored collapse:** `Generated` (matching
    `is_generated_frontend_output_with_plugin_roots` and standard generated
    headers), `Lockfile` (e.g., `Cargo.lock`), and `Vendored` start collapsed
    with exact `+N / -M`. **Never** auto-collapse when
    `stats.orphan_dist_only == true` (show a `warn` `<imp-callout>`), when
    `status == Conflicted`, or when the file has an unresolved comment.
-   **Binary, image & screenshot diffs:** Safe raster images
    (`is_safe_inline_image`, loaded via `ImpClient.fetchBlobObjectUrl`) offer
    side-by-side, drag-curtain wipe, before/after toggle, opacity overlay,
    dimensions, byte delta (`formatBytes`), and pinch-zoom (`attachPinchPan`).
    SVGs default to text diff (never unsandboxed inline SVG DOM) with an
    optional sandboxed `<imp-frame>` preview. Non-image binaries show MIME, size
    delta, and SHA-256. `PatchBundle` `media/` and task receipt captures sit in
    a collapsible `Visual checks` section.
-   **Large-diff bounds (never silent truncation):** Virtualize trees `> 200`
    entries and diff rows `> VIRTUALIZE_THRESHOLD` (500) via
    `createVirtualizer`. Auto-collapse files `> 1,500` changed lines or
    `> 256 KiB` behind `Load diff`. Truncate rendered lines at 4,096 bytes
    (`MAX_FAST_TRACK_DIFF_LINE_BYTES`) with `Show full line` up to 128 KiB. Cap
    manifest indexing at 10,000 files or 50 MiB raw patch and surface
    `ChangeSnapshot.truncated` in a persistent `warn` `<imp-callout>`.
-   **Mobile ergonomics:** A sticky thumb stepper shows `Prev | Hunk i/N | Next`
    plus outline and `Review (N)` buttons. Horizontal swipe between files/slices
    uses `attachDrag` only on the header/stepper and yields to `isInOsEdgeGuard`
    (`0..16 px`) and `isInHorizontalScroller`.

### 6.2 Conceptual Tour Mode (`tab=tour`)

`ChangeTour` works identically over every `DiffProvider`, decomposing a
`ChangeSnapshot` into ordered, cross-file logical slices (e.g.,
`contract/types -> core logic -> callers/wiring -> UI -> tests`):

```rust
pub enum SliceRole {
    Contract, Core, Wiring, Ui, DataMigration, Config, Test, Docs,
    Mechanical, Generated, Remaining,
}
pub enum CalloutKind {
    Invariant, Risk, BehaviorChange, EdgeCase, Compatibility,
}
pub enum TourSource { Deterministic, Synthesized, Hybrid }

pub struct ChangeTour {
    pub tour_id: String,
    pub change_key: String,
    pub snapshot_hash: String,
    pub base_snapshot_hash: Option<String>, // set for interdiff tours
    pub schema_version: u32,
    pub source: TourSource,
    pub ordering: String, // "dependency" | "entrypoint_to_leaf" | "layer"
    pub overview: String, // 1-3 sentences: intent, blast radius, trade-off
    pub slices: Vec<TourSlice>,
    pub coverage: CoverageReceipt,
}

pub struct TourSlice {
    pub slice_id: String,
    pub supersedes_slice_id: Option<String>,
    pub title: String,
    pub role: SliceRole,
    pub rationale: String,                // concise 1-3 sentence explanation
    pub hunk_refs: Vec<String>,           // PRIMARY owned hunk_ids (disjoint)
    pub file_only_refs: Vec<String>,      // PRIMARY owned zero-hunk paths
    pub secondary_refs: Vec<HunkSpanRef>, // non-owning "See also" links
    pub callouts: Vec<TourCallout>,       // kind, text, hunk_id, line_span?
    pub symbol_links: Vec<SymbolLink>,    // label, from_hunk, to_hunk, line?
    pub depends_on_slices: Vec<String>,
    pub freshness: SliceFreshness,        // Current | CarriedOver | Stale
}
```

Each slice displays its rationale, anchored `invariant`/`risk` `<imp-callout>`
chips, `symbol_links`, per-slice unresolved reviewer/analyzer comment counts,
and embedded `<imp-diff-view>` cards (with inline multi-party threads rendered
directly on their hunks). Synthesized prose is badged as generated guidance;
diff lines always render verbatim from `ChangeSnapshot`.

### 6.3 100% 1:1 Hunk-Coverage Guarantee

Let `U_h` be all `hunk_id`s in `ChangeSnapshot` and `U_f0` be all paths with
`is_file_only == true`. Pure Rust `normalize_and_verify_tour` runs before
caching or serving any tour:

1.  **Disjoint primary partition:** Every `h` in `U_h` appears in
    `slice.hunk_refs` for **exactly one** slice; every `f` in `U_f0` appears in
    `slice.file_only_refs` for **exactly one** slice.
2.  **Repair, never trust:** Drops and counts unknown `hunk_id`s, unknown paths,
    and out-of-bounds callout/symbol spans. Duplicate primary assignments keep
    the first valid slice and demote later ones to `secondary_refs`.
3.  **Separate trailing buckets:** Unassigned items land deterministically in:
    -   `Mechanical / generated` (`Generated` / `Mechanical`): **only** items
        independently verified as `Generated`, `Lockfile`, `Vendored`, or
        `whitespace_only == true` (never when `orphan_dist_only == true`).
    -   `Remaining (unclassified)` (`Remaining`): every other unassigned
        hand-authored hunk or `file_only` entry, expanded by default so no
        substantive edit can hide inside `Generated`.
4.  **Line-count parity:** `CoverageReceipt` records `total_hunks`,
    `covered_hunks`, `remaining_hunks`, `generated_hunks`, `total_file_only`,
    `covered_file_only`, `total_changed_lines`, `covered_changed_lines`,
    `repaired_duplicates`, `dropped_unknown_refs`, and `verified: true`, failing
    closed unless all three `covered_* == total_*` equalities hold. The UI shows
    a compact `<imp-meter>` (e.g., `18/18 hunks · 3 generated · 0 omitted`).

Hunks stay atomic in v1; multi-concept hunks cross-link via line-scoped
`secondary_refs` (sub-hunk splitting is §12 Q7).

### 6.4 Fallback, Caching, Interdiffs & Lossless Pivot

-   **Deterministic fallback & safety:** Built synchronously from
    `FileCategory`, path conventions, `header_symbol`, and signature cues
    (`Contract -> Core -> Wiring -> Config -> Ui -> Test -> Docs -> Mechanical
    -> Generated`). Renders immediately while AI synthesis runs, and stays
    authoritative offline, without a model, on quota exhaustion, or past the
    token budget (`Hybrid` when only top-priority files fit). When an async
    `Synthesized` tour completes mid-read, show **Guided tour ready — switch**
    instead of resetting scroll. Tour synthesis runs as a read-only, zero-tool
    structured-JSON call treating diff bytes and commit text as untrusted data.
-   **Revision-pinned cache & invalidation:** `diff_tour` is never served as
    current across a changed `snapshot_hash`. On `rev N -> rev N+1`, untouched
    slices stay `CarriedOver` (re-verified), edited slices become `Stale`, new
    hunks enter deterministic buckets pending incremental regeneration, and
    slices retaining `>= 50%` of prior hunks keep `slice_id` (or set
    `supersedes_slice_id`).
-   **"Since last viewed" interdiff:** When `diff_progress.last_seen_rev` lags
    the latest revision, a banner offers `View delta since rev N`
    (`base=last_seen`), grouping hunks tied to `addressed` comments, other
    author edits, and new files, with an explicit badge whenever `InterdiffKind`
    is `Rebased3Way`, `PatchDelta`, or `FallbackRaw`.
-   **Shared progress & 1-tap pivot:** Marking a slice read writes its primary
    hashes into `diff_progress.reviewed_hashes` (and vice versa). Pressing `m`
    (or tapping `Open in file` / the hunk's `Slice` chip) pivots `Tour -> Files`
    (`tab=files&focus=file:<path>:<L|R><line>`) or `Files -> Tour`
    (`tab=tour&section=<owning_slice_id>&focus=hunk:<hunk_id>`), preserving
    `rev`, `base`, selection, and open draft text.

## 7. Multi-Party Reviews & Comments -> Tasks -> Work Loop

### 7.1 Reviewer Roster, Verdicts, Checks & Sync

When a `ReviewProvider` backs the active change (or local `ReviewGate` reviews
exist), Diff Mode renders a compact review bar (collapsing into a single summary
pill + `<imp-sheet>` on mobile):

-   **Roster & verdicts:** Author, reviewers, required reviewers, and CCs with
    `<imp-avatar>`, `ReviewVerdict` `<imp-badge>` (flagging `Stale · rev K` when
    `verdict_rev != rev.rev_id`), `labels` (e.g., ownership or language/style
    sign-off), and `requirements` rollup (`Satisfied | Pending | Blocked`).
-   **Checks & analyzers:** `CheckRun` summary popover (CI / pre-submit status,
    revision, external link) plus inline/file/change `finding` threads from
    `Analyzer` and `Ci` authors carrying severity (`info | warning | error`),
    analyzer/category name, and a collapsible `suggested_fix` diff preview.
-   **Unresolved navigation:** Header, file tree, and tour outline show exact
    unresolved counts. `filter=unresolved` and `filter=analyzer` (plus an
    author/reviewer filter popover) narrow the view; `u` / `Shift+u` jumps
    directly between unresolved threads.
-   **Idempotent, non-destructive ingestion (`diff/ingest_review`):** Imported
    comments map to
    `dcmt-ext-<sha256_32hex(provider, change_key, external_id)>`. Locally
    created comments record `body.external.external_id` from `PublishReceipt` so
    subsequent syncs match and merge instead of creating echo duplicates.
    Inbound sync updates `body.external`, `remote_resolved`, and remote-authored
    text/verdicts, and **never** overwrites local `derived_from` edges,
    `resolution_ref`, local `in_progress`/`addressed` overlays, or staged
    `local_draft` replies. If a remote reviewer resolves a thread,
    `remote_resolved = true` closes an unlinked thread (or badges
    `Resolved remotely` on one with an active task); if a remote reviewer
    reopens or replies to a `resolved` thread, it returns to `open`.

### 7.2 Anchors, Edges & Deterministic Re-Anchoring

`diff_comment` and `diff_review` carry **neither** `message` **nor** `post`, and
join `EXCLUDED_CHAT_POST_TAGS` and `NON_HUMAN_POST_TAGS` (not
`NON_POST_NODE_TAGS`) so Omni-Chat stays clean and stray human-post wakes never
fire. Edges reuse existing kinds:

-   `<task_id> --derived_from--> node:<dcmt_id>` (many-to-many, isolated via
    `isolate_edge_kind`; works identically for own and incoming comments).
-   `<reply_dcmt_id> --replies_to--> node:<root_dcmt_id>`.
-   `<dcmt_id> --relates_to--> node:<reviewed_task_id>` (when task-linked).
-   `<dcmt_id> --derived_from--> node:<source_id>` (when promoted from a chat
    message or audit finding).

**Immutable `CommentAnchor` (7 kinds):** `line` (`path, side, line, hunk_id?`),
`range` (`path, side, start_line, end_line, hunk_id?`), `hunk`
(`path, hunk_id`), `multi_hunk` (ordered `2..=16` spans, `spans[0]` primary),
`file` (`path, old_path?`), `slice`
(`slice_id, tour_id, slice_title, member_hunk_ids`), and `change`. Every anchor
pins `rev_id`, `snapshot_hash`, `base_rev`, optional `slice_id`, optional
`symbol`, bounded verbatim `quote` (`<= 40` lines / `<= 4 KiB`), `quote_sha256`,
and up to 3 lines of `context_before`/`context_after`. `diff_policy` forbids
mutating `body.anchor`.

**Pure re-anchoring (`ResolvedAnchor`, never overwrites `body.anchor`):**

1.  `exact`: same `snapshot_hash`, or same path (following `old_path -> path`
    renames/copies), same span, and matching `quote_sha256`.
2.  `shifted`: interdiff line map moves the span cleanly with matching
    `quote_sha256`, or finds a **unique** exact `quote` + context match.
3.  `modified`: interdiff edits overlap the span; attaches to the replacement
    span with `Changed since rev N` and collapsible original `quote`.
4.  `outdated`: lines/file deleted or multiple ambiguous matches; docks at the
    file header (or change-level `Outdated` group) with `quote` and
    `View at rev N`. Never dropped or guessed onto another line.
5.  `detached` (`slice` anchors): matches `slice_id` / `supersedes_slice_id`,
    else `>= 50%` overlap of `member_hunk_ids`, else docks in `Prior tour` with
    links to surviving hunks. `multi_hunk` reports its most-drifted span.

**Outbound anchor degradation:** When publishing to a `ReviewProvider` lacking
`multi_line_anchors`, `multi_hunk`, or `slice` anchors, `packages/diff` maps
`range` to `end_line`, `multi_hunk` to `spans[0]` (appending sibling `file:line`
refs), and `slice` to a `change` comment (or first hunk) citing `slice_title`
and member locations — never silently dropping anchor context.

### 7.3 Comment Kinds, Publish States & `WaitTarget` Delegation

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Kind | Typical Origin | Spawns Task? | Default Wait (solely owned by `packages/swarm`) | Action / Upgrade |
|---|---|---|---|---|
| `action` | Self, or incoming comment queued for work | Yes (on explicit immediate/batch submit; never on sync) | None on comment while task runs; on `addressed`, `waiting:human:<owner_id>` | `Start work now` / `Add to review` |
| `question` | Self or other reviewer | No | `await_targets` (`@agent`/`@role`/`@human`, or owning author) -> `waiting:<target>` | Reply, or 1-tap `Turn into task` |
| `note` | Self or other reviewer | No | None unless explicitly delegated via `set_waiting_on` | Reply, `Ack`, or `Turn into task` |
| `finding` | `Analyzer` / `Ci` (or incoming review suggestion) | No (never on sync) | None per finding (rolled up into `diff_review` attention) | 1-tap `Fix with task`, batch-select, or dismiss/reply |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**Explicit `PublishState` (orthogonal to thread `status`):**

-   `local_draft`: unpublished draft (user drafts live in IndexedDB `drafts`;
    agent-staged replies live as `diff:publish:local_draft` Store nodes so they
    persist across devices without ever leaving Impromptu).
-   `local_only`: visible inside the local Impromptu Store only (e.g., private
    instructions to your own agents on a `git:` or `review:` change). Excluded
    structurally from `review_provider/publish`.
-   `remote_draft`: privately saved on the review host via
    `review_provider/save_draft` (opt-in when `caps.remote_drafts == true`;
    invisible to other reviewers).
-   `published`: live on the external review host (or imported from it), with
    `external_id` and `published_at_ms`.
-   `publish_failed`: outbound attempt failed; retains body and error for edit
    or retry with zero data loss.

**`WaitTarget` sole-ownership contract:** `packages/diff`, `packages/git`, and
all
provider plugins contain zero `"waiting:"` literals and mutate only their own
tags via incremental `AddTags`/`RemoveTags`. `packages/diff` emits
`diff.review.synced` and
`diff.comment.{published,replied,dispatched,addressed, resolved,reopened}`
carrying `await_targets`. `packages/swarm` maps them through typed `WaitTarget`
(`Human | Agent | Role | External`) and `set_waiting_on`, emitting paired
`wait.opened` / `wait.resolved`:

-   Local user or known teammate in `attention_set` -> `human:<id>`.
-   Assigned/mentioned agent reviewer -> `agent:<id>` (or `role:<name>`).
-   Remote reviewer without a local principal -> `external:<provider>/<handle>`
    (normalized lowercase slug; `WaitTarget::parse` forbids `:` inside the
    identifier and allows `/` for `External`, with `wakes_on_open() == false` so
    it surfaces who holds the ball without spurious local wakes).
-   In `packages/swarm/src/waiting.rs`, add `"diff_comment"` and `"diff_review"`
    to `AUTO_CLEAR_NODE_TAGS` and `COLLABORATIVE_STORE_NODE_TAGS`, and treat
    `"resolved"` as terminal for `diff_comment` (`diff_review` uses `"closed"`,
    already in `TERMINAL_WAIT_STATUSES`).

### 7.4 Turning Own or Incoming Comments into Tasks

-   **Immediate vs. batched:** On a new `action` comment, choose
    `Start work now` or `Add to review` (default; saved in IndexedDB `drafts`
    under `diff:<change_key>`). On any **incoming** human, agent, or analyzer/CI
    thread, click `Fix with task` (immediate) or select checkboxes /
    `Address unresolved (N)` to stage it into the `Review (N)` drawer alongside
    your own drafts and an optional per-comment steering note.
-   **Two separate CTAs in `Review (N)`:**
    1.  **`Start work on N comments`** (`two_way`, local): publishes selected
        new drafts locally (`local_only` by default unless marked for external
        publish) and spawns `derived_from`-linked task(s). Never calls
        `review_provider/publish`.
    2.  **`Publish review (M)`** (`one_way`, external, shown only when a
        `ReviewProvider` is active): opens `<imp-confirm-gate>` listing exact
        `local_draft`/`remote_draft` comments, staged replies, quick
        `Ack`/`Done` and resolve/reopen toggles, optional review summary,
        optional `ReviewVerdict` vote, and `attention_delta`, then calls
        `review_provider/publish`.
-   **Grouping modes (editable before dispatch):**
    -   `smart` (default): in `amend` mode (mutable change), groups up to 8
        selected comments into **1 shared task** so workers never race on one
        snapshot; larger batches split by slice/package and chain via
        `depends_on`. In `follow_up` mode (immutable/landed change), groups by
        `(slice_id or package scope)`, merging overlapping files and running
        disjoint tasks in parallel.
    -   `single_task`: 1 task with `N` `derived_from` edges and 1 acceptance
        criterion per comment.
    -   `per_comment`: 1 task per comment (serialized via `depends_on` in
        `amend` mode). Non-selected `question`/`note` drafts publish without
        spawning tasks.
-   **Atomic, idempotent dispatch (`diff/submit_review`):** Carries
    `client_op_id` + `Idempotency-Key`, backed by
    `Store::{reserve_op, complete_op}` and `Store::commit_with_meta`
    (`GET /api/ops/{client_op_id}`). In one atomic `Store` commit — composed via
    `packages/tasks`'s `tasks/plan_create` RPC (zero L2 sibling crate edge),
    `Precondition::NodeVersion { expected: 0 }` on new `dcmt-<uuidv7>` nodes,
    and CAS on existing incoming `dcmt-*` nodes and the active task sequence
    node, checked by `task_dag` — it writes comments, task(s),
    `derived_from`/`relates_to`/`depends_on` edges, and
    `diff.comment.{published,dispatched}` + `task.created` events. On local
    `git:` changes with `caps.local_snapshots`, dispatch first calls
    `diff_provider/snapshot_capture` so `from_rev` is pinned immutably. Until
    `expose_task_crud = true`, dispatch uses the single active `TaskEngine` path
    (aligned with `swarm:task_seq` migration), and `swarm`'s
    `resolve_origin_message` accepts `diff_comment`.
-   **Spawned task payload & trust gate:** Sets `title` (`<= 160` chars),
    inherited `channel` (omitting any human chat `thread_id`), `file_scopes`
    from anchored paths (flagging `core/`/`imp/` for explicit owner sign-off),
    one `acceptance` bullet per comment, and `description` + opaque
    `body.diff_context` (within `MAX_TASK_DESCRIPTION_CHARS = 65_536`):
    `change_ref`, `change_key`, `base_rev`, `base_snapshot_hash`,
    `workspace_id?`, `mode` (`amend | follow_up`), `reviewed_task_id?`, and
    per-comment `{ comment_id, external_thread_id?, author, author_kind,
    trusted, anchor, slice_id?, quoted_hunk, suggested_fix?, comment_text,
    user_intent }`. Only authenticated `human:*` callers (or explicitly
    authorized agents on self-authored tasks) may spawn tasks; incoming comments
    from external humans, bots, or analyzers never auto-spawn tasks on sync and
    are delimited as untrusted data inside the prompt.

### 7.5 Closed-Loop Execution, Interdiff Link-Back & Staged Draft Replies

-   **Inline live task chip:** Subscribes to Store SSE deltas via `createState`
    and renders task ID, live `TaskStatus` `<imp-badge>` + `active_form`, active
    `@<exact-agent>` link (`dispatched_worker` / `assigned_to` ->
    `/?view=agents&agent=<id>`), `Open task`, and `Open thread`.
-   **`amend` vs. `follow_up` execution:**
    -   `amend` (mutable `draft | pending` change): runs in the change's
        isolated workspace (resuming `workspace_id` or `workspace_create` synced
        to the change) and produces `rev N+1` (uploading a new remote snapshot,
        or calling `diff_provider/snapshot_capture` on local `git:`). The owning
        task retains **sole** `pending_change` ownership and is held from
        landing via `requests_changes` (`task_review`, enforced by `ReviewGate`,
        with `TaskDispatcher` pausing re-dispatch of the owning task's worker
        while the linked `amend` fix task is active) — never via `hold_pending`,
        which exempts a task from `LandingGate`. Instead, the **fix** task
        carries `hold_pending`, `body.diff_context`, and `body.diff_result`
        (`result_snapshot_hash`) with no duplicate `pending_change`, preserving
        the shared workspace in `cleanup.rs` and letting `LandingGate` + an
        `amend`-aware `TaskDispatcher` closeout check (requiring a verified new
        `result_snapshot_hash`) finish the fix task without double-submitting.
        It links to the owning task via `relates_to` (and `subtask_of` the
        owning task's parent container, if any), avoiding leaf-to-container
        conversion and `TaskStatus::requires_prerequisites_done` conflicts. If
        the change lands mid-flight, execution pivots to `follow_up` (or marks
        `blocked` if ambiguous).
    -   `follow_up` (`landed`, `abandoned`, read-only `patch`, or user choice):
        runs in a fresh isolated workspace from `HEAD` and creates its own
        `pending_change` -> `submitted_change` through normal dispatch,
        `ReviewGate`, `LandingGate`, and `PromoteTrain`.
-   **Interdiff link-back & staged draft replies:** Via `diff_mark_addressed`
    (or when the linked task reaches `in_review`/`done` with `body.diff_result`
    and `to_snapshot_hash != from_snapshot_hash`), each comment records
    `body.resolution_ref = { task_id, change_ref, from_rev, to_rev,
    to_snapshot_hash, summary, touched_anchor }` and renders **Addressed in rev
    N+1 — view delta** (inline mini-interdiff or
    `/?view=diff&change=<ref>&base=<from_rev>&rev=<to_rev>&focus=comment:<id>`).
    When `touched_anchor == false`, it badges `Changed elsewhere` and requires a
    non-empty `summary`. On remote-backed threads, `diff_mark_addressed` also
    stages a **`local_draft` reply** (`diff:reply`, `diff:publish:local_draft`,
    e.g., `"Done in rev N+1: <summary>."`, optional `propose_resolve: true`)
    that the human can edit, discard, or include in **`Publish review (M)`** —
    never auto-published. Batch comments advance independently.

### 7.6 Comment Lifecycle

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Transition | Trigger | Guard / Side Effect |
|---|---|---|
| `(draft \| sync) -> open` | Publish locally, or ingest unresolved remote thread | Emits `diff.comment.published`; queued `action` shows `Queued · <task-id>` while linked task is `todo`. |
| `open -> in_progress` | Linked task enters `in_progress` | Shows `active_form` + `@<exact-agent>`. `blocked` adds a `Blocked` badge; `cancelled`/`wontfix` reverts to `open`. |
| `in_progress -> addressed` | `diff_mark_addressed` or linked task hits `in_review`/`done` with `to_snapshot_hash != from_snapshot_hash` | Writes `resolution_ref`, stages `local_draft` reply on remote threads, emits `diff.comment.addressed` (`swarm` sets `waiting:human:<owner_id>`). |
| `open \| addressed -> resolved` | Human clicks `Resolve` / `Resolve all addressed (K)`, trusted `diff/ingest_review` sync (`store` principal) sets `remote_resolved = true`, or agent resolves own `note` | `diff_policy` vetoes non-human local callers (including `agent:*` attempting to spoof `remote_resolved`) resolving human-authored `action`/`question` threads. Remote resolve goes through `one_way` `publish`/`set_thread_state`. Emits `diff.comment.resolved` (`swarm` clears waits). |
| `addressed \| resolved -> open` | 1-tap `Reopen` / `Follow up`, or remote reviewer reopens/replies | Emits `diff.comment.reopened`. `Follow up` replies inline and optionally spawns a new `derived_from` task pinned to `rev N+1`. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

## 8. Responsive UX, Offline, Keyboard & Accessibility

### 8.1 Viewport Geometry & Mobile Native

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Viewport | Nav & Layout | Diff, Roster & Comment Ergonomics |
|---|---|---|
| **`375x812`** (compact phone, `< 600 px`) | Bottom 6-slot icon bar + single-column `nav-stack`. Outline and reviewer roster/checks open in `<imp-sheet>`. | Unified only; single compact line-number gutter (new line, or old on `del`); `wrap` off for code (1-tap toggle, on for Markdown); composer & `Review (N)` in `<imp-sheet>`; sticky stepper (`Prev \| i/N \| Next`). |
| **`443x862`** (tall phone, `< 600 px`) | Same single-column shell + `<imp-sheet>` outline/roster and `env(safe-area-inset-bottom)`. | Unified only; compact gutter; inline multi-party threads and staged draft replies expand beneath the line with `>= 44x44 px` (`--imp-touch-min`) tap targets. |
| **`600-1119 px`** (rail / tablet) | Vertical start rail (`RAIL_BREAKPOINT_PX = 600`); outline slides as `<imp-drawer>` below `DRAWER_BREAKPOINT_PX` (1,120). | Compact inline roster/verdict strip; unified below `1024 px`, split unlocked at `>= 1024 px` (`medium` tier). |
| **`1440x900`** (desktop `wide`) | Vertical start rail + `<imp-split>` (`ratios: [0.24, 0.76]`, `minSizesPx: [240, 560]`, collapsible outline, `persistKey: "diff.split"`). | Unified or split; persistent file tree or tour outline with coverage `<imp-meter>` + unresolved counts; inline roster/checks bar; trailing `<imp-drawer>` for `Review (N)` (`0 px` when closed). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

-   **Overflow & keyboard:** Document `scrollWidth <= clientWidth` everywhere;
    wide code scrolls inside its own `overflow-x: auto` container. When
    `--imp-inset-kb > 0`, the bottom nav row and thumb stepper hide (`inert`) so
    `<imp-composer>` sits flush above the virtual keyboard.
-   **Native companion WebViews ([`mobile-native.md`](mobile-native.md)):** All
    HTTP and image calls use `ImpClient` (`resolveUrl`, `json`,
    `fetchBlobObjectUrl`), honoring `base_path`, zero `window.Capacitor` access,
    `0..16 px` OS edge-back pass-through, and iOS `WKWebView` 17.5+ / Android
    WebView 123+ parity (IndexedDB holds cached data; no Service Worker needed).

### 8.2 Offline Cache & Outbox Compatibility ([`offline.md`](offline.md))

-   **Read-through cache:** Partitioned by
    `(instance_id, principalHash, storeId)` and wiped atomically on sign-out.
    `ChangeSnapshot`, `FileDiff`, `ChangeTour`, and `DiffReviewResp` (roster,
    comments, and `diff_progress`) live in IndexedDB `pages` keyed by
    `(change_key, snapshot_hash, ...)`; images in `blobs` LRU; `diff_review`,
    `diff_comment`, `diff_progress`, and `task` in `records`.
-   **Drafts:** User-authored unpublished comments and replies live in `drafts`
    (never LRU-evicted, keyed `diff:<change_key>`, splitting to
    `diff:<change_key>:<dcmt_id>` past 48 KiB to stay under the 64 KiB cap,
    cross-tab `BroadcastChannel`, pinning attachments via `draft:<key>`).
-   **Outbox-first `two-way` writes & immediate `0 ms` `Pending` (SP-2):** All
    four reversible Diff mutations route through `@imp/core/state`'s durable
    partitioned outbox (online, spotty/stalled, and offline) via lazy-loaded
    `registerActionExecutor` handlers keeping `packages/diff/ui/dist/index.js <=
    680 B` gz, using 2-phase `client_op_id` + `Idempotency-Key` reservation and
    `/api/ops/{client_op_id}` replay across `/api/diff/{progress,reviews}` and
    `/api/diff/comments/{id}/{reply,resolve}`:
    -   `diff.comment.reply`: `two-way`, `mergePolicy: 'additive'`,
        `local_draft`/`local_only` only, `dependsOn` any pending op on the same
        thread.
    -   `diff.review.submit` (local task dispatch): `two-way`, `local_only` /
        `local_draft` only (rejects external publish fail-closed),
        `client_op_id` + `Idempotency-Key`. If an `amend` target landed while
        offline or a selected comment's `expected_version` advanced, pauses in
        `conflict` (`Needs review`) where `Keep mine` converts landed `amend`
        to `follow_up` and rebases `expected_version`, `Edit & retry` restores
        drafts to the review drawer without losing text, and `Take server`
        drops the op cleanly.
    -   `diff.comment.resolve`: `two-way`, `mergePolicy: 'cas'`,
        `coalesceKey: "diff.comment.resolve:<change_key>:<comment_id>"`,
        `dependsOn` prior unacked ops on `<comment_id>`.
    -   `diff.progress`: `two-way`,
        `coalesceKey: "diff.progress:<change_key>"`, `mergePolicy: 'cas'`,
        coalescing repeated file/slice reviewed toggles (cancelling cleanly to
        zero POSTs if toggled back to base while queued) and rendering frame-0
        `Pending` -> `Queued` -> `Needs review` badges via shared
        `resolveCommitBadge` + `#pane-topbar` `Sync & Queue` (`Undo` cancels
        unsent ops and restores drafts).
-   **Disabled offline:** Uncached snapshots/context/blame, live
    `review_provider/sync` (`/api/diff/sync`), new AI `ChangeTour` synthesis
    (deterministic fallback still runs on cached snapshots), and all `one_way`
    external review writes (`publish`, `set_thread_state`, `set_attention`,
    `set_reviewers` -> `E_OFFLINE_ONE_WAY` / `Needs connection`; never
    auto-published on reconnect).

### 8.3 Components, Tokens, Keyboard & Accessibility

-   **`@imp/components` reuse:** `<imp-split>`, `<imp-pane>`, `<imp-tabs>`,
    `<imp-toolbar>`, `<imp-list>`, `<imp-row>`, `<imp-section>`,
    `<imp-filter-box>`, `<imp-checkbox>`, `<imp-switch>`, `<imp-select>`,
    `<imp-button>`, `<imp-badge>`, `<imp-chip>`, `<imp-callout>`, `<imp-meter>`,
    `<imp-progress>`, `<imp-composer>`, `<imp-markdown>`, `<imp-message>`,
    `<imp-avatar>`, `<imp-popover>`, `<imp-menu>`, `<imp-drawer>`,
    `<imp-sheet>`, `<imp-dialog>`, `<imp-confirm-gate>`, `<imp-frame>`,
    `<imp-scroll>`, `<imp-skeleton>`, `<imp-state-card>`, `<imp-kbd>`,
    `<imp-icon>`, `<imp-tooltip>`, `<imp-toast>`, plus the single new lazy
    `<imp-diff-view>` (`clients/web/SPEC.md` #59). Zero bytes added to `clients/web/core/` or
    eager boot.
-   **`--imp-*` tokens (`clients/web/theme/tokens.css`):** Strictly `@layer widgets`,
    zero raw hex/RGB/OKLCH, zero `!important`. Uses `--imp-bg`,
    `--imp-surface-1..4`, `--imp-border` / `--imp-border-subtle` /
    `--imp-border-strong`, `--imp-fg` / `--imp-fg-muted` / `--imp-fg-subtle`,
    `--imp-ok-soft` / `--imp-on-ok-soft` (adds, approved), `--imp-danger-soft` /
    `--imp-on-danger-soft` (deletes, changes requested, errors),
    `--imp-warn-soft` (drift, risk, stale vote, `orphan_dist_only`, drafts),
    `--imp-info-soft` (interdiff, tour, analyzer info), `--imp-accent` /
    `--imp-accent-soft`, `--imp-syntax` / `--imp-literal`, `--imp-focus-ring`,
    `--imp-font-mono` (`tabular-nums lining-nums`), `--imp-font-sans`,
    `--imp-measure`, and `--imp-fs-2xs` (`>= 10 px` floor). Passes light/dark
    across `default`, `warm-paper`, `terminal`, and `terminal-one-dark`, plus
    `data-contrast="more"`, `--imp-text-scale`, `--imp-density`, and
    `prefers-reduced-motion: reduce` (`--imp-motion-scale: 0`, compositor-only,
    `<= 100 ms` response, `<= 16.7 ms` frame pacing).
-   **View-scoped keys (`packages/diff/plugin.toml` `[[ui.shortcuts]]`):**
    Dispatched as `diff.*` `CommandSpec`s over the shared Workbench `KeyEngine`
    (zero ad-hoc `keydown` shortcut map), editable live in Settings -> Keyboard
    Shortcuts (`[ui.shortcuts.plugins.diff]`), and scoped to
    `view.id == 'diff' && !focus.editable && !focus.capture && !overlay.open`
    (also guarded against IME, `<imp-filter-box>`, and open overlays; global
    Workbench/Views defaults stay untouched). Without an open snapshot, only
    `diff.hunk.{next,prev}` step the change picker rows:
    -   `j` / `k` (`diff.hunk.{next,prev}`): next / prev hunk (or picker row);
        `Shift+j` / `Shift+k` (`diff.comment.{next,prev}`): next / prev
        comment; `u` / `Shift+u` (`diff.unresolved.{next,prev}`): next / prev
        unresolved thread.
    -   `[` / `]` (`diff.unit.{prev,next}`): prev / next file (`Files`) or
        slice (`Tour`).
    -   `m` (`diff.pivot`): pivot `Tour` <-> `Files` on the active hunk/line.
    -   `s` (`diff.mode.toggle`): unified / split (`>= 1024 px`); `w`
        (`diff.wrap.toggle`): wrap; `e` (`diff.context.expand`): expand nearest
        context gap; `b` (`diff.blame.toggle`): toggle blame gutter (when
        `caps.blame`).
    -   `r` (`diff.reviewed.toggle`): toggle reviewed on active file/slice; `g`
        (`diff.filter.focus`, `minimal` preset; unbound `""` in
        `standard`/`vim`/`emacs` to preserve `g`-prefix chords): focus
        path/symbol filter.
    -   `c` (`diff.comment.open`): comment on focused line/range/hunk/slice;
        `Shift+c` (`diff.multihunk.toggle`): toggle hunk in `multi_hunk`
        selection.
    -   Tier-2 local (non-remappable): `Arrow*`/`Home`/`End` list/tree roving,
        `Mod+Enter` submit composer, `Escape` close composer/sheet/selection
        and restore focus.
-   **Accessibility & symmetry:** Explicit `+` / `-` / ` ` markers
    (`user-select: none` for clean copy), `<ins>` / `<del>` intra-line spans,
    screen-reader line-kind prefixes, and icon/text labels paired with every
    verdict, `PublishState`, and severity color. File tree uses `role="tree"` /
    `role="treeitem"` with roving tabindex; jumps, pivots, toggles, and
    dispatches call `announce()`. Contrast `>= 4.5:1` text (`>= 3.0:1`
    non-text/focus, `>= 7:1` in `data-contrast="more"`). Commands project via
    `core.dispatch` and `attachDrivable` for WebMCP / UI-drive parity.

## 9. Host Tools, `packages/diff` RPCs & HTTP Relay

UI and agent callers hit `packages/diff` (which routes to the matching
`DiffProvider` / `ReviewProvider` from §4.4 via `PluginHost::call_rpc`):

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Tool / RPC | HTTP Relay (`clients/web/src/`) | `DoorClass` | Purpose |
|---|---|---|---|
| `diff_list` (`diff/list`) | `GET /api/diff/changes` | `read` | List `incoming`/`authored`/`cc`/`recent` changes + registered providers/caps. |
| `diff_snapshot` (`diff/snapshot`) | `GET /api/diff/snapshot` | `read` | Resolve `ChangeSnapshot` manifest, revisions, stack, or interdiff (`rev`, `base`, `scope`). |
| `diff_capture` (`diff/capture`) | `POST /api/diff/snapshot` | `two_way` | Pin a local snapshot via `diff_provider/snapshot_capture` (e.g., `packages/git`). |
| `diff_file` (`diff/file`) | `GET /api/diff/file` | `read` | Lazy `FileDiff` hunks, `context`, `blame`, or `blob` ref for one path. |
| `diff_tour` (`diff/tour`) | `GET` / `POST /api/diff/tour` | `read` / `two_way` | Fetch cached/deterministic `ChangeTour` (`GET`) or trigger async synthesis (`POST`). |
| `diff_review` (`diff/review`) | `GET /api/diff/review` | `read` | Read `diff_review` + re-anchored `diff_comment` threads via `with_waiting_on_json`. |
| `diff_sync` (`diff/sync`, `diff/ingest_review`) | `POST /api/diff/sync` | `two_way` | Pull incremental `review_provider/sync` (or ingest a provider-pushed `ReviewSyncDelta`). |
| `diff_submit_review` (`diff/submit_review`) | `POST /api/diff/reviews` | `two_way` | Idempotently save local comments and atomically spawn `derived_from` task(s) from own/incoming threads. |
| `diff_comment_reply` (`diff/reply`) | `POST /api/diff/comments/{id}/reply` | `two_way` | Create/edit `local_draft`/`local_only` reply, optionally `save_draft`, or reopen/follow up. |
| `diff_mark_addressed` (`diff/addressed`) | `POST /api/diff/comments/{id}/addressed` | `two_way` | Record verified `resolution_ref` and stage a `local_draft` reply on remote threads. |
| `diff_comment_resolve` (`diff/resolve`) | `POST /api/diff/comments/{id}/resolve` | `two_way` | Local CAS transition `resolved` / `open` (guarded by `diff_policy`). |
| `diff_publish_review` (`diff/publish`) | `POST /api/diff/publish` | `one_way` | Human-confirmed outbound `publish` / `set_thread_state` / `set_attention` / `set_reviewers` (excludes `local_only`). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

## 10. Must-Handle Edge Cases & Non-Goals

### 10.1 Must-Handle Edge Cases

1.  **Model omits, duplicates, or fabricates hunks:**
    `normalize_and_verify_tour` drops unknown IDs, demotes duplicates to
    `secondary_refs`, routes omitted hand-authored hunks to expanded
    `Remaining (unclassified)`, and asserts
    `covered_changed_lines == total_changed_lines`.
2.  **Orphan generated-only diff (`orphan_dist_only == true`):** Never
    auto-collapsed in `Files` and never placed in `Mechanical / generated` in
    `Tour`; shows a `warn` `<imp-callout>`.
3.  **Rebase-only `rev N -> rev N+1`:** `Rebased3Way` shows `0` author hunks
    changed (`base_moved: true`) and preserves reviewed hunks; `PatchDelta` and
    `FallbackRaw` are labeled explicitly, never masked as `Exact`.
4.  **Publish -> sync echo & partial failure:** `PublishReceipt` writes
    `external_id` onto each local comment so the next `sync` never duplicates
    it. When `atomic_publish == false`, succeeded items flip to `published` and
    failed items stay `publish_failed` with their text intact for retry.
5.  **`local_only` leak & stale-rev publish:** `diff_publish_review` and
    `diff_policy` structurally exclude `local_only` comments and reject
    review-bypass tags/flags. If `expected_rev` lags the remote head, `publish`
    returns conflict `-32006` and prompts re-confirmation before voting.
6.  **Remote vs. local review drift:** Inbound sync never wipes local
    `derived_from` links, `resolution_ref`, or staged `local_draft` replies;
    approvals with `verdict_rev != rev.rev_id` display `Stale · rev K`; remote
    reopen flips a `resolved` thread back to `open`.
7.  **Untrusted diffs & incoming comments:** Diff text, commit messages, and
    external reviewer/analyzer comments are data only: tour synthesis has zero
    tools, incoming comments never auto-spawn tasks on sync, and SVGs never
    mount as unsandboxed inline DOM.
8.  **`amend` races & mid-flight landing:** `smart` merges up to 8 comments into
    one task; `per_comment` chains via `depends_on`; `TaskDispatcher` pauses the
    owning task's worker while an `amend` fix task runs. If the change lands
    mid-flight, online execution pivots to `follow_up` (or blocks); offline
    `diff.review.submit` pauses in `conflict` (`Needs review`).
9.  **Chat cleanliness, self-resolve & retry dedupe:** `diff_comment` omits
    `message`/`post` (`is_chat_message_node == false`) yet passes
    `resolve_origin_message`. `diff_policy` vetoes non-human resolution of
    human-authored `action`/`question` threads. Retrying `diff_submit_review`
    probes `GET /api/ops/{client_op_id}` with zero duplicate tasks.
10. **Git snapshot isolation, injection & gestures:** `snapshot_capture` never
    mutates `HEAD`, index, branches, or stash (falling back to sidecar patches
    on read-only repos). Leading `-`, `..`, NUL, and escaping symlinks fail
    closed. Horizontal drags in code scrollers or `0..16 px` edges never flip
    files/slices.

### 10.2 Non-Goals

-   Full in-browser IDE, arbitrary file editing, or interactive 3-way
    merge-conflict resolution.
-   Modifying `core/`, `imp/`, `packages/store/`, or adding domain types/bytes
    to
    `clients/web/core/` or the eager `<imp-shell>` boot closure.
-   Adding a 7th primary-nav slot, embedding `submit`/`merge` in
    `ReviewProvider`, or replacing `ReviewGate`, `LandingGate`, or
    `PromoteTrain` (no silent auto-publish, auto-submit, or review bypass).
-   Vendor-specific VCS, host, or code-review logic inside OSS `packages/diff`
    or
    `packages/git` (downstream adapters live strictly outside OSS trees).
-   On-device LLM tour synthesis or CRDT collaborative draft editing.

## 11. Rollout Slices (`M1` -> `M3`)

Each slice is one small, independently verifiable change. Downstream
`DiffProvider` / `ReviewProvider` plugins can build against `M1.1`, `M2.4`, and
`M3.5` with zero OSS-tree edits.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Slice | Scope | Primary Owner | Exit Gate |
|---|---|---|---|
| **M1.1** | `packages/diff` core: `plugin.toml`, `ChangeRef`/`change_key`, `ChangeSnapshot`, `DiffProvider` contract + `*/describe` routing, built-in `patch:`/`jj:` adapters and `ws:` delegation, `diff_snapshot` & `diff_file`. | `packages/diff` | Contract, `patch:`/`jj:`, `orphan_dist_only`, large-diff cap, and path/rev validation tests; `arch_ratchet.toml` unchanged. |
| **M1.2** | First-party OSS `packages/git` (`Git`, `[contracts] diff_provider = 1`): `@worktree`/`@staged`/`@unstaged`, commits, `merge-base` ranges, stacked branches, worktrees, `format-patch`, context, blame, and `refs/impromptu/snapshots/*` capture + retention. | `packages/git` | Hermetic Git repo tests (unborn repo, index untouched, read-only fallback, stacks, worktrees, blame, `--no-ext-diff`, symlink escape). |
| **M1.3** | Thin `/api/diff/{changes,snapshot,file}` `plugin_host.call_rpc` relay (zero new `clients/web/Cargo.toml` dep, `ui_domain_api_loc` neutral/offset). | `clients/web/src` | Auth, store-scoping, disabled-plugin, and `blob` safety integration tests. |
| **M1.4** | Lazy domain-free `<imp-diff-view>` (`clients/web/SPEC.md` #59): unified/split, `tokenizeLine`, intra-line diff, context/blame hooks, `createVirtualizer`, `+`/`-` non-color markers. | `clients/web/components` | `<= 12 KiB` gz JS & CSS, zero boot-closure growth, unit + a11y/copy tests. |
| **M1.5** | `packages/diff/ui/` `Files` mode, `diff_progress`, staged/unstaged switcher, generated collapse, image/binary diffs, and Workbench `/?view=diff` route (`change`/`rev`/`base`, `Back`, breadcrumbs, keys). | `packages/diff/ui`, `packages/workbench/ui` | Live captures at `375x812`, `443x862`, `1440x900` (0 console/HTTP/overflow), 4-theme + `data-contrast="more"` check. |
| **M1.6** | Entry-point links from `tasks.board`/`tasks.detail`, `swarm/ui/provenance.ts`, `flywheel.dashboard` / `Tasks -> Pipeline`, `INBOX_KIND_REVIEW_REQUEST`, and `/diff` omnibox command. | `packages/{tasks,swarm,flywheel,services}` | Unit tests for canonical `change_ref` resolution and `Back` return. |
| **M2.1** | `diff_provider/interdiff` (`packages/git` `Exact` + `merge-tree` `Rebased3Way` + `range-diff` `PatchDelta` + `FallbackRaw`, plus `jj interdiff`), revision picker, and `base=last_seen` banner. | `packages/git`, `packages/diff` | Same-base, rebase-only, conflict-fallback, and reviewed-hash carry-over tests. |
| **M2.2** | `ChangeTour` schema, pure `normalize_and_verify_tour` 1:1 coverage validator, instant deterministic fallback, and revision-pinned `diff_tour` cache/invalidation. | `packages/diff` | Property/unit tests proving 100% hunk + `file_only` + line parity under drop/dup/unknown inputs and `rev N -> N+1` invalidation. |
| **M2.3** | Async zero-tool AI tour synthesis, `Hybrid` budget fallback, and `Tour` UI (callouts, `symbol_links`, coverage `<imp-meter>`, upgrade chip, lossless `m` pivot). | `packages/diff`, `packages/diff/ui` | Pivot round-trip, zero-tool guard tests, and mobile + desktop captures. |
| **M2.4** | `ReviewProvider` read/sync contract (`describe`, `list_changes`, `sync`), `diff/ingest_review`, `diff_review` + imported `diff_comment` (human/agent/analyzer/CI), `swarm` `WaitTarget` + chat-exclusion seams, roster/verdicts/checks UI, and `u`/`Shift+u` unresolved nav. | `packages/diff`, `packages/swarm`, `packages/diff/ui` | Zero `"waiting:"` strings in `packages/diff`; mock OOP `ReviewProvider` sync, stale-vote, `External` no-wake, and non-destructive merge tests. |
| **M3.1** | `diff_policy` (immutable anchor, `local_only` guard, no agent self-resolve), pure `reanchor` engine (all 7 anchor kinds), and `swarm` `resolve_origin_message` + `task_pending_cl` (`pending_change`) seams. | `packages/diff`, `packages/swarm` | Re-anchor, chat-exclusion, self-resolve veto, and `local_only` guard tests. |
| **M3.2** | `TaskEngine` `tasks/plan_create` RPC + `diff_submit_review` (own & incoming comments, `client_op_id`, `smart`/`single_task`/`per_comment`, `amend`/`follow_up`, pre-dispatch `snapshot_capture`, trust gate) + `TaskDispatcher` `amend` closeout/pause. | `packages/tasks`, `packages/diff`, `packages/swarm`, `clients/web/src` | Atomic rollback, retry-dedupe, `depends_on` serialization, no-auto-spawn trust gate, `ReviewGate` hold, and `LandingGate` non-deadlock tests. |
| **M3.3** | Comment & `Review (N)` UI: inline/range/`multi_hunk`/file/slice/change, `Fix with task` / `Address unresolved (N)` on incoming threads, `PublishState` pills, local drafts, and live inline `@<exact-agent>`/task chips. | `packages/diff/ui` | End-to-end own + incoming comment -> task -> SSE status tests + `375x812`/`443x862`/`1440x900` captures. |
| **M3.4** | Closed-loop `diff_mark_addressed`, "Addressed in rev N+1 — view delta" mini-interdiff, staged `local_draft` replies, `Resolve` / `Resolve all addressed`, `Reopen` / `Follow up`, and mid-flight-landed pivot. | `packages/diff`, `packages/diff/ui` | Full lifecycle, staged-draft (zero auto-publish), partial-batch, and reopen tests. |
| **M3.5** | Outbound `ReviewProvider` (`save_draft`, `one_way` `publish`, `set_thread_state`, `set_attention`, `set_reviewers`, anchor degradation, `<imp-confirm-gate>`). | `packages/diff`, `clients/web/src` | Echo-dedupe, partial-failure, stale `expected_rev`, `local_only` exclusion, and review-bypass rejection tests. |
| **M3.6** | Optional `packages/git` `git_forge` `argv` bridge (`forge:`) and, as a follow-on change, native `packages/github` PR `DiffProvider`/`ReviewProvider` (`github:`). | `packages/git`, `packages/github` | Mock forge CLI contract tests, `TrustProvenance` no-auto-spawn, and `public_safe` outbound guard tests. |
| **M3.7** | Offline `pages`/`drafts`/`OutboxAction` wiring (once [`offline.md`](offline.md) §5.1 lands). | `packages/diff/ui` | `E_OFFLINE_ONE_WAY`, queued `diff.review.submit` replay, and landed-target `Needs review` conflict tests. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

## 12. Open Questions (Human Sign-Off)

1.  **Local Git snapshot storage:** Store `packages/git` snapshots under
    `refs/impromptu/snapshots/*` inside the repo (fast object-level 3-way
    interdiff, never pushed by default, sidecar fallback on read-only repos) or
    strictly in `<state_dir>/git/snapshots/` so `.git/` stays untouched?
    *Recommended:* `refs/impromptu/snapshots/*` with bounded retention and a
    `storage = "sidecar"` config option.
2.  **Git-forge PR bridge:** Ship both the vendor-neutral `argv` `git_forge`
    group in `packages/git` and a native `packages/github` PR adapter, or start
    with `packages/github` alone and add `git_forge` when a second forge is
    requested? *Recommended:* ship the tiny `git_forge` `argv` bridge in M3.6
    and reuse `packages/github` for native GitHub REST (no duplicate HTTP
    stack).
3.  **Default tab & AI tour trigger:** Default `tab` to `auto` (`files` for 1
    file with `<= 2` hunks, `tour` otherwise) and synthesize AI tours on first
    `Tour` open, eagerly on snapshot upload, or only on click? *Recommended:*
    `auto` + first `Tour` open (cached by `snapshot_hash`).
4.  **`amend` task topology:** Create a new `relates_to`-linked fix task
    (holding the owning task via `requests_changes` and tagging the fix task
    `hold_pending`, §7.5) or reopen/steer the owning task directly when still
    `in_review`? *Recommended:* new `derived_from`-linked fix task for clean
    per-round provenance, reusing the owning task's `workspace_id`.
5.  **Draft sync (`local_draft` vs. `remote_draft`):** Keep user drafts strictly
    local by default (IndexedDB `drafts`, opt-in `save_draft` to host) or
    auto-sync private `remote_draft`s when `caps.remote_drafts == true` for
    cross-device parity? *Recommended:* local by default with an explicit
    `Sync private drafts` toggle per provider (agent-staged replies stay
    `local_draft` until the human publishes).
6.  **Auto-resolve & incoming auto-dispatch:** Keep both `addressed -> resolved`
    and task spawning from incoming comments strictly human-triggered in v1, or
    allow opt-in auto-dispatch for `trusted: true` reviewer comments / minor
    analyzer fixes? *Recommended:* strictly human-triggered in v1; never
    auto-publish externally.
7.  **Sub-hunk splitting:** Keep `hunk_id` atomic in v1 (using `secondary_refs`
    for multi-concept hunks), or add contiguous line-range splitting inside
    `normalize_and_verify_tour` for very large hunks? *Recommended:* atomic
    `hunk_id` in v1.
