//! Three-scope settings domain layer (`user`, `store`, and `instance`) per
//! `specs/multi-user.md`.
//!
//! - `user`: per-human UI preferences persisted in `state:human:<id>:ui.prefs`
//!   with `["state", "visibility:self"]` tags and `expected_version` CAS.
//! - `store`: per-Store space metadata persisted in `policy:store.settings`
//!   (`["kind:policy"]`, `OMITTED_ACTOR` owner preservation, read-only
//!   `store:meta` `display_name` fallback) plus `channel_acls` mutated via
//!   [`crate::rbac::upsert_channel_acl`] and read without DDL.
//! - `instance`: strict direct-human host-operator authorization gate for
//!   host-level `config.toml` and raw settings, failing closed on `MultiUser`
//!   Stores even when `[plugins.rbac].enabled = false`.

use crate::elevations::{
    is_human_admin_request, is_human_owner_directive, is_non_human_principal,
    same_human_or_exact_principal, tenancy_has_human_owner, REVOKED_PRINCIPAL_TAGS,
};
use crate::policy::scrub_url_userinfo;
use crate::rbac::{
    commit_checks::has_owner_only_visibility, commit_meta_for_context,
    load_store_members_checked, member_is_suspended_or_revoked, members::is_store_owner_caller,
    resolve_store_trusted_context, try_list_channel_acls, upsert_channel_acl, ChannelAcl,
    InstructionProvenance, PrincipalRole, Rbac, RbacConfig, StoreMember, StoreMemberStatus,
    StoreRoster, TrustedContext,
};
use crate::shortcuts::{
    is_valid_command_id, parse_canonical_chord, parse_shortcut_override, validate_owned_command_id,
    ChordTimeout, MAX_SHORTCUTS_PER_PLUGIN, SHORTCUT_PRESET_IDS,
};
use crate::wait_race::truncate_utf8_bytes;
use impromptu_core::plugin::is_valid_plugin_ident;
use impromptu_core::redact::{redact_secrets, REDACTED, REDACTED_PEM};
use impromptu_core::state::{
    apply_json_merge_patch, cas_conflict, format_state_node_id,
    is_human_principal, is_valid_handle_segment, node_visibility_markers, normalize_tag,
    redact_uri_passwords_in_text, validate_caller_principal, validate_id, Caller, CommitError,
    CommitOp, Precondition, StoreBackend, StoreBackendExt, DEFAULT_HUMAN_PRINCIPAL, MAX_TAG_LEN,
    OMITTED_ACTOR, OWNER_HANDLE_DELIM, PERMISSION_DENIED_PREFIX, STORE_META_NODE_ID,
};
use super::{is_secret_setting_key, scrub_nested_secrets};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::{self, Write};
use std::path::Path;

/// Canonical state-node key suffix for per-user UI preferences (`state:human:<id>:ui.prefs`).
pub const USER_PREFS_STATE_KEY: &str = "ui.prefs";
/// Built-in state tag attached to every persisted user preferences node.
pub const USER_PREFS_TAG_STATE: &str = "state";
/// Self-only visibility tag attached to every persisted user preferences node.
pub const USER_PREFS_TAG_VISIBILITY_SELF: &str = "visibility:self";
/// Canonical Store-scoped policy node holding `Owner`/`Admin`-editable space settings.
pub const STORE_SETTINGS_NODE_ID: &str = "policy:store.settings";
/// Sole node tag permitted on [`STORE_SETTINGS_NODE_ID`].
pub const STORE_SETTINGS_TAG_KIND_POLICY: &str = "kind:policy";
/// Maximum serialized JSON byte size for a user preferences patch or persisted document.
pub const MAX_USER_PREFS_BYTES: usize = 64 * 1024;
/// Maximum serialized JSON byte size for a user profile patch.
pub const MAX_USER_PROFILE_BYTES: usize = 16 * 1024;
/// Maximum character count for an editable human profile `display_name`.
pub const MAX_PROFILE_DISPLAY_NAME_CHARS: usize = 128;
/// Maximum byte length for an editable human profile `handle`.
pub const MAX_PROFILE_HANDLE_BYTES: usize = 32;
/// Maximum character count for an editable human profile `title`.
pub const MAX_PROFILE_TITLE_CHARS: usize = 128;
/// Maximum character count for an editable human profile `bio`.
pub const MAX_PROFILE_BIO_CHARS: usize = 500;
/// Maximum byte length for an editable human profile `avatar` Store blob path.
pub const MAX_PROFILE_AVATAR_BYTES: usize = 256;
/// Maximum serialized JSON byte size for a store settings patch or persisted document.
pub const MAX_STORE_SETTINGS_BYTES: usize = 64 * 1024;

const MAX_THEME_ID_BYTES: usize = 64;
const MAX_PAGE_ID_BYTES: usize = 64;
const MAX_NAV_RAIL_ITEMS: usize = 64;
const MAX_SHORTCUT_BINDINGS: usize = 256;
const MAX_SHORTCUT_PLUGINS: usize = 64;
const MAX_MUTED_CHANNELS: usize = 128;
const MIN_TEXT_SCALE: f64 = 0.85;
const MAX_TEXT_SCALE: f64 = 2.0;
const MAX_DISPLAY_NAME_CHARS: usize = 128;
const MAX_DESCRIPTION_CHARS: usize = 1024;
const MAX_TOKEN_BYTES: usize = 64;
const MAX_CHANNEL_NAME_BYTES: usize = MAX_TAG_LEN - "channel:".len();
const MAX_DEFAULT_CHANNELS: usize = 64;
const MAX_CHANNEL_ACLS_PER_PATCH: usize = 64;
const MAX_ACL_PRINCIPALS: usize = 256;
const MAX_ACL_ROLES: usize = 16;
const MAX_ERROR_MESSAGE_BYTES: usize = 512;
const MAX_ERROR_KEY_BYTES: usize = 64;

const REDACTED_PATH: &str = "[REDACTED_PATH]";
const REDACTED_QUERY: &str = "?[REDACTED]";
const CONFIG_LOAD_ERR_MSG: &str = "failed to load host RBAC configuration";

const COLOR_SCHEME_VALUES: &[&str] = &["system", "light", "dark"];
const DENSITY_VALUES: &[&str] = &["compact", "default", "comfortable"];
const CONTRAST_VALUES: &[&str] = &["system", "normal", "more"];
const DIGEST_VALUES: &[&str] = &["off", "instant", "hourly", "daily", "weekly"];

const USER_PREF_KEYS: &[&str] = &[
    "theme",
    "color_scheme",
    "contrast",
    "density",
    "text_scale",
    "reduced_motion",
    "shortcuts",
    "nav_rail",
    "default_landing_page",
    "notifications",
];
const USER_PREF_NESTED_PREFIXES: &[&str] = &["shortcuts.", "nav_rail.", "notifications."];
const USER_EXTRA_SCOPE_KEYS: &[&str] = &["ui_read_markers", "diff_progress", "selection"];
const SHORTCUT_PREF_KEYS: &[&str] = &["preset", "chord_timeout_ms", "bindings", "plugins"];
const STRUCTURED_SHORTCUT_KEYS: &[&str] = &["chord", "when", "args", "platform"];
const NAV_RAIL_PREF_KEYS: &[&str] = &["collapsed", "order", "unpinned"];
const NOTIFICATION_PREF_KEYS: &[&str] = &["enabled", "mentions_only", "digest", "muted_channels"];

const STORE_DOC_KEYS: &[&str] = &[
    "display_name",
    "description",
    "accent",
    "icon",
    "default_channels",
];
const STORE_OWNER_ONLY_KEYS: &[&str] = &[
    "profile",
    "tenancy",
    "multi_user",
    "policy:elevations",
    STORE_META_NODE_ID,
];
const STORE_EXTRA_SCOPE_KEYS: &[&str] = &[
    "store_members",
    "invites",
    "review_gate",
    "quota_budgets",
    "shared_views",
    "shared_layouts",
];
const STORE_SCOPE_PREFIXES: &[&str] = &["review_gate.", "quota_budgets.", "tenancy."];

const INSTANCE_UI_KEYS: &[&str] = &[
    "enabled",
    "bind",
    "port",
    "tls",
    "cors",
    "cors_origins",
    "trusted_proxies",
    "auth_dir",
    "auth_token",
    "allow_remote",
    "allow_unauthenticated",
    "device_auth",
    "oidc",
    "auth",
    "instance_name",
    "base_path",
    "public_url",
    "allow_funnel",
    "funnel_allow_paths",
    "hot_reload",
    "allow_restart",
    "construction_mode",
    "frontend_dir",
    "stale_after_secs",
    "poll_ms",
    "developer_mode",
    "logo_fg",
    "logo_bg",
    "logo_accent",
    "user_name",
];
const INSTANCE_UI_PREFIXES: &[&str] = &["tls.", "oidc.", "auth.", "cors."];
const INSTANCE_BARE_KEYS: &[&str] = &[
    "bind",
    "port",
    "tls",
    "cors",
    "cors_origins",
    "trusted_proxies",
    "auth_dir",
    "auth_token",
    "allow_remote",
    "allow_unauthenticated",
    "device_auth",
    "oidc",
];
const INSTANCE_SECTIONS: &[&str] = &[
    "plugins", "models", "stores", "store", "secrets", "upgrade", "dev", "tools", "stack", "roles",
];

/// Non-overlapping ownership and authorization scope for a setting key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingScope {
    /// Per-human UI preferences (`state:human:<id>:ui.prefs` on shared hosts).
    User,
    /// Per-Store space settings and policies (`Owner`/`Admin` gated).
    Store,
    /// Host-level `config.toml` and runtime settings (host operator only).
    Instance,
}

/// Alias matching `specs/multi-user.md` M2.3 (`SettingsScope`).
pub type SettingsScope = SettingScope;

impl SettingScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Store => "store",
            Self::Instance => "instance",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "user" => Some(Self::User),
            "store" => Some(Self::Store),
            "instance" => Some(Self::Instance),
            _ => None,
        }
    }
}

/// Classifies a known setting key or dotted path into its [`SettingScope`].
///
/// Returns `None` for unrecognized keys so callers fail closed instead of guessing a scope.
pub fn classify_setting_scope(key: &str) -> Option<SettingScope> {
    let clean = key.trim();
    if clean.is_empty() {
        return None;
    }
    let ui_sub = clean.strip_prefix("ui.");
    let user_candidate = ui_sub.unwrap_or(clean);
    if USER_PREF_KEYS.contains(&user_candidate)
        || USER_PREF_NESTED_PREFIXES
            .iter()
            .any(|pfx| user_candidate.starts_with(pfx))
        || (ui_sub.is_none() && USER_EXTRA_SCOPE_KEYS.contains(&clean))
    {
        return Some(SettingScope::User);
    }
    if clean == "channel_acls"
        || STORE_DOC_KEYS.contains(&clean)
        || STORE_OWNER_ONLY_KEYS.contains(&clean)
        || STORE_EXTRA_SCOPE_KEYS.contains(&clean)
        || STORE_SCOPE_PREFIXES.iter().any(|pfx| clean.starts_with(pfx))
    {
        return Some(SettingScope::Store);
    }
    if clean == "ui" || INSTANCE_BARE_KEYS.contains(&clean) {
        return Some(SettingScope::Instance);
    }
    if let Some(sub) = ui_sub {
        if INSTANCE_UI_KEYS.contains(&sub)
            || INSTANCE_UI_PREFIXES.iter().any(|pfx| sub.starts_with(pfx))
        {
            return Some(SettingScope::Instance);
        }
    }
    if INSTANCE_SECTIONS.iter().any(|sec| {
        clean == *sec
            || clean
                .strip_prefix(sec)
                .is_some_and(|rest| rest.starts_with('.'))
    }) {
        return Some(SettingScope::Instance);
    }
    None
}

/// Typed, redacted error returned by scoped settings helpers, mapping directly to HTTP status
/// codes (`400`, `403`, `409`, `500`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopedSettingsError {
    /// Malformed, out-of-scope, unknown, or oversized input (`400`).
    Invalid(String),
    /// Caller lacks authorization or required provenance (`403`).
    Forbidden(String),
    /// Optimistic concurrency `expected_version` mismatch (`409`).
    Conflict(String),
    /// Store read/write, stored-data corruption, or host RBAC config load failure (`500`).
    Store(String),
}

impl ScopedSettingsError {
    pub const fn http_status(&self) -> u16 {
        match self {
            Self::Invalid(_) => 400,
            Self::Forbidden(_) => 403,
            Self::Conflict(_) => 409,
            Self::Store(_) => 500,
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::Invalid(m) | Self::Forbidden(m) | Self::Conflict(m) | Self::Store(m) => m,
        }
    }
}

impl fmt::Display for ScopedSettingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for ScopedSettingsError {}

/// Validated per-user keyboard shortcut preferences.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UserShortcutPrefs {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chord_timeout_ms: Option<ChordTimeout>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub bindings: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub plugins: BTreeMap<String, BTreeMap<String, Value>>,
}

impl UserShortcutPrefs {
    fn is_empty(&self) -> bool {
        self.preset.is_none()
            && self.chord_timeout_ms.is_none()
            && self.bindings.is_empty()
            && self.plugins.is_empty()
    }

