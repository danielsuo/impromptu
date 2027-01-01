//! Fail-closed content-hashed UI hot-reload bundle manifest, Ed25519 signature
//! check, interpreted-asset allowlist (Apple Guideline 2.5.2), and atomic
//! `Application Support/ui-bundles/` staging, pointer swap, and rollback.

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

pub const UI_BUNDLE_MANIFEST_FILE: &str = "ui-bundle-manifest.json";
pub const UI_BUNDLE_SCHEMA_VERSION: u32 = 1;
pub const UI_BUNDLE_BOOT_TIMEOUT_MS: u64 = 4_000;
pub const MAX_UI_BUNDLE_FILES: usize = 2_048;
pub const MAX_UI_BUNDLE_FILE_BYTES: u64 = 4 * 1024 * 1024;
pub const MAX_UI_BUNDLE_TOTAL_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_UI_VERSION_LEN: usize = 64;

const ALLOWED_EXTENSIONS: &[&str] = &[
    "html",
    "js",
    "mjs",
    "css",
    "json",
    "svg",
    "png",
    "jpg",
    "jpeg",
    "webp",
    "ico",
    "woff2",
    "woff",
    "webmanifest",
    "txt",
];

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct AssetManifestEntry {
    pub sha256: String,
    pub sha16: String,
    pub bytes: u64,
    pub gzip_bytes: u64,
    pub mime: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct AssetManifest {
    pub schema_version: u32,
    pub asset_manifest_hash: String,
    pub ui_version: String,
    pub assets: BTreeMap<String, AssetManifestEntry>,
}

fn compute_asset_manifest_hash(assets: &BTreeMap<String, AssetManifestEntry>) -> String {
    let mut hasher = Sha256::new();
    for (key, entry) in assets {
        let record = format!(
            "{key}\0{}\0{}\0{}\0{}\0{}\n",
            entry.sha256, entry.sha16, entry.bytes, entry.gzip_bytes, entry.mime
        );
        hasher.update(record.as_bytes());
    }
    let digest = hasher.finalize();
    hex::encode(&digest[..8])
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiBundleFileEntry {
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiBundlePluginEntry {
    pub files: usize,
    pub hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiBundleManifest {
    pub asset_manifest_hash: String,
    pub files: BTreeMap<String, UiBundleFileEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_id: Option<String>,
    pub min_app_version: String,
    pub plugins: BTreeMap<String, UiBundlePluginEntry>,
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    pub ui_version: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiBundleSource {
    Bundled,
    HotReload,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiBundleCacheState {
    pub schema_version: u32,
    pub active_source: UiBundleSource,
    pub active_version: String,
    pub bundled_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_boot_version: Option<String>,
    pub pinned_to_bundled: bool,
    #[serde(default)]
    pub quarantined_versions: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiBundleActivation {
    pub ui_version: String,
    pub active_dir: PathBuf,
    pub current_link: PathBuf,
    pub boot_timeout_ms: u64,
}

/// Parses a strict `MAJOR.MINOR.PATCH` semantic version.
pub fn parse_semver(raw: &str) -> Result<(u64, u64, u64), String> {
    let parts: Vec<&str> = raw.split('.').collect();
    if parts.len() != 3 {
        return Err(format!("invalid semver '{raw}': expected X.Y.Z"));
    }
    let parse_part = |s: &str| -> Result<u64, String> {
        if s.is_empty()
            || (s.len() > 1 && s.starts_with('0'))
            || !s.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(format!("invalid semver component '{s}' in '{raw}'"));
        }
        s.parse::<u64>()
            .map_err(|e| format!("invalid semver component '{s}': {e}"))
    };
    Ok((
        parse_part(parts[0])?,
        parse_part(parts[1])?,
        parse_part(parts[2])?,
    ))
}

pub fn is_valid_ui_version(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= MAX_UI_VERSION_LEN
        && !raw.starts_with('.')
        && !raw.starts_with('-')
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && !raw.contains("..")
}

fn is_lower_hex(raw: &str, expected_len: usize) -> bool {
    raw.len() == expected_len
        && raw
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_safe_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && !seg.starts_with('.')
        && !seg
            .bytes()
            .any(|b| b.is_ascii_control() || b == b'\\' || b == b'/')
}

/// Validates a confined relative file path inside a UI hot-reload bundle.
/// Rejects traversal, hidden segments, non-`ui/`/`plugins/`/`www/` trees, and any
/// native/executable/WASM/script extension (Apple Guideline 2.5.2).
pub fn is_allowed_ui_bundle_path(rel: &str) -> bool {
    if rel.is_empty()
        || rel.starts_with('/')
        || rel.ends_with('/')
        || rel.contains('\\')
        || rel.contains("//")
        || rel.contains('%')
    {
        return false;
    }
    let segs: Vec<&str> = rel.split('/').collect();
    if segs.len() < 2 || !segs.iter().all(|s| is_safe_segment(s)) {
        return false;
    }
    match segs.as_slice() {
        ["plugins", plugin, "plugin.toml"] => plugin
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-')),
        ["ui" | "www", ..] => has_allowed_extension(segs[segs.len() - 1]),
        ["plugins", plugin, sub, tail @ ..]
            if !tail.is_empty() && matches!(*sub, "ui" | "assets") =>
        {
            plugin
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
                && has_allowed_extension(segs[segs.len() - 1])
        }
        _ => false,
    }
}

fn has_allowed_extension(filename: &str) -> bool {
    let Some((_, ext)) = filename.rsplit_once('.') else {
        return false;
    };
    let lower = ext.to_ascii_lowercase();
    ALLOWED_EXTENSIONS.contains(&lower.as_str())
}

impl UiBundleManifest {
    /// Canonical UTF-8 payload covered by the optional Ed25519 signature.
    pub fn canonical_signing_payload(&self) -> Result<Vec<u8>, String> {
        #[derive(Serialize)]
        struct UnsignedView<'a> {
            asset_manifest_hash: &'a str,
            files: &'a BTreeMap<String, UiBundleFileEntry>,
            #[serde(skip_serializing_if = "Option::is_none")]
            key_id: Option<&'a str>,
            min_app_version: &'a str,
            plugins: &'a BTreeMap<String, UiBundlePluginEntry>,
            schema_version: u32,
            ui_version: &'a str,
        }
        let view = UnsignedView {
            asset_manifest_hash: &self.asset_manifest_hash,
            files: &self.files,
            key_id: self.key_id.as_deref(),
            min_app_version: &self.min_app_version,
            plugins: &self.plugins,
            schema_version: self.schema_version,
            ui_version: &self.ui_version,
        };
        serde_json::to_vec(&view).map_err(|e| format!("serialize signing payload: {e}"))
    }

    /// Validates all structural, budget, version, and Guideline 2.5.2 invariants.
    pub fn validate(&self, current_app_version: Option<&str>) -> Result<(), String> {
        if self.schema_version != UI_BUNDLE_SCHEMA_VERSION {
            return Err(format!(
                "unsupported ui-bundle-manifest schema_version {} (expected {UI_BUNDLE_SCHEMA_VERSION})",
                self.schema_version
            ));
        }
        if !is_valid_ui_version(&self.ui_version) {
            return Err(format!("invalid ui_version '{}'", self.ui_version));
        }
        if !is_lower_hex(&self.asset_manifest_hash, 16) {
            return Err(format!(
                "invalid asset_manifest_hash '{}' (expected 16 lowercase hex chars)",
                self.asset_manifest_hash
            ));
        }
        let min_ver = parse_semver(&self.min_app_version)?;
        if let Some(app_ver_raw) = current_app_version {
            let app_ver = parse_semver(app_ver_raw)?;
            if app_ver < min_ver {
                return Err(format!(
                    "ui bundle requires min_app_version {} (current app is {app_ver_raw})",
                    self.min_app_version
                ));
            }
        }
        if self.files.is_empty() || self.files.len() > MAX_UI_BUNDLE_FILES {
            return Err(format!(
                "ui bundle file count {} out of range 1..={MAX_UI_BUNDLE_FILES}",
                self.files.len()
            ));
        }
        if !self.files.contains_key("ui/dist/asset_manifest.json") {
            return Err("ui bundle missing required 'ui/dist/asset_manifest.json'".into());
        }
        if !self.files.contains_key("ui/dist/theme.css") {
            return Err("ui bundle missing required 'ui/dist/theme.css'".into());
        }
        let mut total_bytes: u64 = 0;
        for (rel, entry) in &self.files {
            if !is_allowed_ui_bundle_path(rel) {
                return Err(format!("disallowed ui bundle path '{rel}'"));
            }
            if entry.bytes > MAX_UI_BUNDLE_FILE_BYTES {
                return Err(format!(
                    "ui bundle file '{rel}' exceeds per-file cap ({} > {MAX_UI_BUNDLE_FILE_BYTES})",
                    entry.bytes
                ));
            }
            if !is_lower_hex(&entry.sha256, 64) {
                return Err(format!("invalid sha256 digest for '{rel}'"));
            }
            total_bytes = total_bytes.saturating_add(entry.bytes);
            if total_bytes > MAX_UI_BUNDLE_TOTAL_BYTES {
                return Err(format!(
                    "ui bundle total size exceeds cap ({total_bytes} > {MAX_UI_BUNDLE_TOTAL_BYTES})"
                ));
            }
        }
        for (plugin, meta) in &self.plugins {
            if plugin.is_empty()
                || !plugin.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-')
                })
            {
                return Err(format!(
                    "invalid plugin id '{plugin}' in ui bundle manifest"
                ));
            }
            if !is_lower_hex(&meta.hash, 16) || meta.files == 0 {
                return Err(format!(
                    "invalid plugin entry '{plugin}' in ui bundle manifest"
                ));
            }
        }
        if let Some(ref kid) = self.key_id {
            if !is_valid_ui_version(kid) {
                return Err(format!("invalid key_id '{kid}'"));
            }
        }
        if let Some(ref sig) = self.signature {
            if !is_lower_hex(sig, 128) {
                return Err(
                    "invalid Ed25519 signature encoding (expected 128 lowercase hex chars)".into(),
                );
            }
        }
        Ok(())
    }
}

fn parse_signing_key_seed_hex(secret_seed_hex: &str) -> Result<SigningKey, String> {
    let raw = hex::decode(secret_seed_hex.trim())
        .map_err(|e| format!("decode Ed25519 signing seed: {e}"))?;
    let seed: [u8; 32] = raw
        .try_into()
        .map_err(|_| "Ed25519 signing seed must be exactly 32 bytes (64 hex chars)".to_string())?;
    Ok(SigningKey::from_bytes(&seed))
}

/// Derives the 64-character lowercase hex Ed25519 verifying public key for a
/// 32-byte (64-hex) private signing seed without printing or persisting the seed.
pub fn derive_ed25519_public_key_hex(secret_seed_hex: &str) -> Result<String, String> {
    let signing = parse_signing_key_seed_hex(secret_seed_hex)?;
    Ok(hex::encode(signing.verifying_key().to_bytes()))
}

/// Signs `manifest` in place with a 32-byte Ed25519 secret key seed (64-hex)
/// and returns the corresponding 64-hex lowercase Ed25519 verifying key.
pub fn sign_ui_bundle_manifest(
    manifest: &mut UiBundleManifest,
    secret_seed_hex: &str,
    key_id: Option<String>,
) -> Result<String, String> {
    if let Some(ref kid) = key_id {
        if !is_valid_ui_version(kid) {
            return Err(format!("invalid signature key_id '{kid}'"));
        }
    }
    let signing = parse_signing_key_seed_hex(secret_seed_hex)?;
    manifest.key_id = key_id;
    manifest.signature = None;
    let payload = manifest.canonical_signing_payload()?;
    let public_key_hex = hex::encode(signing.verifying_key().to_bytes());
    let sig: Signature = signing.sign(&payload);
    manifest.signature = Some(hex::encode(sig.to_bytes()));
    Ok(public_key_hex)
}

/// Verifies `manifest`'s Ed25519 signature against a 32-byte public key (64 lowercase hex).
pub fn verify_manifest_signature(
    manifest: &UiBundleManifest,
    public_key_hex: &str,
) -> Result<(), String> {
    let sig_hex = manifest
        .signature
        .as_deref()
        .ok_or_else(|| "ui bundle manifest is unsigned (signature required)".to_string())?;
    let trimmed_pub = public_key_hex.trim();
    if !is_lower_hex(trimmed_pub, 64) {
        return Err("Ed25519 public key must be 64 lowercase hex chars".to_string());
    }
    let pub_raw =
        hex::decode(trimmed_pub).map_err(|e| format!("decode Ed25519 public key: {e}"))?;
    let pub_bytes: [u8; 32] = pub_raw
        .try_into()
        .map_err(|_| "Ed25519 public key must be exactly 32 bytes (64 hex chars)".to_string())?;
    let sig_raw = hex::decode(sig_hex).map_err(|e| format!("decode Ed25519 signature: {e}"))?;
    let sig_bytes: [u8; 64] = sig_raw
        .try_into()
        .map_err(|_| "Ed25519 signature must be exactly 64 bytes (128 hex chars)".to_string())?;
    let verifying = VerifyingKey::from_bytes(&pub_bytes)
        .map_err(|e| format!("invalid Ed25519 public key: {e}"))?;
    let sig = Signature::from_bytes(&sig_bytes);
    let payload = manifest.canonical_signing_payload()?;
    verifying
        .verify(&payload, &sig)
        .map_err(|_| "ui bundle manifest Ed25519 signature verification failed".to_string())
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex::encode(h.finalize())
}

fn collect_regular_files_no_symlinks(
    root: &Path,
    cur: &Path,
    out: &mut BTreeSet<String>,
) -> Result<(), String> {
    let entries = fs::read_dir(cur).map_err(|e| format!("read_dir {}: {e}", cur.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("read_dir entry {}: {e}", cur.display()))?;
        let path = entry.path();
        let meta =
            fs::symlink_metadata(&path).map_err(|e| format!("stat {}: {e}", path.display()))?;
        if meta.file_type().is_symlink() {
            return Err(format!(
                "symlink forbidden in ui bundle: {}",
                path.display()
            ));
        }
        if meta.is_dir() {
            collect_regular_files_no_symlinks(root, &path, out)?;
        } else if meta.is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(|e| format!("strip_prefix {}: {e}", path.display()))?
                .to_str()
                .ok_or_else(|| format!("non-UTF-8 path in ui bundle: {}", path.display()))?
                .replace('\\', "/");
            if rel != UI_BUNDLE_MANIFEST_FILE {
                out.insert(rel);
            }
        } else {
            return Err(format!(
                "non-regular entry forbidden in ui bundle: {}",
                path.display()
            ));
        }
    }
    Ok(())
}

/// Verifies an on-disk `ui-bundle` directory fail-closed: manifest schema,
/// optional app-version floor, optional Ed25519 signature, zero symlinks, zero
/// unlisted or missing files, exact byte counts, exact SHA-256 per file, and
/// valid `ui/dist/asset_manifest.json` matching `asset_manifest_hash`.
pub fn verify_ui_bundle_dir(
    bundle_dir: &Path,
    current_app_version: Option<&str>,
    required_public_key_hex: Option<&str>,
) -> Result<UiBundleManifest, String> {
    let meta = fs::symlink_metadata(bundle_dir)
        .map_err(|e| format!("stat ui bundle {}: {e}", bundle_dir.display()))?;
    if !meta.is_dir() {
        return Err(format!(
            "ui bundle path is not a directory: {}",
            bundle_dir.display()
        ));
    }
    let canon = fs::canonicalize(bundle_dir)
        .map_err(|e| format!("canonicalize ui bundle {}: {e}", bundle_dir.display()))?;
    let manifest_path = canon.join(UI_BUNDLE_MANIFEST_FILE);
    let m_meta = fs::symlink_metadata(&manifest_path)
        .map_err(|e| format!("missing {}: {e}", manifest_path.display()))?;
    if m_meta.file_type().is_symlink() || !m_meta.is_file() {
        return Err(format!(
            "{} must be a regular file",
            manifest_path.display()
        ));
    }
    let raw = fs::read_to_string(&manifest_path)
        .map_err(|e| format!("read {}: {e}", manifest_path.display()))?;
    let manifest: UiBundleManifest = serde_json::from_str(&raw)
        .map_err(|e| format!("parse {}: {e}", manifest_path.display()))?;
    manifest.validate(current_app_version)?;
    if let Some(pk) = required_public_key_hex {
        verify_manifest_signature(&manifest, pk)?;
    }

    let mut actual_files = BTreeSet::new();
    collect_regular_files_no_symlinks(&canon, &canon, &mut actual_files)?;
    let expected_files: BTreeSet<String> = manifest.files.keys().cloned().collect();
    if let Some(missing) = expected_files.difference(&actual_files).next() {
        return Err(format!("ui bundle missing declared file '{missing}'"));
    }
    if let Some(extra) = actual_files.difference(&expected_files).next() {
        return Err(format!("ui bundle contains undeclared file '{extra}'"));
    }

    for (rel, entry) in &manifest.files {
        let p = canon.join(rel);
        let bytes = fs::read(&p).map_err(|e| format!("read '{rel}': {e}"))?;
        if bytes.len() as u64 != entry.bytes {
            return Err(format!(
                "size mismatch for '{rel}': expected {} bytes, got {}",
                entry.bytes,
                bytes.len()
            ));
        }
        let actual_sha = sha256_hex(&bytes);
        if actual_sha != entry.sha256 {
            return Err(format!(
                "sha256 mismatch for '{rel}': expected {}, got {actual_sha}",
                entry.sha256
            ));
        }
    }

    let am_raw = fs::read_to_string(canon.join("ui/dist/asset_manifest.json"))
        .map_err(|e| format!("read ui/dist/asset_manifest.json: {e}"))?;
    let am: AssetManifest = serde_json::from_str(&am_raw)
        .map_err(|e| format!("invalid ui/dist/asset_manifest.json: {e}"))?;
    let computed_am_hash = compute_asset_manifest_hash(&am.assets);
    if am.schema_version != 1
        || am.asset_manifest_hash != computed_am_hash
        || am.ui_version != am.asset_manifest_hash
    {
        return Err(format!(
            "ui/dist/asset_manifest.json failed canonical digest verification (expected {computed_am_hash})"
        ));
    }
    if am.asset_manifest_hash != manifest.asset_manifest_hash {
        return Err(format!(
            "asset_manifest_hash mismatch: manifest={} vs ui/dist/asset_manifest.json={}",
            manifest.asset_manifest_hash, am.asset_manifest_hash
        ));
    }

    Ok(manifest)
}

pub(crate) fn write_atomic_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("path has no parent: {}", path.display()))?;
    fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)
        .map_err(|e| format!("create temp file in {}: {e}", parent.display()))?;
    tmp.write_all(bytes)
        .map_err(|e| format!("write temp file for {}: {e}", path.display()))?;
    tmp.as_file()
        .sync_all()
        .map_err(|e| format!("fsync temp file for {}: {e}", path.display()))?;
    tmp.persist(path)
        .map_err(|e| format!("atomic rename to {}: {e}", path.display()))?;
    Ok(())
}

