//! 3-tier secure secret storage (`OS Keychain` -> `0600` ChaCha20-Poly1305 AEAD local vault ->
//! read-only ambient env fallback), `DoorClass::OneWay` cross-plugin grant enforcement,
//! irreversible HMAC-SHA256 bucket fingerprinting, runtime literal redaction registration, and
//! scoped post-scrub child-env materialization.

use aes_gcm::{Aes256Gcm, Nonce as AesGcmNonce};
use base64::engine::general_purpose::{STANDARD as B64, URL_SAFE_NO_PAD as B64_URL};
use base64::Engine as _;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use crate::local_io::child::{
    is_forbidden_secret_env_name, is_valid_secret_env_name, scrub_std_child_env,
};
use impromptu_core::plugin::validate::is_valid_provider_home_name;
use impromptu_core::plugin::{
    validate_plugin_name, ManifestSetup, SetupSecretDecl, SetupValidateSpec,
};
use impromptu_core::redact::{
    redact_secrets, register_secret_literal, unregister_secret_literal,
    unregister_secret_literals_with_prefix, ScopedSecretEnv,
};
use impromptu_core::state::{
    epoch_now_ms, validate_member_id, Caller, CommitError, CommitOp, Precondition, StoreBackend,
    StoreBackendExt,
};
use impromptu_core::tool::DoorClass;
use p256::ecdh::diffie_hellman;
use p256::elliptic_curve::sec1::ToEncodedPoint as _;
use p256::{PublicKey, SecretKey};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use subtle::ConstantTimeEq as _;

/// Heap-allocated secret text buffer that automatically overwrites its bytes with zeros on drop.
pub type SecretInput = zeroize::Zeroizing<String>;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::hash::{Hash, Hasher};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

pub const KEYCHAIN_SERVICE: &str = "dev.impromptu.secrets";
pub const VAULT_FILENAME: &str = "secrets.vault";
pub const VAULT_KEY_FILENAME: &str = "secrets.key";
pub const SECRET_META_FILENAME: &str = "secrets.meta.json";

const VAULT_SCHEMA_VERSION: u32 = 1;
const VAULT_CIPHER: &str = "chacha20poly1305";
const KDF_HKDF_SHA256: &str = "hkdf-sha256";
const HKDF_INFO: &[u8] = b"impromptu.secrets.vault.v1";
const KEY_LEN: usize = 32;
const SALT_LEN: usize = 32;
const NONCE_LEN: usize = 12;
const MAX_SECRET_BYTES: usize = 16 * 1024;
const KEYCHAIN_TIMEOUT: Duration = Duration::from_secs(3);

type HmacSha256 = Hmac<Sha256>;

/// Typed `DoorClass::OneWay` confirmation token required before executing irreversible or
/// privilege-extending setup actions (cross-plugin secret grants, binary install/uninstall).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OneWayGate {
    pub door: DoorClass,
    pub confirmed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
}

impl OneWayGate {
    pub fn confirmed(actor: Option<String>) -> Self {
        Self { door: DoorClass::OneWay, confirmed: true, actor }
    }

    pub fn unconfirmed() -> Self {
        Self { door: DoorClass::OneWay, confirmed: false, actor: None }
    }

    pub fn require(&self, action: &str) -> Result<(), String> {
        if self.door != DoorClass::OneWay || !self.confirmed {
            return Err(format!(
                "E_ONE_WAY_CONFIRMATION_REQUIRED: action '{action}' is gated by DoorClass::OneWay and requires explicit user confirmation"
            ));
        }
        Ok(())
    }
}

/// Namespace of a stored secret entry (`global/<KEY>` vs `plugin:<id>/<KEY>`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", content = "plugin", rename_all = "snake_case")]
pub enum SecretScope {
    Global,
    Plugin(String),
}

impl SecretScope {
    pub fn validated(&self) -> Result<Self, String> {
        match self {
            Self::Global => Ok(Self::Global),
            Self::Plugin(raw) => Ok(Self::Plugin(validate_plugin_name(raw)?)),
        }
    }

    pub fn slot(&self, key: &str) -> Result<String, String> {
        let k = validate_secret_key(key)?;
        match self.validated()? {
            Self::Global => Ok(format!("global/{k}")),
            Self::Plugin(p) => Ok(format!("plugin:{p}/{k}")),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::Global => "global".into(),
            Self::Plugin(p) => format!("plugin:{p}"),
        }
    }
}

/// Storage tier backing a secret value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SecretBackend {
    Keychain,
    Vault,
    Environment,
}

impl SecretBackend {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Keychain => "keychain",
            Self::Vault => "vault",
            Self::Environment => "environment",
        }
    }
}

/// Isolated execution-domain scope for multi-runner vaults (`personal:<human_id>` vs.
/// `shared:<store_uid>`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum RunnerVaultScope {
    Personal(String),
    Shared(String),
}

impl RunnerVaultScope {
    pub fn personal(human_id: &str) -> Result<Self, String> {
        let lower = human_id.trim().to_ascii_lowercase();
        let id = lower.strip_prefix("human:").unwrap_or(&lower);
        let valid = validate_member_id(id)
            .map_err(|e| format!("invalid personal vault human_id '{human_id}': {e}"))?;
        Ok(Self::Personal(valid.to_string()))
    }

    pub fn shared(store_uid: &str) -> Result<Self, String> {
        let trimmed = store_uid.trim();
        if trimmed.is_empty()
            || trimmed.len() > 64
            || trimmed.contains("..")
            || !trimmed.as_bytes()[0].is_ascii_alphanumeric()
            || !trimmed
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
        {
            return Err(format!("invalid shared vault store_uid '{store_uid}'"));
        }
        Ok(Self::Shared(trimmed.to_string()))
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if let Some(id) = trimmed.strip_prefix("personal:") {
            Self::personal(id)
        } else if let Some(uid) = trimmed.strip_prefix("shared:") {
            Self::shared(uid)
        } else {
            Err(format!(
                "invalid runner vault scope '{raw}' (expected 'personal:<human_id>' or 'shared:<store_uid>')"
            ))
        }
    }

    pub fn validated(&self) -> Result<Self, String> {
        match self {
            Self::Personal(id) => Self::personal(id),
            Self::Shared(uid) => Self::shared(uid),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::Personal(id) => format!("personal:{id}"),
            Self::Shared(uid) => format!("shared:{uid}"),
        }
    }

    pub fn slot(&self, key: &str) -> Result<String, String> {
        let k = validate_secret_key(key)?;
        let clean = self.validated()?;
        Ok(format!("runner:{}/{k}", clean.label()))
    }

    fn vault_subdir_name(&self) -> Result<String, String> {
        match self.validated()? {
            Self::Personal(id) => Ok(format!("personal_{id}")),
            Self::Shared(uid) => Ok(format!("shared_{uid}")),
        }
    }
}

/// Write-only, plaintext-free metadata record for a stored secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SecretMetadata {
    pub key: String,
    pub scope: SecretScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner_scope: Option<RunnerVaultScope>,
    pub backend: SecretBackend,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_plugin: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub granted_plugins: BTreeSet<String>,
    /// Optional explicit peer allowlist mirrored from the owner plugin's `shared_with`; empty means
    /// any plugin may request access (still strictly gated by a `DoorClass::OneWay` grant).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub allowed_peers: BTreeSet<String>,
    /// Irreversible 8-byte HMAC-SHA256 fingerprint (`16` lowercase hex chars) for quota-bucket
    /// correlation and hot-rotate detection; never exposes raw key bytes, prefixes, or suffixes.
    pub fingerprint: String,
    pub updated_ms: i64,
}

/// Non-secret resolution status of a single `[[setup.secrets]]` declaration for a plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PluginSecretStatus {
    pub key: String,
    pub env_var: String,
    pub optional: bool,
    pub present: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<SecretBackend>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub grant_required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shareable_from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub find_instructions: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_instructions: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validate: Option<SetupValidateSpec>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub satisfied_by_auth: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_override: bool,
}

/// Diagnostic health summary of the secret store (for `imp doctor` and `/api/plugins/setup`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SecretStoreHealth {
    pub keychain_available: bool,
    pub default_backend: SecretBackend,
    pub vault_path: String,
    pub vault_exists: bool,
    pub vault_mode_ok: bool,
    pub vault_decrypt_ok: bool,
    pub stored_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub issues: Vec<String>,
}

/// OS keychain abstraction (Linux `org.freedesktop.secrets` / macOS Keychain Services).
pub trait KeychainBackend: Send + Sync {
    fn is_available(&self) -> bool;
    fn set(&self, service: &str, account: &str, secret: &str) -> Result<(), String>;
    fn get(&self, service: &str, account: &str) -> Result<Option<Zeroizing<String>>, String>;
    fn delete(&self, service: &str, account: &str) -> Result<bool, String>;
}

/// Keychain adapter that always reports unavailable, forcing the `0600` AEAD vault fallback.
#[derive(Debug, Default, Clone, Copy)]
pub struct DisabledKeychain;

impl KeychainBackend for DisabledKeychain {
    fn is_available(&self) -> bool {
        false
    }
    fn set(&self, _service: &str, _account: &str, _secret: &str) -> Result<(), String> {
        Err("OS keychain disabled".into())
    }
    fn get(&self, _service: &str, _account: &str) -> Result<Option<Zeroizing<String>>, String> {
        Ok(None)
    }
    fn delete(&self, _service: &str, _account: &str) -> Result<bool, String> {
        Ok(false)
    }
}

/// Production OS keychain adapter. Secrets are passed exclusively over `stdin` (never `argv`).
#[derive(Debug, Default, Clone, Copy)]
pub struct OsKeychainBackend;

impl KeychainBackend for OsKeychainBackend {
    fn is_available(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            let has_bus = std::env::var("DBUS_SESSION_BUS_ADDRESS")
                .is_ok_and(|v| !v.trim().is_empty());
            has_bus && find_on_path("secret-tool").is_some() && linux_secret_service_reachable()
        }
        #[cfg(target_os = "macos")]
        {
            Path::new("/usr/bin/security").is_file()
                && run_keychain_cmd(
                    "/usr/bin/security",
                    &["default-keychain"],
                    None,
                    KEYCHAIN_TIMEOUT,
                )
                .is_ok_and(|(code, out, _)| code == 0 && !out.trim().is_empty())
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            false
        }
    }

    fn set(&self, service: &str, account: &str, secret: &str) -> Result<(), String> {
        #[cfg(target_os = "linux")]
        {
            let label = format!("Impromptu ({account})");
            let (code, _, err) = run_keychain_cmd(
                "secret-tool",
                &["store", "--label", &label, "service", service, "account", account],
                Some(secret.as_bytes()),
                KEYCHAIN_TIMEOUT,
            )?;
            if code != 0 {
                return Err(format!("secret-tool store failed (exit {code}): {}", redact_secrets(err.trim())));
            }
            Ok(())
        }
        #[cfg(target_os = "macos")]
        {
            if ![service, account].iter().all(|s| {
                !s.is_empty()
                    && s.bytes().all(|b| {
                        b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':' | b'/')
                    })
            }) {
                return Err("invalid keychain service or account identifier".into());
            }
            // Interactive `-i` passes `-X <hex>` over stdin so the secret never enters `argv`.
            let hex_val = Zeroizing::new(hex::encode(secret.as_bytes()));
            let line = Zeroizing::new(format!(
                "add-generic-password -U -s \"{service}\" -a \"{account}\" -X {}\n",
                hex_val.as_str()
            ));
            let (code, _, err) = run_keychain_cmd(
                "/usr/bin/security",
                &["-i"],
                Some(line.as_bytes()),
                KEYCHAIN_TIMEOUT,
            )?;
            if code != 0 {
                return Err(format!("macOS Keychain store failed (exit {code}): {}", redact_secrets(err.trim())));
            }
            Ok(())
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = (service, account, secret);
            Err("OS keychain unsupported on this platform".into())
        }
    }

    fn get(&self, service: &str, account: &str) -> Result<Option<Zeroizing<String>>, String> {
        #[cfg(target_os = "linux")]
        {
            let (code, out, err) = run_keychain_cmd(
                "secret-tool",
                &["lookup", "service", service, "account", account],
                None,
                KEYCHAIN_TIMEOUT,
            )?;
            if code == 0 {
                let trimmed = out.strip_suffix('\n').unwrap_or(out.as_str());
                if trimmed.is_empty() {
                    return Ok(None);
                }
                return Ok(Some(Zeroizing::new(trimmed.to_string())));
            }
            if err.trim().is_empty() {
                return Ok(None);
            }
            Err(format!("secret-tool lookup failed (exit {code}): {}", redact_secrets(err.trim())))
        }
        #[cfg(target_os = "macos")]
        {
            let (code, out, err) = run_keychain_cmd(
                "/usr/bin/security",
                &["find-generic-password", "-s", service, "-a", account, "-w"],
                None,
                KEYCHAIN_TIMEOUT,
            )?;
            if code == 0 {
                let trimmed = out.strip_suffix('\n').unwrap_or(out.as_str());
                return Ok(Some(Zeroizing::new(trimmed.to_string())));
            }
            if code == 44 {
                return Ok(None);
            }
            Err(format!("macOS Keychain lookup failed (exit {code}): {}", redact_secrets(err.trim())))
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = (service, account);
            Ok(None)
        }
    }

    fn delete(&self, service: &str, account: &str) -> Result<bool, String> {
        #[cfg(target_os = "linux")]
        {
            let (code, _, err) = run_keychain_cmd(
                "secret-tool",
                &["clear", "service", service, "account", account],
                None,
                KEYCHAIN_TIMEOUT,
            )?;
            if code == 0 {
                return Ok(true);
            }
            if err.trim().is_empty() {
                return Ok(false);
            }
            Err(format!("secret-tool clear failed (exit {code}): {}", redact_secrets(err.trim())))
        }
        #[cfg(target_os = "macos")]
        {
            let (code, _, err) = run_keychain_cmd(
                "/usr/bin/security",
                &["delete-generic-password", "-s", service, "-a", account],
                None,
                KEYCHAIN_TIMEOUT,
            )?;
            if code == 0 {
                return Ok(true);
            }
            if code == 44 {
                return Ok(false);
            }
            Err(format!("macOS Keychain delete failed (exit {code}): {}", redact_secrets(err.trim())))
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = (service, account);
            Ok(false)
        }
    }
}

#[cfg(target_os = "linux")]
fn linux_secret_service_reachable() -> bool {
    run_keychain_cmd(
        "secret-tool",
        &["lookup", "service", KEYCHAIN_SERVICE, "account", "__probe__"],
        None,
        Duration::from_millis(1500),
    )
    .is_ok_and(|(code, _, err)| (code == 0 || code == 1) && err.trim().is_empty())
}

fn run_keychain_cmd(
    prog: &str,
    args: &[&str],
    stdin_data: Option<&[u8]>,
    timeout: Duration,
) -> Result<(i32, Zeroizing<String>, String), String> {
    let mut cmd = Command::new(prog);
    cmd.args(args)
        .stdin(if stdin_data.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scrub_std_child_env(&mut cmd, &[]);
    let mut child = cmd.spawn().map_err(|e| format!("spawn '{prog}': {e}"))?;
    if let Some(bytes) = stdin_data {
        if let Some(mut sin) = child.stdin.take() {
            sin.write_all(bytes).map_err(|e| format!("write stdin '{prog}': {e}"))?;
        }
    }
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait().map_err(|e| format!("wait '{prog}': {e}"))? {
            Some(st) => break st,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("'{prog}' timed out after {}ms", timeout.as_millis()));
            }
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    };
    let mut out_bytes = Zeroizing::new(Vec::new());
    if let Some(mut so) = child.stdout.take() {
        so.read_to_end(&mut out_bytes).map_err(|e| format!("read stdout '{prog}': {e}"))?;
    }
    let mut err_str = String::new();
    if let Some(mut se) = child.stderr.take() {
        let _ = se.read_to_string(&mut err_str);
    }
    let out_str = std::str::from_utf8(&out_bytes)
        .map(|s| Zeroizing::new(s.to_string()))
        .map_err(|_| format!("'{prog}' returned non-UTF-8 secret bytes"))?;
    Ok((status.code().unwrap_or(1), out_str, err_str))
}