    fn normalize_and_validate(&mut self) -> Result<(), String> {
        if let Some(ref raw) = self.preset {
            self.preset = Some(validate_enum_value("shortcuts.preset", raw, SHORTCUT_PRESET_IDS)?);
        }
        if let Some(ct) = self.chord_timeout_ms {
            self.chord_timeout_ms = Some(ct.validate()?);
        }
        if self.bindings.len() > MAX_SHORTCUT_BINDINGS {
            return Err(format!(
                "shortcuts.bindings exceeds {MAX_SHORTCUT_BINDINGS} entries"
            ));
        }
        let mut norm_bindings = BTreeMap::new();
        for (cmd, chord) in &self.bindings {
            if !is_valid_command_id(cmd) {
                return Err(format!(
                    "shortcuts.bindings contains invalid command id '{}'",
                    short_key(cmd)
                ));
            }
            let canon = if chord.is_empty() {
                String::new()
            } else {
                parse_canonical_chord(chord).map_err(|e| {
                    format!("invalid chord for shortcuts.bindings.'{}': {e}", short_key(cmd))
                })?
            };
            norm_bindings.insert(cmd.clone(), canon);
        }
        self.bindings = norm_bindings;

        if self.plugins.len() > MAX_SHORTCUT_PLUGINS {
            return Err(format!(
                "shortcuts.plugins exceeds {MAX_SHORTCUT_PLUGINS} plugins"
            ));
        }
        let mut norm_plugins = BTreeMap::new();
        for (plugin, cmds) in &self.plugins {
            if !is_valid_plugin_ident(plugin) {
                return Err(format!(
                    "shortcuts.plugins contains invalid plugin id '{}'",
                    short_key(plugin)
                ));
            }
            if cmds.len() > MAX_SHORTCUTS_PER_PLUGIN {
                return Err(format!(
                    "shortcuts.plugins.{} exceeds {MAX_SHORTCUTS_PER_PLUGIN} entries",
                    short_key(plugin)
                ));
            }
            let mut norm_cmds = BTreeMap::new();
            for (cmd, val) in cmds {
                validate_owned_command_id(plugin, cmd).map_err(|(_, msg)| msg)?;
                let parsed = parse_shortcut_override(plugin, val).map_err(|(_, msg)| msg)?;
                norm_cmds.insert(cmd.clone(), parsed.to_json());
            }
            if !norm_cmds.is_empty() {
                norm_plugins.insert(plugin.clone(), norm_cmds);
            }
        }
        self.plugins = norm_plugins;
        Ok(())
    }
}

/// Validated per-user navigation rail preferences.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UserNavRailPrefs {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collapsed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub order: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unpinned: Option<Vec<String>>,
}

fn normalize_nav_rail_list(field: &str, items: &[String]) -> Result<Vec<String>, String> {
    if items.len() > MAX_NAV_RAIL_ITEMS {
        return Err(format!("{field} exceeds {MAX_NAV_RAIL_ITEMS} entries"));
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let id = validate_page_id(field, item)?;
        if !seen.insert(id.clone()) {
            return Err(format!("{field} contains duplicate page '{id}'"));
        }
        out.push(id);
    }
    Ok(out)
}

impl UserNavRailPrefs {
    fn is_empty(&self) -> bool {
        self.collapsed.is_none() && self.order.is_none() && self.unpinned.is_none()
    }

    fn normalize_and_validate(&mut self) -> Result<(), String> {
        if let Some(ref items) = self.order {
            self.order = Some(normalize_nav_rail_list("nav_rail.order", items)?);
        }
        if let Some(ref items) = self.unpinned {
            self.unpinned = Some(normalize_nav_rail_list("nav_rail.unpinned", items)?);
        }
        if let (Some(order), Some(unpinned)) = (&self.order, &self.unpinned) {
            let pinned: BTreeSet<&str> = order.iter().map(String::as_str).collect();
            if let Some(dup) = unpinned.iter().find(|id| pinned.contains(id.as_str())) {
                return Err(format!(
                    "nav_rail.unpinned page '{dup}' cannot also appear in nav_rail.order"
                ));
            }
        }
        Ok(())
    }
}

/// Validated per-user notification and digest preferences.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UserNotificationPrefs {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mentions_only: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub muted_channels: Option<Vec<String>>,
}

impl UserNotificationPrefs {
    fn is_empty(&self) -> bool {
        self.enabled.is_none()
            && self.mentions_only.is_none()
            && self.digest.is_none()
            && self.muted_channels.is_none()
    }

    fn normalize_and_validate(&mut self) -> Result<(), String> {
        if let Some(ref raw) = self.digest {
            self.digest = Some(validate_enum_value("notifications.digest", raw, DIGEST_VALUES)?);
        }
        if let Some(ref channels) = self.muted_channels {
            self.muted_channels = Some(normalize_channel_list(
                "notifications.muted_channels",
                channels,
                MAX_MUTED_CHANNELS,
            )?);
        }
        Ok(())
    }
}

/// Validated sparse per-user UI preferences persisted in `state:human:<id>:ui.prefs`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UserPrefs {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color_scheme: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contrast: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub density: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_scale: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reduced_motion: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shortcuts: Option<UserShortcutPrefs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nav_rail: Option<UserNavRailPrefs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_landing_page: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notifications: Option<UserNotificationPrefs>,
}

impl UserPrefs {
    fn normalize_and_validate(&mut self) -> Result<(), String> {
        if let Some(ref raw) = self.theme {
            self.theme = Some(validate_slug_token("theme", raw, MAX_THEME_ID_BYTES)?);
        }
        if let Some(ref raw) = self.color_scheme {
            self.color_scheme = Some(validate_enum_value("color_scheme", raw, COLOR_SCHEME_VALUES)?);
        }
        if let Some(ref raw) = self.contrast {
            self.contrast = Some(validate_enum_value("contrast", raw, CONTRAST_VALUES)?);
        }
        if let Some(ref raw) = self.density {
            self.density = Some(validate_enum_value("density", raw, DENSITY_VALUES)?);
        }
        if let Some(scale) = self.text_scale {
            if !scale.is_finite() || !(MIN_TEXT_SCALE..=MAX_TEXT_SCALE).contains(&scale) {
                return Err(format!(
                    "text_scale must be a finite number in {MIN_TEXT_SCALE}..={MAX_TEXT_SCALE}"
                ));
            }
        }
        if let Some(ref mut sc) = self.shortcuts {
            sc.normalize_and_validate()?;
            if sc.is_empty() {
                self.shortcuts = None;
            }
        }
        if let Some(ref mut nav) = self.nav_rail {
            nav.normalize_and_validate()?;
            if nav.is_empty() {
                self.nav_rail = None;
            }
        }
        if let Some(ref raw) = self.default_landing_page {
            self.default_landing_page = Some(validate_page_id("default_landing_page", raw)?);
        }
        if let Some(ref mut notif) = self.notifications {
            notif.normalize_and_validate()?;
            if notif.is_empty() {
                self.notifications = None;
            }
        }
        Ok(())
    }
}

/// Caller-scoped projection of a human user's persisted UI preferences.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UserPrefsView {
    pub scope: SettingScope,
    pub principal: String,
    pub node_id: String,
    pub version: u64,
    pub writable: bool,
    pub prefs: UserPrefs,
}

const USER_PROFILE_KEYS: &[&str] = &["display_name", "handle", "title", "bio", "avatar"];
const USER_PROFILE_REQUIRED_TAGS: &[&str] = &["actor", "human"];
const PROFILE_BLOB_PATH_MARKER: &str = "/api/v1/blobs/";
const PROFILE_BLOB_SHA256_LEN: usize = 64;

/// Validated editable human profile fields persisted on the canonical `human:<id>` actor node.
///
/// Kept strictly separate from the immutable `human:<id>` principal ID, `store_members` RBAC,
/// and `body.{user_name,name,role,status}` so audience counting, mention routing, and role tags
/// never drift.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UserProfile {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bio: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
}

/// Authenticated human caller's view of their own `human:<id>` profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserProfileView {
    pub scope: SettingScope,
    pub principal: String,
    pub node_id: String,
    pub version: u64,
    pub writable: bool,
    pub profile: UserProfile,
}

/// Visibility tier applied to a [`StoreSettingsView`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreSettingsAccess {
    /// `Owner` or `Admin`: editable settings, `channel_acls`, active `member_count`, and audit info.
    Full,
    /// `Member`: read-only space summary without ACLs, member counts, or audit metadata.
    Summary,
    /// Authenticated `Guest`: minimal space badge fields only (`display_name`, `accent`, `icon`).
    Guest,
}

/// Validated `channel_acls` entry accepted inside a [`patch_store_settings`] payload.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ChannelAclInput {
    pub channel: String,
    pub read_roles: Vec<PrincipalRole>,
    pub write_roles: Vec<PrincipalRole>,
    pub allow_principals: Vec<String>,
    pub deny_principals: Vec<String>,
    pub owner_only_write: bool,
}

impl ChannelAclInput {
    fn into_channel_acl(self) -> Result<ChannelAcl, String> {
        let channel = normalize_channel_name("channel_acls.channel", &self.channel)?;
        let read_roles = normalize_role_list("channel_acls.read_roles", &self.read_roles)?;
        let write_roles = normalize_role_list("channel_acls.write_roles", &self.write_roles)?;
        let allow_principals = normalize_acl_principals(
            "channel_acls.allow_principals",
            &self.allow_principals,
            false,
        )?;
        let deny_principals = normalize_acl_principals(
            "channel_acls.deny_principals",
            &self.deny_principals,
            true,
        )?;
        Ok(ChannelAcl::new(
            channel,
            read_roles,
            write_roles,
            allow_principals,
            deny_principals,
            self.owner_only_write,
        ))
    }
}

/// Role-filtered projection of Store-scoped settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoreSettingsView {
    pub scope: SettingScope,
    pub access: StoreSettingsAccess,
    pub writable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_channels: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_acls: Option<Vec<ChannelAcl>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at_ms: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct StoreSettingsDoc {
    #[serde(skip_serializing_if = "Option::is_none")]
    display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    accent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    icon: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    default_channels: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    updated_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    updated_at_ms: Option<i64>,
}

impl StoreSettingsDoc {
    fn normalize_and_validate(&mut self) -> Result<(), String> {
        if let Some(ref raw) = self.display_name {
            self.display_name = Some(validate_bounded_text(
                "display_name",
                raw,
                MAX_DISPLAY_NAME_CHARS,
                false,
            )?);
        }
        if let Some(ref raw) = self.description {
            self.description = Some(validate_bounded_text(
                "description",
                raw,
                MAX_DESCRIPTION_CHARS,
                true,
            )?);
        }
        if let Some(ref raw) = self.accent {
            self.accent = Some(validate_accent(raw)?);
        }
        if let Some(ref raw) = self.icon {
            self.icon = Some(validate_slug_token("icon", raw, MAX_TOKEN_BYTES)?);
        }
        self.default_channels =
            normalize_channel_list("default_channels", &self.default_channels, MAX_DEFAULT_CHANNELS)?;
        if let Some(ref raw) = self.updated_by {
            let clean = validate_principal_token("updated_by", raw)
                .map_err(|_| "updated_by must be a valid principal token".to_string())?;
            self.updated_by = Some(clean.to_string());
        }
        Ok(())
    }
}

/// Returns `true` iff `body` is a valid, bounded [`STORE_SETTINGS_NODE_ID`] JSON object containing
/// strictly canonical `Owner`/`Admin`-editable fields (used by `Rbac` to block raw `Admin` writes
/// injecting `Owner`-only keys, visibility markers, or malformed payloads).
pub(crate) fn is_admin_editable_store_settings_body(body: &Value) -> bool {
    if !body.is_object() || check_json_size(body, MAX_STORE_SETTINGS_BYTES, "store settings").is_err()
    {
        return false;
    }
    parse_store_settings_doc(body).is_ok()
}

/// Returns the canonical `state:human:<id>:ui.prefs` node ID for a canonical human principal.
pub fn user_prefs_node_id(principal: &str) -> Result<String, ScopedSettingsError> {
    if !is_canonical_human(principal) {
        return Err(ScopedSettingsError::Forbidden(
            "permission denied: user preferences require a canonical 'human:<id>' principal".into(),
        ));
    }
    let p = principal.trim();
    format_state_node_id(p, USER_PREFS_STATE_KEY).map_err(|_| {
        ScopedSettingsError::Forbidden(
            "permission denied: invalid human principal for user preferences".into(),
        )
    })
}

/// Reads the authenticated human caller's own UI preferences from `state:human:<id>:ui.prefs`.
///
/// Authenticated `MultiUser` `Guest` callers receive a read-only view (`writable = false`);
/// non-human, bare `human`, unauthenticated, revoked, unlisted, untrusted, and (on `MultiUser`)
/// `human:owner` callers are rejected with [`ScopedSettingsError::Forbidden`].
pub fn read_user_prefs(
    config_path: Option<&Path>,
    store: &dyn StoreBackend,
    untrusted: bool,
    caller: &Caller,
) -> Result<UserPrefsView, ScopedSettingsError> {
    let paths = [config_path, store.path()];
    let (auth, node_id) = authorize_user_prefs(config_path, store, untrusted, caller, &paths)?;
    let (version, prefs) = load_user_prefs_node(store, &node_id, &auth.principal, &paths)?;
    Ok(UserPrefsView {
        scope: SettingScope::User,
        principal: auth.principal,
        node_id,
        version,
        writable: auth.role != ScopedHumanRole::Guest,
        prefs,
    })
}

