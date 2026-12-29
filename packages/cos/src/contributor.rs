//! Dynamic 3P `contract:cos_contributor@1` RPC discovery and read-only probe
//! boundary over `impromptu_core::rpc`.
//!
//! Dynamically discovered manifests pass the exact same fail-closed boundary as
//! static `cos.toml` sidecars: `Ring3b` (`E_TAINT_BLOCKED`) and `Ring0` are
//! rejected before invoking any RPC, only `door = "read"` is permitted,
//! `manifest_toml` is bounded to `<= 64 KiB`, `deny_unknown_fields` is strict,
//! and every loop must pass the reducible-graph validator.

use crate::catalog::{ContributorSource, ReconcileDiagnostic};
use crate::event::validate_key;
use crate::manifest::{
    discovery_status_for_ring, parse_and_validate_cos_manifest, ValidatedCosManifest,
};
use crate::{CosError, CosErrorCode, COS_MANIFEST_FILE, MAX_COS_MANIFEST_BYTES, MAX_TEXT_BYTES};
use impromptu_core::pkg::{has_proto_key, is_lower_sha256_hex, SlotKind, TrustRing};
use impromptu_core::rpc::{MethodSpec, RpcError, RpcPeer};
use impromptu_core::tool::DoorClass;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

/// Contract key declared under `[contracts] cos_contributor = 1`.
pub const COS_CONTRIBUTOR_CONTRACT: &str = "cos_contributor";
/// Supported major version of `contract:cos_contributor@1`.
pub const COS_CONTRIBUTOR_CONTRACT_VERSION: u32 = 1;
/// Canonical `[provides]` capability identifier.
pub const COS_CONTRIBUTOR_CAPABILITY: &str = "contract:cos_contributor@1";
/// Unary read-only RPC returning a contributor's `cos.toml` manifest.
pub const METHOD_COS_CONTRIBUTOR_LIST_DEFS: &str = "cos_contributor/list_defs";
/// Unary read-only RPC executing a zero-LLM contributor probe.
pub const METHOD_COS_CONTRIBUTOR_PROBE: &str = "cos_contributor/probe";
/// Default RPC timeout for `contract:cos_contributor@1` calls (5 s).
pub const DEFAULT_CONTRIBUTOR_RPC_TIMEOUT_MS: u64 = 5_000;
/// Hard ceiling on `contract:cos_contributor@1` RPC timeout (60 s).
pub const MAX_CONTRIBUTOR_RPC_TIMEOUT_MS: u64 = 60_000;
/// Maximum serialized JSON envelope bytes for a `list_defs` response (allows
/// JSON escaping around a `<= 64 KiB` raw `manifest_toml` string, which is then
/// strictly capped at [`MAX_COS_MANIFEST_BYTES`]).
const MAX_LIST_DEFS_ENVELOPE_BYTES: usize = MAX_COS_MANIFEST_BYTES * 2 + 1_024;
/// Maximum serialized JSON bytes for a `cos_contributor/probe` response `data`.
pub const MAX_CONTRIBUTOR_PROBE_BYTES: usize = MAX_COS_MANIFEST_BYTES;

fn default_contract_version() -> u32 {
    COS_CONTRIBUTOR_CONTRACT_VERSION
}

fn default_read_door() -> DoorClass {
    DoorClass::Read
}

/// Request payload for `cos_contributor/list_defs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CosContributorListDefsReq {
    #[serde(default = "default_contract_version")]
    pub contract_version: u32,
    #[serde(default = "default_read_door")]
    pub door: DoorClass,
}

impl Default for CosContributorListDefsReq {
    fn default() -> Self {
        Self {
            contract_version: COS_CONTRIBUTOR_CONTRACT_VERSION,
            door: DoorClass::Read,
        }
    }
}

/// Response payload for `cos_contributor/list_defs`.
///
/// Self-asserted trust rings and approval fields are intentionally omitted and
/// rejected by `deny_unknown_fields`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CosContributorListDefsResp {
    pub contract_version: u32,
    pub door: DoorClass,
    pub manifest_toml: String,
}