pub(crate) fn find_on_path(bin: &str) -> Option<PathBuf> {
    let path_os = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_os) {
        let cand = dir.join(bin);
        if is_executable_file(&cand) {
            return Some(cand);
        }
    }
    None
}

pub(crate) fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else { return false };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SecretMetaFile {
    schema_version: u32,
    host_fp_salt_hex: String,
    entries: BTreeMap<String, SecretMetadata>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct VaultEnvelope {
    schema_version: u32,
    cipher: String,
    kdf: String,
    kdf_iters: u32,
    salt_hex: String,
    nonce_hex: String,
    ciphertext_b64: String,
}

mod zeroizing_map_serde {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::collections::BTreeMap;
    use zeroize::Zeroizing;

    pub fn serialize<S: Serializer>(
        map: &BTreeMap<String, Zeroizing<String>>,
        ser: S,
    ) -> Result<S::Ok, S::Error> {
        let refs: BTreeMap<&str, &str> =
            map.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        refs.serialize(ser)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        de: D,
    ) -> Result<BTreeMap<String, Zeroizing<String>>, D::Error> {
        let raw = BTreeMap::<String, String>::deserialize(de)?;
        Ok(raw.into_iter().map(|(k, v)| (k, Zeroizing::new(v))).collect())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct VaultPlaintext {
    #[serde(with = "zeroizing_map_serde")]
    entries: BTreeMap<String, Zeroizing<String>>,
}

/// Sealing key source for the `0600` ChaCha20-Poly1305 + HKDF-SHA256 local vault fallback.
#[derive(Clone)]
pub enum VaultKeySource {
    /// Generates and reuses a `0600` 32-byte CSPRNG master key at `state_dir/secrets.key` with
    /// per-save 32-byte random salt + RFC 5869 HKDF-SHA256 key derivation.
    Auto,
    /// Explicit `0600` 32-byte key file path (HKDF-SHA256, 32B per-save random salt).
    KeyFile(PathBuf),
}

/// Options emitted when saving a secret via [`SecretStore::set_secret`].
#[derive(Debug, Clone)]
pub struct SetSecretOptions {
    pub scope: SecretScope,
    pub owner_plugin: Option<String>,
    pub allowed_peers: BTreeSet<String>,
}

impl SetSecretOptions {
    pub fn global(owner_plugin: Option<String>, allowed_peers: BTreeSet<String>) -> Self {
        Self { scope: SecretScope::Global, owner_plugin, allowed_peers }
    }

    pub fn for_plugin(plugin: impl Into<String>) -> Self {
        let p = plugin.into();
        Self {
            scope: SecretScope::Plugin(p.clone()),
            owner_plugin: Some(p),
            allowed_peers: BTreeSet::new(),
        }
    }
}

/// Validated canonical secret key check (`^[A-Z][A-Z0-9_]{1,63}$`, non-reserved).
pub fn validate_secret_key(raw: &str) -> Result<String, String> {
    if raw.trim() != raw || !is_valid_secret_env_name(raw) || is_forbidden_secret_env_name(raw) {
        return Err(format!(
            "invalid secret key '{raw}' (expected ^[A-Z][A-Z0-9_]{{1,63}}$ and non-reserved)"
        ));
    }
    Ok(raw.to_string())
}

fn validate_secret_value(key: &str, value: &str) -> Result<(), String> {
    if value.is_empty() {
        return Err(format!("secret value for '{key}' must not be empty"));
    }
    if value.len() > MAX_SECRET_BYTES {
        return Err(format!("secret value for '{key}' exceeds {MAX_SECRET_BYTES} byte limit"));
    }
    if value.contains('\0') {
        return Err(format!("secret value for '{key}' must not contain NUL bytes"));
    }
    Ok(())
}

fn store_lock(dir: &Path) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    let map = LOCKS.get_or_init(|| Mutex::new(BTreeMap::new()));
    let mut g = map.lock().unwrap_or_else(|e| e.into_inner());
    g.entry(dir.to_path_buf()).or_insert_with(|| Arc::new(Mutex::new(()))).clone()
}

/// 3-tier secure secret store (`Keychain` -> `0600` AEAD `Vault` -> read-only `Environment`).
#[derive(Clone)]
pub struct SecretStore {
    state_dir: PathBuf,
    keychain: Arc<dyn KeychainBackend>,
    key_source: VaultKeySource,
    allow_env_fallback: bool,
}

impl SecretStore {
    /// Opens the default host secret store rooted at the default state directory.
    /// Uses OS keychain primary (`Keychain` -> `0600` AEAD `Vault` -> read-only `Environment`);
    /// when `IMP_SECRET_BACKEND=vault` is set (headless CI / forced local vault), uses the `0600`
    /// AEAD vault directly without shelling out to OS keychain helpers.
    pub fn default_host() -> Self {
        Self::default_host_in(crate::local_io::config::state_dir())
    }

    /// Like [`Self::default_host`], rooted at an explicit `state_dir`.
    pub fn default_host_in(state_dir: PathBuf) -> Self {
        let force_vault = std::env::var("IMP_SECRET_BACKEND")
            .ok()
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("vault"));
        let keychain: Arc<dyn KeychainBackend> = if force_vault {
            Arc::new(DisabledKeychain)
        } else {
            Arc::new(OsKeychainBackend)
        };
        Self::new(state_dir, keychain)
    }

    pub fn new(state_dir: PathBuf, keychain: Arc<dyn KeychainBackend>) -> Self {
        Self { state_dir, keychain, key_source: VaultKeySource::Auto, allow_env_fallback: true }
    }

    /// Hermetic vault-only constructor (for headless/CI and isolated tests).
    pub fn vault_only(state_dir: PathBuf) -> Self {
        Self {
            state_dir,
            keychain: Arc::new(DisabledKeychain),
            key_source: VaultKeySource::Auto,
            allow_env_fallback: false,
        }
    }

    pub fn with_key_source(mut self, key_source: VaultKeySource) -> Self {
        self.key_source = key_source;
        self
    }

    pub fn with_env_fallback(mut self, enabled: bool) -> Self {
        self.allow_env_fallback = enabled;
        self
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    pub fn vault_path(&self) -> PathBuf {
        self.state_dir.join(VAULT_FILENAME)
    }

    pub fn meta_path(&self) -> PathBuf {
        self.state_dir.join(SECRET_META_FILENAME)
    }

    fn default_key_path(&self) -> PathBuf {
        self.state_dir.join(VAULT_KEY_FILENAME)
    }

    /// Stores or rotates `key` atomically (keychain primary, `0600` AEAD vault fallback),
    /// registers its exact value in `core::redact`, and returns plaintext-free metadata.
    pub fn set_secret(
        &self,
        key: &str,
        value: &str,
        opts: SetSecretOptions,
    ) -> Result<SecretMetadata, String> {
        let key = validate_secret_key(key)?;
        validate_secret_value(&key, value)?;
        let scope = opts.scope.validated()?;
        let slot = scope.slot(&key)?;
        let owner = opts
            .owner_plugin
            .as_deref()
            .map(validate_plugin_name)
            .transpose()?;
        let mut allowed_peers = BTreeSet::new();
        for peer in &opts.allowed_peers {
            allowed_peers.insert(validate_plugin_name(peer)?);
        }

        let lk = store_lock(&self.state_dir);
        let _guard = lk.lock().unwrap_or_else(|e| e.into_inner());
        ensure_private_dir(&self.state_dir)?;
        let mut meta = self.load_or_init_meta_locked()?;

        let backend = if self.keychain.is_available() {
            match self.keychain.set(KEYCHAIN_SERVICE, &slot, value) {
                Ok(()) => {
                    // Remove any stale vault copy if backend migrated Vault -> Keychain.
                    if self.vault_path().exists() {
                        let mut vp = self.read_vault_locked()?;
                        if vp.entries.remove(&slot).is_some() {
                            self.write_vault_locked(&vp)?;
                        }
                    }
                    SecretBackend::Keychain
                }
                Err(_) => {
                    self.write_vault_entry_locked(&slot, value)?;
                    SecretBackend::Vault
                }
            }
        } else {
            self.write_vault_entry_locked(&slot, value)?;
            SecretBackend::Vault
        };

        let fp = compute_fingerprint_hex(&meta.host_fp_salt_hex, value)?;
        let mut granted = meta
            .entries
            .get(&slot)
            .map(|prev| prev.granted_plugins.clone())
            .unwrap_or_default();
        if let Some(ref p) = owner {
            granted.insert(p.clone());
        }
        if let SecretScope::Plugin(ref p) = scope {
            granted.clear();
            granted.insert(p.clone());
        }
        let merged_peers = if !allowed_peers.is_empty() {
            allowed_peers
        } else {
            meta.entries.get(&slot).map(|p| p.allowed_peers.clone()).unwrap_or_default()
        };
        let rec = SecretMetadata {
            key,
            scope,
            runner_scope: None,
            backend,
            owner_plugin: owner.or_else(|| meta.entries.get(&slot).and_then(|p| p.owner_plugin.clone())),
            granted_plugins: granted,
            allowed_peers: merged_peers,
            fingerprint: fp,
            updated_ms: epoch_now_ms(),
        };
        meta.entries.insert(slot.clone(), rec.clone());
        self.save_meta_locked(&meta)?;
        register_secret_literal(&slot, value);
        Ok(rec)
    }

    /// Deletes a stored secret from keychain and/or vault and unregisters its runtime redaction
    /// literal. Returns `true` when an entry existed.
    pub fn delete_secret(&self, key: &str, scope: &SecretScope) -> Result<bool, String> {
        let key = validate_secret_key(key)?;
        let slot = scope.slot(&key)?;
        let lk = store_lock(&self.state_dir);
        let _guard = lk.lock().unwrap_or_else(|e| e.into_inner());
        let mut removed = false;
        if self.meta_path().exists() {
            let mut meta = self.load_meta_locked()?;
            if let Some(prev) = meta.entries.remove(&slot) {
                removed = true;
                if prev.backend == SecretBackend::Keychain {
                    let _ = self.keychain.delete(KEYCHAIN_SERVICE, &slot)?;
                }
                self.save_meta_locked(&meta)?;
            }
        }
        if self.vault_path().exists() {
            let mut vp = self.read_vault_locked()?;
            if vp.entries.remove(&slot).is_some() {
                removed = true;
                self.write_vault_locked(&vp)?;
            }
        }
        unregister_secret_literal(&slot);
        Ok(removed)
    }

    /// Grants `target_plugin` access to a stored `global/<key>` entry. Strictly gated by
    /// `DoorClass::OneWay` and the entry's `allowed_peers` (`shared_with`) policy.
    pub fn grant_secret_to_plugin(
        &self,
        key: &str,
        target_plugin: &str,
        gate: &OneWayGate,
    ) -> Result<SecretMetadata, String> {
        let key = validate_secret_key(key)?;
        let target = validate_plugin_name(target_plugin)?;
        gate.require(&format!("grant secret '{key}' to plugin '{target}'"))?;
        let slot = SecretScope::Global.slot(&key)?;

        let lk = store_lock(&self.state_dir);
        let _guard = lk.lock().unwrap_or_else(|e| e.into_inner());
        if !self.meta_path().exists() {
            return Err(format!("global secret '{key}' is not stored"));
        }
        let mut meta = self.load_meta_locked()?;
        let rec = meta
            .entries
            .get_mut(&slot)
            .ok_or_else(|| format!("global secret '{key}' is not stored"))?;
        if !rec.allowed_peers.is_empty()
            && !rec.allowed_peers.contains(&target)
            && rec.owner_plugin.as_deref() != Some(target.as_str())
        {
            return Err(format!(
                "E_SECRET_SHARE_DENIED: secret '{key}' is not shared_with plugin '{target}'"
            ));
        }
        rec.granted_plugins.insert(target);
        rec.updated_ms = epoch_now_ms();
        let out = rec.clone();
        self.save_meta_locked(&meta)?;
        Ok(out)
    }

    /// Revokes `plugin`'s access to `global/<key>` in one step without deleting the owner's copy.
    pub fn revoke_plugin_grant(&self, key: &str, plugin: &str) -> Result<bool, String> {
        let key = validate_secret_key(key)?;
        let plugin = validate_plugin_name(plugin)?;
        let slot = SecretScope::Global.slot(&key)?;
        let lk = store_lock(&self.state_dir);
        let _guard = lk.lock().unwrap_or_else(|e| e.into_inner());
        if !self.meta_path().exists() {
            return Ok(false);
        }
        let mut meta = self.load_meta_locked()?;
        let Some(rec) = meta.entries.get_mut(&slot) else { return Ok(false) };
        let changed = rec.granted_plugins.remove(&plugin);
        if changed {
            rec.updated_ms = epoch_now_ms();
            self.save_meta_locked(&meta)?;
        }
        Ok(changed)
    }

    /// Purges all `plugin:<id>/*` secrets and revokes all `global/*` grants for `plugin` on
    /// uninstall/remove, clearing runtime redaction slots for `plugin:<id>/`.
    pub fn purge_plugin_secrets(&self, plugin: &str) -> Result<usize, String> {
        let plugin = validate_plugin_name(plugin)?;
        let prefix = format!("plugin:{plugin}/");
        let lk = store_lock(&self.state_dir);
        let _guard = lk.lock().unwrap_or_else(|e| e.into_inner());
        let mut affected = 0usize;
        let mut vault_slots = Vec::new();
        if self.meta_path().exists() {
            let mut meta = self.load_meta_locked()?;
            let keys: Vec<String> = meta.entries.keys().cloned().collect();
            for slot in keys {
                if slot.starts_with(&prefix) {
                    if let Some(prev) = meta.entries.remove(&slot) {
                        affected += 1;
                        match prev.backend {
                            SecretBackend::Keychain => {
                                let _ = self.keychain.delete(KEYCHAIN_SERVICE, &slot)?;
                            }
                            SecretBackend::Vault => vault_slots.push(slot),
                            SecretBackend::Environment => {}
                        }
                    }
                } else if let Some(rec) = meta.entries.get_mut(&slot) {
                    if rec.granted_plugins.remove(&plugin) {
                        rec.updated_ms = epoch_now_ms();
                        affected += 1;
                    }
                }
            }
            self.save_meta_locked(&meta)?;
        }
        if self.vault_path().exists() {
            let mut vp = self.read_vault_locked()?;
            let before = vp.entries.len();
            vp.entries.retain(|k, _| !k.starts_with(&prefix) && !vault_slots.contains(k));
            if vp.entries.len() != before {
                self.write_vault_locked(&vp)?;
            }
        }
        unregister_secret_literals_with_prefix(&prefix);
        Ok(affected)
    }

    /// Lists write-only metadata for all stored secrets (never returns secret values).
    pub fn list_secrets(&self) -> Result<Vec<SecretMetadata>, String> {
        let lk = store_lock(&self.state_dir);
        let _guard = lk.lock().unwrap_or_else(|e| e.into_inner());
        if !self.meta_path().exists() {
            return Ok(Vec::new());
        }
        Ok(self.load_meta_locked()?.entries.into_values().collect())
    }

    /// Registers all currently stored secrets in `core::redact`'s exact-literal scrubber so logs,
    /// `TraceDb`, and RPC errors never leak configured values even before first child spawn.
    pub fn warm_redaction_registry(&self) -> Result<usize, String> {
        let lk = store_lock(&self.state_dir);
        let _guard = lk.lock().unwrap_or_else(|e| e.into_inner());
        if !self.meta_path().exists() {
            return Ok(0);
        }
        let meta = self.load_meta_locked()?;
        let vault = if self.vault_path().exists() { Some(self.read_vault_locked()?) } else { None };
        let mut count = 0usize;
        for (slot, rec) in &meta.entries {
            let val = match rec.backend {
                SecretBackend::Keychain => self.keychain.get(KEYCHAIN_SERVICE, slot)?,
                SecretBackend::Vault => {
                    vault.as_ref().and_then(|v| v.entries.get(slot).cloned())
                }
                SecretBackend::Environment => None,
            };
            if let Some(v) = val {
                if register_secret_literal(slot, v.as_str()) {
                    count += 1;
                }
            }
        }
        Ok(count)
    }

    /// Evaluates non-secret presence/backend/grant status for each secret in `setup`.
    pub fn inspect_plugin_secrets(
        &self,
        plugin: &str,
        setup: &ManifestSetup,
    ) -> Result<Vec<PluginSecretStatus>, String> {
        let plugin = validate_plugin_name(plugin)?;
        let lk = store_lock(&self.state_dir);
        let _guard = lk.lock().unwrap_or_else(|e| e.into_inner());
        let meta = if self.meta_path().exists() { Some(self.load_meta_locked()?) } else { None };
        let mut out = Vec::with_capacity(setup.secrets.len());
        for decl in &setup.secrets {
            out.push(self.inspect_one_locked(&plugin, decl, meta.as_ref())?);
        }
        Ok(out)
    }

    /// Resolves declared & granted secrets for `plugin` into [`ScopedSecretEnv`] bindings ready
    /// for post-scrub child-env injection. Sibling plugins never receive undeclared or ungranted
    /// secrets, and `std::env::set_var` is never called.
    pub fn resolve_scoped_env_for_plugin(
        &self,
        plugin: &str,
        setup: &ManifestSetup,
    ) -> Result<Vec<ScopedSecretEnv>, String> {
        let plugin = validate_plugin_name(plugin)?;
        if setup.secrets.is_empty() {
            return Ok(Vec::new());
        }
        let lk = store_lock(&self.state_dir);
        let _guard = lk.lock().unwrap_or_else(|e| e.into_inner());
        let meta = if self.meta_path().exists() { Some(self.load_meta_locked()?) } else { None };
        let mut vault_cache: Option<VaultPlaintext> = None;
        let mut bindings = Vec::new();

        for decl in &setup.secrets {
            let env_var = decl.effective_env_var();
            if let Some((slot, val, _backend)) =
                self.resolve_one_locked(&plugin, decl, meta.as_ref(), &mut vault_cache)?
            {
                bindings.push(ScopedSecretEnv::new(slot, env_var, val.as_str())?);
            }
        }
        Ok(bindings)
    }

    /// Resolves a single declared & granted secret for an in-crate live setup verification probe,
    /// using the exact same precedence as [`Self::resolve_scoped_env_for_plugin`] and registering
    /// the resolved literal with `core::redact` so it can never leak in diagnostics.
    pub(crate) fn resolve_plugin_secret_for_probe(
        &self,
        plugin: &str,
        decl: &SetupSecretDecl,
    ) -> Result<Option<(Zeroizing<String>, SecretBackend)>, String> {
        let plugin = validate_plugin_name(plugin)?;
        let lk = store_lock(&self.state_dir);
        let _guard = lk.lock().unwrap_or_else(|e| e.into_inner());
        let meta = if self.meta_path().exists() { Some(self.load_meta_locked()?) } else { None };
        let mut vault_cache: Option<VaultPlaintext> = None;
        let Some((slot, val, backend)) =
            self.resolve_one_locked(&plugin, decl, meta.as_ref(), &mut vault_cache)?
        else {
            return Ok(None);
        };
        register_secret_literal(&slot, val.as_str());
        Ok(Some((val, backend)))
    }

    fn resolve_one_locked(
        &self,
        plugin: &str,
        decl: &SetupSecretDecl,
        meta: Option<&SecretMetaFile>,
        vault_cache: &mut Option<VaultPlaintext>,
    ) -> Result<Option<(String, Zeroizing<String>, SecretBackend)>, String> {
        let key = validate_secret_key(&decl.key)?;
        let env_var = decl.effective_env_var();
        let plugin_slot = SecretScope::Plugin(plugin.to_string()).slot(&key)?;
        let global_slot = SecretScope::Global.slot(&key)?;

        if let Some(rec) = meta.and_then(|m| m.entries.get(&plugin_slot)) {
            if let Some(val) = self.read_slot_locked(&plugin_slot, rec.backend, vault_cache)? {
                return Ok(Some((plugin_slot, val, rec.backend)));
            }
        }
        if let Some(rec) = meta.and_then(|m| m.entries.get(&global_slot)) {
            if rec.granted_plugins.contains(plugin) {
                if let Some(val) = self.read_slot_locked(&global_slot, rec.backend, vault_cache)? {
                    return Ok(Some((global_slot, val, rec.backend)));
                }
            }
        }
        if self.allow_env_fallback {
            if let Some(val) = read_ambient_env(&key, env_var) {
                return Ok(Some((
                    format!("env:{plugin}/{key}"),
                    val,
                    SecretBackend::Environment,
                )));
            }
        }
        Ok(None)
    }

    /// Computes a non-reversible digest of `plugin`'s resolved secret state for `PluginHost`
    /// spawn-hash hot-rotation and revocation restarts.
    pub fn plugin_secret_digest(&self, plugin: &str, setup: &ManifestSetup) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        match self.inspect_plugin_secrets(plugin, setup) {
            Ok(statuses) => {
                0u8.hash(&mut h);
                for st in statuses {
                    st.key.hash(&mut h);
                    st.env_var.hash(&mut h);
                    st.present.hash(&mut h);
                    st.backend.hash(&mut h);
                    st.fingerprint.hash(&mut h);
                }
            }
            Err(_) => 1u8.hash(&mut h),
        }
        h.finish()
    }

    /// Runs non-destructive health and permission checks on keychain + vault (never logs values).
    pub fn check_health(&self) -> SecretStoreHealth {
        let lk = store_lock(&self.state_dir);
        let _guard = lk.lock().unwrap_or_else(|e| e.into_inner());
        let kc = self.keychain.is_available();
        let vp = self.vault_path();
        let mut issues = Vec::new();
        let vault_exists = fs::symlink_metadata(&vp).is_ok();
        let mut vault_mode_ok = true;
        let mut vault_decrypt_ok = true;

        if vault_exists {
            if let Err(e) = check_private_file_mode(&vp) {
                vault_mode_ok = false;
                issues.push(e);
            }
            if let Err(e) = self.read_vault_locked() {
                vault_decrypt_ok = false;
                issues.push(redact_secrets(&e));
            }
        }
        let kp = self.default_key_path();
        if fs::symlink_metadata(&kp).is_ok() {
            if let Err(e) = check_private_file_mode(&kp) {
                vault_mode_ok = false;
                issues.push(e);
            }
        }
        let stored_count = if self.meta_path().exists() {
            match self.load_meta_locked() {
                Ok(m) => m.entries.len(),
                Err(e) => {
                    issues.push(redact_secrets(&e));
                    0
                }
            }
        } else {
            0
        };
        SecretStoreHealth {
            keychain_available: kc,
            default_backend: if kc { SecretBackend::Keychain } else { SecretBackend::Vault },
            vault_path: vp.display().to_string(),
            vault_exists,
            vault_mode_ok,
            vault_decrypt_ok,
            stored_count,
            issues,
        }
    }

    fn inspect_one_locked(
        &self,
        plugin: &str,
        decl: &SetupSecretDecl,
        meta: Option<&SecretMetaFile>,
    ) -> Result<PluginSecretStatus, String> {
        let key = validate_secret_key(&decl.key)?;
        let env_var = decl.effective_env_var().to_string();
        let plugin_slot = SecretScope::Plugin(plugin.to_string()).slot(&key)?;
        let global_slot = SecretScope::Global.slot(&key)?;
        let base = PluginSecretStatus {
            key: key.clone(),
            env_var: env_var.clone(),
            optional: decl.optional,
            present: false,
            backend: None,
            fingerprint: None,
            grant_required: false,
            shareable_from: None,
            label: decl.label.clone(),
            description: decl.description.clone(),
            help_url: decl.help_url.clone(),
            placeholder: decl.placeholder.clone(),
            key_prefix: decl.key_prefix.clone(),
            format_hint: decl.format_hint.clone(),
            find_instructions: decl.find_instructions.clone(),
            update_instructions: decl.update_instructions.clone(),
            validate: decl.validate.clone(),
            satisfied_by_auth: false,
            can_override: false,
        };

        if let Some(rec) = meta.and_then(|m| m.entries.get(&plugin_slot)) {
            return Ok(PluginSecretStatus {
                present: true,
                can_override: true,
                backend: Some(rec.backend),
                fingerprint: Some(rec.fingerprint.clone()),
                ..base
            });
        }
        let mut ungranted_owner: Option<String> = None;
        if let Some(rec) = meta.and_then(|m| m.entries.get(&global_slot)) {
            if rec.granted_plugins.contains(plugin) {
                return Ok(PluginSecretStatus {
                    present: true,
                    can_override: true,
                    backend: Some(rec.backend),
                    fingerprint: Some(rec.fingerprint.clone()),
                    ..base
                });
            }
            if rec.allowed_peers.is_empty() || rec.allowed_peers.contains(plugin) {
                ungranted_owner = Some(
                    rec.owner_plugin.clone().unwrap_or_else(|| "global".into()),
                );
            }
        }
        if self.allow_env_fallback {
            if let Some(val) = read_ambient_env(&key, &env_var) {
                let fp = match meta {
                    Some(m) => Some(compute_fingerprint_hex(&m.host_fp_salt_hex, val.as_str())?),
                    None => None,
                };
                return Ok(PluginSecretStatus {
                    present: true,
                    can_override: true,
                    backend: Some(SecretBackend::Environment),
                    fingerprint: fp,
                    ..base
                });
            }
        }
        if let Some(from) = ungranted_owner {
            return Ok(PluginSecretStatus {
                grant_required: true,
                shareable_from: Some(from),
                ..base
            });
        }
        Ok(base)
    }

    fn read_slot_locked(
        &self,
        slot: &str,
        backend: SecretBackend,
        vault_cache: &mut Option<VaultPlaintext>,
    ) -> Result<Option<Zeroizing<String>>, String> {
        match backend {
            SecretBackend::Keychain => self.keychain.get(KEYCHAIN_SERVICE, slot),
            SecretBackend::Vault => {
                if vault_cache.is_none() && self.vault_path().exists() {
                    *vault_cache = Some(self.read_vault_locked()?);
                }
                Ok(vault_cache.as_ref().and_then(|v| v.entries.get(slot).cloned()))
            }
            SecretBackend::Environment => Ok(None),
        }
    }

    fn load_or_init_meta_locked(&self) -> Result<SecretMetaFile, String> {
        if self.meta_path().exists() {
            return self.load_meta_locked();
        }
        let mut salt = [0u8; SALT_LEN];
        fill_random(&mut salt)?;
        let meta = SecretMetaFile {
            schema_version: VAULT_SCHEMA_VERSION,
            host_fp_salt_hex: hex::encode(salt),
            entries: BTreeMap::new(),
        };
        self.save_meta_locked(&meta)?;
        Ok(meta)
    }

    fn load_meta_locked(&self) -> Result<SecretMetaFile, String> {
        let raw = read_private_file(&self.meta_path())?;
        let text = std::str::from_utf8(&raw)
            .map_err(|e| format!("invalid UTF-8 in {}: {e}", self.meta_path().display()))?;
        let meta: SecretMetaFile = serde_json::from_str(text)
            .map_err(|e| format!("invalid secret metadata {}: {e}", self.meta_path().display()))?;
        if meta.schema_version != VAULT_SCHEMA_VERSION {
            return Err(format!(
                "unsupported secret metadata schema_version {} (expected {VAULT_SCHEMA_VERSION})",
                meta.schema_version
            ));
        }
        let salt = hex::decode(&meta.host_fp_salt_hex)
            .map_err(|e| format!("invalid host_fp_salt_hex: {e}"))?;
        if salt.len() != SALT_LEN {
            return Err("invalid host_fp_salt_hex length".into());
        }
        Ok(meta)
    }

    fn save_meta_locked(&self, meta: &SecretMetaFile) -> Result<(), String> {
        let body = serde_json::to_vec_pretty(meta)
            .map_err(|e| format!("serialize secret metadata: {e}"))?;
        write_atomic_0600(&self.meta_path(), &body)
    }

    fn write_vault_entry_locked(&self, slot: &str, value: &str) -> Result<(), String> {
        let mut vp = if self.vault_path().exists() {
            self.read_vault_locked()?
        } else {
            VaultPlaintext { entries: BTreeMap::new() }
        };
        vp.entries.insert(slot.to_string(), Zeroizing::new(value.to_string()));
        self.write_vault_locked(&vp)
    }

    fn read_vault_locked(&self) -> Result<VaultPlaintext, String> {
        let path = self.vault_path();
        check_private_file_mode(&path)?;
        let raw = read_private_file(&path)?;
        let env: VaultEnvelope = serde_json::from_slice(&raw)
            .map_err(|e| format!("invalid vault envelope in {}: {e}", path.display()))?;
        if env.schema_version != VAULT_SCHEMA_VERSION {
            return Err(format!(
                "unsupported vault schema_version {} (expected {VAULT_SCHEMA_VERSION})",
                env.schema_version
            ));
        }
        if env.cipher != VAULT_CIPHER {
            return Err(format!("unsupported vault cipher '{}'", env.cipher));
        }
        let salt = hex::decode(&env.salt_hex).map_err(|e| format!("invalid vault salt: {e}"))?;
        if salt.len() != SALT_LEN {
            return Err("invalid vault salt length".into());
        }
        let nonce_bytes =
            hex::decode(&env.nonce_hex).map_err(|e| format!("invalid vault nonce: {e}"))?;
        if nonce_bytes.len() != NONCE_LEN {
            return Err("invalid vault nonce length".into());
        }
        let ct = B64
            .decode(env.ciphertext_b64.as_bytes())
            .map_err(|e| format!("invalid vault ciphertext base64: {e}"))?;
        let key = self.derive_read_key_locked(&env.kdf, env.kdf_iters, &salt)?;
        let aad = vault_aad(&env.kdf, env.kdf_iters, &env.salt_hex);
        let cipher = ChaCha20Poly1305::new(Key::from_slice(&*key));
        let pt = Zeroizing::new(
            cipher
                .decrypt(
                    Nonce::from_slice(&nonce_bytes),
                    Payload { msg: &ct, aad: aad.as_bytes() },
                )
                .map_err(|_| {
                    format!("failed to decrypt vault {} (authentication tag mismatch)", path.display())
                })?,
        );
        serde_json::from_slice(&pt).map_err(|_| "corrupted decrypted vault payload".into())
    }

    fn write_vault_locked(&self, plaintext: &VaultPlaintext) -> Result<(), String> {
        ensure_private_dir(&self.state_dir)?;
        let mut salt = [0u8; SALT_LEN];
        fill_random(&mut salt)?;
        let mut nonce_bytes = [0u8; NONCE_LEN];
        fill_random(&mut nonce_bytes)?;
        let (kdf, iters, key) = self.derive_write_key_locked(&salt)?;
        let salt_hex = hex::encode(salt);
        let aad = vault_aad(kdf, iters, &salt_hex);
        let pt_bytes = Zeroizing::new(
            serde_json::to_vec(plaintext).map_err(|_| "serialize vault payload failed".to_string())?,
        );
        let cipher = ChaCha20Poly1305::new(Key::from_slice(&*key));
        let ct = cipher
            .encrypt(
                Nonce::from_slice(&nonce_bytes),
                Payload { msg: &pt_bytes, aad: aad.as_bytes() },
            )
            .map_err(|_| "vault AEAD encryption failed".to_string())?;
        let env = VaultEnvelope {
            schema_version: VAULT_SCHEMA_VERSION,
            cipher: VAULT_CIPHER.into(),
            kdf: kdf.into(),
            kdf_iters: iters,
            salt_hex,
            nonce_hex: hex::encode(nonce_bytes),
            ciphertext_b64: B64.encode(ct),
        };
        let encoded =
            serde_json::to_vec_pretty(&env).map_err(|e| format!("encode vault envelope: {e}"))?;
        write_atomic_0600(&self.vault_path(), &encoded)
    }

    fn derive_write_key_locked(
        &self,
        salt: &[u8],
    ) -> Result<(&'static str, u32, Zeroizing<[u8; KEY_LEN]>), String> {
        let ikm = self.load_or_create_master_key_locked()?;
        let key = derive_hkdf_key(&*ikm, salt)?;
        Ok((KDF_HKDF_SHA256, 1, key))
    }

    fn derive_read_key_locked(
        &self,
        kdf: &str,
        iters: u32,
        salt: &[u8],
    ) -> Result<Zeroizing<[u8; KEY_LEN]>, String> {
        match kdf {
            KDF_HKDF_SHA256 if iters == 1 => {
                let ikm = self.load_existing_master_key_locked()?;
                derive_hkdf_key(&*ikm, salt)
            }
            KDF_HKDF_SHA256 => Err(format!("invalid hkdf iteration field {iters}")),
            other => Err(format!("unsupported vault kdf '{other}'")),
        }
    }

    fn resolve_key_file_path(&self) -> (PathBuf, bool) {
        match &self.key_source {
            VaultKeySource::KeyFile(p) => (p.clone(), true),
            VaultKeySource::Auto => (self.default_key_path(), false),
        }
    }

    fn load_or_create_master_key_locked(&self) -> Result<Zeroizing<[u8; KEY_LEN]>, String> {
        let (path, explicit) = self.resolve_key_file_path();
        if fs::symlink_metadata(&path).is_ok() {
            return read_master_key_file(&path);
        }
        if explicit {
            return Err(format!("configured vault key file {} does not exist", path.display()));
        }
        let mut key = Zeroizing::new([0u8; KEY_LEN]);
        fill_random(&mut *key)?;
        write_atomic_0600(&path, &*key)?;
        Ok(key)
    }

    fn load_existing_master_key_locked(&self) -> Result<Zeroizing<[u8; KEY_LEN]>, String> {
        let (path, _) = self.resolve_key_file_path();
        read_master_key_file(&path)
    }
}

fn read_ambient_env(key: &str, env_var: &str) -> Option<Zeroizing<String>> {
    let read_one = |name: &str| {
        std::env::var(name)
            .ok()
            .map(Zeroizing::new)
            .filter(|v| !v.trim().is_empty() && !v.contains('\0'))
    };
    read_one(key).or_else(|| (env_var != key).then(|| read_one(env_var)).flatten())
}

fn read_master_key_file(path: &Path) -> Result<Zeroizing<[u8; KEY_LEN]>, String> {
    check_private_file_mode(path)?;
    let raw = read_private_file(path)?;
    if raw.len() != KEY_LEN {
        return Err(format!(
            "vault key file {} must be exactly {KEY_LEN} bytes (got {})",
            path.display(),
            raw.len()
        ));
    }
    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    key.copy_from_slice(&raw);
    Ok(key)
}

fn derive_hkdf_key(ikm: &[u8], salt: &[u8]) -> Result<Zeroizing<[u8; KEY_LEN]>, String> {
    let hk = Hkdf::<Sha256>::new(Some(salt), ikm);
    let mut out = Zeroizing::new([0u8; KEY_LEN]);
    hk.expand(HKDF_INFO, &mut *out).map_err(|_| "HKDF-SHA256 expand failed".to_string())?;
    Ok(out)
}

fn vault_aad(kdf: &str, iters: u32, salt_hex: &str) -> String {
    format!("impromptu.secrets.vault.v{VAULT_SCHEMA_VERSION}|{VAULT_CIPHER}|{kdf}|{iters}|{salt_hex}")
}

fn compute_fingerprint_hex(host_salt_hex: &str, secret: &str) -> Result<String, String> {
    let salt = Zeroizing::new(
        hex::decode(host_salt_hex).map_err(|e| format!("invalid fingerprint salt: {e}"))?,
    );
    let mut mac =
        <HmacSha256 as Mac>::new_from_slice(&salt).map_err(|_| "invalid HMAC key".to_string())?;
    mac.update(secret.as_bytes());
    let tag = mac.finalize().into_bytes();
    Ok(hex::encode(&tag[..8]))
}

fn fill_random(buf: &mut [u8]) -> Result<(), String> {
    #[cfg(unix)]
    {
        let mut f =
            File::open("/dev/urandom").map_err(|e| format!("open /dev/urandom CSPRNG: {e}"))?;
        f.read_exact(buf).map_err(|e| format!("read /dev/urandom CSPRNG: {e}"))
    }
    #[cfg(not(unix))]
    {
        let _ = buf;
        Err("OS CSPRNG requires Unix /dev/urandom".into())
    }
}

pub(crate) fn ensure_private_dir(dir: &Path) -> Result<(), String> {
    if let Ok(meta) = fs::symlink_metadata(dir) {
        if meta.file_type().is_symlink() {
            return Err(format!("refusing symlink secret state dir {}", dir.display()));
        }
        if !meta.is_dir() {
            return Err(format!("secret state path {} is not a directory", dir.display()));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o077 != 0 {
                fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
                    .map_err(|e| format!("chmod 0700 {}: {e}", dir.display()))?;
            }
        }
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut b = fs::DirBuilder::new();
        b.recursive(true).mode(0o700);
        b.create(dir).map_err(|e| format!("create private dir {}: {e}", dir.display()))?;
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(dir).map_err(|e| format!("create dir {}: {e}", dir.display()))?;
    }
    Ok(())
}

pub(crate) fn check_private_file_mode(path: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("stat private file {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!("refusing symlink secret file {}", path.display()));
    }
    if !meta.is_file() {
        return Err(format!("secret path {} is not a regular file", path.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(format!(
                "secret file {} has insecure mode {:04o} (expected 0600)",
                path.display(),
                mode
            ));
        }
    }
    Ok(())
}

fn read_private_file(path: &Path) -> Result<Zeroizing<Vec<u8>>, String> {
    let meta =
        fs::symlink_metadata(path).map_err(|e| format!("stat {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!("refusing to read symlink {}", path.display()));
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc_o_nofollow());
    }
    let mut f = opts.open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let mut buf = Zeroizing::new(Vec::new());
    f.read_to_end(&mut buf).map_err(|e| format!("read {}: {e}", path.display()))?;
    Ok(buf)
}

pub(crate) fn write_atomic_0600(path: &Path, data: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| format!("path {} has no parent directory", path.display()))?;
    ensure_private_dir(parent)?;
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(format!("refusing to overwrite symlink {}", path.display()));
        }
    }
    let mut rnd = [0u8; 8];
    fill_random(&mut rnd)?;
    let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("secrets");
    let tmp = parent.join(format!(".{fname}.{}.tmp", hex::encode(rnd)));
    let write_res = (|| -> Result<(), String> {
        let mut f = open_new_0600(&tmp)?;
        f.write_all(data).map_err(|e| format!("write {}: {e}", tmp.display()))?;
        f.sync_all().map_err(|e| format!("fsync {}: {e}", tmp.display()))?;
        drop(f);
        fs::rename(&tmp, path)
            .map_err(|e| format!("rename {} -> {}: {e}", tmp.display(), path.display()))?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write_res
}

fn open_new_0600(path: &Path) -> Result<File, String> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc_o_nofollow());
    }
    opts.open(path).map_err(|e| format!("create 0600 {}: {e}", path.display()))
}

