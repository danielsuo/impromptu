//! Portable, fail-closed UI-asset and docs-only diff classification, `asset_manifest.json`
//! verification, allowlisted asset staging, atomic symlink swap, and `.lkg` rollback for
//! `IMP_UI_ASSETS_ROOT`.
//!
//! All paths accepted by classifiers in this module are repository-relative POSIX paths (for
//! example `clients/web/core/app.ts` or `packages/workbench/ui/topbar.css`). Downstream adapters that keep
//! additional plugin trees (such as a vendor subdirectory) pass them via the
//! `*_with_plugin_roots` entry points; OSS defaults strictly to [`DEFAULT_PLUGIN_ROOT_PREFIXES`].

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

/// Environment variable consumed by the UI server to activate the disk asset overlay.
pub const UI_ASSETS_ROOT_ENV: &str = "IMP_UI_ASSETS_ROOT";
/// Directory/symlink name for staged UI asset overlays under state roots.
pub const UI_ASSETS_DIR_NAME: &str = "ui-assets";
/// Sibling directory storing immutable content-addressed staged overlay releases.
pub const UI_ASSETS_RELEASES_DIR: &str = ".ui-assets.releases";
/// Sibling symlink pointing at the last-known-good overlay release prior to the active swap.
pub const UI_ASSETS_LKG_LINK: &str = ".ui-assets.lkg";
/// Default OSS plugin root directory prefixes searched for `<plugin>/{ui,assets}/**`.
pub const DEFAULT_PLUGIN_ROOT_PREFIXES: &[&str] = &["packages"];
/// Canonical top-level OSS plugin directory for the `agents` runtime (`agent/{ui,assets}/**`).
pub const AGENT_PLUGIN_DIR: &str = "agent";
/// Repository-relative path of the packed frontend asset manifest.
pub const ASSET_MANIFEST_REL: &str = "clients/web/dist/asset_manifest.json";
/// Supported `clients/web/dist/asset_manifest.json` schema version.
pub const ASSET_MANIFEST_SCHEMA_VERSION: u32 = 1;

/// Exact generated files permitted under `clients/web/dist/`. Intentionally excludes `embedded_assets.in`
/// because it is `include!()`d into compiled Rust code.
pub const ALLOWED_UI_DIST_FILES: &[&str] = &[
    "asset_manifest.json",
    "boot.css",
    "boot.js",
    "shell.html",
    "shell_boot.js",
    "theme.css",
    "custom-elements.json",
    "llms.txt",
];

/// Packed core UI bundles under `clients/web/dist/` keyed directly as `ui/<name>` in
/// `clients/web/dist/asset_manifest.json` (mirrors `clients/web/src/asset_pack.rs::map_logical_ui_path_to_disk`).
/// Intentionally excludes `shell.html`, which is emitted outside the manifest `assets` map.
pub(crate) const PACKED_UI_DIST_FILES: &[&str] =
    &["boot.css", "boot.js", "shell_boot.js", "theme.css"];
/// Repository-relative path of the standalone static-shell loader TypeScript source.
pub(crate) const SHELL_BOOT_SRC_REL: &str = "clients/web/shell/shell_boot.ts";
/// Repository-relative path of the packed static-shell loader output built from
/// [`SHELL_BOOT_SRC_REL`].
const SHELL_BOOT_DIST_REL: &str = "clients/web/dist/shell_boot.js";
/// Repository-relative path of the generated static offline shell HTML (not a manifest asset key).
pub(crate) const SHELL_HTML_REL: &str = "clients/web/dist/shell.html";

/// Recursive core UI subdirectories where `.css`, compiled `dist/*.js`, and static assets are
/// served. `clients/web/shell/` is intentionally excluded because it only serves flat top-level compiled
/// `clients/web/shell/dist/<name>.js` modules (`<name> != shell_boot`) plus `clients/web/shell/shell_boot.ts` ->
/// `clients/web/dist/shell_boot.js`.
pub(crate) const ALLOWED_UI_SUBDIRS: &[&str] = &["theme", "core", "components", "sdk"];
const PLUGIN_ASSET_SUBDIRS: &[&str] = &["ui", "assets"];
const SERVABLE_EXTENSIONS: &[&str] = &[
    "js",
    "mjs",
    "css",
    "svg",
    "png",
    "webp",
    "ico",
    "woff2",
    "json",
    "webmanifest",
    "wasm",
];
const THEME_CSS_INPUTS: &[&str] = &[
    "clients/web/theme/layers.css",
    "clients/web/theme/scales.css",
    "clients/web/theme/tokens.css",
    "clients/web/theme/themes/default.css",
];
const BOOT_CSS_INPUTS: &[&str] =
    &["clients/web/theme/layers.css", "clients/web/theme/reset.css", "clients/web/theme/base.css"];
const MAX_STAGED_ASSET_BYTES: u64 = 16 * 1024 * 1024;
const HASH_BUF_BYTES: usize = 64 * 1024;

static SWAP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Repository-relative changed file entry consumed by portable UI-asset and docs-only classifiers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoChangedFile {
    /// Repository-relative POSIX path (e.g. `clients/web/theme/tokens.css`).
    pub path: String,
    /// `true` when the file was deleted or moved away from `path`.
    #[serde(default)]
    pub is_deletion: bool,
}

impl RepoChangedFile {
    /// Creates a new repository-relative changed file record.
    pub fn new(path: impl Into<String>, is_deletion: bool) -> Self {
        Self { path: path.into(), is_deletion }
    }
}

/// Classification of a repository diff for the zero-relink UI asset overlay fast path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UiDiffClassification {
    /// Every changed file is an allowlisted frontend asset, frontend test, or non-runtime doc
    /// (with at least one UI file), and all required compiled `dist/` outputs are present (and
    /// fresh when `check_disk_mtimes` is enabled).
    Ready {
        /// Sorted repository-relative paths of changed servable static asset files.
        servable_files: Vec<String>,
    },
    /// Every changed file is frontend-only, but at least one `.ts` or bundled/copied `.css` source
    /// lacks a matching up-to-date `dist/` artifact.
    NeedsFrontendBuild {
        reason: String,
        servable_files: Vec<String>,
    },
    /// At least one changed file falls outside the UI-asset allowlist (or the diff is empty,
    /// contains a path anomaly, or deletes a servable embedded asset), so a full binary build is
    /// required.
    RequiresBinaryBuild { reason: String },
}

/// Receipt returned by [`stage_ui_assets_from_repo`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagedUiAssets {
    pub assets_sha256: String,
    pub file_count: usize,
}

/// Handle describing an atomic `ui-assets` symlink swap (or clear) so callers can roll back to the
/// exact prior overlay (or back to embedded assets when `previous` is `None`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiAssetsSwap {
    pub target: PathBuf,
    pub release_dir: Option<PathBuf>,
    pub previous: Option<PathBuf>,
    pub assets_sha256: Option<String>,
    pub file_count: usize,
    pub changed: bool,
}

/// Single asset record inside `clients/web/dist/asset_manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetManifestEntry {
    pub bytes: u64,
    pub gzip_bytes: u64,
    pub mime: String,
    pub sha16: String,
    pub sha256: String,
}

/// Parsed `clients/web/dist/asset_manifest.json` payload (retaining forward-compatible optional fields).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetManifest {
    pub schema_version: u32,
    pub asset_manifest_hash: String,
    pub ui_version: String,
    pub assets: BTreeMap<String, AssetManifestEntry>,
    #[serde(default)]
    pub generated_docs: BTreeMap<String, AssetManifestEntry>,
}

/// Receipt returned by [`verify_asset_manifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedAssetManifest {
    pub asset_manifest_hash: String,
    pub manifest_sha256: String,
    pub asset_count: usize,
    pub generated_doc_count: usize,
}

fn next_unique_suffix() -> String {
    let seq = SWAP_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{}.{seq}", std::process::id())
}

