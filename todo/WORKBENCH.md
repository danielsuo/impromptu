# MVP Workbench Specification (`plugins/workbench` · `plugins/models` · `plugins/swarm`)

**Status:** Approved v0 post-UI-core build target  
**Prerequisite:** Builds strictly **after** the domain-free `ui/{theme, core, components}` engine lands (see `todo/UI.md`); zero runtime widget work precedes `ui/` core completion.  
**Scope:** One minimal default shell layout (`plugins/workbench/ui/layouts/default.layout.json`), three decoupled v0 plugin families (`plugins/workbench`, consolidated `plugins/models`, and `plugins/swarm`), a 22-component flagship exemplar subset of `ui/components/`, a strict 2-shortcut default keymap (`Mod+Shift+f`, `Mod+Shift+p`), icon-only eyes-top / hands-bottom chrome (passive top-right Quota + animated cat pet indicators; active bottom `←` Back · Chat · context-targeted Omnibox · Feedback `!` · Settings, with 4 evenly-spaced `repeat(4, 1fr)` mobile thumb slots), a single chronological Omni-Chat with **no channels** in MVP (messages stored as linked nodes/edges in the shared Store graph so Omni-Chat is the time view and Quota, Agents, and future Work/Plan surfaces are pure projection views, plus an optional collapsible reply thread on any message), unified rolled-up Settings with comment-preserving sparse writes to the user's `config.toml`, normalized capability-driven Models & Slot/Pool Quota, and an incremental post-MVP bring-back sequence.  
**Conventions:** `MUST`, `MUST NOT`, `SHOULD`, and `MAY` follow RFC 2119. Every baseline figure and code path is verified against repository `HEAD`. This specification is 100% open-source pure.

---

## 0. Design Mandate, Baseline Subtraction & Engine Alignment

### 0.1 Core Thesis

Ship the smallest complete daily-driver workbench that makes observing agents, steering conversations, watching model and shared-slot quota headroom, tuning settings, and filing instant visual feedback effortless — polish every single surface and interaction to a 10/10 craft bar — and layer secondary workflows back one plugin at a time without modifying `ui/` or adding chrome clutter.

| Dimension | Verified `HEAD` Baseline | MVP Workbench v0 Target |
|---|---|---|
| **Shell chrome (eyes top, hands bottom, icon-only)** | `21` packed topbar buttons/menus (`<`, 5 window tabs, `+N`, `Layouts`, `Views`, pet, palette, lightbulb, inbox, grid, chat, gauge, theme, refresh, info, settings, bug) + permanent `32 px` `Getting Started · 0/4 ×` footer strip | **Passive top strip (`36 px`):** calm view/context title + top-right icon-only **Quota** danger indicator & animated **cat pet** glyph (`aria-label` + tooltip; click opens `Quota` / `Agents`). **Active bottom bar (`48 px`):** icon-only `←` Back (disabled/muted at root, `0 px` shift) · **Chat** (`message-circle`) \| context-targeted **Omnibox** \| **Feedback** (`message-square-warning` `!`) · **Settings** (`settings` gear). **Mobile (`< 768 px`):** Omnibox above `repeat(4, 1fr)` `>= 44 px` icon row + `env(safe-area-inset-bottom)` (icon row hides while virtual keyboard is open). **`0`** text labels on chrome icons; **`0`** onboarding/status strips at idle |
| **Per-pane titlebars** | `6` controls + drag grip on every pane (`18` extra buttons across 3-pane Chat, clipped titles, duplicate per-pane bug buttons) | **`0` permanent titlebars** (`chrome: "none"` on bars, `chrome: "quiet"` on content panes: `1 px` hairline resize with `12 px` grab zone, drag-to-collapse + `8 px` edge-peek, and hover/focus-reveal grab pill to split/swap/float/re-dock) |
| **Idle thread column** | Permanent empty `No thread selected` pane consuming `170–300 px` | **`0 px` when closed**; slides open on optional reply/thread selection on a message, `Escape` or `×` closes and restores focus |
| **Conversation & state model** | Multi-channel sidebar + tag-blacklist scan (`ui/widgets/channels/channels_index.ts`) leaking internal tags as fake `#channels` and fragmenting conversation across container silos | **Single Omni-Chat (`0` channels, `0` channel sidebar/drawer in MVP):** all messages live in the shared Store graph with typed edges; Omni-Chat is the single chronological **time view** (with optional reply thread on a message), while `Quota`, `Agents`, and future `Work` surfaces are pure **projection views** cross-linking back to exact Omni-Chat messages |
| **Default global shortcuts** | `9` global chords (`ui/src/shortcuts.rs`) | **Exact `2`:** `Mod+Shift+f` (Feedback) and `Mod+Shift+p` (Omnibox focus), plus standard component-local keys |
| **Settings persistence** | `POST /api/config` (`ui/src/api_config.rs` + `host/src/config/mod.rs`) re-serializes merged defaults via `toml::to_string_pretty`, stripping comments and baking untouched defaults | **Rolled-up core + plugin schema** with per-field provenance (`default`/`user`/`role`/`env`/`cli`) and **comment-preserving sparse `toml_edit` patches** to user `config.toml` |
| **OSS model plugins** | `2` separate crates (`plugins/models` + `plugins/gemini`) + `2` disjoint widgets (`ui/widgets/models` + `ui/widgets/usage`) | **`1` `plugins/models`** (`[[groups]]`: `models`, `gemini`, decoupled `quota_guard`) + unified `models.quota_pill` & `models.quota` (`Models` + `Slots & Pools`); downstream provider bundles plug into the same normalized Store tables |
| **Core components needed** | `122`-component full superset | **Exact `22` flagship `ui/components/`** (+ `1` lazy Feedback-only `<imp-canvas-annotator>`), zero duplicate widget primitives |
| **Active UI plugin families** | `19` `ui/widgets/*` directories + `3` `plugins/*/assets/` bundles (`77,139` TS LOC) | **`3` plugin families:** `plugins/workbench`, `plugins/models`, `plugins/swarm` (target `<= 5,500` TS LOC total; `0` sibling imports) |

### 0.2 Clean Composition Over `ui/{theme, core, components}`

MVP Workbench introduces **zero** parallel infrastructure and obeys every
import-matrix and naming invariant of `ui/{theme, core, components}` and the
unified `flywheel` skill (`plugins/flywheel/skills/flywheel/SKILL.md`):

1. **Strict DAG:** `plugins/{workbench,models,swarm}/ui/*` import only `@imp/theme`, `@imp/core`, `@imp/components` (and `@imp/components/*`), plus intra-plugin `./*`. Zero `plugins/<p>/ui/* -> plugins/<q>/ui/*` edges, zero direct `fetch`/`EventSource`/`WebSocket`/`localStorage` calls (all I/O flows through `WidgetContext.state` and `core.dispatch`), zero `window.__IMP_*` globals, zero third-party packages, and zero `*Plugin` Rust struct names (bare domain nouns: `Workbench`, `Models`, `Gemini`, `QuotaGuard`, `Swarm`, `Feedback`, `FeedbackFlywheel`).
2. **Styling & motion craft:** Every widget stylesheet lives in `@layer widgets` (`<= 4 KiB` gz per plugin) and sets layout arrangement only, consuming the 44 public semantic `--imp-*` OKLCH tokens. Zero hardcoded hex/RGB/OKLCH literals, zero `!important`, zero unlayered selectors. All transitions are compositor-only (`transform`, `opacity`, `clip-path`) driven by `ui/core/motion.ts` critically damped springs, preserve press-scale floors (`>= 0.97` buttons, `>= 0.99` wide rows), honor `prefers-reduced-motion: reduce` (`--imp-motion-scale: 0`), enforce `font-variant-numeric: tabular-nums lining-nums` on every counter/percentage/timer/table column, and switch across all shipped themes (`default`, `warm-paper`, `terminal` in light and dark, plus orthogonal `contrast: more`) in a single paint.
3. **Human-agent symmetry & `doors`:** Every v0 widget command declares `DoorClass` (`read` | `two-way` | `one-way`), JSON Schema `argsSchema`, and required `Capability[]`, executing through `core.dispatch` → headless `core/doors.ts` → `core/queue.ts` → `core/state.ts` (3-stratum `remote@last_seq` | durable `pending` outbox | client-authoritative `local.{transient,persisted,url}`) and projecting automatically to `/` omnibox commands, `document.modelContext` (WebMCP), and `imp ui {state,tools,call}`. Tainted contexts clamp strictly to read-only capabilities; `one-way` commands require human `isTrusted` confirmation in `<imp-confirm-gate>`.
4. **Five locked MVP decisions layered onto the `ui/` engine spec:**
   - **Single Omni-Chat (no channels) over a shared Store graph:** Messages are never trapped inside channel or task container silos; every message is a node in the shared Store graph linked by typed edges (`reply_to`, `mentions`, `about`, `cites`) to threads, agents, artifacts, and future work/plan items. Omni-Chat (`swarm.feed`) is the single chronological **time view** (with optional reply thread `swarm.thread` on any message and inline search/tag filtering), while `Quota`, `Agents`, and future `Work/Plan` surfaces are pure **projection views** over the same Store graph that cross-link back to exact messages in Omni-Chat with zero migration.
   - **Eyes-top / hands-bottom icon-only chrome:** `<imp-shell>` itself keeps symmetric edge slots (`top`, `bottom`, `inline-start`, `inline-end`). The default Workbench layout puts passive glanceable status at top-right (icon-only Quota danger indicator + animated cat pet glyph, each with `aria-label` + tooltip and click-to-open `Quota` / `Agents`) and all active controls at the bottom in one bar: `←` Back (disabled/muted at root for `0 px` horizontal shift) · Chat (rounded `message-circle`, expandable to future bottom space icons) | context-targeted Omnibox | Feedback (`message-square-warning` speech-bubble with `!` — never a flag glyph) · Settings (`settings` gear). Every chrome control is icon-only (`1.5 px` stroke `<imp-icon>`, `aria-label`, hover/focus `<imp-tooltip>`).
   - **Mobile `repeat(4, 1fr)` thumb row + keyboard collapse:** Below `768 px`, `workbench.bottombar` stacks the full-width Omnibox directly above 4 evenly-spaced `grid-template-columns: repeat(4, 1fr)` icon slots (`←` Back [disabled/muted at root] · Chat · Feedback `!` · Settings), each `>= 44×44 px` with `padding-bottom: env(safe-area-inset-bottom)`. When the virtual keyboard opens (`--imp-inset-kb > 0`), the 4-slot icon row hides (`inert`) so the Omnibox sits flush on the keyboard with zero mis-taps and maximum reading space.
   - **Minimal default keymap:** `ui/core/key.ts` ships the full 1–4 stroke prefix-trie engine and `WhenExpr` evaluator, while `plugins/workbench` ships only `Mod+Shift+f` and `Mod+Shift+p` in the built-in default layer (`<imp-which-key>` stays unmounted until a user configures a multi-stroke chord in `config.toml`).
   - **Bottom-bar feedback trigger:** `plugins/workbench/ui/feedback.{ts,css}` owns the always-reachable bottom-bar Feedback (`message-square-warning` `!`) action and annotation dialog, writing directly into `plugins/feedback`'s Store/flywheel contract (with zero floating corner FAB overlap and zero per-pane bug icons).

---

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

- **Zero wasted chrome:** Desktop vertical chrome is `36 px` passive top strip + `48 px` single-line active bottom bar = `84 px` total (`90.7%` content height on `900 px` desktop), with zero channel sidebar, zero per-pane titlebars, zero permanent status/onboarding footer strip, zero text labels on chrome icons, and zero idle right column.
- **Calm transient sync indicator:** Network micro-drops `< 2,000 ms` are completely silent (`sync.silent === true`). Disconnects `>= 2,000 ms`, queued offline mutations (`pendingCount > 0`), unresolved conflicts, or a precached `updateReady` build render one compact non-blocking `<imp-badge>` inside the omnibox trailing cluster (`Offline · 2 queued`, `Reconnecting`, or `Update ready`) — never adding a permanent status bar or focus-stealing banner.
- **Default landing:** Cold open without `?view=` lands on `view=chat` (the single chronological Omni-Chat stream). `param.thread` starts empty (`""`), so `pane-thread` starts collapsed (`0 px`) and bottom-left `←` Back renders muted/disabled (`aria-disabled="true"` / `disabled`, `0 px` layout shift when navigation or thread history enables it).

### 1.2 Normative `plugins/workbench/ui/layouts/default.layout.json`

Validated by both `ui/core/mount.ts` (`mode: 'layout'`) and Rust `ui/src/surface_verify.rs`:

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
            "variant": "workspace",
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

When `pane-thread`'s `when` guard is `false`, `pane-feed` takes `100%` of the reading plane and omits the trailing resize gutter. When `param.thread` becomes non-empty, `<imp-split>` reveals `pane-thread` at its persisted trailing ratio (default `0.36`, `min 300 px`) with a single `180 ms` transform/clip spring and remembers user gutter drags independently per `${viewportMode}:chat` key.

### 1.3 Direct Manipulation Without Chrome Clutter & `core/presence` Reveals

Eliminating the 6-icon per-pane titlebar MUST NOT sacrifice tactile direct manipulation. Structural bars (`pane-topbar`, `pane-bottombar`) use `chrome: "none"`; content panes use `chrome: "quiet"` (`0 px` titlebar and `0` visible window-control buttons at rest):

