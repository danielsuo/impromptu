//! Mobile direct-Store Tier-1 `imp.view@1` & generic `ac.move` fallback resolver
//! and zero-plugin `policy:graph_schema` JSON loader (`specs/packages.md` §§4.2, 4.4, 4.6 `FB-8`, `T-PKG-16`).

use impromptu_core::pkg::{
    has_proto_key, is_declarative_paradigm, is_proto_segment, PkgError, PkgErrorCode, TrustRing,
    UiBlockSpec, UiRepresentationOffer, UiSlot, PARADIGM_A2UI_V1, PARADIGM_DOC_V1,
    PARADIGM_FRAME_V1, PARADIGM_MARKDOWN_V1, PARADIGM_MCP_APP, PARADIGM_MODULE_V1,
    PARADIGM_VIEW_V1,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const MAX_AC_MOVE_PREVIEW_CHARS: usize = 240;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedProtocolRef {
    pub name: String,
    pub major: u16,
}

impl ParsedProtocolRef {
    pub fn canonical(&self) -> String {
        format!("{}@{}", self.name, self.major)
    }
}

/// Parses a strict `<name>@<major>` protocol reference (`specs/packages.md` §3.3).
pub fn parse_protocol_ref(raw: &str) -> Result<ParsedProtocolRef, String> {
    let trimmed = raw.trim();
    let Some((name, maj_raw)) = trimmed.split_once('@') else {
        return Err(format!("protocol_ref '{raw}' must match <name>@<major>"));
    };
    if name.is_empty()
        || name.chars().any(char::is_control)
        || is_proto_segment(name)
        || !name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err(format!("invalid protocol_ref name in '{raw}'"));
    }
    if maj_raw.is_empty() || (maj_raw.len() > 1 && maj_raw.starts_with('0')) {
        return Err(format!("invalid protocol_ref major version in '{raw}'"));
    }
    let major = maj_raw
        .parse::<u16>()
        .map_err(|_| format!("invalid protocol_ref major version in '{raw}'"))?;
    if major == 0 {
        return Err(format!("protocol_ref major version must be >= 1 in '{raw}'"));
    }
    Ok(ParsedProtocolRef {
        name: name.to_string(),
        major,
    })
}

/// Enforces `FB-8` (`specs/packages.md` §4.4): every `[slots.ui]` block with
/// `requires_tier1_fallback = true` (default whenever `protocol_refs` is non-empty)
/// MUST declare at least one Tier-1 declarative representation (`imp.view@1`,
/// `imp.doc@1`, `imp.markdown@1`, or `a2ui@1`).
pub fn validate_mobile_ui_slot(ui: &UiSlot, blocks: &[UiBlockSpec]) -> Result<(), PkgError> {
    for pref in &ui.protocol_refs {
        parse_protocol_ref(pref).map_err(|msg| {
            PkgError::at(PkgErrorCode::ManifestInvalid, "slots.ui.protocol_refs", msg)
        })?;
    }
    if !ui.effective_requires_tier1_fallback() {
        return Ok(());
    }
    for block in blocks {
        let has_tier1 = block
            .representations
            .iter()
            .any(|rep| is_declarative_paradigm(&rep.paradigm));
        if !has_tier1 {
            return Err(PkgError::at(
                PkgErrorCode::SlotViolation,
                "slots.ui.requires_tier1_fallback",
                format!(
                    "ui block '{}' requires at least one Tier-1 declarative representation (e.g. {PARADIGM_VIEW_V1})",
                    block.kind
                ),
            ));
        }
    }
    Ok(())
}

/// Lightweight summary of a `policy:graph_schema` JSON document parsed without
/// compiled-in `register_*_graph_schemas` dependencies (`FB-8`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyGraphSchemaSummary {
    pub enforce_registered_schemas: bool,
    pub require_non_empty_edge_kinds: bool,
    pub warn_only: bool,
    pub node_kinds: BTreeSet<String>,
    pub edge_kinds: BTreeSet<String>,
    pub isolated_edge_kinds: BTreeSet<String>,
}

