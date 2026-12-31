# Impromptu Mobile Companion (Zone A)

Zero-npm OSS workspace for the trusted bundled Zone A companion shell described
in `specs/mobile-native.md` and `specs/offline.md`. It lives outside the Cargo
workspace and compiles strictly against `@imp/theme`, `@imp/core`, and
`@imp/components` with zero `package.json`, lockfiles, or `node_modules`.
`core/`, `imp/`, `packages/`, and `clients/web/` must never import from `clients/mobile/`.

This workspace ships the native **iOS** companion (`clients/mobile/ios/`) and
the standalone E2EE push relay (`clients/mobile/push-relay/`). **Android** is
served by the canonical installable PWA in `clients/web/` (100% Web/PWA feature
parity, zero WebView skew; a Trusted Web Activity Play Store wrapper is an
optional future path).

## Layout

- `clients/mobile/tsconfig.json` — strict ES2022 config extending `tsconfig.base.json`.
- `clients/mobile/src/discovery.ts` — URL normalization, host/TLS/Tailscale
  classification, `/.well-known/impromptu` -> `/api/hello` -> `/readyz`
  discovery (including single-hop same-origin `StaticUiHost` `role: "ui"` ->
  `/stores/<id>` resolution), and `[1, 2]` protocol-skew checks.
- `clients/mobile/src/pairing.ts` — dual-format `impromptu://pair?v=1&...` and unified
  `https://.../pair#code=...` validation, 8-character Crockford Base32 code
  normalization, mandatory origin-confirmation model, and typed pairing error
  mapping.
- `clients/mobile/src/registry.ts` — Tier 2 v1 `InstanceRegistry` keyed by client UUIDv4
  `pairing_id` (no Tier 1 secrets) and missing-credential reconciliation.
- `clients/mobile/src/host_bridge.ts` — frozen `impZoneA` JSON bridge (`<= 64 KiB`,
  depth `<= 16`, rejecting `__proto__`/`constructor`/`prototype` and Tier 1
  token keys) plus the web/headless fallback adapter.
- `clients/mobile/src/ui_bundle.ts` — fail-closed `ui-bundle-manifest.json` contract,
  Apple Guideline 2.5.2 interpreted-asset allowlist, per-file SHA-256 + optional
  Ed25519 signature verifier, and state-preserving hot-reload helper.
- `clients/mobile/src/controller.ts` — headless Zone A state machine (cold-boot routing,
  fail-closed identity guard, single-attempt loop-free offline fallback,
  offline-safe Disconnect & Revoke, native Demo Mode handoff, and live UI bundle
  controls).
- `clients/mobile/src/app.ts`, `clients/mobile/src/main.ts`, `clients/mobile/src/zone_a.css` — Light-DOM
  companion shell UI using `@imp/components`, semantic `--imp-*` tokens,
  `env(safe-area-inset-*)`, and `>= 44px` touch targets (zero bespoke demo UI).
- `clients/mobile/rust/` — standalone Cargo crate (`impromptu_mobile`, zero-plugin
  production staticlib `default = []` implementing the fail-closed
  `ui-bundle-manifest.json` verifier/signer, Tier-1 `imp.view@1` fallback
  resolver, and C-FFI bridge `include/impromptu_mobile.h` per
  `specs/packages.md` `FB-8`; plus opt-in `--features demo` + CLI
  `imp-mobile-demo` embedding `impromptu_store` + `impromptu_ui`, the Sudoku
  `demo.sqlite` seeder, and writable `Application Support/demo/store.db`
  lifecycle + one-tap reset).
- `clients/mobile/push-relay/` — standalone Cargo workspace (`impromptu_push_relay`,
  binary `imp-push-relay`) outside the root `Cargo.toml` providing the
  stateless, zero-database E2EE push relay for both iOS (APNs HTTP/2) and
  Android (FCM HTTP v1); see `clients/mobile/push-relay/README.md`.
- `clients/mobile/scripts/build.sh` — compiles `clients/mobile/src/` into gitignored
  `clients/mobile/dist/`.
