---
title: Mobile Native Companion Apps (iOS & Android)
status: active
summary: Public iOS companion app and canonical Android PWA for self-hosted instances.
updated: 2026-12-30
---

# Mobile Native Companion Apps (iOS & Android)

> **Architecture note (2026-12-30):** Following the Option B cutover
> ([`service-topology.md`](service-topology.md)), `clients/web/src/` is now a stateless
> static PWA host (`clients/web/src/static_host.rs`, `ui_plugin_dep_count = 0`) and
> Store HTTP/SSE lives in `state/http/src/` (wired by
> `imp/src/store_server.rs`); all LOC caps/ratchets (including
> `ui_domain_api_loc`) are removed. Citations below to
> `clients/web/src/{server,sse,api*,mvp_*,*_rpc}.rs` reflect the pre-cutover snapshot.
> The `plugins/` prefix inside the OTA `ui-bundle/` manifest layout (§2.6)
> remains the on-wire bundle path even though source crates live in `packages/`.

> **Android PWA-first note (2026-12-30):** The partial Zone-A-only Android
> native WebView stub, its Gradle build script, and its Android CI workflow are
> retired. **Android is served by the canonical installable PWA**
> (`clients/web/`), giving 100% Web/PWA feature parity and zero WebView skew; a
> Trusted Web Activity (TWA) Play Store wrapper remains an optional future path.
> `clients/mobile/push-relay/` stays intact for iOS APNs push (with its
> existing FCM HTTP v1 module unused). Earlier Android native WebView design
> details below are retained as historical context only.

Architecture and deployment specification for public Apple App Store (iOS) and
Google Play (Android) companion apps that connect to arbitrary self-hosted
Impromptu instances while keeping ~100% of the UI in the existing TypeScript
stack, shipping day-to-day UI and plugin updates with **zero store releases**,
and adding **zero kernel bloat** to `core/`.

Status: **Active** — approved living specification for the M1–M3 rollout
(remaining non-blocking M2/M3 choices tracked in §9).

Pair with `ARCHITECTURE.md`, [`app-host-contract.md`](./app-host-contract.md),
[`concentric-trust-rings.md`](./concentric-trust-rings.md),
[`self-hosting-tiers.md`](./self-hosting-tiers.md), `clients/web/SPEC.md`,
[`offline.md`](./offline.md), and
[`flywheel-publish.md`](./flywheel-publish.md).

--------------------------------------------------------------------------------

## Executive Summary

1.  **Thin two-zone Capacitor shell (`clients/mobile/`), not a rewrite or OTA updater:**
    Package one tiny Capacitor app targeting iOS `WKWebView` (iOS 17.5+) and
    Android System WebView (API 29+, WebView 123+). A **trusted bundled local
    shell (Zone A)**, built with `@imp/{theme,core,components}`, owns
    first-launch onboarding, pairing, the multi-server switcher (§2.4),
    Keychain/Keystore secrets, offline fallback, and a built-in demo mode. Each
    paired server's live TypeScript UI and plugin UIs load as the top-level
    document of a **separate, isolated `InstanceView` WebView (Zone B)** (the
    Home Assistant Companion model). Upgrading a server, installing a plugin, or
    editing a server-side `[[stack]]` overlay (§2.5) updates mobile immediately
    with zero UI/server drift and zero App Store or Play Store releases.
2.  **Formal server/UI contract before native code (M1):** Add an
    unauthenticated discovery handshake (`GET /.well-known/impromptu`, aliased
    at `GET /api/hello`), funnel all HTTP/SSE calls through one `baseUrl`-aware
    `ImpClient` (with a `fetch`-streaming SSE reader for Bearer headers and
    `Last-Event-ID`), emit a reusable static `shell.html` alongside the
    single-binary embedded Rust build, add `[ui].base_path`, and enforce a
    strict three-tier local-state split (§3.5): native Keychain/Keystore
    secrets, a tiny device-only Zone A `InstanceRegistry` (never a local
    `store.db`), and each server's `instance_id`-namespaced `StoreTransport`
    IndexedDB cache/outbox (partitioned on mobile by a client-assigned
    `pairing_id`).
3.  **Strict auth and native-bridge boundary:** Pair via `imp pair` (one-time QR
    or short device code) to mint revocable per-device Bearer access + rotating
    refresh tokens stored in iOS Keychain / Android Keystore, backed on the
    server by a dedicated `0600` database **outside** every `Store` directory
    tree (because raw `store/read` and `store/file_action` are unfiltered
    today). Never expose `window.Capacitor` or refresh tokens to server origins:
    `InstanceView` receives a 15-minute `HttpOnly` session cookie via
    `POST /api/auth/session` and a tiny, main-frame-only, exact-origin-bound
    `window.ImpHost` bridge. `/api/frame/{cap}` keeps its strict CSP untouched
    (and retired `/widget_frame` stays on client fail-closed deny-lists for
    older servers).
4.  **Stateless open-source E2EE push relay (APNs + FCM):** Because APNs/FCM
    signing keys bind to the public app ID, run a tiny standalone Rust relay
    using AEAD-sealed routing tokens (zero user database) and default RFC 9180
    HPKE end-to-end encryption (decrypted in an iOS Notification Service
    Extension or Android `FirebaseMessagingService`), plus a zero-content `wake`
    fallback and direct VAPID Web Push coexistence for PWAs.
5.  **Unified Real-UI demo, live UI hot-reload, store readiness & minimal `imp/`
    touch:** Retire any separate mock demo UI — ship the exact Impromptu Web UI
    (`clients/web/` + `packages/*/ui/dist/`) backed in Demo Mode by a real,
    deterministically seeded `impromptu_store` SQLite database (`demo.sqlite`,
    copied to writable `Application Support` on first launch/update with one-tap
    **Reset Demo Store** and served 100% offline by the embedded in-process Rust
    `store` + `impromptu_ui` runtime, §2.6), pair it with a fail-closed
    content-hashed `ui-bundle-manifest.json` hot-reload bundle loader (SHA-256 +
    optional Ed25519 verification, atomic directory swap, state-preserving
    zero-flash
    reload, and `5 s` boot-handshake auto-rollback to last-known-good or
    app-bundled UI, §2.6), enforce HTTPS by default with clean LAN/Tailscale
    rules, keep an always-reachable native switcher/disconnect/report escape
    hatch, ship via an automated push- and tag-driven TestFlight / Play Internal
    -> Production pipeline (§7), and roll out in small single-change M1 -> M2 ->
    M3 slices (`core/` untouched; `imp/` gets only thin `imp pair` CLI wiring).

--------------------------------------------------------------------------------

## 1. Pre-M1 Baseline Audit

Captured prior to M1 implementation. Note on repository layout: the Axum
HTTP+SSE server, auth/CSRF middleware, SSR shell, asset embedding, and sandboxed
frames live in **`clients/web/src/`** (not `packages/workbench/`).
`packages/workbench/` is the first-party shell plugin providing `Workbench`,
`WorkbenchConfig`,
`EMBEDDED_UI_ASSETS`, `packages/workbench/ui/layouts/default.layout.json`, and
the Workbench TypeScript chrome.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Area | What Exists Today (Verified) | Concrete Gap for Public Mobile Apps |
|---|---|---|
| **HTTP server & routes (`clients/web/src/server.rs`, `clients/web/src/api.rs`)** | Axum router serving `GET /healthz` and `GET /readyz` (`{ ok, store_ok, boot_id, ui_version }`), `GET /api/version`, `GET /api/auth/status`, `POST /api/auth/{login,logout}`, `GET /api/events`, `GET /api/agents/{id}/trajectory`, `GET /api/mvp/plugins`, `POST /api/{read,commit,reply,steer,event}`, `GET /api/ops/{client_op_id}`, `GET /api/feed`, `GET\|POST /api/channels`, `GET\|PATCH /api/settings`, `GET /api/settings/raw`, `POST /api/blobs`, `GET /api/blobs/{id}`, `/api/attachments/sources*`, `/api/artifacts*`, `/api/inbox*`, `/api/presence`, `GET\|POST /api/feedback` (12 MiB cap), `POST /api/transcribe`, `/api/agents*`, `/api/roles/pools*`, `/api/models*`, `/api/plugins*`, `/api/ui/*`, `POST /api/{restart,upgrade}`, `/api/frame`, `/api/frame/{cap}`, `/assets/{*rest}`, `/plugin-assets/{*rest}` (plus cap-scoped `/plugin-assets/<plugin>/<sha16>/<cap>/*` and `/user-assets/<sha16>/<cap>/*`; legacy `/widget_frame` is retired). | No `/.well-known/impromptu` or `/api/hello` handshake (`GET /api/version` sits behind `auth_middleware`). No general CORS layer on `/api/*`. No `[ui].base_path` subpath support. No push/VAPID routes. `imp/src/cli/mod.rs` has `Run`, `Emit`, `Serve`, `Repl`, `Ui`, `Plugin`, `Inspect`, `Upgrade` (no `Pair`). |
| **Auth, session & CSRF (`clients/web/src/auth.rs`, `clients/web/src/server.rs`)** | `validate_bind_and_auth` requires `auth_token` (`--auth-token`, `IMP_UI_TOKEN` / `IMP_UI_AUTH_TOKEN`, `[ui].auth_token`) for `--allow-remote` or non-loopback unless `--no-auth` / `[ui].allow_unauthenticated`. Single static secret checked via `ct_eq` in `Authorization: Bearer` or `imp_ui_auth` cookie (`HttpOnly; SameSite=Lax; Path=/`, `; Secure` only when `X-Forwarded-Proto: https`, matching `clients/web/SPEC.md`). `GET /?token=` sets the cookie and `303`-redirects. `csrf_origin_middleware` runs outside `auth_middleware` on `POST`/`PUT`/`PATCH`/`DELETE`, allowing only `http(s)` origins where `is_loopback_host(oh)` or `(allow_remote && host_matches)`. `resolve_http_caller` defaults to `human_caller()` and accepts `x-impromptu-principal` (blocking `"store"`); `extract_request_human_user` reads standard `x-forwarded-*` / `x-auth-request-*` / `remote-user` headers. | Single shared, non-expiring, non-revocable token stored raw in the cookie; no per-device tokens, refresh, or scopes. `csrf_origin_middleware` rejects `capacitor://localhost` and `https://appassets.androidplatform.net` even for Bearer calls, has no `OPTIONS` preflight, and allows `Origin: https://localhost` even on remote cookie-authed requests. `X-Forwarded-Host` is only honored when `allow_remote = true` (breaks loopback-behind-proxy without a `trusted_proxies` list) and lacks proxy-trust pinning. `/?token=` leaks tokens to logs if used on mobile. |
| **Shell SSR & asset embedding (`clients/web/src/asset_pack.rs`, `clients/web/embedded_assets/`, `clients/web/scripts/build_frontend.sh`)** | `build_frontend.sh` runs parallel `tsc` across root (including `clients/web/core/sw.ts`), `clients/web/theme`, `clients/web/gallery`, and the 4 plugin UIs (`models`, `speech2text`, `swarm`, `workbench`), rewrites `.js` specifiers, enforces gzip budgets (`theme.css <= 4 KiB`, `boot.css <= 8 KiB`, critical boot `<= 30 KiB`), and writes `clients/web/dist/{theme.css,boot.css,boot.js,asset_manifest.json,embedded_assets.in,custom-elements.json,llms.txt}`. Zero-dep `clients/web/embedded_assets` embeds them via `include_bytes!`/`include_str!`; `packages/workbench/src/lib.rs` embeds `EMBEDDED_UI_ASSETS`. `render_shell_html` builds `/` per request with a 128-bit `CspNonce`, `build_v2_shell_csp` (`default-src 'self'`, `connect-src 'self'`, `frame-ancestors 'none'`), `Cache-Control: no-store, no-cache, must-revalidate`, root-relative `/assets/{hash}/ui/*` importmap, `<meta name="imp-{asset-manifest,ui-build-id,user-name,disabled-plugins}">`, inline `#imp-mvp-plugins` JSON, and `Permissions-Policy` (`microphone=(self)` only when `speech2text` is enabled). | No standalone static `index.html` / `shell.html` artifact is emitted for Capacitor packaging or offline precaching. Importmap, CSS links, icon links, and `modulepreload`s are root-relative (no `base_path`). `clients/web/dist/theme.css` uses `light-dark()`, `oklch()`, and `color-mix()`, setting the WebView floor at iOS 17.5+ / Chromium WebView 123+. |
| **Static & plugin assets, blobs (`clients/web/src/asset_pack.rs`, `clients/web/src/api_blobs.rs`)** | `/assets/<sha16>/ui/*` is mounted outside `auth_middleware` (`public, max-age=31536000, immutable`, `Access-Control-Allow-Origin: *`). `/plugin-assets/<plugin>/<sha16>/*` is authenticated (`private, max-age=31536000, immutable`, `Cross-Origin-Resource-Policy: same-origin`, `CSP: default-src 'none'; sandbox`, no wildcard CORS). `POST /api/blobs` caps payloads at `DEFAULT_MAX_BLOB_BYTES` (2 MiB; `MAX_BLOB_BODY_LIMIT` 4 MiB) and returns root-relative `"/api/blobs/{id}"`. `GET /api/blobs/{id}` serves safe inline images or sandboxed `application/octet-stream` attachments. | `GET /api/blobs/{id}` sits behind `auth_middleware` yet emits `Cache-Control: public, max-age=31536000, immutable` (risks shared-proxy caching; should be `private`). Cross-origin `<img src>` and `<script type="module">` cannot attach `Authorization: Bearer` headers without either a same-origin session cookie or `fetch` -> `blob:` URLs. |
| **SSE & sandboxed frames (`clients/web/src/sse.rs`, `clients/web/src/frame.rs`)** | `GET /api/events` sends 15s `keepalive`, `Cache-Control: no-cache, no-transform`, `X-Accel-Buffering: no`, and named events (`hello`, `ready`, `store_event`, `ui_construct`, `resync`, `store_changed`, `frontend_reload`, `update_available`, `plugin_status`, `trace_delta`, `trace_reset`, `ui_drive_req`). `parse_sse_cursors_and_since` parses `?cursors=<store_id>.<store_uid>.<seq>[@<schema_version>],...`, `?since=`/`?since_seq=`, and `Last-Event-ID` (scalar or vector). `DEFAULT_SSE_RESYNC_MAX_GAP = 2_000`, `SSE_REPLAY_BATCH_CAP = 256`. Single frame sandbox: `POST /api/frame` + single-use `GET /api/frame/{cap}` (60s TTL, 256 KiB cap, blob-free, `default-src 'none'`, `connect-src 'none'`, `sandbox allow-scripts`, `frame-ancestors <origin>`, `is_frame_excluded_core_asset` withholds `clients/web/core/host/*`, `clients/web/core/sw.js`, and `*.{host,sw,worker}.{js,mjs}`, enforces `Origin == resolved_origin`; legacy `GET /widget_frame` is retired to `404` / `401` before auth, while client deny-lists retain it for older servers). | `drain_store_cursor` emits scalar `id: <ev.seq>` (not a dotted cursor vector), so raw `Last-Event-ID` only merges cleanly on single-store streams. `frame-ancestors 'none'` on `/` and `<origin>` on `/api/frame/{cap}` mean instance UIs **must** be top-level documents in their own WebView, never `<iframe>`d inside `capacitor://localhost`. |
| **Transports & ad-hoc callers (`clients/web/core/host/client.ts`, `clients/web/core/host/{store,sse_worker}.ts`, `clients/web/core/transports/*`, plugin UIs)** | `clients/web/core/host/client.ts` now provides the shared `ImpClient` wrapper (see M1 status; gap column below retains the pre-M1 audit baseline). `store.ts` (`createStoreTransport`) accepts `baseUrl`, `fetch`, `createEventSource`, reads `x-imp-store-{uid,schema-version,floor-seq,seq}`, and force-reopens SSE after `>= 10s` hidden. `sse_worker.ts` multiplexes `/api/events` via `SharedWorker` (`imp-sse-v2`) with `direct` fallback. `frame.ts` (`FrameTransport`) provides `imp-frame-v1` over private `MessageChannel` (64 KiB, 60/s, burst 120). `memory.ts` provides deterministic `createMemoryTransport` with `op_dedupe` and `probeOp`. `packages/models/ui/` makes zero direct `fetch`/storage calls (only `target="_blank"` in `quota_drawer.ts`). | `store.ts` and `probeAuthStatus` hardcode `credentials: 'same-origin'`; `sse_worker.ts` defaults to `new EventSource(u, { withCredentials: true })` (no `Authorization` header) and ignores `baseUrl` in `SharedWorker` `onconnect`. `packages/workbench/ui/shell.ts` omits `baseUrl`, makes root-relative `fetch('/api/...')` calls (settings, restart, reply, blobs, attachments, feedback, read, feed, `mvp/plugins`, `models/refresh`, `version`, `auth/status`), opens a **second** bare `new EventSource('/api/events')`, and checks `startsWith('/plugin-assets/')`. `packages/swarm/ui/{agent_crud,channel_crud,history,graph,message_body,emoji_catalog}.ts`, `packages/speech2text/ui/dictation.ts` (`/api/transcribe*`), and `clients/web/components/frame.ts` (`/api/frame`) also assume root-relative paths. |
| **PWA, SW, layout & storage (`clients/web/static/`, `clients/web/core/{sw,idb}.ts`, `packages/workbench/ui/`)** | `manifest.webmanifest` (`display: "standalone"`, `start_url: "/"`, `scope: "/"`, 4 icons) is themed per request by `render_themed_manifest`; icons are rendered by `logo.rs`. `sw.ts` (`imp-sw-v1:`, `Service-Worker-Allowed: /`) implements atomic `ui_version` precache and `<= 100ms` `PURGE_AUTH`. `render_shell_html` sets `viewport-fit=cover, interactive-widget=resizes-content`; `clients/web/theme/tokens.css` defines `--imp-inset-{top,right,bottom,left,kb}`. `parseWorkbenchParams` already parses `?view=`, `?channel=`, and `?thread=`. | `registerServiceWorker` has **zero** production callers (`shell.ts` only observes passively). `sw.ts` `okRes()` rejects `no-store` and `private`, so neither `/` nor `/plugin-assets/*` can be precached today. No `push` event listener. Storage lacks `instance_id`: `idb.ts` uses `imp-ui-v1:<principalHash>:<storeId>` and `purgeAll()` wipes all `imp-ui-v1:*` + all `sessionStorage`; `omnibox.ts` uses flat `impromptu-workbench-v1` (drafts + outbox) and `BroadcastChannel('impromptu.workbench.drafts')`; `shell.ts` uses `imp.wb.local.v1`, `imp.wb.layout.v1`, `imp.ui.lastAutoReloadBuildId`; `theme.ts` uses `imp:theme`. `default.layout.json` omits `channel` from `document.params`. |
| **Store & idempotency (`state/store/src/*`, `clients/web/src/api_{ops,presence,feedback}.rs`)** | `StoreSyncMeta` (`store_uid`, `schema_version`, `head_seq`, `events_floor_seq`) reads from one SQLite WAL snapshot. `op_dedupe` (`PRIMARY KEY (caller, client_op_id)`, 7-day `OP_DEDUPE_TTL_MS`, 50k rows, 64 KiB outcome) supports 2-phase `reserve_op`/`complete_op`/`fail_op_unknown`/`op_status` with `boot_id`. `ProtectedWrites` guards `human_only_tables`. | `rpc_server.rs` `METHOD_STORE_READ` and `METHOD_STORE_TRY_READ_TABLE` do **not** enforce `StoreSessionAuth` or per-caller filtering, `METHOD_STORE_OPEN_SIBLING` opens sibling `.db` files in `store.db`'s parent directory, and `METHOD_STORE_FILE_ACTION` (`store/file_action`, `Read`/`Exists`) reads any non-dot-prefixed subdirectory file under `store.db`'s parent directory (`sqlite.rs`) without `StoreSessionAuth`—so device auth secrets cannot live in `Store` or anywhere under its parent directory tree. `POST /api/reply` calls `record_send_dedupe` *after* `reply_in_store` (non-atomic on crash). `POST /api/feedback` does not consume the `idempotency-key` header sent by `shell.ts`. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 2. Wrapper, Two-Zone Architecture & Update Model

