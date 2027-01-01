//! Configurable Linux namespace (`unshare`) and resource-cap (`prlimit` / `RLIMIT_*`) isolation
//! around `core::process::run_command_pgid`, with kernel capability probing and strict diagnostics.

pub use impromptu_permissions::sandbox::{
    NetworkIsolation, SandboxBackend, SandboxError, SandboxProfile,
};
use impromptu_permissions::sandbox::{
    probe_availability, sensitive_home_denylist, wrap_shell_command,
    wrap_shell_command_with_backend,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SandboxConfig {
    pub pid_namespace: bool,
    #[serde(default = "default_true")]
    pub network_namespace: bool,
    pub require_network_namespace: bool,
    pub mount_namespace: bool,
    pub max_open_files: Option<u64>,
    pub max_processes: Option<u64>,
    pub max_memory_bytes: Option<u64>,
    pub max_cpu_secs: Option<u64>,
    pub strict: bool,
}

impl Default for SandboxConfig {
    fn default() -> Self {
        Self {
            pid_namespace: false,
            network_namespace: true,
            require_network_namespace: false,
            mount_namespace: false,
            max_open_files: None,
            max_processes: None,
            max_memory_bytes: None,
            max_cpu_secs: None,
            strict: false,
        }
    }
}

impl SandboxConfig {
    /// Returns a completely unconfined [`SandboxConfig`] (including `network_namespace = false`)
    /// for callers that explicitly opted out or run without [`crate::SafeShell`].
    pub fn unconfined() -> Self {
        Self { network_namespace: false, ..Self::default() }
    }

    pub fn wants_namespace(&self) -> bool {
        self.pid_namespace || self.network_namespace || self.mount_namespace
    }

    pub fn wants_rlimits(&self) -> bool {
        self.max_open_files.is_some()
            || self.max_processes.is_some()
            || self.max_memory_bytes.is_some()
            || self.max_cpu_secs.is_some()
    }

    pub fn is_empty(&self) -> bool {
        !self.wants_namespace() && !self.wants_rlimits() && !self.require_network_namespace
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SandboxCapabilities {
    pub unshare_bin: Option<String>,
    pub unshare_map_current_user: bool,
    pub pid_namespace_ok: bool,
    pub network_namespace_ok: bool,
    pub mount_namespace_ok: bool,
    pub unshare_detail: Option<String>,
    pub prlimit_bin: Option<String>,
    pub prlimit_ok: bool,
    pub prlimit_detail: Option<String>,
}

fn find_bin(name: &str) -> Option<String> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(name);
        if cand.is_file() {
            return Some(cand.display().to_string());
        }
    }
    None
}

fn probe_exec(prog: &str, args: &[&str]) -> Result<(), String> {
    match Command::new(prog).args(args).output() {
        Ok(out) if out.status.success() => Ok(()),
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let detail = if err.is_empty() {
                format!("exit status {:?}", out.status.code())
            } else {
                err
            };
            Err(detail)
        }
        Err(e) => Err(e.to_string()),
    }
}

pub fn probe_sandbox_capabilities() -> SandboxCapabilities {
    let mut caps = SandboxCapabilities::default();
    if cfg!(target_os = "linux") {
        if let Some(unshare) = find_bin("unshare") {
            let map_pid = probe_exec(
                &unshare,
                &["--user", "--map-current-user", "--pid", "--fork", "true"],
            );
            let pid_res = if map_pid.is_ok() {
                caps.unshare_map_current_user = true;
                map_pid
            } else {
                probe_exec(&unshare, &["--user", "--pid", "--fork", "true"])
            };
            caps.pid_namespace_ok = pid_res.is_ok();
            let user_args: &[&str] = if caps.unshare_map_current_user {
                &["--user", "--map-current-user"]
            } else {
                &["--user"]
            };
            let net_res = probe_exec(&unshare, &[user_args, &["--net", "true"]].concat());
            caps.network_namespace_ok = net_res.is_ok();
            let mount_res = probe_exec(&unshare, &[user_args, &["--mount", "true"]].concat());
            caps.mount_namespace_ok = mount_res.is_ok();
            caps.unshare_detail = pid_res
                .err()
                .or_else(|| net_res.err())
                .or_else(|| mount_res.err());
            caps.unshare_bin = Some(unshare);
        } else {
            caps.unshare_detail = Some("`unshare` binary not found in PATH".into());
        }

        if let Some(prlimit) = find_bin("prlimit") {
            let res = probe_exec(&prlimit, &["--nofile", "true"]);
            caps.prlimit_ok = res.is_ok();
            caps.prlimit_detail = res.err();
            caps.prlimit_bin = Some(prlimit);
        } else {
            caps.prlimit_detail = Some("`prlimit` binary not found in PATH".into());
        }
    } else {
        caps.unshare_detail = Some("Linux namespaces require target_os = \"linux\"".into());
        caps.prlimit_detail = Some("`prlimit` resource caps require target_os = \"linux\"".into());
    }
    caps
}

