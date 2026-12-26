//! Strict env/file-only configuration loading (zero secrets accepted in `argv`).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::File;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::str::FromStr;
use std::time::Duration;

use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine as _;
use clap::Parser;
use ipnet::IpNet;
use zeroize::Zeroizing;

use crate::apns::{ApnsConfig, DEFAULT_APNS_PROD_URL, DEFAULT_APNS_SANDBOX_URL};
use crate::attestation::AttestationMode;
use crate::fcm::{FcmConfig, DEFAULT_FCM_BASE_URL};
use crate::limits::LimitsConfig;
use crate::token::{is_valid_kid, KeyRing, MAX_TOKEN_TTL_SECS};
use crate::wire::is_valid_app_id;

const DEFAULT_BIND: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8080);
const DEFAULT_APP_ID: &str = "is.suo.impromptu";
const DEFAULT_UPSTREAM_TIMEOUT_MS: u64 = 10_000;
const MAX_UPSTREAM_TIMEOUT_MS: u64 = 60_000;
const DEFAULT_LOG_INTERVAL_SECS: u64 = 60;
const MAX_LOG_INTERVAL_SECS: u64 = 86_400;
const MAX_SECRET_FILE_BYTES: u64 = 64 * 1024;

/// Non-secret CLI flags for `imp-push-relay`.
///
/// All keys and credentials are loaded strictly from `IMP_RELAY_*` environment
/// variables or `IMP_RELAY_*_FILE` paths so secrets never appear in `argv`.
#[derive(Debug, Clone, Parser, PartialEq, Eq)]
#[command(
    name = "imp-push-relay",
    about = "Stateless, zero-database E2EE push relay for APNs HTTP/2 and FCM HTTP v1"
)]
pub struct CliArgs {
    /// Override `IMP_RELAY_BIND` listen address (host:port).
    #[arg(long)]
    pub bind: Option<SocketAddr>,
    /// Override `IMP_RELAY_METRICS_BIND` listen address for `GET /metrics`.
    #[arg(long)]
    pub metrics_bind: Option<SocketAddr>,
    /// Validate configuration and exit without binding sockets.
    #[arg(long)]
    pub check_config: bool,
}

/// Configuration validation error (never echoes raw secret values).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError(String);

impl ConfigError {
    pub(crate) fn new(msg: impl Into<String>) -> Self {
        Self(msg.into())
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConfigError {}

/// Complete runtime configuration for [`crate::RelayState`].
#[derive(Debug, Clone)]
pub struct RelayConfig {
    pub bind: SocketAddr,
    pub metrics_bind: Option<SocketAddr>,
    pub keyring: KeyRing,
    pub token_ttl_secs: i64,
    pub allowed_app_ids: BTreeSet<String>,
    pub trusted_proxies: Vec<IpNet>,
    pub attestation_mode: AttestationMode,
    pub apns: Option<ApnsConfig>,
    pub fcm: Option<FcmConfig>,
    pub limits: LimitsConfig,
    pub upstream_timeout: Duration,
    pub log_interval: Duration,
}

impl RelayConfig {
    /// Validates all cross-field invariants on this configuration.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if !(1..=MAX_TOKEN_TTL_SECS).contains(&self.token_ttl_secs) {
            return Err(ConfigError::new(format!(
                "token_ttl_secs must be in 1..={MAX_TOKEN_TTL_SECS}"
            )));
        }
        if self.allowed_app_ids.is_empty() {
            return Err(ConfigError::new(
                "allowed_app_ids must contain at least one app ID",
            ));
        }
        for app_id in &self.allowed_app_ids {
            if !is_valid_app_id(app_id) {
                return Err(ConfigError::new(
                    "allowed_app_ids contains an invalid app ID",
                ));
            }
        }
        self.limits.validate().map_err(ConfigError::new)?;
        if self.upstream_timeout.is_zero() {
            return Err(ConfigError::new("upstream_timeout must be > 0"));
        }
        if let Some(mb) = self.metrics_bind {
            if mb == self.bind && mb.port() != 0 {
                return Err(ConfigError::new(
                    "metrics_bind must differ from public bind address",
                ));
            }
        }
        Ok(())
    }

    /// Loads configuration from process `IMP_RELAY_*` environment variables and secret files.
    pub fn from_env() -> Result<Self, ConfigError> {
        struct ZeroizingEnvMap(BTreeMap<String, String>);
        impl Drop for ZeroizingEnvMap {
            fn drop(&mut self) {
                for val in self.0.values_mut() {
                    zeroize::Zeroize::zeroize(val);
                }
            }
        }

        let mut map = ZeroizingEnvMap(BTreeMap::new());
        for (k, v) in std::env::vars_os() {
            let Some(key) = k.to_str() else {
                continue;
            };
            if !key.starts_with("IMP_RELAY_") {
                continue;
            }
            let val = v
                .into_string()
                .map_err(|_| ConfigError::new(format!("{key} must be valid UTF-8")))?;
            let _ = map.0.insert(key.to_string(), val).map(Zeroizing::new);
        }
        Self::from_env_map(&map.0)
    }

