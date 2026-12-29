//! Canonical Feature Map manifest loader, deterministic gap/staleness auditor, and first-class
//! idempotent `feature_map` [`FlywheelSource`] intake adapter.

use crate::config::{FlywheelSourceConfig, TriageMode, SOURCE_KIND_FEATURE_MAP};
use crate::health::{
    HealthMetric, HealthReport, HealthSeverity, HealthStatus, HealthViolation, MetricDirection,
    HEALTH_REPORT_SCHEMA_VERSION,
};
use crate::source::FlywheelSource;
use crate::triage::{
    binding_node_id, commit_binding_cas, load_all_bindings, load_binding_node, ExecutionPhase,
    FlywheelBinding, FlywheelTriage, LandedArtifact, ScopedFut, SourceItem, SourceItemKind,
    TriageAuditEntry, TriageState, EDGE_KIND_RESOLVES, EVENT_TRACE_FLYWHEEL_TRIAGE,
};
use impromptu_core::pkg::runtime::parse_toml_str;
use impromptu_core::state::{
    epoch_now_ms, Caller, CommitOp, Handle, Node, StoreBackend, StoreBackendExt,
};
use schemars::JsonSchema;
use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

pub const FEATURE_MAP_SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_FEATURE_MAP_MANIFEST: &str = "specs/feature-map.toml";
pub const DEFAULT_FEATURE_MAP_SOURCE_ID: &str = "feature_map";
pub const FEATURE_MAP_ITEM_KIND: &str = "feature_map_gap";
pub const FEATURE_MAP_AUTHOR: &str = "system:feature_map";
pub const FEATURE_MAP_AUDIT_SUITE_ID: &str = "feature-map-audit";
pub const FEATURE_MAP_AUDIT_KIND: &str = "static";
pub const BUILTIN_FEATURE_MAP_AUDIT_CMD: &str = "builtin:feature_map_audit";
pub const META_FEATURE_MAP_RESOLVED: &str = "feature_map_resolved";
pub const MAX_FEATURE_MAP_BYTES: u64 = 2 * 1024 * 1024;
const MAX_FEATURE_ID_LEN: usize = 128;
const MAX_PRIORITY: u8 = 4;

/// Top-level `specs/feature-map.toml` (or overlay) document.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeatureMapManifest {
    pub schema_version: u32,
    #[serde(default)]
    pub feature: Vec<FeatureEntry>,
}

/// Primary surface hosting a tracked feature.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum FeatureSurface {
    Web,
    Mobile,
    Cli,
    Sdk,
    Plugin,
}

impl FeatureSurface {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Web => "web",
            Self::Mobile => "mobile",
            Self::Cli => "cli",
            Self::Sdk => "sdk",
            Self::Plugin => "plugin",
        }
    }
}

/// Structural category of a tracked feature entry.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum FeatureCategory {
    Package,
    UiPage,
    UiSurface,
    UiRoute,
    MobileView,
    MobileNative,
    Cli,
    Workflow,
    Service,
    Tool,
    Overlay,
}

impl FeatureCategory {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Package => "package",
            Self::UiPage => "ui_page",
            Self::UiSurface => "ui_surface",
            Self::UiRoute => "ui_route",
            Self::MobileView => "mobile_view",
            Self::MobileNative => "mobile_native",
            Self::Cli => "cli",
            Self::Workflow => "workflow",
            Self::Service => "service",
            Self::Tool => "tool",
            Self::Overlay => "overlay",
        }
    }
}

/// Retention/importance tier of a tracked feature.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum FeatureTier {
    CoreKeep,
    OptInKeep,
    CandidateCruft,
    Deprecated,
}

impl FeatureTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CoreKeep => "core_keep",
            Self::OptInKeep => "opt_in_keep",
            Self::CandidateCruft => "candidate_cruft",
            Self::Deprecated => "deprecated",
        }
    }
}

/// Lifecycle implementation status of a tracked feature.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum FeatureStatus {
    Implemented,
    Partial,
    Degraded,
    Planned,
    Deprecated,
}

impl FeatureStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Implemented => "implemented",
            Self::Partial => "partial",
            Self::Degraded => "degraded",
            Self::Planned => "planned",
            Self::Deprecated => "deprecated",
        }
    }
}

/// One of the three test-coverage layers: `"missing"`, `"na"`, or a non-empty list of
/// repo-relative test file/directory pointers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TestLayerSpec {
    Missing,
    NotApplicable,
    Paths(Vec<String>),
}

impl Serialize for TestLayerSpec {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Missing => serializer.serialize_str("missing"),
            Self::NotApplicable => serializer.serialize_str("na"),
            Self::Paths(paths) => paths.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for TestLayerSpec {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct LayerVisitor;
        impl<'de> Visitor<'de> for LayerVisitor {
            type Value = TestLayerSpec;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("\"missing\", \"na\", or a non-empty array of repo-relative paths")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                match v {
                    "missing" => Ok(TestLayerSpec::Missing),
                    "na" => Ok(TestLayerSpec::NotApplicable),
                    other => Err(E::custom(format!(
                        "invalid test layer sentinel '{other}': expected \"missing\", \"na\", or a non-empty path array"
                    ))),
                }
            }

            fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut paths = Vec::new();
                while let Some(item) = seq.next_element::<String>()? {
                    paths.push(item);
                }
                if paths.is_empty() {
                    return Err(de::Error::custom(
                        "test layer path array must not be empty (use \"missing\" or \"na\")",
                    ));
                }
                Ok(TestLayerSpec::Paths(paths))
            }
        }
        deserializer.deserialize_any(LayerVisitor)
    }
}

/// Three-layer test-coverage pointers for a [`FeatureEntry`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeatureTestLayers {
    pub l1_unit: TestLayerSpec,
    pub l2_ui: TestLayerSpec,
    pub l3_e2e: TestLayerSpec,
}

impl FeatureTestLayers {
    fn iter(&self) -> [(&'static str, &TestLayerSpec); 3] {
        [
            ("l1_unit", &self.l1_unit),
            ("l2_ui", &self.l2_ui),
            ("l3_e2e", &self.l3_e2e),
        ]
    }
}

/// Single `[[feature]]` record inside [`FeatureMapManifest`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeatureEntry {
    pub id: String,
    pub title: String,
    pub surface: FeatureSurface,
    pub category: FeatureCategory,
    pub tier: FeatureTier,
    pub status: FeatureStatus,
    pub priority: u8,
    pub paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    pub test_layers: FeatureTestLayers,
}

/// Validated feature entry paired with the manifest label it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedFeatureEntry {
    pub manifest_path: String,
    pub entry: FeatureEntry,
}

