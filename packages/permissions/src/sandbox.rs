//! Kernel-enforced OS shell sandbox for `ReadOnly` and `WriteScoped` execution.
//!
//! Supports:
//! - **macOS:** Apple Seatbelt (`/usr/bin/sandbox-exec -p <sbpl> -- ...`) with a
//!   `(deny default)` profile, canonicalized paths, and strictly escaped SBPL
//!   string literals.
//! - **Linux:** Native Landlock LSM (preferred; ruleset built pre-fork and
//!   enforced via `PR_SET_NO_NEW_PRIVS` + `landlock_restrict_self` in
//!   `pre_exec`) with a `bwrap` (bubblewrap) fallback when Landlock is
//!   unavailable, cannot enforce requested network isolation, or cannot carve
//!   out a nested `deny_read_paths` entry inside an allowed directory.
//!
//! Every restricted profile fails closed with [`SandboxError::Unavailable`] (or
//! a path/conflict error) rather than silently executing unsandboxed.
//!
//! # Kernel enforcement limits
//!
//! - **Landlock:** Allowlist-only (no negative carve-outs inside a granted
//!   subtree). `TRUNCATE` is enforced starting at ABI v3, TCP bind/connect at
//!   ABI v4, device `ioctl` at ABI v5, signal and abstract UNIX socket scoping
//!   at ABI v6, external pathname UNIX socket resolution at ABI v9, and UDP
//!   bind/connect/send at ABI v10. Metadata calls such as `stat`, `chdir`,
//!   `chmod`, and `utime` are outside Landlock's current LSM surface. On ABI
//!   4..=9 without `bwrap`, `allow_network: false` restricts TCP (not UDP),
//!   reported explicitly as [`NetworkIsolation::TcpOnly`]. On ABI 1..=3 without
//!   `bwrap`, `allow_network: false` fails closed with
//!   [`SandboxError::Unavailable`].
//! - **bubblewrap:** `--unshare-net` isolates network namespaces (including
//!   abstract UNIX sockets) but does not block pre-existing pathname UNIX
//!   sockets inside a bind-mounted `writable_root`. `--new-session` is omitted
//!   so callers can terminate the child via its process group; callers that
//!   attach a controlling PTY should isolate the session themselves.
//! - **System read roots:** Only explicit standard FHS subdirectories are
//!   granted (never blanket `/usr`, `/usr/local`, `/home`, or `/tmp`), so home
//!   directories and temporary directories are never implicitly exposed. Under
//!   Landlock, `/proc` is omitted unless explicitly listed by the caller; under
//!   `bwrap`, `/proc` is mounted only inside a private PID namespace.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fmt::{self, Write as _};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::time::{Duration, Instant};

#[cfg(any(target_os = "linux", target_os = "macos"))]
use impromptu_core::child::{ChildProcessGroup, ChildStdio};

/// Default credential and secret paths relative to a user's home directory.
const SENSITIVE_HOME_REL_PATHS: &[&str] = &[
    ".ssh",
    ".aws",
    ".gnupg",
    ".config/gh",
    ".kube",
    ".docker",
    ".netrc",
    ".git-credentials",
];

/// Maximum symlink hops followed while resolving a dangling `deny_read_paths` entry.
const MAX_SYMLINK_HOPS: usize = 16;

#[cfg(any(target_os = "linux", target_os = "macos"))]
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

#[cfg(any(target_os = "linux", target_os = "macos"))]
const PROBE_POLL_INTERVAL: Duration = Duration::from_millis(5);

#[cfg(any(target_os = "linux", target_os = "macos"))]
const SAFE_PROBE_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

/// Standard macOS system directories granted read/execute access under Seatbelt.
const MACOS_SYSTEM_READ_ROOTS: &[&str] = &[
    "/System",
    "/usr/bin",
    "/usr/sbin",
    "/usr/lib",
    "/usr/libexec",
    "/usr/share",
    "/usr/include",
    "/usr/local/bin",
    "/usr/local/sbin",
    "/usr/local/lib",
    "/usr/local/share",
    "/usr/local/include",
    "/usr/local/opt",
    "/usr/local/Cellar",
    "/opt/homebrew",
    "/bin",
    "/sbin",
    "/Library/Frameworks",
    "/Library/Apple",
    "/Library/Preferences/Logging",
    "/private/etc",
    "/etc",
    "/private/var/db/timezone",
    "/private/var/db/dyld",
    "/private/var/select",
];

/// Standard macOS device literals granted read access under Seatbelt.
const MACOS_READ_DEVICES: &[&str] = &[
    "/dev/null",
    "/dev/zero",
    "/dev/random",
    "/dev/urandom",
    "/dev/dtracehelper",
];

#[cfg(target_os = "macos")]
const SEATBELT_BIN: &str = "/usr/bin/sandbox-exec";

/// Standard Linux FHS subdirectories granted read/execute access.
///
/// Intentionally lists specific subdirectories instead of `/usr` or `/usr/local`
/// so user home trees hosted beneath `/usr/local` are never implicitly readable.
#[cfg(target_os = "linux")]
const LINUX_SYSTEM_READ_ROOTS: &[&str] = &[
    "/usr/bin",
    "/usr/sbin",
    "/usr/lib",
    "/usr/lib64",
    "/usr/lib32",
    "/usr/libx32",
    "/usr/libexec",
    "/usr/share",
    "/usr/include",
    "/usr/local/bin",
    "/usr/local/sbin",
    "/usr/local/lib",
    "/usr/local/lib64",
    "/usr/local/libexec",
    "/usr/local/share",
    "/usr/local/include",
    "/bin",
    "/sbin",
    "/lib",
    "/lib64",
    "/lib32",
    "/libx32",
    "/etc",
];

/// Linux character devices granted read-only access under Landlock.
#[cfg(target_os = "linux")]
const LINUX_READ_ONLY_DEVICES: &[&str] = &["/dev/zero", "/dev/full", "/dev/random", "/dev/urandom"];

/// Fixed system locations searched for `bwrap` (never untrusted `PATH`).
#[cfg(target_os = "linux")]
const BWRAP_CANDIDATE_PATHS: &[&str] = &[
    "/usr/bin/bwrap",
    "/bin/bwrap",
    "/usr/local/bin/bwrap",
    "/run/current-system/sw/bin/bwrap",
];

/// Fixed system locations searched for `true` during backend probes.
#[cfg(target_os = "linux")]
const TRUE_CANDIDATE_PATHS: &[&str] = &["/usr/bin/true", "/bin/true"];

/// Kernel-enforced execution boundary requested for a shell command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SandboxProfile {
    /// Denies all filesystem writes except `/dev/null`, allows read/execute on
    /// standard system roots and canonicalized `allowed_read_roots`, and denies
    /// network egress when `allow_network` is `false`.
    ReadOnly {
        allowed_read_roots: Vec<PathBuf>,
        allow_network: bool,
    },
    /// Allows read/execute on standard system roots and read/write/execute
    /// strictly inside canonicalized `writable_roots` (no implicit `/tmp`),
    /// blocks access to `deny_read_paths`, and denies network egress when
    /// `allow_network` is `false`.
    WriteScoped {
        writable_roots: Vec<PathBuf>,
        deny_read_paths: Vec<PathBuf>,
        allow_network: bool,
    },
    /// Explicit unconfined passthrough (Turbo mode).
    Unsandboxed,
}

impl SandboxProfile {
    /// Constructs a [`SandboxProfile::WriteScoped`] populated with
    /// [`sensitive_home_denylist`].
    pub fn write_scoped(writable_roots: Vec<PathBuf>, allow_network: bool) -> Self {
        Self::WriteScoped {
            writable_roots,
            deny_read_paths: sensitive_home_denylist(),
            allow_network,
        }
    }

    /// Returns `true` when this profile requires kernel-enforced confinement
    /// (`ReadOnly` or `WriteScoped`).
    pub const fn is_restricted(&self) -> bool {
        !matches!(self, Self::Unsandboxed)
    }
}

/// Degree of network egress isolation a [`SandboxBackend`] enforces when
/// `allow_network` is `false`.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum NetworkIsolation {
    /// No kernel network restriction is available.
    None,
    /// TCP bind and connect are denied (Landlock ABI 4..=9); UDP is unrestricted.
    TcpOnly,
    /// TCP and UDP bind/connect/send are denied, along with external abstract
    /// and pathname UNIX sockets (Landlock ABI 10+).
    TcpAndUdp,
    /// Full kernel network denial (Seatbelt `(deny network*)` or `bwrap --unshare-net`).
    Full,
}

/// Concrete OS sandbox backend detected on the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SandboxBackend {
    /// macOS Apple Seatbelt (`/usr/bin/sandbox-exec`).
    Seatbelt { bin: PathBuf },
    /// Native Linux Landlock LSM with its highest supported ABI version.
    Landlock { abi: u32 },
    /// Linux bubblewrap namespace/mount sandbox.
    Bwrap {
        bin: PathBuf,
        supports_unshare_net: bool,
        supports_unshare_pid: bool,
    },
    /// No usable kernel sandbox backend is available on this host.
    Unavailable { reason: String },
}

impl SandboxBackend {
    /// Returns `true` when this backend can enforce restricted profiles.
    pub const fn is_available(&self) -> bool {
        !matches!(self, Self::Unavailable { .. })
    }

