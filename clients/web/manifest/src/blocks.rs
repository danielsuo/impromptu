//! Headless Unified Blocks trust-ring model, canonical `[[ui.blocks]]` manifest
//! parser/validator, legacy `[[widgets]]` read-only adapter, and fail-closed
//! Stage-A negotiation filter (`specs/blocks.md` §§3.1–3.3, 5.1, 6.1–6.3, 7.1–7.2).
//!
//! Kept strictly free of `clients/web/` dependencies so headless hosts, architecture
//! gates, and HTTP/UI layers share one canonical contract (`OD-3(A)`).

use impromptu_core::pkg::runtime::parse_toml_str;
use impromptu_core::plugin::{is_valid_plugin_ident, WidgetDecl, WidgetMode};
use impromptu_core::tool::DoorClass;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Role assigned to a principal within a tenancy boundary (`specs/blocks.md` §4.4).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum PrincipalRole {
    Guest,
    Agent,
    Member,
    Admin,
    Owner,
}

impl PrincipalRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Guest => "guest",
            Self::Agent => "agent",
            Self::Member => "member",
            Self::Admin => "admin",
            Self::Owner => "owner",
        }
    }
}

/// Maximum `[[ui.blocks]]` declarations accepted from a single `plugin.toml`.
pub const MAX_BLOCKS_PER_PLUGIN: usize = 64;
/// Maximum byte length of a relative `entry` or `spec_ref` path.
pub const MAX_BLOCK_PATH_LEN: usize = 256;
/// Maximum byte length of a block `title`.
pub const MAX_BLOCK_TITLE_LEN: usize = 160;
/// Maximum byte length of a block, method, or affordance `description`.
pub const MAX_BLOCK_DESCRIPTION_LEN: usize = 512;
/// Maximum byte length of a `resource_uri` (`ui://...`).
pub const MAX_RESOURCE_URI_LEN: usize = 512;
/// Maximum byte length of a paradigm identifier.
pub const MAX_PARADIGM_ID_LEN: usize = 96;
/// Maximum byte length of a capability scope body.
pub const MAX_CAPABILITY_SCOPE_LEN: usize = 96;

/// First-party same-origin ES module paradigm (Ring 1a/1b only, `OD-5(A)`).
pub const PARADIGM_MODULE_V1: &str = "imp.module@1";
/// Opaque-origin sandboxed `<imp-frame>` paradigm.
pub const PARADIGM_FRAME_V1: &str = "imp.frame@1";
/// SEP-1865 MCP Apps sandboxed iframe paradigm.
pub const PARADIGM_MCP_APP: &str = "mcp.app@2026-01-26";
/// Declarative `UiDocument` paradigm (zero JS).
pub const PARADIGM_DOC_V1: &str = "imp.doc@1";
/// Declarative portable `ViewSpec` paradigm (zero JS).
pub const PARADIGM_VIEW_V1: &str = "imp.view@1";
/// Declarative sanitized Markdown paradigm (zero JS).
pub const PARADIGM_MARKDOWN_V1: &str = "imp.markdown@1";
/// Ticketed ANSI/VT PTY stream paradigm (requires explicit stream grant outside Ring 1).
pub const PARADIGM_STREAM_PTY_V1: &str = "imp.stream.pty@1";
/// Ticketed binary byte stream paradigm (requires explicit stream grant outside Ring 1).
pub const PARADIGM_STREAM_BYTES_V1: &str = "imp.stream.bytes@1";
/// Optional declarative A2UI v1.0 paradigm (zero JS).
pub const PARADIGM_A2UI_V1: &str = "a2ui@1";

/// Browser trust tier unconditionally enforced on adapted legacy `[[widgets]]`.
pub const LEGACY_WIDGET_TRUST: BrowserTrust = BrowserTrust::Sandboxed;

/// Server-assigned concentric trust ring (`specs/blocks.md` §6.1).
///
/// Never self-asserted by a plugin manifest; `Default` is intentionally omitted
/// so callers must always derive provenance explicitly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum TrustRing {
    /// Frozen kernel/host TCB (mechanism only; may not declare domain blocks).
    Ring0,
    /// Compiled-in OSS first-party plugin (`is_builtin && !cmd_overridden`).
    Ring1a,
    /// Compiled-in distribution first-party plugin (`is_builtin && !cmd_overridden`).
    Ring1b,
    /// External third-party OOP plugin or MCP server / MCP App.
    Ring2,
    /// Operator config-dir plugin or human-pinned `ui_construct` block (`OD-5(A)`).
    Ring3a,
    /// Untrusted repo-local `.impromptu/` or unpinned/tainted block preview.
    Ring3b,
}

impl TrustRing {
    /// Canonical lowercase wire slug (`"ring0"`, `"ring1a"`, `"ring1b"`, `"ring2"`, `"ring3a"`, `"ring3b"`).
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

    /// Maps this ring onto the strict two-tier browser origin model (`OD-5(A)`).
    ///
    /// `Ring0` is the main-frame host TCB, though it cannot declare domain blocks
    /// (see [`Self::allows_domain_blocks`] and [`Self::allows_same_origin_module`]).
    /// `Ring2`, `Ring3a`, and `Ring3b` are always [`BrowserTrust::Sandboxed`].
    pub const fn browser_trust(self) -> BrowserTrust {
        match self {
            Self::Ring0 | Self::Ring1a | Self::Ring1b => BrowserTrust::FirstParty,
            Self::Ring2 | Self::Ring3a | Self::Ring3b => BrowserTrust::Sandboxed,
        }
    }

    /// Returns `true` strictly for compiled-in first-party plugin rings (`Ring1a | Ring1b`).
    pub const fn is_first_party_plugin(self) -> bool {
        matches!(self, Self::Ring1a | Self::Ring1b)
    }

    /// Returns `true` when this ring may declare domain `[[ui.blocks]]` (all except `Ring0`).
    pub const fn allows_domain_blocks(self) -> bool {
        !matches!(self, Self::Ring0)
    }

    /// Returns `true` iff `imp.module@1` is permitted (`Ring1a | Ring1b` only, `OD-5(A)`).
    pub const fn allows_same_origin_module(self) -> bool {
        self.is_first_party_plugin()
    }

    /// Returns `true` when blocks in this ring are unconditionally tainted (`Ring3b`).
    pub const fn is_tainted_by_default(self) -> bool {
        matches!(self, Self::Ring3b)
    }
}

/// Strict two-tier browser execution trust matching `clients/web/core/widgets.ts::WidgetTrust`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum BrowserTrust {
    FirstParty,
    Sandboxed,
}