/// Request payload for `cos_contributor/probe` (`door = "read"` only).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CosContributorProbeReq {
    #[serde(default = "default_contract_version")]
    pub contract_version: u32,
    pub door: DoorClass,
    pub scope_id: String,
    pub loop_id: String,
    pub step_id: String,
    pub tool: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_key: Option<String>,
    #[serde(default)]
    pub params: Value,
}

/// Response payload for `cos_contributor/probe` (`door = "read"` only).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CosContributorProbeResp {
    pub contract_version: u32,
    pub door: DoorClass,
    pub ok: bool,
    #[serde(default)]
    pub data: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

/// Typed `core::rpc` [`MethodSpec`] catalog for `contract:cos_contributor@1`.
pub fn cos_contributor_methods() -> Vec<MethodSpec> {
    vec![
        MethodSpec::rpc::<CosContributorListDefsReq, CosContributorListDefsResp>(
            METHOD_COS_CONTRIBUTOR_LIST_DEFS,
        ),
        MethodSpec::rpc::<CosContributorProbeReq, CosContributorProbeResp>(
            METHOD_COS_CONTRIBUTOR_PROBE,
        ),
    ]
}

/// Returns `true` when `slot` may declare `[contracts] cos_contributor = 1`.
///
/// Allowed for v1 `plugin.toml` (`None`) and v2 `[slots.protocol]` or
/// `[[slots.tool]]`; rejected for `state`, `agent`, `ui`, and `skill` slots.
pub const fn is_allowed_contributor_slot(slot: Option<SlotKind>) -> bool {
    matches!(slot, None | Some(SlotKind::Protocol | SlotKind::Tool))
}

/// Host-supplied descriptor for one package exposing `contract:cos_contributor@1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynamicContributorSource {
    pub name: String,
    pub version: String,
    /// Server-derived trust ring (never self-asserted by the RPC response).
    pub ring: TrustRing,
    pub enabled: bool,
    pub contract_version: u32,
    /// Host-observed declared door for the contributor RPC (must be `Read`).
    pub declared_door: DoorClass,
    /// Declaring v2 slot (`None` for a v1 `plugin.toml` contributor).
    pub slot: Option<SlotKind>,
    /// RPC timeout in milliseconds (defaults to 5,000 ms, bounded `1..=60_000`).
    pub timeout_ms: u64,
    /// Optional host-verified lowercase SHA-256 seal for the returned manifest.
    pub expected_cos_sha256: Option<String>,
    /// Optional host-level verification failure; isolates fail-closed.
    pub verification_error: Option<String>,
}

impl DynamicContributorSource {
    /// Creates an enabled `contract:cos_contributor@1` descriptor with
    /// `door = "read"` and the 5 s default timeout.
    pub fn new(name: impl Into<String>, version: impl Into<String>, ring: TrustRing) -> Self {
        Self {
            name: name.into(),
            version: version.into(),
            ring,
            enabled: true,
            contract_version: COS_CONTRIBUTOR_CONTRACT_VERSION,
            declared_door: DoorClass::Read,
            slot: None,
            timeout_ms: DEFAULT_CONTRIBUTOR_RPC_TIMEOUT_MS,
            expected_cos_sha256: None,
            verification_error: None,
        }
    }

    pub(crate) fn to_contributor_source(&self) -> ContributorSource {
        ContributorSource {
            name: self.name.clone(),
            version: self.version.clone(),
            ring: self.ring,
            pkg_dir: None,
            enabled: self.enabled,
            expected_cos_sha256: self.expected_cos_sha256.clone(),
            verification_error: self.verification_error.clone(),
        }
    }
}