pub fn cached_sandbox_capabilities() -> &'static SandboxCapabilities {
    static CAPS: OnceLock<SandboxCapabilities> = OnceLock::new();
    CAPS.get_or_init(probe_sandbox_capabilities)
}

pub(crate) const RING3B_NETNS_DIAG_PREFIX: &str = "Ring 3b network_namespace unavailable";

/// Returns `true` iff `wrap_command_in_sandbox` will actually apply `unshare --net` for
/// `(sandbox, caps)`.
pub fn network_namespace_active(sandbox: &SandboxConfig, caps: &SandboxCapabilities) -> bool {
    sandbox.network_namespace && caps.network_namespace_ok && caps.unshare_bin.is_some()
}

/// Emits a single structured warning per process when Ring 3b `network_namespace` isolation falls
/// back gracefully in restricted containers or Forge sandboxes.
pub fn warn_ring3b_fallback_once(detail: &str) {
    static WARNED: OnceLock<()> = OnceLock::new();
    WARNED.get_or_init(|| {
        let escaped = serde_json::to_string(detail).unwrap_or_else(|_| format!("{detail:?}"));
        eprintln!(
            "[sandbox] {{\"event\":\"ring3b_network_namespace_fallback\",\"status\":\"degraded\",\"detail\":{escaped}}}"
        );
    });
}

