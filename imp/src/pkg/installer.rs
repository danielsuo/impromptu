//! Atomic 7-step install/upgrade & 5-step uninstall state machines, per-slot toggles,
//! and package listing (`specs/packages.md` §§5.1–5.4, `T-PKG-05`–`T-PKG-11`).

use super::archive::{copy_dir_strict_no_symlinks, extract_package_archive};
use super::lockfile::{
    emit_mvp_plugins_json, read_deprecated_schemas, read_lockfile, read_packages_config,
    remove_package_config, set_builtin_plugin_enabled,
    set_package_or_slot_enabled, upsert_package_config,
    write_deprecated_schemas_atomic, write_lockfile_atomic, DeprecatedSchemasDoc, LockedPackage,
    PackagesConfigSection, PackagesLockFile,
};
use super::resolver::{
    builtin_core_provides, find_reverse_dependents_for_uninstall, load_dep_nodes,
    resolve_candidate_dependencies,
};
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm"))]
use super::verify::ImpUiManifestValidator;
use super::verify::{
    check_regular_pkg_file, collect_known_namespaces, read_slot_submanifest_raw,
    validate_package_dir, verify_sealed_package_dir, ValidateOpts, ValidatedPackage,
};
use super::{current_host_target, now_epoch_ms, PkgLockGuard, PkgPaths};
use crate::builtins::OSS_BUILTIN_PLUGIN_NAMES;
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm"))]
use crate::store_seed::{build_oss_policy_bundle, normalized_tags};
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm"))]
use impromptu_core::pkg::{
    is_lower_sha256_hex, is_valid_block_kind, sha256_hex_bytes, validate_package_name,
    validate_package_namespace, PolicySeedReport, MAX_PROTOCOL_INSTRUCTIONS_BYTES,
};
use impromptu_core::pkg::{
    parse_package_manifest_str, require_policy_seeder, PackageManifest, PkgError, PkgErrorCode,
    PolicyAndStoreSeeder, PolicyOverlayEntry, PolicySeedRequest, ProtocolSeedRequest, TrustRing,
    UiManifestValidator, ViewClassSeedRequest, BUNDLE_MANIFEST_FILE, PACKAGE_MANIFEST_FILE,
};
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm"))]
use impromptu_core::RefFut;
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm"))]
use impromptu_store::policy::{
    apply_bundle_overlay_strict, apply_overlay_json_strict, parse_policy_overlay_value,
    recompose_and_commit_policy_cas, store_has_live_namespace_data, PolicyDocBundle,
    PolicyGraphSchemaDoc, POLICY_GRAPH_SCHEMA,
};
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm"))]
use impromptu_store::{
    is_human_principal, Caller, CommitOp, Precondition, Store, OMITTED_ACTOR,
};
use serde::Serialize;
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm"))]
use serde_json::json;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{IsTerminal, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm"))]
const PROTOCOL_SNAPSHOT_TAG: &str = "ac.protocol";
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm"))]
const PROTOCOL_SNAPSHOT_ID_PREFIX: &str = "ac_proto:sha256:";
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm"))]
const VIEW_CLASS_TAG: &str = "view_class";
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm"))]
const VIEW_CLASS_PKG_ID_PREFIX: &str = "view_class:pkg:";
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm"))]
const VIEW_ARCHIVED_TAG: &str = "archived";
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm"))]
const VIEW_LIFECYCLE_ACTIVE: &str = "active";
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm"))]
const VIEW_LIFECYCLE_DEPRECATED: &str = "deprecated";
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm"))]
const VIEW_ARCHIVE_PAGE_SIZE: usize = 500;

static NONCE_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_nonce() -> u64 {
    NONCE_SEQ.fetch_add(1, Ordering::Relaxed)
}

#[derive(Debug, Clone, Default)]
pub struct InstallOpts {
    pub source: String,
    pub yes: bool,
    pub local: bool,
    pub link: bool,
    pub sha256_pin: Option<String>,
    pub with_providers: Vec<String>,
    pub no_deps: bool,
    pub slots_filter: Vec<String>,
    pub replace_builtin: bool,
    pub caller_is_owner: bool,
    pub dry_run: bool,
    pub force: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct InstallReport {
    pub name: String,
    pub version: String,
    pub namespace: String,
    pub ring: TrustRing,
    pub package_sha256: String,
    pub installed_dir: PathBuf,
    pub enabled: bool,
    pub upgraded: bool,
    pub already_installed: bool,
    pub dry_run: bool,
    pub resolved_requires: BTreeMap<String, String>,
    pub protocol_snapshot_id: Option<String>,
    pub has_policy_overlay: bool,
    pub view_classes_seeded: usize,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct UninstallOpts {
    pub name: String,
    pub yes: bool,
    pub cascade: bool,
    pub force: bool,
    pub keep_policy_readonly: bool,
    pub if_present: bool,
    pub caller_is_owner: bool,
    pub dry_run: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct UninstallReport {
    pub name: String,
    pub already_absent: bool,
    pub dry_run: bool,
    pub removed_packages: Vec<String>,
    pub deprecated_schemas_retained: Vec<String>,
    pub retained_protocol_snapshots: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ToggleOpts {
    pub cascade: bool,
    pub force: bool,
    pub dry_run: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ToggleReport {
    pub target: String,
    pub enabled: bool,
    pub dry_run: bool,
    pub affected: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PackageListEntry {
    pub name: String,
    pub version: String,
    pub namespace: String,
    pub ring: TrustRing,
    pub enabled: bool,
    pub builtin: bool,
    pub package_sha256: String,
    pub provides: Vec<String>,
    pub resolved_requires: BTreeMap<String, String>,
    pub slots: BTreeMap<String, bool>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PackageListReport {
    pub packages: Vec<PackageListEntry>,
    pub providers: BTreeMap<String, String>,
}

/// Concrete [`PolicyAndStoreSeeder`] wired directly onto `impromptu_store::policy`'s
/// [`apply_bundle_overlay_strict`] and [`recompose_and_commit_policy_cas`]
/// (`specs/packages.md` §§4.5.4, 5.2, `FB-3`).
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm"))]
#[derive(Clone)]
pub struct StorePolicyAndStoreSeeder {
    store: Store,
    caller: Caller,
    base_policy: PolicyDocBundle,
    deprecated_schemas_path: Option<PathBuf>,
}

#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm"))]
impl StorePolicyAndStoreSeeder {
    /// Creates a seeder using the canonical OSS baseline [`PolicyDocBundle`].
    pub fn new(store: Store, caller: Caller) -> Self {
        Self {
            store,
            caller,
            base_policy: build_oss_policy_bundle(),
            deprecated_schemas_path: None,
        }
    }

    /// Creates a seeder bound to `paths.deprecated_schemas_path` so recomposition reads and
    /// persists `packages/.generated/deprecated_schemas.json` in lockstep with `Store`.
    pub fn for_paths(store: Store, caller: Caller, paths: &PkgPaths) -> Self {
        Self::new(store, caller).with_deprecated_schemas_path(paths.deprecated_schemas_path.clone())
    }

    /// Overrides the baseline [`PolicyDocBundle`] folded before package overlays.
    pub fn with_base_policy(mut self, base_policy: PolicyDocBundle) -> Self {
        self.base_policy = base_policy;
        self
    }

    /// Binds the host-owned `deprecated_schemas.json` path read and written on CAS recomposition.
    pub fn with_deprecated_schemas_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.deprecated_schemas_path = Some(path.into());
        self
    }

    /// Strictly validates a single package overlay against `self.base_policy` without writing.
    pub fn validate_overlay(&self, namespace: &str, overlay_json: &Value) -> Result<(), PkgError> {
        let parsed = parse_policy_overlay_value(overlay_json)?;
        let mut staged = self.base_policy.clone();
        apply_bundle_overlay_strict(&mut staged, namespace, &parsed)
    }

    fn apply_policy_overlays_sync(&self, req: &PolicySeedRequest) -> Result<PolicySeedReport, PkgError> {
        if !req.caller_is_owner || !is_human_principal(&self.caller.principal) {
            return Err(PkgError::at(
                PkgErrorCode::OverlayDenied,
                "caller",
                "policy:* overlay recomposition requires authenticated human Owner",
            ));
        }

        let mut file_deprecated = match self.deprecated_schemas_path.as_deref() {
            Some(path) => read_deprecated_schemas(path)?,
            None => DeprecatedSchemasDoc::default(),
        };

        let active_ns: BTreeSet<&str> =
            req.overlays.iter().map(|o| o.namespace.as_str()).collect();
        let candidates: BTreeSet<&str> = req
            .deprecated_namespaces
            .iter()
            .map(String::as_str)
            .filter(|ns| !active_ns.contains(ns) && !file_deprecated.namespaces.contains_key(*ns))
            .collect();

        let mut uninstalling_ns: Option<&str> = None;
        if !candidates.is_empty() {
            let gs_node = self.store.node_get(POLICY_GRAPH_SCHEMA).map_err(|e| {
                PkgError::at(
                    PkgErrorCode::OverlayDenied,
                    POLICY_GRAPH_SCHEMA,
                    format!("failed to read {POLICY_GRAPH_SCHEMA}: {e}"),
                )
            })?;
            let current_gs = match gs_node.filter(|n| !n.deleted) {
                Some(node) => serde_json::from_value::<PolicyGraphSchemaDoc>(node.body).map_err(|e| {
                    PkgError::at(
                        PkgErrorCode::OverlayDenied,
                        POLICY_GRAPH_SCHEMA,
                        format!("invalid {POLICY_GRAPH_SCHEMA}: {e}"),
                    )
                })?,
                None => self.base_policy.graph_schema.clone(),
            };
            let store_deprecated = DeprecatedSchemasDoc::extract_from_graph_schema(&current_gs);
            let newly_uninstalling: Vec<&str> = candidates
                .into_iter()
                .filter(|ns| !store_deprecated.namespaces.contains_key(*ns))
                .collect();

            // `recompose_and_commit_policy_cas` accepts a single `uninstalling_ns`; on `--cascade`
            // uninstall of multiple overlay-bearing packages, fold all prior newly-uninstalling
            // namespaces into `file_deprecated` so the entire recomposition lands in one CAS commit.
            if let Some((&last, earlier)) = newly_uninstalling.split_last() {
                if !earlier.is_empty() {
                    let enforce = current_gs.enforce_registered_schemas;
                    let gs_bundle = PolicyDocBundle { graph_schema: current_gs, ..Default::default() };
                    for &ns in earlier {
                        validate_package_namespace(ns, false, false, &[])?;
                        if enforce && store_has_live_namespace_data(&self.store, ns)? {
                            file_deprecated.deprecate_namespace(ns, &gs_bundle);
                        }
                    }
                }
                uninstalling_ns = Some(last);
            }
        }

        let (_recomposed, merged_deprecated, changed) = recompose_and_commit_policy_cas(
            &self.store,
            &self.caller,
            req.caller_is_owner,
            &self.base_policy,
            &req.overlays,
            &file_deprecated,
            uninstalling_ns,
        )?;

        if let Some(path) = self.deprecated_schemas_path.as_deref() {
            if !merged_deprecated.namespaces.is_empty() || path.exists() {
                write_deprecated_schemas_atomic(path, &merged_deprecated)?;
            }
        }

        Ok(PolicySeedReport {
            policy_nodes_updated: changed,
            deprecated_schemas_retained: merged_deprecated.namespaces.keys().cloned().collect(),
            protocol_snapshot_id: None,
            view_classes_seeded: 0,
        })
    }

    fn seed_protocol_snapshot_sync(&self, req: &ProtocolSeedRequest) -> Result<String, PkgError> {
        validate_package_name(&req.package_name, false, true)?;
        validate_package_namespace(&req.namespace, false, true, &[])?;
        if req.instructions_markdown.len() > MAX_PROTOCOL_INSTRUCTIONS_BYTES {
            return Err(PkgError::at(
                PkgErrorCode::SchemaInvalid,
                "slots.protocol.instructions",
                format!(
                    "PROTOCOL.md ({} B) exceeds MAX_PROTOCOL_INSTRUCTIONS_BYTES ({MAX_PROTOCOL_INSTRUCTIONS_BYTES})",
                    req.instructions_markdown.len()
                ),
            ));
        }
        let actual_sha = sha256_hex_bytes(req.instructions_markdown.as_bytes());
        if !is_lower_sha256_hex(&req.sha256) || actual_sha != req.sha256 {
            return Err(PkgError::at(
                PkgErrorCode::DigestMismatch,
                "slots.protocol.instructions",
                format!(
                    "protocol snapshot sha256 '{}' does not match instructions digest '{actual_sha}'",
                    req.sha256
                ),
            ));
        }

        let node_id = format!("{PROTOCOL_SNAPSHOT_ID_PREFIX}{}", req.sha256);
        let existing = self.store.node_get(&node_id).map_err(|e| {
            PkgError::at(PkgErrorCode::SchemaInvalid, node_id.clone(), format!("node_get failed: {e}"))
        })?;
        if let Some(ref node) = existing {
            if node.deleted {
                return Err(PkgError::at(
                    PkgErrorCode::SchemaInvalid,
                    node_id,
                    "cannot resurrect deleted ac.protocol snapshot tombstone",
                ));
            }
            let is_proto = node.tags.iter().any(|t| t == PROTOCOL_SNAPSHOT_TAG)
                && node.body.get("sha256").and_then(Value::as_str) == Some(req.sha256.as_str())
                && node.body.get("pinned_instructions").and_then(Value::as_str)
                    == Some(req.instructions_markdown.as_str());
            if !is_proto {
                return Err(PkgError::at(
                    PkgErrorCode::DigestMismatch,
                    node_id,
                    "existing node at protocol snapshot id does not match ac.protocol digest and instructions",
                ));
            }
            return Ok(node_id);
        }

        let mut body = json!({
            "schema_version": 1,
            "id": node_id,
            "package": req.package_name,
            "namespace": req.namespace,
            "package_version": req.package_version,
            "version": req.protocol_version,
            "sha256": req.sha256,
            "pinned_instructions": req.instructions_markdown,
        });
        if let (Some(obj), Some(ext)) = (body.as_object_mut(), req.extends_snapshot_id.as_deref()) {
            obj.insert("extends".to_string(), Value::String(ext.to_string()));
        }

        // Use `pkg:`/`ns:` tags (never `<ns>:`/`<ns>.*`) so retained snapshots do not
        // falsely count as live namespace user data in `store_has_live_namespace_data`.
        let tags = vec![
            PROTOCOL_SNAPSHOT_TAG.to_string(),
            format!("pkg:{}", req.package_name),
            format!("ns:{}", req.namespace),
        ];
        self.store
            .commit_as(
                &self.caller,
                &[Precondition::NodeVersion { id: node_id.clone(), expected: 0 }],
                &[CommitOp::PutNode {
                    id: Some(node_id.clone()),
                    tags,
                    owner: OMITTED_ACTOR.to_string(),
                    body,
                }],
            )
            .map_err(|e| {
                PkgError::at(
                    PkgErrorCode::SchemaInvalid,
                    node_id.clone(),
                    format!("failed to seed ac.protocol snapshot: {e}"),
                )
            })?;
        Ok(node_id)
    }

    fn seed_view_class_sync(&self, req: &ViewClassSeedRequest) -> Result<(), PkgError> {
        validate_package_name(&req.package_name, false, true)?;
        validate_package_namespace(&req.namespace, false, true, &[])?;
        let kind_prefix = format!("{}.", req.namespace);
        if !is_valid_block_kind(&req.block_kind) || !req.block_kind.starts_with(&kind_prefix) {
            return Err(PkgError::at(
                PkgErrorCode::ScopeEscape,
                "view_class.block_kind",
                format!(
                    "view_class block_kind '{}' must be a valid kind under '{kind_prefix}'",
                    req.block_kind
                ),
            ));
        }
        ImpUiManifestValidator.validate_view_spec(&req.view_spec)?;

        let node_id = format!("{VIEW_CLASS_PKG_ID_PREFIX}{}", req.block_kind);
        let tags = vec![
            VIEW_CLASS_TAG.to_string(),
            format!("pkg:{}", req.package_name),
            format!("ns:{}", req.namespace),
        ];
        let tainted =
            req.tainted || req.view_spec.get("tainted").and_then(Value::as_bool) == Some(true);
        let body = json!({
            "id": node_id,
            "package": req.package_name,
            "namespace": req.namespace,
            "block_kind": req.block_kind,
            "lifecycle": VIEW_LIFECYCLE_ACTIVE,
            "tainted": tainted,
            "spec": req.view_spec,
        });

        let existing = self.store.node_get(&node_id).map_err(|e| {
            PkgError::at(PkgErrorCode::SchemaInvalid, node_id.clone(), format!("node_get failed: {e}"))
        })?;
        if existing.as_ref().is_some_and(|n| {
            !n.deleted && normalized_tags(&n.tags) == normalized_tags(&tags) && n.body == body
        }) {
            return Ok(());
        }

        self.store
            .commit_as(
                &self.caller,
                &[Precondition::NodeVersion {
                    id: node_id.clone(),
                    expected: existing.map_or(0, |n| n.version),
                }],
                &[CommitOp::PutNode {
                    id: Some(node_id.clone()),
                    tags,
                    owner: OMITTED_ACTOR.to_string(),
                    body,
                }],
            )
            .map_err(|e| {
                PkgError::at(
                    PkgErrorCode::SchemaInvalid,
                    node_id,
                    format!("failed to seed view_class: {e}"),
                )
            })?;
        Ok(())
    }

    fn archive_package_views_sync(
        &self,
        package_name: &str,
        namespace: &str,
    ) -> Result<usize, PkgError> {
        validate_package_name(package_name, false, true)?;
        validate_package_namespace(namespace, false, true, &[])?;
        let pkg_tag = format!("pkg:{package_name}");
        let ns_tag = format!("ns:{namespace}");
        let id_prefix = format!("{VIEW_CLASS_PKG_ID_PREFIX}{namespace}.");
        let mut candidate_ids = BTreeSet::new();
        let mut before_ts: Option<i64> = None;
        let mut before_id: Option<String> = None;
        loop {
            let page = self
                .store
                .tag_entries_page(
                    &pkg_tag,
                    before_ts,
                    before_id.as_deref(),
                    Some(VIEW_ARCHIVE_PAGE_SIZE),
                )
                .map_err(|e| {
                    PkgError::at(
                        PkgErrorCode::SchemaInvalid,
                        VIEW_CLASS_TAG,
                        format!("failed to query package view_class nodes: {e}"),
                    )
                })?;
            let Some(last) = page.last() else {
                break;
            };
            let next_ts = last.created_at;
            let next_id = last.node_id.clone();
            let page_len = page.len();
            for entry in page {
                if entry.node_id.starts_with(&id_prefix) {
                    candidate_ids.insert(entry.node_id);
                }
            }
            if page_len < VIEW_ARCHIVE_PAGE_SIZE
                || (before_ts == Some(next_ts) && before_id.as_deref() == Some(next_id.as_str()))
            {
                break;
            }
            before_ts = Some(next_ts);
            before_id = Some(next_id);
        }

        let mut preconditions = Vec::new();
        let mut ops = Vec::new();
        let mut archived = 0usize;
        for id in candidate_ids {
            let Some(node) = self.store.node_get(&id).map_err(|e| {
                PkgError::at(
                    PkgErrorCode::SchemaInvalid,
                    id.clone(),
                    format!("failed to read package view_class node: {e}"),
                )
            })?
            else {
                continue;
            };
            if node.deleted
                || !node.id.starts_with(&id_prefix)
                || !node.tags.iter().any(|t| t == VIEW_CLASS_TAG)
                || !node.tags.iter().any(|t| t == &pkg_tag)
                || !node.tags.iter().any(|t| t == &ns_tag)
                || node.body.get("package").and_then(Value::as_str) != Some(package_name)
                || node.body.get("namespace").and_then(Value::as_str) != Some(namespace)
            {
                continue;
            }
            let needs_patch = node.body.get("lifecycle").and_then(Value::as_str)
                != Some(VIEW_LIFECYCLE_DEPRECATED);
            let needs_tag = !node.tags.iter().any(|t| t == VIEW_ARCHIVED_TAG);
            if !needs_patch && !needs_tag {
                continue;
            }
            preconditions.push(Precondition::NodeVersion {
                id: node.id.clone(),
                expected: node.version,
            });
            if needs_patch {
                ops.push(CommitOp::PatchNode {
                    id: node.id.clone(),
                    patch: json!({ "lifecycle": VIEW_LIFECYCLE_DEPRECATED }),
                    actor: OMITTED_ACTOR.to_string(),
                });
            }
            if needs_tag {
                ops.push(CommitOp::AddTags {
                    id: node.id,
                    tags: vec![VIEW_ARCHIVED_TAG.to_string()],
                    actor: OMITTED_ACTOR.to_string(),
                });
            }
            archived += 1;
        }
        if ops.is_empty() {
            return Ok(0);
        }
        self.store.commit_as(&self.caller, &preconditions, &ops).map_err(|e| {
            PkgError::at(
                PkgErrorCode::SchemaInvalid,
                VIEW_CLASS_TAG,
                format!("failed to archive package view_class nodes: {e}"),
            )
        })?;
        Ok(archived)
    }
}

#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm"))]
async fn run_seeder_blocking<T, F>(code: PkgErrorCode, field: &'static str, f: F) -> Result<T, PkgError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, PkgError> + Send + 'static,
{
    tokio::task::spawn_blocking(f).await.map_err(|e| {
        PkgError::at(code, field, format!("store seeder task failed: {e}"))
    })?
}

#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm"))]
impl PolicyAndStoreSeeder for StorePolicyAndStoreSeeder {
    fn apply_policy_overlays<'a>(
        &'a self,
        req: &'a PolicySeedRequest,
    ) -> RefFut<'a, Result<PolicySeedReport, PkgError>> {
        let seeder = self.clone();
        let req = req.clone();
        Box::pin(run_seeder_blocking(PkgErrorCode::OverlayDenied, "policy:*", move || {
            seeder.apply_policy_overlays_sync(&req)
        }))
    }

    fn seed_protocol_snapshot<'a>(
        &'a self,
        req: &'a ProtocolSeedRequest,
    ) -> RefFut<'a, Result<String, PkgError>> {
        let seeder = self.clone();
        let req = req.clone();
        Box::pin(run_seeder_blocking(PkgErrorCode::SchemaInvalid, PROTOCOL_SNAPSHOT_TAG, move || {
            seeder.seed_protocol_snapshot_sync(&req)
        }))
    }

    fn seed_view_class<'a>(
        &'a self,
        req: &'a ViewClassSeedRequest,
    ) -> RefFut<'a, Result<(), PkgError>> {
        let seeder = self.clone();
        let req = req.clone();
        Box::pin(run_seeder_blocking(PkgErrorCode::SchemaInvalid, VIEW_CLASS_TAG, move || {
            seeder.seed_view_class_sync(&req)
        }))
    }

    fn archive_package_views<'a>(
        &'a self,
        package_name: &'a str,
        namespace: &'a str,
    ) -> RefFut<'a, Result<usize, PkgError>> {
        let seeder = self.clone();
        let pkg = package_name.to_string();
        let ns = namespace.to_string();
        Box::pin(run_seeder_blocking(PkgErrorCode::SchemaInvalid, VIEW_CLASS_TAG, move || {
            seeder.archive_package_views_sync(&pkg, &ns)
        }))
    }
}