impl BrowserTrust {
    /// Canonical `kebab-case` wire slug (`"first-party"` or `"sandboxed"`).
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

/// Canonical `clients/web/SPEC.md` v2.0 `CapabilityManifest` shared by `[[ui.blocks]]`,
/// `clients/web/core/doors.ts`, `clients/web/src/surface_verify.rs`, and `clients/web/src/api_ui_drive.rs`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CapabilityManifest {
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reads: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writes: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tainted: Option<bool>,
}

/// Instance cardinality of a `BlockKind` (`specs/blocks.md` §5.1, §7.1).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BlockCardinality {
    #[default]
    Multi,
    Singleton,
    SingletonPerTarget,
}

/// Supported placement/display modes for a [`RepresentationOffer`] (`specs/blocks.md` §3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DisplayMode {
    Pane,
    Inline,
    Float,
    Drawer,
    Fullscreen,
    Pip,
    Chrome,
    Glance,
}

/// Responsive compact widget size slot (`specs/blocks.md` §3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SizeSlot {
    Sm,
    Md,
    Lg,
}

/// Cold/mounted offline capability of a [`RepresentationOffer`] (`specs/blocks.md` §3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OfflineMode {
    Interactive,
    Snapshot,
    OnlineOnly,
}

/// Functional, AT-neutral interaction modality (`specs/blocks.md` §3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Modality {
    Keyboard,
    Pointer,
    CoarseTouch,
    Voice,
    SemanticText,
}

/// Attention-budget class for a human-facing affordance (`specs/blocks.md` §3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InterruptClass {
    Passive,
    Parkable,
    Urgent,
}

/// Caller audience permitted to discover/invoke a [`BlockMethodDecl`] (`specs/blocks.md` §4.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MethodVisibility {
    Model,
    App,
    User,
}

fn default_method_visibility() -> Vec<MethodVisibility> {
    vec![MethodVisibility::Model, MethodVisibility::App]
}

/// Offline execution policy for a [`BlockMethodDecl`] (`specs/blocks.md` §6.3, §7.1).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MethodOfflineMode {
    #[default]
    OnlineOnly,
    Queueable,
}

/// Confirmation presentation hint for `one_way` methods (`specs/blocks.md` §6.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConfirmStyle {
    Sheet,
    InlineDoubleTap,
}

/// Degradation behavior when no attached surface supports an affordance (`specs/blocks.md` §4.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AffordanceFallback {
    Form,
    MarkdownPrompt,
    ParkUntilCapable,
    Unavailable,
}

/// Delivery durability mode for a human-facing affordance (`specs/blocks.md` §4.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AffordanceAsyncMode {
    Inbox,
    LiveOnly,
}

/// Canonical `[[ui.blocks]]` declaration (`specs/blocks.md` §§5.1, 7.1).
///
/// `trust` and `ring` are deliberately absent so `deny_unknown_fields` rejects
/// any manifest attempting to self-assert provenance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlockKindDecl {
    pub kind: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default)]
    pub cardinality: BlockCardinality,
    #[serde(default)]
    pub keep_alive_detached: bool,
    #[serde(default)]
    pub drags: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accepts: Vec<String>,
    #[serde(default)]
    pub capabilities: CapabilityManifest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params_schema: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_schema: Option<Value>,
    #[serde(default)]
    pub representations: Vec<RepresentationOffer>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub methods: Vec<BlockMethodDecl>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub affordances: Vec<BlockAffordanceDecl>,
}

/// Single producer-offered UI paradigm representation (`specs/blocks.md` §3.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RepresentationOffer {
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
    pub display_modes: Vec<DisplayMode>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub size_slots: Vec<SizeSlot>,
    pub offline: OfflineMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_uri: Option<String>,
}

/// Headless method declared under `[[ui.blocks.methods]]` (`specs/blocks.md` §§4.4, 6.2, 7.1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlockMethodDecl {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub door: DoorClass,
    #[serde(default = "default_method_visibility")]
    pub visibility: Vec<MethodVisibility>,
    #[serde(default)]
    pub idempotent: bool,
    #[serde(default)]
    pub offline: MethodOfflineMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm_style: Option<ConfirmStyle>,
    #[serde(default)]
    pub prompt_lock: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
}

/// Human-facing affordance declared under `[[ui.blocks.affordances]]` (`specs/blocks.md` §§4.4, 7.1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlockAffordanceDecl {
    pub name: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_paradigms: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_modalities: Vec<Modality>,
    pub fallback: AffordanceFallback,
    pub async_mode: AffordanceAsyncMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_role: Option<PrincipalRole>,
    pub interrupt_class: InterruptClass,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
}

/// Structured validation error produced when parsing `[[ui.blocks]]` or adapting `[[widgets]]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BlockManifestError {
    pub code: &'static str,
    pub path: String,
    pub message: String,
}

impl BlockManifestError {
    fn new(code: &'static str, path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code,
            path: path.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for BlockManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {} ({})", self.path, self.message, self.code)
    }
}

impl std::error::Error for BlockManifestError {}

// ---------------------------------------------------------------------------
// Shared capability, scope, and identifier guards
// ---------------------------------------------------------------------------

/// Returns `true` if `seg` is a JavaScript `Object.prototype` pollution key.
pub fn is_proto_segment(seg: &str) -> bool {
    matches!(
        seg,
        "__proto__"
            | "prototype"
            | "constructor"
            | "toString"
            | "valueOf"
            | "hasOwnProperty"
            | "isPrototypeOf"
            | "propertyIsEnumerable"
            | "toLocaleString"
            | "__defineGetter__"
            | "__defineSetter__"
            | "__lookupGetter__"
            | "__lookupSetter__"
    )
}

/// Returns `true` if `val` contains any prototype-pollution key or exceeds nesting depth 24.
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

/// Validates a capability/read/write scope (`*`, `<seg>`, or `<seg>:*`).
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

/// Returns `true` if `scope` is a wildcard (`*` or `...:*`).
pub fn is_wildcard_scope(scope: &str) -> bool {
    scope == "*" || scope.ends_with(":*")
}

/// Validates a canonical `clients/web/SPEC.md` v2.0 `Capability` string.
pub fn is_valid_ui_capability(raw: &str) -> bool {
    if matches!(
        raw,
        "ui.read"
            | "ui.navigate"
            | "ui.select"
            | "ui.layout"
            | "ui.clipboard"
            | "state.read"
            | "state.write"
            | "plugin.action"
            | "agent.spawn"
            | "shell"
    ) {
        return true;
    }
    raw.split_once(':').is_some_and(|(base, scope)| {
        matches!(base, "state.read" | "state.write" | "plugin.action")
            && is_valid_capability_scope(scope)
    })
}

