//! Portable verified Last-Known-Good (`.lkg`) backup/manifest, candidate smoke validation,
//! optional asset bundle snapshotting, atomic promote, and idempotent LKG rollback.
//!
//! Downstream stacks customize managed/serving binary names and `--build-info` probing via
//! [`LkgProfile`] without forking the `.lkg` lifecycle.

use crate::capture::{apply_optional_bearer, loopback_http_client, HealthProbePayload};
use crate::promote_train::ServingRevProbe;
use crate::scrub_flywheel_child_env;
pub use crate::ui_assets::sha256_file;
use clap::Args;
use impromptu_core::state::redact_uri_passwords_in_text;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const LKG_DIR_NAME: &str = ".lkg";
pub const LKG_PREV_DIR_NAME: &str = ".lkg.prev";
pub const LKG_MANIFEST_FILENAME: &str = "manifest.json";
pub const LKG_ASSETS_SUBDIR: &str = "assets";
pub const LKG_LIVE_SWARM_CONFIG_FILENAME: &str = "live_swarm.toml";
pub const LAST_ROLLBACK_FILENAME: &str = ".last_rollback.json";
pub const LKG_SCHEMA_VERSION: u32 = 1;

/// Default OSS managed, serving, and `--help`-smoke-tested binaries.
pub const DEFAULT_MANAGED_BINARIES: &[&str] = &["imp"];
pub const DEFAULT_CRITICAL_SERVING_BINARIES: &[&str] = &["imp"];
pub const DEFAULT_CANDIDATE_HELP_SMOKE_BINARIES: &[&str] = &["imp"];

const DEFAULT_CONFIG_MODE: u32 = 0o600;
const CONFIG_CHECK_TIMEOUT: Duration = Duration::from_secs(5);
const SERVING_REV_HTTP_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_ROLLBACK_REASON_BYTES: usize = 512;
const ETXTBSY_INITIAL_BACKOFF: Duration = Duration::from_millis(10);
const ETXTBSY_MAX_BACKOFF: Duration = Duration::from_millis(160);
const EXEC_MAGIC: &[[u8; 4]] = &[
    *b"\x7fELF",
    [0xcf, 0xfa, 0xed, 0xfe],
    [0xfe, 0xed, 0xfa, 0xcf],
    [0xca, 0xfe, 0xba, 0xbe],
];
static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn next_temp_suffix() -> String {
    format!("{}.{}", std::process::id(), TEMP_SEQ.fetch_add(1, Ordering::Relaxed))
}

/// Callback probing an executable's embedded monotonic numeric build revision.
pub type BuildClProbeFn = fn(&Path) -> Result<Option<u64>, String>;

/// Stack-specific binary policy and optional build-revision probe for `.lkg` operations.
#[derive(Clone, Copy)]
pub struct LkgProfile<'a> {
    pub managed_binaries: &'a [&'a str],
    pub critical_serving_binaries: &'a [&'a str],
    pub build_info_binaries: &'a [&'a str],
    pub help_smoke_binaries: &'a [&'a str],
    pub config_check_binary: Option<&'a str>,
    pub probe_build_cl: Option<BuildClProbeFn>,
}

impl std::fmt::Debug for LkgProfile<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LkgProfile")
            .field("managed_binaries", &self.managed_binaries)
            .field("critical_serving_binaries", &self.critical_serving_binaries)
            .field("build_info_binaries", &self.build_info_binaries)
            .field("help_smoke_binaries", &self.help_smoke_binaries)
            .field("config_check_binary", &self.config_check_binary)
            .field("has_probe_build_cl", &self.probe_build_cl.is_some())
            .finish()
    }
}

/// Default OSS [`LkgProfile`] for standalone `imp` installations.
pub const OSS_LKG_PROFILE: LkgProfile<'static> = LkgProfile {
    managed_binaries: DEFAULT_MANAGED_BINARIES,
    critical_serving_binaries: DEFAULT_CRITICAL_SERVING_BINARIES,
    build_info_binaries: DEFAULT_MANAGED_BINARIES,
    help_smoke_binaries: DEFAULT_CANDIDATE_HELP_SMOKE_BINARIES,
    config_check_binary: Some("imp"),
    probe_build_cl: Some(probe_binary_build_rev_num),
};

impl Default for LkgProfile<'static> {
    fn default() -> Self {
        OSS_LKG_PROFILE
    }
}

/// Retries `op` with bounded exponential backoff (`10..=160 ms`, 6 total attempts) strictly on
/// transient `ErrorKind::ExecutableFileBusy` (`ETXTBSY`) from freshly staged executables.
fn retry_on_etxtbsy<T, F>(mut op: F) -> std::io::Result<T>
where
    F: FnMut() -> std::io::Result<T>,
{
    let mut backoff = ETXTBSY_INITIAL_BACKOFF;
    loop {
        match op() {
            Ok(val) => return Ok(val),
            Err(e)
                if e.kind() == ErrorKind::ExecutableFileBusy && backoff <= ETXTBSY_MAX_BACKOFF =>
            {
                std::thread::sleep(backoff);
                backoff *= 2;
            }
            Err(e) => return Err(e),
        }
    }
}

/// Probes `<path> --build-info` for an optional monotonic numeric revision (`current_cl` or numeric
/// `build_rev`), retrying transient `ETXTBSY` on freshly staged executables.
pub fn probe_binary_build_rev_num(path: &Path) -> Result<Option<u64>, String> {
    let out = retry_on_etxtbsy(|| {
        let mut cmd = Command::new(path);
        scrub_flywheel_child_env(&mut cmd);
        cmd.arg("--build-info").stdin(Stdio::null()).output()
    })
    .map_err(|e| format!("failed to probe --build-info on {}: {e}", path.display()))?;
    if !out.status.success() {
        return Ok(None);
    }
    let Ok(val) = serde_json::from_slice::<Value>(&out.stdout) else {
        return Ok(None);
    };
    Ok(val.get("current_cl").and_then(Value::as_u64).or_else(|| {
        let s = val.get("build_rev").and_then(Value::as_str)?.trim();
        let s = s.strip_prefix('@').unwrap_or(s);
        (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse::<u64>().ok())
            .flatten()
    }))
}

fn validate_binary_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.ends_with(".prev")
        || name.ends_with(".failed")
    {
        return Err(format!("invalid binary name: '{name}'"));
    }
    Ok(())
}