    /// Loads and strictly validates configuration from an explicit environment map.
    ///
    /// Upstream URLs loaded from the environment always require `https://`, and at
    /// least one of APNs or FCM must be configured.
    pub fn from_env_map(env: &BTreeMap<String, String>) -> Result<Self, ConfigError> {
        let bind = parse_opt::<SocketAddr>(env, "IMP_RELAY_BIND")?.unwrap_or(DEFAULT_BIND);
        let metrics_bind = parse_opt::<SocketAddr>(env, "IMP_RELAY_METRICS_BIND")?;

        let raw_keys = read_secret(env, "IMP_RELAY_SEALING_KEYS", "IMP_RELAY_SEALING_KEYS_FILE")?
            .ok_or_else(|| {
            ConfigError::new("set IMP_RELAY_SEALING_KEYS or IMP_RELAY_SEALING_KEYS_FILE")
        })?;
        let active_kid = get_nonempty(env, "IMP_RELAY_ACTIVE_KID")?;
        let keyring = parse_keyring(raw_keys.as_str(), active_kid)?;

        let token_ttl_secs =
            parse_opt::<i64>(env, "IMP_RELAY_TOKEN_TTL_SECS")?.unwrap_or(MAX_TOKEN_TTL_SECS);
        let allowed_app_ids = parse_app_ids(get_nonempty(env, "IMP_RELAY_ALLOWED_APP_IDS")?)?;
        let trusted_proxies =
            parse_trusted_proxies(get_nonempty(env, "IMP_RELAY_TRUSTED_PROXIES")?)?;
        let attestation_mode = match get_nonempty(env, "IMP_RELAY_ATTESTATION_MODE")? {
            None | Some("optional") => AttestationMode::Optional,
            Some("required") => AttestationMode::Required,
            Some(_) => {
                return Err(ConfigError::new(
                    "IMP_RELAY_ATTESTATION_MODE must be 'optional' or 'required'",
                ));
            }
        };

        let apns = load_apns(env)?;
        let fcm = load_fcm(env)?;
        if apns.is_none() && fcm.is_none() {
            return Err(ConfigError::new(
                "at least one upstream provider (APNs or FCM) must be configured",
            ));
        }

        let defaults = LimitsConfig::default();
        let limits = LimitsConfig {
            route_burst_per_min: parse_opt(env, "IMP_RELAY_ROUTE_BURST_PER_MIN")?
                .unwrap_or(defaults.route_burst_per_min),
            route_daily_limit: parse_opt(env, "IMP_RELAY_ROUTE_DAILY_LIMIT")?
                .unwrap_or(defaults.route_daily_limit),
            route_silent_per_hour: parse_opt(env, "IMP_RELAY_ROUTE_SILENT_PER_HOUR")?
                .unwrap_or(defaults.route_silent_per_hour),
            ip_per_min: parse_opt(env, "IMP_RELAY_IP_PER_MIN")?.unwrap_or(defaults.ip_per_min),
            max_tombstones: parse_opt(env, "IMP_RELAY_MAX_TOMBSTONES")?
                .unwrap_or(defaults.max_tombstones),
            max_route_buckets: parse_opt(env, "IMP_RELAY_MAX_ROUTE_BUCKETS")?
                .unwrap_or(defaults.max_route_buckets),
            max_ip_buckets: parse_opt(env, "IMP_RELAY_MAX_IP_BUCKETS")?
                .unwrap_or(defaults.max_ip_buckets),
        };

        let timeout_ms = parse_opt::<u64>(env, "IMP_RELAY_UPSTREAM_TIMEOUT_MS")?
            .unwrap_or(DEFAULT_UPSTREAM_TIMEOUT_MS);
        if !(1..=MAX_UPSTREAM_TIMEOUT_MS).contains(&timeout_ms) {
            return Err(ConfigError::new(format!(
                "IMP_RELAY_UPSTREAM_TIMEOUT_MS must be in 1..={MAX_UPSTREAM_TIMEOUT_MS}"
            )));
        }
        let log_interval_secs = parse_opt::<u64>(env, "IMP_RELAY_LOG_INTERVAL_SECS")?
            .unwrap_or(DEFAULT_LOG_INTERVAL_SECS);
        if log_interval_secs > MAX_LOG_INTERVAL_SECS {
            return Err(ConfigError::new(format!(
                "IMP_RELAY_LOG_INTERVAL_SECS must be in 0..={MAX_LOG_INTERVAL_SECS}"
            )));
        }

        let cfg = Self {
            bind,
            metrics_bind,
            keyring,
            token_ttl_secs,
            allowed_app_ids,
            trusted_proxies,
            attestation_mode,
            apns,
            fcm,
            limits,
            upstream_timeout: Duration::from_millis(timeout_ms),
            log_interval: Duration::from_secs(log_interval_secs),
        };
        cfg.validate()?;
        Ok(cfg)
    }