#[cfg(unix)]
const fn libc_o_nofollow() -> i32 {
    nix::fcntl::OFlag::O_NOFOLLOW.bits()
}

/// Strictly isolated per-runner vault handle pinned to a single [`RunnerVaultScope`].
#[derive(Clone)]
pub struct ScopedRunnerVault {
    scope: RunnerVaultScope,
    store: SecretStore,
}

impl ScopedRunnerVault {
    pub fn scope(&self) -> &RunnerVaultScope {
        &self.scope
    }

    pub fn state_dir(&self) -> &Path {
        self.store.state_dir()
    }

    pub fn set(&self, key: &str, value: &str) -> Result<SecretMetadata, String> {
        let key = validate_secret_key(key)?;
        validate_secret_value(&key, value)?;
        let slot = self.scope.slot(&key)?;

        let lk = store_lock(&self.store.state_dir);
        let _guard = lk.lock().unwrap_or_else(|e| e.into_inner());
        ensure_private_dir(&self.store.state_dir)?;
        let mut meta = self.store.load_or_init_meta_locked()?;

        let backend = if self.store.keychain.is_available() {
            match self.store.keychain.set(KEYCHAIN_SERVICE, &slot, value) {
                Ok(()) => {
                    if self.store.vault_path().exists() {
                        let mut vp = self.store.read_vault_locked()?;
                        if vp.entries.remove(&slot).is_some() {
                            self.store.write_vault_locked(&vp)?;
                        }
                    }
                    SecretBackend::Keychain
                }
                Err(_) => {
                    self.store.write_vault_entry_locked(&slot, value)?;
                    SecretBackend::Vault
                }
            }
        } else {
            self.store.write_vault_entry_locked(&slot, value)?;
            SecretBackend::Vault
        };

        let fp = compute_fingerprint_hex(&meta.host_fp_salt_hex, value)?;
        let rec = SecretMetadata {
            key,
            scope: SecretScope::Global,
            runner_scope: Some(self.scope.clone()),
            backend,
            owner_plugin: None,
            granted_plugins: BTreeSet::new(),
            allowed_peers: BTreeSet::new(),
            fingerprint: fp,
            updated_ms: epoch_now_ms(),
        };
        meta.entries.insert(slot.clone(), rec.clone());
        self.store.save_meta_locked(&meta)?;
        register_secret_literal(&slot, value);
        Ok(rec)
    }