fn ensure_executable_file(path: &Path) -> Result<(), String> {
    let meta = fs::metadata(path).map_err(|e| format!("missing binary {}: {e}", path.display()))?;
    if !meta.is_file() || meta.len() == 0 {
        return Err(format!("invalid binary {}: expected non-empty file", path.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return Err(format!("binary {} is not executable", path.display()));
        }
    }
    Ok(())
}

fn is_valid_executable_header(path: &Path) -> bool {
    let mut m = [0u8; 4];
    let ok = File::open(path).and_then(|mut f| f.read(&mut m));
    ok.is_ok_and(|n| (n >= 2 && m[..2] == *b"#!") || (n == 4 && EXEC_MAGIC.contains(&m)))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoredBinary {
    pub name: String,
    pub prev_backup: PathBuf,
    pub target: PathBuf,
    pub failed_backup: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LkgEntry {
    pub rel_path: String,
    pub sha256: String,
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_cl: Option<u64>,
    #[serde(default = "default_entry_mode")]
    pub mode: u32,
}

fn default_entry_mode() -> u32 {
    0o755
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LkgManifest {
    pub schema_version: u32,
    pub created_at_epoch_secs: u64,
    pub verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_cl: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub demo_canary_boot_id: Option<String>,
    pub binaries: BTreeMap<String, LkgEntry>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub assets: BTreeMap<String, LkgEntry>,
    /// Paired `live_swarm.toml` snapshot committed atomically alongside `binaries` so rolling back
    /// the serving binary across a `deny_unknown_fields` config migration never crash-loops.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_swarm_config: Option<LkgEntry>,
}

fn serving_cl_from_entries(
    binaries: &BTreeMap<String, LkgEntry>,
    serving_binaries: &[&str],
) -> Option<u64> {
    serving_binaries
        .iter()
        .filter_map(|name| binaries.get(*name).and_then(|e| e.build_cl))
        .min()
}

fn resolve_lkg_build_cl(
    explicit: Option<u64>,
    binaries: &BTreeMap<String, LkgEntry>,
    serving_binaries: &[&str],
) -> Option<u64> {
    let serving = serving_cl_from_entries(binaries, serving_binaries);
    match (explicit, serving) {
        // Preserve a higher fast-forwarded revision while refusing to let a stale untouched
        // companion binary pin top-level `build_cl` below the serving binary's embedded revision.
        (Some(top), Some(srv)) => Some(top.max(srv)),
        (Some(top), None) => Some(top),
        (None, Some(srv)) => Some(srv),
        (None, None) => binaries.values().filter_map(|e| e.build_cl).min(),
    }
}

impl LkgManifest {
    /// Embedded `build_cl` of the configured critical serving binaries, if recorded in `binaries`.
    pub fn serving_build_cl_for(&self, serving_binaries: &[&str]) -> Option<u64> {
        serving_cl_from_entries(&self.binaries, serving_binaries)
    }

    /// Truthful top-level `build_cl` for display and comparisons, preferring `serving_binaries`
    /// over legacy manifests whose `build_cl` was pinned to an older untouched companion binary.
    pub fn effective_build_cl_for(&self, serving_binaries: &[&str]) -> Option<u64> {
        resolve_lkg_build_cl(self.build_cl, &self.binaries, serving_binaries)
    }
}

/// Computes the representative `build_cl` for an LKG snapshot from per-binary `build_cls`,
/// preferring `serving_binaries` so slim 1-binary promotes are not pinned to a stale companion.
pub fn representative_lkg_build_cl_for(
    build_cls: &BTreeMap<String, Option<u64>>,
    serving_binaries: &[&str],
) -> Option<u64> {
    serving_binaries
        .iter()
        .filter_map(|name| build_cls.get(*name).copied().flatten())
        .min()
        .or_else(|| build_cls.values().flatten().copied().min())
}

/// Computes the representative `build_cl` using [`DEFAULT_CRITICAL_SERVING_BINARIES`].
pub fn representative_lkg_build_cl(build_cls: &BTreeMap<String, Option<u64>>) -> Option<u64> {
    representative_lkg_build_cl_for(build_cls, DEFAULT_CRITICAL_SERVING_BINARIES)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigRestoreReason {
    OlderServingBuildCl,
    ConfigCheckFailed,
}

impl ConfigRestoreReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OlderServingBuildCl => "older_serving_build_cl",
            Self::ConfigCheckFailed => "config_check_failed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoredConfig {
    pub path: PathBuf,
    pub resolved_target: PathBuf,
    pub failed_backup: PathBuf,
    pub reason: ConfigRestoreReason,
    pub mode: u32,
}

#[derive(Debug, Clone)]
pub struct LkgCommitSpec<'a> {
    pub binaries: &'a [String],
    pub build_cls: &'a BTreeMap<String, Option<u64>>,
    pub build_cl: Option<u64>,
    pub boot_id: Option<String>,
    pub ui_version: Option<String>,
    pub demo_canary_boot_id: Option<String>,
    pub assets_dir: Option<&'a Path>,
    pub live_swarm_config: Option<&'a Path>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct LkgRestoreOptions<'a> {
    pub requested: &'a [String],
    pub assets_dir: Option<&'a Path>,
    pub live_swarm_config: Option<&'a Path>,
    pub dry_run: bool,
    pub skip_matching_binaries: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LkgRestoreOutcome {
    pub source_kind: &'static str,
    pub restored: Vec<RestoredBinary>,
    pub manifest: LkgManifest,
    pub restored_assets: Vec<PathBuf>,
    pub restored_config: Option<RestoredConfig>,
}

/// Parameters for [`promote_binaries_with_lkg`].
#[derive(Debug, Clone)]
pub struct LkgPromoteSpec<'a> {
    pub source_dir: &'a Path,
    pub bin_dir: &'a Path,
    pub binaries: &'a [String],
    pub assets_src: Option<&'a Path>,
    pub assets_dst: Option<&'a Path>,
    pub live_swarm_config: Option<&'a Path>,
    pub build_cl: Option<u64>,
    pub boot_id: Option<String>,
    pub ui_version: Option<String>,
    pub skip_smoke: bool,
    pub dry_run: bool,
}

/// Outcome of [`promote_binaries_with_lkg`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LkgPromoteOutcome {
    pub dry_run: bool,
    pub promoted_binaries: Vec<String>,
    pub swapped_assets: Vec<PathBuf>,
    pub manifest: Option<LkgManifest>,
}

pub fn lkg_dir_for(bin_dir: &Path) -> PathBuf {
    bin_dir.join(LKG_DIR_NAME)
}

pub fn lkg_prev_dir_for(bin_dir: &Path) -> PathBuf {
    bin_dir.join(LKG_PREV_DIR_NAME)
}

pub fn lkg_manifest_path(bin_dir: &Path) -> PathBuf {
    lkg_dir_for(bin_dir).join(LKG_MANIFEST_FILENAME)
}

pub fn copy_atomic_file_with_mode(
    src: &Path,
    dst: &Path,
    tag: &str,
    mode: u32,
) -> Result<(), String> {
    let parent = dst.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|e| format!("failed creating {}: {e}", parent.display()))?;
    let name = dst
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("invalid destination path {}", dst.display()))?;
    let tmp = parent.join(format!(".{name}.{tag}.tmp.{}", next_temp_suffix()));
    let res = (|| -> Result<(), String> {
        let mut reader =
            File::open(src).map_err(|e| format!("open {} failed: {e}", src.display()))?;
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // Create temp files owner-only (0600) so secret-bearing configs are never briefly
            // exposed with wider permissions before `set_permissions` applies `mode`.
            opts.mode(DEFAULT_CONFIG_MODE);
        }
        let mut writer =
            opts.open(&tmp).map_err(|e| format!("create {} failed: {e}", tmp.display()))?;
        std::io::copy(&mut reader, &mut writer)
            .map_err(|e| format!("copy {} -> {} failed: {e}", src.display(), tmp.display()))?;
        writer.sync_all().map_err(|e| format!("fsync {}: {e}", tmp.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            writer
                .set_permissions(fs::Permissions::from_mode(mode & 0o777))
                .map_err(|e| format!("chmod {}: {e}", tmp.display()))?;
        }
        #[cfg(not(unix))]
        let _ = mode;
        drop(writer);
        fs::rename(&tmp, dst)
            .map_err(|e| format!("rename {} -> {} failed: {e}", tmp.display(), dst.display()))?;
        Ok(())
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}

/// Atomically writes `bytes` to `dst` via a sibling temp file, `fsync`, and `rename`.
pub fn write_atomic_bytes(dst: &Path, bytes: &[u8], tag: &str) -> Result<(), String> {
    let parent = dst.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|e| format!("failed creating {}: {e}", parent.display()))?;
    let name = dst
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("invalid destination path {}", dst.display()))?;
    let tmp = parent.join(format!(".{name}.{tag}.tmp.{}", next_temp_suffix()));
    let res = (|| -> Result<(), String> {
        fs::write(&tmp, bytes).map_err(|e| format!("failed writing {}: {e}", tmp.display()))?;
        File::open(&tmp)
            .and_then(|f| f.sync_all())
            .map_err(|e| format!("fsync {}: {e}", tmp.display()))?;
        fs::rename(&tmp, dst)
            .map_err(|e| format!("rename {} -> {} failed: {e}", tmp.display(), dst.display()))?;
        Ok(())
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}

fn file_mode(path: &Path, default_mode: u32) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).map(|m| m.permissions().mode() & 0o777).unwrap_or(default_mode)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        default_mode
    }
}

fn validate_clean_rel_path(rel: &str) -> Result<PathBuf, String> {
    if rel.is_empty() || rel.contains('\\') {
        return Err(format!("invalid relative asset path `{rel}`"));
    }
    let p = Path::new(rel);
    if !p.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err(format!("unsafe relative asset path `{rel}`"));
    }
    Ok(p.to_path_buf())
}

pub fn collect_relative_files(root: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let rd = fs::read_dir(&dir)
            .map_err(|e| format!("failed reading asset dir {}: {e}", dir.display()))?;
        for ent in rd {
            let ent = ent.map_err(|e| format!("readdir {}: {e}", dir.display()))?;
            let path = ent.path();
            let meta =
                fs::symlink_metadata(&path).map_err(|e| format!("stat {}: {e}", path.display()))?;
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "symlinks are forbidden in managed assets: {}",
                    path.display()
                ));
            }
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() {
                let rel = path
                    .strip_prefix(root)
                    .map_err(|e| format!("strip_prefix {}: {e}", path.display()))?;
                let rel_str = rel
                    .to_str()
                    .ok_or_else(|| format!("non-UTF8 asset path: {}", rel.display()))?
                    .to_string();
                validate_clean_rel_path(&rel_str)?;
                out.push((rel_str, path));
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

pub fn validate_candidate_binaries_with_profile(
    source_dir: &Path,
    binaries: &[String],
    skip_smoke: bool,
    profile: &LkgProfile<'_>,
) -> Result<(), String> {
    let tmp_home = if !skip_smoke {
        Some(
            tempfile::tempdir()
                .map_err(|e| format!("failed creating candidate smoke tempdir: {e}"))?,
        )
    } else {
        None
    };

    for name in binaries {
        validate_binary_name(name)?;
        let path = source_dir.join(name);
        ensure_executable_file(&path)?;
        if !is_valid_executable_header(&path) {
            return Err(format!(
                "candidate binary `{name}` ({}) has invalid executable header (corrupt or unsupported format)",
                path.display()
            ));
        }
        if !skip_smoke && profile.help_smoke_binaries.contains(&name.as_str()) {
            let home = tmp_home.as_ref().expect("tempdir").path();
            run_isolated_help_smoke(name, &path, home)?;
        }
    }
    Ok(())
}

pub fn validate_candidate_binaries(
    source_dir: &Path,
    binaries: &[String],
    skip_smoke: bool,
) -> Result<(), String> {
    validate_candidate_binaries_with_profile(source_dir, binaries, skip_smoke, &OSS_LKG_PROFILE)
}

fn run_isolated_help_smoke(name: &str, path: &Path, isolated_home: &Path) -> Result<(), String> {
    let mut child = retry_on_etxtbsy(|| {
        let mut cmd = Command::new(path);
        scrub_flywheel_child_env(&mut cmd);
        cmd.arg("--help")
            .env("HOME", isolated_home)
            .env("XDG_CONFIG_HOME", isolated_home.join(".config"))
            .env("XDG_STATE_HOME", isolated_home.join(".local/state"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
    })
    .map_err(|e| format!("candidate smoke spawn failed for `{name}` ({}): {e}", path.display()))?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    let out = child.wait_with_output().ok();
                    let stderr = out
                        .as_ref()
                        .map(|o| String::from_utf8_lossy(&o.stderr).trim().to_string())
                        .unwrap_or_default();
                    return Err(format!(
                        "candidate smoke `{name} --help` failed with {status}: {stderr}"
                    ));
                }
                return Ok(());
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("candidate smoke `{name} --help` timed out after 5s"));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => {
                return Err(format!("candidate smoke wait failed for `{name}`: {e}"));
            }
        }
    }
}

pub fn validate_candidate_assets(assets_src: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    if !assets_src.is_dir() {
        return Err(format!("candidate assets dir does not exist: {}", assets_src.display()));
    }
    let files = collect_relative_files(assets_src)?;
    if files.is_empty() {
        return Err(format!("candidate assets dir {} is empty", assets_src.display()));
    }
    for (rel, path) in &files {
        let meta =
            fs::metadata(path).map_err(|e| format!("failed stat asset {}: {e}", path.display()))?;
        if meta.len() == 0 {
            return Err(format!("candidate asset `{rel}` is empty (0 bytes)"));
        }
    }
    Ok(files)
}

pub fn swap_assets_dir(
    assets_src: &Path,
    assets_dst: &Path,
    dry_run: bool,
) -> Result<Vec<PathBuf>, String> {
    let files = validate_candidate_assets(assets_src)?;
    let planned: Vec<PathBuf> = files.iter().map(|(rel, _)| assets_dst.join(rel)).collect();
    if dry_run {
        return Ok(planned);
    }
    let parent = assets_dst.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|e| format!("failed creating {}: {e}", parent.display()))?;
    let dir_name = assets_dst
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("invalid destination assets dir {}", assets_dst.display()))?;
    let suffix = next_temp_suffix();
    let staging = parent.join(format!(".{dir_name}.staging.{suffix}"));
    let old_dir = parent.join(format!(".{dir_name}.old.{suffix}"));
    if staging.exists() {
        let _ = fs::remove_dir_all(&staging);
    }
    if old_dir.exists() {
        let _ = fs::remove_dir_all(&old_dir);
    }
    fs::create_dir_all(&staging)
        .map_err(|e| format!("failed creating asset staging {}: {e}", staging.display()))?;

    let stage_res = (|| -> Result<(), String> {
        for (rel, src) in &files {
            let dst = staging.join(rel);
            let mode = if file_mode(src, 0o644) & 0o111 != 0 { 0o755 } else { 0o644 };
            copy_atomic_file_with_mode(src, &dst, "asset", mode)?;
        }
        if assets_dst.exists() {
            fs::rename(assets_dst, &old_dir)
                .map_err(|e| format!("failed rotating previous assets dir: {e}"))?;
        }
        if let Err(e) = fs::rename(&staging, assets_dst) {
            if old_dir.exists() {
                let _ = fs::rename(&old_dir, assets_dst);
            }
            return Err(format!("failed installing assets dir {}: {e}", assets_dst.display()));
        }
        if old_dir.exists() {
            let _ = fs::remove_dir_all(&old_dir);
        }
        Ok(())
    })();

    if stage_res.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    stage_res?;
    Ok(planned)
}

