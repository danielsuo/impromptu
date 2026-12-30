---
title: Canonical View State
status: active
summary: Read-only presents overlays, canonical protocol verbs, and bidirectional lifecycle-edge propagation across views.
updated: 2026-12-29
---

# Canonical View State

Impromptu supports arbitrary built-in, user-created, and LLM-created views over
the same work (Chat, Tasks, Flywheel, Brief, CoS Cockpit, and custom
`imp.view@1` views). It does **not** force a single unified inbox. Instead, it
enforces **one canonical underlying state** in the Store for each piece of work
and each decision, so acting in any view updates that state and reflects
consistently across every view.

This contract splits cross-view consistency into two cases, strictly inside the
**Actors · Scoped State · Protocols** ontology
([`scoped-state.md`](scoped-state.md)), with **zero `core/` LOC** and zero
domain logic added to `packages/store/`:

1.  **Case 1 — Same entity, different presentation:** One canonical Store node,
    zero copied lifecycle state. User- or LLM-massaged views attach a read-only
    `view_overlay` via a `presents` edge (`ref` + `source_rev`), join live
    canonical state over SSE, and bind every interactive control to
    `(target_node_id, verb)`.
2.  **Case 2 — Distinct protocol nodes, facets of the same work:** When
    protocols genuinely own separate nodes (for example, a Chat `message`, an
    `inbox` `decision:v1`, a `task`, a `flywheel_binding`, or a `cos.draft`),
    they link them with typed lifecycle edges (`inbox_for`, `awaits`,
    `resolves`, and `supersedes` stored as `superseded_by`) and propagate
    transitions across those edges.

## 1. Architecture & Layer Ownership (`0` `core/` LOC)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Layer | Owns | Explicitly does NOT own |
|---|---|---|
| **Store** (`packages/store/`, `packages/store_http/`) | Domain-free `Node`, typed `Edge`, tags, `Node.version` CAS (`Precondition::NodeVersion`), atomic multi-op commits (`POST /api/v1/commit`), `client_op_id` dedupe, `GraphSchemaRegistry` / `CommitValidator` enforcement, `scope_id` + `ScopeToken` + `epoch` + owner-protected `policy:*`, and SSE (`GET /api/v1/events`). | Domain lifecycle states, view-specific filters, overlay re-massaging, or cross-protocol transition rules. |
| **Package Protocols** (`[slots.protocol]` + `[slots.state]` in `packages/*`) | Canonical entity schemas, declared action verbs, typed lifecycle edges, canonical `snoozed_until_ms` / `dismissed_at_ms` fields, and atomic bidirectional edge-propagating transitions (plus bounded idempotent `AfterCommitHandler`s where single-commit authority does not apply). | View-specific UI chrome, layout, LLM-massaged prose, or per-view snooze/dismiss silos. |
| **View Construction & Runtime** (`packages/views/`, `clients/web/manifest/`, `clients/web/src/`, `clients/web/core/`, `packages/*/ui/`) | Presentation layout, `view_overlay` nodes and `imp.view@1` `presents` bindings (`ref` + `source_rev`), reactive SSE joins onto live canonical nodes, `source_rev` staleness markers, and strict binding of every mutating control to `{ target_ref, verb, params, expected_rev }`. | Competing `status`, `decision`, `triage_state`, or `waiting` fields; view-private snooze/dismiss maps; direct ad-hoc tag stripping that bypasses protocol verbs. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### Existing Primitives & Architectural Ratchets

-   **Zero `core/` edits:** `ProtocolSlot` (`core/src/pkg/manifest.rs`) already
    exposes `owns_commands`, `policy_overlay`, `coordinator`, and `instructions`
    under `#[serde(deny_unknown_fields)]`, and `StateSlot` exposes `schemas`.
    Packages declare verbs via `owns_commands` (and register handlers in
    `CommandHandlerRegistry`) without adding manifest keys to `core/`.
-   **Revision mapping:** Throughout this spec, `source_rev: u64` and
    `expected_rev: u64` map 1:1 onto the Store's existing `Node.version: u64`
    and `Precondition::NodeVersion { id, expected }`
    (`core/src/state/wire.rs`). No Store wire field is renamed.
-   **Zero sibling coupling:** `l2_sibling_dep_edges = 0` and
    `oss_cross_plugin_ts_imports = 0` remain intact. Cross-package coordination
    flows solely through Store nodes, typed edges, `StoreEvent`s, and shared
    `@imp/core/*` / `@imp/components/*` helpers.
-   **Atomicity boundary:** When one caller holds write authority over every
    touched node, propagation executes in **one atomic Store commit** with
    `Precondition::NodeVersion` on each node. Only when a separate runtime
    actuator (such as Flywheel executor dispatch) or an RBAC gate (such as
    `policy:flywheel.protected_root_approvals` in Section 3.3) forbids a single
    commit does propagation split into an atomic primary commit plus a
    deterministic, `client_op_id`-keyed `AfterCommitHandler` or `agent_command`
    follow-up, leaving `decision_status = "answered"` (never `"resolved"`) until
    the follow-up lands.
-   **Scope isolation:** Overlays and propagated writes obey
    [`scoped-state.md`](scoped-state.md). A `view_overlay` carries the same
    `scope_id` as its canonical target. Cross-scope edge propagation fails
    closed unless the caller's `ScopeToken` grants `write_scopes` on every
    mutated endpoint.

## 2. Case 1 — `presents` Read-Only Presentation Overlay Contract

Use Case 1 whenever a view reshapes an existing canonical node without creating
a new domain lifecycle (for example, an LLM turning a `task` into an executive
bullet, a grouped agenda card, or a simplified summary). Existing view-owned
artifacts in `packages/views/src/model/overlays.rs` keep their distinct roles:
`view_annotation` holds human notes/stars/labels (`annotates`),
`view_saved_filter` holds query presets, and `view_rollup` holds computed
aggregates (`derived_from`). `view_overlay` holds per-entity, revision-pinned,
display-only presentation copy (`presents`).

### 2.1 `view_overlay` Node & `presents` Edge Schema

`packages/views/src/schema.rs` (`ViewsSchemaProvider` and `ViewsPolicy`) owns
`NODE_KIND_VIEW_OVERLAY = "view_overlay"` and `EDGE_KIND_PRESENTS = "presents"`,
added to `VIEWS_NODE_KINDS`, `VIEWS_OWNED_DATA_NODE_KINDS`, and
`VIEWS_EDGE_KINDS` (with `with_deny_unknown_fields(true)` and zero new
`store.commit.before` hooks). Because `view_overlay` is in
`VIEWS_OWNED_DATA_NODE_KINDS`, view deletion cleans up overlays via
`DataDeletionPolicy` and **never** mutates or deletes the canonical target.

-   **Node ID:** `view_overlay:<view_id>:<sha256_16(ref)>` (or
    `view_overlay:<view_id>:<instance_id>:<sha256_16(ref)>` when
    instance-scoped), ensuring at most one active overlay per
    `(view, instance, ref)`.
-   **Tags:** `["view_overlay", "view:class:<view_id>", "view:target:<ref>",
    "status:active"]` (plus optional `view:instance:<instance_id>` and the
    target's `scope_id:<id>`). Only `VIEW_OWNED_STATUS_TAGS` (`status:active`,
    `status:trashed`) are permitted, representing the overlay record's own
    storage lifecycle, never the target's domain status.
-   **Edge:** `CommitOp::PutEdge { src: overlay.id, dst: Handle::Node(ref),
    kind: Some("presents") }`, co-committed with the `view_overlay` node and
    `Precondition::NodeVersion { id: ref, expected: source_rev }` so an overlay
    cannot be written against a missing, deleted, or already-stale version.
    `ref` must not point to another `view_overlay` (no overlay chains).

```json
{
  "id": "view_overlay:daily-focus:vi_01:58f28411853951d4",
  "ref": "task-1005",
  "source_rev": 12,
  "view_id": "daily-focus",
  "instance_id": "vi_01",
  "display": {
    "title_override": "Ship canonical summary counts",
    "summary": "Aligns Tasks header badges with Brief and hides parked rows.",
    "bullets": ["Fixes singular count keys", "Excludes container rows"],
    "group_key": "today-ship",
    "sort_rank": 10,
    "visual": {
      "icon": "check-circle",
      "tone": "accent",
      "density": "compact",
      "slot": "primary"
    }
  },
  "generated_by": "agent:cos",
  "lifecycle": "active",
  "trash_expires_ms": null,
  "created_at_ms": 1798558000000,
  "updated_at_ms": 1798558000000
}
```

