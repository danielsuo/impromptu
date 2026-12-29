//! Pure POSIX shell quoting, safe target/path validation, and container/SSH [`RemoteSpec`]
//! command specifications (zero I/O, zero process spawning).

use schemars::JsonSchema;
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

/// Deterministic POSIX single-quote shell escaping (`'...'` with `'` -> `'\''`), rejecting NUL.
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

/// Joins a relative [`Path`] onto an already-normalized POSIX `root` while rejecting `..`.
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

/// Pure remote execution backend specification (`Container` or `Ssh`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RemoteSpec {
    Container(ContainerBackend),
    Ssh(RemoteSshSpec),
}

impl RemoteSpec {
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::Container(c) => c.validate(),
            Self::Ssh(s) => s.validate(),
        }
    }
}

/// Target mode for [`ContainerBackend`] (`docker exec` vs ephemeral `docker run --rm`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ContainerTarget {
    Exec { container_id: String },
    Run {
        #[serde(rename = "image")]
        container_image: String,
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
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

    pub fn run(container_image: impl Into<String>, workdir: impl Into<String>) -> Self {
        Self {
            runtime_bin: DEFAULT_CONTAINER_RUNTIME.into(),
            target: ContainerTarget::Run {
                container_image: container_image.into(),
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

    pub fn validate(&self) -> Result<(), String> {
        let _ = validate_bin_path("container runtime_bin", &self.runtime_bin)?;
        let norm_root = validate_posix_root("container workdir", &self.workdir)?;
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
            ContainerTarget::Run { container_image, mount_host_dir, memory_limit, cpus, .. } => {
                let _ = validate_safe_target_token("container image", container_image)?;
                if let Some(host_dir) = mount_host_dir {
                    let s = host_dir.to_string_lossy();
                    if s.is_empty() || has_ctl_bytes(&s) || s.contains(':') || !host_dir.is_absolute() {
                        return Err(format!(
                            "container mount_host_dir '{s}' must be an absolute path without ':' or control chars"
                        ));
                    }
                    if norm_root.contains(':') {
                        return Err("container workdir must not contain ':' when mounting host_dir".into());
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

    pub fn build_sh_command(&self, script: &str) -> Result<(String, Vec<String>, Vec<String>), String> {
        self.build_sh_command_with_overrides(None, &[], false, None, script)
    }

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
                args.extend(["exec".into(), "-i".into(), "-w".into(), workdir_arg]);
                if let Some(u) = &self.user {
                    args.extend(["--user".into(), u.trim().to_string()]);
                }
                for k in &env_keys {
                    args.extend(["-e".into(), k.clone()]);
                }
                args.push(container_id.trim().to_string());
            }
            ContainerTarget::Run {
                container_image,
                mount_host_dir,
                network_none,
                cap_drop_all,
                memory_limit,
                cpus,
            } => {
                args.extend(["run".into(), "--rm".into(), "-i".into(), "-w".into(), workdir_arg]);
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
                    args.extend(["--user".into(), u.trim().to_string()]);
                }
                if let Some(host_dir) = mount_host_dir {
                    let mode = if self.read_only { "ro" } else { "rw" };
                    args.extend(["-v".into(), format!("{}:{norm_root}:{mode}", host_dir.display())]);
                }
                for k in &env_keys {
                    args.extend(["-e".into(), k.clone()]);
                }
                args.push(container_image.trim().to_string());
            }
        }
        args.extend(["sh".into(), "-c".into(), script.to_string()]);
        Ok((bin, args, env_keys))
    }
}

/// Pure SSH target/command specification (`ssh -T -o BatchMode=yes ... -- <dest> <sh_cmd>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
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

    pub fn build_sh_command(&self, eff_cwd: Option<&str>, script: &str) -> Result<(String, Vec<String>), String> {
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
            format!("StrictHostKeyChecking={}", self.strict_host_key_checking.trim()),
        ];
        if let Some(port) = self.port {
            args.extend(["-p".into(), port.to_string()]);
        }
        if let Some(cp) = &self.control_path {
            args.extend(["-o".into(), format!("ControlPath={}", cp.display())]);
        }
        for (k, v) in &self.extra_options {
            let (ck, cv) = validate_ssh_extra_option(k, v)?;
            args.extend(["-o".into(), format!("{ck}={cv}")]);
        }
        args.extend(["--".into(), dest, remote_cmd]);
        Ok((bin, args))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_spec_rejects_option_injection_and_forbidden_ssh_options() {
        let mut ssh = RemoteSshSpec::new("-oProxyCommand=evil", "/workspace");
        assert!(RemoteSpec::Ssh(ssh.clone()).validate().is_err());

        ssh.destination = "build@host".into();
        ssh.extra_options.push(("ProxyCommand".into(), "evil".into()));
        assert!(ssh.validate().is_err());

        ssh.extra_options.clear();
        let (bin, argv) = ssh.build_sh_command(Some("/workspace/sub"), "echo hi").unwrap();
        assert_eq!(bin, "ssh");
        assert!(argv.contains(&"--".to_string()));
        assert!(argv.last().unwrap().contains("cd '/workspace/sub' && echo hi"));
    }

    #[test]
    fn container_backend_builds_env_keys_without_values() {
        let c = ContainerBackend::run("alpine:3.20", "/work")
            .with_read_only(true)
            .with_env_passthrough(vec!["API_TOKEN".into()]);
        let (bin, args, keys) = c.build_sh_command("ls").unwrap();
        assert_eq!(bin, "docker");
        assert_eq!(keys, vec!["API_TOKEN"]);
        assert!(args.contains(&"--network=none".to_string()));
        assert!(args.contains(&"--cap-drop=ALL".to_string()));
        assert!(args.contains(&"API_TOKEN".to_string()));

        let rel_mount = ContainerBackend {
            target: ContainerTarget::Run {
                container_image: "alpine:3.20".into(),
                mount_host_dir: Some(PathBuf::from("named_vol")),
                network_none: true,
                cap_drop_all: true,
                memory_limit: None,
                cpus: None,
            },
            ..ContainerBackend::run("alpine:3.20", "/work")
        };
        assert!(rel_mount.validate().is_err());

        let colon_workdir = ContainerBackend {
            workdir: "/work:bad".into(),
            target: ContainerTarget::Run {
                container_image: "alpine:3.20".into(),
                mount_host_dir: Some(PathBuf::from("/abs/host")),
                network_none: true,
                cap_drop_all: true,
                memory_limit: None,
                cpus: None,
            },
            ..ContainerBackend::run("alpine:3.20", "/work")
        };
        assert!(colon_workdir.validate().is_err());
    }
}
