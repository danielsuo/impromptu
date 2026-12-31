//! Non-clobbering ephemeral per-session hook bridge ([`HookBridge`]) and Impromptu
//! [`HookDispatcher`] forwarding runtime hook events (`PreToolUse`, `PostToolUse`, `Stop`,
//! `Notification`, `SubagentStop`) into [`AgentEvent::HookFired`] and [`Context`] handlers
//! without touching user or repository CLI dotfiles.

use crate::wire::{agent_origin, validate_identifier_slug, AgentEvent, HookPhase};
use impromptu_core::redact::{redact_json, redact_secrets, REDACTED};
use impromptu_core::{lock_or_recover, BoxFut, Context, Event, EventQueue};
use crate::generate_random_secret as generate_store_secret;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::future::Future;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use subtle::ConstantTimeEq;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

pub const IMP_RUNTIME_DIR_ENV: &str = "IMP_RUNTIME_DIR";
pub const MCP_IMPROMPTU_TOOL_PREFIX: &str = "mcp__impromptu__";
pub const MAX_HOOK_FRAME_BYTES: usize = 256 * 1024;
const MAX_UNIX_SOCKET_PATH_BYTES: usize = 103;
const HOOK_SOCKET_FILE: &str = "hook.sock";
const HOOK_TOKEN_FILE: &str = "hook.token";
const HOOK_SCRIPT_FILE: &str = "hook.sh";
const HOOK_CONFIG_FILE: &str = "hooks.json";

/// Generates a 256-bit (64 lowercase hex char) CSPRNG per-session token from `/dev/urandom`.
pub fn generate_session_token() -> Result<String, String> {
    generate_store_secret().map(hex::encode)
}

/// Validates a presented bearer/hook token against `expected` in constant time via
/// [`subtle::ConstantTimeEq`] across fixed-size SHA-256 digests and fixed-width byte lengths.
pub fn constant_time_token_eq(expected: &str, presented: &str) -> bool {
    if expected.is_empty() {
        return false;
    }
    let exp_digest = Sha256::digest(expected.as_bytes());
    let got_digest = Sha256::digest(presented.as_bytes());
    let digest_eq = exp_digest.as_slice().ct_eq(got_digest.as_slice());
    let len_eq = (expected.len() as u64)
        .to_le_bytes()
        .ct_eq(&(presented.len() as u64).to_le_bytes());
    bool::from(digest_eq & len_eq)
}

/// Normalizes literal secret values (deduplicated, non-empty, sorted longest-first).
pub(crate) fn normalize_secret_literals<I, S>(items: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut set = BTreeSet::new();
    for item in items {
        let s = item.as_ref().trim();
        if !s.is_empty() {
            set.insert(s.to_string());
        }
    }
    let mut out: Vec<String> = set.into_iter().collect();
    out.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    out
}

/// Scrubs `raw` with [`redact_secrets`] plus exact replacement of `literals`.
pub(crate) fn scrub_text_with_literals(raw: &str, literals: &[String]) -> String {
    let mut scrubbed = raw.to_string();
    for lit in literals {
        if !lit.is_empty() && scrubbed.contains(lit.as_str()) {
            scrubbed = scrubbed.replace(lit.as_str(), REDACTED);
        }
    }
    redact_secrets(&scrubbed)
}

/// Recursively scrubs `val` with [`redact_json`] plus exact replacement of `literals`.
pub(crate) fn scrub_json_with_literals(val: &Value, literals: &[String]) -> Value {
    let redacted = redact_json(val);
    if literals.is_empty() {
        return redacted;
    }
    replace_literals_in_value(redacted, literals)
}

fn replace_literals_in_value(val: Value, literals: &[String]) -> Value {
    match val {
        Value::String(s) => {
            let mut out = s;
            for lit in literals {
                if !lit.is_empty() && out.contains(lit.as_str()) {
                    out = out.replace(lit.as_str(), REDACTED);
                }
            }
            Value::String(out)
        }
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|v| replace_literals_in_value(v, literals))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(k, v)| (k, replace_literals_in_value(v, literals)))
                .collect(),
        ),
        other => other,
    }
}

const OWNER_PID_FILE: &str = ".owner.pid";

fn live_session_dirs() -> &'static Mutex<BTreeSet<PathBuf>> {
    static LIVE: std::sync::OnceLock<Mutex<BTreeSet<PathBuf>>> = std::sync::OnceLock::new();
    LIVE.get_or_init(|| Mutex::new(BTreeSet::new()))
}

#[cfg(unix)]
fn current_uid_suffix() -> String {
    use std::os::unix::fs::MetadataExt;
    fs::metadata("/proc/self")
        .map(|m| format!("-{}", m.uid()))
        .unwrap_or_default()
}

#[cfg(not(unix))]
fn current_uid_suffix() -> String {
    String::new()
}

fn is_other_live_process_owner(dir: &Path) -> bool {
    let pid_path = dir.join(OWNER_PID_FILE);
    let Ok(meta) = fs::symlink_metadata(&pid_path) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return false;
    }
    let Ok(raw) = fs::read_to_string(&pid_path) else {
        return false;
    };
    let Ok(pid) = raw.trim().parse::<u32>() else {
        return false;
    };
    if pid == 0 || pid == std::process::id() {
        return false;
    }
    let proc_root = Path::new("/proc");
    if proc_root.is_dir() {
        return proc_root.join(pid.to_string()).exists();
    }
    false
}

/// Resolves the default ephemeral bridge runtime root (`$IMP_RUNTIME_DIR/agents` if set to an
/// absolute path, otherwise `<os_temp_dir>/imp-ag-<uid>`). Never points into `$HOME` dotfiles or `cwd`.
pub fn default_bridge_runtime_root() -> PathBuf {
    if let Ok(raw) = std::env::var(IMP_RUNTIME_DIR_ENV) {
        let p = PathBuf::from(raw.trim());
        if p.is_absolute() {
            return p.join("agents");
        }
    }
    std::env::temp_dir().join(format!("imp-ag{}", current_uid_suffix()))
}

/// Refcounted owner-only (`0700`) per-session ephemeral directory whose interior files/sockets are
/// all written `0600` and deterministically scrubbed + removed when all handles drop.
#[derive(Clone)]
pub(crate) struct EphemeralSessionDir(Arc<EphemeralSessionDirInner>);

struct EphemeralSessionDirInner {
    path: PathBuf,
}