Field bounds (enforced via `NodeSchema` and `ViewsPolicy`):

-   Required: `id`, `ref` (non-empty Store node ID), `source_rev` (integer
    `>= 1`), `view_id` (`[A-Za-z0-9_-]{1,64}`), `display` (object), `lifecycle`
    (`"active" | "trashed"`), `created_at_ms`, `updated_at_ms`.
-   Optional: `instance_id`, `generated_by` (canonical actor handle),
    `trash_expires_ms`.
-   `display` (`additionalProperties: false`): `title_override` (`<= 160`
    chars), `summary` (`<= 1,000` chars), `bullets` (`<= 8` items, `<= 240`
    chars each), `group_key` (`<= 64` chars), `sort_rank` (finite integer),
    `visual` (`additionalProperties: false`, strictly `icon`, `tone`,
    `density`, `slot`). Total body `<= 16 KiB` so SSE payloads stay inline.

### 2.2 Forbidden Competing-State Fields & Tags

Both `ViewsPolicy` (on Store commit, including `PatchNode` after merge-patch)
and all `imp.view@1` validators (`clients/web/manifest/src/views_validate/spec.rs`,
`packages/views/src/validate/spec.rs`, `clients/web/src/surface_verify.rs`, and
`clients/web/skills/construct-view/scripts/validate_view.py`) reject any `view_overlay`
or inline `presents` entry carrying competing lifecycle state at any nesting
depth (in addition to `deny_unknown_fields`):

-   **Forbidden body keys:** `status`, `decision`, `decision_status`,
    `decision_packet`, `triage_state`, `execution_phase`, `phase`, `waiting`,
    `waiting_on`, `attention`, `verdict`, `approval_decision`, `blocked_kind`,
    `snoozed`, `snoozed_until`, `snoozed_until_ms`, `deferred_until_ms`,
    `dismissed`, `dismissed_at`, `dismissed_at_ms`, `dismissed_rev`,
    `resolved_at_ms`.
-   **Forbidden tags:** `waiting:*`, `attention:*`, `triage:*`, `phase:*`,
    `inbox`, `inbox_kind:*`, `decision:v1`, `task`, `flywheel_binding`,
    `message`, `post`, `cos.*`, and any `status:*` outside `status:active` /
    `status:trashed`.

### 2.3 `imp.view@1` `presents` Binding & Reactive SSE Join

`ViewSpec` (`v: 1`) gains an optional top-level `presents` object (allowed
alongside existing `v`, `id`, `title`, `layout`, `sources`, `params`,
`actions`, `capabilities`, `tainted`, `atoms`) linking a canonical source to
its overlays:

```json
{
  "presents": {
    "source": "open_tasks",
    "view_id": "daily-focus",
    "overlay_source": "focus_overlays",
    "items": [
      {
        "ref": "task-1005",
        "source_rev": 12,
        "display": {
          "title_override": "Ship canonical summary counts",
          "summary": "Aligns Tasks header badges with Brief.",
          "group_key": "today-ship"
        }
      }
    ]
  }
}
```

-   `overlay_source` (preferred for durable/shared views) references a bounded
    `sources` entry querying `["view_overlay", "view:class:<view_id>",
    "status:active"]`. `items` supports lightweight inline overlays emitted by
    `ui_construct(stage="live")` (still capped inside the 32 KiB
    `MAX_VIEW_SPEC_BYTES` budget and subject to Section 2.2). When both supply
    an entry for the same `ref`, the higher `source_rev` wins (breaking ties in
    favor of the Store-backed `overlay_source`).
-   **Canonical-driven left join:** The runtime (`clients/web/core/mount.ts` and
    `packages/views/ui/views_host.ts`) evaluates `source` queries, `where`
    filters, `exclude_tags`, sorting by status, and badge counts strictly over
    **live canonical rows** subscribed via `UiState` / `GET /api/v1/events`. It
    then left-joins the matching overlay on `overlay.ref === canonical.id`,
    exposing `$row` (canonical node, authoritative) and `$overlay` (`display`,
    `source_rev`, `stale: boolean`).
-   **No ghost overlays or ACL widening:** If the canonical node is missing,
    deleted, filtered out (for example, resolved, snoozed, or dismissed), or
    hidden by the caller's `ScopeToken` or RBAC, the overlay is dropped
    immediately and never rendered standalone. Because a client-side join alone
    does not restrict direct `POST /api/v1/query` reads, `ViewsPolicy` forbids
    persisting a shared `view_overlay` targeting a restricted node kind (such as
    `cos.draft` under `sender_and_assignee_only`) unless the overlay carries an
    equally strict read ACL or lives strictly inside a viewer-private Scope;
    otherwise such targets render canonical fields directly (or ephemeral
    per-viewer inline `items`).
-   **Approval text safety:** For `approval` inbox items and `one_way`
    confirmations, `<imp-confirm-gate>` always displays literal canonical
    fields (never `overlay.display` prose) so an LLM-massaged summary cannot
    mask what the human approves.

### 2.4 `source_rev` Staleness Rule

On every initial load and every SSE update to either the canonical node or its
overlay, the runtime compares `canonical.version` against `overlay.source_rev`:

-   **`canonical.version == overlay.source_rev` (fresh):** Render
    `$overlay.display` alongside live canonical status/tags/actions;
    `$overlay.stale = false`.
-   **`canonical.version > overlay.source_rev` (stale):** Immediately apply
    live canonical status, tags, `snoozed_until_ms`, `dismissed_at_ms`, and
    filters (resolved items disappear from open queues on the same SSE frame).
    If the item remains visible, set `$overlay.stale = true`, render live
    canonical status chips and a compact stale-summary marker (with an action to
    inspect raw canonical text), and expose the `(view_id, ref, source_rev,
    canonical.version)` tuple for **optional lazy re-massage**. The runtime
    never triggers an automatic LLM turn on SSE ticks.
-   **`canonical.version < overlay.source_rev` (skewed/invalid):** Rejected on
    `view_overlay` commit by `Precondition::NodeVersion`. If observed from an
    inline `items` entry or lagging client cache, treat as `$overlay.stale =
    true` and fall back to canonical title/summary until the canonical read
    catches up.

### 2.5 Entity-Bound Protocol Action Verbs

Every mutating control in an `imp.view@1` view, `ui_construct` `controls`
entry, or custom `presents` view binds to a canonical entity and a declared
protocol verb rather than a view-local handler. `ViewActionSpec`
(`clients/web/src/surface_verify.rs`, mirrored in
`clients/web/manifest/src/views_validate/spec.rs`, `packages/views/src/validate/spec.rs`,
and `clients/web/skills/construct-view/scripts/validate_view.py`) keeps `label`, `door`,
`capability`, `undo`, and `confirm`, and accepts a `binding` object (mutually
exclusive with legacy freeform `target`/`args` on `presents`-backed actions):

```json
{
  "label": "Dismiss finding",
  "door": "two_way",
  "capability": "plugin.action:flywheel.triage",
  "binding": {
    "target_ref": "$row.id",
    "verb": "flywheel.triage",
    "params": { "action": "reject", "reason": "false positive" },
    "expected_rev": "$row.version"
  }
}
```

Execution rules (via one shared `dispatchProtocolVerb` helper in
`clients/web/core/commands.ts` built on `dispatchCommand` and `clients/web/core/dispatch.ts`,
with `clients/web/components/decision_card.ts` registering/supplying
`buildCanonicalDecisionRespondCommit` so `clients/web/core/` never imports
`clients/web/components/`):

1.  **Canonical target only:** `target_ref` must resolve to the canonical node
    ID (never `view_overlay:*` or `state:*:swarm.brief.*`). If a caller passes
    an overlay ID, the dispatcher rejects locally before committing.
2.  **Live CAS pinning:** `expected_rev` must resolve to a positive integer
    matching live `canonical.version` (never `overlay.source_rev`) and lowers
    to `Precondition::NodeVersion { id: target_ref, expected: expected_rev }`.
    On `409` / `PreconditionFailed`, the dispatcher refreshes the canonical
    node and surfaces a conflict without overwriting or retrying blindly.