/// Validated manifest returned by a `contract:cos_contributor@1` peer.
///
/// Fields are private so callers cannot bypass
/// [`validate_dynamic_list_defs_response`] before passing into
/// [`crate::reconcile_catalog_with_discovery`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredContributor {
    pub(crate) source: ContributorSource,
    pub(crate) validated: ValidatedCosManifest,
    pub(crate) sha256: String,
}

impl DiscoveredContributor {
    pub fn source(&self) -> &ContributorSource {
        &self.source
    }

    pub fn validated(&self) -> &ValidatedCosManifest {
        &self.validated
    }

    pub fn sha256(&self) -> &str {
        &self.sha256
    }
}

/// Output of discovering a batch of `contract:cos_contributor@1` peers, ready
/// to feed into [`crate::reconcile_catalog_with_discovery`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContributorDiscoveryReport {
    pub contributors: Vec<DiscoveredContributor>,
    pub invalid_providers: BTreeSet<String>,
    pub diagnostics: Vec<ReconcileDiagnostic>,
}

/// Validates host-side descriptor invariants before sending any RPC.
pub fn validate_dynamic_contributor_source(
    src: &DynamicContributorSource,
) -> Result<Duration, CosError> {
    if let Some(ref err_msg) = src.verification_error {
        return Err(CosError::at(
            CosErrorCode::SealMismatch,
            &src.name,
            err_msg.clone(),
        ));
    }
    validate_key(&src.name, "contributor.name")?;
    // Reject Ring3b (E_TAINT_BLOCKED) and Ring0 before touching the peer.
    let _ = discovery_status_for_ring(src.ring)?;
    if src.contract_version != COS_CONTRIBUTOR_CONTRACT_VERSION {
        return Err(CosError::at(
            CosErrorCode::UnsupportedVersion,
            COS_CONTRIBUTOR_CAPABILITY,
            format!(
                "unsupported {COS_CONTRIBUTOR_CONTRACT} version {} (expected {COS_CONTRIBUTOR_CONTRACT_VERSION})",
                src.contract_version
            ),
        ));
    }
    if !is_allowed_contributor_slot(src.slot) {
        return Err(CosError::at(
            CosErrorCode::PolicyViolation,
            "contributor.slot",
            format!(
                "{COS_CONTRIBUTOR_CAPABILITY} may only be declared in protocol, tool, or v1 plugin manifests (got {:?})",
                src.slot
            ),
        ));
    }
    if src.declared_door != DoorClass::Read {
        return Err(CosError::at(
            CosErrorCode::PolicyViolation,
            "contributor.declared_door",
            format!(
                "{COS_CONTRIBUTOR_CAPABILITY} requires door = \"read\" (got \"{}\")",
                src.declared_door.as_str()
            ),
        ));
    }
    if !(1..=MAX_CONTRIBUTOR_RPC_TIMEOUT_MS).contains(&src.timeout_ms) {
        return Err(CosError::at(
            CosErrorCode::OutOfBounds,
            "contributor.timeout_ms",
            format!(
                "timeout_ms must be in 1..={MAX_CONTRIBUTOR_RPC_TIMEOUT_MS} (got {})",
                src.timeout_ms
            ),
        ));
    }
    if let Some(ref expected) = src.expected_cos_sha256 {
        if !is_lower_sha256_hex(expected) {
            return Err(CosError::at(
                CosErrorCode::SealMismatch,
                COS_MANIFEST_FILE,
                format!("expected_cos_sha256 '{expected}' must be 64 lowercase hex chars"),
            ));
        }
    }
    Ok(Duration::from_millis(src.timeout_ms))
}

