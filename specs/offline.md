---
title: Offline UI Read-Through Cache and Durable Write Queue
status: active
summary: Read-through UI cache and durable causal offline write queue.
updated: 2026-12-30
---

# Offline UI Read-Through Cache and Durable Write Queue

Living contract for making the Impromptu UI boot, render, stay interactive, and
queue user writes with zero network connectivity across desktop browsers,
installed mobile PWAs, and native mobile Zone B WebViews. Model execution
remains server-side; queued writes commit and wake agents normally on reconnect.

Pair with `clients/web/SPEC.md`, [`mobile-native.md`](mobile-native.md), and
[`tasks.md`](tasks.md).

## 1. Goals, Architecture & Non-Goals

The server `store.db` stays the single source of truth. Rather than adding a
parallel cache or sync engine, this spec wires and minimally extends the
primitives already in `clients/web/core/`, `clients/web/src/`, and `packages/store/`, and removes
duplicate Workbench-only persistence:

1.  **Three-layer read-through cache:** (a) atomic `ui_version`-pinned app-shell
    and static-asset precache via `/sw.js` on browsers/PWAs/Android and
    `WKWebsiteDataStore` HTTP-cache warming + `.returnCacheDataDontLoad` cold
    boot on native iOS `WKWebView` (§4.1), (b) partitioned IndexedDB Store cache
    with a `<= 512 KiB` CRC32 fast-boot snapshot, stale-while-revalidate (SWR)
    SSE cursor catch-up, bounded cursor-keyed page cache, and content-addressed
    blob LRU, and (c) non-blanking offline behavior across every view.
2.  **One durable causal write queue:** extend `createState`'s existing
    `remote | pending | local` strata and `OutboxEntry` DAG with a domain-free
    `action` envelope, pinned staged blobs, same-frame IndexedDB persistence,
    edit/cancel before flush, strict single-leader Web Locks draining,
    `/api/ops/{client_op_id}` probing before retry, and CAS conflict pausing
    (`Needs review`).
3.  **Strict isolation and safety:** partition every browser-side store by
    `(instance_id, principalHash, storeId)` (inside per-`pairing_id` WebView
    partitions on mobile), disable destructive/admin/auth actions offline,
    exempt drafts, outbox rows, and staged blobs from LRU eviction, and wipe
    IndexedDB, Service Worker caches, and (on native mobile) the per-pairing
    WebView data store atomically on sign-out or disconnect.

**Non-goals:**

-   No CRDTs, peer-to-peer sync, client-side SQLite, or on-device model runs.
-   No edits to protected `core/` or `imp/` roots, and no domain types inside
    `clients/web/core/`.
-   No offline queueing of irreversible, admin, server-config, or live
    agent-lifecycle actions (§6.1).
-   No duplicate Service Worker cache for `/api/*` or `/api/blobs/*`; IndexedDB
    owns all authenticated data so iOS `WKWebView` (no SW) shares one path.

**Bundle-budget constraint:** `tools/verify/doctor.sh` enforces
`CORE_MODULE_BUDGET_GZ = 12 KiB` per `@imp/core` module (including
`clients/web/core/dist/state.js`), `CORE_MAIN_THREAD_BUDGET_GZ = 116 KiB` for the
main-thread `@imp/core` bundle (excluding `host/sse_worker.js`, `sw.js`,
`plot_math.js`, and `transports/memory.js`), `CORE_TOTAL_BUDGET_GZ = 124 KiB`
total across all 29 modules (raised from `108 KiB` to `114 KiB` in M2.1
alongside the `clients/web/core/state_ops.ts` helper split, to `118 KiB` for the
dedicated `SharedWorker` read-fetch coalescer, SSE `chrome_summary` delta
channel, and redacted plugin `sync`, and to `122 KiB` for shared
`@imp/core/commands`), and `30 KiB` for `PACKED_BOOT_MAX_GZ` and
`SHELL_BOOT_MAX_GZ`. `tools/verify/perf_ratchet.sh` adds zero-tolerance static
guards on lazy `settings`/`feedback` splitting and zero full-store `Edges`
dumps, while `clients/web/tests/s2a_state_perf.test.ts` and
`packages/workbench/ui/tests/s9_instant_loads_perf_cdp.test.ts` enforce
10k-node hydration (`<= 15 ms`), single-delta (`<= 3 ms`), and
`encodeBootSnapshot` (`<= 10 ms`) budgets, viewer-scoped private `ETag`/`304` +
`Vary: Cookie`, auth-fenced `bfcache` `GET /` (`private, max-age=0,
must-revalidate`), active `/sw.js` `navigationPreload` with `0` `/api/*` cache
entries and per-client `ui_version` pinning, `<= 100 ms` sign-out/`401`/
`BroadcastChannel` wipes, `outbox`/`drafts`/`staged`-blob preservation across
`schemaVersion` bumps and `QuotaExceededError`, 4-way cold/empty/filtered-empty/
cached UI states, and Ring 2/3 `<imp-frame>` isolation. Both
`clients/web/core/dist/state.js` (`12,095 B` of `12,288 B` at audit; `idb.js` is
`6,086 B`) and cumulative `@imp/core` (`110,467 B` of `110,592 B` at audit) sit
right at their ceilings with near-zero headroom. Keep new `clients/web/core/` code
minimal, place non-core page/blob orchestration in plugin helpers, and trim or
explicitly re-budget `clients/web/SPEC.md` and `tools/verify/doctor.sh` (e.g., splitting
outbox/cache helpers into a sibling module) before growing `state.ts` or
`@imp/core`.

## 2. Baseline Audit & Gaps

Every item below reflects the current repository and lists the exact gap closed
by M1–M3.

### 2.1 `clients/web/core/`

-   **`clients/web/core/idb.ts`:** Implements `createIdbStorage`
    (`IDB_PREFIX = 'imp-ui-v1'`, DB v1 with `meta`, `local`, `boot_snapshot`,
    `outbox`, and `records` indexed by `'c'` on `collection`; defaults
    `maxRecords = 10_000`, `maxBytes = 26_214_400` / 25 MiB,
    `openTimeoutMs = 2_500`), `encodeBootSnapshot` / `decodeBootSnapshot`
    (`MAX_BOOT_SNAPSHOT_BYTES = 524_288`, magic `0x31504d49` + CRC32),
    `purgeAll` (`<= 100 ms` bounded), `onCrossTabPurge`, and `createLeaderLock`
    (`DEFAULT_LEADER_TIMEOUT_MS = 5_000`, Web Locks with `localStorage` 4 s
    lease + `BroadcastChannel` fallback). *Gaps:*
    `formatIdbName(principalHash, storeId)` lacks `instanceId`; no `pages`,
    `blobs`, or `drafts` object stores; no `purgeInstance(instanceId)`
    (`purgeAll` calls global `sessionStorage.clear()`); `saveCheckpoint` runs
    `rs.clear()` (unsafe before full `records` hydration); quota fallback step 2
    clears pinned `records`; `encodeBootSnapshot` slices `nodes` then `rows`
    then `edges` without recency or active-view priority; the internal `write`
    helper awaits `conn()` even when `db` is already open; `createLeaderLock`
    uses the unscoped `imp-ui-v1:lock:` prefix.
-   **`clients/web/core/state.ts`:** Implements `createState` over
    `remote | pending | local` strata, `QueryCompleteness`
    (`loading | partial-cache | stale-offline | complete`), `OutboxEntry`
    (`queued | inflight | acked | conflict | failed | unknown`), UUIDv7 minting,
    `dependsOn` cycle check (`E_CYCLE_DEP`), `E_OFFLINE_ONE_WAY`,
    `E_OUTBOX_FULL` (10,000), full-jitter backoff (`retryBaseMs = 250`, cap 30
    s), `reconnectMaskMs = 2_000`, `gapHoldMs = 500`,
    `checkpointDebounceMs = 1_000`, 3-way disjoint field/tag auto-rebase
    (`s.rb < 2`), `resolveConflict`, `checkUnknown`, `retryUnknown`,
    `dismissOp`, and `retire()` holding `acked` rows until SSE `seq >= ackSeq`
    or `echoedOpIds` matches. *Gaps:* (1) never passes `viewId` to
    `storage.load()` or calls `saveBootSnapshot`; (2) `schemaVersion` defaults
    to `1`, so reloading against a server with `schemaVersion > 1` treats cached
    `meta` as stale and wipes it; (3) `kick()` falls back to running `drain()`
    *without* the lock on `TimeoutError` when `cfg.locks` is omitted, and names
    the lock `imp-ob:${storeId}` and channel `imp-state:${storeId}` without
    `instanceId`/`principalHash`; (4) `two-way` ops reloaded as `inflight` or
    retried after a mid-flight drop re-POST without calling `probeOp` first; (5)
    `dismissOp` rejects `queued` ops and there is no `editQueued` or
    `cancelQueued`; (6) `mutate()` requires non-empty `ops`, has no generic
    `action` hook, and waits for server settlement; (7) passing explicit
    `preconditions: []` disables queued-op coalescing, while `age > 864e5` (24
    h) auto-injects CAS preconditions even on additive ops; (8) `SyncStatus`
    lacks `lastSyncedAt`, `failedCount`, and `storageDegraded`; (9) `lQ` checks
    global `en.size` for `has` and returns `partial-cache` when `!has` and
    `offline`.
-   **`clients/web/core/sw.ts`:** Implements `createSwController`,
    `registerServiceWorker`, and `purgeServiceWorkerCaches`
    (`SW_CACHE_PREFIX = 'imp-sw-v1:'`, `ver:<uiVersion>`, `imm`,
    `/__imp_sw_meta__`, atomic `PRECACHE_VERSION`, `ACTIVATE_VERSION`,
    `RELEASE_CLIENT`, `PURGE_AUTH`, `CLEAR_CACHES`, `UPDATE_READY`,
    `AUTH_PURGED`). *Gaps:* never registered by Workbench; `okRes()` rejects
    `no-store` and `private` (blocking both `GET /` and `/plugin-assets/*`);
    `IMM_RE` and `DENY_RE` ignore `base_path`; cache prefix lacks `instanceId`;
    `navigate` awaits `fetch(req)` with no timeout and falls back to the cached
    shell even on `401`/`403` responses; `precache()` fetches all URLs
    concurrently with `cache: 'reload'` without reusing unchanged hashed assets;
    `init()` picks `active` solely by max timestamp `t` (no explicit
    `active | staged` flag); `imm` is never pruned by `sweep()`.
-   **`clients/web/core/transports/{store,sse_worker}.ts` & `ImpClient`:**
    `createStoreTransport` multiplexes `GET /api/events` via `SharedWorker`
    (`name: 'imp-sse-v2'`, `createSseMuxHub`, `formatCursorVector`,
    `buildEventsUrl`, `probeAuthStatus`) or `direct` `EventSource`, calls
    `POST /api/read`, `POST /api/commit`, and `GET /api/ops/{client_op_id}`
    (`probeOp`), and validates IDs with `isValidClientOpId`
    (`/^(?!\.\.?$)[\w.:-]{1,128}$/`). `clients/web/core/host/client.ts` (`ImpClient`,
    [`mobile-native.md`](mobile-native.md) §3.2) has **not** landed yet; M1–M3
    accept an optional `ImpClient` (using `resolveUrl`, `fetch`, `openSse`, and
    `fetchBlobObjectUrl`) and default to injected `fetch` + `baseUrl` until it
    lands, with `SharedWorker` named `imp-sse-v2:${instanceId}` and
    `useSharedWorker: false` inside mobile WebViews.
-   **`clients/web/core/dispatch.ts` & `format.ts`:** `mintClientOpId` and
    `formatRelativeTime` / `formatBytes` already exist and are reused directly.

### 2.2 `clients/web/src/` & `packages/store/`

-   **Shell, assets & `/sw.js` (`asset_pack.rs`, `server.rs`):** `handle_hello`
    (`GET /.well-known/impromptu`, `GET /api/hello`, auth-exempt) exposes
    `instance_id`, `ui_version`, `asset_manifest_hash`, `schema_version`,
    `min_client_schema`, `base_path`, and `limits` (`max_blob_bytes`,
    `sse_max_gap`). `handle_shell` (`GET /`) sets
    `Cache-Control: no-store, no-cache, must-revalidate`, a per-request 128-bit
    `CspNonce` (`build_v2_shell_csp` already allows
    `img-src 'self' data: blob:`), `imp-asset-manifest`, `imp-ui-build-id`,
    `imp-user-name`, and inline `#imp-mvp-plugins`. `handle_immutable_ui_asset`
    (`/assets/*`, auth-exempt) sends `public, max-age=31536000, immutable`;
    `handle_immutable_plugin_asset` (`/plugin-assets/*`, authenticated) sends
    `private, max-age=31536000, immutable`. `read_service_worker` serves
    `/sw.js` with `no-store, no-cache, must-revalidate` and
    `Service-Worker-Allowed: <base_path>/`. *Gaps:* no cacheable
    `GET /shell.html`; `render_shell_html` omits `imp-instance-id`,
    `imp-base-path`, `imp-schema-version`, and `imp-hot-reload` meta tags;
    `read_service_worker` substitutes `asset_manifest_hash` instead of
    `ui_build_id` (missing plugin-only changes) and does not inject
    `instance_id`/`base_path`; `GET /api/mvp/plugins` (`handle_mvp_plugins`)
    omits transitive `ui/dist/*.js` and `ui_assets` precache URLs; themed icons
    (`server.rs`) emit `Cache-Control: no-cache` + `ETag` even with
    `?v=<logo_v>`; `/manifest.webmanifest` (`hot_reload.rs`) emits `no-store`
    with `Vary: Cookie, Sec-CH-Prefers-Color-Scheme` (`server.rs`); and
    standalone `handle_get_plugin_widget` (`api_ops.rs`) emits `no-store`.
-   **Feed & threads (`api_feed.rs`, `api_threads.rs`):** There is **no**
    singular `GET /api/thread` route. `GET /api/feed` (`handle_get_feed`) serves
    both channels (`?channel=`) and threads (`?thread_root_id=`) with
    `(before_ts, before_id)` cursors (`DEFAULT_CHANNEL_LIMIT = 75`,
    `DEFAULT_THREAD_LIMIT = 75`, `MAX_FEED_LIMIT = 100`,
    `MAX_THREAD_DESCENDANTS = 2000`). `api_threads.rs` serves
    `GET /api/threads/branches`, `GET /api/threads/{id}/lineage`, and
    `POST /api/threads/{id}/fork` (CAS `expected_parent_version`).
-   **Blobs (`api_blobs.rs`, `packages/services/src/blobs.rs`):**
    `POST /api/blobs?filename=` stores SHA-256 content-addressed bytes at
    `<state_dir>/blobs/<sha256>` plus pointer node `blob:<sha256>`
    (`MAX_BLOB_BYTES = DEFAULT_MAX_BLOB_BYTES = 2 MiB`,
    `MAX_BLOB_BODY_LIMIT = 4 MiB`), returning `201` (new) or `200` (existing).
    `GET /api/blobs/{id}` serves safe inline images directly and non-images as
    `application/octet-stream` with `Content-Disposition: attachment` and
    `Content-Security-Policy: sandbox`. *Gap:* `handle_get_blob` sends
    `public, max-age=31536000, immutable`; change to
    `private, max-age=31536000, immutable` per
    [`mobile-native.md`](mobile-native.md) §3.2.
-   **Commits, dedup & op probing (`api.rs`, `api_ops.rs`, `sse.rs`,
    `packages/store/src/{backend,store}.rs`):** `POST /api/commit`
    (`handle_post_commit`) checks `Store::lookup_commit_dedupe` and commits via
    `Store::commit_with_meta`, returning `409 E_IDEMPOTENCY_MISMATCH` on payload
    mismatch and `409 E_CAS_CONFLICT`
    (`{ seq, store_uid, server_version, server_record }`) via
    `build_cas_conflict_body`. Retention is `OP_DEDUPE_TTL_MS = 7 days`,
    `OP_DEDUPE_MAX_ROWS = 50_000`, `OP_DEDUPE_MAX_OUTCOME_BYTES = 64 KiB`,
    `MAX_CLIENT_OP_ID_LEN = 128`. `GET /api/ops/{client_op_id}`
    (`handle_get_op_status`) calls caller-scoped `Store::op_status` (resolving
    prior-boot `pending` to `unknown`; `404 E_OP_NOT_FOUND` when absent).
    `Store::{reserve_op, complete_op, fail_op_unknown}` already implement
    2-phase `boot_id`-leased dedup. SSE `DEFAULT_SSE_RESYNC_MAX_GAP = 2_000`
    (`sse.rs`) emits `resync` for `store_changed`, `schema_changed`,
    `cursor_ahead`, and `gap_exceeded`.
