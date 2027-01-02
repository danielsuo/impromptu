# Impromptu Verifiers (`tools/verify/`)

Portable, deterministic verification stages for the Impromptu open-source
workspace.

## Running the stages (`skills/verify/SKILL.md`)

Invoke each stage script directly from the repository root (or from any
subdirectory using its path to `tools/verify/<stage>.sh`):

```bash
./tools/verify/doctor.sh --strict   # Stage 0: architecture, boundary, & hygiene checks
./tools/verify/compile.sh           # Stage 1: cargo clippy + frontend TypeScript check
./tools/verify/test.sh              # Stage 2: cargo test + CLI contract & pre-push audit
./tools/verify/mutants.sh           # Stage 3: strict boundary assertions + mutation testing
```

### Top-level `imp` CLI entrypoints

`imp` exposes three top-level verbs that separate live-instance diagnostics from
project mapping and verification (pass `--repo <DIR>` to `imp map` / `imp test`
when running outside a checkout):

```bash
imp doctor [--json] [--strict] [--state <PATH>] [--url <URL>]  # Live instance only (never runs tools/verify/)
imp map [extract|coverage] [--holes] [--affected [REF]] [--live] [--screenshots --out <DIR>] [--checklist]
imp test [TARGET] [--fast] [--checks] [--compile] [--ui|--full-ui] [--all] [--affected [REF]] [--dry-run]
imp test --agentic --out <DIR> [--affected [REF]] [--visual] [--rubric <PATH>] [--prepare-only|--judge-cmd <CMD>]
```

-   `imp doctor` inspects the live instance (config, Store, HTTP `/readyz`,
    auth, secrets, OS sandbox, providers, and active leases/agents) and emits
    `imp.doctor@v1` under `--json`. Use `imp test --checks` (or
    `./tools/verify/doctor.sh --strict`) for repository hygiene checks.
-   `imp map` delegates directly to `tools/verify/map.sh` with inherited stdio
    and exact child exit codes (`--` forwards trailing args verbatim).
-   `imp test` delegates to `tools/verify/{map,doctor,compile,test,mutants,visual_checks}.sh`
    in fail-fast deterministic-to-agentic order. `--affected` runs
    `map.sh coverage --affected` and feeds `coverage.json`'s `affected_files`
    into scoped stages. `--agentic` generates the map checklist, optional
    screenshots, and `agentic-{plan,schema}.json` + `agentic-prompt.md` under
    `--out <DIR>` (default rubric: `skills/review/references/ui-rubric.md`),
    then runs `imp run --output-schema`, a `shlex`-split `--judge-cmd` (no
    shell), or stops cleanly with `--prepare-only`.

## Verification Stages

