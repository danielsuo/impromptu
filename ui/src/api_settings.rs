//! Rolled-up declarative Settings catalog, 6-layer provenance, and comment-preserving sparse
//! `GET/PATCH /api/settings` (+ `GET /api/settings/raw`) HTTP endpoints (`specs/workbench.md` §3).

use crate::auth::{authority_host, is_http_untrusted, resolve_http_caller};
use crate::config::validate_combined_config_at;
use crate::server::{blocking, hdr, json_ok, AppState};
use crate::settings::{
    BUILTIN_UI_THEME_IDS, DEFAULT_UI_COLOR_SCHEME, DEFAULT_UI_THEME_ID, UI_COLOR_SCHEME_VALUES,
    UI_CONTRAST_VALUES, UI_DENSITY_VALUES,
};
use crate::shortcuts::{ShortcutsConfig, SHORTCUT_SCHEMA_KEYS};
use crate::upgrade::{DevConfig, UpgradeConfig};
use crate::{load_plugin_roots, ServerConfig, DEFAULT_STALE_AFTER_SECS, DEFAULT_STORE_POLL_MS};
use axum::body::Bytes;
use axum::extract::{Extension, State};
use axum::http::{header, HeaderMap, StatusCode, Uri};
use axum::response::Response;
use impromptu_core::config::{default_config_path, is_bundle_default_config_path, opt_trimmed, try_load_config};
use impromptu_core::redact::redact_secrets;
use impromptu_services::settings::{
    build_config_provenance, build_settings_snapshot, insert_segments, split_setting_path,
    BootSettingsSnapshot, ConfigProvenance, ProvenanceLayerKind, SettingOwner, SettingsCatalog,
    SettingsFileView, SettingsLayerInput, SettingsSnapshot, SnapshotBuildParams,
};
use impromptu_services::settings_patch::{
    is_user_config_writable, parse_user_config_toml, patch_user_config_toml, read_user_config_raw,
    redact_user_config_toml, PatchOptions, SettingDiagnostic, SettingsErrorCode,
    SettingsPatchError, SettingsPatchOp, SettingsPatchRequest, EMPTY_CONFIG_SHA256,
    MAX_USER_CONFIG_BYTES,
};
use impromptu_core::plugin::discovery::load_spec_from_path;
use impromptu_core::plugin::{PluginReloadHandle, PluginSpec};
use impromptu_services::plugin_host::PluginHost;
use impromptu_store::{epoch_now_ms, Caller, DEFAULT_HUMAN_PRINCIPAL};
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

/// One explicit CLI or environment override captured on [`ServerConfig`].
#[derive(Clone, PartialEq, Eq)]
pub struct SettingsOverride {
    pub path: String,
    pub value: Value,
    pub label: String,
}

impl std::fmt::Debug for SettingsOverride {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let leaf_is_secret = impromptu_services::settings::split_setting_path(&self.path)
            .ok()
            .and_then(|s| s.last().cloned())
            .is_some_and(|k| impromptu_services::settings::is_secret_setting_key(&k));
        let safe_value = if leaf_is_secret {
            Value::String("[REDACTED]".into())
        } else {
            let scrubbed = impromptu_services::settings::scrub_nested_secrets(&self.value);
            match scrubbed {
                Value::String(s) => Value::String(redact_secrets(&s)),
                other => other,
            }
        };
        f.debug_struct("SettingsOverride")
            .field("path", &self.path)
            .field("value", &safe_value)
            .field("label", &self.label)
            .finish()
    }
}

/// Cloneable wrapper around [`PluginReloadHandle`] for [`ServerConfig`].
#[derive(Clone)]
pub(crate) struct PluginReloadHook(pub(crate) PluginReloadHandle);

impl std::fmt::Debug for PluginReloadHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PluginReloadHook(..)")
    }
}