impl EphemeralSessionDir {
    pub(crate) fn create(root: &Path, session_id: &str) -> Result<Self, String> {
        let sid = validate_identifier_slug("session_id", session_id)?;
        ensure_private_dir(root)?;
        let secret = generate_store_secret()?;
        let suffix = hex::encode(&secret[..6]);
        let dir = root.join(format!("{sid}-{suffix}"));
        // Register in `live_session_dirs` BEFORE creating on disk so concurrent sweepers never race.
        lock_or_recover(live_session_dirs()).insert(dir.clone());
        if let Err(err) = create_new_private_dir(&dir) {
            lock_or_recover(live_session_dirs()).remove(&dir);
            return Err(err);
        }
        let guard = Self(Arc::new(EphemeralSessionDirInner { path: dir.clone() }));
        write_ephemeral_file_0600(
            &dir.join(OWNER_PID_FILE),
            std::process::id().to_string().as_bytes(),
        )?;
        Ok(guard)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0.path
    }
}

impl Drop for EphemeralSessionDirInner {
    fn drop(&mut self) {
        cleanup_ephemeral_session_dir(&self.path);
        lock_or_recover(live_session_dirs()).remove(&self.path);
    }
}

fn ensure_private_dir(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return Err(format!(
                    "bridge runtime root '{}' must be a real directory (not a symlink or file)",
                    path.display()
                ));
            }
            set_mode(path, 0o700)?;
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                fs::create_dir_all(parent)
                    .map_err(|err| format!("create parent '{}': {err}", parent.display()))?;
            }
            match create_new_private_dir(path) {
                Ok(()) => Ok(()),
                Err(_)
                    if fs::symlink_metadata(path)
                        .is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink()) =>
                {
                    set_mode(path, 0o700)
                }
                Err(err) => Err(err),
            }
        }
        Err(e) => Err(format!(
            "stat bridge runtime root '{}': {e}",
            path.display()
        )),
    }
}

fn create_new_private_dir(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(false)
            .create(path)
            .map_err(|e| format!("create ephemeral dir '{}': {e}", path.display()))?;
    }
    #[cfg(not(unix))]
    {
        fs::DirBuilder::new()
            .recursive(false)
            .create(path)
            .map_err(|e| format!("create ephemeral dir '{}': {e}", path.display()))?;
    }
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("verify ephemeral dir '{}': {e}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(format!(
            "ephemeral dir '{}' is not a plain directory",
            path.display()
        ));
    }
    set_mode(path, 0o700)
}

/// Atomically creates a brand-new `0600` file (refusing existing paths and symlinks).
pub(crate) fn write_ephemeral_file_0600(path: &Path, contents: &[u8]) -> Result<(), String> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(path)
        .map_err(|e| format!("create 0600 file '{}': {e}", path.display()))?;
    file.write_all(contents)
        .and_then(|()| file.flush())
        .map_err(|e| format!("write 0600 file '{}': {e}", path.display()))?;
    drop(file);
    set_mode(path, 0o600)
}

pub(crate) fn set_mode(path: &Path, mode: u32) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .map_err(|e| format!("chmod {:04o} '{}': {e}", mode, path.display()))?;
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
    Ok(())
}

/// Zeroes secret token files best-effort before unlinking without following symlinks.
pub(crate) fn scrub_and_remove_file(path: &Path, zero_contents: bool) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if zero_contents && meta.file_type().is_file() && !meta.file_type().is_symlink() {
        let len = usize::try_from(meta.len().min(4096)).unwrap_or(0);
        if len > 0 {
            if let Ok(mut f) = OpenOptions::new().write(true).open(path) {
                let zeros = vec![0u8; len];
                let _ = f.write_all(&zeros).and_then(|()| f.flush());
            }
        }
    }
    let _ = fs::remove_file(path);
}

/// Safely scrubs token files and removes a per-session ephemeral directory (never following symlinks).
pub(crate) fn cleanup_ephemeral_session_dir(dir: &Path) {
    let Ok(meta) = fs::symlink_metadata(dir) else {
        return;
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return;
    }
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            let is_tok = p
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e == "token");
            scrub_and_remove_file(&p, is_tok);
        }
    }
    let _ = fs::remove_dir_all(dir);
}

/// Sweeps stale `<session_id>-<12hex>` ephemeral bridge directories under `root` not in
/// `active_sessions`, skipping symlinks and unrelated paths.
pub fn sweep_stale_session_dirs(
    root: &Path,
    active_sessions: &BTreeSet<String>,
) -> Result<usize, String> {
    let meta = match fs::symlink_metadata(root) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(format!("stat '{}': {e}", root.display())),
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(format!("'{}' is not a plain directory", root.display()));
    }
    let mut removed = 0usize;
    let entries = fs::read_dir(root).map_err(|e| format!("read_dir '{}': {e}", root.display()))?;
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_symlink() || !ft.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        let Some((sid, suffix)) = name.rsplit_once('-') else {
            continue;
        };
        let is_hex12 = suffix.len() == 12 && suffix.bytes().all(|b| b.is_ascii_hexdigit());
        let path = entry.path();
        if is_hex12
            && validate_identifier_slug("session_id", sid).is_ok()
            && !active_sessions.contains(sid)
            && !lock_or_recover(live_session_dirs()).contains(&path)
            && !is_other_live_process_owner(&path)
        {
            cleanup_ephemeral_session_dir(&path);
            removed += 1;
        }
    }
    Ok(removed)
}

/// Canonical runtime lifecycle hook events bridged into [`AgentEvent::HookFired`] and
/// [`HookDispatcher`].
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
pub enum HookEventKind {
    #[serde(alias = "pre_tool_use")]
    PreToolUse,
    #[serde(alias = "post_tool_use")]
    PostToolUse,
    #[serde(alias = "stop")]
    Stop,
    #[serde(alias = "notification")]
    Notification,
    #[serde(alias = "subagent_stop")]
    SubagentStop,
}

impl HookEventKind {
    pub const ALL: &'static [Self] = &[
        Self::PreToolUse,
        Self::PostToolUse,
        Self::Stop,
        Self::Notification,
        Self::SubagentStop,
    ];

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim() {
            "PreToolUse" | "pre_tool_use" => Ok(Self::PreToolUse),
            "PostToolUse" | "post_tool_use" => Ok(Self::PostToolUse),
            "Stop" | "stop" => Ok(Self::Stop),
            "Notification" | "notification" => Ok(Self::Notification),
            "SubagentStop" | "subagent_stop" => Ok(Self::SubagentStop),
            other => Err(format!(
                "unsupported hook event '{other}' (expected PreToolUse, PostToolUse, Stop, Notification, or SubagentStop)"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::PreToolUse => "PreToolUse",
            Self::PostToolUse => "PostToolUse",
            Self::Stop => "Stop",
            Self::Notification => "Notification",
            Self::SubagentStop => "SubagentStop",
        }
    }

    /// Disjoint `agent.hook.*` Impromptu event name (never re-enters `packages/turn`'s `tool.call`).
    pub fn impromptu_event_name(self) -> &'static str {
        match self {
            Self::PreToolUse => "agent.hook.pre_tool_use",
            Self::PostToolUse => "agent.hook.post_tool_use",
            Self::Stop => "agent.hook.stop",
            Self::Notification => "agent.hook.notification",
            Self::SubagentStop => "agent.hook.subagent_stop",
        }
    }
}

