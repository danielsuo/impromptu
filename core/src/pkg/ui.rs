//! Pure `[slots.ui]` manifest types, prototype-pollution guards, trust-ring helpers,
//! and fail-closed `UiManifestValidator` hook (`specs/packages.md` §§2.6, 3.3, 3.6, `FB-1`).

use super::error::{PkgError, PkgErrorCode};
use crate::tool::DoorClass;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

pub const MAX_BLOCKS_PER_PLUGIN: usize = 64;
pub const MAX_PAGES_PER_PLUGIN: usize = 8;
pub const MAX_PARAMS_PER_PAGE: usize = 16;
pub const MAX_CAPABILITY_SCOPE_LEN: usize = 96;
pub const MAX_BLOCK_PATH_LEN: usize = 256;

pub const PARADIGM_MODULE_V1: &str = "imp.module@1";
pub const PARADIGM_FRAME_V1: &str = "imp.frame@1";
pub const PARADIGM_MCP_APP: &str = "mcp.app@2026-01-26";
pub const PARADIGM_DOC_V1: &str = "imp.doc@1";
pub const PARADIGM_VIEW_V1: &str = "imp.view@1";
pub const PARADIGM_MARKDOWN_V1: &str = "imp.markdown@1";
pub const PARADIGM_A2UI_V1: &str = "a2ui@1";

pub const SHELL_RESERVED_PAGE_IDS: &[&str] = &[
    "settings", "default", "omnibox", "feedback", "back", "thread", "empty",
];

pub const SHELL_RESERVED_SLASH_TRIGGERS: &[&str] = &[
    "back", "settings", "feedback", "theme", "focus", "contrast", "density", "motion", "layout",
    "swap", "float", "refresh", "reload",
];

pub const RESERVED_PARAM_KEYS: &[&str] = &["view", "layout", "token"];

/// All 13 JavaScript `Object.prototype` pollution keys blocked across package/UI identifiers and JSON specs.
pub const PROTO_POLLUTION_KEYS: &[&str] = &[
    "__proto__",
    "prototype",
    "constructor",
    "toString",
    "valueOf",
    "hasOwnProperty",
    "isPrototypeOf",
    "propertyIsEnumerable",
    "toLocaleString",
    "__defineGetter__",
    "__defineSetter__",
    "__lookupGetter__",
    "__lookupSetter__",
];

/// Returns `true` if `seg` is one of the 13 JavaScript `Object.prototype` pollution keys.
pub fn is_proto_segment(seg: &str) -> bool {
    PROTO_POLLUTION_KEYS.contains(&seg)
}

/// Returns `true` if `val` contains any of the 13 prototype-pollution keys or exceeds depth 24.
pub fn has_proto_key(val: &Value, depth: usize) -> bool {
    depth > 24
        || match val {
            Value::Object(m) => m
                .iter()
                .any(|(k, v)| is_proto_segment(k) || has_proto_key(v, depth + 1)),
            Value::Array(a) => a.iter().any(|v| has_proto_key(v, depth + 1)),
            _ => false,
        }
}

/// Server-assigned concentric trust ring (`specs/blocks.md` §6.1, `specs/packages.md` §3.1).
/// Never self-asserted by a manifest; `Default` is intentionally omitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum TrustRing {
    Ring0,
    Ring1a,
    Ring1b,
    Ring2,
    Ring3a,
    Ring3b,
}

impl TrustRing {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ring0 => "ring0",
            Self::Ring1a => "ring1a",
            Self::Ring1b => "ring1b",
            Self::Ring2 => "ring2",
            Self::Ring3a => "ring3a",
            Self::Ring3b => "ring3b",
        }
    }

    pub const fn browser_trust(self) -> BrowserTrust {
        match self {
            Self::Ring0 | Self::Ring1a | Self::Ring1b => BrowserTrust::FirstParty,
            Self::Ring2 | Self::Ring3a | Self::Ring3b => BrowserTrust::Sandboxed,
        }
    }

    pub const fn is_first_party_plugin(self) -> bool {
        matches!(self, Self::Ring1a | Self::Ring1b)
    }

    pub const fn allows_domain_blocks(self) -> bool {
        !matches!(self, Self::Ring0)
    }

    pub const fn allows_same_origin_module(self) -> bool {
        self.is_first_party_plugin()
    }

    pub const fn is_tainted_by_default(self) -> bool {
        matches!(self, Self::Ring3b)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum BrowserTrust {
    FirstParty,
    Sandboxed,
}

impl BrowserTrust {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FirstParty => "first-party",
            Self::Sandboxed => "sandboxed",
        }
    }
}

