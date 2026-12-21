//! Declarative, leaf-mergeable `[flywheel]` configuration schema with strict boundary validation.

use impromptu_core::stack::merge_config_leaf_keys;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Component, Path};

pub const DEFAULT_REQUIRED_APPROVALS: u32 = 1;
pub const DEFAULT_STALE_TTL_SECS: u64 = 86_400;
pub const DEFAULT_TMP_GRACE_SECS: u64 = 300;
pub const DEFAULT_TMP_PREFIXES: &[&str] = &["/tmp/imp-task-", "/tmp/impromptu-task-"];

fn default_true() -> bool {
    true
}

fn default_required_approvals() -> u32 {
    DEFAULT_REQUIRED_APPROVALS
}

fn default_stale_ttl_secs() -> u64 {
    DEFAULT_STALE_TTL_SECS
}

fn default_tmp_grace_secs() -> u64 {
    DEFAULT_TMP_GRACE_SECS
}

fn default_tmp_prefixes() -> Vec<String> {
    DEFAULT_TMP_PREFIXES.iter().map(|s| (*s).to_string()).collect()
}

/// Isolated per-task workspace mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceMode {
    #[default]
    Worktree,
    Custom,
    None,
}

/// `[flywheel.workspace]` configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct WorkspaceFlywheelConfig {
    pub mode: WorkspaceMode,
    pub root: Option<String>,
    pub create_cmd: Option<Vec<String>>,
    pub status_cmd: Option<Vec<String>>,
    pub remove_cmd: Option<Vec<String>>,
    #[serde(default = "default_stale_ttl_secs")]
    pub stale_ttl_secs: u64,
}

impl Default for WorkspaceFlywheelConfig {
    fn default() -> Self {
        Self {
            mode: WorkspaceMode::Worktree,
            root: None,
            create_cmd: None,
            status_cmd: None,
            remove_cmd: None,
            stale_ttl_secs: DEFAULT_STALE_TTL_SECS,
        }
    }
}

/// `[flywheel.verify]` configuration.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct VerifyConfig {
    pub fast_cmd: Option<Vec<String>>,
    pub test_cmd: Option<Vec<String>>,
}

/// `[flywheel.landing]` configuration.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct LandingConfig {
    pub upload_draft_cmd: Option<Vec<String>>,
    pub submit_cmd: Option<Vec<String>>,
    pub verify_submitted_cmd: Option<Vec<String>>,
    pub eval_extract_cmd: Option<Vec<String>>,
}

/// `[flywheel.promotion]` configuration.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct PromotionConfig {
    pub dev_url: Option<String>,
    pub main_url: Option<String>,
    pub stage_dev_cmd: Option<Vec<String>>,
    pub promote_main_cmd: Option<Vec<String>>,
    pub rollback_cmd: Option<Vec<String>>,
}

/// `[flywheel.cleanup]` configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct CleanupConfig {
    #[serde(default = "default_true")]
    pub reap_ephemeral_workers: bool,
    pub agent_state_root: Option<String>,
    #[serde(default = "default_true")]
    pub remove_clean_workspaces: bool,
    #[serde(default = "default_true")]
    pub prune_tmp_dirs: bool,
    #[serde(default = "default_tmp_prefixes")]
    pub tmp_prefixes: Vec<String>,
    #[serde(default = "default_tmp_grace_secs")]
    pub tmp_grace_secs: u64,
    #[serde(default = "default_true")]
    pub preserve_dirty: bool,
}

impl Default for CleanupConfig {
    fn default() -> Self {
        Self {
            reap_ephemeral_workers: true,
            agent_state_root: None,
            remove_clean_workspaces: true,
            prune_tmp_dirs: true,
            tmp_prefixes: default_tmp_prefixes(),
            tmp_grace_secs: DEFAULT_TMP_GRACE_SECS,
            preserve_dirty: true,
        }
    }
}

/// Top-level `[flywheel]` configuration (leaf-mergeable across `[[stack]]` layers).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct FlywheelConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub show_in_chat: bool,
    #[serde(default = "default_true")]
    pub require_submitted_on_done: bool,
    pub require_dev_gate: Option<bool>,
    #[serde(default = "default_required_approvals")]
    pub default_required_approvals: u32,
    pub workspace: WorkspaceFlywheelConfig,
    pub verify: VerifyConfig,
    pub landing: LandingConfig,
    pub promotion: PromotionConfig,
    pub cleanup: CleanupConfig,
}