/// Parses a list of requested hook event names (defaulting to [`HookEventKind::ALL`] when empty).
pub fn parse_subscribed_hooks(raw: &[String]) -> Result<Vec<HookEventKind>, String> {
    if raw.is_empty() {
        return Ok(HookEventKind::ALL.to_vec());
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(raw.len());
    for entry in raw {
        let kind = HookEventKind::parse(entry)?;
        if seen.insert(kind) {
            out.push(kind);
        }
    }
    Ok(out)
}

/// Decision returned from [`HookDispatcher`] back to the runtime hook invoker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "decision", rename_all = "snake_case", deny_unknown_fields)]
pub enum HookDecision {
    Allow {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    Block {
        reason: String,
    },
    Modify {
        updated_input: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
}

impl Default for HookDecision {
    fn default() -> Self {
        Self::allow()
    }
}

impl HookDecision {
    pub fn allow() -> Self {
        Self::Allow { reason: None }
    }

    pub fn allow_with_reason(reason: impl Into<String>) -> Self {
        Self::Allow {
            reason: Some(reason.into()),
        }
    }

    pub fn block(reason: impl Into<String>) -> Self {
        let r = reason.into();
        let trimmed = r.trim();
        Self::Block {
            reason: if trimmed.is_empty() {
                "blocked by hook".into()
            } else {
                trimmed.into()
            },
        }
    }

    pub fn modify(updated_input: Value, reason: Option<String>) -> Self {
        Self::Modify {
            updated_input,
            reason: reason
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
        }
    }

    pub fn is_blocked(&self) -> bool {
        matches!(self, Self::Block { .. })
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Allow { reason } | Self::Modify { reason, .. } => reason.as_deref(),
            Self::Block { reason } => Some(reason.as_str()),
        }
    }

    pub(crate) fn scrubbed(&self, literals: &[String]) -> Self {
        match self {
            Self::Allow { reason } => Self::Allow {
                reason: reason
                    .as_deref()
                    .map(|r| scrub_text_with_literals(r, literals)),
            },
            Self::Block { reason } => Self::Block {
                reason: scrub_text_with_literals(reason, literals),
            },
            Self::Modify {
                updated_input,
                reason,
            } => Self::Modify {
                updated_input: scrub_json_with_literals(updated_input, literals),
                reason: reason
                    .as_deref()
                    .map(|r| scrub_text_with_literals(r, literals)),
            },
        }
    }

    /// Parses an Impromptu kernel callback [`Value`] into a [`HookDecision`] (`null`/`{}` -> `Allow`).
    pub fn from_callback_value(val: &Value) -> Result<Self, String> {
        match val {
            Value::Null => Ok(Self::allow()),
            Value::Object(map) if map.is_empty() => Ok(Self::allow()),
            Value::Object(map) if map.contains_key("decision") => {
                serde_json::from_value(val.clone())
                    .map_err(|e| format!("invalid hook decision output: {e}"))
            }
            _ => Ok(Self::allow()),
        }
    }
}

/// Normalized runtime hook callback invocation passed to [`HookDispatcher`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HookInvocation {
    pub session_id: String,
    pub agent_id: String,
    pub runtime_id: String,
    pub origin: String,
    pub event: HookEventKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_input: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_output: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default)]
    pub stop_hook_active: bool,
    /// `true` when `tool_name` belongs to `mcp__impromptu__*` (already single-gate authorized by
    /// `McpBridge`, so outer `PreToolUse` listeners should not open duplicate approval prompts).
    #[serde(default)]
    pub single_gate_mcp: bool,
    #[serde(default)]
    pub payload: Value,
}

type HookHandlerFn =
    Arc<dyn Fn(HookInvocation) -> BoxFut<Result<HookDecision, String>> + Send + Sync>;

struct RegisteredHook {
    filter: Option<HookEventKind>,
    handler: HookHandlerFn,
}

#[derive(Default)]
struct DispatcherState {
    handlers: Vec<RegisteredHook>,
    context: Option<Arc<tokio::sync::Mutex<Context>>>,
}

/// Composable Impromptu hook dispatcher forwarding bridged runtime hooks to typed handlers and an
/// optional [`impromptu_core::Context`] (`agent.hook.*`) with fail-closed `Allow`/`Block`/`Modify`
/// composition.
#[derive(Clone, Default)]
pub struct HookDispatcher {
    state: Arc<Mutex<DispatcherState>>,
    next_seq: Arc<AtomicU64>,
}

impl HookDispatcher {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_context(ctx: Arc<tokio::sync::Mutex<Context>>) -> Self {
        let d = Self::new();
        d.attach_context(ctx);
        d
    }

    pub fn attach_context(&self, ctx: Arc<tokio::sync::Mutex<Context>>) {
        lock_or_recover(&self.state).context = Some(ctx);
    }

    pub fn detach_context(&self) {
        lock_or_recover(&self.state).context = None;
    }

    pub fn on<F, Fut>(&self, event: HookEventKind, handler: F)
    where
        F: Fn(HookInvocation) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<HookDecision, String>> + Send + 'static,
    {
        lock_or_recover(&self.state).handlers.push(RegisteredHook {
            filter: Some(event),
            handler: Arc::new(move |inv| Box::pin(handler(inv))),
        });
    }

    pub fn on_any<F, Fut>(&self, handler: F)
    where
        F: Fn(HookInvocation) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<HookDecision, String>> + Send + 'static,
    {
        lock_or_recover(&self.state).handlers.push(RegisteredHook {
            filter: None,
            handler: Arc::new(move |inv| Box::pin(handler(inv))),
        });
    }

    pub fn has_listeners(&self) -> bool {
        let g = lock_or_recover(&self.state);
        !g.handlers.is_empty() || g.context.is_some()
    }

    pub fn subscribed_events(&self) -> Vec<HookEventKind> {
        let g = lock_or_recover(&self.state);
        if g.context.is_some() || g.handlers.iter().any(|h| h.filter.is_none()) {
            return HookEventKind::ALL.to_vec();
        }
        let mut set = BTreeSet::new();
        for h in &g.handlers {
            if let Some(ev) = h.filter {
                set.insert(ev);
            }
        }
        set.into_iter().collect()
    }

    pub async fn dispatch(
        &self,
        inv: &HookInvocation,
        cancel: &CancellationToken,
    ) -> Result<HookDecision, String> {
        let (matching, maybe_ctx) = {
            let g = lock_or_recover(&self.state);
            let m: Vec<HookHandlerFn> = g
                .handlers
                .iter()
                .filter(|h| h.filter.is_none_or(|k| k == inv.event))
                .map(|h| Arc::clone(&h.handler))
                .collect();
            (m, g.context.clone())
        };

        let mut current = inv.clone();
        let mut effective = HookDecision::allow();

        for handler in matching {
            let decision = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err("hook session cancelled".into()),
                res = handler(current.clone()) => res?,
            };
            if fold_decision(&mut current, &mut effective, decision) {
                return Ok(effective);
            }
        }

