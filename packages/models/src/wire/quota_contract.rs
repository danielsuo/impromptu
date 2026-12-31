//! Canonical quota contract wire types re-exported from
//! [`impromptu_core::agent::models_wire::quota_contract`], plus the vendor-neutral
//! [`ProviderQuotaReport`] v1 metadata contract carried in `QuotaProfile.meta["provider_quota"]`.

pub use impromptu_core::agent::models_wire::quota_contract::*;

use impromptu_core::plugin::is_strict_https_url;
use impromptu_core::redact::redact_secrets;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Key inside [`QuotaProfile::meta`] carrying a serialized [`ProviderQuotaReport`].
pub const PROVIDER_QUOTA_META_KEY: &str = "provider_quota";

/// Key inside [`QuotaProfile::meta`] carrying an optional [`QuotaTabMeta`] descriptor.
pub const QUOTA_TAB_META_KEY: &str = "quota_tab";

/// Canonical `WidgetRegistry` slot prefix for provider-contributed Quota UI tab pages
/// (`"models.quota.tab"` or `"models.quota.tab:<provider_id>"`).
pub const QUOTA_TAB_WIDGET_SLOT_PREFIX: &str = "models.quota.tab";

/// Current schema version of [`ProviderQuotaReport`].
pub const PROVIDER_QUOTA_SCHEMA_VERSION: u32 = 1;

fn default_provider_quota_schema_version() -> u32 {
    PROVIDER_QUOTA_SCHEMA_VERSION
}

fn clean_text(raw: &str) -> String {
    let stripped: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    redact_secrets(stripped.trim())
}

fn clean_opt_text(raw: Option<String>) -> Option<String> {
    raw.map(|s| clean_text(&s)).filter(|s| !s.is_empty())
}

fn clean_finite_nonneg(v: Option<f64>) -> Option<f64> {
    v.filter(|x| x.is_finite() && *x >= 0.0)
}

fn clean_unit_fraction(v: Option<f64>) -> Option<f64> {
    v.filter(|x| x.is_finite()).map(|x| x.clamp(0.0, 1.0))
}

/// Probe/reporting state for a provider's native quota snapshot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProviderQuotaStatus {
    /// Live provider-quoted quota retrieved.
    #[default]
    Ok,
    /// Provider is available/authenticated, but exposes no standalone quota API.
    Unsupported,
    /// Quota is temporarily unavailable, offline, or empty for this account.
    Unavailable,
    /// Quota probe was rate-limited (HTTP 429); last-known buckets may still be attached.
    RateLimited,
    /// Credential expired or lacks required scope to read quota.
    AuthRequired,
    /// Quota probe failed; last-known buckets may still be attached.
    Error,
}

/// Native quoting style of a single [`ProviderQuotaBucket`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProviderQuotaBucketKind {
    /// Quoted natively as percentage consumed (e.g. `"42% used"`).
    PercentUsed,
    /// Quoted natively as percentage remaining (e.g. `"85% remaining"`, `"82% left"`).
    PercentRemaining,
    /// Quoted natively as a rate limit (e.g. `"58 / 60 RPM"`, `"940k / 1M TPM"`).
    RateLimit,
    /// Quoted natively as credits or currency balance/spend (e.g. `"120 credits"`, `"$14.20 / $50.00"`).
    Credits,
    /// Quoted natively in arbitrary provider units (e.g. tokens, requests, allocated units).
    Units,
    /// Explicitly unlimited, dynamic shared quota, or no static ceiling (no meter bar).
    Unmetered,
    /// Informational, disabled, or unavailable bucket status (no meter bar).
    #[default]
    Info,
}

/// One provider-native quota bucket, window, rate axis, or credit row.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ProviderQuotaBucket {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_ms: Option<i64>,
    pub kind: ProviderQuotaBucketKind,
    /// Exact human-readable figure as quoted by the provider (e.g. `"42% used"`, `"82% left"`).
    pub quoted_value: String,
    /// Optional secondary detail (e.g. `"18% used"`, `"$14.20 spent"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quoted_detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    /// Normalized consumed fraction in `0.0..=1.0` driving consistent warning/danger tone
    /// (`None` when unbounded, unmetered, or unavailable — never fabricated).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub used_fraction: Option<f64>,
    /// Optional visual fill fraction in `0.0..=1.0` overriding the polarity default
    /// (`1.0 - used_fraction` for [`ProviderQuotaBucketKind::PercentRemaining`], `used_fraction`
    /// otherwise).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meter_fraction: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset_at_ms: Option<i64>,
    /// Optional verbatim reset label when only a non-epoch timestamp string was reported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset_label: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
    /// True when this row reflects locally tracked usage rather than provider-reported quota.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub is_local_usage: bool,
}

