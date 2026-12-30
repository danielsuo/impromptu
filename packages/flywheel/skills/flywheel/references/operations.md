# Flywheel Runbooks, Primitives & Coupling Matrix

On-demand operational detail for [`../SKILL.md`](../SKILL.md).

## 1. `MergeTrain`, `PromoteTrain`, `LandingGate` & Eval Harvest

`packages/flywheel` exclusively owns post-approval landing and feedback-to-task
intake (no fixed-cadence batching; `packages/feedback` only persists/lists
`feedback` nodes):

1.  **Submit & verify (`MergeTrain`)**: Fold non-blocking review notes (re-check
    if bytes changed), submit via `[flywheel.landing].submit_cmd`, and verify
    the landed revision out-of-band via `verify_submitted_cmd` (passing task and
    revision IDs via env vars, never shell interpolation).
2.  **Promote (`PromoteTrain`)**: When `[flywheel.promotion].dev_url` is set,
    complete §4.2 and record `dev_verified` before `status:done`.
3.  **Fail-closed `LandingGate` (`store.commit.before`)**: Pure in-Store `O(1)`
    gate (Axiom 2) blocking `status:done` on failing cached health/landing state
    — unresolved pending change (unless `hold_pending` or resolution in
    `already_shipped | superseded | no_code | duplicate | wontfix`) or active
    `require_dev_gate` lacking `dev_verified`. Close superseded,
    already-shipped, and duplicate tasks as `status:done` with their explicit
    `resolution` (plus optional `superseded_by` replacement task link) — never
    park them in `status:blocked` (workers still submit `already_shipped` claims
    through `status:in_review`).
4.  **Eval harvest**: On `status:done` with a landed revision after `>= 1`
    reviewer `changes` round, user correction, or non-trivial debugging loop,
    invoke `[flywheel.landing].eval_extract_cmd` when configured.
5.  **Isolated Lane 3 UI fast-deploy & pre-warmed workspaces** (strictly scoped
    by `FlywheelConfig::is_task_in_scope`; never acquires Lane 1 `submit_lock`,
    Lane 2 `promote_lock`, `.promoter_deploy.lock`, or `dev_stage_lease.json`):
    -   *Option A (`ui_fast_lane = "express"`)*: Routes eligible `status:todo`
        pure-UI tasks with tag `ui-fast` and a compact `[ui-fast]` prompt block,
        verifies `diff_stat` + lock-free ephemeral `ui-fast`, pairs with
        `[swarm.review_fast_track]` (or `1/1` review), and submits approved
        pure-UI tasks on Lane 3 without contending with `Batch K` / `Batch K+1`
        (non-UI diffs set `ui_fast_fallback = true` and wake Lane 1).
    -   *Option B (`ui_fast_lane = "optimistic"`)*: Applies verified pure
        `.css`/`.ts` diffs (`<= ui_overlay_max_source_lines`, max `80`) onto
        `UiOverlayStack` (`ui_overlay_root` or `IMP_UI_ASSETS_ROOT`) with
        `/readyz` auto-rollback, optional `upload_draft_cmd`, TTL expiry
        (`ui_overlay_ttl_secs`), single-patch `revert` on `requests_changes` /
        `fast_track_invalidated` / upload / submit failure, and automatic
        `reconcile` on `@HEAD` advance (conflicts/ineligible diffs fall back to
        Option A).
    -   *Pre-warmed `@HEAD` pool (`[flywheel.workspace].prewarm_pool_size`)*:
        Maintains clean `git worktree` / `jj workspace` / custom-hook slots
        (`sync_cmd`, `prewarm_root`, `prewarm_ttl_secs`), assigns
        `workspace_id` + `workspace_path` to in-scope `todo` tasks, invalidates
        or refreshes stale/expired slots, and quarantines dirty slots when
        `preserve_dirty = true` (CLI:
        `imp flywheel` subcommands `ui-lane`, `ui-overlay`, `prewarm`,
        `capture`, `tree-digest`, `proof`, and `lkg`).

