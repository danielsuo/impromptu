---
title: "ADR 0003: Fractal Application Spec and 100% UI Coverage Engine"
status: active
summary: Fractal Application Spec, 100% UI coverage ratchet, and media engine.
updated: 2027-01-01
---

# ADR 0003: Fractal Application Spec and 100% UI Coverage Engine

-   **Status:** Accepted (Phase 0 specification; implementation pending in
    Phases 1--4)
-   **Date:** 2027-01-01
-   **Amends:** `specs/feature-map.toml` schema (v1 to v2),
    `tools/verify/visual_matrix.json` (retired as a hand-edited file; generated
    from the Spec in Phase 3), `tools/verify/coverage_ratchet.toml` (adds
    `[spec]` gates in Phase 4), and
    `packages/flywheel/skills/flywheel/references/ui-feature-map.md` (synced as
    a generated/checked projection in Phase 4)
-   **Scope:** Specification only (`0` runtime code edits). Placed under
    `specs/adr/` matching `^specs/adr/[a-z0-9][a-z0-9_-]*\.md$`
    (`tools/verify/doctor.sh:10304`) and indexed in `specs/README.md:173`
    outside the top-level `## Index` bijection.
-   **Conventions:** `MUST`, `MUST NOT`, `SHOULD`, and `MAY` follow RFC 2119.
    Every `file:line` citation and count is verified against repository `HEAD`
    as of 2027-01-01.

Impromptu evolves `specs/feature-map.toml` into one general, fractal,
self-maintaining **Application Spec** (`specs/`) built on five irreducible
primitives: `SpecNode`, `Projection`, `Binding` (`SpecBinding` in Rust),
`Coverage`, and `Gate` (split into a pure offline predicate and an optional
trigger binding), housed in a small, L1-pure, Store-free `packages/specs/`
crate exposed via `imp spec` (with zero `core/` edits). The same schema and
engine govern a single package (`packages/<pkg>/spec.toml` sidecar), a
composed workspace (root `specs/feature-map.toml` rolling up child specs via
`[[include]]`), or any external project built with Impromptu. For Impromptu's
own UI, the Spec enumerates every view, modal/overlay, and interactive control
with stable `data-imp-id` identity, enforces a `100.0%` two-way bijection on
every `landed` entry via a three-layer sync pipeline (`--sync`, a `< 2 s`
parallel static AST gate, and a live CDP DOM/Shadow-DOM/iframe walker), emits
per-consumer `Spec <-> Projection` coverage matrices with hierarchical rollup,
and drives programmatic verification, deterministic screenshots (unifying
`tools/verify/visual_matrix.json`), CDP screencast videos, and diff-scoped
`--affected` selection from one canonical manifest.

--------------------------------------------------------------------------------

## 1. Context, Framing & Problem Statement

### 1.1 Conceptual Source of Truth vs. Execution Source of Truth

Today, executable code is Impromptu's **execution source of truth**, while
knowledge of what the application actually contains is split across four
partially overlapping artifacts: `specs/feature-map.toml` (coarse features),
`tools/verify/visual_matrix.json` (top-level screenshot views),
`packages/flywheel/skills/flywheel/references/ui-feature-map.md` (prose module
inventory), and `clients/web/dist/custom-elements.json` (component catalog).

This ADR establishes the **Application Spec** (hereafter **Spec**, rooted in
`specs/`) as Impromptu's single, all-encompassing, self-maintaining
**conceptual source of truth** -- replacing "feature map" as the architectural
term while extending `specs/feature-map.toml` in place rather than creating a
second competing registry. In the near term, we extract the complete UI Spec
thoroughly from the live application (`Code -> Spec`) and lock both sides in
1:1 bijection (`Spec <-> Code`). Because the schema stays conceptual,
declarative, and free of CSS selectors or line numbers, the arrow can cleanly
flip over time (`Spec -> Code + Tests + Media + Docs`): authors declare
`draft`, `proposed`, or `needs_review` nodes first, track each downstream
projection from `0%` to `100%`, generate typed ID constants and scaffolds, and
promote a node to `landed` only when every required gate hits `100.0%`.

### 1.2 Why Today's "100%" Surface Coverage Leaves Blind Spots

Auditing live `HEAD` reveals six concrete gaps behind today's passing checks:

1.  **String-mention "100%" instead of live interaction:**
    `tools/verify/coverage_ratchet.toml:28-34` enforces `min_view_pct = 100.00`,
    `min_component_pct = 100.00`, and `min_rpc_action_pct = 100.00`, and
    `tools/verify/coverage.sh --surface --assurance` reports `45/45` views,
    `56/56` components, and `158/158` RPC actions. However,
    `tools/verify/_coverage.py:2099-2189` computes `covered = bool(uh or ch)`
    from a static token index over unit and CDP test files. Mentioning a page
    name, entry stem, or `<imp-*>` tag once counts as covered. Even in that
    index, only `92/158` (`58.23%`) RPC actions appear in CDP tests (`66` are
    unit-only), and `0` subtabs, `0` `aux_views`, `0` overlays, and `0`
    individual interactive controls are tracked.
2.  **Shallow visual matrix:** `tools/verify/visual_matrix.json:21-208` lists
    `15` views (`14` registered pages plus `1` detail view, `chat-thread`). It
    omits `5` of `6` declared split detail panes, all `8`
    `[[ui.pages.aux_views]]`, all `3` page aliases, all `80` literal overlay
    creation sites, all `7` mobile Zone A screens, the `/pair` and Store
    pairing HTML pages, and all `3` shell fallback/signed-out surfaces.
3.  **Bounded, non-interactive CDP crawler:**
    `clients/web/tests/surface_crawler_cdp.test.ts` walks only the `15` matrix
    views and visible `[role="tab"]` nodes inside `[data-wb-view=<id>]`
    (lines 963--966). It skips subtabs on detail views (`mv.detail ? []`,
    line 963), caps subtabs at `12` (`subtabs.slice(0, 12)`, line 981), clicks
    tabs with synthetic `t.click()` (line 997), misses topbar-hosted view tabs
    dispatched via `imp-workbench-view-actions`
    (`packages/workbench/ui/shell.ts:546`,
    `packages/workbench/ui/topbar.ts:3751`), never enters `mode = "frame"`
    sandboxes or checks their `expect_text` (lines 920--942), saves passing
    PNGs only for the default tab (`step.index === null`, lines 1176--1178),
    opens `0` modals/overlays, and exercises `0` buttons, inputs, or menus.
4.  **Under-adopted round-trip auditor:**
    `clients/web/tests/interaction_roundtrip.ts` already implements trusted-CDP
    overlay, disclosure, filter, and detail round-trips, yet only `10` of `110`
    OSS `*_cdp.test.ts` suites (`9` plugin suites plus its own
    `interaction_roundtrip_cdp.test.ts`) import it.
5.  **No canonical control identity and heavy wrapper indirection:** Across
    `259` production `.ts` files (`331,309` LOC), `data-imp-id`,
    `data-feature-id`, and `data-test-id` appear `0` times. `data-testid`
    appears in only `5` files (`0` in `packages/*/ui/`). Existing
    `data-action` and `data-part` literals collide across views (`9` and `42`
    repeated literal values, respectively). Meanwhile, `2,635` of `4,384`
    (`60.1%`) DOM creation calls go through `47` tag-forwarding wrappers, `2`
    aliases, `1` tuple-destructured helper, and `host.reuseShell`, so naive
    `createElement` greps miss most of the UI.
6.  **Non-blocking / conditional CI and stale manifest drift:**
    `.github/workflows/visual-checks.yml:3-5` is explicitly release-decoupled,
    and `.github/workflows/coverage.yml:470-484` runs
    `surface_crawler_cdp.test.ts` only when coverage is below target, has gaps,
    or runs on schedule/dispatch. Inside `specs/feature-map.toml`, three
    section-count comments have already drifted (lines 27, 650, 1233), and `4`
    entries declare `l2_ui = "missing"` (including `ui.route.pair` at
    line 1028).

### 1.3 Alignment with Sibling ADRs and Contracts

-   **ADR 0001 (`specs/adr/0001-unified-actors-and-tenancy.md`):** Multi-user
    UI chrome derives from `sovereign_actors.len() > 1`. Fixture presets in
    Section 5.3 therefore model `multi-actor` (`N > 1` sovereign actors) rather
    than a legacy dual-mode boolean. Once ADR 0001 lands, automated `Gate` runs
    execute as a `Delegated` `Actor`, while `landed` promotions, deletions, and
    ratchet waivers stay `Sovereign`-only via `decision:v1`
    (`packages/services/src/decision.rs:50`) or code review.
-   **ADR 0002 (`specs/adr/0002-remove-oop-plugins.md`):** Keeps out-of-process
    execution, stdio-RPC plugins, and `impromptu-flywheel` intact while retiring
    the legacy acronym in favor of explicit out-of-process/subprocess naming.
    This ADR still introduces **no** new out-of-process plugin binary, runtime,
    or persistent stdio-RPC daemon; `packages/specs`
    is exposed via `imp spec`, and projections are either in-process Rust
    functions or ordinary one-shot CLI commands reading/writing `Coverage` and
    `HealthReport` v1 JSON.
-   **Automations (`specs/automations.md`):** Optional asynchronous `Gate`
    trigger bindings reuse `packages/automations` (for example, nightly video
    capture or post-merge sweeps) without adding a fourth scheduler or watcher
    daemon, while the pure `Gate` predicate stays strictly offline, fail-closed,
    and unthrottled (Section 6.4).
-   **Packages (`specs/packages.md`):** Child `packages/<pkg>/spec.toml` files
    are conventional sidecars (like `packages/flywheel/cos.toml:1-8`), **not** a
    seventh `[slots.spec]` entry in `PackageSlots` (which is
    `#[serde(deny_unknown_fields)]` with six slots: `ui`, `protocol`, `tool`,
    `skill`, `state`, `agent`; `core/src/pkg/manifest.rs:152-166`). `core/` and
    `state/store/` receive `0` edits; `imp/` gets only thin `imp spec`
    subcommand dispatch (matching `AutomationArgs` /
    `EngineCommand::Automation` in `imp/src/cli/mod.rs:590-593`, line 838;
    Store-free `imp spec` stays out of `STORE_VISIBLE_SUBCOMMANDS` at lines
    997--999).
-   **Zero-npm-dep invariant (`tools/verify/doctor.sh:5191-5213`):** No
    `package.json`, lockfile, `node_modules`, or Playwright dependency is
    added. All frontend tooling uses Node.js 22+ built-ins, Python 3.11+
    stdlib, the already-resolved TypeScript compiler API (matching
    `clients/web/scripts/mangle_js.ts:5-7`), and raw CDP over `WebSocket`.

--------------------------------------------------------------------------------

## 2. Live-HEAD Audit of Existing Infrastructure

### 2.1 Audited Artifacts and Disposition

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Artifact | Lines | Current Role | ADR 0003 Disposition |
|---|---:|---|---|
| `specs/feature-map.toml` | 1,662 | v1 manifest (`54,225` bytes, `105` `[[feature]]` entries) | **Extend** to v2 root Application Spec rolling up child `spec.toml` files |
| `packages/flywheel/src/feature_map.rs` | 1,698 | Rust v1 loader, validator, auditor, `FeatureMapSource` | **Extract** pure 5-primitive engine into L1-pure `packages/specs/`; delete duplicate parser, keep `FeatureMapSource` intake |
| `packages/flywheel/skills/flywheel/references/ui-feature-map.md` | 328 | Prose UI module inventory (`doctor.sh` `#10f`, `#11i`) | **Keep/project**; sync inventory counts via `docs` projection |
| `tools/verify/visual_matrix.json` | 209 | Hand-edited `15`-view Web/iOS screenshot matrix | **Unify/retire** hand-edited file; emit JSON from Spec via `--mode=emit-matrix` |
| `tools/verify/visual_matrix_seed.mjs` | 1,846 | Deterministic clock, settle helper, seeded loopback API | **Extend** with named composable `[[ui.fixture]]` presets + resettable state |
| `tools/verify/visual_checks.sh` | 21 | Thin wrapper delegating to `_visual_checks.py` | **Keep** as CI suite wrapper; invoke unified Spec runner |
| `tools/verify/_visual_checks.py` | 1,922 | CDP suite runner, `ios-report`, `emit-plugins`, toolchain | **Reuse** `discover_ui_plugins`, `resolve_toolchain`, `compare_matrix_determinism` |
| `tools/verify/coverage.sh` | 670 | Unified coverage & ratchet CLI | **Extend** with `--spec-report <path>` ingestion |
| `tools/verify/_coverage.py` | 3,759 | Library/CLI/UI-LCOV/surface/assurance/ratchet engine | **Extend** `check_ratchet` for `[spec]`; keep CLI/RPC checks as projections |
| `tools/verify/coverage_ratchet.toml` | 50 | Monotonic `min_*`/`max_*` floors (`target = 100.0`) | **Extend** with `[spec]` per-projection `100.00%` / `0` bounds |
| `tools/verify/_path_guards.py` | 6,317 | `scan_visual_matrix_coverage` (lines 5914--6154) | **Update** to validate Spec `[[ui.view]]` + emitted iOS matrix parity |
| `tools/verify/doctor.sh` | 18,159 | Gates `#10f`, `#10f-toml`, `#10g`, `#11i`, `#11m`, `#12e`, ratchet | **Extend** `#10f-toml` + static AST gate + `[spec]` ratchet |
| `tools/verify/verify_ui_fast.sh` | 215 | `< 45 s` zero-Rust UI inner-loop verifier | **Extend** with `--affected` Spec check hook |
| `clients/web/tests/surface_crawler_cdp.test.ts` | 1,463 | Manifest-driven `15`-view CDP crawler + contact sheets | **Reuse/evolve** loopback host, 7 geometry checks, contact-sheet stitcher |
| `clients/web/tests/interaction_roundtrip.ts` | 1,829 | Trusted-CDP overlay/disclosure/filter/detail auditors | **Reuse directly** inside `programmatic-verify` projection |
| `clients/web/tests/invariants.test.ts` | 613 | Write-protected static UI invariants (`8` tests) | **Keep untouched** (add `[INV-SPEC-*]` only with waiver in Phase 4) |
| `clients/web/tests/invariants_cdp.test.ts` | 1,228 | Write-protected CDP UI invariants (`5` tests) | **Keep untouched** (complementary behavioral contract) |
| `clients/web/tests/craft_tier_a.ts` | 814 | Chrome discovery, cleanup, `connectCdp`, `auditTierAComponent` | **Reuse** `findChromeBin`, `stopChromeAndCleanProfile`, `connectCdp` |
| `clients/web/tests/density_audit.ts` | 1,358 | Hit-target, overlap, font, contrast, focus-visible audits | **Reuse** `auditLayoutDensity`, `auditFocusVisible` |
| `clients/web/scripts/cdp_capture.ts` | 712 | Standalone URL-list CDP PNG capture for `ui-fast` | **Reuse/align** viewport & capture flags (avoid duplicate CDP client) |
| `clients/web/scripts/gen_cem.ts` | 2,028 | Zero-dep CEM `2.1.0` + `/llms.txt` generator | **Reuse** CEM `custom-elements.json` for compound-component part rules |
| `clients/web/scripts/mangle_js.ts` | 1,809 | Zero-dep TS compiler API loader via `--tsc <path>` | **Reuse** `createRequire` `--tsc` loading pattern for `web-ast` |
| `clients/web/core/drivable.ts` | 220 | Runtime `DrivableRegistry` for agent/WebMCP driving | **Keep distinct**; optionally mirror `data-imp-id` as `DrivableSpec.key` |
| `clients/mobile/ios/Tests/ImpromptuTests/VisualMatrixTests.swift` | 1,529 | Real iOS Simulator WKWebView visual matrix runner | **Keep**; reads bundled `visual_matrix.json` emitted from Spec |
| `clients/mobile/ios/scripts/stage_test_fixtures.sh` | 91 | Stages `visual_matrix.{json,seed.mjs,plugins.json}` | **Update** line 79 to call `--mode=emit-matrix` instead of `cp` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 2.2 `specs/feature-map.toml` and `packages/flywheel/src/feature_map.rs`

`specs/feature-map.toml` (`schema_version = 1`, line 25) is `54,225` bytes and
holds `105` `[[feature]]` entries:

-   **By `surface`:** `plugin = 42`, `web = 25`, `cli = 16`, `mobile = 11`,
    `sdk = 11`.
-   **By `category`:** `package = 45`, `ui_page = 14`, `cli = 10`, `tool = 10`,
    `ui_surface = 8`, `mobile_view = 6`, `workflow = 6`, `mobile_native = 3`,
    `ui_route = 2`, `service = 1`, `overlay = 0`.
-   **By `tier`:** `core_keep = 65`, `opt_in_keep = 27`, `candidate_cruft = 9`,
    `deprecated = 4`.
-   **By `status`:** `implemented = 97`, `deprecated = 4`, `partial = 3`,
    `degraded = 1` (`workflow.ci`, line 1572), `planned = 0`.
-   **By `test_layers`:** `l1_unit` (`102` paths, `3` `na`); `l2_ui` (`44`
    paths, `57` `na`, `4` `missing`: `ui.route.pair` line 1028,
    `mobile.zone_b.ios_host` line 1187, `mobile.ios.extensions` line 1203,
    `workflow.ci` line 1572); `l3_e2e` (`35` paths, `70` `na`).
-   **Stale comment headers:** line 27 says `OSS packages (38)` (actual `41`:
    `37` `packages/*` + `3` `state/*` + `1` `agent`); line 650 says
    `Declared UI pages (13)` (actual `14`); line 1233 says
    `imp CLI top-level commands (22)` (actual `28` entries: `10` `cli.*`, `12`
    `oss.*`, and `6` `workflow.*`). Lines 885 (`13`) and 1091 (`9`) match.
-   **OSS reference footprint:** `12` OSS files reference `feature-map.toml`
    (including `packages/flywheel/src/{cli,config,feature_map}.rs`,
    `packages/flywheel/tests/feature_map_test.rs`, `tools/verify/doctor.sh`,
    `tools/verify/_path_guards.py`, and `tools/verify/visual_matrix.json`),
    plus downstream `--overlay` manifests layered via `overlay_paths`.

Key constraints in `packages/flywheel/src/feature_map.rs`:

-   `FEATURE_MAP_SCHEMA_VERSION = 1` (line 30) and strict equality check in
    `validate_feature_map` (lines 646--652).
-   `#[serde(deny_unknown_fields)]` on `FeatureMapManifest` (line 45),
    `FeatureTestLayers` (line 220), and `FeatureEntry` (line 239).
-   `MAX_FEATURE_MAP_BYTES = 2 * 1024 * 1024` (line 39), enforced per file at
    lines 821--848; `MAX_FEATURE_ID_LEN = 128` (line 40); IDs match
    `[a-z0-9][a-z0-9._-]{0,127}` (`tools/verify/doctor.sh:5143`).
-   `load_feature_map` (lines 868--878) already merges a base manifest with
    zero or more `--overlay` manifests (line 586) and rejects duplicate IDs.
    `validate_repo_rel_path` (lines 759--769) rejects empty, absolute,
    trailing-slash, backslash, NUL, and `//` paths.
-   `FeatureGapKind` (lines 270--276) covers only `StalePath`,
    `StatusDegraded`, `StatusPartial`, `StatusPlanned`, and `MissingTestLayer`.
    It is exposed via `FlywheelSubcommand::FeatureMap`
    (`packages/flywheel/src/cli.rs:87`, lines 1267--1434) and
    `builtin:feature_map_audit` (line 37), and already converts findings via
    `to_health_report` (line 447).
-   **Crate weight & `builtin:*` gate cap:** `packages/flywheel/src/` totals
    `120,463` lines of Rust and pulls in `reqwest`, `tokio`, `nix`,
    `process-wrap`, `clap`, `flate2`, `chrono`, `globset`, and `async-trait`
    (`packages/flywheel/Cargo.toml:80-97`) -- too heavy for an external project
    to consume as a library (contrast `packages/permissions/Cargo.toml:20-28`:
    `5` production deps, `reqwest`-free, `impromptu_store` in
    `[dev-dependencies]` only). Moreover, `HealthSuiteConfig::validate` locks
    `builtin:feature_map_audit` to `HealthGateMode::Advisory`
    (`packages/flywheel/src/config.rs:1120-1127`) and forbids
    `gate = "blocking"` on all `builtin:*` suites (lines 1128--1132), whereas
    an external `check_cmd` CLI (`imp spec` / `tools/verify/spec.sh`) can run
    with `gate = "blocking"`.

