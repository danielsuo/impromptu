---
title: Keyboard Shortcuts & Keyboard-First Navigation
status: active
summary: Keyboard-first Workbench, base/plugin shortcuts, and modular overrides.
updated: 2026-12-30
---

# Keyboard Shortcuts & Keyboard-First Navigation

> **Architecture note (2026-12-30):** Following the Option B cutover
> ([`service-topology.md`](service-topology.md)), `clients/web/src/` is now a stateless
> static PWA host (`clients/web/src/static_host.rs`, `ui_plugin_dep_count = 0`) and
> Store HTTP/SSE lives in `state/http/src/` (wired by
> `imp/src/store_server.rs`); all LOC caps/ratchets (including
> `ui_domain_api_loc`) are removed. Citations below to
> `clients/web/src/{server,sse,api*,mvp_*,*_rpc}.rs` reflect the pre-cutover snapshot.

<!-- disableFinding(SNIPPET_EM_DASH) -->

**Status:** Active rollout — `OD-1(A)`–`OD-5(A)` adopted with uniform plugin
ownership (every shortcut, including `workbench` and `views`, is owned by its
declaring plugin; `K1` backend validator, discovery, G8 gate, and Settings
schema, `K2` unified shell keymap resolver, `views`-owned `Mod+1..9` view-slot
shortcuts, platform-gated dynamic `<imp-frame>` chord forwarding, and unified
Settings Keyboard Shortcuts editor, and `K3` first-party plugin
`[[ui.shortcuts]]` migration across `tasks`, `diff`, `flywheel`, `swarm`,
`models`, `agents`, and `speech2text` plus the `tools/verify/doctor.sh`
`ui-shortcut-ownership` gate landed; `K4`–`K5` polish follows). \
**Scope:** End-to-end keyboard navigation, command-driven manipulation,
declarative plugin shortcut contributions (`[[ui.shortcuts]]`), and
plugin-modular sparse user configuration overrides in `config.toml`, built
directly on Impromptu's existing `clients/web/core/{key,focus,dispatch}.ts` engine,
`<imp-omnibox>`, `<imp-popover>` which-key HUD, `SettingsCatalog`, and
`[[ui.pages]]` plugin discovery. \
**Conventions:** `MUST`, `MUST NOT`, `SHOULD`, and `MAY` follow RFC 2119. Every
baseline path and symbol is verified against repository `HEAD`. This
specification is 100% open-source pure.

Pair with [`workbench.md`](./workbench.md) (§2.5, §3, §7),
[`blocks.md`](./blocks.md) (§4.4, §6.1), [`offline.md`](./offline.md) (§6.1),
[`mobile-native.md`](./mobile-native.md) (§4.4), [`tasks.md`](./tasks.md),
[`diff-mode.md`](./diff-mode.md), and `clients/web/SPEC.md` (§3.2, §3.3, §3.5).

--------------------------------------------------------------------------------

## 1. Guiding Philosophy: Keyboard-Complete via Small Chords + Omnibox

### 1.1 North Star

Impromptu's guiding keyboard philosophy is **full pointer-free operability**: a
user `SHOULD` be able to navigate, inspect, filter, compose, review, and
manipulate every Workbench view, pane, stream, thread, list/detail item,
overlay, and confirmation gate entirely from the keyboard — with zero mouse-only
controls and zero focus traps.

Achieving 100% keyboard operability does **not** mean memorizing dozens of
global hotkeys. Instead, Impromptu divides the work cleanly across three
cooperating tiers over **one canonical command registry**
(`clients/web/core/dispatch.ts`):

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Tier | Responsibility | Default Footprint | Examples |
|---|---|---|---|
| **1. Direct chords (`clients/web/core/key.ts`)** | Ultra-high-frequency global entry points, region switching, escape/dismiss, and narrow view-local speed keys. | Strictly small & browser-safe (`minimal` default; opt-in `standard` / `vim` / `emacs` presets). | `Mod+1..9` (pinned nav views), `Mod+p` (focus omnibox), `Mod+Shift+p` (omnibox browse `?`), `Mod+Shift+f` (feedback), `F6` / `Shift+F6` (cycle regions), `Escape` (step dismiss), Tasks `1`/`2`/`j`/`k`. |
| **2. Local spatial & roving focus (`clients/web/core/focus.ts`)** | Standard WAI-ARIA navigation inside whichever region, list, table, tab bar, menu, or split handle currently owns focus. | Always active in focused widgets; never competes with global chords. | `Tab` / `Shift+Tab`, `Arrow*`, `Home` / `End`, `PageUp` / `PageDown`, `Enter`, `Space`, `<imp-split>` separator resize, `<imp-pane>` float arrows. |
| **3. Omnibox fulcrum (`<imp-omnibox>`)** | Carries the entire long tail: page/channel/thread/task/item jumps, `?` unified page search & filter chips, `/` commands & plugin actions, `@` targeting, and contextual mutations. | Unlimited actions at `0` memorized chords; every command stays discoverable by fuzzy name and `<imp-kbd>` hint. | `Mod+p` → `?unread`, `/tasks`, `/settings`, `/refresh`, `/dictate`, `models.refresh`, `@reviewer`, plus any plugin-contributed command. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 1.2 Five Invariants of the Chord-vs-Omnibox Contract

1.  **One command registry, two invocations:** Every keyboard-bindable action
    `MUST` be a registered `CommandSpec` in `clients/web/core/dispatch.ts` (with typed
    `DoorClass`, `Capability[]`, `argsSchema`, and optional `WhenExpr`). Direct
    chords and omnibox `/` items dispatch the exact same `commandId` through the
    same capability, taint, offline, undo, and `<imp-confirm-gate>` pipeline.
    Block fixed-arg `commands[]` (`specs/blocks.md` §4.4, gated by `visibility`
    including `"user"` and `CommandSpec.expose`) project into the same `/`
    omnibox and keymap surface.
2.  **Omnibox-first by default, chord-opt-in:** Plugins `SHOULD` expose their
    long-tail commands in the omnibox with **no** default chord and reserve
    `[[ui.shortcuts]]` defaults for genuinely frequent, view-scoped, or
    ergonomically essential actions. Users can promote **any** omnibox-exposed
    command to a direct chord in `config.toml` without plugin code changes.
3.  **Unbinding never strands an action:** Setting a command's override to `""`
    removes its keyboard chord while leaving the command fully reachable via the
    omnibox (and menus/toolbars).
4.  **Live `<imp-kbd>` reflection everywhere:** Omnibox result rows,
    `<imp-menu>` items, desktop tooltips, and the `key.show_help` reference
    sheet `MUST` derive displayed chords dynamically from
    `keyEngine.chordsFor(commandId)` — never hardcoded key labels.
5.  **Context-preserving omnibox dispatch & focus choreography:** Invoking the
    omnibox from a pane or selected item `MUST NOT` lose the user's contextual
    target or strand focus after execution/dismissal (§3.4).

--------------------------------------------------------------------------------

## 2. Grounding Audit of `HEAD`

### 2.1 Existing Seams Reused Directly

Before introducing any new abstraction, this spec builds on verified seams
already present at `HEAD`:

-   **`clients/web/core/key.ts`:** Complete 1–4 stroke prefix-trie engine (`KeyEngine`),
    5-rank `KeymapLayer` (`builtin: 0`, `preset: 1`, `plugin: 2`, `user: 3`,
    `hydra: 4`), compiled & cached `WhenExpr` parser with SAT overlap solver
    (`whenMayOverlap`), 4 domain-free presets (`minimal`, `standard`, `vim`,
    `emacs`), repeatable `HydraSpec` modes (`RESIZE_HYDRA` with `600 ms` undo
    coalescing), platform-aware `SACRED_RAW` and `UNDO_KEYS` tables, `DoorClass`
    bare `one-way` ban (`E_BARE_ONE_WAY`), `KeyConflictCode` diagnostics,
    IME/dead-key/`AltGraph` and macOS `getLayoutMap()` layout support, WCAG
    2.1.4 (`singleKeyPrefixesEnabled`) and WCAG 2.2.1
    (`chordTimeoutMs: 'none'`), `inspectKey()`, and `chordsFor()`.
-   **`clients/web/core/focus.ts`:** 7-layer focus stack (`base`, `pane`, `float`,
    `popover`, `drawer`, `modal`, `confirm`), `inert` modal isolation,
    `CloseWatcher` + `Escape` preemptor chain (`registerEscapePreemptor`),
    `getResponderChain` (following `data-anchor-owner`), RTL-aware
    `attachRovingFocus` with typeahead (`isRovingTypeaheadActive`),
    `cycleFocusRegion` (`F6`), `ensureFocusVisible` (WCAG 2.4.11), and
    `announce()`.
-   **`clients/web/core/dispatch.ts`:** Unified `Dispatcher` (`registerCommand`,
    `resolveCommand`, `listCommands`, `getDoor`, `dispatch`, `undoStack`,
    `isHumanActive`, `stopAgentDriving`), `CommandSpec.expose`, `one-way`
    confirm gate, and `E_OFFLINE_ONE_WAY`.
-   **`clients/web/components/popover.ts` & `clients/web/components/kbd.ts`:** `<imp-which-key>`
    was consolidated into `<imp-popover>` (`clients/web/SPEC.md` §3.2; no standalone
    `<imp-which-key>` element exists) via `popover.chordSource = keyEngine`
    (`WHICH_KEY_DELAY_MS = 220`, `0 ms` for hydras / step `>= 2` / `?`,
    non-focus-stealing, polite live-region `announce()`, `safeWorkRect`
    collision avoidance); `<imp-kbd>` already formats macOS (`⌘⇧P`) vs.
    Linux/Windows (`Ctrl+Shift+P`) keycaps with LTR isolation inside RTL
    surfaces.
-   **`clients/web/src/mvp_pages.rs`, `clients/web/src/mvp_blocks.rs`, `clients/web/src/asset_pack.rs`:**
    Fail-closed `plugin.toml` `[ui]` sub-table parsing
    (`#[serde(deny_unknown_fields)]`), server-stamped `TrustRing` /
    `BrowserTrust` provenance filtering, deterministic cross-plugin collision
    ordering (`workbench` > first-party `is_builtin` > lexical plugin name >
    declaration order), inline `#imp-mvp-plugins` + `GET /api/mvp/plugins`
    projection, and `snap:mvp_plugins` cold offline hydration.
-   **`packages/services/src/{settings,settings_patch}.rs` &
    `clients/web/src/api_settings.rs`:** Rolled-up JSON-Schema `SettingsCatalog` with
    `SettingOwner` (`core` / `plugin` / `group`), 6-layer provenance,
    `unmodeledSections` preservation, atomic `baseHash` CAS
    `toml_edit::DocumentMut` sparse patching, `is_browser_only_ui_setting`
    fast-path SSE `config.updated` sync, and `snap:settings` offline cache.