    pub fn get(&self, key: &str) -> Result<Option<Zeroizing<String>>, String> {
        self.get_for_scope(&self.scope, key)
    }

    pub fn get_for_scope(
        &self,
        target_scope: &RunnerVaultScope,
        key: &str,
    ) -> Result<Option<Zeroizing<String>>, String> {
        let target = target_scope.validated()?;
        if target != self.scope {
            return Err(format!(
                "E_VAULT_CROSS_SCOPE_DENIED: runner scope '{}' cannot read secret '{key}' in scope '{}'",
                self.scope.label(),
                target.label()
            ));
        }
        let slot = self.scope.slot(key)?;
        let lk = store_lock(&self.store.state_dir);
        let _guard = lk.lock().unwrap_or_else(|e| e.into_inner());
        if !self.store.meta_path().exists() {
            return Ok(None);
        }
        let meta = self.store.load_meta_locked()?;
        let Some(rec) = meta.entries.get(&slot) else {
            return Ok(None);
        };
        if rec.runner_scope.as_ref() != Some(&self.scope) {
            return Err(format!(
                "E_VAULT_CROSS_SCOPE_DENIED: slot '{slot}' metadata scope mismatch"
            ));
        }
        let mut vault_cache = None;
        self.store.read_slot_locked(&slot, rec.backend, &mut vault_cache)
    }

    pub fn delete(&self, key: &str) -> Result<bool, String> {
        let slot = self.scope.slot(key)?;
        let lk = store_lock(&self.store.state_dir);
        let _guard = lk.lock().unwrap_or_else(|e| e.into_inner());
        let mut removed = false;
        if self.store.meta_path().exists() {
            let mut meta = self.store.load_meta_locked()?;
            if let Some(prev) = meta.entries.remove(&slot) {
                removed = true;
                if prev.backend == SecretBackend::Keychain {
                    let _ = self.store.keychain.delete(KEYCHAIN_SERVICE, &slot)?;
                }
                self.store.save_meta_locked(&meta)?;
            }
        }
        if self.store.vault_path().exists() {
            let mut vp = self.store.read_vault_locked()?;
            if vp.entries.remove(&slot).is_some() {
                removed = true;
                self.store.write_vault_locked(&vp)?;
            }
        }
        unregister_secret_literal(&slot);
        Ok(removed)
    }

    pub fn list(&self) -> Result<Vec<SecretMetadata>, String> {
        let lk = store_lock(&self.store.state_dir);
        let _guard = lk.lock().unwrap_or_else(|e| e.into_inner());
        if !self.store.meta_path().exists() {
            return Ok(Vec::new());
        }
        let meta = self.store.load_meta_locked()?;
        Ok(meta
            .entries
            .into_values()
            .filter(|rec| rec.runner_scope.as_ref() == Some(&self.scope))
            .collect())
    }

    pub fn resolve_scoped_env(&self, keys: &[(&str, &str)]) -> Result<Vec<ScopedSecretEnv>, String> {
        let mut out = Vec::new();
        for &(secret_key, env_var) in keys {
            if let Some(val) = self.get(secret_key)? {
                let slot = self.scope.slot(secret_key)?;
                out.push(ScopedSecretEnv::new(slot, env_var, val.as_str())?);
            }
        }
        Ok(out)
    }
}

impl SecretStore {
    /// Opens an isolated [`ScopedRunnerVault`] under `<state_dir>/runner_vaults/<scope>/` with
    /// its own `0600` master key, encrypted vault, and `allow_env_fallback = false`.
    pub fn runner_vault(&self, scope: &RunnerVaultScope) -> Result<ScopedRunnerVault, String> {
        let clean = scope.validated()?;
        let subdir = clean.vault_subdir_name()?;
        let dir = self.state_dir.join("runner_vaults").join(subdir);
        let inner = SecretStore::new(dir, Arc::clone(&self.keychain))
            .with_key_source(VaultKeySource::Auto)
            .with_env_fallback(false);
        Ok(ScopedRunnerVault { scope: clean, store: inner })
    }

    pub fn set_runner_secret(
        &self,
        scope: &RunnerVaultScope,
        key: &str,
        value: &str,
    ) -> Result<SecretMetadata, String> {
        self.runner_vault(scope)?.set(key, value)
    }

    pub fn get_runner_secret(
        &self,
        caller_scope: &RunnerVaultScope,
        target_scope: &RunnerVaultScope,
        key: &str,
    ) -> Result<Option<Zeroizing<String>>, String> {
        let caller = caller_scope.validated()?;
        let target = target_scope.validated()?;
        if caller != target {
            return Err(format!(
                "E_VAULT_CROSS_SCOPE_DENIED: runner scope '{}' cannot read secret '{key}' in scope '{}'",
                caller.label(),
                target.label()
            ));
        }
        self.runner_vault(&caller)?.get_for_scope(&target, key)
    }

    pub fn delete_runner_secret(
        &self,
        caller_scope: &RunnerVaultScope,
        target_scope: &RunnerVaultScope,
        key: &str,
    ) -> Result<bool, String> {
        let caller = caller_scope.validated()?;
        let target = target_scope.validated()?;
        if caller != target {
            return Err(format!(
                "E_VAULT_CROSS_SCOPE_DENIED: runner scope '{}' cannot delete secret '{key}' in scope '{}'",
                caller.label(),
                target.label()
            ));
        }
        self.runner_vault(&caller)?.delete(key)
    }

    pub fn list_runner_secrets(
        &self,
        caller_scope: &RunnerVaultScope,
        target_scope: &RunnerVaultScope,
    ) -> Result<Vec<SecretMetadata>, String> {
        let caller = caller_scope.validated()?;
        let target = target_scope.validated()?;
        if caller != target {
            return Err(format!(
                "E_VAULT_CROSS_SCOPE_DENIED: runner scope '{}' cannot list secrets in scope '{}'",
                caller.label(),
                target.label()
            ));
        }
        self.runner_vault(&caller)?.list()
    }

    pub fn resolve_scoped_env_for_runner(
        &self,
        caller_scope: &RunnerVaultScope,
        keys: &[(&str, &str)],
    ) -> Result<Vec<ScopedSecretEnv>, String> {
        self.runner_vault(caller_scope)?.resolve_scoped_env(keys)
    }
}

// ── Volatile P-256 HPKE host seal key, provider-homes scoping & sealed transfer ─────────────────
// RFC 9180 HPKE Base mode: DHKEM(P-256, HKDF-SHA256) = 0x0010, HKDF-SHA256 = 0x0001,
// AES-256-GCM = 0x0002 (matches `packages/store_http/src/push.rs` and `clients/web/src/push/crypto.rs`).

