# `packages/flywheel/` (`impromptu_flywheel`)

OSS-pure fast-landing change flywheel, fail-closed `Store` landing gate,
automatic & on-demand worker, per-agent state-dir, workspace, and scratch
self-cleanup, and the unified `flywheel` Impromptu development & UI skill
(`skills/flywheel/SKILL.md` + `skills/flywheel/references/`).

## Architecture

-   **Declarative `[flywheel]` config (`src/config.rs`)**: Leaf-mergeable via
    `impromptu_core::stack::merge_config_leaf_keys` with strict typed validation
    (`#[serde(deny_unknown_fields)]`, zero silent `.unwrap_or_default()`) across
    `workspace`, `verify`, `landing`, `promotion`, and `cleanup` sub-tables.
    Downstream `[[stack]]` layers can override individual leaves (such as
    `promotion.dev_url` or `landing.submit_cmd`) without repeating sibling
    defaults.
-   **`LandingGate` (`group = "landing_gate"`, `scope = "store"`,
    `kind = "policy"`, `src/landing_gate.rs`)**: Fail-closed
    `store.commit.before` hook that vetoes transitioning a code task to
    `status:done` when `pending_cl` lacks a verified `submitted_cl`, or when
    `require_dev_gate && promotion.dev_url.is_some()` and a repo-code task lacks
    a `dev_verified` receipt/tag. Cleanly allows `hold_pending`, exempt
    resolutions (`already_shipped`, `superseded`, `no_code`, `duplicate`,
    `wontfix`), and non-code tasks.
-   **`WorkspaceCleaner` (`group = "cleanup"`, `scope = "store"`,
    `kind = "policy"` + `flywheel_cleanup` tool / `flywheel/cleanup` RPC,
    `src/cleanup.rs`)**: Reaps finished ephemeral task workers (never standing
    or active-task workers), removes completed task workspaces strictly confined
    under `workspace.root` only after verifying zero uncommitted/untracked
    changes (preserving dirty workspaces with a structured `preserved_dirty`
    report), and prunes closed-task scratch directories under `tmp_prefixes`
    with no live holder PIDs past `tmp_grace_secs`.
-   **Portable UI asset overlay helpers (`src/ui_assets.rs`)**: Fail-closed
    UI-asset and non-runtime docs-only path classifiers,
    `clients/web/dist/asset_manifest.json` canonical-hash & digest verification,
    allowlisted staging (rejecting symlinks and `clients/web/dist/embedded_assets.in`),
    atomic POSIX symlink swap, and `.ui-assets.lkg` rollback, parameterized over
    `plugin_roots` (defaulting to `["packages"]`).
-   **Portable VCS `diff_stat` (`src/diff_stat.rs`)**: Strict hunk-counted
    `--git` diff parser, `git` and `jj` working-tree/revision collectors, and
    pure classifier that excludes regular generated `dist/` outputs (including
    `clients/web/dist/asset_manifest.json`) from `non_test_lines` and `total_lines`,
    exposes `generated_dist_lines`, preserves all paths in `files`, and counts
    orphan `dist/`-only diffs (zero changed hand-authored non-test UI source
    lines) in `non_test_lines` / `total_lines` without zeroing them on the wire.
-   **One-shot ephemeral `ui-fast` & CLI (`src/ui_fast.rs`)**: Callable via
    `impromptu-flywheel ui-fast` / `impromptu-flywheel diff-stat`. Rejects
    non-pure-UI and orphan `dist/`-only diffs,
    runs `node clients/web/tools/build_ui.mjs`, verifies deterministic `dist/` output,
    `tsc --noEmit`, affected fast UI unit + `clients/web/tests/invariants*.test.ts`
    suites, and an isolated `127.0.0.1:0` UI server + headless CDP capture
    (`clients/web/scripts/cdp_capture.ts`) in parallel with zero shared stage-lock
    contention, emitting a compact JSON/text receipt.
-   **Bundled skill (`packages/flywheel/skills/flywheel/`)**:
    -   `skills/flywheel/SKILL.md`: Unified fast-landing CL, risk-tiered `1/1`
        review, dev-to-main visual promotion, eval-harvest, self-cleanup, and
        Impromptu harness/plugin/UI architecture contract.
    -   `skills/flywheel/references/`: Progressive-disclosure subsystem docs
        (`kernel.md`, `store.md`, `swarm.md`, `ui.md`, `ui-architecture.md`,
        `ui-feature-map.md`, `operations.md`).
