//! Sealed v2 archive envelope (`imp-bundle.toml`), strict archive path validation
//! (including `c.is_control()` rejection), and canonical `package_sha256` framing
//! (`specs/packages.md` §§3.2.1, 3.9, 5.4).

use super::error::{PkgError, PkgErrorCode};
use super::manifest::{PackageManifest, PACKAGE_MANIFEST_FILE, PACKAGE_SCHEMA_VERSION};
use super::ui_types::is_proto_segment;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fmt::Write as _;

pub const BUNDLE_MANIFEST_FILE: &str = "imp-bundle.toml";
pub const MAX_BUNDLE_FILE_BYTES: u64 = 32 * 1024 * 1024;
pub const MAX_BUNDLE_TOTAL_BYTES: u64 = 128 * 1024 * 1024;
pub const MAX_BUNDLE_ENTRIES: usize = 4096;
pub const PACKAGE_SHA256_DOMAIN: &str = "imp-pkg-v2\n";

/// Canonical v2 bundle/manifest kind (`specs/packages.md` §3.2.1).
/// Legacy v1 `imp-bundle.toml` kinds are rejected at deserialization time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BundleKind {
    Package,
}

impl BundleKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Package => "package",
        }
    }
}

/// Deterministic SHA-256 inventory entry inside `[[files]]` of `imp-bundle.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BundleFileEntry {
    pub path: String,
    pub kind: String,
    pub sha256: String,
    pub bytes: u64,
    #[serde(default)]
    pub executable: bool,
}

/// Sealed `imp-bundle.toml` v2 envelope emitted by `imp pkg pack` (`specs/packages.md` §3.2.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SealedBundleV2 {
    pub schema_version: u32,
    pub kind: BundleKind,
    pub name: String,
    pub version: String,
    pub namespace: String,
    pub created_at_ms: i64,
    pub package_sha256: String,
    pub target: String,
    pub files: Vec<BundleFileEntry>,
}

/// Validates a normalized relative archive path (rejecting whitespace padding, `\0`, `\`,
/// leading `/`, drive prefixes, `.`/`..`, empty segments, prototype segments, and any
/// ASCII or Unicode `c.is_control()` character such as `\n` or `\r` per §3.9).
pub fn validate_archive_rel_path(raw: &str) -> Result<String, PkgError> {
    if raw != raw.trim() {
        return Err(PkgError::at(
            PkgErrorCode::ArchiveUnsafe,
            "files.path",
            format!("unsafe archive path '{raw}' has leading or trailing whitespace"),
        ));
    }
    if raw.chars().any(char::is_control) {
        return Err(PkgError::at(
            PkgErrorCode::ArchiveUnsafe,
            "files.path",
            "unsafe archive path contains control character (forbidden to prevent framing injection)",
        ));
    }
    if raw.is_empty() || raw.contains('\0') || raw.contains('\\') || raw.starts_with('/') {
        return Err(PkgError::at(
            PkgErrorCode::ArchiveUnsafe,
            "files.path",
            format!("unsafe archive path '{raw}'"),
        ));
    }
    if raw.as_bytes().get(1) == Some(&b':') {
        return Err(PkgError::at(
            PkgErrorCode::ArchiveUnsafe,
            "files.path",
            format!("unsafe drive-prefixed archive path '{raw}'"),
        ));
    }
    if raw.len() > 255 {
        return Err(PkgError::at(
            PkgErrorCode::ArchiveUnsafe,
            "files.path",
            format!("archive path '{raw}' exceeds 255 bytes"),
        ));
    }
    let mut parts = Vec::new();
    for seg in raw.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." || is_proto_segment(seg) {
            return Err(PkgError::at(
                PkgErrorCode::ArchiveUnsafe,
                "files.path",
                format!("unsafe archive path segment '{seg}' in '{raw}'"),
            ));
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        return Err(PkgError::at(
            PkgErrorCode::ArchiveUnsafe,
            "files.path",
            "empty archive path",
        ));
    }
    Ok(parts.join("/"))
}

