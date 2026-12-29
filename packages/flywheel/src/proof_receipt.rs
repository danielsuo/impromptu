//! Portable, content-addressed `TreeDigest`-bound [`ProofReceipt`] deduplication
//! (`specs/flywheel-publish.md` §4).
//!
//! Binds every passing verification suite to `(tree_sha256, suite_sha256, tool_env_sha256)` plus
//! optional `patch_sha256` and `bundle_sha256`, failing closed on any file drift, untracked file
//! addition/deletion, mode change, suite/check-set mismatch, tool/env drift, expiry, clock skew,
//! corrupt/oversized/symlinked receipt file, mid-run workspace mutation, or out-of-scope task.
//!
//! Note on naming and trust:
//! - This struct is distinct from [`crate::control::ProofReceipt`] (the compact mutation receipt
//!   for `POST /api/flywheel/*` control endpoints) and is re-exported at the crate root as
//!   `VerifyProofReceipt`.
//! - `receipt_sha256` is an unkeyed SHA-256 self-integrity digest guarding against corruption,
//!   truncation, and partial edits inside an operator-owned cache directory; it is not a keyed MAC
//!   against an adversary with write access to that directory.
//! - Raw environment variable values are folded into `tool_env_sha256` and are never serialized
//!   into [`ProofReceipt`] or formatted in [`ToolEnvSpec`]'s `Debug` output.

use crate::config::{paths_alias_or_nest, FlywheelConfig};
use crate::lkg::{sha256_file, write_atomic_bytes};
use crate::tree_digest::{
    compute_tree_digest_for_roots_with_options, hash_len_prefixed, hex_encode, is_timestamp_fresh,
    is_valid_sha256_hex, validate_tree_digest_root, TreeDigest, TreeDigestOptions,
    DEFAULT_FAST_FORWARD_MAX_AGE_SECS, DEFAULT_OSS_TREE_DIGEST_ROOTS,
    MAX_FAST_FORWARD_CLOCK_SKEW_SECS,
};
use impromptu_core::state::Node;
use impromptu_core::tool::DoorClass;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const PROOF_RECEIPT_SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_PROOF_RECEIPT_MAX_AGE_SECS: u64 = DEFAULT_FAST_FORWARD_MAX_AGE_SECS;
pub const MAX_PROOF_RECEIPT_MAX_AGE_SECS: u64 = 7 * 24 * 60 * 60;
pub const MAX_PROOF_RECEIPT_CLOCK_SKEW_SECS: u64 = MAX_FAST_FORWARD_CLOCK_SKEW_SECS;
pub const MAX_PROOF_RECEIPT_BYTES: u64 = 1024 * 1024;
pub const PROOF_RECEIPTS_DIR_NAME: &str = "proof-receipts";
pub const ENV_PROOF_CACHE_DIR: &str = "FLYWHEEL_PROOF_CACHE_DIR";
pub const ENV_PROOF_MAX_AGE_SECS: &str = "FLYWHEEL_PROOF_MAX_AGE_SECS";

const STORE_VERSION_DIR: &str = "v1";
const MAX_INLINE_TOOL_HASH_BYTES: u64 = 4 * 1024 * 1024;

/// Default portable OSS build/test environment keys folded into [`ToolEnvDigest`].
/// Values are hashed only (distinguishing unset from `""`) and never written to disk.
pub const DEFAULT_TOOL_ENV_KEYS: &[&str] = &[
    "CARGO_BUILD_RUSTFLAGS",
    "CARGO_BUILD_TARGET",
    "CARGO_ENCODED_RUSTFLAGS",
    "CARGO_OFFLINE",
    "CARGO_PROFILE_TEST_OPT_LEVEL",
    "CC",
    "CFLAGS",
    "CXX",
    "CXXFLAGS",
    "IMPROMPTU_NODE",
    "LDFLAGS",
    "NODE_BIN",
    "NODE_ENV",
    "NODE_OPTIONS",
    "PYTHON3_BIN",
    "REQUIRE_TSC",
    "RUSTC",
    "RUSTC_WRAPPER",
    "RUSTFLAGS",
    "RUSTUP_TOOLCHAIN",
    "STRICT_ARCH",
    "TSC_BIN",
];

const TOOL_PATH_ENV_KEYS: &[&str] = &[
    "IMPROMPTU_NODE",
    "NODE_BIN",
    "PYTHON3_BIN",
    "RUSTC",
    "RUSTC_WRAPPER",
    "TSC_BIN",
];

/// Returns current UNIX epoch seconds, failing closed if the system clock precedes 1970-01-01.
pub fn current_epoch_secs() -> Result<u64, ProofRejectReason> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|e| ProofRejectReason::InvalidRequirement(format!("system clock error: {e}")))
}

/// Validates a POSIX-style environment variable key (`[A-Za-z_][A-Za-z0-9_]*`).
pub fn validate_env_key(raw: &str) -> Result<&str, String> {
    let trimmed = raw.trim();
    let mut bytes = trimmed.bytes();
    let Some(first) = bytes.next() else {
        return Err("environment key must not be empty".to_string());
    };
    if !(first.is_ascii_alphabetic() || first == b'_')
        || !bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(format!(
            "invalid environment key '{raw}': expected ASCII [A-Za-z_][A-Za-z0-9_]*"
        ));
    }
    Ok(trimmed)
}

fn hash_opt_bytes(hasher: &mut Sha256, val: Option<&[u8]>) {
    match val {
        None => hasher.update(b"N\0"),
        Some(bytes) => {
            hasher.update(b"S\0");
            hash_len_prefixed(hasher, bytes);
        }
    }
}

fn hash_opt_u64(hasher: &mut Sha256, val: Option<u64>) {
    match val {
        None => hasher.update(b"N\0"),
        Some(n) => {
            hasher.update(b"S\0");
            hash_len_prefixed(hasher, n.to_string().as_bytes());
        }
    }
}

fn hash_u64(hasher: &mut Sha256, n: u64) {
    hash_len_prefixed(hasher, n.to_string().as_bytes());
}

fn hash_i32(hasher: &mut Sha256, n: i32) {
    hash_len_prefixed(hasher, n.to_string().as_bytes());
}

fn os_str_bytes(val: &OsStr) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        val.as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        val.to_string_lossy().into_owned().into_bytes()
    }
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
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

fn resolve_program_in_path(program: &Path, path_env: Option<&OsStr>) -> Option<PathBuf> {
    if program.as_os_str().is_empty() {
        return None;
    }
    let has_sep = program.components().count() > 1 || program.is_absolute();
    if has_sep {
        return Some(program.to_path_buf());
    }
    let path_env = path_env?;
    std::env::split_paths(path_env)
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| dir.join(program))
        .find(|cand| is_executable_file(cand))
}

/// Computes a deterministic, zero-subprocess fingerprint for an executable `program` resolved via
/// `path_env`.
///
/// Files `<= 4 MiB` are hashed by SHA-256 (catching same-second in-place edits and matching
/// identical binaries across paths); larger binaries use canonical path + size + mtime + inode +
/// mode. Missing programs yield `"absent:<program>"`; unreadable existing files fail closed.
pub fn fingerprint_program_in_path(
    program: &Path,
    path_env: Option<&OsStr>,
) -> Result<String, String> {
    let raw = program.to_string_lossy();
    if raw.trim().is_empty() {
        return Err("cannot fingerprint empty program name".to_string());
    }
    let Some(candidate) = resolve_program_in_path(program, path_env) else {
        return Ok(format!("absent:{raw}"));
    };
    let meta = match fs::metadata(&candidate) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(format!("absent:{raw}")),
        Err(e) => {
            return Err(format!(
                "failed inspecting tool executable {}: {e}",
                candidate.display()
            ));
        }
    };
    if !meta.is_file() {
        return Err(format!(
            "tool executable {} is not a regular file",
            candidate.display()
        ));
    }
    let len = meta.len();
    let mode = {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            meta.permissions().mode() & 0o7777
        }
        #[cfg(not(unix))]
        {
            0u32
        }
    };
    let name = program
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| raw.into_owned());
    if len <= MAX_INLINE_TOOL_HASH_BYTES {
        let (sha, actual_len) = sha256_file(&candidate)?;
        return Ok(format!("sha256:{name}:{sha}:len={actual_len}:mode={mode:o}"));
    }
    let canon = fs::canonicalize(&candidate).unwrap_or(candidate);
    let (mtime_s, mtime_ns) = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or((0, 0), |d| (d.as_secs(), d.subsec_nanos()));
    let ino = {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            meta.ino()
        }
        #[cfg(not(unix))]
        {
            0u64
        }
    };
    Ok(format!(
        "stat:{}:len={len}:mtime={mtime_s}.{mtime_ns}:ino={ino}:mode={mode:o}",
        canon.display()
    ))
}

