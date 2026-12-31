//! Supervised Claude Code `stream-json` subprocess transport: `ChildProcessGroup` PGID isolation,
//! post-scrub scoped `ANTHROPIC_API_KEY` injection, `CLAUDE_CODE_DISABLE_CRON=1` isolation, `0600`
//! ephemeral `--mcp-config` / prompt files (zero mutation of `~/.claude/*`), bounded NDJSON line
//! reader, `control_request` <-> `control_response` routing, and crash/resume recovery.

pub use crate::auth::ClaudeAuthStatus;
use crate::auth::{
    build_claude_auth_status, missing_api_key_error, missing_cli_login_error,
    probe_claude_cli_login, AuthStatusInput, ResolvedApiKey, ANTHROPIC_AUTH_TOKEN_ENV,
    CLAUDE_CODE_OAUTH_TOKEN_ENV,
};
use crate::bridge::{
    default_key_fp8_host_salt, resolve_loopback_mcp_bearer_mount, shell_single_quote,
    validate_private_bridge_file, AgentEventSink, ApiKeySource, EffectiveCredentialMode,
    HookEventKind, ReportContext, UsageBridge,
};
use crate::config::{
    claude_runtime_descriptor, ClaudeCredentialMode, ClaudeEffort, ClaudeRuntimeConfig,
    ClaudeSystemPromptMode, ANTHROPIC_API_KEY_ENV, CLAUDE_DISABLE_CRON_ENV,
    CLAUDE_ENABLE_FILE_CHECKPOINTING_ENV, PLUGIN_NAME,
};
use crate::epoch_now_ms;
use crate::protocol::{
    encode_control_interrupt, encode_control_response, encode_control_rewind_files,
    encode_control_set_model, encode_steer_message, encode_user_message, ClaudeStreamParser,
    PendingControlRequest, ProtocolOutput, StreamParserConfig, MAX_NDJSON_LINE_BYTES,
    MAX_STDERR_TAIL_BYTES,
};
use crate::usage::{
    api_key_credential, claude_bucket_keys, ingest_transcript_events, scan_projects_dir,
    subscription_credential, subscription_window_profiles, LiteralRedactor, TranscriptCursor,
    TranscriptScanContext, TranscriptScanResult,
};
use impromptu_core::agent::wire::{
    agent_origin, AgentEvent, AgentRuntimeDescriptor, AgentSessionSpec, CancelReason,
    CredentialBinding, DoorClass, InteractionDecision, InteractionVerdict, McpMountSpec,
    McpMountTransport, RuntimeSessionHandle, RuntimeUsageSnapshot, SessionCheckpoint,
    SessionOpenMode, SteerInput, TurnCompletionStatus, TurnInput,
};
use crate::child::{inject_scoped_std_child_env, scrub_std_child_env, ChildProcessGroup};
use impromptu_core::lock_or_recover;
use impromptu_core::redact::{unregister_secret_literal, ScopedSecretEnv, ZeroizingSecret};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot, Mutex as AsyncMutex};

const STDIN_QUEUE_CAPACITY: usize = 256;
const DEFAULT_REWIND_TIMEOUT_MS: u64 = 5_000;
const CLOSE_EXIT_GRACE_MS: u64 = 300;
const MAX_LIVE_DEDUP_KEYS: usize = 32_768;

#[derive(Default)]
struct BoundedDedupSet {
    set: BTreeSet<String>,
    order: VecDeque<String>,
}

impl BoundedDedupSet {
    fn insert(&mut self, key: String) {
        if key.is_empty() || self.set.contains(&key) {
            return;
        }
        while self.set.len() >= MAX_LIVE_DEDUP_KEYS {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.set.remove(&oldest);
        }
        self.set.insert(key.clone());
        self.order.push_back(key);
    }

    fn extend_from_set(&mut self, keys: &BTreeSet<String>) {
        for k in keys {
            self.insert(k.clone());
        }
    }

    fn contains(&self, key: &str) -> bool {
        self.set.contains(key)
    }
}

static SESSION_NONCE: AtomicU64 = AtomicU64::new(1);

pub type SecretLookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

fn secret_slot_for_session(handle_id: &str) -> String {
    format!("plugins.claude.session.{handle_id}.anthropic_api_key")
}

fn mcp_bearer_slot_for_session(handle_id: &str) -> String {
    format!("plugins.claude.session.{handle_id}.mcp_bearer")
}

fn resolve_mcp_bearer_env(
    spec: &AgentSessionSpec,
) -> Result<Option<(String, String, ZeroizingSecret)>, String> {
    let Some((bound_idx, bound_name, token)) =
        resolve_loopback_mcp_bearer_mount(&spec.mcp_mounts, spec.bridges.as_ref())?
    else {
        return Ok(None);
    };
    let bound_suffix = sanitize_env_suffix(&bound_name);
    let var = format!("IMP_MCP_BEARER_{bound_suffix}");
    let var_ref_prefix = format!("${{{var}");
    let contains_var_ref = |s: &str| {
        s.match_indices(&var_ref_prefix).any(|(pos, _)| {
            !s.as_bytes()
                .get(pos + var_ref_prefix.len())
                .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
        })
    };
    for (idx, mount) in spec.mcp_mounts.iter().enumerate() {
        if idx == bound_idx {
            continue;
        }
        let name = mount.name.trim();
        if mount.has_bearer_auth && sanitize_env_suffix(name) == bound_suffix {
            return Err(format!(
                "MCP mount '{name}' collides with bearer-bound loopback mount '{bound_name}' ({var})"
            ));
        }
        let references_bearer = match &mount.transport {
            McpMountTransport::StreamableHttp { url } => contains_var_ref(url),
            McpMountTransport::Stdio { command, args } => {
                contains_var_ref(command) || args.iter().any(|a| contains_var_ref(a))
            }
            McpMountTransport::UnixSocket { path } => contains_var_ref(path),
        };
        if references_bearer {
            return Err(format!(
                "MCP mount '{name}' must not reference loopback bearer env var '{var}'"
            ));
        }
    }
    Ok(Some((bound_name, var, token)))
}

/// Runtime options for [`ClaudeRuntime`] supporting both live CLI discovery and hermetic tests.
#[derive(Clone)]
pub struct ClaudeRuntimeOptions {
    pub config: ClaudeRuntimeConfig,
    pub host_salt: Vec<u8>,
    pub secret_lookup: SecretLookup,
    pub secret_lookup_source: ApiKeySource,
    pub runtime_dir: Option<PathBuf>,
    pub projects_dir: Option<PathBuf>,
    pub child_env: BTreeMap<String, String>,
    pub host_label: String,
    pub default_account_id: Option<String>,
    pub subscription_plan: Option<String>,
    pub runtime_version: Option<String>,
    pub rewind_timeout_ms: u64,
}

impl Default for ClaudeRuntimeOptions {
    fn default() -> Self {
        Self {
            config: ClaudeRuntimeConfig::default(),
            host_salt: default_key_fp8_host_salt(),
            secret_lookup: Arc::new(|key| {
                if key == ANTHROPIC_API_KEY_ENV {
                    std::env::var(ANTHROPIC_API_KEY_ENV)
                        .ok()
                        .filter(|v| !v.trim().is_empty())
                } else {
                    None
                }
            }),
            secret_lookup_source: ApiKeySource::Environment,
            runtime_dir: None,
            projects_dir: None,
            child_env: BTreeMap::new(),
            host_label: "local".to_string(),
            default_account_id: None,
            subscription_plan: None,
            runtime_version: None,
            rewind_timeout_ms: DEFAULT_REWIND_TIMEOUT_MS,
        }
    }
}

fn generate_session_uuid(seed_tag: &str) -> String {
    let seq = SESSION_NONCE.fetch_add(1, Ordering::Relaxed);
    let mut h = Sha256::new();
    h.update(b"impromptu:claude:session:v1:");
    h.update(seed_tag.as_bytes());
    h.update(std::process::id().to_le_bytes());
    h.update(epoch_now_ms().to_le_bytes());
    h.update(seq.to_le_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&h.finalize()[..16]);
    // Set RFC 4122 version 4 and variant 1 bits so strict `--session-id` UUID checks accept it.
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{}-{}-{}-{}-{}",
        hex::encode(&bytes[0..4]),
        hex::encode(&bytes[4..6]),
        hex::encode(&bytes[6..8]),
        hex::encode(&bytes[8..10]),
        hex::encode(&bytes[10..16]),
    )
}

fn validate_runtime_session_id(label: &str, raw: &str) -> Result<String, String> {
    let s = raw.trim();
    if s.is_empty() || s.len() > 128 {
        return Err(format!("{label}: must be 1..=128 chars"));
    }
    if s.starts_with('-') {
        return Err(format!("{label}: '{s}' must not start with '-'"));
    }
    if s.bytes()
        .any(|b| b < 0x20 || b == 0x7f || b == b'/' || b == b'\\')
    {
        return Err(format!(
            "{label}: '{s}' must not contain path separators or control characters"
        ));
    }
    Ok(s.to_string())
}

fn sanitize_env_suffix(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect()
}

