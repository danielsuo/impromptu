//! Bounded (`<= 3s`), scrubbed-env, zero-browser, zero-token-read CLI authentication probes and
//! dual-track per-preset `credential_mode` status resolution for `packages/acp`.

use crate::bridge::{
    select_effective_credential, ApiKeySource, EffectiveCredentialMode, RuntimeCredentialMode,
};
use crate::child::{scrub_std_child_env, ChildProcessGroup};
use crate::config::{AcpCredentialMode, DECLARED_SECRET_ENV_KEYS};
use crate::presets::{find_executable_in_dirs, BuiltinPreset, ALL_BUILTIN_PRESETS};
use impromptu_core::tool::ChildStdio;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Hard wall-clock cap for non-interactive ACP preset CLI auth probes.
pub const ACP_AUTH_PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_AUTH_FILE_SCAN_BYTES: usize = 16 * 1024;
const MAX_JSON_KEY_BYTES: usize = 64;
const MAX_JSON_DEPTH: usize = 8;
const MAX_PROBE_STDOUT_BYTES: usize = 16 * 1024;
const PROBE_POLL_INTERVAL: Duration = Duration::from_millis(10);
const EXTRA_SCRUBBED_AUTH_ENVS: &[&str] = &[
    "GOOGLE_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
];
const GEMINI_OAUTH_KEYS: &[&str] = &["refresh_token", "access_token", "id_token"];
const GEMINI_ACCOUNT_KEYS: &[&str] = &["active"];
const STATUS_BOOL_KEYS: &[&str] = &[
    "loggedIn",
    "logged_in",
    "authenticated",
    "signedIn",
    "signed_in",
];

pub(crate) fn default_auth_mode_none() -> String {
    "none".to_string()
}

/// Per-preset dual-track authentication status (never contains raw tokens or API keys).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AcpPresetAuthStatus {
    pub preset: String,
    pub installed: bool,
    pub cli_authenticated: bool,
    pub api_key_present: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_source: Option<ApiKeySource>,
    pub present_secret_keys: Vec<String>,
    pub login_cmd: Vec<String>,
    pub mode: String,
}

/// Picks the highest-precedence [`ApiKeySource`] (`Stored` beats `Environment`).
pub(crate) fn best_api_key_source(
    sources: impl IntoIterator<Item = ApiKeySource>,
) -> Option<ApiKeySource> {
    let mut best = None;
    for src in sources {
        if src == ApiKeySource::Stored {
            return Some(ApiKeySource::Stored);
        }
        best = Some(src);
    }
    best
}

/// Computes the active mode label (`"api_key"`, `"cli_login"`, `"enterprise"`, or `"none"`).
pub(crate) fn resolve_active_mode(
    mode: AcpCredentialMode,
    api_key_source: Option<ApiKeySource>,
    cli_authenticated: bool,
    has_enterprise_pool: bool,
) -> &'static str {
    let rt_mode = match mode {
        AcpCredentialMode::Auto => RuntimeCredentialMode::Auto,
        AcpCredentialMode::CliLogin | AcpCredentialMode::Subscription => {
            RuntimeCredentialMode::CliLogin
        }
        AcpCredentialMode::ApiKey => RuntimeCredentialMode::ApiKey,
        AcpCredentialMode::Enterprise => {
            return if has_enterprise_pool {
                "enterprise"
            } else {
                "none"
            };
        }
    };
    match select_effective_credential(rt_mode, api_key_source, cli_authenticated) {
        Some(EffectiveCredentialMode::ApiKey) => "api_key",
        Some(EffectiveCredentialMode::CliLogin) => "cli_login",
        None if mode == AcpCredentialMode::Auto && has_enterprise_pool => "enterprise",
        None => "none",
    }
}

/// Explicit `HOME` / `XDG_*` directories captured strictly from a runtime's `env_lookup`
/// (never falling back to ambient `std::env` so hermetic tests stay isolated).
#[derive(Clone, Default)]
pub(crate) struct ProbeDirs {
    home: Option<PathBuf>,
    xdg_config_home: Option<PathBuf>,
    xdg_data_home: Option<PathBuf>,
    xdg_state_home: Option<PathBuf>,
}