### 2.3 `visual_matrix.json`, Seeded API, and iOS Consumers

`tools/verify/visual_matrix.json` (`schema_version = 1`, line 2) pins
`seed_epoch_ms = 1798740000000` (`2026-12-31T18:00:00.000Z`, matching
`tools/verify/visual_matrix_seed.mjs:9-10`), `timezone = "UTC"`,
`locale = "en-US"`, `4` `ios_modes` (`portrait-dark`, `portrait-light`,
`portrait-dark-kb`, `landscape-dark`, lines 7--12), `web_required_viewports =
["1440x900", "390x844"]` (lines 13--16), and `web_schemes = ["dark", "light"]`
(lines 17--20). Ten OSS files reference `visual_matrix.json`.

-   **Viewport divergence:** `visual_matrix.json:13-16` and
    `tools/verify/_path_guards.py:5833` require `1440x900` and `390x844`;
    `tools/verify/_visual_checks.py:44` defaults to
    `1440x900,390x844,844x390`; `AGENTS.md:51` cites `375x812`/`443x862` and
    `1440x900`; and the compact-desktop target `1280x800` is absent from all
    three. Section 7.3 reconciles these cleanly.
-   **Artifact cap:** `DEFAULT_MAX_ARTIFACT_BYTES = 23_000_000`
    (`tools/verify/_visual_checks.py:46`) caps the issue-filer screenshot
    bundle at ~22 MiB via `prune_screenshots_to_budget` (line 972).
-   **Seeded API:** `tools/verify/visual_matrix_seed.mjs` exports
    `buildDeterministicClockScript` (line 124), `waitForVisualSettle`
    (line 134), `extractRenderedTimestamps` (line 231), `buildSeedDrafts`
    (line 607), and `createSeededApi` (line 630). It models one happy-path
    populated snapshot (`SEED_SEQ = 18`, line 8), with no selectable `empty`,
    `error`, `offline`, `zero-provider`, or `signed-out` preset.
-   **iOS contract:** `clients/mobile/ios/scripts/stage_test_fixtures.sh:67-89`
    copies `visual_matrix.json` and `visual_matrix_seed.mjs` and already calls
    `_visual_checks.py emit-plugins` to generate `visual_matrix_plugins.json`.
    `VisualMatrixTests.swift:560-575` loads `visual_matrix.json` from its test
    bundle (and `ServersNavigationTests.swift:582-583` loads the seed and
    plugins JSON). Generating `visual_matrix.json` at stage time requires zero
    TOML parser in Swift.

### 2.4 CDP Tests, Round-Trip Helpers, Invariants, and `drivable.ts`

-   **`clients/web/tests/surface_crawler_cdp.test.ts`:** Boots the compiled
    Workbench shell against `createSeededApi` with zero Rust compile, asserts
    `7` per-cell invariants (lines 13--21: console errors, page errors, HTTP
    `4xx`/`5xx`, horizontal overflow, floating-omnibox occlusion, mid-word tab
    clipping, and `undefined`/`NaN`/`127.0.0.1` text leaks), captures PNGs via
    `Page.captureScreenshot` (line 781), stitches HTML5 Canvas contact sheets
    (lines 1235--1244), writes `web-visual-matrix.json` (line 1307) and
    `surface-crawler-report.json` (line 1329), and verifies `Date.now()`
    determinism (lines 1372--1377). Its blind spots are enumerated in
    Section 1.2 item 3; notably, `packages/tasks/ui/index.ts:16981` and
    `packages/models/ui/quota.ts:900` publish tabs into the topbar via
    `imp-workbench-view-actions` (consumed at
    `packages/workbench/ui/shell.ts:14540-14552` and line 14734), outside
    `[data-wb-view=<id>]`.
-   **`clients/web/tests/interaction_roundtrip.ts`:** Exports
    `DEFAULT_OVERLAY_SELECTOR` (lines 84--95), `DEFAULT_SCRIM_SELECTOR`
    (lines 98--106), `23` `RoundtripViolationCode` values (lines 125--148),
    trusted input primitives (`dispatchPointerTap` line 494,
    `dispatchTouchSwipe` line 538, `dispatchKey` line 572), `captureResidue`
    (line 646), and four auditors: `auditOverlayRoundtrip` (line 1061),
    `auditDisclosureRoundtrip` (line 1504), `auditFilterEscapeRoundtrip`
    (line 1604), and `auditDetailUnwindRoundtrip` (line 1709). Note that
    `DEFAULT_OVERLAY_SELECTOR` omits bare `dialog[open]` and
    `[role="alertdialog"]`. Only `11` `.test.ts` files import it (`1` unit
    test, `1` self CDP test, and `9` plugin CDP suites out of `110` OSS
    `*_cdp.test.ts` files).
-   **`clients/web/tests/invariants.test.ts` & `invariants_cdp.test.ts`:**
    Write-protected behind `IMPROMPTU_UI_INVARIANT_CHANGE=1` and
    `IMPROMPTU_UI_INVARIANT_REASON` (`invariants.test.ts:8-9`). Together they
    define `8` static tests (lines 223, 330, 374, 405, 425, 473, 549, 578) and
    `5` CDP tests (lines 763, 889, 1019, 1118, 1203), yielding `10` distinct
    `INV-*` tags (`INV-SCROLL-01`, `INV-FOCUS-02`, and `INV-COMPOSER-03` appear
    in both). Crucially, `[INV-SECURITY-06]` (`invariants.test.ts:473`) bans
    unsafe HTML/eval sinks, which is why the entire UI has `0` `innerHTML` and
    `0` `insertAdjacentHTML` writes.
-   **`clients/web/tests/craft_tier_a.ts` & `density_audit.ts`:** Provide
    `findChromeBin` (line 102), `stopChromeAndCleanProfile` (line 128),
    `connectCdp` (line 160), `auditTierAComponent` (line 501),
    `TIER_A_THEMES = ['default', 'warm-paper', 'terminal']` (line 24), and
    `auditLayoutDensity` (`density_audit.ts:1197`) / `auditFocusVisible`
    (line 1205) with hit-target and overlap measurements.
-   **`clients/web/core/drivable.ts`:** `DrivableRegistry` assigns ephemeral
    monotonic refs `d${++seq}` (line 137) and optional `key` (line 15). Across
    production TS there are `45` `attachDrivable` calls (`37` in
    `clients/web`, `4` in `packages/swarm/ui`, `2` in `packages/workbench/ui`,
    `1` in `packages/diff/ui`, `1` in `packages/views/ui`), of which only `12`
    supply `key`. By security design, `isLive` (line 76) hides elements inside
    `isInConfirmScope(n.el)` from agent driving, so `drivable.ts` MUST NOT
    serve as the 100% UI test enumerator (confirm gates must be tested via
    trusted CDP input).

### 2.5 `doctor.sh`, Coverage Ratchet, and CI Gates

-   **`#10f` (`tools/verify/doctor.sh:5094-5120`):** Checks that
    `ui-feature-map.md` mentions `5` `clients/web/` subdirs, every plugin
    `ui/` dir, and `clients/web/core/*/` subdirs, and that backticked paths
    exist.
-   **`#10f-toml` (`tools/verify/doctor.sh:5122-5190`):** Checks
    `schema_version == 1` (line 5131), ID regex/uniqueness, `surface`,
    `status`, `tier`, path existence, `test_layers` shape, and forward coverage
    of `agent`, `packages/*`, `state/*`, and `.github/workflows/*.yml`. It does
    **not** check `category`, `priority`, unknown fields, `[[ui.pages]]`
    presence, overlays, or controls, and silently accepts `"missing"`
    (line 5170).
-   **`#11i` (`tools/verify/doctor.sh:9575-9670`):** Checks every
    `clients/web/components/*.ts` module is listed in `ui-feature-map.md`.
-   **`#11m` (`tools/verify/doctor.sh:10288-10362`):** Enforces the
    deterministic OSS `.md` allowlist (including `specs/adr/*.md` at
    line 10304); it does not restrict `packages/<pkg>/spec.toml`.
-   **`#12e` (`tools/verify/doctor.sh:14650-14662`):** Calls
    `scan_visual_matrix_coverage` (`tools/verify/_path_guards.py:5914-6154`),
    requiring `manifest_pages | fmap_pages` in `visual_matrix.json` with
    `web = true` and `ios = true`, plus at least one `composer = true` view.
    It does not check `manifest_pages == fmap_pages` directly (only their
    union against `visual_matrix.json`, line 5956).
-   **`coverage-ratchet` (`tools/verify/doctor.sh:18153-18159`):** Invokes
    `coverage.sh --surface --assurance --check-ratchet --from-doctor` when UI,
    Rust, or arch files change. Live-HEAD output: `145` unit and `117` CDP
    corpus files (`110` `*_cdp.test.ts` plus `7` extra TS/Rust CDP entries per
    `_list_ui_test_paths`, `tools/verify/_coverage.py:1804-1835`); CLI public
    `55/55` (`100.00%`), hidden `26/27` (`96.30%`, missing
    `imp inspect stack`); UI views/blocks `45/45` (`14` page, `30` block, `1`
    view); components `56/56`; RPC actions `158/158` (`52` command, `98` http,
    `8` store_op; `156` unit, `92` CDP); visual matrix `14/14` Web & iOS; UI
    V8 LCOV floors in `coverage_ratchet.toml:21-26` are `73.01%` line,
    `72.29%` function, `76.71%` branch, `100.00%` file.
-   **CI workflows (`10` files in `.github/workflows/`):**
    `ci.yml:29-47` (`audit`, `ubuntu-latest`) runs `doctor.sh --strict`
    without installing Node 22 or `tsc`; `ci.yml:49-91` (`frontend`,
    `ubuntu-latest`) installs Node `22` and `typescript@6.0.3` outside the
    workspace (lines 60--65) and runs Chrome CDP for only `2` suites
    (`omnibox_keyboard_cdp.test.ts` and `zone_a_viewport_cdp.test.ts`,
    lines 85--91). `visual-checks.yml` runs `web-pwa-visual`
    (`ubuntu-latest`, line 33), `web-server-visual` (`ubuntu-latest`,
    line 99), and `ios-simulator-visual` (`xcode-27`, line 168), all
    non-blocking.

### 2.6 Host & CI Runtime, AST Speed, and Media Tooling

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Tool | Local Linux Dev Host (2027-01-01) | GitHub Actions CI (`.github/workflows/`) | Notes |
|---|---|---|---|
| `ffmpeg` / `ffprobe` | `/usr/bin/ffmpeg` `9.1-3`, `/usr/bin/ffprobe` | `0` workflow references; not explicitly installed | Host encoders: `libvpx`, `libvpx-vp9`, `libx264`, `libx264rgb`, `libaom-av1`, `libsvtav1`, `libwebp`, `libwebp_anim`, `apng`, `gif`, `mpeg4` |
| `vpxenc` / `x264` / `gifski` / `img2webp` | Missing | Not installed | Unneeded; `ffmpeg` bundles `libvpx-vp9` and `libx264` |
| `google-chrome` | `/usr/bin/google-chrome` `159.0.8154.112` | Probed on `ubuntu-latest` (`ci.yml:75`, `visual-checks.yml:66`) | `chromium` / `playwright` absent on host |
| `node` | Not on default `PATH`; `v24.22.3` via stack toolchain discovery | `node-version: '22'` (`ci.yml:60`, `visual-checks.yml:46`) | Resolved via `NODE_BIN` / `_discover_stack_toolchain` (`_visual_checks.py:331`) |
| `tsc` (TypeScript) | Not on default `PATH`; `6.0.3` via stack toolchain discovery | `typescript@6.0.3` in `${RUNNER_TEMP}/tsc` (`ci.yml:65`) | Resolved via `TSC_BIN`; zero in-repo `node_modules` |
| `python3` | `/usr/bin/python3` `3.13.18` | Python 3.11+ stdlib (`tomllib`) | `magick` / `convert` also present locally; not required |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

Across the entire OSS repository, `Page.startScreencast` has `0` occurrences.
`ffmpeg` appears once in prose (`specs/flywheel-media.md:77`) and `6` times in
`packages/flywheel/src/capture.rs` (lines 558, 566, 592, 600, 619, 637), where
`VideoArtifactInput` (line 557) and `build_video_artifacts_with` (line 567)
assemble `capture.mp4` and `contact_sheet.png` via caller-supplied encoder
callbacks using `frames_concat.txt` (no CDP screencast producer yet). On
`ubuntu-latest`, Phase 3 MUST guard video jobs with
`command -v ffmpeg || (sudo apt-get update && sudo apt-get install -y ffmpeg)`
rather than assuming the runner image pre-installs `ffmpeg`.

**Measured TS-AST benchmark (live `HEAD`, `259` files, `331,309` LOC,
`14,590,183` bytes, TypeScript `6.0.3`):** single-threaded
`ts.createSourceFile` with `setParentNodes = true` took `3,428 ms` to parse
(`5,650 ms` including multi-pass fixed-point traversal). Splitting the same
`259` files across `6` Node `worker_threads` with `setParentNodes = false`
parsed and walked all `134,032` `CallExpression` nodes in **`1,409 ms`** wall
time (cold, no cache). Thus the `< 2 s` static AST gate is achievable with
zero npm dependencies by using `worker_threads`, size-sorted bucketing, and a
content-hash cache for smaller 2--4 vCPU runners (plus `--changed-only` in the
inner loop).

--------------------------------------------------------------------------------

## 3. Live-HEAD UI Inventory & Identification Gaps

### 3.1 Corpus and AST Methodology

The inventory scans every production `.ts` file (excluding `*.d.ts`,
`*.test.ts` -- including `clients/web/shell/store_http_client.test.ts` outside
`tests/` -- and `dist`, `tests`, `__tests__`, `node_modules`, `target`,
`embedded_assets`, `gallery`, `scripts`, `skills`, `tools`) across `14` UI
roots: `clients/web` (`112` files, `50,104` LOC, including `72` files in
`clients/web/components/`), `agent/ui` (`3` files, `4,161` LOC), `11`
`packages/*/ui` directories (`135` files, `265,335` LOC), and
`clients/mobile/src` (`9` files, `11,709` LOC) -- **`259` files, `331,309`
LOC** total. (Dev-only `clients/web/gallery/` holds `56` `*.fixture.ts` files
and the repo's sole `.html` file, `clients/web/gallery/index.html`, `32`
lines; `skills/create-package/fixtures/race/ui/plugin.toml` is a fixture and
excluded.)

-   **Pure imperative Light-DOM:** `0` `.innerHTML =`, `0`
    `.insertAdjacentHTML()`, `0` `new Imp*()` constructor calls, and `0`
    `attachShadow`/`shadowRoot` calls in production `.ts` (the only matches in
    `clients/web` are the sandbox guard shim in
    `clients/web/src/frame.rs:1542` and lines 1917--1918).
-   **`4,384` AST element-creation calls:** `1,749` direct `.createElement()`
    calls (`1,684` literal tag + `65` dynamic) and `2,635` wrapper/method
    calls (`2,617` literal tag + `18` dynamic). Fixed-point resolution found
    `47` tag-forwarding wrapper definitions (`41` first-order, `6`
    second-order), `2` identifier aliases (`const el = hEl` and
    `const gEl = hEl` at `packages/flywheel/ui/flywheel_render.ts:7515-7516`),
    `1` tuple-destructured helper (`mkEl` from `_b` at
    `packages/swarm/ui/brief.ts:47-53`), and `1` method-passed wrapper
    (`host.reuseShell`, `9` calls in `packages/tasks/ui/tasks_explore.ts`). A
    regex cross-check against all `56` CEM tags and `8` native interactive/
    overlay tags confirmed **`0` untracked wrapper calls**.
-   **`65` dynamic `createElement` calls:** `41` are the first-order wrapper
    parameter bodies; the remaining `24` are listed in Appendix A.5 (including
    `2` ternary `button` sites, `2` `IMP_CANVAS_ANNOTATOR_TAG` sites, `1`
    `IMP_FRAME_TAG` site, and `clients/web/core/mount.ts:381` for declarative
    `UiNode.tag`).

### 3.2 Views, Pages, Panels, Tabs, Routes, and Fallback Surfaces

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Surface Class | Count | Key Details & Representative Citations | In `visual_matrix.json`? |
|---|---:|---|---|
| Registered `[[ui.pages]]` (unique) | 14 | `15` raw stanzas (`automations` duplicated in `packages/automations/plugin.toml:837` and `packages/automations/ui/plugin.toml:60`); `13` `module`, `1` `frame` (`computer`); `3` opt-in `default_enabled = false` (`computer`, `flywheel`, `cos`). See Appendix A.1 | `14/14` |
| Split detail panes (`layout = "split"`) | 6 | `chat` (`swarm.thread`), `brief` (`swarm.brief_detail`), `agents` (`swarm.agent_detail`), `tasks` (`tasks.detail`), `quota` (`models.quota_detail`), `views` (`views.host`) | `1/6` (`chat-thread` only) |
| `[[ui.pages.aux_views]]` | 8 | `flywheel.glance`, `quota.caps`, `chat.pulse`, `brief.digest`, `agents.roster`, `tasks.pulse`, `views.summary`, `settings.summary` | `0/8` |
| `[[ui.pages.aliases]]` | 3 | `guardrails`, `slots`, `models` on `quota` (`packages/models/plugin.toml:393`, `403`, `413`) | `0/3` |
| Registered `[[ui.blocks]]` (unique) | 30 | `31` raw stanzas (`automations.automations` duplicated); includes `7` `workbench.*`, `7` `swarm.*`, `4` `views.*`, `3` `models.*`, `2` `tasks.*`, `1` each in `7` others | Partial (via host pages) |
| Declarative `[[ui.views]]` / `*.view.json` | 1 / 4 | `flywheel` (`packages/flywheel/plugin.toml:708`); `cos.view.json` (`6` actions), `flywheel.view.json` (`8` actions), `glance.view.json`, `summary.view.json` | `0/4` standalone |
| Other manifest UI slots | 83 | `2` `[[ui.chrome]]` (`back`, `feedback`, `packages/workbench/plugin.toml:287-301`), `2` `[[ui.layouts]]`, `16` unique `[[ui.commands]]`, `62` `[[ui.shortcuts]]`, `1` `[[ui.attachment_sources]]` (`packages/fs/plugin.toml:98`) | N/A (chrome only) |
| Tab bars (`<imp-tabs>` / `role="tab"`) | 13 / 7 | `13` `<imp-tabs>` hosts + `7` `setAttribute('role', 'tab')` (`1` inside `tabs.ts:310`, `6` custom) + `1` `role="tablist"` whose `3` buttons omit `role="tab"` (`packages/workbench/ui/omnibox.ts:3332-3352`). See Appendix A.2 | Default tab only |
| Settings categories & dedicated sections | 5 + 10 | `5` `SETTINGS_CATEGORIES` (`packages/workbench/ui/settings.ts:717-723`) + `10` dedicated `sectionId` sections (lines 4946, 5179, 5419, 5700, 6130, 6155, 6185, 6232, 6256, 6279); `14` `createSettingsDisclosure` calls | Collapsed default only |
| Shell fallback / auth screens | 3 | `failCard` (`clients/web/shell/shell_boot.ts:592`, `1` button), `mountDirectStoreShell` (`clients/web/shell/direct_store_fallback.ts:1751`, `11` controls), `renderSignedOutScreen` (`packages/workbench/ui/shell.ts:8528`, `1` button) | `0/3` |
| Server-rendered HTML routes | 2 + 1 | `/pair` `STATIC_PAIR_HTML` (`clients/web/src/static_host.rs:163`, `5` controls), Store bootstrap pairing (`state/http/src/device_auth_handlers.rs:482`, `1` button), plus `/guardrails` 303 redirect (`static_host.rs:1853`) | `0/3` |
| Mobile Zone A views | 7 | `loading`, `locked`, `onboarding`, `confirm_origin`, `switcher`, `status`, `settings` (`clients/mobile/src/app.ts:2154-2172`; grouped as `6` `mobile_view` entries in `specs/feature-map.toml:1094-1171`) | `0/7` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 3.3 Modals, Dialogs, Sheets, Drawers, Popovers, Menus, and Confirm Gates