    /// Applies non-secret CLI overrides and re-validates.
    pub fn apply_cli(&mut self, cli: &CliArgs) -> Result<(), ConfigError> {
        if let Some(bind) = cli.bind {
            self.bind = bind;
        }
        if let Some(metrics_bind) = cli.metrics_bind {
            self.metrics_bind = Some(metrics_bind);
        }
        self.validate()
    }
}

fn get_nonempty<'a>(
    env: &'a BTreeMap<String, String>,
    key: &str,
) -> Result<Option<&'a str>, ConfigError> {
    match env.get(key) {
        None => Ok(None),
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                Err(ConfigError::new(format!(
                    "{key} must not be empty when set"
                )))
            } else {
                Ok(Some(trimmed))
            }
        }
    }
}

fn parse_opt<T: FromStr>(
    env: &BTreeMap<String, String>,
    key: &str,
) -> Result<Option<T>, ConfigError> {
    let Some(raw) = get_nonempty(env, key)? else {
        return Ok(None);
    };
    raw.parse::<T>()
        .map(Some)
        .map_err(|_| ConfigError::new(format!("invalid value for {key}")))
}

fn read_secret(
    env: &BTreeMap<String, String>,
    var: &str,
    file_var: &str,
) -> Result<Option<Zeroizing<String>>, ConfigError> {
    let has_inline = env.contains_key(var);
    let has_file = env.contains_key(file_var);
    if has_inline && has_file {
        return Err(ConfigError::new(format!(
            "set only one of {var} or {file_var}, not both"
        )));
    }
    if has_inline {
        let val =
            get_nonempty(env, var)?.ok_or_else(|| ConfigError::new(format!("{var} empty")))?;
        return Ok(Some(Zeroizing::new(val.to_string())));
    }
    if has_file {
        let path = get_nonempty(env, file_var)?
            .ok_or_else(|| ConfigError::new(format!("{file_var} empty")))?;
        let file = File::open(path)
            .map_err(|_| ConfigError::new(format!("failed to open secret file from {file_var}")))?;
        let mut buf = Zeroizing::new(Vec::new());
        file.take(MAX_SECRET_FILE_BYTES + 1)
            .read_to_end(buf.as_mut())
            .map_err(|_| ConfigError::new(format!("failed to read secret file from {file_var}")))?;
        if buf.len() as u64 > MAX_SECRET_FILE_BYTES {
            return Err(ConfigError::new(format!(
                "secret file from {file_var} exceeds {MAX_SECRET_FILE_BYTES} bytes"
            )));
        }
        let text = std::str::from_utf8(buf.as_slice())
            .map_err(|_| ConfigError::new(format!("secret file from {file_var} is not UTF-8")))?;
        if text.trim().is_empty() {
            return Err(ConfigError::new(format!(
                "secret file from {file_var} is empty"
            )));
        }
        return Ok(Some(Zeroizing::new(text.to_string())));
    }
    Ok(None)
}

fn decode_key_32(raw: &str) -> Result<[u8; 32], ConfigError> {
    if raw.len() == 64 && raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        let bytes = Zeroizing::new(
            hex::decode(raw).map_err(|_| ConfigError::new("invalid hex sealing key"))?,
        );
        return bytes
            .as_slice()
            .try_into()
            .map_err(|_| ConfigError::new("sealing key must be exactly 32 bytes"));
    }
    for engine in [&URL_SAFE_NO_PAD, &URL_SAFE, &STANDARD_NO_PAD, &STANDARD] {
        if let Ok(decoded) = engine.decode(raw.as_bytes()) {
            let bytes = Zeroizing::new(decoded);
            if let Ok(arr) = <[u8; 32]>::try_from(bytes.as_slice()) {
                return Ok(arr);
            }
            return Err(ConfigError::new("sealing key must decode to 32 bytes"));
        }
    }
    Err(ConfigError::new(
        "sealing key must be 64-char hex or base64-encoded 32 bytes",
    ))
}