/// Deterministic gap classification emitted by the Feature Map auditor.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum FeatureGapKind {
    StalePath,
    StatusDegraded,
    StatusPartial,
    StatusPlanned,
    MissingTestLayer,
}

impl FeatureGapKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::StalePath => "stale_path",
            Self::StatusDegraded => "status_degraded",
            Self::StatusPartial => "status_partial",
            Self::StatusPlanned => "status_planned",
            Self::MissingTestLayer => "missing_test_layer",
        }
    }

    pub fn severity(self) -> HealthSeverity {
        match self {
            Self::StalePath | Self::StatusDegraded => HealthSeverity::Error,
            Self::StatusPartial | Self::MissingTestLayer => HealthSeverity::Warning,
            Self::StatusPlanned => HealthSeverity::Info,
        }
    }

    fn effective_priority(self, base: u8) -> i64 {
        let clamped = base.min(MAX_PRIORITY);
        match self {
            Self::StalePath | Self::StatusDegraded => i64::from(clamped.min(1)),
            Self::StatusPartial | Self::StatusPlanned | Self::MissingTestLayer => {
                i64::from(clamped)
            }
        }
    }
}

/// One deterministic, provenance-linked Feature Map finding.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeatureMapFinding {
    pub source_item_id: String,
    pub dedup_key: String,
    pub feature_id: String,
    pub feature_title: String,
    pub surface: FeatureSurface,
    pub category: FeatureCategory,
    pub tier: FeatureTier,
    pub status: FeatureStatus,
    pub gap_kind: FeatureGapKind,
    pub priority: i64,
    pub title: String,
    pub body: String,
    pub manifest_path: String,
    pub manifest_ref: String,
    pub paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stale_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_layers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
    pub test_layers: FeatureTestLayers,
    pub revision_fingerprint: String,
}

impl FeatureMapFinding {
    fn labels(&self) -> Vec<String> {
        vec![
            SOURCE_KIND_FEATURE_MAP.to_string(),
            format!("surface:{}", self.surface.as_str()),
            format!("gap:{}", self.gap_kind.as_str()),
            format!("tier:{}", self.tier.as_str()),
            format!("category:{}", self.category.as_str()),
        ]
    }

    fn file_scopes(&self) -> Vec<String> {
        let mut scopes = Vec::with_capacity(self.paths.len() + 1);
        for p in &self.paths {
            if !scopes.contains(p) {
                scopes.push(p.clone());
            }
        }
        if !self.manifest_path.is_empty() && !scopes.contains(&self.manifest_path) {
            scopes.push(self.manifest_path.clone());
        }
        scopes
    }

    fn metadata_value(&self) -> Value {
        let mut map = Map::new();
        map.insert("source_kind".into(), json!(SOURCE_KIND_FEATURE_MAP));
        map.insert("feature_id".into(), json!(self.feature_id));
        map.insert("feature_title".into(), json!(self.feature_title));
        map.insert("surface".into(), json!(self.surface.as_str()));
        map.insert("category".into(), json!(self.category.as_str()));
        map.insert("tier".into(), json!(self.tier.as_str()));
        map.insert("feature_status".into(), json!(self.status.as_str()));
        map.insert("gap_kind".into(), json!(self.gap_kind.as_str()));
        map.insert("dedup_key".into(), json!(self.dedup_key));
        map.insert("manifest_path".into(), json!(self.manifest_path));
        map.insert("manifest_ref".into(), json!(self.manifest_ref));
        map.insert("paths".into(), json!(self.paths));
        if !self.stale_paths.is_empty() {
            map.insert("stale_paths".into(), json!(self.stale_paths));
        }
        if !self.missing_layers.is_empty() {
            map.insert("missing_layers".into(), json!(self.missing_layers));
        }
        if let Some(ref owner) = self.owner_ref {
            map.insert("owner_ref".into(), json!(owner));
        }
        if let Some(ref route) = self.route {
            map.insert("route".into(), json!(route));
        }
        map.insert("test_layers".into(), json!(self.test_layers));
        Value::Object(map)
    }

    /// Converts this finding into a deterministic [`SourceItem`] whose content, metadata, and
    /// `revision_fingerprint` contain zero wall-clock timestamps.
    pub fn to_source_item(&self, source_name: &str, now_ms: i64) -> SourceItem {
        SourceItem {
            source_name: source_name.to_string(),
            source_item_id: self.source_item_id.clone(),
            dedup_key: self.dedup_key.clone(),
            item_kind: SourceItemKind::Custom(FEATURE_MAP_ITEM_KIND.to_string()),
            author: FEATURE_MAP_AUTHOR.to_string(),
            trusted_author: true,
            title: self.title.clone(),
            body: self.body.clone(),
            url: None,
            labels: self.labels(),
            file_scopes: self.file_scopes(),
            revision_fingerprint: self.revision_fingerprint.clone(),
            head_sha: None,
            snapshot_id: None,
            priority: self.priority,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            metadata: self.metadata_value(),
        }
    }
}

/// Summary counts computed across a Feature Map audit.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeatureMapCounts {
    pub total_features: usize,
    pub implemented: usize,
    pub partial: usize,
    pub degraded: usize,
    pub planned: usize,
    pub deprecated: usize,
    pub verified_implemented: usize,
    pub stale_path_findings: usize,
    pub missing_test_layer_findings: usize,
    pub status_gap_findings: usize,
    pub total_findings: usize,
}

/// Output of auditing one or more validated Feature Map manifests against a repository root.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeatureMapAuditReport {
    pub manifests: Vec<String>,
    pub counts: FeatureMapCounts,
    pub findings: Vec<FeatureMapFinding>,
    #[serde(skip)]
    pub entry_statuses: BTreeMap<String, FeatureStatus>,
}