Neither `<imp-modal>` nor `<imp-disclosure>` exists in the `56` CEM tags (`0`
occurrences in production TS). Impromptu instead uses `<imp-dialog>`,
`<imp-confirm-gate>`, `<imp-sheet>`, `<imp-drawer>`, `<imp-popover>`,
`<imp-menu>`, `<imp-tooltip>`, `<imp-toast>`, and (for disclosures)
`<imp-section>`, `<details>`/`<summary>`, and `[aria-expanded]` buttons (`134`
`setAttribute('aria-expanded', ...)` sites).

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Overlay Tag | `clients/web` | `agent/ui` | `packages/*/ui` | `clients/mobile/src` | Total |
|---|---:|---:|---:|---:|---:|
| `imp-dialog` | 3 | 0 | 11 | 4 | 18 |
| `imp-popover` | 0 | 0 | 18 | 0 | 18 |
| `imp-drawer` | 0 | 0 | 11 | 0 | 11 |
| `imp-confirm-gate` | 1 | 0 | 9 | 0 | 10 |
| `imp-sheet` | 0 | 0 | 9 | 0 | 9 |
| `imp-menu` | 2 | 0 | 4 | 1 | 7 |
| `imp-tooltip` | 0 | 0 | 5 | 0 | 5 |
| `imp-toast` | 1 | 0 | 0 | 0 | 1 |
| `dialog` (native) | 1 | 0 | 0 | 0 | 1 |
| **Total literal sites** | **8** | **0** | **67** | **5** | **80** |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

All `80` sites are enumerated in Appendix A.3. Four structural multipliers
affect the true conceptual overlay count:

-   **Custom wrapper element (`+1`):** `imp-models-quota-drawer`
    (`packages/models/ui/quota.ts:1249`) wraps the `<imp-drawer>` built at
    `packages/models/ui/quota_model.ts:10090`.
-   **Overlay factories:** `mountModal`
    (`packages/views/ui/views_dialogs.ts:118`) creates `4` distinct dialogs
    (New/Edit line 200, Fork line 416, Move & resize line 456, Delete
    line 913); `mountOverlayShell` (`packages/workbench/ui/bottombar.ts:1771`)
    creates `2` overlays (Customize navigation line 1840, More views
    line 1931); `mkPopover` (`packages/views/ui/views_dom.ts:682`) has `1`
    caller (`packages/views/ui/views_host.ts:692`);
    `createDecisionSnoozeMenu` (`clients/web/components/decision_card.ts:436`)
    has `4` call sites (`packages/tasks/ui/tasks_model.ts:1661`,
    `packages/swarm/ui/brief_detail.ts:699`,
    `packages/swarm/ui/brief.ts:779-780`); and `confirmGate()`
    (`clients/web/components/confirm_gate.ts:252`) has `9` call sites (`1` in
    `installConfirmGate` line 266 + `8` callers listed in Appendix A.3).
-   **Responsive pairs (`7` of `9` `<imp-sheet>` sites):** Diff Outline, Diff
    Review, Flywheel detail, Swarm reaction picker, Tasks pipeline lane/KPI,
    Workbench space filter, and Workbench bottombar overlay shell each pair a
    mobile `<imp-sheet>` with a desktop `<imp-drawer>` or `<imp-popover>`.
    Only Diff Reviewers & checks (`packages/diff/ui/diff_render.ts:375`) and
    Provider Onboarding (`packages/workbench/ui/provider_onboarding.ts:3841`)
    are sheet-only.
-   **Raw `popover` attributes (`13`) & `contextmenu` (`4`):** `9`
    `popover="manual"` sites live inside `clients/web/components/` (including
    the omnibox suggestion popup at `omnibox.ts:221`, omnibox modal/search
    command-palette frame at `omnibox.ts:302` with `OmniboxMode = 'dock' |
    'modal' | 'search'` at `omnibox_helpers.ts:19` and `role="dialog"` at
    `omnibox_search.ts:588`, and toolbar overflow at `toolbar.ts:79`); `2` are
    `inert` + `aria-hidden` drag-preview ghosts
    (`packages/views/ui/views_catalog.ts:794`,
    `packages/workbench/ui/bottombar.ts:2359`); and `2` temporarily flip and
    restore existing popovers (`packages/workbench/ui/topbar.ts:181`, `213`).
    Four `contextmenu` listeners exist
    (`clients/web/components/message_helpers.ts:352`,
    `packages/views/ui/views_catalog.ts:839`,
    `packages/workbench/ui/bottombar.ts:2218`,
    `packages/workbench/ui/topbar.ts:3550`).

### 3.4 Interactive Control Patterns and Factory Expansion

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Tag | `clients/web` | `agent/ui` | `packages/*/ui` | `clients/mobile/src` | Total |
|---|---:|---:|---:|---:|---:|
| `button` | 62 | 1 | 208 | 4 | 275 |
| `imp-button` | 4 | 0 | 123 | 2 | 129 |
| `a` | 9 | 2 | 28 | 1 | 40 |
| `imp-input` | 2 | 0 | 32 | 1 | 35 |
| `input` | 12 | 2 | 19 | 0 | 33 |
| `imp-select` | 1 | 1 | 26 | 1 | 29 |
| `summary` | 2 | 0 | 16 | 0 | 18 |
| `imp-checkbox` | 1 | 0 | 14 | 0 | 15 |
| `imp-switch` | 0 | 0 | 11 | 3 | 14 |
| `imp-tabs` | 0 | 0 | 13 | 0 | 13 |
| `imp-textarea` | 1 | 0 | 7 | 1 | 9 |
| `imp-filter-box` | 0 | 0 | 6 | 0 | 6 |
| `imp-section` | 0 | 0 | 6 | 0 | 6 |
| `imp-decision-card` | 0 | 0 | 5 | 0 | 5 |
| `textarea` | 2 | 1 | 2 | 0 | 5 |
| `imp-chip` | 1 | 0 | 3 | 0 | 4 |
| `imp-omnibox` | 0 | 0 | 2 | 0 | 2 |
| `select` | 1 | 0 | 0 | 0 | 1 |
| **Interactive literal sum** | **98** | **7** | **521** | **13** | **639** |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

Adjacent container/media tags (not double-counted in `639`): `details = 18`
(paired 1:1 with `summary`), `form = 18`, `imp-row = 12`, `canvas = 9`,
`imp-list = 4`, `imp-frame = 3` (plus `1` via `IMP_FRAME_TAG` at
`packages/workbench/ui/frame_host.ts:743`), `iframe = 1`. Seven of `56` CEM
tags have `0` literal TS creation sites: `imp-canvas-annotator` (created twice
via `mod.IMP_CANVAS_ANNOTATOR_TAG` at
`packages/workbench/ui/feedback.ts:3247` and `4932`), plus `imp-composer`,
`imp-form`, `imp-kpi`, `imp-sparkline`, `imp-statusbar`, and `imp-table`
(available to declarative views via `clients/web/src/view_compiler.rs` and
`clients/web/core/mount.ts:381`, and covered by gallery fixtures). Add `2`
ternary `button` sites (`clients/web/components/message_helpers.ts:452`,
`packages/workbench/ui/topbar.ts:2903`), `2` `contentEditable` assignments
(`clients/web/components/omnibox_markdown.ts:1031`, `1149`), and `6`
Rust-embedded HTML controls (`5` in `STATIC_PAIR_HTML`: `#store-sel`,
`#pair-code`, `#device-label`, `#connect-btn`, `#open-app`; `1` in
`state/http/src/device_auth_handlers.rs:482`: `#go`).

**ARIA `role` assignments (`237` direct `setAttribute('role', ...)` calls):**
interactive literals are `tab = 7`, `option = 6`, `button = 5`, `radio = 5`,
`treeitem = 2`, `combobox = 1` (`clients/web/components/select.ts:125`),
`switch = 1` (`clients/web/components/switch.ts:52`), `slider = 1`
(`clients/web/components/sheet.ts:111`), `textbox = 1`
(`packages/workbench/ui/settings.ts:10796`), and `checkbox = 0` (native
`<input type="checkbox">` is used). Overlay/container literals are
`dialog = 11`, `tablist = 7`, `listbox = 5`, `radiogroup = 5`, `tabpanel = 3`,
`menu = 1`, `tooltip = 1`, `alertdialog = 0`, `menubar = 0`. Dynamic `role`
expressions include `menuitem` / `menuitemcheckbox` / `menuitemradio`
(`clients/web/components/menu.ts:156`), `complementary` / `dialog`
(`drawer.ts:122`), `dialog` / `group` (`popover.ts:60`), and `list` /
`listbox` (`list.ts:121`). Tuple-loop `setAttribute` adds `['role',
'combobox']` (`clients/web/components/omnibox_helpers.ts:822`, called by
`composer.ts:158` and `omnibox.ts:217`) and `['role', 'log']` (`feed.ts:230`);
helper `sa`/`setAttr` calls add `5` non-interactive roles (`status`, `2`
`region`, `img`, `note`).

**Fixed-tag factory expansion:** `76` compact (`<= 45`-line) single-control
factory functions with `>= 2` calls expand to **`677` call sites**
(`imp-button = 450`, `button = 88`, `imp-input = 46`, `a = 36`,
`imp-select = 27`, `input = 13`, `imp-textarea = 6`, `imp-checkbox = 4`,
`imp-switch = 3`, `imp-chip = 2`, `imp-section = 2`; top factories in
Appendix A.5). Replacing those `76` bodies with their `677` call sites yields
`1,240` sites, before counting third-order wrappers (such as `ab()` at
`agent/ui/agents_panel.ts:646`, `30` calls) and larger/object-returning
helpers (such as `createSettingsDisclosure` `14` calls at
`packages/workbench/ui/settings.ts:3077`, `scBtn` `9` calls at line 10482, and
`mkBtn` at `packages/swarm/ui/brief_detail.ts:196`, `8` local + `6` in
`brief.ts`). Expect roughly **`1,300`--`1,500` canonical UI control nodes**
once Phase 2 finishes call-site extraction (plus per-item menu/tab options and
schema-driven Settings field templates).

### 3.5 Current Identification and Testability Gaps

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Attribute | `setAttribute` | `.dataset` | Object Literal | Total Writes | Gap / Uniqueness Note |
|---|---:|---:|---:|---:|---|
| `data-imp-id` | 0 | 0 | 0 | 0 | Canonical attribute proposed by this ADR |
| `data-feature-id` / `data-test-id` | 0 | 0 | 0 | 0 | Unused |
| `data-testid` | 0 | 55 | 40 | 95 | Only `5` files (`agents_panel.ts`, `app.ts`, `native_intake.ts`, `share_intake.ts`, `voice_recorder.ts`); `0` in `packages/*/ui/` |
| `data-part` | 60 | 732 | 6 | 798 | `710` single-quoted literals -> `636` unique (`42` collide, e.g. `title` 6x, `body` 5x); also used for CSS/internal parts |
| `data-action` | 0 | 205 | 0 | 205 | `174` single-quoted literals -> `164` unique (`9` collide, e.g. `close-detail` 3x, `clear-filter` 2x) |
| `data-field` | 0 | 27 | 0 | 27 | Local to form/settings fields |
| `data-widget` | 2 | 19 | 0 | 21 | Widget hosts only |
| `data-section-id` | 0 | 12 | 0 | 12 | Settings sections |
| `data-nav-key` | 0 | 11 | 0 | 11 | Navigation items |
| `data-key` / `data-view` / `data-tab-id` / `data-wb-view` / `data-tab` / `data-node-id` | 2 | 23 | 0 | 25 | Fragmented (`9` / `5` / `4` / `3` / `2` / `2`) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

Within a `19`-line lexical window around each of the `639` literal interactive
creation sites (checking `id`, `name`, `data-part`, `data-action`,
`data-testid`, `data-field`, `data-tab`, `data-tab-id`, `data-key`, `data-id`,
`data-nav-key`, `data-view`; excluding positional `part` arguments passed to
wrappers like `makeEl`), `351/639` (`54.9%`) carry at least one local
identifier and `288/639` (`45.1%`) carry none; `235/639` set
`aria-label`/`aria-labelledby` locally; `31/40` `<a>` sites assign `href`
locally; and `112/639` (`17.5%`) sit inside a loop or `.map`/`.flatMap`/
`.forEach` callback.

Eight concrete testability hazards MUST be solved structurally:

1.  **Light-DOM compound internals:** `<imp-button>` sets `role="button"` on
    itself (`clients/web/components/button.ts:71`), whereas `<imp-input>`
    mounts `3` inner controls (`[data-part="control"]`, `clear`, `reveal`,
    `clients/web/components/input.ts:57-67`), `<imp-switch>` mounts
    `button[role="switch"][data-part="control"]` plus a hidden input
    (`switch.ts:51-59`), and `<imp-checkbox>` mounts
    `input[type="checkbox"][data-part="control"]` (`checkbox.ts:36`).
2.  **Hidden and file inputs:** `2` `input[type="hidden"]`
    (`select.ts:133`, `switch.ts:59`) are non-interactive form mirrors; `3`
    `input[type="file"]` (`composer.ts:161`,
    `packages/workbench/ui/feedback.ts:4217`, and
    `packages/workbench/ui/omnibox.ts:6062`, the last
    called `3x` via `makeHiddenFileInput`) are visually hidden and require
    CDP `DOM.setFileInputFiles`.
3.  **Trusted-event confirm gates:** `<imp-confirm-gate>` enforces
    `requireTrusted: true`, `CONFIRM_GUARD_MS = 350`
    (`clients/web/components/confirm_gate.ts:13`, `58`, `267-268`), and
    optional `requireMatch` text (line 241). Synthetic `.click()` fails.
4.  **Opaque sandboxed `<imp-frame>`:** `clients/web/components/frame.ts:267`
    sets `sandbox="allow-scripts"` (no `allow-same-origin`), so parent-page
    `querySelector` and `iframe.contentDocument` cannot inspect `computer`
    (`mode = "frame"`).
5.  **Declarative `imp.view@1` nodes:** `clients/web/core/mount.ts:381-382`
    creates `n.tag` dynamically and stamps `data-node-id = n.id`.
6.  **Lazy-materialized Settings sections:**
    `packages/workbench/ui/settings.ts:11510` (`materializeSection`) mounts
    section bodies on demand; collapsed sections are absent from initial DOM.
7.  **Topbar-projected controls:** `7` files dispatch
    `imp-workbench-view-actions` to mount per-view tabs and actions inside
    `topbar.ts`, outside `[data-wb-view=<id>]`.
8.  **Opt-in packages & conditional states:** `computer`
    (`packages/computer/plugin.toml:5`), `flywheel`
    (`packages/flywheel/plugin.toml:5`), and `cos`
    (`packages/cos/package.toml:12`) default to `default_enabled = false`, and
    surfaces like `renderSignedOutScreen`, `failCard`, `mountDirectStoreShell`,
    and iOS-UA `#open-app` on `/pair` require dedicated fixtures.

--------------------------------------------------------------------------------

## 4. Core Model: Five Irreducible Fractal Primitives

The Spec engine is **domain-agnostic and fractal**. It is NOT hardcoded to
Impromptu's root repository or even to web UIs. Every capability -- authoring,
syncing, measuring coverage, verifying, generating media, selecting affected
work, and enforcing gates -- reduces to five primitives:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| # | Primitive | Signature / Core Fields | Responsibility |
|---|---|---|---|
| 1 | **`SpecNode`** | `{ id, kind, status, intent, parent, includes[], edges[], tags[], cardinality }` | Pure conceptual unit at any scale (control, overlay, view, journey, CLI cmd, API op, package, workspace, external project). Zero CSS selectors or line numbers. |
| 2 | **`Projection`** | `observe(target, scope) -> ObservedSet` and/or `emit(spec, scope) -> Artifact` | Uniform interface for every downstream observer/consumer/generator (`web-ast`, `web-cdp-dom`, `programmatic-verify`, `screenshots`, `video`, `ios-wkwebview`, `cli`, `api`, `docs`, `codegen`). |
| 3 | **`Binding`** (Rust: `SpecBinding`) | `(spec_id, projection_id) -> { locator, owner_file, fixture, trigger, oracle, meta }` | Connects a conceptual `SpecNode` to one projection's concrete surface. Powers `--sync` and diff-scoped `--affected` without polluting `SpecNode`. Named `SpecBinding` in Rust to avoid colliding with `core::protocol::Binding` and `FlywheelBinding`. |
| 4 | **`Coverage`** | `{ spec_total, covered, missing[], extra[], drifted[], pct, by_kind, children[] }` | Pure set algebra comparing `S` (in-scope `SpecNode`s) against `O` (`ObservedSet`), with `drifted` disjoint from `covered`, scoped `extra`, and exact fractal rollup `parent = own + sum(children)`. |
| 5 | **`Gate`** | `GatePredicate(status, projection_id, rule)` + `GateTriggerBinding(trigger) -> Receipt` | Splits a pure, offline, fail-closed predicate over `Coverage` (never throttled or auto-paused) from its optional execution/trigger binding (CI, Flywheel `check_cmd`, or async `packages/automations`). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

Each primitive is irreducible: dropping `Binding` leaks file paths and
fixtures into `SpecNode`; dropping `Projection` hardcodes one runner per
consumer; dropping `Coverage` collapses bidirectional drift into a boolean;
dropping `Gate` mixes measurement with lifecycle policy (blocking spec-first
`draft` authoring).

### 4.1 Core Data Contract (`packages/specs/` & JSON Wire Shape)

The first four primitives plus `GatePredicate` live in a small, L1-pure,
repository-agnostic `packages/specs/` crate modeled on
`packages/permissions/Cargo.toml:20-28`: `reqwest`-free, `tokio`-free, zero
production `impromptu_store` dependency, and zero `packages/flywheel` or
`packages/automations` dependencies. This keeps `l2_sibling_dep_edges = 0` and
`oss_l2_sibling_dep_edges = 0` (`tools/verify/arch_ratchet.toml:7`, line 27),
leaves `oss_plugin_edges_to_permissions = 2` (line 32) untouched, and adds zero
lines to `core/`. The Rust binding type is named **`SpecBinding`** to avoid
colliding with `core::protocol::Binding` (`core/src/protocol/mod.rs:15`) and
`FlywheelBinding` (`packages/flywheel/src/triage.rs:324`).

```rust
pub enum SpecStatus {
    Draft,
    Proposed,
    NeedsReview,
    Landed,
    Deprecated,
}

pub enum Cardinality { One, Many } // Many = repeated item template

pub struct SpecEdge {
    pub kind: EdgeKind, // Opens | Closes | NavigatesTo | StepOf | DependsOn
    pub target: SpecId,
}

pub struct SpecNode {
    pub id: SpecId,                  // [a-z0-9][a-z0-9._-]{0,127}
    pub kind: SpecKind,              // scope | feature | ui.view | ui.overlay
                                     // | ui.control | ui.journey | cli.cmd
    pub status: SpecStatus,
    pub intent: String,              // concise human-readable title/purpose
    pub parent: Option<SpecId>,      // enclosing scope, view, or overlay
    pub includes: Vec<IncludeRef>,   // child spec.toml files (scope nodes)
    pub edges: Vec<SpecEdge>,
    pub tags: BTreeSet<String>,
    pub cardinality: Cardinality,
}

pub struct SpecBinding {
    pub spec_id: SpecId,
    pub projection_id: String,
    pub locator: Option<String>,     // e.g. data-imp-id (never CSS/line no.)
    pub owner_file: Option<String>,  // scope-relative path
    pub fixture: Vec<String>,
    pub trigger: Option<TriggerSpec>,
    pub oracle: Option<OracleSpec>,
    pub meta: BTreeMap<String, serde_json::Value>,
}

pub struct ObservedItem {
    pub id: Option<SpecId>,          // None => unannotated live/AST element
    pub fingerprint: String,         // diagnostic path/tag when id is None
    pub kind: SpecKind,
    pub owner_file: Option<String>,  // scope-relative path (AST/code)
    pub parent: Option<SpecId>,      // live enclosing view_id / overlay_id
    pub instances: u32,              // >= 1; > 1 valid iff Cardinality::Many
    pub passed: bool,                // oracle outcome (verify/media)
    pub detail: Option<String>,      // failure or artifact pointer
}

pub struct ConsumerCoverage {
    pub projection: String,
    pub scope_id: SpecId,
    pub status: SpecStatus,
    pub spec_total: usize,           // |S|
    pub covered: usize,              // |(S ∩ O) \ drifted|
    pub missing: Vec<SpecId>,        // S \ O (phantom / unvisited / unemitted)
    pub extra: Vec<ExtraItem>,       // O \ S_all (unmapped or unannotated)
    pub drifted: Vec<DriftItem>,     // in S ∩ O, wrong file/parent/kind/oracle
    pub pct: Option<f64>,            // floor_2dp(100 * covered / spec_total)
    pub by_kind: BTreeMap<String, KindCount>,
    pub children: Vec<ConsumerCoverage>,
}

/// Pure, offline, Store-free policy predicate (never throttled/auto-paused).
pub struct GatePredicate {
    pub status: SpecStatus,
    pub projection: String,          // projection id or "*"
    pub rule: GateRule,              // Hard { min_pct, max_* } | Advisory
}

/// Pluggable execution/trigger wiring kept separate from GatePredicate.
pub struct GateTriggerBinding {
    pub predicate: GatePredicate,
    pub triggers: Vec<GateTrigger>,  // Doctor | Ci | PrePush | HealthCmd
                                     // | Automation { name }
}
```

