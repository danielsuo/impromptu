//! OS process-group launching (`proc://` and `stdio://`) and exit watching for `Spawn`.

use super::launch::{validate_non_flag_path, ExitWatcherGate, LaunchedChild};
use super::lifecycle::ExitContext;
use super::routing::write_stdio_event;
use super::types::{ChildExitInfo, ChildSpec, SpawnConfig};
use super::{
    process_checkpoint_scope, ActiveRuntime, ManagedEntry, SpawnHandle, EVENT_AGENT_MESSAGE,
};
use crate::process::{
    append_backend_store_env_names, describe_exit, non_primary_scrubbed_store_env, opt_trimmed,
    read_log_tail, spawn_process_group_with_env_remove, validate_child_id, ProcessChild,
    ProcessSpec, DEFAULT_LOG_TAIL_BYTES, DEFAULT_LOG_TAIL_LINES, ENV_ORIGIN_STORE_ALIAS,
    ENV_ORIGIN_STORE_UID, ENV_PARENT_AGENT_ID, ENV_STORE_ADMIN_TOKEN, ENV_STORE_AUTH_TOKEN,
};
use crate::local_io::{state_dir, try_load_config, write_file_atomic_mode};
use impromptu_core::pkg::runtime::render_config_toml;
use impromptu_core::{lock_or_recover, Context, Event};
use impromptu_core::tool::{allows_tool_patterns, ContextToolExt};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const CHILD_OVERLAY_CONFIG_NAME: &str = "child.config.toml";
/// Safe upper bound on a single `proc://` `-p <prompt>` argv string (`120 KiB`), leaving
/// headroom below the Linux `MAX_ARG_STRLEN` (`128 KiB`, `131,072` bytes incl. NUL) limit so
/// oversized prompts fail closed before writing overlays or hitting `execve` `E2BIG`.
pub(crate) const MAX_ARGV_PROMPT_BYTES: usize = 120 * 1024;
const ENV_STORE_TARGET: &str = "IMP_STORE_TARGET";
// Used strictly to narrow/strip `[store]` in `child.config.toml` overlays and derive
// `IMP_<BACKEND>_*` env-removal names while keeping `Spawn` store-free.
const OVERLAY_STORE_KEY: &str = "store";
const TRUSTED_STORES_KEY: &str = "stores";
const TRUSTED_TURN_STORE_KEY: &str = "turn_store";
const DEFAULT_STORE_ALIAS_NAME: &str = "default";
// Reserved case-insensitively by `process::validate_child_id`, so no primary child can collide.
const STORE_STATE_NAMESPACE: &str = "store";
const UNPINNED_STORE_UID_SEG: &str = "unpinned";
const MAX_STORE_UID_SEG_BYTES: usize = 128;
const CREDENTIALED_STORES_ERR: &str =
    "refusing to pass --stores URI with embedded password in child argv (configure via environment instead)";

pub(super) struct ProcessOverrides<'a> {
    pub(super) scheme: &'a str,
    pub(super) endpoint: String,
    pub(super) stdio_cmd: Option<(PathBuf, Vec<String>)>,
    pub(super) hook_env: BTreeMap<String, String>,
    pub(super) hook_cwd: Option<PathBuf>,
    pub(super) ext_env: BTreeMap<String, String>,
    pub(super) ext_args: Vec<String>,
    pub(super) host_configured: bool,
    pub(super) trusted_plugins: Vec<String>,
    pub(super) caller_ctx: Option<&'a Context>,
}

#[derive(Debug, Clone)]
struct ChildStoreOrigin {
    alias: Option<String>,
    is_primary: bool,
    has_turn_scope: bool,
    target: Option<String>,
    mode: Option<String>,
    profile: Option<String>,
    store_uid: Option<String>,
    parent_principal: Option<String>,
    primary_targets: Vec<String>,
    ext_matches_origin: bool,
}

#[derive(Debug, Default)]
struct StrippedStoreArgs {
    store: Option<String>,
    stores: BTreeMap<String, String>,
    rest: Vec<String>,
}

struct ProcessWatcherArgs {
    principal: String,
    scheme: String,
    endpoint: String,
    pid: u32,
    started_at: std::time::Instant,
    child_arc: Arc<Mutex<Option<ProcessChild>>>,
    stdin_arc: Arc<Mutex<Option<std::process::ChildStdin>>>,
    stop_flag: Arc<AtomicBool>,
    delete_flag: Arc<AtomicBool>,
    suppress_exit_hook: Arc<AtomicBool>,
    log_path: Option<PathBuf>,
    child_state_dir: Option<PathBuf>,
    is_primary_origin: bool,
    pinned_token: Option<u64>,
    spec: ChildSpec,
    shutdown: tokio_util::sync::CancellationToken,
    exit_gate_rx: tokio::sync::oneshot::Receiver<ExitWatcherGate>,
}

impl SpawnHandle {
    pub(super) async fn launch_process(
        &self,
        cfg: &SpawnConfig,
        spec: &ChildSpec,
        child_depth: u32,
        ov: ProcessOverrides<'_>,
    ) -> Result<LaunchedChild, String> {
        let ProcessOverrides {
            scheme,
            endpoint,
            stdio_cmd,
            hook_env,
            hook_cwd,
            ext_env,
            ext_args,
            host_configured,
            trusted_plugins,
            caller_ctx,
        } = ov;
        let effective_cwd = spec.cwd.clone().or(hook_cwd).unwrap_or_else(|| cfg.cwd.clone());
        validate_non_flag_path("child cwd", &effective_cwd)?;
        if !effective_cwd.exists() {
            return Err(format!("child cwd '{}' does not exist", effective_cwd.display()));
        }

        let inherited = strip_store_args(&cfg.default_process_args)?;
        let base_ctx = self.shared.base_ctx.read().unwrap_or_else(|e| e.into_inner()).clone();
        let origin = resolve_child_store_origin(
            caller_ctx,
            base_ctx.as_ref(),
            &ext_env,
            &inherited,
        )?;
        let env_remove = if origin.is_primary {
            Vec::new()
        } else {
            let mut pri_targets = origin.primary_targets.clone();
            let mut cfg_backend = None;
            if let Some(p) = cfg.config_path.as_deref().filter(|p| p.is_file()) {
                let mut cfg_val = try_load_config(p)?;
                if let Some(store_tbl) = cfg_val
                    .as_object_mut()
                    .and_then(|m| m.remove(OVERLAY_STORE_KEY))
                    .and_then(|v| v.as_object().cloned())
                {
                    cfg_backend = non_empty_str(store_tbl.get("backend"));
                    if let Some(sp) = non_empty_str(store_tbl.get("path")) {
                        pri_targets.push(sp);
                    }
                }
            }
            if let Some(def_tgt) = cfg.default_env.get(ENV_STORE_TARGET) {
                pri_targets.push(def_tgt.clone());
            }
            collect_non_primary_scrub_env(&pri_targets, cfg_backend.as_deref())
        };
        let ext_store_target = origin
            .ext_matches_origin
            .then(|| ext_env.get(ENV_STORE_TARGET))
            .flatten()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
        let parent_id = if origin.is_primary {
            cfg.self_principal.clone()
        } else {
            origin
                .ext_matches_origin
                .then(|| ext_env.get(ENV_PARENT_AGENT_ID))
                .flatten()
                .and_then(|v| bare_agent_principal(v))
                .or_else(|| origin.parent_principal.clone())
                .unwrap_or_else(|| cfg.self_principal.clone())
        };
        let mut env =
            build_child_process_env(cfg, spec, hook_env, ext_env, &origin, &env_remove);
        let child_state_dir = cfg
            .state_dir
            .as_deref()
            .map(|dir| resolve_child_state_dir(dir, &origin, &spec.principal))
            .transpose()?;
        if let Some(ref csd) = child_state_dir {
            let _ = std::fs::create_dir_all(csd);
            env.entry("XDG_STATE_HOME".into())
                .or_insert_with(|| csd.to_string_lossy().into_owned());
        }
        let pipe_stdin = stdio_cmd.is_some();
        let (program, args, extracted_store_target) = match stdio_cmd {
            Some((prog, mut a)) => {
                if let Some(ref extra_cmd) = spec.cmd {
                    a.extend(extra_cmd.iter().cloned());
                }
                (prog, a, None)
            }
            None => build_process_command(ProcessCommandInput {
                cfg,
                spec,
                inherited: &inherited,
                origin: &origin,
                ext_store_target: ext_store_target.as_deref(),
                ext_args: &ext_args,
                child_state_dir: child_state_dir.as_deref(),
                host_configured,
                trusted_plugins: &trusted_plugins,
            })?,
        };
        if let Some(target) = extracted_store_target {
            env.entry(ENV_STORE_TARGET.into()).or_insert(target);
        }
        let log_path = child_state_dir.as_ref().map(|csd| csd.join("agent.stderr.log"));

        let pspec = ProcessSpec {
            program,
            args,
            cwd: effective_cwd,
            env,
            parent_id: parent_id.clone(),
            child_depth,
            log_path: log_path.clone(),
            pipe_stdin,
            survive_parent_shutdown: spec.detach_on_shutdown && !pipe_stdin,
        };
        let mut child = spawn_process_group_with_env_remove(&pspec, &env_remove)?;
        let mut child_stdin = child.take_stdin();
        if pipe_stdin {
            if let (Some(ref mut sin), Some(ref prompt)) = (&mut child_stdin, &spec.prompt) {
                let init_ev = Event::new(
                    EVENT_AGENT_MESSAGE,
                    json!({
                        "from": parent_id,
                        "to": spec.principal,
                        "text": prompt,
                        "turn": true,
                    }),
                );
                let _ = write_stdio_event(sin, &init_ev);
            }
        }
        let pid = child.pid;
        let started_at = child.started_at;
        let child_arc = Arc::new(Mutex::new(Some(child)));
        let stdin_arc = Arc::new(Mutex::new(child_stdin));
        let inbox = Arc::new(Mutex::new(Vec::new()));
        let stop_flag = Arc::new(AtomicBool::new(false));
        let delete_flag = Arc::new(AtomicBool::new(false));
        let suppress_exit_hook = Arc::new(AtomicBool::new(false));
        let scheme_owned = scheme.to_string();
        let is_primary_origin = origin.is_primary;
        let pinned_token = cfg.extension.as_ref().and_then(|e| e.pinned_child_token(&spec.principal));

        lock_or_recover(&self.shared.active).insert(
            spec.principal.clone(),
            ManagedEntry {
                spec: spec.clone(),
                depth: child_depth,
                runtime: ActiveRuntime::Process {
                    scheme: scheme_owned.clone(),
                    endpoint: endpoint.clone(),
                    child: Arc::clone(&child_arc),
                    stdin: Arc::clone(&stdin_arc),
                    pid,
                    started_at,
                    inbox,
                    stop_flag: Arc::clone(&stop_flag),
                    delete_flag: Arc::clone(&delete_flag),
                    suppress_exit_hook: Arc::clone(&suppress_exit_hook),
                    child_state_dir: child_state_dir.clone(),
                    is_primary_origin,
                    pinned_token,
                },
            },
        );

        let (exit_gate_tx, exit_gate_rx) = tokio::sync::oneshot::channel();
        self.spawn_process_exit_watcher(ProcessWatcherArgs {
            principal: spec.principal.clone(),
            scheme: scheme_owned,
            endpoint: endpoint.clone(),
            pid,
            started_at,
            child_arc,
            stdin_arc,
            stop_flag,
            delete_flag,
            suppress_exit_hook,
            log_path,
            child_state_dir: child_state_dir.clone(),
            is_primary_origin,
            pinned_token,
            spec: spec.clone(),
            shutdown: cfg.shutdown.clone(),
            exit_gate_rx,
        });

        Ok(LaunchedChild {
            pid: Some(pid),
            endpoint,
            is_primary_origin,
            child_state_dir,
            exit_gate_tx: Some(exit_gate_tx),
        })
    }

