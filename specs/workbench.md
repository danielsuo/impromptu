---
title: MVP Workbench Specification
status: landed
summary: Three-plugin Workbench shell, omnibox, settings, quota, and chat.
updated: 2026-12-30
---

# MVP Workbench Specification (`packages/workbench` · `packages/models` · `packages/swarm`)

> **Architecture note (2026-12-30):** Following the Option B cutover
> ([`service-topology.md`](service-topology.md)), `clients/web/src/` is now a stateless
> static PWA host (`clients/web/src/static_host.rs`, `ui_plugin_dep_count = 0`) and
> Store HTTP/SSE lives in `state/http/src/` (wired by
> `imp/src/store_server.rs`); all LOC caps/ratchets (including
> `ui_domain_api_loc`) are removed. Citations below to
> `clients/web/src/{server,sse,api*,mvp_*,*_rpc}.rs` reflect the pre-cutover snapshot.

<!-- disableFinding(SNIPPET_EM_DASH) -->

**Status:** Approved v0 post-UI-core build target \
**Prerequisite:** Builds strictly **after** the domain-free
`clients/web/{theme, core, components}` engine lands (see `specs/ui-roadmap.md`); zero
runtime widget work precedes `clients/web/` core completion. \
**Scope:** One minimal default shell layout
(`packages/workbench/ui/layouts/default.layout.json`), three decoupled v0 plugin
families (`packages/workbench`, consolidated `packages/models`, and
`packages/swarm`), a 22-component flagship exemplar subset of `clients/web/components/`,
a
strict default keymap (`Mod+1..9`, `Mod+Shift+f`, `Mod+Shift+p`, `Mod+p`),
icon-only
eyes-top / hands-bottom chrome (passive top-right Quota + animated cat pet
indicators; active bottom `←` Back · Chat · context-targeted Omnibox · Feedback
`!` · Settings, with 4 evenly-spaced `repeat(4, 1fr)` mobile thumb slots), a
single chronological Omni-Chat with **no channels** in MVP (messages stored as
linked nodes/edges in the shared Store graph so Omni-Chat is the time view and
Quota, Agents, and future Work/Plan surfaces are pure projection views, plus an
optional collapsible reply thread on any message), unified rolled-up Settings
with comment-preserving sparse writes to the user's `config.toml`, normalized
capability-driven Models & Slot/Pool Quota, and an incremental post-MVP
bring-back sequence. \
**Conventions:** `MUST`, `MUST NOT`, `SHOULD`, and `MAY` follow RFC 2119. Every
baseline figure and code path is verified against repository `HEAD`. This
specification is 100% open-source pure.

--------------------------------------------------------------------------------

## 0. Design Mandate, Baseline Subtraction & Engine Alignment

### 0.1 Core Thesis

Ship the smallest complete daily-driver workbench that makes observing agents,
steering conversations, watching model and shared-slot quota headroom, tuning
settings, and filing instant visual feedback effortless — polish every single
surface and interaction to a 10/10 craft bar — and layer secondary workflows
back one plugin at a time without modifying `clients/web/` or adding chrome clutter.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Dimension | Verified `HEAD` Baseline | MVP Workbench v0 Target |
|---|---|---|
| **Shell chrome (eyes top, hands bottom, icon-only)** | `21` packed topbar buttons/menus (`<`, 5 window tabs, `+N`, `Layouts`, `Views`, pet, palette, lightbulb, inbox, grid, chat, gauge, theme, refresh, info, settings, bug) + permanent `32 px` `Getting Started · 0/4 ×` footer strip | **Passive top strip (`36 px`):** calm view/context title + top-right icon-only **Quota** danger indicator & animated **cat pet** glyph (`aria-label` + tooltip; click opens `Quota` / `Agents`). **Active bottom bar (`48 px`):** icon-only `←` Back (disabled/muted at root, `0 px` shift) · **Chat** (`message-circle`) \| context-targeted **Omnibox** \| **Feedback** (`message-square-warning` `!`) · **Settings** (`settings` gear). **Mobile (`< 768 px`):** Omnibox above `repeat(4, 1fr)` `>= 44 px` icon row + `env(safe-area-inset-bottom)` (icon row hides while virtual keyboard is open). **`0`** text labels on chrome icons; **`0`** onboarding/status strips at idle |
| **Per-pane titlebars** | `6` controls + drag grip on every pane (`18` extra buttons across 3-pane Chat, clipped titles, duplicate per-pane bug buttons) | **`0` permanent titlebars** (`chrome: "none"` on bars, `chrome: "quiet"` on content panes: `1 px` hairline resize with `12 px` grab zone, drag-to-collapse + `8 px` edge-peek, and hover/focus-reveal grab pill to split/swap/float/re-dock) |
| **Idle thread column** | Permanent empty `No thread selected` pane consuming `170–300 px` | **`0 px` when closed**; slides open on optional reply/thread selection on a message, `Escape` or `×` closes and restores focus |
| **Conversation & state model** | Multi-channel sidebar + tag-blacklist scan (`ui/widgets/channels/channels_index.ts`) leaking internal tags as fake `#channels` and fragmenting conversation across container silos | **Single Omni-Chat (`0` channels, `0` channel sidebar/drawer in MVP):** all messages live in the shared Store graph with typed edges; Omni-Chat is the single chronological **time view** (with optional reply thread on a message), while `Quota`, `Agents`, and future `Work` surfaces are pure **projection views** cross-linking back to exact Omni-Chat messages |
| **Default global shortcuts** | `9` global chords (`clients/web/src/shortcuts.rs`) | **Exact `12`:** `Mod+1..9` (live pinned nav view slots), `Mod+Shift+f` (Feedback), `Mod+Shift+p` (Omnibox `?` palette / focus), and `Mod+p` (plain Omnibox input focus without `?`), plus standard component-local keys |
| **Settings persistence** | `POST /api/config` (`clients/web/src/api_config.rs` + `core/src/config.rs`) re-serializes merged defaults via `toml::to_string_pretty`, stripping comments and baking untouched defaults | **Rolled-up core + plugin schema** with per-field provenance (`default`/`user`/`role`/`env`/`cli`) and **comment-preserving sparse `toml_edit` patches** to user `config.toml` |
| **OSS model plugins** | `2` separate crates (`packages/models` + `packages/gemini`) + `2` disjoint widgets (`ui/widgets/models` + `ui/widgets/usage`) | **`1` `packages/models`** (`[[groups]]`: `models`, `gemini`, decoupled `quota_guard`) + unified `models.quota_pill` & `models.quota` (`Models` + `Slots & Pools`); downstream provider bundles plug into the same normalized Store tables |
| **Core components needed** | `122`-component full superset | **Exact `22` flagship `clients/web/components/`** (+ `1` lazy Feedback-only `<imp-canvas-annotator>`), zero duplicate widget primitives |
| **Active UI plugin families** | `19` `ui/widgets/*` directories + `3` `plugins/*/assets/` bundles (`77,139` TS LOC) | **`3` plugin families:** `packages/workbench`, `packages/models`, `packages/swarm` (target `<= 5,500` TS LOC total; `0` sibling imports) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 0.2 Clean Composition Over `clients/web/{theme, core, components}`

MVP Workbench introduces **zero** parallel infrastructure and obeys every
import-matrix and naming invariant of `clients/web/{theme, core, components}` and the
unified `flywheel` skill (`packages/flywheel/skills/flywheel/SKILL.md`):

1.  **Strict DAG:** `packages/{workbench,models,swarm}/ui/*` import only
    `@imp/theme`, `@imp/core`, `@imp/components` (and `@imp/components/*`), plus
    intra-plugin `./*`. Zero `packages/<p>/ui/* -> packages/<q>/ui/*` edges,
    zero
    direct `fetch`/`EventSource`/`WebSocket`/`localStorage` calls (all I/O flows
    through `WidgetContext.state` and `core.dispatch`), zero `window.__IMP_*`
    globals, zero third-party packages, and zero `*Plugin` Rust struct names
    (bare domain nouns: `Workbench`, `Models`, `Gemini`, `QuotaGuard`, `Swarm`,
    `Feedback`, `FeedbackFlywheel`).
2.  **Styling & motion craft:** Every widget stylesheet lives in
    `@layer widgets` (`<= 4 KiB` gz per plugin) and sets layout arrangement
    only, consuming the 44 public semantic `--imp-*` OKLCH tokens. Zero
    hardcoded hex/RGB/OKLCH literals, zero `!important`, zero unlayered
    selectors. All transitions are compositor-only (`transform`, `opacity`,
    `clip-path`) driven by `clients/web/core/motion.ts` critically damped springs,
    preserve press-scale floors (`>= 0.97` buttons, `>= 0.99` wide rows), honor
    `prefers-reduced-motion: reduce` (`--imp-motion-scale: 0`), enforce
    `font-variant-numeric: tabular-nums lining-nums` on every
    counter/percentage/timer/table column, and switch across all shipped themes
    (`default`, `warm-paper`, `terminal` in light and dark, plus orthogonal
    `contrast: more`) in a single paint.
3.  **Human-agent symmetry & `doors`:** Every v0 widget command declares
    `DoorClass` (`read` | `two-way` | `one-way`), JSON Schema `argsSchema`, and
    required `Capability[]`, executing through `core.dispatch` → headless
    `core/doors.ts` → `core/queue.ts` → `core/state.ts` (3-stratum
    `remote@last_seq` | durable `pending` outbox | client-authoritative
    `local.{transient,persisted,url}`) and projecting automatically to `/`
    omnibox commands, `document.modelContext` (WebMCP), and
    `imp ui {state,tools,call}`. Tainted contexts clamp strictly to read-only
    capabilities; `one-way` commands require human `isTrusted` confirmation in
    `<imp-confirm-gate>`.
4.  **Five locked MVP decisions layered onto the `clients/web/` engine spec:**
    -   **Single Omni-Chat (no channels) over a shared Store graph:** Messages
        are never trapped inside channel or task container silos; every message
        is a node in the shared Store graph linked by typed edges (`reply_to`,
        `mentions`, `about`, `cites`) to threads, agents, artifacts, and future
        work/plan items. Omni-Chat (`swarm.feed`) is the single chronological
        **time view** (with optional reply thread `swarm.thread` on any message
        and inline search/tag filtering), while `Quota`, `Agents`, and future
        `Work/Plan` surfaces are pure **projection views** over the same Store
        graph that cross-link back to exact messages in Omni-Chat with zero
        migration.
    -   **Eyes-top / hands-bottom icon-only chrome:** `<imp-shell>` itself keeps
        symmetric edge slots (`top`, `bottom`, `inline-start`, `inline-end`).
        The default Workbench layout puts passive glanceable status at top-right
        (icon-only Quota danger indicator + animated cat pet glyph, each with
        `aria-label` + tooltip and click-to-open `Quota` / `Agents`) and all
        active controls at the bottom in one bar: `←` Back (disabled/muted at
        root for `0 px` horizontal shift) · Chat (rounded `message-circle`,
        expandable to future bottom space icons) | context-targeted Omnibox |
        Feedback (`message-square-warning` speech-bubble with `!` — never a flag
        glyph) · Settings (`settings` gear). Every chrome control is icon-only
        (`1.5 px` stroke `<imp-icon>`, `aria-label`, hover/focus
        `<imp-tooltip>`).
    -   **Mobile `repeat(4, 1fr)` thumb row + keyboard collapse:** Below
        `768 px`, `workbench.bottombar` stacks the full-width Omnibox directly
        above 4 evenly-spaced `grid-template-columns: repeat(4, 1fr)` icon slots
        (`←` Back [disabled/muted at root] · Chat · Feedback `!` · Settings),
        each `>= 44×44 px` with `padding-bottom: env(safe-area-inset-bottom)`.
        When the virtual keyboard opens (`--imp-inset-kb > 0`), the 4-slot icon
        row hides (`inert`) so the Omnibox sits flush on the keyboard with zero
        mis-taps and maximum reading space.
    -   **Minimal default keymap:** `clients/web/core/key.ts` ships the full 1–4 stroke
        prefix-trie engine and `WhenExpr` evaluator, while `packages/workbench`
        ships only `Mod+1..9`, `Mod+Shift+f`, `Mod+Shift+p`, and `Mod+p` in the
        built-in default layer
        (`<imp-which-key>` stays unmounted until a user configures a
        multi-stroke chord in `config.toml`).
    -   **Bottom-bar feedback trigger:**
        `packages/workbench/ui/feedback.{ts,css}` owns the always-reachable
        bottom-bar Feedback (`message-square-warning` `!`) action and annotation
        dialog, writing directly into `packages/feedback`'s Store/flywheel
        contract (with zero floating corner FAB overlap and zero per-pane bug
        icons).

--------------------------------------------------------------------------------

## 1. Default Shell Layout & 22-Component Flagship Subset

### 1.1 Spatial Anatomy

```text
Desktop / Tablet (>= 768px):
┌──────────────────────────────────────────────────────────────────────────────┐
│  Chat                                                                [◉] [🐱] │  36px passive topbar: calm context + icon-only Quota & cat pet
├────────────────────────────────────────────────────┬─────────────────────────┤
│  D  alice  2m ago                                  │ Thread · #42         ×  │  main (keep-alive view deck):
│  Evaluate every panel for crisp denominators and   ├─────────────────────────┤   • Chat (default): single Omni-Chat
│  60fps scroll.                                     │  D  alice  2m ago       │     time view (0 channels/sidebar);
│  [2 replies · 1m ago]                              │  Evaluate every panel…  │     2nd Thread pane hidden (0px)
│                                                    │  ── 2 replies ────────  │     until a message reply opens; Esc closes
│  ── New messages ────────────────────────────────  │  W1 worker-1  1m ago    │   • Quota: Models | Slots & Pools
│  W2 worker-2  just now                             │  Published [📄 Audit]   │   • Agents: live fleet projection
│  All 22 exemplars verified across 4 themes.        │                         │   • Settings: rolled-up config.toml
├────────────────────────────────────────────────────┴─────────────────────────┤   • Feedback: modal over any view
│  [←] [💬]  │  [Thread #42 ×]  Message, @agent, or / for commands…  ↵  │ [!][⚙]│  48px active bottombar (icon-only + omnibox)
└──────────────────────────────────────────────────────────────────────────────┘

Mobile (< 768px):
┌──────────────────────────────────────┐
│  Chat                        [◉] [🐱] │  40px + env(safe-area-inset-top) passive status strip
├──────────────────────────────────────┤
│  Single Omni-Chat reading space      │  full-bleed reading plane (pushes Thread on reply)
├──────────────────────────────────────┤
│  Message, @agent, or / …          ↵  │  Omnibox (sits flush on keyboard when --imp-inset-kb > 0)
├─────────┬─────────┬─────────┬────────┤
│   [←]   │   [💬]   │   [!]   │   [⚙]  │  repeat(4, 1fr), >=44px slots + env(safe-area-inset-bottom)
└─────────┴─────────┴─────────┴────────┘  (4-slot icon row hides while virtual keyboard is open)
```

-   **Zero wasted chrome:** Desktop vertical chrome is `36 px` passive top
    strip + `48 px` single-line active bottom bar = `84 px` total (`90.7%`
    content height on `900 px` desktop), with zero channel sidebar, zero
    per-pane titlebars, zero permanent status/onboarding footer strip, zero text
    labels on chrome icons, and zero idle right column.
-   **Calm transient sync indicator:** Network micro-drops `< 2,000 ms` are
    completely silent (`sync.silent === true`). Disconnects `>= 2,000 ms`,
    queued offline mutations (`pendingCount > 0`), unresolved conflicts, or a
    precached `updateReady` build render one compact non-blocking `<imp-badge>`
    inside the omnibox trailing cluster (`Offline · 2 queued`, `Reconnecting`,
    or `Update ready`) — never adding a permanent status bar or focus-stealing
    banner.
-   **Default landing:** Cold open without `?view=` lands on `view=chat` (the
    single chronological Omni-Chat stream). `param.thread` starts empty (`""`),
    so `pane-thread` starts collapsed (`0 px`) and topbar inline-start `←` Back
    renders muted/disabled (`aria-disabled="true"` / `disabled`, `0 px` layout
    shift when navigation or thread history enables it).

### 1.2 Normative `packages/workbench/ui/layouts/default.layout.json`

Validated by both `clients/web/core/mount.ts` (`mode: 'layout'`) and Rust
`clients/web/src/surface_verify.rs`:

```json
{
  "schemaVersion": 1,
  "id": "default",
  "title": "Workbench",
  "source": "plugin",
  "document": {
    "schemaVersion": 1,
    "id": "workbench.default",
    "title": "Impromptu",
    "params": {
      "view":     { "default": "chat",   "url": true },
      "thread":   { "default": "",       "url": true },
      "tab":      { "default": "models", "url": true },
      "window":   { "default": "24h",    "url": true },
      "focus":    { "default": "",       "url": true },
      "section":  { "default": "",       "url": true },
      "status":   { "default": "all",    "url": true },
      "q":        { "default": "",       "url": true },
      "modified": { "default": "",       "url": true }
    },
    "root": {
      "id": "shell",
      "tag": "imp-shell",
      "children": [
        {
          "id": "pane-topbar",
          "tag": "imp-pane",
          "slot": "topbar",
          "props": {
            "widget": "workbench.topbar",
            "title": "Status",
            "surface": 1,
            "chrome": "none"
          }
        },
        {
          "id": "views",
          "tag": "imp-tabs",
          "slot": "main",
          "props": {
            "variant": "workbench",
            "tablist": "hidden",
            "keepAlive": true,
            "maxKeepAlive": 4,
            "lazy": true
          },
          "bind": { "target": "param.view", "prop": "value", "event": "imp-change", "history": "push" },
          "children": [
            {
              "id": "chat",
              "tag": "imp-split",
              "props": {
                "title": "Chat",
                "orientation": "horizontal",
                "ratios": [0.64, 0.36],
                "minSizesPx": [360, 300],
                "collapsible": [false, true],
                "persistKey": "workbench.chat.split",
                "breakpoints": [
                  { "belowPx": 1120, "mode": "drawer-trail", "primaryChildId": "pane-feed" },
                  { "belowPx": 768,  "mode": "nav-stack",    "primaryChildId": "pane-feed" }
                ]
              },
              "children": [
                {
                  "id": "pane-feed",
                  "tag": "imp-pane",
                  "props": {
                    "widget": "swarm.feed",
                    "title": "Chat",
                    "surface": 2,
                    "chrome": "quiet"
                  }
                },
                {
                  "id": "pane-thread",
                  "tag": "imp-pane",
                  "when": { "$ne": [{ "$ref": "param.thread" }, ""] },
                  "props": {
                    "widget": "swarm.thread",
                    "title": "Thread",
                    "surface": 1,
                    "chrome": "quiet",
                    "edgePeek": true
                  }
                }
              ]
            },
            {
              "id": "quota",
              "tag": "imp-pane",
              "props": {
                "widget": "models.quota",
                "title": "Quota",
                "surface": 2,
                "chrome": "quiet"
              }
            },
            {
              "id": "agents",
              "tag": "imp-pane",
              "props": {
                "widget": "swarm.agents",
                "title": "Agents",
                "surface": 2,
                "chrome": "quiet"
              }
            },
            {
              "id": "settings",
              "tag": "imp-pane",
              "props": {
                "widget": "workbench.settings",
                "title": "Settings",
                "surface": 2,
                "chrome": "quiet"
              }
            }
          ]
        },
        {
          "id": "pane-bottombar",
          "tag": "imp-pane",
          "slot": "bottombar",
          "props": {
            "widget": "workbench.bottombar",
            "title": "Navigation and Omnibox",
            "surface": 1,
            "chrome": "none"
          }
        }
      ]
    }
  }
}
```

When `pane-thread`'s `when` guard is `false`, `pane-feed` takes `100%` of the
reading plane and omits the trailing resize gutter. When `param.thread` becomes
non-empty, `<imp-split>` reveals `pane-thread` at its persisted trailing ratio
(default `0.36`, `min 300 px`) with a single `180 ms` transform/clip spring and
remembers user gutter drags independently per `${viewportMode}:chat` key.

### 1.3 Direct Manipulation Without Chrome Clutter & `core/presence` Reveals

Eliminating the 6-icon per-pane titlebar MUST NOT sacrifice tactile direct
manipulation. Structural bars (`pane-topbar`, `pane-bottombar`) use
`chrome: "none"`; content panes use `chrome: "quiet"` (`0 px` titlebar and `0`
visible window-control buttons at rest):

1.  **Hairline resize & drag-to-collapse (`<imp-split>`):** Every visible split
    divider renders as a `1 px` `--imp-border-subtle` hairline at rest with an
    invisible `12 px` centered pointer hit zone (`44 px` touch pill on coarse
    pointer) that highlights with `--imp-accent` on hover or keyboard focus
    (`role="separator"`, `ArrowLeft`/`ArrowRight` resize, `Home`/`End` min/max).
    Pointer drag runs at `60 fps`; double-clicking a divider resets its default
    ratio; dragging `48 px` past `minSizesPx` spring-collapses a collapsible
    pane (`pane-thread` closes and clears `param.thread`, or user-split side
    panes dock shut); dragging a collapsed edge back past `minSizesPx` re-docks
    it.
2.  **Edge-peek on collapsed panes (`edgePeek: true`):** When a collapsible pane
    (such as a collapsed docked `pane-thread` or user-split side pane) is
    collapsed on desktop, keeping the live DOM mounted with `inert` enables an
    `8 px` viewport-edge hover zone (`160 ms` intent delay) that slides the pane
    out transiently over `pane-feed` without reflowing the feed until pointer
    and focus leave (`0 ms` state hydration, scroll preserved); dragging its
    edge past `minSizesPx` or clicking its pin affordance re-docks it.
3.  **Quiet grab-to-rearrange (`chrome: "quiet"`):** Hovering a pane's
    top-center `8 px` band (or `:focus-within` on the pane handle, touch tap on
    the handle zone, or `Alt`+pointer-drag on a pane header) reveals a subtle
    `28×4 px` grab pill. Pulling the pill drags the pane with live translucent
    drop-zone previews: drop on a target pane's **edge** to split
    (horizontal/vertical, e.g. docking `Quota` beside `Chat`), **center** to
    swap or tab-stack, or **tear off** into an edge/corner-resizable floating
    `<imp-pane>` (dragging back to any split edge snaps and re-docks). Live
    children reparent via `moveBefore` / `withReparentGuard` (zero draft,
    scroll, or `<imp-frame>` loss). Every resize, collapse, split, swap, float,
    and re-dock dispatches a `two-way` `layout.*` command persisted as a sparse
    user layout delta in `state.local.persisted('workbench.layout.delta')`
    (undoable via `/undo`; `/layout reset` restores factory
    `default.layout.json`).
4.  **Single reveal/disappear lifecycle (`clients/web/core/presence.ts`):** Every
    transient element in MVP Workbench — `pane-thread` open/close/edge-peek,
    `chrome: "quiet"` grab pills (always paired with `:focus-within` and touch
    reveal), `quota_pill` risk markers, Settings' conditional `Restart required`
    banner (`grid-template-rows: 0fr → 1fr`), and Top-Layer
    `<imp-popover>`/`<imp-dialog>`/`<imp-drawer>`/`<imp-toast>`
    (`@starting-style` from `--imp-transform-origin`, auto-dismiss paused on
    hover/focus) — runs through the 4-state
    `closed → entering → open → exiting → closed` machine: (a) immediate
    `inert` + `pointer-events: none` + `core/focus` handback on frame 1 of
    `exiting`, (b) `entering` suppressed during initial page hydrate/restore
    (zero boot animation flurry), (c) seamless mid-flight reversal with zero
    jump, and (d) zero spatial travel (`<= 80 ms` opacity crossfade) under
    `prefers-reduced-motion: reduce`.

### 1.4 Responsive Reflow & Deep-Link History Rules

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Viewport Band | Passive Topbar (`quota` + `agents` pet) | `Chat` View (Single Omni-Chat) | `Quota` / `Agents` / `Settings` | Active Bottom Bar (`←` · `Chat` \| `Omnibox` \| `Feedback !` · `Settings`) |
|---|---|---|---|---|
| **Desktop** (`>= 1120 px`) | `36 px`; calm leading context title + trailing icon-only Quota danger indicator & animated cat pet glyph (`aria-label` + tooltip; click opens `Quota` / `Agents`) | Full-focus 1-pane Omni-Chat (`feed` `1fr`); 2-pane (`feed` `64%` + `thread` `36%`) when `param.thread` set | List-detail pages dock a resizable trailing `<imp-split>` side pane (`Tasks` `58%`/`42%` on `param.task`, `Agents` `60%`/`40%` on `param.agent`/`param.human`, `Quota` `60%`/`40%` on `param.focus`/`param.pool` via `models.quota_detail`, `0 px` when closed); Settings has `200 px` sticky category rail | Single `48 px` row: icon-only `←` Back (disabled/muted at root, `0 px` shift) · Chat (`message-circle`) \| expanding Omnibox \| Feedback (`message-square-warning` `!`) · Settings (`settings` gear); completion popover opens upward |
| **Compact / Tablet** (`768..1119 px`) | `36 px` (`44 px` coarse targets); icon-only Quota & cat pet glyphs + tooltip | Full-focus Omni-Chat (`feed` `1fr`); optional `thread` opens as `<imp-drawer placement="end">` (`min(420 px, 52vw)`) over feed | List-detail split panes (`Tasks`, `Agents`, `Quota`) open as a non-modal trailing overlay drawer (`min(380px, 85%)`) over the live list; Settings category rail collapses to sticky horizontal filter chips; tables pin leading name column and scroll horizontally inside `<imp-table>` | Single row with `>= 44×44 px` coarse-pointer icon targets |
| **Mobile** (`< 768 px`, down to `320 px`) | `40 px` + `env(safe-area-inset-top)`; leading context title + trailing icon-only Quota & cat pet (`>= 44×44 px` targets, `aria-label`, `0` overflow) | `<imp-nav-stack>`: starts directly on single Omni-Chat `feed` (zero channel drawer); opening a reply pushes `thread` (`16..32 px` guarded edge swipe-back, bottom-left `←` Back, and `popstate`) | Single-column stack; list-detail split panes (`Tasks`, `Agents`, `Quota`) push full-width stacked detail (`--imp-surface-2`, pane header hidden, guarded left-edge swipe-back); KPI strip 1–2 col wrap; `<imp-plot>` touch-scrub crosshair | Full-width Omnibox row stacked above `display: grid; grid-template-columns: repeat(4, 1fr)` icon row (`←` Back [disabled/muted at root, `0 px` shift] · Chat · Feedback `!` · Settings), every slot `>= 44×44 px` + `padding-bottom: env(safe-area-inset-bottom)` |
| **Mobile + Virtual Keyboard** (`--imp-inset-kb > 0`) | Remains pinned; `Feedback` dialog sizes to `visualViewport.height` | Active `<imp-scroll pin="bottom">` keeps latest message visible above keyboard | Active Settings `<imp-field>` scrolls into view above keyboard (`scroll-margin-bottom: 16 px`) | `repeat(4, 1fr)` icon row hides (`inert`) while keyboard is open; Omnibox sits flush above `--imp-inset-kb` and completion popover clamps to visible height |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

-   **Canonical list-detail side pane:** New and updated collection views with
    deep-linkable item detail MUST declare `layout = "split"` (`[[ui.pages]]`)
    and share Workbench's `.imp-wb-page-split` contract (`0 px` closed, docked
    resizable split at `>= 1120 px` with persisted ratio, trailing overlay
    drawer at `768..1119 px`, full-width stack at `< 768 px`) rather than
    replacing the list full-page on desktop or nesting a bespoke split manager
    inside a plugin widget (see `specs/visual-style.md` §6).
-   **Unified layered `Escape` unwind:** Plain `Escape` (unmodified,
    unprevented, outside IME composition including `isComposing`, `keyCode 229`,
    `Process`, and `Dead`, plus forwarded `imp-frame-chord` and `onFrameChord`)
    runs through one Workbench handler across both `'base'` and `'pane'` focus
    layers: topmost overlay/dialog/confirm-gate/popover/menu/select/drawer or
    feedback annotator → open omnibox trigger popup / `?` page search → focused
    or `tab`-mode `ui_construct` → active-view transient sub-form cancel
    (cancelable `imp-workbench-escape` event, e.g. Diff
    composer/reply/selection and change-local filters before unwinding
    `change`/`rev`, Tasks inline decide panel or title edit) and non-empty
    non-filter editable blur (docked `<imp-omnibox data-preserve-draft="true">`
    blurs prose drafts without erasing them; focused filter inputs clear
    immediately, keeping `<imp-filter-box>` two-stage clear-then-close) →
    focused (or mobile-stacked) detail-pane active filter → one-step
    filter-preserving detail unwind (Chat `thread`, Tasks `task` → `focus`,
    Agents `agent`/`human`/`focus`, Quota `focus`/`pool`/`model`, Diff, Flywheel
    `focus`/`section`/`scope`, Settings `section`, and manifest `[[ui.pages]]`
    non-filter `detailParam`/`unwindParams`) → unfocused `ui_construct` split →
    active primary view filter (cleared at `0 ms` via `PageSearchSource` /
    `<imp-filter-box>`, or `collectPageEscapeFilterKeys` fallback when no
    controller is mounted, using `history.replaceState` and preserving `view`,
    `channel`, `tab`, `workbench`, `change`, `rev`, `base`, and `window`) →
    blurring an empty focused `<imp-omnibox>` / `<imp-composer>` input at root →
    no-op. Detail unwind restores focus to the originating row or trigger;
    filter clear recovers focus to the cleared pane container whenever a focused
    clear pill or button is removed or hidden (without auto-focusing an editable
    on mobile).