### 4.2 Set Algebra and Fractal Rollup

For a scope `R`, projection `P`, and lifecycle status `L`, let `S` be the
`SpecNode`s in `R` with `status == L` whose `kind` matches `P.applies_to`, and
let `O` be the `ObservedSet` returned by `P.observe(target, R)` (for
multi-cell projections like `screenshots`, `S` is expanded over declared
`(node_id, viewport, scheme)` cells):

-   `matched = S ∩ O` (items in `O` carrying an `id ∈ S`).
-   `drifted = { x ∈ matched | (x.owner_file.is_some() && x.owner_file !=
    bind.owner_file) || (x.parent.is_some() && x.parent != node.parent) ||
    x.kind != node.kind || !x.passed || (node.cardinality == One &&
    x.instances > 1) }` (`owner_file` and `parent` are checked only when
    `Some`, since `web-cdp-dom` omits `owner_file` and `web-ast` may omit
    runtime `parent`).
-   `covered = |matched \ drifted|` (`drifted` is strictly disjoint from
    `covered` inside `S ∩ O`, so a moved, duplicated, or failing node can
    NEVER count toward `100.0%`).
-   `missing = S \ O`. Together these partition `S` exactly:
    `spec_total == covered + drifted.len() + missing.len()`.
-   `extra = O \ S_all` (observed items with `id == None` or `id` absent from
    the entire scope's valid `SpecNode` set; see Section 4.3 for `draft` items
    seen live).
-   `pct = None` when `|S| == 0` (passes iff `extra` is empty), else
    `floor(10000 * covered / |S|) / 100.0` (matching `_floor_pct` in
    `tools/verify/_coverage.py:229`, so `999/1000` is `99.90%`, never
    `100.00%`).

**Fractal composition across three scopes:**

1.  **Package scope:** `packages/tasks/spec.toml` is a valid standalone Spec
    root with `spec_root = "packages/tasks"`. All `owner_file` paths inside it
    are relative to `spec_root` (e.g. `ui/index.ts`), so running
    `--spec packages/tasks/spec.toml` works identically standalone or composed.
2.  **Workspace / app scope:** Root `specs/feature-map.toml` declares
    `[[include]]` pointing to child `spec.toml` files, canonicalizing each
    child's `owner_file` to `<child_root>/<owner_file>` on load.
3.  **External project scope:** Any user web, CLI, or API project (for example
    `../my-app/spec.toml`) uses the exact same schema via
    `--root ../my-app --spec spec.toml`, setting its own `[spec].id_attr`
    (default `"data-imp-id"`) and `[[projection]]` adapters.

**Composition invariants (fail closed on load):** (a) `[[include]]` forms a
strict tree (cycles and diamond double-includes rejected); (b) resolved paths
MUST stay inside the enclosing root after symlink resolution; (c) every child
node ID MUST start with `<namespace>.` (preventing `tasks` from claiming
`swarm.*`); (d) duplicate IDs across parent, siblings, and `--overlay` files
are rejected; (e) every `owner_file` MUST stay inside its owning `spec_root`;
(f) cross-package `[[ui.journey]]` nodes live in the parent scope's `own` set
so they are counted exactly once.

Because scopes are pairwise disjoint, rollup is exact addition (never an
average of child percentages):

```text
parent.spec_total = own.spec_total + sum(c.spec_total for c in children)
parent.covered    = own.covered    + sum(c.covered    for c in children)
parent.missing    = own.missing    U union(c.missing  for c in children)
parent.extra      = own.extra      U union(c.extra    for c in children)
parent.drifted    = own.drifted    U union(c.drifted  for c in children)
parent.pct        = floor_2dp(100 * parent.covered / parent.spec_total)
```

Every `extra` item (`id == None` or unknown `id`) is scoped to **exactly one**
owning `Projection`/package scope root: file-backed observations (`web-ast`,
`cli`, `docs`) attach to the deepest child whose `spec_root` contains
`owner_file`; live DOM observations attach to the child owning the enclosing
`view_id`/`overlay_id`; everything else attaches to the root scope's
`own.extra`. Thus `parent.extra` is a disjoint union
(`|parent.extra| == |own.extra| + sum(|c.extra|)`): no stray element disappears
and no unmapped item is ever double-counted from package to workspace.

### 4.3 Lifecycle States, Promotion, and Anti-Gaming Rules

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| `SpecStatus` | Default `Gate` Rule | `specs/README.md` Analog | v1 `FeatureStatus` Mapping | Live-App Presence Rule |
|---|---|---|---|---|
| `draft` | Advisory (`0% -> 100%` reported) | `draft` | `planned` (early) | MUST NOT render in shipped default UI |
| `proposed` | Advisory (`0% -> 100%` reported) | `review` | `planned` | MUST NOT render in shipped default UI |
| `needs_review` | Advisory (`0% -> 100%` reported) | `review` / `active` | `planned` / `partial` | MUST NOT render in shipped default UI |
| `landed` | **Hard:** `100.0%`, `0` missing, `0` extra, `0` drifted | `landed` | `implemented` (and `degraded` keeps `health` tag) | MUST exist, match binding, and pass all required projections |
| `deprecated` | **Hard while live:** mapped + verified; `0` new refs | (none) | `deprecated` | Requires `notes`; removed from Spec once deleted from code |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

-   **Existing `[[feature]]` compatibility:** v1 `FeatureStatus`
    (`packages/flywheel/src/feature_map.rs:142-148`) stays accepted on
    `[[feature]]` entries during Phase 1 (mapped to `SpecStatus` plus optional
    `health = "degraded" | "partial"` tag so `workflow.ci`'s `degraded` signal
    is preserved for Flywheel triage). New UI/fractal nodes use `SpecStatus`
    directly, and v1 `FeatureStatus` is retired in Phase 4 so structured specs
    keep one lifecycle enum (not a third alongside `specs/README.md`).
-   **Promotion gate:** Flipping a node to `landed` requires `100.0%` across
    every required `Projection` for its `kind` in the same change.
-   **Anti-gaming invariant:** A developer MUST NOT silence a failing control
    by tagging shipped UI `draft`, `proposed`, or `needs_review`. For
    `web-cdp-dom`, `live_default ⊆ landed ∪ deprecated`: if a pre-`landed` ID
    renders in the live app on a default/required fixture, it is emitted in
    `extra` (`reason = "unpromoted_live_node"`) and fails CI until promoted to
    `landed` (or gated behind an explicit opt-in `preview` fixture tagged on
    the node). Demoting `landed -> draft|proposed|needs_review` while the ID
    remains in source fails unless the ratchet waiver env vars are set.

### 4.4 Flipping the Arrow: `Code -> Spec` to `Spec -> Code + Tests + Media`

1.  **Stage A (Phases 1--2, `Code -> Spec`):** Extract every existing view,
    overlay, and control from live `HEAD` into `packages/<pkg>/spec.toml` and
    `specs/feature-map.toml` using `--sync` + human-authored `intent` and
    `oracle` fields.
2.  **Stage B (Phases 3--4, `Spec <-> Code`):** Lock `landed` nodes at
    `100.0%` across AST, CDP DOM, verification, screenshots, and video.
3.  **Stage C (Spec-first, `Spec -> Code + Tests + Media`):** Because
    `SpecNode` contains zero CSS selectors or line numbers, a `codegen`
    projection implements `emit(spec)` to generate `*.spec.gen.ts` typed ID
    constants (`TASKS_IDS.createDialog`, `TASKS_IDS.newTaskBtn`), route/param
    tables, fixture stubs, and `imp.view@1` scaffolds directly from `draft` or
    `landed` specs. Code imports generated constants instead of raw strings,
    turning typos and deleted IDs into compile-time `tsc` errors.

--------------------------------------------------------------------------------

## 5. Pillar 1 — Application Spec Schema v2, Identity & Fixtures

### 5.1 File Layout and `schema_version = 2` TOML

Every Spec entry lives in **exactly one** file (zero duplication):

-   `specs/feature-map.toml` (root workspace Spec, `schema_version = 2`):
    retains the existing path during Phases 1--4 to avoid churning `12` OSS
    references and downstream `--overlay` callers. Holds `[spec]`, `14`
    `[[include]]` entries, root `[[feature]]` records, `[ui.matrix]`, shared
    `[[ui.fixture]]` presets, `[[projection]]`, `[[gate]]`, root-owned
    server-HTML nodes (`state/http/src/device_auth_handlers.rs`), and
    cross-package `[[ui.journey]]` flows. (An optional single-change rename to
    `specs/app.toml` is deferred past Phase 4; if done, it deletes the old path
    with no symlink or duplicate.)
-   `14` child `spec.toml` sidecar files (one per UI root, following
    `packages/flywheel/cos.toml:1-8` rather than adding a seventh slot to
    `PackageSlots` at `core/src/pkg/manifest.rs:152-166`):
    `clients/web/spec.toml`, `clients/mobile/spec.toml`, `agent/spec.toml`, and
    `packages/<pkg>/spec.toml` for each of the `11` UI-bearing packages.
    External projects need zero `package.toml`. Each
    file holds only ~`10`--`350` entries (~`5`--`120` KiB), far below
    `MAX_FEATURE_MAP_BYTES` (`2 MiB`,
    `packages/flywheel/src/feature_map.rs:39`), and eliminates merge conflicts
    between parallel package changes. Entries are sorted deterministically by
    `id` within each table, with **no** hand-maintained count comments.
-   Downstream `--overlay <path>` manifests continue to work unchanged: v1
    overlays (`schema_version = 1`, `[[feature]]`-only) remain accepted in
    Phase 1 while overlays migrate to `schema_version = 2`, then v1 support is
    removed in Phase 4.

Typed TOML tables lower directly into the five primitives (`SpecNode` +
`SpecBinding` + `Projection` + `Gate`). Authoritative `landed` Specs stay
VCS-versioned (never mutable Store nodes) so code, spec, tests, and ratchets
change and roll back atomically. `[spec].root` always resolves relative to the
containing manifest's parent directory (and MUST stay inside `--root` after
symlink resolution); `[[include]].path` and `owner_file` resolve relative to
that resolved `[spec].root`. Example root snippet
(`specs/feature-map.toml`):

```toml
schema_version = 2

[spec]
id = "impromptu"
title = "Impromptu Application Spec"
root = ".."                # relative to this file's dir; bounded by --root
id_attr = "data-imp-id"

[[include]]
path = "packages/tasks/spec.toml"
namespace = "tasks"

[ui.matrix]
seed_epoch_ms = 1798740000000
timezone = "UTC"
locale = "en-US"
web_required_viewports = ["390x844", "1280x800", "1440x900"]
web_extended_viewports = ["844x390"]
web_schemes = ["dark", "light"]
ios_modes = [
  "portrait-dark", "portrait-light", "portrait-dark-kb", "landscape-dark",
]

[[projection]]
id = "web-cdp-dom"
applies_to = ["ui.view", "ui.overlay", "ui.control"]
capabilities = ["observe"]

[[gate]]
status = "landed"
projection = "web-cdp-dom"
rule = { min_pct = 100.0, max_missing = 0, max_extra = 0, max_drifted = 0 }
trigger = ["ci", "pre_push"]

[[gate]]
status = "proposed"
projection = "*"
rule = { mode = "advisory" }
trigger = ["doctor", "ci", "automation:nightly"]
```

Example child package snippet (`packages/tasks/spec.toml`, also valid as a
standalone root; an external project's `spec.toml` looks identical):

```toml
schema_version = 2

[spec]
id = "tasks"
title = "Tasks Package Spec"
root = "."                 # relative to this file's dir (packages/tasks)
id_attr = "data-imp-id"

[[ui.view]]
id = "tasks.board"
status = "landed"
intent = "Primary tasks board with Pipeline and Explore sub-views"
kind = "page"              # page|detail|subview|aux|route|fallback|zone_a
page = "tasks"
mode = "module"            # module | frame | html | zone_a
route = "/?view=tasks"
composer = false
platforms = ["web", "ios"]
[ui.view.bind]
owner_file = "ui/index.ts"
fixture = "populated"
expect_text = "Harden SSE reconnect backoff"
states = ["populated", "empty", "error"]

[[ui.overlay]]
id = "tasks.create-dialog"
status = "landed"
intent = "Create a new task with title, status, and priority"
parent = "tasks.board"
presentations = ["dialog"] # e.g. ["drawer", "sheet"] for responsive pairs
[ui.overlay.bind]
owner_file = "ui/index.ts"
fixture = "populated"
open = { control = "tasks.board.new-task-btn", action = "click" }
close = ["escape", "close_button", "outside"]

[[ui.control]]
id = "tasks.board.row.open"
status = "landed"
intent = "Open a task row in the split detail pane"
parent = "tasks.board"
control_kind = "button"
cardinality = "many"       # one template ID for N rows (paired w/ data-imp-key)
door = "read"              # read | two_way | one_way (core::tool::DoorClass)
edges = [{ kind = "opens", target = "tasks.detail" }]
[ui.control.bind]
owner_file = "ui/tasks_pipeline.ts"
fixture = "populated"
action = { kind = "click" }
oracle = { kind = "view_visible", target = "tasks.detail" }

[[ui.journey]]
id = "tasks.journey.create-and-open"
status = "landed"
intent = "Open New Task dialog, submit a task, and inspect its detail pane"
fixture = "populated"
steps = [
  { visit = "tasks.board" },
  { act = "tasks.board.new-task-btn", hold_ms = 250 },
  { act = "tasks.create-dialog.title", value = "Verify Spec v2" },
  { act = "tasks.create-dialog.submit", expect = "tasks.detail" },
]
```

Generic/non-UI entries (for CLI, API, docs, or external projects) use
`[[node]]` + `[[binding]]` with the exact same `id`, `kind`, `status`,
`intent`, `parent`, `edges`, and `tags` fields. Notice `owner_file` is the
only file-level binding -- **zero line numbers and zero CSS selectors** are
permitted anywhere in a `spec.toml` (enforced by `validate_feature_map`).

### 5.2 Stable, Zero-Drift Identity (`data-imp-id`)

-   **ID grammar:** `<namespace>.<surface>[.<group>].<name>`, matching
    `^[a-z0-9][a-z0-9._-]{0,127}$` (reusing `MAX_FEATURE_ID_LEN = 128`).
    Existing `data-part` stays strictly for CSS/internal component anatomy;
    `data-action` stays for event delegation; the `95` `data-testid` writes
    across `5` files migrate to `data-imp-id` and retire in Phase 4.
-   **DOM attributes:**
    -   `data-imp-id="<spec_id>"` on every view root, overlay host, and
        interactive control host (configurable via `[spec].id_attr` for
        external projects).
    -   `data-imp-key="<item_key>"` on repeated instances of a
        `cardinality = "many"` template control (e.g. task ID or message ID).
    -   `data-imp-owner="<view_id>"` on controls projected outside their
        owning view's DOM subtree (specifically the `7`
        `imp-workbench-view-actions` topbar publishers and `document.body`-
        mounted Top-Layer overlays when `data-anchor-owner` is absent).
-   **Light-DOM compound-component rule:** Because Impromptu components are
    Light-DOM, a single `<imp-*>` host MUST NOT cause double-counting of its
    internal `[data-part]` children:
    -   *Primary inner control:* `[data-part="control"]` (and
        `[data-part="trigger"]`) directly owned by a CEM host (`<imp-input>`,
        `<imp-switch>`, `<imp-checkbox>`, `<imp-select>`, `<imp-textarea>`)
        inherits the host's `data-imp-id` and collapses into that one node.
    -   *Secondary interactive parts:* Built-in sub-controls declared in a
        CEM-derived part map (e.g. `<imp-input>` `clear`/`reveal`,
        `<imp-dialog>` close button, `<imp-confirm-gate>` cancel/confirm/match
        input, `<imp-tabs>` tab buttons, `<imp-menu>` items) resolve to
        `<host_id>#<part>` as a synthetic runtime/locator suffix (not a stored
        `SpecId`, since `#` lies outside `^[a-z0-9][a-z0-9._-]{0,127}$`), or to
        a stored `SpecId` `<host_id>.<item_id>` for authored tab/menu
        items. Primitive sub-part mechanics are verified once per component in
        `clients/web/spec.toml` and exercised automatically when present on a
        host (e.g. `clear` when `clearable` is set, every authored menu item
        and tab item individually).
    -   *Self-interactive hosts:* `<imp-button>` (`role="button"` on host) is
        one node with zero inner interactive parts.
-   **Responsive overlay pairs:** Each of the `7` desktop/mobile pairs (e.g.
    `tasks_pipeline.ts:3255` drawer + `3267` sheet) is **one** conceptual
    `[[ui.overlay]]` with `presentations = ["drawer", "sheet"]` (or
    `["popover", "sheet"]`). Both DOM hosts carry the same `data-imp-id`; the
    runner asserts the desktop presentation opens at `1280x800`/`1440x900` and
    the sheet presentation opens at `390x844` (never both visible at once).
-   **Factory call-site forwarding:** Every fixed-tag factory (`mkButton`,
    `createBtnEl`, `hBtn`, `mkBtn`, `ab`, `mountModal`, `mountOverlayShell`,
    `createDecisionSnoozeMenu`, `confirmGate`) takes a **required** `specId`
    parameter (e.g. `confirmGate({ specId, ... })`) and stamps `data-imp-id`
    on the returned element. The AST gate marks factory definitions with
    `@spec-factory` (or infers forwarding) and requires a string-literal (or
    generated constant) `specId` at every **call site**, not inside the
    factory body.
-   **Declarative `imp.view@1` nodes:** `clients/web/core/mount.ts:382`
    already sets `data-node-id = n.id`. When mounting a spec-registered view
    with `id = V`, `mount.ts` stamps `data-imp-id = "${V}.${n.id}"` on
    interactive nodes (for user-authored ad-hoc views in `views.host`, a
    scoped `cardinality = "many"` template `views.host.custom-node` applies).
-   **`drivable.ts` alignment:** `ImpElement` MAY default `DrivableSpec.key`
    to `data-imp-id` when omitted, without altering `isInConfirmScope`
    (`clients/web/core/drivable.ts:76`).

### 5.3 Deterministic Fixtures and 100% Reachability

Zero `landed` views, overlays, or controls may be marked "unreachable in
tests". `tools/verify/visual_matrix_seed.mjs` is extended from one static
snapshot into a composable preset registry `createSeededApi({ fixtures, ... })`
with `reset()` and `snapshot()`/`restore()` between mutating steps:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Fixture ID | Seeded State / Precondition | Unlocks |
|---|---|---|
| `populated` | Default deterministic graph (`seed_epoch_ms`, UTC, `en-US`, all `3` opt-in packages enabled) | All `14` pages, `6` detail panes, `8` aux views, `3` aliases, active rows |
| `empty` | Zero messages, tasks, automations, diffs, drafts, views, agents | Empty-state cards, zero-state CTAs, first-run buttons |
| `error` | Injects `500`/`409`/degraded-space/stale-rev responses per route | Retry buttons, conflict `Confirm latest`, error callouts, rollback toasts |
| `offline` | `navigator.onLine = false` + queued pending outbox + failed sync | `Sync & Queue` popover, queued `Undo`, offline-disabled states |
| `pending-approval` | Pending `one_way` decisions, staged view widening, active mid-turn agent | Decision cards, snooze/options menus, widening gates, agent stop dialog |
| `zero-provider` | No configured model providers | `Welcome to Impromptu` onboarding sheet, provider setup CTAs |
| `multi-provider-quota` | Multiple providers, slots, guardrails, `5m`--`7d` history windows | Quota provider tabs, `guardrails`/`slots` aliases, drawer window tabs |
| `multi-actor` | `sovereign_actors.len() > 1`, shared spaces, members, channels, agents | Space filter overlay, Spaces subtabs, share-promote gate, mention filters |
| `update-available` | Pending UI/server/plugin update + config notices + inactive shortcuts | `versions.ts` update confirm gate, config notices, `sc:inactive` disclosure |
| `auth-and-fallback` | Signed-out session, shell boot error, direct-store fallback mode | `renderSignedOutScreen`, `shell_boot` `failCard`, `mountDirectStoreShell` |
| `pairing` | `/pair` (multi-store, `#code=`, rejected query, iOS UA) + Store bootstrap | `STATIC_PAIR_HTML` (`5` controls incl. `#open-app`), `button#go` |
| `zone-a` | `7` Zone A controller states + staged share/voice captures | All `7` Zone A screens, `5` mobile overlays, `share_intake`, `voice_recorder` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