/// Streams `path` and returns `(lowercase_64_hex_sha256, byte_len)`.
pub fn sha256_file(path: &Path) -> Result<(String, u64), String> {
    let mut file =
        File::open(path).map_err(|e| format!("failed opening {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; HASH_BUF_BYTES];
    let mut total = 0u64;
    loop {
        let n =
            file.read(&mut buf).map_err(|e| format!("failed reading {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total = total.saturating_add(n as u64);
    }
    Ok((format!("{:x}", hasher.finalize()), total))
}

/// Returns `true` when `seg` is a single safe, non-hidden POSIX path component.
pub fn is_safe_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && !seg.starts_with('.')
        && !seg.contains('\0')
        && !seg.contains('\\')
        && !seg.contains('/')
}

/// Returns `true` when `seg` is a valid plugin directory name (`[A-Za-z0-9_-]+`).
pub fn is_safe_plugin_name(seg: &str) -> bool {
    !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Returns `true` when `segments` (relative to a UI root) point to a frontend test directory or
/// `*.{test,spec}.{ts,tsx,mts,js,mjs}` file.
pub fn is_frontend_test_path(segments: &[&str]) -> bool {
    if segments.iter().any(|s| *s == "tests" || *s == "__tests__") {
        return true;
    }
    let Some(name) = segments.last() else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    for ext in [".ts", ".tsx", ".mts", ".js", ".mjs"] {
        if let Some(stem) = lower.strip_suffix(ext) {
            if stem.ends_with(".test") || stem.ends_with(".spec") {
                return true;
            }
        }
    }
    false
}

/// Returns `true` for root `LICENSE` / `LICENSE.{md,txt}` / `LICENSE[-_]<tag>[.{md,txt}]` names,
/// rejecting any code/config extension (e.g. `LICENSE.rs`, `LICENSE-MIT.sh`) or unrelated prefix
/// (e.g. `LICENSED.md`).
pub fn is_root_license_filename(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("LICENSE") else {
        return false;
    };
    if rest.is_empty() {
        return true;
    }
    let stem = rest.strip_suffix(".md").or_else(|| rest.strip_suffix(".txt")).unwrap_or(rest);
    if stem.is_empty() {
        return true;
    }
    let Some(suffix) = stem.strip_prefix('-').or_else(|| stem.strip_prefix('_')) else {
        return false;
    };
    !suffix.is_empty()
        && suffix.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn is_disallowed_doc_segment(seg: &str) -> bool {
    let lower = seg.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "skill"
            | "skills"
            | "node_modules"
            | "target"
            | "skill.md"
            | "agent.md"
            | "agents.md"
            | "gemini.md"
            | "claude.md"
    ) {
        return true;
    }
    // Check `starts_with("prompt")` and delimited tokens rather than `contains("prompt")` so
    // documentation mentioning "impromptu" is not falsely rejected, while `prompt*.md`,
    // `prompts/`, `system-prompt.md`, and any `*template*` path fail closed.
    if lower.starts_with("prompt") || lower.contains("template") {
        return true;
    }
    lower
        .split(['_', '-', '.'])
        .any(|tok| matches!(tok, "prompt" | "prompts" | "skill" | "skills"))
}

/// Strict fail-closed allowlist for repository-relative non-runtime, non-embedded documentation
/// paths eligible for zero-rebuild docs-only fast paths.
///
/// Permits only:
/// - root `README.md`, `TODO.md`, `CHANGELOG.md`, `CONTRIBUTING.md`, `GLOSSARY.md`, `SPEC.md`, and
///   `LICENSE*` (no code extensions), and
/// - `specs/**/*.md`, `todo/**/*.md`, and `docs/**/*.md` (lowercase `.md`), excluding any
///   `skill(s)`, `prompt*`, `*template*`, `SKILL.md`, `AGENT.md`, `AGENTS.md`, `GEMINI.md`, or
///   `CLAUDE.md` segment.
pub fn is_non_runtime_doc_rel(rel: &str) -> bool {
    if rel.is_empty() || rel.contains('\0') || rel.contains('\\') || rel.starts_with('/') {
        return false;
    }
    let segs: Vec<&str> = rel.split('/').collect();
    if segs.iter().any(|s| !is_safe_segment(s)) {
        return false;
    }
    if segs.len() == 1 {
        let name = segs[0];
        return matches!(
            name,
            "README.md"
                | "TODO.md"
                | "CHANGELOG.md"
                | "CONTRIBUTING.md"
                | "GLOSSARY.md"
                | "SPEC.md"
        ) || is_root_license_filename(name);
    }
    if !matches!(segs[0], "specs" | "todo" | "docs") {
        return false;
    }
    if segs[1..].iter().any(|s| is_disallowed_doc_segment(s)) {
        return false;
    }
    let file_name = segs[segs.len() - 1];
    file_name.strip_suffix(".md").is_some_and(|stem| !stem.is_empty())
}

/// Validates a single repository-relative doc path against [`is_non_runtime_doc_rel`] and (for
/// non-deleted entries) verifies every path component under `repo_root` is a real directory with a
/// regular file leaf (rejecting symlinks and missing files).
pub fn validate_non_runtime_doc_file(
    repo_root: &Path,
    rel: &str,
    is_deletion: bool,
) -> Result<(), String> {
    if !is_non_runtime_doc_rel(rel) {
        return Err(format!("`{rel}` is outside non-runtime docs allowlist"));
    }
    if !is_deletion {
        let mut cur = repo_root.to_path_buf();
        let segs: Vec<&str> = rel.split('/').collect();
        for (idx, seg) in segs.iter().enumerate() {
            cur.push(seg);
            let meta = fs::symlink_metadata(&cur).map_err(|e| {
                format!("cannot inspect doc path `{rel}` ({}): {e}", cur.display())
            })?;
            let is_last = idx + 1 == segs.len();
            if is_last {
                if !meta.file_type().is_file() {
                    return Err(format!("doc path `{rel}` is not a regular file"));
                }
            } else if !meta.file_type().is_dir() {
                return Err(format!("doc path `{rel}` traverses a non-directory/symlink"));
            }
        }
    }
    Ok(())
}

/// Validates that `changed_files` (repository-relative paths) is non-empty and contains
/// exclusively allowlisted non-runtime, non-embedded documentation files (with every non-deleted
/// entry a regular file and zero symlinked parent components under `repo_root`). Returns the
/// sorted repository-relative doc paths on success.
pub fn classify_docs_only_diff(
    repo_root: &Path,
    changed_files: &[RepoChangedFile],
) -> Result<Vec<String>, String> {
    if changed_files.is_empty() {
        return Err("changed file list is empty; refusing to assume docs-only diff".to_string());
    }
    let mut docs = BTreeSet::new();
    for cf in changed_files {
        validate_non_runtime_doc_file(repo_root, &cf.path, cf.is_deletion)?;
        docs.insert(cf.path.clone());
    }
    Ok(docs.into_iter().collect())
}

fn is_build_config_json(file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    (lower.starts_with("tsconfig") && lower.ends_with(".json"))
        || lower == "package.json"
        || lower == "package-lock.json"
}

fn file_ext_lower(file_name: &str) -> Option<String> {
    let (_, ext) = file_name.rsplit_once('.')?;
    (!ext.is_empty()).then(|| ext.to_ascii_lowercase())
}

fn is_servable_ext(file_name: &str) -> bool {
    file_ext_lower(file_name).is_some_and(|e| SERVABLE_EXTENSIONS.contains(&e.as_str()))
}

fn is_ts_source(file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    if lower.ends_with(".d.ts") || lower.ends_with(".d.mts") {
        return false;
    }
    matches!(file_ext_lower(&lower).as_deref(), Some("ts" | "tsx" | "mts"))
}

fn is_ts_decl(file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    lower.ends_with(".d.ts") || lower.ends_with(".d.mts")
}

/// Returns `true` when `file_name` is a top-level `clients/web/shell/<name>.ts` module source compiled
/// into `clients/web/shell/dist/<name>.js` (excluding `shell_boot.ts`, tests, and `.d.ts` declarations;
/// matches `clients/web/scripts/build_frontend.sh`).
pub(crate) fn is_shell_module_ts_name(file_name: &str) -> bool {
    let Some(stem) = file_name.strip_suffix(".ts") else {
        return false;
    };
    !stem.is_empty()
        && !stem.eq_ignore_ascii_case("shell_boot")
        && is_safe_segment(file_name)
        && !is_ts_decl(file_name)
        && !is_frontend_test_path(&[file_name])
}

/// Returns `true` when `file_name` is a compiled top-level `clients/web/shell/dist/<name>.js` module
/// (excluding `shell_boot.js`, tests, and non-`.js` files; matches `clients/web/scripts/build_frontend.sh`).
pub(crate) fn is_shell_module_dist_js_name(file_name: &str) -> bool {
    let Some(stem) = file_name.strip_suffix(".js") else {
        return false;
    };
    !stem.is_empty()
        && !stem.eq_ignore_ascii_case("shell_boot")
        && is_safe_segment(file_name)
        && !is_frontend_test_path(&[file_name])
}

fn is_js_output(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    matches!(file_ext_lower(name).as_deref(), Some("js" | "mjs"))
}

fn strip_ts_ext(rel: &str) -> Option<&str> {
    for ext in [".tsx", ".mts", ".ts"] {
        if let Some(stem) = rel.strip_suffix(ext) {
            return Some(stem);
        }
    }
    None
}

fn validate_plugin_root_prefix(prefix: &str) -> Result<(), String> {
    if prefix.is_empty() || !prefix.split('/').all(is_safe_segment) {
        return Err(format!("invalid plugin root prefix `{prefix}`"));
    }
    Ok(())
}

enum ClassifiedRel<'a> {
    ServableUi,
    ServablePlugin { plugin_prefix: String, ui_sub_rel: Option<&'a str> },
    UiTsSource { pkg: &'a str, sub_rel: &'a str },
    PluginTsSource { plugin_prefix: String, sub_rel: &'a str },
    NonServableFrontend,
}

fn classify_repo_rel<'a>(rel: &'a str, plugin_roots: &[&str]) -> Result<ClassifiedRel<'a>, String> {
    if rel.is_empty() || rel.contains('\0') || rel.contains('\\') || rel.starts_with('/') {
        return Err(format!("unsafe path `{rel}`"));
    }
    let segs: Vec<&str> = rel.split('/').collect();
    if segs.iter().any(|s| !is_safe_segment(s) || *s == "node_modules" || *s == "target") {
        return Err(format!("non-allowlisted path segment in `{rel}`"));
    }
    let file_name = segs[segs.len() - 1];

    if rel == "clients/web/static/manifest.webmanifest" {
        return Ok(ClassifiedRel::ServableUi);
    }
    if rel == SHELL_BOOT_SRC_REL {
        return Ok(ClassifiedRel::UiTsSource { pkg: "shell", sub_rel: "shell_boot.ts" });
    }
    if segs.len() >= 4 && segs[0] == "clients" && segs[1] == "web" && segs[2] == "shell" {
        let tail_segs = &segs[3..];
        if is_build_config_json(file_name) {
            return Err(format!("frontend build config `{rel}` requires binary build"));
        }
        if tail_segs.len() >= 2 && matches!(tail_segs[0], "tests" | "__tests__") {
            if is_ts_source(file_name) || is_ts_decl(file_name) || is_js_output(file_name) {
                return Ok(ClassifiedRel::NonServableFrontend);
            }
            return Err(format!("non-JS/TS file `{rel}` under UI tests"));
        }
        if tail_segs.len() == 1 {
            if is_frontend_test_path(tail_segs) || is_ts_decl(file_name) {
                return Ok(ClassifiedRel::NonServableFrontend);
            }
            if is_shell_module_ts_name(file_name) {
                return Ok(ClassifiedRel::UiTsSource { pkg: "shell", sub_rel: tail_segs[0] });
            }
            return Err(format!("`{rel}` is not an allowlisted clients/web/shell asset"));
        }
        if tail_segs.len() == 2 && tail_segs[0] == "dist" && is_shell_module_dist_js_name(file_name)
        {
            return Ok(ClassifiedRel::ServableUi);
        }
        return Err(format!("`{rel}` is not an allowlisted clients/web/shell asset"));
    }
    if let Some(dist_name) = rel.strip_prefix("clients/web/dist/") {
        if ALLOWED_UI_DIST_FILES.contains(&dist_name) {
            return Ok(ClassifiedRel::ServableUi);
        }
        return Err(format!("`{rel}` is not an overlay-servable clients/web/dist asset"));
    }
    if segs.len() >= 4 && segs[0] == "clients" && segs[1] == "web" && segs[2] == "tests" {
        if is_ts_source(file_name) || is_ts_decl(file_name) || is_js_output(file_name) {
            return Ok(ClassifiedRel::NonServableFrontend);
        }
        return Err(format!("non-JS/TS file `{rel}` under UI tests"));
    }
    if segs.len() >= 4 && segs[0] == "clients" && segs[1] == "web" && ALLOWED_UI_SUBDIRS.contains(&segs[2]) {
        let pkg = segs[2];
        let tail_segs = &segs[3..];
        if is_build_config_json(file_name) {
            return Err(format!("frontend build config `{rel}` requires binary build"));
        }
        if is_frontend_test_path(tail_segs) {
            if is_ts_source(file_name) || is_ts_decl(file_name) || is_js_output(file_name) {
                return Ok(ClassifiedRel::NonServableFrontend);
            }
            return Err(format!("non-JS/TS file `{rel}` under UI tests"));
        }
        if is_ts_decl(file_name) {
            return Ok(ClassifiedRel::NonServableFrontend);
        }
        if is_ts_source(file_name) {
            let prefix_len = "clients/web/".len() + pkg.len() + 1;
            return Ok(ClassifiedRel::UiTsSource { pkg, sub_rel: &rel[prefix_len..] });
        }
        if is_servable_ext(file_name) {
            return Ok(ClassifiedRel::ServableUi);
        }
        return Err(format!("non-asset file `{rel}`"));
    }

    let classify_plugin_tail = |plugin_prefix: String, after_plugin: &'a str| {
        let Some((subdir, sub_rel)) = after_plugin.split_once('/') else {
            return Err(format!("non-asset plugin file `{rel}`"));
        };
        if !PLUGIN_ASSET_SUBDIRS.contains(&subdir) {
            return Err(format!("non-UI plugin file `{rel}`"));
        }
        let tail_segs: Vec<&str> = sub_rel.split('/').collect();
        if is_build_config_json(file_name) {
            return Err(format!("frontend build config `{rel}` requires binary build"));
        }
        if is_frontend_test_path(&tail_segs) {
            if is_ts_source(file_name) || is_ts_decl(file_name) || is_js_output(file_name) {
                return Ok(ClassifiedRel::NonServableFrontend);
            }
            return Err(format!("non-JS/TS file `{rel}` under plugin UI tests"));
        }
        if subdir == "ui" {
            if is_ts_decl(file_name) {
                return Ok(ClassifiedRel::NonServableFrontend);
            }
            if is_ts_source(file_name) {
                return Ok(ClassifiedRel::PluginTsSource { plugin_prefix, sub_rel });
            }
        }
        if is_servable_ext(file_name) {
            return Ok(ClassifiedRel::ServablePlugin {
                plugin_prefix,
                ui_sub_rel: (subdir == "ui").then_some(sub_rel),
            });
        }
        Err(format!("non-asset plugin UI file `{rel}`"))
    };

    for root_prefix in plugin_roots {
        validate_plugin_root_prefix(root_prefix)?;
        let Some(after_root) = rel.strip_prefix(root_prefix).and_then(|s| s.strip_prefix('/'))
        else {
            continue;
        };
        let Some((plugin_name, after_plugin)) = after_root.split_once('/') else {
            return Err(format!("non-asset plugin path `{rel}`"));
        };
        if !is_safe_plugin_name(plugin_name) {
            return Err(format!("invalid plugin directory name in `{rel}`"));
        }
        return classify_plugin_tail(format!("{root_prefix}/{plugin_name}"), after_plugin);
    }
    if let Some(after_plugin) = rel.strip_prefix(AGENT_PLUGIN_DIR).and_then(|s| s.strip_prefix('/'))
    {
        return classify_plugin_tail(AGENT_PLUGIN_DIR.to_string(), after_plugin);
    }

    Err(format!("`{rel}` is outside UI static asset allowlist"))
}

/// Returns `true` when `rel` is an allowlisted repository-relative UI asset, frontend source, or
/// frontend test path under [`DEFAULT_PLUGIN_ROOT_PREFIXES`].
pub fn is_ui_asset_rel(rel: &str) -> bool {
    is_ui_asset_rel_with_plugin_roots(rel, DEFAULT_PLUGIN_ROOT_PREFIXES)
}

/// Like [`is_ui_asset_rel`], parameterized over `plugin_roots`.
pub fn is_ui_asset_rel_with_plugin_roots(rel: &str, plugin_roots: &[&str]) -> bool {
    classify_repo_rel(rel, plugin_roots).is_ok()
}

fn file_mtime(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).ok()?.modified().ok()
}

fn is_src_newer(repo_root: &Path, src_rel: &str, out_rel: &str) -> bool {
    let Some(src_m) = file_mtime(&repo_root.join(src_rel)) else {
        return false;
    };
    match file_mtime(&repo_root.join(out_rel)) {
        Some(out_m) => src_m > out_m,
        None => true,
    }
}

#[derive(Default)]
struct FrontendSourceSet {
    changed_rels: BTreeSet<String>,
    deleted_rels: BTreeSet<String>,
    ui_ts_sources: Vec<(String, String, String)>,
    deleted_ui_ts: Vec<(String, String, String)>,
    plugin_ts_sources: Vec<(String, String, String)>,
    deleted_plugin_ts: Vec<(String, String, String)>,
    plugin_ui_css: Vec<(String, String, String)>,
    deleted_plugin_ui_css: Vec<(String, String, String)>,
}

#[derive(Clone, Copy)]
enum FrontendFreshnessMode {
    /// Pre-build / post-submit diff check: requires touched sources' compiled outputs to appear in
    /// `changed_rels` (and optionally be at least as new as the source on disk).
    Diff { check_disk_mtimes: bool },
    /// Post-build (exit 0) check: the frontend build skips rewriting byte-identical outputs (e.g.
    /// type-only `.ts` or minify-noop `.css` edits), so fail closed only on missing outputs,
    /// leftover outputs for deleted sources, or paired plugin CSS byte mismatches.
    PostBuildDisk,
}

fn ui_ts_dist_candidates(rel: &str, pkg: &str, sub_rel: &str) -> (String, String, Vec<String>) {
    // `clients/web/shell/shell_boot.ts` is compiled and packed directly into `clients/web/dist/shell_boot.js`
    // rather than a sibling `clients/web/shell/dist/` directory.
    if rel == SHELL_BOOT_SRC_REL {
        return (
            "clients/web/dist/".to_string(),
            "clients/web/dist/".to_string(),
            vec![SHELL_BOOT_DIST_REL.to_string()],
        );
    }
    let (dir_rel, file_name) = rel.rsplit_once('/').unwrap_or(("", rel));
    let sibling_prefix = format!("{dir_rel}/dist/");
    let pkg_prefix = format!("clients/web/{pkg}/dist/");
    let mut candidates = Vec::with_capacity(2);
    if let Some(file_stem) = strip_ts_ext(file_name) {
        candidates.push(format!("{sibling_prefix}{file_stem}.js"));
    }
    if let Some(sub_stem) = strip_ts_ext(sub_rel) {
        let pkg_exp = format!("{pkg_prefix}{sub_stem}.js");
        if !candidates.contains(&pkg_exp) {
            candidates.push(pkg_exp);
        }
    }
    (sibling_prefix, pkg_prefix, candidates)
}

fn check_bundled_css_fresh(
    repo_root: &Path,
    sources: &FrontendSourceSet,
    inputs: &[&str],
    bundle_rel: &str,
    mode: FrontendFreshnessMode,
) -> Option<String> {
    for src in inputs {
        let modified = sources.changed_rels.contains(*src);
        let deleted = sources.deleted_rels.contains(*src);
        if !modified && !deleted {
            continue;
        }
        match mode {
            FrontendFreshnessMode::Diff { check_disk_mtimes } => {
                if !sources.changed_rels.contains(bundle_rel)
                    || !sources.changed_rels.contains(ASSET_MANIFEST_REL)
                {
                    return Some(format!(
                        "`{src}` changed without updated `{bundle_rel}` and `{ASSET_MANIFEST_REL}`"
                    ));
                }
                if modified && check_disk_mtimes && is_src_newer(repo_root, src, bundle_rel) {
                    return Some(format!("`{src}` is newer than `{bundle_rel}`"));
                }
            }
            FrontendFreshnessMode::PostBuildDisk => {
                if !repo_root.join(bundle_rel).is_file() {
                    return Some(format!("`{src}` is missing bundled output `{bundle_rel}`"));
                }
                if !repo_root.join(ASSET_MANIFEST_REL).is_file() {
                    return Some(format!("`{src}` is missing `{ASSET_MANIFEST_REL}`"));
                }
            }
        }
    }
    None
}

fn has_matching_js_output(
    repo_root: &Path,
    changed_rels: &BTreeSet<String>,
    src_rel: &str,
    dist_prefix: &str,
    extra_bundle: Option<&str>,
    check_disk_mtimes: bool,
) -> bool {
    for cand in changed_rels {
        let matches_prefix = cand.starts_with(dist_prefix) && is_js_output(cand);
        let matches_extra = extra_bundle.is_some_and(|b| cand == b);
        if !matches_prefix && !matches_extra {
            continue;
        }
        if check_disk_mtimes && is_src_newer(repo_root, src_rel, cand) {
            continue;
        }
        return true;
    }
    false
}

fn check_frontend_outputs_fresh(
    repo_root: &Path,
    sources: &FrontendSourceSet,
    mode: FrontendFreshnessMode,
) -> Option<String> {
    let changed_rels = &sources.changed_rels;
    let deleted_rels = &sources.deleted_rels;

    if let Some(reason) =
        check_bundled_css_fresh(repo_root, sources, THEME_CSS_INPUTS, "clients/web/dist/theme.css", mode)
    {
        return Some(reason);
    }
    if let Some(reason) =
        check_bundled_css_fresh(repo_root, sources, BOOT_CSS_INPUTS, "clients/web/dist/boot.css", mode)
    {
        return Some(reason);
    }

    for (rel, pkg, sub_rel) in &sources.ui_ts_sources {
        let (sibling_prefix, pkg_prefix, candidates) = ui_ts_dist_candidates(rel, pkg, sub_rel);
        let existing = candidates.iter().find(|exp| repo_root.join(exp.as_str()).is_file());
        match (existing, mode) {
            (Some(exp), FrontendFreshnessMode::Diff { check_disk_mtimes }) => {
                if !changed_rels.contains(exp) {
                    return Some(format!("`{rel}` changed without updated `{exp}`"));
                }
                if check_disk_mtimes && is_src_newer(repo_root, rel, exp) {
                    return Some(format!("`{rel}` is newer than `{exp}`"));
                }
            }
            (Some(_), FrontendFreshnessMode::PostBuildDisk) => {}
            (None, FrontendFreshnessMode::Diff { check_disk_mtimes }) => {
                if pkg == "shell" {
                    if let Some(exp) = candidates.first() {
                        if !changed_rels.contains(exp) {
                            return Some(format!("`{rel}` changed without updated `{exp}`"));
                        }
                        if check_disk_mtimes && is_src_newer(repo_root, rel, exp) {
                            return Some(format!("`{rel}` is newer than `{exp}`"));
                        }
                    }
                } else {
                    let matched_sibling = has_matching_js_output(
                        repo_root,
                        changed_rels,
                        rel,
                        &sibling_prefix,
                        Some("clients/web/dist/boot.js"),
                        check_disk_mtimes,
                    );
                    let matched_pkg = pkg_prefix != sibling_prefix
                        && has_matching_js_output(
                            repo_root,
                            changed_rels,
                            rel,
                            &pkg_prefix,
                            Some("clients/web/dist/boot.js"),
                            check_disk_mtimes,
                        );
                    if !candidates.is_empty() && !matched_sibling && !matched_pkg {
                        return Some(format!(
                            "`{rel}` changed without an up-to-date compiled JS output under `{sibling_prefix}`"
                        ));
                    }
                }
            }
            (None, FrontendFreshnessMode::PostBuildDisk) => {
                if let Some(first) = candidates.first() {
                    return Some(format!("`{rel}` is missing compiled JS output `{first}`"));
                }
            }
        }
        match mode {
            FrontendFreshnessMode::Diff { check_disk_mtimes } => {
                if !changed_rels.contains(ASSET_MANIFEST_REL) {
                    return Some(format!("`{rel}` changed without updated `{ASSET_MANIFEST_REL}`"));
                }
                if check_disk_mtimes && is_src_newer(repo_root, rel, ASSET_MANIFEST_REL) {
                    return Some(format!("`{rel}` is newer than `{ASSET_MANIFEST_REL}`"));
                }
            }
            FrontendFreshnessMode::PostBuildDisk => {
                if !repo_root.join(ASSET_MANIFEST_REL).is_file() {
                    return Some(format!("`{rel}` is missing `{ASSET_MANIFEST_REL}`"));
                }
            }
        }
    }
    for (rel, pkg, sub_rel) in &sources.deleted_ui_ts {
        let (_, _, candidates) = ui_ts_dist_candidates(rel, pkg, sub_rel);
        for exp in candidates {
            if repo_root.join(&exp).is_file() {
                return Some(format!("deleted `{rel}` still has stale compiled output `{exp}`"));
            }
            if deleted_rels.contains(&exp) {
                match mode {
                    FrontendFreshnessMode::Diff { .. } => {
                        if !changed_rels.contains(ASSET_MANIFEST_REL) {
                            return Some(format!(
                                "deleted `{rel}` without updated `{ASSET_MANIFEST_REL}`"
                            ));
                        }
                    }
                    FrontendFreshnessMode::PostBuildDisk => {
                        if !repo_root.join(ASSET_MANIFEST_REL).is_file() {
                            return Some(format!(
                                "deleted `{rel}` is missing `{ASSET_MANIFEST_REL}`"
                            ));
                        }
                    }
                }
            }
        }
    }

    for (rel, plugin_prefix, sub_rel) in &sources.plugin_ts_sources {
        let dist_prefix = format!("{plugin_prefix}/ui/dist/");
        let expected = strip_ts_ext(sub_rel).map(|stem| format!("{dist_prefix}{stem}.js"));
        let exists = expected.as_deref().is_some_and(|exp| repo_root.join(exp).is_file());
        match (expected.as_deref(), exists, mode) {
            (Some(exp), true, FrontendFreshnessMode::Diff { check_disk_mtimes }) => {
                if !changed_rels.contains(exp) {
                    return Some(format!("`{rel}` changed without updated `{exp}`"));
                }
                if check_disk_mtimes && is_src_newer(repo_root, rel, exp) {
                    return Some(format!("`{rel}` is newer than `{exp}`"));
                }
            }
            (Some(_), true, FrontendFreshnessMode::PostBuildDisk) => {}
            (_, false, FrontendFreshnessMode::Diff { check_disk_mtimes }) => {
                if !has_matching_js_output(
                    repo_root,
                    changed_rels,
                    rel,
                    &dist_prefix,
                    None,
                    check_disk_mtimes,
                ) {
                    return Some(format!(
                        "`{rel}` changed without an up-to-date compiled JS output under `{dist_prefix}`"
                    ));
                }
            }
            (Some(exp), false, FrontendFreshnessMode::PostBuildDisk) => {
                return Some(format!("`{rel}` is missing compiled JS output `{exp}`"));
            }
            (None, _, _) => {}
        }
    }
    for (rel, plugin_prefix, sub_rel) in &sources.deleted_plugin_ts {
        if let Some(stem) = strip_ts_ext(sub_rel) {
            let exp = format!("{plugin_prefix}/ui/dist/{stem}.js");
            if repo_root.join(&exp).is_file() {
                return Some(format!("deleted `{rel}` still has stale compiled output `{exp}`"));
            }
        }
    }

    for (rel, plugin_prefix, sub_rel) in &sources.plugin_ui_css {
        let dist_rel = format!("{plugin_prefix}/ui/dist/{sub_rel}");
        let dist_path = repo_root.join(&dist_rel);
        if dist_path.is_file() {
            let src_bytes = fs::read(repo_root.join(rel)).ok();
            let dist_bytes = fs::read(&dist_path).ok();
            if src_bytes.is_none() || src_bytes != dist_bytes {
                return Some(format!(
                    "`{rel}` differs from copied `{dist_rel}` (run `clients/web/scripts/build_frontend.sh`)"
                ));
            }
        }
    }
    for (rel, plugin_prefix, sub_rel) in &sources.deleted_plugin_ui_css {
        let dist_rel = format!("{plugin_prefix}/ui/dist/{sub_rel}");
        if repo_root.join(&dist_rel).is_file() {
            return Some(format!("deleted `{rel}` still has stale copied output `{dist_rel}`"));
        }
    }

    None
}

fn collect_frontend_sources(
    changed_files: &[RepoChangedFile],
    plugin_roots: &[&str],
) -> FrontendSourceSet {
    let mut sources = FrontendSourceSet::default();
    for cf in changed_files {
        let rel = cf.path.as_str();
        let Ok(kind) = classify_repo_rel(rel, plugin_roots) else {
            continue;
        };
        if cf.is_deletion {
            sources.deleted_rels.insert(rel.to_string());
        } else {
            sources.changed_rels.insert(rel.to_string());
        }
        match kind {
            ClassifiedRel::ServableUi | ClassifiedRel::NonServableFrontend => {}
            ClassifiedRel::ServablePlugin { plugin_prefix, ui_sub_rel } => {
                if let Some(sub) = ui_sub_rel {
                    if !sub.starts_with("dist/") && file_ext_lower(sub).as_deref() == Some("css") {
                        let entry = (rel.to_string(), plugin_prefix, sub.to_string());
                        if cf.is_deletion {
                            sources.deleted_plugin_ui_css.push(entry);
                        } else {
                            sources.plugin_ui_css.push(entry);
                        }
                    }
                }
            }
            ClassifiedRel::UiTsSource { pkg, sub_rel } => {
                let entry = (rel.to_string(), pkg.to_string(), sub_rel.to_string());
                if cf.is_deletion {
                    sources.deleted_ui_ts.push(entry);
                } else {
                    sources.ui_ts_sources.push(entry);
                }
            }
            ClassifiedRel::PluginTsSource { plugin_prefix, sub_rel } => {
                let entry = (rel.to_string(), plugin_prefix, sub_rel.to_string());
                if cf.is_deletion {
                    sources.deleted_plugin_ts.push(entry);
                } else {
                    sources.plugin_ts_sources.push(entry);
                }
            }
        }
    }
    sources
}

/// Inspects repository-relative `changed_files` (including mixed Rust + TS/CSS diffs) and returns
/// the first reason a compiled/bundled frontend `dist/` output is missing or stale relative to
/// `repo_root`, or `None` when every touched frontend source is fresh.
pub fn find_stale_frontend_output(
    repo_root: &Path,
    changed_files: &[RepoChangedFile],
    check_disk_mtimes: bool,
) -> Option<String> {
    find_stale_frontend_output_with_plugin_roots(
        repo_root,
        changed_files,
        check_disk_mtimes,
        DEFAULT_PLUGIN_ROOT_PREFIXES,
    )
}

/// Like [`find_stale_frontend_output`], parameterized over `plugin_roots`.
pub fn find_stale_frontend_output_with_plugin_roots(
    repo_root: &Path,
    changed_files: &[RepoChangedFile],
    check_disk_mtimes: bool,
    plugin_roots: &[&str],
) -> Option<String> {
    let sources = collect_frontend_sources(changed_files, plugin_roots);
    check_frontend_outputs_fresh(
        repo_root,
        &sources,
        FrontendFreshnessMode::Diff { check_disk_mtimes },
    )
}

/// Checks only hard on-disk frontend output defects after a frontend build exits 0: missing
/// expected `dist/*.js` or `clients/web/dist/{asset_manifest.json,theme.css,boot.css}`, leftover outputs
/// for deleted sources, or paired plugin CSS byte mismatches.
pub fn find_post_build_frontend_defect(
    repo_root: &Path,
    changed_files: &[RepoChangedFile],
) -> Option<String> {
    find_post_build_frontend_defect_with_plugin_roots(
        repo_root,
        changed_files,
        DEFAULT_PLUGIN_ROOT_PREFIXES,
    )
}

/// Like [`find_post_build_frontend_defect`], parameterized over `plugin_roots`.
pub fn find_post_build_frontend_defect_with_plugin_roots(
    repo_root: &Path,
    changed_files: &[RepoChangedFile],
    plugin_roots: &[&str],
) -> Option<String> {
    let sources = collect_frontend_sources(changed_files, plugin_roots);
    check_frontend_outputs_fresh(repo_root, &sources, FrontendFreshnessMode::PostBuildDisk)
}

/// Classifies repository-relative `changed_files` against `repo_root` using
/// [`DEFAULT_PLUGIN_ROOT_PREFIXES`].
pub fn classify_ui_only_diff(
    repo_root: &Path,
    changed_files: &[RepoChangedFile],
    check_disk_mtimes: bool,
) -> UiDiffClassification {
    classify_ui_only_diff_with_plugin_roots(
        repo_root,
        changed_files,
        check_disk_mtimes,
        DEFAULT_PLUGIN_ROOT_PREFIXES,
    )
}

/// Like [`classify_ui_only_diff`], parameterized over `plugin_roots`.
pub fn classify_ui_only_diff_with_plugin_roots(
    repo_root: &Path,
    changed_files: &[RepoChangedFile],
    check_disk_mtimes: bool,
    plugin_roots: &[&str],
) -> UiDiffClassification {
    if changed_files.is_empty() {
        return UiDiffClassification::RequiresBinaryBuild {
            reason: "changed file list is empty; refusing to assume UI-only diff".to_string(),
        };
    }
    let mut sources = FrontendSourceSet::default();
    let mut servable = BTreeSet::new();
    let mut saw_ui_file = false;

    for cf in changed_files {
        let rel = cf.path.as_str();
        let is_delete = cf.is_deletion;
        let kind = match classify_repo_rel(rel, plugin_roots) {
            Ok(k) => {
                saw_ui_file = true;
                k
            }
            Err(reason) => {
                if is_non_runtime_doc_rel(rel) {
                    if let Err(doc_err) = validate_non_runtime_doc_file(repo_root, rel, is_delete) {
                        return UiDiffClassification::RequiresBinaryBuild { reason: doc_err };
                    }
                    continue;
                }
                return UiDiffClassification::RequiresBinaryBuild { reason };
            }
        };
        match kind {
            ClassifiedRel::ServableUi => {
                if is_delete {
                    return UiDiffClassification::RequiresBinaryBuild {
                        reason: format!(
                            "deleting servable asset `{rel}` requires binary rebuild so embedded fallback is removed"
                        ),
                    };
                }
                servable.insert(rel.to_string());
                sources.changed_rels.insert(rel.to_string());
            }
            ClassifiedRel::ServablePlugin { plugin_prefix, ui_sub_rel } => {
                if is_delete {
                    return UiDiffClassification::RequiresBinaryBuild {
                        reason: format!(
                            "deleting servable plugin asset `{rel}` requires binary rebuild so embedded fallback is removed"
                        ),
                    };
                }
                if let Some(sub) = ui_sub_rel {
                    if !sub.starts_with("dist/") && file_ext_lower(sub).as_deref() == Some("css") {
                        sources.plugin_ui_css.push((
                            rel.to_string(),
                            plugin_prefix,
                            sub.to_string(),
                        ));
                    }
                }
                servable.insert(rel.to_string());
                sources.changed_rels.insert(rel.to_string());
            }
            ClassifiedRel::UiTsSource { pkg, sub_rel } => {
                if is_delete {
                    return UiDiffClassification::RequiresBinaryBuild {
                        reason: format!(
                            "deleting TypeScript source `{rel}` requires binary rebuild"
                        ),
                    };
                }
                sources.ui_ts_sources.push((rel.to_string(), pkg.to_string(), sub_rel.to_string()));
                sources.changed_rels.insert(rel.to_string());
            }
            ClassifiedRel::PluginTsSource { plugin_prefix, sub_rel } => {
                if is_delete {
                    return UiDiffClassification::RequiresBinaryBuild {
                        reason: format!(
                            "deleting plugin TypeScript source `{rel}` requires binary rebuild"
                        ),
                    };
                }
                sources.plugin_ts_sources.push((
                    rel.to_string(),
                    plugin_prefix,
                    sub_rel.to_string(),
                ));
                sources.changed_rels.insert(rel.to_string());
            }
            ClassifiedRel::NonServableFrontend => {
                sources.changed_rels.insert(rel.to_string());
            }
        }
    }

    if !saw_ui_file {
        return UiDiffClassification::RequiresBinaryBuild {
            reason: "diff contains only non-UI documentation files".to_string(),
        };
    }

    let servable_files: Vec<String> = servable.into_iter().collect();
    if let Some(reason) = check_frontend_outputs_fresh(
        repo_root,
        &sources,
        FrontendFreshnessMode::Diff { check_disk_mtimes },
    ) {
        return UiDiffClassification::NeedsFrontendBuild { reason, servable_files };
    }
    UiDiffClassification::Ready { servable_files }
}

fn is_lower_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Computes the canonical 16-hex SHA-256 `asset_manifest_hash` over sorted `assets` entries,
/// matching `tools/verify/_js_minify.py::compute_asset_manifest_hash` and the UI server's pack loader.
pub fn compute_asset_manifest_hash(assets: &BTreeMap<String, AssetManifestEntry>) -> String {
    let mut hasher = Sha256::new();
    for (key, entry) in assets {
        let record = format!(
            "{key}\0{}\0{}\0{}\0{}\0{}\n",
            entry.sha256, entry.sha16, entry.bytes, entry.gzip_bytes, entry.mime
        );
        hasher.update(record.as_bytes());
    }
    let full = format!("{:x}", hasher.finalize());
    full[..16].to_string()
}

/// Maps a logical `asset_manifest.json` key (e.g. `ui/boot.js`, `ui/core/transports/store.js`,
/// `ui/theme/tokens.css`) to its repository-relative on-disk asset path.
pub fn manifest_key_to_repo_rel(key: &str) -> Result<String, String> {
    if !key.starts_with("ui/") || key.starts_with("ui/gallery/") {
        return Err(format!("forbidden asset manifest key `{key}`"));
    }
    let segs: Vec<&str> = key.split('/').collect();
    if segs.len() < 2 || segs.iter().any(|s| !is_safe_segment(s)) {
        return Err(format!("unsafe asset manifest key `{key}`"));
    }
    if segs.len() == 2 && PACKED_UI_DIST_FILES.contains(&segs[1]) {
        return Ok(format!("clients/web/dist/{}", segs[1]));
    }
    let repo_key = format!("clients/web/{}", &key["ui/".len()..]);
    let (dir, name) = repo_key.rsplit_once('/').ok_or_else(|| format!("invalid key `{key}`"))?;
    if name.ends_with(".js") {
        return Ok(format!("{dir}/dist/{name}"));
    }
    Ok(repo_key)
}

fn verify_regular_confined_file(canon_root: &Path, rel: &str) -> Result<PathBuf, String> {
    let mut cur = canon_root.to_path_buf();
    let segs: Vec<&str> = rel.split('/').collect();
    for (idx, seg) in segs.iter().enumerate() {
        if !is_safe_segment(seg) {
            return Err(format!("unsafe manifest path segment in `{rel}`"));
        }
        cur.push(seg);
        let meta = fs::symlink_metadata(&cur)
            .map_err(|e| format!("missing or unreadable manifest asset `{rel}`: {e}"))?;
        if meta.file_type().is_symlink() {
            return Err(format!("refusing symlinked manifest asset `{rel}`"));
        }
        if idx + 1 == segs.len() {
            if !meta.is_file() {
                return Err(format!("manifest asset `{rel}` is not a regular file"));
            }
        } else if !meta.is_dir() {
            return Err(format!("manifest asset `{rel}` traverses non-directory"));
        }
    }
    Ok(cur)
}

fn verify_manifest_entry_digest(
    canon_root: &Path,
    label: &str,
    rel: &str,
    entry: &AssetManifestEntry,
) -> Result<(), String> {
    if !is_lower_hex(&entry.sha256, 64) {
        return Err(format!("manifest entry `{label}` has invalid sha256 `{}`", entry.sha256));
    }
    if !is_lower_hex(&entry.sha16, 16) || entry.sha16 != entry.sha256[..16] {
        return Err(format!("manifest entry `{label}` sha16 does not match sha256 prefix"));
    }
    if entry.mime.trim().is_empty() {
        return Err(format!("manifest entry `{label}` has empty mime type"));
    }
    let path = verify_regular_confined_file(canon_root, rel)?;
    let (actual_sha, actual_len) = sha256_file(&path)?;
    if actual_len != entry.bytes || actual_sha != entry.sha256 {
        return Err(format!(
            "manifest entry `{label}` ({rel}) drifted: expected {}B/{}, got {actual_len}B/{actual_sha}",
            entry.bytes, entry.sha256
        ));
    }
    Ok(())
}

/// Parses and validates `clients/web/dist/asset_manifest.json` under `root`, verifying schema version,
/// canonical `asset_manifest_hash` / `ui_version`, required boot assets (`ui/boot.js`,
/// `ui/theme.css`), non-gallery safe keys, zero symlinks, and exact on-disk byte lengths and
/// SHA-256 digests for every declared asset and `generated_docs` entry.
pub fn verify_asset_manifest(root: &Path) -> Result<VerifiedAssetManifest, String> {
    let canon_root = fs::canonicalize(root)
        .map_err(|e| format!("failed canonicalizing UI asset root {}: {e}", root.display()))?;
    let manifest_path = verify_regular_confined_file(&canon_root, ASSET_MANIFEST_REL)?;
    let raw = fs::read(&manifest_path)
        .map_err(|e| format!("failed reading {}: {e}", manifest_path.display()))?;
    let manifest_sha256 = format!("{:x}", Sha256::digest(&raw));
    let manifest: AssetManifest = serde_json::from_slice(&raw)
        .map_err(|e| format!("invalid {ASSET_MANIFEST_REL}: {e}"))?;
    if manifest.schema_version != ASSET_MANIFEST_SCHEMA_VERSION {
        return Err(format!(
            "unsupported {ASSET_MANIFEST_REL} schema_version {} (expected {ASSET_MANIFEST_SCHEMA_VERSION})",
            manifest.schema_version
        ));
    }
    if !is_lower_hex(&manifest.asset_manifest_hash, 16)
        || manifest.ui_version != manifest.asset_manifest_hash
    {
        return Err(format!(
            "{ASSET_MANIFEST_REL} asset_manifest_hash and ui_version must be matching 16-hex digests"
        ));
    }
    if !manifest.assets.contains_key("ui/boot.js") || !manifest.assets.contains_key("ui/theme.css")
    {
        return Err(format!("{ASSET_MANIFEST_REL} must declare ui/boot.js and ui/theme.css"));
    }
    let expected_hash = compute_asset_manifest_hash(&manifest.assets);
    if manifest.asset_manifest_hash != expected_hash {
        return Err(format!(
            "{ASSET_MANIFEST_REL} asset_manifest_hash '{}' does not match canonical hash '{expected_hash}'",
            manifest.asset_manifest_hash
        ));
    }
    for (key, entry) in &manifest.assets {
        let rel = manifest_key_to_repo_rel(key)?;
        verify_manifest_entry_digest(&canon_root, key, &rel, entry)?;
    }
    for (doc_name, entry) in &manifest.generated_docs {
        if !is_safe_segment(doc_name) || !ALLOWED_UI_DIST_FILES.contains(&doc_name.as_str()) {
            return Err(format!("forbidden generated_docs entry `{doc_name}`"));
        }
        let rel = format!("clients/web/dist/{doc_name}");
        verify_manifest_entry_digest(&canon_root, doc_name, &rel, entry)?;
    }
    Ok(VerifiedAssetManifest {
        asset_manifest_hash: manifest.asset_manifest_hash,
        manifest_sha256,
        asset_count: manifest.assets.len(),
        generated_doc_count: manifest.generated_docs.len(),
    })
}

fn collect_allowlisted_tree(
    canon_root: &Path,
    dir: &Path,
    rel_prefix: &str,
    out: &mut BTreeMap<String, PathBuf>,
) -> Result<(), String> {
    let meta = match fs::symlink_metadata(dir) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("failed statting {}: {e}", dir.display())),
    };
    if meta.file_type().is_symlink() {
        return Err(format!("refusing to stage symlinked UI asset directory {}", dir.display()));
    }
    if !meta.is_dir() {
        return Ok(());
    }
    let entries =
        fs::read_dir(dir).map_err(|e| format!("failed reading {}: {e}", dir.display()))?;
    for entry in entries {
        let entry =
            entry.map_err(|e| format!("failed reading entry in {}: {e}", dir.display()))?;
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            return Err(format!("refusing non-UTF-8 UI asset entry in {}", dir.display()));
        };
        if !is_safe_segment(name)
            || matches!(name, "tests" | "__tests__" | "node_modules" | "target")
        {
            continue;
        }
        let path = entry.path();
        let rel = format!("{rel_prefix}/{name}");
        let fmeta = fs::symlink_metadata(&path)
            .map_err(|e| format!("failed statting {}: {e}", path.display()))?;
        if fmeta.file_type().is_symlink() {
            return Err(format!("refusing to stage symlinked UI asset entry {}", path.display()));
        }
        if fmeta.is_dir() {
            collect_allowlisted_tree(canon_root, &path, &rel, out)?;
        } else if fmeta.is_file() {
            if is_build_config_json(name) || is_frontend_test_path(&[name]) || !is_servable_ext(name)
            {
                continue;
            }
            if fmeta.len() > MAX_STAGED_ASSET_BYTES {
                return Err(format!(
                    "UI asset `{rel}` exceeds {MAX_STAGED_ASSET_BYTES}-byte limit ({} bytes)",
                    fmeta.len()
                ));
            }
            let canon = fs::canonicalize(&path)
                .map_err(|e| format!("failed canonicalizing {}: {e}", path.display()))?;
            if !canon.starts_with(canon_root) {
                return Err(format!("UI asset `{rel}` escapes root {}", canon_root.display()));
            }
            out.insert(rel, canon);
        }
    }
    Ok(())
}