/// Resolves the deepest existing ancestor of `path` via `fs::canonicalize` and appends any
/// remaining non-existent suffix components, so symlinked parents of not-yet-created cache dirs
/// are caught by containment checks.
fn canonicalize_best_effort(path: &Path) -> PathBuf {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let mut cur = abs.as_path();
    let mut suffix: Vec<&OsStr> = Vec::new();
    loop {
        if let Ok(canon) = fs::canonicalize(cur) {
            let mut out = canon;
            for part in suffix.into_iter().rev() {
                out.push(part);
            }
            return out;
        }
        let Some(name) = cur.file_name() else {
            return abs;
        };
        suffix.push(name);
        let Some(parent) = cur.parent() else {
            return abs;
        };
        cur = parent;
    }
}

fn paths_overlap_resolved(a: &Path, b: &Path) -> bool {
    if paths_alias_or_nest(&a.to_string_lossy(), &b.to_string_lossy()) {
        return true;
    }
    let ca = canonicalize_best_effort(a);
    let cb = canonicalize_best_effort(b);
    paths_alias_or_nest(&ca.to_string_lossy(), &cb.to_string_lossy())
}

fn is_program_inside_covered_roots(
    program: &Path,
    workspace: &Path,
    covered_roots: &[&str],
    cwd_rel: Option<&str>,
) -> bool {
    let has_sep = program.components().count() > 1 || program.is_absolute();
    if !has_sep {
        return false;
    }
    let full = if program.is_absolute() {
        program.to_path_buf()
    } else {
        let base = cwd_rel.map_or_else(|| workspace.to_path_buf(), |r| workspace.join(r));
        base.join(program)
    };
    let cf = canonicalize_best_effort(&full);
    let roots = if covered_roots.is_empty() {
        DEFAULT_OSS_TREE_DIGEST_ROOTS
    } else {
        covered_roots
    };
    roots.iter().any(|root| {
        let root_path = if *root == "." {
            workspace.to_path_buf()
        } else {
            workspace.join(root)
        };
        let cr = canonicalize_best_effort(&root_path);
        let Ok(rel) = cf.strip_prefix(&cr) else {
            return false;
        };
        !rel.components().any(|c| {
            c.as_os_str().to_str().is_some_and(|s| {
                matches!(
                    s,
                    ".git" | ".jj" | ".hg" | "node_modules" | "__pycache__" | "target"
                )
            })
        })
    })
}

fn short_digest(raw: &str) -> String {
    raw.chars().take(12).collect()
}

/// One required check inside a [`CheckSuiteSpec`].
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckSpec {
    pub id: String,
    pub argv: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd_rel: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub context: BTreeMap<String, String>,
}

impl CheckSpec {
    pub fn new(id: impl Into<String>, argv: Vec<String>) -> Self {
        Self {
            id: id.into(),
            argv,
            cwd_rel: None,
            context: BTreeMap::new(),
        }
    }

    pub fn with_cwd_rel(mut self, cwd_rel: impl Into<String>) -> Self {
        self.cwd_rel = Some(cwd_rel.into());
        self
    }

    pub fn with_context(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.context.insert(key.into(), value.into());
        self
    }

    pub fn canonicalize(&self) -> Result<Self, String> {
        let id = self.id.trim();
        if id.is_empty() || id.contains('\0') {
            return Err("check id must be non-empty and contain no NUL bytes".to_string());
        }
        if self.argv.is_empty() || self.argv[0].trim().is_empty() {
            return Err(format!("check '{id}' argv must have a non-empty program"));
        }
        for (idx, arg) in self.argv.iter().enumerate() {
            if arg.contains('\0') {
                return Err(format!("check '{id}' argv[{idx}] must not contain NUL bytes"));
            }
        }
        let cwd_rel = match self.cwd_rel.as_deref() {
            None => None,
            Some(raw) => {
                let norm = validate_tree_digest_root(raw)
                    .map_err(|e| format!("check '{id}' cwd_rel: {e}"))?;
                (norm != ".").then_some(norm)
            }
        };
        let mut context = BTreeMap::new();
        for (k, v) in &self.context {
            let kt = k.trim();
            if kt.is_empty() || kt.contains('\0') || v.contains('\0') {
                return Err(format!(
                    "check '{id}' context entries must have non-empty keys and no NUL bytes"
                ));
            }
            if context.insert(kt.to_string(), v.clone()).is_some() {
                return Err(format!("check '{id}' has duplicate context key '{kt}'"));
            }
        }
        Ok(Self {
            id: id.to_string(),
            argv: self.argv.clone(),
            cwd_rel,
            context,
        })
    }
}

/// Ordered-independent set of required verification checks producing a canonical `suite_sha256`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckSuiteSpec {
    pub name: String,
    pub checks: Vec<CheckSpec>,
}

impl CheckSuiteSpec {
    pub fn new(name: impl Into<String>, checks: Vec<CheckSpec>) -> Self {
        Self {
            name: name.into(),
            checks,
        }
    }

    pub fn canonicalize(&self) -> Result<Self, String> {
        let name = self.name.trim();
        if name.is_empty() || name.contains('\0') {
            return Err("suite name must be non-empty and contain no NUL bytes".to_string());
        }
        if self.checks.is_empty() {
            return Err(format!("suite '{name}' must declare at least one required check"));
        }
        let mut checks = Vec::with_capacity(self.checks.len());
        let mut seen = BTreeSet::new();
        for spec in &self.checks {
            let canon = spec.canonicalize()?;
            if !seen.insert(canon.id.clone()) {
                return Err(format!(
                    "suite '{name}' contains duplicate check id '{}'",
                    canon.id
                ));
            }
            checks.push(canon);
        }
        checks.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(Self {
            name: name.to_string(),
            checks,
        })
    }

    /// Computes the canonical SHA-256 fingerprint of this suite (invariant to check ordering,
    /// sensitive to suite name, check IDs, exact `argv` order/boundaries, `cwd_rel`, and `context`).
    pub fn fingerprint(&self) -> Result<String, String> {
        let canon = self.canonicalize()?;
        Ok(fingerprint_canonical_suite(&canon))
    }
}

fn fingerprint_canonical_suite(canon: &CheckSuiteSpec) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"impromptu-proof-suite-v1\n");
    hash_len_prefixed(&mut hasher, canon.name.as_bytes());
    hash_u64(&mut hasher, canon.checks.len() as u64);
    for check in &canon.checks {
        hasher.update(b"C\0");
        hash_len_prefixed(&mut hasher, check.id.as_bytes());
        hash_u64(&mut hasher, check.argv.len() as u64);
        for arg in &check.argv {
            hash_len_prefixed(&mut hasher, arg.as_bytes());
        }
        hash_opt_bytes(&mut hasher, check.cwd_rel.as_deref().map(str::as_bytes));
        hash_u64(&mut hasher, check.context.len() as u64);
        for (k, v) in &check.context {
            hash_len_prefixed(&mut hasher, k.as_bytes());
            hash_len_prefixed(&mut hasher, v.as_bytes());
        }
    }
    hex_encode(&hasher.finalize())
}

/// Secret-free digest of host platform, tool fingerprints, and selected environment variables.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ToolEnvDigest {
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_names: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_keys: Vec<String>,
}

impl ToolEnvDigest {
    fn validate(&self) -> Result<(), String> {
        if !is_valid_sha256_hex(&self.sha256) {
            return Err("tool_env_sha256 must be 64 lowercase hex digits".to_string());
        }
        if !is_strictly_sorted_nonempty(&self.tool_names) {
            return Err("tool_names must be non-empty, sorted, and deduplicated".to_string());
        }
        if !is_strictly_sorted_nonempty(&self.env_keys) {
            return Err("env_keys must be non-empty, sorted, and deduplicated".to_string());
        }
        Ok(())
    }
}

fn is_strictly_sorted_nonempty(items: &[String]) -> bool {
    items.iter().all(|s| !s.is_empty()) && items.windows(2).all(|w| w[0] < w[1])
}

/// Builder for deterministic [`ToolEnvDigest`] inputs. Raw environment values are redacted in
/// `Debug` and never emitted into [`ToolEnvDigest`] or [`ProofReceipt`].
#[derive(Clone, PartialEq, Eq)]
pub struct ToolEnvSpec {
    os: String,
    arch: String,
    tools: BTreeMap<String, String>,
    env: BTreeMap<String, Option<Vec<u8>>>,
}

impl fmt::Debug for ToolEnvSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let env_keys: Vec<&str> = self.env.keys().map(String::as_str).collect();
        f.debug_struct("ToolEnvSpec")
            .field("os", &self.os)
            .field("arch", &self.arch)
            .field("tools", &self.tools)
            .field("env_keys", &env_keys)
            .finish()
    }
}

impl ToolEnvSpec {
    pub fn new(os: impl Into<String>, arch: impl Into<String>) -> Self {
        Self {
            os: os.into(),
            arch: arch.into(),
            tools: BTreeMap::new(),
            env: BTreeMap::new(),
        }
    }

    pub fn host() -> Self {
        Self::new(std::env::consts::OS, std::env::consts::ARCH)
    }

    pub fn with_tool(mut self, name: impl Into<String>, fingerprint: impl Into<String>) -> Self {
        self.tools.insert(name.into(), fingerprint.into());
        self
    }

