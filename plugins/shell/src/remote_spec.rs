//! Domain-pure POSIX shell quoting, safe target/path validation, and container/SSH
//! command-specification primitives shared across host-backed plugins.

use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};

const DEFAULT_CONTAINER_RUNTIME: &str = "docker";
const DEFAULT_SSH_BIN: &str = "ssh";
const DEFAULT_SSH_CONNECT_TIMEOUT_SECS: u64 = 10;

pub const FORBIDDEN_SSH_OPTIONS: &[&str] = &[
    "batchmode",
    "controlpath",
    "dynamicforward",
    "forwardagent",
    "identityagent",
    "include",
    "knownhostscommand",
    "localcommand",
    "localforward",
    "match",
    "permitlocalcommand",
    "pkcs11provider",
    "proxycommand",
    "proxyjump",
    "remotecommand",
    "remoteforward",
    "securitykeyprovider",
    "stricthostkeychecking",
];

/// Deterministic POSIX single-quote shell escaping (`'...'` with `'` -> `'\''`).
/// Rejects strings containing NUL bytes.
pub fn posix_shell_quote(s: &str) -> Result<String, String> {
    if s.as_bytes().contains(&0) {
        return Err("shell argument must not contain NUL bytes".into());
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    Ok(out)
}

pub fn has_ctl_bytes(s: &str) -> bool {
    s.bytes().any(|b| b < 0x20 || b == 0x7f)
}

pub fn validate_bin_path(label: &str, raw: &str) -> Result<String, String> {
    let t = raw.trim();
    if t.is_empty() || has_ctl_bytes(t) {
        return Err(format!("{label} must be a non-empty binary path without control characters"));
    }
    if t.starts_with('-') {
        return Err(format!("{label} must not start with '-'"));
    }
    Ok(t.to_string())
}

pub fn validate_safe_target_token(label: &str, raw: &str) -> Result<String, String> {
    let t = raw.trim();
    if t.is_empty() || has_ctl_bytes(t) {
        return Err(format!("{label} must be non-empty and contain no control characters"));
    }
    if t.starts_with('-') {
        return Err(format!("{label} must not start with '-' (option injection blocked)"));
    }
    if t.chars().any(|c| {
        c.is_whitespace()
            || matches!(
                c,
                ';' | '&' | '|' | '$' | '`' | '\'' | '"' | '\\' | '<' | '>' | '(' | ')' | '*' | '?'
            )
    }) {
        return Err(format!("{label} '{t}' contains disallowed shell/whitespace characters"));
    }
    Ok(t.to_string())
}

pub fn validate_env_key(key: &str) -> Result<String, String> {
    let k = key.trim();
    if k.is_empty()
        || k.contains('=')
        || !k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        || k.as_bytes()[0].is_ascii_digit()
    {
        return Err(format!(
            "env_passthrough key '{k}' must be a valid identifier (name only, never KEY=VALUE)"
        ));
    }
    Ok(k.to_string())
}

/// Validates and normalizes an absolute POSIX root path (no `..`, no control bytes).
pub fn validate_posix_root(label: &str, raw: &str) -> Result<String, String> {
    let t = raw.trim();
    if t.is_empty() || has_ctl_bytes(t) {
        return Err(format!("{label} must be a non-empty absolute POSIX path"));
    }
    if !t.starts_with('/') {
        return Err(format!("{label} '{t}' must be an absolute POSIX path starting with '/'"));
    }
    let mut parts: Vec<&str> = Vec::new();
    for seg in t.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(format!("{label} '{t}' must not contain '..' traversal"));
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        Ok("/".into())
    } else {
        Ok(format!("/{}", parts.join("/")))
    }
}

/// Joins a relative [`Path`] onto an already-normalized POSIX `root` while rejecting `..`,
/// root/prefix components, and control bytes.
pub fn join_remote_subpath(root: &str, rel: &Path) -> Result<String, String> {
    let mut out = if root == "/" { String::new() } else { root.to_string() };
    for comp in rel.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(os) => {
                let s = os.to_string_lossy();
                if has_ctl_bytes(&s) {
                    return Err("path component contains control characters".into());
                }
                out.push('/');
                out.push_str(&s);
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!(
                    "relative workspace path '{}' escapes root '{root}'",
                    rel.display()
                ));
            }
        }
    }
    if out.is_empty() {
        Ok("/".into())
    } else {
        Ok(out)
    }
}