1. **Hairline resize & drag-to-collapse (`<imp-split>`):** Every visible split divider renders as a `1 px` `--imp-border-subtle` hairline at rest with an invisible `12 px` centered pointer hit zone (`44 px` touch pill on coarse pointer) that highlights with `--imp-accent` on hover or keyboard focus (`role="separator"`, `ArrowLeft`/`ArrowRight` resize, `Home`/`End` min/max). Pointer drag runs at `60 fps`; double-clicking a divider resets its default ratio; dragging `48 px` past `minSizesPx` spring-collapses a collapsible pane (`pane-thread` closes and clears `param.thread`, or user-split side panes dock shut); dragging a collapsed edge back past `minSizesPx` re-docks it.
2. **Edge-peek on collapsed panes (`edgePeek: true`):** When a collapsible pane (such as a collapsed docked `pane-thread` or user-split side pane) is collapsed on desktop, keeping the live DOM mounted with `inert` enables an `8 px` viewport-edge hover zone (`160 ms` intent delay) that slides the pane out transiently over `pane-feed` without reflowing the feed until pointer and focus leave (`0 ms` state hydration, scroll preserved); dragging its edge past `minSizesPx` or clicking its pin affordance re-docks it.
3. **Quiet grab-to-rearrange (`chrome: "quiet"`):** Hovering a pane's top-center `8 px` band (or `:focus-within` on the pane handle, touch tap on the handle zone, or `Alt`+pointer-drag on a pane header) reveals a subtle `28×4 px` grab pill. Pulling the pill drags the pane with live translucent drop-zone previews: drop on a target pane's **edge** to split (horizontal/vertical, e.g. docking `Quota` beside `Chat`), **center** to swap or tab-stack, or **tear off** into an edge/corner-resizable floating `<imp-pane>` (dragging back to any split edge snaps and re-docks). Live children reparent via `moveBefore` / `withReparentGuard` (zero draft, scroll, or `<imp-frame>` loss). Every resize, collapse, split, swap, float, and re-dock dispatches a `two-way` `layout.*` command persisted as a sparse user layout delta in `state.local.persisted('workbench.layout.delta')` (undoable via `/undo`; `/layout reset` restores factory `default.layout.json`).
4. **Single reveal/disappear lifecycle (`ui/core/presence.ts`):** Every transient element in MVP Workbench — `pane-thread` open/close/edge-peek, `chrome: "quiet"` grab pills (always paired with `:focus-within` and touch reveal), `quota_pill` risk markers, Settings' conditional `Restart required` banner (`grid-template-rows: 0fr → 1fr`), and Top-Layer `<imp-popover>`/`<imp-dialog>`/`<imp-drawer>`/`<imp-toast>` (`@starting-style` from `--imp-transform-origin`, auto-dismiss paused on hover/focus) — runs through the 4-state `closed → entering → open → exiting → closed` machine: (a) immediate `inert` + `pointer-events: none` + `core/focus` handback on frame 1 of `exiting`, (b) `entering` suppressed during initial page hydrate/restore (zero boot animation flurry), (c) seamless mid-flight reversal with zero jump, and (d) zero spatial travel (`<= 80 ms` opacity crossfade) under `prefers-reduced-motion: reduce`.

### 1.4 Responsive Reflow & Deep-Link History Rules

| Viewport Band | Passive Topbar (`quota` + `agents` pet) | `Chat` View (Single Omni-Chat) | `Quota` / `Agents` / `Settings` | Active Bottom Bar (`←` · `Chat` \| `Omnibox` \| `Feedback !` · `Settings`) |
|---|---|---|---|---|
| **Desktop** (`>= 1120 px`) | `36 px`; calm leading context title + trailing icon-only Quota danger indicator & animated cat pet glyph (`aria-label` + tooltip; click opens `Quota` / `Agents`) | Full-focus 1-pane Omni-Chat (`feed` `1fr`); 2-pane (`feed` `64%` + `thread` `36%`) when `param.thread` set | Full-width reading plane (`max-width: 1440 px` centered); detail `<imp-drawer placement="end">` (`420 px`); Settings has `200 px` sticky category rail | Single `48 px` row: icon-only `←` Back (disabled/muted at root, `0 px` shift) · Chat (`message-circle`) \| expanding Omnibox \| Feedback (`message-square-warning` `!`) · Settings (`settings` gear); completion popover opens upward |
| **Compact / Tablet** (`768..1119 px`) | `36 px` (`44 px` coarse targets); icon-only Quota & cat pet glyphs + tooltip | Full-focus Omni-Chat (`feed` `1fr`); optional `thread` opens as `<imp-drawer placement="end">` (`min(420 px, 52vw)`) over feed | Settings category rail collapses to sticky horizontal filter chips; tables pin leading name column and scroll horizontally inside `<imp-table>` | Single row with `>= 44×44 px` coarse-pointer icon targets |
| **Mobile** (`< 768 px`, down to `320 px`) | `40 px` + `env(safe-area-inset-top)`; leading context title + trailing icon-only Quota & cat pet (`>= 44×44 px` targets, `aria-label`, `0` overflow) | `<imp-nav-stack>`: starts directly on single Omni-Chat `feed` (zero channel drawer); opening a reply pushes `thread` (`16..32 px` guarded edge swipe-back, bottom-left `←` Back, and `popstate`) | Single-column stack; KPI strip 1–2 col wrap; row detail opens `<imp-drawer placement="bottom">`; `<imp-plot>` touch-scrub crosshair | Full-width Omnibox row stacked above `display: grid; grid-template-columns: repeat(4, 1fr)` icon row (`←` Back [disabled/muted at root, `0 px` shift] · Chat · Feedback `!` · Settings), every slot `>= 44×44 px` + `padding-bottom: env(safe-area-inset-bottom)` |
| **Mobile + Virtual Keyboard** (`--imp-inset-kb > 0`) | Remains pinned; `Feedback` dialog sizes to `visualViewport.height` | Active `<imp-scroll pin="bottom">` keeps latest message visible above keyboard | Active Settings `<imp-field>` scrolls into view above keyboard (`scroll-margin-bottom: 16 px`) | `repeat(4, 1fr)` icon row hides (`inert`) while keyboard is open; Omnibox sits flush above `--imp-inset-kb` and completion popover clamps to visible height |