impl Default for FlywheelConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            show_in_chat: true,
            require_submitted_on_done: true,
            require_dev_gate: None,
            default_required_approvals: DEFAULT_REQUIRED_APPROVALS,
            workspace: WorkspaceFlywheelConfig::default(),
            verify: VerifyConfig::default(),
            landing: LandingConfig::default(),
            promotion: PromotionConfig::default(),
            cleanup: CleanupConfig::default(),
        }
    }
}

impl FlywheelConfig {
    /// Parses a single `[flywheel]` JSON/TOML value over [`Self::default`] via leaf-key merging.
    pub fn from_value(v: &Value) -> Result<Self, String> {
        if v.is_null() {
            return Ok(Self::default());
        }
        Self::from_merged_layers(&[v])
    }

    /// Merges ordered `[flywheel]` config layers (base -> downstream overlay -> user) using
    /// [`merge_config_leaf_keys`] so overriding one leaf preserves all sibling defaults.
    pub fn from_merged_layers(layers: &[&Value]) -> Result<Self, String> {
        let mut merged = serde_json::to_value(Self::default())
            .map_err(|e| format!("serialize flywheel defaults: {e}"))?;
        for layer in layers {
            if layer.is_null() {
                continue;
            }
            if !layer.is_object() {
                return Err("invalid [flywheel] config: expected a table/object".to_string());
            }
            merge_config_leaf_keys(&mut merged, layer);
        }
        let cfg: Self = serde_json::from_value(merged)
            .map_err(|e| format!("invalid [flywheel] config: {e}"))?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// Effective `require_dev_gate` boolean: defaults to `true` when `promotion.dev_url` is set,
    /// and `false` in generic single-server mode.
    pub fn effective_require_dev_gate(&self) -> bool {
        self.require_dev_gate.unwrap_or(self.promotion.dev_url.is_some())
    }

    /// Returns `true` when the dev gate must be enforced on repo-code tasks.
    pub fn should_enforce_dev_gate(&self) -> bool {
        self.effective_require_dev_gate() && self.promotion.dev_url.is_some()
    }

    /// Strictly validates all command arrays, URLs, roots, and scratch prefixes.
    pub fn validate(&self) -> Result<(), String> {
        if self.default_required_approvals > 10 {
            return Err("invalid flywheel.default_required_approvals: must be <= 10".to_string());
        }
        if let Some(ref root) = self.workspace.root {
            validate_safe_root_path("flywheel.workspace.root", root)?;
        }
        validate_opt_cmd("flywheel.workspace.create_cmd", self.workspace.create_cmd.as_ref())?;
        validate_opt_cmd("flywheel.workspace.status_cmd", self.workspace.status_cmd.as_ref())?;
        validate_opt_cmd("flywheel.workspace.remove_cmd", self.workspace.remove_cmd.as_ref())?;
        validate_opt_cmd("flywheel.verify.fast_cmd", self.verify.fast_cmd.as_ref())?;
        validate_opt_cmd("flywheel.verify.test_cmd", self.verify.test_cmd.as_ref())?;
        validate_opt_cmd(
            "flywheel.landing.upload_draft_cmd",
            self.landing.upload_draft_cmd.as_ref(),
        )?;
        validate_opt_cmd("flywheel.landing.submit_cmd", self.landing.submit_cmd.as_ref())?;
        validate_opt_cmd(
            "flywheel.landing.verify_submitted_cmd",
            self.landing.verify_submitted_cmd.as_ref(),
        )?;
        validate_opt_cmd(
            "flywheel.landing.eval_extract_cmd",
            self.landing.eval_extract_cmd.as_ref(),
        )?;
        validate_opt_http_url("flywheel.promotion.dev_url", self.promotion.dev_url.as_deref())?;
        validate_opt_http_url("flywheel.promotion.main_url", self.promotion.main_url.as_deref())?;
        validate_opt_cmd(
            "flywheel.promotion.stage_dev_cmd",
            self.promotion.stage_dev_cmd.as_ref(),
        )?;
        validate_opt_cmd(
            "flywheel.promotion.promote_main_cmd",
            self.promotion.promote_main_cmd.as_ref(),
        )?;
        validate_opt_cmd("flywheel.promotion.rollback_cmd", self.promotion.rollback_cmd.as_ref())?;
        if let Some(ref root) = self.cleanup.agent_state_root {
            validate_safe_root_path("flywheel.cleanup.agent_state_root", root)?;
        }
        for prefix in &self.cleanup.tmp_prefixes {
            validate_tmp_prefix(prefix)?;
        }
        Ok(())
    }
}

/// Strictly validates a task or workspace slug to `[A-Za-z0-9._-]+` with no traversal or leading dot.
pub fn sanitize_slug<'a>(field: &str, raw: &'a str) -> Result<&'a str, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || trimmed.starts_with('.')
        || trimmed.contains("..")
        || !trimmed.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(format!(
            "invalid {field} '{raw}': expected 1..=128 ASCII [A-Za-z0-9._-] characters without leading '.' or '..'"
        ));
    }
    Ok(trimmed)
}