impl ProbeDirs {
    pub(crate) fn from_env_lookup(env_lookup: &dyn Fn(&str) -> Option<String>) -> Self {
        let get = |k: &str| {
            env_lookup(k)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        Self {
            home: get("HOME"),
            xdg_config_home: get("XDG_CONFIG_HOME"),
            xdg_data_home: get("XDG_DATA_HOME"),
            xdg_state_home: get("XDG_STATE_HOME"),
        }
    }

    fn config_dir(&self) -> Option<PathBuf> {
        self.xdg_config_home
            .clone()
            .or_else(|| self.home.as_ref().map(|h| h.join(".config")))
    }

    fn data_dir(&self) -> Option<PathBuf> {
        self.xdg_data_home
            .clone()
            .or_else(|| self.home.as_ref().map(|h| h.join(".local").join("share")))
    }

    fn apply_to_cmd(&self, cmd: &mut Command) {
        for (name, val) in [
            ("HOME", self.home.as_deref()),
            ("XDG_CONFIG_HOME", self.xdg_config_home.as_deref()),
            ("XDG_DATA_HOME", self.xdg_data_home.as_deref()),
            ("XDG_STATE_HOME", self.xdg_state_home.as_deref()),
        ] {
            match val {
                Some(p) => {
                    cmd.env(name, p);
                }
                None => {
                    cmd.env_remove(name);
                }
            }
        }
    }
}

/// Probes all four built-in ACP presets concurrently under a single `<= 3s` deadline.
pub(crate) fn probe_all_builtin_cli_auth(
    config_overrides: &BTreeMap<String, String>,
    search_dirs: &[PathBuf],
    env_lookup: &dyn Fn(&str) -> Option<String>,
) -> BTreeMap<BuiltinPreset, bool> {
    let dirs = ProbeDirs::from_env_lookup(env_lookup);
    let deadline = Instant::now() + ACP_AUTH_PROBE_TIMEOUT;
    let resolved: Vec<(BuiltinPreset, Option<PathBuf>)> = ALL_BUILTIN_PRESETS
        .iter()
        .map(|&preset| {
            let spec = preset.spec();
            let program = config_overrides
                .get(spec.binary_config_key)
                .map(String::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(spec.binary);
            (preset, find_executable_in_dirs(program, search_dirs))
        })
        .collect();

    let mut out = BTreeMap::new();
    std::thread::scope(|scope| {
        let handles: Vec<_> = resolved
            .iter()
            .map(|(preset, bin)| {
                let dirs_ref = &dirs;
                scope.spawn(move || {
                    let authed =
                        probe_preset_with_dirs(*preset, bin.as_deref(), dirs_ref, deadline);
                    (*preset, authed)
                })
            })
            .collect();
        for h in handles {
            if let Ok((preset, authed)) = h.join() {
                out.insert(preset, authed);
            }
        }
    });
    out
}

/// Probes a single built-in ACP preset's CLI login state without spawning a browser, reading
/// or retaining raw OAuth tokens, or exceeding [`ACP_AUTH_PROBE_TIMEOUT`].
pub(crate) fn probe_preset_cli_auth(
    preset: BuiltinPreset,
    program: &str,
    search_dirs: &[PathBuf],
    env_lookup: &dyn Fn(&str) -> Option<String>,
) -> bool {
    let dirs = ProbeDirs::from_env_lookup(env_lookup);
    let bin = find_executable_in_dirs(program, search_dirs);
    probe_preset_with_dirs(
        preset,
        bin.as_deref(),
        &dirs,
        Instant::now() + ACP_AUTH_PROBE_TIMEOUT,
    )
}

fn probe_preset_with_dirs(
    preset: BuiltinPreset,
    resolved_binary: Option<&Path>,
    dirs: &ProbeDirs,
    deadline: Instant,
) -> bool {
    match preset {
        BuiltinPreset::Gemini => {
            let Some(home) = &dirs.home else {
                return false;
            };
            let gdir = home.join(".gemini");
            json_file_has_non_empty_string_key(&gdir.join("oauth_creds.json"), GEMINI_OAUTH_KEYS)
                || json_file_has_non_empty_string_key(
                    &gdir.join("google_accounts.json"),
                    GEMINI_ACCOUNT_KEYS,
                )
        }
        BuiltinPreset::Opencode => {
            if dirs.data_dir().is_some_and(|d| {
                json_file_has_non_empty_object_entry(&d.join("opencode/auth.json"))
            }) {
                return true;
            }
            // OpenCode v2 stores new credentials in its SQLite DB rather than legacy auth.json.
            resolved_binary.is_some_and(|bin| {
                matches!(
                    run_status_probe(bin, &["auth", "list", "--format", "json"], dirs, deadline),
                    StatusProbe::Authenticated
                )
            })
        }
        BuiltinPreset::Muse => {
            if let Some(bin) = resolved_binary {
                match run_status_probe(bin, &["auth", "status"], dirs, deadline) {
                    StatusProbe::Authenticated => return true,
                    StatusProbe::Unauthenticated | StatusProbe::TimedOut => return false,
                    StatusProbe::Unsupported => {}
                }
            }
            dirs.config_dir().is_some_and(|c| {
                let p = c.join("muse/auth.json");
                json_file_has_non_empty_string_key(&p, GEMINI_OAUTH_KEYS)
                    || json_file_has_non_empty_object_entry(&p)
            })
        }
        BuiltinPreset::Agy => {
            if let Some(bin) = resolved_binary {
                return matches!(
                    run_status_probe(bin, &["login", "--status"], dirs, deadline),
                    StatusProbe::Authenticated
                );
            }
            false
        }
    }
}

enum StatusProbe {
    Authenticated,
    Unauthenticated,
    Unsupported,
    TimedOut,
}

fn run_status_probe(
    binary: &Path,
    args: &[&str],
    dirs: &ProbeDirs,
    deadline: Instant,
) -> StatusProbe {
    if Instant::now() >= deadline {
        return StatusProbe::TimedOut;
    }
    let mut cmd = Command::new(binary);
    cmd.args(args);
    scrub_std_child_env(&mut cmd, &[]);
    for key in DECLARED_SECRET_ENV_KEYS
        .iter()
        .chain(EXTRA_SCRUBBED_AUTH_ENVS.iter())
    {
        cmd.env_remove(key);
    }
    cmd.env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("BROWSER")
        .env("NO_BROWSER", "1")
        .env("CI", "1");
    dirs.apply_to_cmd(&mut cmd);

    let Ok(mut group) = ChildProcessGroup::spawn_with_stdio(
        cmd,
        true,
        Some(ChildStdio::Null),
        Some(ChildStdio::Piped),
        Some(ChildStdio::Piped),
    ) else {
        return StatusProbe::Unauthenticated;
    };
    let (_, stdout_opt, stderr_opt) = group.take_std_pipes();
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let reader = stdout_opt.map(|mut out| {
        std::thread::spawn(move || {
            let mut captured = Vec::with_capacity(256);
            let mut chunk = [0u8; 512];
            loop {
                match out.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let room = MAX_PROBE_STDOUT_BYTES.saturating_sub(captured.len());
                        if room > 0 {
                            captured.extend_from_slice(&chunk[..n.min(room)]);
                        }
                        chunk[..n].fill(0);
                    }
                }
            }
            let _ = tx.send(captured);
        })
    });
    let (err_tx, err_rx) = mpsc::channel::<Vec<u8>>();
    let err_reader = stderr_opt.map(|mut err| {
        std::thread::spawn(move || {
            let mut captured = Vec::with_capacity(128);
            let mut chunk = [0u8; 512];
            loop {
                match err.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let room = MAX_PROBE_STDOUT_BYTES.saturating_sub(captured.len());
                        if room > 0 {
                            captured.extend_from_slice(&chunk[..n.min(room)]);
                        }
                        chunk[..n].fill(0);
                    }
                }
            }
            let _ = err_tx.send(captured);
        })
    });

    let status = loop {
        match group.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    break None;
                }
                std::thread::sleep((deadline - now).min(PROBE_POLL_INTERVAL));
            }
            Err(_) => break None,
        }
    };

    let Some(exit) = status else {
        group.kill_group();
        let _ = group.wait();
        if let Ok(mut buf) = rx.recv_timeout(Duration::from_millis(100)) {
            buf.fill(0);
        }
        if let Ok(mut buf) = err_rx.recv_timeout(Duration::from_millis(100)) {
            buf.fill(0);
        }
        if let Some(h) = reader {
            let _ = h.join();
        }
        if let Some(h) = err_reader {
            let _ = h.join();
        }
        return StatusProbe::TimedOut;
    };

    let remaining = deadline
        .saturating_duration_since(Instant::now())
        .min(Duration::from_millis(200));
    let mut killed = false;
    let mut stdout = match rx.recv_timeout(remaining) {
        Ok(buf) => buf,
        Err(_) => {
            // Reap any lingering descendant holding the stdout pipe open.
            group.kill_group();
            killed = true;
            Vec::new()
        }
    };
    let mut stderr = match err_rx.recv_timeout(Duration::from_millis(50)) {
        Ok(buf) => buf,
        Err(_) => {
            if !killed {
                group.kill_group();
                killed = true;
            }
            Vec::new()
        }
    };
    if !killed {
        group.disarm();
    }
    if let Some(h) = reader {
        let _ = h.join();
    }
    if let Some(h) = err_reader {
        let _ = h.join();
    }

    let outcome = if exit.success() {
        let parsed = if args == ["auth", "list", "--format", "json"] {
            parse_opencode_auth_list_json(&stdout)
        } else {
            parse_status_stdout(&stdout)
        };
        match parsed {
            Some(true) => StatusProbe::Authenticated,
            Some(false) | None => StatusProbe::Unauthenticated,
        }
    } else if exit.code() == Some(2)
        || (exit.code() == Some(1)
            && (looks_like_unknown_subcommand(&stderr) || looks_like_unknown_subcommand(&stdout)))
    {
        StatusProbe::Unsupported
    } else {
        StatusProbe::Unauthenticated
    };
    stdout.fill(0);
    stderr.fill(0);
    outcome
}