fn collect_exact_file(
    canon_root: &Path,
    rel: &str,
    out: &mut BTreeMap<String, PathBuf>,
) -> Result<(), String> {
    let mut cur = canon_root.to_path_buf();
    let segs: Vec<&str> = rel.split('/').collect();
    for (idx, seg) in segs.iter().enumerate() {
        cur.push(seg);
        let meta = match fs::symlink_metadata(&cur) {
            Ok(m) => m,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(format!("failed statting {}: {e}", cur.display())),
        };
        if meta.file_type().is_symlink() {
            return Err(format!("refusing to stage symlinked UI asset {}", cur.display()));
        }
        if idx + 1 == segs.len() {
            if !meta.is_file() {
                return Err(format!("UI asset `{rel}` is not a regular file"));
            }
            if meta.len() > MAX_STAGED_ASSET_BYTES {
                return Err(format!(
                    "UI asset `{rel}` exceeds {MAX_STAGED_ASSET_BYTES}-byte limit ({} bytes)",
                    meta.len()
                ));
            }
            out.insert(rel.to_string(), cur);
            return Ok(());
        } else if !meta.is_dir() {
            return Ok(());
        }
    }
    Ok(())
}

fn ensure_no_symlink_dir(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => {
            Err(format!("refusing to stage symlinked directory {}", path.display()))
        }
        Ok(m) => Ok(m.is_dir()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("failed statting {}: {e}", path.display())),
    }
}