pub fn validate_ssh_extra_option(k: &str, v: &str) -> Result<(String, String), String> {
    let key = k.trim();
    let val = v.trim();
    if key.is_empty()
        || !key.bytes().all(|b| b.is_ascii_alphanumeric())
        || val.is_empty()
        || has_ctl_bytes(val)
    {
        return Err(format!("invalid ssh option '{key}={val}'"));
    }
    if FORBIDDEN_SSH_OPTIONS.contains(&key.to_ascii_lowercase().as_str()) {
        return Err(format!("ssh option '{key}' is disallowed for command-execution safety"));
    }
    Ok((key.to_string(), val.to_string()))
}

/// Target mode for [`ContainerBackend`] (`docker exec` vs ephemeral `docker run --rm`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ContainerTarget {
    /// Execute inside an already-running container (`<runtime> exec -i ...`).
    Exec { container_id: String },
    /// Spawn an ephemeral container per command (`<runtime> run --rm -i ...`).
    Run {
        image: String,
        #[serde(default)]
        mount_host_dir: Option<PathBuf>,
        #[serde(default)]
        network_none: bool,
        #[serde(default)]
        cap_drop_all: bool,
        #[serde(default)]
        memory_limit: Option<String>,
        #[serde(default)]
        cpus: Option<String>,
    },
}

/// Container runtime command specification (`docker`, `podman`, or custom OCI CLI binary).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerBackend {
    pub runtime_bin: String,
    pub target: ContainerTarget,
    pub workdir: String,
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub env_passthrough: Vec<String>,
}

impl ContainerBackend {
    pub fn exec(container_id: impl Into<String>, workdir: impl Into<String>) -> Self {
        Self {
            runtime_bin: DEFAULT_CONTAINER_RUNTIME.into(),
            target: ContainerTarget::Exec { container_id: container_id.into() },
            workdir: workdir.into(),
            user: None,
            read_only: false,
            env_passthrough: Vec::new(),
        }
    }

    pub fn run(image: impl Into<String>, workdir: impl Into<String>) -> Self {
        Self {
            runtime_bin: DEFAULT_CONTAINER_RUNTIME.into(),
            target: ContainerTarget::Run {
                image: image.into(),
                mount_host_dir: None,
                network_none: true,
                cap_drop_all: true,
                memory_limit: None,
                cpus: None,
            },
            workdir: workdir.into(),
            user: None,
            read_only: false,
            env_passthrough: Vec::new(),
        }
    }

    pub fn with_runtime_bin(mut self, bin: impl Into<String>) -> Self {
        self.runtime_bin = bin.into();
        self
    }

    pub fn with_user(mut self, user: impl Into<String>) -> Self {
        self.user = Some(user.into());
        self
    }

    pub fn with_read_only(mut self, ro: bool) -> Self {
        self.read_only = ro;
        self
    }

    pub fn with_env_passthrough(mut self, keys: Vec<String>) -> Self {
        self.env_passthrough = keys;
        self
    }

    /// Validates all container configuration fields without spawning any process.
    pub fn validate(&self) -> Result<(), String> {
        let _ = validate_bin_path("container runtime_bin", &self.runtime_bin)?;
        let _ = validate_posix_root("container workdir", &self.workdir)?;
        if let Some(u) = &self.user {
            let _ = validate_safe_target_token("container user", u)?;
        }
        for k in &self.env_passthrough {
            let _ = validate_env_key(k)?;
        }
        match &self.target {
            ContainerTarget::Exec { container_id } => {
                let _ = validate_safe_target_token("container_id", container_id)?;
            }
            ContainerTarget::Run {
                image,
                mount_host_dir,
                memory_limit,
                cpus,
                ..
            } => {
                let _ = validate_safe_target_token("container image", image)?;
                if let Some(host_dir) = mount_host_dir {
                    let s = host_dir.to_string_lossy();
                    if s.is_empty() || has_ctl_bytes(&s) || s.contains(':') {
                        return Err(format!(
                            "container mount_host_dir '{s}' must be non-empty without ':' or control chars"
                        ));
                    }
                    if host_dir.components().any(|c| matches!(c, Component::ParentDir)) {
                        return Err(format!("container mount_host_dir '{s}' must not contain '..'"));
                    }
                }
                if let Some(mem) = memory_limit {
                    let _ = validate_safe_target_token("container memory_limit", mem)?;
                }
                if let Some(c) = cpus {
                    let _ = validate_safe_target_token("container cpus", c)?;
                }
            }
        }
        Ok(())
    }