/// Applies an RFC 7396 JSON Merge Patch to the authenticated human caller's own
/// `state:human:<id>:ui.prefs` node with `expected_version` CAS, never touching another user's
/// node or host `config.toml`.
pub fn patch_user_prefs(
    config_path: Option<&Path>,
    store: &dyn StoreBackend,
    untrusted: bool,
    caller: &Caller,
    patch: &Value,
    expected_version: Option<u64>,
) -> Result<UserPrefsView, ScopedSettingsError> {
    let paths = [config_path, store.path()];
    let (auth, node_id) = authorize_user_prefs(config_path, store, untrusted, caller, &paths)?;
    if auth.role == ScopedHumanRole::Guest {
        return Err(ScopedSettingsError::Forbidden(
            "permission denied: guest callers cannot modify user preferences".into(),
        ));
    }
    check_json_size(patch, MAX_USER_PREFS_BYTES, "user preferences patch")
        .map_err(|e| invalid_err(&e, &paths))?;
    let patch_map = validate_user_prefs_patch_shape(patch).map_err(|e| invalid_err(&e, &paths))?;

    let (cur_ver, cur_prefs) = load_user_prefs_node(store, &node_id, &auth.principal, &paths)?;
    check_expected_version(&node_id, expected_version, cur_ver, &paths)?;
    if patch_map.is_empty() {
        return Ok(UserPrefsView {
            scope: SettingScope::User,
            principal: auth.principal,
            node_id,
            version: cur_ver,
            writable: true,
            prefs: cur_prefs,
        });
    }

    let mut merged = serde_json::to_value(&cur_prefs)
        .map_err(|_| ScopedSettingsError::Store("failed to encode user preferences".into()))?;
    apply_json_merge_patch(&mut merged, patch).map_err(|e| invalid_err(&e, &paths))?;
    let next_prefs = parse_user_prefs(&merged).map_err(|e| invalid_err(&e, &paths))?;
    let next_body = serde_json::to_value(&next_prefs)
        .map_err(|_| ScopedSettingsError::Store("failed to encode user preferences".into()))?;
    check_json_size(&next_body, MAX_USER_PREFS_BYTES, "user preferences")
        .map_err(|e| invalid_err(&e, &paths))?;

    let pre = [Precondition::NodeVersion {
        id: node_id.clone(),
        expected: cur_ver,
    }];
    let ops = [CommitOp::PutNode {
        id: Some(node_id.clone()),
        tags: vec![
            USER_PREFS_TAG_STATE.to_string(),
            USER_PREFS_TAG_VISIBILITY_SELF.to_string(),
        ],
        owner: auth.principal.clone(),
        body: next_body,
    }];
    let meta = commit_meta_for_context(&auth.tctx, None);
    let res = store
        .commit_with_meta(&auth.caller.principal, &pre, &ops, &meta)
        .map_err(|e| map_commit_error(e, &paths))?;
    let new_ver = committed_node_version(store, &res.nodes, &node_id, &paths)?;
    Ok(UserPrefsView {
        scope: SettingScope::User,
        principal: auth.principal,
        node_id,
        version: new_ver,
        writable: true,
        prefs: next_prefs,
    })
}

/// Reads the authenticated human caller's own editable profile from their `human:<id>` actor node.
///
/// Authenticated `Guest` callers receive a read-only view (`writable = false`); non-human,
/// unauthenticated, revoked, unlisted, and untrusted callers receive
/// [`ScopedSettingsError::Forbidden`].
pub fn read_user_profile(
    config_path: Option<&Path>,
    store: &dyn StoreBackend,
    untrusted: bool,
    caller: &Caller,
) -> Result<UserProfileView, ScopedSettingsError> {
    let paths = [config_path, store.path()];
    let auth = authorize_user_profile(config_path, store, untrusted, caller, None, &paths)?;
    let (version, _tags, profile) = load_user_profile_node(store, &auth.principal, &paths)?;
    Ok(UserProfileView {
        scope: SettingScope::User,
        node_id: auth.principal.clone(),
        principal: auth.principal,
        version,
        writable: auth.role != ScopedHumanRole::Guest,
        profile,
    })
}

/// Applies an RFC 7396 JSON Merge Patch to the authenticated human caller's own `human:<id>`
/// actor node profile fields with `expected_version` CAS.
///
/// Fails closed with [`ScopedSettingsError::Forbidden`] (403) when `target_principal` names any
/// principal other than the authenticated caller (even for `Owner`/`Admin`), or when the caller
/// is a `Guest`, non-human, revoked, unlisted, or untrusted. Existing actor tags, `owner`, and
/// non-profile body fields are preserved via `PatchNode` (adding missing `actor`/`human` tags).
pub fn patch_user_profile(
    config_path: Option<&Path>,
    store: &dyn StoreBackend,
    untrusted: bool,
    caller: &Caller,
    target_principal: Option<&str>,
    patch: &Value,
    expected_version: Option<u64>,
) -> Result<UserProfileView, ScopedSettingsError> {
    let paths = [config_path, store.path()];
    let auth =
        authorize_user_profile(config_path, store, untrusted, caller, target_principal, &paths)?;
    if auth.role == ScopedHumanRole::Guest {
        return Err(ScopedSettingsError::Forbidden(
            "permission denied: guest callers cannot modify user profiles".into(),
        ));
    }
    check_json_size(patch, MAX_USER_PROFILE_BYTES, "user profile patch")
        .map_err(|e| invalid_err(&e, &paths))?;
    let norm_patch = normalize_user_profile_patch(patch).map_err(|e| invalid_err(&e, &paths))?;

    let node_id = auth.principal.clone();
    let (cur_ver, cur_tags, cur_profile) = load_user_profile_node(store, &node_id, &paths)?;
    check_expected_version(&node_id, expected_version, cur_ver, &paths)?;
    if norm_patch.is_empty() {
        return Ok(UserProfileView {
            scope: SettingScope::User,
            principal: auth.principal,
            node_id,
            version: cur_ver,
            writable: true,
            profile: cur_profile,
        });
    }

    let mut merged = serde_json::to_value(&cur_profile)
        .map_err(|_| ScopedSettingsError::Store("failed to encode user profile".into()))?;
    let patch_val = Value::Object(norm_patch);
    apply_json_merge_patch(&mut merged, &patch_val).map_err(|e| invalid_err(&e, &paths))?;
    let next_profile: UserProfile = serde_json::from_value(merged.clone())
        .map_err(|e| invalid_err(&e.to_string(), &paths))?;

    let mut ops = Vec::with_capacity(2);
    if cur_ver == 0 {
        if merged.as_object().is_none_or(Map::is_empty) {
            return Ok(UserProfileView {
                scope: SettingScope::User,
                principal: auth.principal,
                node_id,
                version: 0,
                writable: true,
                profile: next_profile,
            });
        }
        ops.push(CommitOp::PutNode {
            id: Some(node_id.clone()),
            tags: USER_PROFILE_REQUIRED_TAGS.iter().map(|t| (*t).to_string()).collect(),
            owner: auth.principal.clone(),
            body: merged,
        });
    } else {
        ops.push(CommitOp::PatchNode {
            id: node_id.clone(),
            patch: patch_val,
            actor: auth.principal.clone(),
        });
        let missing: Vec<String> = USER_PROFILE_REQUIRED_TAGS
            .iter()
            .filter(|want| !cur_tags.iter().any(|t| t.eq_ignore_ascii_case(want)))
            .map(|t| (*t).to_string())
            .collect();
        if !missing.is_empty() {
            ops.push(CommitOp::AddTags {
                id: node_id.clone(),
                tags: missing,
                actor: auth.principal.clone(),
            });
        }
    }

    let pre = [Precondition::NodeVersion {
        id: node_id.clone(),
        expected: cur_ver,
    }];
    let meta = commit_meta_for_context(&auth.tctx, None);
    let res = store
        .commit_with_meta(&auth.caller.principal, &pre, &ops, &meta)
        .map_err(|e| map_commit_error(e, &paths))?;
    let new_ver = res
        .nodes
        .iter()
        .filter(|n| n.id == node_id)
        .map(|n| n.version)
        .max()
        .map_or_else(|| committed_node_version(store, &res.nodes, &node_id, &paths), Ok)?;
    Ok(UserProfileView {
        scope: SettingScope::User,
        principal: auth.principal,
        node_id,
        version: new_ver,
        writable: true,
        profile: next_profile,
    })
}

/// Reads Store-scoped settings without executing any DDL (safe on read-only SQLite and RPC Stores),
/// returning a role-filtered [`StoreSettingsView`] against live `store_members`.
pub fn read_store_settings(
    config_path: Option<&Path>,
    store: &dyn StoreBackend,
    untrusted: bool,
    caller: &Caller,
) -> Result<StoreSettingsView, ScopedSettingsError> {
    let paths = [config_path, store.path()];
    let auth = resolve_scoped_human_auth(config_path, store, untrusted, caller, &paths)?;
    let (version, doc) = load_store_settings_node(store, &auth, &paths)?;
    build_store_settings_view(store, &auth, version, doc, &paths)
}

/// Patches `Owner`/`Admin`-editable Store settings in `policy:store.settings` (with
/// `expected_version` CAS) and optional `channel_acls` entries via [`upsert_channel_acl`].
///
/// All patch fields and ACL entries are validated before any write; `policy:store.settings` is
/// committed first under `expected_version` CAS, followed by each `channel_acls` entry via
/// [`upsert_channel_acl`]. Never mutates `store:meta` or `Owner`-only policy fields (`profile`,
/// `tenancy`, `multi_user`, `policy:elevations`).
pub fn patch_store_settings(
    config_path: Option<&Path>,
    store: &dyn StoreBackend,
    untrusted: bool,
    caller: &Caller,
    patch: &Value,
    expected_version: Option<u64>,
) -> Result<StoreSettingsView, ScopedSettingsError> {
    let paths = [config_path, store.path()];
    let auth = resolve_scoped_human_auth(config_path, store, untrusted, caller, &paths)?;
    if !matches!(auth.role, ScopedHumanRole::Owner | ScopedHumanRole::Admin) {
        return Err(ScopedSettingsError::Forbidden(
            "permission denied: modifying store settings requires Owner or Admin role".into(),
        ));
    }
    check_json_size(patch, MAX_STORE_SETTINGS_BYTES, "store settings patch")
        .map_err(|e| invalid_err(&e, &paths))?;
    let (doc_patch, pending_acls) = parse_store_settings_patch(patch, auth.role, &paths)?;

    let (cur_ver, cur_doc) = load_store_settings_node(store, &auth, &paths)?;
    check_expected_version(STORE_SETTINGS_NODE_ID, expected_version, cur_ver, &paths)?;

    let now_ms = store.now_ms();
    let (next_ver, next_doc) = if doc_patch.is_empty() {
        (cur_ver, cur_doc)
    } else {
        let mut merged = serde_json::to_value(&cur_doc)
            .map_err(|_| ScopedSettingsError::Store("failed to encode store settings".into()))?;
        apply_json_merge_patch(&mut merged, &Value::Object(doc_patch))
            .map_err(|e| invalid_err(&e, &paths))?;
        let mut doc = parse_store_settings_doc(&merged).map_err(|e| invalid_err(&e, &paths))?;
        doc.updated_by = Some(auth.principal.clone());
        doc.updated_at_ms = Some(now_ms);
        let next_body = serde_json::to_value(&doc)
            .map_err(|_| ScopedSettingsError::Store("failed to encode store settings".into()))?;
        check_json_size(&next_body, MAX_STORE_SETTINGS_BYTES, "store settings")
            .map_err(|e| invalid_err(&e, &paths))?;

        let pre = [Precondition::NodeVersion {
            id: STORE_SETTINGS_NODE_ID.to_string(),
            expected: cur_ver,
        }];
        let ops = [CommitOp::PutNode {
            id: Some(STORE_SETTINGS_NODE_ID.to_string()),
            tags: vec![STORE_SETTINGS_TAG_KIND_POLICY.to_string()],
            owner: OMITTED_ACTOR.to_string(),
            body: next_body,
        }];
        let meta = commit_meta_for_context(&auth.tctx, None);
        let res = store
            .commit_with_meta(&auth.caller.principal, &pre, &ops, &meta)
            .map_err(|e| map_commit_error(e, &paths))?;
        let ver = committed_node_version(store, &res.nodes, STORE_SETTINGS_NODE_ID, &paths)?;
        (ver, doc)
    };

    for acl in pending_acls {
        upsert_channel_acl(store, &auth.tctx, acl, now_ms)
            .map_err(|e| map_acl_upsert_error(&e, &paths))?;
    }

    build_store_settings_view(store, &auth, next_ver, next_doc, &paths)
}

/// Caller-scoped effective merge across `Instance -> Store -> User`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EffectiveSettingsView {
    pub principal: String,
    pub is_host_operator: bool,
    pub user: UserPrefsView,
    pub store: StoreSettingsView,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<Value>,
    pub effective: Value,
}

