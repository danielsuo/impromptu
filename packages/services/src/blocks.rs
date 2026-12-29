//! Re-exported from `impromptu_ui_manifest::blocks` for backward compatibility (`W3.1`),
//! bridging `crate::rbac::PrincipalRole` and `impromptu_core::tool::DoorClass`.

use crate::rbac::PrincipalRole;
use impromptu_core::plugin::WidgetDecl;
use impromptu_core::tool::DoorClass;
use impromptu_ui_manifest::blocks as um;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;

pub use impromptu_ui_manifest::blocks::{
    clamp_tainted_manifest, has_proto_key, is_declarative_paradigm,
    is_forbidden_sandboxed_capability, is_proto_segment, is_stream_paradigm,
    is_taint_safe_capability, is_valid_block_kind, is_valid_block_rel_path,
    is_valid_capability_scope, is_valid_paradigm_id, is_valid_resource_uri, is_valid_ui_capability,
    is_wildcard_scope, plugin_block_prefix, AffordanceAsyncMode, AffordanceFallback,
    BlockCardinality, BlockManifestError, BrowserTrust, CapabilityManifest, ConfirmStyle,
    DisplayMode, InterruptClass, MethodOfflineMode, MethodVisibility, Modality, OfflineMode,
    RepresentationOffer, SizeSlot, TrustRing, LEGACY_WIDGET_TRUST, MAX_BLOCKS_PER_PLUGIN,
    MAX_BLOCK_DESCRIPTION_LEN, MAX_BLOCK_PATH_LEN, MAX_BLOCK_TITLE_LEN, MAX_CAPABILITY_SCOPE_LEN,
    MAX_PARADIGM_ID_LEN, MAX_RESOURCE_URI_LEN, PARADIGM_A2UI_V1, PARADIGM_DOC_V1,
    PARADIGM_FRAME_V1, PARADIGM_MARKDOWN_V1, PARADIGM_MCP_APP, PARADIGM_MODULE_V1,
    PARADIGM_STREAM_BYTES_V1, PARADIGM_STREAM_PTY_V1, PARADIGM_VIEW_V1,
};

fn role_from_um(r: um::PrincipalRole) -> PrincipalRole {
    match r {
        um::PrincipalRole::Guest => PrincipalRole::Guest,
        um::PrincipalRole::Agent => PrincipalRole::Agent,
        um::PrincipalRole::Member => PrincipalRole::Member,
        um::PrincipalRole::Admin => PrincipalRole::Admin,
        um::PrincipalRole::Owner => PrincipalRole::Owner,
    }
}

fn role_to_um(r: PrincipalRole) -> um::PrincipalRole {
    match r {
        PrincipalRole::Guest => um::PrincipalRole::Guest,
        PrincipalRole::Agent => um::PrincipalRole::Agent,
        PrincipalRole::Member => um::PrincipalRole::Member,
        PrincipalRole::Admin => um::PrincipalRole::Admin,
        PrincipalRole::Owner => um::PrincipalRole::Owner,
    }
}

fn default_method_visibility() -> Vec<MethodVisibility> {
    vec![MethodVisibility::Model, MethodVisibility::App]
}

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

impl From<um::BlockMethodDecl> for BlockMethodDecl {
    fn from(m: um::BlockMethodDecl) -> Self {
        Self {
            name: m.name,
            description: m.description,
            door: m.door,
            visibility: m.visibility,
            idempotent: m.idempotent,
            offline: m.offline,
            confirm_style: m.confirm_style,
            prompt_lock: m.prompt_lock,
            input_schema: m.input_schema,
            output_schema: m.output_schema,
        }
    }
}

impl From<BlockMethodDecl> for um::BlockMethodDecl {
    fn from(m: BlockMethodDecl) -> Self {
        Self {
            name: m.name,
            description: m.description,
            door: m.door,
            visibility: m.visibility,
            idempotent: m.idempotent,
            offline: m.offline,
            confirm_style: m.confirm_style,
            prompt_lock: m.prompt_lock,
            input_schema: m.input_schema,
            output_schema: m.output_schema,
        }
    }
}

impl From<um::BlockAffordanceDecl> for BlockAffordanceDecl {
    fn from(a: um::BlockAffordanceDecl) -> Self {
        Self {
            name: a.name,
            description: a.description,
            required_paradigms: a.required_paradigms,
            required_modalities: a.required_modalities,
            fallback: a.fallback,
            async_mode: a.async_mode,
            min_role: a.min_role.map(role_from_um),
            interrupt_class: a.interrupt_class,
            input_schema: a.input_schema,
            output_schema: a.output_schema,
        }
    }
}

impl From<BlockAffordanceDecl> for um::BlockAffordanceDecl {
    fn from(a: BlockAffordanceDecl) -> Self {
        Self {
            name: a.name,
            description: a.description,
            required_paradigms: a.required_paradigms,
            required_modalities: a.required_modalities,
            fallback: a.fallback,
            async_mode: a.async_mode,
            min_role: a.min_role.map(role_to_um),
            interrupt_class: a.interrupt_class,
            input_schema: a.input_schema,
            output_schema: a.output_schema,
        }
    }
}