impl FeatureMapAuditReport {
    /// Projects this audit into a canonical [`HealthReport`] for CLI display and the advisory
    /// `builtin:feature_map_audit` health suite.
    pub fn to_health_report(&self, suite_id: &str) -> HealthReport {
        let has_error = self
            .findings
            .iter()
            .any(|f| f.gap_kind.severity() == HealthSeverity::Error);
        let status = if has_error {
            HealthStatus::Fail
        } else if !self.findings.is_empty() {
            HealthStatus::Warn
        } else {
            HealthStatus::Pass
        };
        let c = &self.counts;
        let metric =
            |id: &str, label: &str, val: usize, dir: MetricDirection, target: Option<f64>| {
                HealthMetric {
                    id: id.to_string(),
                    label: label.to_string(),
                    description: None,
                    value: val as f64,
                    unit: "count".to_string(),
                    direction: dir,
                    baseline: None,
                    target,
                }
            };
        let metrics = vec![
            metric(
                "total_features",
                "Tracked features",
                c.total_features,
                MetricDirection::Up,
                None,
            ),
            metric(
                "verified_implemented",
                "Verified implemented features",
                c.verified_implemented,
                MetricDirection::Up,
                None,
            ),
            metric(
                "stale_path_findings",
                "Stale path findings",
                c.stale_path_findings,
                MetricDirection::Down,
                Some(0.0),
            ),
            metric(
                "missing_test_layer_findings",
                "Missing test-layer findings",
                c.missing_test_layer_findings,
                MetricDirection::Down,
                Some(0.0),
            ),
            metric(
                "status_gap_findings",
                "Status gap findings",
                c.status_gap_findings,
                MetricDirection::Down,
                Some(0.0),
            ),
            metric(
                "total_findings",
                "Total feature-map findings",
                c.total_findings,
                MetricDirection::Down,
                Some(0.0),
            ),
        ];
        let violations = self
            .findings
            .iter()
            .map(|f| HealthViolation {
                fingerprint: f.revision_fingerprint.clone(),
                gate_id: format!("feature_map:{}", f.gap_kind.as_str()),
                severity: f.gap_kind.severity(),
                summary: f.title.clone(),
                path: f.manifest_path.clone(),
                line: None,
                detail: f.body.clone(),
            })
            .collect();
        HealthReport {
            schema_version: HEALTH_REPORT_SCHEMA_VERSION,
            suite_id: suite_id.to_string(),
            kind: FEATURE_MAP_AUDIT_KIND.to_string(),
            status,
            description: Some(
                "Deterministic Feature Map status, test-layer coverage, and path-staleness audit."
                    .to_string(),
            ),
            revision: None,
            metrics,
            violations,
        }
    }
}

/// Options for locating and auditing Feature Map manifests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeatureMapAuditOptions {
    pub repo_root: Option<PathBuf>,
    pub manifest_path: PathBuf,
    pub overlay_paths: Vec<PathBuf>,
}

impl Default for FeatureMapAuditOptions {
    fn default() -> Self {
        Self {
            repo_root: None,
            manifest_path: PathBuf::from(DEFAULT_FEATURE_MAP_MANIFEST),
            overlay_paths: Vec::new(),
        }
    }
}

impl FeatureMapAuditOptions {
    /// Parses trailing arguments for `check_cmd = ["builtin:feature_map_audit", ...]`.
    pub fn parse_builtin_args(suite_id: &str, args: &[String]) -> Result<Self, String> {
        let mut opts = Self::default();
        let mut i = 0;
        while i < args.len() {
            let flag = args[i].as_str();
            let next_val = |idx: usize| -> Result<&str, String> {
                args.get(idx)
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        format!(
                            "suite '{suite_id}': {BUILTIN_FEATURE_MAP_AUDIT_CMD} flag '{flag}' requires a non-empty value"
                        )
                    })
            };
            match flag {
                "--manifest" => {
                    opts.manifest_path = PathBuf::from(next_val(i + 1)?);
                    i += 2;
                }
                "--overlay" => {
                    opts.overlay_paths.push(PathBuf::from(next_val(i + 1)?));
                    i += 2;
                }
                "--root" => {
                    opts.repo_root = Some(PathBuf::from(next_val(i + 1)?));
                    i += 2;
                }
                other => {
                    return Err(format!(
                        "suite '{suite_id}': unsupported {BUILTIN_FEATURE_MAP_AUDIT_CMD} argument '{other}' (expected --manifest, --overlay, or --root)"
                    ));
                }
            }
        }
        Ok(opts)
    }
}

/// Returns `true` when `check_cmd` invokes the in-process `builtin:feature_map_audit` suite.
pub fn is_builtin_feature_map_audit_cmd(check_cmd: &[String]) -> bool {
    check_cmd
        .first()
        .is_some_and(|c| c.trim() == BUILTIN_FEATURE_MAP_AUDIT_CMD)
}

/// Returns `true` when `binding` was emitted by a `feature_map` source.
pub fn is_feature_map_binding(binding: &FlywheelBinding) -> bool {
    matches!(
        &binding.item_kind,
        SourceItemKind::Custom(raw) if raw.eq_ignore_ascii_case(FEATURE_MAP_ITEM_KIND)
    ) || binding
        .metadata
        .get("source_kind")
        .and_then(Value::as_str)
        .is_some_and(|k| k.eq_ignore_ascii_case(SOURCE_KIND_FEATURE_MAP))
}

/// Stable `source_item_id` (`<feature_id>:<gap_kind>`).
pub fn feature_map_item_id(feature_id: &str, gap_kind: FeatureGapKind) -> String {
    format!("{feature_id}:{}", gap_kind.as_str())
}

/// Stable `dedup_key` (`feature_map:<feature_id>:<gap_kind>`).
pub fn feature_map_dedup_key(feature_id: &str, gap_kind: FeatureGapKind) -> String {
    format!(
        "{SOURCE_KIND_FEATURE_MAP}:{feature_id}:{}",
        gap_kind.as_str()
    )
}

/// Parses and strictly validates a Feature Map TOML string.
pub fn parse_feature_map_str(raw: &str, label: &str) -> Result<FeatureMapManifest, String> {
    let manifest: FeatureMapManifest =
        parse_toml_str(raw).map_err(|e| format!("feature map '{label}': {e}"))?;
    validate_feature_map(&manifest, label)?;
    Ok(manifest)
}