fn collect_shell_dist_modules(
    canon_root: &Path,
    out: &mut BTreeMap<String, PathBuf>,
) -> Result<(), String> {
    let shell_dir = canon_root.join("clients/web/shell");
    if !ensure_no_symlink_dir(&shell_dir)? {
        return Ok(());
    }
    let dist_dir = shell_dir.join("dist");
    if !ensure_no_symlink_dir(&dist_dir)? {
        return Ok(());
    }
    let entries =
        fs::read_dir(&dist_dir).map_err(|e| format!("failed reading {}: {e}", dist_dir.display()))?;
    for entry in entries {
        let entry =
            entry.map_err(|e| format!("failed reading entry in {}: {e}", dist_dir.display()))?;
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            return Err(format!("refusing non-UTF-8 UI asset entry in {}", dist_dir.display()));
        };
        let path = entry.path();
        let fmeta = fs::symlink_metadata(&path)
            .map_err(|e| format!("failed statting {}: {e}", path.display()))?;
        if fmeta.file_type().is_symlink() {
            return Err(format!("refusing to stage symlinked UI asset entry {}", path.display()));
        }
        if !fmeta.is_file() || !is_shell_module_dist_js_name(name) {
            continue;
        }
        let rel = format!("clients/web/shell/dist/{name}");
        if fmeta.len() > MAX_STAGED_ASSET_BYTES {
            return Err(format!(
                "UI asset `{rel}` exceeds {MAX_STAGED_ASSET_BYTES}-byte limit ({} bytes)",
                fmeta.len()
            ));
        }
        let canon = fs::canonicalize(&path)
            .map_err(|e| format!("failed canonicalizing {}: {e}", path.display()))?;
        if !canon.starts_with(canon_root) {
            return Err(format!("UI asset `{rel}` escapes root {}", canon_root.display()));
        }
        out.insert(rel, canon);
    }
    Ok(())
}

