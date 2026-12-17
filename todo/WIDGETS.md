# Impromptu Widgets & Interactive UI

Product Bar, Impromptu Widgets design & trust takeaways, and human-gated UI /
interactive UX roadmap items.

--------------------------------------------------------------------------------

## Product Bar (Revealed Preferences)

Every user-facing surface across `imp/` and `ui/` is held to three
non-negotiable product standards:

1.  **Fast**: Everything must be fast — low-latency responses, instant local/UI
    feedback, sub-second reloads, and zero sluggish paths.
2.  **Favorite UI Feature & Polish (must include `pet UI`)**: Looks great
    everywhere with crisp visual craft (typography, spacing, cohesive themes,
    smooth transitions) and signature, genuinely delightful UI interactions —
    with **`pet UI`** (`ui/widgets/pet/`) shipped as a flagship favorite UI
    feature.
3.  **Intuitive & Unambiguous Feedback**: Zero hunting for controls and zero
    wondering how an action works or whether it succeeded — clear affordances,
    predictable navigation, and immediate, unmistakable state confirmation.

--------------------------------------------------------------------------------

## Impromptu Widgets: Architecture, UX & Trust Loop

Concrete design lessons for Impromptu's declarative widgets
(`ui/core/view_spec.ts`, `ui/src/surface_verify.rs`, `ui/src/ui_construct.rs`,
`@imp/doors`, and `/widget_frame` in `ui/src/sse.rs`):

### Core Design Choices

1.  **Keep `ViewSpec` as the canonical portable widget IR**:
    -   Constrained declarative JSON verified by `ui/src/surface_verify.rs`
        (zero `eval` / `innerHTML`) keeps LLM-generated widgets visually
        consistent and enables future 1:1 native rendering on mobile widget
        runtimes (e.g., iOS `WidgetKit` / SwiftUI or Android Glance) where
        embedded web views are disallowed.
    -   Reserve Tier-3 `/widget_frame` sandboxed iframes (per-request nonce
        CSP + `IMP_WIDGET` `postMessage` bridge) for genuinely custom
        interactive tool UIs (aligned with MCP Apps `ui://` embeds).
2.  **Store-canonical widget state (avoid device-local state loss)**:
    -   Never store counters, checklists, or streak inputs only in volatile
        client/widget storage where sign-out, account switches, or permission
        edits wipe user data. Keep `Store` canonical; any client/OS widget cache
        stays a read-through snapshot + offline optimistic queue.
3.  **Zero-token default refresh + lifecycle-bound background tasks**:
    -   Refresh `ViewSpec` widgets via deterministic `StoreReadFilter` /
        `/api/events` SSE updates (`0` LLM tokens) by default.
    -   Gate optional agent/`plugins/cron/` refreshes behind explicit per-widget
        token/run budgets and **auto-reap `cron` jobs** when a widget or window
        is deleted so orphaned background tasks never burn quota silently.
4.  **1-source-per-widget discipline & clear promotion ladder**:
    -   Cap direct widget bindings to a single readable source (requiring an
        explicit scheduled aggregator for multi-source fan-in) so capability
        badges stay legible to humans.
    -   Make the progression unmistakable: *Ephemeral chat preview -> Verified
        `ViewSpec` artifact (`ui_construct` -> `widgets/<id>.view.json`) ->
        Pinned Widget / Saved Window (`POST /api/windows`)*.

### Three Concrete Widget Slices (Coordinated with [`TRUST.md`](TRUST.md))

-   **Slice 1 — Glanceable `ViewSpec` Micro-Atoms, Size Slots & Starter
    Gallery**:
    -   Extend the closed `ViewSpec` vocabulary (`ui/core/view_spec.ts`,
        `@imp/components`, `ui/src/surface_verify.rs`) with 4 tactile,
        glanceable micro-atoms: `countdown` (live target timer), `progress_grid`
        (dot-matrix / streak heatmap), `counter_tile` (split counter with
        built-in `↩` Undo), and `checklist` (inset interactive check rows).
    -   Add explicit responsive size-slot layouts (`sm` = 1 hero + action,
        `md` = 2-column split card, `lg` = dense detail) plus a starter template
        gallery alongside natural-language prompting
        (`"Tell Impromptu what to change"`).
-   **Slice 2 — Widget Trust Doors, Anti-Fatigue Updates & Footer Receipts**:
    -   Preview every new widget in a sandboxed card with a plain-English
        capability manifest (`Reads`, `Writes`, `Refresh cost`) and
        `[Allow & Pin]`.
    -   Auto-apply style/layout refinements silently (`Updated · [Undo]`) when
        verified permissions do not widen; surface an explicit
        `Update · Review permission` badge only when adding a source, site, or
        scheduled/LLM refresh.
    -   Wire tiered `@imp/doors` inside widgets: instant `TwoWay` taps with
        inline `↩` Undo, compact inline `Tap again to confirm` pills for
        side-effecting `OneWay-lite` actions, and full `<imp-confirm-gate>`
        preview sheets for external `OneWay` actions — plus a subtle footer
        `ProofReceipt` (`Updated Xm ago · Store sync (0 tokens) · ✓ verified`).