impl From<um::BlockKindDecl> for BlockKindDecl {
    fn from(b: um::BlockKindDecl) -> Self {
        Self {
            kind: b.kind,
            title: b.title,
            description: b.description,
            icon: b.icon,
            cardinality: b.cardinality,
            keep_alive_detached: b.keep_alive_detached,
            drags: b.drags,
            accepts: b.accepts,
            capabilities: b.capabilities,
            params_schema: b.params_schema,
            state_schema: b.state_schema,
            representations: b.representations,
            methods: b.methods.into_iter().map(Into::into).collect(),
            affordances: b.affordances.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<BlockKindDecl> for um::BlockKindDecl {
    fn from(b: BlockKindDecl) -> Self {
        Self {
            kind: b.kind,
            title: b.title,
            description: b.description,
            icon: b.icon,
            cardinality: b.cardinality,
            keep_alive_detached: b.keep_alive_detached,
            drags: b.drags,
            accepts: b.accepts,
            capabilities: b.capabilities,
            params_schema: b.params_schema,
            state_schema: b.state_schema,
            representations: b.representations,
            methods: b.methods.into_iter().map(Into::into).collect(),
            affordances: b.affordances.into_iter().map(Into::into).collect(),
        }
    }
}

pub fn parse_ui_blocks_toml(
    plugin: &str,
    raw_toml: &str,
    ring: TrustRing,
) -> Result<Vec<BlockKindDecl>, Vec<BlockManifestError>> {
    um::parse_ui_blocks_toml(plugin, raw_toml, ring)
        .map(|v| v.into_iter().map(Into::into).collect())
}

pub fn parse_ui_blocks_from_ui_table(
    plugin: &str,
    ui_table: &toml::Table,
    ring: TrustRing,
) -> Result<Vec<BlockKindDecl>, Vec<BlockManifestError>> {
    um::parse_ui_blocks_from_ui_table(plugin, ui_table, ring)
        .map(|v| v.into_iter().map(Into::into).collect())
}

pub fn validate_block_decls(
    plugin: &str,
    decls: &[BlockKindDecl],
    ring: TrustRing,
) -> Result<(), Vec<BlockManifestError>> {
    let converted: Vec<um::BlockKindDecl> = decls.iter().cloned().map(Into::into).collect();
    um::validate_block_decls(plugin, &converted, ring)
}

pub fn adapt_legacy_widget(
    plugin: &str,
    widget: &WidgetDecl,
) -> Result<BlockKindDecl, BlockManifestError> {
    um::adapt_legacy_widget(plugin, widget).map(Into::into)
}

pub fn adapt_legacy_widgets(
    plugin: &str,
    widgets: &[WidgetDecl],
    ring: TrustRing,
) -> Result<Vec<BlockKindDecl>, Vec<BlockManifestError>> {
    um::adapt_legacy_widgets(plugin, widgets, ring).map(|v| v.into_iter().map(Into::into).collect())
}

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
    pub fn for_ring(ring: TrustRing) -> Self {
        let inner = um::StageAFilter::for_ring(ring);
        Self {
            ring: inner.ring,
            tainted: inner.tainted,
            allow_streams: inner.allow_streams,
            read_only_device: inner.read_only_device,
            principal_role: inner.principal_role.map(role_from_um),
            allowed_paradigms: inner.allowed_paradigms,
        }
    }

    fn to_um(&self) -> um::StageAFilter {
        um::StageAFilter {
            ring: self.ring,
            tainted: self.tainted,
            allow_streams: self.allow_streams,
            read_only_device: self.read_only_device,
            principal_role: self.principal_role.map(role_to_um),
            allowed_paradigms: self.allowed_paradigms.clone(),
        }
    }
}

pub fn is_paradigm_allowed(paradigm: &str, filter: &StageAFilter) -> bool {
    um::is_paradigm_allowed(paradigm, &filter.to_um())
}

pub fn filter_representations_stage_a(
    offers: &[RepresentationOffer],
    filter: &StageAFilter,
) -> Vec<RepresentationOffer> {
    um::filter_representations_stage_a(offers, &filter.to_um())
}

pub fn filter_block_stage_a(block: &BlockKindDecl, filter: &StageAFilter) -> BlockKindDecl {
    um::filter_block_stage_a(&block.clone().into(), &filter.to_um()).into()
}

pub fn filter_blocks_stage_a(decls: &[BlockKindDecl], filter: &StageAFilter) -> Vec<BlockKindDecl> {
    let converted: Vec<um::BlockKindDecl> = decls.iter().cloned().map(Into::into).collect();
    um::filter_blocks_stage_a(&converted, &filter.to_um())
        .into_iter()
        .map(Into::into)
        .collect()
}