/// Parses a `policy:graph_schema` JSON payload directly (no plugin crate links).
pub fn parse_policy_graph_schema_json(raw: &str) -> Result<PolicyGraphSchemaSummary, String> {
    let val: Value =
        serde_json::from_str(raw).map_err(|e| format!("parse policy:graph_schema JSON: {e}"))?;
    if has_proto_key(&val, 0) {
        return Err("policy:graph_schema JSON contains forbidden prototype key".into());
    }
    let obj = val
        .as_object()
        .ok_or_else(|| "policy:graph_schema JSON root must be an object".to_string())?;

    let mut node_kinds = BTreeSet::new();
    if let Some(nodes) = obj.get("nodes").and_then(Value::as_array) {
        for item in nodes {
            let kind = item
                .get("kind")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "policy:graph_schema node entry missing string 'kind'".to_string())?;
            node_kinds.insert(kind.to_string());
        }
    }
    let mut edge_kinds = BTreeSet::new();
    if let Some(edges) = obj.get("edges").and_then(Value::as_array) {
        for item in edges {
            let kind = item
                .get("kind")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "policy:graph_schema edge entry missing string 'kind'".to_string())?;
            edge_kinds.insert(kind.to_string());
        }
    }
    let isolated_edge_kinds = obj
        .get("isolated_edge_kinds")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    Ok(PolicyGraphSchemaSummary {
        enforce_registered_schemas: obj
            .get("enforce_registered_schemas")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        require_non_empty_edge_kinds: obj
            .get("require_non_empty_edge_kinds")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        warn_only: obj
            .get("warn_only")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        node_kinds,
        edge_kinds,
        isolated_edge_kinds,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum MobileRenderSurface {
    /// Connects directly to `imp state --http` (`DirectStoreAppCoordinator.swift`)
    /// with no `/api/frame/{cap}` host.
    DirectStore,
    /// Full Zone B web host (`WKWebView`), optionally supporting `/api/frame/{cap}`.
    ZoneBWebHost { server_supports_frames: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FallbackBannerCode {
    ProtocolVersionMismatch,
    DirectStoreTier1Fallback,
    UnsupportedInteractiveView,
    CorruptViewSpecFallback,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FallbackBanner {
    pub code: FallbackBannerCode,
    pub title: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_protocol_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supported_protocol_refs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcMoveTimelineEntry {
    pub node_id: String,
    pub scope_id: String,
    pub protocol_ref: String,
    pub move_kind: String,
    pub role: String,
    pub caller: String,
    pub timestamp_ms: i64,
    pub summary: String,
    pub payload_preview: String,
}

/// Extracts and chronologically sorts host-renderable `ac.move` timeline entries
/// from raw Store `Node` JSON records, rejecting prototype-polluted payloads.
pub fn build_ac_move_timeline_entries(
    nodes: &[Value],
    scope_id_filter: Option<&str>,
) -> Vec<AcMoveTimelineEntry> {
    let mut entries = Vec::new();
    for node in nodes {
        if has_proto_key(node, 0) {
            continue;
        }
        let kind = node.get("kind").and_then(Value::as_str).unwrap_or("");
        let has_ac_move_tag = node
            .get("tags")
            .and_then(Value::as_array)
            .is_some_and(|tags| tags.iter().any(|t| t.as_str() == Some("ac.move")));
        if kind != "ac.move" && !has_ac_move_tag {
            continue;
        }
        let body = node.get("body").unwrap_or(node);
        if has_proto_key(body, 0) {
            continue;
        }
        let scope_id = body
            .get("scope_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if let Some(expected_scope) = scope_id_filter.map(str::trim).filter(|s| !s.is_empty()) {
            if scope_id != expected_scope {
                continue;
            }
        }
        let node_id = node
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let protocol_ref = body
            .get("protocol_ref")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let move_kind = body
            .get("move_kind")
            .or_else(|| body.get("kind"))
            .and_then(Value::as_str)
            .unwrap_or("move")
            .to_string();
        let role = body
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("participant")
            .to_string();
        let caller = body
            .get("observed")
            .and_then(|o| o.get("caller"))
            .and_then(Value::as_str)
            .or_else(|| body.get("caller").and_then(Value::as_str))
            .unwrap_or("unknown")
            .to_string();
        let timestamp_ms = body
            .get("observed")
            .and_then(|o| o.get("record_time_ms"))
            .and_then(Value::as_i64)
            .or_else(|| node.get("created_at_ms").and_then(Value::as_i64))
            .or_else(|| body.get("timestamp_ms").and_then(Value::as_i64))
            .unwrap_or(0);
        let summary = body
            .get("summary")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("{move_kind} by {caller} ({role})"));
        let raw_payload = body
            .get("payload")
            .map(|p| p.to_string())
            .unwrap_or_else(|| "{}".to_string());
        let payload_preview = truncate_chars(&raw_payload, MAX_AC_MOVE_PREVIEW_CHARS);

        entries.push(AcMoveTimelineEntry {
            node_id,
            scope_id,
            protocol_ref,
            move_kind,
            role,
            caller,
            timestamp_ms,
            summary,
            payload_preview,
        });
    }
    entries.sort_by(|a, b| (a.timestamp_ms, &a.node_id).cmp(&(b.timestamp_ms, &b.node_id)));
    entries
}

fn truncate_chars(raw: &str, max_chars: usize) -> String {
    let mut chars = raw.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}...")
    } else {
        prefix
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MobileRenderRequest {
    pub surface: MobileRenderSurface,
    pub block: UiBlockSpec,
    #[serde(default)]
    pub protocol_refs: Vec<String>,
    #[serde(default)]
    pub requires_tier1_fallback: Option<bool>,
    #[serde(default)]
    pub scope_id: Option<String>,
    #[serde(default)]
    pub scope_protocol_ref: Option<String>,
    pub ring: TrustRing,
    #[serde(default)]
    pub tainted: bool,
    #[serde(default)]
    pub supported_module_kinds: BTreeSet<String>,
    #[serde(default)]
    pub seeded_view_classes: BTreeMap<String, Value>,
    #[serde(default)]
    pub ac_move_nodes: Vec<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "tier", rename_all = "snake_case")]
pub enum MobileRenderPlan {
    Tier3Module {
        block_kind: String,
        paradigm: String,
        entry: Option<String>,
    },
    Tier2Frame {
        block_kind: String,
        paradigm: String,
        entry: Option<String>,
    },
    Tier1Declarative {
        block_kind: String,
        paradigm: String,
        spec_ref: Option<String>,
        view_spec: Option<Value>,
        banner: Option<FallbackBanner>,
    },
    AcMoveTimelineInspector {
        block_kind: String,
        scope_id: Option<String>,
        banner: FallbackBanner,
        moves: Vec<AcMoveTimelineEntry>,
    },
    WebHostRequiredCard {
        block_kind: String,
        title: String,
        message: String,
        banner: FallbackBanner,
    },
}

fn check_protocol_compatibility(
    scope_protocol_ref: Option<&str>,
    supported_refs: &[String],
) -> Result<bool, String> {
    let Some(raw_scope_ref) = scope_protocol_ref.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(true);
    };
    let parsed_scope = parse_protocol_ref(raw_scope_ref)?;
    if supported_refs.is_empty() {
        return Ok(false);
    }
    for raw_sup in supported_refs {
        if let Ok(sup) = parse_protocol_ref(raw_sup) {
            if sup.name == parsed_scope.name && sup.major == parsed_scope.major {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn find_offer<'a>(
    offers: &'a [UiRepresentationOffer],
    paradigms: &[&str],
) -> Option<&'a UiRepresentationOffer> {
    for p in paradigms {
        if let Some(offer) = offers.iter().find(|o| o.paradigm == *p) {
            return Some(offer);
        }
    }
    None
}

fn lookup_valid_view_spec(
    block: &UiBlockSpec,
    offer: &UiRepresentationOffer,
    seeded_view_classes: &BTreeMap<String, Value>,
) -> Result<Option<Value>, String> {
    let candidates = [
        Some(block.kind.as_str()),
        offer.spec_ref.as_deref(),
    ];
    for key in candidates.into_iter().flatten() {
        if let Some(spec) = seeded_view_classes.get(key) {
            if has_proto_key(spec, 0) || !spec.is_object() {
                return Err(format!(
                    "view_class spec '{key}' failed prototype-key / object boundary check"
                ));
            }
            return Ok(Some(spec.clone()));
        }
    }
    Ok(None)
}

/// Deterministically resolves which UI tier a mobile/iOS client MUST render for a
/// package block (`specs/packages.md` §§4.2, 4.4, `FB-8`, `T-PKG-16`).
///
/// Guarantees:
/// - Never mounts `imp.frame@1` / `imp.module@1` when `scope.protocol_ref` major
///   version is incompatible or unrecognized.
/// - Never selects `imp.frame@1` in `MobileRenderSurface::DirectStore` mode.
/// - Never selects `imp.module@1` when tainted or outside `Ring1a | Ring1b`.
/// - Falls back cleanly to Tier-1 `imp.view@1` (or other declarative Tier-1 offer)
///   or a generic host-rendered `ac.move` timeline inspector with an explicit banner.
pub fn resolve_mobile_block_render(req: &MobileRenderRequest) -> MobileRenderPlan {
    let proto_compat = check_protocol_compatibility(
        req.scope_protocol_ref.as_deref(),
        &req.protocol_refs,
    );
    let protocol_compatible = matches!(proto_compat, Ok(true));
    let has_interactive_offer = req.block.representations.iter().any(|r| {
        matches!(
            r.paradigm.as_str(),
            PARADIGM_MODULE_V1 | PARADIGM_FRAME_V1 | PARADIGM_MCP_APP
        )
    });

    // 1. Tier-3 (`imp.module@1`): Ring1a/Ring1b untainted, protocol-compatible,
    //    and either WebHost or natively bundled/signed module kind.
    if protocol_compatible && !req.tainted && req.ring.allows_same_origin_module() {
        if let Some(module_offer) = find_offer(&req.block.representations, &[PARADIGM_MODULE_V1]) {
            let can_host_module = matches!(req.surface, MobileRenderSurface::ZoneBWebHost { .. })
                || req.supported_module_kinds.contains(&req.block.kind);
            if can_host_module {
                return MobileRenderPlan::Tier3Module {
                    block_kind: req.block.kind.clone(),
                    paradigm: module_offer.paradigm.clone(),
                    entry: module_offer.entry.clone(),
                };
            }
        }
    }

    // 2. Tier-2 (`imp.frame@1` / `mcp.app@2026-01-26`): untainted Ring1a..Ring3a,
    //    protocol-compatible, and WebHost with `/api/frame/{cap}` support only
    //    (NEVER in DirectStore mode).
    if protocol_compatible
        && !req.tainted
        && !matches!(req.ring, TrustRing::Ring0 | TrustRing::Ring3b)
        && matches!(
            req.surface,
            MobileRenderSurface::ZoneBWebHost {
                server_supports_frames: true
            }
        )
    {
        if let Some(frame_offer) =
            find_offer(&req.block.representations, &[PARADIGM_FRAME_V1, PARADIGM_MCP_APP])
        {
            return MobileRenderPlan::Tier2Frame {
                block_kind: req.block.kind.clone(),
                paradigm: frame_offer.paradigm.clone(),
                entry: frame_offer.entry.clone(),
            };
        }
    }

    // Build fallback banner if downgrading due to protocol mismatch or missing interactive host.
    let version_mismatch_banner = if !protocol_compatible {
        let scope_ref = req
            .scope_protocol_ref
            .as_deref()
            .unwrap_or("<unknown>")
            .to_string();
        Some(FallbackBanner {
            code: FallbackBannerCode::ProtocolVersionMismatch,
            title: "Protocol version fallback".into(),
            message: format!(
                "Scope protocol '{scope_ref}' is outside supported UI protocol_refs [{}]; showing safe declarative fallback.",
                req.protocol_refs.join(", ")
            ),
            scope_protocol_ref: req.scope_protocol_ref.clone(),
            supported_protocol_refs: req.protocol_refs.clone(),
        })
    } else {
        None
    };

    let direct_store_downgrade_banner = if has_interactive_offer
        && matches!(req.surface, MobileRenderSurface::DirectStore)
    {
        Some(FallbackBanner {
            code: FallbackBannerCode::DirectStoreTier1Fallback,
            title: "Direct-Store Tier-1 view".into(),
            message: format!(
                "Interactive view for '{}' requires a web host; rendering zero-JS Tier-1 view directly from Store.",
                req.block.kind
            ),
            scope_protocol_ref: req.scope_protocol_ref.clone(),
            supported_protocol_refs: req.protocol_refs.clone(),
        })
    } else {
        None
    };

    let moves = build_ac_move_timeline_entries(&req.ac_move_nodes, req.scope_id.as_deref());

    // 3. Tier-1 declarative fallback (`imp.view@1`, `imp.doc@1`, `imp.markdown@1`, `a2ui@1`).
    if let Some(tier1_offer) = find_offer(
        &req.block.representations,
        &[
            PARADIGM_VIEW_V1,
            PARADIGM_DOC_V1,
            PARADIGM_MARKDOWN_V1,
            PARADIGM_A2UI_V1,
        ],
    ) {
        match lookup_valid_view_spec(&req.block, tier1_offer, &req.seeded_view_classes) {
            Ok(Some(view_spec)) => {
                return MobileRenderPlan::Tier1Declarative {
                    block_kind: req.block.kind.clone(),
                    paradigm: tier1_offer.paradigm.clone(),
                    spec_ref: tier1_offer.spec_ref.clone(),
                    view_spec: Some(view_spec),
                    banner: version_mismatch_banner.or(direct_store_downgrade_banner),
                };
            }
            Ok(None) => {
                // If no hydrated view_class node is available and we have ac.move timeline
                // data (or a protocol mismatch), prefer the generic ac.move timeline inspector
                // unless a non-view_spec Tier-1 offer with spec_ref and compatible protocol applies.
                if version_mismatch_banner.is_none()
                    && moves.is_empty()
                    && (tier1_offer.spec_ref.is_some() || tier1_offer.paradigm != PARADIGM_VIEW_V1)
                {
                    return MobileRenderPlan::Tier1Declarative {
                        block_kind: req.block.kind.clone(),
                        paradigm: tier1_offer.paradigm.clone(),
                        spec_ref: tier1_offer.spec_ref.clone(),
                        view_spec: None,
                        banner: direct_store_downgrade_banner,
                    };
                }
            }
            Err(err) => {
                return MobileRenderPlan::AcMoveTimelineInspector {
                    block_kind: req.block.kind.clone(),
                    scope_id: req.scope_id.clone(),
                    banner: FallbackBanner {
                        code: FallbackBannerCode::CorruptViewSpecFallback,
                        title: "Declarative spec fallback".into(),
                        message: format!(
                            "Rejected unsafe or malformed ViewSpec ({err}); showing generic ac.move timeline inspector."
                        ),
                        scope_protocol_ref: req.scope_protocol_ref.clone(),
                        supported_protocol_refs: req.protocol_refs.clone(),
                    },
                    moves,
                };
            }
        }
    }

    // 4. Generic host-rendered fallback:
    //    - If `requires_tier1_fallback == false` and compatible and no `ac.move` scope/moves,
    //      display explicit "Open in web host for interactive view" card (`FB-8`).
    //    - Otherwise render the generic `ac.move` timeline inspector with explicit banner.
    let requires_tier1 = req
        .requires_tier1_fallback
        .unwrap_or(!req.protocol_refs.is_empty());
    if protocol_compatible
        && !requires_tier1
        && req.scope_id.is_none()
        && moves.is_empty()
        && has_interactive_offer
        && matches!(req.surface, MobileRenderSurface::DirectStore)
    {
        return MobileRenderPlan::WebHostRequiredCard {
            block_kind: req.block.kind.clone(),
            title: req.block.title.clone(),
            message: "Open in web host for interactive view".into(),
            banner: FallbackBanner {
                code: FallbackBannerCode::UnsupportedInteractiveView,
                title: "Web host required".into(),
                message: "Open in web host for interactive view".into(),
                scope_protocol_ref: req.scope_protocol_ref.clone(),
                supported_protocol_refs: req.protocol_refs.clone(),
            },
        };
    }

    let banner = version_mismatch_banner.unwrap_or_else(|| FallbackBanner {
        code: FallbackBannerCode::UnsupportedInteractiveView,
        title: "Generic ac.move timeline inspector".into(),
        message: format!(
            "No compatible Tier-1 ViewSpec available for '{}'; rendering generic ac.move timeline inspector.",
            req.block.kind
        ),
        scope_protocol_ref: req.scope_protocol_ref.clone(),
        supported_protocol_refs: req.protocol_refs.clone(),
    });

    MobileRenderPlan::AcMoveTimelineInspector {
        block_kind: req.block.kind.clone(),
        scope_id: req.scope_id.clone(),
        banner,
        moves,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_core::pkg::{UiBlockCapabilities, UiBlockCardinality, UiOfflineMode};
    use serde_json::json;

    fn sample_race_block(include_tier1: bool) -> UiBlockSpec {
        let mut representations = vec![UiRepresentationOffer {
            paradigm: PARADIGM_FRAME_V1.into(),
            min_version: 1,
            max_version: 1,
            required_features: vec![],
            optional_features: vec![],
            catalog_ids: vec![],
            display_modes: vec![],
            size_slots: vec![],
            offline: UiOfflineMode::OnlineOnly,
            entry: Some("ui/dist/board.js".into()),
            spec_ref: None,
            resource_uri: None,
        }];
        if include_tier1 {
            representations.insert(
                0,
                UiRepresentationOffer {
                    paradigm: PARADIGM_VIEW_V1.into(),
                    min_version: 1,
                    max_version: 1,
                    required_features: vec![],
                    optional_features: vec![],
                    catalog_ids: vec![],
                    display_modes: vec![],
                    size_slots: vec![],
                    offline: UiOfflineMode::Snapshot,
                    entry: None,
                    spec_ref: Some("ui/race.view.json".into()),
                    resource_uri: None,
                },
            );
        }
        UiBlockSpec {
            kind: "race.board".into(),
            title: "Race Board".into(),
            description: None,
            icon: None,
            cardinality: UiBlockCardinality::Multi,
            keep_alive_detached: false,
            drags: false,
            accepts: vec![],
            capabilities: UiBlockCapabilities::default(),
            params_schema: None,
            state_schema: None,
            representations,
            methods: vec![],
        }
    }

    #[test]
    fn validates_requires_tier1_fallback_when_protocol_refs_non_empty() {
        let ui = UiSlot {
            manifest: "ui/plugin.toml".into(),
            protocol_refs: vec!["race@1".into()],
            types_out: None,
            default_enabled: true,
            requires_tier1_fallback: None,
        };
        let err = validate_mobile_ui_slot(&ui, &[sample_race_block(false)]).unwrap_err();
        assert_eq!(err.code, PkgErrorCode::SlotViolation);
        validate_mobile_ui_slot(&ui, &[sample_race_block(true)]).unwrap();
    }

    #[test]
    fn parses_policy_graph_schema_json_without_plugin_crates() {
        let raw = r#"{
            "enforce_registered_schemas": true,
            "require_non_empty_edge_kinds": true,
            "warn_only": false,
            "isolated_edge_kinds": ["ac.derived_from"],
            "nodes": [{"kind": "ac.move"}, {"kind": "view_class"}],
            "edges": [{"kind": "ac.derived_from"}]
        }"#;
        let parsed = parse_policy_graph_schema_json(raw).unwrap();
        assert!(parsed.enforce_registered_schemas);
        assert!(parsed.node_kinds.contains("ac.move"));
        assert!(parsed.node_kinds.contains("view_class"));
        assert!(parsed.edge_kinds.contains("ac.derived_from"));
    }

    #[test]
    fn protocol_version_mismatch_never_mounts_frame_and_falls_back() {
        let mut views = BTreeMap::new();
        views.insert(
            "race.board".into(),
            json!({"v": 1, "title": "Race", "atoms": []}),
        );
        let plan = resolve_mobile_block_render(&MobileRenderRequest {
            surface: MobileRenderSurface::ZoneBWebHost {
                server_supports_frames: true,
            },
            block: sample_race_block(true),
            protocol_refs: vec!["race@1".into()],
            requires_tier1_fallback: Some(true),
            scope_id: Some("scope-1".into()),
            scope_protocol_ref: Some("race@2".into()),
            ring: TrustRing::Ring2,
            tainted: false,
            supported_module_kinds: BTreeSet::new(),
            seeded_view_classes: views,
            ac_move_nodes: vec![],
        });
        match plan {
            MobileRenderPlan::Tier1Declarative {
                paradigm, banner, ..
            } => {
                assert_eq!(paradigm, PARADIGM_VIEW_V1);
                let b = banner.expect("version mismatch banner");
                assert_eq!(b.code, FallbackBannerCode::ProtocolVersionMismatch);
                assert_eq!(b.scope_protocol_ref.as_deref(), Some("race@2"));
            }
            other => panic!("expected Tier1Declarative fallback, got {other:?}"),
        }
    }
}