impl From<TrustRing> for BrowserTrust {
    fn from(ring: TrustRing) -> Self {
        ring.browser_trust()
    }
}

fn default_true() -> bool {
    true
}

/// `[slots.ui]` declaration inside `package.toml` (`specs/packages.md` §3.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UiSlot {
    pub manifest: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub protocol_refs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub types_out: Option<String>,
    #[serde(default = "default_true")]
    pub default_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires_tier1_fallback: Option<bool>,
}

impl UiSlot {
    pub fn effective_types_out(&self) -> &str {
        self.types_out.as_deref().unwrap_or("ui/types.gen.d.ts")
    }

    pub fn effective_requires_tier1_fallback(&self) -> bool {
        self.requires_tier1_fallback.unwrap_or(!self.protocol_refs.is_empty())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UiBlockCapabilities {
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reads: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writes: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tainted: Option<bool>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UiBlockCardinality {
    #[default]
    Multi,
    Singleton,
    SingletonPerTarget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UiDisplayMode {
    Pane,
    Inline,
    Float,
    Drawer,
    Fullscreen,
    Pip,
    Chrome,
    Glance,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UiSizeSlot {
    Sm,
    Md,
    Lg,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UiOfflineMode {
    Interactive,
    Snapshot,
    OnlineOnly,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UiRepresentationOffer {
    pub paradigm: String,
    pub min_version: u32,
    pub max_version: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_features: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub optional_features: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub catalog_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub display_modes: Vec<UiDisplayMode>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub size_slots: Vec<UiSizeSlot>,
    pub offline: UiOfflineMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_uri: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UiBlockMethodSpec {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub door: DoorClass,
    #[serde(default)]
    pub idempotent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
}

/// Pure `[slots.ui]` block manifest DTO (`[[ui.blocks]]`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UiBlockSpec {
    pub kind: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default)]
    pub cardinality: UiBlockCardinality,
    #[serde(default)]
    pub keep_alive_detached: bool,
    #[serde(default)]
    pub drags: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accepts: Vec<String>,
    #[serde(default)]
    pub capabilities: UiBlockCapabilities,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params_schema: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_schema: Option<Value>,
    #[serde(default)]
    pub representations: Vec<UiRepresentationOffer>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub methods: Vec<UiBlockMethodSpec>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum UiPageNav {
    #[default]
    Primary,
    Actions,
    None,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum UiPageMode {
    #[default]
    Module,
    Frame,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum UiPageLayout {
    #[default]
    Pane,
    Split,
}

/// Pure `[slots.ui]` page manifest DTO (`[[ui.pages]]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UiPageSpec {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub icon: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aria_label: Option<String>,
    #[serde(default)]
    pub nav: UiPageNav,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nav_order: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nav_widget: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_priority: Option<i32>,
    #[serde(default)]
    pub mode: UiPageMode,
    #[serde(default)]
    pub layout: UiPageLayout,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub widget: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail_widget: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_entry: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail_frame_entry: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail_param: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub param_defaults: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_param: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filter_params: Vec<String>,
    #[serde(default = "default_true")]
    pub keep_inactive_filters: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unwind_params: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slash_arg_param: Option<String>,
    #[serde(default = "default_true")]
    pub omnibox: bool,
    #[serde(default = "default_true")]
    pub focus: bool,
}

/// Fail-closed UI manifest and `ViewSpec` validator hook implemented by `ui/manifest`
/// and injected by `imp/` into `imp/src/pkg/` and `packages/views` (`specs/packages.md` §§2.6, 2.7).
pub trait UiManifestValidator: Send + Sync {
    fn validate_ui_blocks(
        &self,
        namespace: &str,
        ring: TrustRing,
        raw_plugin_toml: &str,
    ) -> Result<Vec<UiBlockSpec>, PkgError>;

    fn validate_ui_pages(
        &self,
        namespace: &str,
        ring: TrustRing,
        raw_plugin_toml: &str,
    ) -> Result<Vec<UiPageSpec>, PkgError>;

    fn validate_view_spec(&self, spec: &Value) -> Result<(), PkgError>;

    fn validate_view_spec_with_taint(&self, spec: &Value, _tainted: bool) -> Result<(), PkgError> {
        self.validate_view_spec(spec)
    }
}

/// Enforces fail-closed hook presence whenever a package populates `[slots.ui]`.
pub fn require_ui_manifest_validator(
    validator: Option<&dyn UiManifestValidator>,
) -> Result<&dyn UiManifestValidator, PkgError> {
    validator.ok_or_else(|| {
        PkgError::at(
            PkgErrorCode::SlotViolation,
            "slots.ui",
            "package populates [slots.ui] but no UiManifestValidator hook is wired",
        )
    })
}

pub fn plugin_block_prefix(plugin: &str) -> String {
    plugin.trim().to_ascii_lowercase().replace('-', "_")
}

pub fn is_valid_capability_scope(scope: &str) -> bool {
    if scope == "*" {
        return true;
    }
    let body = scope.strip_suffix(":*").unwrap_or(scope);
    !body.is_empty()
        && body.len() <= MAX_CAPABILITY_SCOPE_LEN
        && body
            .split([':', '.'])
            .all(|s| !s.is_empty() && !is_proto_segment(s))
        && body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
}

pub fn is_wildcard_scope(scope: &str) -> bool {
    scope == "*" || scope.ends_with(":*")
}

pub fn is_forbidden_sandboxed_capability(cap: &str) -> bool {
    matches!(cap, "agent.spawn" | "shell" | "plugin.action") || cap.ends_with(":*")
}

pub fn is_declarative_paradigm(paradigm: &str) -> bool {
    matches!(
        paradigm,
        PARADIGM_VIEW_V1 | PARADIGM_DOC_V1 | PARADIGM_MARKDOWN_V1 | PARADIGM_A2UI_V1
    )
}

pub fn requires_cold_online_only(paradigm: &str) -> bool {
    matches!(paradigm, PARADIGM_FRAME_V1 | PARADIGM_MCP_APP)
        || paradigm
            .split_once('@')
            .is_some_and(|(name, _)| name.starts_with("imp.stream."))
}

fn is_lower_slug(s: &str, max_len: usize) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= max_len
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'))
        && !is_proto_segment(s)
}

pub fn is_valid_block_kind(kind: &str) -> bool {
    let Some((prefix, name)) = kind.split_once('.') else {
        return false;
    };
    is_lower_slug(prefix, 32) && is_lower_slug(name, 48)
}

pub fn is_valid_block_rel_path(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= MAX_BLOCK_PATH_LEN
        && !raw.starts_with('/')
        && !raw.ends_with('/')
        && raw.split('/').all(|seg| {
            !seg.is_empty()
                && !seg.starts_with('.')
                && !is_proto_segment(seg)
                && seg
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        })
}

pub fn validate_frame_entry_path(raw: &str, field: &str) -> Result<String, PkgError> {
    if raw.contains('\\') || raw.contains(':') || raw.contains('?') || raw.contains('#') {
        return Err(PkgError::at(
            PkgErrorCode::SlotViolation,
            field,
            format!("{field} '{raw}' must be a clean relative ui/dist/<rel>.{{js,mjs}} path"),
        ));
    }
    let Some(tail) = raw.strip_prefix("ui/dist/") else {
        return Err(PkgError::at(
            PkgErrorCode::SlotViolation,
            field,
            format!("{field} '{raw}' must reside under ui/dist/"),
        ));
    };
    if tail.is_empty() || tail.ends_with('/') || !(tail.ends_with(".js") || tail.ends_with(".mjs")) {
        return Err(PkgError::at(
            PkgErrorCode::SlotViolation,
            field,
            format!("{field} '{raw}' must name a .js or .mjs module under ui/dist/"),
        ));
    }
    for seg in tail.split('/') {
        if seg.is_empty()
            || seg.starts_with('.')
            || is_proto_segment(seg)
            || !seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return Err(PkgError::at(
                PkgErrorCode::SlotViolation,
                field,
                format!("{field} '{raw}' contains an invalid path segment"),
            ));
        }
    }
    let fname = tail.rsplit('/').next().unwrap_or("");
    let stem = fname.strip_suffix(".js").or_else(|| fname.strip_suffix(".mjs")).unwrap_or("");
    if stem.is_empty() {
        return Err(PkgError::at(
            PkgErrorCode::SlotViolation,
            field,
            format!("{field} '{raw}' must have a non-empty module filename"),
        ));
    }
    Ok(raw.to_string())
}

/// Enforces §3.6 rule 6: UI block `writes` must stay strictly confined to `<ns>`.
pub fn validate_ui_write_scope(ns: &str, scope: &str, ring: TrustRing) -> Result<(), PkgError> {
    if !is_valid_capability_scope(scope) {
        return Err(PkgError::at(
            PkgErrorCode::ScopeEscape,
            "ui.blocks.capabilities.writes",
            format!("invalid write scope '{scope}'"),
        ));
    }
    if !ring.is_first_party_plugin() && is_wildcard_scope(scope) {
        return Err(PkgError::at(
            PkgErrorCode::ScopeEscape,
            "ui.blocks.capabilities.writes",
            format!("wildcard write scope '{scope}' is forbidden for {}", ring.as_str()),
        ));
    }
    let allowed = scope == ns
        || scope.starts_with(&format!("{ns}:"))
        || scope == format!("ac.move:{ns}")
        || scope
            .strip_prefix(&format!("agent_command:{ns}."))
            .is_some_and(|op| !op.is_empty() && !op.contains('*'))
        || (ring.is_first_party_plugin() && scope == format!("agent_command:{ns}:*"));
    if !allowed {
        return Err(PkgError::at(
            PkgErrorCode::ScopeEscape,
            "ui.blocks.capabilities.writes",
            format!("write scope '{scope}' escapes package namespace '{ns}'"),
        ));
    }
    Ok(())
}

/// Structural validator for `[slots.ui]` `UiBlockSpec` and `UiPageSpec` slices (`specs/packages.md` §3.6).
pub fn validate_ui_specs(
    ns: &str,
    ring: TrustRing,
    blocks: &[UiBlockSpec],
    pages: &[UiPageSpec],
) -> Result<(), PkgError> {
    if blocks.len() > MAX_BLOCKS_PER_PLUGIN {
        return Err(PkgError::at(
            PkgErrorCode::SlotViolation,
            "ui.blocks",
            format!("too many ui.blocks ({} > {MAX_BLOCKS_PER_PLUGIN})", blocks.len()),
        ));
    }
    if pages.len() > MAX_PAGES_PER_PLUGIN {
        return Err(PkgError::at(
            PkgErrorCode::SlotViolation,
            "ui.pages",
            format!("too many ui.pages ({} > {MAX_PAGES_PER_PLUGIN})", pages.len()),
        ));
    }
    if !ring.allows_domain_blocks() && (!blocks.is_empty() || !pages.is_empty()) {
        return Err(PkgError::at(
            PkgErrorCode::SlotViolation,
            "ui",
            "Ring0 cannot declare domain blocks or pages",
        ));
    }
    let expected_prefix = plugin_block_prefix(ns);
    let mut seen_kinds = BTreeSet::new();
    for (idx, block) in blocks.iter().enumerate() {
        let base = format!("ui.blocks[{idx}]");
        if !is_valid_block_kind(&block.kind) {
            return Err(PkgError::at(
                PkgErrorCode::SlotViolation,
                format!("{base}.kind"),
                format!("invalid block kind '{}'", block.kind),
            ));
        }
        if block.kind.split_once('.').map(|(p, _)| p) != Some(expected_prefix.as_str()) {
            return Err(PkgError::at(
                PkgErrorCode::ScopeEscape,
                format!("{base}.kind"),
                format!("block kind '{}' must start with '{expected_prefix}.'", block.kind),
            ));
        }
        if !seen_kinds.insert(block.kind.clone()) {
            return Err(PkgError::at(
                PkgErrorCode::ManifestInvalid,
                format!("{base}.kind"),
                format!("duplicate block kind '{}'", block.kind),
            ));
        }
        for schema in [&block.params_schema, &block.state_schema].into_iter().flatten() {
            if has_proto_key(schema, 0) {
                return Err(PkgError::at(
                    PkgErrorCode::SchemaInvalid,
                    &base,
                    "block schema contains forbidden prototype key or exceeds depth",
                ));
            }
        }
        let sandboxed = !ring.is_first_party_plugin();
        for cap in &block.capabilities.capabilities {
            if sandboxed && is_forbidden_sandboxed_capability(cap) {
                return Err(PkgError::at(
                    PkgErrorCode::SlotViolation,
                    format!("{base}.capabilities"),
                    format!("capability '{cap}' forbidden for {}", ring.as_str()),
                ));
            }
        }
        if let Some(reads) = &block.capabilities.reads {
            for r in reads {
                if !is_valid_capability_scope(r) {
                    return Err(PkgError::at(
                        PkgErrorCode::SlotViolation,
                        format!("{base}.capabilities.reads"),
                        format!("invalid read scope '{r}'"),
                    ));
                }
                if sandboxed && is_wildcard_scope(r) {
                    return Err(PkgError::at(
                        PkgErrorCode::ScopeEscape,
                        format!("{base}.capabilities.reads"),
                        format!("wildcard read scope '{r}' forbidden for {}", ring.as_str()),
                    ));
                }
            }
        }
        if let Some(writes) = &block.capabilities.writes {
            for w in writes {
                validate_ui_write_scope(ns, w, ring)?;
            }
        }
        for offer in &block.representations {
            if offer.min_version == 0 || offer.min_version > offer.max_version {
                return Err(PkgError::at(
                    PkgErrorCode::SlotViolation,
                    format!("{base}.representations"),
                    "representation min_version must be 1..=max_version",
                ));
            }
            if requires_cold_online_only(&offer.paradigm)
                && offer.offline != UiOfflineMode::OnlineOnly
            {
                return Err(PkgError::at(
                    PkgErrorCode::SlotViolation,
                    format!("{base}.representations"),
                    format!("paradigm '{}' requires offline = \"online_only\"", offer.paradigm),
                ));
            }
            if let Some(entry) = &offer.entry {
                if !is_valid_block_rel_path(entry) {
                    return Err(PkgError::at(
                        PkgErrorCode::SlotViolation,
                        format!("{base}.representations.entry"),
                        format!("invalid entry path '{entry}'"),
                    ));
                }
                if offer.paradigm == PARADIGM_FRAME_V1 {
                    validate_frame_entry_path(entry, "ui.blocks.representations.entry")?;
                }
            }
            if let Some(spec_ref) = &offer.spec_ref {
                if !is_valid_block_rel_path(spec_ref) {
                    return Err(PkgError::at(
                        PkgErrorCode::SlotViolation,
                        format!("{base}.representations.spec_ref"),
                        format!("invalid spec_ref '{spec_ref}'"),
                    ));
                }
            }
        }
    }
    let mut seen_pages = BTreeSet::new();
    for (idx, page) in pages.iter().enumerate() {
        let base = format!("ui.pages[{idx}]");
        if !is_lower_slug(&page.id, 32) {
            return Err(PkgError::at(
                PkgErrorCode::ManifestInvalid,
                format!("{base}.id"),
                format!("invalid page id '{}'", page.id),
            ));
        }
        if SHELL_RESERVED_PAGE_IDS.contains(&page.id.as_str()) {
            return Err(PkgError::at(
                PkgErrorCode::ReservedName,
                format!("{base}.id"),
                format!("page id '{}' is reserved by the shell", page.id),
            ));
        }
        if !seen_pages.insert(page.id.clone()) {
            return Err(PkgError::at(
                PkgErrorCode::ManifestInvalid,
                format!("{base}.id"),
                format!("duplicate page id '{}'", page.id),
            ));
        }
        if page.title.trim().is_empty() || page.icon.trim().is_empty() {
            return Err(PkgError::at(
                PkgErrorCode::ManifestInvalid,
                &base,
                "page requires non-empty title and icon",
            ));
        }
        if page.params.len() > MAX_PARAMS_PER_PAGE
            || page.params.iter().any(|p| RESERVED_PARAM_KEYS.contains(&p.as_str()) || is_proto_segment(p))
        {
            return Err(PkgError::at(
                PkgErrorCode::SlotViolation,
                format!("{base}.params"),
                "page params exceed limit or use a reserved/prototype key",
            ));
        }
        if let Some(slash) = &page.slash {
            if SHELL_RESERVED_SLASH_TRIGGERS.contains(&slash.as_str()) {
                return Err(PkgError::at(
                    PkgErrorCode::ReservedName,
                    format!("{base}.slash"),
                    format!("slash trigger '/{slash}' is reserved by the shell"),
                ));
            }
        }
        if page.mode == UiPageMode::Frame {
            if page.widget.is_some() {
                return Err(PkgError::at(
                    PkgErrorCode::SlotViolation,
                    format!("{base}.widget"),
                    "mode = \"frame\" forbids widget (use frame_entry)",
                ));
            }
            let entry = page.frame_entry.as_deref().ok_or_else(|| {
                PkgError::at(
                    PkgErrorCode::SlotViolation,
                    format!("{base}.frame_entry"),
                    "mode = \"frame\" requires frame_entry",
                )
            })?;
            validate_frame_entry_path(entry, "ui.pages.frame_entry")?;
            if page.layout == UiPageLayout::Split {
                let d_entry = page.detail_frame_entry.as_deref().ok_or_else(|| {
                    PkgError::at(
                        PkgErrorCode::SlotViolation,
                        format!("{base}.detail_frame_entry"),
                        "layout = \"split\" with mode = \"frame\" requires detail_frame_entry",
                    )
                })?;
                validate_frame_entry_path(d_entry, "ui.pages.detail_frame_entry")?;
            } else if page.detail_frame_entry.is_some() {
                return Err(PkgError::at(
                    PkgErrorCode::SlotViolation,
                    format!("{base}.detail_frame_entry"),
                    "detail_frame_entry is only valid when layout = \"split\"",
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn thirteen_prototype_pollution_keys_are_all_rejected() {
        assert_eq!(PROTO_POLLUTION_KEYS.len(), 13);
        for key in PROTO_POLLUTION_KEYS {
            assert!(is_proto_segment(key), "expected proto key '{key}' to match");
            let val = json!({ "nested": [{ (*key): 1 }] });
            assert!(has_proto_key(&val, 0), "expected nested '{key}' to be rejected");
        }
        assert!(!is_proto_segment("race_summary"));
        assert!(!has_proto_key(&json!({"title": "Race", "items": [1, 2]}), 0));
    }

    #[test]
    fn require_ui_manifest_validator_fails_closed_when_absent() {
        let err = require_ui_manifest_validator(None).err().unwrap();
        assert_eq!(err.code, PkgErrorCode::SlotViolation);
    }

    #[test]
    fn ui_scope_and_frame_rules_match_spec_3_6() {
        validate_ui_write_scope("race", "ac.move:race", TrustRing::Ring2).unwrap();
        validate_ui_write_scope("race", "agent_command:race.select_winner", TrustRing::Ring2).unwrap();
        assert_eq!(
            validate_ui_write_scope("race", "race:*", TrustRing::Ring2).unwrap_err().code,
            PkgErrorCode::ScopeEscape
        );
        validate_ui_write_scope("race", "race:*", TrustRing::Ring1a).unwrap();
        assert_eq!(
            validate_ui_write_scope("race", "policy:rbac", TrustRing::Ring1a).unwrap_err().code,
            PkgErrorCode::ScopeEscape
        );
        validate_frame_entry_path("ui/dist/board.js", "frame_entry").unwrap();
        assert_eq!(
            validate_frame_entry_path("board.js", "frame_entry").unwrap_err().code,
            PkgErrorCode::SlotViolation
        );

        struct StubUiValidator;
        impl UiManifestValidator for StubUiValidator {
            fn validate_ui_blocks(
                &self,
                _namespace: &str,
                _ring: TrustRing,
                _raw_plugin_toml: &str,
            ) -> Result<Vec<UiBlockSpec>, PkgError> {
                Ok(vec![])
            }
            fn validate_ui_pages(
                &self,
                _namespace: &str,
                _ring: TrustRing,
                _raw_plugin_toml: &str,
            ) -> Result<Vec<UiPageSpec>, PkgError> {
                Ok(vec![])
            }
            fn validate_view_spec(&self, spec: &Value) -> Result<(), PkgError> {
                if has_proto_key(spec, 0) {
                    return Err(PkgError::at(
                        PkgErrorCode::SchemaInvalid,
                        "view_spec",
                        "prototype key rejected",
                    ));
                }
                Ok(())
            }
        }
        let v = StubUiValidator;
        let hook = require_ui_manifest_validator(Some(&v)).unwrap();
        hook.validate_view_spec(&json!({"v": 1, "title": "Race", "atoms": []})).unwrap();
        assert_eq!(
            hook.validate_view_spec(&json!({"constructor": {}})).unwrap_err().code,
            PkgErrorCode::SchemaInvalid
        );
    }
}