fn is_view_block_tainted(
    validated: &ValidatedPackage,
    block_kind: &str,
    view_spec: &Value,
) -> bool {
    validated.ring.is_tainted_by_default()
        || validated
            .ui_blocks
            .iter()
            .any(|b| b.kind == block_kind && b.capabilities.tainted == Some(true))
        || view_spec.get("tainted").and_then(Value::as_bool) == Some(true)
}

fn rollback_deprecated_namespaces(
    dep_file: &DeprecatedSchemasDoc,
    prior_overlays: &[PolicyOverlayEntry],
    candidate_ns: &str,
) -> Vec<String> {
    let mut ns: BTreeSet<String> = dep_file.namespaces.keys().cloned().collect();
    if !prior_overlays.iter().any(|o| o.namespace == candidate_ns) {
        ns.insert(candidate_ns.to_string());
    }
    ns.into_iter().collect()
}

fn stage_removed_overlay_stub(
    paths: &PkgPaths,
    lp: &LockedPackage,
    doc: &mut DeprecatedSchemasDoc,
) -> Result<(), PkgError> {
    if let Some(ov_val) = read_installed_package_overlay(&paths.package_dir(&lp.name), &lp.name)? {
        #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm"))]
        {
            let mut pkg_bundle = build_oss_policy_bundle();
            apply_overlay_json_strict(&mut pkg_bundle, &lp.namespace, &ov_val)?;
            doc.deprecate_namespace(&lp.namespace, &pkg_bundle);
        }
        #[cfg(not(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm")))]
        {
            let _ = (ov_val, doc);
            return Err(PkgError::at(
                PkgErrorCode::OverlayDenied,
                "policy_overlay",
                "staging deprecated policy overlay schemas requires contract:store@1 (enable pkg-store, pkg-services, pkg-swarm)",
            ));
        }
    }
    #[cfg(not(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm")))]
    let _ = doc;
    Ok(())
}

