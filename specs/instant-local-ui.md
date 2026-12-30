---
title: Instant Local-Feeling UI — Rendering, Caching, Prefetching & Anti-Drift Audits
status: active
summary: End-to-end architecture, principles, hard budgets, Rex transfer matrix, M0–M3 roadmap, and permanent four-tier anti-regression/anti-drift ratchets for a zero-wait, local-feeling Impromptu UI across desktop, remote Tailscale, and mobile.
updated: 2026-12-30
---

# Instant Local-Feeling UI — Rendering, Caching, Prefetching & Anti-Drift Audits

> **Architecture note (2026-12-30):** Following the Option B cutover
> ([`service-topology.md`](service-topology.md)), `clients/web/src/` is now a stateless
> static PWA host (`clients/web/src/static_host.rs`, `ui_plugin_dep_count = 0`) and
> Store HTTP/SSE lives in `packages/store_http/src/` (wired by
> `imp/src/store_server.rs`); all LOC caps/ratchets (including
> `ui_domain_api_loc`) are removed. Citations below to
> `clients/web/src/{server,sse,api*,mvp_*,*_rpc}.rs` reflect the pre-cutover snapshot.

End-to-end performance architecture, core principles, numeric invariants,
empirical baseline audit, Rex mechanism transfer matrix, phased implementation
plan (`M0`–`M3`), and permanent four-tier anti-regression and anti-drift audit
system for Impromptu's Web and mobile UI (`clients/web/core/`, `clients/web/components/`,
`clients/web/src/`, `packages/*/ui/`, `packages/store/`, `packages/flywheel/`, `clients/mobile/`,
and `tools/verify/`). **Zero lines of code in `core/`** and zero domain leakage
into `@imp/core`.

Status: **Accepted / Active (owner-approved 2026-12-24 with defaults
`OD-1`–`OD-6 = (A)`)** — grounded in (a) a primary-source audit of Superlogical
Rex (`rex 1.1.0-preview.4`, API revision `69`), (b) a full source audit of
Impromptu `@HEAD`, including all 22 Instant Loads (`S1`–`S9`) slices and
multi-tab/SSE rationalization work, and (c) a read-only Chrome 159 CDP +
HTTP/ETag + SSE baseline against a live self-hosted `127.0.0.1:7700` instance
(`build_id 0.0.0-1ebc7471a1f8c9be`, `ui_version 15387b05d5c7f718`, 20 active
agents, all mutating HTTP routes blocked at CDP `Fetch.requestPaused`). All
items marked `[planned]` do not ship with this document.

Pair with `clients/web/SPEC.md`, [`offline.md`](./offline.md),
[`workbench.md`](./workbench.md), [`flywheel.md`](./flywheel.md),
[`mobile-native.md`](./mobile-native.md), [`tailscale.md`](./tailscale.md), and
[`concentric-trust-rings.md`](./concentric-trust-rings.md).

--------------------------------------------------------------------------------

## Executive Summary

Recent SSE/UDS connection rationalization and Instant Loads waves (`S1a`–`S8`)
eliminated multi-tab connection deadlocks and added frame-0 `peekPage` caches in
Flywheel, Tasks, Swarm, and Models. Yet a live read-only CDP profile on
`127.0.0.1:7700` reveals **why Impromptu still feels like a remote dashboard
instead of a local app** — even on loopback:

1.  **Boot pulls `3.81 MB` wire (`>11 MB` decoded JSON + `~6.6 MB` unminified
    JS) across `186` requests:** Cold `/` (`chat`) takes **`1,976 ms` FCP** and
    **`3,875 ms` first message** (`732 ms` TBT; `n=3` median). Warm `F5` still
    takes **`528 ms` FCP**, **`851 ms` first message**, **`450 ms` TBT**,
    **`0.1000` CLS**, and re-downloads **`1,406 KB` wire** (`304` hit rate
    **`7.7%`**, `1/13` API reads). On mobile (`443×862`, `4×` CPU), warm reload
    takes **`2,516 ms` FCP**, **`3,900 ms` first message**, and **`2,441 ms`
    TBT**.
2.  **Seven structural root causes explain `>90%` of measured latency and idle
    CPU** (every one invisible to current `tools/verify/doctor.sh` checks):
    -   **R1 — Overlapping full-table `POST /api/read` boot snapshots +
        `1.43 MiB` monolithic state node:** `clients/web/core/host/store.ts:62,179`
        batches 27 eager plugin queries into a **`1,401 KB` gzip / `4,585 KB`
        raw** snapshot (sent **twice** on cold boot = `8.96 MB` raw), dominated
        by a single `1,429.4 KB` (`1,463,753 B`)
        `state:agent:lead:swarm.task_dispatch.state` node (`version=5144`, 383
        historical tasks pulled in full by the Flywheel nav badge solely to
        compute an `id@version:updated_at` change stamp in
        `packages/flywheel/ui/index.ts:270-283, 3800-3808, 3866-3875`), 11
        unbounded `queryNodes` scans
        (`packages/swarm/ui/{index,feed,agents_pet}.ts`), stripped `limit`
        whenever `orderBy` is set (`clients/web/core/host/store.ts:62`), unsorted
        `anyTags` duplicate queries (`['actor','agent']` vs
        `['agent','actor']`), 244 per-message edge sub-reads, and
        `packages/workbench/ui/shell.ts:6950` dumping the **entire `edges`
        table** (`{src:null,dst:null,kind:null}`, `158.9 KB` gzip / `1,046.9 KB`
        raw) on every boot and resync.
    -   **R2 — Eager cold-boot loading of every Ring 1 plugin and rail-badge
        full-dashboard polling:** `shell.ts:117,177,196` statically imports
        `settings.ts` (`261.4 KB`), `omnibox.ts` (`310.3 KB`), and `feedback.ts`
        (`215.1 KB`), while `shell.ts:13595-13624, 13735-13748` eagerly
        `import()`s every enabled first-party plugin's `entryUrl` and stylesheet
        in parallel on cold `/` (`flywheel` `481.5 KB`, `models` `674.4 KB`,
        `tasks` `765.8 KB`, `diff` `229.7 KB`, `views` `173.8 KB`, `agents`
        `96.9 KB`). Inactive rail badges then pull `/api/models/catalog`
        (`1,045 ms`) on `chat` boot and poll full `/api/flywheel/dashboard`
        **`7` times in `15 s`** while sitting idle on `chat`. Plugin JS has no
        `doctor.sh` size budget and has grown to **`5,951.9 KB` raw across 94
        files** (`7,750.0 KB` total with `clients/web/`).
    -   **R3 — `0%` effective `304` hit rate on live Store routes +
        compute-then-304 + WAL-busted shell cache:**
        `clients/web/src/server.rs:1544,1696` mixes global `meta.head_seq` (advancing
        `~1.3-8.6/s` from background writes) into `store_weak_etag`, forcing
        `200 OK` on `/api/channels`, `/api/feed`, `/api/waiting`, and
        `/api/inbox` even when response bodies are byte-identical — *after*
        executing the full `279-1,224 ms` query and up to 3 JSON serializations
        (`server.rs:1658-1689`). `/api/flywheel/health` embeds unstripped
        `now_ms`, `/api/{agents,diff/changes,views/classes}` send `no-store`
        with no `ETag`, `/api/models/catalog` spends `503-1,020 ms` computing a
        `304`, and `GET /` (`495 ms` `200`, `155 ms` `304`) misses
        `SHELL_STORE_CACHE` on every WAL write via `hit.db_stamp == cur_db`
        (`clients/web/src/asset_pack.rs:2107`).
    -   **R4 — Unscoped SSE firehose + idle main-thread churn (`21.6%` CPU doing
        nothing):** `/api/events` pushes **`16.8 events/s` (`16.2 KB/s`)** —
        `90.2%` of them `trace_delta` (`model.thought` / `tool.*`,
        `clients/web/src/sse.rs:915` -> `clients/web/core/host/sse_worker.ts:185`) when no trace
        pane is open. During `15 s` hands-off idle on `chat`, the tab suffers
        **`23` Long Tasks, `22` LoAFs (max `229.8 ms`, all in `host/store.js`
        `MessagePort.onmessage`), `104` style recalcs (`712.2 ms`), and
        `3,235.6 ms` `TaskDuration`**. `clients/web/core/queue.ts:247`
        (`createEffectScheduler`) and `clients/web/core/reactive.ts:86`
        (`setEffectScheduler`) already exist and have **zero production
        callers**.
    -   **R5 — Unisolated DOM, full-tree style recalcs, and unbounded hidden
        views:** Switching to `agents` takes **`792.2 ms`** (`767.2 ms`
        `RecalcStyle`, `+3,621` listeners; `325.3 ms` even on warm revisit).
        Feed rows (`clients/web/components/{feed,message,list,table}.css`,
        `packages/swarm/ui/feed.css`) lack `contain: layout style`, causing
        **`38/40` scroll frames to miss `16.7 ms`** (`p50 28.8 ms`,
        `p95 72.6 ms`, `844.7 ms` `RecalcStyle`), while every visited
        `<imp-split class="imp-wb-page-split" hidden>` stays live in the DOM
        (`929+` elements each; Blink `Nodes` `2,971 -> 9,075`, listeners
        `2,589 -> 7,051`, heap `33.5 -> 180.4 MB`).
    -   **R6 — Unbounded inline payloads & unwired blob thumbnails:** Switching
        to `imp::flywheel` transfers **`854.8 KB` gzip (`1,213 ms`)** for 75
        messages; scrolling `main` pulls **`3,323 KB`** of full-res
        `/api/blobs/{id}` images (server thumbnail tiers in
        `clients/web/src/api_blobs.rs:101` have zero UI callers outside in-flight `S5e`);
        IDB balloons from `2.97 MB` to **`14.31 MB`** in one 6-tab tour;
        `/api/settings` ships `439.9 KB` raw schema docs on `chat` boot.
    -   **R7 — Zero shared intent-prefetch scheduler & incomplete optimistic
        writes:** No `@imp/core/prefetch` primitive exists; channel, thread,
        task, and view transitions wait on click-time network RTT, and `tasks`,
        `flywheel`, and `diff` actions still round-trip before updating rows.
3.  **The architecture fix (borrowing 12 concrete mechanisms from Rex):**
    Separate **structure/chrome** from **content** (`session.bootstrap` +
    `session.view`), gate every read projection on a **per-domain monotonic
    `revision`** checked *before* query execution (`< 2 ms` `304`), split the
    **control stream** from opt-in **data/trace streams** (`event_scope` +
    `/api/data`), enforce **inline payload ceilings + lazy blob/body handles**
    (`format` viewport slice + `blob_read`), **hibernate unfocused views &
    plugins** (`120 Hz -> 1 Hz`, `480 KB -> 33 KB`), schedule reactive effects
    through the existing `P0/P1/P2` frame scheduler with a `<= 30 Hz` ambient
    cap, add a single `<= 3 KiB gz` budget-aware **speculative prefetch
    scheduler** (`@imp/core/prefetch`), and lock every number behind a
    **four-tier monotonic ratchet** (`doctor.sh` -> hermetic CDP -> PromoteTrain
    canary -> periodic Flywheel `perf_hygiene` HealthSuite) so neither a single
    bad commit nor 30 plugins each adding `50 KB` and 1 boot query can ever
    degrade the feel again.

--------------------------------------------------------------------------------

## 1. Core Principles

Seven enforceable rules. Every rule maps to at least one automated gate in §6;
principles without machine enforcement decay into folklore.

1.  **`P1` — Frame-0 Local Authority (Never Block Paint on the Network).** Every
    navigation, reload, channel switch, thread open, and item revisit paints its
    final-geometry shell and best-known local state synchronously in the **same
    animation frame as input (`<= 16 ms`)** from L1 memory or L2
    IndexedDB/CacheStorage. The network *reconciles* in the background; it never
    gates first paint of already-seen state, never clears rendered rows to show
    a skeleton, and never lies about freshness (cached/reconnecting state shows
    honest sync provenance, never a false live indicator).
2.  **`P2` — Optimistic Input, Causal Reconciliation.** Every reversible user
    action (keystroke, nav, filter, message send, reaction, read-mark, task
    status/triage/accept, comment, setting toggle, undoable close/archive)
    updates the local projection in **`<= 16 ms`** and enqueues a durable
    idempotent mutation (`clientOpId` + base revision). Server acknowledgements
    settle silently; `409`/precondition conflicts roll back only the affected
    entity with a non-destructive toast and preserved user input.
    `DoorClass: 'irreversible'` actions remain explicitly gated.