/// Returns `true` if `cap` is forbidden on non-Ring-1 (`sandboxed`) blocks
/// (`clients/web/core/widgets.ts`, `specs/blocks.md` §6.1).
pub fn is_forbidden_sandboxed_capability(cap: &str) -> bool {
    matches!(cap, "agent.spawn" | "shell" | "plugin.action") || cap.ends_with(":*")
}

/// Strict v2.0 taint-survival predicate (`clients/web/core/doors.ts::isReadOnlyCapability`):
/// only `ui.read` and `state.read[:<scope>]` survive `surfaceTainted`.
pub fn is_taint_safe_capability(cap: &str) -> bool {
    cap == "ui.read"
        || cap == "state.read"
        || (cap.starts_with("state.read:") && is_valid_ui_capability(cap))
}

fn is_mutating_capability(cap: &str) -> bool {
    matches!(
        cap,
        "state.write" | "plugin.action" | "agent.spawn" | "shell"
    ) || cap.starts_with("state.write:")
        || cap.starts_with("plugin.action:")
}

/// Clamps a [`CapabilityManifest`] to strict read-only when `surface_tainted` or
/// `manifest.tainted == Some(true)` (`clients/web/SPEC.md` §§3.5, 5.3).
pub fn clamp_tainted_manifest(
    manifest: &CapabilityManifest,
    surface_tainted: bool,
) -> CapabilityManifest {
    let tainted = surface_tainted || manifest.tainted == Some(true);
    if !tainted {
        return CapabilityManifest {
            capabilities: manifest
                .capabilities
                .iter()
                .filter(|c| is_valid_ui_capability(c))
                .cloned()
                .collect(),
            reads: manifest.reads.clone(),
            writes: manifest.writes.clone(),
            tainted: manifest.tainted,
        };
    }
    CapabilityManifest {
        capabilities: manifest
            .capabilities
            .iter()
            .filter(|c| is_taint_safe_capability(c))
            .cloned()
            .collect(),
        reads: manifest.reads.clone(),
        writes: None,
        tainted: Some(true),
    }
}

fn is_lower_slug(s: &str, max_len: usize) -> bool {
    let bytes = s.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= max_len
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
        && !is_proto_segment(s)
}

/// Normalizes a plugin name into its canonical owned block `kind` prefix (`-` -> `_`, lowercase).
pub fn plugin_block_prefix(plugin: &str) -> String {
    plugin.trim().to_ascii_lowercase().replace('-', "_")
}

/// Validates `<plugin>.<name>` against `^[a-z][a-z0-9_-]{0,31}\.[a-z][a-z0-9_-]{0,47}$`
/// (`clients/web/core/widgets.ts`, `specs/blocks.md` §5.1) with no prototype-pollution segments.
pub fn is_valid_block_kind(kind: &str) -> bool {
    let Some((prefix, name)) = kind.split_once('.') else {
        return false;
    };
    is_lower_slug(prefix, 32) && is_lower_slug(name, 48)
}

/// Validates a confined plugin-relative `entry` or `spec_ref` path (no leading/trailing `/`,
/// URI schemes, backslashes, query/fragment, percent-encoding, dotfiles, `.`/`..`, or proto keys).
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

/// Validates an MCP Apps `ui://...` resource URI (`specs/blocks.md` §3.2).
pub fn is_valid_resource_uri(raw: &str) -> bool {
    if raw.len() > MAX_RESOURCE_URI_LEN {
        return false;
    }
    let Some(rest) = raw.strip_prefix("ui://") else {
        return false;
    };
    if rest.is_empty()
        || rest
            .chars()
            .any(|c| !c.is_ascii() || c.is_ascii_control() || c.is_ascii_whitespace() || c == '\\')
    {
        return false;
    }
    let path_part = rest.split(['?', '#']).next().unwrap_or("");
    let low = path_part.to_ascii_lowercase();
    !path_part.is_empty()
        && !low.contains("%2e")
        && !low.contains("%2f")
        && !low.contains("%5c")
        && !path_part.split('/').any(|seg| seg == ".." || seg == ".")
}

/// Validates a paradigm ID (`<name>@<version>`, e.g. `imp.view@1`, `mcp.app@2026-01-26`, `a2ui@1`),
/// accepting well-formed unknown future paradigm IDs for forward compatibility.
pub fn is_valid_paradigm_id(raw: &str) -> bool {
    if raw.is_empty() || raw.len() > MAX_PARADIGM_ID_LEN {
        return false;
    }
    let Some((name, ver)) = raw.split_once('@') else {
        return false;
    };
    if name.is_empty() || !name.split('.').all(|seg| is_lower_slug(seg, 32)) {
        return false;
    }
    let vb = ver.as_bytes();
    !vb.is_empty()
        && vb.len() <= 32
        && (vb[0].is_ascii_digit() || vb[0].is_ascii_lowercase())
        && (vb[vb.len() - 1].is_ascii_digit() || vb[vb.len() - 1].is_ascii_lowercase())
        && !ver.contains("..")
        && vb
            .iter()
            .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase() || matches!(b, b'-' | b'.'))
}

/// Returns `true` for zero-JS declarative paradigms permitted on Ring 3b / tainted surfaces.
pub fn is_declarative_paradigm(paradigm: &str) -> bool {
    matches!(
        paradigm,
        PARADIGM_VIEW_V1 | PARADIGM_DOC_V1 | PARADIGM_MARKDOWN_V1 | PARADIGM_A2UI_V1
    )
}

/// Returns `true` for `imp.stream.*@<version>` paradigms.
pub fn is_stream_paradigm(paradigm: &str) -> bool {
    paradigm
        .split_once('@')
        .is_some_and(|(name, _)| name.starts_with("imp.stream."))
}

fn requires_cold_online_only(paradigm: &str) -> bool {
    matches!(paradigm, PARADIGM_FRAME_V1 | PARADIGM_MCP_APP) || is_stream_paradigm(paradigm)
}

fn is_reserved_approval_affordance(name: &str) -> bool {
    matches!(name, "approve" | "door_gate")
}

fn is_valid_token(raw: &str, max_len: usize, allow_slash_star: bool) -> bool {
    !raw.is_empty()
        && raw.len() <= max_len
        && !is_proto_segment(raw)
        && raw.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(b, b'.' | b'_' | b'-' | b':')
                || (allow_slash_star && matches!(b, b'/' | b'+' | b'*'))
        })
}

fn validate_schema_obj(schema: Option<&Value>, path: &str, errs: &mut Vec<BlockManifestError>) {
    let Some(val) = schema else {
        return;
    };
    if !val.is_object() {
        errs.push(BlockManifestError::new(
            "invalid_schema",
            path,
            "schema must be a JSON/TOML object",
        ));
    } else if has_proto_key(val, 0) {
        errs.push(BlockManifestError::new(
            "proto_key",
            path,
            "schema contains a forbidden prototype key or exceeds max nesting depth",
        ));
    }
}