        if let Some(ctx_lock) = maybe_ctx {
            let payload = serde_json::to_value(&current).map_err(|e| e.to_string())?;
            let ev = Event::new(current.event.impromptu_event_name(), payload);
            let seq = self.next_seq.fetch_add(1, Ordering::Relaxed) + 1;
            let queue = EventQueue::default();
            let mut step_err: Option<String> = None;
            let mut blocked = false;
            let dispatch_res = {
                let mut ctx = ctx_lock.lock().await;
                ctx.dispatch_event_with(ev, seq, &queue, cancel, |live_ev, out| {
                    if blocked || step_err.is_some() {
                        return;
                    }
                    match HookDecision::from_callback_value(&out.value) {
                        Ok(dec) => {
                            let prev_input = current.tool_input.clone();
                            blocked = fold_decision(&mut current, &mut effective, dec);
                            if current.tool_input != prev_input {
                                if let (Value::Object(obj), Some(updated)) =
                                    (&mut live_ev.payload, &current.tool_input)
                                {
                                    obj.insert("tool_input".into(), updated.clone());
                                    if let Some(Value::Object(p)) = obj.get_mut("payload") {
                                        p.insert("tool_input".into(), updated.clone());
                                    }
                                }
                            }
                        }
                        Err(e) => step_err = Some(e),
                    }
                })
                .await
            };
            if let Err((fn_name, err)) = dispatch_res {
                return Err(format!("hook callback '{fn_name}' failed: {err}"));
            }
            if let Some(err) = step_err {
                return Err(err);
            }
        }

        Ok(effective)
    }
}

/// Folds `next` into `effective` and `current`; returns `true` when `Block` short-circuits.
fn fold_decision(
    current: &mut HookInvocation,
    effective: &mut HookDecision,
    next: HookDecision,
) -> bool {
    match next {
        HookDecision::Block { reason } => {
            *effective = HookDecision::block(reason);
            true
        }
        HookDecision::Modify {
            updated_input,
            reason,
        } => {
            current.tool_input = Some(updated_input.clone());
            if let Value::Object(map) = &mut current.payload {
                map.insert("tool_input".into(), updated_input.clone());
            }
            let merged_reason = reason.or_else(|| effective.reason().map(Into::into));
            *effective = HookDecision::Modify {
                updated_input,
                reason: merged_reason,
            };
            false
        }
        HookDecision::Allow { reason } => {
            if let (HookDecision::Allow { reason: cur }, Some(r)) = (effective, reason) {
                if !r.trim().is_empty() {
                    *cur = Some(r);
                }
            }
            false
        }
    }
}

/// Ephemeral per-session hook bridge descriptor delivered to runtime plugins on `Create`/`Resume`.
///
/// The session auth token is held in a private field, omitted from `Debug` (`[REDACTED]`), and
/// materialized on disk solely as the `0600` [`Self::token_file`] inside [`Self::runtime_dir`].
#[derive(Clone, PartialEq, Eq)]
pub struct HookBridgeDescriptor {
    pub session_id: String,
    pub runtime_dir: PathBuf,
    pub socket_path: PathBuf,
    pub script_path: PathBuf,
    pub token_file: PathBuf,
    pub hooks_config_path: PathBuf,
    pub subscribed_hooks: Vec<HookEventKind>,
    auth_token: String,
}

impl HookBridgeDescriptor {
    /// Returns the per-session CSPRNG hook authentication token (never log or place in `argv`).
    pub fn auth_token(&self) -> &str {
        &self.auth_token
    }

    /// Returns the `["/bin/sh", "<script_path>", "<HookEvent>"]` invocation vector for `event`
    /// (executes the `0600` script cleanly with zero secrets in `argv` or environment).
    pub fn command_for(&self, event: HookEventKind) -> Vec<String> {
        vec![
            "/bin/sh".into(),
            self.script_path.to_string_lossy().into_owned(),
            event.as_str().into(),
        ]
    }
}

impl fmt::Debug for HookBridgeDescriptor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HookBridgeDescriptor")
            .field("session_id", &self.session_id)
            .field("runtime_dir", &self.runtime_dir)
            .field("socket_path", &self.socket_path)
            .field("script_path", &self.script_path)
            .field("token_file", &self.token_file)
            .field("hooks_config_path", &self.hooks_config_path)
            .field("subscribed_hooks", &self.subscribed_hooks)
            .field("auth_token", &REDACTED)
            .finish()
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct HookWireRequest {
    #[serde(default)]
    token: String,
    #[serde(default)]
    hook_event: Option<String>,
    #[serde(default)]
    turn_id: Option<String>,
    #[serde(default)]
    payload: Value,
}

/// Wire response returned over the ephemeral `0600` hook Unix socket and printed by `hook.sh`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HookWireResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hook_event: Option<HookEventKind>,
    #[serde(flatten, default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<HookDecision>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stop_circuit_open: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub single_gate_mcp: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl HookWireResponse {
    fn err(msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            hook_event: None,
            decision: None,
            stop_circuit_open: false,
            single_gate_mcp: false,
            error: Some(msg.into()),
        }
    }
}

/// Callback receiving canonical [`AgentEvent::HookFired`] events emitted by [`HookBridge`].
pub type HookEventEmitFn =
    Arc<dyn Fn(Option<String>, AgentEvent) -> BoxFut<Result<(), String>> + Send + Sync>;

/// Standalone startup configuration for [`HookBridge::start`].
pub struct HookBridgeStartConfig {
    pub session_id: String,
    pub agent_id: String,
    pub runtime_id: String,
    pub subscribed_hooks: Vec<HookEventKind>,
    pub max_stop_continuations: u32,
    pub runtime_root: Option<PathBuf>,
    pub dispatcher: HookDispatcher,
    pub on_hook_fired: HookEventEmitFn,
    pub extra_redacted_literals: Vec<String>,
}

pub(crate) struct HookBridgeParams {
    pub session_id: String,
    pub agent_id: String,
    pub runtime_id: String,
    pub subscribed_hooks: Vec<HookEventKind>,
    pub max_stop_continuations: u32,
    pub session_dir: EphemeralSessionDir,
    pub dispatcher: HookDispatcher,
    pub on_hook_fired: HookEventEmitFn,
    pub extra_redacted_literals: Vec<String>,
    pub parent_cancel: CancellationToken,
}

#[derive(Default)]
struct StopCircuitState {
    turn_id: Option<String>,
    blocked_continuations: u32,
    open: bool,
}