fn verify_lkg_entries(lkg_dir: &Path, manifest: &LkgManifest) -> Result<(), String> {
    if manifest.schema_version != LKG_SCHEMA_VERSION {
        return Err(format!(
            "unsupported LKG manifest schema_version={} (expected {LKG_SCHEMA_VERSION})",
            manifest.schema_version
        ));
    }
    if manifest.binaries.is_empty() {
        return Err("LKG manifest contains zero binaries".into());
    }
    for (name, entry) in &manifest.binaries {
        validate_binary_name(name)?;
        let bin_path = lkg_dir.join(name);
        ensure_executable_file(&bin_path)?;
        let (sha, size) = sha256_file(&bin_path)?;
        if size != entry.size_bytes || sha != entry.sha256 {
            return Err(format!(
                "corrupt LKG binary `{name}`: expected sha256={} size={}, got sha256={sha} size={size}",
                entry.sha256, entry.size_bytes
            ));
        }
    }
    for (rel, entry) in &manifest.assets {
        let rel_path = validate_clean_rel_path(rel)?;
        let asset_path = lkg_dir.join(LKG_ASSETS_SUBDIR).join(rel_path);
        if !asset_path.is_file() {
            return Err(format!("missing LKG asset {}", asset_path.display()));
        }
        let (sha, size) = sha256_file(&asset_path)?;
        if size != entry.size_bytes || sha != entry.sha256 {
            return Err(format!(
                "corrupt LKG asset `{rel}`: expected sha256={} size={}, got sha256={sha} size={size}",
                entry.sha256, entry.size_bytes
            ));
        }
    }
    if let Some(cfg_entry) = &manifest.live_swarm_config {
        if cfg_entry.rel_path != LKG_LIVE_SWARM_CONFIG_FILENAME {
            return Err(format!(
                "invalid LKG live_swarm_config rel_path `{}` (expected `{LKG_LIVE_SWARM_CONFIG_FILENAME}`)",
                cfg_entry.rel_path
            ));
        }
        let cfg_path = lkg_dir.join(LKG_LIVE_SWARM_CONFIG_FILENAME);
        let meta = fs::symlink_metadata(&cfg_path)
            .map_err(|e| format!("missing LKG config {}: {e}", cfg_path.display()))?;
        if !meta.file_type().is_file() {
            return Err(format!("LKG config {} is not a regular file", cfg_path.display()));
        }
        let (sha, size) = sha256_file(&cfg_path)?;
        if size != cfg_entry.size_bytes || sha != cfg_entry.sha256 {
            return Err(format!(
                "corrupt LKG config `{LKG_LIVE_SWARM_CONFIG_FILENAME}`: expected sha256={} size={}, got sha256={sha} size={size}",
                cfg_entry.sha256, cfg_entry.size_bytes
            ));
        }
    }
    Ok(())
}

fn resolve_existing_config_target(config_path: &Path) -> Result<Option<PathBuf>, String> {
    let meta = match fs::symlink_metadata(config_path) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("failed statting {}: {e}", config_path.display())),
    };
    if meta.file_type().is_symlink() {
        match fs::canonicalize(config_path) {
            Ok(resolved) => {
                if !resolved.is_file() {
                    return Err(format!(
                        "live swarm config symlink {} does not resolve to a regular file",
                        config_path.display()
                    ));
                }
                Ok(Some(resolved))
            }
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("failed resolving symlink {}: {e}", config_path.display())),
        }
    } else if meta.file_type().is_file() {
        Ok(Some(config_path.to_path_buf()))
    } else {
        Err(format!("live swarm config {} is not a regular file", config_path.display()))
    }
}

/// Returns `true` when `config_path` is unmanaged, absent, or matches `manifest.live_swarm_config`
/// by SHA-256 and byte size.
pub fn live_config_matches_lkg_manifest(
    config_path: Option<&Path>,
    manifest: &LkgManifest,
) -> bool {
    let Some(cp) = config_path else {
        return true;
    };
    match resolve_existing_config_target(cp) {
        Ok(None) => true,
        Ok(Some(resolved)) => manifest.live_swarm_config.as_ref().is_some_and(|entry| {
            sha256_file(&resolved)
                .is_ok_and(|(sha, size)| sha == entry.sha256 && size == entry.size_bytes)
        }),
        Err(_) => false,
    }
}