    /// Returns the network isolation level enforced by this backend when
    /// `allow_network` is `false`.
    pub const fn network_isolation(&self) -> NetworkIsolation {
        match self {
            Self::Seatbelt { .. } => NetworkIsolation::Full,
            Self::Landlock { abi } if *abi >= 10 => NetworkIsolation::TcpAndUdp,
            Self::Landlock { abi } if *abi >= 4 => NetworkIsolation::TcpOnly,
            Self::Landlock { .. } => NetworkIsolation::None,
            Self::Bwrap {
                supports_unshare_net: true,
                ..
            } => NetworkIsolation::Full,
            Self::Bwrap {
                supports_unshare_net: false,
                ..
            } => NetworkIsolation::None,
            Self::Unavailable { .. } => NetworkIsolation::None,
        }
    }

    /// Short stable identifier for diagnostics and logging.
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Seatbelt { .. } => "seatbelt",
            Self::Landlock { .. } => "landlock",
            Self::Bwrap { .. } => "bwrap",
            Self::Unavailable { .. } => "unavailable",
        }
    }
}

/// Full runtime availability snapshot, including any secondary fallback backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SandboxAvailability {
    /// At least one kernel sandbox backend is usable.
    Available {
        /// Preferred backend returned by [`probe_available_backend`].
        backend: SandboxBackend,
        /// Optional secondary backend (e.g. `bwrap` alongside Landlock on Linux).
        fallback: Option<SandboxBackend>,
        /// Network isolation achieved by [`wrap_shell_command`] when
        /// `allow_network` is `false`.
        network_isolation: NetworkIsolation,
    },
    /// No kernel sandbox backend is usable; restricted profiles fail closed.
    Unavailable { reason: String },
}

impl SandboxAvailability {
    /// Returns `true` when at least one backend is available.
    pub const fn is_available(&self) -> bool {
        matches!(self, Self::Available { .. })
    }

    /// Returns the primary [`SandboxBackend`], or [`SandboxBackend::Unavailable`].
    pub fn primary_backend(&self) -> SandboxBackend {
        match self {
            Self::Available { backend, .. } => backend.clone(),
            Self::Unavailable { reason } => SandboxBackend::Unavailable {
                reason: reason.clone(),
            },
        }
    }

    /// Returns the network isolation level available for `allow_network: false`.
    pub const fn network_isolation(&self) -> NetworkIsolation {
        match self {
            Self::Available {
                network_isolation, ..
            } => *network_isolation,
            Self::Unavailable { .. } => NetworkIsolation::None,
        }
    }
}

/// Wire-serializable snapshot of [`SandboxAvailability`] exposed by
/// `permissions.sandbox_status` and `agents/sandbox_status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ShellSandboxStatus {
    pub available: bool,
    pub backend: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landlock_abi: Option<u32>,
    pub network_isolation: NetworkIsolation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl From<SandboxAvailability> for ShellSandboxStatus {
    fn from(availability: SandboxAvailability) -> Self {
        match availability {
            SandboxAvailability::Available {
                backend,
                fallback,
                network_isolation,
            } => {
                let landlock_abi = match &backend {
                    SandboxBackend::Landlock { abi } => Some(*abi),
                    _ => None,
                };
                Self {
                    available: true,
                    backend: backend.label().to_string(),
                    fallback: fallback.as_ref().map(|fb| fb.label().to_string()),
                    landlock_abi,
                    network_isolation,
                    reason: None,
                }
            }
            SandboxAvailability::Unavailable { reason } => {
                let backend = SandboxBackend::Unavailable {
                    reason: String::new(),
                }
                .label()
                .to_string();
                Self {
                    available: false,
                    backend,
                    fallback: None,
                    landlock_abi: None,
                    network_isolation: NetworkIsolation::None,
                    reason: Some(reason),
                }
            }
        }
    }
}

/// Typed failure returned when a sandboxed command cannot be safely prepared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SandboxError {
    /// No usable backend can enforce the requested profile on this host.
    Unavailable { reason: String },
    /// A supplied path was empty, non-UTF-8, contained NUL/control characters,
    /// contained disallowed traversal, or could not be canonicalized.
    InvalidPath { path: PathBuf, reason: String },
    /// A supplied program, argument, or profile option was invalid.
    InvalidArgument { reason: String },
    /// An allowed root or working directory equals or lies inside a denied path.
    ConflictingPath { allowed: PathBuf, denied: PathBuf },
    /// Preparing the kernel sandbox ruleset or command failed unexpectedly.
    SetupFailed { reason: String },
}

impl fmt::Display for SandboxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable { reason } => write!(f, "sandbox unavailable: {reason}"),
            Self::InvalidPath { path, reason } => {
                write!(f, "invalid sandbox path {}: {reason}", path.display())
            }
            Self::InvalidArgument { reason } => write!(f, "invalid sandbox argument: {reason}"),
            Self::ConflictingPath { allowed, denied } => write!(
                f,
                "sandbox path {} conflicts with denied path {}",
                allowed.display(),
                denied.display()
            ),
            Self::SetupFailed { reason } => write!(f, "sandbox setup failed: {reason}"),
        }
    }
}

impl std::error::Error for SandboxError {}

/// Returns the default sensitive credential paths under `$HOME`.
///
/// Returns an empty vector when `HOME` is unset, empty, or relative so relative
/// paths are never accidentally resolved against a command's working directory.
pub fn sensitive_home_denylist() -> Vec<PathBuf> {
    let Some(home) = std::env::var_os("HOME") else {
        return Vec::new();
    };
    let home_path = Path::new(&home);
    if home.is_empty() || !home_path.is_absolute() {
        return Vec::new();
    }
    sensitive_home_denylist_for(home_path)
}

/// Returns the default sensitive credential paths beneath an explicit `home` directory.
pub fn sensitive_home_denylist_for(home: &Path) -> Vec<PathBuf> {
    SENSITIVE_HOME_REL_PATHS
        .iter()
        .map(|rel| home.join(rel))
        .collect()
}