A second execution backend, `--store=temp-imp`, spawns the real compiled `imp`
binary against an ephemeral `mkdtemp` SQLite Store (matching
`visual-checks.yml:97-153` `web-server-visual`) so `one_way` mutations,
`/pair`, and Store bootstrap pairing are verified end-to-end against real Rust
handlers, not only the seeded loopback API. Every `[[ui.control]]` inside a
lazy Settings section or nested overlay declares an ordered `preconditions`
chain (e.g. `[{ open = "workbench.settings.sec.permissions" }]`), resolved
automatically by the runner with zero manual sleep calls (using
`waitForVisualSettle` and deterministic clock injection).

--------------------------------------------------------------------------------

## 6. Pillar 2 — Three-Layer Sync, 100% Bijection & Coverage Matrix

### 6.1 Three-Layer Sync Across Additions, Deletions, and Movements

Keeping the Spec permanently synchronized with code uses three complementary
layers -- no single layer can be bypassed:

1.  **Layer 1 — In-source `data-imp-id` + `--sync` auto-updater:**
    `tools/verify/spec.sh --sync` runs `web-ast` (and optionally ingests a
    live `web-cdp-dom` observation) and rewrites only the owning `spec.toml`
    files deterministically:
    -   *Additions:* inserts a sorted stub entry with `owner_file`, inferred
        `control_kind`, and `parent`, **with `oracle = { kind = "pending" }`**
        (or `status = "draft"` when `--draft` is passed). **Anti-rubber-stamp
        rule:** `validate_feature_map` and `doctor.sh` REJECT any `landed`
        entry with empty `intent` or `oracle = { kind = "pending" }`.
        `--sync` eliminates boilerplate; it can never fabricate a passing test.
    -   *Deletions:* removes `landed`/`deprecated` entries absent from both
        AST and live DOM (only with explicit `--prune`, or reports them and
        exits non-zero under `--sync --check`). Never deletes `draft`,
        `proposed`, or `needs_review` entries.
    -   *Movements:* when an existing `data-imp-id` moves to a new file or a
        new enclosing view/overlay, `--sync` updates `bind.owner_file` and/or
        `parent` in place (preserving `intent`, `oracle`, and `edges`), and
        moves the stanza across `spec.toml` files when relocated to another
        package (flagging a namespace rename if the prefix changed).
2.  **Layer 2 — Fast `< 2 s` parallel static AST gate (`web-ast`):**
    Uses the already-resolved TypeScript compiler API (`--tsc`, matching
    `clients/web/scripts/mangle_js.ts:5-7`) across `worker_threads`
    (`setParentNodes = false`, LPT size-sorted buckets, content-hash cache
    keyed by `(file_sha256, tsc_version)`), plus a Python/HTML parser pass
    over the `2` Rust-embedded HTML pairing constants and `4` `*.view.json`
    files. Resolves wrapper chains, aliases, re-exports, tuple destructuring,
    and `@spec-factory` call sites. Fails on: (a) any interactive/overlay
    creation site or factory call missing a literal `data-imp-id`/`specId`,
    (b) duplicate `data-imp-id` literals (except declared responsive pairs),
    (c) `ast - spec != ∅` (unmapped ID), (d) `spec_landed - ast != ∅` (dead
    ID), and (e) `ast.owner_file != bind.owner_file` (file move).
3.  **Layer 3 — Live CDP DOM / Shadow-DOM / iframe bijection
    (`web-cdp-dom`):**
    Boots the real compiled bundles across every required fixture, view,
    subtab, disclosure, and overlay, and asserts `live - spec == ∅`,
    `spec_landed - live == ∅`, and `live.parent == node.parent` (catching
    `view_id`/`modal_id` containment moves, dynamic `mount.ts` nodes,
    computed/conditional tags, and dead branches that exist in AST yet never
    mount live).

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Code Change | Layer 2 (`web-ast`, `< 2 s`) | Layer 3 (`web-cdp-dom`, live) | `--sync` Remediation |
|---|---|---|---|
| Add control without `data-imp-id` | Fails: `extra` (unannotated site) | Fails: `extra` (`id = null`) | Author adds `data-imp-id`, then `--sync` |
| Add control with new `data-imp-id` | Fails: `extra` (`ast - spec`) | Fails: `extra` (`live - spec`) | Inserts stub; author fills `intent` + `oracle` |
| Delete control from code | Fails: `missing` (`spec - ast`) | Fails: `missing` (`spec - live`) | `--sync --prune` removes `landed`/`deprecated` entry |
| Hide control behind dead `if (false)` | Passes (still in AST) | Fails: `missing` (`spec - live`) | Fix fixture/branch or delete dead code + entry |
| Move control to another file (same view) | Fails: `drifted` (`owner_file`) | Passes | Updates `bind.owner_file` in place |
| Move control from view into modal/tab | Passes (if same file) | Fails: `drifted` (`parent` mismatch) | Updates `parent` (`view_id` -> `overlay_id`) |
| Move control to another package | Fails: `drifted` + namespace check | Fails: `drifted` (`parent`) | Moves stanza to target `spec.toml`; re-prefixes ID |
| Rename / split / merge ID | Fails: old `missing` + new `extra` | Fails: old `missing` + new `extra` | `--sync --prune` + author reviews new `oracle` |
| Add `draft`/`proposed` Spec node first | Advisory (`0%`, no failure) | Advisory (fails only if live on default) | Implement code, hit `100%`, promote to `landed` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 6.2 Live CDP Enumeration Rules

On each settled `(fixture, view, overlay, viewport, scheme)` state, the
enumerator collects every element matching:

```text
button, a[href], input:not([type="hidden"]), select, textarea, summary,
[contenteditable=""], [contenteditable="true"],
[contenteditable="plaintext-only"],
[role="button"], [role="link"], [role="tab"], [role="menuitem"],
[role="menuitemcheckbox"], [role="menuitemradio"], [role="switch"],
[role="checkbox"], [role="radio"], [role="option"], [role="combobox"],
[role="slider"], [role="spinbutton"], [role="textbox"], [role="searchbox"],
[role="treeitem"], [tabindex]:not([tabindex^="-"]),
imp-button, imp-input, imp-textarea, imp-select, imp-switch, imp-checkbox,
imp-tabs, imp-filter-box, imp-chip[interactive], imp-chip[removable],
imp-omnibox, imp-composer, imp-canvas-annotator,
imp-section, imp-decision-card
```

Plus overlay hosts: `DEFAULT_OVERLAY_SELECTOR`
(`clients/web/tests/interaction_roundtrip.ts:84-95`) extended with
`dialog[open]` and `[role="alertdialog"]`.

-   **Traversal:** (1) Light-DOM tree; (2) any open/closed Shadow DOM via CDP
    `DOM.getDocument({ depth: -1, pierce: true })` (future-proofing Impromptu
    and supporting external web-component projects, even though Impromptu's
    own TS has `0` `attachShadow` calls today); (3) opaque
    `sandbox="allow-scripts"` `<imp-frame>` documents via
    `Target.setAutoAttach({ autoAttach: true, flatten: true })`,
    `Page.getFrameTree`, and `Page.createIsolatedWorld` (so `computer`'s
    `watch_app.ts` controls and `expect_text` are inspected and clicked via
    frame-offset viewport coordinates).
-   **Visibility & exclusions:** Skips elements that are `hidden`,
    `display: none`, `visibility: hidden`, `inert`, inside
    `aria-hidden="true"` (which excludes the `2` inert drag-preview ghosts at
    `views_catalog.ts:794` and `bottombar.ts:2359`), or `input[type="hidden"]`.
    Any visible control inside `aria-hidden="true"` that remains keyboard-
    focusable (lacking `inert` and `tabindex="-1"`) is flagged as an
    accessibility violation rather than silently skipped.
    Exception: `input[type="file"]` is enumerated even when visually hidden
    if attached to a visible trigger. Scrollable containers with
    `tabindex="0"` and `role="region"` (e.g. `diff_view.ts:505`) are
    classified as focusable scrollers, not missing buttons.
-   **Containment resolution:** An element's live `parent` is resolved in
    order: (1) explicit `data-imp-owner`, (2) nearest ancestor overlay host
    with `data-imp-id`, (3) `data-anchor-owner` chain (for `document.body`-
    portaled popovers), (4) nearest ancestor view root with `data-imp-id`,
    (5) the root scope's configured shell ID (`workbench.shell` for Impromptu
    global chrome, or the root scope's `own` set for external projects).

### 6.3 Dynamic Items, Conditional States, and Side-Effect Isolation

-   **Dynamic / repeated items (`cardinality = "many"`):** `N` chat messages,
    `N` task rows, or `N` schema-driven Settings fields collapse to **one**
    canonical template `SpecNode` per item-control type (e.g.
    `swarm.chat.msg.react`, `tasks.board.row.open`,
    `workbench.settings.field.toggle`), avoiding cardinality explosion with
    list length. Every rendered instance MUST carry both `data-imp-id` and a
    unique `data-imp-key` within its parent; `web-cdp-dom` verifies
    `instances >= 1` (and checks a11y name + hit-box on every visible
    instance, not just the first); `programmatic-verify` exercises at least
    the first and (when `instances >= 2`) a second/distinct instance.
    Conversely, a `cardinality = "one"` node with `instances > 1` is flagged
    `drifted` (`duplicate_singleton`).
-   **Destructive / `one_way` controls:** Mapped with `door = "one_way"` in
    TOML (`snake_case` `read | two_way | one_way`, reusing Rust
    `core::tool::DoorClass` at `core/src/tool/abi.rs:28-34` and matching
    `plugin.toml`; the TS runner maps 1:1 to kebab-case `DoorClass`
    `read | two-way | one-way` in `clients/web/core/doors.ts:5`). Every
    `one_way` control runs in an isolated state snapshot (seeded
    `snapshot()`/`restore()` or fresh `--store=temp-imp` SQLite copy) and
    executes **both** paths:
    1.  *Cancel path:* trigger -> assert `<imp-confirm-gate>` opens -> assert
        confirm button is disabled during `CONFIRM_GUARD_MS` (`350 ms`) ->
        dismiss via Cancel/`Escape` -> assert zero Store mutation and zero
        overlay residue.
    2.  *Confirm path:* trigger -> fill `requireMatch` if present -> wait for
        guard expiry -> dispatch **trusted** CDP `Input.dispatchMouseEvent` ->
        assert expected mutation/removal/toast -> restore snapshot so later
        controls see clean state.
-   **External-side-effect controls:** Zero network, OS, or browser leakage:
    -   *External `<a href>` / `window.open` / `impromptu://` deep links:*
        CDP `Fetch.enable` fails/intercepts all non-loopback origins; a
        capture-phase navigation/popup stub records `{ href, target, rel }`
        and asserts `noopener`/`noreferrer` (or expected scheme/URL) without
        leaving the page or hitting the network.
    -   *Downloads:* `Browser.setDownloadBehavior({ behavior: 'allowAndName',
        downloadPath: tmpDir })` asserts filename/non-empty bytes, then cleans
        up.
    -   *File uploads:* `DOM.setFileInputFiles` supplies deterministic
        synthetic files from `tmpDir`.
    -   *Clipboard, audio, speech, push, OAuth:* `Browser.grantPermissions`
        (clipboard) on loopback, deterministic `FakeMediaRecorder` / Web
        Speech / `PushManager` shims (reusing the pattern in
        `packages/speech2text/ui/tests/speech2text_cdp.test.ts:180`), and
        loopback OAuth callback stubs.

### 6.4 Per-Consumer Coverage Matrix, Reports, and Ratchet

Rather than one opaque scalar, every run emits a **per-projection coverage
matrix** (`coverage.json`, `schema_version = 1`) plus a standalone
zero-external-asset `coverage.html` (showing `views: X/X = 100.00%`,
`overlays: Y/Y = 100.00%`, `controls: Z/Z = 100.00%`, `journeys: W/W =
100.00%`, expandable fractal package tree, and `missing`/`extra`/`drifted`
diffs):

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Projection (`Spec <-> Consumer`) | Mode | Applies To | `landed` Target (Phase 4) | `draft`/`proposed`/`needs_review` |
|---|---|---|---|---|
| `web-ast` (static source) | `observe` | `ui.view`, `ui.overlay`, `ui.control` | `100.0%`, `0` missing/extra/drifted | Advisory (`0% -> 100%`) |
| `web-cdp-dom` (live DOM/Shadow/iframe) | `observe` | `ui.view`, `ui.overlay`, `ui.control` | `100.0%`, `0` missing/extra/drifted | Advisory (fails if live on default) |
| `programmatic-verify` (CDP interact) | `observe` | `ui.view`, `ui.overlay`, `ui.control` | `100.0%`, `0` missing/extra/drifted | Advisory |
| `screenshots` (PNG matrix + gallery) | `emit` + `observe` | `ui.view`, `ui.overlay` (× states × vp × scheme) | `100.0%`, `0` missing/extra/drifted | Advisory |
| `video` (WebM/MP4 journeys) | `emit` + `observe` | `ui.journey` | `100.0%` of declared journeys | Advisory |
| `ios-wkwebview` (Simulator) | `observe` | `ui.view` (`"ios" ∈ platforms`) | `100.0%` (via `emit-matrix`) | Advisory |
| `cli` / `api` | `observe` | `cli.cmd`, `api.endpoint` | `100.0%` (generalizes `_coverage.py`) | Advisory |
| `codegen` / `docs` | `emit` + `observe` | Opt-in per scope | `100.0%` freshness when enabled | Advisory (or `emit` on demand) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

Every `Gate` produces a hash-bound `Receipt`:

```json
{
  "schema_version": 1,
  "spec_sha256": "<sha256 of canonicalized SpecGraph>",
  "target_hash": "<asset_manifest_hash or git tree sha>",
  "scope_id": "impromptu",
  "gate": { "status": "landed", "projection": "programmatic-verify" },
  "trigger": "ci",
  "verdict": "pass",
  "generated_at_utc": "2027-01-01T00:00:00Z",
  "coverage": {
    "spec_total": 1480, "covered": 1480, "pct": 100.0,
    "missing": [], "extra": [], "drifted": [],
    "by_kind": {
      "ui.view": { "spec_total": 48, "covered": 48, "pct": 100.0 },
      "ui.overlay": { "spec_total": 82, "covered": 82, "pct": 100.0 },
      "ui.control": { "spec_total": 1350, "covered": 1350, "pct": 100.0 }
    },
    "children": []
  }
}
```

*(Numbers in the JSON snippet above are illustrative schema placeholders;
actual Phase 2 totals come from the extracted `spec.toml` files.)*

**`tools/verify/coverage_ratchet.toml` additions (monotonic; locked to
`100.00` / `0` in Phase 4):**

```toml
[spec]
min_ast_pct = 100.00
min_dom_pct = 100.00
min_verify_view_pct = 100.00
min_verify_overlay_pct = 100.00
min_verify_control_pct = 100.00
min_screenshot_pct = 100.00
min_video_journey_pct = 100.00
max_unmapped_extra = 0
max_drifted = 0
```

**`Gate` split: pure offline predicate vs. execution/trigger planes:**

`GatePredicate` evaluates `(&ConsumerCoverage) -> GateVerdict` purely offline
with no Store daemon, no JS sandbox, and no LLM. It MUST stay separate from its
`GateTriggerBinding` because offline CI and async automations have opposite
failure semantics: a `100.0%` coverage gate MUST **never** auto-pause after
repeated failures or skip a commit due to cooldown or rate limiting.

-   **Offline CI / `doctor.sh --strict` (fail-closed, never throttled):** runs
    `#10f-toml` v2 validation (against the single JSON Schema exported by
    `packages/specs/`), the `< 2 s` `web-ast` gate (adding `setup-node` +
    cached `typescript@6.0.3` to `.github/workflows/ci.yml:29-47` `audit`, and
    skipping only on `--changed-only` when zero UI/spec/manifest files
    changed), and `coverage.sh --surface --assurance --check-ratchet`. When
    `--spec-report <coverage.json>` is supplied, `doctor.sh` verifies
    `spec_sha256` and `asset_manifest_hash` match the workspace and rejects
    `partial_scope == true` before accepting the live `Receipt` (rejecting
    stale, spoofed, or `--affected`/`--filter`-scoped reports). When
    `IMP_REQUIRE_CDP=1` is set on `doctor.sh --strict` (without
    `--skip-build-fe`), it executes live `--mode=coverage` directly. No
    timestamped `coverage.json` is committed to git.
-   **CI workflows:** `ci.yml` `frontend` (required PR check) runs
    `tools/verify/spec.sh --mode=coverage --check-ratchet` unconditionally
    with `IMP_REQUIRE_CDP=1` (and `--affected` for fast PR inspection
    screenshots); `coverage.yml` removes the conditional skip around live
    surface verification (lines 470--473); `visual-checks.yml` runs the full
    `--mode=screenshots`, `--mode=video`, and `--store=temp-imp` tiers.
-   **Reused receipts & Flywheel `check_cmd` (zero new Store node kinds):**
    alongside the hierarchical `coverage.json` artifact, the CLI emits
    `HealthReport` v1 JSON (`packages/flywheel/src/health.rs:212-225`) with
    inline `baseline`/`target` metrics (one per `Spec <-> Projection` ratio)
    and fingerprinted violations. Inline baselines are required because
    Flywheel's `RatchetFile` expects flat `[metrics]`
    (`packages/flywheel/src/health/report.rs:19-23`) rather than
    `coverage_ratchet.toml`'s nested tables, while `evaluate_ratchet_with_warn`
    evaluates inline `baseline` fields (lines 236--243). Registering `imp spec`
    / `tools/verify/spec.sh` as a `HealthSuiteConfig.check_cmd` allows
    `HealthGateMode::Blocking` (unlike `builtin:*` suites,
    `packages/flywheel/src/config.rs:1120-1132`) and feeds cached snapshots to
    `LandingGate` (`packages/flywheel/src/landing_gate.rs:21`, line 245) with
    **zero** new `store.commit.before` hooks (honoring `doctor.sh` `#13a`,
    `tools/verify/doctor.sh:14669-14671`). Expensive `--verify`,
    `--screenshots`, and `--video` runs optionally wrap in
    `VerifyProofReceipt` (`packages/flywheel/src/lib.rs:302`,
    `packages/flywheel/src/proof_receipt.rs:777-807`) for content-addressed
    dedup, and drift/promotion/waiver escalations reuse `decision:v1`
    (`packages/services/src/decision.rs:50`) anchored to `flywheel_binding` or
    `task` (keeping each receipt's distinct lifecycle and avoiding a new
    `SpecRun` schema or `INBOX_SUBJECT_NODE_KINDS` churn).
-   **Optional async `packages/automations/` trigger binding:** recurring or
    event-driven `Gate`s (`trigger = "automation:nightly"` or
    `"automation:post_merge"`) bind to `AutomationSource`
    (`packages/automations/src/automation/types.rs:270-302`) instead of adding
    a new cron parser or watcher daemon. Because automations deliberately
    throttle and auto-pause (`DEFAULT_MAX_FIRES_PER_HOUR = 60`,
    `DEFAULT_MAX_CONSECUTIVE_FAILURES = 3`,
    `packages/automations/src/automation/mod.rs:156-158`;
    `packages/automations/src/automation/store.rs:760-768`), they supplement
    but MUST NOT replace offline CI. Three live-HEAD constraints apply:
    (a) `ProgramSpec` is sandboxed JavaScript, not a shell runner
    (`packages/automations/src/automation/callable.rs:161-165`), so it calls a
    typed host tool (`flywheel_health_run`,
    `packages/flywheel/plugin.toml:488-491`, or a future `spec.run` tool);
    (b) `DispatchOutcome::Gated(GateReason)` returns without committing an
    `AutomationRun` node
    (`packages/automations/src/automation/dispatch.rs:211-214`, line 1549), so
    `AutomationRun` alone is never proof a commit was checked; and
    (c) `GIT_COMMIT_EVENT_KINDS` (line 46) has no non-test Rust emitter outside
    `packages/automations/` today, so `git_commit` triggers require wiring a
    producer before enabling them.