#[cfg(unix)]
fn atomic_swap_symlink(link_path: &Path, target: &Path) -> Result<(), String> {
    let parent = link_path
        .parent()
        .ok_or_else(|| format!("symlink has no parent: {}", link_path.display()))?;
    fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    let nonce = std::process::id();
    let mut attempt: u32 = 0;
    let tmp_link = loop {
        let cand = parent.join(format!(".current.tmp-{nonce}-{attempt}"));
        if fs::symlink_metadata(&cand).is_err() {
            break cand;
        }
        attempt = attempt.saturating_add(1);
    };
    std::os::unix::fs::symlink(target, &tmp_link).map_err(|e| {
        format!(
            "symlink {} -> {}: {e}",
            tmp_link.display(),
            target.display()
        )
    })?;
    if let Err(e) = fs::rename(&tmp_link, link_path) {
        let _ = fs::remove_file(&tmp_link);
        return Err(format!("atomic symlink swap {}: {e}", link_path.display()));
    }
    Ok(())
}

/// Fail-closed atomic hot-reload UI bundle cache rooted at
/// `<app_support>/ui-bundles/` (mirrors Swift `UIBundleManager` 1:1).
pub struct UiBundleCache {
    bundles_root: PathBuf,
    bundled_dir: PathBuf,
    bundled_version: String,
    app_version: String,
    required_public_key_hex: Option<String>,
    state: UiBundleCacheState,
}