/// Probes and returns the preferred OS sandbox backend for this host.
///
/// On Linux, prefers native Landlock LSM (without spawning a subprocess) and
/// falls back to probing `bwrap` only when Landlock is unavailable. On macOS,
/// probes `/usr/bin/sandbox-exec`. On other platforms, returns
/// [`SandboxBackend::Unavailable`].
pub fn probe_available_backend() -> SandboxBackend {
    #[cfg(target_os = "linux")]
    {
        match probe_landlock() {
            Ok(abi) => SandboxBackend::Landlock { abi },
            Err(ll_reason) => match probe_bwrap() {
                Ok(bwrap) => bwrap,
                Err(bw_reason) => SandboxBackend::Unavailable {
                    reason: format!("landlock: {ll_reason}; bwrap: {bw_reason}"),
                },
            },
        }
    }
    #[cfg(target_os = "macos")]
    {
        match probe_seatbelt() {
            Ok(bin) => SandboxBackend::Seatbelt { bin },
            Err(reason) => SandboxBackend::Unavailable { reason },
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        SandboxBackend::Unavailable {
            reason: format!(
                "no OS shell sandbox backend is implemented for {}",
                std::env::consts::OS
            ),
        }
    }
}

/// Probes both the preferred backend and any secondary fallback backend.
pub fn probe_availability() -> SandboxAvailability {
    #[cfg(target_os = "linux")]
    {
        let bwrap = probe_bwrap();
        match probe_landlock() {
            Ok(abi) => {
                let backend = SandboxBackend::Landlock { abi };
                let fallback = bwrap.ok();
                let network_isolation = if abi < 10
                    && fallback
                        .as_ref()
                        .is_some_and(|fb| fb.network_isolation() == NetworkIsolation::Full)
                {
                    NetworkIsolation::Full
                } else {
                    backend.network_isolation()
                };
                SandboxAvailability::Available {
                    backend,
                    fallback,
                    network_isolation,
                }
            }
            Err(ll_reason) => match bwrap {
                Ok(backend) => {
                    let network_isolation = backend.network_isolation();
                    SandboxAvailability::Available {
                        backend,
                        fallback: None,
                        network_isolation,
                    }
                }
                Err(bw_reason) => SandboxAvailability::Unavailable {
                    reason: format!("landlock: {ll_reason}; bwrap: {bw_reason}"),
                },
            },
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        match probe_available_backend() {
            SandboxBackend::Unavailable { reason } => SandboxAvailability::Unavailable { reason },
            backend => {
                let network_isolation = backend.network_isolation();
                SandboxAvailability::Available {
                    backend,
                    fallback: None,
                    network_isolation,
                }
            }
        }
    }
}

/// Renders a deterministic macOS Seatbelt (SBPL) profile string for `profile`.
///
/// This function performs no filesystem I/O so profiles can be inspected and
/// tested on every platform. Callers must pass already-canonicalized absolute
/// UTF-8 paths without `..`, NUL, or control characters; [`wrap_shell_command`]
/// canonicalizes paths automatically before rendering.
pub fn render_seatbelt_profile(profile: &SandboxProfile) -> Result<String, SandboxError> {
    let resolved = match profile {
        SandboxProfile::Unsandboxed => {
            return Err(SandboxError::InvalidArgument {
                reason: "cannot render a Seatbelt profile for SandboxProfile::Unsandboxed".into(),
            });
        }
        SandboxProfile::ReadOnly {
            allowed_read_roots,
            allow_network,
        } => {
            let mut roots = BTreeSet::new();
            for raw in allowed_read_roots {
                roots.insert(validate_precanonical_abs_path(raw)?);
            }
            ResolvedProfile::ReadOnly {
                allowed_read_roots: collapse_nested_roots(roots),
                allow_network: *allow_network,
            }
        }
        SandboxProfile::WriteScoped {
            writable_roots,
            deny_read_paths,
            allow_network,
        } => {
            let mut roots = BTreeSet::new();
            for raw in writable_roots {
                roots.insert(validate_precanonical_abs_path(raw)?);
            }
            let mut denied = Vec::with_capacity(deny_read_paths.len());
            for raw in deny_read_paths {
                let clean = validate_precanonical_abs_path(raw)?;
                denied.push(ResolvedDenyPath {
                    canonical: clean.clone(),
                    lexical: clean,
                    exists: false,
                });
            }
            check_writable_deny_conflicts(&roots, &denied, None)?;
            ResolvedProfile::WriteScoped {
                writable_roots: collapse_nested_roots(roots),
                deny_read_paths: denied,
                allow_network: *allow_network,
            }
        }
    };
    render_seatbelt_resolved(&resolved)
}

/// Wraps `(program, args, cwd)` in the best available kernel sandbox enforcing
/// `profile`, returning a [`std::process::Command`] usable directly, via
/// `tokio::process::Command::from`, or via `impromptu_core::child::ChildProcessGroup`.
///
/// Fails closed with [`SandboxError::Unavailable`] when a restricted profile
/// cannot be enforced by any available backend on this host.
pub fn wrap_shell_command(
    profile: &SandboxProfile,
    program: &OsStr,
    args: &[OsString],
    cwd: &Path,
) -> Result<Command, SandboxError> {
    validate_command_inputs(program, args)?;
    let canonical_cwd = resolve_cwd(cwd)?;

    if matches!(profile, SandboxProfile::Unsandboxed) {
        return Ok(build_plain_command(program, args, &canonical_cwd));
    }

    let resolved = resolve_restricted_profile(profile, &canonical_cwd)?;

    #[cfg(target_os = "linux")]
    {
        wrap_linux_auto(&resolved, program, args, &canonical_cwd)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let backend = probe_available_backend();
        wrap_resolved_with_backend(&backend, &resolved, program, args, &canonical_cwd)
    }
}

/// Wraps `(program, args, cwd)` using an explicit [`SandboxBackend`] without
/// falling back to a secondary backend.
///
/// Useful when callers reuse a pre-probed backend or require a specific backend
/// in tests. [`SandboxProfile::Unsandboxed`] still bypasses sandboxing.
pub fn wrap_shell_command_with_backend(
    backend: &SandboxBackend,
    profile: &SandboxProfile,
    program: &OsStr,
    args: &[OsString],
    cwd: &Path,
) -> Result<Command, SandboxError> {
    validate_command_inputs(program, args)?;
    let canonical_cwd = resolve_cwd(cwd)?;

    if matches!(profile, SandboxProfile::Unsandboxed) {
        return Ok(build_plain_command(program, args, &canonical_cwd));
    }

    let resolved = resolve_restricted_profile(profile, &canonical_cwd)?;
    wrap_resolved_with_backend(backend, &resolved, program, args, &canonical_cwd)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedDenyPath {
    canonical: PathBuf,
    lexical: PathBuf,
    exists: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ResolvedProfile {
    ReadOnly {
        allowed_read_roots: Vec<PathBuf>,
        allow_network: bool,
    },
    WriteScoped {
        writable_roots: Vec<PathBuf>,
        deny_read_paths: Vec<ResolvedDenyPath>,
        allow_network: bool,
    },
}

impl ResolvedProfile {
    #[cfg(target_os = "linux")]
    const fn allow_network(&self) -> bool {
        match self {
            Self::ReadOnly { allow_network, .. } | Self::WriteScoped { allow_network, .. } => {
                *allow_network
            }
        }
    }
}

fn validate_command_inputs(program: &OsStr, args: &[OsString]) -> Result<(), SandboxError> {
    if program.is_empty() {
        return Err(SandboxError::InvalidArgument {
            reason: "program must not be empty".into(),
        });
    }
    if program.as_encoded_bytes().contains(&0) {
        return Err(SandboxError::InvalidArgument {
            reason: "program must not contain NUL bytes".into(),
        });
    }
    for (idx, arg) in args.iter().enumerate() {
        if arg.as_encoded_bytes().contains(&0) {
            return Err(SandboxError::InvalidArgument {
                reason: format!("argument {idx} must not contain NUL bytes"),
            });
        }
    }
    Ok(())
}

fn validate_path_chars(path: &Path) -> Result<&str, SandboxError> {
    if path.as_os_str().is_empty() {
        return Err(SandboxError::InvalidPath {
            path: path.to_path_buf(),
            reason: "path must not be empty".into(),
        });
    }
    let Some(text) = path.to_str() else {
        return Err(SandboxError::InvalidPath {
            path: path.to_path_buf(),
            reason: "path must be valid UTF-8".into(),
        });
    };
    if text
        .chars()
        .any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))
    {
        return Err(SandboxError::InvalidPath {
            path: path.to_path_buf(),
            reason: "path must not contain NUL or control characters".into(),
        });
    }
    Ok(text)
}

fn validate_precanonical_abs_path(path: &Path) -> Result<PathBuf, SandboxError> {
    validate_path_chars(path)?;
    if !path.is_absolute() {
        return Err(SandboxError::InvalidPath {
            path: path.to_path_buf(),
            reason: "path must be absolute".into(),
        });
    }
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                return Err(SandboxError::InvalidPath {
                    path: path.to_path_buf(),
                    reason: "path must not contain '..' components".into(),
                });
            }
            Component::CurDir => {}
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                clean.push(component.as_os_str());
            }
        }
    }
    Ok(clean)
}

fn normalize_abs_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if out
                    .components()
                    .next_back()
                    .is_some_and(|last| matches!(last, Component::Normal(_)))
                {
                    out.pop();
                }
            }
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                out.push(component.as_os_str());
            }
        }
    }
    out
}

fn resolve_existing_path(raw: &Path, base: Option<&Path>) -> Result<PathBuf, SandboxError> {
    validate_path_chars(raw)?;
    let joined = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        match base {
            Some(dir) => dir.join(raw),
            None => raw.to_path_buf(),
        }
    };
    let canonical = fs::canonicalize(&joined).map_err(|err| SandboxError::InvalidPath {
        path: raw.to_path_buf(),
        reason: format!("failed to canonicalize: {err}"),
    })?;
    validate_path_chars(&canonical)?;
    Ok(canonical)
}

fn resolve_cwd(cwd: &Path) -> Result<PathBuf, SandboxError> {
    let canonical = resolve_existing_path(cwd, None)?;
    if !canonical.is_dir() {
        return Err(SandboxError::InvalidPath {
            path: cwd.to_path_buf(),
            reason: "working directory is not a directory".into(),
        });
    }
    Ok(canonical)
}

/// Resolves a `deny_read_paths` entry, preserving non-existent entries by
/// canonicalizing their deepest existing ancestor (and following dangling
/// symlinks up to [`MAX_SYMLINK_HOPS`]) so absent sensitive paths like `~/.aws`
/// still participate in conflict checks and Seatbelt deny rules.
fn resolve_deny_path(raw: &Path, canonical_cwd: &Path) -> Result<ResolvedDenyPath, SandboxError> {
    validate_path_chars(raw)?;
    let joined = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        canonical_cwd.join(raw)
    };
    let lexical = normalize_abs_lexical(&joined);
    let mut candidate = joined;
    let mut hops = 0usize;

    loop {
        match fs::canonicalize(&candidate) {
            Ok(canonical) => {
                validate_path_chars(&canonical)?;
                return Ok(ResolvedDenyPath {
                    canonical,
                    lexical,
                    exists: true,
                });
            }
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) => {}
            Err(err) => {
                return Err(SandboxError::InvalidPath {
                    path: raw.to_path_buf(),
                    reason: format!("failed to resolve denied path: {err}"),
                });
            }
        }

        let mut cursor = candidate.clone();
        let mut tail: Vec<OsString> = Vec::new();

        candidate = loop {
            if let Ok(meta) = fs::symlink_metadata(&cursor) {
                if meta.file_type().is_symlink() {
                    hops += 1;
                    if hops > MAX_SYMLINK_HOPS {
                        return Err(SandboxError::InvalidPath {
                            path: raw.to_path_buf(),
                            reason: "too many symlink levels resolving denied path".into(),
                        });
                    }
                    let target =
                        fs::read_link(&cursor).map_err(|err| SandboxError::InvalidPath {
                            path: raw.to_path_buf(),
                            reason: format!("failed to read symlink in denied path: {err}"),
                        })?;
                    let mut next = if target.is_absolute() {
                        target
                    } else {
                        cursor.parent().unwrap_or(Path::new("/")).join(target)
                    };
                    for seg in tail.iter().rev() {
                        next.push(seg);
                    }
                    break next;
                }
                let mut resolved =
                    fs::canonicalize(&cursor).map_err(|err| SandboxError::InvalidPath {
                        path: raw.to_path_buf(),
                        reason: format!("failed to canonicalize denied path ancestor: {err}"),
                    })?;
                for seg in tail.iter().rev() {
                    resolved.push(seg);
                }
                let resolved = normalize_abs_lexical(&resolved);
                validate_path_chars(&resolved)?;
                return Ok(ResolvedDenyPath {
                    canonical: resolved,
                    lexical,
                    exists: false,
                });
            }
            let Some(seg) = cursor.components().next_back().and_then(|c| match c {
                Component::Normal(s) => Some(s.to_os_string()),
                Component::ParentDir => Some(OsString::from("..")),
                Component::CurDir | Component::RootDir | Component::Prefix(_) => None,
            }) else {
                return Err(SandboxError::InvalidPath {
                    path: raw.to_path_buf(),
                    reason: "denied path has no existing ancestor".into(),
                });
            };
            tail.push(seg);
            if !cursor.pop() {
                return Err(SandboxError::InvalidPath {
                    path: raw.to_path_buf(),
                    reason: "denied path has no existing ancestor".into(),
                });
            }
        };
    }
}