    fn spawn_process_exit_watcher(&self, w: ProcessWatcherArgs) {
        let handle = self.clone();
        tokio::spawn(async move {
            let gate = tokio::select! {
                _ = w.shutdown.cancelled() => return,
                res = w.exit_gate_rx => res,
            };
            if matches!(gate, Ok(ExitWatcherGate::Abort)) {
                return;
            }
            let status = loop {
                if w.shutdown.is_cancelled() {
                    return;
                }
                let polled = {
                    let mut g = lock_or_recover(&w.child_arc);
                    match g.as_mut() {
                        Some(c) => match c.try_wait() {
                            Ok(Some(st)) => {
                                g.take();
                                Some(Some(st))
                            }
                            Ok(None) => None,
                            Err(_) => {
                                g.take();
                                Some(None)
                            }
                        },
                        None => return,
                    }
                };
                if let Some(st) = polled {
                    break st;
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            };
            lock_or_recover(&w.stdin_arc).take();
            let pre_remove_token = w.pinned_token.or_else(|| {
                handle
                    .config()
                    .extension
                    .as_ref()
                    .and_then(|e| e.pinned_child_token(&w.principal))
            });
            let removed_same = {
                let mut g = lock_or_recover(&handle.shared.active);
                let same = matches!(
                    g.get(&w.principal).map(|e| &e.runtime),
                    Some(ActiveRuntime::Process { pid: cur_pid, .. }) if *cur_pid == w.pid
                );
                if same {
                    g.remove(&w.principal);
                }
                same
            };
            let exit_token = if removed_same { pre_remove_token } else { w.pinned_token };
            let (exit_code, summary, clean) = describe_exit(status);
            if w.suppress_exit_hook.load(Ordering::Acquire) {
                return;
            }
            let log_tail = w
                .log_path
                .as_deref()
                .and_then(|lp| read_log_tail(lp, DEFAULT_LOG_TAIL_BYTES, DEFAULT_LOG_TAIL_LINES));
            let checkpoint_scope = process_checkpoint_scope(
                w.child_state_dir.as_deref(),
                w.is_primary_origin,
                exit_token.is_some(),
            );
            handle
                .finalize_exit_with_ctx(
                    ChildExitInfo {
                        principal: w.principal,
                        scheme: w.scheme,
                        endpoint: w.endpoint,
                        pid: Some(w.pid),
                        exit_code,
                        summary,
                        clean,
                        stopped_by_parent: w.stop_flag.load(Ordering::Acquire),
                        stop_reason: None,
                        delete_actor: w.delete_flag.load(Ordering::Acquire),
                        uptime_ms: w.started_at.elapsed().as_millis() as i64,
                        log_tail,
                        spec: w.spec,
                    },
                    ExitContext { checkpoint_scope, pinned_token: exit_token },
                )
                .await;
        });
    }
}

fn build_child_process_env(
    cfg: &SpawnConfig,
    spec: &ChildSpec,
    hook_env: BTreeMap<String, String>,
    ext_env: BTreeMap<String, String>,
    origin: &ChildStoreOrigin,
    scrub_store_env: &[String],
) -> BTreeMap<String, String> {
    let mut env = cfg.default_env.clone();
    env.remove(ENV_STORE_AUTH_TOKEN);
    for (k, v) in &spec.env {
        env.insert(k.clone(), v.clone());
    }
    env.remove(ENV_STORE_AUTH_TOKEN);
    for (k, v) in hook_env {
        env.insert(k, v);
    }
    // Host-only markers may only be injected by `BeforeSpawnPatch` (`ext_env`) or `proc_launch`.
    env.remove(crate::process::ENV_FORK_PREFIX_PATH);
    env.remove(ENV_ORIGIN_STORE_ALIAS);
    env.remove(ENV_ORIGIN_STORE_UID);
    if !origin.is_primary {
        env.remove(ENV_STORE_AUTH_TOKEN);
        for key in scrub_store_env {
            env.remove(key);
        }
    }
    for (k, v) in ext_env {
        if !origin.is_primary
            && !origin.ext_matches_origin
            && (k == ENV_STORE_AUTH_TOKEN
                || k == ENV_ORIGIN_STORE_ALIAS
                || k == ENV_ORIGIN_STORE_UID
                || k == ENV_PARENT_AGENT_ID
                || scrub_store_env.iter().any(|s| s == &k))
        {
            continue;
        }
        env.insert(k, v);
    }
    if !origin.is_primary {
        if let Some(ref alias) = origin.alias {
            env.insert(ENV_ORIGIN_STORE_ALIAS.into(), alias.clone());
        }
        if let Some(ref uid) = origin.store_uid {
            if !uid.is_empty() {
                env.entry(ENV_ORIGIN_STORE_UID.into()).or_insert_with(|| uid.clone());
            }
        }
    }
    // Keep non-fork subprocesses in their own per-tape `IMP_SESSION_ID` / `SWARM_AGENT` affinity
    // bucket (sharing `IMP_SESSION_ID` across attempt retries when supplied by `role_pool`, or
    // falling back to `spec.principal`); prefix forks set their own isolated `fork_principal`
    // explicitly via `ext_env` (alongside `IMP_FORK_OF`).
    if !env.contains_key(crate::process::ENV_FORK_OF) && !spec.principal.trim().is_empty() {
        let session_affinity = env
            .get("IMP_SESSION_ID")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| spec.principal.clone());
        env.entry("IMP_SESSION_ID".into()).or_insert_with(|| session_affinity.clone());
        env.entry(crate::process::ENV_SWARM_AGENT.into()).or_insert(session_affinity);
    }
    env.remove(ENV_STORE_ADMIN_TOKEN);
    env
}