    pub fn set_tool(&mut self, name: impl Into<String>, fingerprint: impl Into<String>) {
        self.tools.insert(name.into(), fingerprint.into());
    }

    pub fn with_env(mut self, key: impl Into<String>, value: Option<impl AsRef<[u8]>>) -> Self {
        self.set_env(key, value);
        self
    }

    pub fn with_env_str(mut self, key: impl Into<String>, value: Option<&str>) -> Self {
        self.set_env(key, value.map(str::as_bytes));
        self
    }

    pub fn set_env(&mut self, key: impl Into<String>, value: Option<impl AsRef<[u8]>>) {
        self.env
            .insert(key.into(), value.map(|v| v.as_ref().to_vec()));
    }

    /// Captures host OS/arch, [`DEFAULT_TOOL_ENV_KEYS`] plus `extra_env_keys` (with explicit
    /// `env_overrides` applied on top), and fingerprints for every external `argv[0]` in `suite`
    /// (skipping scripts inside `workspace`, which are already covered by `TreeDigest`), plus
    /// `rustc` when any check invokes `cargo`, and any configured executable-path env vars.
    pub fn capture_for_suite(
        workspace: &Path,
        suite: &CheckSuiteSpec,
        extra_env_keys: &[&str],
        env_overrides: &[(&str, &str)],
    ) -> Result<Self, String> {
        Self::capture_for_suite_with_roots(
            workspace,
            DEFAULT_OSS_TREE_DIGEST_ROOTS,
            suite,
            extra_env_keys,
            env_overrides,
        )
    }

    /// Same as [`Self::capture_for_suite`], skipping executable fingerprinting only for paths
    /// inside `covered_roots` (so tools under unhashed sibling subtrees remain fingerprinted).
    pub fn capture_for_suite_with_roots(
        workspace: &Path,
        covered_roots: &[&str],
        suite: &CheckSuiteSpec,
        extra_env_keys: &[&str],
        env_overrides: &[(&str, &str)],
    ) -> Result<Self, String> {
        let canon = suite.canonicalize()?;
        let path_env = std::env::var_os("PATH");
        let mut spec = Self::host();

        for key in DEFAULT_TOOL_ENV_KEYS.iter().chain(extra_env_keys.iter()) {
            let clean = validate_env_key(key)?;
            let val = std::env::var_os(clean).map(|v| os_str_bytes(&v));
            spec.env.insert(clean.to_string(), val);
        }
        for (key, val) in env_overrides {
            let clean = validate_env_key(key)?;
            spec.env
                .insert(clean.to_string(), Some(val.as_bytes().to_vec()));
        }

        let mut saw_cargo = false;
        for check in &canon.checks {
            let prog = Path::new(&check.argv[0]);
            if prog.file_name().and_then(OsStr::to_str) == Some("cargo") {
                saw_cargo = true;
            }
            if is_program_inside_covered_roots(
                prog,
                workspace,
                covered_roots,
                check.cwd_rel.as_deref(),
            ) {
                continue;
            }
            let resolved_prog = if !prog.is_absolute() && prog.components().count() > 1 {
                let base = check
                    .cwd_rel
                    .as_deref()
                    .map_or_else(|| workspace.to_path_buf(), |r| workspace.join(r));
                base.join(prog)
            } else {
                prog.to_path_buf()
            };
            let fp = fingerprint_program_in_path(&resolved_prog, path_env.as_deref())?;
            spec.tools.insert(format!("check:{}", check.id), fp);
        }
        if saw_cargo {
            let fp = fingerprint_program_in_path(Path::new("rustc"), path_env.as_deref())?;
            spec.tools.insert("rustc".to_string(), fp);
        }
        for key in TOOL_PATH_ENV_KEYS {
            if let Some(Some(bytes)) = spec.env.get(*key) {
                if !bytes.is_empty() {
                    if let Ok(raw) = std::str::from_utf8(bytes) {
                        let p = Path::new(raw);
                        if !is_program_inside_covered_roots(p, workspace, covered_roots, None) {
                            let fp = fingerprint_program_in_path(p, path_env.as_deref())?;
                            spec.tools.insert(format!("env_bin:{key}"), fp);
                        }
                    }
                }
            }
        }
        Ok(spec)
    }

    pub fn digest(&self) -> Result<ToolEnvDigest, String> {
        let os = self.os.trim();
        let arch = self.arch.trim();
        if os.is_empty() || arch.is_empty() || os.contains('\0') || arch.contains('\0') {
            return Err("tool env os and arch must be non-empty without NUL bytes".to_string());
        }
        let mut canon_tools = BTreeMap::new();
        for (k, v) in &self.tools {
            let kt = k.trim();
            if kt.is_empty() || kt.contains('\0') || v.contains('\0') {
                return Err("tool entry name must be non-empty and contain no NUL bytes".to_string());
            }
            if canon_tools.insert(kt.to_string(), v.as_str()).is_some() {
                return Err(format!("duplicate tool entry '{kt}'"));
            }
        }
        let mut canon_env = BTreeMap::new();
        for (k, v) in &self.env {
            let kt = validate_env_key(k)?;
            if canon_env.insert(kt.to_string(), v.as_deref()).is_some() {
                return Err(format!("duplicate environment key '{kt}'"));
            }
        }

        let mut hasher = Sha256::new();
        hasher.update(b"impromptu-proof-tool-env-v1\n");
        hash_len_prefixed(&mut hasher, os.as_bytes());
        hash_len_prefixed(&mut hasher, arch.as_bytes());
        hash_u64(&mut hasher, canon_tools.len() as u64);
        for (k, v) in &canon_tools {
            hasher.update(b"T\0");
            hash_len_prefixed(&mut hasher, k.as_bytes());
            hash_len_prefixed(&mut hasher, v.as_bytes());
        }
        hash_u64(&mut hasher, canon_env.len() as u64);
        for (k, v) in &canon_env {
            hasher.update(b"E\0");
            hash_len_prefixed(&mut hasher, k.as_bytes());
            hash_opt_bytes(&mut hasher, *v);
        }
        Ok(ToolEnvDigest {
            sha256: hex_encode(&hasher.finalize()),
            tool_names: canon_tools.into_keys().collect(),
            env_keys: canon_env.into_keys().collect(),
        })
    }
}

/// Execution record for one check inside [`ProofReceipt::checks_run`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckRunRecord {
    pub id: String,
    pub cmd: Vec<String>,
    pub exit_code: i32,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passed: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_url: Option<String>,
}

impl CheckRunRecord {
    pub fn passed_spec(spec: &CheckSpec, duration_ms: u64) -> Self {
        Self {
            id: spec.id.trim().to_string(),
            cmd: spec.argv.clone(),
            exit_code: 0,
            duration_ms,
            passed: None,
            failed: None,
            skipped: None,
            log_url: None,
        }
    }
}

/// Explicitly recorded non-required check skipped during a verification run.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SkippedCheck {
    pub id: String,
    pub reason: String,
}

/// Inclusive tape sequence span associated with a verification run (`start <= end`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TapeSeqRange {
    pub start: u64,
    pub end: u64,
}

/// Structured, `tree_sha256`-bound verification receipt (`specs/flywheel-publish.md` §4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "VerifyProofReceipt")]
pub struct ProofReceipt {
    pub schema_version: u32,
    pub verified_at_epoch_secs: u64,
    pub tree_sha256: String,
    pub tree_digest: TreeDigest,
    pub suite_name: String,
    pub suite_sha256: String,
    pub tool_env_sha256: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_names: Vec<String>,
    /// Sorted names of environment keys folded into `tool_env_sha256` (values are never stored).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_sha256: Option<String>,
    pub checks_run: Vec<CheckRunRecord>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks_skipped: Vec<SkippedCheck>,
    pub exit_codes: BTreeMap<String, i32>,
    pub door_class: DoorClass,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub touched_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tape_seq_range: Option<TapeSeqRange>,
    /// Unkeyed SHA-256 self-integrity digest over all canonical fields above.
    pub receipt_sha256: String,
}

/// Outcome metadata supplied when sealing a [`ProofReceipt`] for a [`ProofRequirement`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProofRunOutcome {
    pub checks_run: Vec<CheckRunRecord>,
    pub checks_skipped: Vec<SkippedCheck>,
    pub door_class: DoorClass,
    pub touched_paths: Vec<String>,
    pub undo_ref: Option<String>,
    pub tape_seq_range: Option<TapeSeqRange>,
}

impl ProofRunOutcome {
    pub fn passed_suite(suite: &CheckSuiteSpec, duration_ms: u64, touched_paths: Vec<String>) -> Self {
        let checks_run = suite
            .checks
            .iter()
            .map(|spec| CheckRunRecord::passed_spec(spec, duration_ms))
            .collect();
        Self {
            checks_run,
            checks_skipped: Vec::new(),
            door_class: DoorClass::Read,
            touched_paths,
            undo_ref: None,
            tape_seq_range: None,
        }
    }
}