--------------------------------------------------------------------------------

## 7. Pillar 3 — Spec-Driven Media, Verification & Change-Impact Engine

### 7.1 Unified CLI and Language Boundary

One canonical CLI contract drives every mode against any scope (single package,
full workspace, or external project): `imp spec` (the Rust subcommand backed by
`packages/specs/`, no standalone out-of-process plugin binary) and its
zero-Rust-compile
repo wrapper `tools/verify/spec.sh` (identical flags; delegates to `imp spec`
when built or the schema-checked cold-start runner in frontend-only CI):

```bash
# Full workspace 100% coverage & programmatic verification
./tools/verify/spec.sh --mode=coverage --check-ratchet --out-dir out/spec
# Equivalent shorthand flags for the 4 downstream consumers + sync:
./tools/verify/spec.sh --verify --filter="tasks.*"
./tools/verify/spec.sh --screenshots --filter="workbench.settings*"
./tools/verify/spec.sh --video --format=both --filter="tasks.journey.*"
./tools/verify/spec.sh --affected=origin/main --verify --screenshots
./tools/verify/spec.sh --sync [--prune] [--check]
./tools/verify/spec.sh --mode=emit-matrix --out out/visual_matrix.json

# Single package scope or any external project
./tools/verify/spec.sh --spec packages/tasks/spec.toml --verify
./tools/verify/spec.sh --root ../my-app --spec spec.toml --mode=coverage
```

-   **Flags:**
    `--mode=coverage|screenshots|video|sync|affected|emit-matrix|codegen`
    (`codegen` added in Phase 4C; repeatable or comma-separated when combining
    `--verify` and `--screenshots`); exact aliases `--verify` (`coverage`),
    `--screenshots`
    (`screenshots`), `--video` (`video`), `--sync` (`sync`); `--affected
    [=<git-ref|@file>]` (composable selector, or prints affected JSON when no
    other mode is given); `--filter=<id|glob>` (repeatable, matches node,
    scope, or journey IDs); `--spec <path>` (default
    `specs/feature-map.toml`); `--root <dir>`; `--overlay <path>`
    (repeatable); `--store=seeded|temp-imp`; `--viewports <WxH,...>`;
    `--schemes <dark,light>`; `--format=webm|mp4|both|frames`; `--out-dir
    <dir>`; `--health-report <path|->`; `--check`; `--prune`; `--check-ratchet`.
-   **Language & crate boundary (L1-pure Rust core, zero-Rust-compile frontend
    runner):** The canonical `SpecGraph` parser, `serde`/`schemars` validator,
    `SpecBinding` resolver, `Coverage` set algebra, pure `GatePredicate`
    evaluator, and `HealthReport` v1 JSON emitter live in **Rust** inside
    L1-pure `packages/specs/` (exposed via `imp spec`, modeled on
    `packages/permissions/Cargo.toml:20-28`, zero production `impromptu_store`
    dep, zero L2-to-L2 cycles). `packages/flywheel/` retains
    `FeatureMapSource` intake, `HealthSuiteConfig` execution, and
    `impromptu-flywheel` (retained per ADR 0002), composing with
    `packages/specs/` via
    `check_cmd` / `imp/` (or an explicit L1 edge in
    `tools/verify/arch_ratchet.toml` only if direct crate reuse is later
    needed) and deleting its duplicate v1 parser once migrated. The `web-ast`
    and CDP runners stay in Node.js 22+ TypeScript (plus Python 3.11+ stdlib
    orchestration matching `_visual_checks.py`) strictly so `ci.yml` `frontend`
    and `visual-checks.yml` `web-pwa-visual` remain zero-Rust-compile and
    directly reuse `interaction_roundtrip.ts`, `craft_tier_a.ts`,
    `density_audit.ts`, `visual_matrix_seed.mjs`, and `mangle_js.ts` without
    rewriting `> 5,000` LOC of CDP helpers. `packages/specs/` exports one JSON
    Schema plus a shared golden conformance fixture suite in Phase 1, closing
    the existing Rust vs. `doctor.sh` `#10f-toml` validation asymmetry.

### 7.2 Consumer 1 — Programmatic Verification (`--mode=coverage` / `--verify`)

Every `landed` UI node is (a) mounted live under its fixture, (b) audited for
zero console errors, zero page errors, zero unexpected HTTP `4xx`/`5xx`, zero
horizontal overflow, zero omnibox occlusion, zero text leaks, non-empty
accessible name (via CDP `Accessibility.getPartialAXTree`), and valid hit-box
(`width > 0 && height > 0`, plus `>= 44x44 px` effective coarse hit target at
`390x844` via `density_audit.ts`), and (c) exercised with **trusted** CDP
events (never synthetic `.click()`):

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| `control_kind` / Node | Trusted CDP Interaction | Required Oracle (plus common checks) |
|---|---|---|
| `ui.view` | Navigate route + apply fixture + settle | `expect_text`, `data-imp-id` mounted, 7 crawler invariants |
| `ui.overlay` | `auditOverlayRoundtrip` (open, re-tap, outside, close, `Escape`, keyboard, swipe on sheet) | Opens expected presentation, `aria-expanded` sync, focus restore, `0` residue |
| `button` (`read`/`two_way`) | `dispatchPointerTap` + `Enter`/`Space` parity | Declared `oracle` (`view_visible`, `overlay_open`, `state_delta`, `api_called`, `toast`, `url_param`) |
| `button` (`one_way`) | Cancel path + guard wait + `requireMatch` + confirm path (Section 6.3) | `0` mutation on cancel; expected mutation on confirm; snapshot restored |
| `input` / `textarea` / `contenteditable` | Tap + `Input.insertText` + `Escape`/clear (if `clearable`) | Value/draft updated, `imp-input` emitted, `auditFilterEscapeRoundtrip` for filters |
| `select` / `combobox` | Open listbox + select option + `Escape` | Selected value changes, listbox closes, `0` residue |
| `switch` / `checkbox` / `radio` | Tap toggle (and toggle back for `two_way`) | `aria-checked`/`checked` flips + declared state/API delta |
| `tabs` / `tab` | Tap each authored tab + `ArrowRight`/`ArrowLeft` | `aria-selected="true"`, panel/route updates, no mid-word clip |
| `disclosure` (`summary`, `imp-section`) | `auditDisclosureRoundtrip` (tap, re-tap, `Enter`, `Space`) | `open`/`aria-expanded` symmetry, body mounts/collapses |
| `menu` / `menuitem` | Open host menu + activate each item (isolated snapshot) | Item oracle fires, menu closes, focus restored |
| `link` (`a[href]`) | Tap (intercepted if external/deep-link) | Internal route change, or recorded `{ href, rel }` with `0` egress |
| `file` (`input[type="file"]`) | `DOM.setFileInputFiles` with synthetic temp file | Attachment chip/preview rendered; temp file deleted |
| `slider` / `canvas` | Trusted pointer drag + keyboard arrow (for slider) | `aria-valuenow` or canvas/annotation state delta |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 7.3 Consumer 2 — Screenshots & Gallery (`--mode=screenshots`)

-   **Unifying `tools/verify/visual_matrix.json`:** In Phase 3,
    `tools/verify/visual_matrix.json` is deleted from git.
    `tools/verify/spec.sh --mode=emit-matrix --out <path>` deterministically
    projects `[ui.matrix]` and all `landed` `[[ui.view]]` entries (with
    `platforms` containing `"web"` or `"ios"`) into the exact JSON shape
    consumed by `VisualMatrixTests.swift:560-575`.
    `clients/mobile/ios/scripts/stage_test_fixtures.sh:79` invokes
    `--mode=emit-matrix` alongside `emit-plugins` (line 89).
-   **Viewport reconciliation:** `[ui.matrix].web_required_viewports` is
    `["390x844", "1280x800", "1440x900"]` (covering mobile `390x844`, compact
    desktop `1280x800`, and preserving existing `1440x900` density/matrix
    parity), with `web_extended_viewports = ["844x390"]` (mobile landscape,
    run in `visual-checks.yml`) and `web_schemes = ["dark", "light"]`.
    `--viewports 390x844,1280x800` lets local/PR runs capture the compact pair
    quickly; `100.0%` `screenshots` coverage in CI evaluates all required
    viewports × schemes (and optional `TIER_A_THEMES` on demand).
-   **Outputs & artifact budget:** Captures every `landed` `ui.view` (plus its
    declared `states`, e.g. `empty`/`error`), every `landed` `ui.overlay` in
    its open state, and key interactive states tagged `screenshot = true`,
    emitting `<vp>__<scheme>__<id>[__<state>].png`, `web-visual-matrix.json`
    (with `sha256`, `route`, `settle_ms`, `timestamps`), stitched contact
    sheets, and a self-contained filterable `gallery.html` for human/agent
    inspection. At ~`130` views+overlays × `3` viewports × `2` schemes = `780`
    PNGs (~`80`--`150` KiB each, ~`60`--`115` MiB), the full matrix exceeds
    `DEFAULT_MAX_ARTIFACT_BYTES = 23_000_000`
    (`tools/verify/_visual_checks.py:46`). Phase 3 therefore uploads **two**
    CI artifacts: a compact `<= 22 MiB` triage bundle (failures + contact
    sheets + `gallery.html` + `coverage.json`) and a separate full-matrix
    archive (`visual-spec-full`, `retention-days: 7`) so
    `prune_screenshots_to_budget` never discards evidence needed for
    `100.0%` `screenshots` coverage accounting.

### 7.4 Consumer 3 — Video Journey Capture (`--mode=video`)

Each `[[ui.journey]]` records a deterministic flow clip:

1.  **Capture:** Start CDP `Page.startScreencast({ format: 'png',
    everyNthFrame: 1, maxWidth, maxHeight })`, acknowledge every
    `Page.screencastFrame` immediately with `Page.screencastFrameAck({
    sessionId })`, and write `frame-NNNNNN.png` plus monotonic frame
    timestamps. Because Chromium suppresses `screencastFrame` events when the
    viewport is idle, also capture an explicit `Page.captureScreenshot`
    keyframe after each settled step (honoring `hold_ms`) and call
    `Page.stopScreencast` in a `finally` block.
2.  **Timeline:** Write an `ffmpeg` concat-demuxer `frames_concat.txt` with
    explicit clamped `duration` entries (repeating the final frame per
    concat-demuxer semantics) and a sidecar `<journey>.timeline.json` mapping
    each step's `spec_id` to `[start_ms, end_ms]` for inspection scrubbing.
    Align concat/output conventions (`frames_concat.txt`, `capture.mp4`,
    `contact_sheet.png`) with `VideoArtifactInput` and
    `build_video_artifacts_with`
    (`packages/flywheel/src/capture.rs:557-650`) so Flywheel capture tooling
    can share the same layout.
3.  **Encode (deterministic, even-dimension safe):** Pad odd dimensions with
    `pad=ceil(iw/2)*2:ceil(ih/2)*2` (required by `yuv420p`), strip timestamps
    and metadata (`-map_metadata -1 -fflags +bitexact -flags:v +bitexact`), and
    fix `-threads 1 -r 30`:
    -   *WebM (default):* `libvpx-vp9 -pix_fmt yuv420p -crf 32 -b:v 0
        -deadline good -cpu-used 4 -an`.
    -   *MP4:* `libx264 -pix_fmt yuv420p -crf 22 -preset medium -movflags
        +faststart -an`.
    Verify output with `ffprobe` (non-zero duration, expected resolution,
    `>= 2` frames).
4.  **Tooling availability:** Both `libvpx-vp9` and `libx264` are verified
    present in `/usr/bin/ffmpeg` `9.1-3` on the local Linux dev host
    (Section 2.6). In CI, `visual-checks.yml` installs `ffmpeg` via `apt-get`
    if missing and sets `IMP_REQUIRE_FFMPEG=1` (fail closed). On a developer
    machine without `ffmpeg`, `--format=frames` saves the PNG sequence +
    `frames_concat.txt` + `timeline.json`; requesting `webm`/`mp4` without
    `ffmpeg` exits non-zero with an actionable install message (never silently
    emits an empty or "passed" clip).

### 7.5 Consumer 4 — Diff-Scoped Change-Impact (`--affected`)

Given changed paths from `git diff --name-only <ref>` (or `@file`),
`--affected` computes the minimal affected `SpecNode` closure:

1.  **Direct `Binding` hit:** Any node whose `bind.owner_file` changed, plus
    its enclosing `ui.view`/`ui.overlay` and any `ui.journey` referencing it.
2.  **Spec edit:** Any added/modified node in a changed `spec.toml` (plus its
    parent/journeys).
3.  **Reverse TS/CSS import graph:** Built from the same `web-ast` pass (and
    `plugin.toml` `[ui].styles`); walks transitive importers from a changed
    helper or stylesheet to every owning `owner_file`.
4.  **Component / fixture / manifest blast radius:** Changing
    `clients/web/components/<c>.{ts,css}` selects every node using `<imp-c>`;
    changing a `[[ui.fixture]]` selects every node bound to that fixture;
    changing `clients/web/theme/**`, `clients/web/core/**`,
    `packages/workbench/ui/shell.ts`, or `visual_matrix_seed.mjs` (outside an
    isolated preset) **fails safe and widens to the full scope**.
5.  **Output:** Emits `affected.json` (`{ changed_files, widened, reason,
    views[], overlays[], controls[], journeys[] }`) and pipes directly into
    `--verify`, `--screenshots`, or `--video` for fast PR and agent
    inspection. Note: `--affected` NEVER substitutes for the full-scope
    `100.0%` bijection gate on `main` (it sets `partial_scope = true` on its
    `Receipt`).

### 7.6 Additional Projections

-   **`ios-wkwebview`:** `VisualMatrixTests.swift` consumes the emitted
    `visual_matrix.json`; `_visual_checks.py ios-report` converts
    `ios-visual-matrix.json` into a `ConsumerCoverage` `Receipt`.
-   **`cli` and `api`:** Wrap `_coverage.py`'s existing CLI subcommand
    (`55` public, `27` hidden) and UI RPC (`158` actions) scanners as
    `Projection`s emitting `ConsumerCoverage` (closing the `66` unit-only RPC
    and `1` hidden CLI visibility gap transparently).
-   **`codegen`:** Emits `*.spec.gen.ts` `as const` ID maps and union types
    (`emit`) and verifies freshness (`observe`) in Phase 4C.
-   **`docs`:** Checks/renders the module and view summary in
    `packages/flywheel/skills/flywheel/references/ui-feature-map.md` from the
    Spec (replacing drift-prone manual counts).
-   **`flywheel`:** `HealthSuiteConfig.check_cmd` runs `imp spec` /
    `tools/verify/spec.sh --health-report -` (supporting `gate = "blocking"`),
    and `FeatureMapSource` (`packages/flywheel/src/feature_map.rs:1575`)
    ingests `missing`, `extra`, and `drifted` items as idempotent
    `feature_map_gap` findings (extending `FeatureGapKind`), escalating via
    `decision:v1` anchored to `flywheel_binding` or `task`.

--------------------------------------------------------------------------------

## 8. Pillar 4 — Disjoint Phased Implementation Roadmap

Each slice below is a single, independently verifiable, revertible change with
disjoint file ownership where parallelized. `core/` and `state/store/` are
untouched in all four phases; `imp/` receives only thin `imp spec` subcommand
dispatch in `1A` (no verification policy and no new out-of-process plugin
binary).

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Slice | Phase & Title | Owned Files (Disjoint) | Exit Gate / Oracle |
|---|---|---|---|
| **1A** | **P1:** L1-pure `packages/specs/` engine v2 & `imp spec` | `packages/specs/**`, `Cargo.toml`, `imp/Cargo.toml`, `imp/src/{cli/mod.rs,lib.rs}` (thin `imp spec` dispatch, `IMPROMPTU_OWNER_APPROVED_CORE=1`), `imp/tests/` CLI test, `packages/services/src/contracts/arch_gates.rs:272-282` (G2 exemption matching `inproc_permissions`), `specs/feature-map.toml` (`[[feature]]` row for `packages/specs`) | Zero prod `impromptu_store` dep, `0` L2-to-L2 edges, `0` `core/` edits, `missing_manifests_or_unbundled = 0`, `min_subcommand_pct = 100.00`, `#10f-toml` forward coverage; implements `SpecNode`, `Projection`, `SpecBinding`, `Coverage`, pure `GatePredicate`, `HealthReport` v1 JSON, & exported JSON Schema; parses v2 + `[[include]]` + v1 overlay compat; rejects cycles, symlink escape, namespace spoofing, duplicate IDs, CSS selectors/line numbers, `pending` oracle on `landed`; proves disjoint `drifted` & scoped `extra` rollup |
| **1B** | **P1:** Parallel `web-ast` projection, `--sync`, & `--affected` | `tools/verify/spec.sh`, `tools/verify/_spec_engine.py`, `clients/web/scripts/spec_ast.ts`, `tools/verify/spec_engine_test.py` | `< 2 s` 6-worker AST scan over `259` files; validates against 1A exported JSON Schema + golden parity with `packages/specs/`; tests add/delete/move/rename/split, `--sync --check`, `--prune`, anti-rubber-stamp, and `--affected` blast radius |
| **1C** | **P1:** Live CDP DOM/Shadow/iframe enumerator & report | `clients/web/scripts/spec_cdp.ts`, `clients/web/tests/spec_cdp.test.ts` | Enumerates Light-DOM, Shadow-DOM fixture, and opaque `<imp-frame>` (`computer`); deduplicates compound `[data-part]`; emits `coverage.json` + `coverage.html` with `ConsumerCoverage` matrix |
| **1D** | **P1:** Standalone package & external-project harness | `tools/verify/tests/fixtures/external_app/` (or `tools/verify/spec_engine_test.py`) | Runs `--spec` on a single package and `--root` on a synthetic external web/CLI project with custom `id_attr`; proves `parent == own + sum(children)` |
| **2A** | **P2:** Deterministic fixtures, sandbox, & `confirmGate` `specId` | `tools/verify/visual_matrix_seed.mjs`, `clients/web/components/confirm_gate.ts`, `clients/web/core/mount.ts` | All `12` fixture presets + `snapshot()`/`restore()`; `Fetch.enable` egress block, download/file/media stubs, `--store=temp-imp` harness; `confirmGate` accepts `specId`; `mount.ts` stamps `data-imp-id` |
| **2B** | **P2:** `programmatic-verify` interaction runner | `clients/web/scripts/spec_verify.ts`, `clients/web/tests/interaction_roundtrip.ts` (add `dialog[open]`/`alertdialog`) | Executes all `13` interaction kinds from Section 7.2 via trusted CDP, `one_way` cancel+confirm, `cardinality = "many"`, AX-name & `>= 44 px` hit-box checks |
| **2C** | **P2:** Extract core, agent, mobile, & pairing specs | `clients/web/{components,shell}/**`, `clients/web/src/static_host.rs`, `state/http/src/device_auth_handlers.rs`, `agent/ui/**`, `clients/mobile/src/**`, plus their `3` `spec.toml` files | `100.0%` `web-ast`, `web-cdp-dom`, `programmatic-verify` on `clients/web`, `agent`, `clients/mobile`, `/pair`, and Store pairing (closes `ui.route.pair` `l2_ui = "missing"`) |
| **2D** | **P2:** Extract `workbench` spec | `packages/workbench/ui/**`, `packages/workbench/spec.toml` | `100.0%` on shell, topbar, bottombar, omnibox, settings (`5` categories + `10` sections), drafts, feedback, onboarding, cloud launcher, spaces, versions; fixes `omnibox.ts:3332` `role="tab"` |
| **2E** | **P2:** Extract `swarm` & `tasks` specs | `packages/swarm/ui/**`, `packages/swarm/spec.toml`, `packages/tasks/ui/**`, `packages/tasks/spec.toml` | `100.0%` on `chat`, `brief`, `agents`, `tasks` + all `4` split detail panes, topbar tabs, and overlays (may split into `2E-swarm` and `2E-tasks` for smaller diffs) |
| **2F** | **P2:** Extract remaining `8` package specs + root wire-up | `packages/{automations,computer,cos,diff,flywheel,models,speech2text,views}/{ui/**,spec.toml}`, `specs/feature-map.toml`, `packages/flywheel/src/feature_map.rs` (v2 cutover), `tools/verify/doctor.sh` (`#10f-toml` v2 accept) | `100.0%` across all `8` packages (including `computer` iframe & `quota`/`views` detail panes); root `specs/feature-map.toml` bumped to v2 with `14` `[[include]]`s; `feature_map.rs` and `#10f-toml` accept v2 cleanly (no broken intermediate commit); stale count comments removed |
| **3A** | **P3:** `--mode=screenshots` & unify `visual_matrix.json` | `clients/web/scripts/spec_media.ts`, `clients/web/tests/surface_crawler_cdp.test.ts`, `clients/mobile/ios/scripts/stage_test_fixtures.sh`, `tools/verify/_path_guards.py`, delete `tools/verify/visual_matrix.json` | `--mode=emit-matrix` byte-deterministic; iOS `VisualMatrixTests.swift` passes unchanged; `390x844`, `1280x800`, `1440x900` × `dark`/`light` PNGs + contact sheets + `gallery.html` at `100.0%` |
| **3B** | **P3:** `--mode=video` screencast pipeline & journeys | `clients/web/scripts/spec_video.ts`, `specs/feature-map.toml` (`[[ui.journey]]`), `tools/verify/spec_engine_test.py` | `Page.startScreencast` + keyframe fallback -> `ffmpeg` WebM (`libvpx-vp9`) & MP4 (`libx264`) + `timeline.json`; `ffprobe` verified; `--format=frames` and `IMP_REQUIRE_FFMPEG=1` tested |
| **3C** | **P3:** `visual-checks.yml` & artifact split | `.github/workflows/visual-checks.yml`, `tools/verify/_visual_checks.py` | `ffmpeg` install guard; `<= 22 MiB` triage bundle + `visual-spec-full` archive; `ios-report` emits `ConsumerCoverage` `Receipt` |
| **4A** | **P4:** Hard `100.0%` `doctor.sh` & CI bijection ratchet | `tools/verify/doctor.sh`, `tools/verify/coverage.sh`, `tools/verify/_coverage.py`, `tools/verify/coverage_ratchet.toml`, `tools/verify/doctor_gates_test.py`, `.github/workflows/{ci,coverage}.yml` | `[spec]` locked at `100.00%` / `0`; `#10f-toml` + `web-ast` in `doctor.sh --strict`; `ci.yml` `frontend` required live gate; `coverage.yml` unconditional; remove v1 overlay compat after migration |
| **4B** | **P4:** `cli`/`api`/`docs` projections, Flywheel cutover, & async `Gate`s | `tools/verify/_coverage.py`, `packages/flywheel/src/{feature_map.rs,cli.rs}`, `packages/flywheel/tests/feature_map_test.rs`, `packages/flywheel/skills/flywheel/references/ui-feature-map.md` | `cli`, `api`, and `docs` emit `ConsumerCoverage`; deletes duplicate v1 parser in `feature_map.rs`; wires `HealthSuiteConfig.check_cmd` (`HealthReport` v1 + inline `baseline` + `VerifyProofReceipt`); `automations` trigger template invokes `flywheel_health_run` (no new `store.commit.before` hook or Store node kind) |
| **4C** | **P4:** `codegen` projection & `data-testid` retirement | `clients/web/scripts/spec_codegen.ts`, the `5` `data-testid` files + their tests | `--mode=codegen` emits `*.spec.gen.ts` typed ID constants; `0` remaining `data-testid` writes in production TS |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