fn clean_non_empty(items: Option<&[String]>) -> Vec<String> {
    items
        .into_iter()
        .flatten()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn percent_decode_ascii(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let nib = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    };
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (nib(bytes[i + 1]), nib(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn store_arg_has_embedded_password(raw: &str, depth: u8) -> bool {
    let trimmed = raw.trim();
    if let Some(idx) = trimmed.find("://") {
        let scheme = &trimmed[..idx];
        let valid_scheme = !scheme.is_empty()
            && scheme.as_bytes()[0].is_ascii_alphabetic()
            && scheme.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.' | b'_'));
        if !valid_scheme
            || scheme.eq_ignore_ascii_case("file")
            || scheme.eq_ignore_ascii_case("memory")
            || scheme.eq_ignore_ascii_case("sqlite")
        {
            return false;
        }
        let rest = &trimmed[idx + 3..];
        let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let authority = &rest[..auth_end];
        if let Some(at) = authority.rfind('@') {
            if authority[..at].contains(':') {
                return true;
            }
        }
        if let Some(q_start) = rest.find('?') {
            let after_q = &rest[q_start + 1..];
            let query = &after_q[..after_q.find('#').unwrap_or(after_q.len())];
            for pair in query.split('&') {
                if let Some((k, v)) = pair.split_once('=') {
                    if k.eq_ignore_ascii_case("password") && !v.is_empty() {
                        return true;
                    }
                    if depth == 0
                        && k.eq_ignore_ascii_case("direct_url")
                        && store_arg_has_embedded_password(&percent_decode_ascii(v), 1)
                    {
                        return true;
                    }
                }
            }
        }
        return false;
    }
    trimmed.split_whitespace().any(|tok| {
        tok.split_once('=').is_some_and(|(k, v)| {
            k.eq_ignore_ascii_case("password")
                && !v.trim_matches(|c| c == '\'' || c == '"').is_empty()
        })
    })
}

fn is_valid_store_alias(alias: &str) -> bool {
    !alias.is_empty()
        && alias.len() <= 64
        && alias.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn store_uid_segment(raw: Option<&str>) -> Result<String, String> {
    let Some(uid) = opt_trimmed(raw) else {
        return Ok(UNPINNED_STORE_UID_SEG.to_string());
    };
    if uid.len() > MAX_STORE_UID_SEG_BYTES
        || uid == "."
        || uid == ".."
        || !uid.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err("permission denied: non-primary origin store has invalid store_uid".into());
    }
    Ok(format!("u-{uid}"))
}

fn resolve_child_state_dir(
    root: &Path,
    origin: &ChildStoreOrigin,
    principal: &str,
) -> Result<PathBuf, String> {
    let safe_principal = validate_child_id(principal)?;
    if origin.is_primary {
        return Ok(root.join(safe_principal));
    }
    let alias = origin.alias.as_deref().filter(|a| is_valid_store_alias(a)).ok_or_else(|| {
        "permission denied: non-primary origin store has missing or invalid alias".to_string()
    })?;
    let uid_seg = store_uid_segment(origin.store_uid.as_deref())?;
    Ok(root.join(STORE_STATE_NAMESPACE).join(alias).join(uid_seg).join(safe_principal))
}

fn resolve_child_overlay_dir(
    child_state_dir: Option<&Path>,
    origin: &ChildStoreOrigin,
    principal: &str,
    fallback_state_root: impl FnOnce() -> PathBuf,
) -> Result<PathBuf, String> {
    match child_state_dir {
        Some(dir) => Ok(dir.to_path_buf()),
        None => resolve_child_state_dir(&fallback_state_root().join("agents"), origin, principal),
    }
}

fn non_empty_str(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

fn opt_trimmed_str_field(v: Option<&Value>, label: &str) -> Result<Option<String>, String> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(opt_trimmed(Some(s))),
        Some(_) => Err(format!("permission denied: malformed {label}")),
    }
}

fn primary_entry_from_map(stores: &Map<String, Value>) -> Option<(&str, &Value)> {
    stores
        .iter()
        .find(|(_, v)| v.get("primary").and_then(Value::as_bool) == Some(true))
        .or_else(|| stores.iter().next())
        .map(|(k, v)| (k.as_str(), v))
}

fn normalize_backend_scheme(raw: &str) -> Option<String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    let short = trimmed
        .strip_suffix("_store")
        .or_else(|| trimmed.strip_suffix("-store"))
        .unwrap_or(&trimmed);
    let canon = if short == "postgresql" { "postgres" } else { short };
    if canon.is_empty()
        || !canon.as_bytes()[0].is_ascii_alphabetic()
        || !canon.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+'))
        || matches!(canon, "file" | "memory" | "sqlite")
    {
        return None;
    }
    Some(canon.to_string())
}

fn extract_uri_scheme(target: &str) -> Option<String> {
    let (scheme, _) = target.trim().split_once("://")?;
    normalize_backend_scheme(scheme)
}

fn collect_non_primary_scrub_env(
    primary_targets: &[String],
    cfg_backend: Option<&str>,
) -> Vec<String> {
    let mut set = non_primary_scrubbed_store_env();
    set.insert(ENV_ORIGIN_STORE_ALIAS.into());
    set.insert(ENV_ORIGIN_STORE_UID.into());
    for tgt in primary_targets {
        if let Some(scheme) = extract_uri_scheme(tgt) {
            append_backend_store_env_names(&scheme, &mut set);
        }
    }
    if let Some(be) = cfg_backend.and_then(normalize_backend_scheme) {
        append_backend_store_env_names(&be, &mut set);
    }
    if let Some(scheme) = std::env::var(ENV_STORE_TARGET).ok().and_then(|v| extract_uri_scheme(&v)) {
        append_backend_store_env_names(&scheme, &mut set);
    }
    set.into_iter().collect()
}

fn bare_agent_principal(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let bare = trimmed.strip_prefix("agent:").unwrap_or(trimmed).trim();
    (!bare.is_empty()).then(|| bare.to_string())
}

pub(super) fn is_primary_child_origin(
    cfg: &SpawnConfig,
    caller_ctx: Option<&Context>,
    base_ctx: Option<&Context>,
    ext_env: &BTreeMap<String, String>,
) -> bool {
    let Ok(inherited) = strip_store_args(&cfg.default_process_args) else {
        return false;
    };
    resolve_child_store_origin(caller_ctx, base_ctx, ext_env, &inherited)
        .is_ok_and(|o| o.is_primary)
}

fn resolve_child_store_origin(
    caller_ctx: Option<&Context>,
    base_ctx: Option<&Context>,
    ext_env: &BTreeMap<String, String>,
    inherited: &StrippedStoreArgs,
) -> Result<ChildStoreOrigin, String> {
    let caller_trusted = caller_ctx.map(ContextToolExt::trusted);
    let base_trusted = base_ctx.map(ContextToolExt::trusted);
    fn parse_stores(
        t: Option<&BTreeMap<String, Value>>,
    ) -> Result<Option<&Map<String, Value>>, String> {
        match t.and_then(|m| m.get(TRUSTED_STORES_KEY)) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Object(m)) => Ok((!m.is_empty()).then_some(m)),
            Some(_) => Err("permission denied: malformed trusted stores map".into()),
        }
    }
    let caller_stores = parse_stores(caller_trusted.as_deref())?;
    let base_stores = parse_stores(base_trusted.as_deref())?;
    let caller_pri = caller_stores.and_then(primary_entry_from_map);
    let base_pri = base_stores.and_then(primary_entry_from_map);

    let mut primary_targets = Vec::new();
    if let Some(ref s) = inherited.store {
        primary_targets.push(s.clone());
    }
    for pri in [caller_pri, base_pri].into_iter().flatten() {
        if let Some(p) = non_empty_str(pri.1.get("path")) {
            primary_targets.push(p);
        }
    }

    // Never read `turn_store` from `base_ctx`: background spawns (`caller_ctx = None`) stay on
    // the primary Store unless the host-only `SpawnExtension` pins `IMP_ORIGIN_STORE_ALIAS`.
    let (turn_alias, turn_profile, turn_uid, has_turn_scope) = match caller_trusted
        .as_deref()
        .and_then(|t| t.get(TRUSTED_TURN_STORE_KEY))
        .filter(|v| !v.is_null())
    {
        None => (None, None, None, false),
        Some(raw) => {
            let obj = raw
                .as_object()
                .ok_or_else(|| "permission denied: malformed trusted turn_store scope".to_string())?;
            let alias = obj
                .get("origin_alias")
                .and_then(Value::as_str)
                .filter(|s| is_valid_store_alias(s))
                .ok_or_else(|| {
                    "permission denied: trusted turn_store scope has missing or invalid origin_alias"
                        .to_string()
                })?;
            (
                Some(alias.to_string()),
                non_empty_str(obj.get("origin_profile")),
                opt_trimmed_str_field(obj.get("origin_uid"), "trusted turn_store origin_uid")?,
                true,
            )
        }
    };

    let ext_alias = ext_env
        .get(ENV_ORIGIN_STORE_ALIAS)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(ref ea) = ext_alias {
        if !is_valid_store_alias(ea) {
            return Err("permission denied: invalid IMP_ORIGIN_STORE_ALIAS from extension".into());
        }
    }

    let stores = caller_stores.or(base_stores);
    let pri = caller_pri.or(base_pri);
    let chosen_alias = turn_alias
        .or_else(|| ext_alias.clone())
        .or_else(|| pri.map(|(a, _)| a.to_string()));

    let Some(alias) = chosen_alias else {
        return Ok(ChildStoreOrigin {
            alias: None,
            is_primary: true,
            has_turn_scope,
            target: None,
            mode: None,
            profile: None,
            store_uid: None,
            parent_principal: None,
            primary_targets,
            ext_matches_origin: true,
        });
    };

    let (mut is_primary, target, mode, mut profile, store_uid, parent_principal) =
        if let Some(map) = stores {
            let entry = map
                .get(&alias)
                .ok_or_else(|| format!("permission denied: unknown origin store '{alias}'"))?;
            if !entry.is_object() {
                return Err(format!("permission denied: malformed trusted store entry '{alias}'"));
            }
            let entry_pri = entry
                .get("primary")
                .and_then(Value::as_bool)
                .unwrap_or_else(|| pri.is_some_and(|(pa, _)| pa == alias));
            let mode = match entry.get("mode") {
                None | Some(Value::Null) => Some("rw".to_string()),
                Some(Value::String(m)) if m.eq_ignore_ascii_case("rw") => Some("rw".to_string()),
                Some(Value::String(m)) if m.eq_ignore_ascii_case("ro") => Some("ro".to_string()),
                Some(_) => {
                    return Err(format!(
                        "permission denied: origin store '{alias}' has invalid trusted mode"
                    ));
                }
            };
            let prof = non_empty_str(entry.get("profile"));
            let uid =
                opt_trimmed_str_field(entry.get("store_uid"), "trusted store_uid")?.or(turn_uid);
            let parent_p = non_empty_str(entry.get("principal")).and_then(|p| bare_agent_principal(&p));
            (entry_pri, non_empty_str(entry.get("path")), mode, prof, uid, parent_p)
        } else if inherited.stores.contains_key(&alias) {
            (
                alias == DEFAULT_STORE_ALIAS_NAME && inherited.store.is_none(),
                inherited.stores.get(&alias).cloned(),
                None,
                None,
                turn_uid,
                None,
            )
        } else if alias == DEFAULT_STORE_ALIAS_NAME {
            (true, None, None, None, turn_uid, None)
        } else {
            (false, None, None, None, turn_uid, None)
        };

    // A forked inproc child bound to a non-primary Store sees only that Store as `primary: true`
    // in its own `trusted["stores"]`; anchor against the parent's `base_ctx` primary alias too.
    if let Some((bp, _)) = base_pri {
        if bp != alias {
            is_primary = false;
        }
    }
    if !is_primary || turn_profile.as_deref().is_some_and(|p| p != "personal") {
        profile = Some("shared".to_string());
    }
    let ext_matches_origin = is_primary || ext_alias.as_deref() == Some(alias.as_str());
    let ext_uid = (!is_primary && ext_matches_origin)
        .then(|| opt_trimmed(ext_env.get(ENV_ORIGIN_STORE_UID).map(String::as_str)))
        .flatten();
    let store_uid = if caller_ctx.is_none() {
        ext_uid.or(store_uid)
    } else {
        store_uid.or(ext_uid)
    };
    if !is_primary {
        if !is_valid_store_alias(&alias) {
            return Err(
                "permission denied: non-primary origin store has missing or invalid alias".into(),
            );
        }
        store_uid_segment(store_uid.as_deref())?;
    }
    Ok(ChildStoreOrigin {
        alias: Some(alias),
        is_primary,
        has_turn_scope,
        target,
        mode,
        profile,
        store_uid,
        parent_principal,
        primary_targets,
        ext_matches_origin,
    })
}