impl UiBundleCache {
    /// Opens `<app_support>/ui-bundles/`, validates `bundled_dir`, purges any
    /// orphaned `.staging-*` directories, and automatically rolls back any
    /// unconfirmed `pending_boot_version` left behind by a prior crash.
    pub fn open(
        app_support_dir: &Path,
        bundled_dir: &Path,
        app_version: &str,
        required_public_key_hex: Option<String>,
    ) -> Result<Self, String> {
        parse_semver(app_version)?;
        let bundled_manifest = verify_ui_bundle_dir(bundled_dir, Some(app_version), None)?;
        let canon_bundled = fs::canonicalize(bundled_dir)
            .map_err(|e| format!("canonicalize {}: {e}", bundled_dir.display()))?;
        let bundles_root = app_support_dir.join("ui-bundles");
        fs::create_dir_all(bundles_root.join("releases"))
            .map_err(|e| format!("mkdir {}: {e}", bundles_root.display()))?;
        Self::purge_staging_dirs(&bundles_root);

        let state_path = bundles_root.join("state.json");
        let initial_state = if state_path.is_file() {
            fs::read_to_string(&state_path)
                .ok()
                .and_then(|s| serde_json::from_str::<UiBundleCacheState>(&s).ok())
                .filter(|s| s.schema_version == UI_BUNDLE_SCHEMA_VERSION)
        } else {
            None
        };
        let state = match initial_state {
            Some(mut loaded) => {
                loaded.bundled_version = bundled_manifest.ui_version.clone();
                loaded
            }
            None => UiBundleCacheState {
                schema_version: UI_BUNDLE_SCHEMA_VERSION,
                active_source: UiBundleSource::Bundled,
                active_version: bundled_manifest.ui_version.clone(),
                bundled_version: bundled_manifest.ui_version.clone(),
                previous_version: None,
                pending_boot_version: None,
                pinned_to_bundled: false,
                quarantined_versions: BTreeSet::new(),
                last_error: None,
            },
        };

        let mut cache = Self {
            bundles_root,
            bundled_dir: canon_bundled,
            bundled_version: bundled_manifest.ui_version,
            app_version: app_version.to_string(),
            required_public_key_hex,
            state,
        };

        if cache.state.pending_boot_version.is_some() {
            cache.rollback("unconfirmed boot handshake on startup")?;
        } else {
            cache.reconcile_active_pointer()?;
        }
        Ok(cache)
    }