-   **Slice 3 — Catch Loudly, Self-Repair & Mobile Delivery Path**:
    -   Never render a blank frame or silently stale data on error: show
        last-known-good snapshot + crisp status banner + 1-tap
        `[Fix with Impromptu]` (seeding a targeted repair turn with
        `surface_verify` / `widget.error` / `widget.csp_violation` JSON) +
        `[Revert to previous version]`, logging friction events to widget
        reliability counters.
    -   Two-step mobile path atop existing PWA support
        (`apple-mobile-web-app-capable`, `/manifest.webmanifest`): *(a)* mobile
        PWA widget deck + OS Shortcuts deep-links (`?window=...`); *(b)* thin
        native `WidgetKit` + `AppIntents` / Android Glance shell rendering
        `ViewSpec` JSON natively with lock-screen privacy redaction.

--------------------------------------------------------------------------------

## UI & Interactive UX (`Deferred` / `Requires human thinking`)

*Human-gated and deferred for dedicated UI/UX design review — includes UI-first
workflows and interactive features requiring coordinated backend changes. All
items below are held to the **Product Bar** (**Fast**, **Favorite UI Feature &
Polish**, **Intuitive & Unambiguous Feedback**).*

-   **`[P0]` Untangling personal UI/harness workflows from released OSS
    components**: Cleanly separate personal day-to-day UI layouts, harness
    presets, and workflow defaults from the general-purpose open-source
    distribution.
-   **`[P0]` Editable mid-turn submit queue (`SubmitQueue`)**: Ref-counted
    queued prompt chips supporting `Unsubmit` (atomically popping a queued
    prompt and its attachments back into the editor) and `ForceSubmit`
    (`Ctrl+Enter` stream preemption, tool-boundary draining, and turn coalescing
    preserving thought-signature boundaries).
-   **`[P0]` Interactive `"prompt-user"` checkpoints & repo `trust.json`
    confirmation UX** *(Sources: OpenAI Codex `decision = "prompt-user"`; Pi
    `trust.json`; paired with [`TRUST.md`](TRUST.md))*: Non-bypassable human
    confirmation prompts for `OneWay` actions that session grants or reviewer
    sub-agents may never auto-approve, paired with interactive repo trust
    prompts (`trust.json`) separating declarative `AGENTS.md` guidance from
    executable project plugins, MCP servers, skills, and prompt overrides —
    deciding whether to keep `DoorClass::OneWay` minimal and enforce prompt
    locks purely in `host/` and `ui/` (zero `core/` change) or model an explicit
    `OneWayMode` *(backend `prefix_rule`, static capability audits, and sink
    permits live in [`TRUST.md`](TRUST.md))*.
-   **`[P1]` Closed-loop multimodal UI self-testing & deterministic UI replay**:
    In-loop inline `capture_screenshot` tool attachment for headless UI runs,
    deterministic `--record` / `--ui_trace` / `--snapshot_path` pixel regression
    replay, and zero-copy shared-memory (`memfd` / `SCM_RIGHTS`) sandboxed GUI
    remoting.
-   **`[P1]` Vibe-authored live dashboards paired with watchers & data sources
    (`ui/`, `plugins/cron/`)**: Let users spin up a custom, live-updating
    dashboard from natural language — e.g., tracking long-running multi-stage
    experiment or benchmark runs, build/test sweeps, or ongoing project metrics
    — together with the background watchers, pollers, or subscriptions that keep
    it fresh automatically, eliminating repeated status prompts and
    hand-maintained docs or tables (building on the `Store`-canonical,
    zero-token refresh, and 1-source-per-widget choices above, and complementing
    ongoing/one-off experiment design in [`EVALS.md`](EVALS.md) without
    duplicating it):
    -   *Co-authored declarative bundle*: Define how to author, preview, and
        version the UI view (`ViewSpec` via `ui_construct` or a Tier-3 sandboxed
        `/widget_frame` widget) alongside its backing data-source and
        watcher/aggregator spec as one portable bundle — covering schema
        evolution, diff/rollback, and explicit fan-in aggregators for
        multi-source dashboards so capability badges stay legible.
    -   *Data-source & freshness contracts*: Standardize pull and push bindings
        (`Store` / `/api/events` SSE subscriptions, file/log watchers,
        deterministic commands, and budgeted `plugins/cron/` pollers or `Source`
        listeners) with explicit cadence, coalescing/backpressure,
        last-known-good snapshots, visible staleness and error badges,
        last-updated timestamps, and source provenance (reusing `ProofReceipt`
        and Slice 3 error recovery).
    -   *Lifecycle & safety*: Set capability boundaries for sandboxed read-only
        vs. scoped watchers (manifest review and permission-widening gates
        paired with [`TRUST.md`](TRUST.md), plus per-watcher CPU, timeout, and
        token/run budgets), auto-sleep when unviewed, auto-GC/reaping when a
        dashboard or window is deleted, and persistence of bundle config and
        canonical `Store` state across reloads and restarts.
    -   *Workspace composability & cross-linking*: Mount live dashboards into
        existing workspace panes, `.tmux` layouts, and saved windows
        (`/api/windows`), wire shared selection/filtering via
        `ui/core/selection_bus/`, and deep-link rows, cells, and charts back to
        underlying artifacts, logs, runs, and threads without duplicating the
        Unified Health Window below.