1. **Stage 0 — `tools/verify/doctor.sh` (`--strict`, `--changed-only|--diff`, `--files <LIST>`, `--ui-only`, `--skip-build-fe`, `--verbose|-v`, `--root <DIR>`)**:
    -   Pass `--changed-only` (alias `--diff`, optional repeatable `--files
        <LIST>`) for fast worker inner-loop checks scoped to modified files
        (auto-detected via `--files`, `IMP_CHANGED_FILES`, `git`, `jj`, or
        monorepo workspace manifest; automatically falls back to full `--strict`
        when VCS metadata is missing/errored or when `tools/verify/`, `core/`,
        `imp/`, `.github/`, or root `Cargo.toml`/`Cargo.lock`/`BUILD` are
        touched). Keep full `--strict` for merge-train, OSS-push, and CI.
    -   Pass `--ui-only --skip-build-fe` for fast frontend-only hygiene checks;
        use `tools/verify/verify_ui_fast.sh`
        (`[--cdp] [--cdp-test <FILE>] [--test <FILE>]`) for a single-command
        `<45s` UI inner loop with zero Rust compilation (`clients/web/embedded_assets`
        leaf crate isolates `clients/web/dist/**` from `impromptu_ui`).
    -   Verifies required tools (`cargo`, `python3`) and non-empty stage
        scripts.
    -   Enforces `core/` purity (`core/src/` zero plugin imports;
        `core/Cargo.toml` dependency allowlist), `state/store/` domain
        neutrality, and `packages/*` cross-plugin isolation (only leaf helper
        `store` may be shared across non-app plugins).
    -   Enforces fail-closed protected-directory edit gating (`core/`, `imp/` —
        unlock with `IMPROMPTU_OWNER_APPROVED_CORE=1`) across both `.git` and
        `.jj` (including non-colocated) workspaces.
    -   Enforces TypeScript-only frontend rules (`clients/web/` + `packages/*/ui/`,
        except the Node CLI build wrapper `clients/web/tools/build_ui.mjs`),
        `@imp/{theme,core,components}` isolation, supply chain / CSP invariants,
        unified `flywheel` UI feature-map sync, and fail-closed headless Chrome
        CDP coverage & skip guards (`#10a-#10h`: `frontend-esm`, `frontend-dag`,
        `shell-generic`, `token-and-primitive-purity`, `api-and-door-parity`,
        `feature-map-sync`, `bundle-and-supply-chain`,
        `ui-cdp-coverage-and-guard`, plus `<select>` CSS invariants).
    -   Enforces harness decoupling, performance, door coverage, skill-path
        freshness, living-spec integrity, structural doc parity, and lean
        dependency budgets (`#11a-#11p`: `boundary-imp-no-ui`,
        `boundary-provider-neutral`, `boundary-env-channel`,
        `plugin-manifest-sync` incl. `"packages/*"` glob & `rpc_version = 1`,
        `perf-callback-state-view` banning hot-path `state = "full"` /
        `include_state = true`, `boundary-store-domain`, `security-door-class`
        incl. networked package-install ban, `docs-skill-paths`,
        `ui-skills-inventory-sync`, `agents-md-sync`, `oss-leak-guard` across
        `specs/**/*.md` + `release-workflow-paths`, `mobile-version-sync` +
        `mobile-workflow-contract` (for `.github/workflows/ios.yml`),
        `specs-index-sync`
        validating `specs/*.md` YAML frontmatter and 1:1 `specs/README.md`
        bijection, `md-path-allowlist`, `crate-inventory-sync`,
        `docs-generated-parity`, `docs-dead-paths`, and `dep-budget` enforcing
        zero `package.json`/npm deps plus the audited `Cargo.toml`
        external-crate ceiling). Validated end-to-end by the 3-agent
        zero-collision litmus test (`imp/tests/parallel_litmus_test.rs`).
    -   Enforces the monotonic OSS architecture ratchet (`G1-G11` via
        `imp inspect arch --check` against `tools/verify/arch_ratchet.toml`)
        when
        present alongside `imp/Cargo.toml`.
    -   Enforces zero `Mock*`/`MOCK_` in production `src/`, zero
        `#[allow(dead_code)]` or `#[allow(clippy::...)]` in production `src/`,
        deterministic non-doc `//` comment hygiene (`comment-hygiene`: no bare
        `TODO`/`FIXME`/`HACK`/`XXX` without a tracked reference, no retired
        legacy doc/host directory paths, and no volatile `§X.Y` spec-section
        citations; `///`, `//!`, JSDoc `/** */`, string/regex literals, URLs,
        and `SAFETY:` preserved), zero `Authorization:` / `Bearer` secrets in
        subprocess `argv`, zero duplicate `#[test]` names across files, zero
        `unimplemented!()`/`todo!()` placeholders in production `src/`, and thin
        `imp/src/bin/imp.rs` and `Agent = core + plugins` boundaries (files and
        functions are scoped cleanly by domain/responsibility for parallel work
        with zero arbitrary LOC caps).