/// Drops paths already covered by an ancestor in `sorted`.
///
/// `Path::cmp` orders component-by-component, so every ancestor immediately
/// precedes all of its descendants.
fn collapse_nested_roots(sorted: BTreeSet<PathBuf>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::with_capacity(sorted.len());
    for path in sorted {
        if out.last().is_none_or(|prev| !path.starts_with(prev)) {
            out.push(path);
        }
    }
    out
}

fn check_writable_deny_conflicts(
    writable_roots: &BTreeSet<PathBuf>,
    deny_read_paths: &[ResolvedDenyPath],
    cwd: Option<&Path>,
) -> Result<(), SandboxError> {
    for deny in deny_read_paths {
        for root in writable_roots {
            if root.starts_with(&deny.canonical) {
                return Err(SandboxError::ConflictingPath {
                    allowed: root.clone(),
                    denied: deny.canonical.clone(),
                });
            }
        }
        if let Some(dir) = cwd {
            if dir.starts_with(&deny.canonical) {
                return Err(SandboxError::ConflictingPath {
                    allowed: dir.to_path_buf(),
                    denied: deny.canonical.clone(),
                });
            }
        }
    }
    Ok(())
}

fn resolve_restricted_profile(
    profile: &SandboxProfile,
    canonical_cwd: &Path,
) -> Result<ResolvedProfile, SandboxError> {
    match profile {
        SandboxProfile::ReadOnly {
            allowed_read_roots,
            allow_network,
        } => {
            let mut roots = BTreeSet::new();
            for raw in allowed_read_roots {
                roots.insert(resolve_existing_path(raw, Some(canonical_cwd))?);
            }
            Ok(ResolvedProfile::ReadOnly {
                allowed_read_roots: collapse_nested_roots(roots),
                allow_network: *allow_network,
            })
        }
        SandboxProfile::WriteScoped {
            writable_roots,
            deny_read_paths,
            allow_network,
        } => {
            let mut roots = BTreeSet::new();
            for raw in writable_roots {
                roots.insert(resolve_existing_path(raw, Some(canonical_cwd))?);
            }
            let mut denied = Vec::with_capacity(deny_read_paths.len());
            for raw in deny_read_paths {
                denied.push(resolve_deny_path(raw, canonical_cwd)?);
            }
            denied.sort_by(|a, b| {
                a.canonical
                    .cmp(&b.canonical)
                    .then(a.lexical.cmp(&b.lexical))
            });
            denied.dedup();
            check_writable_deny_conflicts(&roots, &denied, Some(canonical_cwd))?;
            Ok(ResolvedProfile::WriteScoped {
                writable_roots: collapse_nested_roots(roots),
                deny_read_paths: denied,
                allow_network: *allow_network,
            })
        }
        SandboxProfile::Unsandboxed => Err(SandboxError::InvalidArgument {
            reason: "expected a restricted sandbox profile".into(),
        }),
    }
}

fn build_plain_command(program: &OsStr, args: &[OsString], cwd: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.args(args);
    cmd.current_dir(cwd);
    cmd
}

fn wrap_resolved_with_backend(
    backend: &SandboxBackend,
    profile: &ResolvedProfile,
    program: &OsStr,
    args: &[OsString],
    cwd: &Path,
) -> Result<Command, SandboxError> {
    match backend {
        SandboxBackend::Unavailable { reason } => Err(SandboxError::Unavailable {
            reason: reason.clone(),
        }),
        SandboxBackend::Seatbelt { bin } => {
            #[cfg(target_os = "macos")]
            {
                let sbpl = render_seatbelt_resolved(profile)?;
                Ok(build_seatbelt_command(bin, &sbpl, program, args, cwd))
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = (bin, profile, program, args, cwd);
                Err(SandboxError::Unavailable {
                    reason: "Seatbelt backend is only supported on macOS".into(),
                })
            }
        }
        SandboxBackend::Landlock { abi } => {
            #[cfg(target_os = "linux")]
            {
                wrap_with_landlock(*abi, profile, program, args, cwd)
            }
            #[cfg(not(target_os = "linux"))]
            {
                let _ = (abi, profile, program, args, cwd);
                Err(SandboxError::Unavailable {
                    reason: "Landlock backend is only supported on Linux".into(),
                })
            }
        }
        SandboxBackend::Bwrap {
            bin,
            supports_unshare_net,
            supports_unshare_pid,
        } => {
            #[cfg(target_os = "linux")]
            {
                wrap_with_bwrap(
                    BwrapSpec {
                        bin,
                        supports_unshare_net: *supports_unshare_net,
                        supports_unshare_pid: *supports_unshare_pid,
                    },
                    profile,
                    program,
                    args,
                    cwd,
                )
            }
            #[cfg(not(target_os = "linux"))]
            {
                let _ = (
                    bin,
                    supports_unshare_net,
                    supports_unshare_pid,
                    profile,
                    program,
                    args,
                    cwd,
                );
                Err(SandboxError::Unavailable {
                    reason: "bwrap backend is only supported on Linux".into(),
                })
            }
        }
    }
}

/// Quotes and escapes a validated path as a Seatbelt SBPL double-quoted string literal.
fn quote_sbpl_path(path: &Path) -> Result<String, SandboxError> {
    let raw = validate_path_chars(path)?;
    let trimmed = if raw.len() > 1 {
        raw.trim_end_matches('/')
    } else {
        raw
    };
    let text = if trimmed.is_empty() { "/" } else { trimmed };
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            other => out.push(other),
        }
    }
    out.push('"');
    Ok(out)
}

fn render_seatbelt_resolved(profile: &ResolvedProfile) -> Result<String, SandboxError> {
    let mut sbpl = String::with_capacity(2048);
    sbpl.push_str("(version 1)\n");
    sbpl.push_str("(deny default)\n");
    sbpl.push_str("(allow process-fork)\n");
    sbpl.push_str("(allow process-info* (target same-sandbox))\n");
    sbpl.push_str("(allow signal (target self) (target same-sandbox))\n");
    sbpl.push_str("(allow sysctl-read)\n");
    sbpl.push_str("(allow file-read-metadata)\n");
    sbpl.push_str(
        "(allow ipc-posix-shm-read-data (ipc-posix-name \"apple.shm.notification_center\"))\n",
    );
    sbpl.push_str(
        "(allow mach-lookup (global-name \"com.apple.system.logger\") \
         (global-name \"com.apple.system.notification_center\"))\n",
    );

    for root in MACOS_SYSTEM_READ_ROOTS {
        let quoted = quote_sbpl_path(Path::new(root))?;
        let _ = writeln!(sbpl, "(allow file-read* (subpath {quoted}))");
        let _ = writeln!(
            sbpl,
            "(allow process-exec file-map-executable (subpath {quoted}))"
        );
    }
    for dev in MACOS_READ_DEVICES {
        let quoted = quote_sbpl_path(Path::new(dev))?;
        let _ = writeln!(sbpl, "(allow file-read* (literal {quoted}))");
    }
    sbpl.push_str("(allow file-read* (subpath \"/dev/fd\"))\n");
    sbpl.push_str("(allow file-write* (literal \"/dev/null\"))\n");

    let allow_network = match profile {
        ResolvedProfile::ReadOnly {
            allowed_read_roots,
            allow_network,
        } => {
            for root in allowed_read_roots {
                let quoted = quote_sbpl_path(root)?;
                let _ = writeln!(sbpl, "(allow file-read* (subpath {quoted}))");
                let _ = writeln!(
                    sbpl,
                    "(allow process-exec file-map-executable (subpath {quoted}))"
                );
            }
            *allow_network
        }
        ResolvedProfile::WriteScoped {
            writable_roots,
            deny_read_paths,
            allow_network,
        } => {
            for root in writable_roots {
                let quoted = quote_sbpl_path(root)?;
                let _ = writeln!(sbpl, "(allow file-read* (subpath {quoted}))");
                let _ = writeln!(sbpl, "(allow file-write* (subpath {quoted}))");
                let _ = writeln!(
                    sbpl,
                    "(allow process-exec file-map-executable (subpath {quoted}))"
                );
            }
            // Emit explicit deny rules after every allow rule (including
            // `file-read-metadata` to match the earlier specific operation).
            let mut deny_set = BTreeSet::new();
            for deny in deny_read_paths {
                let _ = deny.exists;
                deny_set.insert(&deny.canonical);
                deny_set.insert(&deny.lexical);
            }
            for deny_path in deny_set {
                let quoted = quote_sbpl_path(deny_path)?;
                let _ = writeln!(
                    sbpl,
                    "(deny file-read* file-read-metadata file-write* process-exec \
                     file-map-executable (subpath {quoted}))"
                );
            }
            *allow_network
        }
    };

    if allow_network {
        sbpl.push_str("(allow network*)\n");
        sbpl.push_str(
            "(allow mach-lookup \
             (global-name \"com.apple.system.opendirectoryd.libinfo\") \
             (global-name \"com.apple.SystemConfiguration.configd\") \
             (global-name \"com.apple.dnssd.service\") \
             (global-name \"com.apple.trustd.agent\"))\n",
        );
    } else {
        sbpl.push_str("(deny network*)\n");
    }

    Ok(sbpl)
}