/// Canonical lowercase HPKE algorithm identifier (`specs/cloud.md` §4.3 Path A).
pub const ENC_ALG_HPKE_P256_AES256GCM: &str = "hpke-p256-hkdf-sha256-aes256gcm";
/// RFC 9180 HPKE `info` domain string for volatile host-seal envelopes.
pub const HPKE_HOST_SEAL_INFO: &[u8] = b"imp-host-seal-v1";
/// Store node ID publishing the host's volatile boot-scoped `P-256` public key.
pub const HOST_SEAL_KEY_NODE_ID: &str = "system:host_seal_key";
/// Sole principal permitted to write or delete [`HOST_SEAL_KEY_NODE_ID`].
pub const HOST_SEAL_KEY_WRITER_PRINCIPAL: &str = "agent:lead";
/// Rotation lifetime for the volatile in-memory `P-256` host-seal keypair (`3,600 s`).
pub const HOST_SEAL_KEY_TTL_MS: i64 = 3_600_000;
/// Maximum forward freshness window for sealed envelopes (`60,000 ms`).
pub const SEALED_ENVELOPE_MAX_TTL_MS: i64 = 60_000;
/// Maximum decoded ciphertext size for a single sealed envelope (`512 KiB`, accommodating a
/// base64-encoded `256 KiB` provider-home bundle plus JSON framing and 16-byte AEAD tag).
pub const MAX_SEALED_ENVELOPE_CT_BYTES: usize = 512 * 1024;
/// Maximum retained unexpired `(key_id, nonce)` entries before failing closed.
pub const MAX_SEALED_REPLAY_ENTRIES: usize = 4_096;
/// Maximum total credential payload size per `provider-homes/<provider>` directory (`256 KiB`).
pub const MAX_PROVIDER_AUTH_BUNDLE_BYTES: u64 = 256 * 1024;
/// Non-credential subdirectories skipped when bounding/packing `provider-homes/<provider>`.
pub const EXCLUDED_PROVIDER_DIR_NAMES: &[&str] = &[
    "cache", "caches", ".cache", "log", "logs", "history", "tmp",
];
/// Operation name bound into AAD for opt-in migration `--secrets=transfer` secret-slot envelopes.
pub const OP_SECRET_TRANSFER_SLOT: &str = "setup.secret_transfer_slot";
/// Operation name bound into AAD for opt-in migration `--secrets=transfer` provider-home bundles.
pub const OP_SECRET_TRANSFER_PROVIDER_HOME: &str = "setup.secret_transfer_provider_home";

/// Typed error code: sealed envelope is expired (`exp_ms <= now_ms`) or over-long
/// (`exp_ms > now_ms + 60_000`), or targets an expired host-seal key.
pub const E_SEALED_ENVELOPE_EXPIRED: &str = "E_SEALED_ENVELOPE_EXPIRED";
/// Typed error code: sealed envelope is malformed, tampered, or failed AAD/AEAD verification.
pub const E_SEALED_ENVELOPE_INVALID: &str = "E_SEALED_ENVELOPE_INVALID";
/// Typed error code: sealed envelope `alg` does not strictly match [`ENC_ALG_HPKE_P256_AES256GCM`].
pub const E_SEALED_ALG_UNSUPPORTED: &str = "E_SEALED_ALG_UNSUPPORTED";
/// Typed error code: sealed envelope `key_id` is unknown or has been rotated away.
pub const E_SEALED_KEY_UNKNOWN: &str = "E_SEALED_KEY_UNKNOWN";
/// Typed error code: `(key_id, nonce)` was already consumed (or replay cache is full).
pub const E_SEALED_ENVELOPE_REPLAY: &str = "E_SEALED_ENVELOPE_REPLAY";
/// Typed error code: caller is not authorized for the sealed-key operation.
pub const E_SEALED_FORBIDDEN: &str = "E_SEALED_FORBIDDEN";
/// Typed error code: opt-in HPKE secret or provider-home transfer failed validation.
pub const E_SECRET_TRANSFER_FAILED: &str = "E_SECRET_TRANSFER_FAILED";

const P256_UNCOMPRESSED_LEN: usize = 65;
const P256_SCALAR_LEN: usize = 32;
const AES_GCM_TAG_LEN: usize = 16;
const AES_GCM_NONCE_LEN: usize = 12;
const HPKE_VERSION_LABEL: &[u8] = b"HPKE-v1";
const HPKE_MODE_BASE: u8 = 0x00;
const HPKE_KEM_SUITE_ID: &[u8] = b"KEM\x00\x10";
const HPKE_SUITE_ID: &[u8] = b"HPKE\x00\x10\x00\x01\x00\x02";
const HPKE_N_SECRET: usize = 32;
const HPKE_N_KEY: usize = 32;
const MAX_AAD_SEGMENT_BYTES: usize = 256;
const MAX_SEALED_NONCE_BYTES: usize = 128;
const MAX_PROVIDER_HOME_FILES: usize = 256;
const MAX_PROVIDER_HOME_REL_PATH_BYTES: usize = 256;
const MAX_PROVIDER_HOME_DEPTH: usize = 16;
const MAX_HOST_SEAL_PUBLISH_RETRIES: usize = 4;

/// Plaintext-free, status-bearing error for HPKE host-seal and secret-transfer operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedEnvelopeError {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
}

impl SealedEnvelopeError {
    pub fn new(status: u16, code: &'static str, message: impl Into<String>) -> Self {
        Self { status, code, message: redact_secrets(&message.into()) }
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(400, E_SEALED_ENVELOPE_INVALID, message)
    }

    pub fn expired(message: impl Into<String>) -> Self {
        Self::new(400, E_SEALED_ENVELOPE_EXPIRED, message)
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(403, E_SEALED_FORBIDDEN, message)
    }

    pub fn replay(message: impl Into<String>) -> Self {
        Self::new(409, E_SEALED_ENVELOPE_REPLAY, message)
    }

    pub fn transfer(message: impl Into<String>) -> Self {
        Self::new(400, E_SECRET_TRANSFER_FAILED, message)
    }
}

impl std::fmt::Display for SealedEnvelopeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for SealedEnvelopeError {}

/// Public key record published to `system:host_seal_key` (`visibility:owner_only`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HostSealPublicKey {
    pub key_id: String,
    pub boot_id: String,
    pub alg: String,
    /// Base64url (no padding) 65-byte uncompressed SEC1 NIST P-256 public key (`0x04 || x || y`).
    pub public_key_b64: String,
    pub expires_at_ms: i64,
}

/// Wire envelope produced by RFC 9180 HPKE Base mode sealing against [`HostSealPublicKey`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HostSealEnvelope {
    pub key_id: String,
    pub alg: String,
    /// Base64url (no padding) 65-byte uncompressed SEC1 ephemeral P-256 public key (`enc`).
    pub enc_b64: String,
    /// Base64url (no padding) AES-256-GCM ciphertext with appended 16-byte authentication tag.
    pub ciphertext_b64: String,
}

impl std::fmt::Debug for HostSealEnvelope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostSealEnvelope")
            .field("key_id", &self.key_id)
            .field("alg", &self.alg)
            .field("enc_b64_len", &self.enc_b64.len())
            .field("ciphertext_b64_len", &self.ciphertext_b64.len())
            .finish()
    }
}

/// Context segments bound into the canonical host-seal AAD:
/// `"imp-host-seal-v1\0" || store_uid || "\0" || key_id || "\0" || client_op_id || "\0" || op`.
#[derive(Debug, Clone, Copy)]
pub struct HostSealAad<'a> {
    pub store_uid: &'a str,
    pub key_id: &'a str,
    pub client_op_id: &'a str,
    pub op: &'a str,
}

/// Builds the injective NUL-delimited AAD for a host-seal envelope (`specs/cloud.md` §4.3 Path A).
pub fn build_host_seal_aad(ctx: HostSealAad<'_>) -> Result<Vec<u8>, SealedEnvelopeError> {
    for (label, seg) in [
        ("store_uid", ctx.store_uid),
        ("key_id", ctx.key_id),
        ("client_op_id", ctx.client_op_id),
        ("op", ctx.op),
    ] {
        if seg.is_empty() || seg.len() > MAX_AAD_SEGMENT_BYTES || seg.as_bytes().contains(&0) {
            return Err(SealedEnvelopeError::invalid(format!(
                "invalid host-seal AAD segment '{label}'"
            )));
        }
    }
    let cap = HPKE_HOST_SEAL_INFO.len()
        + ctx.store_uid.len()
        + ctx.key_id.len()
        + ctx.client_op_id.len()
        + ctx.op.len()
        + 4;
    let mut aad = Vec::with_capacity(cap);
    aad.extend_from_slice(HPKE_HOST_SEAL_INFO);
    aad.push(0);
    aad.extend_from_slice(ctx.store_uid.as_bytes());
    aad.push(0);
    aad.extend_from_slice(ctx.key_id.as_bytes());
    aad.push(0);
    aad.extend_from_slice(ctx.client_op_id.as_bytes());
    aad.push(0);
    aad.extend_from_slice(ctx.op.as_bytes());
    Ok(aad)
}

/// Validates the strict two-sided freshness window `now_ms < exp_ms && exp_ms <= now_ms + 60_000`.
pub fn validate_sealed_freshness(now_ms: i64, exp_ms: i64) -> Result<(), SealedEnvelopeError> {
    let Some(max_exp) = now_ms.checked_add(SEALED_ENVELOPE_MAX_TTL_MS) else {
        return Err(SealedEnvelopeError::expired("sealed envelope freshness clock overflow"));
    };
    if now_ms < exp_ms && exp_ms <= max_exp {
        Ok(())
    } else {
        Err(SealedEnvelopeError::expired(
            "sealed envelope exp_ms is outside (now_ms, now_ms + 60_000]",
        ))
    }
}

fn require_strict_hpke_alg(alg: &str) -> Result<(), SealedEnvelopeError> {
    if alg == ENC_ALG_HPKE_P256_AES256GCM {
        Ok(())
    } else {
        Err(SealedEnvelopeError::new(
            400,
            E_SEALED_ALG_UNSUPPORTED,
            format!("sealed envelope alg must be exact lowercase '{ENC_ALG_HPKE_P256_AES256GCM}'"),
        ))
    }
}

fn is_valid_sealed_nonce(nonce: &str) -> bool {
    (1..=MAX_SEALED_NONCE_BYTES).contains(&nonce.len())
        && nonce.bytes().all(|b| (0x21..=0x7E).contains(&b))
}

fn parse_uncompressed_p256_pubkey(raw: &[u8]) -> Result<PublicKey, SealedEnvelopeError> {
    if raw.len() != P256_UNCOMPRESSED_LEN || raw[0] != 0x04 {
        return Err(SealedEnvelopeError::invalid(
            "P-256 public key must be 65-byte uncompressed SEC1",
        ));
    }
    PublicKey::from_sec1_bytes(raw)
        .map_err(|_| SealedEnvelopeError::invalid("invalid P-256 public key point"))
}

fn parse_p256_secret(raw: &[u8]) -> Result<SecretKey, SealedEnvelopeError> {
    if raw.len() != P256_SCALAR_LEN {
        return Err(SealedEnvelopeError::invalid("invalid P-256 private key length"));
    }
    SecretKey::from_slice(raw)
        .map_err(|_| SealedEnvelopeError::invalid("invalid P-256 private key scalar"))
}

fn encode_uncompressed_pubkey(
    pk: &PublicKey,
) -> Result<[u8; P256_UNCOMPRESSED_LEN], SealedEnvelopeError> {
    let ep = pk.to_encoded_point(false);
    ep.as_bytes()
        .try_into()
        .map_err(|_| SealedEnvelopeError::invalid("unexpected P-256 encoded point length"))
}

fn generate_p256_secret() -> Result<(SecretKey, Zeroizing<[u8; P256_SCALAR_LEN]>), SealedEnvelopeError>
{
    for _ in 0..16 {
        let mut buf = Zeroizing::new([0u8; P256_SCALAR_LEN]);
        fill_random(buf.as_mut_slice()).map_err(|_| {
            SealedEnvelopeError::new(500, E_SEALED_ENVELOPE_INVALID, "OS CSPRNG unavailable")
        })?;
        if let Ok(sk) = SecretKey::from_slice(buf.as_slice()) {
            return Ok((sk, buf));
        }
    }
    Err(SealedEnvelopeError::new(
        500,
        E_SEALED_ENVELOPE_INVALID,
        "failed to sample valid P-256 scalar from OS CSPRNG",
    ))
}

fn hpke_labeled_extract(
    suite_id: &[u8],
    salt: &[u8],
    label: &[u8],
    ikm: &[u8],
) -> (Zeroizing<[u8; 32]>, Hkdf<Sha256>) {
    let mut labeled = Zeroizing::new(Vec::with_capacity(
        HPKE_VERSION_LABEL.len() + suite_id.len() + label.len() + ikm.len(),
    ));
    labeled.extend_from_slice(HPKE_VERSION_LABEL);
    labeled.extend_from_slice(suite_id);
    labeled.extend_from_slice(label);
    labeled.extend_from_slice(ikm);
    let (prk_arr, hkdf) = Hkdf::<Sha256>::extract(Some(salt), labeled.as_slice());
    let mut prk = Zeroizing::new([0u8; 32]);
    prk.copy_from_slice(prk_arr.as_slice());
    (prk, hkdf)
}

fn hpke_labeled_expand(
    suite_id: &[u8],
    hkdf: &Hkdf<Sha256>,
    label: &[u8],
    info: &[u8],
    out: &mut [u8],
) -> Result<(), SealedEnvelopeError> {
    let len_u16 = u16::try_from(out.len())
        .map_err(|_| SealedEnvelopeError::invalid("HPKE expand length overflow"))?;
    let mut labeled = Vec::with_capacity(
        2 + HPKE_VERSION_LABEL.len() + suite_id.len() + label.len() + info.len(),
    );
    labeled.extend_from_slice(&len_u16.to_be_bytes());
    labeled.extend_from_slice(HPKE_VERSION_LABEL);
    labeled.extend_from_slice(suite_id);
    labeled.extend_from_slice(label);
    labeled.extend_from_slice(info);
    hkdf.expand(&labeled, out)
        .map_err(|_| SealedEnvelopeError::invalid("HPKE HKDF expansion failed"))
}

type HpkeAeadKeyNonce = (Zeroizing<[u8; HPKE_N_KEY]>, Zeroizing<[u8; AES_GCM_NONCE_LEN]>);

fn hpke_derive_base_aead(
    dh: &[u8],
    enc: &[u8],
    pk_rm: &[u8],
    info: &[u8],
) -> Result<HpkeAeadKeyNonce, SealedEnvelopeError> {
    let mut kem_ctx = Vec::with_capacity(2 * P256_UNCOMPRESSED_LEN);
    kem_ctx.extend_from_slice(enc);
    kem_ctx.extend_from_slice(pk_rm);

    let (_eae_prk, eae_hkdf) = hpke_labeled_extract(HPKE_KEM_SUITE_ID, b"", b"eae_prk", dh);
    let mut shared_secret = Zeroizing::new([0u8; HPKE_N_SECRET]);
    hpke_labeled_expand(
        HPKE_KEM_SUITE_ID,
        &eae_hkdf,
        b"shared_secret",
        &kem_ctx,
        shared_secret.as_mut_slice(),
    )?;

    let (psk_id_hash, _) = hpke_labeled_extract(HPKE_SUITE_ID, b"", b"psk_id_hash", b"");
    let (info_hash, _) = hpke_labeled_extract(HPKE_SUITE_ID, b"", b"info_hash", info);
    let mut ks_ctx = Vec::with_capacity(1 + 32 + 32);
    ks_ctx.push(HPKE_MODE_BASE);
    ks_ctx.extend_from_slice(psk_id_hash.as_slice());
    ks_ctx.extend_from_slice(info_hash.as_slice());

    let (_secret, secret_hkdf) =
        hpke_labeled_extract(HPKE_SUITE_ID, shared_secret.as_slice(), b"secret", b"");
    let mut key = Zeroizing::new([0u8; HPKE_N_KEY]);
    hpke_labeled_expand(HPKE_SUITE_ID, &secret_hkdf, b"key", &ks_ctx, key.as_mut_slice())?;
    let mut base_nonce = Zeroizing::new([0u8; AES_GCM_NONCE_LEN]);
    hpke_labeled_expand(
        HPKE_SUITE_ID,
        &secret_hkdf,
        b"base_nonce",
        &ks_ctx,
        base_nonce.as_mut_slice(),
    )?;
    Ok((key, base_nonce))
}