    pub fn state(&self) -> &UiBundleCacheState {
        &self.state
    }

    pub fn current_link(&self) -> PathBuf {
        self.bundles_root.join("current")
    }

    fn release_dir(&self, ui_version: &str) -> PathBuf {
        self.bundles_root.join("releases").join(ui_version)
    }

    fn state_path(&self) -> PathBuf {
        self.bundles_root.join("state.json")
    }

    fn persist_state(&self) -> Result<(), String> {
        let mut bytes = serde_json::to_vec_pretty(&self.state)
            .map_err(|e| format!("serialize ui bundle state: {e}"))?;
        bytes.push(b'\n');
        write_atomic_file(&self.state_path(), &bytes)
    }

    fn purge_staging_dirs(bundles_root: &Path) {
        if let Ok(entries) = fs::read_dir(bundles_root) {
            for entry in entries.flatten() {
                if let Some(name) = entry.file_name().to_str() {
                    if name.starts_with(".staging-") || name.starts_with(".current.tmp-") {
                        let p = entry.path();
                        let _ = if p.is_dir() {
                            fs::remove_dir_all(&p)
                        } else {
                            fs::remove_file(&p)
                        };
                    }
                }
            }
        }
    }

    fn release_is_intact(&self, ui_version: &str) -> bool {
        if !is_valid_ui_version(ui_version) {
            return false;
        }
        let dir = self.release_dir(ui_version);
        verify_ui_bundle_dir(
            &dir,
            Some(&self.app_version),
            self.required_public_key_hex.as_deref(),
        )
        .is_ok_and(|m| m.ui_version == ui_version)
    }