- `clients/mobile/scripts/sync_web.sh` — deterministically stages gitignored
  `clients/mobile/www/` for `capacitor://localhost` (`index.html`, `zone-a/*`,
  SHA-256-verified `assets/<sha16>/ui/*`, built-in plugin `dist/` bundles,
  `sync_manifest.json`, and `clients/web/dist/shell.html`).
- `clients/mobile/scripts/sync_bundle.sh` — single deterministic sync command packing
  the full Impromptu Web UI (`clients/web/` +
  `packages/*/ui/{*.css,*.view.json,layouts/*.json,views/*.view.json,dist/*}`)
  with `ui-bundle-manifest.json`, syncing `clients/mobile/www/`, and generating +
  verifying the canonical Sudoku `demo.sqlite` into gitignored `bundle/` under
  `clients/mobile/` (optional in-place Ed25519 signing using
  `IMP_UI_BUNDLE_ED25519_PRIVATE_KEY` and fail-closed verifying-key parity via
  `--expected-public-key-hex`).
- `clients/mobile/scripts/publish_ota_bundle.sh` — builds, optionally Ed25519-signs,
  and fail-closed verifies (`imp-mobile-demo verify-bundle` + Guideline 2.5.2
  allowlist + zero symlinks + `demo.sqlite` parity) a single-origin GitHub Pages
  OTA tree at `<site>/ui-bundle/{ui-bundle-manifest.json,ui/**,plugins/**}`
  (keeping `demo.sqlite` out of the public OTA payload).
- `clients/mobile/scripts/release_meta.py` — stdlib helper for lockstep `X.Y.Z` version
  checks/stamping (`Cargo.toml`, `clients/mobile/rust/Cargo.toml`,
  `clients/mobile/ios/Config/Signing.xcconfig`, `clients/mobile/src/discovery.ts`,
  and `clients/mobile/ios/Sources/ImpromptuIOSCore/Constants.swift`), dual-track
  iOS change classification (`ui-only` live OTA publish vs `native-ios`
  TestFlight archive + OTA publish), and compatible `ota_min_app_version`
  derivation.
- `clients/mobile/tests/` — deterministic unit tests, toolchain/release checks, and
  headless mobile viewport checks.
- Native iOS host (`clients/mobile/ios/`) consumes `clients/mobile/www/`, `impZoneA`
  (including `instance.setPushMode` and exact `pairing_id` deep links),
  `UIBundleManager` (atomic `Application Support/ui-bundles/` hot-reload with 5s
  boot handshake + instant rollback), `BackgroundEngineController` (APNs
  registration + 30-day relay rotation, silent `content-available` pushes,
  `BGAppRefreshTask` delta pre-warm, `BGProcessingTask` signed UI-bundle stage
  checks, per-`pairing_id` App Group delta cache, lock-safe outbox flush via
  `beginBackgroundTask` + background `URLSession`, and Live Activity APNs
  push-to-update), the lightweight `ImpromptuNotificationService` extension
  (`clients/mobile/ios/NotificationService/`, linking only `ImpromptuIOSCore` for RFC
  9180 HPKE E2EE decryption, BFU fallback, and bounded `wake` delta pulls), and
  `EmbeddedDemoServer` (serving the full Impromptu Web UI against the seeded
  `demo.sqlite` over isolated loopback with push/background capabilities
  withheld; requires Xcode 27+ / iOS 27+ SDK for builds and TestFlight archives;
  minimum deployment target iOS 17.5).

## Build, Stage & Test

```sh
./clients/mobile/scripts/build.sh
./clients/mobile/scripts/build.sh --check
./clients/mobile/scripts/sync_web.sh
./clients/mobile/scripts/sync_web.sh --check
./clients/mobile/scripts/sync_bundle.sh
./clients/mobile/scripts/sync_bundle.sh --check
cargo test --manifest-path clients/mobile/rust/Cargo.toml
node --experimental-strip-types --no-warnings clients/mobile/tests/zone_a.test.ts
./clients/mobile/tests/ios_toolchain_test.sh
./clients/mobile/tests/ios_dev_run_test.sh
./clients/mobile/tests/mobile_release_test.sh
./clients/mobile/tests/ota_bundle_publish_test.sh
```