/// Runs `<bin> swarm check-config --config <config_path>` read-only with stdio suppressed and an
/// isolated `HOME`/XDG environment. Returns `false` on non-zero exit, spawn error, or timeout.
pub fn probe_binary_config_valid(bin: &Path, config_path: &Path) -> bool {
    let Ok(iso) = tempfile::tempdir() else {
        return false;
    };
    let Ok(mut child) = retry_on_etxtbsy(|| {
        let mut cmd = Command::new(bin);
        scrub_flywheel_child_env(&mut cmd);
        cmd.args(["swarm", "check-config", "--config"])
            .arg(config_path)
            .env("HOME", iso.path())
            .env("XDG_CONFIG_HOME", iso.path())
            .env("XDG_STATE_HOME", iso.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
    }) else {
        return false;
    };
    let deadline = Instant::now() + CONFIG_CHECK_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

pub fn load_and_verify_lkg_manifest_at(lkg_dir: &Path) -> Result<Option<LkgManifest>, String> {
    let manifest_path = lkg_dir.join(LKG_MANIFEST_FILENAME);
    if !manifest_path.exists() {
        return Ok(None);
    }
    let raw = fs::read_to_string(&manifest_path)
        .map_err(|e| format!("failed reading {}: {e}", manifest_path.display()))?;
    let manifest: LkgManifest = serde_json::from_str(&raw)
        .map_err(|e| format!("invalid LKG manifest {}: {e}", manifest_path.display()))?;
    verify_lkg_entries(lkg_dir, &manifest)?;
    Ok(Some(manifest))
}

pub fn load_and_verify_lkg_manifest(bin_dir: &Path) -> Result<Option<LkgManifest>, String> {
    load_and_verify_lkg_manifest_at(&lkg_dir_for(bin_dir))
}

pub fn inspect_lkg_manifest_summary(bin_dir: &Path) -> Option<LkgManifest> {
    load_and_verify_lkg_manifest(bin_dir).ok().flatten()
}

fn manifest_content_matches(a: &LkgManifest, b: &LkgManifest) -> bool {
    if a.binaries.len() != b.binaries.len() || a.assets.len() != b.assets.len() {
        return false;
    }
    a.binaries.iter().all(|(k, va)| {
        b.binaries.get(k).is_some_and(|vb| va.sha256 == vb.sha256 && va.size_bytes == vb.size_bytes)
    }) && a.assets.iter().all(|(k, va)| {
        b.assets.get(k).is_some_and(|vb| va.sha256 == vb.sha256 && va.size_bytes == vb.size_bytes)
    })
}

pub fn live_matches_lkg_manifest(
    bin_dir: &Path,
    requested: &[String],
    assets_dir: Option<&Path>,
    manifest: &LkgManifest,
) -> bool {
    let names: Vec<&String> = if requested.is_empty() {
        manifest.binaries.keys().collect()
    } else {
        requested.iter().collect()
    };
    for name in names {
        let Some(entry) = manifest.binaries.get(name) else {
            return false;
        };
        let Ok((sha, size)) = sha256_file(&bin_dir.join(name)) else {
            return false;
        };
        if sha != entry.sha256 || size != entry.size_bytes {
            return false;
        }
    }
    if let Some(adir) = assets_dir {
        for (rel, entry) in &manifest.assets {
            let Ok((sha, size)) = sha256_file(&adir.join(rel)) else {
                return false;
            };
            if sha != entry.sha256 || size != entry.size_bytes {
                return false;
            }
        }
    }
    true
}

fn snapshot_binaries_into_lkg(
    bin_dir: &Path,
    verified: bool,
    spec: &LkgCommitSpec<'_>,
    profile: &LkgProfile<'_>,
) -> Result<Option<LkgManifest>, String> {
    let mut all_names: BTreeSet<String> = BTreeSet::new();
    for name in profile.managed_binaries {
        let p = bin_dir.join(name);
        if p.is_file() && ensure_executable_file(&p).is_ok() {
            all_names.insert((*name).to_string());
        }
    }
    for name in spec.binaries {
        let p = bin_dir.join(name);
        if p.is_file() && ensure_executable_file(&p).is_ok() {
            all_names.insert(name.clone());
        }
    }
    if all_names.is_empty() {
        return Ok(None);
    }

    fs::create_dir_all(bin_dir)
        .map_err(|e| format!("failed creating {}: {e}", bin_dir.display()))?;
    let suffix = next_temp_suffix();
    let staging = bin_dir.join(format!(".lkg.staging.{suffix}"));
    if staging.exists() {
        let _ = fs::remove_dir_all(&staging);
    }
    fs::create_dir_all(&staging)
        .map_err(|e| format!("failed creating LKG staging {}: {e}", staging.display()))?;

    let stage_res = (|| -> Result<LkgManifest, String> {
        let mut bins_map = BTreeMap::new();
        for name in &all_names {
            validate_binary_name(name)?;
            let src = bin_dir.join(name);
            let dst = staging.join(name);
            copy_atomic_file_with_mode(&src, &dst, "lkg", 0o755)?;
            let (sha256, size_bytes) = sha256_file(&dst)?;
            let entry_cl = spec.build_cls.get(name).copied().flatten().or_else(|| {
                let probe = profile.probe_build_cl?;
                profile
                    .build_info_binaries
                    .contains(&name.as_str())
                    .then(|| probe(&dst).ok().flatten())
                    .flatten()
            });
            bins_map.insert(
                name.clone(),
                LkgEntry {
                    rel_path: name.clone(),
                    sha256,
                    size_bytes,
                    build_cl: entry_cl,
                    mode: 0o755,
                },
            );
        }

        let mut assets_map = BTreeMap::new();
        if let Some(adir) = spec.assets_dir.filter(|p| p.is_dir()) {
            for (rel, src_file) in collect_relative_files(adir)? {
                let dst_file = staging.join(LKG_ASSETS_SUBDIR).join(&rel);
                let mode = if file_mode(&src_file, 0o644) & 0o111 != 0 { 0o755 } else { 0o644 };
                copy_atomic_file_with_mode(&src_file, &dst_file, "lkgasset", mode)?;
                let (sha256, size_bytes) = sha256_file(&dst_file)?;
                assets_map.insert(
                    rel.clone(),
                    LkgEntry { rel_path: rel, sha256, size_bytes, build_cl: None, mode },
                );
            }
        }

        let live_swarm_config = match spec.live_swarm_config {
            Some(cfg_path) => match resolve_existing_config_target(cfg_path)? {
                Some(resolved) => {
                    let mode = file_mode(&resolved, DEFAULT_CONFIG_MODE);
                    let dst = staging.join(LKG_LIVE_SWARM_CONFIG_FILENAME);
                    copy_atomic_file_with_mode(&resolved, &dst, "lkgcfg", mode)?;
                    let (sha256, size_bytes) = sha256_file(&dst)?;
                    Some(LkgEntry {
                        rel_path: LKG_LIVE_SWARM_CONFIG_FILENAME.to_string(),
                        sha256,
                        size_bytes,
                        build_cl: serving_cl_from_entries(
                            &bins_map,
                            profile.critical_serving_binaries,
                        ),
                        mode,
                    })
                }
                None => None,
            },
            None => None,
        };

        let resolved_build_cl =
            resolve_lkg_build_cl(spec.build_cl, &bins_map, profile.critical_serving_binaries);
        let created_at_epoch_secs =
            SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let manifest = LkgManifest {
            schema_version: LKG_SCHEMA_VERSION,
            created_at_epoch_secs,
            verified,
            build_cl: resolved_build_cl,
            boot_id: spec.boot_id.clone(),
            ui_version: spec.ui_version.clone(),
            demo_canary_boot_id: spec.demo_canary_boot_id.clone(),
            binaries: bins_map,
            assets: assets_map,
            live_swarm_config,
        };
        let json_bytes = serde_json::to_vec_pretty(&manifest)
            .map_err(|e| format!("failed serializing LKG manifest: {e}"))?;
        write_atomic_bytes(&staging.join(LKG_MANIFEST_FILENAME), &json_bytes, "lkgmanifest")?;
        verify_lkg_entries(&staging, &manifest)?;

        let lkg_dir = lkg_dir_for(bin_dir);
        let prev_lkg_dir = lkg_prev_dir_for(bin_dir);
        let old_dir = bin_dir.join(format!(".lkg.old.{suffix}"));
        let old_prev_dir = bin_dir.join(format!(".lkg.prev.old.{suffix}"));
        if old_dir.exists() {
            let _ = fs::remove_dir_all(&old_dir);
        }
        if old_prev_dir.exists() {
            let _ = fs::remove_dir_all(&old_prev_dir);
        }
        let rotate_existing_to_prev = verified
            && load_and_verify_lkg_manifest(bin_dir)
                .ok()
                .flatten()
                .is_some_and(|existing| !manifest_content_matches(&existing, &manifest));

        if rotate_existing_to_prev {
            if prev_lkg_dir.exists() {
                fs::rename(&prev_lkg_dir, &old_prev_dir)
                    .map_err(|e| format!("failed rotating previous .lkg.prev dir: {e}"))?;
            }
            if let Err(e) = fs::rename(&lkg_dir, &prev_lkg_dir) {
                if old_prev_dir.exists() {
                    let _ = fs::rename(&old_prev_dir, &prev_lkg_dir);
                }
                return Err(format!("failed rotating .lkg -> .lkg.prev: {e}"));
            }
            if let Err(e) = fs::rename(&staging, &lkg_dir) {
                let _ = fs::rename(&prev_lkg_dir, &lkg_dir);
                if old_prev_dir.exists() {
                    let _ = fs::rename(&old_prev_dir, &prev_lkg_dir);
                }
                return Err(format!("failed installing LKG dir {}: {e}", lkg_dir.display()));
            }
            if old_prev_dir.exists() {
                let _ = fs::remove_dir_all(&old_prev_dir);
            }
        } else {
            if lkg_dir.exists() {
                fs::rename(&lkg_dir, &old_dir)
                    .map_err(|e| format!("failed rotating old LKG dir: {e}"))?;
            }
            if let Err(e) = fs::rename(&staging, &lkg_dir) {
                if old_dir.exists() {
                    let _ = fs::rename(&old_dir, &lkg_dir);
                }
                return Err(format!("failed installing LKG dir {}: {e}", lkg_dir.display()));
            }
            if old_dir.exists() {
                let _ = fs::remove_dir_all(&old_dir);
            }
        }
        Ok(manifest)
    })();

    if stage_res.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    stage_res.map(Some)
}

/// Preserves the existing verified `.lkg` snapshot before swapping candidate binaries, also
/// backfilling a missing paired `live_swarm.toml` snapshot when live binaries still match `.lkg`
/// and the configured serving binary validates the current config (without rotating `.lkg.prev`).
pub fn ensure_pre_swap_lkg_preserved_with_profile(
    bin_dir: &Path,
    binaries: &[String],
    assets_dir: Option<&Path>,
    live_swarm_config: Option<&Path>,
    profile: &LkgProfile<'_>,
) -> Result<Option<LkgManifest>, String> {
    if lkg_manifest_path(bin_dir).exists() {
        let existing = load_and_verify_lkg_manifest(bin_dir)?;
        if let (Some(ref m), Some(cfg_path), Some(check_name)) =
            (&existing, live_swarm_config, profile.config_check_binary)
        {
            if m.live_swarm_config.is_none()
                && (m.assets.is_empty() || assets_dir.is_some())
                && live_matches_lkg_manifest(bin_dir, &[], assets_dir, m)
            {
                if let Ok(Some(resolved)) = resolve_existing_config_target(cfg_path) {
                    let lkg_bin = lkg_dir_for(bin_dir).join(check_name);
                    if lkg_bin.is_file() && probe_binary_config_valid(&lkg_bin, &resolved) {
                        let existing_names: Vec<String> = m.binaries.keys().cloned().collect();
                        let existing_cls: BTreeMap<String, Option<u64>> =
                            m.binaries.iter().map(|(k, v)| (k.clone(), v.build_cl)).collect();
                        return snapshot_binaries_into_lkg(
                            bin_dir,
                            m.verified,
                            &LkgCommitSpec {
                                binaries: &existing_names,
                                build_cls: &existing_cls,
                                build_cl: m
                                    .effective_build_cl_for(profile.critical_serving_binaries),
                                boot_id: m.boot_id.clone(),
                                ui_version: m.ui_version.clone(),
                                demo_canary_boot_id: m.demo_canary_boot_id.clone(),
                                assets_dir,
                                live_swarm_config: Some(cfg_path),
                            },
                            profile,
                        );
                    }
                }
            }
        }
        return Ok(existing);
    }
    let empty_cls = BTreeMap::new();
    snapshot_binaries_into_lkg(
        bin_dir,
        false,
        &LkgCommitSpec {
            binaries,
            build_cls: &empty_cls,
            build_cl: None,
            boot_id: None,
            ui_version: None,
            demo_canary_boot_id: None,
            assets_dir,
            live_swarm_config,
        },
        profile,
    )
}

/// Atomically commits verified live binaries, optional assets, and optional paired
/// `live_swarm.toml` into `.lkg/` (rotating the previous distinct `.lkg/` to `.lkg.prev/`).
pub fn commit_verified_lkg_with_profile(
    bin_dir: &Path,
    spec: &LkgCommitSpec<'_>,
    profile: &LkgProfile<'_>,
) -> Result<LkgManifest, String> {
    snapshot_binaries_into_lkg(bin_dir, true, spec, profile)?
        .ok_or_else(|| format!("no live binaries found in {} to commit as LKG", bin_dir.display()))
}

struct ConfigRestorePlan {
    src: PathBuf,
    current_mode: u32,
    restored: RestoredConfig,
}

fn plan_config_restore(
    lkg_dir: &Path,
    bin_dir: &Path,
    manifest: &LkgManifest,
    config_path: Option<&Path>,
    live_serving_cl_hint: Option<u64>,
    profile: &LkgProfile<'_>,
) -> Result<Option<ConfigRestorePlan>, String> {
    let Some(cfg_entry) = manifest.live_swarm_config.as_ref() else {
        return Ok(None);
    };
    let Some(cfg_path) = config_path else {
        return Ok(None);
    };
    let Some(resolved_target) = resolve_existing_config_target(cfg_path)? else {
        return Ok(None);
    };
    let (cur_sha, cur_size) = sha256_file(&resolved_target)?;
    if cur_sha == cfg_entry.sha256 && cur_size == cfg_entry.size_bytes {
        return Ok(None);
    }
    let restored_serving_cl = manifest.serving_build_cl_for(profile.critical_serving_binaries);
    let live_serving_cl = live_serving_cl_hint.or_else(|| {
        let check_name = profile.config_check_binary?;
        let probe = profile.probe_build_cl?;
        let live_bin = bin_dir.join(check_name);
        live_bin.is_file().then(|| probe(&live_bin).ok().flatten()).flatten()
    });
    let reason = if matches!((restored_serving_cl, live_serving_cl), (Some(r), Some(l)) if r < l) {
        Some(ConfigRestoreReason::OlderServingBuildCl)
    } else if let Some(check_name) = profile.config_check_binary {
        let lkg_bin = lkg_dir.join(check_name);
        (lkg_bin.is_file() && !probe_binary_config_valid(&lkg_bin, &resolved_target))
            .then_some(ConfigRestoreReason::ConfigCheckFailed)
    } else {
        None
    };
    let Some(reason) = reason else {
        return Ok(None);
    };
    let cfg_name = cfg_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(LKG_LIVE_SWARM_CONFIG_FILENAME);
    let failed_backup = cfg_path.with_file_name(format!("{cfg_name}.failed"));
    let current_mode = file_mode(&resolved_target, DEFAULT_CONFIG_MODE);
    Ok(Some(ConfigRestorePlan {
        src: lkg_dir.join(LKG_LIVE_SWARM_CONFIG_FILENAME),
        current_mode,
        restored: RestoredConfig {
            path: cfg_path.to_path_buf(),
            resolved_target,
            failed_backup,
            reason,
            mode: cfg_entry.mode,
        },
    }))
}

fn apply_config_restore(plan: &ConfigRestorePlan) -> Result<(), String> {
    copy_atomic_file_with_mode(
        &plan.restored.resolved_target,
        &plan.restored.failed_backup,
        "cfgfail",
        plan.current_mode,
    )?;
    copy_atomic_file_with_mode(
        &plan.src,
        &plan.restored.resolved_target,
        "lkgcfgrb",
        plan.restored.mode,
    )?;
    Ok(())
}

fn revert_config_restore(plan: &ConfigRestorePlan) {
    let _ = copy_atomic_file_with_mode(
        &plan.restored.failed_backup,
        &plan.restored.resolved_target,
        "cfgrevert",
        plan.current_mode,
    );
}

fn restore_from_lkg_dir(
    lkg_dir: &Path,
    bin_dir: &Path,
    source_kind: &'static str,
    opts: &LkgRestoreOptions<'_>,
    live_serving_cl_hint: Option<u64>,
    profile: &LkgProfile<'_>,
) -> Result<Option<LkgRestoreOutcome>, String> {
    let Some(manifest) = load_and_verify_lkg_manifest_at(lkg_dir)? else {
        return Ok(None);
    };
    let names: Vec<String> = if opts.requested.is_empty() {
        manifest.binaries.keys().cloned().collect()
    } else {
        for name in opts.requested {
            validate_binary_name(name)?;
            if !manifest.binaries.contains_key(name) {
                return Err(format!(
                    "binary `{name}` not found in LKG manifest {}",
                    lkg_dir.join(LKG_MANIFEST_FILENAME).display()
                ));
            }
        }
        opts.requested.to_vec()
    };

    let rolls_back_serving =
        names.iter().any(|n| profile.critical_serving_binaries.contains(&n.as_str()));
    let config_plan = if rolls_back_serving {
        plan_config_restore(
            lkg_dir,
            bin_dir,
            &manifest,
            opts.live_swarm_config,
            live_serving_cl_hint,
            profile,
        )?
    } else {
        None
    };

    let mut restored = Vec::with_capacity(names.len());
    for name in &names {
        let backup = lkg_dir.join(name);
        let target = bin_dir.join(name);
        if opts.skip_matching_binaries {
            if let Some(entry) = manifest.binaries.get(name) {
                if sha256_file(&target)
                    .is_ok_and(|(sha, size)| sha == entry.sha256 && size == entry.size_bytes)
                {
                    continue;
                }
            }
        }
        let failed_backup = target.exists().then(|| bin_dir.join(format!("{name}.failed")));
        restored.push(RestoredBinary {
            name: name.clone(),
            prev_backup: backup,
            target,
            failed_backup,
        });
    }

    let assets_already_match = opts.skip_matching_binaries
        && opts.assets_dir.is_some_and(|adir| {
            manifest.assets.iter().all(|(rel, entry)| {
                sha256_file(&adir.join(rel))
                    .is_ok_and(|(sha, size)| sha == entry.sha256 && size == entry.size_bytes)
            })
        });
    let mut restored_assets = Vec::new();
    if !assets_already_match {
        if let Some(adir) = opts.assets_dir {
            for rel in manifest.assets.keys() {
                restored_assets.push(adir.join(rel));
            }
        }
    }

    let restored_config = config_plan.as_ref().map(|p| p.restored.clone());
    if opts.dry_run {
        return Ok(Some(LkgRestoreOutcome {
            source_kind,
            restored,
            manifest,
            restored_assets,
            restored_config,
        }));
    }

    if let Some(ref plan) = config_plan {
        apply_config_restore(plan)?;
    }

    let mut serving_restored = false;
    for item in &restored {
        if let Some(failed) = &item.failed_backup {
            let _ = copy_atomic_file_with_mode(&item.target, failed, "failtmp", 0o755);
        }
        if let Err(err) = copy_atomic_file_with_mode(&item.prev_backup, &item.target, "lkgrb", 0o755)
        {
            if !serving_restored {
                if let Some(ref plan) = config_plan {
                    revert_config_restore(plan);
                }
            }
            return Err(err);
        }
        if profile.critical_serving_binaries.contains(&item.name.as_str()) {
            serving_restored = true;
        }
    }

    if !assets_already_match {
        if let Some(adir) = opts.assets_dir {
            if !manifest.assets.is_empty() {
                fs::create_dir_all(adir)
                    .map_err(|e| format!("failed creating asset dir {}: {e}", adir.display()))?;
                let keep: BTreeSet<String> = manifest.assets.keys().cloned().collect();
                for (rel, entry) in &manifest.assets {
                    let src = lkg_dir.join(LKG_ASSETS_SUBDIR).join(rel);
                    let dst = adir.join(rel);
                    copy_atomic_file_with_mode(&src, &dst, "lkgassetrb", entry.mode)?;
                }
                if let Ok(existing) = collect_relative_files(adir) {
                    for (rel, existing_path) in existing {
                        if !keep.contains(&rel) {
                            let _ = fs::remove_file(existing_path);
                        }
                    }
                }
            }
        }
    }

    Ok(Some(LkgRestoreOutcome {
        source_kind,
        restored,
        manifest,
        restored_assets,
        restored_config,
    }))
}

/// Restores binaries (plus optional assets and paired `live_swarm.toml`) from verified `.lkg`
/// without deleting `.lkg/` or stepping back to `.lkg.prev/`.
pub fn restore_from_lkg_with_profile(
    bin_dir: &Path,
    opts: &LkgRestoreOptions<'_>,
    profile: &LkgProfile<'_>,
) -> Result<Option<LkgRestoreOutcome>, String> {
    restore_from_lkg_dir(&lkg_dir_for(bin_dir), bin_dir, "lkg", opts, None, profile)
}

/// Restores binaries for explicit operator rollback: when live binaries already match verified
/// `.lkg` and a verified `.lkg.prev/` exists, restores `.lkg.prev/` and promotes `.lkg.prev/` ->
/// `.lkg/` so subsequent rollbacks remain idempotent on the restored build.
pub fn restore_manual_rollback_from_lkg_with_profile(
    bin_dir: &Path,
    opts: &LkgRestoreOptions<'_>,
    profile: &LkgProfile<'_>,
) -> Result<Option<LkgRestoreOutcome>, String> {
    let lkg_dir = lkg_dir_for(bin_dir);
    let prev_dir = lkg_prev_dir_for(bin_dir);
    if let Some(current_manifest) = load_and_verify_lkg_manifest_at(&lkg_dir)? {
        if live_matches_lkg_manifest(bin_dir, opts.requested, opts.assets_dir, &current_manifest)
            && prev_dir.join(LKG_MANIFEST_FILENAME).exists()
        {
            let live_serving_cl_hint =
                current_manifest.serving_build_cl_for(profile.critical_serving_binaries);
            if let Some(outcome) = restore_from_lkg_dir(
                &prev_dir,
                bin_dir,
                "lkg.prev",
                opts,
                live_serving_cl_hint,
                profile,
            )? {
                if !opts.dry_run && opts.requested.is_empty() {
                    let old_dir = bin_dir.join(format!(".lkg.old.{}", next_temp_suffix()));
                    if old_dir.exists() {
                        let _ = fs::remove_dir_all(&old_dir);
                    }
                    if lkg_dir.exists() {
                        fs::rename(&lkg_dir, &old_dir)
                            .map_err(|e| format!("failed rotating .lkg during rollback: {e}"))?;
                    }
                    if let Err(e) = fs::rename(&prev_dir, &lkg_dir) {
                        if old_dir.exists() {
                            let _ = fs::rename(&old_dir, &lkg_dir);
                        }
                        return Err(format!("failed promoting .lkg.prev -> .lkg: {e}"));
                    }
                    if old_dir.exists() {
                        let _ = fs::remove_dir_all(&old_dir);
                    }
                }
                return Ok(Some(outcome));
            }
        }
    }
    restore_from_lkg_dir(&lkg_dir, bin_dir, "lkg", opts, None, profile)
}

/// Validates candidate binaries (and optional assets), preserves pre-swap `.lkg`, atomically swaps
/// binaries with `.prev` backups, runs `health_probe`, commits verified `.lkg` on success, and
/// automatically restores `.lkg` when `health_probe` fails.
pub fn promote_binaries_with_lkg<F>(
    spec: &LkgPromoteSpec<'_>,
    profile: &LkgProfile<'_>,
    health_probe: F,
) -> Result<LkgPromoteOutcome, String>
where
    F: FnOnce(&Path) -> Result<(), String>,
{
    let names: Vec<String> = if spec.binaries.is_empty() {
        profile
            .managed_binaries
            .iter()
            .filter(|n| spec.source_dir.join(n).is_file())
            .map(|n| (*n).to_string())
            .collect()
    } else {
        spec.binaries.to_vec()
    };
    if names.is_empty() {
        return Err(format!(
            "no candidate binaries found in {}",
            spec.source_dir.display()
        ));
    }
    validate_candidate_binaries_with_profile(spec.source_dir, &names, spec.skip_smoke, profile)?;
    if let (Some(asrc), None) = (spec.assets_src, spec.assets_dst) {
        return Err(format!(
            "assets_src {} requires assets_dst",
            asrc.display()
        ));
    }
    if spec.dry_run {
        let swapped_assets = match (spec.assets_src, spec.assets_dst) {
            (Some(asrc), Some(adst)) => swap_assets_dir(asrc, adst, true)?,
            _ => Vec::new(),
        };
        return Ok(LkgPromoteOutcome {
            dry_run: true,
            promoted_binaries: names,
            swapped_assets,
            manifest: None,
        });
    }

    fs::create_dir_all(spec.bin_dir)
        .map_err(|e| format!("failed creating {}: {e}", spec.bin_dir.display()))?;
    let had_lkg = ensure_pre_swap_lkg_preserved_with_profile(
        spec.bin_dir,
        &names,
        spec.assets_dst,
        spec.live_swarm_config,
        profile,
    )?
    .is_some();

    let rollback = |reason: String| -> String {
        if !had_lkg {
            return format!("{reason} (no prior .lkg snapshot to restore)");
        }
        let opts = LkgRestoreOptions {
            requested: &[],
            assets_dir: spec.assets_dst,
            live_swarm_config: spec.live_swarm_config,
            dry_run: false,
            skip_matching_binaries: true,
        };
        match restore_from_lkg_with_profile(spec.bin_dir, &opts, profile) {
            Ok(_) => format!("{reason} (rolled back to .lkg)"),
            Err(rb_err) => format!("{reason} (rollback to .lkg also failed: {rb_err})"),
        }
    };

    for name in &names {
        let src = spec.source_dir.join(name);
        let dst = spec.bin_dir.join(name);
        if dst.is_file() {
            let prev = spec.bin_dir.join(format!("{name}.prev"));
            copy_atomic_file_with_mode(&dst, &prev, "prev", 0o755).map_err(rollback)?;
        }
        copy_atomic_file_with_mode(&src, &dst, "promote", 0o755).map_err(rollback)?;
    }
    let swapped_assets = match (spec.assets_src, spec.assets_dst) {
        (Some(asrc), Some(adst)) => swap_assets_dir(asrc, adst, false).map_err(rollback)?,
        _ => Vec::new(),
    };
    if let Err(err) = health_probe(spec.bin_dir) {
        return Err(rollback(format!("post-swap health probe failed: {err}")));
    }

    let empty_cls = BTreeMap::new();
    let manifest = commit_verified_lkg_with_profile(
        spec.bin_dir,
        &LkgCommitSpec {
            binaries: &names,
            build_cls: &empty_cls,
            build_cl: spec.build_cl,
            boot_id: spec.boot_id.clone(),
            ui_version: spec.ui_version.clone(),
            demo_canary_boot_id: None,
            assets_dir: spec.assets_dst,
            live_swarm_config: spec.live_swarm_config,
        },
        profile,
    )?;
    Ok(LkgPromoteOutcome {
        dry_run: false,
        promoted_binaries: names,
        swapped_assets,
        manifest: Some(manifest),
    })
}

/// Structured sidecar written atomically to `<bin_dir>/.last_rollback.json` when post-restart
/// readiness fails and LKG rollback restores the prior binary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastRollbackRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_rev: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restored_rev: Option<u64>,
    pub reason: String,
    pub at_epoch_secs: u64,
}

/// Reusable read-only CLI flags for probing the live serving revision and rollback status.
#[derive(Debug, Clone, Args)]
pub struct ServingRevArgs {
    /// Loopback HTTP port serving `/readyz` on 127.0.0.1.
    #[arg(long)]
    pub port: u16,

    /// Directory containing the serving binary and `.last_rollback.json` sidecar.
    #[arg(long)]
    pub bin_dir: Option<PathBuf>,

    /// Optional file containing a bearer token for `/readyz`.
    #[arg(long)]
    pub auth_token_file: Option<PathBuf>,
}

/// Outcome of verifying `/proc/<pid>/exe` against the on-disk serving binary path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunningExeMatch {
    Matches,
    Mismatched,
    Unknown,
}

