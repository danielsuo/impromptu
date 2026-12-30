---
title: UI Execution Backlog (M0–M9)
status: active
summary: Phased M0–M9 execution backlog for the domain-free UI engine.
updated: 2026-12-30
---

# Impromptu UI — Execution Backlog (`M0-M9`)

-   **Canonical architecture & design-system specification:** `clients/web/SPEC.md` (v2.0
    — single source of truth; do not duplicate normative contracts here).
-   **Companion product roadmaps:** [`workbench.md`](workbench.md) (Phase 3
    minimal 3-plugin MVP Workbench over `workbench` · `models` · `swarm`) and
    [`blocks.md`](blocks.md) (unified blocks, negotiated paradigms, and
    glanceable widget trust loop).
-   **Core invariant:** `clients/web/` ships strictly three domain-free production
    folders (`theme → core → components`, zero 3P dependencies, zero bundlers,
    zero domain imports) plus dev-only `clients/web/gallery/`; all domain widgets and
    domain API endpoints live in `packages/<name>/ui/` and
    `~/.config/impromptu/ui/` (`clients/web/SPEC.md` §1, §8.1).

## Dependency DAG & 4-Lane Parallelism

```text
Phase 1 (theme + core):   M0 (Lane A) ─┬─▶ M1a (Lane B) ─┬─▶ M3 (4 lanes: 12 Exemplars + gallery + CDP craft)
                                       ├─▶ M1b (Lane C) ─┤        │  [Exemplar Tier A+B Gate]
                                       └─▶ M2  (Lane D) ─┘        ▼
Phase 2 (components):                                        M4 (4 lanes: 36 V0 core + <imp-frame> + CEM)
                                                                  │
Phase 3 (MVP Workbench):                                          ▼
                                                             M5 (4 lanes: workbench · feedback · models · swarm)
                                                                  │
                                                                  ▼
                                                             M6 (default cutover + delete legacy sdk/tmux/shell)
                                                                  │
Phase 4 (expansion):                                              ▼
                                                             M7 (remaining 1P plugins + domain api_*.rs extract)
                                                                  │
                                                                  ▼
                                                             M8 (52 lazy S components + opt-in sw.ts) ─▶ M9 (soak & ship)
```

Every wave splits into **up to 4 file-disjoint lanes (`A-D`)** gated by
`clients/web/scripts/build_frontend.sh --check` and `./tools/verify/doctor.sh --strict`.

--------------------------------------------------------------------------------

## Phase 1 — `clients/web/theme/` & Headless `clients/web/core/` (`M0-M2`, 0 Component Imports) — Complete

-   [x] **`M0` — 44-Token OKLCH Theme Engine, Build Pack & Static Gates (Lane A,
    `clients/web/SPEC.md` §1–§2)**

    -   [x] Land `clients/web/theme/{layers,reset,scales,tokens,base}.css`,
        `clients/web/theme/themes/{default,warm-paper,terminal}.css` (incl.
        `html[data-contrast="more"]` AAA overlay & `forced-colors`),
        `clients/web/theme/{theme,index}.ts` (statically validated literal `theme.json`,
        user-owned `density`/`textScale`/`contrast`/`reducedMotion`, zero-reflow
        `ResolvedTheme`, zero-FOUC nonced boot snippet), and temporary
        `compat.css` bridge.
    -   [x] Update `clients/web/scripts/build_frontend.sh` (3-project `tsc --build`,
        deterministic `boot.js` pack, SHA-256 `asset_manifest.json`), immutable
        CORS `/assets/<sha16>/ui/*` + separate
        `/plugin-assets/<plugin>/<sha16>/`, and strict top-level CSP headers
        (§1.2).
    -   [x] Wire `tools/verify/doctor.sh #10a-#10g`
        (folder/DAG/purity/token/layer/sRGB+WCAG+APCA+Machado-CVD/budget+keymap
        gates).
    -   **Gate (Verified):** `build_frontend.sh --check` & `doctor.sh --strict`
        exit `0`; `clients/web/dist/theme.css = 3.79 KiB` gz (`3,878 B <= 4 KiB`),
        `clients/web/dist/boot.css = 2.30 KiB` gz (`2,357 B <= 8 KiB`),
        `clients/web/dist/boot.js = 20.78 KiB` gz (`21,283 B <= 22 KiB`); 100% of 12
        theme palettes (`default` · `warm-paper` · `terminal` × `light`/`dark` ×
        `normal`/`more`) pass `#10f`; theme switch `<= 8 ms` (1 paint).