-   **Zero-loss transitions:** Crossing `1120 px` or `768 px` reparents live
    `<imp-pane>` nodes via `Element.prototype.moveBefore` (falling back to
    `element.ts`'s `withReparentGuard`, with CSS-grid parking for active
    `<imp-frame>` nodes so iframes never reload). Unsent drafts, caret, focus,
    scroll offsets, and live subscriptions survive every resize.
-   **History discipline:** Changing `view`, `thread`, or `tab` writes
    `history.pushState` (topbar inline-start `←` Back and browser Back pop open
    thread → prior view, becoming muted/disabled at root with `0 px` icon
    shift). Typing
    in `q`, toggling `window`/`status`/`modified`, or scrolling uses
    `history.replaceState`.

### 1.5 Exact 22-Component v0 Flagship Subset (`clients/web/components/`)

Every MVP Workbench surface MUST compose exclusively from these **22** core
`clients/web/components/` capabilities (plus lazy-loaded `<imp-canvas-annotator>`,
fetched only when the user activates `Feedback` screenshot markup). No other
items from the 122-component superset block MVP Workbench; all 22 MUST reach
full `drivable` maturity (44-token styling, `default`/`warm-paper`/`terminal`
light & dark + `contrast: more` pass, WCAG AA + APCA + CVD pass, `44 px`
coarse-pointer targets, `prefers-reduced-motion` pass, WAI-ARIA APG 1.3 keyboard
pass, and `attachDrivable` WebMCP schema + CDP tests) before `W2` starts:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| # | Primary Tag (`clients/web/components/`) | Paired Leaf Sub-Tags | Consumed By (MVP v0) | Craft & Invariant Bar |
|---:|---|---|---|---|
| 1 | `<imp-shell>` (`shell`) | — | `default.layout.json` | `banner`/`main`/`contentinfo` landmarks, overlay host, `--imp-inset-{top,right,bottom,left,kb}`, `0` CLS |
| 2 | `<imp-split>` (`split`) | `<imp-pane>`, `<imp-error-boundary>` | `chat`, all layout slots | `chrome="none" \| "quiet"`, `1 px` hairline (`12 px` grab / `44 px` touch), double-click reset, drag-collapse + `8 px` edge-peek, hover/focus grab pill to split/swap/float/re-dock (`two-way` `layout.*`), fault isolation |
| 3 | `<imp-nav-stack>` (`nav_stack`) | — | `chat` (`< 768 px`) | Live-child push/pop, `24 px` left-edge swipe-back, `popstate` sync, spring push transition |
| 4 | `<imp-scroll>` (`scroll`) | — | `channels`, `feed`, `thread`, `quota`, `agents`, `settings` | Native 60fps scroll, `<= 28 px` GPU rubber-band (`transform: none` at rest), opt-in PTR, `pin="bottom"` + unseen pill |
| 5 | `<imp-tabs>` (`tabs`) | — | Root view deck (`workbench`), Quota `Models`/`Slots & Pools` (`underline`) | `keepAlive` + `lazy`, spring sliding indicator (`glide` in `clients/web/core/motion.ts`), horizontal roving focus |
| 6 | `<imp-button>` (`button`) | — | All widgets (`topbar`, `omnibox` send, `Reset`, filters, modals) | `solid`/`soft`/`outline`/`ghost`, tones, `press.ts` (`>= 0.97` active scale), loading state, mandatory icon-only `aria-label` |
| 7 | `<imp-icon>` (`icon`) | — | All widgets | Crisp `24×24` stroke SVG registry, optical sizing (`14/16/18/20 px`), `aria-hidden="true"` default |
| 8 | `<imp-badge>` (`badge`) | `<imp-dot>` | `topbar` `quota-pill`, `omnibox` target chip, unreads, Settings provenance/restart, agent/model status | Read-only & `removable` (`×`) variants, CVD-safe shape + color `<imp-dot>`, `tabular-nums` counts |
| 9 | `<imp-avatar>` (`avatar`) | — | `feed`, `thread`, `agents`, `@mention` completion | Image + deterministic OKLCH initials fallback + optional live presence `<imp-dot>`, compact stack for reply previews |
| 10 | `<imp-kbd>` (`kbd`) | — | `topbar` tooltips, `omnibox` `/` list, `settings` shortcuts | Platform-aware glyphs (`⌘⇧P` / `Ctrl+Shift+P`), live-bound to `core/key.chordsFor()` |
| 11 | `<imp-field>` (`field`) | `<imp-input>`, `<imp-textarea>`, `<imp-select>` | `settings`, `feedback`, `quota`/`agents` filter inputs, new channel | Label/hint/error ARIA linking, `type="password"` secret masking, auto-grow textarea, themed select, IME-safe `imp-input`/`imp-change` |
| 12 | `<imp-switch>` (`switch`) | — | `settings` booleans & plugin/group toggles, `feedback` screenshot toggle | `role="switch"`, `aria-checked`, spring thumb (`0 ms` reduced-motion), `44 px` coarse-pointer hit area |
| 13 | `<imp-omnibox>` (`omnibox`) | — | `workbench.omnibox` | Removable target chip slot, 1–6 row IME-safe prompt input, `?`/`>`/`/`/`@` provider registry (`#` reserved for tags inside search), virtualized upward completion list, `AbortSignal` |
| 14 | `<imp-popover>` (`popover`) | `<imp-tooltip>` | `quota-pill` & `agents-pet` hover summaries, `aux://` preview, control tooltips | `core/floating.ts` top-layer flip/shift, `250 ms` open / `150 ms` close hover-intent + safe-triangle, `Esc` dismiss |
| 15 | `<imp-dialog>` (`dialog`) | `<imp-confirm-gate>` | `workbench.feedback`, `aux://` doc reader, sparse TOML viewer, all `one-way` ops | `FocusLayer: 'modal' | 'confirm'`, refcounted `inert`, focus trap/restore, human-only `isTrusted` gate on `one-way` |
| 16 | `<imp-drawer>` (`drawer`) | — | Compact `thread` (`end`), model/agent detail (`end` / mobile `bottom`) | `FocusLayer: 'drawer'`, spring slide, pointer/touch drag-dismiss with inner-`<imp-scroll>` arbitration, `Esc` close |
| 17 | `<imp-toast>` (`toast`) | — | `feedback` receipt, `settings` save/reset `[Undo]`, mark-read `[Undo]` | Max `3` stacked bottom-end (above omnibox), pause on hover/focus, `role="status"`, 1-tap `doors` undo |
| 18 | `<imp-state-card>` (`state_card`) | `<imp-skeleton>` | Empty/offline/error/disabled states & initial load across all 4 views | Exact-geometry shimmer (`0` CLS swap); actionable copy + single recovery button; zero fake zeroes or stuck spinners |
| 19 | `<imp-feed>` (`feed`) | `<imp-list>`, `<imp-row>` | `swarm.feed` & `swarm.thread` (`feed`), `models.quota_pill` & `swarm.agents_pet` popovers (`list`/`row`) | `core/virtual.ts` keyed/Fenwick variable-height windowing, anchor preservation, compact author grouping, frozen unread divider |
| 20 | `<imp-markdown>` (`markdown`) | — | `swarm.feed`, `swarm.thread`, `aux://` reader | Streaming-safe sanitized GFM, tables, off-thread highlighted fenced code + copy button, `@`/`#`/`aux://` inline token hooks, `isSafeUrl` |
| 21 | `<imp-frame>` (`frame`) | — | `swarm.feed` & `swarm.thread` (`<html-inline>`/`<html-widget>`), artifact previews | `<iframe sandbox="allow-scripts">`, per-request 128-bit CSP nonce, `default-src 'none'`, 1-paint theme sync, clamped `[48, 720]` auto-resize, key-bubble, fail-closed `doors` |
| 22 | `<imp-table>` & `<imp-plot>` (`table`, `plot`, + `meter`) | `<imp-meter>`, `<imp-kpi>` | `models.quota` (`Models` + `Slots & Pools`), `models.quota_pill` popover, `swarm.agents` | Virtualized `role="grid"` (`tabular-nums`, sticky header/col, multi-sort, resize, cross-filter, honest `—`), zero-dep SVG/Canvas `<imp-plot>` (`line`/`area`/`barX`/`ruleX`/`ruleY` + `t` a11y table), `role="meter"` threshold/pace bar |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

*Lazy on-demand leaf:* `<imp-canvas-annotator>` (`canvas_annotator.{ts,css}`,
`<= 8 KiB` gz) loads only when the user opens `Feedback` with screenshot capture
enabled; provides box, arrow, freehand pen, pixelate-redact, and undo over token
colors.

--------------------------------------------------------------------------------

## 2. `packages/workbench` Widgets & Strict 3-Shortcut Keymap

### 2.1 Plugin Topology & Boundary

```text
packages/workbench/
├── Cargo.toml                        # impromptu_workbench — depends ONLY on impromptu_core
├── plugin.toml                       # name = "workbench"; declares widgets, default layout, settings endpoints/commands, [config_schema]
├── README.md
├── src/
│   ├── lib.rs                        # pub struct Workbench (0 *Plugin suffix); in-proc/out-of-process core::rpc entrypoint
│   └── settings.rs                   # Schema rollup + provenance + comment-preserving sparse toml_edit patcher (packages/services/src/settings_patch.rs)
└── ui/
    ├── topbar.{ts,css}               # workbench.topbar    — top strip (inline-start `←` Back + breadcrumb + trailing actions/status/refresh/feedback)
    ├── bottombar.{ts,css}            # workbench.bottombar — unified view-only nav (rail >=600px, mobile grid <600px) + omnibox host
    ├── omnibox.{ts,css}              # workbench.omnibox   — persistent target-aware Omni/Thread composer + @ & / command bar
    ├── feedback.{ts,css}             # workbench.feedback  — silent capture + quick annotate + submit to packages/feedback
    ├── settings.{ts,css}             # workbench.settings  — unified rolled-up core + plugin Settings page
    └── layouts/
        └── default.layout.json       # §1.2 default MVP shell
```

`packages/workbench` MUST NOT import `packages/models`, `packages/swarm`,
`packages/feedback`, or `packages/telemetry` in Rust or TypeScript. Cross-plugin
integration happens strictly through three generic `clients/web/core` registries
(`ChromeSlotContribution`, `OmniboxProvider`, and `core.dispatch` commands) plus
Store state.

### 2.2 `workbench.topbar` & `workbench.bottombar` — Icon-Only Eyes-Top / Hands-Bottom Chrome

```ts
// Declared in plugin.toml [[chrome]] and mirrored in clients/web/core/widgets.ts
export type ChromeRegion = 'top-status' | 'bottom-nav' | 'bottom-actions';

export interface ChromeIndicator {
  readonly tone: 'neutral' | 'accent' | 'ok' | 'warn' | 'danger';
  readonly glyph?: 'dot' | 'triangle' | 'ring'; // filled ● (danger), ▲ (warn), ◌ (stale/ring) — CVD-safe shape redundancy
  readonly gauge?: number | null;               // optional 0..100 radial [data-imp-dial] % (null -> —); replaces static icon & suppresses primary count badge
  readonly sprite?: () => SVGSVGElement;        // optional 18x18 token-styled animated SVG (used by swarm.agents_pet cat glyph)
  readonly tooltip: string;                     // concise hover/focus readout, e.g. 'Quota · warning (18% left)' or 'Agents · 6 working'
  readonly ariaLabel: string;                   // complete screen-reader readout (mandatory — all chrome slots are icon-only)
}

export interface ChromeSlotContribution {
  readonly id: 'quota' | 'agents' | 'back' | 'chat' | 'feedback' | 'settings' | `${string}.${string}`;
  readonly plugin: string;
  readonly region: ChromeRegion;
  readonly order: number;                       // top-status: quota=10, agents=20 | bottom-nav: back=10, chat=20 | bottom-actions: feedback=90, settings=100
  readonly icon: string;                        // 1.5px stroke <imp-icon> registry name
  readonly label?: string;                      // optional concise single-line label in expanded vertical rail (defaults to ariaLabel)
  readonly ariaLabel: string;                   // default accessible name + <imp-tooltip> label
  readonly disabled?: ReadonlySignal<boolean>;  // e.g. `back` stays mounted disabled/muted at root -> 0px shift
  readonly action:
    | { readonly kind: 'view'; readonly viewId: string }
    | { readonly kind: 'command'; readonly commandId: string };
  readonly indicator?: ReadonlySignal<ChromeIndicator | null>;
  readonly renderPopover?: (root: HTMLElement, ctx: { readonly close: () => void; readonly signal: AbortSignal }) => void;
}
```

**Exact default icon-only chrome slots (`2` passive top-right + `4` active
bottom = `6` total, `0` visible text labels):**

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Slot `id` | Region / `order` | Contributing Plugin | Icon Glyph (Icon-Only) | Live State Visual | Click Action | `aria-label` / Tooltip / Popover |
|---|---|---|---|---|---|---|
| `quota` | `top-status` / `10` | `packages/models` (`models.quota_pill`) | Gauge / quota icon (quiet muted when `ok`/unmetered; `0` text) | CVD-safe `▲` (`warn`), `●` (`danger`), or `◌` (`stale`) marker on icon | `param.view = 'quota'` | Dynamic `aria-label` + tooltip + hover/`ArrowDown` at-risk pools popover (`<= 5` rows, click deep-links pool) |
| `agents` | `top-status` / `20` | `packages/swarm` (`swarm.agents_pet`) | Animated cat pet glyph (token-styled `18×18` SVG; `0` text) | 4-mood cat animation (`sleeping`, `idle`, `working`, `attention` w/ CVD-safe `warn`/`danger` pip; static pose under `prefers-reduced-motion`) | `param.view = 'agents'` | Dynamic `aria-label` (e.g. `Agents, 6 working`) + tooltip + hover/`ArrowDown` fleet summary popover |
| `back` | `#pane-topbar` inline-start *(manifest `bottom-nav` / `10`; no `data-slot-id`)* | `packages/workbench` | `arrow-left` (`←`, RTL-mirrored) | Muted & `disabled` at root (stays mounted before breadcrumb for `0 px` horizontal shift); active when `canGoBack` | `dispatch('workbench.nav.back')` | `Back` (`placement="bottom-start"` tooltip; pops history or unwinds open detail) |
| `chat` | `bottom-nav` / `20` | `packages/swarm` *(falls back to solo Omni-Chat if `swarm` disabled)* | Rounded `message-circle` speech bubble | Active highlight (`aria-current="page"`) on `view === 'chat'`; combined unread mentions + viewer-waiting `M + W` (`warn` `solid`, `top-end`, `data-kind="attention"`, plain numeric without `@`, capped at `99+`), soft unread fallback when `M + W === 0` | `param.view = 'chat'` | `Chat` tooltip (dynamic `aria-label` with separate mentions, waiting, and unread counts) |
| `feedback` | `bottom-actions` / `90` | `packages/workbench` (`workbench.feedback`) | `message-square-warning` (speech bubble with `!` — never a flag) | Quiet dot only if an offline feedback submission is queued | `dispatch('workbench.feedback.open')` | `Send feedback` + `<imp-kbd>Mod+Shift+f</imp-kbd>` |
| `settings` | `bottom-actions` / `100` | `packages/workbench` (`workbench.settings`) | `settings` (gear) | Quiet amber dot only when `pending_restart_keys.length > 0` | `param.view = 'settings'` | `Settings` (or `Settings · restart pending`) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**Shared topbar Back control (`#imp-wb-btn-back`):** Because Back is navigation
history rather than a view, `mountWorkbenchTopbar` mounts a single icon-only
`#imp-wb-btn-back` (`data-part="nav-back"`, `data-action="nav-back"`, no
`data-slot-id`, `arrow-left` mirrored in `dir="rtl"` via `RTL_FLIP_ICONS`,
`aria-label="Back"`, `placement="bottom-start"` `<imp-tooltip>`, `>= 32 px`
desktop / `>= 44 px` coarse and `<= 768 px`) at the inline-start of
`#pane-topbar` immediately before `nav[aria-label="Breadcrumb"]` on every view
and viewport. It stays mounted while disabled (`!canGoBack`, `0 px` breadcrumb
shift, tooltip suppressed), dispatches `workbench.nav.back`, and moves focus off
itself when disabling while focused (yielding to `goBack()` origin focus
restoration and never focusing an editable input). `'back'` stays reserved in
`BUILTIN_NAV_IDS` so no plugin slot can re-inject it into `workbench.nav`.

**Responsive vertical navigation rail (`#pane-rail`):** At
`>= 600 px` (`RAIL_BREAKPOINT_PX`), the unified view-only navigation cluster
(`workbench.nav`: primary plugin slots, action slots, trailing `settings`)
mounts in
the full-height vertical inline-start `#pane-rail` (`grid-row: 1 / 4`,
`y === 0` to `innerHeight`, absorbing `--imp-inset-top` and
`--imp-inset-bottom`, with the bottom inset dropped on `data-kb-open`) bounded
by a continuous `border-inline-end` hairline
(`var(--imp-border-width) solid var(--imp-border-subtle)`). While
`#shell[data-widget='workbench.shell'][data-has-rail-start]` is active,
`#pane-topbar` and `#pane-bottombar` dock to the inline-end side of `#pane-rail`
(`grid-column: 2 / -1`, `padding-inline-start: 0`) so `#pane-topbar`'s start
edge, breadcrumbs, and `border-block-end` terminate flush against `#pane-rail`
in both LTR and RTL without double-counting the inline-start safe-area inset or
bleeding a horizontal border across the rail (generic `<imp-shell>` slot
defaults remain unchanged). On desktop viewports
(`>= 1024 px`, `RAIL_EXPAND_BREAKPOINT_PX`), `#pane-rail` defaults to expanded
(`12rem` / `192 px` plus inline-start safe-area inset) with each item's icon
and corner badges anchored in a fixed collapsed-width start column beside a
single-line ellipsized `[data-part="nav-label"]` (`label ?? ariaLabel`,
`aria-hidden="true"`), suppressing duplicate `<imp-tooltip>` hints on labeled
nav items while labels are visible (keeping hover `<imp-popover>` summaries,
popover-internal tooltips, and the icon-only rail toggle's tooltip active). On
tablet/narrow rail viewports (`600..1023 px`), `#pane-rail` defaults to the
compact icon-only strip with `placement="end"` tooltips; on phone viewports
(`< 600 px`), navigation stays in the unchanged icon-only bottom grid with
`placement="top"` tooltips, `#pane-topbar` spans full viewport width with
safe-area padding, and `#pane-rail` plus `#imp-wb-rail-toggle` are `hidden` and
`inert`. A compact icon-only hamburger toggle button (`#imp-wb-rail-toggle`,
`data-part="rail-toggle"`, non-RTL-flipped `menu` glyph, no `data-slot-id`,
`aria-expanded`, `aria-controls="imp-wb-nav"`, `aria-label` and
`placement="end"` tooltip `Collapse navigation` / `Expand navigation`,
`>= 32 px` desktop / `>= 44 px` coarse and `<= 768 px`) stays pinned in a top
header (`.imp-wb-rail-header`, `data-part="rail-header"`) directly above the
scrolling `#imp-wb-nav` / first view slot, centered in `--_rail-icon-col`
(`0 px` inline/block shift across expand/collapse) and vertically centered to
`#pane-topbar`'s Back button and breadcrumb row. It sits outside the `<nav>`
roving ring
(preserving `[data-slot-id]` order and `End -> settings`) and dispatches
`workbench.nav.toggle_rail` (also exposed in `?`/`/` omnibox and `/layout rail`,
with zero new default keyboard chords).
Desktop collapse state persists across reloads via
`state.local('persisted', 'workbench.nav.rail_collapsed.v1')` paired with an
instance-scoped `wbStorageKey(instanceId, 'rail')` first-frame boot hint (both
wiped on `purgeInstance`, `CLS <= 0.01`); tablet expansion stays session-local
so crossing or toggling at `600..1023 px` or `< 600 px` never overwrites the
desktop preference.

**Shared navigation bar customization & mobile overflow
(`#imp-wb-nav-customize`):** One shared, ordered `WorkbenchNavLayout`
(`{ pinned, unpinned }`, collapsing to `null` when equal to default `nav_order`)
governs both `#pane-rail` (expanded and collapsed) and the horizontal mobile
bottom bar across all enabled `[[ui.pages]]` (`nav = "primary" | "actions" |
"none"` and promoted `v_<slug>` pages), with zero hardcoded sibling page IDs
(G8). `Back` remains strictly in `#pane-topbar` (never a nav slot) and
`#imp-wb-rail-toggle` stays anchored and non-draggable.
Overrides persist per `(instanceId, principalHash, storeId)` in
`state.local('persisted', 'workbench.nav.layout.v1')` paired with a synchronous
`wbStorageKey(instanceId, 'nav:<ph>:<sid>')` boot hint for zero-flash reloads,
sync live across same-scope tabs (`BroadcastChannel` + `storage` events), omit
disabled plugins without dropping their saved slot, insert newly installed
`primary`/`actions` pages at their default slot, and wipe in `<= 100 ms` on
sign-out, auth expiry, store-UID rotation, and `purgeInstance`. Users rearrange,
unpin, add, or reset views with `0 ms` apply + `Undo` (`createWorkingToasts` +
`undoStack`) via direct desktop pointer drag and mobile touch long-press
drag/edit mode (`attachDrag` + `attachLongPress`, dashed `[data-editing="true"]`
outlines with no persistent edit-mode toolbar strip, compositor `translate3d`,
`0 ms` reduced motion, `<= 20 px` OS edge guard, automatic dismissal on release,
`Escape`, `pointercancel`, `blur`/`visibilitychange`, keyboard collapse, mode
switch, or opening `Customize`/`More`, post-drop click suppression, `80 ms`
hover-prefetch preserved),
including drag-off-bar-and-hold removal in customize/edit mode (mobile and rail,
with `touch-action: none`, `user-select: none`, and `-webkit-touch-callout:
none` on resting horizontal bars and `[data-editing="true"]` while keeping idle
vertical rail `touch-action: pan-y` scroll) and direct desktop/tablet rail
pointer drag (forgiving initial inward jitter; perpendicular pull `>= 40 px`
past the bar edge with `24 px` hysteresis shows `Hold to remove` immediately and
after `450 ms` arms a floating top-layer `Remove` cue, haptic tick,
announcement, and gap collapse; release commits non-destructive unpin +
exact-slot `Undo`, sliding back or cancelling disarms, and `!canUnpin` shows
`Keep 1` and snaps back),
RTL-aware focused `Alt+Arrow`, lazy `<imp-menu>` (preserving `Shift+right-click`
native menus), the always-reachable trailing `#imp-wb-nav-customize` button
(`data-part="nav-customize"`, no `data-slot-id`, own `Tab` stop after the view
roving ring so `End` stays on the last visible view slot), `> Customize
navigation`, or `workbench.nav.{customize,reset,set_pinned,move,reorder}`.
Unpinning keeps the active view rendered and reachable via `/`, `>`, and direct
row activation in the `Customize navigation` picker (which also offers a 1-tap
`Edit bar` action to dismiss the overlay and enter strip-free bar drag/remove
mode, exiting on drag/tap release, outside tap, `Escape`, `blur`, hidden
visibility, or reopening `Customize`/`More`) while enforcing `>= 1` pinned view:
every `Pinned` and `Available` item pairs an interactive
`<imp-row data-action="nav-open">` (`selected` and `aria-current="page"` when
active; exits edit mode, closes the overlay, and navigates without pinning)
with sibling trailing reorder/`pin-off`/`pin` buttons (zero nested
interactives). On compact horizontal bars (`<= 768 px`),
`resolveMobileNavCapacity` bounds slots to `clamp(floor(availPx / 44), 2, 8)`
so every hit area stays `>= 44×44 px` with `0 px` overflow; excess pinned views
fold into `#imp-wb-nav-customize` as `More` (`more-horizontal`, active highlight
plus aggregated unread/attention/indicator badge or pip), opening a lazy
`<imp-sheet>` (or `<imp-popover>` on desktop) with overflowed `<imp-row>` items,
a separate `Available` section (`data-part="nav-more-available"`, hidden when
empty, excluded from `data-nav-overflow-id` and overflow count/badge rollups)
for one-tap access to unpinned views without pinning, and a `Customize
navigation` entry. Plugins consume the same `0 ms` pin/unpin and
cross-surface drag-to-nav contract (`NavHost` in `clients/web/core/mount.ts`) through
`wb.nav` / `pluginHost.nav`: `beginDrop(pageId, signal?)` shares
`resolveNavDropSlot` with in-bar reorder to highlight the active `#pane-rail` or
`#pane-bottombar` and paint a live `translate3d` insertion-slot indicator (LTR
and RTL, vertical and horizontal, plus trailing mobile `More` drop), while
`setPinned(pageId, pinned, { index, provisional, commit, silent })` atomically
pins or reorders at an exact slot with optional optimistic provisional page
placement, owner-scoped `onPin` server `page_nav` sync, `Undo` restoring the
exact prior layout and promotion/`page_nav`, and rollback on failure without
cross-plugin UI imports.

**Standardized CRUD creation actions (`#pane-topbar`):** Every CRUD page
publishes its primary create control into `#pane-topbar` via
`imp-workbench-view-actions` with `role: 'create'`, canonical icon-only
`icon: 'plus'`, `ariaLabel: 'New <entity>'`, `title: 'New <entity>'`,
`hasPopup` (default `'dialog'`; pass `null` for inline focus), optional
`onPointerDown` lazy-dialog prefetch, and `disabled: true` offline when creation
requires the server or an agent (outbox-backed creators such as `tasks` stay
enabled). `workbench.topbar` orders actions as `[...other, ...create,
...refresh]` by default so `+` sits immediately inline-start (left in LTR, right
in RTL) of the visible refresh button — either a view-supplied `role: 'refresh'`
/ `refresh-cw` action (which hides shell `reload-ui` unless an update is ready,
preventing duplicate adjacent refresh icons) or shell `reload-ui` (anchoring
`[data-part="view-actions"]` before `reload-ui` when `top-status` slots or the
instance switcher are visible, while keeping `#imp-wb-feedback-btn` trailing).
Inside `workbench.shell`, CRUD pages hide any duplicate in-page header
`New <x>` / refresh buttons and strip their `data-action` hooks (keeping
empty-state CTAs); standalone mounts keep icon-only `[plus, refresh]` in the
same order. Stacked mobile detail views clear `role: 'create'` actions and
restore them on return. Users may move or reorder a page's create button
(`'start' | 'before-refresh' | 'after-refresh'`, default `'before-refresh'`,
plus custom `order`) via right-click or touch long-press `<imp-menu>`, focused
`Alt+ArrowLeft`/`Alt+ArrowRight`, or `workbench.actions.{move_create,reset}`
(`0 ms` apply + `Undo` toast and `undoStack`). Overrides persist per
`(instanceId, principalHash, storeId)` in
`state.local('persisted', 'workbench.topbar.action_layout.v1')` plus a
`wbStorageKey(instanceId, 'actions:<ph>:<sid>')` boot hint, and wipe on
sign-out, auth expiry, store-UID rotation, and `purgeInstance`.

**Hard invariants:**

1.  **Zero coupling & graceful disable:** Disabling
    `[plugins.models].enabled = false` omits `quota` (zero error; `?view=quota`
    shows `<imp-state-card state="empty">` linking to `Settings`). Disabling
    `[plugins.swarm].enabled = false` omits `agents` and continues serving solo
    Omni-Chat in `chat`. Disabling `[plugins.feedback].enabled = false` with no
    `[ui.feedback].script` disables `feedback` cleanly (preserving the 4-slot
    mobile grid alignment; pressing `Mod+Shift+f` surfaces a quiet
    `Feedback disabled · Open Settings` `<imp-toast>`, never a silent no-op or
    `500`). Third-party plugins never silently add default chrome icons unless
    explicitly enabled in `config.toml` or a custom layout; their views remain
    immediately reachable via `/` in `workbench.omnibox`.
2.  **Navigation, mobile `repeat(4, 1fr)` grid & keyboard collapse:** Active
    view icon sets `aria-current="page"` and `data-active="true"`. Clicking
    top-right `quota` or `agents` ALWAYS switches to `Quota` or `Agents`
    immediately (never hijacked by hover tooltip/popover);
    `ArrowLeft`/`ArrowRight` roves across each bar and `ArrowDown` opens a
    slot's keyboard-inspectable popover (`Escape` restores focus). On
    `< 768 px`, the 4 bottom icon controls (`back`, `chat`, `feedback`,
    `settings`) sit in a `grid-template-columns: repeat(4, 1fr)` row below the
    Omnibox with centered `>= 44×44 px` touch hit targets and
    `padding-bottom: env(safe-area-inset-bottom)`, hiding (`inert`) whenever
    `--imp-inset-kb >= kbThreshold` (default `80 px`) so the Omnibox rests flush
    on the virtual keyboard (while `0 < --imp-inset-kb < kbThreshold`,
    `[data-slot="bottombar"]` subtracts `--imp-inset-kb` from the safe-area chin
    and tucks the bottom nav row behind the keyboard so the Omnibox settles
    without snapping upward).
    Submitting a message from a focused docked `<imp-omnibox>` or
    `<imp-composer>` (`Enter`, `Mod+Enter`, or clicking/tapping Send, including
    markdown, attachment-only, thread reply, pre-upgrade stub replay, and
    flushed pending sends) preserves focus and caret with zero blur frames on
    desktop/tablet or fine-pointer viewports, while blurring the active input
    (and never shifting focus onto Send) on mobile phone coarse-pointer
    viewports (`<= 768 px`) via `settleComposerFocusAfterSend` so the OS soft
    keyboard dismisses cleanly and restores the bottom nav row (`mode="modal"`
    still closes on submit, rejected `ok === false` submits keep draft & focus,
    and unfocused submits never flash or steal focus). On mobile or
    coarse-pointer viewports, `attachKeyboardScrollDismiss` passively blurs a
    focused `<imp-omnibox>` / `<imp-composer>` once on a vertical-dominant
    downward touch drag (`>= 16 px`) or active-gesture downward `scrollTop`
    advance outside the composer, bottombar, popups, attachment tray, dialogs,
    and `<= 20 px` OS edges — without arming pull-to-refresh or reacting to
    programmatic/SSE or desktop wheel scrolling.
3.  **Desktop floating omnibox (`> 768 px`):** When `#pane-rail` is visible at
    `@media (width > 768px)`, `#pane-bottombar` overlays the bottom of
    `<imp-shell>`'s `grid-row: 2` (`align-self: end`,
    `z-index: var(--imp-z-float)`, transparent background, no top border or
    `::after` bleed skirt, `pointer-events: none`, and `var(--imp-space-3)`
    bottom inset) so full-width views, split panes, and split dividers extend to
    the bottom viewport edge and flanking regions receive click, hover, and
    wheel events directly. Only the centered `<= var(--imp-measure)` omnibox
    capsule (`--imp-surface-overlay`, `--imp-shadow-2`), opaque elevated
    `.imp-wb-omnibox-meta` strip (attachments, hints, pending send, dictation
    status), and open `[popover]` surfaces restore `pointer-events: auto`
    (active view filters mount inline in `#pane-topbar` before
    `.imp-wb-topbar-right` for `0 px` added vertical height, folding
    shortcut-only filters into matching visible pressed
    `BreadcrumbBadgeAction.filterKey` header badges via
    `data-filter-merged="true"`).
    `ImpShell.measure()` detects `[data-slot="main"]` extending behind
    `[data-slot="bottombar"]` and publishes the live unabsorbed overlap into
    `--imp-reserve-bottom` inside `main` (excluding `--imp-inset-kb`, keeping
    `[data-slot="drawer"]` and docked `<= 768 px` viewports at `0 px` overlap)
    so every view scroller, split detail pane, thread activity bar, jump pill,
    approval card, and pinned `<imp-feed>`/`<imp-scroll>` tail clears the
    floating capsule as it grows.