impl ProviderQuotaBucket {
    /// Normalizes, sanitizes control characters, redacts secrets, and validates finite bounds.
    pub fn normalized(mut self) -> Result<Self, String> {
        self.id = clean_text(&self.id);
        if self.id.is_empty() {
            return Err("provider_quota bucket id must not be empty".into());
        }
        self.group = clean_opt_text(self.group);
        self.label = clean_text(&self.label);
        if self.label.is_empty() {
            self.label = self.id.clone();
        }
        self.window_label = clean_opt_text(self.window_label);
        self.window_ms = self.window_ms.filter(|&ms| ms > 0);
        self.quoted_value = clean_text(&self.quoted_value);
        if self.quoted_value.is_empty() {
            return Err(format!(
                "provider_quota bucket '{}' quoted_value must not be empty",
                self.id
            ));
        }
        self.quoted_detail = clean_opt_text(self.quoted_detail);
        self.value = clean_finite_nonneg(self.value);
        self.limit = clean_finite_nonneg(self.limit);
        self.unit = clean_opt_text(self.unit);
        self.used_fraction = clean_unit_fraction(self.used_fraction);
        self.meter_fraction = clean_unit_fraction(self.meter_fraction);
        if self.disabled
            || matches!(
                self.kind,
                ProviderQuotaBucketKind::Unmetered | ProviderQuotaBucketKind::Info
            )
        {
            self.used_fraction = None;
            self.meter_fraction = None;
        }
        self.reset_at_ms = self.reset_at_ms.filter(|&ms| ms > 0);
        self.reset_label = clean_opt_text(self.reset_label);
        Ok(self)
    }

    /// Visual meter fill fraction in `0.0..=1.0`, or `None` when no bounded bar should render.
    pub fn effective_meter_fraction(&self) -> Option<f64> {
        if self.disabled
            || matches!(
                self.kind,
                ProviderQuotaBucketKind::Unmetered | ProviderQuotaBucketKind::Info
            )
        {
            return None;
        }
        if let Some(m) = clean_unit_fraction(self.meter_fraction) {
            return Some(m);
        }
        let used = clean_unit_fraction(self.used_fraction)?;
        Some(match self.kind {
            ProviderQuotaBucketKind::PercentRemaining => (1.0 - used).clamp(0.0, 1.0),
            _ => used,
        })
    }
}

/// Vendor-neutral, data-driven provider quota snapshot stored in
/// `QuotaProfile.meta["provider_quota"]`.
///
/// Any registered provider plugin or downstream endpoint adapter may publish one or more
/// [`QuotaProfile`]s carrying this payload; `provider_id` is an open string identifier with no
/// closed enum, and profiles sharing `provider_id` merge into one provider card in the Quota UI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ProviderQuotaReport {
    #[serde(default = "default_provider_quota_schema_version")]
    pub schema_version: u32,
    pub provider_id: String,
    pub display_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sort_order: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
    pub status: ProviderQuotaStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_message: Option<String>,
    /// Timestamp (epoch ms) of the newest actual provider quota sample (`None` if never sampled).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub as_of_ms: Option<i64>,
    /// Timestamp (epoch ms) when the collector last probed this provider.
    pub checked_at_ms: i64,
    #[serde(default)]
    pub buckets: Vec<ProviderQuotaBucket>,
}

impl Default for ProviderQuotaReport {
    fn default() -> Self {
        Self {
            schema_version: PROVIDER_QUOTA_SCHEMA_VERSION,
            provider_id: String::new(),
            display_name: String::new(),
            sort_order: None,
            plan_label: None,
            auth_label: None,
            source_label: None,
            source_url: None,
            status: ProviderQuotaStatus::Ok,
            status_message: None,
            as_of_ms: None,
            checked_at_ms: 0,
            buckets: Vec::new(),
        }
    }
}

impl ProviderQuotaReport {
    /// Normalizes, sanitizes, and validates this report before persisting into `QuotaProfile.meta`.
    pub fn normalized(mut self) -> Result<Self, String> {
        if self.schema_version == 0 {
            self.schema_version = PROVIDER_QUOTA_SCHEMA_VERSION;
        }
        self.provider_id = clean_text(&self.provider_id);
        if self.provider_id.is_empty() {
            return Err("provider_quota provider_id must not be empty".into());
        }
        self.display_name = clean_text(&self.display_name);
        if self.display_name.is_empty() {
            self.display_name = self.provider_id.clone();
        }
        self.plan_label = clean_opt_text(self.plan_label);
        self.auth_label = clean_opt_text(self.auth_label);
        self.source_label = clean_opt_text(self.source_label);
        self.source_url = self
            .source_url
            .map(|u| u.trim().to_string())
            .filter(|u| is_strict_https_url(u));
        self.status_message = clean_opt_text(self.status_message);
        self.as_of_ms = self.as_of_ms.filter(|&ms| ms > 0);
        if self.checked_at_ms < 0 {
            return Err("provider_quota checked_at_ms must be non-negative".into());
        }
        let mut clean_buckets = Vec::with_capacity(self.buckets.len());
        for b in self.buckets {
            clean_buckets.push(b.normalized()?);
        }
        self.buckets = clean_buckets;
        Ok(self)
    }