#[derive(Clone)]
struct HookServerState {
    session_id: String,
    agent_id: String,
    runtime_id: String,
    auth_token: String,
    revoked: Arc<AtomicBool>,
    subscribed: BTreeSet<HookEventKind>,
    max_stop_continuations: u32,
    stop_state: Arc<Mutex<StopCircuitState>>,
    dispatcher: HookDispatcher,
    on_hook_fired: HookEventEmitFn,
    redacted_literals: Arc<Vec<String>>,
    cancel: CancellationToken,
}

/// Live per-session ephemeral hook bridge. Revokes credentials, shuts down the `0600` Unix socket,
/// and unlinks all ephemeral files deterministically on [`Self::shutdown`] or [`Drop`].
pub struct HookBridge {
    descriptor: HookBridgeDescriptor,
    revoked: Arc<AtomicBool>,
    stop_state: Arc<Mutex<StopCircuitState>>,
    cancel: CancellationToken,
    task: Option<JoinHandle<()>>,
    _session_dir: EphemeralSessionDir,
}

impl HookBridge {
    /// Starts a standalone per-session [`HookBridge`] rooted under `cfg.runtime_root` (or
    /// [`default_bridge_runtime_root`] when `None`).
    pub fn start(cfg: HookBridgeStartConfig) -> Result<Self, String> {
        let root = cfg.runtime_root.unwrap_or_else(default_bridge_runtime_root);
        let session_dir = EphemeralSessionDir::create(&root, &cfg.session_id)?;
        Self::start_in(HookBridgeParams {
            session_id: cfg.session_id,
            agent_id: cfg.agent_id,
            runtime_id: cfg.runtime_id,
            subscribed_hooks: cfg.subscribed_hooks,
            max_stop_continuations: cfg.max_stop_continuations,
            session_dir,
            dispatcher: cfg.dispatcher,
            on_hook_fired: cfg.on_hook_fired,
            extra_redacted_literals: cfg.extra_redacted_literals,
            parent_cancel: CancellationToken::new(),
        })
    }

    pub(crate) fn start_in(params: HookBridgeParams) -> Result<Self, String> {
        let subscribed: Vec<HookEventKind> = if params.subscribed_hooks.is_empty() {
            HookEventKind::ALL.to_vec()
        } else {
            let mut seen = BTreeSet::new();
            params
                .subscribed_hooks
                .into_iter()
                .filter(|k| seen.insert(*k))
                .collect()
        };
        let dir = params.session_dir.path().to_path_buf();
        let socket_path = dir.join(HOOK_SOCKET_FILE);
        if socket_path.as_os_str().len() > MAX_UNIX_SOCKET_PATH_BYTES {
            return Err(format!(
                "ephemeral hook socket path '{}' exceeds {MAX_UNIX_SOCKET_PATH_BYTES} bytes; set a shorter {IMP_RUNTIME_DIR_ENV}",
                socket_path.display()
            ));
        }
        let token_file = dir.join(HOOK_TOKEN_FILE);
        let script_path = dir.join(HOOK_SCRIPT_FILE);
        let hooks_config_path = dir.join(HOOK_CONFIG_FILE);

        let auth_token = generate_session_token()?;
        write_ephemeral_file_0600(&token_file, auth_token.as_bytes())?;
        write_ephemeral_file_0600(&script_path, render_hook_script().as_bytes())?;

        let listener = UnixListener::bind(&socket_path)
            .map_err(|e| format!("bind hook socket '{}': {e}", socket_path.display()))?;
        set_mode(&socket_path, 0o600)?;

        let hooks_manifest = render_hooks_manifest(&params.session_id, &script_path, &subscribed)?;
        write_ephemeral_file_0600(&hooks_config_path, hooks_manifest.as_bytes())?;

        let mut lits = params.extra_redacted_literals;
        lits.push(auth_token.clone());
        let redacted_literals = Arc::new(normalize_secret_literals(lits));

        let revoked = Arc::new(AtomicBool::new(false));
        let stop_state = Arc::new(Mutex::new(StopCircuitState::default()));
        let cancel = params.parent_cancel.child_token();
        let state = HookServerState {
            session_id: params.session_id.clone(),
            agent_id: params.agent_id,
            runtime_id: params.runtime_id,
            auth_token: auth_token.clone(),
            revoked: Arc::clone(&revoked),
            subscribed: subscribed.iter().copied().collect(),
            max_stop_continuations: params.max_stop_continuations,
            stop_state: Arc::clone(&stop_state),
            dispatcher: params.dispatcher,
            on_hook_fired: params.on_hook_fired,
            redacted_literals,
            cancel: cancel.clone(),
        };

        let loop_cancel = cancel.clone();
        let task = tokio::spawn(async move {
            let mut conns = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    biased;
                    _ = loop_cancel.cancelled() => break,
                    accept_res = listener.accept() => {
                        match accept_res {
                            Ok((stream, _)) => {
                                let st = state.clone();
                                conns.spawn(async move {
                                    handle_hook_connection(stream, st).await;
                                });
                            }
                            Err(_) => break,
                        }
                    }
                    Some(_) = conns.join_next(), if !conns.is_empty() => {}
                }
            }
            conns.shutdown().await;
        });

        let descriptor = HookBridgeDescriptor {
            session_id: params.session_id,
            runtime_dir: dir,
            socket_path,
            script_path,
            token_file,
            hooks_config_path,
            subscribed_hooks: subscribed,
            auth_token,
        };
        Ok(Self {
            descriptor,
            revoked,
            stop_state,
            cancel,
            task: Some(task),
            _session_dir: params.session_dir,
        })
    }

    pub fn descriptor(&self) -> &HookBridgeDescriptor {
        &self.descriptor
    }

    /// Resets per-turn `Stop`-hook continuation tracking when a new user turn begins.
    pub fn reset_turn_stop_circuit(&self, turn_id: Option<&str>) {
        let mut g = lock_or_recover(&self.stop_state);
        g.turn_id = turn_id.map(Into::into);
        g.blocked_continuations = 0;
        g.open = false;
    }

    /// Immediately revokes the session hook token and unlinks socket/token/script/config files.
    pub fn revoke(&self) {
        self.revoked.store(true, Ordering::Release);
        self.cancel.cancel();
        self.unlink_files();
    }

    fn unlink_files(&self) {
        scrub_and_remove_file(&self.descriptor.token_file, true);
        scrub_and_remove_file(&self.descriptor.socket_path, false);
        scrub_and_remove_file(&self.descriptor.script_path, false);
        scrub_and_remove_file(&self.descriptor.hooks_config_path, false);
    }

    /// Deterministically revokes credentials, drains the socket listener, and removes temp files.
    pub async fn shutdown(mut self) {
        self.revoke();
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for HookBridge {
    fn drop(&mut self) {
        self.revoke();
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// Sends a single hook callback frame to `socket_path` over Unix domain socket and parses the
/// [`HookWireResponse`] (typed Rust client matching the `0600` `hook.sh` wire protocol).
pub async fn send_hook_callback(
    socket_path: &Path,
    token: &str,
    event: HookEventKind,
    turn_id: Option<&str>,
    payload: Value,
) -> Result<HookWireResponse, String> {
    send_raw_hook_callback(socket_path, token, event.as_str(), turn_id, payload).await
}

/// Like [`send_hook_callback`], accepting a raw hook event name string for boundary testing.
pub async fn send_raw_hook_callback(
    socket_path: &Path,
    token: &str,
    hook_event: &str,
    turn_id: Option<&str>,
    payload: Value,
) -> Result<HookWireResponse, String> {
    let mut stream = UnixStream::connect(socket_path)
        .await
        .map_err(|e| format!("connect hook socket '{}': {e}", socket_path.display()))?;
    let mut frame = serde_json::to_vec(&json!({
        "token": token,
        "hook_event": hook_event,
        "turn_id": turn_id,
        "payload": payload,
    }))
    .map_err(|e| e.to_string())?;
    frame.push(b'\n');
    stream
        .write_all(&frame)
        .await
        .map_err(|e| format!("write hook frame: {e}"))?;
    stream
        .shutdown()
        .await
        .map_err(|e| format!("half-close hook socket: {e}"))?;
    let mut reader = BufReader::new(stream);
    let line = read_bounded_frame(&mut reader, MAX_HOOK_FRAME_BYTES)
        .await?
        .ok_or_else(|| "hook bridge closed socket without reply".to_string())?;
    serde_json::from_slice(&line).map_err(|e| format!("decode hook reply: {e}"))
}

async fn handle_hook_connection(stream: UnixStream, state: HookServerState) {
    let (rd, mut wr) = stream.into_split();
    let mut reader = BufReader::new(rd);
    let resp = tokio::select! {
        biased;
        _ = state.cancel.cancelled() => return,
        frame = read_bounded_frame(&mut reader, MAX_HOOK_FRAME_BYTES) => {
            match frame {
                Ok(Some(bytes)) => process_hook_frame(&bytes, &state).await,
                Ok(None) => return,
                Err(e) => HookWireResponse::err(scrub_text_with_literals(&e, &state.redacted_literals)),
            }
        }
    };
    if let Ok(mut encoded) = serde_json::to_vec(&resp) {
        encoded.push(b'\n');
        let _ = wr.write_all(&encoded).await;
        let _ = wr.shutdown().await;
    }
}

async fn read_bounded_frame<R: AsyncRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<Vec<u8>>, String> {
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        match reader.read(&mut byte).await {
            Ok(0) => {
                return if buf.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(buf))
                };
            }
            Ok(_) => {
                if byte[0] == b'\n' {
                    return Ok(Some(buf));
                }
                if buf.len() >= max_bytes {
                    return Err(format!("hook frame exceeds {max_bytes} byte limit"));
                }
                buf.push(byte[0]);
            }
            Err(e) => return Err(format!("read hook frame: {e}")),
        }
    }
}