## Fast Mac-to-iPhone Dev Loop (No TestFlight)

Use `clients/mobile/ios/scripts/dev_run.sh` on macOS (Xcode 27+) to build, install, and
launch directly onto a paired USB or wireless iPhone via `xcodebuild` +
`xcrun devicectl`, reusing warm gitignored `DerivedData/` (under `clients/mobile/ios/`)
and `rust/target/` (under `clients/mobile/`) for ~15–45s incremental builds (~10–15s
Swift-only). Set `DEVELOPMENT_TEAM` once in untracked `Config/Local.xcconfig`
(alongside `clients/mobile/ios/Config/Signing.xcconfig`, or via the environment) for
physical devices; `--simulator` builds unsigned with zero signing secrets.

```sh
# Auto-detect connected USB/wireless iPhone (prefers connected, wired, iPhone)
./clients/mobile/ios/scripts/dev_run.sh

# Fast Swift-only rebuild to a named iPhone or UDID
./clients/mobile/ios/scripts/dev_run.sh --device "My iPhone" --skip-rust --skip-web

# Debug-only live-host reload (< 1s UI iteration inside the real native shell)
./clients/mobile/ios/scripts/dev_run.sh --skip-rust --skip-web --live-url http://macbook.local:7700

# Unsigned iOS Simulator fallback or preview planned commands without building
./clients/mobile/ios/scripts/dev_run.sh --simulator --live-url http://127.0.0.1:7700
./clients/mobile/ios/scripts/dev_run.sh --simulator --dry-run
```

- `--live-url` (or `IMP_DEV_LIVE_URL`, forwarded via
  `DEVICECTL_CHILD_IMP_DEV_LIVE_URL` / `SIMCTL_CHILD_IMP_DEV_LIVE_URL`) is
  compiled strictly under `#if DEBUG` and rejected with `--release`; Release and
  TestFlight builds ignore it completely. It accepts explicit `http://` on
  loopback/LAN (matching ATS `NSAllowsLocalNetworking`) and `https://` for
  remote/Tailscale hosts, with no credentials, query, or fragment. If the URL
  matches a paired server in `InstanceRegistry`, it opens that paired instance
  online (preserving Keychain session and APNs, honoring biometric lock);
  otherwise it loads inside an isolated non-persistent Zone B `WKWebView` with
  safe-area insets, haptics, status bar sync, Live Activities, Share/native
  intake, and a **Reload Live Host** / **Exit to Servers** sheet without
  touching OTA bundle state.

## Pairing iOS With a Local OSS Host

1. **Expose the host securely:**
   - **Tailscale HTTPS (recommended):** run `imp up --tailscale` (or configure
     `tailscale serve --bg 7700`) so the server stays bound to loopback behind
     an HTTPS `*.ts.net` URL with `[ui].device_auth = true`, `[ui].auth_token`,
     `[ui].public_url`, and `[ui].trusted_proxies` configured. Plain `http://`
     to Tailscale CGNAT (`100.64.0.0/10`), IPv6 ULA (`fd7a:115c:a1e0::/48`),
     `*.ts.net`, and `*.beta.tailscale.net` is rejected.
   - **Trusted LAN HTTP:** set `device_auth = true` and a non-empty
     `auth_token` under `[ui]` in `config.toml` (keep `auth_dir` outside the
     Store directory; the default `~/.config/impromptu/auth` is already
     disjoint from `~/.local/state/impromptu/store.db`), then start with
     `--bind 0.0.0.0 --allow-remote`. Non-loopback binds without
     `--allow-remote` and auth (`auth_token` or `device_auth`) fail closed;
     `auth_token` is required to sign into the web UI and mint the first pairing
     code.