4.  **Shared compact hover / auxiliary-view surface (`[data-imp-aux]`):**
    Base `<imp-popover>` bounds its single grid column with
    `grid-template-columns: minmax(0, 1fr)` and `min-inline-size: 0` children,
    clamps placement to `safeWorkRect` intersected with `visualViewport` minus
    any enclosing `[data-slot="rail"]` (`clampPopoverSafeRect`, re-placed on
    `imp-safe-rect-change`), and suppresses hover/focus-triggered opens on
    coarse-only touch (`(any-hover: none) and (any-pointer: coarse)`) while
    preserving `ArrowDown` open and `Escape` close/focus-restore. View hover
    overlays (`models.quota_pill`, `swarm.agents_pet`, and generic
    `renderPopover` slots via `attachSlotAuxPopover`) share
    `[data-imp-aux="hover"]` (also styled for standalone `glance` and `inline`
    cards in `clients/web/components/{popover,list,row,meter}.css`):
    `min(20rem, calc(100dvi - var(--imp-space-4)))` width, `0` outer padding,
    `scrollbar-gutter: auto`, pinned `data-aux="header"`, optional
    `data-aux="summary"` (`kpi` + `sub`), bounded `imp-list` of `<= 40 px`
    desktop (`>= 44 px` coarse) hairline `imp-row`s (`main`/`metric` slots,
    `>= 11 px` text, `tabular-nums`, ellipsis), `data-aux="empty"`/`body`, and
    a single-row `data-aux="footer"` (`meta` + actions). Placement resolves via
    `resolveAuxPlacement` (`end-start` on start rail, `start-start` on end
    rail, `top` on bottombar, `bottom-end` on topbar), with at most one
    non-nested nav popover open at a time (`attachExclusivePopovers`).
    Declarative `[[ui.pages.aux_views]]` (§7.2) mount through the single lazy,
    domain-free `packages/workbench/ui/aux_views.ts` host (`mountAuxView`,
    excluded from `boot.js`/`index.js` for `0 B` / `0` requests on cold root
    boot), enforcing `max-inline-size: 20rem` across `hover`, `glance`, and
    `inline`, `<= 5` keyed `preserveDom` rows, `'—'` honesty, warm handoff
    (`140 ms` when a sibling nav popover is open, `220 ms` cold, coexisting with
    `80 ms` nav-chunk dwell prefetch), inline-end arrow open (`ArrowRight` LTR /
    `ArrowLeft` RTL on vertical rail, `ArrowDown` horizontal), instant dismiss
    on click/`Escape`/pointer-leave, and non-recursive `[data-imp-aux-host]`
    guards.

### 2.3 `workbench.omnibox` — Deterministic Omni/Thread Targeting, Drafts, `@`/`/` & Optimistic Send

```ts
export type OmniboxTarget =
  | { readonly kind: 'thread'; readonly threadId: string; readonly shortId: string }
  | { readonly kind: 'omni' };

export interface OmniboxDraft {
  readonly text: string;
  readonly attachments: readonly { readonly blobId: string; readonly name: string; readonly mime: string; readonly size: number }[];
  readonly selectionStart: number;
  readonly selectionEnd: number;
  readonly updatedMs: number;
}

export function targetKey(t: OmniboxTarget): string {
  return t.kind === 'thread' ? `thread:${t.threadId}` : 'omni';
}
```

#### Deterministic Target Resolution (`resolveOmniboxTarget`)

Workbench first scopes `detailParam` and `scopeParam` generically to
`view === activeComposer.targetPageId` (`resolveComposerRouteScope`, zero
hardcoded sibling page IDs), then resolves the target and outbound route with
**strict total ordering**:

1.  **Explicit channel override (any view, stays on current view):** Leading
    `><channel> <message>` (no space after `>`) or `channel:<name> <message>`
    (also right after an active `getContextPrefill` such as `@agent `),
    case-insensitive across `main`, user, and visible `imp::*` plugin channels
    from `composer.getChannels()`, strips the directive and promotes a known
    channel into `<imp-omnibox>`'s removable `> <channel> ×` target chip (also
    via `Tab` on a `>` channel row or clicking the query-scoped
    `Post to > <channel>` row). Overrides open threads, open tasks, and
    secondary channels (including `>main <msg>` and attachment-only sends),
    persists `channelOverride` across `DraftStore` / `/?view=drafts` resume,
    deferred uploads (`pendingSendByKey`), `swarm.message.send`, and fallback
    `reply.send` (`POST /api/reply` `channel`), and clears via `×`,
    `clear-target`, or `Backspace` at caret `0` without losing typed text.
    Unknown/hidden channels fail closed with an inline hint (keeping the draft
    intact; `resolveSendChannel` throws instead of falling back to `main`).
    Bare `><channel>` + `Enter` (no trailing message or attachments) still
    navigates; `> ` queries/Markdown blockquotes and matching multi-word `>`
    destinations stay in `>` Go mode.
2.  **Explicit target dismissal (`chipDismissedToOmni === true`):** Set via
    `clear-target` when no channel override chip is active; resolves to
    `{ kind: 'omni' }` (active channel on `composer.targetPageId`, explicit
    `channel: 'main'` on all other views). Cleared automatically when opening a
    detail thread or task.
3.  **Visibly open replyable split detail (`detailParam === 'task'`, or any
    split page hook registering `detailReplyCommandId` and passing optional
    `canReplyDetail(params)`):** Resolves to
    `{ kind: 'task', taskId, threadId, shortId }` (keyed per detail ID) and
    dispatches to `detailReplyCommandId` (or fallback `reply.send`); list-only,
    non-replyable, or dismissed sends post to `main`.
4.  **Visibly open reply thread (`view === composer.targetPageId` and
    `detailParam !== ''`):** Resolves to `{ kind: 'thread', threadId, shortId }`
    with the inline thread chip kept hidden and `Reply · …` placeholder.
5.  **Default (`omni`):** On `composer.targetPageId`, posts to the currently
    viewed channel (`drafts['omni']` for `main`, `drafts['channel:<id>']` for a
    secondary channel). On every other view (including `getContextPrefill`
    `@agent ` panes and promoted `v_<slug>` pages), ignores any hidden
    in-session `thread` or `scopeParam`/`activeChannel`, loads `drafts['omni']`,
    and sends with explicit `channel: 'main'` and `replyTo` omitted (preserving
    `view:<slug>`).

#### Transition & Edge-Case Matrix (Normative)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| User Action | Before (`view`, `target`) | After (`view`, `target`) | Draft Behavior |
|---|---|---|---|
| Cold boot (main, no thread) | — | `chat`, `omni` (`main`) | Restores `drafts['omni']` from IDB in `0` RTT |
| Click reply on `msg-42` in Chat | `chat`, `omni` | `chat`, `thread` (`msg-42`) | Flushes `drafts['omni']` (or `drafts['channel:<id>']`); loads `drafts['thread:msg-42']` |
| Press `Esc` or `←` Back (closes thread) | `chat`, `thread` (`msg-42`) | `chat`, `omni` (active channel) | Flushes `drafts['thread:msg-42']`; restores `drafts['omni']` (or `drafts['channel:<id>']`) |
| Switch `Chat` → any non-Chat view (`Quota`, `Agents`, `Settings`, `v_<slug>`, …) | `chat` (`channel=ops`, `thread=msg-42`) | other view, `omni` (`channel: 'main'`) | Flushes & preserves `drafts['thread:msg-42']` and `drafts['channel:ops']`; loads `drafts['omni']` |
| Type `><ch> ` / `channel:<ch> `, `Tab` on `>` channel, or pick `Post to > <ch>` | any view, any target | same view, removable `> <ch> ×` override | Strips prefix; saves `channelOverride` on active non-empty draft (restored on `/?view=drafts` resume) |
| Click `×` on `> <ch> ×` (or `Backspace` at caret `0`) | any view, `> <ch> ×` override | same view, view's default target | Clears `channelOverride` only; preserves typed message text and attachments |
| Dispatch `clear-target` without channel override | `chat` `thread` or `tasks` `task` | same view, `omni` (`chipDismissedToOmni = true`) | Preserves `drafts['thread:*']` / `drafts['task:*']`; loads active channel or `main` (`drafts['omni']`) |
| Open reply on `msg-99` after dismissal | `chat`, `omni` | `chat`, `thread` (`chipDismissedToOmni = false`) | Flushes `drafts['omni']`; loads `drafts['thread:msg-99']` |
| Target root message deleted remotely | any, `thread` (`msg-42`) | same, `omni` + quiet toast `Thread removed — switched to Chat` | Unsent `drafts['thread:msg-42']` retained in IDB + 1-tap `Copy draft` in toast |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

#### Inline `@agent`, `>` Go & `/` Command Modes

1.  **`@<query>` agent & role mentions (`swarm.omnibox.mentions` provider):**
    Triggers at input start or after whitespace/punctuation
    (`/(?:^|[\s(])@([a-z0-9_:-]*)$/i`). Opens upward virtualized completion list
    showing matching online agents first (avatar, `@id`, role, live `<imp-dot>`
    status), then offline agents, then `@role:<role>` targets. Accepting inserts
    `@<id> `. On submit, recipient notifications (`to` / `agents_to_notify`) and
    Store graph `mentions` edges are extracted strictly from `@<id>` tokens
    still present in the final submitted text (outside fenced code blocks and
    inline backticks) — deleting an `@mention` before pressing `Enter` never
    ghost-notifies that agent.
2.  **`/<query>` command mode (built-in `core/dispatch` provider + plugin
    providers):** When input starts with `/` (no leading space) and has no
    newline, omnibox enters command mode: a `/` mode indicator highlights, and
    the upward `<imp-omnibox>` list shows matching active `CommandSpec`s
    (filtered by `when` and `doors.can()`, ranked by prefix/word-boundary
    match + persisted frecency, displaying `<imp-kbd>` only for commands with an
    active binding and a confirmation badge for `one-way` commands). Core v0
    slash commands:
    -   Navigation: `/chat`, `/back`, `/quota [models|slots]`,
        `/agents [status]`, `/settings [section]`, `/feedback`, `/find <query>`
        (filters Omni-Chat time view by text, `@agent`, tag, or linked node)
    -   Preferences & actions:
        `/theme [default|warm-paper|terminal|light|dark|system]`,
        `/contrast [normal|more]`, `/density [compact|default|comfortable]`,
        `/model [<spec>]` (sets active/default model), `/layout [reset]`,
        `/refresh` (refreshes active surface / triggers `models.refresh`),
        `/mark-read`, `/btw <question>` (isolated read-only side-question
        thread; see `specs/btw-command.md`), `/undo`, `/redo`
    -   Compose slash aliases (`SlashAliasSpec.{compose,multiline,emptyHint}`):
        stay transient across newlines so the parent target's unsent draft is
        preserved, keep focus with `emptyHint` when invoked bare, forward
        active target/channel/`sourceView`/attachments (including deferred
        uploads), and restore the raw `/cmd …` draft on failure without
        posting literal slash text.
    -   Guard against accidental chat leak: Pressing `Enter` on an unrecognized
        `/foo` does NOT post `/foo` to Omni-Chat; it shows a subtle inline hint
        (`Unknown command /foo — Shift+Enter for newline or leading space to
        send literally`). Exiting command mode (`Escape` or deleting `/`) leaves
        the active message target intact.
3.  **`><query>` Go navigation mode (`OmniboxProvider` with
    `triggers: ['>']`):** When at least one `>` provider is registered and input
    starts with `>` (no leading space, no newline; optional whitespace after `>`
    such as `>ops` or `> ops`), omnibox opens the upward Go destination picker
    without clobbering saved composer drafts. `#` stays reserved strictly for
    tags (never channels): Chat channels render with `>` in both the channel
    drawer and Go results (and channel CRUD strips a single accidental leading
    `>`), while canonical bare channel IDs (`main`, `<id>`, `imp::<plugin>`) and
    `channel:<id>` Store tags stay unchanged.
    -   **Plugin-owned destinations (active view first):**
        `workbench.omnibox.go` projects enabled top-level views, layouts
        (boosting active-view parameterized sub-views), and Settings sections;
        `swarm.omnibox.go` contributes visible Chat channels (`main`, user, and
        `imp::*` plugin channels — jumping to `/` or `/?channel=<id>` with
        `thread: ''` from any view) plus Agents status filters and live agents;
        `tasks.omnibox.go` contributes `Global`/`Explore`, status/attention
        queues, and lazily queried top-level container workstreams. Disabling a
        plugin omits its `>` targets cleanly with zero cross-plugin UI imports.
    -   **Selection, frecency & blockquote safety:** Selecting an item (or
        pressing `Enter`) navigates directly, records frecency, and clears the
        transient `>` query (restoring any pre-command draft). Mid-line `>`
        (`x > y`), line-2+ `>`, and multi-line pasted blockquotes never open Go
        mode; pressing `Escape` dismisses the Go popover and keeps it closed
        while the user finishes editing and sends a Markdown `> quote` message
        (re-enabling line-0 `> ` blockquote auto-formatting after `>` →
        `Escape`).
4.  **`#<query>` view-scoped tag mode (`OmniboxProvider` with
    `triggers: ['#']`):** When at least one `#` provider is registered and input
    is a single-line leading `#` or `#<prefix>` (including namespaced tags such
    as `#waiting:me` and `#area:ui`, matched via `isLeadingTagQuery`), omnibox
    opens the upward tag picker scoped strictly to the active view or
    active/targeted Chat thread (with `[data-part="tag-scopes"]` `[Thread]` /
    `[Chat]` switcher chips on visible split views) without clobbering saved
    composer drafts. Channels (`channel`, `plugin_channel`, `channel:*`) never
    appear under `#` (they stay exclusively under `>`).
    -   **View-owned & plugin-extensible tags:** `workbench.omnibox.tags`
        projects the active surface's `PageSearchSource.getTags()` and live item
        tags with live counts and active state (active first — keeping `0`-count
        active tags toggleable — then declared facets, then live tags),
        combining with plugin-owned `triggers: ['#']` `OmniboxProvider`s
        (deduplicated by `tag:<token>`, guarded against `disabledPlugins`, zero
        hardcoded view IDs or cross-plugin UI imports) across Chat, Thread,
        Tasks, Agents, Settings, Flywheel, Quota, and dynamic `[[ui.pages]]`.
    -   **Toggle/stack, frecency & prose safety:** Selecting a tag (or pressing
        `Enter`) applies, stacks, or toggles off that tag through the view's
        canonical filter state and URL params (`?q=`, `?filter=`, `?status=`,
        also toggling off matching active `<imp-filter-box>` shortcuts and bare
        `status:<tag>` tokens), surfaces in the one-tap-clearable
        `[data-part="active-filters"]` strip, records per-scope frecency, and
        clears the transient `#` input (restoring any pre-command draft, as does
        backspacing bare `#`). Inline `?#tag` completion/filtering inside `?`
        search stays unchanged. Markdown headings (`# Heading`), repeated `#`
        (`##`+), spaces after a tag (`#foo bar`), multi-line drafts, and
        mid-token/URL `#` (`a#b`, `https://example.com#anchor`) never open the
        picker; pressing `Escape` dismisses it and keeps it closed (with
        single-character `Backspace`) so literal `#foo` text remains editable
        and sendable.
5.  **Local-authoritative drafts:** Stored in
    `state.local.persisted('workbench.drafts', {})` keyed by
    `targetKey(target)`: `0 ms` signal update on keystroke, `120 ms` debounced
    IndexedDB commit, `BroadcastChannel` multi-tab sync (LWW by `updatedMs`,
    never clobbering a focused or `isComposing` input), bounded to `64`
    non-empty entries (`<= 64 KiB` each; oldest evicted FIFO). Attachments
    (paste or drag-drop images/files up to `9 MiB`) upload immediately as
    content-addressed Store blobs (`POST /api/blobs`) and persist by `blobId`
    reference.
6.  **Optimistic `two-way` send & offline resilience:**
    -   Pressing `Enter` (when `!isComposing && keyCode !== 229`, completion
        popover closed, and trimmed text or attachments non-empty) dispatches
        `swarm.message.send` (carrying optional `replyTo: threadId` for
        `reply_to` Store graph edge on `thread` target) with a fresh 128-bit
        `clientOpId` (`[A-Za-z0-9_-]{22}`).
    -   **Originating-view tag (`view:<slug>`):** At submit time, the omnibox
        (plus in-view task reply forms and Views `requestClass`) snapshots the
        active canonical single-segment view slug (`sourceView` / `source_view`,
        matching `^[a-z](?:[a-z0-9_-]{0,30}[a-z0-9_])?$` including promoted
        `v_<slug>` pages; excluding JS prototype keys, trailing `-`, and
        two-colon `packages/views` namespaces
        `view:{class,slug,collection,surface,workbench,instance,target}:*`)
        synchronously — preserved across deferred-upload `pendingSendByKey`
        flushes, `tasks.reply`, fallback `reply.send` (`POST /api/reply`), and
        offline outbox replay. `packages/swarm` persists it strictly as a single
        `view:<slug>` `Node.tags` entry (no `body` duplication; omitted for
        non-UI/agent `store_reply` and calls without `source_view`; validated
        fail-closed on `POST /api/reply`, `PATCH /api/tasks/{id}`,
        `GET /api/feed?source_view=<slug>`, and `store.commit.before`), projects
        optional `source_view` in `ConversationMessage` and `/api/feed`, and
        indexes exact `#view:<slug>` chat/thread search (with `data-source-view`
        on `.swarm-entry` and no redundant row tag pills).
    -   In the same frame (`<= 16 ms`): clears `drafts[key]`, keeps omnibox
        editable and focused for immediate follow-up messages on desktop (while
        blurring cleanly on mobile `<= 768 px` coarse-pointer viewports to
        dismiss the virtual keyboard with 1-tap re-focus), and mounts an
        optimistic `Pending` row synchronously via `swarm.message.send` /
        `tasks.reply` before awaiting any async attachment staging (`prepare`
        hook on `CommandContext`) or IndexedDB persistence. Cold pre-upgrade
        `omnibox_bar` submits keep text visibly in the composer
        (`preventDefault`) and kick `ensureComposer()` until the full omnibox
        mounts the pending row, and slow channel/thread `/api/feed` hydration
        reveals local pending rows immediately without hiding them behind a
        loader. If sent off `composer.targetPageId` (or redirected via an
        explicit channel
        override), shows a quiet 2.5s `<imp-toast>` (`Sent to <Page> · View` or
        `Sent to > <channel> · View`, jumping to the exact target channel)
        without yanking the user off their current page.
    -   Offline / flaky network: mutations queue in FIFO order in
        `state.pending` (omnibox trailing badge shows `Offline · N queued`),
        auto-drain on `online` / SSE reconnect with server-side `client_op_id`
        deduplication (`0` duplicate messages across retries or server
        restarts), and swap atomically to the confirmed record when the SSE
        delta echoes `clientOpId` (`0` flicker). On non-retryable `4xx` / `409`
        rejection (e.g. policy veto or deleted parent message), the pending row
        flags `Failed` and a 1-tap `Restore draft` restores the exact text +
        attachments into `drafts[key]` (without overwriting any newer text typed
        since — appends cleanly if non-empty).

### 2.4 `workbench.feedback` — Silent Viewport Capture, Quick Annotate & Submit

Replaces `clients/web/components/feedback_{fab,modal}.ts` (`1,898` LOC) and decouples the
generic `<imp-canvas-annotator>` from the `workbench.feedback` dialog (`~320`
LOC):

1.  **Trigger (`workbench.feedback.open`, `Mod+Shift+f` or bottom-bar `Feedback`
    `message-square-warning` `!` icon):**
    -   Snapshots the visible Light DOM **silently before mounting the dialog
        scrim or blurring focused controls** (zero browser screen-capture
        permission prompt, zero flash), opens the dialog immediately without
        blocking on rasterization, and rasterizes the snapshot asynchronously
        after the first paint frame (pruned CSSOM, `min(devicePixelRatio, 2)`,
        capped at `2560 px` max edge, PNG `<= 4 MiB`), masking every
        `[data-secret]` / `input[type="password"]` bounding box with solid
        `--imp-surface-3` (`[REDACTED]`) and substituting opaque `<imp-frame>`
        regions with a clean titled frame placeholder. Submitting while capture
        is still in flight dismisses immediately and awaits the pending PNG in
        the background; removing or canceling aborts it; if rasterization fails
        or times out, the dialog stays usable and allows paste/drop screenshot
        attachment.
    -   Snapshots sanitized `FeedbackContext`: `{ url, view, thread_id,
        focused_pane, viewport: { width, height, dpr, mode }, theme: { id,
        scheme, contrast, density }, ui_version, sync: { phase, last_seq,
        pending_count }, recent_errors }` (bounded 25-entry window
        `error`/`unhandledrejection` ring, every string scrubbed through secret
        redaction; zero form field values or auth headers).
2.  **Annotate & compose (`<imp-dialog>`, `FocusLayer: 'modal'`):**
    -   Initial focus lands on required `Summary` `<imp-input>`
        (`1..MAX_TITLE_CHARS`, placeholder
        `What went wrong or could be better?`), followed by optional `Details`
        `<imp-textarea>` (`<= MAX_BODY_CHARS`),
        `Include screenshot & diagnostics` `<imp-switch>` (default `true`), the
        captured screenshot preview with 1-click inline `<imp-canvas-annotator>`
        tools (`Box`, `Arrow`, `Pen`, `Redact`, `Undo`; 3 high-contrast semantic
        swatches; lazy-loaded on open), paste/drop support for up to
        `MAX_FEEDBACK_IMAGES` (`packages/feedback` limit), and `[Cancel]` +
        primary `[Send Feedback]` (`Mod+Enter` submits from inside dialog).
    -   Accidental-dismiss protection: pressing `Escape` closes immediately when
        clean; when dirty, caches the in-progress
        `{ summary, details, strokes, screenshotBlob }` in
        `state.local.transient('workbench.feedback.draft')` for `10 min` and
        shows a `Draft saved · Reopen` toast (zero annoying "Are you sure?"
        modal-on-modal).
3.  **Submission (`workbench.feedback.submit`, `door: 'two-way'`):**
    -   Encodes annotated PNG (compositing `Redact` regions destructively before
        upload so underlying pixels are unrecoverable), stores attachment(s) as
        content-addressed `UiBlob`s, and submits to `POST /api/feedback`
        (`clients/web/src/api_feedback.rs` →
        `impromptu_feedback::submit_feedback_with_attachments`) carrying
        `client_op_id`.
    -   `packages/feedback` persists the `feedback` node in Store; when the
        decoupled Store-scope `feedback_flywheel` policy group
        (`packages/feedback/plugin.toml`) is enabled with `auto_promote = true`,
        it promotes the feedback node to a `P0` task automatically and resolves
        it when the linked task completes. When `[ui.feedback].script` is
        explicitly configured in user `config.toml`, the opt-in outbound hook
        executes asynchronously with timeout and secret scrubbing.
    -   Offline: queues in `state.pending` (with bounded PNG blob in IDB outbox)
        and drains automatically on reconnect. On ack: closes dialog, restores
        exact prior focus/scroll/omnibox state, and fires `<imp-toast>`
        (`Feedback submitted · <id>`).

### 2.5 Default Keymap (`Mod+1..9`, `Mod+,`, `Mod+Shift+f/p`, `Mod+p`)

#### Built-In Global Bindings (Complete Set — Exact `13`)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Canonical Chord | Apple Display | Linux / Win / ChromeOS | Dispatched Command | `allowInEditable` | Behavior |
|---|---|---|---|---|---|
| `Mod+1`..`Mod+9` | `⌘1`..`⌘9` | `Ctrl+1`..`Ctrl+9` | `views.switch_slot_1`..`9` *(owned by `views`; unbound slot 10 `views.switch_slot_10`; legacy `layout.switch_view*`)* | `true` *(except focus-capture / modal)* | Declared in `packages/views/plugin.toml` (`[[ui.shortcuts]]`) and dispatched via generic `WorkbenchNavHandle.switchSlot(slot)` (`0` sibling IDs in Workbench; unloaded when `views` is disabled/omitted). Navigates immediately (`0 ms`, `preventDefault()`) to the 1-based Nth view in live `resolvedNav.pinned` order (tracking reorder, pin/unpin, promoted views, and enabled plugins). Closes transient `?`/omnibox popups while preserving unsent drafts; no-ops when `N > pinned.length`, already on view `N`, or blocked by a modal/`<imp-confirm-gate>`/inert shell/focus-capture input. |
| `Mod+Comma` | `⌘,` | `Ctrl+,` | `workbench.view.settings` | `true` *(except focus-capture / modal)* | Opens the rolled-up Settings page from any view (idempotent when already on Settings, closes transient `?`/omnibox popups, preserves drafts; editable/unbindable/resettable in Settings → Keyboard Shortcuts) |
| `Mod+Shift+f` | `⌘⇧F` | `Ctrl+Shift+F` | `workbench.feedback.open` | `true` | Captures viewport silently & opens Feedback dialog (if already open, focuses its `Summary` input) |
| `Mod+Shift+p` | `⌘⇧P` | `Ctrl+Shift+P` | `workbench.omnibox.focus` | `true` | Opens the `?` browse palette on an empty draft; otherwise focuses `workbench.omnibox` input at saved caret (if already focused, selects input text) |
| `Mod+p` | `⌘P` | `Ctrl+P` | `workbench.omnibox.input` *(legacy `omnibox.focus`)* | `true` | Focuses `workbench.omnibox` input directly without prefilling `?` (suppresses browser Print; closes open page-search/popup, clears a transient `?` page-search/browse prompt back to the saved draft, preserves non-empty drafts, non-`?` transient input, and caret, and no-ops when the omnibox is `inert` behind a modal) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**Explicitly zero other global bindings by default:**