/// Seals `plaintext` against `recipient` using single-shot RFC 9180 HPKE Base mode
/// (`DHKEM(P-256, HKDF-SHA256)`, `HKDF-SHA256`, `AES-256-GCM`) and canonical host-seal AAD.
pub fn seal_host_envelope(
    recipient: &HostSealPublicKey,
    store_uid: &str,
    client_op_id: &str,
    op: &str,
    plaintext: &[u8],
) -> Result<HostSealEnvelope, SealedEnvelopeError> {
    require_strict_hpke_alg(&recipient.alg)?;
    if plaintext.len().saturating_add(AES_GCM_TAG_LEN) > MAX_SEALED_ENVELOPE_CT_BYTES {
        return Err(SealedEnvelopeError::invalid("sealed envelope plaintext exceeds size limit"));
    }
    let pk_bytes = B64_URL
        .decode(recipient.public_key_b64.as_bytes())
        .map_err(|_| SealedEnvelopeError::invalid("invalid recipient public_key_b64 encoding"))?;
    let pk_r = parse_uncompressed_p256_pubkey(&pk_bytes)?;
    let aad = build_host_seal_aad(HostSealAad {
        store_uid,
        key_id: &recipient.key_id,
        client_op_id,
        op,
    })?;
    let (sk_e, _sk_e_raw) = generate_p256_secret()?;
    let enc = encode_uncompressed_pubkey(&sk_e.public_key())?;
    let dh = diffie_hellman(sk_e.to_nonzero_scalar(), pk_r.as_affine());
    let (key, base_nonce) = hpke_derive_base_aead(
        dh.raw_secret_bytes().as_slice(),
        &enc,
        &pk_bytes,
        HPKE_HOST_SEAL_INFO,
    )?;
    let cipher = Aes256Gcm::new_from_slice(key.as_slice())
        .map_err(|_| SealedEnvelopeError::invalid("HPKE AES-256-GCM key init failed"))?;
    let ct = cipher
        .encrypt(
            AesGcmNonce::from_slice(base_nonce.as_slice()),
            Payload { msg: plaintext, aad: &aad },
        )
        .map_err(|_| SealedEnvelopeError::invalid("HPKE AES-256-GCM encryption failed"))?;
    Ok(HostSealEnvelope {
        key_id: recipient.key_id.clone(),
        alg: ENC_ALG_HPKE_P256_AES256GCM.to_string(),
        enc_b64: B64_URL.encode(enc),
        ciphertext_b64: B64_URL.encode(ct),
    })
}

fn hpke_open_host_seal(
    recipient_scalar: &[u8; P256_SCALAR_LEN],
    enc: &[u8],
    aad: &[u8],
    ciphertext: &[u8],
) -> Result<Zeroizing<Vec<u8>>, SealedEnvelopeError> {
    let pk_e = parse_uncompressed_p256_pubkey(enc)?;
    let sk_r = parse_p256_secret(recipient_scalar)?;
    let pk_rm = encode_uncompressed_pubkey(&sk_r.public_key())?;
    let dh = diffie_hellman(sk_r.to_nonzero_scalar(), pk_e.as_affine());
    let (key, base_nonce) = hpke_derive_base_aead(
        dh.raw_secret_bytes().as_slice(),
        enc,
        &pk_rm,
        HPKE_HOST_SEAL_INFO,
    )?;
    let cipher = Aes256Gcm::new_from_slice(key.as_slice())
        .map_err(|_| SealedEnvelopeError::invalid("HPKE AES-256-GCM key init failed"))?;
    let pt = cipher
        .decrypt(
            AesGcmNonce::from_slice(base_nonce.as_slice()),
            Payload { msg: ciphertext, aad },
        )
        .map_err(|_| SealedEnvelopeError::invalid("sealed envelope authentication failed"))?;
    Ok(Zeroizing::new(pt))
}

#[derive(Deserialize)]
struct EnvelopeFreshnessHeader {
    exp_ms: i64,
    nonce: String,
}

struct VolatileSealKey {
    public: HostSealPublicKey,
    scalar: Zeroizing<[u8; P256_SCALAR_LEN]>,
}

#[derive(Default)]
struct HostSealKeyringState {
    current: Option<VolatileSealKey>,
    /// Single-use `(key_id, nonce) -> exp_ms` replay cache (never silently evicts live entries).
    replay: BTreeMap<(String, String), i64>,
}

/// Volatile, in-memory-only `P-256` HPKE keyring for Direct-Store sealed secrets, OAuth callbacks,
/// and opt-in migration secret transfer. The private scalar is wrapped in [`Zeroizing`], never
/// written to disk, and rotated on `boot_id` change or every [`HOST_SEAL_KEY_TTL_MS`] (`3,600 s`).
#[derive(Default)]
pub struct HostSealKeyring {
    state: Mutex<HostSealKeyringState>,
}

impl std::fmt::Debug for HostSealKeyring {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        f.debug_struct("HostSealKeyring")
            .field("active_key_id", &g.current.as_ref().map(|k| k.public.key_id.as_str()))
            .field("expires_at_ms", &g.current.as_ref().map(|k| k.public.expires_at_ms))
            .field("replay_entries", &g.replay.len())
            .finish_non_exhaustive()
    }
}

/// Bundled parameters for [`HostSealKeyring::open_and_consume`].
#[derive(Debug, Clone, Copy)]
pub struct OpenEnvelopeRequest<'a> {
    pub envelope: &'a HostSealEnvelope,
    pub store_uid: &'a str,
    pub client_op_id: &'a str,
    pub op: &'a str,
    pub now_ms: i64,
    pub max_ciphertext_bytes: usize,
}

impl HostSealKeyring {
    pub fn new() -> Self {
        Self::default()
    }

    fn mint_key(boot_id: &str, now_ms: i64) -> Result<VolatileSealKey, SealedEnvelopeError> {
        let clean_boot = boot_id.trim();
        if clean_boot.is_empty()
            || clean_boot.len() > MAX_AAD_SEGMENT_BYTES
            || clean_boot.as_bytes().contains(&0)
        {
            return Err(SealedEnvelopeError::invalid("invalid boot_id for host seal key"));
        }
        let (sk, scalar) = generate_p256_secret()?;
        let pub_bytes = encode_uncompressed_pubkey(&sk.public_key())?;
        let mut id_bytes = [0u8; 16];
        fill_random(&mut id_bytes).map_err(|_| {
            SealedEnvelopeError::new(500, E_SEALED_ENVELOPE_INVALID, "OS CSPRNG unavailable")
        })?;
        let public = HostSealPublicKey {
            key_id: format!("hsk_{}", hex::encode(id_bytes)),
            boot_id: clean_boot.to_string(),
            alg: ENC_ALG_HPKE_P256_AES256GCM.to_string(),
            public_key_b64: B64_URL.encode(pub_bytes),
            expires_at_ms: now_ms.saturating_add(HOST_SEAL_KEY_TTL_MS),
        };
        Ok(VolatileSealKey { public, scalar })
    }

    /// Returns the currently active public key, minting a fresh keypair when absent, when
    /// `boot_id` changes, or when `now_ms >= expires_at_ms`.
    pub fn current_or_rotate(
        &self,
        boot_id: &str,
        now_ms: i64,
    ) -> Result<HostSealPublicKey, SealedEnvelopeError> {
        let clean_boot = boot_id.trim();
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pub_key) = g
            .current
            .as_ref()
            .filter(|cur| cur.public.boot_id == clean_boot && now_ms < cur.public.expires_at_ms)
            .map(|cur| cur.public.clone())
        {
            g.replay.retain(|_, exp| *exp > now_ms);
            return Ok(pub_key);
        }
        let next = Self::mint_key(clean_boot, now_ms)?;
        let pub_key = next.public.clone();
        g.current = Some(next);
        g.replay.clear();
        Ok(pub_key)
    }

    /// Unconditionally rotates the volatile keypair, zeroizing the prior private scalar on drop.
    pub fn rotate(
        &self,
        boot_id: &str,
        now_ms: i64,
    ) -> Result<HostSealPublicKey, SealedEnvelopeError> {
        let next = Self::mint_key(boot_id, now_ms)?;
        let pub_key = next.public.clone();
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        g.current = Some(next);
        g.replay.clear();
        Ok(pub_key)
    }

    /// Returns the active public key without rotating, if one is currently minted and unexpired.
    pub fn current_public_key(&self, now_ms: i64) -> Option<HostSealPublicKey> {
        let g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        g.current
            .as_ref()
            .filter(|k| now_ms < k.public.expires_at_ms)
            .map(|k| k.public.clone())
    }

    /// Ensures a fresh volatile keypair for `boot_id` and publishes its public key to
    /// `system:host_seal_key` tagged `visibility:owner_only`. Only `agent:lead` may publish.
    pub fn publish_to_store(
        &self,
        store: &dyn StoreBackend,
        caller: &Caller,
        boot_id: &str,
        now_ms: i64,
    ) -> Result<HostSealPublicKey, SealedEnvelopeError> {
        if caller.principal.trim() != HOST_SEAL_KEY_WRITER_PRINCIPAL {
            return Err(SealedEnvelopeError::forbidden(format!(
                "only '{HOST_SEAL_KEY_WRITER_PRINCIPAL}' may publish '{HOST_SEAL_KEY_NODE_ID}'"
            )));
        }
        let pub_key = self.current_or_rotate(boot_id, now_ms)?;
        let body = serde_json::to_value(&pub_key).map_err(|_| {
            SealedEnvelopeError::new(
                500,
                E_SEALED_ENVELOPE_INVALID,
                "failed to serialize host seal public key",
            )
        })?;
        for _ in 0..MAX_HOST_SEAL_PUBLISH_RETRIES {
            let existing = store.node_get(HOST_SEAL_KEY_NODE_ID).map_err(|e| {
                SealedEnvelopeError::new(
                    500,
                    E_SEALED_ENVELOPE_INVALID,
                    format!("failed to read '{HOST_SEAL_KEY_NODE_ID}': {e}"),
                )
            })?;
            let expected = existing.as_ref().map_or(0, |n| n.version);
            let pre = [Precondition::NodeVersion {
                id: HOST_SEAL_KEY_NODE_ID.to_string(),
                expected,
            }];
            let ops = [CommitOp::PutNode {
                id: Some(HOST_SEAL_KEY_NODE_ID.to_string()),
                tags: vec![
                    "kind:system".to_string(),
                    "kind:host_seal_key".to_string(),
                    "visibility:owner_only".to_string(),
                ],
                owner: HOST_SEAL_KEY_WRITER_PRINCIPAL.to_string(),
                body: body.clone(),
            }];
            match store.commit_as(caller, &pre, &ops) {
                Ok(_) => return Ok(pub_key),
                Err(CommitError::PreconditionFailed(_)) => continue,
                Err(e) => {
                    return Err(SealedEnvelopeError::new(
                        500,
                        E_SEALED_ENVELOPE_INVALID,
                        format!("failed to publish '{HOST_SEAL_KEY_NODE_ID}': {e}"),
                    ));
                }
            }
        }
        Err(SealedEnvelopeError::new(
            409,
            E_SEALED_ENVELOPE_INVALID,
            format!("concurrent conflict publishing '{HOST_SEAL_KEY_NODE_ID}'"),
        ))
    }

    /// Verifies `alg`, AAD, active `key_id`, HPKE AEAD tag, strict two-sided freshness
    /// (`now_ms < exp_ms && exp_ms <= now_ms + 60_000`), and single-use `(key_id, nonce)` replay
    /// cache, returning the decrypted JSON payload inside a [`Zeroizing`] buffer.
    pub fn open_and_consume(
        &self,
        req: OpenEnvelopeRequest<'_>,
    ) -> Result<Zeroizing<Vec<u8>>, SealedEnvelopeError> {
        let env = req.envelope;
        require_strict_hpke_alg(&env.alg)?;
        let cap = req.max_ciphertext_bytes.min(MAX_SEALED_ENVELOPE_CT_BYTES);
        let max_b64_len = cap.saturating_mul(4).div_ceil(3).saturating_add(4);
        if env.enc_b64.len() > 128 || env.ciphertext_b64.len() > max_b64_len {
            return Err(SealedEnvelopeError::invalid("sealed envelope exceeds maximum size"));
        }
        let enc = B64_URL
            .decode(env.enc_b64.as_bytes())
            .map_err(|_| SealedEnvelopeError::invalid("invalid sealed envelope enc_b64"))?;
        if enc.len() != P256_UNCOMPRESSED_LEN {
            return Err(SealedEnvelopeError::invalid("invalid sealed envelope enc length"));
        }
        let ct = B64_URL
            .decode(env.ciphertext_b64.as_bytes())
            .map_err(|_| SealedEnvelopeError::invalid("invalid sealed envelope ciphertext_b64"))?;
        if ct.len() < AES_GCM_TAG_LEN || ct.len() > cap {
            return Err(SealedEnvelopeError::invalid("invalid sealed envelope ciphertext length"));
        }
        let aad = build_host_seal_aad(HostSealAad {
            store_uid: req.store_uid,
            key_id: &env.key_id,
            client_op_id: req.client_op_id,
            op: req.op,
        })?;

        let scalar = {
            let g = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(ref cur) = g.current else {
                return Err(SealedEnvelopeError::new(
                    400,
                    E_SEALED_KEY_UNKNOWN,
                    "no active host seal key",
                ));
            };
            if cur.public.key_id.as_bytes().ct_eq(env.key_id.as_bytes()).unwrap_u8() != 1 {
                return Err(SealedEnvelopeError::new(
                    400,
                    E_SEALED_KEY_UNKNOWN,
                    "unknown or rotated host seal key_id",
                ));
            }
            if req.now_ms >= cur.public.expires_at_ms {
                return Err(SealedEnvelopeError::expired("host seal key has expired"));
            }
            cur.scalar.clone()
        };

        let plaintext = hpke_open_host_seal(&scalar, &enc, &aad, &ct)?;
        let header: EnvelopeFreshnessHeader = serde_json::from_slice(&plaintext).map_err(|_| {
            SealedEnvelopeError::invalid("sealed envelope payload missing valid exp_ms or nonce")
        })?;
        if !is_valid_sealed_nonce(&header.nonce) {
            return Err(SealedEnvelopeError::invalid(
                "sealed envelope nonce must be 1..=128 visible ASCII bytes",
            ));
        }
        validate_sealed_freshness(req.now_ms, header.exp_ms)?;

        {
            let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let still_active = g.current.as_ref().is_some_and(|cur| {
                cur.public.key_id.as_bytes().ct_eq(env.key_id.as_bytes()).unwrap_u8() == 1
                    && req.now_ms < cur.public.expires_at_ms
            });
            if !still_active {
                return Err(SealedEnvelopeError::new(
                    400,
                    E_SEALED_KEY_UNKNOWN,
                    "host seal key rotated or expired during decryption",
                ));
            }
            g.replay.retain(|_, exp| *exp > req.now_ms);
            let replay_key = (env.key_id.clone(), header.nonce);
            if g.replay.contains_key(&replay_key) {
                return Err(SealedEnvelopeError::replay(
                    "sealed envelope (key_id, nonce) has already been consumed",
                ));
            }
            if g.replay.len() >= MAX_SEALED_REPLAY_ENTRIES {
                return Err(SealedEnvelopeError::replay(
                    "sealed envelope replay cache is full; retry after active window expires",
                ));
            }
            g.replay.insert(replay_key, header.exp_ms);
        }

        Ok(plaintext)
    }
}