/// Validates a raw `cos_contributor/list_defs` JSON result against the exact
/// same `<= 64 KiB`, `deny_unknown_fields`, `TrustRing`, provider-name,
/// reducible-graph, and optional SHA-256 seal boundary as static `cos.toml`.
pub fn validate_dynamic_list_defs_response(
    src: &DynamicContributorSource,
    raw_result: &Value,
) -> Result<DiscoveredContributor, CosError> {
    let _ = validate_dynamic_contributor_source(src)?;
    if has_proto_key(raw_result, 0) {
        return Err(CosError::at(
            CosErrorCode::PolicyViolation,
            METHOD_COS_CONTRIBUTOR_LIST_DEFS,
            "response contains forbidden prototype-pollution key",
        ));
    }
    let encoded_len = serde_json::to_vec(raw_result)
        .map_err(|err| {
            CosError::at(
                CosErrorCode::ParseError,
                METHOD_COS_CONTRIBUTOR_LIST_DEFS,
                err.to_string(),
            )
        })?
        .len();
    if encoded_len > MAX_LIST_DEFS_ENVELOPE_BYTES {
        return Err(CosError::at(
            CosErrorCode::ManifestTooLarge,
            METHOD_COS_CONTRIBUTOR_LIST_DEFS,
            format!(
                "RPC response ({encoded_len} bytes) exceeds maximum {MAX_LIST_DEFS_ENVELOPE_BYTES} bytes"
            ),
        ));
    }
    let resp: CosContributorListDefsResp =
        serde_json::from_value(raw_result.clone()).map_err(|err| {
            CosError::at(
                CosErrorCode::ParseError,
                METHOD_COS_CONTRIBUTOR_LIST_DEFS,
                err.to_string(),
            )
        })?;
    if resp.contract_version != COS_CONTRIBUTOR_CONTRACT_VERSION {
        return Err(CosError::at(
            CosErrorCode::UnsupportedVersion,
            METHOD_COS_CONTRIBUTOR_LIST_DEFS,
            format!(
                "response contract_version {} does not match {COS_CONTRIBUTOR_CONTRACT_VERSION}",
                resp.contract_version
            ),
        ));
    }
    if resp.door != DoorClass::Read {
        return Err(CosError::at(
            CosErrorCode::PolicyViolation,
            METHOD_COS_CONTRIBUTOR_LIST_DEFS,
            format!(
                "{METHOD_COS_CONTRIBUTOR_LIST_DEFS} requires door = \"read\" (got \"{}\")",
                resp.door.as_str()
            ),
        ));
    }
    let validated =
        parse_and_validate_cos_manifest(&resp.manifest_toml, src.ring, Some(&src.name))?;
    let sha256 = validated.provider_sha256.clone().ok_or_else(|| {
        CosError::at(
            CosErrorCode::SealMismatch,
            COS_MANIFEST_FILE,
            "validated dynamic manifest did not produce a provider_sha256 digest",
        )
    })?;
    if let Some(ref expected) = src.expected_cos_sha256 {
        if expected != &sha256 {
            return Err(CosError::at(
                CosErrorCode::SealMismatch,
                COS_MANIFEST_FILE,
                format!("dynamic manifest sha256 '{sha256}' does not match sealed '{expected}'"),
            ));
        }
    }
    Ok(DiscoveredContributor {
        source: src.to_contributor_source(),
        validated,
        sha256,
    })
}

/// Validates a `cos_contributor/probe` request before dispatch (`door = "read"`).
pub fn validate_probe_request(
    src: &DynamicContributorSource,
    req: &CosContributorProbeReq,
) -> Result<Duration, CosError> {
    let timeout = validate_dynamic_contributor_source(src)?;
    if req.contract_version != COS_CONTRIBUTOR_CONTRACT_VERSION {
        return Err(CosError::at(
            CosErrorCode::UnsupportedVersion,
            METHOD_COS_CONTRIBUTOR_PROBE,
            format!(
                "request contract_version {} does not match {COS_CONTRIBUTOR_CONTRACT_VERSION}",
                req.contract_version
            ),
        ));
    }
    if req.door != DoorClass::Read {
        return Err(CosError::at(
            CosErrorCode::PolicyViolation,
            METHOD_COS_CONTRIBUTOR_PROBE,
            format!(
                "{METHOD_COS_CONTRIBUTOR_PROBE} requires door = \"read\" (got \"{}\")",
                req.door.as_str()
            ),
        ));
    }
    validate_key(&req.scope_id, "probe.scope_id")?;
    validate_key(&req.loop_id, "probe.loop_id")?;
    validate_key(&req.step_id, "probe.step_id")?;
    validate_key(&req.tool, "probe.tool")?;
    if let Some(ref sk) = req.subject_key {
        validate_key(sk, "probe.subject_key")?;
    }
    if has_proto_key(&req.params, 0) {
        return Err(CosError::at(
            CosErrorCode::PolicyViolation,
            "probe.params",
            "probe params contain forbidden prototype-pollution key",
        ));
    }
    Ok(timeout)
}