/// Exact matching requirement evaluated fail-closed against a candidate [`ProofReceipt`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProofRequirement {
    pub tree_digest: TreeDigest,
    pub suite: CheckSuiteSpec,
    pub tool_env: ToolEnvDigest,
    pub patch_sha256: Option<String>,
    pub bundle_sha256: Option<String>,
    pub max_age_secs: u64,
    pub require_clean_tree: bool,
}

struct ValidatedRequirement {
    suite: CheckSuiteSpec,
    suite_sha256: String,
}

impl ProofRequirement {
    fn validate(&self) -> Result<ValidatedRequirement, ProofRejectReason> {
        if !self.tree_digest.is_valid() || self.tree_digest.roots.is_empty() {
            return Err(ProofRejectReason::InvalidRequirement(
                "tree_digest must be a valid non-empty current-version snapshot".to_string(),
            ));
        }
        if self.max_age_secs > MAX_PROOF_RECEIPT_MAX_AGE_SECS {
            return Err(ProofRejectReason::InvalidRequirement(format!(
                "max_age_secs {} exceeds ceiling {MAX_PROOF_RECEIPT_MAX_AGE_SECS}",
                self.max_age_secs
            )));
        }
        self.tool_env
            .validate()
            .map_err(ProofRejectReason::InvalidRequirement)?;
        if let Some(ref p) = self.patch_sha256 {
            if !is_valid_sha256_hex(p) {
                return Err(ProofRejectReason::InvalidRequirement(
                    "patch_sha256 must be 64 lowercase hex digits".to_string(),
                ));
            }
        }
        if let Some(ref b) = self.bundle_sha256 {
            if !is_valid_sha256_hex(b) {
                return Err(ProofRejectReason::InvalidRequirement(
                    "bundle_sha256 must be 64 lowercase hex digits".to_string(),
                ));
            }
        }
        let suite = self
            .suite
            .canonicalize()
            .map_err(ProofRejectReason::InvalidRequirement)?;
        let suite_sha256 = fingerprint_canonical_suite(&suite);
        Ok(ValidatedRequirement {
            suite,
            suite_sha256,
        })
    }

    /// Computes the deterministic 64-hex content-addressed cache key for this requirement.
    pub fn cache_key(&self) -> Result<String, ProofRejectReason> {
        let valid = self.validate()?;
        let mut hasher = Sha256::new();
        hasher.update(b"impromptu-proof-key-v1\n");
        hash_len_prefixed(&mut hasher, self.tree_digest.sha256.as_bytes());
        hash_len_prefixed(&mut hasher, valid.suite_sha256.as_bytes());
        hash_len_prefixed(&mut hasher, self.tool_env.sha256.as_bytes());
        hash_opt_bytes(&mut hasher, self.patch_sha256.as_deref().map(str::as_bytes));
        hash_opt_bytes(&mut hasher, self.bundle_sha256.as_deref().map(str::as_bytes));
        Ok(hex_encode(&hasher.finalize()))
    }
}

/// Typed fail-closed reason why a [`ProofReceipt`] could not be reused or recorded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProofRejectReason {
    NotFound,
    OutOfScope,
    InvalidRequirement(String),
    CacheInsideWorkspace {
        cache_dir: PathBuf,
        workspace: PathBuf,
    },
    TreeUnavailable(String),
    MidRunTreeDrift {
        before: String,
        after: String,
    },
    UnsafeReceiptFile(String),
    ReceiptTooLarge {
        bytes: u64,
        max_bytes: u64,
    },
    CorruptJson(String),
    Io(String),
    UnsupportedSchema {
        found: u32,
        expected: u32,
    },
    IntegrityMismatch,
    TreeMismatch {
        expected: String,
        actual: String,
    },
    DirtyTree,
    SuiteMismatch {
        expected: String,
        actual: String,
    },
    ToolEnvMismatch {
        expected: String,
        actual: String,
    },
    ArtifactMismatch {
        field: &'static str,
    },
    Expired {
        verified_at: u64,
        now: u64,
        max_age_secs: u64,
    },
    ClockSkew {
        verified_at: u64,
        now: u64,
    },
    RequiredCheckSkipped {
        check_id: String,
    },
    CheckFailed {
        check_id: String,
        exit_code: i32,
        failed: u64,
    },
    CheckSetMismatch(String),
    InvalidReceipt(String),
}

impl fmt::Display for ProofRejectReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("no cached proof receipt found"),
            Self::OutOfScope => f.write_str("task set is outside configured [flywheel] scope"),
            Self::InvalidRequirement(msg) => write!(f, "invalid proof requirement: {msg}"),
            Self::CacheInsideWorkspace {
                cache_dir,
                workspace,
            } => write!(
                f,
                "proof receipt cache {} must not alias or nest with workspace {}",
                cache_dir.display(),
                workspace.display()
            ),
            Self::TreeUnavailable(msg) => write!(f, "workspace tree digest unavailable: {msg}"),
            Self::MidRunTreeDrift { before, after } => write!(
                f,
                "workspace tree drifted during verification ({} -> {})",
                short_digest(before),
                short_digest(after)
            ),
            Self::UnsafeReceiptFile(msg) => write!(f, "unsafe proof receipt path: {msg}"),
            Self::ReceiptTooLarge { bytes, max_bytes } => {
                write!(f, "proof receipt size {bytes}B exceeds cap {max_bytes}B")
            }
            Self::CorruptJson(msg) => write!(f, "corrupt proof receipt JSON: {msg}"),
            Self::Io(msg) => write!(f, "proof receipt I/O error: {msg}"),
            Self::UnsupportedSchema { found, expected } => write!(
                f,
                "unsupported proof receipt schema_version={found} (expected {expected})"
            ),
            Self::IntegrityMismatch => f.write_str("proof receipt_sha256 integrity mismatch"),
            Self::TreeMismatch { expected, actual } => write!(
                f,
                "proof receipt tree_sha256 mismatch (expected {}, got {})",
                short_digest(expected),
                short_digest(actual)
            ),
            Self::DirtyTree => f.write_str("proof receipt or workspace tree is marked dirty"),
            Self::SuiteMismatch { expected, actual } => write!(
                f,
                "proof receipt suite_sha256 mismatch (expected {}, got {})",
                short_digest(expected),
                short_digest(actual)
            ),
            Self::ToolEnvMismatch { expected, actual } => write!(
                f,
                "proof receipt tool_env_sha256 mismatch (expected {}, got {})",
                short_digest(expected),
                short_digest(actual)
            ),
            Self::ArtifactMismatch { field } => {
                write!(f, "proof receipt {field} does not match requirement")
            }
            Self::Expired {
                verified_at,
                now,
                max_age_secs,
            } => write!(
                f,
                "proof receipt expired (verified_at={verified_at}, now={now}, max_age={max_age_secs}s)"
            ),
            Self::ClockSkew { verified_at, now } => write!(
                f,
                "proof receipt timestamp is in the future (verified_at={verified_at}, now={now})"
            ),
            Self::RequiredCheckSkipped { check_id } => {
                write!(f, "required check '{check_id}' was recorded as skipped")
            }
            Self::CheckFailed {
                check_id,
                exit_code,
                failed,
            } => write!(
                f,
                "check '{check_id}' did not pass (exit_code={exit_code}, failed={failed})"
            ),
            Self::CheckSetMismatch(msg) => write!(f, "proof receipt check-set mismatch: {msg}"),
            Self::InvalidReceipt(msg) => write!(f, "invalid proof receipt: {msg}"),
        }
    }
}

impl std::error::Error for ProofRejectReason {}

impl ProofReceipt {
    /// Builds and seals a [`ProofReceipt`] for `req` and `outcome`.
    ///
    /// Note: callers may seal non-passing outcomes for diagnostic reporting; [`Self::verify`] and
    /// [`ProofReceiptStore::record`] strictly reject any failing, skipped-required, or incomplete
    /// receipt.
    pub fn build(
        req: &ProofRequirement,
        outcome: ProofRunOutcome,
        verified_at_epoch_secs: u64,
    ) -> Result<Self, ProofRejectReason> {
        let valid = req.validate()?;
        if let Some(range) = outcome.tape_seq_range {
            if range.start > range.end {
                return Err(ProofRejectReason::InvalidReceipt(
                    "tape_seq_range.start must be <= end".to_string(),
                ));
            }
        }
        let mut checks_run = outcome.checks_run;
        checks_run.sort_by(|a, b| a.id.cmp(&b.id));
        let mut exit_codes = BTreeMap::new();
        for rec in &checks_run {
            if exit_codes.insert(rec.id.clone(), rec.exit_code).is_some() {
                return Err(ProofRejectReason::CheckSetMismatch(format!(
                    "duplicate checks_run id '{}'",
                    rec.id
                )));
            }
        }
        let mut checks_skipped = outcome.checks_skipped;
        checks_skipped.sort();
        let mut touched_paths: Vec<String> = outcome
            .touched_paths
            .into_iter()
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
            .collect();
        touched_paths.sort();
        touched_paths.dedup();

        let mut receipt = Self {
            schema_version: PROOF_RECEIPT_SCHEMA_VERSION,
            verified_at_epoch_secs,
            tree_sha256: req.tree_digest.sha256.clone(),
            tree_digest: req.tree_digest.clone(),
            suite_name: valid.suite.name,
            suite_sha256: valid.suite_sha256,
            tool_env_sha256: req.tool_env.sha256.clone(),
            tool_names: req.tool_env.tool_names.clone(),
            env_keys: req.tool_env.env_keys.clone(),
            patch_sha256: req.patch_sha256.clone(),
            bundle_sha256: req.bundle_sha256.clone(),
            checks_run,
            checks_skipped,
            exit_codes,
            door_class: outcome.door_class,
            touched_paths,
            undo_ref: outcome.undo_ref,
            tape_seq_range: outcome.tape_seq_range,
            receipt_sha256: String::new(),
        };
        receipt.receipt_sha256 = receipt.compute_integrity_sha256();
        Ok(receipt)
    }