// ---------------------------------------------------------------------------
// Parsing & validation
// ---------------------------------------------------------------------------

#[derive(Default, Deserialize)]
struct TomlManifestUiEnvelope {
    #[serde(default)]
    contracts: BTreeMap<String, u32>,
    #[serde(default)]
    ui: Option<toml::Value>,
}

// Intentionally omits `deny_unknown_fields` so sibling `[ui]` tables (`[[ui.pages]]`,
// `[[ui.layouts]]`, `[[ui.chrome]]`, `[[ui.attachment_sources]]`, `[ui.omnibox]`,
// `[[ui.commands]]`, `[ui.capabilities]`) coexist cleanly.
#[derive(Default, Deserialize)]
struct TomlUiBlocksSection {
    #[serde(default)]
    blocks: Option<toml::Value>,
    #[serde(default)]
    widgets: Option<toml::Value>,
}

/// Parses and validates `[[ui.blocks]]` from a full `plugin.toml` string, rejecting
/// legacy `[ui].widgets` / `[[ui.widgets]]` and wildcard `reads` on `[contracts] ui_shell = 1`
/// manifests (`specs/packages.md` §7.3 `W5.2`). Returns `Ok(vec![])` when `[ui]` or
/// `[[ui.blocks]]` is absent.
pub fn parse_ui_blocks_toml(
    plugin: &str,
    raw_toml: &str,
    ring: TrustRing,
) -> Result<Vec<BlockKindDecl>, Vec<BlockManifestError>> {
    let env: TomlManifestUiEnvelope = parse_toml_str(raw_toml).map_err(|e| {
        vec![BlockManifestError::new(
            "invalid_toml",
            "ui",
            format!("failed to parse plugin.toml: {e}"),
        )]
    })?;
    let Some(ui_val) = env.ui else {
        return Ok(Vec::new());
    };
    let Some(tbl) = ui_val.as_table() else {
        return Err(vec![BlockManifestError::new(
            "invalid_ui_section",
            "ui",
            "[ui] must be a TOML table",
        )]);
    };
    let role = crate::arch_pages::UiPageOwnerRole::from_ui_shell(
        ring.is_first_party_plugin() && crate::arch_pages::contracts_declare_ui_shell(&env.contracts),
    );
    parse_ui_blocks_from_ui_table_with_role(plugin, tbl, ring, role)
}

/// Parses and validates `[[ui.blocks]]` from an already-parsed `[ui]` TOML table,
/// rejecting legacy `[ui].widgets` / `[[ui.widgets]]`.
pub fn parse_ui_blocks_from_ui_table(
    plugin: &str,
    ui_table: &toml::Table,
    ring: TrustRing,
) -> Result<Vec<BlockKindDecl>, Vec<BlockManifestError>> {
    parse_ui_blocks_from_ui_table_with_role(
        plugin,
        ui_table,
        ring,
        crate::arch_pages::UiPageOwnerRole::Standard,
    )
}

/// Parses and validates `[[ui.blocks]]` from an already-parsed `[ui]` TOML table under
/// declarative `role`, additionally rejecting wildcard `reads` scopes on `contract:ui_shell@1`
/// blocks (`specs/packages.md` §7.3 `W5.2`).
pub fn parse_ui_blocks_from_ui_table_with_role(
    plugin: &str,
    ui_table: &toml::Table,
    ring: TrustRing,
    role: crate::arch_pages::UiPageOwnerRole,
) -> Result<Vec<BlockKindDecl>, Vec<BlockManifestError>> {
    let section: TomlUiBlocksSection =
        toml::Value::Table(ui_table.clone())
            .try_into()
            .map_err(|e| {
                vec![BlockManifestError::new(
                    "invalid_ui_section",
                    "ui",
                    format!("failed to inspect [ui] table: {e}"),
                )]
            })?;

    let mut errs = Vec::new();
    if section.widgets.is_some() {
        errs.push(BlockManifestError::new(
            "legacy_ui_widgets",
            "ui.widgets",
            "legacy [ui].widgets / [[ui.widgets]] is disallowed; migrate to [[ui.blocks]]",
        ));
    }

    let mut parsed = Vec::new();
    if let Some(raw_entries) = section.blocks {
        let Some(items) = raw_entries.as_array() else {
            errs.push(BlockManifestError::new(
                "invalid_block_schema",
                "ui.blocks",
                "[[ui.blocks]] must be an array of tables",
            ));
            return Err(errs);
        };
        if items.len() > MAX_BLOCKS_PER_PLUGIN {
            errs.push(BlockManifestError::new(
                "too_many_blocks",
                "ui.blocks",
                format!(
                    "plugin declares {} [[ui.blocks]] entries; maximum is {MAX_BLOCKS_PER_PLUGIN}",
                    items.len()
                ),
            ));
        }
        let mut indexed = Vec::with_capacity(items.len());
        for (idx, item) in items.iter().enumerate() {
            let path = format!("ui.blocks[{idx}]");
            match item.clone().try_into::<BlockKindDecl>() {
                Ok(decl) => indexed.push((idx, decl)),
                Err(e) => errs.push(BlockManifestError::new(
                    "invalid_block_schema",
                    path,
                    format!("invalid [[ui.blocks]] entry: {e}"),
                )),
            }
        }
        validate_indexed_blocks(plugin, &indexed, ring, &mut errs);
        if role.is_ui_shell() {
            for (idx, decl) in &indexed {
                if let Some(reads) = &decl.capabilities.reads {
                    for (ri, scope) in reads.iter().enumerate() {
                        if is_wildcard_scope(scope) {
                            errs.push(BlockManifestError::new(
                                "capability_denied",
                                format!("ui.blocks[{idx}].capabilities.reads[{ri}]"),
                                format!(
                                    "wildcard reads scope '{scope}' on '{}' is forbidden for contract:ui_shell@1 blocks",
                                    decl.kind
                                ),
                            ));
                        }
                    }
                }
            }
        }
        parsed = indexed.into_iter().map(|(_, d)| d).collect();
    }

    if errs.is_empty() {
        Ok(parsed)
    } else {
        Err(errs)
    }
}