async fn process_hook_frame(bytes: &[u8], state: &HookServerState) -> HookWireResponse {
    if state.revoked.load(Ordering::Acquire) {
        return HookWireResponse::err("unauthorized: session hook token revoked");
    }
    let req: HookWireRequest = match serde_json::from_slice(bytes) {
        Ok(r) => r,
        Err(e) => {
            return HookWireResponse::err(format!(
                "invalid hook request: {}",
                scrub_text_with_literals(&e.to_string(), &state.redacted_literals)
            ));
        }
    };
    if state.revoked.load(Ordering::Acquire)
        || !constant_time_token_eq(&state.auth_token, &req.token)
    {
        return HookWireResponse::err("unauthorized: invalid or expired hook token");
    }

    let raw_event = req
        .hook_event
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            req.payload
                .get("hook_event_name")
                .or_else(|| req.payload.get("event"))
                .and_then(Value::as_str)
        })
        .unwrap_or("");
    let kind = match HookEventKind::parse(raw_event) {
        Ok(k) => k,
        Err(e) => {
            return HookWireResponse::err(scrub_text_with_literals(&e, &state.redacted_literals));
        }
    };
    if !state.subscribed.contains(&kind) {
        return HookWireResponse::err(format!(
            "hook event '{}' is not subscribed for session '{}'",
            kind.as_str(),
            state.session_id
        ));
    }

    let inv = build_invocation(state, kind, req.turn_id, req.payload);
    let single_gate_mcp = inv.single_gate_mcp;
    let stop_hook_active = inv.stop_hook_active;
    let turn_id = inv.turn_id.clone();

    let (phase, raw_decision, stop_circuit_open) =
        match state.dispatcher.dispatch(&inv, &state.cancel).await {
            Ok(dec) => {
                let (dec, circuit_open) = apply_stop_circuit(state, &inv, dec);
                (HookPhase::Completed, dec, circuit_open)
            }
            Err(err) => {
                let msg = scrub_text_with_literals(&err, &state.redacted_literals);
                // Fail closed on security-gating `PreToolUse`; fail non-destructively on
                // post-hoc informational/stop hooks while recording `HookPhase::Failed`.
                let dec = if kind == HookEventKind::PreToolUse {
                    HookDecision::block(format!("hook error: {msg}"))
                } else {
                    HookDecision::allow_with_reason(format!("hook error: {msg}"))
                };
                (HookPhase::Failed, dec, false)
            }
        };

    let decision = raw_decision.scrubbed(&state.redacted_literals);
    let blocked = decision.is_blocked();
    let detail = summarize_hook_detail(&inv, &decision, &state.redacted_literals);
    let hook_ev = AgentEvent::HookFired {
        hook_name: kind.as_str().into(),
        phase,
        stop_hook_active,
        blocked,
        detail,
    };
    let _ = (state.on_hook_fired)(turn_id, hook_ev).await;

    HookWireResponse {
        ok: true,
        hook_event: Some(kind),
        decision: Some(decision),
        stop_circuit_open,
        single_gate_mcp,
        error: None,
    }
}