2. **Stage 1 — `tools/verify/compile.sh`** (`--changed-only|--diff`, `--files <LIST>`, `-p <PKG>`, `--full`):
   - Default runs `cargo clippy --workspace --all-targets -- -D warnings`.
   - `--changed-only` (worker inner loop) maps changed files to affected
     `-p <crate>` packages on the primary toolchain (`1.101.0` when installed),
     conservatively falling back to `--workspace` when root
     `Cargo.toml`/`Cargo.lock`, `core/`, `state/store/`, or `tools/verify/`
     change (or when diff metadata is unavailable).
   - `--full` runs full-workspace clippy across configured toolchains
     (`IMP_CLIPPY_TOOLCHAINS`, default `1.93.0 1.101.0` when installed).
   - `_cargo_env.sh` also auto-enables `RUSTC_WRAPPER=sccache` when `sccache`
     is on `PATH` and healthy (never overriding an explicit `RUSTC_WRAPPER`,
     falling back cleanly to plain `rustc` when absent).
   - Runs `./clients/web/scripts/build_frontend.sh --check` when `tsc` (or `TSC_BIN`) is
     available (set `REQUIRE_TSC=1` to fail if `tsc` is missing).

3. **Stage 2 — `tools/verify/test.sh`** (`TARGET | --fast | --changed-file <path> |
   --ui | --full-ui | --include-quarantined | --require-cdp`):
   - Isolates `XDG_STATE_HOME` to a temporary directory cleaned up on exit,
     unsets inherited `IMP_UI_ASSETS_ROOT` for Cargo tests (preserving per-test
     `frontend_dir` fixtures), and binds `IMP_UI_ASSETS_ROOT` to the workspace
     root for Node UI/CDP suites, the UI doctor gate, and Stage 2
     `pre_push_audit.sh --skip-tests` (covered by
     `tools/verify/test_sh_test.py`).
   - With `--fast` (inner loop), runs only affected crate/UI tests (resolved
     from `TARGET` or changed files via `--changed-file` / `IMP_CHANGED_FILES`
     / `git`, falling back to `doctor.sh --strict` for docs/skills-only diffs or
     workspace non-CDP tests when no diff metadata is available), skipping
     unrelated crates, workspace bin rebuilds, CLI smoke loops, and
     `pre_push_audit.sh`.
   - With `[TARGET]` (crate name, crate subdirectory, `.rs` source/test file
     path resolved to its owning `Cargo.toml` package, or test filter), runs
     scoped `cargo test -p <pkg>` for fast inner loops (`IMP_REQUIRE_CDP=1` is
     enforced automatically when targeting `clients/web/tests/*_test.rs` CDP targets or
     `ui`/`impromptu_ui` without `--fast`).
   - With `--ui`, exports `IMP_REQUIRE_CDP=1` and runs affected feature
     headless Chrome CDP suites plus `ui_cdp_core_test` (or escalates to
     `--full-ui` for major UI/shared-SDK/layout changes).
   - With `--full-ui`, exports `IMP_REQUIRE_CDP=1` and runs all active
     `impromptu_ui` headless Chrome CDP test targets across every UI surface
     (zero skipped/mocked browser passes allowed; pass `--include-quarantined`
     to include `KNOWN_BROKEN_CDP_QUARANTINE` targets once fixed).
   - With no arguments, builds workspace bins plus `impromptu-store`
     (`--features sqlite`) so tests never fall back to a stale `$PATH` binary,
     runs `cargo test --workspace` (skipping the headless Chrome CDP suites
     when `UI_CLASS == "none"` unless `--ui`, `--full-ui`, or `--require-cdp`
     / `IMP_REQUIRE_CDP=1` is passed, and auto-enforcing `IMP_REQUIRE_CDP=1`
     with `--ui` or `--full-ui` when UI changes are detected), validates
     `imp --help`, `--verbose`/`-v` flag parsing, and `imp pkg schema` /
     `imp pkg compat`, runs
     `tools/verify/test_views_skill.py` (hermetic scaffold, validator,
     data-model,
     taint, UX lint, and class-deletion tests for `clients/web/skills/construct-view/`),
     and runs `./tools/verify/pre_push_audit.sh --skip-tests` when present.