/// Merged, caller-scoped projection of `Instance -> Store -> User` settings.
///
/// Non-host-operator callers receive `instance: None` and zero `Instance`-only security/host
/// keys in `effective`; host operators receive redacted `Instance` fields alongside `Store` and
/// `User`. Neither `User` nor `Store` layers can override `Instance`-only keys.
pub fn resolve_effective_settings(
    config_path: Option<&Path>,
    store: &dyn StoreBackend,
    untrusted: bool,
    caller: &Caller,
    instance_settings: Option<&Value>,
) -> Result<EffectiveSettingsView, ScopedSettingsError> {
    let paths = [config_path, store.path()];
    let auth = resolve_scoped_human_auth(config_path, store, untrusted, caller, &paths)?;
    let host_rbac = load_host_rbac(config_path)?;
    let is_host_operator =
        authorize_host_operator_inner(&host_rbac.config, store, &auth.probe, &auth.principal, &paths)
            .is_ok();

    let instance_raw = load_instance_settings_value(config_path, instance_settings, &paths)?;
    let scrubbed_instance = scrub_nested_secrets(&instance_raw);
    let ui_defaults = extract_instance_ui_defaults(&scrubbed_instance, &paths)?;

    let (store_ver, store_doc) = load_store_settings_node(store, &auth, &paths)?;
    let store_view = build_store_settings_view(store, &auth, store_ver, store_doc, &paths)?;

    let user_node_id = user_prefs_node_id(&auth.principal)?;
    check_state_namespace(&user_node_id, &auth.principal)
        .map_err(|e| map_commit_error(e, &paths))?;
    let (user_ver, user_prefs) = load_user_prefs_node(store, &user_node_id, &auth.principal, &paths)?;

    let mut merged_user_val = serde_json::to_value(&ui_defaults)
        .map_err(|_| ScopedSettingsError::Store("failed to encode instance ui defaults".into()))?;
    let user_val = serde_json::to_value(&user_prefs)
        .map_err(|_| ScopedSettingsError::Store("failed to encode user preferences".into()))?;
    apply_json_merge_patch(&mut merged_user_val, &user_val).map_err(|e| invalid_err(&e, &paths))?;
    let effective_prefs = parse_user_prefs(&merged_user_val).map_err(|e| invalid_err(&e, &paths))?;
    let effective_user_val = serde_json::to_value(&effective_prefs)
        .map_err(|_| ScopedSettingsError::Store("failed to encode effective user prefs".into()))?;

    let instance_for_caller = if is_host_operator {
        scrubbed_instance.clone()
    } else {
        let ui_val = serde_json::to_value(&ui_defaults)
            .map_err(|_| ScopedSettingsError::Store("failed to encode ui defaults".into()))?;
        json!({ "ui": ui_val })
    };
    let store_layer_val = store_view_layer_value(&store_view)?;
    let effective = merge_scoped_settings_layers_inner(
        &instance_for_caller,
        &store_layer_val,
        &effective_user_val,
        &paths,
    )?;

    Ok(EffectiveSettingsView {
        principal: auth.principal.clone(),
        is_host_operator,
        user: UserPrefsView {
            scope: SettingScope::User,
            principal: auth.principal,
            node_id: user_node_id,
            version: user_ver,
            writable: auth.role != ScopedHumanRole::Guest,
            prefs: effective_prefs,
        },
        store: store_view,
        instance: is_host_operator.then_some(scrubbed_instance),
        effective,
    })
}

/// Pure precedence merge (`Instance -> Store -> User`) that scrubs secrets and forbids `User` or
/// `Store` layers from overriding `Instance`-only security/host keys (or `User` overriding `Store`).
pub fn merge_scoped_settings_layers(
    instance: &Value,
    store_layer: &Value,
    user_layer: &Value,
) -> Result<Value, ScopedSettingsError> {
    merge_scoped_settings_layers_inner(instance, store_layer, user_layer, &[])
}

fn merge_scoped_settings_layers_inner(
    instance: &Value,
    store_layer: &Value,
    user_layer: &Value,
    paths: &[Option<&Path>],
) -> Result<Value, ScopedSettingsError> {
    if !instance.is_object() {
        return Err(invalid_err("instance settings must be a JSON object", paths));
    }
    let store_map = store_layer
        .as_object()
        .ok_or_else(|| invalid_err("store settings layer must be a JSON object", paths))?;
    let user_map = user_layer
        .as_object()
        .ok_or_else(|| invalid_err("user settings layer must be a JSON object", paths))?;
    validate_layer_scope(store_map, SettingScope::Store, None, paths)?;
    validate_layer_scope(user_map, SettingScope::User, None, paths)?;

    let mut merged = scrub_nested_secrets(instance);
    if !store_map.is_empty() {
        apply_json_merge_patch(&mut merged, store_layer).map_err(|e| invalid_err(&e, paths))?;
    }
    let mut ui_patch = Map::new();
    for (k, v) in user_map {
        if k == "ui" {
            if let Some(sub) = v.as_object() {
                ui_patch.extend(sub.iter().map(|(sk, sv)| (sk.clone(), sv.clone())));
            }
        } else {
            ui_patch.insert(k.clone(), v.clone());
        }
    }
    if !ui_patch.is_empty() {
        let root_obj = merged
            .as_object_mut()
            .ok_or_else(|| invalid_err("instance settings must be a JSON object", paths))?;
        let ui_entry = root_obj.entry("ui".to_string()).or_insert_with(|| json!({}));
        if !ui_entry.is_object() {
            *ui_entry = json!({});
        }
        apply_json_merge_patch(ui_entry, &Value::Object(ui_patch))
            .map_err(|e| invalid_err(&e, paths))?;
    }
    Ok(scrub_nested_secrets(&merged))
}

fn validate_layer_scope(
    map: &Map<String, Value>,
    expected: SettingScope,
    prefix: Option<&str>,
    paths: &[Option<&Path>],
) -> Result<(), ScopedSettingsError> {
    for (k, v) in map {
        let full = prefix.map_or_else(|| k.clone(), |p| format!("{p}.{k}"));
        if is_secret_setting_key(k) {
            return Err(forbidden_err(
                &format!("permission denied: {} scope cannot set secret or instance key '{}'", expected.as_str(), short_key(&full)),
                paths,
            ));
        }
        if expected == SettingScope::User && k == "ui" && prefix.is_none() {
            let sub = v.as_object().ok_or_else(|| invalid_err("user 'ui' settings must be a JSON object", paths))?;
            validate_layer_scope(sub, expected, Some("ui"), paths)?;
            continue;
        }
        match classify_setting_scope(&full).or_else(|| classify_setting_scope(k)) {
            Some(s) if s == expected => {}
            Some(SettingScope::Instance) => {
                return Err(forbidden_err(
                    &format!("permission denied: {} scope cannot override instance setting '{}'", expected.as_str(), short_key(&full)),
                    paths,
                ));
            }
            Some(SettingScope::Store) if expected == SettingScope::User => {
                return Err(forbidden_err(
                    &format!("permission denied: user scope cannot override store setting '{}'", short_key(&full)),
                    paths,
                ));
            }
            Some(_) | None => return Err(invalid_err(&unexpected_key_msg(&full, expected), paths)),
        }
    }
    Ok(())
}

fn load_instance_settings_value(
    config_path: Option<&Path>,
    explicit: Option<&Value>,
    paths: &[Option<&Path>],
) -> Result<Value, ScopedSettingsError> {
    if let Some(val) = explicit {
        if !val.is_object() {
            return Err(invalid_err("instance settings must be a JSON object", paths));
        }
        return Ok(val.clone());
    }
    let Some(cfg_path) = config_path.filter(|p| p.exists()) else {
        return Ok(json!({}));
    };
    let raw = std::fs::read_to_string(cfg_path)
        .map_err(|_| ScopedSettingsError::Store(CONFIG_LOAD_ERR_MSG.into()))?;
    let parsed: toml::Value =
        toml::from_str(&raw).map_err(|_| ScopedSettingsError::Store(CONFIG_LOAD_ERR_MSG.into()))?;
    serde_json::to_value(parsed).map_err(|_| ScopedSettingsError::Store(CONFIG_LOAD_ERR_MSG.into()))
}

fn extract_instance_ui_defaults(
    instance: &Value,
    paths: &[Option<&Path>],
) -> Result<UserPrefs, ScopedSettingsError> {
    let mut ui_defaults = Map::new();
    if let Some(obj) = instance.get("ui").and_then(Value::as_object).or_else(|| instance.as_object()) {
        for key in USER_PREF_KEYS {
            if let Some(val) = obj.get(*key) {
                ui_defaults.insert((*key).to_string(), val.clone());
            }
        }
    }
    parse_user_prefs(&Value::Object(ui_defaults)).map_err(|e| invalid_err(&e, paths))
}

fn store_view_layer_value(view: &StoreSettingsView) -> Result<Value, ScopedSettingsError> {
    let mut obj = Map::new();
    for (k, v) in [
        ("display_name", view.display_name.as_ref()),
        ("description", view.description.as_ref()),
        ("accent", view.accent.as_ref()),
        ("icon", view.icon.as_ref()),
    ] {
        if let Some(s) = v {
            obj.insert(k.into(), Value::String(s.clone()));
        }
    }
    if let Some(ref channels) = view.default_channels {
        obj.insert(
            "default_channels".into(),
            serde_json::to_value(channels).map_err(|_| ScopedSettingsError::Store("failed to encode default_channels".into()))?,
        );
    }
    if let Some(ref acls) = view.channel_acls {
        obj.insert(
            "channel_acls".into(),
            serde_json::to_value(acls).map_err(|_| ScopedSettingsError::Store("failed to encode channel_acls".into()))?,
        );
    }
    Ok(Value::Object(obj))
}

/// Authorizes a direct human caller for `instance`-scope settings (`config.toml` / raw settings)
/// against `config_path` and the active/primary `store`.
///
/// This gate fails closed even when `rbac.config.enabled == false`, requiring a configured
/// host roster owner when
/// rejects `RosterAdmin` elevations, non-operator Store `Admin`, `Member`, `Guest`, `agent:*`,
/// bare `human`, and `human:owner`, and requires a configured host `[plugins.rbac]` owner when
/// non-empty, otherwise a live primary Store `Owner` directive. On a `SingleUser` primary Store
/// (including a solo primary with attached shared Stores in `[stores.*]`), the configured solo
/// owner (defaulting to `human:owner`, or bare `human` mapped to that owner) remains allowed.
pub fn require_host_operator(
    config_path: Option<&Path>,
    store: &dyn StoreBackend,
    untrusted: bool,
    caller: &Caller,
) -> Result<(), ScopedSettingsError> {
    let paths = [config_path, store.path()];
    if untrusted {
        return Err(ScopedSettingsError::Forbidden(
            "permission denied: untrusted caller cannot access instance settings".into(),
        ));
    }
    let p = caller.principal.trim();
    if caller.principal.chars().any(char::is_control)
        || (p != "human" && !is_canonical_human(&caller.principal))
    {
        return Err(ScopedSettingsError::Forbidden(
            "permission denied: instance settings require a direct human host operator".into(),
        ));
    }
    let probe = probe_store_tenancy(store, &paths)?;
    require_canonical_human_caller(p, &paths)?;
    let host_rbac = load_host_rbac(config_path)?;
    authorize_host_operator_inner(&host_rbac.config, store, &probe, p, &paths)
}

/// Context-based variant of [`require_host_operator`] that additionally verifies `ctx` is an
/// untainted, self-initiated direct human `Directive` (rejecting delegated or
/// `RosterAdmin`-elevated contexts and `Request`-clamped owners) before re-checking live
/// `store_members` and `host_rbac`.
pub fn require_host_operator_context(
    host_rbac: &RbacConfig,
    store: &dyn StoreBackend,
    ctx: &TrustedContext,
) -> Result<(), ScopedSettingsError> {
    let paths = [None, store.path()];
    let act = ctx.acting_principal().trim();
    let init = ctx.initiating_principal().trim();
    if ctx.is_from_untrusted_source()
        || ctx.provenance() != InstructionProvenance::Directive
        || !is_canonical_human(act)
        || !is_canonical_human(init)
        || !same_human_or_exact_principal(act, init)
        || !is_human_owner_directive(ctx)
    {
        return Err(ScopedSettingsError::Forbidden(
            "permission denied: instance settings require a direct human host-operator directive"
                .into(),
        ));
    }
    let probe = probe_store_tenancy(store, &paths)?;
    authorize_host_operator_inner(host_rbac, store, &probe, act, &paths)
}

// ---------------------------------------------------------------------------
// Authorization helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScopedHumanRole {
    Owner,
    Admin,
    Member,
    Guest,
}

struct StoreMetaProbe {
    meta_display_name: Option<String>,
    meta_owner_only: bool,
    meta_private_owner: Option<String>,
    member_rows: Vec<StoreMember>,
}

struct ScopedHumanAuth {
    principal: String,
    caller: Caller,
    role: ScopedHumanRole,
    tctx: TrustedContext,
    probe: StoreMetaProbe,
}

fn validate_principal_token<'a>(field: &str, raw: &'a str) -> Result<&'a str, String> {
    if raw.chars().any(char::is_control) {
        return Err(format!("{field} must not contain control characters"));
    }
    validate_id(field, raw)
}

fn is_canonical_human(raw: &str) -> bool {
    validate_principal_token("principal", raw)
        .is_ok_and(|p| is_human_principal(p) && !is_non_human_principal(p))
}

fn load_host_rbac(config_path: Option<&Path>) -> Result<Rbac, ScopedSettingsError> {
    // Never propagate raw TOML/IO errors because they can embed host paths or config.toml lines.
    Rbac::from_config_path(config_path)
        .map_err(|_| ScopedSettingsError::Store(CONFIG_LOAD_ERR_MSG.into()))
}

fn probe_store_tenancy(
    store: &dyn StoreBackend,
    paths: &[Option<&Path>],
) -> Result<StoreMetaProbe, ScopedSettingsError> {
    let meta_node = store
        .node_get(STORE_META_NODE_ID)
        .map_err(|e| store_err(&e, paths))?
        .filter(|n| !n.deleted);
    let meta_owner_only = meta_node
        .as_ref()
        .is_some_and(|n| has_owner_only_visibility(&n.tags, Some(&n.body)));
    let meta_private_owner = meta_node.as_ref().and_then(|n| {
        is_private_node(n).then(|| n.owner.trim().to_string())
    });
    let meta_display_name = meta_node.and_then(|n| {
        n.body
            .get("display_name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
            .map(str::to_string)
    });
    let member_rows = load_store_members_checked(store).map_err(|e| store_err(&e, paths))?;
    Ok(StoreMetaProbe {
        meta_display_name,
        meta_owner_only,
        meta_private_owner,
        member_rows,
    })
}

fn require_canonical_human_caller(
    principal: &str,
    paths: &[Option<&Path>],
) -> Result<(), ScopedSettingsError> {
    validate_caller_principal("caller", principal)
        .map_err(|e| forbidden_err(&e.to_string(), paths))?;
    if !is_canonical_human(principal)
        || (principal.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)
            && principal != DEFAULT_HUMAN_PRINCIPAL)
    {
        return Err(ScopedSettingsError::Forbidden(
            "permission denied: explicit canonical 'human:<id>' caller is required".into(),
        ));
    }
    Ok(())
}