/// Serializes per-session [`McpMountSpec`]s into Claude Code's `--mcp-config` JSON format without
/// embedding plaintext bearer tokens (referencing `${IMP_MCP_BEARER_<NAME>}` when `has_bearer_auth`
/// is set) and without touching `~/.claude/settings.json` or `<cwd>/.mcp.json`.
pub fn build_mcp_config_json(mounts: &[McpMountSpec]) -> Result<Value, String> {
    let mut servers = Map::with_capacity(mounts.len());
    for mount in mounts {
        let name = mount.name.trim();
        if name.is_empty() {
            return Err("mcp_mounts[].name must not be empty".into());
        }
        if name.contains("__") {
            return Err(format!("mcp_mounts[].name '{name}' must not contain '__'"));
        }
        let entry = match &mount.transport {
            McpMountTransport::StreamableHttp { url } => {
                let u = url.trim();
                if u.is_empty() {
                    return Err(format!("mcp_mounts.{name}.url must not be empty"));
                }
                let mut obj = Map::new();
                obj.insert("type".to_string(), Value::String("http".to_string()));
                obj.insert("url".to_string(), Value::String(u.to_string()));
                if mount.has_bearer_auth {
                    let var = format!("IMP_MCP_BEARER_{}", sanitize_env_suffix(name));
                    obj.insert(
                        "headers".to_string(),
                        json!({ "Authorization": format!("Bearer ${{{var}}}") }),
                    );
                }
                Value::Object(obj)
            }
            McpMountTransport::Stdio { command, args } => {
                let c = command.trim();
                if c.is_empty() {
                    return Err(format!("mcp_mounts.{name}.command must not be empty"));
                }
                json!({
                    "type": "stdio",
                    "command": c,
                    "args": args,
                })
            }
            McpMountTransport::UnixSocket { path } => {
                let p = path.trim();
                if p.is_empty() {
                    return Err(format!("mcp_mounts.{name}.path must not be empty"));
                }
                json!({
                    "type": "unix",
                    "path": p,
                })
            }
        };
        if servers.insert(name.to_string(), entry).is_some() {
            return Err(format!("duplicate mcp_mounts[].name '{name}'"));
        }
    }
    Ok(json!({ "mcpServers": Value::Object(servers) }))
}

/// Serializes the coordinator's ephemeral `0600` hook relay script into Claude Code's `--settings`
/// JSON shape (merged per-session without touching `~/.claude/settings.json` or repo settings, and
/// with zero secrets in `argv` or the settings file).
pub fn build_hooks_settings_json(
    hook_script_path: &Path,
    subscribed_hooks: &[String],
) -> Result<Value, String> {
    let meta = validate_private_bridge_file(hook_script_path, "hook_script_path")?;
    if meta.len() == 0 {
        return Err(format!(
            "hook_script_path '{}' must not be empty",
            hook_script_path.display()
        ));
    }
    let quoted_script = shell_single_quote(&hook_script_path.to_string_lossy());
    let mut hooks = Map::new();
    for raw in subscribed_hooks {
        let kind = HookEventKind::parse(raw)?;
        let ev = kind.as_str();
        hooks.insert(
            ev.to_string(),
            json!([{
                "hooks": [{
                    "type": "command",
                    "command": format!("/bin/sh {quoted_script} {ev}"),
                }]
            }]),
        );
    }
    Ok(json!({ "hooks": Value::Object(hooks) }))
}

/// Owns a session's `0700` ephemeral directory and `0600` config/prompt files, removing them on
/// explicit close or drop. Never writes inside `~/.claude/` or the workspace `cwd`.
pub struct EphemeralSessionFiles {
    dir: PathBuf,
    pub mcp_config_path: Option<PathBuf>,
    pub hooks_settings_path: Option<PathBuf>,
    pub system_prompt_path: Option<PathBuf>,
    pub system_prompt_mode: ClaudeSystemPromptMode,
    cleaned: bool,
}

fn write_secret_mode_file(path: &Path, contents: &[u8]) -> Result<(), String> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(path)
        .map_err(|e| format!("create ephemeral file '{}': {e}", path.display()))?;
    file.write_all(contents)
        .map_err(|e| format!("write ephemeral file '{}': {e}", path.display()))?;
    file.sync_all()
        .map_err(|e| format!("sync ephemeral file '{}': {e}", path.display()))?;
    Ok(())
}

fn set_dir_mode_0700(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("chmod 0700 '{}': {e}", path.display()))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