3.  **`P3` — Structure Before Content; Viewport Before History.** Boot loads
    *only* the shell chrome, compact server-pushed rail summaries
    (integers/booleans, never full dashboards or plugin bundles), and the
    **active route's first visible viewport** (`<= 30` rows, inline bodies
    capped at `<= 16 KiB`, inline media served as size-tiered thumbnails).
    Inactive plugins, offscreen rows, full message/artifact bodies, full-res
    blobs, schema descriptions, and `Cmd+K` / Settings / Feedback code load on
    intent or explicit demand — never `O(database_size)` and never
    `O(installed_plugins)`.
4.  **`P4` — Domain-Revision Invalidation, Never Global Sequence or Wall
    Clock.** Every cacheable projection is keyed by a deterministic
    `(viewer_scope, store_uid, schema_version, domain_rev, viewer_rev,
    params_hash)` tuple. Unrelated writes (agent heartbeats, trace spans,
    dispatch ledgers) MUST NOT bump `feed`, `channels`, `tasks`, `inbox`,
    `waiting`, `settings`, or `shell` revisions; viewer-local overlay writes
    (read-marks, mutes, pins) bump that viewer's overlay revision without
    invalidating other viewers; wall-clock fields (`now_ms`, `head_ts`,
    `generated_at`) MUST NOT invalidate ETags (clients derive relative age from
    `Date` / `X-Imp-Server-Now-Ms`); and matching `If-None-Match` MUST return
    `304` in **`O(1)` (`< 2 ms`)** *before* touching SQLite or plugin RPCs.
5.  **`P5` — Scoped Streams & Hibernated Background Surfaces (`~0%` Idle CPU).**
    The server never serializes events no client subscribed to, and the client
    never runs reactive effects or animations for surfaces the user cannot see.
    Control deltas (`chrome_summary`, domain `rev` bumps, active-view entity
    deltas) are separated from high-rate telemetry (`trace_delta`, log tails),
    which streams *only* while a consumer holds an active lease. Inactive views
    hibernate (`0` live `state.query` watchers, `0` background polls, `0`
    `ResizeObserver`s, `0` running animations; warm L1 state + bounded 2-view
    frozen DOM LRU with `content-visibility: hidden`).
6.  **`P6` — Intent-Driven, Budgeted, Self-Canceling Prefetch.** Prefetching
    predicts the user's *next* action (pointer trajectory/dwell `>= 80 ms`,
    `pointerdown`, keyboard focus dwell `>= 120 ms`, scroll velocity lookahead
    `slice[i+1]`, top-3 likely neighbors on idle) using strictly leftover
    capacity: low-priority queue lane behind all foreground reads (sharing the
    `<= 4` origin concurrency cap, max `1`–`2` prefetch slots), immediate
    `AbortController.abort()` on opposing navigation, domain-rev dedup (never
    prefetch fresh keys), and automatic suppression on `Save-Data`,
    `2g`/`slow-2g`, cellular low-data, hidden tabs, or offline.
7.  **`P7` — Monotonic Ratchets Against Both Cliffs and Creep.** Performance is
    enforced as an aggregate system budget *and* a per-plugin isolation contract
    across four tiers: pre-commit static checks (`< 3 s`), hermetic CDP gates,
    pre-promotion live canary comparison, and scheduled Flywheel anti-drift
    sweeps. Aggregate budgets (cold JS/CSS bytes, boot requests, boot decoded
    JSON, DOM nodes, listeners, style-recalc ms, idle CPU, IDB bytes) ratchet
    monotonically downward so 30 individually "small" plugin additions cannot
    accumulate unnoticed.

--------------------------------------------------------------------------------

## 2. Hard Invariants & Numeric Budgets

### 2.1 Live Read-Only Baseline (`127.0.0.1:7700`, 2026-12-24)

Measured read-only with headless Chrome `159.0.8154.112` via CDP (`n=3` runs per
load mode, reported as `median [min..max]`), direct HTTP/gzip ETag probes
(`n=3` + `+0 s` / `+3.5 s` / `+10 s` `If-None-Match` revalidation), and a
`6.1 s` `/api/events` stream sample against `build_id 0.0.0-1ebc7471a1f8c9be`
(`ui_version 15387b05d5c7f718`, `asset_manifest_hash 1ebc7471a1f8c9be`,
`schema_version 6`, `hot_reload_watching: true`, 20 online agents / 19 working,
17 in-progress tasks). Zero mutating requests allowed (`blocked_mutations: []`).
Byte units below are binary (`1 KB = 1 KiB = 1,024 B`,
`1 MB = 1 MiB = 1,048,576 B`).

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Scenario & Metric | Live Baseline (`median [min..max]`) | Target (`M1` Fixes) | Hard Ceiling (`M2/M3` Ratchet) | Invariant ID |
|---|---|---|---|---|
| **Cold `/` load (`1440×900`, loopback)** — `GET /` TTFB | `233.7 ms [190.8..1026.8]` (direct: `495.3 ms`; `304`: `154.5 ms`) | `<= 15 ms` | **`<= 25 ms`** (`304 <= 3 ms`) | `INV-PERF-BOOT-01` |
| Cold `/` — FCP / shell interactive | `1,976.0 ms [976.0..2364.0]` / `1,960.7 ms` | `<= 350 ms` | **`<= 200 ms`** (loopback), **`<= 600 ms`** (40 ms tailnet) | `INV-PERF-BOOT-02` |
| Cold `/` — first feed message painted | `3,874.6 ms [2365.7..4143.8]` | `<= 550 ms` | **`<= 300 ms`** (loopback), **`<= 800 ms`** (40 ms tailnet) | `INV-PERF-BOOT-03` |
| Cold `/` — total HTTP requests / JS requests | `186 [185..187]` / `157` JS (`124` `modulepreload`) + `10` CSS + `13` API | `<= 28` / `<= 14` JS | **`<= 16` total** (`1` doc + `<= 6` JS + `<= 3` CSS + `<= 3` API + `1` SSE) | `INV-PERF-BOOT-04` |
| Cold `/` — critical JS wire / raw decoded | `1,755.2 KB` gz (`~6.6 MB` raw; repo total `7,750.0 KB` raw) | `<= 420 KB` gz | **`<= 220 KB` gz** (`<= 750 KB` min-raw; inactive plugins `0 B`) | `INV-PERF-BUNDLE-01` |
| Cold `/` — critical CSS wire | `113.4 KB` (`10` sheets) | `<= 55 KB` | **`<= 40 KB` gz** (`<= 3` sheets; inactive plugin CSS `0 B`) | `INV-PERF-BUNDLE-02` |
| Cold `/` — boot API wire / decoded JSON | `1,688.5 KB` gz (`>11.0 MB` raw across full boot + 2nd Snapshot) | `<= 120 KB` gz | **`<= 60 KB` gz / `<= 240 KB` raw** (`0` duplicate reads, `0` unbounded reads) | `INV-PERF-BOOT-05` |
| Cold `/` — Long Tasks / TBT / max LoAF | `4 [4..5]` / `732.0 ms [710..867]` / `347.9 ms [304.5..417.1]` | `<= 150 ms` TBT | **`0` tasks `> 50 ms`**, **`TBT <= 50 ms`**, **`max LoAF <= 80 ms`** | `INV-PERF-MAIN-01` |
| **Warm `F5` reload (`1440×900`)** — FCP / first message | `528.0 ms [464..552]` / `850.5 ms [846.7..1079.2]` | `<= 140 ms` / `<= 200 ms` | **`<= 80 ms` FCP / `<= 120 ms` content** (SW/CacheStorage + L2 IDB) | `INV-PERF-WARM-01` |
| Warm `F5` — API wire bytes / `304` hit rate (unchanged) | `1,405.7 KB [1398.7..1592.8]` / `7.7%` (`1/13` `304`) | `<= 25 KB` / `>= 85%` | **`<= 8 KB` wire / `>= 95%` `304`** (or `0` GETs when SSE `domain_rev` matches) | `INV-PERF-CACHE-01` |
| Warm `F5` — TBT / CLS / skeleton or empty flash frames | `450.0 ms [426..451]` / `0.1000` / `0` skel on chat (`1` on 4 views) | `<= 80 ms` / `<= 0.01` / `0` | **`TBT <= 30 ms`**, **`CLS <= 0.005`**, **`0` flash/skeleton/`Clear filter` frames** | `INV-PERF-PAINT-01` |
| **Mobile warm reload (`443×862`, `4×` CPU)** — FCP / 1st item / TBT | `2,516.0 ms` / `3,900.4 ms` / `2,441.0 ms` (max LoAF `673.7 ms`) | `<= 600 ms` / `<= 900 ms` / `<= 400 ms` | **`<= 300 ms` FCP / `<= 450 ms` content / `<= 150 ms` TBT** | `INV-PERF-MOBILE-01` |
| **View switch (`chat/tasks/agents/flywheel/quota/settings`)** — 1st open `2×rAF` | `142-792 ms` (`agents 792.2`, `quota 256.6`, `settings 244.2`, `flywheel 200.5`) | `<= 80 ms` | **`<= 50 ms`** (cold route chunk), **`<= 16 ms`** when intent-prefetched | `INV-PERF-NAV-01` |
| View switch — warm revisit `2×rAF` / network GETs | `26-325 ms` (`agents 325.3`, `quota 185.4`, `flywheel 170.4`, `chat 92.9`) / `0-5` GETs | `<= 32 ms` / `<= 1` GET | **`<= 16 ms` (1 frame, `0` LoAF, `CLS = 0`)** / **`0` blocking GETs** (`0` GETs if `rev` fresh) | `INV-PERF-NAV-02` |
| **Channel / thread / task switch** — 1st open / warm revisit `2×rAF` | Ch: `235.7-333.2 ms` / `81.8 ms` (`283 KB` refetch); Task: `85.7-170.5 ms` / `61.2 ms`; Thread: `18.3-29.5 ms` | `<= 40 ms` / `<= 16 ms` | **`<= 16 ms`** (cached or hover-prefetched), **`<= 50 ms`** uncached shell+seed | `INV-PERF-NAV-03` |
| **Optimistic send / reaction / task / triage / setting ack** | Chat send/react optimistic; task/flywheel/diff wait on RTT | All P0 actions optimistic | **`<= 16 ms` visual commit** (INP `<= 50 ms` p95); durable outbox + clean `409` rollback | `INV-PERF-OPT-01` |
| **Feed & board scroll (`40` frames)** — frame `p50` / `p95` / `>16.7 ms` | `28.8 ms` / `72.6 ms` (max `90.9 ms`) / `38/40` missed (`844.7 ms` RecalcStyle) | `<= 12 ms` / `<= 16 ms` / `<= 2` | **`p95 <= 12 ms` (60 Hz), `<= 8 ms` target (120 Hz)**, **`0` FSL per scroll frame** | `INV-PERF-SCROLL-01` |
| **15 s hands-off idle (active multi-agent Store)** — Task CPU / LoAFs / bg GETs | `3,235.6 ms` (`21.6%` core) / `22` LoAFs (`229.8 ms` max) / `12` reqs (`7×` flywheel dash) | `<= 300 ms` / `0` / `0` | **`<= 150 ms` (`<= 1%` core)**, **`0` Long Tasks/LoAFs**, **`0` bg HTTP polls / heartbeat-driven requests once synced** (SSE-driven coalesced data-only refresh with off-screen DOM frozen), **`<= 30 ms` style+layout** | `INV-PERF-IDLE-01` |
| **DOM & listener footprint** — active view / post 6-view tour | `2,971` Nodes (`1,850` els), `2,589` listeners -> `9,075` Nodes (`3,245` els), `7,051` listeners | `<= 2,200` / `<= 3,500` | **`<= 1,500` live DOM elements & `<= 800` listeners** (delegated); post-tour growth **`<= +25%`** | `INV-PERF-DOM-01` |
| **Style & layout cost** — per view switch `RecalcStyle` + `Layout` | `90.7-767.2 ms` style + `5.2-44.0 ms` layout (`agents`: `811.2 ms` combined) | `<= 40 ms` | **`<= 12 ms` combined** (`RecalcStyle <= 8 ms`, `Layout <= 4 ms`, `0` forced sync layout) | `INV-PERF-LAYOUT-01` |
| **Memory & local storage** — JS heap / IDB / CacheStorage / mobile blobs | Heap `33.5 -> 180.4 MB`; IDB `2.97 -> 14.31 MB` (1 tour); L1 unbounded | Heap `<= 65 MB`; IDB `<= 16 MB` | **Heap `<= 50 MB` desktop / `<= 35 MB` mobile** (post-GC); **L1 `<= 16 MiB`**; **IDB `records <= 24 MiB` + `pages <= 128 MiB` mobile / `256 MiB` desktop (quota-clamped) + `<= 32 MB` thumb blobs**; **SW assets `<= 12 MB`** | `INV-PERF-MEM-01` |
| **Origin connections & coalescing (`N` open tabs)** | `1` SharedWorker SSE + per-tab uncoalesced GETs (dup `2×` in 1 tab) | `1` SSE, `<= 4` GETs, `0` dups | **`1` SSE + `<= 4` concurrent origin reads across all `N` tabs**, **`0` duplicate in-flight GETs** | `INV-PERF-CONN-01` |
| **Prefetch & progressive sync discipline** — concurrency / waste / cancel latency / data-saver | Ad hoc (`0` shared scheduler) | `<= 1` slot, abort `< 1 ms` | **`<= 1` concurrent intent prefetch** (`<= 2` on HTTP/2 loopback), **`<= 256 KB/min`**, **`>= 40%` hit rate** (auto-backoff below `20%`), plus separate lazy single-leader Option A Tier 1–3a + direct-store Tier 3b archive sync (`1` in flight, `priority: 'low'`, preempts on tap/write/P0, stops on `!archiveHeadroomOk()`); **`0` background requests** on `Save-Data`/Low-Data/Low-Power/`2g`/offline/`<imp-frame>` | `INV-PERF-PREFETCH-01` |
| **Server hot-read latency & `304` short-circuit** | `/api/feed` `894 ms`, `/api/models/catalog` `609 ms` (`304: 503 ms`), `/api/diff/changes` `444 ms`, `/api/inbox` `279 ms`, `/api/flywheel/health` `299 ms` | `p95 <= 30 ms`, `304 <= 3 ms` | **Hot GET `p95 <= 15 ms` (loopback), `304 p99 <= 2 ms` (zero DB/RPC on `rev` match)**; inline item `<= 16 KiB`; page `<= 128 KiB` raw | `INV-PERF-SRV-01` |
| **Cache safety & plugin isolation** | Scoped IDB (`imp-ui-v2:<inst>:<principal>:<store>`), `0` per-plugin perf caps | Per-plugin static + runtime caps | **`0` cross-principal/cross-store cache hits**; sign-out wipes L1+L2+SW+prefetch across tabs in **`<= 250 ms`**; `@imp/core <= 118 KiB` gz; per-plugin entry `<= 60 KiB` gz | `INV-PERF-SAFE-01` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 2.2 Detailed Endpoint & Boot-Snapshot Evidence