fn restore_opt_file(path: &Path, prev: Option<&Vec<u8>>) {
    match prev {
        Some(bytes) => {
            let _ = crate::runtime::write_file_atomic(path, bytes);
        }
        None => {
            let _ = fs::remove_file(path);
        }
    }
}

struct StagingCleanupGuard {
    path: PathBuf,
    armed: bool,
}

impl StagingCleanupGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for StagingCleanupGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = remove_path_any(&self.path);
        }
    }
}

fn remove_path_any(p: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(p) {
        Ok(meta) if meta.file_type().is_symlink() || meta.is_file() => fs::remove_file(p),
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(p),
        Ok(_) => fs::remove_file(p),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn classify_install_source(raw: &str, opts: &InstallOpts) -> Result<(PathBuf, bool, TrustRing, String), PkgError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            "source",
            "install source must not be empty",
        ));
    }
    let src_path = PathBuf::from(trimmed);
    if !src_path.exists() {
        return Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            trimmed,
            format!("package source '{trimmed}' does not exist"),
        ));
    }
    let is_archive = src_path.is_file() && (trimmed.ends_with(".tar.gz") || trimmed.ends_with(".tgz"));
    if opts.link && is_archive {
        return Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            trimmed,
            "--link requires a local package directory, not an archive",
        ));
    }
    let ring = if opts.local || opts.link || !is_archive {
        if is_archive { TrustRing::Ring2 } else if opts.local || opts.link { TrustRing::Ring3a } else { TrustRing::Ring2 }
    } else {
        TrustRing::Ring2
    };
    let source_label = if is_archive {
        format!("archive:{}", src_path.file_name().and_then(|s| s.to_str()).unwrap_or(trimmed))
    } else if opts.link {
        format!("link:{}", fs::canonicalize(&src_path).unwrap_or_else(|_| src_path.clone()).display())
    } else {
        format!("local:{}", fs::canonicalize(&src_path).unwrap_or_else(|_| src_path.clone()).display())
    };
    Ok((src_path, is_archive, ring, source_label))
}