Slices `2C`, `2D`, `2E`, and `2F`'s `8` package extractions run in parallel once
`2A` and `2B` land (with `2D` coordinated after any in-flight permissions UI
move into `packages/permissions/` so permissions controls land directly in
their final package `spec.toml`); `2F`'s root wire-up of all `14` `[[include]]`s
into `specs/feature-map.toml` lands **after** `2C`--`2E` so the loader never
fails closed on missing child files. During Phase 2, `coverage_ratchet.toml`
`[spec]` floors ratchet strictly upward as each package lands, reaching
`100.00%` / `0` in `4A`.

--------------------------------------------------------------------------------

## 9. Alternatives Considered, Risks & Non-Goals

### 9.1 Alternatives Considered

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Decision | Chosen | Rejected Alternative | Why Rejected |
|---|---|---|---|
| Control identity | Explicit `data-imp-id` (+ `data-imp-key`) | CSS selectors or visible-text keys | Brittle under styling, layout, and copy/i18n edits; cannot detect moves cleanly |
| Control identity | Explicit `data-imp-id` | Reuse `data-part` / `data-action` / `data-testid` | `42` `data-part` & `9` `data-action` collisions; `data-part` is coupled to CSS; `data-testid` is in only `5` files |
| Live enumerator | CDP DOM + Shadow-DOM + iframe | `clients/web/core/drivable.ts` alone | Only `45` calls (`12` keyed), ephemeral `d${++seq}` refs, and intentionally hides `isInConfirmScope` |
| Spec layout | Fractal `spec.toml` rolled up by `specs/feature-map.toml` | Single monolithic TOML or separate `ui-map.json` | Monolith causes merge conflicts and cannot verify one package or external project standalone; separate JSON creates a duplicate registry |
| Static gate | Parallel TS compiler API AST (`--tsc`) | Python regex scanner | Misses `47` wrappers, `2` aliases, re-exports, tuple destructuring, and factory call sites |
| Browser driver | Raw CDP over Node `WebSocket` | Playwright / Puppeteer | Violates zero-npm-dep gate (`doctor.sh:5191-5213`) and duplicates existing CDP helpers |
| Video capture | CDP `Page.startScreencast` + `ffmpeg` | In-page `MediaRecorder` / `getDisplayMedia` | Requires display-capture prompts/permissions and cannot deterministically pin PTS or capture across opaque frames and Top-Layer chrome |
| Engine home | L1-pure `packages/specs/` (`imp spec`) | Embed in `packages/flywheel/`, `packages/automations/`, or 4th daemon | `packages/flywheel/src/` is `120,463` LOC (`reqwest`/`tokio`/`nix`); `automations` requires a live Store and auto-pauses; a 4th daemon duplicates schedulers |
| Package placement | `packages/<pkg>/spec.toml` sidecar | 7th `[slots.spec]` in `PackageSlots` | `PackageSlots` is 6-slot `deny_unknown_fields` (`core/src/pkg/manifest.rs:152-166`); sidecar keeps `core/` at `0` edits and lets external projects omit `package.toml` |
| Receipts & gating | Reuse `HealthReport` + `VerifyProofReceipt` + `decision:v1`; split `Gate` | New `SpecRun` Store schema, `SpecProtocol`, or unified `TrustRule` engine | Adds Store node kinds and `INBOX_SUBJECT_NODE_KINDS` churn; mixes fail-closed CI with throttled/auto-pausing loops and mutable Store state |
| Projection ABI | In-process Rust + one-shot JSON CLI | Persistent out-of-process stdio-RPC plugin | Unnecessary daemon lifecycle for stateless projections; ADR 0002 (`specs/adr/0002-remove-oop-plugins.md`) retains out-of-process execution and scopes to naming only |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 9.2 Risks and Mitigations

-   **Bundle-size impact of `data-imp-id` strings:** ~`1,400` IDs averaging
    `28` bytes add ~`38` KiB raw (~`8`--`12` KiB gzipped) across all `14` UI
    bundles, most in lazy per-package chunks. Keep IDs concise, measure
    against `tools/verify/perf_ratchet.toml` in `2C`--`2F` (at `HEAD`, `swarm`
    has only `43 B` gz headroom at line 49 and `workbench` has `1,042 B` gz at
    line 52, so budget cleanup or explicit ratchet adjustment before `2D`/`2E`),
    and use `spec_codegen.ts` shared-prefix helpers only if a boot chunk
    approaches its budget (never strip `data-imp-id` in production, or live
    production verification would diverge from tested bundles).
-   **CI runtime for `~1,400` live interactions:** Shard `--mode=coverage`
    across `3`--`4` parallel Chrome tabs/workers by package scope (matching
    `visual-checks.yml:79` `--jobs 3`), reuse one booted shell per fixture,
    and reserve `--store=temp-imp` for `one_way` and server-HTML flows.
-   **2--4 vCPU AST latency:** Single-threaded parse is `3,428 ms`; `6`
    workers hit `1,409 ms`. Pair `worker_threads` with LPT size-sorted
    bucketing (so `shell.ts` `22,412` LOC and `tasks/ui/index.ts` `22,297` LOC
    never land in the same worker) and a content-hash cache.
-   **Video determinism across `ffmpeg` versions:** Bit-exactness holds only
    for identical `ffmpeg` + Chrome builds; assert deterministic frame count,
    `timeline.json` step order, keyframe PNG `sha256`s, and `ffprobe`
    metadata rather than cross-version MP4 byte equality.
-   **`--sync` rubber-stamping & `draft` gaming:** Blocked structurally by
    rejecting `oracle = { kind = "pending" }` on `landed` (Section 6.1) and
    enforcing `live_default ⊆ landed ∪ deprecated` (Section 4.3).
-   **Dual-loader drift (Rust vs. Python/TS):** Mitigated by one JSON Schema
    exported from `packages/specs/` (`schemars`) plus one shared golden
    valid/invalid TOML fixture suite executed by both `packages/specs/` tests
    and `spec_engine_test.py`.
-   **Downstream `--overlay` & `invariants.test.ts`:** Keep v1 overlay
    compatibility through Phase 3 so downstream stacks migrate before `4A`;
    keep `invariants*.test.ts` untouched unless adding a new invariant with
    both waiver env vars.
-   **`specs/feature-map.toml` duplicate `automations` manifest:**
    `packages/automations/plugin.toml:837` and
    `packages/automations/ui/plugin.toml:60` both declare `id = "automations"`;
    Phase 2F deduplicates by page ID and flags the redundant stanza for
    separate cleanup.

### 9.3 Non-Goals

-   **Zero code edits in Phase 0:** No `.rs`, `.ts`, `.css`, `.toml`, or
    `BUILD` files change in this ADR.
-   **Pixel-diff golden tests & VLM grading:** Screenshots provide
    deterministic inspection galleries, geometry assertions, and `sha256`
    provenance (same-run/same-build determinism), not brittle cross-OS
    pixel-diff goldens or LLM visual scoring.
-   **Native SwiftUI / iOS extension XCUITest automation:**
    `mobile.zone_b.ios_host` and `mobile.ios.extensions` remain tracked as
    `SpecNode`s; native XCUITest is a separate future `Projection` after
    Phase 4 (WKWebView pages are already covered by `ios-wkwebview`).
-   **Immediate path rename of `specs/feature-map.toml`:** Deferred to an
    optional post-Phase-4 single-change rename to avoid churn while v2 lands.
-   **Replacing `core/` or `state/store/`, or adding a 4th daemon/schema:** No
    edits to `core/` or `state/store/`, no seventh `PackageSlots` entry, no new
    cron parser or watcher daemon, no new `store.commit.before` hook, no new
    Store node kind, and no `SpecProtocol` `impl Protocol` until
    `PermissionsProtocol` and `dispatch_schedule`
    (`imp/src/runtime/inbox_binder.rs:515-519`) are wired in `imp/`.

--------------------------------------------------------------------------------

## Appendix A — Verified Live-HEAD UI Inventory

All tables below are extracted directly from repository `HEAD` as of
2027-01-01. Line numbers are 1-based and verified by script.

### A.1 Registered `[[ui.pages]]`, Split Detail Panes, `aux_views`, and Aliases

`14` unique page IDs (`15` raw stanzas; `automations` also appears at
`packages/automations/ui/plugin.toml:60`), `6` split detail panes, `8`
`aux_views`, and `3` aliases (excluding fixture
`skills/create-package/fixtures/race/ui/plugin.toml:53`).

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Page ID | Title | Mode | Layout | Nav | Widget / Frame Entry | Detail Pane (`param`) | `aux_views` | Aliases | Manifest (`id` line) |
|---|---|---|---|---|---|---|---|---|---|
| `agents` | Agents | `module` | `split` | `none` | `swarm.agents` | `swarm.agent_detail` (`agent`) | `roster` | -- | `packages/swarm/plugin.toml:1618` |
| `automations` | Automations | `module` | `pane` | `none` | `automations.automations` | -- | -- | -- | `packages/automations/plugin.toml:837` |
| `brief` | Brief | `module` | `split` | `primary` | `swarm.brief` | `swarm.brief_detail` (`item`) | `digest` | -- | `packages/swarm/plugin.toml:1565` |
| `chat` | Chat | `module` | `split` | `primary` | `swarm.feed` | `swarm.thread` (`thread`) | `pulse` | -- | `packages/swarm/plugin.toml:1508` |
| `computer` | Computer | `frame` | `pane` | `none` | `ui/dist/watch.js` | -- | -- | -- | `packages/computer/plugin.toml:528` |
| `cos` | Chief of Staff | `module` | `pane` | `none` | `cos.cockpit` | -- | -- | -- | `packages/cos/ui/plugin.toml:64` |
| `diff` | Diff | `module` | `pane` | `none` | `diff.view` | -- | -- | -- | `packages/diff/plugin.toml:382` |
| `drafts` | Drafts | `module` | `pane` | `none` | `workbench.drafts` | -- | -- | -- | `packages/workbench/plugin.toml:262` |
| `flywheel` | Flywheel | `module` | `pane` | `none` | `flywheel.dashboard` | -- | `glance` | -- | `packages/flywheel/plugin.toml:671` |
| `quota` | Quota | `module` | `split` | `none` | `models.quota` | `models.quota_detail` (`focus`) | `caps` | `guardrails`, `slots`, `models` | `packages/models/plugin.toml:339` |
| `runtimes` | Agent Runtimes | `module` | `pane` | `none` | `agents.runtimes` | -- | -- | -- | `agent/plugin.toml:108` |
| `settings` | Settings | `module` | `pane` | `actions` | `workbench.settings` | -- | `summary` | -- | `packages/workbench/plugin.toml:225` |
| `tasks` | Tasks | `module` | `split` | `none` | `tasks.board` | `tasks.detail` (`task`) | `pulse` | -- | `packages/tasks/plugin.toml:710` |
| `views` | Views | `module` | `split` | `none` | `views.catalog` | `views.host` (`view_id`) | `summary` | -- | `packages/views/plugin.toml:924` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### A.2 Tab Bars and Sub-View Switchers (`21` Sites)