fn looks_like_unknown_subcommand(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let lower = text.to_ascii_lowercase();
    [
        "unknown command",
        "unknown subcommand",
        "unrecognized command",
        "unrecognized subcommand",
        "no such command",
        "no such subcommand",
    ]
    .iter()
    .any(|m| lower.contains(m))
}

/// Parses OpenCode v2 `opencode auth list --format json`, treating only stored
/// `type == "credential"` connections (not `environment` or `needs_auth`) as CLI login.
fn parse_opencode_auth_list_json(stdout: &[u8]) -> Option<bool> {
    let val: serde_json::Value = serde_json::from_slice(stdout).ok()?;
    let items = val.as_array()?;
    let authed = items.iter().any(|entry| {
        entry
            .get("connections")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|conns| {
                conns.iter().any(|c| {
                    c.get("type").and_then(serde_json::Value::as_str) == Some("credential")
                        && !matches!(
                            c.pointer("/status/status")
                                .and_then(serde_json::Value::as_str),
                            Some("needs_auth" | "expired" | "error" | "invalid")
                        )
                })
            })
    });
    Some(authed)
}

fn parse_status_stdout(stdout: &[u8]) -> Option<bool> {
    let trimmed = std::str::from_utf8(stdout).ok()?.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('{') {
        let mut scanner = ByteScanner::new(trimmed.as_bytes(), MAX_PROBE_STDOUT_BYTES);
        return scanner.find_bool_key(STATUS_BOOL_KEYS);
    }
    let mut lower = trimmed.to_ascii_lowercase();
    let res = if [
        "not signed in",
        "not logged in",
        "not authenticated",
        "unauthenticated",
        "signed out",
        "logged out",
        "no active",
        "token expired",
        "session expired",
        "credentials expired",
        "login expired",
        "authenticated: false",
        "logged in: false",
        "signed in: false",
    ]
    .iter()
    .any(|neg| lower.contains(neg))
    {
        Some(false)
    } else if ["signed in", "logged in", "authenticated"]
        .iter()
        .any(|pos| lower.contains(pos))
    {
        Some(true)
    } else {
        None
    };
    lower.clear();
    res
}