fn collect_allowlisted_assets(
    root: &Path,
    plugin_roots: &[&str],
) -> Result<BTreeMap<String, PathBuf>, String> {
    let canon_root = fs::canonicalize(root)
        .map_err(|e| format!("failed canonicalizing UI asset root {}: {e}", root.display()))?;
    if !canon_root.is_dir() {
        return Err(format!("UI asset root {} is not a directory", root.display()));
    }
    let mut files = BTreeMap::new();
    for name in ALLOWED_UI_DIST_FILES {
        collect_exact_file(&canon_root, &format!("clients/web/dist/{name}"), &mut files)?;
    }
    collect_exact_file(&canon_root, "clients/web/static/manifest.webmanifest", &mut files)?;
    if ensure_no_symlink_dir(&canon_root.join("clients"))?
        && ensure_no_symlink_dir(&canon_root.join("clients/web"))?
    {
        for sub in ALLOWED_UI_SUBDIRS {
            let rel = format!("clients/web/{sub}");
            collect_allowlisted_tree(&canon_root, &canon_root.join(&rel), &rel, &mut files)?;
        }
        collect_shell_dist_modules(&canon_root, &mut files)?;
    }
    let agent_dir = canon_root.join(AGENT_PLUGIN_DIR);
    if ensure_no_symlink_dir(&agent_dir)? {
        for sub in PLUGIN_ASSET_SUBDIRS {
            let rel = format!("{AGENT_PLUGIN_DIR}/{sub}");
            collect_allowlisted_tree(&canon_root, &agent_dir.join(sub), &rel, &mut files)?;
        }
    }
    for prefix in plugin_roots {
        validate_plugin_root_prefix(prefix)?;
        let mut cur = canon_root.clone();
        let mut exists = true;
        for seg in prefix.split('/') {
            cur.push(seg);
            if !ensure_no_symlink_dir(&cur)? {
                exists = false;
                break;
            }
        }
        if !exists {
            continue;
        }
        let entries =
            fs::read_dir(&cur).map_err(|e| format!("failed reading {}: {e}", cur.display()))?;
        for entry in entries {
            let entry =
                entry.map_err(|e| format!("failed reading entry in {}: {e}", cur.display()))?;
            let name_os = entry.file_name();
            let Some(plugin_name) = name_os.to_str() else {
                continue;
            };
            if !is_safe_plugin_name(plugin_name) {
                continue;
            }
            let plugin_dir = entry.path();
            if !ensure_no_symlink_dir(&plugin_dir)? {
                continue;
            }
            for sub in PLUGIN_ASSET_SUBDIRS {
                let rel = format!("{prefix}/{plugin_name}/{sub}");
                collect_allowlisted_tree(&canon_root, &plugin_dir.join(sub), &rel, &mut files)?;
            }
        }
    }
    Ok(files)
}