-   Every shortcut is declared by its owning plugin via `[[ui.shortcuts]]`
    (`packages/workbench/plugin.toml` owns `workbench.omnibox.{focus,input}`,
    `workbench.feedback.open`, `workbench.view.settings`, and default-unbound
    `workbench.shortcuts.help`; `packages/views/plugin.toml` owns
    `views.switch_slot_1..10`) and edited in one place in Settings →
    **Keyboard Shortcuts**, persisting sparsely into
    `[ui.shortcuts.plugins.<plugin>]` (with lossless legacy
    `[ui.shortcuts].bindings` / `open_settings` / `omnibox.focus` /
    `layout.switch_view*` compatibility; `""` unbinds, `views.switch_slot = ""`
    or `layout.switch_view = ""` unbinds all slots wholesale, and user bindings
    displace colliding defaults cleanly). Active slot and Settings chords
    surface only in nav `<imp-tooltip chord>`, `aria-keyshortcuts`, and
    expanded-rail `title` (zero visible numeric badges). Legacy default chords
    `Mod+Shift+a`, `Mod+;`, `Mod+Shift+r`, `Mod+]`, `Mod+[`, `Mod+k`,
    `Mod+Backslash`, `?`, bare `/`, `g *`, and `Space w *` are **not** bound in
    v0 (preserving sacred `Mod+0` zoom reset, `Mod+Shift+r` reload, `Mod+f`
    find-in-page, `Mod+c/v/x/a/z`, and `Space` page scroll).
-   Standard component-local WAI-ARIA keys remain active strictly inside their
    focused component or active focus scope (never as global hotkeys):
    -   `Escape`: dismisses the single topmost transient layer via
        `core/focus.ts` and the §1.4 Workbench ladder (`overlay` / `popover` /
        `confirm-gate` / `dialog` / `drawer` → `omnibox popup` / `?` page search
        → `omnibox / command mode` or non-empty non-filter editable blur →
        `focused detail filter` → `open detail pane` / `ui_construct` →
        `active primary view filter` → empty focused composer blur; no-op at
        unfiltered root).
    -   `Enter` / `Shift+Enter`: submit vs newline in `omnibox` (IME-guarded);
        accept completion when popover item highlighted; activate focused
        button/row; `Mod+Enter` submits open `Feedback` dialog.
    -   `Tab` / `Shift+Tab`: standard landmark & control traversal (trapped only
        inside `modal` / `confirm` layers).
    -   `ArrowUp/Down/Left/Right`, `Home`, `End`, `PageUp/Down`, `Space`: roving
        tabindex in topbar, bottombar, tabs, completion list, `<imp-table>`, and
        `<imp-plot>`; native scroll in `<imp-scroll>`.
    -   `Backspace`: when `omnibox` input is focused, empty (`""`),
        non-composing, and has a removable target chip (`Thread #<shortId>`),
        dismisses chip to `omni`.
-   **`<imp-frame>` keyboard escape hatch:** Focused sandboxed frames forward
    trusted `F6`/`Shift+F6`, platform-gated dynamic host escape chords (default
    `Mod+Comma`, `Mod+Shift+p`, `Mod+Shift+f`, `Mod+p`, and active `Mod+1..9`
    slot chords, synced via `host.init` and `host.chords`), and unhandled
    `Escape` via
    nonced `frame.escape_focus` (`imp-frame-chord`; legacy `imp-frame-key`
    retired) so embedded widgets never trap keyboard focus (WCAG 2.1.2).
-   **Zero-code extensibility via user `config.toml`:** Because `clients/web/core/key.ts`
    runs the full 1–4 stroke prefix-trie engine underneath, users can rebind or
    unbind (`""`) any default key or add any single-stroke or multi-stroke
    chord later in `[ui.shortcuts]` without changing a line of code:

    ```toml
    [ui.shortcuts]
    # Optional user overrides (defaults: focus_omni = "Mod+Shift+p", open_feedback = "Mod+Shift+f")
    bindings = { "workbench.view.chat" = "g c", "workbench.view.quota" = "g q", "workbench.view.agents" = "g a" }
    ```

    `validate_shortcuts` validates every binding against the canonical 1–4
    stroke chord BNF, rejects duplicate `(chord, when)` collisions and bare-key
    `allowInEditable` bindings, accepts legacy `toggle_omni` / `toggle_feedback`
    keys on read without forcing a rewrite, and `<imp-which-key>` lazy-loads
    automatically if `bindings` contains any `>= 2`-stroke sequence.

> **Successor specification (`status: review`):** See
> [`specs/keyboard-shortcuts.md`](./keyboard-shortcuts.md) for the full
> keyboard-complete Workbench philosophy (small base chord set + omnibox
> carrying the long tail), declarative plugin `[[ui.shortcuts]]` contributions,
> plugin-modular sparse user overrides in `config.toml`, and legacy
> `[ui.shortcuts]` subtraction/migration.

--------------------------------------------------------------------------------

## 3. Unified Rolled-Up Settings (`workbench.settings` & Sparse User `config.toml`)

### 3.1 Grounding in Existing Config Architecture & Root-Cause Fixes

Inspection of `HEAD` shows strong reusable foundations alongside four specific
gaps to close:

-   **Existing foundations reused directly:**
    -   `core/src/config.rs` + `packages/services/src/plugin_config.rs`:
        `default_config_path()`
        (`$XDG_CONFIG_HOME/impromptu/config.toml` or
        `~/.config/impromptu/config.toml`), `resolve_config_path()`,
        `write_file_atomic()` (sibling `.tmp.<pid>.<seq>`, `0600` on create,
        atomic `rename`), `set_plugin_groups_enabled()`,
        `set_plugin_group_config()` (with `validate_json_schema`),
        `reject_legacy_plugin_config_keys()`, and
        `materialize_default_plugins_config()` (`state_dir()/imp.default.toml`).
    -   `core/src/{redact,watch}.rs`: zero-dep `redact_secrets()` /
        `redact_json()` (`SENSITIVE_KV_EXACT` + `SENSITIVE_KV_SUFFIXES` +
        PEM/Bearer/URL scrubbers) and `(mtime_ns, len, ino)` stat-cached
        `ConfigWatch<T>` (`1 s` debounce, last-known-good retention).
    -   `core/src/plugin/{manifest.rs, builder.rs, protocol.rs, reload.rs}` +
        `packages/services/src/plugin_host/mod.rs`:
        `PluginManifest.config_schema`,
        `PluginGroupDecl.config_schema`,
        `PluginBuilder::config_schema_for::<C>()` (`schemars::JsonSchema`),
        `HelloReply.config_schema`, `PluginHost::config_schemas()`, pinned-group
        enforcement, and zero-restart `PluginReloadHandle::reload_from_config()`
        (`config/reload` RPC).
    -   `packages/services/src/inspect/dry_run.rs` +
        `imp/src/cli/inspect/collect.rs`: multi-layer
        `build_config_provenance()` + `collect_imp_env_layer()` +
        `collect_cli_layer()`.
    -   `Cargo.toml`: `toml_edit = "0.25"` is already a workspace dependency
        (used across `imp/src/cli/plugin*.rs`).
-   **Four `HEAD` defects resolved:**
    1.  *Comment destruction & default bloat:* `GET /api/config`
        (`clients/web/src/api_config.rs`) merges `merge_runtime_defaults()` into disk
        config, and `POST /api/config` writes the full blob through
        `save_config_json()` → `toml::to_string_pretty()`, wiping
        comments/formatting and persisting every untouched default. Replaced by
        `impromptu_services::settings_patch::patch_user_config_toml()` over
        `toml_edit::DocumentMut`.
    2.  *Bundle-default vs user-config target confusion:* When launched without
        a user `config.toml`, `imp/src/default_config.rs` passes
        `state_dir()/imp.default.toml` (auto-regenerated bundle defaults).
        Settings writes MUST always target `user_config_path` (explicit operator
        `--config <path>`, else `default_config_path()`
        `~/.config/impromptu/config.toml`) and MUST NEVER mutate
        `state_dir()/*.default.toml`.
    3.  *Split schema dialects & duplicated plugin fields in `clients/web/`:*
        `clients/web/src/config.rs` hardcodes flat schemas for `[models]`,
        `[models.policy]`, `[models.retry]`, `[skills]`, `[swarm]`, `[roles]`,
        and `[store]` while `plugin.toml` `[groups.config_schema]` uses JSON
        Schema. Unified into one JSON-Schema-backed `SettingsCatalog` where core
        owns only core sections and each plugin exports its own section(s) +
        group schemas.
    4.  *`[REDACTED]` string round-trip & missing lock badges:*
        `GET /api/settings` replaces `"[REDACTED]"` sentinel strings with opaque
        `secret_state` metadata and attaches exact per-field layer provenance
        (`default | user | role | env | cli`) so CLI/env-locked fields render
        read-only badges and raw secrets never enter the browser DOM, network
        responses, or WebMCP snapshots.

### 3.2 Declarative Settings Schema Contract (Core + Every Loaded Plugin)

Core `imp` (via `schemars::JsonSchema` on typed config structs) and every
discovered plugin (via `[config_schema]` and `[[groups]] [groups.config_schema]`
in `plugin.toml`, or dynamic `HelloReply.config_schema` for runtime-registered
options) export standard JSON Schema Draft 2020-12 objects with uniform
metadata:

```toml
# Example inside packages/swarm/plugin.toml (top-level section + per-group schema)
[config_schema]
type = "object"
additionalProperties = false
"x-section" = "swarm"                     # TOML table path (defaults to "plugins.<name>" or "plugins.<group>")
"x-category" = "swarm"                    # UI category id: appearance | general | models | swarm | plugins
"x-title" = "Swarm"
"x-order" = 40

[config_schema.properties.count]
type = "integer"
minimum = 1
maximum = 128
default = 3
title = "Default worker count"
description = "Number of worker agents launched when no explicit count is specified."
"x-reload" = "hot"                        # "hot" (default) | "restart"

[config_schema.properties.model]
type = ["string", "null"]
default = null
title = "Default swarm model"
description = "Optional model identifier overriding [models].default for swarm workers."
"x-reload" = "hot"
```

```ts
// Rolled-up typed projection served by GET /api/settings and cached in UiState
export type SettingSource = 'default' | 'user' | 'role' | 'env' | 'cli';
export type ReloadMode = 'hot' | 'restart';
export type SettingControlKind =
  | 'boolean' | 'string' | 'secret' | 'integer' | 'number'
  | 'enum' | 'string_list' | 'chord' | 'record_map';

export interface SecretState {
  readonly configured: boolean;
  readonly source: 'none' | 'user' | 'env' | 'cli';
  readonly sourceLabel?: string;             // e.g. 'GEMINI_API_KEY' or 'config.toml' — NEVER a value or prefix/suffix!
}

export interface SettingFieldView {
  readonly path: string;                     // canonical TOML path, e.g. 'ui.theme', 'models.retry.failover_on_429', 'plugins.actor_liveness.ttl_ms'
  readonly key: string;                      // leaf key within section
  readonly title: string;
  readonly description: string;
  readonly owner: { readonly kind: 'core' | 'plugin' | 'group'; readonly id: string; readonly groupKind?: 'capability' | 'policy' | 'adapter' | 'observer'; readonly scope?: 'agent' | 'store'; readonly pinned?: boolean };
  readonly control: SettingControlKind;
  readonly schema: JsonSchema;               // exact validation bounds (type, enum, minimum, maximum, pattern, items, nullable)
  readonly defaultValue: FieldValue;         // null for secret fields
  readonly effectiveValue: FieldValue;       // omitted/null when control === 'secret'
  readonly userValue?: FieldValue;           // present iff explicitly set in user config.toml (omitted when control === 'secret')
  readonly secretState?: SecretState;        // present iff control === 'secret'
  readonly source: SettingSource;            // winning layer in precedence order
  readonly sourceLabel?: string;             // e.g. '--ui-port', 'IMP_STORE_PATH', '[roles.worker]'
  readonly locked: boolean;                  // true when source is 'env' or 'cli', or pinned group toggle, or !file.writable
  readonly modified: boolean;                // true iff key exists in user config.toml (incl. secretState.source === 'user')
  readonly reload: ReloadMode;               // 'hot' | 'restart'
  readonly pendingRestart: boolean;          // true iff reload === 'restart' && effectiveValue !== bootValue
  readonly door: 'two-way' | 'one-way';      // 'one-way' for auth/remote/policy-disable/secret-clear/plugin-paths; 'two-way' otherwise
  readonly advanced?: boolean;
}

export interface SettingsSectionView {
  readonly id: string;                       // TOML table, e.g. 'ui', 'ui.shortcuts', 'models', 'plugins.feedback_flywheel'
  readonly category: 'appearance' | 'general' | 'models' | 'swarm' | 'plugins';
  readonly title: string;
  readonly description?: string;
  readonly order: number;
  readonly plugin?: string;
  readonly enabledField?: SettingFieldView;  // inline [plugins.<name_or_group>].enabled switch for plugin/group sections
  readonly fields: readonly SettingFieldView[];
}

export interface SettingsSnapshot {
  readonly file: {
    readonly path: string;                   // user config.toml path (never state_dir()/*.default.toml)
    readonly exists: boolean;
    readonly writable: boolean;
    readonly baseHash: string;               // SHA-256 hex of raw on-disk bytes (SHA-256("") when !exists)
    readonly overrideCount: number;          // total user-modified leaf keys in user config.toml
  };
  readonly pendingRestartKeys: readonly string[];
  readonly allowRestart: boolean;
  readonly sections: readonly SettingsSectionView[];
  readonly unmodeledSections: readonly string[]; // user config.toml tables from unloaded plugins (preserved untouched, shown read-only)
}
```

**Schema ownership rules:**

1.  **Single source of truth for defaults:** Core sections (`general` root keys,
    `[ui]`, `[ui.shortcuts]`, `[ui.feedback]`, `[upgrade]`) derive defaults and
    types from the exact Rust config structs (`UiConfig`, `ShortcutsConfig`,
    `UiFeedbackTomlConfig`, `UpgradeConfig`). Every plugin owns its own domain
    table (`store` → `[store]`/`[[stores]]`, `models` →
    `[models]`/`[models.policy]`/`[models.retry]`/`[models.entries]` + `gemini`
    & `quota_guard` groups, `swarm` → `[swarm]`/`[roles]` + policy groups,
    `skills` → `[skills]`, `services` → `[tools]`/`[tool_policy]` + `rbac`,
    `feedback` → `feedback` & `feedback_flywheel`, `telemetry`, `tape`,
    `knowledge`, `compaction`, `cron`, `fs`/`safe_fs`,
    `shell`/`safe_shell`/`loop_breaker`, `net`/`safe_net`, `mcp`, `workspace`,
    `workbench`, plus any installed downstream or user plugin). A unit test
    asserts every plugin's `config_schema` defaults match `serde`
    deserialization of `{}`.
2.  **Automatic secret promotion:** Any field with `"x-secret": true` OR whose
    leaf key matches `core/src/redact.rs` `is_sensitive_key_name()`
    (including `api_key`, `auth_token`, `*_token`, `*_secret`, `*_password`,
    `private_key`, `authorization`) is unconditionally forced to
    `control: 'secret'`, hiding raw values in `GET /api/settings`, redacted raw
    TOML preview, `config.updated` events, and WebMCP state.
3.  **One-way guard classification:** Fields that widen network/trust boundaries
    (`ui.allow_remote`, `ui.allow_unauthenticated`, `ui.auth_token`,
    `upgrade.allow_remote`, `upgrade.apply_cmd`, `plugins.paths`, `tools.paths`,
    `tools.env_passthrough`, clearing a secret, or setting `enabled = false` on
    any `groupKind === 'policy'` group) carry `door: 'one-way'` and require
    human `isTrusted` confirmation in `<imp-confirm-gate>`. Non-security
    preferences carry `door: 'two-way'` with instant undo.

### 3.3 Precedence & Comment-Preserving Sparse `toml_edit` Write Contract

**Six-step effective value resolution (lowest → highest, computed by
`build_config_provenance`):** `0: schema default` →
`1: auto-generated bundle default (state_dir()/*.default.toml, read-only)` →
`2: user config.toml (sole write target)` → `3: active [roles.<role>] overlay` →
`4: environment variables (IMP_*, provider *_API_KEY)` → `5: CLI flags (--model,
--ui-port, --state, --timeout, --skills, --principal, --verbose)`.

**Mutation endpoint (`PATCH /api/settings` →
`impromptu_services::settings_patch::patch_user_config_toml`):**

```ts
export type SettingsPatchOp =
  | { readonly op: 'set';   readonly path: string; readonly value: FieldValue }
  | { readonly op: 'unset'; readonly path: string }; // per-field or per-section Reset to default

export interface SettingsPatchRequest {
  readonly clientOpId: string;
  readonly baseHash: string;                 // optimistic concurrency token from SettingsSnapshot.file.baseHash
  readonly ops: readonly SettingsPatchOp[];  // 1..64 atomic ops
  readonly validateOnly?: boolean;
}
```

**Exact atomic write invariants
(`impromptu_services::settings_patch::patch_user_config_toml`):**

1.  **Auth & taint gate:** Rejects unauthenticated, non-admin
    (`require_ui_roster_admin`), and untrusted/tainted requests with `403`.
    Rejects mutations to `pinned` groups (`enabled = false`) and
    `env`/`cli`-locked paths (`op: 'set'`) with `409 E_SETTING_LOCKED` (an
    `op: 'unset'` clearing a shadowed `userValue` under an `env`/`cli` lock IS
    permitted). Secret writes require a browser-originated human request
    (rejected for WebMCP/agent callers).
2.  **Optimistic file-hash CAS:** Acquires the per-path config write mutex,
    reads raw UTF-8 bytes of `user_config_path` (treating `ErrorKind::NotFound`
    as `""`), and verifies `sha256(raw) == req.baseHash`. On mismatch (e.g.
    concurrent edit in `$EDITOR` or another process), returns
    `409 E_CONFIG_CHANGED` with the fresh `SettingsSnapshot` — zero silent
    overwrite.
3.  **Format- & comment-preserving AST edit (`toml_edit::DocumentMut`):**
    -   Parses `raw` into `DocumentMut` (returning `400 E_TOML_SYNTAX` with
        exact line/column if the user's file currently has a hand-edit syntax
        error — zero `.unwrap_or_default()`).
    -   Segments `path` along schema section + key boundaries (handling quoted
        map keys such as `models.entries."gemini:gemini-2.5-pro".timeout_secs`
        without mis-splitting dots).
    -   **`op: 'set'`:**
        -   For `control === 'secret'`: requires non-empty string, rejects
            `"[REDACTED]"` and `"[REDACTED_PRIVATE_KEY]"` literals
            (`400 E_REDACTED_PLACEHOLDER`), and updates only that leaf
            `Item::Value` while preserving its `decor()` (leading whitespace +
            trailing inline `# comment`). Untouched secret keys elsewhere in
            `DocumentMut` remain untouched in place.
        -   For non-secret controls: if
            `canonical_eq(value, field.defaultValue)` (and the field is not
            overriding a differing Layer-1 bundle entry): if the key is absent
            from `DocumentMut`, skips as a **no-op** (never writes untouched
            defaults!); if the key was present in `DocumentMut`, removes it
            cleanly (same as `op: 'unset'`) so setting a field back to its
            default automatically restores sparsity. Otherwise updates the leaf
            `Item::Value` in place, copying `old.decor()` (`prefix` + `suffix`,
            keeping inline `# comment` intact), creating `[section]` with
            implicit parent tables only when missing.
    -   **`op: 'unset'` (Reset):** Removes only the target leaf key from its
        table. Walks ancestor tables bottom-up and prunes a table **iff** it
        contains zero remaining entries AND its `decor()` contains no `#`
        comment lines. If every override is reset and the file had no comments,
        writes a clean `0`-byte (or comment-only) `config.toml` — never deleting
        user header comments.
    -   **Byte-for-byte preservation:** Every untouched section,
        unknown/third-party key, blank line, header comment, inline comment, key
        ordering, hex/underscore literal formatting, and array layout outside
        the mutated leaf node(s) is preserved verbatim (asserted by property &
        golden tests).
4.  **Pre-write full validation:** Merges the candidate `DocumentMut` over
    schema/bundle defaults and validates (a) every mutated field against its
    JSON Schema (`validate_json_schema`), (b) cross-field invariants
    (`validate_combined_config`, `validate_shortcuts` collision check,
    `reject_legacy_plugin_config_keys`, `validate_plugins_group_entries`), and
    (c) full `toml::from_str::<toml::Value>` round-trip on the serialized
    output. On failure (or `validateOnly: true`), zero bytes are written to disk
    and structured `{ path, code, message }` diagnostics return.
5.  **Atomic commit & permissions:** Writes `doc.to_string()` via
    `write_file_atomic` (creates parent `~/.config/impromptu/` if missing, sets
    mode `0600` on newly created `config.toml` and whenever any
    `control === 'secret'` value is written — tightening pre-existing `0644`
    files on Unix so secrets are never world-readable — otherwise preserves
    existing permissions, calling `sync_all()` on the sibling temp file before
    `rename()`).
6.  **Hot-reload vs restart-required propagation:**
    -   Immediately calls `PluginReloadHandle::reload_from_config()` (delivering
        live `config/reload` RPC to every running plugin whose effective config
        or `group_configs` changed — zero process restart), refreshes UI
        theme/density/shortcuts signals, advances `ConfigWatch<T>` consumers,
        and emits `config.updated`
        (`{ base_hash, changed_paths, pending_restart_keys, saved_at_ms }`, zero
        secret values) on SSE so all open browser tabs reconcile in `< 50 ms`.
    -   Recomputes `pendingRestartKeys` by comparing effective values of all
        `reload === 'restart'` keys against the server's immutable boot-time
        snapshot (so changing `ui.port` `7700 -> 7710` flags
        `pendingRestart = true`, and resetting `ui.port` back to `7700` clears
        `pendingRestart = false` immediately!).

### 3.4 `workbench.settings` Page Layout & Interaction

-   **Structure:** Sticky header (`Filter settings…` `<imp-input>`,
    `Modified (N)` `<imp-button>` filter toggle, muted file caption
    `~/.config/impromptu/config.toml · N overrides`, and `View TOML` ghost
    `<imp-button>`) + conditional `Restart required` `<imp-banner tone="warn">`
    (shown only when `pendingRestartKeys.length > 0`, listing modified keys as
    jump links + `[Restart]` `one-way` action when `allowRestart`) and
    conditional conflict banner (always visible above all disclosures) +
    standalone top-level sections (`Remote Access` / `#paired-devices`
    [`section=paired-devices` / `remote-access`, hydrating read-only
    `GET /api/auth/remote-access` status, unified `/pair#code=` *Connect Phone*
    QR pairing, and compact *Paired Devices* rows], `Versions & Updates`
    [`section=versions`, immediately above `Providers`], `Providers`,
    `Notifications & Background Updates` [`section=notifications`, lazy
    `packages/workbench/ui/push_client.ts` showing detected runtime badge
    (`Native app` / `Installed PWA` / `Browser`), permission/status badge,
    `0 ms` optimistic enable/disable toggle with morphing toast + rollback,
    native `e2ee`/`wake` mode selector, and iOS-Safari A2HS / server-disabled
    degradation], `Offline & Storage`) and 5 schema categories (`Appearance &
    Workbench`,
    `General & Runtime`, `Models & Routing`, `Swarm & Agents`, `Plugins`).
-   **Hierarchical default-collapsed disclosures & lazy mounting:** All L1
    categories and standalone sections start collapsed as single-row hairline
    disclosures (`createSettingsDisclosure`: `aria-expanded`, `aria-controls`,
    LTR/RTL-mirrored chevron, compact `On`/`Off`, update, modified, and
    rolled-up count cues; `<= 40 px` desktop, `>= 44 px` coarse). Expanding L1
    mounts only collapsed L2 section headers (or provider cards / version rows);
    expanding L2 mounts its direct rows (chunked for large sections) while
    keeping L3+ nested sub-groups (same-category/same-plugin dotted-`id` child
    sections excluding the bare `plugins` host, shared dotted field-key
    sub-prefixes of size `>= 2`, `Advanced` fields when non-advanced rows also
    exist, and provider setup guides) collapsed until opened. Collapsed levels
    mount zero field rows, zero `IntersectionObserver` targets, zero device-row
    DOM, and defer `Versions & Updates` row DOM / `GET /api/version`,
    `Providers` row DOM / `GET /api/plugins/setup` (plus importing
    `provider_onboarding.js` when not pre-warmed via `providerModule`, serving
    the 7 independent **Harness & Model Providers** sections: Claude, Codex,
    Gemini, AGY, OpenCode, Muse, and Generic ACP; plus one-click **Pairing
    Mode** QR under Remote Access / Paired Devices), and
    `Offline & Storage` body/snapshot loading until expanded or matched by a
    filter. Active `?q=`,
    `modifiedOnly`, or `?section=` auto-expands matching levels (still
    chunked/bounded on broad queries) and restores the prior user-expanded set
    when cleared; `focusField(path)`, `?` page-search, restart/conflict banner
    jumps, and async field diagnostics expand ancestors and reveal the target
    row while live refreshes and re-collapse preserve drafts (`preserveDom`).
-   **Versions & Updates (`packages/workbench/ui/versions.ts`, `GET
    /api/version`):** Co-loaded lazily with `settings.js` (outside `boot.js`
    and `index.js`) and mounted on demand into its collapsed-by-default L1
    disclosure above `Providers` when expanded or matched by a filter
    (synchronously when pre-bound via `bindVersionsModule`, with stable 3-row
    baseline geometry: `Server`, `UI`, and a collapsed-by-default lazy `Plugins`
    `<imp-section>` disclosure; active enabled-plugin updates surface directly
    above it). `GET /api/version` (`Cache-Control: no-store`, `Vary: Cookie,
    Authorization`, zero ambient outbound probes) exposes `server_version`,
    scrubbed `server_update` (`null` when no update checker is configured), live
    `ui_version`, `read_only`, and bounded `plugins[]` merging manifest
    `version` with optional `plugin.toml [versioning]`, in-process
    `PluginVersionRegistry`, and caller-bound out-of-process
    `host/plugin_version` RPC /
    `plugin.version` notifications (disabled plugins suppress updates;
    `release_url` allows only public credential-free `https://`). `UI` compares
    the loaded client build against live server and staged SW/iOS builds with
    1-tap `Reload` (gated offline, noting staged builds as ready on reconnect);
    `Check for updates` opens a morphing `<imp-toast>` and calls `POST
    /api/update/check` only when `can_check` is true and the caller is not
    `read_only` (gated offline, honoring `?q=`, `?section=`, and
    `modifiedOnly`).
-   **Frontend-only `ui_build_id` & persistent `Refresh` toast:**
    `compute_ui_build_fingerprint` hashes strictly frontend assets
    (`asset_manifest.json`, `ASSETS`, overlay, and embedded/out-of-process
    plugin UI
    assets — never backend binary/startup stamps) into a composite 16-hex
    `<non_css_8hex><css_8hex>` `ui_build_id`, so backend-only binary rebuilds
    or restarts with unchanged UI assets keep `ui_build_id` and `css_build_id`
    identical (`0` update prompt). CSS-only edits swap stylesheets silently in
    place (`0` reload, `0` toast). Non-CSS frontend changes (across SSE `hello`
    / `frontend_reload`, foreground `visibilitychange` `/api/version` resume,
    Service Worker `UPDATE_READY`, and iOS shell warming) NEVER auto-reload
    even when `[ui].hot_reload = true` (sole exception: a development server on
    a live `IMP_UI_ASSETS_ROOT` overlay, whose open pages flush drafts and
    reload once per build on `GET /api/ui/events`); instead they deduplicate into a single
    persistent (`duration: 0`), non-focus-stealing `"Update available"`
    `<imp-toast>` with `Refresh` and `×` (`>= 44×44 px` coarse/mobile hit
    targets, LTR/RTL, avoiding omnibox/bottombar overlap). Dismissing is sticky
    per `ui_build_id` in memory and `sessionStorage` while keeping
    `#pane-topbar` `reload-ui`'s update-ready dot active, re-prompting only on
    a newer `ui_build_id`; rollback to the loaded build auto-clears both toast
    and dot, going offline suppresses stale prompts, and clicking `Refresh`
    flushes unsent drafts, activates/clears staged SW caches, and reloads while
    preserving the URL.