    /// Builds the exact `(program, argv, env_keys)` for running a POSIX `sh -c <script>` command.
    pub fn build_sh_command(&self, script: &str) -> Result<(String, Vec<String>, Vec<String>), String> {
        self.build_sh_command_with_overrides(None, &[], false, None, script)
    }

    /// Builds `(program, argv, env_keys)` with optional per-invocation `eff_cwd`, extra passthrough
    /// env keys, `network_none`, and `memory_limit` byte overrides.
    pub fn build_sh_command_with_overrides(
        &self,
        eff_cwd: Option<&str>,
        extra_env_keys: &[String],
        network_none_override: bool,
        memory_limit_bytes_override: Option<u64>,
        script: &str,
    ) -> Result<(String, Vec<String>, Vec<String>), String> {
        self.validate()?;
        if script.as_bytes().contains(&0) {
            return Err("shell command must not contain NUL bytes".into());
        }
        let bin = validate_bin_path("container runtime_bin", &self.runtime_bin)?;
        let norm_root = validate_posix_root("container workdir", &self.workdir)?;
        let workdir_arg = match eff_cwd {
            Some(c) => validate_posix_root("container eff_cwd", c)?,
            None => norm_root.clone(),
        };
        let mut env_keys = Vec::new();
        for k in self.env_passthrough.iter().chain(extra_env_keys.iter()) {
            let clean = validate_env_key(k)?;
            if !env_keys.contains(&clean) {
                env_keys.push(clean);
            }
        }
        let mut args = Vec::new();
        match &self.target {
            ContainerTarget::Exec { container_id } => {
                args.push("exec".into());
                args.push("-i".into());
                args.push("-w".into());
                args.push(workdir_arg);
                if let Some(u) = &self.user {
                    args.push("--user".into());
                    args.push(u.trim().to_string());
                }
                for k in &env_keys {
                    // Pass KEY only (never KEY=VALUE) so secret values never appear in argv.
                    args.push("-e".into());
                    args.push(k.clone());
                }
                args.push(container_id.trim().to_string());
            }
            ContainerTarget::Run {
                image,
                mount_host_dir,
                network_none,
                cap_drop_all,
                memory_limit,
                cpus,
            } => {
                args.push("run".into());
                args.push("--rm".into());
                args.push("-i".into());
                args.push("-w".into());
                args.push(workdir_arg);
                if self.read_only {
                    args.push("--read-only".into());
                }
                if *network_none || network_none_override {
                    args.push("--network=none".into());
                }
                if *cap_drop_all {
                    args.push("--cap-drop=ALL".into());
                }
                if let Some(mem) = memory_limit {
                    args.push(format!("--memory={}", mem.trim()));
                } else if let Some(max_bytes) = memory_limit_bytes_override {
                    args.push(format!("--memory={max_bytes}b"));
                }
                if let Some(c) = cpus {
                    args.push(format!("--cpus={}", c.trim()));
                }
                if let Some(u) = &self.user {
                    args.push("--user".into());
                    args.push(u.trim().to_string());
                }
                if let Some(host_dir) = mount_host_dir {
                    let mode = if self.read_only { "ro" } else { "rw" };
                    args.push("-v".into());
                    args.push(format!("{}:{norm_root}:{mode}", host_dir.display()));
                }
                for k in &env_keys {
                    args.push("-e".into());
                    args.push(k.clone());
                }
                args.push(image.trim().to_string());
            }
        }
        args.push("sh".into());
        args.push("-c".into());
        args.push(script.to_string());
        Ok((bin, args, env_keys))
    }
}

/// Pure SSH target/command specification (`ssh -T -o BatchMode=yes ... -- <dest> <sh_cmd>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteSshSpec {
    pub destination: String,
    pub remote_root: String,
    pub ssh_bin: String,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub control_path: Option<PathBuf>,
    #[serde(default = "default_connect_timeout")]
    pub connect_timeout_secs: u64,
    #[serde(default = "default_strict_host_key")]
    pub strict_host_key_checking: String,
    #[serde(default)]
    pub extra_options: Vec<(String, String)>,
}