pub fn last_rollback_path(bin_dir: &Path) -> PathBuf {
    bin_dir.join(LAST_ROLLBACK_FILENAME)
}

fn current_epoch_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn redact_bearer_tokens(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while !rest.is_empty() {
        let lower = rest.to_ascii_lowercase();
        let Some(pos) = lower.find("bearer ") else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..pos]);
        out.push_str("Bearer [REDACTED]");
        let after_prefix = &rest[pos + "bearer ".len()..];
        let tok_len = after_prefix
            .find(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '"' | '\'' | ')' | ']'))
            .unwrap_or(after_prefix.len());
        rest = &after_prefix[tok_len..];
    }
    out
}

/// Redacts embedded URI passwords and bearer tokens, normalizes whitespace, and bounds length on
/// UTF-8 character boundaries before persisting or emitting a rollback reason.
pub fn sanitize_rollback_reason(raw: &str) -> String {
    let redacted = redact_bearer_tokens(&redact_uri_passwords_in_text(raw));
    let mut clean = String::with_capacity(redacted.len().min(MAX_ROLLBACK_REASON_BYTES));
    let mut prev_ws = true;
    for ch in redacted.chars() {
        let mapped = if ch.is_control() || ch.is_whitespace() { ' ' } else { ch };
        if mapped == ' ' {
            if prev_ws {
                continue;
            }
            prev_ws = true;
        } else {
            prev_ws = false;
        }
        if clean.len() + mapped.len_utf8() > MAX_ROLLBACK_REASON_BYTES {
            break;
        }
        clean.push(mapped);
    }
    clean.trim().to_string()
}