/// Builds a sandboxed `(program, argv, diagnostics)` tuple by stacking `unshare` and `prlimit`
/// directly over `program` + `args` via `argv` (zero shell-string interpolation).
pub fn wrap_command_in_sandbox(
    program: &str,
    args: &[&str],
    sandbox: &SandboxConfig,
    caps: &SandboxCapabilities,
) -> Result<(String, Vec<String>, Vec<String>), String> {
    if sandbox.require_network_namespace && !sandbox.network_namespace {
        return Err(
            "sandbox config conflict: require_network_namespace=true requires network_namespace=true"
                .into(),
        );
    }
    if sandbox.is_empty() {
        return Ok((
            program.to_string(),
            args.iter().map(|s| (*s).to_string()).collect(),
            Vec::new(),
        ));
    }

    let mut argv: Vec<String> = Vec::new();
    let mut diagnostics: Vec<String> = Vec::new();

    if sandbox.wants_namespace() {
        let reason = caps
            .unshare_detail
            .as_deref()
            .unwrap_or("unprivileged user/network/PID namespace unavailable");

        let mut unsupported_other = Vec::new();
        if sandbox.pid_namespace && !caps.pid_namespace_ok {
            unsupported_other.push("pid_namespace");
        }
        if sandbox.mount_namespace && !caps.mount_namespace_ok {
            unsupported_other.push("mount_namespace");
        }
        if !unsupported_other.is_empty() {
            let msg = format!(
                "sandbox namespace(s) [{}] unavailable: {reason}",
                unsupported_other.join(", ")
            );
            if sandbox.strict {
                return Err(msg);
            }
            diagnostics.push(msg);
        }

        if sandbox.network_namespace && !caps.network_namespace_ok {
            let msg = format!(
                "{RING3B_NETNS_DIAG_PREFIX}: {reason}; continuing without CLONE_NEWNET isolation"
            );
            if sandbox.require_network_namespace || sandbox.strict {
                return Err(format!("sandbox namespace(s) [network_namespace] unavailable: {reason}"));
            }
            diagnostics.push(msg);
        }

        let apply_pid = sandbox.pid_namespace && caps.pid_namespace_ok;
        let apply_net = sandbox.network_namespace && caps.network_namespace_ok;
        let apply_mount = sandbox.mount_namespace && caps.mount_namespace_ok;
        if apply_pid || apply_net || apply_mount {
            if let Some(unshare) = &caps.unshare_bin {
                argv.push(unshare.clone());
                argv.push("--user".into());
                if caps.unshare_map_current_user {
                    argv.push("--map-current-user".into());
                }
                if apply_pid {
                    argv.push("--pid".into());
                    argv.push("--fork".into());
                }
                if apply_net {
                    argv.push("--net".into());
                }
                if apply_mount {
                    argv.push("--mount".into());
                }
                argv.push("--".into());
            }
        }
    }

    if sandbox.wants_rlimits() {
        if !caps.prlimit_ok {
            let reason = caps
                .prlimit_detail
                .as_deref()
                .unwrap_or("prlimit unavailable or denied");
            let msg = format!("sandbox resource caps unavailable: {reason}");
            if sandbox.strict {
                return Err(msg);
            }
            diagnostics.push(msg);
        } else if let Some(prlimit) = &caps.prlimit_bin {
            argv.push(prlimit.clone());
            if let Some(n) = sandbox.max_open_files {
                argv.push(format!("--nofile={n}:{n}"));
            }
            if let Some(n) = sandbox.max_processes {
                argv.push(format!("--nproc={n}:{n}"));
            }
            if let Some(n) = sandbox.max_memory_bytes {
                argv.push(format!("--as={n}:{n}"));
            }
            if let Some(n) = sandbox.max_cpu_secs {
                argv.push(format!("--cpu={n}:{n}"));
            }
            argv.push("--".into());
        }
    }

    argv.push(program.to_string());
    argv.extend(args.iter().map(|s| (*s).to_string()));
    let prog = argv.remove(0);
    Ok((prog, argv, diagnostics))
}

pub fn wrap_command_in_sandbox_auto(
    program: &str,
    args: &[&str],
    sandbox: &SandboxConfig,
) -> Result<(String, Vec<String>, Vec<String>), String> {
    if sandbox.is_empty() {
        return Ok((
            program.to_string(),
            args.iter().map(|s| (*s).to_string()).collect(),
            Vec::new(),
        ));
    }
    let caps = cached_sandbox_capabilities();
    wrap_command_in_sandbox(program, args, sandbox, caps)
}

/// Wraps `(program, args, cwd)` in the kernel OS sandbox for `profile` via
/// [`impromptu_permissions::sandbox::wrap_shell_command`] (or
/// [`impromptu_permissions::sandbox::wrap_shell_command_with_backend`] when an
/// explicit `backend` is pinned).
///
/// Fails closed on [`SandboxError::Unavailable`] and path/setup errors; callers
/// must never fall back to running unsandboxed.
pub fn build_os_sandboxed_command(
    profile: &SandboxProfile,
    backend: Option<&SandboxBackend>,
    program: &str,
    args: &[String],
    cwd: &Path,
) -> Result<Command, SandboxError> {
    let os_args: Vec<OsString> = args.iter().map(OsString::from).collect();
    match backend {
        Some(b) => wrap_shell_command_with_backend(b, profile, OsStr::new(program), &os_args, cwd),
        None => wrap_shell_command(profile, OsStr::new(program), &os_args, cwd),
    }
}

/// Formats a fail-closed refusal message for a kernel OS sandbox error.
pub(crate) fn format_os_sandbox_error(err: SandboxError) -> String {
    format!("os sandbox refused: {err}")
}