    fn point_to_bundled(&mut self) -> Result<(), String> {
        atomic_swap_symlink(&self.current_link(), &self.bundled_dir)?;
        self.state.active_source = UiBundleSource::Bundled;
        self.state.active_version = self.bundled_version.clone();
        self.state.pending_boot_version = None;
        self.persist_state()
    }

    fn reconcile_active_pointer(&mut self) -> Result<(), String> {
        if self.state.pinned_to_bundled || self.state.active_source == UiBundleSource::Bundled {
            return self.point_to_bundled();
        }
        let ver = self.state.active_version.clone();
        if !self.state.quarantined_versions.contains(&ver) && self.release_is_intact(&ver) {
            let dir = self.release_dir(&ver);
            atomic_swap_symlink(&self.current_link(), &dir)?;
            self.persist_state()
        } else {
            self.state.last_error =
                Some(format!("cached ui bundle '{ver}' failed integrity check"));
            self.state.quarantined_versions.insert(ver);
            self.point_to_bundled()
        }
    }

    /// Atomically stages, verifies every SHA-256 digest (and optional Ed25519
    /// signature), installs into `<app_support>/ui-bundles/releases/<ui_version>/`,
    /// and swaps the `current` symlink. Leaves the active bundle untouched on
    /// any failure.
    pub fn stage_and_activate(
        &mut self,
        manifest_json: &str,
        files: &BTreeMap<String, Vec<u8>>,
    ) -> Result<UiBundleActivation, String> {
        if self.state.pinned_to_bundled {
            return Err("ui bundle updates are disabled while pinned to bundled UI".into());
        }
        let manifest: UiBundleManifest = serde_json::from_str(manifest_json)
            .map_err(|e| format!("parse ui-bundle-manifest.json: {e}"))?;
        manifest.validate(Some(&self.app_version))?;
        if let Some(ref pk) = self.required_public_key_hex {
            verify_manifest_signature(&manifest, pk)?;
        }
        if self
            .state
            .quarantined_versions
            .contains(&manifest.ui_version)
        {
            return Err(format!(
                "ui_version '{}' is quarantined after a prior failure",
                manifest.ui_version
            ));
        }

        let staging = tempfile::Builder::new()
            .prefix(".staging-")
            .tempdir_in(&self.bundles_root)
            .map_err(|e| format!("create staging dir: {e}"))?;
        for (rel, expected) in &manifest.files {
            let data = files
                .get(rel)
                .ok_or_else(|| format!("missing payload for declared file '{rel}'"))?;
            if data.len() as u64 != expected.bytes {
                return Err(format!(
                    "size mismatch for '{rel}': expected {}, got {}",
                    expected.bytes,
                    data.len()
                ));
            }
            let digest = sha256_hex(data);
            if digest != expected.sha256 {
                return Err(format!(
                    "sha256 mismatch for '{rel}': expected {}, got {digest}",
                    expected.sha256
                ));
            }
            let dst = staging.path().join(rel);
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
            }
            fs::write(&dst, data).map_err(|e| format!("write staged '{rel}': {e}"))?;
        }
        if files.len() != manifest.files.len() {
            return Err("payload contains undeclared files outside manifest".into());
        }
        let mut canonical_manifest =
            serde_json::to_vec_pretty(&manifest).map_err(|e| format!("serialize manifest: {e}"))?;
        canonical_manifest.push(b'\n');
        fs::write(
            staging.path().join(UI_BUNDLE_MANIFEST_FILE),
            &canonical_manifest,
        )
        .map_err(|e| format!("write staged manifest: {e}"))?;