impl PartialEq for PluginReloadHook {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for PluginReloadHook {}

/// Per-server boot baseline tracking reversible `pendingRestartKeys` and cache generation.
#[derive(Default)]
pub(crate) struct SettingsRuntimeState {
    boot: StdMutex<BootSettingsSnapshot>,
    generation: std::sync::atomic::AtomicU64,
}

impl SettingsRuntimeState {
    pub(crate) fn new() -> Self { Self::default() }
    pub(crate) fn generation(&self) -> u64 { self.generation.load(std::sync::atomic::Ordering::Acquire) }
    pub(crate) fn bump_generation(&self) { self.generation.fetch_add(1, std::sync::atomic::Ordering::AcqRel); }
    pub(crate) fn snapshot_and_extend(&self, catalog: &SettingsCatalog, provenance: &ConfigProvenance) -> BootSettingsSnapshot {
        let mut guard = self.boot.lock().unwrap_or_else(|e| e.into_inner());
        let before = format!("{guard:?}");
        guard.extend_missing(catalog, provenance);
        if format!("{guard:?}") != before { self.bump_generation(); }
        guard.clone()
    }
}

type CachedSettingsPayload = (crate::services::CachedProjectionHit, String);

async fn load_cached_settings_payload(
    s: &AppState, view: crate::services::SettingsCacheView,
    encode: fn(&ServerConfig, &SettingsRuntimeState, &LoadedSettingsContext) -> Result<crate::flywheel_index::EncodedPayload, SettingsPatchError>,
) -> Result<Result<CachedSettingsPayload, SettingsPatchError>, crate::server::ApiErr> {
    let (cfg, host, rt, cache, act) = (s.cfg.clone(), Arc::clone(&s.plugin_host), Arc::clone(&s.settings_state), Arc::clone(&s.read_cache), s.active.borrow().clone());
    blocking(move || {
        let paths = resolve_settings_paths(&cfg);
        let key = crate::services::build_settings_cache_key(&crate::services::SettingsMetaArgs { cfg: &cfg, user_path: paths.user_path.as_deref(), bundle_path: paths.bundle_path.as_deref(), protected_paths: &paths.protected_paths, host: &host, eff: None, view });
        let pre_cfg = crate::tasks_cache::TasksConfigStamp::capture(&cfg);
        let writable = || paths.user_path.as_deref().is_some_and(|p| is_user_config_writable(p, &paths.protected_paths));
        let hh = crate::services::hash_plugin_host_specs(&host);
        if let Some(hit) = cache.get_settings_cached(&key, &pre_cfg, (&act.store, &act.store_path), writable, (rt.generation(), hh)) {
            return Ok(Ok((hit, act.store_id)));
        }
        let ep = cache.settings_epoch();
        Ok(load_settings_context(&cfg, &host).and_then(|ctx| {
            let payload = encode(&cfg, &rt, &ctx)?;
            let eff2 = ctx.paths.user_path.as_deref().filter(|_| ctx.exists).or(ctx.paths.bundle_path.as_deref());
            let (k2, wp, hh2) = crate::services::collect_settings_watch_and_host(crate::services::SettingsMetaArgs { cfg: &cfg, user_path: ctx.paths.user_path.as_deref(), bundle_path: ctx.paths.bundle_path.as_deref(), protected_paths: &ctx.paths.protected_paths, host: &host, eff: eff2, view });
            let mut ev = BTreeSet::new();
            let _ = ctx.catalog.build_env_layer(|var| { ev.insert(var.to_string()); None });
            let post_cfg = crate::tasks_cache::TasksConfigStamp::capture(&cfg);
            let slot = crate::services::build_settings_cache_slot(crate::services::SettingsSlotArgs { cfg_stamp: post_cfg.clone(), user_writable: ctx.writable, watched_paths: wp, host_hash: hh2, env_vars: ev.into_iter().collect(), store: &act.store, store_path: &act.store_path, runtime_gen: rt.generation(), payload: payload.clone() });
            let hit = crate::services::CachedProjectionHit { payload, store_uid: slot.store_uid.clone().unwrap_or_default(), body_digest: slot.body_digest.clone() };
            if k2 == key && hh2 == hh && post_cfg == pre_cfg {
                cache.put_settings_cached(ep, k2, slot);
            }
            Ok((hit, act.store_id))
        }))
    }).await
}

/// Resolved write target (`user_path`) and read-only Layer-1 bundle path (`bundle_path`).
#[derive(Debug, Clone)]
pub(crate) struct SettingsTargetPaths {
    pub(crate) user_path: Option<PathBuf>,
    pub(crate) bundle_path: Option<PathBuf>,
    pub(crate) protected_paths: Vec<PathBuf>,
}

pub(crate) fn resolve_settings_paths(cfg: &ServerConfig) -> SettingsTargetPaths {
    let mut protected = Vec::new();
    let mut bundle_path = cfg.bundle_config_path.clone();
    if let Some(ref b) = bundle_path {
        protected.push(b.clone());
    }

    let user_path = if let Some(ref explicit_user) = cfg.user_config_path {
        if let Some(ref cp) = cfg.config_path {
            if is_bundle_default_config_path(cp, &protected) {
                if bundle_path.is_none() {
                    bundle_path = Some(cp.clone());
                }
                if !protected.contains(cp) {
                    protected.push(cp.clone());
                }
            }
        }
        Some(explicit_user.clone())
    } else if let Some(ref cp) = cfg.config_path {
        if is_bundle_default_config_path(cp, &protected) {
            if bundle_path.is_none() {
                bundle_path = Some(cp.clone());
            }
            if !protected.contains(cp) {
                protected.push(cp.clone());
            }
            Some(default_config_path())
        } else {
            Some(cp.clone())
        }
    } else {
        None
    };

    SettingsTargetPaths {
        user_path,
        bundle_path,
        protected_paths: protected,
    }
}

/// Builds the unified core + plugin declarative [`SettingsCatalog`] (`specs/workbench.md` §3.2).
///
/// Core sections derive their defaults directly from the owning Rust structs (`UiConfig`,
/// `ShortcutsConfig`, `UiFeedbackTomlConfig`, `PluginsConfig`, `UpgradeConfig`, `DevConfig`).
/// Every discovered/running plugin contributes its own section(s) and `[[groups]]` schemas.
pub fn build_core_settings_catalog(plugin_specs: &[PluginSpec]) -> SettingsCatalog {
    let mut catalog = SettingsCatalog::new();

    // Collect built-in theme IDs + any plugin-declared theme IDs (sorted, deduplicated).
    let mut theme_ids: Vec<String> = BUILTIN_UI_THEME_IDS.iter().map(|s| (*s).to_string()).collect();
    for spec in plugin_specs {
        for theme in &spec.themes {
            let full = format!("{}:{}", spec.name, theme.id);
            if !theme_ids.contains(&full) {
                theme_ids.push(full);
            }
        }
    }

    catalog.add_section_schema(
        SettingOwner::core("ui"),
        "ui",
        None,
        None,
        &json!({
            "type": "object",
            "x-section": "ui",
            "x-category": "appearance",
            "x-title": "Appearance & UI Server",
            "x-description": "Theme, color scheme, density, contrast, logo colors, and HTTP UI server listener settings.",
            "x-order": 10,
            "properties": {
                "theme": {
                    "type": "string",
                    "enum": theme_ids,
                    "default": DEFAULT_UI_THEME_ID,
                    "title": "Theme",
                    "description": "Active visual theme preset.",
                    "x-reload": "hot"
                },
                "color_scheme": {
                    "type": "string",
                    "enum": UI_COLOR_SCHEME_VALUES,
                    "default": DEFAULT_UI_COLOR_SCHEME,
                    "title": "Color scheme",
                    "description": "Preferred light, dark, or system color scheme.",
                    "x-reload": "hot"
                },
                "density": {
                    "type": "string",
                    "enum": UI_DENSITY_VALUES,
                    "default": "default",
                    "title": "Density",
                    "description": "Interface spacing and control sizing density.",
                    "x-reload": "hot"
                },
                "contrast": {
                    "type": "string",
                    "enum": UI_CONTRAST_VALUES,
                    "default": "system",
                    "title": "Contrast",
                    "description": "Accessible contrast preference.",
                    "x-reload": "hot"
                },
                "logo_fg": {
                    "type": "string",
                    "default": crate::logo::DEFAULT_LOGO_FG,
                    "title": "Logo text color",
                    "description": "Hex color (#RGB or #RRGGBB) for the Prompt-Cursor lowercase i stem.",
                    "x-reload": "hot"
                },
                "logo_bg": {
                    "type": "string",
                    "default": crate::logo::DEFAULT_LOGO_BG,
                    "title": "Logo background color",
                    "description": "Hex color (#RGB or #RRGGBB) for the logo tile background.",
                    "x-reload": "hot"
                },
                "logo_accent": {
                    "type": "string",
                    "default": crate::logo::DEFAULT_LOGO_ACCENT,
                    "title": "Logo cursor color",
                    "description": "Hex color (#RGB or #RRGGBB) for the Prompt-Cursor block tittle (tracks text color when unset).",
                    "x-reload": "hot"
                },
                "enabled": {
                    "type": "boolean",
                    "default": false,
                    "title": "Auto-start UI server",
                    "description": "Automatically start the Web UI when running the agent.",
                    "x-reload": "restart"
                },
                "bind": {
                    "type": "string",
                    "minLength": 1,
                    "default": "127.0.0.1",
                    "title": "Bind address",
                    "description": "IP address or hostname bound by the HTTP UI server.",
                    "x-reload": "restart",
                    "x-door": "one-way"
                },
                "port": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 65535,
                    "default": 7700,
                    "title": "Listen port",
                    "description": "TCP port bound by the HTTP UI server.",
                    "x-reload": "restart"
                },
                "allow_remote": {
                    "type": "boolean",
                    "default": false,
                    "title": "Allow remote connections",
                    "description": "Permit binding non-loopback interfaces (requires auth_token or device_auth unless allow_unauthenticated is true).",
                    "x-reload": "restart",
                    "x-door": "one-way"
                },
                "allow_unauthenticated": {
                    "type": "boolean",
                    "default": false,
                    "title": "Allow unauthenticated remote access",
                    "description": "Disable session token enforcement on remote binds (conflicts with auth_token and device_auth).",
                    "x-reload": "restart",
                    "x-door": "one-way",
                    "x-advanced": true
                },
                "auth_token": {
                    "type": "string",
                    "minLength": 1,
                    "title": "UI auth token",
                    "description": "Bearer and session-cookie authentication token protecting the HTTP UI and API.",
                    "x-secret": true,
                    "x-reload": "restart",
                    "x-door": "one-way",
                    "x-env": ["IMP_UI_TOKEN", "IMP_UI_AUTH_TOKEN"]
                },
                "device_auth": {
                    "type": "boolean",
                    "default": false,
                    "title": "Enable device pairing & token auth",
                    "description": "Enable persistent per-device pairing, rotating Bearer tokens, and session-cookie bridging backed by <auth_dir>/devices.db (requires persistent auth_dir outside every store.db parent tree; conflicts with allow_unauthenticated).",
                    "x-reload": "restart",
                    "x-door": "one-way",
                    "x-advanced": true
                },
                "auth_dir": {
                    "type": ["string", "null"],
                    "minLength": 1,
                    "title": "Auth state directory",
                    "description": "Dedicated 0700 directory outside every mounted store.db parent tree storing instance_id and device auth state (defaults to ${XDG_CONFIG_HOME:-~/.config}/impromptu/auth).",
                    "x-reload": "restart",
                    "x-door": "one-way",
                    "x-advanced": true
                },
                "instance_name": {
                    "type": ["string", "null"],
                    "minLength": 1,
                    "maxLength": crate::settings::MAX_INSTANCE_NAME_CHARS,
                    "title": "Instance display name",
                    "description": "Optional label exposed as display_name in /.well-known/impromptu and /api/hello (null when unset).",
                    "x-reload": "restart"
                },
                "base_path": {
                    "type": "string",
                    "default": "",
                    "maxLength": crate::settings::MAX_BASE_PATH_BYTES,
                    "title": "URL base path",
                    "description": "Optional URL subpath prefix when mounted behind a reverse proxy (empty for root, e.g. /imp).",
                    "x-reload": "restart",
                    "x-door": "one-way",
                    "x-advanced": true
                },
                "public_url": {
                    "type": ["string", "null"],
                    "minLength": 1,
                    "maxLength": crate::settings::MAX_PUBLIC_URL_BYTES,
                    "title": "Public URL",
                    "description": "Optional externally reachable http(s):// base URL for this instance.",
                    "x-reload": "restart",
                    "x-advanced": true
                },
                "trusted_proxies": {
                    "type": "array",
                    "items": { "type": "string", "minLength": 1 },
                    "default": [],
                    "title": "Trusted proxy CIDRs",
                    "description": "Immediate peer IPv4/IPv6 CIDR blocks trusted to supply X-Forwarded-* and proxy user headers.",
                    "x-reload": "restart",
                    "x-door": "one-way",
                    "x-advanced": true
                },
                "cors_origins": {
                    "type": "array",
                    "items": { "type": "string", "minLength": 1, "maxLength": crate::settings::MAX_CORS_ORIGIN_BYTES },
                    "default": [],
                    "title": "Additional Bearer CORS origins",
                    "description": "Explicit <scheme>://<host>[:<port>] origins allowed for strict Bearer-only CORS on /api/* and /.well-known/impromptu (in addition to capacitor://localhost and https://appassets.androidplatform.net; never sets Access-Control-Allow-Credentials).",
                    "x-reload": "restart",
                    "x-door": "one-way",
                    "x-advanced": true
                },
                "hot_reload": {
                    "type": "boolean",
                    "default": true,
                    "title": "Live frontend reload",
                    "description": "Watch compiled frontend and plugin assets for zero-restart reload.",
                    "x-reload": "restart"
                },
                "allow_restart": {
                    "type": "boolean",
                    "default": true,
                    "title": "Allow in-UI restart",
                    "description": "Permit authenticated admins to trigger an in-process UI restart.",
                    "x-reload": "restart",
                    "x-door": "one-way"
                },
                "construction_mode": {
                    "type": "boolean",
                    "default": true,
                    "title": "UI construction choreography",
                    "description": "Enable staged UI construction animations for agent-constructed surfaces.",
                    "x-reload": "hot"
                },
                "frontend_dir": {
                    "type": ["string", "null"],
                    "minLength": 1,
                    "title": "Frontend assets directory",
                    "description": "Optional override path serving compiled UI assets from disk.",
                    "x-reload": "restart",
                    "x-door": "one-way",
                    "x-advanced": true
                },
                "stale_after_secs": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 86400,
                    "default": DEFAULT_STALE_AFTER_SECS,
                    "title": "Agent stale threshold (s)",
                    "description": "Seconds without a heartbeat before an agent is marked offline.",
                    "x-reload": "hot"
                },
                "poll_ms": {
                    "type": "integer",
                    "minimum": 10,
                    "maximum": 60000,
                    "default": DEFAULT_STORE_POLL_MS,
                    "title": "Store poll interval (ms)",
                    "description": "Polling interval in milliseconds for live Store change streaming.",
                    "x-reload": "hot",
                    "x-advanced": true
                },
                "developer_mode": {
                    "type": "boolean",
                    "default": false,
                    "title": "Developer mode",
                    "description": "Enable developer diagnostic surfaces and feedback inspection controls.",
                    "x-reload": "hot",
                    "x-advanced": true
                }
            }
        }),
    );

    // `[ui.shortcuts]` — defaults taken directly from `ShortcutsConfig::default()`.
    let sc_defaults = serde_json::to_value(ShortcutsConfig::default()).unwrap_or_else(|_| json!({}));
    let mut sc_props = Map::new();
    sc_props.insert(
        "preset".to_string(),
        json!({
            "type": "string",
            "enum": crate::shortcuts::SHORTCUT_PRESETS,
            "default": sc_defaults.get("preset").and_then(Value::as_str).unwrap_or("minimal"),
            "title": "Shortcut preset",
            "description": "Default keymap preset (`minimal` binds `Mod+1..9` nav view slots, `Mod+Shift+f` Feedback, `Mod+Shift+p` Omnibox palette, and `Mod+p` Omnibox input).",
            "x-reload": "hot"
        }),
    );
    sc_props.insert(
        "bindings".to_string(),
        json!({
            "type": "object",
            "additionalProperties": { "type": "string" },
            "default": {},
            "title": "Shortcut bindings",
            "description": "Command-to-chord map (e.g. `\"workbench.view.settings\" = \"Mod+,\"`, `\"layout.switch_view_1\" = \"Alt+1\"`, `\"layout.switch_view\" = \"\"` to unbind all view slots; empty string disables a binding).",
            "x-reload": "hot"
        }),
    );
    for &(key, fallback_default, desc) in SHORTCUT_SCHEMA_KEYS {
        let def = sc_defaults
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or(fallback_default);
        sc_props.insert(
            key.to_string(),
            json!({
                "type": "string",
                "default": def,
                "description": desc,
                "x-control": "chord",
                "x-reload": "hot"
            }),
        );
    }
    sc_props.insert(
        "custom".to_string(),
        json!({
            "type": "object",
            "additionalProperties": { "type": "string" },
            "default": {},
            "title": "Custom shortcuts",
            "description": "Custom command-to-chord bindings (empty string disables a binding).",
            "x-reload": "hot",
            "x-advanced": true
        }),
    );
    catalog.add_section_schema(
        SettingOwner::core("ui.shortcuts"),
        "ui.shortcuts",
        None,
        None,
        &json!({
            "type": "object",
            "x-section": "ui.shortcuts",
            "x-category": "appearance",
            "x-title": "Keyboard Shortcuts",
            "x-description": "Global keyboard chords (`Mod` maps to Cmd on macOS and Ctrl elsewhere; empty string unbinds).",
            "x-order": 20,
            "properties": sc_props
        }),
    );

    catalog.add_section_schema(
        SettingOwner::core("ui.feedback"),
        "ui.feedback",
        None,
        None,
        &json!({
            "type": "object",
            "x-section": "ui.feedback",
            "x-category": "appearance",
            "x-title": "Feedback Delivery Hook",
            "x-description": "Optional external command invoked when user UI feedback is submitted.",
            "x-order": 25,
            "properties": {
                "channel": {
                    "type": ["string", "null"],
                    "minLength": 1,
                    "maxLength": 64,
                    "title": "Feedback channel",
                    "description": "Optional chat channel where submitted UI feedback is posted as a root message (e.g. main or imp::<plugin>).",
                    "x-reload": "hot"
                },
                "script": {
                    "type": ["string", "null"],
                    "minLength": 1,
                    "title": "Feedback script",
                    "description": "Optional executable invoked with submitted feedback JSON on stdin.",
                    "x-reload": "hot",
                    "x-door": "one-way",
                    "x-advanced": true
                },
                "args": {
                    "type": "array",
                    "items": { "type": "string" },
                    "default": [],
                    "title": "Feedback script arguments",
                    "description": "Extra command-line arguments passed to the feedback hook script.",
                    "x-reload": "hot",
                    "x-door": "one-way",
                    "x-advanced": true
                },
                "timeout_secs": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 300,
                    "default": 30,
                    "title": "Feedback timeout (s)",
                    "description": "Execution timeout in seconds for the feedback hook script.",
                    "x-reload": "hot",
                    "x-advanced": true
                }
            }
        }),
    );

    catalog.add_section_schema(
        SettingOwner::core("plugins"),
        "plugins",
        None,
        None,
        &json!({
            "type": "object",
            "x-section": "plugins",
            "x-category": "general",
            "x-title": "Plugin Host",
            "x-description": "Plugin discovery search roots and globally disabled plugin names.",
            "x-order": 15,
            "properties": {
                "paths": {
                    "type": "array",
                    "items": { "type": "string", "minLength": 1 },
                    "default": [],
                    "title": "Plugin paths",
                    "description": "Directories or plugin.toml manifest paths searched for plugins.",
                    "x-reload": "hot",
                    "x-door": "one-way"
                },
                "disabled": {
                    "type": "array",
                    "items": { "type": "string", "minLength": 1 },
                    "default": [],
                    "title": "Disabled plugins",
                    "description": "Plugin or group identifiers globally disabled across runs.",
                    "x-reload": "hot",
                    "x-door": "one-way",
                    "x-advanced": true
                }
            }
        }),
    );

    let up = UpgradeConfig::default();
    catalog.add_section_schema(
        SettingOwner::core("upgrade"),
        "upgrade",
        None,
        None,
        &json!({
            "type": "object",
            "x-section": "upgrade",
            "x-category": "general",
            "x-title": "Updates & Restart",
            "x-description": "Background update checks, auto-apply policy, and upgrade hooks.",
            "x-order": 20,
            "properties": {
                "enabled": {
                    "type": "boolean",
                    "default": up.enabled,
                    "title": "Enable update checks",
                    "description": "Enable in-UI update availability checks and apply workflow.",
                    "x-reload": "restart"
                },
                "allow_remote": {
                    "type": "boolean",
                    "default": up.allow_remote,
                    "title": "Allow remote upgrade/restart",
                    "description": "Permit authenticated remote clients to apply upgrades or restart the server.",
                    "x-reload": "restart",
                    "x-door": "one-way"
                },
                "auto_apply": {
                    "type": "boolean",
                    "default": up.auto_apply,
                    "title": "Auto-apply updates",
                    "description": "Automatically apply detected updates without manual trigger.",
                    "x-reload": "restart",
                    "x-door": "one-way"
                },
                "defer_when_busy": {
                    "type": "boolean",
                    "default": up.defer_when_busy,
                    "title": "Defer when agents busy",
                    "description": "Defer automatic update application while agents are actively running turns.",
                    "x-reload": "restart"
                },
                "poll_secs": {
                    "type": "integer",
                    "minimum": 0,
                    "default": up.poll_secs,
                    "title": "Update poll interval (s)",
                    "description": "Interval in seconds between background update checks (0 disables polling).",
                    "x-reload": "restart"
                },
                "check_cmd": {
                    "type": ["array", "null"],
                    "items": { "type": "string", "minLength": 1 },
                    "title": "Update check command",
                    "description": "Optional command argv executed to probe upstream update status.",
                    "x-reload": "restart",
                    "x-door": "one-way",
                    "x-advanced": true
                },
                "apply_cmd": {
                    "type": ["array", "null"],
                    "items": { "type": "string", "minLength": 1 },
                    "title": "Update apply command",
                    "description": "Optional command argv executed to build and install an update.",
                    "x-reload": "restart",
                    "x-door": "one-way",
                    "x-advanced": true
                }
            }
        }),
    );

    let dev = DevConfig::default();
    catalog.add_section_schema(
        SettingOwner::core("dev"),
        "dev",
        None,
        None,
        &json!({
            "type": "object",
            "x-section": "dev",
            "x-category": "general",
            "x-title": "Developer Rebuild",
            "x-description": "Local workspace rebuild trigger for development runs.",
            "x-order": 25,
            "properties": {
                "enabled": {
                    "type": "boolean",
                    "default": dev.enabled,
                    "title": "Enable dev rebuild",
                    "description": "Expose local workspace rebuild controls in the UI.",
                    "x-reload": "restart",
                    "x-advanced": true
                },
                "allow_remote": {
                    "type": "boolean",
                    "default": dev.allow_remote,
                    "title": "Allow remote dev rebuild",
                    "description": "Permit authenticated remote clients to invoke dev rebuild.",
                    "x-reload": "restart",
                    "x-door": "one-way",
                    "x-advanced": true
                },
                "rebuild_cmd": {
                    "type": ["array", "null"],
                    "items": { "type": "string", "minLength": 1 },
                    "title": "Rebuild command",
                    "description": "Optional command argv invoked for local developer rebuilds.",
                    "x-reload": "restart",
                    "x-door": "one-way",
                    "x-advanced": true
                },
                "restart_after_rebuild": {
                    "type": "boolean",
                    "default": dev.restart_after_rebuild,
                    "title": "Restart after rebuild",
                    "description": "Automatically restart the UI server after a successful rebuild.",
                    "x-reload": "restart",
                    "x-advanced": true
                },
                "timeout_secs": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 7200,
                    "default": dev.timeout_secs,
                    "title": "Rebuild timeout (s)",
                    "description": "Maximum wall-clock duration in seconds for a dev rebuild run.",
                    "x-reload": "restart",
                    "x-advanced": true
                }
            }
        }),
    );

    catalog.add_section_schema(
        SettingOwner::core("panes"),
        "panes",
        None,
        None,
        &json!({
            "type": "object",
            "x-section": "panes",
            "x-category": "general",
            "x-title": "Standalone Panes",
            "x-description": "Search paths for standalone user pane bundles.",
            "x-order": 35,
            "properties": {
                "paths": {
                    "type": "array",
                    "items": { "type": "string", "minLength": 1 },
                    "default": [],
                    "title": "Pane paths",
                    "description": "Directories or manifests providing standalone pane extensions.",
                    "x-reload": "restart",
                    "x-door": "one-way",
                    "x-advanced": true
                }
            }
        }),
    );

    catalog.add_section_schema(
        SettingOwner::core("windows"),
        "windows",
        None,
        None,
        &json!({
            "type": "object",
            "x-section": "windows",
            "x-category": "general",
            "x-title": "Standalone Windows",
            "x-description": "Search paths for standalone user window definitions.",
            "x-order": 36,
            "properties": {
                "paths": {
                    "type": "array",
                    "items": { "type": "string", "minLength": 1 },
                    "default": [],
                    "title": "Window paths",
                    "description": "Directories or manifests providing standalone window layouts.",
                    "x-reload": "restart",
                    "x-door": "one-way",
                    "x-advanced": true
                }
            }
        }),
    );

    for spec in plugin_specs {
        catalog.add_plugin_spec(spec);
    }
    catalog
}