fn digest_asset_map(files: &BTreeMap<String, PathBuf>) -> Result<String, String> {
    let mut hasher = Sha256::new();
    for (rel, path) in files {
        let (file_sha, len) = sha256_file(path)?;
        hasher.update(rel.as_bytes());
        hasher.update(b"\0");
        hasher.update(len.to_string().as_bytes());
        hasher.update(b"\0");
        hasher.update(file_sha.as_bytes());
        hasher.update(b"\n");
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// Computes the deterministic 64-hex SHA-256 over all allowlisted files inside a staged
/// `ui-assets` directory (or repo root) using [`DEFAULT_PLUGIN_ROOT_PREFIXES`]. Fails closed if
/// any symlink is present inside `dir`.
pub fn compute_ui_assets_dir_sha256(dir: &Path) -> Result<String, String> {
    compute_ui_assets_dir_sha256_with_plugin_roots(dir, DEFAULT_PLUGIN_ROOT_PREFIXES)
}

/// Like [`compute_ui_assets_dir_sha256`], parameterized over `plugin_roots`.
pub fn compute_ui_assets_dir_sha256_with_plugin_roots(
    dir: &Path,
    plugin_roots: &[&str],
) -> Result<String, String> {
    let files = collect_allowlisted_assets(dir, plugin_roots)?;
    if files.is_empty() {
        return Err(format!("no allowlisted UI assets found in {}", dir.display()));
    }
    digest_asset_map(&files)
}

/// Copies strictly allowlisted, non-symlink, regular UI & plugin UI static assets from `src_root`
/// into `dst_dir` using [`DEFAULT_PLUGIN_ROOT_PREFIXES`] and returns their deterministic SHA-256.
pub fn stage_ui_assets_from_repo(
    src_root: &Path,
    dst_dir: &Path,
) -> Result<StagedUiAssets, String> {
    stage_ui_assets_from_repo_with_plugin_roots(src_root, dst_dir, DEFAULT_PLUGIN_ROOT_PREFIXES)
}

/// Like [`stage_ui_assets_from_repo`], parameterized over `plugin_roots`.
pub fn stage_ui_assets_from_repo_with_plugin_roots(
    src_root: &Path,
    dst_dir: &Path,
    plugin_roots: &[&str],
) -> Result<StagedUiAssets, String> {
    let files = collect_allowlisted_assets(src_root, plugin_roots)?;
    if files.is_empty() {
        return Err(format!("no allowlisted UI assets found under {}", src_root.display()));
    }
    fs::create_dir_all(dst_dir)
        .map_err(|e| format!("failed creating {}: {e}", dst_dir.display()))?;
    let mut hasher = Sha256::new();
    for (rel, src_path) in &files {
        let dst_path = dst_dir.join(rel);
        if let Some(parent) = dst_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed creating {}: {e}", parent.display()))?;
        }
        fs::copy(src_path, &dst_path).map_err(|e| {
            format!("failed copying {} -> {}: {e}", src_path.display(), dst_path.display())
        })?;
        let (file_sha, len) = sha256_file(&dst_path)?;
        hasher.update(rel.as_bytes());
        hasher.update(b"\0");
        hasher.update(len.to_string().as_bytes());
        hasher.update(b"\0");
        hasher.update(file_sha.as_bytes());
        hasher.update(b"\n");
    }
    Ok(StagedUiAssets { assets_sha256: format!("{:x}", hasher.finalize()), file_count: files.len() })
}

fn atomic_replace_symlink(link_path: &Path, target: &Path) -> Result<(), String> {
    let parent = link_path
        .parent()
        .ok_or_else(|| format!("symlink path {} has no parent", link_path.display()))?;
    fs::create_dir_all(parent)
        .map_err(|e| format!("failed creating {}: {e}", parent.display()))?;
    let tmp_link = parent.join(format!(".ui-assets.next.{}", next_unique_suffix()));
    let _ = fs::remove_file(&tmp_link);
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, &tmp_link).map_err(|e| {
        format!("failed creating symlink {} -> {}: {e}", tmp_link.display(), target.display())
    })?;
    #[cfg(not(unix))]
    return Err("atomic UI asset symlink swap requires unix".to_string());
    if let Err(e) = fs::rename(&tmp_link, link_path) {
        let _ = fs::remove_file(&tmp_link);
        return Err(format!(
            "failed swapping symlink {} -> {}: {e}",
            tmp_link.display(),
            link_path.display()
        ));
    }
    Ok(())
}