fn default_slot_states(manifest: &PackageManifest, slots_filter: &[String]) -> BTreeMap<String, bool> {
    let mut map = BTreeMap::new();
    let filter_active = !slots_filter.is_empty();
    let want = |addr: &str, default_en: bool| -> bool {
        if filter_active {
            slots_filter.iter().any(|s| s == addr)
        } else {
            default_en
        }
    };
    if let Some(ui) = &manifest.slots.ui {
        map.insert("ui".to_string(), want("ui", ui.default_enabled));
    }
    if let Some(proto) = &manifest.slots.protocol {
        map.insert("protocol".to_string(), want("protocol", proto.default_enabled));
    }
    for t in &manifest.slots.tool {
        let addr = format!("tool/{}", t.id);
        map.insert(addr.clone(), want(&addr, t.default_enabled));
    }
    for s in &manifest.slots.skill {
        let addr = format!("skill/{}", s.id);
        map.insert(addr.clone(), want(&addr, s.default_enabled));
    }
    for st in &manifest.slots.state {
        let addr = format!("state/{}", st.id);
        map.insert(addr.clone(), want(&addr, st.default_enabled));
    }
    for ag in &manifest.slots.agent {
        let addr = format!("agent/{}", ag.id);
        map.insert(addr.clone(), want(&addr, ag.default_enabled));
    }
    map
}

fn confirm_disclosure(validated: &ValidatedPackage, yes: bool, dry_run: bool) -> Result<(), PkgError> {
    if yes || dry_run || !std::io::stdin().is_terminal() {
        return Ok(());
    }
    let pkg = &validated.manifest;
    eprintln!(
        "Package: {} v{} (ns={}, ring={}, sha256={})",
        pkg.name,
        pkg.version,
        pkg.namespace,
        validated.ring.as_str(),
        validated.package_sha256
    );
    eprint!("Install package '{}'? [y/N]: ", pkg.name);
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).map_err(|e| {
        PkgError::at(PkgErrorCode::ManifestInvalid, "confirm", format!("failed reading confirmation: {e}"))
    })?;
    let ans = line.trim();
    if ans.eq_ignore_ascii_case("y") || ans.eq_ignore_ascii_case("yes") {
        Ok(())
    } else {
        Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            "confirm",
            format!("installation of '{}' cancelled", pkg.name),
        ))
    }
}

fn read_installed_package_overlay(pkg_dir: &Path, pkg_name: &str) -> Result<Option<Value>, PkgError> {
    let manifest_raw = read_slot_submanifest_raw(pkg_dir, PACKAGE_MANIFEST_FILE).map_err(|e| {
        PkgError::at(
            PkgErrorCode::OverlayDenied,
            pkg_name,
            format!("failed reading manifest: {}", e.message),
        )
    })?;
    let manifest = parse_package_manifest_str(&manifest_raw)?;
    let Some(ov_rel) = manifest.slots.protocol.as_ref().and_then(|p| p.policy_overlay.as_deref())
    else {
        return Ok(None);
    };
    let ov_path = check_regular_pkg_file(pkg_dir, ov_rel, "slots.protocol.policy_overlay")?;
    let ov_raw = fs::read_to_string(&ov_path).map_err(|e| {
        PkgError::at(PkgErrorCode::OverlayDenied, ov_rel, format!("failed reading policy_overlay: {e}"))
    })?;
    let ov_val: Value = serde_json::from_str(&ov_raw).map_err(|e| {
        PkgError::at(PkgErrorCode::OverlayDenied, ov_rel, format!("invalid policy_overlay JSON: {e}"))
    })?;
    Ok(Some(ov_val))
}

/// Collects enabled packages' `policy_overlay` files sorted lexicographically by `namespace`
/// for deterministic `PolicyDocBundle` recomposition (`specs/packages.md` §4.5.4).
fn collect_enabled_overlays(
    paths: &PkgPaths,
    lock: &PackagesLockFile,
    cfg: &PackagesConfigSection,
    override_pkg: Option<(&str, &str, Option<&Value>)>,
    skip_pkgs: &[String],
) -> Result<Vec<PolicyOverlayEntry>, PkgError> {
    let mut entries = Vec::new();
    let override_name = override_pkg.map(|(n, _, _)| n);
    for locked in &lock.package {
        if skip_pkgs.iter().any(|s| s == &locked.name) || override_name == Some(locked.name.as_str()) {
            continue;
        }
        let enabled = cfg.packages.get(&locked.name).and_then(|c| c.enabled).unwrap_or(true);
        if !enabled || !locked.has_policy_overlay {
            continue;
        }
        let pkg_dir = paths.package_dir(&locked.name);
        if let Some(ov_val) = read_installed_package_overlay(&pkg_dir, &locked.name)? {
            entries.push(PolicyOverlayEntry {
                package_name: locked.name.clone(),
                namespace: locked.namespace.clone(),
                overlay_json: ov_val,
            });
        }
    }
    if let Some((pkg_name, ns, Some(ov_val))) = override_pkg {
        entries.push(PolicyOverlayEntry {
            package_name: pkg_name.to_string(),
            namespace: ns.to_string(),
            overlay_json: ov_val.clone(),
        });
    }
    entries.sort_by(|a, b| a.namespace.cmp(&b.namespace).then(a.package_name.cmp(&b.package_name)));
    Ok(entries)
}