- **Zero-loss transitions:** Crossing `1120 px` or `768 px` reparents live `<imp-pane>` nodes via `Element.prototype.moveBefore` (falling back to `element.ts`'s `withReparentGuard`, with CSS-grid parking for active `<imp-frame>` nodes so iframes never reload). Unsent drafts, caret, focus, scroll offsets, and live subscriptions survive every resize.
- **History discipline:** Changing `view`, `thread`, or `tab` writes `history.pushState` (bottom-left `←` Back and browser Back pop open thread → prior view, becoming muted/disabled at root with `0 px` icon shift). Typing in `q`, toggling `window`/`status`/`modified`, or scrolling uses `history.replaceState`.

### 1.5 Exact 22-Component v0 Flagship Subset (`ui/components/`)

Every MVP Workbench surface MUST compose exclusively from these **22** core `ui/components/` capabilities (plus lazy-loaded `<imp-canvas-annotator>`, fetched only when the user activates `Feedback` screenshot markup). No other items from the 122-component superset block MVP Workbench; all 22 MUST reach full `drivable` maturity (44-token styling, `default`/`warm-paper`/`terminal` light & dark + `contrast: more` pass, WCAG AA + APCA + CVD pass, `44 px` coarse-pointer targets, `prefers-reduced-motion` pass, WAI-ARIA APG 1.3 keyboard pass, and `attachDrivable` WebMCP schema + CDP tests) before `W2` starts:

| # | Primary Tag (`ui/components/`) | Paired Leaf Sub-Tags | Consumed By (MVP v0) | Craft & Invariant Bar |
|---:|---|---|---|---|
| 1 | `<imp-shell>` (`shell`) | — | `default.layout.json` | `banner`/`main`/`contentinfo` landmarks, overlay host, `--imp-inset-{top,right,bottom,left,kb}`, `0` CLS |
| 2 | `<imp-split>` (`split`) | `<imp-pane>`, `<imp-error-boundary>` | `chat`, all layout slots | `chrome="none" \| "quiet"`, `1 px` hairline (`12 px` grab / `44 px` touch), double-click reset, drag-collapse + `8 px` edge-peek, hover/focus grab pill to split/swap/float/re-dock (`two-way` `layout.*`), fault isolation |
| 3 | `<imp-nav-stack>` (`nav_stack`) | — | `chat` (`< 768 px`) | Live-child push/pop, `24 px` left-edge swipe-back, `popstate` sync, spring push transition |
| 4 | `<imp-scroll>` (`scroll`) | — | `channels`, `feed`, `thread`, `quota`, `agents`, `settings` | Native 60fps scroll, `<= 28 px` GPU rubber-band (`transform: none` at rest), opt-in PTR, `pin="bottom"` + unseen pill |
| 5 | `<imp-tabs>` (`tabs`) | — | Root view deck (`workspace`), Quota `Models`/`Slots & Pools` (`underline`) | `keepAlive` + `lazy`, spring sliding indicator (`attachSlidingIndicator`), horizontal roving focus |
| 6 | `<imp-button>` (`button`) | — | All widgets (`topbar`, `omnibox` send, `Reset`, filters, modals) | `solid`/`soft`/`outline`/`ghost`, tones, `press.ts` (`>= 0.97` active scale), loading state, mandatory icon-only `aria-label` |
| 7 | `<imp-icon>` (`icon`) | — | All widgets | Crisp `24×24` stroke SVG registry, optical sizing (`14/16/18/20 px`), `aria-hidden="true"` default |
| 8 | `<imp-badge>` (`badge`) | `<imp-dot>` | `topbar` `quota-pill`, `omnibox` target chip, unreads, Settings provenance/restart, agent/model status | Read-only & `removable` (`×`) variants, CVD-safe shape + color `<imp-dot>`, `tabular-nums` counts |
| 9 | `<imp-avatar>` (`avatar`) | — | `feed`, `thread`, `agents`, `@mention` completion | Image + deterministic OKLCH initials fallback + optional live presence `<imp-dot>`, compact stack for reply previews |
| 10 | `<imp-kbd>` (`kbd`) | — | `topbar` tooltips, `omnibox` `/` list, `settings` shortcuts | Platform-aware glyphs (`⌘⇧P` / `Ctrl+Shift+P`), live-bound to `core/key.chordsFor()` |
| 11 | `<imp-field>` (`field`) | `<imp-input>`, `<imp-textarea>`, `<imp-select>` | `settings`, `feedback`, `quota`/`agents` filter inputs, new channel | Label/hint/error ARIA linking, `type="password"` secret masking, auto-grow textarea, themed select, IME-safe `imp-input`/`imp-change` |
| 12 | `<imp-switch>` (`switch`) | — | `settings` booleans & plugin/group toggles, `feedback` screenshot toggle | `role="switch"`, `aria-checked`, spring thumb (`0 ms` reduced-motion), `44 px` coarse-pointer hit area |
| 13 | `<imp-omnibox>` (`omnibox`) | — | `workbench.omnibox` | Removable target chip slot, 1–6 row IME-safe prompt input, `@`/`#`/`/` provider registry, virtualized upward completion list, `AbortSignal` |
| 14 | `<imp-popover>` (`popover`) | `<imp-tooltip>` | `quota-pill` & `agents-pet` hover summaries, `aux://` preview, control tooltips | `core/floating.ts` top-layer flip/shift, `250 ms` open / `150 ms` close hover-intent + safe-triangle, `Esc` dismiss |
| 15 | `<imp-dialog>` (`dialog`) | `<imp-confirm-gate>` | `workbench.feedback`, `aux://` doc reader, sparse TOML viewer, all `one-way` ops | `FocusLayer: 'modal' | 'confirm'`, refcounted `inert`, focus trap/restore, human-only `isTrusted` gate on `one-way` |
| 16 | `<imp-drawer>` (`drawer`) | — | Compact `thread` (`end`), model/agent detail (`end` / mobile `bottom`) | `FocusLayer: 'drawer'`, spring slide, pointer/touch drag-dismiss with inner-`<imp-scroll>` arbitration, `Esc` close |
| 17 | `<imp-toast>` (`toast`) | — | `feedback` receipt, `settings` save/reset `[Undo]`, mark-read `[Undo]` | Max `3` stacked bottom-end (above omnibox), pause on hover/focus, `role="status"`, 1-tap `doors` undo |
| 18 | `<imp-state-card>` (`state_card`) | `<imp-skeleton>` | Empty/offline/error/disabled states & initial load across all 4 views | Exact-geometry shimmer (`0` CLS swap); actionable copy + single recovery button; zero fake zeroes or stuck spinners |
| 19 | `<imp-feed>` (`feed`) | `<imp-list>`, `<imp-row>` | `swarm.feed` & `swarm.thread` (`feed`), `models.quota_pill` & `swarm.agents_pet` popovers (`list`/`row`) | `core/virtual.ts` keyed/Fenwick variable-height windowing, anchor preservation, compact author grouping, frozen unread divider |
| 20 | `<imp-markdown>` (`markdown`) | — | `swarm.feed`, `swarm.thread`, `aux://` reader | Streaming-safe sanitized GFM, tables, off-thread highlighted fenced code + copy button, `@`/`#`/`aux://` inline token hooks, `isSafeUrl` |
| 21 | `<imp-frame>` (`frame`) | — | `swarm.feed` & `swarm.thread` (`<html-inline>`/`<html-widget>`), artifact previews | `<iframe sandbox="allow-scripts">`, per-request 128-bit CSP nonce, `default-src 'none'`, 1-paint theme sync, clamped `[48, 720]` auto-resize, key-bubble, fail-closed `doors` |
| 22 | `<imp-table>` & `<imp-plot>` (`table`, `plot`, + `meter`) | `<imp-meter>`, `<imp-kpi>` | `models.quota` (`Models` + `Slots & Pools`), `models.quota_pill` popover, `swarm.agents` | Virtualized `role="grid"` (`tabular-nums`, sticky header/col, multi-sort, resize, cross-filter, honest `—`), zero-dep SVG/Canvas `<imp-plot>` (`line`/`area`/`barX`/`ruleX`/`ruleY` + `t` a11y table), `role="meter"` threshold/pace bar |

*Lazy on-demand leaf:* `<imp-canvas-annotator>` (`canvas_annotator.{ts,css}`, `<= 8 KiB` gz) loads only when the user opens `Feedback` with screenshot capture enabled; provides box, arrow, freehand pen, pixelate-redact, and undo over token colors.

---

## 2. `plugins/workbench` Widgets & Strict 2-Shortcut Keymap

### 2.1 Plugin Topology & Boundary

```text
plugins/workbench/
├── Cargo.toml                        # impromptu_workbench — depends ONLY on impromptu_core, impromptu_host, impromptu_store (default=[])
├── plugin.toml                       # name = "workbench"; declares widgets, default layout, settings endpoints/commands, [config_schema]
├── README.md
├── src/
│   ├── lib.rs                        # pub struct Workbench (0 *Plugin suffix); in-proc/OOP core::rpc entrypoint
│   └── settings.rs                   # Schema rollup + provenance + comment-preserving sparse toml_edit patcher (over host::config)
└── ui/
    ├── topbar.{ts,css}               # workbench.topbar    — passive top strip (context title + top-right icon-only status slots)
    ├── bottombar.{ts,css}            # workbench.bottombar — active icon-only `← · Chat | omnibox | Feedback ! · Settings` (+ mobile repeat(4, 1fr))
    ├── omnibox.{ts,css}              # workbench.omnibox   — persistent target-aware Omni/Thread composer + @ & / command bar
    ├── feedback.{ts,css}             # workbench.feedback  — silent capture + quick annotate + submit to plugins/feedback
    ├── settings.{ts,css}             # workbench.settings  — unified rolled-up core + plugin Settings page
    └── layouts/
        └── default.layout.json       # §1.2 default MVP shell
```

`plugins/workbench` MUST NOT import `plugins/models`, `plugins/swarm`, `plugins/feedback`, or `plugins/telemetry` in Rust or TypeScript. Cross-plugin integration happens strictly through three generic `ui/core` registries (`ChromeSlotContribution`, `OmniboxProvider`, and `core.dispatch` commands) plus Store state.

### 2.2 `workbench.topbar` & `workbench.bottombar` — Icon-Only Eyes-Top / Hands-Bottom Chrome

```ts
// Declared in plugin.toml [[chrome]] and mirrored in ui/core/widgets.ts
export type ChromeRegion = 'top-status' | 'bottom-nav' | 'bottom-actions';

export interface ChromeIndicator {
  readonly tone: 'neutral' | 'accent' | 'ok' | 'warn' | 'danger';
  readonly glyph?: 'dot' | 'triangle' | 'ring'; // filled ● (danger), ▲ (warn), ◌ (stale/ring) — CVD-safe shape redundancy
  readonly sprite?: () => SVGSVGElement;        // optional 18x18 token-styled animated SVG (used by swarm.agents_pet cat glyph)
  readonly tooltip: string;                     // concise hover/focus readout, e.g. 'Quota · warning (18% left)' or 'Agents · 6 working'
  readonly ariaLabel: string;                   // complete screen-reader readout (mandatory — all chrome slots are icon-only)
}

export interface ChromeSlotContribution {
  readonly id: 'quota' | 'agents' | 'back' | 'chat' | 'feedback' | 'settings' | `${string}.${string}`;
  readonly plugin: string;
  readonly region: ChromeRegion;
  readonly order: number;                       // top-status: quota=10, agents=20 | bottom-nav: back=10, chat=20 | bottom-actions: feedback=90, settings=100
  readonly icon: string;                        // 1.5px stroke <imp-icon> registry name (icon-only chrome; zero visible text labels)
  readonly ariaLabel: string;                   // default accessible name + <imp-tooltip> label
  readonly disabled?: ReadonlySignal<boolean>;  // e.g. `back` stays mounted disabled/muted at root -> 0px shift
  readonly action:
    | { readonly kind: 'view'; readonly viewId: string }
    | { readonly kind: 'command'; readonly commandId: string };
  readonly indicator?: ReadonlySignal<ChromeIndicator | null>;
  readonly renderPopover?: (root: HTMLElement, ctx: { readonly close: () => void; readonly signal: AbortSignal }) => void;
}
```

**Exact default icon-only chrome slots (`2` passive top-right + `4` active bottom = `6` total, `0` visible text labels):**

| Slot `id` | Region / `order` | Contributing Plugin | Icon Glyph (Icon-Only) | Live State Visual | Click Action | `aria-label` / Tooltip / Popover |
|---|---|---|---|---|---|---|
| `quota` | `top-status` / `10` | `plugins/models` (`models.quota_pill`) | Gauge / quota icon (quiet muted when `ok`/unmetered; `0` text) | CVD-safe `▲` (`warn`), `●` (`danger`), or `◌` (`stale`) marker on icon | `param.view = 'quota'` | Dynamic `aria-label` + tooltip + hover/`ArrowDown` at-risk pools popover (`<= 5` rows, click deep-links pool) |
| `agents` | `top-status` / `20` | `plugins/swarm` (`swarm.agents_pet`) | Animated cat pet glyph (token-styled `18×18` SVG; `0` text) | 4-mood cat animation (`sleeping`, `idle`, `working`, `attention` w/ CVD-safe `warn`/`danger` pip; static pose under `prefers-reduced-motion`) | `param.view = 'agents'` | Dynamic `aria-label` (e.g. `Agents, 6 working`) + tooltip + hover/`ArrowDown` fleet summary popover |
| `back` | `bottom-nav` / `10` | `plugins/workbench` | `arrow-left` (`←`) | Muted & `disabled` at root (stays mounted for `0 px` horizontal shift); active when open thread or view history can pop | `dispatch('workbench.nav.back')` | `Back` (pops open `thread` first, else view history/root `chat`) |
| `chat` | `bottom-nav` / `20` | `plugins/swarm` *(falls back to solo Omni-Chat if `swarm` disabled)* | Rounded `message-circle` speech bubble | Active highlight (`aria-current="page"`) on `view === 'chat'`; quiet accent dot when off-chat and direct `@mention` is unread | `param.view = 'chat'` | `Chat` tooltip (primary space slot; scales to future bottom spaces) |
| `feedback` | `bottom-actions` / `90` | `plugins/workbench` (`workbench.feedback`) | `message-square-warning` (speech bubble with `!` — never a flag) | Quiet dot only if an offline feedback submission is queued | `dispatch('workbench.feedback.open')` | `Send feedback` + `<imp-kbd>Mod+Shift+f</imp-kbd>` |
| `settings` | `bottom-actions` / `100` | `plugins/workbench` (`workbench.settings`) | `settings` (gear) | Quiet amber dot only when `pending_restart_keys.length > 0` | `param.view = 'settings'` | `Settings` (or `Settings · restart pending`) |

**Hard invariants:**

1. **Zero coupling & graceful disable:** Disabling `[plugins.models].enabled = false` omits `quota` (zero error; `?view=quota` shows `<imp-state-card state="empty">` linking to `Settings`). Disabling `[plugins.swarm].enabled = false` omits `agents` and continues serving solo Omni-Chat in `chat`. Disabling `[plugins.feedback].enabled = false` with no `[ui.feedback].script` disables `feedback` cleanly (preserving the 4-slot mobile grid alignment; pressing `Mod+Shift+f` surfaces a quiet `Feedback disabled · Open Settings` `<imp-toast>`, never a silent no-op or `500`). Third-party plugins never silently add default chrome icons unless explicitly enabled in `config.toml` or a custom layout; their views remain immediately reachable via `/` in `workbench.omnibox`.
2. **Navigation, mobile `repeat(4, 1fr)` grid & keyboard collapse:** Active view icon sets `aria-current="page"` and `data-active="true"`. Clicking top-right `quota` or `agents` ALWAYS switches to `Quota` or `Agents` immediately (never hijacked by hover tooltip/popover); `ArrowLeft`/`ArrowRight` roves across each bar and `ArrowDown` opens a slot's keyboard-inspectable popover (`Escape` restores focus). On `< 768 px`, the 4 bottom icon controls (`back`, `chat`, `feedback`, `settings`) sit in a `grid-template-columns: repeat(4, 1fr)` row below the Omnibox with centered `>= 44×44 px` touch hit targets and `padding-bottom: env(safe-area-inset-bottom)`, hiding (`inert`) whenever `--imp-inset-kb > 0` so the Omnibox rests flush on the virtual keyboard.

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

Evaluated reactively from `(urlParams.thread, localState.chipDismissedToOmni)` with **strict total ordering** (zero channels in MVP):

1. **Explicit chip dismissal (`chipDismissedToOmni === true`):** Set when the user clicks `×` on the `Thread #<shortId> ×` chip or presses `Backspace` in an empty omnibox (`value === '' && selectionStart === 0 && selectionEnd === 0 && attachments.length === 0`); resolves to `{ kind: 'omni' }` (no removable chip, clean placeholder `Message, @agent, or / for commands…`). Cleared automatically whenever the user opens a message reply thread in `swarm.feed`.
2. **Open reply thread (`param.thread !== ''`):** Resolves to `{ kind: 'thread', threadId: param.thread, shortId }`; renders removable chip `Thread #<shortId> ×` and placeholder `Reply in thread, @agent, or / for commands…`.
3. **Default (`omni` — single Omni-Chat stream):** Resolves to `{ kind: 'omni' }`; sends directly to the single chronological Omni-Chat Store graph stream from any view (`Chat`, `Quota`, `Agents`, or `Settings`).

#### Transition & Edge-Case Matrix (Normative)

| User Action | Before (`view`, `target`) | After (`view`, `target`) | Draft Behavior |
|---|---|---|---|
| Cold boot (single Omni-Chat, no thread) | — | `chat`, `omni` | Restores `drafts['omni']` from IDB in `0` RTT |
| Click reply on `msg-42` in Omni-Chat | `chat`, `omni` | `chat`, `Thread #42 ×` | Flushes `drafts['omni']`; loads `drafts['thread:msg-42']` |
| Press `Esc` or `←` Back (closes thread) | `chat`, `Thread #42 ×` | `chat`, `omni` | Flushes `drafts['thread:msg-42']`; restores `drafts['omni']` |
| Switch `Chat` → `Quota` → `Agents` → `Settings` | `chat`, `Thread #42 ×` | `quota`/`agents`/`settings`, `Thread #42 ×` | **Target & draft preserved intact** across all view switches |
| Click target chip `Thread #42` while on `Quota` (not the `×`) | `quota`, `Thread #42 ×` | `chat`, `Thread #42 ×` | Jumps back to that exact reply thread; preserves draft & omnibox focus |
| Click `×` on `Thread #42 ×` (or `Backspace` on empty input) | any view, `Thread #42 ×` | same view, `omni` (`chipDismissedToOmni = true`) | Preserves `drafts['thread:msg-42']` untouched; loads `drafts['omni']` |
| Open reply on `msg-99` after `×` dismissal | `chat`, `omni` | `chat`, `Thread #99 ×` (`chipDismissedToOmni = false`) | Flushes `drafts['omni']`; loads `drafts['thread:msg-99']` |
| Target root message deleted remotely | any, `Thread #42 ×` | same, `omni` + quiet toast `Thread removed — switched to Chat` | Unsent `drafts['thread:msg-42']` retained in IDB + 1-tap `Copy draft` in toast |

#### Inline `@agent` & `/` Command Modes

1. **`@<query>` agent & role mentions (`swarm.omnibox.mentions` provider):** Triggers at input start or after whitespace/punctuation (`/(?:^|[\s(])@([a-z0-9_:-]*)$/i`). Opens upward virtualized completion list showing matching online agents first (avatar, `@id`, role, live `<imp-dot>` status), then offline agents, then `@role:<role>` targets. Accepting inserts `@<id> `. On submit, recipient notifications (`to` / `agents_to_notify`) and Store graph `mentions` edges are extracted strictly from `@<id>` tokens still present in the final submitted text (outside fenced code blocks and inline backticks) — deleting an `@mention` before pressing `Enter` never ghost-notifies that agent.
2. **`/<query>` command mode (built-in `core/dispatch` provider + plugin providers):** When input starts with `/` (no leading space) and has no newline, omnibox enters command mode: a `/` mode indicator highlights, and the upward `<imp-omnibox>` list shows matching active `CommandSpec`s (filtered by `when` and `doors.can()`, ranked by prefix/word-boundary match + persisted frecency, displaying `<imp-kbd>` only for commands with an active binding and a confirmation badge for `one-way` commands). Core v0 slash commands:
   - Navigation: `/chat`, `/back`, `/quota [models|slots]`, `/agents [status]`, `/settings [section]`, `/feedback`, `/find <query>` (filters Omni-Chat time view by text, `@agent`, tag, or linked node)
   - Preferences & actions: `/theme [default|warm-paper|terminal|light|dark|system]`, `/contrast [normal|more]`, `/density [compact|default|comfortable]`, `/model [<spec>]` (sets active/default model), `/layout [reset]`, `/refresh` (refreshes active surface / triggers `models.refresh`), `/mark-read`, `/undo`, `/redo`
   - Guard against accidental chat leak: Pressing `Enter` on an unrecognized `/foo` does NOT post `/foo` to Omni-Chat; it shows a subtle inline hint (`Unknown command /foo — Shift+Enter for newline or leading space to send literally`). Exiting command mode (`Escape` or deleting `/`) leaves the active message target intact.
3. **Local-authoritative drafts:** Stored in `state.local.persisted('workbench.drafts', {})` keyed by `targetKey(target)`: `0 ms` signal update on keystroke, `120 ms` debounced IndexedDB commit, `BroadcastChannel` multi-tab sync (LWW by `updatedMs`, never clobbering a focused or `isComposing` input), bounded to `64` non-empty entries (`<= 64 KiB` each; oldest evicted FIFO). Attachments (paste or drag-drop images/files up to `9 MiB`) upload immediately as content-addressed Store blobs (`POST /api/blobs`) and persist by `blobId` reference.
4. **Optimistic `two-way` send & offline resilience:**
   - Pressing `Enter` (when `!isComposing && keyCode !== 229`, completion popover closed, and trimmed text or attachments non-empty) dispatches `swarm.message.send` (carrying optional `replyTo: threadId` for `reply_to` Store graph edge on `thread` target) with a fresh 128-bit `clientOpId` (`[A-Za-z0-9_-]{22}`).
   - In the same frame (`<= 16 ms`): clears `drafts[key]`, keeps omnibox editable and focused for immediate follow-up messages, and appends an optimistic record to `state.pending` (persisted in IDB `outbox`). If sent while viewing `Quota`/`Agents`/`Settings`, shows a quiet 2.5s `<imp-toast>` (`Sent to Chat · View` or `Sent to Thread #42 · View`) without yanking the user off their current page.
   - Offline / flaky network: mutations queue in FIFO order in `state.pending` (omnibox trailing badge shows `Offline · N queued`), auto-drain on `online` / SSE reconnect with server-side `client_op_id` deduplication (`0` duplicate messages across retries or server restarts), and swap atomically to the confirmed record when the SSE delta echoes `clientOpId` (`0` flicker). On non-retryable `4xx` / `409` rejection (e.g. policy veto or deleted parent message), the pending row flags `Failed` and a 1-tap `Restore draft` restores the exact text + attachments into `drafts[key]` (without overwriting any newer text typed since — appends cleanly if non-empty).

### 2.4 `workbench.feedback` — Silent Viewport Capture, Quick Annotate & Submit

Replaces `ui/components/feedback_{fab,modal}.ts` (`1,898` LOC) and decouples the generic `<imp-canvas-annotator>` from the `workbench.feedback` dialog (`~320` LOC):

1. **Trigger (`workbench.feedback.open`, `Mod+Shift+f` or bottom-bar `Feedback` `message-square-warning` `!` icon):**
   - Captures the current viewport **silently before mounting the dialog scrim** (`<= 120 ms` budget, zero browser screen-capture permission prompt, zero flash): clones visible light-DOM + computed token styles into a bounded offscreen `<canvas>` (at `min(devicePixelRatio, 2)`, capped at `2560 px` max edge, PNG `<= 4 MiB`), masking every `[data-secret]` / `input[type="password"]` bounding box with solid `--imp-surface-3` (`[REDACTED]`) and substituting opaque `<imp-frame>` regions with a clean titled frame placeholder. If rasterization fails or exceeds `250 ms`, opens the dialog immediately without blocking and allows paste/drop screenshot attachment.
   - Snapshots sanitized `FeedbackContext`: `{ url, view, thread_id, focused_pane, viewport: { width, height, dpr, mode }, theme: { id, scheme, contrast, density }, ui_version, sync: { phase, last_seq, pending_count }, recent_errors }` (bounded 25-entry window `error`/`unhandledrejection` ring, every string scrubbed through secret redaction; zero form field values or auth headers).
2. **Annotate & compose (`<imp-dialog>`, `FocusLayer: 'modal'`):**
   - Initial focus lands on required `Summary` `<imp-input>` (`1..MAX_TITLE_CHARS`, placeholder `What went wrong or could be better?`), followed by optional `Details` `<imp-textarea>` (`<= MAX_BODY_CHARS`), `Include screenshot & diagnostics` `<imp-switch>` (default `true`), the captured screenshot preview with 1-click inline `<imp-canvas-annotator>` tools (`Box`, `Arrow`, `Pen`, `Redact`, `Undo`; 3 high-contrast semantic swatches; lazy-loaded on open), paste/drop support for up to `MAX_FEEDBACK_IMAGES` (`plugins/feedback` limit), and `[Cancel]` + primary `[Send Feedback]` (`Mod+Enter` submits from inside dialog).
   - Accidental-dismiss protection: pressing `Escape` closes immediately when clean; when dirty, caches the in-progress `{ summary, details, strokes, screenshotBlob }` in `state.local.transient('workbench.feedback.draft')` for `10 min` and shows a `Draft saved · Reopen` toast (zero annoying "Are you sure?" modal-on-modal).
3. **Submission (`workbench.feedback.submit`, `door: 'two-way'`):**
   - Encodes annotated PNG (compositing `Redact` regions destructively before upload so underlying pixels are unrecoverable), stores attachment(s) as content-addressed `UiBlob`s, and submits to `POST /api/feedback` (`ui/src/api_feedback.rs` → `impromptu_feedback::submit_feedback_with_attachments`) carrying `client_op_id`.
   - `plugins/feedback` persists the `feedback` node in Store; when the decoupled Store-scope `feedback_flywheel` policy group (`plugins/feedback/plugin.toml`) is enabled with `auto_promote = true`, it promotes the feedback node to a `P0` task automatically and resolves it when the linked task completes. When `[ui.feedback].script` is explicitly configured in user `config.toml`, the opt-in outbound hook executes asynchronously with timeout and secret scrubbing.
   - Offline: queues in `state.pending` (with bounded PNG blob in IDB outbox) and drains automatically on reconnect. On ack: closes dialog, restores exact prior focus/scroll/omnibox state, and fires `<imp-toast>` (`Feedback submitted · <id>`).

### 2.5 Strict v0 Default Keymap (Only `Mod+Shift+f` & `Mod+Shift+p`)

#### Built-In Global Bindings (Complete Set — Exact `2`)

| Canonical Chord | Apple Display | Linux / Win / ChromeOS | Dispatched Command | `allowInEditable` | Behavior |
|---|---|---|---|---|---|
| `Mod+Shift+f` | `⌘⇧F` | `Ctrl+Shift+F` | `workbench.feedback.open` | `true` | Captures viewport silently & opens Feedback dialog (if already open, focuses its `Summary` input) |
| `Mod+Shift+p` | `⌘⇧P` | `Ctrl+Shift+P` | `workbench.omnibox.focus` | `true` | Focuses `workbench.omnibox` input at saved caret (if already focused, selects input text so typing `/` or prose starts immediately) |

**Explicitly zero other global bindings by default:**

- `ShortcutsConfig::default()` (`ui/src/shortcuts.rs`) reduces to `focus_omni = "Mod+Shift+p"`, `open_feedback = "Mod+Shift+f"`, and `bindings: BTreeMap<String, String> = {}` (empty). Legacy default chords `Mod+Shift+a`, `Mod+;`, `Mod+Shift+r`, `Mod+,`, `Mod+]`, `Mod+[`, `Mod+k`, `Mod+1..9`, `Mod+Backslash`, `?`, bare `/`, `g *`, and `Space w *` are **not** bound in v0 (preserving every native browser shortcut including `Mod+Shift+r` reload, `Mod+f` find-in-page, `Mod+c/v/x/a/z`, and `Space` page scroll).
- Standard component-local WAI-ARIA keys remain active strictly inside their focused component or active focus scope (never as global hotkeys):
  - `Escape`: dismisses the single topmost transient layer via `core/focus.ts` (`completion popover` → `hover/keyboard popover or tooltip` → `confirm-gate` → `dialog` / `drawer` → `open thread pane` → `omnibox / command mode`; no-op at root).
  - `Enter` / `Shift+Enter`: submit vs newline in `omnibox` (IME-guarded); accept completion when popover item highlighted; activate focused button/row; `Mod+Enter` submits open `Feedback` dialog.
  - `Tab` / `Shift+Tab`: standard landmark & control traversal (trapped only inside `modal` / `confirm` layers).
  - `ArrowUp/Down/Left/Right`, `Home`, `End`, `PageUp/Down`, `Space`: roving tabindex in topbar, bottombar, tabs, completion list, `<imp-table>`, and `<imp-plot>`; native scroll in `<imp-scroll>`.
  - `Backspace`: when `omnibox` input is focused, empty (`""`), non-composing, and has a removable target chip (`Thread #<shortId>`), dismisses chip to `omni`.
- **`<imp-frame>` keyboard escape hatch:** Focused sandboxed frames bubble unconsumed `focus_omni` (`Mod+Shift+p`), `open_feedback` (`Mod+Shift+f`), and root-level `Escape` via `frame.key_bubble` so embedded widgets never trap keyboard focus (WCAG 2.1.2).
- **Zero-code extensibility via user `config.toml`:** Because `ui/core/key.ts` runs the full 1–4 stroke prefix-trie engine underneath, users can rebind or unbind (`""`) either default key or add any single-stroke or multi-stroke chord later in `[ui.shortcuts]` without changing a line of code:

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

---

## 3. Unified Rolled-Up Settings (`workbench.settings` & Sparse User `config.toml`)

### 3.1 Grounding in Existing Config Architecture & Root-Cause Fixes

Inspection of `HEAD` shows strong reusable foundations alongside four specific gaps to close:

- **Existing foundations reused directly:**
  - `host/src/config/mod.rs`: `default_config_path()` (`$XDG_CONFIG_HOME/impromptu/config.toml` or `~/.config/impromptu/config.toml`), `resolve_config_path()`, `write_file_atomic()` (sibling `.tmp.<pid>.<seq>`, `0600` on create, atomic `rename`), `set_plugin_groups_enabled()`, `set_plugin_group_config()` (with `validate_json_schema`), `reject_legacy_plugin_config_keys()`, and `materialize_default_plugins_config()` (`state_dir()/imp.default.toml`).
  - `host/src/config/{redact,watch}.rs`: zero-dep `redact_secrets()` / `redact_json()` (`SENSITIVE_KV_EXACT` + `SENSITIVE_KV_SUFFIXES` + PEM/Bearer/URL scrubbers) and `(mtime_ns, len, ino)` stat-cached `ConfigWatch<T>` (`1 s` debounce, last-known-good retention).
  - `host/src/plugin/{manifest/mod.rs, builder/mod.rs, rpc/methods.rs, host/mod.rs, exec/reload.rs}`: `PluginManifest.config_schema`, `PluginGroupDecl.config_schema`, `PluginBuilder::config_schema_for::<C>()` (`schemars::JsonSchema`), `HelloReply.config_schema`, `PluginHost::config_schemas()`, pinned-group enforcement, and zero-restart `PluginReloadHandle::reload_from_config()` (`config/reload` RPC).
  - `plugins/services/src/inspect/dry_run.rs` + `imp/src/cli/inspect/collect.rs`: multi-layer `build_config_provenance()` + `collect_imp_env_layer()` + `collect_cli_layer()`.
  - `Cargo.toml`: `toml_edit = "0.25"` is already a workspace dependency (used across `imp/src/cli/plugin*.rs`).
- **Four `HEAD` defects resolved:**
  1. *Comment destruction & default bloat:* `GET /api/config` (`ui/src/api_config.rs`) merges `merge_runtime_defaults()` into disk config, and `POST /api/config` writes the full blob through `save_config_json()` → `toml::to_string_pretty()`, wiping comments/formatting and persisting every untouched default. Replaced by `host::config::patch_user_config_toml()` over `toml_edit::DocumentMut`.
  2. *Bundle-default vs user-config target confusion:* When launched without a user `config.toml`, `imp/src/default_config.rs` passes `state_dir()/imp.default.toml` (auto-regenerated bundle defaults). Settings writes MUST always target `user_config_path` (explicit operator `--config <path>`, else `default_config_path()` `~/.config/impromptu/config.toml`) and MUST NEVER mutate `state_dir()/*.default.toml`.
  3. *Split schema dialects & duplicated plugin fields in `ui/`:* `ui/src/config.rs` hardcodes flat schemas for `[models]`, `[models.policy]`, `[models.retry]`, `[skills]`, `[swarm]`, `[roles]`, and `[store]` while `plugin.toml` `[groups.config_schema]` uses JSON Schema. Unified into one JSON-Schema-backed `SettingsCatalog` where core owns only core sections and each plugin exports its own section(s) + group schemas.
  4. *`[REDACTED]` string round-trip & missing lock badges:* `GET /api/settings` replaces `"[REDACTED]"` sentinel strings with opaque `secret_state` metadata and attaches exact per-field layer provenance (`default | user | role | env | cli`) so CLI/env-locked fields render read-only badges and raw secrets never enter the browser DOM, network responses, or WebMCP snapshots.

### 3.2 Declarative Settings Schema Contract (Core + Every Loaded Plugin)

Core `imp` (via `schemars::JsonSchema` on typed config structs) and every discovered plugin (via `[config_schema]` and `[[groups]] [groups.config_schema]` in `plugin.toml`, or dynamic `HelloReply.config_schema` for runtime-registered options) export standard JSON Schema Draft 2020-12 objects with uniform metadata:

```toml
# Example inside plugins/swarm/plugin.toml (top-level section + per-group schema)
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

1. **Single source of truth for defaults:** Core sections (`general` root keys, `[ui]`, `[ui.shortcuts]`, `[ui.feedback]`, `[upgrade]`) derive defaults and types from the exact Rust config structs (`UiConfig`, `ShortcutsConfig`, `UiFeedbackTomlConfig`, `UpgradeConfig`). Every plugin owns its own domain table (`store` → `[store]`/`[[stores]]`, `models` → `[models]`/`[models.policy]`/`[models.retry]`/`[models.entries]` + `gemini` & `quota_guard` groups, `swarm` → `[swarm]`/`[roles]` + policy groups, `skills` → `[skills]`, `services` → `[tools]`/`[tool_policy]` + `rbac`, `feedback` → `feedback` & `feedback_flywheel`, `telemetry`, `tape`, `knowledge`, `compaction`, `cron`, `fs`/`safe_fs`, `shell`/`safe_shell`/`loop_breaker`, `net`/`safe_net`, `mcp`, `workspace`, `workbench`, plus any installed downstream or user plugin). A unit test asserts every plugin's `config_schema` defaults match `serde` deserialization of `{}`.
2. **Automatic secret promotion:** Any field with `"x-secret": true` OR whose leaf key matches `host/src/config/redact.rs` `is_sensitive_key_name()` (including `api_key`, `auth_token`, `*_token`, `*_secret`, `*_password`, `private_key`, `authorization`) is unconditionally forced to `control: 'secret'`, hiding raw values in `GET /api/settings`, redacted raw TOML preview, `config.updated` events, and WebMCP state.
3. **One-way guard classification:** Fields that widen network/trust boundaries (`ui.allow_remote`, `ui.allow_unauthenticated`, `ui.auth_token`, `upgrade.allow_remote`, `upgrade.apply_cmd`, `plugins.paths`, `tools.paths`, `tools.env_passthrough`, clearing a secret, or setting `enabled = false` on any `groupKind === 'policy'` group) carry `door: 'one-way'` and require human `isTrusted` confirmation in `<imp-confirm-gate>`. Non-security preferences carry `door: 'two-way'` with instant undo.

### 3.3 Precedence & Comment-Preserving Sparse `toml_edit` Write Contract

**Six-step effective value resolution (lowest → highest, computed by `build_config_provenance`):**
`0: schema default` → `1: auto-generated bundle default (state_dir()/*.default.toml, read-only)` → `2: user config.toml (sole write target)` → `3: active [roles.<role>] overlay` → `4: environment variables (IMP_*, provider *_API_KEY)` → `5: CLI flags (--model, --ui-port, --store, --timeout, --skills, --principal, --verbose)`.

**Mutation endpoint (`PATCH /api/settings` → `host::config::patch_user_config_toml`):**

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

**Exact atomic write invariants (`host::config::patch_user_config_toml`):**

1. **Auth & taint gate:** Rejects unauthenticated, non-admin (`require_ui_roster_admin`), and untrusted/tainted requests with `403`. Rejects mutations to `pinned` groups (`enabled = false`) and `env`/`cli`-locked paths (`op: 'set'`) with `409 E_SETTING_LOCKED` (an `op: 'unset'` clearing a shadowed `userValue` under an `env`/`cli` lock IS permitted). Secret writes require a browser-originated human request (rejected for WebMCP/agent callers).
2. **Optimistic file-hash CAS:** Acquires the per-path config write mutex, reads raw UTF-8 bytes of `user_config_path` (treating `ErrorKind::NotFound` as `""`), and verifies `sha256(raw) == req.baseHash`. On mismatch (e.g. concurrent edit in `$EDITOR` or another process), returns `409 E_CONFIG_CHANGED` with the fresh `SettingsSnapshot` — zero silent overwrite.
3. **Format- & comment-preserving AST edit (`toml_edit::DocumentMut`):**
   - Parses `raw` into `DocumentMut` (returning `400 E_TOML_SYNTAX` with exact line/column if the user's file currently has a hand-edit syntax error — zero `.unwrap_or_default()`).
   - Segments `path` along schema section + key boundaries (handling quoted map keys such as `models.entries."gemini:gemini-2.5-pro".timeout_secs` without mis-splitting dots).
   - **`op: 'set'`:**
     - For `control === 'secret'`: requires non-empty string, rejects `"[REDACTED]"` and `"[REDACTED_PRIVATE_KEY]"` literals (`400 E_REDACTED_PLACEHOLDER`), and updates only that leaf `Item::Value` while preserving its `decor()` (leading whitespace + trailing inline `# comment`). Untouched secret keys elsewhere in `DocumentMut` remain untouched in place.
     - For non-secret controls: if `canonical_eq(value, field.defaultValue)` (and the field is not overriding a differing Layer-1 bundle entry): if the key is absent from `DocumentMut`, skips as a **no-op** (never writes untouched defaults!); if the key was present in `DocumentMut`, removes it cleanly (same as `op: 'unset'`) so setting a field back to its default automatically restores sparsity. Otherwise updates the leaf `Item::Value` in place, copying `old.decor()` (`prefix` + `suffix`, keeping inline `# comment` intact), creating `[section]` with implicit parent tables only when missing.
   - **`op: 'unset'` (Reset):** Removes only the target leaf key from its table. Walks ancestor tables bottom-up and prunes a table **iff** it contains zero remaining entries AND its `decor()` contains no `#` comment lines. If every override is reset and the file had no comments, writes a clean `0`-byte (or comment-only) `config.toml` — never deleting user header comments.
   - **Byte-for-byte preservation:** Every untouched section, unknown/third-party key, blank line, header comment, inline comment, key ordering, hex/underscore literal formatting, and array layout outside the mutated leaf node(s) is preserved verbatim (asserted by property & golden tests).
4. **Pre-write full validation:** Merges the candidate `DocumentMut` over schema/bundle defaults and validates (a) every mutated field against its JSON Schema (`validate_json_schema`), (b) cross-field invariants (`validate_combined_config`, `validate_shortcuts` collision check, `reject_legacy_plugin_config_keys`, `validate_plugins_group_entries`), and (c) full `toml::from_str::<toml::Value>` round-trip on the serialized output. On failure (or `validateOnly: true`), zero bytes are written to disk and structured `{ path, code, message }` diagnostics return.
5. **Atomic commit & permissions:** Writes `doc.to_string()` via `write_file_atomic` (creates parent `~/.config/impromptu/` if missing, sets mode `0600` on newly created `config.toml` and whenever any `control === 'secret'` value is written — tightening pre-existing `0644` files on Unix so secrets are never world-readable — otherwise preserves existing permissions, calling `sync_all()` on the sibling temp file before `rename()`).
6. **Hot-reload vs restart-required propagation:**
   - Immediately calls `PluginReloadHandle::reload_from_config()` (delivering live `config/reload` RPC to every running plugin whose effective config or `group_configs` changed — zero process restart), refreshes UI theme/density/shortcuts signals, advances `ConfigWatch<T>` consumers, and emits `config.updated` (`{ base_hash, changed_paths, pending_restart_keys, saved_at_ms }`, zero secret values) on SSE so all open browser tabs reconcile in `< 50 ms`.
   - Recomputes `pendingRestartKeys` by comparing effective values of all `reload === 'restart'` keys against the server's immutable boot-time snapshot (so changing `ui.port` `7700 -> 7710` flags `pendingRestart = true`, and resetting `ui.port` back to `7700` clears `pendingRestart = false` immediately!).

### 3.4 `workbench.settings` Page Layout & Interaction

- **Structure:** Sticky header (`Filter settings…` `<imp-input>`, `Modified (N)` `<imp-button>` filter toggle, muted file caption `~/.config/impromptu/config.toml · N overrides`, and `View TOML` ghost `<imp-button>`) + conditional `Restart required` `<imp-banner tone="warn">` (shown only when `pendingRestartKeys.length > 0`, listing modified keys + `[Restart]` `one-way` action when `allowRestart`) + 5 clean categories (`Appearance & Workbench`, `General & Runtime`, `Models & Routing`, `Swarm & Agents`, `Plugins`).
- **Field row anatomy (`<imp-field>`):**
  - Leading: human `title`, muted monospace `path` (click copies key), `description`, and conditional badges (`Restart required` in `warn` when `reload === 'restart'`, `Policy` / `Capability` on group rows, `Set by --flag` / `Set by ENV_VAR` in `info` when `locked`).
  - Modified state (`modified === true`): crisp `2 px` `--imp-accent` leading rule, concise `Default: <formatted>` caption beneath description, and 1-click `Reset` ghost `<imp-button>` (`op: 'unset'`, `two-way` with `Undo` toast recording previous non-secret `userValue`).
  - Control mapping: `boolean` → `<imp-switch>` (instant commit); `enum` → `<imp-select>` (instant commit, live 1-paint preview for `ui.theme` and `ui.density`); `integer`/`number` → `<imp-input type="number">` (`tabular-nums`, `min`/`max`, commit on blur/`Enter` or `400 ms` idle); `string` → `<imp-input>`; `secret` → `<imp-input type="password" data-secret="1" autocomplete="off">` + `[Save]` / `[Clear]` (`one-way`); `string_list` → removable `<imp-badge>` chips + inline add `<imp-input>`; `chord` → key-recorder `<imp-input>` rendering canonical `<imp-kbd>` with live conflict check.
  - Read-only sparse TOML preview (`View TOML` `<imp-dialog>`): renders exact on-disk sparse `user config.toml` (with every secret value scrubbed server-side to `"[REDACTED]"`), file path copy button, and live update when the user edits `config.toml` in an external editor. Zero raw full-blob overwrite form (preventing accidental comment/secret clobbering; external `$EDITOR` edits hot-reload cleanly).

---

## 4. Unified Models & Quota (`plugins/models`)

### 4.1 OSS Provider Consolidation (`plugins/gemini` → `plugins/models`)

1. **Single OSS models crate (`plugins/models/`):** Fold `plugins/gemini/` (`src/{lib,plugin,wire,sanitize,retry,discover,duration,contract}.rs`, `3,580` LOC) into `plugins/models/src/gemini/` and delete standalone `plugins/gemini/` (removing `impromptu_gemini` from `Cargo.toml`, `imp/src/default_config.rs`, and `imp/src/builtins.rs`; re-exporting `impromptu_models::gemini::{Gemini, GeminiRuntime, is_long_term_quota_exhausted, parse_go_duration, parse_quota_reset_delay}`).
2. **Decoupled `[[groups]]` inside `plugins/models/plugin.toml` (preserving `Capability != Policy`):**
   - `models` (`kind = "capability"`, `scope = "agent"`, `default_enabled = true`): `[models]` configured HTTP/exec/echo providers, branch-local cache-sticky `ModelRouter` / `VirtualModelResolver`, in-turn `advisor` tool, and the single `CatalogDelta` Store applier (`apply_catalog_delta`).
   - `gemini` (`kind = "capability"`, `scope = "agent"`, `default_enabled = true`): `gemini:*` scheme completion provider and `gemini_discover` (`read` door) tool, emitting `CatalogDelta` directly in-crate; independently toggleable via `[plugins.gemini].enabled = false`.
   - `quota_guard` (`kind = "policy"`, `scope = "agent"`, `default_enabled = true`): 429 cooldown marks, proactive budget warning/failover, and `quota.cleared` wakeups; disabling `[plugins.quota_guard].enabled = false` leaves `models` and `gemini` completions working unchanged.
3. **Downstream multi-provider adapter contract:** Organization- or vendor-specific provider suites (including multi-backend cloud/internal model and Language-Server/shared-slot routers consolidated into a single downstream `models` adapter plugin) connect purely over the `core::rpc` `model/complete` + `ModelRpcError` + `CatalogDelta` (`catalog.delta` / `models.refresh`) contract and write into the exact normalized Store tables below. `plugins/models/ui/` and `plugins/telemetry` contain **zero** hardcoded provider names, model-slug regexes, or vendor branches.

### 4.2 Normalized OSS-Pure Quota, Slot & Usage Store Contract

Builds directly on the existing `store_table!` schemas in `plugins/models/src/{models.rs,quota.rs}` and `plugins/telemetry/plugin.toml`, formalizing `QuotaBucketMeta` so generic `plugins/models/ui/` drives both the topbar `quota-pill` and the full `Quota` page (`Models` + `Slots & Pools`):

| Store Table (File) | Primary Key | Writer(s) | Normalized Fields Consumed by `plugins/models/ui/` |
|---|---|---|---|
| `models` (primary `Store`, versioned) | `id` (`<provider>:<slug>`) | `plugins/models` (`CatalogDelta`), provider adapters | `id`, `provider`, `surface`, `tier`, `display_name`, `status`, `available`, `cooldown_until`, `last_error`, `bucket_id`, `quota_pct`, `no_limit`, `metering`, `max_tokens`, `max_output_tokens`, `meta` (`bucket_key`, `slot_id`, `aliases`, `in_config`, `cost_shorthand`, `cost_weights`, `endpoints`, `probes`) |
| `quota_buckets` (`telemetry.db`, versioned) | `bucket_key` | `plugins/models` (`CatalogDelta`), quota/slot pollers | `bucket_key`, `provider`, `surface`, `rollup_group`, `bucket_id`, `display_name`, `sharing_scope` (`isolated` \| `shared_user` \| `shared_pool`), `capacity`, `capacity_unit`, `window`, `no_limit`, `remaining_fraction` (`0..1`), `remaining_units_est`, `reset_time_ms`, `burn_pct_per_hr`, `delta_pct`, `updated_ms`, `meta: QuotaBucketMeta` |
| `quota_samples` (`telemetry.db`, 7d / 1,500 cap) | `(bucket_key, ts_ms)` | `plugins/models` (`append_quota_sample`) | `bucket_key`, `ts_ms`, `remaining_fraction`, `remaining_units_est`, `reset_time_ms` (drives 1h burn derivation `compute_burn_pct_per_hr_1h` & headroom burn `<imp-plot>`) |
| `usage` (`telemetry.db`, indexed by `ts_ms`, `bucket_key`, `endpoint`, `agent_id`) | `id` | `plugins/telemetry` (`model.*` observer + incremental local sync) | `ts_ms`, `agent_id`, `provider`, `endpoint`, `bucket_key`, `model`, `requests`, `tokens_in`, `tokens_cached`, `tokens_cache_write`, `tokens_out`, `tokens_thought`, `weighted_units`, `billed_usd`, `latency_ms`, `http_status`, `errors_429`, `source` |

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

**Step 1 — Active-relevance filter (zero false alarms on unused/unmetered/disabled buckets):**  
A bucket `b` participates in the topbar rollup **iff** all four hold:

1. `b.providerEnabled === true` and `b.meta.hidden !== true`.
2. `regime(b) ∈ { 'windowed_pool', 'shared_guardrail', 'rate_ceiling' }` (`unmetered` and `unknown` are strictly excluded).
3. At least one member model is active (`in_config`, default/fallback/virtual-route target, `active_agents_count > 0`, `assigned_agents_count > 0`, or `mine_requests_24h > 0`). Zero-traffic unconfigured buckets NEVER light up the topbar pill.
4. For `circuitOpenUntilMs > nowMs`, at least one active agent, default model, or configured route without an unthrottled same-group fallback references `b`.

**Step 2 — Freshness & stale-sample honesty:**

- `ageMs = max(0, nowMs - b.updated_ms)` against `staleAfterMs = b.meta.staleAfterMs ?? 900_000` (`15 min`).
- If `b.updated_ms <= 0 || ageMs > staleAfterMs`, mark `isStale = true`:
  - If `b.reset_time_ms != null && b.reset_time_ms <= nowMs`, the quota window has already rolled over since the last sample — return `severity: 'stale'` (never false `danger` from a pre-reset stale snapshot).
  - If `b.reset_time_ms == null || b.reset_time_ms > nowMs`, evaluate last-known severity below and set `isStale = true` (`"14% · stale 22m ago"` in popover); cap purely burn-projected escalation at `'stale'` when `ageMs > staleAfterMs`.

**Step 3 — Per-bucket severity thresholds & burn-rate projection:**

- **Reliable burn rate (`burnPctPerHr`):** Computed from `quota_samples` in `[nowMs - 3_600_000, nowMs]` (`compute_burn_pct_per_hr_1h`), gated on `>= 2` samples spanning `>= 10 min` and net drop `>= 1.0%` (suppressing noisy extrapolation from a single burst). `etaHrs = burnPctPerHr >= 0.5 ? remainingPct / burnPctPerHr : Infinity`; `resetHrs = reset_time_ms > nowMs ? (reset_time_ms - nowMs) / 3_600_000 : null`; `projectedAtResetPct = resetHrs != null && isFinite(etaHrs) ? remainingPct - burnPctPerHr * resetHrs : null`.
- **`windowed_pool`:**
  - `danger`: `remainingPct <= 10.0` · OR `circuitOpenUntilMs > nowMs` · OR (`userQuota429Count1h >= 3 && userQuota429Pct1h >= 5.0`) · OR (`remainingPct <= 25.0 && resetHrs != null && resetHrs >= 0.25 && etaHrs <= min(1.0, 0.5 * resetHrs)`).
  - `warn`: `remainingPct <= 25.0` · OR (`resetHrs != null && resetHrs >= 0.25 && burnPctPerHr >= 2.0 && projectedAtResetPct != null && projectedAtResetPct < 5.0`) · OR (`userQuota429Count1h >= 2 && userQuota429Pct1h >= 2.0`).
  - `ok`: otherwise.
- **`shared_guardrail` (shared-slot / LSP pools):** Let `maxProx = max(dims.qps.proximity, dims.input_tps.proximity, dims.output_tps.proximity)`.
  - `danger`: `guardrail.wouldTrigger === true` · OR `circuitOpenUntilMs > nowMs` · OR (`mineRequests15m >= 5 && userThrottlePct15m >= 10.0`).
  - `warn`: `maxProx >= 0.80` · OR (`guardrail.endpointOverloaded && mineRequests15m > 0`) *(idle overloaded pools with `0` user requests stay out of the topbar pill and display `Pool errors (0% yours)` on the Slots tab)* · OR (`mineRequests15m >= 5 && userThrottlePct15m >= 2.0`).
  - `ok`: otherwise.
- **`rate_ceiling`:**
  - `danger`: `circuitOpenUntilMs > nowMs` · OR (`mineRequests15m >= 5 && userThrottlePct15m >= 10.0 && user429Count15m >= 3`).
  - `warn`: `utilizationPct15m >= 80.0` · OR (`mineRequests15m >= 5 && userThrottlePct15m >= 2.0 && user429Count15m >= 2`).
  - `ok`: otherwise.
- **Anti-flicker hysteresis:** Clearing `danger -> warn` requires `remainingPct >= 12.0` (or `maxProx < 0.95` and `!wouldTrigger`); clearing `warn -> ok` requires `remainingPct >= 28.0` and `(projectedAtResetPct == null || projectedAtResetPct >= 10.0)` (or `maxProx < 0.75`), or crossing `reset_time_ms`.

**Step 4 — Topbar rollup & hover popover:**

- Deterministic rollup across eligible buckets `E`: `'danger'` if `∃b ∈ E: b.severity === 'danger'`; else `'warn'` if `∃b ∈ E: b.severity === 'warn'`; else `'stale'` if `E.length > 0 && ((∀b ∈ E: b.severity === 'stale') || (∃b ∈ E: b.severity === 'stale' && (b.isDefaultOrFallback || b.activeAgentsCount > 0)))`; else `'ok'`.
- Top-right icon-only status format (zero visible text label): `ok` → quiet muted gauge icon (zero overlay); `stale` → gauge icon + `◌` (`neutral` ring); `warn` → `warn`-toned gauge icon + CVD-safe `▲` marker; `danger` → `danger`-toned gauge icon + CVD-safe `●` marker. Always sets complete dynamic `aria-label` and `<imp-tooltip>` (e.g. `Quota · danger, 7% left` or `Quota · warning, 18% left`), and clicking the icon opens `?view=quota`.
- Hover / `ArrowDown` `<imp-popover>` (`max-width: 340 px`): lists up to `5` non-`ok` pools sorted by `(severity desc, etaHrs asc, remainingPct asc)` showing pool title, compact `<imp-meter>`, exact reason (`7% left · ~42m at 10%/h · resets 3h 10m` or `Slot 3 · 0.91× input tok/s cap`), active agent count, sample age (`Updated 2m ago` or `Stale · 26m ago`), and a `Refresh now` footer action when stale. Clicking any row opens `?view=quota&tab=<models|slots>&focus=<bucket_key>`.

### 4.4 `models.quota` Page (`plugins/models/ui/quota.{ts,css}`)

1. **Page header (single row, zero clutter):** `<imp-tabs variant="underline">` with two tabs — **`Models`** (`param.tab = 'models'`) and **`Slots & Pools`** (`param.tab = 'slots'`) — plus trailing time-window buttons (`1h`, `6h`, `24h`, `7d` bound to `param.window`), live freshness caption (`Updated 1m ago` or amber `Stale · 19m ago`), and icon `Refresh` `<imp-button>` (dispatches `models.refresh`, `door: 'two-way'`, non-blocking inline loading state).
2. **`Models` tab (catalog, routing & per-model usage):**
   - **3-tile `<imp-kpi>` strip:** (a) *Active Default & Routing* (effective default model, configured fallback count, healthy/cooldown status); (b) *Window Usage* (total requests, total tokens with uncached/cached/output/thought breakdown, cache-hit %, or honest `0 reqs` with `"No completions recorded in 24h"` — never fake failure); (c) *Tightest Active Pool* (worst active pool headroom + reset countdown, or `All clear` / `Unmetered` / `Stale`).
   - **Burn & usage `<imp-plot>` (`height: 200 px`):** Layered `line`/`area` over `param.window` with compact metric `<imp-select>` (`Tokens/min`, `Requests/min`, `Quota remaining %`, `429 rate %`, `Cache hit %`, `p95 latency`) and group `<imp-select>` (`Model`, `Pool`, `Agent`, `Token type`). Linked brush filters the table below; `t` toggles accessible table view; zero-data state renders a calm 1-line `<imp-state-card state="empty">` (never an indefinite `"Loading..."` label).
   - **Filterable virtualized `<imp-table>`:** Instant `<imp-input>` filter (`param.q`, supports free text and `status:issues`, `regime:windowed_pool`, `provider:<id>`, `agent:<id>`) + `Configured` toggle (default on when configured models exist, `All (N)` one click away). Columns (`tabular-nums` right-aligned numerics, honest `—` nulls): `Model` (display name, default/fallback/virtual badge), `Status` (`<imp-dot>` + `live` / `cooldown 4m` / `unavailable`), `Pool` (bucket/slot display name + sharing scope), `Headroom` (inline `<imp-meter>` + `%` or `prox` or `— (unmetered)`), `Burn · Reset` (`-3.8%/h · 4h 12m`, ticking every `30 s`), `Usage` (window reqs + SI tokens + cache %), `429 %` (`—` when untracked), `Agents` (active count; click opens `?view=agents&q=<model>`). Row click opens `<imp-drawer placement="end">` with endpoints, aliases, context/output limits, cost weights, virtual fallback chain, probe/error detail, and `[Set as Default]` (`two-way` sparse write to `models.default`).
3. **`Slots & Pools` tab (shared-slot / LSP headroom, reset countdowns & burn curves):**
   - Filter bar (`<imp-input>` bound to `param.q` + `Active only` toggle defaulting to `true`, with `Show idle/unused (N)` toggle so all discovered buckets remain inspectable without clutter).
   - **Shared-Slot / LSP Pools section (`regime === 'shared_guardrail'` or `poolKind === 'slot'`):**
     - Virtualized comparison `<imp-table>` across all slots: `Slot / Pool`, `Verdict` (`Normal` | `Approaching` | `Pool errors` | `Throttled`), `QPS`, `Input tok/s`, `Output tok/s` (each cell renders inline `<imp-meter>` of `mine / effectiveCeiling` + `tabular-nums` value and `floor` tag when protected by minimum floor), `Your Share` (vs fair-share %), `Cache Hit`, `429 %`, `Agents`, `Freshness`.
     - Focused-slot `<imp-plot>` (`height: 220 px`, synced with `param.focus`): plots user rate (`line` + soft `area`), fair-share reference (`ruleY`/dashed `line`), effective guardrail ceiling (`line`), and pool-overload spans (subtle `--imp-warn` translucent `rect` band) across `1h / 6h / 24h / 7d`, with dimension switcher (`QPS` | `Input tok/s` | `Output tok/s`), hover readout explaining exact numerator/denominator (`"18.4k / 24.0k tok/s (0.77× cap)"`), and optional provenance links when supplied in `sourceLinks`.
   - **Windowed & Rate-Ceiling Quota Pools section (`regime ∈ {'windowed_pool', 'rate_ceiling'}`):**
     - Multi-pool headroom `<imp-plot>` (`0..100%` Y-axis): solid historical `remaining_pct` curves from `quota_samples`, horizontal `25%` (`warn`) and `10%` (`danger`) `ruleY` guides, dashed linear burn projection to each focused pool's `reset_time_ms` vertical `ruleX`, and zero-clutter direct end-labels.
     - Virtualized `<imp-table>`: `Pool`, `Scope` (`Isolated` | `Shared`), `Window` (`4h`, `5h`, `20h`, `24h`, `7d`, `1m`), `Headroom` (`<imp-meter>` with pace tick + `%` + remaining/capacity units when known), `Burn (1h)` (`%/h` + projected ETA or `Steady`), `Resets In` (live countdown + exact local timestamp tooltip), `429 (1h)`, `Agents`, `Models` (member count, click filters `Models` tab), `Updated`.

---

## 5. `plugins/swarm` v0 (Single Omni-Chat Over Store Graph + Agents & Animated Cat Pet)

### 5.1 Plugin UI Topology

```text
plugins/swarm/ui/
├── feed.{ts,css}                     # swarm.feed       — single chronological Omni-Chat stream (time view over Store graph)
├── thread.{ts,css}                   # swarm.thread     — optional collapsible reply thread on a message (split / drawer / stack)
├── message_body.ts                   # shared markdown + <imp-frame> + resolved aux:// chip + graph cross-link + compact audit row
├── agents_pet.{ts,css}               # swarm.agents_pet — 4-mood top-right icon-only animated cat pet glyph + tooltip/popover
└── agents.{ts,css}                   # swarm.agents     — live agent projection view + status filters + click-to-jump into Omni-Chat
```

### 5.2 Shared Store Graph Model — One State Graph, Multiple Projection Views (No Channels in MVP)

1. **No channel list or channel containers in MVP:** `plugins/swarm/ui/` deliberately omits `swarm.channels`, channel sidebars, mobile channel drawers, and `#channel` switchers in v0 so messages are never hidden across fragmented channels or buried inside per-task mini-chats.
2. **Messages as first-class Store graph nodes with typed edges:**
   - Every human and agent message persists as a `message` node in the shared Store graph (`tags` for lightweight filtering/metadata only — never container silos) connected by typed Store `Edge`s: `reply_to` (optional reply thread anchored on a root message node), `mentions` (addressed agent/role nodes), `produces` / `cites` (knowledge, blob, and artifact nodes), and `about` (linked agent runs, quota incidents, and future work/plan nodes).
   - **Time view (`swarm.feed` — Omni-Chat):** Projects the single chronological root-message stream so every conversation is always findable in one place, with instant optional filtering via `param.q` (text, `@agent`, tag, or linked entity ID) and a single global per-principal `last_read_seq` cursor (`swarm.feed.mark_read`, `two-way` with `Undo` toast).
   - **Structure/status projection views (`models.quota`, `swarm.agents`, and post-MVP `Work/Plan`):** Query the exact same Store graph and cross-link directly back to originating messages or reply threads (`?view=chat&focus=<msgId>` or `?view=chat&thread=<rootId>`) without duplicating state or requiring any schema migration when post-MVP views land.

### 5.3 `swarm.feed` — Virtualized Single Omni-Chat Stream

1. **Calm reading plane:** Zero redundant inner header bar (the passive `36 px` `workbench.topbar` displays `Chat` — or active `/find` filter chip with `×` clear — plus a quiet icon-only `Mark read` action only when unread `> 0`).
2. **Virtualized body (`<imp-feed>` over `<imp-scroll pin="bottom" pull-to-refresh>`):**
   - Renders only visible rows + `6`-row overscan via Fenwick variable-height `core/virtual.ts` (`<= 4 ms` frame at `50,000` messages; `0 px` scroll jump when prepending older pages on top threshold or receiving streaming deltas).
   - **Author grouping & calm typography:** Consecutive messages from the same author within `5 min` (without an intervening date/unread divider or reply thread) merge under one header (`<imp-avatar>`, author name, quiet `agent` badge only for non-human principals when ambiguous, relative timestamp with full local timestamp `<imp-tooltip>`). System audit events collapse to a compact 1-line muted row (expandable on click when consecutive audit events cluster) so human and agent prose stays dominant.
   - **Rich content:**
     - `<imp-markdown>`: sanitized streaming GFM (headings, lists, tables, blockquotes, fenced code blocks with off-thread syntax highlight and 1-tap copy, `isSafeUrl` links, interactive `@agent` and linked-node pills).
     - Inline HTML & interactive widgets (`<html-inline>` and `<html-widget>`): mounted inside `<imp-frame autoResize minHeight=48 maxHeight=720 capabilities={ capabilities: [], tainted: true }>` — opaque origin, per-request 128-bit CSP nonce, `default-src 'none'`, live `host.theme` CSS variable injection (both `--imp-*` and legacy dashboard variable aliases mapped onto `--imp-*` so existing agent status cards and tables render legibly in light and dark themes), clamped resize with oscillation guard, and keyboard escape-hatch bubbling.
     - **Human-readable `aux://` & `artifact://` chips:** Resolves referenced Store knowledge/artifact nodes (via `produces`/`cites` edges or URI) to render a clean `<imp-button variant="soft" size="xs">` with kind `<imp-icon>` + human `title` (e.g. `[📄 Baseline Audit Report]`, falling back to humanized slug without raw `aux://` prefix when unindexed), hover `<imp-popover>` showing 1-line summary + author + version, and click opening a clean read-only `<imp-dialog>` viewer (rendering Markdown, `plot-json` via `<imp-plot>`, sandboxed HTML via `<imp-frame>`, or image/text blob).
     - Media attachments: content-addressed `/api/blobs/<sha256>` images with intrinsic aspect-ratio reservation (`0` CLS) and click-to-zoom `<imp-dialog>`.
   - **Optional reply thread affordance:** Root messages with `replyCount > 0` (inbound `reply_to` edges) display a compact reply bar (up to 3 mini `<imp-avatar>`s + `N replies` + relative last-reply time); every message exposes an icon-only `Reply` action (`aria-label="Reply in thread"`) on hover, keyboard focus, and mobile tap/menu (zero hover-only trap). Activating opens `swarm.thread` (`param.thread = msg.id`).
   - **Optimistic rows & smart tail-pin:** Unacked `state.pending` sends for `omni` render at the tail at `0.82` opacity (`Queued` badge if offline, `Failed · Retry · Restore` on rejection) and reconcile in place with `0` shift when the echoed `clientOpId` arrives. Upward scroll `> 12 px` unpins tail-follow and freezes the viewport; incoming messages increment a floating `↓ N new` `<imp-button>` (`12 px` above bottom) that smooth-scrolls to bottom and re-engages `pin="bottom"`. The `New messages` divider freezes at the entry read watermark so new arrivals don't erase the user's reading place.

### 5.4 `swarm.thread` — Optional Collapsible Reply Thread Pane

- Mounts only when `param.thread !== ''` (2nd split column on `>= 1120 px`, end `<imp-drawer>` on `768..1119 px`, pushed `<imp-nav-stack>` view on `< 768 px`).
- Header (`36 px`): `Thread` caption and icon-only `×` close `<imp-button>` (`aria-label="Close thread"`, tooltip `Close thread · Esc`, dispatches `swarm.thread.close`).
- Body: root message followed by a labeled `N replies` divider and chronologically virtualized `reply_to` messages via the identical `message_body.ts` + `<imp-feed>` stack (including optimistic replies and smart tail-pin).
- Focus & close contract: opening a thread sets `workbench.omnibox` to `Thread #<shortId> ×` (focusing `omnibox` when opened via `Reply`; keeping focus in thread when opened via `N replies`) and enables bottom-left `←` Back. `swarm.thread.close` (`Escape`, `×`, or `←` Back) clears `param.thread = ''`, preserves any unsent thread draft, reverts omnibox target to `omni`, and restores keyboard focus to the originating root message in `swarm.feed`. If `param.thread` references a missing/deleted message, renders `<imp-state-card state="empty">` with `[Back to Chat]`.

### 5.5 `swarm.agents_pet` — Top-Right Icon-Only Animated Cat Pet Glyph

Upgrades `ui/widgets/pet/` into `plugins/swarm/ui/agents_pet.{ts,css}`, rendering an icon-only animated cat pet glyph (with dynamic `aria-label` + `<imp-tooltip>`, optional hover/`ArrowDown` `<imp-popover>`, and click opening `?view=agents`) in the passive top-right `agents` slot (zero visible text/count clutter next to the icon; static pose under `prefers-reduced-motion: reduce`). Zero `localStorage` (uses `state.local.persisted('swarm.pet.quiet', false)`), zero `window.*` globals, and pure `--imp-*` token fills.

**Step 1 — Deterministic per-agent state classification (`classifyAgent(agent, nowMs)`):**

1. `error`: `status ∈ {'error', 'failed', 'crashed', 'dead'}` or non-empty `last_error`.
2. `throttled`: `status ∈ {'throttled', 'rate_limited', 'cooldown', 'backoff'}` or `cooldown_until > nowMs` or (`!offline && recent_429_count > 0`).
3. `blocked`: `waiting_on_human === true` or `status === 'needs_decision'`.
4. `offline`: `offline === true` or `status ∈ {'offline', 'stopped'}` (governed by `actor_liveness.ttl_ms`, default `300 s`).
5. `stale`: `stale === true` or `status === 'stale'` (past `ui.stale_after_secs`, before offline TTL).
6. `working`: `status === 'working'` or `active_turn === true` or non-empty `working_on` / `active_form`.
7. `idle`: online and waiting cleanly for work.

*(Proactive low-quota bucket advisories for otherwise healthy agents are intentionally owned by the adjacent `Quota` pill rather than inflating `agents_pet` into `attention`, preventing duplicate warnings for a single low bucket.)*

**Step 2 — Four-mood fleet rollup (`attention > working > calm > sleeping`):**

| Mood | Sub-Tone | Entry Condition | Topbar Visual (`Agents` Slot) | Companion Sprite (`18×18` SVG) & Motion (`0 ms` when reduced-motion or `quiet`) |
|---|---|---|---|---|
| `attention` | `danger` | `error + throttled > 0` | `Agents [🐾 !N]` (`N = error + throttled`, `--imp-danger`) | Perked ears, wide eyes (`r=2.2`), raised danger spark; 2-cycle alert bounce on entry then still (never continuous distraction) |
| `attention` | `warn` | `danger == 0 && (blocked + stale > 0)` | `Agents [🐾 N]` (`N = blocked + stale`, `--imp-warn`) | Asymmetric tilted ear, attentive eyes, amber spark; single soft settle pulse on entry |
| `working` | `ok` | `attention == 0 && working > 0` | `Agents [🐾 W]` (`W = working`, `--imp-ok`, `tabular-nums`) | Upright ears, bright eyes, active antenna spark; gentle `1 px` GPU `translateY` cadence (`1.8 s`, GPU-composited) |
| `calm` | `neutral` | `attention == 0 && working == 0 && idle > 0` | `Agents [🐾 I]` (`I = idle`, `--imp-fg-muted`) | Relaxed ears, soft eyes with occasional `140 ms` blink every `6 s`, calm neutral/ok tint |
| `sleeping` | `neutral` | `total == 0 \|\| offline == total` | `Agents [🐾]` (count omitted — clean zero-noise rest) | Drooped cozy ears, crescent `◡ ◡` sleeping eyes, dimmed spark, static calm pose |

- **Transition hysteresis:** `working -> calm` holds for `1,500 ms` after the last agent completes a turn so rapid back-to-back tool/turn boundaries do not flicker the pet between `working` and `calm`. `attention` enters immediately (`0 ms`) and clears immediately once all attention agents recover or go offline.
- **Hover / `ArrowDown` `<imp-popover>` (`<= 300 px`):** Displays `28×28` companion sprite (clicking the sprite triggers a playful `pat()` ear-wiggle + tiny spark, pure local delight), 1-line headline (`"6 working · 2 idle"` or `"1 agent throttled · 5 working"`), up to `4` priority rows (`error → throttled → blocked → stale → working`) with `@id`, status, active detail, and click-to-jump straight to that agent's active thread (or detail on `Agents`), plus a tiny `Quiet motion` toggle icon.

### 5.6 `swarm.agents` — Live Agents Roster Page

- **Header:** Status filter `<imp-button>` pills (`All N`, `Attention A`, `Working W`, `Idle I`, `Offline O` bound to `param.status`; default `all`, sorted `error → throttled → blocked → stale → working → idle → offline`) + trailing `<imp-input>` filter (`param.q`: matches `@id`, role, model, host, channel, active task/step).
- **Virtualized `<imp-table>`:**
  - `Agent`: `<imp-avatar>` + `@id` + quiet role `<imp-badge>` (`lead`, `worker`, `reviewer`, etc.)
  - `State`: `<imp-dot>` + normalized status label + concise reason when in `attention` (`429 cooldown · 1m 40s`, `Stale · 4m`, error snippet)
  - `Model`: effective model slug + subtle pool risk dot when its `bucket_key` is in `warn`/`danger` (click model opens `?view=quota&tab=models&q=<model>`)
  - `Current Work`: single-line `active_form` / summary + linked `#thread` badge (honest `—` when idle)
  - `Last Seen`: live relative timestamp (`tabular-nums`, full local timestamp on hover)
  - `Actions`: `@` button (focuses `workbench.omnibox` with `@<id> ` ready to send) and `Inspect` button (opens `<imp-drawer placement="end">` with full profile, specialty tags, recent activity, `two-way` model override selector, and `one-way` `Stop agent` gated by `<imp-confirm-gate>`).
- **Click-to-jump (graph projection → Omni-Chat):** Clicking an agent row linked to a message or reply thread via Store graph edges navigates directly to `?view=chat&thread=<tid>` (or `?view=chat&focus=<msgId>`, updating omnibox target and enabling bottom-left `←` Back automatically); clicking an idle/offline agent without a linked message opens its detail `<imp-drawer>`. When zero agents exist in the Store, renders `<imp-state-card state="empty">` explaining how agents appear when spawned or connected.

---

## 6. Post-UI-Core Build Sequence, Parity Gate & Deferred Plugins

### 6.1 Entry Gate & Vertical Slices (`W0–W5`)

**Hard entry gate for `W2–W5`:** `ui/{theme, core, components}` core is merged and passing its quantitative gates (`<= 30 KiB` gz critical boot, `<= 50 ms` warm `F5` with `CLS = 0.00`, `<= 16.6 ms` p95 frame time, 100% WCAG/APCA/CVD token matrix across all 3 shipped themes light & dark plus `contrast: more`, zero third-party deps, zero `: any`, and all 22 §1.5 components at `drivable` maturity with green `IMP_REQUIRE_CDP=1` tests). Headless Rust prep slices `W0` and `W1` carry zero frontend coupling and may land as soon as `ui/` core enters final stabilization.

| Slice | Scope (Single-Concern, Independently Shippable) | Verification Gate |
|---|---|---|
| **`W0`** | **Model Provider Consolidation:** Fold `plugins/gemini` into `plugins/models/src/gemini/` (`[[groups]]`: `models`, `gemini`, `quota_guard`); delete `plugins/gemini/`; formalize `QuotaBucketMeta` (`poolKind`, `staleAfterMs`, `guardrail`, `errors429Tracked`) in `plugins/models/src/quota.rs` and `plugins/telemetry`; consolidate downstream provider adapters onto the single normalized Store contract. | `doctor.sh --strict`, `models` + `quota` + `telemetry` unit/RPC contract tests (incl. `[plugins.gemini].enabled = false` & `[plugins.quota_guard].enabled = false`), `pre_push_audit.sh` |
| **`W1`** | **Rolled-Up Settings & Sparse `toml_edit` Backend:** Add `host::config::patch_user_config_toml()` (`toml_edit::DocumentMut` comment/format/unknown-key preservation, sparse default omission/pruning, `baseHash` CAS, atomic `0600` write, zero mutation of `state_dir()/*.default.toml`); export `[config_schema]` from core + all built-in plugins & `[[groups]]`; serve `GET/PATCH /api/settings` with 6-layer `build_config_provenance`, opaque `secretState`, `pendingRestartKeys`, and live `config/reload` fan-out. | Property & golden TOML preservation tests, schema-default parity test across all plugins, secret-redaction + `409` CAS + `env`/`cli` lock + tainted-caller `403` + live hot-reload integration tests |
| **`W2`** | **`plugins/workbench` Shell, Passive Topbar, Active Bottom Bar, Omnibox, Feedback & Settings UI:** Create `plugins/workbench` (`Workbench`); mount side-by-side at `/?layout=mvp` (legacy `/` untouched); ship `default.layout.json`, passive top-right `workbench.topbar` (`quota` + `agents` icon-only slots), active icon-only `workbench.bottombar` (`←` Back [disabled/muted at root, `0 px` shift] · Chat [`message-circle`] \| `workbench.omnibox` \| Feedback [`message-square-warning` `!`] · Settings [`settings` gear], plus mobile `repeat(4, 1fr)` `>= 44 px` slots + `env(safe-area-inset-bottom)` hiding on virtual keyboard), `workbench.feedback` (silent secret-masked capture + lazy `<imp-canvas-annotator>` + `plugins/feedback` submit), `workbench.settings`, and exact 2-shortcut default keymap (`Mod+Shift+f`, `Mod+Shift+p`). | Unit tests (Omni/Thread target matrix, draft isolation, keymap = exact 2 defaults + user chord extension) + `IMP_REQUIRE_CDP=1` Chrome CDP covering icon-only chrome, `0 px` Back shift, mobile `repeat(4, 1fr)` + keyboard hide, omnibox, feedback round-trip, sparse settings save/reset/undo, and offline queue |
| **`W3`** | **`plugins/models/ui/` (Icon-Only `quota_pill` + `Quota` Projection View):** Ship pure `evaluateQuotaRisk()` + passive top-right icon-only `models.quota_pill` (`aria-label` + tooltip + hover popover, click opens `Quota`) and `models.quota` (`Models` + `Slots & Pools` tabs over `<imp-kpi>`, `<imp-meter>`, `<imp-plot>`, `<imp-table>`, `<imp-drawer>`, `Set as Default`). | Exhaustive unit suite (unmetered/unused/disabled exclusion, 10%/25%/burn/guardrail/429 thresholds, hysteresis, stale + post-reset handling) + `IMP_REQUIRE_CDP=1` CDP across healthy, warn, danger, stale, and empty datasets |
| **`W4`** | **`plugins/swarm/ui/` v0 (`feed`, `thread`, `agents_pet`, `agents` — Single Omni-Chat, `0` Channels):** Ship Fenwick-virtualized single Omni-Chat `swarm.feed` over shared Store graph nodes/edges (`<imp-markdown>`, `<imp-frame>`, resolved `aux://` chips + reader dialog, smart tail-pin, frozen unread divider, optimistic send), optional collapsible `swarm.thread` (`Esc`/`←` close + focus restore), 4-mood top-right animated cat pet `swarm.agents_pet` (`aria-label` + tooltip, click opens `Agents`), and `swarm.agents` projection view cross-linking into Omni-Chat. | Unit suite (Store graph edge projection, 4-mood cat pet classifier + hysteresis, unread/mention state) + `IMP_REQUIRE_CDP=1` CDP (50k-msg virtual scroll, desktop/compact/mobile/VK thread reflow, `<imp-frame>` CSP/theme/key-bubble, `aux://` chips, offline send + dedup) |
| **`W5`** *(Complete — `W5a` + `W5b`)* | **Side-by-Side Parity Gate, Default Flip & Legacy Cutover:** `W5a` promoted `plugins/workbench/ui/layouts/default.layout.json` to `/` default; `W5b` deleted superseded legacy `ui/widgets/`, `ui/sdk/`, `ui/tmux/`, `ui/src/tmux_ui/`, `ui/layouts/*.tmux`, `ui/presets/`, `ui/assets/`, `ui/components/{legacy_*,feedback_fab,feedback_modal}.ts`, `ui/core/{workspace,view_spec,store_client,sse_mux,selection_bus}*`, `compat.css`, dead `plugins/*/assets/`, and dead `ui/src/{api_windows,command_palette_widget,models_widget}.rs`, enforcing retired paths in `doctor.sh --strict`. | Full `IMP_REQUIRE_CDP=1` sweep, `build_frontend.sh --check`, `doctor.sh --strict`, `pre_push_audit.sh`, and standalone domain-free `ui/` embed smoke test |

### 6.2 Mandatory Parity & Edge-Case Acceptance Oracles (Before `W5` Default Flip)

| # | Must-Handle Invariant | Deterministic Test Oracle |
|---:|---|---|
| 1 | **Icon-only eyes-top/hands-bottom chrome, mobile `repeat(4, 1fr)` & direct manipulation** | CDP asserts `<= 2` passive icon-only status controls in top-right (`quota`, `agents` cat pet, each with non-empty `aria-label` + tooltip, `0` visible label text), exact `4` icon-only controls in `pane-bottombar` (`←` Back [disabled at root, `0 px` icon shift on enable/disable], Chat [`message-circle`], Feedback [`message-square-warning` `!`], Settings [`settings` gear]), `repeat(4, 1fr)` equal-width `>= 44×44 px` mobile slots below Omnibox with `env(safe-area-inset-bottom)` (hidden/`inert` when `--imp-inset-kb > 0`), `0` channel sidebars/drawers, `0` visible per-pane titlebars at rest, `0 px` thread pane width when `param.thread === ''`, `<= 1 px` horizontal overflow at `1440`, `1280`, `1024`, `768`, `390`, and `320 px` across light & dark themes, plus working hairline resize, drag-collapse + `8 px` edge-peek, and `chrome="quiet"` grab-to-split/swap/float + `/undo` & `/layout reset` with `0` draft/scroll loss. |
| 2 | **Strict 2-shortcut default keymap** | Unit + CDP assert `key.activeBindings('builtin')` equals `{ 'Mod+Shift+f', 'Mod+Shift+p' }` only; pressing `Mod+,`, `Mod+k`, `Mod+[`, `Mod+]`, `Mod+Shift+a`, `Mod+Shift+r`, `?`, `/`, `g c`, `Space` outside inputs triggers `0` workbench commands; adding a custom chord in `[ui.shortcuts].bindings` activates live via `config.updated`. |
| 3 | **Omnibox target & draft determinism** | Unit + CDP walk Omni-Chat (type `"A"`) → open reply on `msg-42` (type `"B"`) → switch `Chat → Quota → Agents → Settings` (assert chip `Thread #42 ×` and value `"B"`) → press `×` (assert `omni` target, value `"A"`, append `"+"`) → return `Chat` & press `Esc`/`←` on thread (assert `omni`, value `"A+"`) → reopen `msg-42` (assert `"B"`) → reload `F5` (assert `"B"` restored in `<= 50 ms`) → kill server, send 2 messages, restart server (assert exact 2 committed in order, `0` duplicates). |
| 4 | **Sparse user `config.toml` safety** | Integration + CDP start with commented `config.toml` containing unknown 3P section + secret `api_key = "sk-test-..."` + `--ui-port 7799` CLI flag: (a) edit `ui.theme = "warm-paper"` → diff shows ONLY `[ui]\ntheme = "warm-paper"` added, all comments & secret byte-identical; (b) `Reset` `ui.theme` → original file restored byte-for-byte; (c) set `swarm.count` to its default `3` → `0` diff; (d) `ui.port` shows `7799` locked `Set by --ui-port`, `PATCH` rejected `409`; (e) edit hot field → live `config/reload` with `0` restart; edit restart field → `Restart required` badge/banner clears on revert; (f) concurrent external edit triggers `409 E_CONFIG_CHANGED`; (g) `sk-test` appears `0` times in HTTP JSON, DOM, `ui.inspect()` WebMCP output, and captured Feedback PNG/context. |
| 5 | **Quota danger signal-to-noise** | Unit + CDP verify: (a) `no_limit`, `unknown`, disabled-provider, `hidden`, and zero-agent/zero-usage/unconfigured `0%` buckets render a calm neutral icon with `0` alert overlay; (b) active `22%` pool or steep burn projecting `< 5%` at reset renders icon-only `warn` `▲` + `aria-label`/tooltip; (c) active `8%` pool, active `429` circuit-open, or tripped shared-slot guardrail renders icon-only `danger` `●` + `aria-label`/tooltip; (d) idle overloaded shared slot (`0` user reqs) keeps top-right quiet; (e) sample older than `staleAfterMs` renders `stale` `◌` (and post-reset stale `3%` does NOT show false red); (f) hysteresis prevents oscillation across `9.5% ↔ 10.5%`; (g) clicking the icon opens `view=quota`. |
| 6 | **Single Omni-Chat graph projection, resilience & modular disable** | CDP verifies: (a) `0` channels rendered in MVP and messages with `reply_to`/`mentions`/`about`/`cites` Store graph edges appear in chronological Omni-Chat and cross-link cleanly from `Agents` (with `←` Back returning to `Agents`); (b) `aux://` renders resolved human title chip and opens reader dialog; (c) `<html-inline>`/`<html-widget>` renders themed in opaque `<imp-frame>` and bubbles `Mod+Shift+p`/`Mod+Shift+f`/`Escape`; (d) booting with `models`, `swarm`, or `feedback` individually disabled yields `0` console errors, `0` HTTP `>= 400`, and clean slot handling; (e) `doctor.sh --strict` and `pre_push_audit.sh` exit `0` with `0` internal symbols and `0` cross-plugin imports. |

### 6.3 Deferred Post-MVP Plugin Bring-Back Order

After `W5` flips the default layout, remaining surfaces return incrementally as self-contained plugin projection views over the same shared Store graph (reusing `ui/{theme, core, components}` without touching `ui/core/` and without trapping messages in separate mini-chat silos — each opens via `/` in `workbench.omnibox`, saved user layouts under `~/.config/impromptu/ui/layouts/*.layout.json`, or explicit bottom-bar space additions):

1. **Unified Work/Plan Projection & Structured Inbox (`plugins/swarm/ui/{work,board,inbox}`):** Single nested outline/board/inbox projection over shared Store graph nodes linked to Omni-Chat messages (avoiding disconnected multi-tracker sprawl; optional saved topic/channel filters layer cleanly as graph-edge queries rather than message containers).
2. **Knowledge Presentation Pane & Collaborative Docs (`plugins/knowledge/ui/{aux,docs}`):** Upgrades v0's lightweight `aux://` reader `<imp-dialog>` into a full versioned presentation split/drawer (revision diff, multi-plot reports, datasets) plus block-based collaborative pages and inline databases.
3. **Feedback Triage & Friction Observatory (`plugins/feedback/ui/triage`, `plugins/telemetry/ui/friction`):** In-app triage queue for submitted feedback items (v0 already handles capture, submission, and `feedback_flywheel` P0 promotion) and automated friction/error cluster rollups.
4. **Conversation Branches, Live Trajectory & Tape (`plugins/turn/ui/{branches,trajectory}`, `plugins/tape/ui/timeline`):** Fork-tree navigation, streaming reasoning/tool-call trace inspector (`<imp-reasoning>`, `<imp-tool-card>`, `<imp-diff-view>`), and deterministic tape replay.
5. **Store Explorer, Skills Manager & Workbench Studio (`plugins/store/ui/explorer`, `plugins/skills/ui/manager`, `plugins/workbench/ui/{inspector,gallery,studio}`):** Tag/edge/table browser, skill toggle & `SKILL.md` viewer, live plugin/hook/WebMCP/outbox DAG inspector (`<imp-graph>`), `*scratch*` dry-run console, 122-component visual matrix, interactive theme/keymap studio, and optional `vim`/`tmux`/`emacs` chord presets.