#[cfg(any(target_os = "macos", test))]
fn build_seatbelt_command(
    bin: &Path,
    sbpl: &str,
    program: &OsStr,
    args: &[OsString],
    cwd: &Path,
) -> Command {
    let mut cmd = Command::new(bin);
    cmd.arg("-p").arg(sbpl).arg("--").arg(program).args(args);
    cmd.current_dir(cwd);
    cmd
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111) != 0)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn run_bounded_probe(mut cmd: Command, timeout: Duration) -> Result<(), String> {
    cmd.env_clear();
    cmd.env("PATH", SAFE_PROBE_PATH);
    let mut group = ChildProcessGroup::spawn_with_stdio(
        cmd,
        true,
        Some(ChildStdio::Null),
        Some(ChildStdio::Null),
        Some(ChildStdio::Null),
    )
    .map_err(|err| format!("failed to spawn probe: {err}"))?;

    let deadline = Instant::now() + timeout;
    loop {
        match group.try_wait() {
            Ok(Some(status)) => {
                group.disarm();
                return if status.success() {
                    Ok(())
                } else {
                    Err(format!("probe exited with {status}"))
                };
            }
            Ok(None) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    group.kill_group();
                    let _ = group.wait();
                    return Err(format!("probe timed out after {} ms", timeout.as_millis()));
                }
                std::thread::sleep(remaining.min(PROBE_POLL_INTERVAL));
            }
            Err(err) => {
                group.kill_group();
                let _ = group.wait();
                return Err(format!("failed waiting on probe: {err}"));
            }
        }
    }
}

#[cfg(target_os = "macos")]
fn probe_seatbelt() -> Result<PathBuf, String> {
    let bin = PathBuf::from(SEATBELT_BIN);
    if !is_executable_file(&bin) {
        return Err(format!("{SEATBELT_BIN} is missing or not executable"));
    }
    let true_bin = Path::new("/usr/bin/true");
    if !is_executable_file(true_bin) {
        return Err("/usr/bin/true is missing or not executable".into());
    }
    let sbpl = render_seatbelt_profile(&SandboxProfile::ReadOnly {
        allowed_read_roots: Vec::new(),
        allow_network: false,
    })
    .map_err(|err| err.to_string())?;
    let cmd = build_seatbelt_command(&bin, &sbpl, true_bin.as_os_str(), &[], Path::new("/"));
    run_bounded_probe(cmd, PROBE_TIMEOUT).map_err(|err| format!("seatbelt {err}"))?;
    Ok(bin)
}

#[cfg(target_os = "linux")]
struct LinuxSystemMounts {
    /// Canonical existing directories to grant read/execute access.
    dirs: Vec<PathBuf>,
    /// `(link_path, canonical_target)` pairs for merged-`/usr` symlinks like `/bin -> /usr/bin`.
    symlinks: Vec<(PathBuf, PathBuf)>,
}

/// Direct `/usr` subdirectories excluded from automatic read-only system-mount
/// discovery so user home trees (for example beneath `/usr/local` or `/usr/home`)
/// and scratch directories are never implicitly exposed. Standard `/usr/local/*`
/// FHS directories remain explicitly enumerated in [`LINUX_SYSTEM_READ_ROOTS`].
#[cfg(target_os = "linux")]
const LINUX_EXCLUDED_USR_SUBDIRS: &[&str] = &["local", "home", "tmp"];

#[cfg(target_os = "linux")]
fn is_eligible_extra_usr_dir(
    entry_name: &OsStr,
    canonical: &Path,
    mode: u32,
    canonical_home: Option<&Path>,
) -> bool {
    let Some(name) = entry_name.to_str() else {
        return false;
    };
    if name.starts_with('.') || LINUX_EXCLUDED_USR_SUBDIRS.contains(&name) {
        return false;
    }
    let Ok(rel) = canonical.strip_prefix(Path::new("/usr")) else {
        return false;
    };
    let Some(first) = rel.components().next().and_then(|c| c.as_os_str().to_str()) else {
        return false;
    };
    if first.starts_with('.') || LINUX_EXCLUDED_USR_SUBDIRS.contains(&first) {
        return false;
    }
    // Only admit world-readable, traversable, non-world-writable system trees
    // (such as alternate runtime/toolchain prefixes hosting coreutils or ld.so).
    if (mode & 0o005) != 0o005 || (mode & 0o002) != 0 {
        return false;
    }
    if let Some(home) = canonical_home {
        if canonical.starts_with(home) || home.starts_with(canonical) {
            return false;
        }
    }
    true
}

#[cfg(target_os = "linux")]
fn collect_linux_system_mounts() -> LinuxSystemMounts {
    use std::os::unix::fs::PermissionsExt;

    let mut dirs = BTreeSet::new();
    let mut symlinks = BTreeSet::new();
    for raw in LINUX_SYSTEM_READ_ROOTS {
        let path = Path::new(raw);
        let Ok(meta) = fs::symlink_metadata(path) else {
            continue;
        };
        let Ok(canonical) = fs::canonicalize(path) else {
            continue;
        };
        if !canonical.is_dir() {
            continue;
        }
        dirs.insert(canonical.clone());
        if meta.file_type().is_symlink() && canonical != path {
            symlinks.insert((path.to_path_buf(), canonical));
        }
    }

    // Also include other direct, public, read-only subdirectories of `/usr`
    // (excluding `local`, `home`, `tmp`, and anything overlapping `$HOME`) so
    // distributions and hermetic containers whose `/bin/*` utilities or ELF
    // dynamic linkers live under a sibling `/usr/<runtime>` prefix can execute
    // without ever exposing `/usr/local` home trees.
    let canonical_home = std::env::var_os("HOME").and_then(|raw| {
        let p = PathBuf::from(raw);
        if !p.is_absolute() {
            return None;
        }
        fs::canonicalize(&p).ok().or(Some(p))
    });
    if let Ok(entries) = fs::read_dir("/usr") {
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            let Ok(canonical) = fs::canonicalize(&path) else {
                continue;
            };
            let Ok(target_meta) = fs::metadata(&canonical) else {
                continue;
            };
            if !target_meta.is_dir()
                || !is_eligible_extra_usr_dir(
                    &entry.file_name(),
                    &canonical,
                    target_meta.permissions().mode(),
                    canonical_home.as_deref(),
                )
            {
                continue;
            }
            dirs.insert(canonical.clone());
            if meta.file_type().is_symlink() && canonical != path {
                symlinks.insert((path, canonical));
            }
        }
    }

    LinuxSystemMounts {
        dirs: collapse_nested_roots(dirs),
        symlinks: symlinks.into_iter().collect(),
    }
}

#[cfg(target_os = "linux")]
fn wrap_linux_auto(
    profile: &ResolvedProfile,
    program: &OsStr,
    args: &[OsString],
    cwd: &Path,
) -> Result<Command, SandboxError> {
    let mut bwrap_probe: Option<Result<SandboxBackend, String>> = None;
    let mut get_bwrap = || bwrap_probe.get_or_insert_with(probe_bwrap).clone();

    match probe_landlock() {
        Ok(abi) => {
            // On Landlock ABI < 10, UDP is not restricted by Landlock; prefer
            // `bwrap --unshare-net` when available for full network isolation.
            if !profile.allow_network() && abi < 10 {
                if let Ok(bwrap) = get_bwrap() {
                    if bwrap.network_isolation() == NetworkIsolation::Full {
                        if let Ok(cmd) =
                            wrap_resolved_with_backend(&bwrap, profile, program, args, cwd)
                        {
                            return Ok(cmd);
                        }
                    }
                }
            }
            let landlock = SandboxBackend::Landlock { abi };
            match wrap_resolved_with_backend(&landlock, profile, program, args, cwd) {
                Ok(cmd) => Ok(cmd),
                Err(SandboxError::Unavailable { reason: ll_reason }) => {
                    try_bwrap_fallback(get_bwrap(), &ll_reason, profile, program, args, cwd)
                }
                Err(other) => Err(other),
            }
        }
        Err(ll_reason) => try_bwrap_fallback(get_bwrap(), &ll_reason, profile, program, args, cwd),
    }
}

#[cfg(target_os = "linux")]
fn try_bwrap_fallback(
    bwrap_probe: Result<SandboxBackend, String>,
    landlock_reason: &str,
    profile: &ResolvedProfile,
    program: &OsStr,
    args: &[OsString],
    cwd: &Path,
) -> Result<Command, SandboxError> {
    match bwrap_probe {
        Ok(bwrap) => match wrap_resolved_with_backend(&bwrap, profile, program, args, cwd) {
            Ok(cmd) => Ok(cmd),
            Err(SandboxError::Unavailable { reason: bw_reason }) => {
                Err(SandboxError::Unavailable {
                    reason: format!("landlock: {landlock_reason}; bwrap: {bw_reason}"),
                })
            }
            Err(other) => Err(other),
        },
        Err(bw_reason) => Err(SandboxError::Unavailable {
            reason: format!("landlock: {landlock_reason}; bwrap: {bw_reason}"),
        }),
    }
}