fn reject_if_human_revoked(
    store: &dyn StoreBackend,
    member_rows: &[StoreMember],
    principal: &str,
    paths: &[Option<&Path>],
) -> Result<(), ScopedSettingsError> {
    if member_is_suspended_or_revoked(member_rows, principal) {
        return Err(ScopedSettingsError::Forbidden(
            "permission denied: principal is suspended or revoked".into(),
        ));
    }
    let revoked_node = store
        .node_get(principal)
        .map_err(|e| store_err(&e, paths))?
        .filter(|n| !n.deleted)
        .is_some_and(|n| {
            n.has_tag("disabled") || REVOKED_PRINCIPAL_TAGS.iter().any(|t| n.has_tag(t))
        });
    if revoked_node {
        return Err(ScopedSettingsError::Forbidden(
            "permission denied: principal is disabled, suspended, or revoked".into(),
        ));
    }
    Ok(())
}

fn resolve_scoped_human_auth(
    config_path: Option<&Path>,
    store: &dyn StoreBackend,
    untrusted: bool,
    caller: &Caller,
    paths: &[Option<&Path>],
) -> Result<ScopedHumanAuth, ScopedSettingsError> {
    if untrusted {
        return Err(ScopedSettingsError::Forbidden(
            "permission denied: untrusted caller cannot access scoped settings".into(),
        ));
    }
    if !is_canonical_human(&caller.principal) {
        return Err(ScopedSettingsError::Forbidden(
            "permission denied: canonical 'human:<id>' caller is required".into(),
        ));
    }
    let p = caller.principal.trim();
    let probe = probe_store_tenancy(store, paths)?;
    require_canonical_human_caller(p, paths)?;
    let _host_rbac = load_host_rbac(config_path)?;
    reject_if_human_revoked(store, &probe.member_rows, p, paths)?;

    let canon_caller = Caller::raw(p.to_string());
    let (_rbac, tctx) =
        resolve_store_trusted_context(config_path, Some(store), false, &canon_caller).map_err(
            |e| {
                if e.starts_with(PERMISSION_DENIED_PREFIX) {
                    forbidden_err(&e, paths)
                } else if config_path.is_some() && Rbac::from_config_path(config_path).is_err() {
                    ScopedSettingsError::Store(CONFIG_LOAD_ERR_MSG.into())
                } else {
                    store_err(&e, paths)
                }
            },
        )?;
    let role = if is_human_owner_directive(&tctx) {
        ScopedHumanRole::Owner
    } else if is_human_admin_request(&tctx) {
        ScopedHumanRole::Admin
    } else if tctx.provenance() == InstructionProvenance::Request
        && tctx.effective_role() == PrincipalRole::Member
        && same_human_or_exact_principal(tctx.acting_principal(), tctx.initiating_principal())
    {
        ScopedHumanRole::Member
    } else if tctx.is_authenticated_human_guest() {
        ScopedHumanRole::Guest
    } else {
        return Err(ScopedSettingsError::Forbidden(
            "permission denied: caller is not an active authorized member of this store".into(),
        ));
    };

    Ok(ScopedHumanAuth {
        principal: p.to_string(),
        caller: canon_caller,
        role,
        tctx,
        probe,
    })
}

fn authorize_user_prefs(
    config_path: Option<&Path>,
    store: &dyn StoreBackend,
    untrusted: bool,
    caller: &Caller,
    paths: &[Option<&Path>],
) -> Result<(ScopedHumanAuth, String), ScopedSettingsError> {
    if untrusted {
        return Err(ScopedSettingsError::Forbidden(
            "permission denied: untrusted caller cannot access user preferences".into(),
        ));
    }
    let p = caller.principal.trim();
    let node_id = user_prefs_node_id(p)?;
    check_state_namespace(&node_id, p).map_err(|e| map_commit_error(e, paths))?;
    let auth = resolve_scoped_human_auth(config_path, store, false, caller, paths)?;
    Ok((auth, node_id))
}

fn authorize_user_profile(
    config_path: Option<&Path>,
    store: &dyn StoreBackend,
    untrusted: bool,
    caller: &Caller,
    target_principal: Option<&str>,
    paths: &[Option<&Path>],
) -> Result<ScopedHumanAuth, ScopedSettingsError> {
    if untrusted {
        return Err(ScopedSettingsError::Forbidden(
            "permission denied: untrusted caller cannot access user profile".into(),
        ));
    }
    let auth = resolve_scoped_human_auth(config_path, store, false, caller, paths)?;
    if let Some(target) = target_principal {
        let clean = target.trim();
        if !is_canonical_human(clean) || clean != auth.principal {
            return Err(ScopedSettingsError::Forbidden(
                "permission denied: callers may only modify their own user profile".into(),
            ));
        }
    }
    Ok(auth)
}

fn load_user_profile_node(
    store: &dyn StoreBackend,
    principal: &str,
    paths: &[Option<&Path>],
) -> Result<(u64, Vec<String>, UserProfile), ScopedSettingsError> {
    let Some(node) = store
        .node_get(principal)
        .map_err(|e| store_err(&e, paths))?
        .filter(|n| !n.deleted)
    else {
        return Ok((0, Vec::new(), UserProfile::default()));
    };
    let read_opt = |key: &str| -> Option<String> {
        node.body
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let profile = UserProfile {
        display_name: read_opt("display_name"),
        handle: read_opt("handle"),
        title: read_opt("title"),
        bio: read_opt("bio"),
        avatar: read_opt("avatar").filter(|s| is_valid_profile_avatar_path(s)),
    };
    Ok((node.version, node.tags, profile))
}

fn is_valid_profile_avatar_path(raw: &str) -> bool {
    if raw.is_empty() || raw.len() > MAX_PROFILE_AVATAR_BYTES || raw != raw.trim() {
        return false;
    }
    let Some((prefix, digest)) = raw.rsplit_once(PROFILE_BLOB_PATH_MARKER) else {
        return false;
    };
    if digest.len() != PROFILE_BLOB_SHA256_LEN || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    if prefix.is_empty() {
        return true;
    }
    let Some(rest) = prefix.strip_prefix('/') else {
        return false;
    };
    let segs: Vec<&str> = rest.split('/').collect();
    segs.len() >= 2
        && segs[segs.len() - 2] == "stores"
        && segs.iter().all(|seg| {
            !seg.is_empty()
                && *seg != "."
                && *seg != ".."
                && seg
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        })
}

fn normalize_user_profile_patch(patch: &Value) -> Result<Map<String, Value>, String> {
    let Some(map) = patch.as_object() else {
        return Err("user profile patch must be a JSON object".into());
    };
    let mut out = Map::with_capacity(map.len());
    for (key, val) in map {
        if !USER_PROFILE_KEYS.contains(&key.as_str()) {
            return Err(format!("unknown or disallowed user profile field '{key}'"));
        }
        if val.is_null() {
            out.insert(key.clone(), Value::Null);
            continue;
        }
        let Some(raw) = val.as_str() else {
            return Err(format!("{key} must be a string or null"));
        };
        let clean = match key.as_str() {
            "display_name" => {
                validate_bounded_text(key, raw, MAX_PROFILE_DISPLAY_NAME_CHARS, false)?
            }
            "title" => validate_bounded_text(key, raw, MAX_PROFILE_TITLE_CHARS, false)?,
            "bio" => validate_bounded_text(key, raw, MAX_PROFILE_BIO_CHARS, true)?,
            "handle" => {
                let trimmed = raw.trim();
                if trimmed.contains(OWNER_HANDLE_DELIM)
                    || !is_valid_handle_segment(trimmed, MAX_PROFILE_HANDLE_BYTES)
                {
                    return Err(format!(
                        "handle must be 1..={MAX_PROFILE_HANDLE_BYTES} lowercase bytes matching [a-z0-9]([a-z0-9._-]*[a-z0-9])? without '{OWNER_HANDLE_DELIM}'"
                    ));
                }
                trimmed.to_string()
            }
            "avatar" => {
                let trimmed = raw.trim();
                if !is_valid_profile_avatar_path(trimmed) {
                    return Err(
                        "avatar must be a same-origin Store blob path (/api/v1/blobs/<sha256> or [/prefix]/stores/<id>/api/v1/blobs/<sha256>)".into(),
                    );
                }
                trimmed.to_string()
            }
            _ => unreachable!("checked against USER_PROFILE_KEYS"),
        };
        out.insert(key.clone(), Value::String(clean));
    }
    Ok(out)
}

fn check_state_namespace(id: &str, caller: &str) -> Result<(), CommitError> {
    let clean = id.trim();
    if clean.starts_with(impromptu_core::state::STORE_LEASE_PREFIX) {
        if impromptu_core::state::is_store_principal(caller) {
            return Ok(());
        }
        return Err(CommitError::PermissionDenied(format!(
            "caller '{caller}' cannot modify reserved store lease node '{clean}'"
        )));
    }
    let Some(rest) = clean.strip_prefix("state:") else {
        return Ok(());
    };
    if impromptu_core::state::is_store_principal(caller) {
        return Ok(());
    }
    if rest.starts_with("store:") {
        return Err(CommitError::PermissionDenied(format!(
            "caller '{caller}' cannot modify reserved store state node '{clean}'"
        )));
    }
    if let Some((actor, key)) = impromptu_core::state::parse_actor_state_node_id(clean) {
        if !key.is_empty() && caller.trim() == actor {
            return Ok(());
        }
    }
    Err(CommitError::PermissionDenied(format!(
        "caller '{caller}' cannot modify foreign state node '{clean}'"
    )))
}

fn has_configured_host_owners(roster: Option<&StoreRoster>) -> bool {
    roster.is_some_and(|r| r.owners.iter().any(|o| !o.trim().is_empty()))
}

fn authorize_host_operator_inner(
    host_rbac: &RbacConfig,
    store: &dyn StoreBackend,
    probe: &StoreMetaProbe,
    principal: &str,
    paths: &[Option<&Path>],
) -> Result<(), ScopedSettingsError> {
    require_canonical_human_caller(principal, paths)?;
    reject_if_human_revoked(store, &probe.member_rows, principal, paths)?;
    if has_configured_host_owners(host_rbac.roster.as_ref()) {
        let allowed = host_rbac
            .roster
            .as_ref()
            .is_some_and(|t| tenancy_has_human_owner(t, principal));
        return if allowed {
            Ok(())
        } else {
            Err(ScopedSettingsError::Forbidden(
                "permission denied: caller is not a configured host operator".into(),
            ))
        };
    }
    let is_store_owner =
        is_store_owner_caller(store, principal).map_err(|e| store_err(&e, paths))?;
    if is_store_owner {
        Ok(())
    } else {
        Err(ScopedSettingsError::Forbidden(
            "permission denied: instance settings require a primary store Owner directive"
                .into(),
        ))
    }
}

// ---------------------------------------------------------------------------
// Store persistence & projection helpers
// ---------------------------------------------------------------------------

fn load_user_prefs_node(
    store: &dyn StoreBackend,
    node_id: &str,
    principal: &str,
    paths: &[Option<&Path>],
) -> Result<(u64, UserPrefs), ScopedSettingsError> {
    let Some(node) = store
        .node_get(node_id)
        .map_err(|e| store_err(&e, paths))?
        .filter(|n| !n.deleted)
    else {
        return Ok((0, UserPrefs::default()));
    };
    if node.owner.trim() != principal {
        return Err(ScopedSettingsError::Forbidden(
            "permission denied: user preferences node is not owned by caller".into(),
        ));
    }
    let prefs = parse_user_prefs(&node.body)
        .map_err(|_| ScopedSettingsError::Store("stored user preferences are malformed".into()))?;
    Ok((node.version, prefs))
}

fn is_private_node(node: &impromptu_core::state::Node) -> bool {
    node_visibility_markers(&node.tags, &node.body)
        .iter()
        .any(|m| m == "private" || m == "self")
}

fn load_store_settings_node(
    store: &dyn StoreBackend,
    auth: &ScopedHumanAuth,
    paths: &[Option<&Path>],
) -> Result<(u64, StoreSettingsDoc), ScopedSettingsError> {
    let Some(node) = store
        .node_get(STORE_SETTINGS_NODE_ID)
        .map_err(|e| store_err(&e, paths))?
        .filter(|n| !n.deleted)
    else {
        return Ok((0, StoreSettingsDoc::default()));
    };
    if (has_owner_only_visibility(&node.tags, Some(&node.body))
        && auth.role != ScopedHumanRole::Owner)
        || (is_private_node(&node) && node.owner.trim() != auth.principal)
    {
        return Err(ScopedSettingsError::Forbidden(
            "permission denied: caller cannot access restricted store settings node".into(),
        ));
    }
    let doc = parse_store_settings_doc(&node.body)
        .map_err(|_| ScopedSettingsError::Store("stored store settings are malformed".into()))?;
    Ok((node.version, doc))
}

fn build_store_settings_view(
    store: &dyn StoreBackend,
    auth: &ScopedHumanAuth,
    version: u64,
    doc: StoreSettingsDoc,
    paths: &[Option<&Path>],
) -> Result<StoreSettingsView, ScopedSettingsError> {
    let can_read_meta_fallback = (!auth.probe.meta_owner_only
        || auth.role == ScopedHumanRole::Owner)
        && auth
            .probe
            .meta_private_owner
            .as_deref()
            .is_none_or(|owner| owner == auth.principal);
    let display_name = doc.display_name.or_else(|| {
        can_read_meta_fallback
            .then(|| auth.probe.meta_display_name.clone())
            .flatten()
    });
    match auth.role {
        ScopedHumanRole::Owner | ScopedHumanRole::Admin => {
            let channel_acls = try_list_channel_acls(store).map_err(|e| store_err(&e, paths))?;
            let member_count = (!auth.probe.member_rows.is_empty()).then(|| {
                auth.probe
                    .member_rows
                    .iter()
                    .filter(|m| m.parsed_status() == Ok(StoreMemberStatus::Active))
                    .count()
            });
            Ok(StoreSettingsView {
                scope: SettingScope::Store,
                access: StoreSettingsAccess::Full,
                writable: true,
                version: Some(version),
                display_name,
                description: doc.description,
                accent: doc.accent,
                icon: doc.icon,
                default_channels: Some(doc.default_channels),
                channel_acls: Some(channel_acls),
                member_count,
                updated_by: doc.updated_by,
                updated_at_ms: doc.updated_at_ms,
            })
        }
        ScopedHumanRole::Member => Ok(StoreSettingsView {
            scope: SettingScope::Store,
            access: StoreSettingsAccess::Summary,
            writable: false,
            version: Some(version),
            display_name,
            description: doc.description,
            accent: doc.accent,
            icon: doc.icon,
            default_channels: Some(doc.default_channels),
            channel_acls: None,
            member_count: None,
            updated_by: None,
            updated_at_ms: None,
        }),
        ScopedHumanRole::Guest => Ok(StoreSettingsView {
            scope: SettingScope::Store,
            access: StoreSettingsAccess::Guest,
            writable: false,
            version: None,
            display_name,
            description: None,
            accent: doc.accent,
            icon: doc.icon,
            default_channels: None,
            channel_acls: None,
            member_count: None,
            updated_by: None,
            updated_at_ms: None,
        }),
    }
}

fn check_expected_version(
    node_id: &str,
    expected_version: Option<u64>,
    cur_ver: u64,
    paths: &[Option<&Path>],
) -> Result<(), ScopedSettingsError> {
    if let Some(exp) = expected_version {
        if exp != cur_ver {
            return Err(conflict_err(
                &cas_conflict("node", node_id, exp, cur_ver),
                paths,
            ));
        }
    }
    Ok(())
}

fn committed_node_version(
    store: &dyn StoreBackend,
    nodes: &[impromptu_core::state::Node],
    node_id: &str,
    paths: &[Option<&Path>],
) -> Result<u64, ScopedSettingsError> {
    if let Some(n) = nodes.iter().find(|n| n.id == node_id) {
        return Ok(n.version);
    }
    store
        .node_get(node_id)
        .map_err(|e| store_err(&e, paths))?
        .filter(|n| !n.deleted)
        .map(|n| n.version)
        .ok_or_else(|| ScopedSettingsError::Store("committed settings node is missing".into()))
}

// ---------------------------------------------------------------------------
// Validation & parsing helpers
// ---------------------------------------------------------------------------

struct BoundedCounter {
    written: usize,
    limit: usize,
}

impl Write for BoundedCounter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.written = self.written.saturating_add(buf.len());
        if self.written > self.limit {
            return Err(io::Error::other("payload size limit exceeded"));
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn check_json_size(val: &Value, limit: usize, label: &str) -> Result<(), String> {
    let mut counter = BoundedCounter { written: 0, limit };
    if serde_json::to_writer(&mut counter, val).is_err() {
        return Err(format!("{label} exceeds maximum size ({limit} bytes)"));
    }
    Ok(())
}

fn short_key(raw: &str) -> String {
    let scrubbed = redact_error_message(raw, &[]);
    truncate_utf8_bytes(scrubbed.as_bytes(), MAX_ERROR_KEY_BYTES)
}

fn unexpected_key_msg(key: &str, target: SettingScope) -> String {
    let label = short_key(key);
    match classify_setting_scope(key) {
        Some(other) if other != target => format!(
            "setting '{label}' belongs to '{}' scope, not '{}' scope",
            other.as_str(),
            target.as_str()
        ),
        _ => format!("unknown or unsupported {} setting key '{label}'", target.as_str()),
    }
}

fn validate_allowed_object_keys<'a>(
    field: &str,
    val: &'a Value,
    allowed: &[&str],
) -> Result<Option<&'a Map<String, Value>>, String> {
    if val.is_null() {
        return Ok(None);
    }
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{field} must be a JSON object or null"))?;
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(format!("unknown key '{field}.{}'", short_key(key)));
        }
    }
    Ok(Some(obj))
}