    /// Serializes the normalized report into `profile.meta["provider_quota"]`.
    pub fn attach_to_profile(&self, profile: &mut QuotaProfile) -> Result<(), String> {
        let clean = self.clone().normalized()?;
        let val = serde_json::to_value(&clean).map_err(|e| e.to_string())?;
        match &mut profile.meta {
            Some(Value::Object(m)) => {
                m.insert(PROVIDER_QUOTA_META_KEY.to_string(), val);
            }
            Some(_) => return Err("quota_profile meta must be a JSON object".into()),
            None => {
                let mut map = Map::new();
                map.insert(PROVIDER_QUOTA_META_KEY.to_string(), val);
                profile.meta = Some(Value::Object(map));
            }
        }
        Ok(())
    }

    /// Extracts and normalizes `profile.meta["provider_quota"]` when present.
    pub fn from_profile(profile: &QuotaProfile) -> Result<Option<Self>, String> {
        let Some(raw) = profile
            .meta
            .as_ref()
            .and_then(Value::as_object)
            .and_then(|m| m.get(PROVIDER_QUOTA_META_KEY))
        else {
            return Ok(None);
        };
        let parsed: Self = serde_json::from_value(raw.clone())
            .map_err(|e| format!("decode {PROVIDER_QUOTA_META_KEY}: {e}"))?;
        parsed.normalized().map(Some)
    }
}

fn check_quota_tab_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.is_empty() || bytes.len() > 48 {
        return false;
    }
    if matches!(id, "__proto__" | "constructor" | "prototype") {
        return false;
    }
    (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes[1..]
            .iter()
            .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn is_valid_widget_kind(kind: &str) -> bool {
    let Some((plugin, name)) = kind.split_once('.') else {
        return false;
    };
    if name.contains('.') {
        return false;
    }
    let valid_seg = |s: &str, max_len: usize| -> bool {
        let b = s.as_bytes();
        !b.is_empty()
            && b.len() <= max_len
            && !matches!(s, "__proto__" | "constructor" | "prototype")
            && b[0].is_ascii_lowercase()
            && b[1..]
                .iter()
                .all(|&c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-' || c == b'_')
    };
    valid_seg(plugin, 32) && valid_seg(name, 48)
}

/// Optional provider-owned Quota UI tab descriptor stored in `QuotaProfile.meta["quota_tab"]`.
///
/// Allows any provider plugin or adapter to claim a dedicated tab on the Quota page (grouping
/// shared-slot or provider-native profiles under one `id`, setting its `label` and `sort_order`,
/// and optionally pointing to a custom `WidgetRegistry` widget `<plugin>.<name>` mounted lazily on
/// tab activation).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct QuotaTabMeta {
    pub id: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sort_order: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub widget: Option<String>,
}

impl QuotaTabMeta {
    /// Normalizes, sanitizes, and validates this tab descriptor before attaching to `QuotaProfile.meta`.
    pub fn normalized(mut self) -> Result<Self, String> {
        self.id = clean_text(&self.id).to_ascii_lowercase();
        if !check_quota_tab_id(&self.id) {
            return Err(format!("quota_tab id '{}' is invalid", self.id));
        }
        self.label = clean_text(&self.label);
        if self.label.is_empty() {
            self.label = self.id.clone();
        }
        self.widget = match clean_opt_text(self.widget) {
            Some(w) => {
                if !is_valid_widget_kind(&w) {
                    return Err(format!("quota_tab widget '{w}' is invalid"));
                }
                if matches!(w.as_str(), "models.quota" | "models.quota_pill" | "models.quota_detail") {
                    return Err(format!("quota_tab widget '{w}' cannot self-recurse into models quota chrome"));
                }
                Some(w)
            }
            None => None,
        };
        Ok(self)
    }

    /// Serializes the normalized descriptor into `profile.meta["quota_tab"]`.
    pub fn attach_to_profile(&self, profile: &mut QuotaProfile) -> Result<(), String> {
        let clean = self.clone().normalized()?;
        let val = serde_json::to_value(&clean).map_err(|e| e.to_string())?;
        match &mut profile.meta {
            Some(Value::Object(m)) => {
                m.insert(QUOTA_TAB_META_KEY.to_string(), val);
            }
            Some(_) => return Err("quota_profile meta must be a JSON object".into()),
            None => {
                let mut map = Map::new();
                map.insert(QUOTA_TAB_META_KEY.to_string(), val);
                profile.meta = Some(Value::Object(map));
            }
        }
        Ok(())
    }

    /// Extracts and normalizes `profile.meta["quota_tab"]` when present.
    pub fn from_profile(profile: &QuotaProfile) -> Result<Option<Self>, String> {
        let Some(raw) = profile
            .meta
            .as_ref()
            .and_then(Value::as_object)
            .and_then(|m| m.get(QUOTA_TAB_META_KEY))
        else {
            return Ok(None);
        };
        let parsed: Self = serde_json::from_value(raw.clone())
            .map_err(|e| format!("decode {QUOTA_TAB_META_KEY}: {e}"))?;
        parsed.normalized().map(Some)
    }
}
