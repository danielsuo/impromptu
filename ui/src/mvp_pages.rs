//! Declarative `[[ui.pages]]` manifest parsing, fail-closed validation, asset-tree binding,
//! deterministic cross-plugin collision resolution, and wire projection (`specs/workbench.md` §7).

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub const MAX_PAGE_ID_LEN: usize = 32;
pub const MAX_PAGES_PER_PLUGIN: usize = 8;
pub const MAX_ALIASES_PER_PAGE: usize = 8;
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

const WORKBENCH_PLUGIN: &str = "workbench";
const SETTINGS_PAGE_ID: &str = "settings";

const SHELL_RESERVED_PAGE_IDS: &[&str] = &[
    "settings", "default", "omnibox", "feedback", "back", "thread", "empty",
];

const SHELL_RESERVED_SLASH_TRIGGERS: &[&str] = &[
    "back", "settings", "feedback", "theme", "focus", "contrast", "density", "motion", "layout",
    "swap", "float", "refresh", "reload",
];

const RESERVED_PARAM_KEYS: &[&str] = &["view", "layout", "token"];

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
pub(crate) fn validate_frame_entry_path(raw: &str, field: &str) -> Result<String, String> {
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

fn is_reserved_page_id_for_plugin(plugin: &str, id: &str) -> bool {
    if plugin == WORKBENCH_PLUGIN && id == SETTINGS_PAGE_ID {
        return false;
    }
    SHELL_RESERVED_PAGE_IDS.contains(&id)
}

fn is_reserved_slash_for_plugin(plugin: &str, slash: &str) -> bool {
    if plugin == WORKBENCH_PLUGIN && slash == SETTINGS_PAGE_ID {
        return false;
    }
    SHELL_RESERVED_SLASH_TRIGGERS.contains(&slash)
}

const fn default_true() -> bool {
    true
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum MvpPageNav {
    #[default]
    Primary,
    Actions,
    None,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum MvpPageMode {
    #[default]
    Module,
    Frame,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum MvpPageLayout {
    #[default]
    Pane,
    Split,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MvpPageSplitDecl {
    pub ratios: [f64; 2],
    pub min_sizes_px: [u32; 2],
    pub persist_key: String,
    pub allow_swap_float: bool,
    pub drawer_below_px: u32,
    pub stack_below_px: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MvpPageAliasDecl {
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
pub(crate) struct MvpPageSearchDecl {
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MvpPageOfflineDecl {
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
pub(crate) struct MvpPluginPageDecl {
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
    pub(crate) frame_entry: Option<String>,
    #[serde(skip)]
    pub(crate) detail_frame_entry: Option<String>,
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
    pub(crate) fn for_wire(&self, base_path: &str) -> Self {
        let mut out = self.clone();
        out.frame_url = out
            .frame_url
            .as_deref()
            .map(|u| crate::settings::prefix_base_path(base_path, u));
        out.detail_frame_url = out
            .detail_frame_url
            .as_deref()
            .map(|u| crate::settings::prefix_base_path(base_path, u));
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
    if is_reserved_slash_for_plugin(plugin, &candidate) {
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
    if is_reserved_page_id_for_plugin(plugin, &raw.id) {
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
        && !(plugin == WORKBENCH_PLUGIN && id == SETTINGS_PAGE_ID)
    {
        return Err(format!(
            "page '{id}' default_priority = {SETTINGS_FALLBACK_PRIORITY} is reserved for workbench settings"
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
        if is_reserved_page_id_for_plugin(plugin, &a.id) {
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
        slash,
        slash_arg_param,
        omnibox: raw.omnibox,
        focus: raw.focus,
        search,
        offline,
    })
}

/// Strictly validates all `[[ui.pages]]` declarations for `plugin` (failing on any schema,
/// identifier, namespace, cap, reserved-token, or intra-plugin duplicate violation).
#[cfg(test)]
pub(crate) fn parse_plugin_pages_checked(
    plugin: &str,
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
        let page = parse_single_page(plugin, val, true, &mut warnings)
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

/// Validates `[[ui.pages]]` entries for runtime discovery, isolating invalid individual entries
/// and reserved non-`workbench` slash triggers with `[impromptu-ui] warning:` diagnostics so valid
/// sibling pages and plugins continue publishing cleanly (`specs/workbench.md` §7.5.4).
pub(crate) fn parse_plugin_pages_isolated(
    plugin: &str,
    source: &str,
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
        match parse_single_page(plugin, val, false, warnings) {
            Ok(page) => out.push(page),
            Err(err) => warnings.push(format!(
                "[impromptu-ui] warning: plugin '{plugin}' invalid [[ui.pages]][{idx}] in {source} ignored: {err}"
            )),
        }
    }
    out
}

/// Enforces server-derived G1 trust-ring and `Capability::Widgets` gates on parsed `[[ui.pages]]`
/// (`specs/blocks.md` §2.6 `G1`, §6.1, `OD-5(A)`):
/// - First-party (`ring1a` / `ring1b`) plugins may publish both `mode = "module"` and `mode = "frame"`.
/// - Non-first-party plugins require effective `Capability::Widgets`, always strip `mode = "module"`
///   (no main-frame ESM execution outside Ring 1), and strip `mode = "frame"` when declarative-only
///   (`ring3b` / tainted).
pub(crate) fn filter_pages_for_provenance(
    plugin: &str,
    source: &str,
    pages: Vec<MvpPluginPageDecl>,
    first_party: bool,
    widgets_granted: bool,
    declarative_only: bool,
    warnings: &mut Vec<String>,
) -> Vec<MvpPluginPageDecl> {
    if first_party || pages.is_empty() {
        return pages;
    }
    if !widgets_granted {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(pages.len());
    for page in pages {
        match page.mode {
            MvpPageMode::Module => warnings.push(format!(
                "[impromptu-ui] warning: plugin '{plugin}' [[ui.pages]] id '{}' in {source} ignored: mode = \"module\" requires first-party trust",
                page.id
            )),
            MvpPageMode::Frame if declarative_only => warnings.push(format!(
                "[impromptu-ui] warning: plugin '{plugin}' [[ui.pages]] id '{}' in {source} ignored: mode = \"frame\" is disallowed for tainted ring3b plugins",
                page.id
            )),
            MvpPageMode::Frame => out.push(page),
        }
    }
    out
}

/// Binds parsed `[[ui.pages]]` declarations against the plugin's verified asset tree:
/// - `mode = "module"` requires `has_entry` (`ui/dist/index.js` present).
/// - `mode = "frame"` requires `frame_entry` (and `detail_frame_entry` when split) to exist in
///   sorted `tree_keys` and synthesizes `/plugin-assets/<plugin>/<sha16>/<entry>` URLs.
pub(crate) fn bind_pages_to_tree(
    plugin: &str,
    tree_sha16: &str,
    has_entry: bool,
    tree_keys: &[String],
    pages: Vec<MvpPluginPageDecl>,
    warnings: &mut Vec<String>,
) -> Vec<MvpPluginPageDecl> {
    let base = format!("/plugin-assets/{plugin}/{tree_sha16}");
    let has_key = |k: &str| tree_keys.binary_search_by(|p| p.as_str().cmp(k)).is_ok();
    let mut out = Vec::with_capacity(pages.len());
    for mut page in pages {
        match page.mode {
            MvpPageMode::Module => {
                if !has_entry {
                    warnings.push(format!(
                        "[impromptu-ui] warning: plugin '{plugin}' [[ui.pages]] id '{}' ignored: mode = \"module\" requires ui/dist/index.js",
                        page.id
                    ));
                    continue;
                }
            }
            MvpPageMode::Frame => {
                let Some(fe) = page.frame_entry.take() else {
                    continue;
                };
                if !has_key(&fe) {
                    warnings.push(format!(
                        "[impromptu-ui] warning: plugin '{plugin}' [[ui.pages]] id '{}' ignored: frame_entry '{fe}' missing from verified asset tree",
                        page.id
                    ));
                    continue;
                }
                page.frame_url = Some(format!("{base}/{fe}"));
                if let Some(dfe) = page.detail_frame_entry.take() {
                    if !has_key(&dfe) {
                        warnings.push(format!(
                            "[impromptu-ui] warning: plugin '{plugin}' [[ui.pages]] id '{}' ignored: detail_frame_entry '{dfe}' missing from verified asset tree",
                            page.id
                        ));
                        continue;
                    }
                    page.detail_frame_url = Some(format!("{base}/{dfe}"));
                }
            }
        }
        out.push(page);
    }
    out
}

/// Deterministic 3-pass cross-plugin collision resolution (`specs/workbench.md` §7.5.3):
/// 1. `plugin == "workbench"` (`settings` is unconditionally unoverridable),
/// 2. `is_builtin == true` before external `plugin_roots` (`is_builtin == false`),
/// 3. ascending lexical plugin `name`, then manifest declaration order.
///
/// Pass 1 claims primary `page.id`s; Pass 2 claims `aliases[*].id` (never shadowing any primary
/// `page.id`); Pass 3 claims `slash` triggers (primary before alias, same precedence order).
/// Returns exact `[impromptu-ui] warning:` messages for every dropped duplicate.
pub(crate) fn resolve_mvp_plugin_pages(bundles: &mut [super::asset_pack::MvpPluginBundle]) -> Vec<String> {
    let mut order: Vec<usize> = (0..bundles.len()).collect();
    order.sort_by(|&a, &b| {
        let ba = &bundles[a];
        let bb = &bundles[b];
        (
            !(ba.is_first_party() && ba.name == WORKBENCH_PLUGIN),
            !ba.is_first_party(),
            ba.name.as_str(),
        )
            .cmp(&(
                !(bb.is_first_party() && bb.name == WORKBENCH_PLUGIN),
                !bb.is_first_party(),
                bb.name.as_str(),
            ))
    });

    let mut warnings = Vec::new();
    let mut claimed_ids: HashMap<String, String> = HashMap::new();

    // Pass 1: primary page IDs.
    for &idx in &order {
        let plugin = bundles[idx].name.clone();
        bundles[idx].pages.retain(|page| {
            if let Some(winner) = claimed_ids.get(&page.id) {
                warnings.push(format!(
                    "[impromptu-ui] warning: plugin '{plugin}' duplicate [[ui.pages]] id '{}' ignored (owned by '{winner}')",
                    page.id
                ));
                false
            } else {
                claimed_ids.insert(page.id.clone(), plugin.clone());
                true
            }
        });
    }

    // Pass 2: alias IDs (never shadow any primary page ID from Pass 1).
    for &idx in &order {
        let plugin = bundles[idx].name.clone();
        for page in &mut bundles[idx].pages {
            let page_id = page.id.clone();
            page.aliases.retain(|alias| {
                if let Some(winner) = claimed_ids.get(&alias.id) {
                    warnings.push(format!(
                        "[impromptu-ui] warning: plugin '{plugin}' duplicate [[ui.pages]] alias '{}' on page '{page_id}' ignored (owned by '{winner}')",
                        alias.id
                    ));
                    false
                } else {
                    claimed_ids.insert(alias.id.clone(), plugin.clone());
                    true
                }
            });
        }
    }

    // Pass 3: slash triggers (primary pages first, then aliases, same bundle precedence).
    let mut claimed_slashes: HashMap<String, String> = HashMap::new();
    for &idx in &order {
        let plugin = bundles[idx].name.clone();
        for page in &mut bundles[idx].pages {
            if let Some(ref sl) = page.slash {
                if let Some(winner) = claimed_slashes.get(sl) {
                    warnings.push(format!(
                        "[impromptu-ui] warning: plugin '{plugin}' duplicate [[ui.pages]] slash '{sl}' on page '{}' ignored (owned by '{winner}')",
                        page.id
                    ));
                    page.slash = None;
                    page.slash_arg_param = None;
                } else {
                    claimed_slashes.insert(sl.clone(), plugin.clone());
                }
            }
        }
    }
    for &idx in &order {
        let plugin = bundles[idx].name.clone();
        for page in &mut bundles[idx].pages {
            let page_id = page.id.clone();
            for alias in &mut page.aliases {
                if let Some(ref sl) = alias.slash {
                    if let Some(winner) = claimed_slashes.get(sl) {
                        warnings.push(format!(
                            "[impromptu-ui] warning: plugin '{plugin}' duplicate [[ui.pages]] slash '{sl}' on page '{page_id}' alias '{}' ignored (owned by '{winner}')",
                            alias.id
                        ));
                        alias.slash = None;
                        alias.slash_arg_param = None;
                    } else {
                        claimed_slashes.insert(sl.clone(), plugin.clone());
                    }
                }
            }
        }
    }

    warnings
}