fn validate_user_prefs_patch_shape(patch: &Value) -> Result<&Map<String, Value>, String> {
    let map = patch
        .as_object()
        .ok_or_else(|| "user preferences patch must be a JSON object".to_string())?;
    for (key, val) in map {
        if !USER_PREF_KEYS.contains(&key.as_str()) {
            return Err(unexpected_key_msg(key, SettingScope::User));
        }
        match key.as_str() {
            "shortcuts" => {
                if let Some(sc) = validate_allowed_object_keys("shortcuts", val, SHORTCUT_PREF_KEYS)?
                {
                    validate_shortcuts_patch_maps(sc)?;
                }
            }
            "nav_rail" => {
                validate_allowed_object_keys("nav_rail", val, NAV_RAIL_PREF_KEYS)?;
            }
            "notifications" => {
                validate_allowed_object_keys("notifications", val, NOTIFICATION_PREF_KEYS)?;
            }
            _ => {}
        }
    }
    Ok(map)
}

fn validate_shortcuts_patch_maps(sc: &Map<String, Value>) -> Result<(), String> {
    if let Some(bindings) = sc.get("bindings").filter(|v| !v.is_null()) {
        let obj = bindings
            .as_object()
            .ok_or_else(|| "shortcuts.bindings must be a JSON object or null".to_string())?;
        for (cmd, val) in obj {
            if !is_valid_command_id(cmd) {
                return Err(format!(
                    "shortcuts.bindings contains invalid command id '{}'",
                    short_key(cmd)
                ));
            }
            if !val.is_null() && !val.is_string() {
                return Err(format!(
                    "shortcuts.bindings.'{}' must be a chord string or null",
                    short_key(cmd)
                ));
            }
        }
    }
    if let Some(plugins) = sc.get("plugins").filter(|v| !v.is_null()) {
        let obj = plugins
            .as_object()
            .ok_or_else(|| "shortcuts.plugins must be a JSON object or null".to_string())?;
        for (plugin, cmds_val) in obj {
            if !is_valid_plugin_ident(plugin) {
                return Err(format!(
                    "shortcuts.plugins contains invalid plugin id '{}'",
                    short_key(plugin)
                ));
            }
            if cmds_val.is_null() {
                continue;
            }
            let cmds = cmds_val.as_object().ok_or_else(|| {
                format!(
                    "shortcuts.plugins.{} must be a JSON object or null",
                    short_key(plugin)
                )
            })?;
            for (cmd, override_val) in cmds {
                validate_owned_command_id(plugin, cmd).map_err(|(_, msg)| msg)?;
                if override_val.is_object() {
                    validate_allowed_object_keys(
                        "shortcuts.plugins override",
                        override_val,
                        STRUCTURED_SHORTCUT_KEYS,
                    )?;
                }
            }
        }
    }
    Ok(())
}

fn parse_user_prefs(val: &Value) -> Result<UserPrefs, String> {
    if !val.is_object() {
        return Err("user preferences must be a JSON object".into());
    }
    let mut prefs: UserPrefs =
        serde_json::from_value(val.clone()).map_err(|e| format!("invalid user preferences: {e}"))?;
    prefs.normalize_and_validate()?;
    Ok(prefs)
}

fn parse_store_settings_doc(val: &Value) -> Result<StoreSettingsDoc, String> {
    if !val.is_object() {
        return Err("store settings must be a JSON object".into());
    }
    let mut doc: StoreSettingsDoc =
        serde_json::from_value(val.clone()).map_err(|e| format!("invalid store settings: {e}"))?;
    doc.normalize_and_validate()?;
    Ok(doc)
}

fn parse_store_settings_patch(
    patch: &Value,
    role: ScopedHumanRole,
    paths: &[Option<&Path>],
) -> Result<(Map<String, Value>, Vec<ChannelAcl>), ScopedSettingsError> {
    let map = patch
        .as_object()
        .ok_or_else(|| ScopedSettingsError::Invalid("store settings patch must be a JSON object".into()))?;
    // Check owner-only keys first so an Admin always receives Forbidden regardless of key order.
    for key in map.keys() {
        if STORE_OWNER_ONLY_KEYS.contains(&key.as_str()) || key.starts_with("tenancy.") {
            let label = short_key(key);
            return if role == ScopedHumanRole::Owner {
                Err(invalid_err(
                    &format!("store setting '{label}' cannot be modified through store settings"),
                    paths,
                ))
            } else {
                Err(forbidden_err(
                    &format!("permission denied: store setting '{label}' is owner-only"),
                    paths,
                ))
            };
        }
    }
    let mut doc_patch = Map::new();
    let mut pending_acls = Vec::new();
    for (key, val) in map {
        if STORE_DOC_KEYS.contains(&key.as_str()) {
            doc_patch.insert(key.clone(), val.clone());
        } else if key == "channel_acls" {
            pending_acls = parse_channel_acls_patch(val).map_err(|e| invalid_err(&e, paths))?;
        } else {
            return Err(invalid_err(
                &unexpected_key_msg(key, SettingScope::Store),
                paths,
            ));
        }
    }
    Ok((doc_patch, pending_acls))
}

fn parse_channel_acls_patch(val: &Value) -> Result<Vec<ChannelAcl>, String> {
    let arr = val
        .as_array()
        .ok_or_else(|| "channel_acls must be an array of ACL objects".to_string())?;
    if arr.len() > MAX_CHANNEL_ACLS_PER_PATCH {
        return Err(format!(
            "channel_acls exceeds {MAX_CHANNEL_ACLS_PER_PATCH} entries per patch"
        ));
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let input: ChannelAclInput = serde_json::from_value(item.clone())
            .map_err(|e| format!("invalid channel_acls[{idx}]: {e}"))?;
        let acl = input
            .into_channel_acl()
            .map_err(|e| format!("invalid channel_acls[{idx}]: {e}"))?;
        if !seen.insert(acl.channel.clone()) {
            return Err(format!(
                "channel_acls contains duplicate channel '{}'",
                acl.channel
            ));
        }
        out.push(acl);
    }
    Ok(out)
}

fn validate_enum_value(field: &str, raw: &str, allowed: &[&str]) -> Result<String, String> {
    let clean = raw.trim();
    if allowed.contains(&clean) {
        Ok(clean.to_string())
    } else {
        Err(format!("{field} must be one of {}", allowed.join(", ")))
    }
}

fn validate_slug_token(field: &str, raw: &str, max_bytes: usize) -> Result<String, String> {
    let clean = raw.trim();
    let bytes = clean.as_bytes();
    let valid = !bytes.is_empty()
        && bytes.len() <= max_bytes
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
        && !clean.contains("..");
    if !valid {
        return Err(format!(
            "{field} must be a 1..={max_bytes} byte lowercase token ([a-z0-9][a-z0-9._-]*)"
        ));
    }
    Ok(clean.to_string())
}

fn validate_page_id(field: &str, raw: &str) -> Result<String, String> {
    let clean = raw.trim();
    let bytes = clean.as_bytes();
    let valid = !bytes.is_empty()
        && bytes.len() <= MAX_PAGE_ID_BYTES
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'));
    if !valid {
        return Err(format!(
            "{field} must be a 1..={MAX_PAGE_ID_BYTES} byte page id ([a-z][a-z0-9_-]*)"
        ));
    }
    Ok(clean.to_string())
}

fn validate_bounded_text(
    field: &str,
    raw: &str,
    max_chars: usize,
    allow_newline: bool,
) -> Result<String, String> {
    if raw.chars().any(|c| c.is_control() && !(allow_newline && c == '\n')) {
        return Err(format!("{field} must not contain control characters"));
    }
    let clean = raw.trim();
    if clean.is_empty() {
        return Err(format!("{field} must not be empty"));
    }
    if clean.chars().count() > max_chars {
        return Err(format!("{field} exceeds {max_chars} characters"));
    }
    Ok(clean.to_string())
}

fn validate_accent(raw: &str) -> Result<String, String> {
    let clean = raw.trim();
    if let Some(hex) = clean.strip_prefix('#') {
        if matches!(hex.len(), 3 | 6) && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(format!("#{}", hex.to_ascii_lowercase()));
        }
        return Err("accent hex color must match #RGB or #RRGGBB".into());
    }
    validate_slug_token("accent", clean, MAX_TOKEN_BYTES)
}

fn normalize_channel_name(field: &str, raw: &str) -> Result<String, String> {
    let clean = raw.trim();
    if clean.is_empty() || clean.len() > MAX_CHANNEL_NAME_BYTES {
        return Err(format!(
            "{field} must be 1..={MAX_CHANNEL_NAME_BYTES} bytes"
        ));
    }
    if clean.chars().any(|c| c.is_whitespace() || c.is_control())
        || clean.contains("..")
        || clean.contains("//")
        || clean.starts_with(':')
        || clean.starts_with('/')
        || clean.ends_with('/')
    {
        return Err(format!("{field} contains invalid characters or whitespace"));
    }
    let lc = clean.to_ascii_lowercase();
    let expected_tag = format!("channel:{lc}");
    let norm = normalize_tag(&expected_tag).map_err(|_| format!("{field} is not a valid channel name"))?;
    if norm != expected_tag {
        return Err(format!("{field} is not a valid canonical channel name"));
    }
    Ok(lc)
}