/// Validates a slice of [`BlockKindDecl`]s owned by `plugin` under server-assigned `ring`.
///
/// Note: paradigm offers above `ring` (such as `imp.module@1` on `Ring2`) are intentionally
/// kept during structural validation and stripped fail-closed by [`filter_block_stage_a`] so
/// multi-representation manifests degrade cleanly across trust rings.
pub fn validate_block_decls(
    plugin: &str,
    decls: &[BlockKindDecl],
    ring: TrustRing,
) -> Result<(), Vec<BlockManifestError>> {
    let mut errs = Vec::new();
    if decls.len() > MAX_BLOCKS_PER_PLUGIN {
        errs.push(BlockManifestError::new(
            "too_many_blocks",
            "ui.blocks",
            format!(
                "plugin declares {} [[ui.blocks]] entries; maximum is {MAX_BLOCKS_PER_PLUGIN}",
                decls.len()
            ),
        ));
    }
    let indexed: Vec<(usize, BlockKindDecl)> = decls.iter().cloned().enumerate().collect();
    validate_indexed_blocks(plugin, &indexed, ring, &mut errs);
    if errs.is_empty() {
        Ok(())
    } else {
        Err(errs)
    }
}

fn validate_indexed_blocks(
    plugin: &str,
    decls: &[(usize, BlockKindDecl)],
    ring: TrustRing,
    errs: &mut Vec<BlockManifestError>,
) {
    if decls.is_empty() {
        return;
    }
    if !ring.allows_domain_blocks() {
        errs.push(BlockManifestError::new(
            "ring_forbids_blocks",
            "ui.blocks",
            "Ring 0 is mechanism-only and may not declare domain [[ui.blocks]]",
        ));
        return;
    }
    let plugin_trimmed = plugin.trim();
    if !is_valid_plugin_ident(plugin_trimmed) {
        errs.push(BlockManifestError::new(
            "invalid_plugin_name",
            "ui.blocks",
            format!("invalid owning plugin identifier '{plugin}'"),
        ));
        return;
    }
    let expected_prefix = plugin_block_prefix(plugin_trimmed);
    let mut seen_kinds = BTreeSet::new();

    for (idx, decl) in decls {
        let base = format!("ui.blocks[{idx}]");
        validate_single_block(decl, &expected_prefix, ring, &base, &mut seen_kinds, errs);
    }
}

fn validate_single_block(
    decl: &BlockKindDecl,
    expected_prefix: &str,
    ring: TrustRing,
    base: &str,
    seen_kinds: &mut BTreeSet<String>,
    errs: &mut Vec<BlockManifestError>,
) {
    if !is_valid_block_kind(&decl.kind) {
        errs.push(BlockManifestError::new(
            "invalid_kind",
            format!("{base}.kind"),
            format!(
                "block kind '{}' must match <prefix>.<name> (lowercase ASCII, 1..=32 and 1..=48 chars)",
                decl.kind
            ),
        ));
    } else if let Some((prefix, _)) = decl.kind.split_once('.') {
        if prefix != expected_prefix {
            errs.push(BlockManifestError::new(
                "unowned_kind_prefix",
                format!("{base}.kind"),
                format!(
                    "block kind '{}' must use owned plugin prefix '{expected_prefix}.'",
                    decl.kind
                ),
            ));
        }
    }
    if !seen_kinds.insert(decl.kind.clone()) {
        errs.push(BlockManifestError::new(
            "duplicate_kind",
            format!("{base}.kind"),
            format!("duplicate block kind '{}'", decl.kind),
        ));
    }

    if decl.title.trim().is_empty()
        || decl.title.len() > MAX_BLOCK_TITLE_LEN
        || decl.title.chars().any(char::is_control)
    {
        errs.push(BlockManifestError::new(
            "invalid_title",
            format!("{base}.title"),
            format!(
                "title must be non-empty, <= {MAX_BLOCK_TITLE_LEN} bytes, without control chars"
            ),
        ));
    }
    if let Some(desc) = &decl.description {
        if desc.len() > MAX_BLOCK_DESCRIPTION_LEN || desc.chars().any(char::is_control) {
            errs.push(BlockManifestError::new(
                "invalid_description",
                format!("{base}.description"),
                format!("description must be <= {MAX_BLOCK_DESCRIPTION_LEN} bytes without control chars"),
            ));
        }
    }
    if let Some(icon) = &decl.icon {
        if !is_lower_slug(icon, 64) {
            errs.push(BlockManifestError::new(
                "invalid_icon",
                format!("{base}.icon"),
                format!("invalid icon identifier '{icon}'"),
            ));
        }
    }
    for (i, acc) in decl.accepts.iter().enumerate() {
        if !is_valid_token(acc, 128, true) {
            errs.push(BlockManifestError::new(
                "invalid_accept",
                format!("{base}.accepts[{i}]"),
                format!("invalid accepts token '{acc}'"),
            ));
        }
    }

    validate_capability_manifest(
        &decl.capabilities,
        ring,
        &format!("{base}.capabilities"),
        errs,
    );
    validate_schema_obj(
        decl.params_schema.as_ref(),
        &format!("{base}.params_schema"),
        errs,
    );
    validate_schema_obj(
        decl.state_schema.as_ref(),
        &format!("{base}.state_schema"),
        errs,
    );

    for (i, offer) in decl.representations.iter().enumerate() {
        validate_representation(offer, &format!("{base}.representations[{i}]"), errs);
    }

    let mut seen_methods = BTreeSet::new();
    for (i, method) in decl.methods.iter().enumerate() {
        validate_method(
            method,
            &format!("{base}.methods[{i}]"),
            &mut seen_methods,
            errs,
        );
    }

    let mut seen_affordances = BTreeSet::new();
    for (i, aff) in decl.affordances.iter().enumerate() {
        validate_affordance(
            aff,
            ring,
            &format!("{base}.affordances[{i}]"),
            &mut seen_affordances,
            errs,
        );
    }
}

fn validate_capability_manifest(
    manifest: &CapabilityManifest,
    ring: TrustRing,
    base: &str,
    errs: &mut Vec<BlockManifestError>,
) {
    let sandboxed = !ring.is_first_party_plugin();
    let has_reads = manifest.reads.as_ref().is_some_and(|r| !r.is_empty());
    let has_writes = manifest.writes.as_ref().is_some_and(|w| !w.is_empty());

    for (i, cap) in manifest.capabilities.iter().enumerate() {
        let p = format!("{base}.capabilities[{i}]");
        if !is_valid_ui_capability(cap) {
            errs.push(BlockManifestError::new(
                "invalid_capability",
                p,
                format!("invalid capability string '{cap}'"),
            ));
        } else if sandboxed && is_forbidden_sandboxed_capability(cap) {
            errs.push(BlockManifestError::new(
                "capability_denied",
                p,
                format!(
                    "capability '{cap}' is forbidden for non-Ring-1 ({}) blocks",
                    ring.as_str()
                ),
            ));
        } else if sandboxed && cap == "state.read" && !has_reads {
            errs.push(BlockManifestError::new(
                "capability_denied",
                p,
                "non-Ring-1 'state.read' requires a non-empty scoped 'reads' list",
            ));
        } else if sandboxed && cap == "state.write" && !has_writes {
            errs.push(BlockManifestError::new(
                "capability_denied",
                p,
                "non-Ring-1 'state.write' requires a non-empty scoped 'writes' list",
            ));
        }
    }

    for (field, scopes) in [("reads", &manifest.reads), ("writes", &manifest.writes)] {
        let Some(list) = scopes else {
            continue;
        };
        for (i, scope) in list.iter().enumerate() {
            let p = format!("{base}.{field}[{i}]");
            if !is_valid_capability_scope(scope) {
                errs.push(BlockManifestError::new(
                    "invalid_scope",
                    p,
                    format!("invalid {field} scope '{scope}'"),
                ));
            } else if sandboxed && is_wildcard_scope(scope) {
                errs.push(BlockManifestError::new(
                    "capability_denied",
                    p,
                    format!(
                        "wildcard {field} scope '{scope}' is forbidden for non-Ring-1 ({}) blocks",
                        ring.as_str()
                    ),
                ));
            }
        }
    }
}