#[cfg(target_os = "linux")]
fn probe_landlock() -> Result<u32, String> {
    let abi = landlock_sys::query_abi()?;
    let attr = landlock_sys::ruleset_attr_for(abi, false);
    let _fd = landlock_sys::create_ruleset(&attr, abi).map_err(|err| err.to_string())?;
    Ok(abi)
}

#[cfg(target_os = "linux")]
fn wrap_with_landlock(
    abi: u32,
    profile: &ResolvedProfile,
    program: &OsStr,
    args: &[OsString],
    cwd: &Path,
) -> Result<Command, SandboxError> {
    if abi == 0 {
        return Err(SandboxError::Unavailable {
            reason: "invalid Landlock ABI version 0".into(),
        });
    }
    let allow_network = profile.allow_network();
    if !allow_network && abi < 4 {
        return Err(SandboxError::Unavailable {
            reason: format!(
                "Landlock ABI v{abi} cannot restrict network egress (requires ABI v4+ or bwrap)"
            ),
        });
    }

    let system = collect_linux_system_mounts();
    let mut granted_devices = Vec::with_capacity(LINUX_READ_ONLY_DEVICES.len() + 1);
    let dev_null = Path::new("/dev/null");
    if let Ok(canon) = fs::canonicalize(dev_null) {
        granted_devices.push((canon, true));
    }
    for dev in LINUX_READ_ONLY_DEVICES {
        if let Ok(canon) = fs::canonicalize(dev) {
            granted_devices.push((canon, false));
        }
    }

    // Landlock is strictly allowlist-based and cannot carve out a deny hole
    // inside any granted path hierarchy. Fail closed so `wrap_shell_command`
    // can fall back to `bwrap` or return `Unavailable`.
    if let ResolvedProfile::WriteScoped {
        writable_roots,
        deny_read_paths,
        ..
    } = profile
    {
        for deny in deny_read_paths {
            let granted = writable_roots
                .iter()
                .chain(system.dirs.iter())
                .chain(granted_devices.iter().map(|(p, _)| p));
            for root in granted {
                if deny.canonical.starts_with(root) || root.starts_with(&deny.canonical) {
                    return Err(SandboxError::Unavailable {
                        reason: format!(
                            "Landlock cannot exclude denied path {} from granted root {}",
                            deny.canonical.display(),
                            root.display()
                        ),
                    });
                }
            }
        }
    }

    let attr = landlock_sys::ruleset_attr_for(abi, allow_network);
    let ruleset_fd = landlock_sys::create_ruleset(&attr, abi)?;
    let read_exec = landlock_sys::read_exec_access(attr.handled_access_fs);
    let read_only_file = landlock_sys::read_file_access(attr.handled_access_fs);
    let dev_null_access = landlock_sys::dev_null_access(attr.handled_access_fs);

    for dir in &system.dirs {
        landlock_sys::add_path_beneath(&ruleset_fd, dir, read_exec)?;
    }
    for (dev, writable) in &granted_devices {
        let access = if *writable {
            dev_null_access
        } else {
            read_only_file
        };
        landlock_sys::add_path_beneath(&ruleset_fd, dev, access)?;
    }

    match profile {
        ResolvedProfile::ReadOnly {
            allowed_read_roots, ..
        } => {
            for root in allowed_read_roots {
                landlock_sys::add_path_beneath(&ruleset_fd, root, read_exec)?;
            }
        }
        ResolvedProfile::WriteScoped { writable_roots, .. } => {
            let read_write = landlock_sys::read_write_access(attr.handled_access_fs);
            for root in writable_roots {
                landlock_sys::add_path_beneath(&ruleset_fd, root, read_write)?;
            }
        }
    }

    let mut cmd = build_plain_command(program, args, cwd);
    landlock_sys::attach_pre_exec(&mut cmd, ruleset_fd);
    Ok(cmd)
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy)]
struct BwrapSpec<'a> {
    bin: &'a Path,
    supports_unshare_net: bool,
    supports_unshare_pid: bool,
}

#[cfg(target_os = "linux")]
fn probe_bwrap() -> Result<SandboxBackend, String> {
    let Some(bin) = BWRAP_CANDIDATE_PATHS
        .iter()
        .map(PathBuf::from)
        .find(|p| is_executable_file(p))
    else {
        return Err("bwrap not found in standard system paths".into());
    };
    let Some(true_bin) = TRUE_CANDIDATE_PATHS
        .iter()
        .map(Path::new)
        .find(|p| is_executable_file(p))
    else {
        return Err("true binary not found in standard system paths".into());
    };

    let probe_profile = ResolvedProfile::ReadOnly {
        allowed_read_roots: Vec::new(),
        allow_network: false,
    };
    let probe_profile_net = ResolvedProfile::ReadOnly {
        allowed_read_roots: Vec::new(),
        allow_network: true,
    };
    let deadline = Instant::now() + PROBE_TIMEOUT;
    let mut last_err = String::from("probe deadline exceeded");

    for (unshare_net, unshare_pid) in [(true, true), (true, false), (false, true), (false, false)] {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining < Duration::from_millis(50) {
            break;
        }
        let spec = BwrapSpec {
            bin: &bin,
            supports_unshare_net: unshare_net,
            supports_unshare_pid: unshare_pid,
        };
        let profile = if unshare_net {
            &probe_profile
        } else {
            &probe_profile_net
        };
        let cmd = match wrap_with_bwrap(spec, profile, true_bin.as_os_str(), &[], Path::new("/")) {
            Ok(cmd) => cmd,
            Err(err) => {
                last_err = err.to_string();
                continue;
            }
        };
        match run_bounded_probe(cmd, remaining) {
            Ok(()) => {
                return Ok(SandboxBackend::Bwrap {
                    bin,
                    supports_unshare_net: unshare_net,
                    supports_unshare_pid: unshare_pid,
                });
            }
            Err(err) => last_err = err,
        }
    }
    Err(last_err)
}

#[cfg(target_os = "linux")]
fn wrap_with_bwrap(
    spec: BwrapSpec<'_>,
    profile: &ResolvedProfile,
    program: &OsStr,
    args: &[OsString],
    cwd: &Path,
) -> Result<Command, SandboxError> {
    let allow_network = profile.allow_network();
    if !allow_network && !spec.supports_unshare_net {
        return Err(SandboxError::Unavailable {
            reason: "bwrap cannot create an isolated network namespace (--unshare-net)".into(),
        });
    }

    let root_path = Path::new("/");
    let (user_roots, user_writable, deny_paths) = match profile {
        ResolvedProfile::ReadOnly {
            allowed_read_roots, ..
        } => (allowed_read_roots.as_slice(), false, &[][..]),
        ResolvedProfile::WriteScoped {
            writable_roots,
            deny_read_paths,
            ..
        } => (writable_roots.as_slice(), true, deny_read_paths.as_slice()),
    };
    let mounts_full_root = user_roots.iter().any(|r| r == root_path);

    let mut cmd = Command::new(spec.bin);
    cmd.args(["--unshare-user-try", "--unshare-ipc", "--unshare-uts"]);
    if spec.supports_unshare_pid {
        cmd.arg("--unshare-pid");
    }
    if !allow_network {
        cmd.arg("--unshare-net");
    }

    let mut mounted_roots: Vec<PathBuf> = Vec::new();
    if !mounts_full_root {
        let system = collect_linux_system_mounts();
        for dir in &system.dirs {
            cmd.arg("--ro-bind").arg(dir).arg(dir);
            mounted_roots.push(dir.clone());
        }
        for (link, target) in &system.symlinks {
            cmd.arg("--symlink").arg(target).arg(link);
        }
    }

    let bind_flag = if user_writable { "--bind" } else { "--ro-bind" };
    for root in user_roots {
        cmd.arg(bind_flag).arg(root).arg(root);
        mounted_roots.push(root.clone());
    }

    // Mount minimal `/dev` and remount its tmpfs read-only so `/dev/null`
    // stays writable as a character device while `/dev` and `/dev/shm` cannot
    // hold newly created files.
    cmd.args(["--dev", "/dev", "--remount-ro", "/dev"]);
    mounted_roots.push(PathBuf::from("/dev"));
    if spec.supports_unshare_pid {
        cmd.args(["--proc", "/proc"]);
        mounted_roots.push(PathBuf::from("/proc"));
    }

    // Mask denied paths that overlap any mounted root after all allows.
    let mut masked_dirs: Vec<PathBuf> = Vec::new();
    for deny in deny_paths {
        let target = &deny.canonical;
        if masked_dirs.iter().any(|prev| target.starts_with(prev)) {
            continue;
        }
        let overlaps_mount = mounted_roots
            .iter()
            .any(|m| target.starts_with(m) || m.starts_with(target));
        if !overlaps_mount {
            continue;
        }
        if !deny.exists {
            return Err(SandboxError::Unavailable {
                reason: format!(
                    "bwrap cannot mask non-existent denied path {} inside a mounted root \
                     without mutating the host filesystem",
                    target.display()
                ),
            });
        }
        let meta = fs::symlink_metadata(target).map_err(|err| SandboxError::SetupFailed {
            reason: format!("failed to inspect denied path {}: {err}", target.display()),
        })?;
        if meta.file_type().is_symlink() {
            return Err(SandboxError::SetupFailed {
                reason: format!(
                    "denied path {} changed to a symlink after canonicalization",
                    target.display()
                ),
            });
        }
        if meta.is_dir() {
            cmd.args(["--perms", "0000", "--tmpfs"])
                .arg(target)
                .arg("--remount-ro")
                .arg(target);
            masked_dirs.push(target.clone());
        } else {
            // `--ro-bind` applies `MS_RDONLY | MS_NODEV`, so opening a masked
            // file bound to `/dev/null` fails with `EACCES`.
            cmd.args(["--ro-bind", "/dev/null"]).arg(target);
            masked_dirs.push(target.clone());
        }
    }

    let cwd_covered = mounted_roots
        .iter()
        .any(|m| cwd.starts_with(m) || m.starts_with(cwd));
    if !cwd_covered {
        cmd.arg("--dir").arg(cwd);
    }

    // Non-recursive remount freezes the synthetic root tmpfs without turning
    // explicitly bound `writable_roots` read-only.
    if !(mounts_full_root && user_writable) {
        cmd.args(["--remount-ro", "/"]);
    }

    cmd.arg("--chdir")
        .arg(cwd)
        .args(["--die-with-parent", "--"])
        .arg(program)
        .args(args);
    cmd.current_dir(cwd);
    Ok(cmd)
}

