//! Fail-closed content-hashed UI hot-reload bundle verifier, Three-Tier
//! mobile UI fallback resolver (`imp.view@1` / `ac.move`), C-FFI bridge, and
//! opt-in (`demo` feature) embedded SQLite Demo Store seeder & loopback runtime
//! (`specs/mobile-native.md` §2.6, `specs/packages.md` §4.4 & `FB-8`).
//!
//! Lives outside the root Cargo workspace so `core/`, `imp/`, `plugins/`, and
//! `clients/web/` never import or depend on `clients/mobile/`.

pub mod bundle;
pub mod fallback;
pub mod ffi;
#[cfg(feature = "demo")]
pub mod runtime;
#[cfg(feature = "demo")]
pub mod seed;

pub use bundle::{
    derive_ed25519_public_key_hex, is_allowed_ui_bundle_path, parse_semver,
    sign_ui_bundle_manifest, verify_manifest_signature, verify_ui_bundle_dir, UiBundleActivation,
    UiBundleCache, UiBundleCacheState, UiBundleFileEntry, UiBundleManifest, UiBundlePluginEntry,
    UiBundleSource, UI_BUNDLE_BOOT_TIMEOUT_MS, UI_BUNDLE_MANIFEST_FILE, UI_BUNDLE_SCHEMA_VERSION,
};
pub use fallback::{
    build_ac_move_timeline_entries, parse_policy_graph_schema_json, parse_protocol_ref,
    resolve_mobile_block_render, validate_mobile_ui_slot, AcMoveTimelineEntry, FallbackBanner,
    FallbackBannerCode, MobileRenderPlan, MobileRenderRequest, MobileRenderSurface,
    ParsedProtocolRef, PolicyGraphSchemaSummary,
};
#[cfg(feature = "demo")]
pub use runtime::{
    first_party_embedded_plugin_assets, register_embedded_mobile_builtins, DemoSessionInfo,
    DemoStoreAction, DemoStoreManager, DemoStorePrepared, EmbeddedDemoConfig, EmbeddedDemoServer,
    DEMO_AUTH_COOKIE_NAME, DEMO_INSTANCE_NAME,
};
#[cfg(feature = "demo")]
pub use seed::{
    build_strict_demo_schema_registry, seed_demo_store, verify_seeded_demo_store, DemoManifest,
    DemoSeedCounts, DEMO_BASE_EPOCH_MS, DEMO_HUMAN_HANDLE, DEMO_SEED_VERSION,
};