/// Executes the 7-step rollback-safe package installation / upgrade (`specs/packages.md` §5.2).
pub async fn install_package(
    paths: &PkgPaths,
    opts: &InstallOpts,
    ui_validator: Option<&dyn UiManifestValidator>,
    policy_seeder: Option<&dyn PolicyAndStoreSeeder>,
) -> Result<InstallReport, PkgError> {
    let _lock_guard = PkgLockGuard::acquire(paths)?;
    let (src_path, is_archive, ring, source_label) = classify_install_source(&opts.source, opts)?;

    fs::create_dir_all(&paths.staging_dir).map_err(|e| {
        PkgError::at(
            PkgErrorCode::ArchiveUnsafe,
            paths.staging_dir.display().to_string(),
            format!("failed creating staging dir: {e}"),
        )
    })?;
    let nonce = next_nonce();
    let stage_dir = paths.staging_dir.join(format!("stage-{}-{nonce}", std::process::id()));
    let mut stage_guard = StagingCleanupGuard::new(stage_dir.clone());

    // Step 1: Stage & verify archive or directory.
    let inspect_dir = if opts.link {
        src_path.clone()
    } else {
        if is_archive {
            extract_package_archive(&src_path, &stage_dir)?;
        } else {
            copy_dir_strict_no_symlinks(&src_path, &stage_dir)?;
        }
        stage_dir.clone()
    };

    // Peek manifest to know package name before namespace collision check.
    let raw_manifest = fs::read_to_string(inspect_dir.join(PACKAGE_MANIFEST_FILE)).map_err(|e| {
        PkgError::at(
            PkgErrorCode::ManifestInvalid,
            PACKAGE_MANIFEST_FILE,
            format!("missing or unreadable package.toml: {e}"),
        )
    })?;
    let peek_pkg = parse_package_manifest_str(&raw_manifest)?;
    let existing_namespaces =
        collect_known_namespaces(paths, Some(&peek_pkg.name), Some(&peek_pkg.namespace))?;

    if let Some(ref pin) = opts.sha256_pin {
        if !impromptu_core::pkg::is_lower_sha256_hex(pin) {
            return Err(PkgError::at(
                PkgErrorCode::DigestMismatch,
                "sha256",
                format!("invalid --sha256 pin '{pin}': expected 64 lowercase hex characters"),
            ));
        }
    }

    if is_archive || inspect_dir.join(BUNDLE_MANIFEST_FILE).exists() {
        let _ = verify_sealed_package_dir(
            &inspect_dir,
            Some(&peek_pkg),
            opts.sha256_pin.as_deref(),
            Some(current_host_target()),
        )?;
    }

    // Step 2: Parse & validate all slots.
    let val_opts = ValidateOpts {
        ring,
        strict: false,
        verify_sealed: is_archive,
        replace_builtin: opts.replace_builtin,
        host_target: Some(current_host_target().to_string()),
        existing_namespaces,
    };
    let validated = validate_package_dir(&inspect_dir, &val_opts, ui_validator, policy_seeder)?;
    if let Some(ref pin) = opts.sha256_pin {
        if validated.package_sha256 != *pin {
            return Err(PkgError::at(
                PkgErrorCode::DigestMismatch,
                "package_sha256",
                format!(
                    "package_sha256 '{}' does not match expected --sha256 pin '{pin}'",
                    validated.package_sha256
                ),
            ));
        }
    }
    let pkg = &validated.manifest;
    let mut warnings = Vec::new();
    if opts.replace_builtin && OSS_BUILTIN_PLUGIN_NAMES.contains(&pkg.name.as_str()) {
        warnings.push(format!(
            "WARNING: replacing compiled-in Ring1a builtin '{}' with {} package",
            pkg.name,
            validated.ring.as_str()
        ));
    }

    let mut lock = read_lockfile(&paths.lockfile_path)?;
    let cfg = read_packages_config(&paths.config_path)?;
    let prev_locked = lock.package.iter().find(|p| p.name == pkg.name).cloned();
    let dest_dir = paths.package_dir(&pkg.name);

    // Idempotency: exact same package_sha256 already installed & present on disk.
    if !opts.force {
        if let Some(ref prev) = prev_locked {
            if prev.package_sha256 == validated.package_sha256
                && prev.ring == validated.ring
                && dest_dir.exists()
            {
                return Ok(InstallReport {
                    name: pkg.name.clone(),
                    version: pkg.version.clone(),
                    namespace: pkg.namespace.clone(),
                    ring: validated.ring,
                    package_sha256: validated.package_sha256,
                    installed_dir: dest_dir,
                    enabled: cfg.packages.get(&pkg.name).and_then(|c| c.enabled).unwrap_or(true),
                    upgraded: false,
                    already_installed: true,
                    dry_run: opts.dry_run,
                    resolved_requires: prev.resolved_requires.clone(),
                    protocol_snapshot_id: validated
                        .protocol_snapshot_id
                        .filter(|id| prev.protocol_snapshot_ids.contains(id))
                        .or_else(|| prev.protocol_snapshot_ids.last().cloned()),
                    has_policy_overlay: prev.has_policy_overlay,
                    view_classes_seeded: 0,
                    warnings,
                });
            }
        }
    }

    // Step 3: Resolve [requires].
    let existing_nodes = load_dep_nodes(&paths.packages_dir, &lock, &cfg)?;
    let mut desired_enabled = pkg.default_enabled.unwrap_or(true);
    let resolved = match resolve_candidate_dependencies(
        pkg,
        desired_enabled,
        &existing_nodes,
        &cfg,
        &opts.with_providers,
        opts.no_deps,
    ) {
        Ok(r) => {
            if opts.no_deps && !r.missing_optional.is_empty() && !pkg.requires.normalized_entries().is_empty() {
                // Verify if any non-optional req was missing -> disable.
                let core_caps = super::resolver::builtin_core_provides(&cfg);
                let has_all_req = pkg.requires.normalized_entries().iter().filter(|req| !req.optional).all(|req| {
                    r.resolved_requires.contains_key(&req.target) || core_caps.contains(&req.target)
                });
                if !has_all_req {
                    desired_enabled = false;
                }
            }
            r
        }
        Err(e) => return Err(e),
    };

    // Step 4: Disclose & confirm (and enforce Owner credential for policy_overlay or
    // re-installing a namespace with retained deprecated schema stubs).
    let prior_dep_bytes = fs::read(&paths.deprecated_schemas_path).ok();
    let dep_file = read_deprecated_schemas(&paths.deprecated_schemas_path)?;
    if validated.policy_overlay.is_some() && !opts.caller_is_owner {
        return Err(PkgError::at(
            PkgErrorCode::OverlayDenied,
            "policy_overlay",
            "installing an overlay-bearing package requires authenticated Owner credentials",
        ));
    }
    if dep_file.namespaces.contains_key(&pkg.namespace) && !opts.caller_is_owner {
        return Err(PkgError::at(
            PkgErrorCode::OverlayDenied,
            "namespace",
            format!(
                "re-installing namespace '{}' with retained deprecated schemas requires authenticated Owner credentials",
                pkg.namespace
            ),
        ));
    }
    confirm_disclosure(validated_ref(&validated), opts.yes, opts.dry_run)?;

    if opts.dry_run {
        return Ok(InstallReport {
            name: pkg.name.clone(),
            version: pkg.version.clone(),
            namespace: pkg.namespace.clone(),
            ring: validated.ring,
            package_sha256: validated.package_sha256,
            installed_dir: dest_dir,
            enabled: desired_enabled,
            upgraded: prev_locked.is_some(),
            already_installed: false,
            dry_run: true,
            resolved_requires: resolved.resolved_requires,
            protocol_snapshot_id: validated.protocol_snapshot_id,
            has_policy_overlay: validated.policy_overlay.is_some(),
            view_classes_seeded: validated.view_specs.len(),
            warnings,
        });
    }

    // Step 5: Seed Store (CAS, idempotent) when seeder is wired (fail-closed if policy_overlay present).
    let mut protocol_snapshot_ids = Vec::new();
    let mut view_classes_seeded = 0usize;
    let deprecated_namespaces: Vec<String> = dep_file
        .namespaces
        .keys()
        .filter(|ns| ns.as_str() != pkg.namespace.as_str())
        .cloned()
        .collect();
    let mut seeded_policy_overlay = false;

    if validated.policy_overlay.is_some() {
        let seeder = require_policy_seeder(policy_seeder)?;
        if let Some(ref instr) = validated.protocol_instructions {
            let proto_ver = pkg.effective_protocol_version()?.unwrap_or(1);
            let sha = validated
                .protocol_snapshot_id
                .as_deref()
                .and_then(|s| s.strip_prefix("ac_proto:sha256:"))
                .unwrap_or("")
                .to_string();
            let req = ProtocolSeedRequest {
                package_name: pkg.name.clone(),
                namespace: pkg.namespace.clone(),
                package_version: pkg.version.clone(),
                protocol_version: proto_ver,
                instructions_markdown: instr.clone(),
                sha256: sha,
                extends_snapshot_id: prev_locked
                    .as_ref()
                    .and_then(|p| p.protocol_snapshot_ids.last())
                    .filter(|id| Some(id.as_str()) != validated.protocol_snapshot_id.as_deref())
                    .cloned(),
            };
            let snap_id = seeder.seed_protocol_snapshot(&req).await?;
            protocol_snapshot_ids.push(snap_id);
        }
        let next_overlays = collect_enabled_overlays(
            paths,
            &lock,
            &cfg,
            Some((&pkg.name, &pkg.namespace, validated.policy_overlay.as_ref())),
            &[],
        )?;
        let policy_req = PolicySeedRequest {
            caller_is_owner: opts.caller_is_owner,
            overlays: next_overlays,
            deprecated_namespaces: deprecated_namespaces.clone(),
        };
        seeder.apply_policy_overlays(&policy_req).await?;
        seeded_policy_overlay = true;

        for (block_kind, view_spec) in &validated.view_specs {
            let v_req = ViewClassSeedRequest {
                package_name: pkg.name.clone(),
                namespace: pkg.namespace.clone(),
                block_kind: block_kind.clone(),
                view_spec: view_spec.clone(),
                tainted: is_view_block_tainted(&validated, block_kind, view_spec),
            };
            if let Err(err) = seeder.seed_view_class(&v_req).await {
                // Restore prior deprecated_schemas.json first, then roll back step 5(b) via CAS.
                restore_opt_file(&paths.deprecated_schemas_path, prior_dep_bytes.as_ref());
                if let Ok(prior_overlays) = collect_enabled_overlays(paths, &lock, &cfg, None, &[]) {
                    let rollback_dep =
                        rollback_deprecated_namespaces(&dep_file, &prior_overlays, &pkg.namespace);
                    let rollback_req = PolicySeedRequest {
                        caller_is_owner: opts.caller_is_owner,
                        overlays: prior_overlays,
                        deprecated_namespaces: rollback_dep,
                    };
                    let _ = seeder.apply_policy_overlays(&rollback_req).await;
                }
                return Err(err);
            }
            view_classes_seeded += 1;
        }
    } else if let Some(seeder) = policy_seeder {
        if let Some(ref instr) = validated.protocol_instructions {
            let proto_ver = pkg.effective_protocol_version()?.unwrap_or(1);
            let sha = validated
                .protocol_snapshot_id
                .as_deref()
                .and_then(|s| s.strip_prefix("ac_proto:sha256:"))
                .unwrap_or("")
                .to_string();
            let req = ProtocolSeedRequest {
                package_name: pkg.name.clone(),
                namespace: pkg.namespace.clone(),
                package_version: pkg.version.clone(),
                protocol_version: proto_ver,
                instructions_markdown: instr.clone(),
                sha256: sha,
                extends_snapshot_id: prev_locked
                    .as_ref()
                    .and_then(|p| p.protocol_snapshot_ids.last())
                    .filter(|id| Some(id.as_str()) != validated.protocol_snapshot_id.as_deref())
                    .cloned(),
            };
            let snap_id = seeder.seed_protocol_snapshot(&req).await?;
            protocol_snapshot_ids.push(snap_id);
        }
        for (block_kind, view_spec) in &validated.view_specs {
            let v_req = ViewClassSeedRequest {
                package_name: pkg.name.clone(),
                namespace: pkg.namespace.clone(),
                block_kind: block_kind.clone(),
                view_spec: view_spec.clone(),
                tainted: is_view_block_tainted(&validated, block_kind, view_spec),
            };
            seeder.seed_view_class(&v_req).await?;
            view_classes_seeded += 1;
        }
    } else if let Some(snap_id) = &validated.protocol_snapshot_id {
        protocol_snapshot_ids.push(snap_id.clone());
    }

    // Step 6: Atomic filesystem swap + lockfile + config.toml + mvp_plugins.json.
    let prior_lock = lock.clone();
    let prior_cfg = cfg.clone();
    let prior_lock_bytes = fs::read(&paths.lockfile_path).ok();
    let prior_cfg_bytes = fs::read(&paths.config_path).ok();
    let prior_mvp_bytes = fs::read(&paths.mvp_plugins_path).ok();

    let prev_backup = paths.staging_dir.join(format!("{}-prev-{nonce}", pkg.name));
    let had_existing_dir = fs::symlink_metadata(&dest_dir).is_ok();
    let mut moved_prev = false;

    let swap_res: Result<(), PkgError> = (|| {
        if had_existing_dir {
            fs::rename(&dest_dir, &prev_backup).map_err(|e| {
                PkgError::at(
                    PkgErrorCode::ArchiveUnsafe,
                    dest_dir.display().to_string(),
                    format!("failed moving previous install to staging backup: {e}"),
                )
            })?;
            moved_prev = true;
        }
        if opts.link {
            let canon = fs::canonicalize(&src_path).map_err(|e| {
                PkgError::at(PkgErrorCode::ArchiveUnsafe, src_path.display().to_string(), e.to_string())
            })?;
            #[cfg(unix)]
            std::os::unix::fs::symlink(&canon, &dest_dir).map_err(|e| {
                PkgError::at(
                    PkgErrorCode::ArchiveUnsafe,
                    dest_dir.display().to_string(),
                    format!("failed creating dev link: {e}"),
                )
            })?;
            #[cfg(not(unix))]
            copy_dir_strict_no_symlinks(&canon, &dest_dir)?;
        } else {
            fs::rename(&stage_dir, &dest_dir).map_err(|e| {
                PkgError::at(
                    PkgErrorCode::ArchiveUnsafe,
                    dest_dir.display().to_string(),
                    format!("failed atomic rename into packages dir: {e}"),
                )
            })?;
            stage_guard.disarm();
        }

        // Preserve previous snapshot IDs in chronological order (oldest -> newest),
        // keeping the newly seeded/active snapshot(s) at the tail so `.last()` is current.
        let mut merged_snapshot_ids = Vec::new();
        if let Some(ref prev) = prev_locked {
            for old_id in &prev.protocol_snapshot_ids {
                if !protocol_snapshot_ids.contains(old_id) && !merged_snapshot_ids.contains(old_id) {
                    merged_snapshot_ids.push(old_id.clone());
                }
            }
        }
        for new_id in &protocol_snapshot_ids {
            if !merged_snapshot_ids.contains(new_id) {
                merged_snapshot_ids.push(new_id.clone());
            }
        }
        protocol_snapshot_ids = merged_snapshot_ids;

        let locked_entry = LockedPackage {
            name: pkg.name.clone(),
            version: pkg.version.clone(),
            namespace: pkg.namespace.clone(),
            ring: validated.ring,
            source: source_label.clone(),
            target: current_host_target().to_string(),
            package_sha256: validated.package_sha256.clone(),
            installed_at_ms: now_epoch_ms(),
            provides: pkg.provides.items.clone(),
            protocol_snapshot_ids: protocol_snapshot_ids.clone(),
            has_policy_overlay: validated.policy_overlay.is_some(),
            resolved_requires: resolved.resolved_requires.clone(),
            linked_source: opts.link.then(|| {
                fs::canonicalize(&src_path).unwrap_or_else(|_| src_path.clone()).display().to_string()
            }),
        };

        lock.package.retain(|p| p.name != pkg.name);
        lock.package.push(locked_entry);
        write_lockfile_atomic(&paths.lockfile_path, &lock)?;

        let slot_states = default_slot_states(pkg, &opts.slots_filter);
        upsert_package_config(&paths.config_path, &pkg.name, desired_enabled, &slot_states)?;

        // On overlay-bearing re-install, supersede this namespace's deprecated stub while
        // preserving any Store-unioned stubs written by the seeder during step 5(b).
        if seeded_policy_overlay {
            let mut updated_dep = read_deprecated_schemas(&paths.deprecated_schemas_path)?;
            if updated_dep.namespaces.contains_key(&pkg.namespace) {
                updated_dep.remove_namespace(&pkg.namespace);
                write_deprecated_schemas_atomic(&paths.deprecated_schemas_path, &updated_dep)?;
            }
        }
        let _ = emit_mvp_plugins_json(paths)?;
        Ok(())
    })();

    if let Err(err) = swap_res {
        if !had_existing_dir || moved_prev {
            let _ = remove_path_any(&dest_dir);
        }
        if moved_prev && fs::symlink_metadata(&prev_backup).is_ok() {
            let _ = fs::rename(&prev_backup, &dest_dir);
        }
        restore_opt_file(&paths.lockfile_path, prior_lock_bytes.as_ref());
        restore_opt_file(&paths.config_path, prior_cfg_bytes.as_ref());
        restore_opt_file(&paths.deprecated_schemas_path, prior_dep_bytes.as_ref());
        restore_opt_file(&paths.mvp_plugins_path, prior_mvp_bytes.as_ref());
        if seeded_policy_overlay {
            if let Some(seeder) = policy_seeder {
                if let Ok(prior_overlays) =
                    collect_enabled_overlays(paths, &prior_lock, &prior_cfg, None, &[])
                {
                    let rollback_dep =
                        rollback_deprecated_namespaces(&dep_file, &prior_overlays, &pkg.namespace);
                    let rollback_req = PolicySeedRequest {
                        caller_is_owner: opts.caller_is_owner,
                        overlays: prior_overlays,
                        deprecated_namespaces: rollback_dep,
                    };
                    let _ = seeder.apply_policy_overlays(&rollback_req).await;
                }
            }
        }
        return Err(err);
    }

    // Step 7: Cleanup backup.
    if had_existing_dir {
        let _ = remove_path_any(&prev_backup);
    }

    Ok(InstallReport {
        name: pkg.name.clone(),
        version: pkg.version.clone(),
        namespace: pkg.namespace.clone(),
        ring: validated.ring,
        package_sha256: validated.package_sha256,
        installed_dir: dest_dir,
        enabled: desired_enabled,
        upgraded: prev_locked.is_some(),
        already_installed: false,
        dry_run: false,
        resolved_requires: resolved.resolved_requires,
        protocol_snapshot_id: protocol_snapshot_ids.last().cloned(),
        has_policy_overlay: validated.policy_overlay.is_some(),
        view_classes_seeded,
        warnings,
    })
}