        verify_ui_bundle_dir(
            staging.path(),
            Some(&self.app_version),
            self.required_public_key_hex.as_deref(),
        )?;

        let final_dir = self.release_dir(&manifest.ui_version);
        if final_dir.exists() {
            fs::remove_dir_all(&final_dir)
                .map_err(|e| format!("replace existing release {}: {e}", final_dir.display()))?;
        }
        let staged_path = staging.keep();
        if let Err(e) = fs::rename(&staged_path, &final_dir) {
            let _ = fs::remove_dir_all(&staged_path);
            return Err(format!("atomic install {}: {e}", final_dir.display()));
        }

        let prev_hot = if self.state.active_source == UiBundleSource::HotReload
            && self.state.active_version != manifest.ui_version
            && self.state.pending_boot_version.is_none()
        {
            Some(self.state.active_version.clone())
        } else {
            self.state.previous_version.clone()
        };

        atomic_swap_symlink(&self.current_link(), &final_dir)?;
        self.state.previous_version = prev_hot;
        self.state.active_source = UiBundleSource::HotReload;
        self.state.active_version = manifest.ui_version.clone();
        self.state.pending_boot_version = Some(manifest.ui_version.clone());
        self.state.last_error = None;
        self.persist_state()?;

        Ok(UiBundleActivation {
            ui_version: manifest.ui_version,
            active_dir: final_dir,
            current_link: self.current_link(),
            boot_timeout_ms: UI_BUNDLE_BOOT_TIMEOUT_MS,
        })
    }

    /// Confirms the reloaded `WKWebView` completed its boot-ready handshake
    /// within the 5s window and prunes superseded unreferenced releases.
    pub fn confirm_boot_ready(&mut self, ui_version: &str) -> Result<(), String> {
        if self.state.pending_boot_version.as_deref() == Some(ui_version)
            && self.state.active_version == ui_version
        {
            self.state.pending_boot_version = None;
            self.state.last_error = None;
            self.persist_state()?;
            self.prune_unused_releases();
        }
        Ok(())
    }

    /// Fail-closed rollback: quarantines the failing hot-reload version and
    /// atomically restores the last verified hot-reload release (if intact) or
    /// the app-bundled UI.
    pub fn rollback(&mut self, reason: &str) -> Result<UiBundleSource, String> {
        let failing = self.state.pending_boot_version.take().or_else(|| {
            (self.state.active_source == UiBundleSource::HotReload)
                .then(|| self.state.active_version.clone())
        });
        if let Some(ref bad) = failing {
            self.state.quarantined_versions.insert(bad.clone());
            let bad_dir = self.release_dir(bad);
            if bad_dir.is_dir() {
                let _ = fs::remove_dir_all(&bad_dir);
            }
        }
        self.state.last_error = Some(reason.to_string());

        if let Some(prev) = self.state.previous_version.clone() {
            if !self.state.quarantined_versions.contains(&prev)
                && failing.as_deref() != Some(prev.as_str())
                && self.release_is_intact(&prev)
            {
                let prev_dir = self.release_dir(&prev);
                atomic_swap_symlink(&self.current_link(), &prev_dir)?;
                self.state.active_source = UiBundleSource::HotReload;
                self.state.active_version = prev;
                self.state.previous_version = None;
                self.persist_state()?;
                return Ok(UiBundleSource::HotReload);
            }
        }
        self.state.previous_version = None;
        self.point_to_bundled()?;
        Ok(UiBundleSource::Bundled)
    }

    /// Pins or unpins the app-bundled UI (Apple Guideline 2.5.2 clean override).
    pub fn set_pinned_to_bundled(&mut self, pinned: bool) -> Result<(), String> {
        self.state.pinned_to_bundled = pinned;
        if pinned {
            self.state.last_error = None;
            self.point_to_bundled()
        } else {
            self.persist_state()
        }
    }

    /// Resets back to the app-bundled UI and removes all downloaded hot-reload bundles.
    pub fn reset_to_bundled(&mut self) -> Result<(), String> {
        self.state.previous_version = None;
        self.state.pending_boot_version = None;
        self.state.quarantined_versions.clear();
        self.state.last_error = None;
        self.point_to_bundled()?;
        self.prune_unused_releases();
        Ok(())
    }

    fn prune_unused_releases(&self) {
        let mut keep = BTreeSet::new();
        if self.state.active_source == UiBundleSource::HotReload {
            keep.insert(self.state.active_version.clone());
        }
        if let Some(ref prev) = self.state.previous_version {
            keep.insert(prev.clone());
        }
        if let Ok(entries) = fs::read_dir(self.bundles_root.join("releases")) {
            for entry in entries.flatten() {
                let keep_it = entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| keep.contains(name));
                if !keep_it {
                    let _ = fs::remove_dir_all(entry.path());
                }
            }
        }
    }
}