fn parse_keyring(raw: &str, active_kid: Option<&str>) -> Result<KeyRing, ConfigError> {
    let mut entries: Vec<(String, Zeroizing<[u8; 32]>)> = Vec::new();
    for part in raw.split([',', '\n']) {
        let item = part.trim();
        if item.is_empty() {
            continue;
        }
        let (kid, key_str) = item
            .split_once(':')
            .ok_or_else(|| ConfigError::new("sealing keys must use '<kid>:<key>' entries"))?;
        let kid = kid.trim();
        if !is_valid_kid(kid) {
            return Err(ConfigError::new(
                "sealing key id must be 1..=32 ASCII [A-Za-z0-9_-] characters",
            ));
        }
        let key = Zeroizing::new(decode_key_32(key_str.trim())?);
        entries.push((kid.to_string(), key));
    }
    if entries.is_empty() {
        return Err(ConfigError::new(
            "sealing keyring must contain at least one '<kid>:<key>' entry",
        ));
    }
    let active = match active_kid {
        Some(kid) => kid.to_string(),
        None if entries.len() == 1 => entries[0].0.clone(),
        None => {
            return Err(ConfigError::new(
                "IMP_RELAY_ACTIVE_KID is required when multiple sealing keys are configured",
            ));
        }
    };
    KeyRing::new(active, entries.iter().map(|(k, v)| (k.clone(), **v)))
        .map_err(|e| ConfigError::new(e.to_string()))
}

fn parse_app_ids(raw: Option<&str>) -> Result<BTreeSet<String>, ConfigError> {
    let Some(raw) = raw else {
        return Ok(BTreeSet::from([DEFAULT_APP_ID.to_string()]));
    };
    let mut out = BTreeSet::new();
    for part in raw.split(',') {
        let item = part.trim();
        if !is_valid_app_id(item) {
            return Err(ConfigError::new(
                "IMP_RELAY_ALLOWED_APP_IDS contains an invalid app ID",
            ));
        }
        out.insert(item.to_string());
    }
    Ok(out)
}

fn parse_trusted_proxies(raw: Option<&str>) -> Result<Vec<IpNet>, ConfigError> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for part in raw.split(',') {
        let item = part.trim();
        let net = if let Ok(cidr) = item.parse::<IpNet>() {
            cidr
        } else if let Ok(ip) = item.parse::<IpAddr>() {
            IpNet::from(ip)
        } else {
            return Err(ConfigError::new(
                "IMP_RELAY_TRUSTED_PROXIES contains an invalid IP or CIDR",
            ));
        };
        out.push(net);
    }
    Ok(out)
}

fn load_apns(env: &BTreeMap<String, String>) -> Result<Option<ApnsConfig>, ConfigError> {
    let key_id = get_nonempty(env, "IMP_RELAY_APNS_KEY_ID")?;
    let team_id = get_nonempty(env, "IMP_RELAY_APNS_TEAM_ID")?;
    let p8 = read_secret(env, "IMP_RELAY_APNS_P8", "IMP_RELAY_APNS_P8_FILE")?;
    let prod_url = get_nonempty(env, "IMP_RELAY_APNS_PROD_URL")?;
    let sandbox_url = get_nonempty(env, "IMP_RELAY_APNS_SANDBOX_URL")?;

    let any_set = key_id.is_some()
        || team_id.is_some()
        || p8.is_some()
        || prod_url.is_some()
        || sandbox_url.is_some();
    if !any_set {
        return Ok(None);
    }
    let (Some(key_id), Some(team_id), Some(p8)) = (key_id, team_id, p8) else {
        return Err(ConfigError::new(
            "APNs requires IMP_RELAY_APNS_KEY_ID, IMP_RELAY_APNS_TEAM_ID, and IMP_RELAY_APNS_P8(_FILE)",
        ));
    };
    ApnsConfig::from_pem(
        key_id,
        team_id,
        p8.as_str(),
        prod_url.unwrap_or(DEFAULT_APNS_PROD_URL),
        sandbox_url.unwrap_or(DEFAULT_APNS_SANDBOX_URL),
        false,
    )
    .map(Some)
}

fn load_fcm(env: &BTreeMap<String, String>) -> Result<Option<FcmConfig>, ConfigError> {
    let sa = read_secret(
        env,
        "IMP_RELAY_FCM_SERVICE_ACCOUNT_JSON",
        "IMP_RELAY_FCM_SERVICE_ACCOUNT_FILE",
    )?;
    let base_url = get_nonempty(env, "IMP_RELAY_FCM_BASE_URL")?;
    match (sa, base_url) {
        (None, None) => Ok(None),
        (None, Some(_)) => Err(ConfigError::new(
            "IMP_RELAY_FCM_BASE_URL requires IMP_RELAY_FCM_SERVICE_ACCOUNT_JSON or IMP_RELAY_FCM_SERVICE_ACCOUNT_FILE",
        )),
        (Some(sa), base) => {
            FcmConfig::from_service_account_json(sa.as_str(), base.unwrap_or(DEFAULT_FCM_BASE_URL), false)
                .map(Some)
        }
    }
}