fn validate_representation(
    offer: &RepresentationOffer,
    base: &str,
    errs: &mut Vec<BlockManifestError>,
) {
    if !is_valid_paradigm_id(&offer.paradigm) {
        errs.push(BlockManifestError::new(
            "invalid_paradigm",
            format!("{base}.paradigm"),
            format!("invalid paradigm identifier '{}'", offer.paradigm),
        ));
    }
    if offer.min_version == 0 || offer.min_version > offer.max_version {
        errs.push(BlockManifestError::new(
            "invalid_version_range",
            base,
            format!(
                "representation version range must satisfy 1 <= min_version <= max_version (got {}..={})",
                offer.min_version, offer.max_version
            ),
        ));
    }
    for (field, items) in [
        ("required_features", &offer.required_features),
        ("optional_features", &offer.optional_features),
        ("catalog_ids", &offer.catalog_ids),
    ] {
        for (i, item) in items.iter().enumerate() {
            if !is_valid_token(item, 128, false) {
                errs.push(BlockManifestError::new(
                    "invalid_feature",
                    format!("{base}.{field}[{i}]"),
                    format!("invalid {field} token '{item}'"),
                ));
            }
        }
    }
    if requires_cold_online_only(&offer.paradigm) && offer.offline != OfflineMode::OnlineOnly {
        errs.push(BlockManifestError::new(
            "invalid_offline_mode",
            format!("{base}.offline"),
            format!(
                "paradigm '{}' must declare offline = \"online_only\"",
                offer.paradigm
            ),
        ));
    }
    if let Some(entry) = &offer.entry {
        if !is_valid_block_rel_path(entry) {
            errs.push(BlockManifestError::new(
                "invalid_entry",
                format!("{base}.entry"),
                format!("entry '{entry}' must be a confined relative path without traversal"),
            ));
        }
    } else if offer.paradigm == PARADIGM_FRAME_V1 {
        errs.push(BlockManifestError::new(
            "missing_entry",
            format!("{base}.entry"),
            "imp.frame@1 representation requires a relative 'entry' path",
        ));
    }
    if let Some(spec_ref) = &offer.spec_ref {
        if !is_valid_block_rel_path(spec_ref) {
            errs.push(BlockManifestError::new(
                "invalid_spec_ref",
                format!("{base}.spec_ref"),
                format!("spec_ref '{spec_ref}' must be a confined relative path without traversal"),
            ));
        }
    }
    if let Some(uri) = &offer.resource_uri {
        if !is_valid_resource_uri(uri) {
            errs.push(BlockManifestError::new(
                "invalid_resource_uri",
                format!("{base}.resource_uri"),
                format!("resource_uri '{uri}' must be a valid 'ui://...' URI without traversal"),
            ));
        }
    }
}

fn validate_method(
    method: &BlockMethodDecl,
    base: &str,
    seen: &mut BTreeSet<String>,
    errs: &mut Vec<BlockManifestError>,
) {
    if !is_lower_slug(&method.name, 64) {
        errs.push(BlockManifestError::new(
            "invalid_method_name",
            format!("{base}.name"),
            format!("invalid method name '{}'", method.name),
        ));
    } else if !seen.insert(method.name.clone()) {
        errs.push(BlockManifestError::new(
            "duplicate_method",
            format!("{base}.name"),
            format!("duplicate method name '{}'", method.name),
        ));
    }
    if let Some(desc) = &method.description {
        if desc.len() > MAX_BLOCK_DESCRIPTION_LEN || desc.chars().any(char::is_control) {
            errs.push(BlockManifestError::new(
                "invalid_description",
                format!("{base}.description"),
                format!("description must be <= {MAX_BLOCK_DESCRIPTION_LEN} bytes without control chars"),
            ));
        }
    }
    if method.offline == MethodOfflineMode::Queueable
        && (method.door != DoorClass::TwoWay || !method.idempotent)
    {
        errs.push(BlockManifestError::new(
            "invalid_method_offline",
            format!("{base}.offline"),
            format!(
                "method '{}' with offline = \"queueable\" must have door = \"two_way\" and idempotent = true",
                method.name
            ),
        ));
    }
    if method.confirm_style.is_some() && method.door != DoorClass::OneWay {
        errs.push(BlockManifestError::new(
            "invalid_confirm_style",
            format!("{base}.confirm_style"),
            format!(
                "method '{}' may only set confirm_style when door = \"one_way\"",
                method.name
            ),
        ));
    }
    validate_schema_obj(
        method.input_schema.as_ref(),
        &format!("{base}.input_schema"),
        errs,
    );
    validate_schema_obj(
        method.output_schema.as_ref(),
        &format!("{base}.output_schema"),
        errs,
    );
}