#[cfg(target_os = "linux")]
mod landlock_sys {
    use super::SandboxError;
    use nix::libc;
    use std::fs::OpenOptions;
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::Command;

    const LANDLOCK_CREATE_RULESET_VERSION: u32 = 1 << 0;
    const LANDLOCK_RULE_PATH_BENEATH: u32 = 1;

    // Filesystem access rights (linux/landlock.h).
    const FS_EXECUTE: u64 = 1 << 0;
    const FS_WRITE_FILE: u64 = 1 << 1;
    const FS_READ_FILE: u64 = 1 << 2;
    const FS_READ_DIR: u64 = 1 << 3;
    const FS_REMOVE_DIR: u64 = 1 << 4;
    const FS_REMOVE_FILE: u64 = 1 << 5;
    const FS_MAKE_CHAR: u64 = 1 << 6;
    const FS_MAKE_DIR: u64 = 1 << 7;
    const FS_MAKE_REG: u64 = 1 << 8;
    const FS_MAKE_SOCK: u64 = 1 << 9;
    const FS_MAKE_FIFO: u64 = 1 << 10;
    const FS_MAKE_BLOCK: u64 = 1 << 11;
    const FS_MAKE_SYM: u64 = 1 << 12;
    const FS_REFER: u64 = 1 << 13; // ABI v2
    const FS_TRUNCATE: u64 = 1 << 14; // ABI v3
    const FS_IOCTL_DEV: u64 = 1 << 15; // ABI v5
    const FS_RESOLVE_UNIX: u64 = 1 << 16; // ABI v9

    const FS_V1: u64 = FS_EXECUTE
        | FS_WRITE_FILE
        | FS_READ_FILE
        | FS_READ_DIR
        | FS_REMOVE_DIR
        | FS_REMOVE_FILE
        | FS_MAKE_CHAR
        | FS_MAKE_DIR
        | FS_MAKE_REG
        | FS_MAKE_SOCK
        | FS_MAKE_FIFO
        | FS_MAKE_BLOCK
        | FS_MAKE_SYM;

    const FS_FILE_ONLY: u64 =
        FS_EXECUTE | FS_WRITE_FILE | FS_READ_FILE | FS_TRUNCATE | FS_IOCTL_DEV | FS_RESOLVE_UNIX;

    // Network access rights (linux/landlock.h).
    const NET_BIND_TCP: u64 = 1 << 0; // ABI v4
    const NET_CONNECT_TCP: u64 = 1 << 1; // ABI v4
    const NET_BIND_UDP: u64 = 1 << 2; // ABI v10
    const NET_CONNECT_SEND_UDP: u64 = 1 << 3; // ABI v10

    // Domain scope flags (linux/landlock.h, ABI v6).
    const SCOPE_ABSTRACT_UNIX_SOCKET: u64 = 1 << 0;
    const SCOPE_SIGNAL: u64 = 1 << 1;

    #[repr(C)]
    pub(super) struct LandlockRulesetAttr {
        pub(super) handled_access_fs: u64,
        pub(super) handled_access_net: u64,
        pub(super) scoped: u64,
    }

    #[repr(C, packed)]
    struct LandlockPathBeneathAttr {
        allowed_access: u64,
        parent_fd: i32,
    }

    const _: () = assert!(std::mem::size_of::<LandlockRulesetAttr>() == 24);
    const _: () = assert!(std::mem::size_of::<LandlockPathBeneathAttr>() == 12);

    pub(super) const fn ruleset_attr_for(abi: u32, allow_network: bool) -> LandlockRulesetAttr {
        let mut handled_access_fs = FS_V1;
        if abi >= 2 {
            handled_access_fs |= FS_REFER;
        }
        if abi >= 3 {
            handled_access_fs |= FS_TRUNCATE;
        }
        if abi >= 5 {
            handled_access_fs |= FS_IOCTL_DEV;
        }
        if abi >= 9 && !allow_network {
            handled_access_fs |= FS_RESOLVE_UNIX;
        }

        let mut handled_access_net = 0;
        if !allow_network {
            if abi >= 4 {
                handled_access_net |= NET_BIND_TCP | NET_CONNECT_TCP;
            }
            if abi >= 10 {
                handled_access_net |= NET_BIND_UDP | NET_CONNECT_SEND_UDP;
            }
        }

        let mut scoped = 0;
        if abi >= 6 {
            scoped |= SCOPE_SIGNAL;
            if !allow_network {
                scoped |= SCOPE_ABSTRACT_UNIX_SOCKET;
            }
        }

        LandlockRulesetAttr {
            handled_access_fs,
            handled_access_net,
            scoped,
        }
    }

    const fn ruleset_attr_size(abi: u32) -> usize {
        if abi >= 6 {
            24
        } else if abi >= 4 {
            16
        } else {
            8
        }
    }

    pub(super) const fn read_exec_access(handled: u64) -> u64 {
        (FS_READ_FILE | FS_READ_DIR | FS_EXECUTE) & handled
    }

    pub(super) const fn read_file_access(handled: u64) -> u64 {
        FS_READ_FILE & handled
    }

    pub(super) const fn dev_null_access(handled: u64) -> u64 {
        (FS_READ_FILE | FS_WRITE_FILE | FS_TRUNCATE) & handled
    }

    /// Grants standard read/write/execute rights inside a writable root while
    /// intentionally withholding `MAKE_CHAR`, `MAKE_BLOCK`, `IOCTL_DEV`, and
    /// (when network is denied) `RESOLVE_UNIX`.
    pub(super) const fn read_write_access(handled: u64) -> u64 {
        (FS_READ_FILE
            | FS_READ_DIR
            | FS_EXECUTE
            | FS_WRITE_FILE
            | FS_REMOVE_DIR
            | FS_REMOVE_FILE
            | FS_MAKE_DIR
            | FS_MAKE_REG
            | FS_MAKE_SOCK
            | FS_MAKE_FIFO
            | FS_MAKE_SYM
            | FS_REFER
            | FS_TRUNCATE)
            & handled
    }