/// Unbuffered single-byte JSON structural scanner that inspects only top-level key names and
/// value shapes (never accumulating or retaining raw token/secret string values).
struct ByteScanner<R> {
    reader: R,
    remaining: usize,
    peeked: Option<u8>,
}

impl<R: Read> ByteScanner<R> {
    fn new(reader: R, budget: usize) -> Self {
        Self {
            reader,
            remaining: budget,
            peeked: None,
        }
    }

    fn next_byte(&mut self) -> Option<u8> {
        if let Some(b) = self.peeked.take() {
            return Some(b);
        }
        if self.remaining == 0 {
            return None;
        }
        let mut cell = [0u8; 1];
        match self.reader.read(&mut cell) {
            Ok(1) => {
                self.remaining -= 1;
                Some(cell[0])
            }
            _ => None,
        }
    }

    fn next_non_ws(&mut self) -> Option<u8> {
        loop {
            let b = self.next_byte()?;
            if !matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                return Some(b);
            }
        }
    }

    /// Reads a JSON object key after its opening `"`, returning `None` on malformed/EOF input.
    /// Keys exceeding `MAX_JSON_KEY_BYTES` or containing escapes are drained and marked `false`.
    fn read_key(&mut self, buf: &mut [u8; MAX_JSON_KEY_BYTES]) -> Option<Option<usize>> {
        let mut len = 0usize;
        let mut exact = true;
        loop {
            let b = self.next_byte()?;
            match b {
                b'"' => return Some(exact.then_some(len)),
                b'\\' => {
                    exact = false;
                    let _ = self.next_byte()?;
                }
                _ if b < 0x20 => return None,
                _ => {
                    if exact && len < buf.len() {
                        buf[len] = b;
                        len += 1;
                    } else {
                        exact = false;
                    }
                }
            }
        }
    }

    fn skip_string_body(&mut self) -> bool {
        loop {
            let Some(b) = self.next_byte() else {
                return false;
            };
            match b {
                b'"' => return true,
                b'\\' => {
                    if self.next_byte().is_none() {
                        return false;
                    }
                }
                _ if b < 0x20 => return false,
                _ => {}
            }
        }
    }

    fn skip_value(&mut self, first: u8, depth: usize) -> bool {
        if depth > MAX_JSON_DEPTH {
            return false;
        }
        match first {
            b'"' => self.skip_string_body(),
            b'{' | b'[' => {
                let close = if first == b'{' { b'}' } else { b']' };
                let Some(mut b) = self.next_non_ws() else {
                    return false;
                };
                if b == close {
                    return true;
                }
                loop {
                    if first == b'{' {
                        if b != b'"' || !self.skip_string_body() {
                            return false;
                        }
                        if self.next_non_ws() != Some(b':') {
                            return false;
                        }
                        let Some(vf) = self.next_non_ws() else {
                            return false;
                        };
                        b = vf;
                    }
                    if !self.skip_value(b, depth + 1) {
                        return false;
                    }
                    match self.next_non_ws() {
                        Some(b',') => {
                            let Some(nb) = self.next_non_ws() else {
                                return false;
                            };
                            b = nb;
                        }
                        Some(c) if c == close => return true,
                        _ => return false,
                    }
                }
            }
            _ => loop {
                match self.next_byte() {
                    Some(b) if matches!(b, b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n') => {
                        self.peeked = Some(b);
                        return true;
                    }
                    Some(_) => {}
                    None => return false,
                }
            },
        }
    }

    fn scan_top_level<T>(
        &mut self,
        mut inspect: impl FnMut(&mut Self, Option<&[u8]>, u8) -> Result<Option<T>, ()>,
    ) -> Option<T> {
        if self.next_non_ws()? != b'{' {
            return None;
        }
        let mut tok = self.next_non_ws()?;
        if tok == b'}' {
            return None;
        }
        let mut key_buf = [0u8; MAX_JSON_KEY_BYTES];
        loop {
            if tok != b'"' {
                return None;
            }
            let key_len = self.read_key(&mut key_buf)?;
            if self.next_non_ws()? != b':' {
                key_buf.fill(0);
                return None;
            }
            let val_first = self.next_non_ws()?;
            let key_slice = key_len.map(|n| &key_buf[..n]);
            let step = inspect(self, key_slice, val_first);
            key_buf.fill(0);
            match step {
                Ok(Some(found)) => return Some(found),
                Ok(None) => {}
                Err(()) => return None,
            }
            match self.next_non_ws()? {
                b',' => tok = self.next_non_ws()?,
                _ => return None,
            }
        }
    }

    fn find_bool_key(&mut self, keys: &[&str]) -> Option<bool> {
        self.scan_top_level(|sc, key, first| {
            let matches_key = key.is_some_and(|k| keys.iter().any(|w| w.as_bytes() == k));
            if matches_key && (first == b't' || first == b'f') {
                let (rest, val): (&[u8], bool) = if first == b't' {
                    (b"rue", true)
                } else {
                    (b"alse", false)
                };
                for &expected in rest {
                    if sc.next_byte() != Some(expected) {
                        return Err(());
                    }
                }
                return match sc.next_byte() {
                    Some(b',' | b'}' | b' ' | b'\t' | b'\r' | b'\n') => Ok(Some(val)),
                    _ => Err(()),
                };
            }
            if sc.skip_value(first, 0) {
                Ok(None)
            } else {
                Err(())
            }
        })
    }
}