fn validate_opt_cmd(field: &str, cmd: Option<&Vec<String>>) -> Result<(), String> {
    let Some(argv) = cmd else {
        return Ok(());
    };
    if argv.is_empty() || argv[0].trim().is_empty() {
        return Err(format!("invalid {field}: command argv must have a non-empty program name"));
    }
    for (idx, arg) in argv.iter().enumerate() {
        if arg.contains('\0') {
            return Err(format!("invalid {field}[{idx}]: must not contain NUL bytes"));
        }
    }
    Ok(())
}

fn validate_opt_http_url(field: &str, url: Option<&str>) -> Result<(), String> {
    let Some(raw) = url else {
        return Ok(());
    };
    let trimmed = raw.trim();
    let rest = trimmed.strip_prefix("http://").or_else(|| trimmed.strip_prefix("https://"));
    let host = rest
        .and_then(|r| r.split(&['/', '?', '#'][..]).next())
        .and_then(|authority| {
            // Strip optional `:port` (supporting bracketed IPv6 like `[::1]:7701`).
            if let Some(after_open) = authority.strip_prefix('[') {
                after_open.split(']').next()
            } else {
                authority.split(':').next()
            }
        })
        .unwrap_or("");
    if trimmed.is_empty()
        || rest.is_none()
        || host.is_empty()
        || trimmed.chars().any(char::is_whitespace)
    {
        return Err(format!(
            "invalid {field} '{raw}': expected an http:// or https:// URL with a non-empty host"
        ));
    }
    Ok(())
}

fn validate_safe_root_path(field: &str, raw: &str) -> Result<(), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(format!("invalid {field}: path must not be empty"));
    }
    let path = Path::new(trimmed);
    if !path.is_absolute() {
        return Err(format!("invalid {field} '{raw}': must be an absolute path"));
    }
    let mut normals = 0usize;
    for comp in path.components() {
        match comp {
            Component::ParentDir => {
                return Err(format!("invalid {field} '{raw}': must not contain '..'"));
            }
            Component::Normal(_) => normals += 1,
            _ => {}
        }
    }
    if normals < 2 {
        return Err(format!(
            "invalid {field} '{raw}': must be a dedicated subdirectory (depth >= 2), never '/' or a top-level system root like '/tmp' or '/home'"
        ));
    }
    if let Some(home) = std::env::var_os("HOME") {
        if Path::new(&home) == path {
            return Err(format!("invalid {field} '{raw}': must not be $HOME directly"));
        }
    }
    Ok(())
}

fn validate_tmp_prefix(raw: &str) -> Result<(), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') || trimmed.ends_with('/') {
        return Err(format!(
            "invalid flywheel.cleanup.tmp_prefixes entry '{raw}': expected an absolute directory-name prefix (e.g. '/tmp/imp-task-')"
        ));
    }
    let path = Path::new(trimmed);
    if !path.is_absolute() {
        return Err(format!(
            "invalid flywheel.cleanup.tmp_prefixes entry '{raw}': must be an absolute path"
        ));
    }
    let mut normals = 0usize;
    for comp in path.components() {
        match comp {
            Component::ParentDir | Component::CurDir => {
                return Err(format!(
                    "invalid flywheel.cleanup.tmp_prefixes entry '{raw}': must not contain '.' or '..'"
                ));
            }
            Component::Normal(_) => normals += 1,
            _ => {}
        }
    }
    if normals < 2 {
        return Err(format!(
            "invalid flywheel.cleanup.tmp_prefixes entry '{raw}': must include a parent directory and non-empty name prefix (e.g. '/tmp/imp-task-')"
        ));
    }
    Ok(())
}