    pub(super) fn query_abi() -> Result<u32, String> {
        // SAFETY: `landlock_create_ruleset(NULL, 0, LANDLOCK_CREATE_RULESET_VERSION)`
        // reads no user memory and returns either the positive ABI version or -1
        // with `errno` set.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                std::ptr::null::<libc::c_void>(),
                0 as libc::size_t,
                LANDLOCK_CREATE_RULESET_VERSION as libc::c_uint,
            )
        };
        if rc < 0 {
            let err = io::Error::last_os_error();
            return Err(format!("Landlock ABI probe failed: {err}"));
        }
        u32::try_from(rc)
            .ok()
            .filter(|&abi| abi >= 1)
            .ok_or_else(|| format!("unexpected Landlock ABI version {rc}"))
    }

    pub(super) fn create_ruleset(
        attr: &LandlockRulesetAttr,
        abi: u32,
    ) -> Result<OwnedFd, SandboxError> {
        let size = ruleset_attr_size(abi);
        // SAFETY: `attr` is a valid, initialized `#[repr(C)]` struct of 24 bytes
        // and `size` is strictly `<= 24` matching the requested Landlock ABI.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                attr as *const LandlockRulesetAttr as *const libc::c_void,
                size as libc::size_t,
                0 as libc::c_uint,
            )
        };
        if rc < 0 {
            let err = io::Error::last_os_error();
            return Err(map_landlock_errno("landlock_create_ruleset", err));
        }
        let raw_fd = RawFd::try_from(rc).map_err(|_| SandboxError::SetupFailed {
            reason: format!("landlock_create_ruleset returned out-of-range fd {rc}"),
        })?;
        // SAFETY: `landlock_create_ruleset` succeeded and transferred exclusive
        // ownership of the newly created non-negative file descriptor `raw_fd`.
        let owned = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        // SAFETY: `owned.as_raw_fd()` is a valid open descriptor; `F_SETFD` with
        // `FD_CLOEXEC` ensures the ruleset fd never leaks across `execve`.
        let fcntl_rc = unsafe { libc::fcntl(owned.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
        if fcntl_rc != 0 {
            return Err(SandboxError::SetupFailed {
                reason: format!(
                    "failed to set FD_CLOEXEC on Landlock ruleset fd: {}",
                    io::Error::last_os_error()
                ),
            });
        }
        Ok(owned)
    }

    pub(super) fn add_path_beneath(
        ruleset_fd: &OwnedFd,
        path: &Path,
        requested_access: u64,
    ) -> Result<(), SandboxError> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_CLOEXEC | libc::O_NOFOLLOW)
            .open(path)
            .map_err(|err| SandboxError::SetupFailed {
                reason: format!("failed to open {} for Landlock rule: {err}", path.display()),
            })?;
        let meta = file.metadata().map_err(|err| SandboxError::SetupFailed {
            reason: format!("failed to stat {} for Landlock rule: {err}", path.display()),
        })?;
        if meta.file_type().is_symlink() {
            return Err(SandboxError::SetupFailed {
                reason: format!(
                    "path {} changed to a symlink after canonicalization",
                    path.display()
                ),
            });
        }
        let allowed_access = if meta.is_dir() {
            requested_access
        } else {
            requested_access & FS_FILE_ONLY
        };
        if allowed_access == 0 {
            return Ok(());
        }
        let rule = LandlockPathBeneathAttr {
            allowed_access,
            parent_fd: file.as_raw_fd(),
        };
        // SAFETY: `ruleset_fd` and `file` are live open descriptors for the
        // duration of the syscall, and `rule` matches the packed 12-byte kernel
        // `struct landlock_path_beneath_attr` layout.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_landlock_add_rule,
                ruleset_fd.as_raw_fd(),
                LANDLOCK_RULE_PATH_BENEATH as libc::c_uint,
                &rule as *const LandlockPathBeneathAttr as *const libc::c_void,
                0 as libc::c_uint,
            )
        };
        if rc != 0 {
            let err = io::Error::last_os_error();
            return Err(map_landlock_errno(
                &format!("landlock_add_rule({})", path.display()),
                err,
            ));
        }
        Ok(())
    }

    pub(super) fn attach_pre_exec(cmd: &mut Command, ruleset_fd: OwnedFd) {
        // SAFETY: `pre_exec` executes in the forked child before `execve`.
        // `prctl(PR_SET_NO_NEW_PRIVS, ...)` and
        // `syscall(SYS_landlock_restrict_self, ...)` are direct
        // async-signal-safe syscalls that neither allocate nor acquire locks,
        // and `io::Error::last_os_error()` stores only the raw `errno`.
        // `ruleset_fd` stays owned by the closure and carries `FD_CLOEXEC`, so
        // the kernel closes it on `execve`. Returning `Err` aborts the forked
        // child via `_exit` before `execve`.
        unsafe {
            cmd.pre_exec(move || {
                if libc::prctl(
                    libc::PR_SET_NO_NEW_PRIVS,
                    1 as libc::c_ulong,
                    0 as libc::c_ulong,
                    0 as libc::c_ulong,
                    0 as libc::c_ulong,
                ) != 0
                {
                    return Err(io::Error::last_os_error());
                }
                let rc = libc::syscall(
                    libc::SYS_landlock_restrict_self,
                    ruleset_fd.as_raw_fd(),
                    0 as libc::c_uint,
                );
                if rc != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }

    fn map_landlock_errno(op: &str, err: io::Error) -> SandboxError {
        match err.raw_os_error() {
            Some(libc::ENOSYS | libc::EOPNOTSUPP | libc::EPERM) => SandboxError::Unavailable {
                reason: format!("{op} unsupported or denied: {err}"),
            },
            _ => SandboxError::SetupFailed {
                reason: format!("{op} failed: {err}"),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seatbelt_command_separates_program_with_double_dash() {
        let args = vec![OsString::from("-c"), OsString::from("echo hi")];
        let cmd = build_seatbelt_command(
            Path::new("/usr/bin/sandbox-exec"),
            "(version 1)\n(deny default)\n",
            OsStr::new("-weird-prog"),
            &args,
            Path::new("/private/var/test-home/work"),
        );
        assert_eq!(cmd.get_program(), OsStr::new("/usr/bin/sandbox-exec"));
        let got: Vec<&OsStr> = cmd.get_args().collect();
        assert_eq!(
            got,
            vec![
                OsStr::new("-p"),
                OsStr::new("(version 1)\n(deny default)\n"),
                OsStr::new("--"),
                OsStr::new("-weird-prog"),
                OsStr::new("-c"),
                OsStr::new("echo hi"),
            ]
        );
        assert_eq!(
            cmd.get_current_dir(),
            Some(Path::new("/private/var/test-home/work"))
        );
    }

    #[test]
    fn collapse_nested_roots_keeps_sibling_with_shared_prefix() {
        let mut set = BTreeSet::new();
        set.insert(PathBuf::from("/tmp/ws"));
        set.insert(PathBuf::from("/tmp/ws/sub"));
        set.insert(PathBuf::from("/tmp/ws-other"));
        assert_eq!(
            collapse_nested_roots(set),
            vec![PathBuf::from("/tmp/ws"), PathBuf::from("/tmp/ws-other")]
        );
    }

    #[cfg(unix)]
    #[test]
    fn resolve_deny_path_follows_symlink_before_parent_dir_when_absent() {
        let td = tempfile::tempdir().expect("tempdir");
        let root = fs::canonicalize(td.path()).expect("canon");
        let ws_sub = root.join("ws").join("sub");
        fs::create_dir_all(&ws_sub).expect("mkdir");
        let link = root.join("link");
        std::os::unix::fs::symlink(&ws_sub, &link).expect("symlink");
        let dangling = root.join("dangling");
        std::os::unix::fs::symlink(root.join("ws").join("gone"), &dangling).expect("dangling");

        let resolved = resolve_deny_path(&link.join("..").join("missing"), &root).expect("resolve");
        assert_eq!(resolved.canonical, root.join("ws").join("missing"));
        assert!(!resolved.exists);

        let resolved_dangling =
            resolve_deny_path(&dangling.join("..").join("missing"), &root).expect("resolve");
        assert_eq!(resolved_dangling.canonical, root.join("ws").join("missing"));
        assert!(!resolved_dangling.exists);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn landlock_ruleset_attr_scales_with_abi_and_network_flag() {
        let v1 = landlock_sys::ruleset_attr_for(1, false);
        assert_eq!(v1.handled_access_net, 0);
        assert_eq!(v1.scoped, 0);

        let v4_deny = landlock_sys::ruleset_attr_for(4, false);
        assert_eq!(v4_deny.handled_access_net, 0b11);
        assert_eq!(v4_deny.scoped, 0);

        let v4_allow = landlock_sys::ruleset_attr_for(4, true);
        assert_eq!(v4_allow.handled_access_net, 0);

        let v6_deny = landlock_sys::ruleset_attr_for(6, false);
        assert_eq!(v6_deny.scoped, 0b11);
        let v6_allow = landlock_sys::ruleset_attr_for(6, true);
        assert_eq!(v6_allow.scoped, 0b10);

        let v10_deny = landlock_sys::ruleset_attr_for(10, false);
        assert_eq!(v10_deny.handled_access_net, 0b1111);
        assert_ne!(v10_deny.handled_access_fs & (1 << 16), 0);
        // Writable roots never grant MAKE_CHAR, MAKE_BLOCK, IOCTL_DEV, or RESOLVE_UNIX.
        let rw = landlock_sys::read_write_access(v10_deny.handled_access_fs);
        assert_eq!(rw & ((1 << 6) | (1 << 11) | (1 << 15) | (1 << 16)), 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn extra_usr_system_mounts_exclude_local_home_tmp_and_escapes() {
        let custom_home = Path::new("/usr/custom/alice");
        assert!(is_eligible_extra_usr_dir(
            OsStr::new("runtime"),
            Path::new("/usr/runtime"),
            0o755,
            Some(custom_home),
        ));
        for (name, canon, mode) in [
            ("local", "/usr/local", 0o755),
            ("home", "/usr/home", 0o755),
            ("tmp", "/usr/tmp", 0o755),
            (".hidden", "/usr/.hidden", 0o755),
            ("hidden_alias", "/usr/.hidden", 0o755),
            ("alias", "/usr/local/users", 0o755),
            ("escape", "/home", 0o755),
            ("root", "/usr", 0o755),
            ("private", "/usr/private", 0o700),
            ("writable", "/usr/writable", 0o777),
            ("custom", "/usr/custom", 0o755),
            ("inside", "/usr/custom/alice/bin", 0o755),
        ] {
            assert!(
                !is_eligible_extra_usr_dir(
                    OsStr::new(name),
                    Path::new(canon),
                    mode,
                    Some(custom_home),
                ),
                "expected ({name}, {canon}, {mode:#o}) to be excluded"
            );
        }
        let mounts = collect_linux_system_mounts();
        for forbidden in ["/usr", "/usr/local", "/usr/home", "/usr/tmp"] {
            assert!(
                !mounts.dirs.contains(&PathBuf::from(forbidden)),
                "system mounts must not contain {forbidden}"
            );
        }
    }
}
