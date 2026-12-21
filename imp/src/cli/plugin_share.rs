//! Verified bundle packaging (`imp plugin share`) and SHA-256 / tar-traversal-guarded
//! installation (`imp plugin add <bundle-dir-or-.tar.gz>`).

mod export;
mod install;

pub use export::{cmd_share, ShareBundleOpts};
pub use install::install_verified_bundle;

use super::plugin_archive::validate_bundle_rel_path;
use impromptu_core::plugin::validate_plugin_name;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::path::Path;

pub const BUNDLE_MANIFEST_FILE: &str = "imp-bundle.toml";
pub const BUNDLE_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BundleKind {
    Plugin,
    Skill,
    Layout,
    Theme,
    Widget,
    Session,
    Config,
    Mixed,
}

impl BundleKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Plugin => "plugin",
            Self::Skill => "skill",
            Self::Layout => "layout",
            Self::Theme => "theme",
            Self::Widget => "widget",
            Self::Session => "session",
            Self::Config => "config",
            Self::Mixed => "mixed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleFileEntry {
    pub path: String,
    pub kind: String,
    pub sha256: String,
    pub bytes: u64,
    #[serde(default)]
    pub executable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundlePluginMeta {
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub has_cmd: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleSessionMeta {
    pub session_id: String,
    pub message_count: usize,
    pub node_count: usize,
    pub edge_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleManifest {
    pub schema_version: u32,
    pub name: String,
    pub version: String,
    pub kind: BundleKind,
    #[serde(default)]
    pub description: String,
    pub created_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<BundlePluginMeta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<BundleSessionMeta>,
    #[serde(default)]
    pub config_snippet_included: bool,
    #[serde(default)]
    pub files: Vec<BundleFileEntry>,
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn collect_staged_files(stage_dir: &Path) -> Result<BTreeSet<String>, String> {
    let mut actual_files = BTreeSet::new();
    let mut stack = vec![stage_dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let rd = std::fs::read_dir(&dir)
            .map_err(|e| format!("failed to read staged dir {}: {e}", dir.display()))?;
        for ent in rd.flatten() {
            let p = ent.path();
            let meta = std::fs::symlink_metadata(&p)
                .map_err(|e| format!("failed to stat {}: {e}", p.display()))?;
            if meta.file_type().is_symlink() {
                return Err(format!("symlinks are forbidden inside verified bundles: {}", p.display()));
            }
            if meta.is_dir() {
                stack.push(p);
            } else if meta.is_file() {
                let rel = p
                    .strip_prefix(stage_dir)
                    .map_err(|e| format!("strip_prefix failed: {e}"))?
                    .to_string_lossy()
                    .replace('\\', "/");
                if rel != BUNDLE_MANIFEST_FILE {
                    actual_files.insert(validate_bundle_rel_path(&rel)?);
                }
            }
        }
    }
    Ok(actual_files)
}

fn verify_manifest_entries(stage_dir: &Path, entries: &[BundleFileEntry]) -> Result<BTreeSet<String>, String> {
    let mut expected_files = BTreeSet::new();
    for entry in entries {
        let clean = validate_bundle_rel_path(&entry.path)?;
        if clean == BUNDLE_MANIFEST_FILE {
            return Err("bundle manifest must not list itself in [[files]]".into());
        }
        if !expected_files.insert(clean.clone()) {
            return Err(format!("duplicate manifest file entry '{clean}'"));
        }
        let data = std::fs::read(stage_dir.join(&clean))
            .map_err(|_| format!("bundle missing manifest file '{clean}'"))?;
        if data.len() as u64 != entry.bytes {
            return Err(format!(
                "bundle byte-size mismatch for '{clean}' (expected {}, got {})",
                entry.bytes,
                data.len()
            ));
        }
        let actual_sha = sha256_hex(&data);
        if actual_sha != entry.sha256 {
            return Err(format!(
                "bundle SHA-256 verification failed for '{clean}' (expected {}, got {actual_sha})",
                entry.sha256
            ));
        }
    }
    Ok(expected_files)
}

pub fn verify_staged_bundle(stage_dir: &Path) -> Result<BundleManifest, String> {
    let manifest_path = stage_dir.join(BUNDLE_MANIFEST_FILE);
    let m_meta = std::fs::symlink_metadata(&manifest_path)
        .map_err(|_| format!("bundle missing required manifest '{BUNDLE_MANIFEST_FILE}'"))?;
    if m_meta.file_type().is_symlink() || !m_meta.is_file() {
        return Err(format!("bundle manifest '{BUNDLE_MANIFEST_FILE}' must be a regular file"));
    }
    let raw = std::fs::read_to_string(&manifest_path)
        .map_err(|e| format!("failed to read {BUNDLE_MANIFEST_FILE}: {e}"))?;
    let manifest: BundleManifest =
        toml::from_str(&raw).map_err(|e| format!("invalid {BUNDLE_MANIFEST_FILE}: {e}"))?;
    if manifest.schema_version != BUNDLE_SCHEMA_VERSION {
        return Err(format!(
            "unsupported bundle schema_version {} (expected {BUNDLE_SCHEMA_VERSION})",
            manifest.schema_version
        ));
    }
    validate_plugin_name(&manifest.name)?;
    if manifest.files.is_empty() {
        return Err("bundle manifest lists zero files".into());
    }
    let actual_files = collect_staged_files(stage_dir)?;
    let expected_files = verify_manifest_entries(stage_dir, &manifest.files)?;
    if actual_files != expected_files {
        let extra: Vec<&str> = actual_files.difference(&expected_files).map(String::as_str).collect();
        return Err(format!("bundle contains unlisted files: {}", extra.join(", ")));
    }
    Ok(manifest)
}