fn open_regular_file(path: &Path) -> Option<File> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() < 4 {
        return None;
    }
    File::open(path).ok()
}

fn json_file_has_non_empty_string_key(path: &Path, keys: &[&str]) -> bool {
    let Some(file) = open_regular_file(path) else {
        return false;
    };
    let mut scanner = ByteScanner::new(file, MAX_AUTH_FILE_SCAN_BYTES);
    scanner
        .scan_top_level(|sc, key, first| {
            let matches_key = key.is_some_and(|k| keys.iter().any(|w| w.as_bytes() == k));
            if matches_key && first == b'"' {
                // Skip only leading spaces and stop at the first non-space byte so empty or
                // blank values fail closed without reading the token payload.
                return loop {
                    match sc.next_byte() {
                        Some(b'"') => break Ok(None),
                        Some(b' ') => continue,
                        Some(b) if b > 0x20 => break Ok(Some(true)),
                        _ => break Err(()),
                    }
                };
            }
            if sc.skip_value(first, 0) {
                Ok(None)
            } else {
                Err(())
            }
        })
        .unwrap_or(false)
}

fn json_file_has_non_empty_object_entry(path: &Path) -> bool {
    let Some(file) = open_regular_file(path) else {
        return false;
    };
    let mut scanner = ByteScanner::new(file, MAX_AUTH_FILE_SCAN_BYTES);
    scanner
        .scan_top_level(|sc, _key, first| {
            if first == b'{' {
                return match sc.next_non_ws() {
                    Some(b'"') => Ok(Some(true)),
                    Some(b'}') => Ok(None),
                    _ => Err(()),
                };
            }
            if sc.skip_value(first, 0) {
                Ok(None)
            } else {
                Err(())
            }
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_and_opencode_parsers_reject_expired_and_false_credentials() {
        for neg in [
            "Signed in (token expired)",
            "Session expired; please log in",
            "Credentials expired",
            "Login expired",
            "Authenticated: false",
            "Logged in: false",
            "Signed in: false",
        ] {
            assert_eq!(parse_status_stdout(neg.as_bytes()), Some(false), "{neg}");
        }
        assert_eq!(parse_status_stdout(b"Signed in as user"), Some(true));
        for bad_status in ["needs_auth", "expired", "error", "invalid"] {
            let payload = format!(
                r#"[{{"id":"openai","connections":[{{"type":"credential","status":{{"status":"{bad_status}"}}}}]}}]"#
            );
            assert_eq!(
                parse_opencode_auth_list_json(payload.as_bytes()),
                Some(false),
                "{bad_status}"
            );
        }
        assert_eq!(
            parse_opencode_auth_list_json(
                br#"[{"id":"openai","connections":[{"type":"credential","status":{"status":"connected"}}]}]"#
            ),
            Some(true)
        );
    }
}