/// Validates schema invariants on a parsed [`FeatureMapManifest`] without touching the filesystem.
pub fn validate_feature_map(manifest: &FeatureMapManifest, label: &str) -> Result<(), String> {
    if manifest.schema_version != FEATURE_MAP_SCHEMA_VERSION {
        return Err(format!(
            "feature map '{label}': unsupported schema_version {} (expected {FEATURE_MAP_SCHEMA_VERSION})",
            manifest.schema_version
        ));
    }
    let mut seen = BTreeSet::new();
    for entry in &manifest.feature {
        validate_feature_id(&entry.id, label)?;
        if !seen.insert(entry.id.as_str()) {
            return Err(format!(
                "feature map '{label}': duplicate feature id '{}'",
                entry.id
            ));
        }
        if entry.title.trim().is_empty() {
            return Err(format!(
                "feature map '{label}': feature '{}' title must not be empty",
                entry.id
            ));
        }
        if entry.priority > MAX_PRIORITY {
            return Err(format!(
                "feature map '{label}': feature '{}' priority {} out of range (expected 0..={MAX_PRIORITY})",
                entry.id, entry.priority
            ));
        }
        if entry.paths.is_empty() {
            return Err(format!(
                "feature map '{label}': feature '{}' paths must not be empty",
                entry.id
            ));
        }
        for p in &entry.paths {
            validate_repo_rel_path(p, label, &entry.id, "paths")?;
        }
        if let Some(ref owner) = entry.owner_ref {
            if owner.trim().is_empty() {
                return Err(format!(
                    "feature map '{label}': feature '{}' owner_ref must not be blank",
                    entry.id
                ));
            }
        }
        if let Some(ref route) = entry.route {
            validate_route(route, label, &entry.id)?;
        }
        for (layer_name, spec) in entry.test_layers.iter() {
            if let TestLayerSpec::Paths(paths) = spec {
                if paths.is_empty() {
                    return Err(format!(
                        "feature map '{label}': feature '{}' test_layers.{layer_name} must not be empty",
                        entry.id
                    ));
                }
                for p in paths {
                    validate_repo_rel_path(p, label, &entry.id, layer_name)?;
                }
            }
        }
        if entry.status != FeatureStatus::Deprecated {
            if entry.category == FeatureCategory::Package
                && entry.test_layers.l1_unit == TestLayerSpec::NotApplicable
            {
                return Err(format!(
                    "feature map '{label}': package feature '{}' cannot set test_layers.l1_unit = \"na\" (use \"missing\" or test paths)",
                    entry.id
                ));
            }
            if matches!(
                entry.category,
                FeatureCategory::UiPage | FeatureCategory::MobileView
            ) && entry.test_layers.l2_ui == TestLayerSpec::NotApplicable
            {
                return Err(format!(
                    "feature map '{label}': {} feature '{}' cannot set test_layers.l2_ui = \"na\" (use \"missing\" or test paths)",
                    entry.category.as_str(),
                    entry.id
                ));
            }
            let has_notes = entry.notes.as_deref().is_some_and(|n| !n.trim().is_empty());
            if matches!(entry.surface, FeatureSurface::Web | FeatureSurface::Mobile)
                && entry.test_layers.l2_ui == TestLayerSpec::NotApplicable
                && !has_notes
            {
                return Err(format!(
                    "feature map '{label}': {} feature '{}' setting test_layers.l2_ui = \"na\" requires non-empty notes explaining why",
                    entry.surface.as_str(),
                    entry.id
                ));
            }
        }
    }
    Ok(())
}

fn validate_feature_id(id: &str, label: &str) -> Result<(), String> {
    let bytes = id.as_bytes();
    let valid = !bytes.is_empty()
        && bytes.len() <= MAX_FEATURE_ID_LEN
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes.iter().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        });
    if !valid {
        return Err(format!(
            "feature map '{label}': invalid feature id '{id}' (expected [a-z0-9][a-z0-9._-]*, max {MAX_FEATURE_ID_LEN} bytes)"
        ));
    }
    Ok(())
}

fn validate_repo_rel_path(raw: &str, label: &str, id: &str, field: &str) -> Result<(), String> {
    if raw.is_empty()
        || raw.trim() != raw
        || raw.contains('\0')
        || raw.contains('\\')
        || raw.starts_with('/')
        || raw.ends_with('/')
        || raw.contains("//")
    {
        return Err(format!(
            "feature map '{label}': feature '{id}' {field} contains invalid repo-relative path '{raw}'"
        ));
    }
    let mut count = 0usize;
    for comp in Path::new(raw).components() {
        if !matches!(comp, Component::Normal(_)) {
            return Err(format!(
                "feature map '{label}': feature '{id}' {field} path '{raw}' must not contain '.' or '..' or root prefixes"
            ));
        }
        count += 1;
    }
    if count == 0 {
        return Err(format!(
            "feature map '{label}': feature '{id}' {field} path must not be empty"
        ));
    }
    Ok(())
}

fn validate_route(route: &str, label: &str, id: &str) -> Result<(), String> {
    if !route.starts_with('/')
        || route.starts_with("//")
        || route.contains('\\')
        || route.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(format!(
            "feature map '{label}': feature '{id}' route '{route}' must be a safe relative path starting with '/' (not '//')"
        ));
    }
    let path_part = route.split(['?', '#']).next().unwrap_or("");
    if path_part.split('/').any(|seg| seg == "..") {
        return Err(format!(
            "feature map '{label}': feature '{id}' route '{route}' must not contain '..'"
        ));
    }
    Ok(())
}

fn read_bounded_utf8(path: &Path, label: &str) -> Result<String, String> {
    let meta = std::fs::metadata(path).map_err(|e| {
        format!(
            "feature map '{label}': failed to stat '{}': {e}",
            path.display()
        )
    })?;
    if !meta.is_file() {
        return Err(format!(
            "feature map '{label}': '{}' is not a regular file",
            path.display()
        ));
    }
    if meta.len() > MAX_FEATURE_MAP_BYTES {
        return Err(format!(
            "feature map '{label}': '{}' is {} bytes (exceeds {MAX_FEATURE_MAP_BYTES} byte limit)",
            path.display(),
            meta.len()
        ));
    }
    let file = File::open(path).map_err(|e| {
        format!(
            "feature map '{label}': failed to open '{}': {e}",
            path.display()
        )
    })?;
    let mut buf = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    file.take(MAX_FEATURE_MAP_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| {
            format!(
                "feature map '{label}': failed to read '{}': {e}",
                path.display()
            )
        })?;
    if (buf.len() as u64) > MAX_FEATURE_MAP_BYTES {
        return Err(format!(
            "feature map '{label}': '{}' exceeds {MAX_FEATURE_MAP_BYTES} byte limit",
            path.display()
        ));
    }
    String::from_utf8(buf).map_err(|e| format!("feature map '{label}': invalid UTF-8: {e}"))
}

fn resolve_manifest_path(repo_root: &Path, raw: &Path) -> (PathBuf, String) {
    if raw.is_absolute() {
        let label = raw
            .strip_prefix(repo_root)
            .unwrap_or(raw)
            .to_string_lossy()
            .replace('\\', "/");
        (raw.to_path_buf(), label)
    } else {
        let label = raw.to_string_lossy().replace('\\', "/");
        (repo_root.join(raw), label)
    }
}