Direct loopback `GET` probe (`127.0.0.1:7700`, `Accept-Encoding: gzip`, `n=3`
median, plus `If-None-Match` at `+0 s` and `+10 s` with zero user mutations):

-   **Revision-busted Store endpoints (`0%` `304` at `+10 s` despite unchanged
    user data):** `/api/feed?channel=main&limit=50` (`894.0 ms`, `43.9 KB` gz /
    `134.9 KB` raw -> `200` even at `+0 s`, only `head_ts` changed at `+10 s`);
    `/api/inbox?limit=100` (`279.3 ms`, `0.3 KB` -> `200`, byte-identical body);
    `/api/waiting` (`41.7 ms`, `0.5 KB` gz / `2.6 KB` raw -> `200`, only
    `as_of_seq` changed); `/api/channels` (`38.4 ms`, `0.4 KB` -> `200`,
    byte-identical body). Global `head_seq` advanced `+30` in `3.5 s` (`8.6/s`).
-   **Wall-clock-busted or compute-heavy `ETag` endpoints:** `GET /`
    (`495.3 ms`, `11.4 KB` gz / `47.1 KB` raw, `124`
    `<link rel="modulepreload">`, `9` `<link rel="stylesheet">` -> `304` still
    costs `154.5-180.9 ms`); `/api/models/catalog` (`608.8 ms`, `5.0 KB` gz /
    `77.0 KB` raw -> `304` still costs `503.1-1,019.7 ms`);
    `/api/flywheel/health` (`299.0 ms`, `15.7 KB` gz / `63.5 KB` raw -> `304` in
    `1.8 ms` at `+0 s`, busts to `200` at `+10 s` solely on `now_ms`);
    `/api/settings` (`7.4 ms`, `78.4 KB` gz / `439.9 KB` raw — `sections`
    accounts for `99.9%` of the body across `105` schema-bearing sections, led
    by `plugins.flywheel` at `42.1 KB` / `43,129 B` compact JSON; stable `304`
    in `6.4 ms`).
-   **Already-fast revision-cached endpoints (the template to generalize):**
    `/api/quota/summary` (`2.0 ms`, `304: 1.8 ms`), `/api/flywheel/dashboard`
    (`2.6 ms`, `304: 4.2 ms`), `/api/tasks/summary` (`4.5 ms`, `304: 3.5 ms`),
    `/api/tasks?view=all&limit=500` (`5.0 ms`, `61.6 KB` gz / `155.1 KB` raw,
    `304: 3.7 ms`), `/api/mvp/plugins` (`6.7 ms`, `304: 6.6 ms`) — though under
    cold/switch socket + pool contention even `/api/tasks/summary` `304` queued
    to `1,137-1,217 ms`.
-   **Missing `ETag` (`Cache-Control: no-store`):** `/api/diff/changes`
    (`443.6 ms`, `2.5 KB` gz / `6.0 KB` raw), `/api/attachments/recent`
    (`109.5 ms`), `/api/agents` (`51.3 ms`, `40.7 KB` gz / `139.1 KB` raw),
    `/api/views/classes` (`25.2 ms`).
-   **The 27-sub-read `POST /api/read` boot snapshot (`1,400.8 KB` gz /
    `4,585.3 KB` raw, issued twice on cold boot):** `[14]`
    `Node("state:agent:lead:swarm.task_dispatch.state")` = **`1,429.4 KB`**
    (`1,463,753 B` compact UTF-8 JSON for 1 node; `tasks` map = 383 historical
    entries); `[7]` `Nodes(any_tags:[task])` = `689.5 KB` (100); `[3]`
    `Nodes(any_tags:[task,flywheel,...])` = `682.1 KB` (100, ~99% overlap with
    `[7]`); `[1]` `Nodes(any_tags:[channel,message,task,goal,agent])` =
    `515.3 KB` (100, 100% overlap); `[4]` `Nodes(any_tags:[message,post])` =
    `347.3 KB` (100) + `[11]` `Nodes(tags:[message])` = `347.3 KB` (100,
    duplicate for rail pet); `[0]` `Nodes(any_tags:[actor,agent])` = `210.6 KB`
    (23) + `[13]` `Nodes(any_tags:[agent,actor])` = `210.6 KB` (23, unsorted-tag
    duplicate) + `fetchBootstrap` `50.9 KB` gz (3rd copy); `[5]`
    `knowledge|artifact|...` = `97.0 KB`; `[8]` `goal` = `78.4 KB`; `[6]`
    `swarm_wake` = `36.6 KB`; plus `TableQuery(message_reactions, limit:5001)`,
    `TableQuery(reaction_catalog, limit:5001)`, `TableQuery(agents)`,
    `TableQuery(config)`, 11 more state-node reads, 244 per-message `Edges`
    reads (5 chunks of `<= 64`), and `2×` full-table
    `Edges({src:null,dst:null,kind:null})` (`158.9 KB` gz / `1,046.9 KB` raw
    each).

--------------------------------------------------------------------------------

## 3. Rex Idea Transfer Matrix

### 3.1 Primary-Source Provenance & Observation Boundary

Audited directly against:

-   **Official `rex` Linux x86_64 binary:** `rex 1.1.0-preview.4` (commit
    `7d21151e83b8e4add3ca8c690a676058c9d47a90`, built `2026-12-23T22:37:54Z`,
    API revision `69`, supporting revisions `0..69`), including complete
    `GET /api/help` JSON Schema output (5 HTTP paths, 86 RPC methods, 3 built-in
    block types / 25 block methods) and embedded server/protocol diagnostics.
-   **Official Superlogical Rex documentation & changelog:**
    `https://www.superlogical.com/rex/docs/` (`reference/api.md`,
    `reference/events.md`, `reference/lua.md`, `reference/mac-settings.md`,
    `reference/ios-settings.md`, `automate/server-api.md`,
    `automate/lua-events.md`, `build/program-status.md`,
    `features/session-restore.md`, `linux/remote-access.md`,
    `customize/custom-ui.md`) and `https://www.superlogical.com/rex/changelog`
    (through `Rex Server 1.1.0-preview.4`, `Rex for iOS 1.0.4`,
    `Rex for Mac 1.0.2-preview.2`, and `Rex for Windows 0.1.1-preview.62`), plus
    `/rex/vision` and `/rex/updates`.
-   **Observation boundary:** Rex is closed-source (Go server + native
    macOS/iOS/Windows GPU clients). Server protocol schemas and CLI behavior
    were inspected directly; native GUI rendering internals not stated in the
    official docs/changelog are not inferred.

