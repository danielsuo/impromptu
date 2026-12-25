# Impromptu Mobile Companion (Zone A)

Zero-npm OSS workspace for the trusted bundled Zone A companion shell described
in `specs/mobile-native.md` and `specs/offline.md`. It lives outside the Cargo
workspace and compiles strictly against `@imp/theme`, `@imp/core`, and
`@imp/components` with zero `package.json`, lockfiles, or `node_modules`.
`core/`, `imp/`, `plugins/`, and `ui/` must never import from `mobile/`.

## Layout

- `mobile/tsconfig.json` — strict ES2022 config extending `tsconfig.base.json`.
- `mobile/src/discovery.ts` — URL normalization, host/TLS/Tailscale
  classification, `/.well-known/impromptu` -> `/api/hello` -> `/readyz`
  discovery, and `[1, 1]` protocol-skew checks.
- `mobile/src/pairing.ts` — dual-format `impromptu://pair?v=1&...` and unified
  `https://.../pair#code=...` validation, 8-character Crockford Base32 code
  normalization, mandatory origin-confirmation model, and typed pairing error
  mapping.
- `mobile/src/registry.ts` — Tier 2 v1 `InstanceRegistry` keyed by client UUIDv4
  `pairing_id` (no Tier 1 secrets) and missing-credential reconciliation.
- `mobile/src/host_bridge.ts` — frozen `impZoneA` JSON bridge (`<= 64 KiB`,
  depth `<= 16`, rejecting `__proto__`/`constructor`/`prototype` and Tier 1
  token keys) plus the web/headless fallback adapter.
- `mobile/src/ui_bundle.ts` — fail-closed `ui-bundle-manifest.json` contract,
  Apple Guideline 2.5.2 interpreted-asset allowlist, per-file SHA-256 + optional
  Ed25519 signature verifier, and state-preserving hot-reload helper.
- `mobile/src/controller.ts` — headless Zone A state machine (cold-boot routing,
  fail-closed identity guard, single-attempt loop-free offline fallback,
  offline-safe Disconnect & Revoke, native Demo Mode handoff, and live UI bundle
  controls).
- `mobile/src/app.ts`, `mobile/src/main.ts`, `mobile/src/zone_a.css` — Light-DOM
  companion shell UI using `@imp/components`, semantic `--imp-*` tokens,
  `env(safe-area-inset-*)`, and `>= 44px` touch targets (zero bespoke demo UI).
- `mobile/rust/` — standalone Cargo crate (`impromptu_mobile`, staticlib + CLI
  `imp-mobile-demo`) embedding canonical `impromptu_store` + `impromptu_ui` with
  in-process plugins, the compact Sudoku `demo.sqlite` seeder, writable
  `Application Support/demo/store.db` lifecycle + one-tap reset, C-FFI bridge
  (`include/impromptu_mobile.h`), and fail-closed `ui-bundle-manifest.json`
  verifier/signer.
- `mobile/scripts/build.sh` — compiles `mobile/src/` into gitignored
  `mobile/dist/`.
- `mobile/scripts/sync_web.sh` — deterministically stages gitignored
  `mobile/www/` for `capacitor://localhost` (`index.html`, `zone-a/*`,
  SHA-256-verified `assets/<sha16>/ui/*`, built-in plugin `dist/` bundles,
  `sync_manifest.json`, and `ui/dist/shell.html`).
- `mobile/scripts/sync_bundle.sh` — single deterministic sync command packing
  the full Impromptu Web UI (`ui/` + `plugins/*/ui/{*.css,layouts/*.json,dist/*}`)
  with `ui-bundle-manifest.json`, syncing `mobile/www/`, and generating +
  verifying the canonical Sudoku `demo.sqlite` into gitignored `bundle/` under
  `mobile/` (optional in-place Ed25519 signing using
  `IMP_UI_BUNDLE_ED25519_PRIVATE_KEY` and fail-closed verifying-key parity via
  `--expected-public-key-hex`).
- `mobile/scripts/publish_ota_bundle.sh` — builds, optionally Ed25519-signs,
  and fail-closed verifies (`imp-mobile-demo verify-bundle` + Guideline 2.5.2
  allowlist + zero symlinks + `demo.sqlite` parity) a single-origin GitHub Pages
  OTA tree at `<site>/ui-bundle/{ui-bundle-manifest.json,ui/**,plugins/**}`
  (keeping `demo.sqlite` out of the public OTA payload).
- `mobile/scripts/release_meta.py` — stdlib helper for lockstep `X.Y.Z` version
  checks/stamping (`Cargo.toml`, `mobile/rust/Cargo.toml`,
  `mobile/ios/Config/Signing.xcconfig`, `mobile/src/discovery.ts`,
  `mobile/ios/Sources/ImpromptuIOSCore/Constants.swift`, and
  `mobile/android/gradle.properties` [planned]), dual-track iOS change
  classification (`ui-only` live OTA publish vs `native-ios` TestFlight archive
  + OTA publish), and compatible `ota_min_app_version` derivation.