### 2.1 Wrapper Tradeoffs

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Option | UI Reuse & Plugin UIs | Store Presence & Native APIs | Update Velocity | Verdict |
|---|---|---|---|---|
| **PWA only** ("Add to Home Screen") | 100% existing TS + dynamic plugin UIs | No App Store / Play Store listing; no Keychain, Share Sheet, QR scanner, or biometrics; weaker iOS storage retention; direct VAPID Web Push (iOS 16.4+) | Instant on server upgrade | **Keep as first-class browser tier** (benefits from M1 + VAPID), insufficient as a public store app |
| **Thin Capacitor shell** (`WKWebView` + Android System WebView) | 100% existing TS (`@imp/*`, Workbench, plugin UIs) | Single `clients/mobile/` project for iOS + Android; Keychain/Keystore, APNs/FCM, QR, Share in/out, haptics, biometrics, insets | Instant for server-served UI/plugins; store releases only for native/SDK changes | **Recommended** |
| **Pure Swift + Kotlin WebView shells** | 100% existing TS | Same native APIs, slightly smaller binary | Same as Capacitor | Unnecessary duplication of pairing UI, plugin glue, and build tooling across two platforms |
| **React Native / Expo or pure native UI** | Rewrites all custom elements; dynamic plugin UIs still need a WebView | Native widgets + `expo-updates` OTA | JS OTA (subject to store rules); two UI stacks to keep in parity | **Rejected** — violates single-TS-core goal |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 2.2 Update Model: Server-Served UI vs. OTA JS Bundles

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Dimension | Bundled Local Shell + Server-Served Instance UI (**Chosen**) | Bundled UI + Custom OTA JS Bundles (e.g. Capgo) |
|---|---|---|
| **Arbitrary self-hosted versions** | Zero UI/server/plugin skew: each server serves the exact TS UI and `/plugin-assets/<plugin>/<sha16>/*` matching its API and installed plugins. | Must maintain N-version API compatibility in one client bundle, and still load plugin UIs remotely. |
| **Day-to-day updates** | Instant whenever the operator upgrades `imp` or reloads a plugin; zero store release, zero central OTA CDN. | Requires signing keys, bundle hosting, rollback manifest, and staged rollout infra. |
| **Store compliance** | Well-established companion pattern (Home Assistant, DiscourseHub, Nextcloud): app renders the user's own self-hosted server, never alters its own binary or declared purpose. | Higher scrutiny under Apple Guideline 2.5.2 and Google Play Device and Network Abuse policy if downloading self-updating app code outside the store. |
| **Offline & cold boot** | Bundled Zone A shell boots in 0-RTT (picker, demo, fallback); after one online warm, `InstanceView` cold-boots the full cached server UI offline on its own origin (`/sw.js` on Android; `WKWebsiteDataStore` `ui_version` warming + `.returnCacheDataDontLoad` `/shell.html` on iOS, §3.3) over IndexedDB + outbox. | Instant offline boot of full core UI from local bundle, even on a brand-new server. |
| **Trust boundary** | Server JS runs in its own isolated origin/WebView with **no** `window.Capacitor`. | Downloaded OTA bundle would run on the privileged local origin unless separately sandboxed. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**Store-policy notes:** Under Apple App Review Guideline 2.5.2 and Google Play's
Device and Network Abuse policy, the app must **never** download native/DEX/JAR
code or use remote JS to change the app's primary purpose or bypass review.
Content-hashed UI bundle hot-reloads (§2.6) strictly update interpreted web
assets (`HTML`/`JS`/`CSS`/`SVG`/images/fonts/JSON/static asset metadata) inside
isolated `WKWebView` / `WebView` instances (never Zone A's native-credential
shell or native binaries), remain fail-closed with SHA-256 (and optional
Ed25519) verification plus a one-tap **Pin to App-Bundled UI** / **Reset to
Bundled UI** control, and preserve the exact companion workspace purpose. To
satisfy Apple Guideline 4.2 (Minimum Functionality—not a bare repackaged web
page), `clients/mobile/` ships genuine native capabilities: QR/device-code pairing,
multi-instance management, Keychain/Keystore + optional biometric lock, E2EE
APNs/FCM notifications with an iOS Notification Service Extension, OS Share
Sheet / `ACTION_SEND` ingestion, haptics, and a 100% offline embedded real-UI +
seeded SQLite demo runtime (§2.6). Do
not bundle a central third-party mini-app or plugin storefront in `clients/mobile/`
(keeping plugin installation on the operator's own server and avoiding Apple
Guideline 4.7 storefront obligations). Store releases happen only when changing
native code, Rust `store`/`ui` bridge contracts, permissions, icons, or OS
target SDKs.

### 2.3 Two-Zone WebView Topology (`clients/mobile/`)

In Capacitor, listing a remote host in `server.url` or `server.allowNavigation`
injects the **entire** `window.Capacitor` bridge into that origin. For a public
app connecting to arbitrary user-supplied servers, that is unacceptable.
`clients/mobile/` therefore splits execution into two strictly separated zones:

```text
+-----------------------------------------------------------------------+
| Native App Container (clients/mobile/: iOS 17.5+ / Android API 29+)           |
|  - Keychain (App Group) / AndroidKeyStore, keyed by client pairing_id |
|  - Native URLSession / OkHttp (discovery, pair, refresh, session)     |
|  - Always-reachable native escape hatch (switch / disconnect / report)|
|                                                                       |
|  [Zone A: Trusted Shell WebView]     [Zone B: InstanceView (per pair)]|
|  Capacitor primary WebView           Dedicated WKWebView / WebView    |
|  iOS: capacitor://localhost          Top-level: https://<host><base>/ |
|  Android: https://appassets.         Partition:                       |
|    androidplatform.net                 iOS: WKWebsiteDataStore(uuid)  |
|  allowNavigation: []                   Android: WebView Profile(id)   |
|  Has: window.Capacitor (local only)  Has: NO window.Capacitor         |
|  Owns: picker, QR/code pairing,      Has: frozen window.ImpHost       |
|    demo launcher, hot-reload pin,      (main-frame + exact origin)    |
|    settings, offline/skew fallback   Demo: in-proc 127.0.0.1 + SQLite |
|                                      Contains: <imp-frame>            |
|                                        /api/frame/{cap} (NO ImpHost)  |
+-----------------------------------------------------------------------+
```

-   **Why `https://appassets.androidplatform.net` on Android:** Capacitor's
    default `https://localhost` collides with loopback assumptions
    (`is_loopback_host` in `clients/web/src/auth.rs`). Setting `server.hostname` to
    `appassets.androidplatform.net` gives the bundled shell a distinct,
    non-loopback origin.
-   **Why top-level `InstanceView` instead of an `<iframe>`:** Loading
    `https://<host><base_path>/` as the top-level document preserves
    `frame-ancestors 'none'` on `/`, `frame-ancestors <origin>` on
    `/api/frame/{cap}`, and `Cross-Origin-Resource-Policy: same-origin` on
    `/plugin-assets/*` with zero CSP relaxation.
-   **Small, stable native surface:** `clients/mobile/` uses only secure storage, push
    notifications, QR/barcode scan, share in/out, haptics, app lifecycle +
    keyboard/insets + optional biometrics, and one custom `InstanceView` plugin
    (~300–500 LOC each in Swift and Kotlin). `clients/mobile/` sits outside the Cargo
    workspace; `core/`, `imp/`, `packages/`, and `clients/web/` never import from it.
-   **iOS `WKWebView` Service Worker constraint:** WebKit disables
    `navigator.serviceWorker` in `WKWebView` unless a host is listed in
    `WKAppBoundDomains` (capped at 10 static domains in `Info.plist`), which
    cannot cover arbitrary self-hosted servers. `clients/web/core/sw.ts` already returns
    `supported: false` cleanly when absent and serves browsers/PWAs plus Android
    `WebView`. On iOS `InstanceView`, full-UI cold offline launch works without
    a Service Worker by warming the active `ui_version` precache asset set into
    each pairing's isolated `WKWebsiteDataStore(forIdentifier:)` HTTP cache
    while online and loading `<base_path>/shell.html?v=<warmed_ui_version>` with
    `URLRequest.CachePolicy.returnCacheDataDontLoad` on the exact paired origin
    when offline — opening the existing partitioned IndexedDB cache
    (`boot_snapshot` `<= 512 KiB` + outbox) directly, and falling back to the
    bundled Zone A offline card only before the first warm or after cache
    eviction/failure (§3.3, [`offline.md`](./offline.md) §4.1).

### 2.4 Zone A Connection & Multi-Server Switcher UI

Zone A (`clients/mobile/src/`) ships the initial connection flow and multi-server
switcher using the existing `@imp/{theme,core,components}` packages (zero second
UI framework; `@capacitor/*` imports stay confined to `clients/mobile/src/`). All
server-list metadata comes from the device-only `InstanceRegistry` (§3.5).

-   **Cold-boot routing:**
    -   *Zero saved servers:* open the first-launch onboarding screen directly.
    -   *One or more saved servers:* when `active_pairing_id` is set and
        `prefs.auto_open_last_instance` is `true` (default), pass optional
        biometric unlock and check connectivity / run a bounded (`3 s`)
        handshake probe. When reachable, verify identity/protocol (failing
        closed on `instance_id` mismatch, TLS failure, or incompatible protocol,
        §3.4), refresh `imp_ui_session`, and load `InstanceView` online. When
        offline or unreachable due to a transport/DNS/timeout error (and the
        pairing holds Tier 1 credentials and is not flagged `Re-pair required`,
        `Identity changed`, or `Update needed`), cold-boot the cached full UI on
        the paired origin — iOS loads
        `<base_url>/shell.html?v=<warmed_ui_version>` with
        `.returnCacheDataDontLoad` when `offline_shell` is set (§3.3); Android
        loads `<base_url>/` via its `/sw.js` cache. Stay in Zone A on the
        offline/status card (status, `queued_outbox_count`, retry, and switcher)
        if never warmed, if the cached offline boot fails/was evicted (single
        attempt, no loop), or on confirmed online `auth_required` / version skew
        (offline session expiry never blocks cached boot, §3.3).
    -   *Notification tap or `impromptu://open` deep link:* resolve and activate
        the targeted `pairing_id` directly (§5.4).
-   **First-launch onboarding & "Add Server" flow:**
    -   *Server URL entry:* normalizes input (defaults to `https://`, strips
        trailing `/`) and probes `GET /.well-known/impromptu` (falling back to
        `GET /api/hello`, §3.1) with inline status: probing, verified
        (`display_name`, `ui_version`, TLS badge or explicit cleartext-LAN
        warning), pre-M1 legacy / version-skew message (§3.4), or unreachable.
    -   *Scan QR / paste link:* requests camera permission just-in-time to scan
        an `impromptu://pair?v=1&...` or unified
        `https://<host>[:port][<base_path>]/pair#code=<secret>` code from
        `imp pair` or Workbench Settings (manual paste accepts both formats
        without requesting camera permission). Always pauses on an **origin
        confirmation** screen showing exact scheme, host, port, `base_path`, TLS
        status, and `display_name` before calling `POST /api/auth/pair/exchange`
        (§4.2).
    -   *8-char `imp pair` device code:* paired with URL entry (e.g.
        `K7M4-P9Q2`, Crockford Base32, case-insensitive, auto-hyphenated), with
        an optional editable device label and clear errors for expired,
        5-attempt-burned, or rate-limited codes.
    -   *OIDC, Tailscale & reverse-proxy SSO handoff:* shows "Sign in with SSO"
        when `auth_modes` includes `"oidc"` (`ASWebAuthenticationSession` /
        Chrome Custom Tabs PKCE, §4.3). If discovery returns a `302` or HTML IdP
        gate, offers the bridge-less proxy-SSO auth sheet or optional
        per-instance proxy service-token headers (stored strictly in Tier 1).
        Tailscale `https://<node>.<tailnet>.ts.net` and `*.beta.tailscale.net`
        URLs pair directly (bare hosts normalize to `https://`; cleartext
        `http://` is rejected on `100.64.0.0/10`, `fd7a:115c:a1e0::/48`,
        `*.ts.net`, and `*.beta.tailscale.net`); entering a bare Tailscale
        CGNAT/ULA or unreachable LAN address surfaces a concise
        `imp up --tailscale` + `imp pair` hint. When non-TLS discovery fails on
        a Tailscale host while holding a pairing code, Zone A keeps the
        unconsumed code strictly in memory (300 s default TTL, never persisted
        or exchanged) and shows a Tailscale check card with **Retry** and
        **Cancel** (wiping on cancel, host/code edit, or expiry).
    -   *One-tap offline `Try Demo`:* visible on first launch (and in the
        switcher footer). Launches the **exact full Impromptu Web UI** (`clients/web/` +
        `packages/*/ui/dist/`, zero bespoke mock screens) in an isolated Demo
        `InstanceView` backed by a real in-process Rust `impromptu_store` +
        `impromptu_ui` loopback server over a writable copy of the bundled
        `demo.sqlite` sample Store (`Application Support/ui-bundles/` +
        `Application Support/demo/store.db`, §2.6), with one-tap **Reset Demo
        Store** and **Exit Demo** via the native escape hatch (100% offline, no
        `InstanceRegistry` entry, no pairing credentials; satisfies §6 store
        review).
-   **Saved server list & fast switcher:**
    -   *Entry points:* `PlatformAdapter.openInstanceSwitcher()` from Workbench
        chrome, the always-reachable non-spoofable native escape hatch (edge
        gesture / compact native overlay control plus Android system back,
        §4.4), or cold boot when no active server is selected.
    -   *Embedded presentation (`switcher.embed_v1`, iOS):* Workbench's Servers
        page keeps its own top and bottom bars and asks the host to place the
        trusted Zone A web view over its content box (`switcher.setFrame`); the
        active server stays open underneath. Zone B is untrusted, so the host
        accepts frames only from the active slot, clamps them to that web view,
        refuses frames below 280x200 pt, and briefly ignores touches after the
        view appears or jumps. Zone A covers the window while it shows a dialog,
        menu, or sheet (`switcher.setFullscreen`). Every exit (navigation,
        opening or disconnecting a server, slot loss, Zone A or Zone B reload or
        crash) restores the full-window layout, and the host emits
        `switcherDismissed` when it was the one to end it. If the host refuses
        the first frame, Workbench falls back to `openInstanceSwitcher()`.
    -   *Per-server row:* at most two lines (one on wide screens): effective
        display name (local user `alias` if set, else server `display_name`,
        else host), **status badge** (`Connected`, `Online`, `Offline`,
        `Re-pair required`, `Update needed`, or `Identity changed`),
        `tabular-nums` unread count from decrypted push `badge` or last
        foreground state (hidden at `0` and cleared on open), address without
        its scheme, an `Insecure HTTP` badge for cleartext LAN, queued offline
        writes, and the relative `last_active_at` where it fits. The row's menu
        opens **Server details** (normalized `base_url`, TLS/LAN indicator,
        `protocol_version` / `ui_version`, account, shared spaces, push mode,
        `last_connected_at`, `last_active_at`) and, where the server supports
        it, **Push notifications** (off, encrypted, or wake only).
    -   *Fast switching:* tapping a row activates its isolated Zone B
        `InstanceView` (using the same cold-offline `.returnCacheDataDontLoad`
        path when unreachable and warmed, §3.3) and updates `active_pairing_id`
        and `last_active_at`. Keep a bounded LRU of warm `InstanceView`s (1–2
        instances) to respect mobile memory limits; evicting an idle WebView
        cancels any in-flight asset warm and never deletes its persistent
        partition or `offline_shell` record.
    -   *Actions:* **Add another server** (reuses onboarding; warns if
        `(origin, base_path, instance_id)` is already paired), **Rename alias**
        (device-local override in `InstanceRegistry`; never mutates server
        `[ui].instance_name`), **Push notifications** toggle (`e2ee` / `wake` /
        off, hidden if unsupported by cached `capabilities`), **Sign out /
        Disconnect & Revoke** (confirms that any unsent offline drafts/outbox
        items for that instance will be discarded, then runs the atomic
        three-tier revoke and wipe in §3.5), **Report / Feedback** (always
        reachable even if a server is unresponsive or hostile: optional
        `POST /api/feedback` to the instance or local/app-support report link,
        §6), and **App settings** (device theme default, optional biometric
        lock, `auto_open_last_instance`, app and `ImpHost` bridge version).

### 2.5 Stacks & Server-Side Customization

**Stacks live, are edited, and execute strictly on the paired server — never
inside the iOS or Android app bundle.** Each server resolves its ordered
bottom-to-top `[[stack]]` layers (`core/src/stack.rs`, e.g. `base`/`oss` ->
`org` -> `user`) via `resolve_stack`, merging config leaf keys
(`merge_config_leaf_keys`) and resolving explicit `plugin.toml` manifests plus
declarative `Skill`, `Theme`, and `Layout` units (`InferredPluginKind`) with
`StackProvenance`. The mobile app stores no stack checkout and runs no stack
resolver or compiler.

-   **Editing & execution from mobile:** Users on iOS and Android steer stack
    changes the same way as on desktop — chatting with an agent or adjusting
    stack configuration in Workbench Settings inside Zone B. All file edits,
    workspace isolation, TypeScript stripping, builds, and tests run on the
    paired server inside its `user` stack overlay (or a proposed isolated
    prototype slot under `~/.config/impromptu/prototypes/<slug>/`; see
    [`flywheel-publish.md`](./flywheel-publish.md) §2). The phone needs zero
    local repository, toolchain, or filesystem access, and every edit stays
    automatically in sync across paired mobile and desktop clients. Mutations
    require an `owner`-scoped device session (`read_only` receives `403`, §4.2)
    and remain subject to server-side `PinnedPolicyGroup` protection
    (`enforce_stack_mutation_policy` / `validate_pinned_policies_unmodified`):
    unprivileged agents cannot mutate `[[stack]]`, weaken lower-layer
    `kind = "policy"` groups, or spawn unapproved upper-layer or
    `cmd_overridden` executable `cmd` plugins without operator approval.

**Delivery to paired mobile clients by layer:** Because Zone B renders each
paired server's live UI (§2.2–§2.3), every server-side stack layer reaches iOS
and Android with **zero app rebuild and zero store release**; only new native OS
capabilities cross the store-release boundary:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Layer / Change Kind | Server-Side Action | Mobile Delivery (iOS & Android) | Store Release? |
|---|---|---|---|
| **Config, prompts, skills & agent definitions** | Leaf-merged across `[[stack]]` and hot-reloaded in place (e.g. `config/reload` and server-side skill/agent loading). | Picked up on the next turn with zero client reload or asset fetch. | **No** |
| **TS/CSS, themes, declarative UI & plugin frontend bundles** | Rebuilt or overlaid on the server (`themes/`, `panes/`/`widgets/`, `windows/`/`layouts/`, Node >= 22 `strip_typescript_cached` TS overlays, `/plugin-assets/<plugin>/<sha16>/*`), advancing the 16-hex `ui_version`. | Zone B invalidates and reloads via `ui_version` (SSE `frontend_reload` / `hello`, including `css_only` updates, or handshake/resume), fetching new content-addressed `/assets/<sha16>/ui/*` and `/plugin-assets/*` URLs (swapping the `ver:<uiVersion>` SW bucket on Android/PWA, and atomically staging changed plugin trees + `/shell.html?v=<ui_version>` into `WKWebsiteDataStore` on iOS with `10 s` churn debounce and per-server size caps, §3.3). | **No** |
| **Out-of-process (`cmd`) & in-process Rust plugins** | Out-of-process plugins reload on the server with zero kernel rebuild (operator-approved when new or `cmd_overridden`); in-process Rust plugins compile and stage in a server workspace/binary restart. | New tools, API routes, and plugin UI panels appear immediately in Zone B. `mode = "module"` UIs share the instance's main-frame `ImpHost`; untrusted third-party plugin UIs stay in `ViewSpec` or `<imp-frame>` with no `ImpHost` (§4.4). | **No** |
| **Native OS capabilities, permissions & extensions** | None — stacks cannot extend native code or add `ImpHost` operations. | New OS permissions, native SDKs/Capacitor plugins, `ImpHost` bridge ops, or OS extensions (e.g. iOS Share Extension, WidgetKit, NSE, App Intents; Android `AppWidget`, `ACTION_SEND`, background services) ship only in `clients/mobile/`; stacks consume only the fixed, versioned `ImpHost` bridge (`imp-host-v1`, §4.4). | **Yes** (App Store / Play Store, §7.3) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

Stack UIs must feature-detect `PlatformAdapter.capabilities` /
`ImpHost.capabilities` and fall back cleanly to web defaults on older mobile
builds (§3.4).

