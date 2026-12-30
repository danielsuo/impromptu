//! Zero-dependency Cargo build script capturing optional build metadata for `imp`.
//!
//! Never fails the build or fabricates a commit SHA when `.git` or `git` is
//! absent (for example in source tarballs or sandboxed builds).

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const MIN_SHA_LEN: usize = 7;
const MAX_SHA_LEN: usize = 40;

const WATCHED_ENV_VARS: &[&str] = &[
    "IMP_GIT_SHA",
    "IMP_BUILD_COMMIT",
    "IMP_BUILD_SHA",
    "IMP_BUILD_DIRTY",
    "IMP_BUILD_TIMESTAMP",
    "SOURCE_DATE_EPOCH",
    "IMP_BUILD_PROFILE",
    "IMP_REPO_URL",
    "RUSTC",
];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    for key in WATCHED_ENV_VARS {
        println!("cargo:rerun-if-env-changed={key}");
    }

    let manifest_dir = env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from);
    let dirty_env = parse_truthy(env::var("IMP_BUILD_DIRTY").ok().as_deref());
    let explicit_commit = first_non_empty_env(&["IMP_GIT_SHA", "IMP_BUILD_COMMIT", "IMP_BUILD_SHA"]);

    let has_explicit_commit = explicit_commit.is_some();
    let commit = if let Some(raw) = explicit_commit {
        // Explicit invalid commit must stay unset rather than silently falling through to git.
        parse_commit_spec(&raw).map(|(sha, suffix_dirty)| (sha.to_string(), suffix_dirty || dirty_env))
    } else if let Some(ref dir) = manifest_dir {
        detect_git_commit(dir).map(|(sha, git_dirty)| (sha, git_dirty || dirty_env))
    } else {
        None
    };

    if let Some((sha, dirty)) = commit {
        emit_rustc_env("IMP_BUILD_COMMIT", &sha);
        if dirty {
            emit_rustc_env("IMP_BUILD_DIRTY", "1");
        }
    } else if has_explicit_commit {
        // Clear any inherited lower-precedence IMP_BUILD_COMMIT when an explicit
        // higher-precedence commit env var was invalid.
        println!("cargo:rustc-env=IMP_BUILD_COMMIT=");
    }

    if let Some(target) = first_non_empty_env(&["TARGET"]) {
        emit_rustc_env("IMP_BUILD_TARGET", &target);
    }

    let profile = resolve_profile(
        first_non_empty_env(&["IMP_BUILD_PROFILE"]).as_deref(),
        env::var_os("OUT_DIR").as_deref().map(Path::new),
        first_non_empty_env(&["PROFILE"]).as_deref(),
    );
    if let Some(profile) = profile {
        emit_rustc_env("IMP_BUILD_PROFILE", &profile);
    }

    if let Some(rustc_ver) = detect_rustc_version(env::var_os("RUSTC").as_deref()) {
        emit_rustc_env("IMP_BUILD_RUSTC", &rustc_ver);
    }

    let now_secs = SystemTime::now().duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs());
    if let Some(ts) = resolve_build_timestamp(
        first_non_empty_env(&["IMP_BUILD_TIMESTAMP"]).as_deref(),
        first_non_empty_env(&["SOURCE_DATE_EPOCH"]).as_deref(),
        now_secs,
    ) {
        emit_rustc_env("IMP_BUILD_TIMESTAMP", &ts);
    }
}

fn first_non_empty_env(keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| {
        let val = env::var(k).ok()?;
        let trimmed = val.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    })
}