2. **Pair from the web UI or CLI:** open **Settings -> Paired Devices**
   (Pairing Mode) on the host — or run `imp pair` (prints a terminal QR code by
   default; `[ui].device_auth` defaults to `true` on loopback) — to mint a
   5-minute QR code (`impromptu://pair?v=1&url=...&code=...&iid=...`) or
   8-character Crockford Base32 code (`owner` or `read_only` scope). In the iOS
   app, scan a QR code or paste a pairing link (accepting both
   `impromptu://pair?v=1&...` and unified
   `https://<host>[:port][<base_path>]/pair#code=<secret>` links; pasting never
   requests camera permission), or enter the server URL + code and approve the
   mandatory origin-confirmation prompt. If a Tailscale host is unreachable
   during discovery (non-TLS failure), Zone A holds the unconsumed code
   strictly in memory (up to 5 minutes, never persisted or exchanged) behind a
   **Retry** / **Cancel** card and wipes it on cancel, host/code edit, or
   expiry. If `auth_modes` omits `device_pair`, Zone A blocks pairing
   confirmation and explains how to enable `[ui].device_auth = true`.
3. **Sessions, SSE & background resume:** after `POST /api/auth/pair/exchange`
   (or `POST /stores/<id>/api/auth/pair/exchange` behind default `StaticUiHost`
   same-origin store proxying), native iOS stores the rotating device tokens in
   Keychain (never in WebView storage) and exchanges the access token at
   `POST <storeMount>/api/auth/session` for an `HttpOnly; SameSite=Lax`
   `imp_ui_session` cookie (scoped to `Path=<base_path>/stores/<id>/` on
   `StaticUiHost`; `; Secure` on HTTPS, `100.64.0.0/10`, `*.ts.net`, and dotted
   public hosts; omitted only on loopback, RFC 1918 / link-local / IPv6 ULA,
   `*.local`, `*.localhost`, and unqualified single-label LAN hosts such as
   `http://macbook:7700`). Because browser `EventSource` cannot send custom
   `Authorization` headers, Zone B authenticates Direct-Store SSE
   (`/stores/<id>/api/v1/events` or `/api/v1/events`, plus legacy `/api/events`)
   with that cookie, resumes via `Last-Event-ID` / `since_seq` after iOS
   foreground refresh, and closes live SSE streams immediately when the device
   is revoked in **Settings -> Paired Devices** (or via **Disconnect & Revoke**
   in iOS). Native feedback, outbox flush, and push sync likewise route directly
   to `<storeMount>/api/v1/{commit,blobs,query,ops/{id}}` and
   `<storeMount>/api/push/{subscriptions/{id},delta}` on Direct-Store hosts.
4. **Connected-Mode updates vs. Offline Demo OTA:**
   - **Connected Mode (Zone B)** loads and hot-reloads UI assets directly from
     the paired host via `/api/version`, SSE `frontend_reload`, `/shell.html`,
     and content-hashed `/assets/<sha16>/...`. `imp ui` intentionally keeps
     `/plugin-assets/*` behind authentication and does not serve an
     unauthenticated `/ui-bundle/` endpoint.
   - **Offline Demo Mode** runs the embedded SQLite `impromptu_mobile` server
     with its own isolated `instance_id` and loopback cookie, and pulls signed
     OTA UI bundles from the GitHub Pages `ui-bundle` feed below (or, for
     custom unpinned HTTPS builds, a static tree generated by
     `clients/mobile/scripts/publish_ota_bundle.sh` hosted behind your reverse proxy at
     `<host>/ui-bundle/ui-bundle-manifest.json`), with atomic swap and instant
     rollback to the app-bundled UI.
5. **Native iOS background updates & push (opt-in):**
   - Enable `[ui.push].enabled = true` and add your relay base URL (default
     `https://push.impromptu.suo.is`, overridable in `Config/Local.xcconfig` or
     `IMP_PUSH_RELAY_URL`) to `[ui.push].allowed_relays` on the host.
   - Each `pairing_id` stores its own P-256 HPKE keypair, 128-bit `sender_tag`,
     `relay_token`, `revoke_secret`, and optional relay-sealed Live Activity
     token in the shared App Group Keychain (`group.is.suo.impromptu`,
     overridable via `IMP_APP_GROUP_IDENTIFIER`,
     `AfterFirstUnlockThisDeviceOnly`). **Disconnect & Revoke** cancels the
     pairing's background `URLSession`, wipes its App Group deltas, outbox,
     badge count, and Keychain keys, and calls
     `DELETE /api/push/subscriptions/{device_id}` plus `POST /v1/revoke`.
   - `clients/mobile/ios/scripts/archive_testflight.sh` and `bootstrap_testflight.sh`
     manage both `<bundle_id>.LiveActivity` and
     `<bundle_id>.NotificationService` child Bundle IDs and verify
     `UIBackgroundModes` (`remote-notification`, `fetch`, `processing`),
     `BGTaskSchedulerPermittedIdentifiers`, `IMPAppGroupIdentifier`, and
     `IMPPushRelayURL` parity in the archived `.xcarchive`.