/// Validates a raw `cos_contributor/probe` JSON response (`door = "read"`,
/// `<= 64 KiB` payload, `deny_unknown_fields`, no prototype-pollution keys).
pub fn validate_probe_response(raw_result: &Value) -> Result<CosContributorProbeResp, CosError> {
    if has_proto_key(raw_result, 0) {
        return Err(CosError::at(
            CosErrorCode::PolicyViolation,
            METHOD_COS_CONTRIBUTOR_PROBE,
            "probe response contains forbidden prototype-pollution key",
        ));
    }
    let encoded_len = serde_json::to_vec(raw_result)
        .map_err(|err| {
            CosError::at(
                CosErrorCode::ParseError,
                METHOD_COS_CONTRIBUTOR_PROBE,
                err.to_string(),
            )
        })?
        .len();
    if encoded_len > MAX_CONTRIBUTOR_PROBE_BYTES {
        return Err(CosError::at(
            CosErrorCode::ManifestTooLarge,
            METHOD_COS_CONTRIBUTOR_PROBE,
            format!(
                "probe response ({encoded_len} bytes) exceeds maximum {MAX_CONTRIBUTOR_PROBE_BYTES} bytes"
            ),
        ));
    }
    let resp: CosContributorProbeResp =
        serde_json::from_value(raw_result.clone()).map_err(|err| {
            CosError::at(
                CosErrorCode::ParseError,
                METHOD_COS_CONTRIBUTOR_PROBE,
                err.to_string(),
            )
        })?;
    if resp.contract_version != COS_CONTRIBUTOR_CONTRACT_VERSION {
        return Err(CosError::at(
            CosErrorCode::UnsupportedVersion,
            METHOD_COS_CONTRIBUTOR_PROBE,
            format!(
                "probe response contract_version {} does not match {COS_CONTRIBUTOR_CONTRACT_VERSION}",
                resp.contract_version
            ),
        ));
    }
    if resp.door != DoorClass::Read {
        return Err(CosError::at(
            CosErrorCode::PolicyViolation,
            METHOD_COS_CONTRIBUTOR_PROBE,
            format!(
                "{METHOD_COS_CONTRIBUTOR_PROBE} response requires door = \"read\" (got \"{}\")",
                resp.door.as_str()
            ),
        ));
    }
    if let Some(ref summary) = resp.summary {
        if summary.len() > MAX_TEXT_BYTES || summary.chars().any(char::is_control) {
            return Err(CosError::at(
                CosErrorCode::InvalidField,
                "probe.summary",
                format!("probe summary must be <= {MAX_TEXT_BYTES} bytes without control chars"),
            ));
        }
    }
    Ok(resp)
}

fn map_rpc_err(method: &str, err: RpcError) -> CosError {
    CosError::at(
        CosErrorCode::Io,
        method,
        format!("rpc error ({}): {}", err.code, err.message),
    )
}

fn encode_list_defs_params() -> Result<Value, CosError> {
    serde_json::to_value(CosContributorListDefsReq::default()).map_err(|err| {
        CosError::at(
            CosErrorCode::ParseError,
            METHOD_COS_CONTRIBUTOR_LIST_DEFS,
            err.to_string(),
        )
    })
}