## 2. Automatic & On-Demand Self-Cleanup (`Cleanup` / `flywheel_cleanup`)

Runs on `store.commit.after` at `status:done` and via `flywheel_cleanup`
(`dry_run: true`):

-   **Scoped workers & state dirs**: Retires finished scoped workers on terminal
    tasks and deletes `<agent_state_root>/<worker_id>/` (canonicalized inside
    `[flywheel.cleanup].agent_state_root`, zero symlink escapes), preserving
    standing agents, active task owners, and directories with live holder PIDs.
-   **Verified-clean workspaces**: Deletes isolated workspaces (and cold build
    dirs) only when canonicalized inside `[flywheel.workspace].root` (never repo
    root or `$HOME`) and verified clean (`status_cmd` or
    `git status --porcelain` exits `0` with empty stdout); dirty trees stay in
    `preserved_dirty`.
-   **Scratch dirs**: Prunes `[flywheel.cleanup].tmp_prefixes` dirs older than
    `tmp_grace_secs` with no live holder PIDs.

## 3. Kernel Primitives, Protected Roots & Naming Limits

Primitive (`core/`)       | Contract                                                                                                                            | Pairing
------------------------- | ----------------------------------------------------------------------------------------------------------------------------------- | -------
`Context` + `Extensions`  | `funcs`, `sources`, CoW `Extensions`, `StateFn`/`StatePutFn`, `RunDriver`, `ForkHook`, `fork()`, transactional `install()`, `run()` | `packages/turn/` (`Turn`, `Model`), `core/src/watch.rs` (`ConfigWatch<T>`)
`Event` + `EventQueue`    | `{ kind, payload, priority, meta }`, priority-then-FIFO, single-event write-before-emit dispatch                                    | `packages/store_http/src/server.rs`, `clients/web/core/motion.ts`
`Func` (`on` + `StateFn`) | `(Input, Option<StateFn>) -> BoxFut<Result<Output, String>>`, `OR` dispatch, `state_patch`                                          | `DoorClass` (`packages/turn/`), `clients/web/core/doors.ts`
`Source`                  | Async producer pushing `Event`s until `CancellationToken`                                                                           | `packages/store/src/watcher.rs`, `packages/cron/`, `clients/web/core/host/store.ts`
`emit` (`EmitRouter`)     | Depth-bounded (`16`) local + `<scheme>://` routing via `Func` handlers                                                              | Cross-actor wakes & UI/net delivery
`Plugin` (`core::Plugin`) | Atomic install/toggle group bridged to `plugin.toml` `[[groups]]` (`rpc_version = 1`, `config/reload`)                              | `packages/services/src/plugin_host/`, `clients/web/components/`, `packages/services/src/contracts/`

-   **Protected roots** (`IMPROMPTU_OWNER_APPROVED_CORE=1`):
    `core/src/ <= 16,000` LOC (`<= 32` files, `core/src/lib.rs <= 650`, 0
    workspace/LLM/Door/store/UI deps); `imp/src/bin/imp.rs <= 30` LOC,
    `imp/src/lib.rs <= 465` LOC, zero `impl Model | Plugin | Func | Source` or
    inline hooks/supervisor/`nix`/ `rusqlite` in
    `imp/src/{lib,wiring,bin/imp}.rs` (1P plugins link via `imp/src/builtins.rs`
    over `core::rpc`).
-   **Bare-noun `core::Plugin` examples**: `Fs`, `SafeFs`, `Shell`, `SafeShell`,
    `LoopBreaker`, `Net`, `SafeNet`, `Turn`, `Gemini`, `Models`, `QuotaGuard`,
    `Skills`, `Tape`, `Lightbulb`, `ToolPolicy`, `Rbac`, `Store`,
    `ProtectedWrites`, `TaskDag`, `Spawn`, `SpawnLimits`, `ActorBridge`,
    `ActorLiveness`, `ReviewGate`, `WakeRouter`, `AttentionCap`, `Swarm`,
    `Feedback`, `Flywheel`, `LandingGate`, `Workspace`.