3.  **Door, taint, and provenance:** `one_way` verbs require `confirm`
    (`<imp-confirm-gate>` over canonical fields) and `OneWayApproval` /
    verified human `CommitProvenance::Directive`. Tainted views
    (`tainted: true`) forbid all mutating verb bindings.
4.  **Declared verb catalog:**

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Verb | Owner package | Target kind(s) | Door | Transport / existing entry point |
|---|---|---|---|---|
| `decision.resolve` | `services` | `inbox` (`decision:v1`) | `two_way` or `one_way` (from chosen option) | Direct-Store atomic commit via `buildCanonicalDecisionRespondCommit` / `decide_decision_node` (plus owner policy co-commit when option grants a protected root; routes to `cos.control` when subject is `cos.draft`). |
| `decision.clarify` | `services` | `inbox` (`decision:v1`) | `two_way` | Direct-Store commit / `ask_decision_question` & `answer_decision_question`. |
| `decision.snooze` | `services` | `inbox` (`decision:v1`) | `two_way` | Direct-Store CAS `PatchNode` setting/clearing `snoozed_until_ms` (bounded to 365 days, matching `MAX_BRIEF_SNOOZE_HORIZON_MS` in `packages/swarm/src/brief_policy.rs`). |
| `decision.cancel` | `services` | `inbox` (`decision:v1`) | `two_way` | Direct-Store commit / `DecisionMutation::Cancel` (`decision.closed`, never fabricates `answered`). |
| `wait.clear` | `swarm` | `message`, `task`, `inbox` | `two_way` | Direct-Store atomic commit removing `waiting:*`, `attention:*`, `awaits` edges + emitting `wait.resolved` (linked-decision guard in Section 3.3). |
| `task.transition` | `tasks` | `task` | `two_way` (`one_way` on destructive cancel if configured) | Direct-Store CAS commit / `packages/tasks/src/engine/lifecycle.rs` (updates `body.status` and `status:*` tag together, never `body` alone). |
| `task.review` | `tasks` | `task` | `two_way` | CAS commit writing `approves` / `requests_changes` edge + `task.reviewed` (`packages/tasks/src/review.rs`). |
| `task.snooze` | `tasks` | `task` | `two_way` | Direct-Store CAS `PatchNode` setting/clearing `snoozed_until_ms` (or `deferred_until_ms` for scheduled defer) and revision-fenced `dismissed_at_ms` / `dismissed_rev`. |
| `flywheel.triage` | `flywheel` | `flywheel_binding` | `two_way` (`one_way` for external executor accept/active reject) | `agent_command` via `dispatchCommand` (registered in `packages/flywheel/src/command_handlers.rs`, executing `accept`/`defer`/`reject`/`reopen` with `expected_revision` / `expected_version`). |
| `flywheel.control` | `flywheel` | lane state (`lane:promote`, `lane:submit`, dispatch) | `two_way` / `one_way` | Existing `OP_FLYWHEEL_CONTROL` (`"flywheel.control"`) in `packages/flywheel/src/command_handlers.rs`. |
| `cos.control` | `cos` | `cos.loop_run`, `cos.draft`, scope | `one_way` (`approve_draft`, `cancel_run`), else `two_way` | Existing `CMD_COS_CONTROL` (`"cos.control"`) -> `handle_cos_control` (`packages/cos/src/control.rs`), returning `ProofReceipt` + `UndoHint`. |
| `cos.commitment.update` | `cos` | `cos.commitment` | `two_way` | `cos` command / CAS `PatchNode` updating `snoozed_until_ms`, `resolved_at_ms`, and `status:*` tag. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

## 3. Case 2 — Typed Lifecycle-Edge Propagation Matrix

### 3.1 Canonical Edge Vocabulary

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Relation | Stored edge `kind` | Direction (`src -> dst`) | Status at HEAD | Schema owner & semantics |
|---|---|---|---|---|
| `presents` | `presents` | `view_overlay -> <canonical node>` | New (`V2`) | `packages/views/src/schema.rs` (`ViewsSchemaProvider`). Read-only Case 1 overlay link; never propagates mutations into `dst`. |
| `inbox_for` | `inbox_for` | `inbox -> <subject node or actor>` | Existing | `packages/services/src/inbox.rs` (`InboxSubjectEdge`). Links a pending `inbox` / `decision:v1` to the subject entity it gates. Extend `INBOX_SUBJECT_NODE_KINDS` with `flywheel_binding` and `cos.commitment`. |
| `awaits` | `awaits` | `<waiting node> -> human:* \| agent:* \| role:*` | Existing | `packages/swarm/src/waiting.rs` (`AwaitsEdge`). Mirrors every active actor/role `waiting:*` tag 1:1 on `AWAITS_SOURCE_NODE_KINDS` (`waiting:external:*` stays tag-only); created/deleted atomically with `waiting:*` and `wait.opened` / `wait.resolved`. |
| `resolves` | `resolves` | `inbox \| task \| message \| cos.draft -> inbox \| message \| task \| flywheel_binding \| cos.commitment` | New (`V1`) | `packages/services/src/inbox.rs` (`InboxGraphSchemas`) + `CANONICAL_SHARED_EDGES` (`packages/services/src/contracts/arch.rs`). Durable provenance edge written when a transition closes/satisfies a linked node; supports O(1) idempotency checks. |
| `supersedes` | `superseded_by` | `<old node> -> <new node>` (`new` supersedes `old`) | Existing (`tasks`, `swarm`, `diff`, `flywheel`) | `CANONICAL_SHARED_EDGES` (`packages/services/src/contracts/arch.rs`), `packages/tasks/src/types.rs`, `packages/swarm/src/edges.rs`, `packages/diff/src/types.rs`. Reuse `superseded_by` instead of minting a duplicate inverse edge; add `("supersedes", "superseded_by")` to `BANNED_EDGE_ALIASES` (matching `promotes -> promoted_to` and `dismisses -> dismissed_by`) and extend endpoints to `inbox` and `flywheel_binding`. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

-   **`INBOX_SUBJECT_NODE_KINDS` alignment:** At HEAD,
    `INBOX_SUBJECT_NODE_KINDS` is defined in three places that have drifted:
    `packages/services/src/inbox.rs` (includes `cos.draft` and `cos.loop_run`,
    omits `flywheel_binding` and `cos.commitment`),
    `packages/swarm/src/waiting_sync.rs` (omits `cos.*` and
    `flywheel_binding`), and `packages/flywheel/src/triage.rs` (omits `cos.*`
    and `flywheel_binding`, so `build_triage_decision_spec` could only attach
    `inbox_for` to `binding.source_item_id`). `V1` adds `flywheel_binding` and
    `cos.commitment` and aligns all three lists (plus `plugin.toml`
    `reads_edges` and `CANONICAL_SHARED_EDGES` for `inbox_for`, `awaits`, and
    `resolves`) so `inbox_decision_fw_{triage,health}_*` links directly via
    `inbox_for -> node:flywheel_binding:<id>`.
-   **`cos` internal edges unchanged:**
    `packages/cos/protocol/policy.overlay.json` keeps its strict dotted `cos.*`
    edges (`cos.staged_draft`, `cos.tracks_commitment`, `cos.instance_of`,
    `cos.binds_loop`, `cos.uses_trigger`, `cos.owns_trigger`).

### 3.2 Audited Cross-Surface Drift Inventory (Drifts #1–#7)

