//! Embedded Impromptu mobile demo Store seeder, in-process `store` + `ui`
//! loopback runtime, C-FFI bridge, and fail-closed content-hashed UI hot-reload
//! bundle manager (`specs/mobile-native.md` §2.6).
//!
//! Lives outside the root Cargo workspace so `core/`, `imp/`, `plugins/`, and
//! `ui/` never import or depend on `mobile/`.

pub mod bundle;
pub mod ffi;
pub mod runtime;
pub mod seed;

pub use bundle::{
    derive_ed25519_public_key_hex, is_allowed_ui_bundle_path, parse_semver,
    sign_ui_bundle_manifest, verify_manifest_signature, verify_ui_bundle_dir, UiBundleActivation,
    UiBundleCache, UiBundleCacheState, UiBundleFileEntry, UiBundleManifest, UiBundlePluginEntry,
    UiBundleSource, UI_BUNDLE_BOOT_TIMEOUT_MS, UI_BUNDLE_MANIFEST_FILE, UI_BUNDLE_SCHEMA_VERSION,
};
pub use runtime::{
    first_party_embedded_plugin_assets, register_embedded_mobile_builtins, DemoSessionInfo,
    DemoStoreAction, DemoStoreManager, DemoStorePrepared, EmbeddedDemoConfig, EmbeddedDemoServer,
    DEMO_AUTH_COOKIE_NAME, DEMO_INSTANCE_NAME,
};
pub use seed::{
    build_strict_demo_schema_registry, seed_demo_store, verify_seeded_demo_store, DemoManifest,
    DemoSeedCounts, DEMO_BASE_EPOCH_MS, DEMO_HUMAN_HANDLE, DEMO_SEED_VERSION,
};