impl EphemeralSessionFiles {
    pub fn create(
        runtime_root: Option<&Path>,
        session_id: &str,
        cfg: &ClaudeRuntimeConfig,
        spec: &AgentSessionSpec,
    ) -> Result<Self, String> {
        let nonce = SESSION_NONCE.fetch_add(1, Ordering::Relaxed);
        let safe_sid: String = session_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            .take(40)
            .collect();
        let dir = match runtime_root {
            Some(root) => {
                let agents_dir = root.join("agents");
                fs::create_dir_all(&agents_dir)
                    .map_err(|e| format!("create '{}': {e}", agents_dir.display()))?;
                let d =
                    agents_dir.join(format!("claude-{safe_sid}-{}-{nonce}", std::process::id()));
                fs::create_dir(&d).map_err(|e| format!("create '{}': {e}", d.display()))?;
                d
            }
            None => tempfile::Builder::new()
                .prefix(&format!("imp-claude-{safe_sid}-"))
                .tempdir()
                .map_err(|e| format!("create ephemeral session tempdir: {e}"))?
                .keep(),
        };
        set_dir_mode_0700(&dir)?;

        let mut holder = Self {
            dir,
            mcp_config_path: None,
            hooks_settings_path: None,
            system_prompt_path: None,
            system_prompt_mode: cfg.system_prompt_mode,
            cleaned: false,
        };

        if !spec.mcp_mounts.is_empty() {
            let mcp_json = build_mcp_config_json(&spec.mcp_mounts)?;
            let bytes = serde_json::to_vec(&mcp_json)
                .map_err(|e| format!("serialize mcp-config.json: {e}"))?;
            let path = holder.dir.join("mcp-config.json");
            write_secret_mode_file(&path, &bytes)?;
            holder.mcp_config_path = Some(path);
        }

        if let Some(raw_hook) = spec
            .bridges
            .as_ref()
            .and_then(|b| b.hook_script_path.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if !spec.subscribed_hooks.is_empty() {
                let hooks_json =
                    build_hooks_settings_json(Path::new(raw_hook), &spec.subscribed_hooks)?;
                let bytes = serde_json::to_vec(&hooks_json)
                    .map_err(|e| format!("serialize hooks-settings.json: {e}"))?;
                let path = holder.dir.join("hooks-settings.json");
                write_secret_mode_file(&path, &bytes)?;
                holder.hooks_settings_path = Some(path);
            }
        }

        if let Some((mode, prompt_text)) = cfg.resolved_system_prompt(spec) {
            let path = holder.dir.join("system-prompt.txt");
            write_secret_mode_file(&path, prompt_text.as_bytes())?;
            holder.system_prompt_mode = mode;
            holder.system_prompt_path = Some(path);
        }

        Ok(holder)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn cleanup(&mut self) {
        if self.cleaned {
            return;
        }
        self.cleaned = true;
        if let Some(p) = self.mcp_config_path.take() {
            let _ = fs::remove_file(p);
        }
        if let Some(p) = self.hooks_settings_path.take() {
            let _ = fs::remove_file(p);
        }
        if let Some(p) = self.system_prompt_path.take() {
            let _ = fs::remove_file(p);
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Drop for EphemeralSessionFiles {
    fn drop(&mut self) {
        self.cleanup();
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpawnMode {
    Create { session_id: String },
    Resume { session_id: String },
    Fork { source_session_id: String },
}

/// Builds the exact Claude Code `stream-json` CLI argument vector (zero secrets in `argv`).
pub fn build_claude_argv(
    mode: &SpawnMode,
    cfg: &ClaudeRuntimeConfig,
    spec: &AgentSessionSpec,
    effective_model: &str,
    effective_effort: ClaudeEffort,
    files: &EphemeralSessionFiles,
) -> Vec<String> {
    let mut args = vec![
        "-p".to_string(),
        "--output-format".to_string(),
        "stream-json".to_string(),
        "--input-format".to_string(),
        "stream-json".to_string(),
        "--verbose".to_string(),
        "--permission-prompt-tool".to_string(),
        "stdio".to_string(),
    ];
    if cfg.include_partial_messages {
        args.push("--include-partial-messages".to_string());
    }
    if cfg.include_hook_events {
        args.push("--include-hook-events".to_string());
    }
    match mode {
        SpawnMode::Create { session_id } => {
            args.push("--session-id".to_string());
            args.push(session_id.clone());
        }
        SpawnMode::Resume { session_id } => {
            args.push("--resume".to_string());
            args.push(session_id.clone());
        }
        SpawnMode::Fork { source_session_id } => {
            args.push("--resume".to_string());
            args.push(source_session_id.clone());
            args.push("--fork-session".to_string());
        }
    }
    args.push("--model".to_string());
    args.push(effective_model.to_string());
    args.push("--effort".to_string());
    args.push(effective_effort.as_str().to_string());
    args.push("--permission-mode".to_string());
    args.push(cfg.permission_mode.as_str().to_string());
    if let Some(budget) = cfg.max_budget_usd {
        args.push("--max-budget-usd".to_string());
        args.push(format!("{budget}"));
    }
    if !cfg.allowed_tools.is_empty() {
        args.push("--allowedTools".to_string());
        args.push(cfg.allowed_tools.join(","));
    }
    let mut disallowed: Vec<String> = cfg.disallowed_tools.clone();
    for denied in &spec.tool_policy.denied_tools {
        let d = denied.trim();
        if !d.is_empty() && !d.starts_with('-') && !disallowed.iter().any(|x| x == d) {
            disallowed.push(d.to_string());
        }
    }
    if !disallowed.is_empty() {
        args.push("--disallowedTools".to_string());
        args.push(disallowed.join(","));
    }
    if let Some(prompt_path) = &files.system_prompt_path {
        let flag = match files.system_prompt_mode {
            ClaudeSystemPromptMode::Append => "--append-system-prompt-file",
            ClaudeSystemPromptMode::Replace => "--system-prompt-file",
            ClaudeSystemPromptMode::Default => "",
        };
        if !flag.is_empty() {
            args.push(flag.to_string());
            args.push(prompt_path.to_string_lossy().to_string());
        }
    }
    if cfg.is_isolated(spec) {
        args.push("--setting-sources".to_string());
        args.push(String::new());
    } else if !cfg.has_default_setting_sources() {
        let csv = cfg
            .setting_sources
            .iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join(",");
        args.push("--setting-sources".to_string());
        args.push(csv);
    }
    if let Some(settings_path) = &files.hooks_settings_path {
        args.push("--settings".to_string());
        args.push(settings_path.to_string_lossy().to_string());
    }
    if let Some(mcp_path) = &files.mcp_config_path {
        args.push("--mcp-config".to_string());
        args.push(mcp_path.to_string_lossy().to_string());
    }
    if cfg.should_use_strict_mcp(spec) {
        args.push("--strict-mcp-config".to_string());
    }
    args.extend(cfg.extra_args.iter().cloned());
    args
}

fn append_bounded_tail(buf: &mut Vec<u8>, chunk: &[u8], cap: usize) {
    if chunk.len() >= cap {
        buf.clear();
        buf.extend_from_slice(&chunk[chunk.len() - cap..]);
        return;
    }
    let excess = buf.len().saturating_add(chunk.len()).saturating_sub(cap);
    if excess > 0 {
        buf.drain(..excess);
    }
    buf.extend_from_slice(chunk);
}

enum NextLine {
    Line(Vec<u8>),
    Oversized(usize),
    Eof,
}

/// Bounded streaming NDJSON reader: buffers partial lines across arbitrary chunk splits and drains
/// lines exceeding `max_bytes` in O(1) memory without panicking.
struct BoundedNdjsonReader<R> {
    reader: R,
    chunk: [u8; 8192],
    chunk_pos: usize,
    chunk_len: usize,
    buf: Vec<u8>,
    max_bytes: usize,
    discarding_len: Option<usize>,
    eof: bool,
}

impl<R: AsyncRead + Unpin> BoundedNdjsonReader<R> {
    fn new(reader: R, max_bytes: usize) -> Self {
        Self {
            reader,
            chunk: [0u8; 8192],
            chunk_pos: 0,
            chunk_len: 0,
            buf: Vec::with_capacity(4096),
            max_bytes,
            discarding_len: None,
            eof: false,
        }
    }

    async fn next_line(&mut self) -> std::io::Result<NextLine> {
        loop {
            if self.chunk_pos < self.chunk_len {
                let slice = &self.chunk[self.chunk_pos..self.chunk_len];
                if let Some(rel_nl) = slice.iter().position(|&b| b == b'\n') {
                    let seg = &slice[..rel_nl];
                    self.chunk_pos += rel_nl + 1;
                    if let Some(prev) = self.discarding_len.take() {
                        return Ok(NextLine::Oversized(prev.saturating_add(seg.len())));
                    }
                    if self.buf.len().saturating_add(seg.len()) > self.max_bytes {
                        let total = self.buf.len().saturating_add(seg.len());
                        self.buf.clear();
                        return Ok(NextLine::Oversized(total));
                    }
                    self.buf.extend_from_slice(seg);
                    if self.buf.last() == Some(&b'\r') {
                        self.buf.pop();
                    }
                    return Ok(NextLine::Line(std::mem::take(&mut self.buf)));
                }
                self.chunk_pos = self.chunk_len;
                if let Some(prev) = self.discarding_len.as_mut() {
                    *prev = prev.saturating_add(slice.len());
                } else if self.buf.len().saturating_add(slice.len()) > self.max_bytes {
                    let total = self.buf.len().saturating_add(slice.len());
                    self.buf.clear();
                    self.discarding_len = Some(total);
                } else {
                    self.buf.extend_from_slice(slice);
                }
                continue;
            }

            if self.eof {
                if let Some(total) = self.discarding_len.take() {
                    return Ok(NextLine::Oversized(total));
                }
                if !self.buf.is_empty() {
                    if self.buf.last() == Some(&b'\r') {
                        self.buf.pop();
                    }
                    return Ok(NextLine::Line(std::mem::take(&mut self.buf)));
                }
                return Ok(NextLine::Eof);
            }

            let n = self.reader.read(&mut self.chunk).await?;
            if n == 0 {
                self.eof = true;
            } else {
                self.chunk_pos = 0;
                self.chunk_len = n;
            }
        }
    }
}

struct ControlReplyResult {
    ok: bool,
    payload: Value,
    error: Option<String>,
}

struct OutputDispatchCtx<'a> {
    sess: &'a Arc<Mutex<SessionInner>>,
    generation: u64,
    turn_id: Option<&'a str>,
    events: &'a AgentEventSink,
    stdin_tx: &'a mpsc::Sender<String>,
    now: i64,
}

struct LiveChild {
    generation: u64,
    pid: u32,
    group: Arc<Mutex<Option<ChildProcessGroup>>>,
    stdin_tx: Option<mpsc::Sender<String>>,
    reader_task: Option<tokio::task::JoinHandle<()>>,
    intentional_stop: Arc<Mutex<bool>>,
}

impl LiveChild {
    fn signal_term(&self) {
        if let Some(g) = lock_or_recover(&self.group).as_ref() {
            g.signal_term();
        }
    }

    fn kill_group(&self) {
        if let Some(g) = lock_or_recover(&self.group).as_mut() {
            g.kill_group();
        }
    }
}

struct SessionInner {
    handle_id: String,
    native_session_id: String,
    spec: AgentSessionSpec,
    cfg: ClaudeRuntimeConfig,
    effective_credential: EffectiveCredentialMode,
    effort: ClaudeEffort,
    parser: ClaudeStreamParser,
    events: AgentEventSink,
    files: EphemeralSessionFiles,
    next_generation: u64,
    next_control_seq: u64,
    child: Option<LiveChild>,
    pending_interactions: BTreeMap<String, PendingControlRequest>,
    pending_control_replies: BTreeMap<String, oneshot::Sender<ControlReplyResult>>,
    always_allow_rules: BTreeSet<String>,
    checkpoints: Vec<SessionCheckpoint>,
    observed_checkpoint_refs: BTreeSet<String>,
    transcript_cursors: Vec<TranscriptCursor>,
    last_activity_ms: i64,
    disconnected: bool,
    closing: bool,
}

impl SessionInner {
    fn can_sticky_allow(&self, tool_name: &str, door: DoorClass) -> bool {
        door != DoorClass::OneWay
            && !self
                .spec
                .tool_policy
                .always_ask_tools
                .iter()
                .any(|t| t == tool_name)
            && !self
                .spec
                .tool_policy
                .denied_tools
                .iter()
                .any(|t| t == tool_name)
            && !self.cfg.disallowed_tools.iter().any(|t| t == tool_name)
    }

    fn alloc_control_id(&mut self, prefix: &str) -> String {
        self.next_control_seq += 1;
        format!("imp_{prefix}_{}", self.next_control_seq)
    }

    fn record_checkpoint(&mut self, ckpt: &SessionCheckpoint) {
        if let Some(r) = &ckpt.runtime_ref {
            self.observed_checkpoint_refs.insert(r.clone());
        }
        if !self
            .checkpoints
            .iter()
            .any(|c| c.checkpoint_id == ckpt.checkpoint_id)
        {
            self.checkpoints.push(ckpt.clone());
        }
    }
}

/// Native Claude Code peer agent runtime (`[contracts] agent_runtime = 1`).
#[derive(Clone)]
pub struct ClaudeRuntime {
    descriptor: AgentRuntimeDescriptor,
    config: Arc<RwLock<ClaudeRuntimeConfig>>,
    opts: Arc<ClaudeRuntimeOptions>,
    scoped_secrets: Option<Arc<[ScopedSecretEnv]>>,
    sessions: Arc<Mutex<BTreeMap<String, Arc<Mutex<SessionInner>>>>>,
    shutdown_gate: Arc<AsyncMutex<()>>,
    live_dedup_keys: Arc<Mutex<BoundedDedupSet>>,
    usage: UsageBridge,
}

impl ClaudeRuntime {
    pub fn new(mut opts: ClaudeRuntimeOptions) -> Result<Self, String> {
        opts.config = opts.config.validated()?;
        if opts.host_salt.is_empty() {
            return Err("ClaudeRuntimeOptions.host_salt must not be empty".into());
        }
        for k in opts.child_env.keys() {
            if k.eq_ignore_ascii_case(ANTHROPIC_API_KEY_ENV) {
                return Err(format!(
                    "pass {ANTHROPIC_API_KEY_ENV} via secret_lookup, never child_env"
                ));
            }
        }
        let descriptor = claude_runtime_descriptor(&opts.config, opts.runtime_version.clone())?;
        let config = Arc::new(RwLock::new(opts.config.clone()));
        Ok(Self {
            descriptor,
            config,
            opts: Arc::new(opts),
            scoped_secrets: None,
            sessions: Arc::new(Mutex::new(BTreeMap::new())),
            shutdown_gate: Arc::new(AsyncMutex::new(())),
            live_dedup_keys: Arc::new(Mutex::new(BoundedDedupSet::default())),
            usage: UsageBridge::new(),
        })
    }

    pub fn with_defaults() -> Result<Self, String> {
        Self::new(ClaudeRuntimeOptions::default())
    }

    /// Attaches declared `SecretStore` [`ScopedSecretEnv`] bindings (e.g. from in-process
    /// `launch.spec.scoped_secrets`), resolving credentials exclusively from `scoped_secrets`.
    pub fn with_scoped_secrets(mut self, scoped_secrets: Vec<ScopedSecretEnv>) -> Self {
        let declared: Vec<ScopedSecretEnv> = scoped_secrets
            .into_iter()
            .filter(|s| s.env_var() == ANTHROPIC_API_KEY_ENV)
            .collect();
        self.scoped_secrets = Some(Arc::from(declared));
        self
    }

    pub fn config(&self) -> ClaudeRuntimeConfig {
        self.config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn update_config(&self, next: ClaudeRuntimeConfig) -> Result<(), String> {
        let validated = next.validated()?;
        *self.config.write().unwrap_or_else(|e| e.into_inner()) = validated;
        Ok(())
    }

    pub fn current_descriptor(&self) -> Result<AgentRuntimeDescriptor, String> {
        claude_runtime_descriptor(&self.config(), self.opts.runtime_version.clone())
    }

    pub fn usage_bridge(&self) -> &UsageBridge {
        &self.usage
    }

    pub fn open_session_count(&self) -> usize {
        lock_or_recover(&self.sessions).len()
    }

    /// Returns the ephemeral `0700` session directory while `runtime_session_id` is open.
    pub fn session_ephemeral_dir(&self, runtime_session_id: &str) -> Option<PathBuf> {
        let sess = lock_or_recover(&self.sessions)
            .get(runtime_session_id)
            .cloned()?;
        let path = lock_or_recover(&sess).files.dir().to_path_buf();
        Some(path)
    }

    /// Returns the live child PID/PGID for `runtime_session_id`, if currently spawned.
    pub fn session_child_pid(&self, runtime_session_id: &str) -> Option<u32> {
        let sess = lock_or_recover(&self.sessions)
            .get(runtime_session_id)
            .cloned()?;
        let pid = lock_or_recover(&sess).child.as_ref().map(|c| c.pid);
        pid
    }

    /// Closes all currently open sessions (invoked on OOP RPC shutdown).
    pub async fn close_all_sessions(&self) {
        let _shutdown = self.shutdown_gate.lock().await;
        let ids: Vec<String> = lock_or_recover(&self.sessions).keys().cloned().collect();
        for id in ids {
            let _ = self.close_session(&id).await;
        }
    }

    fn lookup_api_key(&self) -> (Option<ResolvedApiKey>, LiteralRedactor) {
        let mut redactor = LiteralRedactor::new();
        let resolved = match &self.scoped_secrets {
            Some(scoped) => scoped
                .iter()
                .rev()
                .find(|s| s.env_var() == ANTHROPIC_API_KEY_ENV)
                .and_then(|entry| {
                    let trimmed = entry.expose_secret().trim();
                    (!trimmed.is_empty()).then(|| ResolvedApiKey {
                        secret: ZeroizingSecret::new(trimmed),
                        source: ApiKeySource::from_scoped_slot(entry.slot()),
                    })
                }),
            None => (self.opts.secret_lookup)(ANTHROPIC_API_KEY_ENV)
                .filter(|s| !s.trim().is_empty())
                .map(|mut raw_secret| {
                    let secret = ZeroizingSecret::new(raw_secret.trim());
                    raw_secret.clear();
                    ResolvedApiKey {
                        secret,
                        source: self.opts.secret_lookup_source,
                    }
                }),
        };
        if let Some(ref key) = resolved {
            redactor.register(key.secret.as_str());
        }
        (resolved, redactor)
    }

    async fn resolve_session_auth_for_open(
        &self,
        cfg: &ClaudeRuntimeConfig,
        account_id: Option<&str>,
    ) -> Result<(EffectiveCredentialMode, CredentialBinding, LiteralRedactor), String> {
        let (api_key, redactor) = self.lookup_api_key();
        let scope = account_id.map(str::trim).filter(|s| !s.is_empty());
        let sub_cred = |cli_acct: Option<&str>, cli_plan: Option<&str>| {
            let acct = account_id
                .or(self.opts.default_account_id.as_deref())
                .or(cli_acct);
            let plan = self.opts.subscription_plan.as_deref().or(cli_plan);
            subscription_credential(acct, plan, &[])
        };

        match cfg.credential_mode {
            ClaudeCredentialMode::ApiKey => {
                let key = api_key.ok_or_else(missing_api_key_error)?;
                let cred = api_key_credential(&self.opts.host_salt, key.secret.as_str(), scope)?;
                Ok((EffectiveCredentialMode::ApiKey, cred, redactor))
            }
            ClaudeCredentialMode::CliLogin => {
                drop(api_key);
                let cli = probe_claude_cli_login(cfg, &self.opts.child_env, &redactor).await?;
                if !cli.authenticated {
                    return Err(missing_cli_login_error(cli.detail.as_deref()));
                }
                let cred = sub_cred(cli.account_id.as_deref(), cli.plan.as_deref());
                Ok((EffectiveCredentialMode::CliLogin, cred, redactor))
            }
            ClaudeCredentialMode::Auto => match api_key {
                Some(key) if key.source == ApiKeySource::Stored => {
                    let cred =
                        api_key_credential(&self.opts.host_salt, key.secret.as_str(), scope)?;
                    Ok((EffectiveCredentialMode::ApiKey, cred, redactor))
                }
                Some(key) => {
                    let cli = probe_claude_cli_login(cfg, &self.opts.child_env, &redactor).await?;
                    if cli.authenticated {
                        drop(key);
                        let cred = sub_cred(cli.account_id.as_deref(), cli.plan.as_deref());
                        Ok((EffectiveCredentialMode::CliLogin, cred, redactor))
                    } else {
                        let cred =
                            api_key_credential(&self.opts.host_salt, key.secret.as_str(), scope)?;
                        Ok((EffectiveCredentialMode::ApiKey, cred, redactor))
                    }
                }
                None => Ok((
                    EffectiveCredentialMode::CliLogin,
                    sub_cred(None, None),
                    redactor,
                )),
            },
        }
    }

    fn resolve_transcript_credential(
        &self,
        account_id: Option<&str>,
    ) -> Result<CredentialBinding, String> {
        let mode = self.config().credential_mode;
        let (api_key, _) = self.lookup_api_key();
        let scope = account_id.map(str::trim).filter(|s| !s.is_empty());
        match mode {
            ClaudeCredentialMode::CliLogin => {
                let acct = account_id.or(self.opts.default_account_id.as_deref());
                Ok(subscription_credential(
                    acct,
                    self.opts.subscription_plan.as_deref(),
                    &[],
                ))
            }
            ClaudeCredentialMode::ApiKey => {
                let key = api_key.ok_or_else(missing_api_key_error)?;
                api_key_credential(&self.opts.host_salt, key.secret.as_str(), scope)
            }
            ClaudeCredentialMode::Auto => match api_key {
                Some(key) => api_key_credential(&self.opts.host_salt, key.secret.as_str(), scope),
                None => {
                    let acct = account_id.or(self.opts.default_account_id.as_deref());
                    Ok(subscription_credential(
                        acct,
                        self.opts.subscription_plan.as_deref(),
                        &[],
                    ))
                }
            },
        }
    }

    fn effective_projects_dir(&self) -> Option<PathBuf> {
        if let Some(dir) = &self.opts.projects_dir {
            return Some(dir.clone());
        }
        if let Some(cfg_dir) = self
            .opts
            .child_env
            .get("CLAUDE_CONFIG_DIR")
            .cloned()
            .or_else(|| std::env::var("CLAUDE_CONFIG_DIR").ok())
            .filter(|s| !s.trim().is_empty())
        {
            return Some(PathBuf::from(cfg_dir).join("projects"));
        }
        let home = self
            .opts
            .child_env
            .get("HOME")
            .cloned()
            .or_else(|| std::env::var("HOME").ok())
            .filter(|s| !s.trim().is_empty())?;
        Some(PathBuf::from(home).join(".claude").join("projects"))
    }

    /// Probes CLI-login and API-key authentication readiness independently without launching
    /// interactive login or exposing secrets.
    pub async fn probe_auth_status(
        &self,
        account_id: Option<&str>,
    ) -> Result<ClaudeAuthStatus, String> {
        let cfg = self.config();
        let (api_key, redactor) = self.lookup_api_key();
        let cli = probe_claude_cli_login(&cfg, &self.opts.child_env, &redactor).await?;
        build_claude_auth_status(AuthStatusInput {
            credential_mode: cfg.credential_mode,
            host_salt: &self.opts.host_salt,
            api_key: api_key.as_ref(),
            cli,
            account_id,
            default_plan: self.opts.subscription_plan.as_deref(),
        })
    }

    /// Incrementally scans Claude Code `.jsonl` transcripts from `cursors` for passive/fallback
    /// usage accounting (`UsageSourceKind::HarnessTranscript`).
    pub fn scan_transcripts(
        &self,
        cursors: &[TranscriptCursor],
        account_id: Option<&str>,
        limit: Option<usize>,
    ) -> Result<TranscriptScanResult, String> {
        let Some(projects_dir) = self.effective_projects_dir() else {
            return Ok(TranscriptScanResult {
                cursors: cursors.to_vec(),
                ..Default::default()
            });
        };
        let cred = self.resolve_transcript_credential(account_id)?;
        self.scan_transcripts_with_credential(&projects_dir, cursors, &cred, limit)
    }

    /// Async counterpart to [`Self::scan_transcripts`] that honors `credential_mode = "auto"`
    /// precedence (stored key > active CLI login > ambient env key) by probing CLI login when
    /// only an ambient `Environment` API key is present.
    pub async fn scan_transcripts_async(
        &self,
        cursors: &[TranscriptCursor],
        account_id: Option<&str>,
        limit: Option<usize>,
    ) -> Result<TranscriptScanResult, String> {
        let Some(projects_dir) = self.effective_projects_dir() else {
            return Ok(TranscriptScanResult {
                cursors: cursors.to_vec(),
                ..Default::default()
            });
        };
        let cfg = self.config();
        let cred = if cfg.credential_mode == ClaudeCredentialMode::Auto {
            self.resolve_session_auth_for_open(&cfg, account_id)
                .await?
                .1
        } else {
            self.resolve_transcript_credential(account_id)?
        };
        self.scan_transcripts_with_credential(&projects_dir, cursors, &cred, limit)
    }

    fn scan_transcripts_with_credential(
        &self,
        projects_dir: &Path,
        cursors: &[TranscriptCursor],
        cred: &CredentialBinding,
        limit: Option<usize>,
    ) -> Result<TranscriptScanResult, String> {
        let ctx = TranscriptScanContext {
            credential: cred,
            agent_id: PLUGIN_NAME,
            session_id_override: None,
            task_id: None,
            host: &self.opts.host_label,
            fallback_ts_ms: epoch_now_ms(),
            is_subagent: false,
        };
        let mut scanned = scan_projects_dir(projects_dir, cursors, None, &ctx, limit)?;
        {
            let accounted = lock_or_recover(&self.live_dedup_keys);
            scanned
                .events
                .retain(|ev| !accounted.contains(&ev.dedup_key));
        }
        let _ = ingest_transcript_events(&self.usage, scanned.events.clone())?;
        Ok(scanned)
    }

    fn get_session(&self, runtime_session_id: &str) -> Result<Arc<Mutex<SessionInner>>, String> {
        lock_or_recover(&self.sessions)
            .get(runtime_session_id.trim())
            .cloned()
            .ok_or_else(|| format!("unknown Claude runtime session '{runtime_session_id}'"))
    }

    fn spawn_child_for_session(
        &self,
        session: &Arc<Mutex<SessionInner>>,
        mode: SpawnMode,
    ) -> Result<(), String> {
        let (cmd, generation, events, redactor) = {
            let mut s = lock_or_recover(session);
            if s.closing {
                return Err(format!("session '{}' is closing", s.handle_id));
            }
            let (api_key, mut redactor) = self.lookup_api_key();
            let secret = match s.effective_credential {
                EffectiveCredentialMode::ApiKey => {
                    Some(api_key.ok_or_else(missing_api_key_error)?.secret)
                }
                EffectiveCredentialMode::CliLogin => None,
            };
            let mcp_bearer = resolve_mcp_bearer_env(&s.spec)?;
            if let Some((_, _, ref tok)) = mcp_bearer {
                redactor.register(tok.as_str());
            }
            let model = s.parser.current_model().to_string();
            let argv = build_claude_argv(&mode, &s.cfg, &s.spec, &model, s.effort, &s.files);

            let mut cmd = Command::new(s.cfg.effective_binary());
            cmd.current_dir(&s.spec.cwd)
                .args(&argv)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());

            // 1. Scrub all inherited ambient secrets first.
            scrub_std_child_env(&mut cmd);

            // 2. Apply explicit non-secret environment overrides.
            for (k, v) in &self.opts.child_env {
                cmd.env(k, v);
            }

            // 3. Inject strictly declared `ANTHROPIC_API_KEY` post-scrub via `ScopedSecretEnv`
            // (never `set_var`, never `argv`, auto-registered in `core::redact`).
            if let Some(sec) = secret {
                cmd.env_remove(CLAUDE_CODE_OAUTH_TOKEN_ENV);
                let scoped = ScopedSecretEnv::new(
                    secret_slot_for_session(&s.handle_id),
                    ANTHROPIC_API_KEY_ENV,
                    sec.as_str(),
                )?;
                drop(sec);
                inject_scoped_std_child_env(&mut cmd, &[ANTHROPIC_API_KEY_ENV], &[scoped])?;
            } else {
                cmd.env_remove(ANTHROPIC_API_KEY_ENV);
                cmd.env_remove(ANTHROPIC_AUTH_TOKEN_ENV);
            }

            // 3b. Inject the coordinator-minted loopback MCP bearer token post-scrub so
            // `--mcp-config`'s `${IMP_MCP_BEARER_<NAME>}` header expands without writing a
            // plaintext secret into `mcp-config.json` or `argv`.
            if let Some((_, env_var, tok)) = mcp_bearer {
                let scoped = ScopedSecretEnv::new(
                    mcp_bearer_slot_for_session(&s.handle_id),
                    env_var.clone(),
                    tok.as_str(),
                )?;
                drop(tok);
                inject_scoped_std_child_env(&mut cmd, &[env_var.as_str()], &[scoped])?;
            }

            // 4. Enforce durable vs ephemeral cron isolation and enable SDK file checkpointing
            // so `rewind_files` control requests are honored by the Claude Code CLI.
            if s.cfg.should_disable_ephemeral_cron(&s.spec) {
                cmd.env(CLAUDE_DISABLE_CRON_ENV, "1");
            } else {
                cmd.env_remove(CLAUDE_DISABLE_CRON_ENV);
            }
            cmd.env(CLAUDE_ENABLE_FILE_CHECKPOINTING_ENV, "true");

            s.next_generation += 1;
            let gen = s.next_generation;
            s.parser.set_generation(gen);
            (cmd, gen, s.events.clone(), redactor)
        };

        let mut group = ChildProcessGroup::spawn(cmd, true)
            .map_err(|e| redactor.scrub_str(&format!("spawn claude CLI: {e}")))?;
        let pid = group.id();
        let (stdin_opt, stdout_opt, stderr_opt) = group
            .take_tokio_pipes()
            .map_err(|e| format!("attach claude stdio pipes: {e}"))?;
        let mut stdin = stdin_opt.ok_or_else(|| "missing claude stdin pipe".to_string())?;
        let stdout = stdout_opt.ok_or_else(|| "missing claude stdout pipe".to_string())?;

        let (stdin_tx, mut stdin_rx) = mpsc::channel::<String>(STDIN_QUEUE_CAPACITY);
        tokio::spawn(async move {
            while let Some(frame) = stdin_rx.recv().await {
                if stdin.write_all(frame.as_bytes()).await.is_err() {
                    break;
                }
                if stdin.flush().await.is_err() {
                    break;
                }
            }
            let _ = stdin.shutdown().await;
        });

        let stderr_buf: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
        let stderr_task = {
            let buf = Arc::clone(&stderr_buf);
            tokio::spawn(async move {
                let Some(mut err_pipe) = stderr_opt else {
                    return;
                };
                let mut tmp = [0u8; 4096];
                loop {
                    match err_pipe.read(&mut tmp).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let mut g = lock_or_recover(&buf);
                            append_bounded_tail(&mut g, &tmp[..n], MAX_STDERR_TAIL_BYTES);
                        }
                    }
                }
            })
        };

        let group_arc = Arc::new(Mutex::new(Some(group)));
        let intentional_stop = Arc::new(Mutex::new(false));

        let reader_task = {
            let runtime = self.clone();
            let sess = Arc::clone(session);
            let group_for_reap = Arc::clone(&group_arc);
            let intentional = Arc::clone(&intentional_stop);
            let stdin_for_reader = stdin_tx.clone();
            tokio::spawn(async move {
                let mut reader = BoundedNdjsonReader::new(stdout, MAX_NDJSON_LINE_BYTES);
                loop {
                    let item = match reader.next_line().await {
                        Ok(NextLine::Eof) | Err(_) => break,
                        Ok(v) => v,
                    };
                    let now = epoch_now_ms();
                    let (turn_id, outputs) = {
                        let mut s = lock_or_recover(&sess);
                        s.last_activity_ms = now;
                        let tid = s.parser.active_turn_id().map(str::to_string);
                        let outs = match item {
                            NextLine::Line(bytes) => {
                                let line = String::from_utf8_lossy(&bytes);
                                s.parser.ingest_line(&line, now)
                            }
                            NextLine::Oversized(len) => vec![s.parser.record_oversized_line(len)],
                            NextLine::Eof => Vec::new(),
                        };
                        (tid, outs)
                    };
                    runtime
                        .dispatch_outputs(
                            &OutputDispatchCtx {
                                sess: &sess,
                                generation,
                                turn_id: turn_id.as_deref(),
                                events: &events,
                                stdin_tx: &stdin_for_reader,
                                now,
                            },
                            outputs,
                        )
                        .await;
                }

                // Drain stderr (bounded) and reap the child process group without leaking zombies.
                let _ = tokio::time::timeout(Duration::from_millis(250), stderr_task).await;
                let exit_code = reap_child_group(group_for_reap).await;
                let stderr_tail = {
                    let g = lock_or_recover(&stderr_buf);
                    String::from_utf8_lossy(&g).to_string()
                };
                let was_intentional = *lock_or_recover(&intentional);
                let now = epoch_now_ms();

                let (eof_event, notify_reason) = {
                    let mut s = lock_or_recover(&sess);
                    // Fail-closed cleanup of any orphaned interactions or control waiters.
                    s.pending_interactions.clear();
                    s.pending_control_replies.clear();
                    if s.child.as_ref().is_some_and(|c| c.generation == generation) {
                        s.child = None;
                    }
                    let eof_ev = s.parser.finish_on_eof(exit_code, &stderr_tail, now);
                    let was_interrupted = matches!(
                        &eof_ev,
                        Some(AgentEvent::TurnCompleted {
                            status: TurnCompletionStatus::Interrupted,
                            ..
                        })
                    );
                    let disconnect_msg = if !was_intentional && !s.closing && !was_interrupted {
                        let clean = s.parser.redactor().scrub_str(stderr_tail.trim());
                        if clean.is_empty() {
                            Some(format!("claude process exited (code={exit_code:?})"))
                        } else {
                            Some(format!(
                                "claude process exited (code={exit_code:?}): {clean}"
                            ))
                        }
                    } else {
                        None
                    };
                    if disconnect_msg.is_some() {
                        s.disconnected = true;
                    }
                    (eof_ev, disconnect_msg)
                };

                if let Some(ev) = eof_event {
                    let tid = match &ev {
                        AgentEvent::TurnCompleted { turn_id, .. } => Some(turn_id.clone()),
                        _ => None,
                    };
                    runtime.record_turn_completed_usage(&sess, &ev, now);
                    let _ = events.emit(tid.as_deref(), ev).await;
                }
                if let Some(reason) = notify_reason {
                    events.notify_disconnected(reason).await;
                }
            })
        };

        let mut s = lock_or_recover(session);
        if s.closing {
            *lock_or_recover(&intentional_stop) = true;
            if let Some(g) = lock_or_recover(&group_arc).as_mut() {
                g.kill_group();
            }
            drop(stdin_tx);
            return Err(format!("session '{}' closed during spawn", s.handle_id));
        }
        s.disconnected = false;
        s.child = Some(LiveChild {
            generation,
            pid,
            group: group_arc,
            stdin_tx: Some(stdin_tx),
            reader_task: Some(reader_task),
            intentional_stop,
        });
        Ok(())
    }

    async fn dispatch_outputs(&self, ctx: &OutputDispatchCtx<'_>, outputs: Vec<ProtocolOutput>) {
        let OutputDispatchCtx {
            sess,
            generation,
            turn_id,
            events,
            stdin_tx,
            now,
        } = *ctx;
        for out in outputs {
            match out {
                ProtocolOutput::Event(ev) => {
                    let is_done = matches!(ev, AgentEvent::TurnCompleted { .. });
                    if let AgentEvent::TurnCompleted {
                        checkpoint: Some(ckpt),
                        ..
                    } = &ev
                    {
                        lock_or_recover(sess).record_checkpoint(ckpt);
                    }
                    if is_done {
                        self.record_turn_completed_usage(sess, &ev, now);
                    }
                    let eff_tid = match &ev {
                        AgentEvent::TurnCompleted { turn_id, .. } => Some(turn_id.clone()),
                        _ => turn_id.map(str::to_string),
                    };
                    let _ = events.emit(eff_tid.as_deref(), ev).await;
                    if is_done {
                        self.maybe_arm_idle_reaper(sess, generation);
                    }
                }
                ProtocolOutput::OpenInteraction { pending, request } => {
                    // Insert pending entry BEFORE emitting `InteractionRequested` so immediate
                    // policy replies from `AgentCoordinator` never race ahead of registration.
                    let auto_frame = {
                        let mut s = lock_or_recover(sess);
                        if let crate::protocol::ControlRequestKind::CanUseTool {
                            tool_name,
                            door,
                            scope,
                            ..
                        } = &pending.kind
                        {
                            let key = always_allow_key(tool_name, scope.as_deref());
                            if s.can_sticky_allow(tool_name, *door)
                                && s.always_allow_rules.contains(&key)
                            {
                                let dec = InteractionDecision::allow_once(&pending.interaction_id);
                                encode_control_response(&pending, &dec, s.parser.redactor()).ok()
                            } else {
                                s.pending_interactions
                                    .insert(pending.interaction_id.clone(), pending);
                                None
                            }
                        } else {
                            s.pending_interactions
                                .insert(pending.interaction_id.clone(), pending);
                            None
                        }
                    };
                    if let Some(frame) = auto_frame {
                        let _ = stdin_tx.send(frame).await;
                    } else {
                        let _ = events
                            .emit(turn_id, AgentEvent::InteractionRequested { request })
                            .await;
                    }
                }
                ProtocolOutput::CancelInteraction { request_id } => {
                    let mut s = lock_or_recover(sess);
                    s.pending_interactions
                        .retain(|_, p| p.request_id != request_id);
                }
                ProtocolOutput::ImmediateStdin(frame) => {
                    let _ = stdin_tx.send(frame).await;
                }
                ProtocolOutput::ControlReply {
                    request_id,
                    ok,
                    payload,
                    error,
                } => {
                    let tx = lock_or_recover(sess)
                        .pending_control_replies
                        .remove(&request_id);
                    if let Some(tx) = tx {
                        let _ = tx.send(ControlReplyResult { ok, payload, error });
                    }
                }
                ProtocolOutput::InitObserved {
                    native_session_id,
                    model,
                    ..
                } => {
                    let mut s = lock_or_recover(sess);
                    if let Some(nsid) = native_session_id {
                        s.native_session_id = nsid;
                    }
                    if let Some(m) = model {
                        s.parser.set_model(m);
                    }
                }
                ProtocolOutput::CheckpointObserved { runtime_ref, .. } => {
                    lock_or_recover(sess)
                        .observed_checkpoint_refs
                        .insert(runtime_ref);
                }
                ProtocolOutput::RateLimitObserved(rl) => {
                    let _ = self.usage.ingest_quota_profile(rl.profile);
                    let _ = self.usage.ingest_quota_snapshot(rl.snapshot);
                }
                ProtocolOutput::SecondaryUsage(ev) => {
                    let _ = self.usage.ingest_event(&agent_origin(PLUGIN_NAME), ev);
                }
                ProtocolOutput::Diagnostic(_) => {}
            }
        }
    }

    fn record_turn_completed_usage(
        &self,
        sess: &Arc<Mutex<SessionInner>>,
        ev: &AgentEvent,
        now: i64,
    ) {
        let AgentEvent::TurnCompleted {
            turn_id,
            usage: Some(report),
            checkpoint,
            ..
        } = ev
        else {
            return;
        };
        let (agent_id, session_id, task_id, turn_seq) = {
            let s = lock_or_recover(sess);
            {
                let mut accounted = lock_or_recover(&self.live_dedup_keys);
                accounted.extend_from_set(s.parser.live_accounted_dedup_keys());
                if let Some(dk) = &report.dedup_key {
                    accounted.insert(dk.clone());
                }
            }
            (
                s.spec.agent_id.clone(),
                s.spec.session_id.clone(),
                s.spec.task_id.clone(),
                checkpoint.as_ref().map_or(0, |c| c.turn_seq),
            )
        };
        let ctx = ReportContext {
            runtime_id: PLUGIN_NAME,
            agent_id: &agent_id,
            session_id: &session_id,
            turn_id,
            turn_seq,
            task_id: task_id.as_deref(),
            host: &self.opts.host_label,
            ts_ms: now,
        };
        let _ = self.usage.ingest_report(&ctx, report);
    }

    fn maybe_arm_idle_reaper(&self, sess: &Arc<Mutex<SessionInner>>, generation: u64) {
        let ttl_ms = lock_or_recover(sess).cfg.idle_ttl_ms;
        if ttl_ms == 0 {
            return;
        }
        let weak = Arc::downgrade(sess);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(ttl_ms)).await;
            let Some(sess) = weak.upgrade() else {
                return;
            };
            let mut s = lock_or_recover(&sess);
            if s.closing || s.parser.active_turn_id().is_some() {
                return;
            }
            let elapsed = epoch_now_ms().saturating_sub(s.last_activity_ms);
            if elapsed < ttl_ms as i64 {
                return;
            }
            if let Some(child) = s.child.as_mut() {
                if child.generation == generation {
                    *lock_or_recover(&child.intentional_stop) = true;
                    child.stdin_tx.take();
                    child.signal_term();
                }
            }
        });
    }