- `mobile/scripts/build_android.sh` — validates Zone A web sync and runs
  Android Gradle `test assembleRelease bundleRelease` (skipping Gradle cleanly
  until `mobile/android/gradlew` lands [planned]).
- `mobile/tests/` — deterministic unit tests, toolchain/release checks, and
  headless mobile viewport checks.
- Native iOS host (`mobile/ios/`) consumes `mobile/www/`, `impZoneA`,
  `UIBundleManager` (atomic `Application Support/ui-bundles/` hot-reload with 5s
  boot handshake + instant rollback), and `EmbeddedDemoServer` (serving the full
  Impromptu Web UI against the seeded `demo.sqlite` over isolated loopback;
  requires Xcode 27+ / iOS 27+ SDK for builds and TestFlight archives; minimum
  deployment target iOS 17.5).

## Build, Stage & Test

```sh
./mobile/scripts/build.sh
./mobile/scripts/build.sh --check
./mobile/scripts/sync_web.sh
./mobile/scripts/sync_web.sh --check
./mobile/scripts/sync_bundle.sh
./mobile/scripts/sync_bundle.sh --check
cargo test --manifest-path mobile/rust/Cargo.toml
node --experimental-strip-types --no-warnings mobile/tests/zone_a.test.ts
./mobile/tests/ios_toolchain_test.sh
./mobile/tests/mobile_release_test.sh
./mobile/tests/ota_bundle_publish_test.sh
```

## Pairing iOS With a Local OSS Host

1. **Expose the host securely:**
   - **Tailscale HTTPS (recommended):** run `imp setup tailscale` (or configure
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
2. **Pair from the web UI:** open **Settings -> Paired Devices** on the host to
   mint a 5-minute QR code (`impromptu://pair?v=1&url=...&code=...&iid=...`) or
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
3. **Sessions, SSE & background resume:** after `POST /api/auth/pair/exchange`,
   native iOS stores the rotating device tokens in Keychain (never in WebView
   storage) and exchanges the access token at `POST /api/auth/session` for an
   `HttpOnly; SameSite=Lax` `imp_ui_session` cookie (`; Secure` on HTTPS,
   `100.64.0.0/10`, `*.ts.net`, and dotted public hosts; omitted only on
   loopback, RFC 1918 / link-local / IPv6 ULA, `*.local`, `*.localhost`, and
   unqualified single-label LAN hosts such as `http://macbook:7700`). Because
   browser `EventSource` cannot send custom `Authorization` headers, Zone B
   authenticates live SSE (`/api/events` and `/api/agents/events`) with that
   cookie, resumes `/api/events` with `since_seq` / `Last-Event-ID` (and
   `/api/agents/sessions/{id}/events` with `after_seq`) after iOS foreground
   refresh, and closes live SSE streams immediately when the device is revoked
   in **Settings -> Paired Devices** (or via **Disconnect & Revoke** in iOS).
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
     `mobile/scripts/publish_ota_bundle.sh` hosted behind your reverse proxy at
     `<host>/ui-bundle/ui-bundle-manifest.json`), with atomic swap and instant
     rollback to the app-bundled UI.

## iOS TestFlight & Live UI Hot-Reload CI

- **UI-only pushes (`ui/**`, `plugins/*/{ui,assets,plugin.toml}`):**
  `.github/workflows/ui-bundle.yml` builds the exact Impromptu Web UI,
  Ed25519-signs `ui-bundle-manifest.json` with `min_app_version` pinned to the
  latest native iOS release, verifies the pack fail-closed with
  `imp-mobile-demo`, and deploys it to single-origin HTTPS GitHub Pages
  (`https://www.danielsuo.com/impromptu/ui-bundle/ui-bundle-manifest.json`,
  using the GitHub Pages custom domain directly to avoid `danielsuo.github.io`'s
  cross-origin `301` redirect to `http://www.danielsuo.com` and GitHub Releases'
  cross-origin `302` redirects, both blocked by
  `SameOriginBundleRedirectGuard`). Installed TestFlight apps automatically
  verify and hot-reload on launch / foreground (5-minute cooldown) with instant
  rollback to the app-bundled UI and one-tap **Pin / Reset to Bundled UI**—no
  TestFlight rebuild required.
- **Native / Store / server pushes (`mobile/ios/**`, `mobile/rust/**`,
  `mobile/src/**`, `store/**`, `plugins/store/src/**`, `ui/src/**`):**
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

`mobile/dist/`, `mobile/www/`, plus `bundle/` and `rust/target/` under `mobile/`
are generated outputs listed in `.gitignore` and should not be committed.