-   **Endpoint idempotency gaps:**
    -   `POST /api/reply` (`api.rs`, `api_presence.rs`) uses a separate
        `ui_send_dedupe` table written *after* `reply_in_store`, invisible to
        `GET /api/ops/{client_op_id}`, and `ReplyReq` (`deny_unknown_fields`)
        has no client `id`.
    -   `POST /api/feedback` (`api_feedback.rs`, `12 MiB` body limit;
        `MAX_FEEDBACK_IMAGES = 4`, `MAX_FEEDBACK_IMAGE_BYTES = 8 MiB`) ignores
        the `idempotency-key` header that `shell.ts` already sends.
    -   `POST /api/channels` and `PATCH /api/channels/{id}` (`api_feed.rs`) lack
        `client_op_id` dedup (`PATCH` already checks `expected_version`).
    -   No server-side read-marker table or endpoint exists yet.
    -   `GET /api/settings` and `GET /api/settings/raw` (`api_settings.rs`)
        redact secrets to `"[REDACTED]"`.
-   **Auth & logout (`auth.rs`):** `GET /api/auth/status` returns
    `{ auth_required, authenticated }`. `POST /api/auth/login` sets
    `imp_ui_auth` (`HttpOnly`, `SameSite=Lax`, `Path=<base_path>/`).
    `POST /api/auth/logout` clears `imp_ui_auth` (`Max-Age=0`). `GET /` also
    supports `/?token=` exchange (`303` redirect). `/sw.js`, `/api/hello`,
    `/.well-known/impromptu`, `/manifest.webmanifest`, and icons are in
    `is_public_auth_exempt_path`.

### 2.3 `packages/workbench/`, `packages/swarm/` & `packages/models/`

-   **`packages/workbench/ui/shell.ts`:** Wires `createState` with
    `createWorkbenchLocalStateStorage` (`imp.wb.local.v1`, no-op
    `saveCheckpoint` / `saveOutbox` / `clearRemoteCache`),
    `checkpointDebounceMs: 60_000`, and no `locks` provider. Injects synthetic
    quota deltas with a per-session `txOffset` (so `ing.lastTxSeq` can exceed
    `lastSeq`). Calls `observeServiceWorkerUpdates` passively without calling
    `registerServiceWorker`. `clearSwCachesAndReload` deletes `imp-sw-v1:`
    caches *before* `location.reload()`, which breaks reload when offline.
    `QUOTA_BG_POLL_MS = 60_000` is not gated on `live`. Registers a fallback
    `swarm.message.send` backed by `createMessageOutbox` -> `POST /api/reply`.
    Uses unpartitioned `imp.wb.layout.v1` and `imp.ui.lastAutoReloadBuildId`.
    `createAuthRequiredHandler` reloads `/` on confirmed `401` without
    coordinating SW cache bypass or distinguishing expiry from sign-out.