4. **Stage 3 — `tools/verify/mutants.sh`**:
   - Re-runs `tools/verify/doctor.sh --strict` and `cargo test --workspace` to
     verify boundary and behavioral assertions.
   - When `cargo-mutants` is installed (or `REQUIRE_CARGO_MUTANTS=1`), runs
     `cargo mutants` (`--in-diff` when pending Git or Jujutsu `.jj` Rust changes
     exist — stripping any ancestor `.jj` subdirectory prefix — `--list` when
     clean, or `--workspace`/passed target args otherwise; covered by
     `tools/verify/test_mutants.sh`). Prebuilds `--workspace --bins` into a
     private target dir shared with the mutated copy, so tests that run sibling
     binaries (`impromptu-fs`, `impromptu-store`) find them; one job only, use
     `--shard` to split work.

- **Installer & release workflow test — `tools/verify/test_install.sh`**:
  Hermetic end-to-end checks for root `install.sh` (POSIX syntax, partial-pipe
  safety, `SHA256SUMS` verification/rejection, OS/arch + Rosetta mapping,
  prerequisite detection and non-root safety, atomic idempotent upgrades,
  `PATH` setup, and token-safe GitHub API downloads) plus static contract
  checks for `.github/workflows/release.yml`.

## Environment Overrides

- `CARGO_TARGET_DIR` / `IMP_CARGO_POOL_SLOTS` / `IMP_CARGO_POOL_SLOT`: Override
  Cargo build output directory. When `CARGO_TARGET_DIR` is unset and Cargo's
  `build.target-dir` points outside the workspace root (e.g. a shared global
  cache in `~/.cargo/config.toml`),
  `tools/verify/{compile,test,mutants,doctor,pre_push_audit}.sh`
  (via `_cargo_env.sh`) automatically scope `CARGO_TARGET_DIR` to a bounded
  per-toolchain pool `<target-dir>/pool-<major.minor>-<slot>` (default
  `IMP_CARGO_POOL_SLOTS=4`, hashed by workspace root or pinned via
  `IMP_CARGO_POOL_SLOT`; `<target-dir>/pool-<major.minor>` when
  `IMP_CARGO_POOL_SLOTS=1`) and export `CARGO_INCREMENTAL=0` (when unset) so
  third-party dependency builds stay warm across checkouts while separating
  toolchain layouts (e.g. `1.93` vs `1.101`) and serializing per-slot access via
  Cargo's built-in file lock. Avoid fresh `/tmp` `CARGO_TARGET_DIR` dirs. For
  direct `cargo` calls, set `RUSTUP_TOOLCHAIN=<tc>` before running
  `source tools/verify/_cargo_env.sh && scope_cargo_target_dir "$PWD"` (do not
  pass `cargo +<tc>` after scoping, or toolchains will mix in one pool slot).
- `IMP_ARCH_BIN`: Optional prebuilt `imp`-compatible binary used by `doctor.sh`
  `[arch-ratchet]` when fresh against `inspect arch` sources (ignored when
  `IMP_ARCH_SKIP_PATH=1` or when `inspect arch` sources are touched in
  `--changed-only` mode).
- `CARGO_OFFLINE=1`: Pass `--offline` to all `cargo` invocations.
- `TSC_BIN` / `NODE_BIN`: Override the TypeScript compiler used by
  `clients/web/scripts/build_frontend.sh --check`.
- `REQUIRE_TSC=1`: Fail in `compile.sh` if no `tsc` binary is available.
- `IMPROMPTU_OWNER_APPROVED_CORE=1`: Unlock the protected-directory gate in
  `doctor.sh` after owner approval.
- `IMP_REQUIRE_CDP=1` / `IMP_CHROME_BIN` / `IMP_CHANGED_FILES`: Fail closed in
  `clients/web/tests/` if headless Chrome or `python3` `websockets` is missing or a
  browser test skips (`exit 77`); override the Chrome binary path; or pass a
  changed-file list to `tools/verify/test.sh` for UI/refactor classification.
