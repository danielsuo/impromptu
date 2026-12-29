//! Pure six-slot package manifest, bundle, dependency, UI/skill metadata, and fail-closed
//! host hook contracts (`specs/packages.md`, zero I/O, zero `state`/`protocol` imports).

pub mod bundle;
pub mod deps;
pub mod error;
pub mod hooks;
pub mod manifest;
pub mod runtime;
#[path = "skill.rs"]
mod skill_types;
#[path = "ui.rs"]
mod ui_types;

pub use bundle::{
    compute_package_sha256, is_lower_sha256_hex, sha256_hex_bytes, validate_archive_rel_path,
    validate_sealed_bundle_v2, BundleFileEntry, BundleKind, SealedBundleV2,
    BUNDLE_MANIFEST_FILE, MAX_BUNDLE_ENTRIES, MAX_BUNDLE_FILE_BYTES,
    MAX_BUNDLE_TOTAL_BYTES, PACKAGE_SHA256_DOMAIN,
};
pub use deps::{
    check_uninstall_allowed, validate_dependency_graph, validate_emit_allow_scope,
    validate_namespace_underscore_prefix_free, validate_package_name, validate_package_namespace,
    validate_provides_backing, validate_table_scope, CapabilityRef, CapabilityRefKind,
    PackageDepNode, PackageProvides, PackageRequires, ProvidesBackingContext, RequirementSpec,
    MAX_PROVIDES_PER_PACKAGE, MAX_REQUIRES_PER_PACKAGE, RESERVED_NAMESPACE_ONLY,
    RESERVED_PACKAGE_NAMES, RING1A_ONLY_NAMESPACES, RING1A_ONLY_PACKAGE_NAMES,
};
pub use error::{PkgError, PkgErrorCode};
pub use hooks::{
    require_policy_seeder, ConfigProvider, ExecPlugins, PolicyAndStoreSeeder, PolicyOverlayEntry,
    PolicySeedReport, PolicySeedRequest, ProtocolSeedRequest, ViewClassSeedRequest,
};
pub use manifest::{
    parse_package_manifest_str, parse_strict_semver, validate_package_manifest,
    validate_slot_submanifest, AgentSlot, AgentSlotRole, PackageManifest, PackageSlots,
    ProtocolSlot, SkillSlot, SlotKind, StateSlot, ToolSlot, MAX_PACKAGE_MANIFEST_BYTES,
    MAX_PROTOCOL_INSTRUCTIONS_BYTES, MAX_SLOTS_PER_KIND, PACKAGE_MANIFEST_FILE,
    PACKAGE_SCHEMA_VERSION,
};
pub use runtime::{
    ConfigFormat, ConfigProviderExt, ConfigSnapshot, ExecPluginsConfig, MountedSlotSpec,
    PackageToggleConfig, PackagesConfig, RuntimeConfigProvider, RuntimeExecPlugins, RuntimePaths,
    SlotLifecycleState, SlotRuntimeStatus, SpawnLineage, DEFAULT_RELOAD_TIMEOUT_MS,
    PACKAGES_PROVIDERS_KEY,
};
pub use skill_types::{SkillMeta, NO_USER_SKILLS_ENV, SKILLS_ISOLATED_ENV};
pub use ui_types::{
    has_proto_key, is_declarative_paradigm, is_forbidden_sandboxed_capability, is_proto_segment,
    is_valid_block_kind, is_valid_block_rel_path, is_valid_capability_scope, is_wildcard_scope,
    plugin_block_prefix, require_ui_manifest_validator, requires_cold_online_only,
    validate_frame_entry_path, validate_ui_specs, validate_ui_write_scope, BrowserTrust,
    TrustRing, UiBlockCapabilities, UiBlockCardinality, UiBlockMethodSpec, UiBlockSpec,
    UiDisplayMode, UiManifestValidator, UiOfflineMode, UiPageLayout, UiPageMode, UiPageNav,
    UiPageSpec, UiRepresentationOffer, UiSizeSlot, UiSlot, MAX_BLOCKS_PER_PLUGIN,
    MAX_BLOCK_PATH_LEN, MAX_CAPABILITY_SCOPE_LEN, MAX_PAGES_PER_PLUGIN, MAX_PARAMS_PER_PAGE,
    PARADIGM_A2UI_V1, PARADIGM_DOC_V1, PARADIGM_FRAME_V1, PARADIGM_MARKDOWN_V1, PARADIGM_MCP_APP,
    PARADIGM_MODULE_V1, PARADIGM_VIEW_V1, PROTO_POLLUTION_KEYS, RESERVED_PARAM_KEYS,
    SHELL_RESERVED_PAGE_IDS, SHELL_RESERVED_SLASH_TRIGGERS,
};