### 3.2 Mechanism Transfer Matrix (Adopt / Adapt / Skip)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| # | Rex Mechanism & Exact Primary-Source Citation | Decision | Mapping to Impromptu (`clients/web/`, `packages/`, `store/`) |
|---|---|---|---|
| **X1** | **Single-RTT `session.bootstrap` with watermarked replay:** One opening call registers `event_scope`, returns `server_status` (incl. `plugins_generation` & content-hashed `config`), session list, and `selected_session`; client applies result first, then every buffered event with `seq > response.seq` (`reference/api.md:961-985`; `GET /api/help` `session.bootstrap`, `server.status`). | **ADAPT** | Add `GET /api/boot?view=<active>&channel=<ch>` (and inline `chrome_summary` + `domain_revs` + `mvp/plugins` digest into `GET /` / SSE `hello`) replacing today's 13-request cold API fan-out with **1 boot read + 1 SSE stream**, replaying only events with `seq > boot.as_of_seq`. Cache shell HTML by `(mvp_epoch, registry_rev, frontend_gen, cfg_hash, viewer_scope)` instead of `db_stamp` (`clients/web/src/asset_pack.rs:2107`). |
| **X2** | **Per-domain monotonic `revision` + thin invalidation events + structure-not-content:** `session.view` returns structural metadata + per-session `revision` (unchanged by detached-block mutations; `GET /api/help` `block.close`); `session_view_changed` carries *only* `{ revision }` and clients refetch only when `ev.revision > held.revision` (`reference/api.md:1773-1790`, `reference/events.md:69`). | **ADOPT** | Introduce `DomainRevTable` in `clients/web/src/` (`shell`, `plugins`, `settings`, `channels`, `feed:<ch>`, `thread:<root>`, `tasks`, `inbox`, `waiting`, `agents`, `quota`, `models`, `flywheel`, `diff`, `views`, plus per-viewer overlay revs `viewer:<principal_hash>:<domain>`). Broadcast compact `domain_rev` bumps on SSE; check `If-None-Match: W/"<domain>:<uid>:<viewer>:<rev>:<vrev>:<qhash>"` *before* SQLite/RPC (`< 2 ms` `304`); replace `meta.head_seq` in `store_weak_etag` (`clients/web/src/server.rs:1544`). |
| **X3** | **Control-plane vs data-plane separation + explicit `event_scope`:** `/api/control` handles low-latency metadata/input while heavy block streams open ticketed `/api/data` channels only for visible blocks (`reference/api.md:424-445, 969-970`; `GET /api/help` `http`, `data.connect`); `event_scope: 'session'` omits noisy `block_event` + `client_*` traffic (`reference/api.md:967`). | **ADOPT** | Default `/api/events` to control plane only (`chrome_summary`, `domain_rev`, filtered `store_event` excluding internal dispatch/heartbeat blobs). Gate `trace_delta` (`90.2%` of live SSE frames; `clients/web/src/sse.rs:915`, `clients/web/core/host/sse_worker.ts:185`) behind an explicit lease (`?traces=0` default; SharedWorker opens/subscribes trace stream only while a tab mounts an open trace/activity stream for specific agent IDs). |
| **X4** | **Viewport-only slicing + `max_bytes` inline cap + `blob_read` overflow handle:** `com.superlogical.terminal.format` accepts `area: {from:{tag:'active',x:0,y:0}}` (live viewport only, skipping scrollback; `/rex/changelog`, `Rex Server 1.0.2-preview.1`, 2026-12-04) and spills oversized results to `com.superlogical.terminal.blob_read` (`GET /api/help` `block_types[2]`). | **ADOPT** | (1) Enforce `limit <= 200` on browser `POST /api/read` `Nodes`/`Edges`/`TableQuery` (reject unbounded `{Edges:{src:null,dst:null,kind:null}}`) and pass `limit` + `order_by` through `clients/web/core/host/store.ts:62`. (2) Cap `/api/feed` inline message `body` at `16 KiB` with `body_truncated: true` + `body_bytes` + on-demand `GET /api/nodes/{id}/body` (eliminates `854.8 KB` `imp::flywheel` feed spikes). (3) Split `swarm.task_dispatch.state` (`1,429.4 KB`) into `<= 2 KiB` summary + per-task table/ledger (`packages/swarm/src/task_dispatch.rs:99`). (4) Wire `?thumb=` tiers on all inline blob images (`clients/web/src/api_blobs.rs:101`). |
| **X5** | **Unfocused plugin hibernation (`120 Hz -> 1 Hz`, `480 KB -> 33 KB`):** Unviewed animated plugin blocks drop from `120 Hz` to `1 Hz` (`50` blocks: `100% -> 1%` CPU) and compact idle memory `14.5×` (`480 KB -> 33 KB`); runaway save hooks are time-boxed and rolled back to last good snapshot (`/rex/changelog`, `Rex Server 1.1.0-preview.3`, 2026-12-22; binary diagnostics). | **ADOPT** | Introduce 3-state page lifecycle in Workbench (`active` -> `warm-frozen` [max 2 LRU pages: `hidden` + `content-visibility: hidden` + `inert`, `AbortController` pauses all `state.query`/polls/`ResizeObserver`/animations] -> `hibernated` [DOM released, L1 projection snapshot retained in `< 64 KB`]). Cuts idle CPU from `21.6%` to `< 1%` and stops `2,971 -> 9,075` DOM / `7,051` listener accumulation. |
| **X6** | **Push-projected attention/status protocol (OSC 7501) decoupling badge state from content:** Programs emit compact typed `{state: idle|working|blocked|finished|failed, progress, msg}` records (`build/program-status.md:9-19, 48-54, 127-135`); sidebar and unfocused tabs render dots/badges without reading pane content or loading block UIs. | **ADOPT** | Extend SSE `chrome_summary` (landing for `waiting`/`inbox`/`tasks` in multi-tab lock-in) to cover *all* nav-slot badges (`flywheel.needs_you`, `agents.{working,idle,online,mood}`, `quota.{top_pct,window,health}`, `diff.attention`, `channels.unread`). Delete cold-boot `registerWorkbenchPlugin` imports of `flywheel`, `models`, `tasks`, and the pet's unbounded `msgQuery` (`packages/swarm/ui/agents_pet.ts:496`). |
| **X7** | **Frame-0 chrome + honest non-live dimming + zero no-op resize/flash on revisit:** First frame paints sidebar, selected tab, and attention dots with zero scroll/pop-in (`/rex/changelog`, `Rex for Mac 1.0.1` Build 2429, 2026-12-16, *Faster launch*); tab revisit skips resize when geometry is unchanged (`Rex for iOS 1.0.4` Build 2509 & `Rex for Mac 1.0.2-preview.2` Build 2512, 2026-12-22); reconnecting panes stay scrollable with inline reason and zero dim-flash on foreground return (`Rex for iOS 1.0.0` Build 2257 & `1.0.1-preview.2277`, 2026-12-03). | **ADOPT** | Persist last-known `chrome_summary` + active-view geometry/scroll anchor for frame-0 paint (`CLS <= 0.005`, fixing warm `0.1000` CLS); suppress `ResizeObserver` relayout in `<imp-split>`/`<imp-scroll>`/`clients/web/core/virtual.ts` when `(width, height)` is unchanged across unhide; keep stale history scrollable with a quiet `Cached · Reconnecting` pill and zero opacity blink on `visibilitychange`. |
| **X8** | **Frame-rate governance, `30 FPS` ambient-indicator cap & adaptive blur fallback:** `Max FPS` caps draw rate; working dots, pulsing tab dots, and progress bars cap at `<= 30 FPS` to save CPU (`/rex/changelog`, `Rex for Windows 0.1.1-preview.53` Build 720, 2026-12-09, *Max FPS*); software renderer auto-disables `backdrop-filter` blur (`Rex for Windows 0.1.1-preview.50` Build 650, 2026-12-05); progress events coalesce latest-wins (`GET /api/help` / binary diagnostics); `Animate blocked tabs` toggle (`reference/mac-settings.md:48`). | **ADOPT** | (1) Install `queue.createEffectScheduler()` (`clients/web/core/queue.ts:247`) globally: `P0` input/optimistic sync, `P1` active-view deltas coalesced 1×/rAF (latest-wins per entity), `P2` cache/IDB/prefetch in idle slices (`<= 8 ms/frame`). (2) Replace continuous `infinite` animations (`swarm-cat-bob`, `swarm-cat-tail`, `2× swarm-activity-pulse`) with compositor-only `steps()` / event-triggered motion paused when idle/hidden/reduced-motion. (3) Gate `backdrop-filter` behind `@supports` + low-power/reduced-transparency fallback. |
| **X9** | **Optimistic reversible close (`undoable_for_secs` + `client.undo_close`) & serialized input lane:** User closes remove the pane immediately while the server parks the block up to `60-600 s` for instant `client.undo_close`; key/action/focus calls execute in arrival order while slow RPCs never head-of-line block later calls (`reference/api.md:129, 402`; `GET /api/help` `block.close`). | **ADOPT** | Apply optimistic UI + `5 s` undo-toast / outbox pattern consistently across task dismiss/archive/status/triage, flywheel finding triage, thread archive/mute, and diff comment resolve (`clients/web/core/state.ts` outbox overlay). Keep mutations on a dedicated unthrottled lane independent of the 4-slot read/prefetch semaphore. |
| **X10** | **Built-in per-plugin runtime profiler (`rex.profile.{start,stop,callbacks}`):** Ships a 1 ms sampling + per-callback count/duration profiler directly in the plugin host (`reference/lua.md:51, 873-935`; `/rex/changelog`, `Rex Server 1.1.0-preview.3`, 2026-12-22) and enforces `<= 4 KiB` non-blocking logging (`reference/lua.md:870-871`). | **ADOPT** | Add lightweight, zero-overhead-when-idle per-plugin attribution counters in `clients/web/core/widgets.ts` + Workbench host (`imp.perf`: mount ms, effect flush count/ms, live DOM nodes, listeners, API calls/bytes, `304` ratio, prefetch hit rate, LoAF count) exposed to `imp ui perf` and the Flywheel `perf_hygiene` suite — pinpointing any regressing plugin by name. |
| **X11** | **Dwell-intent switching, persistent dirty checkpoints (`~2 s`), & 8 MiB slow-consumer fence:** Drag-hover dwell switches tabs cleanly (`/rex/changelog`, `Rex for Windows 0.1.1-preview.62` Build 955, 2026-12-23); plugin state checkpoints ~2 s after mutation (`Rex Server 1.1.0-preview.3`, 2026-12-22, matching Impromptu's S2a dirty IDB checkpoint); connections `> 8 MiB` behind close cleanly and re-bootstrap rather than dropping events silently (`reference/api.md:959, 982`). | **ADAPT** | Use `80 ms` pointer-dwell / `pointerdown` / `120 ms` keyboard-focus dwell + trajectory guard in `@imp/core/prefetch` to pre-warm route chunks & L1 projections *before* click completion; preserve Impromptu's SSE `resync` + domain-rev incremental re-bootstrap (instead of full 27-read snapshot dump) on slow-consumer lag. |
| **X12** | **Custom binary WebSocket transport, native GPU glyph atlas, & client-to-host direct mesh:** Custom multiplexed binary protocol + native Metal/D3D renderer + direct multi-host peer dialing (`/rex/updates`, *Make any machine feel like localhost*; `/rex/changelog`, `Rex for iOS 1.0.4` Build 2509, 2026-12-22), plus embedded `tsnet` (`reference/api.md:818`). | **SKIP** | Impromptu runs in standard browsers + `WKWebView` over HTTP/2 + SSE + JSON/gzip (`specs/mobile-native.md`, `specs/tailscale.md`). HTTP/2 multiplexing + SharedWorker SSE + pre-gzipped domain-rev caches achieve sub-`16 ms` local reads without breaking standard browser caching, `ETag`/`304`, `curl`/debuggability, or zero-`core/` boundaries. Embedded `tsnet` was already rejected in `specs/tailscale.md`. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 4. Delta Audit vs Existing & In-Flight Work

To guarantee zero redundant work and zero file-slice collisions, every proposal
is partitioned against landed and in-flight work across both streams:

### 4.1 Already Landed (Do Not Re-Propose; Build Directly On Top)

-   **Multi-tab & single-tab stall fixes (landed):** SharedWorker single-SSE mux
    (`clients/web/core/host/sse_worker.ts`), single-tab quota/tab/nav/boot-snapshot stall
    fixes, closed `<imp-select>` lazy option mounting, and `<imp-feed>` /
    `<imp-scroll>` scroll-handler FSL removal.
-   **`S1a`–`S1b` (`task-319`, `task-320`, done):** SQLite WAL read-only pool +
    tuned PRAGMAs (`packages/store`), inline `<= 16 KiB` `node.put` SSE bodies
    with `body_omitted: true` above `16 KiB` (`clients/web/src/sse.rs:591-594`), and
    batched `StoreRead::Snapshot` (`clients/web/core/host/store.ts:179`).
-   **`S2a`–`S2b` (`task-321`, `task-327`, done):** Incremental dirty IDB
    checkpoints, `O(N)` `encodeBootSnapshot`, seq-gated `hello` fast path
    (`clients/web/core/state.ts:490`), indexed `createState`, sync L1 `peekPage` mirror,
    `O(1)` LRU index, and active-channel `pagehide` flush (`offline_cache.ts`).
-   **`S3a` (`task-338`, done):** HTTP/2 support, pre-gzipped immutable asset
    cache, auth-fenced `bfcache`/`ETag` on `GET /`, and route `modulepreload`
    (`clients/web/src/asset_pack.rs:2357-2451`).
-   **`S4a`–`S4c` (`task-340`, `task-341`, `task-342`, done):** Frame-0
    `peekPage` SWR + single-flight GETs in Flywheel, Tasks (with board-row
    detail seeding + 8-item LRU), and Swarm (with 8-item thread/agent LRU +
    gated `Clear filter`).
-   **`S5a`–`S5c` (`task-328`, `task-339`, `task-343`, done):** Viewer-scoped
    weak ETags on `settings`/`mvp/plugins`/`feed`/`channels`/`waiting`/`inbox`/
    `tasks`, content-addressed blob thumbnail tiers + `ETag` on
    `GET /api/blobs/{id}` (`clients/web/src/api_blobs.rs:101`, `clients/web/src/blobs.rs:119`),
    and removal of HTTP-mode `usage_events(2000)` read in Models UI.
-   **`S6a` (`task-329`, done), `S7a` (`task-348`, done), & `S8` (`task-330`,
    done):** Lazy Settings section mounting + `content-visibility`; Diff Mode
    bounded `slice[i+1]` & dwell/`pointerdown` prefetch + frame-0 `peekPage`
    SWR; and iOS `WKWebView` optimistic warmed Zone B boot + `32 MiB` mobile
    blob cap + memory-warning revocation.

-   **`S3b`–`S3d` (`task-346`, `task-349`, `task-362`, done), `S4d` (`task-345`,
    done), `S5d`–`S5f` (`task-347`, `task-355`, `task-363`, done), `S6b`–`S6c`
    (`task-350`, `task-344`, done), & `S9` (`task-378`, done):** Active `/sw.js`
    `navigationPreload` + hot-reload rollover, server-side coarse pre-gzipped
    ESM chunk packing, dynamic `import()` splitting of `settings.ts`/
    `feedback.ts` out of `shell.ts`, generic `[[ui.pages]]` intent prefetch,
    keep-alive split detail panes + inactive `content-visibility` + paused
    hidden `ResizeObserver`s + active-page-only boot + deferred
    `hydrateSettings`, abort-safe single-flight GET dedup, Swarm/Workbench
    thumbnail isolation + scoped incident `StoreRead::Snapshot` edges (deleting
    the full-store `Edges` dump), virtualized Tasks board lists + `O(N)`
    revision-tuple diffing, and shift-left verifier/microbench/CDP gates
    (`tools/verify/{doctor,perf_ratchet,test}.sh`, tightened
    `tools/verify/perf_ratchet.toml`, `clients/web/tests/s2a_state_perf.test.ts`, and
    `packages/workbench/ui/tests/s9_instant_loads_perf_cdp.test.ts`).

### 4.2 Landed Parallel Slices & Residual `M0`–`M3` Scope (Integrate & Verify)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| In-Flight Slice | What It Solves | Residual Gap Our Spec Closes (Zero Overlap) |
|---|---|---|
| **Structural multi-tab lock-in** (in progress) | SharedWorker `<= 4` GET coalescer, incremental `clients/web/src/tasks_cache.rs`, `tokio::sync::broadcast` Store PubSub, SSE `chrome_summary` (`waiting`, `inbox`, `tasks`), `WatchFilter`, hides raw `sync.lastSeq`. | Extends `chrome_summary` to `flywheel`/`agents`/`quota`/`diff`/`channels` badges (kills 7×/15 s Flywheel poll + cold `models/catalog`); adds `trace_delta` lease filter (`90.2%` of SSE); adds priority lanes so prefetch never starves foreground reads. |
| **`S3b` (`task-346`) & `S3c` (`task-349`)** | SW `navigationPreload` + hot-reload rollover; server-side coarse pre-gzipped ESM chunk packing (`141 -> ~8-12` chunks). | Adds dynamic `import()` splitting of `settings.ts`/`omnibox.ts`/`feedback.ts` (`786.8 KB` raw) out of `shell.ts`, build-time minification/dead-code strip of the `5.95 MB` plugin JS, active-route-only plugin CSS, and `GET /` `SHELL_STORE_CACHE` decoupling from `db_stamp` (`495 ms -> < 5 ms`). |
| **`S4d` (`task-345`) & `S6c` (`task-344`)** | Keep-alive `[[ui.pages]]` split panes, inactive `content-visibility`, pause hidden `ResizeObserver`s, active-page-only boot, deferred `hydrateSettings`. | Caps warm-frozen views at `K = 2` LRU with full reactive subscription hibernation (`AbortController` teardown -> `< 64 KB` L1 state) so visiting 10+ plugin pages never grows DOM to `9k+` or listeners to `7k+`; skips no-op resize on unhide; splits `/api/settings` values (`< 8 KB`) from schema docs (`432 KB`). |
| **`S5d` (`task-347`) & `S5e` (`task-355`)** | Abort-safe single-flight GET dedup in `clients/web/core/host/client.ts`; Swarm inline attachment thumbnails + bounded thread/agent prefetch. | Extends thumbnail URLs to Workbench attachment tray, Tasks detail, and `offline_cache.ts:3394` IDB blob caching (never cache multi-MB originals during passive browse); unifies Swarm (`S5e`) and landed Diff (`S7a` / `task-348`) prefetch onto shared `@imp/core/prefetch` budget/abort/cellular governor. |
| **`S6b` (`task-350`) & `S9` (`task-378`, parent `task-318`)** | Virtualized Tasks board lists + `O(N)` revision-tuple diffing; `S9` lands shift-left static/ratchet tightening (`tools/verify/{doctor,perf_ratchet}.sh` + `tools/verify/perf_ratchet.toml`), `clients/web/tests/s2a_state_perf.test.ts` wiring in `tools/verify/test.sh`, and real-server desktop + `4×`-CPU mobile CDP perf/zero-flash/security gates in `packages/workbench/ui/tests/s9_instant_loads_perf_cdp.test.ts`. | Extends virtualization + CSS containment + event delegation to Swarm feed/agents (`792 ms` switch, `38/40` slow scroll frames), generalizes `@imp/core/prefetch` to nav items, channels, threads, tasks, and flywheel rows, and adds `M3.2` 30-plugin scale simulation plus `M3.3`–`M3.4` PromoteTrain & `perf_hygiene` tiers. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 4.3 Net-New Gaps Discovered by This Dive (Not Covered by Any `S1`–`S9` Card)

1.  **Rendering gaps:** (a) Unwired `P0/P1/P2` `createEffectScheduler`
    (`clients/web/core/queue.ts:247`) -> synchronous effect cascades on every
    `MessagePort.onmessage` (`22` idle LoAFs in `15 s`); (b) missing
    `contain: layout style` on feed/message/list/table rows (`38/40` scroll
    frames `> 16.7 ms`, `844.7 ms` `RecalcStyle`); (c) `agents` view building
    `~1,375` elements and `+3,621` per-row listeners synchronously (`792.2 ms`
    LoAF; `325.3 ms` revisit); (d) unbounded hidden-view retention (no LRU
    hibernation past `content-visibility`); (e) warm-reload `CLS = 0.1000` from
    post-paint chrome bar/badge shifts; (f) 4 always-on `infinite` animations
    (`swarm-cat-*`, `swarm-activity-pulse`); (g) `offline_cache.ts` running
    `indexedDB.databases()` sweep during critical boot (`145.2 ms` LoAF); (h)
    incomplete optimistic mutations in Tasks, Flywheel, and Diff.
2.  **Caching & data-plane gaps:** (a) `1.43 MiB` (`1,463,753 B`) monolithic
    `swarm.task_dispatch.state` rewritten 5,144× and fetched/re-fetched by UI;
    (b) 11 unbounded `queryNodes` in `packages/swarm/ui/`, silent `limit` drop
    on
    `orderBy` in `clients/web/core/host/store.ts:62`, unsorted `anyTags` duplicate reads,
    duplicate 27-read boot Snapshot (`8.96 MB` raw), 244 per-message `Edges`
    reads, `5,001`-row `message_reactions` table dump (`reactions.ts:78`),
    redundant `fetchBootstrap` (`shell.ts:5664`), and full-table `Edges` dump
    (`shell.ts:6950`, `1.05 MB` raw × 2); (c) `store_weak_etag` mixing global
    `meta.head_seq` (`clients/web/src/server.rs:1544`) -> `0%` `304` on live Store +
    compute-before-`304` (`server.rs:1656-1696`, `api_agents.rs:812-825`); (d)
    `now_ms` busting `/api/flywheel/health` ETag and missing ETags on
    `/api/{agents,diff/changes,views/classes,attachments/recent}`; (e) `GET /`
    `SHELL_STORE_CACHE` invalidated by every WAL write (`asset_pack.rs:2107`);
    (f) `GET /api/feed` `894-1,224 ms` latency + un-truncated `854.8 KB` channel
    payloads; (g) `state.ts:490` warm-reload fast path defeated when `head_seq`
    moves every `120 ms` (no domain-scoped delta catch-up); (h) `trace_delta`
    consuming `90.2%` of SSE frames unconditionally (`sse.rs:915`); (i)
    `/api/settings` bundling `432 KB` static schema docs with `< 8 KB` live
    values; (j) unbounded L1 memory cache and `14.31 MB`/tour IDB growth; (k)
    zero freshness window on sub-second item/channel/view revisits (re-fetching
    `/api/tasks/{id}`, `/api/models/catalog × 2`, `/api/roles/pools × 2`).
3.  **Prefetching gaps:** (a) Zero shared `@imp/core/prefetch` governor
    (priority, concurrency, abort-on-nav, trajectory/dwell,
    `Save-Data`/cellular, hit-rate telemetry & auto-backoff); (b) zero
    route-chunk + projection prefetch on nav-rail intent; (c) zero
    channel-switcher, inbox/waiting, task row, or flywheel queue intent
    prefetch; (d) zero startup top-K neighbor warming *after* first-idle
    quiescence; (e) zero pagination velocity lookahead on feeds/tables outside
    `S7a` Diff Mode.
4.  **Audit & anti-drift gaps:** `tools/verify/doctor.sh` caps `@imp/core`
    (`114 KiB` gz, L2145), per-module `@imp/{core,components}` (`12 KiB` gz,
    L2144/2198), `<imp-plot>` (`18 KiB` gz, L2172), and packed + `<imp-shell>`
    boot closure (`30 KiB` gz, L3504–3759), and
    `clients/web/tests/invariants{,_cdp}.test.ts` (L3269–3271) gates
    scroll/focus/composer/overflow/XSS — but **zero gates exist** on plugin
    bundle bytes (`5.95 MB` accumulated!), cold request count (`186`), boot
    decoded JSON (`11 MB`), unbounded `POST /api/read` queries, per-view DOM
    nodes/listeners/style-recalc, warm `304` hit rate, CLS, scroll frame times,
    idle CPU/polls, IDB growth, or live PromoteTrain perf deltas.

--------------------------------------------------------------------------------

## 5. Phased Roadmap (`M0` -> `M1` -> `M2` -> `M3`)

Slices are single-concern, file-disjoint, sequenced by **measured ms/KB saved
per line changed**, and preserve a clean kernel boundary (`0` edits to `core/`,
`@imp/core` stays within `114 KiB` main-thread / `118 KiB` total gz, and
`state.js <= 12 KiB` gz). Wait for in-flight
`task-344..347, 349, 350, 355` and multi-tab lock-in to land (or fold directly
where noted) before opening touching slices.

### 5.1 `M0` — Surgical Stop-the-Bleeding Fixes (1–2 Days, `~5-10×` Immediate Gain)

Zero new abstractions; eliminates the biggest live bottlenecks in small,
independently verifiable CLs:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Slice | Title & Concrete Change | Disjoint File Scope | Expected Measured Delta |
|---|---|---|---|
| **`M0.1`** | **Kill the `11 MB` boot `POST /api/read` explosion:** (a) Split `swarm.task_dispatch.state` (`1.43 MiB` / `1,463,753 B`) so the state node stores only compact breaker/cursor metadata (`<= 2 KiB`) and per-task dispatch records live in a bounded table/keyspace; (b) delete `shell.ts:6950` full-table `Edges({src:null,dst:null,kind:null})` (`1.05 MB` raw × 2) and redundant `fetchBootstrap` (`shell.ts:5664`), using feed/thread/task embedded edge summaries + scoped `Edges` reads; (c) in `clients/web/core/host/store.ts:62,195,212`, canonical-sort `tags`/`anyTags`/`excludeTags`, forward `limit` + `order_by` (stop stripping `limit: 16`!), prevent duplicate boot+connect Snapshot firing, and skip `body_omitted` `Node` follow-up reads for unwatched IDs; (d) drop eager unbounded `queryNodes` in `packages/swarm/ui/{index,feed,agents_pet,reactions}.ts` (lazy-hydrate omnibox search on `Cmd+K` open; derive pet mood from `agents` + `chrome_summary`; rely on `/api/feed` embedded reactions instead of `REACTION_QUERY_LIMIT = 5000`). | `packages/swarm/src/task_dispatch.rs`, `clients/web/core/host/store.ts`, `packages/store/src/{backend,sqlite,memory}.rs`, `packages/workbench/ui/shell.ts` (edge/bootstrap deletion only), `packages/swarm/ui/{index,feed,agents_pet,reactions,bus}.ts` | Boot API wire **`1,688 KB -> < 110 KB` (`-93%`)**; decoded JSON **`11.0 MB -> < 350 KB` (`-97%`)**; eliminates `417 ms` boot LoAF and `22` idle `host/store.js` LoAFs; `POST /api/read` sub-reads `335 -> <= 4`. |
| **`M0.2`** | **Rail-badge diet, active-route-only plugin import & `trace_delta` lease gating:** (a) Extend SSE `chrome_summary` with `flywheel_needs_you`, `quota_top` (`{pct, window, health}`), `agents_counts` (`{working, idle, online}`), and `diff_attention`; remove cold-boot `flywheel`/`models`/`tasks` badge fetches (kills `7×/15 s` idle `/api/flywheel/dashboard` poll in `packages/flywheel/ui/index.ts:261-283, 3952` and cold `1,045 ms` `/api/models/catalog` in `packages/models/ui/index.ts:771`), gate `shell.ts:13595-13624` cold `import(entry.entryUrl)` + stylesheet attach to the active page's plugin (sequencing cleanly after `S6c`/`task-344`), and deduplicate `2×` `/api/inbox?kind=tool_access_request` (`approvals.ts:194`); (b) default `/api/events` to `traces=0` and add SharedWorker `trace_subscribe` ref-counting so `clients/web/src/sse.rs:915` emits `trace_delta` only for actively inspected agent/session scopes. | `clients/web/src/sse.rs`, `clients/web/core/host/sse_worker.ts`, `packages/flywheel/ui/index.ts`, `packages/models/ui/index.ts`, `packages/workbench/ui/approvals.ts` (+ 15-line loader gate in `shell.ts:13595-13624` sequenced after `M0.1`/`S6c`) | Idle 15 s bg GETs **`12 -> 0`**, idle SSE frames **`16.8/s -> <= 1.5/s` (`-91%`)**, idle CPU **`21.6% -> < 2%`**; drops `1,045 ms` `/api/models/catalog` + `2.37 MB` (`2,422.1 KB`) raw inactive Ring 1 plugin JS (`flywheel` + `models` + `tasks` + `diff` + `views` + `agents`) from cold `chat` boot. |
| **`M0.3`** | **Fix broken ETags, WAL-busted `GET /`, & wall-clock churn:** (a) Remove `meta.head_seq` from `store_weak_etag` (`clients/web/src/server.rs:1544`), preserving `(store_id, store_uid, viewer_scope, schema_version, content_hash)` (`server.rs:1546` already hashes the full serialized response body) and stripping `as_of_seq` on `/api/waiting` + `now_ms` on `/api/flywheel/health` (emit `X-Imp-Server-Now-Ms` header instead); (b) remove `hit.db_stamp == cur_db` from `load_shell_store_state_cached` (`clients/web/src/asset_pack.rs:2107`), invalidating strictly on `(mvp_epoch, registry_rev, frontend_gen, cfg_stamp_hash)` — bumping `mvp_epoch` immediately on in-process plugin/channel/config writes *and*, for out-of-process CLI SQLite mutations, coupling a bounded `2 s` TTL probe (checked only when `cur_db != hit.checked_db_stamp`) against a single-key `shell_registry_rev` stamp maintained by plugin/channel/config Store commits so external CLI updates surface within `<= 2 s` while heartbeats/messages/traces never invalidate `SHELL_STORE_CACHE`; (c) cache `collect_plugin_model_catalog` (`clients/web/src/api_agents.rs:813`) behind config+model-table rev + pre-check `If-None-Match`; (d) add viewer-scoped weak ETags to `/api/{agents,diff/changes,views/classes,attachments/recent}`. | `clients/web/src/{server,asset_pack,api,api_agents,api_flywheel_health_hot,diff_rpc,views_rpc,api_attachments}.rs` | `GET /` **`495 ms -> < 5 ms`** (`304: 155 ms -> < 1.5 ms`); `/api/models/catalog` **`609 ms -> < 3 ms`**; warm `304` hit rate **`7.7% -> >= 90%`**; warm API wire **`1,406 KB -> < 15 KB`**. |
| **`M0.4`** | **Defer non-critical boot work, lazy-split Workbench chrome & kill warm `0.1000` CLS:** (a) Dynamic-`import()` `./settings` (`261.4 KB`), `./feedback` (`215.1 KB`), and `./omnibox` modal body (`310.3 KB`; keep tiny `< 12 KB` trigger/bar stub) in `packages/workbench/ui/shell.ts:117,177,196`, and split `GET /api/settings?view=values` (`< 8 KB`) from `?view=schema` (`432 KB`, loaded only when Settings opens); (b) move `offline_cache.ts` `indexedDB.databases()` orphan/quota sweep to `requestIdleCallback` (`>= 5 s` post-interactive, kills `145.2 ms` warm LoAF); (c) reserve fixed intrinsic geometry + SSR/L1-seeded rail badges & topbar to reduce warm `CLS` from `0.1000` to `<= 0.005`; (d) wire `?thumb=` tiers in Workbench attachment tray, Tasks detail, and `offline_cache.ts:3394` (coordinates cleanly with `S5e` in Swarm). | `packages/workbench/ui/{shell,offline_cache,omnibox,settings,feedback,topbar,bottombar}.ts`, `packages/tasks/ui/index.ts`, `clients/web/src/api_settings.rs` | Drops **`786.8 KB` raw JS** + **`432 KB` raw settings JSON** off cold `/`; warm CLS **`0.1000 -> <= 0.005`**; scroll blob wire **`3.32 MB -> < 220 KB` (`-93%`)**; IDB post-tour **`14.3 MB -> < 4 MB`**. |
| **`M0.5`** | **Fast `/api/feed` + inline body truncation + CSS row containment:** (a) Profile & index/cache hot first-page `query_channel_feed_with_opts` (`clients/web/src/api_feed.rs:607`) with a per-channel event-invalidated `FeedHeadCache` (modeled on `clients/web/src/tasks_cache.rs`) and cap inline `body` at `16 KiB` (`body_truncated: true`, `body_bytes`, lazy `GET /api/nodes/{id}/body` on expand); (b) add `contain: layout style` (and `content-visibility: auto; contain-intrinsic-block-size: auto <px>` on offscreen feed cards) in `clients/web/components/{feed,message,list,table}.css` and `packages/swarm/ui/{feed,agents}.css`; (c) pause/step-cap infinite ambient animations (`swarm-cat-{bob,tail}`, `swarm-activity-pulse`) and fix `agents` view `792 ms` switch via delegated listeners + incremental/virtualized row render + deduped catalog/pools reads. | `clients/web/src/api_feed.rs`, `clients/web/components/{feed,message,list,table}.css`, `packages/swarm/ui/{feed,agents,agents_pet}.{ts,css}` | `/api/feed` **`894-1,224 ms -> < 8 ms`** (`imp::flywheel` `855 KB -> < 60 KB`); `agents` switch **`792 ms -> < 45 ms`** (revisit **`325 ms -> < 16 ms`**), listeners **`6,770 -> < 800`**; scroll `p95` **`72.6 ms -> <= 12 ms`**. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 5.2 `M1` — Domain-Revision Cache Architecture, Build Packing & Frame Scheduler (3–5 Days)

Turns `M0`'s point fixes into structural guarantees across every route and
plugin:

-   **`M1.1` — Server `DomainRevTable` + `O(1)` Pre-Query `304` + Single-RTT
    `GET /api/boot` (`clients/web/src/{rev_table,server,api_boot,sse}.rs`):** `[planned]`
    Maintain atomic `u64` domain revisions per mounted Store updated directly
    from the Store commit broadcast hook (plus reconciliation when the Store
    tailer observes out-of-process SQLite commits): task commits bump `tasks` (+
    `inbox`/`waiting` when ownership/review/ask state changes); message commits
    in channel `c` bump `feed:c` + `channels` (+ `inbox`/`waiting` on
    mentions/asks); reply edges on `r` bump `thread:r`; agent status transitions
    — *not* timestamp-only heartbeats — bump `agents`; config/plugin writes bump
    `settings` + `models` + `shell`; **viewer-scoped overlay mutations**
    (channel read-marks, mutes, pins, saved/dismissed inbox state, per-user
    preferences in `M2.3`) bump a bounded per-viewer atomic
    `viewer:<principal_hash>:<domain>` component (default `0`) included in that
    viewer's weak ETag
    (`W/"<domain>:<uid>:<viewer>:<domain_rev>:<viewer_rev>:<qhash>"`) and
    viewer-filtered SSE `domain_rev` event — so pre-query `If-None-Match`
    *never* returns a stale `304` after a viewer-local write and *never* busts
    other viewers' caches; heartbeat/trace/dispatch-ledger writes bump *none* of
    the UI read domains. Every conditional GET checks `If-None-Match` against
    `DomainRevTable` *before* `blocking(...)` (`304 p99 <= 2 ms`, `0` SQLite/RPC
    calls). `GET /api/boot?view=&channel=` returns `{ as_of_seq, store_uid,
    schema_version, domain_revs, viewer_revs, chrome_summary, active_seed }` in
    one multiplexed response (`<= 60 KB` gz).
-   **`M1.2` — Unified 3-Tier Client Read-Model Cache with `domain_rev`
    Coherence (`clients/web/core/{state,idb,sw}.ts`,
    `packages/workbench/ui/offline_cache.ts`):** `[planned]` Formalize L1 (sync
    in-memory projection map, hard `16 MB` byte- accounted LRU, `0 ms` frame-0
    lookup) -> L2 (scoped IndexedDB `imp-ui-v2` data `<= 24 MB` + thumb-only
    blobs `<= 32 MB`, `5-15 ms` warm boot) -> L3 (SW CacheStorage for hashed
    immutable JS/CSS/fonts/icons + auth-fenced shell HTML `<= 12 MB`, including
    a dev-safe opt-in/immutable-only cache path when `hot_reload_watching` is
    off in production self-hosting). Wire SSE `domain_rev` frames directly into
    L1/L2: when
    `(held.domain_rev, held.viewer_rev) === (live.domain_rev, live.viewer_rev)`,
    view/channel/ thread/task revisits issue **zero HTTP requests** (instant
    `0`-RTT local read with mathematical freshness); when either live rev
    exceeds held, L1 paints immediately on frame 0 and coalesces one conditional
    background GET through the SharedWorker.
-   **`M1.3` — Per-Plugin Minified Entry Bundles + Lazy Plugin CSS
    (`clients/web/scripts/build_frontend.sh`, `clients/web/src/asset_pack.rs`):** `[planned]`
    Complement or unify with `S3c` (`task-349`): emit deterministic minified +
    source-mapped entry bundles (`@imp/theme`, `@imp/core`,
    `@imp/components-shell`, `@imp/components-extra`, plus one hashed
    `entry.bundle.js` + `style.bundle.css` per plugin) keeping exact importmap
    boundaries and zero third-party runtime deps. Cold `/` loads `<= 6` JS
    chunks (`<= 220 KB` gz vs `157` files / `1,755 KB` gz) and `<= 3` CSS sheets
    (`<= 40 KB` gz vs `10` sheets / `113 KB`); inactive plugin JS and CSS load
    strictly on route activation or `M2.1` intent prefetch.
-   **`M1.4` — Global `P0/P1/P2` Frame Scheduler + 3-State View Hibernation
    (`clients/web/core/{queue,reactive,widgets}.ts`,
    `packages/workbench/ui/{shell,pages}.ts`):** `[planned]` Wire
    `queue.createEffectScheduler()` (`clients/web/core/queue.ts:247`) into Workbench
    runtime: `P0` synchronous user input & optimistic commits; `P1` active-view
    signal effects flushed once per `rAF` with per-entity latest-wins
    coalescing; `P2` L2 IDB checkpoints, offscreen hydration, and prefetch in
    bounded `<= 8 ms` idle slices (yielding via
    `navigator.scheduling?.isInputPending` / `MessageChannel`). Enforce the
    Rex-inspired 3-state page lifecycle (`active` [1] -> `warm-frozen` [max `2`
    LRU: paused watchers/observers/animations, `content-visibility: hidden`,
    zero-relayout unhide when viewport unchanged] -> `hibernated` [DOM freed,
    `< 64 KB` L1 snapshot + scroll offset retained]).

### 5.3 `M2` — Intent Prefetching, Universal Optimistic UX & Mobile Polish (3–5 Days)

-   **`M2.1` — `@imp/core/prefetch` Speculative Prefetch Scheduler
    (`clients/web/core/prefetch.ts`, `<= 3 KiB` stripped-gz):** `[planned]` Single
    shared, plugin-agnostic scheduler integrated with `ImpClient` and the
    SharedWorker semaphore:
    -   **Triggers:** (1) `intent(key, loader, opts)` on pointer enter with
        `80 ms` dwell + pointer-deceleration check (skips fast diagonal sweeps),
        immediate promotion on `pointerdown` (buys `60-120 ms` before `click`
        completes), and `120 ms` keyboard focus dwell (`j`/`k` and `Tab`); (2)
        `lookahead(key, loader)` on scroll approaching `1.5×` viewport of
        list/feed/diff tail (`slice[i+1]`) or adjacent board column; (3)
        `idleWarm(keys)` scheduled `>= 1,500 ms` after boot quiescence to warm
        only the top-3 highest-probability transitions (most-recently-visited
        secondary route chunk + L1 projection, top unread channel, top
        `needs_you` item).
    -   **Hard guards:** Max `1` in-flight prefetch globally (`2` on HTTP/2
        loopback when `0` foreground reads are active); uses lowest semaphore
        priority (yields immediately to any foreground GET or mutation);
        `AbortController` cancels stale intent within `< 1 ms` when focus/route
        changes; skips any key whose L1 `(domain_rev, viewer_rev)` equals latest
        SSE revs (or within `minFreshMs`); sliding-window byte cap
        `<= 256 KB/min`; adaptive backoff if session hit rate `< 20%` after
        `>= 10` prefetches; **hard-disabled** when `document.hidden`,
        `!navigator.onLine`, `navigator.connection?.saveData === true`,
        `effectiveType` in `{'slow-2g','2g'}`, iOS Low Data / Low Power bridge
        hint, or auth is unverified/expired; strictly `GET`/read-only and
        `(instance, principal, store)`-scoped.
-   **`M2.2` — Wire Intent Prefetch Across Workbench, Swarm, Tasks, Flywheel,
    Models, Views & Diff (`packages/*/ui/`):** `[planned]` Nav-rail buttons
    prefetch target plugin `{entry.bundle.js, style.bundle.css}` + primary
    projection on dwell/`pointerdown` (so 1st click paints in `<= 16 ms`);
    channel switcher prefetches hovered channel head; Swarm feed prefetches
    hovered thread root (`<= 30` replies) and agent detail (subsuming `S5e`);
    Tasks board prefetches hovered/focused task detail + linked thread; Flywheel
    prefetches hovered health/finding detail and `health?detail=full` on tab
    intent; Diff Mode migrates landed `S7a` (`task-348`) onto
    `@imp/core/prefetch`.
-   **`M2.3` — Universal Optimistic Mutations & `5 s` Undo
    (`packages/{tasks,flywheel,diff,workbench}/ui/`, `clients/web/core/state.ts`):**
    `[planned]` Route all reversible user mutations through the causal outbox
    overlay (`specs/offline.md` §5): task status/priority/owner/triage/accept/
    dismiss, approval respond, flywheel finding acknowledge/snooze/card, diff
    comment post/resolve, channel mute/pin/read-mark, and settings toggle — all
    commit visually in `<= 16 ms`, queue offline seamlessly, reconcile by
    `clientOpId` + revision without row flicker, and roll back cleanly on `409`
    with an actionable conflict toast.
-   **`M2.4` — Mobile / `WKWebView` & Remote-Tailnet Fast Path
    (`clients/mobile/{ios,src}/`, `packages/workbench/ui/ios_shell_warm.ts`,
    `clients/web/core/prefetch.ts`):** `[planned]` Touch `touchstart` intent promotion
    (with scroll-slop cancel on `touchmove > 8 px`), cellular-aware prefetch
    suppression (bridging iOS `NWPath.isConstrained` /
    `ProcessInfo.isLowPowerModeEnabled` from `clients/mobile/ios/` into the
    `clients/mobile/src/` + `@imp/core/prefetch` runtime), adaptive `backdrop-filter`
    reduction on low-power/software-composited devices, strict `<= 35 MB` JS
    heap + `<= 32 MB` thumbnail-only blob ceiling, and `1`-RTT `GET /api/boot`
    validation under simulated `40 ms` / `120 ms` tailnet RTT + `4×` CPU
    throttling.

### 5.4 `M3` — Permanent Four-Tier Anti-Regression & Anti-Drift Lock-In + Per-Plugin Profiler (2–3 Days)

Ships the full audit stack in §6 (fulfilling `S9` under parent `task-318`:
`M3.1` static `doctor.sh` + `tools/verify/perf_ratchet.toml`; `M3.2` hermetic
`clients/web/tests/perf_budgets_cdp.test.ts` including multi-tab, 40 ms RTT, 4× CPU
mobile, and 30-plugin scale simulation; `M3.3` PromoteTrain canary gate in
`packages/flywheel/src/promote_train.rs:775`; `M3.4` per-plugin runtime profiler
`imp.perf` + scheduled Flywheel `perf_hygiene` HealthSuite in
`packages/flywheel/src/health.rs` with auto-carding via `health_findings.rs`).
Note: `M3.1` ships *early* in parallel with `M0` (ratcheted to current baseline
on day 1 and tightened in every `M0`–`M2` CL so gains can never slip
mid-rollout).

### 5.5 Design Decisions (Accepted 2026-12-24)

All six design decisions (`OD-1`–`OD-6`) were approved by the owner on
2026-12-24 with their recommended default **(A)**.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| ID | Decision | Options | Accepted Decision (2026-12-24) |
|---|---|---|---|
| **`OD-1`** | **JS chunking strategy** | **(A)** Minimal zero-runtime-dep bundling via existing build toolchain into `@imp/{theme,core,components-shell,components-extra}` + 1 minified `entry.bundle.js` per plugin + source maps; **(B)** server-side concat packing only (`S3c`), no minification; **(C)** single monolithic app bundle. | **(A)** — preserves strict plugin ABI, importmap isolation, hot-reload per plugin, and `sync_web.sh` mobile parity while shrinking cold JS `1,755 KB -> <= 220 KB` gz and requests `157 -> <= 6`. (Unifies cleanly with `S3c`.) |
| **`OD-2`** | **Inactive page keep-alive count (`K`)** | **(A)** `K = 2` warm-frozen LRU + L1-retained hibernation for older pages; **(B)** keep all visited pages in DOM with `content-visibility: hidden`; **(C)** `K = 0` (always destroy DOM, rely on L1). | **(A) `K = 2`** (desktop) / **`K = 1`** (mobile) — ping-ponging between a user's 2–3 active views is literally 0-allocation `< 4 ms`, while a 15-plugin session never exceeds `<= 2,500` total nodes or `50 MB` heap. |
| **`OD-3`** | **Production vs hot-reload Service Worker caching** | **(A)** Production (`hot_reload = false`, default for deployed & Tailscale hosts) enables full SW L3 shell + immutable asset cache; dev (`hot_reload = true`) keeps SW off for shell HTML (`clients/web/core/sw.ts:169`) and relies on HTTP immutable asset cache + `< 5 ms` `GET /` `304`; **(B)** enable SW in `hot_reload` mode too. | **(A)** — zero stale-shell hazard during live UI hacking, instant `0`-ms offline-capable shell in production and PWA/Tailscale use; enforce `hot_reload = false` on non-dev production launches. |
| **`OD-4`** | **Default `trace_delta` streaming policy** | **(A)** Strict opt-in lease (`traces=0` default; full thoughts/tool calls stream only for inspected agent/session; compact 1-line `active_form` throttled `<= 1 Hz` in agent summary); **(B)** always stream coalesced `trace_delta` at `1 Hz` for all 20+ agents. | **(A)** — cuts `90.2%` of idle SSE traffic immediately while keeping full-fidelity real-time thought/tool streaming the instant an agent/trace pane opens. |
| **`OD-5`** | **Inline feed/node body cap** | **(A)** `16 KiB` inline (matching `S1b`'s `MAX_NODE_PUT_INLINE_BODY_BYTES`) + lossless lazy expand via `/api/nodes/{id}/body`; **(B)** `64 KiB` inline. | **(A) `16 KiB`** — matches `S1b`, renders 99%+ of messages in full on frame 0, and bounds a 75-message feed page strictly below `128 KiB` raw even with multi-hundred-KB logs. |
| **`OD-6`** | **Ratchet tightening policy (`tools/verify/perf_ratchet.toml`)** | **(A)** Hard block on any ceiling breach; auto-tighten ratchets when a metric improves by `>= 10%` (keeping `5%` noise headroom on timings, `0%` on deterministic counts/bytes); raising any ceiling requires an explicit `[ratchet-waiver]` reason + owner approval (mirroring `clients/web/tests/invariants*.test.ts` write-guard in `tools/verify/doctor.sh:475-477, 761-804`); **(B)** advisory warnings on timing budgets. | **(A)** — deterministic counts/bytes (`0%` slack) in `doctor.sh` + hermetic CDP, timing ratchets with `5%` headroom in PromoteTrain + Flywheel `perf_hygiene`. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 6. Permanent Anti-Regression & Anti-Drift Audits

Preventing a single `+500 ms` regression is easy; preventing **slow
accumulation** (30 plugins each adding `40 KB` of JS, 1 eager boot query, 120
DOM nodes, 1 `:has()` rule, and 1 background poll over six months) requires
**cold-route monotonic ratchets + per-plugin isolation budgets** across four
enforcement tiers. All thresholds live in a single machine-readable
`tools/verify/perf_ratchet.toml` (companion to `tools/verify/arch_ratchet.toml`,
protected by the same pending-change owner-waiver guard as
`clients/web/tests/invariants*.test.ts` in `tools/verify/doctor.sh:475-477, 761-804`).

### 6.1 Tier 1 — Static Pre-Commit & CI Gate (`tools/verify/doctor.sh --ui-only`, `< 3 s`, Deterministic, `0%` Flake)

Blocks every violating commit/CL before review:

1.  **Cold-route + per-plugin byte ratchets (closes the `5.95 MB` blind spot):**
    -   Existing `@imp/core <= 114 KiB` main-thread gz (`<= 118 KiB` total incl.
        `host/sse_worker.js`), per-module `<= 12 KiB` gz (incl. `state.js`),
        `<imp-plot> <= 18 KiB` gz, and packed + `<imp-shell>` boot closure
        `<= 30 KiB` gz (`tools/verify/doctor.sh`) retained, alongside zero-cap
        bans
        on full-store `Edges` dumps and static `settings`/`feedback` imports in
        `boot.ts`/`shell.ts` (`tools/verify/perf_ratchet.sh`).
    -   **New:** Cold `/` route static+preload JS closure `<= 220 KiB` gz
        (ratcheted monotonically in `perf_ratchet.toml`); cold `/` CSS closure
        `<= 40 KiB` gz; `<= 6` `<link rel="modulepreload">` entries; per-plugin
        `ui/dist` entry closure `<= 60 KiB` gz (lazy secondary chunks
        `<= 80 KiB` gz; new plugins and lazy pages add `0 B` to cold `/`).
        **Total workspace `ui + packages/*/ui` shipped JS**
        (`workspace_js_gz_bytes`, packed wire chunks matching `pack_ui_chunks` +
        `pack_plugin_chunks` when ESM packing is enabled, or per-file sum
        unpacked) is reported as informational telemetry (`--json`, `-v`) with
        no repo-wide ceiling so independent lazy UI features are gated strictly
        by cold `/`, per-plugin entry, and per-lazy-chunk budgets.
2.  **Structural anti-pattern bans across `clients/web/` and `packages/*/ui/`:**
    -   Forbid static imports of lazy modules (`settings`, `feedback`, `omnibox`
        body, inactive plugin entries) from `boot.ts` / `shell.ts`.
    -   Forbid unbounded Store reads in UI TS: `Edges` with both `src: null` and
        `dst: null`; `state.query({ kind: 'nodes' | 'table', ... })` without an
        explicit bounded `limit <= 200`; `REACTION_QUERY_LIMIT > 200`.
    -   Forbid plugin subscriptions to raw global `sync.lastSeq` and forbid raw
        `setInterval` network polling (`fetch`/`client.get`) in plugin UIs.
    -   Forbid `registerWorkbenchPlugin` / nav-badge initializers from calling
        `fetch` / `client.get` / `state.query` (badges read `chrome_summary`
        declaratively via `plugin.toml` `[[ui.pages]]` `badge_key`).
    -   Forbid unthumbnailed `/api/blobs/${id}` `<img src>` assignments outside
        explicit lightbox/download handlers, and forbid missing `width`/`height`
        or `aspect-ratio` on `<img>`/`<video>`.
    -   Forbid missing `contain: layout style` on virtualized/repeated row
        classes (`.imp-feed-item`, `.imp-message`, `.imp-list-row`,
        `.imp-table-row`, `.swarm-msg`, `.swarm-agent-row`, `.tasks-row`).
    -   Forbid unbounded `animation: ... infinite` outside explicit
        `[data-busy='true']` / `:focus-visible` selectors and without a
        `prefers-reduced-motion: reduce` pause rule; forbid layout-triggering
        animated properties (`width`, `height`, `top`, `left`, `margin`,
        `padding`).
    -   Forbid forced-synchronous-layout reads (`offsetHeight`, `scrollHeight`,
        `getBoundingClientRect`, `getComputedStyle`) inside scroll handlers or
        interleaved after DOM writes in the same loop.
    -   Forbid new `GET /api/*` routes in `clients/web/src/` returning JSON without
        either a `DomainRevTable` conditional `ETag` helper or an explicit
        allowlisted `no_store_json` annotation (for auth/nonce/one-shot routes).

### 6.2 Tier 2 — Hermetic Chrome CDP Budget Suite (`clients/web/tests/perf_budgets_cdp.test.ts`, CI-Blocking)

Runs against a deterministic seeded SQLite Store (**realistic scale fixture:**
`2,000` messages across `8` channels incl. `5` `> 100 KiB` bodies and `20` image
blobs, `500` tasks, `30` agents, `5,000` edges, `1,000` reactions, plus a live
synthetic writer emitting `10` heartbeats/s + `20` `trace_delta`/s):

1.  **Cold & warm `/` budget oracle:** Asserts exact deterministic ceilings on
    request count (`<= 16`), API count (`<= 3`), boot decoded JSON
    (`<= 240 KB`), duplicate GETs (`0`), `POST /api/read` sub-reads (`<= 4`),
    warm `304` or `0`-GET ratio (`>= 95%`), warm API wire (`<= 8 KB`),
    `CLS <= 0.005`, skeleton/empty/`Clear filter` flash frames (`0`), FCP, and
    TBT.
2.  **Full view/channel/thread/task tour + hibernation leak oracle:** Visits all
    registered views twice + 3 channels + 3 threads + 3 tasks, forces V8 GC
    (`HeapProfiler.collectGarbage`), and asserts per-view `2×rAF <= 16 ms`
    (revisit), `RecalcStyle + Layout <= 12 ms`, live DOM elements `<= 1,500`,
    `JSEventListeners <= 800`, post-tour Blink `Nodes` delta `<= +25%`, JS heap
    `<= 50 MB`, and IDB `<= 24 MB` data.
3.  **30-plugin scale-invariance oracle (kills death-by-a-thousand-cuts):**
    Registers `30` synthetic `[[ui.pages]]` plugins alongside first-party
    plugins and asserts cold `/` JS bytes, cold `/` API requests, cold `/` DOM
    nodes (excluding the bounded nav overflow menu), and `15 s` idle CPU are
    **`O(1)` — identical within `<= 2%` to an 8-plugin workspace**.
4.  **Sustained scroll + `10 s` live-churn idle oracle:** Asserts `p95 <= 12 ms`
    over 60 scroll frames, `0` unthumbnailed blob GETs, and during `10 s` of
    `10/s` heartbeat + `20/s` trace churn: `0` background HTTP GETs, `0`
    `trace_delta` frames when no trace pane is open, `0` LoAFs, and
    `TaskDuration <= 100 ms`.
5.  **Multi-tab (`N = 6`), remote-Tailnet (`40 ms` RTT / `20 Mbps`), & mobile
    (`443×862`, `4×` CPU, `Save-Data: on`) oracles:** Asserts `1` SSE + `<= 4`
    concurrent origin reads across 6 tabs, `0` cross-tab duplicate GETs,
    `<= 250 ms` cross-tab sign-out cache purge, `0` prefetches under
    `Save-Data: on`, `>= 1` cancelled prefetch on rapid hover-away (`< 1 ms`),
    and mobile warm FCP `<= 300 ms` / TBT `<= 150 ms`.

### 6.3 Tier 3 — Live PromoteTrain Canary Gate (`packages/flywheel/src/promote_train.rs:775`)

Extends `verify_canary_rev` before swapping live `:7700` to any candidate build:
runs a `<= 20 s` read-only headless CDP + HTTP `304` smoke against the candidate
canary port serving a read-only snapshot of the real user Store
(`schema_version` and real data distribution — catching pathological real-world
rows like the `1.43 MiB` / `1,463,753 B` state node that synthetic fixtures
miss!). Fails closed and auto-rolls back promotion if any hard invariant
(`INV-PERF-*`) breaches or if p50 warm reload, view switch, hot-GET latency, DOM
count, or idle `TaskDuration` regresses `> 15%` (and `> 10 ms` / `> 16 KB`
absolute floor) vs the rolling 7-promotion baseline.

### 6.4 Tier 4 — Continuous Flywheel `perf_hygiene` Anti-Drift Sweep (`packages/flywheel/src/health.rs`)

Plugs directly into existing `HealthSuiteConfig`
(`HEALTH_REPORT_SCHEMA_VERSION = 1`, `RATCHET_FILE_SCHEMA_VERSION = 1`,
`MetricDirection::Down`,
`packages/flywheel/src/health.rs:49-59, 108-111, 177-210`) — **zero new daemon
infrastructure**:

1.  **Scheduled 6-hour & post-land sweep:** Emits 18 typed `HealthMetric`s into
    `flywheel_health_snapshot` nodes (cold/warm FCP, TBT, CLS, boot JS/CSS/API
    KB, `304` hit rate, per-view `2×rAF` & DOM/listeners, idle CPU %, IDB MB,
    `store.db` largest state/message node KB, hot endpoint p95 ms, prefetch hit
    rate & wasted KB, and top-3 heaviest plugins from `imp.perf`).
2.  **CUSUM / 14-day rolling drift detector:** Catches gradual `+1-2%/day` creep
    even before a hard ceiling trips — when the 14-day rolling median drifts
    `> +10%` from the 14-day low watermark without a waiver, emits a `P2`
    `HealthViolation` naming the exact contributing plugin/endpoint/file and
    auto-files one deduplicated `task-fw-*` Flywheel card via
    `packages/flywheel/src/health_findings.rs`.
3.  **One-way auto-ratchet proposer:** Whenever 5 consecutive clean sweeps sit
    `>= 10%` below a `perf_ratchet.toml` ceiling, `perf_hygiene` proposes a
    tightening patch locking in the new floor permanently.

--------------------------------------------------------------------------------

## 7. Must-Handle Edge Cases & Non-Goals

### Must-Handle Edge Cases

1.  **Auth-scope isolation & cross-tab sign-out/401 purge:** Every L1 map key,
    L2 IDB database (`imp-ui-v2:<instanceId>:<principalHash>:<storeId>`), SW
    CacheStorage shell entry, SharedWorker coalescer/cache key, server weak
    `ETag` (`viewer_scope`), and `@imp/core/prefetch` in-flight slot is keyed by
    `(origin, instanceId, principalScope, storeId)`. On sign-out, principal
    switch, `401` refresh failure, or `store_uid` rotation: abort all in-flight
    reads/prefetches immediately, wipe L1 + L2 + SW caches, broadcast cross-tab
    `AUTH_PURGED` (`clients/web/core/idb.ts:141` `onCrossTabPurge` +
    `clients/web/core/sw.ts:170`), and render logged-out state across all tabs in
    `<= 250 ms` (`0` stale bytes surviving in memory, IDB, SW, `bfcache`, or
    prefetch queue).
2.  **SWR vs authoritative server conflicts & deletion tombstones:** Frame-0 L1
    paint carries `(domain_rev, viewer_rev)` and optimistic outbox overlays
    layered *above* confirmed cache state (`confirmed + pending_ops`). Incoming
    responses apply only if
    `resp.domain_rev >= held.domain_rev && resp.viewer_rev >= held.viewer_rev`
    (prevents out-of-order stale overwrites, matching Rex
    `reference/api.md:1783`). Optimistic mutations carry `clientOpId` + base
    version/revision: on `2xx` they collapse seamlessly with zero double-render;
    on `409` or `404` (deleted entity) only that op reverts, a tombstone evicts
    the deleted entity from L1/L2 + detail LRU, and user draft text is restored
    intact; on offline/`5xx` the op persists in the durable outbox with visible
    `Queued` status. Never display a green `Live` badge while rendering
    unverified L1/L2 cache or while SSE is disconnected.
3.  **Prefetch waste, cancellation races & mobile/cellular constraints:** Rapid
    pointer sweep across 6 nav buttons or `j`/`k` key-repeat across 30 task rows
    must trigger `0` network requests (80/120 ms dwell gate); hovering item A
    then clicking item B aborts A in `< 1 ms` and frees its semaphore slot
    immediately without poisoning A's cache entry; if a foreground click hits a
    URL *already* in-flight as a prefetch, it **attaches to and promotes** the
    in-flight promise rather than aborting and re-issuing it (`0` double-fetch);
    `Save-Data`, `2g`/`slow-2g`, cellular low-data, iOS Low Power / memory
    warning (`S8`), hidden tab, offline, and `< 20%` hit-rate sessions issue `0`
    prefetches; server load stays bounded (`<= 1` prefetch across all tabs in
    the SharedWorker).
4.  **Multi-tab `SharedWorker` coherence, tab crash & `WKWebView` fallback:**
    Tabs share 1 SSE stream, 1 `DomainRevTable` mirror, and 1 `<= 4`-slot
    priority read coalescer (`P0` active-tab foreground > `P1` active-tab SWR >
    `P2` active-tab prefetch; hidden tabs `0` network reads). Per-caller
    `AbortSignal` cancels the underlying origin `fetch` *only* when the last
    attached caller aborts; errors never stick in the coalescer; dead tabs are
    reaped via Web Locks / port heartbeat so a crashed tab cannot leak a
    `trace_delta` lease or semaphore slot. Safari / iOS `WKWebView` (no
    `SharedWorker`) falls back transparently to the identical in-tab priority
    coalescer + `BroadcastChannel` purge/rev sync.
5.  **Strict plugin boundary & `@imp/core` discipline:** `@imp/core/prefetch`
    (`<= 3 KiB` gz) and scheduler/lifecycle hooks are 100% generic (zero plugin
    names, route IDs, or `/api/{feed,tasks,flywheel,...}` strings in
    `clients/web/core/`); `core/` Rust crate gets `0` LOC; `DomainRevTable` keys support
    `plugin:<name>:<scope>` so third-party/OOP plugins participate without
    modifying `clients/web/src/` core tables; a misbehaving Ring 2/3 sandboxed
    `<imp-frame>` widget stays process/frame-isolated and subject to per-plugin
    `imp.perf` violation flags.
6.  **30+ plugin accumulation & long-lived Store growth (`100k+` messages,
    `10k+` tasks, `50k+` edges):** Declarative `plugin.toml` `[[ui.pages]]`
    metadata (`label`, `icon`, `order`, `badge_key`, `entry`, `style`) renders
    nav chrome and badges with `0 B` of inactive plugin JS/CSS loaded; every UI
    read is cursor-paginated + inline-size-capped (`<= 16 KiB`/item,
    `<= 128 KiB`/page); L1/L2/SW caches enforce hard byte-accounted LRU
    eviction; and the Tier-2 30-plugin test + Tier-4 CUSUM drift sweep enforce
    `O(1)` boot and idle cost regardless of plugin count or Store age.
7.  **Hot-reload, schema migration & version skew:** Bumping `ui_version` or
    `schema_version` invalidates stale L3 bundles and upgrades/clears
    incompatible L2 projections cleanly without blank frames, preserving unsent
    outbox mutations (`specs/offline.md` §5–§6); `GET /` `SHELL_STORE_CACHE`
    invalidates within one watcher tick on `frontend_gen` or `mvp_epoch` change
    (and within `<= 2 s` on out-of-process CLI `shell_registry_rev` commits).

### Non-Goals

-   **No production code edits in this spec commit** — runtime implementation
    lands in disjoint `M0`–`M2` slices under the accepted `OD-1`–`OD-6 = (A)`
    defaults (with `M3.1` Day-1 static ratchets in
    `tools/verify/perf_ratchet.toml`
    and `tools/verify/perf_ratchet.sh`).
-   **No custom binary WebSocket wire protocol, GraphQL layer, or full client
    CRDT/SQLite-in-WASM replica** — HTTP/2 + SSE + domain-revision-gated JSON
    projections + bounded L1/L2/L3 caches + causal outbox deliver `<= 16 ms`
    local UX at a fraction of the complexity and bundle cost (mobile's native
    bundled sample Store remains scoped to `specs/mobile-native.md`).
-   **No framework rewrite, no third-party runtime dependencies, and no SSR
    full-page hydration framework** — builds directly on `@imp/core` signals,
    `queue.ts`, `state.ts`, `idb.ts`, `sw.ts`, `virtual.ts`, and Web Components.
-   **No relaxation of auth, CSP, `DoorClass`, or concentric-trust-ring
    boundaries** — never cache across principals, never optimistically execute
    `irreversible` doors, and never prefetch mutating endpoints.
-   **No visual redesign or feature expansion** — perceived speed, frame
    stability, bandwidth/CPU efficiency, and structural anti-drift enforcement
    only.
