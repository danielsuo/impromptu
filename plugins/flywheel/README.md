# `plugins/flywheel/` (`impromptu_flywheel`)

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
    `ui/dist/asset_manifest.json` canonical-hash & digest verification,
    allowlisted staging (rejecting symlinks and `ui/dist/embedded_assets.in`),
    atomic POSIX symlink swap, and `.ui-assets.lkg` rollback, parameterized over
    `plugin_roots` (defaulting to `["plugins"]`).
-   **Portable VCS `diff_stat` (`src/diff_stat.rs`)**: Strict hunk-counted
    `--git` diff parser, `git` and `jj` working-tree/revision collectors, and
    pure classifier that excludes regular generated `dist/` outputs (including
    `ui/dist/asset_manifest.json`) from `non_test_lines` and `total_lines`,
    exposes `generated_dist_lines`, preserves all paths in `files`, and counts
    orphan `dist/`-only diffs (zero changed hand-authored non-test UI source
    lines) in `non_test_lines` / `total_lines` without zeroing them on the wire.
-   **One-shot ephemeral `ui-fast` & CLI (`src/ui_fast.rs`)**: Callable via
    `imp flywheel ui-fast` / `imp flywheel diff-stat` (and
    `impromptu-flywheel`). Rejects non-pure-UI and orphan `dist/`-only diffs,
    runs `node ui/tools/build_ui.mjs`, verifies deterministic `dist/` output,
    `tsc --noEmit`, affected fast UI unit + `ui/tests/invariants*.test.ts`
    suites, and an isolated `127.0.0.1:0` UI server + headless CDP capture
    (`ui/scripts/cdp_capture.ts`) in parallel with zero shared stage-lock
    contention, emitting a compact JSON/text receipt.
-   **Bundled skill (`plugins/flywheel/skills/flywheel/`)**:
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