-   **Repo-generic Project Health Engine (`src/health.rs`)**: Configurable
    `[[flywheel.health.suites]]` runner (`run_command_pgid` on `check_cmd`),
    typed `HealthReport` parser, monotonic `LandingGate` ratchet for
    `gate = "blocking"` suites, cron + `trigger_paths` scheduler, fingerprinted
    Human Triage Gate emitter (`gate = "triage"`, zero duplicate finding
    storms), `flywheel_health_snapshot` Store history, `flywheel_health_run` /
    `flywheel_health_status` tools & RPCs, and the **Project Health Scorecard**
    on `/?view=flywheel` (`/api/flywheel/health`).

## Scoped `imp/` Protected-Root Grants (`MergeTrain`)

`tools/verify/doctor.sh` blocks pending edits under `core/` and `imp/` by
default.
`IMPROMPTU_OWNER_APPROVED_IMP=1` unlocks pending edits strictly under `imp/`
(never `core/`, and never skipping VCS-check errors);
`IMPROMPTU_OWNER_APPROVED_CORE=1` stays unchanged.
`tools/verify/pre_push_audit.sh` has no separate protected-root gate and
inherits
both variables into its child `doctor.sh` call.

For automated `MergeTrain` landing (`src/merge_train/shell.rs`), store
per-task grants in `policy:flywheel.protected_root_approvals` with strict
`tags = ["kind:policy"]`, enforced on write by `Rbac`
(`packages/services/src/rbac/protected_roots.rs`) and re-validated on read:

-   **Who may write:** A direct `human:*` `Owner` (non-`request` provenance), a
    tenancy-configured human `Admin` (both requiring absent, `null`, or
    self-matching `initiating_principal`), or a standing `role:lead` agent
    (unowned team agents only on multi-user stores; not ephemeral forks,
    `role:pm`, workers, reviewers, `Member`, `Guest`, `system`, or `store`) may
    add, edit, or revoke `roots = ["imp"]` entries. Adding, editing, or removing
    `core` entries (and deleting the policy node) is strictly direct-`human:*`
    `Owner`-only.
-   **Verified origin:** Every added or changed entry must set `granted_by` to
    the caller and cite a live `task` whose `origin_message_id` matches an
    existing `human:*`-owned `message` node (neither tagged
    `origin:external_store`; optional `reason` `<= 512` bytes and non-negative
    `granted_at_ms`; unknown fields are rejected). The origin message owner's
    actor node may be absent on single-user stores, while deleted, revoked, or
    unreadable actor nodes fail closed in both modes. On multi-user stores,
    `human:owner` is rejected case-insensitively and the origin owner must be an
    active `Owner` for any grant containing `core` or an active `Owner`/`Admin`
    for `imp`-only grants (strictly a live `role:owner` tag, never `role:admin`,
    on empty-roster `store:meta`-only stores); writes reject same-commit
    mutations to the origin owner's actor node or `store_members` row, and
    unchanged grants may still be kept verbatim or pruned after demotion or
    revocation while `MergeTrain` denies them on read.
-   **Zero piggybacking & cache isolation:** `MergeTrain` exports
    `IMPROMPTU_OWNER_APPROVED_IMP=1` to `pre_submit_verify_cmds` only when
    every stacked task touching `imp/` holds a valid `imp` grant (and
    `IMPROMPTU_OWNER_APPROVED_CORE=1` only when every `core/`- and
    `imp/`-touching task holds its matching grant). Tasks without exact
    reported `changed_files` must hold every unlocked root, ambient overrides
    are cleared when ungranted, and active overrides partition `ProofReceipt`
    cache keys.

Grant `imp/`-only approval in one `node_put` commit (for example, `task-434`
and `specs/service-topology.md` `S1`–`S5` tasks that touch `imp/` with zero
`core/` edits), passing `expected_version` and keeping prior entries (including
any `core` grants) verbatim on updates:

```json
{
  "id": "policy:flywheel.protected_root_approvals",
  "tags": ["kind:policy"],
  "body": {
    "schema_version": 1,
    "grants": [
      {
        "task_id": "task-434",
        "origin_message_id": "<task-434-human-origin-msg-id>",
        "roots": ["imp"],
        "granted_by": "agent:lead",
        "reason": "Owner-approved imp/ CLI changes (0 LOC in core/)"
      },
      {
        "task_id": "<topology-s1-to-s5-task-id>",
        "origin_message_id": "<topology-human-origin-msg-id>",
        "roots": ["imp"],
        "granted_by": "agent:lead",
        "reason": "Owner-approved service-topology S1-S5 imp/ slice"
      }
    ]
  }
}
```