pub fn is_lower_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn sha256_hex_bytes(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Computes canonical `package_sha256` over sorted `BundleFileEntry` records (`specs/packages.md` §5.4):
/// `SHA256("imp-pkg-v2\n" || "<sha256>  <exec:0|1>  <bytes>  <path>\n" ...)`
pub fn compute_package_sha256(entries: &[BundleFileEntry]) -> Result<String, PkgError> {
    if entries.is_empty() {
        return Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            "files",
            "sealed bundle must list at least package.toml in [[files]]",
        ));
    }
    if entries.len() > MAX_BUNDLE_ENTRIES {
        return Err(PkgError::at(
            PkgErrorCode::ArchiveUnsafe,
            "files",
            format!("bundle entry count {} exceeds MAX_BUNDLE_ENTRIES ({MAX_BUNDLE_ENTRIES})", entries.len()),
        ));
    }
    let mut normalized: Vec<(&str, &str, u64, bool)> = Vec::with_capacity(entries.len());
    let mut seen = BTreeSet::new();
    for entry in entries {
        let clean = validate_archive_rel_path(&entry.path)?;
        if clean != entry.path {
            return Err(PkgError::at(
                PkgErrorCode::ArchiveUnsafe,
                "files.path",
                format!("non-canonical archive path '{}'", entry.path),
            ));
        }
        if clean == BUNDLE_MANIFEST_FILE {
            return Err(PkgError::at(
                PkgErrorCode::ArchiveUnsafe,
                "files",
                format!("{BUNDLE_MANIFEST_FILE} must not be listed inside [[files]]"),
            ));
        }
        if !seen.insert(clean) {
            return Err(PkgError::at(
                PkgErrorCode::ArchiveUnsafe,
                "files",
                format!("duplicate archive entry '{}'", entry.path),
            ));
        }
        if !is_lower_sha256_hex(&entry.sha256) {
            return Err(PkgError::at(
                PkgErrorCode::DigestMismatch,
                "files.sha256",
                format!("invalid sha256 digest for '{}'", entry.path),
            ));
        }
        normalized.push((
            entry.path.as_str(),
            entry.sha256.as_str(),
            entry.bytes,
            entry.executable,
        ));
    }
    normalized.sort_by(|a, b| a.0.cmp(b.0));

    let mut hasher = Sha256::new();
    hasher.update(PACKAGE_SHA256_DOMAIN.as_bytes());
    let mut line = String::new();
    for (path, sha, bytes, exec) in normalized {
        line.clear();
        let exec_flag = u8::from(exec);
        let _ = writeln!(line, "{sha}  {exec_flag}  {bytes}  {path}");
        hasher.update(line.as_bytes());
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        let _ = write!(out, "{b:02x}");
    }
    Ok(out)
}