fn parse_truthy(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

fn is_valid_lower_hex_sha(raw: &str) -> bool {
    (MIN_SHA_LEN..=MAX_SHA_LEN).contains(&raw.len())
        && raw.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn parse_commit_spec(raw: &str) -> Option<(&str, bool)> {
    let trimmed = raw.trim();
    let (sha, dirty) = match trimmed.strip_suffix("-dirty") {
        Some(base) => (base, true),
        None => (trimmed, false),
    };
    is_valid_lower_hex_sha(sha).then_some((sha, dirty))
}

fn sanitize_single_line(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    (!trimmed.is_empty() && !trimmed.chars().any(char::is_control)).then_some(trimmed)
}

fn emit_rustc_env(key: &str, value: &str) {
    if let Some(clean) = sanitize_single_line(value) {
        println!("cargo:rustc-env={key}={clean}");
    }
}

fn emit_rerun_if_exists(path: &Path) {
    if path.exists() {
        if let Some(s) = path.to_str().and_then(sanitize_single_line) {
            println!("cargo:rerun-if-changed={s}");
        }
    }
}

fn has_git_ancestor(dir: &Path) -> bool {
    // Limit to the crate dir and workspace root so an extracted source tarball
    // nested inside an unrelated git repo (e.g. $HOME dotfiles) never inherits
    // the enclosing repository's HEAD commit.
    dir.ancestors().take(2).any(|ancestor| ancestor.join(".git").exists())
}

fn run_git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8(out.stdout).ok()
}

fn resolve_git_path(base: &Path, raw: &str) -> Option<PathBuf> {
    let trimmed = sanitize_single_line(raw)?;
    let p = PathBuf::from(trimmed);
    Some(if p.is_absolute() { p } else { base.join(p) })
}

fn detect_git_commit(manifest_dir: &Path) -> Option<(String, bool)> {
    if !has_git_ancestor(manifest_dir) {
        return None;
    }
    let git_dir = run_git(manifest_dir, &["rev-parse", "--git-dir"])
        .and_then(|s| resolve_git_path(manifest_dir, &s));
    let common_dir = run_git(manifest_dir, &["rev-parse", "--git-common-dir"])
        .and_then(|s| resolve_git_path(manifest_dir, &s));

    if let Some(ref gd) = git_dir {
        let head = gd.join("HEAD");
        emit_rerun_if_exists(&head);
        emit_rerun_if_exists(&gd.join("index"));
        // Watch logs/HEAD and reftable/tables.list so commits/resets that create a
        // new loose ref from a packed-refs-only clone (or update reftables) rerun.
        emit_rerun_if_exists(&gd.join("logs/HEAD"));
        let ref_root = common_dir.as_ref().unwrap_or(gd);
        emit_rerun_if_exists(&ref_root.join("packed-refs"));
        emit_rerun_if_exists(&ref_root.join("reftable/tables.list"));
        if let Ok(head_text) = fs::read_to_string(&head) {
            if let Some(sym) = head_text.trim().strip_prefix("ref:").map(str::trim) {
                if is_safe_git_ref_rel(sym) {
                    emit_rerun_if_exists(&gd.join(sym));
                    if let Some(ref cd) = common_dir {
                        if cd != gd {
                            emit_rerun_if_exists(&cd.join(sym));
                        }
                    }
                }
            }
        }
        // Re-check tracked dirty state when this crate's sources or workspace
        // Cargo.toml change while keeping no-op builds cached. Sibling workspace
        // trees (core/, packages/, clients/web/) are intentionally omitted to avoid
        // scanning large dirs (e.g. node_modules), so unstaged edits solely in
        // sibling crates flip `-dirty` once staged or when `imp/` changes.
        emit_rerun_if_exists(&manifest_dir.join("src"));
        emit_rerun_if_exists(&manifest_dir.join("Cargo.toml"));
        if let Some(ws_root) = manifest_dir.parent() {
            emit_rerun_if_exists(&ws_root.join("Cargo.toml"));
        }
    }

    let head_raw = run_git(manifest_dir, &["rev-parse", "--verify", "HEAD"])?;
    let sha = head_raw.trim();
    if !is_valid_lower_hex_sha(sha) {
        return None;
    }
    let dirty = run_git(manifest_dir, &["status", "--porcelain", "--untracked-files=no"])
        .is_some_and(|s| !s.trim().is_empty());
    Some((sha.to_string(), dirty))
}

fn is_safe_git_ref_rel(rel: &str) -> bool {
    let p = Path::new(rel);
    !rel.is_empty()
        && !p.is_absolute()
        && p.components().all(|c| matches!(c, std::path::Component::Normal(_)))
}

fn is_valid_profile_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Resolves the effective Cargo profile name, preferring an explicit override,
/// then the custom profile segment from `OUT_DIR` (`.../<profile>/build/<pkg>/out`,
/// since Cargo reports `PROFILE=release` for profiles inheriting from `release`
/// such as `release-fast`), then `PROFILE`.
fn resolve_profile(
    explicit: Option<&str>,
    out_dir: Option<&Path>,
    cargo_profile: Option<&str>,
) -> Option<String> {
    if let Some(p) = explicit.and_then(sanitize_single_line) {
        return Some(p.to_string());
    }
    if let Some(out) = out_dir {
        if out.file_name().is_some_and(|n| n == "out") {
            if let Some(build_dir) = out.parent().and_then(Path::parent) {
                if build_dir.file_name().is_some_and(|n| n == "build") {
                    if let Some(name) = build_dir
                        .parent()
                        .and_then(Path::file_name)
                        .and_then(|n| n.to_str())
                        .filter(|n| is_valid_profile_name(n))
                    {
                        return Some(name.to_string());
                    }
                }
            }
        }
    }
    cargo_profile.and_then(sanitize_single_line).map(str::to_string)
}

fn detect_rustc_version(rustc: Option<&std::ffi::OsStr>) -> Option<String> {
    let out = Command::new(rustc?).arg("--version").output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    text.lines().next().and_then(sanitize_single_line).map(str::to_string)
}

fn resolve_build_timestamp(
    explicit: Option<&str>,
    source_date_epoch: Option<&str>,
    now_secs: Option<u64>,
) -> Option<String> {
    if let Some(ts) = explicit {
        return sanitize_single_line(ts).map(str::to_string);
    }
    if let Some(epoch) = source_date_epoch {
        return epoch.trim().parse::<u64>().ok().and_then(format_utc_rfc3339);
    }
    now_secs.and_then(format_utc_rfc3339)
}

/// Formats Unix epoch seconds as `YYYY-MM-DDTHH:MM:SSZ` (Howard Hinnant's
/// `civil_from_days` algorithm, bounded to 4-digit years).
fn format_utc_rfc3339(epoch_secs: u64) -> Option<String> {
    let days = i64::try_from(epoch_secs / 86_400).ok()?;
    let sod = epoch_secs % 86_400;
    let hour = sod / 3_600;
    let minute = (sod % 3_600) / 60;
    let second = sod % 60;

    let z = days.checked_add(719_468)?;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(month <= 2);
    if !(1970..=9999).contains(&year) {
        return None;
    }
    Some(format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_spec_validation_matches_contract() {
        let full = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(parse_commit_spec(full), Some((full, false)));
        assert_eq!(parse_commit_spec("  abc1234  "), Some(("abc1234", false)));
        assert_eq!(parse_commit_spec("abc1234-dirty"), Some(("abc1234", true)));
        assert_eq!(parse_commit_spec(&format!("{full}-dirty")), Some((full, true)));
        assert_eq!(parse_commit_spec("abc1234\n"), Some(("abc1234", false)));
        for bad in [
            "",
            "   ",
            "abc123",
            "0123456789abcdef0123456789abcdef012345678",
            "ABCDEF1",
            "unknown",
            "v0.4.3",
            "abc1234-dirty-dirty",
            "abc1234-foo",
            "-dirty",
            "abc\n1234",
        ] {
            assert_eq!(parse_commit_spec(bad), None, "expected None for {bad:?}");
        }
    }

    #[test]
    fn profile_and_timestamp_resolution() {
        let out = Path::new("/tmp/target/aarch64-apple-darwin/release-fast/build/impromptu-1a2b/out");
        assert_eq!(resolve_profile(None, Some(out), Some("release")).as_deref(), Some("release-fast"));
        assert_eq!(
            resolve_profile(Some("custom"), Some(out), Some("release")).as_deref(),
            Some("custom")
        );
        assert_eq!(
            resolve_profile(None, Some(Path::new("/tmp/weird")), Some("debug")).as_deref(),
            Some("debug")
        );
        assert_eq!(format_utc_rfc3339(0).as_deref(), Some("1970-01-01T00:00:00Z"));
        assert_eq!(format_utc_rfc3339(1_709_164_800).as_deref(), Some("2024-02-29T00:00:00Z"));
        assert_eq!(format_utc_rfc3339(1_798_658_614).as_deref(), Some("2026-12-30T19:23:34Z"));
        assert_eq!(format_utc_rfc3339(u64::MAX), None);
        assert_eq!(
            resolve_build_timestamp(None, Some("1709164800"), Some(0)).as_deref(),
            Some("2024-02-29T00:00:00Z")
        );
        assert_eq!(resolve_build_timestamp(None, Some("not-a-number"), Some(0)), None);
        assert_eq!(
            resolve_build_timestamp(Some("2026-01-02T03:04:05Z"), Some("0"), Some(0)).as_deref(),
            Some("2026-01-02T03:04:05Z")
        );
        assert_eq!(resolve_build_timestamp(Some("bad\ncargo:rustc-env=X=1"), None, None), None);
    }

    #[test]
    fn git_ref_and_sanitize_guards() {
        assert!(is_safe_git_ref_rel("refs/heads/main"));
        assert!(!is_safe_git_ref_rel("../etc/passwd"));
        assert!(!is_safe_git_ref_rel("/abs/ref"));
        assert!(!is_safe_git_ref_rel(""));
        assert_eq!(sanitize_single_line("ok\r\n"), Some("ok"));
        assert_eq!(sanitize_single_line("a\nb"), None);
        assert!(parse_truthy(Some("TRUE")));
        assert!(!parse_truthy(Some("0")));
        assert!(!parse_truthy(None));

        let base = env::temp_dir().join(format!("imp-build-git-guard-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join(".git")).unwrap();
        let ws_crate = base.join("imp");
        let nested_tarball_crate = base.join("tarball").join("imp");
        fs::create_dir_all(&ws_crate).unwrap();
        fs::create_dir_all(&nested_tarball_crate).unwrap();
        assert!(has_git_ancestor(&base));
        assert!(has_git_ancestor(&ws_crate));
        assert!(!has_git_ancestor(&nested_tarball_crate));
        let _ = fs::remove_dir_all(&base);
    }
}