    fn ensure_live_child(&self, sess: &Arc<Mutex<SessionInner>>) -> Result<(), String> {
        let resume_id = {
            let s = lock_or_recover(sess);
            if s.closing {
                return Err(format!("session '{}' is closed", s.handle_id));
            }
            if s.child.is_some() {
                return Ok(());
            }
            s.native_session_id.clone()
        };
        self.spawn_child_for_session(
            sess,
            SpawnMode::Resume {
                session_id: resume_id,
            },
        )
    }
}

fn always_allow_key(tool_name: &str, scope: Option<&str>) -> String {
    match scope.filter(|s| !s.is_empty()) {
        Some(sc) => format!("{tool_name}\0{sc}"),
        None => tool_name.to_string(),
    }
}

async fn reap_child_group(group: Arc<Mutex<Option<ChildProcessGroup>>>) -> Option<i32> {
    let taken = lock_or_recover(&group).take()?;
    tokio::task::spawn_blocking(move || {
        let mut g = taken;
        for _ in 0..20 {
            match g.try_wait() {
                Ok(Some(status)) => {
                    g.disarm();
                    return status.code();
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                Err(_) => break,
            }
        }
        g.kill_group();
        g.wait().ok().and_then(|st| st.code())
    })
    .await
    .ok()
    .flatten()
}

impl ClaudeRuntime {
    pub fn descriptor(&self) -> &AgentRuntimeDescriptor {
        &self.descriptor
    }

    pub async fn open_session(
        &self,
        spec: AgentSessionSpec,
        events: AgentEventSink,
    ) -> Result<RuntimeSessionHandle, String> {
        if spec.runtime_id.trim() != PLUGIN_NAME {
            return Err(format!(
                "runtime_id '{}' does not match '{PLUGIN_NAME}'",
                spec.runtime_id
            ));
        }
        let cwd = Path::new(spec.cwd.trim());
        if spec.cwd.trim().is_empty() || !cwd.is_dir() {
            return Err(format!(
                "session cwd '{}' must be an existing directory",
                spec.cwd
            ));
        }

        let base_cfg = self.config();
        let cfg = base_cfg.overlay_json(
            &format!("sessions.{}.runtime_config", spec.session_id),
            &spec.runtime_config,
        )?;
        let effort = match spec
            .effort
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => ClaudeEffort::parse(raw)?,
            None => cfg.effort,
        };
        let model = match spec
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(m) if m.starts_with('-') => {
                return Err(format!("session model '{m}' must not start with '-'"));
            }
            Some(m) => m.to_string(),
            None => cfg.model.clone(),
        };

        let (handle_id, native_session_id, spawn_mode) = match &spec.open_mode {
            SessionOpenMode::Create => {
                let id = generate_session_uuid(&spec.session_id);
                (id.clone(), id.clone(), SpawnMode::Create { session_id: id })
            }
            SessionOpenMode::Resume { runtime_session_id } => {
                let id =
                    validate_runtime_session_id("resume.runtime_session_id", runtime_session_id)?;
                let evicted = {
                    let mut sessions = lock_or_recover(&self.sessions);
                    if let Some(existing) = sessions.get(&id).cloned() {
                        let dead = {
                            let mut s = lock_or_recover(&existing);
                            if s.disconnected && s.child.is_none() {
                                s.closing = true;
                                true
                            } else {
                                false
                            }
                        };
                        if !dead {
                            return Err(format!(
                                "Claude runtime session '{id}' is already attached"
                            ));
                        }
                        sessions.remove(&id)
                    } else {
                        None
                    }
                };
                if evicted.is_some() {
                    unregister_secret_literal(&secret_slot_for_session(&id));
                    unregister_secret_literal(&mcp_bearer_slot_for_session(&id));
                }
                (id.clone(), id.clone(), SpawnMode::Resume { session_id: id })
            }
            SessionOpenMode::Fork {
                runtime_session_id, ..
            } => {
                let source_id =
                    validate_runtime_session_id("fork.runtime_session_id", runtime_session_id)?;
                let fork_id =
                    generate_session_uuid(&format!("fork:{}:{source_id}", spec.session_id));
                (
                    fork_id.clone(),
                    fork_id,
                    SpawnMode::Fork {
                        source_session_id: source_id,
                    },
                )
            }
        };

        let mcp_bearer = resolve_mcp_bearer_env(&spec)?;
        let (effective_credential, credential, mut redactor) = self
            .resolve_session_auth_for_open(&cfg, spec.account_id.as_deref())
            .await?;
        let single_gate_mcp_servers: BTreeSet<String> = match mcp_bearer {
            Some((bound_name, _, tok)) => {
                redactor.register(tok.as_str());
                std::iter::once(bound_name).collect()
            }
            None => BTreeSet::new(),
        };
        let resolved_account = match &credential {
            CredentialBinding::Subscription { account_id, .. } => Some(account_id.clone()),
            CredentialBinding::Enterprise { account_id, .. } => account_id.clone(),
            CredentialBinding::ApiKey { .. } => spec.account_id.clone(),
        };

        // Pre-seed default 5h/7d subscription window profiles on open.
        if let Ok(profiles) = subscription_window_profiles(&credential, epoch_now_ms()) {
            for p in profiles {
                let _ = self.usage.ingest_quota_profile(p);
            }
        }

        let files = EphemeralSessionFiles::create(
            self.opts.runtime_dir.as_deref(),
            &spec.session_id,
            &cfg,
            &spec,
        )?;

        let parser_cfg = StreamParserConfig {
            session_id: spec.session_id.clone(),
            agent_id: spec.agent_id.clone(),
            task_id: spec.task_id.clone(),
            host: self.opts.host_label.clone(),
            default_model: model.clone(),
            credential,
            max_stop_continuations: spec.max_stop_continuations,
            single_gate_mcp_servers,
            denied_tools: spec.tool_policy.denied_tools.iter().cloned().collect(),
            always_ask_tools: spec.tool_policy.always_ask_tools.iter().cloned().collect(),
            redactor,
        };
        let parser = ClaudeStreamParser::new(parser_cfg, native_session_id.clone(), 1);

        let session = Arc::new(Mutex::new(SessionInner {
            handle_id: handle_id.clone(),
            native_session_id,
            spec,
            cfg,
            effective_credential,
            effort,
            parser,
            events,
            files,
            next_generation: 0,
            next_control_seq: 0,
            child: None,
            pending_interactions: BTreeMap::new(),
            pending_control_replies: BTreeMap::new(),
            always_allow_rules: BTreeSet::new(),
            checkpoints: Vec::new(),
            observed_checkpoint_refs: BTreeSet::new(),
            transcript_cursors: Vec::new(),
            last_activity_ms: epoch_now_ms(),
            disconnected: false,
            closing: false,
        }));

        if let Err(err) = self.spawn_child_for_session(&session, spawn_mode) {
            unregister_secret_literal(&secret_slot_for_session(&handle_id));
            unregister_secret_literal(&mcp_bearer_slot_for_session(&handle_id));
            return Err(err);
        }
        lock_or_recover(&self.sessions).insert(handle_id.clone(), session);

        Ok(RuntimeSessionHandle {
            runtime_session_id: handle_id,
            resolved_model: Some(model),
            resolved_account_id: resolved_account,
            initial_checkpoint: None,
        })
    }

    pub async fn start_turn(
        &self,
        runtime_session_id: &str,
        input: TurnInput,
    ) -> Result<(), String> {
        if input.turn_id.trim().is_empty() {
            return Err("turn_id must not be empty".into());
        }
        if let Some(eff) = input
            .effort_override
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let _ = ClaudeEffort::parse(eff)?;
        }
        let sess = self.get_session(runtime_session_id)?;
        self.ensure_live_child(&sess)?;

        let (stdin_tx, set_model_frame, user_frame, turn_id) = {
            let mut s = lock_or_recover(&sess);
            let prev_model = s.parser.current_model().to_string();
            let model_override = input
                .model_override
                .as_deref()
                .map(str::trim)
                .filter(|m| !m.is_empty());
            if let Some(m) = model_override {
                if m.starts_with('-') {
                    return Err(format!("model_override '{m}' must not start with '-'"));
                }
            }
            let set_model = match model_override {
                Some(m) if m != prev_model => {
                    let req_id = s.alloc_control_id("model");
                    Some(encode_control_set_model(&req_id, m)?)
                }
                _ => None,
            };
            s.parser.begin_turn(input.turn_id.clone(), model_override)?;
            s.last_activity_ms = epoch_now_ms();
            let user_line = encode_user_message(&s.native_session_id, &input)?;
            let tx = s
                .child
                .as_ref()
                .and_then(|c| c.stdin_tx.clone())
                .ok_or_else(|| "claude child stdin is closed".to_string())?;
            (tx, set_model, user_line, input.turn_id.clone())
        };

        if let Some(model_line) = set_model_frame {
            stdin_tx
                .send(model_line)
                .await
                .map_err(|_| "failed to write set_model to claude stdin".to_string())?;
        }
        if stdin_tx.send(user_frame).await.is_err() {
            let mut s = lock_or_recover(&sess);
            if s.parser.active_turn_id() == Some(turn_id.as_str()) {
                let _ = s.parser.finish_on_eof(None, "stdin closed", epoch_now_ms());
            }
            return Err("failed to write user turn to claude stdin".into());
        }
        Ok(())
    }

    pub async fn steer_turn(
        &self,
        runtime_session_id: &str,
        input: SteerInput,
    ) -> Result<(), String> {
        if input.prompt.trim().is_empty() {
            return Err("steer prompt must not be empty".into());
        }
        let sess = self.get_session(runtime_session_id)?;
        let (stdin_tx, frame) = {
            let mut s = lock_or_recover(&sess);
            let active = s
                .parser
                .active_turn_id()
                .ok_or_else(|| format!("no active turn on session '{runtime_session_id}'"))?;
            if !input.turn_id.trim().is_empty() && input.turn_id.trim() != active {
                return Err(format!(
                    "steer turn_id '{}' does not match active turn '{active}'",
                    input.turn_id
                ));
            }
            s.last_activity_ms = epoch_now_ms();
            let line = encode_steer_message(&s.native_session_id, &input)?;
            let tx = s
                .child
                .as_ref()
                .and_then(|c| c.stdin_tx.clone())
                .ok_or_else(|| "claude child stdin is closed".to_string())?;
            (tx, line)
        };
        stdin_tx
            .send(frame)
            .await
            .map_err(|_| "failed to write steer message to claude stdin".to_string())
    }

    pub async fn cancel_turn(
        &self,
        runtime_session_id: &str,
        reason: CancelReason,
    ) -> Result<(), String> {
        let sess = self.get_session(runtime_session_id)?;
        let escalation = {
            let mut s = lock_or_recover(&sess);
            let Some(active_tid) = s.parser.active_turn_id().map(str::to_string) else {
                return Ok(());
            };
            s.parser.mark_cancel_requested(reason);

            // Fail-closed cancel of every in-flight `control_request` without blocking.
            let pending: Vec<PendingControlRequest> = std::mem::take(&mut s.pending_interactions)
                .into_values()
                .collect();
            let mut deny_frames = Vec::with_capacity(pending.len());
            for p in &pending {
                let dec = InteractionDecision::cancelled(&p.interaction_id, reason.as_str());
                if let Ok(line) = encode_control_response(p, &dec, s.parser.redactor()) {
                    deny_frames.push(line);
                }
            }
            let interrupt_id = s.alloc_control_id("interrupt");
            let interrupt_frame = encode_control_interrupt(&interrupt_id)?;
            let grace_ms = s.cfg.interrupt_grace_ms;

            if let Some(child) = s.child.as_ref() {
                if let Some(tx) = &child.stdin_tx {
                    for df in deny_frames {
                        let _ = tx.try_send(df);
                    }
                    let _ = tx.try_send(interrupt_frame);
                }
                Some((child.generation, active_tid, grace_ms))
            } else {
                None
            }
        };

        // Bounded soft-interrupt -> PGID SIGTERM -> PGID SIGKILL watchdog so a wedged child
        // (including one stuck mid-`control_request`) never hangs callers or leaks processes.
        if let Some((gen, tid, grace_ms)) = escalation {
            let sess_watch = Arc::clone(&sess);
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(grace_ms)).await;
                let still_stuck = {
                    let s = lock_or_recover(&sess_watch);
                    let same_turn = s.parser.active_turn_id() == Some(tid.as_str());
                    let same_child = s.child.as_ref().is_some_and(|c| c.generation == gen);
                    if same_turn && same_child {
                        if let Some(c) = s.child.as_ref() {
                            *lock_or_recover(&c.intentional_stop) = true;
                            c.signal_term();
                        }
                        true
                    } else {
                        false
                    }
                };
                if !still_stuck {
                    return;
                }
                let kill_wait = (grace_ms / 2).clamp(50, 2_000);
                tokio::time::sleep(Duration::from_millis(kill_wait)).await;
                let s = lock_or_recover(&sess_watch);
                if s.parser.active_turn_id() == Some(tid.as_str()) {
                    if let Some(c) = s.child.as_ref().filter(|c| c.generation == gen) {
                        c.kill_group();
                    }
                }
            });
        }
        Ok(())
    }

    pub async fn reply_interaction(
        &self,
        runtime_session_id: &str,
        decision: InteractionDecision,
    ) -> Result<(), String> {
        let sess = self.get_session(runtime_session_id)?;
        let (stdin_tx, frame) = {
            let mut s = lock_or_recover(&sess);
            let pending = s
                .pending_interactions
                .remove(decision.interaction_id.trim())
                .ok_or_else(|| {
                    format!(
                        "unknown or already-resolved interaction '{}' on session '{runtime_session_id}'",
                        decision.interaction_id
                    )
                })?;
            let mut effective_decision = decision;
            if effective_decision.verdict == InteractionVerdict::AlwaysAllow {
                if let crate::protocol::ControlRequestKind::CanUseTool {
                    tool_name,
                    door,
                    scope,
                    ..
                } = &pending.kind
                {
                    if s.can_sticky_allow(tool_name, *door) {
                        s.always_allow_rules
                            .insert(always_allow_key(tool_name, scope.as_deref()));
                    } else if s
                        .spec
                        .tool_policy
                        .denied_tools
                        .iter()
                        .any(|t| t == tool_name)
                        || s.cfg.disallowed_tools.iter().any(|t| t == tool_name)
                    {
                        effective_decision = InteractionDecision::deny(
                            &effective_decision.interaction_id,
                            format!("Tool '{tool_name}' is denied by session policy"),
                        );
                    } else {
                        // Never cache or send sticky `updatedPermissions` for `OneWay` or
                        // `always_ask_tools`; downgrade to a single-invocation allow.
                        effective_decision.verdict = InteractionVerdict::AllowOnce;
                    }
                }
            }
            let line = encode_control_response(&pending, &effective_decision, s.parser.redactor())?;
            let tx = s
                .child
                .as_ref()
                .and_then(|c| c.stdin_tx.clone())
                .ok_or_else(|| "claude child stdin is closed".to_string())?;
            s.last_activity_ms = epoch_now_ms();
            (tx, line)
        };
        stdin_tx
            .send(frame)
            .await
            .map_err(|_| "failed to deliver control_response to claude stdin".to_string())
    }

    pub async fn revert_session(
        &self,
        runtime_session_id: &str,
        checkpoint: &SessionCheckpoint,
    ) -> Result<SessionCheckpoint, String> {
        if checkpoint.checkpoint_id.trim().is_empty() {
            return Err("checkpoint.checkpoint_id must not be empty".into());
        }
        let sess = self.get_session(runtime_session_id)?;
        let (user_msg_id, needs_respawn) = {
            let s = lock_or_recover(&sess);
            if let Some(tid) = s.parser.active_turn_id() {
                return Err(format!(
                    "cannot revert session '{runtime_session_id}' while turn '{tid}' is active"
                ));
            }
            let resolved_ref = checkpoint
                .runtime_ref
                .as_deref()
                .map(str::trim)
                .filter(|r| !r.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    s.checkpoints
                        .iter()
                        .find(|c| {
                            c.checkpoint_id == checkpoint.checkpoint_id
                                || c.turn_seq == checkpoint.turn_seq
                        })
                        .and_then(|c| c.runtime_ref.clone())
                });
            let Some(uid) = resolved_ref else {
                return Err(format!(
                    "checkpoint '{}' has no Claude file-checkpoint/rewind reference",
                    checkpoint.checkpoint_id
                ));
            };
            let is_idle = s.child.as_ref().and_then(|c| c.stdin_tx.as_ref()).is_none();
            if is_idle && !s.observed_checkpoint_refs.contains(&uid) {
                return Err(format!(
                    "unknown Claude file checkpoint '{uid}' on idle session '{runtime_session_id}'"
                ));
            }
            (uid, is_idle)
        };

        if needs_respawn {
            self.ensure_live_child(&sess)?;
        }

        let (req_id, tx, frame, reply_rx, child_gen) = {
            let mut s = lock_or_recover(&sess);
            if let Some(tid) = s.parser.active_turn_id() {
                return Err(format!(
                    "cannot revert session '{runtime_session_id}' while turn '{tid}' is active"
                ));
            }
            let (tx, gen) = s
                .child
                .as_ref()
                .and_then(|c| c.stdin_tx.clone().map(|tx| (tx, c.generation)))
                .ok_or_else(|| "claude child stdin is closed for rewind_files".to_string())?;
            let req_id = s.alloc_control_id("rewind");
            let frame = encode_control_rewind_files(&req_id, &user_msg_id)?;
            let (reply_tx, reply_rx) = oneshot::channel();
            s.pending_control_replies.insert(req_id.clone(), reply_tx);
            s.last_activity_ms = epoch_now_ms();
            (req_id, tx, frame, reply_rx, gen)
        };

        if tx.send(frame).await.is_err() {
            lock_or_recover(&sess)
                .pending_control_replies
                .remove(&req_id);
            return Err("failed to send rewind_files control_request".into());
        }
        let timeout = Duration::from_millis(self.opts.rewind_timeout_ms.max(50));
        let reply = match tokio::time::timeout(timeout, reply_rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => {
                return Err("claude exited while awaiting rewind_files response".into());
            }
            Err(_) => {
                lock_or_recover(&sess)
                    .pending_control_replies
                    .remove(&req_id);
                return Err(format!(
                    "rewind_files timed out after {}ms",
                    timeout.as_millis()
                ));
            }
        };
        if needs_respawn {
            self.maybe_arm_idle_reaper(&sess, child_gen);
        }
        if !reply.ok {
            return Err(reply
                .error
                .unwrap_or_else(|| "rewind_files control_request rejected".to_string()));
        }
        let confirmed_ref = reply
            .payload
            .get("checkpoint_id")
            .or_else(|| reply.payload.get("user_message_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .unwrap_or(&user_msg_id)
            .to_string();
        let mut s = lock_or_recover(&sess);
        s.checkpoints.retain(|c| c.turn_seq <= checkpoint.turn_seq);
        let mut updated = checkpoint.clone();
        updated.runtime_ref = Some(confirmed_ref);
        Ok(updated)
    }

    pub async fn close_session(&self, runtime_session_id: &str) -> Result<(), String> {
        let Some(sess) = lock_or_recover(&self.sessions).remove(runtime_session_id.trim()) else {
            return Ok(());
        };
        let (child, secret_slot, mcp_bearer_slot) = {
            let mut s = lock_or_recover(&sess);
            s.closing = true;
            s.pending_interactions.clear();
            s.pending_control_replies.clear();
            s.always_allow_rules.clear();
            (
                s.child.take(),
                secret_slot_for_session(&s.handle_id),
                mcp_bearer_slot_for_session(&s.handle_id),
            )
        };
        unregister_secret_literal(&secret_slot);
        unregister_secret_literal(&mcp_bearer_slot);
        if let Some(mut c) = child {
            *lock_or_recover(&c.intentional_stop) = true;
            // Close stdin first to let well-behaved `stream-json` children exit cleanly.
            drop(c.stdin_tx.take());
            if let Some(mut reader) = c.reader_task.take() {
                if tokio::time::timeout(Duration::from_millis(CLOSE_EXIT_GRACE_MS), &mut reader)
                    .await
                    .is_err()
                {
                    c.signal_term();
                    if tokio::time::timeout(Duration::from_millis(CLOSE_EXIT_GRACE_MS), &mut reader)
                        .await
                        .is_err()
                    {
                        c.kill_group();
                        let _ = tokio::time::timeout(Duration::from_secs(2), reader).await;
                    }
                }
            }
            c.kill_group();
        }
        // Deterministically remove the 0700 ephemeral dir and all 0600 MCP/prompt files.
        lock_or_recover(&sess).files.cleanup();
        Ok(())
    }

    pub async fn usage_snapshot(
        &self,
        runtime_session_id: &str,
    ) -> Result<RuntimeUsageSnapshot, String> {
        let sess = self.get_session(runtime_session_id)?;
        let (session_id, native_sid, agent_id, task_id, cred, prev_cursors, live_dedup_keys) = {
            let s = lock_or_recover(&sess);
            (
                s.spec.session_id.clone(),
                s.native_session_id.clone(),
                s.spec.agent_id.clone(),
                s.spec.task_id.clone(),
                s.parser.credential().clone(),
                s.transcript_cursors.clone(),
                s.parser.live_accounted_dedup_keys().clone(),
            )
        };

        // Incremental JSONL transcript cursor fallback: fills in unstreamed/external/subagent
        // requests while `LiveTurn (3) > HarnessTranscript (2)` and `live_dedup_keys` prevent any
        // double-counting across both single-request and multi-request tool-loop turns.
        if let Some(projects_dir) = self.effective_projects_dir() {
            let ctx = TranscriptScanContext {
                credential: &cred,
                agent_id: &agent_id,
                session_id_override: Some(&session_id),
                task_id: task_id.as_deref(),
                host: &self.opts.host_label,
                fallback_ts_ms: epoch_now_ms(),
                is_subagent: false,
            };
            let scanned =
                scan_projects_dir(&projects_dir, &prev_cursors, Some(&native_sid), &ctx, None)?;
            lock_or_recover(&sess).transcript_cursors = scanned.cursors;
            let uncounted: Vec<_> = {
                let accounted = lock_or_recover(&self.live_dedup_keys);
                scanned
                    .events
                    .into_iter()
                    .filter(|ev| {
                        !live_dedup_keys.contains(&ev.dedup_key)
                            && !accounted.contains(&ev.dedup_key)
                    })
                    .collect()
            };
            let _ = ingest_transcript_events(&self.usage, uncounted)?;
            for p in scanned.profiles {
                let _ = self.usage.ingest_quota_profile(p);
            }
        }

        let mut snap = self.usage.session_snapshot(&session_id);
        // Attach live quota profiles/snapshots for the session's buckets even before the first
        // token event (for example when a `rate_limit_event` arrives before `result`).
        if let Ok((primary, secondary)) = claude_bucket_keys(&cred) {
            let wanted: BTreeSet<String> = std::iter::once(primary).chain(secondary).collect();
            for p in self.usage.quota_profiles() {
                if wanted.contains(&p.bucket_key)
                    && !snap
                        .quota_profiles
                        .iter()
                        .any(|x| x.bucket_key == p.bucket_key)
                {
                    snap.quota_profiles.push(p);
                }
            }
            for q in self.usage.quota_snapshots() {
                if wanted.contains(&q.bucket_key)
                    && !snap
                        .quota_snapshots
                        .iter()
                        .any(|x| x.bucket_key == q.bucket_key && x.constraint_id == q.constraint_id)
                {
                    snap.quota_snapshots.push(q);
                }
            }
        }
        Ok(snap)
    }
}