fn strip_store_args(args: &[String]) -> Result<StrippedStoreArgs, String> {
    let mut out = StrippedStoreArgs {
        rest: Vec::with_capacity(args.len()),
        ..StrippedStoreArgs::default()
    };
    let mut record_stores = |val: &str| -> Result<(), String> {
        let rhs = val.split_once('=').map_or(val, |(_, r)| r);
        if store_arg_has_embedded_password(rhs, 0) {
            return Err(CREDENTIALED_STORES_ERR.into());
        }
        if let Some((lhs, path_raw)) = val.split_once('=') {
            let alias = lhs.split_once(':').map_or(lhs, |(a, _)| a).trim();
            let path = path_raw.trim();
            if is_valid_store_alias(alias) && !path.is_empty() {
                out.stores.insert(alias.to_string(), path.to_string());
            }
        }
        Ok(())
    };
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--state" || arg == "--store" {
            let val = iter
                .next()
                .ok_or_else(|| format!("missing value after '{arg}' in child args"))?;
            out.store = Some(val.clone());
        } else if let Some(val) =
            arg.strip_prefix("--state=").or_else(|| arg.strip_prefix("--store="))
        {
            out.store = Some(val.to_string());
        } else if arg == "--states" || arg == "--stores" {
            let val = iter
                .next()
                .ok_or_else(|| format!("missing value after '{arg}' in child args"))?;
            record_stores(val)?;
        } else if let Some(val) =
            arg.strip_prefix("--states=").or_else(|| arg.strip_prefix("--stores="))
        {
            record_stores(val)?;
        } else {
            out.rest.push(arg.clone());
        }
    }
    Ok(out)
}

/// Removes credentialed `--store <URI>` values from child `argv` (returning the extracted target
/// so callers pass it strictly via `IMP_STORE_TARGET` in env) and rejects credentialed `--stores`
/// entries fail-closed without echoing secrets. Keeps `Spawn` free of `impromptu_store`.
fn strip_credentialed_store_args(
    args: Vec<String>,
) -> Result<(Vec<String>, Option<String>), String> {
    let mut out = Vec::with_capacity(args.len());
    let mut extracted = None;
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        if arg == "--state" || arg == "--store" {
            if let Some(val) = iter.next() {
                if store_arg_has_embedded_password(&val, 0) {
                    extracted = Some(val);
                } else {
                    out.push(arg);
                    out.push(val);
                }
            } else {
                out.push(arg);
            }
        } else if let Some(val) =
            arg.strip_prefix("--state=").or_else(|| arg.strip_prefix("--store="))
        {
            if store_arg_has_embedded_password(val, 0) {
                extracted = Some(val.to_string());
            } else {
                out.push(arg);
            }
        } else if arg == "--states" || arg == "--stores" {
            if let Some(val) = iter.next() {
                let rhs = val.split_once('=').map_or(val.as_str(), |(_, r)| r);
                if store_arg_has_embedded_password(rhs, 0) {
                    return Err(CREDENTIALED_STORES_ERR.into());
                }
                out.push(arg);
                out.push(val);
            } else {
                out.push(arg);
            }
        } else if let Some(val) =
            arg.strip_prefix("--states=").or_else(|| arg.strip_prefix("--stores="))
        {
            let rhs = val.split_once('=').map_or(val, |(_, r)| r);
            if store_arg_has_embedded_password(rhs, 0) {
                return Err(CREDENTIALED_STORES_ERR.into());
            }
            out.push(arg);
        } else {
            out.push(arg);
        }
    }
    Ok((out, extracted))
}

fn strip_config_args(args: &[String]) -> Result<(Option<PathBuf>, Vec<String>), String> {
    let mut found = None;
    let mut rest = Vec::with_capacity(args.len());
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--config" {
            let val =
                iter.next().map(|s| s.trim()).filter(|s| !s.is_empty()).ok_or_else(|| {
                    "missing path value after '--config' in child args".to_string()
                })?;
            found = Some(PathBuf::from(val));
        } else if let Some(raw) = arg.strip_prefix("--config=") {
            let val = raw.trim();
            if val.is_empty() {
                return Err("empty path value in '--config=' in child args".into());
            }
            found = Some(PathBuf::from(val));
        } else {
            rest.push(arg.clone());
        }
    }
    Ok((found, rest))
}

fn ensure_object<'a>(
    parent: &'a mut Map<String, Value>,
    key: &str,
    label: &str,
) -> Result<&'a mut Map<String, Value>, String> {
    let slot = parent.entry(key.to_string()).or_insert_with(|| Value::Object(Map::new()));
    if slot.is_null() {
        *slot = Value::Object(Map::new());
    }
    slot.as_object_mut().ok_or_else(|| format!("invalid [{label}] in base config: expected table"))
}

fn anchor_relative_path(raw: &str, base_dir: &Path) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('~') || trimmed.starts_with('$') {
        return raw.to_string();
    }
    let p = Path::new(trimmed);
    if p.is_relative() && !p.exists() {
        let joined = base_dir.join(p);
        if joined.exists() {
            return joined.to_string_lossy().into_owned();
        }
    }
    raw.to_string()
}

fn anchor_string_array(val: &mut Value, base_dir: &Path) {
    if let Some(arr) = val.as_array_mut() {
        for item in arr {
            if let Some(s) = item.as_str() {
                let anchored = anchor_relative_path(s, base_dir);
                if anchored != s {
                    *item = Value::String(anchored);
                }
            }
        }
    }
}

fn anchor_base_config_paths(root: &mut Map<String, Value>, base_dir: &Path) {
    if let Some(sp) = root.get_mut("system_prompt_path") {
        if let Some(s) = sp.as_str() {
            *sp = Value::String(anchor_relative_path(s, base_dir));
        }
    }
    if let Some(paths) = root.get_mut("skills").and_then(|v| v.get_mut("paths")) {
        anchor_string_array(paths, base_dir);
    }
    if let Some(agents) = root.get_mut("agents").and_then(Value::as_object_mut) {
        for entry in agents.values_mut() {
            let Some(at) = entry.as_object_mut() else {
                continue;
            };
            if let Some(b) = at.get_mut("bundle") {
                if let Some(s) = b.as_str() {
                    *b = Value::String(anchor_relative_path(s, base_dir));
                }
            }
            if let Some(layers) = at.get_mut("layers") {
                anchor_string_array(layers, base_dir);
            }
            if let Some(cfg) = at.get_mut("config").and_then(Value::as_object_mut) {
                if let Some(sp) = cfg.get_mut("system_prompt_path") {
                    if let Some(s) = sp.as_str() {
                        *sp = Value::String(anchor_relative_path(s, base_dir));
                    }
                }
                if let Some(sk) = cfg.get_mut("skills") {
                    if sk.is_array() {
                        anchor_string_array(sk, base_dir);
                    } else if let Some(paths) = sk.get_mut("paths") {
                        anchor_string_array(paths, base_dir);
                    }
                }
            }
        }
    }
    if let Some(roles) = root.get_mut("roles").and_then(Value::as_object_mut) {
        for entry in roles.values_mut() {
            let Some(rt) = entry.as_object_mut() else {
                continue;
            };
            if let Some(sp) = rt.get_mut("system_prompt_path") {
                if let Some(s) = sp.as_str() {
                    *sp = Value::String(anchor_relative_path(s, base_dir));
                }
            }
            if let Some(sk) = rt.get_mut("skills") {
                if sk.is_array() {
                    anchor_string_array(sk, base_dir);
                } else if let Some(paths) = sk.get_mut("paths") {
                    anchor_string_array(paths, base_dir);
                }
            }
        }
    }
}

fn apply_tool_allow_override(
    tp: &mut Map<String, Value>,
    tools: &[String],
    host_configured: bool,
    label: &str,
) -> Result<(), String> {
    if !host_configured {
        if let Some(existing_val) = tp.get("allow").filter(|v| !v.is_null()) {
            let existing_arr = existing_val
                .as_array()
                .ok_or_else(|| format!("invalid [{label}].allow in base config: expected array"))?;
            let existing: Vec<String> = existing_arr
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            if !existing.is_empty() {
                // Clamp monotonically so untrusted `agent_spawn` callers can only narrow an
                // existing role allowlist, never widen it (and never emit empty `allow`, which
                // means allow-all in `ToolPolicy`).
                let narrowed: Vec<String> =
                    tools.iter().filter(|t| allows_tool_patterns(&existing, t)).cloned().collect();
                if narrowed.is_empty() {
                    let deny_slot =
                        tp.entry("deny".to_string()).or_insert_with(|| Value::Array(Vec::new()));
                    let deny_arr = deny_slot.as_array_mut().ok_or_else(|| {
                        format!("invalid [{label}].deny in base config: expected array")
                    })?;
                    if !deny_arr.iter().any(|v| v.as_str() == Some("*")) {
                        deny_arr.push(Value::String("*".into()));
                    }
                } else {
                    tp.insert("allow".into(), json!(narrowed));
                }
                return Ok(());
            }
        }
    }
    tp.insert("allow".into(), json!(tools));
    Ok(())
}

struct ChildOverlayInput<'a> {
    principal: &'a str,
    role: Option<&'a str>,
    explicit_base_cfg: Option<&'a Path>,
    default_base_cfg: Option<&'a Path>,
    child_state_dir: Option<&'a Path>,
    system_prompt: Option<&'a str>,
    skills: &'a [String],
    tools: &'a [String],
    plugins: &'a [String],
    effort: Option<impromptu_core::agent::ReasoningEffort>,
    token_job: Option<impromptu_core::agent::TokenJob>,
    allowed_peers: Option<&'a [String]>,
    host_configured: bool,
    store_origin: &'a ChildStoreOrigin,
    resolved_store_target: Option<&'a str>,
}

