//! Headless declarative `[[ui.pages]]` manifest parsing, fail-closed validation, and
//! Workbench page-isolation helpers shared by `impromptu_ui` and G8 (`specs/workbench.md` §7).

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

pub const MAX_PAGE_ID_LEN: usize = 32;
pub const MAX_PAGES_PER_PLUGIN: usize = 8;
pub const MAX_ALIASES_PER_PAGE: usize = 8;
pub const MAX_AUX_VIEWS_PER_PAGE: usize = 4;
pub const MAX_AUX_VIEW_ROWS: u8 = 5;
pub const DEFAULT_AUX_VIEW_ROWS: u8 = 5;
pub const MAX_PARAMS_PER_PAGE: usize = 16;
const MAX_TITLE_CHARS: usize = 48;
const MAX_DESCRIPTION_CHARS: usize = 160;
const MAX_ARIA_LABEL_CHARS: usize = 64;
const MAX_ICON_LEN: usize = 32;
const MAX_WIDGET_SEG_LEN: usize = 63;
const MAX_PERSIST_KEY_LEN: usize = 64;
const MAX_PARAM_KEY_LEN: usize = 32;
const MAX_PARAM_DEFAULT_CHARS: usize = 64;
const MAX_SEARCH_PLACEHOLDER_CHARS: usize = 160;
const MAX_NODE_TAG_TIERS: usize = 6;
const MAX_ROW_TABLE_TIERS: usize = 4;
const MAX_OFFLINE_TIER_ITEMS: usize = 8;
const MAX_OFFLINE_TAG_CHARS: usize = 64;
const MAX_OFFLINE_TABLE_LEN: usize = 64;
const MAX_NAV_ORDER: i32 = 999;
const DEFAULT_NAV_ORDER: i32 = 50;
const DEFAULT_PRIMARY_PRIORITY: i32 = 500;
const DEFAULT_SECONDARY_PRIORITY: i32 = 900;
const SETTINGS_FALLBACK_PRIORITY: i32 = 1000;
const DEFAULT_SPLIT_RATIOS: [f64; 2] = [0.60, 0.40];
const DEFAULT_SPLIT_MIN_SIZES_PX: [u32; 2] = [340, 300];
const DEFAULT_SPLIT_DRAWER_BELOW_PX: u32 = 1120;
const DEFAULT_SPLIT_STACK_BELOW_PX: u32 = 768;
const DEFAULT_OFFLINE_ROW_BUDGET_PCT: u8 = 25;
const DEFAULT_OFFLINE_EDGE_BUDGET_PCT: u8 = 15;

pub const UI_SHELL_CONTRACT: &str = "ui_shell";
pub const UI_SHELL_CONTRACT_VERSION: u32 = 1;
pub const SETTINGS_PAGE_ID: &str = "settings";

/// Declarative UI-shell contract role derived from a first-party manifest's
/// `[contracts] ui_shell = 1` (`specs/packages.md` §§2.6, 3.3, 3.5).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UiPageOwnerRole {
    #[default]
    Standard,
    UiShell,
}

impl UiPageOwnerRole {
    pub const fn from_ui_shell(is_ui_shell: bool) -> Self {
        if is_ui_shell {
            Self::UiShell
        } else {
            Self::Standard
        }
    }

    pub const fn is_ui_shell(self) -> bool {
        matches!(self, Self::UiShell)
    }
}

/// Returns `true` when a parsed `[contracts]` table declares `ui_shell = 1`.
pub fn contracts_declare_ui_shell(contracts: &BTreeMap<String, u32>) -> bool {
    contracts.get(UI_SHELL_CONTRACT).copied() == Some(UI_SHELL_CONTRACT_VERSION)
}

/// Returns `true` when a raw TOML plugin manifest declares `[contracts] ui_shell = 1`.
pub fn toml_declares_ui_shell(root: &toml::Value) -> bool {
    root.get("contracts")
        .and_then(toml::Value::as_table)
        .and_then(|c| c.get(UI_SHELL_CONTRACT))
        .and_then(toml::Value::as_integer)
        == Some(i64::from(UI_SHELL_CONTRACT_VERSION))
}

pub const SHELL_RESERVED_PAGE_IDS: &[&str] = &[
    "settings", "default", "omnibox", "feedback", "back", "thread", "empty",
];

pub const SHELL_RESERVED_SLASH_TRIGGERS: &[&str] = &[
    "back", "settings", "feedback", "theme", "focus", "contrast", "density", "motion", "layout",
    "swap", "float", "refresh", "reload",
];

pub const RESERVED_PARAM_KEYS: &[&str] = &["view", "layout", "token"];

/// Validates a canonical Workbench page, alias, or `/<slash>` identifier (`^[a-z][a-z0-9_-]{0,31}$`).
pub fn is_valid_page_id(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    matches!(bytes.first(), Some(b'a'..=b'z'))
        && bytes.len() <= MAX_PAGE_ID_LEN
        && bytes[1..]
            .iter()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
}

fn is_valid_icon_slug(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    matches!(bytes.first(), Some(b'a'..=b'z'))
        && bytes.len() <= MAX_ICON_LEN
        && bytes[1..]
            .iter()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
}

fn is_valid_param_key(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    matches!(bytes.first(), Some(b'a'..=b'z'))
        && bytes.len() <= MAX_PARAM_KEY_LEN
        && bytes[1..]
            .iter()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_'))
        && !RESERVED_PARAM_KEYS.contains(&raw)
}

fn is_valid_persist_key(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    matches!(bytes.first(), Some(b'a'..=b'z'))
        && bytes.len() <= MAX_PERSIST_KEY_LEN
        && bytes[1..]
            .iter()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-'))
}

fn is_valid_table_ident(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    matches!(bytes.first(), Some(b'a'..=b'z'))
        && bytes.len() <= MAX_OFFLINE_TABLE_LEN
        && bytes[1..]
            .iter()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_'))
}

fn is_valid_widget_seg(seg: &str) -> bool {
    let bytes = seg.as_bytes();
    matches!(bytes.first(), Some(b'a'..=b'z'))
        && bytes.len() <= MAX_WIDGET_SEG_LEN
        && bytes[1..]
            .iter()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
}

fn validate_owned_widget_kind(plugin: &str, raw: &str, field: &str) -> Result<String, String> {
    let Some((prefix, kind)) = raw.split_once('.') else {
        return Err(format!("{field} '{raw}' must match <plugin_prefix>.<kind>"));
    };
    if kind.contains('.') || !is_valid_widget_seg(prefix) || !is_valid_widget_seg(kind) {
        return Err(format!(
            "{field} '{raw}' must match ^[a-z][a-z0-9_-]{{0,62}}\\.[a-z][a-z0-9_-]{{0,62}}$"
        ));
    }
    let normalized = plugin.replace('-', "_");
    if prefix != plugin && prefix != normalized {
        return Err(format!(
            "{field} '{raw}' must use owning plugin prefix '{plugin}.' or '{normalized}.'"
        ));
    }
    Ok(raw.to_string())
}

/// Validates a confined relative `ui/dist/<rel>.{js,mjs}` frame module path (zero scheme,
/// authority, traversal, dotfile, backslash, query, or fragment).
pub fn validate_frame_entry_path(raw: &str, field: &str) -> Result<String, String> {
    if raw.contains('\\') || raw.contains(':') || raw.contains('?') || raw.contains('#') {
        return Err(format!(
            "{field} '{raw}' must be a clean relative ui/dist/<rel>.{{js,mjs}} path"
        ));
    }
    let Some(tail) = raw.strip_prefix("ui/dist/") else {
        return Err(format!("{field} '{raw}' must reside under ui/dist/"));
    };
    if tail.is_empty() || tail.ends_with('/') {
        return Err(format!("{field} '{raw}' must name a .js or .mjs module"));
    }
    let is_js = tail.ends_with(".js") || tail.ends_with(".mjs");
    if !is_js {
        return Err(format!("{field} '{raw}' must end with .js or .mjs"));
    }
    for seg in tail.split('/') {
        if seg.is_empty()
            || seg.starts_with('.')
            || !seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return Err(format!("{field} '{raw}' contains an invalid path segment"));
        }
    }
    let fname = tail.rsplit('/').next().unwrap_or("");
    let stem = fname
        .strip_suffix(".js")
        .or_else(|| fname.strip_suffix(".mjs"))
        .unwrap_or("");
    if stem.is_empty() {
        return Err(format!("{field} '{raw}' must have a non-empty module filename"));
    }
    Ok(raw.to_string())
}

fn validate_single_line_text(raw: &str, max_chars: usize, field: &str) -> Result<String, String> {
    if raw.chars().any(char::is_control) {
        return Err(format!("{field} must not contain control characters or newlines"));
    }
    let trimmed = raw.trim();
    let count = trimmed.chars().count();
    if count == 0 || count > max_chars {
        return Err(format!("{field} must be 1..={max_chars} characters"));
    }
    Ok(trimmed.to_string())
}

fn validate_param_value(raw: &str, field: &str) -> Result<String, String> {
    if raw.chars().any(char::is_control) {
        return Err(format!("{field} must not contain control characters"));
    }
    if raw.chars().count() > MAX_PARAM_DEFAULT_CHARS {
        return Err(format!(
            "{field} exceeds maximum length of {MAX_PARAM_DEFAULT_CHARS} characters"
        ));
    }
    Ok(raw.to_string())
}

fn is_reserved_page_id_for_role(role: UiPageOwnerRole, id: &str) -> bool {
    if role.is_ui_shell() && id == SETTINGS_PAGE_ID {
        return false;
    }
    SHELL_RESERVED_PAGE_IDS.contains(&id)
}

fn is_reserved_slash_for_role(role: UiPageOwnerRole, slash: &str) -> bool {
    if role.is_ui_shell() && slash == SETTINGS_PAGE_ID {
        return false;
    }
    SHELL_RESERVED_SLASH_TRIGGERS.contains(&slash)
}