### 2.2 Inventory of Current Shortcuts Across `HEAD`

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Surface / File | Current Bindings / Handlers | Mechanism at `HEAD` | Disposition in This Spec |
|---|---|---|---|
| **Workbench shell** (`packages/workbench/ui/shell.ts`, `packages/workbench/src/lib.rs`) | `Mod+1..9` (`layout.switch_view_1..9` live `resolvedNav.pinned` order), `Mod+p` (`omnibox.focus` plain focus without `?`), `Mod+Shift+p` (`workbench.omnibox.focus`), `Mod+Shift+f` (`workbench.feedback.open`), `Escape` (close open thread / unwind detail params) | `createKeyEngine` (`preset: 'minimal'`, `singleKeyPrefixesEnabled: false`) + ad-hoc `doc` `Escape` listener | Keep as curated `minimal` base set (§3.2); unify `Escape` choreography (§3.4) and bind `<imp-popover chordSource>` HUD. |
| **Omnibox** (`clients/web/components/{omnibox,omnibox_markdown}.ts`, `packages/workbench/ui/omnibox.ts`) | `ArrowUp`/`ArrowDown`/`Home`/`End`, `Tab` (complete), `Enter`/`Shift+Enter`/`Mod+Enter` (submit vs. newline vs. apply page filter), `Escape` (step dismiss), `Backspace` (token/chip delete), `Mod+{b,i,e,z}`, `Mod+Shift+{x,z}`, standalone fallback `Mod+Shift+p` / `Mod+p` / `Mod+k Mod+k`; in-flight unified `?` page search replacing per-page search icon buttons | Component-local listeners + `registerEscapePreemptor` + `host.keyEngine.chordsFor()` | Preserve all local editing/popup keys; add `lastFocusedTarget` responder fallback (§3.4) and stop falling back to static `it.chords` when unbound (§7). |
| **Feedback modal** (`packages/workbench/ui/feedback.ts`, `clients/web/components/canvas_annotator.ts`) | `Mod+Enter` (submit), `Escape` (nested popover → active annotator edit → cancel dictation → close dialog), `Enter`/`Escape` (annotator text input), `Mod+z`/`Mod+Shift+z`/`Ctrl+y` (annotator undo/redo); when expanded: `Space` (pan), `b`/`a`/`p`/`r`/`h` (box/arrow/pen/redact/pan), `+`/`=`/`-`/`_`/`0` (zoom/reset) | Modal-scoped `keydown`/`keyup` listeners | Keep modal-local (never global); mark annotator canvas `data-focus-capture` while active so single-key chords never leak. |
| **Tasks** (`packages/tasks/ui/{tasks_board,tasks_detail}.ts`) | `1` (`tasks.tab.pipeline`), `2` (`tasks.tab.explore`), `j`/`k` (`tasks.cursor.next`/`prev`), `/` (`tasks.search`), `ArrowUp`/`ArrowDown`/`Enter` (row nav/open), `Escape` (close filter / decide / detail / focus) | **Private** `createKeyEngine` inside `tasks_board.ts` + ad-hoc `keydown` | Migrate `1`/`2`/`j`/`k`/`/` to declarative `packages/tasks/plugin.toml` `[[ui.shortcuts]]` over the shared shell `KeyEngine` so users can inspect, rebind, or unbind them (§4, §5). |
| **Swarm / Chat & Agents** (`packages/swarm/ui/{feed,feed_read,thread,channels,channel_crud,reactions,agents_pet,history_cache,message_body}.ts`) | `ArrowDown`/`PageDown`/`End`/`Space` (mark-read at bottom), `Escape` (close provenance/thread, clear filter, close reaction picker / pet popover, cancel queued edit), `ArrowDown` (open pet popover), `ArrowLeft` (or RTL `ArrowRight`) closes focused thread, `ContextMenu`/`Shift+F10` (reaction quick bar), reaction grid arrows, `Enter` (save queued edit / submit channel form), `imp-frame-chord` forwarding | Ad-hoc DOM listeners + `attachRovingFocus` on channels | Preserve component-local keys; add keyboard-complete feed message cursor & thread/reply/channel actions via commands + optional `[[ui.shortcuts]]` (§2.3, §11). |
| **Models / Flywheel / Speech2Text** (`packages/{models,flywheel,speech2text}/ui/`) | `quota_pill.ts` (`ArrowDown`/`Escape`), `flywheel_render.ts` (`Escape` clears stage filter), `speech2text/ui/index.ts` (`Escape` cancels active dictation; `speech2text.toggle` registered as omnibox command with no default chord) | Local listeners + `CommandSpec` | Exemplar omnibox-first pattern (`speech2text.toggle` has no default chord but becomes user-bindable under `speech2text` overrides). |
| **Core components** (`clients/web/components/{shell,list,table,tabs,menu,select,feed,message_helpers,diff_view,split,pane,plot,sheet,dialog,drawer,confirm_gate,toolbar,filter_box,nav_stack,chip,input,composer}.ts`) | `F6`/`Shift+F6` (`<imp-shell>`), `Arrow*`/`Home`/`End`/`PageUp`/`PageDown`/`Enter`/`Space`/`F2`/`Mod+a`/`Mod+c`/`Alt+Arrow*` (`<imp-table>`, `<imp-list>`, `<imp-tabs>`, `<imp-menu>`, `<imp-select>`, `<imp-split>`, `<imp-pane>`, `<imp-plot>`, `<imp-sheet>`), `Mod+a` scoped message selection (`message_helpers.ts`), `<imp-diff-view>` (`j`/`k`/`c`/`e`/`Escape`/`Shift+Arrow*`), `<imp-feed>` (`j`/`k`/`Arrow*`/`Home`/`End`), `<imp-chip>` (`Backspace`/`Delete`) | Component-local WAI-ARIA & roving handlers | Preserve as Tier-2 local keys (§3.3); keep global bindings from shadowing them. |
| **Legacy backend config** (`clients/web/src/{shortcuts,settings,api_settings,plugins}.rs`) | `ShortcutsConfig` with 9 flat fields (`toggle_omni`, `toggle_feedback`, `toggle_aux`, `focus_tmux_cmd`, `refresh`, `open_settings`, `next_window`, `prev_window`, `dismiss`), `preset`, `bindings`, `custom`, plus `[ui.commands.<id>].shortcut` | Flat struct + duplicate map + single-stroke-only collision check | Subtract dead flat fields & duplicate `custom` cleanly with a one-shot migration path (§9). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 2.3 Verified `HEAD` Structural Defects & Keyboard-Reachability Gaps

1.  **Private `KeyEngine` fragmentation:** `packages/tasks/ui/tasks_board.ts`
    instantiates its own `createKeyEngine({ target: null })` instead of
    registering on the Workbench `KeyEngine`, making `1`/`2`/`j`/`k`/`/`
    invisible to `key.inspectKey()`, Settings, which-key, and user overrides.
2.  **Omnibox responder-chain blind spot:** `clients/web/core/widgets.ts` registers
    widget commands with `scope: req.root`, whereas `<imp-omnibox>` calls
    `host.dispatcher.listCommands(this)` and `dispatch(..., { target: this })`
    (`clients/web/components/omnibox.ts`). Because the docked omnibox lives in the
    bottombar outside the active pane's DOM subtree, pane-scoped commands are
    unreachable from the omnibox unless registered globally.
3.  **Unwired presets & context keys:** `clients/web/core/key.ts` ships `standard`,
    `vim`, and `emacs` presets referencing `layout.{split,focus,zoom,equalize,
    close_pane,toggle_pin,toggle_float,resize_mode,next_pane}`,
    `focus.cycle_region`, `key.show_help`, `agent.stop_driving`, and
    `list.{next,prev,first,last,filter}`, but `packages/workbench/ui/shell.ts`
    wires only `view.id`, registers `layout.switch_view` (plus
    `layout.switch_view_1..9`), and maps 4 fallback branches
    (`ui.open_settings`, `omnibox.focus`/`focus.primary_input`,
    `ui.report_issue`, `theme.cycle_scheme`) — leaving `pane.kind`,
    `pane.zoomed`, `layout.tier`, `sync.offline`, and `agent.driving` unset and
    most `standard`/`vim`/`emacs` bindings as silent `E_NOT_FOUND` no-ops.
4.  **Unmounted which-key HUD & missing help sheet:** `<imp-popover>` already
    implements the complete `chordSource` HUD, yet `shell.ts` never mounts one
    and `key.show_help` has no registered dialog/sheet.
5.  **Frame `Mod+p` gap & `Mod+Shift+{p,f}` platform leak:** `<imp-frame>`
    forwards nonced `imp-frame-chord` (`clients/web/components/frame.ts`, handled by
    `shell.ts` alongside legacy `imp-frame-key`), including platform-gated
    `Mod+1..9` in `clients/web/src/frame.rs`; however, `FRAME_CHORDS`
    (`clients/web/core/transports/frame.ts`) still omits `Mod+p`, and
    `Mod+Shift+{p,f}` in `clients/web/src/frame.rs` and `clients/web/components/frame.ts` still
    check `e.ctrlKey !== e.metaKey` without macOS platform gating (matching
    macOS `Ctrl+Shift+{p,f}` and Linux/Win `Meta+Shift+{p,f}` today, and
    risking macOS `Ctrl+p` interception if `Mod+p` were added naively).
6.  **Rust vs. TypeScript chord canonicalizer drift:** `clients/web/src/shortcuts.rs`
    maps punctuation to symbols (`,`, `.`, `/`), supports only `F1`–`F12`,
    accepts `spacebar`, and omits `Insert`, `plus`, `super`/`win` aliases, bare
    uppercase `A`–`Z` → `Shift+<lower>`, `SPUNCT` `Shift`-stripping,
    `SACRED_RAW`, `WhenExpr`, platform expansion, and prefix-shadow checks;
    `clients/web/core/key.ts` canonicalizes punctuation to DOM names (`Comma`, `Period`,
    `Slash`) and supports `F1`–`F24` and `Insert`.
7.  **Unimplemented `keymap.json` spec drift:** `clients/web/SPEC.md` references
    `~/.config/impromptu/ui/keymap.json`, which has `0` readers in `clients/web/src/` or
    `packages/`. Keeping a single config file (`config.toml`) subtracts a
    parallel file format.
8.  **Current pointer-only / incomplete keyboard flows (tracked in `K4`–`K5`):**
    -   *Chat feed & threads:* `<imp-feed>` moves focus across rows with
        `j`/`k`/`Arrow*`, but opening a focused message's reply thread, jumping
        between feed and open thread split, switching channels without a mouse,
        or invoking per-message actions (react, copy, inspect aux/provenance)
        lacks cohesive command + keyboard flows.
    -   *Approvals card (`packages/workbench/ui/approvals.ts`):* Already carries
        a `role="region"` landmark (`F6`-reachable), but renders
        non-focus-stealing buttons with no direct command or shortcut to jump
        straight to or resolve pending approvals from the keyboard.
    -   *Secondary pages (`Quota`, `Agents`, `Flywheel`, `Settings`):* Missing
        consistent pane-focus entry after omnibox navigation, keyboard row
        activation/drawer focus return, and press-to-record shortcut editing in
        Settings.
9.  **Plugin config `deny_unknown_fields` boundary (drives `OD-1`):**
    `core/src/plugin/lifecycle.rs` defines `PLUGIN_POLICY_KEYS` (stripped by
    `core/src/plugin/manifest.rs` before forwarding `[plugins.<name>]` to
    plugins via `HelloParams`/`ConfigReloadParams` and
    `resolve_named_plugin_group`). Every other key under `[plugins.<name>]` is
    forwarded verbatim into plugin config parsers — most of which enforce
    `#[serde(deny_unknown_fields)]` (`WorkbenchConfig`, `Speech2TextConfig`,
    `TasksConfig`, `FlywheelConfig`, `Swarm`, plus `set_plugin_group_config`
    JSON Schema `additionalProperties = false`). Section 5.1 and `OD-1` address
    this constraint directly without hiding it.

--------------------------------------------------------------------------------

## 3. Deterministic Three-Layer Model & Base Shortcuts

### 3.1 Layer Stack & Precedence (`base` < `plugin` < `user`)

The keyboard architecture maps directly onto `clients/web/core/key.ts`'s existing 5-rank
`KeymapLayer` without inventing a second keymap engine:

```text
Lowest rank                                                      Highest rank
┌──────────────────┐  ┌──────────────────┐  ┌─────────────────┐  ┌────────────┐
│ Base Layer       │< │ Plugin Layer     │< │ User Layer      │< │ Transient  │
│ rank 0: builtin  │  │ rank 2: plugin   │  │ rank 3: user    │  │ rank 4:    │
│ rank 1: preset   │  │ [[ui.shortcuts]] │  │ config.toml     │  │ hydra      │
│ (minimal|std|    │  │ + runtime reg    │  │ (base + per-    │  │ (active    │
│  vim|emacs)      │  │ (additive only)  │  │  plugin tables) │  │  session)  │
└──────────────────┘  └──────────────────┘  └─────────────────┘  └────────────┘
```

**Resolution rules (pure, deterministic, identical on server & client):**

1.  **Within-layer validation:** Every chord is canonicalized to
    `clients/web/core/key.ts`'s form (`1..=4` strokes, modifier order
    `Mod+Ctrl+Alt+Shift+Meta+<Key>`, accepting both `Mod+,` and `Mod+Comma` on
    input and normalizing to DOM names `Comma`/`Period`/`Slash` for comparison
    and `canonical_eq`), every `when` expression is parsed against the closed
    `ContextKey` set, every stroke-1 expansion is checked against `SACRED_RAW`
    on each target platform, and every bare single-stroke binding is checked
    against `DoorClass !== 'one-way'`.
2.  **Cross-layer precedence (additive `plugin`, protected `base`, sovereign
    `user`):**
    -   `plugin` layers *additively* on top of `base` (`builtin` + `preset`):
        although raw `clients/web/core/key.ts` ranks `plugin: 2` above `preset: 1` (so
        `workbench` can bind `MINIMAL`'s generic `Mod+Shift+p` and `Mod+Shift+f`
        slots to `workbench.omnibox.focus` and `workbench.feedback.open`), the
        resolver protects effective `base` chords from sibling/external plugins
        before calling `keyEngine.register()`. Any non-`workbench` plugin
        binding whose expanded chord collides with or prefix-shadows an active
        `base` binding in an overlapping `WhenExpr` (`whenMayOverlap`) is
        **dropped** with a non-fatal warning (`W_BASE_SHADOWED_BY_PLUGIN`);
        `base` wins, and the plugin's command remains reachable via the omnibox
        and user-bindable. *(Example: under `vim`, `LIST` claims `j`/`k`/`/`
        when `pane.kind in ['list','feed','table']`, so `tasks` scopes its
        `j`/`k`/`/` with `pane.kind == 'tasks.board'` — or delegates to
        `list.{next,prev,filter}` — to stay provably disjoint.)*
    -   `user` overrides both `base` and `plugin`: rebinding a command in the
        `user` layer computes the *effective* lower-layer chords currently owned
        by that exact `commandId` (so `omnibox.focus` owns `Mod+p` — never
        `workbench.omnibox.focus`'s `Mod+Shift+p` — despite `MINIMAL` listing
        both) and inserts `{ chord: lowerChord, command: null, layer: 'user' }`
        for each (scoped to matching `when` / `args` when structured). Any
        `user` chord matching a lower-layer default for a *different* command
        shadows that lower default cleanly (recorded in `inspectKey()` as
        `shadowedBy` and surfaced as `W_USER_SHADOWED_DEFAULT`; see `OD-3`).
        Prefix shadows against lower layers are gated by `E_PREFIX_SHADOW`
        (§5.5) because `clients/web/core/key.ts` rejects unmuted cross-layer prefix
        shadows.
    -   Unbinding (`""`) in the `user` layer inserts
        `{ chord, command: null, layer: 'user' }` for every effective
        lower-layer binding of that command, freeing the chord for browser
        defaults (e.g., unbinding `omnibox.focus` frees `Mod+p` and restores
        native Print while keeping `Mod+Shift+p` intact) or for binding to
        another command.