-   **Field row anatomy (`<imp-field>`):**
    -   Leading: human `title`, muted monospace `path` (click copies key),
        `description`, and conditional badges (`Restart required` in `warn` when
        `reload === 'restart'`, `Policy` / `Capability` on group rows,
        `Set by --flag` / `Set by ENV_VAR` in `info` when `locked`).
    -   Modified state (`modified === true`): crisp `2 px` `--imp-accent`
        leading rule, concise `Default: <formatted>` caption beneath
        description, and 1-click `Reset` ghost `<imp-button>` (`op: 'unset'`,
        `two-way` with `Undo` toast recording previous non-secret `userValue`).
    -   Control mapping: `boolean` → `<imp-switch>` (instant commit); `enum` →
        `<imp-select>` (instant commit, live 1-paint preview for `ui.theme` and
        `ui.density`); `integer`/`number` → `<imp-input type="number">`
        (`tabular-nums`, `min`/`max`, commit on blur/`Enter` or `400 ms` idle);
        `string` → `<imp-input>`; `secret` →
        `<imp-input type="password" data-secret="1" autocomplete="off">` +
        `[Save]` / `[Clear]` (`one-way`); `string_list` → removable
        `<imp-badge>` chips + inline add `<imp-input>`; `chord` → key-recorder
        `<imp-input>` rendering canonical `<imp-kbd>` with live conflict check.
    -   Read-only sparse TOML preview (`View TOML` `<imp-dialog>`): renders
        exact on-disk sparse `user config.toml` (with every secret value
        scrubbed server-side to `"[REDACTED]"`), file path copy button, and live
        update when the user edits `config.toml` in an external editor. Zero raw
        full-blob overwrite form (preventing accidental comment/secret
        clobbering; external `$EDITOR` edits hot-reload cleanly).
-   **Instant frame-0 load & SWR:** `settings.js` and `provider_onboarding.js`
    stay outside cold non-`settings` boot and co-warm on direct
    `/?view=settings` boot, nav intent, and post-settle P2 idle (respecting
    offline, `saveData`, slow links, and `document.hidden`). On open/reload,
    Settings paints collapsed L1 headers and cached count cues from
    `snap:settings` and `snap:settings_aux` (redacted Providers, non-sensitive
    Paired Devices, and secret-free Remote Access status) synchronously via
    partitioned `peekPage` (with
    bounded parallel IDB prime on reload) before silent `ETag`/`304` SWR against
    `GET /api/settings`; expanding or filter-matching `Providers` mounts cached
    cards synchronously on frame 0 (when `providerModule` is pre-warmed) and
    triggers silent `ETag`/`304` SWR against `GET /api/plugins/setup`
    (server-cached after human-admin/taint authz with
    `Cache-Control: private, no-cache`,
    `Vary: Accept-Encoding, Cookie, Authorization`, immediate invalidation on
    setup/secret/plugin/config/manifest/store changes, and `?refresh=1` live
    re-probe). Each expanded provider renders dual-track **CLI Sign-In
    (Subscription)** and **API Key (Metered)** cards (omitting CLI controls on
    API-only providers), `<imp-confirm-gate>`-guarded `Sign in` / `Device code`
    / `Sign out` / `Delete key` / `Share from <plugin>` actions, ephemeral
    `https://`-only challenge links + copyable codes (never persisted to SWR or
    `localStorage`), a compact `credential_mode` selector (`Auto | CLI login |
    API key`), and per-track `Verify CLI` / `Verify API key` / `Verify both`
    receipts. Cold uncached skeletons and loading copy wait `120 ms`
    (`LOADING_DELAY_MS`); sign-out, `401`, revocation, store switch, and
    cross-tab purge wipe cached and live state within `<= 100 ms`.

--------------------------------------------------------------------------------

## 4. Unified Models & Quota (`packages/models`)

### 4.1 OSS Provider Consolidation (`packages/gemini` → `packages/models`)

1.  **Single OSS models crate (`packages/models/`):** Fold `packages/gemini/`
    (`src/{lib,plugin,wire,sanitize,retry,discover,duration,contract}.rs`,
    `3,580` LOC) into `packages/models/src/gemini/` and delete standalone
    `packages/gemini/` (removing `impromptu_gemini` from `Cargo.toml`,
    `imp/src/default_config.rs`, and `imp/src/builtins.rs`; re-exporting
    `impromptu_models::gemini::{Gemini, GeminiRuntime,
    is_long_term_quota_exhausted, parse_go_duration, parse_quota_reset_delay}`).
2.  **Decoupled `[[groups]]` inside `packages/models/plugin.toml` (preserving
    `Capability != Policy`):**
    -   `models` (`kind = "capability"`, `scope = "agent"`,
        `default_enabled = true`): `[models]` configured HTTP/exec/echo
        providers, branch-local cache-sticky `ModelRouter` /
        `VirtualModelResolver`, in-turn `advisor` tool, and the single
        `CatalogDelta` Store applier (`apply_catalog_delta`).
    -   `gemini` (`kind = "capability"`, `scope = "agent"`,
        `default_enabled = true`): `gemini:*` scheme completion provider and
        `gemini_discover` (`read` door) tool, emitting `CatalogDelta` directly
        in-crate; independently toggleable via
        `[plugins.gemini].enabled = false`.
    -   `quota_guard` (`kind = "policy"`, `scope = "agent"`,
        `default_enabled = true`): 429 cooldown marks, proactive budget
        warning/failover, and `quota.cleared` wakeups; disabling
        `[plugins.quota_guard].enabled = false` leaves `models` and `gemini`
        completions working unchanged.
3.  **Downstream multi-provider adapter contract:** Organization- or
    vendor-specific provider suites (including multi-backend cloud/internal
    model and Language-Server/shared-slot routers consolidated into a single
    downstream `models` adapter plugin) connect purely over the `core::rpc`
    `model/complete` + `ModelRpcError` + `CatalogDelta` (`catalog.delta` /
    `models.refresh`) contract and write into the exact normalized Store tables
    below. `packages/models/ui/` and `packages/telemetry` contain **zero**
    hardcoded provider names, model-slug regexes, or vendor branches.

### 4.2 Normalized OSS-Pure Quota, Slot & Usage Store Contract

Builds directly on the existing `store_table!` schemas in
`packages/models/src/{models.rs,quota.rs}` and `packages/telemetry/plugin.toml`,
formalizing `QuotaBucketMeta` so generic `packages/models/ui/` drives both the
topbar `quota-pill` and the full `Quota` page (`Models` + `Slots & Pools`):

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Store Table (File) | Primary Key | Writer(s) | Normalized Fields Consumed by `packages/models/ui/` |
|---|---|---|---|
| `models` (primary `Store`, versioned) | `id` (`<provider>:<slug>`) | `packages/models` (`CatalogDelta`), provider adapters | `id`, `provider`, `surface`, `tier`, `display_name`, `status`, `available`, `cooldown_until`, `last_error`, `bucket_id`, `quota_pct`, `no_limit`, `metering`, `max_tokens`, `max_output_tokens`, `meta` (`bucket_key`, `slot_id`, `aliases`, `in_config`, `cost_shorthand`, `cost_weights`, `endpoints`, `probes`) |
| `quota_buckets` (`telemetry.db`, versioned) | `bucket_key` | `packages/models` (`CatalogDelta`), quota/slot pollers | `bucket_key`, `provider`, `surface`, `rollup_group`, `bucket_id`, `display_name`, `sharing_scope` (`isolated` \| `shared_user` \| `shared_pool`), `capacity`, `capacity_unit`, `window`, `no_limit`, `remaining_fraction` (`0..1`), `remaining_units_est`, `reset_time_ms`, `burn_pct_per_hr`, `delta_pct`, `updated_ms`, `meta: QuotaBucketMeta` |
| `quota_samples` (`telemetry.db`, 7d / 1,500 cap) | `(bucket_key, ts_ms)` | `packages/models` (`append_quota_sample`) | `bucket_key`, `ts_ms`, `remaining_fraction`, `remaining_units_est`, `reset_time_ms` (drives 1h burn derivation `compute_burn_pct_per_hr_1h` & headroom burn `<imp-plot>`) |
| `usage` (`telemetry.db`, indexed by `ts_ms`, `bucket_key`, `endpoint`, `agent_id`) | `id` | `packages/telemetry` (`model.*` observer + incremental local sync) | `ts_ms`, `agent_id`, `provider`, `endpoint`, `bucket_key`, `model`, `requests`, `tokens_in`, `tokens_cached`, `tokens_cache_write`, `tokens_out`, `tokens_thought`, `weighted_units`, `billed_usd`, `latency_ms`, `http_status`, `errors_429`, `source` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

```ts
// Normalized capability-driven bucket/slot metadata (QuotaBucket.meta — 0 vendor fields)
export type QuotaRegime =
  | 'windowed_pool'      // finite window (e.g. 4h, 5h, 20h, 24h, 7d) with remaining_fraction + reset_time_ms
  | 'shared_guardrail'   // shared-slot / Language-Server Pool (LSP) with personal fair-share + overload bounds (QPS, in/out tok/s)
  | 'rate_ceiling'       // short-window RPM / TPM / QPS ceiling + observed throttle rate
  | 'unmetered'          // explicit no_limit === true
  | 'unknown';           // discovered catalog entry with no quota telemetry yet (always renders honest '—')

export interface QuotaBucketMeta {
  readonly regime?: QuotaRegime;             // optional explicit tag; else inferred via resolveQuotaRegime()
  readonly poolKind?: 'model' | 'slot';      // routes shared-slot / LSP pools to Slots section cleanly
  readonly staleAfterMs?: number;            // default 900_000 (15m); coarse hourly pollers set 2_700_000 (45m)
  readonly hidden?: boolean;                 // deprecated/inactive experiment buckets (excluded from topbar & default view)
  readonly circuitOpenUntilMs?: number | null;
  readonly rpmLimit?: number | null;
  readonly tpmLimit?: number | null;
  readonly utilizationPct15m?: number | null;
  readonly userQuota429Count1h?: number | null;
  readonly userQuota429Pct1h?: number | null;
  readonly capacity429Pct1h?: number | null;
  readonly errors429Tracked?: boolean;       // false -> UI renders '—', never fake '0%'
  readonly guardrail?: {                     // populated for regime === 'shared_guardrail' (shared-slot / LSP pools)
    readonly slotId: string;
    readonly updatedMs: number;
    readonly requireOverload: boolean;
    readonly endpointOverloaded: boolean;
    readonly volumeFloorMet: boolean;
    readonly wouldTrigger: boolean;          // true iff personal rate exceeds max(floor, theta*pool) under trigger rules
    readonly clampHours?: number | null;
    readonly dims: Readonly<Record<'qps' | 'input_tps' | 'output_tps', {
      readonly mine: number;
      readonly pool: number;
      readonly minFloor: number;
      readonly shareFraction: number;        // theta (e.g. 0.25 fair-share or detector share cap)
      readonly effectiveCeiling: number;     // max(minFloor, shareFraction * pool)
      readonly proximity: number;            // mine / effectiveCeiling (0..inf)
    }>>;
    readonly series24h?: readonly GuardrailSeriesPoint[];
    readonly windows?: Readonly<Record<'w1h' | 'w6h' | 'w24h' | 'w7d' | 'peak_hour', SlotWindowSummary>>;
    readonly health?: { readonly cacheHitPct?: number | null; readonly ttftP50Ms?: number | null; readonly decodeUtilPct?: number | null };
    readonly sourceLinks?: readonly { readonly label: string; readonly url: string }[];
  } | null;
}
```

### 4.3 Topbar `models.quota_pill` — Deterministic Risk & Signal-to-Noise Math

```ts
export type QuotaSeverity = 'ok' | 'stale' | 'warn' | 'danger';
```

**Step 1 — Active-relevance filter (zero false alarms on
unused/unmetered/disabled buckets):** \
A bucket `b` participates in the topbar rollup **iff** all four hold:

1.  `b.providerEnabled === true` and `b.meta.hidden !== true`.
2.  `regime(b) ∈ { 'windowed_pool', 'shared_guardrail', 'rate_ceiling' }`
    (`unmetered` and `unknown` are strictly excluded).
3.  At least one member model is active (`in_config`,
    default/fallback/virtual-route target, `active_agents_count > 0`,
    `assigned_agents_count > 0`, or `mine_requests_24h > 0`). Zero-traffic
    unconfigured buckets NEVER light up the topbar pill.
4.  For `circuitOpenUntilMs > nowMs`, at least one active agent, default model,
    or configured route without an unthrottled same-group fallback references
    `b`.

**Step 2 — Freshness & stale-sample honesty:**

-   `ageMs = max(0, nowMs - b.updated_ms)` against
    `staleAfterMs = b.meta.staleAfterMs ?? 900_000` (`15 min`).
-   If `b.updated_ms <= 0 || ageMs > staleAfterMs`, mark `isStale = true`:
    -   If `b.reset_time_ms != null && b.reset_time_ms <= nowMs`, the quota
        window has already rolled over since the last sample — return
        `severity: 'stale'` (never false `danger` from a pre-reset stale
        snapshot).
    -   If `b.reset_time_ms == null || b.reset_time_ms > nowMs`, evaluate
        last-known severity below and set `isStale = true`
        (`"14% · stale 22m ago"` in popover); cap purely burn-projected
        escalation at `'stale'` when `ageMs > staleAfterMs`.

**Step 3 — Per-bucket severity thresholds & burn-rate projection:**

-   **Reliable burn rate (`burnPctPerHr`):** Computed from `quota_samples` in
    `[nowMs - 3_600_000, nowMs]` (`compute_burn_pct_per_hr_1h`), gated on `>= 2`
    samples spanning `>= 10 min` and net drop `>= 1.0%` (suppressing noisy
    extrapolation from a single burst).
    `etaHrs = burnPctPerHr >= 0.5 ? remainingPct / burnPctPerHr : Infinity`;
    `resetHrs = reset_time_ms > nowMs ? (reset_time_ms - nowMs) / 3_600_000 :
    null`; `projectedAtResetPct = resetHrs != null && isFinite(etaHrs) ?
    remainingPct - burnPctPerHr * resetHrs : null`.
-   **`windowed_pool`:**
    -   `danger`: `remainingPct <= 10.0` · OR `circuitOpenUntilMs > nowMs` · OR
        (`userQuota429Count1h >= 3 && userQuota429Pct1h >= 5.0`) · OR
        (`remainingPct <= 25.0 && resetHrs != null && resetHrs >= 0.25 && etaHrs
        <= min(1.0, 0.5 * resetHrs)`).
    -   `warn`: `remainingPct <= 25.0` · OR (`resetHrs != null && resetHrs >=
        0.25 && burnPctPerHr >= 2.0 && projectedAtResetPct != null &&
        projectedAtResetPct < 5.0`) · OR
        (`userQuota429Count1h >= 2 && userQuota429Pct1h >= 2.0`).
    -   `ok`: otherwise.
-   **`shared_guardrail` (shared-slot / LSP pools):** Let `maxProx =
    max(dims.qps.proximity, dims.input_tps.proximity,
    dims.output_tps.proximity)`.
    -   `danger`: `guardrail.wouldTrigger === true` · OR
        `circuitOpenUntilMs > nowMs` · OR
        (`mineRequests15m >= 5 && userThrottlePct15m >= 10.0`).
    -   `warn`: `maxProx >= 0.80` · OR
        (`guardrail.endpointOverloaded && mineRequests15m > 0`) *(idle
        overloaded pools with `0` user requests stay out of the topbar pill and
        display `Pool errors (0% yours)` on the Slots tab)* · OR
        (`mineRequests15m >= 5 && userThrottlePct15m >= 2.0`).
    -   `ok`: otherwise.
-   **`rate_ceiling`:**
    -   `danger`: `circuitOpenUntilMs > nowMs` · OR (`mineRequests15m >= 5 &&
        userThrottlePct15m >= 10.0 && user429Count15m >= 3`).
    -   `warn`: `utilizationPct15m >= 80.0` · OR (`mineRequests15m >= 5 &&
        userThrottlePct15m >= 2.0 && user429Count15m >= 2`).
    -   `ok`: otherwise.
-   **Anti-flicker hysteresis:** Clearing `danger -> warn` requires
    `remainingPct >= 12.0` (or `maxProx < 0.95` and `!wouldTrigger`); clearing
    `warn -> ok` requires `remainingPct >= 28.0` and
    `(projectedAtResetPct == null || projectedAtResetPct >= 10.0)` (or
    `maxProx < 0.75`), or crossing `reset_time_ms`.

**Step 4 — Topbar rollup & hover popover:**

-   Deterministic rollup across eligible buckets `E`: `'danger'` if
    `∃b ∈ E: b.severity === 'danger'`; else `'warn'` if
    `∃b ∈ E: b.severity === 'warn'`; else `'stale'` if `E.length > 0 && ((∀b ∈
    E: b.severity === 'stale') || (∃b ∈ E: b.severity === 'stale' &&
    (b.isDefaultOrFallback || b.activeAgentsCount > 0)))`; else `'ok'`.
-   Top-right icon-only status format (zero visible text label): `ok` → quiet
    muted gauge icon (zero overlay); `stale` → gauge icon + `◌` (`neutral`
    ring); `warn` → `warn`-toned gauge icon + CVD-safe `▲` marker; `danger` →
    `danger`-toned gauge icon + CVD-safe `●` marker. Always sets complete
    dynamic `aria-label` and `<imp-tooltip>` (e.g. `Quota · danger, 7% left` or
    `Quota · warning, 18% left`), and clicking the icon opens `?view=quota`.
-   Hover / `ArrowDown` `<imp-popover data-imp-aux="hover">` (`<= 320 px`):
    lists up to `5`
    non-`ok` pools sorted by `(severity desc, etaHrs asc, remainingPct asc)`
    showing pool title, compact `<imp-meter>`, exact reason
    (`7% left · ~42m at 10%/h · resets 3h 10m` or
    `Slot 3 · 0.91× input tok/s cap`), active agent count, sample age
    (`Updated 2m ago` or `Stale · 26m ago`), and a `Refresh now` footer action
    when stale. Clicking a shared-slot row opens
    `?view=quota&tab=slots&focus=<bucket_key>` (non-slot rows open
    `?view=quota&tab=slots`).

### 4.4 `models.quota` Page (`packages/models/ui/quota.{ts,css}`)

`/?view=quota` is scoped capability-generically to shared-slot / guardrail
pools (`scopeCategory === 'shared-slot'`: `poolKind === 'slot'`, a
`shared_pool_guardrail` constraint, or attached slot telemetry). Non-slot
`pool_kind = 'model'` pools (even with `sharing_scope = 'shared_pool'`) and
the former `Models` endpoints tab / `Slots | Models` switcher are excluded;
legacy `?tab=models|all|user|per-user|rules|guardrails|buckets` and
`?scope=models` links normalize via `replaceState` to `tab=slots`. Model
default/fallback configuration remains in Settings, `/model` omnibox, and
`models.set_default`.

1.  **Header & window bar:** Inside the Workbench shell, Quota registers only
    the `Refresh` topbar action (`tabs: null`, reclaiming the in-body titlebar
    unless an active `param.q` filter input is shown; `Escape` clears `q` via
    `replaceState`). Above the slot grid sits `<imp-tabs variant="pill">` for
    `5m`, `1h`, `6h`, `24h`, and `7d` (`param.window`) plus the active local
    time-range caption.
2.  **Compact shared-slot cards:** Each visible shared slot renders a dense
    5-metric table (`QPS`, `Input`, `Uncached`, `Output`, `Total` across
    `Total`, `Thr`, `Mine`, `My %` with `tabular-nums`, honest `—` nulls, and
    inline threshold bars), enforcement/overload badges, and live freshness
    patched in place on age ticks (`preserveDom`). Clicking a slot title opens
    `models.quota_detail` (`<imp-models-quota-drawer>`, with member models,
    `?view=agents&q=model:<id>`, `Use default`, and `sourceLinks`). Zero
    shared-slot pools render a calm `<imp-state-card>` (`No shared slots`, or
    `No model providers configured` when both pools and models are empty).
3.  **Historical line plots (`[data-part="slot-history"]`):** A persistent
    `<imp-plot>` (`preserveDom`, zero-`JSON.stringify` signature, reserved
    height for `CLS <= 0.01`) renders shared-slot history across the active
    window (`5m` plots trailing `1h` in 5m bins; `1h`/`6h`/`24h` use 5m
    `series5m`/`series24h`; `7d` uses hourly `series1h`/`series_7d`, with
    `quota_snapshots` fallback for `Remaining %`). Controls sync to URL params:
    metric `<imp-tabs>` (`param.metric`: `qps`, `input_tps`,
    `uncached_input_tps`, `output_tps`, `total_tps`), series `<imp-select>`
    (`param.series`: `guardrail` `% of thr`, `mine`, `pool`, `remaining`), and
    slot `<imp-select>` (`param.slot`: all slots or one slot). Missing samples
    are never coerced to `0` (`gapMs` at `1.5×` cadence, honest `—` empty,
    1-sample note, loading, offline, and error+Retry states). Full series
    hydrate lazily via single-flight, viewer/store-partitioned
    `GET /api/usage/series?window=<24h|7d>&slots_only=1` only when
    `/?view=quota` is visibly open with `>= 1` shared slot (zero cold `/`
    requests; wiped on scope change or sign-out).

--------------------------------------------------------------------------------

## 5. `packages/swarm` v0 (Single Omni-Chat Over Store Graph + Agents & Animated Cat Pet)

### 5.1 Plugin UI Topology

```text
packages/swarm/ui/
├── feed.{ts,css}                     # swarm.feed       — single chronological Omni-Chat stream (time view over Store graph)
├── thread.{ts,css}                   # swarm.thread     — optional collapsible reply thread on a message (split / drawer / stack)
├── message_body.ts                   # shared markdown + <imp-frame> + resolved aux:// chip + graph cross-link + compact audit row
├── agents_pet.{ts,css}               # swarm.agents_pet — 4-mood top-right icon-only animated cat pet glyph + tooltip/popover
└── agents.{ts,css}                   # swarm.agents     — live agent projection view + status filters + click-to-jump into Omni-Chat
```

### 5.2 Shared Store Graph Model — One State Graph, Multiple Projection Views (No Channels in MVP)

1.  **No channel list or channel containers in MVP:** `packages/swarm/ui/`
    deliberately omits `swarm.channels`, channel sidebars, mobile channel
    drawers, and `#channel` switchers in v0 so messages are never hidden across
    fragmented channels or buried inside per-task mini-chats.
2.  **Messages as first-class Store graph nodes with typed edges:**
    -   Every human and agent message persists as a `message` node in the shared
        Store graph (`tags` for lightweight filtering/metadata only — never
        container silos) connected by typed Store `Edge`s: `reply_to` (optional
        reply thread anchored on a root message node), `mentions` (addressed
        agent/role nodes), `produces` / `cites` (knowledge, blob, and artifact
        nodes), and `about` (linked agent runs, quota incidents, and future
        work/plan nodes).
    -   **Time view (`swarm.feed` — Omni-Chat):** Projects the single
        chronological root-message stream so every conversation is always
        findable in one place, with instant optional filtering via `param.q`
        (text, `@agent`, tag, or linked entity ID) and a single global
        per-principal `last_read_seq` cursor (`swarm.feed.mark_read`, `two-way`
        with `Undo` toast).
    -   **Structure/status projection views (`models.quota`, `swarm.agents`, and
        post-MVP `Work/Plan`):** Query the exact same Store graph and cross-link
        directly back to originating messages or reply threads
        (`?view=chat&focus=<msgId>` or `?view=chat&thread=<rootId>`) without
        duplicating state or requiring any schema migration when post-MVP views
        land.

### 5.3 `swarm.feed` — Virtualized Single Omni-Chat Stream

1.  **Calm reading plane:** Zero redundant inner header bar (the passive `36 px`
    `workbench.topbar` displays `Chat` — or active `/find` filter chip with `×`
    clear — plus a quiet icon-only `Mark read` action only when unread `> 0`).
    Inside `workbench.shell`, the docked `.swarm-feed-bar` / `<imp-filter-box>`
    stays collapsed (omnibox `?` owns page search) and `.swarm-feed-strip` is
    omitted so `<imp-scroll>` sits flush-top with no duplicate chip row;
    instead, `#pane-topbar` renders a parallel `[icon + count]` badge triad
    (`12 px` `<imp-icon>` + `tabular-nums` count, shared `gap`, padding, and
    height, via `ATTENTION_SIGILS` / `syncIconCountBadge` in
    `clients/web/components/message_helpers.ts`) in strict priority order: waiting-on
    (`data-part="breadcrumb-waiting-badge"`, `hourglass`, channel-scoped
    viewer-wait count, `warn` `soft`/`solid`), mentions
    (`data-part="breadcrumb-mention-badge"`, `at-sign`, `warn` `solid`), and
    unread (`data-part="breadcrumb-badge"`, `mail` via optional `badgeIcon`,
    `accent` `soft`/`solid`) via the generic `BreadcrumbSegment` /
    `BreadcrumbAction` `badgeIcon`, `waitingBadge`, `waitingBadgeCount`, and
    `waitingBadgeAction` fields (callers omitting `badgeIcon` keep plain numeric
    count badges; `topbar.ts` keeps `other = total - mentions` and never clamps
    or subtracts `waitingBadge` from `badge`; hidden at `0` when inactive, kept
    visible as `0` with `aria-pressed="true"` while pressed, synced 1:1 with `?`
    search and `swarm.feed.filter`). Chat classifies every message ID (root,
    live reply, `reply_summaries` entry, and active task wait linked to a
    message, ignoring terminal and non-viewer waits) into at most one disjoint
    bucket via `classifyAttentionBucket` (`waiting > mention > unread`), so one
    overlapping message counts once while distinct messages count independently;
    `?filter=waiting|mentions|unread` and `?` shortcuts (`[waiting, mentions,
    unread, working]`) match roots with bucket count `> 0`, clearing a wait
    re-evaluates an unread message into `mention`/`unread`, and `Mark as read`
    (with Undo) stays reachable for any genuinely unread message (including
    unread waiting messages) without clearing `waiting:*` tags. Standalone
    mounts outside `workbench.shell` retain the single-row `.swarm-feed-strip`
    `Waiting on me` `<imp-chip size="sm" data-quiet>` with the `hourglass` icon
    and a `solid` count badge.