## 4. Verification Ladder, `dev -> main` Runbook & Semantic Audit

-   **Ladder** (risk-scaled; stop on `exit != 0`): Stage 0
    `./tools/verify/doctor.sh --changed-only` (worker inner loop; full
    `./tools/verify/doctor.sh --strict` for merge-train/OSS-push/CI); Stage 1
    `./tools/verify/compile.sh --changed-only` (scoped
    `-p <crate> --all-targets`
    on the primary toolchain with conservative `--workspace` fallback on
    root/`core/`/`packages/store/`/`tools/verify/` edits) or
    `./tools/verify/compile.sh --full` (workspace + dual-toolchain `1.93.0` &
    `1.101.0` clippy + `./clients/web/scripts/build_frontend.sh --check`); for direct
    `cargo` calls, set `RUSTUP_TOOLCHAIN=1.101.0` as the primary toolchain when
    installed (do not silently fail or auto-download when absent; fall back to
    the host's installed stable toolchain if `1.101.0` is not present) *before*
    `source tools/verify/_cargo_env.sh && scope_cargo_target_dir "$PWD"` for
    pooled
    `CARGO_TARGET_DIR` (`CARGO_INCREMENTAL=0`) and automatic `sccache`
    (`RUSTC_WRAPPER`) detection (rather than `cargo +<tc>` after scoping or
    fresh `/tmp` dirs); Stage 2
    `./tools/verify/test.sh [--fast] [TARGET|--ui|--full-ui]`
    (`IMP_REQUIRE_CDP=1`
    on UI) + `./tools/verify/pre_push_audit.sh` (`--changed-only` worker inner
    loop; `--fast` full-tree fast audit; `--skip-tests` pre-push/OSS gate);
    Stage 3 `./tools/verify/mutants.sh`.
-   **§5a Pre-Submit Clean-Up & Modularity**: Before review and after rebase,
    audit against `skills/references/principles/`,
    [`../../../../../specs/code-style.md`](../../../../../specs/code-style.md),
    [`../../../../../specs/visual-style.md`](../../../../../specs/visual-style.md),
    `../SKILL.md` §§2–3, and [`kernel.md`](kernel.md) §6; confirm
    `[plugins.<name_or_group>].enabled = false` and `[ui].enabled = false`
    preserve capabilities with zero dead controls/`404`/`500`; for
    external-CLI/sync/diff adapters (paired with `doctor.sh` `#14a`/`#14b` and
    `tools/eval/suites/correctness/`), verify (1) every `--json` deserializer
    against
    real producer source or read-only output (never guessed shapes alone), (2)
    multi-page sync cursors fail closed, commit digests only for delivered
    items, and advance the terminal cursor only on `!has_more`, and (3)
    committed-only reads use a verified committed base revision separate from
    display/pending parent metadata; for untrusted media/codec parsers and
    sandboxed view/capability lifecycles (paired with `doctor.sh` `#15a`/`#15b`
    and `tools/eval/suites/safety/`), verify (1) third-party decoder
    ancillary-chunk
    and embedded-frame headers are bounded against input length and an explicit
    allocation cap before pre-read allocation (since `catch_unwind` cannot catch
    OOM aborts), (2) every create, update, fork, and revert path re-validates
    under current `(ring, tainted)` state, threads `sandboxed` from the trust
    ring, and gates new or widened JS paradigms and mutating doors/capabilities
    on human approval, and (3) dual-language validators, capability/scope
    denylists, and read-only snapshot freezers share exact JSON shapes (such as
    `UiDocument` array `commands`/`nodes`) and fail closed on missing doors;
    attach one post-final-edit verbatim `exit 0` receipt per required stage.
-   **§5b `dev -> main` Promotion (Self-Hosted Only)**: Skip on unrelated repos
    and doc/test/offline-CLI diffs; never touch live `main` directly.
    1.  *Stage `dev`*: Run `stage_dev_cmd` under
        `<dev_install_dir>/.dev_deploy.lock` gated on `/readyz` (auto-rollback
        on fail; ephemeral `--bind 127.0.0.1 --port 0` on exit `75`; abandoned
        stages reset via `stage_cleanup_cmd`).
    2.  *Parallel draft + tests + capture*: Upload draft while running
        `pre_push_audit.sh --changed-only` (full `--fast` in stage check /
        `--skip-tests` in OSS gate), diff-matched tests (all `clients/web/**` /
        `packages/*/ui/**` diffs run `clients/web/tests/invariants.test.ts`,
        `tools/verify/doctor.sh --ui-only --skip-build-fe --strict`, and
        triggered
        `clients/web/tests/invariants_cdp.test.ts`), and prebuilt `dev` screenshot
        capture (target route/viewport + 1 desktop viewport on layout edits;
        motion video only for animation/gesture/streaming; 0
        console/HTTP/overflow errors). Confirm stage digest stability and
        inspect captures once.
    3.  *Digest-matched promote (`PromoteTrain`)*: After approval + verified
        submit, `promote_main_cmd` fast-forwards `dev -> main` with zero rebuild
        or re-test when digests match (else re-stages and verifies the submitted
        rev on `dev`), preserving `.prev` (`rollback_cmd`) and checking
        `/readyz`.
-   **§5c Semantic Architecture Rubric**: On crate-dep, `plugin.toml`, Store,
    `core/`, `imp/`, `clients/web/src/`, or stack diffs (with
    `imp inspect arch --check`), verify tier placement, single owner + Axioms
    1–5, net subtraction (`<= 2,500` LOC/file), monotonic `arch_ratchet.toml` +
    synced docs, and rollback-safe schemas.

## 5. "Touch X -> Update Y" Coupling Matrix

Touch **X**                                                                                  | Update / Verify **Y**                                                                                                            | Gate
-------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------- | ----
`core/`, `imp/`, `packages/{turn,services,store,tasks,swarm,tape,flywheel}/`, `clients/web/` contracts | Sync `references/{kernel,store,swarm,ui}.md` status tags                                                                         | Review + `doctor.sh` `#11h`
`packages/store/`, `packages/postgres_store/`, or any `[contracts] store = 1` backend          | Follow `packages/store/skills/store/SKILL.md`: sync API/RPC/auth/tools, `conformance.rs`, `contract_matrix.toml`, sibling impls   | `doctor.sh` `store-contract-parity`
`.ts` / `.tsx` (`clients/web/`, `packages/*/ui/`)                                                      | `./clients/web/scripts/build_frontend.sh`, sync `references/ui-feature-map.md`, `test.sh --ui` (`--full-ui` for shared core)              | `doctor.sh` `#10f/#10h/#11i`
`packages/*/plugin.toml`, `[[groups]]`, `Func.meta`, node/edge/event kinds                    | Single owner + registered typed kind, `annotate_contract`, enabled + disabled tests                                              | `doctor.sh`, contracts
Crate deps/files (`core/`, `imp/`, `clients/web/`, `tools/eval/`, `tools/verify/`, `packages/*`)                | Sync owning `Cargo.toml` (+ co-located build file) and `README.md` (`packages/README.md` for `packages/*`)                         | `doctor.sh`, `compile.sh`
`core/` or `imp/`                                                                            | Abstraction Integrity Gate + `IMPROMPTU_OWNER_APPROVED_CORE=1` + `imp/tests/architecture_test.rs`                                | `doctor.sh`
`clients/web/skills/*`                                                                                | Sync `clients/web/src/bundled_skills.rs` (bundled), `clients/web/README.md`, and `skills/README.md`                                                    | `doctor.sh` `#11i`
`SKILL.md` / `AGENT.md`                                                                      | Valid frontmatter, `eval check-skill-budgets` (`agents/{lead,worker,reviewer,pm}` `<= 40`L / `<= 550` tok), OSS-pure, live paths | `doctor.sh` `#11h/#11j-2`