    /// Computes the canonical unkeyed SHA-256 self-integrity digest over all fields except
    /// `receipt_sha256`.
    pub fn compute_integrity_sha256(&self) -> String {
        let mut h = Sha256::new();
        h.update(b"impromptu-proof-receipt-v1\n");
        hash_u64(&mut h, u64::from(self.schema_version));
        hash_u64(&mut h, self.verified_at_epoch_secs);
        hash_len_prefixed(&mut h, self.tree_sha256.as_bytes());
        hash_u64(&mut h, u64::from(self.tree_digest.version));
        hash_len_prefixed(&mut h, self.tree_digest.sha256.as_bytes());
        hash_u64(&mut h, self.tree_digest.file_count as u64);
        hash_u64(&mut h, self.tree_digest.total_bytes);
        hash_u64(&mut h, self.tree_digest.roots.len() as u64);
        for r in &self.tree_digest.roots {
            hash_len_prefixed(&mut h, r.as_bytes());
        }
        hash_opt_u64(&mut h, self.tree_digest.base_cl);
        h.update(if self.tree_digest.workspace_dirty {
            b"1\0"
        } else {
            b"0\0"
        });
        hash_len_prefixed(&mut h, self.suite_name.as_bytes());
        hash_len_prefixed(&mut h, self.suite_sha256.as_bytes());
        hash_len_prefixed(&mut h, self.tool_env_sha256.as_bytes());
        hash_u64(&mut h, self.tool_names.len() as u64);
        for t in &self.tool_names {
            hash_len_prefixed(&mut h, t.as_bytes());
        }
        hash_u64(&mut h, self.env_keys.len() as u64);
        for k in &self.env_keys {
            hash_len_prefixed(&mut h, k.as_bytes());
        }
        hash_opt_bytes(&mut h, self.patch_sha256.as_deref().map(str::as_bytes));
        hash_opt_bytes(&mut h, self.bundle_sha256.as_deref().map(str::as_bytes));
        hash_u64(&mut h, self.checks_run.len() as u64);
        for c in &self.checks_run {
            hash_len_prefixed(&mut h, c.id.as_bytes());
            hash_u64(&mut h, c.cmd.len() as u64);
            for arg in &c.cmd {
                hash_len_prefixed(&mut h, arg.as_bytes());
            }
            hash_i32(&mut h, c.exit_code);
            hash_u64(&mut h, c.duration_ms);
            hash_opt_u64(&mut h, c.passed);
            hash_opt_u64(&mut h, c.failed);
            hash_opt_u64(&mut h, c.skipped);
            hash_opt_bytes(&mut h, c.log_url.as_deref().map(str::as_bytes));
        }
        hash_u64(&mut h, self.checks_skipped.len() as u64);
        for s in &self.checks_skipped {
            hash_len_prefixed(&mut h, s.id.as_bytes());
            hash_len_prefixed(&mut h, s.reason.as_bytes());
        }
        hash_u64(&mut h, self.exit_codes.len() as u64);
        for (k, v) in &self.exit_codes {
            hash_len_prefixed(&mut h, k.as_bytes());
            hash_i32(&mut h, *v);
        }
        hash_len_prefixed(&mut h, self.door_class.as_str().as_bytes());
        hash_u64(&mut h, self.touched_paths.len() as u64);
        for p in &self.touched_paths {
            hash_len_prefixed(&mut h, p.as_bytes());
        }
        hash_opt_bytes(&mut h, self.undo_ref.as_deref().map(str::as_bytes));
        match self.tape_seq_range {
            None => h.update(b"N\0"),
            Some(r) => {
                h.update(b"S\0");
                hash_u64(&mut h, r.start);
                hash_u64(&mut h, r.end);
            }
        }
        hex_encode(&h.finalize())
    }

    fn check_freshness(
        &self,
        now_epoch_secs: u64,
        max_age_secs: u64,
    ) -> Result<(), ProofRejectReason> {
        if max_age_secs == 0 {
            return Err(ProofRejectReason::Expired {
                verified_at: self.verified_at_epoch_secs,
                now: now_epoch_secs,
                max_age_secs: 0,
            });
        }
        if self.verified_at_epoch_secs
            > now_epoch_secs.saturating_add(MAX_PROOF_RECEIPT_CLOCK_SKEW_SECS)
        {
            return Err(ProofRejectReason::ClockSkew {
                verified_at: self.verified_at_epoch_secs,
                now: now_epoch_secs,
            });
        }
        if !is_timestamp_fresh(self.verified_at_epoch_secs, now_epoch_secs, max_age_secs) {
            return Err(ProofRejectReason::Expired {
                verified_at: self.verified_at_epoch_secs,
                now: now_epoch_secs,
                max_age_secs,
            });
        }
        Ok(())
    }

    /// Parses and strictly verifies a raw JSON receipt against `req` at `now_epoch_secs`.
    pub fn parse_and_verify(
        raw: &[u8],
        req: &ProofRequirement,
        now_epoch_secs: u64,
    ) -> Result<Self, ProofRejectReason> {
        if raw.len() as u64 > MAX_PROOF_RECEIPT_BYTES {
            return Err(ProofRejectReason::ReceiptTooLarge {
                bytes: raw.len() as u64,
                max_bytes: MAX_PROOF_RECEIPT_BYTES,
            });
        }
        let receipt: Self = serde_json::from_slice(raw)
            .map_err(|e| ProofRejectReason::CorruptJson(e.to_string()))?;
        receipt.verify(req, now_epoch_secs)?;
        Ok(receipt)
    }

    /// Verifies fail-closed that this receipt proves every required check in `req` passed cleanly
    /// on the exact same tree, suite, tool/env, and optional patch/bundle digests within TTL.
    pub fn verify(
        &self,
        req: &ProofRequirement,
        now_epoch_secs: u64,
    ) -> Result<(), ProofRejectReason> {
        let valid = req.validate()?;
        if self.schema_version != PROOF_RECEIPT_SCHEMA_VERSION {
            return Err(ProofRejectReason::UnsupportedSchema {
                found: self.schema_version,
                expected: PROOF_RECEIPT_SCHEMA_VERSION,
            });
        }
        if !is_valid_sha256_hex(&self.receipt_sha256)
            || self.receipt_sha256 != self.compute_integrity_sha256()
        {
            return Err(ProofRejectReason::IntegrityMismatch);
        }
        if !self.tree_digest.is_valid()
            || !is_valid_sha256_hex(&self.tree_sha256)
            || self.tree_sha256 != self.tree_digest.sha256
            || !self.tree_digest.matches_content(&req.tree_digest)
        {
            return Err(ProofRejectReason::TreeMismatch {
                expected: req.tree_digest.sha256.clone(),
                actual: self.tree_sha256.clone(),
            });
        }
        if req.require_clean_tree
            && (!self.tree_digest.is_valid_clean() || !req.tree_digest.is_valid_clean())
        {
            return Err(ProofRejectReason::DirtyTree);
        }
        if self.suite_name != valid.suite.name
            || !is_valid_sha256_hex(&self.suite_sha256)
            || self.suite_sha256 != valid.suite_sha256
        {
            return Err(ProofRejectReason::SuiteMismatch {
                expected: valid.suite_sha256,
                actual: self.suite_sha256.clone(),
            });
        }
        if !is_valid_sha256_hex(&self.tool_env_sha256)
            || self.tool_env_sha256 != req.tool_env.sha256
            || self.tool_names != req.tool_env.tool_names
            || self.env_keys != req.tool_env.env_keys
        {
            return Err(ProofRejectReason::ToolEnvMismatch {
                expected: req.tool_env.sha256.clone(),
                actual: self.tool_env_sha256.clone(),
            });
        }
        if self
            .patch_sha256
            .as_deref()
            .is_some_and(|h| !is_valid_sha256_hex(h))
            || self.patch_sha256 != req.patch_sha256
        {
            return Err(ProofRejectReason::ArtifactMismatch {
                field: "patch_sha256",
            });
        }
        if self
            .bundle_sha256
            .as_deref()
            .is_some_and(|h| !is_valid_sha256_hex(h))
            || self.bundle_sha256 != req.bundle_sha256
        {
            return Err(ProofRejectReason::ArtifactMismatch {
                field: "bundle_sha256",
            });
        }
        self.check_freshness(now_epoch_secs, req.max_age_secs)?;
        if let Some(range) = self.tape_seq_range {
            if range.start > range.end {
                return Err(ProofRejectReason::InvalidReceipt(
                    "tape_seq_range.start must be <= end".to_string(),
                ));
            }
        }
        self.verify_checks(&valid.suite)
    }