-   **`[P1]` High-craft component & widget generation (`ui/`, `ui/skills/`)**:
    Design how to reliably vibe-author components and widgets that look, feel,
    and behave like native first-party surfaces — closing the gap between
    structurally valid output and the **Product Bar** across both `ViewSpec`
    presets and sandboxed `/widget_frame` embeds (anchored to
    `docs/VISUAL_STYLE.md`):
    -   *Design-system, token & primitive guardrails*: Keep generation inside
        composable `@imp/*` SDK modules (`@imp/tokens.css`, `@imp/components`,
        `@imp/motion`, `@imp/store`, `@imp/doors`) and closed `ViewSpec` atoms
        instead of ad-hoc markup or hardcoded colors — deciding when to extend
        shared primitives versus dropping down to `/widget_frame`, and which
        visual rules (light/dark contrast, spacing, typography, radii, density)
        belong as static checks in `ui/src/surface_verify.rs`.
    -   *Interaction, motion & accessibility ergonomics*: Establish a default
        behavioral floor covering loading, empty, error, stale, and overflow
        states; restrained `@imp/motion` transitions honoring
        `prefers-reduced-motion`; responsive pane and `sm`/`md`/`lg` resizing
        without clipping or layout shift; keyboard navigation, focus management,
        and ARIA/screen-reader semantics; and unambiguous feedback with `TwoWay`
        undo or `OneWay` confirmation via `@imp/doors`.
    -   *Curated exemplars & anti-slop taste criteria*: Pair the
        `docs/VISUAL_STYLE.md` rubric and `ui/skills/` (`ui-craft`,
        `ui-widgets`, `ui-interactions`, `ui-animations`, `web-ui-design`) with
        a compact gallery of gold-standard reference widgets (targeting
        `pet UI`-grade polish), concrete anti-slop checks (cluttered chrome,
        weak hierarchy, generic card sprawl, missing units or `tabular-nums`,
        silent actions), and a promotion path turning strong one-off widgets
        into reusable `@imp/components` or starter templates.
    -   *Closed-loop visual & behavioral verification*: Combine fast
        deterministic gates (`surface_verify`, DOM/layout overflow, token and
        contrast audits, and scripted interaction/state-transition probes) with
        the closed-loop multimodal UI self-testing item above (rendered
        screenshots across light/dark themes and pane sizes) and bounded
        inspect-and-repair loops before pinning — tracking quality and
        undo/repair rates as repeatable evals (paired with
        [`EVALS.md`](EVALS.md) and Slice 3 friction counters).
-   **`[P2]` Unified Health Window (machines, agents, endpoints & swarm
    productivity)**: Explore a dedicated health window in `ui/` surfacing live
    status across four operational dimensions without duplicating existing
    surfaces: connected machines (host reachability, resource headroom, and
    active worker counts), agents (live, stalled, or parked states, active turn
    step, and error/retry counters), model endpoints (usage, quota headroom,
    `QuotaGuard` marks, error/429 rates, and failover health), and swarm
    productivity analytics (throughput, review rounds, turnaround latency,
    token/cost efficiency, and stall/idle ratios).
-   **`[P2]` Exploratory UI & collaboration DSLs**: Sandboxed declarative vector
    drawing DSL (capped call/loop budgets with interactive pan/zoom) and a
    revision-pinned Markdown document review/suggestions protocol.
-   **`[P2]` Parkable declarative modals, static-HTML & spatial artifact
    commentary, chat outline rail & FTS5 session switcher** *(Sources: Rust
    TUI/swarm harness; Conductor)*: Pure-data declarative modal specs
    (`open_modal` tabs, pickers, forms, and diff previews) rendering across TUI
    and web with zero shell exec that park quietly into an inbox queue while the
    user is typing and survive reloads; inline Q&A and versioned-edit overlays
    on static exported HTML reports paired with click-to-comment spatial
    annotations on rendered HTML artifacts and direct in-diff editing/line-range
    comments dispatched into the next turn (`ui/` Aux Pane); a clickable
    right-edge chat outline rail with reverse-lazy transcript loading; and a
    `Ctrl+X` cross-project SQLite FTS5 session switcher plus `/try k` parallel
    multi-model race, compare, and pick.
-   **`[P2]` Evaluate lightweight UI component library (`ui/components/`)**:
    Evaluate adopting a small Web Components helper such as `lit` for
    `ui/components/` if reactive state complexity outgrows zero-dep custom
    elements, keeping single-binary embedded serving and zero mandatory Node
    build steps intact.
-   **`[P2]` User-configurable top bar**: Allow users to show/hide, reorder, and
    pin custom quick-jump shortcuts and controls in the top header bar.