3.  **Prefix-trie matching & stroke-1 freeze:** Inherited verbatim from
    `clients/web/core/key.ts`: context (`snap(target)`) and `paneId` freeze on stroke 1;
    failed continuations immediately reset the prefix with zero swallowed keys;
    active multi-stroke prefixes and hydras drive `<imp-popover chordSource>`
    and preempt `Escape` via `registerEscapePreemptor`.

### 3.2 Curated Base Shortcut Set & Preset Interaction

The default `minimal` preset keeps the memorized global surface intentionally
small while preserving sacred browser chords (including `Mod+0` zoom reset) and
giving instant keyboard access to pinned nav views, the omnibox, region
traversal, dismissal, and feedback:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Canonical Chord | Apple | Linux / Win | Command ID | `when` | Purpose |
|---|---|---|---|---|---|
| `Mod+1`..`Mod+9` | `⌘1`..`⌘9` | `Ctrl+1`..`Ctrl+9` | `views.switch_slot_1..9` (plus unbound `views.switch_slot_10`; legacy `layout.switch_view*`) | `!focus.capture && !(focus.layer in ['modal', 'confirm'])` | Owned by `views`: switch to 1-based Nth live `resolvedNav.pinned` view (`0 ms`, `preventDefault()`, preserves drafts, closes transient `?`/omnibox popup; no-ops when `N > pinned.length` or already active; slot 10 defaults to `""` so `Mod+0` zoom reset stays sacred; rebind/unbind per slot in `[ui.shortcuts.plugins.views]` or all via `views.switch_slot = ""`). |
| `Mod+p` | `⌘P` | `Ctrl+P` | `workbench.omnibox.input` (legacy `omnibox.focus`) | *(global, non-modal-inert)* | Owned by `workbench`: plain focus of docked omnibox (clears untouched bare `?`, preserves prose draft & caret; unbind `""` to restore Print). |
| `Mod+Shift+p` | `⌘⇧P` | `Ctrl+Shift+P` | `workbench.omnibox.focus` | *(global, non-modal-inert)* | Owned by `workbench`: open omnibox browse (`?` search/commands on empty draft; select-all when already focused with text). |
| `Mod+Shift+f` | `⌘⇧F` | `Ctrl+Shift+F` | `workbench.feedback.open` | *(global when feedback enabled)* | Owned by `workbench`: silent secret-masked viewport capture & Feedback dialog. |
| `Mod+Comma` (`Mod+,`) | `⌘,` | `Ctrl+,` | `workbench.view.settings` | `!focus.capture && !(focus.layer in ['modal', 'confirm'])` | Owned by `workbench`: open rolled-up core and plugin Settings from any view (idempotent when already on Settings, preserves drafts, editable/unbindable/resettable in Settings → Keyboard Shortcuts). |
| `Mod+Period` | `⌘.` | `Ctrl+.` | `agent.stop_driving` | `agent.driving` | Immediately abort active agent UI-driving turn. |
| `F6` / `Shift+F6` | `F6` / `⇧F6` | `F6` / `Shift+F6` | `focus.cycle_region` | *(global, non-modal-inert)* | Cycle focus forward/backward across topbar/nav, primary pane, split detail pane, and omnibox (and escape `<imp-frame>`). |
| `Escape` | `⎋` | `Esc` | *(focus stack + step unwind)* | *(contextual)* | Strict one-step dismiss: active chord/hydra → topmost popover/omnibox popup → active dictation → confirm/modal/drawer → active inline edit/selection/filter → collapsible detail/thread pane → editable blur. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**Base commands that are omnibox-first in `minimal` (unbound by default,
activated in `standard` / `vim` / `emacs`, and always bindable in user
config):**

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Command ID | Omnibox `/` | `standard` Preset Chord | `vim` / `emacs` Additions | `when` | Purpose |
|---|---|---|---|---|---|
| `key.show_help` | `/shortcuts` | `?` and `Mod+k ?` | — | `SINGLE` / `!focus.capture` | Open searchable keyboard shortcuts reference dialog (shows effective live bindings + conflicts). |
| `workbench.nav.back` | `/back` | `Alt+BracketLeft` *(candidate)* | — | `!focus.editable && !focus.capture` | Unwind active detail/thread or navigate history back. |
| `omnibox.focus` | — | `Mod+p`, `Mod+k Mod+k` | `Ctrl+x b` (`emacs`) | `!focus.capture` / `EMACS_W` | Firefox-safe / Emacs-native omnibox entry. |
| `omnibox.commands` | `/` | — *(user-bindable)* | — | — | Focus omnibox prefilled with `/` command mode. |
| `omnibox.search` | `?` | — *(user-bindable)* | — | — | Focus omnibox prefilled with `?` page-scoped search mode (also jumps across channels, threads, and items). |
| `ui.undo` / `ui.redo` | `/undo`, `/redo` | `Mod+z` / `Mod+Shift+z` | — | `!focus.editable` | App-level undo/redo (`UndoStack`); never intercepts native text undo. |
| `layout.switch_view` | `/<page>` | `g 1`..`g 9` *(adds to `Mod+1..9`)* | — | `SINGLE` | Jump to Nth live pinned nav page (resolved dynamically from `resolvedNav.pinned` order — zero hardcoded view list); channels & threads jump via omnibox `?`/`/` or plugin commands (`K4`). |
| `focus.primary_input` | — | `g i` | — | `SINGLE` | Focus active pane's primary interactive input / omnibox. |
| `layout.focus` | — | `Mod+k {h,j,k,l,Arrow*}` | `Space w {h,j,k,l}` (`vim`), `Ctrl+x o` (`emacs`) | `!focus.capture` / `SINGLE` / `EMACS_W` | Move focus across open split panes (e.g., Chat feed ↔ open Thread, Tasks board ↔ Detail). |
| `layout.split`, `layout.zoom`, `layout.equalize`, `layout.close_pane`, `layout.toggle_pin`, `layout.toggle_float`, `layout.resize_mode` | `/layout`, `/swap`, `/float` | `Mod+k {\,-,z,=,x,p,d,r}` | `Space w {s,v,z,=,c,r,p,d}` (`vim`), `Ctrl+x {2,3,0,1,+}` (`emacs`) | `!focus.capture` / `SINGLE` / `EMACS_W` | Full keyboard pane & split management (including `RESIZE_HYDRA` on `r`). |
| `theme.cycle_scheme` | `/theme` | `Mod+k t` | — | `!focus.capture` | Cycle light / dark / system color scheme. |
| `list.{next,prev,first,last,filter}` | — | — | `j`/`k`/`g g`/`Shift+g`/`/` (`vim`) | `LIST` | Generic list/feed/table traversal in `vim` preset; active-item selection/activation uses `Space`/`Enter` and item actions use `Shift+F10`/`ContextMenu` or contextual `/` commands (§3.3–§3.4). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

*(Guard shorthands match `clients/web/core/key.ts`: `SINGLE = !focus.editable &&
!focus.capture && !focus.activatable && !focus.composite && !overlay.open`;
`LIST = SINGLE && pane.kind in ['list', 'feed', 'table']`;
`EMACS_W = !focus.editable && !focus.capture && !text.selected`.)*

**Preset interaction rule:** Changing `preset` (`minimal` ↔ `standard` ↔ `vim` ↔
`emacs`) swaps only rank-1 bindings (`KeymapLayer = 'preset'`). User overrides
(rank 3) and plugin defaults (rank 2) stay completely intact — a user on
`minimal` can bind `key.show_help = "?"` or rebind/unbind
`workbench.view.settings` individually without enabling all of `standard`, and a
user on `standard` can unbind `layout.switch_view` (`""`, or just `g 1` via
`{ chord = "", args = { slot = 1 } }`) or rebind `Mod+k s` without leaving
`standard`.

### 3.3 Tier-2 Component-Local WAI-ARIA Keys (Non-Global)

Standard component keys remain strictly local to the focused control or active
overlay scope and `MUST NOT` be re-declared as global shortcuts:

-   **Focus & landmarks:** `Tab` / `Shift+Tab` (trapped only inside `modal` /
    `confirm` focus scopes), `F6` / `Shift+F6` (region ring).
-   **Roving composites (`attachRovingFocus`):** `Arrow*` (RTL-aware), `Home`,
    `End`, `PageUp` / `PageDown`, `Enter`, `Space`, and 500 ms typeahead in
    navigation bars, tabs, menus, selects, lists, tables, and feeds.
-   **Editable & rich omnibox controls:** `Enter` / `Shift+Enter` / `Mod+Enter`,
    `Tab` completion, `Backspace` token/chip removal, `Mod+{b,i,e}` and
    `Mod+Shift+x` markdown formatting, native `Mod+{c,x,v,a,z}` / `Mod+Shift+z`
    / `Ctrl+y`.
-   **Direct-manipulation keyboard parity (WCAG 2.5.1 / 2.5.7):** `<imp-split>`
    separator (`Arrow*` `24 px` / `Shift+Arrow*` `96 px` / `Home` / `End` /
    `Enter` collapse-or-reset), `<imp-pane>` float grab (`Arrow*` `16 px` /
    `Shift+Arrow*` `64 px`), `<imp-sheet>` handle (`Arrow*` detents / `Home` /
    `End`), `<imp-table>` (`F2` inline edit, `Alt+Arrow*` column resize, `Mod+c`
    TSV copy), `<imp-plot>` (`ArrowLeft`/`ArrowRight` inspect, `+`/`-` zoom,
    `Escape` reset), `<imp-chip>` (`Backspace`/`Delete` remove).

### 3.4 Context-Preserving Omnibox Dispatch & Focus Choreography

To make the omnibox genuinely carry the heavy lifting of pointer-free navigation
and manipulation, `packages/workbench/ui/` and `clients/web/components/omnibox.ts` `MUST`
maintain a deterministic focus & context handoff:

1.  **Capture pre-omnibox context on entry:** Whenever focus enters
    `<imp-omnibox>` (via `Mod+p`, `Mod+Shift+p`, `omnibox.search`,
    `omnibox.commands`, or pointer), record:
    -   `lastFocusedTarget: HTMLElement | null` (the active element outside
        `<imp-omnibox>` prior to focus transfer),
    -   `lastFocusedPaneId: string | null` (`resolvePaneId(lastFocusedTarget)`),
    -   `lastSelectionContext` (optional active item/row key from the pane's
        attached `KeyEngine` context).
2.  **Contextual command discovery & dispatch:** When `<imp-omnibox>` lists
    commands (`/` or `?`) or executes a selected `commandId`, it queries
    `dispatcher.listCommands(effectiveTarget)` and dispatches with
    `target: effectiveTarget` where `effectiveTarget = lastFocusedTarget
    ?.isConnected ? lastFocusedTarget : this`. Pane-scoped widget commands
    registered via `WidgetContext.registerCommand` (`scope: req.root`) therefore
    appear automatically in `/` whenever their pane was active and execute on
    the exact pane the user came from.
