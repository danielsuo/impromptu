//! Six-slot package runtime (`imp/src/pkg/`): manifest & sealed bundle verification,
//! deterministic `.d.ts` codegen, dependency resolution, `packages.lock.toml`, and
//! atomic single-directory install/upgrade/uninstall (`specs/packages.md` §§3–5).

pub mod archive;
pub mod codegen;
pub mod installer;
pub mod lockfile;
pub mod resolver;
pub mod scaffold;
pub mod verify;

use crate::runtime::default_config_path;
use impromptu_core::pkg::{PkgError, PkgErrorCode};
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub use codegen::{check_package_codegen_freshness, generate_dts_from_schema, generate_package_types};
pub use installer::{
    disable_target, disable_target_with_store, enable_target, install_package, list_packages,
    uninstall_package, InstallOpts, InstallReport, PackageListEntry, PackageListReport, ToggleOpts,
    ToggleReport, UninstallOpts, UninstallReport,
};
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm"))]
pub use installer::StorePolicyAndStoreSeeder;
pub use lockfile::{
    emit_mvp_plugins_json, read_lockfile, read_packages_config, write_lockfile_atomic,
    ConfigPackageEntry, LockedPackage, PackagesConfigSection, PackagesLockFile,
    LOCKFILE_SCHEMA_VERSION,
};
#[cfg(feature = "pkg-store")]
pub use lockfile::{
    read_deprecated_schemas, write_deprecated_schemas_atomic, DeprecatedNamespaceSchemas,
    DeprecatedSchemasDoc, DeprecatedSchemasFile,
};
pub use scaffold::{init_package, InitOpts, InitReport};
pub use verify::{
    validate_package_dir, validate_policy_overlay_json, verify_installed_package,
    verify_sealed_package_dir, ValidateOpts, ValidatedPackage,
};
#[cfg(feature = "pkg-services")]
pub use verify::ImpUiManifestValidator;

/// Canonical filesystem layout under `$XDG_CONFIG_HOME/impromptu/` (or explicit `--config` parent).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PkgPaths {
    pub config_root: PathBuf,
    pub config_path: PathBuf,
    pub packages_dir: PathBuf,
    pub staging_dir: PathBuf,
    pub generated_dir: PathBuf,
    pub lockfile_path: PathBuf,
    pub lock_guard_path: PathBuf,
    pub mvp_plugins_path: PathBuf,
    pub deprecated_schemas_path: PathBuf,
}

impl PkgPaths {
    pub fn resolve(explicit_config: Option<&Path>) -> Self {
        let config_path =
            explicit_config.map(Path::to_path_buf).unwrap_or_else(default_config_path);
        let config_root = config_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let packages_dir = config_root.join("packages");
        let staging_dir = packages_dir.join(".staging");
        let generated_dir = packages_dir.join(".generated");
        let lockfile_path = config_root.join("packages.lock.toml");
        let lock_guard_path = packages_dir.join(".lock");
        let mvp_plugins_path = generated_dir.join("mvp_plugins.json");
        let deprecated_schemas_path = generated_dir.join("deprecated_schemas.json");
        Self {
            config_root,
            config_path,
            packages_dir,
            staging_dir,
            generated_dir,
            lockfile_path,
            lock_guard_path,
            mvp_plugins_path,
            deprecated_schemas_path,
        }
    }

    pub fn package_dir(&self, name: &str) -> PathBuf {
        self.packages_dir.join(name)
    }
}

/// Returns the current host target triple matching Rust/bundle conventions.
pub const fn current_host_target() -> &'static str {
    if cfg!(all(target_arch = "x86_64", target_os = "linux")) {
        "x86_64-unknown-linux-gnu"
    } else if cfg!(all(target_arch = "aarch64", target_os = "linux")) {
        "aarch64-unknown-linux-gnu"
    } else if cfg!(all(target_arch = "x86_64", target_os = "macos")) {
        "x86_64-apple-darwin"
    } else if cfg!(all(target_arch = "aarch64", target_os = "macos")) {
        "aarch64-apple-darwin"
    } else if cfg!(all(target_arch = "x86_64", target_os = "windows")) {
        "x86_64-pc-windows-msvc"
    } else {
        "unknown-unknown-unknown"
    }
}

pub fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Advisory file lock guard at `packages/.lock` for serializing lifecycle mutations.
pub struct PkgLockGuard {
    path: PathBuf,
}

impl PkgLockGuard {
    pub fn acquire(paths: &PkgPaths) -> Result<Self, PkgError> {
        fs::create_dir_all(&paths.packages_dir).map_err(|e| {
            PkgError::at(
                PkgErrorCode::ManifestInvalid,
                paths.packages_dir.display().to_string(),
                format!("failed to create packages directory: {e}"),
            )
        })?;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            match OpenOptions::new().write(true).create_new(true).open(&paths.lock_guard_path) {
                Ok(mut f) => {
                    let _ = writeln!(f, "pid={} ts={}", std::process::id(), now_epoch_ms());
                    let _ = f.sync_all();
                    sweep_stale_staging(&paths.staging_dir);
                    return Ok(Self { path: paths.lock_guard_path.clone() });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    // Check for stale lock from a dead process or >120s old.
                    if is_stale_lock(&paths.lock_guard_path) {
                        let _ = fs::remove_file(&paths.lock_guard_path);
                        continue;
                    }
                    if std::time::Instant::now() >= deadline {
                        return Err(PkgError::at(
                            PkgErrorCode::ManifestInvalid,
                            paths.lock_guard_path.display().to_string(),
                            "timed out waiting for packages/.lock",
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(e) => {
                    return Err(PkgError::at(
                        PkgErrorCode::ManifestInvalid,
                        paths.lock_guard_path.display().to_string(),
                        format!("failed to acquire packages/.lock: {e}"),
                    ));
                }
            }
        }
    }
}

impl Drop for PkgLockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn is_stale_lock(lock_path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(lock_path) else {
        return false;
    };
    if let Ok(modified) = meta.modified() {
        if SystemTime::now().duration_since(modified).unwrap_or_default() > Duration::from_secs(120)
        {
            return true;
        }
    }
    if let Ok(body) = fs::read_to_string(lock_path) {
        if let Some(pid_str) = body.split_whitespace().find_map(|tok| tok.strip_prefix("pid=")) {
            if let Ok(pid) = pid_str.parse::<u32>() {
                #[cfg(target_os = "linux")]
                if pid != std::process::id() && !Path::new(&format!("/proc/{pid}")).exists() {
                    return true;
                }
                #[cfg(not(target_os = "linux"))]
                let _ = pid;
            }
        }
    }
    false
}

/// Removes leftover `packages/.staging/*` directories after crashes/aborts.
pub fn sweep_stale_staging(staging_dir: &Path) {
    let Ok(rd) = fs::read_dir(staging_dir) else {
        return;
    };
    for ent in rd.flatten() {
        let p = ent.path();
        if let Ok(meta) = fs::symlink_metadata(&p) {
            if meta.file_type().is_symlink() || meta.is_file() {
                let _ = fs::remove_file(&p);
            } else if meta.is_dir() {
                let _ = fs::remove_dir_all(&p);
            }
        }
    }
}