fn validate_affordance(
    aff: &BlockAffordanceDecl,
    ring: TrustRing,
    base: &str,
    seen: &mut BTreeSet<String>,
    errs: &mut Vec<BlockManifestError>,
) {
    if !is_lower_slug(&aff.name, 64) {
        errs.push(BlockManifestError::new(
            "invalid_affordance_name",
            format!("{base}.name"),
            format!("invalid affordance name '{}'", aff.name),
        ));
    } else if !seen.insert(aff.name.clone()) {
        errs.push(BlockManifestError::new(
            "duplicate_affordance",
            format!("{base}.name"),
            format!("duplicate affordance name '{}'", aff.name),
        ));
    }
    if !ring.is_first_party_plugin() && is_reserved_approval_affordance(&aff.name) {
        errs.push(BlockManifestError::new(
            "forbidden_affordance",
            format!("{base}.name"),
            format!(
                "non-Ring-1 ({}) blocks may not declare reserved approval affordance '{}'",
                ring.as_str(),
                aff.name
            ),
        ));
    }
    if aff.description.trim().is_empty()
        || aff.description.len() > MAX_BLOCK_DESCRIPTION_LEN
        || aff.description.chars().any(char::is_control)
    {
        errs.push(BlockManifestError::new(
            "invalid_description",
            format!("{base}.description"),
            format!(
                "affordance description must be non-empty, <= {MAX_BLOCK_DESCRIPTION_LEN} bytes, without control chars"
            ),
        ));
    }
    for (i, p) in aff.required_paradigms.iter().enumerate() {
        if !is_valid_paradigm_id(p) {
            errs.push(BlockManifestError::new(
                "invalid_paradigm",
                format!("{base}.required_paradigms[{i}]"),
                format!("invalid paradigm identifier '{p}'"),
            ));
        }
    }
    if aff.min_role == Some(PrincipalRole::Agent) {
        errs.push(BlockManifestError::new(
            "invalid_min_role",
            format!("{base}.min_role"),
            "affordance min_role must be a human role (guest, member, admin, or owner)",
        ));
    }
    validate_schema_obj(
        aff.input_schema.as_ref(),
        &format!("{base}.input_schema"),
        errs,
    );
    validate_schema_obj(
        aff.output_schema.as_ref(),
        &format!("{base}.output_schema"),
        errs,
    );
}

// ---------------------------------------------------------------------------
// Legacy `[[widgets]]` read-only `sandboxed` adapter (specs/blocks.md)
// ---------------------------------------------------------------------------

/// Adapts a single legacy `core::plugin::WidgetDecl` (`[[widgets]]`) read-only into a
/// strictly `sandboxed` [`BlockKindDecl`] (`imp.frame@1` or `imp.view@1`, never `imp.module@1`).
pub fn adapt_legacy_widget(
    plugin: &str,
    widget: &WidgetDecl,
) -> Result<BlockKindDecl, BlockManifestError> {
    let plugin_trimmed = plugin.trim();
    if !is_valid_plugin_ident(plugin_trimmed) {
        return Err(BlockManifestError::new(
            "invalid_plugin_name",
            "widgets",
            format!("invalid owning plugin identifier '{plugin}'"),
        ));
    }
    let prefix = plugin_block_prefix(plugin_trimmed);
    let raw_kind = widget.kind.trim();
    if raw_kind.is_empty() {
        return Err(BlockManifestError::new(
            "invalid_kind",
            "widgets.kind",
            "legacy widget kind must not be empty",
        ));
    }
    let kind = if raw_kind.contains('.') {
        raw_kind.to_string()
    } else {
        format!("{prefix}.{}", raw_kind.to_ascii_lowercase())
    };
    let title = if widget.title.trim().is_empty() {
        raw_kind.to_string()
    } else {
        widget.title.trim().to_string()
    };
    let entry = widget
        .entry
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let offer = match widget.infer_mode() {
        WidgetMode::Spec => RepresentationOffer {
            paradigm: PARADIGM_VIEW_V1.to_string(),
            min_version: 1,
            max_version: 1,
            required_features: Vec::new(),
            optional_features: Vec::new(),
            catalog_ids: Vec::new(),
            display_modes: vec![DisplayMode::Pane, DisplayMode::Inline, DisplayMode::Drawer],
            size_slots: Vec::new(),
            offline: OfflineMode::Snapshot,
            entry: None,
            spec_ref: entry,
            resource_uri: None,
        },
        WidgetMode::Iframe | WidgetMode::Module => {
            if entry.is_none() && widget.url.as_deref().is_some_and(|u| !u.trim().is_empty()) {
                return Err(BlockManifestError::new(
                    "unsupported_legacy_widget_url",
                    "widgets.url",
                    format!(
                        "legacy widget '{raw_kind}' uses an external/raw url; imp.frame@1 requires a confined relative entry"
                    ),
                ));
            }
            RepresentationOffer {
                paradigm: PARADIGM_FRAME_V1.to_string(),
                min_version: 1,
                max_version: 1,
                required_features: Vec::new(),
                optional_features: Vec::new(),
                catalog_ids: Vec::new(),
                display_modes: vec![
                    DisplayMode::Pane,
                    DisplayMode::Drawer,
                    DisplayMode::Float,
                    DisplayMode::Fullscreen,
                ],
                size_slots: Vec::new(),
                offline: OfflineMode::OnlineOnly,
                entry,
                spec_ref: None,
                resource_uri: None,
            }
        }
    };

    let mut caps = vec!["ui.read".to_string()];
    let mut reads = Vec::new();
    let mut seen_tables = BTreeSet::new();
    for raw_tbl in &widget.tables {
        let tbl = raw_tbl.trim();
        if tbl.is_empty() || !seen_tables.insert(tbl.to_string()) {
            continue;
        }
        caps.push(format!("state.read:{tbl}"));
        reads.push(tbl.to_string());
    }

    let decl = BlockKindDecl {
        kind,
        title,
        description: None,
        icon: None,
        cardinality: BlockCardinality::Multi,
        keep_alive_detached: false,
        drags: false,
        accepts: Vec::new(),
        capabilities: CapabilityManifest {
            capabilities: caps,
            reads: (!reads.is_empty()).then_some(reads),
            writes: None,
            tainted: None,
        },
        params_schema: None,
        state_schema: None,
        representations: vec![offer],
        methods: Vec::new(),
        affordances: Vec::new(),
    };

    // Always validate against a sandboxed ring (never first-party).
    validate_block_decls(
        plugin_trimmed,
        std::slice::from_ref(&decl),
        TrustRing::Ring2,
    )
    .map_err(|mut errs| errs.remove(0))?;
    Ok(decl)
}