-   [x] **`M1a` — Signals, Input, Motion/`presence()`, Floating & Virtualizer
    (Lane B, `clients/web/SPEC.md` §3.1, §3.4, §4.2, §6.4)**

    -   [x] Land
        `clients/web/core/{reactive,press,gesture,motion,floating,virtual,format}.ts`
        (`CLEAN|CHECK|DIRTY` push-pull graph + `BoundaryOwner` error/cycle
        quarantine; click-commit `press.ts` w/ `'virtual'` AT modality;
        static-`touch-action` + boundary-armed `gesture.ts` + inertia tail
        filter; `spring().retarget()`, ~40-LOC 4-state `presence()`, `glide()`,
        `hapticTick()`; Top-Layer `popover="manual"` `safeWorkRect`
        `floating.ts`; Fenwick `virtual.ts`; locale/unit `format.ts`).
    -   **Gate (Verified):** Zero diamond glitches; quarantined fault isolation;
        frame-1 `inert` on `presence()` exit + `<= 2px` 50%-reversal delta; `0`
        passive-scroll violations; `100k`-row virtual scroll `<= 16.6 ms` p95.

-   [x] **`M1b` — Chords, 7-Layer Focus, Headless `doors`, Dispatch & Drivable
    (Lane C, `clients/web/SPEC.md` §3.2–§3.3, §3.5, §5.1)**

    -   [x] Land `clients/web/core/{key,focus,doors,dispatch,drivable}.ts` (domain-free
        `minimal`/`standard`/`vim`/`emacs` presets, hydra modes,
        `attachContext`, `inspectKey`, IME/`229`/`AltGraph`/intl layouts,
        `Mod+Period` agent stop, native `Mod+z` passthrough; 7-layer
        `FocusScope` + `CloseWatcher` + RTL roving focus + `ensureFocusVisible`;
        `sealConfirmHandler` headless `doors`, `reads`/`writes`, strict
        read-only `clampTaintedManifest`, 50-entry human undo + isolated
        agent-batch buckets; 5-trigger `dispatch.ts` + `E_HUMAN_ACTIVE`;
        monotonic `ref` + `key`/`itemKey` + `expectEpoch` `drivable.ts`).
    -   **Gate (Verified):** `0` prefix-shadow/sacred/bare-`one-way` conflicts
        across all 4 presets (`#10g`); `0` IME misfires; `0` `clients/web/components/`
        imports in `clients/web/core/` (`#10b`).

-   [x] **`M2` — Local-First Sync, Store `op_dedupe`, WebMCP, Mount, Layout &
    Widgets (Lane D, `clients/web/SPEC.md` §4–§6, §8.1)**

    -   [x] Land
        `clients/web/core/{queue,state,idb,transports/{store,sse_worker,frame,memory},webmcp/{registry,browser,server},mount,layout,widgets}.ts`
        (eager contiguous `seq` ingestion vs `P0/P1/P2` rAF flush; Store-aligned
        `NodeRecord`/`EdgeRecord`/`TableRowRecord`/`QueryCompleteness`;
        `'acked'`-to-`ackSeq` hold, causal `dependsOn`, field-disjoint
        auto-rebase, 2-phase `'unknown'` `one-way` w/ `probeOp`; partitioned
        `idb.ts` w/ `5s`-bounded leader lock + `viewId` `boot_snapshot`;
        `tabId`-routed `sse_worker.ts` + Safari fallback; `<= 32`-tool WebMCP
        projection; capability-checked `mount.ts` + `*.layout.json` delta
        engine; 2-tier `'first-party'|'sandboxed'` `widgets.ts`).
    -   [x] Land Store `CommitMeta.client_op_id` transactional SQLite
        `op_dedupe` (incl. `outcome_truncated` and
        `GET /api/ops/{client_op_id}`), `StoreOp::PatchNode`, `store_uid` +
        `events_floor_seq` + `resync`
        (`store_changed | schema_changed | cursor_ahead | gap_exceeded`) in
        `/api/events` `hello`/`resync` and `POST /api/read`,
        `clients/web/src/{api_ui_drive,surface_verify}.rs` (`IMP_TURN_TOKEN`,
        constant-time `reply_nonce`, `tab_id` + `409 E_AMBIGUOUS_CLIENT`,
        unified `surfaceTainted`), and
        `imp ui {state,tools,call,schema,check,init-widget}`.
    -   **Gate (Verified):** `0` dropped stream commits under burst; `0`
        duplicate retries (`op_dedupe`); `0` blind `one-way` replays;
        `E_STALE_TARGET` on mismatched `expectEpoch`; `<= 0.2 ms` leaf field
        patch; warm IDB hydrate `<= 12 ms`.