fn validated_ref(v: &ValidatedPackage) -> &ValidatedPackage {
    v
}

/// Executes the 5-step rollback-safe package uninstallation (`specs/packages.md` §5.2).
pub async fn uninstall_package(
    paths: &PkgPaths,
    opts: &UninstallOpts,
    policy_seeder: Option<&dyn PolicyAndStoreSeeder>,
) -> Result<UninstallReport, PkgError> {
    impromptu_core::pkg::validate_package_name(&opts.name, false, true)?;
    let _lock_guard = PkgLockGuard::acquire(paths)?;
    let mut lock = read_lockfile(&paths.lockfile_path)?;
    let cfg = read_packages_config(&paths.config_path)?;

    let Some(target_locked) = lock.package.iter().find(|p| p.name == opts.name).cloned() else {
        if opts.if_present {
            return Ok(UninstallReport {
                name: opts.name.clone(),
                already_absent: true,
                dry_run: opts.dry_run,
                removed_packages: Vec::new(),
                deprecated_schemas_retained: Vec::new(),
                retained_protocol_snapshots: Vec::new(),
            });
        }
        return Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            opts.name.clone(),
            format!("package '{}' is not installed", opts.name),
        ));
    };

    // Step 1: Preflight dependency & Owner check.
    let nodes = load_dep_nodes(&paths.packages_dir, &lock, &cfg)?;
    let builtins = builtin_core_provides(&cfg);
    let builtin_refs: Vec<&str> = builtins.iter().map(String::as_str).collect();
    let cascade_deps = find_reverse_dependents_for_uninstall(
        &opts.name,
        &nodes,
        &builtin_refs,
        opts.cascade,
        opts.force,
    )?;

    let mut to_remove = vec![opts.name.clone()];
    to_remove.extend(cascade_deps);
    to_remove.sort();
    to_remove.dedup();

    let any_overlay = lock
        .package
        .iter()
        .any(|p| to_remove.contains(&p.name) && p.has_policy_overlay);
    if any_overlay && !opts.caller_is_owner {
        return Err(PkgError::at(
            PkgErrorCode::OverlayDenied,
            "uninstall",
            "uninstalling an overlay-bearing package requires authenticated Owner credentials",
        ));
    }

    if opts.dry_run {
        return Ok(UninstallReport {
            name: opts.name.clone(),
            already_absent: false,
            dry_run: true,
            removed_packages: to_remove,
            deprecated_schemas_retained: Vec::new(),
            retained_protocol_snapshots: target_locked.protocol_snapshot_ids,
        });
    }

    // Step 3: Recompose Store metadata (abort before disk delete on CAS failure).
    let mut deprecated_retained = Vec::new();
    let prior_dep_bytes = fs::read(&paths.deprecated_schemas_path).ok();
    let prior_dep_file = read_deprecated_schemas(&paths.deprecated_schemas_path)?;
    let mut dep_file = prior_dep_file.clone();
    if any_overlay {
        let seeder = require_policy_seeder(policy_seeder)?;
        let remaining_overlays =
            collect_enabled_overlays(paths, &lock, &cfg, None, &to_remove)?;
        let mut dep_ns: Vec<String> = prior_dep_file.namespaces.keys().cloned().collect();
        for rm_name in &to_remove {
            if let Some(lp) = lock.package.iter().find(|p| &p.name == rm_name) {
                if lp.has_policy_overlay && !dep_ns.contains(&lp.namespace) {
                    dep_ns.push(lp.namespace.clone());
                }
            }
        }
        dep_ns.sort();
        dep_ns.dedup();
        // Stage `keep_policy_readonly` stubs into `deprecated_schemas.json` before the Store CAS
        // commit so `StorePolicyAndStoreSeeder::for_paths` folds them into the same commit even
        // when `enforce_registered_schemas` is false or no live `<ns>.*` data exists.
        if opts.keep_policy_readonly {
            let mut staged_dep = prior_dep_file.clone();
            for rm_name in &to_remove {
                if let Some(lp) = lock.package.iter().find(|p| &p.name == rm_name) {
                    if lp.has_policy_overlay && !staged_dep.namespaces.contains_key(&lp.namespace) {
                        stage_removed_overlay_stub(paths, lp, &mut staged_dep)?;
                    }
                }
            }
            if staged_dep != prior_dep_file {
                write_deprecated_schemas_atomic(&paths.deprecated_schemas_path, &staged_dep)?;
            }
        }
        let req = PolicySeedRequest {
            caller_is_owner: opts.caller_is_owner,
            overlays: remaining_overlays,
            deprecated_namespaces: dep_ns,
        };
        let report = match seeder.apply_policy_overlays(&req).await {
            Ok(report) => report,
            Err(err) => {
                restore_opt_file(&paths.deprecated_schemas_path, prior_dep_bytes.as_ref());
                return Err(err);
            }
        };

        let post_policy_res: Result<(DeprecatedSchemasDoc, Vec<String>), PkgError> = async {
            // Re-read to pick up Store-derived stubs written by `StorePolicyAndStoreSeeder`.
            let mut merged = read_deprecated_schemas(&paths.deprecated_schemas_path)?;
            let mut retained: BTreeSet<String> =
                report.deprecated_schemas_retained.iter().cloned().collect();
            for rm_name in &to_remove {
                if let Some(lp) = lock.package.iter().find(|p| &p.name == rm_name) {
                    let should_retain = lp.has_policy_overlay
                        && (retained.contains(&lp.namespace) || opts.keep_policy_readonly);
                    if should_retain {
                        if !merged.namespaces.contains_key(&lp.namespace) {
                            stage_removed_overlay_stub(paths, lp, &mut merged)?;
                        }
                        if merged.namespaces.contains_key(&lp.namespace) {
                            retained.insert(lp.namespace.clone());
                        }
                    }
                    let _ = seeder.archive_package_views(&lp.name, &lp.namespace).await?;
                }
            }
            Ok((merged, retained.into_iter().collect()))
        }
        .await;

        match post_policy_res {
            Ok((merged, retained)) => {
                dep_file = merged;
                deprecated_retained = retained;
            }
            Err(err) => {
                restore_opt_file(&paths.deprecated_schemas_path, prior_dep_bytes.as_ref());
                if let Ok(prior_overlays) = collect_enabled_overlays(paths, &lock, &cfg, None, &[]) {
                    let rollback_req = PolicySeedRequest {
                        caller_is_owner: opts.caller_is_owner,
                        overlays: prior_overlays,
                        deprecated_namespaces: prior_dep_file.namespaces.keys().cloned().collect(),
                    };
                    let _ = seeder.apply_policy_overlays(&rollback_req).await;
                }
                return Err(err);
            }
        }
    } else if let Some(seeder) = policy_seeder {
        for rm_name in &to_remove {
            if let Some(lp) = lock.package.iter().find(|p| &p.name == rm_name) {
                let _ = seeder.archive_package_views(&lp.name, &lp.namespace).await?;
            }
        }
    }

    // Step 4: Update lockfile, deprecated_schemas.json, config.toml, mvp_plugins.json.
    if !deprecated_retained.is_empty() || opts.keep_policy_readonly {
        write_deprecated_schemas_atomic(&paths.deprecated_schemas_path, &dep_file)?;
    }
    lock.package.retain(|p| !to_remove.contains(&p.name));
    write_lockfile_atomic(&paths.lockfile_path, &lock)?;
    for rm_name in &to_remove {
        let _ = remove_package_config(&paths.config_path, rm_name)?;
    }
    let _ = emit_mvp_plugins_json(paths)?;

    // Step 5: Atomic directory delete via .staging/<name>-trash-<nonce>/
    fs::create_dir_all(&paths.staging_dir).map_err(|e| {
        PkgError::at(
            PkgErrorCode::ArchiveUnsafe,
            paths.staging_dir.display().to_string(),
            format!("failed creating staging dir: {e}"),
        )
    })?;
    let nonce = next_nonce();
    for rm_name in &to_remove {
        impromptu_core::pkg::validate_package_name(rm_name, false, true)?;
        let pkg_dir = paths.package_dir(rm_name);
        if pkg_dir.parent() != Some(paths.packages_dir.as_path()) {
            return Err(PkgError::at(
                PkgErrorCode::ArchiveUnsafe,
                pkg_dir.display().to_string(),
                "refusing to remove package directory outside packages root",
            ));
        }
        if fs::symlink_metadata(&pkg_dir).is_ok() {
            let trash = paths.staging_dir.join(format!("{rm_name}-trash-{nonce}"));
            if let Err(e) = fs::rename(&pkg_dir, &trash) {
                // Fallback direct remove if symlink/rename fails across boundaries.
                let _ = e;
                remove_path_any(&pkg_dir).map_err(|err| {
                    PkgError::at(
                        PkgErrorCode::ArchiveUnsafe,
                        pkg_dir.display().to_string(),
                        format!("failed removing package dir: {err}"),
                    )
                })?;
            } else {
                let _ = remove_path_any(&trash);
            }
        }
    }

    Ok(UninstallReport {
        name: opts.name.clone(),
        already_absent: false,
        dry_run: false,
        removed_packages: to_remove,
        deprecated_schemas_retained: deprecated_retained,
        retained_protocol_snapshots: target_locked.protocol_snapshot_ids,
    })
}