`13` `<imp-tabs>` creations, `7` `setAttribute('role', 'tab')` sites (`1`
primitive + `6` custom), and `1` `role="tablist"` whose child buttons omit
`role="tab"`.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Kind | Location | Tabs / Purpose | Host Context |
|---|---|---|---|
| `imp-tabs` | `packages/automations/ui/automations_drawer.ts:1024` | When/Do callable mode (`program`, `agent`) | Drawer (2x call) |
| `imp-tabs` | `packages/diff/ui/diff_render.ts:241` | Diff lens (`tour`, `files`) | Active change |
| `imp-tabs` | `packages/diff/ui/diff_review_render.ts:1029` | Change buckets (`incoming`, `authored`, `cc`, `recent`) | Diff picker |
| `imp-tabs` | `packages/models/ui/quota.ts:1218` | Quota providers (standalone fallback; also topbar) | Quota page |
| `imp-tabs` | `packages/models/ui/quota.ts:1297` | Slot history metric (`SLOT_DIM_TABS`) | Quota slots |
| `imp-tabs` | `packages/models/ui/quota_model.ts:10042` | Slot telemetry window (`5m`, `1h`, `6h`, `24h`, `7d`) | Quota slots |
| `imp-tabs` | `packages/models/ui/quota_providers.ts:1912` | Drawer metric window (when `> 1` available) | Quota drawer |
| `imp-tabs` | `packages/models/ui/quota_providers.ts:2358` | Guardrail dimension (`qps`, `input_tps`, `output_tps`, ...) | Quota guardrails |
| `imp-tabs` | `packages/tasks/ui/tasks_explore.ts:4426` | Explore lens (`map`, `flow`, `asks`) via `host.reuseShell` | Tasks Explore |
| `imp-tabs` | `packages/views/ui/views_catalog.ts:309` | Views catalog (`catalog`, `dashboard`) | Views page |
| `imp-tabs` | `packages/views/ui/views_host.ts:699` | View host (`preview`, `configure`, `inspect`) | Views detail |
| `imp-tabs` | `packages/workbench/ui/spaces_settings.ts:1119` | Shared spaces switcher (dynamic per space) | Settings Spaces |
| `imp-tabs` | `packages/workbench/ui/spaces_settings.ts:1125` | Space sections (`members`, `channels`, `agents`) | Settings Spaces |
| `role="tab"` | `clients/web/components/tabs.ts:310` | `<imp-tabs>` internal tab button primitive | Shared component |
| `role="tab"` | `packages/flywheel/ui/flywheel_render.ts:2485` | Suite drawer (`findings`, `checks`, `runs`) | Flywheel drawer |
| `role="tab"` | `packages/swarm/ui/reactions.ts:740` | Reaction emoji category tabs | Reaction picker |
| `role="tab"` | `packages/tasks/ui/index.ts:17540` | Tasks solo tabs (`pipeline`, `explore`; also topbar) | Tasks page |
| `role="tab"` | `packages/tasks/ui/tasks_pipeline.ts:3159` | Pipeline stage (`all`, `queued`, `in_flight`, `approved`, `promoting`, `landed`) | Tasks Pipeline |
| `role="tab"` | `packages/workbench/ui/construct_host.ts:2326` | Live `ui_construct` session tabs | Construct host |
| `role="tab"` | `packages/workbench/ui/topbar.ts:3751` | Topbar-hosted `viewTabs` (outside `[data-wb-view]`) | Global topbar |
| `role="tablist"` (gap) | `packages/workbench/ui/omnibox.ts:3332` | Mention filters (`all`, `people`, `agents`); buttons omit `role="tab"` | Omnibox popup |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### A.3 Literal Overlay-Tag Creation Sites (`80`) and Imperative Callers

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| # | Tag | Location | Via | Purpose / Pairing |
|---:|---|---|---|---|
| 1 | `imp-dialog` | `clients/mobile/src/app.ts:619` | `createElement` | Zone A rename server alias dialog |
| 2 | `imp-dialog` | `clients/mobile/src/app.ts:662` | `createElement` | Zone A Send Feedback dialog |
| 3 | `imp-menu` | `clients/mobile/src/app.ts:768` | `createElement` | Zone A server actions menu (re-pair, rename, ...) |
| 4 | `imp-dialog` | `clients/mobile/src/native_intake.ts:707` | `createElement` | Zone A Connect to search dialog |
| 5 | `imp-dialog` | `clients/mobile/src/native_intake.ts:819` | `createElement` | Zone A Saved captures dialog |
| 6 | `imp-dialog` | `clients/web/components/confirm_gate.ts:106` | `createElement` | Internal `<imp-dialog>` host for modal confirm gate |
| 7 | `imp-confirm-gate` | `clients/web/components/confirm_gate.ts:254` | `createElement` | `confirmGate()` imperative factory (`9` call sites below) |
| 8 | `imp-menu` | `clients/web/components/decision_card.ts:442` | `wrapper:el` | `createDecisionSnoozeMenu()` factory (`4` call sites, Section 3.3) |
| 9 | `dialog` | `clients/web/components/dialog.ts:82` | `createElement` | Internal native `<dialog>` surface inside `<imp-dialog>` |
| 10 | `imp-menu` | `clients/web/components/menu.ts:194` | `createElement` | Internal nested submenu (`_openSub`) |
| 11 | `imp-dialog` | `clients/web/components/share_intake.ts:507` | `createElement` | Share / intake capture dialog (`imp-si-dialog`) |
| 12 | `imp-toast` | `clients/web/components/toast.ts:203` | `createElement` | `toast()` / `showToast()` notification host |
| 13 | `imp-dialog` | `clients/web/components/voice_recorder.ts:608` | `createElement` | Record audio dialog (`imp-vr-dialog`) |
| 14 | `imp-drawer` | `packages/automations/ui/automations_app.ts:288` | `createElement` | Automation editor/inspector drawer (`automation-drawer`) |
| 15 | `imp-drawer` | `packages/computer/ui/watch_app.ts:571` | `wrapper:el` | Computer-use Inspector drawer (inside `<imp-frame>`) |
| 16 | `imp-popover` | `packages/diff/ui/diff_panes_render.ts:672` | `createElement` | Symbol jump popover (`df-sym-list`) |
| 17 | `imp-popover` | `packages/diff/ui/diff_render.ts:278` | `createElement` | Diff controls overflow popover (`df-more-pop`) |
| 18 | `imp-sheet` | `packages/diff/ui/diff_render.ts:364` | `createElement` | Diff Outline sheet (mobile pair of line 369) |
| 19 | `imp-drawer` | `packages/diff/ui/diff_render.ts:369` | `createElement` | Diff Outline drawer (desktop pair of line 364) |
| 20 | `imp-sheet` | `packages/diff/ui/diff_render.ts:375` | `createElement` | Diff Reviewers & checks sheet (sheet-only) |
| 21 | `imp-drawer` | `packages/diff/ui/diff_render.ts:383` | `createElement` | Diff Review drawer (desktop pair of line 391) |
| 22 | `imp-sheet` | `packages/diff/ui/diff_render.ts:391` | `createElement` | Diff Review sheet (mobile pair of line 383) |
| 23 | `imp-popover` | `packages/flywheel/ui/flywheel_render.ts:5473` | `createElement` | Flywheel popover (`fw-popover`) |
| 24 | `imp-drawer` | `packages/flywheel/ui/flywheel_render.ts:5483` | `createElement` | Flywheel detail drawer (desktop pair of line 5515) |
| 25 | `imp-sheet` | `packages/flywheel/ui/flywheel_render.ts:5515` | `createElement` | Flywheel detail sheet (mobile pair of line 5483) |
| 26 | `imp-drawer` | `packages/models/ui/quota_model.ts:10090` | `createElement` | Quota pool inspector drawer (wrapped by `quota.ts:1249`) |
| 27 | `imp-tooltip` | `packages/models/ui/quota_model.ts:10298` | `createElement` | Model quota summary pill tooltip |
| 28 | `imp-popover` | `packages/models/ui/quota_model.ts:10301` | `createElement` | Model quota summary pill popover |
| 29 | `imp-dialog` | `packages/swarm/ui/agent_crud.ts:966` | `createElement` | Agent create / edit / change-model dialog (`agent-form-dialog`) |
| 30 | `imp-menu` | `packages/swarm/ui/agent_crud.ts:1608` | `createElement` | Agent row actions menu (`agent-row-menu`) |
| 31 | `imp-dialog` | `packages/swarm/ui/agent_lifecycle.ts:1008` | `createElement` | Mid-turn agent stop confirmation dialog (`agent-stop-dialog`) |
| 32 | `imp-dialog` | `packages/swarm/ui/agent_lifecycle.ts:1262` | `createElement` | Agent delete confirmation dialog (`agent-delete-dialog`) |
| 33 | `imp-popover` | `packages/swarm/ui/agents_pet.ts:236` | `createElement` | Agents summary pill popover (`swarm-agents-pet-popover`) |
| 34 | `imp-popover` | `packages/swarm/ui/brief_sources.ts:1103` | `wrapper:el` | Brief sources popover |
| 35 | `imp-dialog` | `packages/swarm/ui/channel_crud.ts:598` | `createElement` | Channel create / edit dialog (`channel-form-dialog`) |
| 36 | `imp-dialog` | `packages/swarm/ui/channel_crud.ts:698` | `createElement` | Channel delete confirmation dialog (`channel-delete-dialog`) |
| 37 | `imp-menu` | `packages/swarm/ui/channel_crud.ts:755` | `createElement` | Channel row actions menu (`channel-row-menu`) |
| 38 | `imp-drawer` | `packages/swarm/ui/channels.ts:1140` | `createElement` | Channels drawer (`swarm-channel-drawer`) |
| 39 | `imp-drawer` | `packages/swarm/ui/index.ts:1289` | `createElement` | Chat thread drawer (`swarm-chat-drawer`) |
| 40 | `imp-dialog` | `packages/swarm/ui/message_body.ts:1208` | `createElement` | Message aux/artifact dialog (`swarm-aux-dialog`) |
| 41 | `imp-popover` | `packages/swarm/ui/message_body.ts:1232` | `createElement` | Message aux preview popover (`swarm-aux-popover`) |
| 42 | `imp-tooltip` | `packages/swarm/ui/message_body.ts:1352` | `createElement` | Message control tooltip (`attachControlTooltip`) |
| 43 | `imp-popover` | `packages/swarm/ui/provenance.ts:941` | `createElement` | Provenance popover (`swarm-prov-popover`) |
| 44 | `imp-sheet` | `packages/swarm/ui/reactions.ts:581` | `createElement` | Reaction picker sheet (mobile pair of line 590) |
| 45 | `imp-popover` | `packages/swarm/ui/reactions.ts:590` | `createElement` | Reaction picker popover (desktop pair of line 581) |
| 46 | `imp-popover` | `packages/swarm/ui/reactions.ts:894` | `createElement` | Quick reactions bar popover (`swarm-rx-bar`) |
| 47 | `imp-drawer` | `packages/tasks/ui/index.ts:14254` | `createElement` | Task detail drawer (`imp-tasks-detail-drawer`) |
| 48 | `imp-dialog` | `packages/tasks/ui/index.ts:17773` | `createElement` | New Task dialog |
| 49 | `imp-popover` | `packages/tasks/ui/tasks_explore.ts:4455` | `createElement` | Explore time-horizon popover (`imp-tasks-horizon-popover`) |
| 50 | `imp-drawer` | `packages/tasks/ui/tasks_pipeline.ts:3255` | `createElement` | Pipeline lane/KPI drawer (desktop pair of line 3267) |
| 51 | `imp-sheet` | `packages/tasks/ui/tasks_pipeline.ts:3267` | `createElement` | Pipeline lane/KPI sheet (mobile pair of line 3255) |
| 52 | `imp-dialog` | `packages/views/ui/views_dialogs.ts:130` | `createElement` | `mountModal()` factory (`4` dialogs: lines 200, 416, 456, 913) |
| 53 | `imp-confirm-gate` | `packages/views/ui/views_dialogs.ts:234` | `createElement` | Inline capability-widening gate (`widening-confirm-gate`) |
| 54 | `imp-confirm-gate` | `packages/views/ui/views_dialogs.ts:948` | `createElement` | Inline delete-view gate (`delete-confirm-gate`) |
| 55 | `imp-popover` | `packages/views/ui/views_dom.ts:683` | `createElement` | `mkPopover()` factory (`views_host.ts:692` View actions) |
| 56 | `imp-confirm-gate` | `packages/views/ui/views_inspector.ts:149` | `createElement` | Inline staged-revision widening gate |
| 57 | `imp-sheet` | `packages/workbench/ui/aux_views.ts:967` | `createElement` | Spaces filter sheet (mobile pair of line 975) |
| 58 | `imp-popover` | `packages/workbench/ui/aux_views.ts:975` | `createElement` | Spaces filter popover (desktop pair of line 967) |
| 59 | `imp-tooltip` | `packages/workbench/ui/bottombar.ts:358` | `createElement` | Bottombar/rail item tooltip (`makeTooltip`) |
| 60 | `imp-sheet` | `packages/workbench/ui/bottombar.ts:1792` | `createElement` | `mountOverlayShell()` sheet (mobile pair of line 1796; `2` callers) |
| 61 | `imp-popover` | `packages/workbench/ui/bottombar.ts:1796` | `createElement` | `mountOverlayShell()` popover (desktop pair of line 1792; `2` callers) |
| 62 | `imp-menu` | `packages/workbench/ui/bottombar.ts:2069` | `createElement` | Navigation options context menu (`nav-context-menu`) |
| 63 | `imp-drawer` | `packages/workbench/ui/cloud_launcher.ts:1472` | `createElement` | Set up on Cloud (Free Tier) drawer (`imp-wb-cloud-drawer`) |
| 64 | `imp-confirm-gate` | `packages/workbench/ui/cloud_launcher.ts:2700` | `createElement` | Cloud settings confirm gate (`workbench-cloud-confirm`) |
| 65 | `imp-dialog` | `packages/workbench/ui/feedback.ts:3936` | `createElement` | Send Feedback modal dialog |
| 66 | `imp-popover` | `packages/workbench/ui/feedback.ts:4438` | `createElement` | Screenshot zoom and pan popover (`imp-wb-fb-zoom-popover`) |
| 67 | `imp-popover` | `packages/workbench/ui/omnibox.ts:5945` | `createElement` | Omnibox attachment picker popover (`imp-wb-attach-picker`) |
| 68 | `imp-sheet` | `packages/workbench/ui/provider_onboarding.ts:3841` | `createElement` | Welcome to Impromptu onboarding sheet (sheet-only) |
| 69 | `imp-confirm-gate` | `packages/workbench/ui/settings.ts:5146` | `createElement` | Settings one-way confirm gate (`workbench-settings-confirm`) |
| 70 | `imp-dialog` | `packages/workbench/ui/settings.ts:9324` | `createElement` | Connect Mobile / Pairing Mode dialog |
| 71 | `imp-dialog` | `packages/workbench/ui/settings.ts:12061` | `createElement` | User `config.toml` raw editor dialog |
| 72 | `imp-confirm-gate` | `packages/workbench/ui/shell.ts:9361` | `createElement` | Global sealed Workbench confirm gate (`imp-wb-confirm-gate`) |
| 73 | `imp-confirm-gate` | `packages/workbench/ui/spaces_settings.ts:366` | `createElement` | Share/promote confirm gate (`workbench-share-promote-gate`) |
| 74 | `imp-confirm-gate` | `packages/workbench/ui/spaces_settings.ts:997` | `createElement` | Shared spaces confirm gate (`workbench-spaces-confirm-*`) |
| 75 | `imp-popover` | `packages/workbench/ui/topbar.ts:2170` | `createElement` | Topbar slot aux summary popover (`ensurePop`) |
| 76 | `imp-tooltip` | `packages/workbench/ui/topbar.ts:2424` | `createElement` | Topbar Back button tooltip |
| 77 | `imp-tooltip` | `packages/workbench/ui/topbar.ts:2728` | `createElement` | Topbar slot action tooltip |
| 78 | `imp-menu` | `packages/workbench/ui/topbar.ts:3329` | `createElement` | Topbar action placement menu |
| 79 | `imp-popover` | `packages/workbench/ui/topbar.ts:3994` | `createElement` | Sync & Queue popover (`imp-wb-sync-popover`) |
| 80 | `imp-confirm-gate` | `packages/workbench/ui/versions.ts:2077` | `createElement` | Self-update confirm gate (`update-confirm-gate`) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**Imperative `confirmGate()` call sites (`9`):**
`clients/web/components/confirm_gate.ts:266` (`installConfirmGate`),
`clients/web/components/frame.ts:444`, `agent/ui/agents_panel.ts:680`,
`packages/flywheel/ui/index.ts:3422`, `packages/tasks/ui/tasks_model.ts:1693`,
`packages/tasks/ui/tasks_pipeline.ts:3640`,
`packages/views/ui/views_dom.ts:1092`,
`packages/workbench/ui/provider_onboarding.ts:2502`, and
`clients/mobile/src/app.ts:743`.

**Raw `setAttribute('popover', ...)` sites (`13`):**
`clients/web/components/composer.ts:166`, `menu.ts:77`, `omnibox.ts:221`,
`omnibox.ts:302`, `popover.ts:59`, `select.ts:135`, `toast.ts:41`,
`toolbar.ts:79`, `tooltip.ts:46` (`9` component-internal `manual`);
`packages/views/ui/views_catalog.ts:794` and
`packages/workbench/ui/bottombar.ts:2359` (`2` inert drag ghosts);
`packages/workbench/ui/topbar.ts:181` and `213` (`2` hold/restore flips).

### A.4 Per-Root Production TypeScript Corpus (`14` UI Roots)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| UI Root | Prod `.ts` Files | LOC | Interactive Sites | Overlay Sites | `details` | Target Child Spec |
|---|---:|---:|---:|---:|---:|---|
| `agent/ui` | 3 | 4,161 | 7 | 0 | 0 | `agent/spec.toml` |
| `clients/mobile/src` | 9 | 11,709 | 13 | 5 | 0 | `clients/mobile/spec.toml` |
| `clients/web` | 112 | 50,104 | 98 | 8 | 2 | `clients/web/spec.toml` |
| `packages/automations/ui` | 5 | 4,850 | 11 | 1 | 2 | `packages/automations/spec.toml` |
| `packages/computer/ui` | 2 | 677 | 2 | 1 | 0 | `packages/computer/spec.toml` |
| `packages/cos/ui` | 4 | 3,463 | 5 | 0 | 0 | `packages/cos/spec.toml` |
| `packages/diff/ui` | 11 | 10,592 | 31 | 7 | 4 | `packages/diff/spec.toml` |
| `packages/flywheel/ui` | 6 | 15,521 | 41 | 3 | 0 | `packages/flywheel/spec.toml` |
| `packages/models/ui` | 13 | 20,976 | 22 | 3 | 0 | `packages/models/spec.toml` |
| `packages/speech2text/ui` | 3 | 2,228 | 1 | 0 | 0 | `packages/speech2text/spec.toml` |
| `packages/swarm/ui` | 46 | 59,759 | 92 | 18 | 0 | `packages/swarm/spec.toml` |
| `packages/tasks/ui` | 8 | 34,988 | 82 | 5 | 4 | `packages/tasks/spec.toml` |
| `packages/views/ui` | 10 | 11,595 | 14 | 5 | 2 | `packages/views/spec.toml` |
| `packages/workbench/ui` | 27 | 100,686 | 220 | 24 | 4 | `packages/workbench/spec.toml` |
| **Total (`14` roots)** | **259** | **331,309** | **639** | **80** | **18** | `14` child specs |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### A.5 Top Fixed-Tag Factories and Dynamic `createElement` Sites

Top `22` of `76` compact (`<= 45`-line) multi-call single-control
factories (`>= 8` calls each; all `76` total `677` call sites):

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Calls | Local / Ext | Tag | Factory | Definition |
|---:|---:|---|---|---|
| 74 | 0 / 74 | `imp-button` | `mkButton` | `packages/diff/ui/diff_dom.ts:222` |
| 62 | 0 / 62 | `imp-button` | `mkButton` | `packages/views/ui/views_dom.ts:665` |
| 55 | 31 / 24 | `imp-button` | `createBtnEl` | `packages/tasks/ui/index.ts:13771` |
| 34 | 34 / 0 | `imp-button` | `button` | `clients/mobile/src/app.ts:235` |
| 31 | 31 / 0 | `button` | `hBtn` | `packages/flywheel/ui/flywheel_render.ts:456` |
| 31 | 31 / 0 | `imp-button` | `mkBtn` | `packages/workbench/ui/cloud_launcher.ts:993` |
| 23 | 23 / 0 | `imp-input` | `mkInput` | `packages/automations/ui/automations_drawer.ts:192` |
| 23 | 23 / 0 | `imp-button` | `btn` | `packages/workbench/ui/provider_onboarding.ts:2202` |
| 18 | 8 / 10 | `imp-button` | `mkButton` | `packages/automations/ui/automations_drawer.ts:100` |
| 18 | 18 / 0 | `imp-button` | `btn` | `packages/swarm/ui/history_cache.ts:1211` |
| 18 | 18 / 0 | `imp-button` | `mkBtn` | `packages/workbench/ui/topbar.ts:1529` |
| 16 | 0 / 16 | `imp-input` | `mkInput` | `packages/views/ui/views_dom.ts:767` |
| 14 | 14 / 0 | `imp-button` | `mkButton` | `packages/cos/ui/cos_cockpit.ts:145` |
| 14 | 0 / 14 | `imp-select` | `mkSelect` | `packages/views/ui/views_dom.ts:747` |
| 13 | 13 / 0 | `imp-button` | `mkBtn` | `packages/workbench/ui/spaces_settings.ts:977` |
| 11 | 11 / 0 | `imp-button` | `mkBtn` | `packages/workbench/ui/provider_onboarding.ts:3822` |
| 11 | 11 / 0 | `imp-button` | `mkBtn` | `packages/workbench/ui/versions.ts:2952` |
| 9 | 0 / 9 | `a` | `createRouteLink` | `packages/tasks/ui/index.ts:12633` |
| 9 | 9 / 0 | `imp-button` | `makeIconBtn` | `packages/workbench/ui/feedback.ts:4226` |
| 8 | 8 / 0 | `imp-button` | `btn` | `packages/computer/ui/watch_app.ts:217` |
| 8 | 0 / 8 | `imp-select` | `mkSelect` | `packages/diff/ui/diff_dom.ts:262` |
| 8 | 5 / 3 | `imp-button` | `mkBtn` | `packages/swarm/ui/approval_bar.ts:111` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

All `24` non-parameter dynamic `createElement` calls (the other `41` of `65`
are first-order wrapper parameter bodies):

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| # | Location | Tag Expression | Interactive? |
|---:|---|---|---|
| 1 | `agent/ui/agents_panel.ts:2659` | `IMP_AGENTS_VIEW_TAG` | View/pill custom element host |
| 2 | `clients/web/components/markdown.ts:555` | `mlen === 2 ? 'strong' : 'em'` | No (text/heading/list/label) |
| 3 | `clients/web/components/markdown.ts:637` | `` `h${b.level}` `` | No (text/heading/list/label) |
| 4 | `clients/web/components/markdown.ts:672` | `b.ordered ? 'ol' : 'ul'` | No (text/heading/list/label) |
| 5 | `clients/web/components/message_helpers.ts:452` | `active ? 'button' : 'span'` | Conditional (`button`) |
| 6 | `clients/web/components/omnibox_markdown.ts:460` | `n.kind` | No (inline markdown; `a` uses `data-href`, `tabindex="-1"`) |
| 7 | `clients/web/components/omnibox_markdown.ts:498` | `b.kind` | No (text/heading/list/label) |
| 8 | `clients/web/components/omnibox_markdown.ts:515` | `b.kind` | No (text/heading/list/label) |
| 9 | `clients/web/components/omnibox_markdown.ts:985` | `list.tagName.toLowerCase()` | No (text/heading/list/label) |
| 10 | `clients/web/components/omnibox_markdown.ts:1343` | `bMatch.kind` | No (text/heading/list/label) |
| 11 | `clients/web/components/omnibox_markdown.ts:1350` | `bMatch.kind` | No (text/heading/list/label) |
| 12 | `clients/web/components/omnibox_markdown.ts:1375` | `im.tag` | No (inline markdown; `a` uses `data-href`, `tabindex="-1"`) |
| 13 | `clients/web/core/mount.ts:381` | `n.tag` | Dynamic (`imp.view@1` / `UiNode`) |
| 14 | `packages/diff/ui/diff_app.ts:124` | `IMP_DIFF_PAGE_TAG` | View/pill custom element host |
| 15 | `packages/flywheel/ui/index.ts:2384` | `IMP_FLYWHEEL_VIEW_TAG` | View/pill custom element host |
| 16 | `packages/models/ui/quota_model.ts:14640` | `IMP_MODELS_QUOTA_PILL_TAG` | View/pill custom element host |
| 17 | `packages/models/ui/quota_model.ts:14720` | `IMP_MODELS_QUOTA_VIEW_TAG` | View/pill custom element host |
| 18 | `packages/tasks/ui/index.ts:17779` | `isSelect ? 'div' : 'label'` | No (text/heading/list/label) |
| 19 | `packages/workbench/ui/feedback.ts:1880` | `p.tagName.toLowerCase()` | No (offscreen `cloneDoc` shell) |
| 20 | `packages/workbench/ui/feedback.ts:3247` | `mod.IMP_CANVAS_ANNOTATOR_TAG` | Yes (`imp-canvas-annotator`) |
| 21 | `packages/workbench/ui/feedback.ts:4932` | `mod.IMP_CANVAS_ANNOTATOR_TAG` | Yes (`imp-canvas-annotator`) |
| 22 | `packages/workbench/ui/frame_host.ts:743` | `IMP_FRAME_TAG` | Sandbox host (`imp-frame`) |
| 23 | `packages/workbench/ui/settings.ts:3083` | `level === 1 ? 'h2' : level === 2 ? 'h3' : 'h4'` | No (text/heading/list/label) |
| 24 | `packages/workbench/ui/topbar.ts:2903` | `leafAct ? 'button' : 'span'` | Conditional (`button`) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->