const fn default_true() -> bool {
    true
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MvpPageNav {
    #[default]
    Primary,
    Actions,
    None,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MvpPageMode {
    #[default]
    Module,
    Frame,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MvpPageLayout {
    #[default]
    Pane,
    Split,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MvpPageSplitDecl {
    pub ratios: [f64; 2],
    pub min_sizes_px: [u32; 2],
    pub persist_key: String,
    pub allow_swap_float: bool,
    pub drawer_below_px: u32,
    pub stack_below_px: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MvpPageAliasDecl {
    pub id: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slash_arg_param: Option<String>,
    pub omnibox: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MvpPageSearchDecl {
    pub enabled: bool,
    pub label: String,
    pub placeholder: String,
    pub icon: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail_placeholder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail_action_id: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MvpPageAuxContext {
    #[default]
    Hover,
    Glance,
    Inline,
}

impl MvpPageAuxContext {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hover => "hover",
            Self::Glance => "glance",
            Self::Inline => "inline",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MvpPageAuxParadigm {
    #[default]
    #[serde(rename = "imp.view@1")]
    ImpViewV1,
    #[serde(rename = "imp.doc@1")]
    ImpDocV1,
    #[serde(rename = "imp.module@1")]
    ImpModuleV1,
}

impl MvpPageAuxParadigm {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ImpViewV1 => "imp.view@1",
            Self::ImpDocV1 => "imp.doc@1",
            Self::ImpModuleV1 => "imp.module@1",
        }
    }

    pub const fn is_declarative(self) -> bool {
        matches!(self, Self::ImpViewV1 | Self::ImpDocV1)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MvpPageAuxSizeSlot {
    #[default]
    Sm,
    Md,
}

impl MvpPageAuxSizeSlot {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sm => "sm",
            Self::Md => "md",
        }
    }
}

const fn is_false(v: &bool) -> bool {
    !*v
}

/// Validated plugin-owned `[[ui.pages.aux_views]]` auxiliary sub-view declaration reusable across
/// `hover`, `glance`, and `inline` contexts (`specs/workbench.md`, `specs/views.md`).
/// `spec_url`, `capabilities`, and `tainted` are server-derived during provenance filtering and
/// asset-tree binding and are never self-asserted in `plugin.toml`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MvpPageAuxViewDecl {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub contexts: Vec<MvpPageAuxContext>,
    pub paradigm: MvpPageAuxParadigm,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub block: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spec_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spec_url: Option<String>,
    pub size_slot: MvpPageAuxSizeSlot,
    pub max_rows: u8,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub tainted: bool,
}

/// Validates a confined plugin-relative declarative `aux_views[].spec_ref` path
/// (`ui/<rel>.json` or `assets/<rel>.json`, outside `dist/`; zero traversal, dotfile,
/// scheme, proto segment, or executable extension). Only `ui/` and `assets/` are indexed in
/// plugin asset trees and servable via `/plugin-assets/<plugin>/<sha16>/*`.
pub fn validate_aux_spec_ref_path(raw: &str, field: &str) -> Result<String, String> {
    if !crate::blocks::is_valid_block_rel_path(raw) {
        return Err(format!(
            "{field} '{raw}' must be a confined relative path without traversal or dotfiles"
        ));
    }
    let allowed_root = raw.starts_with("ui/") || raw.starts_with("assets/");
    if !allowed_root
        || raw.starts_with("ui/dist/")
        || raw.starts_with("assets/dist/")
        || raw.starts_with("assets/ui/dist/")
    {
        return Err(format!(
            "{field} '{raw}' must reside under ui/ or assets/ (outside dist/)"
        ));
    }
    if !raw.ends_with(".json") {
        return Err(format!("{field} '{raw}' must end with .json"));
    }
    let leaf = raw.rsplit('/').next().unwrap_or("");
    if leaf.strip_suffix(".json").unwrap_or("").is_empty() {
        return Err(format!("{field} '{raw}' must have a non-empty filename"));
    }
    Ok(raw.to_string())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MvpPageOfflineDecl {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub node_tag_tiers: Vec<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub row_table_tiers: Vec<Vec<String>>,
    pub row_budget_pct: u8,
    pub edge_budget_pct: u8,
}

/// Validated plugin-owned `[[ui.pages]]` descriptor. Before asset-tree binding, `frame_entry` and
/// `detail_frame_entry` store confined `ui/dist/<rel>.{js,mjs}` keys; `bind_pages_to_tree` verifies
/// them against `CachedPluginTree` and stamps unprefixed `/plugin-assets/<plugin>/<sha16>/...` URLs
/// into `frame_url` / `detail_frame_url`, which `serialize_page_for_wire` prefixes with `base_path`.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MvpPluginPageDecl {
    pub id: String,
    pub title: String,
    pub description: String,
    pub icon: String,
    pub aria_label: String,
    pub nav: MvpPageNav,
    pub nav_order: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nav_widget: Option<String>,
    pub default_priority: i32,
    pub mode: MvpPageMode,
    pub layout: MvpPageLayout,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub widget: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail_widget: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail_frame_url: Option<String>,
    #[serde(skip)]
    pub frame_entry: Option<String>,
    #[serde(skip)]
    pub detail_frame_entry: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail_param: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub split: Option<MvpPageSplitDecl>,
    pub params: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub param_defaults: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope_param: Option<String>,
    pub filter_params: Vec<String>,
    pub keep_inactive_filters: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unwind_params: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<MvpPageAliasDecl>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aux_views: Vec<MvpPageAuxViewDecl>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slash_arg_param: Option<String>,
    pub omnibox: bool,
    pub focus: bool,
    pub search: MvpPageSearchDecl,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offline: Option<MvpPageOfflineDecl>,
}

impl MvpPluginPageDecl {
    /// Returns a copy with `frame_url`, `detail_frame_url`, and `aux_views[*].spec_url` prefixed by `base_path`.
    pub fn for_wire(&self, base_path: &str) -> Self {
        let prefix = |u: &str| {
            if base_path.is_empty() {
                u.to_string()
            } else {
                format!("{base_path}{u}")
            }
        };
        let mut out = self.clone();
        out.frame_url = out.frame_url.as_deref().map(prefix);
        out.detail_frame_url = out.detail_frame_url.as_deref().map(prefix);
        for aux in &mut out.aux_views {
            aux.spec_url = aux.spec_url.as_deref().map(prefix);
        }
        out
    }
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct TomlPluginPageSplit {
    #[serde(default)]
    ratios: Option<[f64; 2]>,
    #[serde(default)]
    min_sizes_px: Option<[u32; 2]>,
    #[serde(default)]
    persist_key: Option<String>,
    #[serde(default)]
    allow_swap_float: bool,
    #[serde(default)]
    drawer_below_px: Option<u32>,
    #[serde(default)]
    stack_below_px: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TomlPluginPageAlias {
    id: String,
    #[serde(default)]
    params: BTreeMap<String, String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    icon: Option<String>,
    #[serde(default)]
    slash: Option<String>,
    #[serde(default)]
    slash_arg_param: Option<String>,
    #[serde(default = "default_true")]
    omnibox: bool,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct TomlPluginPageSearch {
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    placeholder: Option<String>,
    #[serde(default)]
    icon: Option<String>,
    #[serde(default)]
    detail_label: Option<String>,
    #[serde(default)]
    detail_placeholder: Option<String>,
    #[serde(default)]
    detail_action_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TomlPluginPageAuxView {
    id: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    contexts: Vec<MvpPageAuxContext>,
    #[serde(default)]
    paradigm: Option<MvpPageAuxParadigm>,
    #[serde(default)]
    block: Option<String>,
    #[serde(default)]
    spec_ref: Option<String>,
    #[serde(default)]
    size_slot: MvpPageAuxSizeSlot,
    #[serde(default)]
    max_rows: Option<u8>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct TomlPluginPageOffline {
    #[serde(default)]
    node_tag_tiers: Vec<Vec<String>>,
    #[serde(default)]
    row_table_tiers: Vec<Vec<String>>,
    #[serde(default)]
    row_budget_pct: Option<u8>,
    #[serde(default)]
    edge_budget_pct: Option<u8>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TomlPluginPage {
    id: String,
    title: String,
    #[serde(default)]
    description: Option<String>,
    icon: String,
    #[serde(default)]
    aria_label: Option<String>,
    #[serde(default)]
    nav: MvpPageNav,
    #[serde(default)]
    nav_order: Option<i32>,
    #[serde(default)]
    nav_widget: Option<String>,
    #[serde(default)]
    default_priority: Option<i32>,
    #[serde(default)]
    mode: MvpPageMode,
    #[serde(default)]
    layout: MvpPageLayout,
    #[serde(default)]
    widget: Option<String>,
    #[serde(default)]
    detail_widget: Option<String>,
    #[serde(default)]
    frame_entry: Option<String>,
    #[serde(default)]
    detail_frame_entry: Option<String>,
    #[serde(default)]
    detail_title: Option<String>,
    #[serde(default)]
    detail_param: Option<String>,
    #[serde(default)]
    split: Option<TomlPluginPageSplit>,
    #[serde(default)]
    params: Vec<String>,
    #[serde(default)]
    param_defaults: BTreeMap<String, String>,
    #[serde(default)]
    scope_param: Option<String>,
    #[serde(default)]
    filter_params: Vec<String>,
    #[serde(default = "default_true")]
    keep_inactive_filters: bool,
    #[serde(default)]
    unwind_params: Vec<String>,
    #[serde(default)]
    aliases: Vec<TomlPluginPageAlias>,
    #[serde(default)]
    aux_views: Vec<TomlPluginPageAuxView>,
    #[serde(default)]
    slash: Option<String>,
    #[serde(default)]
    slash_arg_param: Option<String>,
    #[serde(default = "default_true")]
    omnibox: bool,
    #[serde(default = "default_true")]
    focus: bool,
    #[serde(default)]
    search: Option<TomlPluginPageSearch>,
    #[serde(default)]
    offline: Option<TomlPluginPageOffline>,
}

fn resolve_slash_field(
    plugin: &str,
    role: UiPageOwnerRole,
    subject: &str,
    raw: Option<String>,
    default_slash: Option<&str>,
    strict_reserved: bool,
    warnings: &mut Vec<String>,
) -> Result<Option<String>, String> {
    let candidate = match raw {
        None => match default_slash {
            Some(d) => d.to_string(),
            None => return Ok(None),
        },
        Some(s) if s.is_empty() => return Ok(None),
        Some(s) => {
            if !is_valid_page_id(&s) {
                return Err(format!(
                    "{subject} slash '{s}' must be empty or match ^[a-z][a-z0-9_-]{{0,31}}$"
                ));
            }
            s
        }
    };
    if is_reserved_slash_for_role(role, &candidate) {
        if strict_reserved {
            return Err(format!(
                "{subject} slash '{candidate}' is reserved by the Workbench shell"
            ));
        }
        warnings.push(format!(
            "[impromptu-ui] warning: plugin '{plugin}' reserved [[ui.pages]] slash '{candidate}' on {subject} ignored"
        ));
        return Ok(None);
    }
    Ok(Some(candidate))
}

fn validate_split(
    page_id: &str,
    raw: Option<TomlPluginPageSplit>,
) -> Result<MvpPageSplitDecl, String> {
    let cfg = raw.unwrap_or_default();
    let ratios = cfg.ratios.unwrap_or(DEFAULT_SPLIT_RATIOS);
    for (idx, r) in ratios.iter().copied().enumerate() {
        if !r.is_finite() || !(0.20..=0.80).contains(&r) {
            return Err(format!(
                "page '{page_id}' split.ratios[{idx}] ({r}) must be in 0.20..=0.80"
            ));
        }
    }
    if ((ratios[0] + ratios[1]) - 1.0).abs() > 0.001 {
        return Err(format!(
            "page '{page_id}' split.ratios must sum to 1.0 +/- 0.001 (got {})",
            ratios[0] + ratios[1]
        ));
    }
    let min_sizes_px = cfg.min_sizes_px.unwrap_or(DEFAULT_SPLIT_MIN_SIZES_PX);
    for (idx, sz) in min_sizes_px.iter().copied().enumerate() {
        if !(200..=960).contains(&sz) {
            return Err(format!(
                "page '{page_id}' split.min_sizes_px[{idx}] ({sz}) must be in 200..=960"
            ));
        }
    }
    let persist_key = match cfg.persist_key {
        Some(pk) => {
            if !is_valid_persist_key(&pk) {
                return Err(format!(
                    "page '{page_id}' split.persist_key '{pk}' must match ^[a-z][a-z0-9._-]{{0,63}}$"
                ));
            }
            pk
        }
        None => format!("page.{page_id}.split"),
    };
    let drawer_below_px = cfg.drawer_below_px.unwrap_or(DEFAULT_SPLIT_DRAWER_BELOW_PX);
    let stack_below_px = cfg.stack_below_px.unwrap_or(DEFAULT_SPLIT_STACK_BELOW_PX);
    if stack_below_px == 0 || stack_below_px >= drawer_below_px {
        return Err(format!(
            "page '{page_id}' split.stack_below_px ({stack_below_px}) must be in 1..drawer_below_px ({drawer_below_px})"
        ));
    }
    Ok(MvpPageSplitDecl {
        ratios,
        min_sizes_px,
        persist_key,
        allow_swap_float: cfg.allow_swap_float,
        drawer_below_px,
        stack_below_px,
    })
}

fn validate_search(
    page_id: &str,
    title: &str,
    page_icon: &str,
    layout: MvpPageLayout,
    detail_title: Option<&str>,
    raw: Option<TomlPluginPageSearch>,
) -> Result<MvpPageSearchDecl, String> {
    let cfg = raw.unwrap_or(TomlPluginPageSearch {
        enabled: true,
        ..Default::default()
    });
    let label = match cfg.label {
        Some(l) => validate_single_line_text(&l, MAX_TITLE_CHARS, &format!("page '{page_id}' search.label"))?,
        None => title.to_string(),
    };
    let placeholder = match cfg.placeholder {
        Some(p) => validate_single_line_text(
            &p,
            MAX_SEARCH_PLACEHOLDER_CHARS,
            &format!("page '{page_id}' search.placeholder"),
        )?,
        None => format!("Search {label}\u{2026}"),
    };
    let icon = match cfg.icon {
        Some(ic) => {
            if !is_valid_icon_slug(&ic) {
                return Err(format!(
                    "page '{page_id}' search.icon '{ic}' must match ^[a-z][a-z0-9-]{{0,31}}$"
                ));
            }
            ic
        }
        None => page_icon.to_string(),
    };
    let (detail_label, detail_placeholder, detail_action_id) = match layout {
        MvpPageLayout::Pane => {
            if cfg.detail_label.is_some()
                || cfg.detail_placeholder.is_some()
                || cfg.detail_action_id.is_some()
            {
                return Err(format!(
                    "page '{page_id}' search.detail_* fields require layout = \"split\""
                ));
            }
            (None, None, None)
        }
        MvpPageLayout::Split => {
            let dl = match cfg.detail_label {
                Some(l) => validate_single_line_text(
                    &l,
                    MAX_TITLE_CHARS,
                    &format!("page '{page_id}' search.detail_label"),
                )?,
                None => detail_title.unwrap_or(title).to_string(),
            };
            let dp = match cfg.detail_placeholder {
                Some(p) => validate_single_line_text(
                    &p,
                    MAX_SEARCH_PLACEHOLDER_CHARS,
                    &format!("page '{page_id}' search.detail_placeholder"),
                )?,
                None => format!("Search {dl}\u{2026}"),
            };
            let da = match cfg.detail_action_id {
                Some(id) => {
                    if !is_valid_page_id(&id) {
                        return Err(format!(
                            "page '{page_id}' search.detail_action_id '{id}' must match ^[a-z][a-z0-9_-]{{0,31}}$"
                        ));
                    }
                    Some(id)
                }
                None => None,
            };
            (Some(dl), Some(dp), da)
        }
    };
    Ok(MvpPageSearchDecl {
        enabled: cfg.enabled,
        label,
        placeholder,
        icon,
        detail_label,
        detail_placeholder,
        detail_action_id,
    })
}

fn validate_offline(
    page_id: &str,
    raw: TomlPluginPageOffline,
) -> Result<MvpPageOfflineDecl, String> {
    if raw.node_tag_tiers.len() > MAX_NODE_TAG_TIERS {
        return Err(format!(
            "page '{page_id}' offline.node_tag_tiers exceeds cap of {MAX_NODE_TAG_TIERS}"
        ));
    }
    let mut node_tag_tiers = Vec::with_capacity(raw.node_tag_tiers.len());
    for (ti, tier) in raw.node_tag_tiers.into_iter().enumerate() {
        if tier.is_empty() || tier.len() > MAX_OFFLINE_TIER_ITEMS {
            return Err(format!(
                "page '{page_id}' offline.node_tag_tiers[{ti}] must contain 1..={MAX_OFFLINE_TIER_ITEMS} tags"
            ));
        }
        let mut clean = Vec::with_capacity(tier.len());
        for tag in tier {
            let t = validate_single_line_text(
                &tag,
                MAX_OFFLINE_TAG_CHARS,
                &format!("page '{page_id}' offline.node_tag_tiers[{ti}]"),
            )?;
            clean.push(t);
        }
        node_tag_tiers.push(clean);
    }

    if raw.row_table_tiers.len() > MAX_ROW_TABLE_TIERS {
        return Err(format!(
            "page '{page_id}' offline.row_table_tiers exceeds cap of {MAX_ROW_TABLE_TIERS}"
        ));
    }
    let mut row_table_tiers = Vec::with_capacity(raw.row_table_tiers.len());
    for (ti, tier) in raw.row_table_tiers.into_iter().enumerate() {
        if tier.is_empty() || tier.len() > MAX_OFFLINE_TIER_ITEMS {
            return Err(format!(
                "page '{page_id}' offline.row_table_tiers[{ti}] must contain 1..={MAX_OFFLINE_TIER_ITEMS} tables"
            ));
        }
        let mut clean = Vec::with_capacity(tier.len());
        for tbl in tier {
            if !is_valid_table_ident(&tbl) {
                return Err(format!(
                    "page '{page_id}' offline.row_table_tiers[{ti}] table '{tbl}' is invalid"
                ));
            }
            clean.push(tbl);
        }
        row_table_tiers.push(clean);
    }

    let row_budget_pct = raw.row_budget_pct.unwrap_or(DEFAULT_OFFLINE_ROW_BUDGET_PCT);
    if row_budget_pct > 90 {
        return Err(format!(
            "page '{page_id}' offline.row_budget_pct ({row_budget_pct}) must be in 0..=90"
        ));
    }
    let edge_budget_pct = raw.edge_budget_pct.unwrap_or(DEFAULT_OFFLINE_EDGE_BUDGET_PCT);
    if edge_budget_pct > 50 {
        return Err(format!(
            "page '{page_id}' offline.edge_budget_pct ({edge_budget_pct}) must be in 0..=50"
        ));
    }
    if u16::from(row_budget_pct) + u16::from(edge_budget_pct) > 95 {
        return Err(format!(
            "page '{page_id}' offline row_budget_pct ({row_budget_pct}) + edge_budget_pct ({edge_budget_pct}) must be <= 95"
        ));
    }

    Ok(MvpPageOfflineDecl {
        node_tag_tiers,
        row_table_tiers,
        row_budget_pct,
        edge_budget_pct,
    })
}

fn validate_param_member(
    page_id: &str,
    field: &str,
    key: &str,
    param_set: &BTreeSet<&str>,
) -> Result<(), String> {
    if !param_set.contains(key) {
        return Err(format!(
            "page '{page_id}' {field} '{key}' must be listed in params"
        ));
    }
    Ok(())
}

fn validate_param_subset(
    page_id: &str,
    field: &str,
    keys: Vec<String>,
    param_set: &BTreeSet<&str>,
) -> Result<Vec<String>, String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(keys.len());
    for key in keys {
        validate_param_member(page_id, field, &key, param_set)?;
        if !seen.insert(key.clone()) {
            return Err(format!("page '{page_id}' {field} duplicates '{key}'"));
        }
        out.push(key);
    }
    Ok(out)
}

fn parse_single_page(
    plugin: &str,
    role: UiPageOwnerRole,
    raw_value: serde_json::Value,
    strict_reserved: bool,
    warnings: &mut Vec<String>,
) -> Result<MvpPluginPageDecl, String> {
    let raw: TomlPluginPage =
        serde_json::from_value(raw_value).map_err(|e| e.to_string())?;

    if !is_valid_page_id(&raw.id) {
        return Err(format!(
            "page id '{}' must match ^[a-z][a-z0-9_-]{{0,31}}$",
            raw.id
        ));
    }
    if is_reserved_page_id_for_role(role, &raw.id) {
        return Err(format!(
            "page id '{}' is reserved by the Workbench shell",
            raw.id
        ));
    }
    let id = raw.id;
    let title = validate_single_line_text(&raw.title, MAX_TITLE_CHARS, &format!("page '{id}' title"))?;
    let description = match raw.description {
        Some(d) => validate_single_line_text(
            &d,
            MAX_DESCRIPTION_CHARS,
            &format!("page '{id}' description"),
        )?,
        None => format!("Open {title}."),
    };
    if !is_valid_icon_slug(&raw.icon) {
        return Err(format!(
            "page '{id}' icon '{}' must match ^[a-z][a-z0-9-]{{0,31}}$",
            raw.icon
        ));
    }
    let icon = raw.icon;
    let aria_label = match raw.aria_label {
        Some(a) => {
            validate_single_line_text(&a, MAX_ARIA_LABEL_CHARS, &format!("page '{id}' aria_label"))?
        }
        None => title.clone(),
    };
    let nav_order = raw.nav_order.unwrap_or(DEFAULT_NAV_ORDER);
    if !(0..=MAX_NAV_ORDER).contains(&nav_order) {
        return Err(format!(
            "page '{id}' nav_order ({nav_order}) must be in 0..={MAX_NAV_ORDER}"
        ));
    }
    let default_priority = raw.default_priority.unwrap_or(match raw.nav {
        MvpPageNav::Primary => DEFAULT_PRIMARY_PRIORITY,
        MvpPageNav::Actions | MvpPageNav::None => DEFAULT_SECONDARY_PRIORITY,
    });
    if !(0..=SETTINGS_FALLBACK_PRIORITY).contains(&default_priority) {
        return Err(format!(
            "page '{id}' default_priority ({default_priority}) must be in 0..={SETTINGS_FALLBACK_PRIORITY}"
        ));
    }
    if default_priority == SETTINGS_FALLBACK_PRIORITY
        && !(role.is_ui_shell() && id == SETTINGS_PAGE_ID)
    {
        return Err(format!(
            "page '{id}' default_priority = {SETTINGS_FALLBACK_PRIORITY} is reserved for the ui_shell settings page"
        ));
    }

    let nav_widget = match raw.nav_widget {
        Some(nw) => {
            if raw.mode != MvpPageMode::Module {
                return Err(format!("page '{id}' nav_widget requires mode = \"module\""));
            }
            Some(validate_owned_widget_kind(
                plugin,
                &nw,
                &format!("page '{id}' nav_widget"),
            )?)
        }
        None => None,
    };

    let (widget, detail_widget, frame_entry, detail_frame_entry) = match raw.mode {
        MvpPageMode::Module => {
            if raw.frame_entry.is_some() || raw.detail_frame_entry.is_some() {
                return Err(format!(
                    "page '{id}' frame_entry/detail_frame_entry require mode = \"frame\""
                ));
            }
            let Some(w_raw) = raw.widget else {
                return Err(format!("page '{id}' mode = \"module\" requires widget"));
            };
            let w = validate_owned_widget_kind(plugin, &w_raw, &format!("page '{id}' widget"))?;
            let dw = match (raw.layout, raw.detail_widget) {
                (MvpPageLayout::Split, Some(dw_raw)) => Some(validate_owned_widget_kind(
                    plugin,
                    &dw_raw,
                    &format!("page '{id}' detail_widget"),
                )?),
                (MvpPageLayout::Split, None) => {
                    return Err(format!(
                        "page '{id}' layout = \"split\" requires detail_widget"
                    ));
                }
                (MvpPageLayout::Pane, Some(_)) => {
                    return Err(format!(
                        "page '{id}' detail_widget is only valid when layout = \"split\""
                    ));
                }
                (MvpPageLayout::Pane, None) => None,
            };
            (Some(w), dw, None, None)
        }
        MvpPageMode::Frame => {
            if raw.widget.is_some() || raw.detail_widget.is_some() {
                return Err(format!(
                    "page '{id}' widget/detail_widget require mode = \"module\""
                ));
            }
            let Some(fe_raw) = raw.frame_entry else {
                return Err(format!("page '{id}' mode = \"frame\" requires frame_entry"));
            };
            let fe = validate_frame_entry_path(&fe_raw, &format!("page '{id}' frame_entry"))?;
            let dfe = match (raw.layout, raw.detail_frame_entry) {
                (MvpPageLayout::Split, Some(dfe_raw)) => Some(validate_frame_entry_path(
                    &dfe_raw,
                    &format!("page '{id}' detail_frame_entry"),
                )?),
                (MvpPageLayout::Split, None) => {
                    return Err(format!(
                        "page '{id}' layout = \"split\" with mode = \"frame\" requires detail_frame_entry"
                    ));
                }
                (MvpPageLayout::Pane, Some(_)) => {
                    return Err(format!(
                        "page '{id}' detail_frame_entry is only valid when layout = \"split\""
                    ));
                }
                (MvpPageLayout::Pane, None) => None,
            };
            (None, None, Some(fe), dfe)
        }
    };

    if raw.params.len() > MAX_PARAMS_PER_PAGE {
        return Err(format!(
            "page '{id}' params exceeds cap of {MAX_PARAMS_PER_PAGE}"
        ));
    }
    let mut params = Vec::with_capacity(raw.params.len());
    let mut seen_params = BTreeSet::new();
    for p in raw.params {
        if !is_valid_param_key(&p) {
            return Err(format!(
                "page '{id}' param '{p}' is invalid or reserved (view, layout, token)"
            ));
        }
        if !seen_params.insert(p.clone()) {
            return Err(format!("page '{id}' params duplicates '{p}'"));
        }
        params.push(p);
    }
    let param_set: BTreeSet<&str> = params.iter().map(String::as_str).collect();

    let (detail_title, detail_param, split) = match raw.layout {
        MvpPageLayout::Pane => {
            if raw.detail_param.is_some() {
                return Err(format!(
                    "page '{id}' detail_param is forbidden when layout = \"pane\""
                ));
            }
            if raw.detail_title.is_some() {
                return Err(format!(
                    "page '{id}' detail_title is only valid when layout = \"split\""
                ));
            }
            if raw.split.is_some() {
                return Err(format!(
                    "page '{id}' [ui.pages.split] is only valid when layout = \"split\""
                ));
            }
            (None, None, None)
        }
        MvpPageLayout::Split => {
            let Some(dp) = raw.detail_param else {
                return Err(format!(
                    "page '{id}' layout = \"split\" requires detail_param"
                ));
            };
            validate_param_member(&id, "detail_param", &dp, &param_set)?;
            let dt = match raw.detail_title {
                Some(t) => validate_single_line_text(
                    &t,
                    MAX_TITLE_CHARS,
                    &format!("page '{id}' detail_title"),
                )?,
                None => title.clone(),
            };
            let sp = validate_split(&id, raw.split)?;
            (Some(dt), Some(dp), Some(sp))
        }
    };

    let mut param_defaults = BTreeMap::new();
    for (k, v) in raw.param_defaults {
        validate_param_member(&id, "param_defaults", &k, &param_set)?;
        let clean_v = validate_param_value(&v, &format!("page '{id}' param_defaults.{k}"))?;
        param_defaults.insert(k, clean_v);
    }

    let scope_param = match raw.scope_param {
        Some(sp) => {
            validate_param_member(&id, "scope_param", &sp, &param_set)?;
            Some(sp)
        }
        None => None,
    };
    let filter_params = validate_param_subset(&id, "filter_params", raw.filter_params, &param_set)?;
    let mut unwind_params =
        validate_param_subset(&id, "unwind_params", raw.unwind_params, &param_set)?;
    if let Some(ref dp) = detail_param {
        if !unwind_params.iter().any(|u| u == dp) {
            unwind_params.insert(0, dp.clone());
        }
    }

    let explicit_empty_slash = raw.slash.as_deref() == Some("");
    let slash = resolve_slash_field(
        plugin,
        role,
        &format!("page '{id}'"),
        raw.slash,
        Some(&id),
        strict_reserved,
        warnings,
    )?;
    let slash_arg_param = match raw.slash_arg_param {
        Some(sap) => {
            validate_param_member(&id, "slash_arg_param", &sap, &param_set)?;
            if explicit_empty_slash {
                return Err(format!(
                    "page '{id}' slash_arg_param requires a non-empty slash trigger"
                ));
            }
            if slash.is_some() { Some(sap) } else { None }
        }
        None => None,
    };

    if raw.aliases.len() > MAX_ALIASES_PER_PAGE {
        return Err(format!(
            "page '{id}' aliases exceeds cap of {MAX_ALIASES_PER_PAGE}"
        ));
    }
    let mut aliases = Vec::with_capacity(raw.aliases.len());
    let mut seen_alias_ids = BTreeSet::new();
    for a in raw.aliases {
        if !is_valid_page_id(&a.id) {
            return Err(format!(
                "page '{id}' alias id '{}' must match ^[a-z][a-z0-9_-]{{0,31}}$",
                a.id
            ));
        }
        if is_reserved_page_id_for_role(UiPageOwnerRole::Standard, &a.id) {
            return Err(format!(
                "page '{id}' alias id '{}' is reserved by the Workbench shell",
                a.id
            ));
        }
        if a.id == id || !seen_alias_ids.insert(a.id.clone()) {
            return Err(format!("page '{id}' duplicate alias id '{}'", a.id));
        }
        let mut alias_params = BTreeMap::new();
        for (k, v) in a.params {
            validate_param_member(&id, &format!("alias '{}' params", a.id), &k, &param_set)?;
            let clean_v =
                validate_param_value(&v, &format!("page '{id}' alias '{}' params.{k}", a.id))?;
            alias_params.insert(k, clean_v);
        }
        let alias_title = match a.title {
            Some(t) => Some(validate_single_line_text(
                &t,
                MAX_TITLE_CHARS,
                &format!("page '{id}' alias '{}' title", a.id),
            )?),
            None => None,
        };
        let alias_desc = match a.description {
            Some(d) => Some(validate_single_line_text(
                &d,
                MAX_DESCRIPTION_CHARS,
                &format!("page '{id}' alias '{}' description", a.id),
            )?),
            None => None,
        };
        let alias_icon = match a.icon {
            Some(ic) => {
                if !is_valid_icon_slug(&ic) {
                    return Err(format!(
                        "page '{id}' alias '{}' icon '{ic}' must match ^[a-z][a-z0-9-]{{0,31}}$",
                        a.id
                    ));
                }
                Some(ic)
            }
            None => None,
        };
        let alias_empty_slash = a.slash.as_deref() == Some("");
        let alias_slash = resolve_slash_field(
            plugin,
            UiPageOwnerRole::Standard,
            &format!("page '{id}' alias '{}'", a.id),
            a.slash,
            None,
            strict_reserved,
            warnings,
        )?;
        let alias_slash_arg = match a.slash_arg_param {
            Some(sap) => {
                validate_param_member(
                    &id,
                    &format!("alias '{}' slash_arg_param", a.id),
                    &sap,
                    &param_set,
                )?;
                if alias_empty_slash || (alias_slash.is_none() && strict_reserved) {
                    return Err(format!(
                        "page '{id}' alias '{}' slash_arg_param requires a non-empty slash trigger",
                        a.id
                    ));
                }
                if alias_slash.is_some() { Some(sap) } else { None }
            }
            None => None,
        };
        aliases.push(MvpPageAliasDecl {
            id: a.id,
            params: alias_params,
            title: alias_title,
            description: alias_desc,
            icon: alias_icon,
            slash: alias_slash,
            slash_arg_param: alias_slash_arg,
            omnibox: a.omnibox,
        });
    }

    let mut aux_views = Vec::with_capacity(raw.aux_views.len());
    if raw.aux_views.len() > MAX_AUX_VIEWS_PER_PAGE {
        return Err(format!(
            "page '{id}' declares {} aux_views (max {MAX_AUX_VIEWS_PER_PAGE})",
            raw.aux_views.len()
        ));
    }
    let mut seen_aux_ids = BTreeSet::new();
    let mut seen_aux_contexts = BTreeSet::new();
    for (aidx, aux) in raw.aux_views.into_iter().enumerate() {
        let subj = format!("page '{id}' aux_views[{aidx}]");
        if !is_valid_page_id(&aux.id) || crate::blocks::is_proto_segment(&aux.id) {
            return Err(format!(
                "{subj} id '{}' must match ^[a-z][a-z0-9_-]{{0,31}}$",
                aux.id
            ));
        }
        if !seen_aux_ids.insert(aux.id.clone()) {
            return Err(format!("{subj} duplicates aux_views id '{}'", aux.id));
        }
        if aux.contexts.is_empty() || aux.contexts.len() > 3 {
            return Err(format!(
                "{subj} ('{}') contexts must list 1..=3 of hover, glance, inline",
                aux.id
            ));
        }
        let mut entry_ctx = BTreeSet::new();
        for ctx in &aux.contexts {
            if !entry_ctx.insert(*ctx) {
                return Err(format!(
                    "{subj} ('{}') duplicates context '{}'",
                    aux.id,
                    ctx.as_str()
                ));
            }
            if !seen_aux_contexts.insert(*ctx) {
                return Err(format!(
                    "{subj} ('{}') claims context '{}' already declared on page '{id}'",
                    aux.id,
                    ctx.as_str()
                ));
            }
        }
        let aux_title = match aux.title {
            Some(t) => Some(validate_single_line_text(
                &t,
                MAX_TITLE_CHARS,
                &format!("{subj} title"),
            )?),
            None => None,
        };
        let aux_desc = match aux.description {
            Some(d) => Some(validate_single_line_text(
                &d,
                MAX_DESCRIPTION_CHARS,
                &format!("{subj} description"),
            )?),
            None => None,
        };
        let block = match aux.block {
            Some(b) => Some(validate_owned_widget_kind(
                plugin,
                &b,
                &format!("{subj} block"),
            )?),
            None => None,
        };
        let spec_ref = match aux.spec_ref {
            Some(sr) => Some(validate_aux_spec_ref_path(
                &sr,
                &format!("{subj} spec_ref"),
            )?),
            None => None,
        };
        let paradigm = match aux.paradigm {
            Some(p) => p,
            None if spec_ref.is_some() => MvpPageAuxParadigm::ImpViewV1,
            None if block.is_some() => MvpPageAuxParadigm::ImpModuleV1,
            None => {
                return Err(format!(
                    "{subj} ('{}') must declare spec_ref or owned block",
                    aux.id
                ));
            }
        };
        match paradigm {
            MvpPageAuxParadigm::ImpModuleV1 => {
                if raw.mode != MvpPageMode::Module {
                    return Err(format!(
                        "{subj} ('{}') paradigm 'imp.module@1' requires page mode = \"module\"",
                        aux.id
                    ));
                }
                if block.is_none() {
                    return Err(format!(
                        "{subj} ('{}') paradigm 'imp.module@1' requires an owned block",
                        aux.id
                    ));
                }
                if spec_ref.is_some() {
                    return Err(format!(
                        "{subj} ('{}') paradigm 'imp.module@1' cannot set spec_ref",
                        aux.id
                    ));
                }
            }
            MvpPageAuxParadigm::ImpViewV1 | MvpPageAuxParadigm::ImpDocV1 => {
                if spec_ref.is_none() {
                    return Err(format!(
                        "{subj} ('{}') paradigm '{}' requires a confined spec_ref",
                        aux.id,
                        paradigm.as_str()
                    ));
                }
            }
        }
        let max_rows = aux.max_rows.unwrap_or(DEFAULT_AUX_VIEW_ROWS);
        if !(1..=MAX_AUX_VIEW_ROWS).contains(&max_rows) {
            return Err(format!(
                "{subj} ('{}') max_rows ({max_rows}) must be in 1..={MAX_AUX_VIEW_ROWS}",
                aux.id
            ));
        }
        aux_views.push(MvpPageAuxViewDecl {
            id: aux.id,
            title: aux_title,
            description: aux_desc,
            contexts: aux.contexts,
            paradigm,
            block,
            spec_ref,
            spec_url: None,
            size_slot: aux.size_slot,
            max_rows,
            capabilities: Vec::new(),
            tainted: false,
        });
    }

    let search = validate_search(
        &id,
        &title,
        &icon,
        raw.layout,
        detail_title.as_deref(),
        raw.search,
    )?;
    let offline = match raw.offline {
        Some(off) => Some(validate_offline(&id, off)?),
        None => None,
    };

    Ok(MvpPluginPageDecl {
        id,
        title,
        description,
        icon,
        aria_label,
        nav: raw.nav,
        nav_order,
        nav_widget,
        default_priority,
        mode: raw.mode,
        layout: raw.layout,
        widget,
        detail_widget,
        frame_url: None,
        detail_frame_url: None,
        frame_entry,
        detail_frame_entry,
        detail_title,
        detail_param,
        split,
        params,
        param_defaults,
        scope_param,
        filter_params,
        keep_inactive_filters: raw.keep_inactive_filters,
        unwind_params,
        aliases,
        aux_views,
        slash,
        slash_arg_param,
        omnibox: raw.omnibox,
        focus: raw.focus,
        search,
        offline,
    })
}

/// Strictly validates all `[[ui.pages]]` declarations for a standard (non-`ui_shell`) `plugin`
/// (failing on any schema, identifier, namespace, cap, reserved-token, or intra-plugin duplicate
/// violation).
pub fn parse_plugin_pages_checked(
    plugin: &str,
    raw_pages: Vec<serde_json::Value>,
) -> Result<Vec<MvpPluginPageDecl>, String> {
    parse_plugin_pages_checked_with_role(plugin, UiPageOwnerRole::Standard, raw_pages)
}

/// Strictly validates all `[[ui.pages]]` declarations for `plugin` under declarative `role`
/// (`UiPageOwnerRole::UiShell` iff the first-party manifest declares `[contracts] ui_shell = 1`).
pub fn parse_plugin_pages_checked_with_role(
    plugin: &str,
    role: UiPageOwnerRole,
    raw_pages: Vec<serde_json::Value>,
) -> Result<Vec<MvpPluginPageDecl>, String> {
    if raw_pages.len() > MAX_PAGES_PER_PLUGIN {
        return Err(format!(
            "plugin '{plugin}' declares {} [[ui.pages]] entries (max {MAX_PAGES_PER_PLUGIN})",
            raw_pages.len()
        ));
    }
    let mut warnings = Vec::new();
    let mut pages = Vec::with_capacity(raw_pages.len());
    let mut seen_ids = BTreeSet::new();
    for (idx, val) in raw_pages.into_iter().enumerate() {
        let page = parse_single_page(plugin, role, val, true, &mut warnings)
            .map_err(|e| format!("[[ui.pages]][{idx}]: {e}"))?;
        if !seen_ids.insert(page.id.clone()) {
            return Err(format!(
                "[[ui.pages]][{idx}]: duplicate page id '{}' in plugin '{plugin}'",
                page.id
            ));
        }
        pages.push(page);
    }
    let mut seen_slashes = BTreeSet::new();
    for page in &pages {
        for a in &page.aliases {
            if !seen_ids.insert(a.id.clone()) {
                return Err(format!(
                    "page '{}' alias id '{}' collides with another page or alias in plugin '{plugin}'",
                    page.id, a.id
                ));
            }
        }
        if let Some(ref sl) = page.slash {
            if !seen_slashes.insert(sl.clone()) {
                return Err(format!(
                    "page '{}' duplicate slash '{sl}' in plugin '{plugin}'",
                    page.id
                ));
            }
        }
    }
    for page in &pages {
        for a in &page.aliases {
            if let Some(ref sl) = a.slash {
                if !seen_slashes.insert(sl.clone()) {
                    return Err(format!(
                        "page '{}' alias '{}' duplicate slash '{sl}' in plugin '{plugin}'",
                        page.id, a.id
                    ));
                }
            }
        }
    }
    Ok(pages)
}

/// Validates `[[ui.pages]]` entries for runtime discovery of a standard (non-`ui_shell`) plugin,
/// isolating invalid individual entries and reserved slash triggers with `[impromptu-ui] warning:`
/// diagnostics so valid sibling pages and plugins continue publishing cleanly.
pub fn parse_plugin_pages_isolated(
    plugin: &str,
    source: &str,
    raw_pages: Vec<serde_json::Value>,
    warnings: &mut Vec<String>,
) -> Vec<MvpPluginPageDecl> {
    parse_plugin_pages_isolated_with_role(
        plugin,
        source,
        UiPageOwnerRole::Standard,
        raw_pages,
        warnings,
    )
}

/// Validates `[[ui.pages]]` entries for runtime discovery under declarative `role`
/// (`UiPageOwnerRole::UiShell` iff the first-party manifest declares `[contracts] ui_shell = 1`).
pub fn parse_plugin_pages_isolated_with_role(
    plugin: &str,
    source: &str,
    role: UiPageOwnerRole,
    raw_pages: Vec<serde_json::Value>,
    warnings: &mut Vec<String>,
) -> Vec<MvpPluginPageDecl> {
    let total = raw_pages.len();
    if total > MAX_PAGES_PER_PLUGIN {
        warnings.push(format!(
            "[impromptu-ui] warning: plugin '{plugin}' declares {total} [[ui.pages]] entries in {source}; ignoring entries past cap of {MAX_PAGES_PER_PLUGIN}"
        ));
    }
    let mut out = Vec::with_capacity(total.min(MAX_PAGES_PER_PLUGIN));
    for (idx, val) in raw_pages.into_iter().take(MAX_PAGES_PER_PLUGIN).enumerate() {
        match parse_single_page(plugin, role, val, false, warnings) {
            Ok(page) => out.push(page),
            Err(err) => warnings.push(format!(
                "[impromptu-ui] warning: plugin '{plugin}' invalid [[ui.pages]][{idx}] in {source} ignored: {err}"
            )),
        }
    }
    out
}

/// Exact relative-path non-widget literals permitted in a `contract:ui_shell@1` package's `ui/`
/// tree (legacy one-time local-storage migration keys and the SSE `emit_event` refresh kind).
const ALLOWED_SHELL_LEGACY_LITERALS: &[(&str, &[&str])] = &[
    (
        "ui/offline_cache.ts",
        &[
            "swarm.read.v1",
            "swarm.feed.activeChannel",
            "swarm.activeChannel",
            "swarm.feed.lastReadSeq",
        ],
    ),
    ("ui/shell.ts", &["models.refresh"]),
];

const VIEW_BRANCH_IDENTS: &[&str] = &[
    "view",
    "viewId",
    "nextView",
    "targetView",
    "activeView",
    "prevView",
];

/// Structured `[[ui.pages]]` validation or Workbench isolation finding returned to G8.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageGateFinding {
    pub path: String,
    pub line: Option<usize>,
    pub subject: String,
    pub summary: String,
    pub detail: &'static str,
}

/// Strictly validates every `[[ui.pages]]` entry inside an already-parsed `[ui]` TOML table for a
/// standard (non-`ui_shell`) plugin.
pub fn parse_ui_pages_from_ui_table(
    plugin: &str,
    dir_name: &str,
    mpath: &str,
    ui_tbl: &toml::map::Map<String, toml::Value>,
) -> (Vec<MvpPluginPageDecl>, Vec<PageGateFinding>) {
    parse_ui_pages_from_ui_table_with_role(
        plugin,
        dir_name,
        mpath,
        UiPageOwnerRole::Standard,
        ui_tbl,
    )
}

/// Strictly validates every `[[ui.pages]]` entry inside an already-parsed `[ui]` TOML table under
/// declarative `role` (`UiPageOwnerRole::UiShell` iff 1P manifest declares `[contracts] ui_shell = 1`),
/// returning all valid descriptors alongside every per-entry schema/ownership finding so G8 can
/// still detect cross-plugin duplicates when a sibling entry is malformed.
pub fn parse_ui_pages_from_ui_table_with_role(
    plugin: &str,
    dir_name: &str,
    mpath: &str,
    role: UiPageOwnerRole,
    ui_tbl: &toml::map::Map<String, toml::Value>,
) -> (Vec<MvpPluginPageDecl>, Vec<PageGateFinding>) {
    let Some(raw_pages_val) = ui_tbl.get("pages") else {
        return (Vec::new(), Vec::new());
    };
    let Some(items) = raw_pages_val.as_array() else {
        return (
            Vec::new(),
            vec![PageGateFinding {
                path: mpath.to_string(),
                line: None,
                subject: "ui_pages:not_array".to_string(),
                summary: format!("{mpath}: [[ui.pages]] must be an array of tables"),
                detail: "Declare plugin-owned pages as `[[ui.pages]]` tables matching specs/workbench.md §7.2.",
            }],
        );
    };
    let mut pages = Vec::with_capacity(items.len());
    let mut findings = Vec::new();
    if items.len() > MAX_PAGES_PER_PLUGIN {
        findings.push(PageGateFinding {
            path: mpath.to_string(),
            line: None,
            subject: "ui_pages:cap_exceeded".to_string(),
            summary: format!(
                "{mpath}: plugin '{plugin}' declares {} [[ui.pages]] entries (max {MAX_PAGES_PER_PLUGIN})",
                items.len()
            ),
            detail: "Keep each plugin at or below 8 [[ui.pages]] entries (specs/workbench.md §7.5).",
        });
    }
    let mut warnings = Vec::new();
    for (idx, item) in items.iter().enumerate() {
        let Some(tbl) = item.as_table() else {
            findings.push(PageGateFinding {
                path: mpath.to_string(),
                line: None,
                subject: format!("ui_page:{idx}:not_table"),
                summary: format!("{mpath}: [[ui.pages]][{idx}] must be a TOML table"),
                detail: "Declare each [[ui.pages]] entry as a TOML table matching specs/workbench.md §7.2.",
            });
            continue;
        };
        let pid = tbl.get("id").and_then(toml::Value::as_str).unwrap_or("page");
        if let Some(req_val) = tbl.get("requires_plugin") {
            let req_disp = req_val
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| req_val.to_string());
            let cross = req_val
                .as_str()
                .is_none_or(|r| r != plugin && r != dir_name);
            let label = if cross { "cross-plugin " } else { "" };
            findings.push(PageGateFinding {
                path: mpath.to_string(),
                line: None,
                subject: format!("sibling_page:{pid}:{req_disp}"),
                summary: format!(
                    "[[ui.pages]] `{pid}` in {mpath} declares forbidden {label}`requires_plugin = \"{req_disp}\"`"
                ),
                detail: "Remove `requires_plugin` from [[ui.pages]]; each plugin owns its own page manifest.",
            });
            continue;
        }
        let json_val = match serde_json::to_value(item) {
            Ok(v) => v,
            Err(err) => {
                findings.push(PageGateFinding {
                    path: mpath.to_string(),
                    line: None,
                    subject: format!("ui_page:{idx}:invalid_value"),
                    summary: format!("{mpath}: [[ui.pages]][{idx}]: {err}"),
                    detail: "Fix [[ui.pages]] declaration to satisfy specs/workbench.md §§7.2 and 7.5.",
                });
                continue;
            }
        };
        match parse_single_page(plugin, role, json_val, true, &mut warnings) {
            Ok(page) => pages.push(page),
            Err(err) => findings.push(PageGateFinding {
                path: mpath.to_string(),
                line: None,
                subject: format!("ui_page:{idx}:{pid}"),
                summary: format!("{mpath}: [[ui.pages]][{idx}]: {err}"),
                detail: "Fix [[ui.pages]] declaration to satisfy specs/workbench.md §§7.2 and 7.5.",
            }),
        }
    }
    (pages, findings)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScanLang {
    Ts,
    Rust,
    Toml,
    Json,
}

fn can_start_ts_regex(prev_tok: &str) -> bool {
    if prev_tok.is_empty() {
        return true;
    }
    if matches!(
        prev_tok,
        "return"
            | "throw"
            | "case"
            | "delete"
            | "void"
            | "typeof"
            | "yield"
            | "await"
            | "in"
            | "of"
            | "instanceof"
            | "new"
            | "do"
            | "else"
    ) {
        return true;
    }
    matches!(
        prev_tok.as_bytes().last(),
        Some(
            b'(' | b'['
                | b'{'
                | b','
                | b';'
                | b':'
                | b'?'
                | b'='
                | b'!'
                | b'&'
                | b'|'
                | b'^'
                | b'~'
                | b'+'
                | b'-'
                | b'*'
                | b'%'
                | b'<'
                | b'>'
                | b'/'
        )
    )
}

/// Scans a single-line TypeScript regex literal starting at `/` (returning the byte index past the
/// closing `/` and flags, or `None` if no closing `/` appears before newline).
fn scan_ts_regex_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start + 1;
    let mut in_class = false;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'\n' || c == b'\r' {
            return None;
        }
        if c == b'\\' {
            if i + 1 >= bytes.len() || bytes[i + 1] == b'\n' {
                return None;
            }
            i += 2;
            continue;
        }
        if in_class {
            if c == b']' {
                in_class = false;
            }
        } else if c == b'[' {
            in_class = true;
        } else if c == b'/' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Strips comments while preserving newlines and string literals (and returns extracted
/// `(line_no, literal)` pairs plus comment-free text with string contents intact).
fn strip_comments_and_collect_strings(src: &str, lang: ScanLang) -> (String, Vec<(usize, String)>) {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut strings = Vec::new();
    let mut prev_tok = String::new();
    let mut i = 0;
    let mut line = 1usize;

    while i < len {
        let b = bytes[i];
        if matches!(lang, ScanLang::Ts | ScanLang::Rust) && b == b'/' && i + 1 < len {
            if bytes[i + 1] == b'/' {
                i += 2;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if bytes[i + 1] == b'*' {
                i += 2;
                while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    if bytes[i] == b'\n' {
                        out.push('\n');
                        line += 1;
                    }
                    i += 1;
                }
                if i + 1 < len {
                    i += 2;
                } else {
                    i = len;
                }
                out.push(' ');
                continue;
            }
            if lang == ScanLang::Ts && can_start_ts_regex(&prev_tok) {
                if let Some(end) = scan_ts_regex_end(bytes, i) {
                    out.push_str(&src[i..end]);
                    prev_tok.clear();
                    prev_tok.push_str("re");
                    i = end;
                    continue;
                }
            }
        }
        if lang == ScanLang::Toml && b == b'#' {
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        let is_quote = match lang {
            ScanLang::Ts => matches!(b, b'"' | b'\'' | b'`'),
            ScanLang::Toml => matches!(b, b'"' | b'\''),
            ScanLang::Rust | ScanLang::Json => b == b'"',
        };
        if is_quote {
            let quote = b;
            let triple = lang == ScanLang::Toml
                && i + 2 < len
                && bytes[i + 1] == quote
                && bytes[i + 2] == quote;
            let allow_multiline =
                triple || (lang == ScanLang::Ts && quote == b'`') || lang == ScanLang::Rust;
            let start_line = line;
            let start = i;
            i += if triple { 3 } else { 1 };
            let mut lit = String::new();
            let allow_escape = !(lang == ScanLang::Toml && quote == b'\'');
            let mut expr_depth = 0usize;
            while i < len {
                let c = bytes[i];
                if allow_escape && c == b'\\' && i + 1 < len {
                    let next_ch = src[i + 1..].chars().next().unwrap_or('\\');
                    if next_ch == '\n' {
                        line += 1;
                    }
                    lit.push(next_ch);
                    i += 1 + next_ch.len_utf8();
                    continue;
                }
                if lang == ScanLang::Ts && quote == b'`' {
                    if c == b'$' && i + 1 < len && bytes[i + 1] == b'{' {
                        expr_depth += 1;
                        lit.push(' ');
                        i += 2;
                        continue;
                    }
                    if expr_depth > 0 {
                        if matches!(c, b'\'' | b'"' | b'`') {
                            let nq = c;
                            let nline = line;
                            let mut nlit = String::new();
                            i += 1;
                            while i < len {
                                let nc = bytes[i];
                                if nc == b'\\' && i + 1 < len {
                                    let nch = src[i + 1..].chars().next().unwrap_or('\\');
                                    if nch == '\n' {
                                        line += 1;
                                    }
                                    nlit.push(nch);
                                    i += 1 + nch.len_utf8();
                                    continue;
                                }
                                if nc == nq {
                                    i += 1;
                                    break;
                                }
                                if nc == b'\n' {
                                    if nq != b'`' {
                                        break;
                                    }
                                    line += 1;
                                }
                                let nch = src[i..].chars().next().unwrap_or('\0');
                                nlit.push(nch);
                                i += nch.len_utf8();
                            }
                            strings.push((nline, nlit));
                            continue;
                        }
                        if c == b'{' {
                            expr_depth += 1;
                        } else if c == b'}' {
                            expr_depth -= 1;
                        }
                        if c == b'\n' {
                            line += 1;
                        }
                        let ch = src[i..].chars().next().unwrap_or('\0');
                        i += ch.len_utf8();
                        continue;
                    }
                }
                if triple {
                    if c == quote
                        && i + 2 < len
                        && bytes[i + 1] == quote
                        && bytes[i + 2] == quote
                    {
                        i += 3;
                        break;
                    }
                } else if c == quote {
                    i += 1;
                    break;
                }
                if c == b'\n' {
                    if !allow_multiline {
                        break;
                    }
                    line += 1;
                }
                let ch = src[i..].chars().next().unwrap_or('\0');
                lit.push(ch);
                i += ch.len_utf8();
            }
            out.push_str(&src[start..i]);
            strings.push((start_line, lit));
            if lang == ScanLang::Ts {
                prev_tok.clear();
                prev_tok.push_str("str");
            }
            continue;
        }
        if lang == ScanLang::Ts && (is_ident_byte(b) || b == b'$') {
            let start = i;
            while i < len && (is_ident_byte(bytes[i]) || bytes[i] == b'$') {
                i += 1;
            }
            let tok = &src[start..i];
            out.push_str(tok);
            prev_tok.clear();
            prev_tok.push_str(tok);
            continue;
        }
        if b == b'\n' {
            line += 1;
        }
        let ch = src[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        if lang == ScanLang::Ts && !ch.is_whitespace() {
            prev_tok.clear();
            prev_tok.push(ch);
        }
        i += ch.len_utf8();
    }
    (out, strings)
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_dotted_tok_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-')
}

fn has_word(line: &str, word: &str) -> bool {
    let bytes = line.as_bytes();
    let mut pos = 0;
    while let Some(idx) = line[pos..].find(word) {
        let start = pos + idx;
        let end = start + word.len();
        let left_ok = start == 0 || !is_ident_byte(bytes[start - 1]);
        let right_ok = end == bytes.len() || !is_ident_byte(bytes[end]);
        if left_ok && right_ok {
            return true;
        }
        pos = end;
    }
    false
}

fn has_enum_workbench_view(line: &str) -> bool {
    let bytes = line.as_bytes();
    let mut pos = 0;
    while let Some(idx) = line[pos..].find("enum") {
        let start = pos + idx;
        let after = start + 4;
        if start == 0 || !is_ident_byte(bytes[start - 1]) {
            let rest = &line[after..];
            let trimmed = rest.trim_start();
            if trimmed.len() < rest.len() && trimmed.starts_with("WorkbenchView") {
                let tail = &trimmed["WorkbenchView".len()..];
                if tail.as_bytes().first().is_none_or(|&b| !is_ident_byte(b)) {
                    return true;
                }
            }
        }
        pos = after;
    }
    false
}

fn is_allowed_sibling_literal(shell_local_rel: &str, token: &str) -> bool {
    ALLOWED_SHELL_LEGACY_LITERALS
        .iter()
        .any(|(file, allowed)| *file == shell_local_rel && allowed.contains(&token))
}

fn extract_dotted_tokens(lit: &str) -> Vec<&str> {
    let bytes = lit.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_alphabetic() {
            i += 1;
            continue;
        }
        if i > 0 && is_dotted_tok_byte(bytes[i - 1]) {
            while i < bytes.len() && is_dotted_tok_byte(bytes[i]) {
                i += 1;
            }
            continue;
        }
        let start = i;
        while i < bytes.len() && is_dotted_tok_byte(bytes[i]) {
            i += 1;
        }
        let tok = lit[start..i].trim_end_matches('.');
        if tok.contains('.') {
            out.push(tok);
        }
    }
    out
}

fn read_leading_quoted(s: &str) -> Option<(&str, &str)> {
    let q = *s.as_bytes().first()?;
    if !matches!(q, b'\'' | b'"' | b'`') {
        return None;
    }
    let end = s[1..].find(q as char)?;
    Some((&s[1..1 + end], &s[2 + end..]))
}

fn read_trailing_ident(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut start = bytes.len();
    while start > 0 && is_ident_byte(bytes[start - 1]) {
        start -= 1;
    }
    &s[start..]
}

fn read_leading_ident(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut end = 0;
    while end < bytes.len() && is_ident_byte(bytes[end]) {
        end += 1;
    }
    &s[..end]
}

fn find_sibling_view_branch<'a>(line: &'a str, sibling_views: &BTreeSet<String>) -> Option<&'a str> {
    for op in ["===", "!==", "==", "!="] {
        let mut pos = 0;
        while let Some(idx) = line[pos..].find(op) {
            let start = pos + idx;
            let end = start + op.len();
            pos = end;
            let lhs = line[..start].trim_end();
            let rhs = line[end..].trim_start();
            if VIEW_BRANCH_IDENTS.contains(&read_trailing_ident(lhs)) {
                if let Some((val, _)) = read_leading_quoted(rhs) {
                    if sibling_views.contains(val) {
                        return Some(val);
                    }
                }
            }
            if let Some(&q) = lhs.as_bytes().last() {
                if matches!(q, b'\'' | b'"' | b'`') {
                    if let Some(open) = lhs[..lhs.len() - 1].rfind(q as char) {
                        let val = &lhs[open + 1..lhs.len() - 1];
                        if sibling_views.contains(val) {
                            let rhs_ident = read_leading_ident(rhs);
                            if VIEW_BRANCH_IDENTS.contains(&rhs_ident) {
                                return Some(val);
                            }
                        }
                    }
                }
            }
        }
    }
    None
}

fn collect_shell_ts_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if path.is_dir() {
            if !matches!(name, "tests" | "dist" | "node_modules") {
                collect_shell_ts_files(&path, out);
            }
        } else if path.is_file()
            && (name.ends_with(".ts") || name.ends_with(".tsx") || name.ends_with(".mts"))
        {
            out.push(path);
        }
    }
}

fn scan_layout_node(
    rel: &str,
    owned_dot_prefix: &str,
    node: &serde_json::Value,
    findings: &mut Vec<PageGateFinding>,
) {
    let Some(obj) = node.as_object() else {
        return;
    };
    if let Some(widget) = obj
        .get("props")
        .and_then(|p| p.get("widget"))
        .and_then(serde_json::Value::as_str)
    {
        if !widget.starts_with(owned_dot_prefix) {
            findings.push(PageGateFinding {
                path: rel.to_string(),
                line: None,
                subject: format!("wb_layout_widget:{widget}"),
                summary: format!(
                    "{rel} mounts non-shell widget `{widget}` (expected `{owned_dot_prefix}*`) in shell layout"
                ),
                detail: "UI-shell layouts may only mount shell-owned widgets; declare peer plugin pages via [[ui.pages]].",
            });
        }
    }
    if let Some(children) = obj.get("children").and_then(serde_json::Value::as_array) {
        if obj.get("id").and_then(serde_json::Value::as_str) == Some("views") {
            for child in children {
                let cid = child
                    .get("id")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("<unnamed>");
                if cid != SETTINGS_PAGE_ID {
                    findings.push(PageGateFinding {
                        path: rel.to_string(),
                        line: None,
                        subject: format!("wb_layout_view:{cid}"),
                        summary: format!(
                            "{rel} hardcodes sibling page node `{cid}` inside `views` deck"
                        ),
                        detail: "Keep only `settings` in UI-shell layout `views`; peer plugins contribute pages via [[ui.pages]].",
                    });
                }
            }
        }
        for child in children {
            scan_layout_node(rel, owned_dot_prefix, child, findings);
        }
    }
}

/// Scans a `contract:ui_shell@1` package directory (`{plugin.toml,src/lib.rs,ui/layouts/*.json,ui/**/*.ts}`,
/// excluding `tests/` and `dist/`) for hardcoded sibling view lists, enums, routes, branches, layout nodes,
/// and manifest-discovered sibling widget/command literals. Returns empty cleanly when absent.
pub fn scan_ui_shell_page_isolation(
    root: &Path,
    shell_rel_dir: &str,
    shell_plugin: &str,
    sibling_prefixes: &BTreeSet<String>,
    sibling_widgets: &BTreeSet<String>,
    sibling_views: &BTreeSet<String>,
) -> Vec<PageGateFinding> {
    let shell_dir = root.join(shell_rel_dir);
    if !shell_dir.is_dir() {
        return Vec::new();
    }
    let shell_prefix = crate::blocks::plugin_block_prefix(shell_plugin);
    let owned_dot_prefix = format!("{shell_prefix}.");
    let owned_view_cmd_prefix = format!("{shell_prefix}.view.");
    let mut targets: Vec<(PathBuf, ScanLang)> = Vec::new();
    let manifest = shell_dir.join("plugin.toml");
    if manifest.is_file() {
        targets.push((manifest, ScanLang::Toml));
    }
    let lib_rs = shell_dir.join("src/lib.rs");
    if lib_rs.is_file() {
        targets.push((lib_rs, ScanLang::Rust));
    }
    let layouts_dir = shell_dir.join("ui/layouts");
    if let Ok(entries) = fs::read_dir(&layouts_dir) {
        let mut jsons: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("json"))
            .collect();
        jsons.sort();
        for j in jsons {
            targets.push((j, ScanLang::Json));
        }
    }
    let mut ts_files = Vec::new();
    collect_shell_ts_files(&shell_dir.join("ui"), &mut ts_files);
    for ts in ts_files {
        targets.push((ts, ScanLang::Ts));
    }

    let mut findings = Vec::new();
    for (path, lang) in targets {
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        let shell_local_rel = path
            .strip_prefix(&shell_dir)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        if lang == ScanLang::Json {
            match serde_json::from_str::<serde_json::Value>(&raw) {
                Ok(doc) => {
                    if let Some(def_view) = doc
                        .pointer("/document/params/view/default")
                        .and_then(serde_json::Value::as_str)
                    {
                        if !def_view.is_empty() && def_view != SETTINGS_PAGE_ID {
                            findings.push(PageGateFinding {
                                path: rel.clone(),
                                line: None,
                                subject: format!("wb_layout_default_view:{def_view}"),
                                summary: format!(
                                    "{rel} hardcodes default view `{def_view}` (expected \"\" or \"settings\")"
                                ),
                                detail: "Leave `params.view.default` empty so the UI shell resolves the active page by `default_priority`.",
                            });
                        }
                    }
                    if let Some(root_node) = doc.pointer("/document/root") {
                        scan_layout_node(&rel, &owned_dot_prefix, root_node, &mut findings);
                    }
                }
                Err(err) => findings.push(PageGateFinding {
                    path: rel.clone(),
                    line: None,
                    subject: "wb_layout_invalid_json".to_string(),
                    summary: format!("{rel} is not valid JSON: {err}"),
                    detail: "Fix JSON syntax in the UI-shell layout document.",
                }),
            }
        }
        let (clean, strings) = strip_comments_and_collect_strings(&raw, lang);
        for (idx, line) in clean.lines().enumerate() {
            let line_no = idx + 1;
            if has_word(line, "WORKBENCH_VIEW_IDS") {
                findings.push(PageGateFinding {
                    path: rel.clone(),
                    line: Some(line_no),
                    subject: format!("wb_view_ids:{line_no}"),
                    summary: format!(
                        "{rel}:{line_no} reintroduces hardcoded `WORKBENCH_VIEW_IDS`"
                    ),
                    detail: "Resolve enabled pages dynamically from `[[ui.pages]]` instead of a hardcoded view list.",
                });
            }
            if has_enum_workbench_view(line) {
                findings.push(PageGateFinding {
                    path: rel.clone(),
                    line: Some(line_no),
                    subject: format!("wb_enum_view:{line_no}"),
                    summary: format!(
                        "{rel}:{line_no} reintroduces closed `enum WorkbenchView`"
                    ),
                    detail: "Use an open validated page ID string (`is_valid_page_id`) instead of `enum WorkbenchView`.",
                });
            }
            if lang == ScanLang::Ts {
                if let Some(view_id) = find_sibling_view_branch(line, sibling_views) {
                    findings.push(PageGateFinding {
                        path: rel.clone(),
                        line: Some(line_no),
                        subject: format!("wb_view_branch:{view_id}:{line_no}"),
                        summary: format!(
                            "{rel}:{line_no} hardcodes sibling view branch on `{view_id}`"
                        ),
                        detail: "Delegate page-specific behavior through `[[ui.pages]]` metadata and `pageHooks`.",
                    });
                }
            }
        }
        let mut seen_lits: BTreeSet<(usize, String)> = BTreeSet::new();
        for (line_no, lit) in strings {
            for tok in extract_dotted_tokens(&lit) {
                if let Some(view_id) = tok.strip_prefix(&owned_view_cmd_prefix) {
                    if !view_id.is_empty()
                        && view_id != SETTINGS_PAGE_ID
                        && view_id.as_bytes()[0].is_ascii_lowercase()
                        && seen_lits.insert((line_no, tok.to_string()))
                    {
                        findings.push(PageGateFinding {
                            path: rel.clone(),
                            line: Some(line_no),
                            subject: format!("wb_sibling_view_cmd:{tok}:{line_no}"),
                            summary: format!(
                                "{rel}:{line_no} hardcodes sibling view command `{tok}`"
                            ),
                            detail: "A UI shell owns only `<shell>.view.settings`; derive peer view commands from `[[ui.pages]]`.",
                        });
                    }
                    continue;
                }
                let Some((prefix, rest)) = tok.split_once('.') else {
                    continue;
                };
                if rest.is_empty() || !is_ident_byte(rest.as_bytes()[0]) || prefix == shell_prefix {
                    continue;
                }
                let is_sibling =
                    sibling_prefixes.contains(prefix) || sibling_widgets.contains(tok);
                if is_sibling
                    && !is_allowed_sibling_literal(&shell_local_rel, tok)
                    && seen_lits.insert((line_no, tok.to_string()))
                {
                    findings.push(PageGateFinding {
                        path: rel.clone(),
                        line: Some(line_no),
                        subject: format!("wb_sibling_literal:{tok}:{line_no}"),
                        summary: format!(
                            "{rel}:{line_no} hardcodes sibling plugin widget/command literal `{tok}`"
                        ),
                        detail: "Move sibling widget/command ownership into its declaring plugin's `[[ui.pages]]` and UI module.",
                    });
                }
            }
        }
    }
    findings
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_toml_pages(plugin: &str, raw: &str) -> Result<Vec<MvpPluginPageDecl>, String> {
        let tv: toml::Value =
            impromptu_core::pkg::runtime::parse_toml_str(raw).expect("valid TOML");
        let jv = serde_json::to_value(tv).expect("to json");
        let pages = jv
            .pointer("/ui/pages")
            .and_then(serde_json::Value::as_array)
            .cloned()
            .unwrap_or_default();
        parse_plugin_pages_checked(plugin, pages)
    }

    #[test]
    fn aux_views_parser_enforces_strict_schema_and_servable_spec_refs() {
        let ok = parse_toml_pages(
            "beta",
            r#"
[ui]
[[ui.pages]]
id = "beta"
title = "Beta"
icon = "file"
mode = "frame"
frame_entry = "ui/dist/page.js"

[[ui.pages.aux_views]]
id = "peek"
title = "Beta Peek"
contexts = ["hover", "glance"]
spec_ref = "assets/peek.view.json"
max_rows = 4

[[ui.pages.aux_views]]
id = "doc"
contexts = ["inline"]
paradigm = "imp.doc@1"
spec_ref = "ui/peek.doc.json"
size_slot = "md"
"#,
        )
        .expect("valid aux_views");
        assert_eq!(ok.len(), 1);
        assert_eq!(ok[0].aux_views.len(), 2);
        assert_eq!(ok[0].aux_views[0].paradigm, MvpPageAuxParadigm::ImpViewV1);
        assert_eq!(ok[0].aux_views[0].max_rows, 4);
        assert_eq!(ok[0].aux_views[1].size_slot, MvpPageAuxSizeSlot::Md);
        assert_eq!(ok[0].aux_views[1].max_rows, 5);
        assert!(ok[0].aux_views[0].capabilities.is_empty());
        assert!(!ok[0].aux_views[0].tainted);

        let mut wired_src = ok[0].clone();
        wired_src.aux_views[0].spec_url =
            Some("/plugin-assets/beta/0123456789abcdef/peek.view.json".into());
        let wired = wired_src.for_wire("/sub");
        assert_eq!(
            wired.aux_views[0].spec_url.as_deref(),
            Some("/sub/plugin-assets/beta/0123456789abcdef/peek.view.json")
        );

        let cases = [
            (
                "dup context",
                "[[ui.pages.aux_views]]\nid = \"a\"\ncontexts = [\"hover\"]\nspec_ref = \"ui/a.json\"\n[[ui.pages.aux_views]]\nid = \"b\"\ncontexts = [\"hover\"]\nspec_ref = \"ui/b.json\"\n",
                "claims context 'hover' already declared",
            ),
            (
                "max_rows > 5",
                "[[ui.pages.aux_views]]\nid = \"a\"\ncontexts = [\"hover\"]\nspec_ref = \"ui/a.json\"\nmax_rows = 6\n",
                "max_rows (6) must be in 1..=5",
            ),
            (
                "module on frame",
                "[[ui.pages.aux_views]]\nid = \"a\"\ncontexts = [\"hover\"]\nparadigm = \"imp.module@1\"\nblock = \"beta.panel\"\n",
                "requires page mode = \"module\"",
            ),
            (
                "unservable widgets/",
                "[[ui.pages.aux_views]]\nid = \"a\"\ncontexts = [\"glance\"]\nspec_ref = \"widgets/peek.view.json\"\n",
                "must reside under ui/ or assets/",
            ),
            (
                "dist/ rejected",
                "[[ui.pages.aux_views]]\nid = \"a\"\ncontexts = [\"glance\"]\nspec_ref = \"ui/dist/peek.json\"\n",
                "must reside under ui/ or assets/",
            ),
            (
                "self-asserted caps",
                "[[ui.pages.aux_views]]\nid = \"a\"\ncontexts = [\"hover\"]\nspec_ref = \"ui/a.json\"\ncapabilities = [\"state.write\"]\n",
                "unknown field `capabilities`",
            ),
            (
                "self-asserted tainted",
                "[[ui.pages.aux_views]]\nid = \"a\"\ncontexts = [\"hover\"]\nspec_ref = \"ui/a.json\"\ntainted = false\n",
                "unknown field `tainted`",
            ),
            (
                "foreign block",
                "[[ui.pages.aux_views]]\nid = \"a\"\ncontexts = [\"inline\"]\nblock = \"alpha.panel\"\nspec_ref = \"ui/a.json\"\n",
                "beta",
            ),
        ];
        for (label, extra, needle) in cases {
            let raw = format!(
                "[ui]\n[[ui.pages]]\nid = \"beta\"\ntitle = \"B\"\nicon = \"file\"\nmode = \"frame\"\nframe_entry = \"ui/dist/page.js\"\n{extra}"
            );
            let err = parse_toml_pages("beta", &raw)
                .expect_err(&format!("{label} must fail"));
            assert!(err.contains(needle), "{label}: expected {needle:?} in {err}");
        }
    }
}