/// Enables or disables `<pkg>` or `<pkg>/<slot>` (or `<pkg>/<slot>/<id>`) in `config.toml`
/// (`specs/packages.md` §5.3).
pub fn set_target_enabled(
    paths: &PkgPaths,
    target: &str,
    enabled: bool,
    opts: &ToggleOpts,
) -> Result<ToggleReport, PkgError> {
    let _lock_guard = PkgLockGuard::acquire(paths)?;
    let lock = read_lockfile(&paths.lockfile_path)?;
    let mut cfg = read_packages_config(&paths.config_path)?;

    let (pkg_name, slot_addr) = match target.split_once('/') {
        Some((p, s)) => (p.trim(), Some(s.trim())),
        None => (target.trim(), None),
    };
    if pkg_name.is_empty() {
        return Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            "target",
            "target package name must not be empty",
        ));
    }

    let is_installed = lock.package.iter().any(|p| p.name == pkg_name);
    let has_ui_pack = crate::builtins::oss_embedded_plugin_ui_assets()
        .iter()
        .any(|(name, _)| *name == pkg_name);
    let is_builtin = has_ui_pack || OSS_BUILTIN_PLUGIN_NAMES.contains(&pkg_name);
    if !is_installed && !is_builtin {
        return Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            pkg_name,
            format!("package '{pkg_name}' is neither installed nor a compiled-in builtin"),
        ));
    }

    if let Some(addr) = slot_addr {
        if is_installed {
            let manifest_raw = fs::read_to_string(paths.package_dir(pkg_name).join(PACKAGE_MANIFEST_FILE))
                .map_err(|e| {
                    PkgError::at(PkgErrorCode::ManifestInvalid, pkg_name, format!("failed reading manifest: {e}"))
                })?;
            let manifest = parse_package_manifest_str(&manifest_raw)?;
            let populated = manifest.slots.populated_slot_addresses();
            if !populated.contains(addr) {
                return Err(PkgError::at(
                    PkgErrorCode::ManifestInvalid,
                    addr,
                    format!("package '{pkg_name}' has no slot '{addr}'"),
                ));
            }
        }
    }

    let mut affected = vec![target.to_string()];
    if slot_addr.is_none() && is_installed {
        let nodes = load_dep_nodes(&paths.packages_dir, &lock, &cfg)?;
        if enabled {
            // Check that enabling pkg_name satisfies its requirements.
            let manifest_raw = fs::read_to_string(paths.package_dir(pkg_name).join(PACKAGE_MANIFEST_FILE))
                .map_err(|e| {
                    PkgError::at(PkgErrorCode::ManifestInvalid, pkg_name, format!("failed reading manifest: {e}"))
                })?;
            let manifest = parse_package_manifest_str(&manifest_raw)?;
            let _ = resolve_candidate_dependencies(&manifest, true, &nodes, &cfg, &[], false)?;
        } else {
            let builtins = builtin_core_provides(&cfg);
            let builtin_refs: Vec<&str> = builtins.iter().map(String::as_str).collect();
            let rev = find_reverse_dependents_for_uninstall(
                pkg_name,
                &nodes,
                &builtin_refs,
                opts.cascade,
                opts.force,
            )?;
            for r in rev {
                affected.push(r);
            }
        }
    }

    if opts.dry_run {
        return Ok(ToggleReport {
            target: target.to_string(),
            enabled,
            dry_run: true,
            affected,
        });
    }

    if slot_addr.is_some() {
        set_package_or_slot_enabled(&paths.config_path, pkg_name, slot_addr, enabled)?;
    } else {
        for name in &affected {
            set_package_or_slot_enabled(&paths.config_path, name, None, enabled)?;
            cfg.packages.entry(name.clone()).or_default().enabled = Some(enabled);
        }
        // Compiled-in pages read `[plugins.<name>]`; `cos` is a package and reads `[packages.cos]`.
        if has_ui_pack && !is_installed && pkg_name != "cos" {
            set_builtin_plugin_enabled(&paths.config_path, pkg_name, enabled)?;
            if pkg_name == "computer" && enabled {
                // Computer tools refuse to run without their (deny-by-default) allowlist policy.
                set_builtin_plugin_enabled(&paths.config_path, "computer_policy", true)?;
            }
        }
    }
    let _ = emit_mvp_plugins_json(paths)?;

    Ok(ToggleReport {
        target: target.to_string(),
        enabled,
        dry_run: false,
        affected,
    })
}