/// Atomically persists `<bin_dir>/.last_rollback.json` using [`write_atomic_bytes`].
pub fn write_last_rollback(
    bin_dir: &Path,
    failed_rev: Option<u64>,
    restored_rev: Option<u64>,
    reason: &str,
) -> Result<LastRollbackRecord, String> {
    let record = LastRollbackRecord {
        failed_rev: failed_rev.filter(|&r| r > 0),
        restored_rev: restored_rev.filter(|&r| r > 0),
        reason: sanitize_rollback_reason(reason),
        at_epoch_secs: current_epoch_secs(),
    };
    let bytes = serde_json::to_vec_pretty(&record)
        .map_err(|e| format!("failed encoding {LAST_ROLLBACK_FILENAME}: {e}"))?;
    write_atomic_bytes(&last_rollback_path(bin_dir), &bytes, "last_rollback")?;
    Ok(record)
}

/// Loads `<bin_dir>/.last_rollback.json`, returning `None` when missing or malformed.
pub fn load_last_rollback(bin_dir: &Path) -> Option<LastRollbackRecord> {
    let raw = fs::read(last_rollback_path(bin_dir)).ok()?;
    serde_json::from_slice::<LastRollbackRecord>(&raw).ok()
}

/// Best-effort removal of `<bin_dir>/.last_rollback.json`.
pub fn clear_last_rollback(bin_dir: &Path) {
    let _ = fs::remove_file(last_rollback_path(bin_dir));
}

/// Reconciles `<bin_dir>/.last_rollback.json` after a verified readiness boot at `current_rev`.
///
/// Keeps the marker when the recovered boot matches `restored_rev` (or when either side is
/// unstamped) so `PromoteTrain` can observe `rolled_back: true`, and clears it as soon as a
/// different stamped revision verifies ready. Returns `true` when a stale marker was cleared.
pub fn reconcile_last_rollback_on_ready(bin_dir: &Path, current_rev: Option<u64>) -> bool {
    let Some(record) = load_last_rollback(bin_dir) else {
        return false;
    };
    let cur = current_rev.filter(|&r| r > 0);
    let restored = record.restored_rev.filter(|&r| r > 0);
    if matches!((cur, restored), (Some(c), Some(r)) if c != r) {
        clear_last_rollback(bin_dir);
        return true;
    }
    false
}

/// Extracts a leading numeric PID from a `<pid>-<epoch_ms>-<seq>` `boot_id`.
pub fn parse_boot_id_pid(boot_id: &str) -> Option<u32> {
    let (head, _) = boot_id.trim().split_once('-')?;
    if head.is_empty() || !head.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    head.parse::<u32>().ok().filter(|&pid| pid > 0)
}