-   **`packages/workbench/ui/omnibox.ts`:** Stores drafts
    (`DEFAULT_DRAFT_LIMIT = 64`, `MAX_DRAFT_BYTES = 64 KiB`) and `MessageOutbox`
    in an unpartitioned `impromptu-workbench-v1` DB (`kv` store) plus
    `BroadcastChannel('impromptu.workbench.drafts')`. `uploadAttachment` (wired
    to `shell.ts`'s `backend.uploadBlob`) posts immediately to `POST /api/blobs`
    (`MAX_ATTACHMENT_BYTES = 2 MiB`) and fails offline.
-   **`packages/workbench/ui/feedback.ts`:** Keeps
    `queued: QueuedFeedbackEntry[]` in memory only (lost on reload). Viewport
    capture is capped at `MAX_CAPTURE_PNG_BYTES = 4 MiB`;
    `FeedbackTransientDraft` has `FEEDBACK_DRAFT_TTL_MS = 10 min`. Lazy
    `<imp-canvas-annotator>` (`LAZY_ANNOTATOR_{JS,CSS}` in
    `clients/web/src/asset_pack.rs`) is not precached for offline use.
-   **`packages/workbench/ui/{topbar,settings}.ts`:** `topbar.ts` caps plugin
    status slots at `MAX_TOP_STATUS_SLOTS = 2` and has no offline/sync pill.
    `settings.ts` has no cached snapshot (renders an error card when `snap` is
    null), no storage/quota controls, and no Sign out button.
-   **`packages/swarm/ui/`:** `bus.ts` (`enqueueSwarmMessage`) + `graph.ts`
    (`buildSendMessageOps`) already send via `state.mutate()` ->
    `POST /api/commit` with `id = msg-${clientOpId}`, `PutNode`, `PutEdge`
    (`reply_to`, `mentions`, `cites`, `about`), `EmitEvent { kind: 'message' }`,
    and parent-reply `dependsOn` (currently lost on reload only because
    `shell.ts` uses a no-op `saveOutbox`). `reactions.ts` already calls
    `state.mutate()` with `TablePut`/`TableDelete` on `TABLE_MESSAGE_REACTIONS`
    and `preconditions: []`, but uses `Math.random()` IDs, omits `dependsOn` on
    queued target messages, and awaits settlement in a per-slot promise chain.
    `history.ts` (`shouldAutoFetchHistory`) returns `false` whenever `offline`
    is true, blocking cached-page reads. `feed.ts` checks global
    `omniMessages.length === 0` for `isOfflineEmpty` (showing "No messages" on
    an uncached secondary channel) and stores a single `swarm.feed.lastReadSeq`
    in `state.local('persisted', ...)`; `channels.ts` tracks per-channel unread
    counts in memory. `thread.ts` shows "Thread not found" when a thread is
    merely uncached offline. `channel_crud.ts` calls `/api/channels*` directly
    with an in-memory overlay. `agents.ts` and `agent_detail.ts` retain cached
    rows, but evaluate `offlineTtlMs` against wall-clock `now` and do not cache
    `/api/roles/pools` or `/api/models/catalog`.
-   **`packages/models/ui/index.ts`:** Retains cached `models` and
    `quota_buckets` rows when `hasRows` is true, but checks legacy
    `syncPhase === 'paused_auth'` (instead of `sync.authRequired`) and sets
    `isLoading` whenever
    `buckets.length === 0 && bRes.completeness === 'loading'`.

## 3. Partitioning, Identity & Key Layout

Every client-side key is scoped so multiple instances (including subpath mounts
on one origin), multiple principals, and multiple stores never collide or leak.
This aligns with [`mobile-native.md`](mobile-native.md) §3.5: drafts and outbox
live **inside** the single `imp-ui-v2` database instead of a separate
`imp-wb-v2:<instanceId>` database, giving them per-principal and per-store
isolation, atomic blob-pin updates, and one-shot teardown.

-   **`instanceId`:** Server-persisted 128-bit ID (`inst_<32-hex>`, validated
    against `/^[A-Za-z0-9._-]{1,64}$/`), delivered via
    `<meta name="imp-instance-id">` and `GET /api/hello`. On native mobile, Zone
    B also sits inside an OS partition keyed by client-generated UUIDv4
    `pairing_id` (`WKWebsiteDataStore(forIdentifier:)` on iOS,
    `WebViewCompat.setProfile(wv, "imp-" + pairingId)` on Android) so a server
    cannot spoof another server's `instance_id`.
-   **`principalHash`:** First 32 lowercase hex chars of SHA-256 over the
    canonical caller string (`human:<sanitized_user>`, or `anon` when
    `auth_required === false` and no viewer identity is present). Raw handles or
    emails never appear in database names.
-   **`storeId`:** Active Store identifier (default `'default'`). All three
    segments are `encodeURIComponent`-escaped in database names.

Surface            | Target Key / Name
------------------ | -----------------------------------------------------------
Core IndexedDB     | `imp-ui-v2:<instanceId>:<principalHash>:<storeId>`
DB registry (LS)   | `imp.wb.v2:<instanceId>:dbs` (JSON list of opened DBs)
Boot pointer (LS)  | `imp.wb.v2:<instanceId>:session` (non-secret; see below)
Workbench prefs    | `imp.wb.v2:<instanceId>:{layout,lastAutoReloadBuildId}`
Theme override     | `imp:theme:<instanceId>` (`imp:theme` stays Zone A default)
SW `CacheStorage`  | `imp-sw-v2:<instanceId>:ver:<uiVersion>`
iOS HTTP cache     | `WKWebsiteDataStore(pairingUUID)` (`/shell.html?v=<ver>`)
Outbox leader lock | `imp-ui-v2:lock:<instanceId>:<principalHash>:<storeId>:ob`
State `BC`         | `imp-state-v2:<instanceId>:<principalHash>:<storeId>`
Drafts `BC`        | `imp-wb-v2:<instanceId>:<principalHash>:<storeId>:drafts`
Purge `BC`         | `imp-ui-v2:purge` (payload `{ instanceId }` or `null`)
SSE `SharedWorker` | `imp-sse-v2:<instanceId>` (disabled in mobile WebViews)

**Non-secret boot pointer (`imp.wb.v2:<instanceId>:session`):** Because
`GET /shell.html` is non-personalized (§4.1), a cold offline boot reads this
tiny `localStorage` JSON record to select the right IndexedDB partition before
any network call: `{ principalHash, userName, storeId, schemaVersion, uiVersion,
authRequired, bootUrl }`. It contains **zero** tokens, cookies, or Store
content, and is deleted atomically on sign-out/disconnect. On cold offline boot,
`boot.js` uses `session` to select the IndexedDB partition and resolves
`bootUrl` from the `snap:mvp_plugins` record matching the loaded shell's
`ui_version` (using `session.bootUrl` only when `session.uiVersion` matches), so
an un-warmed upgrade never mixes module versions. On native iOS, the committed
`warmed_ui_version` pointer lives in Tier 2 `InstanceRegistry`
([`mobile-native.md`](mobile-native.md) §3.5).

**Identity mismatch:** If `GET /api/hello` or an SSR shell reports an
`instance_id` differing from the paired/expected `instanceId`, fail closed: do
not open the old partition, do not drain the outbox, and surface an
identity-changed warning requiring disconnect and re-pair (matching
[`mobile-native.md`](mobile-native.md) §3.4).

**One-time legacy migration:** On first boot of `imp-ui-v2`, if the new
partition is empty, copy `imp.wb.local.v1` into `local` (migrating
`swarm.feed.lastReadSeq` into `swarm.read.v1.main`), copy `workbench.drafts` and
`workbench.outbox` from `impromptu-workbench-v1` into `drafts` and `outbox`
(only when `auth_required === false` or on the first authenticated principal on
that origin, then delete the legacy keys/DB so nothing lingers unpartitioned),
and delete legacy `imp-ui-v1:*` and `imp-sw-v1:*` caches.

## 4. Three-Layer Read-Through Cache

### 4.1 Layer 1 — Atomic Version-Pinned App Shell (`/sw.js` & iOS `WKWebView`)

#### Static Shell, Cache Headers & Shared Precache Manifest

-   **SSR metadata (`GET /`):** `render_shell_html` stays unchanged as the
    online 0-RTT personalized response (`no-store`, per-request `CspNonce`), and
    adds `<meta>` tags `imp-instance-id`, `imp-base-path`, `imp-schema-version`,
    and `imp-hot-reload` (`"1"` when `cfg.hot_reload`).
-   **Cacheable shell (`GET <base_path>/shell.html`):** Built as
    `clients/web/dist/shell.html` by `clients/web/scripts/build_frontend.sh` (shared with
    [`mobile-native.md`](mobile-native.md) §3.3) with zero user data, zero
    plugin inventory, zero `Set-Cookie`, zero `Pragma: no-cache`,
    `Cache-Control: public, max-age=0, must-revalidate` (**never** `no-store`),
    a deterministic `ETag` (weakened to `W/"..."` when gzipped) answering
    `If-None-Match` with `304 Not Modified` (required so WebKit's HTTP disk
    cache persists a `max-age=0` response), `Vary: Accept-Encoding` only when
    compressible (**never** `Cookie`, `Authorization`, `Accept`, `Origin`,
    `Sec-Fetch-*`, `Sec-CH-Prefers-Color-Scheme`, or `*`, so session-cookie
    expiry or rotation never causes an offline cache miss), and build-time
    SHA-256 CSP hashes for inline `theme_bootstrap` and the `@imp/*` importmap
    (no runtime nonce). Add `/shell.html` to `is_public_auth_exempt_path`
    (matched on `req.uri().path()`, exposing only fields already public via
    `GET /api/hello`). Accept and ignore an optional `?v=<ui_version>` query
    parameter so native iOS `WKWebView` can store each `ui_version`'s shell
    under a distinct HTTP-cache key with zero new endpoint. When served over
    HTTP, `asset_pack.rs` substitutes `base_path`, `instance_id`,
    `asset_manifest_hash`, and `ui_build_id` into `<meta>` tags, computes the
    `script-src` SHA-256 hash over the exact emitted importmap when `base_path`
    is rewritten, and loads `<base_path>/assets/<sha16>/ui/boot.js` (packed by
    `clients/web/scripts/build_frontend.sh`).
-   **Version-coherent shell loader (`boot.js`):** Reads `shellUiVersion`
    (`imp-ui-build-id`) and `shellManifestHash` (`imp-asset-manifest`) from
    `<meta>`, opens the IndexedDB partition named by
    `imp.wb.v2:<instanceId>:session`, and looks up
    `snap:mvp_plugins:<shellUiVersion>` (falling back to `snap:mvp_plugins` only
    when `payload.ui_version === shellUiVersion` and
    `payload.asset_manifest_hash === shellManifestHash`). On miss while online,
    it fetches `GET /api/mvp/plugins` (reloading `<base_path>/` if the server
    already moved to a newer `ui_version`). On miss or mismatch while offline,
    it **refuses** to import any plugin bundle (preventing mixed-version module
    graphs) and reports `failed` (`no_session` or `version_mismatch`) on native
    iOS.
-   **Single shared precache manifest (no new endpoint):** Extend authenticated
    `GET /api/mvp/plugins` (`Cache-Control: no-store`) as the sole
    machine-readable `ui_version` asset manifest shared by `/sw.js` and native
    iOS `WKWebView`: `ui_version` (16-hex `fp.ui_build_id`, covering `clients/web/`,
    plugins, and both JS and `css_only` `[[stack]]` overlay edits),
    `asset_manifest_hash`, `shell_url` (`<base_path>/shell.html`), `ui_assets`
    (all non-gallery `<base_path>/assets/<sha16>/ui/*` core/theme/component JS
    and CSS including `boot.js`, `ui/bundle.css`, `sse_worker.js`, theme
    presets, and lazy `canvas_annotator.{js,css}` so offline feedback annotation
    works without adding it to initial `modulepreload`s, plus themed
    `?v=<logo_v>` icon URLs and `manifest_href`), and per-plugin `assetUrls` for
    Workbench, enabled plugins, and active server-side `[[stack]]` overlay
    bundles resolved via `discover_mvp_plugin_bundles` / `UiAssetOverlay` (all
    hashed `ui/dist/*.js`, `ui/bundle.css`, `layoutUrl`, and static `assets/*`
    within `MAX_PLUGIN_ASSET_BYTES = 2 MiB` and
    `MAX_PLUGIN_ASSET_TOTAL_BYTES = 64 MiB`). Standalone unhashed
    `handle_get_plugin_widget` modules (`no-store`) are excluded; stack-overlay
    modules must be served under `/plugin-assets/<plugin>/<sha16>/*` and listed
    in `assetUrls` for offline use (otherwise rendering an inline offline card).
-   **Exact server cache-header contract** (all routes prefixed by
    `<base_path>`): All cacheable routes below emit a deterministic `ETag`
    (weakened to `W/"..."` when gzipped, answering `If-None-Match` with `304`),
    forbid `Set-Cookie`, `Pragma: no-cache`, and `Vary: *`, and (except
    `/manifest.webmanifest`) emit `Vary: Accept-Encoding` only when compressible
    (never `Cookie`, `Authorization`, `Accept`, `Origin`, `Sec-Fetch-*`, or
    `Sec-CH-Prefers-Color-Scheme`):

`GET` Route                    | `Cache-Control`                        | Auth
------------------------------ | -------------------------------------- | ----
`/` (SSR)                      | `no-store, no-cache, must-revalidate`  | Yes
`/shell.html[?v=<ver>]`        | `public, max-age=0, must-revalidate`   | No
`/assets/<sha16>/ui/*`         | `public, max-age=31536000, immutable`  | No
`/plugin-assets/<p>/<sha16>/*` | `private, max-age=31536000, immutable` | Yes
Icons (`?v=<logo_v>` match)    | `public, max-age=31536000, immutable`  | No
Icons (bare / stale `?v=`)     | `no-cache`                             | No
`/manifest.webmanifest`        | `no-cache` (SW only; skipped on iOS)   | No
`/api/mvp/plugins`             | `no-store` (persisted in IDB `snap:`)  | Yes

-   **Header notes:** `/plugin-assets/*` keeps
    `Cross-Origin-Resource-Policy: same-origin` and `private` (blocking shared
    proxies while still persisting in each isolated `WKWebsiteDataStore` HTTP
    disk cache). `/manifest.webmanifest` keeps
    `Vary: Cookie, Sec-CH-Prefers-Color-Scheme` and is skipped by native iOS
    warming. `/shell.html` must never be `no-store` (and reverse proxies must
    not rewrite it to `no-store` or attach `Set-Cookie`); subresources must be
    `max-age=31536000, immutable` because `WKWebView`'s top-level
    `.returnCacheDataDontLoad` policy does not override freshness checks on
    child ESM/CSS loads.
-   **`/sw.js` substitution:** `read_service_worker` injects
    `__IMP_UI_VERSION__` (set to `fp.ui_build_id`, not just
    `asset_manifest_hash`), `__IMP_ASSET_MANIFEST_HASH__`,
    `__IMP_INSTANCE_ID__`, and `__IMP_BASE_PATH__` so the worker knows its
    `imp-sw-v2:<instanceId>:` prefix and `base_path` immediately on cold wakeup.
    Keep `Cache-Control: no-store, no-cache, must-revalidate` and
    `Service-Worker-Allowed: <base_path>/`.

#### Atomic Caching, Pinning & `ui_version` Upgrade

-   **Registration guards:** `shell.ts` calls `registerServiceWorker` after
    initial paint (idle/post-hydration) with `scriptUrl: '<base_path>/sw.js'`,
    `scope: '<base_path>/'`, `type: 'module'`, and `updateViaCache: 'none'`.
    Skip registration when:
    1.  `navigator.serviceWorker` is absent (e.g., iOS `WKWebView`, insecure
        non-loopback HTTP);
    2.  running inside bundled native Zone A (`capacitor://localhost` or
        `https://appassets.androidplatform.net`);
    3.  `hot_reload_watching` is true (`imp-hot-reload="1"`), unless the caller
        explicitly opts into `ui_version`-pinned hot-reload rollover via
        `allowHotReload: true` — enabled by `packages/workbench/ui/shell.ts`
        (`ensureSwAndPrecache`) on safe web origins for atomic build-id rollover
        while keeping native Zone A origins strictly skipped.
-   **Path & response rules:** Strip `<base_path>` before matching `DENY_RE`
    (`api`, `auth`, `widget_frame`, `healthz`, `readyz`, `sw.js`, `.well-known`;
    retired `widget_frame` stays deny-listed fail-closed for older servers per
    `specs/blocks.md` §9.1(3)) and `IMM_RE` (`/assets/<sha16>/` and
    `/plugin-assets/<plugin>/<sha16>/`). Remove `manifest.webmanifest` from
    `DENY_RE` and allow it only when `okRes()` passes. Permit
    `Cache-Control: private` **exclusively** for same-origin
    `<base_path>/plugin-assets/<plugin>/<sha16>/*` (still rejecting `no-store`,
    `Set-Cookie`, `Vary: *`, redirects, non-200, and non-`basic`/`default`
    responses), stored strictly inside `imp-sw-v2:<instanceId>:ver:<uiVersion>`.
    Drop the separate unbounded `imm` bucket; every cached asset belongs to a
    version bucket (or is pruned with it on `sweep()`).
-   **Atomic `PRECACHE_VERSION`:** Fetch with bounded concurrency (1 in flight,
    after a brief settle delay and paused during active navigations and API
    bursts).
    For content-hashed `/assets/<sha16>/*` and
    `/plugin-assets/<plugin>/<sha16>/*`, copy an existing matching `Response`
    from the currently active `ver:*` bucket instead of re-downloading unchanged
    bytes; always fetch `shell_url` and non-hashed URLs with `cache: 'reload'`.
    Write `/__imp_sw_meta__`
    (`{ v: uiVersion, shell, state: 'active' | 'staged', t }`) **last**. On any
    failure or epoch bump (`PURGE_AUTH`), delete the partial bucket and leave
    the prior `active` bucket untouched. On SW `init()`, delete any `ver:*`
    bucket lacking a valid sentinel, and restore `active` and `staged` from
    `state` (never promoting `staged` silently over a live pinned tab).
-   **Zero mixed-version bundles & hot-reload rollover:** Each open client stays
    pinned to the `uiVersion` it booted with (`pins: Map<clientId, uiVersion>`,
    re-asserted via `PIN_CLIENT` across `/sw.js` `controllerchange` upgrades).
    If a newer `ui_version` arrives via SSE `hello` or `GET /api/version`
    (including rapid `v1 -> v2 -> v3` hot-reload rebuilds when registered with
    `allowHotReload: true`), the client triggers `PRECACHE_VERSION` (reusing
    unchanged hashed assets from `staged`/`active` and dropping out-of-order
    stale precaches); while any live client is pinned to an older ready version,
    the newest bucket stays `staged` and broadcasts `UPDATE_READY` (lighting the
    existing topbar refresh pip). `sweep()` retains `active`, `staged`, and
    every version in `pins` (pruned via `clients.matchAll()` and
    `RELEASE_CLIENT` on `pagehide`), deleting superseded and unpinned buckets.
    If storage pressure evicts a pinned client's bucket or immutable chunk and
    the network returns `404`, `/sw.js` never substitutes a chunk from a newer
    `ver:*` bucket (and never recreates a sentinel-less zombie bucket); instead
    it sends a targeted `VERSION_MISS`
    (`{ uiVersion, url, activeVersion, stagedVersion }`, deduplicated per
    `(clientId, uiVersion)`) to that client (`onVersionMiss`) so the shell can
    perform a loop-guarded single clean reload per `uiVersion` (transient
    `_imp_vmiss` URL + in-memory guard, zero `localStorage`, preserving
    IndexedDB `outbox`, `drafts`, and staged `blobs`) with zero mixed-version
    ESM imports.
-   **0-RTT navigation, `navigationPreload` & auth safety:**
    -   On `activate`, enable `registration.navigationPreload` (when supported)
        in parallel with `clients.claim()` + `sweep()` so cold/miss navigations
        overlap SW startup in a single network hop.
    -   Bypass SW (network-only) when `req.url` carries a `token` query param
        (`/?token=` login exchange), `Authorization`, or `Range`, or after the
        SW receives `AUTH_EXPIRED` (until the next `PRECACHE_VERSION`).
    -   On `req.mode === 'navigate'`, if `staged` is ready, promote
        `staged -> active` (updating its sentinel) and pin `resultingClientId`
        to `active`. Serve the cached `shell.html` immediately (0-RTT, even on
        cold reload in airplane mode or stalled networks) when `active` is
        ready, settling and cancelling any unused `FetchEvent.preloadResponse`
        body without unhandled rejections. On uncached/evicted miss, consume a
        valid in-flight `preloadResponse` from the same purge epoch directly
        (falling back to `fetch(req)` when `preloadResponse` resolves
        `undefined`, rejects, lacks `navigationPreload`, or predates a
        `PURGE_AUTH` / `AUTH_EXPIRED` / `CLEAR_CACHES` epoch bump); **never**
        fall back to a cached shell when the network returns `401` or `403`
        (return the server login/error response directly).
    -   Once the 0-RTT shell boots, `StoreTransport` connects to `/api/events`
        and verifies auth and `ui_version` in the background. On confirmed
        session expiry (`401` / `auth_required && !authenticated`), post
        `AUTH_EXPIRED` (deletes `ver:*` containing `private` plugin assets and
        switches navigation to network-only, without deleting the user's
        partitioned `outbox`/`drafts`; see §6.3) and reload to the login wall.
    -   **Safe Refresh button:** Replace unconditional `clearSwCachesAndReload`
        on topbar Refresh. When offline, never clear SW/HTTP caches and never
        call `location.reload()` inside iOS `WKWebView` (which would bypass
        `.returnCacheDataDontLoad` or miss after `history.replaceState`);
        trigger a reconnect probe and SWR revalidate (or, under `/sw.js`, reload
        from the pinned shell). When online with `staged` ready, send
        `ACTIVATE_VERSION` and reload (on iOS, reload `<base_path>/`).

#### Native-Shell Coexistence & iOS `WKWebView` Cold Offline Boot

Zone A serves its bundled `clients/mobile/www/` shell with no SW. Zone B Android
`WebView` registers `/sw.js` normally inside its `pairing_id` `Profile`. On
native iOS, WebKit disables `navigator.serviceWorker` in `WKWebView` for
arbitrary self-hosted origins (outside static `WKAppBoundDomains`), so
`registerServiceWorker` returns `{ supported: false }` cleanly with zero errors.
Instead, native iOS achieves full-UI cold offline launch on the exact paired
`https://<host>` origin (so the existing `imp-ui-v2` IndexedDB cache and durable
write outbox open directly) by warming the shared `GET /api/mvp/plugins`
manifest into each server's isolated `WKWebsiteDataStore(forIdentifier:)` HTTP
cache while online and loading `<base_path>/shell.html?v=<warmed_ui_version>`
with `URLRequest.CachePolicy.returnCacheDataDontLoad` when offline (native
lifecycle, Tier 2 schema, and `ImpHost` bridge in
[`mobile-native.md`](mobile-native.md) §3.3, §3.5, and §4.4):

-   **In-`WKWebView` warming (never `URLSession`):** WebKit's `NetworkProcess`
    keeps a separate HTTP disk cache per `WKWebsiteDataStore(forIdentifier:)`
    that is **not** shared with `URLSession` / `URLCache.shared`. When
    `PlatformAdapter.capabilities` includes `offline.shell_warm_v1` and
    `imp-hot-reload !== "1"`, Workbench warms inside the active foreground Zone
    B `WKWebView` (same top-level origin and `imp_ui_session` cookie jar) after
    initial paint + Phase 1 hydration (`>= 1.5 s` idle). Every URL must pass a
    strict same-origin `(pairedOrigin, base_path)` allowlist (`shell_url`,
    `/assets/<sha16>/ui/*`, `/plugin-assets/<plugin>/<sha16>/*`, and themed
    `?v=<logo_v>` icon paths; never `/api/*`, `/auth/*`, `/sw.js`, retired
    `/widget_frame`, `/manifest.webmanifest`, or cross-origin URLs).
-   **Atomic `ui_version` staging & commit (zero mixed-version boot):**
    1.  Query `PlatformAdapter.offline.getWarmPolicy()`. Skip if
        `warmedUiVersion === ui_version && !needsRewarm` and the last check ran
        `< 24 h` ago, or if gated by network/storage throttling below.
    2.  Fetch all allowlisted hashed `ui_assets` and enabled plugin / active
        `[[stack]]` overlay `assetUrls` **before** touching the shell, using
        `fetch(url, { mode: 'cors', credentials: 'same-origin', cache:
        'default', redirect: 'error', signal })` (matching
        `<script type="module">` CORS mode; `cache: 'default'` serves intact
        `immutable` assets locally in 0 bytes and re-fetches only new or evicted
        ones). Require `status === 200` and `res.type === 'basic'`, reject
        `no-store`, `Pragma: no-cache`, `Vary: *`, and `Vary: Cookie` (note
        `Set-Cookie` is hidden from Fetch `Headers` and is enforced by the
        server contract and HTTP tests), and drain `await res.arrayBuffer()` so
        WebKit commits the complete entry to disk.
    3.  Only after every required asset succeeds, fetch
        `<base_path>/shell.html?v=<ui_version>` (a distinct cache key that never
        overwrites the prior warmed `v1` shell) with `{ mode: 'same-origin',
        credentials: 'same-origin', cache: 'reload', redirect: 'error', signal
        }` (no custom `Accept` or `Accept-Encoding` headers). Verify
        `status === 200`, `text/html` `Content-Type`, cacheable headers (no
        `no-store`/`Pragma: no-cache`/`Vary: *`/`Vary: Cookie`), and `<meta>`
        tags `imp-instance-id === instanceId`, `imp-ui-build-id === ui_version`,
        and `imp-asset-manifest === asset_manifest_hash` (rejecting SSO login
        HTML and mid-warm server upgrades to `v3`).
    4.  Persist `snap:mvp_plugins:<ui_version>` (`pinned: 1`) in IndexedDB and
        update `snap:mvp_plugins` + `imp.wb.v2:<instanceId>:session` (keeping
        `session.schemaVersion` at the active IDB `meta.schemaVersion`; an
        online `v2` boot or warm must keep the prior `snap:mvp_plugins:<v1>`
        pinned until step 5 resolves).
    5.  Call `PlatformAdapter.offline.reportWarm(...)` **last** so native
        atomically advances Tier 2 `SavedInstance.offline_shell` to
        `ui_version`, then prune `snap:mvp_plugins:<old>` rows past the live
        and warmed versions (at most 2 pinned). If the live page is still on
        `v1`, keep running `v1` undisturbed and light the topbar refresh pip.
    6.  **Partial-warm & `schema_version` rules:** On any required-asset
        failure, abort, or `v3` mismatch, leave `offline_shell` at `v1`, keep
        `/shell.html?v=<v1>` and `snap:mvp_plugins:<v1>` intact, and retry with
        backoff (or re-run for `v3`). If an online `v2` session advances
        IndexedDB `meta.schemaVersion` past `warmedSchemaVersion`
        (`schema_changed`), call `offline.reportShellState({ status:
        'invalidate', reason: 'schema_changed' })` to clear `offline_shell`
        until `v2` finishes warming so `v1` JS never opens an incompatible
        schema.
-   **Cold offline boot & loop-free fallback:** When offline (or when the
    bounded `3 s` discovery probe hits a transport/DNS/timeout error — never on
    `instance_id` mismatch, TLS error, protocol skew, or missing Tier 1
    credentials), if `offline_shell` is set, native iOS loads the **exact** URL
    `<base_url>/shell.html?v=<warmed_ui_version>` with
    `URLRequest.CachePolicy.returnCacheDataDontLoad` (no extra query params;
    pending deep links arrive via `lifecycle.onDeepLink` after `ready`).
    `boot.js` verifies version coherence, opens `imp-ui-v2`, mounts Workbench,
    and calls `offline.reportShellState({ status: 'ready', uiVersion })`. If
    `offline_shell` is `null` (first-ever offline launch), or if the load fails
    before `ready` (provisional cache miss such as
    `NSURLErrorResourceUnavailable`, pre-`ready`
    `<script>`/`<link rel="stylesheet">` miss caught by the native
    `WKUserScript`, `reportShellState({ status: 'failed' })` (or `ready` with
    `uiVersion !== warmed_ui_version`), `webViewWebContentProcessDidTerminate`,
    or the `5 s` provisional / `8 s` post-`didFinish` watchdog), native clears
    `offline_shell = null` (leaving IndexedDB, `outbox`, and `drafts`
    untouched), sets a single-attempt in-memory latch so it never loops, and
    shows Zone A's bundled offline fallback card (status, `queued_outbox_count`,
    **Retry**, and server switcher). Workbench mirrors
    `sync.visiblePendingCount` via `offline.reportQueuedCount` (debounced on
    change and on `onPause`) so Zone A shows the count without opening
    IndexedDB. A post-`ready` miss on a lazy chunk, secondary overlay pane, or
    icon does **not** tear down the app: it renders an inline offline state
    (icons fail silently) and sends `status: 'needs_rewarm'` to repair on the
    next online session.
-   **Online launch & reconnect:** Cold, un-stamped, latched, or blocked online
    launches verify the handshake, refresh `imp_ui_session`, load `<base_url>/`
    with `.useProtocolCachePolicy`, and warm if `ui_version` changed,
    `needs_rewarm` is set, or `>= 24 h` elapsed. On native iOS, an unblocked,
    unlatched pairing whose `offline_shell` matches native-stamped
    `(instance_id, principal_hash)` mounts warmed Zone B immediately in parallel
    with `probeServer` + `ensureSession` under a monotonic `bootGeneration`
    ([`mobile-native.md`](mobile-native.md) §3.3): success injects the minted
    session cookie before disarming `offlineBootGuard`, delivering any buffered
    deep link once, and firing `lifecycle.onNetworkChange(true)` (zero reload;
    marking `needs_rewarm` when `ui_version` advances); transient
    offline/DNS/timeout/`5xx` keeps warmed Zone B visible with zero wipe;
    confirmed online `401` exits to `Re-pair required` clearing only HTTP cache
    + `offline_shell`; and `deviceRevoked` or `identityMismatch` (changed
    `instance_id` or `principalHash`) tears down Zone B and wipes the scoped
    `WKWebsiteDataStore` in `<= 100 ms`. When a cold-offline-booted
    `InstanceView` regains connectivity, native re-verifies the handshake and
    silently refreshes `imp_ui_session` first; Zone B then reopens SSE with its
    saved cursor vector, probes/drains the outbox (§5.3), and stages any newer
    `ui_version` in the background without force-reloading mid-drain or
    mid-edit.