/// Materializes a per-child `0600` TOML overlay config so `proc://` `imp` spawns carry
/// `system_prompt`, multi-entry `skills`, `tools` allowlists, and operator-configured `plugins`
/// via a single `--config <path>` (real `imp` has no `--system`/`--tools` flags and accepts
/// `--skills` at most once).
fn write_child_overlay_config(inp: ChildOverlayInput<'_>) -> Result<PathBuf, String> {
    write_child_overlay_config_with_state_root(inp, state_dir)
}

fn write_child_overlay_config_with_state_root(
    inp: ChildOverlayInput<'_>,
    fallback_state_root: impl FnOnce() -> PathBuf,
) -> Result<PathBuf, String> {
    let (mut root_val, base_dir) = if let Some(p) = inp.explicit_base_cfg {
        (try_load_config(p)?, p.parent().map(Path::to_path_buf))
    } else if let Some(p) = inp.default_base_cfg.filter(|p| p.exists()) {
        (try_load_config(p)?, p.parent().map(Path::to_path_buf))
    } else {
        (Value::Object(Map::new()), None)
    };
    let root = root_val
        .as_object_mut()
        .ok_or_else(|| "base config root must be a table/object".to_string())?;
    if let Some(ref dir) = base_dir {
        anchor_base_config_paths(root, dir);
    }
    let anchored_skills: Vec<String> = match base_dir.as_deref() {
        Some(dir) => inp.skills.iter().map(|s| anchor_relative_path(s, dir)).collect(),
        None => inp.skills.to_vec(),
    };

    if let Some(role) = inp.role {
        if inp.system_prompt.is_some() || !anchored_skills.is_empty() || !inp.tools.is_empty() {
            let has_agent_entry =
                root.get("agents").and_then(Value::as_object).is_some_and(|m| m.contains_key(role));
            let has_legacy_role = root
                .get("roles")
                .and_then(Value::as_object)
                .is_some_and(|m| m.keys().any(|k| k.eq_ignore_ascii_case(role)));
            let use_agents = has_agent_entry
                || (!has_legacy_role && root.get("agents").is_some_and(Value::is_object));
            if use_agents {
                let agents_tbl = ensure_object(root, "agents", "agents")?;
                let agent_label = format!("agents.{role}");
                let agent_tbl = ensure_object(agents_tbl, role, &agent_label)?;
                let has_shorthand_tp = agent_tbl.contains_key("tool_policy");
                let cfg_label = format!("{agent_label}.config");
                let cfg_tbl = ensure_object(agent_tbl, "config", &cfg_label)?;
                if let Some(sys) = inp.system_prompt {
                    cfg_tbl.insert("system_prompt".into(), Value::String(sys.to_string()));
                    cfg_tbl.remove("system_prompt_path");
                }
                if !anchored_skills.is_empty() {
                    if let Some(sk_tbl) = cfg_tbl.get_mut("skills").and_then(Value::as_object_mut) {
                        sk_tbl.insert("paths".into(), json!(anchored_skills));
                    } else {
                        cfg_tbl.insert("skills".into(), json!({ "paths": anchored_skills }));
                    }
                }
                if !inp.tools.is_empty() {
                    if has_shorthand_tp {
                        let tp_label = format!("{agent_label}.tool_policy");
                        let tp = ensure_object(agent_tbl, "tool_policy", &tp_label)?;
                        apply_tool_allow_override(tp, inp.tools, inp.host_configured, &tp_label)?;
                    } else {
                        let tp_label = format!("{cfg_label}.tool_policy");
                        let tp = ensure_object(cfg_tbl, "tool_policy", &tp_label)?;
                        apply_tool_allow_override(tp, inp.tools, inp.host_configured, &tp_label)?;
                    }
                }
            } else {
                let roles_tbl = ensure_object(root, "roles", "roles")?;
                let role_key = if roles_tbl.contains_key(role) {
                    role.to_string()
                } else {
                    roles_tbl
                        .keys()
                        .find(|k| k.eq_ignore_ascii_case(role))
                        .cloned()
                        .unwrap_or_else(|| role.to_string())
                };
                let role_label = format!("roles.{role_key}");
                let role_tbl = ensure_object(roles_tbl, &role_key, &role_label)?;
                if let Some(sys) = inp.system_prompt {
                    role_tbl.insert("system_prompt".into(), Value::String(sys.to_string()));
                    role_tbl.remove("system_prompt_path");
                }
                if !anchored_skills.is_empty() {
                    if let Some(sk_tbl) = role_tbl.get_mut("skills").and_then(Value::as_object_mut)
                    {
                        sk_tbl.insert("paths".into(), json!(anchored_skills));
                    } else {
                        role_tbl.insert("skills".into(), json!(anchored_skills));
                    }
                }
                if !inp.tools.is_empty() {
                    let tp_label = format!("{role_label}.tool_policy");
                    let tp = ensure_object(role_tbl, "tool_policy", &tp_label)?;
                    apply_tool_allow_override(tp, inp.tools, inp.host_configured, &tp_label)?;
                }
            }
        }
    } else {
        if let Some(sys) = inp.system_prompt {
            root.insert("system_prompt".into(), Value::String(sys.to_string()));
            root.remove("system_prompt_path");
        }
        if !anchored_skills.is_empty() {
            let sk_tbl = ensure_object(root, "skills", "skills")?;
            sk_tbl.insert("paths".into(), json!(anchored_skills));
        }
        if !inp.tools.is_empty() {
            let plugins_tbl = ensure_object(root, "plugins", "plugins")?;
            let tp = ensure_object(plugins_tbl, "tool_policy", "plugins.tool_policy")?;
            tp.insert("enabled".into(), Value::Bool(true));
            apply_tool_allow_override(tp, inp.tools, inp.host_configured, "plugins.tool_policy")?;
        }
    }

    if !inp.plugins.is_empty() {
        let plugins_tbl = ensure_object(root, "plugins", "plugins")?;
        if let Some(disabled) = plugins_tbl.get_mut("disabled").and_then(Value::as_array_mut) {
            disabled.retain(|v| !v.as_str().is_some_and(|s| inp.plugins.iter().any(|p| p == s)));
        }
        for plugin in inp.plugins {
            let slot =
                plugins_tbl.entry(plugin.clone()).or_insert_with(|| Value::Object(Map::new()));
            if slot.is_null() || slot.is_boolean() {
                *slot = json!({ "enabled": true });
            } else if let Some(obj) = slot.as_object_mut() {
                obj.insert("enabled".into(), Value::Bool(true));
            } else {
                return Err(format!(
                    "invalid [plugins.{plugin}] in base config: expected table or boolean"
                ));
            }
        }
    }

    if inp.effort.is_some() || inp.token_job.is_some() {
        let plugins_turn_eff = root
            .get("plugins")
            .and_then(Value::as_object)
            .and_then(|p| p.get("turn"))
            .and_then(Value::as_object)
            .and_then(|t| t.get("effort"))
            .and_then(Value::as_str)
            .map(impromptu_core::agent::ReasoningEffort::parse)
            .transpose()?;
        let turn_tbl = ensure_object(root, "turn", "turn")?;
        let clamped_effort = if let Some(ef) = inp.effort {
            let base_turn_ef = turn_tbl
                .get("effort")
                .and_then(Value::as_str)
                .map(impromptu_core::agent::ReasoningEffort::parse)
                .transpose()?;
            let base_ef = super::types::clamp_opt_effort(base_turn_ef, plugins_turn_eff);
            let eff = super::types::clamp_opt_effort(Some(ef), base_ef).unwrap_or(ef);
            turn_tbl.insert("effort".into(), Value::String(eff.as_str().to_string()));
            Some(eff)
        } else {
            None
        };
        if let Some(tj) = inp.token_job {
            turn_tbl.insert("token_job".into(), Value::String(tj.as_str().to_string()));
        }
        if let Some(plugins_turn_tbl) = root
            .get_mut("plugins")
            .and_then(Value::as_object_mut)
            .and_then(|p| p.get_mut("turn"))
            .and_then(Value::as_object_mut)
        {
            if let Some(eff) = clamped_effort {
                plugins_turn_tbl.insert("effort".into(), Value::String(eff.as_str().to_string()));
            }
            if let Some(tj) = inp.token_job {
                plugins_turn_tbl.insert("token_job".into(), Value::String(tj.as_str().to_string()));
            }
        }
    }

    if let Some(ap) = inp.allowed_peers {
        let spawn_tbl = ensure_object(root, "spawn", "spawn")?;
        let base_ap = spawn_tbl
            .get("allowed_peers")
            .filter(|v| !v.is_null())
            .map(|v| -> Result<Vec<String>, String> {
                let arr = v.as_array().ok_or_else(|| {
                    "invalid [spawn].allowed_peers in base config: expected array".to_string()
                })?;
                let mut raw = Vec::with_capacity(arr.len());
                for (i, item) in arr.iter().enumerate() {
                    let s = item.as_str().ok_or_else(|| {
                        format!(
                            "invalid [spawn].allowed_peers[{i}] in base config: expected string"
                        )
                    })?;
                    raw.push(s.to_string());
                }
                super::types::normalize_allowed_peers_list(&raw, "spawn.allowed_peers")
            })
            .transpose()?;
        let eff_ap = super::types::intersect_opt_peers(base_ap.as_deref(), Some(ap))
            .unwrap_or_else(|| ap.to_vec());
        spawn_tbl.insert("allowed_peers".into(), json!(eff_ap));
    }

    narrow_config_to_origin_store(root, inp.store_origin, inp.resolved_store_target);

    let rendered = render_config_toml(&root_val)?;
    let overlay_dir = resolve_child_overlay_dir(
        inp.child_state_dir,
        inp.store_origin,
        inp.principal,
        fallback_state_root,
    )?;
    let overlay_path = overlay_dir.join(CHILD_OVERLAY_CONFIG_NAME);
    write_file_atomic_mode(&overlay_path, rendered.as_bytes(), true)?;
    Ok(overlay_path)
}