/// Validates a single-segment `provider-homes/<provider>` identifier.
pub fn validate_provider_home_name(raw: &str) -> Result<String, String> {
    if raw.trim() != raw || !is_valid_provider_home_name(raw) {
        return Err("provider home name must match ^[a-z0-9][a-z0-9_-]{0,63}$".into());
    }
    Ok(raw.to_string())
}

fn is_excluded_provider_dir(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    EXCLUDED_PROVIDER_DIR_NAMES.contains(&low.as_str())
}

/// Ensures `provider_homes_root` and `provider_homes_root/<provider>` exist as non-symlink `0700`
/// directories (`specs/cloud.md` §2.2, §4.4, `INV-CLOUD-08`).
pub fn ensure_provider_home_dir(
    provider_homes_root: &Path,
    provider: &str,
) -> Result<PathBuf, String> {
    let clean = validate_provider_home_name(provider)?;
    ensure_private_dir(provider_homes_root)?;
    let home = provider_homes_root.join(&clean);
    ensure_private_dir(&home)?;
    Ok(home)
}

/// Walks a `provider-homes/<provider>` directory after CLI auth completion, rejecting symlinks,
/// non-regular files, and oversized (`> 256 KiB`) non-excluded credential trees, normalizing
/// directories to `0700` and regular files to `0600`, and verifying zero group/world bits remain.
pub fn normalize_provider_home_modes(provider_home: &Path) -> Result<usize, String> {
    let root_meta = fs::symlink_metadata(provider_home)
        .map_err(|e| format!("stat provider home {}: {e}", provider_home.display()))?;
    if root_meta.file_type().is_symlink() || !root_meta.file_type().is_dir() {
        return Err(format!(
            "refusing symlink or non-directory provider home {}",
            provider_home.display()
        ));
    }
    ensure_private_dir(provider_home)?;
    let mut stack = vec![(provider_home.to_path_buf(), 0usize)];
    let mut total_bytes = 0u64;
    let mut normalized_files = 0usize;

    while let Some((dir, depth)) = stack.pop() {
        if depth > MAX_PROVIDER_HOME_DEPTH {
            return Err(format!(
                "provider home {} exceeds max directory depth {MAX_PROVIDER_HOME_DEPTH}",
                provider_home.display()
            ));
        }
        let entries =
            fs::read_dir(&dir).map_err(|e| format!("read dir {}: {e}", dir.display()))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("read entry in {}: {e}", dir.display()))?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)
                .map_err(|e| format!("stat {}: {e}", path.display()))?;
            if meta.file_type().is_symlink() {
                return Err(format!("symlink rejected in provider home: {}", path.display()));
            }
            if meta.file_type().is_dir() {
                ensure_private_dir(&path)?;
                let name = entry.file_name();
                if name.to_str().is_some_and(is_excluded_provider_dir) {
                    continue;
                }
                stack.push((path, depth + 1));
                continue;
            }
            if !meta.file_type().is_file() {
                return Err(format!(
                    "non-regular file rejected in provider home: {}",
                    path.display()
                ));
            }
            normalized_files += 1;
            if normalized_files > MAX_PROVIDER_HOME_FILES {
                return Err(format!(
                    "provider home {} exceeds max file count {MAX_PROVIDER_HOME_FILES}",
                    provider_home.display()
                ));
            }
            total_bytes = total_bytes.saturating_add(meta.len());
            if total_bytes > MAX_PROVIDER_AUTH_BUNDLE_BYTES {
                return Err(format!(
                    "provider home {} exceeds {MAX_PROVIDER_AUTH_BUNDLE_BYTES} bytes",
                    provider_home.display()
                ));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if meta.permissions().mode() & 0o777 != 0o600 {
                    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
                        .map_err(|e| format!("chmod 0600 {}: {e}", path.display()))?;
                }
                let after = fs::symlink_metadata(&path)
                    .map_err(|e| format!("re-stat {}: {e}", path.display()))?;
                if after.file_type().is_symlink() || after.permissions().mode() & 0o077 != 0 {
                    return Err(format!(
                        "credential file {} remains group/world-accessible",
                        path.display()
                    ));
                }
            }
        }
    }
    Ok(normalized_files)
}

fn validate_provider_rel_path(rel: &str) -> Result<PathBuf, String> {
    use std::path::Component;
    if rel.is_empty()
        || rel.len() > MAX_PROVIDER_HOME_REL_PATH_BYTES
        || rel.contains('\\')
        || rel.as_bytes().contains(&0)
        || rel.starts_with('/')
        || rel.ends_with('/')
        || rel.split('/').any(|s| s.is_empty() || s == "." || s == "..")
    {
        return Err("invalid relative path in provider-home bundle".into());
    }
    let mut out = PathBuf::new();
    let mut depth = 0usize;
    for comp in Path::new(rel).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_str().ok_or_else(|| "non-UTF-8 provider-home path".to_string())?;
                if s.is_empty() || s == "." || s == ".." {
                    return Err("path traversal rejected in provider-home bundle".into());
                }
                depth += 1;
                if depth > MAX_PROVIDER_HOME_DEPTH {
                    return Err("provider-home path exceeds max depth".into());
                }
                out.push(seg);
            }
            _ => return Err("path traversal rejected in provider-home bundle".into()),
        }
    }
    if out.as_os_str().is_empty() {
        return Err("empty relative path in provider-home bundle".into());
    }
    Ok(out)
}

fn read_private_file_bounded(path: &Path, max_bytes: u64) -> Result<Zeroizing<Vec<u8>>, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("stat {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(format!("refusing symlink or non-regular file {}", path.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode() & 0o777;
        if mode != 0o600 && mode != 0o400 {
            return Err(format!(
                "insecure mode {mode:04o} on {} (expected 0600)",
                path.display()
            ));
        }
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc_o_nofollow());
    }
    let f = opts.open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let fmeta = f.metadata().map_err(|e| format!("fstat {}: {e}", path.display()))?;
    if !fmeta.file_type().is_file() || fmeta.len() > max_bytes {
        return Err(format!("invalid or oversized file {}", path.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if fmeta.dev() != meta.dev() || fmeta.ino() != meta.ino() {
            return Err(format!("file {} changed while opening", path.display()));
        }
        let mode = fmeta.permissions().mode() & 0o777;
        if mode != 0o600 && mode != 0o400 {
            return Err(format!(
                "insecure mode {mode:04o} on {} (expected 0600)",
                path.display()
            ));
        }
    }
    let mut buf = Zeroizing::new(Vec::new());
    f.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| format!("read {}: {e}", path.display()))?;
    if buf.len() as u64 > max_bytes {
        return Err(format!("file {} exceeds {max_bytes} bytes", path.display()));
    }
    Ok(buf)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProviderHomeFileWire {
    rel_path: String,
    data_b64: String,
}

impl Drop for ProviderHomeFileWire {
    fn drop(&mut self) {
        let _ = Zeroizing::new(std::mem::take(&mut self.data_b64));
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProviderHomeBundlePayload {
    provider: String,
    files: Vec<ProviderHomeFileWire>,
    exp_ms: i64,
    nonce: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SecretSlotTransferPayload {
    key: String,
    scope: SecretScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    owner_plugin: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    allowed_peers: BTreeSet<String>,
    value: String,
    exp_ms: i64,
    nonce: String,
}

fn collect_provider_home_files(
    provider_homes_root: &Path,
    provider: &str,
) -> Result<Vec<ProviderHomeFileWire>, String> {
    let clean = validate_provider_home_name(provider)?;
    let root_parent = fs::symlink_metadata(provider_homes_root).map_err(|e| {
        format!("cannot stat provider-homes root {}: {e}", provider_homes_root.display())
    })?;
    if root_parent.file_type().is_symlink() || !root_parent.file_type().is_dir() {
        return Err("provider-homes root must be a non-symlink directory".into());
    }
    let root = provider_homes_root.join(&clean);
    let root_meta = fs::symlink_metadata(&root)
        .map_err(|e| format!("cannot stat provider-homes/{clean}: {e}"))?;
    if root_meta.file_type().is_symlink() || !root_meta.file_type().is_dir() {
        return Err(format!("provider-homes/{clean} must be a non-symlink directory"));
    }

    let mut stack = vec![(root.clone(), 0usize)];
    let mut total_bytes = 0u64;
    let mut files = Vec::new();
    while let Some((dir, depth)) = stack.pop() {
        if depth > MAX_PROVIDER_HOME_DEPTH {
            return Err(format!("provider-homes/{clean} exceeds max directory depth"));
        }
        let entries =
            fs::read_dir(&dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("cannot read entry in {}: {e}", dir.display()))?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)
                .map_err(|e| format!("cannot stat {}: {e}", path.display()))?;
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "symlink rejected in provider-homes/{clean}: {}",
                    path.display()
                ));
            }
            if meta.file_type().is_dir() {
                let name = entry.file_name();
                if name.to_str().is_some_and(is_excluded_provider_dir) {
                    continue;
                }
                stack.push((path, depth + 1));
                continue;
            }
            if !meta.file_type().is_file() {
                return Err(format!(
                    "non-regular file rejected in provider-homes/{clean}: {}",
                    path.display()
                ));
            }
            if files.len() >= MAX_PROVIDER_HOME_FILES {
                return Err(format!("provider-homes/{clean} exceeds max file count"));
            }
            let remaining = MAX_PROVIDER_AUTH_BUNDLE_BYTES.saturating_sub(total_bytes);
            if meta.len() > remaining {
                return Err(format!(
                    "provider-homes/{clean} bundle exceeds {MAX_PROVIDER_AUTH_BUNDLE_BYTES} bytes"
                ));
            }
            let data = read_private_file_bounded(&path, remaining)?;
            total_bytes = total_bytes.saturating_add(data.len() as u64);
            let rel = path
                .strip_prefix(&root)
                .map_err(|e| e.to_string())?
                .to_str()
                .ok_or_else(|| format!("non-UTF-8 path in provider-homes/{clean}"))?
                .to_string();
            let _ = validate_provider_rel_path(&rel)?;
            files.push(ProviderHomeFileWire { rel_path: rel, data_b64: B64.encode(data.as_slice()) });
        }
    }
    files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    Ok(files)
}

fn install_provider_home_files(
    provider_homes_root: &Path,
    provider: &str,
    files: &mut [ProviderHomeFileWire],
) -> Result<(), String> {
    if files.len() > MAX_PROVIDER_HOME_FILES {
        return Err("provider-home bundle exceeds max file count".into());
    }
    let home = ensure_provider_home_dir(provider_homes_root, provider)?;
    let mut seen = BTreeSet::new();
    let mut total_bytes = 0u64;
    let mut decoded: Vec<(PathBuf, Zeroizing<Vec<u8>>)> = Vec::with_capacity(files.len());
    for entry in files.iter_mut() {
        let rel = validate_provider_rel_path(&entry.rel_path)?;
        if !seen.insert(rel.clone()) {
            return Err("duplicate relative path in provider-home bundle".into());
        }
        let b64 = Zeroizing::new(std::mem::take(&mut entry.data_b64));
        let bytes = Zeroizing::new(
            B64.decode(b64.as_bytes())
                .map_err(|_| "invalid base64 in provider-home bundle".to_string())?,
        );
        total_bytes = total_bytes.saturating_add(bytes.len() as u64);
        if total_bytes > MAX_PROVIDER_AUTH_BUNDLE_BYTES {
            return Err(format!(
                "provider-home bundle exceeds {MAX_PROVIDER_AUTH_BUNDLE_BYTES} bytes"
            ));
        }
        // Reject any existing symlink along every intermediate component before writing.
        let mut cursor = home.clone();
        for comp in rel.components() {
            cursor.push(comp);
            if let Ok(meta) = fs::symlink_metadata(&cursor) {
                if meta.file_type().is_symlink() {
                    return Err(format!(
                        "refusing symlink along provider-home target path {}",
                        cursor.display()
                    ));
                }
            }
        }
        decoded.push((rel, bytes));
    }
    for (rel, bytes) in decoded {
        let mut cursor = home.clone();
        if let Some(parent) = rel.parent() {
            for comp in parent.components() {
                cursor.push(comp);
                ensure_private_dir(&cursor)?;
            }
        }
        write_atomic_0600(&home.join(&rel), bytes.as_slice())?;
    }
    Ok(())
}

fn mint_random_nonce() -> Result<String, SealedEnvelopeError> {
    let mut raw = [0u8; 16];
    fill_random(&mut raw).map_err(|_| {
        SealedEnvelopeError::new(500, E_SEALED_ENVELOPE_INVALID, "OS CSPRNG unavailable")
    })?;
    Ok(hex::encode(raw))
}

/// One HPKE-sealed item inside a [`SealedSecretTransferPackage`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SealedTransferItem {
    /// Non-secret identifier (secret key name or provider home name).
    pub label: String,
    /// Per-item `client_op_id` bound into the envelope's HPKE AAD.
    pub client_op_id: String,
    pub envelope: HostSealEnvelope,
}

/// End-to-end HPKE-sealed package for opt-in `imp state migrate --cutover --secrets=transfer`
/// (`specs/cloud.md` §4.4). Contains zero plaintext credentials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SealedSecretTransferPackage {
    pub target_instance_id: String,
    pub secret_envelopes: Vec<SealedTransferItem>,
    pub provider_envelopes: Vec<SealedTransferItem>,
    pub transferred_keys: Vec<String>,
    pub transferred_providers: Vec<String>,
}

/// Inputs for [`HpkeSecretTransfer::seal_package`].
#[derive(Debug, Clone)]
pub struct SecretTransferRequest {
    pub target_seal_key: HostSealPublicKey,
    pub target_store_uid: String,
    pub target_instance_id: String,
    pub expected_instance_id: String,
    pub client_op_id: String,
    /// Selected secret key names to transfer; when empty, transfers all stored non-runner keys.
    pub secret_keys: Vec<String>,
    /// Selected `provider-homes/<name>` credential bundles to transfer.
    pub include_provider_auth: Vec<String>,
    pub provider_homes_dir: Option<PathBuf>,
    pub now_ms: i64,
    pub exp_ms: i64,
}

/// Inputs for [`HpkeSecretTransfer::install_package`].
pub struct InstallTransferRequest<'a> {
    pub keyring: &'a HostSealKeyring,
    pub secret_store: &'a SecretStore,
    pub provider_homes_dir: Option<&'a Path>,
    pub package: &'a SealedSecretTransferPackage,
    pub store_uid: &'a str,
    pub expected_instance_id: &'a str,
    pub now_ms: i64,
}

/// Verified outcome returned after applying a sealed secret transfer (matches C4's contract).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretTransferOutcome {
    pub transferred_keys: Vec<String>,
    pub transferred_providers: Vec<String>,
    pub verified: bool,
}

/// Transport/verification hook delivering a [`SealedSecretTransferPackage`] to a target host and
/// executing target `setup.verify` (zero-sibling-dep seam for C4's `--secrets=transfer`).
pub trait SecretTransferHook: Send + Sync {
    fn deliver_and_verify(
        &self,
        package: &SealedSecretTransferPackage,
    ) -> Result<SecretTransferOutcome, String>;
}

/// Pure-Rust HPKE helper implementing `specs/cloud.md` §4.4 `--secrets=transfer` packing and
/// atomic `0600` installation without ever deleting source credentials or writing plaintext to
/// `Store`.
pub struct HpkeSecretTransfer;