/// Loads and validates a base Feature Map manifest plus zero or more overlay manifests, rejecting
/// duplicate feature IDs across files.
pub fn load_feature_map(
    repo_root: &Path,
    manifest_path: &Path,
    overlay_paths: &[PathBuf],
) -> Result<(Vec<String>, Vec<LoadedFeatureEntry>), String> {
    let mut labels = Vec::with_capacity(1 + overlay_paths.len());
    let mut entries = Vec::new();
    let mut seen_ids: BTreeMap<String, String> = BTreeMap::new();
    for raw_path in std::iter::once(manifest_path).chain(overlay_paths.iter().map(PathBuf::as_path))
    {
        let (full, label) = resolve_manifest_path(repo_root, raw_path);
        let text = read_bounded_utf8(&full, &label)?;
        let manifest = parse_feature_map_str(&text, &label)?;
        for entry in manifest.feature {
            if let Some(prev) = seen_ids.insert(entry.id.clone(), label.clone()) {
                return Err(format!(
                    "feature map '{label}': duplicate feature id '{}' (already declared in '{prev}')",
                    entry.id
                ));
            }
            entries.push(LoadedFeatureEntry {
                manifest_path: label.clone(),
                entry,
            });
        }
        labels.push(label);
    }
    entries.sort_by(|a, b| a.entry.id.cmp(&b.entry.id));
    Ok((labels, entries))
}

/// Loads, validates, and audits a Feature Map manifest (plus optional overlays) against `repo_root`.
pub fn load_and_audit_feature_map(
    repo_root: &Path,
    manifest_path: &Path,
    overlay_paths: &[PathBuf],
) -> Result<FeatureMapAuditReport, String> {
    let (labels, entries) = load_feature_map(repo_root, manifest_path, overlay_paths)?;
    Ok(audit_loaded_feature_map(repo_root, labels, &entries))
}

fn repo_path_exists(repo_root: &Path, canon_root: Option<&Path>, rel: &str) -> bool {
    let candidate = repo_root.join(rel);
    if std::fs::metadata(&candidate).is_err() {
        return false;
    }
    match (canon_root, std::fs::canonicalize(&candidate)) {
        (Some(root), Ok(target)) => target.starts_with(root),
        (Some(_), Err(_)) => false,
        (None, _) => true,
    }
}

struct FindingDraft<'a> {
    loaded: &'a LoadedFeatureEntry,
    gap_kind: FeatureGapKind,
    title: String,
    body: String,
    stale_paths: Vec<String>,
    missing_layers: Vec<String>,
}

fn build_finding(draft: FindingDraft<'_>) -> FeatureMapFinding {
    let e = &draft.loaded.entry;
    let source_item_id = feature_map_item_id(&e.id, draft.gap_kind);
    let dedup_key = feature_map_dedup_key(&e.id, draft.gap_kind);
    let manifest_ref = format!("{}#{}", draft.loaded.manifest_path, e.id);
    let mut finding = FeatureMapFinding {
        source_item_id,
        dedup_key,
        feature_id: e.id.clone(),
        feature_title: e.title.clone(),
        surface: e.surface,
        category: e.category,
        tier: e.tier,
        status: e.status,
        gap_kind: draft.gap_kind,
        priority: draft.gap_kind.effective_priority(e.priority),
        title: draft.title,
        body: draft.body,
        manifest_path: draft.loaded.manifest_path.clone(),
        manifest_ref,
        paths: e.paths.clone(),
        stale_paths: draft.stale_paths,
        missing_layers: draft.missing_layers,
        owner_ref: e.owner_ref.clone(),
        route: e.route.clone(),
        test_layers: e.test_layers.clone(),
        revision_fingerprint: String::new(),
    };
    let canonical = json!({
        "dedup_key": finding.dedup_key,
        "title": finding.title,
        "body": finding.body,
        "priority": finding.priority,
        "labels": finding.labels(),
        "file_scopes": finding.file_scopes(),
        "metadata": finding.metadata_value(),
    });
    let mut hasher = Sha256::new();
    hasher.update(canonical.to_string().as_bytes());
    finding.revision_fingerprint = format!("sha256:{:x}", hasher.finalize());
    finding
}

fn append_notes(mut body: String, notes: Option<&str>) -> String {
    if let Some(note) = notes.map(str::trim).filter(|n| !n.is_empty()) {
        body.push_str("\n\nNotes: ");
        body.push_str(note);
    }
    body
}

/// Deterministically audits pre-validated Feature Map entries against `repo_root`.
pub fn audit_loaded_feature_map(
    repo_root: &Path,
    manifests: Vec<String>,
    entries: &[LoadedFeatureEntry],
) -> FeatureMapAuditReport {
    let canon_root = std::fs::canonicalize(repo_root).ok();
    let mut path_cache: BTreeMap<String, bool> = BTreeMap::new();
    let mut exists = |rel: &str| -> bool {
        if let Some(&cached) = path_cache.get(rel) {
            return cached;
        }
        let ok = repo_path_exists(repo_root, canon_root.as_deref(), rel);
        path_cache.insert(rel.to_string(), ok);
        ok
    };

    let mut sorted: Vec<&LoadedFeatureEntry> = entries.iter().collect();
    sorted.sort_by(|a, b| a.entry.id.cmp(&b.entry.id));

    let mut counts = FeatureMapCounts {
        total_features: sorted.len(),
        ..FeatureMapCounts::default()
    };
    let mut findings = Vec::new();
    let mut entry_statuses = BTreeMap::new();

    for loaded in sorted {
        let e = &loaded.entry;
        entry_statuses.insert(e.id.clone(), e.status);
        match e.status {
            FeatureStatus::Implemented => counts.implemented += 1,
            FeatureStatus::Partial => counts.partial += 1,
            FeatureStatus::Degraded => counts.degraded += 1,
            FeatureStatus::Planned => counts.planned += 1,
            FeatureStatus::Deprecated => counts.deprecated += 1,
        }

        let before = findings.len();
        let mut stale = BTreeSet::new();
        for p in &e.paths {
            if !exists(p) {
                stale.insert(p.clone());
            }
        }
        let mut missing_layers = Vec::new();
        for (layer_name, spec) in e.test_layers.iter() {
            match spec {
                TestLayerSpec::Missing => missing_layers.push(layer_name.to_string()),
                TestLayerSpec::NotApplicable => {}
                TestLayerSpec::Paths(paths) => {
                    let mut any_exists = false;
                    for p in paths {
                        if exists(p) {
                            any_exists = true;
                        } else {
                            stale.insert(p.clone());
                        }
                    }
                    if !any_exists {
                        missing_layers.push(layer_name.to_string());
                    }
                }
            }
        }

        let mref = format!("{}#{}", loaded.manifest_path, e.id);
        if !stale.is_empty() {
            let stale_paths: Vec<String> = stale.into_iter().collect();
            let title = format!("Feature map stale path: {} ({})", e.id, e.title);
            let body = append_notes(
                format!(
                    "Feature `{}` ({}, surface `{}`, status `{}`) references {} missing or out-of-root path(s): {}. Update or remove the drifted reference in `{}`.",
                    e.id,
                    e.title,
                    e.surface.as_str(),
                    e.status.as_str(),
                    stale_paths.len(),
                    stale_paths.join(", "),
                    mref,
                ),
                e.notes.as_deref(),
            );
            findings.push(build_finding(FindingDraft {
                loaded,
                gap_kind: FeatureGapKind::StalePath,
                title,
                body,
                stale_paths,
                missing_layers: Vec::new(),
            }));
            counts.stale_path_findings += 1;
        }

        let status_gap = match e.status {
            FeatureStatus::Degraded => Some(FeatureGapKind::StatusDegraded),
            FeatureStatus::Partial => Some(FeatureGapKind::StatusPartial),
            FeatureStatus::Planned => Some(FeatureGapKind::StatusPlanned),
            FeatureStatus::Implemented | FeatureStatus::Deprecated => None,
        };
        if let Some(gap_kind) = status_gap {
            let title = format!("Feature map {}: {} ({})", e.status.as_str(), e.id, e.title);
            let body = append_notes(
                format!(
                    "Feature `{}` ({}, surface `{}`, tier `{}`, P{}) is marked `{}` in `{}`. Paths: {}.",
                    e.id,
                    e.title,
                    e.surface.as_str(),
                    e.tier.as_str(),
                    e.priority,
                    e.status.as_str(),
                    mref,
                    e.paths.join(", "),
                ),
                e.notes.as_deref(),
            );
            findings.push(build_finding(FindingDraft {
                loaded,
                gap_kind,
                title,
                body,
                stale_paths: Vec::new(),
                missing_layers: Vec::new(),
            }));
            counts.status_gap_findings += 1;
        }

        if matches!(
            e.status,
            FeatureStatus::Implemented | FeatureStatus::Partial | FeatureStatus::Degraded
        ) && !missing_layers.is_empty()
        {
            let title = format!(
                "Feature map missing test layer ({}): {} ({})",
                missing_layers.join(", "),
                e.id,
                e.title
            );
            let body = append_notes(
                format!(
                    "Feature `{}` ({}, surface `{}`, status `{}`) is missing verified test coverage for layer(s): {}. Entry: `{}`. Paths: {}.",
                    e.id,
                    e.title,
                    e.surface.as_str(),
                    e.status.as_str(),
                    missing_layers.join(", "),
                    mref,
                    e.paths.join(", "),
                ),
                e.notes.as_deref(),
            );
            findings.push(build_finding(FindingDraft {
                loaded,
                gap_kind: FeatureGapKind::MissingTestLayer,
                title,
                body,
                stale_paths: Vec::new(),
                missing_layers,
            }));
            counts.missing_test_layer_findings += 1;
        }

        if e.status == FeatureStatus::Implemented && findings.len() == before {
            counts.verified_implemented += 1;
        }
    }

    findings.sort_by(|a, b| {
        a.feature_id
            .cmp(&b.feature_id)
            .then_with(|| a.gap_kind.cmp(&b.gap_kind))
    });
    counts.total_findings = findings.len();

    FeatureMapAuditReport {
        manifests,
        counts,
        findings,
        entry_statuses,
    }
}