/// Adapts legacy `[[widgets]]` declarations read-only as `sandboxed` blocks, rejects
/// duplicate kinds, and applies Stage-A filtering (clamping Ring 1 down to `Ring2` so
/// legacy `[[widgets]]` never gain first-party trust, and preserving `Ring3b` taint).
pub fn adapt_legacy_widgets(
    plugin: &str,
    widgets: &[WidgetDecl],
    ring: TrustRing,
) -> Result<Vec<BlockKindDecl>, Vec<BlockManifestError>> {
    if widgets.is_empty() {
        return Ok(Vec::new());
    }
    if !ring.allows_domain_blocks() {
        return Err(vec![BlockManifestError::new(
            "ring_forbids_blocks",
            "widgets",
            "Ring 0 is mechanism-only and may not declare legacy [[widgets]]",
        )]);
    }
    let effective_ring = if ring.is_first_party_plugin() {
        TrustRing::Ring2
    } else {
        ring
    };
    let mut errs = Vec::new();
    let mut adapted = Vec::with_capacity(widgets.len());
    let mut seen_kinds = BTreeSet::new();
    for (idx, w) in widgets.iter().enumerate() {
        match adapt_legacy_widget(plugin, w) {
            Ok(decl) => {
                if !seen_kinds.insert(decl.kind.clone()) {
                    errs.push(BlockManifestError::new(
                        "duplicate_kind",
                        format!("widgets[{idx}].kind"),
                        format!("duplicate adapted legacy widget kind '{}'", decl.kind),
                    ));
                } else {
                    adapted.push(decl);
                }
            }
            Err(mut e) => {
                e.path = format!("widgets[{idx}]");
                errs.push(e);
            }
        }
    }
    if !errs.is_empty() {
        return Err(errs);
    }
    Ok(filter_blocks_stage_a(
        &adapted,
        &StageAFilter::for_ring(effective_ring),
    ))
}

// ---------------------------------------------------------------------------
// Stage-A server-side fail-closed filter (specs/blocks.md)
// ---------------------------------------------------------------------------

/// Server-side Stage-A filtering policy applied before advertising `BlockKindDecl`s.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageAFilter {
    pub ring: TrustRing,
    pub tainted: bool,
    pub allow_streams: bool,
    pub read_only_device: bool,
    pub principal_role: Option<PrincipalRole>,
    pub allowed_paradigms: Option<BTreeSet<String>>,
}

impl StageAFilter {
    /// Builds the fail-closed default Stage-A policy for `ring`.
    ///
    /// Streams are enabled by default only for `Ring1a | Ring1b`; `Ring2 | Ring3a`
    /// require an explicit host grant (`allow_streams = true`); `Ring3b` is always
    /// tainted and strictly declarative-only.
    pub fn for_ring(ring: TrustRing) -> Self {
        Self {
            ring,
            tainted: ring.is_tainted_by_default(),
            allow_streams: ring.is_first_party_plugin(),
            read_only_device: false,
            principal_role: None,
            allowed_paradigms: None,
        }
    }
}

/// Returns `true` iff `paradigm` survives server-side Stage-A filtering under `filter`.
pub fn is_paradigm_allowed(paradigm: &str, filter: &StageAFilter) -> bool {
    if !is_valid_paradigm_id(paradigm) {
        return false;
    }
    if let Some(ceiling) = &filter.allowed_paradigms {
        if !ceiling.contains(paradigm) {
            return false;
        }
    }
    let tainted = filter.tainted || filter.ring.is_tainted_by_default();
    match filter.ring {
        TrustRing::Ring0 => false,
        TrustRing::Ring1a | TrustRing::Ring1b => {
            if tainted {
                paradigm == PARADIGM_MODULE_V1 || is_declarative_paradigm(paradigm)
            } else if is_stream_paradigm(paradigm) {
                filter.allow_streams
            } else {
                true
            }
        }
        TrustRing::Ring2 | TrustRing::Ring3a => {
            if tainted {
                is_declarative_paradigm(paradigm)
            } else if is_declarative_paradigm(paradigm)
                || matches!(paradigm, PARADIGM_FRAME_V1 | PARADIGM_MCP_APP)
            {
                true
            } else if is_stream_paradigm(paradigm) {
                filter.allow_streams
            } else {
                // Fail closed: strip imp.module@* and unrecognized future paradigms
                // whose trust boundary this server cannot verify.
                false
            }
        }
        TrustRing::Ring3b => is_declarative_paradigm(paradigm),
    }
}

/// Filters a slice of [`RepresentationOffer`]s fail-closed under `filter`, preserving order.
pub fn filter_representations_stage_a(
    offers: &[RepresentationOffer],
    filter: &StageAFilter,
) -> Vec<RepresentationOffer> {
    offers
        .iter()
        .filter(|o| is_paradigm_allowed(&o.paradigm, filter))
        .cloned()
        .collect()
}

/// Applies Stage-A trust, taint, device-scope, and role filtering to one [`BlockKindDecl`].
pub fn filter_block_stage_a(block: &BlockKindDecl, filter: &StageAFilter) -> BlockKindDecl {
    let mut out = block.clone();
    if !filter.ring.allows_domain_blocks() {
        out.representations.clear();
        out.methods.clear();
        out.affordances.clear();
        out.capabilities = CapabilityManifest::default();
        return out;
    }

    let eff_tainted = filter.tainted
        || filter.ring.is_tainted_by_default()
        || block.capabilities.tainted == Some(true);
    let mut eff_filter = filter.clone();
    eff_filter.tainted = eff_tainted;

    out.representations = filter_representations_stage_a(&block.representations, &eff_filter);

    let mut caps = clamp_tainted_manifest(&block.capabilities, eff_tainted);
    if !filter.ring.is_first_party_plugin() {
        caps.reads = caps.reads.map(|r| {
            r.into_iter()
                .filter(|s| is_valid_capability_scope(s) && !is_wildcard_scope(s))
                .collect()
        });
        caps.writes = caps.writes.map(|w| {
            w.into_iter()
                .filter(|s| is_valid_capability_scope(s) && !is_wildcard_scope(s))
                .collect()
        });
        let has_reads = caps.reads.as_ref().is_some_and(|r| !r.is_empty());
        let has_writes = caps.writes.as_ref().is_some_and(|w| !w.is_empty());
        caps.capabilities.retain(|c| {
            !is_forbidden_sandboxed_capability(c)
                && (c != "state.read" || has_reads)
                && (c != "state.write" || has_writes)
        });
    }
    if filter.read_only_device {
        caps.capabilities.retain(|c| !is_mutating_capability(c));
        caps.writes = None;
    }
    out.capabilities = caps;

    if eff_tainted || filter.read_only_device {
        out.methods.retain(|m| m.door == DoorClass::Read);
    }

    out.affordances.retain(|a| {
        if (!filter.ring.is_first_party_plugin() || filter.read_only_device || eff_tainted)
            && is_reserved_approval_affordance(&a.name)
        {
            return false;
        }
        if let Some(role) = filter.principal_role {
            if role == PrincipalRole::Agent || a.min_role.is_some_and(|min| role < min) {
                return false;
            }
        }
        true
    });

    out
}

/// Applies Stage-A filtering across a slice of [`BlockKindDecl`]s (returns empty for `Ring0`).
pub fn filter_blocks_stage_a(decls: &[BlockKindDecl], filter: &StageAFilter) -> Vec<BlockKindDecl> {
    if !filter.ring.allows_domain_blocks() {
        return Vec::new();
    }
    decls
        .iter()
        .map(|d| filter_block_stage_a(d, filter))
        .collect()
}