fn build_invocation(
    state: &HookServerState,
    event: HookEventKind,
    req_turn_id: Option<String>,
    payload: Value,
) -> HookInvocation {
    let str_field = |keys: &[&str]| -> Option<String> {
        keys.iter()
            .find_map(|k| payload.get(*k).and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(Into::into)
    };
    let turn_id = req_turn_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| str_field(&["turn_id"]));
    let tool_name = str_field(&["tool_name", "tool"]);
    let tool_input = payload
        .get("tool_input")
        .or_else(|| payload.get("input"))
        .cloned();
    let tool_output = payload
        .get("tool_output")
        .or_else(|| payload.get("tool_response"))
        .or_else(|| payload.get("output"))
        .cloned();
    let subagent_id = str_field(&["subagent_id", "agent_id"]);
    let message = str_field(&["message", "reason", "summary"]);
    let stop_hook_active = payload
        .get("stop_hook_active")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let single_gate_mcp = event == HookEventKind::PreToolUse
        && tool_name
            .as_deref()
            .is_some_and(|n| n.starts_with(MCP_IMPROMPTU_TOOL_PREFIX));
    let scrubbed_payload = scrub_json_with_literals(&payload, &state.redacted_literals);
    HookInvocation {
        session_id: state.session_id.clone(),
        agent_id: state.agent_id.clone(),
        runtime_id: state.runtime_id.clone(),
        origin: agent_origin(&state.runtime_id),
        event,
        turn_id,
        tool_name,
        tool_input: tool_input
            .as_ref()
            .map(|v| scrub_json_with_literals(v, &state.redacted_literals)),
        tool_output: tool_output
            .as_ref()
            .map(|v| scrub_json_with_literals(v, &state.redacted_literals)),
        subagent_id,
        message: message
            .as_deref()
            .map(|m| scrub_text_with_literals(m, &state.redacted_literals)),
        stop_hook_active,
        single_gate_mcp,
        payload: scrubbed_payload,
    }
}

fn apply_stop_circuit(
    state: &HookServerState,
    inv: &HookInvocation,
    decision: HookDecision,
) -> (HookDecision, bool) {
    if inv.event != HookEventKind::Stop {
        return (decision, false);
    }
    let mut g = lock_or_recover(&state.stop_state);
    if inv.turn_id.is_some() && g.turn_id != inv.turn_id {
        g.turn_id.clone_from(&inv.turn_id);
        g.blocked_continuations = 0;
        g.open = false;
    }
    if inv.stop_hook_active {
        g.open = true;
    }
    match decision {
        HookDecision::Block { reason } => {
            if g.open || g.blocked_continuations >= state.max_stop_continuations {
                g.open = true;
                (
                    HookDecision::allow_with_reason("stop_hook_circuit_open"),
                    true,
                )
            } else {
                g.blocked_continuations += 1;
                let now_open = g.blocked_continuations >= state.max_stop_continuations;
                if now_open {
                    g.open = true;
                }
                (HookDecision::Block { reason }, now_open)
            }
        }
        other => (other, g.open),
    }
}

fn summarize_hook_detail(
    inv: &HookInvocation,
    decision: &HookDecision,
    literals: &[String],
) -> Option<String> {
    let raw = if let Some(reason) = decision.reason() {
        Some(reason.to_string())
    } else if matches!(decision, HookDecision::Modify { .. }) {
        Some(match inv.tool_name.as_deref() {
            Some(t) => format!("modified input for {t}"),
            None => "modified input".into(),
        })
    } else if let Some(msg) = inv.message.as_deref() {
        Some(msg.to_string())
    } else if let Some(sub) = inv.subagent_id.as_deref() {
        Some(format!("subagent:{sub}"))
    } else {
        inv.tool_name.as_deref().map(|t| format!("tool:{t}"))
    };
    raw.map(|s| scrub_text_with_literals(&s, literals))
}

fn render_hooks_manifest(
    session_id: &str,
    script_path: &Path,
    subscribed: &[HookEventKind],
) -> Result<String, String> {
    let script = script_path.to_string_lossy().into_owned();
    let mut hooks = Map::new();
    for kind in subscribed {
        hooks.insert(
            kind.as_str().into(),
            json!({
                "command": "/bin/sh",
                "args": [script, kind.as_str()],
            }),
        );
    }
    serde_json::to_string_pretty(&json!({
        "version": 1,
        "session_id": session_id,
        "hooks": hooks,
    }))
    .map_err(|e| e.to_string())
}

/// Executes the client side of `<session_dir>/hook.sh` in pure Rust (invoked via
/// `impromptu-agents --hook-relay <hook_dir> [hook_event]`), reading the `0600` sibling
/// `hook.token` file (zero secrets in `argv` or environment), forwarding stdin JSON over
/// `<hook_dir>/hook.sock`, printing the structured hook decision JSON on stdout, and returning
/// process exit code `0` (`allow`/`modify`) or `2` (fail-closed on `block`/error).
pub async fn run_hook_relay_cli(hook_dir: &Path, hook_event: &str) -> i32 {
    match run_hook_relay_inner(hook_dir, hook_event).await {
        Ok(code) => code,
        Err(err) => {
            eprintln!("impromptu hook bridge error: {err}");
            2
        }
    }
}

async fn run_hook_relay_inner(hook_dir: &Path, hook_event: &str) -> Result<i32, String> {
    use std::io::Read as _;
    let token = fs::read_to_string(hook_dir.join(HOOK_TOKEN_FILE))
        .map_err(|e| format!("read {HOOK_TOKEN_FILE}: {e}"))?
        .trim()
        .to_string();
    let mut raw = String::new();
    std::io::stdin()
        .take((MAX_HOOK_FRAME_BYTES as u64) + 1)
        .read_to_string(&mut raw)
        .map_err(|e| format!("read stdin: {e}"))?;
    let payload = if raw.trim().is_empty() {
        json!({})
    } else {
        match serde_json::from_str::<Value>(&raw).map_err(|e| format!("invalid stdin JSON: {e}"))? {
            obj @ Value::Object(_) => obj,
            other => json!({ "value": other }),
        }
    };
    let hook_ev_trimmed = hook_event.trim();
    let turn_id = payload
        .get("turn_id")
        .and_then(Value::as_str)
        .map(str::to_string);
    let sock_path = hook_dir.join(HOOK_SOCKET_FILE);
    let resp = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        send_raw_hook_callback(
            &sock_path,
            &token,
            hook_ev_trimmed,
            turn_id.as_deref(),
            payload.clone(),
        ),
    )
    .await
    .map_err(|_| "hook socket timed out after 30s".to_string())??;

    if !resp.ok {
        let msg = resp.error.unwrap_or_else(|| "error".into());
        eprintln!("impromptu hook bridge rejected: {msg}");
        return Ok(2);
    }
    let decision = resp.decision.unwrap_or(HookDecision::allow());
    match decision {
        // Emit no stdout on `Allow` so callers (including Claude Code, whose hook JSON schema
        // accepts only `"block"` for top-level `decision`) proceed with normal permission flow.
        HookDecision::Allow { .. } => Ok(0),
        HookDecision::Modify {
            ref updated_input,
            ref reason,
        } => {
            let is_pre = resp.hook_event == Some(HookEventKind::PreToolUse)
                || HookEventKind::parse(hook_ev_trimmed).ok() == Some(HookEventKind::PreToolUse)
                || payload.get("hook_event_name").and_then(Value::as_str) == Some("PreToolUse");
            let out = if is_pre {
                let mut spec = Map::new();
                spec.insert("hookEventName".into(), Value::String("PreToolUse".into()));
                spec.insert("permissionDecision".into(), Value::String("allow".into()));
                spec.insert("updatedInput".into(), updated_input.clone());
                if let Some(r) = reason {
                    spec.insert("permissionDecisionReason".into(), Value::String(r.clone()));
                }
                json!({ "hookSpecificOutput": Value::Object(spec) })
            } else {
                let mut map = Map::new();
                map.insert("updated_input".into(), updated_input.clone());
                if let Some(r) = reason {
                    map.insert("reason".into(), Value::String(r.clone()));
                }
                Value::Object(map)
            };
            let line = serde_json::to_string(&out).map_err(|e| e.to_string())?;
            println!("{line}");
            Ok(0)
        }
        HookDecision::Block { ref reason } => {
            let out = json!({ "decision": "block", "reason": reason });
            let line = serde_json::to_string(&out).map_err(|e| e.to_string())?;
            println!("{line}");
            eprintln!("{reason}");
            Ok(2)
        }
    }
}