--------------------------------------------------------------------------------

## Phase 2 — `clients/web/components/`, Flagship Exemplar Gate & Craft Harness (`M3-M4`) — Complete

-   [x] **`M3` — 12 Flagship Exemplars, Dev-Only `clients/web/gallery/` & Tier-A/B Craft
    Gate (`clients/web/SPEC.md` §2.5, §7.1–§7.3)**

    -   [x] **Lane A:** `clients/web/components/element.ts` (Light DOM, 0-reparent
        `data-slot`, `moveBefore`), `clients/web/gallery/` (Lookbook + 9-axis live
        environment bar + `0.25×` Slow-Mo/Interrupt Motion Lab, excluded from
        prod; Machado CVD enforced by `doctor.sh #10f` and `<imp-plot>`
        redundant encodings, interactive gallery CVD filter deferred), Tier-A
        CDP craft runner, `button, input, field, form, checkbox, switch` +
        fixtures.
    -   [x] **Lane B:** `select, menu, popover` (incl. which-key HUD),
        `tooltip, dialog, sheet, drawer, toast` + fixtures.
    -   [x] **Lane C:** `tabs` (`glide()`), `table` (CSS-Grid `role="grid"`,
        50k–100k virtualized rows, pinned cols/edit row, 3-state multi-sort, TSV
        copy, `QueryCompleteness`, `itemKey` WebMCP) + fixtures.
    -   [x] **Lane D:** `clients/web/core/plot_math.ts` + `plot` (8 marks, M4 line + 2D
        dot-bin + rect-agg decimation, locked streaming Canvas ring buffer,
        `log`/`symlog`/diverging stack, `syncKey`, brush, CVD encodings) +
        `sparkline, meter, progress, spinner, skeleton` + fixtures.
    -   **Gate (Verified):** All **12 exemplars** (`button, input, select, menu,
        popover, tooltip, dialog, sheet, tabs, toast, table, plot`) pass Tier A
        (`0px` 9-state shift, computed WCAG 2.2 AA + `data-contrast="more"`
        AAA + APCA across all 12 theme/scheme/contrast cells, unclipped
        `:focus-visible`, `>= 44px` coarse-pointer targets, `<= 2px` reversal,
        `<= 4 ms` 100k-pt plot, 60fps 50k-row table) + dev-only unified
        `clients/web/gallery/index.{ts,html}` explorer (`0` entries in prod
        `clients/web/dist/asset_manifest.json`).