impl HpkeSecretTransfer {
    /// Seals selected `SecretStore` slots and validated `0600` `provider-homes/<p>` bundles under
    /// `req.target_seal_key` after verifying `DoorClass::OneWay` confirmation and pinned
    /// `instance_id`. Source credentials are never modified or deleted.
    pub fn seal_package(
        source_store: &SecretStore,
        gate: &OneWayGate,
        req: &SecretTransferRequest,
    ) -> Result<SealedSecretTransferPackage, SealedEnvelopeError> {
        gate.require("transfer HPKE-sealed secrets to migration target")
            .map_err(SealedEnvelopeError::forbidden)?;
        require_strict_hpke_alg(&req.target_seal_key.alg)?;
        if req.expected_instance_id.trim().is_empty()
            || req
                .target_instance_id
                .as_bytes()
                .ct_eq(req.expected_instance_id.as_bytes())
                .unwrap_u8()
                != 1
        {
            return Err(SealedEnvelopeError::transfer(
                "target instance_id does not match pinned expected_instance_id",
            ));
        }
        if req.now_ms >= req.target_seal_key.expires_at_ms {
            return Err(SealedEnvelopeError::expired("target host seal key has expired"));
        }
        validate_sealed_freshness(req.now_ms, req.exp_ms)?;

        let mut wanted = BTreeSet::new();
        for raw in &req.secret_keys {
            wanted.insert(validate_secret_key(raw).map_err(SealedEnvelopeError::transfer)?);
        }

        let mut secret_envelopes = Vec::new();
        let mut transferred_keys_set = BTreeSet::new();
        {
            let lk = store_lock(&source_store.state_dir);
            let _guard = lk.lock().unwrap_or_else(|e| e.into_inner());
            if source_store.meta_path().exists() {
                let meta = source_store
                    .load_meta_locked()
                    .map_err(SealedEnvelopeError::transfer)?;
                let mut vault_cache = None;
                let mut idx = 0usize;
                for (slot, rec) in &meta.entries {
                    if rec.runner_scope.is_some() || rec.backend == SecretBackend::Environment {
                        continue;
                    }
                    if !wanted.is_empty() && !wanted.contains(&rec.key) {
                        continue;
                    }
                    let Some(val) = source_store
                        .read_slot_locked(slot, rec.backend, &mut vault_cache)
                        .map_err(SealedEnvelopeError::transfer)?
                    else {
                        return Err(SealedEnvelopeError::transfer(format!(
                            "stored secret slot for '{}' is missing backing value",
                            rec.key
                        )));
                    };
                    let mut payload = SecretSlotTransferPayload {
                        key: rec.key.clone(),
                        scope: rec.scope.clone(),
                        owner_plugin: rec.owner_plugin.clone(),
                        allowed_peers: rec.allowed_peers.clone(),
                        value: val.as_str().to_string(),
                        exp_ms: req.exp_ms,
                        nonce: mint_random_nonce()?,
                    };
                    let encoded = serde_json::to_vec(&payload).map(Zeroizing::new);
                    let _zero_val = Zeroizing::new(std::mem::take(&mut payload.value));
                    let encoded = encoded.map_err(|_| {
                        SealedEnvelopeError::transfer("failed to encode secret transfer payload")
                    })?;
                    let item_op_id = format!("{}:secret:{idx}", req.client_op_id);
                    idx += 1;
                    let envelope = seal_host_envelope(
                        &req.target_seal_key,
                        &req.target_store_uid,
                        &item_op_id,
                        OP_SECRET_TRANSFER_SLOT,
                        encoded.as_slice(),
                    )?;
                    transferred_keys_set.insert(rec.key.clone());
                    secret_envelopes.push(SealedTransferItem {
                        label: rec.key.clone(),
                        client_op_id: item_op_id,
                        envelope,
                    });
                }
            }
        }
        for k in &wanted {
            if !transferred_keys_set.contains(k) {
                return Err(SealedEnvelopeError::transfer(format!(
                    "requested secret key '{k}' is not stored in source SecretStore"
                )));
            }
        }

        let mut provider_envelopes = Vec::new();
        let mut transferred_providers = Vec::new();
        if !req.include_provider_auth.is_empty() {
            let homes_dir = req.provider_homes_dir.as_deref().ok_or_else(|| {
                SealedEnvelopeError::transfer(
                    "provider_homes_dir is required when include_provider_auth is non-empty",
                )
            })?;
            let mut seen_providers = BTreeSet::new();
            for (idx, raw_provider) in req.include_provider_auth.iter().enumerate() {
                let provider =
                    validate_provider_home_name(raw_provider).map_err(SealedEnvelopeError::transfer)?;
                if !seen_providers.insert(provider.clone()) {
                    continue;
                }
                let files = collect_provider_home_files(homes_dir, &provider)
                    .map_err(SealedEnvelopeError::transfer)?;
                let mut payload = ProviderHomeBundlePayload {
                    provider: provider.clone(),
                    files,
                    exp_ms: req.exp_ms,
                    nonce: mint_random_nonce()?,
                };
                let encoded = serde_json::to_vec(&payload).map(Zeroizing::new);
                for f in &mut payload.files {
                    let _zero = Zeroizing::new(std::mem::take(&mut f.data_b64));
                }
                let encoded = encoded.map_err(|_| {
                    SealedEnvelopeError::transfer("failed to encode provider-home bundle")
                })?;
                let item_op_id = format!("{}:provider:{idx}", req.client_op_id);
                let envelope = seal_host_envelope(
                    &req.target_seal_key,
                    &req.target_store_uid,
                    &item_op_id,
                    OP_SECRET_TRANSFER_PROVIDER_HOME,
                    encoded.as_slice(),
                )?;
                transferred_providers.push(provider.clone());
                provider_envelopes.push(SealedTransferItem {
                    label: provider,
                    client_op_id: item_op_id,
                    envelope,
                });
            }
        }

        Ok(SealedSecretTransferPackage {
            target_instance_id: req.target_instance_id.clone(),
            secret_envelopes,
            provider_envelopes,
            transferred_keys: transferred_keys_set.into_iter().collect(),
            transferred_providers,
        })
    }

    /// Seals a package and delegates delivery + target `setup.verify` to `hook`.
    pub fn transfer_and_verify(
        source_store: &SecretStore,
        gate: &OneWayGate,
        req: &SecretTransferRequest,
        hook: &dyn SecretTransferHook,
    ) -> Result<SecretTransferOutcome, SealedEnvelopeError> {
        let pkg = Self::seal_package(source_store, gate, req)?;
        let outcome = hook.deliver_and_verify(&pkg).map_err(SealedEnvelopeError::transfer)?;
        if !outcome.verified {
            return Err(SealedEnvelopeError::transfer(
                "target setup.verify failed after sealed secret transfer",
            ));
        }
        Ok(outcome)
    }

    /// Opens and validates every envelope in `req.package` (before mutating disk) and atomically
    /// installs secrets into `req.secret_store` and provider-home files at `0600` inside `0700`
    /// directories. Callers MUST subsequently execute `setup.verify` before setting `verified`.
    pub fn install_package(
        req: InstallTransferRequest<'_>,
    ) -> Result<SecretTransferOutcome, SealedEnvelopeError> {
        if req.expected_instance_id.trim().is_empty()
            || req
                .package
                .target_instance_id
                .as_bytes()
                .ct_eq(req.expected_instance_id.as_bytes())
                .unwrap_u8()
                != 1
        {
            return Err(SealedEnvelopeError::transfer(
                "transfer package target_instance_id mismatch",
            ));
        }
        if !req.package.provider_envelopes.is_empty() && req.provider_homes_dir.is_none() {
            return Err(SealedEnvelopeError::transfer(
                "provider_homes_dir is required to install provider-home bundles",
            ));
        }

        let mut pending_secrets = Vec::with_capacity(req.package.secret_envelopes.len());
        for item in &req.package.secret_envelopes {
            let pt = req.keyring.open_and_consume(OpenEnvelopeRequest {
                envelope: &item.envelope,
                store_uid: req.store_uid,
                client_op_id: &item.client_op_id,
                op: OP_SECRET_TRANSFER_SLOT,
                now_ms: req.now_ms,
                max_ciphertext_bytes: 64 * 1024,
            })?;
            let mut payload: SecretSlotTransferPayload = serde_json::from_slice(&pt)
                .map_err(|_| SealedEnvelopeError::invalid("invalid secret transfer payload"))?;
            let val = Zeroizing::new(std::mem::take(&mut payload.value));
            let key = validate_secret_key(&payload.key).map_err(SealedEnvelopeError::transfer)?;
            if key != item.label {
                return Err(SealedEnvelopeError::transfer(
                    "secret transfer envelope label does not match payload key",
                ));
            }
            let scope = payload.scope.validated().map_err(SealedEnvelopeError::transfer)?;
            let opts = SetSecretOptions {
                scope,
                owner_plugin: payload.owner_plugin,
                allowed_peers: payload.allowed_peers,
            };
            pending_secrets.push((key, val, opts));
        }

        let mut pending_providers = Vec::with_capacity(req.package.provider_envelopes.len());
        for item in &req.package.provider_envelopes {
            let pt = req.keyring.open_and_consume(OpenEnvelopeRequest {
                envelope: &item.envelope,
                store_uid: req.store_uid,
                client_op_id: &item.client_op_id,
                op: OP_SECRET_TRANSFER_PROVIDER_HOME,
                now_ms: req.now_ms,
                max_ciphertext_bytes: MAX_SEALED_ENVELOPE_CT_BYTES,
            })?;
            let payload: ProviderHomeBundlePayload = serde_json::from_slice(&pt)
                .map_err(|_| SealedEnvelopeError::invalid("invalid provider-home payload"))?;
            let provider = validate_provider_home_name(&payload.provider)
                .map_err(SealedEnvelopeError::transfer)?;
            if provider != item.label {
                return Err(SealedEnvelopeError::transfer(
                    "provider-home envelope label does not match payload provider",
                ));
            }
            pending_providers.push((provider, payload.files));
        }

        let mut transferred_keys = BTreeSet::new();
        for (key, val, opts) in pending_secrets {
            req.secret_store
                .set_secret(&key, val.as_str(), opts)
                .map_err(SealedEnvelopeError::transfer)?;
            transferred_keys.insert(key);
        }
        let mut transferred_providers = Vec::with_capacity(pending_providers.len());
        if let Some(homes_dir) = req.provider_homes_dir {
            for (provider, mut files) in pending_providers {
                let res = install_provider_home_files(homes_dir, &provider, &mut files);
                for f in &mut files {
                    let _zero = Zeroizing::new(std::mem::take(&mut f.data_b64));
                }
                res.map_err(SealedEnvelopeError::transfer)?;
                transferred_providers.push(provider);
            }
        }

        Ok(SecretTransferOutcome {
            transferred_keys: transferred_keys.into_iter().collect(),
            transferred_providers,
            verified: false,
        })
    }
}

#[cfg(test)]
mod m42_runner_vault_tests {
    use super::*;

    #[test]
    fn runner_vault_scope_validation_and_isolation() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = SecretStore::vault_only(dir.path().join("state"));

        let alice = RunnerVaultScope::personal("human:alice").unwrap();
        let bob = RunnerVaultScope::personal("bob").unwrap();
        let team = RunnerVaultScope::shared("store-team-1").unwrap();
        assert_eq!(alice.label(), "personal:alice");
        assert_eq!(bob.label(), "personal:bob");
        assert_eq!(team.label(), "shared:store-team-1");

        // Reject malformed / collision-prone IDs fail-closed.
        assert!(RunnerVaultScope::personal("alice--ops").is_err());
        assert!(RunnerVaultScope::personal("../escape").is_err());
        assert!(RunnerVaultScope::shared("../escape").is_err());
        assert!(RunnerVaultScope::parse("global:all").is_err());

        store.set_runner_secret(&alice, "DEPLOY_KEY", "alice-secret-val").unwrap();
        store.set_runner_secret(&bob, "DEPLOY_KEY", "bob-secret-val").unwrap();
        store.set_runner_secret(&team, "TEAM_TOKEN", "team-secret-val").unwrap();

        // Same-scope reads succeed with strictly isolated values.
        assert_eq!(
            store.get_runner_secret(&alice, &alice, "DEPLOY_KEY").unwrap().as_deref().map(String::as_str),
            Some("alice-secret-val")
        );
        assert_eq!(
            store.get_runner_secret(&bob, &bob, "DEPLOY_KEY").unwrap().as_deref().map(String::as_str),
            Some("bob-secret-val")
        );
        assert_eq!(
            store.get_runner_secret(&team, &team, "TEAM_TOKEN").unwrap().as_deref().map(String::as_str),
            Some("team-secret-val")
        );
        // Shared vault does not contain Alice's key even by same name.
        assert_eq!(store.get_runner_secret(&team, &team, "DEPLOY_KEY").unwrap(), None);

        // Cross-scope reads fail closed with E_VAULT_CROSS_SCOPE_DENIED.
        let err_shared_to_alice = store.get_runner_secret(&team, &alice, "DEPLOY_KEY").unwrap_err();
        assert!(err_shared_to_alice.contains("E_VAULT_CROSS_SCOPE_DENIED"), "{err_shared_to_alice}");

        let err_alice_to_bob = store.get_runner_secret(&alice, &bob, "DEPLOY_KEY").unwrap_err();
        assert!(err_alice_to_bob.contains("E_VAULT_CROSS_SCOPE_DENIED"), "{err_alice_to_bob}");

        let err_bob_to_team = store.get_runner_secret(&bob, &team, "TEAM_TOKEN").unwrap_err();
        assert!(err_bob_to_team.contains("E_VAULT_CROSS_SCOPE_DENIED"), "{err_bob_to_team}");

        // Physically separate master keys and vault files exist per runner scope.
        let alice_vault = store.runner_vault(&alice).unwrap();
        let bob_vault = store.runner_vault(&bob).unwrap();
        let team_vault = store.runner_vault(&team).unwrap();
        assert_ne!(alice_vault.state_dir(), bob_vault.state_dir());
        assert_ne!(alice_vault.state_dir(), team_vault.state_dir());
        assert!(alice_vault.state_dir().join(VAULT_FILENAME).is_file());
        assert!(team_vault.state_dir().join(VAULT_FILENAME).is_file());
        assert!(alice_vault
            .get_for_scope(&bob, "DEPLOY_KEY")
            .unwrap_err()
            .contains("E_VAULT_CROSS_SCOPE_DENIED"));

        // Scoped env materialization never includes ambient or cross-scope secrets.
        let env = store
            .resolve_scoped_env_for_runner(&alice, &[("DEPLOY_KEY", "DEPLOY_KEY"), ("TEAM_TOKEN", "TEAM_TOKEN")])
            .unwrap();
        assert_eq!(env.len(), 1);
        assert_eq!(env[0].env_var(), "DEPLOY_KEY");
        assert_eq!(env[0].expose_secret(), "alice-secret-val");

        // Top-level list_secrets() stays isolated from runner vaults.
        assert!(store.list_secrets().unwrap().is_empty());
        assert_eq!(store.list_runner_secrets(&alice, &alice).unwrap().len(), 1);
        assert!(store.list_runner_secrets(&team, &alice).is_err());
    }

    #[test]
    fn runner_vault_scope_rejects_all_reserved_member_ids() {
        let reserved = impromptu_store::policy::RESERVED_MEMBER_IDS;
        assert_eq!(reserved.len(), 13);
        for &tok in reserved {
            let upper = tok.to_ascii_uppercase();
            let mut chars = tok.chars();
            let mixed = match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => String::new(),
            };
            for candidate in [
                tok.to_string(),
                upper.clone(),
                mixed.clone(),
                format!("human:{tok}"),
                format!("human:{mixed}"),
                format!(" HUMAN:{upper} "),
            ] {
                assert!(
                    RunnerVaultScope::personal(&candidate).is_err(),
                    "expected reserved personal vault scope '{candidate}' to fail"
                );
                assert!(
                    RunnerVaultScope::Personal(candidate.clone()).validated().is_err(),
                    "expected deserialized reserved personal vault scope '{candidate}' to fail"
                );
            }
            assert!(
                RunnerVaultScope::parse(&format!("personal:{tok}")).is_err(),
                "expected parse('personal:{tok}') to fail"
            );
        }
        // Valid mixed-case non-reserved human principal still normalizes cleanly.
        assert_eq!(RunnerVaultScope::personal(" human:Alice ").unwrap().label(), "personal:alice");
        // Shared vault token grammar remains unchanged.
        assert_eq!(RunnerVaultScope::shared("team").unwrap().label(), "shared:team");
    }
}