fn has_single_store_entry(store_tbl: Option<&Map<String, Value>>) -> bool {
    store_tbl.is_some_and(|s| {
        non_empty_str(s.get("path")).is_some()
            || non_empty_str(s.get("backend")).is_some_and(|b| {
                !b.eq_ignore_ascii_case("sqlite") && !b.eq_ignore_ascii_case("store")
            })
    })
}

fn config_store_attachment_count(overlay: &Map<String, Value>) -> usize {
    let top_stores = match overlay.get(TRUSTED_STORES_KEY) {
        Some(Value::Object(m)) => m.len(),
        Some(Value::Array(a)) => a.len(),
        _ => 0,
    };
    let store_tbl = overlay.get(OVERLAY_STORE_KEY).and_then(Value::as_object);
    let nested = store_tbl
        .and_then(|s| s.get("attachments"))
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    top_stores + nested + usize::from(has_single_store_entry(store_tbl))
}

fn config_needs_store_narrowing(
    base_cfg: Option<&Path>,
    origin: &ChildStoreOrigin,
) -> Result<bool, String> {
    let Some(path) = base_cfg.filter(|p| p.is_file()) else {
        return Ok(false);
    };
    if !origin.is_primary {
        return Ok(true);
    }
    let val = try_load_config(path)?;
    Ok(val.as_object().is_some_and(|root| config_store_attachment_count(root) > 1))
}