-   [x] **`M4` — Remaining V0 Core Components, `<imp-frame>` Sandbox & CEM
    (`clients/web/SPEC.md` §6.2–§6.4, §7.2–§7.3)**

    -   [x] **Lane A:**
        `shell, split, pane, stack, grid, scroll, toolbar, statusbar, section`
        (0-reparent container-width collapse, 1px hairline resize + quiet
        hover/`:focus-within`/touch grab-to-split/swap/float, edge-peek, 3-level
        `pin`, `safeWorkRect` reserved-inset collision suite).
    -   [x] **Lane B:** `omnibox` (`0 ms` contextual prompt + `/` palette,
        cursor-stable async results), `feed, message, composer`.
    -   [x] **Lane C:** `markdown` (`@scope` donut, `isSafeUrl`), `code-block,
        badge, chip, icon, avatar, kbd, callout, state-card, error-boundary,
        confirm-gate` (`sealConfirmHandler`, `isTrusted`, `350 ms` guard,
        provenance).
    -   [x] **Lane D:** `frame` (`blob:`-free CORS `/assets/<sha16>/ui/*`,
        private `MessageChannel`, `'imp'` + `'mcp-apps'` SEP-1865 CSP profiles,
        rate/size clamp, focus escape) + `canvas-annotator` + deterministic
        auto-generated `clients/web/dist/custom-elements.json` (CEM `2.1.0`) &
        `clients/web/dist/llms.txt` (`clients/web/scripts/gen_cem.ts`, served at
        `GET /custom-elements.json` & `GET /llms.txt`, enforced by
        `tools/verify/doctor.sh #10h`).
    -   [x] **Lane S (Workbench Cohort-S leaves):**
        `textarea, kpi, list, row, nav-stack` + paired `@layer components`
        `@scope` stylesheets & dev-only fixtures (auto-discovered by
        `clients/web/scripts/gen_cem.ts` and `clients/web/gallery/index.ts`, bringing total
        shipped v2 Light-DOM components to **53/53** = `48` V0 + `5` Cohort-S).
    -   [x] **Lane F (Transitive `<imp-shell>` static boot-closure slimming to
        `<= 30 KiB` / `30,720 B` stripped-gz):** Decoupled `<imp-shell>`'s
        static runtime edges (`shell` → `focus` for `computeSafeWorkRect` &
        `resolveViewportTier` [re-exported by `layout`]; `layout` decoupled from
        `mount` → `format` with `mount` re-exporting pure key/proto validators;
        `focus` decoupled from `floating`; `drivable` decoupled from static
        `dispatch` → `key` + `doors` via pre-sink responder command queue in
        `focus` flushed into `defaultDispatcher` when `dispatch` loads, loading
        `./dispatch.js` on demand only on `act()`), tightened
        `tools/verify/doctor.sh

        # 10h`and`clients/web/tests/m4e_cem_and_gate.test.ts`from`<= 62,464 B` to hard

        **`<= 30,720 B`** (rejecting fake-lazy eager/top-level dynamic imports),
        and verified 0 deferred fetches on first paint + interactive
        focus/reflow via live Chrome CDP `Network` interception
        (`clients/web/tests/m4e_phase2_gate_cdp.test.ts`):

        | Closure / Asset   | Before    | After     | Delta        | Budget /  |
        : (`_js_minify.py`, : (`M4-E`)  : (`M4-F`)  :              : Headroom  :
        : `gzip -9`,        :           :           :              :           :
        : `mtime=0`)        :           :           :              :           :
        | :---------------- | --------: | --------: | -----------: | --------: |
        | Static            | `7,351 B` | `7,351 B` | `0 B`        | —         |
        : `<imp-shell>` CSS :           :           :              :           :
        : (3 files\:        :           :           :              :           :
        : `theme.css`       :           :           :              :           :
        : `3,878` +         :           :           :              :           :
        : `boot.css`        :           :           :              :           :
        : `2,357` +         :           :           :              :           :
        : `shell.css`       :           :           :              :           :
        : `1,116`)          :           :           :              :           :
        | Static            | `54,336   | `17,045   | `-37,291 B`  | —         |
        : `<imp-shell>` JS  : B` (11    : B` (4     : (`-68.6%`)   :           :
        : (`shell`          : files)    : files)    :              :           :
        : `4,192` +         :           :           :              :           :
        : `reactive`        :           :           :              :           :
        : `3,282` + `focus` :           :           :              :           :
        : `7,097` +         :           :           :              :           :
        : `drivable`        :           :           :              :           :
        : `2,474`;          :           :           :              :           :
        : decoupled         :           :           :              :           :
        : `layout` `6,770`, :           :           :              :           :
        : `mount` `8,676`,  :           :           :              :           :
        : `format` `3,735`, :           :           :              :           :
        : `dispatch`        :           :           :              :           :
        : `4,365`, `key`    :           :           :              :           :
        : `8,947`, `doors`  :           :           :              :           :
        : `2,755`,          :           :           :              :           :
        : `floating`        :           :           :              :           :
        : `3,140`)          :           :           :              :           :
        | **Static          | **`61,687 | **`24,396 | **`-37,291   | **`<=     |
        : `<imp-shell>`     : B`        : B`        : B`           : 30,720 B` :
        : boot total        : (`60.24   : (`23.82   : (`-60.5%`)** : (`+6,324  :
        : (per-file)**      : KiB`, 14  : KiB`, 7   :              : B`)**     :
        :                   : files)**  : files)**  :              :           :
        | **Static          | **`56,544 | **`22,331 | **`-34,213   | **`<=     |
        : `<imp-shell>`     : B`        : B`        : B`           : 30,720 B` :
        : boot total        : (`55.22   : (`21.81   : (`-60.5%`)** : (`+8,389  :
        : (sorted concat    : KiB`)**   : KiB`)**   :              : B`)**     :
        : CSS + JS)**       :           :           :              :           :
        | Packed initial    | `27,518   | `27,518   | `0 B`        | `<=       |
        : boot              : B`        : B`        :              : 30,720 B` :
        : (`theme.css` +    : (`26.87   : (`26.87   :              : (`+3,202  :
        : `boot.css` +      : KiB`)     : KiB`)     :              : B`)       :
        : `boot.js`)        :           :           :              :           :
        | `#10g` 24-module  | `104,962  | `105,871  | `+909 B` /   | `<=       |
        : `@imp/core` joint : B` /      : B` /      : `0 B`        : 106,496   :
        : / max per-module  : `12,281   : `12,281   :              : B` (`+625 :
        :                   : B`        : B`        :              : B`) / `<= :
        :                   :           :           :              : 12,288 B` :

    -   **Gate (Verified —
        `clients/web/tests/{m4e_cem_and_gate,m4e_phase2_gate_cdp}.test.ts`, per-cohort
        `clients/web/tests/{m3*,m4*}_cdp.test.ts`, `clients/web/tests/health_probes_test.rs` &
        `tools/verify/doctor.sh --strict`):** All **53/53** shipped v2
        components
        (`48/48` MVP V0 [`12 E + 36 V0`] plus `5` Cohort-S), **53/53** paired
        `@layer components` `@scope` stylesheets, and **53/53**
        `clients/web/gallery/fixtures/*.fixture.ts` mount in live headless Chromium with
        `0` console/page/log/CSP errors, `0` custom-element collisions, `0`
        Shadow DOM roots, 100% runtime `observedAttributes` parity with CEM
        `2.1.0`, and pass `#10h` (`0`-byte CEM/`llms.txt` drift incl. symlinked
        invocation, `0` legacy v1 leaks, `0` prod `asset_manifest.json` gallery
        leaks; `llms.txt` `15,901 / 16,384 B` [`483 B` headroom], compaction
        tracked ahead of Phase 4 `M8`), representative Tier-A 12-cell
        color/contrast sweep (`default`/`warm-paper`/`terminal` × `light`/`dark`
        × `normal`/`more`), ancestor-unclipped `:focus-visible`, `dir="rtl"`
        mirroring, `forced-colors: active`, `data-motion="reduce"`, `>= 44px`
        coarse-pointer targets + `>= 24px` splitter hit area, and `200%`
        text-scale reflow; packed initial boot `27,518 B`
        (`26.87 KiB <= 30 KiB`) and 7-file transitive static-import
        `<imp-shell>` boot closure **`24,396 B` (`23.82 KiB <= 30,720 B`)**
        per-file / **`22,331 B` (`21.81 KiB <= 30,720 B`)** sorted concat
        (enforced by `doctor.sh #10h` and verified live via Chrome CDP `Network`
        with `0` eager dynamic-import waterfalls); nonced warm-reload
        `CLS = 0.00` (`0.0000`); `0` `<imp-frame>` CSP/escape/spoof bypasses
        (`m4d_frame_annotator_cdp.test.ts`); `0` child reparents, `0` inset
        overlaps, and `<= 1px` overflow across `1440×900 -> 900×800 -> 390×844`.