/// Counts returned by [`reconcile_feature_map_bindings`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeatureMapReconcileOutcome {
    pub resolved: usize,
    pub reopened: usize,
    pub resolves_edges_emitted: usize,
    pub resolved_binding_ids: Vec<String>,
    pub reopened_binding_ids: Vec<String>,
}

/// Options for an idempotent [`run_feature_map_sweep`].
#[derive(Clone, Debug)]
pub struct FeatureMapSweepOptions {
    pub source_id: String,
    pub repo_root: PathBuf,
    pub manifest_path: PathBuf,
    pub overlay_paths: Vec<PathBuf>,
    pub triage_mode: TriageMode,
    pub default_executor: Option<String>,
    pub dry_run: bool,
    pub now_ms: i64,
}

impl Default for FeatureMapSweepOptions {
    fn default() -> Self {
        Self {
            source_id: DEFAULT_FEATURE_MAP_SOURCE_ID.to_string(),
            repo_root: PathBuf::from("."),
            manifest_path: PathBuf::from(DEFAULT_FEATURE_MAP_MANIFEST),
            overlay_paths: Vec::new(),
            triage_mode: TriageMode::Manual,
            default_executor: None,
            dry_run: false,
            now_ms: 0,
        }
    }
}

/// Report returned by [`run_feature_map_sweep`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FeatureMapSweepReport {
    pub source_id: String,
    pub dry_run: bool,
    pub ingested: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub resolved: usize,
    pub reopened: usize,
    pub resolves_edges_emitted: usize,
    pub audit: FeatureMapAuditReport,
    pub health_report: HealthReport,
}

enum LinkedTaskState {
    Done(String),
    OtherTerminal,
    ActiveOrMissing,
}

fn inspect_linked_task(store: &dyn StoreBackend, exec_id: &str) -> Result<LinkedTaskState, String> {
    let Some(node) = store.node_get(exec_id)? else {
        return Ok(LinkedTaskState::ActiveOrMissing);
    };
    if !node.tags.iter().any(|t| t == "task") {
        return Ok(LinkedTaskState::ActiveOrMissing);
    }
    let status = node_task_status(&node);
    match status.as_str() {
        "done" => Ok(LinkedTaskState::Done(node.id)),
        "archived" | "cancelled" | "canceled" => Ok(LinkedTaskState::OtherTerminal),
        _ => Ok(LinkedTaskState::ActiveOrMissing),
    }
}

fn node_task_status(node: &Node) -> String {
    if let Some(s) = node
        .body
        .get("status")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return s.to_ascii_lowercase();
    }
    node.tags
        .iter()
        .find_map(|t| t.strip_prefix("status:"))
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default()
}

fn emit_task_resolves_edge_if_absent(
    store: &dyn StoreBackend,
    caller: &Caller,
    task_id: &str,
    binding_id: &str,
) -> Result<bool, String> {
    let dst = Handle::Node(binding_id.to_string());
    if !store
        .edge_list_kind(Some(task_id), Some(&dst.as_str()), Some(EDGE_KIND_RESOLVES))?
        .is_empty()
    {
        return Ok(false);
    }
    let ops = [CommitOp::PutEdge {
        actor: caller.principal.clone(),
        src: task_id.to_string(),
        dst,
        kind: Some(EDGE_KIND_RESOLVES.to_string()),
    }];
    store
        .commit_as(caller, &[], &ops)
        .map_err(|e| e.to_string())?;
    Ok(true)
}

fn resolve_reason_for(binding: &FlywheelBinding, audit: &FeatureMapAuditReport) -> &'static str {
    let fid = binding
        .metadata
        .get("feature_id")
        .and_then(Value::as_str)
        .or_else(|| binding.source_item_id.split_once(':').map(|(id, _)| id));
    match fid.and_then(|id| audit.entry_statuses.get(id)) {
        None => "feature_map_removed",
        Some(FeatureStatus::Deprecated) => "feature_map_deprecated",
        Some(_) => "feature_map_verified",
    }
}