-   **Per-server size budget & warm throttling (incl. `[[stack]]` overlays):**
    -   *Budgets (per `pairing_id` / `ui_version`):* `<= 512` URLs, `<= 2 MiB`
        per asset (matching `MAX_PLUGIN_ASSET_BYTES`), `<= 32 MiB` decoded total
        (`<= 16 MiB` transferred per warm pass; `<= 8 MiB` automatic on
        `isExpensive` cellular/hotspot, measured via
        `PerformanceResourceTiming.transferSize` with decoded-byte fallback when
        unavailable). Prioritize (1) core/theme/component `ui_assets` +
        Workbench `assetUrls`, (2) enabled plugin & active `[[stack]]` overlay
        `.js`/`.mjs`/`.css`/`.json` `assetUrls`, then (3) lazy chunks,
        `?v=<logo_v>` icons, and optional non-code plugin/overlay `assets/*`. If
        tiers (1)–(2) exceed the cap, abort without advancing `offline_shell`
        and report it in `Offline & Storage`; if only optional tier (3) items
        overflow, skip them and still commit the executable module graph.
        Because `/plugin-assets/<plugin>/<sha16>/*` hashes each plugin tree
        independently, a `[[stack]]` overlay edit transfers only the changed
        plugin tree and `/shell.html?v=<new>`.
    -   *Throttling & gating:* Foreground active `InstanceView` only (never
        background-warm idle paired servers; cancel on `onPause` or switch). Cap
        concurrency at `4` in flight (`2` on `isExpensive`). Debounce rapid
        `ui_version` churn (e.g. iterative `[[stack]]` edits) by `10 s`
        (aborting superseded runs via `AbortController`), enforce a `>= 30 s`
        cooldown between completed warms per server, and back off failures
        exponentially (`30 s` base, `15 min` cap). Defer automatic re-warms
        under iOS Low Data Mode (`isConstrained`, allowing explicit user-driven
        refresh) and skip warming under `lowStorage` (`< 250 MiB` available). Do
        not auto-wipe `WKWebsiteDataTypeDiskCache` during normal upgrades (which
        would drop `v1` before `v2` commits); rely on WebKit's per-store LRU,
        plus online `Clear app shell & reload` (§6.2).

### 4.2 Layer 2 — Partitioned IndexedDB Read-Through Cache

#### Schema (`imp-ui-v2:<instanceId>:<principalHash>:<storeId>`, DB v1)

Extend `clients/web/core/idb.ts` from 5 to 8 object stores:

Store           | KeyPath  | Indexes  | Evictable? | Budget (per partition)
--------------- | -------- | -------- | ---------- | -------------------------
`meta`          | `key`    | —        | Step 4     | `<= 4 MiB` (`m`/`pm:`/`dt`)
`boot_snapshot` | `viewId` | —        | Yes        | 5 views, 512 KiB each
`records`       | `key`    | `c`, `t` | Unpinned   | 10,000 / 24 MiB
`pages`         | `key`    | `s`, `t` | Unpinned   | 16,384 / 256 MiB (128 mob)
`blobs`         | `id`     | `p`, `t` | `p === 0`  | 256 / 64 MiB (32 MiB mob)
`outbox`        | `order`  | —        | **Never**  | 10,000 / 16 MiB cap
`drafts`        | `key`    | —        | **Never**  | 64 targets, 64 KiB ea.
`local`         | `key`    | —        | **Never**  | `<= 1 MiB` prefs/read

Index keys: `c = collection`, `s = scopeKey`, `t = touchedAt` (epoch ms),
`p = pinned` (`0 | 1` numeric so every IndexedDB engine indexes it). Pinned
staged blobs (`p === 1`) use a separate **enqueue-time** cap of `64` entries /
`32 MiB` and are never LRU-evicted. `pages` is byte-governed, tier-aware
(`tier: 'primary' | 'archive'`), and dynamically clamped via
`navigator.storage.estimate()` (reserving `max(64 MiB, 15% of quota)` plus
other-store/sibling usage so `outbox`/`drafts`/staged blobs stay writable);
`meta` holds `m`, payload-free `pm:<key>` page-metadata rows, and bounded `dt`
deleted-node tombstones (DB version stays `v1` for rollback safety). Total
evictable ceiling is `~350.5 MiB` per partition on desktop (`~190.5 MiB` on
mobile with the `128 MiB` page and `32 MiB` remote-blob caps, further clamped
by browser storage quota).

```ts
export interface PersistedMetaV2 extends PersistedMeta {
  readonly instanceId: string;
  readonly principalHash: string;
  readonly lastSyncedAt: number; // epoch ms of last live hello/delta/read
}

export type CachedPageTier = 'primary' | 'archive';

export interface CachedPageRecord {
  readonly key: string;
  readonly scopeKey: string;
  readonly kind: 'feed' | 'thread' | 'tasks' | 'snap' | 'read_cache'
    | 'boot_snapshot';
  readonly tier?: CachedPageTier; // evict 'archive' before 'primary'/'snap'
  readonly storeUid: string | null;
  readonly schemaVersion: number;
  readonly asOfSeq: number;
  readonly fetchedAt: number;
  readonly touchedAt: number;
  readonly bytes: number; // max 4 MiB per entry; skip oversize
  readonly pinned?: 0 | 1; // 1 only for active/warmed snap:mvp_plugins*
  readonly stale?: boolean; // set on gap_exceeded / cursor_ahead
  readonly etag?: string;
  readonly domainRev?: number;
  readonly revEpoch?: string;
  readonly payload: JsonValue;
}

export interface CachedPageMeta {
  readonly key: string; // persisted in `meta` under `pm:<key>`
  readonly scopeKey: string;
  readonly kind: CachedPageRecord['kind'];
  readonly tier: CachedPageTier;
  readonly bytes: number;
  readonly pinned: 0 | 1;
  readonly stale: boolean;
  readonly touchedAt: number;
  readonly fetchedAt: number;
  readonly storeUid: string | null;
  readonly schemaVersion: number;
  readonly asOfSeq: number;
  readonly etag?: string;
  readonly domainRev?: number;
  readonly revEpoch?: string;
}

export interface CachedBlobRecord {
  readonly id: string; // 64-char lowercase SHA-256 hex
  readonly mime: string;
  readonly filename: string;
  readonly size: number;
  readonly data: Blob;
  readonly state: 'cached' | 'staged';
  readonly pinned: 0 | 1;
  readonly pinRefs: readonly string[]; // 'op:<clientOpId>' | 'draft:<key>'
  readonly createdAt: number;
  readonly touchedAt: number;
}
```

#### Two-Phase Fast Boot & `<= 512 KiB` CRC32 Snapshot

1.  **Phase 1 (first paint):** `createState` calls `storage.load(activeViewId)`.
    `idb.ts` reads `meta['m']`, `outbox`, `local`, and
    `boot_snapshot[activeViewId]` in one `readonly` transaction, verifies the
    `0x31504d49` magic and CRC32 via `decodeBootSnapshot`, and checks `storeId`,
    `storeUid`, `schemaVersion`, and `snap.meta.lastSeq >= meta.lastSeq`. On
    hit, `createState` paints the active view immediately with `pending` outbox
    entries overlaid (zero full-`records` scan). On miss or CRC32 mismatch,
    discard the corrupt snapshot and fall back directly to `records`.
2.  **Phase 2 (background fill):** When `fromBootSnapshot === true`, schedule a
    `P2` read of the full `records` store (merging without overwriting newer
    versions already applied by SSE). **Fence `saveCheckpoint`:** never execute
    `rs.clear()` until Phase 2 finishes, so a fast-booted tab cannot wipe cached
    records belonging to other views.