fn capture_existing_target(
    target_link: &Path,
    releases_dir: &Path,
) -> Result<Option<PathBuf>, String> {
    let meta = match fs::symlink_metadata(target_link) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("failed statting {}: {e}", target_link.display())),
    };
    if meta.file_type().is_symlink() {
        return match fs::canonicalize(target_link) {
            Ok(p) if p.is_dir() => Ok(Some(p)),
            _ => Ok(None),
        };
    }
    if meta.is_dir() {
        fs::create_dir_all(releases_dir)
            .map_err(|e| format!("failed creating {}: {e}", releases_dir.display()))?;
        let preserved = releases_dir.join(format!("prev-{}", next_unique_suffix()));
        fs::rename(target_link, &preserved).map_err(|e| {
            format!(
                "failed moving legacy UI assets dir {} -> {}: {e}",
                target_link.display(),
                preserved.display()
            )
        })?;
        return Ok(Some(preserved));
    }
    Err(format!(
        "UI assets target {} exists and is neither a symlink nor a directory",
        target_link.display()
    ))
}

fn update_lkg_link(parent: &Path, previous: Option<&Path>) -> Result<(), String> {
    let lkg_link = parent.join(UI_ASSETS_LKG_LINK);
    match previous {
        Some(prev) => atomic_replace_symlink(&lkg_link, prev),
        None => match fs::remove_file(&lkg_link) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("failed removing {}: {e}", lkg_link.display())),
        },
    }
}

