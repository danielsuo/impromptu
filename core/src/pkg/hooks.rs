//! Pure zero-I/O fail-closed host hooks (`PolicyAndStoreSeeder`, `ConfigProvider`,
//! and `ExecPlugins` traits, `specs/packages.md` §§2.1, 2.7, 4.5.4, 5.2).

use super::error::{PkgError, PkgErrorCode};
use crate::plugin::PluginSpec;
use crate::{Context, RefFut};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Single verified `policy.overlay.json` entry submitted for deterministic recomposition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicyOverlayEntry {
    pub package_name: String,
    pub namespace: String,
    pub overlay_json: Value,
}

/// Request passed to [`PolicyAndStoreSeeder::apply_policy_overlays`] (`specs/packages.md` §4.5.4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicySeedRequest {
    /// True iff the operator holds authenticated `Owner` role.
    pub caller_is_owner: bool,
    /// Enabled packages' overlays sorted lexicographically by `namespace`.
    #[serde(default)]
    pub overlays: Vec<PolicyOverlayEntry>,
    /// Namespaces whose live historical nodes retain read-only/deprecated schema stubs.
    #[serde(default)]
    pub deprecated_namespaces: Vec<String>,
}

/// Request to seed an immutable `ac.protocol` snapshot from `[slots.protocol]` (`specs/packages.md` §5.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProtocolSeedRequest {
    pub package_name: String,
    pub namespace: String,
    pub package_version: String,
    pub protocol_version: u16,
    pub instructions_markdown: String,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extends_snapshot_id: Option<String>,
}

/// Request to CAS-seed a Tier-1 `imp.view@1` `view_class` node for a `[slots.ui]` block.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewClassSeedRequest {
    pub package_name: String,
    pub namespace: String,
    pub block_kind: String,
    pub view_spec: Value,
    pub tainted: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicySeedReport {
    pub policy_nodes_updated: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deprecated_schemas_retained: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_snapshot_id: Option<String>,
    pub view_classes_seeded: usize,
}

/// Fail-closed Store policy/protocol/view seeding hook implemented by `packages/store`
/// and wired into `imp/src/pkg/` (`specs/packages.md` §§2.7, 4.5.4, `FB-3`).
pub trait PolicyAndStoreSeeder: Send + Sync {
    fn apply_policy_overlays<'a>(
        &'a self,
        req: &'a PolicySeedRequest,
    ) -> RefFut<'a, Result<PolicySeedReport, PkgError>>;

    fn seed_protocol_snapshot<'a>(
        &'a self,
        req: &'a ProtocolSeedRequest,
    ) -> RefFut<'a, Result<String, PkgError>>;

    fn seed_view_class<'a>(
        &'a self,
        req: &'a ViewClassSeedRequest,
    ) -> RefFut<'a, Result<(), PkgError>>;

    fn archive_package_views<'a>(
        &'a self,
        package_name: &'a str,
        namespace: &'a str,
    ) -> RefFut<'a, Result<usize, PkgError>>;
}

/// Enforces fail-closed hook presence when an operation requires Store policy/protocol seeding.
pub fn require_policy_seeder(
    seeder: Option<&dyn PolicyAndStoreSeeder>,
) -> Result<&dyn PolicyAndStoreSeeder, PkgError> {
    seeder.ok_or_else(|| {
        PkgError::at(
            PkgErrorCode::OverlayDenied,
            "policy_overlay",
            "operation requires Store seeding but no PolicyAndStoreSeeder hook is wired",
        )
    })
}

/// Pure zero-I/O configuration lookup contract (`specs/packages.md` §§2.1, 2.8, 5.3).
pub trait ConfigProvider: Send + Sync {
    /// Returns a cloned JSON value at dotted config path `key`, if present.
    fn config_value(&self, key: &str) -> Option<Value>;

    /// Returns explicit enable/disable override for package `package`, if configured.
    fn package_enabled(&self, package: &str) -> Option<bool>;

    /// Returns explicit enable/disable override for `<package>/<slot>` or `<package>/<slot>/<id>`.
    fn slot_enabled(&self, package: &str, slot_addr: &str) -> Option<bool>;

    /// Returns configured default provider package name for `[packages.providers].<contract>`.
    fn provider_for(&self, contract: &str) -> Option<&str>;
}

/// Pure zero-I/O slot execution & hot-reload host contract (`specs/packages.md` §§2.1, 2.8, 5.5).
pub trait ExecPlugins: Send + Sync {
    /// Returns the mounted executable slot specs managed by this host.
    fn specs(&self) -> &[PluginSpec];

    /// Registers mounted plugin surfaces onto an execution [`Context`].
    fn register_onto(&self, ctx: &mut Context) -> Result<(), String>;

    /// Gracefully reloads a single executable slot (`SlotKind` isolation).
    fn reload_slot<'a>(&'a self, slot_name: &'a str) -> RefFut<'a, Result<(), String>>;

    /// Gracefully shuts down a single executable slot.
    fn shutdown_slot<'a>(&'a self, slot_name: &'a str) -> RefFut<'a, Result<(), String>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn require_policy_seeder_fails_closed_when_absent() {
        let err = require_policy_seeder(None).err().unwrap();
        assert_eq!(err.code, PkgErrorCode::OverlayDenied);
    }
}
