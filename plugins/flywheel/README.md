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
    resolutions (`already_shipped`, `no_code`, `duplicate`, `wontfix`), and
    non-code tasks.
-   **`WorkspaceCleaner` (`group = "cleanup"`, `scope = "store"`,
    `kind = "policy"` + `flywheel_cleanup` tool / `flywheel/cleanup` RPC,
    `src/cleanup.rs`)**: Reaps finished ephemeral task workers (never standing
    or active-task workers), removes completed task workspaces strictly confined
    under `workspace.root` only after verifying zero uncommitted/untracked
    changes (preserving dirty workspaces with a structured `preserved_dirty`
    report), and prunes closed-task scratch directories under `tmp_prefixes`
    with no live holder PIDs past `tmp_grace_secs`.
-   **Bundled skill (`plugins/flywheel/skills/flywheel/`)**:
    -   `skills/flywheel/SKILL.md`: Unified fast-landing CL, risk-tiered `1/1`
        review, dev-to-main visual promotion, eval-harvest, self-cleanup, and
        Impromptu harness/plugin/UI architecture contract.
    -   `skills/flywheel/references/`: Progressive-disclosure subsystem docs
        (`kernel.md`, `store.md`, `swarm.md`, `ui.md`, `ui-architecture.md`,
        `ui-feature-map.md`).