/// Discovers every [`PluginSpec`] from configured built-in roots, explicit `[plugins].paths`, and
/// live [`PluginHost`] state (preserving static `plugin.toml` schemas while folding in any dynamic
/// `HelloReply.config_schema` properties from running plugins).
pub(crate) fn collect_plugin_specs_for_settings(
    cfg: &ServerConfig,
    plugin_host: &PluginHost,
    effective_cfg_path: Option<&Path>,
) -> Vec<PluginSpec> {
    let mut by_name: BTreeMap<String, PluginSpec> = BTreeMap::new();
    let mut seen_roots: BTreeSet<PathBuf> = BTreeSet::new();
    let mut roots: Vec<PathBuf> = Vec::new();
    for r in cfg.builtin_plugin_roots.iter().chain(cfg.plugin_roots.iter()) {
        if seen_roots.insert(r.clone()) {
            roots.push(r.clone());
        }
    }
    if let Ok(extra) = load_plugin_roots(effective_cfg_path) {
        for r in extra {
            if seen_roots.insert(r.clone()) {
                roots.push(r);
            }
        }
    }
    for root in &roots {
        load_specs_under_root(root, &mut by_name);
    }
    for spec in plugin_host.catalog_specs() {
        match by_name.get_mut(&spec.name) {
            None => {
                by_name.insert(spec.name.clone(), spec);
            }
            Some(existing) => {
                if let Some(ref dyn_schema) = spec.config_schema {
                    impromptu_core::plugin::merge_dynamic_config_schema(existing, dyn_schema);
                }
                for lg in &spec.groups {
                    if let Some(ref gschema) = lg.config_schema {
                        if let Some(eg) = existing.groups.iter_mut().find(|g| g.name == lg.name) {
                            match eg.config_schema.as_mut() {
                                None => eg.config_schema = Some(gschema.clone()),
                                Some(ms) => {
                                    if let (Some(man_obj), Some(dyn_props)) = (
                                        ms.as_object_mut(),
                                        gschema.get("properties").and_then(Value::as_object),
                                    ) {
                                        let entry = man_obj
                                            .entry("properties")
                                            .or_insert_with(|| Value::Object(Map::new()));
                                        if let Some(man_props) = entry.as_object_mut() {
                                            for (k, v) in dyn_props {
                                                man_props
                                                    .entry(k.clone())
                                                    .or_insert_with(|| v.clone());
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    impromptu_services::plugin_setup::insert_registered_builtin_setup_specs(&mut by_name);
    by_name.into_values().collect()
}

fn load_specs_under_root(root: &Path, out: &mut BTreeMap<String, PluginSpec>) {
    if root.is_file() {
        if let Ok(spec) = load_spec_from_path(root, None) {
            out.entry(spec.name.clone()).or_insert(spec);
        }
        return;
    }
    if !root.is_dir() {
        return;
    }
    if root.join("plugin.toml").is_file() {
        if let Ok(spec) = load_spec_from_path(root, None) {
            out.entry(spec.name.clone()).or_insert(spec);
        }
        return;
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut subdirs: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|d| d.path())).collect();
    subdirs.sort();
    for sub in subdirs {
        if sub.is_dir() && sub.join("plugin.toml").is_file() {
            if let Ok(spec) = load_spec_from_path(&sub, None) {
                out.entry(spec.name.clone()).or_insert(spec);
            }
        }
    }
}

fn build_overrides_layer(
    kind: ProvenanceLayerKind,
    entries: &[SettingsOverride],
    base: Option<SettingsLayerInput>,
) -> SettingsLayerInput {
    let mut root = match base.as_ref().map(|b| &b.values) {
        Some(Value::Object(m)) => m.clone(),
        _ => Map::new(),
    };
    let mut labels = base.map(|b| b.labels).unwrap_or_default();
    for entry in entries {
        if let Ok(segs) = split_setting_path(&entry.path) {
            insert_segments(&mut root, &segs, entry.value.clone());
            let canonical = impromptu_services::settings::join_setting_path(&segs);
            labels.insert(canonical, entry.label.clone());
        }
    }
    SettingsLayerInput::new(kind, Value::Object(root)).with_labels(labels)
}

fn build_role_overlay_layer(
    active_role: Option<&str>,
    bundle_values: &Value,
    user_values: &Value,
    paths: &SettingsTargetPaths,
) -> Result<SettingsLayerInput, SettingsPatchError> {
    let inferred_role = active_role
        .and_then(|s| opt_trimmed(Some(s)))
        .or_else(|| {
            user_values
                .get("store")
                .and_then(|s| s.get("role"))
                .and_then(Value::as_str)
                .and_then(|s| opt_trimmed(Some(s)))
        })
        .or_else(|| {
            bundle_values
                .get("store")
                .and_then(|s| s.get("role"))
                .and_then(Value::as_str)
                .and_then(|s| opt_trimmed(Some(s)))
        });
    let Some(role_name) = inferred_role else {
        return Ok(SettingsLayerInput::empty(ProvenanceLayerKind::Role));
    };

    // Merge bundle defaults beneath user `[agents]` / legacy `[roles]`. A user entry in one
    // section supersedes a bundle-default entry for the same ID in the other section, while
    // same-ID `[roles.<id>]` + `[agents.<id>]` conflicts within the same file stay intact so
    // `resolve_effective_agent_config` rejects them loudly.
    let user_agent_ids: BTreeSet<String> = user_values
        .get("agents")
        .and_then(Value::as_object)
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    let user_role_ids: BTreeSet<String> = user_values
        .get("roles")
        .and_then(Value::as_object)
        .map(|m| m.keys().map(|k| k.trim().to_ascii_lowercase()).collect())
        .unwrap_or_default();
    let mut merged = Map::new();
    for (sec, user_other_ids) in [("agents", &user_role_ids), ("roles", &user_agent_ids)] {
        let bundle_sec = bundle_values.get(sec).filter(|v| !v.is_null());
        let user_sec = user_values.get(sec).filter(|v| !v.is_null());
        if let Some(non_obj) = user_sec.or(bundle_sec).filter(|v| !v.is_object()) {
            merged.insert(sec.to_string(), non_obj.clone());
            continue;
        }
        let mut tbl = Map::new();
        if let Some(b_obj) = bundle_sec.and_then(Value::as_object) {
            for (k, v) in b_obj {
                if !user_other_ids.contains(&k.trim().to_ascii_lowercase()) {
                    tbl.insert(k.clone(), v.clone());
                }
            }
        }
        if let Some(u_obj) = user_sec.and_then(Value::as_object) {
            for (k, v) in u_obj {
                tbl.insert(k.clone(), v.clone());
            }
        }
        if !tbl.is_empty() {
            merged.insert(sec.to_string(), Value::Object(tbl));
        }
    }
    if merged.is_empty() {
        return Ok(SettingsLayerInput::empty(ProvenanceLayerKind::Role));
    }
    if let Some(stack) = user_values
        .get("stack")
        .filter(|v| !v.is_null())
        .or_else(|| bundle_values.get("stack").filter(|v| !v.is_null()))
    {
        merged.insert("stack".to_string(), stack.clone());
    }
    let user_has_defs = user_values.get("agents").is_some_and(|v| !v.is_null())
        || user_values.get("roles").is_some_and(|v| !v.is_null());
    let resolve_path = if user_has_defs {
        paths.user_path.as_deref().or(paths.bundle_path.as_deref())
    } else {
        paths.bundle_path.as_deref().or(paths.user_path.as_deref())
    }
    .unwrap_or_else(|| Path::new("config.toml"));
    let Some((label, role_val)) = impromptu_swarm::resolve_effective_agent_config(
        &Value::Object(merged),
        resolve_path,
        &role_name,
    )
    .map_err(|e| {
        SettingsPatchError::single(SettingDiagnostic::new(
            infer_diagnostic_path(&e),
            SettingsErrorCode::SettingInvalid,
            redact_secrets(&e),
        ))
    })?
    else {
        return Ok(SettingsLayerInput::empty(ProvenanceLayerKind::Role));
    };
    let Some(role_obj) = role_val.as_object() else {
        return Ok(SettingsLayerInput::empty(ProvenanceLayerKind::Role));
    };

    let mut root = Map::new();
    // Map typed agent/role config entries onto their canonical settings paths.
    let scalar_mappings: &[(&str, &[&str])] = &[
        ("model", &["models", "default"]),
        ("timeout_secs", &["plugins", "shell", "timeout_secs"]),
        ("skills", &["skills", "paths"]),
        ("max_steps", &["plugins", "turn", "max_steps_per_turn"]),
        (
            "compaction_threshold_tokens",
            &["plugins", "compaction", "threshold_tokens"],
        ),
        ("compaction_model", &["plugins", "compaction", "model"]),
        ("allowed_tools", &["plugins", "tool_policy", "allow"]),
        ("denied_tools", &["plugins", "tool_policy", "deny"]),
    ];
    for &(role_key, target_segs) in scalar_mappings {
        if let Some(v) = role_obj.get(role_key).filter(|v| !v.is_null()) {
            // Table-form `[agents.<id>.config.skills]` / `[roles.<id>.skills]` deep-merges below.
            if role_key == "skills" && v.is_object() {
                continue;
            }
            let owned: Vec<String> = target_segs.iter().map(|s| (*s).to_string()).collect();
            insert_segments(&mut root, &owned, v.clone());
        }
    }
    // Map `tool_policy` onto its canonical `[plugins.tool_policy]` runtime path, and deep-merge
    // nested section override tables (e.g. `[agents.worker.config.plugins.fs]`,
    // `[agents.worker.config.skills]`, `[agents.worker.config.ui]`) so scalar mappings like
    // `timeout_secs` are never clobbered.
    for (k, v) in role_obj {
        if let Some(sub_obj) = v.as_object() {
            if k == "tool_policy" {
                let plugins_entry = root
                    .entry("plugins".to_string())
                    .or_insert_with(|| Value::Object(Map::new()));
                if let Some(pmap) = plugins_entry.as_object_mut() {
                    let tp_entry = pmap
                        .entry("tool_policy".to_string())
                        .or_insert_with(|| Value::Object(Map::new()));
                    deep_merge_json_value(tp_entry, Value::Object(sub_obj.clone()));
                }
            } else if !matches!(
                k.as_str(),
                "model"
                    | "timeout_secs"
                    | "max_steps"
                    | "compaction_threshold_tokens"
                    | "compaction_model"
                    | "allowed_tools"
                    | "denied_tools"
            ) {
                match root.get_mut(k) {
                    Some(existing) => deep_merge_json_value(existing, v.clone()),
                    None => {
                        root.insert(k.clone(), v.clone());
                    }
                }
            }
        }
    }
    if root.is_empty() {
        return Ok(SettingsLayerInput::empty(ProvenanceLayerKind::Role));
    }
    Ok(SettingsLayerInput::new(ProvenanceLayerKind::Role, Value::Object(root))
        .with_default_label(format!("[{label}]")))
}

pub(crate) fn deep_merge_json_value(dst: &mut Value, src: Value) {
    match (dst, src) {
        (Value::Object(d), Value::Object(s)) => {
            for (k, v) in s {
                match d.get_mut(&k) {
                    Some(slot) => deep_merge_json_value(slot, v),
                    None => {
                        d.insert(k, v);
                    }
                }
            }
        }
        (d, s) => *d = s,
    }
}

fn load_bundle_default_layer(
    bundle_path: Option<&Path>,
) -> Result<(Value, SettingsLayerInput), SettingsPatchError> {
    let Some(bp) = bundle_path.filter(|p| p.exists()) else {
        return Ok((
            Value::Object(Map::new()),
            SettingsLayerInput::empty(ProvenanceLayerKind::BundleDefault),
        ));
    };
    let lbl = bp
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("default.toml")
        .to_string();
    let v = if bp
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("toml"))
    {
        let raw = read_user_config_raw(bp, &[]).map_err(|mut err| {
            err.message = format!(
                "failed to read bundle default {lbl}: {}",
                redact_secrets(&err.message)
            );
            err
        })?;
        let (_, json_val) = parse_user_config_toml(&raw.raw).map_err(|mut err| {
            err.message = format!(
                "failed to parse bundle default {lbl}: {}",
                redact_secrets(&err.message)
            );
            for d in &mut err.diagnostics {
                d.message = format!("bundle default {lbl}: {}", redact_secrets(&d.message));
            }
            err
        })?;
        json_val
    } else {
        try_load_config::<Value>(bp).map_err(|e| {
            SettingsPatchError::single(SettingDiagnostic::new(
                "",
                SettingsErrorCode::TomlSyntax,
                format!(
                    "failed to parse bundle default {lbl}: {}",
                    redact_secrets(&e)
                ),
            ))
        })?
    };
    if !v.is_object() {
        return Err(SettingsPatchError::single(SettingDiagnostic::new(
            "",
            SettingsErrorCode::TomlSyntax,
            format!("bundle default {lbl} must contain a top-level table"),
        )));
    }
    let layer = SettingsLayerInput::new(ProvenanceLayerKind::BundleDefault, v.clone())
        .with_default_label(lbl);
    Ok((v, layer))
}

pub(crate) fn build_settings_provenance(
    cfg: &ServerConfig,
    catalog: &SettingsCatalog,
    paths: &SettingsTargetPaths,
    user_values: &Value,
) -> Result<ConfigProvenance, SettingsPatchError> {
    // Layer 0: schema defaults.
    let layer_default = SettingsLayerInput::new(
        ProvenanceLayerKind::Default,
        catalog.default_values_object(),
    );

    // Layer 1: auto-generated bundle default (`state_dir()/*.default.toml`, read-only).
    // Fails closed with a redacted diagnostic if the bundle default is malformed so sparse pruning
    // never operates against silently dropped `effective_base_default` values.
    let (bundle_values, layer_bundle) = load_bundle_default_layer(paths.bundle_path.as_deref())?;

    // Layer 2: sparse user `config.toml` (sole write target).
    let layer_user =
        SettingsLayerInput::new(ProvenanceLayerKind::User, user_values.clone())
            .with_default_label("config.toml");

    // Layer 3: active `[agents.<id>]` (or legacy `[roles.<role>]`) overlay.
    let layer_role = build_role_overlay_layer(
        cfg.active_role.as_deref(),
        &bundle_values,
        user_values,
        paths,
    )?;

    // Layer 4: live process environment variables (`x-env`) + explicit `cfg.env_overrides`.
    let proc_env = catalog.build_env_layer(|var| std::env::var(var).ok());
    let layer_env = build_overrides_layer(
        ProvenanceLayerKind::Env,
        &cfg.env_overrides,
        Some(proc_env),
    );

    // Layer 5: CLI flags (`--ui-port`, `--port`, `--model`, `--store`, ...).
    let layer_cli = build_overrides_layer(ProvenanceLayerKind::Cli, &cfg.cli_overrides, None);

    Ok(build_config_provenance(vec![
        layer_default,
        layer_bundle,
        layer_user,
        layer_role,
        layer_env,
        layer_cli,
    ]))
}

struct LoadedSettingsContext {
    paths: SettingsTargetPaths,
    raw_content: String,
    exists: bool,
    writable: bool,
    base_hash: String,
    user_json: Value,
    catalog: SettingsCatalog,
    provenance: ConfigProvenance,
}

fn load_settings_context(
    cfg: &ServerConfig,
    plugin_host: &PluginHost,
) -> Result<LoadedSettingsContext, SettingsPatchError> {
    let paths = resolve_settings_paths(cfg);
    let (raw_content, exists, writable, base_hash, user_json) = match paths.user_path.as_deref() {
        Some(user_path) => {
            let raw_file = read_user_config_raw(user_path, &paths.protected_paths)?;
            let parsed = if raw_file.raw.is_empty() {
                Value::Object(Map::new())
            } else {
                parse_user_config_toml(&raw_file.raw)?.1
            };
            (
                raw_file.raw,
                raw_file.exists,
                raw_file.writable,
                raw_file.base_hash,
                parsed,
            )
        }
        None => (
            String::new(),
            false,
            false,
            EMPTY_CONFIG_SHA256.to_string(),
            Value::Object(Map::new()),
        ),
    };
    let effective_cfg = paths
        .user_path
        .as_deref()
        .filter(|_| exists)
        .or(paths.bundle_path.as_deref());
    let specs = collect_plugin_specs_for_settings(cfg, plugin_host, effective_cfg);
    let catalog = build_core_settings_catalog(&specs);
    let provenance = build_settings_provenance(cfg, &catalog, &paths, &user_json)?;
    Ok(LoadedSettingsContext {
        paths,
        raw_content,
        exists,
        writable,
        base_hash,
        user_json,
        catalog,
        provenance,
    })
}

fn snapshot_from_context(
    cfg: &ServerConfig,
    runtime: &SettingsRuntimeState,
    ctx: &LoadedSettingsContext,
) -> SettingsSnapshot {
    let boot = runtime.snapshot_and_extend(&ctx.catalog, &ctx.provenance);
    let display_path = ctx.paths.user_path.as_deref().unwrap_or_else(|| Path::new(""));
    build_settings_snapshot(SnapshotBuildParams {
        user_config_path: display_path,
        exists: ctx.exists,
        writable: ctx.writable,
        base_hash: ctx.base_hash.clone(),
        raw_user_config: &ctx.user_json,
        allow_restart: cfg.allow_restart,
        catalog: &ctx.catalog,
        provenance: &ctx.provenance,
        boot: Some(&boot),
    })
}

/// Captures the boot-time restart baseline immediately after the UI server initializes.
pub(crate) fn init_settings_runtime_state(
    cfg: &ServerConfig,
    plugin_host: &PluginHost,
) -> Arc<SettingsRuntimeState> {
    let state = Arc::new(SettingsRuntimeState::new());
    if let Ok(ctx) = load_settings_context(cfg, plugin_host) {
        let _ = state.snapshot_and_extend(&ctx.catalog, &ctx.provenance);
    }
    state
}

fn status_for_error_code(code: SettingsErrorCode) -> StatusCode {
    match code {
        SettingsErrorCode::ConfigChanged | SettingsErrorCode::SettingLocked => StatusCode::CONFLICT,
        SettingsErrorCode::Forbidden | SettingsErrorCode::ConfigReadOnly => StatusCode::FORBIDDEN,
        SettingsErrorCode::TomlSyntax
        | SettingsErrorCode::SettingInvalid
        | SettingsErrorCode::SettingUnknown
        | SettingsErrorCode::RedactedPlaceholder => StatusCode::BAD_REQUEST,
    }
}

fn internal_settings_error(msg: String) -> Response {
    let safe_msg = redact_secrets(&msg);
    json_ok(
        StatusCode::INTERNAL_SERVER_ERROR,
        json!({
            "ok": false,
            "code": "E_INTERNAL",
            "error": safe_msg,
            "diagnostics": [],
        }),
    )
}

fn patch_error_response(err: SettingsPatchError, snapshot: Option<SettingsSnapshot>) -> Response {
    let status = status_for_error_code(err.code);
    let safe_msg = redact_secrets(&err.message);
    let safe_diags: Vec<SettingDiagnostic> = err
        .diagnostics
        .into_iter()
        .map(|mut d| {
            d.message = redact_secrets(&d.message);
            if let Some(ref mut r) = d.lock_reason {
                *r = redact_secrets(r);
            }
            d
        })
        .collect();
    let mut body = Map::new();
    body.insert("ok".into(), Value::Bool(false));
    body.insert("code".into(), Value::String(err.code.as_str().to_string()));
    body.insert("error".into(), Value::String(safe_msg));
    body.insert(
        "diagnostics".into(),
        serde_json::to_value(safe_diags).unwrap_or_else(|_| json!([])),
    );
    if let Some(hash) = err.current_base_hash {
        body.insert("currentBaseHash".into(), Value::String(hash));
    }
    if let Some(snap) = snapshot {
        if let Ok(sv) = serde_json::to_value(snap) {
            body.insert("snapshot".into(), sv);
        }
    }
    json_ok(status, Value::Object(body))
}

pub(crate) fn is_settings_request_tainted(state: &AppState, headers: &HeaderMap) -> bool {
    if is_http_untrusted(headers) {
        return true;
    }
    if hdr(headers, "x-imp-tainted")
        .map(str::trim)
        .is_some_and(|v| v.eq_ignore_ascii_case("true") || v == "1")
    {
        return true;
    }
    // Reject any agent UI-drive turn-token request on `/api/settings` mutations (tainted or not,
    // turn-scoped UI drive tokens are never valid for direct config mutation).
    if headers
        .get_all(crate::api_ui_drive::TURN_TOKEN_HEADER)
        .iter()
        .any(|v| v.to_str().map_or(true, |s| !s.trim().is_empty()))
    {
        return true;
    }
    for turn_hdr in ["x-imp-turn-id", "x-impromptu-turn-id"] {
        for raw in headers.get_all(turn_hdr).iter() {
            let Ok(s) = raw.to_str() else {
                return true;
            };
            let turn_id = s.trim();
            if !turn_id.is_empty() && state.ui_drive.is_turn_tainted(turn_id) {
                return true;
            }
        }
    }
    false
}

pub(crate) fn verify_mutation_csrf(
    cfg: &ServerConfig,
    headers: &HeaderMap,
    trusted_proxy: bool,
    auth_ctx: Option<&crate::auth::AuthContext>,
) -> Result<(), SettingsPatchError> {
    if crate::auth::is_bearer_only_csrf_exempt(auth_ctx, headers) {
        return Ok(());
    }
    if hdr(headers, "sec-fetch-site")
        .map(str::trim)
        .is_some_and(|v| v.eq_ignore_ascii_case("cross-site"))
    {
        return Err(SettingsPatchError::forbidden(
            "",
            "forbidden cross-site settings mutation",
        ));
    }
    // If `Origin` is absent (already enforced by `csrf_origin_middleware` when present), also
    // validate `Referer` when provided so cross-origin referrers cannot bypass CSRF checks.
    if hdr(headers, header::ORIGIN.as_str()).is_none() {
        if let Some(referer) = hdr(headers, header::REFERER.as_str()) {
            let ok = referer
                .trim()
                .parse::<Uri>()
                .ok()
                .filter(|u| {
                    matches!(
                        u.scheme_str(),
                        Some(s) if s.eq_ignore_ascii_case("http") || s.eq_ignore_ascii_case("https")
                    )
                })
                .and_then(|u| authority_host(u.authority()?.as_str()))
                .is_some_and(|rh| {
                    crate::auth::is_allowed_origin_host(
                        &rh,
                        headers,
                        cfg.allow_remote,
                        trusted_proxy,
                    )
                });
            if !ok {
                return Err(SettingsPatchError::forbidden(
                    "",
                    "forbidden cross-origin referer on settings mutation",
                ));
            }
        }
    }
    Ok(())
}

pub(crate) fn is_direct_human_caller(caller: &Caller, headers: &HeaderMap) -> bool {
    if !caller.is_human() && caller.principal.trim() != "human" {
        return false;
    }
    for source_hdr in ["x-impromptu-source", "x-imp-caller"] {
        for raw in headers.get_all(source_hdr) {
            let Ok(s) = raw.to_str() else {
                return false;
            };
            let v = s.trim();
            if v.eq_ignore_ascii_case("webmcp")
                || v.eq_ignore_ascii_case("agent")
                || v.eq_ignore_ascii_case("plugin")
            {
                return false;
            }
        }
    }
    true
}

fn probe_user_config_syntax_error(cfg: &ServerConfig) -> Option<SettingsPatchError> {
    let paths = resolve_settings_paths(cfg);
    let user_path = paths.user_path?;
    let raw_file = read_user_config_raw(&user_path, &paths.protected_paths).ok()?;
    if raw_file.raw.is_empty() {
        return None;
    }
    parse_user_config_toml(&raw_file.raw).err()
}

fn validate_merged_settings(
    merged: &Value,
    config_path: Option<&Path>,
) -> Result<(), SettingDiagnostic> {
    if let Err(msg) = validate_combined_config_at(merged, config_path) {
        let inferred_path = infer_diagnostic_path(&msg);
        return Err(SettingDiagnostic::new(
            inferred_path,
            SettingsErrorCode::SettingInvalid,
            redact_secrets(&msg),
        ));
    }
    if let Some(dev_val) = merged.get("dev").filter(|v| !v.is_null()) {
        let dev: DevConfig = serde_json::from_value(dev_val.clone()).map_err(|e| {
            SettingDiagnostic::new(
                "dev",
                SettingsErrorCode::SettingInvalid,
                redact_secrets(&format!("invalid [dev] section: {e}")),
            )
        })?;
        dev.validate().map_err(|e| {
            SettingDiagnostic::new("dev", SettingsErrorCode::SettingInvalid, redact_secrets(&e))
        })?;
    }
    if let Err(err) = impromptu_speech2text::Speech2TextConfig::from_root_json(merged) {
        return Err(SettingDiagnostic::new(
            "plugins.speech2text",
            SettingsErrorCode::SettingInvalid,
            redact_secrets(&err),
        ));
    }
    Ok(())
}

fn infer_diagnostic_path(msg: &str) -> String {
    let first = msg.split_whitespace().next().unwrap_or("");
    let trimmed = first.trim_matches(|c: char| matches!(c, ':' | '\'' | '"' | '[' | ']'));
    if trimmed.contains('.')
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    {
        trimmed.to_string()
    } else {
        String::new()
    }
}

type SettingsEncoder = fn(&ServerConfig, &SettingsRuntimeState, &LoadedSettingsContext) -> Result<crate::flywheel_index::EncodedPayload, SettingsPatchError>;

fn encode_settings_json<T: Serialize>(v: &T) -> Result<crate::flywheel_index::EncodedPayload, SettingsPatchError> {
    crate::tasks_cache::encode_json_payload(v)
        .map_err(|e| SettingsPatchError::single(SettingDiagnostic::new("", SettingsErrorCode::ConfigReadOnly, e.1)))
}

/// `GET /api/settings` — returns the rolled-up [`SettingsSnapshot`] (default / `?view=all`),
/// compact live values (`?view=values`), or static field schema (`?view=schema`), each with ETag/304.
pub(crate) async fn handle_get_settings(
    State(s): State<AppState>, method: axum::http::Method, uri: Uri, headers: HeaderMap,
    auth: Option<Extension<crate::auth::AuthContext>>,
) -> Response {
    use crate::services::SettingsCacheView;
    let raw_view = uri.query().into_iter().flat_map(|q| q.split('&')).filter_map(|p| p.split_once('=')).find(|(k, _)| *k == "view").map(|(_, v)| v.trim()).unwrap_or("");
    let (view, prefix, enc): (SettingsCacheView, &'static str, SettingsEncoder) = match raw_view {
        "" | "all" => (SettingsCacheView::All, "settings", |cfg, rt, ctx| encode_settings_json(&snapshot_from_context(cfg, rt, ctx))),
        "values" => (SettingsCacheView::Values, "settings-values", |cfg, rt, ctx| {
            let v = crate::services::project_settings_values(&snapshot_from_context(cfg, rt, ctx))
                .map_err(|e| SettingsPatchError::single(SettingDiagnostic::new("", SettingsErrorCode::ConfigReadOnly, e.to_string())))?;
            encode_settings_json(&v)
        }),
        "schema" => (SettingsCacheView::Schema, "settings-schema", |cfg, rt, ctx| {
            let v = crate::services::project_settings_schema(&snapshot_from_context(cfg, rt, ctx))
                .map_err(|e| SettingsPatchError::single(SettingDiagnostic::new("", SettingsErrorCode::ConfigReadOnly, e.to_string())))?;
            encode_settings_json(&v)
        }),
        other => return patch_error_response(SettingsPatchError::single(SettingDiagnostic::new("view", SettingsErrorCode::SettingInvalid, format!("invalid view parameter '{other}' (expected all, values, or schema)"))), None),
    };
    let _ = prefix;
    let auth_ref = auth.as_ref().map(|e| &e.0);
    let vn = match view {
        SettingsCacheView::All => "all",
        SettingsCacheView::Values => "values",
        SettingsCacheView::Raw => "raw",
        SettingsCacheView::Schema => "schema",
    };
    let prep = match crate::rev_table::precheck_settings_view(&s, (&method, &headers, auth_ref), vn).await {
        Ok(Ok(p)) => p,
        Ok(Err(not_mod)) => return not_mod,
        Err(e) => return internal_settings_error(e.1),
    };
    match load_cached_settings_payload(&s, view, enc).await {
        Ok(Ok((hit, _))) => prep.into_encoded_response(&s.cfg, (&method, &headers, auth_ref), hit.payload),
        Ok(Err(err)) => patch_error_response(err, None),
        Err(e) => internal_settings_error(e.1),
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RawSettingsResponse {
    file: SettingsFileView,
    toml: String,
}

/// `GET /api/settings/raw` — returns the read-only comment-preserving user `config.toml` preview
/// with every secret value replaced server-side by `"[REDACTED]"` (`specs/workbench.md` §3.4).
pub(crate) async fn handle_get_settings_raw(
    State(s): State<AppState>, method: axum::http::Method, headers: HeaderMap,
    auth: Option<Extension<crate::auth::AuthContext>>,
) -> Response {
    let caller = match resolve_http_caller(&headers) {
        Ok(c) => c,
        Err(e) => {
            let code = if e.0 == StatusCode::FORBIDDEN {
                SettingsErrorCode::Forbidden
            } else {
                SettingsErrorCode::SettingInvalid
            };
            return patch_error_response(
                SettingsPatchError::single(SettingDiagnostic::new("", code, e.1)),
                None,
            );
        }
    };
    if is_settings_request_tainted(&s, &headers) {
        return patch_error_response(
            SettingsPatchError::forbidden(
                "",
                "untrusted/tainted request cannot inspect raw user config.toml",
            ),
            None,
        );
    }
    let act = s.active.borrow().clone();
    if let Err(e) = crate::api::require_ui_roster_admin(&s.cfg, &act.store, false, &caller) {
        if e.0 != StatusCode::FORBIDDEN
            && caller.principal.trim() == DEFAULT_HUMAN_PRINCIPAL
            && is_direct_human_caller(&caller, &headers)
        {
            if let Some(syntax_err) = probe_user_config_syntax_error(&s.cfg) {
                return patch_error_response(syntax_err, None);
            }
        }
        return patch_error_response(SettingsPatchError::forbidden("", e.1), None);
    }

    match load_cached_settings_payload(&s, crate::services::SettingsCacheView::Raw, |_, _, ctx| {
        let toml = redact_user_config_toml(&ctx.raw_content, &ctx.catalog)?;
        let path = ctx.paths.user_path.as_ref().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
        let resp = RawSettingsResponse {
            file: SettingsFileView { path, exists: ctx.exists, writable: ctx.writable, base_hash: ctx.base_hash.clone(), override_count: ctx.provenance.user_override_count(&ctx.user_json) },
            toml,
        };
        crate::tasks_cache::encode_json_payload(&resp)
            .map_err(|e| SettingsPatchError::single(SettingDiagnostic::new("", SettingsErrorCode::ConfigReadOnly, e.1)))
    }).await {
        Ok(Ok((hit, sid))) => crate::services::settings_private_etag_response(&s.cfg, &method, &headers, auth.as_ref().map(|e| &e.0), "settings-raw", &sid, hit),
        Ok(Err(err)) => patch_error_response(err, None),
        Err(api_err) => internal_settings_error(api_err.1),
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SettingsPatchResponse {
    ok: bool,
    client_op_id: String,
    changed_paths: Vec<String>,
    wrote: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    validated_only: bool,
    #[serde(flatten)]
    snapshot: SettingsSnapshot,
}

/// Returns `true` for purely browser-side UI preferences (theme, color scheme, density, contrast,
/// keyboard shortcuts) that do not alter server-side plugin discovery, skills, or OOP plugin
/// configs. `PATCH /api/settings` still persists `config.toml` and emits `config.updated` for live
/// cross-tab SSE sync, while skipping expensive plugin rescan/reconcile round-trips.
fn is_browser_only_ui_setting(path: &str) -> bool {
    matches!(
        path,
        "ui.theme"
            | "ui.color_scheme"
            | "ui.density"
            | "ui.contrast"
            | "ui.logo_fg"
            | "ui.logo_bg"
            | "ui.logo_accent"
    ) || path == "ui.shortcuts"
        || path.starts_with("ui.shortcuts.")
}

/// Normalizes valid `#RGB` / `#RRGGBB` `ui.logo_{fg,bg,accent}` patch values to canonical
/// lowercase `#rrggbb` before applying so equivalent spellings (e.g. `#FAFAF9`) collapse cleanly
/// against the default. Invalid values pass through so `patch_user_config_toml` preserves error
/// priority (`ConfigChanged` / `SettingLocked` / `ConfigReadOnly` before `SettingInvalid`).
fn normalize_logo_patch_ops(ops: &mut [SettingsPatchOp]) {
    for op in ops {
        if let SettingsPatchOp::Set { path, value } = op {
            if matches!(path.as_str(), "ui.logo_fg" | "ui.logo_bg" | "ui.logo_accent") {
                if let Some(canon) = value
                    .as_str()
                    .and_then(|raw| crate::logo::HexColor::parse(raw).ok())
                {
                    *value = Value::String(canon.to_hex());
                }
            }
        }
    }
}

/// `PATCH /api/settings` — atomically validates and applies 1..=64 `set`/`unset` operations to
/// the sparse user `config.toml` via [`patch_user_config_toml`], enforcing CSRF, taint, RBAC,
/// `baseHash` CAS, `env`/`cli`/pinned locks, secret opacity, reversible `pendingRestartKeys`, and
/// live zero-restart `config/reload` propagation (`specs/workbench.md` §3.3).
pub(crate) async fn handle_patch_settings(
    State(s): State<AppState>,
    trusted_proxy: Option<Extension<crate::auth::TrustedProxy>>,
    auth_ctx: Option<Extension<crate::auth::AuthContext>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let is_trusted_proxy = trusted_proxy.is_some_and(|Extension(tp)| tp.0);
    if let Err(err) = verify_mutation_csrf(
        &s.cfg,
        &headers,
        is_trusted_proxy,
        auth_ctx.as_ref().map(|Extension(c)| c),
    ) {
        return patch_error_response(err, None);
    }
    let caller = match resolve_http_caller(&headers) {
        Ok(c) => c,
        Err(e) => {
            let code = if e.0 == StatusCode::FORBIDDEN {
                SettingsErrorCode::Forbidden
            } else {
                SettingsErrorCode::SettingInvalid
            };
            return patch_error_response(
                SettingsPatchError::single(SettingDiagnostic::new("", code, e.1)),
                None,
            );
        }
    };
    let untrusted = is_settings_request_tainted(&s, &headers);
    if untrusted {
        return patch_error_response(
            SettingsPatchError::forbidden(
                "",
                "permission denied: tainted or untrusted caller cannot mutate settings",
            ),
            None,
        );
    }
    let allow_secret_writes = is_direct_human_caller(&caller, &headers);
    let act = s.active.borrow().clone();
    if let Err(e) = crate::api::require_ui_roster_admin(&s.cfg, &act.store, untrusted, &caller) {
        if e.0 != StatusCode::FORBIDDEN
            && caller.principal.trim() == DEFAULT_HUMAN_PRINCIPAL
            && allow_secret_writes
        {
            if let Some(syntax_err) = probe_user_config_syntax_error(&s.cfg) {
                return patch_error_response(syntax_err, None);
            }
        }
        return patch_error_response(SettingsPatchError::forbidden("", e.1), None);
    }

    if body.len() > MAX_USER_CONFIG_BYTES {
        return patch_error_response(
            SettingsPatchError::single(SettingDiagnostic::new(
                "",
                SettingsErrorCode::SettingInvalid,
                format!("settings patch body exceeds maximum size ({MAX_USER_CONFIG_BYTES} bytes)"),
            )),
            None,
        );
    }

    let mut req: SettingsPatchRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => {
            return patch_error_response(
                SettingsPatchError::single(SettingDiagnostic::new(
                    "",
                    SettingsErrorCode::SettingInvalid,
                    format!("invalid settings patch JSON: {e}"),
                )),
                None,
            );
        }
    };
    normalize_logo_patch_ops(&mut req.ops);

    let cfg = s.cfg.clone();
    let host = Arc::clone(&s.plugin_host);
    let runtime = Arc::clone(&s.settings_state);
    let validate_only = req.validate_only;
    let mut mounted_store_paths: Vec<PathBuf> = vec![s.active.borrow().store_path.clone()];
    mounted_store_paths.extend(s.mounted.borrow().iter().map(|m| m.store_path.clone()));

    struct PatchWork {
        user_path: PathBuf,
        client_op_id: String,
        changed_paths: Vec<String>,
        wrote: bool,
        has_hot_changes: bool,
        snapshot: SettingsSnapshot,
    }

    let work_res = blocking(
        move || -> Result<Result<PatchWork, (SettingsPatchError, Option<SettingsSnapshot>)>, crate::server::ApiErr> {
            let ctx = match load_settings_context(&cfg, &host) {
                Ok(c) => c,
                Err(e) => return Ok(Err((e, None))),
            };
            // Ensure the server's immutable boot baseline is captured BEFORE applying any mutation.
            let boot = runtime.snapshot_and_extend(&ctx.catalog, &ctx.provenance);
            let Some(user_path) = ctx.paths.user_path.clone() else {
                return Ok(Err((
                    SettingsPatchError::read_only(
                        "user config.toml path is not configured on this server",
                    ),
                    None,
                )));
            };
            let validate_with_stores = |merged: &Value| -> Result<(), SettingDiagnostic> {
                validate_merged_settings(merged, Some(&user_path))?;
                if let Some(raw_auth_dir) = crate::settings::effective_config_auth_dir(
                    merged.get("ui"),
                    cfg.auth_dir.as_deref(),
                ) {
                    crate::auth::validate_auth_dir_outside_stores(
                        &raw_auth_dir,
                        mounted_store_paths.iter().map(PathBuf::as_path),
                    )
                    .map_err(|msg| {
                        SettingDiagnostic::new(
                            "ui.auth_dir",
                            SettingsErrorCode::SettingInvalid,
                            redact_secrets(&msg),
                        )
                    })?;
                }
                Ok(())
            };
            let opts = PatchOptions {
                protected_paths: &ctx.paths.protected_paths,
                allow_secret_writes,
                validate_merged: Some(&validate_with_stores),
            };
            let client_op_id = req.client_op_id.clone().unwrap_or_default();
            let outcome = match patch_user_config_toml(
                &user_path,
                &ctx.catalog,
                &ctx.provenance,
                &req,
                &opts,
            ) {
                Ok(o) => o,
                Err(err) => {
                    let fresh_snap = if err.code == SettingsErrorCode::ConfigChanged {
                        load_settings_context(&cfg, &host)
                            .ok()
                            .map(|fresh| snapshot_from_context(&cfg, &runtime, &fresh))
                    } else {
                        None
                    };
                    return Ok(Err((err, fresh_snap)));
                }
            };

            let snapshot = if validate_only {
                let candidate_prov = match build_settings_provenance(
                    &cfg,
                    &ctx.catalog,
                    &ctx.paths,
                    &outcome.candidate_user_config,
                ) {
                    Ok(p) => p,
                    Err(e) => return Ok(Err((e, None))),
                };
                build_settings_snapshot(SnapshotBuildParams {
                    user_config_path: &user_path,
                    exists: ctx.exists,
                    writable: ctx.writable,
                    base_hash: ctx.base_hash,
                    raw_user_config: &outcome.candidate_user_config,
                    allow_restart: cfg.allow_restart,
                    catalog: &ctx.catalog,
                    provenance: &candidate_prov,
                    boot: Some(&boot),
                })
            } else {
                match load_settings_context(&cfg, &host) {
                    Ok(after) => snapshot_from_context(&cfg, &runtime, &after),
                    Err(e) => return Ok(Err((e, None))),
                }
            };

            Ok(Ok(PatchWork {
                user_path,
                client_op_id,
                changed_paths: outcome.changed_paths,
                wrote: outcome.wrote,
                has_hot_changes: outcome.hot_reload_needed,
                snapshot,
            }))
        },
    )
    .await;

    let work = match work_res {
        Ok(Ok(w)) => w,
        Ok(Err((err, snap))) => return patch_error_response(err, snap),
        Err(api_err) => return internal_settings_error(api_err.1),
    };

    if !validate_only && work.wrote {
        s.settings_state.bump_generation();
        s.read_cache.invalidate_settings();
        s.read_cache.invalidate_mvp_plugins();
        let browser_only = !work.changed_paths.is_empty()
            && work
                .changed_paths
                .iter()
                .all(|p| is_browser_only_ui_setting(p));
        let user_path = work.user_path.clone();
        let store_for_sync = act.clone();
        let plugin_roots = s.cfg.plugin_roots.clone();
        let builtin_roots = s.cfg.builtin_plugin_roots.clone();
        let changed_for_evt = work.changed_paths.clone();
        let pending_for_evt = work.snapshot.pending_restart_keys.clone();
        let base_hash_for_evt = work.snapshot.file.base_hash.clone();
        if let Err(e) = blocking(move || {
            if !browser_only {
                if let Err(err) = crate::plugins::seed_and_list_plugins_with_builtins(
                    &store_for_sync.store,
                    Some(&user_path),
                    &plugin_roots,
                    &builtin_roots,
                ) {
                    eprintln!(
                        "[ui] seed_and_list_plugins_with_builtins (/api/settings): {}",
                        redact_secrets(&err)
                    );
                }
                crate::plugins::sync_patched_plugin_enables(&store_for_sync.store, &user_path, &changed_for_evt);
                if let Err(err) = crate::plugins::sync_plugin_skills_to_store(
                    &store_for_sync.store,
                    Some(&user_path),
                    &plugin_roots,
                    &builtin_roots,
                ) {
                    eprintln!(
                        "[ui] sync_plugin_skills_to_store (/api/settings): {}",
                        redact_secrets(&err)
                    );
                }
            }
            let saved_at_ms = epoch_now_ms();
            if let Err(err) = store_for_sync.store.emit_event(
                &caller,
                "config.updated",
                "ui",
                Some(json!({
                    "base_hash": base_hash_for_evt,
                    "changed_paths": changed_for_evt,
                    "pending_restart_keys": pending_for_evt,
                    "saved_at_ms": saved_at_ms,
                })),
            ) {
                eprintln!(
                    "[ui] emit_event config.updated (/api/settings): {}",
                    redact_secrets(&err.to_string())
                );
            }
            Ok(())
        })
        .await
        {
            eprintln!(
                "[ui] post-save sync task (/api/settings): {}",
                redact_secrets(&e.1)
            );
        }

        if !browser_only {
            s.plugin_bridge.invalidate_schemas(None);
            s.read_cache.invalidate_catalog();
            if work.has_hot_changes {
                match impromptu_speech2text::Speech2TextConfig::load_from_path(Some(&work.user_path)) {
                    Ok(next_s2t) => s.transcribe.update_config(next_s2t),
                    Err(err) => {
                        eprintln!(
                            "[ui] speech2text config reload (/api/settings, failing closed): {}",
                            redact_secrets(&err)
                        );
                        s.transcribe.update_config(impromptu_speech2text::Speech2TextConfig {
                            enabled: false,
                            ..Default::default()
                        });
                    }
                }
                if let Some(hooks) = act.store.hooks() {
                    if let Err(err) = hooks.reload_oop_configs(&work.user_path).await {
                        eprintln!(
                            "[ui] reload_oop_configs (/api/settings): {}",
                            redact_secrets(&err)
                        );
                    }
                }
                if let Some(ref reload) = s.cfg.plugin_reload {
                    let empty_cfgs = BTreeMap::new();
                    let empty_groups = BTreeMap::new();
                    if let Err(err) = reload
                        .0
                        .reload_from_config(
                            Some(&work.user_path),
                            &empty_cfgs,
                            &empty_groups,
                            Duration::from_secs(5),
                        )
                        .await
                    {
                        eprintln!(
                            "[ui] plugin_reload.reload_from_config (/api/settings): {}",
                            redact_secrets(&err)
                        );
                    }
                }
                if let Err(err) = s.plugin_host.reconcile_once().await {
                    eprintln!(
                        "[ui] plugin_host.reconcile_once (/api/settings): {}",
                        redact_secrets(&err)
                    );
                }
            }
            s.plugin_host.notify_reconcile();
            s.settings_state.bump_generation();
            s.read_cache.invalidate_settings();
            s.read_cache.invalidate_mvp_plugins();
        }
    }

    json_ok(
        StatusCode::OK,
        SettingsPatchResponse {
            ok: true,
            client_op_id: work.client_op_id,
            changed_paths: work.changed_paths,
            wrote: work.wrote,
            validated_only: validate_only,
            snapshot: work.snapshot,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::is_browser_only_ui_setting;

    #[test]
    fn browser_only_ui_settings_partition_appearance_from_server_and_plugin_keys() {
        for p in [
            "ui.theme",
            "ui.color_scheme",
            "ui.density",
            "ui.contrast",
            "ui.logo_fg",
            "ui.logo_bg",
            "ui.logo_accent",
            "ui.shortcuts",
            "ui.shortcuts.preset",
            "ui.shortcuts.bindings.\"workbench.view.chat\"",
        ] {
            assert!(is_browser_only_ui_setting(p), "expected browser-only: {p}");
        }
        for p in [
            "ui.port",
            "ui.bind",
            "ui.enabled",
            "ui.feedback.channel",
            "ui.feedback.script",
            "plugins.swarm.enabled",
            "plugins.paths",
            "models.default",
        ] {
            assert!(!is_browser_only_ui_setting(p), "expected non-browser-only: {p}");
        }
    }
}
