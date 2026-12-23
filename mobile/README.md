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
- `mobile/src/pairing.ts` — `impromptu://pair?v=1&...` validation, 8-character
  Crockford Base32 code normalization, mandatory origin-confirmation model, and
  typed pairing error mapping.
- `mobile/src/registry.ts` — Tier 2 v1 `InstanceRegistry` keyed by client UUIDv4
  `pairing_id` (no Tier 1 secrets) and missing-credential reconciliation.
- `mobile/src/host_bridge.ts` — frozen `impZoneA` JSON bridge (`<= 64 KiB`,
  depth `<= 16`, rejecting `__proto__`/`constructor`/`prototype` and Tier 1
  token keys) plus the web/headless fallback adapter.
- `mobile/src/demo.ts` — ephemeral offline `Try Demo` workspace backed by
  `createMemoryTransport` with zero Tier 1/2/3 writes.
- `mobile/src/controller.ts` — headless Zone A state machine (cold-boot routing,
  fail-closed identity guard, single-attempt loop-free offline fallback, and
  offline-safe Disconnect & Revoke).
- `mobile/src/app.ts`, `mobile/src/main.ts`, `mobile/src/zone_a.css` — Light-DOM
  shell UI using `@imp/components`, semantic `--imp-*` tokens,
  `env(safe-area-inset-*)`, and `>= 44px` touch targets.
- `mobile/scripts/build.sh` — compiles `mobile/src/` into gitignored
  `mobile/dist/`.
- `mobile/scripts/sync_web.sh` — deterministically stages gitignored
  `mobile/www/` for `capacitor://localhost` (`index.html`, `zone-a/*`,
  SHA-256-verified `assets/<sha16>/ui/*`, built-in plugin `dist/` bundles,
  `sync_manifest.json`, and `ui/dist/shell.html` when present [planned: M1.6]).
- `mobile/scripts/release_meta.py` — stdlib helper for lockstep `X.Y.Z` version
  checks/stamping (`Cargo.toml`, `mobile/ios/Config/Signing.xcconfig`, and
  `mobile/android/gradle.properties` [planned]) and substantive iOS/Android git
  diff classification (ignoring lockstep version-only edits).
- `mobile/scripts/build_android.sh` — validates Zone A web sync and runs
  Android Gradle `test assembleRelease bundleRelease` (skipping Gradle cleanly
  until `mobile/android/gradlew` lands [planned]).
- `mobile/tests/` — deterministic unit tests, toolchain/release checks, and
  headless mobile viewport checks.
- Native iOS host (`mobile/ios/`) consumes `mobile/www/` and `impZoneA`
  (requires Xcode 27+ / iOS 27+ SDK for builds and TestFlight archives; minimum
  deployment target iOS 17.5).

## Build, Stage & Test

```sh
./mobile/scripts/build.sh
./mobile/scripts/build.sh --check
./mobile/scripts/sync_web.sh
./mobile/scripts/sync_web.sh --check
node --experimental-strip-types --no-warnings mobile/tests/zone_a.test.ts
./mobile/tests/ios_toolchain_test.sh
./mobile/tests/mobile_release_test.sh
```

Both `mobile/dist/` and `mobile/www/` are generated outputs listed in
`.gitignore` and should not be committed.