fn default_connect_timeout() -> u64 {
    DEFAULT_SSH_CONNECT_TIMEOUT_SECS
}

fn default_strict_host_key() -> String {
    "accept-new".into()
}

impl RemoteSshSpec {
    pub fn new(destination: impl Into<String>, remote_root: impl Into<String>) -> Self {
        Self {
            destination: destination.into(),
            remote_root: remote_root.into(),
            ssh_bin: DEFAULT_SSH_BIN.into(),
            port: None,
            control_path: None,
            connect_timeout_secs: DEFAULT_SSH_CONNECT_TIMEOUT_SECS,
            strict_host_key_checking: default_strict_host_key(),
            extra_options: Vec::new(),
        }
    }

    pub fn with_ssh_bin(mut self, bin: impl Into<String>) -> Self {
        self.ssh_bin = bin.into();
        self
    }

    pub fn with_port(mut self, port: u16) -> Self {
        self.port = Some(port);
        self
    }

    pub fn with_control_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.control_path = Some(path.into());
        self
    }

    pub fn with_extra_option(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.extra_options.push((key.into(), value.into()));
        self
    }

    pub fn validate(&self) -> Result<(), String> {
        let _ = validate_bin_path("ssh_bin", &self.ssh_bin)?;
        let _ = validate_safe_target_token("ssh destination", &self.destination)?;
        let _ = validate_posix_root("ssh remote_root", &self.remote_root)?;
        if self.port == Some(0) {
            return Err("ssh port must be in 1..=65535".into());
        }
        if let Some(cp) = &self.control_path {
            let s = cp.to_string_lossy();
            if s.trim().is_empty() || has_ctl_bytes(&s) {
                return Err("ssh control_path must be non-empty without control characters".into());
            }
        }
        let shk = self.strict_host_key_checking.trim();
        if !matches!(shk, "yes" | "accept-new" | "no") {
            return Err(format!(
                "strict_host_key_checking '{shk}' must be 'yes', 'accept-new', or 'no'"
            ));
        }
        for (k, v) in &self.extra_options {
            let _ = validate_ssh_extra_option(k, v)?;
        }
        Ok(())
    }

    /// Builds exact `(program, argv)` enforcing `-T -o BatchMode=yes ... -- <dest> <remote_cmd>`.
    pub fn build_sh_command(
        &self,
        eff_cwd: Option<&str>,
        script: &str,
    ) -> Result<(String, Vec<String>), String> {
        self.validate()?;
        if script.as_bytes().contains(&0) {
            return Err("shell command must not contain NUL bytes".into());
        }
        let bin = validate_bin_path("ssh_bin", &self.ssh_bin)?;
        let dest = validate_safe_target_token("ssh destination", &self.destination)?;
        let norm_root = validate_posix_root("ssh remote_root", &self.remote_root)?;
        let cwd = match eff_cwd {
            Some(c) => validate_posix_root("ssh cwd", c)?,
            None => norm_root,
        };
        let quoted_cwd = posix_shell_quote(&cwd)?;
        let remote_cmd = format!("cd {quoted_cwd} && {script}");

        let mut args = vec![
            "-T".into(),
            "-o".into(),
            "BatchMode=yes".into(),
            "-o".into(),
            format!("ConnectTimeout={}", self.connect_timeout_secs.max(1)),
            "-o".into(),
            format!(
                "StrictHostKeyChecking={}",
                self.strict_host_key_checking.trim()
            ),
        ];
        if let Some(port) = self.port {
            args.push("-p".into());
            args.push(port.to_string());
        }
        if let Some(cp) = &self.control_path {
            args.push("-o".into());
            args.push(format!("ControlPath={}", cp.display()));
        }
        for (k, v) in &self.extra_options {
            let (ck, cv) = validate_ssh_extra_option(k, v)?;
            args.push("-o".into());
            args.push(format!("{ck}={cv}"));
        }
        args.push("--".into());
        args.push(dest);
        args.push(remote_cmd);
        Ok((bin, args))
    }
}
