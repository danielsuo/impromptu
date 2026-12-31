# Impromptu Clients

Human-facing Impromptu clients consolidated under `clients/`.

| Directory | Purpose |
| --- | --- |
| `clients/web/` | Browser Workbench/PWA, zero-dependency ES2022 Light-DOM design system (`theme/`, `core/`, `components/`, `shell/`, `gallery/`), `impromptu_ui` Rust host, `impromptu_ui_assets` (`embedded_assets/`), `impromptu_ui_manifest` (`manifest/`), UI skills (`skills/`), and frontend build scripts (`scripts/`). See `clients/web/README.md`. |
| `clients/mobile/` | Native iOS (`ios/`) companion, Zone-A web shell (`src/`), standalone `impromptu_mobile` Rust FFI & bundle verifier (`rust/`), standalone stateless E2EE `impromptu_push_relay` (`push-relay/`), and bundle/theme/release scripts (`scripts/`). Android is served by the canonical installable PWA in `clients/web/` (100% Web/PWA feature parity, zero WebView skew; TWA Play Store wrapper optional future path). See `clients/mobile/README.md`. |

## Common commands

```sh
# Rebuild and verify the web frontend dist/ and asset manifest
./clients/web/scripts/build_frontend.sh
./clients/web/scripts/build_frontend.sh --check

# Run deterministic UI invariant checks
node --experimental-strip-types --no-warnings clients/web/tests/invariants.test.ts

# Check the standalone mobile Rust workspaces
cargo clippy --manifest-path clients/mobile/rust/Cargo.toml --all-targets -- -D warnings
cargo clippy --manifest-path clients/mobile/push-relay/Cargo.toml --all-targets -- -D warnings
```