3.  **Deterministic post-action focus transfer:**

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Omnibox Outcome | Focus Destination | Draft / Caret State |
|---|---|---|
| **Dismissed via `Escape` (popup closed, transient `?`/`/` cleared)** | Restores to `lastFocusedTarget` (if connected, visible, non-inert; else active pane's primary focusable; skipped on coarse-pointer mobile per `shouldSuppressAutoFocus`). | Restores saved pre-command prose draft & caret. |
| **Non-focus-changing command executed** (e.g., `swarm.feed.mark_read`, `models.refresh`, `tasks.tab.explore`) | Returns focus to `lastFocusedTarget` (or active pane) so the user can immediately keep navigating with `j`/`k`/arrows. | Restores pre-command draft without leaving stale `/cmd`. |
| **Focus-changing / navigation command executed** (`isFocusChanging(spec)` — e.g., `/tasks`, `/settings`, `workbench.view.*`, jumping to a `?` search hit) | Transfers focus to the target view's primary landmark / jumped item (`ensureFocusVisible` + `announce`), never leaving focus stranded on a hidden pane. | Clears transient `?`/`/` token; preserves target-scoped message drafts. |
| **`one-way` command invoked (via chord or omnibox)** | Moves focus into `<imp-confirm-gate>` (`layer: 'confirm'`, `trap: true, modal: true`, initial focus on `Cancel` or confirmation input); on cancel or confirm, restores focus cleanly to `lastFocusedTarget` (or opener). | Unchanged. |
| **Message submitted (`Enter` / `Mod+Enter`)** | Remains in omnibox on desktop so rapid multi-message typing works; `Escape` exits back to the active pane/feed. | Clears sent message; restores saved draft on target switch. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 4. Declarative Plugin Shortcut Contributions (`[[ui.shortcuts]]`)

### 4.1 Canonical `plugin.toml` Schema

Any plugin that declares `[ui]` `MAY` contribute default shortcuts via one
canonical `[[ui.shortcuts]]` table array in `plugin.toml`, mirroring the
structure, fail-closed parsing, and wire projection of `[[ui.pages]]`
(`specs/workbench.md` §7.2) and `[[ui.blocks]]` (`specs/blocks.md` §7.1).

Parsed in `clients/web/src/mvp_shortcuts.rs` (new in `K1`, backed by a pure validator in
`packages/services/src/shortcuts.rs`, also new in `K1`) with
`#[serde(deny_unknown_fields)]` — `0 LOC` in `core/` or `imp/`.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Field | Type (Default) | Validation & Semantics |
|---|---|---|
| `command` | `string` *(required)* | Canonical command ID matching `^[a-z][a-z0-9_-]{0,62}(\.[a-z][a-z0-9_-]{0,62})+$` (`<= 128` bytes, zero prototype segments). `MUST` start with `<plugin>.` or `<plugin_snake>.` uniformly across every plugin, including `workbench.*` and `views.*` (no unprefixed base exceptions). |
| `chord` | `string` *(required)* | Canonical `1..=4` space-separated strokes (`Mod+Ctrl+Alt+Shift+Meta+<Key>`), or exact `""` to declare a default-unbound bindable command (whitespace-only strings are rejected). Non-empty chords `MUST NOT` match `SACRED_RAW` on any target platform and `MUST NOT` be a bare single-stroke chord (unmodified or `Shift+<char>`) for a `door = "one-way"` command. To contribute multiple default chords for one command, declare multiple `[[ui.shortcuts]]` entries. |
| `when` | `string?` (`""`) | Optional `WhenExpr` validated at parse time against the closed `ContextKey` set (`focus.*`, `text.selected`, `pane.*`, `view.id`, `layout.tier`, `overlay.open`, `sync.offline`, `agent.driving`, `platform.mac`, `plugin.<own_plugin>.*`). **Auto-safety guard:** any bare or `Shift+<char>` single-key `chord` automatically intersects at compile time with `!focus.editable && !focus.capture && !overlay.open` so plugins can never accidentally break typing, IME, typeahead, or modals (see `OD-5` on `focus.activatable`). |
| `args` | `table?` (`none`) | Optional static JSON/TOML object passed to `dispatcher.dispatch(command, args)`. Max nesting depth `4`, max serialized size `1,024` bytes, zero `__proto__`/`constructor`/`prototype` keys. |
| `title` | `string?` (`none`) | Optional single-line display label (`1..=64` chars, no control chars) for which-key HUD & Settings before runtime `CommandSpec.title` mounts. |
| `description` | `string?` (`none`) | Optional single-line description (`1..=160` chars, no control chars). |
| `platform` | `"all" \| "mac" \| "other"` (`"all"`) | Restricts binding activation and platform conflict checks to macOS/iOS (`"mac"`), Linux/Windows/ChromeOS (`"other"`), or all platforms (`"all"`). |
| `presets` | `string[]?` (all 4) | Optional non-empty, duplicate-free subset of `["minimal", "standard", "vim", "emacs"]` in which this default activates (lets plugins ship `vim`-only extras without crowding `minimal`). |
| `door` | `"read" \| "two-way" \| "one-way"` (`none`) | Optional door classification (also accepts `two_way` / `one_way` aliases). Combined with any matching `[[ui.commands]]` entry using the strictest door so `E_BARE_ONE_WAY` cannot be downgraded. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**Per-plugin cap:** `MAX_SHORTCUTS_PER_PLUGIN = 32`. Plugins wanting more
actions expose them as omnibox-first `[[ui.commands]]` / runtime `CommandSpec`s
with `0` default chords; users can bind any of them via config overrides (§5).

### 4.2 Trust-Ring Gating, Namespace Ownership & Cross-Plugin Ordering

1.  **Strict namespace ownership:** A plugin `<p>` `MUST NOT` declare
    `[[ui.shortcuts]]` targeting another plugin's `<q>.*` commands or shell base
    commands, nor reference another plugin's `plugin.<q>.*` context key in
    `when` (except read-only core context keys). Violations fail closed with
    `E_NAMESPACE_VIOLATION`.
2.  **Concentric trust-ring gating (`specs/blocks.md` §6.1,
    `clients/web/src/mvp_blocks.rs`):**
    -   **`Ring1a` / `Ring1b` (first-party compiled-in):** Full
        `[[ui.shortcuts]]` permitted (both global-scoped and view/pane-scoped)
        plus runtime `WidgetContext.attachContext` and
        `pluginHost.registerShortcuts`.
    -   **`Ring2` / `Ring3a` (external out-of-process / operator config-dir with
        effective
        `Capability::Widgets`):** Declarative `[[ui.shortcuts]]` permitted
        **only** when `when` logically entails the plugin's own page or block
        (i.e., `whenMayOverlap(when, "!(view.id in [<own_pages>] || pane.kind in
        [<own_blocks>])")` is `false`, rejecting `|| true` escapes). Unscoped
        global chords from non-first-party plugins are stripped at discovery
        with a warning (a user may still explicitly promote a third-party plugin
        command to a global chord in their own `config.toml`).
    -   **`Ring3b` / tainted:** All `[[ui.shortcuts]]` are stripped fail-closed
        (zero unsolicited keyboard hijacking from untrusted repo-local plugins).
3.  **Deterministic cross-plugin collision resolution (matching
    `specs/workbench.md` §7.5.3):**
    -   Enabled plugin bundles are sorted identically on server and client by:
        1.  `plugin == "workbench"` (`is_first_party() && name == "workbench"`),
        2.  first-party compiled-in (`is_first_party() == true`, i.e.,
            `is_builtin && !cmd_overridden`) before external `plugin_roots`
            (`false`),
        3.  ascending lexical `plugin` name, then manifest declaration order.
    -   **Uniform plugin-vs-plugin resolution:** Because every default shortcut
        (including `workbench.*` and `views.*`) is declared by its owning
        plugin, walking the sorted plugin order resolves all overlapping
        `(expanded_chord, when)` and prefix-shadow collisions (for shared preset
        and platform) in one pass. Default-unbound (`chord = ""`) entries never
        collide and stay retained. The first claimant wins; colliding later
        entries are dropped with `[impromptu-ui] warning: plugin '<loser>'
        [[ui.shortcuts]] chord '<c>' for '<cmd>' ignored (owned by '<winner>')`
        (`W_PLUGIN_COLLISION` cross-plugin, or `E_DUPLICATE_CHORD` /
        `E_PREFIX_SHADOW` intra-plugin).
4.  **Malformed manifest isolation vs. strict CI check:** Matching
    `specs/workbench.md` §7.5.4, runtime discovery isolates invalid
    `[[ui.shortcuts]]` entries to a `[impromptu-ui] warning:` without degrading
    sibling plugins or shell boot, while `check_g8_ui_manifests`
    (`packages/services/src/contracts/arch_gates.rs`, run via
    `imp inspect arch --check`) and `skills/create-package` offline validation
    fail CI immediately on any invalid declaration or first-party cross-plugin
    collision (keeping `imp pkg check --strict` passing with `0 LOC` in
    `core/` and `imp/`).

### 4.3 Runtime Registration, Context Keys & Wire Projection

-   **Wire projection (`GET /api/mvp/plugins` & inline `#imp-mvp-plugins`):**
    `MvpPluginBundle` (`clients/web/src/asset_pack.rs`) carries validated,
    trust-filtered, collision-resolved `shortcuts: Vec<MvpPluginShortcutDecl>`
    (camelCase on the wire, omitted when empty; `effectiveWhen` is emitted only
    when `OD-5(A)` narrows the declared `when`) and persists it inside
    `snap:mvp_plugins` for zero-RTT cold offline boot.
-   **Runtime command & context parity:**
    -   The scoped `pluginHost` passed to `registerWidgets(registry, host)` (and
        `WidgetContext`) exposes:
        -   `attachContext(el, values, { signal })` (namespaced to
            `plugin.<own_plugin>.*` plus `pane.kind` on the widget's pane
            element), and
        -   `registerShortcuts(bindings, { signal })` (optional runtime helper
            for dynamic widgets; enforces the exact same `<plugin>.` ownership,
            `layer: 'plugin'`, and `AbortSignal` teardown as
            `[[ui.shortcuts]]`).
    -   Plugins registering commands via `registerWidgets` set
        `[ui.omnibox] enabled = true` (or register via
        `WorkbenchPluginContribution.commands`, as `speech2text` does) so their
        commands project into `/` omnibox search alongside any shortcut.
    -   Workbench shell populates all standard context keys on the shared
        `KeyEngine`: `view.id`, `pane.kind`, `pane.zoomed`, `layout.tier`,
        `sync.offline`, and `agent.driving`.
    -   Disabling or unmounting a plugin aborts its `AbortController`, removing
        all of its commands, `[[ui.shortcuts]]`, runtime shortcuts, and attached
        context maps in a single synchronous tick.
-   **Unknown command diagnostic (enabled plugin):** If an enabled plugin's
    `[[ui.shortcuts]]` entry or user override references a `command` that is not
    currently registered in `dispatcher` (or declared in `[[ui.commands]]` /
    `[[ui.pages]]`), the binding stays dormant (never swallowing keys while
    unregistered) and emits a non-fatal `W_UNKNOWN_COMMAND` diagnostic in
    `key.inspectKey()` and Settings — never crashing startup or invalidating
    sibling shortcuts. (View-scoped commands registered lazily when a page
    mounts are recognized via manifest `[[ui.commands]]` / `[[ui.pages]]` or
    marked pending until mounted.)

--------------------------------------------------------------------------------

## 5. Plugin-Modular Sparse User Config Overrides (`config.toml`)

### 5.1 Config Topology & the `PLUGIN_POLICY_KEYS` Boundary (`OD-1`)

User shortcut overrides live sparsely in the single user `config.toml` (never
`~/.config/impromptu/ui/keymap.json` or `state_dir()/*.default.toml`), strictly
modularized by owner: **one global options section** (`[ui.shortcuts]`) plus
**one dedicated table per plugin** (`[ui.shortcuts.plugins.<name>]`, including
`workbench` and `views`, with no monolithic `[ui.shortcuts.base]` map) so
adding, disabling, uninstalling, or sharing a plugin's config never tangles with
unrelated plugins.

Audit of `HEAD` uncovered a concrete Rust boundary that determines the exact
parent TOML table path for per-plugin shortcut overrides:

-   In `core/src/plugin/manifest.rs` (`apply_group_layer` /
    `merge_scoped_plugin_config_stripping_enabled`), every key inside
    `[plugins.<name>]` **not** listed in `PLUGIN_POLICY_KEYS`
    (`core/src/plugin/lifecycle.rs`) is forwarded verbatim into plugin
    `HelloParams.config` / `ConfigReloadParams` and
    `resolve_named_plugin_group`.
-   First-party plugins (`WorkbenchConfig`, `Speech2TextConfig`, `TasksConfig`,
    `FlywheelConfig`, `Swarm`) and strict third-party out-of-process plugins
    enforce
    `#[serde(deny_unknown_fields)]` and JSON Schema
    `additionalProperties = false`. Placing a `shortcuts` sub-table directly
    under `[plugins.<name>]` without stripping it in `core/` would cause those
    plugins to reject their own config on load!

Therefore this spec defines **one identical inner override grammar and lifecycle
contract** with two clean placement options for owner sign-off in `OD-1`:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Option | TOML Paths | `core/` & `imp/` Delta | Trade-off |
|---|---|---|---|
| **`OD-1(A)` (Adopted)** | Options: `[ui.shortcuts]` (`preset`, `chord_timeout_ms`)<br>Per-plugin: `[ui.shortcuts.plugins.<name>]` (uniform for all plugins, including `workbench` and `views`) | **`0 LOC` in `core/` and `imp/`.** | Strictly plugin-modular (`[ui.shortcuts.plugins.workbench]`, `[ui.shortcuts.plugins.views]`, `[ui.shortcuts.plugins.tasks]`, ...), zero risk to `deny_unknown_fields` plugins or rollback binaries, keeps all UI shortcuts under `[ui.shortcuts.*]` (preserving `is_browser_only_ui_setting` fast path without restarting/reloading backend out-of-process plugin processes), and mounts each plugin's override field under `SettingOwner::plugin` in Settings. |
| **`OD-1(B)` (Not chosen)** | Options: `[ui.shortcuts]`<br>Per-plugin: `[plugins.<name>.shortcuts]` | **1-line owner-approved edit** adding `"shortcuts"` to `PLUGIN_POLICY_KEYS` (`core/src/plugin/lifecycle.rs`) + carving it out from `is_plugin_host_policy_key` (`packages/services/src/settings.rs`, keeping `shortcuts` preserved as a child section on parent-section reset in `settings_patch.rs`) + `is_browser_only_ui_setting` match on `plugins.*.shortcuts`. | Co-locates a plugin's shortcut overrides directly next to `[plugins.<name>]` settings in `config.toml`; requires explicit `IMPROMPTU_OWNER_APPROVED_CORE=1` sign-off and two-step rollback awareness (older binaries without `"shortcuts"` in `PLUGIN_POLICY_KEYS` would reject a `config.toml` containing `[plugins.<name>.shortcuts]`). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

Everything in §§5.2–5.5 below applies **identically** to both `OD-1(A)` and
`OD-1(B)`. Examples in §10 show `OD-1(A)` as the primary zero-`core/` form and
annotate the 1:1 `OD-1(B)` table header equivalent.

### 5.2 Override Grammar (Rebind, Unbind, Bind Unbound, Multi-Chord & `when`)

**Base section (`[ui.shortcuts]`):**

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Key | Type (Default) | Semantics |
|---|---|---|
| `preset` | `"minimal" \| "standard" \| "vim" \| "emacs"` (`"minimal"`) | Active base preset (rank 1). |
| `chord_timeout_ms` | `integer (100..=15000) \| "none"` (`1500`) | Multi-stroke prefix timeout (up to `10×` default, matching `setChordTimeoutMultiplier`); `"none"` satisfies WCAG 2.2.1 unlimited timing. |
| `single_key_prefixes` | `boolean` (`true`) | WCAG 2.1.4 one-switch toggle: `true` activates single-character chords only when bound by the active preset, plugin, or user; `false` disables all unmodified single-character and `Shift+<char>` chords globally. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**Per-plugin override tables (`[ui.shortcuts.plugins.<name>]`):**

Each entry maps a canonical `<command_id>` to one of four value shapes:

1.  **Rebind or bind a default-unbound (omnibox-only) command (single chord):**

    ```toml
    "tasks.cursor.next" = "n"
    "speech2text.toggle" = "Mod+Shift+d"   # binds an omnibox-only command
    "tasks.open" = "g t"                   # 1..=4 stroke chord sequence
    ```
2.  **Explicit unbind (command remains reachable via omnibox):**

    ```toml
    "workbench.omnibox.input" = ""  # restores native browser Print on Mod+p
    "tasks.search" = ""      # unbinds '/' on Tasks; omnibox '?' still works
    ```
3.  **Multi-binding (array of `1..=4` chords for one command):**

    ```toml
    "workbench.omnibox.focus" = ["Mod+Shift+p", "Mod+k Mod+k"]
    ```

    *(An empty array `[]` is normalized identically to `""` unbind.)*
4.  **Structured `when`-scoped / `args`-parameterized override (inline table or
    array of tables; see `OD-4`):**

    ```toml
    "tasks.tab.explore" = { chord = "Alt+2", when = "view.id == 'tasks'" }
    "workbench.view.tasks" = { chord = "g n", args = { tab = "global" } }
    ```

    Structured entries use `#[serde(deny_unknown_fields)]` with fields: `chord`
    (required `string`, `""` = scoped unbind), `when` (optional `WhenExpr`),
    `args` (optional bounded object), `platform` (optional
    `"all" | "mac" | "other"`).

**Scope inheritance & auto-safety guard:** When a plain string or string-array
override replaces a command whose lower-layer default(s) share one `when` (and
`args`), the override inherits that `when` (and `args`) so
`"tasks.cursor.next" = "n"` stays scoped to Tasks rather than leaking globally;
use a structured table (`when = ""` or an explicit predicate) to widen or narrow
scope. Every bare or `Shift+<char>` user chord automatically intersects with
`!focus.editable && !focus.capture && !overlay.open` (plus
`!focus.activatable && !focus.composite` for `Space`/`Enter` and multi-stroke
bare leaders per `OD-5`).

**Sparse-write invariant:** Setting a command's override back to its exact
effective lower-layer default (`base` or `plugin`) automatically prunes the key
from user `config.toml` via `patch_user_config_toml`, removing empty ancestor
tables when no comments remain (`specs/workbench.md` §3.3).

### 5.3 Namespace & Ownership Isolation

-   **Uniform per-plugin table (`[ui.shortcuts.plugins.<name>]`):** Every key
    `MUST` match `<name>.*` (or `<name_snake>.*`), and any `plugin.*` context
    key in `when` `MUST` match `plugin.<name>.*` (or `plugin.<name_snake>.*`).
    Putting `"models.refresh"` or `"workbench.feedback.open"` inside `tasks`'s
    shortcuts table fails closed with `E_NAMESPACE_VIOLATION` (`400
    E_SETTING_INVALID` with `diagnostics[].detailCode` and `shortcut` on `PATCH
    /api/settings`).
-   **No monolithic base table:** Shell shortcuts live in
    `[ui.shortcuts.plugins.workbench]` (`workbench.*`), and navigation view-slot
    shortcuts live in `[ui.shortcuts.plugins.views]` (`views.switch_slot`,
    `views.switch_slot_1..10`). Legacy unprefixed keys in
    `[ui.shortcuts.{bindings,custom}]` are handled strictly by the §9
    compatibility and migration shim.
-   **Settings schema ownership (`SettingOwner`):** Global `[ui.shortcuts]`
    options and the host-guarded `ui.shortcuts.plugins` container section carry
    `SettingOwner::core(...)` (blocking third-party `x-section` hijacking). Each
    discovered plugin's `ui.shortcuts.plugins.<name>` `record_map` field carries
    `SettingOwner::plugin(name, ...)` so provenance, per-plugin reset, and
    enable/disable lifecycle track the plugin 1:1. Disabled and uninstalled
    tables are surfaced secret-scrubbed in `inactiveShortcutOverrides` (and
    uninstalled tables also appear in `unmodeledSections`, permitting `unset`
    cleanup while keeping `set` fail-closed with `E_SETTING_UNKNOWN`).

### 5.4 Plugin Lifecycle Modularity (Add, Disable, Uninstall, Re-Enable)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Plugin Lifecycle Event | Runtime `KeyEngine` & Omnibox | User `config.toml` | Settings UI & Diagnostics |
|---|---|---|---|
| **Plugin `foo` enabled** | `foo`'s `[[ui.shortcuts]]` register in layer `plugin`; user `foo` overrides register in layer `user`; `foo.*` commands appear in omnibox with live `<imp-kbd>` hints. | Sparse overrides active; only non-default entries written. | Shown in `Keyboard Shortcuts` under **Foo** and linked from `Plugins → Foo`. |
| **Plugin `foo` disabled** (`[plugins.foo].enabled = false` or `foo` in `[plugins].disabled`) | `foo`'s `AbortController` aborts immediately: `0` `foo.*` chords active, `0` `foo.*` commands in omnibox, freed chords immediately available to other bindings. | **Preserved untouched** (byte-for-byte, including comments) on all unrelated `PATCH /api/settings` writes. | Surfaced read-only under collapsed **Inactive plugin overrides (`foo` — disabled)** with a `W_PLUGIN_INACTIVE` badge and optional explicit `[Clear unused]` action; `0` startup or patch errors. |
| **Plugin `foo` uninstalled** (removed from `plugin_roots`) | Same as disabled: `0` `foo.*` chords or commands active. | **Preserved untouched** (tracked via `unmodeledSections` / inactive shortcut registry); never blocks startup or unrelated Settings edits. | Surfaced under **Inactive plugin overrides (`foo` — not installed)** with `[Clear unused]`. |
| **Plugin `foo` re-enabled / re-installed** | `foo`'s `[[ui.shortcuts]]` and preserved user overrides re-compile automatically in `< 50 ms` on reload / `config.updated` SSE. | Zero user re-configuration needed. | Moves back to active **Foo** group; re-runs conflict check against current enabled plugins. |
| **Enabled plugin `foo` has unknown `foo.old_cmd` in user config** | Other valid `foo.*` and sibling shortcuts stay 100% functional; `foo.old_cmd` binding is inert. | Preserved until user edits or clicks `[Remove]`. | Non-fatal `W_UNKNOWN_COMMAND` inline warning on that row and in `key.inspectKey()`. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 5.5 Complete Conflict & Diagnostic Matrix

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Code | Severity | Trigger | `PATCH /api/settings` | Hand-Edited `config.toml` / Discovery |
|---|---|---|---|---|
| `E_INVALID_CHORD` | Error | Unparseable chord, duplicate modifier, or `> 4` strokes. | `400 E_SETTING_INVALID`, `0` writes. | Skip offending binding, emit diagnostic banner; other bindings stay active. |
| `E_INVALID_WHEN` | Error | Malformed `WhenExpr`, unknown `ContextKey`, or depth `> 32`. | `400 E_SETTING_INVALID`, `0` writes. | Skip offending binding, emit diagnostic banner. |
| `E_SACRED_SHORTCUT` | Error | Stroke-1 matches platform `SACRED_RAW` or unguarded editable `UNDO_KEYS`. | `400 E_SETTING_INVALID`, `0` writes (names platform & chord). | Reject binding in all layers (`base`, `plugin`, `user`). |
| `E_BARE_ONE_WAY` | Error | Bare single-stroke chord (unmodified or `Shift+<char>`) bound to a `door: 'one-way'` command. | `400 E_SETTING_INVALID`, `0` writes (suggests adding `Mod+` or 2-stroke chord). | Reject binding at compile & dispatch time (`clients/web/core/key.ts`). |
| `E_NAMESPACE_VIOLATION` | Error | Command ID outside owning plugin's `<plugin>.*` / `<plugin_snake>.*`, or `when` referencing another plugin's `plugin.<other>.*` context key. | `400 E_SETTING_INVALID`, `0` writes. | Ignore offending entry with loud diagnostic; never mutates sibling plugin. |
| `E_DUPLICATE_CHORD` | Error | Two **same-layer** active user bindings (within base, within one plugin, or across two enabled plugins' user tables) claim the same expanded chord with overlapping `WhenExpr`. | `400 E_SETTING_INVALID`, `0` writes (identifies both command IDs & conflicting scope, offers swap/rebind in UI). | Deterministic winner (`base` > lexical plugin name > key order); loser skipped with Settings error banner. |
| `E_PREFIX_SHADOW` | Error | One active binding's chord is a strict prefix of another unmuted active binding's chord in an overlapping `WhenExpr` (e.g., `Mod+k` leaf vs. `Mod+k Mod+s` sequence). | `400 E_SETTING_INVALID`, `0` writes (names conflicting chords; UI offers atomic unbind of conflicting bindings or narrowing `when`). | Matching `clients/web/core/key.ts` `compile()`, never silently drops a whole leader subtree: skips the later/unmuted shadowing entry (`base` > lexical plugin name > key order within `user`) with a Settings error banner and one-click `[Unbind conflicting]`. |
| `W_USER_SHADOWED_DEFAULT` | Info / Warn | User binding shadows a lower-layer `base` or `plugin` default for a different command in an overlapping `when` scope (`OD-3`). | Allowed (`200 OK`); response includes `warnings[]` noting which default was displaced (still reachable in omnibox). | Active user binding wins; displaced default shown as `shadowedBy` in `inspectKey()` & Settings. |
| `W_BASE_SHADOWED_BY_PLUGIN` | Warn | Plugin `[[ui.shortcuts]]` collides with or prefix-shadows an active `base` binding. | N/A (manifest time). | Base wins; plugin binding dropped with `[impromptu-ui] warning:`; command stays in omnibox. |
| `W_PLUGIN_COLLISION` | Warn | Two enabled plugins' `[[ui.shortcuts]]` collide or prefix-shadow. | N/A (manifest time). | §4.2 deterministic order wins (`workbench` > 1P > lexical > decl order); loser dropped with warning. |
| `W_UNKNOWN_COMMAND` | Warn | Enabled plugin or user override names an unregistered command ID. | Allowed with `warnings[]` (or warned in `validateOnly`). | Binding kept dormant; non-fatal inline warning in Settings. |
| `W_PLUGIN_INACTIVE` | Info | User override table exists for a disabled or uninstalled plugin. | Preserved untouched (`0` errors on unrelated patches). | Rendered under collapsed inactive overrides disclosure. |
| `W_LEGACY_KEY` | Info | Legacy flat `[ui.shortcuts]` field or `custom` map detected on read (§9). | Auto-migrated on next shortcut save. | Mapped in memory on read; surfaced with one-click cleanup banner. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**Atomic chord swap:** Because `PATCH /api/settings` applies `1..=64` ops
atomically and validates the post-patch merged state
(`validate_merged_settings`), swapping two chords (e.g. `omnibox.focus` ↔
`workbench.omnibox.focus`, or moving a chord from plugin `a` to plugin `b`)
succeeds in a single `PATCH` with `0` false `E_DUPLICATE_CHORD` errors.

--------------------------------------------------------------------------------

## 6. Input Safety, Platform, International Layouts, WCAG & Modality

1.  **Unconditional input-safety suppression:**
    -   *Editable controls (`focus.editable`):* `<input>` (text-like),
        `<textarea>`, `<select>`, `[contenteditable]`, `[data-focus-editable]`,
        `role="textbox"|"searchbox"|"spinbutton"` suppress all unmodified
        single-key and `Shift+<char>` chords and pass native `Mod+{z,Shift+z}` /
        `Ctrl+y` undo/redo straight through.
    -   *IME & dead keys:* Ignored while `ev.isComposing || ev.keyCode === 229
        || ev.key === 'Process' || ev.key === 'Unidentified' || ev.key ===
        'Dead'`, plus `50 ms` post-`compositionend` suppression on committing
        `Enter` / `Escape` (`clients/web/core/key.ts`).
    -   *`AltGraph` / Windows `Ctrl+Alt`:* Suppressed cleanly so European
        layouts (`@`, `{`, `}`, `€`, `~`) never misfire `Alt+` or `Ctrl+Alt+`
        chords.
    -   *Capture & typeahead (`focus.capture`):* Active `attachRovingFocus` 500
        ms typeahead, `[data-focus-capture]` (including active canvas
        annotators, terminals, and the Settings press-to-record chord input),
        and `[role="application"]` suppress all bare/`Shift+<char>` and
        `!focus.capture`-guarded chords (the press-to-record control also stops
        propagation so unguarded `Mod+` globals do not fire; §7).
    -   *Modal & overlay isolation (`overlay.open`, `inert`):* Modal dialogs and
        `<imp-confirm-gate>` mark lower DOM layers `inert` (`clients/web/core/focus.ts`);
        global chords targeting inert controls (such as `Mod+p` focusing an
        inert docked omnibox behind a modal) `MUST` no-op and keep focus trapped
        inside the modal.
2.  **Platform `Mod` & international layouts:**
    -   `Mod` expands to `Meta` (`⌘`) on macOS/iOS/iPadOS
        (`detectPlatform() === 'mac'`) and `Ctrl` on Linux/Windows/ChromeOS
        (`'other'`). Explicit `Ctrl` means physical Control on all platforms
        (preserving macOS `Ctrl+p`/`Ctrl+n`/`Ctrl+a`/`Ctrl+e` Emacs readline
        bindings in text inputs!).
    -   Logical `ev.key` matching (with `SPUNCT` shifted-punctuation
        deduplication so `?` and `+` match identically without double-counting
        `Shift`) works across QWERTY, Dvorak, Colemak, AZERTY, QWERTZ, and JIS;
        macOS `Alt+<letter>` falls back through
        `navigator.keyboard.getLayoutMap()` or `ev.code`.
3.  **Accessibility (WCAG 2.2 AA):**
    -   *WCAG 2.1.4 (Character Key Shortcuts):* Setting
        `[ui.shortcuts].single_key_prefixes = false` disables every unmodified
        single-character and `Shift+<char>` shortcut globally in one switch
        while keeping `Mod+` chords, WAI-ARIA component keys, and the omnibox
        100% functional.
    -   *WCAG 2.2.1 (Timing Adjustable):*
        `[ui.shortcuts].chord_timeout_ms = "none"` disables prefix/hydra
        auto-cancel so motor-impaired users have unlimited time between strokes
        (cancelable anytime via `Escape`).
    -   *WCAG 2.1.2 (No Keyboard Trap):* `Escape` and `F6`/`Shift+F6` always
        escape overlays and sandboxed `<imp-frame>` widgets.
    -   *WCAG 2.4.11 (Focus Not Obscured):* `<imp-popover chordSource>`
        positions inside `safeWorkRect` and flips away if it would overlap
        `document.activeElement`, announcing continuations via
        `announce(..., 'polite')`.
4.  **Touch / coarse-pointer modality & hardware keyboards (iPad / PWA):**
    -   Coarse-pointer touch layouts hide decorative `<imp-kbd>` chrome
        (tooltips, omnibox option chords, feedback footer badges, page-search
        apply badges) under `@media (pointer: coarse)` / `(max-width: 768px)` so
        touch screens stay uncluttered and hit targets remain `>= 44×44 px`.
    -   `KeyEngine` itself `MUST` remain mounted and active on mobile/tablet
        viewports so an attached hardware keyboard (iPadOS Magic Keyboard,
        Android Bluetooth keyboard, Chromebook/Surface tablet) executes every
        base, plugin, and user shortcut identically to desktop.
    -   Once a session observes a trusted non-IME hardware `keydown` with a
        modifier or navigation key (`Meta`, `Ctrl`, `Alt`, `F6`, `Tab`), the
        shell `MAY` set `data-input-modality="keyboard"` on `:root` to
        progressively reveal `<imp-kbd>` hints even on coarse-pointer tablets,
        clearing back to touch on `pointerdown` (`pointerType === 'touch'`).

--------------------------------------------------------------------------------

## 7. Live Hot-Reload, Settings UI, Reflection & Offline Behavior

1.  **Server-to-browser live hot-reload (`< 50 ms`):**
    -   Shortcut edits through `PATCH /api/settings` take the
        `is_browser_only_ui_setting` fast path (`clients/web/src/api_settings.rs`),
        atomically patching `config.toml` via `toml_edit`, validating all
        cross-table chord collisions (`validate_merged_settings`), and emitting
        `config.updated` over SSE without restarting plugins or reloading the
        page.
    -   Open tabs receive `config.updated`, fetch fresh `SettingsSnapshot`, and
        call `applyShortcutOverrides(...)` to rebuild the `KeyEngine` binding
        table in one frame (`0` reload, `0` lost drafts).
    -   Under `--hot-reload` (`clients/web/src/hot_reload.rs`), hand-edits to
        `config.toml` or any plugin's `plugin.toml` (`[[ui.shortcuts]]`)
        re-validate fail-safe (preserving last-known-good on syntax error and
        emitting `hot_reload.error`) and push updated manifests/settings to
        connected clients.
    -   Toggling a plugin off/on in Settings emits `config.updated` +
        `plugin_status`, immediately unloading or re-attaching that plugin's
        `[[ui.shortcuts]]` and user overrides.
2.  **Live hint reflection:**
    -   `<imp-omnibox>` reads `host.keyEngine.chordsFor(commandId)` when
        rendering `/` and `?` rows and displays the active chord in `<imp-kbd>`,
        dropping the current `it.chords` fallback in `clients/web/components/omnibox.ts`
        whenever `host.keyEngine` is attached so unbinding to `""` hides the
        hint immediately.
    -   `<imp-menu>` reads `keys.chordsFor(item.command)` and sets both visual
        chord text and `aria-keyshortcuts`.
    -   Topbar/bottombar tooltips (`feedbackChordLabel`, etc.) reactively read
        from a shared `keyVersion` signal bumped on every
        `applyShortcutOverrides` call.
    -   `<imp-popover chordSource={keyEngine}>` mounts once at shell boot (zero
        visible DOM when idle, `220 ms` delay on stroke 1, `0 ms` on hydras /
        stroke `>= 2` / `?`).
    -   `key.show_help` opens a searchable `<imp-dialog>` grouped by `Base` +
        each enabled plugin, highlighting modified overrides, shadowed defaults,
        and active conflicts, with a direct link to edit in Settings.
3.  **Settings UI ergonomics (`packages/workbench/ui/settings.ts`):**
    -   Replaces raw `record_map` key/value typing for shortcuts with a
        dedicated **Keyboard Shortcuts** panel grouped by owning plugin
        (`Workbench`, `Views`, and every enabled plugin declaring
        `[[ui.shortcuts]]`, plus a collapsed **Inactive plugin overrides**
        disclosure), and surfaces a compact jump link/count inside each plugin's
        own Settings section.
    -   **Press-to-record chord control:** Focusing the recorder sets
        `data-focus-capture="true"` and consumes captured `keydown` events
        (`preventDefault()` + `stopPropagation()`, so even unguarded `Mod+`
        globals do not fire) into `eventToStroke` (supporting `1..=4` strokes,
        `Backspace` to clear, `Enter` to confirm, `Escape` to cancel); runs
        `PATCH /api/settings` with `validateOnly: true` for instant inline
        conflict diagnostics (`E_SACRED_SHORTCUT`, `E_DUPLICATE_CHORD`,
        `E_PREFIX_SHADOW`, `E_BARE_ONE_WAY`) and offers a one-click atomic
        `[Swap]` action when colliding with another user or plugin binding.
    -   Every row exposes `[Reset]` (prunes back to default) and `[Unbind]`
        (writes `""`, explicitly noting `"Still available via Omnibox /"`).
4.  **Offline behavior (`specs/offline.md` §6.1):**
    -   On cold offline boot, `snap:mvp_plugins` hydrates enabled plugins'
        `[[ui.shortcuts]]` and `snap:settings` hydrates user overrides so every
        offline-capable shortcut and omnibox command works identically offline.
    -   Mutating shortcuts (`PATCH /api/settings`) is disabled while offline
        (`"Unavailable offline"` / `E_OFFLINE_ONE_WAY`).
    -   Invoking a `door: 'one-way'` command via a keyboard chord while offline
        fails closed in `clients/web/core/dispatch.ts` with `E_OFFLINE_ONE_WAY` and a
        calm toast.

--------------------------------------------------------------------------------

## 8. Architecture Boundaries, Bridges & CLI/TUI Decoupling

1.  **Protected roots & crate DAG:**
    -   `core/` and `imp/` stay at **`0 LOC`** under `OD-1(A)` (or strictly the
        1-line `PLUGIN_POLICY_KEYS` constant under `OD-1(B)` with explicit owner
        approval).
    -   Canonical chord & `WhenExpr` validation logic lives once in a pure
        module (`packages/services/src/shortcuts.rs`, new in `K1`) reused by
        `clients/web/src/` and `check_g8_ui_manifests` (invoked by
        `imp inspect arch --check`, with `0 LOC` in `imp/`), paired with a
        shared JSON golden fixture verifying 100% parity with `clients/web/core/key.ts`.
    -   `packages/<p>/ui/*` imports only `@imp/theme`, `@imp/core`,
        `@imp/components`, and `./*` — zero sibling plugin imports.
2.  **Out-of-process / sandboxed `<imp-frame>` bridge
    (`clients/web/src/frame.rs`,
    `clients/web/components/frame.ts`, `clients/web/core/transports/frame.ts`):**
    -   Retire the mismatched `imp-frame-key` listener in `shell.ts`; handle
        `<imp-frame>`'s canonical `imp-frame-chord` event in one place at the
        Workbench shell root (removing duplicated per-plugin `onFrameChord`
        forwarding in `packages/swarm/ui/{feed,thread,message_body}.ts`).
    -   Pass the resolved platform (`mac` | `other`) and active host escape
        chords (`workbench.omnibox.input`, `workbench.omnibox.focus`,
        `workbench.feedback.open`, `workbench.view.settings`,
        `workbench.shortcuts.help`, active single-stroke slot chords, `F6`,
        `Shift+F6`, `Escape`) in `host.init` (with live `host.chords` updates
        and host-side allowlist checks) so both `clients/web/src/frame.rs` and
        `clients/web/components/frame.ts` check platform-accurate modifiers (fixing macOS
        `Ctrl+Shift+{p,f}` and preventing macOS `Ctrl+p` interception) and
        forward user-remapped escape chords over nonce-verified
        `frame.escape_focus`.
    -   Sandboxed frames (`Ring2`/`Ring3a`) may handle component-local keys
        inside their own iframe and invoke declared `[[ui.shortcuts]]` scoped to
        their own `view.id` / `pane.kind`, but `MUST NOT` inject global host
        chords or bypass `frame.confirm` prohibition.
3.  **Native mobile companion bridge (`specs/mobile-native.md` §4.4
    `PlatformAdapter` / `imp-host-v1`):**
    -   Hardware keyboard input inside iOS `WKWebView` and Android `WebView`
        delivers standard DOM `KeyboardEvent`s directly into `clients/web/core/key.ts`
        with **zero** new `ImpHost` RPCs required.
    -   If a future native release adds iPadOS hold-`⌘` `UIKeyCommand` HUD
        integration, it `SHOULD` consume a read-only projection of the same
        resolved shortcut table from the web shell (`PlatformAdapter` optional
        capability) — never duplicating shortcut definitions in Swift/Kotlin.
4.  **CLI / TUI (`imp` REPL) decoupling:**
    -   `imp/src/repl/{editor,tty}.rs` owns terminal line editing
        (`Keymap::{Emacs, Vi}`, `/keymap` toggle) over raw TTY escape sequences.
    -   CLI/TUI keymaps are **explicitly decoupled** from Workbench browser
        shortcuts (zero shared runtime state, zero edits to `imp/`). Any future
        declarative CLI keybinding configuration belongs in a separate `[repl]`
        section rather than conflating TTY escape sequences with DOM chords.

--------------------------------------------------------------------------------

## 9. Legacy `[ui.shortcuts]` Subtraction & One-Shot Migration

`clients/web/src/shortcuts.rs` currently carries 9 legacy tmux/multi-window flat fields
and two overlapping maps (`bindings` and `custom`), plus
`[ui.commands.<id>].shortcut`. To leave the system simpler and smaller
(`subtract-before-you-add`):

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Legacy Key at `HEAD` | Disposition | Migration Behavior |
|---|---|---|
| `toggle_omni` / `focus_omni` | **Migrate & delete** | On read (if explicitly customized in user `config.toml` and not already in `[ui.shortcuts.plugins.workbench]`), map to `[ui.shortcuts.plugins.workbench]."workbench.omnibox.focus"` with `W_LEGACY_KEY`. |
| `toggle_feedback` / `open_feedback` | **Migrate & delete** | Map to `[ui.shortcuts.plugins.workbench]."workbench.feedback.open"` with `W_LEGACY_KEY`. |
| `open_settings` | **Migrate & delete** | If explicitly customized by user (non-default), map to `[ui.shortcuts.plugins.workbench]."workbench.view.settings"` with `W_LEGACY_KEY`; untouched default is dropped cleanly. |
| `refresh` | **Migrate & delete** | If explicitly customized by user to a non-default, non-sacred chord, map to `[ui.shortcuts.plugins.workbench]."workbench.refresh"` with `W_LEGACY_KEY`; untouched `Mod+Shift+r` default (sacred) is dropped cleanly. |
| `toggle_aux`, `focus_tmux_cmd`, `next_window`, `prev_window`, `dismiss` | **Delete** | Retired legacy tmux/multi-window defaults (never bound in v2 Workbench); ignored with `W_LEGACY_KEY` if explicitly present in old user `config.toml` and stripped on migration. |
| `[ui.shortcuts.bindings]` & `[ui.shortcuts.custom]` | **Migrate & delete** | Entries partitioned by owning plugin: `layout.switch_view` / `layout.switch_view_<N>` ↔ `[ui.shortcuts.plugins.views]."views.switch_slot[_<N>]"`, `omnibox.focus` ↔ `[ui.shortcuts.plugins.workbench]."workbench.omnibox.input"`, `ui.open_settings` → `workbench.view.settings`, `ui.report_issue` → `workbench.feedback.open`, `key.show_help` ↔ `workbench.shortcuts.help`, other legacy shell namespaces (`omnibox`, `ui`, `focus`, `layout`, `key`, `theme`, `agent`, `list`) → `workbench.<cmd>`, `workbench.*` ↔ `workbench`, and `<plugin>.*` ↔ `[ui.shortcuts.plugins.<plugin>]`; `bindings` wins over `custom` if both exist for the same ID. |
| `[ui.commands.<id>].shortcut` | **Deprecate & subtract** | Warn `W_LEGACY_KEY`; fold into the matching `[ui.shortcuts.plugins.<plugin>]` table if non-colliding, then remove from `clients/web/src/shortcuts.rs` once legacy callers finish migrating. (`CommandDescriptor.shortcut` in `core/src/plugin/protocol.rs` stays untouched for `0 LOC` in `core/`; `clients/web/src/plugins.rs` treats `[[ui.shortcuts]]` as canonical.) |
| `~/.config/impromptu/ui/keymap.json` (prose in `clients/web/SPEC.md`) | **Delete doc reference** | Zero code ever implemented it; `config.toml` is the sole user config file. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**One-shot migration contract (non-destructive on read):**

-   Reading `config.toml` **never** mutates disk silently. Legacy keys are
    mapped in memory for one release cycle and surfaced via a calm
    `W_LEGACY_KEY` notice in Settings
    (`"Legacy shortcut keys detected — Migrate now"`).
-   The next shortcut save via `PATCH /api/settings` (or clicking `[Migrate]`,
    which submits a single atomic `PATCH /api/settings` with `0 LOC` in `imp/`)
    atomically rewrites only the affected shortcut tables via `toml_edit` into
    canonical sparse form while preserving all surrounding comments and
    unrelated config sections.
-   After one deprecation cycle, delete the legacy reader shim and the dead
    `SHORTCUT_SCHEMA_KEYS` array completely.

--------------------------------------------------------------------------------

## 10. Concrete TOML Examples

### 10.1 Built-In Base Layer (Conceptual)

```toml
# Effective default `minimal` base layer (shipped in clients/web/core/key.ts and
# packages/workbench; never written to user config.toml).
# Switch presets via [ui.shortcuts].preset = "standard" | "vim" | "emacs".
[ui.shortcuts]
preset = "minimal"
chord_timeout_ms = 1500
single_key_prefixes = true

[ui.shortcuts.plugins.workbench]
"workbench.omnibox.input" = "Mod+p"         # plain focus; "" restores Print
"workbench.omnibox.focus" = "Mod+Shift+p"   # '?' browse / select-all
"workbench.feedback.open" = "Mod+Shift+f"   # masked screenshot & Feedback
"workbench.agent.stop_driving" = { chord = "Mod+.", when = "agent.driving" }
"workbench.focus.cycle_region" = [
  { chord = "F6", args = { dir = 1 } },
  { chord = "Shift+F6", args = { dir = -1 } },
]

[ui.shortcuts.plugins.views]
"views.switch_slot_1" = "Mod+1"             # .. views.switch_slot_9 = "Mod+9"
"views.switch_slot_10" = ""                 # unbound; keeps Mod+0 zoom reset
```

### 10.2 First-Party Plugin (`packages/tasks/plugin.toml`)

```toml
# Omnibox-first commands (reachable via '/' even with zero default chords):
[[ui.commands]]
id = "tasks.open"
title = "Tasks"
description = "Open the Tasks board and decision queue."
door = "read"
target = "?view=tasks"
aliases = ["tasks", "/tasks"]

[[ui.commands]]
id = "tasks.attention"
title = "Tasks: Needs You"
description = "Open Tasks on the Pipeline tab filtered to Needs You."
door = "read"
target = "?view=tasks&tab=pipeline&filter=needs_you"
aliases = ["attention", "/attention"]

# Compact view-scoped default shortcuts (automatically guarded by
# !focus.editable && !focus.capture && !overlay.open for bare keys;
# pane.kind keeps j/k// disjoint from the vim preset's LIST guard):
[[ui.shortcuts]]
command = "tasks.tab.pipeline"
chord = "1"
when = "view.id == 'tasks'"
title = "Pipeline tab"

[[ui.shortcuts]]
command = "tasks.tab.explore"
chord = "2"
when = "view.id == 'tasks'"
title = "Explore tab"

[[ui.shortcuts]]
command = "tasks.cursor.next"
chord = "j"
when = "view.id == 'tasks' && pane.kind == 'tasks.board'"
title = "Next task"

[[ui.shortcuts]]
command = "tasks.cursor.prev"
chord = "k"
when = "view.id == 'tasks' && pane.kind == 'tasks.board'"
title = "Previous task"

[[ui.shortcuts]]
command = "tasks.search"
chord = "/"
when = "view.id == 'tasks' && pane.kind == 'tasks.board'"
title = "Search tasks"
```

### 10.3 Third-Party / Out-of-Process Plugin (`notes/plugin.toml`, `Ring2`)

```toml
name = "notes"
version = "0.1.0"
rpc_version = 1

[capabilities]
allow = ["widgets"]

[ui]
[ui.omnibox]
enabled = true

[[ui.pages]]
id = "notes"
title = "Notes"
icon = "file-text"
mode = "frame"
frame_entry = "ui/dist/page.js"
slash = "notes"

# Omnibox-only command (no default chord; user may bind one in config.toml):
[[ui.commands]]
id = "notes.export_markdown"
title = "Notes: Export Markdown"
description = "Export active note as Markdown."
door = "read"
aliases = ["export note"]

# Ring2 plugin shortcuts MUST scope `when` to the plugin's own page or block:
[[ui.shortcuts]]
command = "notes.new"
chord = "n"
when = "view.id == 'notes'"
title = "New note"

[[ui.shortcuts]]
command = "notes.pin"
chord = "Mod+Shift+k"
when = "view.id == 'notes'"
title = "Pin active note"
```

### 10.4 Sparse User `config.toml` (Modular Base + Per-Plugin Overrides)

```toml
# User ~/.config/impromptu/config.toml — only non-default overrides are stored.
# Shown using OD-1(A) paths (`[ui.shortcuts.plugins.<name>]`).
# Under OD-1(B), swap `[ui.shortcuts.plugins.<name>]` for
# `[plugins.<name>.shortcuts]`; inner keys, shapes, and lifecycle are identical.

[ui.shortcuts]
# preset = "minimal" omitted because it equals the default.
chord_timeout_ms = 2000

[ui.shortcuts.plugins.workbench]
# Restore native Print on Mod+p (omnibox stays reachable via Mod+Shift+p):
"workbench.omnibox.input" = ""
# Multi-binding for omnibox browse (Firefox private-window friendly):
"workbench.omnibox.focus" = ["Mod+Shift+p", "Mod+k Mod+k"]
# Rebind or unbind default workbench commands without opting into `standard`:
"workbench.view.settings" = "Alt+,"
"workbench.shortcuts.help" = "?"

[ui.shortcuts.plugins.tasks]
# Rebind Tasks defaults (inheriting view/pane `when`) & add a 2-stroke jump:
"tasks.cursor.next" = "n"
"tasks.cursor.prev" = "p"
"tasks.search" = ""          # unbind '/'; omnibox '?' still searches Tasks
"tasks.open" = "g t"         # promote omnibox-only command to a chord
"tasks.tab.explore" = { chord = "Alt+2", when = "view.id == 'tasks'" }

[ui.shortcuts.plugins.speech2text]
# Promote omnibox-only dictation toggle to a direct chord:
"speech2text.toggle" = "Mod+Shift+d"

[plugins.notes]
enabled = false

[ui.shortcuts.plugins.notes]
# Preserved inert while `notes` is disabled (0 errors); re-applies on enable:
"notes.export_markdown" = "Mod+Shift+e"
```

### 10.5 Migration From Legacy `[ui.shortcuts]`

```toml
# BEFORE (legacy HEAD config.toml):
[ui.shortcuts]
preset = "minimal"
toggle_omni = "Mod+Shift+o"
toggle_aux = "Mod+Shift+a"
open_settings = "Alt+s"
[ui.shortcuts.bindings]
"tasks.open" = "g t"
"workbench.feedback.open" = ""
[ui.shortcuts.custom]
"tasks.open" = "Alt+t"                   # shadowed by bindings above
"models.refresh" = "Mod+Shift+u"
```

```toml
# AFTER (canonical sparse config.toml after one-shot migration;
# preset = "minimal" and retired toggle_aux are pruned):
[ui.shortcuts.plugins.workbench]
"workbench.omnibox.focus" = "Mod+Shift+o"
"workbench.view.settings" = "Alt+s"
"workbench.feedback.open" = ""

[ui.shortcuts.plugins.models]
"models.refresh" = "Mod+Shift+u"

[ui.shortcuts.plugins.tasks]
"tasks.open" = "g t"
```

--------------------------------------------------------------------------------

## 11. Sequenced Implementation Plan (`K1`–`K6`) & New-Surface Checklist

Substrate slices (`K1`–`K3`) land first; progressive keyboard-complete surface
coverage (`K4`–`K5`) and shift-left structural gates (`K6`) follow cleanly with
disjoint file slices:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Slice | Single-Concern Scope | Mandatory Verification Oracle |
|---|---|---|
| **`K1`** | **Shared Pure Shortcut Validator, `[[ui.shortcuts]]` Discovery, G8 & Settings Schema (`packages/services/`, `clients/web/src/`):** Pure chord + `WhenExpr` + namespace validator (`packages/services/src/shortcuts.rs` + `shortcuts/{manifest,overrides}.rs`) with shared Rust/TS golden parity fixture (`packages/services/tests/shortcuts_golden.json`, `clients/web/tests/shortcuts_parity.test.ts`) and G8 manifest validation (`check_g8_ui_manifests`); parse/validate/trust-filter/collision-resolve `[[ui.shortcuts]]` in `clients/web/src/mvp_shortcuts.rs` + `clients/web/src/asset_pack.rs` (`GET /api/mvp/plugins` & `#imp-mvp-plugins`); register `[ui.shortcuts]` (`preset`, `chord_timeout_ms`) and uniform per-plugin `[ui.shortcuts.plugins.<plugin>]` override tables in `SettingsCatalog` (`SettingOwner::plugin`, `is_browser_only_ui_setting`), inert disabled/uninstalled preservation, and §9 lossless legacy read/patch compatibility + `legacy_shortcut_migration_ops`. | Rust unit + integration tests: valid/invalid chords & `WhenExpr`, `E_SACRED_SHORTCUT`/`E_BARE_ONE_WAY`/`E_NAMESPACE_VIOLATION`/`E_DUPLICATE_CHORD`/`E_PREFIX_SHADOW`, deterministic `workbench` > 1P > lexical collision order, `Ring2`/`Ring3b` trust gating, disabled/uninstalled plugin inert preservation, atomic swap `PATCH /api/settings`, legacy migration round-trip, and `0` regression on `settings_api_test.rs`. |
| **`K2`** | **Unified Shell Keymap Engine, Omnibox Context Handoff, Which-Key HUD & Frame Bridge (`clients/web/core/`, `clients/web/components/omnibox.ts`, `packages/workbench/ui/`, `clients/web/src/frame.rs`):** Wire 3-layer resolver (`base` < `plugin` < `user`) into `packages/workbench/ui/shell.ts` with `lastFocusedTarget` responder-chain handoff for omnibox listing/dispatch & focus return (§3.4); mount `<imp-popover chordSource={keyEngine}>` HUD; implement `key.show_help` dialog; populate `pane.kind`/`pane.zoomed`/`layout.tier`/`sync.offline`/`agent.driving` context keys and wire `standard`/`vim`/`emacs` base commands; unify `<imp-frame>` `imp-frame-chord` (delete `imp-frame-key` drift) and platform-gate `clients/web/src/frame.rs`; keep offline `snap:mvp_plugins` + `snap:settings` parity. | Unit + CDP tests: 3-layer precedence (`user` overrides `base` & `plugin`; `plugin` adds without shadowing `base`), `""` unbind preserving omnibox reachability, omnibox pane-scoped command dispatch + focus restore, which-key HUD `220 ms` / `0 ms` non-focus-stealing appearance, `key.show_help` live updates, platform-safe `<imp-frame>` chord forwarding (macOS `Ctrl+p` unblocked), WCAG 2.1.4/2.2.1 toggles, and `invariants*.test.ts` green. |
| **`K3`** | **First-Party `[[ui.shortcuts]]` Cutover & `ui-shortcut-ownership` Gate (landed; `agent/`, `packages/{tasks,diff,flywheel,swarm,models,speech2text}/`, `packages/workbench/ui/shell.ts`, `tools/verify/doctor.sh`, `skills/create-package/`):** Migrate `tasks` (`1`/`2`/`3`/`j`/`k`/`/`, deleting `packages/tasks/ui`'s private `KeyEngine`), `diff` (17 `diff.*` commands; `g` bound in `minimal`, `""` in `standard`/`vim`/`emacs` to keep `g`-prefix chords; picker `j`/`k` routed via `diff.hunk.{next,prev}`), and `flywheel` (`j`/`k`/`r`/`/`) plus default-unbound (`""`) `swarm` (`thread.close`, `chat.find`, `chat.mark_read`), `models` (`quota.open`, `guardrails.open`, `refresh`), `agents` (`runtimes.open`), and `speech2text` (`toggle`) onto `[[ui.shortcuts]]` + global `CommandSpec` dispatch with live `keyEngine.chordsFor()` hints (`imp-workbench-keymap`); sync initial `view.id`, scope partial `when` unbinds to `defWhen`, drop hardcoded `Mod+Shift+{p,f}` embed-chord dispatch in `swarm`, and enforce `ui-shortcut-ownership` in `tools/verify/doctor.sh` (`--ui-only` & `--strict`) alongside G8. | `plugin_shortcuts.test.ts`, `diff.test.ts`, `doctor_gates_test.py`, `keyboard_shortcuts_cdp.test.ts` (`1440x900` & `443x862`: live rebind/swap/unbind/reset, view isolation, editable/IME/capture/modal guards, disable/re-enable preserving overrides inertly), `tasks`/`diff`/`flywheel`/`workbench` CDP, G8, and `doctor.sh --strict`. |
| **`K4`** | **Keyboard-Complete Chat, Threads, Channels & Approvals (`packages/swarm/ui/`, `packages/workbench/ui/approvals.ts`):** Expose omnibox-first + optional view-scoped commands for active feed message reply/react/inspect/copy, feed ↔ open-thread pane focus switch, channel switching via omnibox, and keyboard-accessible pending approval focus/resolution (`workbench.approvals.focus` / confirm-gated actions). | Pointer-free CDP walkthroughs: navigate Chat feed, open thread, reply, react, close thread restoring row focus, switch channel via omnibox, and resolve an approval card with zero pointer events. |
| **`K5`** | **Keyboard-Complete Tasks, Quota, Agents & Flywheel Polish (`packages/{tasks,models,swarm,flywheel}/ui/`):** Audit & close remaining pointer-only interactions across Tasks detail actions, Quota tabs/drawers/refresh, Agents roster/inspect/mention, and Flywheel stage filters/detail panes, ensuring deterministic focus landing after omnibox navigation and `Escape` unwind. | Pointer-free CDP walkthroughs across every enabled first-party view at desktop (`1440x900`) and tablet hardware-keyboard viewports (`0` focus traps, `0` pointer-only primary actions). |
| **`K6`** | **Structural Gates (`G8` + `doctor.sh`) & `create-plugin` Scaffolding (`packages/services/src/contracts/arch_gates.rs`, `tools/verify/doctor.sh`, `skills/create-package/`):** Validate every `[[ui.shortcuts]]` table across the repo in `check_g8_ui_manifests` (schema, `<plugin>.` ownership, `0` sacred/bare-one-way/cross-plugin defaults), add a doctor check forbidding private `createKeyEngine` outside `packages/workbench/`, add `--with-shortcuts` scaffold support in `skills/create-package`, and remove legacy flat-field shim after one deprecation cycle. | `imp inspect arch --check`, `doctor.sh --strict`, negative gate tests rejecting duplicate/sacred/cross-namespace `[[ui.shortcuts]]`, and `scaffold.py` + `imp pkg check --strict` exit `0`. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### New-Surface Keyboard-Completeness Checklist

Every new Workbench page, plugin UI, or interactive block `MUST` pass this
checklist in review before landing:

-   [ ] **Omnibox reachability:** Every primary navigation target and user
    action is registered as a `CommandSpec` in `clients/web/core/dispatch.ts` (with
    explicit `DoorClass`, `capabilities`, and `expose.omnibox !== false` unless
    strictly internal) so it works pointer-free even with `0` default chords.
-   [ ] **Single `KeyEngine` & `ui-shortcut-ownership` gate:** Zero private
    `createKeyEngine()` instances outside `packages/workbench/ui/` and zero
    non-Tier-2 `document`/`window` `keydown` shortcut handlers in
    `packages/*/ui/` (only Tier-2 WAI-ARIA/Escape handlers may attach there).
    Declare every remappable or bindable (`chord = ""`) shortcut in the owning
    `plugin.toml` `[[ui.shortcuts]]` under `<plugin>.*` with scoped `when`
    (non-sacred, collision-free, `<= 32` per plugin), enforced by G8 and
    `./tools/verify/doctor.sh --ui-only` / `--strict` (see
    `skills/create-package/SKILL.md`).
-   [ ] **No keyboard traps & deterministic `Escape`:** Focus enters cleanly on
    navigation, traverses via `Tab` / `F6` / `attachRovingFocus`, unwinds one
    layer per `Escape`, and restores opener focus on overlay/detail close.
-   [ ] **Input & door safety:** Single-key chords never fire during editable
    focus, IME composition, roving typeahead, `data-focus-capture`, or open
    modals; `one-way` commands never bind to bare keys and always route through
    `<imp-confirm-gate>`.
-   [ ] **Live `<imp-kbd>` & modality:** Shortcut hints read dynamically from
    `keyEngine.chordsFor()`, hide on coarse-pointer touch viewports, and keep
    hardware keyboards functional.
-   [ ] **Disable/uninstall isolation:** Disabling the plugin removes every
    shortcut and command immediately with `0` console errors while leaving any
    user overrides inert in `config.toml`.

--------------------------------------------------------------------------------

## 12. Non-Goals & Open Decisions

### 12.1 Explicit Non-Goals

-   **Zero `core/` or `imp/` changes** (under adopted `OD-1(A)`).
-   **No CLI/TUI (`imp` REPL) keymap unification** — terminal Emacs/Vi editing
    remains isolated inside `imp/src/repl/`.
-   **No OS-global hotkeys** outside active browser/WebView focus and no
    keystroke-macro / scripting DSL.
-   **No separate `~/.config/impromptu/ui/keymap.json` file** — user
    `config.toml` is the single source of truth.

### 12.2 Design Decisions (`OD-1`–`OD-5` — All `(A)` Adopted)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| ID | Decision | Options | Recommended Default |
|---|---|---|---|
| **`OD-1`** | **Per-plugin user override TOML path** | **(A)** `[ui.shortcuts.plugins.<name>]` — strictly plugin-modular (`SettingOwner::plugin`), **`0 LOC` in `core/` and `imp/`**, zero risk to `deny_unknown_fields` plugins or older rollback binaries, keeps browser-only shortcut hot-reload decoupled from out-of-process plugin reloads.<br>**(B)** `[plugins.<name>.shortcuts]` — co-located directly inside `[plugins.<name>]`; requires a 1-line owner-approved `"shortcuts"` addition to `PLUGIN_POLICY_KEYS` in `core/src/plugin/lifecycle.rs` (+ two-step rollback care before writing it to `config.toml`). | **(A)** for zero-`core/` safety & clean rollback; if co-location under `[plugins.<name>.shortcuts]` is strongly preferred ergonomically, **(B)** is a drop-in swap with identical inner grammar. |
| **`OD-2`** | **`minimal` default base shortcut set** | **(A)** Keep `minimal` strictly to `Mod+1..9` (pinned nav views), `Mod+Comma` (`Mod+,`, Settings), `Mod+p` (plain omnibox), `Mod+Shift+p` (omnibox `?` browse), `Mod+Shift+f` (feedback), `Mod+Period` (`when = "agent.driving"`), `F6`/`Shift+F6` (region cycle), and `Escape` — everything else via omnibox or opt-in `standard`/`vim`/`emacs`.<br>**(B)** Also include `?` (`key.show_help`) in `minimal`. | **(A)** — honors the omnibox-first philosophy while providing instant `Mod+,` Settings access (unbindable/rebindable in 1 line) and avoiding stealing `?` unless opted in. |
| **`OD-3`** | **User override colliding with a lower-layer default** | **(A)** User wins automatically; displaced lower-layer default is shadowed with a `W_USER_SHADOWED_DEFAULT` notice (still reachable in omnibox) without forcing a manual `""` unbind.<br>**(B)** Fail closed (`E_DUPLICATE_CHORD`) until the user also explicitly unbinds the lower-layer default with `""`. | **(A)** — matches VS Code / Sublime muscle memory and eliminates two-step unbind-then-bind friction while still rejecting same-layer user-vs-user collisions fail-closed. |
| **`OD-4`** | **Structured `{ chord, when, args }` user overrides in `K1`** | **(A)** Support string (`"g t"` / `""`), string array (`["a", "b"]`), and structured `{ chord, when?, args?, platform? }` from `K1` so power users can resolve cross-plugin conflicts by narrowing `when` rather than giving up a chord.<br>**(B)** Ship string + string-array only in `K1` and defer `{ chord, when }` to a follow-up. | **(A)** — small schema delta (`toml_edit` inline table) that unlocks real-world `when`-scoped disambiguation (e.g. `j`/`k` across views) on day one. |
| **`OD-5`** | **Auto-safety guard for bare single-key plugin shortcuts** | **(A)** Automatically intersect bare single-key plugin chords with `!focus.editable && !focus.capture && !overlay.open` (preserving `j`/`k`/`1`/`2` while a focused list/task row has `role="button"`), while `Space`/`Enter` and preset multi-stroke leaders (`g`, `Space w`) also require `!focus.activatable && !focus.composite`.<br>**(B)** Always require `!focus.activatable && !focus.composite` on every bare single-key plugin chord. | **(A)** — directly matches verified `HEAD` Tasks board behavior (`tasks_board.ts`), where focused task rows are activatable controls yet `j`/`k`/`1`/`2` must keep navigating seamlessly. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->
<!-- enableFinding(SNIPPET_EM_DASH) -->