-   **Optional prototype / staging-slot preview:** Before promoting a candidate
    stack, users can preview it on-device in two ways: (a) toggle a proposed
    in-instance prototype slot on or off against the shadowed lower layer inside
    the same Zone B `InstanceView`
    ([`flywheel-publish.md`](./flywheel-publish.md) §1–§2), or (b) pair a
    parallel dev/staging server slot (distinct origin/port or `base_path`, with
    its own `[ui].auth_dir` and `instance_id`) as a separate entry in the Zone A
    switcher (§2.4). A staging slot never redirects a production `InstanceView`
    outside `(pairedOrigin, base_path)` (blocked by §4.4's navigation guard) and
    never shares production's `pairing_id` partition.
-   **Personal promotion vs. team / upstream sharing:** Both run server-side and
    are triggered from mobile in one tap; the server holds all VCS credentials,
    workspaces, and build tooling while iOS and Android act purely as the remote
    control and review surface.
    -   *Personal:* promote the edit into the paired server's own `user`
        `[[stack]]` overlay (or promote a verified staging slot to the
        operator's primary instance) — immediately live on all paired devices.
    -   *Team / upstream:* invoke the proposed `[flywheel.publish]` ("Send
        Patch") pipeline in [`flywheel-publish.md`](./flywheel-publish.md)
        (draft) to extract and scrub the minimal diff, verify it in a clean
        ephemeral workspace, attach test and visual receipts in a `PatchBundle`,
        and open a PR, mail a changelist, or export an offline patch bundle (an
        outbound `DoorClass::OneWay` review action — never silent auto-submit;
        the local overlay retires once landed in the synced base revision). To
        share outside upstream, operators can likewise publish a reusable stack
        or plugin repository from the server for other self-hosted instances to
        mount as a `[[stack]]` layer.
-   **Multi-instance stack isolation:** Zone A (onboarding, pairing, switcher,
    `InstanceRegistry`, `Try Demo`, and the native escape hatch) is static and
    bundled in the app binary; no server's `[[stack]]` can theme, override, or
    inject code into Zone A or another server. Each paired server's resolved
    stack, themes, layouts, and cached assets stay isolated inside Zone B's
    per-`pairing_id` OS WebView partition and per-`instance_id` Tier 3 storage
    and cache keys (§3.5), so switching servers in Zone A switches stacks with
    zero cross-instance leakage and **Disconnect & Revoke** wipes cached stack
    assets atomically. If a buggy `user` overlay breaks Zone B rendering, the
    non-spoofable native escape hatch (§4.4) still returns to Zone A so the user
    is never trapped. Pre-auth discovery (`/.well-known/impromptu`, §3.1) never
    exposes stack or plugin inventory.
-   **App Store & Google Play compliance:** Consistent with §2.2, §2.6, and §6,
    stacks satisfy **Apple App Review Guideline 2.5.2** and **Google Play's
    Device and Network Abuse policy** because the app never downloads or
    executes native binaries, DEX/JAR code, Capacitor plugins, or self-updating
    Zone A bundles, and never alters its binary, permissions, or declared
    companion purpose. Like Home Assistant or Grafana, it connects to a
    user-operated server whose web UIs and automations the user configures
    server-side, rendered in an isolated WebView without `window.Capacitor`. To
    stay outside **Apple Guideline 4.7** storefront obligations, `clients/mobile/`
    includes no central third-party stack or plugin catalog; mounting shared
    stack repositories and installing plugins remain server-side operator
    actions.

### 2.6 Unified Real-UI Demo, Seeded Sample SQLite Store & Atomic UI Hot-Reload

The bespoke Zone A mock demo UI is retired completely: Demo Mode and Connected
Mode ship and render the **exact same Impromptu Web UI** (`clients/web/` + built-in
`packages/*/ui/dist/`), backed in Demo Mode by a real `impromptu_store` SQLite
database (`demo.sqlite`) and `impromptu_ui` HTTP/SSE API surface running
in-process. Every Workbench navigation, channel/thread reply, task transition,
agent view, flywheel view, diff/artifact preview, declarative view, search, and
theme toggle executes against the canonical application stack with zero
hand-maintained duplicate UI and zero network dependency.

1.  **Deterministic UI bundle + `demo.sqlite` build sync
    (`clients/mobile/scripts/sync_bundle.sh`):**
    -   A single idempotent command builds `clients/web/` and `packages/*/ui/` via
        `clients/web/scripts/build_frontend.sh`, compiles Zone A
        (`clients/mobile/scripts/build.sh`), stages `clients/mobile/www/`, stages the confined
        `clients/mobile/bundle/ui-bundle/` overlay tree (`ui/**` plus each plugin's
        `plugin.toml`, `ui/*.css`, `ui/layouts/*.json`, and `clients/web/dist/**` in
        exact `impromptu_ui` layout plus `ui-bundle-manifest.json`), and invokes
        the standalone Rust `imp-mobile-demo seed` binary (`clients/mobile/rust/`) to
        generate `clients/mobile/bundle/demo.sqlite` and
        `clients/mobile/bundle/demo.manifest.json` straight from the canonical
        `impromptu_store` schema.
    -   The sample fixture stays intentionally compact and cohesive (~160 KiB
        `#sudoku` game development workspace: 2 concise threads / 6 messages, 5
        Sudoku tasks with dependency/review state, 2 agents + 1 human owner, 1
        compact unified diff and design-note knowledge doc, 1 live declarative
        progress view, and 1 light Flywheel verification snapshot), and every
        node and edge is validated against the strict first-party
        `GraphSchemaRegistry` at seed time so schema drift fails fast at build
        time.
    -   `clients/mobile/rust/` lives outside the root Cargo workspace (`core/`, `imp/`,
        `packages/`, and `clients/web/` never depend on it) and builds both the host
        `imp-mobile-demo` CLI and `libimpromptu_mobile.a` (`aarch64-apple-ios`
        and iOS Simulator via `clients/mobile/ios/scripts/build_rust_phase.sh`) exposing
        a narrow, panic-safe C ABI (`clients/mobile/rust/include/impromptu_mobile.h`).
2.  **Writable `Application Support/demo/store.db` & one-tap reset:**
    -   On Demo Mode launch, `EmbeddedDemoController` / `EmbeddedDemoServer`
        copies the read-only bundled `demo.sqlite` atomically into
        `Application Support/demo/store.db` whenever absent or whenever the app
        version or bundled `demo.sqlite` SHA-256 has advanced (clearing stale
        `-wal`/`-shm` sidecars via `demo/store.meta.json`), preserving
        interactive user edits across relaunches of the same build while
        auto-refreshing on every app update.
    -   Tapping **Reset Demo Store** (native escape hatch or `impZoneA`
        `demo.reset`) stops the store handle cleanly, removes `store.db` and
        `-wal`/`-shm` sidecars, atomically re-copies the read-only bundled
        `demo.sqlite`, and reloads `/?channel=sudoku` cleanly without mutating
        the app bundle.
    -   The embedded `impromptu_ui` server binds strictly to loopback
        `127.0.0.1:0` with `allow_remote = false`, `allow_unauthenticated =
        false`, and a per-boot 256-bit random `auth_token` injected as an
        `HttpOnly; SameSite=Strict` `imp_ui_auth` cookie into an isolated
        `WKWebsiteDataStore.nonPersistent()` Demo `WKWebView` (zero exposure to
        other local processes, zero outbound network navigation, and zero writes
        to Tier 1 Keychain, Tier 2 `InstanceRegistry`, or any paired server's
        Tier 3 partition).
3.  **Fail-closed content-hashed Live UI Hot-Reload Bundle Loader
    (`UIBundleManager`, `clients/mobile/src/ui_bundle.ts`):**
    -   `ui-bundle-manifest.json` (`schema_version: 1`) enumerates `ui_version`,
        `asset_manifest_hash`, `min_app_version`, `plugins`, sorted confined
        relative `files` (`{ bytes, sha256 }`), and optional `signature` +
        `key_id` (Ed25519 over the canonical unsigned manifest payload).
    -   Update sources: (a) a paired Impromptu host (when discovery `ui_version`
        advances and the host exposes `<base>/ui-bundle/ui-bundle-manifest.json`
        over HTTPS) or (b) the single-origin HTTPS OTA release channel published
        by `.github/workflows/ui-bundle.yml` and
        `clients/mobile/scripts/publish_ota_bundle.sh` to GitHub Pages
        (`https://www.danielsuo.com/impromptu/ui-bundle/ui-bundle-manifest.json`,
        overridable via `Info.plist` `IMPUIBundleManifestURL`, using the GitHub
        Pages custom domain directly so all relative `ui/**` and `plugins/**`
        assets serve on the same HTTPS origin with zero cross-origin `301`/`302`
        redirects or `http://` downgrades; `danielsuo.github.io` `301`-redirects
        to `http://www.danielsuo.com`, and `ui-bundle.yml` verifies direct HTTP
        `200` post-deploy with `--max-redirs 0`). Unattended launch/foreground
        release-feed checks (`>= 300 s` cooldown, online-only) activate strictly
        when `Info.plist` `IMPUIBundlePublicKeyHex` pins a valid 64-hex Ed25519
        verifying key (injected in CI from `vars.IMP_UI_BUNDLE_PUBLIC_KEY_HEX`
        and paired with `secrets.IMP_UI_BUNDLE_ED25519_PRIVATE_KEY`); unpinned
        builds never fetch an unsigned public release feed.
        `clients/mobile/scripts/release_meta.py` classifies UI-only commits
        (`ios_delivery: "ui-only"`, preserving `ota_min_app_version` at the most
        recent native iOS release so installed TestFlight apps update without an
        IPA rebuild) separately from native, `clients/mobile/rust`, `store`, and
        `clients/web/src` commits (`ios_delivery: "native-ios"`, triggering both
        `.github/workflows/ios.yml` TestFlight upload with fresh `ui-bundle/` +
        `demo.sqlite` and an OTA publish with bumped `min_app_version`).
        Updates are skipped while **Pin to App-Bundled UI** is enabled or when
        `ui_version` is quarantined.
    -   **Guideline 2.5.2 allowlist & strict boundary checks:** Every manifest
        entry must be a normalized relative path under `clients/web/` or `plugins/`, free
        of `..`, backslashes, control bytes, encoded traversal, or symlinks,
        within bounded per-file and total-bundle byte caps, and carrying an
        allowlisted interpreted asset extension (`.html`, `.js`, `.mjs`, `.css`,
        `.json`, `.svg`, `.png`, `.jpg`, `.jpeg`, `.webp`, `.ico`, `.woff2`,
        `.woff`, `.webmanifest`, `.txt`, plus static `plugins/<id>/plugin.toml`
        metadata). Native/executable code (`.dylib`, `.so`, `.a`, `.wasm`,
        `.sh`, `.py`, Mach-O/ELF binaries) is unconditionally rejected.
    -   **Atomic stage, verify, swap & instant rollback:** Files download into
        `Application Support/ui-bundles/.staging-<uuid>/`; every file's byte
        count and SHA-256 digest (plus `clients/web/dist/asset_manifest.json` presence,
        zero unlisted files, and zero symlinks) are verified before atomically
        renaming the staging directory to
        `Application Support/ui-bundles/<ui_version>/` and atomically swapping
        the `Application Support/ui-bundles/current` pointer (temp symlink +
        POSIX `rename(2)`), preserving the previous verified version for instant
        rollback and marking `pendingBootVersion = <ui_version>` in
        `state.json`. The embedded `impromptu_ui` `UiAssetOverlay` serves the
        new bundle immediately on the next request.
    -   **State-preserving reload & `5 s` boot handshake:** The Demo (or
        connected) `WKWebView` snapshots the current viewport and route
        (`pathname + search + hash`), reloads to the preserved route with zero
        flash, and starts a `5 s` boot-ready watchdog monitoring Workbench shell
        mount, navigation errors, WebContent crashes, and CSP
        `securitypolicyviolation` events. On boot-ready confirmation,
        `pendingBootVersion` clears and older unreferenced bundles are pruned.
        On any digest/signature mismatch, corrupt bundle, CSP or navigation
        failure, `5 s` boot timeout, or cold-launch detection of an unconfirmed
        `pendingBootVersion`, `UIBundleManager` atomically restores the previous
        verified bundle or the app-bundled `www/ui-bundle/`, quarantines the
        failing `ui_version` to prevent retry loops, and reloads cleanly. Users
        can toggle **Pin to App-Bundled UI** or tap **Reset to Bundled UI** at
        any time in Zone A Settings or the native escape hatch.

--------------------------------------------------------------------------------

## 3. Formal Server / UI Contract

### 3.1 Discovery & Capability Handshake

Serve one unauthenticated, `Cache-Control: no-store` handler at both
`GET /.well-known/impromptu` (canonical RFC 8615 path) and `GET /api/hello`
(fallback when a reverse proxy reserves `/.well-known/` or mounts under a
subpath). Add both to `is_public_auth_exempt_path` in `clients/web/src/auth.rs`. The
response exposes **no** secrets, user handles, store data, or plugin inventory:

```json
{
  "service": "impromptu",
  "instance_id": "inst_9f4c2a1e8b7d4051a3c6e2f01948b7d2",
  "display_name": "Home Lab",
  "protocol_version": 1,
  "min_protocol_version": 1,
  "ui_version": "7c3a91e4f0b28d11",
  "asset_manifest_hash": "4e8b12c9a03f7715",
  "schema_version": 1,
  "min_client_schema": 1,
  "base_path": "",
  "auth_modes": ["device_pair", "bearer_token", "cookie"],
  "capabilities": [
    "sse.cursor_vector",
    "ops.dedupe_v1",
    "auth.device_tokens",
    "auth.session_bridge",
    "frame.cap_v1",
    "blobs.v1",
    "feedback.v1",
    "push.relay_e2ee_v1",
    "push.relay_wake_v1",
    "push.webpush_v1"
  ],
  "limits": { "max_blob_bytes": 2097152, "sse_max_gap": 2000 },
  "push": {
    "enabled": true,
    "modes": ["e2ee", "wake"],
    "webpush_vapid_pubkey": null
  },
  "oidc": null
}
```

-   **`instance_id` vs. `store_uid` vs. `pairing_id`:** `store_uid` identifies
    one SQLite `Store` and changes on `POST /api/store` or DB rebuild; `boot_id`
    changes per restart. `instance_id` is a random 128-bit ID persisted once in
    `<auth_dir>/instance_id` (§4.1). `display_name` is `null` unless
    `[ui].instance_name` is explicitly set (no hostname leak). On mobile, every
    Keychain slot and WebView partition is keyed by a **client-generated**
    UUIDv4 `pairing_id` bound to `(origin, base_path, instance_id)` so a
    malicious server B cannot spoof server A's `instance_id` to collide with A.
-   **Truthful push discovery:** `[ui.push]` is opt-in (`enabled = false`,
    `allowed_relays = []`, `vapid_subject = null`). When disabled, discovery
    returns `push: { enabled: false, modes: [], webpush_vapid_pubkey: null }`
    and omits all `push.*` capabilities. When enabled, `push.relay_e2ee_v1`,
    `push.relay_wake_v1`, and `modes: ["e2ee", "wake"]` appear only when
    `allowed_relays` is non-empty; `push.webpush_v1` and the unpadded base64url
    65-byte `webpush_vapid_pubkey` appear only when `vapid_subject` is set.
    `vapid_subject`, private keys, and subscriptions are never exposed.
-   **Discovery order:** Normalize user input (default to `https://`, strip
    trailing `/`), probe `<url>/.well-known/impromptu`, then `<url>/api/hello`
    on `404`. Reject `service !== "impromptu"`. If the probe receives an HTML
    page or `302` to an external identity provider, enter the reverse-proxy SSO
    flow (§4.3).
-   **Subpath support (`[ui].base_path`):** Default `""`; when set (e.g.
    `"/impromptu"`), prefix emitted URLs in `render_shell_html`,
    `manifest.webmanifest` (`id`, `start_url`, `scope`, `icons`), `sw.js`
    (`Service-Worker-Allowed`, `IMM_RE`, `DENY_RE`), `Set-Cookie` `Path=`,
    `api_blobs.rs`, and `/api/mvp/plugins`.

### 3.2 Unified `baseUrl` HTTP/SSE Client (`clients/web/core/host/client.ts`)

Replace all ad-hoc root-relative `fetch('/api/...')` calls and the duplicate
`new EventSource('/api/events')` in `packages/workbench/ui/shell.ts` with one
injected `ImpClient` passed to `createStoreTransport`,
`createHttpWorkbenchBackend`, `clients/web/components/frame.ts`, and plugin UIs (`swarm`,
`speech2text`):

```ts
export type AuthStrategy =
  | { readonly kind: 'cookie' } // browser & server-served InstanceView
  | {
      readonly kind: 'bearer'; // bundled shell, headless, or external host
      readonly getAccessToken: (forceRefresh?: boolean) => Promise<string>;
    };

export interface SseOpenOptions {
  readonly lastEventId?: string;
  readonly signal?: AbortSignal;
}

export interface ImpClient {
  readonly baseUrl: string; // "" (same-origin root), "/imp", or full origin
  readonly instanceId: string;
  resolveUrl(path: string): string;
  isPluginAssetUrl(url: string): boolean;
  fetch(path: string, init?: RequestInit): Promise<Response>;
  json<T>(path: string, init?: RequestInit): Promise<T>;
  openSse(path: string, opts?: SseOpenOptions): EventSourceLike;
  fetchBlobObjectUrl(blobId: string, signal?: AbortSignal): Promise<string>;
}
```

-   **`fetch`-streaming SSE in Bearer mode:** Native `EventSource` cannot send
    `Authorization` or a custom `Last-Event-ID` header. When
    `auth.kind === 'bearer'`, `openSse` uses `fetch` + `ReadableStream` to parse
    SSE frames into the existing `EventSourceLike` interface
    (`clients/web/core/host/sse_worker.ts`), attaching
    `Authorization: Bearer <access_token>` and `Last-Event-ID` (cursor vector).
    In `cookie` mode, it uses `credentials: 'same-origin'` (and `EventSource` or
    `fetch`-SSE). On `401`, `ImpClient` invokes `getAccessToken(true)` (or
    `PlatformAdapter.auth.refreshSession()`) **once** via a single-flight lock
    before retrying or surfacing `auth_required`.
-   **`SharedWorker` scoping:** Pass `baseUrl` and `instanceId` into the worker
    name (`imp-sse-v2:${instanceId}`) and init message in browsers; set
    `useSharedWorker: false` (`direct` mode) inside mobile WebViews.
-   **Multi-store SSE `id:` parity:** Update `drain_store_cursor` in
    `clients/web/src/sse.rs` to emit the comma-joined cursor vector
    `<store_id>.<store_uid>.<seq>@<schema_version>,...` across subscribed stores
    as the SSE `id:` when more than one store is subscribed, matching
    `parse_sse_cursors_and_since`.
-   **CORS & CSRF for Bearer callers:** Native Zone A calls use `URLSession` /
    `OkHttp` (no CORS). When the bundled shell calls `/api/*` directly from JS,
    `clients/web/src/server.rs` answers `OPTIONS` and returns
    `Access-Control-Allow-Origin` **only** for `capacitor://localhost`,
    `https://appassets.androidplatform.net`, and explicit `[ui].cors_origins`,
    **never** setting `Access-Control-Allow-Credentials: true`, and exposing
    `x-imp-store-{uid,schema-version,floor-seq,seq}`. In
    `csrf_origin_middleware`, verify `Origin` strictly for cookie-authenticated
    mutations (and restrict `is_loopback_host(oh)` to requests whose `Host` is
    also loopback, closing the remote `Origin: https://localhost` gap); allow
    cookie-less requests authenticated exclusively via `Authorization: Bearer`,
    plus cookie-less `POST /api/auth/pair/exchange` and `POST /api/auth/token`
    from native callers (no `Origin`) or the allowlisted shell origins above.
-   **Blobs:** Change `GET /api/blobs/{id}` from `public` to
    `private, max-age=31536000, immutable`. Server-served `InstanceView` loads
    `<img src>` directly with its `HttpOnly` session cookie; Bearer-mode callers
    use `fetchBlobObjectUrl` (revoking URLs on unmount).

### 3.3 Pure Static Shell Artifact

Extend `clients/web/scripts/build_frontend.sh` to emit a self-contained static
`clients/web/dist/shell.html` alongside `asset_manifest.json` and `embedded_assets.in`:

-   Uses relative `./assets/<sha16>/ui/*` importmap entries, zero per-request
    user data, and build-time SHA-256 CSP hashes for the inline importmap and
    `theme_bootstrap` (no runtime nonce needed).
-   When `#imp-mvp-plugins` and `<meta name="imp-user-name">` are absent, the
    packed `boot.js` loader reads `imp.wb.v2:<instanceId>:session` and the
    version-matched `snap:mvp_plugins:<uiVersion>` (or matching
    `snap:mvp_plugins`) from IndexedDB, falling back to
    `client.json('/api/mvp/plugins')` and `client.json('/api/version')` when
    online and refusing mixed-version imports when offline
    ([`offline.md`](./offline.md) §4.1).
-   **Single-binary default preserved:** `clients/web/embedded_assets` continues
    embedding the exact same bundle into the Rust binary. `GET /` keeps
    `render_shell_html` (per-request 128-bit `CspNonce`, inline
    `#imp-mvp-plugins`, `modulepreload`s) purely as a 0-RTT optimization.
-   **Cacheable offline shell, headers & shared manifest:** Expose the
    non-personalized, auth-exempt static shell at `GET <base_path>/shell.html`
    (accepting and ignoring an optional `?v=<ui_version>` query parameter) with
    `Cache-Control: public, max-age=0, must-revalidate` (**never** `no-store`),
    a deterministic `ETag` + `304 Not Modified`, zero `Set-Cookie` /
    `Pragma: no-cache`, and `Vary: Accept-Encoding` only when compressible
    (never `Cookie`, `Authorization`, `Accept`, `Origin`, `Sec-Fetch-*`,
    `Sec-CH-Prefers-Color-Scheme`, or `*`). Pair it with content-hashed
    `/assets/<sha16>/ui/*` (`public, max-age=31536000, immutable`),
    `/plugin-assets/<plugin>/<sha16>/*` (`private, max-age=31536000, immutable`,
    `Cross-Origin-Resource-Policy: same-origin`), matching `?v=<logo_v>` themed
    icons (`public, max-age=31536000, immutable`; bare/stale `no-cache`), and
    `/manifest.webmanifest` (`no-cache`, SW only). Both `/sw.js` and native iOS
    `WKWebView` consume the **single** authenticated `GET /api/mvp/plugins`
    (`no-store`) manifest (`ui_version`, `asset_manifest_hash`, `shell_url`,
    `ui_assets`, and per-plugin / active `[[stack]]` overlay `assetUrls` — zero
    new endpoint; full header table in [`offline.md`](./offline.md) §4.1).
    Permit `sw.ts` to cache same-origin `/plugin-assets/<plugin>/<sha16>/*`
    strictly inside `imp-sw-v2:<instanceId>:ver:<uiVersion>` (wiped by
    `PURGE_AUTH`), and wire guarded `registerServiceWorker` in `shell.ts`
    (browsers/PWAs and Android `WebView`).
-   **Capacitor & embedded real-UI reuse:** `clients/mobile/scripts/sync_bundle.sh` (and
    `clients/mobile/scripts/sync_web.sh`) deterministically stages `clients/web/dist/shell.html`,
    `assets/<sha16>/ui/*`, and every built-in `packages/*/ui/dist/` pack into
    `clients/mobile/www/` for Zone A, alongside the confined content-hashed
    `clients/mobile/bundle/ui-bundle/` pack (`ui-bundle-manifest.json`, including
    `plugins/*/ui/{*.css,layouts/*.json,dist/**}`) and the seeded
    `clients/mobile/bundle/demo.sqlite` sample Store for the embedded Real-UI Demo
    (§2.6).

#### Native iOS `WKWebView` Asset Warming & Cold Offline Boot

Because `navigator.serviceWorker` is unavailable in iOS `WKWebView` for
arbitrary self-hosted origins (§2.3), native iOS pairs in-WebView HTTP-cache
warming with `.returnCacheDataDontLoad` on the exact paired origin (canonical
warmer & header rules in [`offline.md`](./offline.md) §4.1):

-   **In-`WKWebView` warming & atomic `ui_version` upgrade:** Each
    `WKWebsiteDataStore(forIdentifier: pairingUUID)` maintains a WebKit
    `NetworkProcess` HTTP disk cache separate from `URLSession` /
    `URLCache.shared`, so warming runs inside the active foreground Zone B
    `WKWebView` (gated on `offline.shell_warm_v1` and `imp-hot-reload !== "1"`,
    sharing its origin and `imp_ui_session` cookie jar). After initial paint +
    Phase 1 hydration (`>= 1.5 s` idle), Workbench: (1) checks
    `PlatformAdapter.offline.getWarmPolicy()` (skipping if already warmed to
    `ui_version`, `!needsRewarm`, and `< 24 h` old); (2) fetches every
    same-origin allowlisted hashed `ui_assets` (core/theme/component JS & CSS,
    `boot.js`, `?v=<logo_v>` icons; skipping `/manifest.webmanifest`) and
    enabled plugin / active `[[stack]]` overlay `assetUrls` (`mode: 'cors'`,
    `credentials: 'same-origin'`, `cache: 'default'`, `redirect: 'error'`,
    draining `arrayBuffer()`, rejecting non-`200`, `no-store`,
    `Pragma: no-cache`, `Vary: *`, and `Vary: Cookie`); (3) only once all
    required assets succeed, fetches `<base_path>/shell.html?v=<ui_version>`
    (`mode: 'same-origin'`, `cache: 'reload'`, `redirect: 'error'`, no custom
    `Accept`/`Accept-Encoding`) and verifies `<meta>` `imp-instance-id`,
    `imp-ui-build-id`, and `imp-asset-manifest` (rejecting SSO login HTML and
    mid-warm `v3` upgrades without overwriting `/shell.html?v=<v1>`); (4)
    persists pinned `snap:mvp_plugins:<ui_version>` + `session` in IndexedDB /
    `localStorage`; and (5) calls `offline.reportWarm(...)` **last** so native
    atomically advances Tier 2 `SavedInstance.offline_shell` (§3.5), after which
    Workbench prunes older `snap:mvp_plugins:<old>` rows (keeping at most 2
    pinned). Any partial warm, abort, or mismatch leaves `offline_shell` at `v1`
    (with `/shell.html?v=<v1>` and `snap:mvp_plugins:<v1>` intact). If an online
    `v2` session triggers `schema_changed` past `warmedSchemaVersion`, Zone B
    sends `reportShellState({ status: 'invalidate', reason: 'schema_changed' })`
    so `v1` JS never opens an incompatible IndexedDB schema.
-   **Cold offline boot (`.returnCacheDataDontLoad`):** When `NWPathMonitor`
    reports `.unsatisfied` (0-RTT, no network wait) or the bounded `3 s`
    discovery probe fails with a transport/DNS/timeout error — never on
    `instance_id` mismatch, TLS failure, protocol skew, missing Tier 1
    credentials, or a pairing flagged `Re-pair required` / `Identity changed` /
    `Update needed` — and `offline_shell` is non-null, native iOS loads the
    **exact** URL `<base_url>/shell.html?v=<warmed_ui_version>` with
    `URLRequest.CachePolicy.returnCacheDataDontLoad` (`timeoutInterval: 5`, no
    extra query params). Keeping the exact `https://<host>` origin (or explicit
    paired LAN origin) opens the existing `imp-ui-v2` IndexedDB cache and
    durable write outbox directly and satisfies `ImpHost`'s
    `(pairedOrigin, base_path)` binding (§4.4). Buffered deep links are
    delivered via `lifecycle.onDeepLink` after `ready` (§5.4). (If a WebKit
    release tested in `M2.3` ever declines to reuse a `fetch`-warmed HTML entry
    for top-level navigation, warm `<base_url>/shell.html?v=<ui_version>` in
    step 3 via a hidden same-`WKWebsiteDataStore` `WKWebView` with
    `WKWebpagePreferences.allowsContentJavaScript = false` — zero server
    change.)
-   **First-launch, eviction & loop-free Zone A fallback:** Because
    `.returnCacheDataDontLoad` applies only to the top-level document and
    `WKNavigationDelegate` does not report child ESM/CSS misses, native injects
    a tiny main-frame `WKUserScript` (`.atDocumentStart`,
    `forMainFrameOnly: true`) on offline cold boot to catch capture-phase
    `error` events on `<script>` and `<link rel="stylesheet">` elements plus
    uncaught `error` / `unhandledrejection` prior to `ready`, holding Zone B
    behind a lightweight loading mask until
    `offline.reportShellState({ status: 'ready', uiVersion })` arrives with
    `uiVersion === warmed_ui_version`. If `offline_shell` is `null` (first-ever
    offline launch), or if `didFailProvisionalNavigation` (e.g.
    `NSURLErrorResourceUnavailable`), `didFail`, a pre-`ready`
    subresource/script error, `reportShellState({ status: 'failed' })` (or
    `ready` with `uiVersion !== warmed_ui_version`),
    `webViewWebContentProcessDidTerminate`, or the `5 s` provisional / `8 s`
    post-`didFinish` watchdog fires: stop loading, set `offline_shell = null`
    (**never** wiping IndexedDB, `outbox`, `drafts`, or Tier 1), set a
    per-`pairing_id` in-memory `offlineBootFailed` latch (cleared only after a
    successful online load/warm; tapping **Retry** probes the network and stays
    in Zone A if still offline, preventing loops), and render Zone A's bundled
    offline card (status, `queued_outbox_count`, **Retry**, and server
    switcher). If `webViewWebContentProcessDidTerminate` fires *after* `ready`
    while offline, allow at most one cached reload before falling back to Zone
    A. Post-`ready` misses on lazy chunks, secondary overlay panes, or icons
    keep Zone B alive (inline offline card; icons fail silently) and send
    `status: 'needs_rewarm'` to set `offline_shell.needs_rewarm = true`.
-   **Online launch, optimistic parallel warmed boot, reconnect & auth expiry:**
    Cold, un-stamped, latched, or `Update needed` online launches verify the
    handshake, refresh `imp_ui_session`, load `<base_url>/` with
    `.useProtocolCachePolicy`, and warm when `ui_version` changed,
    `needs_rewarm` is `true`, or `>= 24 h` elapsed. On iOS, when opening a saved
    unblocked, unlatched pairing whose `offline_shell` carries native-stamped
    `(instance_id, principal_hash)` matching the paired `SavedInstance` and Tier
    1 credential (`PairingCoordinator.beginOpen`), native mounts the warmed Zone
    B shell immediately (`.returnCacheDataDontLoad` on
    `<base_url>/shell.html?v=<warmed_ui_version>`, or reuses a warm in-memory
    LRU slot) under a monotonic `bootGeneration` in parallel with
    `probeServer` + `ensureSession` (`completeOptimisticOpen`), withholding
    Zone B-initiated `auth.refreshSession` and `offline.reportWarm` until the
    handshake verifies. On success, native injects any minted `imp_ui_session`
    cookie into `WKHTTPCookieStore` **before** disarming `offlineBootGuard`,
    delivering any remaining buffered deep-link route once, and firing
    `lifecycle.onNetworkChange(true)` (zero full-page reload; if `ui_version` or
    `asset_manifest_hash` advanced, native sets `offline_shell.needs_rewarm =
    true` so Zone B stages the new build in the background; if the cached shell
    failed pre-`ready`, native falls back to loading `<base_url>/` online). On
    transient offline/DNS/timeout/`5xx`/rate-limit errors, the already-mounted
    warmed Zone B stays visible in offline mode with zero reload, blanking, or
    cache/credential wipe. Switching instances mid-probe cancels the prior
    generation cleanly, and late `offline.reportShellState` calls from a
    cancelled generation are ignored. On `deviceRevoked` or `identityMismatch`
    (changed `instance_id` or `principalHash` across discovery, token rotation,
    session mint, or stamped `offline_shell`), native tears down optimistic Zone
    B immediately (target `<= 100 ms`), cancels in-flight warm/navigation, wipes
    the scoped `WKWebsiteDataStore`, and returns to Zone A (deleting Tier 1/2 on
    revocation; clearing `offline_shell` + `queued_outbox_count` and blocking
    behind the `Identity changed` interstitial on mismatch with zero
    cross-identity reuse). On reconnect from an offline-booted `InstanceView`
    (`NWPathMonitor` -> `.satisfied` or resume), native re-verifies the
    handshake (failing closed to Zone A on `instance_id` / `principalHash`
    mismatch or protocol skew) and silently refreshes `imp_ui_session` before
    firing `lifecycle.onNetworkChange(true)` / `onResume`; Zone B then reopens
    SSE, probes/drains the outbox (§5.4), and stages any newer `ui_version` in
    the background without force-reloading mid-drain or mid-edit (lighting the
    topbar refresh pip). While offline, expiry of the 15-minute `imp_ui_session`
    / `access_token` or 30-day `refresh_token` — or a network error in
    `auth.refreshSession()` — **never** wipes the cached read view,
    `WKWebsiteDataStore` assets, `offline_shell`, or queued writes. Only a
    confirmed online `401` after `refreshSession()` fails (expired refresh token
    or SSO proxy session, not revocation) makes native exit Zone B, clear only
    `[WKWebsiteDataTypeDiskCache, WKWebsiteDataTypeMemoryCache]` +
    `offline_shell` (preserving IndexedDB `outbox`/`drafts`/`staged` blobs and
    cached data), and flag `Re-pair required`; explicit sign-out, disconnect, or
    confirmed remote device revocation executes the full atomic §3.5 wipe
    ([`offline.md`](./offline.md) §6.3).
-   **Per-server size budget & warm throttling (incl. `[[stack]]` overlays):**
    Native reports `isExpensive`, `isConstrained` (iOS Low Data Mode, from
    `NWPath`), and `lowStorage` (`< 250 MiB` via
    `volumeAvailableCapacityForImportantUsage`) in `getWarmPolicy()`. Enforce
    [`offline.md`](./offline.md) §4.1's per-`pairing_id` limits: `<= 512` URLs,
    `<= 2 MiB`/asset, `<= 32 MiB` decoded total (`<= 16 MiB` transferred/pass;
    `<= 8 MiB` automatic on `isExpensive`), foreground active `InstanceView`
    only (never background-warm idle paired servers; cancel on pause/switch),
    concurrency `4` (`2` on `isExpensive`), `10 s` debounce on rapid
    `ui_version` / `[[stack]]` overlay churn, `>= 30 s` cooldown,
    `30 s`–`15 min` exponential failure backoff, deferred auto re-warm under
    `isConstrained`, and skipped warming under `lowStorage`. Active `[[stack]]`
    overlays must be served under `/plugin-assets/<plugin>/<sha16>/*` and listed
    in `assetUrls` (unhashed `no-store` `handle_get_plugin_widget` modules are
    excluded), so an overlay edit transfers only the changed plugin tree and
    `/shell.html?v=<new>`. Never auto-wipe `WKWebsiteDataTypeDiskCache` during
    normal upgrades; rely on WebKit's per-store LRU plus online
    `offline.clearShellCache()`.

### 3.4 Version-Skew & Compatibility Policy

The app declares `[APP_MIN_PROTO, APP_MAX_PROTO]` (initially `[1, 1]`) and
`ImpHost.version = 1`. Protocol major increments only on breaking wire changes;
additive features use `capabilities` strings.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Case | Detection | App Behavior |
|---|---|---|
| **Same major, newer server UI** | `protocol_version` in range; new `ui_version` | `InstanceView` loads server's UI immediately; UI feature-detects `ImpHost.capabilities` and falls back to web defaults for missing native hooks. |
| **Same major, older server** | `protocol_version` in range; missing capability (e.g. `push.relay_e2ee_v1`) | `InstanceView` loads server's matching UI (zero UI/API skew); app hides or disables unsupported native toggles with a concise note. |
| **Pre-M1 legacy server** | `/.well-known/impromptu` and `/api/hello` return `404`; `/readyz` returns `200` | Show "Upgrade this Impromptu server to pair with the mobile app" (offer "Open in browser"); never fall back to `/?token=`. |
| **Server too old** | `server.protocol_version < APP_MIN_PROTO` | Show upgrade-server prompt; keep cached snapshot readable offline without mutating. |
| **Server too new** | `server.min_protocol_version > APP_MAX_PROTO` | Show "Update Impromptu app" prompt with store link; do not send tokens or inject `ImpHost`. |
| **`instance_id` / `principalHash` mismatch** | Handshake/token `instance_id !== paired.instance_id` or token/session/shell `principalHash` mismatch | **Fail closed.** Do not send tokens or promote `InstanceView`; tear down any optimistic Zone B and wipe the scoped `WKWebsiteDataStore` (`<= 100 ms`), clear `offline_shell`, block behind `Identity changed`, and require disconnect + re-pair. |
| **Store/schema rotation** | Same `instance_id`; SSE `resync` (`store_changed` / `schema_changed`) | Clear remote cache via `idb.ts` `clearRemoteCache()` and re-snapshot; preserve unsent drafts/outbox for inspection, never silently drop. |
| **Server unreachable** | Network timeout / DNS / offline | Keep live `InstanceView` if loaded; on cold launch with valid Tier 1 state, boot the full cached UI on the paired origin (iOS: `/shell.html?v=<warmed_ui_version>` via `.returnCacheDataDontLoad` when `offline_shell` is set, §3.3; Android: `/sw.js`). Fall back once (no loop) to Zone A's bundled offline card (status, `queued_outbox_count`, retry, switcher) only if never warmed or evicted/failed. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 3.5 Local Device State, Relationship to `Store` & Per-Instance Isolation

Each paired server's `store.db` remains the **single source of truth** for
channels, messages, threads, tasks, agents, and knowledge. For paired servers,
the mobile app does **not** maintain a replicated client-side SQLite `store.db`
and does **not** introduce a parallel cross-instance `Store` sync protocol (the
only on-device SQLite Store is the strictly isolated, offline-only Demo sandbox
`Application Support/demo/store.db` copied from bundled `demo.sqlite`, §2.6).
Paired-server on-device state splits into **three non-overlapping tiers** with
zero cross-instance leakage:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Tier | Scope & Backing Store | Contents | Authority & `Store` Relationship |
|---|---|---|---|
| **Tier 1 — Native secure credentials** | Per-pairing slot in iOS Keychain (App Group, `ThisDeviceOnly`) / `AndroidKeyStore`, keyed by client-generated `pairing_id` bound to `(origin, base_path, instance_id)` | `device_id`, `access_token`, `refresh_token`, per-pairing P-256 HPKE push decryption keypair + `sender_tag`, `relay_token` + relay `revoke_secret`, optional per-instance SSO proxy headers | **Device-only secrets.** Never stored in WebView storage, `InstanceRegistry`, or any server `store.db` (server keeps only SHA-256 digests in `[ui].auth_dir/devices.db`, §4.1). Never exposed to Zone B JS. |
| **Tier 2 — Zone A `InstanceRegistry`** | Single tiny typed record in native Preferences (iOS App Group `UserDefaults` / Android `SharedPreferences` or DataStore via Capacitor Preferences; Zone A origin storage fallback on web) | Saved server entries (`pairing_id`, `instance_id`, `base_url`, `display_name`, `alias`, `last_connected_at`, `last_active_at`, cached handshake version/capabilities, non-secret `offline_shell` warm marker, `queued_outbox_count`, push registration metadata, last-known `unread_count`), `active_pairing_id` (resolving `active_instance_id`), and device UI prefs | **Device-only app state, strictly outside `Store`.** Not a `store.db` or replicated `Store` node: it exists before any server is connected, spans mutually untrusting servers (syncing it would leak a user's other servers), and is readable by native code (iOS NSE / Android FCM / escape hatch) without booting a WebView. |
| **Tier 3 — Per-instance `Store` cache & outbox** | Zone B isolated WebView partition + `instance_id`-namespaced IndexedDB via existing `StoreTransport` (`clients/web/core/host/store.ts`) & `clients/web/core/idb.ts` | Bounded cached replica (`boot_snapshot` `<= 512 KiB`, `pages`, `blobs`), SSE cursor vector, idempotent `client_op_id` offline `outbox` & `drafts` inside `imp-ui-v2` ([`offline.md`](./offline.md) §3, §4.2), per-instance Workbench layout prefs, HTTP/SW asset cache (incl. iOS warmed `/shell.html?v=<ver>`, `/assets/*`, `/plugin-assets/*`, and active `[[stack]]` overlays), and 15m `HttpOnly` `imp_ui_session` cookie | **Untrusted, disposable cache** of one server's authoritative `store.db`. Reconciled via SSE cursors, `resync`, and `GET /api/ops/{client_op_id}` (§5.4); never shared across instances and wiped atomically on disconnect/revoke. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**Typed `InstanceRegistry` schema (Tier 2, `clients/mobile/src/`):**

```ts
export interface OfflineShellState {
  readonly warmed_ui_version: string; // last atomically warmed ui_version
  readonly asset_manifest_hash: string; // matching shell <meta> hash
  readonly schema_version: number; // IDB schemaVersion at warm time
  readonly warmed_at: number; // epoch ms; re-check after 24h
  readonly asset_count: number; // <= 512
  readonly decoded_bytes: number; // <= 32 MiB
  readonly needs_rewarm: boolean; // lazy/icon miss or newer ui_version
  readonly instance_id?: string; // native-stamped iOS optimistic-boot binding
  readonly principal_hash?: string; // native-stamped 32-hex SHA-256 binding
}

export interface SavedInstance {
  readonly pairing_id: string; // client UUIDv4; primary key (anti-spoofing)
  readonly instance_id: string; // server-reported 128-bit ID from §3.1
  readonly base_url: string; // normalized origin + base_path, no trailing "/"
  readonly display_name: string | null; // server [ui].instance_name
  readonly alias: string | null; // optional device-local user rename
  readonly last_connected_at: number | null; // epoch ms of last healthy probe
  readonly last_active_at: number | null; // epoch ms last foregrounded
  readonly handshake: {
    readonly protocol_version: number;
    readonly min_protocol_version: number;
    readonly ui_version: string;
    readonly auth_modes: readonly string[];
    readonly capabilities: readonly string[];
  };
  readonly push: {
    readonly enabled: boolean;
    readonly mode: 'e2ee' | 'wake' | null;
    readonly relay_url: string | null;
    readonly route_id: string | null; // non-secret; token/secret are Tier 1
    readonly expires_at: number | null;
  };
  readonly offline_shell: OfflineShellState | null; // iOS (§3.3); null Android
  readonly queued_outbox_count: number; // non-quiet hint for Zone A fallback
  readonly unread_count: number; // last-known badge hint; cleared on open
}

export interface InstanceRegistry {
  readonly v: 1;
  readonly active_pairing_id: string | null; // derives active_instance_id
  readonly instances: readonly SavedInstance[];
  readonly prefs: {
    readonly theme: 'system' | 'light' | 'dark';
    readonly biometric_lock: boolean;
    readonly auto_open_last_instance: boolean;
  };
}
```

-   **Why `pairing_id` is the primary key (not `instance_id` alone):**
    `active_instance_id` is derived from the `SavedInstance` matching
    `active_pairing_id`. Keying Tier 1 slots, Tier 2 rows, and Zone B partitions
    by client-generated `pairing_id` guarantees a malicious server B spoofing
    server A's `instance_id` can never collide with A's tokens, metadata, or
    cache.
-   **Backup & missing-credential handling:** Tier 1 items are non-exportable
    and excluded from cloud backups. If OS restore recovers a Tier 2
    `InstanceRegistry` entry whose Tier 1 slot is absent, Zone A clears
    `offline_shell = null` and `queued_outbox_count = 0`, marks the row
    `Re-pair required`, and never opens `InstanceView` until re-paired.
-   **Demo mode & UI hot-reload cache stay isolated from Tiers 1–3:** `Try Demo`
    serves the writable sandbox `Application Support/demo/store.db` (copied from
    read-only bundled `demo.sqlite`, resettable in one tap) over per-boot
    authenticated loopback in an ephemeral `WKWebsiteDataStore.nonPersistent()`
    view, and `UIBundleManager` stores verified content-hashed UI bundles solely
    under `Application Support/ui-bundles/<ui_version>/` (§2.6)—touching zero
    Tier 1 credentials, zero Tier 2 `SavedInstance` rows, and zero paired-server
    Tier 3 partitions.
-   **Atomic sign-out / disconnect / revoke teardown:** Triggering **Disconnect
    & Revoke** (or `PlatformAdapter.auth.signOut()` from Zone B after confirming
    unsent `outbox`/`drafts`, or confirmed remote device revocation;
    [`offline.md`](./offline.md) §6.3) (1) cancels any in-flight asset warm and
    issues best-effort `DELETE /api/push/subscriptions/{device_id}`,
    `DELETE /api/auth/devices/{device_id}`, and relay `POST /v1/revoke` (using
    Tier 1 `relay_token` + `revoke_secret`), and (2) unconditionally—even when
    offline—wipes Tier 3: on iOS, detach and deallocate any live `WKWebView`
    referencing `pairingUUID` first, then call
    `WKWebsiteDataStore.remove(forIdentifier: pairingUUID)` to atomically clear
    HTTP-cached `/shell.html`, `/assets/*`, `/plugin-assets/*`, stack-overlay
    modules, cookies, `localStorage`, and IndexedDB in one shot (if WebKit
    reports the store still in use, call `removeData(ofTypes:
    WKWebsiteDataStore.allWebsiteDataTypes(), modifiedSince: .distantPast)`
    immediately and retry `remove(forIdentifier:)`); on Android, delete the
    `imp-<pairingId>` AndroidX `Profile` (plus `purgeInstance(instanceId)` for
    shared-origin browser/PWA sign-out). It then deletes all Tier 1
    Keychain/Keystore entries for `pairing_id` and removes the Tier 2
    `SavedInstance` (including `offline_shell` and `queued_outbox_count`,
    clearing or reassigning `active_pairing_id`).

**Key & partition layout (two-layer isolation):** Tier 3 isolation combines the
OS WebView partition on mobile with `instance_id` key namespacing (extending
`clients/web/core/idb.ts`'s existing `imp-ui-v1` prefix) for browsers, subpath installs,
and the bundled Zone A shell:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Store | Today | Target Key / Partition |
|---|---|---|
| **Mobile WebView state** | N/A | iOS: `WKWebsiteDataStore(forIdentifier: pairingUUID)`. Android: `WebViewCompat.setProfile(wv, "imp-" + pairingId)` (require `MULTI_PROFILE`; prompt to update WebView if missing). |
| **Core IndexedDB (`clients/web/core/idb.ts`)** | `imp-ui-v1:<principalHash>:<storeId>` | `imp-ui-v2:<instanceId>:<principalHash>:<storeId>`; add `purgeInstance(instanceId)` (replaces global `sessionStorage.clear()` / full wipe on single-instance logout). |
| **Drafts & outbox (`omnibox.ts`)** | `impromptu-workbench-v1` + `impromptu.workbench.drafts` | Folded into `imp-ui-v2:<instanceId>:<principalHash>:<storeId>` (`drafts` & `outbox` stores; [`offline.md`](./offline.md) §3) + `BroadcastChannel('imp-wb-v2:<instanceId>:<principalHash>:<storeId>:drafts')`. |
| **Workbench prefs (`shell.ts`)** | `imp.wb.local.v1`, `imp.wb.layout.v1`, `imp.ui.lastAutoReloadBuildId` | Prefix with `imp.wb.v2:<instanceId>:` (both `localStorage` and `sessionStorage`). |
| **Theme (`clients/web/theme/theme.ts`)** | `imp:theme` | Keep `imp:theme` as device default inside Zone A; `imp:theme:<instanceId>` override when multiple instances share an origin. |
| **SW / iOS asset cache (`clients/web/core/sw.ts`)** | `imp-sw-v1:` | `imp-sw-v2:<instanceId>:ver:<uiVersion>` (browsers/PWAs/Android; prevents subpath collisions). iOS: `WKWebsiteDataStore(forIdentifier: pairingUUID)` HTTP cache keyed by `/shell.html?v=<uiVersion>` + hashed `/assets/*` & `/plugin-assets/*` (§3.3). |
| **Zone A `InstanceRegistry` (Tier 2)** | N/A | Native Preferences key `imp.instances.v1` (App Group `UserDefaults` / Android `SharedPreferences` or DataStore); zero secrets, never in `store.db`. |
| **Native credentials & push keys (Tier 1)** | N/A | Keychain / `AndroidKeyStore` keyed strictly by client-generated `pairing_id` bound to `(origin, base_path, instance_id)` (never server-supplied `instance_id` alone). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 4. Auth, Pairing & Native-Bridge Security Boundary

### 4.1 Server-Side Device Auth Storage

Because `state/store/src/rpc_server.rs` does not gate `METHOD_STORE_READ`,
`METHOD_STORE_TRY_READ_TABLE`, or `METHOD_STORE_FILE_ACTION`
(`store/file_action` `Read`/`Exists`) on `StoreSessionAuth`—and
`METHOD_STORE_OPEN_SIBLING` opens sibling `.db` files while
`sqlite_file_action_on_disk` reads any non-dot-prefixed subdirectory file
beneath `store.db`'s parent directory (`validate_store_relative_path` in
`state/store/src/backend.rs`)—**never** store pairing codes, token hashes,
session hashes, push routing tokens, or VAPID keys inside `store.db` or anywhere
under its parent directory tree. Persist them in a dedicated `0700` directory
`[ui].auth_dir` (defaulting to `${XDG_CONFIG_HOME:-~/.config}/impromptu/auth/`,
overridable per tier per [`self-hosting-tiers.md`](./self-hosting-tiers.md))
holding `devices.db` (mode `0600`), `instance_id`, and `vapid.key`. Fail closed
at startup if the canonical `auth_dir` equals or is nested inside any mounted
`store.db`'s parent directory, and never expose it over `POST /api/read` or
`core::rpc`. Store only SHA-256 digests of high-entropy (256-bit CSPRNG) tokens
on disk.

### 4.2 `imp pair` Flow & Revocable Device Tokens

Operators start pairing either via CLI (`imp pair` with `--url`, `--label`,
`--ttl 300`, and `--read-only` for read-only scope; prints a terminal QR code
by default, `--no-qr` to suppress; plus `imp pair --list`,
`imp pair --revoke <device_id>`, and `imp pair --revoke-all`) or from the
authenticated Workbench Settings UI (**Paired Devices** / Pairing Mode,
`POST /api/auth/pair/start`).

```text
Operator (CLI / Web)          Impromptu Server              Mobile App (Zone A)
  |  imp pair / pair/start        |                               |
  |------------------------------>| mint 128-bit QR secret +      |
  |<-- QR + 8-char code (5m TTL) -| 8-char Crockford code         |
  |                               | (store SHA-256 only)          |
  |  [scan QR or type URL+code]   |                               |
  | - - - - - - - - - - - - - - - - - - - - - - - - - - - - - - ->|
  |                               |  GET /.well-known/impromptu   |
  |                               |<------------------------------|
  |                               |  [user confirms exact origin] |
  |                               |  POST /api/auth/pair/exchange |
  |                               |<------------------------------|
  |                               |-- access (15m) + refresh (30d)|
  |                               |   -> Keychain / Keystore      |
  |                               |  POST /api/auth/session       |
  |                               |<-- (Bearer access_token) -----|
  |                               |-- Set-Cookie: imp_ui_session -|
  |                               |   (HttpOnly, 15m, Zone B jar) |
```

-   **QR URI:** `impromptu://pair?v=1&url=<url-encoded-base>&code=<b64url>`
    (optional `&iid=<instance_id>`) or unified
    `https://<host>[:port][<base_path>]/pair#code=<secret>` (`http://` allowed
    only on loopback; `?code=` query secrets, embedded userinfo, and malformed
    fragments fail closed with `#code=` scrubbed from stored URLs and errors).
    Opening a pairing URI **always** presents a confirmation dialog showing the
    exact scheme, host, port, subpath, and TLS status before exchanging the
    code.
-   **Short device code:** 8 Crockford Base32 characters (e.g. `K7M4-P9Q2`, 40
    bits), single-use, 300s TTL, burned after 5 failed attempts, plus per-IP
    exponential backoff on `POST /api/auth/pair/exchange`.
-   **Exchange wire format (`POST /api/auth/pair/exchange`, auth-exempt,
    rate-limited):**

```json
{
  "code": "K7M4-P9Q2",
  "device_label": "Phone",
  "platform": "ios",
  "app_version": "1.0.0"
}
```

Response (`200 OK`):

```json
{
  "device_id": "dev_01948b7d2a1c",
  "instance_id": "inst_9f4c2a1e8b7d4051a3c6e2f01948b7d2",
  "principal": "human:owner",
  "scopes": ["owner"],
  "access_token": "<opaque-256-bit-b64url>",
  "access_expires_in": 900,
  "refresh_token": "<opaque-256-bit-b64url>",
  "refresh_expires_in": 2592000
}
```

-   **Rotation & reuse detection (`POST /api/auth/token`, auth-exempt,
    rate-limited):** Accepts
    `{ "grant_type": "refresh_token", "refresh_token": "<token>" }` and
    atomically rotates both tokens. Allow a 10s idempotent grace window for the
    immediately preceding refresh token (mobile drop mid-response), caching the
    newly minted pair in memory only (never persisted in plaintext). After that
    window, the immediately preceding token may be exchanged again only while
    its replacement access/refresh pair has never been used (the response was
    lost); this mints a fresh pair and retires the unused one. The first use of
    the replacement ends the allowance durably. Any other replay revokes the
    entire `device_id` immediately.
-   **Session-cookie bridge (`POST /api/auth/session`):** Called by native code
    with `Authorization: Bearer <access_token>`. Returns `Set-Cookie:
    imp_ui_session=<opaque>; HttpOnly; SameSite=Lax; Path=<base_path|/>;
    Max-Age=900; Secure` (omitting `Secure` only on loopback or explicit local
    cleartext HTTP). Native writes it solely into that `pairing_id`'s
    `WKHTTPCookieStore` / Android `Profile` `CookieManager`. Thus `/`,
    `/plugin-assets/*`, `<img src="/api/blobs/*">`, and `/api/events`
    authenticate with **zero** URL tokens and **zero** JS-readable tokens inside
    `InstanceView`.
-   **Caller binding & revocation:** When authenticated by a device token or
    `imp_ui_session`, `resolve_http_caller` binds the caller to the device
    record's `principal` and `scopes` (`read_only` rejects mutating routes with
    `403`); `x-impromptu-principal` may never escalate it.
    `DELETE /api/auth/devices/{device_id}` (and `GET /api/auth/devices`,
    returning scrubbed metadata only) invalidates the refresh token, active
    access tokens, and `imp_ui_session` cookies immediately via an in-memory
    revocation generation counter.
-   **Legacy compatibility:** Static `[ui].auth_token` / `IMP_UI_TOKEN` and
    `POST /api/auth/login` (`imp_ui_auth`) remain intact for browsers and
    automation. `validate_bind_and_auth` allows `--allow-remote` when either
    `auth_token` is set or `[ui].device_auth = true` (default `true` on
    loopback; still failing closed with zero unauthenticated access on remote
    binds).

### 4.3 Reverse-Proxy, OIDC & Tailscale Overlays

-   **Trusted proxy config:** Add `[ui].trusted_proxies` (CIDR list, default
    empty) and optional `[ui].public_url`. Honor `X-Forwarded-Proto`,
    `X-Forwarded-Host`, and `REQUEST_USER_HEADERS` **only** from trusted proxy
    peers (fixing both loopback-behind-proxy and header spoofing).
-   **Tailscale:** Recommended setup is `tailscale serve` forwarding
    `https://<node>.<tailnet>.ts.net` (publicly trusted certificate) to
    `127.0.0.1:7700`, paired with `imp pair`. Works with strict ATS and Android
    Network Security Config (NSC) with zero exceptions.
-   **OIDC (`auth_modes` includes `"oidc"`):** Run Authorization Code + PKCE in
    `ASWebAuthenticationSession` (iOS) / Chrome Custom Tabs (Android) with
    redirect `impromptu://auth/callback`, then exchange the code at
    `POST /api/auth/oidc/exchange` for a standard device token pair. (Never rely
    on sharing cookies from `ASWebAuthenticationSession` into `WKWebView`.)
-   **Cookie-gating front-door proxies (Cloudflare Access, Authentik, Authelia,
    oauth2-proxy):** When discovery hits an IdP redirect before reaching `imp`,
    either (a) open a **bridge-less** auth sheet backed by that `pairing_id`'s
    isolated WebView data store (`ImpHost` strictly withheld off-origin) so the
    proxy cookie lands in that partition, or (b) attach user-configured
    per-instance proxy headers (e.g. `CF-Access-Client-Id` /
    `CF-Access-Client-Secret`) stored in Keychain/Keystore and sent solely to
    the exact paired origin. Because some IdPs block embedded WebViews and
    background `wake` fetches cannot complete interactive SSO, recommend
    service-token headers (or OIDC + PKCE) and `e2ee` push mode behind SSO
    proxies.

### 4.4 `PlatformAdapter` & Origin-Bound `ImpHost` Bridge

`clients/web/core/host/platform.ts` exposes one feature-detected interface with browser
defaults and an `ImpHost` adapter. Zero `@capacitor/*` imports exist anywhere in
`clients/web/` or `packages/*`.

```ts
export interface SafeInsets {
  readonly top: number;
  readonly right: number;
  readonly bottom: number;
  readonly left: number;
  readonly keyboard: number; // maps to --imp-inset-kb
}

export interface SharedPayload {
  readonly text?: string;
  readonly url?: string;
  readonly files?: readonly {
    readonly name: string;
    readonly mimeType: string;
    readonly sizeBytes: number;
    readonly blobId: string; // pre-uploaded by native to this instance
  }[];
}

export type HapticKind = 'selection' | 'light' | 'medium' | 'success' | 'error';

export interface WarmPolicy {
  readonly warmedUiVersion: string | null;
  readonly warmedSchemaVersion: number | null;
  readonly warmedAtMs: number | null;
  readonly needsRewarm: boolean;
  readonly isExpensive: boolean; // cellular / hotspot (NWPath)
  readonly isConstrained: boolean; // iOS Low Data Mode (NWPath)
  readonly lowStorage: boolean; // < 250 MiB available
}

export interface PlatformAdapter {
  readonly kind: 'web' | 'ios' | 'android';
  readonly bridgeVersion: number; // 0 on web, 1 on imp-host-v1
  readonly capabilities: ReadonlySet<string>;
  readonly auth: {
    getSessionState(): Promise<{ readonly authenticated: boolean;
      readonly expiresAtMs: number | null; readonly deviceId: string | null }>;
    refreshSession(): Promise<boolean>; // rejects offline; false = auth failed
    signOut(): Promise<void>;
  };
  readonly push: {
    getStatus(): Promise<'unsupported' | 'prompt' | 'granted' | 'denied'>;
    enable(mode: 'e2ee' | 'wake'): Promise<boolean>;
    disable(): Promise<void>;
  };
  readonly share: {
    out(item: { readonly title?: string; readonly text?: string;
      readonly url?: string }): Promise<boolean>;
    onIncoming(fn: (payload: SharedPayload) => void): () => void;
  };
  readonly haptics: { trigger(kind: HapticKind): void };
  readonly lifecycle: {
    onResume(fn: (info: { readonly hiddenMs: number }) => void): () => void;
    onPause(fn: () => void): () => void;
    onNetworkChange(fn: (online: boolean) => void): () => void;
    onDeepLink(
      fn: (route: {
        readonly view: string;
        readonly channel?: string;
        readonly thread?: string;
      }) => void,
    ): () => void;
    // Forwarded from native window.ImpHost.lifecycle.onMemoryWarning (no-op on
    // web and older native hosts):
    onMemoryWarning(fn: () => void): () => void;
  };
  readonly insets: {
    get(): SafeInsets;
    onChange(fn: (insets: SafeInsets) => void): () => void;
  };
  readonly offline: { // warm/shell ops gated on 'offline.shell_warm_v1' (iOS)
    getWarmPolicy(): Promise<WarmPolicy>;
    reportWarm(info: {
      readonly uiVersion: string;
      readonly assetManifestHash: string;
      readonly schemaVersion: number;
      readonly assetCount: number;
      readonly decodedBytes: number;
    }): Promise<void>;
    reportShellState(state: {
      readonly status: 'ready' | 'failed' | 'needs_rewarm' | 'invalidate';
      readonly uiVersion?: string;
      readonly reason?:
        | 'no_session'
        | 'version_mismatch'
        | 'missing_asset'
        | 'boot_error'
        | 'schema_changed';
    }): Promise<void>;
    reportQueuedCount(count: number): void; // non-quiet outbox hint (0..10000)
    clearShellCache(): Promise<void>; // online + gesture-gated; HTTP cache only
  };
  readonly background: { // gated on background.{v1,delta_v1,outbox_v1}
    setBadge(count: number): Promise<boolean>;
    clearBadge(): Promise<boolean>;
    drainStagedDeltas(): Promise<readonly StagedDeltaRecord[]>;
    onStagedDelta(fn: (delta: StagedDeltaRecord) => void): () => void;
    handoffOutbox(items: readonly BackgroundOutboxHint[]): Promise<boolean>;
    drainOutboxReceipts(): Promise<readonly BackgroundOutboxReceipt[]>;
    onOutboxReceipts(
      fn: (receipts: readonly BackgroundOutboxReceipt[]) => void,
    ): () => void;
    clearStagedDeltas(): Promise<void>;
  };
  openExternal(url: string): Promise<boolean>; // http(s) only, gesture-gated
  readonly switcher?: { // present only with 'switcher.embed_v1' (iOS)
    setFrame(spec: SwitcherFrameSpec): Promise<boolean>; // false = refused
    action(action: 'add' | 'settings' | 'refresh'): Promise<boolean>;
    onDismiss(fn: () => void): () => void;
  };
  openInstanceSwitcher(): void;
}
```

Adaptive tier selection (`detectBackgroundCapabilities` in
`clients/web/core/host/platform.ts` and lazy `packages/workbench/ui/push_client.ts`)
routes native `ImpHost` (`ios`/`android`) push enable/disable, `e2ee`/`wake`
mode, app badges, frame-0 staged-delta ingestion (`drainStagedDeltas` /
`onStagedDelta`), background outbox payload handoff (`handoffOutbox` with
wire-encoded `commit`/`blob` payloads bounded by the `64 KiB` `BridgeEnvelope`
cap and probe-only hint fallback for `one-way`, dependency-blocked, tainted, or
oversized ops), and paginated receipt reconciliation (`drainOutboxReceipts` /
`onOutboxReceipts` across `acked`, `conflict`, `failed`, `unknown`, and
`not_found`, fenced on `storeId` and sign-out/abort with `N-1` feature
detection) exclusively through `ImpHost` while suppressing competing VAPID Web
Push subscriptions and Service Worker `sync`. Installed PWAs and browser tabs
route through direct VAPID Web Push, SW delta pre-warm, Badging API, and
progressive Chromium Background Sync / Periodic Background Sync (with
iOS-Safari "Add to Home Screen" guidance and full withholding in sandboxed
`<imp-frame>` subframes).

**Hard bridge invariants (`imp-host-v1`):**

1.  **Injection & origin binding:** On iOS, inject via
    `WKUserScript(..., forMainFrameOnly: true)` and handle via
    `WKScriptMessageHandlerWithReply`, verifying `frameInfo.isMainFrame`,
    `frameInfo.securityOrigin == pairedOrigin`, and URL prefix `base_path` on
    **every** message. On Android, use `WebViewCompat.addWebMessageListener(wv,
    "__impHost", setOf(exactOrigin), listener)` (never `@JavascriptInterface`),
    verifying `isMainFrame == true`, `sourceOrigin == exactOrigin`, and current
    URL prefix `base_path`.
2.  **No tokens, no cross-instance handles, no raw plugins:** `ImpHost` accepts
    no `pairing_id` or `instance_id` parameter; native derives the target solely
    from the `InstanceView` that sent the message. Refresh tokens, access
    tokens, push private keys, other instances' names/URLs, camera/QR, and
    filesystem are **never** exposed to `InstanceView`.
3.  **Envelope hygiene & rate limits:** Plain JSON only
    (`{ v: 1, id, op, args }`), `<= 64 KiB`, depth `<= 16`, rejecting
    `__proto__`/`constructor`/`prototype` (matching
    `clients/web/core/transports/frame.ts`). Token-bucket limit: 30 calls/s (burst 60),
    haptics 10/s. `openExternal` and `share.out` require recent user activation
    and allow only `https:`/`http:` (opened in `SFSafariViewController` / Chrome
    Custom Tabs); `javascript:`, `file:`, `data:`, and `impromptu:` are
    rejected. `offline.reportWarm` validates `uiVersion` and `assetManifestHash`
    against `/^[A-Za-z0-9._-]{1,64}$/` plus integer `schemaVersion >= 1`,
    `0 <= assetCount <= 512`, and `0 <= decodedBytes <= 32 MiB` (mutating only
    the sender's Tier 2 `offline_shell`); `offline.reportQueuedCount` clamps to
    an integer in `0..10_000`; `offline.clearShellCache` requires recent user
    activation and online connectivity, removing only
    `[WKWebsiteDataTypeDiskCache, WKWebsiteDataTypeMemoryCache]` +
    `offline_shell` (never IndexedDB, `localStorage`, or cookies).
    `auth.refreshSession()` rotates the cookie natively (never returning a
    token) and rejects on transport/offline errors so callers never mistake
    offline for a confirmed `401`.
4.  **Navigation guard & native escape hatch:** Any main-frame navigation
    leaving `(pairedOrigin, base_path)` is cancelled and routed to
    `openExternal`. `target="_blank"` links (e.g.
    `packages/models/ui/quota_drawer.ts`) follow the same path. A native,
    non-spoofable escape hatch (edge gesture / compact native overlay control
    plus Android system back) always returns to Zone A so an unresponsive or
    hostile server UI can never trap the user or hide disconnect/report
    controls.
5.  **Preserved `/api/frame/{cap}` sandboxing (& legacy `/widget_frame`
    deny-list):** Because `ImpHost` is main-frame-only and origin-bound,
    opaque-origin `/api/frame/{cap}` (`sandbox allow-scripts`) never receives
    `window.ImpHost`, and native client deny-lists (`ServerURL.swift`,
    `BridgeEnvelope.swift`) intentionally retain retired `/widget_frame`
    (`/widget_frame/*`) so clients stay fail-closed when paired with older
    servers (`specs/blocks.md` §9.1(3)). Host-only modules live under
    `clients/web/core/host/` (`client.ts`, `platform.ts`, `store.ts`, `sse_worker.ts`,
    `sw.ts`) and are excluded by path (alongside `clients/web/core/sw.js`,
    `clients/web/shell/webmcp_server.js`, and `*.{host,sw,worker}.{js,mjs}`) via
    `is_frame_excluded_core_asset` in `clients/web/src/frame.rs` (replacing the retired
    `OMITTED_CORE_IMPORTS` denylist), `clients/web/src/surface_verify.rs`, and
    `Cross-Origin-Resource-Policy: same-origin` (no
    `Access-Control-Allow-Origin: *`) in `clients/web/src/asset_pack.rs`. The
    `/api/frame/{cap}` CSP stays intact (`default-src 'none'`,
    `connect-src 'none'`, `sandbox allow-scripts`). Note: first-party
    `imp.module@1` (`mode = "module"`) plugin UIs execute in the instance's main
    frame and can therefore call that single instance's `ImpHost` (still never
    touching tokens or other instances); untrusted third-party plugins must use
    Tier 1/2 `ViewSpec` or Tier 3 `<imp-frame>`.
6.  **Path-encoded Zone A / Zone B & execution-zone boundaries:** Enforced
    deterministically by `tools/verify/doctor.sh` (via
    `tools/verify/_path_guards.py`,
    `[execution-zone]` and `[mobile-boundary]`, mirrored in downstream stack
    verifiers):
    -   **Zone A (`clients/mobile/src/` and `clients/mobile/zone-a/`):** Sole TypeScript zone
        permitted to import `@capacitor/*` or reference `Capacitor` /
        `impZoneA`. Zone A may import `@imp/theme`, frame-safe `@imp/core/*`,
        and `@imp/components/*` (excluding `clients/web/components/frame.ts`), and may
        never import `clients/web/core/host/*`, `clients/web/core/sw.ts`, `*.sw.ts`,
        `*.worker.ts`, `clients/web/shell/`, `clients/web/gallery/`, or `packages/*/ui/`.
        Conversely, `core/`, `imp/`, `packages/`, `clients/web/`, and downstream stacks
        may never import from `clients/mobile/` (`clients/mobile/src/` or `clients/mobile/zone-a/`).
    -   **Zone B host (`clients/web/core/host/`):** Sole module zone permitted to access
        `ImpHost` (aside from the pinned zero-import `clients/web/shell/shell_boot.ts`
        failure reporter), direct `fetch`/`EventSource`/`SharedWorker`, and
        `clients/web/core/sw.ts` (via `clients/web/core/host/sw.ts`). Frame-safe `clients/web/core/`,
        `clients/web/theme/`, `clients/web/gallery/`, and sandboxed frame modules
        (`clients/web/core/transports/frame.ts`, `*.frame.ts`, `*/ui/frames/**`) may
        never import `clients/web/core/host/*` (only host-side `clients/web/components/frame.ts`
        imports `clients/web/core/host/client` to mint `/api/frame` caps).
    -   **Raw I/O & side effects:** Outside `clients/web/core/`, bare `fetch(`, raw
        `localStorage`/`sessionStorage`/`indexedDB` (use
        `getWebStorage`/`getIdbFactory` from `@imp/core/idb`), raw
        `new EventSource`, cross-plugin `packages/<a>/ui -> packages/<b>/ui`
        imports, and unguarded top-level DOM/network/timer side effects are
        forbidden (Zone A keeps `0` bare `fetch(` while allowing injected or
        bound `fetch` in `clients/mobile/src/{discovery,host_bridge}.ts` for unpaired
        server probing; see [`offline.md`](offline.md) §6.4 for the two pinned
        zero-import pre-core bootstrap caps).

--------------------------------------------------------------------------------

## 5. Stateless Open-Source Push Relay (APNs + FCM)

APNs `.p8` keys and FCM HTTP v1 credentials are bound to the public app's bundle
ID / package name (canonical default: `is.suo.impromptu`, iOS App Group
`group.is.suo.impromptu`; see §7.1), so self-hosted servers cannot hold them. A
standalone, open-source Rust service (`clients/mobile/push-relay/`, `axum` + `reqwest`,
outside `core/` and `imp/`) bridges `instance -> relay -> APNs/FCM` with **zero
user database**. Push is opt-in (`[ui.push].enabled = false`,
`allowed_relays = []`,
`vapid_subject = null`, strict unknown-field rejection in `clients/web/src/push.rs` and
Settings); operators explicitly allowlist public HTTPS relays (for example
`https://push.impromptu.suo.is` or a self-hosted fork) via
`[ui.push].allowed_relays` and set `vapid_subject` (`mailto:` or public
`https://`) to enable direct VAPID Web Push.

### 5.1 Registration, Delivery & Revocation Wire Spec

To stay stateless **and** stop two instances from correlating a user's raw
APNs/FCM token, the relay issues an **AEAD-sealed `relay_token`** encrypting
`{ v: 1, platform, app_id, env, push_token, route_id, revoke_hash, iat, exp }`
under a relay-only key (rotated via `kid`, 30-day TTL):

```text
1. App -> Relay:     POST /v1/register
   { v: 1, platform: "ios" | "android", app_id, env: "prod" | "sandbox",
     push_token, attestation? }   (App Attest / Play Integrity, optional)
   <- { relay_token, route_id, revoke_secret, expires_at }
      (revoke_secret stays ONLY in device Keychain/Keystore)

2. App -> Instance:  PUT /api/push/subscriptions/{id}  (Bearer or cookie+CSRF)
   { transport: "relay", relay_url, relay_token, route_id, mode: "e2ee",
     enc_alg: "hpke-p256-hkdf-sha256-aes256gcm", enc_pubkey, sender_tag,
     silent_enabled?, live_activity_token?, muted_channels? }
   (Instance rejects relay_url unless in [ui.push].allowed_relays: no SSRF;
    GET returns a scrubbed view with weak ETag/304, omitting raw tokens/keys)

3. Instance -> Relay: POST /v1/send  (TLS, Content-Length <= 4096)
   Relay unseals relay_token, checks exp + deny cache + rate limit,
   forwards opaque payload to APNs HTTP/2 or FCM HTTP v1.

4. Unpair / revoke:
   App -> Instance:  DELETE /api/push/subscriptions/{device_id}
   App -> Relay:     POST /v1/revoke { relay_token, revoke_secret }
   App deletes local pairing_id, route_id, and P-256 private key.
```

Exact `POST /v1/send` request (instance -> relay):

```json
{
  "v": 1,
  "relay_token": "<kid>.<aead-sealed-b64url>",
  "msg_id": "01948b7e-4c10-7a21-9b33-8e1f0a2b3c4d",
  "mode": "e2ee",
  "priority": "high",
  "ttl_secs": 3600,
  "collapse_key": "sha256-thread-bucket-16hex",
  "enc": "<65-byte-p256-ephemeral-pub-b64url>",
  "ct": "<hpke-ciphertext-b64url>"
}
```

-   **Relay `mode` variants (`POST /v1/send`, `<= 3,584` B emitted):**
    -   `e2ee`: `priority: "high"`, includes `enc` and `ct`.
    -   `wake`: `priority: "high"`, omits `enc` and `ct`.
    -   `silent`: `priority: "normal"`, omits `enc` and `ct` (budgeted
        background-refresh hint, default `4/hr` and `300 s` minimum spacing per
        subscription; maps to APNs `background` / `content-available: 1` and
        FCM normal-priority data-only).
    -   `liveactivity`: `priority: "high"` (iOS only; Android returns `400
        unsupported_platform`), sent with the subscription's separate
        relay-sealed `live_activity_token` and `live_activity: { event: "update"
        | "end", timestamp, content_state, stale_date?, dismissal_date?,
        relevance_score? }` carrying only privacy-safe aggregate counts and
        generic headlines matching `LiveActivityModels.swift` (since ActivityKit
        bypasses the NSE; `dismissal_date` is valid only when `event == "end"`).
    -   Relay-side scoping: `relay_token` is up to `2,048` B (`expires_at` in
        Unix epoch ms), upstream `collapse_key` is per-route hashed
        `hex(sha256(route_id || 0x00 || collapse_key)[..16])`, canonical-UUID
        `apns-id` is lowercased while `imp.mid` stays verbatim, and `POST`
        endpoints enforce a 10 s body-read timeout (`400 request_timeout`).
-   **Relay responses:** `202 Accepted` (`{ "ok": true }`), `400` malformed,
    `401` invalid/expired `relay_token`, `410 Gone`
    (`{ "error": "unregistered" }` when revoked or when APNs returns
    `410`/`BadDeviceToken` or FCM returns `UNREGISTERED`—instance immediately
    deletes the subscription), `413` body `> 4096` bytes, `429` rate-limited
    (with `Retry-After`), `502`/`503` upstream unavailable.
-   **Stateless revocation honesty:** The relay stores zero user records. To
    stop a rogue or unreachable server immediately after unpair,
    `POST /v1/revoke` verifies `sha256(revoke_secret) == revoke_hash` and
    inserts `sha256(route_id)` into a bounded, TTL-expiring ephemeral tombstone
    cache (evicted at `relay_token.exp`, `<= 30` days; contains no token, IP, or
    user data). If a tombstone is lost on relay restart, `relay_token` expiry
    caps exposure, Android drops unknown `route_id`s silently, and iOS has
    already deleted that pairing's key (showing at most a generic banner unless
    the app holds Apple's `com.apple.developer.usernotifications.filtering`
    entitlement).

### 5.2 Default E2EE Payload & Zero-Content `wake` Fallback

-   **Per-instance keypair:** Each `pairing_id` generates its own NIST P-256
    keypair (never shared across instances) and a random 128-bit `sender_tag`.
    iOS stores the private key in a shared App Group Keychain with
    `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly` so the Notification
    Service Extension (NSE) can decrypt while locked after first unlock. Android
    stores it in `AndroidKeyStore` without requiring user-auth per use (native
    ECDH on API 31+; AES-GCM-wrapped by a Keystore key on API 29–30).
-   **Cipher suite (`mode = "e2ee"`, default):** RFC 9180 HPKE Base mode:
    `DHKEM(P-256, HKDF-SHA256)`, `HKDF-SHA256`, `AES-256-GCM`,
    `info = "imp-push-v1"`,
    `aad = route_id || 0x00 || instance_id || 0x00 || msg_id`. Supported
    natively by iOS 17+ `CryptoKit` (well inside the NSE memory cap), standard
    Android crypto, and Rust. Plaintext JSON is capped at `2,048` bytes (`body`
    truncated to `<= 240` chars) so the final APNs/FCM envelope stays `<= 3,584`
    bytes (under the 4,096-byte platform limit):

```json
{
  "v": 1,
  "sender_tag": "<128-bit-b64url>",
  "kind": "mention",
  "title": "lead in #main",
  "body": "Ready for your review on the release checklist.",
  "route": { "view": "chat", "channel": "main", "thread": "msg-01948b70" },
  "seq": 1482,
  "badge": 3,
  "ts_ms": 1797885600000
}
```

-   **Platform delivery (`e2ee`):**
    -   *iOS:* `apns-push-type: alert`, `aps: { "alert": { "title": "Impromptu",
        "body": "New activity" }, "mutable-content": 1, "sound": "default",
        "thread-id": "<route_id>" }` plus `imp: { v, mode, rid, mid, enc, ct }`.
        `ImpromptuNotificationService` (`clients/mobile/ios/NotificationService/`,
        linking only `ImpromptuIOSCore`—never `-limpromptu_mobile`—to stay well
        under Apple's 24 MB / 30 s NSE budget) looks up `rid` in the shared App
        Group, decrypts via `CryptoKit` HPKE, verifies `sender_tag` in constant
        time, publishes the decrypted alert + local instance alias subtitle as
        `bestAttemptContent` immediately (so offline/unreachable Tailscale or
        expiry never loses the preview), strips raw `imp` while stamping a
        validated `imp_route` dictionary, updates the per-`pairing_id` badge
        sum, and runs a best-effort `5 s` bounded (`<= 64 KiB`)
        `GET /api/push/delta` pre-warm. Before first unlock, on unknown `rid`,
        or on decrypt/`sender_tag` failure, the generic `"New activity"`
        fallback renders with zero route attached.
    -   *Android:* **Data-only** FCM message (never a `notification` block, so
        `FirebaseMessagingService.onMessageReceived` always runs in background).
        Decrypts, verifies `sender_tag`, and posts via `NotificationCompat` (or
        drops silently if `rid` is unknown or `sender_tag` fails).
-   **Zero-content fallback (`mode = "wake"`):** Omits `enc` and `ct` (and omits
    `enc_alg`, `enc_pubkey`, and `sender_tag` on
    `PUT /api/push/subscriptions/{device_id}`); relay forwards only
    `{ v: 1, mode: "wake", rid, mid }`. The NSE (`8 s` timeout, `<= 64 KiB`
    streaming response cap within its ~30s budget) or
    `FirebaseMessagingService` fetches the latest summary directly from the
    paired instance via `GET /api/push/delta?since=<seq>` using the device
    Bearer token (refreshing once via `POST /api/auth/token` on `401`). If the
    instance is unreachable (e.g. LAN-only without Tailscale), it displays
    `"New activity on <local instance label>"` using the label stored solely
    on-device.

### 5.3 Abuse Limits, Failure Degradation & Web Push Coexistence

-   **Abuse & rate limits (zero PII):** In-memory token buckets keyed by
    `sha256(route_id)` (e.g. 30/min burst, 500/day) and
    `hmac(ephemeral_boot_salt, ip_prefix)` (`/32` IPv4, `/64` IPv6; e.g.
    120/min). Gate `/v1/register` with optional App Attest / Play Integrity
    assertions in production so third parties cannot abuse the relay. Log only
    aggregate counters (status, platform, latency bucket)—never tokens,
    `route_id`, ciphertext, or instance URLs.
-   **Graceful degradation:** The server enqueues pushes asynchronously in a
    bounded background worker (never blocking `store/commit` or
    `POST /api/reply`), suppresses pushes while the device holds a live
    foreground SSE connection in `PresenceRegistry` (`clients/web/src/api_presence.rs`),
    and applies exponential backoff + a circuit breaker on relay `5xx`/`429` or
    network errors. If the relay is disabled or down, SSE and foreground resume
    keep working normally and Settings surfaces a non-blocking status line.
-   **Web Push (VAPID) coexistence:** Browsers/PWAs bypass the relay completely.
    They register via the same `PUT /api/push/subscriptions/{id}` endpoint with
    `transport: "webpush"` (`endpoint`, `p256dh`, `auth`, and optional
    `muted_channels`), encrypted directly per RFC 8291/8292 (`aes128gcm` + ES256
    VAPID) using the server's `0600` `<auth_dir>/vapid.key` (persisted with
    subscriptions in `DeviceAuthStore` outside every `store.db` parent tree),
    and handled by a `push` listener in `clients/web/core/sw.ts`. Outbound delivery uses
    strict HTTPS, two-phase DNS/IP SSRF blocking (rejecting private, loopback,
    link-local, CGNAT, and metadata IPs plus mixed DNS answers), pinned DNS, no
    proxy, and no redirects. Subscriptions auto-prune on logout, device revoke,
    and upstream `404`/`410` (clearing only `live_activity_token` when a Live
    Activity send expires). Both transports share one trigger filter (mentions,
    `waiting:<viewer>`, pending `inbox` asks/approvals, and owned/assigned task
    blockers/completions), suppressing visible alerts while the target
    principal/device holds an active foreground lease in `PresenceRegistry` or
    for muted/non-visible channels.
-   **Compact background delta (`GET /api/push/delta`):** Shared by the PWA
    Service Worker and native background refresh/NSE across cookie and `Bearer`
    (including `read_only`) auth. Accepts `since` (default `0`), `limit`
    (`1..=100`, default `50`), optional `store_id`, `subscription_id`, and
    comma-separated `muted` channels. Returns `private, no-cache` JSON with a
    viewer-scoped weak `ETag`/`304`, hard-capped at `64 KiB` (`v`,
    `instance_id`, `principal_hash`, `store_id`, `store_uid`, `schema_version`,
    `since_seq`, `head_seq`, `events_floor_seq`, `next_since`, `has_more`,
    `truncated`, `resync_required`, optional `resync_reason`,
    `badges: { unread, mentions, waiting, decide }`, and compact `messages`,
    `threads`, `inbox`, and `brief` arrays) filtered by `channel_acls`,
    `visibility:*`, inbox responder/tool access scoping, and muted channels.
    `principal_hash` is the canonical 32-lowercase-hex SHA-256 prefix matching
    Zone B's `computePrincipalHash` over the same sanitized viewer handle that
    `GET /` emits in `<meta name="imp-user-name">` (so `Bearer` and
    session-cookie callers agree before Zone B first opens, and older servers
    omitting the field degrade safely).

### 5.4 Foreground/Background SSE Resume & Deep Links

-   **Sleep & network handoff (Wi-Fi <-> cellular <-> Tailscale):** On
    `lifecycle.onPause`, flush pending IndexedDB writes, push the latest
    `offline.reportQueuedCount`, cancel any in-flight iOS asset warm, and close
    SSE cleanly after a brief grace window (avoiding zombie half-open sockets).
    On `lifecycle.onResume` or `lifecycle.onNetworkChange(true)`: (1) re-verify
    the handshake (`instance_id`, protocol, `ui_version`; failing closed to Zone
    A on mismatch/skew) and silently refresh `imp_ui_session` if expired or
    within 60s of expiry (preserving cached views and outbox on transport
    errors, §3.3), (2) force-reopen `GET /api/events` with `?cursors=` and
    `Last-Event-ID` cursor vector (reusing `store.ts`'s `reopen` path and
    `resync` when gap `> DEFAULT_SSE_RESYNC_MAX_GAP`), (3) probe any
    `inflight`/`unknown` outbox entry via `GET /api/ops/{client_op_id}` before
    retrying, (4) drain queued `outbox` items in causal FIFO order
    ([`offline.md`](./offline.md) §5.3), and (5) if `ui_version` changed or
    `needs_rewarm` is set, stage the new `ui_version` in the background without
    force-reloading mid-drain or mid-edit (§3.3). Make `POST /api/reply` record
    `send_dedupe` atomically inside the same `Store` commit (and honor
    `Idempotency-Key` in `POST /api/feedback`) so retries across mid-flight
    drops never duplicate messages.
-   **Memory pressure & mobile blob budget:** Mobile environments default
    `createOfflineCache` to a `32 MiB` remote-blob LRU cap
    (`MAX_MOBILE_CACHED_BLOBS_BYTES`; desktop stays `64 MiB`), keeping `outbox`,
    `drafts`, and `staged` blobs exempt. On iOS
    `UIApplication.didReceiveMemoryWarningNotification` (and
    `didReceiveMemoryWarning()`), native evicts idle Zone B LRU slots, cancels
    any in-flight HTML warm, and emits `memoryWarning` to the active Zone B via
    `window.ImpHost.lifecycle.onMemoryWarning` ->
    `PlatformAdapter.lifecycle.onMemoryWarning` (`clients/web/core/host/platform.ts`);
    `attachNativePlatformBridge` cancels any active asset warm and revokes
    off-screen/unpinned `blob:` URLs while preserving visible, pinned, and
    staged blobs and re-acquiring cleanly on scroll-back
    ([`offline.md`](./offline.md) §4.2; guarded on the web/mobile cache path by
    `packages/workbench/ui/tests/ios_s8_mobile_cache.test.ts`,
    `packages/workbench/ui/tests/s5f_instant_loads.test.ts`, and
    `packages/workbench/ui/tests/s9_instant_loads_perf_cdp.test.ts`).
-   **Native iOS background engine (`clients/mobile/ios/`):**
    -   *Entitlements & modes:* Host app declares `aps-environment`
        (`$(IMP_APS_ENVIRONMENT)`), App Group `$(IMP_APP_GROUP_IDENTIFIER)`
        (default `group.is.suo.impromptu`), `UIBackgroundModes`
        (`remote-notification`, `fetch`, `processing`), and
        `BGTaskSchedulerPermittedIdentifiers` (`<bundle_id>.refresh`,
        `<bundle_id>.bundle-stage`). `ImpromptuNotificationService` shares only
        the App Group (no `aps-environment`). `PrivacyInfo.xcprivacy` declares
        `CA92.1` (app `UserDefaults`) and `C617.1` (file timestamps).
    -   *Registration & rotation:* `PushRegistrationCoordinator` stores each
        pairing's P-256 keypair, `sender_tag`, `relay_token`, `revoke_secret`,
        and optional relay-sealed Live Activity route in the App Group Keychain
        (`$(IMP_BUNDLE_IDENTIFIER).push.v1`,
        `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`, alongside
        `$(IMP_BUNDLE_IDENTIFIER).pairing.v1` with one-way legacy migration),
        fenced on `(instanceId, deviceId)`. `IMPPushRelayURL` defaults to
        `https://push.impromptu.suo.is` only when absent, empty, or the
        unexpanded `$(IMP_PUSH_RELAY_URL)` build setting; invalid or non-public
        overrides fail closed instead of falling back to the default relay.
        Tokens rotate 7 days before the 30-day `expires_at` (or on APNs
        token / `env` change), and switching `e2ee -> wake` rotates the keypair
        and rejects `e2ee` envelopes in the NSE. Paired Zone B exposes
        `push.v1`, `push.relay_e2ee_v1`, `push.relay_wake_v1`,
        `background.delta_v1`, and `background.outbox_v1` (all withheld in Demo
        Mode and sandboxed frames); Zone A routes `instance.setPushMode` with
        `0 ms` optimistic update, per-pairing generation guards, and rollback.
    -   *Shared App Group delta cache & schedulers:* `AppGroupDeltaCache` stores
        per-`pairing_id` `deltas.json`, `cursor.json`, and `outbox/` under
        `completeUntilFirstUserAuthentication` with symlink rejection,
        in-process mutex + POSIX `flock` (held strictly across local I/O), and
        atomic temp-file replace. Base `/api/push/delta` records remain capped
        at `<= 64 KiB` each (strictly enforced for `.nseWake`/`.nseE2EE` and
        monolith pairings); `.silentPush` and `BGAppRefreshTask` wakes on
        pairings with a non-empty `PairingBackgroundProfile.storeApiPrefix`
        (when not low-power, constrained, expensive, low-storage, or active in
        the foreground Zone B `InstanceView`) additionally run a bounded
        (`<= 256 KiB` UTF-8, within `12 s`, `0` Tier 3b archive backfill)
        `POST <storeApiPrefix>/query` pull (`events_page` + `incoming_trees`
        with `{ edge_kinds: ["replies_to"], exclusion: { exclude_tags:
        ["superseded"] }, limit: 75 }`, prioritizing any pushed target root
        first, up to `25` roots), validate responses via `JSONValue.parse(...,
        maxDepth: 16, rejectTier1Keys: true)` and 6-part weak-ETag
        `viewer_scope` checks, and stage `stagedSyncJson` (`{ v: 1,
        eventsPage?, incomingTrees?, treeQuery? }`) plus optional `events`,
        `revEpoch`, `aclEpoch`, and `viewerScope` inside the per-pairing
        `8`-entry / `512 KiB` / `24 h` TTL cache (raising `stageDelta`'s
        single-record cap only for `allowStagedSync` wakes within the `528 KiB`
        `ImpHost` reply ceiling, and dropping only `stagedSyncJson` if hygiene
        or byte validation fails so base badges/delta are preserved). Entries
        are deduplicated on `(storeId, sinceSeq, headSeq)` so quiet `sinceSeq
        == headSeq` polls refresh only cursor/ETag and badges without erasing
        prior payloads, `hasMore` pages, or `resyncRequired` markers (deferring
        `resync_required` and `store_uid`/`schema_version`/`rev_epoch`/
        `acl_epoch`/`viewer_scope` mismatches to foreground reopen without
        downgrading `head_seq`, and evicting stale entries on rotation). Each
        staged record carries the server-resolved `principal_hash` from
        `GET /api/push/delta` (strictly validated as `[0-9a-f]{32}`, restricted
        for non-generic human `creds.principal` to its raw or sanitized
        viewer-handle hash, rejecting `anon` for authenticated pairings, and
        falling back to `PrincipalHash.compute(creds.principal)` when an older
        server omits the field so mismatched Zone B partitions fail closed)
        while the outer cache entry, in-flight profile/`clearGeneration`
        checks, and `drainStagedDeltas` / `onStagedDelta` (forwarding exact
        `maxReplyBytes = 528 KiB` and leaving overflow queued for paginated
        drains) stay natively fenced on `(instanceId,
        PrincipalHash.compute(creds.principal), deviceId)` without exposing
        owner metadata over `ImpHost`. NSE (`ImpromptuNotificationService`,
        strictly `GET /api/push/delta` `<= 64 KiB`), silent
        `content-available: 1` pushes, and `BGAppRefreshTask` (`15 min` base,
        `60 min` constrained/low-power, `4 h` max exponential backoff, with
        low-storage, low-data, expensive-network, foreground-active,
        cancellation/expiration, and rate guards) run `GET /api/push/delta`
        with `If-None-Match`/`304` and single-flight `401` refresh (wiping
        staged payloads for that `pairing_id` only on `401` after refresh
        failure, logout, disconnect, revoke, or `clearStagedDeltas`);
        `BGProcessingTask` (`6 h` interval) pre-stages signed OTA UI bundles via
        `UIBundleManager.checkAndApply(..., armBootWatchdog: false)` when
        Ed25519 auto-check is enabled.
    -   *Lock-safe outbox flush & Live Activity push:* `BackgroundOutboxEngine`
        accepts `client_op_id`-keyed, `(instanceId, principalHash)`-fenced
        handoffs (native engine caps: `<= 100` items, `<= 8 MiB` per payload,
        `<= 16 MiB` total; inline `window.ImpHost.background.handoffOutbox`
        calls remain bounded by the `64 KiB` `ImpHost` envelope limit, ~`48 KiB`
        for base64 blobs, until a dedicated large-payload transport lands;
        metadata hints matching `BackgroundOutboxHint` plus optional
        `POST /api/commit` and `POST /api/blobs` payloads) and flushes across
        screen lock via `beginBackgroundTask` and a cookieless per-`pairing_id`
        background `URLSession` (`Idempotency-Key: <client_op_id>`). Because
        iOS background `URLSession` tasks always follow HTTP `3xx` redirects
        without invoking redirect delegates, the dispatcher cancels off-origin
        TLS server-trust challenges, rejects responses whose final URL leaves
        the requested origin or path (or exceeds `64 KiB`), and requires
        validated JSON before settling (non-negative `head_seq`/`seq` for
        commits, non-empty `<= 128 B` `id` for blobs, and `<= 68 KiB` JSON with
        explicit `committed|pending|rejected|unknown` on
        `/api/ops/{client_op_id}`).
        `one-way` entries and hints are strictly probe-only; interrupted or
        `401`-retried commits probe `GET /api/ops/{client_op_id}` before
        re-uploading, and settled receipts surface in `<= 64 KiB`-bounded
        chunks/pages via `onOutboxReceipts` / `drainOutboxReceipts` (keeping
        overflow persisted).
        `LiveActivityManager` requests `pushType: .token` for paired activities
        (`nil` for Demo), observes `pushToStartTokenUpdates`,
        `pushTokenUpdates`, `contentUpdates`, and `activityStateUpdates`, seals
        each pairing's activity token separately via `POST /v1/register` as
        `live_activity_token`, and clears/revokes it on end or disconnect.
        Disconnect, revocation, identity mismatch, and cross-instance or
        cross-principal re-pairing cancel the pairing's background `URLSession`
        (re-attaching after cold relaunch when a deferred upload marker exists,
        and skipping cancellation on BFU/I/O profile-read errors), wipe its App
        Group directory, badge entry, delivered notifications, and Keychain
        keys, and best-effort call `POST /v1/revoke` for both alert and Live
        Activity routes (plus `DELETE /api/push/subscriptions/{device_id}` on
        voluntary disconnect, omitted for revoked/mismatched/re-paired hosts).
-   **Deep-link routing (`instance + channel + thread`):**
    -   *Notification taps:* Carry `{ pairing_id, view, channel, thread }` in
        native `userInfo` (`imp_route`, trusted on iOS only after the NSE strips
        the raw `imp` envelope and validated against paired UUIDv4
        `pairing_id`s) / `Intent` extras (never via an untrusted URL string).
    -   *External scheme:*
        `impromptu://open?instance=<iid>&view=chat&channel=<ch>&thread=<id>`.
        (Universal Links / App Links cannot cover arbitrary user-owned domains
        statically.) Native validates `<iid>` strictly against already-paired
        instances (prompting to pick if two pairings ever match), activates that
        `InstanceView`, and emits `lifecycle.onDeepLink`—or appends validated
        `?view=chat&channel=<ch>&thread=<id>` matching `parseWorkbenchParams` in
        `packages/workbench/ui/shell.ts` (adding `channel` to
        `default.layout.json` `document.params` for parity). On an iOS cold
        offline boot, **never** append route query params to
        `/shell.html?v=<warmed_ui_version>` (which would miss the HTTP cache);
        buffer the route and emit `lifecycle.onDeepLink` after
        `offline.reportShellState({ status: 'ready' })` (uncached targets show
        the offline card per [`offline.md`](./offline.md) §4.3).

--------------------------------------------------------------------------------

## 6. Public Store Readiness

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Requirement | iOS (App Store) | Android (Google Play) | Design |
|---|---|---|---|
| **Reviewer demo mode** | Guideline 2.1 (App Completeness) | Play Console App Access | One-tap **"Try Demo"** on the Zone A pairing screen launching the **exact full Impromptu Web UI** (`clients/web/` + `packages/*/ui/dist/`) backed by a real seeded `impromptu_store` SQLite database (`demo.sqlite` copied to writable `Application Support/demo/store.db`) and served 100% offline by the embedded in-process Rust `store` + `impromptu_ui` runtime (§2.6)—full read/write fidelity, zero separate mock UI, zero server flakiness, plus a one-tap **Reset Demo Store** action (and optional hosted sandbox URL in reviewer notes). |
| **No-IAP positioning** | Guidelines 3.1.1 / 3.1.3 | Payments policy | Free, open-source companion app for user-operated servers and BYO model keys. Zero central account, zero paid tier, zero in-app checkout or external purchase links. |
| **Transport security (HTTPS / LAN / Tailscale)** | ATS (`NSAppTransportSecurity`): HTTPS default; `NSAllowsLocalNetworking = true` (`.local`, unqualified names, RFC 1918/loopback) + `NSLocalNetworkUsageDescription`. Do **not** set global `NSAllowsArbitraryLoads`. | Android Network Security Config (`network_security_config.xml`): `<base-config cleartextTrafficPermitted="false">` + `<domain-config cleartextTrafficPermitted="true">` for `localhost`, `127.0.0.1`, `::1`, `10.0.2.2`, and `local` (`includeSubdomains="true"`). Note: Android NSC does **not** support CIDR ranges (see §9). | Require HTTPS for all public and Tailscale hosts (`*.ts.net` via `tailscale serve`; note `100.64.0.0/10` is CGNAT, not RFC 1918). Show an explicit warning badge when pairing over cleartext LAN HTTP. |
| **Self-signed / private CA TLS** | Trust OS-installed user CA profiles; optional explicit per-instance SPKI pin in `URLSession` / `WKNavigationDelegate` challenge handler. | Include `<certificates src="user"/>` alongside `system` in `network_security_config.xml`. **Never** call `SslErrorHandler.proceed()` unconditionally (flagged by Play automated checks). | Recommend ACME / Caddy / `tailscale serve` or an OS-installed private CA (`mkcert`, `step-ca`). Fail closed on unexpected certificate changes. |
| **AI & UGC safety** | Guideline 1.2 (UGC) | AI-Generated Content policy | Keep in-app `POST /api/feedback` reporting visible, **and** expose native Zone A / escape-hatch **"Report content / issue"** (flags locally or submits to the instance / app support link without trusting a hostile server) and **"Disconnect & Revoke"** (wipes partition + Keychain + revokes device & push). State clearly in metadata that AI outputs come from the user's chosen server. |
| **Privacy & deletion** | Guidelines 5.1.1 / 5.1.2, `PrivacyInfo.xcprivacy` | Data Safety form | Zero analytics/ads/tracking SDKs. No central account; "Disconnect & Revoke" deletes all local data and revokes server tokens. Disclose transient, encrypted push-relay forwarding before enabling push. Request camera (QR), mic (`speech2text`), and notification permissions strictly just-in-time. |
| **OS ergonomics** | iOS 17.5+, Dynamic Island/home-indicator insets | API 29+, current Play target SDK, edge-to-edge insets, WebView 123+ check | Feed native insets and keyboard height through `PlatformAdapter.insets` into `--imp-inset-{top,right,bottom,left,kb}`; configure `WKWebView.scrollView.keyboardDismissMode = .interactive` on iOS Zone A, Zone B, and embedded demo views alongside `keyboardWillChangeFrameNotification` tracking. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 7. Deployment & Operations Playbook

Operational path from local device testing to public App Store and Google Play
releases, plus self-hosted server and `push-relay` hosting. (`clients/mobile/` scripts
and `clients/mobile/push-relay/` land in M2 and M3 respectively; nothing in §7.1 blocks
M1.)

### 7.1 One-Time Accounts & Canonical Identifiers (M2/M3)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Item | Requirement | Notes |
|---|---|---|
| **Apple Developer Program** | Paid membership ($99/yr, `developer.apple.com`) + **Apple silicon macOS with Xcode 27+** (local Mac or GitHub Actions `xcode-27` runner) | Provides signing certs, provisioning profiles, APNs `.p8` auth key, TestFlight, and App Store Connect. Apple requires macOS to sign and archive iOS builds, and Xcode 27+ (iOS 27+ SDK) for App Store Connect and TestFlight uploads starting April 2027 (`ITMS-90725`); the minimum deployment target stays iOS 17.5+ (`IPHONEOS_DEPLOYMENT_TARGET = 17.5`). |
| **Google Play + Firebase** | Google Play Developer account ($25 one-time, `play.google.com/console`) + free **Firebase project** | Firebase is used **only** for FCM HTTP v1 credentials (zero analytics SDK). Android builds run on Linux or macOS (Android Studio / Gradle + JDK). Recently created individual Play accounts require a 14-day closed test with 12 testers before Production; an Organization account (D-U-N-S number) skips that gate. |
| **Bundle ID / package name** | Canonical default: `is.suo.impromptu` (iOS App Group: `group.is.suo.impromptu`) | Confirmed for iOS and Android; **permanent** once published to either store. Forks override via untracked `Config/Local.xcconfig`, `IMP_BUNDLE_IDENTIFIER` / `IMP_APP_GROUP_IDENTIFIER`, or CI vars `IMP_IOS_BUNDLE_IDENTIFIER` / `IMP_IOS_APP_GROUP_IDENTIFIER` (`IMP_KEYCHAIN_SERVICE` derives `$(IMP_BUNDLE_IDENTIFIER).pairing.v1`, defaulting to `is.suo.impromptu.pairing.v1`). |
| **Relay domain & listing URLs** | Site/support/privacy base: `https://impromptu.suo.is`; proposed M3 relay: `https://push.impromptu.suo.is` | Public listing, support, and privacy-policy URLs live under `https://impromptu.suo.is`; `https://push.impromptu.suo.is` is needed at M3 for the default public `push-relay` (see §7.5 and §9). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 7.2 Dev & Dogfood Deployment (M2+)

Build the static web shell and sync assets into Capacitor first (introduced in
`M2.1`):

```bash
./clients/web/scripts/build_frontend.sh && npm --prefix mobile run sync
```

-   **iOS (direct device -> TestFlight):**
    -   *Direct USB / Wi-Fi install:* `npx --prefix mobile cap run ios` (or open
        `clients/mobile/ios/App` in Xcode and run on a connected iPhone).
    -   *TestFlight:* archive with Xcode 27+ / iOS 27+ SDK (via
        `clients/mobile/ios/scripts/archive_testflight.sh` or Xcode) and upload to App
        Store Connect (~5–10 minutes to appear in TestFlight). **Internal
        TestFlight** (up to 100 team users) requires zero App Review; **External
        TestFlight** (up to 10,000 testers via public link) requires one light
        review on the first build.
-   **Android (canonical installable PWA):**
    -   *Direct install:* open the instance over HTTPS (e.g. Tailscale Serve or
        reverse proxy) in Android Chrome, pair via `imp pair`, and choose
        **Install app** for 100% Web/PWA feature parity and zero WebView skew
        (no native Gradle APK/AAB build is maintained).
    -   *Optional future Play Store path:* wrap the canonical PWA in a Trusted
        Web Activity (TWA) if a Play Store listing is desired later.

### 7.3 Public Store CI Release & Review Flow (M3.4)

1.  **Lockstep versioning & automated CI (GitHub Actions):**
    `Cargo.toml` `[workspace.package].version` (`X.Y.Z`) stays in lockstep with
    `clients/mobile/ios/Config/Signing.xcconfig` (`MARKETING_VERSION`),
    enforced by `clients/mobile/scripts/release_meta.py` and
    `tools/verify/doctor.sh` (`mobile-version-sync` and
    `mobile-workflow-contract`). Every non-empty automated export push to `main`
    advances the patch version monotonically past `origin/main` (preserving an
    explicit higher `X.Y.Z` on first push and skipping zero-diff exports with no
    version-only commit). The iOS workflow runs a fast `changes` job on `push`
    to `main` that compares `github.event.before..github.sha` (with
    shallow-fetch and full-tree fallback on force-push or zero-SHA) and ignores
    lockstep version-only edits to `Signing.xcconfig`, so routine non-native
    `packages/` and `clients/web/` pushes do not trigger TestFlight uploads.
    The workflow also accepts `mobile-v*` tags and `workflow_dispatch`, pins all
    actions to 40-hex commit SHAs with `contents: read` permissions, isolates
    non-PR workflow runs by `github.run_id`, and sets
    `cancel-in-progress: false` on build and release/upload jobs:
    -   *iOS (`.github/workflows/ios.yml`, `xcode-27`):* triggers automatically
        on `push` to `main` touching `clients/mobile/ios/**`, `clients/mobile/src/**`,
        `clients/mobile/scripts/**`, `clients/mobile/tsconfig.json`, or
        `.github/workflows/ios.yml` (plus `mobile-v*` tags and
        `workflow_dispatch` with `upload_testflight=true`). Selects the latest
        stable Xcode 27+ (iOS 27+ SDK) via
        `clients/mobile/ios/scripts/select_xcode.sh` (failing fast if Xcode or the
        `iphoneos` SDK is `< 27`), runs Zone A web sync, Swift tests, and an
        unsigned Simulator build, then archives and uploads to TestFlight using
        the lockstep `MARKETING_VERSION` and monotonic `CURRENT_PROJECT_VERSION`
        (`github.run_number`) via `clients/mobile/ios/scripts/archive_testflight.sh`
        (skipping upload cleanly when App Store Connect secrets are absent).
    -   *Android (canonical installable PWA):* no separate native Android CI
        workflow runs; Android ships directly from the canonical `clients/web/`
        bundle validated by `.github/workflows/ci.yml` and released with `imp`
        via `.github/workflows/release.yml` (a TWA Play Store wrapper is an
        optional future path).
2.  **Store review checklist** (policy details in §6):
    -   Upload screenshots, support URL, and privacy-policy URL.
    -   Complete Apple privacy nutrition labels (`PrivacyInfo.xcprivacy`) and
        Play Data Safety form: no tracking, no central account, optional
        transient E2EE push forwarding.
    -   Include the AI-generated-content / UGC disclosure (connects to
        user-operated servers; in-app report + disconnect/revoke) and no-IAP
        companion positioning.
    -   Reviewer access instructions: *"Tap **Try Demo** on the first screen"*
        (runs the full Impromptu Web UI 100% offline against the bundled seeded
        `demo.sqlite` Store with one-tap **Reset Demo Store**, §2.6; optionally
        include a hosted sandbox URL as backup).
    -   Submit after dogfooding the exact TestFlight / Internal Testing build
        (typical first review: ~24–48 hours on App Store, ~1–3 days on Play).
3.  **Ongoing update cadence:**
    -   *Routine UI and plugin changes:* upgrade `imp` on the server (or publish
        a content-hashed `ui-bundle-manifest.json` bundle, §2.6) — **zero
        TestFlight rebuild and zero store release**. Paired phones load the new
        server-served TypeScript UI immediately, and `UIBundleManager`
        atomically verifies and hot-reloads the local UI bundle with instant
        fallback to the app-bundled UI.
    -   *Native shell, Zone A, plugin, permission, icon, `ImpHost`, or OS SDK
        changes:* landing on `main` automatically bumps the patch version and
        kicks off the iOS TestFlight build workflow (or tag `mobile-vX.Y.Z` for
        an explicit release) for promotion through TestFlight -> Production;
        Android receives updates directly via the canonical installable PWA.

### 7.4 Self-Hosted Server Exposure & PWA Fallback

-   **Expose `imp` over HTTPS:**
    -   *Tailscale (simplest for personal/team hosts):* run
        `tailscale serve --bg 7700` for automatic
        `https://<host>.<tailnet>.ts.net` TLS with zero open firewall ports and
        zero ATS/NSC exceptions.
    -   *Caddy / Cloudflare Tunnel / reverse proxy (public domain):* terminate
        TLS (e.g. automatic Let's Encrypt) in front of loopback `imp`, and set
        `[ui].public_url` and `[ui].trusted_proxies` (plus `[ui].base_path` for
        subpath mounts, and OIDC or service-token headers behind SSO proxies per
        §4.3).
-   **Pair a device:** run `imp pair` on the server (or open Workbench Settings
    -> Paired Devices / Pairing Mode), scan the terminal QR code or enter the
    URL + 8-char code in Zone A, and confirm the exact origin. Inspect or revoke
    devices anytime with `imp pair --list` and `imp pair --revoke <device_id>`.
-   **PWA fallback (available before M2 and alongside native apps):** open the
    same HTTPS/Tailscale URL in iOS Safari (*Share -> Add to Home Screen*) or
    Android Chrome (*Install app*) for standalone use; once `M3.2` lands, PWAs
    also receive direct VAPID Web Push with no relay (§5.3).

### 7.5 Stateless `push-relay` Deployment (M3)

`push-relay` compiles to a single static Rust binary / minimal `scratch`
container with **zero database and zero persistent disk state** (only in-memory
rate-limit buckets and the bounded TTL revocation tombstone cache, §5.1 and
§5.3). Deploy it behind HTTPS on any container host or small VPS (e.g. Cloud Run
with minimum 1 instance, Fly.io, or a single VPS) with `GET /healthz` wired for
health checks and **three environment secrets** (never passed in `argv` or
checked into config):

1.  **APNs `.p8` auth key** — from Apple Developer (does not expire), paired
    with non-secret key ID, team ID, and app bundle ID topic.
2.  **FCM service-account key** — JSON credentials from the Firebase project for
    FCM HTTP v1 delivery.
3.  **32-byte AEAD root sealing key** — encrypts/authenticates `relay_token`s;
    rotate via `kid` while retaining the previous key for unsealing across the
    30-day token TTL.

Configure the default `[ui.push].allowed_relays` to point at
`https://push.impromptu.suo.is` (proposed M3 default). Forks and private
deployments can self-host the exact same binary and override
`[ui.push].allowed_relays`, or disable push entirely with
`[ui.push].enabled = false`. Because the tombstone cache is ephemeral,
restarting or scaling replicas requires no shared DB; 30-day `relay_token`
expiry and on-device key deletion bound post-unpair exposure (§5.1).

--------------------------------------------------------------------------------

## 8. Phased Implementation Slices (M1 -> M3)

Each slice is one reviewable change with focused, mostly disjoint primary files.
`core/` stays **untouched** across all slices; only `M1.3` touches protected
`imp/` (requiring explicit owner sign-off, `IMPROMPTU_OWNER_APPROVED_CORE=1`).
`M1.1` and `M1.4` can proceed in parallel; once `M1.1` lands, `M1.2` and `M1.5`
follow in parallel.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Slice | Primary Paths | Deliverable, Key Edge Cases & Verification Oracle | Blocks |
|---|---|---|---|
| **M1.1** | `clients/web/src/{server,auth,asset_pack,frame,api_blobs,config}.rs` | `GET /.well-known/impromptu` + `GET /api/hello` (auth-exempt, `no-store`), persistent `<auth_dir>/instance_id`, `[ui].{auth_dir,instance_name,base_path,public_url,trusted_proxies}` (rejecting `auth_dir` inside any mounted `store.db` parent tree). *Edge cases:* subpath prefixing, spoofed `X-Forwarded-*` from untrusted peer rejected, zero secret/user leak. *Oracle:* Rust integration tests for root + `/imp` subpath + proxy trust. | M1.2, M1.6, M2.2 |
| **M1.2** | `clients/web/src/{auth,device_auth,api_blobs,server}.rs` | `0600` `<auth_dir>/devices.db` (outside every `store.db` parent tree), `POST /api/auth/pair/{start,exchange}`, `POST /api/auth/token` (rotation, 10s grace, reuse revocation), `POST /api/auth/session` (15m `HttpOnly` cookie), `GET\|DELETE /api/auth/devices*`, Bearer-aware CSRF (fixing remote `Origin: https://localhost`), strict Bearer-only CORS + `OPTIONS`, `private` `Cache-Control` on `/api/blobs/{id}`. *Oracle:* tests proving code expiry/5-attempt burn, replay revokes family, `read_only` cannot mutate or escalate via `x-impromptu-principal`, `store/read`, `store/open_sibling`, & `store/file_action` cannot see `devices.db`. | M1.3, M2.2, M3.2 |
| **M1.3** | `imp/src/cli/` *(protected `imp/`)*, `packages/workbench/ui/settings.ts` | Thin `imp pair` (default terminal QR + short code, `--list`, `--revoke`, `--revoke-all`) delegating to `clients/web/`, plus Workbench Settings "Paired Devices" section. *Oracle:* CLI + UI unit tests; zero business logic in `imp/`. | M2.2 |
| **M1.4** | `clients/web/core/client.ts`, `clients/web/core/transports/{store,sse_worker}.ts`, `clients/web/src/sse.rs`, `clients/web/components/frame.ts`, `packages/{workbench,swarm,speech2text}/ui/` | Unified `ImpClient` (`baseUrl`, single-flight `401` refresh, `fetch`-streaming `EventSourceLike` with Bearer + `Last-Event-ID`, `fetchBlobObjectUrl`), multi-store dotted SSE `id:`, migrate all ad-hoc `/api/*` callers, delete duplicate `new EventSource('/api/events')` in `shell.ts`. *Oracle:* TS unit tests for subpath + Bearer SSE + `401` retry; Rust multi-store `Last-Event-ID` test; grep check forbidding new bare `fetch('/api/` in UI. | M1.6, M2.2 |
| **M1.5** | `clients/web/core/{idb,sw}.ts`, `packages/workbench/ui/{omnibox,shell}.ts`, `packages/workbench/ui/layouts/default.layout.json`, `clients/web/src/{api,api_presence,api_feedback}.rs` | `instance_id`-scoped IDB/outbox/`BroadcastChannel`/`localStorage`/`sessionStorage`/SW cache/`SharedWorker` name + `purgeInstance`; atomic `send_dedupe` in `POST /api/reply`; honor `Idempotency-Key` in `POST /api/feedback`; add `channel` to `default.layout.json` `params`. *Oracle:* two-instance same-origin isolation + `purgeInstance` test; duplicate reply/feedback crash-retry test. | M1.6, M2.2 |
| **M1.6** | `clients/web/scripts/build_frontend.sh`, `clients/web/src/{asset_pack,server,hot_reload,frame}.rs`, `clients/web/core/{platform,sw}.ts`, `packages/workbench/ui/shell.ts` | Aligned with [`offline.md`](./offline.md) `M1.1`–`M1.2`: emit static `clients/web/dist/shell.html` (hashed CSP, relative importmap), serve `GET /shell.html` (`public, max-age=0, must-revalidate`, `ETag` + `304`, `Vary: Accept-Encoding` only, zero `Set-Cookie`, optional `?v=<ui_version>`), immutable matching `?v=<logo_v>` icons, `no-cache` `/manifest.webmanifest`, shared `GET /api/mvp/plugins` precache manifest, version-coherent `boot.js` (`snap:mvp_plugins:<uiVersion>` + `ImpClient` fallback), auth-purged `/plugin-assets/` SW caching + guarded `registerServiceWorker`, `PlatformAdapter` (web default incl. `offline` no-op), and `client.js` & `platform.js` in `OMITTED_CORE_IMPORTS`. *Oracle:* `build_frontend.sh --check`, `/shell.html` header/`ETag`/`304`/`Vary`/`?v=` tests, static-shell boot + version-mismatch refusal test, `PURGE_AUTH` wipes plugin assets, frame importmap excludes `client.js`/`platform.js`. | M2.1 |
| **M2.1** | `clients/mobile/`, `tools/verify/doctor.sh` | Capacitor iOS 17.5+ / Android API 29+ scaffold (`allowNavigation: []`, Android `appassets.androidplatform.net`), script syncing `clients/web/dist/shell.html` + assets to `clients/mobile/www/`, ATS + `network_security_config.xml`, `PrivacyInfo.xcprivacy`, `doctor.sh` guard forbidding `core`/`imp`/`plugins`/`ui` -> `clients/mobile/`. *Oracle:* clean iOS simulator + Android debug builds; `doctor.sh --strict`. | M2.2, M2.3 |
| **M2.2** | `clients/mobile/src/`, `clients/mobile/rust/`, `clients/mobile/scripts/sync_bundle.sh` | Zone A bundled TS shell (`@imp/{theme,core,components}`, §2.4): first-launch onboarding & multi-server switcher (URL probe, QR, 8-char code, origin confirmation, health/version & push/unread badges, rename alias, disconnect/revoke, report), Tier 2 `InstanceRegistry` in native Preferences (incl. `offline_shell` + `queued_outbox_count`, §3.5), Tier 1 Keychain/Keystore keyed by `pairing_id`, `instance_id` mismatch fail-closed guard, §3.4 version-skew & offline fallback card, unified Real-UI + seeded `demo.sqlite` Demo Mode over embedded Rust `store` + `impromptu_ui` (retiring bespoke mock demo views completely, §2.6), and fail-closed content-hashed `ui-bundle-manifest.json` hot-reload loader (`UIBundleManager`, `5 s` boot-handshake auto-rollback, pin/reset to bundled UI). *Oracle:* Rust + Swift + TS unit tests and mobile viewport CDP tests covering `InstanceRegistry` persistence + missing-Tier-1 restore (clearing `offline_shell`), spoofed `instance_id`, skew matrix, atomic 3-tier disconnect wipe, real-UI demo CRUD + reset against `demo.sqlite`, and atomic UI bundle hot-reload + corrupt/timeout rollback. | M2.3 |
| **M2.3** | `clients/mobile/ios/`, `clients/web/src/auth.rs` (OIDC, optional) | Native `InstanceView` plugin (iOS; Android uses the canonical installable PWA): `WKWebsiteDataStore(forIdentifier:)` (historical AndroidX `Profile` / `MULTI_PROFILE` gate retired), `POST /api/auth/session` cookie injection + silent refresh, origin/main-frame/subpath-bound `ImpHost` (`imp-host-v1`, incl. `offline.shell_warm_v1` handlers), iOS `NWPathMonitor` + `3 s` probe routing and `.returnCacheDataDontLoad` `/shell.html?v=<warmed_ui_version>` cold offline boot, `.atDocumentStart` subresource-error `WKUserScript`, `5 s`/`8 s` watchdog, single-attempt loop-free Zone A fallback, `WKWebsiteDataStore.remove(forIdentifier:)` atomic wipe (after `WKWebView` teardown), navigation guard, bridge-less SSO proxy auth sheet + per-instance proxy headers + OIDC PKCE, native escape hatch. *Oracle:* adversarial two-instance test (A cannot read B's cookie/IDB/token/HTTP cache; `/api/frame/{cap}` & deny-listed legacy `/widget_frame` see `window.ImpHost === undefined`; `window.Capacitor === undefined`; off-origin redirect blocked); iOS 17.5+ WebKit test confirming `.returnCacheDataDontLoad` hits a warmed `/shell.html?v=<ver>` + `private, immutable` `/plugin-assets/*` after force-quit offline (or hidden JS-disabled `WKWebView` warm fallback), single-attempt Zone A fallback on un-warmed/evicted cache (0 loops), and disconnect wipe removing both HTTP cache and IDB. | M2.4 |
| **M2.4** | `clients/mobile/`, `clients/web/core/platform.ts`, `packages/workbench/ui/` | `ImpHost` `PlatformAdapter` backend: haptics, gesture-gated `openExternal`, share-out, iOS Share Extension + Android `ACTION_SEND` (native upload to `/api/blobs` for chosen instance), keyboard/safe-area insets -> `--imp-inset-*`, iOS in-`WKWebView` atomic `ui_version` warmer (incl. active `[[stack]]` overlays, `<= 512` URLs / `32 MiB` decoded / `16 MiB` transfer caps, `10 s` debounce, `isExpensive`/`isConstrained`/`lowStorage` gating, `reportQueuedCount`, online `clearShellCache`), offline 15m session-expiry preservation, pause/resume/network-change handshake + SSE catch-up + outbox drain + background `ui_version` revalidation, optional biometric lock. *Oracle:* force-quit airplane-mode cold-launch full-UI test (incl. expired `imp_ui_session`, queued write, buffered deep link, and `[[stack]]` overlay), partial `v2` warm retaining `v1` (0 mixed-version imports), `schema_changed` invalidation, Wi-Fi-to-cellular/reconnect drain + `v2` staging (0 lost/dup ops); TestFlight + Play Internal Testing upload. | M3.3 |
| **M3.1** | `clients/mobile/push-relay/` (standalone Rust crate) | Stateless relay (`POST /v1/{register,send,revoke}`, `GET /healthz`), AEAD-sealed `relay_token` with `kid` rotation, APNs HTTP/2 + FCM HTTP v1 clients, in-memory rate limits, bounded TTL revocation tombstone cache, optional App Attest / Play Integrity check, zero-PII metrics. *Oracle:* unit/integration tests against mock APNs/FCM (`202`, `401`, `410`, `413`, `429`, revoke, key rotation, zero payload in logs). | M3.2, M3.3 |
| **M3.2** | `clients/web/src/push.rs` (or `packages/services/`), `clients/web/core/sw.ts` | `PUT\|GET\|DELETE /api/push/subscriptions/{id}` in `devices.db`, `[ui.push].{enabled,allowed_relays}`, RFC 9180 HPKE `e2ee` + `wake` + VAPID `webpush` senders, `PresenceRegistry` active-SSE suppression, async bounded queue with backoff/circuit breaker/`410` prune, SW `push` listener. *Oracle:* cross-language HPKE test vector, `<= 3,584`-byte envelope cap, relay-down non-blocking commit test, `410` auto-delete, VAPID test. | M3.3 |
| **M3.3** | `clients/mobile/ios/` (NSE), `clients/mobile/src/` | Per-`pairing_id` P-256 keypair + `sender_tag`, iOS `ImpromptuNotificationService` NSE (decrypt + BFU fallback + `wake` `/api/push/delta` fetch, shipped with silent push, `BGAppRefreshTask`/`BGProcessingTask`, App Group delta cache, lock-safe outbox flush, and Live Activity push-to-update), Android served via canonical PWA Web Push (native `FirebaseMessagingService` retired), 30d `relay_token` refresh, `POST /v1/revoke` on disconnect, validated deep links (`pairing_id` / `impromptu://open` -> `?view=chat&channel=&thread=`). *Oracle:* locked-device E2EE decrypt, wrong `sender_tag` rejected, `wake` offline fallback, tap opens exact instance + channel + thread, unpair stops delivery. | M3.4 |
| **M3.4** | `clients/mobile/`, `.github/workflows/`, store metadata | Tag-driven `mobile-vX.Y.Z` CI release pipeline (§7.3), `push-relay` deployment (§7.5), native "Report content / issue" + "Disconnect & Revoke" polish, privacy labels / Data Safety / AI-content disclosures, reviewer walkthrough notes, full security & offline regression sweep (incl. iOS cold-offline boot, eviction fallback, and disconnect wipe), App Store + Google Play submission. *Oracle:* clean review-checklist pass on release builds (iOS + Android). | Launch |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### Non-Goals (M1–M3)

-   Running local LLM inference or subprocess-spawning agent runtimes on-device
    (only the self-contained, offline-only Rust `store` + `impromptu_ui` Demo
    sandbox runs in-process, §2.6).
-   Self-updating Zone A's privileged pairing/credential shell via remote code
    (content-hashed `ui-bundle-manifest.json` hot-reloads strictly update the
    isolated Workbench + plugin UI asset bundle with fail-closed rollback and a
    bundled-UI pin, §2.6).
-   Home-screen widgets, Siri/App Intents, Live Activities, or watchOS/Wear OS
    (additive post-M3 using the same `devices.db` + `ImpClient` seam).
-   A replicated client-side SQLite `store.db` for paired servers or a parallel
    cross-instance `Store` sync protocol (each paired server's `store.db`
    remains authoritative; see §3.5).
-   Any modification to `core/`, a separate hand-maintained mock demo UI, or a
    central Impromptu user account.

--------------------------------------------------------------------------------

## 9. Open Decisions (Non-Blocking for M1)

Implementation proceeds with the recommended defaults below until confirmed
before M2/M3 store launch:

1.  **Android cleartext LAN IP literals:** Keep
    `cleartextTrafficPermitted="false"` with `localhost`/`127.0.0.1`/`::1`/
    `10.0.2.2`/`local` (`includeSubdomains="true"`) only (recommended—strictest
    Play posture; LAN IP users use `*.local` mDNS, local CA HTTPS, or
    `tailscale serve`), or permit cleartext in `network_security_config.xml` and
    enforce RFC 1918-only `http://` in app code (since Android NSC lacks CIDR
    rules)?
2.  **Repo placement for `clients/mobile/` and `clients/mobile/push-relay/`:** Keep both as OSS
    directories in this repo, with `clients/mobile/push-relay/` under `clients/mobile/`
    (recommended for lockstep `ImpClient` / `ImpHost` / HPKE test vectors,
    excluded from the default Cargo workspace where appropriate), or split
    `clients/mobile/push-relay/` into a separate repository?
3.  **Hosted relay operations & app ID:** Canonical bundle ID / package name
    (`is.suo.impromptu`, iOS App Group `group.is.suo.impromptu`) and default
    site/support/privacy base (`https://impromptu.suo.is`) are confirmed (§7.1).
    Remaining for M3 launch: confirm the public relay domain (proposed default:
    `https://push.impromptu.suo.is`) and whether to enforce App Attest / Play
    Integrity on `POST /v1/register` (recommended, with a flag to disable for
    self-hosted relays and F-Droid/sideloaded builds).
4.  **Minimum OS floor:** Confirm iOS 17.5+ (required by CSS `light-dark()` in
    `clients/web/dist/theme.css` and `WKWebsiteDataStore(forIdentifier:)`) and Android
    API 29+ with System WebView 123+ (`light-dark()` + `MULTI_PROFILE`).