--------------------------------------------------------------------------------

## Phase 3 — Minimal 3-Plugin MVP Workbench & Legacy Deletion (`M5-M6`, [`workbench.md`](workbench.md)) — Complete

-   [x] **`M5` — 3-Plugin MVP Workbench Build (`workbench` · `models` · `swarm`,
    `clients/web/SPEC.md` §6.2, §8.1–§8.2, [`workbench.md`](workbench.md))**
    -   [x] **Lane A:** `packages/workbench/ui/` — icon-only eyes-top /
        hands-bottom shell, rolled-up sparse `settings`, `default.layout.json`,
        and `minimal` 2-shortcut default (`Mod+Shift+P`, `Mod+Shift+F`).
    -   [x] **Lane B:** `packages/workbench/ui/feedback` (bottom-bar `!`
        trigger,
        silent secret-masked viewport capture + `<imp-canvas-annotator>`) +
        `packages/feedback/`.
    -   [x] **Lane C:** `packages/models/ui/` (`models.quota`
        `<imp-plot>`/`<imp-table>` + `models.quota_pill` + observatory/models
        endpoints).
    -   [x] **Lane D:** `packages/swarm/ui/` — single chronological Omni-Chat
        `swarm.feed`, collapsible `swarm.thread`, animated cat pet
        `swarm.agents_pet`, and `swarm.agents`.