/// Discovers and validates one `contract:cos_contributor@1` manifest over a
/// live [`RpcPeer`].
pub async fn discover_contributor_via_rpc(
    src: &DynamicContributorSource,
    peer: &RpcPeer,
) -> Result<DiscoveredContributor, CosError> {
    let timeout = validate_dynamic_contributor_source(src)?;
    let params = encode_list_defs_params()?;
    let raw = peer
        .call(METHOD_COS_CONTRIBUTOR_LIST_DEFS, params, Some(timeout), None)
        .await
        .map_err(|err| map_rpc_err(METHOD_COS_CONTRIBUTOR_LIST_DEFS, err))?;
    validate_dynamic_list_defs_response(src, &raw)
}

/// Invokes a bounded, read-only `cos_contributor/probe` call over a live [`RpcPeer`].
pub async fn probe_contributor_via_rpc(
    src: &DynamicContributorSource,
    peer: &RpcPeer,
    req: &CosContributorProbeReq,
) -> Result<CosContributorProbeResp, CosError> {
    let timeout = validate_probe_request(src, req)?;
    let params = serde_json::to_value(req).map_err(|err| {
        CosError::at(
            CosErrorCode::ParseError,
            METHOD_COS_CONTRIBUTOR_PROBE,
            err.to_string(),
        )
    })?;
    let raw = peer
        .call(METHOD_COS_CONTRIBUTOR_PROBE, params, Some(timeout), None)
        .await
        .map_err(|err| map_rpc_err(METHOD_COS_CONTRIBUTOR_PROBE, err))?;
    validate_probe_response(&raw)
}

/// Deterministically discovers a batch of dynamic contributors using a
/// caller-supplied synchronous RPC invoker, isolating duplicate, tainted,
/// invalid, or failing peers without blocking healthy contributors.
pub fn discover_contributors_with<F>(
    sources: &[DynamicContributorSource],
    mut invoke: F,
) -> ContributorDiscoveryReport
where
    F: FnMut(&DynamicContributorSource, &str, &Value, Duration) -> Result<Value, RpcError>,
{
    let mut report = ContributorDiscoveryReport::default();
    let mut by_name: BTreeMap<&str, &DynamicContributorSource> = BTreeMap::new();
    let mut duplicates: BTreeSet<String> = BTreeSet::new();
    for src in sources {
        if by_name.insert(src.name.as_str(), src).is_some() {
            duplicates.insert(src.name.clone());
        }
    }
    let params = match encode_list_defs_params() {
        Ok(p) => p,
        Err(error) => {
            for name in by_name.keys() {
                report.invalid_providers.insert((*name).to_string());
                report.diagnostics.push(ReconcileDiagnostic {
                    provider_pkg: (*name).to_string(),
                    error: error.clone(),
                });
            }
            return report;
        }
    };
    for (name, src) in by_name {
        if duplicates.contains(name) {
            report.invalid_providers.insert(name.to_string());
            report.diagnostics.push(ReconcileDiagnostic {
                provider_pkg: name.to_string(),
                error: CosError::at(
                    CosErrorCode::DuplicateId,
                    "dynamic_contributors",
                    format!("duplicate dynamic contributor entry for '{name}'"),
                ),
            });
            continue;
        }
        if !src.enabled {
            continue;
        }
        let outcome = validate_dynamic_contributor_source(src).and_then(|timeout| {
            let raw = invoke(src, METHOD_COS_CONTRIBUTOR_LIST_DEFS, &params, timeout)
                .map_err(|err| map_rpc_err(METHOD_COS_CONTRIBUTOR_LIST_DEFS, err))?;
            validate_dynamic_list_defs_response(src, &raw)
        });
        match outcome {
            Ok(found) => report.contributors.push(found),
            Err(error) => {
                report.invalid_providers.insert(name.to_string());
                report.diagnostics.push(ReconcileDiagnostic {
                    provider_pkg: name.to_string(),
                    error,
                });
            }
        }
    }
    report
}