- `RUN_CARGO_MUTANTS=0` / `REQUIRE_CARGO_MUTANTS=1`: Control `cargo-mutants`
  execution in `mutants.sh`.

## Map & Coverage Holes (`map.sh`)

`tools/verify/map.sh` keeps code as the source of truth and
deterministically extracts Views, Modals/Overlays, HTTP/RPC/Tool Endpoints, and
UI User Actions into `map.json`, evaluates direct test coverage into
`coverage.json` and `coverage_holes.md`, and drives downstream `--affected`,
`--checklist`, `--live` (Shadow-DOM CDP crawl), and `--screenshots`
(`1280x800` + `390x844` PNGs + `index.html` gallery) runs:

```sh
./tools/verify/map.sh extract --out /tmp/map
./tools/verify/map.sh coverage --out /tmp/map --checklist
./tools/verify/map.sh coverage --scope packages/permissions --holes
./tools/verify/map.sh coverage --affected --files packages/tasks/ui/index.ts --checklist
./tools/verify/map.sh extract --live --screenshots --filter tasks,chat --out /tmp/map-shots
```

Two different numbers come out of it, and they answer different questions:

- `coverage.json` says whether a test file *names* a surface. It is a text
  match, so it finds untested code but does not show that the test works.
- `--explore` *operates* each surface. It starts the real `imp` server on a
  seeded throwaway Store, opens every page, clicks, types, and presses every
  control with real input events, and follows menus, dialogs, and panes up to
  `--max-depth`. Each rendered control is traced back to the source line that
  created it, so a control the extractor missed is listed rather than ignored.
  Computer, Chief of Staff, Diff, Flywheel, and Views are switched on for the
  run, after checking that a default config leaves them off.

```sh
./tools/verify/map.sh extract --explore --filter tasks --out /tmp/map   # one page
./tools/verify/map.sh coverage --check --out /tmp/map                   # full gate
./tools/verify/map.sh coverage --update-baseline --out /tmp/map         # accept new reach
```

`explore.md` lists reach, findings, and surfaces never reached; `explore.html`
is a gallery of every distinct state. `--check` exits non-zero when fewer
surfaces are operated than `map_baseline.json` records, when a rendered control
is missing from the map, or when a finding is not in `accepted`. Findings cover
dead or covered controls, failed requests, console errors, missing accessible
names, leaked `undefined`/`NaN`, sideways overflow, and dialogs that ignore
Escape. Fix a finding before accepting it; an accepted entry needs a reason.
The `App Map` workflow runs the gate for desktop and phone on every push to
`main`, every pull request, and nightly.

`--cli` does the same for the command line. The `imp` binary lists its own
commands (`imp inspect cli --json`), including hidden ones, so a new option is
in the map as soon as it compiles. Each one is then run for real by the
scenarios in `map_cli_scenarios.ts`, in throwaway homes with stand-ins for host
tools such as `systemctl` and `tailscale`, and counts only when the command gave
the expected result. Every command is also probed with `--help`, an unknown
option, missing arguments, and bad values.

```sh
./tools/verify/map.sh --cli --filter pkg --out /tmp/map        # some scenarios
./tools/verify/map.sh --cli --check --out /tmp/map             # full gate, no browser
```

It needs `cargo build -p impromptu --bin imp` and `cargo build -p
impromptu_store --features sqlite --bin impromptu-store`. `cli.md` lists
findings and anything not run. The gate fails on any item that was never run and
on any finding, unless `map_baseline.json` names it under `cli.not_run` or
`cli.accepted` with a reason; entries that no longer apply fail too.

Limits: the run has no agent host, microphone, or native shell, and it cannot
look inside the sandboxed Computer frame. Agent replies come from fixtures in
`map_store_seed.ts`.