fn resolve_bundled_relay_bin() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("IMPROMPTU_AGENTS_BIN") {
        let p = PathBuf::from(explicit.trim());
        if p.is_file() {
            return fs::canonicalize(&p).ok().or(Some(p));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for dir in exe.ancestors().skip(1).take(3) {
            let candidate = dir.join("impromptu-agents");
            if candidate.is_file() {
                return fs::canonicalize(&candidate).ok().or(Some(candidate));
            }
        }
    }
    if let (Ok(runfiles), Ok(ws)) = (
        std::env::var("TEST_SRCDIR"),
        std::env::var("TEST_WORKSPACE"),
    ) {
        let manifest = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
        if !ws.is_empty() && !manifest.is_empty() {
            let candidate = PathBuf::from(runfiles)
                .join(ws)
                .join(manifest)
                .join("impromptu-agents");
            if candidate.is_file() {
                return fs::canonicalize(&candidate).ok().or(Some(candidate));
            }
        }
    }
    None
}

/// Quotes `raw` as a single POSIX shell literal token (safe for `/bin/sh -c`).
pub fn shell_single_quote(raw: &str) -> String {
    format!("'{}'", raw.replace('\'', "'\\''"))
}

/// Renders the self-contained POSIX `/bin/sh` AF_UNIX hook forwarder script written to
/// `<session_dir>/hook.sh` with mode `0600`. Prefers the native pure-Rust `impromptu-agents
/// --hook-relay` client (working in minimal containers without Python/curl/socat) and falls back
/// to `python3` when the binary is absent. Reads the session token from sibling `0600`
/// `hook.token` (zero secrets in `argv` or environment) and exits `0` on `allow`/`modify` or `2`
/// (fail-closed) on `block`/error.
fn render_hook_script() -> String {
    let default_relay = resolve_bundled_relay_bin()
        .map(|p| shell_single_quote(&p.to_string_lossy()))
        .unwrap_or_else(|| "''".into());
    let mut script = format!(
        "#!/bin/sh\nset -eu\nHOOK_DIR=$(CDPATH= cd -- \"$(dirname -- \"$0\")\" && pwd)\nHOOK_EVENT=\"${{1:-}}\"\nRELAY_BIN=\"${{IMPROMPTU_AGENTS_BIN:-}}\"\nif [ -z \"$RELAY_BIN\" ]; then\n  RELAY_BIN={default_relay}\nfi\nif [ -n \"$RELAY_BIN\" ] && [ -x \"$RELAY_BIN\" ]; then\n  exec \"$RELAY_BIN\" --hook-relay \"$HOOK_DIR\" \"$HOOK_EVENT\"\nfi\nif command -v impromptu-agents >/dev/null 2>&1; then\n  exec impromptu-agents --hook-relay \"$HOOK_DIR\" \"$HOOK_EVENT\"\nfi\n"
    );
    script.push_str(
        r#"exec python3 -c '
import json, os, socket, sys

hook_dir = sys.argv[1]
hook_event = sys.argv[2]
token_path = os.path.join(hook_dir, "hook.token")
sock_path = os.path.join(hook_dir, "hook.sock")

try:
    with open(token_path, "r", encoding="utf-8") as tf:
        token = tf.read().strip()
    raw = sys.stdin.read()
    payload = json.loads(raw) if raw.strip() else {}
    if not isinstance(payload, dict):
        payload = {"value": payload}
    req = {"token": token, "payload": payload}
    if hook_event:
        req["hook_event"] = hook_event
    if isinstance(payload.get("turn_id"), str):
        req["turn_id"] = payload["turn_id"]
    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    sock.settimeout(30.0)
    sock.connect(sock_path)
    sock.sendall((json.dumps(req, separators=(",", ":")) + "\n").encode("utf-8"))
    sock.shutdown(socket.SHUT_WR)
    chunks = []
    while True:
        data = sock.recv(65536)
        if not data:
            break
        chunks.append(data)
    sock.close()
    resp = json.loads(b"".join(chunks).decode("utf-8").strip())
except Exception as exc:
    sys.stderr.write(f"impromptu hook bridge error: {exc}\n")
    sys.exit(2)

if not resp.get("ok"):
    err_msg = resp.get("error", "error")
    sys.stderr.write(f"impromptu hook bridge rejected: {err_msg}\n")
    sys.exit(2)

dec = resp.get("decision")
if isinstance(dec, dict):
    action = dec.get("action", "allow")
    reason = dec.get("reason")
    has_updated = "updated_input" in dec
    updated_input = dec.get("updated_input")
else:
    action = dec if isinstance(dec, str) else "allow"
    reason = resp.get("reason")
    has_updated = "updated_input" in resp
    updated_input = resp.get("updated_input")

if action == "block":
    out = {"decision": "block"}
    if reason is not None:
        out["reason"] = reason
    sys.stdout.write(json.dumps(out, separators=(",", ":")) + "\n")
    sys.stdout.flush()
    if reason:
        sys.stderr.write(str(reason) + "\n")
    sys.exit(2)
if action == "modify" and has_updated:
    ev_name = resp.get("hook_event") or hook_event or payload.get("hook_event_name")
    if ev_name in ("PreToolUse", "pre_tool_use"):
        spec = {
            "hookEventName": "PreToolUse",
            "permissionDecision": "allow",
            "updatedInput": updated_input,
        }
        if reason is not None:
            spec["permissionDecisionReason"] = reason
        out = {"hookSpecificOutput": spec}
    else:
        out = {"updated_input": updated_input}
        if reason is not None:
            out["reason"] = reason
    sys.stdout.write(json.dumps(out, separators=(",", ":")) + "\n")
    sys.stdout.flush()
sys.exit(0)
' "$HOOK_DIR" "$HOOK_EVENT"
"#,
    );
    script
}