    fn verify_checks(&self, suite: &CheckSuiteSpec) -> Result<(), ProofRejectReason> {
        let required: BTreeMap<&str, &CheckSpec> =
            suite.checks.iter().map(|c| (c.id.as_str(), c)).collect();
        let mut seen_skipped = BTreeSet::new();
        for sk in &self.checks_skipped {
            let id = sk.id.trim();
            if id.is_empty() || sk.reason.trim().is_empty() {
                return Err(ProofRejectReason::InvalidReceipt(
                    "checks_skipped entries require non-empty id and reason".to_string(),
                ));
            }
            if !seen_skipped.insert(id) {
                return Err(ProofRejectReason::InvalidReceipt(format!(
                    "duplicate checks_skipped id '{id}'"
                )));
            }
            if required.contains_key(id) {
                return Err(ProofRejectReason::RequiredCheckSkipped {
                    check_id: id.to_string(),
                });
            }
        }

        if self.checks_run.is_empty() {
            return Err(ProofRejectReason::CheckSetMismatch(
                "checks_run is empty".to_string(),
            ));
        }
        let mut seen_run = BTreeSet::new();
        for rec in &self.checks_run {
            if !seen_run.insert(rec.id.as_str()) {
                return Err(ProofRejectReason::CheckSetMismatch(format!(
                    "duplicate checks_run id '{}'",
                    rec.id
                )));
            }
            if seen_skipped.contains(rec.id.trim()) {
                return Err(ProofRejectReason::RequiredCheckSkipped {
                    check_id: rec.id.clone(),
                });
            }
            let Some(spec) = required.get(rec.id.as_str()) else {
                return Err(ProofRejectReason::CheckSetMismatch(format!(
                    "unexpected check '{}' not in required suite",
                    rec.id
                )));
            };
            if rec.cmd != spec.argv {
                return Err(ProofRejectReason::CheckSetMismatch(format!(
                    "check '{}' recorded cmd does not match required argv",
                    rec.id
                )));
            }
            let failed = rec.failed.unwrap_or(0);
            if rec.exit_code != 0 || failed > 0 {
                return Err(ProofRejectReason::CheckFailed {
                    check_id: rec.id.clone(),
                    exit_code: rec.exit_code,
                    failed,
                });
            }
            match self.exit_codes.get(&rec.id) {
                Some(&0) => {}
                Some(&code) => {
                    return Err(ProofRejectReason::CheckFailed {
                        check_id: rec.id.clone(),
                        exit_code: code,
                        failed,
                    });
                }
                None => {
                    return Err(ProofRejectReason::CheckSetMismatch(format!(
                        "missing exit_codes entry for check '{}'",
                        rec.id
                    )));
                }
            }
        }
        for req_id in required.keys() {
            if !seen_run.contains(req_id) {
                return Err(ProofRejectReason::CheckSetMismatch(format!(
                    "missing required check '{req_id}'"
                )));
            }
        }
        if self.exit_codes.len() != seen_run.len() {
            return Err(ProofRejectReason::CheckSetMismatch(
                "exit_codes contains unexpected check entries".to_string(),
            ));
        }
        Ok(())
    }
}

/// Result of looking up a [`ProofReceipt`] in [`ProofReceiptStore`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProofLookup {
    Hit(Box<ProofReceipt>),
    Miss(ProofRejectReason),
}

/// Inputs for starting a two-phase workspace-bound proof lookup/record cycle.
#[derive(Clone, Debug)]
pub struct WorkspaceProofTarget<'a> {
    pub workspace: &'a Path,
    pub roots: &'a [&'a str],
    pub digest_options: TreeDigestOptions<'a>,
    pub base_cl: Option<u64>,
    pub workspace_dirty: bool,
    pub require_clean_tree: bool,
    pub suite: CheckSuiteSpec,
    pub tool_env: ToolEnvDigest,
    pub patch_sha256: Option<String>,
    pub bundle_sha256: Option<String>,
    pub max_age_secs: u64,
}

/// Pre-run snapshot held between [`ProofReceiptStore::begin_workspace_proof`] and
/// [`ProofReceiptStore::commit_workspace_proof`] so mid-run tree drift never mints a receipt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingProofRun {
    workspace: PathBuf,
    roots: Vec<String>,
    requirement: ProofRequirement,
}

impl PendingProofRun {
    pub fn requirement(&self) -> &ProofRequirement {
        &self.requirement
    }

    pub fn pre_tree(&self) -> &TreeDigest {
        &self.requirement.tree_digest
    }
}

/// Result of [`ProofReceiptStore::begin_workspace_proof`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProofBeginOutcome {
    Hit(Box<ProofReceipt>),
    Miss {
        reason: ProofRejectReason,
        pending: Option<Box<PendingProofRun>>,
    },
}

/// Summary returned by [`ProofReceiptStore::prune`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProofPruneReport {
    pub scanned: usize,
    pub kept: usize,
    pub removed_expired: usize,
    pub removed_corrupt: usize,
}

fn ensure_not_symlink_dir(path: &Path) -> Result<bool, ProofRejectReason> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_dir() => Ok(true),
        Ok(_) => Err(ProofRejectReason::UnsafeReceiptFile(format!(
            "{} is not a real directory (symlink or non-directory refused)",
            path.display()
        ))),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(ProofRejectReason::Io(format!(
            "failed stat {}: {e}",
            path.display()
        ))),
    }
}