## iOS TestFlight & Live UI Hot-Reload CI

- **UI-only pushes (`clients/web/**`, `packages/*/{ui,assets,plugin.toml}`):**
  `.github/workflows/ui-bundle.yml` builds the exact Impromptu Web UI,
  Ed25519-signs `ui-bundle-manifest.json` with `min_app_version` pinned to the
  latest native iOS release, verifies the pack fail-closed with
  `imp-mobile-demo`, and deploys it to single-origin HTTPS GitHub Pages
  (`https://www.danielsuo.com/impromptu/ui-bundle/ui-bundle-manifest.json`,
  using the GitHub Pages custom domain directly to avoid `danielsuo.github.io`'s
  cross-origin `301` redirect to `http://www.danielsuo.com` and GitHub Releases'
  cross-origin `302` redirects, both blocked by
  `SameOriginBundleRedirectGuard`). Installed TestFlight apps automatically
  check `ui-bundle-manifest.json` on cold launch, foreground resume, and active
  reconnect (30-second debounce, `ETag`/`If-None-Match` conditional `GET` so
  `304 Not Modified` checks download zero bytes, skipped while offline), plus
  on-demand via **Check for UI update** in Zone A Settings or the Demo menu.
  Verified updates (Ed25519 signature, `min_app_version`, bounded 6-way
  concurrent per-file SHA-256) stage atomically on disk and surface a
  non-blocking one-tap **Update** / **Reload** pill (and **Update UI** in Zone A
  Settings via `uiBundle.apply`) rather than silently swapping mid-session; once
  applied, the bundle persists locally with the 5-second boot-handshake rollback
  to the app-bundled UI and one-tap **Pin / Reset to Bundled UI**—no TestFlight
  rebuild required.
- **Native / Store / server pushes (`clients/mobile/ios/**`, `clients/mobile/rust/**`,
  `clients/mobile/src/**`, `store/**`, `state/store/src/**`,
  `clients/web/src/**`):**
  `.github/workflows/ios.yml` cross-compiles `libimpromptu_mobile.a`, embeds the
  fresh `ui-bundle/` + Sudoku `demo.sqlite`, archives, and uploads to
  TestFlight, while `.github/workflows/ui-bundle.yml` advances `min_app_version`
  and publishes the matching signed OTA bundle.
- **One-time GitHub repository setup for signed OTA publishing:**
  1. Settings -> Pages -> Build and deployment -> Source: **GitHub Actions**.
  2. Generate a 32-byte Ed25519 seed (`openssl rand -hex 32`), save the 64-hex
     seed as Actions secret `IMP_UI_BUNDLE_ED25519_PRIVATE_KEY`, and derive the
     64-hex verifying key via
     `IMP_UI_BUNDLE_ED25519_PRIVATE_KEY=<seed> imp-mobile-demo public-key`.
  3. Save the 64-hex verifying key as Actions variable
     `IMP_UI_BUNDLE_PUBLIC_KEY_HEX` (optional variables:
     `IMP_UI_BUNDLE_KEY_ID`, plus `IMP_UI_BUNDLE_MANIFEST_URL` for forks).
     Without the signing key pair, `ui-bundle.yml` still verifies every bundle
     but skips GitHub Pages publish, and iOS builds keep unattended public
     release-feed checks disabled fail-closed; configuring only one of the pair
     fails closed in both workflows.

`clients/mobile/dist/`, `clients/mobile/www/`, plus `bundle/` and `rust/target/` under `clients/mobile/`
are generated outputs listed in `.gitignore` and should not be committed.