/// Idempotently auto-resolves cleared `feature_map` bindings and auto-reopens previously
/// auto-resolved `feature_map` bindings whose gap has recurred.
///
/// Emits strictly zero Store commits when existing bindings already match `audit`.
pub fn reconcile_feature_map_bindings(
    store: &dyn StoreBackend,
    caller: &Caller,
    source_name: &str,
    audit: &FeatureMapAuditReport,
    now_ms: i64,
) -> Result<FeatureMapReconcileOutcome, String> {
    let active: BTreeMap<&str, &FeatureMapFinding> = audit
        .findings
        .iter()
        .map(|f| (f.source_item_id.as_str(), f))
        .collect();
    let mut outcome = FeatureMapReconcileOutcome::default();
    let system_actor = format!("{FEATURE_MAP_AUTHOR}:{source_name}");

    for (node, mut binding) in load_all_bindings(store)? {
        if binding.source_name != source_name || !is_feature_map_binding(&binding) {
            continue;
        }
        if matches!(binding.triage_state, TriageState::Rejected { .. }) {
            continue;
        }
        if let Some(finding) = active.get(binding.source_item_id.as_str()) {
            let was_auto_resolved = binding.execution_phase.is_terminal()
                && binding.metadata.get(META_FEATURE_MAP_RESOLVED) == Some(&Value::Bool(true));
            if !was_auto_resolved {
                continue;
            }
            let item = finding.to_source_item(source_name, now_ms);
            let prior_revision = (binding.revision_fingerprint != item.revision_fingerprint)
                .then(|| binding.revision_fingerprint.clone());
            binding.author = item.author;
            binding.trusted_author = item.trusted_author;
            binding.title = item.title;
            binding.body = item.body;
            binding.url = item.url;
            binding.labels = item.labels;
            binding.file_scopes = item.file_scopes;
            binding.priority = item.priority;
            binding.revision_fingerprint = item.revision_fingerprint;
            binding.head_sha = item.head_sha;
            binding.snapshot_id = item.snapshot_id;
            binding.metadata = item.metadata;
            binding.triage_state = TriageState::Pending {
                re_triage_reason: Some("recurred".to_string()),
                prior_revision,
            };
            binding.snoozed_until_ms = None;
            binding.execution_id = None;
            binding.execution_url = None;
            binding.intake_error = None;
            binding.execution_phase = ExecutionPhase::AwaitingTriage;
            binding.last_reported_phase = None;
            binding.landed_ref = None;
            binding.landed_reported = false;
            binding.pending_oss_commit = false;
            binding.updated_at_ms = now_ms;
            binding.triage_audit.push(TriageAuditEntry {
                action: "auto_reopen".to_string(),
                actor: system_actor.clone(),
                at_ms: now_ms,
                revision: binding.revision_fingerprint.clone(),
                executor: None,
                note: Some("feature_map_gap_recurred".to_string()),
                until_ms: None,
            });
            binding.normalize_intake_state(None);
            let trace = json!({
                "action": "auto_reopen",
                "actor": caller.principal,
                "binding_id": binding.binding_id,
                "source_name": binding.source_name,
                "source_item_id": binding.source_item_id,
                "dedup_key": binding.dedup_key,
                "reason": "feature_map_gap_recurred",
            });
            commit_binding_cas(
                store,
                caller,
                &binding,
                Some(node.version),
                Some((EVENT_TRACE_FLYWHEEL_TRIAGE, trace)),
            )?;
            outcome.reopened += 1;
            outcome.reopened_binding_ids.push(binding.binding_id);
            continue;
        }

        if binding.execution_phase.is_terminal() {
            // Converge a missing `resolves` edge if a prior run crashed after landing a
            // task-backed binding; no-op (0 commits) once the edge exists.
            if binding.metadata.get(META_FEATURE_MAP_RESOLVED) == Some(&Value::Bool(true)) {
                if let Some(exec_id) = binding
                    .execution_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    if let LinkedTaskState::Done(task_id) = inspect_linked_task(store, exec_id)? {
                        if emit_task_resolves_edge_if_absent(
                            store,
                            caller,
                            &task_id,
                            &binding.binding_id,
                        )? {
                            outcome.resolves_edges_emitted += 1;
                        }
                    }
                }
            }
            continue;
        }

        let resolving_task_id = match &binding.triage_state {
            TriageState::Pending { .. } | TriageState::Deferred { .. } => None,
            TriageState::Accepted { .. } if !binding.has_execution_id() => None,
            TriageState::Accepted { .. } => {
                let exec_id = binding.execution_id.as_deref().map(str::trim).unwrap_or("");
                match inspect_linked_task(store, exec_id)? {
                    LinkedTaskState::Done(task_id) => Some(task_id),
                    LinkedTaskState::OtherTerminal => None,
                    LinkedTaskState::ActiveOrMissing => continue,
                }
            }
            TriageState::Rejected { .. } => continue,
        };

        let reason = resolve_reason_for(&binding, audit);
        binding.execution_phase = ExecutionPhase::Landed;
        binding.landed_reported = true;
        binding.updated_at_ms = now_ms;
        binding.triage_audit.push(TriageAuditEntry {
            action: "auto_resolve".to_string(),
            actor: system_actor.clone(),
            at_ms: now_ms,
            revision: binding.revision_fingerprint.clone(),
            executor: None,
            note: Some(reason.to_string()),
            until_ms: None,
        });
        if !binding.metadata.is_object() {
            binding.metadata = Value::Object(Map::new());
        }
        if let Some(meta) = binding.metadata.as_object_mut() {
            meta.insert(META_FEATURE_MAP_RESOLVED.into(), Value::Bool(true));
            meta.insert("resolved_at_ms".into(), json!(now_ms));
            meta.insert(
                "auto_resolve_reason".into(),
                Value::String(reason.to_string()),
            );
        }
        binding.normalize_intake_state(None);
        let trace = json!({
            "action": "auto_resolve",
            "actor": caller.principal,
            "binding_id": binding.binding_id,
            "source_name": binding.source_name,
            "source_item_id": binding.source_item_id,
            "dedup_key": binding.dedup_key,
            "reason": reason,
        });
        commit_binding_cas(
            store,
            caller,
            &binding,
            Some(node.version),
            Some((EVENT_TRACE_FLYWHEEL_TRIAGE, trace)),
        )?;
        if let Some(task_id) = resolving_task_id {
            if emit_task_resolves_edge_if_absent(store, caller, &task_id, &binding.binding_id)? {
                outcome.resolves_edges_emitted += 1;
            }
        }
        outcome.resolved += 1;
        outcome.resolved_binding_ids.push(binding.binding_id);
    }

    Ok(outcome)
}