fn take_matching_store_entry(root: &mut Map<String, Value>, alias: &str) -> Option<Map<String, Value>> {
    let mut found = None;
    if let Some(raw) = root.remove("stores") {
        match raw {
            Value::Object(mut m) => {
                if let Some(Value::Object(obj)) = m.remove(alias) {
                    found = Some(obj);
                }
            }
            Value::Array(arr) => {
                for item in arr {
                    if let Value::Object(obj) = item {
                        if obj.get("alias").and_then(Value::as_str).map(str::trim) == Some(alias) {
                            found = Some(obj);
                            break;
                        }
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(atts) = root
        .get_mut("store")
        .and_then(Value::as_object_mut)
        .and_then(|s| s.remove("attachments"))
        .and_then(|v| v.as_array().cloned())
    {
        if found.is_none() {
            for item in atts {
                if let Value::Object(obj) = item {
                    if obj.get("alias").and_then(Value::as_str).map(str::trim) == Some(alias) {
                        found = Some(obj);
                        break;
                    }
                }
            }
        }
    }
    found
}

fn infer_config_primary_alias(root: &Map<String, Value>) -> String {
    if let Some(Value::Object(m)) = root.get("stores") {
        if let Some((k, _)) = m
            .iter()
            .find(|(_, v)| v.get("primary").and_then(Value::as_bool) == Some(true))
        {
            return k.clone();
        }
    }
    if let Some(Value::Array(arr)) = root.get("stores") {
        if let Some(a) = arr
            .iter()
            .find(|v| v.get("primary").and_then(Value::as_bool) == Some(true))
            .and_then(|v| non_empty_str(v.get("alias")))
        {
            return a;
        }
    }
    if has_single_store_entry(root.get(OVERLAY_STORE_KEY).and_then(Value::as_object)) {
        return DEFAULT_STORE_ALIAS_NAME.to_string();
    }
    if let Some(Value::Object(m)) = root.get("stores") {
        if let Some(k) = m.keys().next() {
            return k.clone();
        }
    }
    DEFAULT_STORE_ALIAS_NAME.to_string()
}

fn prune_nested_role_stores(root: &mut Map<String, Value>, keep_alias: &str, drop_deploy: bool) {
    let strip_stores = |tbl: &mut Map<String, Value>| {
        if let Some(Value::Array(arr)) = tbl.get_mut("stores") {
            arr.retain(|v| v.as_str().map(str::trim) == Some(keep_alias));
            if arr.is_empty() {
                tbl.remove("stores");
            }
        } else {
            tbl.remove("stores");
        }
    };
    let strip_store_tbl = |tbl: &mut Map<String, Value>| {
        if drop_deploy {
            tbl.remove(OVERLAY_STORE_KEY);
        } else if let Some(st) = tbl.get_mut(OVERLAY_STORE_KEY).and_then(Value::as_object_mut) {
            st.remove("attachments");
        }
    };
    if let Some(roles) = root.get_mut("roles").and_then(Value::as_object_mut) {
        for entry in roles.values_mut().filter_map(Value::as_object_mut) {
            strip_stores(entry);
            strip_store_tbl(entry);
        }
    }
    if let Some(agents) = root.get_mut("agents").and_then(Value::as_object_mut) {
        for cfg_tbl in agents
            .values_mut()
            .filter_map(|v| v.get_mut("config").and_then(Value::as_object_mut))
        {
            strip_stores(cfg_tbl);
            strip_store_tbl(cfg_tbl);
        }
    }
    if let Some(deploys) = root.get_mut("deploy").and_then(Value::as_object_mut) {
        for dep in deploys.values_mut().filter_map(Value::as_object_mut) {
            if drop_deploy {
                dep.remove(TRUSTED_STORES_KEY);
            }
            if let Some(cfg_tbl) = dep.get_mut("config").and_then(Value::as_object_mut) {
                strip_stores(cfg_tbl);
                strip_store_tbl(cfg_tbl);
            }
        }
    }
}

fn narrow_config_to_origin_store(
    root: &mut Map<String, Value>,
    origin: &ChildStoreOrigin,
    resolved_target: Option<&str>,
) {
    if origin.is_primary && config_store_attachment_count(root) <= 1 {
        return;
    }
    let keep_alias = origin
        .alias
        .clone()
        .unwrap_or_else(|| infer_config_primary_alias(root));
    let kept = take_matching_store_entry(root, &keep_alias);
    prune_nested_role_stores(root, &keep_alias, !origin.is_primary);
    let schema_mode = root
        .get("store")
        .and_then(|s| s.get("schema_mode"))
        .cloned();

    if origin.is_primary {
        if let Some(mut entry) = kept {
            entry.remove("alias");
            entry.insert("primary".into(), json!(true));
            if origin.profile.as_deref() == Some("shared") {
                entry.insert("profile".into(), json!("shared"));
            }
            let mut only = Map::new();
            only.insert(keep_alias, Value::Object(entry));
            root.insert("stores".into(), Value::Object(only));
            let mut minimal = Map::new();
            if let Some(sm) = schema_mode {
                minimal.insert("schema_mode".into(), sm);
            }
            if minimal.is_empty() {
                root.remove("store");
            } else {
                root.insert("store".into(), Value::Object(minimal));
            }
        }
        return;
    }

    // Non-primary origin: drop every primary/sibling Store handle and never persist a
    // password-bearing URI into `child.config.toml` (pass it strictly via `IMP_STORE_TARGET`).
    let shared_profile = origin.profile.as_deref().unwrap_or("shared");
    let mut store_tbl = Map::new();
    if let Some(sm) = schema_mode {
        store_tbl.insert("schema_mode".into(), sm);
    }
    store_tbl.insert("profile".into(), json!(shared_profile));
    let target_has_pw = resolved_target.is_some_and(|t| store_arg_has_embedded_password(t, 0));
    if let Some(tgt) = resolved_target.filter(|_| !target_has_pw) {
        let mut entry = kept.unwrap_or_default();
        entry.remove("alias");
        entry.remove("principal");
        entry.remove("role");
        entry.insert("path".into(), json!(tgt));
        entry.insert("primary".into(), json!(true));
        entry.insert("profile".into(), json!(shared_profile));
        if let Some(ref mode) = origin.mode {
            entry.insert("mode".into(), json!(mode));
        }
        if let Some(ref uid) = origin.store_uid {
            if !uid.is_empty() {
                entry.insert("store_uid".into(), json!(uid));
            }
        }
        let mut only = Map::new();
        only.insert(keep_alias, Value::Object(entry));
        root.insert("stores".into(), Value::Object(only));
    } else if let Some(scheme) = resolved_target.and_then(extract_uri_scheme) {
        store_tbl.insert("backend".into(), json!(scheme));
    }
    root.insert("store".into(), Value::Object(store_tbl));
}

struct ProcessCommandInput<'a> {
    cfg: &'a SpawnConfig,
    spec: &'a ChildSpec,
    inherited: &'a StrippedStoreArgs,
    origin: &'a ChildStoreOrigin,
    ext_store_target: Option<&'a str>,
    ext_args: &'a [String],
    child_state_dir: Option<&'a Path>,
    host_configured: bool,
    trusted_plugins: &'a [String],
}

fn build_process_command(
    inp: ProcessCommandInput<'_>,
) -> Result<(PathBuf, Vec<String>, Option<String>), String> {
    let ProcessCommandInput {
        cfg,
        spec,
        inherited,
        origin,
        ext_store_target,
        ext_args,
        child_state_dir,
        host_configured,
        trusted_plugins,
    } = inp;
    let ext_has_store_target = ext_store_target.is_some();
    if let Some(ref cmd) = spec.cmd {
        let Some((prog, rest)) = cmd.split_first() else {
            return Err("custom 'cmd' must not be empty".into());
        };
        let prog = prog.trim();
        if prog.is_empty() {
            return Err("custom 'cmd[0]' must not be empty".into());
        }
        return Ok((PathBuf::from(prog), rest.to_vec(), None));
    }

    if let Some(ref p) = spec.prompt {
        if p.len() > MAX_ARGV_PROMPT_BYTES {
            return Err(format!(
                "proc:// prompt length ({} bytes) exceeds MAX_ARGV_PROMPT_BYTES ({MAX_ARGV_PROMPT_BYTES} bytes); shorten the prompt or use stdio:// or inproc://",
                p.len()
            ));
        }
    }

    let ext_stripped = strip_store_args(ext_args)?;
    let spec_stripped = strip_store_args(&spec.extra_args)?;
    let (resolved_store_target, eff_ext_args, eff_spec_args) = if origin.is_primary {
        let eff_spec = if origin.has_turn_scope {
            let mut s = spec_stripped.rest.clone();
            if let Some(ref st) = spec_stripped.store {
                if host_configured {
                    s.extend(["--state".into(), st.clone()]);
                }
            }
            s
        } else {
            spec.extra_args.clone()
        };
        let spec_sets_store =
            spec_stripped.store.is_some() && (!origin.has_turn_scope || host_configured);
        let target = if ext_stripped.store.is_some() || spec_sets_store || ext_has_store_target {
            None
        } else {
            inherited.store.clone().or_else(|| {
                origin
                    .alias
                    .as_deref()
                    .and_then(|a| inherited.stores.get(a).cloned())
            })
        };
        let eff_ext = if origin.has_turn_scope {
            let mut e = ext_stripped.rest.clone();
            if let Some(ref st) = ext_stripped.store {
                e.extend(["--state".into(), st.clone()]);
            }
            e
        } else {
            ext_args.to_vec()
        };
        (target, eff_ext, eff_spec)
    } else {
        let alias = origin.alias.as_deref().unwrap_or("");
        let ext_store = origin.ext_matches_origin.then(|| ext_stripped.store.clone()).flatten();
        let target = if ext_has_store_target {
            None
        } else {
            ext_store
                .or_else(|| inherited.stores.get(alias).cloned())
                .or_else(|| origin.target.clone())
        };
        if target.is_none() && !ext_has_store_target {
            return Err(format!(
                "permission denied: cannot resolve store target for non-primary origin store '{alias}'"
            ));
        }
        (target, ext_stripped.rest, spec_stripped.rest)
    };

    let (def_cfg, def_rest) = strip_config_args(&inherited.rest)?;
    let (ext_cfg, ext_rest) = strip_config_args(&eff_ext_args)?;
    let (spec_cfg, spec_rest) = strip_config_args(&eff_spec_args)?;
    let explicit_base = spec_cfg.or(ext_cfg).or(def_cfg);
    let effective_base_cfg = explicit_base.as_deref().or(cfg.config_path.as_deref());
    let needs_store_overlay = config_needs_store_narrowing(effective_base_cfg, origin)?;

    let sys = spec.system_prompt.as_deref().filter(|s| !s.trim().is_empty());
    let skills = clean_non_empty(spec.skills.as_deref());
    let tools = clean_non_empty(spec.tools.as_deref());
    let plugins: Vec<String> = trusted_plugins
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    let single_cli_skill = !needs_store_overlay
        && sys.is_none()
        && tools.is_empty()
        && plugins.is_empty()
        && spec.effort.is_none()
        && spec.token_job.is_none()
        && spec.allowed_peers.is_none()
        && skills.len() == 1
        && child_state_dir.is_none();
    let needs_overlay = !single_cli_skill
        && (needs_store_overlay
            || sys.is_some()
            || !skills.is_empty()
            || !tools.is_empty()
            || !plugins.is_empty()
            || spec.effort.is_some()
            || spec.token_job.is_some()
            || spec.allowed_peers.is_some());

    let mut args = vec!["run".into(), "--principal".into(), spec.principal.clone()];
    if let Some(ref role) = spec.role {
        args.extend(["--role".into(), role.clone()]);
    }
    let mut def_store_args = Vec::new();
    let mut extracted_origin_target = None;
    if let Some(ref tgt) = resolved_store_target {
        if store_arg_has_embedded_password(tgt, 0) {
            extracted_origin_target = Some(tgt.clone());
        } else {
            def_store_args.extend(["--state".into(), tgt.clone()]);
        }
    }
    if needs_overlay {
        let overlay_path = write_child_overlay_config(ChildOverlayInput {
            principal: &spec.principal,
            role: spec.role.as_deref().map(str::trim).filter(|s| !s.is_empty()),
            explicit_base_cfg: explicit_base.as_deref(),
            default_base_cfg: cfg.config_path.as_deref(),
            child_state_dir,
            system_prompt: sys,
            skills: &skills,
            tools: &tools,
            plugins: &plugins,
            effort: spec.effort,
            token_job: spec.token_job,
            allowed_peers: spec.allowed_peers.as_deref(),
            host_configured,
            store_origin: origin,
            resolved_store_target: resolved_store_target.as_deref().or(ext_store_target),
        })?;
        args.extend(["--config".into(), overlay_path.to_string_lossy().into_owned()]);
        args.extend(def_store_args);
        args.extend(def_rest);
        args.extend(ext_rest);
        args.extend(spec_rest);
    } else {
        if explicit_base.is_none() {
            if let Some(ref cp) = cfg.config_path {
                args.extend(["--config".into(), cp.to_string_lossy().into_owned()]);
            }
        }
        args.extend(def_store_args);
        args.extend(inherited.rest.iter().cloned());
        args.extend(eff_ext_args);
        args.extend(eff_spec_args);
    }
    let (mut args, extracted_arg_target) = strip_credentialed_store_args(args)?;
    let extracted_store_target = extracted_arg_target.or(extracted_origin_target);
    if let Some(ref model) = spec.model {
        args.extend(["--model".into(), model.clone()]);
    }
    if single_cli_skill {
        args.extend(["--skills".into(), skills[0].clone()]);
    }
    let keep_alive = spec.keep_alive.unwrap_or(cfg.persistent);
    if keep_alive {
        args.push("--keep-alive".into());
    }
    if let Some(ref p) = spec.prompt {
        args.extend(["-p".into(), p.clone()]);
    }
    Ok((cfg.imp_binary.clone(), args, extracted_store_target))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spawn::CheckpointScope;
    use std::path::Component;

    fn test_origin(is_primary: bool, alias: Option<&str>, store_uid: Option<&str>) -> ChildStoreOrigin {
        ChildStoreOrigin {
            alias: alias.map(str::to_string),
            is_primary,
            has_turn_scope: false,
            target: None,
            mode: Some("rw".into()),
            profile: Some(if is_primary { "personal" } else { "shared" }.into()),
            store_uid: store_uid.map(str::to_string),
            parent_principal: None,
            primary_targets: Vec::new(),
            ext_matches_origin: true,
        }
    }

    fn overlay_input<'a>(
        principal: &'a str,
        child_state_dir: Option<&'a Path>,
        origin: &'a ChildStoreOrigin,
        prompt: &'a str,
    ) -> ChildOverlayInput<'a> {
        ChildOverlayInput {
            principal,
            role: None,
            explicit_base_cfg: None,
            default_base_cfg: None,
            child_state_dir,
            system_prompt: Some(prompt),
            skills: &[],
            tools: &[],
            plugins: &[],
            effort: None,
            token_job: None,
            allowed_peers: None,
            host_configured: false,
            store_origin: origin,
            resolved_store_target: Some("/tmp/team-a.db"),
        }
    }

    #[test]
    fn resolve_child_state_dir_namespaces_and_validates_fail_closed() {
        let root = Path::new("/state");
        assert_eq!(
            resolve_child_state_dir(root, &test_origin(true, None, None), "worker1").unwrap(),
            root.join("worker1")
        );
        assert_eq!(
            resolve_child_state_dir(root, &test_origin(true, Some("personal"), Some("uid-1")), "worker1")
                .unwrap(),
            root.join("worker1")
        );

        for bad_p in ["store", "STORE", "Store", ".", "..", "a/b", ""] {
            assert!(resolve_child_state_dir(root, &test_origin(true, None, None), bad_p).is_err());
            assert!(
                resolve_child_state_dir(root, &test_origin(false, Some("team-a"), None), bad_p)
                    .is_err()
            );
        }

        let max_alias = "a".repeat(64);
        let max_uid = "u".repeat(128);
        let hex_uid = "22222222222222222222222222222222";
        for (alias, uid, want_seg) in [
            ("team-a", None, "unpinned".to_string()),
            ("team-a", Some(""), "unpinned".to_string()),
            ("team-a", Some("   "), "unpinned".to_string()),
            ("team-a", Some("unpinned"), "u-unpinned".to_string()),
            ("team-a", Some("uid-1"), "u-uid-1".to_string()),
            ("team-a", Some("uid-2"), "u-uid-2".to_string()),
            ("team-a", Some(hex_uid), format!("u-{hex_uid}")),
            (max_alias.as_str(), Some(max_uid.as_str()), format!("u-{max_uid}")),
            ("team_1", Some("a.b_c-9"), "u-a.b_c-9".to_string()),
        ] {
            let got =
                resolve_child_state_dir(root, &test_origin(false, Some(alias), uid), "worker1")
                    .unwrap();
            assert_eq!(got, root.join("store").join(alias).join(&want_seg).join("worker1"));
            assert!(
                got.strip_prefix(root)
                    .unwrap()
                    .components()
                    .all(|c| matches!(c, Component::Normal(_))),
                "unexpected path component in {got:?}"
            );
        }

        let long_alias = "a".repeat(65);
        for bad_alias in [
            None,
            Some(""),
            Some(" "),
            Some("."),
            Some(".."),
            Some("a/b"),
            Some("a\\b"),
            Some("a\0b"),
            Some("a\nb"),
            Some("a\x7fb"),
            Some("a.b"),
            Some(long_alias.as_str()),
        ] {
            assert!(
                resolve_child_state_dir(root, &test_origin(false, bad_alias, Some("uid-1")), "worker1")
                    .is_err(),
                "expected invalid alias {bad_alias:?} to fail closed"
            );
        }

        let long_uid = "a".repeat(129);
        for bad_uid in [".", "..", "../x", "a/b", "a\\b", "a\0b", "a\rb", "a:b", "a b", &long_uid] {
            assert!(
                resolve_child_state_dir(root, &test_origin(false, Some("team-a"), Some(bad_uid)), "worker1")
                    .is_err(),
                "expected invalid store_uid {bad_uid:?} to fail closed"
            );
        }
    }

    #[test]
    fn overlay_dir_fallback_namespaces_without_touching_primary_or_host_state() {
        let tmp = tempfile::tempdir().unwrap();
        let fallback = tmp.path().join("fallback_state");
        let explicit = tmp.path().join("explicit_csd");
        let pri = test_origin(true, Some("personal"), None);
        let pinned = test_origin(false, Some("team-a"), Some("uid-1"));
        let unpinned = test_origin(false, Some("team-a"), None);

        let got_explicit = resolve_child_overlay_dir(Some(&explicit), &pinned, "worker1", || {
            panic!("fallback_state_root must not be called when child_state_dir is Some")
        })
        .unwrap();
        assert_eq!(got_explicit, explicit);

        let pri_path = write_child_overlay_config_with_state_root(
            overlay_input("worker1", None, &pri, "PRI_PROMPT"),
            || fallback.clone(),
        )
        .unwrap();
        assert_eq!(pri_path, fallback.join("agents/worker1/child.config.toml"));
        assert!(!fallback.join("agents/store").exists());

        let pin_path = write_child_overlay_config_with_state_root(
            overlay_input("worker1", None, &pinned, "TEAM_PIN_PROMPT"),
            || fallback.clone(),
        )
        .unwrap();
        assert_eq!(
            pin_path,
            fallback.join("agents/store/team-a/u-uid-1/worker1/child.config.toml")
        );

        let unpin_path = write_child_overlay_config_with_state_root(
            overlay_input("worker1", None, &unpinned, "TEAM_UNPIN_PROMPT"),
            || fallback.clone(),
        )
        .unwrap();
        assert_eq!(
            unpin_path,
            fallback.join("agents/store/team-a/unpinned/worker1/child.config.toml")
        );

        assert!(std::fs::read_to_string(&pri_path).unwrap().contains("PRI_PROMPT"));
        assert!(std::fs::read_to_string(&pin_path).unwrap().contains("TEAM_PIN_PROMPT"));
        assert!(std::fs::read_to_string(&unpin_path).unwrap().contains("TEAM_UNPIN_PROMPT"));

        let bad_root = tmp.path().join("never_created");
        for bad in [
            test_origin(false, None, None),
            test_origin(false, Some("../escape"), None),
            test_origin(false, Some("team-a"), Some("../escape")),
        ] {
            assert!(
                write_child_overlay_config_with_state_root(
                    overlay_input("worker1", None, &bad, "BAD"),
                    || bad_root.clone(),
                )
                .is_err()
            );
            assert!(!bad_root.exists());
        }
    }

    #[test]
    fn resolve_child_store_origin_preserves_matched_ext_uid_and_rejects_mismatched_or_malformed() {
        let mut base = Context::default();
        base.set_trusted(
            "stores",
            json!({
                "personal": { "primary": true, "mode": "rw", "profile": "personal" },
                "team-a": { "primary": false, "mode": "rw", "profile": "shared", "store_uid": "stale-uid" },
            }),
        );
        let mut ext_env = BTreeMap::new();
        ext_env.insert(ENV_ORIGIN_STORE_ALIAS.into(), "team-a".into());
        ext_env.insert(ENV_ORIGIN_STORE_UID.into(), "pinned-uid".into());
        let inherited = StrippedStoreArgs::default();

        let restart = resolve_child_store_origin(None, Some(&base), &ext_env, &inherited).unwrap();
        assert!(!restart.is_primary);
        assert_eq!(restart.store_uid.as_deref(), Some("pinned-uid"));

        let mut caller = Context::default();
        caller.set_trusted(
            "stores",
            json!({
                "personal": { "primary": true, "mode": "rw", "profile": "personal" },
                "team-b": { "primary": false, "mode": "rw", "profile": "shared", "store_uid": "" },
            }),
        );
        caller.set_trusted("turn_store", json!({ "origin_alias": "team-b", "origin_profile": "shared" }));
        let mismatched =
            resolve_child_store_origin(Some(&caller), Some(&base), &ext_env, &inherited).unwrap();
        assert_eq!(mismatched.store_uid, None);

        caller.set_trusted(
            "turn_store",
            json!({ "origin_alias": "team-b", "origin_profile": "shared", "origin_uid": 42 }),
        );
        assert!(
            resolve_child_store_origin(Some(&caller), Some(&base), &BTreeMap::new(), &inherited)
                .is_err()
        );
    }

    #[test]
    fn checkpoint_scope_never_widens_non_primary_or_pinned_to_primary() {
        let pri = PathBuf::from("/state/worker1");
        let scoped = PathBuf::from("/state/store/team-a/u-uid-1/worker1");
        assert_eq!(process_checkpoint_scope(Some(&pri), true, true), CheckpointScope::Skip);
        assert_eq!(process_checkpoint_scope(None, false, false), CheckpointScope::Skip);
        assert_eq!(
            process_checkpoint_scope(Some(&scoped), false, true),
            CheckpointScope::ScopedDir(scoped.clone())
        );
        assert_eq!(
            process_checkpoint_scope(Some(&pri), true, false),
            CheckpointScope::PrimaryDir(pri.clone())
        );
        assert_eq!(
            CheckpointScope::ScopedDir(scoped.clone()).reconcile(CheckpointScope::Primary),
            CheckpointScope::ScopedDir(scoped.clone())
        );
        assert_eq!(
            CheckpointScope::Skip.reconcile(CheckpointScope::PrimaryDir(pri)),
            CheckpointScope::Skip
        );
        assert_eq!(
            CheckpointScope::Primary.reconcile(CheckpointScope::ScopedDir(scoped.clone())),
            CheckpointScope::ScopedDir(scoped)
        );
        assert_eq!(
            CheckpointScope::Primary.reconcile(CheckpointScope::Skip),
            CheckpointScope::Skip
        );
    }

    #[test]
    fn build_process_command_guards_argv_prompt_limit_without_leaking_overlay() {
        assert_eq!(MAX_ARGV_PROMPT_BYTES, 120 * 1024);
        let limit = MAX_ARGV_PROMPT_BYTES;
        let tmp = tempfile::tempdir().unwrap();
        let csd_ok = tmp.path().join("csd_ok");
        let csd_err = tmp.path().join("csd_err");
        let csd_utf8 = tmp.path().join("csd_utf8");
        let cfg = SpawnConfig { imp_binary: PathBuf::from("/usr/bin/imp"), ..SpawnConfig::default() };
        let inherited = StrippedStoreArgs::default();
        let origin = test_origin(true, Some("personal"), None);

        // Exact boundary passes verbatim.
        let exact_prompt = "a".repeat(limit);
        let spec_ok = ChildSpec {
            principal: "worker-ok".into(),
            prompt: Some(exact_prompt.clone()),
            ..ChildSpec::default()
        };
        let (_prog, args, _store) = build_process_command(ProcessCommandInput {
            cfg: &cfg,
            spec: &spec_ok,
            inherited: &inherited,
            origin: &origin,
            ext_store_target: None,
            ext_args: &[],
            child_state_dir: Some(&csd_ok),
            host_configured: false,
            trusted_plugins: &[],
        })
        .expect("exact MAX_ARGV_PROMPT_BYTES prompt must be accepted");
        assert_eq!(args.last().map(String::as_str), Some(exact_prompt.as_str()));

        // Limit + 1 ASCII rejected BEFORE writing child overlay config even when needs_overlay=true.
        let over_prompt = "b".repeat(limit + 1);
        let spec_over = ChildSpec {
            principal: "worker-over".into(),
            system_prompt: Some("requires overlay".into()),
            prompt: Some(over_prompt),
            ..ChildSpec::default()
        };
        let err = build_process_command(ProcessCommandInput {
            cfg: &cfg,
            spec: &spec_over,
            inherited: &inherited,
            origin: &origin,
            ext_store_target: None,
            ext_args: &[],
            child_state_dir: Some(&csd_err),
            host_configured: false,
            trusted_plugins: &[],
        })
        .expect_err("prompt exceeding MAX_ARGV_PROMPT_BYTES must fail closed");
        assert!(err.contains(&(limit + 1).to_string()), "missing actual bytes: {err}");
        assert!(err.contains(&limit.to_string()), "missing limit bytes: {err}");
        assert!(err.contains("stdio://") && err.contains("inproc://"), "missing hint: {err}");
        assert!(
            !csd_err.join(CHILD_OVERLAY_CONFIG_NAME).exists(),
            "overlay config must not be written when prompt exceeds argv bound"
        );

        // Multi-byte UTF-8 with char count < LIMIT but byte len > LIMIT is rejected by bytes.
        let utf8_over = "🦀".repeat(limit / 4 + 1);
        assert!(utf8_over.chars().count() < limit);
        assert!(utf8_over.len() > limit);
        let spec_utf8 = ChildSpec {
            principal: "worker-utf8".into(),
            system_prompt: Some("requires overlay".into()),
            prompt: Some(utf8_over.clone()),
            ..ChildSpec::default()
        };
        let err_utf8 = build_process_command(ProcessCommandInput {
            cfg: &cfg,
            spec: &spec_utf8,
            inherited: &inherited,
            origin: &origin,
            ext_store_target: None,
            ext_args: &[],
            child_state_dir: Some(&csd_utf8),
            host_configured: false,
            trusted_plugins: &[],
        })
        .expect_err("multi-byte UTF-8 prompt exceeding byte limit must fail closed");
        assert!(err_utf8.contains(&utf8_over.len().to_string()), "{err_utf8}");
        assert!(!csd_utf8.join(CHILD_OVERLAY_CONFIG_NAME).exists());

        // Custom spec.cmd remains unaffected regardless of spec.prompt size.
        let spec_custom = ChildSpec {
            principal: "worker-custom".into(),
            cmd: Some(vec!["/bin/true".into(), "--flag".into()]),
            prompt: Some("c".repeat(200 * 1024)),
            ..ChildSpec::default()
        };
        let (prog, custom_args, _) = build_process_command(ProcessCommandInput {
            cfg: &cfg,
            spec: &spec_custom,
            inherited: &inherited,
            origin: &origin,
            ext_store_target: None,
            ext_args: &[],
            child_state_dir: None,
            host_configured: false,
            trusted_plugins: &[],
        })
        .expect("custom spec.cmd must bypass proc:// -p argv check");
        assert_eq!(prog, PathBuf::from("/bin/true"));
        assert_eq!(custom_args, vec!["--flag".to_string()]);
    }
}