/// Fails closed when a restricted [`SandboxProfile`] is routed to a backend
/// that cannot enforce a local kernel OS sandbox (e.g. container, SSH, or a
/// custom [`crate::BashOperations`] without `supports_os_sandbox_profile`).
pub fn reject_unsupported_os_sandbox(
    profile: Option<&SandboxProfile>,
    backend_label: &str,
) -> Result<(), String> {
    if profile.is_some_and(SandboxProfile::is_restricted) {
        return Err(format_os_sandbox_error(SandboxError::Unavailable {
            reason: format!("{backend_label} cannot enforce a local kernel OS sandbox profile"),
        }));
    }
    Ok(())
}

/// Folds `sandbox.network_namespace` into a restricted [`SandboxProfile`] so
/// `unshare --user --map-current-user --net` is not executed inside a Landlock
/// domain (where `/proc/self/uid_map` is intentionally blocked), while keeping
/// `prlimit` and any requested PID/mount namespaces intact.
pub(crate) fn fold_network_namespace_into_os_profile(
    sandbox: &SandboxConfig,
    profile: &SandboxProfile,
    backend: Option<&SandboxBackend>,
) -> Result<(SandboxConfig, SandboxProfile), SandboxError> {
    if !profile.is_restricted() || !sandbox.network_namespace {
        return Ok((sandbox.clone(), profile.clone()));
    }
    if sandbox.require_network_namespace || sandbox.strict {
        let iso = backend.map_or_else(
            || probe_availability().network_isolation(),
            SandboxBackend::network_isolation,
        );
        if iso != NetworkIsolation::Full {
            return Err(SandboxError::Unavailable {
                reason: format!(
                    "require_network_namespace/strict requires full kernel network isolation (got {iso:?})"
                ),
            });
        }
    }
    let mut next_sandbox = sandbox.clone();
    next_sandbox.network_namespace = false;
    next_sandbox.require_network_namespace = false;
    let next_profile = match profile {
        SandboxProfile::ReadOnly {
            allowed_read_roots, ..
        } => SandboxProfile::ReadOnly {
            allowed_read_roots: allowed_read_roots.clone(),
            allow_network: false,
        },
        SandboxProfile::WriteScoped {
            writable_roots,
            deny_read_paths,
            ..
        } => SandboxProfile::WriteScoped {
            writable_roots: writable_roots.clone(),
            deny_read_paths: deny_read_paths.clone(),
            allow_network: false,
        },
        SandboxProfile::Unsandboxed => SandboxProfile::Unsandboxed,
    };
    Ok((next_sandbox, next_profile))
}

fn canonicalize_roots(roots: &[PathBuf], base: &Path) -> Result<Vec<PathBuf>, SandboxError> {
    let mut out = Vec::with_capacity(roots.len());
    for r in roots {
        let candidate = if r.is_absolute() {
            r.clone()
        } else {
            base.join(r)
        };
        let canon = std::fs::canonicalize(&candidate).map_err(|e| SandboxError::InvalidPath {
            path: r.clone(),
            reason: e.to_string(),
        })?;
        out.push(canon);
    }
    Ok(out)
}

fn intersect_canonical_roots(a: &[PathBuf], b: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = BTreeSet::new();
    for x in a {
        for y in b {
            if x.starts_with(y) {
                out.insert(x.clone());
            } else if y.starts_with(x) {
                out.insert(y.clone());
            }
        }
    }
    out.into_iter().collect()
}