2.  **Virtualized body (`<imp-feed>` over
    `<imp-scroll pin="bottom" pull-to-refresh>`):**
    -   Renders only visible rows + `6`-row overscan via Fenwick variable-height
        `core/virtual.ts` (`<= 4 ms` frame at `50,000` messages; `0 px` scroll
        jump when prepending older pages on top threshold or receiving streaming
        deltas).
    -   **Author grouping & calm typography:** Consecutive messages from the
        same author within `5 min` (without an intervening date/unread divider
        or reply thread) merge under one header (`<imp-avatar>`, author name,
        quiet `agent` badge only for non-human principals when ambiguous,
        relative timestamp with full local timestamp `<imp-tooltip>`). System
        audit events collapse to a compact 1-line muted row (expandable on click
        when consecutive audit events cluster) so human and agent prose stays
        dominant.
    -   **Rich content:**
        -   `<imp-markdown>`: sanitized streaming GFM (headings, lists, tables,
            blockquotes, fenced code blocks with off-thread syntax highlight and
            1-tap copy, `isSafeUrl` links, interactive `@agent` and linked-node
            pills).
        -   Inline HTML & interactive widgets (`<html-inline>` and
            `<html-widget>`): mounted inside `<imp-frame autoResize minHeight=48
            maxHeight=720 capabilities={ capabilities: [], tainted: true }>` —
            opaque origin, per-request 128-bit CSP nonce, `default-src 'none'`,
            live `host.theme` CSS variable injection (both `--imp-*` and legacy
            dashboard variable aliases mapped onto `--imp-*` so existing agent
            status cards and tables render legibly in light and dark themes),
            clamped resize with oscillation guard, and keyboard escape-hatch
            bubbling.
        -   **Human-readable `aux://` & `artifact://` chips:** Resolves
            referenced Store knowledge/artifact nodes (via `produces`/`cites`
            edges or URI) to render a clean
            `<imp-button variant="soft" size="xs">` with kind `<imp-icon>` +
            human `title` (e.g. `[📄 Baseline Audit Report]`, falling back to
            humanized slug without raw `aux://` prefix when unindexed), hover
            `<imp-popover>` showing 1-line summary + author + version, and click
            opening a clean read-only `<imp-dialog>` viewer (rendering Markdown,
            `plot-json` via `<imp-plot>`, sandboxed HTML via `<imp-frame>`, or
            image/text blob).
        -   Media attachments: content-addressed `/api/blobs/<sha256>` images
            with intrinsic aspect-ratio reservation (`0` CLS) and click-to-zoom
            `<imp-dialog>`.
    -   **Optional reply thread affordance:** Root messages with
        `replyCount > 0` (inbound `reply_to` edges) or any active disjoint
        waiting/mention/unread bucket display a compact reply/sigil bar
        (`.swarm-reply-bar`) ordering visible non-zero `12 px` `[icon + count]`
        badges inline-start of the reply count to match `#pane-topbar`
        (`hourglass` waiting `warn` `soft`, `at-sign` mentions `warn` `solid`,
        `mail` unread `accent` `soft`, then `K reply` / `K replies` hidden at
        `0` replies, capped at `99+`, with the same 3-sigil order on
        `swarm.thread` headers (`data-part="thread-waiting-badge"`), channel
        drawer rows, and Chat `?` filter shortcuts; authors and relative
        last-reply time live in `aria-label` and `title`, and
        `.swarm-entry-waiting` preserves clickable `Waiting on you` + `×` clear
        controls); quiet unreplied messages expose an icon-only `Reply` action
        (`aria-label="Reply in thread"`) on hover, keyboard focus, and mobile
        tap/menu (zero hover-only trap). Activating opens `swarm.thread`
        (`param.thread = msg.id`).
    -   **Optimistic rows & smart tail-pin:** Unacked `state.pending` sends for
        `omni` render at the tail at `0.82` opacity (`Queued` badge if offline,
        `Failed · Retry · Restore` on rejection) and reconcile in place with `0`
        shift when the echoed `clientOpId` arrives. Upward scroll `> 12 px`
        unpins tail-follow and freezes the viewport; incoming messages increment
        a floating `↓ N new` `<imp-button>` (`12 px` above bottom) that
        smooth-scrolls to bottom and re-engages `pin="bottom"`. The
        `New messages` divider freezes at the entry read watermark so new
        arrivals don't erase the user's reading place.

### 5.4 `swarm.thread` — Optional Collapsible Reply Thread Pane

-   Mounts only when `param.thread !== ''` (2nd split column on `>= 1120 px`,
    end `<imp-drawer>` on `768..1119 px`, pushed `<imp-nav-stack>` view on
    `< 768 px`).
-   Header (`36 px`): `Thread` caption and icon-only `×` close `<imp-button>`
    (`aria-label="Close thread"`, tooltip `Close thread · Esc`, dispatches
    `swarm.thread.close`).
-   Body: root message followed by a labeled `N replies` divider and
    chronologically virtualized `reply_to` messages via the identical
    `message_body.ts` + `<imp-feed>` stack (including optimistic replies and
    smart tail-pin).
-   Focus & close contract: opening a thread sets `workbench.omnibox` to
    `Thread #<shortId> ×` (focusing `omnibox` when opened via `Reply`; keeping
    focus in thread when opened via `N replies`) and enables topbar inline-start
    `←` Back. `swarm.thread.close` (`Escape`, `×`, or `←` Back) clears
    `param.thread = ''`, preserves any unsent thread draft, reverts omnibox
    target to `omni`, and restores keyboard focus to the originating root
    message in `swarm.feed`. If `param.thread` references a missing/deleted
    message, renders `<imp-state-card state="empty">` with `[Back to Chat]`.

### 5.5 `swarm.agents_pet` — Top-Right Icon-Only Animated Cat Pet Glyph

Upgrades `ui/widgets/pet/` into `packages/swarm/ui/agents_pet.{ts,css}`,
rendering an icon-only animated cat pet glyph (with dynamic `aria-label` +
`<imp-tooltip>`, optional hover/`ArrowDown` `<imp-popover>`, and click opening
`?view=agents`) in the passive top-right `agents` slot (zero visible text/count
clutter next to the icon; static pose under `prefers-reduced-motion: reduce`).
Zero `localStorage` (uses `state.local.persisted('swarm.pet.quiet', false)`),
zero `window.*` globals, and pure `--imp-*` token fills.

**Step 1 — Deterministic per-agent state classification
(`classifyAgent(agent, nowMs)`):**

1.  `error`: `status ∈ {'error', 'failed', 'crashed', 'dead'}` or non-empty
    `last_error`.
2.  `throttled`: `status ∈ {'throttled', 'rate_limited', 'cooldown', 'backoff'}`
    or `cooldown_until > nowMs` or (`!offline && recent_429_count > 0`).
3.  `blocked`: `waiting_on_human === true` or `status === 'needs_decision'`.
4.  `offline`: `offline === true` or `status ∈ {'offline', 'stopped'}` (governed
    by `actor_liveness.ttl_ms`, default `300 s`).
5.  `stale`: `stale === true` or `status === 'stale'` (past
    `ui.stale_after_secs`, before offline TTL).
6.  `working`: `status === 'working'` or `active_turn === true` or non-empty
    `working_on` / `active_form`.
7.  `idle`: online and waiting cleanly for work.

*(Proactive low-quota bucket advisories for otherwise healthy agents are
intentionally owned by the adjacent `Quota` pill rather than inflating
`agents_pet` into `attention`, preventing duplicate warnings for a single low
bucket.)*

**Step 2 — Four-mood fleet rollup (`attention > working > calm > sleeping`):**

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Mood | Sub-Tone | Entry Condition | Topbar Visual (`Agents` Slot) | Companion Sprite (`18×18` SVG) & Motion (`0 ms` when reduced-motion or `quiet`) |
|---|---|---|---|---|
| `attention` | `danger` | `error + throttled > 0` | `Agents [🐾 !N]` (`N = error + throttled`, `--imp-danger`) | Perked ears, wide eyes (`r=2.2`), raised danger spark; 2-cycle alert bounce on entry then still (never continuous distraction) |
| `attention` | `warn` | `danger == 0 && (blocked + stale > 0)` | `Agents [🐾 N]` (`N = blocked + stale`, `--imp-warn`) | Asymmetric tilted ear, attentive eyes, amber spark; single soft settle pulse on entry |
| `working` | `ok` | `attention == 0 && working > 0` | `Agents [🐾 W]` (`W = working`, `--imp-ok`, `tabular-nums`) | Upright ears, bright eyes, active antenna spark; gentle `1 px` GPU `translateY` cadence (`1.8 s`, GPU-composited) |
| `calm` | `neutral` | `attention == 0 && working == 0 && idle > 0` | `Agents [🐾 I]` (`I = idle`, `--imp-fg-muted`) | Relaxed ears, soft eyes with occasional `140 ms` blink every `6 s`, calm neutral/ok tint |
| `sleeping` | `neutral` | `total == 0 \|\| offline == total` | `Agents [🐾]` (count omitted — clean zero-noise rest) | Drooped cozy ears, crescent `◡ ◡` sleeping eyes, dimmed spark, static calm pose |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

-   **Transition hysteresis:** `working -> calm` holds for `1,500 ms` after the
    last agent completes a turn so rapid back-to-back tool/turn boundaries do
    not flicker the pet between `working` and `calm`. `attention` enters
    immediately (`0 ms`) and clears immediately once all attention agents
    recover or go offline.
-   **Hover / `ArrowDown` `<imp-popover data-imp-aux="hover">` (`<= 320 px`):**
    Displays a compact `22×22`
    companion sprite (clicking the sprite triggers a playful `pat()`
    ear-wiggle + tiny spark, pure local delight), 1-line headline
    (`"6 working · 2 idle"` or `"1 agent throttled · 5 working"`), up to `4`
    priority rows (`error → throttled → blocked → stale → working`) with `@id`,
    status, active detail, and click-to-jump straight to that agent's active
    thread (or detail on `Agents`), plus a tiny `Quiet motion` toggle icon.

### 5.6 `swarm.agents` — Live Agents Roster Page

-   **Header:** Status filter `<imp-button>` pills (`All N`, `Attention A`,
    `Working W`, `Idle I`, `Offline O` bound to `param.status`; default `all`,
    sorted `error → throttled → blocked → stale → working → idle → offline`) +
    trailing `<imp-input>` filter (`param.q`: matches `@id`, role, model, host,
    channel, active task/step).
-   **Virtualized `<imp-table>`:**
    -   `Agent`: `<imp-avatar>` + `@id` + quiet role `<imp-badge>` (`lead`,
        `worker`, `reviewer`, etc.)
    -   `State`: `<imp-dot>` + normalized status label + concise reason when in
        `attention` (`429 cooldown · 1m 40s`, `Stale · 4m`, error snippet)
    -   `Model`: effective model slug + subtle pool risk dot when its
        `bucket_key` is in `warn`/`danger` (click model opens
        `?view=quota&tab=slots&q=<model>`; legacy `tab=models` normalizes)
    -   `Current Work`: single-line `active_form` / summary + linked `#thread`
        badge (honest `—` when idle)
    -   `Last Seen`: live relative timestamp (`tabular-nums`, full local
        timestamp on hover)
    -   `Actions`: `@` button (focuses `workbench.omnibox` with `@<id> ` ready
        to send) and `Inspect` button (opens `<imp-drawer placement="end">` with
        full profile, specialty tags, recent activity, `two-way` model override
        selector, and `one-way` `Stop agent` gated by `<imp-confirm-gate>`).
-   **Responsive detail side pane (`swarm.agent_detail`):** Selecting an agent
    or role-pool row sets `param.agent` (preserving active roster filters and
    any open Chat `param.thread`) and docks `swarm.agents`'s live detail view
    into the trailing `swarm.agent_detail` pane (`#pane-agents-detail`,
    `ratios = [0.60, 0.40]`, `min_sizes_px = [360, 320]`,
    `persist_key = "swarm.agents.split"`): side-by-side resizable split at
    `>= 1120 px` (`--imp-surface-1` pane, `@<id>` + `×` header, live
    scroll-preserved roster with `[data-selected]` row highlight), trailing
    overlay drawer (`min(380px, 85%)`) at `768..1119 px`, and full-width stack
    at `< 768 px` (`--imp-surface-2`, pane header hidden, left-edge swipe-back,
    CRUD/lifecycle dialogs docked inside the visible pane). `×`, `Escape`, or
    drag-collapsing the detail pane closes it in one step and restores row
    focus. Human profiles (`/?view=agents&human=<id>`, `Profile › @<id>`) also
    dock into `swarm.agent_detail` inside Workbench (with zero roster row
    selected and `goBack()` unwinding to the prior view or `chat`), while
    standalone `swarm.agents` mounts stay inline. Clicking a row's linked
    work/thread item
    jumps directly to `?view=chat&thread=<tid>` (or `?view=chat&focus=<msgId>`).
    When zero agents exist in the Store, renders
    `<imp-state-card state="empty">` explaining how agents appear when spawned
    or connected.

--------------------------------------------------------------------------------

## 6. Post-UI-Core Build Sequence, Parity Gate & Deferred Plugins

### 6.1 Entry Gate & Vertical Slices (`W0–W5`)

**Hard entry gate for `W2–W5`:** `clients/web/{theme, core, components}` core is merged
and passing its quantitative gates (`<= 30 KiB` gz critical boot, `<= 50 ms`
warm `F5` with `CLS = 0.00`, `<= 16.6 ms` p95 frame time, 100% WCAG/APCA/CVD
token matrix across all 3 shipped themes light & dark plus `contrast: more`,
zero third-party deps, zero `: any`, and all 22 §1.5 components at `drivable`
maturity with green `IMP_REQUIRE_CDP=1` tests). Headless Rust prep slices `W0`
and `W1` carry zero frontend coupling and may land as soon as `clients/web/` core enters
final stabilization.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Slice | Scope (Single-Concern, Independently Shippable) | Verification Gate |
|---|---|---|
| **`W0`** | **Model Provider Consolidation:** Fold `packages/gemini` into `packages/models/src/gemini/` (`[[groups]]`: `models`, `gemini`, `quota_guard`); delete `packages/gemini/`; formalize `QuotaBucketMeta` (`poolKind`, `staleAfterMs`, `guardrail`, `errors429Tracked`) in `packages/models/src/quota.rs` and `packages/telemetry`; consolidate downstream provider adapters onto the single normalized Store contract. | `doctor.sh --strict`, `models` + `quota` + `telemetry` unit/RPC contract tests (incl. `[plugins.gemini].enabled = false` & `[plugins.quota_guard].enabled = false`), `pre_push_audit.sh` |
| **`W1`** | **Rolled-Up Settings & Sparse `toml_edit` Backend:** Add `impromptu_services::settings_patch::patch_user_config_toml()` (`toml_edit::DocumentMut` comment/format/unknown-key preservation, sparse default omission/pruning, `baseHash` CAS, atomic `0600` write, zero mutation of `state_dir()/*.default.toml`); export `[config_schema]` from core + all built-in plugins & `[[groups]]`; serve `GET/PATCH /api/settings` with 6-layer `build_config_provenance`, opaque `secretState`, `pendingRestartKeys`, and live `config/reload` fan-out. | Property & golden TOML preservation tests, schema-default parity test across all plugins, secret-redaction + `409` CAS + `env`/`cli` lock + tainted-caller `403` + live hot-reload integration tests |
| **`W2`** | **`packages/workbench` Shell, Passive Topbar, Active Bottom Bar, Omnibox, Feedback & Settings UI:** Create `packages/workbench` (`Workbench`); mount side-by-side at `/?layout=mvp` (legacy `/` untouched); ship `default.layout.json`, passive top-right `workbench.topbar` (`quota` + `agents` icon-only slots), active icon-only `workbench.bottombar` (`←` Back [disabled/muted at root, `0 px` shift] · Chat [`message-circle`] \| `workbench.omnibox` \| Feedback [`message-square-warning` `!`] · Settings [`settings` gear], plus mobile `repeat(4, 1fr)` `>= 44 px` slots + `env(safe-area-inset-bottom)` hiding on virtual keyboard), `workbench.feedback` (silent secret-masked capture + lazy `<imp-canvas-annotator>` + `packages/feedback` submit), `workbench.settings`, and exact 2-shortcut default keymap (`Mod+Shift+f`, `Mod+Shift+p`). | Unit tests (Omni/Thread target matrix, draft isolation, keymap = exact 2 defaults + user chord extension) + `IMP_REQUIRE_CDP=1` Chrome CDP covering icon-only chrome, `0 px` Back shift, mobile `repeat(4, 1fr)` + keyboard hide, omnibox, feedback round-trip, sparse settings save/reset/undo, and offline queue |
| **`W3`** | **`packages/models/ui/` (Icon-Only `quota_pill` + `Quota` Projection View):** Ship pure `evaluateQuotaRisk()` + passive top-right icon-only `models.quota_pill` (`aria-label` + tooltip + hover popover, click opens `Quota`) and `models.quota` (`Models` + `Slots & Pools` tabs over `<imp-kpi>`, `<imp-meter>`, `<imp-plot>`, `<imp-table>`, `<imp-drawer>`, `Set as Default`). | Exhaustive unit suite (unmetered/unused/disabled exclusion, 10%/25%/burn/guardrail/429 thresholds, hysteresis, stale + post-reset handling) + `IMP_REQUIRE_CDP=1` CDP across healthy, warn, danger, stale, and empty datasets |
| **`W4`** | **`packages/swarm/ui/` v0 (`feed`, `thread`, `agents_pet`, `agents` — Single Omni-Chat, `0` Channels):** Ship Fenwick-virtualized single Omni-Chat `swarm.feed` over shared Store graph nodes/edges (`<imp-markdown>`, `<imp-frame>`, resolved `aux://` chips + reader dialog, smart tail-pin, frozen unread divider, optimistic send), optional collapsible `swarm.thread` (`Esc`/`←` close + focus restore), 4-mood top-right animated cat pet `swarm.agents_pet` (`aria-label` + tooltip, click opens `Agents`), and `swarm.agents` projection view cross-linking into Omni-Chat. | Unit suite (Store graph edge projection, 4-mood cat pet classifier + hysteresis, unread/mention state) + `IMP_REQUIRE_CDP=1` CDP (50k-msg virtual scroll, desktop/compact/mobile/VK thread reflow, `<imp-frame>` CSP/theme/key-bubble, `aux://` chips, offline send + dedup) |
| **`W5`** *(Complete — `W5a` + `W5b`)* | **Side-by-Side Parity Gate, Default Flip & Legacy Cutover:** `W5a` promoted `packages/workbench/ui/layouts/default.layout.json` to `/` default; `W5b` deleted superseded legacy `ui/widgets/`, `ui/sdk/`, `ui/tmux/`, `clients/web/src/tmux_ui/`, `ui/layouts/*.tmux`, `ui/presets/`, `ui/assets/`, `clients/web/components/{legacy_*,feedback_fab,feedback_modal}.ts`, `clients/web/core/{workspace,view_spec,store_client,sse_mux,selection_bus}*`, `compat.css`, dead `plugins/*/assets/`, and dead `clients/web/src/{api_windows,command_palette_widget,models_widget}.rs`, enforcing retired paths in `doctor.sh --strict`. | Full `IMP_REQUIRE_CDP=1` sweep, `build_frontend.sh --check`, `doctor.sh --strict`, `pre_push_audit.sh`, and standalone domain-free `ui/` embed smoke test |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 6.2 Mandatory Parity & Edge-Case Acceptance Oracles (Before `W5` Default Flip)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| # | Must-Handle Invariant | Deterministic Test Oracle |
|---:|---|---|
| 1 | **Icon-only eyes-top/hands-bottom chrome, mobile `repeat(4, 1fr)` & direct manipulation** | CDP asserts `<= 2` passive icon-only status controls in top-right (`quota`, `agents` cat pet, each with non-empty `aria-label` + tooltip, `0` visible label text), exact `4` icon-only controls in `pane-bottombar` (`←` Back [disabled at root, `0 px` icon shift on enable/disable], Chat [`message-circle`], Feedback [`message-square-warning` `!`], Settings [`settings` gear]), `repeat(4, 1fr)` equal-width `>= 44×44 px` mobile slots below Omnibox with `env(safe-area-inset-bottom)` (hidden/`inert` when `--imp-inset-kb > 0`), `0` channel sidebars/drawers, `0` visible per-pane titlebars at rest, `0 px` thread pane width when `param.thread === ''`, `<= 1 px` horizontal overflow at `1440`, `1280`, `1024`, `768`, `390`, and `320 px` across light & dark themes, plus working hairline resize, drag-collapse + `8 px` edge-peek, and `chrome="quiet"` grab-to-split/swap/float + `/undo` & `/layout reset` with `0` draft/scroll loss. |
| 2 | **Strict default keymap** | Unit + CDP assert `key.activeBindings('builtin')` equals `{ 'Mod+1'..'Mod+9', 'Mod+Comma', 'Mod+Shift+f', 'Mod+Shift+p', 'Mod+p' }` only; pressing `Mod+0`, `Mod+k`, `Mod+[`, `Mod+]`, `Mod+Shift+a`, `Mod+Shift+r`, `?`, `/`, `g c`, `Space` outside inputs triggers `0` workbench commands; `Mod+,` opens Settings from any view (idempotent on Settings, respects `focus.capture`/`modal`/IME, editable/unbindable/resettable); `Mod+1..9` switches to the 1-based Nth live `resolvedNav.pinned` view (`0 ms`, `preventDefault()`, preserving unsent drafts, closing transient `?`/omnibox popups, tracking reorder/pin/unpin/plugin disable, no-oping when out of range, already active, or blocked by a modal/focus-capture input); `Mod+p` focuses the omnibox without `?` (calling `preventDefault()`); adding, overriding, or unbinding a chord in `[ui.shortcuts.plugins.*]` / `[ui.shortcuts].bindings` activates live via `config.updated` and restores on Reset. |
| 3 | **Omnibox target & draft determinism** | Unit + CDP walk Omni-Chat (type `"A"`) → open reply on `msg-42` (type `"B"`) → switch `Chat → Quota → Agents → Settings` (assert chip `Thread #42 ×` and value `"B"`) → press `×` (assert `omni` target, value `"A"`, append `"+"`) → return `Chat` & press `Esc`/`←` on thread (assert `omni`, value `"A+"`) → reopen `msg-42` (assert `"B"`) → reload `F5` (assert `"B"` restored in `<= 50 ms`) → kill server, send 2 messages, restart server (assert exact 2 committed in order, `0` duplicates). |
| 4 | **Sparse user `config.toml` safety** | Integration + CDP start with commented `config.toml` containing unknown 3P section + secret `api_key = "sk-test-..."` + `--ui-port 7799` CLI flag: (a) edit `ui.theme = "warm-paper"` → diff shows ONLY `[ui]\ntheme = "warm-paper"` added, all comments & secret byte-identical; (b) `Reset` `ui.theme` → original file restored byte-for-byte; (c) set `swarm.count` to its default `3` → `0` diff; (d) `ui.port` shows `7799` locked `Set by --ui-port`, `PATCH` rejected `409`; (e) edit hot field → live `config/reload` with `0` restart; edit restart field → `Restart required` badge/banner clears on revert; (f) concurrent external edit triggers `409 E_CONFIG_CHANGED`; (g) `sk-test` appears `0` times in HTTP JSON, DOM, `ui.inspect()` WebMCP output, and captured Feedback PNG/context. |
| 5 | **Quota danger signal-to-noise** | Unit + CDP verify: (a) `no_limit`, `unknown`, disabled-provider, `hidden`, and zero-agent/zero-usage/unconfigured `0%` buckets render a calm neutral icon with `0` alert overlay; (b) active `22%` pool or steep burn projecting `< 5%` at reset renders icon-only `warn` `▲` + `aria-label`/tooltip; (c) active `8%` pool, active `429` circuit-open, or tripped shared-slot guardrail renders icon-only `danger` `●` + `aria-label`/tooltip; (d) idle overloaded shared slot (`0` user reqs) keeps top-right quiet; (e) sample older than `staleAfterMs` renders `stale` `◌` (and post-reset stale `3%` does NOT show false red); (f) hysteresis prevents oscillation across `9.5% ↔ 10.5%`; (g) clicking the icon opens `view=quota`. |
| 6 | **Single Omni-Chat graph projection, resilience & modular disable** | CDP verifies: (a) `0` channels rendered in MVP and messages with `reply_to`/`mentions`/`about`/`cites` Store graph edges appear in chronological Omni-Chat and cross-link cleanly from `Agents` (with `←` Back returning to `Agents`); (b) `aux://` renders resolved human title chip and opens reader dialog; (c) `<html-inline>`/`<html-widget>` renders themed in opaque `<imp-frame>` and bubbles `Mod+Shift+p`/`Mod+Shift+f`/`Escape`; (d) booting with `models`, `swarm`, or `feedback` individually disabled yields `0` console errors, `0` HTTP `>= 400`, and clean slot handling; (e) `doctor.sh --strict` and `pre_push_audit.sh` exit `0` with `0` internal symbols and `0` cross-plugin imports. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 6.3 Deferred Post-MVP Plugin Bring-Back Order

After `W5` flips the default layout, remaining surfaces return incrementally as
self-contained plugin projection views over the same shared Store graph (reusing
`clients/web/{theme, core, components}` without touching `clients/web/core/` and without trapping
messages in separate mini-chat silos — each opens via `/` in
`workbench.omnibox`, saved user layouts under
`~/.config/impromptu/ui/layouts/*.layout.json`, or explicit bottom-bar space
additions):

1.  **Unified Work/Plan Projection & Structured Inbox
    (`packages/swarm/ui/{work,board,inbox}`):** Single nested
    outline/board/inbox
    projection over shared Store graph nodes linked to Omni-Chat messages
    (avoiding disconnected multi-tracker sprawl; optional saved topic/channel
    filters layer cleanly as graph-edge queries rather than message containers).
2.  **Knowledge Presentation Pane & Collaborative Docs
    (`packages/knowledge/ui/{aux,docs}`):** Upgrades v0's lightweight `aux://`
    reader `<imp-dialog>` into a full versioned presentation split/drawer
    (revision diff, multi-plot reports, datasets) plus block-based collaborative
    pages and inline databases.
3.  **Feedback Triage & Friction Observatory (`packages/feedback/ui/triage`,
    `packages/telemetry/ui/friction`):** In-app triage queue for submitted
    feedback items (v0 already handles capture, submission, and
    `feedback_flywheel` P0 promotion) and automated friction/error cluster
    rollups.
4.  **Conversation Branches, Live Trajectory & Tape
    (`packages/turn/ui/{branches,trajectory}`, `packages/tape/ui/timeline`):**
    Fork-tree navigation, streaming reasoning/tool-call trace inspector
    (`<imp-reasoning>`, `<imp-tool-card>`, `<imp-diff-view>`), and deterministic
    tape replay.
5.  **Store Explorer, Skills Manager & Workbench Studio
    (`state/store/ui/explorer`, `packages/skills/ui/manager`,
    `packages/workbench/ui/{inspector,gallery,studio}`):** Tag/edge/table
    browser, skill toggle & `SKILL.md` viewer, live plugin/hook/WebMCP/outbox
    DAG inspector (`<imp-graph>`), `*scratch*` dry-run console, 122-component
    visual matrix, interactive theme/keymap studio, and optional
    `vim`/`tmux`/`emacs` chord presets.

--------------------------------------------------------------------------------

## 7. Declarative Plugin-Owned Pages (`[[ui.pages]]`)

### 7.1 Design Mandate & Superseded Hardcoded Seams

Every non-shell Workbench page (`chat`, `agents`, `tasks`, `flywheel`, `quota`,
and any out-of-process or third-party page) `MUST` be owned by the plugin that
provides it and declared via one canonical `[[ui.pages]]` table in that plugin's
`plugin.toml`. Omitting or disabling a plugin omits its pages completely — with
zero residual DOM panes, rail/bottombar icons, routes, `/slash` or
`workbench.view.*` commands, omnibox layout/focus entries, page-search targets,
or "plugin disabled" placeholder panes — and requires zero edits to
`packages/workbench/`, `clients/web/`, `core/`, or `imp/` (`0 LOC` in `core/` and
`imp/`).

This section supersedes the closed six-view wiring in §§1–6 and commits to a
single contract with zero legacy alias keys:

-   **`packages/workbench/{plugin.toml,src/lib.rs}`:** Deletes closed
    `enum WorkbenchView`, the fixed `default_view` JSON Schema `enum`, the eight
    sibling `[[ui.layouts]]` entries carrying `requires_plugin` (`chat`,
    `tasks`, `flywheel`, `quota`, `slots`, `models`, `guardrails`, `agents`),
    and the built-in `chat` `[[ui.chrome]]` entry. `packages/workbench` declares
    only shell-owned `settings` and lazy `drafts` (`nav = "none"`,
    `nav_order = 22`, user-pinnable, shell-secondary fallback after `settings`)
    under `[[ui.pages]]`, its own `default` layout reset entry, and shell-only
    chrome (`back`, `feedback`).
-   **`packages/workbench/ui/` (`layouts/default.layout.json`, `shell.ts`,
    `bottombar.ts`, `topbar.ts`, `omnibox.ts`, `offline_cache.ts`, and
    `index.ts`):** Deletes hardcoded `WORKBENCH_VIEW_IDS` (positional slot jumps
    index ordered enabled nav pages), `isWorkbenchViewId`, sibling children in
    `default.layout.json`, `PAGE_SEARCH_META`, `THREAD_PAGE_SEARCH_META`,
    `resolveChatPageSearchScope`, `VIEW_WIDGET_OWNERS`,
    `KEEP_INACTIVE_FILTER_WIDGETS`, `WORKBENCH_VIEW_FILTER_KEYS`, `'chat'` in
    `BUILTIN_NAV_IDS` and `MountedWorkbenchBottombar.buttons`, sibling entries
    in `VIEW_TITLES`, `CORE_SLASH_ALIASES`, and `FOCUS_STEP_CHOICES`, sibling
    `if (cur.view === ...)` branches in `buildWorkbenchBreadcrumbs`,
    `hasDetailRoute`, `goBack`, `Escape`, and `pluginPriority`, Workbench-owned
    `swarm.message.send` / `swarm.thread.{open,close}` /
    `workbench.chat.{find,mark_read}` / `workbench.model.set` commands, and
    view-ID branches in `rankBootSnapshot`. `WorkbenchViewId` widens to
    `string`.
-   **`packages/{swarm,tasks,flywheel,models}/plugin.toml`:** Replaces legacy
    `[ui].route`, `[ui].stylesheets`, `[[ui.omnibox_providers]]`, and
    page-duplicating `[[ui.chrome]]` view entries with `[[ui.pages]]` (plus
    `[ui].styles`). Non-page UI plugins (such as `packages/speech2text`) omit
    `[[ui.pages]]` and keep contributing non-page widgets and commands only.