/// Validates a parsed [`SealedBundleV2`] against archive bounds, target triple, optional
/// [`PackageManifest`] metadata, and canonical `package_sha256` digest.
pub fn validate_sealed_bundle_v2(
    bundle: &SealedBundleV2,
    expected_pkg: Option<&PackageManifest>,
    host_target: Option<&str>,
) -> Result<(), PkgError> {
    if bundle.schema_version != PACKAGE_SCHEMA_VERSION {
        return Err(PkgError::at(
            PkgErrorCode::ManifestInvalid,
            "schema_version",
            format!(
                "unsupported SealedBundleV2 schema_version {} (expected {PACKAGE_SCHEMA_VERSION})",
                bundle.schema_version
            ),
        ));
    }
    if let Some(host) = host_target {
        if bundle.target != "any" && bundle.target != host {
            return Err(PkgError::at(
                PkgErrorCode::TargetMismatch,
                "target",
                format!("bundle target '{}' does not match host '{host}'", bundle.target),
            ));
        }
    }
    if let Some(pkg) = expected_pkg {
        if bundle.name != pkg.name
            || bundle.version != pkg.version
            || bundle.namespace != pkg.namespace
        {
            return Err(PkgError::at(
                PkgErrorCode::DigestMismatch,
                "bundle",
                format!(
                    "bundle identity ({} {} / ns={}) does not match package.toml ({} {} / ns={})",
                    bundle.name,
                    bundle.version,
                    bundle.namespace,
                    pkg.name,
                    pkg.version,
                    pkg.namespace
                ),
            ));
        }
    }
    let mut total_bytes: u64 = 0;
    let mut has_package_toml = false;
    let mut prev_path: Option<&str> = None;
    for entry in &bundle.files {
        if entry.bytes > MAX_BUNDLE_FILE_BYTES {
            return Err(PkgError::at(
                PkgErrorCode::ArchiveUnsafe,
                "files.bytes",
                format!("file '{}' exceeds MAX_BUNDLE_FILE_BYTES ({MAX_BUNDLE_FILE_BYTES})", entry.path),
            ));
        }
        total_bytes = total_bytes.checked_add(entry.bytes).ok_or_else(|| {
            PkgError::at(PkgErrorCode::ArchiveUnsafe, "files.bytes", "bundle byte size overflow")
        })?;
        if total_bytes > MAX_BUNDLE_TOTAL_BYTES {
            return Err(PkgError::at(
                PkgErrorCode::ArchiveUnsafe,
                "files",
                format!("bundle total size {total_bytes} exceeds MAX_BUNDLE_TOTAL_BYTES ({MAX_BUNDLE_TOTAL_BYTES})"),
            ));
        }
        if let Some(prev) = prev_path {
            if prev > entry.path.as_str() {
                return Err(PkgError::at(
                    PkgErrorCode::ManifestInvalid,
                    "files",
                    format!("[[files]] must be sorted lexicographically ('{prev}' > '{}')", entry.path),
                ));
            }
        }
        prev_path = Some(entry.path.as_str());
        if entry.path == PACKAGE_MANIFEST_FILE {
            has_package_toml = true;
        }
    }
    if !has_package_toml {
        return Err(PkgError::at(
            PkgErrorCode::DigestMismatch,
            "files",
            format!("sealed bundle [[files]] must include '{PACKAGE_MANIFEST_FILE}'"),
        ));
    }
    let expected_sha = compute_package_sha256(&bundle.files)?;
    if bundle.package_sha256 != expected_sha {
        return Err(PkgError::at(
            PkgErrorCode::DigestMismatch,
            "package_sha256",
            format!(
                "package_sha256 mismatch (declared {}, computed {expected_sha})",
                bundle.package_sha256
            ),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_entry(path: &str, exec: bool) -> BundleFileEntry {
        BundleFileEntry {
            path: path.into(),
            kind: "manifest".into(),
            sha256: sha256_hex_bytes(path.as_bytes()),
            bytes: path.len() as u64,
            executable: exec,
        }
    }

    #[test]
    fn control_chars_and_self_listing_are_rejected_in_archive_paths() {
        for bad in [
            "ui/board.js\n0000  0  1  fake",
            "ui/board\r.js",
            "ui/\x07bad",
            "../escape",
            "/etc/passwd",
            "a\\b",
            " a.txt",
            "ui/__proto__/x.js",
        ] {
            let err = validate_archive_rel_path(bad).unwrap_err();
            assert_eq!(err.code, PkgErrorCode::ArchiveUnsafe, "path: {bad:?}");
        }

        let entries = vec![
            sample_entry("imp-bundle.toml", false),
            sample_entry("package.toml", false),
        ];
        assert_eq!(
            compute_package_sha256(&entries).unwrap_err().code,
            PkgErrorCode::ArchiveUnsafe
        );
    }

    #[test]
    fn sealed_bundle_v2_validates_digest_target_and_exec_bit_sensitivity() {
        let mut files = vec![
            sample_entry("package.toml", false),
            sample_entry("protocol/coordinator/bin/race-coord", true),
        ];
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let digest = compute_package_sha256(&files).unwrap();

        let bundle = SealedBundleV2 {
            schema_version: 2,
            kind: BundleKind::Package,
            name: "race".into(),
            version: "1.0.0".into(),
            namespace: "race".into(),
            created_at_ms: 0,
            package_sha256: digest.clone(),
            target: "x86_64-unknown-linux-gnu".into(),
            files: files.clone(),
        };
        validate_sealed_bundle_v2(&bundle, None, Some("x86_64-unknown-linux-gnu")).unwrap();

        // Wrong host target fails E_PKG_TARGET_MISMATCH
        assert_eq!(
            validate_sealed_bundle_v2(&bundle, None, Some("aarch64-apple-darwin"))
                .unwrap_err()
                .code,
            PkgErrorCode::TargetMismatch
        );

        // Flipping exec bit changes package_sha256 and fails E_PKG_DIGEST_MISMATCH
        let mut flipped = bundle.clone();
        flipped.files[1].executable = false;
        assert_ne!(compute_package_sha256(&flipped.files).unwrap(), digest);
        assert_eq!(
            validate_sealed_bundle_v2(&flipped, None, Some("x86_64-unknown-linux-gnu"))
                .unwrap_err()
                .code,
            PkgErrorCode::DigestMismatch
        );

        // schema_version = 1 with kind = "package" fails E_PKG_MANIFEST_INVALID.
        let mut v1 = bundle.clone();
        v1.schema_version = 1;
        assert_eq!(
            validate_sealed_bundle_v2(&v1, None, Some("x86_64-unknown-linux-gnu"))
                .unwrap_err()
                .code,
            PkgErrorCode::ManifestInvalid
        );

        // All removed legacy v1 BundleKind values fail deserialization (v1 and v2).
        let rendered = toml::to_string_pretty(&bundle).unwrap();
        for legacy_kind in [
            "plugin", "skill", "layout", "theme", "widget", "session", "config", "mixed",
        ] {
            for ver in [1, 2] {
                let bad = rendered
                    .replacen("schema_version = 2", &format!("schema_version = {ver}"), 1)
                    .replacen("kind = \"package\"", &format!("kind = \"{legacy_kind}\""), 1);
                assert!(
                    toml::from_str::<SealedBundleV2>(&bad).is_err(),
                    "expected rejection for schema_version={ver} kind={legacy_kind}"
                );
            }
        }
    }
}