A live self-hosted Store audit (46 tasks, 43 open leaves, 25 submitted tasks
queued behind one halted promote lane, 5 Brief `decide` items, 11 snoozed, 45
`/api/waiting` items) verified seven concrete cross-surface drifts in HEAD
code. (Any surgical hotfix already landed before `V1`/`V2` runs is preserved
and covered by the same behavioral oracles.)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| # | Drift | Verified HEAD code location | Observed symptom | Slice |
|---|---|---|---|---|
| 1 | **Chat `Clear wait` ↔ `decision:v1` ↔ `task`** | `packages/swarm/src/waiting.rs` (`decision.resolved` & `wait.resolved` arms); `packages/swarm/ui/channel_crud.ts` (`POST /api/nodes/:id/waiting`) | Clearing wait on a Chat message carrying `body.decision_id` emits `wait.resolved` on the message only, leaving the `decision:v1` `pending`, its subject `task` `blocked`, and Brief unchanged. Conversely, `decision.resolved` clears waits on the `inbox` node only, not `body.metadata.message_id`. Direct-store `POST /api/nodes/:id/waiting` strips `waiting:*` via `PutNode` without removing `attention:*`, deleting `awaits` edges, or emitting `wait.resolved`. | `V1`, `V2` |
| 2 | **Brief ↔ Flywheel `triage:pending` zombies & `inbox_for` dedup** | `packages/swarm/ui/channel_crud.ts` (`/api/brief`); `packages/swarm/ui/swarm_aux.ts` (`buildBriefPayload`); `packages/flywheel/ui/views/flywheel.view.json` (`attention` vs `auto_fixing`) | Both `/api/brief` and `flywheel.view.json`'s `attention` source query `triage:pending` without `exclude_tags: ["phase:landed", "phase:cancelled"]` (unlike `auto_fixing`), resurrecting 2 zombie `phase:landed` + `triage:pending` bindings; `swarm_aux.ts` checks only `body.status !== "pending"` (ignoring `execution_phase`, `triage_state.state`, `phase:*`). It also fails to dedup `flywheel_binding` rows against open `inbox` decisions (double-rendering 2 health findings as 4), ignores `inbox_for` edges (reading only `body.task_id` / `target_ref.startsWith("task-")`), and checks `isHidden` before populating `coveredDecisionTasks` (snoozing a decision un-hides its duplicate task). | `V1`, `V2` |
| 3 | **One-way Flywheel ↔ Brief decision actuation** | `packages/flywheel/src/triage.rs` (`build_triage_decision_spec`, `commit_triage_with_decision_cancel`, lane-stop escalation); `packages/flywheel/src/health_findings.rs` | Triaging/deduping a binding or clearing a lane stop cancels `inbox_decision_fw_*`, but zero code executes `decision.answered` / `decision.resolved` for `inbox_decision_fw_{triage,health,lane}_*` (`accept`, `defer`, `reject`, `create_task`, `snooze`, `dismiss`, `ping_lead`, `retry_lane`, `keep_paused`). | `V1` |
| 4 | **Brief-private snooze/dismiss silo** | `packages/swarm/ui/channel_crud.ts` (`SWARM_BRIEF_ACTIONS_PATH`); `packages/swarm/src/brief_policy.rs` (`BriefOverlayValidator`) | Direct-store `snooze`/`unsnooze`/`dismiss`/`undismiss` writes to `state:${principal}:swarm.brief.default` (using `at_ms` and omitting `snoozed_at_ms`), invisible to Chat, Tasks, and Flywheel — and directly contradicting `BriefOverlayValidator`, which already retired that overlay (`MAX_BRIEF_SNOOZED_ITEMS = 0`, `MAX_BRIEF_DISMISSED_ITEMS = 0`, `deny_unknown_fields`) in favor of canonical `snoozed_until_ms`. | `V1`, `V2` |
| 5 | **Tasks ↔ Chat `waiting:role:reviewer` leak** | `packages/swarm/src/waiting.rs` (`reconcile_task_reviewed_after_commit` and terminal `node.put` / `node.tags_added`) | Clears `waiting:role:reviewer` on the `task` node only, never on messages in `task.thread_id` (left 29/45 stale `/api/waiting` messages: 23 on `done` tasks, 6 on `approved`/submitted tasks). | `V1` |
| 6 | **Tasks summary key mismatch & count inflation** | `packages/tasks/ui/index.ts` (`computeTaskSummaryCounts` vs `parseNeedsYouCounts` & `parseStageCounts`) | `computeTaskSummaryCounts` emits `needs_you_counts.{decisions,reviews,triage,blocked,proposals,approvals,total}` while `parseNeedsYouCounts` reads `{decision,review,triage,stalled,total}`; emits `stage_counts.{ready,running,review,approved,blocked,done_30m}` while `parseStageCounts` reads `{blocked,in_progress,in_review,approved,submitted,todo,needs_decision,done,cancelled}`; counts parked/container (and deferred in `blocked`/`needs_decision`) tasks in `blocked`/`attention`. Legacy summary also counted 25 tasks queued behind one halted lane as `stalled` and double-counted 2 health findings in `decision` and `triage` (`total=31`). | `V2` |
| 7 | **Decision ↔ policy execution gap** | `packages/services/src/decision.rs`; `packages/services/src/rbac/protected_roots.rs`; `packages/flywheel/src/merge_train/shell.rs` | Answering a protected-root approval decision moved the `inbox` node to `status:responded`, yet `policy:flywheel.protected_root_approvals` never received the `core` grant, leaving the subject task (and 5 `todo` dependents) parked. Only a direct `human:*` `Owner` may write `core` grants; agents, `role:lead`, `system`, and `store` are denied. | `V1`, `V2` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 3.3 Bidirectional Transition Matrix

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Pair & linking edge | Trigger (endpoint A -> B) | Required transition & emitted edges/events | Reverse trigger (endpoint B -> A) |
|---|---|---|---|
| **Chat `message` ↔ `decision:v1` (`inbox`)** (`inbox_for`, `awaits`, `resolves`; mutual `body.decision_id` ↔ `body.metadata.message_id`) | `decision.resolve` (`answered`/`resolved`), `decision.cancel`, or `Supersede` on `inbox` | Atomically (with idempotent `waiting.rs` reconciler) clear `waiting:human:*`, `waiting:role:human`, `waiting:role:owner`, `attention:decision`, and `awaits` edges on **both** `inbox` and the verified linked `message`; emit `wait.resolved` on both; on `answered`/`resolved`, add `inbox --resolves--> node:<message_id>`. (If `message` is a `protected_roots` `origin_message_id`, see Drift #7 row below.) | `wait.clear` on `message` with an `open`/`clarifying` linked `decision:v1`: **never** auto-pick an option. Fail closed (`409`, returning `decision_id`) when `cancel_linked_decision` is absent/false. When an authorized human passes `cancel_linked_decision: true` + `reason`, atomically apply `DecisionMutation::Cancel` (`decision_status: "cancelled"`, `decision.closed`) and clear `waiting:*`, `attention:*`, and `awaits` + emit `wait.resolved` on both nodes. Human reply answering a decision continues through `waiting_sync.rs`. |
| **`decision:v1` / `review_request` ↔ `task`** (`inbox_for`, `resolves`) | `decision.resolve` on task-linked `inbox` | Clear matching human/decision wait on `inbox` and `task` (`waiting:human:*` / `attention:decision` + `awaits` + `wait.resolved`); record `inbox --resolves--> node:<task_id>` once applied (`decision.applied`). A `decision.cancel` leaves a `blocked` task `blocked` (never silently unblocks without an answer). | `task.transition` to terminal (`done`, `cancelled`, `archived`, `superseded`) or `task.review` exiting `in_review`: cancel open `decision:v1` nodes linked via `inbox_for` (reason `"subject task terminal"`) and resolve pending `review_request` inbox nodes (`TaskLinkedReviewInboxAfterCommitHandler` in `packages/tasks/src/after_commit.rs`), clearing `waiting:*`, `attention:*`, and `awaits`. |
| **`task` ↔ Chat thread `message`s** (`replies_to` / `task.thread_id`, `awaits`) | `task.review` (`changes` or approval quorum met) or `task` entering terminal status (`done`, `cancelled`, `archived`, `superseded`) or `approved` | In `packages/swarm/src/waiting.rs`, clear `waiting:role:reviewer` (and the acting reviewer's `waiting:<actor>` tag; on terminal status, all reviewer waits) plus paired `attention:*` and `awaits` edges on the `task` **and** every non-deleted message in `task.thread_id` (bounded scan), emitting `wait.resolved`. | `wait.clear` on a thread `message` clears only that message's `waiting:*`, `attention:*`, and `awaits` (emitting `wait.resolved`); it never forges an `approves` / `requests_changes` verdict edge or advances `task.status`. |
| **`inbox_decision_fw_triage_*` ↔ `flywheel_binding`** (`inbox_for -> node:flywheel_binding:<id>`, `resolves`, `superseded_by`) | Human `decision.resolve` (`decision.answered`) on `inbox_decision_fw_triage_*` | Flywheel `AfterCommitHandler` (or `flywheel.triage` command) verifies `decision_status == "answered"`, human `answered_by`, and binding `revision_fingerprint` / CAS, then executes: `accept` -> `TriageState::Accepted` + queue dispatch; `defer` -> `TriageState::Deferred` + `snoozed_until_ms`; `reject` -> `TriageState::Rejected`. Atomically advances `inbox` `answered -> resolved` (`decision.applied`) and writes `inbox --resolves--> node:<binding_id>`. Freeform `other_direction` stays `answered` and wakes `role:lead`. | `flywheel.triage` (`accept`/`defer`/`reject`), dedup, or terminal `execution_phase` (`landed`/`cancelled`): strip `triage:pending` when entering `phase:landed` or `phase:cancelled`, cancel open `inbox_decision_fw_*` (`commit_triage_with_decision_cancel`), and on revision replacement emit `old_decision --superseded_by--> new_decision` (`DecisionMutation::Supersede`). |
| **`inbox_decision_fw_health_*` ↔ `flywheel_binding`** (`inbox_for -> node:flywheel_binding:<id>`, `resolves`, `superseded_by`) | Human `decision.resolve` on `inbox_decision_fw_health_*` | Same verified Flywheel actuator: `create_task` -> accept health binding + queue scoped fix task; `snooze` -> defer binding + set `snoozed_until_ms`; `dismiss` -> reject binding (reversible via reopen). Advances `inbox` `answered -> resolved` (`decision.applied`) + `resolves` edge. | Clean health-run auto-resolution, dedup (`triage.rs`), or manual `flywheel.triage` cancels/supersedes the paired `inbox_decision_fw_health_*` and clears `waiting:*` / `attention:*` / `awaits` (including on its alert thread message if linked). |
| **`inbox_decision_fw_lane_*` ↔ lane state** (`target_ref = "lane:promote" \| "lane:submit"`, `metadata.dedup_key`) | Human `decision.resolve` on `inbox_decision_fw_lane_*` | Verified Flywheel actuator executes: `ping_lead` -> wake `role:lead` on alert thread (lane stays halted); `retry_lane` -> invoke `flywheel.control` kick/retry for the lane; `keep_paused` -> record intentional pause/hold on lane state node. Advances `inbox` `answered -> resolved` (`decision.applied`). | Lane stop clears or `flywheel.control` resumes/resolves the lane: cancels matching pending `inbox_decision_fw_lane_*` (`"lane stop cleared"`) and clears linked waits. |
| **`decision:v1` ↔ `policy:flywheel.protected_root_approvals`** (`inbox_for -> node:<task_id>`, `metadata.policy_grant`) | Human `Owner` chooses a `one_way` option carrying a typed `policy_grant` (`{ task_id, origin_message_id, roots, reason }`) | **Two-step RBAC-preserving commit** (required by `packages/services/src/rbac/protected_roots.rs`, which allows only direct `human:*` `Owner` for `core` grants, requires `origin_message_id` to be a pre-existing live, non-`origin:external_store` `message` node owned by a `human:*` principal matching the task's `origin_message_id` — not an agent-authored prompt `body.metadata.message_id`, and not `DEFAULT_HUMAN_PRINCIPAL` on multi-user stores — and forbids mutating `task_id`, `origin_message_id`, or `msg_owner` in the same commit as the policy node; a button-click decision lacking such a message must commit the human owner's approval `message` in a prior step): (1) human owner's single atomic commit writes the `ApprovalGrant` (`granted_by == caller`) to `policy:flywheel.protected_root_approvals` **and** transitions `inbox` to `answered` (leaving `task_id`, `origin_message_id`, and `msg_owner` untouched); (2) immediate idempotent follow-up commit clears only the matching external grant wait on the task (preserving unrelated `waiting:external:*` / `waiting:*` tags) and matching decision waits on `origin_message_id`, writes `inbox --resolves--> node:<task_id>`, and transitions `inbox` `answered -> resolved` (`decision.applied`). If step 1 fails RBAC/validation, the whole commit aborts (`inbox` stays `open`). If an option lacks a typed `policy_grant`, `inbox` remains `answered` (never `resolved`) until the grant exists. | Direct owner write/revocation on `policy:flywheel.protected_root_approvals`: reconciler checks open/answered protected-root decisions for `task_id`; when a matching grant is present, advances `answered -> resolved` (or cancels a still-`open` grant request as already satisfied) and clears the matching external grant wait. |
| **`cos.draft` / `cos.loop_run` ↔ `inbox`** (`inbox_for -> node:cos:draft:<id>`, `cos.staged_draft`, `resolves`) | `cos.control` (`approve_draft`, `reject_draft`, `edit_draft`, `cancel_run`) in `packages/cos/src/control.rs` | `approve_draft`/`reject_draft`/`edit_draft` already co-commit `cos.draft`, `inbox`, `cos.loop_run`, `cos_budget_ledger`, and (on approve) `cos.draft_execute` `agent_command` with `OneWayApproval`; `V1` also strips `waiting:*`, deletes `awaits`, emits `decision.resolved` + `wait.resolved`, and writes `inbox --resolves--> node:<draft_id>`. `cancel_run` must also cancel any active `pending_draft_id` and its `pending_human.inbox_id` (clearing `attention:*`/`waiting:*`/`awaits`) instead of only clearing the run's pointer fields. | Acting on a `cos.draft`-linked `inbox` node from Brief, Chat, or a custom view routes strictly through `cos.control` (`CMD_COS_CONTROL`, preserving `expected_payload_sha256`, `OneWayApproval`, `Directive` provenance, and `sender_and_assignee_only`). Generic `buildCanonicalDecisionRespondCommit` refuses direct bypass when `inbox_for` targets `cos.draft` or `body.command_id` is set. |
| **`cos.commitment` ↔ `cos.loop_run` / `task` / `inbox`** (`cos.tracks_commitment`, optional `inbox_for`, `resolves`) | `cos.commitment.update` sets `resolved_at_ms` or `snoozed_until_ms` | Updates canonical `cos.commitment` (`packages/cos/state/schemas/commitment.schema.json`); if resolved, cancels any open `inbox` linked via `inbox_for` and clears waits. CoS Cockpit projects external `task` / `inbox` / `flywheel_binding` nodes via `presents` (never copying them into `cos.commitment`). | Linked `task` or `cos.draft` explicitly referenced as the commitment's fulfillment completes: writes `src --resolves--> node:<commitment_id>` and sets `resolved_at_ms` only when marked auto-fulfilling; otherwise surfaces for human confirmation. |
| **Supersession** (`old --superseded_by--> new`) | `DecisionMutation::Supersede`, task dedup/supersede, or `flywheel_binding` revision replacement | Atomically writes `old --superseded_by--> node:<new_id>`, marks `old` `superseded` (`decision_status: "superseded"` / `superseded` tag), clears `old`'s `waiting:*`, `attention:*`, and `awaits` edges, and emits `decision.closed` / `wait.resolved`. | Views never show `old` in open queues; any `view_overlay` targeting `old` drops out of open filters immediately via the Case 1 canonical join. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

Note on `inbox_decision_fw_triage_*` / `health_*` external executors: when a
binding routes to an external executor (`door = "one_way"`), the emitted
decision option must carry `door: "one_way"` and its `decision.resolve` commit
must supply `OneWayApproval` before the Flywheel actuator dispatches it.

### 3.4 Canonical Snooze, Dismiss & Deduplication Rules

`state:<principal>:swarm.brief.default` (and all `state:*:swarm.brief.*`
non-empty `snoozed`/`dismissed` maps) is **removed** as a write target in
`packages/swarm/ui/channel_crud.ts`, matching `BriefOverlayValidator`
(`packages/swarm/src/brief_policy.rs`). Only deletion or empty clearing writes
remain permitted for legacy cleanup.

-   **Canonical field names (repository epoch-ms convention):**
    -   `snoozed_until_ms: Option<i64>` (positive epoch ms, `<= now_ms +
        MAX_BRIEF_SNOOZE_HORIZON_MS`, 365 days) — already present on
        `decision:v1` (`packages/services/src/decision.rs`), `task` decisions
        (`packages/tasks/src/types.rs`), `cos.{loop_run,draft,commitment}`
        schemas, `clients/web/components/decision_card.ts`, and
        `packages/flywheel/ui/flywheel_offline.ts`. `V1` exposes it uniformly
        on `task` (alongside existing `deferred_until_ms`), `flywheel_binding`
        (synced with `TriageState::Deferred`), and `message` wait notices.
        Clearing sets `null`.
    -   `dismissed_at_ms: Option<i64>` + `dismissed_rev: Option<u64>` (matching
        `dismissed_at_ms` in `packages/tasks/src/organize.rs` and
        `packages/swarm/src/brief_policy.rs`) — used **only** for reversible,
        revision-fenced dismissal of non-terminal attention notices (such as a
        blocked-task or standalone-message alert). A dismissal auto-resurfaces
        when a subsequent substantive mutation (new wait, status change, or
        `stage_entered_ms > dismissed_at_ms`) advances past `dismissed_rev`.
-   **No hidden-while-open decisions:** Dismissing an actionable entity maps to
    its real protocol verb, never a silent UI hide: `decision:v1` ->
    `decision.cancel`; `flywheel_binding` -> `flywheel.triage` (`reject`,
    reversible via `reopen`); `cos.draft` -> `cos.control` (`reject_draft`);
    `cos.commitment` -> `cos.commitment.update` (`resolved_at_ms`).
-   **Deduplication before hiding:** Every queue projection (including
    `buildBriefPayload` in `packages/swarm/ui/swarm_aux.ts` and
    `computeTaskSummaryCounts` in `packages/tasks/ui/index.ts`) MUST:
    1.  Exclude terminal `flywheel_binding` nodes (`exclude_tags:
        ["phase:landed", "phase:cancelled"]`, plus checking
        `execution_phase` not terminal and `triage_state.state === "pending"`).
    2.  Collect `coveredDecisionTasks` and `coveredDecisionBindings` from every
        open (`open` | `clarifying`) `inbox` decision using `outEdges` where
        `kind === "inbox_for"` (stripping `node:`), plus legacy fallback fields
        `body.task_id`, `body.target_ref`, and `body.metadata.binding_id`
        **before** applying `snoozed_until_ms` / `dismissed_at_ms` filtering.
        Snoozing a decision therefore keeps its covered `task` and
        `flywheel_binding` suppressed instead of un-hiding a duplicate card.
    3.  Fold the earliest active `snoozed_until_ms` / `deferred_until_ms` into
        `next_expiry_ms` so every view resurfaces the item on the same clock.

### 3.5 `packages/tasks/ui` Summary-Count Contract Parity

`computeTaskSummaryCounts` (`packages/tasks/ui/index.ts`) must emit the exact
wire keys consumed by `parseNeedsYouCounts` and `parseStageCounts` in the same
module (and eliminate duplicate/inflated counts):

-   **`needs_you_counts`:** `{ total, decision, review, triage, stalled }`
    (singular `decision` and `review`, matching `parseNeedsYouCounts`, with
    `total === decision + review + triage + stalled`).
-   **`stage_counts`:** `{ blocked, in_progress, in_review, approved,
    submitted, todo, needs_decision, done, cancelled }` (matching
    `parseStageCounts`; replacing `ready`, `running`, `review`, `done_30m`).
-   **Open-attention exclusions:** Exclude container tasks, parked tasks,
    deferred tasks (`deferred_until_ms > now`), snoozed tasks
    (`snoozed_until_ms > now`), and actively dismissed notices from open
    `attention`, `needs_you_counts`, and `tone === "danger"` (including when
    `status === "needs_decision"` or `status === "blocked"`). Count `review`
    only for viewer-actionable `in_review` leaves (not every autonomous
    `in_review` task).
-   **Cross-surface dedup & halted-lane collapse:** Exclude `triage` items and
    `task` decision/owner-blocked rows already covered by an open `inbox`
    decision (via Section 3.4) so one health finding is never counted in both
    `decision` and `triage`. When `lane:promote` or `lane:submit` is halted or
    paused, `approved`/`submitted` tasks queued behind that lane stay in
    `stage_counts.{approved,submitted}` and collapse into the single lane-stop
    item's `blocks_count` rather than incrementing `stalled` individually.

### 3.6 Loop Prevention, Idempotency & Provenance

-   Every `AfterCommitHandler` derives a deterministic `client_op_id` from
    `(handler_name, source_node_id, source_version)` and returns a no-op when
    the target is already in the desired state or already carries the matching
    `resolves` / `superseded_by` edge.
-   Propagation commits never re-emit the triggering event kind and remain
    bounded well below `DEFAULT_MAX_COMMIT_DEPTH = 16`
    (`packages/store/src/hooks.rs`).
-   Events or nodes carrying `CommitProvenance::UntrustedData` (or non-human
    callers lacking a verified canonical verdict/decision edge) cannot trigger
    decision actuation, `wait.clear` with `cancel_linked_decision`,
    `cos.control`, or `policy:*` writes.

## 4. Disjoint Implementation Plan (`V1` / `V2` / `V3`)

The three slices below have pairwise-disjoint file sets and zero `core/` or
`packages/store/` edits. Note: `imp/src/builtins.rs` sits in the protected
`imp/` root and requires `IMPROMPTU_OWNER_APPROVED_CORE=1` for its two
registration lines in `V1`.

### `V1` — Protocol Edge Propagation & Canonical Snooze/Dismiss (Rust)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Area | Exact files | Changes |
|---|---|---|
| `services` | `packages/services/src/inbox.rs`, `packages/services/src/decision.rs`, `packages/services/src/contracts/arch.rs`, `packages/services/src/rbac/protected_roots.rs` (read-only contract; add helper only if needed), `packages/services/tests/inbox_policy_test.rs`, `packages/services/tests/arch_ratchet_test.rs` | Add `flywheel_binding` and `cos.commitment` to `INBOX_SUBJECT_NODE_KINDS`; register `resolves` edge schema and extend `superseded_by` to `inbox`/`flywheel_binding`; update `CANONICAL_SHARED_EDGES` (`inbox_for`, `awaits`, `resolves`) and `BANNED_EDGE_ALIASES` (`("supersedes", "superseded_by")`); emit `superseded_by` on `DecisionMutation::Supersede`; add typed `policy_grant` two-step co-commit helper preserving `protected_roots.rs` owner-only and no-same-commit-`task`/`origin_message` invariants; enforce `snoozed_until_ms` bounds on `decision.snooze`. |
| `swarm` | `packages/swarm/src/waiting.rs`, `packages/swarm/src/waiting_sync.rs`, `packages/swarm/src/edges.rs`, `packages/swarm/src/schema.rs`, `packages/swarm/plugin.toml`, `packages/swarm/tests/waiting_test.rs` | Align `INBOX_SUBJECT_NODE_KINDS`; clear linked Chat `message` waits (`waiting:human:*`, `attention:decision`, `awaits`, `wait.resolved`, `resolves`) on `decision.answered`/`decision.resolved`/`decision.closed`; enforce `wait.clear` linked-decision guard (fail-closed `409` vs explicit human `cancel_linked_decision: true`); clear `waiting:role:reviewer` (and reviewer-specific waits) on `task.thread_id` messages on `task.reviewed` (`changes`/quorum), `approved`, and terminal status; allow `snoozed_until_ms` / `dismissed_at_ms` / `dismissed_rev` on `message` wait notices. |
| `flywheel` | `packages/flywheel/src/triage.rs`, `packages/flywheel/src/triage_reconcile.rs`, `packages/flywheel/src/health_findings.rs`, `packages/flywheel/src/command_handlers.rs`, `packages/flywheel/src/lib.rs`, `packages/flywheel/plugin.toml`, `packages/flywheel/tests/command_handlers_test.rs`, `packages/flywheel/tests/flywheel_test.rs`, `packages/flywheel/tests/health_test.rs` | Align `INBOX_SUBJECT_NODE_KINDS` and emit `inbox_for -> node:flywheel_binding:<id>` on `triage`/`health` decisions; register `flywheel.triage` command handler and `FlywheelDecisionAfterCommitHandler` executing all 9 option IDs across `inbox_decision_fw_{triage,health,lane}_*` (plus `other_direction` -> stay `answered` + wake `role:lead`, `one_way` approval check for external executors, `answered -> resolved` + `decision.applied`, plus `resolves` for `triage`/`health`); strip `triage:pending` on `phase:landed`/`phase:cancelled`; emit `superseded_by` on decision replacement; sync `snoozed_until_ms` with `TriageState::Deferred`. |
| `tasks` | `packages/tasks/src/types.rs`, `packages/tasks/src/schema.rs`, `packages/tasks/src/engine/lifecycle.rs`, `packages/tasks/src/after_commit.rs`, `packages/tasks/src/command_handlers.rs`, `packages/tasks/plugin.toml`, `packages/tasks/tests/tasks_test.rs`, `packages/tasks/tests/command_handlers_test.rs` | Add top-level `snoozed_until_ms`, `dismissed_at_ms`, `dismissed_rev` to `task` schema; cancel open `inbox_for`-linked `decision:v1` nodes when a task enters terminal status; reconcile `policy:flywheel.protected_root_approvals` grant follow-up (clear matching external grant wait and advance `answered -> resolved`); expose `task.transition` / `task.snooze` helpers keeping `body.status` and `status:*` tags synchronized. |
| `cos` | `packages/cos/src/control.rs`, `packages/cos/src/pump.rs`, `packages/cos/src/lib.rs`, `packages/cos/package.toml`, `packages/cos/tests/loop_engine_test.rs`, `packages/cos/tests/cockpit_and_reactions_test.rs` | Expose `CommandHandler` for `CMD_COS_CONTROL` (`cos.control`) and `cos.commitment.update`; in `handle_cos_control`, clear `waiting:*` + `awaits`, emit `decision.resolved` + `wait.resolved`, and write `resolves` on draft resolution; in `CancelRun`, cancel active `pending_draft_id` and `pending_human.inbox_id`; cancel open `inbox_for` decisions when `cos.commitment` resolves. |
| `imp` (wiring only) | `imp/src/builtins.rs` | Register `FlywheelDecisionAfterCommitHandler` in `build_default_builtin_after_commit_registry` and `cos.control` / `cos.commitment.update` command handlers (feature-gated on `pkg-flywheel` / `pkg-cos`; `flywheel.triage` is registered through the existing `register_flywheel_command_handlers` call). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**`V1` behavioral test oracles:**

1.  Resolving/cancelling a `decision:v1` clears `waiting:*`,
    `attention:decision`, and `awaits` on both `inbox` and its linked Chat
    `message` and writes `resolves` (on answer/resolve); bare `wait.clear` on
    the message fails closed with `decision_id`, while
    `cancel_linked_decision: true` cancels the decision without setting
    `chosen_option_id`.
2.  Each of the 9 `inbox_decision_fw_{triage,health,lane}_*` option IDs mutates
    its binding/lane once, emits `decision.applied` (plus `resolves` for
    `triage` and `health` bindings), and is a no-op on replay;
    `other_direction` stays `answered`; triaging a binding to
    `landed`/`cancelled` strips `triage:pending` and cancels/supersedes its
    decision with `superseded_by`.
3.  `task.reviewed` (`changes` or quorum) and terminal `task` transitions clear
    `waiting:role:reviewer` and `awaits` on all `task.thread_id` messages;
    `task.reviewed` exiting `in_review` resolves pending `review_request` inbox
    nodes, while terminal `task` transitions cancel open `inbox_for`-linked
    `decision:v1` nodes; spoofed non-human events are rejected.
4.  Owner `policy_grant` step 1 atomically commits `ApprovalGrant` +
    `decision_status = "answered"` without touching `task_id` or
    `origin_message_id` (non-owner `core` grant aborts cleanly, leaving
    `inbox` `open`); step 2 clears only the task's matching external grant wait
    (preserving unrelated waits) and moves `inbox` to `resolved`.
5.  `cos.control` `approve_draft`/`reject_draft`/`edit_draft` clears inbox
    `waiting:*`/`awaits` and writes `resolves`; `cancel_run` closes the pending
    `cos.draft` and linked `inbox` node; `l2_sibling_dep_edges == 0` and
    `core/` diff is empty.

### `V2` — View Construction & `presents` Overlay Runtime (TS/UI + ViewSpec)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Area | Exact files | Changes |
|---|---|---|
| `views` | `packages/views/plugin.toml`, `packages/views/src/model.rs`, `packages/views/src/model/overlays.rs`, `packages/views/src/schema.rs`, `packages/views/src/lifecycle/overlays.rs`, `packages/views/src/validate/spec.rs`, `packages/views/tests/views_m3_test.rs`, `packages/views/tests/policy_test.rs`, `packages/views/ui/views_host.ts`, `packages/views/ui/views_model.ts`, `packages/views/ui/views_types.ts`, `packages/views/ui/tests/views.test.ts`, `packages/views/ui/tests/views_cdp.test.ts` | Add `ViewOverlayBody` (`view_overlay`), `EDGE_KIND_PRESENTS` (and `"presents"` in `plugin.toml` `owns_edges`), `ViewsPolicy` forbidden-key/tag & `source_rev` CAS checks, overlay CRUD, `ViewSpec` `presents` + `binding` validation, and reactive SSE left-join + stale indicator + `dispatchProtocolVerb` wiring in `views_host.ts`. |
| `ui` runtime & validators | `clients/web/manifest/src/views_model.rs`, `clients/web/manifest/src/views_validate/spec.rs`, `clients/web/manifest/tests/manifest_validator_test.rs`, `clients/web/src/surface_verify.rs`, `clients/web/src/view_compiler.rs`, `clients/web/src/ui_construct.rs`, `clients/web/skills/construct-view/scripts/validate_view.py`, `clients/web/core/commands.ts`, `clients/web/core/mount.ts`, `clients/web/components/decision_card.ts`, `clients/web/tests/commands.test.ts`, `clients/web/tests/decision_card.test.ts`, `clients/web/tests/view_spec_and_frame_test.rs` | Keep 1:1 `ViewSpec` `presents` and `ViewActionSpec.binding` (`{ target_ref, verb, params, expected_rev }`) parity across all four validators (including `validate_view.py`); compile `$overlay` + stale marker in `view_compiler.rs` and `mount.ts`; add `dispatchProtocolVerb` in `clients/web/core/commands.ts`; extend `buildCanonicalDecisionRespondCommit` to co-commit owner `policy_grant` (step 1), include linked-message wait cleanup when safe, and refuse direct bypass on `cos.draft`-linked `inbox` nodes; regenerate `dist/*.js` via `./clients/web/scripts/build_frontend.sh`. |
| `swarm/ui` | `packages/swarm/ui/channel_crud.ts`, `packages/swarm/ui/swarm_aux.ts`, `packages/swarm/ui/brief.ts`, `packages/swarm/ui/brief_detail.ts`, `packages/swarm/ui/waiting.ts`, `packages/swarm/ui/tests/brief.test.ts`, `packages/swarm/ui/tests/brief_cdp.test.ts`, `packages/swarm/ui/tests/swarm_direct.test.ts`, `packages/swarm/ui/tests/waiting.test.ts` | Replace `state:${principal}:swarm.brief.default` writes with canonical `decision.snooze` / `decision.cancel` / `task.snooze` / `flywheel.triage` / `cos.control` verbs; fix `POST /api/nodes/:id/waiting` (`attention:*`, `DeleteEdge(awaits)`, `wait.resolved`, linked-decision guard); route Chat `Clear wait` on decision-linked messages to the decision controls; fix `/api/brief` `exclude_tags` + `execution_phase`/`triage_state` check + `inbox_for` and `flywheel_binding` dedup **before** hiding snoozed/dismissed items; sync `PATCH /api/tasks/:id` with `task.transition`. |
| `tasks/ui` | `packages/tasks/ui/index.ts`, `packages/tasks/ui/tasks_model.ts`, `packages/tasks/ui/tests/tasks_direct_store.test.ts`, `packages/tasks/ui/tests/tasks_board.test.ts`, `packages/tasks/ui/tests/tasks_views_cdp.test.ts` | Align `computeTaskSummaryCounts` with `parseNeedsYouCounts` and `parseStageCounts` (Section 3.5); exclude parked, deferred, snoozed, dismissed, and container items from open attention; dedup `inbox_for`-covered rows; collapse tasks queued behind a halted lane into `blocks_count`; route decision/snooze/transition buttons through `dispatchProtocolVerb`. |
| `flywheel/ui` | `packages/flywheel/ui/views/flywheel.view.json`, `packages/flywheel/ui/flywheel_offline.ts`, `packages/flywheel/ui/index.ts`, `packages/flywheel/ui/tests/flywheel.test.ts`, `packages/flywheel/ui/tests/flywheel_cdp.test.ts` | Add `exclude_tags: ["phase:landed", "phase:cancelled"]` to `attention` source; honor canonical `snoozed_until_ms`; route triage/snooze/lane controls through `flywheel.triage` / `flywheel.control` via `dispatchProtocolVerb`. |
| `cos/ui` | `packages/cos/ui/cos.view.json`, `packages/cos/ui/cos_api.ts`, `packages/cos/ui/cos_model.ts`, `packages/cos/ui/cos_cockpit.ts`, `packages/cos/ui/tests/cos_ui.test.ts`, `packages/cos/ui/tests/cos_cdp.test.ts` | Project external canonical items with `presents` bindings (no copied status); route draft/run/commitment actions through `dispatchProtocolVerb` (`cos.control`, `cos.commitment.update`); honor canonical `snoozed_until_ms` and `resolved_at_ms`. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**`V2` behavioral test oracles:**

1.  All four `ViewSpec` validators and `ViewsPolicy` reject every forbidden key
    and tag in Section 2.2 (top-level, nested, and via `PatchNode`), reject
    `view_overlay -> view_overlay` chains, and reject `source_rev !=
    canonical.version` on commit.
2.  In `views_host.ts` / `mount.ts` (unit + CDP), bumping `canonical.version`
    past `overlay.source_rev` marks `$overlay.stale = true` on the same SSE
    frame while keeping 0 LLM calls; transitioning the canonical node to
    `done` or deleting/hiding it removes the overlay row immediately;
    `<imp-confirm-gate>` renders canonical text, not `overlay.display`.
3.  `dispatchProtocolVerb` rejects `target_ref = "view_overlay:*"`, pins
    `Precondition::NodeVersion` to live `expected_rev`, surfaces `409` without
    overwriting, and blocks mutating verbs on tainted views.
4.  Brief emits zero writes to `state:*:swarm.brief.default`, hides
    `phase:landed` + `triage:pending` zombies, deduplicates `inbox_for`-linked
    tasks and `flywheel_binding`s even when the decision is snoozed, and
    `parseNeedsYouCounts(computeTaskSummaryCounts(...).needs_you_counts)` +
    `parseStageCounts(...stage_counts)` round-trip losslessly with parked,
    deferred, snoozed, and container rows excluded from `attention` and
    `oss_cross_plugin_ts_imports == 0`.

### `V3` — Cross-View E2E Consistency Suite & Skills

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Area | Exact files | Changes |
|---|---|---|
| Cross-view E2E tests | `clients/web/tests/canonical_view_state.test.ts` (new), `clients/web/tests/canonical_view_state_cdp.test.ts` (new), `imp/tests/canonical_view_state_e2e_test.rs` (new, `imp/` protected root) | Full matrix over one live Store + SSE proving that acting in **any** of Chat, Brief, Tasks, Flywheel, CoS Cockpit, or a custom LLM-created `imp.view@1` `presents` view updates **every** other view consistently (resolve, cancel, snooze/unsnooze + expiry, `flywheel.triage` ↔ `inbox_decision_fw_*` all 3 scopes, `task.review` clearing thread `waiting:role:reviewer`, owner `policy_grant` two-step commit, `cos.control` draft approve/reject & `cancel_run`, `source_rev` staleness, and `ScopeToken` revocation hiding overlays). |
| `construct-view` skill | `clients/web/skills/construct-view/SKILL.md`, `clients/web/skills/construct-view/references/data-modeling.md`, `clients/web/skills/construct-view/references/grammar-and-lifecycle.md`, `clients/web/skills/construct-view/scripts/scaffold_view.py` | Instruct LLMs to emit `view_overlay` / `presents` (`ref` + `source_rev`) and `binding: { target_ref, verb, params, expected_rev }` instead of copying `status`/`decision`/`triage_state`/`waiting` into `view_record` or custom handlers; add a `presents` scaffold option in `scaffold_view.py` (staying within the `SKILL.md` byte budget checked by `tools/verify/doctor.sh`). |
| `design-ui` skill & spec sync | `clients/web/skills/design-ui/SKILL.md`, `clients/web/skills/design-ui/references/copy-and-verbs.md`, `clients/web/skills/design-ui/references/anti-patterns.md`, `clients/web/skills/design-ui/references/purposes/triage-and-decisions.md`, `specs/brief.md` | Document the canonical verb table, stale-overlay affordance, `dismiss` -> real protocol verb mapping (no hidden-while-open decisions), and anti-pattern against copied lifecycle fields in LLM-massaged views; update `specs/brief.md` to drop retired `POST /api/brief/actions` overlay-mutation prose and link to this spec. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**`V3` behavioral test oracles:**

1.  Every cell of the `6 surfaces × {resolve, snooze, dismiss/cancel}` E2E
    matrix converges to identical canonical node state, zero ghost overlays,
    zero stale `waiting:*`/`awaits` edges, and matching open-attention counts
    across Chat, Brief, Tasks, Flywheel, CoS Cockpit, and a custom `presents`
    view (including after full page reload).
2.  `scaffold_view.py` output passes `validate_view.py` and
    `clients/web/manifest`'s `validate_view_spec`; `tools/verify/doctor.sh --strict`
    (including `SKILL.md` byte-budget and `specs-index-sync` gates) and
    `tools/verify/pre_push_audit.sh` exit `0`.

## 5. Must-Handle Edge Cases & Non-Goals

### Must-Handle Edge Cases

-   **Concurrent action in two views:** Both carry `expected_rev` pinned to
    `Node.version`; the first commits, the second gets `409`, refreshes via
    SSE/read, and shows the already-resolved canonical state without double
    dispatch.
-   **Bare `Clear wait` on a decision-linked message:** Never silently picks an
    option and never leaves Chat cleared while Brief stays open; fails closed
    unless the human explicitly passes `cancel_linked_decision: true`.
-   **Snoozing a decision that covers a task or binding:** Coverage sets are
    built before snooze/dismiss filtering, so neither the task nor the binding
    pops back up as a duplicate while the decision is snoozed.
-   **Deleted, out-of-scope, or `sender_and_assignee_only` target:** The
    canonical-driven left join suppresses the `view_overlay` on render, and
    `ViewsPolicy` blocks shared persisted overlays over restricted targets
    (Section 2.3) so overlays never leak existence or stale prose across
    `ScopeToken` or RBAC boundaries.
-   **`protected_roots.rs` same-commit constraint:** Step 1 co-commits only the
    `inbox` decision and `policy:flywheel.protected_root_approvals`; mutating
    `task_id`, `origin_message_id`, or `msg_owner` in step 1 is denied by RBAC
    and belongs strictly in step 2.
-   **`cos.draft` approval from outside CoS Cockpit:** Always delegates to
    `cos.control` with `expected_payload_sha256` and `OneWayApproval`; a
    modified draft payload fails closed on digest mismatch.
-   **Freeform `other_direction` on Flywheel decisions:** Leaves
    `decision_status = "answered"` and wakes `role:lead` rather than guessing a
    binding mutation.
-   **Legacy zombie bindings:** Existing nodes carrying both `phase:landed` (or
    `phase:cancelled`) and `triage:pending` are excluded on read in `V2` and
    prevented/cleaned on write in `V1`.

### Non-Goals

-   Forcing all users into a single unified inbox or removing Chat, Tasks,
    Flywheel, Brief, CoS Cockpit, or custom views.
-   Adding any `core/` LOC, new `PackageManifest` keys, or domain-specific
    lifecycle logic inside `packages/store/` or `packages/store_http/`.
-   Automatically invoking an LLM on SSE updates to re-massage stale
    `view_overlay` prose (re-massaging is always lazy and opt-in).
-   Minting a duplicate `supersedes` wire edge alongside existing
    `superseded_by`, or replacing `Node.version` with a second revision field.
