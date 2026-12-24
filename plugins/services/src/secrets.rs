//! 3-tier secure secret storage (`OS Keychain` -> `0600` ChaCha20-Poly1305 AEAD local vault ->
//! read-only ambient env fallback), `DoorClass::OneWay` cross-plugin grant enforcement,
//! irreversible HMAC-SHA256 bucket fingerprinting, runtime literal redaction registration, and
//! scoped post-scrub child-env materialization.

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use impromptu_core::child::{
    is_forbidden_secret_env_name, is_valid_secret_env_name, scrub_std_child_env, ScopedSecretEnv,
};
use impromptu_core::plugin::{
    validate_plugin_name, ManifestSetup, SetupSecretDecl, SetupValidateSpec,
};
use impromptu_core::redact::{
    redact_secrets, register_secret_literal, unregister_secret_literal,
    unregister_secret_literals_with_prefix,
};
use impromptu_store::epoch_now_ms;
use impromptu_turn::DoorClass;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::Sha256;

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

/// Write-only, plaintext-free metadata record for a stored secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SecretMetadata {
    pub key: String,
    pub scope: SecretScope,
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
    /// Opens the default host secret store rooted at `impromptu_core::config::state_dir()`.
    /// Uses OS keychain primary (`Keychain` -> `0600` AEAD `Vault` -> read-only `Environment`);
    /// when `IMP_SECRET_BACKEND=vault` is set (headless CI / forced local vault), uses the `0600`
    /// AEAD vault directly without shelling out to OS keychain helpers.
    pub fn default_host() -> Self {
        Self::default_host_in(impromptu_core::config::state_dir())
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