/// Stages allowlisted UI assets from `src_root` into `<parent>/.ui-assets.releases/<sha16>` and
/// atomically swaps `target_link` via a single POSIX `rename(2)` over a symlink, preserving the
/// prior release in `<parent>/.ui-assets.lkg`.
pub fn install_ui_assets_atomic(
    src_root: &Path,
    target_link: &Path,
) -> Result<UiAssetsSwap, String> {
    install_ui_assets_atomic_with_plugin_roots(src_root, target_link, DEFAULT_PLUGIN_ROOT_PREFIXES)
}

/// Like [`install_ui_assets_atomic`], parameterized over `plugin_roots`.
pub fn install_ui_assets_atomic_with_plugin_roots(
    src_root: &Path,
    target_link: &Path,
    plugin_roots: &[&str],
) -> Result<UiAssetsSwap, String> {
    let parent = target_link
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| format!("UI assets target {} has no parent", target_link.display()))?;
    fs::create_dir_all(parent)
        .map_err(|e| format!("failed creating {}: {e}", parent.display()))?;
    let canon_parent = fs::canonicalize(parent)
        .map_err(|e| format!("failed canonicalizing {}: {e}", parent.display()))?;
    let target_name = target_link
        .file_name()
        .ok_or_else(|| format!("UI assets target {} has no file name", target_link.display()))?;
    let target = canon_parent.join(target_name);
    let releases_dir = canon_parent.join(UI_ASSETS_RELEASES_DIR);
    fs::create_dir_all(&releases_dir)
        .map_err(|e| format!("failed creating {}: {e}", releases_dir.display()))?;

    let staging = releases_dir.join(format!(".staging.{}", next_unique_suffix()));
    let staged = match stage_ui_assets_from_repo_with_plugin_roots(src_root, &staging, plugin_roots)
    {
        Ok(s) => s,
        Err(e) => {
            let _ = fs::remove_dir_all(&staging);
            return Err(e);
        }
    };

    let sha16 = &staged.assets_sha256[..staged.assets_sha256.len().min(16)];
    let preferred_release = releases_dir.join(sha16);
    let release_dir = if preferred_release.is_dir()
        && compute_ui_assets_dir_sha256_with_plugin_roots(&preferred_release, plugin_roots)
            .ok()
            .as_deref()
            == Some(staged.assets_sha256.as_str())
    {
        let _ = fs::remove_dir_all(&staging);
        preferred_release
    } else if !preferred_release.exists() && fs::rename(&staging, &preferred_release).is_ok() {
        preferred_release
    } else {
        let unique = releases_dir.join(format!("{sha16}-{}", next_unique_suffix()));
        if let Err(e) = fs::rename(&staging, &unique) {
            let _ = fs::remove_dir_all(&staging);
            return Err(format!("failed finalizing staged UI assets {}: {e}", unique.display()));
        }
        unique
    };

    let previous = capture_existing_target(&target, &releases_dir)?;
    let same_content = previous.as_deref().is_some_and(|prev| {
        prev == release_dir
            || compute_ui_assets_dir_sha256_with_plugin_roots(prev, plugin_roots).ok().as_deref()
                == Some(staged.assets_sha256.as_str())
    });
    if same_content && fs::symlink_metadata(&target).is_ok_and(|m| m.file_type().is_symlink()) {
        return Ok(UiAssetsSwap {
            target,
            release_dir: previous.clone(),
            previous,
            assets_sha256: Some(staged.assets_sha256),
            file_count: staged.file_count,
            changed: false,
        });
    }

    update_lkg_link(&canon_parent, previous.as_deref())?;
    atomic_replace_symlink(&target, &release_dir)?;
    Ok(UiAssetsSwap {
        target,
        release_dir: Some(release_dir),
        previous,
        assets_sha256: Some(staged.assets_sha256),
        file_count: staged.file_count,
        changed: !same_content,
    })
}

/// Atomically restores `swap.target` to `swap.previous`, or removes `swap.target` when there was no
/// previous overlay (returning the UI server immediately to compiled-in embedded assets).
pub fn rollback_ui_assets_swap(swap: &UiAssetsSwap) -> Result<(), String> {
    if let Some(ref prev) = swap.previous {
        if prev.is_dir() {
            return atomic_replace_symlink(&swap.target, prev);
        }
    }
    match fs::symlink_metadata(&swap.target) {
        Ok(m) if m.file_type().is_symlink() || m.is_file() => fs::remove_file(&swap.target)
            .map_err(|e| format!("failed removing {}: {e}", swap.target.display())),
        Ok(m) if m.is_dir() => fs::remove_dir_all(&swap.target)
            .map_err(|e| format!("failed removing {}: {e}", swap.target.display())),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("failed statting {}: {e}", swap.target.display())),
    }
}

/// Reverts `target_link` to `<parent>/.ui-assets.lkg` (or removes it to fall back to compiled-in
/// embedded assets when no distinct prior overlay exists) **only** if `target_link` currently
/// resolves to `failed_sha`.
pub fn rollback_ui_assets_overlay_if_sha(
    target_link: &Path,
    failed_sha: &str,
    dry_run: bool,
) -> Result<bool, String> {
    rollback_ui_assets_overlay_if_sha_with_plugin_roots(
        target_link,
        failed_sha,
        dry_run,
        DEFAULT_PLUGIN_ROOT_PREFIXES,
    )
}

/// Like [`rollback_ui_assets_overlay_if_sha`], parameterized over `plugin_roots`.
pub fn rollback_ui_assets_overlay_if_sha_with_plugin_roots(
    target_link: &Path,
    failed_sha: &str,
    dry_run: bool,
    plugin_roots: &[&str],
) -> Result<bool, String> {
    match fs::symlink_metadata(target_link) {
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(format!("failed statting {}: {e}", target_link.display())),
    }
    let Ok(actual_sha) = compute_ui_assets_dir_sha256_with_plugin_roots(target_link, plugin_roots)
    else {
        return Ok(false);
    };
    if actual_sha != failed_sha {
        return Ok(false);
    }
    if dry_run {
        return Ok(true);
    }
    let previous = target_link
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .and_then(|parent| fs::canonicalize(parent.join(UI_ASSETS_LKG_LINK)).ok())
        .filter(|prev| {
            prev.is_dir()
                && compute_ui_assets_dir_sha256_with_plugin_roots(prev, plugin_roots)
                    .ok()
                    .as_deref()
                    != Some(failed_sha)
        });
    rollback_ui_assets_swap(&UiAssetsSwap {
        target: target_link.to_path_buf(),
        release_dir: None,
        previous,
        assets_sha256: None,
        file_count: 0,
        changed: true,
    })?;
    prune_ui_assets_releases(target_link);
    Ok(true)
}

/// Removes an active `ui-assets` overlay before a full binary deploy so a stale older overlay
/// never shadows the new binary's compiled-in embedded assets. Preserves the cleared release in
/// `.ui-assets.lkg` and returns a [`UiAssetsSwap`] handle so a failed deploy can restore it.
pub fn clear_ui_assets_overlay(target_link: &Path) -> Result<Option<UiAssetsSwap>, String> {
    let meta = match fs::symlink_metadata(target_link) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("failed statting {}: {e}", target_link.display())),
    };
    let parent = target_link
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| format!("UI assets target {} has no parent", target_link.display()))?;
    let canon_parent = fs::canonicalize(parent)
        .map_err(|e| format!("failed canonicalizing {}: {e}", parent.display()))?;
    let target_name = target_link
        .file_name()
        .ok_or_else(|| format!("UI assets target {} has no file name", target_link.display()))?;
    let target = canon_parent.join(target_name);
    let releases_dir = canon_parent.join(UI_ASSETS_RELEASES_DIR);
    let was_symlink = meta.file_type().is_symlink();
    let previous = capture_existing_target(&target, &releases_dir)?;
    if previous.is_some() {
        update_lkg_link(&canon_parent, previous.as_deref())?;
    }
    if was_symlink {
        match fs::remove_file(&target) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(format!("failed removing {}: {e}", target.display())),
        }
    }
    Ok(Some(UiAssetsSwap {
        target,
        release_dir: None,
        previous,
        assets_sha256: None,
        file_count: 0,
        changed: true,
    }))
}

/// Removes unreferenced release directories under `<parent>/.ui-assets.releases`, keeping only the
/// directories currently referenced by `target_link` and `<parent>/.ui-assets.lkg`.
pub fn prune_ui_assets_releases(target_link: &Path) {
    prune_ui_assets_releases_keeping(target_link, &[]);
}

/// Like [`prune_ui_assets_releases`], additionally retaining any directories in `extra_keep`.
pub fn prune_ui_assets_releases_keeping(target_link: &Path, extra_keep: &[&Path]) {
    let Some(parent) = target_link.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return;
    };
    let releases_dir = parent.join(UI_ASSETS_RELEASES_DIR);
    let Ok(entries) = fs::read_dir(&releases_dir) else {
        return;
    };
    let mut keep = BTreeSet::new();
    if let Ok(p) = fs::canonicalize(target_link) {
        keep.insert(p);
    }
    if let Ok(p) = fs::canonicalize(parent.join(UI_ASSETS_LKG_LINK)) {
        keep.insert(p);
    }
    for extra in extra_keep {
        if let Ok(p) = fs::canonicalize(extra) {
            keep.insert(p);
        }
    }
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let name = entry.file_name();
        if name.to_str().is_some_and(|n| n.starts_with(".staging.")) {
            continue;
        }
        let canon = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if !keep.contains(&canon) {
            let _ = fs::remove_dir_all(&path);
        }
    }
}