3.  **Snapshot packing & cadence:** Before calling `encodeBootSnapshot`, rank
    entries for `viewId` and the active channel/thread (`rankBootSnapshot` in
    `packages/workbench/ui/offline_cache.ts`: active-channel/thread and
    active-view entities first, newest `updated_at` first, outranking inactive
    channels within `MAX_BOOT_SNAPSHOT_BYTES = 524_288`, plus their incident
    `edges` and required `rows`, e.g., `models` and `quota_buckets` for `quota`,
    `channel` + `actor` + active-channel messages + `message_reactions` for
    `chat`) so the `524_288`-byte cutoff keeps a coherent view. Save checkpoints
    and the active view's `boot_snapshot` on `P2` with
    `checkpointDebounceMs = 1_500` (replacing `shell.ts`'s `60_000`), and flush
    the ranked `boot_snapshot` idempotently on `pagehide` and
    `visibilitychange -> hidden` (required for mobile suspension), detaching
    both listeners cleanly on teardown.
4.  **`schemaVersion` & `lastTxSeq` invariants:** Do not hardcode
    `schemaVersion = 1` when hydrating offline; adopt `meta.schemaVersion` (or
    `<meta name="imp-schema-version">` when present from a live SSR shell) and
    validate against `hello.schemaVersion` on connect. Persist `meta.lastTxSeq`
    as the real server `lastSeq` (excluding `shell.ts`'s synthetic per-session
    `txOffset`) and reset the ingestor on `hello` so post-reload SSE deltas are
    never dropped as duplicates.

#### SWR Cursor Catch-Up & Snapshot-Reset Fallback

-   **Read-through & write-through:** Every view renders immediately from
    IndexedDB (`partial-cache` while revalidating, `stale-offline` when
    offline). Simultaneously `StoreTransport.connect` sends the persisted cursor
    `(storeId, storeUid, sinceSeq: lastSeq, schemaVersion)`. Every successful
    `POST /api/read` and SSE `delta` updates `remote` in memory, advances
    `lastSeq` and `lastSyncedAt`, and arms the debounced checkpoint.
-   **Incremental catch-up:** When `storeUid` and `schemaVersion` match and
    `eventsFloorSeq <= sinceSeq <= headSeq` within `DEFAULT_SSE_RESYNC_MAX_GAP`
    (`2_000`), the server replays missed `store_event` deltas cleanly with no
    snapshot reload.
-   **Snapshot-reset fallback (`resync`):**
    -   `gap_exceeded` / `cursor_ahead`: fetch fresh snapshots for all active
        queries while **keeping** current cached data rendered. Only swap
        `remote` inside `batch()` once reads succeed; on network failure keep
        cached data intact. Mark `head` `pages` and `snap:*` entries
        `stale: true` for background SWR refresh.
    -   `schema_changed`: fetch fresh snapshots first; once received, call
        `clearRemoteCache()` (clearing `meta`, `boot_snapshot`, `records`, and
        non-pinned `pages`, keeping `outbox`, `drafts`, `local`, and `blobs`),
        adopt the new `schemaVersion`, and write the new snapshot. On a
        brand-new cold boot with no prior SSR or persisted `schemaVersion`,
        first-`hello` discovery passes `adoptUnboundPages: true` to
        `syncStoreFence` to clear `meta`/`records`/`boot_snapshot` and
        re-stamp fresh same-boot unpinned pages (still dropping any prior-boot
        mismatched pages and preserving `outbox`, `drafts`, `local`, and
        `staged` blobs); genuine cross-boot bumps wipe all unpinned pages.
    -   `store_changed`: call `clearRemoteCache()` (including unpinned `blobs`),
        adopt the new `storeUid`, and move all unacked `outbox` entries to
        `conflict` (`reason: 'store_changed'`) so unsent work is preserved for
        inspection and never silently dropped or applied to the wrong Store.
-   **Compact background delta pre-warm (`GET /api/push/delta`):** Both the PWA
    Service Worker (on Web Push wake or periodic sync) and native background
    refresh/NSE share `GET /api/push/delta?since=<seq>&limit=<n>` (optional
    `store_id`, `subscription_id`, and `muted`; implemented in
    `clients/web/src/push/delta.rs`, accepting cookie and `Bearer` including `read_only`
    auth). Responses carry `Cache-Control: private, no-cache` and a
    viewer-scoped weak `ETag`/`304`, stay `<= 64 KiB` (setting `has_more` and
    `truncated` with a monotonic `next_since` cursor when capped), return
    `head_seq`, `events_floor_seq`, `badges` (`unread`, `mentions`, `waiting`,
    `decide`), and compact ACL- and mute-filtered `messages`, `threads`,
    `inbox`, and `brief` deltas, and set `resync_required: true` with empty
    delta arrays on `compacted` (`since < events_floor_seq`), `cursor_ahead`
    (`since > head_seq`), or `gap_exceeded`
    (`head_seq - since > DEFAULT_SSE_RESYNC_MAX_GAP`). `clients/web/core/sw.ts` handles
    `push`, `notificationclick` (same-origin + `basePath` fail-closed deep-link
    validation, focusing an existing same-instance tab or opening a window),
    `pushsubscriptionchange`, `sync` (`imp-outbox-flush`, flushing eligible
    `two-way` outbox rows with single-leader lock, `SqlVal`-encoded `Table*`
    ops, per-op read-merge-write persistence, and `GET /api/ops/{id}` `probeOp`
    dedupe), and progressive `periodicsync` (`imp-delta-refresh`). Push context
    persists across cold SW restarts in `imp-sw-ctx-v2:<instanceId>` (outside
    `imp-sw-v2:*:ver:*` and `imp-ui-v2:*`, with `__imp_sw_meta__` fallback when
    IndexedDB is absent). Strictly fenced monotonic
    `(instanceId, principalHash, storeId)` deltas (requiring non-empty
    `principalHash` and tracking `has_more`/`truncated`/`resync_required`) are
    staged in IndexedDB `local['imp.push.staged_delta.v1']` and exposed via
    `WorkbenchHandle.stagedDelta` to update badges and skip redundant
    `/api/push/delta` refetches without overwriting `ReadCache` or suppressing
    `handleSseReconnect`. Subscriptions, push context, app badges, visible
    notifications, and staged deltas wipe within `<= 100 ms` on `PURGE_AUTH`,
    `authScope` rotation, logout, or `401`/auth-failure responses.
-   **Closed-app Option B SW wake staging & `ReadCache` ingestion:** When a
    same-origin direct-store `storeApiBase` is configured via `SET_PUSH_CONTEXT`
    (omitted in monolith mode; cross-origin values rejected fail-closed so
    `credentials: 'same-origin'` is never sent off-origin), `clients/web/core/sw.ts`
    still dispatches `showNotification`, app badge updates, and
    `GET /api/push/delta` immediately on Web Push or Chromium `periodicsync`
    (`imp-delta-refresh`), then performs a bounded (`<= 256 KiB` serialized
    UTF-8, `<= 8 s` `AbortController`, `0` Tier 3b archive backfill)
    `POST <storeApiBase>/api/v1/query` pull of `events_page` followed by
    batched `incoming_trees` (using the domain-free `treeQuery` passed via
    `SET_PUSH_CONTEXT`, ordering target `route.thread` first followed by
    deduplicated `edge.put`/`edge.deleted` destinations matching
    `treeQuery.edge_kinds` up to `<= 25` roots). The SW skips the full-payload
    `POST` pull when a visible same-instance tab exists, when `saveData` or
    `slow-2g`/`2g` is active, or when `navigator.storage.estimate()` lacks
    headroom (`max(4 MiB, 10% of quota)` free). On `resync_required: true` or
    `rev_epoch`/`acl_epoch` rotation, staging defers full catch-up to
    foreground reopen rather than wiping or re-downloading the archive; any
    `401` on `events_page` or `incoming_trees` triggers immediate
    `purgeAllSw(true)` and every `await` re-verifies the push epoch (`pEp`) and
    `exp`. Validated bundles stage as `stagedSyncJson`
    (`{ v: 1, eventsPage?, incomingTrees?, treeQuery? }`, `<= 262_144` UTF-8
    bytes) alongside optional `events`, `revEpoch`, `aclEpoch`, and
    `viewerScope` on `StagedDeltaRecord` inside
    `local['imp.push.staged_delta.v1']`. On reopen or drain (paginated up to 8
    calls on native hosts carrying `stagedSyncJson`), lazy `push_client.ts`
    validates byte limits, prototype/secret-key hygiene, partition/fence
    equality (`instanceId`, `principalHash`, `storeId`, `store_uid`,
    `schema_version`, `rev_epoch`, `acl_epoch`, `viewer_scope`), and live plus
    cached `head_seq` monotonicity before feeding `readCache.applyStoreEvents`
    and `readCache.seedIncomingTrees` (`rc:v1:post:query:...` + `pm:` metadata,
    zero duplicated `pm:` index in `sw.ts`), then strips `stagedSyncJson` from
    `local['imp.push.staged_delta.v1']` so no duplicate copy lingers. Note iOS
    PWAs do not support silent push or `periodicsync` at the OS level; iOS PWAs
    catch up on visible notification wakes or one bounded delta on reopen.

#### Cursor-Keyed Page Cache (`/api/feed`, `/api/threads/*`, `snap:*`)

Canonical keys inside `pages` (where `<cur>` is `head` or
`<beforeTs>:<enc(beforeId)>`, and `limit` is clamped to `1..100`):

-   Channel feed (`GET /api/feed?channel=`):
    `feed:ch:<enc(channel)>:l<limit>:c<cur>`,
    `scopeKey = feed:ch:<enc(channel)>`.
-   Thread feed (`GET /api/feed?thread_root_id=`):
    `feed:th:<enc(rootId)>:l<limit>:c<cur>`, `scopeKey = feed:th:<enc(rootId)>`.
    When a reply-ID deep-link resolves to a different `thread_root_id`, store a
    tiny alias record `alias:th:<enc(requestedId)> -> { rootId, channel }` so
    reopening that URL offline hits the cached thread. (Any future `/api/thread`
    route reuses this exact `feed:th:` key contract.)
-   Thread metadata: `thread:lineage:<enc(id)>`
    (`GET /api/threads/{id}/lineage`) and `thread:branches`
    (`GET /api/threads/branches`).
-   Tasks ([`tasks.md`](tasks.md) §7.4):
    `tasks:list:<enc(filterKey)>:l<limit>:c<cur>` and `tasks:detail:<enc(id)>`.
-   Auxiliary redacted snapshots (`kind: 'snap'`, max 128 entries, evicted last
    within `pages`): `snap:mvp_plugins` and `snap:mvp_plugins:<uiVersion>`
    (`pinned: 1`, retaining at most 2 versioned entries — live and warmed/staged
    — so an incomplete upgrade never overwrites the prior warmed manifest),
    `snap:settings` (server-redacted `GET /api/settings`; defensively strip any
    `secret`-control value, including `userValue`, to `"[REDACTED]"`; **never**
    cache `/api/settings/raw`), `snap:settings_aux` (allowlist-sanitized
    `GET /api/plugins/setup` provider-readiness overview with zero raw secrets,
    diagnostics, or vault paths, plus non-sensitive Paired Devices summary with
    zero pairing codes/tokens), `snap:themes`, `snap:channels`,
    `snap:role_pools`, `snap:models_catalog`, `snap:tasks_summary`, and
    `snap:edges` (bounded `v: 2` LRU of at most `256` scopes and `512` incident
    edges hydrated on demand via microtask-coalesced `<= 64`-read
    `StoreRead::Snapshot` batches with `seq`-fenced live SSE and pending-outbox
    delta replay; never a full-store `Edges` dump).

**Synchronous L1 mirror & O(1) LRU index
(`packages/workbench/ui/offline_cache.ts`):**
Each `createOfflineCache` handle maintains a synchronous in-memory L1 page
mirror (`peekPage`), bounded post-first-paint L2->L1 pre-warm (`prewarmL1`,
sliced to `<= 8 ms`, cancelable on abort/epoch/purge/sign-out, `0` network
requests), and O(1) insertion-ordered page/blob LRU metadata indexes
strictly scoped to its validated `(instanceId, principalHash, storeId)`
partition (zero shared cross-partition maps and zero full-store `st.getAll()`
scans on page/blob writes, eviction, stale-marking, or deleted-node stripping).
`peekPage` rejects mismatched scope tuples, stale entries when
`allowStale === false`, expired `maxAgeMs`, and mismatched
`(storeUid, schemaVersion)` fences without resurrecting deleted or evicted
keys. Sign-out (`performInstanceSignOut`), confirmed `401` / auth-required
(`handleAuthRequired`), store reset or `schemaVersion` bump (`syncStoreFence`),
and cross-tab `BroadcastChannel` purges clear L1 + scoped remote caches
synchronously within `<= 100 ms` while preserving `outbox`, `drafts`, and
`staged` (`pinned === 1`) blobs; `QuotaExceededError` runs the §4.2
remote-cache-only eviction cascade, sets `storageDegraded`, and keeps cold or
browser-evicted (e.g., Safari ITP) partitions readable and re-hydratable.

**Tier-aware byte budget, metadata index & freshness rules:** `pages` is
byte-governed (`128 MiB` mobile / `256 MiB` desktop, clamped by
`navigator.storage.estimate()`, `4 MiB` max entry, `16_384` safety cap, no
narrow per-scope thread cap) and keeps payload-free `pm:<key>` metadata rows
atomically in `meta` so boot indexing, `stats()`, fence checks, wipes,
`touch` (throttled `60 s`), `markPagesStale`, and quota `trim` read/write `0`
`pages` payloads (`prewarmL1` ranks `pm:` and reads strictly `<= capN`
payloads; legacy/drifted DBs reconcile via `pages.getAllKeys()` + streaming
cursor). Eviction drops `archive` before `primary` before `snap`, and
`putPages(..., { tier: 'archive', promoteL1: false })` batches background
archive writes without churning L1 RAM (`<= 16 MiB`). On read: emit the
cached page immediately (updating metadata `touchedAt`), and when
`phase === 'live'` revalidate `head` pages, `snap:*`, and any `stale: true`
page in the background unless the active SSE `domain_rev` already confirms the
cached ETag is fresh (`isUrlFresh` skips redundant GETs until a `domain_rev`
bump, reconnect, or explicit refresh; older cursor pages are immutable-window
snapshots and only revalidate when `stale: true` or explicitly refreshed).
Always merge cached feed pages through `mergeHistoryNodes` /
`mergeHistoryEdges` with `remote` (higher `version` or `deleted` wins) and the
`pending` stratum. On SSE `delete_node`, `stripDeletedNode(nodeId, hints?)`
scrubs targeted `{ threadId, channel, kind }` pages in `O(1)` when hinted or
persists a bounded (`1,024`) deleted-node tombstone set in `meta['dt']`
applied lazily on read across `feed`, `thread`, `tasks`, and `read_cache`
pages (cleared on `clearRemoteCache`/purge, falling back to `markPagesStale`
on overflow) so deleted messages never resurrect after an offline reload and
never trigger a full-store payload scan. Never cache `404` or `5xx` responses
as offline hits (except recording `notFound` in memory for the current online
session).

#### Content-Addressed Blob Cache (`/api/blobs/{id}`)

-   Read path (`ImpClient.fetchBlobObjectUrl(blobId, signal)` or the shared
    blob-cache helper): validate 64-hex SHA-256 `blobId`, look up `blobs[id]`.
    On hit, bump `touchedAt` (throttled to once per 60 s) and return a
    ref-counted `URL.createObjectURL(blob)` (revoked when the last subscriber
    unmounts/aborts). On miss while online, fetch `GET /api/blobs/{id}`, store
    in `blobs` (`state: 'cached', pinned: 0`) if `size <= 8 MiB`, and run LRU
    eviction over `pinned === 0` (`state !== 'staged'`) entries to stay within
    `256` entries / `64 MiB` on desktop (`MAX_CACHED_BLOBS_BYTES`) or `32 MiB`
    on mobile (`MAX_MOBILE_CACHED_BLOBS_BYTES`, auto-detected in
    `createOfflineCache` when `maxBlobsBytes` is omitted; `outbox`, `drafts`,
    and `staged` blobs are never evicted). On miss while offline, reject with
    `E_OFFLINE_UNCACHED`.
-   Inline thumbnails: `acquireBlobUrl(blobId, { thumbWidth: 320 | 640 })`
    fetches `GET /api/blobs/{id}?w=320|640` and caches safe inline raster
    bytes under `thumb:<tier>:<sha256>` (`pinned: 0`), never overwriting or
    masquerading as full-res `blobs[id]` on `getBlob`, send, download, or zoom.
    It falls back to cached full-res bytes for `staged` blobs or when offline
    (`E_OFFLINE_UNCACHED`), and to cached or fetched full-res bytes on HTTP
    `422` (rejected/non-raster thumbnail, keeping SVG non-inline). Thumbnails
    share the `pinned === 0` blob LRU cap, accept `element` or `target` for
    viewport revocation, and revoke/wipe in `<= 100 ms` on memory warning,
    store switch, `401`/sign-out, and `BroadcastChannel` purge.
-   Memory warnings: on native iOS
    `UIApplication.didReceiveMemoryWarningNotification` ->
    `window.ImpHost.lifecycle.onMemoryWarning` ->
    `PlatformAdapter.lifecycle.onMemoryWarning` (`clients/web/core/host/platform.ts`) ->
    `attachNativePlatformBridge` -> `OfflineCache.handleMemoryWarning()`
    (`revokeOffscreenBlobUrls()`), revoke active off-screen/unreferenced and
    unpinned `blob:` object URLs without deleting cached IDB records, preserving
    visible, actively playing, pinned, and `staged` blobs. Connected off-screen
    `<img>` elements clear `src` and re-acquire a fresh `blob:` URL via
    `IntersectionObserver` on scroll-back (or directly on the next
    `acquireBlobUrl()` call); stale `release()` calls on revoked leases are
    no-ops.
-   Safety: serve inline `blob:` URLs only for `is_safe_inline_image` MIME types
    (`image/png`, `image/jpeg`, `image/webp`, `image/gif`). Wrap all other blobs
    as `application/octet-stream` for `<a download>` only; never open untrusted
    HTML/SVG inline.

#### Quota-Pressure Eviction Cascade

On `QuotaExceededError` during any IndexedDB write, retry after each step in
order:

1.  Delete oldest 50% of `blobs` where `pinned === 0` and all `archive`-tier
    `pages` where `pinned !== 1` (archive writes themselves yield gracefully
    after evicting older `archive` entries without latching permanent
    `storageDegraded`).
2.  Delete remaining `blobs` where `pinned === 0`, plus oldest 50% of
    remaining `pages` where `pinned !== 1` (`archive` before `primary` before
    `snap`).
3.  Delete all remaining `pages` (`pinned !== 1`), clear `boot_snapshot`, and
    delete oldest 50% of `records` not in `pinsOf(outbox)`.
4.  Delete all remaining `records` not in `pinsOf(outbox)` and delete
    `meta['m']` and `meta['dt']` (preserving pinned `pm:` rows and forcing a
    clean snapshot resync on reconnect).
5.  **Stop.** Never evict `outbox`, `drafts`, `local`, or `blobs` with
    `pinned === 1`. If a durable user write still fails, set
    `storageDegraded = true`, surface an explicit error toast, and retain the
    user's input in the composer rather than falsely reporting `Queued`.

### 4.3 Layer 3 — Offline View Behavior & Status Indicator

**Completeness fix:** In `clients/web/core/state.ts`, track `hasScopeData` per query
(whether `q.ld`, a matching cached record, or a persisted `pages`/scope marker
exists) rather than global `en.size`, and return `'stale-offline'` whenever
`raw === 'offline'` and `!done`. Views **never** clear already-rendered rows on
disconnect, `reconnecting`, or a failed background revalidate.

**Quiet sync indicator:** Keep `topbar.ts`'s `MAX_TOP_STATUS_SLOTS = 2` reserved
for plugins. Add one shell-owned compact status chip in `#pane-topbar` that is
**hidden** when `phase === 'live'` and no visible outbox items exist, and
suppressed during the `2_000 ms` `reconnectMaskMs` window:

-   Offline: `Offline · updated <ago>` (via `formatRelativeTime` on
    `sync.lastSyncedAt`, refreshed every 60 s while visible; plain `Offline` if
    never synced; compact `Offline` / `Offline · 12m` below `768 px` with full
    text in `aria-label` and tooltip so `#pane-topbar` never overflows).
-   Offline with queued writes: appends `· N queued` (excluding `quiet` read
    markers) on wide viewports, or badge count `N` on mobile.
-   Reconnecting / pending / parked: `Reconnecting…` while reconnecting; when
    `live` with `visiblePendingCount > 0`, shows `N pending` immediately at
    frame `0` (`0 ms`, zero grace delay, `accent` tone, spinning) while any
    visible op is unsent/in-flight, switching to `N queued` (`neutral` tone,
    non-spinning) when all visible ops are parked for retry/backoff or blocked
    on a parked/review dependency (`visibleQueuedCount >= visiblePendingCount`).
-   Attention needed (persists when `live`): `N need review` (`warn` tone) when
    `conflictCount + unknownCount + failedCount > 0` (appending
    `· N pending` or `· N queued` in `aria-label` and tooltip when
    `visiblePendingCount > 0`). Below `768 px`, renders as a compact `44×44`
    `alert-triangle` icon button with a `99+`-capped corner count badge (full
    text in `aria-label` and tooltip), and hides in mobile full-screen thread
    view when `review`-only (falling through to `N pending` / `N queued` when
    `visiblePendingCount > 0`, keeping `offline`/`reconnecting` visible, and
    staying anchored while the Sync & Queue popover is open).
-   Activating the chip opens the **Sync & Queue** popover/sheet (§5.4).

**Per-view offline contract:**

-   **Chat (`swarm.feed`, `swarm.thread`, `channels`):** Render cached channels,
    messages, threads, reactions, and `pending` entries immediately. Split
    `shouldAutoFetchHistory` into cache lookup (always runs offline) and network
    fetch (skipped offline) so switching channels/threads and scrolling cached
    history pages work offline. Local `?q=` search/filter and read-state updates
    work offline. Fix `feed.ts` `isOfflineEmpty` to check the *active channel*
    (`channelMessages.length === 0 && !knownEmptyScope && isOffline`), rendering
    `<imp-state-card kind="offline" title="Channel not cached yet">` instead of
    "No messages". Fix `thread.ts` to render
    `<imp-state-card kind="offline" title="Thread not available offline">` (not
    "Thread not found") when `rootMsg === null && isOffline && !hs?.notFound`.
    When older pages are uncached, show a calm inline footer ("Older messages
    unavailable offline"). Uncached attachments render a fixed-size "Unavailable
    offline" chip (0 CLS). Suppress optimistic `looking` / `thinking` activity
    and streaming spinners for queued offline messages.
-   **Tasks ([`tasks.md`](tasks.md) & existing task nodes):** Render
    cached `task` nodes, `subtask_of`/`depends_on` edges,
    `snap:tasks_summary` badge, and cached `tasks:*` pages plus `pending`
    overlays across `Needs Attention`, `Global`, and `tasks.detail`. Local
    `scope` pills, status filters, `?q=` search, and semantic zoom work offline.
    Uncached `task=<id>` deep-links or `Achieved` cursor pages show the
    uncached-only offline card/footer.
-   **Agents (`swarm.agents`, `agent_detail`, `agents_pet`):** Render cached
    `actor`/`agent` nodes plus `snap:role_pools` and `snap:models_catalog`.
    While the client is offline, evaluate `offlineTtlMs` against
    `sync.lastSyncedAt` (not wall-clock `now`) so healthy agents do not all
    falsely flip to `offline` when the user loses connectivity. Local `status`
    filter and `?q=` search work offline; uncached agent/pool details show
    `<imp-state-card kind="offline">`.
-   **Quota (`models.quota`, `models.quota_pill`):** Render cached `models`,
    `quota_buckets`, `quota_samples`, and `usage` rows; replace the stale
    `paused_auth` check with `sync.authRequired` and pause `QUOTA_BG_POLL_MS`
    while `phase !== 'live'`. Local tab, window, and `?q=` filtering work
    offline; only a zero-row uncached store renders the offline card.
-   **Settings (`workbench.settings`):** Hydrate cached redacted
    `snap:settings`, `snap:settings_aux` (Providers + Paired Devices summaries),
    and `snap:themes` synchronously via `peekPage` (with async IDB fallback and
    silent background `ETag`/`304` SWR); local section navigation, `?q=` filter,
    and `Modified` toggle work offline. Device-local theme/density/layout
    preferences remain editable offline; server `config.toml` fields are
    disabled offline (§6.1). If `snap:settings` was never cached, show
    `<imp-state-card kind="offline">` for server sections while **always**
    rendering **Offline & Storage** and (when `auth_required`) **Sign out**.

## 5. Unified Durable Causal Write Queue (Outbox)

### 5.1 Domain-Free `OutboxEntry` Extension

Retire `createMessageOutbox` (`omnibox.ts`), `impromptu-workbench-v1`, and
`feedback.ts`'s in-memory `QueuedFeedbackEntry[]`. Extend `OutboxEntry` in
`clients/web/core/{idb,state}.ts` with optional, domain-free fields:

```ts
export interface OutboxAction {
  readonly kind: string; // registered by plugin/host, e.g. 'blob.upload'
  readonly payload: JsonObject; // JSON-only; binary bytes live in `blobs`
}

export type MergePolicy = 'cas' | 'additive' | 'monotonic';

export interface OutboxEntryExt extends OutboxEntry {
  readonly action?: OutboxAction; // omitted => POST /api/commit with `ops`
  readonly blobRefs?: readonly string[]; // pinned SHA-256 IDs in `blobs`
  readonly mergePolicy?: MergePolicy; // default 'cas'
  readonly coalesceKey?: string; // replaces prior unsent queued op w/ key
  readonly needsProbe?: boolean; // probe /api/ops/<id> before next send
  readonly lastAttemptAt?: number; // epoch ms of last network dispatch
  readonly quiet?: boolean; // true for read markers (hidden from pill count)
  readonly label?: string; // short user-facing summary for queue UI
}
```

-   When `action` is omitted, `drain()` sends `ops` and `preconditions` to
    `POST /api/commit` as today.
-   When `action` is present, `ops` (which may be `[]`) serves strictly as the
    local `pending`-stratum optimistic projection, and `drain()` invokes a
    host/plugin-registered `OutboxActionExecutor(entry, ctx)` (where `ctx`
    provides `storeId`, `signal`, `getBlob(id)`, and `resolveId(id)`). If the
    owning plugin has not finished booting yet, hold the entry until plugins
    settle; if the plugin is disabled, mark `failed` (`validation`) without
    dropping it.
-   **Same-frame persistence & `enqueue()`:** Both `mutate(tx)` (kept for
    compatibility; resolves on settlement) and new `enqueue(tx)` (resolves as
    soon as the IndexedDB `outbox` + `blobs` pin transaction commits) validate
    input, mint a UUIDv7 `clientOpId` (via `mintClientOpId`), append to `sl`,
    publish the `pending`-stratum projection, and open the IndexedDB `readwrite`
    transaction **synchronously in the same frame** whenever `db` is already
    open (fast-pathing past `await conn()`). If the IDB write fails after the
    §4.2 eviction cascade, `enqueue()` rejects and rolls back the optimistic
    slot so the UI never lies about durability.
-   **`SyncStatus` additions:** add `lastSyncedAt: number | null`,
    `failedCount: number`, `visiblePendingCount: number` (excludes `quiet`),
    optional `visibleQueuedCount?: number` (omitted when `0`; counts visible
    `queued` ops with `attempts > 0`, `needsProbe`, or a transitive parked/
    attention dependency), and `storageDegraded: boolean`.

### 5.2 Covered Mutation Families & Server Idempotency

Every non-`blob.upload` mutation carries `client_op_id` (matching
`isValidClientOpId`, sent in body and `Idempotency-Key` header) and is backed by
`Store::commit_with_meta` or `Store::{reserve_op, complete_op, fail_op_unknown}`
so `GET /api/ops/{client_op_id}` resolves **all** of them.

-   **Messages (omni/channel):** `POST /api/commit` via `buildSendMessageOps`
    with client-assigned `id = msg-<uuidv7>` and
    `NodeVersion { id, expected: 0 }` (`mergePolicy: 'additive'`). `dependsOn`:
    any queued `blob.upload` ops for its attachments plus any queued
    `channel.create` op for its channel. When `swarm` is disabled, fallback
    `action: 'reply.send'` calls `POST /api/reply` (upgraded to record
    `client_op_id` via `reserve_op`/`complete_op` instead of post-hoc
    `ui_send_dedupe`).
-   **Thread replies:** Same `POST /api/commit` path with `reply_to` edge.
    `dependsOn` adds the parent message's `clientOpId` when that parent is still
    unacked (even across reloads, resolved from `state.outbox`, not only
    in-memory `bus.pendingSends`).
-   **Drafts:** Persisted in the `drafts` object store (not `outbox`), keyed by
    `omni`, `channel:<id>`, `omni:<scope>:<value>`, `thread:<id>`, `task:<id>`,
    and `feedback:active` (10 min TTL). Omnibox draft records optionally carry a
    backwards-compatible sanitized `origin` (`view`, allowlisted page `params`,
    `chipDismissedToOmni`, and generic `viewLabel`/`contextLabel`/`targetLabel`;
    never `view=drafts`), surfaced in the lazy `workbench.drafts` view
    (`/?view=drafts`, excluding `feedback:active`, transient `/`/`>`/`?`/`#`
    command text, and untouched prefills). Synced across tabs via the
    `BroadcastChannel`
    `imp-wb-v2:<instanceId>:<principalHash>:<storeId>:drafts`; in-memory
    `DraftStore` state clears synchronously on sign-out, 401/purge, and store
    switch (leaving partitioned IDB intact on recoverable 401). Any staged
    attachment in a draft holds `draft:<key>` in `blobs.pinRefs`; sending
    atomically transfers the pin to `op:<clientOpId>` and clears the draft;
    removing/discarding drops the pin (for `/?view=drafts` reversible `Discard`,
    only once the `Undo` toast finalizes without undo).
-   **Staged blob attachments:** On device file pick/paste/drop while offline
    (or on retryable upload failure), enforce `size <= limits.max_blob_bytes`
    (`2 MiB`) and the `64` / `32 MiB` staged cap, compute exact SHA-256 hex
    (WebCrypto `crypto.subtle.digest`, with a tiny pure-TS fallback only for
    non-secure loopback/LAN contexts), write `blobs[sha256]`
    (`state: 'staged', pinned: 1`), and enqueue `action: 'blob.upload'`
    (`POST /api/blobs?filename=`, `ops: []`, `quiet: true` when attached to a
    visible message). Because `blob.id === sha256_hex(bytes)` on the server,
    markdown links and `attachments` arrays need zero ID rewriting. On
    `200`/`201`, verify `res.id === sha256`; once all `pinRefs` clear, flip
    `state` to `'cached'` and `pinned` to `0` (immediately reusable offline). If
    cancelled before upload with empty `pinRefs`, delete the row.
-   **Reactions:** `POST /api/commit` (`TablePut` / `TableDelete` on
    `TABLE_MESSAGE_REACTIONS`), `clientOpId` from `mintClientOpId`,
    `preconditions: []`, `mergePolicy: 'additive'` (exempt from the 24 h
    auto-CAS rule). `dependsOn`: queued target message op and any `inflight`
    reaction op on the same `(messageId, reactionKey)`. Toggling on then off
    while still `queued` (`attempts === 0`) cancels/coalesces the prior entry
    via `coalesceKey: 'rx:' + msgId + ':' + key` (fixing the `preconditions: []`
    coalescing bypass).
-   **Feedback:** `action: 'feedback.submit'` -> `POST /api/feedback` (add
    `client_op_id` dedup via `reserve_op`/`complete_op` right after Store
    persistence + task promotion, before any optional external hook, so retries
    never duplicate feedback nodes or tasks). Store up to `4` screenshot images
    (`<= 4 MiB` capture / `8 MiB` max, `<= 12 MiB` encoded request) as pinned
    `blobs` entries referenced by `blobRefs` (no base64 bloat in `outbox`);
    re-encode to `images[].data_url` inside the executor at drain time.
    `ops: []`; shown in the Sync & Queue popover and feedback button pip.
-   **Channels:** `action: 'channel.create'` -> `POST /api/channels` (optimistic
    `PutNode` for `channel:<name>` via `channelRecordToNode`) and
    `action: 'channel.update'` (topic/description edits only) ->
    `PATCH /api/channels/{id}` with `expected_version` CAS (optimistic
    `PatchNode`). Add `client_op_id` via `reserve_op`/`complete_op` to both
    handlers. Channel delete and server-side rename stay disabled offline
    (§6.1); editing an unsent `channel.create` updates its name/topic in place
    and rewrites `channel:<old>` on its still-queued dependents.
-   **Tasks ([`tasks.md`](tasks.md) §7.4):** `action: 'task.create'`
    (`POST /api/tasks`, client-assigned `task-<uuidv7>` so no server sequence is
    needed offline), `'task.update'` (`PATCH /api/tasks/{id}`), `'task.decide'`
    (`POST /api/tasks/{id}/decide`), and `'task.proposal_resolve'`
    (`POST /api/tasks/proposals/{id}/resolve`), each carrying `client_op_id`,
    `expected_version` CAS (for updates/decisions/ resolutions), and optimistic
    `ops` for the `pending` stratum. `dependsOn` chains onto queued
    parent/prerequisite `task.create` or originating message ops. Server-side
    `api_tasks.rs` validates `subtask_of`/`depends_on` cycles and bumps the
    graph epoch atomically; cycle errors or stale `expected_version` pause in
    `conflict` (`Needs review`). Prior to `api_tasks.rs` landing, direct
    `task`/`goal` edits use `POST /api/commit` with
    `task-<uuidv7>`/`task-<uuidv7>` and `NodeVersion` CAS, never touching
    engine-managed `wl:*` tags.
-   **Views ([`views.md`](views.md) §7.2):** `action: 'views.op'` routes every
    reversible (`two-way`) Views mutation — instance create/clone, move/resize/
    reorder (coalesced per instance while unsent via `vw:mv:<id>[:<prevOp>]`,
    scoped after any preceding pending op to avoid dependency cycles), update,
    selection, nav-pin sync, soft-close/restore, plus `view_annotation`,
    `view_saved_filter`, and `view_record` save/delete — through the
    partitioned outbox against `/api/views/*` 2-phase `client_op_id`
    idempotency (`clients/web/src/views_rpc.rs`) and `GET /api/ops/{client_op_id}` probe
    dedupe. Pending `vi_pending_<op>` creates chain post-create moves, updates,
    pins, and overlays via `dependsOn` with deterministic server-ID
    substitution (backed by `/api/ops/{chainOp}` after reload). `one-way` class
    deletion and staged capability-widening approvals remain online-only with
    `<imp-confirm-gate>` and `E_OFFLINE_ONE_WAY`; Ring 3b/tainted views enqueue
    `0` mutations (`E_TAINT_BLOCKED`).
-   **Read markers:** Always update `local['swarm.read.v1']`
    (`Record<scopeKey, number>`, per channel and thread) immediately offline
    (M1). In M2, also enqueue a `quiet: true` `POST /api/commit` `TablePut`
    (`silent: true`) on a caller-scoped `ui_read_markers` table (keyed by
    `(principal, scope_key)`), `coalesceKey: 'read:' + scopeKey`,
    `mergePolicy: 'monotonic'`. A small server validator in `handle_post_commit`
    (mirroring `validate_and_normalize_reaction_commit_ops`) enforces caller
    ownership and clamps `last_read_seq = max(existing, incoming)` so read
    markers never regress, never conflict, and never wake agents.

### 5.3 State Machine, Causal Drain, Probing & Conflicts

```text
  enqueue() ──> queued (attempts=0) ──[editQueued / cancelQueued]──> (removed)
                  │  ▲
     leader lock  │  │ retryable err / 429 / 5xx / 401 / probe=pending
                  ▼  │ (sets needsProbe=true if sent !== false)
               inflight ──[reload]──> probe /api/ops/<id>
                  │
       ┌──────────┼───────────┬────────────┐
       ▼          ▼           ▼            ▼
     acked     conflict    unknown      failed
   (retire on  (Needs     (Check /     (Edit & retry
   SSE echo)   review)    Retry/Drop)  or Discard)
```

-   **Causal ordering (`dependsOn`):** An entry is runnable only when every ID
    in `dependsOn` (resolved through the `clientOpId` alias map) is `acked` or
    retired. Cycles throw `E_CYCLE_DEP`. A `conflict`, `unknown`, or `failed`
    entry blocks **only** its transitive dependents; unrelated entries continue
    draining in FIFO order.
-   **Strict single-leader drain:** Pass `createLeaderLock()` into `createState`
    using `imp-ui-v2:lock:<instanceId>:<principalHash>:<storeId>:ob`. Acquire
    with `tryLock(..., 0)` (non-blocking `ifAvailable: true`); **never** run
    `drain()` after a lock timeout. On lock acquisition, reconcile in-memory
    `outbox` with IndexedDB before selecting the next runnable entry. On lock
    release, broadcast a nudge on `imp-state-v2:...` so another tab takes over
    if queued work remains. Drain 1 mutation at a time (optionally up to 2
    independent `blob.upload`s ahead of their dependent op). Persist
    `status: 'inflight'`, `attempts + 1`, and `lastAttemptAt` to IndexedDB
    *before* calling the network.
-   **Outbox-first reversible writes & stall timeout (SP-1, SP-2):** Reversible
    `two-way` writes in Chat/Threads/Reactions/Channels (create and
    description-only CAS update), Tasks (create, update, title, link, decide,
    defer, and proposal accept/dismiss/defer), Feedback (text-only on frame `0`;
    media-backed with an immediate preparing count while encoding/staging),
    local Flywheel triage (`defer`, `reject`, `reopen`), and Diff Mode
    (`diff.progress`, `diff.comment.reply`, `diff.comment.resolve`, and local
    `diff.review.submit` — lazy-registered on the host outbox so
    `packages/diff/ui/dist/index.js` stays `<= 680 B` gz) commit through
    `state.enqueue()` at `0 ms` even when `sync.phase === 'live'`, never
    blocking UI actions on a slow or black-holed socket. `one-way`, auth/key,
    admin, host-approval, channel rename/delete, external Flywheel `reject`,
    and external Diff sync/publish remain online-only. Every `/api/commit`,
    `/api/ops/{client_op_id}` `probeOp` (including response-body reads),
    registered action executor, and CAS fallback read is bounded by
    `attemptTimeoutMs` (default `DEFAULT_ATTEMPT_TIMEOUT_MS = 10_000` ms,
    configurable on `StateOptions`, `StoreTransportOptions`, and
    `MountWorkbenchOptions`). On timeout, the per-attempt `AbortSignal` aborts
    and a `TimeoutError` race rejects even if an executor ignores `ctx.signal`,
    marking in-flight attempts `sent: true` -> `queued` (`needsProbe: true`)
    with backoff so single-leader drain never wedges and dropped acks probe
    before retry.
-   **Backoff & triggers:** Honor `Retry-After` (clamped to
    `[250 ms, 300_000 ms]`); otherwise use full-jitter exponential backoff
    `floor(random() * min(30_000, 250 * 2 ** min(10, attempts)))`. Reset backoff
    timers and kick drain on `online`, `pageshow`,
    `visibilitychange -> visible`, SSE `hello`, `resumeAuth()`, or user
    `Retry now`.
-   **Mid-flight dedup probe (`/api/ops/{client_op_id}`):** Whenever an entry
    has `needsProbe === true` or is reloaded from IndexedDB with
    `status === 'inflight'`, call `probeOp` **before** resending (except
    `blob.upload`, which is content-addressed and safely re-POSTed):
    -   `committed` -> transition to `acked` (`ackSeq = seq`), no resend.
    -   `pending` (same `boot_id`) -> keep `queued` (`needsProbe: true`), back
        off and re-probe; never double-POST.
    -   `rejected` -> transition to `conflict` (if `E_CAS_CONFLICT`) or
        `failed`.
    -   `unknown` (prior-boot `pending`) -> transition to `unknown`
        (`Needs review`).
    -   `not_found` (`404 E_OP_NOT_FOUND`) -> if `door === 'two-way'` and
        `now - lastAttemptAt < 6 days` (1-day margin inside the 7-day
        `OP_DEDUPE_TTL_MS`), resend with the **same** `clientOpId`. Otherwise
        move to `unknown` so a pruned dedupe row never double-posts. (For
        `msg-<uuidv7>` with `NodeVersion { id, expected: 0 }`, a late resend
        also hits `E_CAS_CONFLICT` and converges to `acked` when bodies match.)
    -   Probe network failure -> stay `queued` (`needsProbe: true`) and back
        off; never resend blindly.
-   **Post-commit agent wakes:** No separate client wake call is added. When
    queued messages, replies, feedback, or tasks commit in causal order, the
    server's normal `wake_router` and `TaskDispatcher` emit wakes once.
    Deduplicated retries short-circuit before `commit_with_meta` / execution and
    never double-wake agents.
-   **Additive merge vs. CAS conflict (`Needs review`):**
    -   `additive` (messages, replies, new tasks, feedback, reactions) and
        `monotonic` (read markers) merge cleanly without pausing. (Duplicate
        `channel.create` name created concurrently by another user pauses in
        `conflict` so the user can rename or adopt the existing channel.)
    -   `cas` (edits to existing records with `expected_version` / `NodeVersion`
        / `TableVersion`): on `409 E_CAS_CONFLICT`, apply the returned
        `server_record` to `remote`. If all touched fields/tags already
        converged, mark `acked`. If touched fields/tags are disjoint from the
        server's changes (compared against `baseSnapshot`), auto-rebase up to 2
        times with a fresh `clientOpId` (aliased for `dependsOn`). Otherwise
        pause in `conflict` (**`Needs review`**) storing
        `{ serverVersion, serverFields, reason }`. Never silently overwrite
        newer server state.
    -   `401` (`auth_required`): revert unsent (`sent === false`) ops to
        `queued` without incrementing `attempts`; set `needsProbe: true` on
        possibly-sent `two-way` ops (`unknown` for `one-way`); pause draining
        until `resumeAuth()`.

### 5.4 Immediate `Pending` / `Queued` Affordance, Edit/Cancel & Conflicts

-   **Shared `0 ms` commit badge (`resolveCommitBadge`):** Exported from
    `@imp/core/state` and styled via `<imp-badge data-commit-state>`
    (`pending | queued | review`) in `clients/web/components/badge.css` with zero grace
    delay and stable width/line-height (`0` layout shift, preserving
    (`<= 40 px` desktop / `<= 56 px` mobile row density). Non-quiet uncommitted
    messages, replies, channels, task rows/details/proposals, Flywheel triage
    rows, Diff Mode replies/resolves/progress/local review comments, Views
    dashboard tiles/catalog rows/host headers/overlays/records, and Sync & Queue
    items map `queued` (live, unsent, unblocked) and `inflight` to **`Pending`**
    (`neutral`, subtle dashed outline), `queued` (offline, reconnecting,
    auth-paused, `attempts > 0`, `needsProbe`, or waiting on a parked/review
    dependency) to **`Queued`** (`neutral`, dashed surface pill;
    `Queued offline` on offline Flywheel chips), and
    `conflict`/`unknown`/`failed` to **`Needs review`** (`warn` for
    `conflict`/`unknown`, `danger` for `failed`), clearing seamlessly in place
    on `acked`/SSE retirement. Live `Pending` chat messages reuse the inline
    `<imp-message>` header (or compact) `[data-part="pending-badge"]` so no
    extra control strip shifts rows on fast ack. Once `/api/commit` or
    `POST /api/reply` / `PATCH /api/tasks/{id}` acks before SSE or history
    revalidation catches up, client send overlays (`bus.ackedSends` for Chat,
    Thread, and `/btw`; per-client `replyOverlays` for Tasks discussion) retain
    the committed row continuously across outbox retirement, stale pre-send
    `/api/feed` or task `GET` responses, and SSE reconnect/resync until
    confirmed by `id`/`client_op_id`, deleted on server, or wiped on
    sign-out/store/principal switch. Reactions show a muted dashed
    ring with `data-pending`, `data-commit-state`, and `(<label>)` in
    `aria-label`/`title`; `quiet` read markers show no badge. Task overlays
    keep `conflict`/`unknown`/`failed` ops (and their dependents) from
    clobbering newer server rows while retaining the `Needs review` badge.
-   **Edit & cancel before flush:** Add `editQueued(clientOpId, patch)` and
    `cancelQueued(clientOpId, { cascade? })` to `StateController`. Both are
    allowed strictly when `status === 'queued' && attempts === 0` (when
    `phase === 'live'`, acquire the outbox leader lock first so a follower tab
    cannot race an `inflight` transition; return `already_sending` if lost).
    -   `editQueued` updates `ops` / `action.payload` / `blobRefs` in place,
        keeps the client-assigned entity ID, reconciles `blobs.pinRefs`, writes
        IndexedDB, and broadcasts.
    -   `cancelQueued` rejects if transitive `dependsOn` dependents exist unless
        `cascade: true` (UI asks to confirm cancelling `N` dependent items),
        automatically cancels now-orphaned `blob.upload` entries, releases
        `pinRefs` (deleting unuploaded staged blobs), and offers "Restore to
        draft" for messages and feedback.
-   **Resolving `Needs review` / `Failed`:** Both inline and in the Sync & Queue
    popover/sheet, show a compact diff of local vs. `serverFields` with:
    `Keep mine` (re-bases onto `serverVersion` with a fresh `clientOpId`),
    `Take server` (drops the op; prompts if dependents exist), `Edit & retry`
    (`{ merged }` or updated action payload with a fresh `clientOpId` to avoid
    `E_IDEMPOTENCY_MISMATCH`), `Check status` (`checkUnknown`), and `Discard`
    (`dismissOp`).

## 6. Safety Boundary, Storage Controls & Sign-Out Wipe

### 6.1 Offline-Disabled Actions

The following actions are **never** queued offline. While `phase !== 'live'`,
disable their UI controls with an `"Unavailable offline"` tooltip/label **and**
reject them at the command/dispatcher layer with `E_OFFLINE_ONE_WAY` (covering
shortcuts, `/` commands, and WebMCP):

-   **Destructive / bulk:** `DELETE /api/channels/{id}`, server-side channel
    rename (`PATCH /api/channels/{id}` with `name`), `DELETE /api/agents/{id}`,
    `POST /api/agents/bulk`, `DELETE /api/nodes/{id}`,
    `DELETE /api/artifacts/{id}`, `DELETE /api/plugins/{name}`,
    `POST /api/tags/merge`, and any `door: 'one-way'` mutation.
-   **Live agent / server execution:** `POST/PATCH /api/agents*`,
    `POST /api/agents/{id}/{action}`, `POST/DELETE /api/agents/{id}/skills`,
    `POST /api/workers`, `POST /api/roles/pools/{role}/model`,
    `POST /api/steer`, `POST /api/models/refresh`, `POST /api/transcribe`,
    `POST /api/threads/{id}/fork`, `POST /api/inspect/{dry-run,scratch}`,
    `POST /api/dev/rebuild`, `one-way` plugin widget actions, and remote
    attachment-source browse/attach/upload
    (`/api/attachments/sources/{plugin}/{id}/{items,attach,upload}`; local
    device upload stays enabled).
-   **Admin / server config:** `PATCH /api/settings`, `POST/PUT /api/config`,
    `POST /api/plugins*`, `PATCH /api/plugins/groups/{group}/config`,
    `POST/DELETE /api/skills/*`, `POST /api/restart`, `POST /api/upgrade`,
    `POST /api/update/check`, and `POST /api/store`.
-   **Auth / pairing:** `POST /api/auth/login`, pairing, and revoking *other*
    devices. **Exception:** local **Sign out / Disconnect** is always enabled
    offline (§6.3).

### 6.2 Settings: `Offline & Storage` Controls

Add a client-rendered `Offline & Storage` section to `workbench.settings`
(available even offline with no cached `snap:settings`):

-   **Usage & status:** Origin usage/quota from `navigator.storage.estimate()`
    (graceful `Unavailable` fallback), `navigator.storage.persisted()` badge
    (call `persist()` once, best-effort, after the first durable offline
    outbox/draft write), active SW or iOS warmed `ui_version` and ready/skipped
    state (including over-budget or Low Data Mode warm deferral notes),
    `lastSyncedAt`, and per-partition `IdbStorage.stats()` counts/bytes
    (`records`, `pages`, cached `blobs`, staged `blobs`, `outbox`, `drafts`).
-   **Clear offline cache:** Clears `meta`, `boot_snapshot`, `records`, `pages`
    (retaining pinned `snap:mvp_plugins*` while offline so reload keeps
    working), and unpinned `blobs` (`pinned === 0`). **Never** deletes `outbox`,
    `drafts`, `local`, or pinned `blobs`. Keeps the active SW shell (and iOS
    `WKWebsiteDataStore` HTTP cache) while offline; offers
    `Clear app shell & reload` only when online (on iOS, calls
    `PlatformAdapter.offline.clearShellCache()` to clear only
    `[WKWebsiteDataTypeDiskCache, WKWebsiteDataTypeMemoryCache]` +
    `offline_shell`, preserving IndexedDB, `localStorage`, and cookies, then
    reloads and re-warms). When online, immediately triggers a fresh snapshot
    read.
-   **Discard queued writes & drafts:** Shown only when non-empty, gated behind
    `<imp-confirm-gate>` displaying exact counts of unsent ops, staged blobs,
    and drafts.
-   **Sign out:** Shown when `auth_required === true`; invokes §6.3.

### 6.3 Session Expiry vs. Atomic Sign-Out / Disconnect Wipe

-   **Session expiry while offline (no wipe):** Local expiry of a session cookie
    or token while offline — including native mobile's 15-minute
    `imp_ui_session` / `access_token` or 30-day `refresh_token` — or a transport
    error during `PlatformAdapter.auth.refreshSession()` is **never** treated as
    a confirmed `401`. Preserve the cached read view, SW / `WKWebsiteDataStore`
    HTTP-cached assets, `offline_shell`, `outbox`, and `drafts` intact; allow
    cold offline boot (behind optional Zone A biometric lock) and continued
    offline write queueing, pausing only network drain until reconnect.
-   **Recoverable session expiry (confirmed online `401`):** On native mobile,
    first run single-flight `PlatformAdapter.auth.refreshSession()` (rotating
    the 15-minute `imp_ui_session` silently with zero wipe or UI interruption).
    Only if the server still returns a confirmed `401` (expired browser cookie,
    expired `refresh_token`, or expired SSO proxy session — not explicit device
    revocation): pause SSE and outbox drain (`authRequired: true`), and do
    **not** wipe the user's partitioned IndexedDB (`outbox`, `drafts`, or cached
    data). On browsers/PWAs/Android, send `AUTH_EXPIRED` to `/sw.js` (wipes
    `ver:*` containing `private` plugin assets and forces network-only
    navigation) and redirect to the login wall. On native iOS, native clears
    only `[WKWebsiteDataTypeDiskCache, WKWebsiteDataTypeMemoryCache]` (dropping
    `private` plugin assets) and `offline_shell`, then prompts re-auth in Zone A
    / the SSO sheet. Re-authenticating as the same principal resumes the
    partition, re-warms, and drains; signing in as a *different* principal opens
    a distinct `principalHash` partition (or a fresh `pairing_id` after wiping
    the old one on mobile), never exposing the prior user's data.
-   **Explicit Sign out, Disconnect, or device revocation:** If non-`quiet`
    `outbox` entries or `drafts` exist, confirm via `<imp-confirm-gate>` with
    exact counts (skip prompt only on forced remote revocation). Then execute
    atomically (target `<= 100 ms` local wipe, **unconditionally even when
    offline**):
    1.  **Fence & clear memory:** Increment epoch, abort SSE and in-flight
        fetches/drains, cancel checkpoint timers, wipe `StateController` memory,
        and revoke all active `blob:` object URLs.
    2.  **Notify sibling tabs:** Post `{ instanceId }` on
        `BroadcastChannel('imp-ui-v2:purge')`; matching tabs close their
        `IDBDatabase` handles immediately (avoiding `onblocked`), wipe memory,
        and show the signed-out screen.
    3.  **Wipe storage in parallel:**
        -   `purgeInstance(instanceId)`: delete every
            `imp-ui-v2:<enc(instanceId)>:*` DB (union of in-memory `known`,
            `imp.wb.v2:<instanceId>:dbs`, and `indexedDB.databases()`), plus any
            legacy `imp-ui-v1:*`, `impromptu-workbench-v1`, or
            `imp-wb-v2:<instanceId>` DBs; delete `imp.wb.v2:<instanceId>:*`,
            `imp-ui-v2:lock:<instanceId>:*`, and `imp:theme:<instanceId>` from
            `localStorage` and `sessionStorage`. Never call global
            `sessionStorage.clear()` so sibling instances on the same origin
            survive. (Retain `purgeAll()` for full-origin reset.)
        -   `purgeServiceWorkerCaches({ instanceId })`: post `PURGE_AUTH` to the
            SW controller/active worker and delete all
            `imp-sw-v2:<instanceId>:*` (and legacy `imp-sw-v1:*`) `CacheStorage`
            buckets; unregister the SW on Disconnect.
        -   Best-effort `POST /api/auth/logout` (2 s timeout; never blocks local
            wipe). On the server, do **not** emit origin-wide `Clear-Site-Data`
            when `base_path` is non-empty (would wipe sibling subpath
            instances). On native mobile, also invoke
            `PlatformAdapter.auth.signOut()` /
            [`mobile-native.md`](mobile-native.md) §3.5 teardown: cancel any
            in-flight warm, revoke token, detach/deallocate the live
            `WKWebView`, call `WKWebsiteDataStore.remove(forIdentifier:)` on iOS
            (atomically clearing HTTP-cached `/shell.html`, `/assets/*`,
            `/plugin-assets/*`, stack overlays, cookies, `localStorage`, and
            IndexedDB in one shot) or delete the AndroidX `Profile`, delete the
            Tier 1 Keychain/Keystore slot, and remove the Tier 2 row (including
            `offline_shell` and `queued_outbox_count`).
    4.  **Exit:** Navigate to `<base_path>/` (online: server login wall;
        offline: minimal in-memory "Signed out. Connect to sign in again." card
        with zero cached data remaining on disk).

### 6.4 Path-Encoded Execution Zones & Storage/Network Boundaries

Offline and worker isolation is encoded directly in file paths and enforced at
compile time and in `tools/verify/doctor.sh` (`tools/verify/_path_guards.py`,
`[execution-zone]`, shared with downstream stack verifiers):

-   **DOM-free worker zone (`clients/web/core/tsconfig.sw.json`):** `clients/web/core/sw.ts`,
    `clients/web/core/**/*.sw.ts`, `clients/web/core/**/*.worker.ts`, and
    `clients/web/core/host/sse_worker.ts` compile under `lib: ["ES2022", "WebWorker"]`
    and `types: []` (zero `DOM` lib) via `clients/web/scripts/build_frontend.sh`, which
    fails closed if `tsconfig.sw.json` is missing or any `DOM`/`window` API
    leaks in. `*.sw.ts` / `*.worker.ts` files are forbidden outside `clients/web/core/`,
    may import only worker or `*.pure` modules inside `clients/web/core/`, and may not be
    imported directly by main-thread UI (first-party host callers use the
    `@imp/core/host/sw` facade; only `clients/web/core/host/` imports
    `clients/web/core/host/sse_worker.ts`).
-   **Host-only core zone (`clients/web/core/host/`):** `client.ts`, `platform.ts`,
    `store.ts`, `sse_worker.ts`, and `sw.ts` live under flat `clients/web/core/host/`
    (`<= 1` subdirectory under `clients/web/core/`); the lazy server-drive relay lives
    in host-only `clients/web/shell/webmcp_server.ts` outside `@imp/core`.
    `clients/web/src/frame.rs::is_frame_excluded_core_asset` withholds `clients/web/core/host/*`,
    `clients/web/core/sw.js`, and `*.{host,sw,worker}.{js,mjs}` from sandboxed frame
    importmaps, `srcUrl`, `clients/web/src/surface_verify.rs`, and wildcard CORS, and
    `is_frame_excluded_ui_asset` additionally withholds `clients/web/shell/*`,
    `ui/shell_boot.js`, and packed UI ESM chunks
    (`Cross-Origin-Resource-Policy: same-origin` in `clients/web/src/asset_pack.rs` and
    `clients/web/src/static_host.rs`).
    Frame-safe `clients/web/core/` shares `SyncTransport` contracts via zero-runtime
    `clients/web/core/transports/types.d.ts` and may not import `clients/web/core/host/*` or call
    `fetch`, `EventSource`, `Worker`, `SharedWorker`, `WebSocket`,
    `XMLHttpRequest`, `sendBeacon`, `serviceWorker`, or `ImpHost`.
-   **Single storage/network boundary & zero import-time side effects:**
    `clients/web/components/`, `packages/*/ui/`, `clients/mobile/{src,zone-a}/`, and downstream
    `**/ui/` enforce `0` bare `fetch(`, `0` raw
    `localStorage`/`sessionStorage`/`indexedDB` (routing through
    `getWebStorage` / `getIdbFactory` in `@imp/core/idb`), `0` raw
    `new EventSource` (routing through `ImpClient.openSse`), `0` cross-plugin
    `packages/<a>/ui -> packages/<b>/ui` imports, and `0` unguarded top-level
    DOM/network/timer/worker side effects (including IIFEs and `static {}`
    blocks; `clients/web/core/` also forbids top-level network/timer/worker spawns).
    Exactly three zero-import pre-core files carry pinned, subtraction-only caps
    in `OSS_PRE_CORE_RAW_API_CAPS` (and fail if they ever add a static import):
    Layer-1 `clients/web/theme/theme.ts` (`localStorage: 5`, preserving zero-import
    `@imp/theme` and zero-FOUC `imp:theme` bootstrap), standalone
    `clients/web/shell/shell_boot.ts` (`fetch: 1`, `localStorage: 1`,
    `sessionStorage: 2`, `indexedDB: 2`, `ImpHost: 1`, kept outside `clients/web/core/`
    and `clients/web/dist/boot.js` for boot/core gzip budgets), and standalone
    `clients/web/shell/store_http_client.ts` (`fetch: 1`, direct-to-Store HTTP/SSE SDK
    kept outside `clients/web/core/`). See [`mobile-native.md`](mobile-native.md) §4.4
    for Zone A / Zone B rules.

## 7. Must-Handle Edge Cases

-   **First-ever visit while offline:** No SW bucket, warmed iOS
    `offline_shell`, or IDB exists; browser shows offline error (mobile shows
    Zone A offline card). After one completed online boot and warm, cold launch
    in airplane mode renders the full shell and cached view on browsers/PWAs,
    Android, and native iOS `WKWebView`.
-   **Private browsing / blocked IndexedDB:** `createIdbStorage` degrades to
    in-memory maps, sets `storageDegraded = true`, and surfaces a quiet note
    that offline persistence is unavailable across reloads.
-   **iOS Safari / `WKWebView` suspension & eviction:** Flush checkpoints on
    `visibilitychange -> hidden` (not only `pagehide`); note browser-level 7-day
    script-writable storage eviction on un-installed Safari tabs (call
    `navigator.storage.persist()` best-effort; installed PWAs and native
    `WKWebsiteDataStore` script-writable storage are exempt). However, iOS may
    still purge a `WKWebsiteDataStore`'s **HTTP disk cache** under storage
    pressure: a partial or full eviction triggers the §4.1 single-attempt
    fallback to Zone A (clearing `offline_shell` without wiping IndexedDB or
    `outbox`, and without retry loops) until the next online re-warm.
-   **iOS partial warm, deep link & `Vary` traps:** An interrupted `v2` warm
    never overwrites `/shell.html?v=<v1>`, `snap:mvp_plugins:<v1>`, or
    `offline_shell`. Cold offline deep links load the exact
    `/shell.html?v=<warmed_ui_version>` URL and route via `lifecycle.onDeepLink`
    after `ready` (never appending query params that miss the HTTP cache).
    `/shell.html` and hashed assets never emit `Vary: Cookie`, so a rotated or
    expired 15-minute `imp_ui_session` cookie still hits cache.
-   **Non-secure HTTP without `crypto.subtle`:** Use the compact pure-TS SHA-256
    fallback for `principalHash` and staged `blobId` computation (or reject
    offline staging only if unavailable).
-   **Refresh clicked while offline:** Never wipes SW caches; triggers a
    reconnect check or reloads from the pinned `active` shell.
-   **Multi-tab edit/cancel vs. drain race:** Guarded by the outbox leader lock
    when `live`; losing tab receives `already_sending` instead of mutating an
    `inflight` op.
-   **Mid-flight drop + `> 6 days` offline:** `404 E_OP_NOT_FOUND` transitions
    to `unknown` (`Needs review`) instead of risking a duplicate post after
    `OP_DEDUPE_TTL_MS` pruning.
-   **`schemaVersion > 1` & `txOffset` skew:** Offline reload adopts persisted
    `meta.schemaVersion` (never wiping against hardcoded `1`) and persists real
    server `lastSeq` as `lastTxSeq` (excluding synthetic quota `txOffset`).
-   **Deleted message in a cached `/api/feed` page:** Stripped on SSE
    `delete_node` so it cannot reappear after an offline reload.
-   **Subpath-mounted sibling instances:** `/a` and `/b` on one origin have
    distinct `instance_id`s, SW scopes, `imp-sw-v2:<id>:` caches, and
    `imp-ui-v2:<id>:` DBs; signing out of `/a` leaves `/b` untouched.

## 8. Rollout Slices (Single-Change Plan)

Execute in order; each slice is one focused, independently verifiable change.
Every slice keeps `./clients/web/scripts/build_frontend.sh`,
`./tools/verify/doctor.sh --strict` (including gzip budgets),
`./tools/verify/pre_push_audit.sh --fast`, and touched unit/integration tests
green, with zero edits to `core/`, `imp/`, or `clients/web/tests/invariants*.test.ts`.

### M1 — Offline Boot & Read-Through Cache

-   **M1.1 — Shell metadata, `/shell.html`, precache list & private blobs:**
    Touch `clients/web/scripts/build_frontend.sh` and
    `clients/web/src/{asset_pack,server,auth,api_blobs,hot_reload}.rs`. Emit
    `clients/web/dist/shell.html` and serve `GET /shell.html` (hashed CSP,
    `public, max-age=0, must-revalidate`, `ETag` + `304`,
    `Vary: Accept-Encoding` only, zero `Set-Cookie`/user data, ignoring optional
    `?v=<ui_version>`); emit `public, max-age=31536000, immutable` on themed
    icons whose `?v=` matches `logo.cache_key()` and `no-cache` on
    `/manifest.webmanifest` (additive header items may land in a tiny follow-up
    with [`mobile-native.md`](mobile-native.md) `M1.6` before `M2.3` without
    blocking in-flight M1); add
    `imp-{instance-id,base-path,schema-version,hot-reload}` meta tags to
    `render_shell_html`; extend `GET /api/mvp/plugins` with `ui_version`,
    `asset_manifest_hash`, `shell_url`, `ui_assets`, and per-plugin (incl.
    active `[[stack]]` overlay) `assetUrls`; inject `ui_build_id`,
    `instance_id`, and `base_path` in `read_service_worker`; flip
    `GET /api/blobs/{id}` to `private, max-age=31536000, immutable`. *Verify:*
    Rust HTTP tests covering `/shell.html` headers/`ETag`/`304`/`Vary`/`?v=`/
    CSP/no-PII, `?v=<logo_v>` icon `Cache-Control`, `/sw.js` substitution +
    `base_path`, `/api/mvp/plugins` inventory, and `private` blob
    `Cache-Control`.
-   **M1.2 — `imp-sw-v2` atomic `/sw.js` & registration:** Touch
    `clients/web/core/sw.ts`, `clients/web/scripts/build_frontend.sh` (packed `clients/web/dist/boot.js`
    shell loader), and `packages/workbench/ui/shell.ts`. Add
    `instanceId`/`base_path` scoping, `private` `/plugin-assets/*` inside
    `ver:<uiVersion>`, removal of `imm`, bounded-concurrency precache with
    hashed-asset reuse, explicit `active | staged` sentinel, 0-RTT cache-first
    navigation, `/?token=` and `401`/`403` safety, `AUTH_EXPIRED`,
    version-coherent `boot.js` (`snap:mvp_plugins:<uiVersion>` check, refusing
    mixed-version offline imports), offline-safe Refresh (no `location.reload()`
    offline in iOS `WKWebView`), and guarded `registerServiceWorker` (skip Zone
    A, `hot_reload`, and missing SW). *Verify:* unit tests for atomic rollback,
    client pinning, staged upgrade, `base_path` isolation, `401` non-fallback,
    `PURGE_AUTH`, version-mismatch refusal, and offline cold reload.
-   **M1.3 — `imp-ui-v2` IndexedDB & Workbench boot wiring:** Touch
    `clients/web/core/{idb,state}.ts` (plus a plugin helper or trimmed/re-budgeted
    `clients/web/core/cache.ts` per §1), `packages/workbench/ui/shell.ts`, and
    `clients/web/tests/m2a_sync.test.ts`. Add `instanceId` DB naming,
    `pages`/`blobs`/`drafts` stores, `purgeInstance`, `stats()`, quota cascade,
    `imp.wb.v2:<instanceId>:{session,dbs}`, two-phase `boot_snapshot` + fenced
    `records` hydration, view-prioritized snapshot packing, `1_500 ms` +
    `visibilitychange` flush, `schemaVersion` & `lastTxSeq` fixes,
    `lastSyncedAt`, per-query `stale-offline`, and replace
    `createWorkbenchLocalStateStorage` (migrating `imp.wb.local.v1`), and expose
    the combined `purgeInstance` + `purgeServiceWorkerCaches` teardown hook for
    sign-out/disconnect (Settings UI button lands in M3.3). *Verify:* unit tests
    for CRC32 hit/corrupt fallback, Phase-2 checkpoint fence,
    `schemaVersion > 1` reload, `resync` reasons, LRU + quota cascade preserving
    `outbox`/`drafts`/pinned `blobs`, and `purgeInstance` leaving sibling
    instances intact.
-   **M1.4 — Read-through pages/blobs & non-blanking views:** Touch
    `packages/swarm/ui/{history,feed,thread,channels}.ts`,
    `packages/swarm/ui/{agents,agent_detail,message_body}.ts`,
    `packages/models/ui/index.ts`, and
    `packages/workbench/ui/{shell,settings}.ts`. Wire `pages` SWR for
    `GET /api/feed` (channel + thread + reply-ID alias), `/api/threads/*`, and
    `snap:*` (including redacted `snap:settings`, `snap:mvp_plugins`,
    `snap:role_pools`, `snap:models_catalog`, `snap:themes`); wire `blobs` LRU
    and ref-counted `blob:` URLs (via `ImpClient.fetchBlobObjectUrl` when
    present); persist `swarm.read.v1` in `local`; strip deleted nodes from
    cached pages; apply §4.3 non-blanking and uncached-only states across Chat,
    Agents, Quota, and Settings, plus pause `QUOTA_BG_POLL_MS` offline.
    *Verify:* unit + browser checks for cold offline reload, switching cached
    channels/threads, scrolling cached history, uncached channel/thread cards,
    cached blob display + LRU eviction, SSE cursor catch-up on reconnect, and 0
    console/HTTP/overflow errors at mobile and desktop viewports.

### M2 — Unified Durable Causal Outbox & Staged Attachments

-   **M2.1 — Core outbox extensions & leader-lock fix:** Touch
    `clients/web/core/{state,idb}.ts`. Add `OutboxAction`, `blobRefs`, `mergePolicy`,
    `coalesceKey`, `needsProbe`, `lastAttemptAt`, `quiet`, `label`, `enqueue()`
    (same-frame IDB tx), `editQueued`, `cancelQueued` (with `cascade` and lock
    guard), strict non-stealing `createLeaderLock` scoping
    (`imp-ui-v2:lock:...`, `imp-state-v2:...`), `probeOp`-before-retry, 6-day
    TTL guard, and `SyncStatus` additions. *Verify:* deterministic
    `MemoryTransport` tests for causal `dependsOn`, non-stealing multi-tab lock,
    mid-flight drop probe matrix (`committed`, `pending`, `rejected`, `unknown`,
    `not_found` `< 6 d` and `>= 6 d`), `editQueued`/`cancelQueued` + cascade,
    and `additive` 24 h exemption.
-   **M2.2 — Server `client_op_id` parity & `ui_read_markers`:** Touch
    `clients/web/src/{api_feedback,api_feed,api,api_presence}.rs` and
    `packages/swarm/src/`. Wire
    `Store::{reserve_op, complete_op, fail_op_unknown}` into
    `POST /api/feedback`, `POST /api/channels`, `PATCH /api/channels/{id}`, and
    `POST /api/reply` (visible to `GET /api/ops/{client_op_id}`); add
    caller-scoped monotonic `ui_read_markers` validation in
    `handle_post_commit`. *Verify:* Rust tests proving duplicate retries return
    cached outcomes with zero duplicate feedback tasks/channels/replies,
    mismatched payloads return `409 E_IDEMPOTENCY_MISMATCH`, `/api/ops/{id}`
    reports status, and `ui_read_markers` clamps monotonically per caller.
-   **M2.3 — Messages, replies, drafts & staged blobs:** Touch
    `packages/workbench/ui/{omnibox,shell}.ts` and
    `packages/swarm/ui/{bus,graph,feed,thread,message_status}.ts`. Delete
    `createMessageOutbox` and `impromptu-workbench-v1` (with one-time
    migration); move drafts to `drafts`; add SHA-256 staged `blob.upload`
    executor + pin transfer + `dependsOn` chaining; route fallback
    `swarm.message.send` via `reply.send`; suppress optimistic agent activity
    for queued offline messages. *Verify:* offline send +
    reply-to-queued-message + staged image surviving reload, upload-first drain
    order, blob unpin to `cached`, cancel releasing staged blob, and single
    agent wake on commit.
-   **M2.4 — Reactions, feedback, channels & read markers:** Touch
    `packages/workbench/ui/feedback.ts` and
    `packages/swarm/ui/{reactions,channel_crud,feed,channels}.ts`. Replace
    in-memory `QueuedFeedbackEntry[]` with `feedback.submit` + pinned screenshot
    blobs; add reaction `mintClientOpId`, `dependsOn`, and `coalesceKey`; add
    `channel.create` and description-only `channel.update` (CAS) with
    `dependsOn` from queued messages; add coalesced `quiet` `ui_read_markers`
    sync. *Verify:* offline reaction toggle-on/off coalescing and reaction on
    queued message, feedback + screenshot surviving reload and deduplicating on
    drop, offline channel create + post chaining, and monotonic read-marker
    sync.
-   **M2.5 — Tasks outbox integration:** Lands alongside
    [`tasks.md`](tasks.md) (`clients/web/src/api_tasks.rs`, `packages/tasks/ui/`). Wire
    `tasks:*` page caching and `task.{create,update,decide,proposal_resolve}`
    with `task-<uuidv7>`, `client_op_id`, `expected_version` CAS, and
    `dependsOn` chaining (plus `POST /api/commit` CAS for any remaining
    pre-`tasks.md` task UI). *Verify:* offline parent + child task creation,
    offline `task.decide`, CAS conflict and cycle rejection pausing in
    `conflict`, and uncached task offline state card.

### M3 — Status UI, Conflict/Queue Controls & Storage Hardening

-   **M3.1 — Sync pill, queue sheet & `Needs review` UI:** Touch
    `packages/workbench/ui/{topbar,shell}.ts` and
    `packages/swarm/ui/{feed,thread,message_body}.ts`. Add the quiet
    `Offline · updated <ago>` / `N pending` (`N queued` when parked) /
    `N need review` chip, Sync &
    Queue popover/sheet, inline `Queued` edit/cancel (with restore-to-draft and
    cascade confirm), and `Needs review` resolution UI (`Keep mine`,
    `Take server`, `Edit & retry`, `Check status`, `Discard`). *Verify:* unit +
    visual checks at mobile and desktop viewports (hidden when healthy, no
    `#pane-topbar` overflow, `MAX_TOP_STATUS_SLOTS` preserved, keyboard/ARIA
    accessible, full conflict resolution round-trip).
-   **M3.2 — Offline-disabled safety boundary:** Touch
    `packages/workbench/ui/{shell,settings,omnibox}.ts`,
    `packages/swarm/ui/{channel_crud,agent_crud,agents,agent_detail}.ts`,
    `packages/models/ui/`, and `packages/speech2text/ui/`. Disable all §6.1
    controls while offline with `"Unavailable offline"` copy and enforce
    `E_OFFLINE_ONE_WAY` in command handlers. *Verify:* tests asserting every
    §6.1 control and command rejects offline without enqueueing or issuing
    network requests, and re-enables on `live`.
-   **M3.3 — `Offline & Storage` settings, sign-out wipe & E2E suite:** Touch
    `packages/workbench/ui/{settings,shell}.ts`, `clients/web/core/{idb,sw}.ts`, and
    `clients/web/tests/`. Add `Offline & Storage` (quota, breakdown, `persist()`,
    `Clear offline cache`, confirmed queue/draft reset), `Sign out` with
    unsent-work confirmation, `AUTH_EXPIRED` vs. `purgeInstance` + `PURGE_AUTH`
    wiring, and cross-tab/E2E resilience tests. *Verify:* tests covering
    airplane mode + cold reload, mid-flight drop, two-tab single-leader drain,
    `QuotaExceededError`, `401` expiry preserving outbox vs. sign-out wiping all
    IDB + SW + `localStorage` keys in `<= 100 ms` (both online and offline)
    while sparing sibling instances, and `401` re-login as a different principal
    isolating partitions cleanly.

**Native iOS `WKWebView` milestone alignment:** The shared server manifest,
cache headers, and version-coherent `boot.js` land in `M1.1`–`M1.2` above
(paired with [`mobile-native.md`](mobile-native.md) `M1.6`, adding
`PlatformAdapter.offline` web no-op defaults). Tier 2 `offline_shell` /
`queued_outbox_count` and the Zone A offline fallback card land in
[`mobile-native.md`](mobile-native.md) `M2.2`; native iOS
`.returnCacheDataDontLoad` loading, `WKUserScript` subresource-error detection,
boot watchdog, loop-free Zone A fallback, `offline.shell_warm_v1` native
handlers, and `WKWebsiteDataStore.remove(forIdentifier:)` wipe land in `M2.3`;
the in-`WKWebView` `ui_version` warmer, `PlatformAdapter.offline` wiring,
size/throttling gates, and reconnect revalidation land in `M2.4` (with
`Offline & Storage` iOS warm status surfaced in `M3.3` and release regression in
mobile `M3.4`).