### 7.2 Canonical `[[ui.pages]]` Manifest Schema

`[[ui.pages]]` lives inside `[ui]` in `plugin.toml`. `core::plugin` ignores
`[ui]` via `#[serde(default)]` on `PluginManifest`
(`core/src/plugin/manifest.rs`), so kernel manifest parsing stays untouched
(`0 LOC`). First-party ESM plugins, out-of-process `core::rpc` v1 plugins, and
asset-only bundles in `plugin_roots` share the exact same schema:

```toml
[ui]
entry = "ui/dist/index.js"    # required for "module"; optional for "frame"
styles = ["ui/tasks.css"]
widgets = ["tasks.board", "tasks.detail"]

[ui.omnibox]
enabled = true

[[ui.pages]]
id = "tasks"
title = "Tasks"
description = "Open Tasks board, decision queue, and workstream DAG."
icon = "check-square"
aria_label = "Tasks"
nav = "primary"               # "primary" | "actions" | "none"
nav_order = 30
default_priority = 20
mode = "module"               # "module" | "frame"
layout = "split"              # "pane" | "split"
widget = "tasks.board"
detail_widget = "tasks.detail"
detail_title = "Task"
detail_param = "task"
params = ["task", "tab", "scope", "focus", "status", "q"]
param_defaults = { status = "all" }
filter_params = ["tab", "scope", "status", "q"]
keep_inactive_filters = true
unwind_params = ["task", "focus"]
slash = "tasks"
slash_arg_param = "focus"
omnibox = true
focus = true

[ui.pages.split]
ratios = [0.58, 0.42]
min_sizes_px = [340, 320]
persist_key = "tasks.split"
allow_swap_float = false
drawer_below_px = 1120
stack_below_px = 768

[ui.pages.search]
enabled = true
label = "Tasks"
placeholder = "Search tasks on this page…"
icon = "check-square"
detail_label = "Task"
detail_placeholder = "Search this task…"

[ui.pages.offline]
node_tag_tiers = [["task", "goal"], ["actor", "agent", "channel"]]
row_table_tiers = []
row_budget_pct = 25
edge_budget_pct = 15
```

An out-of-process or asset-only plugin shipping a sandboxed `<imp-frame>` page
without host-realm `ui/dist/index.js` uses the same table with `mode = "frame"`
and `frame_entry = "ui/dist/page.js"` (and optional `detail_frame_entry` when
`layout = "split"`).

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Key | Type & Default | Normative Contract |
|---|---|---|
| `id` | `string` *(required)* | Canonical `/?view=<id>` slug matching `^[a-z][a-z0-9_-]{0,31}$` (`1..=32` ASCII bytes). Generates `<imp-pane>`/`<imp-split>` `id="<id>"` (`data-wb-view="<id>"`) and `workbench.view.<id>`. Non-`workbench` plugins `MUST NOT` use shell-reserved tokens (§7.5). |
| `title` | `string` *(required)* | Trimmed single-line label (`1..=48` chars, zero control chars) for root breadcrumb, pane title, default `aria_label`, command title, and omnibox/focus items. |
| `description` | `string` (`"Open <title>."`) | Trimmed single-line summary (`1..=160` chars) for `workbench.view.<id>`, `/<slash>`, and `?` omnibox entries. |
| `icon` | `string` *(required)* | Registered `<imp-icon>` slug (`^[a-z][a-z0-9-]{0,31}$`) used in rail/bottombar nav, omnibox items, and default page search. |
| `aria_label` | `string` (`title`) | Accessible name, collapsed `<imp-tooltip>` text, and default expanded-rail label (`1..=64` chars) on the generated nav control. |
| `nav` | `"primary" \| "actions" \| "none"` (`"primary"`) | `"primary"` mounts in the primary nav cluster (vertical `#pane-rail` at `>= 600 px` `RAIL_BREAKPOINT_PX`, expanded by default at `>= 1024 px` `RAIL_EXPAND_BREAKPOINT_PX` and collapsible via `workbench.nav.toggle_rail`; phone bottom thumb grid at `< 600 px`) after `back`; `"actions"` mounts in the pinned trailing cluster (e.g. `settings`); `"none"` emits zero nav button while keeping `/?view=<id>`, commands, and omnibox routing active. |
| `nav_order` | `i32` (`50`, `0..=999`) | Ascending sort key within its `nav` cluster; ties break by ascending lexical `id`. Ignored when `nav = "none"`. |
| `nav_widget` | `string?` (`none`) | Optional icon-only chrome widget kind (`<plugin_prefix>.<kind>`, requires `mode = "module"`) mounted inside the page's nav slot (e.g. `swarm.agents_pet`, `models.quota_pill`). Renders the declarative `icon` button with zero shift until the plugin module registers the widget, and routes activation to `navigateView(id)`. |
| `default_priority` | `i32` (`500` if `nav = "primary"`, `900` otherwise; `0..=1000`) | Ascending landing rank used when no explicit `?view=` is in the URL and `[plugins.workbench].default_view` is `""` or unavailable. Ties break by `(default_priority, nav_order, id, plugin)`. `1000` is reserved for `workbench`'s `settings` fallback so any enabled non-`settings` page wins by default. |
| `mode` | `"module" \| "frame"` (`"module"`) | `"module"` mounts `widget` (and `detail_widget`) from the plugin's confined ESM `[ui].entry` (`ui/dist/index.js`); `"frame"` mounts `frame_entry` (and `detail_frame_entry`) inside an opaque-origin capability-scoped `<imp-frame>` (`clients/web/src/frame.rs`) with zero host-realm script execution. |
| `layout` | `"pane" \| "split"` (`"pane"`) | `"pane"` mounts one quiet `<imp-pane>` (`surface = 2`); `"split"` mounts a responsive horizontal master-detail `<imp-split>` whose detail `<imp-pane>` (`surface = 1`, `edgePeek = true`) opens iff `params[detail_param] !== ""` (`0 px`, `hidden`, `inert`, `data-detail-hidden="true"`, and `data-pane-inactive="true"` with `content-visibility: hidden` when closed; `mode = "module"` `detail_widget` instances stay mounted warm across close/reopen and view switches and unmount on plugin disable/reload, page/widget unregister, store/principal reset, 401/sign-out, and `destroy()`, while `mode = "frame"` details unmount on close). |
| `widget` / `detail_widget` | `string?` | Required for `mode = "module"` (`detail_widget` required iff `layout = "split"`). Must match `^[a-z][a-z0-9_-]{0,62}\.[a-z][a-z0-9_-]{0,62}$` with `<plugin_prefix>` equal to owning `name` or `name` with `-` normalized to `_`. |
| `frame_entry` / `detail_frame_entry` | `string?` | Required for `mode = "frame"` (`detail_frame_entry` required iff `layout = "split"`). Confined relative path `ui/dist/<rel>.js` (or `.mjs`) present in the plugin's verified asset tree; serialized by the server as `<base_path>/plugin-assets/<plugin>/<sha16>/ui/dist/<rel>.js`. |
| `detail_title` | `string` (`title`) | Trimmed single-line title (`1..=48` chars) for the detail pane and default detail breadcrumb/search scope when `layout = "split"`. |
| `detail_param` | `string?` | Required iff `layout = "split"` (forbidden on `"pane"`). Param key in `params` controlling detail pane visibility and `openDetail` / `closeDetail` state (e.g. `"thread"`, `"task"`). |
| `split` | `table?` | Valid only when `layout = "split"`: `ratios = [f64, f64]` (default `[0.60, 0.40]`, each `0.20..=0.80`, sum `1.0 ± 0.001`), `min_sizes_px = [u32, u32]` (default `[340, 300]`, each `200..=960`), `persist_key = string` (default `"page.<id>.split"`, `^[a-z][a-z0-9._-]{0,63}$`, stored under `wbStorageKey(instanceId, ...)`), `allow_swap_float = bool` (default `false`; gates `/swap` and `/float`), `drawer_below_px = u32` (default `1120`), `stack_below_px = u32` (default `768`, `< drawer_below_px`). |
| `params` | `string[]` (`[]`, `<= 16`) | URL/route parameter keys owned by the page (`^[a-z][a-z0-9_]{0,31}$`, excluding reserved `view`, `layout`, `token`). Forms the `argsSchema` of `workbench.view.<id>` and the projection delivered to the page's mounted widgets or `<imp-frame>`. |
| `param_defaults` | `map<string, string>` (`{}`) | Per-param default values (`<= 64` chars, keys `⊆ params`; omitted keys default to `""`). Values equal to their default are elided when serializing URLs. |
| `scope_param` | `string?` (`none`) | Optional sub-scope key in `params` (e.g. `"channel"` on `chat`) that sub-buckets remembered `filter_params` as `<id>:<scope>` and triggers mobile composer blur on scope switches. |
| `filter_params` | `string[]` (`[]`, `⊆ params`) | Keys persisted per `(page.id, scope)` by `WorkbenchViewFilterStore` and restored on bare navigation to `id`. |
| `keep_inactive_filters` | `bool` (`true`) | When `true`, keep-alive widgets on this page retain their remembered `filter_params` while inactive (preventing background reload/reset churn); when `false`, inactive widgets receive clean default filter values. |
| `unwind_params` | `string[]` (`[]`, `⊆ params`) | Ordered detail/drill-down keys cleared on `←` Back (`workbench.nav.back`), base-layer `Escape`, and root-breadcrumb activation when `navStack` is empty (`detail_param` is prepended automatically for `"split"` if omitted). Any non-default value enables `canGoBack` and appends a fallback detail breadcrumb until an `imp-workbench-breadcrumb` override for `view === id` arrives. |
| `aliases` | `table[]` (`[]`, `<= 8`) | Owned route and sub-layout aliases: `{ id, params = {}, title?, description?, icon?, slash?, slash_arg_param?, omnibox = true }`. `/?view=<alias.id>` resolves to `view = <page.id>`, merges `alias.params` for keys absent in the URL, and canonicalizes the URL via `replace`. When `omnibox = true` (and `[ui.omnibox].enabled = true`), registers a `?` layout entry and `/focus <alias.id>` target; when `slash` is set, registers `/<alias.slash>`. |
| `aux_views` | `table[]` (`[]`, `<= 4`) | Reusable auxiliary sub-views (`deny_unknown_fields`): `{ id, title?, description?, contexts, paradigm?, block?, spec_ref?, size_slot = "sm", max_rows = 5 }`. `id` matches `^[a-z][a-z0-9_-]{0,31}$` (non-proto, unique per page); `contexts` lists `1..=3` of `"hover" \| "glance" \| "inline"` (each context claimed at most once per page); `paradigm` is `"imp.view@1" \| "imp.doc@1" \| "imp.module@1"` (inferred as `"imp.view@1"` when `spec_ref` is set, else `"imp.module@1"` when `block` is set). `"imp.module@1"` requires compiled Ring 1, `mode = "module"`, an owned `[[ui.blocks]]` `block`, and no `spec_ref`; `"imp.view@1"` / `"imp.doc@1"` require a confined, verified `spec_ref` under `ui/` or `assets/` (outside `dist/`, `.json`). `size_slot` is `"sm" \| "md"`; `max_rows` is `1..=5`. `specUrl`, `capabilities` (strictly read-only `ui.read` / `state.read[:<scope>]`, wildcards stripped on non-Ring-1 and tainted entries), and `tainted` are server-derived (never self-asserted); non-Ring-1 entries require `Capability::Widgets`, strip `"imp.module@1"`, and drop immediately on plugin disable. |
| `slash` | `string?` (`id`) | Optional `/<slash>` trigger (`^[a-z][a-z0-9_-]{0,31}$`; set `""` to disable) dispatching `workbench.view.<id>`. Never overrides shell-reserved slash verbs (§7.5). |
| `slash_arg_param` | `string?` (`none`) | Key in `params` populated from a bare trailing argument in `/<slash> <arg>` (e.g. `/tasks task-42` -> `{ focus: "task-42" }`, `/notes auth` -> `{ q: "auth" }`). |
| `omnibox` | `bool` (`true`) | When `true` and `[ui.omnibox].enabled = true`, projects the page into `workbench.omnibox.layouts` (`?` trigger) and `workbench.omnibox.go` (`>` Go trigger), and exposes `workbench.view.<id>` in `/` command autocomplete. |
| `focus` | `bool` (`true`) | When `true`, registers `id` (and aliases with `omnibox = true`) in `workbench.focus.set` and `/focus ` step suggestions. |
| `search` | `table` (`{ enabled = true }`) | Page-scoped omnibox `?` search metadata (unified inside the docked `#workbench-omnibox` upward popup; Workbench strips dedicated topbar `icon: 'search'` buttons and surfaces active filters in a `0px`-when-inactive `[data-part="active-filters"]` strip inline in `#pane-topbar`, or folds shortcut-only filters into matching visible pressed `BreadcrumbBadgeAction.filterKey` header badges): `enabled` (`true`), `label` (`title`), `placeholder` (`"Search <title>…"`), `icon` (`page.icon`), and for `layout = "split"` optional `detail_label` (`detail_title`), `detail_placeholder` (`"Search <detail_label>…"`), and `detail_action_id` (e.g. `"search-thread"`). With an open non-hidden detail pane, `?` search automatically targets the detail scope on viewports `< stack_below_px`, when the detail pane is focused, or when the omnibox targets it (exposing scope-switch chips on visible split/drawer layouts). |
| `offline` | `table?` (`none`) | Declarative `BootSnapshot` ranking hints (`offline_cache.ts`): `node_tag_tiers` (`string[][]`, `<= 6` tiers of `<= 8` tags), `row_table_tiers` (`string[][]`, `<= 4` tiers of `<= 8` tables), `row_budget_pct` (`0..=90`, default `25`), and `edge_budget_pct` (`0..=50`, default `15`, with `row_budget_pct + edge_budget_pct <= 95`; remainder forms the node budget with unused-headroom cascade). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**Runtime page enrichment & live badges (zero duplicate declaration):** Static
page identity, layout, routing, nav order, and search metadata come strictly
from `[[ui.pages]]` (and `MountWorkbenchOptions.initialPages` in headless
tests). Loaded ESM plugins attach live reactive behavior to pages they already
own via `WorkbenchPluginContribution` (`registerPlugin`):

```ts
export interface WorkbenchPageRuntimeHook {
  readonly id: string; // owned page id declared by `contribution.plugin`
  readonly indicator?: ReadonlySignal<ChromeIndicator | null>;
  readonly unread?: ReadonlySignal<{
    readonly count: number;
    readonly mentions?: number;
    readonly waiting?: number;
  }>;
  readonly renderPopover?: ChromeSlotContribution['renderPopover'];
  readonly auxData?: ReadonlySignal<WorkbenchAuxViewSnapshot | null>;
  readonly getAuxData?: (
    ctx: WorkbenchAuxViewContext,
  ) => WorkbenchAuxViewSnapshot | null;
  readonly renderAuxView?: (
    container: HTMLElement,
    ctx: WorkbenchAuxRenderContext,
  ) => void | (() => void);
  readonly parseSlashArgs?: (
    raw: string,
  ) => Readonly<Record<string, string>> | null;
  readonly onUnwindDetail?: (
    params: Readonly<Record<string, string>>,
    ctx: { readonly state: StateController },
  ) => Readonly<Record<string, string>> | null;
}

export interface WorkbenchComposerChannel {
  readonly id: string;
  readonly label: string;
  readonly description?: string;
}

export interface WorkbenchComposerContribution {
  readonly commandId: string;        // e.g. 'swarm.message.send'
  readonly targetPageId: string;     // e.g. 'chat'
  readonly detailParam?: string;     // e.g. 'thread'
  readonly scopeParam?: string;      // e.g. 'channel'
  readonly placeholder?: string;
  readonly detailPlaceholder?: string;
  readonly supportsAttachments?: boolean;
  readonly getChannels?: () => readonly WorkbenchComposerChannel[];
}
```

`WorkbenchPluginContribution` gains optional
`pageHooks?: readonly WorkbenchPageRuntimeHook[]` and
`composer?: WorkbenchComposerContribution`, both scoped to the plugin's
`AbortSignal` and rejected if `hook.id` is not owned by `contribution.plugin`
(generic `imp-workbench-view-unread` and `imp-workbench-mark-read` events also
key off any active `page.id`). `ChromeIndicator` (primary count/cap/tone/glyph,
optional bottom-end `secondary: ChromeSecondaryBadge`, custom `sprite`, tooltip,
and `ariaLabel`) renders identically on declarative icon buttons across
`#pane-rail` and the mobile bottom bar, while `nav_widget` resolves the named
widget from the plugin's `registerWidgets` / `widgets` map. Non-page
`ChromeSlotContribution` remains strictly for non-page chrome controls
(`top-status` indicators and action triggers) and replaces the closed page-ID
union on `ChromeSlotContribution.id` with validated lowercase slugs.

### 7.3 Page Ownership Matrix & Absence / Disablement Semantics

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Plugin | Owned `[[ui.pages]]` | Nav & Order | Default Priority | Layout & Widgets / Frame | Owned Params, Aliases & Runtime Hooks |
|---|---|---|---|---|---|
| `packages/swarm` | `chat` | `primary` · `20` (`message-circle`) | `10` | `split` (`[0.64, 0.36]`, `[360, 300]`, `persist_key = "swarm.chat.split"`, `allow_swap_float = true`): `swarm.feed` + `swarm.thread` on `detail_param = "thread"` | `params = ["channel", "thread", "focus", "q", "filter"]`, `scope_param = "channel"`, `filter_params = ["q", "filter"]`, `keep_inactive_filters = false`, `unwind_params = ["thread"]`, `slash = "chat"`, `search.detail_action_id = "search-thread"`, `offline` message/channel/actor/reaction tiers; runtime `unread` badge hook, `composer` (`swarm.message.send`, `targetPageId = "chat"`, `detailParam = "thread"`), `swarm.thread.{open,close}`, `swarm.chat.{find,mark_read}` (`/find`), `@` mentions & `?` store provider |
| `packages/swarm` | `brief` | `primary` · `21` (`inbox`) | `21` | `split` (`[0.60, 0.40]`, `[360, 320]`, `persist_key = "swarm.brief.split"`): `swarm.brief` + `swarm.brief_detail` on `detail_param = "item"` *(lazy `ui/dist/brief{,_detail}.js`)* | `params = ["item", "q"]`, `filter_params = ["q"]`, `keep_inactive_filters = false`, `unwind_params = ["item"]`, `slash = "brief"`, `search.placeholder = "Search Brief or #tag…"`, `aux_views = ["digest"]`; runtime Decide-only `indicator` badge (hidden at `0`, `chrome_summary.brief_decide` / generic `page_badges.brief`), `detailReplyCommandId = "swarm.brief.reply"` + `canReplyDetail` (Decide IDs only), `onRefresh`, `onViewStateChange` (`specs/brief.md`) |
| `packages/swarm` | `agents` | `primary` · `40` (`cat`, `nav_widget = "swarm.agents_pet"`) | `40` | `split` (`[0.60, 0.40]`, `[360, 320]`, `persist_key = "swarm.agents.split"`): `swarm.agents` + `swarm.agent_detail` on `detail_param = "agent"` (also docks `human` and `focus` in Workbench) | `params = ["agent", "human", "focus", "status", "q"]`, `param_defaults = { status = "all" }`, `filter_params = ["status", "q"]`, `keep_inactive_filters = false`, `unwind_params = ["human", "agent", "focus"]`, `slash = "agents"`, `slash_arg_param = "status"`, `offline` actor/task/channel tiers; runtime `onUnwindDetail` jumping to `chat` when unwinding `human` |
| `packages/tasks` | `tasks` | `primary` · `30` (`check-square`) | `20` | `split` (`[0.58, 0.42]`, `[340, 320]`, `persist_key = "tasks.split"`): `tasks.board` + `tasks.detail` on `detail_param = "task"` | `params = ["task", "tab", "scope", "focus", "status", "q"]`, `param_defaults = { status = "all" }`, `filter_params = ["tab", "scope", "status", "q"]`, `unwind_params = ["task", "focus"]`, `slash = "tasks"`, `slash_arg_param = "focus"`, `offline` task/goal/actor tiers; runtime `indicator` (`watcher.indicator` preset + secondary blocked badge) & parent `subtask_of` `onUnwindDetail` |
| `packages/flywheel` | `flywheel` | `primary` · `35` (`pinwheel`) | `30` | `pane`: `flywheel.dashboard` | `params = ["tab", "window", "scope", "executor", "source", "focus"]`, `filter_params = ["window", "executor", "source"]`, `unwind_params = ["focus", "scope", "executor", "source"]`, `slash = "flywheel"`, `slash_arg_param = "scope"`; runtime `indicator` (`sharedBadgeIndicator` health/bottleneck badge) & `parseSlashArgs` (`6h\|24h\|4d\|7d` -> `window`, else `scope`). Retained as `packages/flywheel`'s first-class page for repo-generic Project Health suites, monotonic ratchets, triage, and merge/promote-train telemetry |
| `packages/models` | `quota` | `primary` · `50` (`gauge`, `nav_widget = "models.quota_pill"`) | `50` | `split` (`[0.60, 0.40]`, `[360, 320]`, `persist_key = "models.quota.split"`): `models.quota` + `models.quota_detail` on `detail_param = "focus"` (also docks `pool` via `isDetailOpen`) | `params = ["tab", "window", "scope", "metric", "series", "slot", "focus", "pool", "model", "q"]`, `filter_params = ["window"]`, `unwind_params = ["focus", "pool", "model"]`, `slash = "quota"`, `slash_arg_param = "tab"`, `offline` (`row_budget_pct = 75`, `edge_budget_pct = 5`, `models`/`quota_buckets`/`quota_samples`/`usage` tier 0); `aliases`: `guardrails` (`{ tab = "guardrails" }`, `slash = "guardrails"`, `slash_arg_param = "focus"`, `icon = "shield-alert"`), `slots` (`{ tab = "slots" }`, `slash = "slots"`, `slash_arg_param = "focus"`), `models` (`{ tab = "slots" }`, `slash = "models"`, `omnibox = false`); owns `models.set_default` (`/model`) & `models.refresh` |
| `packages/workbench` | `settings` | `actions` · `100` (`settings`) | `1000` | `pane`: `workbench.settings` | `params = ["section", "q", "modified"]`, `filter_params = ["q", "modified"]`, `keep_inactive_filters = false`, `unwind_params = ["section"]`, `slash = "settings"`, `slash_arg_param = "section"`, `search.placeholder = "Search settings, keys, values…"`; shell also owns non-page `back` (`order = 10`), `feedback` (`order = 90`, gated on `packages/feedback`), topbar, rail/bottombar, omnibox, and calm empty-state fallback |
| `packages/workbench` | `drafts` | `none` · `22` (`edit`, user-pinnable) | `999` *(ranked after `settings` as shell-secondary fallback)* | `pane`: `workbench.drafts` *(lazy `ui/dist/drafts.js`)* | `params = ["q"]`, `filter_params = ["q"]`, `keep_inactive_filters = false`, `slash = "drafts"`, `slash_arg_param = "q"`, `search.placeholder = "Search drafts…"`; local-first Omnibox drafts list (most-recent-first, `<= 40px` desktop / `<= 56px` mobile rows, click/`Enter` flushes active draft and resumes exact sanitized originating view/params + `chipDismissedToOmni` + text/attachments/caret, or falls back to the default view with a warning toast when unavailable; `0 ms` reversible `Discard` + `Undo`; shell-owned runtime `indicator` page hook rendering a live tabular saved-draft corner count badge capped at `99+` when pinned, hidden at `0`, hydrated on cold boot when saved drafts exist, and cleared on sign-out/principal/store switch, with no topbar or omnibox trigger; excluded from `default.layout.json` and `hasOnlySettingsPage` empty-workbench counting) |
| `packages/speech2text` *(and other non-page plugins)* | *(none)* | — | — | `speech2text.mic` omnibox control only | Zero `[[ui.pages]]`, zero panes, zero nav slots, zero `workbench.view.*` routes |
| Out-of-process / 3P plugin in `plugin_roots` | `<slug>` (`1..=8` pages) | `primary` \| `actions` \| `none` at declared `nav_order` | Declared `default_priority` (default `500` / `900`) | `mode = "module"` (`<prefix>.<kind>`) or `mode = "frame"` (`ui/dist/<page>.js`), `pane` or `split` | Full page container, rail/bottombar icon, `/?view=<id>` + aliases, breadcrumb & `←` Back/`Escape` unwind, `workbench.view.<id>`, `/<slash>`, `?` layout & `/focus`, page search, and optional `offline` ranking — zero `workbench`/`ui` edits |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**Domain-free `packages/workbench/ui/layouts/default.layout.json`:** The
baseline
shell document declares only
`"params": { "view": { "default": "", "url": true } }` and the four shell slots
(`#pane-topbar`, `#pane-rail`, `#views` containing only `#settings` ->
`workbench.settings`, and `#pane-bottombar`). Enabled plugin pages materialize
dynamically into `#views` (lazily mounting their widget or `<imp-frame>` on
first activation, honoring `keepAlive` up to `maxKeepAlive`) and merge their
`params` / `param_defaults` into the active route table.

**Absence, disablement & dynamic lifecycle invariants:**

1.  **Complete omission on absent or disabled plugin:** When a plugin is absent
    from `[plugins]` / `plugin_roots` / `embedded_plugin_assets`, disabled via
    `[plugins.<name>].enabled = false` or group config (including
    `[flywheel].enabled = false` for `packages/flywheel`), or removed,
    `discover_mvp_plugin_bundles` excludes it from `enabled` (listing disabled
    names in `disabled`). Its `[[ui.pages]]` and `aliases` are absent from
    `GET /api/mvp/plugins`, inline `#imp-mvp-plugins`, and refreshed
    `snap:mvp_plugins`. Workbench mounts **zero** `<imp-pane>`/`<imp-split>`
    elements for those pages, **zero** rail or mobile bottombar buttons (so
    disabling `swarm` removes both `chat` and `agents`, disabling `tasks`
    removes `tasks`, disabling `flywheel` removes `flywheel`, and disabling
    `models` removes `quota` plus `guardrails`/`slots`/`models`), **zero**
    `workbench.view.<id>` or `/<slash>` commands, **zero** `?` layout or
    `/focus` targets, **zero** page-search targets, and **zero** network fetches
    for that plugin's JS/CSS/API endpoints.
2.  **Deterministic default-page resolution & zero-plugin landing:**
    `WorkbenchConfig.default_view` in `packages/workbench/src/lib.rs` is an open
    `String` defaulting to `""` (matching `plugin.toml`
    `[groups.config_schema.properties.default_view]`: `type = "string"`,
    `default = ""`, `maxLength = 32`, `pattern = "^(|[a-z][a-z0-9_-]{0,31})$"`,
    `"x-reload" = "hot"`). `resolveDefaultPageId(pages, configuredDefault)`
    evaluates:
    -   if `configuredDefault` is non-empty and matches an enabled primary page
        `id` or alias `id`, return that resolved page `id` (merging alias
        `params`);
    -   else return the enabled page with minimum
        `(default_priority, nav_order, id, plugin)` — landing on `chat` (`10`)
        in the full default stack, `tasks` (`20`) when `swarm` is absent,
        `flywheel`
        (`30`) when `swarm` and `tasks` are absent, `quota` (`50`) when only
        `models` + `workbench` are active, an out-of-process page (`500`) when
        only an out-of-process
        plugin + `workbench` are active, and `settings` (`1000`) when zero
        non-`settings` pages are enabled. When zero non-`settings` pages exist,
        `/?` renders `settings` cleanly with a calm single-line empty-workbench
        notice linking `section=plugins` (and if `#views` ever has zero
        mountable pages — e.g. a minimal host omitting `settings` — it renders a
        single domain-free `<imp-empty data-part="no-pages">` card with an
        `"Open Settings"` action when `settings` is registered), with zero
        broken controls, zero phantom panes, and zero console errors. In
        `workbench.settings`, `default_view` renders options from currently
        enabled `[[ui.pages]]` plus `"Automatic"` (`""`), while preserving a
        valid slug whose plugin is currently disabled as an editable non-error
        value.
3.  **Stale deep links, route aliases & param stripping:** Navigating to
    `/?view=tasks&task=t1`, `/?view=flywheel&window=24h`,
    `/?view=chat&thread=m1`, `/?view=guardrails&focus=slot:a`, or any unknown
    `/?view=foo` when no enabled page or alias claims that slug resolves
    deterministically to `resolveDefaultPageId(...)` and rewrites the URL via
    `history: 'replace'`, stripping all managed query params not declared in the
    fallback page's `params` (and canonicalizing `/?` by eliding `view` when
    equal to the active default page). `popstate` applies the same resolution
    and never renders an empty or "plugin disabled" pane. Each such fallback
    (boot, `popstate`, or `workbench.navigate`) shows one `warn` `<imp-toast>`
    naming the requested page and the page shown instead, so the redirect is
    never silent.