-   [x] **`M6` — Default Route Cutover & Legacy Subtraction (`clients/web/SPEC.md`
    §8.3)**
    -   [x] Cut over `/` to `workbench.default` (`W5a`), deleted legacy
        `ui/sdk/`, `ui/tmux/`, `clients/web/src/tmux_ui/`, `ui/layouts/*.tmux`,
        `ui/presets/`, `ui/assets/`, `ui/widgets/`, `clients/web/components/legacy_*.ts`,
        `clients/web/components/feedback_{fab,modal}.ts`,
        `clients/web/core/{workspace,view_spec,store_client,sse_mux,selection_bus}*`,
        `compat.css`, dead `packages/*/assets/`, dead
        `clients/web/src/{api_windows,command_palette_widget,models_widget}.rs`, and dead
        legacy tests (`W5b`), and enforced retired-path assertions in
        `tools/verify/doctor.sh --strict`.
    -   **Gate:** Warm `F5 <= 50 ms` (`CLS = 0.00`), cold `<= 150 ms`; full
        desktop/mobile/offline/WebMCP/`imp ui` CDP suite green; `-318k` net LOC
        subtraction.

--------------------------------------------------------------------------------

## Phase 4 — Remaining 1P Plugins, Specialist Components, Offline SW & Soak (`M7-M9`)

-   [ ] **`M7` — Complete 1P Plugin Migration & Pure `clients/web/` Zero-Exception Gate
    (`clients/web/SPEC.md` §8.1, §8.3)**
    -   [ ] Migrate `packages/{store,knowledge,agent,skills,tape,feedback}/ui/`
        plus `swarm.{board,inbox}` and `workbench.inspector` (4 parallel lanes);
        extract all remaining domain `clients/web/src/api_*.rs` files; remove all
        transitional exceptions in `doctor.sh #10a-#10h`.
-   [ ] **`M8` — 52 Lazy Specialist Components (`S` Cohort) & Atomic
    `ui_version` SW (`clients/web/SPEC.md` §4.4, §7.3)**
    -   [ ] Land `S`-cohort components on demand across disjoint lanes
        (`combobox, textarea, segmented, editor, diff-view, stream, filter-bar,
        date-picker, calendar, color-picker, dropzone, graph, treemap, sankey,
        funnel, gauge, tree, board, timeline, nav-bar, nav-stack, command-deck`,
        remaining controls/display/AI leaves — each with fixture + Tier A/B
        gate) and opt-in atomic `ui_version` `clients/web/core/sw.ts` (`0`-RTT offline
        navigation, `<= 100 ms` logout/`401` wipe).
-   [ ] **`M9` — Soak, Accessibility, Security & Docs Certification
    (`clients/web/SPEC.md` §8.4)**
    -   [ ] Pass 100% of `clients/web/SPEC.md` §8.4 gates: multi-tab soak/chaos
        (`<= 5 MiB` post-GC growth across `1,000` view switches + `100k`
        events + `500` frames), full WCAG 2.2 AA + `data-contrast="more"` AAA +
        `forced-colors` + `dir="rtl"` + `200%` zoom + mobile/VK matrix, security
        penetration suite, and sync `clients/web/README.md`, `specs/visual-style.md`, and
        `packages/flywheel/skills/flywheel/`.