fn read_receipt_bounded(path: &Path) -> Result<Option<ProofReceipt>, ProofRejectReason> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(ProofRejectReason::Io(format!(
                "failed stat {}: {e}",
                path.display()
            )));
        }
    };
    if !meta.file_type().is_file() {
        return Err(ProofRejectReason::UnsafeReceiptFile(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    if meta.len() > MAX_PROOF_RECEIPT_BYTES {
        return Err(ProofRejectReason::ReceiptTooLarge {
            bytes: meta.len(),
            max_bytes: MAX_PROOF_RECEIPT_BYTES,
        });
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use nix::fcntl::OFlag;
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits());
    }
    let file = match opts.open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(ProofRejectReason::UnsafeReceiptFile(format!(
                "failed opening {}: {e}",
                path.display()
            )));
        }
    };
    let fmeta = file
        .metadata()
        .map_err(|e| ProofRejectReason::Io(format!("failed fstat {}: {e}", path.display())))?;
    if !fmeta.file_type().is_file() {
        return Err(ProofRejectReason::UnsafeReceiptFile(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    if fmeta.len() > MAX_PROOF_RECEIPT_BYTES {
        return Err(ProofRejectReason::ReceiptTooLarge {
            bytes: fmeta.len(),
            max_bytes: MAX_PROOF_RECEIPT_BYTES,
        });
    }
    let mut buf = Vec::with_capacity(fmeta.len().min(MAX_PROOF_RECEIPT_BYTES) as usize);
    file.take(MAX_PROOF_RECEIPT_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| ProofRejectReason::Io(format!("failed reading {}: {e}", path.display())))?;
    if buf.len() as u64 > MAX_PROOF_RECEIPT_BYTES {
        return Err(ProofRejectReason::ReceiptTooLarge {
            bytes: buf.len() as u64,
            max_bytes: MAX_PROOF_RECEIPT_BYTES,
        });
    }
    let receipt: ProofReceipt = serde_json::from_slice(&buf)
        .map_err(|e| ProofRejectReason::CorruptJson(e.to_string()))?;
    Ok(Some(receipt))
}

fn is_shard_name(name: &str) -> bool {
    name.len() == 2 && name.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Content-addressed on-disk store for [`ProofReceipt`] files (`<root>/v1/<key[0..2]>/<key>.json`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProofReceiptStore {
    root: PathBuf,
}

impl ProofReceiptStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn ensure_disjoint_from_workspace(
        &self,
        workspace: &Path,
    ) -> Result<(), ProofRejectReason> {
        if paths_overlap_resolved(&self.root, workspace) {
            return Err(ProofRejectReason::CacheInsideWorkspace {
                cache_dir: self.root.clone(),
                workspace: workspace.to_path_buf(),
            });
        }
        Ok(())
    }

    pub fn receipt_path(&self, req: &ProofRequirement) -> Result<PathBuf, ProofRejectReason> {
        let key = req.cache_key()?;
        Ok(self
            .root
            .join(STORE_VERSION_DIR)
            .join(&key[..2])
            .join(format!("{key}.json")))
    }

    fn check_shard_dirs(&self, path: &Path) -> Result<bool, ProofRejectReason> {
        if !ensure_not_symlink_dir(&self.root)? {
            return Ok(false);
        }
        let v1 = self.root.join(STORE_VERSION_DIR);
        if !ensure_not_symlink_dir(&v1)? {
            return Ok(false);
        }
        let Some(shard) = path.parent() else {
            return Err(ProofRejectReason::UnsafeReceiptFile(
                "missing shard directory".to_string(),
            ));
        };
        ensure_not_symlink_dir(shard)
    }

    /// Looks up and strictly verifies a cached [`ProofReceipt`], returning [`ProofLookup::Miss`]
    /// on any absence, drift, corruption, symlink, size violation, or expiry.
    pub fn lookup(&self, req: &ProofRequirement, now_epoch_secs: u64) -> ProofLookup {
        if req.max_age_secs == 0 {
            return ProofLookup::Miss(ProofRejectReason::Expired {
                verified_at: 0,
                now: now_epoch_secs,
                max_age_secs: 0,
            });
        }
        let path = match self.receipt_path(req) {
            Ok(p) => p,
            Err(reason) => return ProofLookup::Miss(reason),
        };
        match self.check_shard_dirs(&path) {
            Ok(true) => {}
            Ok(false) => return ProofLookup::Miss(ProofRejectReason::NotFound),
            Err(reason) => return ProofLookup::Miss(reason),
        }
        let receipt = match read_receipt_bounded(&path) {
            Ok(Some(r)) => r,
            Ok(None) => return ProofLookup::Miss(ProofRejectReason::NotFound),
            Err(reason) => return ProofLookup::Miss(reason),
        };
        match receipt.verify(req, now_epoch_secs) {
            Ok(()) => ProofLookup::Hit(Box::new(receipt)),
            Err(reason) => ProofLookup::Miss(reason),
        }
    }

    /// Atomically persists `receipt` only after it passes [`ProofReceipt::verify`] against `req`.
    pub fn record(
        &self,
        req: &ProofRequirement,
        receipt: &ProofReceipt,
        now_epoch_secs: u64,
    ) -> Result<PathBuf, ProofRejectReason> {
        receipt.verify(req, now_epoch_secs)?;
        let path = self.receipt_path(req)?;
        let _ = self.check_shard_dirs(&path)?;
        let bytes = serde_json::to_vec_pretty(receipt)
            .map_err(|e| ProofRejectReason::Io(format!("failed serializing proof receipt: {e}")))?;
        if bytes.len() as u64 > MAX_PROOF_RECEIPT_BYTES {
            return Err(ProofRejectReason::ReceiptTooLarge {
                bytes: bytes.len() as u64,
                max_bytes: MAX_PROOF_RECEIPT_BYTES,
            });
        }
        write_atomic_bytes(&path, &bytes, "proof").map_err(ProofRejectReason::Io)?;
        Ok(path)
    }

    /// Scope-gated lookup for `[flywheel.*]` landing/promote lanes. Fails closed with
    /// [`ProofRejectReason::OutOfScope`] when `cfg` is disabled, `tasks` is empty, or any task is
    /// deleted or outside [`FlywheelConfig::is_task_in_scope`].
    pub fn lookup_for_tasks(
        &self,
        cfg: &FlywheelConfig,
        tasks: &[&Node],
        req: &ProofRequirement,
        now_epoch_secs: u64,
    ) -> ProofLookup {
        if !tasks_in_proof_scope(cfg, tasks) {
            return ProofLookup::Miss(ProofRejectReason::OutOfScope);
        }
        self.lookup(req, now_epoch_secs)
    }

    /// Scope-gated record for `[flywheel.*]` landing/promote lanes.
    pub fn record_for_tasks(
        &self,
        cfg: &FlywheelConfig,
        tasks: &[&Node],
        req: &ProofRequirement,
        receipt: &ProofReceipt,
        now_epoch_secs: u64,
    ) -> Result<PathBuf, ProofRejectReason> {
        if !tasks_in_proof_scope(cfg, tasks) {
            return Err(ProofRejectReason::OutOfScope);
        }
        self.record(req, receipt, now_epoch_secs)
    }

    /// Computes the pre-run workspace [`TreeDigest`] and checks for a valid matching receipt.
    pub fn begin_workspace_proof(
        &self,
        target: &WorkspaceProofTarget<'_>,
        now_epoch_secs: u64,
    ) -> ProofBeginOutcome {
        if let Err(reason) = self.ensure_disjoint_from_workspace(target.workspace) {
            return ProofBeginOutcome::Miss {
                reason,
                pending: None,
            };
        }
        if target.max_age_secs == 0 {
            return ProofBeginOutcome::Miss {
                reason: ProofRejectReason::Expired {
                    verified_at: 0,
                    now: now_epoch_secs,
                    max_age_secs: 0,
                },
                pending: None,
            };
        }
        if target.max_age_secs > MAX_PROOF_RECEIPT_MAX_AGE_SECS {
            return ProofBeginOutcome::Miss {
                reason: ProofRejectReason::InvalidRequirement(format!(
                    "max_age_secs {} exceeds ceiling {MAX_PROOF_RECEIPT_MAX_AGE_SECS}",
                    target.max_age_secs
                )),
                pending: None,
            };
        }
        let roots: &[&str] = if target.roots.is_empty() {
            DEFAULT_OSS_TREE_DIGEST_ROOTS
        } else {
            target.roots
        };
        let tree_digest = match compute_tree_digest_for_roots_with_options(
            target.workspace,
            roots,
            target.base_cl,
            target.workspace_dirty,
            &target.digest_options,
        ) {
            Ok(Some(td)) => td,
            Ok(None) => {
                return ProofBeginOutcome::Miss {
                    reason: ProofRejectReason::TreeUnavailable(
                        "workspace contains zero covered files".to_string(),
                    ),
                    pending: None,
                };
            }
            Err(e) => {
                return ProofBeginOutcome::Miss {
                    reason: ProofRejectReason::TreeUnavailable(e),
                    pending: None,
                };
            }
        };
        let requirement = ProofRequirement {
            tree_digest,
            suite: target.suite.clone(),
            tool_env: target.tool_env.clone(),
            patch_sha256: target.patch_sha256.clone(),
            bundle_sha256: target.bundle_sha256.clone(),
            max_age_secs: target.max_age_secs,
            require_clean_tree: target.require_clean_tree,
        };
        if let Err(reason) = requirement.validate() {
            return ProofBeginOutcome::Miss {
                reason,
                pending: None,
            };
        }
        match self.lookup(&requirement, now_epoch_secs) {
            ProofLookup::Hit(receipt) => ProofBeginOutcome::Hit(receipt),
            ProofLookup::Miss(reason) => ProofBeginOutcome::Miss {
                reason,
                pending: Some(Box::new(PendingProofRun {
                    workspace: target.workspace.to_path_buf(),
                    roots: roots.iter().map(|r| (*r).to_string()).collect(),
                    requirement,
                })),
            },
        }
    }

    /// Re-hashes the workspace after checks finish and persists a sealed [`ProofReceipt`] iff the
    /// tree is byte-identical to the pre-run snapshot and `outcome` passes strict verification.
    pub fn commit_workspace_proof(
        &self,
        pending: &PendingProofRun,
        digest_options: &TreeDigestOptions<'_>,
        outcome: ProofRunOutcome,
        now_epoch_secs: u64,
    ) -> Result<ProofReceipt, ProofRejectReason> {
        self.ensure_disjoint_from_workspace(&pending.workspace)?;
        let root_refs: Vec<&str> = pending.roots.iter().map(String::as_str).collect();
        let pre = &pending.requirement.tree_digest;
        let post = match compute_tree_digest_for_roots_with_options(
            &pending.workspace,
            &root_refs,
            pre.base_cl,
            pre.workspace_dirty,
            digest_options,
        ) {
            Ok(Some(td)) => td,
            Ok(None) => {
                return Err(ProofRejectReason::TreeUnavailable(
                    "workspace became empty during verification".to_string(),
                ));
            }
            Err(e) => return Err(ProofRejectReason::TreeUnavailable(e)),
        };
        if !pre.matches_content(&post) {
            return Err(ProofRejectReason::MidRunTreeDrift {
                before: pre.sha256.clone(),
                after: post.sha256,
            });
        }
        let receipt = ProofReceipt::build(&pending.requirement, outcome, now_epoch_secs)?;
        self.record(&pending.requirement, &receipt, now_epoch_secs)?;
        Ok(receipt)
    }

    /// Removes expired/clock-skewed (and optionally corrupt/oversized/symlinked) `.json` receipts
    /// under `<root>/v1/<shard>/`, pruning any emptied shard directories.
    pub fn prune(
        &self,
        now_epoch_secs: u64,
        max_age_secs: u64,
        remove_corrupt: bool,
    ) -> Result<ProofPruneReport, String> {
        let mut report = ProofPruneReport::default();
        if !ensure_not_symlink_dir(&self.root).map_err(|e| e.to_string())? {
            return Ok(report);
        }
        let v1 = self.root.join(STORE_VERSION_DIR);
        if !ensure_not_symlink_dir(&v1).map_err(|e| e.to_string())? {
            return Ok(report);
        }
        let shards = fs::read_dir(&v1)
            .map_err(|e| format!("failed reading {}: {e}", v1.display()))?;
        for shard_res in shards {
            let shard_entry =
                shard_res.map_err(|e| format!("failed reading entry in {}: {e}", v1.display()))?;
            let Some(name) = shard_entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if !is_shard_name(&name) {
                continue;
            }
            let shard_path = shard_entry.path();
            if !ensure_not_symlink_dir(&shard_path).unwrap_or(false) {
                continue;
            }
            let entries = fs::read_dir(&shard_path)
                .map_err(|e| format!("failed reading {}: {e}", shard_path.display()))?;
            for entry_res in entries {
                let entry = entry_res
                    .map_err(|e| format!("failed reading entry in {}: {e}", shard_path.display()))?;
                let Some(fname) = entry.file_name().to_str().map(str::to_string) else {
                    continue;
                };
                if !fname.ends_with(".json") {
                    continue;
                }
                let path = entry.path();
                report.scanned += 1;
                match read_receipt_bounded(&path) {
                    Ok(None) => {}
                    Ok(Some(r)) => {
                        let corrupt = r.schema_version != PROOF_RECEIPT_SCHEMA_VERSION
                            || !is_valid_sha256_hex(&r.receipt_sha256)
                            || r.receipt_sha256 != r.compute_integrity_sha256();
                        if corrupt {
                            if remove_corrupt && fs::remove_file(&path).is_ok() {
                                report.removed_corrupt += 1;
                            } else {
                                report.kept += 1;
                            }
                        } else if r.check_freshness(now_epoch_secs, max_age_secs).is_err() {
                            fs::remove_file(&path).map_err(|e| {
                                format!("failed removing expired receipt {}: {e}", path.display())
                            })?;
                            report.removed_expired += 1;
                        } else {
                            report.kept += 1;
                        }
                    }
                    Err(_) => {
                        let is_dir = fs::symlink_metadata(&path)
                            .is_ok_and(|m| m.file_type().is_dir());
                        if remove_corrupt && !is_dir && fs::remove_file(&path).is_ok() {
                            report.removed_corrupt += 1;
                        } else {
                            report.kept += 1;
                        }
                    }
                }
            }
            let _ = fs::remove_dir(&shard_path);
        }
        Ok(report)
    }
}

/// Returns `true` iff `cfg.enabled`, `tasks` is non-empty, and every task is live and matches
/// [`FlywheelConfig::is_task_in_scope`].
pub fn tasks_in_proof_scope(cfg: &FlywheelConfig, tasks: &[&Node]) -> bool {
    cfg.enabled
        && !tasks.is_empty()
        && tasks
            .iter()
            .all(|t| !t.deleted && cfg.is_task_in_scope(&t.tags, &t.body))
}

/// Active `[flywheel.verify]` proof-receipt cache policy resolved from [`FlywheelConfig`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProofCachePolicy {
    pub store: ProofReceiptStore,
    pub max_age_secs: u64,
    pub roots: Vec<String>,
    pub extra_env_keys: Vec<String>,
}

impl ProofCachePolicy {
    pub(crate) async fn begin_async(
        &self,
        workspace: PathBuf,
        suite: CheckSuiteSpec,
        base_cl: Option<u64>,
        workspace_dirty: bool,
        env_overrides: Vec<(String, String)>,
    ) -> ProofBeginOutcome {
        let policy = self.clone();
        match tokio::task::spawn_blocking(move || {
            let now = match current_epoch_secs() {
                Ok(n) => n,
                Err(reason) => {
                    return ProofBeginOutcome::Miss {
                        reason,
                        pending: None,
                    };
                }
            };
            let root_refs: Vec<&str> = policy.roots.iter().map(String::as_str).collect();
            let env_refs: Vec<&str> = policy.extra_env_keys.iter().map(String::as_str).collect();
            let ov_refs: Vec<(&str, &str)> = env_overrides
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            let tool_env = match ToolEnvSpec::capture_for_suite_with_roots(
                &workspace, &root_refs, &suite, &env_refs, &ov_refs,
            )
            .and_then(|s| s.digest())
            {
                Ok(d) => d,
                Err(e) => {
                    return ProofBeginOutcome::Miss {
                        reason: ProofRejectReason::InvalidRequirement(e),
                        pending: None,
                    };
                }
            };
            policy.store.begin_workspace_proof(
                &WorkspaceProofTarget {
                    workspace: &workspace,
                    roots: &root_refs,
                    digest_options: TreeDigestOptions::default(),
                    base_cl,
                    workspace_dirty,
                    require_clean_tree: false,
                    suite,
                    tool_env,
                    patch_sha256: None,
                    bundle_sha256: None,
                    max_age_secs: policy.max_age_secs,
                },
                now,
            )
        })
        .await
        {
            Ok(outcome) => outcome,
            Err(e) => ProofBeginOutcome::Miss {
                reason: ProofRejectReason::Io(format!("proof lookup task failed: {e}")),
                pending: None,
            },
        }
    }

    pub(crate) fn select_env_overrides(&self, env: &[(&str, String)]) -> Vec<(String, String)> {
        env.iter()
            .filter(|(k, _)| {
                DEFAULT_TOOL_ENV_KEYS.contains(k)
                    || self.extra_env_keys.iter().any(|ek| ek.trim() == *k)
            })
            .map(|(k, v)| ((*k).to_string(), v.clone()))
            .collect()
    }

    pub(crate) async fn commit_async(
        &self,
        pending: PendingProofRun,
        outcome: ProofRunOutcome,
    ) -> Result<ProofReceipt, ProofRejectReason> {
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || {
            let now = current_epoch_secs()?;
            store.commit_workspace_proof(&pending, &TreeDigestOptions::default(), outcome, now)
        })
        .await
        .map_err(|e| ProofRejectReason::Io(format!("proof record task failed: {e}")))?
    }
}

/// Resolves the active [`ProofCachePolicy`] from `cfg`, returning `None` when flywheel is
/// disabled, `receipt_cache_dir` is unset/empty, or `receipt_max_age_secs == 0`.
pub fn policy_from_config(cfg: &FlywheelConfig) -> Option<ProofCachePolicy> {
    if !cfg.enabled || cfg.verify.receipt_max_age_secs == 0 {
        return None;
    }
    let dir = cfg
        .verify
        .receipt_cache_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    Some(ProofCachePolicy {
        store: ProofReceiptStore::new(dir),
        max_age_secs: cfg.verify.receipt_max_age_secs,
        roots: cfg.verify.tree_digest_roots.clone(),
        extra_env_keys: cfg.verify.receipt_env_keys.clone(),
    })
}

/// Returns the `(ENV_PROOF_CACHE_DIR, ENV_PROOF_MAX_AGE_SECS)` pairs forwarded to scoped flywheel
/// verification subprocesses when [`policy_from_config`] is active.
pub fn proof_cache_env_from_config(cfg: &FlywheelConfig) -> Vec<(&'static str, String)> {
    let Some(policy) = policy_from_config(cfg) else {
        return Vec::new();
    };
    vec![
        (
            ENV_PROOF_CACHE_DIR,
            policy.store.root().display().to_string(),
        ),
        (ENV_PROOF_MAX_AGE_SECS, policy.max_age_secs.to_string()),
    ]
}

/// Strictly parses optional `(FLYWHEEL_PROOF_CACHE_DIR, FLYWHEEL_PROOF_MAX_AGE_SECS)` values.
/// Returns `Ok(None)` when `dir` is unset/empty or `max_age == 0`; rejects malformed or
/// out-of-range `max_age` fail-closed.
pub fn parse_proof_cache_from_env(
    dir: Option<&str>,
    max_age: Option<&str>,
) -> Result<Option<(PathBuf, u64)>, String> {
    let max_age_secs = match max_age.map(str::trim).filter(|s| !s.is_empty()) {
        None => DEFAULT_PROOF_RECEIPT_MAX_AGE_SECS,
        Some(raw) => raw.parse::<u64>().map_err(|e| {
            format!("invalid {ENV_PROOF_MAX_AGE_SECS} '{raw}': expected non-negative integer ({e})")
        })?,
    };
    if max_age_secs > MAX_PROOF_RECEIPT_MAX_AGE_SECS {
        return Err(format!(
            "invalid {ENV_PROOF_MAX_AGE_SECS} '{max_age_secs}': must be in 0..={MAX_PROOF_RECEIPT_MAX_AGE_SECS}"
        ));
    }
    let Some(dir_str) = dir.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if dir_str.contains('\0') {
        return Err(format!(
            "invalid {ENV_PROOF_CACHE_DIR}: must not contain NUL bytes"
        ));
    }
    if max_age_secs == 0 {
        return Ok(None);
    }
    Ok(Some((PathBuf::from(dir_str), max_age_secs)))
}