4.  **Dock omnibox degradation without a composer handler:** When no enabled
    plugin registers a live `composer` contribution (e.g. `packages/swarm` is
    absent or disabled so `swarm.message.send` is unregistered),
    `workbench.omnibox` stays mounted and focusable (`Mod+p`, `Mod+Shift+p`, and
    pointer
    tap) in command-and-navigation mode (`data-composer-mode="commands"`): its
    placeholder switches to `"Type / for commands or ? to jump…"`, attachment
    controls, reply-target chips, `@` mention triggers, and the durable message
    outbox submit path stay hidden/inactive, and typing bare prose queries `?`
    commands, active pages, and settings instead of dispatching
    `swarm.message.send` (zero failed-send toasts, zero queued outbox items).
    Registering or aborting `composer` switches modes reactively in place.
    When an enabled, unsettled first-party plugin declares composer-capable
    `[[ui.pages]]` module metadata (`layout = "split"` with
    `detail_param = "thread"`, or `scope_param = "channel"`), cold non-composer
    routes keep that plugin unimported at boot/idle while holding the dock in
    `data-composer-mode="compose"` with `data-composer-pending="true"` (no
    `data-bare-query` hijack). First omnibox interaction, focus, `@`/`>` query,
    `insertMention`, or draft restore/resume promotes it once via the
    single-flight loader (non-empty `>` queries also promote unsettled
    `[ui.omnibox].enabled = true` first-party plugins), preserving draft text,
    caret, buffered pasted/dropped files, and at most one queued submit; if the
    plugin fails to load or registers no `composer`, the dock degrades cleanly
    to `data-composer-mode="commands"` without retrying until its `entryUrl`
    rotates.
5.  **Live Settings hot-toggle:** When `PATCH /api/settings` or a
    `config.updated` Store event mutates plugin or group enablement, Workbench
    re-fetches `GET /api/mvp/plugins`, persists updated `snap:mvp_plugins`
    entries, and reconciles `pages` in one reactive `batch()`. Newly disabled
    plugins abort their registration `AbortController`, unmount and remove their
    `<imp-pane>`/`<imp-split>` nodes, nav buttons, commands, omnibox/focus
    items, search slots, and `composer`, prune removed pages from `navStack`,
    and redirect via `replace` to `resolveDefaultPageId(...)` if the active page
    was removed (staying on `settings` when toggled from `settings`). Newly
    enabled plugins attach their page containers, nav icons (in `nav_order`),
    confined stylesheets, and `entryUrl` module (or `<imp-frame>` entry) without
    a full-page reload.
6.  **First-load module priority:** `loadAndRegisterEntries` prioritizes the
    plugin whose `pages` contain the initial resolved `view` (priority `0`, vs
    `1` for remaining enabled plugins, ties broken lexically by `name`),
    replacing the hardcoded four-plugin `pluginPriority` switch in `shell.ts`.

### 7.4 `GET /api/mvp/plugins` Wire Schema, Inline Hydration & Cold Offline Boot

`clients/web/src/asset_pack.rs` extends `parse_mvp_plugin_toml_meta_checked`,
`MvpPluginBundle`, `discover_mvp_plugin_bundles`, and
`serialize_mvp_plugins_json` so every enabled plugin entry carries its resolved,
validated `pages` array (camelCase on the wire, omitted when empty). Inline
`<script type="application/json" id="imp-mvp-plugins">` in `GET /` and
`GET /api/mvp/plugins` share `serialize_mvp_plugins_json` and emit the identical
`enabled[*]` schema:

```json
{
  "enabled": [
    {
      "name": "tasks",
      "sha16": "9f3c1a7b2e04d812",
      "entryUrl": "/plugin-assets/tasks/9f3c1a7b2e04d812/ui/dist/index.js",
      "styleUrls": ["/plugin-assets/tasks/9f3c1a7b2e04d812/ui/tasks.css"],
      "styleBundleUrl": "/plugin-assets/tasks/9f3c1a7b2e04d812/ui/__bundle.css",
      "assetUrls": [
        "/plugin-assets/tasks/9f3c1a7b2e04d812/ui/__bundle.css",
        "/plugin-assets/tasks/9f3c1a7b2e04d812/ui/dist/index.js"
      ],
      "omnibox": { "enabled": true },
      "pages": [
        {
          "id": "tasks",
          "title": "Tasks",
          "description": "Open Tasks board, decision queue, and DAG.",
          "icon": "check-square",
          "ariaLabel": "Tasks",
          "nav": "primary",
          "navOrder": 30,
          "defaultPriority": 20,
          "mode": "module",
          "layout": "split",
          "widget": "tasks.board",
          "detailWidget": "tasks.detail",
          "detailTitle": "Task",
          "detailParam": "task",
          "split": {
            "ratios": [0.58, 0.42],
            "minSizesPx": [340, 320],
            "persistKey": "tasks.split",
            "allowSwapFloat": false,
            "drawerBelowPx": 1120,
            "stackBelowPx": 768
          },
          "params": ["task", "tab", "scope", "focus", "status", "q"],
          "paramDefaults": { "status": "all" },
          "filterParams": ["tab", "scope", "status", "q"],
          "keepInactiveFilters": true,
          "unwindParams": ["task", "focus"],
          "slash": "tasks",
          "slashArgParam": "focus",
          "omnibox": true,
          "focus": true,
          "search": {
            "enabled": true,
            "label": "Tasks",
            "placeholder": "Search tasks on this page…",
            "icon": "check-square",
            "detailLabel": "Task",
            "detailPlaceholder": "Search this task…"
          },
          "offline": {
            "nodeTagTiers": [["task", "goal"], ["actor", "agent", "channel"]],
            "rowBudgetPct": 25,
            "edgeBudgetPct": 15
          }
        }
      ]
    },
    {
      "name": "notes",
      "sha16": "41b8e02cd77a9301",
      "styleUrls": [],
      "assetUrls": ["/plugin-assets/notes/41b8e02cd77a9301/ui/dist/page.js"],
      "omnibox": { "enabled": true },
      "pages": [
        {
          "id": "notes",
          "title": "Notes",
          "description": "Open Notes.",
          "icon": "file-text",
          "ariaLabel": "Notes",
          "nav": "primary",
          "navOrder": 60,
          "defaultPriority": 500,
          "mode": "frame",
          "layout": "pane",
          "frameUrl": "/plugin-assets/notes/41b8e02cd77a9301/ui/dist/page.js",
          "params": ["q"],
          "filterParams": ["q"],
          "keepInactiveFilters": true,
          "slash": "notes",
          "slashArgParam": "q",
          "omnibox": true,
          "focus": true,
          "search": {
            "enabled": true,
            "label": "Notes",
            "placeholder": "Search Notes…",
            "icon": "file-text"
          }
        }
      ]
    }
  ],
  "disabled": ["flywheel"],
  "attachmentSources": [],
  "user_name": "alex",
  "viewer": { "id": "human:alex", "name": "alex" },
  "ui_version": "<build_id>",
  "asset_manifest_hash": "<sha16>",
  "shell_url": "/shell.html",
  "auth_required": false
}
```

-   **Optional `entryUrl` for frame-only plugins:** `bundle_from_tree` retains a
    plugin bundle whenever
    `boot_url.is_some() || entry_url.is_some() || !frame_pages.is_empty()`
    (`mode = "module"` pages still require `entry_url.is_some()`).
    `serialize_mvp_plugins_json` omits `entryUrl` when `None`,
    `base_path`-prefixes `frameUrl` and `detailFrameUrl`, omits empty `pages` /
    `layouts` / `aliases` / `paramDefaults` / `unwindParams`, and
    `collect_plugin_precache_urls` includes every `ui/dist/*.{js,mjs}` entry so
    module and frame assets precache together. `[[ui.layouts]]` remains strictly
    for non-page workbench layout actions (such as `workbench`'s `default`
    reset) and drops `requires_plugin`.
-   **Zero-RTT inline & cold offline boot (`snap:mvp_plugins`):** On cold
    `GET /`, `readInlinePluginManifest` hydrates `enabled[*].pages` (including
    `workbench`'s own `settings` page) synchronously before first paint — zero
    extra `/api/mvp/plugins` fetch and zero nav/pane layout shift
    (`CLS = 0.00`). `persistPluginManifest` and
    `serializePluginManifestForCache` round-trip `enabled[*].pages` (and
    optional `entryUrl`) verbatim into both pinned
    `snap:mvp_plugins:<uiVersion>` and `snap:mvp_plugins`. On cold offline
    `/shell.html` boot, `clients/web/shell/shell_boot.ts` validates exact `ui_version` +
    `asset_manifest_hash` coherence, links cached plugin CSS, and hands the
    cached manifest to `workbench`'s `boot.js` so `mode = "module"` first-party
    and out-of-process pages restore identically offline; `mode = "frame"`
    pages (which
    require online single-use `/api/frame/{cap}` minting) render a calm inline
    offline notice until connectivity returns.
-   **Declarative `rankBootSnapshot`:**
    `rankBootSnapshot(viewId, cp, hint?: WorkbenchPageOfflineHint)` in
    `packages/workbench/ui/offline_cache.ts` ranks nodes and table rows strictly
    from `hint` (falling back to pure `updated_at` recency and a `25%` row /
    `15%` edge / `60%` node split when `hint` is omitted), preserving existing
    `512 KiB` snapshot fidelity for `chat`, `agents`, `tasks`, and `quota` with
    zero hardcoded page IDs.

### 7.5 Validation, Collision Precedence, Isolation & Security

1.  **Fail-closed identifier, schema & boundary checks:**
    -   `TomlPluginPage` and its nested `split`, `aliases`, `search`, and
        `offline` sub-tables use `#[serde(deny_unknown_fields)]` so misspelled
        keys never silently drop. Per-plugin caps: `<= 8` `[[ui.pages]]`, `<= 8`
        `aliases` per page, `<= 16` `params` per page.
    -   Page and alias `id` `MUST` match `^[a-z][a-z0-9_-]{0,31}$` (canonical
        `is_valid_page_id`, shared by `clients/web/src/asset_pack.rs`,
        `packages/workbench/src/lib.rs`,
        `packages/services/src/contracts/ arch_gates.rs`, and
        `packages/workbench/ui/shell.ts`). Shell-reserved IDs `settings`,
        `default`, `omnibox`, `feedback`, `back`, `thread`, and `empty` are
        rejected for all plugins except `id = "settings"` when
        `plugin == "workbench"`. `default_priority = 1000` is likewise reserved
        for `workbench`'s `settings`.
    -   Shell-reserved slash triggers `back`, `settings`, `feedback`, `theme`,
        `focus`, `contrast`, `density`, `motion`, `layout`, `swap`, `float`,
        `refresh`, and `reload` are rejected on non-`workbench` pages/aliases
        (dropping only the colliding `slash` with a logged warning while keeping
        `workbench.view.<id>`).
    -   Route parameter keys match `^[a-z][a-z0-9_]{0,31}$` and `MUST NOT` be
        `view`, `layout`, or `token`. `detail_param`, `scope_param`,
        `slash_arg_param`, `filter_params`, `unwind_params`, `param_defaults`
        keys, and `aliases[*].params` keys `MUST` all be members of `params`.
    -   `mode = "module"` requires `[ui].entry` (`ui/dist/index.js`) in the
        plugin's asset tree and enforces `<plugin_prefix>.` namespace ownership
        on `widget`, `detail_widget`, and `nav_widget`, preventing any plugin
        from claiming `workbench.settings` or another plugin's widgets.
    -   `WorkbenchConfig::validate()` (`packages/workbench/src/lib.rs`) accepts
        `default_view == ""` or `is_valid_page_id(&self.default_view)` and
        rejects malformed strings fail-closed on startup, `hello`,
        `config/reload`, and `PATCH /api/settings`.
2.  **Asset & `<imp-frame>` URL confinement:** All `entryUrl`, `bootUrl`,
    `styleUrls`, `styleBundleUrl`, `assetUrls`, `frameUrl`, and `detailFrameUrl`
    values are synthesized server-side from non-symlink, size-bounded,
    MIME-allowlisted `CachedPluginTree` entries strictly under
    `<base_path>/plugin-assets/<plugin>/<sha16>/...` (`is_valid_plugin_ident` +
    16-hex SHA-256). Raw `frame_entry` / `detail_frame_entry` values `MUST` be
    clean relative `ui/dist/<rel>.{js,mjs}` paths present in `tree.keys`;
    `https:`, `http:`, `data:`, `blob:`, `javascript:`, `//`, `..`, backslashes,
    query/fragment suffixes, and `/assets/` paths fail closed. Client
    `parseWorkbenchPluginManifest` re-validates every URL with
    `client.isPluginAssetUrl(...)` and every page field on both network and
    IndexedDB `snap:mvp_plugins` reads. Mounting a `mode = "frame"` page mints a
    single-use 128-bit `/api/frame/{cap}` document (`clients/web/src/frame.rs`) with a
    single-use `/plugin-assets/<plugin>/<sha16>/<cap>/` module prefix, opaque
    `sandbox allow-scripts`, `connect-src 'none'`, zero `blob:`, and typed
    `impFrame` route-param + theme + focus/key-escape bridging (`Mod+Shift+p`,
    `Mod+Shift+f`, `Escape`, `F6`).
3.  **Deterministic cross-plugin collision resolution:**
    `resolve_mvp_plugin_pages` in `clients/web/src/asset_pack.rs` (mirrored identically
    in client `resolveWorkbenchPages`) sorts enabled bundles by:
    1.  `plugin == "workbench"` (`settings` is unconditionally unoverridable),
    2.  first-party / built-in bundles (`is_builtin == true`) before external
        `plugin_roots` bundles (`is_builtin == false`),
    3.  ascending lexical plugin `name`, then manifest declaration order. Pass 1
        claims primary page `id`s; any duplicate `id` is dropped with
        `[impromptu-ui] warning: plugin '<loser>' duplicate [[ui.pages]] id
        '<id>' ignored (owned by '<winner>')`. Pass 2 claims `aliases[*].id` (so
        an alias never shadows any primary page `id`); colliding aliases drop
        only the losing alias with a warning. Pass 3 claims `slash` triggers
        (primary before alias, same bundle order), dropping only colliding
        triggers with a warning.
4.  **Malformed manifest isolation vs strict verifier failure:** In runtime
    discovery (`discover_mvp_plugin_bundles`), a syntactically broken or
    name-mismatched `plugin.toml` rejects only that plugin directory, and an
    invalid `[[ui.pages]]` entry logs a `[impromptu-ui] warning:` diagnostic and
    is omitted without degrading `GET /`, `GET /api/mvp/plugins`, `settings`, or
    any valid sibling page/plugin. `parse_mvp_plugin_toml_meta_checked` returns
    strict `Err` on any schema violation and powers unit tests, `G8`
    (`check_g8_ui_manifests`), and `create-plugin` validation so invalid
    first-party or scaffolded declarations fail CI immediately.
5.  **`clients/web/src/server.rs` `/guardrails` route when `models` is absent:**
    `GET | HEAD /guardrails` (`handle_guardrails_redirect` +
    `build_guardrails_redirect_location`, `clients/web/src/server.rs`) remains a
    stateless, domain-free `303 See Other` legacy-path redirect to
    `<base_path>/?view=guardrails` (preserving sanitized non-`view`/`token`/
    `layout=mvp` query params). When `packages/models` is enabled, `quota`'s
    declarative `guardrails` alias resolves `/?view=guardrails` to
    `/?view=quota&tab=guardrails` (preserving extra params such as `window` and
    `focus`). When `packages/models` is omitted or disabled, `"guardrails"` is
    unregistered and §7.3 rule 3 redirects cleanly via `replace` to the active
    default page (stripping unowned query params, `0` HTTP errors, `0` console
    errors, `0` phantom panes).
6.  **Protected-root guarantee:** `core/` and `imp/` change by exact `0 LOC`; no
    new kernel primitives, manifest fields, or built-in policy hooks are
    introduced. Declarative plugin keyboard shortcuts follow this same
    manifest/provenance/collision model in
    [`specs/keyboard-shortcuts.md`](./keyboard-shortcuts.md) (§4–§5).

### 7.6 Headless `MountWorkbenchOptions` (`loadPlugins: false`) Compatibility

`MountWorkbenchOptions` adds optional
`initialPages?: readonly WorkbenchPageDescriptor[]` (and `WorkbenchHandle`
exposes readonly `pages`, `registerPage`, `openDetail`, and `closeDetail`) so
unit and CDP tests can mount any explicit subset of pages — including
`initialPages: []` for zero-plugin `settings`-only verification — without
network discovery.

To keep write-protected `clients/web/tests/invariants*.test.ts` 100% green with **zero
edits** (specifically `clients/web/tests/invariants_cdp.test.ts`, which calls
`mountWorkbench(root, { loadPlugins: false, url: createMemoryUrlDriver('/') })`,
registers widget kinds via `wb.registerWidget(...)`, expects the primary widget
mounted at `/` on frame 1, and exercises
`wb.setParams({ view, channel, thread })`,
`wb.openThread(id, { focusOmnibox: true })`, `wb.closeThread()`, `wb.goBack()`,
and `wb.navigateView(...)`) while keeping **zero** hardcoded sibling page or
widget names in `packages/workbench/`:

1.  **Strictly scoped headless ad-hoc stage:** Only when
    `options.loadPlugins === false` **and**
    `options.initialPages === undefined`, calling
    `wb.registerWidget(kind, mount)` for a `<prefix>.<name>` widget not claimed
    by any registered page binds it to one transient, nav-less headless stage
    (`nav: 'none'`, zero `/slash`, zero `?` or `/focus` entries): the first
    unbound widget becomes its primary `<imp-pane>` (mounted immediately when
    the initial URL carries no explicit `?view=`), and a second unbound widget
    sharing the same `<prefix>.` upgrades the stage into the standard responsive
    `<imp-split>` (`[0.64, 0.36]`, `[360, 300]`, `drawerBelowPx = 1120`,
    `stackBelowPx = 768`) whose detail pane stays collapsed (`0 px`, `hidden`,
    `inert`) until its detail param is non-empty. In production
    (`loadPlugins !== false`) or whenever `initialPages` is passed (including
    `[]`), `registerWidget` **never** creates a stage or page.
2.  **Domain-free route & detail delegation:** On the headless stage, the first
    explicit `wb.setParams({ view: slug, ... })` with an unclaimed valid slug
    adopts `slug` as that stage's route ID while passing all valid supplied
    param keys (such as `channel` and `thread`) through `wb.params`; any
    `wb.navigateView(other)` targeting an unregistered slug falls back to
    `resolveDefaultPageId` (`'settings'`), and navigating back to the adopted
    `slug` re-activates the stage and triggers the generic coarse-pointer /
    mobile (`shouldSuppressAutoFocus`) composer blur on every page, scope, or
    detail transition. `wb.openDetail(value, opts)` / `wb.closeDetail()` drive
    the active split page's `detailParam`; `wb.openThread(id, opts)` and
    `wb.closeThread()` remain thin domain-free wrappers targeting the registered
    split page with `detailParam === 'thread'` (or the headless split stage on
    param `'thread'`, returning `false` / no-op when none exists) and unwinding
    via `wb.goBack()`.

### 7.7 Structural Gates, `create-plugin` Scaffolding & Slices (`P1–P3`)

**Shift-left architecture & hygiene gates:**

-   **`packages/services/src/contracts/arch_gates.rs` (`check_g8_ui_manifests`,
    metric `ui_manifest_drift` in `arch.rs` &
    `tools/verify/arch_ratchet.toml`):**
    Validates every `[[ui.pages]]` table across the repository with the exact
    §7.2/§7.5 grammar and cross-field rules; verifies `<plugin_prefix>.`
    ownership and `[ui].widgets` / `[ui].entry` (or confined `frame_entry`)
    existence; flags legacy `[ui]` keys (`stylesheets`, `omnibox_providers`,
    `route`), page-duplicating `[[ui.chrome]]` view entries, cross-plugin
    `requires_plugin` in `[[ui.layouts]]`, and any duplicate primary page `id`,
    alias `id`, or `slash` trigger across plugins; and ratchets
    `ui_manifest_drift` in `tools/verify/arch_ratchet.toml` from `10` to `0`
    once
    `P2` deletes `packages/workbench/plugin.toml`'s eight sibling
    `requires_plugin` entries and `packages/swarm/plugin.toml`'s two legacy
    keys.
-   **`tools/verify/doctor.sh` (`--strict` and `--ui`):** Runs
    `imp inspect arch --check` against the `0` ratchet and adds a fast
    deterministic `workbench-page-isolation` gate scanning
    `packages/workbench/{plugin.toml,src/lib.rs,ui/**/*.ts,ui/layouts/*.json}`
    (excluding `packages/workbench/ui/tests/**`) to reject reintroduction of
    `enum WorkbenchView`, `WORKBENCH_VIEW_IDS`, sibling `requires_plugin`,
    sibling page nodes in `default.layout.json`, and sibling widget/command
    literals (`swarm.*`, `tasks.*`, `flywheel.*`, `models.*`), plus duplicate
    `[[ui.pages]]` IDs across `packages/*/plugin.toml`. Paired with
    `tools/verify/perf_ratchet.sh` (invoked by `doctor.sh`) and
    `packages/workbench/ui/tests/s9_instant_loads_perf_cdp.test.ts` (wired into
    `tools/verify/test.sh`), Workbench enforces lazy `import()` splitting of
    `settings.ts` and `feedback.ts` from `boot.ts`/`shell.ts`, zero full-store
    `Edges` dumps (scoped `<= 64`-read `StoreRead::Snapshot` incident edges
    only), active-page-only boot with deferred idle `hydrateSettings()` and `P2`
    sibling import, `80 ms` dwell / `0 ms` `pointerdown` page-chunk intent
    prefetch, keep-alive `[[ui.pages]]` detail panes with `content-visibility:
    hidden` on inactive slots (`DOM <= 6,000`, `CLS <= 0.02`, zero warm
    skeleton/empty/false-`Clear filter` flashes), and clean omission when
    optional plugins (`flywheel`, `models`, `diff`, `views`) are disabled.

**Package & page scaffolding (historical `create-plugin`, superseded by
`imp pkg init` and `skills/create-package/SKILL.md`):**
The former `skills/create-plugin/scripts/scaffold.py` (since replaced by
`imp pkg init` and `skills/create-package/SKILL.md`) added `--with-page` (and
`--page-mode module|frame`, default `module`, supported across `asset`, `oop`,
and `inproc` flavors) backed by `skills/create-plugin/templates/shared/`
templates and documented in `skills/create-plugin/SKILL.md`:

-   `--with-page --page-mode module` emits `[ui]` (`entry = "ui/dist/index.js"`,
    `styles = ["ui/<name>.css"]`, `widgets = ["<snake>.page"]`,
    `[ui.omnibox] enabled = true`) + one canonical `[[ui.pages]]` entry
    (`id = "<page_id>"`, `title`, `icon = "layout-grid"`, `nav = "primary"`,
    `nav_order = 60`, `mode = "module"`, `widget = "<snake>.page"`,
    `params = ["q"]`, `filter_params = ["q"]`, `slash = "<page_id>"`,
    `slash_arg_param = "q"`), an `@layer widgets` token-only stylesheet, and
    strict erasable-syntax TypeScript exporting `registerWidgets(registry)` with
    zero cross-plugin imports.
-   `--with-page --page-mode frame` emits `[ui]` + `[[ui.pages]]` with
    `mode = "frame"` and `frame_entry = "ui/dist/page.js"` plus a strict-TS
    `impFrame` guest entrypoint for zero-host-realm out-of-process/asset
    plugins.
-   `scaffold.py` validates `[[ui.pages]]` offline with the §7.5 rules, keeps
    `imp pkg check --strict` exiting `0` (`0 LOC` in `core/` and `imp/`), and
    leaves dropping the compiled directory into `plugin_roots` sufficient to
    mount and unmount the full page cleanly.

**Implementation slices (`P1–P3`, following this `P0` spec slice):**

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Slice | Scope (Single-Concern, `0 LOC` in `core/` & `imp/`) | Mandatory Verification Oracle |
|---|---|---|
| **`P1`** | **Backend `[[ui.pages]]` Discovery, Wire Schema & Open `default_view`:** Parse, validate, and collision-resolve `[[ui.pages]]` in `clients/web/src/asset_pack.rs` (`parse_mvp_plugin_toml_meta_checked`, `resolve_mvp_plugin_pages`, `MvpPluginBundle`, `bundle_from_tree` optional `entryUrl` for `mode = "frame"`, `collect_plugin_precache_urls`, `serialize_mvp_plugins_json` for `#imp-mvp-plugins` and `GET /api/mvp/plugins`); support single-use capability minting for verified `mode = "frame"` page entries in `clients/web/src/frame.rs`; preserve stateless `/guardrails` -> `/?view=guardrails` redirect in `clients/web/src/server.rs`; replace `enum WorkbenchView` with open validated `default_view: String` (`""` default) + `is_valid_page_id` in `packages/workbench/{src/lib.rs,plugin.toml}` and declare `workbench`'s `settings` `[[ui.pages]]`. | Rust unit + integration tests covering valid module/frame/split/alias/offline pages, omission when disabled/removed, fail-closed reserved/malformed IDs & path-traversal rejection, deterministic first-party > external > lexical duplicate precedence + warning (never overriding `settings`), malformed manifest isolation, inline `#imp-mvp-plugins` == `GET /api/mvp/plugins` parity, `/guardrails` redirect, and open `default_view` validation/hot-reload; `doctor.sh --strict` & `pre_push_audit.sh --fast` exit `0`. |
| **`P2`** | **Workbench Dynamic Page Shell & First-Party Plugin Cutover:** Declare canonical `[[ui.pages]]` and delete legacy `[ui]` / sibling `[[ui.layouts]]` / duplicate `[[ui.chrome]]` keys across `packages/{swarm,tasks,flywheel,models,workbench}/plugin.toml` (retaining `flywheel` for Project Health & train telemetry); move `composer` (`swarm.message.send`), `swarm.thread.{open,close}`, `/find`, and `/model` ownership into `packages/{swarm,models}/ui/index.ts` and wire `pageHooks` in `packages/{swarm,tasks,flywheel}/ui/index.ts`; cut over `packages/workbench/ui/{layouts/default.layout.json,shell.ts,bottombar.ts,topbar.ts,omnibox.ts,offline_cache.ts,settings.ts,index.ts}` to the dynamic page registry, command-mode omnibox degradation, `snap:mvp_plugins` page persistence (with `clients/web/shell/shell_boot.ts` cold offline coherence), declarative `rankBootSnapshot`, and §7.6 headless `loadPlugins: false` compatibility. | Unit + live CDP tests verifying: (1) individual removal/disable of `tasks`, `flywheel`, `models`, and `swarm` (both `chat` + `agents` absent, command-mode omnibox, priority fallback) and all-four-disabled landing on `settings` with `0` errors; (2) stale `/?view=tasks&task=t1`, `/?view=flywheel`, `/?view=chat&thread=m1`, and `/guardrails` fallback + param strip + live Settings off/on toggle; (3) out-of-process module and `mode = "frame"` pages in `plugin_roots` end-to-end; (4) cold offline `snap:mvp_plugins` boot; (5) untouched `clients/web/tests/invariants*.test.ts` 100% green. |
| **`P3`** | **Structural `G8` / `doctor.sh` Gates, Ratchet & `skills/create-plugin` Scaffolding:** Extend `packages/services/src/contracts/arch_gates.rs` (`check_g8_ui_manifests`) with full `[[ui.pages]]` schema, ownership, legacy-key, and global-uniqueness checks; ratchet `tools/verify/arch_ratchet.toml` `ui_manifest_drift` from `10` to `0`; add `workbench-page-isolation` to `tools/verify/doctor.sh` + `tools/verify/doctor_gates_test.py`; add `--with-page` (`--page-mode module\|frame`) templates, offline validation, and docs to `skills/create-plugin/{SKILL.md,scripts/scaffold.py,templates/shared/*}`; sync `packages/flywheel/skills/flywheel/references/{ui-architecture,ui-feature-map}.md`. | `imp inspect arch --check` exits `0` with `ui_manifest_drift = 0`; negative gate tests reject duplicate page/alias/slash IDs, sibling `requires_plugin`, and sibling literals in `packages/workbench/`; `scaffold.py --flavor {asset,oop,inproc} --with-page --page-mode {module,frame}` idempotency + `imp pkg check --strict` + `doctor.sh --strict` + `pre_push_audit.sh` exit `0`. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->
<!-- enableFinding(SNIPPET_EM_DASH) -->