/// Runs a full Feature Map audit and, when `store` is supplied and `!opts.dry_run`, idempotently
/// ingests, updates, auto-reopens, and auto-resolves `flywheel_binding` signals.
pub fn run_feature_map_sweep(
    store: Option<&dyn StoreBackend>,
    caller: &Caller,
    opts: &FeatureMapSweepOptions,
) -> Result<FeatureMapSweepReport, String> {
    let source_id = crate::config::sanitize_slug("feature_map.source_id", &opts.source_id)?;
    let audit =
        load_and_audit_feature_map(&opts.repo_root, &opts.manifest_path, &opts.overlay_paths)?;
    let health_report = audit.to_health_report(FEATURE_MAP_AUDIT_SUITE_ID);
    let effective_dry_run = opts.dry_run || store.is_none();
    let Some(store) = store.filter(|_| !effective_dry_run) else {
        return Ok(FeatureMapSweepReport {
            source_id: source_id.to_string(),
            dry_run: true,
            ingested: 0,
            updated: 0,
            unchanged: 0,
            resolved: 0,
            reopened: 0,
            resolves_edges_emitted: 0,
            audit,
            health_report,
        });
    };

    let now_ms = if opts.now_ms > 0 {
        opts.now_ms
    } else {
        epoch_now_ms()
    };
    let rec = reconcile_feature_map_bindings(store, caller, source_id, &audit, now_ms)?;
    let reopened_set: BTreeSet<&str> = rec
        .reopened_binding_ids
        .iter()
        .map(String::as_str)
        .collect();
    let (mut ingested, mut updated, mut unchanged) = (0usize, 0usize, 0usize);

    for finding in &audit.findings {
        let item = finding.to_source_item(source_id, now_ms);
        let b_id = binding_node_id(&item.source_name, &item.source_item_id);
        if reopened_set.contains(b_id.as_str()) {
            continue;
        }
        match load_binding_node(store, &b_id)? {
            None => {
                let triage = FlywheelTriage::evaluate_initial(&opts.triage_mode, &item, now_ms);
                let binding = FlywheelBinding::from_source_item(
                    &item,
                    triage,
                    opts.default_executor.as_deref(),
                    now_ms,
                );
                commit_binding_cas(store, caller, &binding, None, None)?;
                ingested += 1;
            }
            Some((node, mut binding)) => {
                if binding.execution_phase.is_terminal() {
                    unchanged += 1;
                    continue;
                }
                let mut changed = FlywheelTriage::reconcile_item_update(
                    &mut binding,
                    &item,
                    &opts.triage_mode,
                    now_ms,
                );
                if binding.priority != item.priority {
                    binding.priority = item.priority;
                    binding.updated_at_ms = now_ms;
                    changed = true;
                }
                if changed {
                    commit_binding_cas(store, caller, &binding, Some(node.version), None)?;
                    updated += 1;
                } else {
                    unchanged += 1;
                }
            }
        }
    }

    Ok(FeatureMapSweepReport {
        source_id: source_id.to_string(),
        dry_run: false,
        ingested,
        updated,
        unchanged,
        resolved: rec.resolved,
        reopened: rec.reopened,
        resolves_edges_emitted: rec.resolves_edges_emitted,
        audit,
        health_report,
    })
}

/// First-class [`FlywheelSource`] adapter backed by a canonical Feature Map TOML manifest.
pub struct FeatureMapSource {
    cfg: FlywheelSourceConfig,
    repo_root: PathBuf,
    manifest_path: PathBuf,
    overlay_paths: Vec<PathBuf>,
}

impl FeatureMapSource {
    pub fn new(cfg: FlywheelSourceConfig) -> Result<Self, String> {
        let repo_root = cfg
            .repo_root
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let manifest_path = cfg
            .manifest_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_FEATURE_MAP_MANIFEST));
        let mut overlay_paths = Vec::with_capacity(cfg.overlay_paths.len());
        for raw in &cfg.overlay_paths {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(format!(
                    "invalid flywheel.sources['{}'].overlay_paths: entries must not be empty",
                    cfg.id.trim()
                ));
            }
            overlay_paths.push(PathBuf::from(trimmed));
        }
        Ok(Self {
            cfg,
            repo_root,
            manifest_path,
            overlay_paths,
        })
    }

    fn audit(&self) -> Result<FeatureMapAuditReport, String> {
        load_and_audit_feature_map(&self.repo_root, &self.manifest_path, &self.overlay_paths)
    }
}

impl FlywheelSource for FeatureMapSource {
    fn id(&self) -> &str {
        self.cfg.id.trim()
    }

    fn kind(&self) -> &str {
        SOURCE_KIND_FEATURE_MAP
    }

    fn triage_mode(&self) -> TriageMode {
        self.cfg.triage_mode()
    }

    fn default_executor(&self) -> Option<&str> {
        self.cfg
            .executor
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    fn await_oss_commit(&self) -> bool {
        false
    }

    fn poll<'a>(
        &'a self,
        _store: &'a dyn StoreBackend,
    ) -> ScopedFut<'a, Result<Vec<SourceItem>, String>> {
        Box::pin(async move {
            let audit = self.audit()?;
            let now_ms = epoch_now_ms();
            let src_id = self.id();
            Ok(audit
                .findings
                .iter()
                .map(|f| f.to_source_item(src_id, now_ms))
                .collect())
        })
    }

    fn prune_stale_bindings<'a>(
        &'a self,
        store: &'a dyn StoreBackend,
        caller: &'a Caller,
    ) -> ScopedFut<'a, Result<usize, String>> {
        Box::pin(async move {
            // Fail closed on missing/invalid manifest: never auto-resolve open bindings when
            // the manifest cannot be parsed.
            let audit = self.audit()?;
            let rec =
                reconcile_feature_map_bindings(store, caller, self.id(), &audit, epoch_now_ms())?;
            Ok(rec.resolved)
        })
    }

    fn report_progress<'a>(
        &'a self,
        _store: &'a dyn StoreBackend,
        _caller: &'a Caller,
        _binding: &'a FlywheelBinding,
        _phase: ExecutionPhase,
        _detail: Option<&'a str>,
    ) -> ScopedFut<'a, Result<bool, String>> {
        Box::pin(async { Ok(false) })
    }

    fn report_landed<'a>(
        &'a self,
        _store: &'a dyn StoreBackend,
        _caller: &'a Caller,
        _binding: &'a FlywheelBinding,
        _artifact: &'a LandedArtifact,
    ) -> ScopedFut<'a, Result<bool, String>> {
        Box::pin(async { Ok(false) })
    }
}