/// Combines a host-level and per-context [`SandboxProfile`] without ever
/// allowing either side to widen a restricted profile.
pub(crate) fn tighten_os_sandbox_profiles(
    host: Option<&SandboxProfile>,
    ctx: Option<&SandboxProfile>,
    base_cwd: &Path,
) -> Result<Option<SandboxProfile>, SandboxError> {
    let (a, b) = match (host, ctx) {
        (None, None) => return Ok(None),
        (Some(p), None) | (None, Some(p)) => return Ok(Some(p.clone())),
        (Some(SandboxProfile::Unsandboxed), Some(p))
        | (Some(p), Some(SandboxProfile::Unsandboxed)) => return Ok(Some(p.clone())),
        (Some(a), Some(b)) => (a, b),
    };
    let merged = match (a, b) {
        (
            SandboxProfile::ReadOnly {
                allowed_read_roots: ra,
                allow_network: na,
            },
            SandboxProfile::ReadOnly {
                allowed_read_roots: rb,
                allow_network: nb,
            },
        ) => {
            let ca = canonicalize_roots(ra, base_cwd)?;
            let cb = canonicalize_roots(rb, base_cwd)?;
            SandboxProfile::ReadOnly {
                allowed_read_roots: intersect_canonical_roots(&ca, &cb),
                allow_network: *na && *nb,
            }
        }
        (
            SandboxProfile::ReadOnly {
                allowed_read_roots: ro,
                allow_network: na,
            },
            SandboxProfile::WriteScoped {
                writable_roots: rw,
                deny_read_paths,
                allow_network: nb,
            },
        )
        | (
            SandboxProfile::WriteScoped {
                writable_roots: rw,
                deny_read_paths,
                allow_network: nb,
            },
            SandboxProfile::ReadOnly {
                allowed_read_roots: ro,
                allow_network: na,
            },
        ) => {
            let cro = canonicalize_roots(ro, base_cwd)?;
            let crw = canonicalize_roots(rw, base_cwd)?;
            let roots = intersect_canonical_roots(&cro, &crw);
            // `ReadOnly` has no negative carve-out list, so reject any root
            // overlapping a `WriteScoped` denied path, and reject any custom
            // denied path outside `sensitive_home_denylist()` that overlaps an
            // implicitly readable system root or device (e.g. `/etc`, `/usr`,
            // `/dev`) rather than silently dropping it.
            const IMPLICIT_SYSTEM_READ_PREFIXES: &[&str] = &[
                "/usr",
                "/bin",
                "/sbin",
                "/lib",
                "/lib64",
                "/lib32",
                "/libx32",
                "/etc",
                "/dev",
                "/proc",
                "/System",
                "/Library",
                "/opt/homebrew",
                "/private/etc",
                "/private/var/db",
                "/private/var/select",
            ];
            let default_denies: BTreeSet<PathBuf> = sensitive_home_denylist()
                .into_iter()
                .map(|p| std::fs::canonicalize(&p).unwrap_or(p))
                .collect();
            for deny in deny_read_paths {
                let cand = if deny.is_absolute() {
                    deny.clone()
                } else {
                    base_cwd.join(deny)
                };
                let d = std::fs::canonicalize(&cand).unwrap_or(cand);
                for root in &roots {
                    if root.starts_with(&d) || d.starts_with(root) {
                        return Err(SandboxError::ConflictingPath {
                            allowed: root.clone(),
                            denied: d,
                        });
                    }
                }
                if !default_denies.contains(&d)
                    && IMPLICIT_SYSTEM_READ_PREFIXES.iter().any(|raw| {
                        let sys = Path::new(raw);
                        d.starts_with(sys) || sys.starts_with(&d)
                    })
                {
                    return Err(SandboxError::Unavailable {
                        reason: format!(
                            "ReadOnly profile cannot preserve custom deny_read_path {}",
                            d.display()
                        ),
                    });
                }
            }
            SandboxProfile::ReadOnly {
                allowed_read_roots: roots,
                allow_network: *na && *nb,
            }
        }
        (
            SandboxProfile::WriteScoped {
                writable_roots: ra,
                deny_read_paths: da,
                allow_network: na,
            },
            SandboxProfile::WriteScoped {
                writable_roots: rb,
                deny_read_paths: db,
                allow_network: nb,
            },
        ) => {
            let ca = canonicalize_roots(ra, base_cwd)?;
            let cb = canonicalize_roots(rb, base_cwd)?;
            let mut deny = da.clone();
            for d in db {
                if !deny.contains(d) {
                    deny.push(d.clone());
                }
            }
            SandboxProfile::WriteScoped {
                writable_roots: intersect_canonical_roots(&ca, &cb),
                deny_read_paths: deny,
                allow_network: *na && *nb,
            }
        }
        (SandboxProfile::Unsandboxed, p) | (p, SandboxProfile::Unsandboxed) => p.clone(),
    };
    Ok(Some(merged))
}