pub fn enable_target(
    paths: &PkgPaths,
    target: &str,
    opts: &ToggleOpts,
) -> Result<ToggleReport, PkgError> {
    set_target_enabled(paths, target, true, opts)
}

pub fn disable_target(
    paths: &PkgPaths,
    target: &str,
    opts: &ToggleOpts,
) -> Result<ToggleReport, PkgError> {
    set_target_enabled(paths, target, false, opts)
}

/// Disables `<pkg>` (or `<pkg>/<slot>`) in `config.toml` and, when not a
/// dry-run, immediately runs [`crate::builtins::sync_cos_for_config`] against
/// `store` so affected `cos:managed` triggers transition to `status:paused`.
pub fn disable_target_with_store(
    paths: &PkgPaths,
    target: &str,
    opts: &ToggleOpts,
    store: &dyn impromptu_core::state::StoreBackend,
    actor: &str,
) -> Result<(ToggleReport, crate::builtins::CosSyncSummary), PkgError> {
    let report = disable_target(paths, target, opts)?;
    if report.dry_run {
        return Ok((report, crate::builtins::CosSyncSummary::default()));
    }
    let summary =
        crate::builtins::sync_cos_for_config(store, Some(&paths.config_path), actor).map_err(
            |msg| PkgError::at(PkgErrorCode::ManifestInvalid, target, msg),
        )?;
    Ok((report, summary))
}

pub fn list_packages(paths: &PkgPaths) -> Result<PackageListReport, PkgError> {
    let lock = read_lockfile(&paths.lockfile_path)?;
    let cfg = read_packages_config(&paths.config_path)?;
    let mut entries = Vec::new();
    for locked in &lock.package {
        let pkg_cfg = cfg.packages.get(&locked.name);
        let enabled = pkg_cfg.and_then(|c| c.enabled).unwrap_or(true);
        let mut slots = pkg_cfg.map(|c| c.slots.clone()).unwrap_or_default();
        if let Ok(raw) = fs::read_to_string(paths.package_dir(&locked.name).join(PACKAGE_MANIFEST_FILE)) {
            if let Ok(m) = parse_package_manifest_str(&raw) {
                for addr in m.slots.populated_slot_addresses() {
                    slots.entry(addr).or_insert(true);
                }
            }
        }
        entries.push(PackageListEntry {
            name: locked.name.clone(),
            version: locked.version.clone(),
            namespace: locked.namespace.clone(),
            ring: locked.ring,
            enabled,
            builtin: false,
            package_sha256: locked.package_sha256.clone(),
            provides: locked.provides.clone(),
            resolved_requires: locked.resolved_requires.clone(),
            slots,
        });
    }
    for &b in OSS_BUILTIN_PLUGIN_NAMES {
        let pkg_cfg = cfg.packages.get(b);
        let enabled = pkg_cfg.and_then(|c| c.enabled).unwrap_or(true);
        entries.push(PackageListEntry {
            name: b.to_string(),
            version: "builtin".to_string(),
            namespace: b.replace('-', "_"),
            ring: TrustRing::Ring1a,
            enabled,
            builtin: true,
            package_sha256: String::new(),
            provides: Vec::new(),
            resolved_requires: BTreeMap::new(),
            slots: pkg_cfg.map(|c| c.slots.clone()).unwrap_or_default(),
        });
    }
    // Opt-in pages ship in the binary but are not linked plugins; report the state the UI uses.
    let config = paths.config_path.is_file().then_some(paths.config_path.as_path());
    let on = match config {
        Some(path) => crate::builtins::resolve_oss_static_plugin_packs(Some(path))
            .map(|(on, _)| on)
            .unwrap_or_default(),
        None => Vec::new(),
    };
    for &(name, _) in crate::builtins::oss_embedded_plugin_ui_assets() {
        if !crate::builtins::OPT_IN_UI_PACKS.contains(&name)
            || entries.iter().any(|e| e.name == name)
        {
            continue;
        }
        entries.push(PackageListEntry {
            name: name.to_string(),
            version: "builtin".to_string(),
            namespace: name.to_string(),
            ring: TrustRing::Ring1a,
            enabled: on.iter().any(|(n, _)| *n == name),
            builtin: true,
            package_sha256: String::new(),
            provides: Vec::new(),
            resolved_requires: BTreeMap::new(),
            slots: cfg.packages.get(name).map(|c| c.slots.clone()).unwrap_or_default(),
        });
    }
    Ok(PackageListReport { packages: entries, providers: cfg.providers })
}