/// Checks whether `<proc_root>/<pid>/exe` resolves to the exact same on-disk file (device + inode
/// on Unix) as `expected_bin` and is not marked `" (deleted)"`.
pub fn verify_running_pid_exe_with_proc_root(
    proc_root: &Path,
    pid: u32,
    expected_bin: &Path,
) -> RunningExeMatch {
    let exe_link = proc_root.join(pid.to_string()).join("exe");
    let Ok(target) = fs::read_link(&exe_link) else {
        return RunningExeMatch::Unknown;
    };
    if target.to_string_lossy().ends_with(" (deleted)") {
        return RunningExeMatch::Mismatched;
    }
    let Ok(bin_meta) = fs::metadata(expected_bin) else {
        return RunningExeMatch::Unknown;
    };
    let Ok(exe_meta) = fs::metadata(&exe_link) else {
        return RunningExeMatch::Mismatched;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if exe_meta.dev() == bin_meta.dev() && exe_meta.ino() == bin_meta.ino() {
            RunningExeMatch::Matches
        } else {
            RunningExeMatch::Mismatched
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (exe_meta, bin_meta);
        let canon_target = fs::canonicalize(&target).unwrap_or(target);
        let canon_bin =
            fs::canonicalize(expected_bin).unwrap_or_else(|_| expected_bin.to_path_buf());
        if canon_target == canon_bin {
            RunningExeMatch::Matches
        } else {
            RunningExeMatch::Mismatched
        }
    }
}

async fn probe_readyz_once(
    base_url: &str,
    auth_token: Option<&str>,
    timeout: Duration,
) -> (bool, Option<String>) {
    let Ok(client) = loopback_http_client(timeout) else {
        return (false, None);
    };
    let url = format!("{}/readyz", base_url.trim_end_matches('/'));
    let Ok(resp) = apply_optional_bearer(client.get(&url), auth_token).send().await else {
        return (false, None);
    };
    let status = resp.status().as_u16();
    let payload = resp.json::<HealthProbePayload>().await.ok();
    let boot_id = payload
        .as_ref()
        .and_then(|p| p.boot_id.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let ready =
        status == 200 && payload.as_ref().is_some_and(|p| p.ok && p.store_ok != Some(false));
    (ready, boot_id)
}

/// Probes `<base_url>/readyz`, verifies `<proc_root>/<pid>/exe` against `<bin_dir>/<bin>` when
/// `boot_id` embeds a PID, probes the binary's build revision, and attaches `.last_rollback.json`
/// status without leaking credentials or failing on unreachable/warming endpoints.
pub async fn probe_serving_rev_with_proc_root(
    base_url: &str,
    bin_dir: &Path,
    auth_token: Option<&str>,
    profile: LkgProfile<'_>,
    proc_root: &Path,
    timeout: Duration,
) -> ServingRevProbe {
    let (ready, boot_id) = probe_readyz_once(base_url, auth_token, timeout).await;
    let primary_name = profile
        .critical_serving_binaries
        .first()
        .copied()
        .or_else(|| profile.managed_binaries.first().copied());
    let bin_path = primary_name.map(|name| bin_dir.join(name));
    let exe_match = match (boot_id.as_deref().and_then(parse_boot_id_pid), bin_path.as_deref()) {
        (Some(pid), Some(bp)) => verify_running_pid_exe_with_proc_root(proc_root, pid, bp),
        _ => RunningExeMatch::Unknown,
    };
    let probe_on_disk_rev = || -> Option<u64> {
        let bp = bin_path.as_deref()?;
        if !bp.is_file() {
            return None;
        }
        let probe_fn = profile.probe_build_cl.unwrap_or(probe_binary_build_rev_num);
        probe_fn(bp).ok().flatten().filter(|&r| r > 0)
    };
    let serving_rev = if ready && exe_match != RunningExeMatch::Mismatched {
        probe_on_disk_rev()
    } else {
        None
    };
    let (rolled_back, rollback_reason) = match load_last_rollback(bin_dir) {
        Some(rec) => {
            let matches = if ready {
                exe_match != RunningExeMatch::Mismatched
                    && rec.restored_rev.is_none_or(|r| serving_rev == Some(r))
            } else {
                let disk_rev = probe_on_disk_rev();
                rec.restored_rev.is_none_or(|r| disk_rev == Some(r))
            };
            if matches {
                let reason = sanitize_rollback_reason(&rec.reason);
                (true, (!reason.is_empty()).then_some(reason))
            } else {
                (false, None)
            }
        }
        None => (false, None),
    };
    ServingRevProbe { ready, serving_rev, boot_id, rolled_back, rollback_reason }
}

/// Probes `http://127.0.0.1:<port>/readyz`, verifies `/proc/<pid>/exe` against `<bin_dir>/<bin>`
/// when `boot_id` embeds a PID, probes the binary's build revision, and attaches `.last_rollback.json`
/// status without leaking credentials or failing on unreachable/warming endpoints.
pub async fn probe_serving_rev_with_profile(
    port: u16,
    bin_dir: &Path,
    auth_token: Option<&str>,
    profile: LkgProfile<'_>,
) -> ServingRevProbe {
    probe_serving_rev_with_proc_root(
        &format!("http://127.0.0.1:{port}"),
        bin_dir,
        auth_token,
        profile,
        Path::new("/proc"),
        SERVING_REV_HTTP_TIMEOUT,
    )
    .await
}

/// Formats a [`ServingRevProbe`] as a single-line JSON object always emitting all 5 wire keys
/// (`ready`, `serving_rev`, `boot_id`, `rolled_back`, `rollback_reason`) with `null` for absent
/// optional fields.
pub fn format_serving_rev_json(probe: &ServingRevProbe) -> String {
    json!({
        "ready": probe.ready,
        "serving_rev": probe.effective_serving_rev(),
        "boot_id": probe.normalized_boot_id(),
        "rolled_back": probe.rolled_back,
        "rollback_reason": probe.rollback_reason.as_deref(),
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_on_etxtbsy_succeeds_after_transient_busy() {
        let mut attempts = 0usize;
        let out = retry_on_etxtbsy(|| {
            attempts += 1;
            if attempts < 3 {
                Err(std::io::Error::new(ErrorKind::ExecutableFileBusy, "busy"))
            } else {
                Ok("spawned")
            }
        });
        assert_eq!(out.expect("should succeed after transient busy"), "spawned");
        assert_eq!(attempts, 3);
    }

    #[test]
    fn retry_on_etxtbsy_stops_at_bounded_cap_and_preserves_error() {
        let mut attempts = 0usize;
        let err = retry_on_etxtbsy::<(), _>(|| {
            attempts += 1;
            Err(std::io::Error::new(ErrorKind::ExecutableFileBusy, "persistent busy"))
        })
        .expect_err("persistent ETXTBSY must fail closed");
        // 1 initial attempt + 5 exponential backoff retries (10, 20, 40, 80, 160 ms).
        assert_eq!(attempts, 6);
        assert_eq!(err.kind(), ErrorKind::ExecutableFileBusy);
        assert_eq!(err.to_string(), "persistent busy");
    }

    #[test]
    fn retry_on_etxtbsy_never_retries_non_busy_errors() {
        for kind in [ErrorKind::NotFound, ErrorKind::PermissionDenied, ErrorKind::Other] {
            let mut attempts = 0usize;
            let err = retry_on_etxtbsy::<(), _>(|| {
                attempts += 1;
                Err(std::io::Error::new(kind, "non-busy failure"))
            })
            .expect_err("non-ETXTBSY must fail immediately");
            assert_eq!(attempts, 1, "expected zero retries for {kind:?}");
            assert_eq!(err.kind(), kind);
        }
    }

    #[cfg(unix)]
    fn write_executable_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;

        let path = dir.join(name);
        {
            let mut file = File::create(&path).expect("create script");
            file.write_all(body.as_bytes()).expect("write script");
            file.sync_all().expect("sync script");
        }
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod 0755");
        path
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn help_smoke_retries_transient_etxtbsy_and_succeeds() {
        let dir = tempfile::tempdir().expect("tempdir");
        let bin = write_executable_script(dir.path(), "imp", "#!/bin/sh\nexit 0\n");
        let held_fd = OpenOptions::new().write(true).open(&bin).expect("open writable fd");
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(40));
            drop(held_fd);
        });

        let res = validate_candidate_binaries(dir.path(), &["imp".to_string()], false);
        releaser.join().expect("join releaser");
        assert!(res.is_ok(), "expected transient ETXTBSY retry to succeed, got: {res:?}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn help_smoke_captures_stderr_when_candidate_fails_after_transient_etxtbsy() {
        let dir = tempfile::tempdir().expect("tempdir");
        let bin = write_executable_script(
            dir.path(),
            "imp",
            "#!/bin/sh\necho 'bad-candidate-stderr' >&2\nexit 2\n",
        );
        let held_fd = OpenOptions::new().write(true).open(&bin).expect("open writable fd");
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(40));
            drop(held_fd);
        });

        let err = validate_candidate_binaries(dir.path(), &["imp".to_string()], false)
            .expect_err("non-zero --help exit must fail after transient ETXTBSY clears");
        releaser.join().expect("join releaser");
        assert!(
            err.contains("candidate smoke `imp --help` failed with")
                && err.contains("bad-candidate-stderr"),
            "expected stderr preserved on retry, got: {err}"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn help_smoke_and_probes_fail_closed_on_persistent_etxtbsy() {
        let dir = tempfile::tempdir().expect("tempdir");
        let bin = write_executable_script(dir.path(), "imp", "#!/bin/sh\nexit 0\n");
        let _held_fd = OpenOptions::new().write(true).open(&bin).expect("open writable fd");

        let smoke_err = validate_candidate_binaries(dir.path(), &["imp".to_string()], false)
            .expect_err("persistent ETXTBSY must fail closed");
        let expected_prefix = format!("candidate smoke spawn failed for `imp` ({}):", bin.display());
        assert!(
            smoke_err.starts_with(&expected_prefix),
            "unexpected smoke error format: {smoke_err}"
        );

        let build_info_err = probe_binary_build_rev_num(&bin)
            .expect_err("persistent ETXTBSY in --build-info probe must fail closed");
        assert!(
            build_info_err.starts_with(&format!("failed to probe --build-info on {}:", bin.display())),
            "unexpected --build-info error format: {build_info_err}"
        );

        let cfg = dir.path().join("swarm.toml");
        fs::write(&cfg, "").expect("write dummy config");
        assert!(
            !probe_binary_config_valid(&bin, &cfg),
            "persistent ETXTBSY in check-config probe must return false"
        );
    }

    #[test]
    fn help_smoke_and_check_config_fail_immediately_on_missing_binary() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("missing-imp");
        let err = run_isolated_help_smoke("imp", &missing, dir.path())
            .expect_err("missing binary must fail immediately");
        let expected_prefix =
            format!("candidate smoke spawn failed for `imp` ({}):", missing.display());
        assert!(err.starts_with(&expected_prefix), "unexpected missing-bin error: {err}");

        let cfg = dir.path().join("swarm.toml");
        fs::write(&cfg, "").expect("write dummy config");
        assert!(!probe_binary_config_valid(&missing, &cfg));
    }

    #[cfg(unix)]
    #[test]
    fn candidate_probes_scrub_db_env_and_preserve_isolated_home_across_etxtbsy_retry() {
        use crate::executor::tests::{
            assert_no_scrubbed_env, assert_parent_env_unchanged, env_probe_snippet, read_env_dump,
            reexec_with_env_fixtures, PRESERVED_ENV_FIXTURES,
        };

        const GUARD: &str = "IMP_TEST_LKG_SCRUB_CHILD";
        const MARKER: &str = "LKG_SCRUB_CHILD_OK";
        if std::env::var_os(GUARD).is_none() {
            reexec_with_env_fixtures(
                "lkg::tests::candidate_probes_scrub_db_env_and_preserve_isolated_home_across_etxtbsy_retry",
                GUARD,
                MARKER,
            );
            return;
        }

        let dir = tempfile::tempdir().expect("tempdir");
        let dump_path = dir.path().join("probe.env");
        let script = format!(
            "#!/bin/sh\n{}if [ \"$1\" = \"--build-info\" ]; then printf '{{\"build_rev\":\"42\"}}\\n'; fi\nexit 0\n",
            env_probe_snippet(&dump_path)
        );
        let bin = write_executable_script(dir.path(), "imp", &script);

        let hold_briefly = |path: &Path| {
            #[cfg(target_os = "linux")]
            {
                let held_fd = OpenOptions::new().write(true).open(path).expect("open writable fd");
                Some(std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(40));
                    drop(held_fd);
                }))
            }
            #[cfg(not(target_os = "linux"))]
            {
                let _ = path;
                None::<std::thread::JoinHandle<()>>
            }
        };

        let parent_home = std::env::var("HOME").expect("HOME set");
        let parent_xdg_state = std::env::var("XDG_STATE_HOME").expect("XDG_STATE_HOME set");
        let parent_xdg_config = std::env::var("XDG_CONFIG_HOME").expect("XDG_CONFIG_HOME set");
        let parent_path = std::env::var("PATH").expect("PATH set");
        let assert_common = |label: &str, dump: &BTreeMap<String, String>| {
            assert_no_scrubbed_env(label, dump, &[]);
            assert_eq!(dump.get("PATH").map(String::as_str), Some(parent_path.as_str()), "{label}");
            for (k, expected) in PRESERVED_ENV_FIXTURES {
                assert_eq!(
                    dump.get(*k).map(String::as_str),
                    Some(*expected),
                    "{label} altered {k}"
                );
            }
        };

        // 1. `--build-info` probe after transient ETXTBSY.
        let releaser = hold_briefly(&bin);
        let rev = probe_binary_build_rev_num(&bin).expect("probe_binary_build_rev_num");
        if let Some(h) = releaser {
            h.join().expect("join releaser");
        }
        assert_eq!(rev, Some(42));
        let dump = read_env_dump(&dump_path);
        assert_common("probe_binary_build_rev_num", &dump);
        assert_eq!(dump.get("HOME").map(String::as_str), Some(parent_home.as_str()));

        // 2. Isolated `--help` smoke after transient ETXTBSY.
        fs::remove_file(&dump_path).expect("reset dump");
        let releaser = hold_briefly(&bin);
        validate_candidate_binaries(dir.path(), &["imp".to_string()], false)
            .expect("validate_candidate_binaries");
        if let Some(h) = releaser {
            h.join().expect("join releaser");
        }
        let dump = read_env_dump(&dump_path);
        assert_common("run_isolated_help_smoke", &dump);
        let smoke_home = dump.get("HOME").expect("isolated HOME");
        assert_ne!(smoke_home, &parent_home);
        assert_eq!(
            dump.get("XDG_CONFIG_HOME").map(PathBuf::from),
            Some(Path::new(smoke_home).join(".config"))
        );
        assert_eq!(
            dump.get("XDG_STATE_HOME").map(PathBuf::from),
            Some(Path::new(smoke_home).join(".local/state"))
        );

        // 3. Isolated `swarm check-config` probe after transient ETXTBSY.
        fs::remove_file(&dump_path).expect("reset dump");
        let cfg = dir.path().join("swarm.toml");
        fs::write(&cfg, "").expect("write dummy config");
        let releaser = hold_briefly(&bin);
        let valid = probe_binary_config_valid(&bin, &cfg);
        if let Some(h) = releaser {
            h.join().expect("join releaser");
        }
        assert!(valid, "probe_binary_config_valid must succeed");
        let dump = read_env_dump(&dump_path);
        assert_common("probe_binary_config_valid", &dump);
        let cfg_home = dump.get("HOME").expect("isolated HOME");
        assert_ne!(cfg_home, &parent_home);
        assert_ne!(dump.get("XDG_CONFIG_HOME").map(String::as_str), Some(parent_xdg_config.as_str()));
        assert_ne!(dump.get("XDG_STATE_HOME").map(String::as_str), Some(parent_xdg_state.as_str()));
        assert_eq!(dump.get("XDG_CONFIG_HOME"), Some(cfg_home));
        assert_eq!(dump.get("XDG_STATE_HOME"), Some(cfg_home));

        assert_parent_env_unchanged();
        println!("{MARKER}");
    }

    #[test]
    fn last_rollback_lifecycle_survives_lkg_recovery_and_clears_on_new_rev_or_promote() {
        let dir = tempfile::tempdir().expect("tempdir");
        let bin_dir = dir.path();

        assert!(load_last_rollback(bin_dir).is_none());
        let raw_reason =
            "readyz timed out Authorization: Bearer super-secret-tok https://u:pw123@127.0.0.1/x\nline2";
        let rec = write_last_rollback(bin_dir, Some(200), Some(100), raw_reason)
            .expect("write_last_rollback");
        assert_eq!(rec.failed_rev, Some(200));
        assert_eq!(rec.restored_rev, Some(100));
        assert!(rec.at_epoch_secs > 0);
        assert!(!rec.reason.contains("super-secret-tok"), "must redact bearer token: {}", rec.reason);
        assert!(!rec.reason.contains("pw123"), "must redact URI password: {}", rec.reason);
        assert!(rec.reason.contains("Bearer [REDACTED]"), "{}", rec.reason);

        // No leftover atomic temp files in bin_dir.
        let names: Vec<String> = fs::read_dir(bin_dir)
            .expect("readdir")
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .collect();
        assert_eq!(names, vec![LAST_ROLLBACK_FILENAME.to_string()]);

        // LKG recovery boot onto restored_rev=100 (or unstamped None) MUST keep marker.
        assert!(!reconcile_last_rollback_on_ready(bin_dir, Some(100)));
        assert_eq!(load_last_rollback(bin_dir), Some(rec.clone()));
        assert!(!reconcile_last_rollback_on_ready(bin_dir, None));
        assert_eq!(load_last_rollback(bin_dir), Some(rec));

        // Verified boot onto a different stamped rev clears stale marker.
        assert!(reconcile_last_rollback_on_ready(bin_dir, Some(201)));
        assert!(load_last_rollback(bin_dir).is_none());

        // Explicit clear on next promote also removes marker cleanly.
        write_last_rollback(bin_dir, Some(202), Some(201), "failed").expect("write");
        assert!(load_last_rollback(bin_dir).is_some());
        clear_last_rollback(bin_dir);
        assert!(load_last_rollback(bin_dir).is_none());
    }

    #[test]
    fn parse_boot_id_pid_and_proc_exe_verification_detect_swapped_and_deleted_binaries() {
        assert_eq!(parse_boot_id_pid("4217-1700000000000-1"), Some(4217));
        assert_eq!(parse_boot_id_pid("  99-abc"), Some(99));
        assert_eq!(parse_boot_id_pid("0-1700000000000-1"), None);
        assert_eq!(parse_boot_id_pid("boot-1"), None);
        assert_eq!(parse_boot_id_pid("12345"), None);
        assert_eq!(parse_boot_id_pid(""), None);

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;

            let dir = tempfile::tempdir().expect("tempdir");
            let bin_dir = dir.path().join("bin");
            let proc_root = dir.path().join("proc");
            fs::create_dir_all(&bin_dir).expect("mkdir bin");
            fs::create_dir_all(proc_root.join("101")).expect("mkdir proc/101");
            fs::create_dir_all(proc_root.join("102")).expect("mkdir proc/102");
            fs::create_dir_all(proc_root.join("103")).expect("mkdir proc/103");

            let live_bin = bin_dir.join("imp");
            let old_bin = bin_dir.join("imp.old");
            fs::write(&live_bin, b"new-bin").expect("write live_bin");
            fs::write(&old_bin, b"old-bin").expect("write old_bin");

            symlink(&live_bin, proc_root.join("101/exe")).expect("symlink 101");
            symlink(&old_bin, proc_root.join("102/exe")).expect("symlink 102");
            symlink(
                format!("{} (deleted)", live_bin.display()),
                proc_root.join("103/exe"),
            )
            .expect("symlink 103");

            assert_eq!(
                verify_running_pid_exe_with_proc_root(&proc_root, 101, &live_bin),
                RunningExeMatch::Matches
            );
            assert_eq!(
                verify_running_pid_exe_with_proc_root(&proc_root, 102, &live_bin),
                RunningExeMatch::Mismatched
            );
            assert_eq!(
                verify_running_pid_exe_with_proc_root(&proc_root, 103, &live_bin),
                RunningExeMatch::Mismatched
            );
            assert_eq!(
                verify_running_pid_exe_with_proc_root(&proc_root, 999, &live_bin),
                RunningExeMatch::Unknown
            );

            // Atomic rename replacement swaps inode: proc/101 still points to old inode if unlinked,
            // and pointing to a separate file with identical bytes still fails inode equality.
            let copy_bin = bin_dir.join("imp.copy");
            fs::write(&copy_bin, b"new-bin").expect("write copy_bin");
            assert_eq!(
                verify_running_pid_exe_with_proc_root(&proc_root, 101, &copy_bin),
                RunningExeMatch::Mismatched
            );
        }
    }

    #[test]
    fn format_serving_rev_json_always_emits_five_fields_and_treats_zero_as_null() {
        let unstamped = ServingRevProbe {
            ready: true,
            serving_rev: Some(0),
            boot_id: Some(" 77-1-1 ".to_string()),
            rolled_back: false,
            rollback_reason: None,
        };
        let raw = format_serving_rev_json(&unstamped);
        let parsed: Value = serde_json::from_str(&raw).expect("valid json");
        assert_eq!(parsed["ready"], json!(true));
        assert!(parsed["serving_rev"].is_null(), "0 must serialize as null: {raw}");
        assert_eq!(parsed["boot_id"], json!("77-1-1"));
        assert_eq!(parsed["rolled_back"], json!(false));
        assert!(parsed["rollback_reason"].is_null());

        let rt = crate::promote_train::parse_serving_rev_probe(&raw).expect("round-trip");
        assert_eq!(rt.effective_serving_rev(), None);
        assert_eq!(rt.normalized_boot_id(), Some("77-1-1"));
        assert!(!rt.rolled_back);
    }

    #[tokio::test]
    async fn probe_serving_rev_unreachable_returns_not_ready_and_surfaces_matching_rollback() {
        let dir = tempfile::tempdir().expect("tempdir");
        let bin_dir = dir.path();
        #[cfg(unix)]
        {
            write_executable_script(
                bin_dir,
                "imp",
                "#!/bin/sh\necho '{\"current_cl\": 150}'\n",
            );
        }
        // Port 1 on loopback fails fast with ECONNREFUSED; must never error or panic.
        let p1 = probe_serving_rev_with_proc_root(
            "http://127.0.0.1:1",
            bin_dir,
            Some("secret-token"),
            OSS_LKG_PROFILE,
            bin_dir,
            Duration::from_millis(200),
        )
        .await;
        assert!(!p1.ready);
        assert_eq!(p1.serving_rev, None);
        assert_eq!(p1.boot_id, None);
        assert!(!p1.rolled_back);
        assert_eq!(p1.rollback_reason, None);

        // Matching `.last_rollback.json` surfaces `rolled_back: true` even while restarting.
        write_last_rollback(bin_dir, Some(160), Some(150), "wait-ready timed out")
            .expect("write rollback");
        let p2 = probe_serving_rev_with_proc_root(
            "http://127.0.0.1:1",
            bin_dir,
            None,
            OSS_LKG_PROFILE,
            bin_dir,
            Duration::from_millis(200),
        )
        .await;
        assert!(!p2.ready);
        assert!(p2.rolled_back);
        assert_eq!(p2.rollback_reason.as_deref(), Some("wait-ready timed out"));
    }

    #[test]
    fn serving_rev_args_coexists_with_parent_global_ui_port() {
        use clap::{CommandFactory, Parser, Subcommand};

        #[derive(Debug, Parser)]
        struct ParentCli {
            #[arg(long = "ui-port", global = true)]
            ui_port: Option<u16>,
            #[command(subcommand)]
            command: ParentCommand,
        }

        #[derive(Debug, Subcommand)]
        enum ParentCommand {
            ServingRev(ServingRevArgs),
        }

        ParentCli::command().debug_assert();

        let basic = ParentCli::try_parse_from(["app", "serving-rev", "--port", "7700"])
            .expect("serving-rev --port parses under global --ui-port");
        assert_eq!(basic.ui_port, None);
        let ParentCommand::ServingRev(basic_args) = basic.command;
        assert_eq!(basic_args.port, 7700);
        assert_eq!(basic_args.bin_dir, None);
        assert_eq!(basic_args.auth_token_file, None);

        let full = ParentCli::try_parse_from([
            "app",
            "--ui-port",
            "7701",
            "serving-rev",
            "--port",
            "7700",
            "--bin-dir",
            "/tmp/b",
            "--auth-token-file",
            "/tmp/t",
        ])
        .expect("serving-rev with global --ui-port and all flags parses");
        assert_eq!(full.ui_port, Some(7701));
        let ParentCommand::ServingRev(full_args) = full.command;
        assert_eq!(full_args.port, 7700);
        assert_eq!(full_args.bin_dir, Some(PathBuf::from("/tmp/b")));
        assert_eq!(full_args.auth_token_file, Some(PathBuf::from("/tmp/t")));

        let err = ParentCli::try_parse_from(["app", "serving-rev", "--ui-port", "7700"])
            .expect_err("global --ui-port must not satisfy required --port");
        assert_eq!(err.kind(), clap::error::ErrorKind::MissingRequiredArgument);
    }
}