fn normalize_channel_list(field: &str, raw: &[String], max_len: usize) -> Result<Vec<String>, String> {
    if raw.len() > max_len {
        return Err(format!("{field} exceeds {max_len} entries"));
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(raw.len());
    for item in raw {
        let ch = normalize_channel_name(field, item)?;
        if seen.insert(ch.clone()) {
            out.push(ch);
        }
    }
    Ok(out)
}

fn normalize_role_list(field: &str, raw: &[PrincipalRole]) -> Result<Vec<PrincipalRole>, String> {
    if raw.len() > MAX_ACL_ROLES {
        return Err(format!("{field} exceeds {max_len} entries", max_len = MAX_ACL_ROLES));
    }
    let mut out = Vec::with_capacity(raw.len());
    for role in raw {
        if !out.contains(role) {
            out.push(*role);
        }
    }
    Ok(out)
}

fn normalize_acl_principals(
    field: &str,
    raw: &[String],
    allow_wildcard: bool,
) -> Result<Vec<String>, String> {
    if raw.len() > MAX_ACL_PRINCIPALS {
        return Err(format!("{field} exceeds {MAX_ACL_PRINCIPALS} entries"));
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(raw.len());
    for item in raw {
        let Ok(clean) = validate_principal_token(field, item) else {
            return Err(format!("{field} contains an invalid principal entry"));
        };
        if clean.contains('*') && !(allow_wildcard && clean == "*") {
            return Err(format!("{field} contains an invalid principal entry"));
        }
        if seen.insert(clean.to_string()) {
            out.push(clean.to_string());
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Error mapping & redaction
// ---------------------------------------------------------------------------

fn invalid_err(msg: &str, paths: &[Option<&Path>]) -> ScopedSettingsError {
    ScopedSettingsError::Invalid(redact_error_message(msg, paths))
}

fn forbidden_err(msg: &str, paths: &[Option<&Path>]) -> ScopedSettingsError {
    ScopedSettingsError::Forbidden(redact_error_message(msg, paths))
}

fn conflict_err(msg: &str, paths: &[Option<&Path>]) -> ScopedSettingsError {
    ScopedSettingsError::Conflict(redact_error_message(msg, paths))
}

fn store_err(msg: &str, paths: &[Option<&Path>]) -> ScopedSettingsError {
    ScopedSettingsError::Store(redact_error_message(msg, paths))
}

fn map_commit_error(err: CommitError, paths: &[Option<&Path>]) -> ScopedSettingsError {
    match err {
        CommitError::PreconditionFailed(m) | CommitError::IdempotencyConflict(m) => {
            conflict_err(&m, paths)
        }
        CommitError::PermissionDenied(m) => forbidden_err(&m, paths),
        CommitError::Vetoed { reason, .. } => {
            if reason.contains(PERMISSION_DENIED_PREFIX) {
                forbidden_err(&reason, paths)
            } else {
                store_err(&reason, paths)
            }
        }
        CommitError::Validation(m) => invalid_err(&m, paths),
        CommitError::Backend(m) => store_err(&m, paths),
        CommitError::DepthExceeded { .. } => store_err(&err.to_string(), paths),
    }
}

fn map_acl_upsert_error(err: &str, paths: &[Option<&Path>]) -> ScopedSettingsError {
    if err.contains(PERMISSION_DENIED_PREFIX) {
        forbidden_err(err, paths)
    } else if err.starts_with("CAS conflict on ") {
        conflict_err(err, paths)
    } else if err.contains("requires a non-empty channel name") {
        invalid_err(err, paths)
    } else {
        store_err(err, paths)
    }
}

fn redact_error_message(raw: &str, known_paths: &[Option<&Path>]) -> String {
    let mut exact_paths: Vec<String> = known_paths
        .iter()
        .filter_map(|p| *p)
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty() && s != "/" && s != ".")
        .flat_map(|p| {
            let redacted = redact_secrets(&p);
            if redacted != p
                && !redacted.is_empty()
                && redacted != REDACTED
                && redacted != REDACTED_PEM
            {
                vec![p, redacted]
            } else {
                vec![p]
            }
        })
        .collect();
    exact_paths.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    exact_paths.dedup();

    // Redact secrets first so registered literals containing `:/` or `/` are replaced whole before
    // path or URI scrubbing can split them (also matching secret-redacted forms of known paths).
    let mut cur = redact_secrets(raw);
    for p in exact_paths {
        if cur.contains(&p) {
            cur = cur.replace(&p, REDACTED_PATH);
        }
    }
    // Strip userinfo, queries, and local URI/host paths before redact_uri_passwords_in_text so
    // `<redacted>` angle brackets cannot prematurely terminate URI authority or query scanning.
    let cur = scrub_url_userinfo(&cur);
    let cur = scrub_uris_and_host_paths(&cur);
    let cur = redact_uri_passwords_in_text(&cur);
    let cur = redact_secrets(&cur);
    truncate_utf8_bytes(cur.as_bytes(), MAX_ERROR_MESSAGE_BYTES)
}

fn is_token_boundary(prev: Option<u8>) -> bool {
    prev.is_none_or(|b| {
        b.is_ascii_whitespace()
            || matches!(
                b,
                b'"' | b'\''
                    | b'`'
                    | b'('
                    | b'['
                    | b']'
                    | b'{'
                    | b'<'
                    | b'='
                    | b':'
                    | b','
                    | b';'
            )
    })
}

fn is_path_end(b: u8) -> bool {
    b.is_ascii_whitespace()
        || matches!(
            b,
            b'"' | b'\'' | b'`' | b'(' | b')' | b'[' | b']' | b'{' | b'}' | b'<' | b'>' | b',' | b';' | b':'
        )
}

fn is_path_lead_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')
}

fn redaction_marker_len(rem: &[u8]) -> Option<usize> {
    [REDACTED_PEM, REDACTED_PATH, REDACTED]
        .into_iter()
        .find(|m| rem.starts_with(m.as_bytes()))
        .map(str::len)
}

fn is_path_segment_start(rem: &[u8]) -> bool {
    rem.first().is_some_and(|&b| is_path_lead_char(b)) || redaction_marker_len(rem).is_some()
}

fn is_uri_scheme_tail_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.' | b'_')
}

fn is_preceded_by_scheme_colon(bytes: &[u8], i: usize) -> bool {
    if i < 2 || bytes[i - 1] != b':' {
        return false;
    }
    let mut s = i - 1;
    while s > 0 && is_uri_scheme_tail_byte(bytes[s - 1]) {
        s -= 1;
    }
    s < i - 1 && bytes[s].is_ascii_alphabetic()
}

fn trim_trailing_quote_escape(bytes: &[u8], start: usize, end: usize) -> usize {
    if !bytes.get(end).is_some_and(|b| matches!(b, b'"' | b'\'')) {
        return end;
    }
    let mut slashes = 0usize;
    while end - slashes > start && bytes[end - 1 - slashes] == b'\\' {
        slashes += 1;
    }
    if slashes % 2 == 1 {
        end - 1
    } else {
        end
    }
}

fn match_uri_scheme_end(bytes: &[u8], start: usize) -> Option<usize> {
    if !bytes.get(start).is_some_and(u8::is_ascii_alphabetic) {
        return None;
    }
    let mut i = start + 1;
    while i < bytes.len() && is_uri_scheme_tail_byte(bytes[i]) {
        i += 1;
    }
    bytes[i..].starts_with(b"://").then_some(i)
}

fn scrub_uri_at(src: &str, start: usize, scheme_end: usize, out: &mut String) -> usize {
    let bytes = src.as_bytes();
    let scheme = &src[start..scheme_end];
    let scheme_lc = scheme.to_ascii_lowercase();
    let allow_backslash = matches!(scheme_lc.as_str(), "file" | "sqlite");
    let rest_start = scheme_end + 3;
    let mut end = rest_start;
    let mut bracket_depth = 0usize;
    while end < bytes.len() {
        let b = bytes[end];
        if b == b'[' {
            bracket_depth += 1;
            end += 1;
            continue;
        }
        if b == b']' && bracket_depth > 0 {
            bracket_depth -= 1;
            end += 1;
            continue;
        }
        if b.is_ascii_whitespace()
            || (b == b'\\' && !allow_backslash)
            || matches!(
                b,
                b'"' | b'\'' | b'`' | b'(' | b')' | b']' | b'{' | b'}' | b'<' | b'>' | b',' | b';'
            )
        {
            break;
        }
        end += 1;
    }
    if allow_backslash {
        end = trim_trailing_quote_escape(bytes, rest_start, end);
    }
    let rest = &src[rest_start..end];
    out.push_str(scheme);
    out.push_str("://");
    if matches!(scheme_lc.as_str(), "file" | "sqlite" | "unix") || rest.starts_with('/') {
        out.push_str(REDACTED_PATH);
    } else {
        let (before_q, has_q) = match rest.find(['?', '#']) {
            Some(q_idx) => (&rest[..q_idx], true),
            None => (rest, false),
        };
        let (auth, path) = match before_q.find('/') {
            Some(p_idx) => (&before_q[..p_idx], &before_q[p_idx..]),
            None => (before_q, ""),
        };
        let host = auth.rsplit_once('@').map_or(auth, |(_, h)| h);
        out.push_str(host);
        out.push_str(path);
        if has_q {
            out.push_str(REDACTED_QUERY);
        }
    }
    end
}

fn host_path_prefix_len(bytes: &[u8], i: usize) -> Option<usize> {
    let rem = &bytes[i..];
    if rem.starts_with(b"/") && is_path_segment_start(&rem[1..]) {
        return Some(1);
    }
    if rem.starts_with(b"//")
        && !is_preceded_by_scheme_colon(bytes, i)
        && is_path_segment_start(&rem[2..])
    {
        return Some(2);
    }
    if rem.starts_with(b"~/") && is_path_segment_start(&rem[2..]) {
        return Some(2);
    }
    if rem.starts_with(b"../") && is_path_segment_start(&rem[3..]) {
        return Some(3);
    }
    if rem.starts_with(b"..\\")
        && (is_path_segment_start(&rem[3..])
            || (rem.get(3) == Some(&b'\\') && is_path_segment_start(&rem[4..])))
    {
        return Some(3);
    }
    if rem.len() >= 3
        && rem[0].is_ascii_alphabetic()
        && rem[1] == b':'
        && matches!(rem[2], b'\\' | b'/')
        && !rem[1..].starts_with(b"://")
    {
        return Some(3);
    }
    if rem.starts_with(b"\\\\") && is_path_segment_start(&rem[2..]) {
        return Some(2);
    }
    None
}

fn scrub_uris_and_host_paths(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let prev = i.checked_sub(1).map(|idx| bytes[idx]);
        if is_token_boundary(prev) {
            if let Some(scheme_end) = match_uri_scheme_end(bytes, i) {
                i = scrub_uri_at(src, i, scheme_end, &mut out);
                continue;
            }
            if let Some(pfx_len) = host_path_prefix_len(bytes, i) {
                let mut end = i + pfx_len;
                while end < bytes.len() {
                    if let Some(marker_len) = redaction_marker_len(&bytes[end..]) {
                        end += marker_len;
                        continue;
                    }
                    if is_path_end(bytes[end]) {
                        break;
                    }
                    end += 1;
                }
                end = trim_trailing_quote_escape(bytes, i, end);
                out.push_str(REDACTED_PATH);
                i = end;
                continue;
            }
        }
        let ch = src[i..].chars().next().expect("valid utf8 boundary");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

#[cfg(test)]
mod m23_scope_tests {
    use super::*;
    use crate::rbac::{ensure_store_members_table, upsert_store_member, StoreMemberRole};
    use impromptu_store::{in_memory_store, Store};
    use tempfile::TempDir;

    fn seed_store() -> (TempDir, std::path::PathBuf, Store, String) {
        let tmp = TempDir::new().unwrap();
        let cfg_path = tmp.path().join("config.toml");
        let cfg_seed = "[ui]\ntheme = \"default\"\ndensity = \"compact\"\nbind = \"127.0.0.1\"\nport = 7700\nauth_token = \"host-secret-tok\"\n\n[plugins.rbac]\nenabled = true\n[plugins.rbac.roster]\nowners = [\"human:alice\"]\n";
        std::fs::write(&cfg_path, cfg_seed).unwrap();
        let store = in_memory_store();
        store.seed_owner("human:alice").unwrap();
        ensure_store_members_table(&store).unwrap();
        let now = store.now_ms();
        let boot = StoreRoster::new(["human:alice"], BTreeMap::new());
        let alice_ctx = TrustedContext::for_turn("human:alice", "human:alice", None, false, boot);
        for (p, role) in [
            ("human:alice", StoreMemberRole::Owner),
            ("human:carol", StoreMemberRole::Admin),
            ("human:bob", StoreMemberRole::Member),
            ("human:dave", StoreMemberRole::Guest),
        ] {
            upsert_store_member(&store, &alice_ctx, StoreMember::new(p, role, StoreMemberStatus::Active, now), None, now).unwrap();
        }
        let store = store;
        store.install_hook_plugin(&Rbac::default()).unwrap();
        (tmp, cfg_path, store, cfg_seed.to_string())
    }

    #[test]
    fn m23_member_isolation_cas_and_effective_settings() {
        let (_tmp, cfg_path, store, cfg_seed) = seed_store();
        let alice = Caller::human("alice").unwrap();
        let carol = Caller::human("carol").unwrap();
        let bob = Caller::human("bob").unwrap();

        let alice_p = patch_user_prefs(Some(&cfg_path), &store, false, &alice, &json!({ "theme": "warm-paper" }), Some(0)).unwrap();
        let bob_p = patch_user_prefs(Some(&cfg_path), &store, false, &bob, &json!({ "theme": "terminal", "shortcuts": { "preset": "vim" } }), Some(0)).unwrap();
        assert_eq!(bob_p.node_id, "state:human:bob:ui.prefs");
        assert_eq!(read_user_prefs(Some(&cfg_path), &store, false, &alice).unwrap(), alice_p);
        assert_eq!(std::fs::read_to_string(&cfg_path).unwrap(), cfg_seed);

        // (b) Member Bob denied cross-user write, Store settings write, state:store.settings, and Instance gate.
        assert!(store.protected_writes().check_state_namespace("state:human:alice:ui.prefs", "human:bob").is_err());
        assert!(store.commit_as(&bob, &[], &[CommitOp::PutNode {
            id: Some("state:human:alice:ui.prefs".into()), tags: vec!["state".into(), "visibility:self".into()],
            owner: "human:bob".into(), body: json!({ "theme": "dark" }),
        }]).is_err());
        assert!(matches!(patch_store_settings(Some(&cfg_path), &store, false, &bob, &json!({ "display_name": "X" }), None), Err(ScopedSettingsError::Forbidden(_))));
        assert!(store.commit_as(&bob, &[], &[CommitOp::PutNode {
            id: Some("state:store.settings".into()), tags: vec!["state".into()], owner: "human:bob".into(), body: json!({ "display_name": "X" }),
        }]).is_err());
        assert!(matches!(require_host_operator(Some(&cfg_path), &store, false, &bob), Err(ScopedSettingsError::Forbidden(_))));

        // (c) Admin Carol updates Store settings (`display_name`, `channel_acls`) with CAS conflict detection.
        let s1 = patch_store_settings(Some(&cfg_path), &store, false, &carol, &json!({
            "display_name": "Core Space",
            "channel_acls": [{ "channel": "eng", "read_roles": ["member", "admin", "owner"], "write_roles": ["member", "admin", "owner"] }]
        }), Some(0)).unwrap();
        assert_eq!(s1.version, Some(1));
        assert!(matches!(patch_store_settings(Some(&cfg_path), &store, false, &carol, &json!({ "icon": "lock" }), Some(0)), Err(ScopedSettingsError::Conflict(_))));

        // (d) resolve_effective_settings merges Instance -> Store -> User, hiding Instance keys from non-operators.
        let bob_eff = resolve_effective_settings(Some(&cfg_path), &store, false, &bob, None).unwrap();
        assert!(!bob_eff.is_host_operator);
        assert!(bob_eff.instance.is_none());
        assert_eq!(bob_eff.user.prefs.theme.as_deref(), Some("terminal"));
        assert_eq!(bob_eff.user.prefs.density.as_deref(), Some("compact"));
        assert_eq!(bob_eff.store.display_name.as_deref(), Some("Core Space"));
        assert!(bob_eff.effective["ui"].get("port").is_none());
        assert!(bob_eff.effective["ui"].get("auth_token").is_none());

        let alice_eff = resolve_effective_settings(Some(&cfg_path), &store, false, &alice, None).unwrap();
        assert!(alice_eff.is_host_operator);
        let inst = alice_eff.instance.as_ref().unwrap();
        assert_eq!(inst["ui"]["auth_token"], json!(REDACTED));
        assert_eq!(alice_eff.effective["ui"]["port"], json!(7700));
        assert_eq!(alice_eff.effective["ui"]["theme"], json!("warm-paper"));

        // Pure merge forbids User or Store from overriding Instance-only security/host keys.
        let inst_obj = json!({ "ui": { "theme": "default", "port": 7700, "auth_token": "secret" }, "plugins": { "rbac": { "enabled": true } } });
        for bad_user in [json!({ "ui.port": 9000 }), json!({ "ui": { "port": 9000 } }), json!({ "auth_token": "x" }), json!({ "plugins": {} }), json!({ "display_name": "H" })] {
            assert!(matches!(merge_scoped_settings_layers(&inst_obj, &json!({}), &bad_user), Err(ScopedSettingsError::Forbidden(_))));
        }
        for bad_store in [json!({ "ui.port": 9000 }), json!({ "ui": { "bind": "0.0.0.0" } }), json!({ "auth_token": "x" }), json!({ "secrets": {} })] {
            assert!(matches!(merge_scoped_settings_layers(&inst_obj, &bad_store, &json!({})), Err(ScopedSettingsError::Forbidden(_))));
        }
    }

    #[test]
    fn nav_rail_prefs_validate_order_and_unpinned() {
        let (_tmp, cfg_path, store, _cfg_seed) = seed_store();
        let alice = Caller::human("alice").unwrap();

        let p1 = patch_user_prefs(
            Some(&cfg_path),
            &store,
            false,
            &alice,
            &json!({ "nav_rail": { "order": ["chat", "tasks", "settings"], "unpinned": ["brief"] } }),
            Some(0),
        )
        .unwrap();
        let nav = p1.prefs.nav_rail.as_ref().expect("nav_rail persisted");
        assert_eq!(nav.order.as_deref(), Some(&["chat".into(), "tasks".into(), "settings".into()][..]));
        assert_eq!(nav.unpinned.as_deref(), Some(&["brief".into()][..]));

        for bad in [
            json!({ "nav_rail": { "unpinned": ["brief", "brief"] } }),
            json!({ "nav_rail": { "unpinned": ["BAD/ID"] } }),
            json!({ "nav_rail": { "order": ["chat", "brief"], "unpinned": ["brief"] } }),
            json!({ "nav_rail": { "extra": true } }),
        ] {
            assert!(
                matches!(
                    patch_user_prefs(Some(&cfg_path), &store, false, &alice, &bad, Some(p1.version)),
                    Err(ScopedSettingsError::Invalid(_))
                ),
                "expected invalid for {bad}"
            );
        }

        let p2 = patch_user_prefs(
            Some(&cfg_path),
            &store,
            false,
            &alice,
            &json!({ "nav_rail": { "order": null, "unpinned": null } }),
            Some(p1.version),
        )
        .unwrap();
        assert!(p2.prefs.nav_rail.is_none());
    }

    #[test]
    fn user_profile_solo_and_shared_self_only_rbac_and_validation() {
        let sha = "a".repeat(64);
        let avatar_direct = format!("/api/v1/blobs/{sha}");
        let avatar_proxied = format!("/stores/default/api/v1/blobs/{sha}");

        // (a) Solo S=1 `human:owner` creates, reads, updates, and clears own profile without
        //     altering `store_members`.
        let solo = in_memory_store();
        solo.seed_owner("human:owner").unwrap();
        let owner = Caller::human("owner").unwrap();
        let empty = read_user_profile(None, &solo, false, &owner).unwrap();
        assert_eq!(empty.principal, "human:owner");
        assert_eq!(empty.version, 0);
        assert!(empty.writable);
        assert_eq!(empty.profile, UserProfile::default());

        let saved = patch_user_profile(
            None,
            &solo,
            false,
            &owner,
            Some("human:owner"),
            &json!({
                "display_name": "  Alex Rivera  ",
                "handle": "alex.r",
                "title": "  Systems Engineer ",
                "bio": "Building calm tools.\nSecond line.",
                "avatar": avatar_proxied,
            }),
            Some(0),
        )
        .unwrap();
        assert_eq!(saved.version, 1);
        assert_eq!(saved.profile.display_name.as_deref(), Some("Alex Rivera"));
        assert_eq!(saved.profile.handle.as_deref(), Some("alex.r"));
        assert_eq!(saved.profile.title.as_deref(), Some("Systems Engineer"));
        assert_eq!(saved.profile.bio.as_deref(), Some("Building calm tools.\nSecond line."));
        assert_eq!(saved.profile.avatar.as_deref(), Some(avatar_proxied.as_str()));
        assert_eq!(read_user_profile(None, &solo, false, &owner).unwrap(), saved);
        assert!(is_store_owner_caller(&solo, "human:owner").unwrap());

        // Stale CAS version returns Conflict (409).
        assert!(matches!(
            patch_user_profile(None, &solo, false, &owner, None, &json!({ "display_name": "Stale" }), Some(0)),
            Err(ScopedSettingsError::Conflict(_))
        ));

        // Clearing optional/all fields via RFC 7396 null works (supports Undo/Reset).
        let cleared = patch_user_profile(
            None,
            &solo,
            false,
            &owner,
            None,
            &json!({ "display_name": null, "handle": null, "title": null, "bio": null, "avatar": null }),
            Some(saved.version),
        )
        .unwrap();
        assert_eq!(cleared.profile, UserProfile::default());

        // (b) Shared S>=2: Alice (Owner), Carol (Admin), Bob (Member), Dave (Guest), agent.
        let (_tmp, cfg_path, store, _cfg_seed) = seed_store();
        let alice = Caller::human("alice").unwrap();
        let carol = Caller::human("carol").unwrap();
        let bob = Caller::human("bob").unwrap();
        let dave = Caller::human("dave").unwrap();
        let worker = Caller::agent("w1").unwrap();

        // Pre-seed `human:bob` owned by `store` with only `kind:human` + `role:member` + extra body.
        store
            .commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::PutNode {
                    id: Some("human:bob".into()),
                    tags: vec!["kind:human".into(), "role:member".into()],
                    owner: "store".into(),
                    body: json!({ "meta": { "keep": true } }),
                }],
            )
            .unwrap();

        let alice_p = patch_user_profile(
            Some(&cfg_path),
            &store,
            false,
            &alice,
            None,
            &json!({ "display_name": "Alice Chen", "avatar": avatar_direct }),
            Some(0),
        )
        .unwrap();
        assert_eq!(alice_p.profile.display_name.as_deref(), Some("Alice Chen"));

        let bob_p = patch_user_profile(
            Some(&cfg_path),
            &store,
            false,
            &bob,
            Some("human:bob"),
            &json!({ "display_name": "Bob Patel", "title": "Designer" }),
            Some(1),
        )
        .unwrap();
        assert_eq!(bob_p.profile.display_name.as_deref(), Some("Bob Patel"));
        let bob_node = store.node_get("human:bob").unwrap().unwrap();
        assert_eq!(bob_node.owner, "store");
        assert!(bob_node.has_tag("role:member"));
        assert!(bob_node.has_tag("actor") && bob_node.has_tag("human"));
        assert_eq!(bob_node.body["meta"]["keep"], true);

        // Cross-user updates fail closed with 403 for Member, Admin, AND Owner, both via
        // `patch_user_profile` and raw `Store::commit_as`.
        for (caller, target) in [
            (&bob, "human:alice"),
            (&carol, "human:alice"),
            (&alice, "human:bob"),
        ] {
            let err = patch_user_profile(
                Some(&cfg_path),
                &store,
                false,
                caller,
                Some(target),
                &json!({ "display_name": "Spoofed" }),
                None,
            )
            .unwrap_err();
            assert!(matches!(err, ScopedSettingsError::Forbidden(_)), "{caller:?} -> {target}: {err:?}");
            assert_eq!(err.http_status(), 403);

            let raw_err = store
                .commit_as(
                    caller,
                    &[],
                    &[CommitOp::PatchNode {
                        id: target.into(),
                        patch: json!({ "display_name": "Spoofed" }),
                        actor: caller.principal.clone(),
                    }],
                )
                .unwrap_err();
            assert!(matches!(raw_err, CommitError::PermissionDenied(_)), "{caller:?} -> {target}: {raw_err:?}");
        }

        // Guest can read (writable=false) but cannot write; agent and untrusted are rejected (403).
        let dave_view = read_user_profile(Some(&cfg_path), &store, false, &dave).unwrap();
        assert!(!dave_view.writable);
        for (caller, untrusted) in [(&dave, false), (&worker, false), (&alice, true)] {
            let err = patch_user_profile(
                Some(&cfg_path),
                &store,
                untrusted,
                caller,
                None,
                &json!({ "display_name": "Nope" }),
                None,
            )
            .unwrap_err();
            assert_eq!(err.http_status(), 403, "{caller:?} untrusted={untrusted}: {err:?}");
        }

        // (c) Validation rejects empty, whitespace-only, oversized, control-char, unsafe avatar,
        //     invalid handle, and disallowed/RBAC-sensitive keys.
        let bad_patches = [
            json!("not-an-object"),
            json!({ "display_name": "" }),
            json!({ "display_name": "   " }),
            json!({ "display_name": 42 }),
            json!({ "display_name": "a".repeat(MAX_PROFILE_DISPLAY_NAME_CHARS + 1) }),
            json!({ "display_name": "Alice\nChen" }),
            json!({ "display_name": "Alice\u{0000}Chen" }),
            json!({ "handle": "" }),
            json!({ "handle": "Alice" }),
            json!({ "handle": "alice--bot" }),
            json!({ "handle": "-alice" }),
            json!({ "handle": "a".repeat(MAX_PROFILE_HANDLE_BYTES + 1) }),
            json!({ "title": "   " }),
            json!({ "title": "a".repeat(MAX_PROFILE_TITLE_CHARS + 1) }),
            json!({ "title": "Eng\nLead" }),
            json!({ "bio": "   " }),
            json!({ "bio": "a".repeat(MAX_PROFILE_BIO_CHARS + 1) }),
            json!({ "bio": "hi\r\nthere" }),
            json!({ "avatar": "javascript:alert(1)" }),
            json!({ "avatar": "data:image/png;base64,AAAA" }),
            json!({ "avatar": format!("https://example.test/api/v1/blobs/{sha}") }),
            json!({ "avatar": format!("//example.test/stores/default/api/v1/blobs/{sha}") }),
            json!({ "avatar": format!("/stores/../api/v1/blobs/{sha}") }),
            json!({ "avatar": format!("/api/v1/blobs/{sha}?x=1") }),
            json!({ "avatar": "/api/v1/blobs/not-a-sha" }),
            json!({ "role": "owner" }),
            json!({ "status": "offline" }),
            json!({ "user_name": "spoof" }),
            json!({ "name": "spoof" }),
            json!({ "principal": "human:bob" }),
        ];
        for bad in bad_patches {
            let err = patch_user_profile(
                Some(&cfg_path),
                &store,
                false,
                &alice,
                None,
                &bad,
                Some(alice_p.version),
            )
            .unwrap_err();
            assert!(matches!(err, ScopedSettingsError::Invalid(_)), "expected invalid for {bad}, got {err:?}");
        }
    }
}
